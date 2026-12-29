//! Route & tier management (`manage_router_models`), model listing, usage, and capabilities handlers.

use std::path::Path;
use std::sync::OnceLock;

use agyro_acp::PERMISSION_POLICIES;
use agyro_core::config::{load_config, save_config, RouteConfig, RouterConfig, RoutingConfig};
use agyro_core::usage::{
    clear_all_cooldowns, clear_route_cooldown, compute_all_monthly_costs, fetch_external_balances,
    format_usage_markdown, read_usage_summary,
};
use regex::Regex;
use serde_json::{json, Value};

use crate::runtime_state::{build_capabilities_for_state, build_router_state, ServerRuntimeState};
use crate::schemas::{mcp_is_error, mcp_text, mcp_with_state};

fn env_name_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[A-Z][A-Z0-9_]{2,}$").ok())
        .as_ref()
}

fn is_valid_env_name(name: &str) -> bool {
    env_name_regex().is_some_and(|re| re.is_match(name))
}

fn cascade_order_summary(cfg: &RouterConfig) -> String {
    cfg.cascade
        .iter()
        .map(|r| {
            if r.enabled == Some(false) {
                format!("{}(off)", r.id)
            } else {
                r.id.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" > ")
}

fn format_list_markdown(st: &Value) -> String {
    let engines_line = st
        .get("enginesAvailable")
        .and_then(Value::as_object)
        .map(|m| {
            m.iter()
                .map(|(n, ok)| {
                    format!(
                        "{n}: {}",
                        if ok.as_bool() == Some(true) {
                            "OK"
                        } else {
                            "BRAK"
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join(" · ")
        })
        .unwrap_or_default();

    let cfg_path = st.get("configPath").and_then(Value::as_str).unwrap_or("");
    let cli_ok = st.get("cliAvailable").and_then(Value::as_bool) == Some(true);
    let cli_script = st.get("cliScript").and_then(Value::as_str).unwrap_or("");
    let policy = st
        .get("acpPermissionPolicy")
        .and_then(Value::as_str)
        .unwrap_or("turbo");

    let mut lines = vec![
        format!("Config: {cfg_path}"),
        format!(
            "Command Code CLI: {} ({cli_script})",
            if cli_ok { "OK" } else { "BRAK" }
        ),
        format!("Silniki ACP: {engines_line}"),
        format!("Uprawnienia ACP: {policy}"),
        String::new(),
        "| # | id | typ | silnik | model | enabled | klucz (env) | lokalna usługa |".to_string(),
        "|---|----|-----|--------|-------|---------|-------------|----------------|".to_string(),
    ];

    if let Some(routes) = st.get("routes").and_then(Value::as_array) {
        for r in routes {
            let rank = r.get("rank").and_then(Value::as_u64).unwrap_or(0);
            let id = r.get("id").and_then(Value::as_str).unwrap_or("");
            let rtype = r.get("type").and_then(Value::as_str).unwrap_or("");
            let engine = r.get("engine").and_then(Value::as_str).unwrap_or("");
            let model = r.get("model").and_then(Value::as_str).unwrap_or("");
            let enabled = r.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            let key = if rtype == "openai_chat" {
                let env_name = r.get("apiKeyEnv").and_then(Value::as_str).unwrap_or("");
                let set = r.get("keySet").and_then(Value::as_bool) == Some(true);
                format!("{env_name}={}", if set { "ustawiony" } else { "BRAK" })
            } else {
                "— (BYOK)".to_string()
            };
            let local = if r.get("localHealthCheck").and_then(Value::as_bool) == Some(true) {
                if r.get("localOnline").and_then(Value::as_bool) == Some(true) {
                    "online"
                } else {
                    "offline"
                }
            } else {
                "—"
            };
            lines.push(format!(
                "| {rank} | {id} | {rtype} | {engine} | {model} | {enabled} | {key} | {local} |"
            ));
        }
    }
    lines.join("\n")
}

/// Build the full `list_router_models` / `open_router_panel` MCP response with full GUI state.
pub async fn list_models(state: &ServerRuntimeState) -> Value {
    match build_router_state(state).await {
        Ok(st) => {
            let md = format_list_markdown(&st);
            mcp_with_state(md, st, false)
        }
        Err(err) => mcp_text(format!("Błąd odczytu konfiguracji: {err}"), true),
    }
}

/// `list_router_models` tool handler honoring `include_ui_state`.
pub async fn list_router_models_tool(state: &ServerRuntimeState, include_ui_state: bool) -> Value {
    let full = list_models(state).await;
    if mcp_is_error(&full) || include_ui_state {
        return full;
    }
    let summary_text = full
        .pointer("/content/0/text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let sc = full.get("structuredContent");
    let route_count = sc
        .and_then(|s| s.get("routes"))
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let cooldowns_count = sc
        .and_then(|s| s.get("cooldowns"))
        .and_then(Value::as_object)
        .map_or(0, serde_json::Map::len);
    let compact = json!({
        "version": sc.and_then(|s| s.get("version")),
        "proMode": sc.and_then(|s| s.get("proMode")),
        "routingStrategy": sc.and_then(|s| s.get("routingStrategy")),
        "acpPermissionPolicy": sc.and_then(|s| s.get("acpPermissionPolicy")),
        "routeCount": route_count,
        "activeCooldownsCount": cooldowns_count,
    });
    mcp_with_state(summary_text, compact, false)
}

/// Synchronous core of `manage_router_models` covering all 12 actions.
pub fn manage_router_models_sync(config_path: &Path, args: &Value) -> Value {
    let mut cfg = match load_config(config_path) {
        Ok(c) => c,
        Err(err) => return mcp_text(format!("Błąd odczytu konfiguracji: {err}"), true),
    };
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();

    match action {
        "add_route" => {
            let Some(route_val) = args.get("route").and_then(Value::as_object) else {
                return mcp_text("route wymaga id, type, model.", true);
            };
            let id = route_val.get("id").and_then(Value::as_str).unwrap_or("");
            let rtype = route_val.get("type").and_then(Value::as_str).unwrap_or("");
            let model = route_val.get("model").and_then(Value::as_str).unwrap_or("");
            if id.is_empty() || rtype.is_empty() || model.is_empty() {
                return mcp_text("route wymaga id, type, model.", true);
            }
            if rtype != "acp" && rtype != "openai_chat" {
                return mcp_text("type: acp | openai_chat.", true);
            }
            if cfg.cascade.iter().any(|r| r.id == id) {
                return mcp_text(format!("Trasa {id} już istnieje."), true);
            }
            if rtype == "openai_chat" {
                let base_url = route_val
                    .get("baseUrl")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let api_key_env = route_val
                    .get("apiKeyEnv")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if base_url.is_empty() || api_key_env.is_empty() {
                    return mcp_text("openai_chat wymaga baseUrl i apiKeyEnv.", true);
                }
                if !is_valid_env_name(api_key_env) {
                    return mcp_text(
                        "apiKeyEnv musi być NAZWĄ zmiennej środowiskowej (np. MY_API_KEY), nie samym kluczem.",
                        true,
                    );
                }
            }
            let mut merged = serde_json::Map::new();
            merged.insert("enabled".to_string(), Value::Bool(true));
            merged.insert("aliases".to_string(), Value::Array(Vec::new()));
            merged.insert("tags".to_string(), Value::Array(Vec::new()));
            merged.insert("timeoutMs".to_string(), json!(60_000));
            for (k, v) in route_val {
                merged.insert(k.clone(), v.clone());
            }
            let route: RouteConfig = match serde_json::from_value(Value::Object(merged)) {
                Ok(r) => r,
                Err(err) => return mcp_text(format!("Niepoprawna definicja trasy: {err}"), true),
            };
            cfg.cascade.push(route);
        }
        "remove_route" => {
            let target_id = args.get("id").and_then(Value::as_str).unwrap_or("");
            let Some(idx) = cfg.cascade.iter().position(|r| r.id == target_id) else {
                return mcp_text(format!("Brak trasy {target_id}."), true);
            };
            cfg.cascade.remove(idx);
            for tier in cfg.tiers.values_mut() {
                tier.routes.retain(|rid| rid != target_id);
            }
        }
        "toggle_route" => {
            let target_id = args.get("id").and_then(Value::as_str).unwrap_or("");
            let Some(route) = cfg.cascade.iter_mut().find(|r| r.id == target_id) else {
                return mcp_text(format!("Brak trasy {target_id}."), true);
            };
            let next = match args.get("enabled").and_then(Value::as_bool) {
                Some(b) => b,
                None => route.enabled == Some(false),
            };
            route.enabled = Some(next);
        }
        "reorder_cascade" => {
            let order: Vec<&str> = args
                .get("order")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let mut picked = Vec::new();
            let mut picked_ids = Vec::new();
            for id in order {
                if let Some(r) = cfg.cascade.iter().find(|r| r.id == id) {
                    if !picked_ids.iter().any(|p: &String| p == &r.id) {
                        picked_ids.push(r.id.clone());
                        picked.push(r.clone());
                    }
                }
            }
            for r in &cfg.cascade {
                if !picked_ids.iter().any(|p| p == &r.id) {
                    picked.push(r.clone());
                }
            }
            cfg.cascade = picked;
        }
        "set_default_acp_model" => {
            let model_id = args.get("model_id").and_then(Value::as_str).unwrap_or("");
            let Some(idx) = cfg
                .cascade
                .iter()
                .position(|r| r.route_type == "acp" && (r.id == model_id || r.model == model_id))
            else {
                return mcp_text(format!("Brak trasy ACP: {model_id}."), true);
            };
            let picked = cfg.cascade.remove(idx);
            cfg.cascade.insert(0, picked);
        }
        "reorder_tier" => {
            let t_name = args.get("tier").and_then(Value::as_str).unwrap_or("");
            if t_name.is_empty() || !cfg.tiers.contains_key(t_name) {
                return mcp_text(format!("Nieznany tier: {t_name}."), true);
            }
            let valid_ids: Vec<String> = args
                .get("order")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .filter(|id| cfg.cascade.iter().any(|r| r.id == *id))
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            if let Some(tier) = cfg.tiers.get_mut(t_name) {
                let mut reordered = valid_ids;
                for existing in &tier.routes {
                    if !reordered.iter().any(|x| x == existing) {
                        reordered.push(existing.clone());
                    }
                }
                tier.routes = reordered;
            }
        }
        "assign_tier_route" => {
            let t_name = args.get("tier").and_then(Value::as_str).unwrap_or("");
            if t_name.is_empty() || !cfg.tiers.contains_key(t_name) {
                return mcp_text(format!("Nieznany tier: {t_name}."), true);
            }
            let target_id = args.get("id").and_then(Value::as_str).unwrap_or("");
            if !cfg.cascade.iter().any(|r| r.id == target_id) {
                return mcp_text(format!("Brak trasy {target_id}."), true);
            }
            if let Some(tier) = cfg.tiers.get_mut(t_name) {
                if !tier.routes.iter().any(|rid| rid == target_id) {
                    tier.routes.push(target_id.to_string());
                }
            }
        }
        "remove_tier_route" => {
            let t_name = args.get("tier").and_then(Value::as_str).unwrap_or("");
            if t_name.is_empty() || !cfg.tiers.contains_key(t_name) {
                return mcp_text(format!("Nieznany tier: {t_name}."), true);
            }
            let target_id = args.get("id").and_then(Value::as_str).unwrap_or("");
            if let Some(tier) = cfg.tiers.get_mut(t_name) {
                tier.routes.retain(|rid| rid != target_id);
            }
        }
        "set_tier_fallback" => {
            let t_name = args.get("tier").and_then(Value::as_str).unwrap_or("");
            if t_name.is_empty() || !cfg.tiers.contains_key(t_name) {
                return mcp_text(format!("Nieznany tier: {t_name}."), true);
            }
            let fb = args
                .get("fallbackTier")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !fb.is_empty() && !cfg.tiers.contains_key(fb) {
                return mcp_text(format!("Nieznany fallbackTier: {fb}."), true);
            }
            if fb == t_name {
                return mcp_text("fallbackTier nie może wskazywać na ten sam tier.", true);
            }
            if let Some(tier) = cfg.tiers.get_mut(t_name) {
                tier.fallback_tier = if fb.is_empty() {
                    None
                } else {
                    Some(fb.to_string())
                };
            }
        }
        "clear_cooldown" => {
            if let Some(id) = args
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let cleared = clear_route_cooldown(id);
                return mcp_text(
                    if cleared {
                        format!("Wyczyszczono cooldown dla {id}.")
                    } else {
                        format!("Brak aktywnego cooldownu dla {id}.")
                    },
                    false,
                );
            }
            let kind = args
                .get("kind")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());
            let count = clear_all_cooldowns(kind);
            let suffix = kind.map_or_else(String::new, |k| format!(", typ: {k}"));
            return mcp_text(format!("Wyczyszczono cooldowny ({count}{suffix})."), false);
        }
        "set_permission_policy" => {
            let policy = args
                .get("policy")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let t_name = args
                .get("tier")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !t_name.is_empty() {
                let Some(tier) = cfg.tiers.get_mut(t_name) else {
                    return mcp_text(format!("Nieznany tier: {t_name}."), true);
                };
                if policy == "inherit" || policy.is_empty() {
                    tier.extra.shift_remove("permissionPolicy");
                } else if PERMISSION_POLICIES.contains(&policy) {
                    tier.extra.insert(
                        "permissionPolicy".to_string(),
                        Value::String(policy.to_string()),
                    );
                } else {
                    return mcp_text(
                        format!(
                            "Nieznana polityka uprawnień: {policy} (dozwolone: turbo, edits_only, ask, inherit)."
                        ),
                        true,
                    );
                }
            } else {
                if policy == "inherit" {
                    return mcp_text(
                        "Polityka \"inherit\" jest dozwolona tylko przy wskazaniu konkretnego tieru (tier).",
                        true,
                    );
                }
                if !PERMISSION_POLICIES.contains(&policy) {
                    return mcp_text(
                        format!(
                            "Nieznana polityka uprawnień: {policy} (dozwolone: turbo, edits_only, ask)."
                        ),
                        true,
                    );
                }
                cfg.acp.permission_policy = Some(policy.to_string());
            }
            if let Err(err) = save_config(config_path, &cfg) {
                return mcp_text(format!("Błąd zapisu konfiguracji: {err}"), true);
            }
            let scope = if t_name.is_empty() {
                "global".to_string()
            } else {
                format!("tier {t_name}")
            };
            let display_policy = if !t_name.is_empty() && (policy == "inherit" || policy.is_empty())
            {
                "inherit"
            } else {
                policy
            };
            return mcp_text(
                format!("OK: set_permission_policy ({scope} -> {display_policy})."),
                false,
            );
        }
        "set_routing_strategy" => {
            let strategy = args
                .get("strategy")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if !matches!(strategy, "bandit" | "adaptive" | "static") {
                return mcp_text(
                    format!(
                        "Nieznana strategia: {strategy} (dozwolone: bandit, adaptive, static)."
                    ),
                    true,
                );
            }
            let mut routing = cfg.routing.take().unwrap_or_else(RoutingConfig::default);
            routing.strategy = Some(strategy.to_string());
            cfg.routing = Some(routing);
            if let Err(err) = save_config(config_path, &cfg) {
                return mcp_text(format!("Błąd zapisu konfiguracji: {err}"), true);
            }
            return mcp_text(format!("OK: set_routing_strategy ({strategy})."), false);
        }
        other => {
            return mcp_text(format!("Nieznana akcja: {other}"), true);
        }
    }

    if let Err(err) = save_config(config_path, &cfg) {
        return mcp_text(format!("Błąd zapisu konfiguracji: {err}"), true);
    }
    mcp_text(
        format!("OK: {action}. Kolejność: {}", cascade_order_summary(&cfg)),
        false,
    )
}

/// Async MCP handler for `manage_router_models`.
pub async fn manage_router_models(state: &ServerRuntimeState, args: &Value) -> Value {
    let config_path = state.config_path.clone();
    let args_owned = args.clone();
    let res = match tokio::task::spawn_blocking(move || {
        manage_router_models_sync(&config_path, &args_owned)
    })
    .await
    {
        Ok(v) => v,
        Err(err) => return mcp_text(format!("Błąd wątku manage_router_models: {err}"), true),
    };

    let action = args.get("action").and_then(Value::as_str).unwrap_or("");
    if matches!(action, "set_permission_policy" | "set_routing_strategy") && !mcp_is_error(&res) {
        if let Ok(st) = build_router_state(state).await {
            let txt = res
                .pointer("/content/0/text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            return mcp_with_state(txt, st, false);
        }
    }
    res
}

/// MCP handler for `get_router_usage`.
pub async fn handle_get_router_usage(state: &ServerRuntimeState, args: &Value) -> Value {
    let period = args
        .get("period")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("7d")
        .to_string();
    let refresh_balances = args
        .get("refresh_balances")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_ui_state = args
        .get("include_ui_state")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let balances = if refresh_balances {
        Some(fetch_external_balances(false, None).await)
    } else {
        None
    };

    let config_path = state.config_path.clone();
    let ledger_path = state.ledger_path.clone();
    let period_clone = period.clone();
    let balances_clone = balances.clone();
    let (summary, md) = match tokio::task::spawn_blocking(move || {
        let sum = read_usage_summary(&period_clone, ledger_path.as_deref());
        let budgets = load_config(&config_path)
            .ok()
            .map(|cfg| compute_all_monthly_costs(&cfg, ledger_path.as_deref(), None));
        let markdown = format_usage_markdown(&sum, balances_clone.as_ref(), budgets.as_ref());
        (sum, markdown)
    })
    .await
    {
        Ok(pair) => pair,
        Err(err) => return mcp_text(format!("Błąd odczytu zużycia: {err}"), true),
    };

    let mut st = match build_router_state(state).await {
        Ok(v) => v,
        Err(err) => return mcp_text(format!("Błąd stanu routera: {err}"), true),
    };

    if include_ui_state {
        if let Some(obj) = st.as_object_mut() {
            obj.insert(
                "usageReport".to_string(),
                serde_json::to_value(&summary).unwrap_or(Value::Null),
            );
            obj.insert(
                "externalBalances".to_string(),
                match &balances {
                    Some(b) => serde_json::to_value(b).unwrap_or(Value::Null),
                    None => Value::Null,
                },
            );
        }
        mcp_with_state(md, st, false)
    } else {
        let cooldowns_count = st
            .get("cooldowns")
            .and_then(Value::as_object)
            .map_or(0, serde_json::Map::len);
        mcp_with_state(
            md,
            json!({
                "version": st.get("version"),
                "period": period,
                "totals": summary.totals,
                "activeCooldownsCount": cooldowns_count,
            }),
            false,
        )
    }
}

/// MCP handler for `get_router_capabilities`.
pub async fn handle_get_router_capabilities(state: &ServerRuntimeState) -> Value {
    match build_capabilities_for_state(state).await {
        Ok(report) => {
            let md = report.markdown.clone();
            let structured = serde_json::to_value(&report).unwrap_or_else(|_| json!({}));
            mcp_with_state(md, structured, false)
        }
        Err(err) => mcp_text(format!("Błąd capabilities: {err}"), true),
    }
}
