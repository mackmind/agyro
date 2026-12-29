//! ACP initialization handshake task (`initialize`, `session/new`, model, mode, effort, context window).

use std::path::PathBuf;

use agyro_core::config::{AcpConfig, RouteConfig};
use agyro_core::mcp_profiles::AcpMcpServer;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};

use super::types::{effort_candidates, pick_mode};

/// Request envelope sent from the handshake task back to [`super::actor::SessionActor`].
pub(crate) type HsRpcRequest = (String, Value, oneshot::Sender<Result<Value, String>>);
pub(crate) type HsRpcTx = mpsc::UnboundedSender<HsRpcRequest>;

pub(crate) struct HandshakeOutcome {
    pub session_id: String,
    pub model_applied: bool,
    pub applied_effort: Option<String>,
    pub applied_context_window: Option<String>,
    pub supports_image: bool,
}

pub(crate) struct HandshakeParams {
    pub engine_cfg: AcpConfig,
    pub route: RouteConfig,
    pub cwd: PathBuf,
    pub mcp_servers: Vec<AcpMcpServer>,
    pub allow_edits: bool,
    pub reasoning_effort: String,
    pub context_window: String,
}

async fn hs_rpc(tx: &HsRpcTx, method: &str, params: Value) -> Result<Value, String> {
    let (rtx, rrx) = oneshot::channel();
    tx.send((method.to_string(), params, rtx))
        .map_err(|_| "session actor closed".to_string())?;
    rrx.await
        .map_err(|_| "handshake response dropped".to_string())?
}

pub(crate) async fn run_handshake(
    tx: HsRpcTx,
    params: HandshakeParams,
) -> Result<HandshakeOutcome, String> {
    let init_val = hs_rpc(
        &tx,
        "initialize",
        json!({
            "protocolVersion": 1,
            "clientCapabilities": {},
            "clientInfo": { "name": "agyro", "version": env!("CARGO_PKG_VERSION") }
        }),
    )
    .await
    .map_err(|e| format!("initialize failed: {e}"))?;

    let supports_image = init_val
        .get("agentCapabilities")
        .and_then(|c| c.get("promptCapabilities"))
        .and_then(|p| p.get("image"))
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let desired_mcp: Vec<Value> = if params.engine_cfg.supports_mcp == Some(false) {
        Vec::new()
    } else {
        params
            .mcp_servers
            .iter()
            .filter_map(|s| serde_json::to_value(s).ok())
            .collect()
    };

    let cwd_str = params.cwd.to_string_lossy().into_owned();
    let ns = match hs_rpc(
        &tx,
        "session/new",
        json!({ "cwd": cwd_str, "mcpServers": desired_mcp }),
    )
    .await
    {
        Ok(v) => v,
        Err(_e_mcp) if !desired_mcp.is_empty() => hs_rpc(
            &tx,
            "session/new",
            json!({ "cwd": cwd_str, "mcpServers": [] }),
        )
        .await
        .map_err(|e2| format!("session/new failed: {e2}"))?,
        Err(e_mcp) => return Err(format!("session/new failed: {e_mcp}")),
    };

    let session_id = ns
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if session_id.is_empty() {
        return Err("session/new returned empty sessionId".to_string());
    }

    let model_cfg_ok = hs_rpc(
        &tx,
        "session/set_config_option",
        json!({ "sessionId": session_id, "configId": "model", "value": params.route.model }),
    )
    .await
    .is_ok();
    let model_applied = model_cfg_ok
        || hs_rpc(
            &tx,
            "session/set_model",
            json!({ "sessionId": session_id, "modelId": params.route.model }),
        )
        .await
        .is_ok();

    let wanted_mode = if params.allow_edits {
        params
            .engine_cfg
            .default_permission_mode
            .as_deref()
            .unwrap_or("acceptEdits")
    } else {
        params
            .engine_cfg
            .read_only_permission_mode
            .as_deref()
            .unwrap_or("plan")
    };
    let mode_id = pick_mode(&ns, wanted_mode);
    let _mode_err = hs_rpc(
        &tx,
        "session/set_mode",
        json!({ "sessionId": session_id, "modeId": mode_id }),
    )
    .await
    .err();

    let mut applied_effort = None;
    if let Some(ref eff_id) = params.engine_cfg.effort_config_id {
        if !eff_id.is_empty() {
            let candidates = effort_candidates(
                &params.reasoning_effort,
                &params.engine_cfg.effort_fallback_order,
            );
            for val in candidates {
                if hs_rpc(
                    &tx,
                    "session/set_config_option",
                    json!({ "sessionId": session_id, "configId": eff_id, "value": val }),
                )
                .await
                .is_ok()
                {
                    applied_effort = Some(val);
                    break;
                }
            }
        }
    }

    let mut applied_context_window = None;
    if let Some(ref cw_id) = params.engine_cfg.context_window_config_id {
        if !cw_id.is_empty() {
            let val = if params.context_window == "max" {
                params
                    .engine_cfg
                    .default_context_window
                    .as_deref()
                    .unwrap_or("1m")
            } else {
                params.context_window.as_str()
            };
            if hs_rpc(
                &tx,
                "session/set_config_option",
                json!({ "sessionId": session_id, "configId": cw_id, "value": val }),
            )
            .await
            .is_ok()
            {
                applied_context_window = Some(val.to_string());
            }
        }
    }

    Ok(HandshakeOutcome {
        session_id,
        model_applied,
        applied_effort,
        applied_context_window,
        supports_image,
    })
}
