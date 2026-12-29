pub mod client;
pub mod engine_lease;
pub mod shims;
pub mod win_job;

pub use client::{
    cancel_paused_session, effort_candidates, evaluate_permission_request, global_session_manager,
    paused_sessions_count, pick_mode, probe_acp_handshake, resume_acp_session,
    resume_acp_session_with_timeout, run_acp, run_acp_with_manager, shutdown_all_sessions,
    AcpError, AcpNeedsDecision, AcpOk, AcpOutcome, AcpProgressEvent, AcpSessionManager,
    HandshakeProbeResult, LiveAcpSession, PermissionContext, PermissionVerdict, ProgressCallback,
    RunAcpOptions, DECISION_MARKER, DEFAULT_ACP_TIMEOUT_MS, DEFAULT_MONITOR_INTERVAL_MS,
    EFFORT_LADDER, LIMIT_ECHO_MAX_CHARS, LIMIT_ECHO_TAIL_CHARS, PERMISSION_POLICIES,
};
pub use engine_lease::{
    acquire_engine_lease, default_engine_cap, get_active_leases_snapshot,
    get_busy_engines_snapshot, sanitize_engine_name, EngineLeaseGuard, EngineLeaseResult,
    LeaseInfo, LeaseOptions, DEFAULT_TTL_MS,
};
pub use shims::{
    detect_shim_kind, dirac, freebuff, resolve_opencode_bin, resolve_vibe_bin, spawn_acp_transport,
    ShimKind, SpawnTransportParams, TransportHandle, CREATE_NO_WINDOW,
};
pub use win_job::ProcessJobGuard;

pub fn crate_name() -> &'static str {
    "agyro-acp"
}

#[cfg(windows)]
pub fn windows_handle_type() -> std::any::TypeId {
    std::any::TypeId::of::<windows_sys::Win32::Foundation::HANDLE>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_knows_its_name() {
        assert_eq!(crate_name(), "agyro-acp");
        #[cfg(windows)]
        let _ = windows_handle_type();
    }
}
