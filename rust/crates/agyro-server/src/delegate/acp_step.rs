//! ACP route execution step for `delegate_smart_task`.

use std::path::Path;
use std::time::Duration;

use agyro_acp::{
    acquire_engine_lease, resolve_opencode_bin, resolve_vibe_bin, run_acp, AcpOutcome,
    LeaseOptions, RunAcpOptions,
};
use agyro_core::config::{build_sanitized_env, resolve_acp_engine, route_family, RouteConfig};
use agyro_core::mcp_profiles::{
    build_mcp_servers_for_profile, default_mcp_canonical_path, BuildMcpProfileOptions,
    CREATIVE_MCP_HINT, FAST_MCP_HINT,
};
use agyro_core::otel::new_span_id;
use agyro_core::safety::SAFETY_BOUNDARIES_PROMPT;
use agyro_core::usage::{estimate_tokens, record_usage_event, RecordUsageOptions, UsageEvent};
use agyro_gate::{apply_worktree_patch, extract_worktree_patch};
use chrono::Utc;
use serde_json::{json, Value};

use crate::pipeline::{run_post_completion_pipeline, PostPipelineOptions};
use crate::progress::{
    append_progress_safe, build_compact_board_card, format_header, git_status_short, handoff_note,
    progress_note, stamp, BoardCardParams, HeaderMeta,
};
use crate::runtime_state::{
    engine_caps_from_config, lock_unpoisoned, resolve_permission_policy, PAUSED_META_TTL_MS,
};
use crate::schemas::mcp_with_state;

use super::{
    cb_release_probe, emit_progress, format_delegate_response, record_failure_handoff,
    register_active, CascadeState, DelegateContext, FailureHandoff, RunTracker,
};

fn acp_engine_is_available(engine_name: &str, engine_cfg: &agyro_core::config::AcpConfig) -> bool {
    let script_ok = engine_cfg
        .cli_script
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|s| Path::new(s).exists());
    if script_ok {
        return true;
    }
    if engine_name.eq_ignore_ascii_case("opencode") {
        let env_map = build_sanitized_env(engine_cfg, None);
        return resolve_opencode_bin(&env_map).exists();
    }
    if engine_name.eq_ignore_ascii_case("vibe") {
        let env_map = build_sanitized_env(engine_cfg, None);
        return resolve_vibe_bin(&env_map).exists();
    }
    false
}

pub(super) async fn run_acp_route_step(
    ctx: &DelegateContext<'_>,
    cs: &mut CascadeState,
    route: &RouteConfig,
) -> Option<Value> {
    let engine_name = route.engine.as_deref().unwrap_or("commandcode");
    if cs.acp_broken_engines.contains(engine_name) {
        cb_release_probe(route);
        cs.attempts.push(format!(
            "- {}: pominięto (ACP {engine_name} niedostępne)",
            route.id
        ));
        return None;
    }

    let resolved = resolve_acp_engine(ctx.cfg, engine_name);
    if !acp_engine_is_available(engine_name, &resolved.config) {
        cb_release_probe(route);
        cs.acp_broken_engines.insert(engine_name.to_string());
        let script = resolved.config.cli_script.as_deref().unwrap_or("(missing)");
        cs.attempts.push(format!("- {}: brak {script}", route.id));
        return None;
    }

    let engine_caps = engine_caps_from_config(ctx.cfg);
    let lease_res = acquire_engine_lease(
        engine_name,
        &LeaseOptions {
            task_id: ctx.task_id.to_string(),
            cap: engine_caps.get(engine_name).copied(),
            ttl_ms: None,
            locks_dir: Some(ctx.state.locks_dir()),
        },
    );
    let has_other_engine = ctx
        .all_routes
        .iter()
        .any(|x| x.id != route.id && x.engine.as_deref().unwrap_or("commandcode") != engine_name);
    if !lease_res.is_acquired() && has_other_engine {
        cb_release_probe(route);
        cs.attempts.push(format!(
            "- {}: pominięto (silnik {engine_name} zajęty — engine lease)",
            route.id
        ));
        return None;
    }
    let _lease_guard = lease_res.into_guard();

    cs.progress_step += 1;
    let step = cs.progress_step;
    let total = cs.total_routes;
    emit_progress(
        ctx.progress_notifier,
        step,
        total,
        format!("START ACP {} ({engine_name})", route.id),
    );
    append_progress_safe(
        ctx.progress_path,
        &format!(
            "- [{}] START ACP {} ({engine_name} · {})",
            stamp(),
            route.id,
            route.model
        ),
        ctx.secrets,
    )
    .await;

    let started_at_ms = Utc::now().timestamp_millis();
    let span_id = new_span_id();
    cs.last = Some(RunTracker {
        route_id: route.id.clone(),
        engine: engine_name.to_string(),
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
        engine_name,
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
    let allow_progress_edit = ctx
        .args
        .get("allow_progress_edit")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut route_task = format!(
        "{}{}{}",
        ctx.base_task,
        handoff_note(cs.handoff.as_ref(), ctx.progress_path),
        progress_note(ctx.progress_path, allow_progress_edit)
    );
    if ctx.allow_edits && !route_task.contains(SAFETY_BOUNDARIES_PROMPT) {
        route_task.push_str(&format!("\n\n{SAFETY_BOUNDARIES_PROMPT}"));
    }

    let canonical_path = default_mcp_canonical_path();
    let mcp_servers = build_mcp_servers_for_profile(
        ctx.mcp_profile,
        &BuildMcpProfileOptions {
            memory_mode: ctx.memory_mode,
            effective_tier: ctx.effective_tier,
            engine_name,
            canonical_path: Some(&canonical_path),
            task_description: ctx
                .args
                .get("task_description")
                .and_then(Value::as_str)
                .unwrap_or(""),
            file_paths: ctx.file_paths,
            image_paths: ctx.image_paths,
            has_large_files: ctx.large_files,
            file_context_mode: ctx.file_context_mode.as_str(),
            advanced_servers: &[],
        },
    );
    let effective_mcp = if resolved.config.supports_mcp == Some(false) {
        Vec::new()
    } else {
        mcp_servers
    };
    if !effective_mcp.is_empty() {
        let names: Vec<&str> = effective_mcp.iter().map(|s| s.name.as_str()).collect();
        append_progress_safe(
            ctx.progress_path,
            &format!("  - mcp({}): {}", ctx.mcp_profile, names.join(", ")),
            ctx.secrets,
        )
        .await;
        if effective_mcp.iter().any(|s| s.name == "artcraft")
            && !route_task.contains(CREATIVE_MCP_HINT)
        {
            route_task.push_str(CREATIVE_MCP_HINT);
        }
        if effective_mcp.iter().any(|s| s.name == "fast") && !route_task.contains(FAST_MCP_HINT) {
            route_task.push_str(FAST_MCP_HINT);
        }
    }

    let permission_policy = resolve_permission_policy(ctx.cfg, Some(ctx.effective_tier));
    let want_keep_alive = ctx.allow_edits && ctx.bugbot_mode != "off";
    let on_progress = super::routing_prep::build_acp_progress_callback(
        route.id.clone(),
        step,
        total,
        ctx.progress_path.map(ToOwned::to_owned),
        ctx.secrets.to_vec(),
        ctx.checkpoint_every,
        ctx.progress_notifier.cloned(),
    );

    let acp_opts = RunAcpOptions {
        route: effective_route.clone(),
        acp_cfg: ctx.cfg.acp.clone(),
        engine_cfg: Some(resolved.config.clone()),
        task: route_task.clone(),
        cwd: ctx.effective_cwd.to_path_buf(),
        allow_edits: ctx.allow_edits,
        allow_protected: ctx.allow_protected,
        file_paths: ctx.file_paths.to_vec(),
        image_paths: ctx.image_paths.to_vec(),
        reasoning_effort: route_effort.to_string(),
        context_window: route_context.to_string(),
        stall_timeout_ms: ctx.stall_timeout_ms,
        on_progress: Some(on_progress),
        extra_secrets: ctx.secrets.to_vec(),
        mcp_servers: effective_mcp,
        permission_policy: Some(permission_policy),
        progress_path: ctx.progress_path.map(ToOwned::to_owned),
        file_context_mode: ctx.file_context_mode.as_str().to_string(),
        tier: ctx.effective_tier.to_string(),
        engine_name: engine_name.to_string(),
        cancel_token: Some(ctx.cancel_token.clone()),
        keep_alive: want_keep_alive,
        ..RunAcpOptions::default()
    };

    let mut outcome = run_acp(acp_opts.clone()).await;
    if !ctx.cancel_token.is_cancelled() && ctx.retry_on_rate_limit {
        if let AcpOutcome::Error(ref e) = outcome {
            if e.reason_type.as_deref() == Some("limit")
                && e.limit_kind.as_deref() == Some("rate_limit")
            {
                let backoff_ms = (2_000 * (1 + cs.failed_routes.len() as u64)).min(15_000);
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
                outcome = run_acp(acp_opts).await;
            }
        }
    }

    match outcome {
        AcpOutcome::NeedsDecision(nd) => {
            cb_release_probe(route);
            if let Some(ref mut l) = cs.last {
                l.status = "needs_decision".to_string();
            }
            lock_unpoisoned(&ctx.state.paused_meta).insert(
                nd.session_id.clone(),
                json!({
                    "routeId": route.id,
                    "engineName": engine_name,
                    "model": route.model,
                    "label": route.label.as_deref().unwrap_or(&route.id),
                    "family": route_family(route),
                    "cwd": ctx.effective_cwd.to_string_lossy(),
                    "allowEdits": ctx.allow_edits,
                    "allowProtected": ctx.allow_protected,
                    "bugbotMode": ctx.bugbot_mode,
                    "maxFixRounds": ctx.max_fix_rounds,
                    "memoryMode": ctx.memory_mode,
                    "confidentialOnly": ctx.confidential_only,
                    "intent": ctx.args.get("task_description").and_then(Value::as_str).unwrap_or("").chars().take(400).collect::<String>(),
                    "progressPath": ctx.progress_path.map(|p| p.to_string_lossy().into_owned()),
                    "effectiveTier": ctx.effective_tier,
                    "routeEffort": route_effort,
                    "routeContext": route_context,
                    "stallTimeoutMs": ctx.stall_timeout_ms,
                    "startedAt": started_at_ms,
                    "snapshotRef": ctx.snapshot_ref,
                    "traceId": ctx.trace_id,
                    "rootSpanId": ctx.root_span_id,
                    "callerTag": ctx.caller_tag,
                    "expiresAtMs": Utc::now().timestamp_millis() + PAUSED_META_TTL_MS,
                }),
            );
            append_progress_safe(
                ctx.progress_path,
                &format!(
                    "- [{}] PAUSED (needs_decision) {} — {}",
                    stamp(),
                    route.id,
                    nd.pause_reason
                ),
                ctx.secrets,
            )
            .await;
            Some(mcp_with_state(
                nd.message.clone(),
                json!({
                    "ok": false,
                    "needsDecision": true,
                    "sessionId": nd.session_id,
                    "text": nd.message,
                }),
                false,
            ))
        }
        AcpOutcome::Ok(ok_res) => {
            if let Some(ref mut l) = cs.last {
                l.status = "ok".to_string();
            }
            let fallbacks: Vec<RouteConfig> = ctx
                .all_routes
                .iter()
                .filter(|x| x.route_type == "acp" && x.id != route.id)
                .cloned()
                .collect();
            let pipeline_cwd = ctx.worktree.map_or(ctx.cwd, |wt| wt.worktree_dir.as_path());
            let snap_for_pipe = ctx
                .worktree
                .map(|wt| wt.base_ref.as_str())
                .or(ctx.snapshot_ref);

            let post = run_post_completion_pipeline(&PostPipelineOptions {
                cfg: ctx.cfg,
                cwd: pipeline_cwd,
                route,
                engine_cfg: Some(&resolved.config),
                engine_name,
                raw_text: &ok_res.text,
                allow_edits: ctx.allow_edits,
                allow_protected: ctx.allow_protected,
                bugbot_mode: ctx.bugbot_mode,
                max_fix_rounds: ctx.max_fix_rounds,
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
                fallback_acp_routes: &fallbacks,
                verify_command: ctx.args.get("verify_command").and_then(Value::as_str),
                live_session: ok_res.live_session.as_ref(),
                trace_id: Some(ctx.trace_id),
                parent_span_id: Some(&span_id),
                ledger_path: ctx.state.ledger_path_opt(),
            })
            .await;

            if let Some(ls) = ok_res.live_session {
                ls.close().await;
            }
            cb_release_probe(route);

            let dur = (Utc::now().timestamp_millis() - started_at_ms).max(0) as u64;
            record_usage_event(
                UsageEvent {
                    kind: Some("delegate".to_string()),
                    route_id: Some(route.id.clone()),
                    engine: Some(engine_name.to_string()),
                    model: Some(route.model.clone()),
                    family: Some(route_family(route)),
                    tier: Some(ctx.effective_tier.to_string()),
                    status: Some("ok".to_string()),
                    duration_ms: dur as f64,
                    input_tokens: if ok_res.usage_used > 0 {
                        ok_res.usage_used
                    } else {
                        estimate_tokens(&route_task)
                    },
                    output_tokens: estimate_tokens(&ok_res.text),
                    tokens_estimated: ok_res.usage_used == 0,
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

            let board_card = ctx.compact_board_card.then(|| {
                build_compact_board_card(&BoardCardParams {
                    route_id: &route.id,
                    family: &route_family(route),
                    caller_tag: ctx.caller_tag,
                    changed_files: &post.changed_files,
                    w1_passed: post.w1_passed,
                    w2_blocking_count: post.w2_blocking_count,
                    snapshot_ref: ctx.snapshot_ref,
                })
            });
            let hdr = format_header(&HeaderMeta {
                route: &effective_route,
                attempts: &cs.attempts,
                applied_effort: ok_res.applied_effort.as_deref(),
                applied_context_window: ok_res.applied_context_window.as_deref(),
                goal_timeout_ms: ctx.goal_timeout_ms,
                limit_kind: None,
                progress_path: ctx.progress_path,
                snapshot_ref: ctx.snapshot_ref,
            });
            let card_part = board_card
                .as_deref()
                .map(|c| format!("{c}\n\n"))
                .unwrap_or_default();
            let patch_block = if ctx.isolation_mode == "worktree_patch" {
                out_patch
                    .as_deref()
                    .map(|p| {
                        let preview: String = p.chars().take(24_000).collect();
                        format!("\n\n```diff\n{preview}\n```")
                    })
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let model_note = if !ok_res.model_applied {
                "\n\n(uwaga: nie potwierdzono przełączenia modelu ACP)"
            } else {
                ""
            };
            let budget_note = if route_family(route) == "gemini" {
                ctx.gemini_budget_warn_note
                    .map(|n| format!("\n\n{n}"))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let md_out = format!(
                "{hdr}{card_part}{}{worktree_note}{patch_block}{model_note}{budget_note}",
                post.text
            );
            let mut payload = json!({
                "ok": !apply_failed,
                "routeId": route.id,
                "engine": engine_name,
                "model": route.model,
                "family": route_family(route),
                "tier": ctx.effective_tier,
                "text": md_out,
                "changedFiles": post.changed_files,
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
            Some(format_delegate_response(
                ctx.response_format,
                md_out,
                payload,
                apply_failed,
            ))
        }
        AcpOutcome::Error(err) => {
            cb_release_probe(route);
            if err.fatal {
                cs.acp_broken_engines.insert(engine_name.to_string());
            }
            if err.limit_kind.as_deref() == Some("context_length") {
                cs.saw_context_overflow = true;
            }
            let r_type = err.reason_type.as_deref().unwrap_or("error");
            let dur = (Utc::now().timestamp_millis() - started_at_ms).max(0) as f64;
            record_usage_event(
                UsageEvent {
                    kind: Some("delegate".to_string()),
                    route_id: Some(route.id.clone()),
                    engine: Some(engine_name.to_string()),
                    model: Some(route.model.clone()),
                    family: Some(route_family(route)),
                    tier: Some(ctx.effective_tier.to_string()),
                    status: Some("error".to_string()),
                    duration_ms: dur,
                    reason_type: Some(r_type.to_string()),
                    limit_kind: err.limit_kind.clone(),
                    input_tokens: estimate_tokens(&route_task),
                    output_tokens: estimate_tokens(&err.partial_text),
                    tokens_estimated: true,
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
            let lk_suffix = err
                .limit_kind
                .as_deref()
                .map(|k| format!("/{k}"))
                .unwrap_or_default();
            cs.attempts.push(format!(
                "- {} [{r_type}{lk_suffix}]: {}",
                route.id, err.error
            ));
            if let Some(ref mut l) = cs.last {
                l.status = "error".to_string();
                l.error = Some(err.error.clone());
            }
            let gs = git_status_short(ctx.effective_cwd, 30).await;
            let last_out: String = {
                let chars = err.partial_text.chars().count();
                if chars > 1_500 {
                    err.partial_text.chars().skip(chars - 1_500).collect()
                } else {
                    err.partial_text.clone()
                }
            };
            record_failure_handoff(
                cs,
                FailureHandoff {
                    route,
                    reason_type: r_type,
                    error: &err.error,
                    limit_kind: err.limit_kind.as_deref(),
                    tools: err.tools,
                    last_output: &last_out,
                    git_status: gs,
                    secrets: ctx.secrets,
                },
            );
            append_progress_safe(
                ctx.progress_path,
                &format!(
                    "- [{}] FAILED {} ({r_type}{lk_suffix}: {})",
                    stamp(),
                    route.id,
                    err.error
                ),
                ctx.secrets,
            )
            .await;
            None
        }
    }
}
