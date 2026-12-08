pub mod attachments;
pub mod background;
#[cfg(not(verus_only))]
pub mod check_policy;
pub mod delegation;
pub mod extension_ui_core;
pub mod git_parse;
pub mod hygiene;
pub mod json;
pub mod mcp;
pub mod sha256;
pub mod types;
pub mod verdict;

pub use attachments::{
    validate_image_bytes, validate_pending_attachment_meta, validate_pending_attachment_meta_bytes,
    AttachmentError, ImageMimeType, MAX_BASE64_IMAGE_BYTES, MAX_IMAGE_BYTES,
};
pub use background::{
    parent_abort_cancels, record_completion, transition_to_background, BackgroundThreshold,
    BoundedWakeQueue, TaskRunState, WakeQueue, DEFAULT_WAKE_QUEUE_CAPACITY,
};
pub use delegation::{resolve_delegation_outcome, AbortSignal, ModeKind};
pub use git_parse::{
    decide_merge_action, is_regular_git_mode, normalize_branch_ref, parse_cat_file_batch,
    parse_merge_tree_z, parse_porcelain_v2_branch, parse_raw_diff_z, GitPorcelainSummary,
    MergeAction, MergeOutcome,
};
pub use mcp::{
    is_valid_jsonrpc_number_id, parse_mcp_envelope, validate_jsonrpc_id, McpEnvelope,
    McpEnvelopeError,
};
pub use types::{sha256_bytes, CommitOid, RelPath, SpecDigest, TaskId, TypeError, VerifierKind};
pub use verdict::{
    can_approve_gate_core, classify_kani_core, classify_kani_report, CheckKind, CheckStatus,
    CheckView, CheckerVerdict, GateError, HygieneReport, HygieneViolation, KaniCheck, KaniCheckRef,
    KaniReport, VerdictCore, VerdictReason, VerdictStatus,
};
