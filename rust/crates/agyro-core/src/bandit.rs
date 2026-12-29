//! Contextual discounted Thompson Sampling bandit router (SOTA-4).
//!
//! 1:1 parity with `router/bandit-router.mjs`.

use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::path::Path;

use chrono::{DateTime, Utc};
use rand_distr::{Beta, Distribution};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Inferred task context used to blend global and context-specific bandit posteriors.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskContext {
    pub lang_family: String,
    pub kind: String,
}

/// Bandit posterior summary and Thompson-sampled score for a route.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BanditScore {
    pub alpha: f64,
    pub beta: f64,
    pub samples: usize,
    pub context_samples: usize,
    pub sampled_score: f64,
    pub mean_score: f64,
}

/// Parameters controlling discounted Thompson Sampling scoring.
#[derive(Debug, Clone)]
pub struct BanditOptions<'a> {
    pub lang_family: &'a str,
    pub kind: &'a str,
    pub gamma: f64,
    pub alpha0: f64,
    pub beta0: f64,
    pub cost_penalty_by_route: &'a BTreeMap<String, f64>,
    pub now_ms: i64,
}

impl<'a> BanditOptions<'a> {
    pub fn new(lang_family: &'a str, kind: &'a str, now_ms: i64) -> Self {
        static EMPTY_PENALTIES: BTreeMap<String, f64> = BTreeMap::new();
        Self {
            lang_family,
            kind,
            gamma: 0.92,
            alpha0: 1.5,
            beta0: 1.0,
            cost_penalty_by_route: &EMPTY_PENALTIES,
            now_ms,
        }
    }
}

fn ext_to_family(ext: &str) -> Option<&'static str> {
    match ext {
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "tsx" => Some("js_ts"),
        "py" | "pyi" => Some("python"),
        "rs" => Some("rust"),
        "go" => Some("go"),
        "gd" => Some("gdscript"),
        "cs" => Some("csharp"),
        _ => None,
    }
}

/// Infer dominant language family from file extensions plus task `kind`.
pub fn infer_task_context(file_paths: &[String], kind: &str) -> TaskContext {
    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    for fp in file_paths {
        let ext = Path::new(fp)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_lowercase);
        if let Some(ext_str) = ext {
            if let Some(fam) = ext_to_family(&ext_str) {
                *counts.entry(fam).or_insert(0) += 1;
            }
        }
    }

    let mut lang_family = "other";
    let mut best_count = 0usize;
    for (fam, count) in counts {
        if count > best_count {
            best_count = count;
            lang_family = fam;
        }
    }

    let eff_kind = if kind.is_empty() { "delegate" } else { kind };
    TaskContext {
        lang_family: lang_family.to_string(),
        kind: eff_kind.to_string(),
    }
}

fn sample_normal<F: FnMut() -> f64>(rng: &mut F) -> f64 {
    let mut u1 = rng();
    while u1 <= 1e-12 {
        u1 = rng();
    }
    let u2 = rng();
    (-2.0 * u1.ln()).sqrt() * (2.0 * PI * u2).cos()
}

fn sample_gamma<F: FnMut() -> f64>(shape: f64, rng: &mut F) -> f64 {
    if shape <= 0.0 {
        return 0.0;
    }
    if shape < 1.0 {
        let mut u = rng();
        while u <= 1e-12 {
            u = rng();
        }
        return sample_gamma(shape + 1.0, rng) * u.powf(1.0 / shape);
    }
    let d = shape - 1.0 / 3.0;
    let c = 1.0 / (9.0 * d).sqrt();
    loop {
        let (x, v) = loop {
            let x = sample_normal(rng);
            let v = 1.0 + c * x;
            if v > 0.0 {
                break (x, v * v * v);
            }
        };
        let u = rng();
        if u < 1.0 - 0.0331 * x * x * x * x {
            return d * v;
        }
        if u.max(1e-12).ln() < 0.5 * x * x + d * (1.0 - v + v.ln()) {
            return d * v;
        }
    }
}

fn sample_beta_with_fn<F: FnMut() -> f64>(alpha: f64, beta: f64, rng: &mut F) -> f64 {
    let x = sample_gamma(alpha, rng);
    let y = sample_gamma(beta, rng);
    let sum = x + y;
    if sum <= 0.0 {
        alpha / (alpha + beta)
    } else {
        x / sum
    }
}

fn entry_route_id(entry: &Value) -> String {
    for key in ["routeId", "route", "id", "model"] {
        if let Some(s) = entry.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    String::new()
}

fn entry_timestamp(entry: &Value) -> i64 {
    for key in ["ts", "timestamp", "at", "time"] {
        if let Some(v) = entry.get(key) {
            if let Some(ms) = v.as_i64() {
                return ms;
            }
            if let Some(f) = v.as_f64() {
                if f.is_finite() {
                    return f as i64;
                }
            }
            if let Some(s) = v.as_str() {
                if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
                    return dt.timestamp_millis();
                }
            }
        }
    }
    0
}

/// Compute scalar reward in `[0.05, 1.0]` (or `0.0` on non-ok status) matching JS `computeReward`.
pub fn compute_reward(
    entry: &Value,
    route_id: &str,
    cost_penalty_by_route: &BTreeMap<String, f64>,
) -> f64 {
    if entry.get("status").and_then(Value::as_str) != Some("ok") {
        return 0.0;
    }
    let w1_passed = entry.get("w1Passed").and_then(Value::as_bool);
    let duration_ms = entry
        .get("durationMs")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .unwrap_or(0.0)
        .max(0.0);
    let base = if w1_passed == Some(false) {
        0.35
    } else {
        0.75 + 0.25 * (1.0 / (1.0 + duration_ms.min(180_000.0) / 60_000.0))
    };
    let penalty = cost_penalty_by_route.get(route_id).copied().unwrap_or(0.0);
    (base - penalty).clamp(0.05, 1.0)
}

#[derive(Default)]
struct RouteStats {
    s_g: f64,
    f_g: f64,
    n_g: usize,
    s_c: f64,
    f_c: f64,
    n_c: usize,
}

fn aggregate_stats(
    entries: &[Value],
    opts: &BanditOptions<'_>,
) -> (f64, f64, BTreeMap<String, RouteStats>) {
    let eff_gamma = if opts.gamma.is_finite() && opts.gamma > 0.0 {
        opts.gamma.clamp(0.01, 1.0)
    } else {
        0.92
    };
    let eff_alpha0 = if opts.alpha0.is_finite() && opts.alpha0 > 0.0 {
        opts.alpha0.max(0.01)
    } else {
        1.5
    };
    let eff_beta0 = if opts.beta0.is_finite() && opts.beta0 > 0.0 {
        opts.beta0.max(0.01)
    } else {
        1.0
    };
    let eff_now = opts.now_ms;
    let target_lang = if opts.lang_family.is_empty() {
        "other"
    } else {
        opts.lang_family
    };
    let target_kind = if opts.kind.is_empty() {
        "delegate"
    } else {
        opts.kind
    };

    let mut ordered: Vec<(i64, usize, &Value)> = entries
        .iter()
        .enumerate()
        .map(|(idx, entry)| (entry_timestamp(entry), idx, entry))
        .filter(|(ts, _, _)| *ts <= eff_now.saturating_add(60_000))
        .collect();
    ordered.sort_by_key(|(ts, idx, _)| (*ts, *idx));

    let mut stats: BTreeMap<String, RouteStats> = BTreeMap::new();
    for (_, _, entry) in ordered {
        let route_id = entry_route_id(entry);
        if route_id.is_empty() {
            continue;
        }
        let reward = compute_reward(entry, &route_id, opts.cost_penalty_by_route);
        let st = stats.entry(route_id).or_default();
        st.s_g = eff_gamma * st.s_g + reward;
        st.f_g = eff_gamma * st.f_g + (1.0 - reward);
        st.n_g += 1;

        let entry_kind = entry
            .get("kind")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("delegate");
        let ctx = if let Some(lf) = entry.get("langFamily").and_then(Value::as_str) {
            TaskContext {
                lang_family: lf.to_string(),
                kind: entry_kind.to_string(),
            }
        } else {
            let fps: Vec<String> = entry
                .get("filePaths")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            infer_task_context(&fps, entry_kind)
        };

        if ctx.lang_family == target_lang && ctx.kind == target_kind {
            st.s_c = eff_gamma * st.s_c + reward;
            st.f_c = eff_gamma * st.f_c + (1.0 - reward);
            st.n_c += 1;
        }
    }

    (eff_alpha0, eff_beta0, stats)
}

/// Compute discounted Thompson Sampling bandit scores using `rand_distr::Beta` and `rand::thread_rng()`.
pub fn compute_bandit_scores(
    entries: &[Value],
    opts: &BanditOptions<'_>,
) -> BTreeMap<String, BanditScore> {
    let (alpha0, beta0, stats) = aggregate_stats(entries, opts);
    let mut rng = rand::thread_rng();
    let mut out = BTreeMap::new();
    for (route_id, st) in stats {
        let alpha_g = alpha0 + st.s_g;
        let beta_g = beta0 + st.f_g;
        let (alpha, beta) = if st.n_c >= 3 {
            let alpha_c = alpha0 + st.s_c;
            let beta_c = beta0 + st.f_c;
            (0.6 * alpha_c + 0.4 * alpha_g, 0.6 * beta_c + 0.4 * beta_g)
        } else {
            (alpha_g, beta_g)
        };
        let mean_score = alpha / (alpha + beta);
        let sampled_score = Beta::new(alpha, beta)
            .map(|dist| dist.sample(&mut rng))
            .unwrap_or(mean_score);
        out.insert(
            route_id,
            BanditScore {
                alpha,
                beta,
                samples: st.n_g,
                context_samples: st.n_c,
                sampled_score,
                mean_score,
            },
        );
    }
    out
}

/// Deterministic variant accepting an injectable uniform RNG closure `() -> f64` in `[0, 1)`.
pub fn compute_bandit_scores_with_rng<F: FnMut() -> f64>(
    entries: &[Value],
    opts: &BanditOptions<'_>,
    rng: &mut F,
) -> BTreeMap<String, BanditScore> {
    let (alpha0, beta0, stats) = aggregate_stats(entries, opts);
    let mut out = BTreeMap::new();
    for (route_id, st) in stats {
        let alpha_g = alpha0 + st.s_g;
        let beta_g = beta0 + st.f_g;
        let (alpha, beta) = if st.n_c >= 3 {
            let alpha_c = alpha0 + st.s_c;
            let beta_c = beta0 + st.f_c;
            (0.6 * alpha_c + 0.4 * alpha_g, 0.6 * beta_c + 0.4 * beta_g)
        } else {
            (alpha_g, beta_g)
        };
        let mean_score = alpha / (alpha + beta);
        let sampled_score = sample_beta_with_fn(alpha, beta, rng);
        out.insert(
            route_id,
            BanditScore {
                alpha,
                beta,
                samples: st.n_g,
                context_samples: st.n_c,
                sampled_score,
                mean_score,
            },
        );
    }
    out
}

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use serde_json::json;

    #[test]
    fn infer_context_maps_extensions() {
        assert_eq!(
            infer_task_context(&["src/app.py".into()], "delegate").lang_family,
            "python"
        );
        assert_eq!(
            infer_task_context(&["player.gd".into()], "delegate").lang_family,
            "gdscript"
        );
        assert_eq!(
            infer_task_context(&["a.rs".into(), "b.rs".into(), "c.ts".into()], "review")
                .lang_family,
            "rust"
        );
    }

    #[test]
    fn deterministic_bandit_prefers_reliable_route() {
        let now = Utc::now().timestamp_millis();
        let mut entries = Vec::new();
        for i in 0..12_i64 {
            let ts = Utc
                .timestamp_millis_opt(now - i * 1000)
                .single()
                .unwrap()
                .to_rfc3339();
            entries.push(json!({
                "ts": ts, "routeId": "good", "kind": "delegate",
                "status": "ok", "durationMs": 2000, "w1Passed": true
            }));
            entries.push(json!({
                "ts": ts, "routeId": "bad", "kind": "delegate",
                "status": "error", "durationMs": 50000
            }));
        }
        let opts = BanditOptions::new("js_ts", "delegate", now);
        let mut rng = || 0.5_f64;
        let scores = compute_bandit_scores_with_rng(&entries, &opts, &mut rng);
        assert!(scores["good"].mean_score > scores["bad"].mean_score);
        assert!(scores["good"].sampled_score > scores["bad"].sampled_score);

        // Smoke test production rand_distr::Beta path
        let live = compute_bandit_scores(&entries, &opts);
        assert_eq!(live.len(), 2);
        assert!(live["good"].sampled_score >= 0.0 && live["good"].sampled_score <= 1.0);
    }

    #[test]
    fn reward_accounts_for_w1_failure_and_penalty() {
        let mut penalties = BTreeMap::new();
        penalties.insert("r1".to_string(), 0.1);
        let r_ok = compute_reward(&json!({"status": "ok", "durationMs": 0}), "r1", &penalties);
        assert!((r_ok - 0.9).abs() < 1e-6);
        let r_w1 = compute_reward(
            &json!({"status": "ok", "w1Passed": false, "durationMs": 0}),
            "r1",
            &penalties,
        );
        assert!((r_w1 - 0.25).abs() < 1e-6);
        let r_err = compute_reward(&json!({"status": "error"}), "r1", &penalties);
        assert_eq!(r_err, 0.0);
    }
}
