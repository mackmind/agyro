//! Secret-free GUI state snapshot (`build_router_state`) and live capabilities report builder.

use std::collections::{BTreeMap, HashSet};
use std::env;
use std::path::Path;

use agyro_acp::{
    get_active_leases_snapshot, get_busy_engines_snapshot, paused_sessions_count,
    PERMISSION_POLICIES,
};
use agyro_core::capabilities::{
    build_capabilities_report, CapabilitiesOptions, CapabilitiesReport,
};
use agyro_core::config::{
    load_config, probe_tcp_port, ConfigError, CooldownInfo, RouteConfig, RouteHealthStat,
    RouterConfig, TIER_NAMES,
};
use agyro_core::guardrails::{
    compute_plan_guardrails_status, detect_optional_services, GuardrailsOptions,
};
use agyro_core::usage::{
    compute_adaptive_route_scores, compute_all_monthly_costs, compute_route_health_map,
    get_all_cooldowns, get_cached_external_balances, get_circuit_breaker_snapshot,
    read_ledger_entries, read_usage_summary, AdaptiveScoresOptions,
};
use chrono::Utc;
use indexmap::IndexMap;
use serde_json::{json, Map, Value};
use tokio::task::JoinSet;

use crate::assets::SERVER_VERSION;
use crate::runtime_state::{
    compute_engines_available, engine_caps_from_config, fetch_balances_non_blocking,
    lock_unpoisoned, path_exists_nonempty, resolve_permission_policy, ActiveTaskView,
    RecentRunView, ServerRuntimeState,
};

fn route_default_str(route: &RouteConfig, key: &str) -> Option<String> {
    route
        .extra
        .get(key)
        .and_then(Value::as_str)
        .map(ToString::to_string)
}

fn route_local_health_check(route: &RouteConfig) -> bool {
    route
        .extra
        .get("localHealthCheck")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

fn resolve_locale() -> String {
    for var in ["AGY_LOCALE", "LC_ALL", "LANG"] {
        if let Ok(val) = env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "en".to_string()
}

fn build_recent_traces(ledger_path: Option<&Path>) -> Vec<Value> {
    let entries = read_ledger_entries(ledger_path);
    let mut map: IndexMap<String, Vec<Value>> = IndexMap::new();
    for ev in entries.iter().rev().take(60) {
        let Some(ref trace_id) = ev.trace_id else {
            continue;
        };
        if trace_id.is_empty() {
            continue;
        }
        if !map.contains_key(trace_id) && map.len() >= 12 {
            break;
        }
        let span = json!({
            "routeId": ev.route_id,
            "kind": ev.kind,
            "engine": ev.engine,
            "status": ev.status,
            "durationMs": ev.duration_ms,
            "ttftMs": ev.ttft_ms,
            "limitKind": ev.limit_kind,
            "ts": ev.ts,
        });
        map.entry(trace_id.clone()).or_default().push(span);
    }
    map.into_iter()
        .map(|(trace_id, mut spans)| {
            spans.reverse();
            json!({ "traceId": trace_id, "spans": spans })
        })
        .collect()
}

struct SyncStateInputs {
    cfg: RouterConfig,
    engines_available: BTreeMap<String, bool>,
    cli_available: bool,
    engine_leases: Value,
    usage_today: Value,
    pro_services: Value,
    pro_mode: String,
    cooldowns: Value,
    circuit_breakers: Value,
    adaptive_scores: Value,
    recent_traces: Vec<Value>,
    budgets: Value,
    plan_guardrails: Value,
}

fn collect_sync_state_inputs(
    config_path: &Path,
    locks_dir: &Path,
    ledger_path: Option<&Path>,
) -> Result<SyncStateInputs, ConfigError> {
    let cfg = load_config(config_path)?;
    let engines_available = compute_engines_available(&cfg);
    let cli_available = path_exists_nonempty(cfg.acp.cli_script.as_deref());
    let engine_leases = serde_json::to_value(get_active_leases_snapshot(Some(locks_dir)))
        .unwrap_or_else(|_| json!([]));
    let usage_summary = read_usage_summary("today", ledger_path);
    let usage_today = serde_json::to_value(&usage_summary.totals).unwrap_or_else(|_| json!({}));
    let svc = detect_optional_services(&cfg, false);
    let pro_mode = if svc.gemini_api_key && svc.gemini_cli {
        "active"
    } else if svc.gemini_api_key || svc.gemini_cli || svc.colab_mcp || svc.gcloud || svc.firebase {
        "partial"
    } else {
        "standalone"
    }
    .to_string();
    let pro_services = serde_json::to_value(&svc).unwrap_or_else(|_| json!({}));
    let cooldowns = serde_json::to_value(get_all_cooldowns()).unwrap_or_else(|_| json!({}));
    let circuit_breakers =
        serde_json::to_value(get_circuit_breaker_snapshot(None)).unwrap_or_else(|_| json!({}));
    let gamma = cfg.routing.as_ref().and_then(|r| r.gamma).unwrap_or(0.85);
    let min_samples = cfg
        .routing
        .as_ref()
        .and_then(|r| r.min_samples)
        .unwrap_or(5);
    let adaptive_map = compute_adaptive_route_scores(&AdaptiveScoresOptions {
        ledger_path,
        gamma,
        min_samples,
        window_days: 14,
        kind: None,
        now_ms: None,
    });
    let adaptive_scores = serde_json::to_value(adaptive_map).unwrap_or_else(|_| json!({}));
    let recent_traces = build_recent_traces(ledger_path);
    let budgets = serde_json::to_value(compute_all_monthly_costs(&cfg, ledger_path, None))
        .unwrap_or_else(|_| json!({}));
    let ext_bal = get_cached_external_balances();
    let plan_guardrails = serde_json::to_value(compute_plan_guardrails_status(
        &cfg,
        &GuardrailsOptions {
            ledger_path,
            now_ms: None,
            external_balances: ext_bal.as_ref(),
        },
    ))
    .unwrap_or_else(|_| json!({}));

    Ok(SyncStateInputs {
        cfg,
        engines_available,
        cli_available,
        engine_leases,
        usage_today,
        pro_services,
        pro_mode,
        cooldowns,
        circuit_breakers,
        adaptive_scores,
        recent_traces,
        budgets,
        plan_guardrails,
    })
}

/// Build the exact secret-free camelCase JSON state object expected by `app.html`.
pub async fn build_router_state(state: &ServerRuntimeState) -> Result<Value, ConfigError> {
    let config_path = state.config_path.clone();
    let locks_dir = state.locks_dir();
    let ledger_path = state.ledger_path.clone();

    let inputs = tokio::task::spawn_blocking(move || {
        collect_sync_state_inputs(&config_path, &locks_dir, ledger_path.as_deref())
    })
    .await
    .map_err(|e| ConfigError::Validation(format!("build_router_state join error: {e}")))??;

    let mut health_checks: Vec<Option<bool>> = vec![None; inputs.cfg.cascade.len()];
    let mut probe_set = JoinSet::new();
    for (idx, r) in inputs.cfg.cascade.iter().enumerate() {
        if route_local_health_check(r) {
            let base_url = r.base_url.clone().unwrap_or_default();
            if !base_url.is_empty() {
                probe_set.spawn(async move { (idx, probe_tcp_port(&base_url, 800).await) });
            } else {
                health_checks[idx] = Some(false);
            }
        }
    }
    while let Some(res) = probe_set.join_next().await {
        if let Ok((idx, online)) = res {
            if let Some(slot) = health_checks.get_mut(idx) {
                *slot = Some(online);
            }
        }
    }

    let mut routes = Vec::with_capacity(inputs.cfg.cascade.len());
    let mut route_ids = HashSet::with_capacity(inputs.cfg.cascade.len());
    for (idx, r) in inputs.cfg.cascade.iter().enumerate() {
        route_ids.insert(r.id.clone());
        let engine = r.engine.clone().unwrap_or_else(|| {
            if r.route_type == "acp" {
                "commandcode"
            } else {
                "rest"
            }
            .to_string()
        });
        let key_set = if r.route_type == "openai_chat" {
            let set = r
                .api_key_env
                .as_deref()
                .is_some_and(|k| env::var(k).ok().is_some_and(|v| !v.is_empty()));
            Value::Bool(set)
        } else {
            Value::Null
        };
        let local_check = route_local_health_check(r);
        let local_online = if local_check {
            Value::Bool(health_checks.get(idx).and_then(|v| *v).unwrap_or(false))
        } else {
            Value::Null
        };
        routes.push(json!({
            "rank": idx + 1,
            "id": r.id,
            "enabled": r.enabled != Some(false),
            "type": r.route_type,
            "engine": engine,
            "label": r.label.as_deref().unwrap_or(&r.id),
            "model": r.model,
            "baseUrl": r.base_url,
            "apiKeyEnv": r.api_key_env,
            "keySet": key_set,
            "localHealthCheck": local_check,
            "localOnline": local_online,
            "aliases": r.aliases,
            "tags": r.tags,
            "timeoutMs": r.timeout_ms.unwrap_or(60_000),
            "defaultEffort": route_default_str(r, "defaultEffort"),
            "defaultContextWindow": route_default_str(r, "defaultContextWindow"),
        }));
    }

    let mut tiers = Map::new();
    for name in TIER_NAMES {
        let t = inputs.cfg.tiers.get(*name);
        let label = t
            .and_then(|tc| tc.extra.get("label"))
            .and_then(Value::as_str)
            .unwrap_or(name);
        let description = t
            .and_then(|tc| tc.extra.get("description"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let fallback_tier = t.and_then(|tc| tc.fallback_tier.clone());
        let permission_policy = t
            .and_then(|tc| tc.extra.get("permissionPolicy"))
            .and_then(Value::as_str)
            .filter(|p| PERMISSION_POLICIES.contains(p))
            .unwrap_or("inherit");
        let tier_routes: Vec<String> = t
            .map(|tc| {
                tc.routes
                    .iter()
                    .filter(|id| route_ids.contains(id.as_str()))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        tiers.insert(
            (*name).to_string(),
            json!({
                "name": name,
                "label": label,
                "description": description,
                "fallbackTier": fallback_tier,
                "permissionPolicy": permission_policy,
                "routes": tier_routes,
            }),
        );
    }

    let config_path_str = state.config_path.to_string_lossy().into_owned();
    let config_file_uri = format!("file:///{}", config_path_str.replace('\\', "/"));
    let routing_strategy = inputs
        .cfg
        .routing
        .as_ref()
        .and_then(|r| r.strategy.as_deref())
        .unwrap_or("adaptive");
    let active_tasks: Vec<ActiveTaskView> = lock_unpoisoned(&state.active_tasks)
        .values()
        .cloned()
        .collect();
    let recent_runs: Vec<RecentRunView> = lock_unpoisoned(&state.recent_runs).clone();

    Ok(json!({
        "version": SERVER_VERSION,
        "routingStrategy": routing_strategy,
        "engineLeases": inputs.engine_leases,
        "configPath": config_path_str,
        "configFileUri": config_file_uri,
        "cliScript": inputs.cfg.acp.cli_script,
        "cliAvailable": inputs.cli_available,
        "acpPermissionPolicy": resolve_permission_policy(&inputs.cfg, None),
        "enginesAvailable": inputs.engines_available,
        "pausedSessionsCount": paused_sessions_count(),
        "updatedAt": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "locale": resolve_locale(),
        "activeTasks": active_tasks,
        "recentRuns": recent_runs,
        "routes": routes,
        "tiers": Value::Object(tiers),
        "cooldowns": inputs.cooldowns,
        "circuitBreakers": inputs.circuit_breakers,
        "adaptiveScores": inputs.adaptive_scores,
        "recentTraces": inputs.recent_traces,
        "usageToday": inputs.usage_today,
        "budgets": inputs.budgets,
        "planGuardrails": inputs.plan_guardrails,
        "proServices": inputs.pro_services,
        "proMode": inputs.pro_mode,
    }))
}

/// Build live capabilities report for `get_router_capabilities` and `agyro://capabilities`.
pub async fn build_capabilities_for_state(
    state: &ServerRuntimeState,
) -> Result<CapabilitiesReport, ConfigError> {
    let external_balances = fetch_balances_non_blocking(600).await;
    let config_path = state.config_path.clone();
    let locks_dir = state.locks_dir();
    let ledger_path = state.ledger_path.clone();

    tokio::task::spawn_blocking(move || {
        let cfg = load_config(&config_path)?;
        let engines_available = compute_engines_available(&cfg);
        let raw_cd = get_all_cooldowns();
        let cooldowns: BTreeMap<String, CooldownInfo> = raw_cd
            .into_iter()
            .map(|(k, v)| (k, v.to_cooldown_info()))
            .collect();
        let raw_health = compute_route_health_map(ledger_path.as_deref(), 24.0, None);
        let health_stats: BTreeMap<String, RouteHealthStat> = raw_health
            .into_iter()
            .map(|(k, v)| (k, v.to_health_stat()))
            .collect();
        let cb_snapshot = get_circuit_breaker_snapshot(None);
        let gamma = cfg.routing.as_ref().and_then(|r| r.gamma).unwrap_or(0.85);
        let min_samples = cfg
            .routing
            .as_ref()
            .and_then(|r| r.min_samples)
            .unwrap_or(5);
        let raw_adaptive = compute_adaptive_route_scores(&AdaptiveScoresOptions {
            ledger_path: ledger_path.as_deref(),
            gamma,
            min_samples,
            window_days: 14,
            kind: Some("delegate"),
            now_ms: None,
        });
        let adaptive_scores = raw_adaptive
            .into_iter()
            .map(|(k, v)| (k, v.to_route_score()))
            .collect();
        let caps = engine_caps_from_config(&cfg);
        let active_locks_hash = get_busy_engines_snapshot(&caps, Some(&locks_dir));
        let active_locks: BTreeMap<String, bool> = active_locks_hash.into_iter().collect();
        let routing_strategy = cfg
            .routing
            .as_ref()
            .and_then(|r| r.strategy.as_deref())
            .unwrap_or("adaptive")
            .to_string();

        Ok(build_capabilities_report(
            &cfg,
            &CapabilitiesOptions {
                ledger_path: ledger_path.as_deref(),
                engines_available: Some(&engines_available),
                cooldowns: Some(&cooldowns),
                health_stats: Some(&health_stats),
                optional_services: None,
                external_balances: external_balances.as_ref(),
                circuit_breaker_snapshot: Some(&cb_snapshot),
                adaptive_scores: Some(&adaptive_scores),
                active_locks: Some(&active_locks),
                routing_strategy: Some(&routing_strategy),
                now_ms: None,
            },
        ))
    })
    .await
    .map_err(|e| ConfigError::Validation(format!("capabilities join error: {e}")))?
}
