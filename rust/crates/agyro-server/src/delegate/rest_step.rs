//! REST (`openai_chat`) route execution step for `delegate_smart_task`.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agyro_context::{
    apply_patch_blocks, parse_patch_blocks, ApplyPatchOptions, ContextMode, REST_PATCH_INSTRUCTIONS,
};
use agyro_core::config::{route_family, RouteConfig};
use agyro_core::otel::new_span_id;
use agyro_core::safety::decide_file_tool;
use agyro_core::usage::{
    estimate_tokens, parse_reset_delay_sec, record_usage_event, RecordUsageOptions, UsageEvent,
};
use agyro_gate::{apply_worktree_patch, extract_worktree_patch};
use agyro_rest::{call_rest, RestCallOptions, RestProgressEvent};
use chrono::Utc;
use serde_json::{json, Value};

use crate::pipeline::{run_post_completion_pipeline, PostPipelineOptions};
use crate::progress::{
    append_progress_safe, build_compact_board_card, format_header, handoff_note, stamp,
    write_checkpoint, BoardCardParams, HeaderMeta, HANDOFF_TAIL_CHARS,
};
use crate::schemas::mcp_with_state;

use super::{
    cb_release_probe, emit_progress, format_delegate_response, record_failure_handoff,
    register_active, CascadeState, DelegateContext, FailureHandoff, RunTracker,
};

fn decide_file_for_patch(target: &str) -> Result<(), String> {
    match decide_file_tool("write", target) {
        agyro_core::safety::SafetyDecision::Allow => Ok(()),
        agyro_core::safety::SafetyDecision::Deny { reason } => Err(reason),
        agyro_core::safety::SafetyDecision::ForceAsk { reason } => Err(reason),
    }
}

pub(super) async fn run_rest_route_step(
    ctx: &DelegateContext<'_>,
    cs: &mut CascadeState,
    route: &RouteConfig,
) -> Option<Value> {
    cs.progress_step += 1;
    let step = cs.progress_step;
    let total = cs.total_routes;
    emit_progress(
        ctx.progress_notifier,
        step,
        total,
        format!("START REST {}", route.id),
    );
    append_progress_safe(
        ctx.progress_path,
        &format!("- [{}] START REST {} ({})", stamp(), route.id, route.model),
        ctx.secrets,
    )
    .await;

    let started_at_ms = Utc::now().timestamp_millis();
    let span_id = new_span_id();
    cs.last = Some(RunTracker {
        route_id: route.id.clone(),
        engine: "rest".to_string(),
        model: route.model.clone(),
        label: route.label.as_deref().unwrap_or(&route.id).to_string(),
        status: "running".to_string(),
        started_at_ms,
        error: None,
    });
    register_active(
        ctx.state,
        ctx.task_id,
        route,
        "rest",
        ctx.task_preview,
        ctx.caller_tag,
    );

    let mut effective_route = route.clone();
    if ctx.goal_mode {
        if let Some(gt) = ctx.goal_timeout_ms {
            effective_route.timeout_ms = Some(gt);
            effective_route
                .extra
                .insert("goalTimeoutMs".to_string(), json!(gt));
        }
    }

    let route_effort = ctx
        .args
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .or_else(|| route.extra.get("defaultEffort").and_then(Value::as_str))
        .unwrap_or("max");
    let route_context = ctx
        .args
        .get("context_window")
        .and_then(Value::as_str)
        .or_else(|| {
            route
                .extra
                .get("defaultContextWindow")
                .and_then(Value::as_str)
        })
        .unwrap_or("max");
    let rest_apply_edits = ctx
        .args
        .get("rest_apply_edits")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut route_task = format!(
        "{}{}",
        ctx.base_task,
        handoff_note(cs.handoff.as_ref(), ctx.progress_path)
    );
    if rest_apply_edits && ctx.allow_edits && !route_task.contains("<<<<<<< SEARCH") {
        route_task.push_str(&format!("\n\n{REST_PATCH_INSTRUCTIONS}"));
    }

    let max_file_chars = ctx
        .cfg
        .rest
        .as_ref()
        .and_then(|r| r.max_file_chars)
        .unwrap_or(400_000);
    let compress_threshold = ctx
        .cfg
        .rest
        .as_ref()
        .and_then(|r| r.extra.get("compressThresholdChars"))
        .and_then(Value::as_u64)
        .map(|v| v as usize);
    let target_file_chars = ctx
        .cfg
        .rest
        .as_ref()
        .and_then(|r| r.extra.get("targetFileChars"))
        .and_then(Value::as_u64)
        .map(|v| v as usize);

    let checkpoint_at = Arc::new(AtomicUsize::new(0));
    let prog_path_cb = ctx.progress_path.map(ToOwned::to_owned);
    let secrets_cb = ctx.secrets.to_vec();
    let cp_every = ctx.checkpoint_every;

    let on_progress = Arc::new(move |ev: RestProgressEvent| {
        let pp = prog_path_cb.clone();
        let sec = secrets_cb.clone();
        match ev {
            RestProgressEvent::ContextPack { stats } => {
                if let Some(p) = pp {
                    let line = format!(
                        "  - context-pack({}): {} -> {} chars (-{}%, outline={})",
                        stats.effective_mode,
                        stats.raw_chars,
                        stats.packed_chars,
                        stats.saved_pct,
                        stats.files_outlined
                    );
                    tokio::spawn(async move {
                        append_progress_safe(Some(&p), &line, &sec).await;
                    });
                }
            }
            RestProgressEvent::Text { chars, .. } => {
                let prev = checkpoint_at.load(Ordering::Relaxed);
                if cp_every > 0 && chars.saturating_sub(prev) >= cp_every {
                    checkpoint_at.store(chars, Ordering::Relaxed);
                    if let Some(p) = pp {
                        let line = format!("  - stream: ~{chars} znaków");
                        tokio::spawn(async move {
                            append_progress_safe(Some(&p), &line, &sec).await;
                        });
                    }
                }
            }
            RestProgressEvent::Checkpoint { chars, tail } => {
                if let Some(p) = pp {
                    tokio::spawn(async move {
                        write_checkpoint(Some(&p), &sec, &tail, chars, 0).await;
                    });
                }
            }
        }
    });

    let call_opts = RestCallOptions {
        route: effective_route.clone(),
        task: route_task.clone(),
        cwd: Some(ctx.effective_cwd.to_string_lossy().into_owned()),
        file_paths: ctx.file_paths.to_vec(),
        image_paths: ctx.image_paths.to_vec(),
        reasoning_effort: route_effort.to_string(),
        max_file_chars,
        file_context_mode: ctx.file_context_mode.as_str().to_string(),
        tier: ctx.effective_tier.to_string(),
        compress_threshold_chars: compress_threshold,
        target_file_chars,
        force_tight_context: cs.saw_context_overflow && ctx.file_context_mode == ContextMode::Auto,
        stall_timeout_ms: ctx.stall_timeout_ms,
        on_progress: Some(on_progress),
        cancel_token: Some(ctx.cancel_token.clone()),
        prefix_system: None,
        api_key_override: None,
    };

    let mut r = call_rest(call_opts.clone()).await;
    if !ctx.cancel_token.is_cancelled()
        && ctx.retry_on_rate_limit
        && !r.ok
        && r.reason_type.as_deref() == Some("limit")
        && r.limit_kind.as_deref() == Some("rate_limit")
    {
        let header_map: HashMap<String, String> = r
            .rate_limit_headers
            .clone()
            .unwrap_or_default()
            .into_iter()
            .collect();
        let delay_sec = parse_reset_delay_sec(&header_map, Utc::now().timestamp_millis());
        let backoff_ms = match delay_sec {
            Some(sec) => (sec * 1_000).clamp(2_000, 30_000),
            None => (2_000 * (1 + cs.failed_routes.len() as u64)).min(15_000),
        };
        append_progress_safe(
            ctx.progress_path,
            &format!(
                "- [{}] RETRY {} po rate-limit ({backoff_ms} ms)",
                stamp(),
                route.id
            ),
            ctx.secrets,
        )
        .await;
        tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
        r = call_rest(call_opts).await;
    }

    if r.ok && r.needs_decision {
        cb_release_probe(route);
        if let Some(ref mut l) = cs.last {
            l.status = "needs_decision".to_string();
        }
        let body = r.text.unwrap_or_default();
        let dur = (Utc::now().timestamp_millis() - started_at_ms).max(0) as f64;
        let (in_tok, out_tok, est) = match r.usage {
            Some(u) => (u.prompt_tokens, u.completion_tokens, false),
            None => (estimate_tokens(&route_task), estimate_tokens(&body), true),
        };
        record_usage_event(
            UsageEvent {
                kind: Some("delegate".to_string()),
                route_id: Some(route.id.clone()),
                engine: Some("rest".to_string()),
                model: Some(route.model.clone()),
                family: Some(route_family(route)),
                tier: Some(ctx.effective_tier.to_string()),
                status: Some("needs_decision".to_string()),
                duration_ms: dur,
                ttft_ms: r.ttft_ms.map(|v| v as f64),
                input_tokens: in_tok,
                output_tokens: out_tok,
                tokens_estimated: est,
                rate_limit_headers: r.rate_limit_headers,
                trace_id: Some(ctx.trace_id.to_string()),
                span_id: Some(span_id),
                parent_span_id: Some(ctx.root_span_id.to_string()),
                ..UsageEvent::default()
            },
            &RecordUsageOptions {
                ledger_path: ctx.state.ledger_path_opt(),
                skip_cooldown: false,
                now_ms: None,
            },
        );
        append_progress_safe(
            ctx.progress_path,
            &format!("- [{}] PAUSED (needs_decision) {}", stamp(), route.id),
            ctx.secrets,
        )
        .await;
        return Some(mcp_with_state(
            body.clone(),
            json!({ "ok": false, "needsDecision": true, "text": body }),
            false,
        ));
    }

    if r.ok {
        if let Some(ref mut l) = cs.last {
            l.status = "ok".to_string();
        }
        let body = r.text.unwrap_or_default();
        let pipeline_cwd = ctx.worktree.map_or(ctx.cwd, |wt| wt.worktree_dir.as_path());
        let mut applied_files: Vec<String> = Vec::new();
        let mut patch_note = String::new();
        let mut edits_active = false;

        if rest_apply_edits && ctx.allow_edits {
            let blocks = parse_patch_blocks(&body);
            if !blocks.is_empty() {
                let applied = apply_patch_blocks(&ApplyPatchOptions {
                    blocks: &blocks,
                    cwd: pipeline_cwd,
                    allow_protected: ctx.allow_protected,
                    blocked_write_paths: &ctx.cfg.acp.blocked_write_paths,
                    decide_file_fn: Some(&decide_file_for_patch),
                });
                applied_files = applied.applied_files;
                if applied.ok && !applied_files.is_empty() {
                    edits_active = true;
                    patch_note = format!(
                        "\n\n> [fast-apply] Zaaplikowano bloki SEARCH/REPLACE do: {}",
                        applied_files.join(", ")
                    );
                    append_progress_safe(
                        ctx.progress_path,
                        &format!(
                            "- [{}] FAST-APPLY REST {}: {}",
                            stamp(),
                            route.id,
                            applied_files.join(", ")
                        ),
                        ctx.secrets,
                    )
                    .await;
                } else if !applied.failed_blocks.is_empty() {
                    let fails: Vec<String> = applied
                        .failed_blocks
                        .iter()
                        .map(|b| format!("{} ({})", b.file, b.reason))
                        .collect();
                    patch_note = format!(
                        "\n\n> [fast-apply] Nie udało się zaaplikować {} bloków: {}",
                        applied.failed_blocks.len(),
                        fails.join("; ")
                    );
                }
            }
        }

        let snap_for_pipe = ctx
            .worktree
            .map(|wt| wt.base_ref.as_str())
            .or(ctx.snapshot_ref);
        let combined_raw = format!("{body}{patch_note}");
        let post = run_post_completion_pipeline(&PostPipelineOptions {
            cfg: ctx.cfg,
            cwd: pipeline_cwd,
            route,
            engine_cfg: None,
            engine_name: "rest",
            raw_text: &combined_raw,
            allow_edits: edits_active,
            allow_protected: ctx.allow_protected,
            bugbot_mode: if edits_active { ctx.bugbot_mode } else { "off" },
            max_fix_rounds: usize::from(edits_active),
            memory_mode: ctx.memory_mode,
            confidential_only: ctx.confidential_only,
            intent: &ctx
                .args
                .get("task_description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(400)
                .collect::<String>(),
            secrets: ctx.secrets,
            progress_path: ctx.progress_path,
            effective_tier: ctx.effective_tier,
            route_effort,
            route_context,
            stall_timeout_ms: ctx.stall_timeout_ms,
            snapshot_ref: snap_for_pipe,
            fallback_acp_routes: &[],
            verify_command: if edits_active {
                ctx.args.get("verify_command").and_then(Value::as_str)
            } else {
                None
            },
            live_session: None,
            trace_id: Some(ctx.trace_id),
            parent_span_id: Some(&span_id),
            ledger_path: ctx.state.ledger_path_opt(),
        })
        .await;
        cb_release_probe(route);

        let dur = (Utc::now().timestamp_millis() - started_at_ms).max(0) as u64;
        let (in_tok, out_tok, r_tok, c_tok, est) = match &r.usage {
            Some(u) => (
                u.prompt_tokens,
                u.completion_tokens,
                u.reasoning_tokens,
                u.cached_tokens,
                false,
            ),
            None => (
                estimate_tokens(&route_task),
                estimate_tokens(&body),
                0,
                0,
                true,
            ),
        };
        record_usage_event(
            UsageEvent {
                kind: Some("delegate".to_string()),
                route_id: Some(route.id.clone()),
                engine: Some("rest".to_string()),
                model: Some(route.model.clone()),
                family: Some(route_family(route)),
                tier: Some(ctx.effective_tier.to_string()),
                status: Some("ok".to_string()),
                duration_ms: dur as f64,
                ttft_ms: r.ttft_ms.map(|v| v as f64),
                input_tokens: in_tok,
                output_tokens: out_tok,
                reasoning_tokens: r_tok,
                cached_tokens: c_tok,
                tokens_estimated: est,
                rate_limit_headers: r.rate_limit_headers,
                trace_id: Some(ctx.trace_id.to_string()),
                span_id: Some(span_id),
                parent_span_id: Some(ctx.root_span_id.to_string()),
                w1_passed: post.w1_passed,
                w2_blocking_count: post.w2_blocking_count.map(|n| n as u64),
                ..UsageEvent::default()
            },
            &RecordUsageOptions {
                ledger_path: ctx.state.ledger_path_opt(),
                skip_cooldown: false,
                now_ms: None,
            },
        );
        append_progress_safe(
            ctx.progress_path,
            &format!("- [{}] DONE {} ({dur} ms)", stamp(), route.id),
            ctx.secrets,
        )
        .await;

        let mut out_patch: Option<String> = None;
        let mut apply_failed = false;
        let mut worktree_note = String::new();
        if let Some(wt) = ctx.worktree {
            if edits_active {
                let patch_res = extract_worktree_patch(wt).await;
                if patch_res.ok {
                    out_patch = Some(patch_res.patch.clone());
                    if ctx.isolation_mode == "worktree" && !patch_res.patch.trim().is_empty() {
                        let applied = apply_worktree_patch(ctx.cwd, &patch_res.patch).await;
                        if !applied.ok {
                            apply_failed = true;
                            let preview: String = patch_res.patch.chars().take(24_000).collect();
                            worktree_note = format!(
                                "\n\n⚠️ [worktree] Nie udało się automatycznie zaaplikować patcha do {} ({}). Patch zachowany poniżej:\n\n```diff\n{preview}\n```",
                                ctx.cwd.to_string_lossy(),
                                applied.reason
                            );
                        }
                    }
                }
            }
        }

        let changed = if post.changed_files.is_empty() {
            applied_files
        } else {
            post.changed_files
        };
        let board_card = ctx.compact_board_card.then(|| {
            build_compact_board_card(&BoardCardParams {
                route_id: &route.id,
                family: &route_family(route),
                caller_tag: ctx.caller_tag,
                changed_files: &changed,
                w1_passed: post.w1_passed,
                w2_blocking_count: post.w2_blocking_count,
                snapshot_ref: ctx.snapshot_ref,
            })
        });
        let hdr = format_header(&HeaderMeta {
            route: &effective_route,
            attempts: &cs.attempts,
            applied_effort: None,
            applied_context_window: None,
            goal_timeout_ms: ctx.goal_timeout_ms,
            limit_kind: None,
            progress_path: ctx.progress_path,
            snapshot_ref: ctx.snapshot_ref,
        });
        let card_part = board_card
            .as_deref()
            .map(|c| format!("{c}\n\n"))
            .unwrap_or_default();
        let budget_note = if route_family(route) == "gemini" {
            ctx.gemini_budget_warn_note
                .map(|n| format!("\n\n{n}"))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let md_out = format!("{hdr}{card_part}{}{worktree_note}{budget_note}", post.text);
        let mut payload = json!({
            "ok": !apply_failed,
            "routeId": route.id,
            "engine": "rest",
            "model": route.model,
            "family": route_family(route),
            "tier": ctx.effective_tier,
            "text": md_out,
            "changedFiles": changed,
            "w1Passed": post.w1_passed,
            "w2BlockingCount": post.w2_blocking_count,
            "snapshotRef": ctx.snapshot_ref,
            "patch": (ctx.isolation_mode == "worktree_patch" || apply_failed).then_some(out_patch).flatten(),
            "boardCard": board_card,
        });
        if apply_failed {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("applyFailed".to_string(), Value::Bool(true));
            }
        }
        return Some(format_delegate_response(
            ctx.response_format,
            md_out,
            payload,
            apply_failed,
        ));
    }

    cb_release_probe(route);
    if r.limit_kind.as_deref() == Some("context_length") {
        cs.saw_context_overflow = true;
    }
    let r_type = r
        .reason_type
        .as_deref()
        .unwrap_or(if r.skipped { "skipped" } else { "error" });
    let reason_str = r.reason.as_deref().unwrap_or("unknown");
    if !r.skipped {
        let dur = (Utc::now().timestamp_millis() - started_at_ms).max(0) as f64;
        record_usage_event(
            UsageEvent {
                kind: Some("delegate".to_string()),
                route_id: Some(route.id.clone()),
                engine: Some("rest".to_string()),
                model: Some(route.model.clone()),
                family: Some(route_family(route)),
                tier: Some(ctx.effective_tier.to_string()),
                status: Some("error".to_string()),
                duration_ms: dur,
                ttft_ms: r.ttft_ms.map(|v| v as f64),
                reason_type: Some(r_type.to_string()),
                limit_kind: r.limit_kind.clone(),
                input_tokens: estimate_tokens(&route_task),
                output_tokens: 0,
                tokens_estimated: true,
                rate_limit_headers: r.rate_limit_headers,
                trace_id: Some(ctx.trace_id.to_string()),
                span_id: Some(span_id),
                parent_span_id: Some(ctx.root_span_id.to_string()),
                ..UsageEvent::default()
            },
            &RecordUsageOptions {
                ledger_path: ctx.state.ledger_path_opt(),
                skip_cooldown: false,
                now_ms: None,
            },
        );
    }
    let lk_suffix = r
        .limit_kind
        .as_deref()
        .map(|k| format!("/{k}"))
        .unwrap_or_default();
    cs.attempts.push(format!(
        "- {} [{r_type}{lk_suffix}]: {}{reason_str}",
        route.id,
        if r.skipped { "pominięto — " } else { "" }
    ));
    if let Some(ref mut l) = cs.last {
        l.status = "error".to_string();
        l.error = Some(reason_str.to_string());
    }
    let partial = r.partial_text.unwrap_or_default();
    let tail: String = {
        let count = partial.chars().count();
        if count > HANDOFF_TAIL_CHARS {
            partial.chars().skip(count - HANDOFF_TAIL_CHARS).collect()
        } else {
            partial
        }
    };
    record_failure_handoff(
        cs,
        FailureHandoff {
            route,
            reason_type: r_type,
            error: reason_str,
            limit_kind: r.limit_kind.as_deref(),
            tools: Vec::new(),
            last_output: &tail,
            git_status: String::new(),
            secrets: ctx.secrets,
        },
    );
    append_progress_safe(
        ctx.progress_path,
        &format!(
            "- [{}] FAILED {} ({r_type}{lk_suffix}: {reason_str})",
            stamp(),
            route.id
        ),
        ctx.secrets,
    )
    .await;
    None
}
