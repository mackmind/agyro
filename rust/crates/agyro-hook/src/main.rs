use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use agyro_core::safety::{decide, SafetyDecision};
use serde_json::{json, Value};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const MNEMON_PRE_INVOCATION_MSG: &str = "[mnemon/mem0] Before answering consider recalling prior context (mnemon_recall / mem0 search_memories); after finishing store durable decisions (mnemon_remember / mem0 add_memory). Never write to protected read-only directories (SAFETY_READONLY_DIRS).";
const BRIGHTDATA_GROUPS: &str = "advanced_scraping,ecommerce,social,browser,research";
const MNEMON_STATUS_TIMEOUT: Duration = Duration::from_secs(4);
const MNEMON_GUIDE_MAX_CHARS: usize = 1500;

fn main() {
    let subcommand = std::env::args().nth(1);
    match subcommand.as_deref() {
        None | Some("safety-guard") => run_safety_guard(),
        Some("mnemon") => run_mnemon_hook(),
        Some("run-brightdata") => {
            let code = run_brightdata();
            std::process::exit(code);
        }
        Some(_) => run_safety_guard(),
    }
}

fn read_stdin_lossy() -> String {
    let mut buf = String::new();
    if io::stdin().read_to_string(&mut buf).is_err() {
        return String::new();
    }
    buf
}

fn emit_stdout(text: &str) {
    let mut out = io::stdout().lock();
    if let Err(err) = out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        eprintln!("[agyro-hook] stdout write failed: {err}");
    }
}

fn run_safety_guard() {
    let raw = read_stdin_lossy();
    let decision = if raw.trim().is_empty() {
        SafetyDecision::Allow
    } else {
        match serde_json::from_str::<Value>(&raw) {
            Ok(val) => decide(&val),
            Err(_) => SafetyDecision::Allow,
        }
    };
    let json =
        serde_json::to_string(&decision).unwrap_or_else(|_| r#"{"decision":"allow"}"#.to_string());
    emit_stdout(&json);
}

fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let var = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    #[cfg(not(windows))]
    let var = std::env::var_os("HOME");
    var.map(PathBuf::from)
}

fn mnemon_bin() -> String {
    if let Ok(bin) = std::env::var("MNEMON_BIN") {
        if !bin.is_empty() {
            return bin;
        }
    }
    if let Some(home) = home_dir() {
        let cfg_path = home.join(".gemini").join("config").join("mcp_config.json");
        if let Ok(text) = std::fs::read_to_string(cfg_path) {
            if let Ok(val) = serde_json::from_str::<Value>(&text) {
                if let Some(b) = val
                    .get("mcpServers")
                    .and_then(|s| s.get("mnemon"))
                    .and_then(|m| m.get("env"))
                    .and_then(|e| e.get("MNEMON_BIN"))
                    .and_then(Value::as_str)
                {
                    if !b.is_empty() {
                        return b.to_string();
                    }
                }
            }
        }
    }
    "mnemon".to_string()
}

fn extract_json_uint_field(text: &str, field: &str) -> Option<String> {
    let needle = format!("\"{field}\"");
    let start = text.find(&needle)?;
    let rest = &text[start + needle.len()..];
    let colon = rest.find(':')?;
    let after_colon = rest[colon + 1..].trim_start();
    let digits: String = after_colon
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    if digits.is_empty() {
        None
    } else {
        Some(digits)
    }
}

fn is_cmd_script(bin: &str) -> bool {
    let lower = bin.to_lowercase();
    lower.ends_with(".cmd") || lower.ends_with(".bat")
}

fn configure_hidden(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

fn run_mnemon_status(bin: &str) -> Option<String> {
    let mut cmd = if cfg!(windows) && is_cmd_script(bin) {
        let mut c = Command::new("cmd.exe");
        c.args(["/C", bin, "status"]);
        c
    } else {
        let mut c = Command::new(bin);
        c.arg("status");
        c
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    configure_hidden(&mut cmd);

    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        let mut handle = stdout;
        let _ = handle.read_to_string(&mut s);
        s
    });

    let deadline = Instant::now() + MNEMON_STATUS_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    reader.join().ok()
}

fn build_inject(text: &str) -> Value {
    json!({ "injectSteps": [{ "systemMessage": { "systemMessage": text } }] })
}

fn emit_json_line(val: &Value) {
    let s = serde_json::to_string(val).unwrap_or_else(|_| "{}".to_string());
    emit_stdout(&format!("{s}\n"));
}

fn run_mnemon_hook() {
    let raw = read_stdin_lossy();
    let payload: Value = if raw.trim().is_empty() {
        json!({})
    } else {
        serde_json::from_str(&raw).unwrap_or_else(|_| json!({}))
    };

    let ev = payload
        .get("hookEventName")
        .and_then(Value::as_str)
        .unwrap_or("");

    match ev {
        "SessionStart" => {
            let bin = mnemon_bin();
            let mut insights = "0".to_string();
            let mut edges = "0".to_string();
            if let Some(status_out) = run_mnemon_status(&bin) {
                if let Some(v) = extract_json_uint_field(&status_out, "total_insights") {
                    insights = v;
                }
                if let Some(v) = extract_json_uint_field(&status_out, "edge_count") {
                    edges = v;
                }
            }
            let guide = home_dir()
                .map(|h| h.join(".mnemon").join("prompt").join("guide.md"))
                .and_then(|p| std::fs::read_to_string(p).ok())
                .map(|s| s.chars().take(MNEMON_GUIDE_MAX_CHARS).collect::<String>())
                .unwrap_or_default();
            let msg = if guide.is_empty() {
                format!("[mnemon] Memory active ({insights} insights, {edges} edges).")
            } else {
                format!("[mnemon] Memory active ({insights} insights, {edges} edges).\n{guide}")
            };
            emit_json_line(&build_inject(&msg));
        }
        "PreInvocation" if payload.get("invocationNum").and_then(Value::as_i64) == Some(1) => {
            emit_json_line(&build_inject(MNEMON_PRE_INVOCATION_MSG));
        }
        "Stop" => {
            emit_json_line(&json!({ "decision": "allow" }));
        }
        _ => {
            emit_json_line(&json!({}));
        }
    }
}

fn find_brightdata_cached_entry_in(cache_root: &Path) -> Option<PathBuf> {
    let entries = std::fs::read_dir(cache_root).ok()?;
    for entry in entries.flatten() {
        let cand = entry
            .path()
            .join("node_modules")
            .join("@brightdata")
            .join("mcp")
            .join("server.js");
        if cand.is_file() {
            return Some(cand);
        }
    }
    None
}

fn find_brightdata_cached_entry() -> Option<PathBuf> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")?;
    let cache_root = PathBuf::from(local_app_data).join("npm-cache").join("_npx");
    find_brightdata_cached_entry_in(&cache_root)
}

fn build_brightdata_command(entry: Option<&Path>) -> Command {
    let mut cmd = if let Some(entry_path) = entry {
        let mut c = Command::new(if cfg!(windows) { "node.exe" } else { "node" });
        c.arg(entry_path);
        c
    } else if cfg!(windows) {
        let mut c = Command::new("cmd.exe");
        c.args(["/C", "npx.cmd", "-y", "@brightdata/mcp"]);
        c
    } else {
        let mut c = Command::new("npx");
        c.args(["-y", "@brightdata/mcp"]);
        c
    };

    if let Ok(api_key) = std::env::var("BRIGHTDATA_API_KEY") {
        cmd.env("API_TOKEN", api_key);
    }
    cmd.env("GROUPS", BRIGHTDATA_GROUPS);
    cmd.stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    configure_hidden(&mut cmd);
    cmd
}

fn run_brightdata() -> i32 {
    let entry = find_brightdata_cached_entry();
    let mut cmd = build_brightdata_command(entry.as_deref());
    match cmd.status() {
        Ok(status) => status.code().unwrap_or(0),
        Err(_) => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_json_uint_field_parses_counts() {
        let sample = r#"{"total_insights": 42, "edge_count":107,"other":"x"}"#;
        assert_eq!(
            extract_json_uint_field(sample, "total_insights").as_deref(),
            Some("42")
        );
        assert_eq!(
            extract_json_uint_field(sample, "edge_count").as_deref(),
            Some("107")
        );
        assert_eq!(extract_json_uint_field(sample, "missing"), None);
    }

    #[test]
    fn find_brightdata_entry_discovers_cached_server_js() {
        let tmp = std::env::temp_dir().join(format!("agyro_hook_bd_test_{}", std::process::id()));
        let target = tmp
            .join("abc123")
            .join("node_modules")
            .join("@brightdata")
            .join("mcp")
            .join("server.js");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(&target, "// stub").unwrap();

        let found = find_brightdata_cached_entry_in(&tmp);
        let _ = std::fs::remove_dir_all(&tmp);
        assert_eq!(found, Some(target));
    }

    #[test]
    fn build_brightdata_command_sets_groups_and_entry() {
        let entry = PathBuf::from(r"C:\cache\@brightdata\mcp\server.js");
        let cmd = build_brightdata_command(Some(&entry));
        let envs: Vec<_> = cmd.get_envs().collect();
        assert!(envs
            .iter()
            .any(|(k, v)| *k == "GROUPS" && *v == Some(BRIGHTDATA_GROUPS.as_ref())));
        let args: Vec<_> = cmd.get_args().collect();
        assert_eq!(args, vec![entry.as_os_str()]);

        let fallback = build_brightdata_command(None);
        let fb_args: Vec<_> = fallback.get_args().collect();
        if cfg!(windows) {
            assert_eq!(fb_args, vec!["/C", "npx.cmd", "-y", "@brightdata/mcp"]);
        } else {
            assert_eq!(fb_args, vec!["-y", "@brightdata/mcp"]);
        }
    }
}
