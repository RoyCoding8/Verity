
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

    fn resume_session_after_provider_reload(
        &self,
        sup: &PiSessionSupervisor,
    ) -> Result<Option<String>, String> {
        let (expected_session_id, confirmed_path, is_untouched_blank) = {
            let active = self
                .inner
                .active_session_id
                .lock()
                .expect("active_session_id lock poisoned")
                .clone()
                .filter(|id| !id.is_empty());
            let stream = self.inner.stream.lock().expect("workspace stream poisoned");
            let expected = active.or_else(|| {
                stream
                    .confirmed
                    .as_ref()
                    .map(|data| data.active_session_id.clone())
                    .filter(|id| !id.is_empty())
            });
            let confirmed_path = expected.as_deref().and_then(|id| {
                stream.confirmed.as_ref().and_then(|data| {
                    data.sessions
                        .iter()
                        .find(|s| s.id == id && !s.path.trim().is_empty())
                        .map(|s| s.path.clone())
                })
            });
            let is_untouched_blank =
                confirmed_path.is_none()
                    && expected.as_deref().is_some_and(|id| {
                        stream.confirmed.as_ref().is_some_and(|data| {
                            data.active_session_id == id
                                && data.messages.is_empty()
                                && data.sessions.iter().find(|s| s.id == id).is_none_or(|s| {
                                    s.message_count == 0 && s.path.trim().is_empty()
                                })
                        })
                    });
            (expected, confirmed_path, is_untouched_blank)
        };
        let Some(expected_id) = expected_session_id else {
            return Ok(None);
        };
        let state_resp = sup.rpc(PiRpcCommand::GetState).map_err(|e| e.to_string())?;
        let current_id = parse_data_json(&state_resp)
            .and_then(|data| opt_str(&data, &["sessionId", "id", "session_id"]));
        if current_id.as_deref() == Some(expected_id.as_str()) {
            return Ok(None);
        }
        let session_path = confirmed_path
            .filter(|p| !p.trim().is_empty() && Path::new(p).is_file())
            .or_else(|| {
                let (_, current_project) = self.snapshot_projects();
                self.saved_session(&current_project, &expected_id)
                    .ok()
                    .map(|s| s.path)
                    .filter(|p| !p.trim().is_empty() && Path::new(p).is_file())
            });
        let Some(session_path) = session_path else {
            // An untouched blank chat has no .jsonl file on disk yet; adopt the
            // replacement child's fresh confirmed session ID instead of disconnecting.
            if is_untouched_blank {
                if let Some(fresh_id) = current_id.filter(|id| !id.trim().is_empty()) {
                    *self
                        .inner
                        .active_session_id
                        .lock()
                        .expect("active_session_id lock poisoned") = Some(fresh_id.clone());
                    let mut stream = self.inner.stream.lock().expect("workspace stream poisoned");
                    if let Some(confirmed) = stream.confirmed.as_mut() {
                        confirmed.active_session_id = fresh_id.clone();
                        if let Some(sess) =
                            confirmed.sessions.iter_mut().find(|s| s.id == expected_id)
                        {
                            sess.id = fresh_id.clone();
                        }
                    }
                    return Ok(Some(fresh_id));
                }
            }
            return Err(
                "Pi restarted for updated providers, but the active chat file could not be resumed. Reconnect to continue."
                    .to_string(),
            );
        };
        let switch_resp = sup
            .rpc(PiRpcCommand::SwitchSession { session_path })
            .map_err(|e| e.to_string())?;
        if activation_cancelled(&switch_resp) {
            return Err(
                "Pi cancelled resuming the active chat after provider reload. Reconnect to continue."
                    .to_string(),
            );
        }
        let resumed_resp = sup.rpc(PiRpcCommand::GetState).map_err(|e| e.to_string())?;
        let resumed_id = parse_data_json(&resumed_resp)
            .and_then(|data| opt_str(&data, &["sessionId", "id", "session_id"]));
        if resumed_id.as_deref() != Some(expected_id.as_str()) {
            return Err(
                "Pi did not resume the active chat after provider reload. Reconnect to continue."
                    .to_string(),
            );
        }
        Ok(None)
    }

    fn spawn_supervisor(
        &self,
        project_path: PathBuf,
        event_sink: EventSink,
    ) -> Result<Arc<PiSessionSupervisor>, String> {
        let config_rev = self.inner.provider_config_rev.load(Ordering::Acquire);
        let store = ProviderStore::load(&self.inner.provider_store_path).unwrap_or_default();
        let verity_bin = resolve_verity_mcp_bin();
        let mut launch_env = build_pi_launch_env(
            &store,
            verity_bin.as_ref().ok().and_then(|bin| bin.as_deref()),
        );
        launch_env.push((
            "VERITY_MCP_ERROR".to_string(),
            verity_bin
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default(),
        ));

        let mut config = match &self.inner.base_config {
            Some(cfg) => {
                let mut cloned = cfg.clone();
                cloned.cwd = project_path;
                cloned
            }
            None => {
                let ext_path = ensure_verity_pi_extension_path()
                    .map_err(|err| format!("Failed to prepare Verity Pi extension: {err}"))?;
                build_default_pi_config(project_path, Some(&ext_path))
            }
        };
        config.env.extend(launch_env);

        let pending_flag = Arc::clone(&self.inner.provider_reload_pending);
        let reload_hook: ReloadHook = Arc::new(move || {
            pending_flag.store(true, Ordering::Release);
        });
        let source = {
            let mut stream = self.inner.stream.lock().expect("workspace stream poisoned");
            if stream.emit.is_some() {
                stream.next_source += 1;
                Some(stream.next_source)
            } else {
                None
            }
        };
        let sink = if let Some(source) = source {
            let inner = Arc::downgrade(&self.inner);
            let routed: EventSink = Arc::new(move |event| {
                if let Some(inner) = inner.upgrade() {
                    inner
                        .stream
                        .lock()
                        .expect("workspace stream poisoned")
                        .forward(source, event);
                }
            });
            routed
        } else {
            event_sink
        };
        let spawned = Arc::new(
            PiSessionSupervisor::spawn(config, sink, reload_hook).map_err(|e| e.to_string())?,
        );
        spawned.set_provider_config_rev(config_rev);
        if let Some(source) = source {
            self.inner
                .stream
                .lock()
                .expect("workspace stream poisoned")
                .children
                .insert(source, Arc::downgrade(&spawned));
        }
        Ok(spawned)
    }

    fn lock_workspace(&self) -> std::sync::MutexGuard<'_, ()> {
        self.inner
            .workspace_transition
            .lock()
            .expect("workspace lock poisoned")
    }

    fn require_no_draining_supervisor(&self) -> Result<(), String> {
        if self
            .inner
            .pending_supervisor
            .lock()
            .expect("pending supervisor lock poisoned")
            .is_some()
        {
            return Err(
                "Pi is preparing or draining another session. Retry when it settles.".to_string(),
            );
        }
        let active_draining = self
            .inner
            .supervisor
            .lock()
            .expect("supervisor lock poisoned")
            .as_ref()
            .is_some_and(|sup| sup.shutdown_status() == ShutdownState::Draining);
        let pool_draining = self
            .inner
            .session_pool
            .lock()
            .expect("session_pool lock poisoned")
            .has_draining();
        if active_draining || pool_draining {
            return Err(
                "Pi is preparing or draining another session. Retry when it settles.".to_string(),
            );
        }
        Ok(())
    }

    fn require_active_supervisor_idle(&self) -> Result<(), String> {
        self.require_no_draining_supervisor()?;
        let supervisor = self
            .inner
            .supervisor
            .lock()
            .expect("supervisor lock poisoned");
        if supervisor
            .as_ref()
            .is_some_and(|sup| sup.is_alive() && !sup.activity().is_idle())
        {
            return Err(
                "Wait for the active chat to finish before modifying its history.".to_string(),
            );
        }
        Ok(())
    }

    fn require_no_other_busy_supervisor_in_project(
        &self,
        project_id: &str,
        project_dir: &Path,
    ) -> Result<(), String> {
        let canonical_project = normalize_project_path(project_dir);
        let pool = self
            .inner
            .session_pool
            .lock()
            .expect("session_pool lock poisoned");
        let busy = pool.entries.values().any(|entry| {
            entry.supervisor.is_alive()
                && !entry.supervisor.activity().is_idle()
                && (entry.project_id == project_id
                    || normalize_project_path(entry.supervisor.cwd()) == canonical_project)
        });
        if busy {
            return Err(
                "Cannot revert project code while another chat in this project is still running."
                    .to_string(),
            );
        }
        Ok(())
    }

    fn register_session_supervisor(
        &self,
        session_id: &str,
        project_id: &str,
        sup: &Arc<PiSessionSupervisor>,
    ) {
        let trimmed = session_id.trim();
        if trimmed.is_empty() {
            return;
        }
        let evicted = self
            .inner
            .session_pool
            .lock()
            .expect("session_pool lock poisoned")
            .touch_or_insert(trimmed.to_string(), project_id.to_string(), Arc::clone(sup));
        {
            let mut stream = self.stream();
            let source = stream.children.iter().find_map(|(source, child)| {
                child
                    .upgrade()
                    .filter(|c| Arc::ptr_eq(c, sup))
                    .map(|_| *source)
            });
            if let Some(source) = source {
                stream.bind_source_session(source, trimmed);
            }
        }
        for idle_sup in evicted {
            idle_sup.shutdown();
        }
    }

    fn record_pooled_session_summary(&self, summary: &PiSessionSummary) {
        if summary.id.trim().is_empty() {
            return;
        }
        self.inner
            .session_pool
            .lock()
            .expect("session_pool lock poisoned")
            .update_summary(summary.clone());
    }

    fn live_pooled_session_summaries(
        &self,
        archived_ids: &HashSet<String>,
    ) -> Vec<PiSessionSummary> {
        self.inner
            .session_pool
            .lock()
            .expect("session_pool lock poisoned")
            .live_summaries(archived_ids)
    }

    fn record_project_last_session(&self, project_id: &str, session_id: Option<&str>) {
        let mut next = self
            .inner
            .registry
            .lock()
            .expect("registry lock poisoned")
            .clone();
        if !next.set_last_session_id(project_id, session_id) {
            return;
        }
        if let Err(err) = next.save_atomic(&self.inner.projects_store_path) {
            eprintln!("Warning: failed to persist project last_session_id: {err}");
        }
        *self.inner.registry.lock().expect("registry lock poisoned") = next;
    }

    fn resume_project_last_session(&self, sup: &PiSessionSupervisor, project: &PiProject) {
        let Some(last_id) = project
            .last_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return;
        };
        let current_id = sup
            .rpc(PiRpcCommand::GetState)
            .ok()
            .and_then(|r| parse_data_json(&r))
            .and_then(|v| opt_str(&v, &["sessionId", "id", "session_id"]));
        if current_id.as_deref() == Some(last_id) {
            return;
        }
        let saved = self
            .saved_session(project, last_id)
            .ok()
            .filter(|s| !s.path.trim().is_empty() && Path::new(&s.path).is_file());
        let Some(saved) = saved else {
            self.record_project_last_session(&project.id, None);
            return;
        };
        let _ = sup.rpc(PiRpcCommand::SwitchSession {
            session_path: saved.path,
        });
    }

    fn reconcile_hydrated_messages(
        &self,
        sup: &PiSessionSupervisor,
        session_path: &str,
        messages: &mut [PiChatMessage],
    ) {
        let needs_reconcile = messages.iter().any(|m| {
            m.role == "user" && (m.id.trim().is_empty() || is_synthetic_local_entry_id(&m.id))
        });
        if !needs_reconcile {
            return;
        }
        let mut canonical = if !session_path.trim().is_empty() {
            extract_jsonl_active_user_entries(Path::new(session_path))
        } else {
            Vec::new()
        };
        if canonical.is_empty() {
            if let Some(tree_data) = sup
                .rpc(PiRpcCommand::GetTree)
                .ok()
                .and_then(|r| parse_data_json(&r))
            {
                canonical = parse_history_tree(&tree_data)
                    .into_iter()
                    .filter(|n| n.is_active_branch && n.role == "user")
                    .map(|n| (n.id, n.preview))
                    .collect();
            }
        }
        if canonical.is_empty() {
            if let Some(candidates) = checkpoint_candidates(sup) {
                canonical = candidates
                    .into_iter()
                    .filter(|c| c.role == "user")
                    .map(|c| (c.entry_id, c.preview))
                    .collect();
            }
        }
        if !canonical.is_empty() {
            reconcile_user_entry_ids(messages, &canonical);
        }
    }

    fn disconnected_bootstrap_snapshot(&self, connection_error: Option<String>) -> PiBootstrapData {
        let (projects, project) = self.snapshot_projects();
        let archived_ids = load_archived_session_ids_from(&self.inner.session_meta_path);
        let disk_sessions = self.scan_all_project_sessions(&projects, &archived_ids);
        let sessions = merge_live_sessions_and_disk(
            disk_sessions,
            self.live_pooled_session_summaries(&archived_ids),
        );
        let store = ProviderStore::load(&self.inner.provider_store_path).unwrap_or_default();
        let providers = store.public_profiles();
        let provider_models = models_from_providers(&providers);
        let agent_models = load_pi_agent_models();
        let models = merge_models_with_fallback(Vec::new(), provider_models, agent_models);
        let (stored_model, thinking_level) = {
            let prefs = self.prefs();
            (prefs.selected_model.clone(), prefs.thinking_level)
        };
        let selected_model = stored_model.unwrap_or_else(|| fallback_model(&models));
        PiBootstrapData {
            active_project_id: project.id.clone(),
            active_project_path: project.path.clone(),
            projects,
            sessions,
            active_session_id: String::new(),
            messages: Vec::new(),
            models,
            selected_model,
            thinking_levels: ThinkingLevel::all(),
            thinking_level,
            commands: Vec::new(),
            providers,
            auto_compaction_enabled: None,
            auto_retry_enabled: None,
            steering_mode: None,
            follow_up_mode: None,
            connection_error,
        }
    }

    fn stop_project_supervisors(&self, project_id: &str, project_path: &Path) {
        let canonical = normalize_project_path(project_path);
        let mut to_stop: Vec<Arc<PiSessionSupervisor>> = Vec::new();
        {
            let mut active = self
                .inner
                .supervisor
                .lock()
                .expect("supervisor lock poisoned");
            if active
                .as_ref()
                .is_some_and(|sup| normalize_project_path(sup.cwd()) == canonical)
            {
                if let Some(sup) = active.take() {
                    to_stop.push(sup);
                }
            }
        }
        {
            let mut pending = self
                .inner
                .pending_supervisor
                .lock()
                .expect("pending supervisor lock poisoned");
            if pending
                .as_ref()
                .is_some_and(|sup| normalize_project_path(sup.cwd()) == canonical)
            {
                if let Some(sup) = pending.take() {
                    to_stop.push(sup);
                }
            }
        }
        {
            let mut pool = self
                .inner
                .session_pool
                .lock()
                .expect("session_pool lock poisoned");
            for sup in pool.drain_project(project_id, &canonical) {
                if !to_stop.iter().any(|existing| Arc::ptr_eq(existing, &sup)) {
                    to_stop.push(sup);
                }
            }
        }
        for sup in to_stop {
            sup.shutdown();
        }
        self.stream().prune_dead_children();
    }

    fn park_active_supervisor_locked(&self, old_project_id: &str) -> Result<(), String> {
        let old = self
            .inner
            .supervisor
            .lock()
            .expect("supervisor lock poisoned")
            .take();
        let Some(old_sup) = old else {
            return Ok(());
        };
        if old_sup.shutdown_status() == ShutdownState::Draining {
            *self
                .inner
                .supervisor
                .lock()
                .expect("supervisor lock poisoned") = Some(old_sup);
            return Err("Pi shutdown has not settled. Its supervisor was retained; retry shutdown before continuing.".to_string());
        }
        if old_sup.shutdown_status() == ShutdownState::Running && old_sup.is_alive() {
            let old_sid = self
                .inner
                .active_session_id
                .lock()
                .expect("active_session_id lock poisoned")
                .clone()
                .filter(|id| !id.trim().is_empty());
            if let Some(sid) = old_sid {
                self.register_session_supervisor(&sid, old_project_id, &old_sup);
                return Ok(());
            }
            if !old_sup.activity().is_idle() {
                let synthetic = format!("__streaming-{}", Arc::as_ptr(&old_sup) as usize);
                self.register_session_supervisor(&synthetic, old_project_id, &old_sup);
                return Ok(());
            }
        }
        old_sup.shutdown();
        if old_sup.shutdown_status() != ShutdownState::Stopped {
            *self
                .inner
                .supervisor
                .lock()
                .expect("supervisor lock poisoned") = Some(old_sup);
            return Err("Pi shutdown has not settled. Its supervisor was retained; retry shutdown before continuing.".to_string());
        }
        Ok(())
    }

    fn persist_registry_and_park_locked(
        &self,
        old_project_id: &str,
        park_active: bool,
        updated: Option<ProjectRegistry>,
    ) -> Result<(), String> {
        if park_active {
            let is_draining = self
                .inner
                .supervisor
                .lock()
                .expect("supervisor lock poisoned")
                .as_ref()
                .is_some_and(|sup| sup.shutdown_status() == ShutdownState::Draining);
            if is_draining {
                return Err("Pi shutdown has not settled. Its supervisor was retained; retry shutdown before continuing.".to_string());
            }
        }
        if let Some(updated) = updated {
            let previous = self
                .inner
                .registry
                .lock()
                .expect("registry lock poisoned")
                .clone();
            updated.save_atomic(&self.inner.projects_store_path)?;
            if park_active {
                if let Err(err) = self.park_active_supervisor_locked(old_project_id) {
                    let _ = previous.save_atomic(&self.inner.projects_store_path);
                    return Err(err);
                }
            }
            *self.inner.registry.lock().expect("registry lock poisoned") = updated;
        } else if park_active {
            self.park_active_supervisor_locked(old_project_id)?;
        }
        Ok(())
    }

    fn record_session_parent(&self, project_dir: &Path, child_id: &str, parent_id: &str) {
        let child = child_id.trim();
        let parent = parent_id.trim();
        if child.is_empty()
            || parent.is_empty()
            || child == "default-session"
            || parent == "default-session"
            || child == parent
        {
            return;
        }
        self.inner
            .session_parents
            .lock()
            .expect("session_parents lock poisoned")
            .insert(child.to_string(), parent.to_string());
        let _ =
            record_session_lineage_edges(project_dir, &[(child.to_string(), parent.to_string())]);
    }

    fn persist_scanned_session_lineage(project_dir: &Path, sessions: &[PiSessionSummary]) {
        let mut edges = Vec::new();
        for session in sessions {
            let Some(parent_ref) = session
                .parent_session_id
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty() && *p != "default-session")
            else {
                continue;
            };
            let resolved_parent = sessions
                .iter()
                .find(|s| s.id == parent_ref || s.path == parent_ref)
                .map(|s| s.id.as_str())
                .or_else(|| {
                    (!parent_ref.contains('/') && !parent_ref.contains('\\')).then_some(parent_ref)
                });
            if let Some(parent_id) = resolved_parent {
                if parent_id != session.id.as_str() {
                    edges.push((session.id.clone(), parent_id.to_string()));
                }
            }
        }
        if !edges.is_empty() {
            let _ = record_session_lineage_edges(project_dir, &edges);
        }
    }

    fn session_lineage(&self, project_dir: &Path, active_session_id: Option<&str>) -> Vec<String> {
        let Some(start) = active_session_id
            .map(str::trim)
            .filter(|sid| !sid.is_empty() && *sid != "default-session")
        else {
            return Vec::new();
        };
        let archived = load_archived_session_ids_from(&self.inner.session_meta_path);
        let project_id = project_from_path(project_dir).id;
        let sessions = scan_project_sessions_with_archived(&project_id, project_dir, &archived);
        Self::persist_scanned_session_lineage(project_dir, &sessions);
        let persisted_parents = load_session_lineage(project_dir).unwrap_or_default();
        let parent_map = self
            .inner
            .session_parents
            .lock()
            .expect("session_parents lock poisoned")
            .clone();

        let mut lineage = Vec::new();
        let mut seen = HashSet::new();
        let mut current = start.to_string();
        while seen.insert(current.clone()) {
            lineage.push(current.clone());
            let raw_disk_parent = sessions
                .iter()
                .find(|s| s.id == current)
                .and_then(|s| s.parent_session_id.as_deref())
                .map(str::trim)
                .filter(|p| !p.is_empty() && *p != "default-session");
            let resolved_disk_parent = raw_disk_parent.and_then(|parent_ref| {
                sessions
                    .iter()
                    .find(|s| s.id == parent_ref || s.path == parent_ref)
                    .map(|s| s.id.clone())
            });
            let next = resolved_disk_parent
                .or_else(|| parent_map.get(&current).cloned())
                .or_else(|| persisted_parents.get(&current).cloned())
                .or_else(|| raw_disk_parent.map(ToString::to_string));
            match next {
                Some(parent_id) if !parent_id.is_empty() && parent_id != "default-session" => {
                    current = parent_id;
                }
                _ => break,
            }
        }
        lineage
    }

    fn replay_pending_preferences(&self, sup: &PiSessionSupervisor) {
        let (pending_model, pending_thinking) = {
            let mut prefs = self.prefs();
            let model = if prefs.model_pending_sync {
                if prefs.selected_model.is_none() {
                    prefs.model_pending_sync = false;
                }
                prefs.selected_model.clone()
            } else {
                None
            };
            let thinking = prefs
                .thinking_level_pending_sync
                .then_some(prefs.thinking_level);
            (model, thinking)
        };

        if let Some(model) = pending_model {
            if let Ok(resp) = sup.rpc(PiRpcCommand::SetModel {
                provider: model.provider.clone(),
                model_id: model.model_id.clone(),
            }) {
                let confirmed = parse_data_json(&resp)
                    .map(|v| parse_model_option(&v, &model.provider, &model.model_id))
                    .unwrap_or(model);
                let mut prefs = self.prefs();
                prefs.selected_model = Some(confirmed);
                prefs.model_pending_sync = false;
            }
        }

        if let Some(pending_level) = pending_thinking {
            if let Ok(resp) = sup.rpc(PiRpcCommand::SetThinkingLevel {
                level: pending_level.as_str().to_string(),
            }) {
                let confirmed = parse_data_json(&resp)
                    .and_then(|v| opt_str(&v, &["level", "thinkingLevel", "thinking_level"]))
                    .and_then(|raw| ThinkingLevel::parse(&raw))
                    .unwrap_or(pending_level);
                let mut prefs = self.prefs();
                prefs.thinking_level = confirmed;
                prefs.thinking_level_pending_sync = false;
            }
        }
    }

    pub fn shutdown(&self) -> bool {
        match self.inner.shutdown() {
            Ok(()) => true,
            Err(error) => {
                eprintln!("{error}");
                false
            }
        }
    }

    pub fn tracked_delegations(&self, session_id: Option<&str>) -> Vec<TrackedDelegationSummary> {
        let requested = session_id.map(str::trim).filter(|s| !s.is_empty());
        if let Some(sid) = requested {
            let pooled = self
                .inner
                .session_pool
                .lock()
                .expect("session_pool lock poisoned")
                .entries
                .get(sid)
                .map(|entry| Arc::clone(&entry.supervisor));
            if let Some(sup) = pooled {
                return sup.tracked_delegations();
            }
            let active_matches = self
                .inner
                .active_session_id
                .lock()
                .expect("active_session_id lock poisoned")
                .as_deref()
                == Some(sid);
            if !active_matches {
                return Vec::new();
            }
        }
        let active = self
            .inner
            .supervisor
            .lock()
            .expect("supervisor lock poisoned")
            .clone();
        active
            .map(|sup| sup.tracked_delegations())
            .unwrap_or_default()
    }

    pub fn has_live_supervisor(&self) -> bool {
        let guard = self
            .inner
            .supervisor
            .lock()
            .expect("supervisor lock poisoned");
        guard.as_ref().is_some_and(|s| s.is_alive())
            || self
                .inner
                .pending_supervisor
                .lock()
                .expect("pending supervisor lock poisoned")
                .as_ref()
                .is_some_and(|s| s.is_alive())
            || self
                .inner
                .session_pool
                .lock()
                .expect("session_pool lock poisoned")
                .has_live()
    }

    fn scan_all_project_sessions(
        &self,
        projects: &[PiProject],
        archived_ids: &HashSet<String>,
    ) -> Vec<PiSessionSummary> {
        let mut all = Vec::new();
        for proj in projects {
            let proj_path = Path::new(&proj.path);
            let mut proj_sessions =
                scan_project_sessions_with_archived(&proj.id, proj_path, archived_ids);
            Self::persist_scanned_session_lineage(proj_path, &proj_sessions);
            all.append(&mut proj_sessions);
        }
        all.sort_by(|a, b| {
            b.updated_at
                .cmp(&a.updated_at)
                .then_with(|| b.path.cmp(&a.path))
        });
        all
    }

    pub fn bootstrap_with_sink(&self, event_sink: EventSink) -> Result<PiBootstrapData, String> {
        let (projects, project) = self.snapshot_projects();
        let project_path = PathBuf::from(&project.path);
        recover_project_restore(&project_path)?;
        let archived_ids = load_archived_session_ids_from(&self.inner.session_meta_path);
        let disk_sessions = self.scan_all_project_sessions(&projects, &archived_ids);
        let store = ProviderStore::load(&self.inner.provider_store_path).unwrap_or_default();
        let providers = store.public_profiles();
        let provider_models = models_from_providers(&providers);
        let agent_models = load_pi_agent_models();

        let was_cold_start = self.live_supervisor().is_none();
        let sup = match self.ensure_recovered_supervisor(project_path, event_sink) {
            Ok(sup) => sup,
            Err(startup_error) => {
                let sessions = merge_live_sessions_and_disk(
                    disk_sessions,
                    self.live_pooled_session_summaries(&archived_ids),
                );
                let models = merge_models_with_fallback(Vec::new(), provider_models, agent_models);
                let (stored_model, thinking_level) = {
                    let prefs = self.prefs();
                    (prefs.selected_model.clone(), prefs.thinking_level)
                };
                let selected_model = stored_model.unwrap_or_else(|| fallback_model(&models));
                let active_session_id = sessions
                    .iter()
                    .find(|s| s.project_id == project.id && !s.archived)
                    .or_else(|| sessions.iter().find(|s| s.project_id == project.id))
                    .or_else(|| sessions.first())
                    .map(|s| s.id.clone())
                    .unwrap_or_default();
                return Ok(PiBootstrapData {
                    active_project_id: project.id.clone(),
                    active_project_path: project.path.clone(),
                    projects,
                    sessions,
                    active_session_id,
                    messages: Vec::new(),
                    models,
                    selected_model,
                    thinking_levels: ThinkingLevel::all(),
                    thinking_level,
                    commands: Vec::new(),
                    providers,
                    auto_compaction_enabled: None,
                    auto_retry_enabled: None,
                    steering_mode: None,
                    follow_up_mode: None,
                    connection_error: Some(startup_error),
                });
            }
        };

        if was_cold_start {
            self.resume_project_last_session(&sup, &project);
        }
        self.replay_pending_preferences(&sup);

        let state_res = sup.rpc(PiRpcCommand::GetState);
        let state_err = state_res.as_ref().err().map(|e| e.to_string());
        let state_val = state_res.ok().and_then(|r| parse_data_json(&r));
        let transcript_res = sup.rpc(PiRpcCommand::GetMessages);
        let transcript_err = transcript_res.as_ref().err().map(|e| e.to_string());
        let transcript = transcript_res.ok().and_then(|r| parse_data_json(&r));
        let mut messages = transcript
            .as_ref()
            .filter(|value| has_transcript(value))
            .map(parse_chat_messages)
            .unwrap_or_default();

        let rpc_models = sup
            .rpc(PiRpcCommand::GetAvailableModels)
            .ok()
            .and_then(|r| parse_data_json(&r))
            .map(|v| parse_models_list(&v))
            .unwrap_or_default();
        let models = merge_models_with_fallback(rpc_models, provider_models, agent_models);

        let thinking_levels = sup
            .rpc(PiRpcCommand::GetAvailableThinkingLevels)
            .ok()
            .and_then(|r| parse_data_json(&r))
            .map(|v| parse_thinking_levels(&v))
            .unwrap_or_else(ThinkingLevel::all);

        let commands = sup
            .rpc(PiRpcCommand::GetCommands)
            .ok()
            .and_then(|r| parse_data_json(&r))
            .map(|v| parse_commands_list(&v))
            .unwrap_or_default();

        let (selected_model, thinking_level) = {
            let mut prefs = self.prefs();
            let default_model = prefs
                .selected_model
                .clone()
                .unwrap_or_else(|| fallback_model(&models));
            let selected_model = state_val
                .as_ref()
                .and_then(|v| v.get("model"))
                .map(|m| parse_model_option(m, &default_model.provider, &default_model.model_id))
                .unwrap_or(default_model);
            prefs.selected_model = Some(selected_model.clone());

            let thinking_level = state_val
                .as_ref()
                .and_then(|v| opt_str(v, &["thinkingLevel", "thinking_level"]))
                .and_then(|raw| ThinkingLevel::parse(&raw))
                .unwrap_or(prefs.thinking_level);
            prefs.thinking_level = thinking_level;
            (selected_model, thinking_level)
        };

        let mut session = state_val
            .as_ref()
            .map(|v| parse_session_summary(v, &project.id, "session-1", ""))
            .unwrap_or_else(|| PiSessionSummary {
                id: "session-1".to_string(),
                project_id: project.id.clone(),
                name: String::new(),
                path: String::new(),
                updated_at: "Just now".to_string(),
                message_count: messages.len(),
                parent_session_id: None,
                archived: false,
            });
        if session.name.trim().is_empty() {
            session.name = resolve_fallback_session_name(
                &disk_sessions,
                &project.id,
                &session.id,
                &session.path,
            );
        }
        session.archived = archived_ids.contains(&session.id);
        self.reconcile_hydrated_messages(&sup, &session.path, &mut messages);

        let protocol = self.stream().emit.is_some();
        let confirmed = !protocol
            || (state_val
                .as_ref()
                .and_then(|value| opt_str(value, &["sessionId", "id", "session_id"]))
                .is_some_and(|id| !id.is_empty())
                && transcript.as_ref().is_some_and(has_transcript));
        let active_session_id = if confirmed {
            session.id.clone()
        } else {
            String::new()
        };
        if confirmed {
            *self
                .inner
                .active_session_id
                .lock()
                .expect("active_session_id lock poisoned") = Some(active_session_id.clone());
            self.register_session_supervisor(&active_session_id, &project.id, &sup);
            self.record_pooled_session_summary(&session);
            self.record_project_last_session(&project.id, Some(&active_session_id));
        }
        let auto_compaction_enabled = state_val
            .as_ref()
            .and_then(|v| opt_bool(v, &["autoCompactionEnabled", "auto_compaction_enabled"]));
        let auto_retry_enabled = state_val
            .as_ref()
            .and_then(|v| opt_bool(v, &["autoRetryEnabled", "auto_retry_enabled"]));
        let steering_mode = state_val
            .as_ref()
            .and_then(|v| opt_str(v, &["steeringMode", "steering_mode"]));
        let follow_up_mode = state_val
            .as_ref()
            .and_then(|v| opt_str(v, &["followUpMode", "follow_up_mode"]));
        let connection_error = if confirmed {
            None
        } else {
            state_err
                .or(transcript_err)
                .or_else(|| {
                    sup.stderr_tail()
                        .map(|tail| format!("Pi handshake failed: {tail}"))
                })
                .or_else(|| Some("Pi did not confirm an active session.".to_string()))
        };
        let mut live_sessions = vec![session];
        live_sessions.extend(self.live_pooled_session_summaries(&archived_ids));
        let sessions = merge_live_sessions_and_disk(disk_sessions, live_sessions);
        let (projects, _) = self.snapshot_projects();
        Ok(PiBootstrapData {
            active_project_id: project.id.clone(),
            active_project_path: project.path.clone(),
            projects,
            sessions,
            active_session_id,
            messages,
            models,
            selected_model,
            thinking_levels,
            thinking_level,
            commands,
            providers,
            auto_compaction_enabled,
            auto_retry_enabled,
            steering_mode,
            follow_up_mode,
            connection_error,
        })
    }

    fn update_projects(
        &self,
        update: impl FnOnce(&mut ProjectRegistry) -> Result<bool, String>,
    ) -> Result<Option<String>, String> {
        let mut next = self
            .inner
            .registry
            .lock()
            .expect("registry lock poisoned")
            .clone();
        let old_project_id = next
            .active_project()
            .map(|p| p.id.clone())
            .unwrap_or_else(|| project_from_path(&self.inner.default_cwd).id);
        let replacing = update(&mut next)?;
        if replacing {
            let project = next
                .active_project()
                .cloned()
                .unwrap_or_else(|| project_from_path(&self.inner.default_cwd));
            recover_project_restore(Path::new(&project.path))?;
            if self.stream().emit.is_some() {
                let stage_res = self.staged_supervisor(&project, Arc::new(|_| {})).and_then(
                    |(candidate, committed)| {
                        self.resume_project_last_session(&candidate, &project);
                        let result =
                            self.confirmed_session(&candidate, &project.id)
                                .and_then(|confirmed| {
                                    let mut registry_with_session = next.clone();
                                    registry_with_session.set_last_session_id(
                                        &project.id,
                                        Some(&confirmed.session.id),
                                    );
                                    self.promote_staged(
                                        &candidate,
                                        &committed,
                                        Some(registry_with_session),
                                        &old_project_id,
                                    )?;
                                    self.register_session_supervisor(
                                        &confirmed.session.id,
                                        &project.id,
                                        &candidate,
                                    );
                                    self.record_pooled_session_summary(&confirmed.session);
                                    Ok(())
                                });
                        self.finish_staged(&candidate, result)
                    },
                );
                match stage_res {
                    Ok(()) => return Ok(None),
                    Err(startup_err) => {
                        let _transition = self.inner.lock_supervisors()?;
                        self.persist_registry_and_park_locked(&old_project_id, true, Some(next))?;
                        return Ok(Some(startup_err));
                    }
                }
            }
        }
        let _transition = self.inner.lock_supervisors()?;
        self.persist_registry_and_park_locked(&old_project_id, replacing, Some(next))?;
        Ok(None)
    }

    pub fn add_project_with_sink(
        &self,
        event_sink: EventSink,
        path: String,
    ) -> Result<PiBootstrapData, String> {
        let _workspace = self.lock_workspace();
        self.require_no_draining_supervisor()?;
        let trimmed = require_non_empty("path", &path)?;
        let startup_err = self.update_projects(|next| {
            next.add_project(Path::new(&trimmed))?;
            Ok(true)
        })?;
        let mut data = self.bootstrap_with_sink(event_sink)?;
        if data.connection_error.is_none() {
            data.connection_error = startup_err;
        }
        Ok(data)
    }

    pub fn remove_project_with_sink(
        &self,
        event_sink: EventSink,
        path: String,
    ) -> Result<PiBootstrapData, String> {
        let _workspace = self.lock_workspace();
        self.require_no_draining_supervisor()?;
        let trimmed = require_non_empty("path", &path)?;
        let mut removed_project: Option<PiProject> = None;
        let target_canonical = normalize_project_path(Path::new(&trimmed));
        let startup_err = self.update_projects(|next| {
            let matching = next
                .projects
                .iter()
                .find(|p| {
                    p.path == trimmed
                        || normalize_project_path(Path::new(&p.path)) == target_canonical
                })
                .cloned();
            let (removed, active_was_removed, _next) = next.remove_project(Path::new(&trimmed))?;
            if removed {
                removed_project = matching;
            }
            Ok(active_was_removed)
        })?;
        if let Some(removed) = removed_project {
            self.stop_project_supervisors(&removed.id, Path::new(&removed.path));
        }
        let mut data = self.bootstrap_with_sink(event_sink)?;
        if data.connection_error.is_none() {
            data.connection_error = startup_err;
        }
        Ok(data)
    }

    pub fn switch_project_with_sink(
        &self,
        event_sink: EventSink,
        path: String,
    ) -> Result<PiBootstrapData, String> {
        let _workspace = self.lock_workspace();
        self.require_no_draining_supervisor()?;
        let trimmed = require_non_empty("path", &path)?;
        let startup_err = self.update_projects(|next| {
            next.set_active_project(Path::new(&trimmed))?;
            Ok(true)
        })?;
        let mut data = self.bootstrap_with_sink(event_sink)?;
        if data.connection_error.is_none() {
            data.connection_error = startup_err;
        }
        Ok(data)
    }

    pub fn archive_session_with_sink(
        &self,
        event_sink: EventSink,
        session_id: String,
        archived: bool,
    ) -> Result<PiBootstrapData, String> {
        let _workspace = self.lock_workspace();
        let session_id = require_non_empty("sessionId", &session_id)?;
        set_session_archived_at(&self.inner.session_meta_path, &session_id, archived)?;
        let disconnected_err = {
            let stream = self.stream();
            stream.emit.is_some().then(|| stream.last_error.clone())
        };
        if self.live_supervisor().is_none() {
            if let Some(err) = disconnected_err {
                return Ok(self.disconnected_bootstrap_snapshot(err));
            }
        }
        self.bootstrap_with_sink(event_sink)
    }
}
