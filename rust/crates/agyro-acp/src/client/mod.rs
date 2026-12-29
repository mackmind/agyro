//! Full ACP JSON-RPC 2.0 client public entrypoint, `LiveAcpSession`, and module re-exports.

mod actor;
mod handshake;
pub mod permissions;
mod probe;
pub mod registry;
pub mod types;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use agyro_core::config::{build_sanitized_env, AcpConfig};
use agyro_core::redact::collect_secret_values;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::shims::{spawn_acp_transport, SpawnTransportParams};

use actor::SessionActor;
use registry::SessionCmd;

pub use permissions::{
    command_references_blocked_path, evaluate_permission_request, format_permission,
    format_question, is_sensitive_read_path, is_session_progress_path, map_reply,
    normalize_permission_policy, normalize_safety_params, tool_paths, PermissionContext,
    PermissionVerdict, DECISION_MARKER, PERMISSION_POLICIES,
};
pub use probe::probe_acp_handshake;
pub use registry::{
    cancel_paused_session, global_session_manager, paused_sessions_count, resume_acp_session,
    resume_acp_session_with_timeout, shutdown_all_sessions, AcpSessionManager,
};
pub use types::{
    effort_candidates, pick_mode, AcpError, AcpNeedsDecision, AcpOk, AcpOutcome, AcpProgressEvent,
    HandshakeProbeResult, ProgressCallback, RunAcpOptions, DEFAULT_ACP_TIMEOUT_MS,
    DEFAULT_KEEP_ALIVE_IDLE_MS, DEFAULT_MONITOR_INTERVAL_MS, DEFAULT_SESSION_TTL_MS, EFFORT_LADDER,
    LIMIT_ECHO_MAX_CHARS, LIMIT_ECHO_TAIL_CHARS,
};

/// Handle to an open `keep_alive` ACP session allowing multi-turn follow-up prompts.
#[derive(Clone)]
pub struct LiveAcpSession {
    pub session_id: String,
    pub(crate) cmd_tx: mpsc::UnboundedSender<SessionCmd>,
}

impl LiveAcpSession {
    /// Send a follow-up prompt reusing the existing ACP session and child process.
    pub async fn prompt_follow_up(&self, prompt: &str, stall_timeout_ms: u64) -> AcpOutcome {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .cmd_tx
            .send(SessionCmd::FollowUp {
                prompt: prompt.to_string(),
                timeout_ms: 180_000,
                stall_timeout_ms,
                reply_tx,
            })
            .is_err()
        {
            return AcpOutcome::Error(AcpError {
                error: "ACP live session is no longer active".to_string(),
                ..Default::default()
            });
        }
        reply_rx.await.unwrap_or_else(|_| {
            AcpOutcome::Error(AcpError {
                error: "ACP live session closed during follow-up".to_string(),
                ..Default::default()
            })
        })
    }

    /// Gracefully cancel and close the underlying ACP session and process tree.
    pub async fn close(&self) {
        let _sent = self.cmd_tx.send(SessionCmd::Close { graceful: true });
    }
}

fn collect_session_secrets(
    engine: &AcpConfig,
    base_acp: &AcpConfig,
    extra: &[String],
) -> Vec<String> {
    let mut env_names: Vec<String> = Vec::new();
    env_names.extend(engine.pass_env_map.values().cloned());
    env_names.extend(base_acp.pass_env_map.values().cloned());
    let mut out = collect_secret_values(&env_names);
    for s in extra {
        if s.chars().count() >= 8 && !out.iter().any(|x| x == s) {
            out.push(s.clone());
        }
    }
    out
}

fn effective_policy(req_policy: Option<&str>, engine: &AcpConfig, base_acp: &AcpConfig) -> String {
    let raw = match req_policy {
        Some(p) if !p.is_empty() && p != "inherit" => Some(p),
        _ => match engine.permission_policy.as_deref() {
            Some(p) if !p.is_empty() && p != "inherit" => Some(p),
            _ => base_acp.permission_policy.as_deref(),
        },
    };
    normalize_permission_policy(raw).to_string()
}

/// Run an ACP task using the global [`AcpSessionManager`].
pub async fn run_acp(opts: RunAcpOptions) -> AcpOutcome {
    run_acp_with_manager(opts, global_session_manager().clone()).await
}

/// Run an ACP task registered in an explicit [`AcpSessionManager`] (useful for isolated tests).
pub async fn run_acp_with_manager(opts: RunAcpOptions, mgr: Arc<AcpSessionManager>) -> AcpOutcome {
    if opts
        .cancel_token
        .as_ref()
        .is_some_and(CancellationToken::is_cancelled)
    {
        return AcpOutcome::Error(AcpError {
            reason_type: Some("cancelled".to_string()),
            error: "cancelled by caller".to_string(),
            ..Default::default()
        });
    }

    let engine = opts
        .engine_cfg
        .clone()
        .unwrap_or_else(|| opts.acp_cfg.clone());
    let node_path = engine
        .node_path
        .as_deref()
        .or(opts.acp_cfg.node_path.as_deref())
        .unwrap_or("node")
        .to_string();
    let cli_script = engine
        .cli_script
        .as_deref()
        .or(opts.acp_cfg.cli_script.as_deref())
        .unwrap_or("")
        .to_string();
    if cli_script.is_empty() {
        return AcpOutcome::Error(AcpError {
            fatal: true,
            error: "missing cli_script in ACP config".to_string(),
            ..Default::default()
        });
    }

    let engine_name = if !opts.engine_name.is_empty() {
        opts.engine_name.clone()
    } else {
        opts.route.engine.clone().unwrap_or_default()
    };
    let explicit_args = engine.args.as_deref();
    let env = build_sanitized_env(&engine, Some(&opts.route));

    let transport = match spawn_acp_transport(
        SpawnTransportParams {
            engine_name: &engine_name,
            node_path: &node_path,
            cli_script: &cli_script,
            extra_args: &engine.extra_args,
            cwd: &opts.cwd,
            env,
        },
        explicit_args,
    )
    .await
    {
        Ok(t) => t,
        Err(e) => {
            return AcpOutcome::Error(AcpError {
                fatal: true,
                error: e,
                ..Default::default()
            });
        }
    };

    let timeout_ms = opts
        .route
        .timeout_ms
        .or(engine.timeout_ms)
        .unwrap_or(DEFAULT_ACP_TIMEOUT_MS);
    let hard_cap_ms = opts.hard_timeout_cap_ms.unwrap_or_else(|| {
        if timeout_ms >= 5000 {
            timeout_ms.saturating_mul(2).max(1_800_000)
        } else {
            timeout_ms
        }
    });
    let eff_stall_ms = if opts.stall_timeout_ms == 0 {
        0
    } else {
        opts.stall_timeout_ms
            .max(engine.stall_timeout_ms.unwrap_or(0))
    };
    let permission_policy =
        effective_policy(opts.permission_policy.as_deref(), &engine, &opts.acp_cfg);
    let secrets = collect_session_secrets(&engine, &opts.acp_cfg, &opts.extra_secrets);
    let session_ttl_ms = engine.session_ttl_ms.unwrap_or(DEFAULT_SESSION_TTL_MS);

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    let (settle_tx, settle_rx) = oneshot::channel();
    let session_key = format!(
        "pending-{}-{}",
        chrono::Utc::now().timestamp_millis(),
        transport.child_pid.unwrap_or(0)
    );
    mgr.ensure_reaper();
    mgr.register_active(session_key.clone(), cmd_tx.clone());

    let now = Instant::now();
    let outcome_deadline = (timeout_ms > 0).then(|| now + Duration::from_millis(timeout_ms));

    let actor = SessionActor {
        session_key,
        session_id: None,
        transport,
        mgr,
        cmd_tx,
        cmd_rx,
        next_id: 1,
        pending: HashMap::new(),
        handshake_waiter: HashMap::new(),
        text: String::new(),
        plan_fallback_text: String::new(),
        tools: Vec::new(),
        running_tools: HashSet::new(),
        usage_used: 0,
        usage_size: 0,
        stderr_tail: String::new(),
        started: false,
        started_at: now,
        last_activity_at: now,
        timeout_ms,
        hard_timeout_cap_ms: hard_cap_ms,
        stall_timeout_ms: eff_stall_ms,
        monitor_interval_ms: opts.monitor_interval_ms,
        outcome_deadline,
        stall_deadline: None,
        monitor_deadline: None,
        idle_deadline: None,
        paused_req: None,
        settle_tx: Some(settle_tx),
        model_applied: false,
        applied_effort: None,
        applied_context_window: None,
        cwd: opts.cwd,
        allow_edits: opts.allow_edits,
        allow_protected: opts.allow_protected,
        permission_policy,
        blocked_write_paths: engine.blocked_write_paths.clone(),
        progress_path: opts.progress_path,
        session_ttl_ms,
        on_progress: opts.on_progress,
        secrets,
        keep_alive: opts.keep_alive,
        cancel_token: opts.cancel_token,
        killed: false,
        engine_name,
        engine_cfg: engine,
        route: opts.route,
        mcp_servers: opts.mcp_servers,
        reasoning_effort: opts.reasoning_effort,
        context_window: opts.context_window,
        file_paths: opts.file_paths,
        image_paths: opts.image_paths,
        file_context_mode: opts.file_context_mode,
        tier: opts.tier,
        task: opts.task,
        init_stage: SessionActor::new_init_done(),
    };

    tokio::spawn(actor.run());

    settle_rx.await.unwrap_or_else(|_| {
        AcpOutcome::Error(AcpError {
            fatal: true,
            error: "ACP session actor terminated unexpectedly".to_string(),
            ..Default::default()
        })
    })
}
