use crate::pi_ipc::{run_blocking, PiAppState};
use crate::pi_session::TrackedDelegationSummary;
use crate::projects::{normalize_project_path, validate_project_dir};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::State;
use verity_core::delegation::{DelegationRequest, DelegationResult};
use verity_core::{TaskId, VerdictStatus};
use verity_runtime::delegation::{self, DelegateOptions};
use verity_runtime::handoff::RunLog;
use verity_runtime::orchestrator::{
    approve_and_merge, load_handoff, verifier_kind_str, MergeResult, PersistedHandoff,
};

type DelegationTokens = HashMap<(String, String), Arc<AtomicBool>>;

const DELEGATION_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

fn normalize_delegation_key(repo_path: &str, task_id: &str) -> (String, String) {
    let norm_repo = normalize_project_path(Path::new(repo_path.trim()))
        .to_string_lossy()
        .into_owned();
    (norm_repo, task_id.trim().to_string())
}

#[derive(Clone, Default)]
pub struct ActiveDelegations {
    tasks: Arc<Mutex<DelegationTokens>>,
    closing: Arc<AtomicBool>,
}

impl ActiveDelegations {
    pub fn shutdown(&self) {
        self.shutdown_with_timeout(DELEGATION_SHUTDOWN_TIMEOUT);
    }

    fn shutdown_with_timeout(&self, timeout: Duration) {
        self.closing.store(true, Ordering::Release);
        let deadline = Instant::now() + timeout;
        loop {
            {
                let tasks = self.tasks.lock().unwrap_or_else(|p| p.into_inner());
                if tasks.is_empty() {
                    break;
                }
                for token in tasks.values() {
                    token.store(true, Ordering::Release);
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

struct ActiveDelegation {
    active: ActiveDelegations,
    key: (String, String),
}

impl Drop for ActiveDelegation {
    fn drop(&mut self) {
        self.active
            .tasks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&self.key);
    }
}

const MAX_HANDOFF_DIFF_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HygieneViolationView {
    pub rule: String,
    pub path: String,
    pub line: usize,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerdictView {
    pub status: String,
    pub reason: String,
    pub checks_passed: usize,
    pub probes_satisfied: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandoffView {
    pub task_id: String,
    pub base_commit: String,
    pub verifier: String,
    pub candidate_commit: String,
    pub changed_paths: Vec<String>,
    pub extracted_spec: String,
    pub back_translation: Option<String>,
    pub hygiene_clean: bool,
    pub hygiene_violations: Vec<HygieneViolationView>,
    pub verdict: VerdictView,
    pub spec_digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_text: Option<String>,
}

fn truncate_diff_text(raw: &str, max_bytes: usize) -> String {
    if raw.len() <= max_bytes {
        return raw.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !raw.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n\n... [diff truncated at {} bytes; total {} bytes]",
        &raw[..end],
        end,
        raw.len()
    )
}

fn compute_handoff_diff(
    repo_dir: &Path,
    base_commit: &str,
    candidate_commit: &str,
) -> Option<String> {
    let base = base_commit.trim();
    let candidate = candidate_commit.trim();
    if base.is_empty() || candidate.is_empty() {
        return None;
    }
    let range = format!("{base}..{candidate}");
    let output = verity_runtime::git::run_git(repo_dir, &["diff", "--no-color", &range]).ok()?;
    if !output.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    if raw.is_empty() {
        return None;
    }
    Some(truncate_diff_text(&raw, MAX_HANDOFF_DIFF_BYTES))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeResponse {
    pub status: String,
    pub commit: Option<String>,
    pub already_merged: bool,
    pub conflicts: Vec<String>,
}

fn verdict_status_str(status: VerdictStatus) -> &'static str {
    match status {
        VerdictStatus::Pass => "pass",
        VerdictStatus::Counterexample => "counterexample",
        VerdictStatus::Inconclusive => "inconclusive",
        VerdictStatus::InvalidReport => "invalid_report",
    }
}

impl From<PersistedHandoff> for HandoffView {
    fn from(record: PersistedHandoff) -> Self {
        let h = record.handoff;
        let hygiene_clean = h.hygiene.is_clean();
        Self {
            task_id: record.task_id.as_str().to_string(),
            base_commit: record.base_commit.as_str().to_string(),
            verifier: verifier_kind_str(record.verifier).to_string(),
            candidate_commit: h.candidate_commit.as_str().to_string(),
            changed_paths: h
                .changed_paths
                .into_iter()
                .map(|p| p.as_str().to_string())
                .collect(),
            extracted_spec: h.extracted_spec,
            back_translation: h.back_translation,
            hygiene_clean,
            hygiene_violations: h
                .hygiene
                .violations
                .into_iter()
                .map(|v| HygieneViolationView {
                    rule: v.rule,
                    path: v.path,
                    line: v.line,
                    detail: v.detail,
                })
                .collect(),
            verdict: VerdictView {
                status: verdict_status_str(h.verdict.status).to_string(),
                reason: h.verdict.reason,
                checks_passed: h.verdict.checks_passed,
                probes_satisfied: h.verdict.probes_satisfied,
            },
            spec_digest: h.spec_digest.to_hex(),
            diff_text: None,
        }
    }
}

pub fn list_persisted_handoffs(repo_dir: &Path) -> Result<Vec<HandoffView>, String> {
    let dir = repo_dir.join(".verity").join("handoffs");
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let entries = fs::read_dir(&dir)
        .map_err(|e| format!("failed to read handoffs directory {}: {}", dir.display(), e))?;

    let mut handoffs = Vec::new();
    for entry in entries {
        let Ok(entry) = entry else {
            continue;
        };
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(task_id) = TaskId::parse(stem) else {
            continue;
        };
        let Ok(record) = load_handoff(repo_dir, &task_id) else {
            continue;
        };
        let mut view = HandoffView::from(record);
        view.diff_text = compute_handoff_diff(repo_dir, &view.base_commit, &view.candidate_commit);
        handoffs.push(view);
    }

    handoffs.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    Ok(handoffs)
}

pub fn approve_and_merge_view(
    repo_dir: &Path,
    task_id: &str,
    target_ref: &str,
    approved_digest: &str,
) -> Result<MergeResponse, String> {
    let parsed_id = TaskId::parse(task_id).map_err(|e| e.to_string())?;
    let target_ref = if target_ref == "HEAD" {
        let output = verity_runtime::git::run_git(repo_dir, &["symbolic-ref", "--quiet", "HEAD"])
            .map_err(|e| e.to_string())?;
        if !output.status.success() {
            return Err(
                "merge target requires a checked-out local branch; HEAD is detached or unavailable"
                    .into(),
            );
        }
        let branch = String::from_utf8(output.stdout)
            .map_err(|_| "merge target branch is not UTF-8".to_string())?;
        let branch = branch.trim_end_matches(['\r', '\n']);
        if !branch.starts_with("refs/heads/") {
            return Err("merge target must be a checked-out local branch".into());
        }
        branch.to_string()
    } else {
        target_ref.to_string()
    };
    match approve_and_merge(repo_dir, &parsed_id, &target_ref, approved_digest)
        .map_err(|e| e.to_string())?
    {
        MergeResult::Merged {
            commit,
            already_merged,
        } => Ok(MergeResponse {
            status: "merged".to_string(),
            commit: Some(commit.as_str().to_string()),
            already_merged,
            conflicts: Vec::new(),
        }),
        MergeResult::Conflict { conflicted_paths } => Ok(MergeResponse {
            status: "conflict".to_string(),
            commit: None,
            already_merged: false,
            conflicts: conflicted_paths
                .into_iter()
                .map(|p| p.as_str().to_string())
                .collect(),
        }),
    }
}

#[tauri::command]
pub async fn list_run_log(repo_path: String) -> Result<Vec<String>, String> {
    run_blocking(move || {
        let log = RunLog::open(&PathBuf::from(repo_path)).map_err(|e| e.to_string())?;
        log.read_lines().map_err(|e| e.to_string())
    })
    .await
}

#[tauri::command]
pub async fn delegate_subagent(
    state: State<'_, PiAppState>,
    active: State<'_, ActiveDelegations>,
    input: DelegationRequest,
) -> Result<DelegationResult, String> {
    let app_state = state.inner().clone();
    let active = active.inner().clone();
    let key = normalize_delegation_key(&input.repo_path, &input.task_id);
    let cancelled = Arc::new(AtomicBool::new(false));
    {
        let mut tasks = active
            .tasks
            .lock()
            .map_err(|_| "Delegation state unavailable")?;
        if active.closing.load(Ordering::Acquire) {
            return Err("Desktop is closing".into());
        }
        if tasks.contains_key(&key) {
            return Err("Task already active".into());
        }
        tasks.insert(key.clone(), cancelled.clone());
    }
    let guard = ActiveDelegation { active, key };
    run_blocking(move || {
        let _guard = guard;
        let selected_env = app_state.delegation_selection(&input.execution)?;
        let mut options = DelegateOptions::from_environment();
        options.cancelled = cancelled;
        options.provider_keys.clear();
        for (name, value) in selected_env {
            if name == "VERITY_DESKTOP_PROVIDERS" {
                options.providers_json = Some(value);
            } else {
                options.provider_keys.insert(name, value);
            }
        }
        delegation::delegate_with_options(input, options)
    })
    .await
}

#[tauri::command]
pub async fn cancel_delegation(
    active: State<'_, ActiveDelegations>,
    repo_path: String,
    task_id: String,
) -> Result<(), String> {
    let key = normalize_delegation_key(&repo_path, &task_id);
    let token = active
        .tasks
        .lock()
        .map_err(|_| "Delegation state unavailable")?
        .get(&key)
        .cloned();
    if let Some(token) = &token {
        token.store(true, Ordering::Release);
    }
    run_blocking(
        move || match delegation::cancel(Path::new(&repo_path), &task_id) {
            Err(error) if token.is_some() && error == "task is not active" => Ok(()),
            result => result,
        },
    )
    .await
}

const SESSION_LINKS_REL_PATH: &str = ".verity/session-links.json";

pub fn load_session_subagent_links(repo_dir: &Path) -> std::collections::BTreeMap<String, String> {
    let path = repo_dir.join(SESSION_LINKS_REL_PATH);
    let Ok(raw) = fs::read_to_string(&path) else {
        return std::collections::BTreeMap::new();
    };
    serde_json::from_str::<std::collections::BTreeMap<String, String>>(&raw).unwrap_or_default()
}

fn save_session_subagent_links(
    repo_dir: &Path,
    links: &std::collections::BTreeMap<String, String>,
) -> Result<(), String> {
    let path = repo_dir.join(SESSION_LINKS_REL_PATH);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create .verity directory: {e}"))?;
    }
    let body = serde_json::to_string_pretty(links)
        .map_err(|e| format!("failed to serialize session links: {e}"))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, body).map_err(|e| format!("failed to write session links temp file: {e}"))?;
    if fs::rename(&tmp, &path).is_err() {
        let _ = fs::remove_file(&path);
        fs::rename(&tmp, &path).map_err(|e| format!("failed to commit session links file: {e}"))?;
    }
    Ok(())
}

pub fn record_session_subagent_link(repo_dir: &Path, task_id: &str, parent_session_id: &str) {
    let tid = task_id.trim();
    let sid = parent_session_id.trim();
    if tid.is_empty() || sid.is_empty() {
        return;
    }
    let mut links = load_session_subagent_links(repo_dir);
    links.insert(tid.to_string(), sid.to_string());
    let _ = save_session_subagent_links(repo_dir, &links);
}

fn resolve_git_common_dir(repo_dir: &Path) -> Option<PathBuf> {
    if let Ok(common) = verity_runtime::git::git_common_dir(repo_dir) {
        return Some(common);
    }
    let dot_git = repo_dir.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    None
}

pub fn detach_session_subagents(repo_dir: &Path, session_id: &str) -> Vec<String> {
    let sid = session_id.trim();
    if sid.is_empty() || !repo_dir.is_dir() {
        return Vec::new();
    }
    let mut links = load_session_subagent_links(repo_dir);
    let detached: Vec<String> = links
        .iter()
        .filter(|(_, owner)| owner.as_str() == sid)
        .map(|(tid, _)| tid.clone())
        .collect();

    if detached.is_empty() {
        return detached;
    }

    for tid in &detached {
        links.remove(tid);
    }
    let _ = save_session_subagent_links(repo_dir, &links);
    detached
}

#[tauri::command]
pub async fn verity_list_session_links(
    repo_path: String,
) -> Result<std::collections::BTreeMap<String, String>, String> {
    run_blocking(move || Ok(load_session_subagent_links(Path::new(repo_path.trim())))).await
}

#[tauri::command]
pub async fn list_delegation_results(repo_path: String) -> Result<Vec<DelegationResult>, String> {
    run_blocking(move || delegation::list_results(Path::new(&repo_path))).await
}

#[tauri::command]
pub async fn list_tracked_delegations(
    state: State<'_, PiAppState>,
    session_id: Option<String>,
) -> Result<Vec<TrackedDelegationSummary>, String> {
    Ok(state.tracked_delegations(session_id.as_deref()))
}

#[tauri::command]
pub async fn cleanup_delegation(
    repo_path: String,
    task_id: String,
    expected_candidate: String,
) -> Result<DelegationResult, String> {
    run_blocking(move || delegation::cleanup(Path::new(&repo_path), &task_id, &expected_candidate))
        .await
}

#[tauri::command]
pub async fn list_handoffs(repo_path: String) -> Result<Vec<HandoffView>, String> {
    run_blocking(move || list_persisted_handoffs(&PathBuf::from(repo_path))).await
}

#[tauri::command]
pub async fn approve_and_merge_handoff(
    repo_path: String,
    task_id: String,
    target_ref: String,
    approved_digest: String,
) -> Result<MergeResponse, String> {
    run_blocking(move || {
        approve_and_merge_view(
            &PathBuf::from(repo_path),
            &task_id,
            &target_ref,
            &approved_digest,
        )
    })
    .await
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentTranscriptEntry {
    pub id: String,
    pub role: String,
    pub text: String,
    pub thinking: Option<String>,
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_args: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_result: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    pub timestamp_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentTranscriptView {
    pub task_id: String,
    pub prompt: String,
    pub summary: String,
    pub worked_duration_secs: Option<f64>,
    pub entries: Vec<SubagentTranscriptEntry>,
}

fn json_u64_field(value: &serde_json::Value, keys: &[&str]) -> Option<u64> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(serde_json::Value::as_u64))
}

fn json_i32_field(value: &serde_json::Value, keys: &[&str]) -> Option<i32> {
    keys.iter().find_map(|key| {
        value
            .get(*key)
            .and_then(serde_json::Value::as_i64)
            .and_then(|v| i32::try_from(v).ok())
    })
}

fn json_bool_field(value: &serde_json::Value, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(serde_json::Value::as_bool))
}

fn json_non_empty_str(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| value.get(*key).and_then(serde_json::Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn normalize_transcript_role(raw: &str) -> String {
    match raw.trim() {
        "toolResult" | "tool_result" | "tool_call" | "toolCall" | "tool" => "tool".to_string(),
        "user" | "prompt" => "user".to_string(),
        "assistant" => "assistant".to_string(),
        _ => "system".to_string(),
    }
}

fn format_tool_value(val: &serde_json::Value) -> Option<String> {
    match val {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => (!s.is_empty()).then(|| s.clone()),
        serde_json::Value::Array(blocks) => {
            let texts: Vec<&str> = blocks
                .iter()
                .filter_map(|b| {
                    b.as_str()
                        .or_else(|| b.get("text").and_then(serde_json::Value::as_str))
                })
                .filter(|t| !t.is_empty())
                .collect();
            if !texts.is_empty() {
                Some(texts.join("\n"))
            } else {
                serde_json::to_string(val).ok()
            }
        }
        serde_json::Value::Object(map) => {
            if let Some(content) = map.get("content") {
                if let Some(formatted) = format_tool_value(content) {
                    return Some(formatted);
                }
            }
            if let Some(text) = map
                .get("text")
                .or_else(|| map.get("output"))
                .and_then(serde_json::Value::as_str)
            {
                if !text.is_empty() {
                    return Some(text.to_string());
                }
            }
            serde_json::to_string(val).ok()
        }
        other => Some(other.to_string()),
    }
}

fn extract_tool_exit_code_json(value: &serde_json::Value) -> Option<i32> {
    json_i32_field(value, &["exitCode", "exit_code"])
        .or_else(|| {
            value
                .get("details")
                .and_then(|d| json_i32_field(d, &["exitCode", "exit_code"]))
        })
        .or_else(|| value.get("result").and_then(extract_tool_exit_code_json))
}

fn extract_content_parts(
    content: &serde_json::Value,
) -> (
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
) {
    match content {
        serde_json::Value::String(s) => (s.clone(), None, None, None, None),
        serde_json::Value::Array(blocks) => {
            let mut texts = Vec::new();
            let mut thinkings = Vec::new();
            let mut tool_name = None;
            let mut tool_call_id = None;
            let mut tool_args = None;
            for block in blocks {
                let kind = block
                    .get("type")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                match kind {
                    "text" => {
                        if let Some(t) = block.get("text").and_then(serde_json::Value::as_str) {
                            if !t.is_empty() {
                                texts.push(t.to_string());
                            }
                        }
                    }
                    "thinking" => {
                        if let Some(t) = block
                            .get("thinking")
                            .or_else(|| block.get("text"))
                            .and_then(serde_json::Value::as_str)
                        {
                            if !t.is_empty() {
                                thinkings.push(t.to_string());
                            }
                        }
                    }
                    "toolCall" | "tool_use" if tool_name.is_none() => {
                        tool_name = json_non_empty_str(block, &["name", "toolName", "tool_name"]);
                        tool_call_id =
                            json_non_empty_str(block, &["id", "toolCallId", "tool_call_id"]);
                        tool_args = block
                            .get("arguments")
                            .or_else(|| block.get("args"))
                            .or_else(|| block.get("input"))
                            .and_then(format_tool_value);
                    }
                    _ => {}
                }
            }
            let text = texts.join("\n");
            let thinking = if thinkings.is_empty() {
                None
            } else {
                Some(thinkings.join("\n"))
            };
            (text, thinking, tool_name, tool_call_id, tool_args)
        }
        _ => (String::new(), None, None, None, None),
    }
}

pub fn parse_subagent_transcript_jsonl(raw: &str, task_id: &str) -> Vec<SubagentTranscriptEntry> {
    let mut entries = Vec::new();
    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
            continue;
        };

        if let Ok(mut direct) = serde_json::from_value::<SubagentTranscriptEntry>(val.clone()) {
            direct.role = normalize_transcript_role(&direct.role);
            if direct.role == "tool"
                && direct.tool_result.is_none()
                && !direct.text.trim().is_empty()
            {
                direct.tool_result = Some(direct.text.clone());
            }
            if !direct.text.trim().is_empty()
                || direct
                    .thinking
                    .as_deref()
                    .is_some_and(|t| !t.trim().is_empty())
                || direct.tool_name.is_some()
                || direct.tool_args.is_some()
                || direct.tool_result.is_some()
            {
                entries.push(direct);
            }
            continue;
        }

        let event_type = val
            .get("type")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        match event_type {
            "tool_execution_start" | "tool_call" => {
                let tool_name = json_non_empty_str(&val, &["toolName", "tool_name", "name"]);
                let tool_call_id = json_non_empty_str(&val, &["toolCallId", "tool_call_id", "id"]);
                let tool_args = val
                    .get("args")
                    .or_else(|| val.get("arguments"))
                    .or_else(|| val.get("input"))
                    .and_then(format_tool_value);
                if tool_name.is_none() && tool_args.is_none() {
                    continue;
                }
                let id = tool_call_id
                    .as_ref()
                    .map(|cid| format!("{task_id}-call-{cid}"))
                    .unwrap_or_else(|| format!("{task_id}-tool-start-{idx}"));
                let timestamp_ms =
                    json_u64_field(&val, &["timestampMs", "timestamp_ms", "timestamp"]);
                entries.push(SubagentTranscriptEntry {
                    id,
                    role: "tool".to_string(),
                    text: String::new(),
                    thinking: None,
                    tool_name,
                    tool_call_id,
                    tool_args,
                    tool_result: None,
                    is_error: None,
                    exit_code: None,
                    timestamp_ms,
                });
            }
            "tool_execution_end" => {
                let tool_name = json_non_empty_str(&val, &["toolName", "tool_name", "name"]);
                let tool_call_id = json_non_empty_str(&val, &["toolCallId", "tool_call_id", "id"]);
                let tool_result = val
                    .get("result")
                    .or_else(|| val.get("output"))
                    .or_else(|| val.get("content"))
                    .and_then(format_tool_value);
                let is_error = json_bool_field(&val, &["isError", "is_error"]);
                let exit_code = extract_tool_exit_code_json(&val);
                let text = tool_result.clone().unwrap_or_default();
                if tool_name.is_none() && tool_result.is_none() && exit_code.is_none() {
                    continue;
                }
                let id = tool_call_id
                    .as_ref()
                    .map(|cid| format!("{task_id}-result-{cid}"))
                    .unwrap_or_else(|| format!("{task_id}-tool-end-{idx}"));
                let timestamp_ms =
                    json_u64_field(&val, &["timestampMs", "timestamp_ms", "timestamp"]);
                entries.push(SubagentTranscriptEntry {
                    id,
                    role: "tool".to_string(),
                    text,
                    thinking: None,
                    tool_name,
                    tool_call_id,
                    tool_args: None,
                    tool_result,
                    is_error,
                    exit_code,
                    timestamp_ms,
                });
            }
            "message_end" | "message" => {
                let Some(msg) = val.get("message") else {
                    continue;
                };
                let Some(raw_role) = json_non_empty_str(msg, &["role"]) else {
                    continue;
                };
                let role = normalize_transcript_role(&raw_role);
                let (text, thinking, block_tool, block_call_id, block_args) = msg
                    .get("content")
                    .map(extract_content_parts)
                    .unwrap_or_else(|| (String::new(), None, None, None, None));
                let tool_name = json_non_empty_str(msg, &["toolName", "tool_name"]).or(block_tool);
                let tool_call_id =
                    json_non_empty_str(msg, &["toolCallId", "tool_call_id"]).or(block_call_id);
                let (tool_args, tool_result, is_error, exit_code) = if role == "tool" {
                    (
                        None,
                        (!text.trim().is_empty()).then(|| text.clone()),
                        json_bool_field(msg, &["isError", "is_error"]),
                        extract_tool_exit_code_json(msg),
                    )
                } else {
                    (block_args, None, None, None)
                };
                if text.trim().is_empty()
                    && thinking.as_deref().is_none_or(|t| t.trim().is_empty())
                    && tool_name.is_none()
                    && tool_args.is_none()
                    && tool_result.is_none()
                {
                    continue;
                }
                let id = json_non_empty_str(&val, &["id"])
                    .or_else(|| json_non_empty_str(msg, &["id"]))
                    .unwrap_or_else(|| format!("{task_id}-entry-{idx}"));
                let timestamp_ms =
                    json_u64_field(msg, &["timestampMs", "timestamp_ms", "timestamp"]).or_else(
                        || json_u64_field(&val, &["timestampMs", "timestamp_ms", "timestamp"]),
                    );
                entries.push(SubagentTranscriptEntry {
                    id,
                    role,
                    text,
                    thinking,
                    tool_name,
                    tool_call_id,
                    tool_args,
                    tool_result,
                    is_error,
                    exit_code,
                    timestamp_ms,
                });
            }
            _ => {}
        }
    }
    entries
}

pub fn read_subagent_transcript(
    project_dir: &Path,
    task_id: &str,
) -> Result<SubagentTranscriptView, String> {
    let dir = validate_project_dir(project_dir)?;
    let parsed_id = TaskId::parse(task_id.trim()).map_err(|e| e.to_string())?;
    let tid = parsed_id.as_str();

    let mut delegation_result = delegation::try_load_result(&dir, tid).ok().flatten();
    let mut prompt = String::new();
    let mut summary = String::new();
    let mut reason = String::new();
    let mut worked_duration_secs: Option<f64> = None;
    let mut entries: Vec<SubagentTranscriptEntry> = Vec::new();
    let mut found_any = delegation_result.is_some();

    let git_deleg_dir = resolve_git_common_dir(&dir)
        .map(|common| common.join("verity-delegations").join(tid));
    let verity_dir = dir.join(".verity");

    let mut result_candidates: Vec<PathBuf> = Vec::new();
    if let Some(ref gdir) = git_deleg_dir {
        result_candidates.push(gdir.join("result.json"));
    }
    result_candidates.extend([
        verity_dir.join("delegations").join(tid).join("result.json"),
        verity_dir.join("subagents").join(tid).join("result.json"),
        verity_dir.join("delegations").join(format!("{tid}.json")),
        verity_dir.join("subagents").join(format!("{tid}.json")),
    ]);

    if delegation_result.is_none() {
        for candidate in &result_candidates {
            let Ok(raw) = fs::read_to_string(candidate) else {
                continue;
            };
            found_any = true;
            if let Ok(parsed) = DelegationResult::from_json(&raw) {
                delegation_result = Some(parsed);
                break;
            }
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(p) = json_non_empty_str(&val, &["prompt", "goal"]) {
                    prompt = p;
                }
                if let Some(s) = json_non_empty_str(&val, &["summary"]) {
                    summary = s;
                }
                if let Some(r) = json_non_empty_str(&val, &["reason"]) {
                    reason = r;
                }
                if let Some(secs) = val
                    .get("workedDurationSecs")
                    .or_else(|| val.get("worked_duration_secs"))
                    .and_then(serde_json::Value::as_f64)
                {
                    worked_duration_secs = Some(secs);
                } else if let Some(ms) = json_u64_field(&val, &["elapsedMs", "elapsed_ms"]) {
                    worked_duration_secs = Some(ms as f64 / 1000.0);
                }
                if let Some(raw_entries) = val.get("entries") {
                    if let Ok(mut parsed_entries) =
                        serde_json::from_value::<Vec<SubagentTranscriptEntry>>(raw_entries.clone())
                    {
                        for entry in &mut parsed_entries {
                            entry.role = normalize_transcript_role(&entry.role);
                        }
                        entries = parsed_entries;
                    }
                }
                break;
            }
        }
    }

    let mut request_candidates: Vec<PathBuf> = Vec::new();
    let mut transcript_candidates: Vec<PathBuf> = Vec::new();
    let mut transcript_json_candidates: Vec<PathBuf> = Vec::new();

    if let Some(ref gdir) = git_deleg_dir {
        request_candidates.push(gdir.join("request.json"));
        transcript_candidates.push(gdir.join("worker.jsonl"));
        transcript_candidates.push(gdir.join("transcript.jsonl"));
        transcript_json_candidates.push(gdir.join("transcript.json"));
    }

    if let Some(result) = &delegation_result {
        if summary.is_empty() {
            summary = result.summary.clone();
        }
        if reason.is_empty() {
            reason = result.reason.clone();
        }
        if worked_duration_secs.is_none() {
            worked_duration_secs = Some(result.elapsed_ms as f64 / 1000.0);
        }
        for evidence in &result.evidence {
            let path = PathBuf::from(evidence);
            if path.file_name().and_then(|n| n.to_str()) == Some("request.json") {
                request_candidates.push(path);
            } else if path.file_name().and_then(|n| n.to_str()) == Some("transcript.json") {
                transcript_json_candidates.push(path);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("jsonl") {
                transcript_candidates.push(path);
            }
        }
    }

    request_candidates.extend([
        verity_dir
            .join("delegations")
            .join(tid)
            .join("request.json"),
        verity_dir.join("subagents").join(tid).join("request.json"),
    ]);

    if prompt.is_empty() {
        for candidate in &request_candidates {
            let Ok(raw) = fs::read_to_string(candidate) else {
                continue;
            };
            found_any = true;
            if let Ok(req) = serde_json::from_str::<serde_json::Value>(&raw) {
                if let Some(p) = json_non_empty_str(&req, &["goal", "prompt"]) {
                    prompt = p;
                    break;
                }
            }
        }
    }

    transcript_candidates.extend([
        verity_dir
            .join("delegations")
            .join(tid)
            .join("worker.jsonl"),
        verity_dir
            .join("delegations")
            .join(tid)
            .join("transcript.jsonl"),
        verity_dir.join("subagents").join(tid).join("worker.jsonl"),
        verity_dir
            .join("subagents")
            .join(tid)
            .join("transcript.jsonl"),
        verity_dir.join("transcripts").join(format!("{tid}.jsonl")),
        verity_dir.join("subagents").join(format!("{tid}.jsonl")),
    ]);

    if entries.is_empty() {
        for candidate in &transcript_candidates {
            let Ok(raw) = fs::read_to_string(candidate) else {
                continue;
            };
            found_any = true;
            let parsed = parse_subagent_transcript_jsonl(&raw, tid);
            if !parsed.is_empty() {
                entries = parsed;
                break;
            }
        }
    }

    transcript_json_candidates.push(
        verity_dir
            .join("delegations")
            .join(tid)
            .join("transcript.json"),
    );

    if entries.is_empty() {
        for runtime_transcript_json in &transcript_json_candidates {
            let Ok(raw) = fs::read_to_string(runtime_transcript_json) else {
                continue;
            };
            let Ok(doc) = serde_json::from_str::<serde_json::Value>(&raw) else {
                continue;
            };
            found_any = true;
            if prompt.is_empty() {
                if let Some(p) = json_non_empty_str(&doc, &["prompt", "goal"]) {
                    prompt = p;
                }
            }
            if worked_duration_secs.is_none() {
                worked_duration_secs = doc
                    .get("worked_duration_secs")
                    .or_else(|| doc.get("workedDurationSecs"))
                    .and_then(|v| v.as_f64());
            }
            if let Some(arr) = doc.get("entries").and_then(|v| v.as_array()) {
                for (idx, item) in arr.iter().enumerate() {
                    let kind = item
                        .get("kind")
                        .or_else(|| item.get("role"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("system");
                    let text = item
                        .get("text")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let tool_name = json_non_empty_str(item, &["tool", "toolName", "tool_name"]);
                    let tool_call_id = json_non_empty_str(item, &["toolCallId", "tool_call_id"]);
                    let tool_args = item
                        .get("toolArgs")
                        .or_else(|| item.get("tool_args"))
                        .or_else(|| item.get("args"))
                        .or_else(|| item.get("arguments"))
                        .and_then(format_tool_value);
                    let tool_result = item
                        .get("toolResult")
                        .or_else(|| item.get("tool_result"))
                        .or_else(|| item.get("result"))
                        .and_then(format_tool_value);
                    let is_error = json_bool_field(item, &["isError", "is_error"]);
                    let exit_code = extract_tool_exit_code_json(item);
                    let (role, thinking) = if kind == "thinking" {
                        ("assistant".to_string(), Some(text.clone()))
                    } else {
                        (normalize_transcript_role(kind), None)
                    };
                    let body = if kind == "thinking" {
                        String::new()
                    } else {
                        text
                    };
                    if !body.is_empty()
                        || thinking.is_some()
                        || tool_name.is_some()
                        || tool_args.is_some()
                        || tool_result.is_some()
                    {
                        entries.push(SubagentTranscriptEntry {
                            id: format!("{tid}-json-{idx}"),
                            role,
                            text: body,
                            thinking,
                            tool_name,
                            tool_call_id,
                            tool_args,
                            tool_result,
                            is_error,
                            exit_code,
                            timestamp_ms: json_u64_field(
                                item,
                                &["timestampMs", "timestamp_ms", "timestamp"],
                            ),
                        });
                    }
                }
            }
            if !entries.is_empty() {
                break;
            }
        }
    }

    if !found_any {
        return Err(format!("subagent transcript not found for task '{tid}'"));
    }

    if summary.is_empty() && !reason.is_empty() {
        summary = reason.clone();
    }

    if entries.is_empty() {
        let fallback_text = if !summary.is_empty() {
            summary.clone()
        } else {
            reason
        };
        if !fallback_text.is_empty() {
            entries.push(SubagentTranscriptEntry {
                id: format!("{tid}-summary"),
                role: "assistant".to_string(),
                text: fallback_text,
                thinking: None,
                tool_name: None,
                tool_call_id: None,
                tool_args: None,
                tool_result: None,
                is_error: None,
                exit_code: None,
                timestamp_ms: None,
            });
        }
    }

    Ok(SubagentTranscriptView {
        task_id: tid.to_string(),
        prompt,
        summary,
        worked_duration_secs,
        entries,
    })
}

#[tauri::command]
pub async fn verity_read_subagent_transcript(
    project_path: String,
    task_id: String,
) -> Result<SubagentTranscriptView, String> {
    run_blocking(move || read_subagent_transcript(Path::new(project_path.trim()), &task_id)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_util::unique_temp_dir;
    use verity_core::{CheckerVerdict, CommitOid, RelPath, VerifierKind};
    use verity_runtime::handoff::build_spec_handoff;
    use verity_runtime::orchestrator::{handoff_path_for, handoff_to_json};

    fn git(repo: &Path, args: &[&str]) -> String {
        let output = verity_runtime::git::run_git(repo, args).unwrap();
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    fn merge_fixture(scenario: &str) -> (PathBuf, String, String) {
        let repo = unique_temp_dir("bridge-merge-head");
        git(&repo, &["init", "-b", "develop"]);
        git(&repo, &["config", "user.email", "fixture@example.test"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        fs::write(repo.join(".gitignore"), ".verity/\nignored.txt\n").unwrap();
        fs::write(repo.join("unchanged.txt"), "preserve tracked content\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["branch", "main"]);
        git(&repo, &["checkout", "-b", "candidate"]);
        let code = if scenario == "hygiene" {
            "pub fn value() -> u32 { 2 }\nkani::assume(false);\nassert!(true);\n"
        } else {
            "pub fn value() -> u32 { 2 }\nassert!(true);\n"
        };
        fs::write(repo.join("candidate.rs"), code).unwrap();
        git(&repo, &["add", "candidate.rs"]);
        git(&repo, &["commit", "-m", "candidate"]);
        let candidate = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["checkout", "develop"]);
        fs::write(repo.join("notes.txt"), "preserve untracked content\n").unwrap();
        fs::write(repo.join("ignored.txt"), "preserve ignored content\n").unwrap();
        let id = TaskId::parse("merge-head").unwrap();
        let handoff = build_spec_handoff(
            CommitOid::parse(&candidate).unwrap(),
            &[(RelPath::parse("candidate.rs").unwrap(), code.to_string())],
            VerifierKind::RustKani,
            CheckerVerdict {
                status: if scenario == "verdict" {
                    VerdictStatus::Inconclusive
                } else {
                    VerdictStatus::Pass
                },
                reason: "fixture".into(),
                checks_passed: 1,
                probes_satisfied: 1,
            },
            None,
        );
        let digest = handoff.spec_digest.to_hex();
        let record = PersistedHandoff {
            task_id: id.clone(),
            base_commit: CommitOid::parse(&base).unwrap(),
            verifier: VerifierKind::RustKani,
            handoff,
        };
        let path = handoff_path_for(&repo, &id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, handoff_to_json(&record)).unwrap();
        (repo, base, digest)
    }

    #[test]
    fn head_target_merges_checked_out_non_main_branch_and_preserves_other_state() {
        let (repo, base, digest) = merge_fixture("pass");
        let result = approve_and_merge_view(&repo, "merge-head", "HEAD", &digest).unwrap();
        assert_eq!(result.status, "merged");
        assert!(!result.already_merged);
        let merged = result.commit.unwrap();
        assert_ne!(merged, base);
        assert_eq!(git(&repo, &["rev-parse", "refs/heads/develop"]), merged);
        assert_eq!(git(&repo, &["symbolic-ref", "HEAD"]), "refs/heads/develop");
        assert_eq!(git(&repo, &["rev-parse", "refs/heads/main"]), base);
        git(
            &repo,
            &["merge-base", "--is-ancestor", "candidate", "develop"],
        );
        assert!(repo.join("candidate.rs").exists());
        for (path, expected) in [
            ("unchanged.txt", "preserve tracked content\n"),
            ("notes.txt", "preserve untracked content\n"),
            ("ignored.txt", "preserve ignored content\n"),
        ] {
            assert_eq!(fs::read_to_string(repo.join(path)).unwrap(), expected);
        }
        assert_eq!(
            git(&repo, &["status", "--porcelain", "--untracked-files=no"]),
            ""
        );
        assert!(
            approve_and_merge_view(&repo, "merge-head", "HEAD", &digest)
                .unwrap()
                .already_merged
        );
        fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn head_target_refuses_detached_moved_dirty_and_unapproved_targets() {
        for scenario in ["detached", "moved", "dirty", "digest", "verdict", "hygiene"] {
            let (repo, base, digest) = merge_fixture(scenario);
            let mut approved = digest;
            match scenario {
                "detached" => {
                    git(&repo, &["checkout", "--detach"]);
                }
                "moved" => {
                    git(&repo, &["commit", "--allow-empty", "-m", "moved"]);
                }
                "dirty" => {
                    fs::write(repo.join("unchanged.txt"), "user edit\n").unwrap();
                }
                "digest" => {
                    approved = "f".repeat(64);
                }
                "verdict" | "hygiene" => {}
                _ => unreachable!(),
            }
            let before = git(&repo, &["rev-parse", "refs/heads/develop"]);
            let error = approve_and_merge_view(&repo, "merge-head", "HEAD", &approved).unwrap_err();
            let expected = match scenario {
                "detached" => "checked-out local branch",
                "moved" => "differs from the verified base",
                "dirty" => "contains tracked changes",
                "digest" => "approved digest mismatch",
                "verdict" => "machine checker verdict",
                "hygiene" => "spec hygiene check failed",
                _ => unreachable!(),
            };
            assert!(error.contains(expected), "{scenario}: {error}");
            assert_eq!(
                git(&repo, &["rev-parse", "refs/heads/develop"]),
                before,
                "{scenario}"
            );
            assert_eq!(
                git(&repo, &["rev-parse", "refs/heads/main"]),
                base,
                "{scenario}"
            );
            if scenario == "dirty" {
                assert_eq!(
                    fs::read_to_string(repo.join("unchanged.txt")).unwrap(),
                    "user edit\n"
                );
            }
            fs::remove_dir_all(repo).unwrap();
        }
    }

    fn write_sample_handoff(repo_dir: &Path, task_id: &str, path: &str, code: &str) -> String {
        let id = TaskId::parse(task_id).unwrap();
        let base = CommitOid::parse(&"1".repeat(40)).unwrap();
        let candidate = CommitOid::parse(&"2".repeat(40)).unwrap();
        let rel = RelPath::parse(path).unwrap();
        let handoff = build_spec_handoff(
            candidate,
            &[(rel, code.to_string())],
            VerifierKind::RustKani,
            CheckerVerdict {
                status: VerdictStatus::Pass,
                reason: "all checks passed".to_string(),
                checks_passed: 2,
                probes_satisfied: 1,
            },
            Some("Safe addition checked.".to_string()),
        );
        let digest = handoff.spec_digest.to_hex();
        let record = PersistedHandoff {
            task_id: id.clone(),
            base_commit: base,
            verifier: VerifierKind::RustKani,
            handoff,
        };
        let target = handoff_path_for(repo_dir, &id);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, handoff_to_json(&record)).unwrap();
        digest
    }

    #[test]
    fn lists_complete_persisted_handoffs_and_skips_temp_corrupt_and_invalid_files() {
        let repo = unique_temp_dir("bridge-handoffs");

        assert!(list_persisted_handoffs(&repo).unwrap().is_empty());

        let digest_b = write_sample_handoff(
            &repo,
            "task-b",
            "src/b.rs",
            "pub fn b() -> u32 { 1 }\nassert!(true);\n",
        );
        let digest_a = write_sample_handoff(
            &repo,
            "task-a",
            "src/a.rs",
            "pub fn a() -> u32 { 2 }\nkani::cover!(true);\n",
        );

        let handoffs_dir = repo.join(".verity").join("handoffs");
        fs::write(handoffs_dir.join("task-c.json.tmp.9999"), "{half written").unwrap();
        fs::write(handoffs_dir.join("task-corrupt.json"), "{not valid json").unwrap();
        fs::write(handoffs_dir.join("bad name!.json"), "{}").unwrap();

        let listed = list_persisted_handoffs(&repo).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].task_id, "task-a");
        assert_eq!(listed[0].spec_digest, digest_a);
        assert_eq!(listed[1].task_id, "task-b");
        assert_eq!(listed[1].spec_digest, digest_b);

        assert_eq!(listed[0].verifier, "kani");
        assert!(listed[0].hygiene_clean);
        assert_eq!(listed[0].verdict.status, "pass");
        assert_eq!(listed[0].changed_paths, vec!["src/a.rs"]);
        assert_eq!(
            listed[0].back_translation.as_deref(),
            Some("Safe addition checked.")
        );
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn delegation_keys_normalize_paths_and_shutdown_is_bounded() {
        let repo = unique_temp_dir("bridge-deleg-key");
        let k1 = normalize_delegation_key(&repo.to_string_lossy(), "task-1");
        let k2 = normalize_delegation_key(&repo.join(".").to_string_lossy(), " task-1 ");
        assert_eq!(k1, k2);

        let active = ActiveDelegations::default();
        let token = Arc::new(AtomicBool::new(false));
        active.tasks.lock().unwrap().insert(k1, Arc::clone(&token));

        let start = Instant::now();
        active.shutdown_with_timeout(Duration::from_millis(120));
        assert!(token.load(Ordering::Acquire));
        assert!(active.closing.load(Ordering::Acquire));
        assert!(start.elapsed() < Duration::from_secs(2));

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn detach_session_subagents_detaches_only_owned_links_and_preserves_artifacts() {
        let repo = unique_temp_dir("bridge-detach-session-subagents");
        git(&repo, &["init", "-b", "main"]);
        git(&repo, &["config", "user.email", "fixture@example.test"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        fs::write(repo.join("tracked.txt"), "base\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "base"]);
        let head = git(&repo, &["rev-parse", "HEAD"]);

        let owned_worktree = repo.join(".verity").join("worktrees").join("task-owned");
        fs::create_dir_all(owned_worktree.parent().unwrap()).unwrap();
        let wt_arg = owned_worktree.to_string_lossy().into_owned();
        git(&repo, &["worktree", "add", "--detach", &wt_arg, "HEAD"]);
        let dirty_file = owned_worktree.join("dirty.txt");
        fs::write(&dirty_file, "unsaved worker edit\n").unwrap();

        git(
            &repo,
            &["update-ref", "refs/verity/candidates/task-owned", &head],
        );

        let deleg_root = repo.join(".git").join("verity-delegations");
        let owned_result = deleg_root.join("task-owned").join("result.json");
        fs::create_dir_all(owned_result.parent().unwrap()).unwrap();
        fs::write(&owned_result, r#"{"summary":"kept"}"#).unwrap();
        fs::create_dir_all(deleg_root.join("task-other")).unwrap();
        fs::create_dir_all(deleg_root.join("task-legacy")).unwrap();

        record_session_subagent_link(&repo, "task-owned", "sess-a");
        record_session_subagent_link(&repo, "task-other", "sess-b");

        let detached_scoped = detach_session_subagents(&repo, "sess-a");
        assert_eq!(detached_scoped, vec!["task-owned".to_string()]);
        let links_after_a = load_session_subagent_links(&repo);
        assert!(!links_after_a.contains_key("task-owned"));
        assert_eq!(
            links_after_a.get("task-other").map(String::as_str),
            Some("sess-b")
        );
        assert!(owned_worktree.is_dir());
        assert_eq!(
            fs::read_to_string(&dirty_file).unwrap(),
            "unsaved worker edit\n"
        );
        assert_eq!(
            git(&repo, &["rev-parse", "refs/verity/candidates/task-owned"]),
            head
        );
        assert_eq!(
            fs::read_to_string(&owned_result).unwrap(),
            r#"{"summary":"kept"}"#
        );
        assert!(deleg_root.join("task-other").exists());
        assert!(deleg_root.join("task-legacy").exists());

        let detached_last = detach_session_subagents(&repo, "sess-b");
        assert_eq!(detached_last, vec!["task-other".to_string()]);
        assert!(load_session_subagent_links(&repo).is_empty());
        assert!(deleg_root.join("task-other").exists());
        assert!(deleg_root.join("task-legacy").exists());

        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn reads_subagent_transcript_jsonl_and_synthesizes_summary_fallback() {
        let repo = unique_temp_dir("bridge-subagent-transcript");
        let task_dir = repo.join(".verity").join("delegations").join("task-alpha");
        fs::create_dir_all(&task_dir).unwrap();
        fs::write(
            task_dir.join("request.json"),
            r#"{"goal":"Audit parser edge cases"}"#,
        )
        .unwrap();
        fs::write(
            task_dir.join("result.json"),
            r#"{"summary":"Found 2 edge cases","elapsedMs":4500}"#,
        )
        .unwrap();

        let fallback = read_subagent_transcript(&repo, "task-alpha").unwrap();
        assert_eq!(fallback.task_id, "task-alpha");
        assert_eq!(fallback.prompt, "Audit parser edge cases");
        assert_eq!(fallback.summary, "Found 2 edge cases");
        assert_eq!(fallback.worked_duration_secs, Some(4.5));
        assert_eq!(fallback.entries.len(), 1);
        assert_eq!(fallback.entries[0].role, "assistant");
        assert_eq!(fallback.entries[0].text, "Found 2 edge cases");

        fs::write(
            task_dir.join("worker.jsonl"),
            concat!(
                r#"{"type":"message_end","id":"e1","message":{"role":"assistant","timestamp":1700000001000,"content":[{"type":"thinking","thinking":"Checking bounds"},{"type":"toolCall","name":"read"},{"type":"text","text":"Inspecting parser.rs"}]}}"#,
                "\n",
                r#"{"id":"e2","role":"toolResult","text":"ok","thinking":null,"toolName":"read","timestampMs":1700000002000}"#,
                "\n"
            ),
        )
        .unwrap();
        let detailed = read_subagent_transcript(&repo, "task-alpha").unwrap();
        assert_eq!(detailed.entries.len(), 2);
        assert_eq!(detailed.entries[0].id, "e1");
        assert_eq!(detailed.entries[0].role, "assistant");
        assert_eq!(detailed.entries[0].text, "Inspecting parser.rs");
        assert_eq!(
            detailed.entries[0].thinking.as_deref(),
            Some("Checking bounds")
        );
        assert_eq!(detailed.entries[0].tool_name.as_deref(), Some("read"));
        assert_eq!(detailed.entries[0].timestamp_ms, Some(1700000001000));
        assert_eq!(detailed.entries[1].role, "tool");
        assert_eq!(detailed.entries[1].tool_name.as_deref(), Some("read"));
        assert_eq!(detailed.entries[1].tool_result.as_deref(), Some("ok"));

        assert!(read_subagent_transcript(&repo, "missing-task").is_err());

        let _ = fs::remove_dir_all(&repo);
    }
}
