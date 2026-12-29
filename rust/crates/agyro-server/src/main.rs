//! Full async NDJSON stdio MCP 2026 server binary (`agyro.exe`).

use std::sync::Arc;

use agyro_acp::shutdown_all_sessions;
use agyro_core::redact::redact_secrets;
use agyro_core::usage::rotate_ledger_if_needed;
use agyro_server::dispatch::{
    handle_tool_call, lock_cancel_in_flight, reply_error, reply_result, req_id_key, SharedStdout,
};
use agyro_server::{
    agyro_icons, build_capabilities_for_state, load_app_html_async, resources_list, tools_list,
    ServerRuntimeState, APP_MIME, APP_URI, CAPABILITIES_URI, SERVER_VERSION,
};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::Mutex;

fn log_stderr(state: &ServerRuntimeState, msg: &str) {
    let secrets = state.known_secrets_snapshot();
    let clean = redact_secrets(msg, &secrets);
    let _res = std::io::Write::write_all(
        &mut std::io::stderr(),
        format!("[agyro] {clean}\n").as_bytes(),
    );
}

async fn handle_message(state: Arc<ServerRuntimeState>, out: SharedStdout, msg: Value) {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(Value::as_str).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

    match method {
        "initialize" => {
            let proto = params
                .get("protocolVersion")
                .and_then(Value::as_str)
                .unwrap_or("2025-03-26");
            reply_result(
                &out,
                id.as_ref(),
                json!({
                    "protocolVersion": proto,
                    "capabilities": {
                        "tools": {},
                        "resources": { "subscribe": true }
                    },
                    "serverInfo": {
                        "name": "agyro",
                        "version": SERVER_VERSION,
                        "icons": agyro_icons(),
                    }
                }),
            )
            .await;
        }
        "notifications/initialized" => {}
        "notifications/cancelled" => {
            if let Some(req_key) = req_id_key(params.get("requestId")) {
                if lock_cancel_in_flight(&state, &req_key) {
                    log_stderr(&state, &format!("cancelled request {req_key}"));
                }
            }
        }
        "ping" => reply_result(&out, id.as_ref(), json!({})).await,
        "resources/list" => reply_result(&out, id.as_ref(), resources_list()).await,
        "resources/subscribe" => {
            if let Some(uri) = params.get("uri").and_then(Value::as_str) {
                match state.resource_subscriptions.lock() {
                    Ok(mut set) => {
                        set.insert(uri.to_string());
                    }
                    Err(poisoned) => {
                        poisoned.into_inner().insert(uri.to_string());
                    }
                }
            }
            reply_result(&out, id.as_ref(), json!({})).await;
        }
        "resources/unsubscribe" => {
            if let Some(uri) = params.get("uri").and_then(Value::as_str) {
                match state.resource_subscriptions.lock() {
                    Ok(mut set) => {
                        set.remove(uri);
                    }
                    Err(poisoned) => {
                        poisoned.into_inner().remove(uri);
                    }
                }
            }
            reply_result(&out, id.as_ref(), json!({})).await;
        }
        "resources/templates/list" => {
            reply_result(&out, id.as_ref(), json!({ "resourceTemplates": [] })).await;
        }
        "resources/read" => {
            let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
            if uri == APP_URI {
                let html = load_app_html_async().await;
                reply_result(
                    &out,
                    id.as_ref(),
                    json!({
                        "contents": [{
                            "uri": APP_URI,
                            "mimeType": APP_MIME,
                            "text": html,
                            "_meta": { "ui": { "prefersBorder": false } }
                        }]
                    }),
                )
                .await;
            } else if uri == CAPABILITIES_URI {
                match build_capabilities_for_state(&state).await {
                    Ok(report) => {
                        let text = serde_json::to_string_pretty(&report)
                            .unwrap_or_else(|_| "{}".to_string());
                        reply_result(
                            &out,
                            id.as_ref(),
                            json!({
                                "contents": [{
                                    "uri": CAPABILITIES_URI,
                                    "mimeType": "application/json",
                                    "text": text,
                                }]
                            }),
                        )
                        .await;
                    }
                    Err(err) => reply_error(&out, id.as_ref(), -32603, &err.to_string()).await,
                }
            } else {
                reply_error(
                    &out,
                    id.as_ref(),
                    -32602,
                    &format!("Unknown resource: {uri}"),
                )
                .await;
            }
        }
        "tools/list" => reply_result(&out, id.as_ref(), json!({ "tools": tools_list() })).await,
        "tools/call" => {
            tokio::spawn(handle_tool_call(state, out, id, params));
        }
        other => {
            reply_error(
                &out,
                id.as_ref(),
                -32601,
                &format!("Method not found: {other}"),
            )
            .await
        }
    }
}

#[tokio::main]
async fn main() {
    let state = Arc::new(ServerRuntimeState::from_env());
    let out: SharedStdout = Arc::new(Mutex::new(tokio::io::stdout()));

    let ledger_opt = state.ledger_path.clone();
    let rot_res =
        tokio::task::spawn_blocking(move || rotate_ledger_if_needed(ledger_opt.as_deref(), None))
            .await;
    if let Ok(rot) = rot_res {
        if rot.rotated {
            log_stderr(
                &state,
                &format!(
                    "rotated ledger: archived {} entries ({})",
                    rot.archived,
                    rot.months.join(", ")
                ),
            );
        }
    }
    log_stderr(
        &state,
        &format!(
            "ready v{SERVER_VERSION} (config: {})",
            state.config_path.to_string_lossy()
        ),
    );

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            next = lines.next_line() => {
                match next {
                    Ok(Some(raw_line)) => {
                        let trimmed = raw_line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let msg: Value = match serde_json::from_str(trimmed) {
                            Ok(v) => v,
                            Err(_) => {
                                log_stderr(&state, "bad JSON on stdin");
                                continue;
                            }
                        };
                        handle_message(Arc::clone(&state), Arc::clone(&out), msg).await;
                    }
                    Ok(None) | Err(_) => break,
                }
            }
        }
    }

    shutdown_all_sessions();
}
