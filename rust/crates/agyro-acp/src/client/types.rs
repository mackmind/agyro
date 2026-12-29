//! Public types and pure helpers for the ACP JSON-RPC client.

use std::path::PathBuf;
use std::sync::Arc;

use agyro_core::config::{AcpConfig, RouteConfig};
use agyro_core::mcp_profiles::AcpMcpServer;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// Default soft timeout ceiling (15 min), auto-extended while active up to `hard_timeout_cap_ms`.
pub const DEFAULT_ACP_TIMEOUT_MS: u64 = 900_000;
/// Default progress heartbeat interval (2 min).
pub const DEFAULT_MONITOR_INTERVAL_MS: u64 = 120_000;
/// Default TTL for paused Return-and-Resume sessions (15 min).
pub const DEFAULT_SESSION_TTL_MS: u64 = 900_000;
/// Idle auto-close timeout for `keep_alive` live sessions (2 min).
pub const DEFAULT_KEEP_ALIVE_IDLE_MS: u64 = 120_000;

/// Only short chat messages are checked strictly for echoed provider limit errors.
pub const LIMIT_ECHO_MAX_CHARS: usize = 400;
/// Tail window inspected for strict mid-stream limit classification.
pub const LIMIT_ECHO_TAIL_CHARS: usize = 240;

/// Ordered reasoning-effort fallback ladder.
pub const EFFORT_LADDER: &[&str] = &["ultra", "max", "xhigh", "high", "medium", "low"];

/// Build the reasoning-effort fallback cascade for an engine.
pub fn effort_candidates(reasoning_effort: &str, effort_fallback_order: &[String]) -> Vec<String> {
    if reasoning_effort == "off" {
        return vec!["off".to_string()];
    }
    if reasoning_effort.is_empty() || reasoning_effort == "max" {
        return if !effort_fallback_order.is_empty() {
            effort_fallback_order.to_vec()
        } else {
            vec!["max".to_string(), "xhigh".to_string(), "high".to_string()]
        };
    }
    let Some(idx) = EFFORT_LADDER.iter().position(|lv| *lv == reasoning_effort) else {
        return vec![reasoning_effort.to_string()];
    };
    let below = &EFFORT_LADDER[idx + 1..];
    let mut out = Vec::with_capacity(1 + below.len());
    out.push(reasoning_effort.to_string());
    for lv in effort_fallback_order {
        if below.contains(&lv.as_str()) && !out.iter().any(|x| x == lv) {
            out.push(lv.clone());
        }
    }
    for lv in below {
        if !out.iter().any(|x| x == lv) {
            out.push((*lv).to_string());
        }
    }
    out
}

/// Select the closest available ACP mode ID matching `wanted`.
pub fn pick_mode(new_session_result: &Value, wanted: &str) -> String {
    let w = wanted.to_lowercase();
    if let Some(avail) = new_session_result
        .get("modes")
        .and_then(|m| m.get("availableModes"))
        .and_then(Value::as_array)
    {
        if let Some(exact) = avail.iter().find_map(|m| {
            let id = m.get("id").and_then(Value::as_str)?;
            (id.to_lowercase() == w).then_some(id)
        }) {
            return exact.to_string();
        }
        let needle = if w.contains("plan") { "plan" } else { "accept" };
        if let Some(fuzzy) = avail.iter().find_map(|m| {
            let id = m.get("id").and_then(Value::as_str)?;
            id.to_lowercase().contains(needle).then_some(id)
        }) {
            return fuzzy.to_string();
        }
    }
    wanted.to_string()
}

/// Structured progress event emitted during an ACP run.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpProgressEvent {
    #[serde(rename = "type")]
    pub event_type: String,
    pub data: Value,
}

/// Callback invoked for progress heartbeats, checkpoints, tools, pauses, and limit signals.
pub type ProgressCallback = Arc<dyn Fn(AcpProgressEvent) + Send + Sync>;

/// Options passed to [`super::run_acp`].
#[derive(Clone)]
pub struct RunAcpOptions {
    pub route: RouteConfig,
    pub acp_cfg: AcpConfig,
    pub engine_cfg: Option<AcpConfig>,
    pub task: String,
    pub cwd: PathBuf,
    pub allow_edits: bool,
    pub allow_protected: bool,
    pub file_paths: Vec<String>,
    pub image_paths: Vec<String>,
    pub reasoning_effort: String,
    pub context_window: String,
    pub stall_timeout_ms: u64,
    pub on_progress: Option<ProgressCallback>,
    pub extra_secrets: Vec<String>,
    pub mcp_servers: Vec<AcpMcpServer>,
    pub permission_policy: Option<String>,
    pub progress_path: Option<PathBuf>,
    pub file_context_mode: String,
    pub tier: String,
    pub engine_name: String,
    pub monitor_interval_ms: u64,
    pub hard_timeout_cap_ms: Option<u64>,
    pub cancel_token: Option<CancellationToken>,
    pub keep_alive: bool,
}

impl Default for RunAcpOptions {
    fn default() -> Self {
        Self {
            route: RouteConfig::default(),
            acp_cfg: AcpConfig::default(),
            engine_cfg: None,
            task: String::new(),
            cwd: PathBuf::from("."),
            allow_edits: false,
            allow_protected: false,
            file_paths: Vec::new(),
            image_paths: Vec::new(),
            reasoning_effort: "max".to_string(),
            context_window: "max".to_string(),
            stall_timeout_ms: 90_000,
            on_progress: None,
            extra_secrets: Vec::new(),
            mcp_servers: Vec::new(),
            permission_policy: None,
            progress_path: None,
            file_context_mode: "auto".to_string(),
            tier: "auto".to_string(),
            engine_name: String::new(),
            monitor_interval_ms: DEFAULT_MONITOR_INTERVAL_MS,
            hard_timeout_cap_ms: None,
            cancel_token: None,
            keep_alive: false,
        }
    }
}

/// Successful completion payload from an ACP turn.
#[derive(Clone)]
pub struct AcpOk {
    pub text: String,
    pub model_applied: bool,
    pub applied_effort: Option<String>,
    pub applied_context_window: Option<String>,
    pub usage_used: u64,
    pub usage_size: u64,
    pub partial_text: String,
    pub tools: Vec<String>,
    pub reused_session: bool,
    pub live_session: Option<super::LiveAcpSession>,
}

/// Return-and-Resume pause payload returned when the agent requires a decision.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpNeedsDecision {
    pub session_id: String,
    pub pause_reason: String,
    pub message: String,
}

/// Error payload from a failed, stalled, timed-out, cancelled, or rate-limited ACP turn.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpError {
    pub fatal: bool,
    pub reason_type: Option<String>,
    pub limit_kind: Option<String>,
    pub error: String,
    pub partial_text: String,
    pub tools: Vec<String>,
}

/// Outcome returned by [`super::run_acp`], [`super::resume_acp_session`], and follow-up prompts.
#[derive(Clone)]
pub enum AcpOutcome {
    Ok(AcpOk),
    NeedsDecision(AcpNeedsDecision),
    Error(AcpError),
}

impl AcpOutcome {
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok(_))
    }

    pub fn is_needs_decision(&self) -> bool {
        matches!(self, Self::NeedsDecision(_))
    }
}

/// Result of [`super::probe_acp_handshake`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandshakeProbeResult {
    pub ok: bool,
    pub detail: String,
}
