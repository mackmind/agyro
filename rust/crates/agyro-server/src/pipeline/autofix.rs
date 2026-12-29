//! Auto-fix round runner for Bugbot W1/W2 (live ACP reuse, REST Fast-Apply, fallback ACP).

use std::path::{Path, PathBuf};
use std::time::Instant;

use agyro_acp::{cancel_paused_session, run_acp, AcpOutcome, RunAcpOptions};
use agyro_context::{
    apply_patch_blocks, parse_patch_blocks, ApplyPatchOptions, REST_PATCH_INSTRUCTIONS,
};
use agyro_core::config::{resolve_acp_engine, route_family, AcpConfig, RouteConfig};
use agyro_core::safety::decide_file_tool;
use agyro_core::usage::{estimate_tokens, record_usage_event, RecordUsageOptions, UsageEvent};
use agyro_gate::{run_verify_command, VerifyCommandOptions};
use agyro_rest::{call_rest, RestCallOptions};

use crate::progress::{append_progress_safe, stamp};

use super::PostPipelineOptions;

pub(super) struct FixContext<'a> {
    pub p: &'a PostPipelineOptions<'a>,
    pub permission_policy: &'a str,
    pub changed_files: &'a [String],
}

fn decide_file_for_patch(target: &str) -> Result<(), String> {
    match decide_file_tool("write", target) {
        agyro_core::safety::SafetyDecision::Allow => Ok(()),
        agyro_core::safety::SafetyDecision::Deny { reason } => Err(reason),
        agyro_core::safety::SafetyDecision::ForceAsk { reason } => Err(reason),
    }
}

pub(super) async fn run_fix_on_route(ctx: &FixContext<'_>, fix_prompt: &str) -> bool {
    let p = ctx.p;
    let rec_opts = RecordUsageOptions {
        ledger_path: p.ledger_path,
        skip_cooldown: false,
        now_ms: None,
    };

    // 1. Reuse live keep-alive ACP session first (warm prefix cache + loaded MCP/AST).
    if let Some(session) = p.live_session {
        let t0 = Instant::now();
        let reused = session
            .prompt_follow_up(fix_prompt, p.stall_timeout_ms)
            .await;
        let (ok, out_text, needs_pause_sid) = match reused {
            AcpOutcome::Ok(ok_res) => (true, ok_res.text, None),
            AcpOutcome::NeedsDecision(nd) => (false, String::new(), Some(nd.session_id)),
            AcpOutcome::Error(_) => (false, String::new(), None),
        };
        record_usage_event(
            UsageEvent {
                kind: Some("fix_loop".to_string()),
                route_id: Some(p.route.id.clone()),
                engine: Some(p.engine_name.to_string()),
                model: Some(p.route.model.clone()),
                family: Some(route_family(p.route)),
                tier: Some(p.effective_tier.to_string()),
                status: Some(if ok { "ok" } else { "error" }.to_string()),
                duration_ms: t0.elapsed().as_millis() as f64,
                input_tokens: estimate_tokens(fix_prompt),
                output_tokens: estimate_tokens(&out_text),
                tokens_estimated: true,
                saved_agy_turn: true,
                trace_id: p.trace_id.map(ToString::to_string),
                span_id: Some(agyro_core::otel::new_span_id()),
                parent_span_id: p.parent_span_id.map(ToString::to_string),
                ..UsageEvent::default()
            },
            &rec_opts,
        );
        if let Some(sid) = needs_pause_sid {
            cancel_paused_session(&sid);
            session.close().await;
        }
        if ok {
            return true;
        }
    }

    // 2. REST Fast-Apply 1-shot fix round when engine_cfg is None.
    if p.engine_cfg.is_none() && p.engine_name == "rest" {
        let t0 = Instant::now();
        let mut call_opts = RestCallOptions::new(
            p.route.clone(),
            format!("{fix_prompt}\n\n{REST_PATCH_INSTRUCTIONS}"),
        );
        call_opts.cwd = Some(p.cwd.to_string_lossy().into_owned());
        call_opts.file_paths = ctx.changed_files.iter().take(10).cloned().collect();
        call_opts.reasoning_effort = "high".to_string();
        call_opts.max_file_chars = 120_000;
        let rr = call_rest(call_opts).await;
        if rr.ok {
            let reply = rr.text.unwrap_or_default();
            let blocks = parse_patch_blocks(&reply);
            if !blocks.is_empty() {
                let applied = apply_patch_blocks(&ApplyPatchOptions {
                    blocks: &blocks,
                    cwd: p.cwd,
                    allow_protected: p.allow_protected,
                    blocked_write_paths: &p.cfg.acp.blocked_write_paths,
                    decide_file_fn: Some(&decide_file_for_patch),
                });
                let (in_tok, out_tok, est) = match rr.usage {
                    Some(u) => (u.prompt_tokens, u.completion_tokens, false),
                    None => (estimate_tokens(fix_prompt), estimate_tokens(&reply), true),
                };
                record_usage_event(
                    UsageEvent {
                        kind: Some("fix_loop".to_string()),
                        route_id: Some(p.route.id.clone()),
                        engine: Some("rest".to_string()),
                        model: Some(p.route.model.clone()),
                        family: Some(route_family(p.route)),
                        tier: Some(p.effective_tier.to_string()),
                        status: Some(if applied.ok { "ok" } else { "error" }.to_string()),
                        duration_ms: t0.elapsed().as_millis() as f64,
                        input_tokens: in_tok,
                        output_tokens: out_tok,
                        tokens_estimated: est,
                        saved_agy_turn: true,
                        trace_id: p.trace_id.map(ToString::to_string),
                        span_id: Some(agyro_core::otel::new_span_id()),
                        parent_span_id: p.parent_span_id.map(ToString::to_string),
                        ..UsageEvent::default()
                    },
                    &rec_opts,
                );
                if applied.ok {
                    return true;
                }
            }
        }
        return false;
    }

    // 3. Fallback fresh ACP session on primary route or first fallback ACP route.
    let mut candidates: Vec<(RouteConfig, AcpConfig, String)> = Vec::new();
    if let Some(ecfg) = p.engine_cfg {
        candidates.push((p.route.clone(), ecfg.clone(), p.engine_name.to_string()));
    }
    for fb in p.fallback_acp_routes.iter().take(1) {
        let fb_eng = fb.engine.as_deref().unwrap_or("commandcode");
        let resolved = resolve_acp_engine(p.cfg, fb_eng);
        let script_ok = resolved
            .config
            .cli_script
            .as_deref()
            .is_some_and(|s| Path::new(s).exists());
        if script_ok {
            candidates.push((fb.clone(), resolved.config, fb_eng.to_string()));
        }
    }

    for (cand_route, cand_cfg, cand_eng) in candidates {
        let t0 = Instant::now();
        let outcome = run_acp(RunAcpOptions {
            route: cand_route.clone(),
            acp_cfg: p.cfg.acp.clone(),
            engine_cfg: Some(cand_cfg),
            task: fix_prompt.to_string(),
            cwd: p.cwd.to_path_buf(),
            allow_edits: true,
            allow_protected: p.allow_protected,
            file_paths: ctx.changed_files.iter().take(15).cloned().collect(),
            reasoning_effort: p.route_effort.to_string(),
            context_window: p.route_context.to_string(),
            stall_timeout_ms: p.stall_timeout_ms,
            extra_secrets: p.secrets.to_vec(),
            permission_policy: Some(ctx.permission_policy.to_string()),
            progress_path: p.progress_path.map(PathBuf::from),
            engine_name: cand_eng.clone(),
            ..RunAcpOptions::default()
        })
        .await;
        let (ok, out_text) = match outcome {
            AcpOutcome::NeedsDecision(nd) => {
                cancel_paused_session(&nd.session_id);
                append_progress_safe(
                    p.progress_path,
                    &format!(
                        "- [{}] BUGBOT auto-fix paused for permission on {} (cancelled)",
                        stamp(),
                        cand_route.id
                    ),
                    p.secrets,
                )
                .await;
                continue;
            }
            AcpOutcome::Ok(ok_res) => (true, ok_res.text),
            AcpOutcome::Error(_) => (false, String::new()),
        };
        record_usage_event(
            UsageEvent {
                kind: Some("fix_loop".to_string()),
                route_id: Some(cand_route.id.clone()),
                engine: Some(cand_eng),
                model: Some(cand_route.model.clone()),
                family: Some(route_family(&cand_route)),
                tier: Some(p.effective_tier.to_string()),
                status: Some(if ok { "ok" } else { "error" }.to_string()),
                duration_ms: t0.elapsed().as_millis() as f64,
                input_tokens: estimate_tokens(fix_prompt),
                output_tokens: estimate_tokens(&out_text),
                tokens_estimated: true,
                saved_agy_turn: true,
                trace_id: p.trace_id.map(ToString::to_string),
                span_id: Some(agyro_core::otel::new_span_id()),
                parent_span_id: p.parent_span_id.map(ToString::to_string),
                ..UsageEvent::default()
            },
            &rec_opts,
        );
        if ok {
            return true;
        }
    }
    false
}

pub(super) async fn maybe_run_verify(verify_command: Option<&str>, cwd: &Path) -> (bool, String) {
    let Some(cmd) = verify_command.filter(|s| !s.trim().is_empty()) else {
        return (true, String::new());
    };
    let vr = run_verify_command(
        cmd,
        &VerifyCommandOptions {
            cwd: cwd.to_path_buf(),
            ..VerifyCommandOptions::default()
        },
    )
    .await;
    if !vr.allowed {
        let note = format!(
            "\n> [verify_command] Pominięto (spoza allowlisty: {}): `{cmd}`",
            vr.reason.as_deref().unwrap_or("blocked")
        );
        return (true, note);
    }
    if vr.ok {
        return (
            true,
            format!(
                "\n- **verify_command** [✅ PASS]: `{cmd}` ({} ms)",
                vr.duration_ms
            ),
        );
    }
    let body = if !vr.stderr.is_empty() {
        vr.stderr
    } else {
        vr.stdout
    };
    let clipped: String = body.chars().take(1_500).collect();
    let code = vr
        .exit_code
        .map_or_else(|| "?".to_string(), |c| c.to_string());
    (
        false,
        format!("\n- **verify_command** [❌ FAIL]: `{cmd}` (exit {code})\n{clipped}"),
    )
}
