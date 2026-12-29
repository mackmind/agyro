//! Competitive Best-of-N Worktree Tournament Runner (SOTA-2).
//!
//! 1:1 parity with `router/tournament-runner.mjs`:
//! - Launches `N` (clamped to `1..=3`) candidates from DISTINCT model families concurrently
//!   inside isolated detached git worktrees.
//! - Runs Layer 1 `run_quality_gate_async` + optional `run_verify_command` in each worktree.
//! - When `>= 2` candidates pass Layer 1, runs a pairwise 3rd-family judge via `run_diff_review`
//!   (or `judge_override` for tests).
//! - Optionally applies the winning patch under the per-repo worktree mutex and ALWAYS removes
//!   all temporary worktrees.

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use agyro_core::config::{
    resolve_acp_engine, route_family, AcpConfig, CooldownInfo, RouteConfig, RouterConfig,
};
use futures_util::future::join_all;
use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::diff_reviewer::{run_diff_review, DiffReviewOptions};
use crate::quality_gate::{run_quality_gate_async, QualityGateOptions, QualityGateResult};
use crate::verify_runner::{run_verify_command, VerifyCommandOptions, VerifyResult};
use crate::worktree::{
    apply_worktree_patch, create_isolated_worktree, extract_worktree_patch,
    remove_isolated_worktree, IsolatedWorktree,
};

const TOURNAMENT_JUDGE_SYSTEM_RULES: &str = "You are an impartial senior engineering tournament judge. Compare Candidate A and Candidate B git diffs against the task intent. Reply with WINNER: A or WINNER: B on the very first line, followed by 1-2 sentences explaining why.";
const JUDGE_DIFF_SLICE_CHARS: usize = 18_000;

/// Select up to `max_candidates` (clamped to `1..=3`) routes from DISTINCT model families.
pub fn pick_distinct_family_candidates(
    routes: &[RouteConfig],
    max_candidates: usize,
) -> Vec<RouteConfig> {
    let limit = max_candidates.clamp(1, 3);
    let mut picked = Vec::with_capacity(limit);
    let mut seen = HashSet::new();
    for route in routes {
        let fam = route_family(route);
        if !seen.insert(fam) {
            continue;
        }
        picked.push(route.clone());
        if picked.len() >= limit {
            break;
        }
    }
    picked
}

/// Input handed to the caller-supplied candidate runner closure.
#[derive(Debug, Clone)]
pub struct CandidateRunInput {
    pub route: RouteConfig,
    pub worktree_dir: PathBuf,
    pub engine_cfg: Option<AcpConfig>,
    pub engine_name: String,
    pub task: String,
    pub file_paths: Vec<String>,
    pub image_paths: Vec<String>,
    pub allow_protected: bool,
}

/// Output returned by the caller-supplied candidate runner closure.
#[derive(Debug, Clone, Default)]
pub struct CandidateRunOutput {
    pub ok: bool,
    pub text: String,
    pub error: Option<String>,
}

pub type CandidateFuture = Pin<Box<dyn Future<Output = CandidateRunOutput> + Send>>;
pub type CandidateRunner = Arc<dyn Fn(CandidateRunInput) -> CandidateFuture + Send + Sync>;

/// Input passed to an optional `judge_override` callback.
#[derive(Debug, Clone)]
pub struct JudgeInput {
    pub a: TournamentCandidateResult,
    pub b: TournamentCandidateResult,
    pub intent: String,
}

/// Verdict returned by an optional `judge_override` callback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JudgeVerdict {
    pub pick: String,
    pub reason: String,
}

pub type JudgeFuture = Pin<Box<dyn Future<Output = JudgeVerdict> + Send>>;
pub type JudgeFn = Arc<dyn Fn(JudgeInput) -> JudgeFuture + Send + Sync>;

/// Options controlling [`run_worktree_tournament`].
#[derive(Clone)]
pub struct TournamentOptions<'a> {
    pub cfg: &'a RouterConfig,
    pub cwd: &'a Path,
    pub routes: &'a [RouteConfig],
    pub max_candidates: usize,
    pub snapshot_ref: Option<&'a str>,
    pub task: &'a str,
    pub intent: &'a str,
    pub file_paths: &'a [String],
    pub image_paths: &'a [String],
    pub allow_protected: bool,
    pub verify_command: Option<&'a str>,
    pub secret_values: &'a [String],
    pub cooldowns: Option<&'a BTreeMap<String, CooldownInfo>>,
    pub confidential_only: bool,
    pub apply_winner: bool,
    pub run_candidate: CandidateRunner,
    pub judge_override: Option<JudgeFn>,
}

impl<'a> TournamentOptions<'a> {
    pub fn new(
        cfg: &'a RouterConfig,
        cwd: &'a Path,
        routes: &'a [RouteConfig],
        run_candidate: CandidateRunner,
    ) -> Self {
        Self {
            cfg,
            cwd,
            routes,
            max_candidates: 2,
            snapshot_ref: None,
            task: "",
            intent: "",
            file_paths: &[],
            image_paths: &[],
            allow_protected: false,
            verify_command: None,
            secret_values: &[],
            cooldowns: None,
            confidential_only: false,
            apply_winner: true,
            run_candidate,
            judge_override: None,
        }
    }
}

/// Per-candidate outcome recorded by [`run_worktree_tournament`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TournamentCandidateResult {
    pub route: RouteConfig,
    pub family: String,
    pub ok: bool,
    #[serde(default)]
    pub w1_passed: bool,
    #[serde(default)]
    pub secret_blocked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default)]
    pub failed_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<QualityGateResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_res: Option<VerifyResult>,
    #[serde(default)]
    pub patch: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub duration_ms: u64,
}

/// Overall result returned by [`run_worktree_tournament`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TournamentResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub winner: Option<TournamentCandidateResult>,
    #[serde(default)]
    pub judge_note: String,
    #[serde(default)]
    pub applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub apply_reason: Option<String>,
    #[serde(default)]
    pub patch: String,
    #[serde(default)]
    pub results: Vec<TournamentCandidateResult>,
}

fn winner_b_regex() -> Option<&'static Regex> {
    static RE: OnceLock<Option<Regex>> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)\bWINNER\s*:\s*B\b").ok())
        .as_ref()
}

fn truncate_chars(s: &str, max_chars: usize) -> &str {
    match s.char_indices().nth(max_chars) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

async fn execute_candidate(
    opts: &TournamentOptions<'_>,
    route: RouteConfig,
    base_ref: &str,
) -> (TournamentCandidateResult, Option<IsolatedWorktree>) {
    let started = Instant::now();
    let family = route_family(&route);
    let wt = match create_isolated_worktree(opts.cwd, &format!("tourn-{family}"), base_ref).await {
        Ok(wt) => wt,
        Err(reason) => {
            return (
                TournamentCandidateResult {
                    route,
                    family,
                    ok: false,
                    w1_passed: false,
                    secret_blocked: false,
                    stage: Some("worktree".to_string()),
                    reason: Some(reason),
                    failed_count: 0,
                    gate: None,
                    verify_res: None,
                    patch: String::new(),
                    text: String::new(),
                    duration_ms: started.elapsed().as_millis() as u64,
                },
                None,
            );
        }
    };

    let engine_name = route.engine.clone().unwrap_or_else(|| {
        if route.route_type == "acp" {
            "commandcode"
        } else {
            "rest"
        }
        .to_string()
    });
    let engine_cfg = if route.route_type == "acp" {
        Some(resolve_acp_engine(opts.cfg, &engine_name).config)
    } else {
        None
    };

    let run_input = CandidateRunInput {
        route: route.clone(),
        worktree_dir: wt.worktree_dir.clone(),
        engine_cfg,
        engine_name,
        task: opts.task.to_string(),
        file_paths: opts.file_paths.to_vec(),
        image_paths: opts.image_paths.to_vec(),
        allow_protected: opts.allow_protected,
    };
    let run_res = (opts.run_candidate)(run_input).await;
    if !run_res.ok {
        return (
            TournamentCandidateResult {
                route,
                family,
                ok: false,
                w1_passed: false,
                secret_blocked: false,
                stage: Some("run".to_string()),
                reason: Some(
                    run_res
                        .error
                        .unwrap_or_else(|| "candidate failed".to_string()),
                ),
                failed_count: 0,
                gate: None,
                verify_res: None,
                patch: String::new(),
                text: run_res.text,
                duration_ms: started.elapsed().as_millis() as u64,
            },
            Some(wt),
        );
    }

    let patch_res = extract_worktree_patch(&wt).await;
    let patch = if patch_res.ok {
        patch_res.patch
    } else {
        String::new()
    };
    if patch.trim().is_empty() {
        return (
            TournamentCandidateResult {
                route,
                family,
                ok: false,
                w1_passed: false,
                secret_blocked: false,
                stage: Some("diff".to_string()),
                reason: Some("empty patch".to_string()),
                failed_count: 0,
                gate: None,
                verify_res: None,
                patch: String::new(),
                text: run_res.text,
                duration_ms: started.elapsed().as_millis() as u64,
            },
            Some(wt),
        );
    }

    let gate = run_quality_gate_async(&QualityGateOptions {
        cwd: wt.worktree_dir.clone(),
        base_ref: Some(base_ref.to_string()),
        secret_values: opts.secret_values.to_vec(),
        ..Default::default()
    })
    .await;

    let verify_res = if gate.ok && !gate.secret_blocked {
        if let Some(cmd) = opts.verify_command.filter(|c| !c.trim().is_empty()) {
            Some(
                run_verify_command(
                    cmd,
                    &VerifyCommandOptions {
                        cwd: wt.worktree_dir.clone(),
                        ..Default::default()
                    },
                )
                .await,
            )
        } else {
            None
        }
    } else {
        None
    };

    let verify_ok = verify_res.as_ref().is_none_or(|v| v.skipped || v.ok);
    let w1_passed = gate.ok && !gate.secret_blocked && verify_ok;
    let failed_count = gate.failed_checks.len()
        + usize::from(verify_res.as_ref().is_some_and(|v| !v.ok && !v.skipped));

    (
        TournamentCandidateResult {
            route,
            family,
            ok: true,
            w1_passed,
            secret_blocked: gate.secret_blocked,
            stage: None,
            reason: None,
            failed_count,
            gate: Some(gate),
            verify_res,
            patch,
            text: run_res.text,
            duration_ms: started.elapsed().as_millis() as u64,
        },
        Some(wt),
    )
}

async fn run_pairwise_judge(
    opts: &TournamentOptions<'_>,
    a: &TournamentCandidateResult,
    b: &TournamentCandidateResult,
) -> (usize, String) {
    if let Some(ref judge_fn) = opts.judge_override {
        let verdict = judge_fn(JudgeInput {
            a: a.clone(),
            b: b.clone(),
            intent: opts.intent.to_string(),
        })
        .await;
        let pick_idx = usize::from(verdict.pick.eq_ignore_ascii_case("B"));
        let note = if verdict.reason.is_empty() {
            format!("judge picked {}", if pick_idx == 1 { "B" } else { "A" })
        } else {
            verdict.reason
        };
        return (pick_idx, note);
    }

    let judge_diff = format!(
        "=== CANDIDATE A ({}, family={}) ===\n{}\n\n=== CANDIDATE B ({}, family={}) ===\n{}",
        a.route.id,
        a.family,
        truncate_chars(&a.patch, JUDGE_DIFF_SLICE_CHARS),
        b.route.id,
        b.family,
        truncate_chars(&b.patch, JUDGE_DIFF_SLICE_CHARS),
    );
    let judge_intent = format!(
        "Pairwise tournament judge: compare Candidate A and Candidate B diffs against the task intent below. \
         Reply with WINNER: A or WINNER: B on the first line followed by one sentence explaining why.\n\nIntent: {}",
        opts.intent
    );
    let exclude_both = vec![a.family.clone(), b.family.clone()];
    let mut review_opts = DiffReviewOptions::new(opts.cfg, opts.cwd);
    review_opts.diff_text = Some(&judge_diff);
    review_opts.intent = &judge_intent;
    review_opts.exclude_family = Some(&a.family);
    review_opts.exclude_families = &exclude_both;
    review_opts.custom_system_rules = Some(TOURNAMENT_JUDGE_SYSTEM_RULES);
    review_opts.confidential_only = opts.confidential_only;
    review_opts.secret_values = opts.secret_values;
    review_opts.cooldowns = opts.cooldowns;
    review_opts.use_cache = false;

    let j_res = run_diff_review(review_opts).await;
    if j_res.ok && !j_res.skipped {
        let pick_idx =
            usize::from(winner_b_regex().is_some_and(|re| re.is_match(&j_res.review_body)));
        let note = format!(
            "judge={} picked {}",
            j_res.route_id.as_deref().unwrap_or("reviewer"),
            if pick_idx == 1 { "B" } else { "A" }
        );
        (pick_idx, note)
    } else {
        (
            0,
            "judge unavailable, picked first W1-passing candidate".to_string(),
        )
    }
}

/// Run a competitive Best-of-N tournament across distinct model families in isolated git worktrees.
pub async fn run_worktree_tournament(opts: TournamentOptions<'_>) -> TournamentResult {
    let candidates = pick_distinct_family_candidates(opts.routes, opts.max_candidates);
    if candidates.is_empty() {
        return TournamentResult {
            ok: false,
            reason: Some("No distinct-family routes available for tournament".to_string()),
            winner: None,
            judge_note: String::new(),
            applied: false,
            apply_reason: None,
            patch: String::new(),
            results: Vec::new(),
        };
    }

    let base_ref = opts
        .snapshot_ref
        .filter(|s| !s.is_empty())
        .unwrap_or("HEAD");
    let futures = candidates
        .into_iter()
        .map(|route| execute_candidate(&opts, route, base_ref));
    let settled_pairs = join_all(futures).await;

    let mut results = Vec::with_capacity(settled_pairs.len());
    let mut worktrees = Vec::with_capacity(settled_pairs.len());
    for (res, wt_opt) in settled_pairs {
        results.push(res);
        if let Some(wt) = wt_opt {
            worktrees.push(wt);
        }
    }

    let outcome = async {
        let passing_indices: Vec<usize> = results
            .iter()
            .enumerate()
            .filter(|(_, r)| r.ok && r.w1_passed)
            .map(|(i, _)| i)
            .collect();

        if passing_indices.is_empty() {
            return TournamentResult {
                ok: false,
                reason: Some("No tournament candidate passed Layer 1 verification".to_string()),
                winner: None,
                judge_note: String::new(),
                applied: false,
                apply_reason: None,
                patch: String::new(),
                results,
            };
        }

        let (winner_idx, judge_note) = if passing_indices.len() == 1 {
            (passing_indices[0], "sole W1-passing candidate".to_string())
        } else {
            let a_idx = passing_indices[0];
            let b_idx = passing_indices[1];
            let (pick, note) = run_pairwise_judge(&opts, &results[a_idx], &results[b_idx]).await;
            (if pick == 1 { b_idx } else { a_idx }, note)
        };

        let winner = results[winner_idx].clone();
        let (ok, applied, apply_reason) = if opts.apply_winner {
            let apply_res = apply_worktree_patch(opts.cwd, &winner.patch).await;
            (apply_res.ok, apply_res.applied, Some(apply_res.reason))
        } else {
            (true, false, None)
        };

        TournamentResult {
            ok,
            reason: None,
            patch: winner.patch.clone(),
            winner: Some(winner),
            judge_note,
            applied,
            apply_reason,
            results,
        }
    }
    .await;

    for wt in &worktrees {
        remove_isolated_worktree(opts.cwd, wt).await;
    }

    outcome
}
