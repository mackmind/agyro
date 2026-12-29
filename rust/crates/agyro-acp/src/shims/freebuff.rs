//! Native Rust Freebuff MCP-to-ACP adapter backed by [`super::freebuff_mcp`].

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, Mutex};
use tokio_util::sync::CancellationToken;

pub use super::freebuff_mcp::{is_auth_error_text, strip_progress_instruction};
use super::freebuff_mcp::{
    reply_err, reply_ok, send_chunk, send_heartbeat, unsupported_tool_re, BridgeSession, McpClient,
    PendingMap,
};
use super::{env_get, spawn_guarded_child, ExitEvent, TransportHandle};

const WATCH_INTERVAL_MS: u64 = 20_000;
const WATCH_MAX_ITERS: usize = 120;
const TERMINAL_STATES: &[&str] = &[
    "completed",
    "done",
    "succeeded",
    "failed",
    "error",
    "cancelled",
];

fn spawn_heartbeat_task(
    tx_out: mpsc::UnboundedSender<String>,
    sid: String,
    turn_id: Option<String>,
    token: CancellationToken,
) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(WATCH_INTERVAL_MS));
        interval.tick().await;
        loop {
            tokio::select! {
                () = token.cancelled() => break,
                _ = interval.tick() => {
                    send_heartbeat(&tx_out, &sid, turn_id.as_deref(), None);
                }
            }
        }
    });
}

async fn run_prompt_turn(
    mcp: &Arc<McpClient>,
    sessions: &Arc<Mutex<HashMap<String, BridgeSession>>>,
    tx_out: &mpsc::UnboundedSender<String>,
    sid: &str,
    fb_session_id: &str,
    prompt_text: &str,
) -> Result<Value, String> {
    let hb_stop = CancellationToken::new();
    let queued = mcp
        .call_tool(
            "send_message",
            json!({ "sessionId": fb_session_id, "text": prompt_text }),
        )
        .await;

    match queued {
        Ok(q) => {
            let Some(tid) = q
                .get("turnId")
                .and_then(Value::as_str)
                .map(ToString::to_string)
            else {
                return Ok(q);
            };
            {
                let mut g = sessions.lock().await;
                if let Some(sess) = g.get_mut(sid) {
                    sess.active_turn_id = Some(tid.clone());
                }
            }
            spawn_heartbeat_task(
                tx_out.clone(),
                sid.to_string(),
                Some(tid.clone()),
                hb_stop.clone(),
            );

            let mut after_sequence: i64 = 0;
            let mut finished: Option<Value> = None;
            for _ in 0..WATCH_MAX_ITERS {
                let snap = match mcp
                    .call_tool(
                        "watch_turn",
                        json!({ "turnId": tid, "afterSequence": after_sequence, "timeoutMs": WATCH_INTERVAL_MS }),
                    )
                    .await
                {
                    Ok(v) => v,
                    Err(e) => {
                        hb_stop.cancel();
                        return Err(e);
                    }
                };
                if let Some(last_seq) = snap.get("lastSequence").and_then(Value::as_i64) {
                    if last_seq > after_sequence {
                        after_sequence = last_seq;
                    }
                } else if let Some(last_seq) = snap
                    .get("events")
                    .and_then(Value::as_array)
                    .and_then(|evs| evs.last())
                    .and_then(|e| e.get("sequence"))
                    .and_then(Value::as_i64)
                {
                    if last_seq > after_sequence {
                        after_sequence = last_seq;
                    }
                }
                let state_str = snap
                    .get("state")
                    .or_else(|| snap.get("status"))
                    .and_then(Value::as_str)
                    .unwrap_or("running");
                send_heartbeat(tx_out, sid, Some(&tid), Some(state_str));
                if let Some(events) = snap.get("events").and_then(Value::as_array) {
                    for ev in events {
                        let ev_type = ev.get("type").and_then(Value::as_str).unwrap_or("");
                        if ev_type == "assistant_delta" || ev_type == "text" {
                            let txt = ev
                                .get("delta")
                                .or_else(|| ev.get("text"))
                                .or_else(|| ev.get("content").and_then(|c| c.get("text")))
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            send_chunk(tx_out, sid, txt);
                        }
                    }
                }
                if TERMINAL_STATES.contains(&state_str.to_lowercase().as_str()) {
                    finished = Some(snap);
                    break;
                }
            }
            hb_stop.cancel();
            match finished {
                Some(v) => Ok(v),
                None => mcp
                    .call_tool("get_turn", json!({ "turnId": tid }))
                    .await
                    .or_else(|_| Ok(json!({ "state": "failed", "error": "watch_turn exhausted" }))),
            }
        }
        Err(e) => {
            if is_auth_error_text(&e) {
                return Err(format!("not signed in: {e}"));
            }
            if !unsupported_tool_re().is_some_and(|r| r.is_match(&e)) {
                return Err(e);
            }
            spawn_heartbeat_task(tx_out.clone(), sid.to_string(), None, hb_stop.clone());
            let res = mcp
                .call_tool(
                    "run_turn",
                    json!({ "sessionId": fb_session_id, "text": prompt_text }),
                )
                .await;
            hb_stop.cancel();
            res
        }
    }
}

async fn handle_acp_message(
    msg: Value,
    mcp: Arc<McpClient>,
    sessions: Arc<Mutex<HashMap<String, BridgeSession>>>,
    tx_out: mpsc::UnboundedSender<String>,
    default_cwd: String,
) {
    let id = msg.get("id").cloned();
    let method = msg
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    let result: Result<Option<Value>, (i64, String)> = match method.as_str() {
        "initialize" => handle_initialize(&mcp).await,
        "session/new" => handle_session_new(&mcp, &sessions, &params, &default_cwd).await,
        "session/set_model" | "session/set_mode" | "session/set_config_option" => {
            Err((-32601, format!("{method} not supported by Freebuff bridge")))
        }
        "session/prompt" => handle_session_prompt(&mcp, &sessions, &tx_out, &params).await,
        "session/cancel" => {
            let sid = params
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let tid = sessions
                .lock()
                .await
                .get(sid)
                .and_then(|s| s.active_turn_id.clone());
            if let Some(t) = tid {
                let _err = mcp
                    .call_tool("stop_turn", json!({ "turnId": t }))
                    .await
                    .err();
            }
            Ok(None)
        }
        "session/close" => {
            let sid = params
                .get("sessionId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let tid = sessions
                .lock()
                .await
                .remove(sid)
                .and_then(|s| s.active_turn_id);
            if let Some(t) = tid {
                let _err = mcp
                    .call_tool("stop_turn", json!({ "turnId": t }))
                    .await
                    .err();
            }
            Ok(Some(json!({})))
        }
        _ => {
            if id.is_some() {
                Err((-32601, format!("Method not found: {method}")))
            } else {
                Ok(None)
            }
        }
    };

    match result {
        Ok(Some(val)) => {
            if let Some(req_id) = id {
                reply_ok(&tx_out, &req_id, val);
            }
        }
        Ok(None) => {}
        Err((code, message)) => {
            if let Some(req_id) = id {
                reply_err(&tx_out, &req_id, code, &message);
            } else {
                eprintln!("[freebuff-shim] {message}");
            }
        }
    }
}

async fn handle_initialize(mcp: &Arc<McpClient>) -> Result<Option<Value>, (i64, String)> {
    mcp.ensure_ready().await.map_err(|e| (-32000, e))?;
    match tokio::time::timeout(
        Duration::from_secs(3),
        mcp.call_tool("freebuff_status", json!({})),
    )
    .await
    {
        Ok(Ok(st)) => {
            let auth_field = st
                .get("authorization")
                .and_then(Value::as_str)
                .unwrap_or("");
            let signed_out = st.get("authenticated").and_then(Value::as_bool) == Some(false)
                || st.get("signedIn").and_then(Value::as_bool) == Some(false)
                || auth_field == "unauthenticated"
                || auth_field == "expired";
            if signed_out {
                return Err((
                    -32000,
                    "not signed in (freebuff CLI session expired or unauthenticated)".to_string(),
                ));
            }
        }
        Ok(Err(e)) if is_auth_error_text(&e) => return Err((-32000, e)),
        Ok(Err(_)) | Err(_) => {}
    }
    Ok(Some(json!({
        "protocolVersion": 1,
        "agentInfo": { "name": "freebuff-acp-shim", "version": env!("CARGO_PKG_VERSION") },
        "agentCapabilities": {
            "promptCapabilities": { "image": false, "audio": false, "embeddedContext": false },
            "loadSession": false
        }
    })))
}

async fn handle_session_new(
    mcp: &Arc<McpClient>,
    sessions: &Arc<Mutex<HashMap<String, BridgeSession>>>,
    params: &Value,
    default_cwd: &str,
) -> Result<Option<Value>, (i64, String)> {
    let cwd = params
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_cwd);
    let created = mcp
        .call_tool("create_thread", json!({ "cwd": cwd }))
        .await
        .map_err(|e| (-32000, e))?;
    let sid = created
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| (-32000, "create_thread returned no sessionId".to_string()))?
        .to_string();
    sessions.lock().await.insert(
        sid.clone(),
        BridgeSession {
            fb_session_id: sid.clone(),
            active_turn_id: None,
        },
    );
    Ok(Some(json!({ "sessionId": sid })))
}

async fn handle_session_prompt(
    mcp: &Arc<McpClient>,
    sessions: &Arc<Mutex<HashMap<String, BridgeSession>>>,
    tx_out: &mpsc::UnboundedSender<String>,
    params: &Value,
) -> Result<Option<Value>, (i64, String)> {
    let sid = params
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let Some(fb_sid) = sessions
        .lock()
        .await
        .get(&sid)
        .map(|s| s.fb_session_id.clone())
    else {
        return Err((-32602, "Unknown ACP sessionId".to_string()));
    };
    let raw_prompt = params
        .get("prompt")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    let prompt_text = strip_progress_instruction(&raw_prompt);
    if prompt_text.is_empty() {
        return Err((-32602, "Empty prompt".to_string()));
    }
    let turn = run_prompt_turn(mcp, sessions, tx_out, &sid, &fb_sid, &prompt_text)
        .await
        .map_err(|e| (-32000, e))?;

    if let Some(tid) = turn.get("turnId").and_then(Value::as_str) {
        if let Some(sess) = sessions.lock().await.get_mut(&sid) {
            sess.active_turn_id = Some(tid.to_string());
        }
    }
    let state_lc = turn
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    if state_lc == "failed" || state_lc == "error" {
        let err_msg = turn
            .get("error")
            .or_else(|| turn.get("result").and_then(|r| r.get("error")))
            .or_else(|| turn.get("message"))
            .and_then(Value::as_str)
            .unwrap_or("Freebuff turn failed");
        let formatted = if is_auth_error_text(err_msg) {
            format!("not signed in: {err_msg}")
        } else {
            err_msg.to_string()
        };
        return Err((-32000, formatted));
    }
    let output = turn
        .get("result")
        .and_then(|r| r.get("output"))
        .or_else(|| turn.get("output"))
        .or_else(|| turn.get("message"))
        .and_then(Value::as_str)
        .or_else(|| turn.as_str())
        .unwrap_or("");
    send_chunk(tx_out, &sid, output);
    Ok(Some(json!({
        "stopReason": if state_lc == "cancelled" { "cancelled" } else { "end_turn" }
    })))
}

/// Spawn `node.exe <FREEBUFF_MCP_CLI> serve` natively inside a Job Object and
/// run the MCP-to-ACP translation loop in-process.
pub async fn spawn_freebuff_transport(
    node_path: &str,
    cwd: &Path,
    mut env: BTreeMap<String, String>,
    grace_ms: u64,
) -> Result<TransportHandle, String> {
    let mcp_cli = env_get(&env, "FREEBUFF_MCP_CLI")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("freebuff-mcp")
        .to_string();
    env.entry("FREEBUFF_MCP_CLI_MODE".to_string())
        .or_insert_with(|| "pty".to_string());
    if let Some(iso_home) = env_get(&env, "FREEBUFF_ISOLATED_HOME").map(ToString::to_string) {
        if !iso_home.trim().is_empty() {
            env.insert("USERPROFILE".to_string(), iso_home.clone());
            env.insert("HOME".to_string(), iso_home);
        }
    }

    let args = vec![mcp_cli, "serve".to_string()];
    let (mut child, job) = spawn_guarded_child(Path::new(node_path), &args, cwd, &env)?;
    let child_pid = child.id();

    let (tx_in, mut rx_in) = mpsc::unbounded_channel::<String>();
    let (tx_out, rx_out) = mpsc::unbounded_channel::<String>();
    let (tx_stderr, rx_stderr) = mpsc::unbounded_channel::<String>();
    let (tx_exit, rx_exit) = oneshot::channel::<ExitEvent>();
    let (tx_mcp_in, mut rx_mcp_in) = mpsc::unbounded_channel::<String>();
    let shutdown_token = CancellationToken::new();

    if let Some(mut stdin) = child.stdin.take() {
        tokio::spawn(async move {
            while let Some(line) = rx_mcp_in.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err()
                    || (!line.ends_with('\n') && stdin.write_all(b"\n").await.is_err())
                    || stdin.flush().await.is_err()
                {
                    break;
                }
            }
            let _shutdown_err = stdin.shutdown().await.err();
        });
    }

    let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
    if let Some(stdout) = child.stdout.take() {
        let pending_clone = pending.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
                    continue;
                };
                if let Some(id) = msg.get("id").and_then(Value::as_u64) {
                    let sender = pending_clone.lock().await.remove(&id);
                    if let Some(tx) = sender {
                        let res = if let Some(err) = msg.get("error") {
                            Err(err
                                .get("message")
                                .and_then(Value::as_str)
                                .map(ToString::to_string)
                                .unwrap_or_else(|| err.to_string()))
                        } else {
                            Ok(msg.get("result").cloned().unwrap_or(Value::Null))
                        };
                        let _sent = tx.send(res);
                    }
                }
            }
        });
    }

    if let Some(mut stderr) = child.stderr.take() {
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match stderr.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk =
                            format!("[freebuff-mcp] {}", String::from_utf8_lossy(&buf[..n]));
                        if tx_stderr.send(chunk).is_err() {
                            break;
                        }
                    }
                }
            }
        });
    }

    let mcp = Arc::new(McpClient {
        tx_in: tx_mcp_in,
        pending: pending.clone(),
        next_id: Mutex::new(1),
        initialized: Mutex::new(false),
    });
    let sessions: Arc<Mutex<HashMap<String, BridgeSession>>> = Arc::new(Mutex::new(HashMap::new()));
    let default_cwd = cwd.to_string_lossy().into_owned();
    let token_loop = shutdown_token.clone();
    let tx_out_loop = tx_out.clone();

    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = token_loop.cancelled() => break,
                maybe_line = rx_in.recv() => {
                    let Some(line) = maybe_line else { break; };
                    let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else { continue; };
                    let (mcp_c, sess_c, out_c, cwd_c) = (mcp.clone(), sessions.clone(), tx_out_loop.clone(), default_cwd.clone());
                    tokio::spawn(async move { handle_acp_message(msg, mcp_c, sess_c, out_c, cwd_c).await; });
                }
            }
        }
    });

    let token_exit = shutdown_token.clone();
    tokio::spawn(async move {
        let code = child.wait().await.ok().and_then(|s| s.code());
        for (_, tx) in pending.lock().await.drain() {
            let _sent = tx.send(Err(format!(
                "freebuff-mcp exited (code {})",
                code.map_or_else(|| "unknown".to_string(), |c| c.to_string())
            )));
        }
        token_exit.cancel();
        let _sent = tx_exit.send(ExitEvent {
            code,
            spawn_error: None,
        });
    });

    Ok(TransportHandle {
        tx_in,
        rx_out,
        rx_stderr,
        rx_exit,
        job: Some(job),
        shutdown_token,
        child_pid,
        grace_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_progress_instruction_block() {
        let raw = "Do the task\n\nPlik postępu: D:\\runs\\p.md\nAktualizuj w nim sekcję \"## Checklist\" po każdym kroku.\nDone";
        assert_eq!(strip_progress_instruction(raw), "Do the task\nDone");
    }

    #[test]
    fn detects_auth_errors() {
        assert!(is_auth_error_text("Error: not signed in to Freebuff"));
        assert!(is_auth_error_text("HTTP 401 unauthorized"));
        assert!(is_auth_error_text("session expired, please sign in"));
        assert!(!is_auth_error_text("syntax error in main.rs"));
    }
}
