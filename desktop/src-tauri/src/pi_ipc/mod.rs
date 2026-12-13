mod parsers;
mod workspace_stream;

pub use crate::projects::{PiProject, PiSessionSummary};
pub use parsers::*;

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
use parsers::{
    fallback_model, fork_candidate_items, has_transcript, models_from_providers,
    normalize_session_stats_value, opt_bool, parse_data_json, require_non_empty,
    resolve_export_html_path, resolve_model_label, rpc_response_to_serde_value,
    validate_queue_mode,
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
use workspace_stream::{WorkspaceEmitter, WorkspacePhase, WorkspaceRequestOwner, WorkspaceStream};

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
                    stream.replace_active_source(None);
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
                    if let Some(ref fresh_id) = adopted_blank_session_id {
                        stream.promote(source);
                        if let Some(data) = stream.confirmed.as_mut() {
                            let old_id =
                                std::mem::replace(&mut data.active_session_id, fresh_id.clone());
                            if let Some(session) = data.sessions.iter_mut().find(|s| s.id == old_id)
                            {
                                session.id = fresh_id.clone();
                            }
                        }
                        stream.bind_source_session(source, fresh_id);
                        stream.publish();
                    } else {
                        stream.replace_active_source(Some(source));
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

    pub fn delete_session_with_sink(
        &self,
        event_sink: EventSink,
        session_id: String,
    ) -> Result<PiBootstrapData, String> {
        let _workspace = self.lock_workspace();
        let session_id = require_non_empty("sessionId", &session_id)?;
        let (projects, active_project) = self.snapshot_projects();
        let archived_ids = try_load_archived_session_ids_from(&self.inner.session_meta_path)?;
        let disk_sessions = self.scan_all_project_sessions(&projects, &archived_ids);

        let target_disk = disk_sessions.iter().find(|s| s.id == session_id);
        let target_project_path = target_disk
            .and_then(|s| projects.iter().find(|p| p.id == s.project_id))
            .map(|p| PathBuf::from(&p.path))
            .unwrap_or_else(|| PathBuf::from(&active_project.path));
        let mut target_path = target_disk.map(|s| s.path.clone()).unwrap_or_default();

        let tracked_active_id = self
            .inner
            .active_session_id
            .lock()
            .expect("active_session_id lock poisoned")
            .clone();

        let workspace_stream_mode = self.stream().emit.is_some();
        let need_live_probe = tracked_active_id.as_deref() == Some(session_id.as_str())
            || tracked_active_id.is_none();
        let live_sup = if need_live_probe && !workspace_stream_mode {
            self.live_supervisor().or_else(|| {
                self.ensure_supervisor_with_sink(Arc::clone(&event_sink))
                    .ok()
            })
        } else {
            self.live_supervisor()
        };
        let live_session = if need_live_probe {
            live_sup.as_ref().and_then(|sup| {
                sup.rpc(PiRpcCommand::GetState)
                    .ok()
                    .and_then(|r| parse_data_json(&r))
                    .map(|v| parse_session_summary(&v, &active_project.id, "session-1", "Untitled"))
            })
        } else {
            None
        };

        if target_path.trim().is_empty() {
            if let Some(ref live) = live_session {
                if live.id == session_id && !live.path.trim().is_empty() {
                    target_path = live.path.clone();
                }
            }
        }

        let is_active = live_sup.is_some()
            && (tracked_active_id.as_deref() == Some(session_id.as_str())
                || live_session
                    .as_ref()
                    .is_some_and(|live| live.id == session_id));

        let registry = ProjectRegistry {
            projects,
            active_project_path: Some(active_project.path.clone()),
        };

        if !is_active {
            if let Some(pooled) = self
                .inner
                .session_pool
                .lock()
                .expect("session_pool lock poisoned")
                .take(&session_id)
            {
                let is_current_active = self
                    .live_supervisor()
                    .is_some_and(|active| Arc::ptr_eq(&active, &pooled));
                if !is_current_active {
                    pooled.shutdown();
                }
            }
            if !target_path.trim().is_empty() {
                let removed = delete_session_file_with_root(
                    &target_path,
                    default_pi_sessions_root().as_deref(),
                    Some(&registry),
                )?;
                if !removed && target_disk.is_some() {
                    return Err(format!(
                        "Session file was not found on disk: {}",
                        target_path
                    ));
                }
            } else if target_disk.is_some() {
                return Err(format!(
                    "Session '{}' has no file path to delete.",
                    session_id
                ));
            }
            crate::verity_bridge::detach_session_subagents(&target_project_path, &session_id);
            if tracked_active_id.as_deref() == Some(session_id.as_str()) {
                *self
                    .inner
                    .active_session_id
                    .lock()
                    .expect("active_session_id lock poisoned") = None;
            }
            if let Some(owner_project_id) = target_disk.map(|s| s.project_id.clone()) {
                let is_last = self
                    .inner
                    .registry
                    .lock()
                    .expect("registry lock poisoned")
                    .projects
                    .iter()
                    .any(|p| {
                        p.id == owner_project_id
                            && p.last_session_id.as_deref() == Some(session_id.as_str())
                    });
                if is_last {
                    self.record_project_last_session(&owner_project_id, None);
                }
            }
            set_session_archived_at(&self.inner.session_meta_path, &session_id, false)?;
            if self.live_supervisor().is_none() && workspace_stream_mode {
                let err = self.stream().last_error.clone();
                return Ok(self.disconnected_bootstrap_snapshot(err));
            }
            return self.bootstrap_with_sink(event_sink);
        }

        let replacement = disk_sessions.iter().find(|session| {
            session.project_id == active_project.id
                && session.id != session_id
                && !session.archived
                && !session.path.trim().is_empty()
        });

        let sup = live_sup
            .as_ref()
            .ok_or("Cannot leave the active chat while Pi is unavailable.")?;

        if !sup.activity().is_idle() {
            {
                let _transition = self.inner.lock_supervisors()?;
                let mut active_slot = self
                    .inner
                    .supervisor
                    .lock()
                    .expect("supervisor lock poisoned");
                if active_slot
                    .as_ref()
                    .is_some_and(|cur| Arc::ptr_eq(cur, sup))
                {
                    active_slot.take();
                }
                let mut pool = self
                    .inner
                    .session_pool
                    .lock()
                    .expect("session_pool lock poisoned");
                pool.take(&session_id);
                pool.remove_ptr(sup);
            }
            sup.shutdown();
            if !target_path.trim().is_empty() {
                delete_session_file_with_root(
                    &target_path,
                    default_pi_sessions_root().as_deref(),
                    Some(&registry),
                )?;
            }
            crate::verity_bridge::detach_session_subagents(&target_project_path, &session_id);
            *self
                .inner
                .active_session_id
                .lock()
                .expect("active_session_id lock poisoned") = None;
            set_session_archived_at(&self.inner.session_meta_path, &session_id, false)?;
            if let Some(next) = replacement {
                let pooled_next = self
                    .inner
                    .session_pool
                    .lock()
                    .expect("session_pool lock poisoned")
                    .get_live(&next.id, &active_project.id);
                if let Some(next_sup) = pooled_next {
                    let _transition = self.inner.lock_supervisors()?;
                    *self
                        .inner
                        .supervisor
                        .lock()
                        .expect("supervisor lock poisoned") = Some(Arc::clone(&next_sup));
                    *self
                        .inner
                        .active_session_id
                        .lock()
                        .expect("active_session_id lock poisoned") = Some(next.id.clone());
                } else if let Ok(fresh_sup) =
                    self.ensure_supervisor_with_sink(Arc::clone(&event_sink))
                {
                    let _ = fresh_sup.rpc(PiRpcCommand::SwitchSession {
                        session_path: next.path.clone(),
                    });
                    if let Ok(confirmed) =
                        self.active_session_summary(&fresh_sup, &active_project.id)
                    {
                        *self
                            .inner
                            .active_session_id
                            .lock()
                            .expect("active_session_id lock poisoned") = Some(confirmed.id.clone());
                        self.register_session_supervisor(
                            &confirmed.id,
                            &active_project.id,
                            &fresh_sup,
                        );
                    }
                }
            }
            return self.bootstrap_with_sink(event_sink);
        }

        let pooled_replacement = replacement.and_then(|next| {
            self.inner
                .session_pool
                .lock()
                .expect("session_pool lock poisoned")
                .get_live(&next.id, &active_project.id)
                .filter(|next_sup| !Arc::ptr_eq(next_sup, sup))
                .map(|next_sup| (next.id.clone(), next_sup))
        });
        if let Some((next_id, next_sup)) = pooled_replacement {
            let old_sup = {
                let _transition = self.inner.lock_supervisors()?;
                let mut pool = self
                    .inner
                    .session_pool
                    .lock()
                    .expect("session_pool lock poisoned");
                pool.take(&session_id);
                pool.remove_ptr(sup);
                let mut active_slot = self
                    .inner
                    .supervisor
                    .lock()
                    .expect("supervisor lock poisoned");
                active_slot.replace(Arc::clone(&next_sup))
            };
            if let Some(old_sup) = old_sup {
                old_sup.shutdown();
            }
            if !target_path.trim().is_empty() {
                delete_session_file_with_root(
                    &target_path,
                    default_pi_sessions_root().as_deref(),
                    Some(&registry),
                )?;
            }
            *self
                .inner
                .active_session_id
                .lock()
                .expect("active_session_id lock poisoned") = Some(next_id.clone());
            crate::verity_bridge::detach_session_subagents(&target_project_path, &session_id);
            self.register_session_supervisor(&next_id, &active_project.id, &next_sup);
            set_session_archived_at(&self.inner.session_meta_path, &session_id, false)?;
            return self.bootstrap_with_sink(event_sink);
        }

        let response = if let Some(next) = replacement {
            sup.rpc(PiRpcCommand::SwitchSession {
                session_path: next.path.clone(),
            })
        } else {
            sup.rpc(PiRpcCommand::NewSession {
                parent_session: None,
            })
        }
        .map_err(|e| e.to_string())?;
        if activation_cancelled(&response) {
            return Err("Pi cancelled leaving the active chat.".to_string());
        }
        let confirmed = self.active_session_summary(sup, &active_project.id)?;
        if confirmed.id == session_id || replacement.is_some_and(|next| next.id != confirmed.id) {
            return Err("Pi did not leave the active chat.".to_string());
        }

        if let Some(stale_pooled) = self
            .inner
            .session_pool
            .lock()
            .expect("session_pool lock poisoned")
            .take(&session_id)
        {
            if !Arc::ptr_eq(&stale_pooled, sup) {
                stale_pooled.shutdown();
            }
        }

        if !target_path.trim().is_empty() {
            let first_attempt = delete_session_file_with_root(
                &target_path,
                default_pi_sessions_root().as_deref(),
                Some(&registry),
            );
            if let Err(first_err) = first_attempt {
                // On Windows, the running Pi process can still hold an open file handle on the
                // old session JSONL even after SwitchSession/NewSession. Shut down the supervisor
                // cleanly, retry unlink once, and let bootstrap respawn on demand.
                {
                    let _transition = self.inner.lock_supervisors()?;
                    let mut active_slot = self
                        .inner
                        .supervisor
                        .lock()
                        .expect("supervisor lock poisoned");
                    if active_slot
                        .as_ref()
                        .is_some_and(|cur| Arc::ptr_eq(cur, sup))
                    {
                        active_slot.take();
                    }
                    let mut pool = self
                        .inner
                        .session_pool
                        .lock()
                        .expect("session_pool lock poisoned");
                    pool.take(&session_id);
                    pool.remove_ptr(sup);
                }
                sup.shutdown();
                if let Err(retry_err) = delete_session_file_with_root(
                    &target_path,
                    default_pi_sessions_root().as_deref(),
                    Some(&registry),
                ) {
                    return Err(format!(
                        "{first_err}; retry after shutdown failed: {retry_err}"
                    ));
                }
                crate::verity_bridge::detach_session_subagents(&target_project_path, &session_id);
                *self
                    .inner
                    .active_session_id
                    .lock()
                    .expect("active_session_id lock poisoned") = None;
                set_session_archived_at(&self.inner.session_meta_path, &session_id, false)?;
                return self.bootstrap_with_sink(event_sink);
            }
        }
        crate::verity_bridge::detach_session_subagents(&target_project_path, &session_id);
        *self
            .inner
            .active_session_id
            .lock()
            .expect("active_session_id lock poisoned") = Some(confirmed.id.clone());
        self.register_session_supervisor(&confirmed.id, &active_project.id, sup);
        set_session_archived_at(&self.inner.session_meta_path, &session_id, false)?;

        self.bootstrap_with_sink(event_sink)
    }

    fn active_session_summary(
        &self,
        sup: &PiSessionSupervisor,
        project_id: &str,
    ) -> Result<PiSessionSummary, String> {
        let state = sup.rpc(PiRpcCommand::GetState).map_err(|e| e.to_string())?;
        let data = parse_data_json(&state).ok_or("Pi did not return its active session.")?;
        let mut session = parse_session_summary(&data, project_id, "", "");
        if session.id.is_empty() || session.project_id != project_id {
            return Err(
                "Pi did not confirm the active session for the selected project.".to_string(),
            );
        }
        let archived = load_archived_session_ids_from(&self.inner.session_meta_path);
        if session.name.trim().is_empty() {
            let (projects, _) = self.snapshot_projects();
            let proj_sessions = projects
                .iter()
                .find(|p| p.id == project_id)
                .map(|p| {
                    scan_project_sessions_with_archived(project_id, Path::new(&p.path), &archived)
                })
                .unwrap_or_default();
            session.name = resolve_fallback_session_name(
                &proj_sessions,
                project_id,
                &session.id,
                &session.path,
            );
        }
        session.archived = archived.contains(&session.id);
        Ok(session)
    }

    fn confirmed_session(
        &self,
        sup: &PiSessionSupervisor,
        project_id: &str,
    ) -> Result<SessionWithMessages, String> {
        let mut session = self.active_session_summary(sup, project_id)?;
        let response = sup
            .rpc(PiRpcCommand::GetMessages)
            .map_err(|e| e.to_string())?;
        let mut messages = parse_data_json(&response)
            .filter(has_transcript)
            .map(|data| parse_chat_messages(&data))
            .ok_or("Pi did not return its active transcript.")?;
        self.reconcile_hydrated_messages(sup, &session.path, &mut messages);
        session.message_count = messages.len();
        Ok(SessionWithMessages { session, messages })
    }

    fn staged_supervisor(
        &self,
        project: &PiProject,
        event_sink: EventSink,
    ) -> Result<(Arc<PiSessionSupervisor>, Arc<AtomicBool>), String> {
        let project_path = PathBuf::from(&project.path);
        recover_project_restore(&project_path)?;
        let _transition = self.inner.lock_supervisors()?;
        if self
            .inner
            .pending_supervisor
            .lock()
            .expect("pending supervisor lock poisoned")
            .is_some()
        {
            return Err(
                "Another Pi session is still owned. Retry shutdown before continuing.".to_string(),
            );
        }
        let current = self
            .inner
            .supervisor
            .lock()
            .expect("supervisor lock poisoned")
            .clone();
        if let Some(current) = current {
            if current.shutdown_status() != ShutdownState::Running || !current.is_alive() {
                PiAppStateInner::stop_supervisor(&self.inner.supervisor)?;
            }
        }
        let committed = Arc::new(AtomicBool::new(false));
        let route_events = Arc::clone(&committed);
        let sink: EventSink = Arc::new(move |event| {
            if route_events.load(Ordering::Acquire)
                || matches!(event, PiUiEvent::ExtensionUiRequest { .. })
            {
                event_sink(event);
            }
        });
        let sup = self.spawn_supervisor(project_path, sink)?;
        *self
            .inner
            .pending_supervisor
            .lock()
            .expect("pending supervisor lock poisoned") = Some(Arc::clone(&sup));
        Ok((sup, committed))
    }

    fn finish_staged<R>(
        &self,
        candidate: &Arc<PiSessionSupervisor>,
        result: Result<R, String>,
    ) -> Result<R, String> {
        let still_pending = self
            .inner
            .pending_supervisor
            .lock()
            .expect("pending supervisor lock poisoned")
            .as_ref()
            .is_some_and(|pending| Arc::ptr_eq(pending, candidate));
        if still_pending {
            PiAppStateInner::stop_supervisor(&self.inner.pending_supervisor)?;
        }
        result
    }

    fn promote_staged(
        &self,
        candidate: &Arc<PiSessionSupervisor>,
        committed: &AtomicBool,
        updated: Option<ProjectRegistry>,
        old_project_id: &str,
    ) -> Result<(), String> {
        let _transition = self.inner.lock_supervisors()?;
        if candidate.shutdown_status() != ShutdownState::Running
            || !candidate.is_alive()
            || !self
                .inner
                .pending_supervisor
                .lock()
                .expect("pending supervisor lock poisoned")
                .as_ref()
                .is_some_and(|pending| Arc::ptr_eq(pending, candidate))
        {
            return Err(
                "Pi session preparation was interrupted. Retry the session change.".to_string(),
            );
        }
        self.persist_registry_and_park_locked(old_project_id, true, updated)?;
        *self
            .inner
            .supervisor
            .lock()
            .expect("supervisor lock poisoned") = Some(Arc::clone(candidate));
        self.inner
            .pending_supervisor
            .lock()
            .expect("pending supervisor lock poisoned")
            .take();
        committed.store(true, Ordering::Release);
        drop(_transition);
        self.replay_pending_preferences(candidate);
        Ok(())
    }

    fn stage_active_mutation<T>(
        &self,
        active: &PiSessionSupervisor,
        project: &PiProject,
        parent: &PiSessionSummary,
        sink: EventSink,
        operation: impl FnOnce(&PiSessionSupervisor) -> Result<T, String>,
    ) -> Result<T, String> {
        if self.stream().emit.is_none() {
            return operation(active);
        }
        if parent.path.trim().is_empty() {
            return Err("Pi did not return the session file needed to branch this chat.".into());
        }
        let (candidate, committed) = self.staged_supervisor(project, sink)?;
        let result = (|| {
            let response = candidate
                .rpc(PiRpcCommand::SwitchSession {
                    session_path: parent.path.clone(),
                })
                .map_err(|error| error.to_string())?;
            if activation_cancelled(&response)
                || self.active_session_summary(&candidate, &project.id)?.id != parent.id
            {
                return Err("Pi did not open the active chat for the replacement.".into());
            }
            let result = operation(&candidate)?;
            self.promote_staged(&candidate, &committed, None, &project.id)?;
            Ok(result)
        })();
        self.finish_staged(&candidate, result)
    }

    fn select_workspace_session(
        &self,
        event_sink: EventSink,
        project_id: Option<&str>,
        expected_session_id: Option<&str>,
        operation: impl FnOnce(&PiSessionSupervisor, &PiProject) -> Result<PiRpcResponse, String>,
    ) -> Result<Option<SessionWithMessages>, String> {
        let _workspace = self.lock_workspace();
        let (projects, current_project) = self.snapshot_projects();
        let target = match project_id {
            Some(id) => projects
                .iter()
                .find(|project| project.id == id)
                .ok_or("Unknown project.")?,
            None => &current_project,
        };
        self.require_no_draining_supervisor()?;

        if let Some(target_sid) = expected_session_id {
            let current_rev = self.inner.provider_config_rev.load(Ordering::Acquire);
            let pooled = self
                .inner
                .session_pool
                .lock()
                .expect("session_pool lock poisoned")
                .get_live(target_sid, &target.id);
            let pooled = match pooled {
                Some(reused)
                    if reused.provider_config_rev() != current_rev
                        && reused.activity().is_idle() =>
                {
                    self.inner
                        .session_pool
                        .lock()
                        .expect("session_pool lock poisoned")
                        .remove_ptr(&reused);
                    let is_active = self
                        .live_supervisor()
                        .is_some_and(|cur| Arc::ptr_eq(&cur, &reused));
                    if is_active {
                        let _ = PiAppStateInner::stop_supervisor(&self.inner.supervisor);
                    } else {
                        reused.shutdown();
                    }
                    None
                }
                other => other,
            };
            if let Some(reused) = pooled {
                let confirmed = self.confirmed_session(&reused, &target.id)?;
                if confirmed.session.id == target_sid {
                    let is_same = self
                        .live_supervisor()
                        .is_some_and(|cur| Arc::ptr_eq(&cur, &reused));
                    if !is_same {
                        let _transition = self.inner.lock_supervisors()?;
                        let updated = if current_project.id != target.id {
                            let mut registry = self
                                .inner
                                .registry
                                .lock()
                                .expect("registry lock poisoned")
                                .clone();
                            registry.set_active_project(Path::new(&target.path))?;
                            Some(registry)
                        } else {
                            None
                        };
                        self.persist_registry_and_park_locked(&current_project.id, true, updated)?;
                        *self
                            .inner
                            .supervisor
                            .lock()
                            .expect("supervisor lock poisoned") = Some(Arc::clone(&reused));
                    }
                    *self
                        .inner
                        .active_session_id
                        .lock()
                        .expect("active_session_id lock poisoned") =
                        Some(confirmed.session.id.clone());
                    self.register_session_supervisor(&confirmed.session.id, &target.id, &reused);
                    self.record_pooled_session_summary(&confirmed.session);
                    self.record_project_last_session(&target.id, Some(&confirmed.session.id));
                    self.replay_pending_preferences(&reused);
                    return Ok(Some(confirmed));
                }
            }
        }

        let active_streaming = self
            .live_supervisor()
            .is_some_and(|sup| !sup.activity().is_idle());
        let stage = current_project.id != target.id
            || expected_session_id.is_some()
            || active_streaming
            || self.stream().emit.is_some();
        let (candidate, staged) = if stage {
            let (candidate, committed) = self.staged_supervisor(target, event_sink)?;
            (candidate, Some(committed))
        } else {
            (self.ensure_supervisor_with_sink(event_sink)?, None)
        };
        let result = (|| {
            let response = operation(&candidate, target)?;
            if activation_cancelled(&response) {
                return Ok(None);
            }
            let confirmed = self.confirmed_session(&candidate, &target.id)?;
            if expected_session_id.is_some_and(|expected| expected != confirmed.session.id) {
                return Err("Pi did not open the selected chat.".to_string());
            }
            if let Some(committed) = staged.as_ref() {
                let updated = if current_project.id != target.id {
                    let mut registry = self
                        .inner
                        .registry
                        .lock()
                        .expect("registry lock poisoned")
                        .clone();
                    registry.set_active_project(Path::new(&target.path))?;
                    Some(registry)
                } else {
                    None
                };
                self.promote_staged(&candidate, committed, updated, &current_project.id)?;
            }
            *self
                .inner
                .active_session_id
                .lock()
                .expect("active_session_id lock poisoned") = Some(confirmed.session.id.clone());
            self.register_session_supervisor(&confirmed.session.id, &target.id, &candidate);
            self.record_pooled_session_summary(&confirmed.session);
            self.record_project_last_session(&target.id, Some(&confirmed.session.id));
            Ok(Some(confirmed))
        })();
        if staged.is_some() {
            self.finish_staged(&candidate, result)
        } else {
            result
        }
    }

    fn saved_session(
        &self,
        project: &PiProject,
        session_id: &str,
    ) -> Result<PiSessionSummary, String> {
        let archived = load_archived_session_ids_from(&self.inner.session_meta_path);
        scan_project_sessions_with_archived(&project.id, Path::new(&project.path), &archived)
            .into_iter()
            .find(|session| session.id == session_id)
            .ok_or_else(|| "The selected chat is unavailable in this project.".to_string())
    }

    pub fn switch_session_with_sink(
        &self,
        event_sink: EventSink,
        project_id: String,
        session_id: String,
    ) -> Result<Option<SessionWithMessages>, String> {
        let session_id = require_non_empty("sessionId", &session_id)?;
        self.select_workspace_session(
            event_sink,
            Some(&project_id),
            Some(&session_id),
            |sup, project| {
                let session = self.saved_session(project, &session_id)?;
                sup.rpc(PiRpcCommand::SwitchSession {
                    session_path: session.path,
                })
                .map_err(|e| e.to_string())
            },
        )
    }

    pub fn new_session_with_sink(
        &self,
        event_sink: EventSink,
        project_id: Option<String>,
        parent_session: Option<String>,
    ) -> Result<Option<SessionWithMessages>, String> {
        let mut result =
            self.select_workspace_session(event_sink, project_id.as_deref(), None, |sup, _| {
                sup.rpc(PiRpcCommand::NewSession {
                    parent_session: parent_session.clone(),
                })
                .map_err(|e| e.to_string())
            })?;
        if let Some(confirmed) = result.as_mut() {
            if let Some(ref parent_id) = parent_session {
                let (projects, active_project) = self.snapshot_projects();
                let project_dir = projects
                    .iter()
                    .find(|p| p.id == confirmed.session.project_id)
                    .map(|p| PathBuf::from(&p.path))
                    .unwrap_or_else(|| PathBuf::from(&active_project.path));
                self.record_session_parent(&project_dir, &confirmed.session.id, parent_id);
            }
            confirmed.session.parent_session_id = parent_session;
        }
        Ok(result)
    }

    pub fn set_session_name_with_sink(
        &self,
        event_sink: EventSink,
        project_id: String,
        session_id: String,
        name: String,
    ) -> Result<PiSessionSummary, String> {
        let _workspace = self.lock_workspace();
        let session_id = require_non_empty("sessionId", &session_id)?;
        let name = require_non_empty("name", &name)?;
        let (projects, active_project) = self.snapshot_projects();
        let project = projects
            .iter()
            .find(|project| project.id == project_id)
            .ok_or("Unknown project.")?;

        let pooled_sup = self
            .inner
            .session_pool
            .lock()
            .expect("session_pool lock poisoned")
            .get_live(&session_id, &project_id);
        if let Some(sup) = pooled_sup {
            sup.rpc(PiRpcCommand::SetSessionName { name: name.clone() })
                .map_err(|e| e.to_string())?;
            let summary = self.active_session_summary(&sup, &project_id)?;
            self.record_pooled_session_summary(&summary);
            return Ok(summary);
        }

        if active_project.id == project_id {
            let sup = self.ensure_supervisor_with_sink(Arc::clone(&event_sink))?;
            if self.active_session_summary(&sup, &project_id)?.id == session_id {
                sup.rpc(PiRpcCommand::SetSessionName { name: name.clone() })
                    .map_err(|e| e.to_string())?;
                let summary = self.active_session_summary(&sup, &project_id)?;
                self.record_pooled_session_summary(&summary);
                return Ok(summary);
            }
        }

        let mut saved = self.saved_session(project, &session_id)?;
        let (candidate, _) = self.staged_supervisor(project, event_sink)?;
        let result = (|| {
            let sup = &candidate;
            let response = sup
                .rpc(PiRpcCommand::SwitchSession {
                    session_path: saved.path.clone(),
                })
                .map_err(|e| e.to_string())?;
            if activation_cancelled(&response) {
                return Err("Pi cancelled opening the selected chat.".to_string());
            }
            if self.active_session_summary(sup, &project_id)?.id != session_id {
                return Err("Pi did not open the selected chat.".to_string());
            }
            sup.rpc(PiRpcCommand::SetSessionName { name: name.clone() })
                .map_err(|e| e.to_string())?;
            saved.name = self.active_session_summary(sup, &project_id)?.name;
            Ok(saved)
        })();
        self.finish_staged(&candidate, result)
    }

    fn resolve_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
    ) -> Result<Arc<PiSessionSupervisor>, String> {
        match sup {
            Some(sup) => Ok(sup),
            None => self.ensure_supervisor_with_sink(event_sink),
        }
    }

    pub fn get_tree_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
    ) -> Result<Vec<HistoryTreeNode>, String> {
        let sup = self.resolve_supervisor(sup, event_sink)?;
        let resp = sup.rpc(PiRpcCommand::GetTree).map_err(|e| e.to_string())?;
        Ok(resp
            .data_json
            .as_deref()
            .map(parse_history_tree_raw)
            .unwrap_or_default())
    }

    pub fn get_fork_messages_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
    ) -> Result<Vec<ForkCandidate>, String> {
        let sup = self.resolve_supervisor(sup, event_sink)?;
        let resp = sup
            .rpc(PiRpcCommand::GetForkMessages)
            .map_err(|e| e.to_string())?;
        Ok(parse_data_json(&resp)
            .map(|v| parse_fork_candidates(&v))
            .unwrap_or_default())
    }

    fn branch_session_with_sink(
        &self,
        event_sink: EventSink,
        op: impl FnOnce(&PiSessionSupervisor) -> Result<PiRpcResponse, PiSessionError>,
    ) -> Result<SessionWithMessages, String> {
        let _workspace = self.lock_workspace();
        self.require_active_supervisor_idle()?;
        let sup = self.ensure_supervisor_with_sink(Arc::clone(&event_sink))?;
        let project = self.snapshot_projects().1;
        let parent = self.active_session_summary(&sup, &project.id)?;
        self.require_confirmed_parent(&parent)?;
        let result =
            self.stage_active_mutation(&sup, &project, &parent, event_sink, |candidate| {
                let resp = op(candidate).map_err(|e| e.to_string())?;
                if activation_cancelled(&resp) {
                    return Err("Pi cancelled the chat operation.".to_string());
                }
                self.confirm_replacement(candidate, &resp, &parent)
            })?;
        *self
            .inner
            .active_session_id
            .lock()
            .expect("active_session_id lock poisoned") = Some(result.session.id.clone());
        if let Some(active_sup) = self.live_supervisor() {
            self.register_session_supervisor(&result.session.id, &project.id, &active_sup);
            self.record_pooled_session_summary(&result.session);
        }
        self.record_project_last_session(&project.id, Some(&result.session.id));
        let parent_id = match result.session.parent_session_id.as_deref().map(str::trim) {
            Some(p) if !p.is_empty() && p != parent.path.trim() => p,
            _ => &parent.id,
        };
        self.record_session_parent(Path::new(&project.path), &result.session.id, parent_id);
        Ok(result)
    }

    pub fn fork_with_sink(
        &self,
        event_sink: EventSink,
        entry_id: String,
    ) -> Result<SessionWithMessages, String> {
        let entry_id = require_non_empty("entryId", &entry_id)?;
        self.branch_session_with_sink(event_sink, |sup| sup.rpc(PiRpcCommand::Fork { entry_id }))
    }

    pub fn clone_with_sink(
        &self,
        event_sink: EventSink,
        entry_id: Option<String>,
    ) -> Result<SessionWithMessages, String> {
        self.branch_session_with_sink(event_sink, |sup| sup.rpc(PiRpcCommand::Clone { entry_id }))
    }

    pub fn export_html_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
        output_path: Option<String>,
    ) -> Result<ExportHtmlResult, String> {
        let sup = self.resolve_supervisor(sup, event_sink)?;
        let project_root = sup.cwd().to_path_buf();
        let resolved_output_path = output_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|raw| {
                resolve_export_html_path(raw, Some(&project_root))
                    .to_string_lossy()
                    .to_string()
            });
        let resp = sup
            .rpc(PiRpcCommand::ExportHtml {
                output_path: resolved_output_path.clone(),
            })
            .map_err(|e| e.to_string())?;
        Ok(parse_data_json(&resp)
            .map(|v| parse_export_html(&v, resolved_output_path.as_deref(), Some(&project_root)))
            .unwrap_or_else(|| ExportHtmlResult {
                path: resolved_output_path.unwrap_or_default(),
                html: String::new(),
            }))
    }

    fn requested_model(provider: &str, model_id: &str) -> Result<ModelOption, String> {
        let provider = require_non_empty("provider", provider)?;
        let model_id = require_non_empty("modelId", model_id)?;
        Ok(ModelOption {
            label: resolve_model_label(&provider, &model_id),
            provider,
            model_id,
        })
    }

    pub fn set_model_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
        provider: String,
        model_id: String,
    ) -> Result<ModelOption, String> {
        let model = Self::requested_model(&provider, &model_id)?;
        self.set_model_preference(self.resolve_supervisor(sup, event_sink).ok(), model)
    }

    fn set_model_preference(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        updated_model: ModelOption,
    ) -> Result<ModelOption, String> {
        let Some(sup) = sup else {
            let mut prefs = self.prefs();
            prefs.selected_model = Some(updated_model.clone());
            prefs.model_pending_sync = true;
            return Ok(updated_model);
        };

        let resp = sup
            .rpc(PiRpcCommand::SetModel {
                provider: updated_model.provider.clone(),
                model_id: updated_model.model_id.clone(),
            })
            .map_err(|e| e.to_string())?;
        let confirmed = parse_data_json(&resp)
            .map(|v| parse_model_option(&v, &updated_model.provider, &updated_model.model_id))
            .unwrap_or(updated_model);
        let mut prefs = self.prefs();
        prefs.selected_model = Some(confirmed.clone());
        prefs.model_pending_sync = false;
        Ok(confirmed)
    }

    pub fn set_thinking_level_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
        level: ThinkingLevel,
    ) -> Result<ThinkingLevel, String> {
        self.set_thinking_preference(self.resolve_supervisor(sup, event_sink).ok(), level)
    }

    fn set_thinking_preference(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        level: ThinkingLevel,
    ) -> Result<ThinkingLevel, String> {
        let Some(sup) = sup else {
            let mut prefs = self.prefs();
            prefs.thinking_level = level;
            prefs.thinking_level_pending_sync = true;
            return Ok(level);
        };

        let resp = sup
            .rpc(PiRpcCommand::SetThinkingLevel {
                level: level.as_str().to_string(),
            })
            .map_err(|e| e.to_string())?;
        let confirmed = parse_data_json(&resp)
            .and_then(|v| opt_str(&v, &["level", "thinkingLevel", "thinking_level"]))
            .and_then(|raw| ThinkingLevel::parse(&raw))
            .unwrap_or(level);
        let mut prefs = self.prefs();
        prefs.thinking_level = confirmed;
        prefs.thinking_level_pending_sync = false;
        Ok(confirmed)
    }

    pub fn prompt_with_sink(
        &self,
        event_sink: EventSink,
        message: String,
        images: Vec<PendingAttachment>,
        project_id: String,
        session_id: String,
    ) -> Result<(), String> {
        validate_pending_attachments(&images)?;
        let workspace = self.lock_workspace();
        let (_, current_project) = self.snapshot_projects();
        let sup = self.ensure_supervisor_with_sink(Arc::clone(&event_sink))?;
        let response = sup.rpc(PiRpcCommand::GetState).map_err(|e| e.to_string())?;
        let current_session = parse_data_json(&response)
            .and_then(|data| opt_str(&data, &["sessionId", "id", "session_id"]));
        if current_project.id != project_id || current_session.as_deref() != Some(&session_id) {
            return Err("The active chat changed. Reopen the chat before sending.".to_string());
        }
        let project_dir = PathBuf::from(current_project.path);
        let abort_epoch_before = self.inner.abort_epoch.load(Ordering::Acquire);
        let tree_oid = match capture_snapshot(&project_dir) {
            Ok(oid) => Some(oid),
            Err(err) => {
                emit_warning_notification(
                    &event_sink,
                    format!("Could not capture code undo snapshot before this turn: {err}"),
                );
                None
            }
        };
        let history = checkpoint_candidates(&sup);
        if self.inner.abort_epoch.load(Ordering::Acquire) != abort_epoch_before {
            return Err("Prompt was aborted before being sent.".to_string());
        }
        let response = sup
            .rpc(PiRpcCommand::Prompt {
                message: message.clone(),
                images,
            })
            .map_err(|e| e.to_string())?;
        // Release workspace lock before polling history so immediate steer/follow_up does not stall.
        drop(workspace);
        let disposition = parse_data_json(&response).and_then(|v| opt_str(&v, &["disposition"]));
        if disposition.as_deref() == Some("handled") {
            sup.settle_handled_prompt();
            event_sink(PiUiEvent::AgentSettled {
                summary: Some("handled".to_string()),
                raw_json: r#"{"type":"agent_settled","summary":"handled"}"#.to_string(),
            });
            return Ok(());
        }
        if let (Some(tree_oid), Some(before)) = (tree_oid, history) {
            if !matches!(disposition.as_deref(), Some("queued" | "handled")) {
                if let Some(turn) = submitted_turn(&sup, &before, &message) {
                    if let Err(err) = record_turn_checkpoint(
                        &project_dir,
                        session_id,
                        turn.entry_id,
                        None,
                        message,
                        tree_oid,
                    ) {
                        emit_warning_notification(
                            &event_sink,
                            format!("Could not record code undo checkpoint for this turn: {err}"),
                        );
                    }
                }
            }
        }
        Ok(())
    }

    pub fn revert_turn_with_sink(
        &self,
        event_sink: EventSink,
        entry_id: String,
        revert_code: bool,
        user_turn_index: Option<usize>,
        prompt_text: Option<String>,
    ) -> Result<RevertTurnResult, String> {
        let entry_id = require_non_empty("entryId", &entry_id)?;
        let _workspace = self.lock_workspace();
        self.require_active_supervisor_idle()?;
        let project = self.snapshot_projects().1;
        let project_dir = PathBuf::from(&project.path);
        if revert_code {
            self.require_no_other_busy_supervisor_in_project(&project.id, &project_dir)?;
        }
        let checkpoint_store = revert_code
            .then(|| load_checkpoint_store(&project_dir))
            .transpose()?;
        let sup = self.ensure_supervisor_with_sink(Arc::clone(&event_sink))?;
        let parent = self.active_session_summary(&sup, &project.id)?;
        self.require_confirmed_parent(&parent)?;

        let fork_candidates = checkpoint_candidates(&sup).unwrap_or_default();

        let mut ambiguous_prompt = false;
        let resolved: Option<(usize, &ForkCandidate)> = fork_candidates
            .iter()
            .enumerate()
            .find(|(_, c)| c.entry_id == entry_id)
            .or_else(|| {
                prompt_text
                    .as_deref()
                    .map(normalize_prompt_preview)
                    .filter(|norm| !norm.is_empty())
                    .and_then(|norm| {
                        let mut matches = fork_candidates
                            .iter()
                            .enumerate()
                            .filter(|(_, c)| normalize_prompt_preview(&c.preview) == norm);
                        let first = matches.next()?;
                        if matches.next().is_some() {
                            ambiguous_prompt = true;
                            return None;
                        }
                        Some(first)
                    })
            });

        enum RevertTargetPlan {
            Fork {
                target_idx: usize,
                target_entry_id: String,
                target_preview: Option<String>,
            },
            FallbackNewSession,
        }

        let jsonl_target = if resolved.is_none()
            && !is_synthetic_local_entry_id(&entry_id)
            && !parent.path.trim().is_empty()
        {
            extract_jsonl_active_user_entries(Path::new(&parent.path))
                .into_iter()
                .enumerate()
                .find(|(_, (cid, _))| cid == &entry_id)
        } else {
            None
        };

        let plan = if let Some((target_idx, target)) = resolved {
            if is_synthetic_local_entry_id(&target.entry_id) {
                return Err(format!(
                    "Refusing to fork synthetic entry ID '{}'",
                    target.entry_id
                ));
            }
            RevertTargetPlan::Fork {
                target_idx,
                target_entry_id: target.entry_id.clone(),
                target_preview: (!target.preview.trim().is_empty()).then(|| target.preview.clone()),
            }
        } else if let Some((target_idx, (target_entry_id, target_text))) = jsonl_target {
            RevertTargetPlan::Fork {
                target_idx,
                target_entry_id,
                target_preview: (!target_text.trim().is_empty()).then_some(target_text),
            }
        } else if fork_candidates.is_empty() && user_turn_index.unwrap_or(0) == 0 {
            RevertTargetPlan::FallbackNewSession
        } else if ambiguous_prompt {
            return Err(format!(
                "Unable to resolve entry ID '{}': multiple user turns match the prompt text.",
                entry_id
            ));
        } else {
            return Err(format!(
                "Unable to resolve entry ID '{}' to a valid user turn for forking.",
                entry_id
            ));
        };

        let pending_code_outcome = if let (
            Some(store),
            RevertTargetPlan::Fork {
                target_entry_id,
                target_preview,
                ..
            },
        ) = (checkpoint_store, &plan)
        {
            let lineage = self.session_lineage(&project_dir, Some(&parent.id));
            let preview = target_preview
                .as_deref()
                .or(prompt_text.as_deref())
                .map(normalize_prompt_preview);
            find_checkpoint_with_lineage(&store, &lineage, target_entry_id, preview.as_deref())?
                .map(|checkpoint| {
                    revert_to_snapshot_for_session(
                        &project_dir,
                        &checkpoint.tree_oid,
                        Some(&parent.id),
                    )
                })
                .transpose()?
        } else {
            None
        };

        let fallback_new_session =
            |sup: &PiSessionSupervisor| -> Result<SessionWithMessages, String> {
                let resp = sup
                    .rpc(PiRpcCommand::NewSession {
                        parent_session: None,
                    })
                    .map_err(|e| e.to_string())?;
                if activation_cancelled(&resp) {
                    return Err("Revert was cancelled.".to_string());
                }
                self.confirm_replacement(sup, &resp, &parent)
            };

        let chat_result =
            self.stage_active_mutation(&sup, &project, &parent, event_sink, |sup| match plan {
                RevertTargetPlan::Fork {
                    target_idx,
                    target_entry_id,
                    target_preview,
                } => match sup.rpc(PiRpcCommand::Fork {
                    entry_id: target_entry_id,
                }) {
                    Ok(resp) => {
                        let fork_data = parse_data_json(&resp);
                        if fork_data.as_ref().and_then(|v| opt_bool(v, &["cancelled"]))
                            == Some(true)
                        {
                            Err("Revert was cancelled.".to_string())
                        } else {
                            let fork_text = fork_data
                                .as_ref()
                                .and_then(|v| opt_str(v, &["text"]))
                                .filter(|s| !s.trim().is_empty());
                            let prompt = fork_text.or(target_preview).or_else(|| {
                                prompt_text
                                    .as_deref()
                                    .filter(|s| !s.trim().is_empty())
                                    .map(ToString::to_string)
                            });
                            self.confirm_replacement(sup, &resp, &parent)
                                .map(|swm| (swm, prompt, true))
                        }
                    }
                    Err(_) if target_idx == 0 => {
                        let prompt = target_preview.or_else(|| {
                            prompt_text
                                .as_deref()
                                .filter(|s| !s.trim().is_empty())
                                .map(ToString::to_string)
                        });
                        fallback_new_session(sup).map(|swm| (swm, prompt, false))
                    }
                    Err(err) => Err(err.to_string()),
                },
                RevertTargetPlan::FallbackNewSession => {
                    let prompt = prompt_text
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .map(ToString::to_string);
                    fallback_new_session(sup).map(|swm| (swm, prompt, false))
                }
            });

        let (SessionWithMessages { session, messages }, restored_prompt, forked_from_parent) =
            match chat_result {
                Ok(ok) => ok,
                Err(err) => {
                    if let Some(outcome) = pending_code_outcome {
                        if let Err(rollback) = redo_targeted_revert_checked(
                            &project_dir,
                            &outcome.redo_tree_oid,
                            &outcome.reverted_files,
                            Some(&outcome.target_tree_oid),
                        ) {
                            return Err(format!(
                                "{err}. Could not undo the code restore after Pi failed: {rollback}"
                            ));
                        }
                    }
                    return Err(err);
                }
            };

        if forked_from_parent {
            let parent_id = match session.parent_session_id.as_deref().map(str::trim) {
                Some(p) if !p.is_empty() && p != parent.path.trim() => p,
                _ => &parent.id,
            };
            self.record_session_parent(&project_dir, &session.id, parent_id);
        }

        *self
            .inner
            .active_session_id
            .lock()
            .expect("active_session_id lock poisoned") = Some(session.id.clone());

        let (code_reverted, reverted_files, can_redo, code_revert_note) = if revert_code {
            if let Some(outcome) = pending_code_outcome {
                let save_result = save_last_redo(
                    &project_dir,
                    outcome.redo_tree_oid,
                    outcome.reverted_files.clone(),
                    outcome.target_tree_oid,
                    &session.id,
                );
                let note = save_result.err().map(|err| {
                    format!("Reverted chat and code. The redo checkpoint could not be saved. {err}")
                });
                (true, outcome.reverted_files, note.is_none(), note)
            } else {
                (
                    false,
                    Vec::new(),
                    false,
                    Some("No code snapshot was recorded for this turn.".to_string()),
                )
            }
        } else {
            (false, Vec::new(), false, None)
        };

        Ok(RevertTurnResult {
            session,
            messages,
            restored_prompt,
            code_reverted,
            reverted_files,
            can_redo,
            code_revert_note,
        })
    }

    pub fn redo_revert_with_sink(&self) -> Result<RedoRevertResult, String> {
        let _workspace = self.lock_workspace();
        self.require_active_supervisor_idle()?;
        let project = self.snapshot_projects().1;
        let project_dir = PathBuf::from(&project.path);
        self.require_no_other_busy_supervisor_in_project(&project.id, &project_dir)?;
        let sup = self.ensure_supervisor_with_sink(Arc::new(|_| {}))?;
        let session = self.active_session_summary(&sup, &project.id)?;
        self.require_confirmed_parent(&session)?;
        let restored_files = redo_last_revert(&project_dir, Some(&session.id))?;
        Ok(RedoRevertResult { restored_files })
    }

    fn send_rpc_unit_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
        cmd: PiRpcCommand,
    ) -> Result<(), String> {
        let sup = match sup {
            Some(sup) => sup,
            None => self.ensure_supervisor_with_sink(event_sink)?,
        };
        sup.rpc(cmd).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn send_abort_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
        cmd: PiRpcCommand,
        clear_queue: bool,
    ) -> Result<(), String> {
        let target = sup.or_else(|| self.abort_target());
        let Some(sup) = target else {
            event_sink(PiUiEvent::AgentSettled {
                summary: Some("aborted".to_string()),
                raw_json: r#"{"type":"agent_settled","summary":"aborted"}"#.to_string(),
            });
            return Ok(());
        };
        if clear_queue {
            let _ = sup.rpc(PiRpcCommand::ClearQueue);
        }
        sup.rpc(cmd).map_err(|e| e.to_string())?;
        Ok(())
    }

    fn set_queue_mode_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
        field: &str,
        mode: String,
        build: fn(String) -> PiRpcCommand,
    ) -> Result<(), String> {
        let mode = validate_queue_mode(field, &mode)?;
        self.send_rpc_unit_on_supervisor(sup, event_sink, build(mode))
    }

    pub fn compact_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
        custom_instructions: Option<String>,
    ) -> Result<(), String> {
        self.send_rpc_unit_on_supervisor(
            sup,
            event_sink,
            PiRpcCommand::Compact {
                custom_instructions,
            },
        )
    }

    pub fn steer_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
        message: String,
        images: Vec<PendingAttachment>,
    ) -> Result<(), String> {
        validate_pending_attachments(&images)?;
        let _workspace = self.lock_workspace();
        self.send_rpc_unit_on_supervisor(sup, event_sink, PiRpcCommand::Steer { message, images })
    }

    pub fn follow_up_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
        message: String,
        images: Vec<PendingAttachment>,
    ) -> Result<(), String> {
        validate_pending_attachments(&images)?;
        let _workspace = self.lock_workspace();
        self.send_rpc_unit_on_supervisor(
            sup,
            event_sink,
            PiRpcCommand::FollowUp { message, images },
        )
    }

    pub fn clear_queue_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
    ) -> Result<(), String> {
        self.send_rpc_unit_on_supervisor(sup, event_sink, PiRpcCommand::ClearQueue)
    }

    fn abort_target(&self) -> Option<Arc<PiSessionSupervisor>> {
        let active = self
            .inner
            .supervisor
            .lock()
            .expect("supervisor lock poisoned");
        let pending = self
            .inner
            .pending_supervisor
            .lock()
            .expect("pending supervisor lock poisoned");
        pending
            .as_ref()
            .filter(|sup| sup.is_alive())
            .or_else(|| active.as_ref().filter(|sup| sup.is_alive()))
            .cloned()
    }

    pub fn abort_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
    ) -> Result<(), String> {
        self.inner.abort_epoch.fetch_add(1, Ordering::AcqRel);
        self.send_abort_on_supervisor(sup, event_sink, PiRpcCommand::Abort, true)
    }

    pub fn abort_retry_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
    ) -> Result<(), String> {
        self.send_abort_on_supervisor(sup, event_sink, PiRpcCommand::AbortRetry, false)
    }

    pub fn bash_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
        command: String,
        exclude_from_context: bool,
    ) -> Result<serde_json::Value, String> {
        let command = require_non_empty("command", &command)?;
        let sup = self.resolve_supervisor(sup, event_sink)?;
        let resp = sup
            .rpc_with_timeout(
                PiRpcCommand::Bash {
                    command,
                    exclude_from_context,
                },
                BASH_COMMAND_TIMEOUT,
            )
            .map_err(|e| e.to_string())?;
        Ok(rpc_response_to_serde_value(&resp))
    }

    pub fn abort_bash_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
    ) -> Result<(), String> {
        self.send_rpc_unit_on_supervisor(sup, event_sink, PiRpcCommand::AbortBash)
    }

    pub fn get_session_stats_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
    ) -> Result<serde_json::Value, String> {
        let sup = self.resolve_supervisor(sup, event_sink)?;
        let resp = sup
            .rpc(PiRpcCommand::GetSessionStats)
            .map_err(|e| e.to_string())?;
        Ok(normalize_session_stats_value(rpc_response_to_serde_value(
            &resp,
        )))
    }

    pub fn get_last_assistant_text_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
    ) -> Result<Option<String>, String> {
        let sup = self.resolve_supervisor(sup, event_sink)?;
        let resp = sup
            .rpc(PiRpcCommand::GetLastAssistantText)
            .map_err(|e| e.to_string())?;
        Ok(parse_data_json(&resp).and_then(|v| match v {
            JsonValue::String(s) => Some(s),
            JsonValue::Object(_) => opt_str(&v, &["text", "content", "message"]),
            _ => None,
        }))
    }

    pub fn set_auto_compaction_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
        enabled: bool,
    ) -> Result<(), String> {
        self.send_rpc_unit_on_supervisor(
            sup,
            event_sink,
            PiRpcCommand::SetAutoCompaction { enabled },
        )
    }

    pub fn set_auto_retry_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
        enabled: bool,
    ) -> Result<(), String> {
        self.send_rpc_unit_on_supervisor(sup, event_sink, PiRpcCommand::SetAutoRetry { enabled })
    }

    pub fn set_steering_mode_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
        mode: String,
    ) -> Result<(), String> {
        self.set_queue_mode_on_supervisor(sup, event_sink, "steeringMode", mode, |mode| {
            PiRpcCommand::SetSteeringMode { mode }
        })
    }

    pub fn set_follow_up_mode_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
        mode: String,
    ) -> Result<(), String> {
        self.set_queue_mode_on_supervisor(sup, event_sink, "followUpMode", mode, |mode| {
            PiRpcCommand::SetFollowUpMode { mode }
        })
    }

    fn available_merged_models(&self, sup: Option<&PiSessionSupervisor>) -> Vec<ModelOption> {
        let store = ProviderStore::load(&self.inner.provider_store_path).unwrap_or_default();
        let providers = store.public_profiles();
        let provider_models = models_from_providers(&providers);
        let agent_models = load_pi_agent_models();
        let rpc_models = sup
            .and_then(|s| s.rpc(PiRpcCommand::GetAvailableModels).ok())
            .and_then(|r| parse_data_json(&r))
            .map(|v| parse_models_list(&v))
            .unwrap_or_default();
        merge_models_with_fallback(rpc_models, provider_models, agent_models)
    }

    pub fn cycle_model_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
    ) -> Result<serde_json::Value, String> {
        let sup = self.resolve_supervisor(sup, Arc::clone(&event_sink))?;
        let current_model = self.prefs().selected_model.clone();

        let rpc_result = sup.rpc(PiRpcCommand::CycleModel);
        let mut parsed_from_rpc: Option<ModelOption> = None;
        let mut parsed_thinking: Option<ThinkingLevel> = None;

        if let Ok(resp) = rpc_result {
            if let Some(val) = parse_data_json(&resp) {
                parsed_thinking = opt_str(&val, &["thinkingLevel", "thinking_level", "level"])
                    .and_then(|raw| ThinkingLevel::parse(&raw));
                parsed_from_rpc = try_parse_model_option(&val);
            }
        }

        let same_as_current = match (&parsed_from_rpc, &current_model) {
            (Some(rpc_m), Some(cur)) => {
                rpc_m.provider == cur.provider && rpc_m.model_id == cur.model_id
            }
            _ => false,
        };

        let (final_model, cycled, reason): (ModelOption, bool, Option<String>) =
            if let Some(rpc_m) = parsed_from_rpc.filter(|_| !same_as_current) {
                let mut prefs = self.prefs();
                prefs.selected_model = Some(rpc_m.clone());
                prefs.model_pending_sync = false;
                if let Some(lvl) = parsed_thinking {
                    prefs.thinking_level = lvl;
                    prefs.thinking_level_pending_sync = false;
                }
                (rpc_m, true, None)
            } else {
                let models = self.available_merged_models(Some(&sup));
                if models.len() >= 2 {
                    let next_idx = if let Some(ref cur) = current_model {
                        models
                            .iter()
                            .position(|m| m.provider == cur.provider && m.model_id == cur.model_id)
                            .map(|idx| (idx + 1) % models.len())
                            .unwrap_or(0)
                    } else {
                        0
                    };
                    let next = &models[next_idx];
                    let mut switched = self.set_model_on_supervisor(
                        Some(Arc::clone(&sup)),
                        event_sink,
                        next.provider.clone(),
                        next.model_id.clone(),
                    )?;
                    if switched.label == switched.model_id && next.label != next.model_id {
                        switched.label = next.label.clone();
                        self.prefs().selected_model = Some(switched.clone());
                    }
                    (switched, true, None)
                } else {
                    let single = current_model
                        .or_else(|| models.into_iter().next())
                        .unwrap_or_else(|| fallback_model(&[]));
                    self.prefs().selected_model = Some(single.clone());
                    (single, false, Some("single_model".to_string()))
                }
            };

        let thinking_level = self.prefs().thinking_level;

        Ok(serde_json::json!({
            "model": {
                "provider": final_model.provider,
                "modelId": final_model.model_id,
                "label": final_model.label,
            },
            "provider": final_model.provider,
            "id": final_model.model_id,
            "modelId": final_model.model_id,
            "label": final_model.label,
            "thinkingLevel": thinking_level.as_str(),
            "cycled": cycled,
            "reason": reason,
        }))
    }

    pub fn cycle_thinking_level_on_supervisor(
        &self,
        sup: Option<Arc<PiSessionSupervisor>>,
        event_sink: EventSink,
    ) -> Result<serde_json::Value, String> {
        let sup = self.resolve_supervisor(sup, Arc::clone(&event_sink))?;
        let current_level = self.prefs().thinking_level;

        let rpc_level = sup
            .rpc(PiRpcCommand::CycleThinkingLevel)
            .ok()
            .and_then(|resp| parse_data_json(&resp))
            .and_then(|v| opt_str(&v, &["level", "thinkingLevel", "thinking_level"]))
            .and_then(|raw| ThinkingLevel::parse(&raw));

        let final_level = match rpc_level {
            Some(level) if level != current_level => {
                let mut prefs = self.prefs();
                prefs.thinking_level = level;
                prefs.thinking_level_pending_sync = false;
                level
            }
            _ => {
                let levels = ThinkingLevel::all();
                let cur_idx = levels.iter().position(|&l| l == current_level).unwrap_or(0);
                let next = levels[(cur_idx + 1) % levels.len()];
                self.set_thinking_level_on_supervisor(Some(Arc::clone(&sup)), event_sink, next)?
            }
        };

        Ok(serde_json::json!({
            "level": final_level.as_str(),
            "thinkingLevel": final_level.as_str(),
        }))
    }

    fn require_confirmed_parent(&self, session: &PiSessionSummary) -> Result<(), String> {
        let stream = self.stream();
        if stream.confirmed.as_ref().is_some_and(|data| {
            data.active_project_id != session.project_id || data.active_session_id != session.id
        }) {
            return Err("Pi changed sessions. Reconnect before retrying.".to_string());
        }
        Ok(())
    }

    fn confirm_replacement(
        &self,
        sup: &PiSessionSupervisor,
        response: &PiRpcResponse,
        parent: &PiSessionSummary,
    ) -> Result<SessionWithMessages, String> {
        let data = parse_data_json(response);
        let replacement = if let Some(data) = data.as_ref().filter(|data| has_transcript(data)) {
            let mut session = parse_session_summary(data, &parent.project_id, "", "Untitled");
            if session.id.is_empty() {
                self.confirmed_session(sup, &parent.project_id)?
            } else {
                let mut messages = parse_chat_messages(data);
                self.reconcile_hydrated_messages(sup, &session.path, &mut messages);
                session.message_count = messages.len();
                SessionWithMessages { session, messages }
            }
        } else {
            self.confirmed_session(sup, &parent.project_id)?
        };
        if replacement.session.id == parent.id
            || replacement.session.project_id != parent.project_id
        {
            return Err("Pi did not confirm a replacement for the active chat.".into());
        }
        Ok(replacement)
    }
}

fn resolve_fallback_session_name(
    existing_sessions: &[PiSessionSummary],
    project_id: &str,
    session_id: &str,
    session_path: &str,
) -> String {
    let norm_path = (!session_path.trim().is_empty())
        .then(|| crate::projects::normalize_project_path(Path::new(session_path)));
    if let Some(existing) = existing_sessions.iter().find(|s| {
        (!session_id.is_empty() && s.id == session_id)
            || norm_path.as_ref().is_some_and(|p| {
                !s.path.trim().is_empty()
                    && crate::projects::normalize_project_path(Path::new(&s.path)) == *p
            })
    }) {
        if !existing.name.trim().is_empty() {
            return existing.name.clone();
        }
    }
    let project_names: Vec<String> = existing_sessions
        .iter()
        .filter(|s| s.project_id == project_id)
        .map(|s| s.name.clone())
        .collect();
    next_untitled_session_name(&project_names)
}

fn activation_cancelled(response: &PiRpcResponse) -> bool {
    parse_data_json(response)
        .as_ref()
        .and_then(|data| opt_bool(data, &["cancelled"]))
        .unwrap_or(false)
}

fn is_synthetic_local_entry_id(id: &str) -> bool {
    let trimmed = id.trim();
    trimmed.starts_with("local-") || trimmed.starts_with("stream-") || trimmed.starts_with("msg-")
}

enum WorkspaceRequestTarget {
    Live(WorkspaceRequestOwner),
    Unavailable(String),
}

impl PiAppState {
    fn stream(&self) -> std::sync::MutexGuard<'_, WorkspaceStream> {
        self.inner.stream.lock().expect("workspace stream poisoned")
    }

    fn live_supervisor(&self) -> Option<Arc<PiSessionSupervisor>> {
        self.inner
            .supervisor
            .lock()
            .expect("supervisor lock poisoned")
            .clone()
            .filter(|sup| sup.shutdown_status() == ShutdownState::Running && sup.is_alive())
    }

    fn workspace_request_target(&self, expected: u64) -> Result<WorkspaceRequestTarget, String> {
        if let Some(owner) = self.stream().request_owner(expected)? {
            return Ok(WorkspaceRequestTarget::Live(owner));
        }
        let _switch = self.inner.switch_lock.lock().expect("switch_lock poisoned");
        let _workspace = self.lock_workspace();
        if let Some(owner) = self.stream().request_owner(expected)? {
            return Ok(WorkspaceRequestTarget::Live(owner));
        }
        let child = match self.ensure_supervisor_with_sink(Arc::new(|_| {})) {
            Ok(child) => child,
            Err(error) => return Ok(WorkspaceRequestTarget::Unavailable(error)),
        };
        self.stream()
            .request_owner(expected)?
            .filter(|owner| Arc::ptr_eq(&owner.child, &child))
            .map(WorkspaceRequestTarget::Live)
            .ok_or_else(|| "Reconnect Pi before retrying.".into())
    }

    fn workspace_request_with_supervisor<T>(
        &self,
        expected: u64,
        operation: impl FnOnce(WorkspaceRequestOwner, EventSink) -> Result<T, String>,
    ) -> Result<T, String> {
        let owner = match self.workspace_request_target(expected)? {
            WorkspaceRequestTarget::Live(owner) => owner,
            WorkspaceRequestTarget::Unavailable(error) => return Err(error),
        };
        let epoch = owner.epoch;
        let state = self.clone();
        let sink: EventSink = Arc::new(move |event| {
            let mut stream = state.stream();
            if stream.owns(epoch) {
                stream.forward(epoch.source, event);
            }
        });
        operation(owner, sink)
    }

    fn workspace_request<T>(
        &self,
        expected: u64,
        operation: impl FnOnce(EventSink) -> Result<T, String>,
    ) -> Result<T, String> {
        self.workspace_request_with_supervisor(expected, |_sup, sink| operation(sink))
    }

    fn workspace_switch<T>(
        &self,
        expected: u64,
        operation: impl FnOnce(EventSink) -> Result<T, String>,
        snapshot: impl FnOnce(&T) -> Option<Option<PiBootstrapData>>,
    ) -> Result<T, String> {
        self.workspace_switch_publish(expected, operation, snapshot, |_, _| {})
    }

    fn workspace_switch_publish<T>(
        &self,
        expected: u64,
        operation: impl FnOnce(EventSink) -> Result<T, String>,
        snapshot: impl FnOnce(&T) -> Option<Option<PiBootstrapData>>,
        publish: impl FnOnce(&WorkspaceStream, &T),
    ) -> Result<T, String> {
        let _switch = self.inner.switch_lock.lock().expect("switch_lock poisoned");
        let prior_error = {
            let mut stream = self.stream();
            stream.check(expected)?;
            let prev_err = stream.last_error.clone();
            stream.begin();
            prev_err
        };
        let sink: EventSink = Arc::new(|_| {});
        let mut result = operation(Arc::clone(&sink));
        let mut expected_verified_snapshot = false;
        let next = match result.as_ref().ok().and_then(snapshot) {
            Some(Some(data)) => Some(data),
            Some(None) => {
                expected_verified_snapshot = true;
                match self.bootstrap_with_sink(sink) {
                    Ok(data)
                        if !data.active_session_id.is_empty()
                            && data.connection_error.is_none() =>
                    {
                        Some(data)
                    }
                    Ok(data) => {
                        let err = data.connection_error.clone().unwrap_or_else(|| {
                            "Pi did not confirm the replacement session.".to_string()
                        });
                        result = Err(err);
                        Some(data)
                    }
                    Err(error) => {
                        result = Err(error);
                        None
                    }
                }
            }
            None => None,
        };
        let active = self.live_supervisor();
        let cancellations = {
            let mut stream = self.stream();
            let source = active.as_ref().and_then(|active| {
                stream.children.iter().find_map(|(source, child)| {
                    child
                        .upgrade()
                        .filter(|c| Arc::ptr_eq(c, active))
                        .map(|_| *source)
                })
            });
            let mut prev_dialogs = std::mem::take(&mut stream.dialogs);
            let mut cancellations = Vec::new();
            let mut closed_notifications: Vec<(String, Option<String>)> = Vec::new();
            for (route, dialog) in prev_dialogs.drain() {
                debug_assert!(
                    dialog.attempt.is_none() || dialog.attempt == Some(stream.next_attempt)
                );
                let live_child = stream
                    .children
                    .get(&dialog.source)
                    .and_then(Weak::upgrade)
                    .filter(|sup| {
                        sup.shutdown_status() == ShutdownState::Running && sup.is_alive()
                    });
                let is_pooled_or_active = source == Some(dialog.source)
                    || stream.source_sessions.contains_key(&dialog.source);
                if dialog.attempt.is_none() && live_child.is_some() && is_pooled_or_active {
                    stream.dialogs.insert(route, dialog);
                } else {
                    let sid = stream.source_sessions.get(&dialog.source).cloned();
                    closed_notifications.push((route, sid));
                    if let Some(sup) = stream.children.get(&dialog.source).and_then(Weak::upgrade) {
                        cancellations.push((sup, dialog.id));
                    }
                }
            }
            let effects = std::mem::take(&mut stream.staged_effects);
            if let (Some(data), Some(source)) = (
                next.as_ref()
                    .filter(|data| !data.active_session_id.is_empty()),
                source,
            ) {
                stream.promote(source);
                stream.bind_source_session(source, &data.active_session_id);
                stream.confirmed = Some(data.clone());
                let is_streaming = active.is_some_and(|sup| !sup.activity().is_idle());
                if is_streaming {
                    stream.streaming_sources.insert(source);
                } else {
                    stream.streaming_sources.remove(&source);
                }
                stream.streaming = is_streaming;
                stream.last_error = None;
                stream.phase = WorkspacePhase::Connected;
                stream.publish();
                if let Ok(output) = &result {
                    publish(&stream, output);
                }
                for (source, event) in effects {
                    stream.forward(source, event);
                }
            } else {
                stream.phase =
                    if next.is_none() && source.is_some() && stream.active_source == source {
                        WorkspacePhase::Connected
                    } else {
                        let disconnect_error = next
                            .as_ref()
                            .and_then(|data| data.connection_error.clone())
                            .or_else(|| result.as_ref().err().cloned())
                            .or(prior_error);
                        if let Some(err) = disconnect_error {
                            stream.last_error = Some(err);
                        }
                        if expected_verified_snapshot && result.is_ok() {
                            result = Err(stream.last_error.clone().unwrap_or_else(|| {
                                "Failed to publish verified replacement session snapshot."
                                    .to_string()
                            }));
                        }
                        stream.replace_active_source(None);
                        if let Some(mut data) = next {
                            data.active_session_id.clear();
                            data.messages.clear();
                            stream.confirmed = Some(data);
                        }
                        WorkspacePhase::Disconnected
                    };
                stream.publish();
            }
            for (route, sid) in closed_notifications {
                stream.send_pi(
                    PiUiEvent::ExtensionUiClosed {
                        id: route,
                        reason: Some("cancelled".to_string()),
                    },
                    sid.as_deref(),
                );
            }
            stream.prune_dead_children();
            cancellations
        };
        for (sup, id) in cancellations {
            if let Ok(id) = DialogId::parse(id) {
                let _ = sup.extension_ui_response(&id, ExtensionUiAnswer::Cancelled);
            }
        }
        result
    }

    fn answer_workspace_dialog(
        &self,
        expected: u64,
        dialog_id: String,
        answer: ExtensionUiAnswer,
    ) -> Result<(), String> {
        let (supervisor, id, source) = {
            let mut stream = self.stream();
            stream.check(expected)?;
            let dialog = stream.dialogs.get(&dialog_id).ok_or("Dialog is closed.")?;
            let source = dialog.source;
            let raw_id = dialog.id.clone();
            let Some(supervisor) = stream.children.get(&source).and_then(Weak::upgrade) else {
                stream.dialogs.remove(&dialog_id);
                let sid = stream.source_sessions.get(&source).cloned();
                stream.send_pi(
                    PiUiEvent::ExtensionUiClosed {
                        id: dialog_id,
                        reason: Some("process_exited".to_string()),
                    },
                    sid.as_deref(),
                );
                return Err("The Pi child that opened this dialog has exited.".to_string());
            };
            (
                supervisor,
                DialogId::parse(raw_id).map_err(|error| error.to_string())?,
                source,
            )
        };
        match supervisor.extension_ui_response(&id, answer) {
            Ok(_) => {
                let mut stream = self.stream();
                if stream
                    .dialogs
                    .get(&dialog_id)
                    .is_some_and(|d| d.source == source)
                {
                    stream.dialogs.remove(&dialog_id);
                }
                Ok(())
            }
            Err(error) => {
                if matches!(
                    error,
                    PiSessionError::ExtensionUi(
                        ExtensionUiError::UnknownDialog(_) | ExtensionUiError::Expired(_)
                    ) | PiSessionError::AlreadyShutdown
                        | PiSessionError::ProcessExited { .. }
                ) {
                    let mut stream = self.stream();
                    if stream
                        .dialogs
                        .get(&dialog_id)
                        .is_some_and(|d| d.source == source)
                    {
                        stream.dialogs.remove(&dialog_id);
                        let sid = stream.source_sessions.get(&source).cloned();
                        let reason = match &error {
                            PiSessionError::ExtensionUi(ExtensionUiError::Expired(_)) => "expired",
                            PiSessionError::ProcessExited { .. } => "process_exited",
                            _ => "closed",
                        };
                        stream.send_pi(
                            PiUiEvent::ExtensionUiClosed {
                                id: dialog_id,
                                reason: Some(reason.to_string()),
                            },
                            sid.as_deref(),
                        );
                    }
                }
                Err(error.to_string())
            }
        }
    }
}

fn emit_warning_notification(event_sink: &EventSink, warning: String) {
    eprintln!("[verity] {warning}");
    let raw_json = serde_json::json!({
        "type": "extension_ui_effect",
        "method": "notify",
        "notifyType": "warning",
        "message": &warning,
    })
    .to_string();
    event_sink(PiUiEvent::ExtensionUiEffect {
        effect: ExtensionUiEffectPayload {
            method: "notify".to_string(),
            message: Some(warning),
            notify_type: Some("warning".to_string()),
            ..Default::default()
        },
        raw_json,
    });
}

fn tauri_workspace_emitter<R: Runtime>(app: &AppHandle<R>) -> WorkspaceEmitter {
    let app_handle = app.clone();
    Arc::new(move |event| {
        let _ = app_handle.emit(PI_EVENT_NAME, event);
    })
}

pub async fn run_blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|e| format!("blocking task failed: {}", e))?
}

macro_rules! pi_sink_commands {
    ($(
        $cmd:ident ( $($arg:ident : $arg_ty:ty),* $(,)? ) -> $ret:ty => $method:ident ;
    )*) => {
        $(
            #[tauri::command]
            pub async fn $cmd(
                state: State<'_, PiAppState>,
                expected_generation: String,
                $($arg: $arg_ty),*
            ) -> Result<$ret, String> {
                let app_state = state.inner().clone();
                let expected = parse_generation(&expected_generation)?;
                run_blocking(move || {
                    app_state.workspace_request(expected, |sink| app_state.$method(sink $(, $arg)*))
                }).await
            }
        )*
    };
}

macro_rules! pi_bound_commands {
    ($(
        $cmd:ident ( $($arg:ident : $arg_ty:ty),* $(,)? ) -> $ret:ty => $method:ident ;
    )*) => {
        $(
            #[tauri::command]
            pub async fn $cmd(
                state: State<'_, PiAppState>,
                expected_generation: String,
                $($arg: $arg_ty),*
            ) -> Result<$ret, String> {
                let app_state = state.inner().clone();
                let expected = parse_generation(&expected_generation)?;
                run_blocking(move || {
                    app_state.workspace_request_with_supervisor(expected, |owner, sink| {
                        app_state.$method(Some(owner.child), sink $(, $arg)*)
                    })
                }).await
            }
        )*
    };
}

fn parse_generation(value: &str) -> Result<u64, String> {
    value
        .parse()
        .map_err(|_| "Invalid workspace generation.".to_string())
}

macro_rules! pi_switch_commands {
    ($(
        $cmd:ident ( $($arg:ident : $arg_ty:ty),* ) => $method:ident, $snapshot:expr;
    )*) => {$(
        #[tauri::command]
        pub async fn $cmd(
            state: State<'_, PiAppState>,
            expected_generation: String,
            $($arg: $arg_ty),*
        ) -> Result<(), String> {
            let app_state = state.inner().clone();
            let expected = parse_generation(&expected_generation)?;
            run_blocking(move || {
                app_state.workspace_switch(expected,
                    |sink| app_state.$method(sink $(, $arg)*), $snapshot).map(|_| ())
            }).await
        }
    )*};
}

pi_switch_commands! {
    pi_set_session_name(project_id: String, session_id: String, name: String) => set_session_name_with_sink, |_| Some(None);
    pi_switch_session(project_id: String, session_id: String) => switch_session_with_sink, |result: &Option<_>| result.as_ref().map(|_| None);
    pi_new_session(project_id: Option<String>, parent_session: Option<String>) => new_session_with_sink, |result: &Option<_>| result.as_ref().map(|_| None);
    pi_fork(entry_id: String) => fork_with_sink, |_| Some(None);
    pi_clone(entry_id: Option<String>) => clone_with_sink, |_| Some(None);
    pi_add_project(path: String) => add_project_with_sink, |data: &PiBootstrapData| Some(Some(data.clone()));
    pi_remove_project(path: String) => remove_project_with_sink, |data: &PiBootstrapData| Some(Some(data.clone()));
    pi_switch_project(path: String) => switch_project_with_sink, |data: &PiBootstrapData| Some(Some(data.clone()));
    pi_archive_session(session_id: String, archived: bool) => archive_session_with_sink, |data: &PiBootstrapData| Some(Some(data.clone()));
    pi_delete_session(session_id: String) => delete_session_with_sink, |data: &PiBootstrapData| Some(Some(data.clone()));
}

pi_sink_commands! {
    pi_prompt(message: String, images: Vec<PendingAttachment>, project_id: String, session_id: String) -> () => prompt_with_sink;
}

pi_bound_commands! {
    pi_get_tree() -> Vec<HistoryTreeNode> => get_tree_on_supervisor;
    pi_get_fork_messages() -> Vec<ForkCandidate> => get_fork_messages_on_supervisor;
    pi_export_html(output_path: Option<String>) -> ExportHtmlResult => export_html_on_supervisor;
    pi_steer(message: String, images: Vec<PendingAttachment>) -> () => steer_on_supervisor;
    pi_follow_up(message: String, images: Vec<PendingAttachment>) -> () => follow_up_on_supervisor;
    pi_clear_queue() -> () => clear_queue_on_supervisor;
    pi_abort() -> () => abort_on_supervisor;
    pi_abort_retry() -> () => abort_retry_on_supervisor;
    pi_abort_bash() -> () => abort_bash_on_supervisor;
    pi_get_session_stats() -> serde_json::Value => get_session_stats_on_supervisor;
    pi_get_last_assistant_text() -> Option<String> => get_last_assistant_text_on_supervisor;
    pi_set_auto_compaction(enabled: bool) -> () => set_auto_compaction_on_supervisor;
    pi_set_auto_retry(enabled: bool) -> () => set_auto_retry_on_supervisor;
    pi_set_steering_mode(mode: String) -> () => set_steering_mode_on_supervisor;
    pi_set_follow_up_mode(mode: String) -> () => set_follow_up_mode_on_supervisor;
    pi_cycle_model() -> serde_json::Value => cycle_model_on_supervisor;
    pi_cycle_thinking_level() -> serde_json::Value => cycle_thinking_level_on_supervisor;
}

impl PiAppState {
    fn workspace_preference<T>(
        &self,
        expected: u64,
        update: impl FnOnce(Option<Arc<PiSessionSupervisor>>) -> Result<T, String>,
    ) -> Result<T, String> {
        match self.workspace_request_target(expected)? {
            WorkspaceRequestTarget::Live(owner) => update(Some(owner.child)),
            WorkspaceRequestTarget::Unavailable(_) => {
                let stream = self.stream();
                stream.check(expected)?;
                if matches!(stream.phase, WorkspacePhase::Switching { .. }) {
                    return Err("Pi is switching workspaces.".into());
                }
                update(None)
            }
        }
    }

    fn workspace_set_model(
        &self,
        expected: u64,
        provider: String,
        model_id: String,
    ) -> Result<ModelOption, String> {
        let model = Self::requested_model(&provider, &model_id)?;
        self.workspace_preference(expected, |child| self.set_model_preference(child, model))
    }

    fn workspace_set_thinking_level(
        &self,
        expected: u64,
        level: ThinkingLevel,
    ) -> Result<ThinkingLevel, String> {
        self.workspace_preference(expected, |child| self.set_thinking_preference(child, level))
    }
}

#[tauri::command]
pub async fn pi_set_model(
    state: State<'_, PiAppState>,
    expected_generation: String,
    provider: String,
    model_id: String,
) -> Result<ModelOption, String> {
    let app_state = state.inner().clone();
    let expected = parse_generation(&expected_generation)?;
    run_blocking(move || app_state.workspace_set_model(expected, provider, model_id)).await
}

#[tauri::command]
pub async fn pi_set_thinking_level(
    state: State<'_, PiAppState>,
    expected_generation: String,
    level: ThinkingLevel,
) -> Result<ThinkingLevel, String> {
    let app_state = state.inner().clone();
    let expected = parse_generation(&expected_generation)?;
    run_blocking(move || app_state.workspace_set_thinking_level(expected, level)).await
}

#[tauri::command]
pub async fn pi_compact(
    state: State<'_, PiAppState>,
    expected_generation: String,
    custom_instructions: Option<String>,
) -> Result<(), String> {
    let app_state = state.inner().clone();
    let expected = parse_generation(&expected_generation)?;
    run_blocking(move || {
        app_state.workspace_request_with_supervisor(expected, |owner, sink| {
            app_state.compact_on_supervisor(Some(owner.child), sink, custom_instructions)
        })
    })
    .await
}

impl PiAppState {
    fn bootstrap_or_reconnect(
        &self,
        emitter: WorkspaceEmitter,
        expected: u64,
    ) -> Result<(), String> {
        let (republish, mut switch_expected) = {
            let mut stream = self.stream();
            stream.emit = Some(emitter);
            if expected == 0 && stream.generation != 0 {
                match stream.phase {
                    WorkspacePhase::Connected if stream.active_source.is_some() => {
                        (true, stream.generation)
                    }
                    WorkspacePhase::Switching { .. } => {
                        return Err("Pi is switching workspaces.".to_string());
                    }
                    WorkspacePhase::Connected | WorkspacePhase::Disconnected => {
                        (false, stream.generation)
                    }
                }
            } else {
                (false, expected)
            }
        };
        if republish {
            recover_project_restore(&self.project_path())?;
            let stream = self.stream();
            if matches!(stream.phase, WorkspacePhase::Switching { .. }) {
                return Err("Pi is switching workspaces.".to_string());
            }
            if matches!(stream.phase, WorkspacePhase::Connected) && stream.active_source.is_some() {
                stream.publish();
                return Ok(());
            }
            switch_expected = stream.generation;
        }
        self.workspace_switch(
            switch_expected,
            |sink| {
                let _workspace = self.lock_workspace();
                self.bootstrap_with_sink(sink)
            },
            |data| Some(Some(data.clone())),
        )?;
        Ok(())
    }
}

#[tauri::command]
pub async fn pi_bootstrap(
    app: AppHandle,
    state: State<'_, PiAppState>,
    expected_generation: String,
) -> Result<(), String> {
    let app_state = state.inner().clone();
    let expected = parse_generation(&expected_generation)?;
    run_blocking(move || app_state.bootstrap_or_reconnect(tauri_workspace_emitter(&app), expected))
        .await
}

#[tauri::command]
pub async fn pi_extension_ui_response(
    state: State<'_, PiAppState>,
    expected_generation: String,
    dialog_id: String,
    answer: ExtensionUiAnswer,
) -> Result<(), String> {
    let app_state = state.inner().clone();
    let expected = parse_generation(&expected_generation)?;
    run_blocking(move || app_state.answer_workspace_dialog(expected, dialog_id, answer)).await
}

impl PiAppState {
    fn workspace_bash(
        &self,
        expected: u64,
        command: String,
        exclude_from_context: bool,
    ) -> Result<(), String> {
        self.workspace_bash_with(expected, command, |child, sink, command| {
            self.bash_on_supervisor(Some(child), sink, command, exclude_from_context)
        })
    }

    fn workspace_bash_with(
        &self,
        expected: u64,
        command: String,
        run: impl FnOnce(
            Arc<PiSessionSupervisor>,
            EventSink,
            String,
        ) -> Result<serde_json::Value, String>,
    ) -> Result<(), String> {
        self.workspace_request_with_supervisor(expected, |owner, sink| {
            self.stream().start_bash(owner.epoch, &command)?;
            let result = run(owner.child, sink, command.clone());
            self.stream().finish_bash(owner.epoch, command, &result);
            result.map(|_| ())
        })
    }
}

#[tauri::command]
pub async fn pi_bash(
    state: State<'_, PiAppState>,
    expected_generation: String,
    command: String,
    exclude_from_context: bool,
) -> Result<(), String> {
    let app_state = state.inner().clone();
    let expected = parse_generation(&expected_generation)?;
    run_blocking(move || app_state.workspace_bash(expected, command, exclude_from_context)).await
}

#[tauri::command]
pub async fn pi_open_external_url(url: String) -> Result<(), String> {
    let validated = validate_external_open_url(&url)?;
    run_blocking(move || launch_os_browser(&validated)).await
}

#[tauri::command]
pub async fn pi_open_local_path(
    raw_path: String,
    workspace_path: Option<String>,
) -> Result<(), String> {
    run_blocking(move || {
        let action = resolve_local_open_target(&raw_path, workspace_path.as_deref())?;
        launch_local_open_action(&action)
    })
    .await
}

#[tauri::command]
pub async fn pi_pick_project_folder(app: AppHandle) -> Result<Option<String>, String> {
    run_blocking(move || {
        use tauri_plugin_dialog::DialogExt;
        let picked = app.dialog().file().blocking_pick_folder();
        Ok(picked
            .and_then(|fp| fp.into_path().ok())
            .map(|p| p.to_string_lossy().to_string()))
    })
    .await
}

#[tauri::command]
pub async fn pi_revert_turn(
    state: State<'_, PiAppState>,
    expected_generation: String,
    entry_id: String,
    revert_code: bool,
    user_turn_index: Option<usize>,
    prompt_text: Option<String>,
) -> Result<serde_json::Value, String> {
    let app_state = state.inner().clone();
    let expected = parse_generation(&expected_generation)?;
    run_blocking(move || {
        app_state
            .workspace_switch_publish(
                expected,
                |sink| {
                    app_state.revert_turn_with_sink(
                        sink,
                        entry_id,
                        revert_code,
                        user_turn_index,
                        prompt_text,
                    )
                },
                |_| Some(None),
                |stream, result| stream.send("turn_reverted", result),
            )
            .map(|result| {
                serde_json::json!({
                    "codeReverted": result.code_reverted,
                    "revertedFiles": result.reverted_files,
                    "codeRevertNote": result.code_revert_note,
                })
            })
    })
    .await
}

#[tauri::command]
pub async fn pi_redo_revert(
    state: State<'_, PiAppState>,
    expected_generation: String,
) -> Result<RedoRevertResult, String> {
    let app_state = state.inner().clone();
    let expected = parse_generation(&expected_generation)?;
    run_blocking(move || {
        app_state.workspace_switch_publish(
            expected,
            |_| app_state.redo_revert_with_sink(),
            |_| Some(None),
            |stream, _| stream.send("revert_redone", ()),
        )
    })
    .await
}

#[tauri::command]
pub async fn pi_discard_interrupted_restore(
    state: State<'_, PiAppState>,
    project_dir: String,
    expected_generation: Option<String>,
) -> Result<bool, String> {
    let app_state = state.inner().clone();
    let expected = expected_generation
        .as_deref()
        .map(parse_generation)
        .transpose()?;
    run_blocking(move || {
        let _switch = app_state
            .inner
            .switch_lock
            .lock()
            .expect("switch_lock poisoned");
        if let Some(expected) = expected {
            app_state.stream().check(expected)?;
        }
        let _workspace = app_state.lock_workspace();
        let requested = crate::projects::normalize_project_path(Path::new(&project_dir));
        let active = crate::projects::normalize_project_path(&app_state.project_path());
        let is_registered = requested == active
            || app_state
                .inner
                .registry
                .lock()
                .expect("project registry lock poisoned")
                .projects
                .iter()
                .any(|p| crate::projects::normalize_project_path(Path::new(&p.path)) == requested);
        if !is_registered {
            return Err("Project directory is not registered.".to_string());
        }
        crate::snapshots::discard_interrupted_restore(&requested)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_util::unique_temp_dir;
    use crate::pi_session::FakePiHarness;
    use crate::providers::ProviderProfileInput;
    use std::sync::mpsc;
    use std::time::Duration;

    fn missing_pi_config(cwd: PathBuf) -> PiSessionConfig {
        PiSessionConfig {
            program: "/nonexistent/verity-missing-pi-binary".to_string(),
            args: vec![],
            cwd,
            env: Vec::new(),
            command_timeout: Duration::from_secs(1),
            no_session: false,
        }
    }

    fn retained_delegation_repo(path: &Path) {
        fs::create_dir_all(path).unwrap();
        assert!(Command::new("git")
            .args(["init", "-q"])
            .arg(path)
            .status()
            .unwrap()
            .success());
        let directory = path.join(".git/verity-delegations/fixture");
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join("active"), "unknown controller identity").unwrap();
        let result = serde_json::json!({
            "schema_version": 1, "task_id": "fixture", "mode": "audit", "lifecycle": "completed",
            "checking": "not_checked", "reason": "fixture", "provider": "p", "model": "m",
            "thinking": "high", "worktree_path": null, "base_commit": null, "candidate_commit": null,
            "checked_commit": null, "request_digest": "digest", "checks": [], "evidence": [],
            "summary": "fixture", "elapsed_ms": 0, "tool_calls": 0, "claim_limits": [], "cleaned_up": false,
        }).to_string();
        verity_core::delegation::DelegationResult::from_json(&result).unwrap();
        fs::write(directory.join("result.json"), result).unwrap();
    }

    fn retained_owner_config(root: &Path, trigger: &str) -> PiSessionConfig {
        PiSessionConfig {
            program: "node".to_string(),
            args: vec!["-e".to_string(), r#"
const fs = require("node:fs");
fs.appendFileSync(process.env.SPAWN_LOG, process.cwd() + "\n");
const send = (event) => process.stdout.write(JSON.stringify(event) + "\n");
require("node:readline").createInterface({ input: process.stdin }).on("line", (line) => {
  const request = JSON.parse(line);
  if (request.type === process.env.DELEGATE_ON) {
    send({type:"tool_execution_start", toolCallId:"tc", toolName:"verity_delegate", args:{repo_path:".", task_id:"fixture"}});
    send({type:"tool_execution_end", toolCallId:"tc", toolName:"verity_delegate", isError:true});
    send({type:"agent_end"});
  }
  send({type:"response", id:request.id, command:request.type, success:true,
    data:request.type === "new_session" ? {cancelled:true} : {sessionId:"original", sessionFile:"session.jsonl", messages:[]}});
});
"#.to_string()],
            cwd: root.to_path_buf(),
            env: vec![
                ("SPAWN_LOG".to_string(), root.join("spawns.log").to_string_lossy().into_owned()),
                ("DELEGATE_ON".to_string(), trigger.to_string()),
            ],
            command_timeout: Duration::from_secs(5),
            no_session: false,
        }
    }

    fn wait_for_drain(supervisor: &PiSessionSupervisor) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while supervisor.shutdown_status() != ShutdownState::Draining {
            assert!(
                std::time::Instant::now() < deadline,
                "shutdown did not start draining"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn noop_sink() -> EventSink {
        Arc::new(|_| {})
    }

    fn settled_sink() -> (EventSink, mpsc::Receiver<()>) {
        let (tx, rx) = mpsc::channel();
        let sink: EventSink = Arc::new(move |ev| {
            if matches!(ev, PiUiEvent::AgentSettled { .. }) {
                let _ = tx.send(());
            }
        });
        (sink, rx)
    }

    fn node_config(cwd: PathBuf, script: &str) -> PiSessionConfig {
        let mut config = PiSessionConfig::default_pi(cwd);
        config.program = "node".to_string();
        config.args = vec!["-e".to_string(), script.to_string()];
        config
    }

    fn provider_input(
        id: &str,
        name: &str,
        api: &str,
        base_url: &str,
        models: &[&str],
        api_key: Option<&str>,
    ) -> ProviderProfileInput {
        ProviderProfileInput {
            id: id.to_string(),
            name: name.to_string(),
            api: api.to_string(),
            base_url: base_url.to_string(),
            sign_in_url: None,
            models: models.iter().map(|m| (*m).to_string()).collect(),
            model_overrides: None,
            api_key: api_key.map(str::to_string),
        }
    }

    fn save_provider(store_path: &Path, input: ProviderProfileInput) {
        let mut store = ProviderStore::default();
        store.upsert(input).unwrap();
        store.save_atomic(store_path).unwrap();
    }

    fn write_session_file(
        sessions_dir: &Path,
        filename: &str,
        id: &str,
        name: &str,
        ts: &str,
        cwd: &Path,
    ) -> PathBuf {
        let path = sessions_dir.join(filename);
        fs::write(
            &path,
            format!(
                r#"{{"type":"session","id":"{id}","name":"{name}","timestamp":"{ts}","cwd":{}}}"#,
                verity_core::json::escape_json_string(&cwd.to_string_lossy())
            ),
        )
        .unwrap();
        path
    }

    fn connect_workspace(state: &PiAppState) -> Result<PiBootstrapData, String> {
        state.workspace_switch(
            0,
            |sink| state.bootstrap_with_sink(sink),
            |data| Some(Some(data.clone())),
        )
    }

    #[test]
    fn incomplete_shutdown_retains_owner_and_rejects_replacement_until_retry() {
        let root = unique_temp_dir("retained-shutdown-owner");
        retained_delegation_repo(&root);
        let state = PiAppState::with_config(
            root.clone(),
            root.join("providers.json"),
            retained_owner_config(&root, "prompt"),
        );
        let weak = Arc::downgrade(&state.inner);
        let events = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&events);
        let sink: EventSink = Arc::new(move |event| {
            if matches!(event, PiUiEvent::Error { .. }) {
                if let Some(inner) = weak.upgrade() {
                    let state = PiAppState { inner };
                    assert_eq!(
                        state.project_path(),
                        fs::canonicalize(&state.inner.default_cwd).unwrap()
                    );
                    assert!(state.has_live_supervisor());
                    assert!(state.ensure_supervisor_with_sink(Arc::new(|_| {})).is_err());
                }
            }
            recorded.lock().unwrap().push(event);
        });
        let supervisor = state
            .ensure_supervisor_with_sink(Arc::clone(&sink))
            .unwrap();
        supervisor
            .rpc(PiRpcCommand::Prompt {
                message: "delegate".into(),
                images: vec![],
            })
            .unwrap();
        let saved_projects = fs::read(&state.inner.projects_store_path).unwrap();
        events.lock().unwrap().clear();
        let shutting_down = state.clone();
        let shutdown = std::thread::spawn(move || shutting_down.shutdown());
        wait_for_drain(&supervisor);
        assert!(state.has_live_supervisor());
        assert!(state
            .ensure_supervisor_with_sink(Arc::clone(&sink))
            .is_err());
        assert!(state
            .switch_project_with_sink(Arc::clone(&sink), root.to_string_lossy().into_owned())
            .is_err());
        assert!(state
            .add_project_with_sink(Arc::clone(&sink), root.to_string_lossy().into_owned())
            .is_err());
        assert!(state
            .remove_project_with_sink(Arc::clone(&sink), root.to_string_lossy().into_owned())
            .is_err());
        assert!(state
            .new_session_with_sink(Arc::clone(&sink), None, None)
            .is_err());
        state.notify_providers_changed();
        assert!(!shutdown.join().unwrap());
        assert!(state.has_live_supervisor());
        assert_eq!(
            fs::read(&state.inner.projects_store_path).unwrap(),
            saved_projects
        );
        assert_eq!(
            fs::read_to_string(root.join("spawns.log"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        assert!(!events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, PiUiEvent::AgentSettled { .. })));

        fs::remove_file(root.join(".git/verity-delegations/fixture/active")).unwrap();
        let replacement = state.ensure_supervisor_with_sink(sink).unwrap();
        replacement.rpc(PiRpcCommand::GetState).unwrap();
        assert!(!Arc::ptr_eq(&supervisor, &replacement));
        assert!(supervisor.shutdown_status() == ShutdownState::Stopped);
        assert_eq!(
            fs::read_to_string(root.join("spawns.log"))
                .unwrap()
                .lines()
                .count(),
            2
        );
        assert!(state.shutdown());
        assert!(state.shutdown());
        assert!(!state.has_live_supervisor());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cancelled_staging_retains_draining_candidate_without_committing_project() {
        let root = unique_temp_dir("retained-staged-owner");
        let other = root.join("other");
        retained_delegation_repo(&root);
        retained_delegation_repo(&other);
        let state = PiAppState::with_config(
            root.clone(),
            root.join("providers.json"),
            retained_owner_config(&root, "new_session"),
        );
        let sink: EventSink = Arc::new(|_| {});
        state
            .add_project_with_sink(Arc::clone(&sink), other.to_string_lossy().into_owned())
            .unwrap();
        state
            .switch_project_with_sink(Arc::clone(&sink), root.to_string_lossy().into_owned())
            .unwrap();
        let original = state
            .ensure_supervisor_with_sink(Arc::clone(&sink))
            .unwrap();
        original.rpc(PiRpcCommand::GetState).unwrap();
        let initial_spawns = fs::read_to_string(root.join("spawns.log"))
            .unwrap()
            .lines()
            .count();
        let saved_projects = fs::read(&state.inner.projects_store_path).unwrap();
        let saved_session = state.inner.active_session_id.lock().unwrap().clone();
        let project = state
            .snapshot_projects()
            .0
            .into_iter()
            .find(|project| project.id == project_from_path(&other).id)
            .unwrap();
        let changing = state.clone();
        let change_sink = Arc::clone(&sink);
        let change = std::thread::spawn(move || {
            changing.new_session_with_sink(change_sink, Some(project.id), None)
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let candidate = loop {
            if let Some(candidate) = state.inner.pending_supervisor.lock().unwrap().clone() {
                break candidate;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "candidate did not start"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        wait_for_drain(&candidate);
        assert!(state.has_live_supervisor());
        assert!(state
            .ensure_supervisor_with_sink(Arc::clone(&sink))
            .is_err());
        assert!(state
            .abort_retry_on_supervisor(None, Arc::clone(&sink))
            .is_err());
        assert!(change.join().unwrap().is_err());
        assert!(candidate.shutdown_status() == ShutdownState::Draining);
        assert_eq!(state.project_path(), fs::canonicalize(&root).unwrap());
        assert_eq!(
            fs::read(&state.inner.projects_store_path).unwrap(),
            saved_projects
        );
        assert_eq!(
            *state.inner.active_session_id.lock().unwrap(),
            saved_session
        );
        assert_eq!(
            fs::read_to_string(root.join("spawns.log"))
                .unwrap()
                .lines()
                .count(),
            initial_spawns + 1
        );
        fs::remove_file(other.join(".git/verity-delegations/fixture/active")).unwrap();
        let retained = state.ensure_supervisor_with_sink(sink).unwrap();
        assert!(Arc::ptr_eq(&original, &retained));
        assert!(candidate.shutdown_status() == ShutdownState::Stopped);
        assert_eq!(
            fs::read_to_string(root.join("spawns.log"))
                .unwrap()
                .lines()
                .count(),
            initial_spawns + 1
        );
        assert!(state.shutdown());
        assert!(state.shutdown());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_model_pi_recovery_gate() {
        use crate::snapshots::tests::{
            interrupt_restore, print_restore_trace, RestoreObservation, TestEnv,
        };

        let script = r#"
const fs = require("node:fs");
const read = (name) => fs.readFileSync(name, "utf8");
const log = (event) => fs.appendFileSync("../pi-access",
  JSON.stringify([event, [read("a.txt"), read("z.txt")], read("sibling.txt"), "Parent", false]) + "\n");
log("Reopened");
require("node:readline").createInterface({ input: process.stdin }).on("line", (line) => {
  const { type, id } = JSON.parse(line);
  log(({ prompt: "Prompt", bash: "Bash" })[type] || type);
  console.log(JSON.stringify({ type: "response", id, command: type, success: true,
    data: type === "get_state" ? { id: "Parent", name: "Parent" } : { messages: [] } }));
});
"#;
        for (command, refused) in ["Reopened", "Prompt", "Bash", "Switch"]
            .into_iter()
            .flat_map(|command| [(command, false), (command, true)])
        {
            let env = TestEnv::new("restore-pi-access", true);
            env.write("a.txt", "Checkpoint");
            env.write("z.txt", "Checkpoint");
            env.write("sibling.txt", "Before");
            let checkpoint = env.capture();
            env.write("a.txt", "Before");
            env.write("z.txt", "Before");
            let initial = if command == "Switch" {
                let other = env.root.join("other");
                fs::create_dir(&other).unwrap();
                for file in ["a.txt", "z.txt", "sibling.txt"] {
                    fs::copy(env.project.join(file), other.join(file)).unwrap();
                }
                other
            } else {
                env.project.clone()
            };
            let mut config = PiSessionConfig::default_pi(initial.clone());
            config.program = "node".into();
            config.args = vec!["-e".into(), script.into()];
            let state = PiAppState::with_config(initial, env.root.join("providers.json"), config);
            state.stream().emit = Some(Arc::new(|_| {}));
            let connect = |state: &PiAppState| {
                state.workspace_switch(
                    0,
                    |sink| state.bootstrap_with_sink(sink),
                    |data| Some(Some(data.clone())),
                )
            };
            let log = env.root.join("pi-access");
            if command != "Reopened" {
                assert_eq!(connect(&state).unwrap().active_session_id, "Parent");
                fs::remove_file(&log).unwrap();
            }
            let read = |name| fs::read_to_string(env.project.join(name)).unwrap();
            let stopped = || {
                RestoreObservation(
                    "Crash".into(),
                    [read("a.txt"), read("z.txt")],
                    read("sibling.txt"),
                    "Parent".into(),
                    false,
                )
            };
            interrupt_restore(&env, "revert", &checkpoint, "after", 0);
            assert_eq!(stopped().1, ["Checkpoint", "Before"]);
            let mut trace = vec![stopped()];
            if command == "Reopened" && !refused {
                interrupt_restore(&env, "reopen", "", "before", 0);
                trace.push(stopped());
                interrupt_restore(&env, "reopen", "", "after", 0);
                trace.push(stopped());
            }
            if refused {
                env.write("z.txt", "Edited");
            }
            let result = match command {
                "Reopened" => connect(&state).map(|_| ()),
                "Prompt" => state.workspace_request(1, |sink| {
                    state.prompt_with_sink(
                        sink,
                        "test prompt".into(),
                        vec![],
                        state.snapshot_projects().1.id,
                        "Parent".into(),
                    )
                }),
                "Bash" => state
                    .workspace_request(1, |sink| {
                        state.bash_on_supervisor(None, sink, "test command".into(), false)
                    })
                    .map(|_| ()),
                "Switch" => state
                    .workspace_switch(
                        1,
                        |sink| {
                            state.add_project_with_sink(
                                sink,
                                env.project.to_string_lossy().into_owned(),
                            )
                        },
                        |data| Some(Some(data.clone())),
                    )
                    .map(|_| ()),
                _ => unreachable!(),
            };
            if refused {
                let error = result.unwrap_err();
                assert!(
                    error.contains("conflicts with changes"),
                    "{command}: {error}"
                );
                assert!(!log.exists(), "{command}: {:?}", fs::read_to_string(&log));
                assert_eq!(read("z.txt"), "Edited");
                if command == "Reopened" {
                    assert!(!state.has_live_supervisor());
                    trace.push(RestoreObservation(
                        "Refused".into(),
                        [read("a.txt"), read("z.txt")],
                        read("sibling.txt"),
                        "Parent".into(),
                        false,
                    ));
                    print_restore_trace("refused_startup", &trace);
                } else if command == "Switch" {
                    assert_eq!(state.project_path().file_name().unwrap(), "other");
                }
            } else {
                result.unwrap();
                let access: Vec<RestoreObservation> = fs::read_to_string(&log)
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
                assert!(access
                    .iter()
                    .all(|step| step.1 == ["Checkpoint", "Checkpoint"]));
                let event = if command == "Switch" {
                    "Reopened"
                } else {
                    command
                };
                trace.push(access.into_iter().find(|step| step.0 == event).unwrap());
                if command != "Switch" {
                    let case = match command {
                        "Reopened" => "interrupted_apply",
                        "Prompt" => "interrupted_prompt",
                        "Bash" => "interrupted_bash",
                        _ => unreachable!(),
                    };
                    print_restore_trace(case, &trace);
                }
            }
            assert!(state.shutdown());
        }
    }

    #[test]
    fn restore_model_pi_boundaries() {
        use crate::snapshots::checkpoints_path_for_project;
        use crate::snapshots::tests::{
            observe_restore, print_restore_trace, with_checkpoint_write_blocked,
            RestoreObservation, TestEnv,
        };

        let script = r#"
const fs = require("node:fs");
const lines = require("node:readline").createInterface({ input: process.stdin });
const [scenario, checkpoints] = process.argv.slice(1);
let session = "Parent";
function observe(event) {
  const read = (name) => fs.readFileSync(name, "utf8").trim();
  const redo = JSON.parse(read(checkpoints)).lastRedo !== null;
  const state = [event, [read("a.txt"), read("z.txt")], read("sibling.txt"), session, redo];
  fs.appendFileSync("../pi-restore-trace.jsonl", JSON.stringify(state) + "\n");
}
lines.on("line", (line) => {
  const input = JSON.parse(line);
  const reply = { type: "response", id: input.id, command: input.type, success: true };
  switch (input.type) {
    case "get_state":
      reply.data = { id: session, name: session };
      break;
    case "get_messages":
      reply.data = { messages: [] };
      break;
    case "get_fork_messages":
      reply.data = { messages: [
        { entryId: "first", role: "user", preview: "First" },
        { entryId: "second", role: "user", preview: "Second" },
      ] };
      break;
    case "fork":
      observe("PiFork");
      if (scenario === "compensation_stale") {
        fs.writeFileSync("a.txt", "Edited\n");
        observe("EditedPath");
      }
      if (scenario === "fallback" || scenario.startsWith("compensation")) {
        reply.success = false;
        reply.error = "Test Pi rejected fork";
        if (scenario !== "fallback") observe("PiRejected");
      } else {
        session = "Child";
        observe("PiAccepted");
        reply.data = { id: session, name: session, messages: [] };
      }
      break;
    case "new_session":
      observe("PiNewSession");
      session = "Child";
      observe("PiAccepted");
      reply.data = { id: session, name: session };
      break;
  }
  console.log(JSON.stringify(reply));
});
"#;

        for scenario in [
            "fallback",
            "compensation",
            "compensation_stale",
            "save_failure",
            "clear_failure",
        ] {
            let env = TestEnv::new(scenario, true);
            env.write("a.txt", "Checkpoint\n");
            env.write("z.txt", "Checkpoint\n");
            env.write("sibling.txt", "Before\n");
            let target = env.capture();
            let entry = if scenario == "fallback" {
                "first"
            } else {
                "second"
            };
            record_turn_checkpoint(
                &env.project,
                "Parent".into(),
                entry.into(),
                None,
                String::new(),
                target.clone(),
            )
            .unwrap();
            env.write("a.txt", "Before\n");
            env.write("z.txt", "Before\n");
            let before = env.capture();

            let mut config = PiSessionConfig::default_pi(env.project.clone());
            config.program = "node".into();
            config.args = vec![
                "-e".into(),
                script.into(),
                scenario.into(),
                checkpoints_path_for_project(&env.project)
                    .to_string_lossy()
                    .into_owned(),
            ];
            let state = PiAppState::with_config(
                env.project.clone(),
                env.root.join("providers.json"),
                config,
            );
            let sink: EventSink = Arc::new(|_| {});
            let boot = state.bootstrap_with_sink(Arc::clone(&sink)).unwrap();
            assert_eq!(boot.active_session_id, "Parent");
            let revert =
                || state.revert_turn_with_sink(Arc::clone(&sink), entry.into(), true, None, None);
            let result = if scenario == "save_failure" {
                with_checkpoint_write_blocked(&env.project, revert)
            } else {
                revert()
            };
            let mut trace: Vec<RestoreObservation> =
                fs::read_to_string(env.root.join("pi-restore-trace.jsonl"))
                    .unwrap()
                    .lines()
                    .map(|line| serde_json::from_str(line).unwrap())
                    .collect();
            let active_session = || {
                state
                    .inner
                    .active_session_id
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap()
            };
            let mut observe =
                |event| trace.push(observe_restore(&env.project, event, &active_session()));

            if scenario.starts_with("compensation") {
                let err = result.unwrap_err();
                assert!(err.contains("Test Pi rejected fork"), "{err}");
                let stale = scenario == "compensation_stale";
                assert_eq!(err.contains("stale redo"), stale, "{err}");
                let a_expected = if stale { "Edited\n" } else { "Before\n" };
                assert_eq!(
                    fs::read_to_string(env.project.join("a.txt")).unwrap(),
                    a_expected
                );
                assert_eq!(
                    fs::read_to_string(env.project.join("z.txt")).unwrap(),
                    if stale { "Checkpoint\n" } else { "Before\n" }
                );
                assert!(load_checkpoint_store(&env.project)
                    .unwrap()
                    .last_redo
                    .is_none());
                observe(if stale {
                    "CompensationStale"
                } else {
                    "Compensated"
                });
            } else {
                let reverted = result.unwrap();
                assert_eq!(reverted.session.id, "Child");
                assert!(reverted.code_reverted);
                assert_eq!(reverted.reverted_files, ["a.txt", "z.txt"]);
                assert_eq!(env.capture(), target);
                if scenario == "save_failure" {
                    assert!(!reverted.can_redo);
                    assert!(reverted
                        .code_revert_note
                        .unwrap()
                        .contains("failed to write temp checkpoints file"));
                    assert!(load_checkpoint_store(&env.project)
                        .unwrap()
                        .last_redo
                        .is_none());
                    observe("RedoSaveFailed");
                } else {
                    assert!(reverted.can_redo);
                    let persisted = load_checkpoint_store(&env.project)
                        .unwrap()
                        .last_redo
                        .unwrap();
                    assert_eq!(persisted.session_id.as_deref(), Some("Child"));
                    assert_eq!(persisted.target_tree_oid.as_deref(), Some(target.as_str()));
                    assert_eq!(persisted.redo_tree_oid, before);
                    assert_eq!(persisted.files, ["a.txt", "z.txt"]);
                    observe("RedoSaved");
                    if scenario == "clear_failure" {
                        let err = redo_last_revert(&env.project, Some("Parent")).unwrap_err();
                        assert!(
                            err.contains("active session does not match revert owner"),
                            "{err}"
                        );
                        observe("RedoWrongOwner");
                        env.write("sibling.txt", "Edited\n");
                        observe("EditedSibling");
                        let err = with_checkpoint_write_blocked(&env.project, || {
                            state.redo_revert_with_sink()
                        })
                        .unwrap_err();
                        assert!(
                            err.contains("failed to write temp checkpoints file"),
                            "{err}"
                        );
                        assert_eq!(
                            load_checkpoint_store(&env.project)
                                .unwrap()
                                .last_redo
                                .as_ref(),
                            Some(&persisted)
                        );
                        observe("RedoClearFailed");
                        assert!(state
                            .redo_revert_with_sink()
                            .unwrap_err()
                            .contains("stale redo"));
                        observe("RedoStale");
                    } else {
                        assert_eq!(
                            state.redo_revert_with_sink().unwrap().restored_files,
                            ["a.txt", "z.txt"]
                        );
                        assert_eq!(env.capture(), before);
                        assert!(load_checkpoint_store(&env.project)
                            .unwrap()
                            .last_redo
                            .is_none());
                        observe("RedoCleared");
                        assert!(state
                            .redo_revert_with_sink()
                            .unwrap_err()
                            .contains("No revert operation"));
                        observe("RedoUnavailable");
                    }
                }
            }
            state.shutdown();
            print_restore_trace(scenario, &trace);
        }
    }

    #[test]
    fn failed_same_project_switch_preserves_the_original_pi_child() {
        let root = unique_temp_dir("same-project-switch");
        let history = root.join(".pi").join("sessions");
        fs::create_dir_all(&history).unwrap();
        fs::write(
            history.join("saved.jsonl"),
            serde_json::json!({
                "type": "session", "id": "saved", "cwd": &root,
            })
            .to_string(),
        )
        .unwrap();
        let script = r#"
const lines = require("node:readline").createInterface({ input: process.stdin });
let active = "original";
lines.on("line", (line) => {
  const req = JSON.parse(line);
  let data;
  if (req.type === "switch_session") active = "unexpected";
  if (req.type === "get_state") data = { sessionId: active };
  if (req.type === "get_messages") data = { messages: [{ role: "user", content: active }] };
  console.log(JSON.stringify({ type: "response", id: req.id, command: req.type, success: true, data }));
});
"#;
        let state = PiAppState::with_config(
            root.clone(),
            root.join("providers.json"),
            node_config(root.clone(), script),
        );
        let sink = noop_sink();
        let previous = state.bootstrap_with_sink(Arc::clone(&sink)).unwrap();
        let result = state.switch_session_with_sink(
            Arc::clone(&sink),
            previous.active_project_id,
            "saved".into(),
        );
        assert_eq!(result.unwrap_err(), "Pi did not open the selected chat.");
        let active = state.bootstrap_with_sink(sink).unwrap();
        assert_eq!(active.active_session_id, "original");
        assert_eq!(active.messages[0].content, "original");
        assert!(state.shutdown());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn fork_clone_and_revert_reject_unconfirmed_replacement_and_missing_transcript() {
        let root = unique_temp_dir("unconfirmed-replacement");
        let script = r#"
const lines = require("node:readline").createInterface({ input: process.stdin });
let branch;
lines.on("line", (line) => {
  const req = JSON.parse(line);
  let data;
  if (req.type === "fork" || req.type === "clone") {
    branch = req.type;
    if (branch === "fork") data = { id: "unconfirmed" };
  }
  if (req.type === "get_state" && branch !== "fork") data = { sessionId: branch ?? "original" };
  if (req.type === "get_messages") data = branch ? {} : { messages: [] };
  if (req.type === "get_fork_messages") data = { messages: [{ entryId: "first", role: "user", text: "Original" }] };
  console.log(JSON.stringify({ type: "response", id: req.id, command: req.type, success: true, data }));
});
"#;
        let state = PiAppState::with_config(
            root.clone(),
            root.join("providers.json"),
            node_config(root.clone(), script),
        );
        let sink = noop_sink();
        assert_eq!(
            state
                .fork_with_sink(Arc::clone(&sink), "first".into())
                .unwrap_err(),
            "Pi did not return its active session."
        );
        assert!(state.shutdown());
        assert_eq!(
            state.clone_with_sink(Arc::clone(&sink), None).unwrap_err(),
            "Pi did not return its active transcript."
        );
        assert!(state.shutdown());
        assert_eq!(
            state
                .revert_turn_with_sink(sink, "first".into(), false, None, None)
                .unwrap_err(),
            "Pi did not return its active session."
        );
        assert!(state.shutdown());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn restarted_pi_cannot_revert_or_redo_using_the_previous_session_identity() {
        use crate::snapshots::tests::TestEnv;

        let env = TestEnv::new("restarted-restore-owner", true);
        env.write("a.txt", "Before\n");
        let before = env.capture();
        env.write("a.txt", "Checkpoint\n");
        let target = env.capture();
        save_last_redo(
            &env.project,
            before,
            vec!["a.txt".into()],
            target,
            "previous",
        )
        .unwrap();
        fs::write(env.root.join("pi-session"), "previous").unwrap();

        let script = r#"
const fs = require("node:fs");
const lines = require("node:readline").createInterface({ input: process.stdin });
const sessionId = fs.readFileSync("../pi-session", "utf8");
lines.on("line", line => {
  const req = JSON.parse(line);
  let data;
  if (req.type === "get_state") data = { sessionId };
  if (req.type === "get_messages") data = { messages: [] };
  if (req.type === "fork" || req.type === "new_session") fs.writeFileSync("../unexpected", req.type);
  console.log(JSON.stringify({ type: "response", id: req.id, command: req.type, success: true, data }));
});
"#;
        let state = PiAppState::with_config(
            env.project.clone(),
            env.root.join("providers.json"),
            node_config(env.project.clone(), script),
        );
        let sink = noop_sink();
        let confirmed = state.bootstrap_with_sink(Arc::clone(&sink)).unwrap();
        assert_eq!(confirmed.active_session_id, "previous");
        state.stream().confirmed = Some(confirmed);
        assert!(state.shutdown());
        fs::write(env.root.join("pi-session"), "replacement").unwrap();
        state
            .ensure_supervisor_with_sink(Arc::clone(&sink))
            .unwrap();

        let redo = state.redo_revert_with_sink().unwrap_err();
        assert!(redo.contains("Pi changed sessions"), "{redo}");
        assert_eq!(
            fs::read_to_string(env.project.join("a.txt")).unwrap(),
            "Checkpoint\n"
        );
        let revert = state
            .revert_turn_with_sink(sink, "turn".into(), true, None, None)
            .unwrap_err();
        assert!(revert.contains("Pi changed sessions"), "{revert}");
        assert!(!env.root.join("unexpected").exists());
        assert_eq!(
            fs::read_to_string(env.project.join("a.txt")).unwrap(),
            "Checkpoint\n"
        );
        assert!(load_checkpoint_store(&env.project)
            .unwrap()
            .last_redo
            .is_some());
        assert!(state.shutdown());
    }

    #[test]
    fn workspace_stream_routes_early_dialog_and_fences_bash_after_promotion() {
        let root = unique_temp_dir("workspace-stream");
        let alpha = root.join("alpha");
        let beta = root.join("beta");
        fs::create_dir(&alpha).unwrap();
        fs::create_dir(&beta).unwrap();
        let script = r#"
const fs = require("node:fs");
const { basename } = require("node:path");
const lines = require("node:readline").createInterface({ input: process.stdin });
const project = basename(process.cwd());
let active = project;
let pending;
let pendingBash;
let transcripts = 0;
const transcript = () => ({ messages: [{ role: "user", content: active }] });
const confirm = (id, title) => console.log(JSON.stringify({ type: "extension_ui_request", id, method: "confirm", title }));
function reply(input, data) {
  console.log(JSON.stringify({ type: "response", id: input.id, command: input.type, success: true, data }));
}
lines.on("line", (line) => {
  const input = JSON.parse(line);
  switch (input.type) {
    case "get_state": return reply(input, { sessionId: active });
    case "get_messages":
      if (active.endsWith("-new") && ++transcripts === 2) {
        pending = input;
        return confirm("promoted", "Finish " + project + "?");
      }
      return reply(input, transcript());
    case "new_session":
      if (input.parentSession === "cancel") return reply(input, { cancelled: true });
      pending = input;
      return confirm("approval", "Open " + project + "?");
    case "extension_ui_response":
      if (input.id === "promoted") {
        fs.writeFileSync("promoted.json", line);
        confirm("expires", "Close at promotion");
        return reply(pending, transcript());
      }
      if (input.id === "expires") return fs.writeFileSync("cancelled.json", line);
      fs.writeFileSync("answer.json", line);
      active = project + "-new";
      reply(pending, {});
      return console.log(JSON.stringify({ type: "extension_ui_request", id: "after",
        method: "setTitle", title: "Ready " + project }));
    case "bash":
      fs.appendFileSync("bash.txt", input.command + ":" + input.excludeFromContext + "\n");
      if (input.command === "held") {
        pendingBash = input;
        return console.log(JSON.stringify({ type: "extension_ui_request", id: "bash-held",
          method: "setTitle", title: "Bash is held" }));
      }
      return reply(input, { output: project, exitCode: 0 });
    case "abort_bash":
      reply(pendingBash, { output: project, exitCode: 0 });
      return reply(input);
    default: return reply(input);
  }
});
"#;
        let state = PiAppState::with_config(
            alpha.clone(),
            root.join("providers.json"),
            node_config(alpha.clone(), script),
        );
        state
            .update_projects(|registry| {
                registry.add_project(&beta)?;
                registry.set_active_project(&alpha)?;
                Ok(false)
            })
            .unwrap();
        let beta_id = project_from_path(&beta).id;
        let (tx, rx) = mpsc::channel();
        state.stream().emit = Some(Arc::new(move |event| {
            let _ = tx.send(event);
        }));
        connect_workspace(&state).unwrap();
        let take = || rx.recv_timeout(Duration::from_secs(8)).unwrap();
        assert_eq!(take()["payload"]["phase"], "switching");
        let connected = take();
        assert_eq!(connected["generation"], "1");
        assert_eq!(connected["payload"]["data"]["activeSessionId"], "alpha");

        let cancelled = state
            .workspace_switch(
                1,
                |sink| {
                    state.new_session_with_sink(sink, Some(beta_id.clone()), Some("cancel".into()))
                },
                |result| result.as_ref().map(|_| None),
            )
            .unwrap();
        assert!(cancelled.is_none());
        assert_eq!(take()["payload"]["phase"], "switching");
        let recovered = take();
        assert_eq!(recovered["generation"], "1");
        assert_eq!(recovered["payload"]["data"]["activeSessionId"], "alpha");

        let alpha_child = state.live_supervisor().unwrap();
        let worker_state = state.clone();
        let bash = std::thread::spawn(move || worker_state.workspace_bash(1, "held".into(), false));
        assert_eq!(take()["kind"], "bash_started");
        assert_eq!(take()["payload"]["title"], "Bash is held");

        let worker_state = state.clone();
        let switching = std::thread::spawn(move || {
            worker_state.workspace_switch(
                1,
                |sink| worker_state.new_session_with_sink(sink, Some(beta_id), None),
                |result| result.as_ref().map(|_| None),
            )
        });
        assert_eq!(take()["payload"]["phase"], "switching");
        let early = take();
        assert_eq!(early["generation"], "1");
        assert_eq!(early["payload"]["title"], "Open beta?");
        let dialog = early["payload"]["id"].as_str().unwrap().to_string();
        state
            .answer_workspace_dialog(1, dialog.clone(), ExtensionUiAnswer::Confirmed(true))
            .unwrap();
        let promoted = take();
        assert_eq!(promoted["generation"], "1");
        assert_eq!(promoted["attempt"], early["attempt"]);
        assert_eq!(promoted["payload"]["title"], "Finish beta?");
        let promoted_id = promoted["payload"]["id"].as_str().unwrap().to_string();
        state
            .answer_workspace_dialog(1, promoted_id, ExtensionUiAnswer::Confirmed(true))
            .unwrap();
        let expires = take();
        assert_eq!(expires["payload"]["title"], "Close at promotion");
        let next = take();
        assert_eq!(next["generation"], "2");
        assert_eq!(next["payload"]["data"]["activeSessionId"], "beta-new");
        let effect = take();
        assert_eq!(effect["generation"], "2");
        assert_eq!(effect["payload"]["title"], "Ready beta");
        switching.join().unwrap().unwrap();
        assert!(state
            .answer_workspace_dialog(2, dialog, ExtensionUiAnswer::Cancelled)
            .is_err());
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &fs::read_to_string(beta.join("answer.json")).unwrap()
            )
            .unwrap()["confirmed"],
            true
        );
        assert!(!alpha.join("answer.json").exists());

        alpha_child.rpc(PiRpcCommand::AbortBash).unwrap();
        bash.join().unwrap().unwrap();
        assert_eq!(
            fs::read_to_string(alpha.join("bash.txt")).unwrap(),
            "held:false\n"
        );
        assert_eq!(
            state.workspace_bash(1, "stale".into(), false).unwrap_err(),
            "StaleGeneration"
        );
        state.workspace_bash(2, "current".into(), true).unwrap();
        let events: Vec<_> = rx
            .try_iter()
            .filter(|event| {
                event["kind"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("bash_"))
            })
            .collect();
        assert_eq!(events.len(), 2, "{events:?}");
        assert_eq!(events[0]["kind"], "bash_started");
        assert_eq!(events[0]["generation"], "2");
        assert_eq!(events[1]["kind"], "bash_finished");
        assert_eq!(events[1]["generation"], "2");
        assert_eq!(events[1]["payload"]["command"], "current");
        assert_eq!(events[1]["payload"]["response"]["output"], "beta");
        assert_eq!(
            fs::read_to_string(beta.join("bash.txt")).unwrap(),
            "current:true\n"
        );
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(
                &fs::read_to_string(beta.join("cancelled.json")).unwrap()
            )
            .unwrap()["cancelled"],
            true
        );
        assert!(beta.join("promoted.json").is_file());
        assert!(state.shutdown());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn session_wire_replies_commit_only_confirmed_workspace_and_prompt_target() {
        let root = unique_temp_dir("session-wire");
        let alpha = root.join("alpha");
        let beta = root.join("beta");
        fs::create_dir(&alpha).unwrap();
        fs::create_dir(&beta).unwrap();
        let histories = beta.join(".pi").join("sessions");
        fs::create_dir_all(&histories).unwrap();
        for id in ["saved", "cancel"] {
            fs::write(
                histories.join(format!("{id}.jsonl")),
                serde_json::json!({
                    "type": "session", "id": id, "cwd": &beta
                })
                .to_string(),
            )
            .unwrap();
        }
        let script = r#"
const { basename } = require("node:path");
const fs = require("node:fs");
const lines = require("node:readline").createInterface({ input: process.stdin });
const project = basename(process.cwd());
let session = "initial-" + project;
let serial = 0;
let name = session;
let file;
lines.on("line", (line) => {
  const input = JSON.parse(line);
  let data;
  switch (input.type) {
    case "get_state":
      data = { sessionId: session, sessionName: name, sessionFile: file ?? project + "/" + session + ".jsonl" };
      break;
    case "get_messages":
      data = { messages: [{ role: "user", content: project + ":" + session }] };
      break;
    case "switch_session":
      const selected = basename(input.sessionPath, ".jsonl");
      data = { cancelled: selected === "cancel" };
      if (!data.cancelled) {
        session = selected;
        file = input.sessionPath;
        name = fs.readFileSync(file, "utf8").trim().split("\n")
          .map((line) => JSON.parse(line)).at(-1).name ?? session;
      }
      break;
    case "new_session":
      data = { cancelled: input.parentSession === "cancel" };
      if (!data.cancelled) {
        session = "new-" + project + "-" + (++serial);
        name = session;
        file = undefined;
      }
      break;
    case "set_session_name":
      name = input.name;
      if (file) fs.appendFileSync(file, "\n" + JSON.stringify({ type: "session_info", name }) + "\n");
      break;
    case "prompt":
      if (input.message !== project + ":" + session) {
        console.log(JSON.stringify({ type: "response", id: input.id, command: input.type,
          success: false, error: "misrouted prompt" }));
        return;
      }
  }
  console.log(JSON.stringify({ type: "response", id: input.id, command: input.type,
    success: true, data }));
});
"#;
        let state = PiAppState::with_config(
            alpha.clone(),
            root.join("providers.json"),
            node_config(alpha.clone(), script),
        );
        let sink = noop_sink();
        let added = state
            .add_project_with_sink(Arc::clone(&sink), beta.to_string_lossy().into_owned())
            .unwrap();
        let beta_id = added.active_project_id;
        let initial = state
            .switch_project_with_sink(Arc::clone(&sink), alpha.to_string_lossy().into_owned())
            .unwrap();
        let alpha_id = initial.active_project_id;
        let initial_id = initial.active_session_id;

        let cancelled = state
            .switch_session_with_sink(Arc::clone(&sink), beta_id.clone(), "cancel".to_string())
            .unwrap();
        assert!(cancelled.is_none());
        assert_eq!(
            state.project_path(),
            crate::projects::normalize_project_path(&alpha)
        );
        assert_eq!(
            state
                .bootstrap_with_sink(Arc::clone(&sink))
                .unwrap()
                .active_session_id,
            initial_id
        );

        let renamed = state
            .set_session_name_with_sink(
                Arc::clone(&sink),
                beta_id.clone(),
                "saved".to_string(),
                "Saved title".to_string(),
            )
            .unwrap();
        assert_eq!(renamed.name, "Saved title");
        let still_active = state.bootstrap_with_sink(Arc::clone(&sink)).unwrap();
        assert_eq!(still_active.active_project_id, alpha_id);
        assert_eq!(still_active.active_session_id, initial_id);
        assert!(state
            .set_session_name_with_sink(
                Arc::clone(&sink),
                beta_id.clone(),
                "cancel".to_string(),
                "Wrong title".to_string(),
            )
            .is_err());

        let selected = state
            .switch_session_with_sink(Arc::clone(&sink), beta_id.clone(), "saved".to_string())
            .unwrap()
            .unwrap();
        assert_eq!(selected.session.id, "saved");
        assert_eq!(selected.session.name, "Saved title");
        assert_eq!(selected.session.project_id, beta_id);
        assert_eq!(selected.messages[0].content, "beta:saved");
        assert_eq!(
            state.project_path(),
            crate::projects::normalize_project_path(&beta)
        );
        assert_eq!(
            ProjectRegistry::load(&root.join("projects.json"))
                .unwrap()
                .active_project()
                .unwrap()
                .id,
            beta_id
        );
        assert!(state
            .prompt_with_sink(
                Arc::clone(&sink),
                "beta:saved".to_string(),
                vec![],
                alpha_id,
                initial_id,
            )
            .is_err());

        let deletion =
            state.delete_session_with_sink(Arc::clone(&sink), selected.session.id.clone());
        assert_eq!(
            deletion.unwrap_err(),
            "Pi cancelled leaving the active chat."
        );
        assert!(histories.join("saved.jsonl").exists());

        let cancelled = state
            .new_session_with_sink(
                Arc::clone(&sink),
                Some(beta_id.clone()),
                Some("cancel".to_string()),
            )
            .unwrap();
        assert!(cancelled.is_none());
        assert_eq!(
            state
                .bootstrap_with_sink(Arc::clone(&sink))
                .unwrap()
                .active_session_id,
            selected.session.id
        );
        fs::remove_file(histories.join("cancel.jsonl")).unwrap();
        let replacement = state
            .delete_session_with_sink(Arc::clone(&sink), selected.session.id)
            .unwrap();
        assert_eq!(replacement.active_session_id, "new-beta-1");
        assert!(!histories.join("saved.jsonl").exists());

        let mut last = replacement.sessions[0].clone();
        for expected in ["new-beta-2", "new-beta-3"] {
            let result = state
                .new_session_with_sink(Arc::clone(&sink), Some(beta_id.clone()), None)
                .unwrap()
                .unwrap();
            assert_eq!(result.session.id, expected);
            assert_ne!(result.session.path, last.path);
            last = result.session;
        }
        state
            .prompt_with_sink(
                Arc::clone(&sink),
                "beta:new-beta-3".to_string(),
                vec![],
                beta_id,
                last.id,
            )
            .unwrap();
        state.shutdown();
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn builds_launch_env_and_default_pi_config_with_extension_and_secrets() {
        let mut store = ProviderStore::default();
        store
            .upsert(provider_input(
                "anthropic-main",
                "Anthropic",
                "anthropic-messages",
                "https://api.anthropic.com/v1",
                &["claude-sonnet-5-5"],
                Some("sk-secret-token"),
            ))
            .unwrap();

        let env_pairs = build_pi_launch_env(&store, Some(Path::new("/usr/local/bin/verity")));
        assert!(env_pairs
            .iter()
            .any(|(k, v)| k == "VERITY_DESKTOP_PROVIDERS" && !v.contains("sk-secret-token")));
        assert!(env_pairs.contains(&(
            "VERITY_DESKTOP_KEY_ANTHROPIC_MAIN".to_string(),
            "sk-secret-token".to_string()
        )));
        assert!(env_pairs.contains(&(
            "VERITY_MCP_BIN".to_string(),
            "/usr/local/bin/verity".to_string()
        )));
        assert!(env_pairs.contains(&("VERITY_MCP_ARGS".to_string(), "mcp".to_string())));

        let ext = PathBuf::from("/Users/alice/.verity/extensions/verity-providers.js");
        let with_ext = build_default_pi_config(PathBuf::from("/tmp/repo"), Some(&ext));
        assert!(!with_ext.no_session);
        assert_eq!(
            with_ext.args,
            vec![
                "--mode",
                "rpc",
                "--extension",
                "/Users/alice/.verity/extensions/verity-providers.js",
            ]
        );
        let without_ext = build_default_pi_config(PathBuf::from("/tmp/repo"), None);
        assert!(!without_ext.no_session);
        assert_eq!(without_ext.args, vec!["--mode", "rpc"]);
    }

    #[test]
    fn cli_resolver_honors_overrides_sibling_and_path_precedence() {
        let root = env::temp_dir();
        let explicit = root.join("custom-verity");
        let missing = root.join("missing-verity");
        let desktop = root.join("app").join("verity-desktop");
        let relative = Path::new("repo/verity");
        for (input, expected) in [
            (explicit.as_path(), Ok(Some(explicit.clone()))),
            (
                missing.as_path(),
                Err(VerityBinError::MissingOverride(missing.clone())),
            ),
            (
                relative,
                Err(VerityBinError::RelativeOverride(relative.to_path_buf())),
            ),
        ] {
            let result = resolve_verity_mcp_bin_from(
                Some(input.as_os_str()),
                Some(&desktop),
                [root.clone()],
                |path| path != missing,
            );
            assert_eq!(result, expected);
            if let Err(error) = result {
                assert!(error.to_string().contains(&input.display().to_string()));
            }
        }

        let name = if cfg!(windows) {
            "verity.exe"
        } else {
            "verity"
        };
        let sibling = desktop.parent().unwrap().join(name);
        let path_bin = root.join("bin").join(name);
        let paths = [
            PathBuf::new(),
            PathBuf::from("opened-repo"),
            root.join("bin"),
        ];
        for explicit in [None, Some(std::ffi::OsStr::new("  "))] {
            assert_eq!(
                resolve_verity_mcp_bin_from(explicit, Some(&desktop), paths.clone(), |_| true),
                Ok(Some(sibling.clone()))
            );
            assert_eq!(
                resolve_verity_mcp_bin_from(explicit, Some(&desktop), paths.clone(), |path| path
                    == path_bin),
                Ok(Some(path_bin.clone()))
            );
            assert_eq!(
                resolve_verity_mcp_bin_from(explicit, None, paths.clone(), |path| !path
                    .is_absolute()),
                Ok(None)
            );
        }

        let real_root = unique_temp_dir("cli-sibling");
        let real_sibling = real_root.join(name);
        fs::write(&real_sibling, b"sidecar fixture").unwrap();
        assert_eq!(
            resolve_verity_mcp_bin_from(
                None,
                Some(&real_root.join("verity-desktop")),
                [],
                Path::is_file
            ),
            Ok(Some(real_sibling))
        );
        fs::remove_dir_all(real_root).unwrap();
    }

    #[test]
    fn parses_all_ipc_response_payloads_to_frontend_shapes() {
        let msgs_val = parse_json(
            r#"{"messages":[{"id":"m1","role":"user","content":"hello","timestamp":"10:00"},{"id":"m2","role":"assistant","content":[{"text":"world"}],"timestamp":1700000000000,"toolCalls":[{"id":"tc1","name":"read","status":"done"}]}]}"#,
        )
        .unwrap();
        let msgs = parse_chat_messages(&msgs_val);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[0].content, "hello");
        assert_eq!(msgs[1].content, "world");
        assert_eq!(msgs[1].timestamp, "1700000000000");
        assert_eq!(msgs[1].tool_calls.as_ref().unwrap()[0].name, "read");

        let ordered_val = parse_json(
            r#"{"messages":[
                {"id":"u1","role":"user","content":"inspect"},
                {"id":"a1","role":"assistant","content":[
                    {"type":"thinking","thinking":"plan first"},
                    {"type":"toolCall","id":"tc-1","name":"read","status":"running"},
                    {"type":"text","text":"middle note"},
                    {"type":"tool_use","id":"tc-2","name":"bash","status":"running"}
                ]},
                {"id":"tr1","role":"toolResult","toolCallId":"tc-1","content":[{"type":"text","text":"file body\nline 2"}],"isError":false},
                {"id":"tr2","role":"tool_result","tool_call_id":"tc-2","content":"boom","is_error":true},
                {"id":"tr3","role":"tool","toolCallId":"tc-orphan","content":"ignored"}
            ]}"#,
        )
        .unwrap();
        let ordered = parse_chat_messages(&ordered_val);
        assert_eq!(
            ordered.len(),
            2,
            "toolResult rows must never become chat messages"
        );
        assert_eq!(ordered[1].thinking.as_deref(), Some("plan first"));
        assert_eq!(ordered[1].content, "middle note");
        let tcs = ordered[1].tool_calls.as_ref().unwrap();
        assert_eq!(tcs.len(), 2);
        assert_eq!(tcs[0].status, "done");
        assert_eq!(tcs[0].partial_output.as_deref(), Some("file body\nline 2"));
        assert_eq!(tcs[0].detail.as_deref(), Some("file body"));
        assert_eq!(tcs[1].status, "error");
        assert_eq!(tcs[1].partial_output.as_deref(), Some("boom"));
        assert_eq!(tcs[1].detail.as_deref(), Some("boom"));
        let steps = ordered[1].steps.as_ref().unwrap();
        let step_kinds: Vec<String> = steps
            .iter()
            .map(|s| {
                serde_json::to_value(s).unwrap()["kind"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(
            step_kinds,
            vec!["thinking", "tool_call", "text", "tool_call"]
        );
        if let PiTurnStep::ToolCall { tool } = &steps[3] {
            assert_eq!(tool.status, "error");
            assert_eq!(tool.partial_output.as_deref(), Some("boom"));
        } else {
            panic!("expected fourth step to be tool_call");
        }

        let sess_val =
            parse_json(r#"{"id":"s1","sessionFile":"/tmp/s1.jsonl","updatedAt":1700000000}"#)
                .unwrap();
        let sess = parse_session_summary(&sess_val, "p1", "fb", "Fallback");
        assert_eq!(sess.path, "/tmp/s1.jsonl");
        assert_eq!(sess.updated_at, "1700000000");

        let tree_val = parse_json(
            r#"{"nodes":[{"id":"n1","parentId":null,"role":"user","preview":"start","timestamp":1700000001,"depth":0,"isActiveBranch":true}]}"#,
        )
        .unwrap();
        let tree = parse_history_tree(&tree_val);
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].parent_id, None);
        assert_eq!(tree[0].timestamp, "1700000001");
        assert!(tree[0].is_active_branch);

        let forks_val = parse_json(
            r#"{"messages":[{"entryId":"e1","role":"user","preview":"fork point","timestamp":1700000002}]}"#,
        )
        .unwrap();
        let forks = parse_fork_candidates(&forks_val);
        assert_eq!(forks.len(), 1);
        assert_eq!(forks[0].entry_id, "e1");
        assert_eq!(forks[0].timestamp, "1700000002");

        let models_val = parse_json(
            r#"{"models":[{"provider":"anthropic","modelId":"claude-sonnet-5-5","label":"Claude Sonnet 5.5"}]}"#,
        )
        .unwrap();
        let models = parse_models_list(&models_val);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].model_id, "claude-sonnet-5-5");

        let levels_val = parse_json(r#"{"levels":["off","medium","high","xhigh"]}"#).unwrap();
        assert_eq!(
            parse_thinking_levels(&levels_val),
            vec![
                ThinkingLevel::Off,
                ThinkingLevel::Medium,
                ThinkingLevel::High,
                ThinkingLevel::Xhigh
            ]
        );

        let cmds_val = parse_json(
            r#"{"commands":[{"trigger":"/","name":"compact","description":"Compact session"}]}"#,
        )
        .unwrap();
        let cmds = parse_commands_list(&cmds_val);
        assert_eq!(cmds.len(), 1);
        assert_eq!(cmds[0].insert_text, "/compact ");

        let meta_cmds_val = parse_json(
            r#"{"commands":[{"trigger":"/","name":"review","description":"Code review","source":"skill","location":"/home/user/.pi/skills/review/SKILL.md"},{"trigger":"/","name":"plan","description":"Plan task","source":"prompt","location":"/repo/.pi/prompts/plan.md"},{"trigger":"/","name":"deploy","description":"Deploy ext","source":"extension"}]}"#,
        )
        .unwrap();
        let meta_cmds = parse_commands_list(&meta_cmds_val);
        assert_eq!(meta_cmds.len(), 3);
        assert_eq!(meta_cmds[0].source.as_deref(), Some("skill"));
        assert_eq!(
            meta_cmds[0].location.as_deref(),
            Some("/home/user/.pi/skills/review/SKILL.md")
        );
        assert_eq!(meta_cmds[1].source.as_deref(), Some("prompt"));
        assert_eq!(
            meta_cmds[1].location.as_deref(),
            Some("/repo/.pi/prompts/plan.md")
        );
        assert_eq!(meta_cmds[2].source.as_deref(), Some("extension"));
        assert_eq!(meta_cmds[2].location, None);

        let nested_tree = parse_json(
            r#"{"tree":[{"entry":{"id":"e1","parentId":null,"type":"message","timestamp":"2026-11-24T10:00:00Z","message":{"role":"user","content":"Hello"}},"children":[{"entry":{"id":"e2","parentId":"e1","type":"message","timestamp":"2026-11-24T10:00:05Z","message":{"role":"assistant","content":[{"type":"text","text":"Hi there"}]}},"children":[]}]}]}"#,
        )
        .unwrap();
        let flat_nodes = parse_history_tree(&nested_tree);
        assert_eq!(flat_nodes.len(), 2);
        assert_eq!(flat_nodes[0].id, "e1");
        assert_eq!(flat_nodes[0].parent_id, None);
        assert_eq!(flat_nodes[0].role, "user");
        assert_eq!(flat_nodes[0].preview, "Hello");
        assert_eq!(flat_nodes[0].depth, 0);
        assert_eq!(flat_nodes[1].id, "e2");
        assert_eq!(flat_nodes[1].parent_id.as_deref(), Some("e1"));
        assert_eq!(flat_nodes[1].role, "assistant");
        assert_eq!(flat_nodes[1].preview, "Hi there");
        assert_eq!(flat_nodes[1].depth, 1);

        let export_val =
            parse_json(r#"{"path":"/tmp/export.html","html":"<html>ok</html>"}"#).unwrap();
        let exported = parse_export_html(&export_val, None, None);
        assert_eq!(exported.path, "/tmp/export.html");
        assert_eq!(exported.html, "<html>ok</html>");
    }

    #[test]
    fn parse_export_html_restricts_disk_reads_to_regular_html_in_allowed_roots() {
        let dir = unique_temp_dir("export-html-guard");
        let valid_html = dir.join("session.html");
        let valid_htm = dir.join("session.HTM");
        let non_html = dir.join("secret.txt");
        fs::write(&valid_html, "<html>temp-ok</html>").unwrap();
        fs::write(&valid_htm, "<html>htm-ok</html>").unwrap();
        fs::write(&non_html, "not-html-secret").unwrap();

        let eval = |raw_path: &str| {
            let val = parse_json(&format!(
                r#"{{"path":{}}}"#,
                serde_json::to_string(raw_path).unwrap()
            ))
            .unwrap();
            parse_export_html(&val, None, Some(&dir))
        };

        assert_eq!(
            eval(&valid_html.to_string_lossy()).html,
            "<html>temp-ok</html>"
        );
        assert_eq!(
            eval(&valid_htm.to_string_lossy()).html,
            "<html>htm-ok</html>"
        );

        let from_relative = eval("  session.html  ");
        assert_eq!(from_relative.path, valid_html.to_string_lossy().as_ref());
        assert_eq!(from_relative.html, "<html>temp-ok</html>");

        let outside_html = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ui/index.html");
        assert!(outside_html.is_file());
        for rejected in [
            "/etc/passwd".to_string(),
            non_html.to_string_lossy().into_owned(),
            outside_html.to_string_lossy().into_owned(),
        ] {
            assert!(
                eval(&rejected).html.is_empty(),
                "expected rejection for {rejected}"
            );
        }

        #[cfg(unix)]
        {
            let link_path = dir.join("link.html");
            std::os::unix::fs::symlink(&valid_html, &link_path).unwrap();
            assert!(eval(&link_path.to_string_lossy()).html.is_empty());
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delegation_selection_rejects_stale_settings_and_only_supplies_selected_provider() {
        let dir = unique_temp_dir("delegation-selection");
        let store_path = dir.join("providers.json");
        let mut store = ProviderStore::default();
        for id in ["selected", "unrelated"] {
            store
                .upsert(ProviderProfileInput {
                    id: id.into(),
                    name: id.into(),
                    api: "openai-completions".into(),
                    base_url: "http://127.0.0.1:8000/v1".into(),
                    sign_in_url: None,
                    models: vec!["fixture-model".into()],
                    model_overrides: Some(
                        serde_json::from_value(serde_json::json!({
                            "fixture-model": {"context_window": 1000000, "max_tokens": 65536}
                        }))
                        .unwrap(),
                    ),
                    api_key: Some(format!("fixture-{id}-key")),
                })
                .unwrap();
        }
        store.save_atomic(&store_path).unwrap();
        let state =
            PiAppState::with_config(dir.clone(), store_path, missing_pi_config(dir.clone()));
        let expected = verity_core::delegation::Execution {
            provider: "selected".into(),
            model: "fixture-model".into(),
            thinking: Some("high".into()),
            timeout_secs: 10,
            max_tool_calls: 3,
        };
        assert!(state.delegation_selection(&expected).is_err());
        {
            let mut prefs = state.inner.preferences.lock().unwrap();
            prefs.selected_model = Some(ModelOption {
                provider: expected.provider.clone(),
                model_id: expected.model.clone(),
                label: "Fixture".into(),
            });
            prefs.thinking_level = ThinkingLevel::High;
        }
        let env = state.delegation_selection(&expected).unwrap();
        let metadata = &env
            .iter()
            .find(|(key, _)| key == "VERITY_DESKTOP_PROVIDERS")
            .unwrap()
            .1;
        assert!(metadata.contains("selected"));
        assert!(!metadata.contains("unrelated"));
        assert!(!metadata.contains("fixture-selected-key"));
        let profiles: serde_json::Value = serde_json::from_str(metadata).unwrap();
        assert_eq!(
            profiles[0]["model_overrides"]["fixture-model"]["context_window"],
            1000000
        );
        assert_eq!(
            profiles[0]["model_overrides"]["fixture-model"]["max_tokens"],
            65536
        );
        assert!(env.iter().any(|(_, value)| value == "fixture-selected-key"));
        assert!(!env
            .iter()
            .any(|(_, value)| value == "fixture-unrelated-key"));
        for stale in [
            verity_core::delegation::Execution {
                provider: "unrelated".into(),
                ..expected.clone()
            },
            verity_core::delegation::Execution {
                model: "different".into(),
                ..expected.clone()
            },
            verity_core::delegation::Execution {
                thinking: Some("low".into()),
                ..expected.clone()
            },
        ] {
            assert!(state.delegation_selection(&stale).is_err());
        }
        assert!(!state.has_live_supervisor());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn abort_without_live_supervisor_does_not_spawn_and_emits_agent_settled() {
        let dir = unique_temp_dir("abort-no-spawn");
        let store_path = dir.join("providers.json");
        let state =
            PiAppState::with_config(dir.clone(), store_path, missing_pi_config(dir.clone()));

        let events: Arc<Mutex<Vec<PiUiEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let events_clone = Arc::clone(&events);
        let sink: EventSink = Arc::new(move |ev| {
            events_clone.lock().unwrap().push(ev);
        });

        state.abort_on_supervisor(None, Arc::clone(&sink)).unwrap();
        state
            .abort_retry_on_supervisor(None, Arc::clone(&sink))
            .unwrap();
        assert!(!state.has_live_supervisor());
        assert_eq!(
            events
                .lock()
                .unwrap()
                .iter()
                .filter(|e| matches!(e, PiUiEvent::AgentSettled { .. }))
                .count(),
            2
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn degraded_mode_bootstraps_and_persists_model_and_thinking_without_pi_cli() {
        let empty_dir = unique_temp_dir("degraded-empty");
        let empty_state = PiAppState::with_config(
            empty_dir.clone(),
            empty_dir.join("providers.json"),
            missing_pi_config(empty_dir.clone()),
        );
        let sink: EventSink = Arc::new(|_| {});
        let boot = empty_state.bootstrap_with_sink(Arc::clone(&sink)).unwrap();
        assert!(!empty_state.has_live_supervisor());
        assert!(boot.models.len() >= 4);
        assert_ne!(boot.selected_model.provider, "default");
        assert_ne!(boot.selected_model.model_id, "default");
        assert!(boot
            .models
            .iter()
            .any(|m| m.provider == "anthropic" && m.model_id == "claude-sonnet-5-5"));
        assert!(boot
            .models
            .iter()
            .any(|m| m.provider == "openai" && m.model_id == "gpt-6.1-sol"));

        assert_eq!(
            empty_state
                .set_thinking_level_on_supervisor(None, Arc::clone(&sink), ThinkingLevel::High)
                .unwrap(),
            ThinkingLevel::High
        );
        let updated_model = empty_state
            .set_model_on_supervisor(
                None,
                Arc::clone(&sink),
                "openai".to_string(),
                "gpt-6.1-sol".to_string(),
            )
            .unwrap();
        assert_eq!(updated_model.provider, "openai");
        assert_eq!(updated_model.model_id, "gpt-6.1-sol");

        let reloaded = empty_state.bootstrap_with_sink(Arc::clone(&sink)).unwrap();
        assert_eq!(reloaded.thinking_level, ThinkingLevel::High);
        assert_eq!(reloaded.selected_model.provider, "openai");
        assert_eq!(reloaded.selected_model.model_id, "gpt-6.1-sol");
        empty_state.shutdown();
        let _ = fs::remove_dir_all(&empty_dir);

        let dir = unique_temp_dir("degraded-provider");
        let store_path = dir.join("providers.json");
        save_provider(
            &store_path,
            provider_input(
                "local-vllm",
                "Local vLLM",
                "openai-completions",
                "http://127.0.0.1:8000/v1",
                &["qwen-2.5"],
                Some("sk-local"),
            ),
        );

        let state =
            PiAppState::with_config(dir.clone(), store_path, missing_pi_config(dir.clone()));
        let data = state.bootstrap_with_sink(sink).unwrap();
        assert!(!state.has_live_supervisor());
        assert_eq!(data.projects.len(), 1);
        assert_eq!(data.providers.len(), 1);
        assert_eq!(data.providers[0].id, "local-vllm");
        assert!(data.providers[0].has_api_key);
        assert_eq!(data.models.len(), 1);
        assert_eq!(data.selected_model.model_id, "qwen-2.5");
        assert_eq!(data.thinking_level, ThinkingLevel::Medium);
        assert_eq!(data.thinking_levels.len(), 6);
        assert!(data.sessions.is_empty());

        state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn full_lifecycle_all_18_operations_env_injection_and_live_events_against_mock_sh() {
        let dir = unique_temp_dir("lifecycle");
        let store_path = dir.join("providers.json");
        let env_dump_path = dir.join("captured_env.txt");
        let histories = dir.join(".pi").join("sessions");
        fs::create_dir_all(&histories).unwrap();
        fs::write(
            histories.join("sess-2.jsonl"),
            r#"{"type":"session","id":"sess-2"}"#,
        )
        .unwrap();
        let fake_verity_bin = dir.join("target").join("debug").join(if cfg!(windows) {
            "verity.exe"
        } else {
            "verity"
        });
        fs::create_dir_all(fake_verity_bin.parent().unwrap()).unwrap();
        fs::write(&fake_verity_bin, "#!/bin/sh\nexit 0\n").unwrap();

        save_provider(
            &store_path,
            provider_input(
                "openai-dev",
                "OpenAI Dev",
                "openai-responses",
                "https://api.openai.com/v1",
                &["gpt-6.1-sol"],
                Some("sk-test-env-injection-42"),
            ),
        );

        let config = FakePiHarness::new()
            .preamble(format!(
                concat!(
                    r#"printf 'KEY=%s\nMCP=%s\nARGS=%s\n' "$VERITY_DESKTOP_KEY_OPENAI_DEV" "$VERITY_MCP_BIN" "$VERITY_MCP_ARGS" > "{env_dump}""#,
                    "\nACTIVE=sess-live\nTITLE=\"Live Session\"\nCONTENT=hi",
                ),
                env_dump = env_dump_path.display()
            ))
            .on(
                "get_state",
                r#"printf '{"type":"response","id":"%s","command":"get_state","success":true,"data":{"sessionId":"%s","sessionName":"%s","sessionFile":"/tmp/%s.jsonl","thinkingLevel":"high","model":{"provider":"openai-dev","modelId":"gpt-6.1-sol","label":"GPT-6.1 Sol"}}}\n' "$id" "$ACTIVE" "$TITLE" "$ACTIVE""#,
            )
            .on(
                "get_messages",
                r#"printf '{"type":"response","id":"%s","command":"get_messages","success":true,"data":{"messages":[{"id":"m1","role":"user","content":"%s","timestamp":"10:00"}]}}\n' "$id" "$CONTENT""#,
            )
            .reply(
                "get_available_models",
                r#"{"models":[{"provider":"openai-dev","modelId":"gpt-6.1-sol","label":"GPT-6.1 Sol"}]}"#,
            )
            .reply(
                "get_available_thinking_levels",
                r#"{"levels":["off","low","medium","high"]}"#,
            )
            .reply(
                "get_commands",
                r#"{"commands":[{"trigger":"/","name":"compact","description":"Compact context"},{"name":"review","description":"Review code","source":"skill","location":"/skills/review.md"}]}"#,
            )
            .reply("bash", r#"{"output":"hello","exitCode":0}"#)
            .reply("get_session_stats", r#"{"totalTokens":1234,"cost":0.02}"#)
            .reply("get_last_assistant_text", r#"{"text":"Last reply"}"#)
            .reply(
                "cycle_model",
                r#"{"model":{"provider":"anthropic","modelId":"claude-opus-5","label":"Claude Opus 5"}}"#,
            )
            .reply("cycle_thinking_level", r#"{"level":"high"}"#)
            .on(
                "switch_session",
                "ACTIVE=sess-2; CONTENT=switched\nprintf '{\"type\":\"response\",\"id\":\"%s\",\"command\":\"switch_session\",\"success\":true,\"data\":{\"cancelled\":false}}\\n' \"$id\"",
            )
            .on(
                "new_session",
                "ACTIVE=sess-new; CONTENT=fresh\nprintf '{\"type\":\"response\",\"id\":\"%s\",\"command\":\"new_session\",\"success\":true,\"data\":{\"cancelled\":false}}\\n' \"$id\"",
            )
            .on(
                "set_session_name",
                "TITLE=\"Renamed Session\"\nprintf '{\"type\":\"response\",\"id\":\"%s\",\"command\":\"set_session_name\",\"success\":true}\\n' \"$id\"",
            )
            .reply(
                "get_tree",
                r#"{"nodes":[{"id":"n1","parentId":null,"role":"user","preview":"root","timestamp":"10:00","depth":0,"isActiveBranch":true}]}"#,
            )
            .reply(
                "get_fork_messages",
                r#"{"messages":[{"entryId":"e1","role":"user","preview":"branch here","timestamp":"10:00"}]}"#,
            )
            .reply(
                "fork",
                r#"{"session":{"id":"sess-fork","name":"Forked","path":"/tmp/fork.jsonl"},"messages":[{"id":"fm1","role":"user","content":"forked msg","timestamp":"10:03"}]}"#,
            )
            .reply(
                "clone",
                r#"{"session":{"id":"sess-clone","name":"Cloned","path":"/tmp/clone.jsonl"},"messages":[{"id":"cm1","role":"user","content":"cloned msg","timestamp":"10:04"}]}"#,
            )
            .reply(
                "export_html",
                r#"{"path":"/tmp/out.html","html":"<html>exported</html>"}"#,
            )
            .reply(
                "set_model",
                r#"{"provider":"openai-dev","modelId":"gpt-6.1-sol","label":"GPT-6.1 Sol"}"#,
            )
            .reply("set_thinking_level", r#"{"level":"xhigh"}"#)
            .on(
                "prompt",
                concat!(
                    r#"printf '{"type":"response","id":"%s","command":"prompt","success":true}\n' "$id""#,
                    "\n",
                    r#"printf '{"type":"message_start","messageId":"m2","role":"assistant"}\n'"#,
                    "\n",
                    r#"printf '{"type":"extension_ui_request","id":"dlg-1","method":"confirm","title":"Approve?"}\n'"#,
                ),
            )
            .on(
                "follow_up",
                concat!(
                    r#"printf '{"type":"response","id":"%s","command":"follow_up","success":true}\n' "$id""#,
                    "\n",
                    r#"printf '{"type":"agent_settled","summary":"done"}\n'"#,
                ),
            )
            .on("extension_ui_response", ":")
            .build_config(dir.clone());

        let state = PiAppState::with_config(dir.clone(), store_path, config);

        let events: Arc<Mutex<Vec<PiUiEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let (dlg_tx, dlg_rx) = mpsc::channel();
        let (settled_tx, settled_rx) = mpsc::channel();
        let events_clone = Arc::clone(&events);
        let sink: EventSink = Arc::new(move |ev| {
            let is_dlg = matches!(ev, PiUiEvent::ExtensionUiRequest { .. });
            let is_settled = matches!(ev, PiUiEvent::AgentSettled { .. });
            events_clone.lock().unwrap().push(ev);
            if is_dlg {
                let _ = dlg_tx.send(());
            }
            if is_settled {
                let _ = settled_tx.send(());
            }
        });

        let boot = state.bootstrap_with_sink(Arc::clone(&sink)).unwrap();
        assert!(state.has_live_supervisor());
        assert_eq!(boot.active_session_id, "sess-live");
        assert_eq!(boot.selected_model.model_id, "gpt-6.1-sol");
        assert_eq!(boot.thinking_level, ThinkingLevel::High);
        assert_eq!(boot.messages.len(), 1);
        assert_eq!(boot.commands.len(), 2);
        assert_eq!(boot.commands[1].source.as_deref(), Some("skill"));
        assert_eq!(
            boot.commands[1].location.as_deref(),
            Some("/skills/review.md")
        );

        let dumped_env = fs::read_to_string(&env_dump_path).expect("env dump written");
        assert!(dumped_env.contains("KEY=sk-test-env-injection-42"));
        let launched_mcp = dumped_env
            .lines()
            .find_map(|line| line.strip_prefix("MCP="));
        assert_ne!(
            launched_mcp.and_then(|path| fs::canonicalize(path).ok()),
            Some(fs::canonicalize(fake_verity_bin).unwrap()),
        );

        let switched = state
            .switch_session_with_sink(
                Arc::clone(&sink),
                boot.active_project_id.clone(),
                "sess-2".to_string(),
            )
            .unwrap();
        let switched = switched.unwrap();
        assert_eq!(switched.session.id, "sess-2");
        assert_eq!(switched.messages[0].content, "switched");

        let created = state
            .new_session_with_sink(Arc::clone(&sink), None, Some("sess-live".to_string()))
            .unwrap();
        let created = created.unwrap();
        assert_eq!(created.session.id, "sess-new");
        assert_eq!(
            created.session.parent_session_id.as_deref(),
            Some("sess-live")
        );

        let renamed = state
            .set_session_name_with_sink(
                Arc::clone(&sink),
                boot.active_project_id.clone(),
                created.session.id.clone(),
                "Renamed Session".to_string(),
            )
            .unwrap();
        assert_eq!(renamed.name, "Renamed Session");

        let tree = state
            .get_tree_on_supervisor(None, Arc::clone(&sink))
            .unwrap();
        assert_eq!(tree.len(), 1);
        assert_eq!(tree[0].id, "n1");

        let forks = state
            .get_fork_messages_on_supervisor(None, Arc::clone(&sink))
            .unwrap();
        assert_eq!(forks.len(), 1);
        assert_eq!(forks[0].entry_id, "e1");

        let forked = state
            .fork_with_sink(Arc::clone(&sink), "e1".to_string())
            .unwrap();
        assert_eq!(forked.session.id, "sess-fork");
        assert_eq!(forked.messages[0].content, "forked msg");

        let cloned = state
            .clone_with_sink(Arc::clone(&sink), Some("e1".to_string()))
            .unwrap();
        assert_eq!(cloned.session.id, "sess-clone");
        assert_eq!(cloned.messages[0].content, "cloned msg");

        let exported = state
            .export_html_on_supervisor(None, Arc::clone(&sink), Some("/tmp/out.html".to_string()))
            .unwrap();
        assert_eq!(exported.html, "<html>exported</html>");

        let model = state
            .set_model_on_supervisor(
                None,
                Arc::clone(&sink),
                "openai-dev".to_string(),
                "gpt-6.1-sol".to_string(),
            )
            .unwrap();
        assert_eq!(model.model_id, "gpt-6.1-sol");

        let level = state
            .set_thinking_level_on_supervisor(None, Arc::clone(&sink), ThinkingLevel::Xhigh)
            .unwrap();
        assert_eq!(level, ThinkingLevel::Xhigh);

        state
            .compact_on_supervisor(None, Arc::clone(&sink), Some("brief".to_string()))
            .unwrap();
        let bash_res = state
            .bash_on_supervisor(None, Arc::clone(&sink), "echo hello".to_string(), false)
            .unwrap();
        assert_eq!(bash_res["output"], "hello");
        assert_eq!(bash_res["exitCode"], 0);
        state
            .abort_bash_on_supervisor(None, Arc::clone(&sink))
            .unwrap();
        let stats = state
            .get_session_stats_on_supervisor(None, Arc::clone(&sink))
            .unwrap();
        assert_eq!(stats["totalTokens"], 1234);
        assert_eq!(
            state
                .get_last_assistant_text_on_supervisor(None, Arc::clone(&sink))
                .unwrap()
                .as_deref(),
            Some("Last reply")
        );
        state
            .set_auto_compaction_on_supervisor(None, Arc::clone(&sink), true)
            .unwrap();
        state
            .set_auto_retry_on_supervisor(None, Arc::clone(&sink), false)
            .unwrap();
        state
            .set_steering_mode_on_supervisor(None, Arc::clone(&sink), "one-at-a-time".to_string())
            .unwrap();
        assert!(state
            .set_steering_mode_on_supervisor(None, Arc::clone(&sink), "invalid".to_string())
            .is_err());
        state
            .set_follow_up_mode_on_supervisor(None, Arc::clone(&sink), "all".to_string())
            .unwrap();
        assert_eq!(
            state
                .cycle_model_on_supervisor(None, Arc::clone(&sink))
                .unwrap()["model"]["modelId"],
            "claude-opus-5"
        );
        assert_eq!(
            state
                .cycle_thinking_level_on_supervisor(None, Arc::clone(&sink))
                .unwrap()["level"],
            "high"
        );

        let img = PendingAttachment {
            filename: "shot.png".to_string(),
            mime_type: "image/png".to_string(),
            base64_data: "iVBORw0KGgo=".to_string(),
            size_bytes: 8,
        };
        state
            .prompt_with_sink(
                Arc::clone(&sink),
                "run check".to_string(),
                vec![img],
                boot.active_project_id,
                created.session.id,
            )
            .unwrap();
        dlg_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("should receive extension_ui_request event");

        state
            .live_supervisor()
            .unwrap()
            .extension_ui_response(
                &DialogId::parse("dlg-1").unwrap(),
                ExtensionUiAnswer::Confirmed(true),
            )
            .unwrap();

        state
            .steer_on_supervisor(None, Arc::clone(&sink), "focus".to_string(), vec![])
            .unwrap();

        state
            .clear_queue_on_supervisor(None, Arc::clone(&sink))
            .unwrap();

        state
            .follow_up_on_supervisor(None, Arc::clone(&sink), "wrap up".to_string(), vec![])
            .unwrap();
        settled_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("should receive agent_settled event");

        state.abort_on_supervisor(None, Arc::clone(&sink)).unwrap();
        state
            .abort_retry_on_supervisor(None, Arc::clone(&sink))
            .unwrap();

        let recorded = events.lock().unwrap();
        assert!(recorded
            .iter()
            .any(|e| matches!(e, PiUiEvent::MessageStart { .. })));
        assert!(recorded
            .iter()
            .any(|e| matches!(e, PiUiEvent::ExtensionUiRequest { id, .. } if id == "dlg-1")));
        assert!(recorded
            .iter()
            .any(|e| matches!(e, PiUiEvent::AgentSettled { .. })));
        drop(recorded);

        state.shutdown();
        state.shutdown();
        assert!(!state.has_live_supervisor());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validates_empty_boundary_inputs_and_reuses_or_respawns_supervisor_idempotently() {
        let dir = unique_temp_dir("idempotent");
        let store_path = dir.join("providers.json");
        let counter_path = dir.join("spawns.log");

        let config = FakePiHarness::new()
            .preamble(format!(
                r#"printf 'spawn\n' >> "{}""#,
                counter_path.display()
            ))
            .build_config(dir.clone());
        let state = PiAppState::with_config(dir.clone(), store_path, config);
        let sink: EventSink = Arc::new(|_| {});

        assert!(state
            .switch_session_with_sink(Arc::clone(&sink), "p1".to_string(), "   ".to_string())
            .is_err());
        assert!(state
            .set_session_name_with_sink(
                Arc::clone(&sink),
                "".to_string(),
                "".to_string(),
                "ok".to_string()
            )
            .is_err());
        assert!(state
            .set_session_name_with_sink(
                Arc::clone(&sink),
                "p1".to_string(),
                "s1".to_string(),
                "  ".to_string()
            )
            .is_err());
        assert!(state
            .fork_with_sink(Arc::clone(&sink), "".to_string())
            .is_err());
        assert!(state
            .set_model_on_supervisor(None, Arc::clone(&sink), "".to_string(), "m".to_string())
            .is_err());
        assert!(state
            .set_model_on_supervisor(None, Arc::clone(&sink), "p".to_string(), "".to_string())
            .is_err());
        assert!(state
            .answer_workspace_dialog(0, " ".to_string(), ExtensionUiAnswer::Cancelled)
            .is_err());

        let bad_img = PendingAttachment {
            filename: "evil.svg".to_string(),
            mime_type: "image/svg+xml".to_string(),
            base64_data: "AAAA".to_string(),
            size_bytes: 3,
        };
        assert!(state
            .prompt_with_sink(
                Arc::clone(&sink),
                "hi".to_string(),
                vec![bad_img.clone()],
                "proj".to_string(),
                "sess".to_string(),
            )
            .unwrap_err()
            .contains("invalid image attachment"));
        assert!(state
            .steer_on_supervisor(
                None,
                Arc::clone(&sink),
                "hi".to_string(),
                vec![bad_img.clone()]
            )
            .unwrap_err()
            .contains("invalid image attachment"));
        assert!(state
            .follow_up_on_supervisor(None, Arc::clone(&sink), "hi".to_string(), vec![bad_img])
            .unwrap_err()
            .contains("invalid image attachment"));
        assert!(!state.has_live_supervisor());

        let sup1 = state
            .ensure_supervisor_with_sink(Arc::clone(&sink))
            .unwrap();
        sup1.rpc(PiRpcCommand::GetState).unwrap();
        let sup2 = state
            .ensure_supervisor_with_sink(Arc::clone(&sink))
            .unwrap();
        assert!(Arc::ptr_eq(&sup1, &sup2));

        sup1.shutdown();
        let sup3 = state
            .ensure_supervisor_with_sink(Arc::clone(&sink))
            .unwrap();
        sup3.rpc(PiRpcCommand::GetState).unwrap();
        assert!(!Arc::ptr_eq(&sup1, &sup3));
        assert!(sup3.is_alive());

        let spawns = fs::read_to_string(&counter_path).unwrap();
        assert_eq!(spawns.lines().count(), 2);

        state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_pi_agent_models_and_merges_deduplicated_sources() {
        let dir = unique_temp_dir("agent-models");
        let models_json = dir.join("models.json");
        fs::write(
            &models_json,
            r#"{"providers":{"anthropic":{"models":[{"id":"claude-sonnet-5-5","name":"Claude Sonnet 5.5"},"claude-opus-5"]},"openai":{"models":[{"id":"gpt-6.1-sol","name":"GPT-6.1 Sol"}]}}}"#,
        )
        .unwrap();

        let agent_models = load_pi_agent_models_from_path(&models_json);
        assert_eq!(agent_models.len(), 3);

        let rpc_models = vec![ModelOption {
            provider: "openai".to_string(),
            model_id: "gpt-6.1-sol".to_string(),
            label: "GPT-6.1 Sol RPC".to_string(),
        }];
        let provider_models = vec![
            ModelOption {
                provider: "openai".to_string(),
                model_id: "gpt-6.1-sol".to_string(),
                label: "gpt-6.1-sol".to_string(),
            },
            ModelOption {
                provider: "local-vllm".to_string(),
                model_id: "qwen-2.5".to_string(),
                label: "qwen-2.5".to_string(),
            },
        ];

        let merged = merge_models_with_fallback(rpc_models, provider_models, agent_models);
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[0].label, "GPT-6.1 Sol RPC");
        assert!(merged
            .iter()
            .any(|m| m.provider == "local-vllm" && m.model_id == "qwen-2.5"));
        assert!(merged
            .iter()
            .any(|m| m.provider == "anthropic" && m.model_id == "claude-opus-5"));

        let fallback = merge_models_with_fallback(Vec::new(), Vec::new(), Vec::new());
        assert_eq!(fallback, default_catalog_models());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tauri_capabilities_grant_event_listen_for_main_window() {
        let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

        let conf_path = manifest_dir.join("tauri.conf.json");
        let conf_raw =
            fs::read_to_string(&conf_path).expect("desktop/src-tauri/tauri.conf.json must exist");
        let conf = parse_json(&conf_raw).expect("tauri.conf.json must be valid JSON");
        let main_label = conf
            .get("app")
            .and_then(|app| app.get("windows"))
            .and_then(JsonValue::as_array)
            .and_then(|windows| windows.first())
            .and_then(|win| win.get("label"))
            .and_then(JsonValue::as_str)
            .expect("tauri.conf.json app.windows[0].label must be set");
        assert_eq!(main_label, "main");

        let cap_path = manifest_dir.join("capabilities").join("default.json");
        let cap_raw = fs::read_to_string(&cap_path)
            .expect("desktop/src-tauri/capabilities/default.json must exist");
        let cap = parse_json(&cap_raw).expect("capabilities/default.json must be valid JSON");

        let windows: Vec<&str> = cap
            .get("windows")
            .and_then(JsonValue::as_array)
            .expect("capabilities/default.json must declare a windows array")
            .iter()
            .filter_map(JsonValue::as_str)
            .collect();
        assert!(
            windows.contains(&main_label),
            "capabilities/default.json must target window label {:?}",
            main_label
        );

        let permissions: Vec<&str> = cap
            .get("permissions")
            .and_then(JsonValue::as_array)
            .expect("capabilities/default.json must declare a permissions array")
            .iter()
            .filter_map(JsonValue::as_str)
            .collect();
        for required in [
            "core:default",
            "core:event:default",
            "core:event:allow-listen",
            "core:event:allow-unlisten",
            "core:event:allow-emit",
            "dialog:allow-open",
        ] {
            assert!(
                permissions.contains(&required),
                "capabilities/default.json missing required permission {required}"
            );
        }
    }

    #[test]
    fn multi_project_add_switch_remove_respawns_pi_in_new_cwd() {
        let root = unique_temp_dir("multi-proj");
        let proj_a = root.join("proj-a");
        let proj_b = root.join("proj-b");
        fs::create_dir_all(&proj_a).unwrap();
        fs::create_dir_all(&proj_b).unwrap();
        let store_path = root.join("providers.json");
        let cwd_log = root.join("cwd.log");

        let config = FakePiHarness::new()
            .preamble(format!(
                r#"(pwd -W 2>/dev/null || pwd) >> "{}""#,
                cwd_log.display()
            ))
            .reply(
                "get_state",
                r#"{"id":"sess-live","name":"Active","path":"/tmp/live.jsonl"}"#,
            )
            .build_config(proj_a.clone());

        let state = PiAppState::with_config(proj_a.clone(), store_path, config);
        let sink: EventSink = Arc::new(|_| {});

        let boot_a = state.bootstrap_with_sink(Arc::clone(&sink)).unwrap();
        assert_eq!(boot_a.projects.len(), 1);
        assert_eq!(
            PathBuf::from(&boot_a.active_project_path),
            fs::canonicalize(&proj_a).unwrap()
        );

        let boot_b = state
            .add_project_with_sink(Arc::clone(&sink), proj_b.to_string_lossy().to_string())
            .unwrap();
        assert_eq!(boot_b.projects.len(), 2);
        assert_eq!(
            PathBuf::from(&boot_b.active_project_path),
            fs::canonicalize(&proj_b).unwrap()
        );

        let boot_back = state
            .switch_project_with_sink(Arc::clone(&sink), proj_a.to_string_lossy().to_string())
            .unwrap();
        assert_eq!(
            PathBuf::from(&boot_back.active_project_path),
            fs::canonicalize(&proj_a).unwrap()
        );

        let boot_removed = state
            .remove_project_with_sink(Arc::clone(&sink), proj_a.to_string_lossy().to_string())
            .unwrap();
        assert_eq!(boot_removed.projects.len(), 1);
        assert_eq!(
            PathBuf::from(&boot_removed.active_project_path),
            fs::canonicalize(&proj_b).unwrap()
        );

        let logged_cwds: Vec<PathBuf> = fs::read_to_string(&cwd_log)
            .unwrap()
            .lines()
            .map(|path| fs::canonicalize(path).unwrap())
            .collect();
        let canon_a = fs::canonicalize(&proj_a).unwrap();
        let canon_b = fs::canonicalize(&proj_b).unwrap();
        assert_eq!(
            logged_cwds,
            vec![canon_a.clone(), canon_b.clone(), canon_a, canon_b]
        );

        state.shutdown();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn cycle_model_falls_back_to_merged_models_when_pi_returns_null_and_normalizes_shape() {
        let dir = unique_temp_dir("cycle-model-fallback");
        let store_path = dir.join("providers.json");
        save_provider(
            &store_path,
            provider_input(
                "custom-a",
                "Custom A",
                "openai-completions",
                "https://a.example.com/v1",
                &["model-alpha", "model-beta"],
                Some("k-a"),
            ),
        );

        let config = FakePiHarness::new()
            .reply("get_available_models", r#"{"models":[]}"#)
            .reply("cycle_model", "null")
            .on(
                "set_model",
                concat!(
                    r#"model_id=$(printf '%s\n' "$line" | sed -n 's/.*"modelId":"\([^"]*\)".*/\1/p')"#,
                    "\n",
                    r#"provider=$(printf '%s\n' "$line" | sed -n 's/.*"provider":"\([^"]*\)".*/\1/p')"#,
                    "\n",
                    r#"printf '{"type":"response","id":"%s","command":"set_model","success":true,"data":{"provider":"%s","modelId":"%s","label":"%s"}}\n' "$id" "$provider" "$model_id" "$model_id""#,
                ),
            )
            .reply("cycle_thinking_level", "null")
            .on(
                "set_thinking_level",
                concat!(
                    r#"lvl=$(printf '%s\n' "$line" | sed -n 's/.*"level":"\([^"]*\)".*/\1/p')"#,
                    "\n",
                    r#"printf '{"type":"response","id":"%s","command":"set_thinking_level","success":true,"data":{"level":"%s"}}\n' "$id" "$lvl""#,
                ),
            )
            .build_config(dir.clone());

        let state = PiAppState::with_config(dir.clone(), store_path, config);
        let sink: EventSink = Arc::new(|_| {});

        state
            .set_model_on_supervisor(
                None,
                Arc::clone(&sink),
                "custom-a".to_string(),
                "model-alpha".to_string(),
            )
            .unwrap();

        let cycled = state
            .cycle_model_on_supervisor(None, Arc::clone(&sink))
            .unwrap();
        assert_eq!(cycled["cycled"], true);
        assert_eq!(cycled["provider"], "custom-a");
        assert_eq!(cycled["id"], "model-beta");
        assert_eq!(cycled["modelId"], "model-beta");
        assert_eq!(cycled["model"]["modelId"], "model-beta");
        assert!(cycled["reason"].is_null());

        let t1 = state
            .cycle_thinking_level_on_supervisor(None, Arc::clone(&sink))
            .unwrap();
        assert_eq!(t1["level"], "high");
        assert_eq!(t1["thinkingLevel"], "high");
        let t2 = state
            .cycle_thinking_level_on_supervisor(None, Arc::clone(&sink))
            .unwrap();
        assert_eq!(t2["level"], "xhigh");
        let t3 = state
            .cycle_thinking_level_on_supervisor(None, Arc::clone(&sink))
            .unwrap();
        assert_eq!(t3["level"], "off");

        state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn revert_turn_and_redo_work_with_snapshot_and_missing_snapshot_note() {
        let env = crate::snapshots::tests::TestEnv::new("revert-turn-e2e", false);
        let project_dir = env.project.clone();
        let code_file = project_dir.join("main.rs");
        fs::write(&code_file, "fn main() { /* v1 */ }\n").unwrap();

        let store_path = env.root.join("providers.json");
        let config = FakePiHarness::new()
            .preamble("PROMPTED=0\nFRESH=0\nSESSION=sess-rev")
            .on(
                "get_state",
                r#"printf '{"type":"response","id":"%s","command":"get_state","success":true,"data":{"id":"%s","name":"Rev Session"}}\n' "$id" "$SESSION""#,
            )
            .reply(
                "get_tree",
                r#"{"nodes":[{"id":"u-1","parentId":null,"role":"user","preview":"Refactor main","timestamp":"t1","depth":0,"isActiveBranch":true},{"id":"a-1","parentId":"u-1","role":"assistant","preview":"Done","timestamp":"t2","depth":1,"isActiveBranch":true},{"id":"u-2","parentId":"a-1","role":"user","preview":"Unrecorded turn","timestamp":"t3","depth":2,"isActiveBranch":true}]}"#,
            )
            .on(
                "get_fork_messages",
                r#"turns=''
if [ "$PROMPTED" = 1 ]; then turns='{"entryId":"u-1","role":"user","text":"Refactor main"}'; fi
if [ "$FRESH" = 1 ]; then turns='{"entryId":"u-2","role":"user","text":"Unrecorded turn"}'; fi
printf '{"type":"response","id":"%s","command":"get_fork_messages","success":true,"data":{"messages":[%s]}}\n' "$id" "$turns""#,
            )
            .on(
                "get_messages",
                r#"if [ "$FRESH" = 1 ]; then
  printf '{"type":"response","id":"%s","command":"get_messages","success":true,"data":{"messages":[]}}\n' "$id"
else
  printf '{"type":"response","id":"%s","command":"get_messages","success":true,"data":{"messages":[{"id":"u-1","role":"user","content":"Refactor main","timestamp":"t1"},{"id":"u-2","role":"user","content":"Unrecorded turn","timestamp":"t3"}]}}\n' "$id"
fi"#,
            )
            .on(
                "fork",
                r#"eid=$(printf '%s\n' "$line" | sed -n 's/.*"entryId":"\([^"]*\)".*/\1/p')
if [ "$eid" = "u-1" ] && [ "$FRESH" = 0 ]; then
  printf '{"type":"response","id":"%s","command":"fork","success":false,"error":"cannot fork first turn"}\n' "$id"
else
  SESSION=sess-forked
  printf '{"type":"response","id":"%s","command":"fork","success":true,"data":{"id":"sess-forked","name":"Forked","messages":[{"id":"u-1","role":"user","content":"Refactor main","timestamp":"t1"}]}}\n' "$id"
fi"#,
            )
            .on(
                "prompt",
                "PROMPTED=1\nprintf '{\"type\":\"response\",\"id\":\"%s\",\"command\":\"prompt\",\"success\":true}\\n' \"$id\"\nprintf '{\"type\":\"agent_end\"}\\n'",
            )
            .on(
                "new_session",
                "FRESH=1; SESSION=sess-fresh\nprintf '{\"type\":\"response\",\"id\":\"%s\",\"command\":\"new_session\",\"success\":true,\"data\":{\"id\":\"sess-fresh\",\"name\":\"New session\"}}\\n' \"$id\"",
            )
            .build_config(project_dir.clone());

        let state = PiAppState::with_config(project_dir.clone(), store_path, config);
        let (sink, settled_rx) = settled_sink();

        let initial = state.bootstrap_with_sink(Arc::clone(&sink)).unwrap();
        state
            .prompt_with_sink(
                Arc::clone(&sink),
                "Refactor main".to_string(),
                vec![],
                initial.active_project_id,
                initial.active_session_id,
            )
            .unwrap();
        settled_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("agent should settle after prompt");
        let cps = load_checkpoint_store(&project_dir).unwrap().checkpoints;
        assert_eq!(cps.len(), 1);
        assert_eq!(cps[0].tree_oid.len(), 40);
        assert_eq!(cps[0].entry_id, "u-1");
        assert_eq!(cps[0].prompt_preview, "Refactor main");

        fs::write(&code_file, "fn main() { /* v2 */ }\n").unwrap();

        let reverted = state
            .revert_turn_with_sink(Arc::clone(&sink), "u-1".to_string(), true, None, None)
            .unwrap();
        assert!(reverted.code_reverted);
        assert!(reverted.can_redo);
        assert!(reverted.code_revert_note.is_none());
        assert_eq!(reverted.session.id, "sess-fresh");
        assert!(reverted.messages.is_empty());
        assert_eq!(reverted.restored_prompt.as_deref(), Some("Refactor main"));
        assert_eq!(reverted.reverted_files, vec!["main.rs".to_string()]);
        assert_eq!(
            fs::read_to_string(&code_file).unwrap(),
            "fn main() { /* v1 */ }\n"
        );

        let redone = state.redo_revert_with_sink().unwrap();
        assert_eq!(redone.restored_files, vec!["main.rs".to_string()]);
        assert_eq!(
            fs::read_to_string(&code_file).unwrap(),
            "fn main() { /* v2 */ }\n"
        );

        let missing = state
            .revert_turn_with_sink(Arc::clone(&sink), "u-2".to_string(), true, None, None)
            .unwrap();
        assert!(!missing.code_reverted);
        assert!(!missing.can_redo);
        assert_eq!(
            missing.code_revert_note.as_deref(),
            Some("No code snapshot was recorded for this turn.")
        );
        assert_eq!(
            fs::read_to_string(&code_file).unwrap(),
            "fn main() { /* v2 */ }\n"
        );

        state.shutdown();
    }

    #[test]
    fn bootstrap_groups_sessions_across_projects_and_supports_archive_and_delete() {
        let dir = unique_temp_dir("multi-proj-archive-delete");
        let proj_a = dir.join("proj-alpha");
        let proj_b = dir.join("proj-beta");
        let a_sessions = proj_a.join(".pi").join("sessions");
        let b_sessions = proj_b.join(".pi").join("sessions");
        fs::create_dir_all(&a_sessions).unwrap();
        fs::create_dir_all(&b_sessions).unwrap();

        let canon_a = fs::canonicalize(&proj_a).unwrap();
        let canon_b = fs::canonicalize(&proj_b).unwrap();

        let a1_path = write_session_file(
            &a_sessions,
            "a1.jsonl",
            "sess-a1",
            "Alpha One",
            "2026-11-22T10:00:00Z",
            &canon_a,
        );
        let a2_path = write_session_file(
            &a_sessions,
            "a2.jsonl",
            "sess-a2",
            "Alpha Two",
            "2026-11-21T10:00:00Z",
            &canon_a,
        );
        let _b1_path = write_session_file(
            &b_sessions,
            "b1.jsonl",
            "sess-b1",
            "Beta One",
            "2026-11-23T10:00:00Z",
            &canon_b,
        );

        let config = FakePiHarness::new()
            .preamble(format!(
                "CUR_ID=\"sess-a1\"\nCUR_PATH=\"{}\"",
                a1_path.to_string_lossy().replace('\\', "/")
            ))
            .on(
                "get_state",
                r#"printf '{"type":"response","id":"%s","command":"get_state","success":true,"data":{"id":"%s","name":"Live","path":"%s","model":{"provider":"anthropic","modelId":"claude-sonnet-5-5","label":"Claude Sonnet 5.5"},"thinkingLevel":"medium"}}\n' "$id" "$CUR_ID" "$CUR_PATH""#,
            )
            .reply("get_messages", r#"{"messages":[]}"#)
            .reply("get_available_models", r#"{"models":[]}"#)
            .reply("get_available_thinking_levels", r#"{"levels":["medium"]}"#)
            .reply("get_commands", r#"{"commands":[]}"#)
            .on(
                "switch_session",
                r#"CUR_PATH=$(printf '%s\n' "$line" | sed -n 's/.*"sessionPath":"\([^"]*\)".*/\1/p')
case "$CUR_PATH" in *a2.jsonl) CUR_ID="sess-a2" ;; *b1.jsonl) CUR_ID="sess-b1" ;; *) CUR_ID="sess-switched" ;; esac
printf '{"type":"response","id":"%s","command":"switch_session","success":true,"data":{"messages":[]}}\n' "$id""#,
            )
            .on(
                "new_session",
                "CUR_ID=\"sess-fresh\"; CUR_PATH=\"\"\nprintf '{\"type\":\"response\",\"id\":\"%s\",\"command\":\"new_session\",\"success\":true,\"data\":{\"id\":\"sess-fresh\",\"name\":\"New session\"}}\\n' \"$id\"",
            )
            .build_config(canon_a.clone());

        let store_path = dir.join("providers.json");
        let state = PiAppState::with_config(canon_a.clone(), store_path, config);
        let sink: EventSink = Arc::new(|_| {});

        let _ = state
            .add_project_with_sink(Arc::clone(&sink), canon_b.to_string_lossy().to_string())
            .unwrap();
        let boot = state
            .switch_project_with_sink(Arc::clone(&sink), canon_a.to_string_lossy().to_string())
            .unwrap();

        let proj_a_id = project_from_path(&canon_a).id;
        let proj_b_id = project_from_path(&canon_b).id;

        assert_eq!(boot.projects.len(), 2);
        assert_eq!(boot.active_project_id, proj_a_id);
        let s_a1 = boot
            .sessions
            .iter()
            .find(|s| s.id == "sess-a1")
            .expect("sess-a1");
        let s_a2 = boot
            .sessions
            .iter()
            .find(|s| s.id == "sess-a2")
            .expect("sess-a2");
        let s_b1 = boot
            .sessions
            .iter()
            .find(|s| s.id == "sess-b1")
            .expect("sess-b1");
        assert_eq!(s_a1.project_id, proj_a_id);
        assert_eq!(s_a2.project_id, proj_a_id);
        assert_eq!(s_b1.project_id, proj_b_id);
        assert!(!s_a1.archived && !s_a2.archived && !s_b1.archived);

        let after_arch = state
            .archive_session_with_sink(Arc::clone(&sink), "sess-b1".to_string(), true)
            .unwrap();
        assert!(
            after_arch
                .sessions
                .iter()
                .find(|s| s.id == "sess-b1")
                .unwrap()
                .archived
        );

        let after_unarch = state
            .archive_session_with_sink(Arc::clone(&sink), "sess-b1".to_string(), false)
            .unwrap();
        assert!(
            !after_unarch
                .sessions
                .iter()
                .find(|s| s.id == "sess-b1")
                .unwrap()
                .archived
        );

        let wt_a1 = canon_a.join(".verity").join("worktrees").join("task-a1");
        let dirty_a1 = wt_a1.join("dirty.txt");
        let deleg_a1 = canon_a
            .join(".git")
            .join("verity-delegations")
            .join("task-a1")
            .join("result.json");
        fs::create_dir_all(&wt_a1).unwrap();
        fs::write(&dirty_a1, "uncommitted worker edit\n").unwrap();
        fs::create_dir_all(deleg_a1.parent().unwrap()).unwrap();
        fs::write(&deleg_a1, r#"{"summary":"kept"}"#).unwrap();
        crate::verity_bridge::record_session_subagent_link(&canon_a, "task-a1", "sess-a1");
        crate::verity_bridge::record_session_subagent_link(&canon_a, "task-a2", "sess-a2");

        let after_del_a1 = state
            .delete_session_with_sink(Arc::clone(&sink), "sess-a1".to_string())
            .unwrap();
        assert!(!a1_path.exists(), "a1.jsonl must be deleted from disk");
        assert!(after_del_a1.sessions.iter().all(|s| s.id != "sess-a1"));
        assert_eq!(after_del_a1.active_session_id, "sess-a2");
        let links_after_del_a1 = crate::verity_bridge::load_session_subagent_links(&canon_a);
        assert!(!links_after_del_a1.contains_key("task-a1"));
        assert_eq!(
            links_after_del_a1.get("task-a2").map(String::as_str),
            Some("sess-a2")
        );
        assert_eq!(
            fs::read_to_string(&dirty_a1).unwrap(),
            "uncommitted worker edit\n"
        );
        assert_eq!(
            fs::read_to_string(&deleg_a1).unwrap(),
            r#"{"summary":"kept"}"#
        );

        let after_del_a2 = state
            .delete_session_with_sink(Arc::clone(&sink), "sess-a2".to_string())
            .unwrap();
        assert!(!a2_path.exists(), "a2.jsonl must be deleted from disk");
        assert!(after_del_a2.sessions.iter().all(|s| s.id != "sess-a2"));
        assert_eq!(after_del_a2.active_session_id, "sess-fresh");

        state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn revert_turn_resolves_local_ids_via_fork_messages_and_never_sends_local_id_to_fork() {
        let dir = unique_temp_dir("revert-local-ids");
        let project_dir = dir.join("repo");
        fs::create_dir_all(&project_dir).unwrap();
        let store_path = dir.join("providers.json");

        let config = FakePiHarness::new()
            .preamble("FORK_COUNT=0")
            .on(
                "get_state",
                r#"if [ "$FORK_COUNT" -eq 0 ]; then
  printf '{"type":"response","id":"%s","command":"get_state","success":true,"data":{"id":"sess-live-1","name":"Live Session"}}\n' "$id"
else
  printf '{"type":"response","id":"%s","command":"get_state","success":true,"data":{"id":"sess-forked-%s","name":"Forked Real Session"}}\n' "$id" "$FORK_COUNT"
fi"#,
            )
            .reply(
                "get_fork_messages",
                r#"{"messages":[{"entryId":"srv-u1","role":"user","preview":"First real prompt","timestamp":"t1"},{"entryId":"srv-u2","role":"user","preview":"Second real prompt","timestamp":"t2"}]}"#,
            )
            .on(
                "get_messages",
                r#"if [ "$FORK_COUNT" -eq 1 ]; then
  printf '{"type":"response","id":"%s","command":"get_messages","success":true,"data":{"messages":[{"id":"srv-u1","role":"user","content":"First real prompt","timestamp":"t1"}]}}\n' "$id"
else
  printf '{"type":"response","id":"%s","command":"get_messages","success":true,"data":{"messages":[]}}\n' "$id"
fi"#,
            )
            .on(
                "fork",
                r#"eid=$(printf '%s\n' "$line" | sed -n 's/.*"entryId":"\([^"]*\)".*/\1/p')
case "$eid" in
  local-*|stream-*|msg-*) printf '{"type":"response","id":"%s","command":"fork","success":false,"error":"Invalid entry ID for forking"}\n' "$id" ;;
  srv-u2) FORK_COUNT=1; printf '{"type":"response","id":"%s","command":"fork","success":true,"data":{"text":"Second real prompt","cancelled":false}}\n' "$id" ;;
  srv-u1) FORK_COUNT=2; printf '{"type":"response","id":"%s","command":"fork","success":true,"data":{"text":"First real prompt","cancelled":false}}\n' "$id" ;;
  *) printf '{"type":"response","id":"%s","command":"fork","success":false,"error":"Unknown entry ID"}\n' "$id" ;;
esac"#,
            )
            .build_config(project_dir.clone());

        let state = PiAppState::with_config(project_dir.clone(), store_path, config);
        let sink: EventSink = Arc::new(|_| {});

        let rev2 = state
            .revert_turn_with_sink(
                Arc::clone(&sink),
                "local-2".to_string(),
                false,
                Some(1),
                Some("Second real prompt".to_string()),
            )
            .expect("local-2 must resolve to srv-u2 and succeed");
        assert_eq!(rev2.session.id, "sess-forked-1");
        assert_eq!(rev2.session.name, "Forked Real Session");
        assert_eq!(rev2.messages.len(), 1);
        assert_eq!(rev2.messages[0].id, "srv-u1");
        assert_eq!(rev2.restored_prompt.as_deref(), Some("Second real prompt"));

        let rev1 = state
            .revert_turn_with_sink(
                Arc::clone(&sink),
                "local-1".to_string(),
                false,
                None,
                Some("  First   real prompt  ".to_string()),
            )
            .expect("local-1 must resolve via prompt_text to srv-u1 and succeed");
        assert_eq!(rev1.session.id, "sess-forked-2");
        assert!(rev1.messages.is_empty());
        assert_eq!(rev1.restored_prompt.as_deref(), Some("First real prompt"));

        let err = state
            .revert_turn_with_sink(
                Arc::clone(&sink),
                "local-999".to_string(),
                false,
                None,
                None,
            )
            .unwrap_err();
        assert!(
            err.contains("Unable to resolve entry ID"),
            "unexpected error: {}",
            err
        );

        state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn chained_revert_resolves_entry_identity_and_compensates_when_pi_fails() {
        let env = crate::snapshots::tests::TestEnv::new("chained-revert-lineage", true);
        let dir = env.root.clone();
        let project_dir = env.project.clone();
        let code_file = project_dir.join("app.rs");
        fs::write(&code_file, "v0\n").unwrap();
        let secret_file = project_dir.join("secret.env");
        fs::write(&secret_file, "initial-secret\n").unwrap();

        let store_path = dir.join("providers.json");
        let config = FakePiHarness::new()
            .preamble("CUR_ID=\"sess-root\"\nFORK_SEQ=0\nROOT_TURNS=0\nCHILD_TURNS=0\nCHILD_VISIBLE=0")
            .on(
                "get_state",
                r#"printf '{"type":"response","id":"%s","command":"get_state","success":true,"data":{"id":"%s","name":"Live"}}\n' "$id" "$CUR_ID""#,
            )
            .reply("get_messages", r#"{"messages":[]}"#)
            .reply("get_available_models", r#"{"models":[]}"#)
            .reply("get_available_thinking_levels", r#"{"levels":["medium"]}"#)
            .reply("get_commands", r#"{"commands":[]}"#)
            .on(
                "prompt",
                r#"if printf '%s' "$line" | grep -q 'FAIL_THIS_PROMPT'; then
  printf '{"type":"response","id":"%s","command":"prompt","success":false,"error":"prompt rejected"}\n' "$id"
else
  if [ "$CUR_ID" = "sess-root" ]; then ROOT_TURNS=$((ROOT_TURNS + 1)); else CHILD_TURNS=$((CHILD_TURNS + 1)); fi
  printf '{"type":"response","id":"%s","command":"prompt","success":true}\n' "$id"
  printf '{"type":"agent_end","summary":"done"}\n'
fi"#,
            )
            .on(
                "get_fork_messages",
                r#"turns=''
if [ "$ROOT_TURNS" -ge 1 ]; then turns='{"entryId":"u-1","role":"user","preview":"Turn one"}'; fi
if [ "$CUR_ID" = "sess-root" ] && [ "$ROOT_TURNS" -ge 2 ]; then turns="$turns,{\"entryId\":\"u-2\",\"role\":\"user\",\"preview\":\"Turn two\"}"; fi
if [ "$CUR_ID" = "sess-fork-1" ] && [ "$CHILD_VISIBLE" = 1 ]; then turns="$turns,{\"entryId\":\"u-child\",\"role\":\"user\",\"preview\":\"Turn one\"}"; fi
printf '{"type":"response","id":"%s","command":"get_fork_messages","success":true,"data":{"messages":[%s]}}\n' "$id" "$turns"
if [ "$CHILD_TURNS" -ge 1 ]; then CHILD_VISIBLE=1; fi"#,
            )
            .on(
                "fork",
                r#"eid=$(printf '%s\n' "$line" | sed -n 's/.*"entryId":"\([^"]*\)".*/\1/p')
if [ -f ../reject-fork ]; then
  cat app.rs > ../observed-during-fork
  if [ -f ../conflict-during-fork ]; then printf 'changed during fork\n' > app.rs; fi
  printf '{"type":"response","id":"%s","command":"fork","success":false,"error":"Pi rejected fork"}\n' "$id"
  continue
fi
FORK_SEQ=$((FORK_SEQ + 1)); CUR_ID="sess-fork-$FORK_SEQ"
if [ "$eid" = "u-2" ]; then
  printf '{"type":"response","id":"%s","command":"fork","success":true,"data":{"text":"Turn two","cancelled":false}}\n' "$id"
else
  printf '{"type":"response","id":"%s","command":"fork","success":true,"data":{"text":"Turn one","cancelled":false}}\n' "$id"
fi"#,
            )
            .build_config(project_dir.clone());

        let state = PiAppState::with_config(project_dir.clone(), store_path, config);
        let (sink, settled_rx) = settled_sink();

        let boot = state.bootstrap_with_sink(Arc::clone(&sink)).unwrap();
        assert_eq!(boot.active_session_id, "sess-root");

        crate::snapshots::record_turn_checkpoint(
            &project_dir,
            "sess-foreign".into(),
            "u-1".into(),
            Some(0),
            "Turn one".into(),
            "1111111111111111111111111111111111111111".into(),
        )
        .unwrap();
        crate::snapshots::record_turn_checkpoint(
            &project_dir,
            "default-session".into(),
            "u-1".into(),
            Some(0),
            "Turn one".into(),
            "2222222222222222222222222222222222222222".into(),
        )
        .unwrap();

        assert!(state
            .prompt_with_sink(
                Arc::clone(&sink),
                "FAIL_THIS_PROMPT".to_string(),
                vec![],
                boot.active_project_id.clone(),
                "sess-root".to_string(),
            )
            .is_err());
        let checkpoints = load_checkpoint_store(&project_dir).unwrap().checkpoints;
        assert_eq!(checkpoints.len(), 2);
        assert_eq!(checkpoints[0].session_id, "sess-foreign");
        assert_eq!(checkpoints[1].session_id, "default-session");

        state
            .prompt_with_sink(
                Arc::clone(&sink),
                "Turn one".to_string(),
                vec![],
                boot.active_project_id.clone(),
                "sess-root".to_string(),
            )
            .unwrap();
        settled_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let checkpoints = load_checkpoint_store(&project_dir).unwrap().checkpoints;
        assert_eq!(checkpoints.len(), 3);
        assert_eq!(checkpoints[2].session_id, "sess-root");
        assert_eq!(checkpoints[2].entry_id, "u-1");

        fs::write(&code_file, "v1\n").unwrap();
        state
            .prompt_with_sink(
                Arc::clone(&sink),
                "Turn two".to_string(),
                vec![],
                boot.active_project_id.clone(),
                "sess-root".to_string(),
            )
            .unwrap();
        settled_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let checkpoints = load_checkpoint_store(&project_dir).unwrap().checkpoints;
        assert_eq!(checkpoints.len(), 4);
        assert_eq!(checkpoints[3].session_id, "sess-root");
        assert_eq!(checkpoints[3].entry_id, "u-2");

        fs::write(&code_file, "v2\n").unwrap();
        fs::write(dir.join("reject-fork"), "").unwrap();
        let err = state
            .revert_turn_with_sink(Arc::clone(&sink), "u-2".to_string(), true, None, None)
            .unwrap_err();
        assert!(err.contains("Pi rejected fork"), "{err}");
        assert_eq!(
            fs::read_to_string(dir.join("observed-during-fork")).unwrap(),
            "v1\n"
        );
        assert_eq!(fs::read_to_string(&code_file).unwrap(), "v2\n");
        assert!(state.redo_revert_with_sink().is_err());

        fs::write(dir.join("conflict-during-fork"), "").unwrap();
        let err = state
            .revert_turn_with_sink(Arc::clone(&sink), "u-2".to_string(), true, None, None)
            .unwrap_err();
        assert!(
            err.contains("Pi rejected fork") && err.contains("stale redo"),
            "{err}"
        );
        assert_eq!(
            fs::read_to_string(&code_file).unwrap(),
            "changed during fork\n"
        );
        assert!(state.redo_revert_with_sink().is_err());
        fs::remove_file(dir.join("reject-fork")).unwrap();
        fs::remove_file(dir.join("conflict-during-fork")).unwrap();
        fs::write(&code_file, "v2\n").unwrap();
        let rev_t2 = state
            .revert_turn_with_sink(Arc::clone(&sink), "u-2".to_string(), true, None, None)
            .unwrap();
        assert!(rev_t2.code_reverted);
        assert_eq!(rev_t2.session.id, "sess-fork-1");
        assert_eq!(fs::read_to_string(&code_file).unwrap(), "v1\n");

        fs::write(project_dir.join(".gitignore"), "secret.env\n").unwrap();
        fs::write(&secret_file, "edited-secret\n").unwrap();
        let err = state
            .revert_turn_with_sink(Arc::clone(&sink), "u-1".to_string(), true, None, None)
            .unwrap_err();
        assert!(err.contains("preflight collision"), "unexpected err: {err}");
        assert_eq!(
            state.inner.active_session_id.lock().unwrap().as_deref(),
            Some("sess-fork-1")
        );
        assert_eq!(fs::read_to_string(&secret_file).unwrap(), "edited-secret\n");
        assert_eq!(fs::read_to_string(&code_file).unwrap(), "v1\n");

        fs::remove_file(project_dir.join(".gitignore")).unwrap();
        fs::write(&code_file, "child-before\n").unwrap();
        state
            .prompt_with_sink(
                Arc::clone(&sink),
                "Turn one".to_string(),
                vec![],
                boot.active_project_id.clone(),
                "sess-fork-1".to_string(),
            )
            .unwrap();
        settled_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        fs::write(&code_file, "child-after\n").unwrap();

        let ambiguous = state
            .revert_turn_with_sink(
                Arc::clone(&sink),
                "local-1".to_string(),
                true,
                None,
                Some("Turn one".to_string()),
            )
            .unwrap_err();
        assert!(ambiguous.contains("Unable to resolve entry ID"));
        assert_eq!(fs::read_to_string(&code_file).unwrap(), "child-after\n");

        let project_store = crate::snapshots::load_checkpoint_store(&project_dir).unwrap();
        let mut legacy = project_store.clone();
        for (index, checkpoint) in legacy.checkpoints.iter_mut().enumerate() {
            if matches!(checkpoint.entry_id.as_str(), "u-1" | "u-child") {
                checkpoint.entry_id = format!("turn-{}", index + 1);
                checkpoint.turn_index = Some(0);
            }
        }
        crate::snapshots::save_checkpoint_store(&project_dir, &legacy).unwrap();
        let err = state
            .revert_turn_with_sink(Arc::clone(&sink), "u-1".to_string(), true, None, None)
            .unwrap_err();
        assert!(err.contains("older code snapshot"));
        assert_eq!(fs::read_to_string(&code_file).unwrap(), "child-after\n");

        crate::snapshots::save_checkpoint_store(&project_dir, &project_store).unwrap();
        let rev_t1 = state
            .revert_turn_with_sink(Arc::clone(&sink), "u-1".to_string(), true, None, None)
            .unwrap();
        assert!(rev_t1.code_reverted);
        assert_eq!(rev_t1.session.id, "sess-fork-2");
        assert_eq!(fs::read_to_string(&code_file).unwrap(), "v0\n");

        state.shutdown();
    }

    #[test]
    fn redo_revert_rejects_while_supervisor_is_streaming() {
        let dir = unique_temp_dir("redo-revert-streaming");
        let store_path = dir.join("providers.json");
        let config = FakePiHarness::new()
            .preamble(r#"CUR_ID="s-stream""#)
            .on(
                "get_state",
                r#"printf '{"type":"response","id":"%s","command":"get_state","success":true,"data":{"sessionId":"%s"}}\n' "$id" "$CUR_ID""#,
            )
            .reply("get_messages", r#"{"messages":[]}"#)
            .on(
                "new_session",
                r#"CUR_ID="s-new"
printf '{"type":"response","id":"%s","command":"new_session","success":true,"data":{"cancelled":false}}\n' "$id""#,
            )
            .build_config(dir.clone());
        let state = PiAppState::with_config(dir.clone(), store_path, config);
        let sink: EventSink = Arc::new(|_| {});
        let sup = state
            .ensure_supervisor_with_sink(Arc::clone(&sink))
            .unwrap();
        sup.rpc(PiRpcCommand::Prompt {
            message: "still streaming".into(),
            images: vec![],
        })
        .unwrap();
        assert!(!sup.activity().is_idle());

        let err = state.redo_revert_with_sink().unwrap_err();
        assert!(err.contains("Wait for the active chat to finish"), "{err}");

        let switched = state
            .new_session_with_sink(sink, None, None)
            .expect("creating a new chat while streaming must succeed")
            .expect("new session should be confirmed");
        assert_eq!(switched.session.id, "s-new");
        assert!(sup.is_alive(), "background streaming chat must stay alive");

        state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_session_refuses_unregistered_project_local_session_file() {
        let dir = unique_temp_dir("del-unreg");
        let registered_proj = dir.join("registered");
        let unregistered_proj = dir.join("unregistered");
        let unreg_sessions = unregistered_proj.join(".pi").join("sessions");
        fs::create_dir_all(&registered_proj).unwrap();
        fs::create_dir_all(&unreg_sessions).unwrap();
        let victim_file = unreg_sessions.join("victim.jsonl");
        fs::write(&victim_file, "{}\n").unwrap();

        let store_path = dir.join("providers.json");
        let victim_escaped = victim_file.to_string_lossy().replace('\\', "/");
        let config = FakePiHarness::new()
            .preamble(format!("cur_id=\"victim-sess\"\ncur_file=\"{victim_escaped}\""))
            .on(
                "get_state",
                r#"printf '{"type":"response","id":"%s","command":"get_state","success":true,"data":{"sessionId":"%s","sessionFile":"%s","sessionName":"Test"}}\n' "$id" "$cur_id" "$cur_file""#,
            )
            .on(
                "new_session",
                "cur_id=\"fresh-sess\"; cur_file=\"\"\nprintf '{\"type\":\"response\",\"id\":\"%s\",\"command\":\"new_session\",\"success\":true,\"data\":{\"cancelled\":false}}\\n' \"$id\"",
            )
            .build_config(registered_proj.clone());

        let state = PiAppState::with_config(registered_proj.clone(), store_path, config);
        let sink: EventSink = Arc::new(|_| {});
        let err = state
            .delete_session_with_sink(sink, "victim-sess".to_string())
            .unwrap_err();
        assert!(
            err.contains("refusing to delete file outside Pi sessions directory"),
            "{err}"
        );
        assert!(
            victim_file.exists(),
            "unregistered project session file must not be deleted"
        );

        state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn provider_reload_while_connected_recycles_transparently_without_wedging() {
        let dir = unique_temp_dir("provider-reload");
        let other = dir.join("other");
        fs::create_dir(&other).unwrap();
        let store_path = dir.join("providers.json");
        let providers_dump = dir.join("providers_env.log");
        let session_file = dir.join("s-1.jsonl");
        fs::write(
            &session_file,
            "{\"type\":\"session\",\"id\":\"s-1\",\"timestamp\":\"2026-01-01T00:00:00Z\"}\n",
        )
        .unwrap();
        let session_file_str = session_file.to_string_lossy().replace('\\', "/");

        let config = FakePiHarness::new()
            .preamble(format!(
                "printf '%s\\n' \"$VERITY_DESKTOP_PROVIDERS\" >> \"{}\"\nif [ \"$VERITY_DESKTOP_PROVIDERS\" = \"[]\" ]; then CUR_ID=\"s-1\"; CUR_PATH=\"{}\"; else CUR_ID=\"s-2\"; CUR_PATH=\"\"; fi\nif [ -f fresh-session ]; then CUR_ID=\"s-3\"; fi",
                providers_dump.display(),
                session_file_str
            ))
            .on(
                "get_state",
                r#"printf '{"type":"response","id":"%s","command":"get_state","success":true,"data":{"sessionId":"%s","sessionName":"Main","sessionPath":"%s"}}\n' "$id" "$CUR_ID" "$CUR_PATH""#,
            )
            .on(
                "switch_session",
                r#"CUR_PATH=$(printf '%s\n' "$line" | sed -n 's/.*"sessionPath":"\([^"]*\)".*/\1/p')
case "$CUR_PATH" in *s-1.jsonl) CUR_ID="s-1" ;; esac
printf '{"type":"response","id":"%s","command":"switch_session","success":true,"data":{"cancelled":false}}\n' "$id""#,
            )
            .reply("get_messages", r#"{"messages":[]}"#)
            .on(
                "get_session_stats",
                r#"printf '{"type":"response","id":"%s","command":"get_session_stats","success":true,"data":{"sessionId":"%s"}}\n' "$id" "$CUR_ID""#,
            )
            .reply("prompt", r#"{"disposition":"started"}"#)
            .reply("bash", r#"{"exitCode":0}"#)
            .build_config(dir.clone());

        let state = PiAppState::with_config(dir.clone(), store_path.clone(), config);
        state
            .update_projects(|registry| {
                registry.add_project(&other)?;
                registry.set_active_project(&dir)?;
                Ok(false)
            })
            .unwrap();
        let (tx, rx) = mpsc::channel();
        state.stream().emit = Some(Arc::new(move |event| {
            let _ = tx.send(event);
        }));

        let bootstrap = connect_workspace(&state).unwrap();
        assert!(matches!(state.stream().phase, WorkspacePhase::Connected));
        let sup1 = state.live_supervisor().expect("initial live supervisor");

        save_provider(
            &store_path,
            provider_input(
                "custom-p1",
                "Custom P1",
                "openai-completions",
                "https://api.example.com/v1",
                &["model-x"],
                Some("sk-secret"),
            ),
        );

        state.notify_providers_changed();
        assert!(!state.has_live_supervisor());

        let (admitted, wait_for_admission) = mpsc::channel();
        let (dispatch, wait_for_dispatch) = mpsc::channel();
        let reader = state.clone();
        let reading = std::thread::spawn(move || {
            reader.workspace_request_with_supervisor(1, |owner, sink| {
                admitted.send(()).unwrap();
                wait_for_dispatch.recv().unwrap();
                reader.get_session_stats_on_supervisor(Some(owner.child), sink)
            })
        });
        wait_for_admission
            .recv_timeout(Duration::from_secs(5))
            .unwrap();
        state
            .workspace_request(1, |sink| {
                state.prompt_with_sink(
                    sink,
                    "hello after reload".to_string(),
                    Vec::new(),
                    bootstrap.active_project_id.clone(),
                    "s-1".to_string(),
                )
            })
            .expect("prompt targeting s-1 must succeed on the replacement child");

        let lines: Vec<String> = fs::read_to_string(&providers_dump)
            .unwrap()
            .lines()
            .map(ToString::to_string)
            .collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], "[]");
        assert!(lines[1].contains("custom-p1"));
        assert!(lines[1].contains("model-x"));
        assert!(!lines[1].contains("sk-secret"));
        assert!(matches!(state.stream().phase, WorkspacePhase::Connected));
        assert!(!Arc::ptr_eq(&sup1, &state.live_supervisor().unwrap()));

        let next = state
            .workspace_switch(
                1,
                |sink| state.switch_project_with_sink(sink, other.to_string_lossy().into_owned()),
                |data| Some(Some(data.clone())),
            )
            .unwrap();
        assert_eq!(next.active_session_id, "s-2");
        dispatch.send(()).unwrap();
        assert_eq!(reading.join().unwrap().unwrap()["sessionId"], "s-1");

        fs::write(other.join("fresh-session"), "").unwrap();
        state.notify_providers_changed();
        let stats = |generation| {
            state.workspace_request_with_supervisor(generation, |owner, sink| {
                state.get_session_stats_on_supervisor(Some(owner.child), sink)
            })
        };
        assert_eq!(stats(2).unwrap_err(), "StaleGeneration");
        let published = rx
            .try_iter()
            .find(|event| {
                event["kind"] == "workspace" && event["payload"]["data"]["activeSessionId"] == "s-3"
            })
            .unwrap();
        assert_eq!(published["generation"], "3");
        assert_eq!(stats(3).unwrap()["sessionId"], "s-3");

        let hold_bash = |command: &'static str| {
            let (ready, wait_for_result) = mpsc::channel();
            let (release, wait_for_release) = mpsc::channel();
            let runner = state.clone();
            let task = std::thread::spawn(move || {
                runner.workspace_bash_with(3, command.into(), |child, sink, command| {
                    let result = runner.bash_on_supervisor(Some(child), sink, command, true);
                    ready.send(()).unwrap();
                    wait_for_release
                        .recv_timeout(Duration::from_secs(5))
                        .unwrap();
                    result
                })
            });
            wait_for_result
                .recv_timeout(Duration::from_secs(5))
                .unwrap();
            (release, task)
        };
        let (finish_old, old_bash) = hold_bash("old");
        state.notify_providers_changed();
        assert_eq!(stats(3).unwrap()["sessionId"], "s-3");
        let (finish_new, new_bash) = hold_bash("new");
        finish_old.send(()).unwrap();
        old_bash.join().unwrap().unwrap();
        let overlapping = state.workspace_bash(3, "overlapping".into(), true);
        finish_new.send(()).unwrap();
        new_bash.join().unwrap().unwrap();
        let events: Vec<_> = rx
            .try_iter()
            .filter(|event| {
                event["kind"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("bash_"))
            })
            .collect();
        let kinds: Vec<_> = events
            .iter()
            .map(|event| event["kind"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            [
                "bash_started",
                "bash_aborted",
                "bash_started",
                "bash_finished"
            ]
        );
        assert!(events.iter().all(|event| event["generation"] == "3"));
        assert_eq!(events[3]["payload"]["command"], "new");
        assert_eq!(overlapping.unwrap_err(), "Bash is already running.");

        state.notify_providers_changed();
        fs::rename(&other, dir.join("unavailable")).unwrap();
        assert_eq!(
            state
                .workspace_set_thinking_level(3, ThinkingLevel::High)
                .unwrap(),
            ThinkingLevel::High
        );
        assert_eq!(
            state
                .workspace_set_model(3, "custom-p1".into(), "model-x".into())
                .unwrap()
                .model_id,
            "model-x"
        );
        assert_eq!(
            state
                .workspace_set_thinking_level(2, ThinkingLevel::Low)
                .unwrap_err(),
            "StaleGeneration"
        );
        assert!(state.live_supervisor().is_none());
        let prefs = state.prefs();
        assert!(prefs.model_pending_sync);
        assert!(prefs.thinking_level_pending_sync);
        assert_eq!(prefs.thinking_level, ThinkingLevel::High);
        drop(prefs);

        state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn answer_workspace_dialog_does_not_deadlock_while_supervisor_transition_locked() {
        let dir = unique_temp_dir("dialog-lock");
        let store_path = dir.join("providers.json");

        let config = FakePiHarness::new()
            .reply("get_state", r#"{"sessionId":"s-dlg","sessionName":"Dlg"}"#)
            .reply("get_messages", r#"{"messages":[]}"#)
            .on(
                "get_session_stats",
                r#"printf '{"type":"extension_ui_request","id":"dlg-drain","method":"confirm","title":"Cancel?"}\n'
      printf '{"type":"response","id":"%s","command":"get_session_stats","success":true,"data":{}}\n' "$id""#,
            )
            .on("extension_ui_response", ":")
            .build_config(dir.clone());

        let state = PiAppState::with_config(dir.clone(), store_path, config);
        let (dlg_tx, dlg_rx) = mpsc::channel();
        state.stream().emit = Some(Arc::new(move |event| {
            if event["kind"] == "pi" && event["payload"]["type"] == "extension_ui_request" {
                if let Some(id) = event["payload"]["id"].as_str() {
                    let _ = dlg_tx.send(id.to_string());
                }
            }
        }));

        connect_workspace(&state).unwrap();
        state
            .workspace_request(1, |sink| state.get_session_stats_on_supervisor(None, sink))
            .unwrap();
        let dialog_id = dlg_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("expected routed extension_ui_request");

        let _hold = state.inner.supervisor_transition.lock().unwrap();
        let worker_state = state.clone();
        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let res =
                worker_state.answer_workspace_dialog(1, dialog_id, ExtensionUiAnswer::Cancelled);
            let _ = done_tx.send(res);
        });
        let answer_res = done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("answer_workspace_dialog deadlocked on supervisor_transition");
        assert!(answer_res.is_ok(), "{answer_res:?}");
        drop(_hold);

        state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn capture_snapshot_failure_does_not_block_sending_prompt() {
        let dir = unique_temp_dir("snapshot-fail");
        let proj = dir.join("project");
        fs::create_dir_all(&proj).unwrap();
        let store_path = dir.join("providers.json");

        let shadow = crate::snapshots::shadow_git_dir_for_project(&proj);
        fs::create_dir_all(&shadow).unwrap();
        fs::write(shadow.join("objects"), "not a directory").unwrap();
        assert!(
            capture_snapshot(&proj).is_err(),
            "test precondition: capture_snapshot must fail"
        );

        let config = FakePiHarness::new()
            .reply(
                "get_state",
                r#"{"sessionId":"s-snap","sessionName":"Snap"}"#,
            )
            .reply("prompt", "{}")
            .build_config(proj.clone());

        let state = PiAppState::with_config(proj.clone(), store_path, config);
        let project_id = project_from_path(&proj).id;
        let sink: EventSink = Arc::new(|_| {});

        state
            .prompt_with_sink(
                sink,
                "hello despite snapshot error".to_string(),
                vec![],
                project_id,
                "s-snap".to_string(),
            )
            .expect("routine capture_snapshot failure must not block sending prompts");

        state.shutdown();
        let _ = fs::remove_dir_all(&shadow);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn next_untitled_session_name_is_deterministic_and_preserves_existing_titles() {
        let cases: &[(&[&str], &str)] = &[
            (&[], "Untitled"),
            (&["Fix auth", "Release notes"], "Untitled"),
            (&["Untitled"], "Untitled 2"),
            (&["untitled", "UNTITLED 2"], "Untitled 3"),
            (&["  Untitled  ", "Untitled 3"], "Untitled 2"),
            (&["Untitled", "Untitled 2", "Untitled 3"], "Untitled 4"),
        ];
        for (existing, expected) in cases {
            let names: Vec<String> = existing.iter().map(|s| (*s).to_string()).collect();
            assert_eq!(
                next_untitled_session_name(&names),
                *expected,
                "existing={existing:?}"
            );
        }

        let existing = vec![
            PiSessionSummary {
                id: "s-named".to_string(),
                project_id: "proj-1".to_string(),
                name: "Existing Title".to_string(),
                path: "/tmp/s-named.jsonl".to_string(),
                updated_at: "2026-12-03T00:00:00Z".to_string(),
                message_count: 2,
                parent_session_id: None,
                archived: false,
            },
            PiSessionSummary {
                id: "s-untitled".to_string(),
                project_id: "proj-1".to_string(),
                name: "Untitled".to_string(),
                path: "/tmp/s-untitled.jsonl".to_string(),
                updated_at: "2026-12-03T00:00:00Z".to_string(),
                message_count: 0,
                parent_session_id: None,
                archived: false,
            },
        ];
        assert_eq!(
            resolve_fallback_session_name(&existing, "proj-1", "s-named", "/tmp/s-named.jsonl"),
            "Existing Title"
        );
        assert_eq!(
            resolve_fallback_session_name(&existing, "proj-1", "s-brand-new", ""),
            "Untitled 2"
        );
    }

    #[test]
    fn concurrent_switch_and_new_session_succeed_while_streaming_and_tag_session_id() {
        let dir = unique_temp_dir("concurrent-stream-switch");
        let sessions_dir = dir.join(".pi").join("sessions");
        fs::create_dir_all(&sessions_dir).unwrap();
        let canon = fs::canonicalize(&dir).unwrap();
        let s1_path = write_session_file(
            &sessions_dir,
            "s1.jsonl",
            "s-1",
            "First Chat",
            "2026-12-03T00:00:00Z",
            &canon,
        );
        let s1_escaped = s1_path.to_string_lossy().replace('\\', "/");

        let config = FakePiHarness::new()
            .preamble(format!("CUR_ID=\"s-1\"\nCUR_PATH=\"{s1_escaped}\""))
            .on(
                "get_state",
                r#"printf '{"type":"response","id":"%s","command":"get_state","success":true,"data":{"sessionId":"%s","sessionPath":"%s"}}\n' "$id" "$CUR_ID" "$CUR_PATH""#,
            )
            .reply("get_messages", r#"{"messages":[]}"#)
            .on(
                "new_session",
                r#"CUR_ID="s-2"; CUR_PATH=""
printf '{"type":"response","id":"%s","command":"new_session","success":true,"data":{"cancelled":false}}\n' "$id""#,
            )
            .on(
                "prompt",
                r#"printf '{"type":"response","id":"%s","command":"prompt","success":true,"data":{"disposition":"started"}}\n' "$id"
printf '{"type":"agent_start"}\n'"#,
            )
            .build_config(canon.clone());

        let state = PiAppState::with_config(canon.clone(), dir.join("providers.json"), config);
        let (tx, rx) = mpsc::channel();
        state.stream().emit = Some(Arc::new(move |event| {
            let _ = tx.send(event);
        }));

        let boot = connect_workspace(&state).unwrap();
        assert_eq!(boot.active_session_id, "s-1");
        assert_eq!(
            boot.sessions.iter().find(|s| s.id == "s-1").unwrap().name,
            "First Chat"
        );
        let sup_s1 = state.live_supervisor().expect("s-1 supervisor live");

        state
            .workspace_request(1, |sink| {
                state.prompt_with_sink(
                    sink,
                    "long task".to_string(),
                    vec![],
                    boot.active_project_id.clone(),
                    "s-1".to_string(),
                )
            })
            .unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut saw_tagged_pi_event = false;
        while std::time::Instant::now() < deadline {
            if let Ok(ev) = rx.recv_timeout(Duration::from_millis(50)) {
                if ev["kind"] == "pi" && ev["sessionId"] == "s-1" {
                    assert_eq!(ev["payload"]["sessionId"], "s-1");
                    saw_tagged_pi_event = true;
                    break;
                }
            }
        }
        assert!(
            saw_tagged_pi_event,
            "expected pi event tagged with sessionId"
        );
        assert!(!sup_s1.activity().is_idle());

        let created = state
            .workspace_switch(
                1,
                |sink| state.new_session_with_sink(sink, None, None),
                |result| result.as_ref().map(|_| None),
            )
            .expect("new session while streaming must not block")
            .expect("new session confirmed");
        assert_eq!(created.session.id, "s-2");
        assert_eq!(created.session.name, "Untitled");
        assert!(sup_s1.is_alive(), "s-1 must keep running in background");
        assert!(!sup_s1.activity().is_idle());

        let resumed = state
            .workspace_switch(
                2,
                |sink| {
                    state.switch_session_with_sink(
                        sink,
                        boot.active_project_id.clone(),
                        "s-1".to_string(),
                    )
                },
                |result| result.as_ref().map(|_| None),
            )
            .expect("switching back to streaming chat must succeed")
            .expect("s-1 confirmed");
        assert_eq!(resumed.session.id, "s-1");
        let current = state.live_supervisor().expect("resumed supervisor");
        assert!(
            Arc::ptr_eq(&sup_s1, &current),
            "must reuse pooled s-1 child"
        );

        state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_delete_evicts_only_target_session_handle_without_blocking_active_stream() {
        let dir = unique_temp_dir("safe-delete-multichat");
        let sessions_dir = dir.join(".pi").join("sessions");
        fs::create_dir_all(&sessions_dir).unwrap();
        let canon = fs::canonicalize(&dir).unwrap();
        let proj_id = project_from_path(&canon).id;

        let active_path = write_session_file(
            &sessions_dir,
            "active.jsonl",
            "s-active",
            "Active Chat",
            "2026-12-03T00:00:00Z",
            &canon,
        );
        let bg_path = write_session_file(
            &sessions_dir,
            "bg.jsonl",
            "s-bg",
            "Background Chat",
            "2026-12-03T00:00:00Z",
            &canon,
        );
        let bg_escaped = bg_path.to_string_lossy().replace('\\', "/");

        let config = FakePiHarness::new()
            .preamble(format!("CUR_ID=\"s-bg\"\nCUR_PATH=\"{bg_escaped}\""))
            .on(
                "get_state",
                r#"printf '{"type":"response","id":"%s","command":"get_state","success":true,"data":{"sessionId":"%s","sessionPath":"%s"}}\n' "$id" "$CUR_ID" "$CUR_PATH""#,
            )
            .reply("get_messages", r#"{"messages":[]}"#)
            .on(
                "switch_session",
                r#"CUR_PATH=$(printf '%s\n' "$line" | sed -n 's/.*"sessionPath":"\([^"]*\)".*/\1/p')
case "$CUR_PATH" in *active.jsonl) CUR_ID="s-active" ;; *bg.jsonl) CUR_ID="s-bg" ;; *) CUR_ID="s-other" ;; esac
printf '{"type":"response","id":"%s","command":"switch_session","success":true,"data":{"cancelled":false}}\n' "$id""#,
            )
            .build_config(canon.clone());

        let state = PiAppState::with_config(canon.clone(), dir.join("providers.json"), config);
        let sink: EventSink = Arc::new(|_| {});

        let boot_bg = state.bootstrap_with_sink(Arc::clone(&sink)).unwrap();
        assert_eq!(boot_bg.active_session_id, "s-bg");
        let sup_bg = state.live_supervisor().expect("s-bg live");

        let switched = state
            .switch_session_with_sink(Arc::clone(&sink), proj_id.clone(), "s-active".to_string())
            .unwrap()
            .unwrap();
        assert_eq!(switched.session.id, "s-active");
        let sup_active = state.live_supervisor().expect("s-active live");
        assert!(!Arc::ptr_eq(&sup_bg, &sup_active));

        sup_active
            .rpc(PiRpcCommand::Prompt {
                message: "streaming".into(),
                images: vec![],
            })
            .unwrap();
        assert!(!sup_active.activity().is_idle());

        let after_bg_delete = state
            .delete_session_with_sink(Arc::clone(&sink), "s-bg".to_string())
            .expect("deleting non-active session while active streams must succeed");
        assert!(!bg_path.exists(), "bg.jsonl must be removed");
        assert_eq!(sup_bg.shutdown_status(), ShutdownState::Stopped);
        assert!(sup_active.is_alive() && !sup_active.activity().is_idle());
        assert_eq!(after_bg_delete.active_session_id, "s-active");

        let after_active_delete = state
            .delete_session_with_sink(sink, "s-active".to_string())
            .expect("deleting streaming active session must close handle and unlink");
        assert!(!active_path.exists(), "active.jsonl must be removed");
        assert_eq!(sup_active.shutdown_status(), ShutdownState::Stopped);
        assert!(
            after_active_delete
                .sessions
                .iter()
                .any(|s| s.id == after_active_delete.active_session_id && s.name == "Untitled"),
            "fresh replacement session should use Untitled fallback"
        );

        state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn workspace_stream_attaches_session_id_for_active_and_background_sessions() {
        let emitted: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let emitted_clone = Arc::clone(&emitted);
        let mut stream = WorkspaceStream::default();
        stream.emit = Some(Arc::new(move |val| {
            emitted_clone.lock().unwrap().push(val);
        }));
        stream.phase = WorkspacePhase::Connected;
        stream.promote(1);
        stream.bind_source_session(1, "sess-active");
        stream.bind_source_session(2, "sess-bg");

        stream.forward(
            1,
            PiUiEvent::AgentStart {
                raw_json: r#"{"type":"agent_start"}"#.to_string(),
            },
        );
        stream.forward(
            2,
            PiUiEvent::AgentStart {
                raw_json: r#"{"type":"agent_start"}"#.to_string(),
            },
        );

        let events = emitted.lock().unwrap();
        assert_eq!(events.len(), 2);
        for (ev, expected_sid) in events.iter().zip(["sess-active", "sess-bg"]) {
            assert_eq!(ev["kind"], "pi");
            assert_eq!(ev["sessionId"], expected_sid);
            assert_eq!(ev["payload"]["sessionId"], expected_sid);
        }
    }

    #[test]
    fn bootstrap_or_reconnect_respawns_after_process_exited_with_zero_expected_generation() {
        let dir = unique_temp_dir("reconnect_respawn");
        fs::create_dir_all(&dir).unwrap();
        let canon = fs::canonicalize(&dir).unwrap();

        let config = FakePiHarness::new()
            .reply(
                "get_state",
                r#"{"sessionId":"s-reconnected","sessionName":"Main"}"#,
            )
            .reply("get_messages", r#"{"messages":[]}"#)
            .reply("get_available_models", r#"{"models":[]}"#)
            .reply("get_available_thinking_levels", r#"{"levels":["medium"]}"#)
            .reply("get_commands", r#"{"commands":[]}"#)
            .build_config(canon.clone());

        let state = PiAppState::with_config(canon.clone(), dir.join("providers.json"), config);
        let emitted: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let emitted_clone = Arc::clone(&emitted);
        let emitter: WorkspaceEmitter = Arc::new(move |val| {
            emitted_clone.lock().unwrap().push(val);
        });

        state
            .bootstrap_or_reconnect(Arc::clone(&emitter), 0)
            .expect("initial bootstrap");
        assert!(matches!(state.stream().phase, WorkspacePhase::Connected));
        let gen1 = state.stream().generation;
        assert!(gen1 > 0);

        let active_src = state.stream().active_source.expect("active source");
        state.live_supervisor().expect("live supervisor").shutdown();
        state.stream().forward(
            active_src,
            PiUiEvent::ProcessExited {
                exit_code: Some(1),
                stderr_tail: None,
            },
        );
        assert!(matches!(state.stream().phase, WorkspacePhase::Disconnected));
        assert!(state.stream().active_source.is_none());

        state
            .bootstrap_or_reconnect(emitter, 0)
            .expect("reconnect after ProcessExited must succeed");
        assert!(matches!(state.stream().phase, WorkspacePhase::Connected));
        assert!(state.stream().active_source.is_some());
        assert!(state.stream().generation > gen1);

        state.shutdown();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn local_path_spec_parsing_and_classification_enforces_safety_boundary() {
        let home = Path::new("/Users/tester");
        let valid_cases = [
            (
                "file:///C:/Users/tester/My%20Repo/mod.rs#L42",
                "C:/Users/tester/My Repo/mod.rs",
            ),
            ("file://localhost/tmp/report.md", "/tmp/report.md"),
            (
                "C:%5CUsers%5Ctester%5Cfoo.rs:12:4",
                "C:\\Users\\tester\\foo.rs",
            ),
            (
                "crates/verity-core/src/url.rs:355",
                "crates/verity-core/src/url.rs",
            ),
            ("README.md:10", "README.md"),
            ("~/docs/plan.md", "/Users/tester/docs/plan.md"),
        ];
        for (raw, expected) in valid_cases {
            let parsed = parse_local_path_spec(raw, Some(home))
                .unwrap_or_else(|e| panic!("expected {raw} to parse, got {e}"));
            assert_eq!(parsed, PathBuf::from(expected), "case: {raw}");
        }

        for rejected in [
            "",
            "file://evil.example/share/a.txt",
            "\\\\evil.example\\share\\a.txt",
            "//evil.example/share/a.txt",
            "javascript:alert(1)",
            "ms-msdt:/id",
            "foo%00bar.txt",
        ] {
            assert!(
                parse_local_path_spec(rejected, Some(home)).is_err(),
                "expected rejection for {rejected}"
            );
        }

        let dir = crate::fs_util::unique_temp_dir("local-open-test");
        let md = dir.join("notes.md");
        let js = dir.join("script.js");
        let exe = dir.join("tool.exe");
        fs::write(&md, "# ok").unwrap();
        fs::write(&js, "console.log(1)").unwrap();
        fs::write(&exe, "bin").unwrap();

        assert!(matches!(
            resolve_local_open_target(".", Some(dir.to_str().unwrap())).unwrap(),
            LocalOpenAction::OpenDirectory(_)
        ));
        assert!(matches!(
            resolve_local_open_target("notes.md:1", Some(dir.to_str().unwrap())).unwrap(),
            LocalOpenAction::OpenFile(_)
        ));
        assert!(matches!(
            resolve_local_open_target("script.js", Some(dir.to_str().unwrap())).unwrap(),
            LocalOpenAction::RevealInExplorer(_)
        ));
        assert!(matches!(
            resolve_local_open_target("tool.exe", Some(dir.to_str().unwrap())).unwrap(),
            LocalOpenAction::RevealInExplorer(_)
        ));
        assert!(resolve_local_open_target("missing.md", Some(dir.to_str().unwrap())).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
