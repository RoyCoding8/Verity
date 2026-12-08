use crate::git::{
    commit_tree, integrate_branch, is_ancestor, merge_tree, read_ref, run_git, GitError,
    MergeOutcome,
};
use crate::handoff::RunLog;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use verity_core::git_parse::{decide_merge_action, normalize_branch_ref, MergeAction};
use verity_core::{
    can_approve_with_digest, CommitOid, GateError, HandoffApprovalError, RelPath, SpecDigest,
    TaskId,
};

use verity_core::handoff::parse_handoff_json;
pub use verity_core::handoff::{handoff_to_json, verifier_kind_str, PersistedHandoff};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeResult {
    Merged {
        commit: CommitOid,
        already_merged: bool,
    },
    Conflict {
        conflicted_paths: Vec<RelPath>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrchestratorError {
    RefNotFound(String),
    TargetMoved,
    Git(GitError),
    GateFailed(GateError),
    DigestMismatch { expected: String, actual: String },
    InvalidDigest(String),
    HandoffNotFound(PathBuf),
    CorruptHandoff(String),
    Io(String),
}

impl fmt::Display for OrchestratorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OrchestratorError::RefNotFound(r) => write!(f, "git ref not found: {}", r),
            OrchestratorError::TargetMoved => write!(
                f,
                "target branch differs from the verified base; rerun verification on the current target"
            ),
            OrchestratorError::Git(e) => write!(f, "git error: {}", e),
            OrchestratorError::GateFailed(e) => write!(f, "gate failed: {}", e),
            OrchestratorError::DigestMismatch { expected, actual } => write!(
                f,
                "approved digest mismatch: expected {}, got {}",
                expected, actual
            ),
            OrchestratorError::InvalidDigest(msg) => write!(f, "invalid spec digest: {}", msg),
            OrchestratorError::HandoffNotFound(p) => {
                write!(f, "persisted handoff not found at {}", p.display())
            }
            OrchestratorError::CorruptHandoff(msg) => write!(f, "corrupt handoff json: {}", msg),
            OrchestratorError::Io(msg) => write!(f, "io error: {}", msg),
        }
    }
}

impl std::error::Error for OrchestratorError {}

impl From<GitError> for OrchestratorError {
    fn from(err: GitError) -> Self {
        OrchestratorError::Git(err)
    }
}

pub fn worktree_path_for(repo_dir: &Path, task_id: &TaskId) -> PathBuf {
    repo_dir
        .join(".verity")
        .join("worktrees")
        .join(task_id.as_str())
}

pub fn handoff_path_for(repo_dir: &Path, task_id: &TaskId) -> PathBuf {
    repo_dir
        .join(".verity")
        .join("handoffs")
        .join(format!("{}.json", task_id.as_str()))
}

pub fn load_handoff(
    repo_dir: &Path,
    task_id: &TaskId,
) -> Result<PersistedHandoff, OrchestratorError> {
    let path = handoff_path_for(repo_dir, task_id);
    if !path.exists() {
        return Err(OrchestratorError::HandoffNotFound(path));
    }
    let raw = fs::read_to_string(&path).map_err(|e| OrchestratorError::Io(e.to_string()))?;
    let record = parse_handoff_json(&raw).map_err(OrchestratorError::CorruptHandoff)?;
    if record.task_id != *task_id {
        return Err(OrchestratorError::CorruptHandoff(
            "task ID does not match the handoff filename".into(),
        ));
    }
    Ok(record)
}

fn resolve_target_ref(repo_dir: &Path, target_ref: &str) -> Result<String, OrchestratorError> {
    if target_ref != "HEAD" {
        return Ok(normalize_branch_ref(target_ref));
    }
    let output = run_git(repo_dir, &["symbolic-ref", "--quiet", "HEAD"])?;
    if !output.status.success() {
        return Err(OrchestratorError::RefNotFound(
            "HEAD (detached or unavailable; merge target requires a checked-out local branch)"
                .into(),
        ));
    }
    let branch = String::from_utf8(output.stdout).map_err(|_| {
        OrchestratorError::RefNotFound("HEAD (branch name is not valid UTF-8)".into())
    })?;
    let branch = branch.trim_end_matches(['\r', '\n']);
    if !branch.starts_with("refs/heads/") {
        return Err(OrchestratorError::RefNotFound(format!(
            "HEAD ({branch} is not a local branch)"
        )));
    }
    Ok(branch.to_string())
}

pub fn approve_and_merge(
    repo_dir: &Path,
    task_id: &TaskId,
    target_ref: &str,
    approved_digest: &str,
) -> Result<MergeResult, OrchestratorError> {
    let record = load_handoff(repo_dir, task_id)?;
    let approved = SpecDigest::parse_hex(approved_digest)
        .map_err(|e| OrchestratorError::InvalidDigest(e.to_string()))?;

    can_approve_with_digest(&record.handoff, &approved).map_err(|err| match err {
        HandoffApprovalError::DigestMismatch => OrchestratorError::DigestMismatch {
            expected: record.handoff.spec_digest.to_hex(),
            actual: approved_digest.to_string(),
        },
        HandoffApprovalError::Gate(err) => OrchestratorError::GateFailed(err),
    })?;

    let target_ref = resolve_target_ref(repo_dir, target_ref)?;
    if !run_git(repo_dir, &["check-ref-format", &target_ref])?
        .status
        .success()
    {
        return Err(OrchestratorError::RefNotFound(target_ref));
    }
    let target_oid = read_ref(repo_dir, &target_ref)?
        .ok_or_else(|| OrchestratorError::RefNotFound(target_ref.clone()))?;

    let already = is_ancestor(repo_dir, &record.handoff.candidate_commit, &target_oid)?;
    match decide_merge_action(already, target_oid == record.base_commit) {
        MergeAction::AlreadyMerged => {
            return Ok(MergeResult::Merged {
                commit: target_oid,
                already_merged: true,
            });
        }
        MergeAction::TargetMoved => return Err(OrchestratorError::TargetMoved),
        MergeAction::ProceedToMerge => {}
    }

    match merge_tree(repo_dir, &target_oid, &record.handoff.candidate_commit)? {
        MergeOutcome::Clean { tree_oid } => {
            let msg = format!("verity merge {}", task_id.as_str());
            let merged = commit_tree(
                repo_dir,
                &tree_oid,
                &[&target_oid, &record.handoff.candidate_commit],
                &msg,
            )?;
            integrate_branch(repo_dir, &target_ref, &merged, &target_oid)?;
            if let Ok(log) = RunLog::open(repo_dir) {
                let _ = log.append_event(task_id.as_str(), "merged", merged.as_str());
            }
            Ok(MergeResult::Merged {
                commit: merged,
                already_merged: false,
            })
        }
        MergeOutcome::Conflict { conflicted_paths } => {
            if let Ok(log) = RunLog::open(repo_dir) {
                let joined: Vec<&str> = conflicted_paths.iter().map(RelPath::as_str).collect();
                let _ = log.append_event(task_id.as_str(), "merge_conflict", &joined.join(","));
            }
            Ok(MergeResult::Conflict { conflicted_paths })
        }
    }
}
