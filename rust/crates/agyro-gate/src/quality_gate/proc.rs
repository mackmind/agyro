//! Subprocess runner, executable resolution, `.cmd`/`.bat` npm shim parsing, and path helpers
//! for Layer 1 Quality Gate.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use agyro_core::redact::redact_secrets;
use regex::Regex;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

pub const MAX_OUTPUT_CHARS: usize = 3_000;
#[cfg(windows)]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Options for running an async subprocess inside `quality_gate`.
#[derive(Debug, Clone)]
pub struct CmdOptions {
    pub cwd: PathBuf,
    pub timeout_ms: u64,
    pub input: Option<String>,
    pub env: Option<Vec<(String, String)>>,
}

/// Normalized result of executing a subprocess.
#[derive(Debug, Clone)]
pub struct CmdOutput {
    pub status: Option<i32>,
    pub timed_out: bool,
    pub error: Option<String>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u64,
}

pub(crate) fn home_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("USERPROFILE")
            .or_else(|| std::env::var_os("HOME"))
            .map(PathBuf::from)
    } else {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

pub(crate) fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

pub(crate) fn clip_output(text: &str, secrets: &[String]) -> String {
    let clean = redact_secrets(text.trim(), secrets);
    if clean.chars().count() <= MAX_OUTPUT_CHARS {
        return clean;
    }
    let truncated: String = clean.chars().take(MAX_OUTPUT_CHARS).collect();
    format!("{truncated}\n[... truncated ...]")
}

pub(crate) fn normalize_slashes(p: &str) -> String {
    p.replace('\\', "/")
}

pub(crate) fn relative_slash_path(base: &Path, target: &Path) -> String {
    if let Ok(rel) = target.strip_prefix(base) {
        return normalize_slashes(&rel.to_string_lossy());
    }
    let base_parts: Vec<Component<'_>> = base.components().collect();
    let target_parts: Vec<Component<'_>> = target.components().collect();
    let mut common = 0;
    while common < base_parts.len()
        && common < target_parts.len()
        && base_parts[common] == target_parts[common]
    {
        common += 1;
    }
    if common == 0 {
        return normalize_slashes(&target.to_string_lossy());
    }
    let mut rel = PathBuf::new();
    for _ in common..base_parts.len() {
        rel.push("..");
    }
    for part in &target_parts[common..] {
        rel.push(part.as_os_str());
    }
    normalize_slashes(&rel.to_string_lossy())
}

pub(crate) fn resolve_abs_path(base: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() {
        clean_path(p)
    } else {
        clean_path(&base.join(p))
    }
}

pub(crate) fn clean_path(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(comp.as_os_str());
                }
            }
            _ => out.push(comp.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        out
    }
}

/// Apply `CREATE_NO_WINDOW` on Windows subprocesses.
pub(crate) fn hide_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// Locate an executable even when the current shell PATH omits user tool directories.
pub async fn resolve_tool(name: &str, extra_candidates: &[PathBuf]) -> Option<PathBuf> {
    let name_owned = name.to_string();
    let extras = extra_candidates.to_vec();
    tokio::task::spawn_blocking(move || resolve_tool_sync(&name_owned, &extras))
        .await
        .ok()
        .flatten()
}

pub fn resolve_tool_sync(name: &str, extra_candidates: &[PathBuf]) -> Option<PathBuf> {
    let is_win = cfg!(windows);
    let mut candidates: Vec<PathBuf> = Vec::new();

    if let Ok(env_path) = std::env::var("SMART_ROUTER_TOOL_PATH") {
        let sep = if is_win { ';' } else { ':' };
        for dir in env_path.split(sep).map(str::trim).filter(|d| !d.is_empty()) {
            let dir_path = Path::new(dir);
            for file in [
                format!("{name}.exe"),
                format!("{name}.cmd"),
                format!("{name}.bat"),
                name.to_string(),
            ] {
                candidates.push(dir_path.join(file));
            }
        }
    }

    candidates.extend(extra_candidates.iter().cloned());

    if is_win {
        if let Some(home) = home_dir() {
            let local = home.join("AppData").join("Local");
            candidates.push(
                local
                    .join("Microsoft")
                    .join("WinGet")
                    .join("Links")
                    .join(format!("{name}.exe")),
            );
            candidates.push(home.join(".local").join("bin").join(format!("{name}.exe")));
            candidates.push(home.join(".local").join("bin").join(format!("{name}.cmd")));
            candidates.push(home.join(".cargo").join("bin").join(format!("{name}.exe")));
            candidates.push(
                local
                    .join("Python")
                    .join("pythoncore-3.14-64")
                    .join("Scripts")
                    .join(format!("{name}.exe")),
            );
            candidates.push(
                local
                    .join("Programs")
                    .join("Go")
                    .join("bin")
                    .join(format!("{name}.exe")),
            );
            candidates.push(home.join("go").join("bin").join(format!("{name}.exe")));
        }
        candidates.push(PathBuf::from(r"C:\Program Files\Go\bin").join(format!("{name}.exe")));
        candidates.push(PathBuf::from(r"C:\Go\bin").join(format!("{name}.exe")));
    }

    for cand in candidates {
        if !cand.as_os_str().is_empty() && cand.exists() {
            return Some(cand);
        }
    }

    let probe_bin = if is_win { "where.exe" } else { "which" };
    let mut cmd = std::process::Command::new(probe_bin);
    cmd.arg(name).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let usable: Vec<&str> = if is_win {
        lines
            .iter()
            .copied()
            .filter(|p| {
                let low = p.to_ascii_lowercase();
                low.ends_with(".exe")
                    || low.ends_with(".cmd")
                    || low.ends_with(".bat")
                    || low.ends_with(".com")
            })
            .collect()
    } else {
        lines.clone()
    };
    let list = if usable.is_empty() { &lines } else { &usable };
    list.iter().map(PathBuf::from).find(|p| p.exists())
}

fn npm_cmd_regexes() -> &'static (Option<Regex>, Option<Regex>) {
    static RE: OnceLock<(Option<Regex>, Option<Regex>)> = OnceLock::new();
    RE.get_or_init(|| {
        (
            Regex::new(r#"(?i)"%dp0%\\([^"]+\.(?:m?js|cjs))""#).ok(),
            Regex::new(r#"(?i)"%~dp0\\([^"]+\.(?:m?js|cjs))""#).ok(),
        )
    })
}

/// Extract the underlying JS script path referenced inside an npm `.cmd`/`.bat` shim on Windows.
pub fn resolve_npm_cmd_script(cmd_path: &Path) -> Option<PathBuf> {
    let txt = std::fs::read_to_string(cmd_path).ok()?;
    let dir = cmd_path.parent()?;
    let (re1, re2) = npm_cmd_regexes();
    let caps = re1
        .as_ref()
        .and_then(|r| r.captures(&txt))
        .or_else(|| re2.as_ref().and_then(|r| r.captures(&txt)))?;
    let rel = caps.get(1)?.as_str();
    let target = resolve_abs_path(dir, Path::new(rel));
    if target.exists() {
        Some(target)
    } else {
        None
    }
}

fn quote_win_arg(a: &str) -> String {
    if !a
        .chars()
        .any(|c| c.is_whitespace() || matches!(c, '"' | '&' | '|' | '<' | '>' | '^' | '(' | ')'))
    {
        return a.to_string();
    }
    format!("\"{}\"", a.replace('"', "\"\""))
}

/// Build an environment override list with `dirs` prepended to `PATH` (case-insensitive key match)
/// so `cargo clippy`, `cargo fmt`, `go vet`, and `go test` resolve sibling binaries.
pub fn env_with_tool_dirs(dirs: &[PathBuf]) -> Option<Vec<(String, String)>> {
    let list: Vec<PathBuf> = dirs
        .iter()
        .filter(|d| !d.as_os_str().is_empty())
        .map(|d| clean_path(d))
        .collect();
    if list.is_empty() {
        return None;
    }
    let sep = if cfg!(windows) { ";" } else { ":" };
    let (path_key, base) = std::env::vars()
        .find(|(k, _)| k.eq_ignore_ascii_case("PATH"))
        .unwrap_or_else(|| ("PATH".to_string(), String::new()));

    let mut seen: HashSet<String> = base
        .split(sep)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
        .collect();
    let mut prepend: Vec<String> = Vec::new();
    for d in list {
        let s = d.to_string_lossy().to_string();
        if seen.insert(s.to_lowercase()) {
            prepend.push(s);
        }
    }
    if prepend.is_empty() {
        return None;
    }
    if !base.is_empty() {
        prepend.push(base);
    }
    Some(vec![(path_key, prepend.join(sep))])
}

/// Run an external command asynchronously with `CREATE_NO_WINDOW`, timeout, optional stdin,
/// and Windows `.cmd`/`.bat` shim handling.
pub async fn run_cmd_async(bin: &Path, args: &[String], opts: &CmdOptions) -> CmdOutput {
    let started = Instant::now();
    let bin_str = bin.to_string_lossy().to_string();
    let is_cmd_shim = cfg!(windows) && {
        let low = bin_str.to_ascii_lowercase();
        low.ends_with(".cmd") || low.ends_with(".bat")
    };

    let mut cmd = if is_cmd_shim {
        let bin_clone = bin.to_path_buf();
        let node_script = tokio::task::spawn_blocking(move || resolve_npm_cmd_script(&bin_clone))
            .await
            .ok()
            .flatten();
        if let Some(script) = node_script {
            let mut c = Command::new("node");
            c.arg(script).args(args);
            c
        } else {
            let mut parts = Vec::with_capacity(args.len() + 1);
            parts.push(quote_win_arg(&bin_str));
            for a in args {
                parts.push(quote_win_arg(a));
            }
            let cmd_line = format!("\"{}\"", parts.join(" "));
            let mut c = Command::new("cmd.exe");
            c.args(["/d", "/s", "/c"]);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                c.as_std_mut().raw_arg(cmd_line);
            }
            #[cfg(not(windows))]
            {
                c.arg(cmd_line);
            }
            c
        }
    } else {
        let mut c = Command::new(bin);
        c.args(args);
        c
    };

    cmd.current_dir(&opts.cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if opts.input.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    if let Some(envs) = &opts.env {
        for (k, v) in envs {
            cmd.env(k, v);
        }
    }
    hide_window(&mut cmd);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return CmdOutput {
                status: None,
                timed_out: false,
                error: Some(e.to_string()),
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: elapsed_ms(started),
            };
        }
    };

    if let Some(input_text) = opts.input.clone() {
        if let Some(mut stdin) = child.stdin.take() {
            tokio::spawn(async move {
                if stdin.write_all(input_text.as_bytes()).await.is_ok() {
                    drop(stdin);
                }
            });
        }
    }

    let timeout_dur = Duration::from_millis(opts.timeout_ms.max(100));
    match tokio::time::timeout(timeout_dur, child.wait_with_output()).await {
        Ok(Ok(output)) => CmdOutput {
            status: output.status.code(),
            timed_out: false,
            error: None,
            stdout: String::from_utf8_lossy(&output.stdout).trim().to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
            duration_ms: elapsed_ms(started),
        },
        Ok(Err(e)) => CmdOutput {
            status: None,
            timed_out: false,
            error: Some(e.to_string()),
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: elapsed_ms(started),
        },
        Err(_) => CmdOutput {
            status: None,
            timed_out: true,
            error: Some(format!("command timed out after {} ms", opts.timeout_ms)),
            stdout: String::new(),
            stderr: String::new(),
            duration_ms: elapsed_ms(started),
        },
    }
}
