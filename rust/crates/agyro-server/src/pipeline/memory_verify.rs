//! Routine memory candidate verification via hedged REST calls and bounded LRU cache.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use agyro_core::cache::{make_cache_key, CacheSetOptions, ResponseCache};
use agyro_core::config::{
    select_routes, CooldownInfo, RouteConfig, RouterConfig, SelectRoutesOptions,
};
use agyro_core::usage::{
    estimate_tokens, get_all_cooldowns, record_usage_event, RecordUsageOptions, UsageEvent,
};
use agyro_rest::{call_rest, call_rest_hedged, HedgedRestOptions, RestCallOptions};
use chrono::Utc;
use regex::Regex;

fn shared_memory_cache() -> &'static Mutex<ResponseCache<String>> {
    static CACHE: OnceLock<Mutex<ResponseCache<String>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(ResponseCache::default()))
}

fn cache_get(key: &str) -> Option<Vec<String>> {
    let now_ms = Utc::now().timestamp_millis();
    let json_str = shared_memory_cache()
        .lock()
        .ok()
        .and_then(|mut c| c.get(key, now_ms).cloned())?;
    serde_json::from_str::<Vec<String>>(&json_str).ok()
}

fn cache_set(key: String, approved: &[String], secrets: &[String]) {
    let Ok(json_str) = serde_json::to_string(approved) else {
        return;
    };
    let opts = CacheSetOptions {
        secret_values: secrets,
        now_ms: Utc::now().timestamp_millis(),
        custom_ttl_ms: None,
    };
    if let Ok(mut c) = shared_memory_cache().lock() {
        let _stored = c.set(key, json_str, &opts);
    }
}

fn parse_approved_indices(reply: &str, candidates: &[String]) -> Vec<String> {
    let mut approved = Vec::new();
    for (idx, cand) in candidates.iter().enumerate() {
        let pat = format!(r"(?im)^\s*(?:[-*]\s*)?{}\s*[:.)-]\s*APPROVE\b", idx + 1);
        if let Ok(re) = Regex::new(&pat) {
            if re.is_match(reply) {
                approved.push(cand.clone());
            }
        }
    }
    approved
}

fn cooldowns_map() -> BTreeMap<String, CooldownInfo> {
    get_all_cooldowns()
        .into_iter()
        .map(|(k, v)| (k, v.to_cooldown_info()))
        .collect()
}

fn build_verify_prompt(candidates: &[String]) -> String {
    let mut lines = vec![
        "Verify each proposed repository memory note. Reply with one line per item: `1: APPROVE` or `1: REJECT (<reason>)`. Approve ONLY concrete, durable, non-trivial technical facts/traps (reject generic chatter or guesses):".to_string(),
    ];
    for (i, c) in candidates.iter().enumerate() {
        lines.push(format!("{}. {c}", i + 1));
    }
    lines.join("\n")
}

/// Verify proposed memory candidates via cheap hedged REST routes (`routine` -> non-OpenRouter `reviewer`).
pub async fn verify_memory_candidates_via_routine(
    cfg: &RouterConfig,
    candidates: &[String],
    cwd: &Path,
    secret_values: &[String],
    ledger_path: Option<&Path>,
    confidential_only: bool,
) -> Vec<String> {
    if candidates.is_empty() {
        return Vec::new();
    }
    let key_parts: Vec<&str> = candidates.iter().map(String::as_str).collect();
    let cache_key = make_cache_key("memory_verify", &key_parts);
    if let Some(cached) = cache_get(&cache_key) {
        return cached;
    }

    let cds = cooldowns_map();
    let routine_rest = select_routes(
        cfg,
        &SelectRoutesOptions {
            tier: Some("routine"),
            mode: "rest_only",
            confidential_only,
            cooldowns: Some(&cds),
            check_keys: true,
            ..SelectRoutesOptions::default()
        },
    );
    let non_or_fallback: Vec<RouteConfig> = select_routes(
        cfg,
        &SelectRoutesOptions {
            tier: Some("reviewer"),
            mode: "rest_only",
            confidential_only,
            cooldowns: Some(&cds),
            check_keys: true,
            ..SelectRoutesOptions::default()
        },
    )
    .into_iter()
    .filter(|r| {
        !r.id.to_ascii_lowercase().contains("openrouter")
            && !routine_rest.iter().any(|x| x.id == r.id)
    })
    .collect();

    let mut routes: Vec<RouteConfig> = routine_rest.into_iter().take(3).collect();
    routes.extend(non_or_fallback.into_iter().take(2));
    if routes.is_empty() {
        return Vec::new();
    }

    let prompt = build_verify_prompt(candidates);
    let cwd_str = cwd.to_string_lossy().into_owned();
    let rec_opts = RecordUsageOptions {
        ledger_path,
        skip_cooldown: true,
        now_ms: None,
    };

    if routes.len() >= 2 {
        let t0 = Instant::now();
        let hedged_routes: Vec<RouteConfig> = routes
            .iter()
            .take(2)
            .cloned()
            .map(|mut rt| {
                rt.timeout_ms = Some(25_000);
                rt
            })
            .collect();
        let mut h_opts = HedgedRestOptions::new(hedged_routes, prompt.clone());
        h_opts.hedge_delay_ms = 4_000;
        h_opts.call.cwd = Some(cwd_str.clone());
        h_opts.call.reasoning_effort = "low".to_string();
        h_opts.call.max_file_chars = 10_000;
        let h = call_rest_hedged(h_opts).await;
        if h.ok {
            if let Some(ref winner) = h.route {
                let text = h.text.unwrap_or_default();
                let (in_tok, out_tok, est) = match h.usage {
                    Some(u) => (u.prompt_tokens, u.completion_tokens, false),
                    None => (estimate_tokens(&prompt), estimate_tokens(&text), true),
                };
                record_usage_event(
                    UsageEvent {
                        kind: Some("memory_verify".to_string()),
                        route_id: Some(winner.id.clone()),
                        engine: Some("rest".to_string()),
                        model: Some(winner.model.clone()),
                        tier: Some("routine".to_string()),
                        status: Some("ok".to_string()),
                        duration_ms: t0.elapsed().as_millis() as f64,
                        ttft_ms: h.ttft_ms.map(|v| v as f64),
                        input_tokens: in_tok,
                        output_tokens: out_tok,
                        tokens_estimated: est,
                        saved_agy_turn: true,
                        ..UsageEvent::default()
                    },
                    &rec_opts,
                );
                let approved = parse_approved_indices(&text, candidates);
                cache_set(cache_key, &approved, secret_values);
                return approved;
            }
        }
    }

    for mut route in routes {
        route.timeout_ms = Some(25_000);
        let t0 = Instant::now();
        let mut call_opts = RestCallOptions::new(route.clone(), prompt.clone());
        call_opts.cwd = Some(cwd_str.clone());
        call_opts.reasoning_effort = "low".to_string();
        call_opts.max_file_chars = 10_000;
        let r = call_rest(call_opts).await;
        let text = r.text.unwrap_or_default();
        let (in_tok, out_tok, est) = match r.usage {
            Some(u) => (u.prompt_tokens, u.completion_tokens, false),
            None => (estimate_tokens(&prompt), estimate_tokens(&text), true),
        };
        record_usage_event(
            UsageEvent {
                kind: Some("memory_verify".to_string()),
                route_id: Some(route.id.clone()),
                engine: Some("rest".to_string()),
                model: Some(route.model.clone()),
                tier: Some("routine".to_string()),
                status: Some(if r.ok { "ok" } else { "error" }.to_string()),
                duration_ms: t0.elapsed().as_millis() as f64,
                ttft_ms: r.ttft_ms.map(|v| v as f64),
                input_tokens: in_tok,
                output_tokens: out_tok,
                tokens_estimated: est,
                saved_agy_turn: true,
                ..UsageEvent::default()
            },
            &rec_opts,
        );
        if r.ok {
            let approved = parse_approved_indices(&text, candidates);
            cache_set(cache_key, &approved, secret_values);
            return approved;
        }
    }
    Vec::new()
}
