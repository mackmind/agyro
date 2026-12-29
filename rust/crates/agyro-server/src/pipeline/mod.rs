//! Post-completion verification & memory persistence pipeline:
//! - Routine memory verification (`memory_verify`)
//! - Layer 1 Quality Gate (`run_quality_gate_async`) + optional `run_verify_command`
//! - Auto-fix loop (`autofix`)
//! - Layer 2 Cross-Model Diff Review (`run_diff_review`) with piggyback memory verification.

mod autofix;
mod memory_verify;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agyro_acp::LiveAcpSession;
use agyro_core::config::{AcpConfig, CooldownInfo, RouteConfig, RouteHealthStat, RouterConfig};
use agyro_core::usage::{
    compute_route_health_map, get_all_cooldowns, record_usage_event, RecordUsageOptions, UsageEvent,
};
use agyro_gate::{
    dedup_candidates, extract_memory_candidates, get_changed_files, remember_approved_candidates,
    run_diff_review, run_quality_gate_async, DiffReviewOptions, QualityGateOptions,
    RememberOptions, ReviewMode,
};

use crate::progress::{append_progress_safe, stamp};
use crate::runtime_state::{compute_engines_available, resolve_permission_policy};

use autofix::{maybe_run_verify, run_fix_on_route, FixContext};
pub use memory_verify::verify_memory_candidates_via_routine;

fn cooldowns_map() -> BTreeMap<String, CooldownInfo> {
    get_all_cooldowns()
        .into_iter()
        .map(|(k, v)| (k, v.to_cooldown_info()))
        .collect()
}

fn health_stats_map(ledger_path: Option<&Path>) -> BTreeMap<String, RouteHealthStat> {
    compute_route_health_map(ledger_path, 24.0, None)
        .into_iter()
        .map(|(k, v)| (k, v.to_health_stat()))
        .collect()
}

/// Parameters for [`run_post_completion_pipeline`].
pub struct PostPipelineOptions<'a> {
    pub cfg: &'a RouterConfig,
    pub cwd: &'a Path,
    pub route: &'a RouteConfig,
    pub engine_cfg: Option<&'a AcpConfig>,
    pub engine_name: &'a str,
    pub raw_text: &'a str,
    pub allow_edits: bool,
    pub allow_protected: bool,
    pub bugbot_mode: &'a str,
    pub max_fix_rounds: usize,
    pub memory_mode: &'a str,
    pub confidential_only: bool,
    pub intent: &'a str,
    pub secrets: &'a [String],
    pub progress_path: Option<&'a Path>,
    pub effective_tier: &'a str,
    pub route_effort: &'a str,
    pub route_context: &'a str,
    pub stall_timeout_ms: u64,
    pub snapshot_ref: Option<&'a str>,
    pub fallback_acp_routes: &'a [RouteConfig],
    pub verify_command: Option<&'a str>,
    pub live_session: Option<&'a LiveAcpSession>,
    pub trace_id: Option<&'a str>,
    pub parent_span_id: Option<&'a str>,
    pub ledger_path: Option<&'a Path>,
}

/// Output produced by [`run_post_completion_pipeline`].
#[derive(Debug, Clone)]
pub struct PostPipelineResult {
    pub text: String,
    pub changed_files: Vec<String>,
    pub w1_passed: Option<bool>,
    pub w2_blocking_count: Option<usize>,
}

/// Run the full post-completion pipeline (memory extraction, W1 gate, auto-fix loop, W2 review, mnemon capture).
pub async fn run_post_completion_pipeline(p: &PostPipelineOptions<'_>) -> PostPipelineResult {
    let (candidates, stripped_text) = if p.memory_mode == "read_auto" {
        let ex = extract_memory_candidates(p.raw_text, p.secrets);
        (ex.candidates, ex.stripped_text)
    } else {
        (Vec::new(), p.raw_text.to_string())
    };
    let deduped = if !candidates.is_empty() {
        dedup_candidates(&candidates, None, 0.72).await.accepted
    } else {
        Vec::new()
    };

    let is_git_repo = tokio::fs::try_exists(p.cwd.join(".git"))
        .await
        .unwrap_or(false);
    let changed = if is_git_repo && p.allow_edits {
        get_changed_files(p.cwd, p.snapshot_ref, None).await
    } else {
        Vec::new()
    };
    let should_run_bugbot =
        p.bugbot_mode != "off" && p.allow_edits && is_git_repo && !changed.is_empty();

    if !should_run_bugbot {
        let mut mem_note = String::new();
        if !deduped.is_empty() {
            let approved = verify_memory_candidates_via_routine(
                p.cfg,
                &deduped,
                p.cwd,
                p.secrets,
                p.ledger_path,
                p.confidential_only,
            )
            .await;
            if !approved.is_empty() {
                let saved = remember_approved_candidates(
                    &approved,
                    &RememberOptions {
                        cwd: p.cwd.to_path_buf(),
                        secret_values: p.secrets.to_vec(),
                        changed_files: changed.clone(),
                        ..RememberOptions::default()
                    },
                )
                .await;
                if !saved.saved.is_empty() {
                    mem_note = format!(
                        "\n\n> [mnemon] Zapisano automatycznie {} zweryfikowanych faktów (importance=2, 0 tur AGY).",
                        saved.saved.len()
                    );
                    append_progress_safe(
                        p.progress_path,
                        &format!(
                            "- [{}] MNEMON saved {} insights",
                            stamp(),
                            saved.saved.len()
                        ),
                        p.secrets,
                    )
                    .await;
                }
            }
        }
        return PostPipelineResult {
            text: format!("{stripped_text}{mem_note}"),
            changed_files: changed,
            w1_passed: None,
            w2_blocking_count: None,
        };
    }

    let mut notes: Vec<String> = Vec::new();
    let permission_policy = resolve_permission_policy(p.cfg, Some(p.effective_tier));
    let mut fix_rounds_used: usize = 0;

    let gate_opts = QualityGateOptions {
        cwd: p.cwd.to_path_buf(),
        base_ref: p.snapshot_ref.map(ToString::to_string),
        secret_values: p.secrets.to_vec(),
        ..QualityGateOptions::default()
    };
    let mut gate = run_quality_gate_async(&gate_opts).await;
    let mut verify_summary = String::new();
    if gate.ok && !gate.secret_blocked && p.verify_command.is_some() {
        let (v_ok, v_note) = maybe_run_verify(p.verify_command, p.cwd).await;
        verify_summary = v_note;
        if !v_ok {
            gate.ok = false;
            gate.summary.push_str(&verify_summary);
        }
    }
    append_progress_safe(
        p.progress_path,
        &format!(
            "- [{}] BUGBOT W1 ({}, {} files{})",
            stamp(),
            if gate.ok { "PASS" } else { "FAIL" },
            gate.changed_files.len(),
            if p.snapshot_ref.is_some() {
                ", scoped to snapshot"
            } else {
                ""
            }
        ),
        p.secrets,
    )
    .await;

    while !gate.ok
        && !gate.secret_blocked
        && (p.engine_cfg.is_some() || p.engine_name == "rest")
        && fix_rounds_used < p.max_fix_rounds
    {
        fix_rounds_used += 1;
        let fix_prompt = format!(
            "Warstwa 1 (deterministyczna bramka jakości) wykryła błędy w Twoich zmianach. Napraw je i nie ruszaj niepowiązanych plików:\n\n{}",
            gate.summary
        );
        append_progress_safe(
            p.progress_path,
            &format!(
                "- [{}] BUGBOT W1 auto-fix round {fix_rounds_used} on {}",
                stamp(),
                p.route.id
            ),
            p.secrets,
        )
        .await;
        let fix_ctx = FixContext {
            p,
            permission_policy: &permission_policy,
            changed_files: &gate.changed_files,
        };
        if !run_fix_on_route(&fix_ctx, &fix_prompt).await {
            break;
        }
        gate = run_quality_gate_async(&gate_opts).await;
        if gate.ok && !gate.secret_blocked && p.verify_command.is_some() {
            let (v_ok, v_note) = maybe_run_verify(p.verify_command, p.cwd).await;
            verify_summary = v_note;
            if !v_ok {
                gate.ok = false;
                gate.summary.push_str(&verify_summary);
            }
        }
        append_progress_safe(
            p.progress_path,
            &format!(
                "- [{}] BUGBOT W1 re-check after round {fix_rounds_used}: {}",
                stamp(),
                if gate.ok { "PASS" } else { "FAIL" }
            ),
            p.secrets,
        )
        .await;
    }

    if !verify_summary.is_empty() && !gate.summary.contains(&verify_summary) {
        notes.push(format!("{}{verify_summary}", gate.summary));
    } else {
        notes.push(gate.summary.clone());
    }

    let mut w2_blocking_count: Option<usize> = None;
    let mut mem_saved_count: usize = 0;

    if p.bugbot_mode == "auto" && gate.ok && !gate.secret_blocked {
        let cds = cooldowns_map();
        let health = health_stats_map(p.ledger_path);
        let engines_avail = compute_engines_available(p.cfg);
        let trace_owned = p.trace_id.map(ToString::to_string);
        let parent_owned = p.parent_span_id.map(ToString::to_string);
        let ledger_owned = p.ledger_path.map(PathBuf::from);
        let w1_ok = gate.ok;
        let on_usage = Arc::new(move |mut ev: UsageEvent| {
            ev.trace_id.clone_from(&trace_owned);
            ev.span_id = Some(agyro_core::otel::new_span_id());
            ev.parent_span_id.clone_from(&parent_owned);
            ev.w1_passed = Some(w1_ok);
            record_usage_event(
                ev,
                &RecordUsageOptions {
                    ledger_path: ledger_owned.as_deref(),
                    skip_cooldown: false,
                    now_ms: None,
                },
            );
        });

        let review = run_diff_review(DiffReviewOptions {
            cfg: p.cfg,
            cwd: p.cwd,
            base_ref: p.snapshot_ref,
            intent: p.intent,
            author_route: Some(p.route),
            confidential_only: p.confidential_only,
            memory_candidates: &deduped,
            secret_values: p.secrets,
            cooldowns: Some(&cds),
            health_stats: Some(&health),
            engines_available: Some(&engines_avail),
            on_usage: Some(on_usage),
            review_mode: ReviewMode::Standard,
            ..DiffReviewOptions::new(p.cfg, p.cwd)
        })
        .await;

        append_progress_safe(
            p.progress_path,
            &format!(
                "- [{}] BUGBOT W2 ({}: blocking={}, shouldFix={})",
                stamp(),
                review.route_id.as_deref().unwrap_or("skip"),
                review.blocking.len(),
                review.should_fix.len()
            ),
            p.secrets,
        )
        .await;

        if !review.memory_approved.is_empty() {
            let saved = remember_approved_candidates(
                &review.memory_approved,
                &RememberOptions {
                    cwd: p.cwd.to_path_buf(),
                    secret_values: p.secrets.to_vec(),
                    changed_files: gate.changed_files.clone(),
                    ..RememberOptions::default()
                },
            )
            .await;
            mem_saved_count = saved.saved.len();
            if mem_saved_count > 0 {
                append_progress_safe(
                    p.progress_path,
                    &format!(
                        "- [{}] MNEMON saved {mem_saved_count} W2-verified insights",
                        stamp()
                    ),
                    p.secrets,
                )
                .await;
            }
        }

        let mut w2_fix_ran = false;
        if review.ok
            && !review.skipped
            && !review.blocking.is_empty()
            && (p.engine_cfg.is_some() || p.engine_name == "rest")
            && fix_rounds_used < p.max_fix_rounds
        {
            fix_rounds_used += 1;
            let bullets = review
                .blocking
                .iter()
                .map(|b| format!("- {b}"))
                .collect::<Vec<_>>()
                .join("\n");
            let fix_prompt = format!(
                "Warstwa 2 (cross-model Bugbot: {}) znalazła błędy Blocking w Twoim diffie. Napraw wyłącznie poniższe problemy:\n\n{bullets}",
                review.route_id.as_deref().unwrap_or("reviewer")
            );
            append_progress_safe(
                p.progress_path,
                &format!(
                    "- [{}] BUGBOT W2 auto-fix round {fix_rounds_used} on {}",
                    stamp(),
                    p.route.id
                ),
                p.secrets,
            )
            .await;
            let fix_ctx = FixContext {
                p,
                permission_policy: &permission_policy,
                changed_files: &gate.changed_files,
            };
            if run_fix_on_route(&fix_ctx, &fix_prompt).await {
                w2_fix_ran = true;
                gate = run_quality_gate_async(&gate_opts).await;
                if gate.ok && !gate.secret_blocked && p.verify_command.is_some() {
                    let (v_ok, v_note) = maybe_run_verify(p.verify_command, p.cwd).await;
                    if !v_ok {
                        gate.ok = false;
                        gate.summary.push_str(&v_note);
                    }
                }
                notes.push(format!(
                    "\n### Ponowna Warstwa 1 po poprawce W2 ({})\n{}",
                    if gate.ok {
                        "PASS"
                    } else {
                        "FAIL — WYMAGA UWAGI AGY"
                    },
                    gate.summary
                ));
            }
        }

        if review.ok {
            w2_blocking_count = Some(review.blocking.len());
        }
        if review.ok && !review.skipped {
            let same_fam = if review.same_family_fallback {
                " · ⚠️ FALLBACK NA RODZINĘ AUTORA"
            } else {
                ""
            };
            let fix_note = if w2_fix_ran {
                " *(wykonano automatyczną rundę naprawczą po tym przeglądzie)*"
            } else {
                ""
            };
            let cache_note = if review.cached {
                " · cache"
            } else if review.hedged {
                " · hedged"
            } else {
                ""
            };
            let body = if review.no_issues {
                "✅ `NO_ISSUES`"
            } else {
                &review.review_body
            };
            notes.push(format!(
                "\n### Warstwa 2 — Cross-Model Review ({} · rodzina: {}, wykluczono: {}{same_fam}{cache_note}, {} ms){fix_note}\n{body}",
                review.route_id.as_deref().unwrap_or("reviewer"),
                review.family.as_deref().unwrap_or("unknown"),
                review.excluded_family.as_deref().unwrap_or("brak"),
                review.duration_ms
            ));
        } else if !review.ok {
            notes.push(format!(
                "\n### Warstwa 2 — Pominięto/Błąd\n{}",
                review.reason.as_deref().unwrap_or("unknown")
            ));
        }
    } else if gate.ok && !gate.secret_blocked && !deduped.is_empty() {
        let approved = verify_memory_candidates_via_routine(
            p.cfg,
            &deduped,
            p.cwd,
            p.secrets,
            p.ledger_path,
            p.confidential_only,
        )
        .await;
        if !approved.is_empty() {
            mem_saved_count = remember_approved_candidates(
                &approved,
                &RememberOptions {
                    cwd: p.cwd.to_path_buf(),
                    secret_values: p.secrets.to_vec(),
                    changed_files: gate.changed_files.clone(),
                    ..RememberOptions::default()
                },
            )
            .await
            .saved
            .len();
        }
    }

    if mem_saved_count > 0 {
        notes.push(format!(
            "\n> [mnemon] Zapisano automatycznie {mem_saved_count} zweryfikowanych faktów (importance=2, 0 tur AGY)."
        ));
    }
    if fix_rounds_used > 0 {
        notes.push(format!(
            "> [bugbot] Wykonano {fix_rounds_used} automatycznych rund naprawczych wewnątrz routera (0 dodatkowych tur AGY)."
        ));
    }

    PostPipelineResult {
        text: format!("{stripped_text}\n\n---\n{}", notes.join("\n")),
        changed_files: if gate.changed_files.is_empty() {
            changed
        } else {
            gate.changed_files
        },
        w1_passed: Some(gate.ok),
        w2_blocking_count,
    }
}
