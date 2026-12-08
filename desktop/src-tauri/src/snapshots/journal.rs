use super::git::{
    capture_snapshot_in, diff_trees, ensure_shadow_git_dir, is_git_ignored, list_tree_entries,
    run_git, run_git_with_stdin, tree_entry_mode, verify_tree_exists,
};
use super::{
    sha256_hex, shadow_git_dir_for_project, validate_rel_path, validate_tree_oid,
    TargetedRevertOutcome, SNAPSHOT_GIT_LOCK,
};
use crate::fs_util::atomic_write_bytes;
use crate::projects::normalize_project_path;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use verity_core::restore_policy::{
    classify_restore_entry, collect_ancestors as collect_ancestor_strings, paths_overlap,
    RestoreDiffStatus, RestoreEntryAction,
};
use verity_core::types::{RelPath, TypeError};

static STAGE_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);
const RESTORE_JOURNAL_VERSION: u32 = 1;

fn fs_key(rel_path: &str) -> String {
    if cfg!(any(windows, target_os = "macos")) {
        rel_path.to_ascii_lowercase()
    } else {
        rel_path.to_string()
    }
}

fn is_real_dir(meta: &fs::Metadata) -> bool {
    meta.is_dir() && !meta.file_type().is_symlink()
}

fn meta_opt(path: &Path, ctx: &str) -> Result<Option<fs::Metadata>, String> {
    match fs::symlink_metadata(path) {
        Ok(m) => Ok(Some(m)),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(e) => Err(format!("{ctx}: {e}")),
    }
}

fn collect_ancestors(rel_path: &str) -> Vec<(String, PathBuf)> {
    collect_ancestor_strings(rel_path)
        .into_iter()
        .map(|anc| {
            let mut buf = PathBuf::new();
            for seg in anc.split('/') {
                buf.push(seg);
            }
            (anc, buf)
        })
        .collect()
}

pub fn recover_project_restore(project_dir: &Path) -> Result<(), String> {
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let project = normalize_project_path(project_dir);
    RestoreJournal::recover(&project, &shadow_git_dir_for_project(&project)).map_err(|error| {
        format!(
            "Could not recover interrupted restore in '{}': {error}",
            project.display()
        )
    })
}

pub fn discard_interrupted_restore(project_dir: &Path) -> Result<bool, String> {
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let project = normalize_project_path(project_dir);
    let shadow = shadow_git_dir_for_project(&project);
    let journal_path = RestoreJournal::path(&shadow);
    let removed = match fs::remove_file(&journal_path) {
        Ok(()) => true,
        Err(e) if e.kind() == ErrorKind::NotFound => false,
        Err(e) => {
            return Err(format!(
                "failed to discard restore journal '{}': {e}",
                journal_path.display()
            ))
        }
    };
    cleanup_stale_stage_dirs(&shadow);
    Ok(removed)
}

fn check_ancestors_no_symlink(project: &Path, rel_path: &str) -> Result<(), String> {
    for (anc_rel, anc_buf) in collect_ancestors(rel_path) {
        if meta_opt(
            &project.join(&anc_buf),
            &format!("preflight failed inspecting ancestor '{anc_rel}'"),
        )?
        .is_some_and(|m| m.file_type().is_symlink())
        {
            return Err(format!(
                "preflight collision: ancestor '{anc_rel}' of '{rel_path}' is a symlink"
            ));
        }
    }
    Ok(())
}

fn check_dir_all_descendants_removable(
    dir_abs: &Path,
    dir_rel: &str,
    removals_lookup: &HashSet<String>,
    recovering: bool,
) -> Result<(), String> {
    let mut entries = fs::read_dir(dir_abs)
        .map_err(|e| format!("preflight failed reading directory '{dir_rel}': {e}"))?
        .peekable();
    if entries.peek().is_none() && !recovering {
        return Err(format!(
            "preflight collision: replacing '{dir_rel}' would lose an empty directory that Git cannot restore"
        ));
    }
    for entry_res in entries {
        let entry =
            entry_res.map_err(|e| format!("preflight failed reading entry in '{dir_rel}': {e}"))?;
        let os_name = entry.file_name();
        let name = os_name
            .to_str()
            .ok_or_else(|| format!("preflight collision: non-utf8 entry inside '{dir_rel}'"))?;
        let child_rel = if dir_rel.is_empty() {
            name.to_string()
        } else {
            format!("{dir_rel}/{name}")
        };
        if matches!(RelPath::parse(name), Err(TypeError::DotGitSegment)) {
            return Err(format!(
                "preflight collision: refusing to disturb .git entry at '{child_rel}'"
            ));
        }
        let child = entry.path();
        let meta = fs::symlink_metadata(&child)
            .map_err(|e| format!("preflight failed inspecting '{child_rel}': {e}"))?;
        if is_real_dir(&meta) && (!recovering || removals_lookup.contains(&fs_key(&child_rel))) {
            check_dir_all_descendants_removable(&child, &child_rel, removals_lookup, recovering)?;
        } else if !removals_lookup.contains(&fs_key(&child_rel)) {
            return Err(format!("preflight collision: replacing directory '{dir_rel}' would lose ignored or unrelated file '{child_rel}'"));
        }
    }
    Ok(())
}

fn clear_readonly(path: &Path) {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return;
        }
        let mut perms = meta.permissions();
        if perms.readonly() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                perms.set_mode(perms.mode() | 0o200);
            }
            #[cfg(not(unix))]
            perms.set_readonly(false);
            let _ = fs::set_permissions(path, perms);
        }
    }
}

fn remove_file_clearing_readonly(path: &Path) -> std::io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            clear_readonly(path);
            fs::remove_file(path)
        }
        other => other,
    }
}

fn rename_clearing_readonly(src: &Path, dst: &Path) -> std::io::Result<()> {
    match fs::rename(src, dst) {
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            clear_readonly(dst);
            fs::rename(src, dst)
        }
        other => other,
    }
}

fn unique_sibling_tmp(dst: &Path) -> PathBuf {
    let parent = dst
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let seq = STAGE_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    parent.join(format!(
        ".verity-stage-{}-{nanos}-{seq}.tmp",
        std::process::id()
    ))
}

fn move_staged_entry(src: &Path, dst: &Path) -> Result<(), String> {
    if rename_clearing_readonly(src, dst).is_ok() {
        return Ok(());
    }
    let meta = fs::symlink_metadata(src)
        .map_err(|e| format!("inspect staged entry '{}': {e}", src.display()))?;
    if fs::symlink_metadata(dst).is_ok_and(|m| m.file_type().is_symlink()) {
        remove_file_clearing_readonly(dst)
            .map_err(|e| format!("unlink symlink '{}': {e}", dst.display()))?;
    }
    let tmp = unique_sibling_tmp(dst);
    if meta.file_type().is_symlink() {
        let target = fs::read_link(src)
            .map_err(|e| format!("read staged symlink '{}': {e}", src.display()))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &tmp)
            .map_err(|e| format!("create temp symlink '{}': {e}", tmp.display()))?;
        #[cfg(windows)]
        {
            let target_path = if target.is_absolute() {
                target.clone()
            } else {
                dst.parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."))
                    .join(&target)
            };
            let is_dir = fs::metadata(&target_path).is_ok_and(|m| m.is_dir())
                || fs::symlink_metadata(src).is_ok_and(|m| m.is_dir());
            if is_dir {
                std::os::windows::fs::symlink_dir(&target, &tmp)
                    .map_err(|e| format!("create temp dir symlink '{}': {e}", tmp.display()))?;
            } else {
                std::os::windows::fs::symlink_file(&target, &tmp)
                    .map_err(|e| format!("create temp symlink '{}': {e}", tmp.display()))?;
            }
        }
        if let Err(e) = rename_clearing_readonly(&tmp, dst) {
            let _ = remove_file_clearing_readonly(&tmp).or_else(|_| fs::remove_dir(&tmp));
            return Err(format!("replace with symlink '{}': {e}", dst.display()));
        }
        let _ = remove_file_clearing_readonly(src);
        return Ok(());
    }
    let copy_res = (|| -> std::io::Result<()> {
        let mut reader = fs::File::open(src)?;
        let mut writer = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        std::io::copy(&mut reader, &mut writer)?;
        writer.sync_all()?;
        drop(writer);
        let _ = fs::set_permissions(&tmp, meta.permissions());
        rename_clearing_readonly(&tmp, dst)
    })();
    if let Err(e) = copy_res {
        let _ = remove_file_clearing_readonly(&tmp);
        return Err(format!("write restored file '{}': {e}", dst.display()));
    }
    let _ = remove_file_clearing_readonly(src);
    Ok(())
}

struct RestorePlan {
    tree_oid: String,
    ordered_files: Vec<String>,
    removals: Vec<(String, PathBuf)>,
    restores: Vec<(String, PathBuf, bool)>,
    removals_lookup: HashSet<String>,
    restores_ancestors: HashSet<String>,
    pre_revert_tree: Option<String>,
    pre_revert_session_id: Option<String>,
}

fn apply_restore_plan(
    shadow: &Path,
    project: &Path,
    mut plan: RestorePlan,
) -> Result<Vec<String>, String> {
    plan.removals.sort_by_key(|a| std::cmp::Reverse(a.0.len()));

    for (rel, buf) in &plan.removals {
        check_ancestors_no_symlink(project, rel)?;
        let full = project.join(buf);
        if let Some(meta) = meta_opt(
            &full,
            &format!("preflight failed inspecting removal target '{rel}'"),
        )? {
            if is_real_dir(&meta) {
                if !plan.restores_ancestors.contains(&fs_key(rel)) {
                    check_dir_all_descendants_removable(&full, rel, &plan.removals_lookup, false)?;
                }
            } else if is_git_ignored(shadow, project, rel)? {
                return Err(format!(
                    "preflight collision: refusing to delete ignored file '{rel}'"
                ));
            }
        }
    }

    'restores: for (rel, buf, refuse_if_present) in &plan.restores {
        for (anc_rel, anc_buf) in collect_ancestors(rel) {
            if let Some(meta) = meta_opt(
                &project.join(&anc_buf),
                &format!("preflight failed inspecting ancestor '{anc_rel}' of '{rel}'"),
            )? {
                if !is_real_dir(&meta) {
                    if !plan.removals_lookup.contains(&fs_key(&anc_rel)) {
                        return Err(format!("preflight collision: cannot restore '{rel}' because ancestor '{anc_rel}' is an ignored or unrelated file/symlink"));
                    }
                    continue 'restores;
                }
            }
        }
        let full = project.join(buf);
        if let Some(meta) = meta_opt(
            &full,
            &format!("preflight failed inspecting restore target '{rel}'"),
        )? {
            if is_real_dir(&meta) {
                check_dir_all_descendants_removable(&full, rel, &plan.removals_lookup, false)?;
            } else if *refuse_if_present || is_git_ignored(shadow, project, rel)? {
                return Err(format!(
                    "preflight collision: refusing to overwrite ignored or unindexed file '{rel}'"
                ));
            }
        }
    }

    let removals: Vec<String> = plan.removals.into_iter().map(|(rel, _)| rel).collect();
    let restores: Vec<String> = plan.restores.into_iter().map(|(rel, _, _)| rel).collect();
    let keep_dirs: Vec<String> = plan.restores_ancestors.into_iter().collect();
    if !removals.is_empty() || !restores.is_empty() {
        RestoreJournal::start(
            project,
            shadow,
            plan.tree_oid,
            removals,
            restores,
            keep_dirs,
            plan.pre_revert_tree,
            plan.pre_revert_session_id,
        )?;
    }
    Ok(plan.ordered_files)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum EntryDigest {
    Missing,
    Dir,
    File(String),
    Link(PathBuf),
}

impl EntryDigest {
    fn read(root: &Path, relative: &str) -> Result<Self, String> {
        let path = root.join(validate_rel_path(relative)?);
        for (_, ancestor) in collect_ancestors(relative) {
            if !meta_opt(&root.join(ancestor), "inspect restore ancestor")?
                .is_some_and(|m| is_real_dir(&m))
            {
                return Ok(Self::Missing);
            }
        }
        let context = format!("inspect restore path {}", path.display());
        let Some(meta) = meta_opt(&path, &context)? else {
            return Ok(Self::Missing);
        };
        if is_real_dir(&meta) {
            return Ok(Self::Dir);
        }
        if meta.file_type().is_symlink() {
            let target = fs::read_link(&path).map_err(|e| format!("{context}: {e}"))?;
            return Ok(Self::Link(target));
        }
        if !meta.is_file() {
            return Err(format!("{context}: unsupported file type"));
        }
        let bytes = fs::read(&path).map_err(|e| format!("{context}: {e}"))?;
        Ok(Self::File(sha256_hex(&bytes)))
    }
}

fn remove_empty_dir_tree(dir: &Path) -> std::io::Result<()> {
    for entry_res in fs::read_dir(dir)? {
        let entry = entry_res?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_real_dir(&meta) {
            remove_empty_dir_tree(&path)?;
        } else {
            return Err(std::io::Error::new(
                ErrorKind::DirectoryNotEmpty,
                format!("unexpected entry '{}' inside directory", path.display()),
            ));
        }
    }
    fs::remove_dir(dir)
}

fn remove_dir_all_clearing_readonly(dir: &Path) -> std::io::Result<()> {
    match fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(_) => {
            fn clear_tree_readonly(path: &Path) {
                let Ok(meta) = fs::symlink_metadata(path) else {
                    return;
                };
                if is_real_dir(&meta) {
                    clear_readonly(path);
                    if let Ok(entries) = fs::read_dir(path) {
                        for entry in entries.flatten() {
                            clear_tree_readonly(&entry.path());
                        }
                    }
                } else if !meta.file_type().is_symlink() {
                    clear_readonly(path);
                }
            }
            clear_tree_readonly(dir);
            fs::remove_dir_all(dir)
        }
    }
}

struct StageDirGuard(PathBuf);

impl Drop for StageDirGuard {
    fn drop(&mut self) {
        let _ = remove_dir_all_clearing_readonly(&self.0);
    }
}

fn cleanup_stale_stage_dirs(shadow: &Path) {
    let Some(parent) = shadow.parent() else {
        return;
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        if entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with("restore-stage-"))
        {
            let _ = remove_dir_all_clearing_readonly(&entry.path());
        }
    }
}

fn fresh_stage_dir(shadow: &Path) -> Result<StageDirGuard, String> {
    let seq = STAGE_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = shadow.with_file_name(format!(
        "restore-stage-{}-{nanos}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).map_err(|e| format!("create restore staging directory: {e}"))?;
    Ok(StageDirGuard(dir))
}

fn entry_matches_target(
    project: &Path,
    shadow: &Path,
    tree_oid: &str,
    rel: &str,
    actual: &EntryDigest,
    staged_digests: &HashMap<String, String>,
) -> Result<bool, String> {
    if matches!(actual, EntryDigest::Missing | EntryDigest::Dir) {
        return Ok(false);
    }
    let Some(mode) = tree_entry_mode(shadow, tree_oid, rel)? else {
        return Ok(false);
    };
    let is_target_link = mode == "120000";
    let is_target_file = mode == "100644" || mode == "100755";
    match actual {
        EntryDigest::File(_) if !is_target_file => return Ok(false),
        EntryDigest::Link(_) if !is_target_link => return Ok(false),
        _ => {}
    }
    #[cfg(unix)]
    if matches!(actual, EntryDigest::File(_)) {
        use std::os::unix::fs::PermissionsExt;
        let path = project.join(validate_rel_path(rel)?);
        let Some(meta) = meta_opt(&path, &format!("inspect restore mode {}", path.display()))?
        else {
            return Ok(false);
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Ok(false);
        }
        let is_exec = (meta.permissions().mode() & 0o100) != 0;
        if is_exec != (mode == "100755") {
            return Ok(false);
        }
    }
    #[cfg(not(unix))]
    let _ = project;
    if let EntryDigest::File(digest) = actual {
        if let Some(expected) = staged_digests.get(rel) {
            if digest == expected {
                return Ok(true);
            }
        }
    }
    let spec = format!("{tree_oid}:{rel}");
    let bytes = run_git(Some(shadow), None, &["cat-file", "blob", &spec])?;
    Ok(match actual {
        EntryDigest::File(digest) => *digest == sha256_hex(&bytes),
        EntryDigest::Link(target) => {
            target.as_os_str().to_string_lossy().as_bytes() == bytes.as_slice()
        }
        EntryDigest::Missing | EntryDigest::Dir => false,
    })
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct RestoreJournal {
    version: u32,
    project: PathBuf,
    tree_oid: String,
    removals: Vec<String>,
    restores: Vec<String>,
    keep_dirs: Vec<String>,
    before: BTreeMap<String, EntryDigest>,
    #[serde(default)]
    pre_revert_tree: Option<String>,
    #[serde(default)]
    pre_revert_session_id: Option<String>,
    #[serde(default)]
    staged_digests: HashMap<String, String>,
}

impl RestoreJournal {
    pub(super) fn path(shadow: &Path) -> PathBuf {
        shadow.with_file_name("restore.journal")
    }

    fn persist(&self, shadow: &Path) -> Result<(), String> {
        let payload =
            serde_json::to_vec(self).map_err(|e| format!("serialize restore journal: {e}"))?;
        let mut record = sha256_hex(&payload).into_bytes();
        record.push(b'\n');
        record.extend(payload);
        atomic_write_bytes(&Self::path(shadow), &record, true)
            .map_err(|e| format!("persist restore journal: {e}"))
    }

    #[allow(clippy::too_many_arguments)]
    fn start(
        project: &Path,
        shadow: &Path,
        tree_oid: String,
        removals: Vec<String>,
        restores: Vec<String>,
        keep_dirs: Vec<String>,
        pre_revert_tree: Option<String>,
        pre_revert_session_id: Option<String>,
    ) -> Result<(), String> {
        let mut before = BTreeMap::new();
        for rel in removals.iter().chain(&restores) {
            for name in collect_ancestor_strings(rel)
                .into_iter()
                .chain([rel.clone()])
            {
                if let std::collections::btree_map::Entry::Vacant(entry) =
                    before.entry(fs_key(&name))
                {
                    entry.insert(EntryDigest::read(project, &name)?);
                }
            }
        }
        let mut journal = Self {
            version: RESTORE_JOURNAL_VERSION,
            project: project.to_path_buf(),
            tree_oid,
            removals,
            restores,
            keep_dirs,
            before,
            pre_revert_tree,
            pre_revert_session_id,
            staged_digests: HashMap::new(),
        };
        journal.persist(shadow)?;
        #[cfg(test)]
        super::tests::restore_boundary("prepared");
        journal.apply(project, shadow, false)
    }

    pub(super) fn recover(project: &Path, shadow: &Path) -> Result<(), String> {
        let path = Self::path(shadow);
        let Some(meta) = meta_opt(&path, "inspect restore journal")? else {
            return Ok(());
        };
        if !meta.is_file() || meta.file_type().is_symlink() {
            return Err("invalid restore journal file".into());
        }
        let record = fs::read(&path).map_err(|e| format!("read restore journal: {e}"))?;
        let Some(split) = record.iter().position(|&byte| byte == b'\n') else {
            return Err("invalid restore journal checksum".into());
        };
        let (digest, rest) = record.split_at(split);
        let payload = &rest[1..];
        if digest != sha256_hex(payload).as_bytes() {
            return Err("invalid restore journal checksum".into());
        }
        let mut journal: Self =
            serde_json::from_slice(payload).map_err(|e| format!("invalid restore journal: {e}"))?;
        if journal.version != RESTORE_JOURNAL_VERSION || journal.project != project {
            return Err("invalid restore journal version or project".into());
        }
        verify_tree_exists(shadow, &validate_tree_oid(&journal.tree_oid)?)?;
        if let Some(ref pre_tree) = journal.pre_revert_tree {
            validate_tree_oid(pre_tree)?;
        }
        for rel in journal.removals.iter().chain(&journal.restores) {
            validate_rel_path(rel)?;
        }
        journal.apply(project, shadow, true)
    }

    fn apply(&mut self, project: &Path, shadow: &Path, recovering: bool) -> Result<(), String> {
        let keep_dirs: HashSet<String> = self.keep_dirs.iter().cloned().collect();
        let known: HashSet<String> = self
            .removals
            .iter()
            .chain(&self.restores)
            .flat_map(|rel| {
                collect_ancestor_strings(rel)
                    .into_iter()
                    .chain([rel.clone()])
            })
            .map(|p| fs_key(&p))
            .collect();

        for rel in self.removals.iter().chain(&self.restores) {
            for (anc_rel, _) in collect_ancestors(rel) {
                let actual = EntryDigest::read(project, &anc_rel)?;
                if matches!(actual, EntryDigest::Link(_))
                    && self.before.get(&fs_key(&anc_rel)) != Some(&actual)
                {
                    return Err(format!(
                        "interrupted restore conflicts with changes at '{anc_rel}'"
                    ));
                }
            }
        }

        let mut pending_removals = Vec::new();
        for rel in &self.removals {
            let key = fs_key(rel);
            let actual = EntryDigest::read(project, rel)?;
            if actual == EntryDigest::Missing
                || (actual == EntryDigest::Dir && keep_dirs.contains(key.as_str()))
            {
                continue;
            }
            if recovering {
                if self.before.get(&key) != Some(&actual) {
                    return Err(format!(
                        "interrupted restore conflicts with changes at '{rel}'"
                    ));
                }
                if actual == EntryDigest::Dir {
                    check_dir_all_descendants_removable(
                        &project.join(validate_rel_path(rel)?),
                        rel,
                        &known,
                        true,
                    )?;
                }
            }
            pending_removals.push(rel.clone());
        }

        let removals_keys: HashSet<String> = self.removals.iter().map(|r| fs_key(r)).collect();
        let mut pending_restores = Vec::new();
        for rel in &self.restores {
            let key = fs_key(rel);
            let actual = EntryDigest::read(project, rel)?;
            if recovering {
                match &actual {
                    EntryDigest::Missing => {
                        if matches!(self.before.get(&key), Some(EntryDigest::File(_)))
                            && !removals_keys.contains(&key)
                        {
                            return Err(format!(
                                "interrupted restore conflicts with changes at '{rel}'"
                            ));
                        }
                    }
                    EntryDigest::Dir => {
                        if self.before.get(&key) != Some(&EntryDigest::Dir) {
                            return Err(format!(
                                "interrupted restore conflicts with changes at '{rel}'"
                            ));
                        }
                        check_dir_all_descendants_removable(
                            &project.join(validate_rel_path(rel)?),
                            rel,
                            &known,
                            true,
                        )?;
                    }
                    EntryDigest::File(_) | EntryDigest::Link(_) => {
                        if entry_matches_target(
                            project,
                            shadow,
                            &self.tree_oid,
                            rel,
                            &actual,
                            &self.staged_digests,
                        )? {
                            continue;
                        }
                        if self.before.get(&key) != Some(&actual) {
                            return Err(format!(
                                "interrupted restore conflicts with changes at '{rel}'"
                            ));
                        }
                    }
                }
            }
            pending_restores.push(rel.clone());
        }

        if recovering {
            for rel in pending_removals.iter().chain(&pending_restores) {
                if is_git_ignored(shadow, project, rel)? {
                    return Err(format!(
                        "interrupted restore refused: '{rel}' is now ignored by Git"
                    ));
                }
            }
        }

        let stage = if !pending_restores.is_empty() {
            let stage_result = (|| -> Result<StageDirGuard, String> {
                let stage = fresh_stage_dir(shadow)?;
                run_git(Some(shadow), None, &["read-tree", &self.tree_oid])?;
                #[cfg(test)]
                super::tests::restore_boundary("staging");
                let mut stdin_bytes = Vec::new();
                for rel in &pending_restores {
                    stdin_bytes.extend_from_slice(rel.as_bytes());
                    stdin_bytes.push(0);
                }
                let prefix = format!("--prefix={}/", stage.0.to_string_lossy().replace('\\', "/"));
                run_git_with_stdin(
                    Some(shadow),
                    Some(project),
                    &["checkout-index", "--force", &prefix, "--stdin", "-z"],
                    Some(stdin_bytes),
                )?;
                let mut digests_updated = false;
                for rel in &pending_restores {
                    let buf = validate_rel_path(rel)?;
                    let staged = stage.0.join(&buf);
                    let meta = fs::symlink_metadata(&staged)
                        .map_err(|e| format!("inspect staged restore entry '{rel}': {e}"))?;
                    if !meta.file_type().is_symlink() {
                        if !meta.is_file() {
                            return Err(format!(
                                "staged restore entry '{rel}' is not a regular file"
                            ));
                        }
                        let bytes = fs::read(&staged)
                            .map_err(|e| format!("read staged restore entry '{rel}': {e}"))?;
                        let digest = sha256_hex(&bytes);
                        if self.staged_digests.get(rel).map(String::as_str) != Some(digest.as_str())
                        {
                            self.staged_digests.insert(rel.clone(), digest);
                            digests_updated = true;
                        }
                    }
                }
                if digests_updated {
                    self.persist(shadow)?;
                }
                Ok(stage)
            })();
            Some(stage_result?)
        } else {
            None
        };

        for rel in &pending_removals {
            let buf = validate_rel_path(rel)?;
            let full = project.join(&buf);
            check_ancestors_no_symlink(project, rel)?;
            #[cfg(test)]
            super::tests::restore_boundary("before");
            if let Some(meta) = meta_opt(&full, "inspect removal target")? {
                if is_real_dir(&meta) {
                    if !keep_dirs.contains(fs_key(rel).as_str()) {
                        remove_empty_dir_tree(&full)
                            .map_err(|e| format!("apply restore at '{rel}': {e}"))?;
                    }
                } else {
                    remove_file_clearing_readonly(&full)
                        .map_err(|e| format!("apply restore at '{rel}': {e}"))?;
                }
            }
            #[cfg(test)]
            super::tests::restore_boundary("after");
            for (_, anc_buf) in collect_ancestors(rel).into_iter().rev() {
                let _ = fs::remove_dir(project.join(anc_buf));
            }
        }
        if recovering {
            for rel in &self.removals {
                for (anc_rel, anc_buf) in collect_ancestors(rel).into_iter().rev() {
                    if !keep_dirs.contains(fs_key(&anc_rel).as_str()) {
                        let _ = fs::remove_dir(project.join(anc_buf));
                    }
                }
            }
        }

        if let Some(stage) = stage {
            for rel in &pending_restores {
                let buf = validate_rel_path(rel)?;
                let staged = stage.0.join(&buf);
                check_ancestors_no_symlink(project, rel)?;
                let full = project.join(&buf);
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| format!("create restore parent dir for '{rel}': {e}"))?;
                }
                if meta_opt(&full, "inspect restore target")?.is_some_and(|m| is_real_dir(&m)) {
                    remove_empty_dir_tree(&full)
                        .map_err(|e| format!("remove directory at restore path '{rel}': {e}"))?;
                }
                #[cfg(test)]
                super::tests::restore_boundary("before");
                move_staged_entry(&staged, &full)
                    .map_err(|e| format!("apply restore at '{rel}': {e}"))?;
                #[cfg(test)]
                super::tests::restore_boundary("after");
            }
        }

        if recovering {
            if let (Some(pre_tree), Some(pre_session)) = (
                self.pre_revert_tree.as_ref(),
                self.pre_revert_session_id.as_deref(),
            ) {
                let mut files: Vec<String> = self
                    .removals
                    .iter()
                    .chain(&self.restores)
                    .cloned()
                    .collect();
                files.sort();
                files.dedup();
                if let Err(err) = super::checkpoints::persist_last_redo_no_recover_unlocked(
                    project,
                    pre_tree.clone(),
                    files,
                    self.tree_oid.clone(),
                    pre_session,
                ) {
                    eprintln!(
                        "[verity] recovered interrupted restore but failed to persist redo checkpoint: {err}"
                    );
                }
            }
        }

        match fs::remove_file(Self::path(shadow)) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(format!("remove restore journal: {e}")),
        }
        cleanup_stale_stage_dirs(shadow);
        Ok(())
    }
}

pub fn revert_to_snapshot(
    project_dir: &Path,
    target_tree_oid: &str,
) -> Result<TargetedRevertOutcome, String> {
    revert_to_snapshot_for_session(project_dir, target_tree_oid, None)
}

pub fn revert_to_snapshot_for_session(
    project_dir: &Path,
    target_tree_oid: &str,
    session_id: Option<&str>,
) -> Result<TargetedRevertOutcome, String> {
    let target_tree_oid = validate_tree_oid(target_tree_oid)?;
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (project, shadow) = ensure_shadow_git_dir(project_dir)?;
    verify_tree_exists(&shadow, &target_tree_oid)?;

    let redo_tree_oid = capture_snapshot_in(&project, &shadow)?;
    let entries = diff_trees(&shadow, &target_tree_oid, &redo_tree_oid)?;
    if entries.is_empty() {
        return Ok(TargetedRevertOutcome {
            reverted_files: Vec::new(),
            redo_tree_oid,
            target_tree_oid,
        });
    }

    let (mut ordered_files, mut removals, mut restores) =
        (Vec::with_capacity(entries.len()), Vec::new(), Vec::new());
    let (mut removals_lookup, mut restores_ancestors) = (HashSet::new(), HashSet::new());
    for (status, rel) in entries {
        let buf = validate_rel_path(&rel)?;
        let diff_status = if status.starts_with('A') {
            RestoreDiffStatus::Added
        } else if status.starts_with('M') {
            RestoreDiffStatus::Modified
        } else if status.starts_with('D') {
            RestoreDiffStatus::Deleted
        } else if status.starts_with('T') {
            RestoreDiffStatus::TypeChanged
        } else {
            return Err(format!(
                "unexpected git diff-tree status '{status}' for path '{rel}'"
            ));
        };
        let in_target_tree = !matches!(diff_status, RestoreDiffStatus::Added);
        match classify_restore_entry(diff_status, in_target_tree) {
            RestoreEntryAction::RemoveOnly => {
                removals_lookup.insert(fs_key(&rel));
                removals.push((rel.clone(), buf));
            }
            RestoreEntryAction::RestoreOverwrite => {
                for (anc, _) in collect_ancestors(&rel) {
                    restores_ancestors.insert(fs_key(&anc));
                }
                restores.push((rel.clone(), buf, false));
            }
            RestoreEntryAction::RefuseIfPresent => {
                for (anc, _) in collect_ancestors(&rel) {
                    restores_ancestors.insert(fs_key(&anc));
                }
                restores.push((rel.clone(), buf, true));
            }
        }
        ordered_files.push(rel);
    }

    if !restores.is_empty() {
        let target_entries = list_tree_entries(&shadow, &target_tree_oid)?;
        for (rel, _, _) in &restores {
            match target_entries.get(rel).map(String::as_str) {
                Some("blob") => {}
                Some(kind) => return Err(format!("preflight error: unsupported git tree entry type '{kind}' for '{rel}'")),
                None => return Err(format!("preflight error: target snapshot {target_tree_oid} missing expected leaf '{rel}'")),
            }
        }
    }

    let pre_revert_session_id = session_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let reverted_files = apply_restore_plan(
        &shadow,
        &project,
        RestorePlan {
            tree_oid: target_tree_oid.clone(),
            ordered_files,
            removals,
            restores,
            removals_lookup,
            restores_ancestors,
            pre_revert_tree: Some(redo_tree_oid.clone()),
            pre_revert_session_id,
        },
    )?;
    Ok(TargetedRevertOutcome {
        reverted_files,
        redo_tree_oid,
        target_tree_oid,
    })
}

fn check_stale_redo(
    project: &Path,
    shadow: &Path,
    expected_tree_oid: &str,
    affected: &HashSet<String>,
    affected_paths: &[(String, PathBuf)],
) -> Result<(), String> {
    let expected = validate_tree_oid(expected_tree_oid)?;
    verify_tree_exists(shadow, &expected)?;
    let current = capture_snapshot_in(project, shadow)?;
    for (_, changed) in diff_trees(shadow, &expected, &current)? {
        let key = fs_key(&changed);
        if affected.iter().any(|path| paths_overlap(path, &key)) {
            return Err(format!(
                "stale redo: affected path '{changed}' changed after revert"
            ));
        }
    }
    if affected_paths.is_empty() {
        return Ok(());
    }
    let expected_entries = list_tree_entries(shadow, &expected)?;
    let expected_dirs: HashSet<String> = expected_entries
        .keys()
        .flat_map(|path| collect_ancestor_strings(path))
        .map(|anc| fs_key(&anc))
        .collect();
    let mut expected_blobs = Vec::new();
    for (rel, _) in affected_paths {
        if expected_entries.get(rel).map(String::as_str) == Some("blob") {
            expected_blobs.push(rel.clone());
        } else {
            let expected_digest = if expected_dirs.contains(&fs_key(rel)) {
                EntryDigest::Dir
            } else {
                EntryDigest::Missing
            };
            if EntryDigest::read(project, rel)? != expected_digest {
                return Err(format!(
                    "stale redo: affected path '{rel}' changed after revert"
                ));
            }
        }
    }
    if !expected_blobs.is_empty() {
        let stage = fresh_stage_dir(shadow)?;
        run_git(Some(shadow), None, &["read-tree", &expected])?;
        let mut stdin_bytes = Vec::new();
        for rel in &expected_blobs {
            stdin_bytes.extend_from_slice(rel.as_bytes());
            stdin_bytes.push(0);
        }
        let prefix = format!("--prefix={}/", stage.0.to_string_lossy().replace('\\', "/"));
        run_git_with_stdin(
            Some(shadow),
            Some(project),
            &["checkout-index", "--force", &prefix, "--stdin", "-z"],
            Some(stdin_bytes),
        )?;
        for rel in &expected_blobs {
            let actual = EntryDigest::read(project, rel)?;
            let staged = EntryDigest::read(&stage.0, rel)?;
            if actual != staged {
                return Err(format!(
                    "stale redo: affected path '{rel}' changed after revert"
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn redo_targeted_revert_locked(
    project: &Path,
    shadow: &Path,
    redo_tree_oid: &str,
    files: &[String],
    expected_tree_oid: Option<&str>,
) -> Result<Vec<String>, String> {
    let redo_tree_oid = validate_tree_oid(redo_tree_oid)?;
    verify_tree_exists(shadow, &redo_tree_oid)?;

    let (mut seen, mut validated) = (HashSet::new(), Vec::with_capacity(files.len()));
    for f in files {
        let buf = validate_rel_path(f)?;
        if seen.insert(fs_key(f)) {
            validated.push((f.clone(), buf));
        }
    }
    if let Some(expected) = expected_tree_oid {
        check_stale_redo(project, shadow, expected, &seen, &validated)?;
    }
    if validated.is_empty() {
        return Ok(Vec::new());
    }

    let redo_entries = list_tree_entries(shadow, &redo_tree_oid)?;
    let (mut ordered_files, mut removals, mut restores) =
        (Vec::with_capacity(validated.len()), Vec::new(), Vec::new());
    let (mut removals_lookup, mut restores_ancestors) = (HashSet::new(), HashSet::new());
    for (rel, buf) in validated {
        match redo_entries.get(&rel).map(String::as_str) {
            Some("blob") => {
                for (anc, _) in collect_ancestors(&rel) {
                    restores_ancestors.insert(fs_key(&anc));
                }
                restores.push((rel.clone(), buf, false));
            }
            Some(kind) => {
                return Err(format!(
                    "preflight error: unsupported git tree entry type '{kind}' for '{rel}'"
                ))
            }
            None => {
                removals_lookup.insert(fs_key(&rel));
                removals.push((rel.clone(), buf));
            }
        }
        ordered_files.push(rel);
    }

    apply_restore_plan(
        shadow,
        project,
        RestorePlan {
            tree_oid: redo_tree_oid,
            ordered_files,
            removals,
            restores,
            removals_lookup,
            restores_ancestors,
            pre_revert_tree: None,
            pre_revert_session_id: None,
        },
    )
}

pub fn redo_targeted_revert_checked(
    project_dir: &Path,
    redo_tree_oid: &str,
    files: &[String],
    expected_tree_oid: Option<&str>,
) -> Result<Vec<String>, String> {
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (project, shadow) = ensure_shadow_git_dir(project_dir)?;
    redo_targeted_revert_locked(&project, &shadow, redo_tree_oid, files, expected_tree_oid)
}

pub fn redo_targeted_revert(
    project_dir: &Path,
    redo_tree_oid: &str,
    files: &[String],
) -> Result<Vec<String>, String> {
    redo_targeted_revert_checked(project_dir, redo_tree_oid, files, None)
}
