
pub use crate::projects::{PiProject, PiSessionSummary};

use crate::attachments::{validate_pending_attachments, PendingAttachment};
use crate::extension_ui::{
    DialogId, ExtensionUiAnswer, ExtensionUiEffectPayload, ExtensionUiError,
};
use crate::fs_util::opt_str;
use crate::pi_session::{
    EventSink, PiRpcCommand, PiRpcResponse, PiSessionConfig, PiSessionError, PiSessionSupervisor,
    PiUiEvent, ReloadDisposition, ReloadHook, ShutdownState, TrackedDelegationSummary,
    BASH_COMMAND_TIMEOUT,
};
use crate::projects::{
    default_pi_sessions_root, default_projects_store_path, default_session_meta_path,
    delete_session_file_with_root, load_archived_session_ids_from, load_or_init_projects,
    merge_live_sessions_and_disk, normalize_project_path, project_from_path,
    scan_project_sessions_with_archived, set_session_archived_at,
    try_load_archived_session_ids_from, ProjectRegistry,
};
use crate::providers::{
    build_pi_provider_env, default_store_path, ensure_verity_pi_extension_path, ProviderStore,
};
use crate::snapshots::{
    capture_snapshot, find_checkpoint_with_lineage, load_checkpoint_store, load_session_lineage,
    normalize_prompt_preview, record_session_lineage_edges, record_turn_checkpoint,
    recover_project_restore, redo_last_revert, redo_targeted_revert_checked,
    revert_to_snapshot_for_session, save_last_redo,
};
use std::collections::{HashMap, HashSet};
use std::env;
#[cfg(test)]
use std::fs;
use std::path::{Path, PathBuf};
#[cfg(any(test, target_os = "macos", target_os = "linux", windows))]
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use tauri::{AppHandle, Emitter, Runtime, State};
#[cfg(test)]
use verity_core::json::parse_json;
use verity_core::json::JsonValue;

pub const PI_EVENT_NAME: &str = "pi:event";

#[derive(Debug, PartialEq, Eq)]
pub enum VerityBinError {
    RelativeOverride(PathBuf),
    MissingOverride(PathBuf),
}

impl std::fmt::Display for VerityBinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RelativeOverride(path) => write!(
                f,
                "VERITY_MCP_BIN must be an absolute path: {}",
                path.display()
            ),
            Self::MissingOverride(path) => write!(
                f,
                "VERITY_MCP_BIN does not name a CLI file: {}",
                path.display()
            ),
        }
    }
}

pub fn resolve_verity_mcp_bin() -> Result<Option<PathBuf>, VerityBinError> {
    let explicit = env::var_os("VERITY_MCP_BIN");
    let exe = env::current_exe().ok();
    let paths = env::var_os("PATH").unwrap_or_default();
    resolve_verity_mcp_bin_from(
        explicit.as_deref(),
        exe.as_deref(),
        env::split_paths(&paths),
        Path::is_file,
    )
}

fn resolve_verity_mcp_bin_from(
    explicit: Option<&std::ffi::OsStr>,
    current_exe: Option<&Path>,
    paths: impl IntoIterator<Item = PathBuf>,
    is_file: impl Fn(&Path) -> bool,
) -> Result<Option<PathBuf>, VerityBinError> {
    if let Some(explicit) = explicit.filter(|value| !value.to_string_lossy().trim().is_empty()) {
        let path = PathBuf::from(explicit.to_string_lossy().trim());
        if !path.is_absolute() {
            return Err(VerityBinError::RelativeOverride(path));
        }
        return if is_file(&path) {
            Ok(Some(path))
        } else {
            Err(VerityBinError::MissingOverride(path))
        };
    }
    let bin_name = if cfg!(windows) {
        "verity.exe"
    } else {
        "verity"
    };

    if let Some(exe) = current_exe.filter(|exe| exe.is_absolute()) {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(bin_name);
            if is_file(&sibling) {
                return Ok(Some(sibling));
            }
        }
    }

    for dir in paths.into_iter().filter(|dir| dir.is_absolute()) {
        let candidate = dir.join(bin_name);
        if is_file(&candidate) {
            return Ok(Some(candidate));
        }
    }

    Ok(None)
}

pub fn build_pi_launch_env(
    store: &ProviderStore,
    verity_mcp_bin: Option<&Path>,
) -> Vec<(String, String)> {
    let mut env_pairs = build_pi_provider_env(store);
    let bin = verity_mcp_bin
        .map(|path| path.to_string_lossy())
        .unwrap_or_default();
    let args = if bin.is_empty() { "" } else { "mcp" };
    env_pairs.push(("VERITY_MCP_ARGS".to_string(), args.to_string()));
    env_pairs.push(("VERITY_MCP_BIN".to_string(), bin.into_owned()));
    env_pairs
}

pub fn build_default_pi_config(
    project_path: PathBuf,
    extension_path: Option<&Path>,
) -> PiSessionConfig {
    let cfg = PiSessionConfig::default_pi(project_path);
    match extension_path {
        Some(path) => cfg.with_extension(path),
        None => cfg,
    }
}

pub fn validate_external_open_url(raw: &str) -> Result<String, String> {
    verity_core::provider::validate_external_open_url(raw).map_err(|e| e.to_string())
}

#[cfg(windows)]
mod windows_browser {
    use std::ffi::c_void;
    use std::ptr;

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            window: *mut c_void,
            operation: *const u16,
            file: *const u16,
            parameters: *const u16,
            directory: *const u16,
            show: i32,
        ) -> isize;
    }

    pub(super) fn open(url: &str) -> Result<(), String> {
        open_with(url, |operation, file| unsafe {
            ShellExecuteW(
                ptr::null_mut(),
                operation,
                file,
                ptr::null(),
                ptr::null(),
                1,
            )
        })
    }

    fn open_with(
        url: &str,
        execute: impl FnOnce(*const u16, *const u16) -> isize,
    ) -> Result<(), String> {
        let operation: Vec<u16> = "open".encode_utf16().chain(Some(0)).collect();
        let file: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
        let result = execute(operation.as_ptr(), file.as_ptr());
        if result <= 32 {
            return Err(format!(
                "failed to launch browser: ShellExecuteW returned {result}"
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn native_open_receives_entire_url_as_one_utf16_file_argument() {
            let url = "https://example.test/auth?a=1&echo(VERITY_SHELL_MARKER&b=%22ok%22#雪";
            open_with(url, |operation, file| {
                let expected_operation: Vec<u16> = "open\0".encode_utf16().collect();
                let expected_file: Vec<u16> = url.encode_utf16().chain(Some(0)).collect();
                unsafe {
                    assert_eq!(
                        std::slice::from_raw_parts(operation, expected_operation.len()),
                        expected_operation
                    );
                    assert_eq!(
                        std::slice::from_raw_parts(file, expected_file.len()),
                        expected_file
                    );
                }
                33
            })
            .unwrap();
        }

        #[test]
        fn native_open_reports_os_errors() {
            for code in [0, 2, 5, 31, 32] {
                let error = open_with("https://example.test/", |_, _| code).unwrap_err();
                assert!(error.contains(&code.to_string()));
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux", windows))]
pub(crate) fn spawn_detached_reaped(mut cmd: Command, context: &str) -> Result<(), String> {
    #[cfg(unix)]
    let mut child = cmd.spawn().map_err(|e| format!("{context}: {e}"))?;
    #[cfg(not(unix))]
    let _ = cmd.spawn().map_err(|e| format!("{context}: {e}"))?;
    #[cfg(unix)]
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn launch_os_browser(url: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("open");
        cmd.arg(url);
        spawn_detached_reaped(cmd, "failed to launch browser")
    }
    #[cfg(target_os = "linux")]
    {
        let mut cmd = Command::new("xdg-open");
        cmd.arg(url);
        spawn_detached_reaped(cmd, "failed to launch browser")
    }
    #[cfg(windows)]
    {
        windows_browser::open(url)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = url;
        Err("opening external URLs is not supported on this platform".to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalOpenAction {
    OpenDirectory(PathBuf),
    OpenFile(PathBuf),
    /// Reveal an executable, script, shortcut, or unknown-extension file in the OS
    /// file explorer without executing it (prevents Windows ShellExecuteW / PATHEXT RCE).
    RevealInExplorer(PathBuf),
}

const SAFE_OPEN_FILE_EXTENSIONS: &[&str] = &[
    "md", "markdown", "txt", "text", "log", "rst", "adoc", "org", "tex", "bib", "pdf", "json",
    "jsonc", "jsonl", "yaml", "yml", "toml", "ini", "cfg", "conf", "xml", "csv", "tsv", "sql",
    "graphql", "proto", "rs", "ts", "tsx", "css", "scss", "less", "vue", "svelte", "go", "java",
    "kt", "kts", "swift", "c", "h", "cc", "cpp", "cxx", "hpp", "hh", "cs", "fs", "zig", "nim",
    "lua", "r", "jl", "ex", "exs", "erl", "hs", "ml", "mli", "lean", "tla", "v", "agda", "idr",
    "nix", "tf", "hcl", "lock", "diff", "patch", "png", "jpg", "jpeg", "gif", "webp", "bmp", "ico",
    "svg", "tiff", "avif", "mp3", "wav", "ogg", "flac", "mp4", "webm", "mov", "docx", "xlsx",
    "pptx", "odt", "ods", "odp", "rtf",
];

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode_path(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let decoded = String::from_utf8(out)
        .map_err(|_| "Local path contains invalid UTF-8 percent-encoding".to_string())?;
    if decoded.chars().any(|c| c < ' ' || c == '\x7f') {
        return Err("Local path contains control characters".to_string());
    }
    Ok(decoded)
}

fn has_windows_drive_prefix(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\')
}

fn strip_line_col_suffix(s: &str) -> &str {
    let sep_idx = s.rfind(['/', '\\']).map(|i| i + 1).unwrap_or(0);
    let tail = &s[sep_idx..];
    let Some(last_colon) = tail.rfind(':') else {
        return s;
    };
    let after_last = &tail[last_colon + 1..];
    if after_last.is_empty() || !after_last.bytes().all(|b| b.is_ascii_digit()) {
        return s;
    }
    let before_last = &tail[..last_colon];
    if let Some(prev_colon) = before_last.rfind(':') {
        let mid = &before_last[prev_colon + 1..];
        let base = &before_last[..prev_colon];
        if !mid.is_empty()
            && mid.bytes().all(|b| b.is_ascii_digit())
            && !base.is_empty()
            && !(sep_idx == 0 && base.len() == 1 && base.as_bytes()[0].is_ascii_alphabetic())
        {
            return &s[..sep_idx + prev_colon];
        }
    }
    if before_last.is_empty()
        || (sep_idx == 0
            && before_last.len() == 1
            && before_last.as_bytes()[0].is_ascii_alphabetic())
    {
        return s;
    }
    &s[..sep_idx + last_colon]
}

fn has_non_drive_uri_scheme(s: &str) -> bool {
    if has_windows_drive_prefix(s) {
        return false;
    }
    let first_sep = s.find(['/', '\\']).unwrap_or(s.len());
    let head = &s[..first_sep];
    let Some(colon) = head.find(':') else {
        return false;
    };
    let scheme = &head[..colon];
    let bytes = scheme.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
}

fn home_dir_from_env() -> Option<PathBuf> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

pub fn parse_local_path_spec(raw: &str, home_dir: Option<&Path>) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Local path is empty".to_string());
    }
    if trimmed.chars().any(|c| c < ' ' || c == '\x7f') {
        return Err("Local path contains control characters".to_string());
    }

    let lower = trimmed.to_ascii_lowercase();
    if let Some(after_lower) = lower.strip_prefix("file://") {
        let after_scheme = &trimmed["file://".len()..];
        let path_part = if after_scheme.starts_with('/') {
            after_scheme
        } else if after_lower.starts_with("localhost/") {
            &after_scheme["localhost".len()..]
        } else {
            return Err("Remote file:// hosts are not allowed".to_string());
        };
        let without_frag = path_part.split('#').next().unwrap_or(path_part);
        let without_query = without_frag.split('?').next().unwrap_or(without_frag);
        let mut decoded = percent_decode_path(without_query)?;
        if decoded.starts_with('/') && has_windows_drive_prefix(&decoded[1..]) {
            decoded.remove(0);
        }
        let clean = strip_line_col_suffix(&decoded);
        if clean.is_empty() || clean.starts_with("\\\\") || clean.starts_with("//") {
            return Err("Network or empty file:// path is not allowed".to_string());
        }
        return Ok(PathBuf::from(clean));
    }

    let without_frag = trimmed.split('#').next().unwrap_or(trimmed);
    let decoded = percent_decode_path(without_frag)?;
    if decoded.starts_with("\\\\") || decoded.starts_with("//") {
        return Err("Network UNC paths are not allowed".to_string());
    }
    let clean = strip_line_col_suffix(&decoded);
    if clean.is_empty() {
        return Err("Local path is empty".to_string());
    }
    if has_non_drive_uri_scheme(clean) {
        return Err("Unsupported URI scheme in local path".to_string());
    }

    if clean == "~" || clean.starts_with("~/") || clean.starts_with("~\\") {
        let home = home_dir.ok_or_else(|| "Unable to resolve home directory".to_string())?;
        let rest = clean.get(2..).unwrap_or("");
        return Ok(if rest.is_empty() {
            home.to_path_buf()
        } else {
            home.join(rest)
        });
    }

    Ok(PathBuf::from(clean))
}

fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        let raw = path.to_string_lossy();
        if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{stripped}"));
        }
        if let Some(stripped) = raw.strip_prefix(r"\\?\") {
            return PathBuf::from(stripped);
        }
    }
    path.to_path_buf()
}

pub fn classify_local_open_action(path: PathBuf) -> LocalOpenAction {
    if path.is_dir() {
        return LocalOpenAction::OpenDirectory(path);
    }
    let trailing_dot = path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.ends_with('.'))
        .unwrap_or(false);
    if trailing_dot {
        return LocalOpenAction::RevealInExplorer(path);
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());
    if let Some(ext) = ext {
        if SAFE_OPEN_FILE_EXTENSIONS.contains(&ext.as_str()) {
            return LocalOpenAction::OpenFile(path);
        }
    }
    LocalOpenAction::RevealInExplorer(path)
}

pub fn resolve_local_open_target(
    raw: &str,
    workspace_path: Option<&str>,
) -> Result<LocalOpenAction, String> {
    let parsed = parse_local_path_spec(raw, home_dir_from_env().as_deref())?;
    let is_abs = parsed.is_absolute() || has_windows_drive_prefix(&parsed.to_string_lossy());
    let candidate = if is_abs {
        parsed
    } else {
        let ws = workspace_path
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                "Cannot resolve relative path without an active workspace".to_string()
            })?;
        Path::new(ws).join(&parsed)
    };
    let canonical = std::fs::canonicalize(&candidate)
        .map_err(|_| format!("Path does not exist: {}", candidate.display()))?;
    let clean = strip_windows_verbatim_prefix(&canonical);
    Ok(classify_local_open_action(clean))
}

fn launch_local_open_action(action: &LocalOpenAction) -> Result<(), String> {
    match action {
        LocalOpenAction::OpenDirectory(dir) => {
            #[cfg(windows)]
            {
                let mut cmd = Command::new("explorer.exe");
                cmd.arg(dir);
                spawn_detached_reaped(cmd, "failed to open folder in Explorer")
            }
            #[cfg(target_os = "macos")]
            {
                let mut cmd = Command::new("open");
                cmd.arg(dir);
                spawn_detached_reaped(cmd, "failed to open folder in Finder")
            }
            #[cfg(target_os = "linux")]
            {
                let mut cmd = Command::new("xdg-open");
                cmd.arg(dir);
                spawn_detached_reaped(cmd, "failed to open folder")
            }
            #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
            {
                let _ = dir;
                Err("opening folders is not supported on this platform".to_string())
            }
        }
        LocalOpenAction::OpenFile(file) => {
            #[cfg(windows)]
            {
                let target = file.to_string_lossy();
                windows_browser::open(&target)
            }
            #[cfg(target_os = "macos")]
            {
                let mut cmd = Command::new("open");
                cmd.arg(file);
                spawn_detached_reaped(cmd, "failed to open file")
            }
            #[cfg(target_os = "linux")]
            {
                let mut cmd = Command::new("xdg-open");
                cmd.arg(file);
                spawn_detached_reaped(cmd, "failed to open file")
            }
            #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
            {
                let _ = file;
                Err("opening files is not supported on this platform".to_string())
            }
        }
        LocalOpenAction::RevealInExplorer(file) => {
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                let target = file.to_string_lossy();
                if target.contains('"') {
                    return Err("Cannot reveal path containing quotes".to_string());
                }
                let mut cmd = Command::new("explorer.exe");
                cmd.raw_arg(format!("/select,\"{target}\""));
                spawn_detached_reaped(cmd, "failed to reveal file in Explorer")
            }
            #[cfg(target_os = "macos")]
            {
                let mut cmd = Command::new("open");
                cmd.arg("-R").arg(file);
                spawn_detached_reaped(cmd, "failed to reveal file in Finder")
            }
            #[cfg(target_os = "linux")]
            {
                let parent = file.parent().unwrap_or(file.as_path());
                let mut cmd = Command::new("xdg-open");
                cmd.arg(parent);
                spawn_detached_reaped(cmd, "failed to reveal file in file manager")
            }
            #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
            {
                let _ = file;
                Err("revealing files is not supported on this platform".to_string())
            }
        }
    }
}

fn checkpoint_candidates(sup: &PiSessionSupervisor) -> Option<Vec<ForkCandidate>> {
    let response = sup.rpc(PiRpcCommand::GetForkMessages).ok()?;
    let data = parse_data_json(&response)?;
    let count = fork_candidate_items(&data)?.len();
    let candidates = parse_fork_candidates(&data);
    (candidates.len() == count).then_some(candidates)
}

fn submitted_turn(
    sup: &PiSessionSupervisor,
    before: &[ForkCandidate],
    prompt: &str,
) -> Option<ForkCandidate> {
    // Pi can accept a prompt before its user entry appears in history.
    for attempt in 0..6 {
        if attempt != 0 {
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        let mut after = checkpoint_candidates(sup)?;
        if after.len() < before.len()
            || !after
                .iter()
                .zip(before)
                .all(|(a, b)| a.entry_id == b.entry_id)
        {
            return None;
        }
        if after.len() == before.len() {
            continue;
        }
        if after.len() != before.len() + 1 {
            return None;
        }
        let turn = after.pop()?;
        return (turn.role == "user"
            && !is_synthetic_local_entry_id(&turn.entry_id)
            && !before.iter().any(|old| old.entry_id == turn.entry_id)
            && !turn.preview.trim().is_empty()
            && turn
                .preview
                .split_whitespace()
                .eq(prompt.split_whitespace()))
        .then_some(turn);
    }
    None
}

struct Preferences {
    selected_model: Option<ModelOption>,
    thinking_level: ThinkingLevel,
    model_pending_sync: bool,
    thinking_level_pending_sync: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            selected_model: None,
            thinking_level: ThinkingLevel::Medium,
            model_pending_sync: false,
            thinking_level_pending_sync: false,
        }
    }
}

const MAX_CONCURRENT_SESSIONS: usize = 6;

struct SessionRuntimeEntry {
    supervisor: Arc<PiSessionSupervisor>,
    project_id: String,
    last_used_seq: u64,
    summary: Option<PiSessionSummary>,
}

#[derive(Default)]
struct SessionRuntimePool {
    entries: HashMap<String, SessionRuntimeEntry>,
    next_seq: u64,
}

impl SessionRuntimePool {
    fn touch_or_insert(
        &mut self,
        session_id: String,
        project_id: String,
        supervisor: Arc<PiSessionSupervisor>,
    ) -> Vec<Arc<PiSessionSupervisor>> {
        if session_id.trim().is_empty() {
            return Vec::new();
        }
        self.entries.retain(|_, entry| {
            entry.supervisor.shutdown_status() != ShutdownState::Stopped
                || entry.supervisor.is_alive()
        });
        let existing_summary = self
            .entries
            .get(&session_id)
            .and_then(|entry| entry.summary.clone());
        self.entries
            .retain(|k, entry| k == &session_id || !Arc::ptr_eq(&entry.supervisor, &supervisor));

        self.next_seq = self.next_seq.saturating_add(1);
        let seq = self.next_seq;
        self.entries.insert(
            session_id.clone(),
            SessionRuntimeEntry {
                supervisor,
                project_id,
                last_used_seq: seq,
                summary: existing_summary,
            },
        );

        let mut evicted = Vec::new();
        while self.entries.len() > MAX_CONCURRENT_SESSIONS {
            let candidate = self
                .entries
                .iter()
                .filter(|(k, entry)| {
                    k.as_str() != session_id.as_str()
                        && entry.supervisor.shutdown_status() == ShutdownState::Running
                        && entry.supervisor.activity().is_idle()
                })
                .min_by_key(|(_, entry)| entry.last_used_seq)
                .map(|(k, _)| k.clone());
            let Some(evict_key) = candidate else {
                break;
            };
            if let Some(entry) = self.entries.remove(&evict_key) {
                evicted.push(entry.supervisor);
            }
        }
        evicted
    }

    fn get_live(&mut self, session_id: &str, project_id: &str) -> Option<Arc<PiSessionSupervisor>> {
        let entry = self.entries.get_mut(session_id)?;
        if entry.project_id != project_id
            || entry.supervisor.shutdown_status() != ShutdownState::Running
            || !entry.supervisor.is_alive()
        {
            return None;
        }
        self.next_seq = self.next_seq.saturating_add(1);
        entry.last_used_seq = self.next_seq;
        Some(Arc::clone(&entry.supervisor))
    }

    fn take(&mut self, session_id: &str) -> Option<Arc<PiSessionSupervisor>> {
        self.entries
            .remove(session_id)
            .map(|entry| entry.supervisor)
    }

    fn remove_ptr(&mut self, target: &Arc<PiSessionSupervisor>) {
        self.entries
            .retain(|_, entry| !Arc::ptr_eq(&entry.supervisor, target));
    }

    fn drain_project(
        &mut self,
        project_id: &str,
        canonical_project: &Path,
    ) -> Vec<Arc<PiSessionSupervisor>> {
        let mut drained = Vec::new();
        self.entries.retain(|_, entry| {
            let matches = entry.project_id == project_id
                || normalize_project_path(entry.supervisor.cwd()) == canonical_project;
            if matches {
                drained.push(Arc::clone(&entry.supervisor));
                false
            } else {
                true
            }
        });
        drained
    }

    fn has_live(&self) -> bool {
        self.entries
            .values()
            .any(|entry| entry.supervisor.is_alive())
    }

    fn has_draining(&self) -> bool {
        self.entries
            .values()
            .any(|entry| entry.supervisor.shutdown_status() == ShutdownState::Draining)
    }

    fn update_summary(&mut self, summary: PiSessionSummary) {
        if let Some(entry) = self.entries.get_mut(&summary.id) {
            entry.summary = Some(summary);
        }
    }

    fn live_summaries(&self, archived_ids: &HashSet<String>) -> Vec<PiSessionSummary> {
        let mut items: Vec<(u64, PiSessionSummary)> = self
            .entries
            .values()
            .filter(|entry| {
                entry.supervisor.shutdown_status() == ShutdownState::Running
                    && entry.supervisor.is_alive()
            })
            .filter_map(|entry| {
                let mut summary = entry.summary.clone()?;
                if summary.id.trim().is_empty() || summary.id.starts_with("__streaming-") {
                    return None;
                }
                summary.archived = archived_ids.contains(&summary.id);
                Some((entry.last_used_seq, summary))
            })
            .collect();
        items.sort_by_key(|a| std::cmp::Reverse(a.0));
        items.into_iter().map(|(_, s)| s).collect()
    }
}

struct PiAppStateInner {
    stream: Mutex<WorkspaceStream>,
    switch_lock: Mutex<()>,
    supervisor: Mutex<Option<Arc<PiSessionSupervisor>>>,
    session_pool: Mutex<SessionRuntimePool>,
    supervisor_transition: Mutex<()>,
    default_cwd: PathBuf,
    projects_store_path: PathBuf,
    session_meta_path: PathBuf,
    registry: Mutex<ProjectRegistry>,
    workspace_transition: Mutex<()>,
    pending_supervisor: Mutex<Option<Arc<PiSessionSupervisor>>>,
    provider_store_path: PathBuf,
    base_config: Option<PiSessionConfig>,
    preferences: Mutex<Preferences>,
    provider_reload_pending: Arc<AtomicBool>,
    provider_config_rev: AtomicU64,
    abort_epoch: AtomicU64,
    active_session_id: Mutex<Option<String>>,
    session_parents: Mutex<HashMap<String, String>>,
}

impl PiAppStateInner {
    fn lock_supervisors(&self) -> Result<std::sync::MutexGuard<'_, ()>, String> {
        self.supervisor_transition.try_lock().map_err(|_| {
            "Pi is changing sessions or shutting down. Retry when it settles.".to_string()
        })
    }

    fn stop_supervisor(slot: &Mutex<Option<Arc<PiSessionSupervisor>>>) -> Result<(), String> {
        let owner = slot.lock().expect("supervisor lock poisoned").clone();
        if let Some(sup) = owner {
            sup.shutdown();
            if sup.shutdown_status() != ShutdownState::Stopped {
                return Err("Pi shutdown has not settled. Its supervisor was retained; retry shutdown before continuing.".to_string());
            }
            let mut guard = slot.lock().expect("supervisor lock poisoned");
            if guard.as_ref().is_some_and(|owner| Arc::ptr_eq(owner, &sup)) {
                guard.take();
            }
        }
        Ok(())
    }

    fn stop_pooled_supervisors(
        &self,
        already_stopped: &[Arc<PiSessionSupervisor>],
    ) -> Result<(), String> {
        let entries: Vec<(String, Arc<PiSessionSupervisor>)> = self
            .session_pool
            .lock()
            .expect("session_pool lock poisoned")
            .entries
            .iter()
            .map(|(k, v)| (k.clone(), Arc::clone(&v.supervisor)))
            .collect();
        let mut seen: Vec<Arc<PiSessionSupervisor>> = already_stopped.to_vec();
        let mut first_err: Option<String> = None;
        for (key, sup) in entries {
            if !seen.iter().any(|prev| Arc::ptr_eq(prev, &sup)) {
                sup.shutdown();
                seen.push(Arc::clone(&sup));
            }
            if sup.shutdown_status() == ShutdownState::Stopped {
                let mut pool = self
                    .session_pool
                    .lock()
                    .expect("session_pool lock poisoned");
                if pool
                    .entries
                    .get(&key)
                    .is_some_and(|e| Arc::ptr_eq(&e.supervisor, &sup))
                {
                    pool.entries.remove(&key);
                }
            } else if first_err.is_none() {
                first_err = Some("Pi shutdown has not settled. Its supervisor was retained; retry shutdown before continuing.".to_string());
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn shutdown(&self) -> Result<(), String> {
        let _transition = self.lock_supervisors()?;
        let mut seen: Vec<Arc<PiSessionSupervisor>> = Vec::new();
        let pending_sup = self
            .pending_supervisor
            .lock()
            .expect("pending supervisor lock poisoned")
            .clone();
        let pending = Self::stop_supervisor(&self.pending_supervisor);
        if let Some(sup) = pending_sup {
            seen.push(sup);
        }
        let active_sup = self
            .supervisor
            .lock()
            .expect("supervisor lock poisoned")
            .clone();
        let active = if let Some(ref sup) = active_sup {
            if seen.iter().any(|prev| Arc::ptr_eq(prev, sup)) {
                if sup.shutdown_status() == ShutdownState::Stopped {
                    let mut guard = self.supervisor.lock().expect("supervisor lock poisoned");
                    if guard.as_ref().is_some_and(|owner| Arc::ptr_eq(owner, sup)) {
                        guard.take();
                    }
                    Ok(())
                } else {
                    Err("Pi shutdown has not settled. Its supervisor was retained; retry shutdown before continuing.".to_string())
                }
            } else {
                let res = Self::stop_supervisor(&self.supervisor);
                seen.push(Arc::clone(sup));
                res
            }
        } else {
            Ok(())
        };
        let pooled = self.stop_pooled_supervisors(&seen);
        pending.and(active).and(pooled)
    }
}

impl Drop for PiAppStateInner {
    fn drop(&mut self) {
        if let Err(error) = self.shutdown() {
            eprintln!("{error} Unsettled Pi owners are retained until process exit.");
            for slot in [&self.supervisor, &self.pending_supervisor] {
                if let Some(owner) = slot.lock().expect("supervisor lock poisoned").take() {
                    std::mem::forget(owner);
                }
            }
            let mut pool = self
                .session_pool
                .lock()
                .expect("session_pool lock poisoned");
            for (_, entry) in pool.entries.drain() {
                std::mem::forget(entry.supervisor);
            }
        }
    }
}

#[derive(Clone)]
pub struct PiAppState {
    inner: Arc<PiAppStateInner>,
}

impl PiAppState {
    fn prefs(&self) -> std::sync::MutexGuard<'_, Preferences> {
        self.inner
            .preferences
            .lock()
            .expect("preferences lock poisoned")
    }

    pub fn delegation_selection(
        &self,
        expected: &verity_core::delegation::Execution,
    ) -> Result<Vec<(String, String)>, String> {
        let (selected, thinking) = {
            let prefs = self
                .inner
                .preferences
                .lock()
                .map_err(|_| "Model selection unavailable")?;
            (
                prefs
                    .selected_model
                    .clone()
                    .ok_or("Select a model before delegation")?,
                prefs.thinking_level,
            )
        };
        if selected.provider != expected.provider
            || selected.model_id != expected.model
            || expected.thinking.as_deref() != Some(thinking.as_str())
        {
            return Err("Model or thinking selection changed; refresh and retry delegation".into());
        }
        let mut store = ProviderStore::load(&self.inner.provider_store_path)
            .map_err(|_| "Could not read selected provider configuration")?;
        store
            .profiles
            .retain(|profile| profile.id == selected.provider);
        Ok(build_pi_provider_env(&store))
    }

    fn new_inner(
        default_cwd: PathBuf,
        projects_store_path: PathBuf,
        session_meta_path: PathBuf,
        provider_store_path: PathBuf,
        base_config: Option<PiSessionConfig>,
    ) -> Self {
        let registry = load_or_init_projects(&projects_store_path, &default_cwd);
        Self {
            inner: Arc::new(PiAppStateInner {
                stream: Mutex::new(WorkspaceStream::default()),
                switch_lock: Mutex::new(()),
                supervisor: Mutex::new(None),
                session_pool: Mutex::new(SessionRuntimePool::default()),
                supervisor_transition: Mutex::new(()),
                default_cwd,
                projects_store_path,
                session_meta_path,
                registry: Mutex::new(registry),
                workspace_transition: Mutex::new(()),
                pending_supervisor: Mutex::new(None),
                provider_store_path,
                base_config,
                preferences: Mutex::new(Preferences::default()),
                provider_reload_pending: Arc::new(AtomicBool::new(false)),
                provider_config_rev: AtomicU64::new(0),
                abort_epoch: AtomicU64::new(0),
                active_session_id: Mutex::new(None),
                session_parents: Mutex::new(HashMap::new()),
            }),
        }
    }

    pub fn new_default() -> Self {
        let default_cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::new_inner(
            default_cwd,
            default_projects_store_path(),
            default_session_meta_path(),
            default_store_path(),
            None,
        )
    }

    pub fn with_config(
        project_path: PathBuf,
        provider_store_path: PathBuf,
        base_config: PiSessionConfig,
    ) -> Self {
        let projects_store_path = provider_store_path.with_file_name("projects.json");
        let session_meta_path = provider_store_path.with_file_name("session-meta.json");
        Self::new_inner(
            project_path,
            projects_store_path,
            session_meta_path,
            provider_store_path,
            Some(base_config),
        )
    }

    pub fn project_path(&self) -> PathBuf {
        let guard = self.inner.registry.lock().expect("registry lock poisoned");
        guard
            .active_project()
            .map(|p| PathBuf::from(&p.path))
            .unwrap_or_else(|| self.inner.default_cwd.clone())
    }

    fn snapshot_projects(&self) -> (Vec<PiProject>, PiProject) {
        let guard = self.inner.registry.lock().expect("registry lock poisoned");
        if guard.projects.is_empty() {
            let fallback = project_from_path(&self.inner.default_cwd);
            return (vec![fallback.clone()], fallback);
        }
        let active = guard
            .active_project()
            .cloned()
            .unwrap_or_else(|| guard.projects[0].clone());
        (guard.projects.clone(), active)
    }

    pub fn notify_providers_changed(&self) {
        let _workspace = self.lock_workspace();
        self.inner
            .provider_config_rev
            .fetch_add(1, Ordering::AcqRel);

        let active = {
            let guard = self
                .inner
                .supervisor
                .lock()
                .expect("supervisor lock poisoned");
            guard.as_ref().filter(|s| s.is_alive()).cloned()
        };
        let mut to_shutdown: Vec<Arc<PiSessionSupervisor>> = Vec::new();

        if let Some(ref sup) = active {
            match sup.request_provider_reload() {
                Ok(ReloadDisposition::ExecutedImmediately) => {
                    self.inner
                        .provider_reload_pending
                        .store(true, Ordering::Release);
                    if let Ok(_transition) = self.inner.lock_supervisors() {
                        let mut guard = self
                            .inner
                            .supervisor
                            .lock()
                            .expect("supervisor lock poisoned");
                        if guard.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, sup)) {
                            guard.take();
                        }
                        self.inner
                            .session_pool
                            .lock()
                            .expect("session_pool lock poisoned")
                            .remove_ptr(sup);
                        to_shutdown.push(Arc::clone(sup));
                    }
                }
                Ok(ReloadDisposition::DeferredUntilSettled) => {}
                Err(_) => {
                    self.inner
                        .provider_reload_pending
                        .store(true, Ordering::Release);
                }
            }
        }

        let pooled_candidates: Vec<(String, Arc<PiSessionSupervisor>)> = self
            .inner
            .session_pool
            .lock()
            .expect("session_pool lock poisoned")
            .entries
            .iter()
            .filter(|(_, entry)| {
                active
                    .as_ref()
                    .is_none_or(|a| !Arc::ptr_eq(a, &entry.supervisor))
            })
            .map(|(k, entry)| (k.clone(), Arc::clone(&entry.supervisor)))
            .collect();

        for (key, sup) in pooled_candidates {
            if !sup.is_alive() {
                continue;
            }
            if sup.shutdown_status() == ShutdownState::Running && sup.activity().is_idle() {
                let mut pool = self
                    .inner
                    .session_pool
                    .lock()
                    .expect("session_pool lock poisoned");
                if pool
                    .entries
                    .get(&key)
                    .is_some_and(|e| Arc::ptr_eq(&e.supervisor, &sup))
                {
                    pool.entries.remove(&key);
                }
                if !to_shutdown.iter().any(|prev| Arc::ptr_eq(prev, &sup)) {
                    to_shutdown.push(sup);
                }
            } else {
                let _ = sup.request_provider_reload();
            }
        }

        for sup in to_shutdown {
            sup.shutdown();
        }
    }

    pub fn ensure_supervisor_with_sink(
        &self,
        event_sink: EventSink,
    ) -> Result<Arc<PiSessionSupervisor>, String> {
        let project = self.project_path();
        recover_project_restore(&project)?;
        self.ensure_recovered_supervisor(project, event_sink)
    }

    fn ensure_recovered_supervisor(
        &self,
        project: PathBuf,
        event_sink: EventSink,
    ) -> Result<Arc<PiSessionSupervisor>, String> {
        let _transition = self.inner.lock_supervisors()?;
        let pending = self
            .inner
            .pending_supervisor
            .lock()
            .expect("pending supervisor lock poisoned")
            .clone();
        if let Some(pending) = pending {
            if pending.shutdown_status() == ShutdownState::Running {
                return Err("Pi is preparing another session. Retry when it settles.".to_string());
            }
            PiAppStateInner::stop_supervisor(&self.inner.pending_supervisor)?;
        }
        let existing = self
            .inner
            .supervisor
            .lock()
            .expect("supervisor lock poisoned")
            .clone();
        let current_rev = self.inner.provider_config_rev.load(Ordering::Acquire);
        let reload_requested = self.inner.provider_reload_pending.load(Ordering::Acquire)
            || existing
                .as_ref()
                .is_some_and(|sup| sup.provider_config_rev() != current_rev);
        let (was_connected, may_replace) = {
            let stream = self.inner.stream.lock().expect("workspace stream poisoned");
            let connected = matches!(stream.phase, WorkspacePhase::Connected);
            let may_replace = stream.emit.is_none()
                || matches!(stream.phase, WorkspacePhase::Switching { .. })
                || (reload_requested && connected);
            (connected, may_replace)
        };
        if let Some(existing) = existing {
            let should_recycle = may_replace && reload_requested && existing.activity().is_idle();
            if existing.shutdown_status() == ShutdownState::Running
                && existing.is_alive()
                && !should_recycle
            {
                return Ok(existing);
            }
            if !may_replace {
                return Err("Pi is disconnected. Reconnect before retrying.".to_string());
            }
            PiAppStateInner::stop_supervisor(&self.inner.supervisor)?;
        }

        if !may_replace {
            return Err("Pi is disconnected. Reconnect before retrying.".to_string());
        }
        let reload_pending = self
            .inner
            .provider_reload_pending
            .swap(false, Ordering::AcqRel);
        let arc = self
            .spawn_supervisor(project, event_sink)
            .inspect_err(|_| {
                if reload_pending {
                    self.inner
                        .provider_reload_pending
                        .store(true, Ordering::Release);
                }
            })?;
        let mut adopted_blank_session_id: Option<String> = None;
        if reload_pending && was_connected {
            match self.resume_session_after_provider_reload(&arc) {
                Ok(adopted) => {
                    adopted_blank_session_id = adopted;
                }
                Err(err) => {
                    arc.shutdown();
                    self.inner
                        .provider_reload_pending
                        .store(true, Ordering::Release);
                    let mut stream = self.inner.stream.lock().expect("workspace stream poisoned");
                    stream
                        .children
                        .retain(|_, child| child.upgrade().is_some_and(|c| !Arc::ptr_eq(&c, &arc)));
                    stream.streaming = false;
                    stream.active_source = None;
                    stream.phase = WorkspacePhase::Disconnected;
                    stream.last_error = Some(err.clone());
                    stream.publish();
                    return Err(err);
                }
            }
        }
        *self
            .inner
            .supervisor
            .lock()
            .expect("supervisor lock poisoned") = Some(Arc::clone(&arc));
        {
            let mut stream = self.inner.stream.lock().expect("workspace stream poisoned");
            if matches!(stream.phase, WorkspacePhase::Connected) {
                if let Some(source) = stream.children.iter().find_map(|(source, child)| {
                    child
                        .upgrade()
                        .filter(|c| Arc::ptr_eq(c, &arc))
                        .map(|_| *source)
                }) {
                    stream.active_source = Some(source);
                    if let Some(ref fresh_id) = adopted_blank_session_id {
                        stream.bind_source_session(source, fresh_id);
                        stream.publish();
                    }
                    stream.prune_dead_children();
                }
            }
        }
        if let Some(fresh_id) = adopted_blank_session_id {
            let (_, current_project) = self.snapshot_projects();
            self.register_session_supervisor(&fresh_id, &current_project.id, &arc);
        }

        self.replay_pending_preferences(&arc);
        Ok(arc)
    }
}
