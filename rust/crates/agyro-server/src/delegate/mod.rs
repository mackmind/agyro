//! Core `delegate_smart_task` orchestrator:
//! - Return-and-Resume continuation (`resume_step`)
//! - Protected-path validation, complexity classification, cooldown/CB/balance/bandit routing (`routing_prep`)
//! - Gemini Tier 1 monthly budget guard, `mnemon` recall, 0-token pre-edit snapshot
//! - Best-of-N Worktree Tournament (`tournament_step`) & isolated git worktree mode
//! - Cascade dispatch over ACP (`acp_step`) and REST (`rest_step`) with `rollback_on_fail`.

mod acp_step;
mod rest_step;
mod resume_step;
mod routing_prep;
mod tournament_step;
mod types;

use std::collections::HashSet;
use std::path::PathBuf;

use agyro_context::{has_large_context_files, normalize_context_mode, ContextMode};
use agyro_core::classifier::{classify_task_complexity, ClassifyOptions};
use agyro_core::config::{is_image_path, is_protected_path, route_family, RouteConfig};
use agyro_core::mcp_profiles::MCP_PROFILES;
use agyro_core::otel::{new_span_id, new_trace_id};
use agyro_gate::{
    create_isolated_worktree, create_pre_edit_snapshot, recall_shared_memory,
    remove_isolated_worktree, rollback_from_snapshot, RecallOptions, MEMORY_CAPTURE_INSTRUCTIONS,
};
use chrono::Utc;
use serde_json::Value;

use crate::assets::DECISION_MARKER;
use crate::progress::{
    append_progress_safe, apply_goal_mode, init_progress_log_async, slugify, stamp,
};
use crate::runtime_state::{
    fetch_balances_non_blocking, lock_unpoisoned, RecentRunView, ServerRuntimeState,
};
use crate::schemas::mcp_text;

use routing_prep::{prepare_routes, RoutePrepInput};
pub(crate) use types::{
    cb_acquire_probe, cb_release_probe, decide_file_for_patch, emit_progress,
    format_delegate_response, record_failure_handoff, register_active, CascadeState,
    DelegateContext, FailureHandoff, RunTracker,
};
pub use types::{DelegateOptions, ProgressNotifier};

/// Full `delegate_smart_task` MCP tool implementation.
pub async fn delegate_smart_task(
    state: &ServerRuntimeState,
    args: &Value,
    opts: DelegateOptions,
) -> Value {
    let cfg = match state.load_cfg_async().await {
        Ok(c) => c,
        Err(err) => return mcp_text(format!("Błąd odczytu konfiguracji: {err}"), true),
    };
    let cancel_token = opts.cancel_token.unwrap_or_default();
    let trace_id = new_trace_id();
    let root_span_id = new_span_id();

    if args
        .get("resume_session_id")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        return resume_step::handle_resume(state, &cfg, args, &trace_id, &root_span_id).await;
    }

    let task_desc = args
        .get("task_description")
        .and_then(Value::as_str)
        .unwrap_or("");
    if task_desc.trim().is_empty() {
        return mcp_text("Brak task_description.", true);
    }

    let cwd_base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let cwd_raw = args
        .get("working_directory")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| cwd_base.clone());
    let cwd = if cwd_raw.is_absolute() {
        cwd_raw
    } else {
        cwd_base.join(cwd_raw)
    };
    if !tokio::fs::try_exists(&cwd).await.unwrap_or(false) {
        return mcp_text(
            format!("working_directory nie istnieje: {}", cwd.to_string_lossy()),
            true,
        );
    }

    let allow_edits = args
        .get("allow_edits")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let allow_protected = args
        .get("allow_protected_paths")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if allow_edits && !allow_protected && is_protected_path(&cwd, &cfg.acp.blocked_write_paths) {
        return mcp_text(
            format!(
                "{DECISION_MARKER}: Ścieżka robocza należy do chronionego katalogu ({}). Potwierdź wyraźnie z użytkownikiem i przekaż allow_protected_paths=true lub użyj allow_edits=false.",
                cwd.to_string_lossy()
            ),
            false,
        );
    }

    let raw_files: Vec<String> = args
        .get("file_paths")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let file_paths: Vec<String> = raw_files
        .iter()
        .filter(|p| !is_image_path(p))
        .cloned()
        .collect();
    let mut image_paths: Vec<String> = args
        .get("image_paths")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    image_paths.extend(raw_files.into_iter().filter(|p| is_image_path(p)));

    let goal_mode = args
        .get("goal_mode")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let rest_apply_edits = args
        .get("rest_apply_edits")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let caller_tag: Option<String> = args
        .get("caller_tag")
        .and_then(Value::as_str)
        .map(|s| s.trim().chars().take(48).collect::<String>())
        .filter(|s| !s.is_empty());
    let response_format = if args.get("response_format").and_then(Value::as_str) == Some("json") {
        "json"
    } else {
        "markdown"
    };
    let compact_board_card = args
        .get("compact_board_card")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let requested_tier = args
        .get("tier")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(if image_paths.is_empty() {
            "auto"
        } else {
            "multimodal"
        });

    let classification = if requested_tier == "auto" && image_paths.is_empty() {
        let task_c = task_desc.to_string();
        let files_c = file_paths.clone();
        let cwd_c = cwd.clone();
        tokio::task::spawn_blocking(move || {
            classify_task_complexity(&ClassifyOptions {
                task_description: &task_c,
                file_paths: &files_c,
                image_paths: &[],
                cwd: Some(&cwd_c),
                allow_edits,
                goal_mode,
            })
        })
        .await
        .ok()
    } else {
        None
    };
    let effective_tier = if requested_tier == "auto" {
        classification
            .as_ref()
            .map(|c| c.suggested_tier.as_str())
            .unwrap_or("auto")
    } else {
        requested_tier
    };

    let mode_arg = args
        .get("mode")
        .and_then(Value::as_str)
        .unwrap_or("auto")
        .to_string();
    let strict_model = args
        .get("strict_model")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let strict_tier = args
        .get("strict_tier")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let confidential_only = args
        .get("confidential_only")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let external_balances = fetch_balances_non_blocking(600).await;

    let prep = match prepare_routes(RoutePrepInput {
        cfg: cfg.clone(),
        ledger_opt: state.ledger_path.clone(),
        locks_dir: state.locks_dir(),
        file_paths: file_paths.clone(),
        external_balances,
        pref_model: args
            .get("preferred_model")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        mode_arg: mode_arg.clone(),
        strict_model,
        strict_tier,
        confidential_only,
        eff_tier: effective_tier.to_string(),
        has_images: !image_paths.is_empty(),
        allow_acp_edits: allow_edits && !rest_apply_edits,
    })
    .await
    {
        Ok(p) => p,
        Err(err) => return mcp_text(format!("Błąd przygotowania tras: {err}"), true),
    };
    if prep.routes.is_empty() {
        return mcp_text("Brak pasujących, włączonych tras w models.json.", true);
    }
    let mut routes = prep.routes;
    let secrets = prep.secrets;
    state.register_known_secrets(&secrets);

    let mut budget_skipped_note: Option<String> = None;
    if let Some(ref gb) = prep.gemini_budget {
        if gb.blocked && !strict_model {
            let kept: Vec<RouteConfig> = routes
                .iter()
                .filter(|r| route_family(r) != "gemini")
                .cloned()
                .collect();
            if !kept.is_empty() && kept.len() != routes.len() {
                budget_skipped_note = Some(format!(
                    "- [budget] pominięto trasy Gemini Tier 1: przekroczono miękki limit ${:.2}/${:.2} (~{:.1} zł)",
                    gb.spent_usd, gb.limit_usd, gb.spent_pln
                ));
                routes = kept;
            }
        }
    }
    let gemini_budget_warn = prep.gemini_budget.as_ref().and_then(|gb| {
        (gb.warn && !gb.blocked).then(|| {
            format!(
                "⚠️ Budżet Gemini Tier 1: ${:.2}/${:.2} ({:.1}%) — zbliża się miękka blokada.",
                gb.spent_usd, gb.limit_usd, gb.pct
            )
        })
    });
    let skipped_by_cd: Vec<String> = prep
        .routes_without_cd
        .iter()
        .filter(|r| prep.cooldowns.contains_key(&r.id) && !routes.iter().any(|x| x.id == r.id))
        .map(|r| {
            let kind = prep
                .cooldowns
                .get(&r.id)
                .map_or("cooldown", |c| c.kind.as_str());
            format!("{}({kind})", r.id)
        })
        .collect();

    let goal_timeout_ms =
        goal_mode.then(
            || match args.get("goal_timeout_ms").and_then(Value::as_u64) {
                Some(0) => 0,
                Some(v) => v,
                None => 1_800_000,
            },
        );
    let memory_mode = args
        .get("memory_mode")
        .and_then(Value::as_str)
        .unwrap_or("read_auto");
    let mcp_profile = args
        .get("mcp_profile")
        .and_then(Value::as_str)
        .filter(|p| MCP_PROFILES.contains(p))
        .unwrap_or("auto");
    let cfg_default_fcm = cfg
        .rest
        .as_ref()
        .and_then(|r| r.extra.get("defaultFileContextMode"))
        .and_then(Value::as_str);
    let file_context_mode = normalize_context_mode(
        args.get("file_context_mode")
            .and_then(Value::as_str)
            .or(cfg_default_fcm),
        ContextMode::Auto,
    );
    let large_files = {
        let (fp, cwd_c) = (file_paths.clone(), cwd.clone());
        tokio::task::spawn_blocking(move || has_large_context_files(&fp, &cwd_c, 6, 80_000))
            .await
            .unwrap_or(false)
    };
    let bugbot_mode = args
        .get("bugbot_mode")
        .and_then(Value::as_str)
        .unwrap_or(if allow_edits { "auto" } else { "off" });
    let max_fix_rounds = args
        .get("max_fix_rounds")
        .and_then(Value::as_u64)
        .map_or(2, |n| (n as usize).min(3));

    let mem_context = if memory_mode != "off" {
        let rec = recall_shared_memory(&RecallOptions {
            cwd: cwd.clone(),
            task_description: task_desc.to_string(),
            ..RecallOptions::default()
        })
        .await;
        if rec.ok {
            rec.block
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    let acceptance_note = args
        .get("acceptance_criteria")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("\n\nKryteria akceptacji:\n{}", s.trim()))
        .unwrap_or_default();
    let capture_note = if memory_mode == "read_auto" {
        MEMORY_CAPTURE_INSTRUCTIONS
    } else {
        ""
    };
    let base_task = format!(
        "{}{acceptance_note}{mem_context}{capture_note}",
        apply_goal_mode(task_desc, goal_mode)
    );
    let task_preview: String = task_desc.chars().take(90).collect();
    let task_id = opts
        .external_task_id
        .unwrap_or_else(|| format!("run-{}-{}", state.next_seq(), Utc::now().timestamp_millis()));
    let stall_timeout_ms = match args.get("stall_timeout_ms").and_then(Value::as_u64) {
        Some(0) => 0,
        Some(v) => v,
        None => 90_000,
    };
    let checkpoint_every = match args.get("checkpoint_every_chars").and_then(Value::as_u64) {
        Some(0) => 0,
        Some(v) => v as usize,
        None => 2_000,
    };
    let retry_on_rate_limit = args
        .get("handoff_retry_limit")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let progress_path = if args.get("save_progress").and_then(Value::as_bool) == Some(false) {
        None
    } else {
        init_progress_log_async(
            state.runs_dir.clone(),
            cwd.clone(),
            task_desc.to_string(),
            args.get("progress_file")
                .and_then(Value::as_str)
                .map(ToString::to_string),
            cfg.clone(),
            secrets.clone(),
            allow_protected,
        )
        .await
    };

    let isolation_mode = match args.get("isolation").and_then(Value::as_str) {
        Some("worktree_patch") => "worktree_patch",
        Some("worktree") => "worktree",
        _ => "none",
    };
    let has_edit_route = routes.iter().any(|r| r.route_type == "acp") || rest_apply_edits;
    let snapshot_ref = if allow_edits
        && args.get("pre_snapshot").and_then(Value::as_bool) != Some(false)
        && has_edit_route
    {
        let snap = create_pre_edit_snapshot(&cwd, &slugify(task_desc, 32)).await;
        if let Some(ref s) = snap {
            append_progress_safe(
                progress_path.as_deref(),
                &format!("- [{}] SNAPSHOT {s} (pre-edit, 0 tokenów)", stamp()),
                &secrets,
            )
            .await;
        }
        snap
    } else {
        None
    };

    let worktree_info =
        if mode_arg != "tournament" && allow_edits && isolation_mode != "none" && has_edit_route {
            match create_isolated_worktree(
                &cwd,
                &slugify(task_desc, 32),
                snapshot_ref.as_deref().unwrap_or("HEAD"),
            )
            .await
            {
                Ok(wt) => {
                    append_progress_safe(
                        progress_path.as_deref(),
                        &format!(
                            "- [{}] WORKTREE {} (isolated, mode={isolation_mode})",
                            stamp(),
                            wt.worktree_dir.to_string_lossy()
                        ),
                        &secrets,
                    )
                    .await;
                    Some(wt)
                }
                Err(_) => None,
            }
        } else {
            None
        };
    let effective_cwd = worktree_info
        .as_ref()
        .map_or(cwd.as_path(), |wt| wt.worktree_dir.as_path());

    let ctx = DelegateContext {
        state,
        cfg: &cfg,
        args,
        task_id: &task_id,
        caller_tag: caller_tag.as_deref(),
        task_preview: &task_preview,
        base_task: &base_task,
        cwd: &cwd,
        effective_cwd,
        worktree: worktree_info.as_ref(),
        isolation_mode,
        snapshot_ref: snapshot_ref.as_deref(),
        file_paths: &file_paths,
        image_paths: &image_paths,
        allow_edits,
        allow_protected,
        goal_mode,
        goal_timeout_ms,
        memory_mode,
        mcp_profile,
        file_context_mode,
        large_files,
        bugbot_mode,
        max_fix_rounds,
        effective_tier,
        confidential_only,
        response_format,
        compact_board_card,
        stall_timeout_ms,
        checkpoint_every,
        retry_on_rate_limit,
        progress_path: progress_path.as_deref(),
        secrets: &secrets,
        gemini_budget_warn_note: gemini_budget_warn.as_deref(),
        trace_id: &trace_id,
        root_span_id: &root_span_id,
        cancel_token: &cancel_token,
        progress_notifier: opts.progress_notifier.as_ref(),
        all_routes: &routes,
    };

    if mode_arg == "tournament" && allow_edits {
        return tournament_step::run_tournament_mode(&ctx, &routes, &prep.cooldowns).await;
    }

    let mut cs = CascadeState {
        attempts: Vec::new(),
        failed_routes: Vec::new(),
        handoff: None,
        acp_broken_engines: HashSet::new(),
        saw_context_overflow: false,
        progress_step: 0,
        total_routes: routes.len() as u64,
        last: None,
    };
    if requested_tier == "auto" {
        if let Some(ref c) = classification {
            cs.attempts.push(format!(
                "- [classifier] tier=auto -> {effective_tier} ({})",
                c.reasons.join(", ")
            ));
        }
    }
    if let Some(note) = budget_skipped_note {
        cs.attempts.push(note);
    }
    if !skipped_by_cd.is_empty() {
        cs.attempts.push(format!(
            "- [cooldown] pominięto: {}",
            skipped_by_cd.join(", ")
        ));
    }

    let mut result_opt: Option<Value> = None;
    for route in &routes {
        if cancel_token.is_cancelled() {
            cs.attempts
                .push("- [cancelled] żądanie anulowane przez klienta MCP".to_string());
            break;
        }
        if !strict_model && !cb_acquire_probe(route) {
            cs.attempts
                .push(format!("- {}: pominięto (CB probe in flight)", route.id));
            continue;
        }
        let step_out = if route.route_type == "acp" {
            acp_step::run_acp_route_step(&ctx, &mut cs, route).await
        } else if route.route_type == "openai_chat" {
            rest_step::run_rest_route_step(&ctx, &mut cs, route).await
        } else {
            cb_release_probe(route);
            cs.attempts
                .push(format!("- {}: nieznany typ {}", route.id, route.route_type));
            None
        };
        if let Some(res) = step_out {
            result_opt = Some(res);
            break;
        }
    }

    let final_res = if let Some(res) = result_opt {
        res
    } else {
        if args.get("rollback_on_fail").and_then(Value::as_bool) == Some(true) {
            if let (Some(snap), None) = (snapshot_ref.as_deref(), worktree_info.as_ref()) {
                let rb = rollback_from_snapshot(&cwd, snap).await;
                append_progress_safe(
                    progress_path.as_deref(),
                    &format!(
                        "- [{}] ROLLBACK {snap}: {}",
                        stamp(),
                        if rb.ok { "OK" } else { rb.reason.as_str() }
                    ),
                    &secrets,
                )
                .await;
            }
        }
        let prog_line = progress_path
            .as_ref()
            .map(|p| format!("\n\nPlik postępu: {}", p.to_string_lossy()))
            .unwrap_or_default();
        mcp_text(
            format!(
                "Wszystkie trasy zawiodły:\n{}{prog_line}\n\nUżyj natywnego subagenta fast-scout (flash) lub kontynuuj bezpośrednio w Antigravity.",
                cs.attempts.join("\n")
            ),
            true,
        )
    };

    if let Some(ref wt) = worktree_info {
        remove_isolated_worktree(&cwd, wt).await;
    }
    lock_unpoisoned(&state.active_tasks).shift_remove(&task_id);
    if let Some(last) = cs.last {
        let finished_ms = Utc::now().timestamp_millis();
        state.push_recent_run(RecentRunView {
            id: task_id,
            route_id: last.route_id,
            engine: last.engine,
            model: last.model,
            label: last.label,
            status: if last.status == "running" {
                "error".to_string()
            } else {
                last.status
            },
            started_at: chrono::DateTime::from_timestamp_millis(last.started_at_ms)
                .map_or_else(stamp, |dt| {
                    dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
                }),
            finished_at: stamp(),
            duration_ms: (finished_ms - last.started_at_ms).max(0) as u64,
            caller_tag,
            error: last.error,
        });
    }
    final_res
}
