use std::collections::HashMap;
use std::fs;

use chrono::{TimeZone, Utc};
use serde_json::json;

use super::*;
use crate::config::RouterConfig;

fn make_headers(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

#[test]
fn estimate_tokens_matches_ceil_div_4() {
    assert_eq!(estimate_tokens(""), 0);
    assert_eq!(estimate_tokens("a"), 1);
    assert_eq!(estimate_tokens("abcd"), 1);
    assert_eq!(estimate_tokens("abcde"), 2);
    assert_eq!(estimate_tokens("12345678"), 2);
}

#[test]
fn parse_reset_delay_sec_supports_all_formats_and_clamps() {
    let now = 1_760_000_000_000_i64;
    assert_eq!(
        parse_reset_delay_sec(&make_headers(&[("retry-after", "45")]), now),
        Some(45)
    );
    assert_eq!(
        parse_reset_delay_sec(
            &make_headers(&[("X-RateLimit-Reset-Requests", "1m15s")]),
            now
        ),
        Some(75)
    );
    assert_eq!(
        parse_reset_delay_sec(&make_headers(&[("x-ratelimit-reset", "500ms")]), now),
        Some(5)
    );
    assert_eq!(
        parse_reset_delay_sec(&make_headers(&[("ratelimit-reset", "9999")]), now),
        Some(300)
    );
    let unix_sec = (now / 1000) + 42;
    assert_eq!(
        parse_reset_delay_sec(
            &make_headers(&[("x-ratelimit-reset", &unix_sec.to_string())]),
            now
        ),
        Some(42)
    );
    let unix_ms = now + 88_000;
    assert_eq!(
        parse_reset_delay_sec(
            &make_headers(&[("ratelimit-reset", &unix_ms.to_string())]),
            now
        ),
        Some(88)
    );
    let http_date = Utc.timestamp_millis_opt(now + 37_000).unwrap().to_rfc2822();
    assert_eq!(
        parse_reset_delay_sec(&make_headers(&[("retry-after", &http_date)]), now),
        Some(37)
    );
    assert_eq!(
        parse_reset_delay_sec(&make_headers(&[("retry-after", "garbage-value")]), now),
        None
    );
    assert_eq!(parse_reset_delay_sec(&HashMap::new(), now), None);
}

#[test]
fn deepseek_off_peak_utc_window() {
    let ts = |h, m| {
        Utc.with_ymd_and_hms(2026, 12, 20, h, m, 0)
            .unwrap()
            .timestamp_millis()
    };
    assert!(is_deepseek_off_peak_utc(ts(16, 30)));
    assert!(is_deepseek_off_peak_utc(ts(23, 59)));
    assert!(is_deepseek_off_peak_utc(ts(0, 0)));
    assert!(is_deepseek_off_peak_utc(ts(0, 29)));
    assert!(!is_deepseek_off_peak_utc(ts(0, 30)));
    assert!(!is_deepseek_off_peak_utc(ts(12, 0)));
    assert!(!is_deepseek_off_peak_utc(ts(16, 29)));
}

#[test]
fn ledger_record_redacts_secrets_and_reads_summary() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = tmp.path().join("usage-ledger.jsonl");
    let now = now_ms_utc();

    let ev = UsageEvent {
        route_id: Some("rest-deepseek-v4.1-flash".to_string()),
        engine: Some("rest".to_string()),
        model: Some("deepseek-flash".to_string()),
        tier: Some("coder".to_string()),
        status: Some("ok".to_string()),
        duration_ms: 1200.0,
        input_tokens: 1000,
        output_tokens: 250,
        saved_agy_turn: true,
        note: Some("leak sk-or-v1-1234567890abcdef".to_string()),
        ..Default::default()
    };
    let opts = RecordUsageOptions {
        ledger_path: Some(&ledger),
        skip_cooldown: true,
        now_ms: Some(now),
    };
    let recorded = record_usage_event(ev, &opts);
    assert!(!recorded
        .note
        .as_deref()
        .unwrap()
        .contains("sk-or-v1-1234567890abcdef"));
    assert_eq!(recorded.billing_mode.as_deref(), Some("paid"));

    let entries = read_ledger_entries(Some(&ledger));
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].input_tokens, 1000);

    // Unknown future fields survive round-trip via `extra`
    let extra_line = json!({
        "ts": iso_from_ms(now),
        "routeId": "opencode-hy4-flash-free",
        "engine": "opencode",
        "model": "opencode/hy4-flash-free",
        "tier": "routine",
        "status": "error",
        "limitKind": "rate_limit",
        "durationMs": 500,
        "futureField": "preserved"
    });
    fs::write(
        &ledger,
        format!(
            "{}\n{}\n",
            fs::read_to_string(&ledger).unwrap().trim(),
            extra_line
        ),
    )
    .unwrap();

    let entries2 = read_ledger_entries(Some(&ledger));
    assert_eq!(entries2.len(), 2);
    assert_eq!(
        entries2[1].extra.get("futureField").and_then(Value::as_str),
        Some("preserved")
    );

    let summary = read_usage_summary("7d", Some(&ledger));
    assert_eq!(summary.totals.calls, 2);
    assert_eq!(summary.totals.ok, 1);
    assert_eq!(summary.totals.errors, 1);
    assert_eq!(summary.totals.rate_limits, 1);
    assert_eq!(summary.totals.saved_agy_turns, 1);
    assert_eq!(summary.by_route.len(), 2);
    assert_eq!(summary.by_engine.len(), 2);
    assert_eq!(summary.by_harness.len(), 2);
    assert_eq!(summary.by_tier.len(), 2);

    let md = format_usage_markdown(&summary, None, None);
    assert!(md.contains("Wywołania: **2**"));
    assert!(md.contains("rest-deepseek-v4.1-flash"));
}

#[test]
fn monthly_budget_excludes_free_routes_and_prices_paid_families() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = tmp.path().join("usage-ledger.jsonl");
    let now = now_ms_utc();
    let ts = iso_from_ms(now);
    let prev_month = Utc
        .with_ymd_and_hms(2025, 1, 10, 12, 0, 0)
        .unwrap()
        .to_rfc3339();

    let cfg: RouterConfig = serde_json::from_value(json!({
        "acp": {},
        "cascade": [],
        "tiers": {},
        "budgets": {
            "deepseek": {
                "monthlyLimitUsd": 5,
                "plnRate": 4,
                "pricingPer1M": {
                    "deepseek-flash": { "input": 0.14, "output": 0.28, "cached": 0.014 }
                }
            },
            "meta": {
                "monthlyLimitUsd": 0,
                "plnRate": 4,
                "pricingPer1M": {
                    "muse-spark-1.3": { "input": 1.25, "output": 4.25, "cached": 0.15 }
                }
            }
        }
    }))
    .unwrap();

    let lines = [
        json!({ "ts": ts, "routeId": "rest-deepseek-v4.1-flash", "engine": "rest", "model": "deepseek-flash", "status": "ok", "inputTokens": 1_000_000, "outputTokens": 1_000_000 }),
        json!({ "ts": ts, "routeId": "opencode-deepseek-v4.1-flash-free", "engine": "opencode", "model": "opencode/deepseek-v4.1-flash-free", "status": "ok", "inputTokens": 10_000_000 }),
        json!({ "ts": ts, "routeId": "acp-freebuff", "engine": "freebuff", "model": "deepseek-v4.1-flash-high", "status": "ok", "inputTokens": 10_000_000 }),
        json!({ "ts": ts, "routeId": "rest-muse-spark-1.3", "engine": "rest", "model": "muse-spark-1.3", "status": "ok", "inputTokens": 1_000_000 }),
        json!({ "ts": prev_month, "routeId": "rest-deepseek-v4.1-flash", "engine": "rest", "model": "deepseek-flash", "status": "ok", "inputTokens": 50_000_000 }),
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

    let all = compute_all_monthly_costs(&cfg, Some(&ledger), Some(now));
    let ds = all.get("deepseek").unwrap();
    assert_eq!(ds.calls, 1);
    assert!((ds.spent_usd - 0.42).abs() < 1e-6);
    assert!((ds.spent_pln - 1.68).abs() < 1e-6);
    assert!(!ds.warn);
    assert!(!ds.blocked);

    let meta = all.get("meta").unwrap();
    assert_eq!(meta.calls, 1);
    assert!((meta.spent_usd - 1.25).abs() < 1e-6);
}

#[test]
fn route_health_map_and_adaptive_scores() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = tmp.path().join("usage-ledger.jsonl");
    let now = now_ms_utc();
    let mk = |route: &str, status: &str, offset_ms: i64, dur: u64| {
        json!({
            "ts": iso_from_ms(now + offset_ms),
            "kind": "delegate",
            "routeId": route,
            "status": status,
            "durationMs": dur,
            "billingMode": "free"
        })
    };
    let lines = [
        mk("r-flaky", "error", -3000, 100),
        mk("r-flaky", "error", -2000, 100),
        mk("r-flaky", "error", -1000, 100),
        mk("r-recover", "error", -4000, 100),
        mk("r-recover", "error", -3500, 100),
        mk("r-recover", "error", -3000, 100),
        mk("r-recover", "ok", -2500, 200),
        mk("r-good", "ok", -5000, 500),
        mk("r-good", "ok", -4000, 500),
        mk("r-good", "ok", -3000, 500),
        mk("r-good", "ok", -2000, 500),
        mk("r-good", "ok", -1000, 500),
        mk("r-old", "error", -30 * 3600 * 1000, 100),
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

    let health = compute_route_health_map(Some(&ledger), 24.0, Some(now));
    assert!(!health.contains_key("r-old"));
    assert!(health["r-flaky"].degraded);
    assert_eq!(health["r-flaky"].consecutive_failures, 3);
    assert!(!health["r-recover"].degraded);
    assert_eq!(health["r-recover"].consecutive_failures, 0);

    let scores = compute_adaptive_route_scores(&AdaptiveScoresOptions {
        ledger_path: Some(&ledger),
        gamma: 0.85,
        min_samples: 5,
        window_days: 14,
        kind: None,
        now_ms: Some(now),
    });
    assert!(scores["r-good"].eligible);
    assert!(!scores["r-flaky"].eligible);
    assert!(scores["r-good"].score > scores["r-flaky"].score);
}

#[test]
fn ledger_rotation_archives_previous_months() {
    let tmp = tempfile::tempdir().unwrap();
    let ledger = tmp.path().join("usage-ledger.jsonl");
    let now = Utc
        .with_ymd_and_hms(2026, 12, 20, 12, 0, 0)
        .unwrap()
        .timestamp_millis();
    let old_line = json!({ "ts": "2026-10-05T10:00:00.000Z", "routeId": "a", "status": "ok" });
    let cur_line = json!({ "ts": "2026-12-19T10:00:00.000Z", "routeId": "b", "status": "ok" });
    fs::write(&ledger, format!("{old_line}\n{cur_line}\n")).unwrap();

    let res = rotate_ledger_if_needed(Some(&ledger), Some(now));
    assert!(res.rotated);
    assert_eq!(res.archived, 1);
    assert_eq!(res.months, vec!["2026-10".to_string()]);
    assert!(tmp
        .path()
        .join("archive")
        .join("usage-ledger-2026-10.jsonl")
        .exists());
    let remaining = read_ledger_entries(Some(&ledger));
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].route_id.as_deref(), Some("b"));
}

#[test]
fn exhausted_providers_detects_deepseek_siliconflow_openrouter_and_free() {
    let balances = ExternalBalances {
        fetched_at: "2026-12-26T00:00:00.000Z".to_string(),
        cached: false,
        stale: None,
        providers: ProviderBalances {
            deepseek: Some(DeepSeekBalance {
                ok: true,
                is_available: Some(false),
                balances: vec![],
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
    let map = compute_exhausted_providers(Some(&balances), Some("daily"));
    assert!(map.contains_key("deepseek"));
    assert!(map.contains_key("siliconflow"));
    assert!(map.contains_key("openrouter_key_exhausted"));
    assert!(map.contains_key("openrouter_paid"));
    assert!(map.contains_key("openrouter_free"));

    let flags = exhausted_providers_flags(&map);
    assert!(flags.deepseek && flags.siliconflow && flags.openrouter_paid && flags.openrouter_free);
}
