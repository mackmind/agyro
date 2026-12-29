//! Single-owner async actor driving one ACP session's lifecycle, watchdogs, and messages.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use agyro_context::{
    build_acp_file_context, normalize_context_mode, AcpFileContextOptions, ContextMode,
};
use agyro_core::config::{classify_limit, limit_patterns, load_images, AcpConfig, RouteConfig};
use agyro_core::mcp_profiles::AcpMcpServer;
use agyro_core::redact::redact_secrets;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::shims::dirac::extract_proposed_plan_text;
use crate::shims::{schedule_graceful_kill, TransportHandle};

use super::handshake::{run_handshake, HandshakeOutcome, HandshakeParams, HsRpcRequest};
use super::permissions::{
    evaluate_permission_request, format_question, map_reply, PermissionContext, PermissionVerdict,
    DECISION_MARKER,
};
use super::registry::{AcpSessionManager, SessionCmd};
use super::types::{
    AcpError, AcpNeedsDecision, AcpOk, AcpOutcome, AcpProgressEvent, ProgressCallback,
    DEFAULT_KEEP_ALIVE_IDLE_MS, LIMIT_ECHO_MAX_CHARS, LIMIT_ECHO_TAIL_CHARS,
};
use super::LiveAcpSession;

pub(crate) struct PausedAgentRequest {
    id: Value,
    method: String,
    params: Value,
}

pub(crate) enum InitStage {
    Running {
        rx: mpsc::UnboundedReceiver<Result<HandshakeOutcome, String>>,
    },
    Done,
}

pub(crate) struct SessionActor {
    pub session_key: String,
    pub session_id: Option<String>,
    pub transport: TransportHandle,
    pub mgr: Arc<AcpSessionManager>,
    pub cmd_tx: mpsc::UnboundedSender<SessionCmd>,
    pub cmd_rx: mpsc::UnboundedReceiver<SessionCmd>,
    pub next_id: u64,
    pub pending: HashMap<u64, bool>, // value = is_follow_up
    pub handshake_waiter: HashMap<u64, oneshot::Sender<Result<Value, String>>>,
    pub text: String,
    pub plan_fallback_text: String,
    pub tools: Vec<String>,
    pub running_tools: HashSet<String>,
    pub usage_used: u64,
    pub usage_size: u64,
    pub stderr_tail: String,
    pub started: bool,
    pub started_at: Instant,
    pub last_activity_at: Instant,
    pub timeout_ms: u64,
    pub hard_timeout_cap_ms: u64,
    pub stall_timeout_ms: u64,
    pub monitor_interval_ms: u64,
    pub outcome_deadline: Option<Instant>,
    pub stall_deadline: Option<Instant>,
    pub monitor_deadline: Option<Instant>,
    pub idle_deadline: Option<Instant>,
    pub paused_req: Option<PausedAgentRequest>,
    pub settle_tx: Option<oneshot::Sender<AcpOutcome>>,
    pub model_applied: bool,
    pub applied_effort: Option<String>,
    pub applied_context_window: Option<String>,
    pub cwd: PathBuf,
    pub allow_edits: bool,
    pub allow_protected: bool,
    pub permission_policy: String,
    pub blocked_write_paths: Vec<String>,
    pub progress_path: Option<PathBuf>,
    pub session_ttl_ms: u64,
    pub on_progress: Option<ProgressCallback>,
    pub secrets: Vec<String>,
    pub keep_alive: bool,
    pub cancel_token: Option<CancellationToken>,
    pub killed: bool,
    pub engine_name: String,
    pub engine_cfg: AcpConfig,
    pub route: RouteConfig,
    pub mcp_servers: Vec<AcpMcpServer>,
    pub reasoning_effort: String,
    pub context_window: String,
    pub file_paths: Vec<String>,
    pub image_paths: Vec<String>,
    pub file_context_mode: String,
    pub tier: String,
    pub task: String,
    pub init_stage: InitStage,
}

impl SessionActor {
    pub(crate) fn new_init_done() -> InitStage {
        InitStage::Done
    }

    fn safe(&self, text: &str) -> String {
        redact_secrets(text, &self.secrets)
    }

    fn emit(&self, event_type: &str, data: Value) {
        if let Some(ref cb) = self.on_progress {
            cb(AcpProgressEvent {
                event_type: event_type.to_string(),
                data,
            });
        }
    }

    fn send_json(&self, obj: &Value) {
        if let Ok(line) = serde_json::to_string(obj) {
            let _sent = self.transport.send_line(line);
        }
    }

    fn send_prompt_request(&mut self, prompt: Value, is_follow_up: bool) {
        let id = self.next_id;
        self.next_id += 1;
        let sid = self.session_id.clone().unwrap_or_default();
        self.pending.insert(id, is_follow_up);
        self.send_json(&json!({
            "jsonrpc": "2.0", "id": id, "method": "session/prompt",
            "params": { "sessionId": sid, "prompt": prompt }
        }));
    }

    fn arm_outcome(&mut self, timeout_ms: u64) {
        self.timeout_ms = timeout_ms;
        self.outcome_deadline =
            (timeout_ms > 0).then(|| Instant::now() + Duration::from_millis(timeout_ms));
    }

    fn arm_stall(&mut self) {
        if self.stall_timeout_ms == 0 || !self.started || self.paused_req.is_some() {
            self.stall_deadline = None;
            return;
        }
        let eff_ms = if !self.running_tools.is_empty() {
            self.stall_timeout_ms.saturating_mul(3).max(300_000)
        } else {
            self.stall_timeout_ms
        };
        self.stall_deadline = Some(Instant::now() + Duration::from_millis(eff_ms));
    }

    fn arm_monitor(&mut self) {
        self.monitor_deadline =
            (self.monitor_interval_ms > 0 && self.started && self.paused_req.is_none())
                .then(|| Instant::now() + Duration::from_millis(self.monitor_interval_ms));
    }

    fn settle(&mut self, outcome: AcpOutcome) {
        self.outcome_deadline = None;
        self.stall_deadline = None;
        self.monitor_deadline = None;
        if let Some(tx) = self.settle_tx.take() {
            let _sent = tx.send(outcome);
        }
    }

    fn kill_graceful(&mut self, graceful: bool) {
        if self.killed {
            return;
        }
        self.killed = true;
        self.idle_deadline = None;
        self.stall_deadline = None;
        self.monitor_deadline = None;
        self.outcome_deadline = None;
        self.mgr.unregister(&self.session_key);
        if let Some(ref sid) = self.session_id {
            self.mgr.unregister(sid);
        }
        if graceful {
            if let Some(ref sid) = self.session_id {
                self.send_json(&json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": { "sessionId": sid } }));
            }
            schedule_graceful_kill(
                self.transport.job.clone(),
                self.transport.shutdown_token.clone(),
                self.transport.grace_ms,
            );
        } else {
            self.transport.force_terminate();
        }
    }

    fn combined_text(&self) -> String {
        let (t, p) = (self.text.trim(), self.plan_fallback_text.trim());
        let combined = if !t.is_empty() {
            if !p.is_empty() && !t.contains(p) {
                format!("{t}\n\n{p}")
            } else {
                t.to_string()
            }
        } else {
            p.to_string()
        };
        if !combined.is_empty() {
            combined
        } else if !self.tools.is_empty() {
            format!(
                "(brak tekstu; wykonane narzędzia: {})",
                self.tools.join(", ")
            )
        } else {
            String::new()
        }
    }

    fn pause_for_request(
        &mut self,
        id: Value,
        method: String,
        params: Value,
        question: String,
        reason: String,
    ) {
        let pause_id = match self.session_id.clone() {
            Some(s) if !s.is_empty() => s,
            _ => {
                let pre = format!(
                    "pre-init-{}-{}",
                    chrono::Utc::now().timestamp_millis(),
                    self.next_id
                );
                self.session_id = Some(pre.clone());
                self.mgr.rename_session(&self.session_key, &pre);
                self.session_key = pre.clone();
                pre
            }
        };
        self.paused_req = Some(PausedAgentRequest { id, method, params });
        self.stall_deadline = None;
        self.monitor_deadline = None;
        self.outcome_deadline = None;
        self.idle_deadline = None;
        self.mgr
            .mark_paused(&pause_id, self.cmd_tx.clone(), self.session_ttl_ms);
        self.emit("paused", json!({ "reason": reason }));
        self.settle(AcpOutcome::NeedsDecision(AcpNeedsDecision {
            session_id: pause_id.clone(),
            pause_reason: reason,
            message: format!(
                "{DECISION_MARKER}: (session_id: {pause_id}) {question}\nAby kontynuować wywołaj delegate_smart_task z resume_session_id=\"{pause_id}\" i decision_reply=<decyzja>."
            ),
        }));
    }

    fn handle_agent_request(&mut self, msg: &Value) {
        let id = msg.get("id").cloned().unwrap_or(Value::Null);
        let method = msg
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        if method == "session/request_permission" {
            let ctx = PermissionContext {
                cwd: &self.cwd,
                allow_edits: self.allow_edits,
                allow_protected: self.allow_protected,
                permission_policy: &self.permission_policy,
                blocked_write_paths: &self.blocked_write_paths,
                progress_path: self.progress_path.as_deref(),
            };
            match evaluate_permission_request(&params, &ctx) {
                PermissionVerdict::Deny { outcome } => {
                    self.send_json(&json!({ "jsonrpc": "2.0", "id": id, "result": outcome }));
                }
                PermissionVerdict::Allow { option_id } => {
                    self.send_json(&json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": { "outcome": "selected", "optionId": option_id } } }));
                }
                PermissionVerdict::Pause { reason, question } => {
                    self.pause_for_request(id, method, params, question, reason);
                }
            }
            return;
        }
        let m_lc = method.to_lowercase();
        if ["ask", "question", "user", "input", "elicit"]
            .iter()
            .any(|k| m_lc.contains(k))
        {
            let q = format_question(&method, &params);
            self.pause_for_request(
                id,
                method.clone(),
                params,
                q,
                format!("agent_question:{method}"),
            );
            return;
        }
        self.send_json(&json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("Method not supported: {method}") } }));
    }

    fn handle_session_update(&mut self, msg: &Value) {
        let Some(u) = msg.get("params").and_then(|p| p.get("update")) else {
            return;
        };
        self.last_activity_at = Instant::now();
        match u.get("sessionUpdate").and_then(Value::as_str).unwrap_or("") {
            "heartbeat" => {}
            "agent_thought_chunk" => self.running_tools.clear(),
            "agent_message_chunk" => {
                self.running_tools.clear();
                if u.get("content")
                    .and_then(|c| c.get("type"))
                    .and_then(Value::as_str)
                    == Some("text")
                {
                    if let Some(chunk) = u
                        .get("content")
                        .and_then(|c| c.get("text"))
                        .and_then(Value::as_str)
                    {
                        let before = self.text.chars().count();
                        self.text.push_str(chunk);
                        let after = self.text.chars().count();
                        if before / 2000 < after / 2000 {
                            self.emit("text", json!({ "chars": after }));
                            let tail: String = self
                                .text
                                .chars()
                                .rev()
                                .take(1500)
                                .collect::<Vec<_>>()
                                .into_iter()
                                .rev()
                                .collect();
                            self.emit(
                                "checkpoint",
                                json!({ "chars": after, "tail": tail, "tools": self.tools }),
                            );
                        }
                        if after <= LIMIT_ECHO_MAX_CHARS {
                            let tail: String = self
                                .text
                                .chars()
                                .rev()
                                .take(LIMIT_ECHO_TAIL_CHARS)
                                .collect::<Vec<_>>()
                                .into_iter()
                                .rev()
                                .collect();
                            if let Some(limit_kind) = classify_limit(&tail, true) {
                                self.emit(
                                    "limit",
                                    json!({ "limitKind": limit_kind, "chars": after }),
                                );
                                self.settle(AcpOutcome::Error(AcpError {
                                    fatal: false,
                                    reason_type: Some("limit".to_string()),
                                    limit_kind: Some(limit_kind.to_string()),
                                    error: format!(
                                        "{limit_kind} reported in agent output: {}",
                                        self.safe(tail.trim())
                                    ),
                                    partial_text: self.text.trim().to_string(),
                                    tools: self.tools.clone(),
                                }));
                                self.kill_graceful(true);
                                return;
                            }
                        }
                    }
                }
            }
            "tool_call" => {
                let tid = u
                    .get("toolCallId")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("tool-{}", self.tools.len() + 1));
                let status = u.get("status").and_then(Value::as_str).unwrap_or("");
                if status == "completed" || status == "failed" {
                    self.running_tools.remove(&tid);
                } else {
                    self.running_tools.insert(tid);
                }
                let title = u
                    .get("title")
                    .or_else(|| u.get("kind"))
                    .and_then(Value::as_str)
                    .unwrap_or("tool")
                    .to_string();
                self.tools.push(title.clone());
                let plan_text = extract_proposed_plan_text(u);
                if !plan_text.is_empty() {
                    self.plan_fallback_text = plan_text;
                }
                self.emit("tool", json!({ "title": title }));
            }
            "tool_call_update" => {
                if let Some(tid) = u.get("toolCallId").and_then(Value::as_str) {
                    let status = u.get("status").and_then(Value::as_str).unwrap_or("");
                    if status == "completed" || status == "failed" {
                        self.running_tools.remove(tid);
                    } else if status == "in_progress" || status == "pending" {
                        self.running_tools.insert(tid.to_string());
                    }
                }
                let plan_text = extract_proposed_plan_text(u);
                if !plan_text.is_empty() {
                    self.plan_fallback_text = plan_text;
                }
            }
            "usage_update" => {
                if let Some(used) = u.get("used").and_then(Value::as_u64) {
                    self.usage_used = used;
                }
                if let Some(size) = u.get("size").and_then(Value::as_u64) {
                    self.usage_size = size;
                }
            }
            _ => {}
        }
        self.arm_stall();
    }

    fn handle_line(&mut self, line: String) {
        let Ok(msg) = serde_json::from_str::<Value>(line.trim()) else {
            return;
        };
        let has_id = msg.get("id").is_some_and(|v| !v.is_null());
        let has_method = msg.get("method").and_then(Value::as_str).is_some();

        if has_id && has_method {
            self.handle_agent_request(&msg);
            return;
        }
        if has_id {
            let Some(id_u64) = msg.get("id").and_then(Value::as_u64) else {
                return;
            };
            if let Some(waiter) = self.handshake_waiter.remove(&id_u64) {
                let res = match msg.get("error") {
                    Some(err) => Err(err
                        .get("message")
                        .and_then(Value::as_str)
                        .map(ToString::to_string)
                        .unwrap_or_else(|| err.to_string())),
                    None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
                };
                let _sent = waiter.send(res);
                return;
            }
            if let Some(is_follow_up) = self.pending.remove(&id_u64) {
                if let Some(err) = msg.get("error") {
                    let safe_err = self.safe(
                        err.get("message")
                            .and_then(Value::as_str)
                            .unwrap_or(&err.to_string()),
                    );
                    let is_lim = limit_patterns().is_some_and(|r| r.is_match(&safe_err));
                    self.settle(AcpOutcome::Error(AcpError {
                        fatal: false,
                        reason_type: Some(if is_lim { "limit" } else { "error" }.to_string()),
                        limit_kind: is_lim.then(|| {
                            classify_limit(&safe_err, false)
                                .unwrap_or("limit")
                                .to_string()
                        }),
                        error: format!(
                            "{}: {safe_err}",
                            if is_follow_up {
                                "follow-up prompt failed"
                            } else {
                                "prompt failed"
                            }
                        ),
                        partial_text: self.text.trim().to_string(),
                        tools: self.tools.clone(),
                    }));
                    if !is_follow_up {
                        self.kill_graceful(true);
                    }
                } else {
                    self.finish_prompt_ok(is_follow_up);
                }
            }
            return;
        }
        if msg.get("method").and_then(Value::as_str) == Some("session/update") {
            self.handle_session_update(&msg);
        }
    }

    fn finish_prompt_ok(&mut self, is_follow_up: bool) {
        let text = self.combined_text();
        let trimmed_partial = self.text.trim().to_string();
        if text.is_empty() {
            self.settle(AcpOutcome::Error(AcpError {
                fatal: false,
                reason_type: Some("error".to_string()),
                limit_kind: None,
                error: if is_follow_up {
                    "empty ACP follow-up response"
                } else {
                    "empty ACP response"
                }
                .to_string(),
                partial_text: trimmed_partial,
                tools: self.tools.clone(),
            }));
            if !is_follow_up {
                self.kill_graceful(true);
            }
            return;
        }
        let live_session = if (self.keep_alive || is_follow_up) && self.session_id.is_some() {
            self.idle_deadline =
                Some(Instant::now() + Duration::from_millis(DEFAULT_KEEP_ALIVE_IDLE_MS));
            Some(LiveAcpSession {
                session_id: self.session_id.clone().unwrap_or_default(),
                cmd_tx: self.cmd_tx.clone(),
            })
        } else {
            None
        };
        self.settle(AcpOutcome::Ok(AcpOk {
            text,
            model_applied: self.model_applied,
            applied_effort: self.applied_effort.clone(),
            applied_context_window: self.applied_context_window.clone(),
            usage_used: self.usage_used,
            usage_size: self.usage_size,
            partial_text: trimmed_partial,
            tools: self.tools.clone(),
            reused_session: is_follow_up,
            live_session,
        }));
        if !self.keep_alive && !is_follow_up {
            self.kill_graceful(true);
        }
    }

    fn handle_stderr(&mut self, chunk: String) {
        self.stderr_tail.push_str(&chunk);
        if self.stderr_tail.chars().count() > 1500 {
            self.stderr_tail = self
                .stderr_tail
                .chars()
                .rev()
                .take(1500)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
        }
        if !self.started || self.paused_req.is_some() {
            return;
        }
        if limit_patterns().is_some_and(|r| r.is_match(&chunk)) {
            let kind = classify_limit(&chunk, false).unwrap_or("limit");
            let compact = chunk.split_whitespace().collect::<Vec<_>>().join(" ");
            self.emit(
                "limit",
                json!({ "limitKind": kind, "chars": self.text.chars().count() }),
            );
            self.settle(AcpOutcome::Error(AcpError {
                fatal: false,
                reason_type: Some("limit".to_string()),
                limit_kind: Some(kind.to_string()),
                error: format!("limit/quota detected in stderr: {}", self.safe(&compact)),
                partial_text: self.text.trim().to_string(),
                tools: self.tools.clone(),
            }));
            self.kill_graceful(true);
        }
    }

    fn handle_cmd(&mut self, cmd: SessionCmd) {
        match cmd {
            SessionCmd::Resume {
                decision_reply,
                timeout_ms,
                reply_tx,
            } => {
                let Some(paused) = self.paused_req.take() else {
                    let _sent = reply_tx.send(AcpOutcome::Error(AcpError {
                        error: "session is not paused".to_string(),
                        ..Default::default()
                    }));
                    return;
                };
                self.settle_tx = Some(reply_tx);
                self.arm_outcome(timeout_ms.unwrap_or(self.timeout_ms));
                self.last_activity_at = Instant::now();
                self.arm_stall();
                self.arm_monitor();
                let mapped = map_reply(&paused.method, &paused.params, &decision_reply);
                self.send_json(&json!({ "jsonrpc": "2.0", "id": paused.id, "result": mapped }));
            }
            SessionCmd::FollowUp {
                prompt,
                timeout_ms,
                stall_timeout_ms,
                reply_tx,
            } => {
                if self.killed || self.session_id.is_none() {
                    let _sent = reply_tx.send(AcpOutcome::Error(AcpError {
                        error: "ACP live session is no longer active".to_string(),
                        ..Default::default()
                    }));
                    return;
                }
                self.idle_deadline = None;
                self.text.clear();
                self.plan_fallback_text.clear();
                self.tools.clear();
                self.running_tools.clear();
                self.paused_req = None;
                self.started = true;
                self.started_at = Instant::now();
                self.last_activity_at = Instant::now();
                self.stall_timeout_ms = stall_timeout_ms;
                self.settle_tx = Some(reply_tx);
                self.arm_outcome(timeout_ms);
                self.arm_stall();
                self.arm_monitor();
                self.send_prompt_request(json!([{ "type": "text", "text": prompt }]), true);
            }
            SessionCmd::Close { graceful } => {
                self.settle(AcpOutcome::Error(AcpError {
                    fatal: false,
                    reason_type: Some("cancelled".to_string()),
                    limit_kind: None,
                    error: "session closed".to_string(),
                    partial_text: self.text.trim().to_string(),
                    tools: self.tools.clone(),
                }));
                self.kill_graceful(graceful);
            }
        }
    }

    fn settle_exit(&mut self, code: Option<i32>) {
        if self.settle_tx.is_some() {
            let tail = self.safe(self.stderr_tail.trim());
            let is_lim = limit_patterns().is_some_and(|r| r.is_match(&tail));
            self.settle(AcpOutcome::Error(AcpError {
                fatal: !self.started,
                reason_type: Some(if is_lim { "limit" } else { "error" }.to_string()),
                limit_kind: is_lim
                    .then(|| classify_limit(&tail, false).unwrap_or("limit").to_string()),
                error: format!(
                    "ACP process exited (code {}). {tail}",
                    code.map_or_else(|| "unknown".to_string(), |c| c.to_string())
                ),
                partial_text: self.text.trim().to_string(),
                tools: self.tools.clone(),
            }));
        }
        self.killed = true;
        self.mgr.unregister(&self.session_key);
        if let Some(ref sid) = self.session_id {
            self.mgr.unregister(sid);
        }
    }

    async fn start_handshake(&mut self) {
        let (hs_req_tx, mut hs_req_rx) = mpsc::unbounded_channel::<HsRpcRequest>();
        let (done_tx, done_rx) = mpsc::unbounded_channel();
        self.init_stage = InitStage::Running { rx: done_rx };
        let params = HandshakeParams {
            engine_cfg: self.engine_cfg.clone(),
            route: self.route.clone(),
            cwd: self.cwd.clone(),
            mcp_servers: self.mcp_servers.clone(),
            allow_edits: self.allow_edits,
            reasoning_effort: self.reasoning_effort.clone(),
            context_window: self.context_window.clone(),
        };
        tokio::spawn(async move {
            let _sent = done_tx.send(run_handshake(hs_req_tx, params).await);
        });

        loop {
            if self.killed {
                return;
            }
            let cancel_fut = async {
                match self.cancel_token {
                    Some(ref t) => t.cancelled().await,
                    None => std::future::pending().await,
                }
            };
            let outcome_fut = async {
                match self.outcome_deadline {
                    Some(dl) => tokio::time::sleep_until(dl.into()).await,
                    None => std::future::pending().await,
                }
            };
            let hs_done_fut = async {
                match self.init_stage {
                    InitStage::Running { ref mut rx } => rx.recv().await,
                    InitStage::Done => std::future::pending().await,
                }
            };

            tokio::select! {
                () = cancel_fut => {
                    self.settle(AcpOutcome::Error(AcpError { reason_type: Some("cancelled".to_string()), error: "cancelled by caller".to_string(), ..Default::default() }));
                    self.kill_graceful(true); return;
                }
                () = outcome_fut => {
                    let elapsed = self.started_at.elapsed().as_millis();
                    self.settle(AcpOutcome::Error(AcpError { reason_type: Some("timeout".to_string()), error: format!("timeout after {elapsed}ms (limit {}ms)", self.timeout_ms), partial_text: self.text.trim().to_string(), tools: self.tools.clone(), ..Default::default() }));
                    self.kill_graceful(true); return;
                }
                Some((method, params, rtx)) = hs_req_rx.recv() => {
                    let id = self.next_id; self.next_id += 1;
                    self.handshake_waiter.insert(id, rtx);
                    self.send_json(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
                }
                Some(hs_res) = hs_done_fut => {
                    self.init_stage = InitStage::Done;
                    match hs_res {
                        Ok(hs) => {
                            self.mgr.rename_session(&self.session_key, &hs.session_id);
                            self.session_key = hs.session_id.clone();
                            self.session_id = Some(hs.session_id);
                            self.model_applied = hs.model_applied;
                            self.applied_effort = hs.applied_effort;
                            self.applied_context_window = hs.applied_context_window;
                            self.started = true;
                            self.started_at = Instant::now();
                            self.last_activity_at = Instant::now();
                            self.arm_stall();
                            self.arm_monitor();
                            let _ = self.send_initial_prompt(hs.supports_image).await;
                            return;
                        }
                        Err(e) => {
                            let msg = self.safe(&e);
                            self.settle(AcpOutcome::Error(AcpError { fatal: true, reason_type: Some("error".to_string()), error: format!("handshake failed: {msg}"), partial_text: self.text.trim().to_string(), tools: self.tools.clone(), ..Default::default() }));
                            self.kill_graceful(true); return;
                        }
                    }
                }
                maybe_line = self.transport.rx_out.recv() => { if let Some(l) = maybe_line { self.handle_line(l); } }
                maybe_err = self.transport.rx_stderr.recv() => { if let Some(c) = maybe_err { self.handle_stderr(c); } }
                maybe_cmd = self.cmd_rx.recv() => { if let Some(cmd) = maybe_cmd { self.handle_cmd(cmd); } }
                exit_res = &mut self.transport.rx_exit => { self.settle_exit(exit_res.ok().and_then(|e| e.code)); return; }
            }
        }
    }

    async fn send_initial_prompt(&mut self, supports_image: bool) -> bool {
        let (file_paths, cwd, mode_str, tier) = (
            self.file_paths.clone(),
            self.cwd.clone(),
            self.file_context_mode.clone(),
            self.tier.clone(),
        );
        let engine_name = if !self.engine_name.is_empty() {
            self.engine_name.clone()
        } else {
            self.route.engine.clone().unwrap_or_default()
        };
        let image_paths = self.image_paths.clone();

        let (acp_files, imgs) = match tokio::task::spawn_blocking(move || {
            let mut opts = AcpFileContextOptions::new(&file_paths, &cwd);
            opts.mode = normalize_context_mode(Some(&mode_str), ContextMode::Auto);
            opts.tier = &tier;
            opts.engine_name = &engine_name;
            (
                build_acp_file_context(&opts),
                load_images(&image_paths, Some(&cwd)),
            )
        })
        .await
        {
            Ok(v) => v,
            Err(e) => {
                self.settle(AcpOutcome::Error(AcpError {
                    fatal: true,
                    reason_type: Some("error".to_string()),
                    error: format!("context pack task failed: {e}"),
                    ..Default::default()
                }));
                self.kill_graceful(true);
                return false;
            }
        };

        if acp_files.stats.outlined_files > 0 {
            if let Ok(stats_val) = serde_json::to_value(&acp_files.stats) {
                self.emit("context_pack", stats_val);
            }
        }
        let note_text = if !imgs.notes.is_empty() {
            format!("\n\n(Uwagi o obrazach: {})", imgs.notes.join("; "))
        } else {
            String::new()
        };
        let mut prompt_text = format!("{}{}{}", self.task, acp_files.text, note_text);
        let is_perch = self.engine_name.eq_ignore_ascii_case("perch");

        let blocks = if !imgs.images.is_empty() && supports_image && !is_perch {
            let mut b = vec![json!({ "type": "text", "text": prompt_text })];
            for img in imgs.images {
                b.push(json!({ "type": "image", "mimeType": img.mime_type, "data": img.data }));
            }
            Value::Array(b)
        } else if !imgs.images.is_empty() {
            let paths = imgs
                .images
                .iter()
                .map(|i| i.path.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            prompt_text.push_str(&format!("\n\n(Obrazy: {paths} — ten silnik jest tekstowy; potraktuj te ścieżki jako referencje.)"));
            json!([{ "type": "text", "text": prompt_text }])
        } else {
            json!([{ "type": "text", "text": prompt_text }])
        };
        self.send_prompt_request(blocks, false);
        true
    }

    pub(crate) async fn run(mut self) {
        self.start_handshake().await;
        if self.killed {
            return;
        }
        loop {
            if self.killed {
                return;
            }
            let cancel_fut = async {
                match self.cancel_token {
                    Some(ref t) => t.cancelled().await,
                    None => std::future::pending().await,
                }
            };
            let outcome_fut = async {
                match self.outcome_deadline {
                    Some(dl) => tokio::time::sleep_until(dl.into()).await,
                    None => std::future::pending().await,
                }
            };
            let stall_fut = async {
                match self.stall_deadline {
                    Some(dl) => tokio::time::sleep_until(dl.into()).await,
                    None => std::future::pending().await,
                }
            };
            let monitor_fut = async {
                match self.monitor_deadline {
                    Some(dl) => tokio::time::sleep_until(dl.into()).await,
                    None => std::future::pending().await,
                }
            };
            let idle_fut = async {
                match self.idle_deadline {
                    Some(dl) => tokio::time::sleep_until(dl.into()).await,
                    None => std::future::pending().await,
                }
            };

            tokio::select! {
                () = cancel_fut => {
                    if self.settle_tx.is_some() {
                        self.settle(AcpOutcome::Error(AcpError { reason_type: Some("cancelled".to_string()), error: "cancelled by caller".to_string(), partial_text: self.text.trim().to_string(), tools: self.tools.clone(), ..Default::default() }));
                        self.kill_graceful(true); return;
                    }
                }
                () = outcome_fut => {
                    if self.paused_req.is_some() { self.outcome_deadline = None; continue; }
                    let (elapsed_ms, idle_ms) = (self.started_at.elapsed().as_millis() as u64, self.last_activity_at.elapsed().as_millis() as u64);
                    let active_win = 60_000u64.min(if self.stall_timeout_ms > 0 { self.stall_timeout_ms } else { 60_000 });
                    if self.timeout_ms >= 5000 && self.started && (!self.running_tools.is_empty() || idle_ms <= active_win) && elapsed_ms < self.hard_timeout_cap_ms {
                        let remaining = self.timeout_ms.min(self.hard_timeout_cap_ms - elapsed_ms).max(1000);
                        self.emit("monitor_extend", json!({ "elapsedMs": elapsed_ms, "idleMs": idle_ms, "extendMs": remaining, "hardCapMs": self.hard_timeout_cap_ms, "chars": self.text.chars().count(), "toolsCount": self.tools.len() }));
                        self.outcome_deadline = Some(Instant::now() + Duration::from_millis(remaining));
                        continue;
                    }
                    self.settle(AcpOutcome::Error(AcpError { reason_type: Some("timeout".to_string()), error: format!("timeout after {elapsed_ms}ms (limit {}ms)", self.timeout_ms), partial_text: self.text.trim().to_string(), tools: self.tools.clone(), ..Default::default() }));
                    self.kill_graceful(true); return;
                }
                () = stall_fut => {
                    if !self.started || self.paused_req.is_some() { self.stall_deadline = None; continue; }
                    let ext_note = if !self.running_tools.is_empty() { format!(", tool/script execution window extended to {}ms", self.stall_timeout_ms.saturating_mul(3).max(300_000)) } else { String::new() };
                    self.emit("stall", json!({ "idleMs": self.last_activity_at.elapsed().as_millis() as u64, "chars": self.text.chars().count(), "tools": self.tools }));
                    self.settle(AcpOutcome::Error(AcpError { reason_type: Some("stall".to_string()), error: format!("stall timeout (no activity for {}ms{ext_note})", self.stall_timeout_ms), partial_text: self.text.trim().to_string(), tools: self.tools.clone(), ..Default::default() }));
                    self.kill_graceful(true); return;
                }
                () = monitor_fut => {
                    if self.started && self.paused_req.is_none() && self.settle_tx.is_some() {
                        self.emit("monitor", json!({ "elapsedMs": self.started_at.elapsed().as_millis() as u64, "idleMs": self.last_activity_at.elapsed().as_millis() as u64, "chars": self.text.chars().count(), "toolsCount": self.tools.len(), "runningTools": self.running_tools.len() }));
                    }
                    self.arm_monitor();
                }
                () = idle_fut => { self.kill_graceful(true); return; }
                maybe_line = self.transport.rx_out.recv() => { match maybe_line { Some(l) => self.handle_line(l), None => self.stall_deadline = None } }
                maybe_err = self.transport.rx_stderr.recv() => { if let Some(c) = maybe_err { self.handle_stderr(c); } }
                maybe_cmd = self.cmd_rx.recv() => { match maybe_cmd { Some(cmd) => self.handle_cmd(cmd), None => { self.kill_graceful(true); return; } } }
                exit_res = &mut self.transport.rx_exit => { self.settle_exit(exit_res.ok().and_then(|e| e.code)); return; }
            }
        }
    }
}
