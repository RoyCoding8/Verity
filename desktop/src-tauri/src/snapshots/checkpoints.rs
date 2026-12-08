use super::git::ensure_shadow_git_dir;
use super::journal::{redo_targeted_revert_locked, RestoreJournal};
use super::{
    checkpoints_path_for_project, shadow_git_dir_for_project, snapshot_dir_for_project,
    validate_tree_oid, CheckpointStore, LastRedoState, TurnCheckpoint, SNAPSHOT_GIT_LOCK,
};
use crate::fs_util::{
    acquire_store_lock, atomic_write_bytes, atomic_write_bytes_with_tmp, read_json_or_default,
    read_json_or_default_typed, JsonReadError,
};
use crate::projects::normalize_project_path;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use verity_core::restore_policy::{
    is_legacy_checkpoint, resolved_session_id, select_checkpoint_index, CheckpointCandidate,
    CheckpointMatch,
};

pub(super) static CHECKPOINT_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn session_lineage_path_for_project(project_dir: &Path) -> PathBuf {
    snapshot_dir_for_project(project_dir).join("session-lineage.json")
}

pub fn load_session_lineage(project_dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let path = session_lineage_path_for_project(project_dir);
    read_json_or_default(&path, "session lineage file")
}

pub fn record_session_lineage_edges(
    project_dir: &Path,
    edges: &[(String, String)],
) -> Result<(), String> {
    let valid: Vec<(&str, &str)> = edges
        .iter()
        .filter_map(|(child, parent)| {
            let child = child.trim();
            let parent = parent.trim();
            if child.is_empty()
                || parent.is_empty()
                || child == "default-session"
                || parent == "default-session"
                || child == parent
            {
                None
            } else {
                Some((child, parent))
            }
        })
        .collect();
    if valid.is_empty() {
        return Ok(());
    }

    let path = session_lineage_path_for_project(project_dir);
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _file_lock = acquire_store_lock(&path)?;
    let mut map: BTreeMap<String, String> = match read_json_or_default_typed(&path) {
        Ok(existing) => existing,
        Err(JsonReadError::Io(e)) => {
            return Err(JsonReadError::Io(e).format(&path, "session lineage file"));
        }
        Err(JsonReadError::Parse(_)) => BTreeMap::new(),
    };
    let mut changed = false;
    for (child, parent) in valid {
        if map.get(child).map(String::as_str) != Some(parent) {
            map.insert(child.to_string(), parent.to_string());
            changed = true;
        }
    }
    if !changed {
        return Ok(());
    }
    let json = serde_json::to_string_pretty(&map)
        .map_err(|e| format!("failed to serialize session lineage: {e}"))?;
    atomic_write_bytes(&path, json.as_bytes(), false)
}

pub fn normalize_prompt_preview(prompt: &str) -> String {
    prompt
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(160)
        .collect()
}

fn now_epoch_secs_string() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs().to_string())
        .unwrap_or_else(|_| "0".into())
}

fn quarantine_corrupt_checkpoints_path(path: &Path) -> PathBuf {
    let epoch = now_epoch_secs_string();
    let candidate = path.with_file_name(format!("checkpoints.corrupt.{epoch}.json"));
    if !candidate.exists() {
        return candidate;
    }
    let seq = CHECKPOINT_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!("checkpoints.corrupt.{epoch}.{seq}.json"))
}

fn read_checkpoint_store_no_recover(project_dir: &Path) -> Result<CheckpointStore, String> {
    let path = checkpoints_path_for_project(project_dir);
    match read_json_or_default_typed(&path) {
        Ok(store) => Ok(store),
        Err(JsonReadError::Io(e)) => Err(JsonReadError::Io(e).format(&path, "checkpoints file")),
        Err(JsonReadError::Parse(parse_err)) => {
            let quarantine = quarantine_corrupt_checkpoints_path(&path);
            if let Err(rename_err) = std::fs::rename(&path, &quarantine) {
                return Err(format!(
                    "failed to parse checkpoints file {} ({parse_err}) and failed to quarantine it to {}: {rename_err}",
                    path.display(),
                    quarantine.display()
                ));
            }
            eprintln!(
                "[verity] quarantined corrupt checkpoints file '{}' -> '{}' ({parse_err})",
                path.display(),
                quarantine.display()
            );
            Ok(CheckpointStore::default())
        }
    }
}

fn load_checkpoint_store_unlocked(project_dir: &Path) -> Result<CheckpointStore, String> {
    let project = normalize_project_path(project_dir);
    RestoreJournal::recover(&project, &shadow_git_dir_for_project(&project))?;
    read_checkpoint_store_no_recover(project_dir)
}

pub(super) fn persist_last_redo_no_recover_unlocked(
    project_dir: &Path,
    redo_tree_oid: String,
    files: Vec<String>,
    target_tree_oid: String,
    session_id: &str,
) -> Result<(), String> {
    let redo_tree_oid = validate_tree_oid(&redo_tree_oid)?;
    let target_tree_oid = Some(validate_tree_oid(&target_tree_oid)?);
    let session_id = Some(
        resolved_session_id(session_id)
            .ok_or("revert session is unresolved")?
            .to_string(),
    );
    let mut store = read_checkpoint_store_no_recover(project_dir)?;
    store.last_redo = Some(LastRedoState {
        redo_tree_oid,
        files,
        target_tree_oid,
        session_id,
    });
    save_checkpoint_store_unlocked(project_dir, &store)
}

pub fn load_checkpoint_store(project_dir: &Path) -> Result<CheckpointStore, String> {
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    load_checkpoint_store_unlocked(project_dir)
}

pub fn save_checkpoint_store(project_dir: &Path, store: &CheckpointStore) -> Result<(), String> {
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _ = load_checkpoint_store_unlocked(project_dir)?;
    save_checkpoint_store_unlocked(project_dir, store)
}

fn save_checkpoint_store_unlocked(
    project_dir: &Path,
    store: &CheckpointStore,
) -> Result<(), String> {
    let path = checkpoints_path_for_project(project_dir);
    let json = serde_json::to_string_pretty(store)
        .map_err(|e| format!("failed to serialize checkpoints: {e}"))?;
    let seq = CHECKPOINT_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
    atomic_write_bytes_with_tmp(&path, &tmp, json.as_bytes(), false)
        .map_err(|e| format!("failed to write temp checkpoints file: {e}"))
}

pub fn record_turn_checkpoint(
    project_dir: &Path,
    session_id: String,
    entry_id: String,
    turn_index: Option<usize>,
    prompt_preview: String,
    tree_oid: String,
) -> Result<TurnCheckpoint, String> {
    let tree_oid = validate_tree_oid(&tree_oid)?;
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _file_lock = acquire_store_lock(&checkpoints_path_for_project(project_dir))?;
    let mut store = load_checkpoint_store_unlocked(project_dir)?;
    let cp = TurnCheckpoint {
        session_id,
        entry_id,
        turn_index,
        prompt_preview: normalize_prompt_preview(&prompt_preview),
        tree_oid,
        created_at: now_epoch_secs_string(),
    };
    store.checkpoints.push(cp.clone());
    save_checkpoint_store_unlocked(project_dir, &store)?;
    Ok(cp)
}

pub fn save_last_redo(
    project_dir: &Path,
    redo_tree_oid: String,
    files: Vec<String>,
    target_tree_oid: String,
    session_id: &str,
) -> Result<(), String> {
    let redo_tree_oid = validate_tree_oid(&redo_tree_oid)?;
    let target_tree_oid = Some(validate_tree_oid(&target_tree_oid)?);
    let session_id = Some(
        resolved_session_id(session_id)
            .ok_or("revert session is unresolved")?
            .to_string(),
    );
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _file_lock = acquire_store_lock(&checkpoints_path_for_project(project_dir))?;
    let mut store = load_checkpoint_store_unlocked(project_dir)?;
    store.last_redo = Some(LastRedoState {
        redo_tree_oid,
        files,
        target_tree_oid,
        session_id,
    });
    save_checkpoint_store_unlocked(project_dir, &store)
}

pub fn redo_last_revert(
    project_dir: &Path,
    session_id: Option<&str>,
) -> Result<Vec<String>, String> {
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let _file_lock = acquire_store_lock(&checkpoints_path_for_project(project_dir))?;
    let mut store = load_checkpoint_store_unlocked(project_dir)?;
    let redo = store
        .last_redo
        .as_ref()
        .ok_or("No revert operation is available to redo.")?;
    let owner = redo
        .session_id
        .as_deref()
        .and_then(resolved_session_id)
        .ok_or("Redo checkpoint lacks a session identity.")?;
    let expected_tree = redo
        .target_tree_oid
        .as_deref()
        .ok_or("Redo checkpoint lacks an expected working tree.")?;
    if session_id.and_then(resolved_session_id) != Some(owner) {
        return Err(format!(
            "refusing redo: active session does not match revert owner '{owner}'"
        ));
    }
    let (project, shadow) = ensure_shadow_git_dir(project_dir)?;
    let restored = redo_targeted_revert_locked(
        &project,
        &shadow,
        &redo.redo_tree_oid,
        &redo.files,
        Some(expected_tree),
    )?;
    store.last_redo = None;
    save_checkpoint_store_unlocked(project_dir, &store)?;
    Ok(restored)
}

pub fn find_checkpoint_with_lineage(
    store: &CheckpointStore,
    session_ids: &[String],
    entry_id: &str,
    prompt_preview: Option<&str>,
) -> Result<Option<TurnCheckpoint>, String> {
    let candidates: Vec<CheckpointCandidate<'_>> = store
        .checkpoints
        .iter()
        .map(|checkpoint| CheckpointCandidate {
            session_id: checkpoint.session_id.as_str(),
            entry_id: checkpoint.entry_id.as_str(),
            valid_tree_oid: validate_tree_oid(&checkpoint.tree_oid).is_ok(),
        })
        .collect();
    let lineage: Vec<&str> = session_ids.iter().map(String::as_str).collect();
    match select_checkpoint_index(&candidates, &lineage, entry_id) {
        CheckpointMatch::Matched(idx) => return Ok(Some(store.checkpoints[idx].clone())),
        CheckpointMatch::Ambiguous => {
            return Err("Multiple code snapshots claim this Pi entry. The project files were left unchanged.".into());
        }
        CheckpointMatch::None => {}
    }

    let checkpoints = store.checkpoints.iter().filter(|checkpoint| {
        session_ids
            .iter()
            .any(|id| id == checkpoint.session_id.trim())
            && validate_tree_oid(&checkpoint.tree_oid).is_ok()
    });
    if checkpoints.into_iter().any(|checkpoint| {
        is_legacy_checkpoint(&checkpoint.entry_id)
            && prompt_preview.is_none_or(|prompt| {
                checkpoint.prompt_preview.is_empty() || checkpoint.prompt_preview == prompt
            })
    }) {
        return Err("An older code snapshot lacks the Pi entry ID needed to restore this turn. Revert the chat without restoring project files to continue.".into());
    }
    Ok(None)
}
