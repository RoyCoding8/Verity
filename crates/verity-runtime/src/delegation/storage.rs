use super::locks::{
    claim_outcome, controller_active, parse_pending_cancel, publish_new_file, read_outcome_claim,
    sync_parent, with_cleanup_git, write_cancel_requested, ActiveTask, OutcomeClaim,
    CANCEL_PENDING_FILE, CANCEL_PROMOTING_FILE, CANCEL_REQUESTED_FILE,
};
use super::verification_store::{
    EdgeEndpoint, EdgeKind, EdgeSpec, EventKind, ObjectKind, ParentBindingRequirement,
    PublishRequest, VerificationStore,
};
use super::{candidate_ref_for, ge, io};
use crate::checks;
use crate::git;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use verity_core::delegation::{CheckingOutcome, DelegationResult, FailureKind, Lifecycle};
use verity_core::{CommitOid, SpecDigest, TaskId};

pub(super) fn repository(path: &Path) -> Result<PathBuf, String> {
    let path = checks::external_native_path(&path.canonicalize().map_err(io)?);
    let output = git::run_git(&path, &["rev-parse", "--show-toplevel"]).map_err(ge)?;
    if !output.status.success() {
        return Err("repo_path is not a Git working tree".into());
    }
    let top = checks::external_native_path(
        &Path::new(String::from_utf8_lossy(&output.stdout).trim())
            .canonicalize()
            .map_err(io)?,
    );
    if top != path {
        return Err("repo_path must identify the repository root".into());
    }
    Ok(path)
}

pub(super) fn storage(repo: &Path) -> Result<PathBuf, String> {
    let common = git::git_common_dir(repo)
        .map_err(ge)?
        .canonicalize()
        .map_err(io)?;
    Ok(checks::external_native_path(&common).join("verity-delegations"))
}

pub(super) fn task_dir(repo: &Path, task: &TaskId) -> Result<PathBuf, String> {
    const RESERVED_DB_NAMES: &[&str] = &[
        "verification.db",
        "verification.db-wal",
        "verification.db-shm",
        "verification.db-journal",
    ];
    let lower = task.as_str().to_ascii_lowercase();
    if RESERVED_DB_NAMES.contains(&lower.as_str()) {
        return Err(format!(
            "task_id '{}' collides with reserved verification store file",
            task.as_str()
        ));
    }
    Ok(storage(repo)?.join(task.as_str()))
}

pub(super) fn task_directory(repo: &Path, task: &str) -> Result<PathBuf, String> {
    let task = TaskId::parse(task).map_err(|e| e.to_string())?;
    task_dir(repo, &task)
}

pub(super) fn private_directory(path: &Path) -> Result<(), String> {
    fs::create_dir_all(path).map_err(io)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(io)?;
    }
    Ok(())
}

pub(super) fn atomic_write(path: &Path, text: &str) -> Result<(), String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let temporary = path.with_extension(format!("tmp-{}-{seq}", std::process::id()));
    let write_result = (|| -> Result<(), String> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)
            .map_err(io)?;
        file.write_all(text.as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(io)?;
        drop(file);
        fs::rename(&temporary, path).map_err(io)?;
        sync_parent(path).map_err(io)
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    write_result
}

pub(super) fn reserve_task_directory(
    repo: &Path,
    directory: &Path,
    task: &TaskId,
    candidate_reference: &str,
) -> Result<ActiveTask, String> {
    match fs::create_dir(directory) {
        Ok(()) => {
            private_directory(directory)?;
            let _guard = ActiveTask::try_acquire(directory.join("cleanup.lock")).map_err(|e| {
                format!("task_id already reserved or unavailable; retry with a new task_id: {e}")
            })?;
            if controller_active(&directory.join("active"))?
                || directory.join("result.json").exists()
            {
                return Err(
                    "task_id already reserved or unavailable; retry with a new task_id".into(),
                );
            }
            ActiveTask::acquire_new(directory.join("active"))
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let _guard = ActiveTask::try_acquire(directory.join("cleanup.lock")).map_err(|e| {
                format!("task_id already reserved or unavailable; retry with a new task_id: {e}")
            })?;
            if controller_active(&directory.join("active"))?
                || directory.join("result.json").exists()
            {
                return Err(
                    "task_id already reserved or unavailable; retry with a new task_id".into(),
                );
            }
            let stale_worktree = repo.join(".verity/worktrees").join(task.as_str());
            if fs::symlink_metadata(&stale_worktree).is_ok() {
                let _ = with_cleanup_git(|| git::remove_worktree(repo, &stale_worktree));
            }
            let _ =
                with_cleanup_git(|| git::run_git(repo, &["update-ref", "-d", candidate_reference]));
            for entry in fs::read_dir(directory).map_err(io)? {
                let entry = entry.map_err(io)?;
                if entry.file_name() == "cleanup.lock" {
                    continue;
                }
                let path = entry.path();
                if entry.file_type().map_err(io)?.is_dir() {
                    fs::remove_dir_all(&path).map_err(io)?;
                } else {
                    fs::remove_file(&path).map_err(io)?;
                }
            }
            private_directory(directory)?;
            ActiveTask::acquire_new(directory.join("active"))
        }
        Err(error) => Err(format!(
            "task_id already reserved or unavailable; retry with a new task_id: {error}"
        )),
    }
}

fn has_exact_task_dir(root: &Path, task_id: &str) -> Result<bool, String> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(io(error)),
    };
    for entry in entries {
        let entry = entry.map_err(io)?;
        if entry.file_name() == task_id {
            return Ok(true);
        }
    }
    Ok(false)
}

fn reconcile_interrupted(directory: &Path, result: &mut DelegationResult) {
    let cancel_committed = matches!(read_outcome_claim(directory), Ok(Some(OutcomeClaim::Cancel)))
        || directory.join(CANCEL_REQUESTED_FILE).is_file();
    if cancel_committed {
        result.lifecycle = Lifecycle::Cancelled;
        if result.checking == CheckingOutcome::Pending {
            result.checking = CheckingOutcome::Failed;
        }
        result.reason = "controller interrupted after cancellation committed".into();
        return;
    }
    result.lifecycle = Lifecycle::Failed;
    if result.checking == CheckingOutcome::Pending {
        result.checking = CheckingOutcome::Failed;
    }
    if result.failure_kind.is_none() {
        result.failure_kind = Some(FailureKind::ControllerRejected);
    }
    result.reason = "controller interrupted before completion".into();
}

fn append_store_tombstone(
    repo: &Path,
    result: &DelegationResult,
    tombstone_reason: &str,
) -> Result<(), String> {
    let mut store = VerificationStore::open_for_repo(repo).map_err(|e| e.to_string())?;
    let plan = store
        .ensure_plan(
            &result.task_id,
            &serde_json::json!({
                "task_id": result.task_id,
                "request_digest": result.request_digest,
            }),
        )
        .map_err(|e| e.to_string())?;
    let (next_slot, previous_receipt) = store
        .tombstone_slot_state(&result.task_id)
        .map_err(|e| e.to_string())?;
    let dto = result.to_consumer_dto(Some(u64::from(next_slot)), Vec::new());
    let tombstone_payload = serde_json::json!({
        "schema_version": result.schema_version,
        "plan_id": plan.plan_id,
        "plan_revision": plan.revision,
        "ref_slot": next_slot,
        "tombstone_reason": tombstone_reason,
        "previous_receipt_slot": previous_receipt.map(|(slot, _)| slot),
        "consumer_receipt": dto,
    });
    let mut edges = vec![EdgeSpec {
        child: EdgeEndpoint::Primary,
        parent: plan.plan_digest,
        kind: EdgeKind::DerivesFrom,
    }];
    let mut parent_bindings = Vec::new();
    if let Some((prev_slot, prev_digest)) = previous_receipt {
        edges.push(EdgeSpec {
            child: EdgeEndpoint::Primary,
            parent: prev_digest,
            kind: EdgeKind::PreviousReceipt,
        });
        parent_bindings.push(ParentBindingRequirement {
            job_id: result.task_id.clone(),
            slot: prev_slot,
            expected_digest: prev_digest,
        });
    }
    store
        .publish(&PublishRequest {
            job_id: result.task_id.clone(),
            plan_id: plan.plan_id,
            expected_plan_revision: plan.revision,
            expected_plan_digest: Some(plan.plan_digest),
            slot: next_slot,
            primary_kind: ObjectKind::Tombstone,
            primary_payload: tombstone_payload,
            extra_objects: Vec::new(),
            extra_bindings: Vec::new(),
            parent_bindings,
            edges,
            event_kind: EventKind::Tombstoned,
            event_detail: serde_json::json!({
                "role": "tombstone",
                "reason": tombstone_reason,
                "ref": next_slot,
            }),
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn load_result_unlocked(
    directory: &Path,
    task_id: &str,
) -> Result<Option<DelegationResult>, String> {
    let path = directory.join("result.json");
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io(error)),
    };
    let result = DelegationResult::from_json(&raw)?;
    if result.task_id != task_id {
        return Err("result task identity mismatch".into());
    }
    result.validate_persisted()?;
    Ok(Some(result))
}

pub fn try_load_result(repo: &Path, task_id: &str) -> Result<Option<DelegationResult>, String> {
    let repo = repository(repo)?;
    let directory = task_directory(&repo, task_id)?;
    let Some(mut result) = load_result_unlocked(&directory, task_id)? else {
        return Ok(None);
    };
    if result.lifecycle == Lifecycle::Running && !controller_active(&directory.join("active"))? {
        // Hold cleanup.lock across re-read, reconciliation, write, and tombstone
        // so recovery never clobbers a concurrent cleanup's cleaned_up = true.
        let _guard = ActiveTask::try_acquire(directory.join("cleanup.lock"))?;
        if let Some(mut fresh) = load_result_unlocked(&directory, task_id)? {
            if fresh.lifecycle == Lifecycle::Running
                && !controller_active(&directory.join("active"))?
            {
                let _ = claim_outcome(&directory, OutcomeClaim::Finish)?;
                reconcile_interrupted(&directory, &mut fresh);
                atomic_write(&directory.join("result.json"), &fresh.to_json())?;
                append_store_tombstone(&repo, &fresh, "controller_interrupted")?;
            }
            result = fresh;
        }
    }
    Ok(Some(result))
}

pub fn load_result(repo: &Path, task_id: &str) -> Result<DelegationResult, String> {
    try_load_result(repo, task_id)?
        .ok_or_else(|| format!("delegation result not found for task '{task_id}'"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingCancelStatus {
    Undone,
    AlreadyCancelled,
    AlreadyFinished,
    NotPending,
}

fn validate_active_task_for_cancel(repo: &Path, task_id: &str) -> Result<PathBuf, String> {
    let root = storage(repo)?;
    let directory = task_directory(repo, task_id)?;
    if !has_exact_task_dir(&root, task_id)? || !controller_active(&directory.join("active"))? {
        return Err("task is not active".into());
    }
    if let Ok(raw) = fs::read_to_string(directory.join("result.json")) {
        let result = DelegationResult::from_json(&raw)?;
        if result.task_id != task_id {
            return Err("result task identity mismatch".into());
        }
    }
    Ok(directory)
}

fn next_cancel_nonce() -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{}-{nanos}-{seq}", std::process::id())
}

pub fn cancel(repo: &Path, task_id: &str) -> Result<(), String> {
    let repo = repository(repo)?;
    let directory = validate_active_task_for_cancel(&repo, task_id)?;
    match claim_outcome(&directory, OutcomeClaim::Cancel)? {
        OutcomeClaim::Cancel => {
            write_cancel_requested(&directory)?;
            let _ = fs::remove_file(directory.join(CANCEL_PENDING_FILE));
            Ok(())
        }
        OutcomeClaim::Finish => Err("task already finished".into()),
    }
}

pub fn cancel_with_grace(repo: &Path, task_id: &str, grace_ms: u64) -> Result<(), String> {
    if grace_ms == 0 {
        return cancel(repo, task_id);
    }
    let repo = repository(repo)?;
    let directory = validate_active_task_for_cancel(&repo, task_id)?;
    if let Some(claim) = read_outcome_claim(&directory)? {
        return match claim {
            OutcomeClaim::Finish => Err("task already finished".into()),
            OutcomeClaim::Cancel => Err("cancel already committed".into()),
        };
    }
    let pending = directory.join(CANCEL_PENDING_FILE);
    let nonce = next_cancel_nonce();
    let payload = serde_json::json!({
        "nonce": nonce,
        "grace_ms": grace_ms,
    })
    .to_string();
    match publish_new_file(&pending, payload.as_bytes()) {
        Ok(()) => {
            if let Some(claim) = read_outcome_claim(&directory)? {
                let matches_caller = fs::read_to_string(&pending)
                    .ok()
                    .and_then(|raw| parse_pending_cancel(&raw))
                    .is_some_and(|(existing_nonce, _)| existing_nonce == nonce);
                if matches_caller {
                    let _ = fs::remove_file(&pending);
                    let _ = sync_parent(&pending);
                }
                return match claim {
                    OutcomeClaim::Finish => Err("task already finished".into()),
                    OutcomeClaim::Cancel => Err("cancel already committed".into()),
                };
            }
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err("cancel is already pending".into())
        }
        Err(error) => Err(io(error)),
    }
}

pub fn clear_pending_cancel(repo: &Path, task_id: &str) -> Result<PendingCancelStatus, String> {
    let repo = repository(repo)?;
    let root = storage(&repo)?;
    let directory = task_directory(&repo, task_id)?;
    if !has_exact_task_dir(&root, task_id)? {
        return Ok(PendingCancelStatus::NotPending);
    }
    let pending_path = directory.join(CANCEL_PENDING_FILE);
    let promoting_path = directory.join(CANCEL_PROMOTING_FILE);
    let mut removed = match fs::remove_file(&pending_path) {
        Ok(()) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(io(error)),
    };
    let deadline = Instant::now() + Duration::from_millis(500);
    loop {
        match read_outcome_claim(&directory)? {
            Some(OutcomeClaim::Cancel) => return Ok(PendingCancelStatus::AlreadyCancelled),
            Some(OutcomeClaim::Finish) => return Ok(PendingCancelStatus::AlreadyFinished),
            None => {}
        }
        if removed {
            return Ok(PendingCancelStatus::Undone);
        }
        match fs::remove_file(&pending_path) {
            Ok(()) => {
                removed = true;
                continue;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io(error)),
        }
        if !promoting_path.exists() {
            return match read_outcome_claim(&directory)? {
                Some(OutcomeClaim::Cancel) => Ok(PendingCancelStatus::AlreadyCancelled),
                Some(OutcomeClaim::Finish) => Ok(PendingCancelStatus::AlreadyFinished),
                None => match fs::remove_file(&pending_path) {
                    Ok(()) => Ok(PendingCancelStatus::Undone),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        Ok(PendingCancelStatus::NotPending)
                    }
                    Err(error) => Err(io(error)),
                },
            };
        }
        if Instant::now() >= deadline {
            return match read_outcome_claim(&directory)? {
                Some(OutcomeClaim::Cancel) => Ok(PendingCancelStatus::AlreadyCancelled),
                Some(OutcomeClaim::Finish) => Ok(PendingCancelStatus::AlreadyFinished),
                None => Err("cancel promotion still in progress; retry".into()),
            };
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableTaskResult {
    pub task_id: String,
    pub error: String,
}

pub fn list_results_with_errors(
    repo: &Path,
) -> Result<(Vec<DelegationResult>, Vec<UnreadableTaskResult>), String> {
    let repo = repository(repo)?;
    let root = storage(&repo)?;
    if !root.exists() {
        return Ok((vec![], vec![]));
    }
    let mut results = vec![];
    let mut unreadable = vec![];
    for entry in fs::read_dir(root).map_err(io)? {
        let entry = entry.map_err(io)?;
        let task = entry.file_name().to_string_lossy().into_owned();
        if TaskId::parse(&task).is_err() || !entry.path().join("result.json").is_file() {
            continue;
        }
        match load_result(&repo, &task) {
            Ok(result) => results.push(result),
            Err(error) => unreadable.push(UnreadableTaskResult {
                task_id: task,
                error,
            }),
        }
    }
    results.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    unreadable.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    Ok((results, unreadable))
}

pub fn list_results(repo: &Path) -> Result<Vec<DelegationResult>, String> {
    list_results_with_errors(repo).map(|(results, _)| results)
}

const CLEANUP_INTENT_FILE: &str = "cleanup_intent.json";
const CLEANUP_TOKEN_FILE: &str = ".verity-cleanup-token";
const PENDING_CANDIDATE_FILE: &str = "pending-candidate-commit";

pub(super) fn write_pending_candidate(directory: &Path, commit: &CommitOid) -> Result<(), String> {
    atomic_write(&directory.join(PENDING_CANDIDATE_FILE), commit.as_str())
}

fn read_pending_candidate(directory: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(directory.join(PENDING_CANDIDATE_FILE)) {
        Ok(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                Ok(Some(trimmed.to_owned()))
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(io(error)),
    }
}

pub(super) fn clear_pending_candidate(directory: &Path) -> Result<(), String> {
    match fs::remove_file(directory.join(PENDING_CANDIDATE_FILE)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io(error)),
    }
}

fn generate_cleanup_token(task_id: &str, expected_candidate: &str) -> String {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    SpecDigest::of_spec(&format!(
        "{task_id}\n{expected_candidate}\n{}\n{nanos}\n{seq}",
        std::process::id()
    ))
    .to_hex()
}

fn write_cleanup_intent(
    path: &Path,
    expected_candidate: &str,
    expected_path: &Path,
    token: &str,
) -> Result<(), String> {
    let payload = serde_json::to_string_pretty(&serde_json::json!({
        "expected_candidate": expected_candidate,
        "expected_path": expected_path.to_string_lossy(),
        "token": token,
    }))
    .map_err(|e| e.to_string())?;
    atomic_write(path, &payload)
}

fn cleanup_intent_token(
    path: &Path,
    expected_candidate: &str,
    expected_path: &Path,
) -> Result<Option<String>, String> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io(error)),
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Ok(None);
    };
    let matches = parsed
        .get("expected_candidate")
        .and_then(serde_json::Value::as_str)
        == Some(expected_candidate)
        && parsed
            .get("expected_path")
            .and_then(serde_json::Value::as_str)
            == Some(expected_path.to_string_lossy().as_ref());
    if !matches {
        return Ok(None);
    }
    Ok(parsed
        .get("token")
        .and_then(serde_json::Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_owned))
}

fn cleanup_token_matches(worktree: &Path, expected_token: &str) -> Result<bool, String> {
    let token_path = worktree.join(CLEANUP_TOKEN_FILE);
    match fs::symlink_metadata(&token_path) {
        Ok(meta) if meta.file_type().is_file() => {}
        Ok(_) => return Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(io(error)),
    }
    let actual = fs::read_to_string(&token_path).map_err(io)?;
    Ok(actual.trim() == expected_token)
}

fn worktree_is_registered(repo: &Path, canonical_worktree: &Path) -> Result<bool, String> {
    let output = git::run_git(repo, &["worktree", "list", "--porcelain", "-z"]).map_err(ge)?;
    if !output.status.success() {
        return Err(format!(
            "git worktree list failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    for entry in output.stdout.split(|&b| b == 0) {
        let Some(raw_path) = entry.strip_prefix(b"worktree ") else {
            continue;
        };
        let Ok(path_str) = std::str::from_utf8(raw_path) else {
            continue;
        };
        let candidate = Path::new(path_str);
        let normalized = candidate
            .canonicalize()
            .map(|p| checks::external_native_path(&p))
            .unwrap_or_else(|_| checks::external_native_path(candidate));
        if normalized == canonical_worktree {
            return Ok(true);
        }
    }
    Ok(false)
}

pub fn cleanup(
    repo: &Path,
    task_id: &str,
    expected_candidate: &str,
) -> Result<DelegationResult, String> {
    let repo = repository(repo)?;
    let task = TaskId::parse(task_id).map_err(|e| e.to_string())?;
    let candidate_reference = candidate_ref_for(&task);
    let expected = CommitOid::parse(expected_candidate).map_err(|e| e.to_string())?;
    let directory = task_dir(&repo, &task)?;
    if !directory.is_dir() {
        return Err(format!("delegation result not found for task '{task_id}'"));
    }
    let _guard = ActiveTask::try_acquire(directory.join("cleanup.lock"))?;
    let active = directory.join("active");
    if controller_active(&active)? {
        return Err("refusing cleanup of active or interrupted-unknown worker".into());
    }
    let mut result = load_result_unlocked(&directory, task.as_str())?
        .ok_or_else(|| format!("delegation result not found for task '{task_id}'"))?;
    let pending_candidate = read_pending_candidate(&directory)?;
    if result.candidate_commit.as_deref() != Some(expected_candidate)
        && pending_candidate.as_deref() != Some(expected_candidate)
    {
        return Err("cleanup candidate identity mismatch".into());
    }
    if result.cleaned_up {
        return Ok(result);
    }
    let worktree = PathBuf::from(
        result
            .worktree_path
            .as_ref()
            .ok_or("audit has no worker worktree to clean")?,
    );
    let expected_path = repo.join(".verity/worktrees").join(task.as_str());
    if worktree != expected_path {
        return Err("refusing unknown or redirected worker path".into());
    }
    let intent_path = directory.join(CLEANUP_INTENT_FILE);
    let ref_present = match fs::symlink_metadata(&worktree) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err("refusing unknown or redirected worker path".into());
            }
            let canonical_worktree =
                checks::external_native_path(&worktree.canonicalize().map_err(io)?);
            if canonical_worktree != expected_path {
                return Err("refusing unknown or redirected worker path".into());
            }
            let intent_token =
                cleanup_intent_token(&intent_path, expected_candidate, &canonical_worktree)?;
            let token_matches = match &intent_token {
                Some(token) => cleanup_token_matches(&worktree, token)?,
                None => false,
            };
            let git_missing_or_stale_file = match fs::symlink_metadata(worktree.join(".git")) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
                Ok(meta) => meta.file_type().is_file(),
                Err(error) => return Err(io(error)),
            };
            if token_matches
                && git_missing_or_stale_file
                && !worktree_is_registered(&repo, &canonical_worktree)?
            {
                let ref_present = match git::read_ref(&repo, &candidate_reference).map_err(ge)? {
                    Some(actual) if actual == expected => true,
                    Some(_) => return Err("cleanup candidate ref or worker HEAD changed".into()),
                    None => false,
                };
                fs::remove_dir_all(&worktree).map_err(io)?;
                ref_present
            } else {
                if checks::external_native_path(
                    &git::git_common_dir(&worktree)
                        .map_err(ge)?
                        .canonicalize()
                        .map_err(io)?,
                ) != checks::external_native_path(
                    &git::git_common_dir(&repo)
                        .map_err(ge)?
                        .canonicalize()
                        .map_err(io)?,
                ) {
                    return Err("worker belongs to a different repository".into());
                }
                if git::read_ref(&worktree, "HEAD").map_err(ge)?.as_ref() != Some(&expected)
                    || git::read_ref(&repo, &candidate_reference)
                        .map_err(ge)?
                        .as_ref()
                        != Some(&expected)
                {
                    return Err("cleanup candidate ref or worker HEAD changed".into());
                }
                let status = git::run_git(
                    &worktree,
                    &[
                        "status",
                        "--porcelain=v1",
                        "--untracked-files=all",
                        "--ignored=matching",
                    ],
                )
                .map_err(ge)?;
                let only_cleanup_token = token_matches
                    && status.stdout == format!("?? {CLEANUP_TOKEN_FILE}\n").as_bytes();
                if !status.status.success() || (!status.stdout.is_empty() && !only_cleanup_token) {
                    return Err("refusing cleanup of dirty worker, including ignored files".into());
                }
                let token = intent_token
                    .filter(|_| token_matches)
                    .unwrap_or_else(|| generate_cleanup_token(task.as_str(), expected_candidate));
                write_cleanup_intent(
                    &intent_path,
                    expected_candidate,
                    &canonical_worktree,
                    &token,
                )?;
                atomic_write(&worktree.join(CLEANUP_TOKEN_FILE), &token)?;
                git::remove_worktree(&repo, &worktree).map_err(ge)?;
                true
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match git::read_ref(&repo, &candidate_reference).map_err(ge)? {
                Some(actual) if actual == expected => true,
                Some(_) => return Err("cleanup candidate ref or worker HEAD changed".into()),
                None => false,
            }
        }
        Err(error) => return Err(io(error)),
    };
    if ref_present {
        let output = git::run_git(
            &repo,
            &["update-ref", "-d", &candidate_reference, expected_candidate],
        )
        .map_err(ge)?;
        if !output.status.success() {
            return Err("candidate ref changed during cleanup; record retained".into());
        }
    }
    result.cleaned_up = true;
    if result.lifecycle == Lifecycle::Running {
        let _ = claim_outcome(&directory, OutcomeClaim::Finish)?;
        reconcile_interrupted(&directory, &mut result);
    }
    atomic_write(&directory.join("result.json"), &result.to_json())?;
    append_store_tombstone(&repo, &result, "cleaned_up")?;
    let _ = clear_pending_candidate(&directory);
    match fs::remove_file(active) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io(error)),
    }
    match fs::remove_file(&intent_path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(io(error)),
    }
    Ok(result)
}

fn extract_tool_output_text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Object(_) => {
            if let Some(content) = value.get("content") {
                match content {
                    serde_json::Value::String(s) => return Some(s.clone()),
                    serde_json::Value::Array(blocks) => {
                        let mut parts = Vec::new();
                        for block in blocks {
                            if let Some(s) = block.as_str() {
                                parts.push(s.to_string());
                            } else if block.is_object() {
                                let is_text = matches!(
                                    block.get("type").and_then(serde_json::Value::as_str),
                                    Some("text") | None
                                );
                                if is_text {
                                    if let Some(text) = block
                                        .get("text")
                                        .or_else(|| block.get("content"))
                                        .and_then(serde_json::Value::as_str)
                                    {
                                        parts.push(text.to_string());
                                    }
                                }
                            }
                        }
                        if !parts.is_empty() {
                            return Some(parts.join("\n"));
                        }
                    }
                    _ => {}
                }
            }
            for key in ["output", "text", "error", "message"] {
                if let Some(s) = value.get(key).and_then(serde_json::Value::as_str) {
                    return Some(s.to_string());
                }
            }
            Some(value.to_string())
        }
        other => Some(other.to_string()),
    }
}

fn opt_i32_from_obj(value: &serde_json::Value, keys: &[&str]) -> Option<i32> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(serde_json::Value::as_i64)
            .and_then(|n| i32::try_from(n).ok())
    })
}

fn extract_tool_exit_code(value: &serde_json::Value) -> Option<i32> {
    const KEYS: &[&str] = &["exitCode", "exit_code"];
    if let Some(code) = opt_i32_from_obj(value, KEYS) {
        return Some(code);
    }
    for container in ["details", "metadata"] {
        if let Some(nested) = value.get(container) {
            if let Some(code) = opt_i32_from_obj(nested, KEYS) {
                return Some(code);
            }
        }
    }
    for wrapper in ["result", "output", "partialResult", "partial_result"] {
        if let Some(wrapped) = value.get(wrapper) {
            if let Some(code) = opt_i32_from_obj(wrapped, KEYS) {
                return Some(code);
            }
            for container in ["details", "metadata"] {
                if let Some(nested) = wrapped.get(container) {
                    if let Some(code) = opt_i32_from_obj(nested, KEYS) {
                        return Some(code);
                    }
                }
            }
        }
    }
    None
}

fn apply_tool_result_fields(
    target: &mut serde_json::Value,
    raw_result: Option<serde_json::Value>,
    output: Option<String>,
    is_error: bool,
    exit_code: Option<i32>,
) {
    let Some(obj) = target.as_object_mut() else {
        return;
    };
    let already_error = obj
        .get("is_error")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    obj.insert(
        "is_error".to_string(),
        serde_json::Value::Bool(already_error || is_error),
    );
    if let Some(code) = exit_code {
        if !obj.contains_key("exit_code") {
            obj.insert("exit_code".to_string(), serde_json::json!(code));
        }
    }
    if let Some(res) = raw_result {
        if obj.get("result").is_none_or(serde_json::Value::is_null) {
            obj.insert("result".to_string(), res);
        }
    }
    if let Some(out) = output {
        if obj
            .get("output")
            .and_then(serde_json::Value::as_str)
            .is_none_or(str::is_empty)
        {
            obj.insert("output".to_string(), serde_json::Value::String(out));
        }
    }
}

pub(super) struct TranscriptBuilder {
    task_id: String,
    prompt: String,
    entries: Vec<serde_json::Value>,
    tool_call_indices: std::collections::BTreeMap<String, usize>,
    pending_thinking: String,
    pending_text: String,
    saw_assistant_text: bool,
}

impl TranscriptBuilder {
    pub(super) fn new(task_id: &str, prompt: &str) -> Self {
        Self {
            task_id: task_id.to_string(),
            prompt: prompt.to_string(),
            entries: Vec::new(),
            tool_call_indices: std::collections::BTreeMap::new(),
            pending_thinking: String::new(),
            pending_text: String::new(),
            saw_assistant_text: false,
        }
    }

    fn flush_buffers(&mut self) {
        if !self.pending_thinking.is_empty() {
            self.entries.push(serde_json::json!({
                "kind": "thinking",
                "text": std::mem::take(&mut self.pending_thinking),
            }));
        }
        if !self.pending_text.is_empty() {
            self.saw_assistant_text = true;
            self.entries.push(serde_json::json!({
                "kind": "assistant",
                "text": std::mem::take(&mut self.pending_text),
            }));
        }
    }

    fn record_tool_call(&mut self, value: &serde_json::Value) {
        let id = value
            .get("toolCallId")
            .or_else(|| value.get("tool_call_id"))
            .or_else(|| value.get("id"))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty());
        let name = value
            .get("toolName")
            .or_else(|| value.get("tool_name"))
            .or_else(|| value.get("name"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        let arguments = value
            .get("arguments")
            .or_else(|| value.get("args"))
            .or_else(|| value.get("input"))
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        if let Some(call_id) = id {
            if let Some(&idx) = self.tool_call_indices.get(call_id) {
                if let Some(obj) = self.entries[idx].as_object_mut() {
                    if obj.get("arguments").is_none_or(serde_json::Value::is_null)
                        && !arguments.is_null()
                    {
                        obj.insert("arguments".to_string(), arguments);
                    }
                    if obj.get("name").and_then(serde_json::Value::as_str) == Some("unknown")
                        && name != "unknown"
                    {
                        obj.insert("name".to_string(), serde_json::json!(name));
                    }
                }
                return;
            }
        }
        let idx = self.entries.len();
        self.entries.push(serde_json::json!({
            "kind": "tool_call",
            "id": id,
            "name": name,
            "arguments": arguments,
        }));
        if let Some(call_id) = id {
            self.tool_call_indices.insert(call_id.to_string(), idx);
        }
    }

    fn record_tool_result(&mut self, value: &serde_json::Value) {
        let id = value
            .get("toolCallId")
            .or_else(|| value.get("tool_call_id"))
            .or_else(|| value.get("id"))
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty());
        let name = value
            .get("toolName")
            .or_else(|| value.get("tool_name"))
            .or_else(|| value.get("name"))
            .and_then(serde_json::Value::as_str)
            .unwrap_or("unknown");
        let exit_code = extract_tool_exit_code(value);
        let raw_is_error = value
            .get("isError")
            .or_else(|| value.get("is_error"))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let is_error = raw_is_error || exit_code.is_some_and(|code| code != 0);
        let raw_result = value
            .get("result")
            .or_else(|| value.get("output"))
            .or_else(|| value.get("content"))
            .or_else(|| value.get("error"))
            .filter(|v| !v.is_null())
            .cloned();
        let output = value
            .get("result")
            .and_then(extract_tool_output_text)
            .or_else(|| value.get("output").and_then(extract_tool_output_text))
            .or_else(|| value.get("content").and_then(extract_tool_output_text))
            .or_else(|| value.get("error").and_then(extract_tool_output_text));

        if let Some(call_id) = id {
            if let Some(&idx) = self.tool_call_indices.get(call_id) {
                if let Some(obj) = self.entries[idx].as_object_mut() {
                    if obj.get("name").and_then(serde_json::Value::as_str) == Some("unknown")
                        && name != "unknown"
                    {
                        obj.insert("name".to_string(), serde_json::json!(name));
                    }
                }
                apply_tool_result_fields(
                    &mut self.entries[idx],
                    raw_result,
                    output,
                    is_error,
                    exit_code,
                );
                return;
            }
        }

        let mut entry = serde_json::json!({
            "kind": "tool_result",
            "id": id,
            "name": name,
        });
        apply_tool_result_fields(&mut entry, raw_result, output, is_error, exit_code);
        let idx = self.entries.len();
        self.entries.push(entry);
        if let Some(call_id) = id {
            self.tool_call_indices.insert(call_id.to_string(), idx);
        }
    }

    fn push_assistant_content(&mut self, content: &[serde_json::Value]) {
        for part in content {
            match part.get("type").and_then(serde_json::Value::as_str) {
                Some("thinking") => {
                    if let Some(text) = part
                        .get("thinking")
                        .or_else(|| part.get("text"))
                        .and_then(serde_json::Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        self.entries
                            .push(serde_json::json!({ "kind": "thinking", "text": text }));
                    }
                }
                Some("text") => {
                    if let Some(text) = part
                        .get("text")
                        .and_then(serde_json::Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        self.saw_assistant_text = true;
                        self.entries
                            .push(serde_json::json!({ "kind": "assistant", "text": text }));
                    }
                }
                Some("toolCall" | "tool_call" | "tool_use") => {
                    self.record_tool_call(part);
                }
                _ => {}
            }
        }
    }

    pub(super) fn push_line(&mut self, line: &str) -> bool {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return false;
        }
        let Ok(event) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            return false;
        };
        let Some(event_type) = event.get("type").and_then(serde_json::Value::as_str) else {
            return false;
        };
        match event_type {
            "agent_start" | "message_start" => {
                self.flush_buffers();
                false
            }
            "message_update" => {
                if let Some(ame) = event.get("assistantMessageEvent") {
                    match ame.get("type").and_then(serde_json::Value::as_str) {
                        Some("text_delta") => {
                            if let Some(delta) = ame
                                .get("delta")
                                .or_else(|| ame.get("text"))
                                .and_then(serde_json::Value::as_str)
                            {
                                self.pending_text.push_str(delta);
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(delta) = ame
                                .get("delta")
                                .or_else(|| ame.get("text"))
                                .and_then(serde_json::Value::as_str)
                            {
                                self.pending_thinking.push_str(delta);
                            }
                        }
                        _ => {}
                    }
                } else if let Some(delta) = event.get("delta").and_then(serde_json::Value::as_str) {
                    self.pending_text.push_str(delta);
                }
                false
            }
            "message_end" => {
                if let Some(message) = event.get("message") {
                    match message.get("role").and_then(serde_json::Value::as_str) {
                        Some("assistant") => {
                            if let Some(content) =
                                message.get("content").and_then(serde_json::Value::as_array)
                            {
                                self.pending_thinking.clear();
                                self.pending_text.clear();
                                self.push_assistant_content(content);
                            } else {
                                self.flush_buffers();
                            }
                        }
                        Some("toolResult" | "tool_result" | "tool") => {
                            self.flush_buffers();
                            self.record_tool_result(message);
                        }
                        _ => {}
                    }
                }
                true
            }
            "tool_call" | "tool_execution_start" => {
                self.flush_buffers();
                self.record_tool_call(&event);
                true
            }
            "tool_execution_end" | "tool_result" => {
                self.flush_buffers();
                self.record_tool_result(&event);
                true
            }
            "agent_end" => {
                self.flush_buffers();
                if let Some(messages) = event.get("messages").and_then(serde_json::Value::as_array)
                {
                    let replay_assistant = !self.saw_assistant_text;
                    for message in messages {
                        match message.get("role").and_then(serde_json::Value::as_str) {
                            Some("assistant") if replay_assistant => {
                                if let Some(content) =
                                    message.get("content").and_then(serde_json::Value::as_array)
                                {
                                    self.push_assistant_content(content);
                                }
                            }
                            Some("toolResult" | "tool_result" | "tool") => {
                                self.record_tool_result(message);
                            }
                            _ => {}
                        }
                    }
                }
                true
            }
            "agent_settled" => {
                self.flush_buffers();
                if !self.saw_assistant_text {
                    if let Some(summary) = event
                        .get("summary")
                        .and_then(serde_json::Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        self.saw_assistant_text = true;
                        self.entries
                            .push(serde_json::json!({ "kind": "assistant", "text": summary }));
                    }
                }
                true
            }
            _ => false,
        }
    }

    pub(super) fn render(&self, worked_duration_secs: f64) -> String {
        let mut entries = self.entries.clone();
        if !self.pending_thinking.is_empty() {
            entries.push(serde_json::json!({
                "kind": "thinking",
                "text": self.pending_thinking,
            }));
        }
        if !self.pending_text.is_empty() {
            entries.push(serde_json::json!({
                "kind": "assistant",
                "text": self.pending_text,
            }));
        }
        let rounded_secs = (worked_duration_secs.max(0.0) * 1000.0).round() / 1000.0;
        serde_json::to_string_pretty(&serde_json::json!({
            "schema_version": 1,
            "task_id": self.task_id,
            "prompt": self.prompt,
            "worked_duration_secs": rounded_secs,
            "entries": entries,
        }))
        .unwrap_or_else(|_| "{}".to_string())
    }
}

#[cfg(test)]
pub(super) fn build_worker_transcript(
    task_id: &str,
    prompt: &str,
    raw_jsonl: &str,
    worked_duration_secs: f64,
) -> String {
    let mut builder = TranscriptBuilder::new(task_id, prompt);
    for line in raw_jsonl.lines() {
        builder.push_line(line);
    }
    builder.render(worked_duration_secs)
}

pub fn load_transcript(repo: &Path, task_id: &str) -> Result<Option<serde_json::Value>, String> {
    let repo = repository(repo)?;
    let path = task_directory(&repo, task_id)?.join("transcript.json");
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io(error)),
    };
    let parsed: serde_json::Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    Ok(Some(parsed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            loop {
                let unique = NEXT.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir().join(format!(
                    "verity-storage-cleanup-{}-{unique}-{label}",
                    std::process::id()
                ));
                match fs::create_dir(&path) {
                    Ok(()) => return Self(path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("create {}: {error}", path.display()),
                }
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn setup_partial_removal_fixture(
        label: &str,
        task_name: &str,
        write_intent: bool,
    ) -> (TempDir, PathBuf, PathBuf, PathBuf, CommitOid, String) {
        let temp = TempDir::new(label);
        let repo = temp.0.join("repo");
        fs::create_dir(&repo).unwrap();
        assert!(git::run_git(&repo, &["init", "-b", "main"])
            .unwrap()
            .status
            .success());
        fs::write(
            repo.join(".gitignore"),
            ".verity/
",
        )
        .unwrap();
        fs::write(
            repo.join("file.txt"),
            "base
",
        )
        .unwrap();
        let base = git::commit_worktree_changes(&repo, "base").unwrap();

        let repo = repository(&repo).unwrap();
        let task = TaskId::parse(task_name).unwrap();
        let worktree = repo.join(".verity/worktrees").join(task.as_str());
        git::create_worktree(&repo, &worktree, &task, &base).unwrap();
        fs::write(
            worktree.join("file.txt"),
            "candidate
",
        )
        .unwrap();
        let candidate = git::commit_worktree_changes(&worktree, "candidate").unwrap();

        let candidate_ref = candidate_ref_for(&task);
        git::update_ref_cas(&repo, &candidate_ref, &candidate, None).unwrap();

        let directory = task_dir(&repo, &task).unwrap();
        private_directory(&directory).unwrap();
        let result = DelegationResult {
            schema_version: verity_core::delegation::SCHEMA_VERSION,
            task_id: task.as_str().into(),
            mode: "unchecked".into(),
            lifecycle: Lifecycle::Completed,
            checking: CheckingOutcome::NotChecked,
            reason: "unchecked complete".into(),
            provider: "openai".into(),
            model: "gpt-5".into(),
            thinking: None,
            worktree_path: Some(worktree.to_string_lossy().into_owned()),
            base_commit: Some(base.as_str().into()),
            candidate_commit: Some(candidate.as_str().into()),
            checked_commit: None,
            request_digest: "0".repeat(64),
            checks: vec![],
            evidence: vec![],
            summary: String::new(),
            elapsed_ms: 0,
            tool_calls: 0,
            claim_limits: vec![],
            cleaned_up: false,
            failure_kind: None,
            phase: None,
        };
        atomic_write(&directory.join("result.json"), &result.to_json()).unwrap();

        let intent_path = directory.join(CLEANUP_INTENT_FILE);
        if write_intent {
            let canonical_worktree =
                checks::external_native_path(&worktree.canonicalize().unwrap());
            let token = generate_cleanup_token(task.as_str(), candidate.as_str());
            atomic_write(&worktree.join(CLEANUP_TOKEN_FILE), &token).unwrap();
            write_cleanup_intent(
                &intent_path,
                candidate.as_str(),
                &canonical_worktree,
                &token,
            )
            .unwrap();
        }

        fs::remove_file(worktree.join(".git")).unwrap();
        let admin_dir = git::git_common_dir(&repo)
            .unwrap()
            .join("worktrees")
            .join(task.as_str());
        if admin_dir.exists() {
            fs::remove_dir_all(&admin_dir).unwrap();
        }
        fs::write(
            worktree.join("remnant.txt"),
            "locked-during-first-attempt\n",
        )
        .unwrap();

        (temp, repo, worktree, intent_path, candidate, candidate_ref)
    }

    #[test]
    fn cleanup_retries_after_partial_worktree_removal_with_matching_intent() {
        for (label, task_name, leave_stale_git_file) in [
            ("retry-ok", "partial-retry", false),
            ("retry-stale-git", "partial-stale-git", true),
        ] {
            let (_temp, repo, worktree, intent_path, candidate, candidate_ref) =
                setup_partial_removal_fixture(label, task_name, true);
            if leave_stale_git_file {
                fs::write(worktree.join(".git"), "gitdir: /nonexistent/stale\n").unwrap();
            }

            let cleaned = cleanup(&repo, task_name, candidate.as_str()).unwrap();
            assert!(cleaned.cleaned_up, "{label}");
            assert!(!worktree.exists(), "{label}");
            assert!(!intent_path.exists(), "{label}");
            assert_eq!(
                git::read_ref(&repo, &candidate_ref).unwrap(),
                None,
                "{label}"
            );
        }
    }

    #[test]
    fn cleanup_partial_removal_retry_rejects_mismatched_candidate_ref_or_token() {
        let (_temp, repo, worktree, intent_path, candidate, candidate_ref) =
            setup_partial_removal_fixture("retry-mismatch", "partial-mismatch", true);

        let other = git::read_ref(&repo, "HEAD").unwrap().unwrap();
        assert_ne!(other, candidate);
        git::update_ref_cas(&repo, &candidate_ref, &other, Some(&candidate)).unwrap();

        let err = cleanup(&repo, "partial-mismatch", candidate.as_str()).unwrap_err();
        assert!(
            err.contains("cleanup candidate ref or worker HEAD changed"),
            "{err}"
        );
        assert!(worktree.exists());
        assert!(intent_path.exists());

        for (label, task, with_intent, corrupt_token) in [
            ("retry-bad-token", "partial-bad-token", true, true),
            ("retry-no-intent", "partial-no-intent", false, false),
        ] {
            let (_t, r, wt, _intent, cand, _rref) =
                setup_partial_removal_fixture(label, task, with_intent);
            if corrupt_token {
                fs::write(wt.join(CLEANUP_TOKEN_FILE), "wrong-token").unwrap();
            }
            assert!(cleanup(&r, task, cand.as_str()).is_err(), "{label}");
            assert!(wt.exists(), "{label}");
        }
    }

    #[test]
    fn cancel_enforces_exact_case_and_load_reconciles_dead_running_tasks() {
        let (_temp, repo, _worktree, _intent_path, candidate, _candidate_ref) =
            setup_partial_removal_fixture("cancel-reconcile", "TaskCase", false);
        let dir = task_dir(&repo, &TaskId::parse("TaskCase").unwrap()).unwrap();

        let mut running = load_result(&repo, "TaskCase").unwrap();
        running.lifecycle = Lifecycle::Running;
        running.checking = CheckingOutcome::Pending;
        atomic_write(&dir.join("result.json"), &running.to_json()).unwrap();
        let active = ActiveTask::acquire_new(dir.join("active")).unwrap();

        assert_eq!(
            load_result(&repo, "TaskCase").unwrap().lifecycle,
            Lifecycle::Running
        );
        assert!(cancel(&repo, "taskcase").is_err());
        assert!(!dir.join("cancel-requested").exists());
        cancel(&repo, "TaskCase").unwrap();
        assert!(dir.join("cancel-requested").is_file());

        drop(active);
        let loaded = load_result(&repo, "TaskCase").unwrap();
        assert_eq!(loaded.lifecycle, Lifecycle::Cancelled);
        assert_eq!(loaded.checking, CheckingOutcome::Failed);
        assert!(loaded.reason.contains("interrupted"), "{}", loaded.reason);
        assert_eq!(loaded.candidate_commit.as_deref(), Some(candidate.as_str()));
        let listed = list_results(&repo).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].lifecycle, Lifecycle::Cancelled);
    }

    #[test]
    fn reconcile_interrupted_respects_committed_outcome_claim() {
        let (_temp, repo, _worktree, _intent_path, _candidate, _candidate_ref) =
            setup_partial_removal_fixture("reconcile-claim", "ClaimTask", false);
        let dir = task_dir(&repo, &TaskId::parse("ClaimTask").unwrap()).unwrap();

        let mut running = load_result(&repo, "ClaimTask").unwrap();
        running.lifecycle = Lifecycle::Running;
        running.checking = CheckingOutcome::Pending;

        // Without cancel markers, interrupted running tasks become Failed.
        let mut without_cancel = running.clone();
        reconcile_interrupted(&dir, &mut without_cancel);
        assert_eq!(without_cancel.lifecycle, Lifecycle::Failed);
        assert_eq!(without_cancel.checking, CheckingOutcome::Failed);
        assert_eq!(without_cancel.failure_kind, Some(FailureKind::ControllerRejected));

        // With outcome-claim=cancel alone (no cancel-requested file), Cancelled wins.
        claim_outcome(&dir, OutcomeClaim::Cancel).unwrap();
        assert!(!dir.join(CANCEL_REQUESTED_FILE).exists());
        let mut with_claim = running;
        reconcile_interrupted(&dir, &mut with_claim);
        assert_eq!(with_claim.lifecycle, Lifecycle::Cancelled);
        assert_eq!(with_claim.checking, CheckingOutcome::Failed);
    }

    #[test]
    fn clear_pending_cancel_enforces_exact_case() {
        let (_temp, repo, _worktree, _intent_path, _candidate, _candidate_ref) =
            setup_partial_removal_fixture("clear-case", "ExactTask", false);
        let dir = task_dir(&repo, &TaskId::parse("ExactTask").unwrap()).unwrap();
        let pending = dir.join(CANCEL_PENDING_FILE);
        publish_new_file(&pending, br#"{"nonce":"n1","grace_ms":5000}"#).unwrap();

        assert_eq!(
            clear_pending_cancel(&repo, "exacttask").unwrap(),
            PendingCancelStatus::NotPending
        );
        assert!(pending.is_file());

        assert_eq!(
            clear_pending_cancel(&repo, "ExactTask").unwrap(),
            PendingCancelStatus::Undone
        );
        assert!(!pending.exists());
    }

    #[test]
    fn try_load_result_claims_finish_on_interrupted_running_task() {
        let (_temp, repo, _worktree, _intent_path, _candidate, _candidate_ref) =
            setup_partial_removal_fixture("load-claim-finish", "InterruptedClaim", false);
        let dir = task_dir(&repo, &TaskId::parse("InterruptedClaim").unwrap()).unwrap();

        let mut running = load_result(&repo, "InterruptedClaim").unwrap();
        running.lifecycle = Lifecycle::Running;
        running.checking = CheckingOutcome::Pending;
        atomic_write(&dir.join("result.json"), &running.to_json()).unwrap();

        let loaded = try_load_result(&repo, "InterruptedClaim").unwrap().unwrap();
        assert_eq!(loaded.lifecycle, Lifecycle::Failed);
        assert_eq!(
            read_outcome_claim(&dir).unwrap(),
            Some(OutcomeClaim::Finish)
        );
        assert_eq!(
            claim_outcome(&dir, OutcomeClaim::Cancel).unwrap(),
            OutcomeClaim::Finish
        );
    }

    #[test]
    fn clear_pending_cancel_waits_for_cancel_promoting_resolution() {
        // Restored cancel-pending resolves to Undone.
        let (_temp, repo, _worktree, _intent_path, _candidate, _candidate_ref) =
            setup_partial_removal_fixture("undo-restore", "UndoRestore", false);
        let dir = task_dir(&repo, &TaskId::parse("UndoRestore").unwrap()).unwrap();
        let promoting = dir.join(CANCEL_PROMOTING_FILE);
        let pending = dir.join(CANCEL_PENDING_FILE);
        publish_new_file(&promoting, br#"{"nonce":"n1","grace_ms":5000}"#).unwrap();

        let promoting_t = promoting.clone();
        let pending_t = pending.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            fs::rename(&promoting_t, &pending_t).unwrap();
        });
        assert_eq!(
            clear_pending_cancel(&repo, "UndoRestore").unwrap(),
            PendingCancelStatus::Undone
        );
        handle.join().unwrap();
        assert!(!pending.exists());

        // Committed outcome-claim resolves to AlreadyCancelled.
        let (_temp2, repo2, _wt2, _intent2, _cand2, _ref2) =
            setup_partial_removal_fixture("undo-commit", "UndoCommit", false);
        let dir2 = task_dir(&repo2, &TaskId::parse("UndoCommit").unwrap()).unwrap();
        let promoting2 = dir2.join(CANCEL_PROMOTING_FILE);
        publish_new_file(&promoting2, br#"{"nonce":"n2","grace_ms":5000}"#).unwrap();

        let dir2_t = dir2.clone();
        let promoting2_t = promoting2.clone();
        let handle2 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            claim_outcome(&dir2_t, OutcomeClaim::Cancel).unwrap();
            let _ = fs::remove_file(&promoting2_t);
        });
        assert_eq!(
            clear_pending_cancel(&repo2, "UndoCommit").unwrap(),
            PendingCancelStatus::AlreadyCancelled
        );
        handle2.join().unwrap();

        // Vanishing cancel-promoting with no claim or pending resolves to NotPending.
        let (_temp3, repo3, _wt3, _intent3, _cand3, _ref3) =
            setup_partial_removal_fixture("undo-none", "UndoNone", false);
        let dir3 = task_dir(&repo3, &TaskId::parse("UndoNone").unwrap()).unwrap();
        let promoting3 = dir3.join(CANCEL_PROMOTING_FILE);
        publish_new_file(&promoting3, br#"{"nonce":"n3","grace_ms":5000}"#).unwrap();

        let promoting3_t = promoting3.clone();
        let handle3 = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            let _ = fs::remove_file(&promoting3_t);
        });
        assert_eq!(
            clear_pending_cancel(&repo3, "UndoNone").unwrap(),
            PendingCancelStatus::NotPending
        );
        handle3.join().unwrap();
    }

    #[test]
    fn task_dir_rejects_reserved_verification_db_names() {
        let (_temp, repo, _wt, _intent, _cand, _rref) =
            setup_partial_removal_fixture("reserved-names", "NormalTask", false);
        for name in [
            "verification.db",
            "VERIFICATION.DB",
            "verification.db-wal",
            "verification.db-shm",
            "verification.db-journal",
        ] {
            let task = TaskId::parse(name).unwrap();
            let err = task_dir(&repo, &task).unwrap_err();
            assert!(err.contains("reserved"), "{name}: {err}");
        }
    }

    #[test]
    fn clear_pending_cancel_errors_when_promotion_remains_unresolved() {
        let (_temp, repo, _wt, _intent, _cand, _rref) =
            setup_partial_removal_fixture("undo-stuck", "UndoStuck", false);
        let dir = task_dir(&repo, &TaskId::parse("UndoStuck").unwrap()).unwrap();
        let promoting = dir.join(CANCEL_PROMOTING_FILE);
        publish_new_file(&promoting, br#"{"nonce":"n-stuck","grace_ms":5000}"#).unwrap();
        let err = clear_pending_cancel(&repo, "UndoStuck").unwrap_err();
        assert!(err.contains("cancel promotion still in progress"), "{err}");
    }

    #[test]
    fn cleanup_accepts_pending_candidate_and_clears_sidecar() {
        let (_temp, repo, _wt, _intent, candidate, _rref) =
            setup_partial_removal_fixture("pending-cand", "PendingCand", true);
        let dir = task_dir(&repo, &TaskId::parse("PendingCand").unwrap()).unwrap();
        let mut result = load_result(&repo, "PendingCand").unwrap();
        result.candidate_commit = Some("1".repeat(40));
        atomic_write(&dir.join("result.json"), &result.to_json()).unwrap();
        write_pending_candidate(&dir, &candidate).unwrap();

        let cleaned = cleanup(&repo, "PendingCand", candidate.as_str()).unwrap();
        assert!(cleaned.cleaned_up);
        assert!(!dir.join(PENDING_CANDIDATE_FILE).exists());
    }

    #[test]
    fn try_load_result_rejects_tampered_completed_checked_result() {
        let (_temp, repo, _wt, _intent, candidate, _rref) =
            setup_partial_removal_fixture("tampered-load", "TamperedLoad", false);
        let dir = task_dir(&repo, &TaskId::parse("TamperedLoad").unwrap()).unwrap();
        let mut result = load_result(&repo, "TamperedLoad").unwrap();
        result.mode = "tested".into();
        result.lifecycle = Lifecycle::Completed;
        result.checking = CheckingOutcome::Passed;
        result.candidate_commit = Some(candidate.as_str().into());
        result.checked_commit = None;
        atomic_write(&dir.join("result.json"), &result.to_json()).unwrap();

        let err = try_load_result(&repo, "TamperedLoad").unwrap_err();
        assert!(err.contains("does not match"), "{err}");
    }
}
