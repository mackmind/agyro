//! GUI `app_router_action` handler covering all 18 panel actions.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use agyro_acp::probe_acp_handshake;
use agyro_core::config::{
    load_config, resolve_acp_engine, save_config, AcpEngineConfig, ResolvedAcpEngine, RouteConfig,
};
use agyro_core::usage::{
    clear_all_cooldowns, clear_route_cooldown, fetch_external_balances, read_usage_summary,
};
use agyro_rest::{call_rest, RestCallOptions};
use serde_json::{json, Map, Value};
use tokio::sync::Mutex;

use crate::manage::manage_router_models_sync;
use crate::runtime_state::{build_router_state, ServerRuntimeState};
use crate::schemas::{mcp_first_text, mcp_is_error, mcp_with_state};

fn resolved_to_engine_cfg(resolved: &ResolvedAcpEngine) -> AcpEngineConfig {
    let c = &resolved.config;
    AcpEngineConfig {
        node_path: c.node_path.clone(),
        cli_script: c.cli_script.clone(),
        args: c.args.clone(),
        extra_args: Some(c.extra_args.clone()),
        default_permission_mode: c.default_permission_mode.clone(),
        read_only_permission_mode: c.read_only_permission_mode.clone(),
        permission_policy: c.permission_policy.clone(),
        timeout_ms: c.timeout_ms,
        session_ttl_ms: c.session_ttl_ms,
        stall_timeout_ms: c.stall_timeout_ms,
        supports_mcp: c.supports_mcp,
        strip_env_prefixes: Some(c.strip_env_prefixes.clone()),
        strip_env_exact: Some(c.strip_env_exact.clone()),
        default_ca_bundle: c.default_ca_bundle.clone(),
        blocked_write_paths: Some(c.blocked_write_paths.clone()),
        extra_env: Some(c.extra_env.clone()),
        pass_env_map: Some(c.pass_env_map.clone()),
        route_model_env: c.route_model_env.clone(),
        default_model: c.default_model.clone(),
        effort_config_id: c.effort_config_id.clone(),
        effort_fallback_order: Some(c.effort_fallback_order.clone()),
        context_window_config_id: c.context_window_config_id.clone(),
        default_context_window: c.default_context_window.clone(),
        extra: c.extra.clone(),
    }
}

async fn fresh_state(state: &ServerRuntimeState, extra: Map<String, Value>) -> Value {
    let mut base = build_router_state(state)
        .await
        .unwrap_or_else(|e| json!({ "error": e.to_string() }));
    if let Some(obj) = base.as_object_mut() {
        for (k, v) in extra {
            obj.insert(k, v);
        }
    }
    base
}

async fn bad(state: &ServerRuntimeState, msg: impl Into<String>) -> Value {
    let m = msg.into();
    let mut extra = Map::new();
    extra.insert("error".to_string(), Value::String(m.clone()));
    mcp_with_state(m, fresh_state(state, extra).await, true)
}

async fn done(
    state: &ServerRuntimeState,
    msg: impl Into<String>,
    mut extra: Map<String, Value>,
) -> Value {
    let m = msg.into();
    extra.insert("notice".to_string(), Value::String(m.clone()));
    mcp_with_state(m, fresh_state(state, extra).await, false)
}

async fn probe_single_route(
    route: &RouteConfig,
    engine_cfg: Option<&AcpEngineConfig>,
    max_file_chars: usize,
) -> Value {
    let start = Instant::now();
    let (ok, detail) = if route.route_type == "openai_chat" {
        let mut r = route.clone();
        r.timeout_ms = Some(20_000);
        let mut opts = RestCallOptions::new(r, "Reply with exactly: OK");
        opts.max_file_chars = max_file_chars;
        opts.cwd = std::env::current_dir()
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let q = call_rest(opts).await;
        if q.ok {
            let preview: String = q.text.unwrap_or_default().chars().take(80).collect();
            (true, preview)
        } else {
            (false, q.reason.unwrap_or_default())
        }
    } else if let Some(ecfg) = engine_cfg {
        let res = probe_acp_handshake(ecfg, 15_000, Some(route)).await;
        (res.ok, res.detail)
    } else {
        (false, "brak konfiguracji silnika ACP".to_string())
    };
    let latency_ms = start.elapsed().as_millis() as u64;
    if ok {
        let rid = route.id.clone();
        let _res = tokio::task::spawn_blocking(move || clear_route_cooldown(&rid)).await;
    }
    json!({
        "id": route.id,
        "ok": ok,
        "latencyMs": latency_ms,
        "detail": detail,
    })
}

fn move_or_primary_cascade(
    config_path: &Path,
    action: &str,
    id: &str,
    direction: &str,
) -> Result<String, String> {
    let mut cfg = load_config(config_path).map_err(|e| e.to_string())?;
    let Some(i) = cfg.cascade.iter().position(|r| r.id == id) else {
        return Err(format!("Brak trasy {id}."));
    };
    if action == "set_primary" {
        let r = cfg.cascade.remove(i);
        cfg.cascade.insert(0, r);
    } else {
        let j = if direction == "up" {
            if i == 0 {
                return Err("Nie można przesunąć dalej.".to_string());
            }
            i - 1
        } else {
            let next = i + 1;
            if next >= cfg.cascade.len() {
                return Err("Nie można przesunąć dalej.".to_string());
            }
            next
        };
        cfg.cascade.swap(i, j);
    }
    save_config(config_path, &cfg).map_err(|e| e.to_string())?;
    Ok(if action == "set_primary" {
        format!("{id} ustawiono jako #1.")
    } else {
        format!("Przesunięto {id}.")
    })
}

fn update_route_fields(
    config_path: &Path,
    id: &str,
    default_effort: Option<&Value>,
    default_context_window: Option<&Value>,
) -> Result<String, String> {
    let mut cfg = load_config(config_path).map_err(|e| e.to_string())?;
    let Some(route) = cfg.cascade.iter_mut().find(|r| r.id == id) else {
        return Err(format!("Brak trasy {id}."));
    };
    let apply_field =
        |extra: &mut indexmap::IndexMap<String, Value>, field: &str, val: Option<&Value>| {
            let Some(v) = val else {
                return;
            };
            if v.is_null() {
                return;
            }
            let s = match v {
                Value::String(st) => st.trim().to_string(),
                other => other.to_string(),
            };
            if s.is_empty() || s == "auto" {
                extra.shift_remove(field);
            } else {
                extra.insert(field.to_string(), Value::String(s));
            }
        };
    apply_field(&mut route.extra, "defaultEffort", default_effort);
    apply_field(
        &mut route.extra,
        "defaultContextWindow",
        default_context_window,
    );
    save_config(config_path, &cfg).map_err(|e| e.to_string())?;
    Ok(format!("Zaktualizowano {id}."))
}

fn tier_move_or_primary(
    config_path: &Path,
    action: &str,
    tier_name: &str,
    id: &str,
    direction: &str,
) -> Result<String, String> {
    let mut cfg = load_config(config_path).map_err(|e| e.to_string())?;
    let Some(tier) = cfg.tiers.get_mut(tier_name) else {
        return Err(format!("Nieznany tier: {tier_name}."));
    };
    let Some(i) = tier.routes.iter().position(|rid| rid == id) else {
        return Err(format!("Trasa {id} nie należy do tieru {tier_name}."));
    };
    if action == "tier_primary" {
        let rid = tier.routes.remove(i);
        tier.routes.insert(0, rid);
    } else {
        let j = if direction == "up" {
            if i == 0 {
                return Err("Nie można przesunąć dalej.".to_string());
            }
            i - 1
        } else {
            let next = i + 1;
            if next >= tier.routes.len() {
                return Err("Nie można przesunąć dalej.".to_string());
            }
            next
        };
        tier.routes.swap(i, j);
    }
    save_config(config_path, &cfg).map_err(|e| e.to_string())?;
    Ok(format!("Zaktualizowano kolejność tieru {tier_name}."))
}

async fn run_manage_blocking(state: &ServerRuntimeState, payload: Value) -> Result<Value, String> {
    let config_path = state.config_path.clone();
    tokio::task::spawn_blocking(move || manage_router_models_sync(&config_path, &payload))
        .await
        .map_err(|e| format!("manage join error: {e}"))
}

/// Handle all 18 `app_router_action` GUI actions, always returning fresh `structuredContent`.
pub async fn app_router_action(state: &ServerRuntimeState, args: &Value) -> Value {
    let action = args.get("action").and_then(Value::as_str).unwrap_or("");
    let id = args.get("id").and_then(Value::as_str).unwrap_or("");

    match action {
        "refresh" => done(state, "Odświeżono.", Map::new()).await,
        "toggle" => {
            let mut payload = json!({ "action": "toggle_route", "id": id });
            if let Some(enabled) = args.get("enabled").and_then(Value::as_bool) {
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("enabled".to_string(), Value::Bool(enabled));
                }
            }
            match run_manage_blocking(state, payload).await {
                Ok(r) if mcp_is_error(&r) => bad(state, mcp_first_text(&r)).await,
                Ok(_) => done(state, format!("Przełączono {id}."), Map::new()).await,
                Err(e) => bad(state, e).await,
            }
        }
        "add_route" => {
            let route_val = args.get("route").cloned().unwrap_or(Value::Null);
            let rid = route_val
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let payload = json!({ "action": "add_route", "route": route_val });
            match run_manage_blocking(state, payload).await {
                Ok(r) if mcp_is_error(&r) => bad(state, mcp_first_text(&r)).await,
                Ok(_) => done(state, format!("Dodano trasę {rid}."), Map::new()).await,
                Err(e) => bad(state, e).await,
            }
        }
        "remove_route" => {
            let payload = json!({ "action": "remove_route", "id": id });
            match run_manage_blocking(state, payload).await {
                Ok(r) if mcp_is_error(&r) => bad(state, mcp_first_text(&r)).await,
                Ok(_) => done(state, format!("Usunięto {id}."), Map::new()).await,
                Err(e) => bad(state, e).await,
            }
        }
        "move" | "set_primary" => {
            let config_path = state.config_path.clone();
            let act = action.to_string();
            let rid = id.to_string();
            let dir = args
                .get("direction")
                .and_then(Value::as_str)
                .unwrap_or("down")
                .to_string();
            match tokio::task::spawn_blocking(move || {
                move_or_primary_cascade(&config_path, &act, &rid, &dir)
            })
            .await
            {
                Ok(Ok(msg)) => done(state, msg, Map::new()).await,
                Ok(Err(err)) => bad(state, err).await,
                Err(e) => bad(state, format!("move join error: {e}")).await,
            }
        }
        "test_route" => {
            let cfg = match state.load_cfg_async().await {
                Ok(c) => c,
                Err(e) => return bad(state, e.to_string()).await,
            };
            let Some(route) = cfg.cascade.iter().find(|x| x.id == id).cloned() else {
                return bad(state, format!("Brak trasy {id}.")).await;
            };
            let max_file_chars = cfg
                .rest
                .as_ref()
                .and_then(|r| r.max_file_chars)
                .unwrap_or(400_000);
            let ecfg = (route.route_type != "openai_chat").then(|| {
                let eng_name = route.engine.as_deref().unwrap_or("commandcode");
                resolved_to_engine_cfg(&resolve_acp_engine(&cfg, eng_name))
            });
            let tr = probe_single_route(&route, ecfg.as_ref(), max_file_chars).await;
            let ok = tr.get("ok").and_then(Value::as_bool) == Some(true);
            let ms = tr.get("latencyMs").and_then(Value::as_u64).unwrap_or(0);
            let mut extra = Map::new();
            extra.insert("testResult".to_string(), tr);
            done(
                state,
                format!("Test {id}: {} ({ms} ms)", if ok { "OK" } else { "BŁĄD" }),
                extra,
            )
            .await
        }
        "test_active" => {
            let cfg = match state.load_cfg_async().await {
                Ok(c) => c,
                Err(e) => return bad(state, e.to_string()).await,
            };
            let max_file_chars = cfg
                .rest
                .as_ref()
                .and_then(|r| r.max_file_chars)
                .unwrap_or(400_000);
            let items: Vec<(RouteConfig, Option<AcpEngineConfig>)> = cfg
                .cascade
                .iter()
                .filter(|r| r.enabled != Some(false))
                .map(|r| {
                    let ecfg = (r.route_type != "openai_chat").then(|| {
                        let eng_name = r.engine.as_deref().unwrap_or("commandcode");
                        resolved_to_engine_cfg(&resolve_acp_engine(&cfg, eng_name))
                    });
                    (r.clone(), ecfg)
                })
                .collect();

            let worker_count = items.len().min(4);
            let items = Arc::new(items);
            let idx = Arc::new(AtomicUsize::new(0));
            let results = Arc::new(Mutex::new(Map::new()));
            let mut handles = Vec::with_capacity(worker_count);

            for _ in 0..worker_count {
                let items_c = Arc::clone(&items);
                let idx_c = Arc::clone(&idx);
                let results_c = Arc::clone(&results);
                handles.push(tokio::spawn(async move {
                    loop {
                        let i = idx_c.fetch_add(1, Ordering::Relaxed);
                        if i >= items_c.len() {
                            break;
                        }
                        let (route, ecfg) = &items_c[i];
                        let tr = probe_single_route(route, ecfg.as_ref(), max_file_chars).await;
                        results_c.lock().await.insert(route.id.clone(), tr);
                    }
                }));
            }
            for h in handles {
                let _joined = h.await;
            }
            let test_results = results.lock().await.clone();
            let mut extra = Map::new();
            extra.insert("testResults".to_string(), Value::Object(test_results));
            done(state, "Przetestowano aktywne trasy.", extra).await
        }
        "update_route" => {
            let config_path = state.config_path.clone();
            let rid = id.to_string();
            let effort = args.get("defaultEffort").cloned();
            let ctx_win = args.get("defaultContextWindow").cloned();
            match tokio::task::spawn_blocking(move || {
                update_route_fields(&config_path, &rid, effort.as_ref(), ctx_win.as_ref())
            })
            .await
            {
                Ok(Ok(msg)) => done(state, msg, Map::new()).await,
                Ok(Err(err)) => bad(state, err).await,
                Err(e) => bad(state, format!("update_route join error: {e}")).await,
            }
        }
        "tier_move" | "tier_primary" => {
            let config_path = state.config_path.clone();
            let act = action.to_string();
            let tier = args
                .get("tier")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let rid = id.to_string();
            let dir = args
                .get("direction")
                .and_then(Value::as_str)
                .unwrap_or("down")
                .to_string();
            match tokio::task::spawn_blocking(move || {
                tier_move_or_primary(&config_path, &act, &tier, &rid, &dir)
            })
            .await
            {
                Ok(Ok(msg)) => done(state, msg, Map::new()).await,
                Ok(Err(err)) => bad(state, err).await,
                Err(e) => bad(state, format!("tier_move join error: {e}")).await,
            }
        }
        "tier_assign" => {
            let tier = args.get("tier").and_then(Value::as_str).unwrap_or("");
            let payload = json!({ "action": "assign_tier_route", "tier": tier, "id": id });
            match run_manage_blocking(state, payload).await {
                Ok(r) if mcp_is_error(&r) => bad(state, mcp_first_text(&r)).await,
                Ok(_) => done(state, format!("Dodano {id} do tieru {tier}."), Map::new()).await,
                Err(e) => bad(state, e).await,
            }
        }
        "tier_remove" => {
            let tier = args.get("tier").and_then(Value::as_str).unwrap_or("");
            let payload = json!({ "action": "remove_tier_route", "tier": tier, "id": id });
            match run_manage_blocking(state, payload).await {
                Ok(r) if mcp_is_error(&r) => bad(state, mcp_first_text(&r)).await,
                Ok(_) => done(state, format!("Usunięto {id} z tieru {tier}."), Map::new()).await,
                Err(e) => bad(state, e).await,
            }
        }
        "tier_fallback" => {
            let tier = args.get("tier").and_then(Value::as_str).unwrap_or("");
            let fb = args
                .get("fallbackTier")
                .and_then(Value::as_str)
                .unwrap_or("");
            let payload = json!({
                "action": "set_tier_fallback",
                "tier": tier,
                "fallbackTier": fb
            });
            match run_manage_blocking(state, payload).await {
                Ok(r) if mcp_is_error(&r) => bad(state, mcp_first_text(&r)).await,
                Ok(_) => {
                    done(
                        state,
                        format!("Ustawiono fallback tieru {tier}."),
                        Map::new(),
                    )
                    .await
                }
                Err(e) => bad(state, e).await,
            }
        }
        "get_usage" => {
            let period = args
                .get("period")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("7d")
                .to_string();
            let refresh_balances = args
                .get("refreshBalances")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let ledger_path = state.ledger_path.clone();
            let period_clone = period.clone();
            let summary_res = tokio::task::spawn_blocking(move || {
                read_usage_summary(&period_clone, ledger_path.as_deref())
            })
            .await;
            let summary = match summary_res {
                Ok(s) => s,
                Err(e) => return bad(state, format!("Błąd statystyk: {e}")).await,
            };
            let balances = if refresh_balances {
                Some(fetch_external_balances(true, None).await)
            } else {
                None
            };
            let mut extra = Map::new();
            extra.insert(
                "usageReport".to_string(),
                serde_json::to_value(&summary).unwrap_or(Value::Null),
            );
            extra.insert(
                "externalBalances".to_string(),
                match balances {
                    Some(b) => serde_json::to_value(b).unwrap_or(Value::Null),
                    None => Value::Null,
                },
            );
            done(state, format!("Załadowano statystyki ({period})."), extra).await
        }
        "clear_cooldown" => {
            let rid = id.to_string();
            let kind = args
                .get("kind")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let n = tokio::task::spawn_blocking(move || {
                if !rid.is_empty() {
                    usize::from(clear_route_cooldown(&rid))
                } else {
                    clear_all_cooldowns(kind.as_deref())
                }
            })
            .await
            .unwrap_or(0);
            done(state, format!("Odblokowano trasy ({n})."), Map::new()).await
        }
        "set_permission_policy" => {
            let policy = args.get("policy").and_then(Value::as_str).unwrap_or("");
            let tier = args
                .get("tier")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let mut payload = json!({ "action": "set_permission_policy", "policy": policy });
            if let Some(t) = tier {
                if let Some(obj) = payload.as_object_mut() {
                    obj.insert("tier".to_string(), Value::String(t.to_string()));
                }
            }
            match run_manage_blocking(state, payload).await {
                Ok(r) if mcp_is_error(&r) => bad(state, mcp_first_text(&r)).await,
                Ok(_) => {
                    let target =
                        tier.map_or_else(|| "globalne ACP".to_string(), |t| format!("tieru {t}"));
                    let label = if policy == "inherit" {
                        "dziedziczenie globalne"
                    } else {
                        policy
                    };
                    done(
                        state,
                        format!("Ustawiono uprawnienia {target}: {label}."),
                        Map::new(),
                    )
                    .await
                }
                Err(e) => bad(state, e).await,
            }
        }
        "set_routing_strategy" => {
            let strategy = args.get("strategy").and_then(Value::as_str).unwrap_or("");
            let payload = json!({ "action": "set_routing_strategy", "strategy": strategy });
            match run_manage_blocking(state, payload).await {
                Ok(r) if mcp_is_error(&r) => bad(state, mcp_first_text(&r)).await,
                Ok(_) => {
                    done(
                        state,
                        format!("Ustawiono strategię routingu: {strategy}."),
                        Map::new(),
                    )
                    .await
                }
                Err(e) => bad(state, e).await,
            }
        }
        other => bad(state, format!("Nieznana akcja: {other}")).await,
    }
}
