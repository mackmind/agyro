//! Layer 2 Cross-Model & Adversarial Red-Team Diff Reviewer ("Pseudo-Bugbot").
//!
//! 1:1 parity with `router/diff-reviewer.mjs`:
//! - Mandatory Secret Gate (`run_secret_gate`) BEFORE sending any diff externally.
//! - Anti-echo routing: excludes the author's model family (`exclude_family` / `exclude_families`).
//! - SHA-256 content-addressed response caching (`ResponseCache`).
//! - `standard` mode: prefers healthy REST (hedged when >= 2), falls back to read-only ACP.
//! - `adversarial` mode: runs up to 2 DISTINCT non-author families concurrently and merges findings.
//! - Optional piggyback verification of `memory_candidates` (`## Memory Verdict`).

pub mod prompt;
mod routing;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use agyro_acp::{cancel_paused_session, run_acp, AcpOutcome, RunAcpOptions};
use agyro_core::cache::make_cache_key;
use agyro_core::config::{
    normalize_key, resolve_acp_engine, route_family, CooldownInfo, ExhaustedProviders, RouteConfig,
    RouteHealthStat, RouterConfig,
};
use agyro_core::redact::redact_secrets;
use agyro_core::usage::UsageEvent;
use agyro_rest::{call_rest, call_rest_hedged, HedgedRestOptions, RestCallOptions};
use serde::{Deserialize, Serialize};

use crate::quality_gate::{
    get_diff_text, run_secret_gate, CheckStatus, DiffTextResult, SecretFinding, SecretGateOptions,
};

pub use prompt::{
    build_review_prompt, parse_review_response, BuildReviewPromptOptions, ParsedReview, ReviewMode,
    ADVERSARIAL_SYSTEM_RULES, BUGBOT_SYSTEM_RULES,
};
use prompt::{dedupe_findings, TaggedFinding};
pub use routing::clear_diff_review_cache;
use routing::{
    apply_parsed, cache_get, cache_set, capped_rest_route, emit_rest_usage, estimate_tokens,
    select_reviewer_routes,
};

const DEFAULT_DIFF_CONTEXT_LINES: u32 = 8;
const DEFAULT_DIFF_MAX_CHARS: usize = 48_000;
const REVIEW_ACP_TIMEOUT_MS: u64 = 90_000;
const REVIEW_HEDGE_DELAY_MS: u64 = 10_000;
const REVIEW_MAX_FALLBACK_ROUTES: usize = 4;
const REVIEW_MAX_FILE_CHARS: usize = 100_000;

/// Callback invoked whenever a reviewer route completes (or fails) to record usage metrics.
pub type UsageCallback = Arc<dyn Fn(UsageEvent) + Send + Sync>;

/// Options controlling [`run_diff_review`].
#[derive(Clone)]
pub struct DiffReviewOptions<'a> {
    pub cfg: &'a RouterConfig,
    pub cwd: &'a Path,
    pub base_ref: Option<&'a str>,
    pub diff_text: Option<&'a str>,
    pub intent: &'a str,
    pub author_route: Option<&'a RouteConfig>,
    pub exclude_family: Option<&'a str>,
    pub exclude_families: &'a [String],
    pub custom_system_rules: Option<&'a str>,
    pub preferred_model: Option<&'a str>,
    pub confidential_only: bool,
    pub memory_candidates: &'a [String],
    pub secret_values: &'a [String],
    pub cooldowns: Option<&'a BTreeMap<String, CooldownInfo>>,
    pub health_stats: Option<&'a BTreeMap<String, RouteHealthStat>>,
    pub engines_available: Option<&'a BTreeMap<String, bool>>,
    pub exhausted_providers: Option<&'a ExhaustedProviders>,
    pub check_keys: bool,
    pub on_usage: Option<UsageCallback>,
    pub use_cache: bool,
    pub review_mode: ReviewMode,
}

impl<'a> DiffReviewOptions<'a> {
    pub fn new(cfg: &'a RouterConfig, cwd: &'a Path) -> Self {
        Self {
            cfg,
            cwd,
            base_ref: None,
            diff_text: None,
            intent: "",
            author_route: None,
            exclude_family: None,
            exclude_families: &[],
            custom_system_rules: None,
            preferred_model: None,
            confidential_only: false,
            memory_candidates: &[],
            secret_values: &[],
            cooldowns: None,
            health_stats: None,
            engines_available: None,
            exhausted_providers: None,
            check_keys: true,
            on_usage: None,
            use_cache: true,
            review_mode: ReviewMode::Standard,
        }
    }
}

/// Result returned by [`run_diff_review`].
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffReviewResult {
    pub ok: bool,
    #[serde(default)]
    pub skipped: bool,
    #[serde(default)]
    pub secret_blocked: bool,
    #[serde(default)]
    pub cached: bool,
    #[serde(default)]
    pub hedged: bool,
    #[serde(default)]
    pub truncated: bool,
    #[serde(default)]
    pub no_issues: bool,
    #[serde(default)]
    pub same_family_fallback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub excluded_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<SecretFinding>,
    #[serde(default)]
    pub blocking: Vec<String>,
    #[serde(default)]
    pub should_fix: Vec<String>,
    #[serde(default)]
    pub nits: Vec<String>,
    #[serde(default)]
    pub review_body: String,
    #[serde(default)]
    pub memory_approved: Vec<String>,
    #[serde(default)]
    pub memory_rejected: Vec<String>,
    #[serde(default)]
    pub duration_ms: u64,
}

enum RouteRunOutcome {
    Ok {
        route: RouteConfig,
        family: String,
        parsed: ParsedReview,
    },
    Err {
        route: RouteConfig,
        error: String,
    },
}

async fn run_one_review_route(
    cfg: &RouterConfig,
    cwd: &Path,
    rt: &RouteConfig,
    prompt: &str,
    memory_candidates: &[String],
    secret_values: &[String],
    on_usage: Option<&UsageCallback>,
) -> RouteRunOutcome {
    let t0 = Instant::now();
    if rt.route_type == "openai_chat" {
        let mut call_opts = RestCallOptions::new(capped_rest_route(rt), prompt);
        call_opts.cwd = Some(cwd.to_string_lossy().into_owned());
        call_opts.reasoning_effort = "high".to_string();
        call_opts.max_file_chars = REVIEW_MAX_FILE_CHARS;
        let res = call_rest(call_opts).await;
        emit_rest_usage(on_usage, rt, &res, t0.elapsed().as_millis() as f64);
        if !res.ok {
            return RouteRunOutcome::Err {
                route: rt.clone(),
                error: res.reason.unwrap_or_else(|| "REST call failed".to_string()),
            };
        }
        return RouteRunOutcome::Ok {
            route: rt.clone(),
            family: route_family(rt),
            parsed: parse_review_response(res.text.as_deref().unwrap_or(""), memory_candidates),
        };
    }

    let engine_name = rt
        .engine
        .clone()
        .unwrap_or_else(|| "commandcode".to_string());
    let mut acp_route = rt.clone();
    acp_route.timeout_ms = Some(REVIEW_ACP_TIMEOUT_MS);
    let outcome = run_acp(RunAcpOptions {
        route: acp_route,
        acp_cfg: resolve_acp_engine(cfg, &engine_name).config,
        task: prompt.to_string(),
        cwd: cwd.to_path_buf(),
        allow_edits: false,
        allow_protected: false,
        reasoning_effort: "high".to_string(),
        extra_secrets: secret_values.to_vec(),
        engine_name: engine_name.clone(),
        ..Default::default()
    })
    .await;
    let dur_ms = t0.elapsed().as_millis() as f64;
    match outcome {
        AcpOutcome::NeedsDecision(nd) => {
            cancel_paused_session(&nd.session_id);
            RouteRunOutcome::Err {
                route: rt.clone(),
                error: "paused for permission (cancelled in read-only review)".to_string(),
            }
        }
        AcpOutcome::Ok(ok) => {
            if let Some(cb) = on_usage {
                cb(UsageEvent {
                    kind: Some("review".to_string()),
                    route_id: Some(rt.id.clone()),
                    engine: Some(engine_name),
                    model: Some(rt.model.clone()),
                    tier: Some("reviewer".to_string()),
                    status: Some("ok".to_string()),
                    duration_ms: dur_ms,
                    input_tokens: estimate_tokens(prompt),
                    output_tokens: estimate_tokens(&ok.text),
                    tokens_estimated: true,
                    saved_agy_turn: true,
                    ..Default::default()
                });
            }
            RouteRunOutcome::Ok {
                route: rt.clone(),
                family: route_family(rt),
                parsed: parse_review_response(&ok.text, memory_candidates),
            }
        }
        AcpOutcome::Error(err) => {
            if let Some(cb) = on_usage {
                cb(UsageEvent {
                    kind: Some("review".to_string()),
                    route_id: Some(rt.id.clone()),
                    engine: Some(engine_name),
                    model: Some(rt.model.clone()),
                    tier: Some("reviewer".to_string()),
                    status: Some("error".to_string()),
                    duration_ms: dur_ms,
                    reason_type: err.reason_type,
                    limit_kind: err.limit_kind,
                    input_tokens: estimate_tokens(prompt),
                    tokens_estimated: true,
                    saved_agy_turn: true,
                    ..Default::default()
                });
            }
            RouteRunOutcome::Err {
                route: rt.clone(),
                error: err.error,
            }
        }
    }
}

async fn run_adversarial_pass(
    opts: &DiffReviewOptions<'_>,
    routes: &[RouteConfig],
    prompt: &str,
    effective_exclude: Option<&str>,
    truncated: bool,
    started: Instant,
) -> Result<DiffReviewResult, Vec<String>> {
    let mut picked: Vec<RouteConfig> = Vec::new();
    let mut seen_fams: HashSet<String> = HashSet::new();
    let ex_norm = effective_exclude.map(normalize_key);
    for r in routes {
        let fam = route_family(r);
        if ex_norm.as_deref() == Some(fam.as_str()) || !seen_fams.insert(fam) {
            continue;
        }
        picked.push(r.clone());
        if picked.len() >= 2 {
            break;
        }
    }
    if picked.is_empty() {
        return Err(Vec::new());
    }
    let adv_results: Vec<RouteRunOutcome> = if picked.len() == 2 {
        let (a, b) = tokio::join!(
            run_one_review_route(
                opts.cfg,
                opts.cwd,
                &picked[0],
                prompt,
                opts.memory_candidates,
                opts.secret_values,
                opts.on_usage.as_ref()
            ),
            run_one_review_route(
                opts.cfg,
                opts.cwd,
                &picked[1],
                prompt,
                opts.memory_candidates,
                opts.secret_values,
                opts.on_usage.as_ref()
            ),
        );
        vec![a, b]
    } else {
        vec![
            run_one_review_route(
                opts.cfg,
                opts.cwd,
                &picked[0],
                prompt,
                opts.memory_candidates,
                opts.secret_values,
                opts.on_usage.as_ref(),
            )
            .await,
        ]
    };

    let (mut winners, mut errors) = (Vec::new(), Vec::new());
    for res in adv_results {
        match res {
            RouteRunOutcome::Ok {
                route,
                family,
                parsed,
            } => winners.push((route, family, parsed)),
            RouteRunOutcome::Err { route, error } => {
                errors.push(format!("adv:{}: {error}", route.id))
            }
        }
    }
    if winners.is_empty() {
        return Err(errors);
    }
    let collect = |sel: fn(&ParsedReview) -> &[String]| {
        dedupe_findings(
            winners
                .iter()
                .flat_map(|(rt, fam, p)| {
                    sel(p).iter().map(move |t| TaggedFinding {
                        family: fam.clone(),
                        route_id: rt.id.clone(),
                        text: t.clone(),
                    })
                })
                .collect(),
        )
    };
    let blocking = collect(|p| &p.blocking);
    let should_fix = collect(|p| &p.should_fix);
    let nits = collect(|p| &p.nits);
    let mut body_parts = Vec::new();
    for (title, items) in [
        ("Blocking", &blocking),
        ("Should-fix", &should_fix),
        ("Nit", &nits),
    ] {
        if !items.is_empty() {
            let bullets = items
                .iter()
                .map(|b| format!("- {b}"))
                .collect::<Vec<_>>()
                .join("\n");
            body_parts.push(format!("## {title}\n{bullets}"));
        }
    }
    let no_issues = blocking.is_empty() && should_fix.is_empty() && nits.is_empty();
    Ok(DiffReviewResult {
        ok: true,
        review_mode: Some("adversarial".to_string()),
        route_id: Some(
            winners
                .iter()
                .map(|(r, _, _)| r.id.as_str())
                .collect::<Vec<_>>()
                .join(" + "),
        ),
        model: Some(
            winners
                .iter()
                .map(|(r, _, _)| r.model.as_str())
                .collect::<Vec<_>>()
                .join(" + "),
        ),
        family: Some(
            winners
                .iter()
                .map(|(_, f, _)| f.as_str())
                .collect::<Vec<_>>()
                .join(" + "),
        ),
        excluded_family: effective_exclude.map(str::to_string),
        same_family_fallback: false,
        truncated,
        duration_ms: started.elapsed().as_millis() as u64,
        no_issues,
        blocking,
        should_fix,
        nits,
        review_body: if no_issues {
            "NO_ISSUES".to_string()
        } else {
            body_parts.join("\n\n")
        },
        memory_approved: winners[0].2.memory_approved.clone(),
        memory_rejected: winners[0].2.memory_rejected.clone(),
        ..Default::default()
    })
}

/// Run Layer 2 cross-model (or adversarial Red-Team) diff review with mandatory Secret Gate.
pub async fn run_diff_review(opts: DiffReviewOptions<'_>) -> DiffReviewResult {
    let started = Instant::now();
    let diff_obj = match opts.diff_text {
        Some(dt) => DiffTextResult {
            diff: dt.to_string(),
            total_chars: dt.len(),
            truncated: false,
        },
        None => {
            get_diff_text(
                opts.cwd,
                opts.base_ref,
                DEFAULT_DIFF_CONTEXT_LINES,
                DEFAULT_DIFF_MAX_CHARS,
            )
            .await
        }
    };
    if diff_obj.diff.trim().is_empty() {
        return DiffReviewResult {
            ok: true,
            skipped: true,
            reason: Some("brak zmian w git diff".to_string()),
            memory_rejected: opts.memory_candidates.to_vec(),
            duration_ms: started.elapsed().as_millis() as u64,
            ..Default::default()
        };
    }

    // Mandatory Secret Gate BEFORE sending any diff externally.
    let secret_gate = run_secret_gate(
        opts.cwd,
        &SecretGateOptions {
            base_ref: None,
            diff_text: Some(diff_obj.diff.clone()),
            timeout_ms: 15_000,
            secret_values: opts.secret_values.to_vec(),
        },
    )
    .await;
    if secret_gate.status == CheckStatus::Fail {
        return DiffReviewResult {
            ok: false,
            secret_blocked: true,
            reason: Some(secret_gate.detail.clone()),
            blocking: vec![format!("secret-gate: {}", secret_gate.detail)],
            findings: secret_gate.findings,
            memory_rejected: opts.memory_candidates.to_vec(),
            duration_ms: started.elapsed().as_millis() as u64,
            ..Default::default()
        };
    }

    let sanitized_diff = redact_secrets(&diff_obj.diff, opts.secret_values);
    let effective_exclude = opts
        .exclude_family
        .filter(|s| !s.is_empty())
        .map(normalize_key)
        .or_else(|| opts.author_route.map(route_family));
    let mut excluded_set: BTreeSet<String> = BTreeSet::new();
    if let Some(ex) = effective_exclude.as_deref() {
        excluded_set.insert(ex.to_string());
    }
    for ex in opts.exclude_families {
        let norm = normalize_key(ex);
        if !norm.is_empty() {
            excluded_set.insert(norm);
        }
    }

    let cache_key =
        (opts.use_cache && opts.preferred_model.is_none() && opts.memory_candidates.is_empty())
            .then(|| {
                let excluded_csv = excluded_set.iter().cloned().collect::<Vec<_>>().join(",");
                make_cache_key(
                    "diff_review",
                    &[
                        opts.review_mode.as_str(),
                        &sanitized_diff,
                        opts.intent,
                        &excluded_csv,
                        opts.custom_system_rules.unwrap_or(""),
                    ],
                )
            });
    if let Some(ref key) = cache_key {
        if let Some(mut hit) = cache_get(key) {
            hit.cached = true;
            hit.duration_ms = started.elapsed().as_millis() as u64;
            return hit;
        }
    }

    let routes = select_reviewer_routes(&opts, effective_exclude.as_deref(), &excluded_set);
    if routes.is_empty() {
        return DiffReviewResult {
            ok: false,
            reason: Some("Brak dostępnych tras w tierze reviewer.".to_string()),
            memory_rejected: opts.memory_candidates.to_vec(),
            duration_ms: started.elapsed().as_millis() as u64,
            ..Default::default()
        };
    }

    let prompt = build_review_prompt(&BuildReviewPromptOptions {
        diff: &sanitized_diff,
        intent: opts.intent,
        memory_candidates: opts.memory_candidates,
        review_mode: opts.review_mode,
        custom_system_rules: opts.custom_system_rules,
    });
    let mut errors = Vec::new();

    if opts.review_mode == ReviewMode::Adversarial && opts.preferred_model.is_none() {
        match run_adversarial_pass(
            &opts,
            &routes,
            &prompt,
            effective_exclude.as_deref(),
            diff_obj.truncated,
            started,
        )
        .await
        {
            Ok(res) => {
                if let Some(key) = cache_key {
                    cache_set(key, &res, opts.secret_values);
                }
                return res;
            }
            Err(adv_errors) => errors.extend(adv_errors),
        }
    }

    let rest_routes: Vec<RouteConfig> = routes
        .iter()
        .filter(|r| r.route_type == "openai_chat")
        .take(2)
        .map(capped_rest_route)
        .collect();
    if opts.preferred_model.is_none() && rest_routes.len() >= 2 {
        let t0 = Instant::now();
        let mut hedged_opts = HedgedRestOptions::new(rest_routes, &prompt);
        hedged_opts.hedge_delay_ms = REVIEW_HEDGE_DELAY_MS;
        hedged_opts.call.cwd = Some(opts.cwd.to_string_lossy().into_owned());
        hedged_opts.call.reasoning_effort = "high".to_string();
        hedged_opts.call.max_file_chars = REVIEW_MAX_FILE_CHARS;
        let h = call_rest_hedged(hedged_opts).await;
        let dur_ms = t0.elapsed().as_millis();
        if h.ok {
            if let Some(rt) = h.route.clone() {
                emit_rest_usage(opts.on_usage.as_ref(), &rt, &h, dur_ms as f64);
                let parsed =
                    parse_review_response(h.text.as_deref().unwrap_or(""), opts.memory_candidates);
                let fam = route_family(&rt);
                let res = apply_parsed(
                    DiffReviewResult {
                        ok: true,
                        route_id: Some(rt.id),
                        model: Some(rt.model),
                        same_family_fallback: effective_exclude
                            .as_deref()
                            .is_some_and(|e| e == fam),
                        family: Some(fam),
                        excluded_family: effective_exclude,
                        hedged: h.hedged,
                        truncated: diff_obj.truncated,
                        duration_ms: dur_ms as u64,
                        ..Default::default()
                    },
                    parsed,
                );
                if let Some(key) = cache_key {
                    cache_set(key, &res, opts.secret_values);
                }
                return res;
            }
        }
        if let Some(reason) = h.reason {
            errors.push(format!("hedged-rest: {reason}"));
        }
    }

    for route in routes.iter().take(REVIEW_MAX_FALLBACK_ROUTES) {
        let t0 = Instant::now();
        match run_one_review_route(
            opts.cfg,
            opts.cwd,
            route,
            &prompt,
            opts.memory_candidates,
            opts.secret_values,
            opts.on_usage.as_ref(),
        )
        .await
        {
            RouteRunOutcome::Ok {
                route: rt,
                family: fam,
                parsed,
            } => {
                let res = apply_parsed(
                    DiffReviewResult {
                        ok: true,
                        route_id: Some(rt.id),
                        model: Some(rt.model),
                        same_family_fallback: effective_exclude
                            .as_deref()
                            .is_some_and(|e| e == fam),
                        family: Some(fam),
                        excluded_family: effective_exclude,
                        truncated: diff_obj.truncated,
                        duration_ms: t0.elapsed().as_millis() as u64,
                        ..Default::default()
                    },
                    parsed,
                );
                if let Some(key) = cache_key {
                    cache_set(key, &res, opts.secret_values);
                }
                return res;
            }
            RouteRunOutcome::Err { route: rt, error } => errors.push(format!("{}: {error}", rt.id)),
        }
    }

    DiffReviewResult {
        ok: false,
        reason: Some(format!(
            "Wszystkie trasy reviewer zawiodły: {}",
            errors.join(" | ")
        )),
        memory_rejected: opts.memory_candidates.to_vec(),
        duration_ms: started.elapsed().as_millis() as u64,
        ..Default::default()
    }
}
