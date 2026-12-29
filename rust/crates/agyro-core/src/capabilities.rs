//! Capabilities report for `agyro-core`.
//!
//! 1:1 parity with `router/capabilities.mjs`: builds a token-efficient snapshot
//! of plan guardrails, exhausted providers, tier definitions, Pro capabilities
//! (including Jules sunset `2026-12-31T23:59:59Z`), the 9-category routing matrix,
//! and a human-readable Markdown summary.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use chrono::DateTime;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::circuit_breaker::CbSnapshot;
use crate::config::{
    route_family, select_routes, AdaptiveRouteScore, CooldownInfo, ExhaustedProviders,
    RouteHealthStat, RouterConfig, SelectRoutesOptions,
};
use crate::guardrails::{
    compute_plan_guardrails_status, detect_optional_services, get_plan_limits, GuardrailsOptions,
    OptionalServices, PlanGuardrailsStatus,
};
use crate::usage::{
    compute_exhausted_providers, exhausted_providers_flags, iso_from_ms, now_ms_utc,
    DeepSeekBalanceInfo, ExternalBalances,
};

const JULES_NOTE: &str = "Google Jules shuts down December 31, 2026 (unified into Antigravity).";
const JULES_SUNSET_RFC3339: &str = "2026-12-31T23:59:59Z";
const COLAB_GUIDANCE: &str =
    "Use official colab-mcp open_colab_browser_connection for interactive GPU notebooks.";

/// Options passed to [`build_capabilities_report`].
#[derive(Debug, Clone, Default)]
pub struct CapabilitiesOptions<'a> {
    pub ledger_path: Option<&'a Path>,
    pub engines_available: Option<&'a BTreeMap<String, bool>>,
    pub cooldowns: Option<&'a BTreeMap<String, CooldownInfo>>,
    pub health_stats: Option<&'a BTreeMap<String, RouteHealthStat>>,
    pub optional_services: Option<OptionalServices>,
    pub external_balances: Option<&'a ExternalBalances>,
    pub circuit_breaker_snapshot: Option<&'a CbSnapshot>,
    pub adaptive_scores: Option<&'a BTreeMap<String, AdaptiveRouteScore>>,
    pub active_locks: Option<&'a BTreeMap<String, bool>>,
    pub routing_strategy: Option<&'a str>,
    pub now_ms: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitiesSummary {
    pub pro_mode: String,
    pub generated_at: String,
    pub optional_services: OptionalServices,
    pub route_count: usize,
    pub tier_count: usize,
    pub health_tracked_routes: usize,
    pub active_cooldowns: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeepSeekLimitView {
    pub ok: bool,
    pub is_available: Option<bool>,
    pub balances: Vec<DeepSeekBalanceInfo>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenRouterCreditsView {
    pub ok: bool,
    pub usage: Option<f64>,
    pub usage_daily: Option<f64>,
    pub limit_remaining: Option<f64>,
    pub remaining_credits: Option<f64>,
    pub total_credits: Option<f64>,
    pub is_free_tier: Option<bool>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenRouterFreeView {
    pub used_1m: u64,
    pub rpm_limit: u64,
    pub remaining_1m: u64,
    pub used_24h: u64,
    pub daily_limit: u64,
    pub remaining_24h: u64,
    pub pct: f64,
    pub warn: bool,
    pub blocked: bool,
    pub blocked_by: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenRouterLimitView {
    pub credits: Option<OpenRouterCreditsView>,
    pub free: OpenRouterFreeView,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SiliconFlowLimitView {
    pub ok: bool,
    pub balance: Option<Value>,
    pub total_balance: Option<Value>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderLimitsView {
    pub fetched_at: Option<String>,
    pub deepseek: Option<DeepSeekLimitView>,
    pub openrouter: OpenRouterLimitView,
    pub siliconflow: Option<SiliconFlowLimitView>,
    pub exhausted_providers: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TierSummary {
    pub label: String,
    pub fallback_tier: Option<String>,
    pub routes: Vec<String>,
    pub route_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoutingMatrixEntry {
    pub primary: String,
    pub fallback: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
}

/// Complete capabilities snapshot matching `buildCapabilitiesReport` output in `capabilities.mjs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitiesReport {
    pub pro_mode: String,
    pub summary: CapabilitiesSummary,
    pub plan_guardrails: PlanGuardrailsStatus,
    pub exhausted_providers: BTreeMap<String, String>,
    pub provider_limits: ProviderLimitsView,
    pub tiers: IndexMap<String, TierSummary>,
    pub pro_capabilities: IndexMap<String, Value>,
    pub routing_matrix: IndexMap<String, RoutingMatrixEntry>,
    pub markdown: String,
}

fn num_val(v: Option<&Value>, fallback: f64) -> f64 {
    v.and_then(|val| {
        val.as_f64()
            .or_else(|| val.as_str().and_then(|s| s.parse::<f64>().ok()))
    })
    .filter(|n| n.is_finite())
    .unwrap_or(fallback)
}

fn bool_enabled(obj: Option<&Value>) -> bool {
    obj.and_then(|v| v.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

fn pro_mode_for(s: &OptionalServices) -> &'static str {
    if s.gemini_api_key && s.gemini_cli {
        "active"
    } else if s.gemini_api_key || s.gemini_cli || s.colab_mcp || s.gcloud || s.firebase {
        "partial"
    } else {
        "standalone"
    }
}

struct CapStatusInput {
    enabled: bool,
    available: bool,
    blocked: bool,
    warn: bool,
}

fn status_for(inp: CapStatusInput) -> &'static str {
    if !inp.enabled {
        "disabled"
    } else if inp.blocked {
        "blocked"
    } else if !inp.available {
        "unavailable"
    } else if inp.warn {
        "warn"
    } else {
        "available"
    }
}

fn jules_sunset_ms() -> i64 {
    DateTime::parse_from_rfc3339(JULES_SUNSET_RFC3339)
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(1_798_761_599_000)
}

struct TierDescriptor {
    label: String,
    route_id: Option<String>,
}

struct SelectContext<'a> {
    cfg: &'a RouterConfig,
    opts: &'a CapabilitiesOptions<'a>,
    exhausted_flags: Option<&'a ExhaustedProviders>,
    gemini_usable: bool,
}

impl<'a> SelectContext<'a> {
    fn describe_tier(&self, tier: &str, skip_ids: &[&str]) -> TierDescriptor {
        let strategy = self
            .opts
            .routing_strategy
            .or_else(|| {
                self.cfg
                    .routing
                    .as_ref()
                    .and_then(|r| r.strategy.as_deref())
            })
            .unwrap_or("adaptive");
        let sel = select_routes(
            self.cfg,
            &SelectRoutesOptions {
                tier: Some(tier),
                health_stats: self.opts.health_stats.filter(|m| !m.is_empty()),
                cooldowns: self.opts.cooldowns.filter(|m| !m.is_empty()),
                engines_available: self.opts.engines_available.filter(|m| !m.is_empty()),
                exhausted_providers: self.exhausted_flags,
                check_keys: true,
                allow_edits: tier != "reviewer",
                circuit_breaker_snapshot: self.opts.circuit_breaker_snapshot,
                adaptive_scores: self.opts.adaptive_scores,
                active_locks: self.opts.active_locks,
                routing_strategy: Some(strategy),
                ..Default::default()
            },
        );
        let skip: HashSet<&str> = skip_ids.iter().copied().collect();
        let chosen = sel
            .iter()
            .find(|r| {
                !(route_family(r) == "gemini" && !self.gemini_usable)
                    && !skip.contains(r.id.as_str())
            })
            .or_else(|| sel.iter().find(|r| !skip.contains(r.id.as_str())));
        match chosen {
            Some(r) => TierDescriptor {
                label: format!("delegate_smart_task tier={tier} -> {}", r.id),
                route_id: Some(r.id.clone()),
            },
            None => TierDescriptor {
                label: format!("delegate_smart_task tier={tier}"),
                route_id: None,
            },
        }
    }

    fn describe_or(&self, skip_id: Option<&str>, tier: &str) -> String {
        let skip: Vec<&str> = skip_id.into_iter().collect();
        let d = self.describe_tier(tier, &skip);
        if d.route_id.is_some() {
            d.label
        } else {
            format!("delegate_smart_task tier={tier}")
        }
    }
}

/// Build the full capabilities report for `cfg`.
pub fn build_capabilities_report(
    cfg: &RouterConfig,
    opts: &CapabilitiesOptions<'_>,
) -> CapabilitiesReport {
    let now = opts.now_ms.unwrap_or_else(now_ms_utc);
    let services = opts
        .optional_services
        .clone()
        .unwrap_or_else(|| detect_optional_services(cfg, false));
    let plan_guardrails = compute_plan_guardrails_status(
        cfg,
        &GuardrailsOptions {
            ledger_path: opts.ledger_path,
            now_ms: Some(now),
            external_balances: opts.external_balances,
        },
    );
    let orf_blocked_by = if plan_guardrails.openrouter_free.blocked {
        Some(
            plan_guardrails
                .openrouter_free
                .blocked_by
                .as_deref()
                .unwrap_or("limit"),
        )
    } else {
        None
    };
    let exhausted_providers = compute_exhausted_providers(opts.external_balances, orf_blocked_by);
    let exhausted_flags =
        (!exhausted_providers.is_empty()).then(|| exhausted_providers_flags(&exhausted_providers));

    let limits = get_plan_limits(cfg);
    let pro_mode = pro_mode_for(&services).to_string();

    let gc = &plan_guardrails.google_credits;
    let cli = &plan_guardrails.gemini_cli;
    let colab = &plan_guardrails.colab_pro;
    let orf = &plan_guardrails.openrouter_free;
    let gemini_usable = services.gemini_api_key && !gc.blocked;

    // proCapabilities
    let batch_enabled = bool_enabled(limits.get("geminiBatch"));
    let batch_discount = num_val(limits.pointer("/geminiBatch/discountFactor"), 0.5);
    let batch_available = services.gemini_api_key && batch_enabled && !gc.blocked;

    let cache_enabled = bool_enabled(limits.get("geminiCache"));
    let cache_default_ttl =
        num_val(limits.pointer("/geminiCache/defaultTtlSeconds"), 1800.0) as u64;
    let cache_max_ttl = num_val(limits.pointer("/geminiCache/maxTtlSeconds"), 7200.0) as u64;
    let cache_available = services.gemini_api_key && cache_enabled && !gc.blocked;

    let cli_enabled = bool_enabled(limits.get("geminiCli")) && cli.enabled;
    let cli_available = services.gemini_cli && cli_enabled && !cli.blocked;

    let colab_enabled = bool_enabled(limits.get("colabPro")) && colab.enabled;
    let colab_available = services.colab_mcp && colab_enabled && !colab.blocked;

    let cloud_available = services.gcloud || services.firebase;

    let mut pro_capabilities = IndexMap::new();
    pro_capabilities.insert(
        "gemini_batch".to_string(),
        json!({
            "available": batch_available,
            "enabled": batch_enabled,
            "status": status_for(CapStatusInput { enabled: batch_enabled, available: services.gemini_api_key, blocked: gc.blocked, warn: gc.warn }),
            "discountFactor": batch_discount,
            "tool": "submitGeminiBatch / getGeminiBatchStatus",
            "detail": format!(
                "Official batchGenerateContent API at {}% cost (Google credits {:.2}/{:.2} USD).",
                (batch_discount * 100.0).round() as u64,
                gc.spent_usd,
                gc.limit_usd
            ),
        }),
    );
    pro_capabilities.insert(
        "gemini_cache".to_string(),
        json!({
            "available": cache_available,
            "enabled": cache_enabled,
            "status": status_for(CapStatusInput { enabled: cache_enabled, available: services.gemini_api_key, blocked: gc.blocked, warn: gc.warn }),
            "defaultTtlSeconds": cache_default_ttl,
            "maxTtlSeconds": cache_max_ttl,
            "tool": "createGeminiCache / generateWithGeminiCache / deleteGeminiCache",
            "detail": format!("Official cachedContents API; TTL bounded to [60, {cache_max_ttl}]s."),
        }),
    );
    pro_capabilities.insert(
        "gemini_cli".to_string(),
        json!({
            "available": cli_available,
            "enabled": cli_enabled,
            "status": status_for(CapStatusInput { enabled: cli_enabled, available: services.gemini_cli, blocked: cli.blocked, warn: cli.warn }),
            "used24h": cli.used_24h,
            "dailyLimit": cli.daily_limit,
            "remaining24h": cli.remaining_24h,
            "tool": "runGeminiCliReadonly",
            "detail": format!(
                "Official unmodified gemini CLI in read-only mode ({}/{} rolling 24h, sanitized env).",
                cli.used_24h, cli.daily_limit
            ),
        }),
    );
    pro_capabilities.insert(
        "colab_pro".to_string(),
        json!({
            "available": colab_available,
            "enabled": colab_enabled,
            "status": status_for(CapStatusInput { enabled: colab_enabled, available: services.colab_mcp, blocked: colab.blocked, warn: colab.warn }),
            "usedCcu": colab.used_ccu,
            "limitCcu": colab.limit_ccu,
            "remainingCcu": colab.remaining_ccu,
            "tool": "recordColabCcuUsage",
            "guidance": COLAB_GUIDANCE,
            "detail": format!(
                "CCU accounting only ({:.2}/{} CCU this month); never launches or scrapes Colab.",
                colab.used_ccu, colab.limit_ccu
            ),
        }),
    );
    pro_capabilities.insert(
        "cloud_deploy".to_string(),
        json!({
            "available": cloud_available,
            "enabled": true,
            "status": if cloud_available { "available" } else { "unavailable" },
            "tool": "official gcloud / firebase CLI",
            "detail": if cloud_available {
                format!("Detected official CLIs on PATH (gcloud={}, firebase={}).", services.gcloud, services.firebase)
            } else {
                "Install official gcloud and/or firebase CLI to enable cloud deploys.".to_string()
            },
        }),
    );
    pro_capabilities.insert(
        "jules".to_string(),
        json!({
            "status": if now > jules_sunset_ms() { "removed" } else { "deprecated" },
            "available": false,
            "note": JULES_NOTE,
        }),
    );

    // tiers
    let mut tiers = IndexMap::new();
    for (tier_name, tier_cfg) in &cfg.tiers {
        let label = tier_cfg
            .extra
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or(tier_name)
            .to_string();
        tiers.insert(
            tier_name.clone(),
            TierSummary {
                label,
                fallback_tier: tier_cfg.fallback_tier.clone(),
                route_count: tier_cfg.routes.len(),
                routes: tier_cfg.routes.clone(),
            },
        );
    }

    // routingMatrix (all 9 categories)
    let ctx = SelectContext {
        cfg,
        opts,
        exhausted_flags: exhausted_flags.as_ref(),
        gemini_usable,
    };
    let coder1 = ctx.describe_tier("coder", &[]);
    let coder2 = ctx.describe_or(coder1.route_id.as_deref(), "coder");
    let routine1 = ctx.describe_tier("routine", &[]);
    let routine2 = ctx.describe_or(routine1.route_id.as_deref(), "routine");
    let advanced1 = ctx.describe_tier("advanced", &[]);
    let advanced2 = ctx.describe_or(advanced1.route_id.as_deref(), "advanced");
    let reviewer1 = ctx.describe_tier("reviewer", &[]);
    let reviewer2 = ctx.describe_or(reviewer1.route_id.as_deref(), "reviewer");
    let mm1 = ctx.describe_tier("multimodal", &[]);
    let mm2 = ctx.describe_or(mm1.route_id.as_deref(), "multimodal");
    let helium1 = cfg
        .tiers
        .contains_key("helium")
        .then(|| ctx.describe_tier("helium", &[]));

    let multi_file_primary = match helium1 {
        Some(ref h) if h.route_id.is_some() && gemini_usable => h.label.clone(),
        _ => coder1.label.clone(),
    };
    let multi_file_fallback = if multi_file_primary == coder1.label {
        coder2
    } else {
        coder1.label.clone()
    };

    let mut routing_matrix = IndexMap::new();
    routing_matrix.insert(
        "quick_edit".to_string(),
        RoutingMatrixEntry {
            primary: routine1.label.clone(),
            fallback: coder1.label.clone(),
            guidance: None,
        },
    );
    routing_matrix.insert(
        "multi_file_code".to_string(),
        RoutingMatrixEntry {
            primary: multi_file_primary,
            fallback: multi_file_fallback,
            guidance: None,
        },
    );
    routing_matrix.insert(
        "deep_architecture".to_string(),
        RoutingMatrixEntry {
            primary: advanced1.label.clone(),
            fallback: advanced2.clone(),
            guidance: None,
        },
    );
    routing_matrix.insert(
        "bulk_batch_audit".to_string(),
        if batch_available {
            RoutingMatrixEntry {
                primary: "gemini_batch (submitGeminiBatch, 50% discount)".to_string(),
                fallback: if cli_available {
                    "gemini_cli (runGeminiCliReadonly)".to_string()
                } else {
                    routine1.label.clone()
                },
                guidance: None,
            }
        } else {
            RoutingMatrixEntry {
                primary: routine1.label.clone(),
                fallback: if cli_available {
                    "gemini_cli (runGeminiCliReadonly)".to_string()
                } else {
                    routine2
                },
                guidance: None,
            }
        },
    );
    routing_matrix.insert(
        "large_context_cached_qa".to_string(),
        if cache_available {
            RoutingMatrixEntry {
                primary: "gemini_cache (createGeminiCache + generateWithGeminiCache)".to_string(),
                fallback: advanced1.label.clone(),
                guidance: None,
            }
        } else {
            RoutingMatrixEntry {
                primary: advanced1.label.clone(),
                fallback: if cli_available {
                    "gemini_cli (runGeminiCliReadonly)".to_string()
                } else {
                    advanced2
                },
                guidance: None,
            }
        },
    );
    routing_matrix.insert(
        "readonly_code_qa".to_string(),
        if cli_available {
            RoutingMatrixEntry {
                primary: "gemini_cli (runGeminiCliReadonly)".to_string(),
                fallback: routine1.label,
                guidance: None,
            }
        } else {
            RoutingMatrixEntry {
                primary: routine1.label,
                fallback: coder1.label,
                guidance: None,
            }
        },
    );
    routing_matrix.insert(
        "vision_multimodal".to_string(),
        RoutingMatrixEntry {
            primary: mm1.label,
            fallback: mm2,
            guidance: None,
        },
    );
    routing_matrix.insert(
        "code_review".to_string(),
        RoutingMatrixEntry {
            primary: reviewer1.label,
            fallback: reviewer2,
            guidance: None,
        },
    );
    routing_matrix.insert(
        "gpu_ml_compute".to_string(),
        if colab_available {
            RoutingMatrixEntry {
                primary: "colab_pro (official colab-mcp open_colab_browser_connection)".to_string(),
                fallback: "local CPU/GPU compute or Colab web UI (manual)".to_string(),
                guidance: Some(COLAB_GUIDANCE.to_string()),
            }
        } else {
            RoutingMatrixEntry {
                primary: "manual GPU compute (colab-mcp not connected)".to_string(),
                fallback: "local CPU compute or Colab web UI (manual)".to_string(),
                guidance: Some(COLAB_GUIDANCE.to_string()),
            }
        },
    );

    // summary
    let route_count = cfg
        .cascade
        .iter()
        .filter(|r| r.enabled != Some(false))
        .count();
    let summary = CapabilitiesSummary {
        pro_mode: pro_mode.clone(),
        generated_at: iso_from_ms(now),
        optional_services: services,
        route_count,
        tier_count: tiers.len(),
        health_tracked_routes: opts.health_stats.map_or(0, BTreeMap::len),
        active_cooldowns: opts.cooldowns.map_or(0, BTreeMap::len),
    };

    // providerLimits
    let ds_bal = opts
        .external_balances
        .and_then(|b| b.providers.deepseek.as_ref());
    let or_bal = opts
        .external_balances
        .and_then(|b| b.providers.openrouter.as_ref());
    let sf_bal = opts
        .external_balances
        .and_then(|b| b.providers.siliconflow.as_ref());

    let provider_limits = ProviderLimitsView {
        fetched_at: opts.external_balances.map(|b| b.fetched_at.clone()),
        deepseek: ds_bal.map(|d| DeepSeekLimitView {
            ok: d.ok,
            is_available: d.ok.then(|| d.is_available.unwrap_or(false)),
            balances: if d.ok { d.balances.clone() } else { Vec::new() },
            error: (!d.ok).then(|| d.error.clone()).flatten(),
        }),
        openrouter: OpenRouterLimitView {
            credits: or_bal.map(|o| OpenRouterCreditsView {
                ok: o.ok,
                usage: o.ok.then_some(o.usage).flatten(),
                usage_daily: o.ok.then_some(o.usage_daily).flatten(),
                limit_remaining: o.ok.then_some(o.limit_remaining).flatten(),
                remaining_credits: o.ok.then_some(o.remaining_credits).flatten(),
                total_credits: o.ok.then_some(o.total_credits).flatten(),
                is_free_tier: o.ok.then(|| o.is_free_tier.unwrap_or(false)),
                error: (!o.ok).then(|| o.error.clone()).flatten(),
            }),
            free: OpenRouterFreeView {
                used_1m: orf.used_1m,
                rpm_limit: orf.rpm_limit,
                remaining_1m: orf.remaining_1m,
                used_24h: orf.used_24h,
                daily_limit: orf.daily_limit,
                remaining_24h: orf.remaining_24h,
                pct: orf.pct,
                warn: orf.warn,
                blocked: orf.blocked,
                blocked_by: orf.blocked_by.clone(),
                enabled: orf.enabled,
            },
        },
        siliconflow: sf_bal.map(|s| SiliconFlowLimitView {
            ok: s.ok,
            balance: s.ok.then(|| s.balance.clone()).flatten(),
            total_balance: s.ok.then(|| s.total_balance.clone()).flatten(),
            error: (!s.ok).then(|| s.error.clone()).flatten(),
        }),
        exhausted_providers: exhausted_providers.clone(),
    };

    // markdown
    let mut md = Vec::new();
    md.push(format!("# agyro capabilities — proMode: **{pro_mode}**"));
    md.push(String::new());
    md.push("## Plan guardrails".to_string());
    let gc_badge = if gc.blocked {
        " **BLOCKED**"
    } else if gc.warn {
        " **WARN**"
    } else {
        ""
    };
    md.push(format!(
        "- Google credits (month): ${:.2} / ${:.2} ({:.1}%){gc_badge} · {} calls",
        gc.spent_usd, gc.limit_usd, gc.pct, gc.calls
    ));
    let cli_badge = if cli.blocked {
        " **BLOCKED**"
    } else if cli.warn {
        " **WARN**"
    } else {
        ""
    };
    md.push(format!(
        "- Gemini CLI (24h): {} / {}{cli_badge}{}",
        cli.used_24h,
        cli.daily_limit,
        if cli.enabled { "" } else { " (disabled)" }
    ));
    let colab_badge = if colab.blocked {
        " **BLOCKED**"
    } else if colab.warn {
        " **WARN**"
    } else {
        ""
    };
    md.push(format!(
        "- Colab Pro CCU (month): {:.2} / {}{colab_badge}{}",
        colab.used_ccu,
        colab.limit_ccu,
        if colab.enabled { "" } else { " (disabled)" }
    ));
    let orf_badge = if orf.blocked {
        format!(
            " **BLOCKED ({})**",
            orf.blocked_by.as_deref().unwrap_or("limit")
        )
    } else if orf.warn {
        " **WARN**".to_string()
    } else {
        String::new()
    };
    md.push(format!(
        "- OpenRouter :free: {}/{} RPM · {}/{} 24h ({:.1}%){orf_badge}{}",
        orf.used_1m,
        orf.rpm_limit,
        orf.used_24h,
        orf.daily_limit,
        orf.pct,
        if orf.enabled { "" } else { " (disabled)" }
    ));

    md.push(String::new());
    md.push("## Provider limits".to_string());
    if let Some(d) = ds_bal {
        if d.ok {
            let bal_txt = if d.balances.is_empty() {
                "n/a".to_string()
            } else {
                d.balances
                    .iter()
                    .map(|b| format!("{} {}", b.total, b.currency))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            md.push(format!(
                "- **DeepSeek**: available={}, balances={bal_txt}",
                d.is_available.unwrap_or(false)
            ));
        } else {
            md.push(format!(
                "- **DeepSeek**: unavailable ({})",
                d.error.as_deref().unwrap_or("error")
            ));
        }
    } else {
        md.push("- **DeepSeek**: not fetched".to_string());
    }
    let or_cred_txt = match or_bal {
        Some(o) if o.ok => format!(
            "remainingCredits={}, limitRemaining={}, totalCredits={}",
            o.remaining_credits
                .map_or_else(|| "n/a".to_string(), |v| v.to_string()),
            o.limit_remaining
                .map_or_else(|| "n/a".to_string(), |v| v.to_string()),
            o.total_credits
                .map_or_else(|| "n/a".to_string(), |v| v.to_string()),
        ),
        Some(o) => format!("unavailable ({})", o.error.as_deref().unwrap_or("error")),
        None => "not fetched".to_string(),
    };
    md.push(format!(
        "- **OpenRouter**: {or_cred_txt}; :free {}/{} RPM · {}/{} 24h",
        orf.used_1m, orf.rpm_limit, orf.used_24h, orf.daily_limit
    ));
    if let Some(s) = sf_bal {
        if s.ok {
            let bal_txt = s
                .total_balance
                .as_ref()
                .or(s.balance.as_ref())
                .map_or_else(|| "n/a".to_string(), Value::to_string);
            md.push(format!("- **SiliconFlow**: balance={bal_txt}"));
        } else {
            md.push(format!(
                "- **SiliconFlow**: unavailable ({})",
                s.error.as_deref().unwrap_or("error")
            ));
        }
    } else {
        md.push("- **SiliconFlow**: not fetched".to_string());
    }
    let gated = if exhausted_providers.is_empty() {
        "none".to_string()
    } else {
        exhausted_providers
            .iter()
            .map(|(k, r)| format!("{k} ({r})"))
            .collect::<Vec<_>>()
            .join("; ")
    };
    md.push(format!("- **Gated providers**: {gated}"));

    md.push(String::new());
    md.push("## Pro capabilities".to_string());
    for (name, cap) in &pro_capabilities {
        if name == "jules" {
            md.push(format!(
                "- **jules**: {} — {}",
                cap.get("status").and_then(Value::as_str).unwrap_or(""),
                cap.get("note").and_then(Value::as_str).unwrap_or("")
            ));
            continue;
        }
        let avail = cap
            .get("available")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        md.push(format!(
            "- **{name}**: {} ({}) — {}",
            cap.get("status").and_then(Value::as_str).unwrap_or(""),
            if avail { "available" } else { "unavailable" },
            cap.get("tool").and_then(Value::as_str).unwrap_or("")
        ));
    }

    md.push(String::new());
    md.push("## Routing matrix".to_string());
    for (task, entry) in &routing_matrix {
        md.push(format!(
            "- **{task}**: {}; fallback: {}",
            entry.primary, entry.fallback
        ));
    }

    CapabilitiesReport {
        pro_mode,
        summary,
        plan_guardrails,
        exhausted_providers,
        provider_limits,
        tiers,
        pro_capabilities,
        routing_matrix,
        markdown: md.join("\n"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::{DeepSeekBalance, OpenRouterBalance, ProviderBalances, SiliconFlowBalance};
    use std::fs;

    fn sample_cfg() -> RouterConfig {
        serde_json::from_value(json!({
            "acp": {},
            "cascade": [
                { "id": "opencode-hy4-flash-free", "enabled": true, "type": "acp", "engine": "opencode", "model": "opencode/hy4-flash-free", "tags": ["free", "routine"] },
                { "id": "acp-freebuff", "enabled": true, "type": "acp", "engine": "freebuff", "model": "deepseek-v4.1-flash-high", "tags": ["free", "coder"] },
                { "id": "dirac-gemini-4-helium", "enabled": true, "type": "acp", "engine": "dirac", "family": "gemini", "model": "gemini-4-helium", "tags": ["gemini", "coder"] },
                { "id": "opencode-nemotron-3.5-super-vl-free", "enabled": true, "type": "acp", "engine": "opencode", "model": "opencode/nemotron-3.5-super-vl-free", "tags": ["free", "vision", "multimodal"] }
            ],
            "tiers": {
                "helium": { "routes": ["dirac-gemini-4-helium"], "fallbackTier": "advanced" },
                "advanced": { "routes": ["opencode-nemotron-3.5-super-vl-free"], "fallbackTier": "reviewer" },
                "reviewer": { "routes": ["opencode-nemotron-3.5-super-vl-free"], "fallbackTier": "coder" },
                "coder": { "routes": ["acp-freebuff"], "fallbackTier": "routine" },
                "routine": { "routes": ["opencode-hy4-flash-free"], "fallbackTier": null },
                "multimodal": { "routes": ["opencode-nemotron-3.5-super-vl-free"], "fallbackTier": "coder" }
            }
        }))
        .unwrap()
    }

    const MATRIX_KEYS: &[&str] = &[
        "quick_edit",
        "multi_file_code",
        "deep_architecture",
        "bulk_batch_audit",
        "large_context_cached_qa",
        "readonly_code_qa",
        "vision_multimodal",
        "code_review",
        "gpu_ml_compute",
    ];

    #[test]
    fn capabilities_report_active_standalone_partial_and_budget_blocked() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join("usage-ledger.jsonl");
        let blocked_ledger = tmp.path().join("blocked-ledger.jsonl");
        let cfg = sample_cfg();
        let now = DateTime::parse_from_rfc3339("2026-12-20T12:00:00Z")
            .unwrap()
            .timestamp_millis();

        let pro_services = OptionalServices {
            gemini_api_key: true,
            gemini_cli: true,
            gcloud: true,
            firebase: false,
            gitleaks: false,
            mnemon: false,
            colab_mcp: true,
        };
        let pro = build_capabilities_report(
            &cfg,
            &CapabilitiesOptions {
                ledger_path: Some(&ledger),
                optional_services: Some(pro_services.clone()),
                now_ms: Some(now),
                ..Default::default()
            },
        );
        assert_eq!(pro.pro_mode, "active");
        assert_eq!(pro.summary.pro_mode, "active");
        for cap in [
            "gemini_batch",
            "gemini_cache",
            "gemini_cli",
            "colab_pro",
            "cloud_deploy",
        ] {
            assert_eq!(pro.pro_capabilities[cap]["available"], true, "{cap}");
        }
        assert_eq!(pro.pro_capabilities["jules"]["status"], "deprecated");
        assert!(pro.pro_capabilities["jules"]["note"]
            .as_str()
            .unwrap()
            .contains("December 31, 2026"));
        for k in MATRIX_KEYS {
            let entry = pro.routing_matrix.get(*k).unwrap();
            assert!(!entry.primary.is_empty());
            assert!(!entry.fallback.is_empty());
        }
        assert!(pro.routing_matrix["bulk_batch_audit"]
            .primary
            .contains("gemini_batch"));
        assert!(pro.routing_matrix["large_context_cached_qa"]
            .primary
            .contains("gemini_cache"));
        assert!(pro.routing_matrix["readonly_code_qa"]
            .primary
            .contains("gemini_cli"));
        assert!(pro.routing_matrix["gpu_ml_compute"]
            .primary
            .contains("colab_pro"));
        assert!(pro.markdown.contains("active"));
        assert!(pro.markdown.contains("Jules"));

        // Standalone
        let none_services = OptionalServices::default();
        let standalone = build_capabilities_report(
            &cfg,
            &CapabilitiesOptions {
                ledger_path: Some(&ledger),
                optional_services: Some(none_services.clone()),
                now_ms: Some(now),
                ..Default::default()
            },
        );
        assert_eq!(standalone.pro_mode, "standalone");
        for cap in [
            "gemini_batch",
            "gemini_cache",
            "gemini_cli",
            "colab_pro",
            "cloud_deploy",
        ] {
            assert_eq!(standalone.pro_capabilities[cap]["available"], false);
        }
        assert!(!standalone.routing_matrix["bulk_batch_audit"]
            .primary
            .contains("gemini_batch"));
        assert!(!standalone.routing_matrix["gpu_ml_compute"]
            .primary
            .contains("colab_pro"));

        // Partial
        let partial = build_capabilities_report(
            &cfg,
            &CapabilitiesOptions {
                ledger_path: Some(&ledger),
                optional_services: Some(OptionalServices {
                    gemini_api_key: true,
                    ..none_services
                }),
                now_ms: Some(now),
                ..Default::default()
            },
        );
        assert_eq!(partial.pro_mode, "partial");

        // Budget-blocked
        fs::write(
            &blocked_ledger,
            format!(
                "{}\n",
                json!({ "ts": iso_from_ms(now), "kind": "google_cloud", "routeId": "google-cloud", "engine": "google_cloud", "costUsd": 20.0 })
            ),
        )
        .unwrap();
        let blocked = build_capabilities_report(
            &cfg,
            &CapabilitiesOptions {
                ledger_path: Some(&blocked_ledger),
                optional_services: Some(pro_services),
                now_ms: Some(now),
                ..Default::default()
            },
        );
        assert!(blocked.plan_guardrails.google_credits.blocked);
        assert_eq!(blocked.pro_capabilities["gemini_batch"]["available"], false);
        assert_eq!(blocked.pro_capabilities["gemini_cache"]["available"], false);
        assert!(!blocked.routing_matrix["bulk_batch_audit"]
            .primary
            .contains("gemini_batch"));
    }

    #[test]
    fn capabilities_includes_provider_limits_and_exhausted_providers() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join("usage-ledger.jsonl");
        let cfg = sample_cfg();
        let balances = ExternalBalances {
            fetched_at: "2026-12-26T00:00:00.000Z".to_string(),
            cached: false,
            stale: None,
            providers: ProviderBalances {
                deepseek: Some(DeepSeekBalance {
                    ok: true,
                    is_available: Some(false),
                    balances: vec![DeepSeekBalanceInfo {
                        currency: "USD".to_string(),
                        total: "0.00".to_string(),
                        granted: "0.00".to_string(),
                        topped_up: "0.00".to_string(),
                    }],
                    error: None,
                }),
                siliconflow: Some(SiliconFlowBalance {
                    ok: true,
                    balance: Some(json!("0")),
                    total_balance: Some(json!("0.00")),
                    ..Default::default()
                }),
                openrouter: Some(OpenRouterBalance {
                    ok: true,
                    limit_remaining: Some(0.0),
                    remaining_credits: Some(0.0),
                    total_credits: Some(5.0),
                    is_free_tier: Some(false),
                    ..Default::default()
                }),
                opencode: None,
            },
        };
        let rep = build_capabilities_report(
            &cfg,
            &CapabilitiesOptions {
                ledger_path: Some(&ledger),
                optional_services: Some(OptionalServices::default()),
                external_balances: Some(&balances),
                ..Default::default()
            },
        );
        assert!(rep.exhausted_providers.contains_key("deepseek"));
        assert!(rep.exhausted_providers.contains_key("siliconflow"));
        assert!(rep.exhausted_providers.contains_key("openrouter_paid"));
        assert_eq!(
            rep.provider_limits.deepseek.as_ref().unwrap().is_available,
            Some(false)
        );
        assert!(rep.markdown.contains("## Provider limits"));
        assert!(rep.markdown.contains("DeepSeek"));
        assert!(rep.markdown.contains("OpenRouter"));
        assert!(rep.markdown.contains("SiliconFlow"));
    }

    #[test]
    fn jules_status_switches_to_removed_after_sunset() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join("usage-ledger.jsonl");
        let after = DateTime::parse_from_rfc3339("2027-01-01T00:00:00Z")
            .unwrap()
            .timestamp_millis();
        let rep = build_capabilities_report(
            &sample_cfg(),
            &CapabilitiesOptions {
                ledger_path: Some(&ledger),
                optional_services: Some(OptionalServices::default()),
                now_ms: Some(after),
                ..Default::default()
            },
        );
        assert_eq!(rep.pro_capabilities["jules"]["status"], "removed");
    }
}
