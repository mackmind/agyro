//! Plan guardrails for `agyro-core`.
//!
//! 1:1 parity with `router/plan-guardrails.mjs`:
//! Tracks Google AI plan allowances from the local usage ledger (monthly Google credits,
//! rolling 24h Gemini CLI calls, monthly Colab Pro CCU, and OpenRouter `:free` RPM/RPD
//! with automatic 50/day -> 1000/day upgrade when `totalCredits >= 10`).
//! Read-only, zero network calls, zero credential extraction, no visible consoles on Windows.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::config::RouterConfig;
use crate::mcp_profiles::default_mcp_canonical_path;
use crate::usage::{
    month_bounds, now_ms_utc, parse_ts_ms, read_ledger_entries, ExternalBalances, LedgerEntry,
};

const DETECT_TTL_MS: i64 = 60 * 1000;

/// Default plan guardrail limits (matching `DEFAULT_PLAN_LIMITS` in `plan-guardrails.mjs`).
pub fn default_plan_limits() -> Value {
    json!({
        "googleCredits": { "monthlyLimitUsd": 10, "warnAtPct": 80, "softBlockAtPct": 100, "plnRate": 4 },
        "geminiCli": { "enabled": true, "dailyLimit": 1200, "warnAtPct": 80, "softBlockAtPct": 100, "bin": "gemini" },
        "colabPro": { "enabled": true, "monthlyLimitCcu": 180, "warnAtPct": 80, "softBlockAtPct": 100 },
        "geminiBatch": { "enabled": true, "discountFactor": 0.5 },
        "geminiCache": { "enabled": true, "defaultTtlSeconds": 1800, "maxTtlSeconds": 7200 },
        "openrouterFree": { "enabled": true, "rpmLimit": 20, "dailyLimit": 50, "warnAtPct": 80, "softBlockAtPct": 100 }
    })
}

fn merge_plain(base: &Value, over: Option<&Value>) -> Value {
    let mut out = match base {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    if let Some(Value::Object(over_map)) = over {
        for (k, v) in over_map {
            if v.is_null() {
                continue;
            }
            match (out.get(k), v) {
                (Some(Value::Object(_)), Value::Object(_)) => {
                    if let Some(existing) = out.get(k).cloned() {
                        out.insert(k.clone(), merge_plain(&existing, Some(v)));
                    }
                }
                _ => {
                    out.insert(k.clone(), v.clone());
                }
            }
        }
    }
    Value::Object(out)
}

/// Merge `cfg.plan_limits` over [`default_plan_limits`] without mutating `cfg`.
pub fn get_plan_limits(cfg: &RouterConfig) -> Value {
    merge_plain(&default_plan_limits(), cfg.plan_limits.as_ref())
}

fn num_val(v: Option<&Value>, fallback: f64) -> f64 {
    v.and_then(|val| {
        val.as_f64()
            .or_else(|| val.as_str().and_then(|s| s.parse::<f64>().ok()))
    })
    .filter(|n| n.is_finite())
    .unwrap_or(fallback)
}

fn bool_enabled(obj: Option<&Map<String, Value>>) -> bool {
    obj.and_then(|m| m.get("enabled"))
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Options for [`compute_plan_guardrails_status`].
#[derive(Debug, Clone, Default)]
pub struct GuardrailsOptions<'a> {
    pub ledger_path: Option<&'a Path>,
    pub now_ms: Option<i64>,
    pub external_balances: Option<&'a ExternalBalances>,
}

/// Options for [`check_guardrail_allow`].
#[derive(Debug, Clone, Default)]
pub struct GuardrailCheckOptions<'a> {
    pub ledger_path: Option<&'a Path>,
    pub now_ms: Option<i64>,
    pub external_balances: Option<&'a ExternalBalances>,
    pub estimated_cost_usd: f64,
    pub estimated_calls: u64,
    pub estimated_ccu: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoogleCreditsStatus {
    pub spent_usd: f64,
    pub spent_pln: f64,
    pub limit_usd: f64,
    pub limit_pln: f64,
    pub remaining_usd: f64,
    pub pct: f64,
    pub warn: bool,
    pub blocked: bool,
    pub calls: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeminiCliStatus {
    pub used_24h: u64,
    pub daily_limit: u64,
    pub remaining_24h: u64,
    pub pct: f64,
    pub warn: bool,
    pub blocked: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ColabProStatus {
    pub used_ccu: f64,
    pub limit_ccu: f64,
    pub remaining_ccu: f64,
    pub pct: f64,
    pub warn: bool,
    pub blocked: bool,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenRouterFreeStatus {
    pub used_1m: u64,
    pub rpm_limit: u64,
    pub remaining_1m: u64,
    pub used_24h: u64,
    pub daily_limit: u64,
    pub remaining_24h: u64,
    pub pct: f64,
    pub warn: bool,
    pub blocked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked_by: Option<String>,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanGuardrailsStatus {
    pub month_key: String,
    pub google_credits: GoogleCreditsStatus,
    pub gemini_cli: GeminiCliStatus,
    pub colab_pro: ColabProStatus,
    pub openrouter_free: OpenRouterFreeStatus,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GuardrailDecision {
    pub allowed: bool,
    pub status: String,
    pub reason: String,
    pub headroom: f64,
}

/// Optional external services detected on the host machine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OptionalServices {
    pub gemini_api_key: bool,
    pub gemini_cli: bool,
    pub gcloud: bool,
    pub firebase: bool,
    pub gitleaks: bool,
    pub mnemon: bool,
    pub colab_mcp: bool,
}

fn event_cost_usd(
    cfg: &RouterConfig,
    ev: &LedgerEntry,
    batch_discount: f64,
    is_batch: bool,
) -> f64 {
    if let Some(cost) = ev.cost_usd.filter(|c| c.is_finite()) {
        return cost.max(0.0);
    }
    for key in ["amountUsd", "cost"] {
        if let Some(n) = ev
            .extra
            .get(key)
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite())
        {
            return n.max(0.0);
        }
    }
    let pricing = cfg
        .budgets
        .as_ref()
        .and_then(|b| b.pointer("/gemini/pricingPer1M"))
        .and_then(Value::as_object);
    let model = ev.model.as_deref().unwrap_or("");
    let default_price = json!({ "input": 0.0, "output": 0.0, "cached": 0.0 });
    let price = pricing
        .and_then(|p| p.get(model).or_else(|| p.get("_default")))
        .unwrap_or(&default_price);
    let input_tokens = ev.input_tokens as f64;
    let raw_cached = ev.cached_tokens as f64;
    let cached_tokens = if input_tokens > 0.0 {
        raw_cached.min(input_tokens)
    } else {
        raw_cached
    };
    let non_cached_input = (input_tokens - cached_tokens).max(0.0);
    let output_tokens = ev.output_tokens as f64;
    let reasoning_tokens = ev.reasoning_tokens as f64;
    let base = (non_cached_input * num_val(price.get("input"), 0.0)
        + cached_tokens * num_val(price.get("cached"), 0.0)
        + (output_tokens + reasoning_tokens) * num_val(price.get("output"), 0.0))
        / 1_000_000.0;
    if is_batch {
        (base * batch_discount).max(0.0)
    } else {
        base.max(0.0)
    }
}

fn is_google_credits_event(ev: &LedgerEntry) -> bool {
    let kind = ev.kind.as_deref().unwrap_or("").to_lowercase();
    let engine = ev.engine.as_deref().unwrap_or("").to_lowercase();
    let route_id = ev.route_id.as_deref().unwrap_or("").to_lowercase();
    let model = ev.model.as_deref().unwrap_or("").to_lowercase();
    if kind == "gemini_cli" || engine == "gemini-cli" {
        return false;
    }
    if matches!(
        kind.as_str(),
        "gemini" | "dirac" | "gemini_batch" | "gemini_cache" | "google_cloud" | "google-cloud"
    ) {
        return true;
    }
    if matches!(
        engine.as_str(),
        "gemini"
            | "dirac"
            | "gemini-batch"
            | "gemini-cache"
            | "google_cloud"
            | "google-cloud"
            | "google"
    ) {
        return true;
    }
    if matches!(
        engine.as_str(),
        "openrouter" | "opencode" | "siliconflow" | "perch" | "vibe" | "freebuff" | "longcat"
    ) {
        return false;
    }
    if engine == "commandcode" && !model.starts_with("google/") && !model.starts_with("gemini/") {
        return false;
    }
    if [
        "rest-openrouter-",
        "acp-openrouter-",
        "opencode-",
        "rest-siliconflow-",
        "perch-",
        "vibe-",
        "rest-longcat-",
    ]
    .iter()
    .any(|prefix| route_id.starts_with(prefix))
    {
        return false;
    }
    route_id.starts_with("dirac-")
        || route_id.starts_with("gemini-")
        || route_id.starts_with("google-")
}

fn is_batch_event(ev: &LedgerEntry) -> bool {
    let kind = ev.kind.as_deref().unwrap_or("").to_lowercase();
    let engine = ev.engine.as_deref().unwrap_or("").to_lowercase();
    kind == "gemini_batch" || engine == "gemini-batch"
}

fn is_openrouter_free_event(ev: &LedgerEntry) -> bool {
    let hay = format!(
        "{} {} {}",
        ev.route_id.as_deref().unwrap_or(""),
        ev.model.as_deref().unwrap_or(""),
        ev.engine.as_deref().unwrap_or("")
    )
    .to_lowercase();
    hay.contains("openrouter")
        && (hay.contains(":free") || hay.contains("openrouter/free") || hay.contains("-free"))
}

/// Compute current status across all plan guardrails from the local usage ledger.
pub fn compute_plan_guardrails_status(
    cfg: &RouterConfig,
    opts: &GuardrailsOptions<'_>,
) -> PlanGuardrailsStatus {
    let limits = get_plan_limits(cfg);
    let entries = read_ledger_entries(opts.ledger_path);
    let ts_now = opts.now_ms.unwrap_or_else(now_ms_utc);
    let (month_key, month_start, month_end) = month_bounds(ts_now);
    let min_cutoff = ts_now - 60 * 1000;
    let day_cutoff = ts_now - 24 * 3600 * 1000;
    let batch_discount = num_val(limits.pointer("/geminiBatch/discountFactor"), 0.5);

    let mut spent_usd = 0.0_f64;
    let mut credits_calls = 0u64;
    let mut gemini_cli_24h = 0u64;
    let mut colab_ccu = 0.0_f64;
    let mut or_free_1m = 0u64;
    let mut or_free_24h = 0u64;

    for ev in &entries {
        let Some(ts_ms) = parse_ts_ms(ev.ts.as_deref()) else {
            continue;
        };
        let in_month = ts_ms >= month_start && ts_ms < month_end;

        if in_month && is_google_credits_event(ev) {
            credits_calls += 1;
            spent_usd += event_cost_usd(cfg, ev, batch_discount, is_batch_event(ev));
        }

        let is_cli = ev
            .kind
            .as_deref()
            .is_some_and(|k| k.eq_ignore_ascii_case("gemini_cli"))
            || ev
                .engine
                .as_deref()
                .is_some_and(|e| e.eq_ignore_ascii_case("gemini-cli"));
        if is_cli && ts_ms >= day_cutoff && ts_ms <= ts_now {
            gemini_cli_24h += 1;
        }

        if in_month
            && ev
                .kind
                .as_deref()
                .is_some_and(|k| k.eq_ignore_ascii_case("colab_ccu"))
        {
            if let Some(ccu) = ev.ccu_used.filter(|c| c.is_finite()) {
                colab_ccu += ccu.max(0.0);
            }
        }

        if ts_ms <= ts_now && is_openrouter_free_event(ev) {
            if ts_ms >= min_cutoff {
                or_free_1m += 1;
            }
            if ts_ms >= day_cutoff {
                or_free_24h += 1;
            }
        }
    }

    // googleCredits
    let gc = limits.get("googleCredits").and_then(Value::as_object);
    let gc_limit_usd = num_val(gc.and_then(|m| m.get("monthlyLimitUsd")), 10.0).max(0.0);
    let gc_warn_at = num_val(gc.and_then(|m| m.get("warnAtPct")), 80.0);
    let gc_block_at = num_val(gc.and_then(|m| m.get("softBlockAtPct")), 100.0);
    let gc_pln_rate = num_val(gc.and_then(|m| m.get("plnRate")), 4.0);
    let gc_pct = if gc_limit_usd > 0.0 {
        (spent_usd / gc_limit_usd) * 100.0
    } else {
        0.0
    };
    let google_credits = GoogleCreditsStatus {
        spent_usd,
        spent_pln: spent_usd * gc_pln_rate,
        limit_usd: gc_limit_usd,
        limit_pln: gc_limit_usd * gc_pln_rate,
        remaining_usd: (gc_limit_usd - spent_usd).max(0.0),
        pct: gc_pct,
        warn: gc_limit_usd > 0.0 && gc_pct >= gc_warn_at,
        blocked: gc_limit_usd > 0.0 && gc_pct >= gc_block_at,
        calls: credits_calls,
    };

    // geminiCli
    let cli = limits.get("geminiCli").and_then(Value::as_object);
    let cli_enabled = bool_enabled(cli);
    let cli_limit = num_val(cli.and_then(|m| m.get("dailyLimit")), 1200.0).max(0.0) as u64;
    let cli_warn_at = num_val(cli.and_then(|m| m.get("warnAtPct")), 80.0);
    let cli_block_at = num_val(cli.and_then(|m| m.get("softBlockAtPct")), 100.0);
    let cli_pct = if cli_limit > 0 {
        (gemini_cli_24h as f64 / cli_limit as f64) * 100.0
    } else {
        0.0
    };
    let gemini_cli = GeminiCliStatus {
        used_24h: gemini_cli_24h,
        daily_limit: cli_limit,
        remaining_24h: cli_limit.saturating_sub(gemini_cli_24h),
        pct: cli_pct,
        warn: cli_enabled && cli_limit > 0 && cli_pct >= cli_warn_at,
        blocked: cli_enabled && cli_limit > 0 && cli_pct >= cli_block_at,
        enabled: cli_enabled,
    };

    // colabPro
    let colab = limits.get("colabPro").and_then(Value::as_object);
    let colab_enabled = bool_enabled(colab);
    let colab_limit = num_val(colab.and_then(|m| m.get("monthlyLimitCcu")), 180.0).max(0.0);
    let colab_warn_at = num_val(colab.and_then(|m| m.get("warnAtPct")), 80.0);
    let colab_block_at = num_val(colab.and_then(|m| m.get("softBlockAtPct")), 100.0);
    let colab_pct = if colab_limit > 0.0 {
        (colab_ccu / colab_limit) * 100.0
    } else {
        0.0
    };
    let colab_pro = ColabProStatus {
        used_ccu: colab_ccu,
        limit_ccu: colab_limit,
        remaining_ccu: (colab_limit - colab_ccu).max(0.0),
        pct: colab_pct,
        warn: colab_enabled && colab_limit > 0.0 && colab_pct >= colab_warn_at,
        blocked: colab_enabled && colab_limit > 0.0 && colab_pct >= colab_block_at,
        enabled: colab_enabled,
    };

    // openrouterFree (auto-upgrade 50/day -> 1000/day when OpenRouter totalCredits >= 10)
    let orf = limits.get("openrouterFree").and_then(Value::as_object);
    let orf_enabled = bool_enabled(orf);
    let rpm_limit = num_val(orf.and_then(|m| m.get("rpmLimit")), 20.0).max(0.0) as u64;
    let daily_limit = num_val(orf.and_then(|m| m.get("dailyLimit")), 50.0).max(0.0) as u64;
    let or_total_credits = opts
        .external_balances
        .and_then(|b| b.providers.openrouter.as_ref())
        .and_then(|o| o.total_credits);
    let effective_daily_limit = match or_total_credits {
        Some(tc) if tc.is_finite() && tc >= 10.0 => daily_limit.max(1000),
        _ => daily_limit,
    };
    let orf_warn_at = num_val(orf.and_then(|m| m.get("warnAtPct")), 80.0);
    let orf_block_at = num_val(orf.and_then(|m| m.get("softBlockAtPct")), 100.0);
    let rpm_pct = if rpm_limit > 0 {
        (or_free_1m as f64 / rpm_limit as f64) * 100.0
    } else {
        0.0
    };
    let daily_pct = if effective_daily_limit > 0 {
        (or_free_24h as f64 / effective_daily_limit as f64) * 100.0
    } else {
        0.0
    };
    let orf_pct = rpm_pct.max(daily_pct);
    let rpm_blocked = orf_enabled && rpm_limit > 0 && rpm_pct >= orf_block_at;
    let daily_blocked = orf_enabled && effective_daily_limit > 0 && daily_pct >= orf_block_at;
    let blocked_by = if daily_blocked {
        Some("daily".to_string())
    } else if rpm_blocked {
        Some("rpm".to_string())
    } else {
        None
    };

    let openrouter_free = OpenRouterFreeStatus {
        used_1m: or_free_1m,
        rpm_limit,
        remaining_1m: rpm_limit.saturating_sub(or_free_1m),
        used_24h: or_free_24h,
        daily_limit: effective_daily_limit,
        remaining_24h: effective_daily_limit.saturating_sub(or_free_24h),
        pct: orf_pct,
        warn: orf_enabled && orf_pct >= orf_warn_at,
        blocked: rpm_blocked || daily_blocked,
        blocked_by,
        enabled: orf_enabled,
    };

    PlanGuardrailsStatus {
        month_key,
        google_credits,
        gemini_cli,
        colab_pro,
        openrouter_free,
    }
}

fn decision(status: &str, reason: String, headroom: f64) -> GuardrailDecision {
    GuardrailDecision {
        allowed: status == "ok" || status == "warn",
        status: status.to_string(),
        reason,
        headroom,
    }
}

/// Evaluate whether a service call is allowed under plan guardrails (with optional pre-flight estimate).
pub fn check_guardrail_allow(
    service: &str,
    cfg: &RouterConfig,
    opts: &GuardrailCheckOptions<'_>,
) -> GuardrailDecision {
    let status = compute_plan_guardrails_status(
        cfg,
        &GuardrailsOptions {
            ledger_path: opts.ledger_path,
            now_ms: opts.now_ms,
            external_balances: opts.external_balances,
        },
    );
    let limits = get_plan_limits(cfg);

    match service {
        "googleCredits" => {
            let gc_cfg = limits.get("googleCredits").and_then(Value::as_object);
            if !bool_enabled(gc_cfg) {
                return decision(
                    "disabled",
                    "Google credits guardrail disabled by planLimits".to_string(),
                    0.0,
                );
            }
            let g = &status.google_credits;
            let estimate = if opts.estimated_cost_usd.is_finite() {
                opts.estimated_cost_usd.max(0.0)
            } else {
                0.0
            };
            let projected = g.spent_usd + estimate;
            let limit = g.limit_usd;
            let projected_pct = if limit > 0.0 {
                (projected / limit) * 100.0
            } else {
                0.0
            };
            let warn_at = num_val(gc_cfg.and_then(|m| m.get("warnAtPct")), 80.0);
            let block_at = num_val(gc_cfg.and_then(|m| m.get("softBlockAtPct")), 100.0);
            let headroom = if limit > 0.0 {
                (limit - projected).max(0.0)
            } else {
                0.0
            };

            if limit > 0.0
                && (g.pct >= block_at || projected_pct >= block_at || projected > limit + 1e-9)
            {
                return decision(
                    "blocked",
                    format!(
                        "Google credits guardrail: projected ${projected:.2} would exceed ${limit:.2} monthly limit ({projected_pct:.1}%)"
                    ),
                    headroom,
                );
            }
            if limit > 0.0 && (g.pct >= warn_at || projected_pct >= warn_at) {
                return decision(
                    "warn",
                    format!(
                        "Google credits usage at {projected_pct:.1}% of ${limit:.2} monthly limit (warn at {warn_at}%)"
                    ),
                    headroom,
                );
            }
            if limit <= 0.0 {
                return decision(
                    "ok",
                    "Google credits guardrail has no monthly limit configured".to_string(),
                    0.0,
                );
            }
            decision(
                "ok",
                format!("Google credits OK: ${projected:.2} / ${limit:.2} ({projected_pct:.1}%)"),
                headroom,
            )
        }
        "geminiCli" => {
            let cli_cfg = limits.get("geminiCli").and_then(Value::as_object);
            if !bool_enabled(cli_cfg) {
                return decision(
                    "disabled",
                    "Gemini CLI guardrail disabled by planLimits".to_string(),
                    0.0,
                );
            }
            let c = &status.gemini_cli;
            let projected = c.used_24h.saturating_add(opts.estimated_calls);
            let limit = c.daily_limit;
            let projected_pct = if limit > 0 {
                (projected as f64 / limit as f64) * 100.0
            } else {
                0.0
            };
            let warn_at = num_val(cli_cfg.and_then(|m| m.get("warnAtPct")), 80.0);
            let block_at = num_val(cli_cfg.and_then(|m| m.get("softBlockAtPct")), 100.0);
            let headroom = if limit > 0 {
                limit.saturating_sub(projected) as f64
            } else {
                0.0
            };
            if limit > 0 && (c.pct >= block_at || projected_pct >= block_at || projected > limit) {
                return decision(
                    "blocked",
                    format!(
                        "Gemini CLI guardrail: projected {projected}/{limit} calls in rolling 24h would exceed daily limit"
                    ),
                    headroom,
                );
            }
            if limit > 0 && (c.pct >= warn_at || projected_pct >= warn_at) {
                return decision(
                    "warn",
                    format!(
                        "Gemini CLI usage at {projected_pct:.1}% of {limit} daily calls (warn at {warn_at}%)"
                    ),
                    headroom,
                );
            }
            if limit == 0 {
                return decision(
                    "ok",
                    "Gemini CLI guardrail has no daily limit configured".to_string(),
                    0.0,
                );
            }
            decision(
                "ok",
                format!(
                    "Gemini CLI OK: {projected}/{limit} calls in rolling 24h ({projected_pct:.1}%)"
                ),
                headroom,
            )
        }
        "colabPro" => {
            let colab_cfg = limits.get("colabPro").and_then(Value::as_object);
            if !bool_enabled(colab_cfg) {
                return decision(
                    "disabled",
                    "Colab Pro guardrail disabled by planLimits".to_string(),
                    0.0,
                );
            }
            let c = &status.colab_pro;
            let estimate = if opts.estimated_ccu.is_finite() {
                opts.estimated_ccu.max(0.0)
            } else {
                0.0
            };
            let projected = c.used_ccu + estimate;
            let limit = c.limit_ccu;
            let projected_pct = if limit > 0.0 {
                (projected / limit) * 100.0
            } else {
                0.0
            };
            let warn_at = num_val(colab_cfg.and_then(|m| m.get("warnAtPct")), 80.0);
            let block_at = num_val(colab_cfg.and_then(|m| m.get("softBlockAtPct")), 100.0);
            let headroom = if limit > 0.0 {
                (limit - projected).max(0.0)
            } else {
                0.0
            };
            if limit > 0.0
                && (c.pct >= block_at || projected_pct >= block_at || projected > limit + 1e-9)
            {
                return decision(
                    "blocked",
                    format!(
                        "Colab Pro guardrail: projected {projected:.2} CCU would exceed {limit} CCU monthly limit"
                    ),
                    headroom,
                );
            }
            if limit > 0.0 && (c.pct >= warn_at || projected_pct >= warn_at) {
                return decision(
                    "warn",
                    format!(
                        "Colab Pro usage at {projected_pct:.1}% of {limit} CCU monthly limit (warn at {warn_at}%)"
                    ),
                    headroom,
                );
            }
            if limit <= 0.0 {
                return decision(
                    "ok",
                    "Colab Pro guardrail has no monthly CCU limit configured".to_string(),
                    0.0,
                );
            }
            decision(
                "ok",
                format!("Colab Pro OK: {projected:.2} / {limit} CCU ({projected_pct:.1}%)"),
                headroom,
            )
        }
        "openrouterFree" => {
            let orf_cfg = limits.get("openrouterFree").and_then(Value::as_object);
            if !bool_enabled(orf_cfg) {
                return decision(
                    "disabled",
                    "OpenRouter :free guardrail disabled by planLimits".to_string(),
                    0.0,
                );
            }
            let o = &status.openrouter_free;
            let projected_1m = o.used_1m.saturating_add(opts.estimated_calls);
            let projected_24h = o.used_24h.saturating_add(opts.estimated_calls);
            let rpm_pct = if o.rpm_limit > 0 {
                (projected_1m as f64 / o.rpm_limit as f64) * 100.0
            } else {
                0.0
            };
            let daily_pct = if o.daily_limit > 0 {
                (projected_24h as f64 / o.daily_limit as f64) * 100.0
            } else {
                0.0
            };
            let projected_pct = rpm_pct.max(daily_pct);
            let warn_at = num_val(orf_cfg.and_then(|m| m.get("warnAtPct")), 80.0);
            let block_at = num_val(orf_cfg.and_then(|m| m.get("softBlockAtPct")), 100.0);
            let rem_1m = if o.rpm_limit > 0 {
                Some(o.rpm_limit.saturating_sub(projected_1m))
            } else {
                None
            };
            let rem_24h = if o.daily_limit > 0 {
                Some(o.daily_limit.saturating_sub(projected_24h))
            } else {
                None
            };
            let headroom = match (rem_1m, rem_24h) {
                (Some(a), Some(b)) => a.min(b) as f64,
                (Some(a), None) => a as f64,
                (None, Some(b)) => b as f64,
                (None, None) => 0.0,
            };
            if o.blocked
                || (o.rpm_limit > 0 && (rpm_pct >= block_at || projected_1m > o.rpm_limit))
                || (o.daily_limit > 0 && (daily_pct >= block_at || projected_24h > o.daily_limit))
            {
                return decision(
                    "blocked",
                    format!(
                        "OpenRouter :free guardrail: {projected_1m}/{} RPM, {projected_24h}/{} 24h ({projected_pct:.1}%)",
                        o.rpm_limit, o.daily_limit
                    ),
                    headroom,
                );
            }
            if o.warn || projected_pct >= warn_at {
                return decision(
                    "warn",
                    format!(
                        "OpenRouter :free usage at {projected_pct:.1}% ({projected_1m}/{} RPM, {projected_24h}/{} 24h, warn at {warn_at}%)",
                        o.rpm_limit, o.daily_limit
                    ),
                    headroom,
                );
            }
            if o.rpm_limit == 0 && o.daily_limit == 0 {
                return decision(
                    "ok",
                    "OpenRouter :free guardrail has no RPM/daily limits configured".to_string(),
                    0.0,
                );
            }
            decision(
                "ok",
                format!(
                    "OpenRouter :free OK: {projected_1m}/{} RPM, {projected_24h}/{} 24h ({projected_pct:.1}%)",
                    o.rpm_limit, o.daily_limit
                ),
                headroom,
            )
        }
        other => decision(
            "blocked",
            format!("Unknown guardrail service \"{other}\""),
            0.0,
        ),
    }
}

struct DetectCache {
    at_ms: i64,
    value: Option<OptionalServices>,
}

fn detect_cache() -> &'static Mutex<DetectCache> {
    static CACHE: OnceLock<Mutex<DetectCache>> = OnceLock::new();
    CACHE.get_or_init(|| {
        Mutex::new(DetectCache {
            at_ms: 0,
            value: None,
        })
    })
}

fn find_binary_on_path(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let Some(path_var) = env::var_os("PATH").or_else(|| env::var_os("Path")) else {
        return false;
    };
    let exts: Vec<String> = if cfg!(windows) {
        let raw = env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".to_string());
        let mut list = vec![String::new()];
        for ext in raw.split(';') {
            let trimmed = ext.trim();
            if !trimmed.is_empty() {
                list.push(trimmed.to_string());
            }
        }
        list
    } else {
        vec![String::new()]
    };

    for dir in env::split_paths(&path_var) {
        for ext in &exts {
            let candidate = dir.join(format!("{name}{ext}"));
            if candidate.exists() {
                return true;
            }
        }
    }
    false
}

fn resolve_mnemon_exists() -> bool {
    if let Ok(p) = env::var("MNEMON_BIN") {
        let trimmed = p.trim();
        if !trimmed.is_empty() && Path::new(trimmed).exists() {
            return true;
        }
    }
    let home = env::var("USERPROFILE")
        .or_else(|_| env::var("HOME"))
        .unwrap_or_default();
    if !home.is_empty() {
        let win_default = PathBuf::from(home)
            .join("AppData")
            .join("Local")
            .join("Programs")
            .join("mnemon")
            .join("mnemon.exe");
        if win_default.exists() {
            return true;
        }
    }
    find_binary_on_path("mnemon")
}

fn colab_mcp_in_canonical() -> bool {
    let canonical = default_mcp_canonical_path();
    let Ok(raw) = fs::read_to_string(canonical) else {
        return false;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    let Some(servers) = parsed.get("mcpServers").and_then(Value::as_object) else {
        return false;
    };
    servers
        .iter()
        .any(|(k, v)| k.to_lowercase().contains("colab") && v.is_object())
}

/// Detect optional host services (`GEMINI_API_KEY`, CLIs on `PATH`, `colab-mcp`, `mnemon`).
/// Pure filesystem/env checks (zero subprocesses spawned, cached 60s).
pub fn detect_optional_services(_cfg: &RouterConfig, force: bool) -> OptionalServices {
    let now = now_ms_utc();
    if !force {
        if let Ok(cache) = detect_cache().lock() {
            if let Some(ref value) = cache.value {
                if now - cache.at_ms < DETECT_TTL_MS {
                    return value.clone();
                }
            }
        }
    }

    let result = OptionalServices {
        gemini_api_key: env::var("GEMINI_API_KEY")
            .ok()
            .is_some_and(|v| !v.is_empty()),
        gemini_cli: find_binary_on_path("gemini"),
        gcloud: find_binary_on_path("gcloud"),
        firebase: find_binary_on_path("firebase"),
        gitleaks: find_binary_on_path("gitleaks"),
        mnemon: resolve_mnemon_exists(),
        colab_mcp: colab_mcp_in_canonical() || find_binary_on_path("colab-mcp"),
    };

    if let Ok(mut cache) = detect_cache().lock() {
        cache.at_ms = now;
        cache.value = Some(result.clone());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::{iso_from_ms, OpenRouterBalance, ProviderBalances};
    use chrono::{TimeZone, Utc};

    fn fixture_cfg() -> RouterConfig {
        serde_json::from_value(json!({
            "acp": {},
            "cascade": [],
            "tiers": {},
            "budgets": {
                "gemini": {
                    "pricingPer1M": {
                        "gemini-4-helium": { "input": 1.5, "output": 7.5, "cached": 0.075 },
                        "_default": { "input": 3.0, "output": 15.0, "cached": 0.15 }
                    }
                }
            }
        }))
        .unwrap()
    }

    #[test]
    fn google_credits_combines_interactive_batch_cache_cloud_and_excludes_aggregators() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join("usage-ledger.jsonl");
        let now = now_ms_utc();
        let ts = iso_from_ms(now);
        let prev = Utc
            .with_ymd_and_hms(2025, 1, 15, 12, 0, 0)
            .unwrap()
            .to_rfc3339();
        let lines = [
            json!({ "ts": ts, "kind": "delegate", "routeId": "dirac-gemini-4-helium", "engine": "dirac", "model": "gemini-4-helium", "costUsd": 2.0 }),
            json!({ "ts": ts, "kind": "delegate", "routeId": "rest-openrouter-gemini-free", "engine": "rest", "model": "google/gemini-4-helium:free", "costUsd": 5.0 }),
            json!({ "ts": ts, "kind": "delegate", "routeId": "opencode-gemini-free", "engine": "opencode", "model": "google/gemini-4-helium-free", "costUsd": 5.0 }),
            json!({ "ts": ts, "kind": "delegate", "routeId": "acp-openrouter-free", "engine": "commandcode", "model": "openrouter-byok/google/gemini-4-helium:free", "costUsd": 5.0 }),
            json!({ "ts": ts, "kind": "gemini_batch", "routeId": "gemini-batch", "engine": "gemini-batch", "model": "gemini-4-helium", "inputTokens": 1_000_000, "outputTokens": 0 }),
            json!({ "ts": ts, "kind": "gemini_cache", "routeId": "gemini-cache", "engine": "gemini-cache", "model": "gemini-4-helium", "cachedTokens": 1_000_000 }),
            json!({ "ts": ts, "kind": "google_cloud", "routeId": "google-cloud", "engine": "google_cloud", "costUsd": 2.0 }),
            json!({ "ts": prev, "kind": "delegate", "routeId": "dirac-gemini-4-helium", "engine": "dirac", "model": "gemini-4-helium", "costUsd": 99.0 }),
        ];
        fs::write(
            &ledger,
            lines
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();

        let cfg = fixture_cfg();
        let st = compute_plan_guardrails_status(
            &cfg,
            &GuardrailsOptions {
                ledger_path: Some(&ledger),
                now_ms: Some(now),
                external_balances: None,
            },
        );
        assert_eq!(st.google_credits.calls, 4);
        assert!((st.google_credits.spent_usd - 4.825).abs() < 1e-6);
        assert!(!st.google_credits.warn);
        assert!(!st.google_credits.blocked);

        let blocked = check_guardrail_allow(
            "googleCredits",
            &cfg,
            &GuardrailCheckOptions {
                ledger_path: Some(&ledger),
                now_ms: Some(now),
                estimated_cost_usd: 6.0,
                ..Default::default()
            },
        );
        assert!(!blocked.allowed);
        assert_eq!(blocked.status, "blocked");
    }

    #[test]
    fn openrouter_free_auto_upgrades_to_1000_per_day_when_credits_at_least_10() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join("usage-ledger.jsonl");
        let now = now_ms_utc();
        let mut lines = Vec::new();
        for i in 0..50 {
            lines.push(
                json!({
                    "ts": iso_from_ms(now - (120 + i * 60) * 1000),
                    "kind": "delegate",
                    "routeId": "acp-openrouter-free",
                    "engine": "commandcode",
                    "model": "openrouter-byok/openrouter/free",
                    "status": "ok"
                })
                .to_string(),
            );
        }
        fs::write(&ledger, lines.join("\n")).unwrap();
        let cfg = fixture_cfg();

        let st_free = compute_plan_guardrails_status(
            &cfg,
            &GuardrailsOptions {
                ledger_path: Some(&ledger),
                now_ms: Some(now),
                external_balances: None,
            },
        );
        assert_eq!(st_free.openrouter_free.daily_limit, 50);
        assert!(st_free.openrouter_free.blocked);
        assert_eq!(st_free.openrouter_free.blocked_by.as_deref(), Some("daily"));

        let paid_bal = ExternalBalances {
            fetched_at: iso_from_ms(now),
            cached: false,
            stale: None,
            providers: ProviderBalances {
                openrouter: Some(OpenRouterBalance {
                    ok: true,
                    total_credits: Some(12.5),
                    remaining_credits: Some(10.0),
                    ..Default::default()
                }),
                ..Default::default()
            },
        };
        let st_paid = compute_plan_guardrails_status(
            &cfg,
            &GuardrailsOptions {
                ledger_path: Some(&ledger),
                now_ms: Some(now),
                external_balances: Some(&paid_bal),
            },
        );
        assert_eq!(st_paid.openrouter_free.daily_limit, 1000);
        assert_eq!(st_paid.openrouter_free.remaining_24h, 950);
        assert!(!st_paid.openrouter_free.blocked);
    }

    #[test]
    fn gemini_cli_and_colab_pro_guardrails_enforce_limits() {
        let tmp = tempfile::tempdir().unwrap();
        let ledger = tmp.path().join("usage-ledger.jsonl");
        let now = now_ms_utc();
        let ts = iso_from_ms(now);
        let lines = [
            json!({ "ts": ts, "kind": "gemini_cli", "engine": "gemini-cli", "status": "ok" }),
            json!({ "ts": ts, "kind": "gemini_cli", "engine": "gemini-cli", "status": "ok" }),
            json!({ "ts": iso_from_ms(now - 25 * 3600 * 1000), "kind": "gemini_cli", "engine": "gemini-cli", "status": "ok" }),
            json!({ "ts": ts, "kind": "colab_ccu", "engine": "colab-pro", "model": "T4", "ccuUsed": 8.0 }),
        ];
        fs::write(
            &ledger,
            lines
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();

        let mut cfg = fixture_cfg();
        cfg.plan_limits = Some(json!({
            "geminiCli": { "dailyLimit": 2 },
            "colabPro": { "monthlyLimitCcu": 10 }
        }));

        let cli = check_guardrail_allow(
            "geminiCli",
            &cfg,
            &GuardrailCheckOptions {
                ledger_path: Some(&ledger),
                now_ms: Some(now),
                ..Default::default()
            },
        );
        assert!(!cli.allowed);
        assert_eq!(cli.status, "blocked");

        let colab = check_guardrail_allow(
            "colabPro",
            &cfg,
            &GuardrailCheckOptions {
                ledger_path: Some(&ledger),
                now_ms: Some(now),
                ..Default::default()
            },
        );
        assert!(colab.allowed);
        assert_eq!(colab.status, "warn");
    }

    #[test]
    fn detect_optional_services_never_panics() {
        let cfg = fixture_cfg();
        let _ = detect_optional_services(&cfg, true);
    }
}
