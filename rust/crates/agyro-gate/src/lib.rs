//! `agyro-gate`: deterministic Layer 1 quality gate, allowlisted verify runner,
//! isolated git worktree manager, shared `mnemon` memory bridge, Layer 2 cross-model /
//! adversarial diff reviewer, and competitive Best-of-N worktree tournament runner.

pub mod diff_reviewer;
pub mod memory_bridge;
pub mod quality_gate;
pub mod tournament;
pub mod verify_runner;
pub mod worktree;

pub use diff_reviewer::{
    build_review_prompt, clear_diff_review_cache, parse_review_response, run_diff_review,
    BuildReviewPromptOptions, DiffReviewOptions, DiffReviewResult, ParsedReview, ReviewMode,
    UsageCallback, ADVERSARIAL_SYSTEM_RULES, BUGBOT_SYSTEM_RULES,
};
pub use memory_bridge::{
    build_recall_query, dedup_candidates, extract_memory_candidates, mentions_protected_dir,
    recall_shared_memory, remember_approved_candidates, resolve_mnemon_bin, DedupResult,
    DroppedCandidate, ExtractedCandidates, FailedMemory, MemoryItem, RecallOptions, RecallResult,
    RememberOptions, RememberResult, MEMORY_CAPTURE_INSTRUCTIONS,
};
pub use quality_gate::{
    env_with_tool_dirs, find_nearest_manifest_roots, get_changed_files, get_diff_text,
    load_repo_gate_config, resolve_npm_cmd_script, resolve_tool, run_quality_gate_async,
    run_secret_gate, scan_text_for_secrets, CheckStatus, DiffTextResult, GateCheck, ManifestGroup,
    QualityGateOptions, QualityGateResult, RepoGateConfig, SecretFinding, SecretGateOptions,
    SecretGateResult, SecretHit,
};
pub use tournament::{
    pick_distinct_family_candidates, run_worktree_tournament, CandidateFuture, CandidateRunInput,
    CandidateRunOutput, CandidateRunner, JudgeFn, JudgeFuture, JudgeInput, JudgeVerdict,
    TournamentCandidateResult, TournamentOptions, TournamentResult,
};
pub use verify_runner::{
    run_verify_command, validate_verify_command, VerifyCommandOptions, VerifyResult,
    VerifyValidation,
};
pub use worktree::{
    apply_worktree_patch, create_isolated_worktree, create_pre_edit_snapshot,
    extract_worktree_patch, remove_isolated_worktree, rollback_from_snapshot, ApplyPatchResult,
    IsolatedWorktree, RollbackResult, WorktreePatchResult,
};

pub fn crate_name() -> &'static str {
    "agyro-gate"
}

pub fn dependencies() -> Vec<&'static str> {
    vec![
        agyro_core::crate_name(),
        agyro_context::crate_name(),
        agyro_acp::crate_name(),
        agyro_rest::crate_name(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_knows_its_name() {
        assert_eq!(crate_name(), "agyro-gate");
        assert_eq!(
            dependencies(),
            vec!["agyro-core", "agyro-context", "agyro-acp", "agyro-rest"]
        );
    }
}
