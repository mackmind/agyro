//! Context packing, 1-hop local symbol graph, and 3-tier SEARCH/REPLACE patch applier.

pub mod context_pack;
pub mod patch_applier;
mod path_util;
pub mod symbol_graph;

pub use context_pack::{
    build_acp_file_context, compact_text, compress_handoff_context, extract_outline,
    has_large_context_files, normalize_context_mode, pack_rest_files, slice_around_symbols,
    tier_file_budget, AcpFileContextOptions, AcpFileContextResult, AcpFileContextStats,
    CompressHandoffOptions, ContextMode, ExtractOutlineOptions, HandoffAttempt, HandoffContext,
    OutlineResult, PackRestOptions, PackRestResult, PackRestStats, TierFileBudget, CONTEXT_MODES,
    TIER_FILE_BUDGETS,
};
pub use patch_applier::{
    apply_patch_blocks, parse_patch_blocks, ApplyPatchOptions, ApplyPatchResult, DecideFileFn,
    FailedBlock, PatchBlock, REST_PATCH_INSTRUCTIONS,
};
pub use symbol_graph::{build_one_hop_symbol_block, OneHopSymbolOptions};

pub fn crate_name() -> &'static str {
    "agyro-context"
}
