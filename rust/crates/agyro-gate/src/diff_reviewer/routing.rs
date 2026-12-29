//! Response caching, usage emission, and anti-echo route selection for Layer 2 diff review.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

use agyro_core::cache::{CacheSetOptions, ResponseCache};
use agyro_core::config::{
    route_family, select_routes, CooldownInfo, RouteConfig, SelectRoutesOptions,
};
use agyro_core::usage::UsageEvent;
use agyro_rest::RestCallResult;
use chrono::Utc;

use super::{DiffReviewOptions, DiffReviewResult, ParsedReview, UsageCallback};

const REVIEW_REST_TIMEOUT_CAP_MS: u64 = 60_000;

fn shared_review_cache() -> &'static Mutex<ResponseCache<String>> {
    static CACHE: OnceLock<Mutex<ResponseCache<String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(ResponseCache::default()))
}

pub(crate) fn cache_get(key: &str) -> Option<DiffReviewResult> {
    let now_ms = Utc::now().timestamp_millis();
    let raw = {
        let mut guard = match shared_review_cache().lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.get(key, now_ms).cloned()
    }?;
    serde_json::from_str::<DiffReviewResult>(&raw).ok()
}

pub(crate) fn cache_set(key: String, value: &DiffReviewResult, secret_values: &[String]) {
    let Ok(serialized) = serde_json::to_string(value) else {
        return;
    };
    let opts = CacheSetOptions {
        secret_values,
        now_ms: Utc::now().timestamp_millis(),
        custom_ttl_ms: None,
    };
    let mut guard = match shared_review_cache().lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.set(key, serialized, &opts);
}

/// Clear the process-wide diff review cache (primarily useful for tests).
pub fn clear_diff_review_cache() {
    let mut guard = match shared_review_cache().lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    guard.clear();
}

pub(crate) fn is_hard_cooldown(
    cooldowns: Option<&BTreeMap<String, CooldownInfo>>,
    route_id: &str,
) -> bool {
    cooldowns.and_then(|m| m.get(route_id)).is_some_and(|cd| {
        matches!(
            cd.kind.as_str(),
            "auth_expired" | "quota" | "model_unavailable"
        )
    })
}

pub(crate) fn estimate_tokens(text: &str) -> u64 {
    (text.chars().count() as u64).div_ceil(4)
}

pub(crate) fn capped_rest_route(route: &RouteConfig) -> RouteConfig {
    let mut r = route.clone();
    let cap = r.timeout_ms.map_or(REVIEW_REST_TIMEOUT_CAP_MS, |t| {
        t.min(REVIEW_REST_TIMEOUT_CAP_MS)
    });
    r.timeout_ms = Some(cap);
    r
}

pub(crate) fn apply_parsed(mut res: DiffReviewResult, parsed: ParsedReview) -> DiffReviewResult {
    res.no_issues = parsed.no_issues;
    res.blocking = parsed.blocking;
    res.should_fix = parsed.should_fix;
    res.nits = parsed.nits;
    res.review_body = parsed.review_body;
    res.memory_approved = parsed.memory_approved;
    res.memory_rejected = parsed.memory_rejected;
    res
}

pub(crate) fn emit_rest_usage(
    on_usage: Option<&UsageCallback>,
    rt: &RouteConfig,
    res: &RestCallResult,
    dur_ms: f64,
) {
    let Some(cb) = on_usage else { return };
    let (in_tok, out_tok, reason_tok, estimated) = match &res.usage {
        Some(u) => (
            u.prompt_tokens,
            u.completion_tokens,
            u.reasoning_tokens,
            false,
        ),
        None => (0, 0, 0, true),
    };
    cb(UsageEvent {
        kind: Some("review".to_string()),
        route_id: Some(rt.id.clone()),
        engine: Some("rest".to_string()),
        model: Some(rt.model.clone()),
        tier: Some("reviewer".to_string()),
        status: Some(if res.ok { "ok" } else { "error" }.to_string()),
        duration_ms: dur_ms,
        ttft_ms: res.ttft_ms.map(|v| v as f64),
        reason_type: res.reason_type.clone(),
        limit_kind: res.limit_kind.clone(),
        input_tokens: in_tok,
        output_tokens: out_tok,
        reasoning_tokens: reason_tok,
        tokens_estimated: estimated,
        saved_agy_turn: true,
        rate_limit_headers: res.rate_limit_headers.clone(),
        ..Default::default()
    });
}

pub(crate) fn select_reviewer_routes(
    opts: &DiffReviewOptions<'_>,
    effective_exclude: Option<&str>,
    excluded_set: &BTreeSet<String>,
) -> Vec<RouteConfig> {
    let base_select = SelectRoutesOptions {
        tier: Some("reviewer"),
        confidential_only: opts.confidential_only,
        exclude_family: effective_exclude,
        cooldowns: opts.cooldowns,
        health_stats: opts.health_stats,
        engines_available: opts.engines_available,
        exhausted_providers: opts.exhausted_providers,
        check_keys: opts.check_keys,
        ..Default::default()
    };
    if let Some(pm) = opts.preferred_model.filter(|s| !s.is_empty()) {
        return select_routes(
            opts.cfg,
            &SelectRoutesOptions {
                preferred_model: Some(pm),
                ..base_select
            },
        );
    }
    let all = select_routes(opts.cfg, &base_select);
    let filtered: Vec<RouteConfig> = if excluded_set.len() > 1 {
        all.iter()
            .filter(|r| !excluded_set.contains(&route_family(r)))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let pool = if filtered.is_empty() { all } else { filtered };
    let (mut rest, mut acp, mut blocked) = (Vec::new(), Vec::new(), Vec::new());
    for r in pool {
        if is_hard_cooldown(opts.cooldowns, &r.id) {
            blocked.push(r);
        } else if r.route_type == "openai_chat" {
            rest.push(r);
        } else if r.route_type == "acp" {
            acp.push(r);
        }
    }
    rest.extend(acp);
    rest.extend(blocked);
    rest
}
