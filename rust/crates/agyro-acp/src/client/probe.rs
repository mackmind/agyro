//! Lightweight ACP handshake probe for GUI route testing (no prompt, no tokens spent).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use agyro_core::config::{build_sanitized_env, AcpConfig, AcpEngineConfig, RouteConfig};
use serde_json::{json, Value};

use crate::shims::{detect_shim_kind, spawn_acp_transport, ShimKind, SpawnTransportParams};

use super::types::HandshakeProbeResult;

fn engine_cfg_to_acp_cfg(src: &AcpEngineConfig) -> AcpConfig {
    AcpConfig {
        node_path: src.node_path.clone(),
        cli_script: src.cli_script.clone(),
        args: src.args.clone(),
        extra_args: src.extra_args.clone().unwrap_or_default(),
        default_permission_mode: src.default_permission_mode.clone(),
        read_only_permission_mode: src.read_only_permission_mode.clone(),
        permission_policy: src.permission_policy.clone(),
        timeout_ms: src.timeout_ms,
        session_ttl_ms: src.session_ttl_ms,
        stall_timeout_ms: src.stall_timeout_ms,
        supports_mcp: src.supports_mcp,
        strip_env_prefixes: src.strip_env_prefixes.clone().unwrap_or_default(),
        strip_env_exact: src.strip_env_exact.clone().unwrap_or_default(),
        default_ca_bundle: src.default_ca_bundle.clone(),
        blocked_write_paths: src.blocked_write_paths.clone().unwrap_or_default(),
        extra_env: src.extra_env.clone().unwrap_or_default(),
        pass_env_map: src.pass_env_map.clone().unwrap_or_default(),
        route_model_env: src.route_model_env.clone(),
        default_model: src.default_model.clone(),
        effort_config_id: src.effort_config_id.clone(),
        effort_fallback_order: src.effort_fallback_order.clone().unwrap_or_default(),
        context_window_config_id: src.context_window_config_id.clone(),
        default_context_window: src.default_context_window.clone(),
        extra: src.extra.clone(),
    }
}

/// Probe an ACP engine by running `initialize` (+ `session/new` for non-Freebuff engines).
pub async fn probe_acp_handshake(
    acp_cfg: &AcpEngineConfig,
    timeout_ms: u64,
    route: Option<&RouteConfig>,
) -> HandshakeProbeResult {
    let cfg = engine_cfg_to_acp_cfg(acp_cfg);
    let node_path = cfg.node_path.as_deref().unwrap_or("node").to_string();
    let cli_script = cfg.cli_script.as_deref().unwrap_or("").to_string();
    if cli_script.is_empty() {
        return HandshakeProbeResult {
            ok: false,
            detail: "brak cliScript".to_string(),
        };
    }

    let kind = detect_shim_kind(&cli_script);
    if kind == ShimKind::CustomScript && !tokio::fs::try_exists(&cli_script).await.unwrap_or(false)
    {
        return HandshakeProbeResult {
            ok: false,
            detail: format!("brak {cli_script}"),
        };
    }

    let engine_name = route
        .and_then(|r| r.engine.as_deref())
        .or_else(|| cfg.extra.get("engine").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let env: BTreeMap<String, String> = build_sanitized_env(&cfg, route);
    let explicit_args = cfg.args.as_deref();

    let mut transport = match spawn_acp_transport(
        SpawnTransportParams {
            engine_name: &engine_name,
            node_path: &node_path,
            cli_script: &cli_script,
            extra_args: &cfg.extra_args,
            cwd: &cwd,
            env,
        },
        explicit_args,
    )
    .await
    {
        Ok(t) => t,
        Err(e) => {
            return HandshakeProbeResult {
                ok: false,
                detail: e,
            }
        }
    };

    let init_req = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": 1,
            "clientCapabilities": {},
            "clientInfo": { "name": "agyro", "version": env!("CARGO_PKG_VERSION") }
        }
    });
    if let Err(e) = transport.send_line(init_req.to_string()) {
        transport.force_terminate();
        return HandshakeProbeResult {
            ok: false,
            detail: e,
        };
    }

    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(500));
    let is_freebuff =
        engine_name.eq_ignore_ascii_case("freebuff") || kind == ShimKind::FreebuffNative;

    let result = loop {
        tokio::select! {
            () = tokio::time::sleep_until(deadline.into()) => {
                break HandshakeProbeResult { ok: false, detail: format!("timeout {timeout_ms}ms") };
            }
            maybe_line = transport.rx_out.recv() => {
                let Some(line) = maybe_line else {
                    break HandshakeProbeResult { ok: false, detail: "stdout closed".to_string() };
                };
                let Ok(m) = serde_json::from_str::<Value>(line.trim()) else {
                    continue;
                };
                if m.get("method").is_some() || m.get("id").is_none() {
                    continue;
                }
                if let Some(err) = m.get("error") {
                    let msg = err.get("message").and_then(Value::as_str).unwrap_or("error");
                    break HandshakeProbeResult { ok: false, detail: msg.to_string() };
                }
                let id = m.get("id").and_then(Value::as_u64);
                if id == Some(1) {
                    if is_freebuff {
                        break HandshakeProbeResult {
                            ok: true,
                            detail: "initialize OK (freebuff lightweight probe)".to_string(),
                        };
                    }
                    let new_req = json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "session/new",
                        "params": { "cwd": cwd.to_string_lossy(), "mcpServers": [] }
                    });
                    if let Err(e) = transport.send_line(new_req.to_string()) {
                        break HandshakeProbeResult { ok: false, detail: e };
                    }
                } else if id == Some(2) {
                    let ok = m.get("result")
                        .and_then(|r| r.get("sessionId"))
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty());
                    break HandshakeProbeResult { ok, detail: "initialize + session/new OK".to_string() };
                }
            }
            exit_res = &mut transport.rx_exit => {
                let code = exit_res.ok().and_then(|e| e.code);
                break HandshakeProbeResult {
                    ok: false,
                    detail: format!("process exited ({})", code.map_or_else(|| "unknown".to_string(), |c| c.to_string())),
                };
            }
        }
    };

    transport.force_terminate();
    result
}
