//! Shared types and helper utilities for the `delegate_smart_task` orchestrator.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use agyro_context::{ContextMode, HandoffAttempt, HandoffContext};
use agyro_core::circuit_breaker::{RoutePoolInfo, RouteRef};
use agyro_core::config::{RouteConfig, RouterConfig};
use agyro_core::redact::redact_secrets;
use agyro_core::safety::decide_file_tool;
use agyro_core::usage::get_circuit_breaker_store;
use agyro_gate::IsolatedWorktree;
use chrono::Utc;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use crate::progress::stamp;
use crate::runtime_state::{lock_unpoisoned, ActiveTaskView, ServerRuntimeState};
use crate::schemas::mcp_with_state;

/// Progress notification callback forwarded to MCP `notifications/progress`.
pub type ProgressNotifier = Arc<dyn Fn(u64, u64, String) + Send + Sync>;

/// Optional cancellation/progress/task-id context passed from the MCP server loop.
#[derive(Clone, Default)]
pub struct DelegateOptions {
    pub cancel_token: Option<CancellationToken>,
    pub progress_notifier: Option<ProgressNotifier>,
    pub external_task_id: Option<String>,
}

pub(crate) struct DelegateContext<'a> {
    pub state: &'a ServerRuntimeState,
    pub cfg: &'a RouterConfig,
    pub args: &'a Value,
    pub task_id: &'a str,
    pub caller_tag: Option<&'a str>,
    pub task_preview: &'a str,
    pub base_task: &'a str,
    pub cwd: &'a Path,
    pub effective_cwd: &'a Path,
    pub worktree: Option<&'a IsolatedWorktree>,
    pub isolation_mode: &'a str,
    pub snapshot_ref: Option<&'a str>,
    pub file_paths: &'a [String],
    pub image_paths: &'a [String],
    pub allow_edits: bool,
    pub allow_protected: bool,
    pub goal_mode: bool,
    pub goal_timeout_ms: Option<u64>,
    pub memory_mode: &'a str,
    pub mcp_profile: &'a str,
    pub file_context_mode: ContextMode,
    pub large_files: bool,
    pub bugbot_mode: &'a str,
    pub max_fix_rounds: usize,
    pub effective_tier: &'a str,
    pub confidential_only: bool,
    pub response_format: &'a str,
    pub compact_board_card: bool,
    pub stall_timeout_ms: u64,
    pub checkpoint_every: usize,
    pub retry_on_rate_limit: bool,
    pub progress_path: Option<&'a Path>,
    pub secrets: &'a [String],
    pub gemini_budget_warn_note: Option<&'a str>,
    pub trace_id: &'a str,
    pub root_span_id: &'a str,
    pub cancel_token: &'a CancellationToken,
    pub progress_notifier: Option<&'a ProgressNotifier>,
    pub all_routes: &'a [RouteConfig],
}

pub(crate) struct RunTracker {
    pub route_id: String,
    pub engine: String,
    pub model: String,
    pub label: String,
    pub status: String,
    pub started_at_ms: i64,
    pub error: Option<String>,
}

pub(crate) struct CascadeState {
    pub attempts: Vec<String>,
    pub failed_routes: Vec<HandoffAttempt>,
    pub handoff: Option<HandoffContext>,
    pub acp_broken_engines: HashSet<String>,
    pub saw_context_overflow: bool,
    pub progress_step: u64,
    pub total_routes: u64,
    pub last: Option<RunTracker>,
}

pub(crate) struct FailureHandoff<'a> {
    pub route: &'a RouteConfig,
    pub reason_type: &'a str,
    pub error: &'a str,
    pub limit_kind: Option<&'a str>,
    pub tools: Vec<String>,
    pub last_output: &'a str,
    pub git_status: String,
    pub secrets: &'a [String],
}

pub(crate) fn route_pool_info(r: &RouteConfig) -> RoutePoolInfo<'_> {
    RoutePoolInfo {
        id: &r.id,
        route_type: Some(&r.route_type),
        engine: r.engine.as_deref(),
        model: Some(&r.model),
        api_key_env: r.api_key_env.as_deref(),
        pool_id: r.extra.get("poolId").and_then(Value::as_str),
        tags: &r.tags,
    }
}

pub(crate) fn cb_acquire_probe(route: &RouteConfig) -> bool {
    let now_ms = Utc::now().timestamp_millis();
    let pool_info = route_pool_info(route);
    let mut guard = lock_unpoisoned(get_circuit_breaker_store());
    guard.acquire_probe(RouteRef::Info(&pool_info), None, now_ms)
}

pub(crate) fn cb_release_probe(route: &RouteConfig) {
    let pool_info = route_pool_info(route);
    let mut guard = lock_unpoisoned(get_circuit_breaker_store());
    guard.release_probe(RouteRef::Info(&pool_info), None);
}

pub(crate) fn register_active(
    state: &ServerRuntimeState,
    task_id: &str,
    route: &RouteConfig,
    engine: &str,
    task_preview: &str,
    caller_tag: Option<&str>,
) {
    let view = ActiveTaskView {
        id: task_id.to_string(),
        route_id: route.id.clone(),
        engine: engine.to_string(),
        model: route.model.clone(),
        label: route.label.as_deref().unwrap_or(&route.id).to_string(),
        started_at: stamp(),
        task_preview: task_preview.to_string(),
        caller_tag: caller_tag.map(ToString::to_string),
    };
    lock_unpoisoned(&state.active_tasks).insert(task_id.to_string(), view);
}

pub(crate) fn record_failure_handoff(cs: &mut CascadeState, f: FailureHandoff<'_>) {
    let clean_err = redact_secrets(f.error, f.secrets);
    let clean_out = if f.last_output.is_empty() {
        String::new()
    } else {
        redact_secrets(f.last_output, f.secrets)
    };
    let mut attempt_extra = Map::new();
    if let Some(lk) = f.limit_kind {
        attempt_extra.insert("limitKind".to_string(), Value::String(lk.to_string()));
    }
    cs.failed_routes.push(HandoffAttempt {
        route_id: Some(f.route.id.clone()),
        reason_type: Some(f.reason_type.to_string()),
        error: Some(clean_err.clone()),
        extra: attempt_extra,
    });
    if f.reason_type == "limit"
        || f.reason_type == "stall"
        || f.reason_type == "timeout"
        || !f.tools.is_empty()
        || !clean_out.is_empty()
    {
        let mut ctx_extra = Map::new();
        ctx_extra.insert(
            "reasonType".to_string(),
            Value::String(f.reason_type.to_string()),
        );
        if let Some(lk) = f.limit_kind {
            ctx_extra.insert("limitKind".to_string(), Value::String(lk.to_string()));
        }
        cs.handoff = Some(HandoffContext {
            route_id: Some(f.route.id.clone()),
            error: Some(clean_err),
            tools: Some(f.tools),
            git_status: Some(f.git_status),
            last_output: Some(clean_out),
            attempts: Some(cs.failed_routes.clone()),
            extra: ctx_extra,
        });
    }
}

pub(crate) fn format_delegate_response(
    response_format: &str,
    md_out: String,
    payload: Value,
    is_error: bool,
) -> Value {
    if response_format == "json" {
        let json_str = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string());
        mcp_with_state(json_str, payload, is_error)
    } else {
        mcp_with_state(md_out, payload, is_error)
    }
}

pub(crate) fn emit_progress(
    notifier: Option<&ProgressNotifier>,
    step: u64,
    total: u64,
    message: String,
) {
    if let Some(cb) = notifier {
        cb(step, total, message);
    }
}

pub(crate) fn decide_file_for_patch(target: &str) -> Result<(), String> {
    match decide_file_tool("write", target) {
        agyro_core::safety::SafetyDecision::Allow => Ok(()),
        agyro_core::safety::SafetyDecision::Deny { reason } => Err(reason),
        agyro_core::safety::SafetyDecision::ForceAsk { reason } => Err(reason),
    }
}
