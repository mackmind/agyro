//! Native Rust Dirac Gemini-4 ACP shim.
//!
//! Preflight checks, stale lock cleanup, `Proposed Plan` mirroring, and spawning
//! backed by [`super::dirac_proxy`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

pub use super::dirac_proxy::{
    clean_gemini_schema, parse_extra_tools, start_gemini_adapter, transform_gemini_request_body,
    DiracProxyHandle,
};
use super::{attach_child_stdio, env_get, resolve_home_dir, spawn_guarded_child, TransportHandle};

const DEFAULT_UPSTREAM_TIMEOUT_MS: u64 = 120_000;

fn proposed_plan_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)proposed\s*plan").ok())
        .as_ref()
}

/// Extract plan text from Dirac `Proposed Plan` or `respond(plan|complete)` tool updates.
pub fn extract_proposed_plan_text(update: &Value) -> String {
    let title = update.get("title").and_then(Value::as_str).unwrap_or("");
    let raw_input = update.get("rawInput").and_then(Value::as_object);
    let is_plan_tool = proposed_plan_re().is_some_and(|r| r.is_match(title))
        || raw_input.is_some_and(|ri| {
            ri.get("tool").and_then(Value::as_str) == Some("respond")
                && matches!(
                    ri.get("operation").and_then(Value::as_str),
                    Some("plan") | Some("complete")
                )
        });
    if !is_plan_tool {
        return String::new();
    }
    if let Some(text) = raw_input
        .and_then(|ri| ri.get("text"))
        .and_then(Value::as_str)
    {
        if !text.trim().is_empty() {
            return text.to_string();
        }
    }
    if let Some(content) = update.get("content").and_then(Value::as_array) {
        let mut parts = Vec::new();
        for item in content {
            if let Some(text) = item.get("text").and_then(Value::as_str) {
                if !text.trim().is_empty() {
                    parts.push(text);
                }
            } else if let Some(text) = item
                .get("content")
                .and_then(|c| c.get("text"))
                .and_then(Value::as_str)
            {
                if !text.trim().is_empty() {
                    parts.push(text);
                }
            }
        }
        if !parts.is_empty() {
            return parts.join("\n");
        }
    }
    if let Some(raw_out) = update.get("rawOutput") {
        if let Some(text) = raw_out.as_str() {
            if !text.trim().is_empty() {
                return text.to_string();
            }
        } else if let Some(text) = raw_out.get("text").and_then(Value::as_str) {
            if !text.trim().is_empty() {
                return text.to_string();
            }
        }
    }
    String::new()
}

/// Stateful line interceptor mirroring Dirac `Proposed Plan` payloads into `agent_message_chunk`.
#[derive(Default)]
pub struct PlanMirrorState {
    current_session_id: Option<String>,
    turn_agent_text: String,
    pending_plan_text: String,
}

impl PlanMirrorState {
    fn reset_turn(&mut self) {
        self.turn_agent_text.clear();
        self.pending_plan_text.clear();
    }

    pub fn process_line(&mut self, line: String, tx_out: &mpsc::UnboundedSender<String>) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            let _sent = tx_out.send(line);
            return;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            let _sent = tx_out.send(line);
            return;
        };
        let has_id = msg.get("id").is_some_and(|v| !v.is_null());
        let has_method = msg.get("method").and_then(Value::as_str).is_some();

        if has_id && !has_method {
            if let Some(sid) = msg
                .get("result")
                .and_then(|r| r.get("sessionId"))
                .and_then(Value::as_str)
            {
                self.current_session_id = Some(sid.to_string());
            }
            if msg
                .get("result")
                .and_then(Value::as_object)
                .is_some_and(|r| r.contains_key("stopReason"))
            {
                self.flush_pending_plan(tx_out);
                let _sent = tx_out.send(line);
                self.reset_turn();
                return;
            }
            if msg.get("error").is_some_and(|e| !e.is_null()) {
                let _sent = tx_out.send(line);
                self.reset_turn();
                return;
            }
        }

        let _sent = tx_out.send(line);

        if msg.get("method").and_then(Value::as_str) == Some("session/update") {
            if let Some(sid) = msg
                .get("params")
                .and_then(|p| p.get("sessionId"))
                .and_then(Value::as_str)
            {
                self.current_session_id = Some(sid.to_string());
            }
            if let Some(u) = msg.get("params").and_then(|p| p.get("update")) {
                match u.get("sessionUpdate").and_then(Value::as_str) {
                    Some("agent_message_chunk") => {
                        if u.get("content")
                            .and_then(|c| c.get("type"))
                            .and_then(Value::as_str)
                            == Some("text")
                        {
                            if let Some(text) = u
                                .get("content")
                                .and_then(|c| c.get("text"))
                                .and_then(Value::as_str)
                            {
                                self.turn_agent_text.push_str(text);
                            }
                        }
                    }
                    Some("tool_call") | Some("tool_call_update") => {
                        let plan = extract_proposed_plan_text(u);
                        if !plan.is_empty() {
                            self.pending_plan_text = plan;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    fn flush_pending_plan(&self, tx_out: &mpsc::UnboundedSender<String>) {
        let plan = self.pending_plan_text.trim();
        if plan.is_empty() {
            return;
        }
        let agent = self.turn_agent_text.trim();
        if !agent.is_empty() && agent.contains(plan) {
            return;
        }
        let text_to_emit = if agent.is_empty() {
            self.pending_plan_text.clone()
        } else {
            format!("\n\n{}", self.pending_plan_text)
        };
        let synthetic = json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": self.current_session_id,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": text_to_emit }
                }
            }
        });
        if let Ok(serialized) = serde_json::to_string(&synthetic) {
            let _sent = tx_out.send(serialized);
        }
    }
}

#[cfg(windows)]
fn is_pid_alive(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    const STILL_ACTIVE: u32 = 259;

    // SAFETY: `OpenProcess` accepts scalar access flags and a PID, returning a handle or NULL.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return std::io::Error::last_os_error().raw_os_error() == Some(ERROR_ACCESS_DENIED as i32);
    }
    let mut exit_code: u32 = 0;
    // SAFETY: `handle` is valid and `exit_code` points to initialized stack memory.
    let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
    // SAFETY: `handle` is owned by this function and closed exactly once.
    let closed = unsafe { CloseHandle(handle) };
    debug_assert_ne!(closed, 0);
    ok != 0 && exit_code == STILL_ACTIVE
}

#[cfg(not(windows))]
fn is_pid_alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Remove stale `.lock` directories in `<dirac_dir>/data/logs`.
pub fn clean_stale_locks_sync(dirac_dir: &Path) {
    let logs_dir = dirac_dir.join("data").join("logs");
    let Ok(entries) = std::fs::read_dir(&logs_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".lock") {
            continue;
        }
        let lock_dir = entry.path();
        let owner_path = lock_dir.join("owner.json");
        let should_remove = match std::fs::read_to_string(&owner_path) {
            Err(_) => true,
            Ok(raw) if raw.trim().is_empty() => true,
            Ok(raw) => match serde_json::from_str::<Value>(&raw) {
                Err(_) => true,
                Ok(owner) => match owner.get("pid").and_then(Value::as_i64) {
                    Some(pid) if pid > 0 => u32::try_from(pid).map_or(true, |u| !is_pid_alive(u)),
                    _ => true,
                },
            },
        };
        if should_remove {
            if let Err(err) = std::fs::remove_dir_all(&lock_dir) {
                eprintln!(
                    "[dirac-shim] warning: failed to remove stale lock {}: {err}",
                    lock_dir.display()
                );
            }
        }
    }
}

/// Spawn Dirac natively with stale lock cleanup, loopback Gemini-4 proxy, and plan mirroring.
pub async fn spawn_dirac_transport(
    node_path: &str,
    extra_args: &[String],
    cwd: &Path,
    mut env: BTreeMap<String, String>,
    grace_ms: u64,
) -> Result<TransportHandle, String> {
    let cli_script = env_get(&env, "DIRAC_CLI_SCRIPT")
        .unwrap_or("dirac-cli")
        .to_string();
    if !tokio::fs::try_exists(&cli_script).await.unwrap_or(false) {
        return Err(format!("dirac cli.mjs not found: {cli_script}"));
    }
    let provider = env_get(&env, "DIRAC_PROVIDER").unwrap_or("").to_string();
    if provider == "gemini" && !env_get(&env, "DIRAC_API_KEY").is_some_and(|k| !k.is_empty()) {
        return Err("Missing DIRAC_API_KEY (set GEMINI_API_KEY in user env)".to_string());
    }
    let dirac_dir = env_get(&env, "DIRAC_DIR")
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| resolve_home_dir(&env).join(".dirac-router"));

    let dirac_dir_for_clean = dirac_dir.clone();
    let _join_err =
        tokio::task::spawn_blocking(move || clean_stale_locks_sync(&dirac_dir_for_clean))
            .await
            .err();
    let _mkdir_err = tokio::fs::create_dir_all(&dirac_dir).await.err();

    env.insert(
        "DIRAC_DIR".to_string(),
        dirac_dir.to_string_lossy().into_owned(),
    );
    env.entry("DIRAC_NO_AUTO_UPDATE".to_string())
        .or_insert_with(|| "1".to_string());
    env.entry("DIRAC_NO_EMOJI".to_string())
        .or_insert_with(|| "1".to_string());

    let shutdown_token = CancellationToken::new();
    if provider == "gemini" && env_get(&env, "DIRAC_GEMINI_ADAPTER") != Some("0") {
        let upstream = env_get(&env, "DIRAC_BASE_URL")
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("https://generativelanguage.googleapis.com")
            .to_string();
        let extra_tools = parse_extra_tools(env_get(&env, "DIRAC_GEMINI_EXTRA_TOOLS"));
        let ttfb_ms = env_get(&env, "DIRAC_UPSTREAM_TIMEOUT_MS")
            .and_then(|s| s.parse::<u64>().ok())
            .filter(|&v| v > 0)
            .unwrap_or(DEFAULT_UPSTREAM_TIMEOUT_MS);
        let proxy =
            start_gemini_adapter(upstream, extra_tools, ttfb_ms, shutdown_token.clone()).await?;
        env.insert("DIRAC_BASE_URL".to_string(), proxy.url);
    }

    let mut dirac_args = Vec::with_capacity(extra_args.len() + 2);
    dirac_args.push(cli_script);
    if !extra_args.iter().any(|a| a == "--acp") {
        dirac_args.push("--acp".to_string());
    }
    dirac_args.extend(extra_args.iter().cloned());

    let (child, job) = spawn_guarded_child(Path::new(node_path), &dirac_args, cwd, &env)?;
    let mut plan_state = PlanMirrorState::default();
    Ok(attach_child_stdio(
        child,
        job,
        shutdown_token,
        grace_ms,
        move |line, tx| plan_state.process_line(line, tx),
    ))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::StatusCode;
    use axum::response::Response;
    use axum::routing::any;
    use axum::Router;
    use tokio::net::TcpListener;

    use super::*;

    #[test]
    fn clean_gemini_schema_strips_fsm_keys_recursively() {
        let input = json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "pattern": "^[a-z]+$", "minLength": 1 },
                "count": { "type": "integer", "minimum": 0, "maximum": 100 },
                "items": { "type": "array", "minItems": 1, "maxItems": 5, "items": { "type": "string", "pattern": "foo" } }
            }
        });
        let cleaned = clean_gemini_schema(&input);
        assert!(cleaned["properties"]["name"].get("pattern").is_none());
        assert_eq!(cleaned["properties"]["name"]["minLength"], 1);
        assert!(cleaned["properties"]["count"].get("minimum").is_none());
        assert!(cleaned["properties"]["count"].get("maximum").is_none());
        assert!(cleaned["properties"]["items"].get("minItems").is_none());
        assert!(cleaned["properties"]["items"].get("maxItems").is_none());
        assert!(cleaned["properties"]["items"]["items"]
            .get("pattern")
            .is_none());
    }

    #[test]
    fn transform_gemini_body_injects_extra_tools_and_server_side_flag() {
        let body = json!({
            "tools": [{
                "functionDeclarations": [{
                    "name": "read_file",
                    "parameters": { "type": "object", "pattern": ".*" },
                    "parametersJsonSchema": { "type": "integer", "minimum": 1 }
                }]
            }]
        })
        .to_string();
        let out = transform_gemini_request_body(&body, &parse_extra_tools(None)).unwrap();
        let parsed: Value = serde_json::from_str(&out).unwrap();
        assert!(parsed["tools"][0]["functionDeclarations"][0]["parameters"]
            .get("pattern")
            .is_none());
        assert!(
            parsed["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"]
                .get("minimum")
                .is_none()
        );
        let tools = parsed["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t.get("urlContext").is_some()));
        assert!(tools.iter().any(|t| t.get("codeExecution").is_some()));
        assert_eq!(
            parsed["toolConfig"]["includeServerSideToolInvocations"],
            true
        );
    }

    #[test]
    fn extract_proposed_plan_text_handles_all_formats() {
        assert_eq!(
            extract_proposed_plan_text(
                &json!({ "title": "Proposed Plan", "rawInput": { "text": "Step 1: edit file" } })
            ),
            "Step 1: edit file"
        );
        assert_eq!(
            extract_proposed_plan_text(&json!({
                "title": "other",
                "rawInput": { "tool": "respond", "operation": "plan" },
                "content": [{ "text": "Line A" }, { "content": { "text": "Line B" } }]
            })),
            "Line A\nLine B"
        );
        assert_eq!(
            extract_proposed_plan_text(&json!({
                "rawInput": { "tool": "respond", "operation": "complete" },
                "rawOutput": { "text": "Done summary" }
            })),
            "Done summary"
        );
        assert_eq!(
            extract_proposed_plan_text(
                &json!({ "title": "read_file", "rawInput": { "path": "a.rs" } })
            ),
            ""
        );
    }

    #[test]
    fn plan_mirror_emits_synthetic_chunk_before_stop_reason() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut st = PlanMirrorState::default();
        st.process_line(
            json!({"jsonrpc":"2.0","id":2,"result":{"sessionId":"s1"}}).to_string(),
            &tx,
        );
        st.process_line(json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s1","update":{"sessionUpdate":"tool_call","title":"Proposed Plan","rawInput":{"text":"My plan text"}}}}).to_string(), &tx);
        st.process_line(
            json!({"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}).to_string(),
            &tx,
        );

        let mut lines = Vec::new();
        while let Ok(l) = rx.try_recv() {
            lines.push(l);
        }
        assert_eq!(lines.len(), 4);
        let synth: Value = serde_json::from_str(&lines[2]).unwrap();
        assert_eq!(
            synth["params"]["update"]["sessionUpdate"],
            "agent_message_chunk"
        );
        assert_eq!(synth["params"]["update"]["content"]["text"], "My plan text");
    }

    #[tokio::test]
    async fn gemini_proxy_rewrites_and_forwards_upstream() {
        let captured = Arc::new(tokio::sync::Mutex::new(String::new()));
        let cap_clone = captured.clone();
        let mock_app = Router::new().fallback(any(move |req: axum::extract::Request| {
            let cap = cap_clone.clone();
            async move {
                let bytes = axum::body::to_bytes(req.into_body(), 1024 * 1024)
                    .await
                    .unwrap_or_default();
                *cap.lock().await = String::from_utf8_lossy(&bytes).into_owned();
                let chunk = axum::body::Bytes::from_static(br#"{"ok":true}"#);
                let stream = futures_util::stream::once(async move {
                    Ok::<axum::body::Bytes, std::io::Error>(chunk)
                });
                Response::builder()
                    .status(StatusCode::OK)
                    .header("content-type", "application/json")
                    .body(Body::from_stream(stream))
                    .unwrap()
            }
        }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });

        let shutdown = CancellationToken::new();
        let proxy = start_gemini_adapter(
            format!("http://127.0.0.1:{port}"),
            parse_extra_tools(None),
            5000,
            shutdown.clone(),
        )
        .await
        .unwrap();
        let resp = reqwest::Client::new()
            .post(format!("{}/v1beta/models/gemini:generateContent", proxy.url))
            .body(json!({"tools":[{"functionDeclarations":[{"name":"t","parameters":{"type":"string","pattern":"^a"}}]}]}).to_string())
            .send().await.unwrap();
        assert_eq!(resp.status(), 200);
        let seen: Value = serde_json::from_str(&captured.lock().await).unwrap();
        assert!(seen["tools"][0]["functionDeclarations"][0]["parameters"]
            .get("pattern")
            .is_none());
        assert_eq!(seen["toolConfig"]["includeServerSideToolInvocations"], true);
        shutdown.cancel();
    }

    #[test]
    fn clean_stale_locks_removes_dead_or_empty_and_keeps_current_pid() {
        let tmp = tempfile::tempdir().unwrap();
        let logs = tmp.path().join("data").join("logs");
        let (empty_lock, dead_lock, alive_lock) = (
            logs.join("empty.lock"),
            logs.join("dead.lock"),
            logs.join("alive.lock"),
        );
        for d in [&empty_lock, &dead_lock, &alive_lock] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(dead_lock.join("owner.json"), r#"{"pid":999999}"#).unwrap();
        std::fs::write(
            alive_lock.join("owner.json"),
            format!(r#"{{"pid":{}}}"#, std::process::id()),
        )
        .unwrap();
        clean_stale_locks_sync(tmp.path());
        assert!(!empty_lock.exists() && !dead_lock.exists() && alive_lock.exists());
    }
}
