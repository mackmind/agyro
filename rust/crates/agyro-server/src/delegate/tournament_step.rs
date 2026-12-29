//! Best-of-N Worktree Tournament runner step (`mode = "tournament"`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use agyro_acp::{acquire_engine_lease, run_acp, AcpOutcome, LeaseOptions, RunAcpOptions};
use agyro_context::{
    apply_patch_blocks, parse_patch_blocks, ApplyPatchOptions, REST_PATCH_INSTRUCTIONS,
};
use agyro_core::config::{CooldownInfo, RouteConfig};
use agyro_gate::{
    run_worktree_tournament, CandidateRunInput, CandidateRunOutput, TournamentOptions,
};
use agyro_rest::{call_rest, RestCallOptions};
use serde_json::{json, Value};

use crate::progress::{build_compact_board_card, BoardCardParams};
use crate::runtime_state::{engine_caps_from_config, resolve_permission_policy};

use super::{decide_file_for_patch, format_delegate_response, DelegateContext};

pub(super) async fn run_tournament_mode(
    ctx: &DelegateContext<'_>,
    routes: &[RouteConfig],
    cooldowns: &BTreeMap<String, CooldownInfo>,
) -> Value {
    let max_candidates = ctx
        .args
        .get("tournament_candidates")
        .and_then(Value::as_u64)
        .unwrap_or(2) as usize;
    let cfg_clone = ctx.cfg.clone();
    let task_owned = ctx.base_task.to_string();
    let secrets_owned = ctx.secrets.to_vec();
    let locks_dir = ctx.state.locks_dir();
    let task_id_owned = ctx.task_id.to_string();
    let eff_tier_owned = ctx.effective_tier.to_string();
    let file_ctx_mode = ctx.file_context_mode.as_str().to_string();
    let stall_ms = ctx.stall_timeout_ms;
    let cancel_tok = ctx.cancel_token.clone();
    let max_file_chars = ctx
        .cfg
        .rest
        .as_ref()
        .and_then(|r| r.max_file_chars)
        .unwrap_or(400_000);
    let reasoning_arg = ctx
        .args
        .get("reasoning_effort")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let context_arg = ctx
        .args
        .get("context_window")
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let progress_owned = ctx.progress_path.map(PathBuf::from);
    let engine_caps = engine_caps_from_config(ctx.cfg);

    let runner = Arc::new(move |input: CandidateRunInput| {
        let cfg_c = cfg_clone.clone();
        let task_c = task_owned.clone();
        let secrets_c = secrets_owned.clone();
        let locks_c = locks_dir.clone();
        let tid_c = task_id_owned.clone();
        let tier_c = eff_tier_owned.clone();
        let fcm_c = file_ctx_mode.clone();
        let cancel_c = cancel_tok.clone();
        let r_arg = reasoning_arg.clone();
        let c_arg = context_arg.clone();
        let prog_c = progress_owned.clone();
        let caps_c = engine_caps.clone();
        Box::pin(async move {
            if input.route.route_type == "acp" {
                let cap = caps_c.get(&input.engine_name).copied();
                let lease = acquire_engine_lease(
                    &input.engine_name,
                    &LeaseOptions {
                        task_id: format!("{tid_c}-t-{}", input.route.id),
                        cap,
                        ttl_ms: None,
                        locks_dir: Some(locks_c),
                    },
                );
                let _guard = lease.into_guard();
                let eff = r_arg
                    .as_deref()
                    .or_else(|| {
                        input
                            .route
                            .extra
                            .get("defaultEffort")
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("max")
                    .to_string();
                let ctx_win = c_arg
                    .as_deref()
                    .or_else(|| {
                        input
                            .route
                            .extra
                            .get("defaultContextWindow")
                            .and_then(Value::as_str)
                    })
                    .unwrap_or("max")
                    .to_string();
                let engine_cfg = input.engine_cfg.unwrap_or_else(|| cfg_c.acp.clone());
                let res = run_acp(RunAcpOptions {
                    route: input.route,
                    acp_cfg: cfg_c.acp.clone(),
                    engine_cfg: Some(engine_cfg),
                    task: task_c,
                    cwd: input.worktree_dir,
                    allow_edits: true,
                    allow_protected: input.allow_protected,
                    file_paths: input.file_paths,
                    image_paths: input.image_paths,
                    reasoning_effort: eff,
                    context_window: ctx_win,
                    stall_timeout_ms: stall_ms,
                    extra_secrets: secrets_c,
                    permission_policy: Some(resolve_permission_policy(&cfg_c, Some(&tier_c))),
                    progress_path: prog_c,
                    file_context_mode: fcm_c,
                    tier: tier_c,
                    engine_name: input.engine_name,
                    cancel_token: Some(cancel_c),
                    ..RunAcpOptions::default()
                })
                .await;
                return match res {
                    AcpOutcome::Ok(ok) => CandidateRunOutput {
                        ok: true,
                        text: ok.text,
                        error: None,
                    },
                    AcpOutcome::Error(err) => CandidateRunOutput {
                        ok: false,
                        text: String::new(),
                        error: Some(err.error),
                    },
                    AcpOutcome::NeedsDecision(nd) => CandidateRunOutput {
                        ok: false,
                        text: String::new(),
                        error: Some(nd.message),
                    },
                };
            }

            let mut rest_opts = RestCallOptions::new(
                input.route,
                format!("{task_c}\n\n{REST_PATCH_INSTRUCTIONS}"),
            );
            rest_opts.cwd = Some(input.worktree_dir.to_string_lossy().into_owned());
            rest_opts.file_paths = input.file_paths;
            rest_opts.image_paths = input.image_paths;
            rest_opts.reasoning_effort = r_arg.unwrap_or_else(|| "high".to_string());
            rest_opts.max_file_chars = max_file_chars;
            rest_opts.stall_timeout_ms = stall_ms;
            rest_opts.file_context_mode = fcm_c;
            rest_opts.tier = tier_c;
            rest_opts.cancel_token = Some(cancel_c);
            let rest_res = call_rest(rest_opts).await;
            if !rest_res.ok {
                return CandidateRunOutput {
                    ok: false,
                    text: String::new(),
                    error: rest_res.reason,
                };
            }
            let reply = rest_res.text.unwrap_or_default();
            let blocks = parse_patch_blocks(&reply);
            if blocks.is_empty() {
                return CandidateRunOutput {
                    ok: false,
                    text: String::new(),
                    error: Some("no SEARCH/REPLACE blocks returned".to_string()),
                };
            }
            let applied = apply_patch_blocks(&ApplyPatchOptions {
                blocks: &blocks,
                cwd: &input.worktree_dir,
                allow_protected: input.allow_protected,
                blocked_write_paths: &cfg_c.acp.blocked_write_paths,
                decide_file_fn: Some(&decide_file_for_patch),
            });
            CandidateRunOutput {
                ok: applied.ok,
                text: reply,
                error: (!applied.ok).then(|| {
                    let reasons: Vec<String> = applied
                        .failed_blocks
                        .iter()
                        .map(|b| b.reason.clone())
                        .collect();
                    format!("patch failed: {}", reasons.join("; "))
                }),
            }
        }) as agyro_gate::CandidateFuture
    });

    let mut t_opts = TournamentOptions::new(ctx.cfg, ctx.cwd, routes, runner);
    t_opts.max_candidates = max_candidates;
    t_opts.snapshot_ref = ctx.snapshot_ref;
    t_opts.task = ctx.base_task;
    t_opts.intent = ctx
        .args
        .get("task_description")
        .and_then(Value::as_str)
        .unwrap_or("");
    t_opts.file_paths = ctx.file_paths;
    t_opts.image_paths = ctx.image_paths;
    t_opts.allow_protected = ctx.allow_protected;
    t_opts.verify_command = ctx.args.get("verify_command").and_then(Value::as_str);
    t_opts.secret_values = ctx.secrets;
    t_opts.cooldowns = Some(cooldowns);
    t_opts.confidential_only = ctx.confidential_only;
    t_opts.apply_winner = ctx.isolation_mode != "worktree_patch";

    let t_res = run_worktree_tournament(t_opts).await;
    if t_res.ok {
        if let Some(w) = t_res.winner {
            let changed = w
                .gate
                .as_ref()
                .map(|g| g.changed_files.clone())
                .unwrap_or_default();
            let card = ctx.compact_board_card.then(|| {
                build_compact_board_card(&BoardCardParams {
                    route_id: &w.route.id,
                    family: &w.family,
                    caller_tag: ctx.caller_tag,
                    changed_files: &changed,
                    w1_passed: Some(true),
                    w2_blocking_count: Some(0),
                    snapshot_ref: ctx.snapshot_ref,
                })
            });
            let card_prefix = card
                .as_deref()
                .map(|c| format!("{c}\n\n"))
                .unwrap_or_default();
            let md_out = format!(
                "### Tournament Winner: {} (family: {})\n- Judge: {}\n- Applied: {}\n\n{card_prefix}{}",
                w.route.label.as_deref().unwrap_or(&w.route.id),
                w.family,
                t_res.judge_note,
                t_res.applied,
                w.text
            );
            let payload = json!({
                "ok": true,
                "routeId": w.route.id,
                "engine": w.route.engine.as_deref().unwrap_or(&w.route.route_type),
                "model": w.route.model,
                "family": w.family,
                "tier": ctx.effective_tier,
                "text": md_out,
                "changedFiles": changed,
                "w1Passed": true,
                "w2BlockingCount": 0,
                "snapshotRef": ctx.snapshot_ref,
                "patch": (ctx.isolation_mode == "worktree_patch").then_some(t_res.patch),
                "boardCard": card,
            });
            return format_delegate_response(ctx.response_format, md_out, payload, false);
        }
    }

    let reason = t_res
        .reason
        .unwrap_or_else(|| "tournament failed".to_string());
    let payload = json!({
        "ok": false,
        "routeId": "tournament",
        "engine": "tournament",
        "model": "multi",
        "family": "multi",
        "tier": ctx.effective_tier,
        "text": reason,
        "changedFiles": [],
        "w1Passed": false,
        "w2BlockingCount": Value::Null,
        "snapshotRef": ctx.snapshot_ref,
        "patch": Value::Null,
        "boardCard": Value::Null,
    });
    format_delegate_response(
        ctx.response_format,
        format!("Tournament nie powiódł się: {reason}"),
        payload,
        true,
    )
}
