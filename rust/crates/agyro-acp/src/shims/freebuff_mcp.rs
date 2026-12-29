//! MCP JSON-RPC client and prompt helpers for the native Freebuff shim.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use regex::Regex;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot, Mutex};

/// Pending MCP request map keyed by JSON-RPC numeric ID.
pub(crate) type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

fn auth_error_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r"(?i)\b(not signed in|sign in|unauthenticated|unauthorized|login required|session expired|auth.*invalid|401)\b",
        )
        .ok()
    })
    .as_ref()
}

fn progress_strip_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new("\n\nPlik postępu:[^\n]+\nAktualizuj w nim sekcję \"## Checklist\"[^\n]+").ok()
    })
    .as_ref()
}

pub(crate) fn unsupported_tool_re() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)unknown tool|not found|-32601|method not found").ok())
        .as_ref()
}

/// Return `true` if `msg` describes an authentication / signed-out error.
pub fn is_auth_error_text(msg: &str) -> bool {
    auth_error_re().is_some_and(|r| r.is_match(msg))
}

/// Remove the router's out-of-workspace `Plik postępu:` checklist instruction.
pub fn strip_progress_instruction(raw_prompt: &str) -> String {
    match progress_strip_re() {
        Some(re) => re.replace_all(raw_prompt, "").trim().to_string(),
        None => raw_prompt.trim().to_string(),
    }
}

pub(crate) struct BridgeSession {
    pub fb_session_id: String,
    pub active_turn_id: Option<String>,
}

pub(crate) struct McpClient {
    pub tx_in: mpsc::UnboundedSender<String>,
    pub pending: PendingMap,
    pub next_id: Mutex<u64>,
    pub initialized: Mutex<bool>,
}

impl McpClient {
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = {
            let mut guard = self.next_id.lock().await;
            let current = *guard;
            *guard += 1;
            current
        };
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().await;
            pending.insert(id, tx);
        }
        let payload = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        if self.tx_in.send(payload.to_string()).is_err() {
            let mut pending = self.pending.lock().await;
            pending.remove(&id);
            return Err("freebuff-mcp stdin closed".to_string());
        }
        rx.await
            .map_err(|_| "freebuff-mcp response channel closed".to_string())?
    }

    pub fn notify(&self, method: &str, params: Value) {
        let payload = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        let _sent = self.tx_in.send(payload.to_string());
    }

    pub async fn ensure_ready(&self) -> Result<(), String> {
        let mut ready = self.initialized.lock().await;
        if *ready {
            return Ok(());
        }
        self.request(
            "initialize",
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "freebuff-acp-shim", "version": env!("CARGO_PKG_VERSION") }
            }),
        )
        .await?;
        self.notify("notifications/initialized", json!({}));
        *ready = true;
        Ok(())
    }

    pub async fn call_tool(&self, name: &str, args: Value) -> Result<Value, String> {
        self.ensure_ready().await?;
        let res = self
            .request("tools/call", json!({ "name": name, "arguments": args }))
            .await?;

        let text = res
            .get("content")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter(|c| c.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|c| c.get("text").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default();

        let parsed: Option<Value> = serde_json::from_str(&text).ok();
        let is_err = res.get("isError").and_then(Value::as_bool) == Some(true)
            || parsed
                .as_ref()
                .and_then(|p| p.get("ok"))
                .and_then(Value::as_bool)
                == Some(false);
        if is_err {
            let fallback = (!text.is_empty()).then_some(text.as_str());
            let err_msg = parsed
                .as_ref()
                .and_then(|p| {
                    p.get("error")
                        .or_else(|| p.get("message"))
                        .or_else(|| p.get("code"))
                        .and_then(Value::as_str)
                })
                .filter(|s| !s.is_empty())
                .or(fallback)
                .unwrap_or("freebuff tool failed");
            return Err(err_msg.to_string());
        }

        Ok(parsed.unwrap_or_else(|| json!({ "output": text })))
    }
}

pub(crate) fn emit_json(tx_out: &mpsc::UnboundedSender<String>, obj: &Value) {
    if let Ok(line) = serde_json::to_string(obj) {
        let _sent = tx_out.send(line);
    }
}

pub(crate) fn reply_ok(tx_out: &mpsc::UnboundedSender<String>, id: &Value, result: Value) {
    emit_json(
        tx_out,
        &json!({ "jsonrpc": "2.0", "id": id, "result": result }),
    );
}

pub(crate) fn reply_err(
    tx_out: &mpsc::UnboundedSender<String>,
    id: &Value,
    code: i64,
    message: &str,
) {
    emit_json(
        tx_out,
        &json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } }),
    );
}

pub(crate) fn send_chunk(tx_out: &mpsc::UnboundedSender<String>, session_id: &str, text: &str) {
    if text.is_empty() {
        return;
    }
    emit_json(
        tx_out,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": session_id,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": { "type": "text", "text": text }
                }
            }
        }),
    );
}

pub(crate) fn send_heartbeat(
    tx_out: &mpsc::UnboundedSender<String>,
    session_id: &str,
    turn_id: Option<&str>,
    state: Option<&str>,
) {
    let mut update = serde_json::Map::new();
    update.insert(
        "sessionUpdate".to_string(),
        Value::String("heartbeat".to_string()),
    );
    if let Some(tid) = turn_id {
        update.insert("turnId".to_string(), Value::String(tid.to_string()));
    }
    if let Some(st) = state {
        update.insert("state".to_string(), Value::String(st.to_string()));
    }
    emit_json(
        tx_out,
        &json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": { "sessionId": session_id, "update": Value::Object(update) }
        }),
    );
}
