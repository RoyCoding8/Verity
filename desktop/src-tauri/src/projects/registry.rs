use crate::fs_util::{
    acquire_store_lock, atomic_write_bytes, default_verity_home, read_json_or_default,
    read_json_or_default_typed, JsonReadError,
};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

static PROJECTS_WRITE_LOCK: Mutex<()> = Mutex::new(());
static SESSION_META_WRITE_LOCK: Mutex<()> = Mutex::new(());
static DEGRADED_PROJECT_STORES: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiProject {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiSessionSummary {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub path: String,
    pub updated_at: String,
    pub message_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMetaStore {
    #[serde(default)]
    pub archived_session_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectRegistry {
    #[serde(default)]
    pub projects: Vec<PiProject>,
    #[serde(default)]
    pub active_project_path: Option<String>,
}

pub(super) fn non_empty_env(var: &str) -> Option<String> {
    env::var(var)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn store_keys(path: &Path) -> Vec<PathBuf> {
    let raw_abs = if path.is_relative() {
        env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    let mut keys = vec![raw_abs.clone()];
    if let (Some(parent), Some(name)) = (
        raw_abs.parent().filter(|p| !p.as_os_str().is_empty()),
        raw_abs.file_name(),
    ) {
        if let Ok(canon_parent) = fs::canonicalize(parent) {
            let joined = canon_parent.join(name);
            if !keys.contains(&joined) {
                keys.push(joined);
            }
        }
    }
    if let Ok(canon) = fs::canonicalize(&raw_abs) {
        if !keys.contains(&canon) {
            keys.push(canon);
        }
    }
    keys
}

fn degraded_stores() -> &'static Mutex<HashSet<PathBuf>> {
    DEGRADED_PROJECT_STORES.get_or_init(|| Mutex::new(HashSet::new()))
}

fn set_store_degraded(store_path: &Path, degraded: bool) {
    let mut set = degraded_stores().lock().unwrap_or_else(|p| p.into_inner());
    for key in store_keys(store_path) {
        if degraded {
            set.insert(key);
        } else {
            set.remove(&key);
        }
    }
}

fn is_store_degraded(store_path: &Path) -> bool {
    let set = degraded_stores().lock().unwrap_or_else(|p| p.into_inner());
    store_keys(store_path).iter().any(|k| set.contains(k))
}

pub fn default_projects_store_path() -> PathBuf {
    default_verity_home().join("projects.json")
}

pub fn default_session_meta_path() -> PathBuf {
    default_verity_home().join("session-meta.json")
}

pub fn load_archived_session_ids_from(meta_path: &Path) -> HashSet<String> {
    try_load_archived_session_ids_from(meta_path).unwrap_or_else(|err| {
        eprintln!("{err}");
        HashSet::new()
    })
}

pub(crate) fn try_load_archived_session_ids_from(
    meta_path: &Path,
) -> Result<HashSet<String>, String> {
    let _guard = SESSION_META_WRITE_LOCK
        .lock()
        .expect("session meta write lock poisoned");
    load_archived_session_ids_unlocked(meta_path)
}

fn load_archived_session_ids_unlocked(meta_path: &Path) -> Result<HashSet<String>, String> {
    let store: SessionMetaStore = match read_json_or_default_typed(meta_path) {
        Ok(store) => store,
        Err(err @ JsonReadError::Io(_)) => return Err(err.format(meta_path, "session meta")),
        Err(err @ JsonReadError::Parse(_)) => {
            let error = err.format(meta_path, "session meta");
            let backup = quarantine_store(meta_path)
                .map_err(|err| format!("{error}. Could not preserve session meta: {err}"))?;
            eprintln!(
                "Warning: {error}. Preserved session meta at {}.",
                backup.display()
            );
            return Ok(HashSet::new());
        }
    };
    Ok(store
        .archived_session_ids
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect())
}

pub fn set_session_archived_at(
    meta_path: &Path,
    session_id: &str,
    archived: bool,
) -> Result<HashSet<String>, String> {
    let sid = session_id.trim();
    if sid.is_empty() {
        return Err("sessionId must not be empty".to_string());
    }
    let _guard = SESSION_META_WRITE_LOCK
        .lock()
        .expect("session meta write lock poisoned");
    let _file_lock = acquire_store_lock(meta_path)?;

    let mut set = load_archived_session_ids_unlocked(meta_path)?;
    if archived {
        set.insert(sid.to_string());
    } else {
        set.remove(sid);
    }

    let mut sorted: Vec<String> = set.iter().cloned().collect();
    sorted.sort();
    let store = SessionMetaStore {
        archived_session_ids: sorted,
    };

    let json = serde_json::to_string_pretty(&store)
        .map_err(|e| format!("failed to serialize session meta: {}", e))?;
    atomic_write_bytes(meta_path, json.as_bytes(), false)
        .map_err(|e| format!("failed to persist session meta: {}", e))?;
    Ok(set)
}

fn path_segment_matches(name: Option<&str>, expected: &str) -> bool {
    match name {
        #[cfg(windows)]
        Some(n) => n.eq_ignore_ascii_case(expected),
        #[cfg(not(windows))]
        Some(n) => n == expected,
        None => false,
    }
}

fn project_local_pi_sessions_owner(canon_parent: &Path) -> Option<&Path> {
    let dot_pi = canon_parent.parent()?;
    let project_dir = dot_pi.parent()?;
    if path_segment_matches(
        canon_parent.file_name().and_then(|n| n.to_str()),
        "sessions",
    ) && path_segment_matches(dot_pi.file_name().and_then(|n| n.to_str()), ".pi")
    {
        Some(project_dir)
    } else {
        None
    }
}

pub fn delete_session_file_with_root(
    session_path: &str,
    pi_sessions_root: Option<&Path>,
    registry: Option<&ProjectRegistry>,
) -> Result<bool, String> {
    let trimmed = session_path.trim();
    if trimmed.is_empty() {
        return Ok(false);
    }
    let path = Path::new(trimmed);
    let is_jsonl = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"));
    if !is_jsonl {
        return Err(format!(
            "refusing to delete non-jsonl session file: {}",
            trimmed
        ));
    }
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("failed to inspect session file path: {}", e)),
    };
    let is_symlink = meta.file_type().is_symlink();
    if !is_symlink && !meta.is_file() {
        return Err(format!("session path is not a regular file: {}", trimmed));
    }
    let file_name = path
        .file_name()
        .ok_or_else(|| format!("session path has no filename: {}", trimmed))?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let canon_parent = fs::canonicalize(parent)
        .map_err(|e| format!("failed to canonicalize session parent directory: {}", e))?;
    let target = canon_parent.join(file_name);

    let in_global_root = pi_sessions_root
        .and_then(|root| fs::canonicalize(root).ok())
        .is_some_and(|canon_root| canon_parent.starts_with(&canon_root));
    let in_project_local =
        project_local_pi_sessions_owner(&canon_parent).is_some_and(|owner| match registry {
            Some(reg) => reg
                .projects
                .iter()
                .any(|p| normalize_project_path(Path::new(&p.path)) == owner),
            None => true,
        });

    if !in_global_root && !in_project_local {
        return Err(format!(
            "refusing to delete file outside Pi sessions directory: {}",
            target.display()
        ));
    }

    fs::remove_file(&target).map_err(|e| format!("failed to delete session file: {}", e))?;
    Ok(true)
}

pub fn normalize_project_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

pub fn validate_project_dir(path: &Path) -> Result<PathBuf, String> {
    let raw = path.to_string_lossy();
    if raw.trim().is_empty() {
        return Err("project path must not be empty".to_string());
    }
    if !path.exists() {
        return Err(format!("project directory does not exist: {}", raw));
    }
    if !path.is_dir() {
        return Err(format!("project path is not a directory: {}", raw));
    }
    fs::canonicalize(path).map_err(|e| format!("failed to canonicalize project path: {}", e))
}

fn fnv1a_64(input: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in input {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub fn derive_project_id(canonical_path: &Path) -> String {
    let path_str = canonical_path.to_string_lossy();
    let name = canonical_path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("workspace");
    let slug: String = name
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() {
                (b as char).to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let hash = fnv1a_64(path_str.as_bytes());
    format!("proj-{}-{:08x}", slug.trim_matches('-'), hash & 0xffff_ffff)
}

pub fn project_from_path(path: &Path) -> PiProject {
    let canonical = normalize_project_path(path);
    let name = canonical
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("workspace")
        .to_string();
    PiProject {
        id: derive_project_id(&canonical),
        name,
        path: canonical.to_string_lossy().to_string(),
        last_session_id: None,
    }
}

impl ProjectRegistry {
    pub fn load(store_path: &Path) -> Result<Self, String> {
        read_json_or_default(store_path, "projects store")
    }

    pub fn save_atomic(&self, store_path: &Path) -> Result<(), String> {
        let _guard = PROJECTS_WRITE_LOCK
            .lock()
            .expect("projects write lock poisoned");
        let _file_lock = acquire_store_lock(store_path)?;
        if is_store_degraded(store_path) && fs::symlink_metadata(store_path).is_ok() {
            return Err(format!(
                "refusing to overwrite projects store {} after a degraded startup read",
                store_path.display()
            ));
        }
        Self::load(store_path)?;
        self.save_atomic_unlocked(store_path)?;
        set_store_degraded(store_path, false);
        Ok(())
    }

    fn save_atomic_unlocked(&self, store_path: &Path) -> Result<(), String> {
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize projects store: {}", e))?;
        atomic_write_bytes(store_path, json.as_bytes(), false)
            .map_err(|e| format!("failed to persist projects store: {}", e))
    }

    pub fn active_project(&self) -> Option<&PiProject> {
        if let Some(active_path) = self.active_project_path.as_deref() {
            if let Some(found) = self.projects.iter().find(|p| p.path == active_path) {
                return Some(found);
            }
        }
        self.projects.first()
    }

    pub fn add_project(&mut self, path: &Path) -> Result<PiProject, String> {
        let canonical = validate_project_dir(path)?;
        let canonical_str = canonical.to_string_lossy().to_string();

        if let Some(existing) = self.projects.iter().find(|p| {
            p.path == canonical_str || normalize_project_path(Path::new(&p.path)) == canonical
        }) {
            let project = existing.clone();
            self.active_project_path = Some(project.path.clone());
            return Ok(project);
        }

        let project = project_from_path(&canonical);
        self.active_project_path = Some(project.path.clone());
        self.projects.push(project.clone());
        Ok(project)
    }

    pub fn remove_project(
        &mut self,
        path: &Path,
    ) -> Result<(bool, bool, Option<PiProject>), String> {
        let raw_str = path.to_string_lossy().to_string();
        if raw_str.trim().is_empty() {
            return Err("project path must not be empty".to_string());
        }
        let target_canonical = normalize_project_path(path);
        let target_str = target_canonical.to_string_lossy().to_string();

        let prev_active = self.active_project_path.clone();
        let before_len = self.projects.len();
        self.projects.retain(|p| {
            p.path != raw_str
                && p.path != target_str
                && normalize_project_path(Path::new(&p.path)) != target_canonical
        });
        let removed = self.projects.len() < before_len;

        let active_was_removed = prev_active.as_deref().is_some_and(|active| {
            active == raw_str
                || active == target_str
                || normalize_project_path(Path::new(active)) == target_canonical
        });

        if active_was_removed {
            self.active_project_path = self.projects.first().map(|p| p.path.clone());
        } else if self.active_project_path.is_none() {
            self.active_project_path = self.projects.first().map(|p| p.path.clone());
        }

        let new_active = self.active_project().cloned();
        Ok((removed, active_was_removed, new_active))
    }

    pub fn set_active_project(&mut self, path: &Path) -> Result<PiProject, String> {
        self.add_project(path)
    }

    pub fn set_last_session_id(&mut self, project_id: &str, session_id: Option<&str>) -> bool {
        let normalized = session_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let Some(project) = self.projects.iter_mut().find(|p| p.id == project_id) else {
            return false;
        };
        if project.last_session_id == normalized {
            return false;
        }
        project.last_session_id = normalized;
        true
    }
}

fn quarantine_store(store_path: &Path) -> io::Result<PathBuf> {
    let file_type = fs::symlink_metadata(store_path)?.file_type();
    if !file_type.is_file() && !file_type.is_symlink() {
        return Err(io::Error::other("store path is not a file"));
    }
    let mut timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    loop {
        let mut name = store_path.as_os_str().to_os_string();
        name.push(format!(".corrupt-{timestamp}"));
        let backup = PathBuf::from(name);
        match fs::symlink_metadata(&backup) {
            Ok(_) => timestamp += 1,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                fs::rename(store_path, &backup)?;
                return Ok(backup);
            }
            Err(err) => return Err(err),
        }
    }
}

pub fn load_or_init_projects(store_path: &Path, default_cwd: &Path) -> ProjectRegistry {
    let _guard = PROJECTS_WRITE_LOCK
        .lock()
        .expect("projects write lock poisoned");
    let (mut registry, can_save) = match read_json_or_default_typed::<ProjectRegistry>(store_path) {
        Ok(registry) => {
            set_store_degraded(store_path, false);
            (registry, true)
        }
        Err(err @ JsonReadError::Parse(_)) => {
            let msg = err.format(store_path, "projects store");
            let can_save = match quarantine_store(store_path) {
                Ok(backup) => {
                    eprintln!(
                        "Warning: {msg}. Preserved the projects store at {}.",
                        backup.display()
                    );
                    true
                }
                Err(backup_err) => {
                    eprintln!(
                        "Warning: {msg}. Could not preserve the projects store: {backup_err}"
                    );
                    false
                }
            };
            set_store_degraded(store_path, !can_save);
            (ProjectRegistry::default(), can_save)
        }
        Err(err @ JsonReadError::Io(_)) => {
            let msg = err.format(store_path, "projects store");
            eprintln!("Warning: {msg}. Keeping existing projects store untouched.");
            set_store_degraded(store_path, true);
            (ProjectRegistry::default(), false)
        }
    };

    let mut seen = HashSet::new();
    registry.projects.retain(|p| {
        let norm = normalize_project_path(Path::new(&p.path))
            .to_string_lossy()
            .to_string();
        seen.insert(norm)
    });

    if registry.projects.is_empty() {
        registry.projects.push(project_from_path(default_cwd));
        registry.active_project_path = None;
    }

    let has_valid_active = registry
        .active_project_path
        .as_deref()
        .is_some_and(|active| registry.projects.iter().any(|p| p.path == active));
    if !has_valid_active {
        registry.active_project_path = registry.projects.first().map(|p| p.path.clone());
        if can_save {
            if let Err(err) = registry.save_atomic_unlocked(store_path) {
                eprintln!("Warning: {err}");
            }
        }
    }

    registry
}
