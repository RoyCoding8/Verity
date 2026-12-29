pub mod attachments;
pub mod background;
#[cfg(not(verus_only))]
pub mod check_policy;
#[cfg(not(verus_only))]
pub mod cone;
pub mod delegation;
pub mod extension_ui_core;
pub mod git_parse;
pub mod handoff;
pub mod hygiene;
pub mod json;
pub mod kani_discover;
pub mod kani_export;
pub mod mcp;
pub mod mcp_config;
pub mod pi_wire;
pub mod provider;
pub mod restore_policy;
pub mod scope;
pub mod session;
pub mod sha256;
pub mod types;
pub mod url;
pub mod verdict;
pub mod watchdog;

pub use attachments::{
    validate_image_bytes, validate_pending_attachment_meta, validate_pending_attachment_meta_bytes,
    AttachmentError, ImageMimeType, MAX_BASE64_IMAGE_BYTES, MAX_IMAGE_BYTES,
};
pub use background::{
    parent_abort_cancels, record_completion, transition_to_background, BackgroundThreshold,
    BoundedWakeQueue, TaskRunState, WakeQueue, DEFAULT_WAKE_QUEUE_CAPACITY,
};
#[cfg(not(verus_only))]
pub use cone::{cone_paths, ConeOrigin, ObligationCone};
pub use delegation::{resolve_delegation_outcome, AbortSignal, ModeKind};
pub use git_parse::{
    decide_merge_action, is_regular_git_mode, normalize_branch_ref, parse_cat_file_batch,
    parse_merge_tree_z, parse_porcelain_v2_branch, parse_raw_diff_z, GitPorcelainSummary,
    MergeAction, MergeOutcome,
};
pub use handoff::{
    build_spec_handoff, can_approve_with_digest, can_approve_with_digest_core,
    candidate_spec_digest, extract_spec_only, parse_verdict_status, parse_verifier_kind,
    verdict_status_str, verifier_kind_str, HandoffApprovalError, PersistedHandoff, SpecHandoff,
};
#[cfg(not(verus_only))]
pub use handoff::{handoff_to_json, parse_handoff_json};
pub use kani_export::{
    classify_kani_export_with_crate, discover_kani_proofs, no_checker_evidence,
    normalize_kani_source_path, parse_kani_export, validate_kani_export_summary_core, KaniExport,
    KaniProofTarget,
};
pub use mcp::{
    is_valid_jsonrpc_number_id, parse_mcp_envelope, validate_jsonrpc_id, McpEnvelope,
    McpEnvelopeError,
};
pub use provider::{
    provider_env_key_name, validate_external_open_url, validate_external_open_url_bytes,
    validate_external_sign_in_url, validate_provider_id, validate_provider_id_bytes,
    validate_provider_url, validate_provider_url_bytes, ProviderError,
};
pub use restore_policy::{
    classify_restore_entry, select_checkpoint_index, CheckpointCandidate, CheckpointMatch,
    RestoreDiffStatus, RestoreEntryAction,
};
pub use scope::{check_scope, check_scope_core, within_str, ScopeError, ScopeViolationKind};
pub use session::{
    rollback_session_command, transition_session, SessionActivity, SessionCommand, SessionError,
    SessionTransition, MAX_PENDING_QUEUE,
};
#[cfg(not(verus_only))]
pub use sha256::{
    canonical_json_bytes, canonical_object_digest, domain_separated_digest, CanonicalJsonError,
};
pub use types::{
    sha256_bytes, ActionDigest, CommitOid, DerivationDigest, RelPath, SpecDigest, TaskId,
    TypeError, ValueDigest, VerifierKind,
};
pub use verdict::{
    can_approve_gate_core, classify_kani_core, classify_kani_report, CheckKind, CheckStatus,
    CheckView, CheckerVerdict, GateError, HygieneReport, HygieneViolation, KaniCheck, KaniCheckRef,
    KaniReport, VerdictCore, VerdictReason, VerdictStatus,
};
pub use watchdog::{
    evaluate_watchdog, WatchdogConfig, WatchdogVerdict, DEFAULT_HARD_CAP_SECS,
    DEFAULT_INACTIVITY_SECS,
};
