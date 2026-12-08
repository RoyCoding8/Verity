use crate::attachments::PendingAttachment;
use crate::fs_util::opt_str;
use crate::pi_session::{
    extract_tool_command_and_args_summary, extract_tool_exit_code, extract_tool_output_text,
    json_value_to_serde, summarize_tool_detail, truncate_tool_output, PiRpcResponse,
};
use crate::projects::{PiProject, PiSessionSummary};
use crate::providers::PublicProviderProfile;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use verity_core::json::{parse_json, JsonValue};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
}

impl ThinkingLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Minimal => "minimal",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Some(Self::Off),
            "minimal" => Some(Self::Minimal),
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            "xhigh" => Some(Self::Xhigh),
            _ => None,
        }
    }

    pub fn all() -> Vec<Self> {
        vec![
            Self::Off,
            Self::Minimal,
            Self::Low,
            Self::Medium,
            Self::High,
            Self::Xhigh,
        ]
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelOption {
    pub provider: String,
    pub model_id: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlashOrSkillCommand {
    pub trigger: String,
    pub name: String,
    pub description: String,
    pub insert_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiToolCallState {
    pub id: String,
    pub name: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial_output: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "argsSummary"
    )]
    pub args_summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none", rename = "exitCode")]
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PiTurnStep {
    Thinking { id: String, text: String },
    Text { id: String, text: String },
    ToolCall { tool: PiToolCallState },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiChatMessage {
    pub id: String,
    pub role: String,
    pub content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    pub timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub streaming: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<PendingAttachment>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<PiToolCallState>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub steps: Option<Vec<PiTurnStep>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        rename = "customType"
    )]
    pub custom_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryTreeNode {
    pub id: String,
    pub parent_id: Option<String>,
    pub role: String,
    pub preview: String,
    pub timestamp: String,
    pub depth: usize,
    pub is_active_branch: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_kind: Option<String>,
    #[serde(default)]
    pub can_fork: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkCandidate {
    pub entry_id: String,
    pub role: String,
    pub preview: String,
    pub timestamp: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionWithMessages {
    pub session: PiSessionSummary,
    pub messages: Vec<PiChatMessage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportHtmlResult {
    pub path: String,
    pub html: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevertTurnResult {
    pub session: PiSessionSummary,
    pub messages: Vec<PiChatMessage>,
    pub restored_prompt: Option<String>,
    pub code_reverted: bool,
    pub reverted_files: Vec<String>,
    pub can_redo: bool,
    pub code_revert_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RedoRevertResult {
    pub restored_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PiBootstrapData {
    pub projects: Vec<PiProject>,
    pub sessions: Vec<PiSessionSummary>,
    pub active_project_id: String,
    pub active_project_path: String,
    pub active_session_id: String,
    pub messages: Vec<PiChatMessage>,
    pub models: Vec<ModelOption>,
    pub selected_model: ModelOption,
    pub thinking_levels: Vec<ThinkingLevel>,
    pub thinking_level: ThinkingLevel,
    pub commands: Vec<SlashOrSkillCommand>,
    pub providers: Vec<PublicProviderProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_compaction_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_retry_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steering_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_up_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection_error: Option<String>,
}

pub(super) fn parse_data_json(resp: &PiRpcResponse) -> Option<JsonValue> {
    resp.data_json
        .as_deref()
        .and_then(|raw| parse_json(raw).ok())
}

fn opt_timestamp(val: &JsonValue, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| match val.get(k) {
        Some(JsonValue::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(JsonValue::Number(n)) if n.is_finite() && *n >= 0.0 => Some((*n as u64).to_string()),
        _ => None,
    })
}

fn opt_usize(val: &JsonValue, keys: &[&str]) -> Option<usize> {
    keys.iter().find_map(|k| match val.get(k) {
        Some(JsonValue::Number(n)) if *n >= 0.0 && n.is_finite() => Some(*n as usize),
        _ => None,
    })
}

pub(super) fn opt_bool(val: &JsonValue, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|k| val.get(k).and_then(JsonValue::as_bool))
}

fn opt_i32(val: &JsonValue, keys: &[&str]) -> Option<i32> {
    keys.iter().find_map(|k| match val.get(k) {
        Some(JsonValue::Number(n)) if n.is_finite() => {
            let rounded = n.trunc();
            if rounded == *n && rounded >= i32::MIN as f64 && rounded <= i32::MAX as f64 {
                Some(rounded as i32)
            } else {
                None
            }
        }
        _ => None,
    })
}

fn normalize_role(raw: Option<String>) -> String {
    match raw.as_deref() {
        Some("user") => "user".to_string(),
        Some("system") | Some("bashExecution") | Some("bash_execution") => "system".to_string(),
        Some("custom") | Some("notice") => "notice".to_string(),
        _ => "assistant".to_string(),
    }
}

fn parse_image_attachment(item: &JsonValue, index: usize) -> Option<PendingAttachment> {
    let source = item.get("source").filter(|v| v.as_object().is_some());
    let raw_data = opt_str(item, &["base64_data", "base64Data", "data"])
        .or_else(|| source.and_then(|s| opt_str(s, &["data", "base64_data", "base64Data"])))?;
    let (parsed_mime, base64_data) = if let Some(rest) = raw_data.strip_prefix("data:") {
        if let Some((meta, payload)) = rest.split_once(";base64,") {
            (Some(meta.trim().to_string()), payload.trim().to_string())
        } else {
            (None, raw_data.trim().to_string())
        }
    } else {
        (None, raw_data.trim().to_string())
    };
    if base64_data.is_empty() {
        return None;
    }
    let mime_type = opt_str(item, &["mime_type", "mimeType", "media_type", "mediaType"])
        .or_else(|| {
            source.and_then(|s| opt_str(s, &["media_type", "mediaType", "mime_type", "mimeType"]))
        })
        .or(parsed_mime)
        .unwrap_or_else(|| "image/png".to_string());
    let ext = match mime_type.to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    };
    let filename = opt_str(item, &["filename", "name"])
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| format!("image-{index}.{ext}"));
    let size_bytes = opt_usize(item, &["size_bytes", "sizeBytes"])
        .unwrap_or_else(|| (base64_data.len().saturating_mul(3)) / 4);
    Some(PendingAttachment {
        filename,
        mime_type,
        base64_data,
        size_bytes,
    })
}

fn extract_message_attachments(item: &JsonValue) -> Option<Vec<PendingAttachment>> {
    fn push_unique(
        out: &mut Vec<PendingAttachment>,
        seen: &mut HashSet<(String, String)>,
        att: PendingAttachment,
    ) {
        let key = (att.filename.clone(), att.base64_data.clone());
        if seen.insert(key) {
            out.push(att);
        }
    }

    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    if let Some(JsonValue::Array(blocks)) = item.get("content") {
        for block in blocks {
            if block.get("type").and_then(JsonValue::as_str) == Some("image") {
                if let Some(att) = parse_image_attachment(block, out.len() + 1) {
                    push_unique(&mut out, &mut seen, att);
                }
            }
        }
    }
    for key in ["images", "attachments"] {
        if let Some(JsonValue::Array(items)) = item.get(key) {
            for img in items {
                if let Some(att) = parse_image_attachment(img, out.len() + 1) {
                    push_unique(&mut out, &mut seen, att);
                }
            }
        }
    }

    (!out.is_empty()).then_some(out)
}

fn extract_message_content(val: &JsonValue) -> String {
    match val.get("content") {
        Some(JsonValue::String(s)) => s.clone(),
        Some(JsonValue::Array(blocks)) => {
            let mut parts = Vec::new();
            for block in blocks {
                if let Some(text) = block.as_str() {
                    parts.push(text.to_string());
                } else if let Some(text) = opt_str(block, &["text", "content"]) {
                    parts.push(text);
                }
            }
            parts.join("\n")
        }
        _ => opt_str(val, &["text", "message"]).unwrap_or_default(),
    }
}

fn extract_tool_result_exit_code(item: &JsonValue) -> Option<i32> {
    extract_tool_exit_code(item)
}

fn parse_tool_call_item(item: &JsonValue, fallback_index: usize) -> PiToolCallState {
    let name =
        opt_str(item, &["name", "toolName", "tool_name"]).unwrap_or_else(|| "tool".to_string());
    let (command, args_summary) = extract_tool_command_and_args_summary(item, &name);
    let exit_code = extract_tool_result_exit_code(item);

    PiToolCallState {
        id: opt_str(item, &["id", "toolCallId", "tool_call_id"])
            .unwrap_or_else(|| format!("tc-{}", fallback_index)),
        name,
        status: opt_str(item, &["status"]).unwrap_or_else(|| "done".to_string()),
        detail: opt_str(item, &["detail", "output", "error"]),
        partial_output: opt_str(item, &["partialOutput", "partial_output"])
            .map(truncate_tool_output),
        command,
        args_summary,
        exit_code,
    }
}

fn parse_tool_calls(val: &JsonValue) -> Option<Vec<PiToolCallState>> {
    let arr = val
        .get("toolCalls")
        .or_else(|| val.get("tool_calls"))
        .and_then(JsonValue::as_array)?;
    let parsed: Vec<PiToolCallState> = arr
        .iter()
        .enumerate()
        .map(|(idx, item)| parse_tool_call_item(item, idx + 1))
        .collect();
    if parsed.is_empty() {
        None
    } else {
        Some(parsed)
    }
}

fn is_tool_result_role(raw_role: Option<&str>) -> bool {
    matches!(raw_role, Some("toolResult" | "tool_result" | "tool"))
}

fn extract_content_blocks_text(blocks: &[JsonValue]) -> Option<String> {
    let mut parts = Vec::new();
    for block in blocks {
        if let Some(s) = block.as_str() {
            if !s.is_empty() {
                parts.push(s.to_string());
            }
        } else if block.as_object().is_some() {
            let is_text_or_untyped = matches!(
                block.get("type").and_then(JsonValue::as_str),
                Some("text") | None
            );
            if is_text_or_untyped {
                if let Some(t) = opt_str(block, &["text", "content"]).filter(|s| !s.is_empty()) {
                    parts.push(t);
                }
            }
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n"))
}

fn extract_tool_result_output(item: &JsonValue) -> Option<String> {
    if let Some(content) = item.get("content") {
        match content {
            JsonValue::String(s) if !s.is_empty() => return Some(s.clone()),
            JsonValue::Array(blocks) => {
                if let Some(text) = extract_content_blocks_text(blocks) {
                    return Some(text);
                }
            }
            _ => {}
        }
    }
    for key in [
        "result",
        "output",
        "text",
        "errorMessage",
        "error_message",
        "error",
    ] {
        if let Some(v) = item.get(key) {
            if let Some(text) = extract_tool_output_text(v) {
                let trimmed = text.trim();
                if !trimmed.is_empty() && trimmed != "[]" && trimmed != "{}" {
                    return Some(text);
                }
            }
        }
    }
    None
}

fn update_tool_call_state(
    tc: &mut PiToolCallState,
    status: &str,
    partial_output: Option<&str>,
    detail: Option<&str>,
    exit_code: Option<i32>,
) {
    tc.status = status.to_string();
    if let Some(output) = partial_output {
        tc.partial_output = Some(truncate_tool_output(output.to_string()));
    }
    if let Some(d) = detail {
        tc.detail = Some(d.to_string());
    }
    if let Some(code) = exit_code {
        tc.exit_code = Some(code);
    }
}

fn apply_tool_result(
    messages: &mut [PiChatMessage],
    tool_call_id: &str,
    status: &str,
    partial_output: Option<&str>,
    detail: Option<&str>,
    exit_code: Option<i32>,
) {
    for msg in messages.iter_mut().rev() {
        if msg.role != "assistant" {
            continue;
        }
        let mut matched = false;
        if let Some(calls) = msg.tool_calls.as_mut() {
            for tc in calls.iter_mut() {
                if tc.id == tool_call_id {
                    update_tool_call_state(tc, status, partial_output, detail, exit_code);
                    matched = true;
                }
            }
        }
        if let Some(steps) = msg.steps.as_mut() {
            for step in steps.iter_mut() {
                if let PiTurnStep::ToolCall { tool } = step {
                    if tool.id == tool_call_id {
                        update_tool_call_state(tool, status, partial_output, detail, exit_code);
                        matched = true;
                    }
                }
            }
        }
        if matched {
            return;
        }
    }
}

#[allow(clippy::type_complexity)]
fn parse_assistant_message_parts(
    msg_id: &str,
    item: &JsonValue,
) -> (
    String,
    Option<String>,
    Option<Vec<PiToolCallState>>,
    Option<Vec<PiTurnStep>>,
) {
    let mut text_parts = Vec::new();
    let mut thinking_parts = Vec::new();
    let mut tool_calls = Vec::new();
    let mut steps = Vec::new();

    match item.get("content") {
        Some(JsonValue::String(s)) => {
            if !s.is_empty() {
                text_parts.push(s.clone());
                steps.push(PiTurnStep::Text {
                    id: format!("{msg_id}-step-{}", steps.len() + 1),
                    text: s.clone(),
                });
            }
        }
        Some(JsonValue::Array(blocks)) => {
            for block in blocks {
                if let Some(s) = block.as_str() {
                    if !s.is_empty() {
                        text_parts.push(s.to_string());
                        steps.push(PiTurnStep::Text {
                            id: format!("{msg_id}-step-{}", steps.len() + 1),
                            text: s.to_string(),
                        });
                    }
                    continue;
                }
                match block.get("type").and_then(JsonValue::as_str) {
                    Some("thinking") | Some("reasoning") => {
                        if let Some(t) = opt_str(
                            block,
                            &[
                                "thinking",
                                "text",
                                "content",
                                "reasoning",
                                "reasoning_content",
                            ],
                        )
                        .filter(|s| !s.is_empty())
                        {
                            thinking_parts.push(t.clone());
                            steps.push(PiTurnStep::Thinking {
                                id: format!("{msg_id}-step-{}", steps.len() + 1),
                                text: t,
                            });
                        }
                    }
                    Some("text") => {
                        if let Some(t) =
                            opt_str(block, &["text", "content"]).filter(|s| !s.is_empty())
                        {
                            text_parts.push(t.clone());
                            steps.push(PiTurnStep::Text {
                                id: format!("{msg_id}-step-{}", steps.len() + 1),
                                text: t,
                            });
                        }
                    }
                    Some("toolCall") | Some("tool_use") | Some("tool_call") => {
                        let tc = parse_tool_call_item(block, tool_calls.len() + 1);
                        tool_calls.push(tc.clone());
                        steps.push(PiTurnStep::ToolCall { tool: tc });
                    }
                    None => {
                        if let Some(t) = opt_str(block, &["thinking"]).filter(|s| !s.is_empty()) {
                            thinking_parts.push(t.clone());
                            steps.push(PiTurnStep::Thinking {
                                id: format!("{msg_id}-step-{}", steps.len() + 1),
                                text: t,
                            });
                        } else if let Some(t) =
                            opt_str(block, &["text", "content"]).filter(|s| !s.is_empty())
                        {
                            text_parts.push(t.clone());
                            steps.push(PiTurnStep::Text {
                                id: format!("{msg_id}-step-{}", steps.len() + 1),
                                text: t,
                            });
                        }
                    }
                    Some(_) => {}
                }
            }
        }
        _ => {
            if let Some(t) = opt_str(item, &["text", "message"]).filter(|s| !s.is_empty()) {
                text_parts.push(t.clone());
                steps.push(PiTurnStep::Text {
                    id: format!("{msg_id}-step-{}", steps.len() + 1),
                    text: t,
                });
            }
        }
    }

    if thinking_parts.is_empty() {
        if let Some(t) = opt_str(item, &["thinking"]).filter(|s| !s.is_empty()) {
            thinking_parts.push(t.clone());
            steps.insert(
                0,
                PiTurnStep::Thinking {
                    id: format!("{msg_id}-step-0"),
                    text: t,
                },
            );
        }
    }

    if let Some(extra_calls) = parse_tool_calls(item) {
        for tc in extra_calls {
            if !tool_calls.iter().any(|existing| existing.id == tc.id) {
                tool_calls.push(tc.clone());
                steps.push(PiTurnStep::ToolCall { tool: tc });
            }
        }
    }

    let content = text_parts.join("\n");
    let thinking = (!thinking_parts.is_empty()).then(|| thinking_parts.join("\n"));
    let tool_calls = (!tool_calls.is_empty()).then_some(tool_calls);
    let steps = (!steps.is_empty()).then_some(steps);
    (content, thinking, tool_calls, steps)
}

pub(super) fn has_transcript(value: &JsonValue) -> bool {
    value.as_array().is_some()
        || value
            .get("messages")
            .and_then(JsonValue::as_array)
            .is_some()
}

pub fn parse_chat_messages(val: &JsonValue) -> Vec<PiChatMessage> {
    let items = match val {
        JsonValue::Array(arr) => arr,
        JsonValue::Object(_) => match val.get("messages").and_then(JsonValue::as_array) {
            Some(arr) => arr,
            None => return Vec::new(),
        },
        _ => return Vec::new(),
    };

    let mut out = Vec::with_capacity(items.len());
    for (idx, item) in items.iter().enumerate() {
        let raw_role = opt_str(item, &["role"]);
        if is_tool_result_role(raw_role.as_deref()) {
            let tool_call_id = opt_str(item, &["toolCallId", "tool_call_id", "id"]);
            let is_error = opt_bool(item, &["isError", "is_error"]).unwrap_or(false);
            let status = if is_error { "error" } else { "done" };
            let output_text = extract_tool_result_output(item).map(truncate_tool_output);
            let exit_code = extract_tool_result_exit_code(item);
            let detail = opt_str(item, &["detail", "errorMessage", "error_message", "error"])
                .or_else(|| output_text.as_deref().and_then(summarize_tool_detail));
            if let Some(call_id) = tool_call_id {
                apply_tool_result(
                    &mut out,
                    &call_id,
                    status,
                    output_text.as_deref(),
                    detail.as_deref(),
                    exit_code,
                );
            }
            continue;
        }

        let id = opt_str(
            item,
            &["entryId", "entry_id", "id", "messageId", "message_id"],
        )
        .unwrap_or_else(|| format!("msg-{}", idx + 1));
        let timestamp = opt_timestamp(item, &["timestamp", "createdAt", "created_at"])
            .unwrap_or_else(|| "now".to_string());
        let streaming = opt_bool(item, &["streaming"]);

        if matches!(
            raw_role.as_deref(),
            Some("bashExecution" | "bash_execution")
        ) {
            let command = opt_str(item, &["command"]).unwrap_or_default();
            let raw_output =
                opt_str(item, &["output", "text"]).unwrap_or_else(|| extract_message_content(item));
            let exit_code = opt_i32(item, &["exitCode", "exit_code"]);
            let cancelled = opt_bool(item, &["cancelled"]).unwrap_or(false);
            let truncated = opt_bool(item, &["truncated"]).unwrap_or(false);
            let excluded = opt_bool(
                item,
                &[
                    "excludeFromContext",
                    "excludedFromContext",
                    "exclude_from_context",
                    "excluded_from_context",
                ],
            )
            .unwrap_or(false);
            let exit_label = if cancelled {
                "cancelled".to_string()
            } else if let Some(code) = exit_code {
                format!("exit {code}")
            } else {
                "finished".to_string()
            };
            let mut flags = Vec::new();
            if truncated {
                flags.push("truncated");
            }
            if excluded {
                flags.push("excluded from context");
            }
            let status_suffix = if flags.is_empty() {
                String::new()
            } else {
                format!(" ({})", flags.join(", "))
            };
            let body_text = if raw_output.trim().is_empty() {
                "(no output)".to_string()
            } else {
                truncate_tool_output(raw_output)
            };
            let content =
                format!("`$ {command}` — {exit_label}{status_suffix}\n\n```\n{body_text}\n```");
            let details = Some(serde_json::json!({
                "command": command,
                "output": body_text,
                "exitCode": exit_code,
                "cancelled": cancelled,
                "truncated": truncated,
                "excludedFromContext": excluded,
            }));
            out.push(PiChatMessage {
                id,
                role: "system".to_string(),
                content,
                thinking: None,
                timestamp,
                streaming,
                attachments: None,
                tool_calls: None,
                steps: None,
                custom_type: Some("bashExecution".to_string()),
                details,
                stop_reason: None,
                error_message: None,
            });
            continue;
        }

        let custom_type = opt_str(item, &["customType", "custom_type"]);
        let details = item.get("details").and_then(json_value_to_serde);
        let raw_content = extract_message_content(item);
        let attachments = extract_message_attachments(item);
        let stop_reason = opt_str(item, &["stopReason", "stop_reason"]);
        let error_message = opt_str(item, &["errorMessage", "error_message", "error"]);
        let is_notice = raw_role.as_deref() == Some("custom")
            || raw_role.as_deref() == Some("notice")
            || custom_type.as_deref() == Some("verity-subagent-complete")
            || raw_content
                .trim_start()
                .starts_with("[verity-subagent-complete]");
        let role = if is_notice {
            "notice".to_string()
        } else {
            normalize_role(raw_role)
        };

        if role == "assistant" {
            let (content, thinking, tool_calls, steps) = parse_assistant_message_parts(&id, item);
            out.push(PiChatMessage {
                id,
                role,
                content,
                thinking,
                timestamp,
                streaming,
                attachments,
                tool_calls,
                steps,
                custom_type,
                details,
                stop_reason,
                error_message,
            });
        } else {
            out.push(PiChatMessage {
                id,
                role,
                content: raw_content,
                thinking: None,
                timestamp,
                streaming,
                attachments,
                tool_calls: parse_tool_calls(item),
                steps: None,
                custom_type,
                details,
                stop_reason,
                error_message,
            });
        }
    }
    out
}

fn is_synthetic_entry_id(id: &str) -> bool {
    let trimmed = id.trim();
    trimmed.is_empty()
        || trimmed.starts_with("local-")
        || trimmed.starts_with("stream-")
        || trimmed.starts_with("msg-")
}

fn normalize_reconcile_text(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn reconcile_texts_compatible(msg_norm: &str, canon_norm: &str) -> bool {
    if msg_norm.is_empty() && canon_norm.is_empty() {
        return true;
    }
    if msg_norm.is_empty() || canon_norm.is_empty() {
        return false;
    }
    msg_norm == canon_norm || msg_norm.starts_with(canon_norm) || canon_norm.starts_with(msg_norm)
}

pub fn extract_jsonl_active_user_entries(session_path: &Path) -> Vec<(String, String)> {
    let Ok(bytes) = fs::read(session_path) else {
        return Vec::new();
    };
    let raw = String::from_utf8_lossy(&bytes);
    let mut entries: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    let mut ordered_ids: Vec<String> = Vec::new();
    let mut last_id: Option<String> = None;
    let mut any_parent = false;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = parse_json(trimmed) else {
            continue;
        };
        let Some(id) = opt_str(&entry, &["id", "entryId", "entry_id"]) else {
            continue;
        };
        if is_synthetic_entry_id(&id) {
            continue;
        }
        let parent_id = opt_str(&entry, &["parentId", "parent_id"]);
        if parent_id.is_some() {
            any_parent = true;
        }
        let entry_type = opt_str(&entry, &["type"]);
        let msg_obj = entry
            .get("message")
            .filter(|v| v.as_object().is_some())
            .unwrap_or(&entry);
        let role = opt_str(msg_obj, &["role"]);
        let is_user_msg = role.as_deref() == Some("user")
            && matches!(entry_type.as_deref(), None | Some("message"));
        let user_text = is_user_msg.then(|| extract_message_content(msg_obj));

        if !entries.contains_key(&id) {
            ordered_ids.push(id.clone());
        }
        entries.insert(id.clone(), (parent_id, user_text));
        last_id = Some(id);
    }

    let branch_ids: Vec<String> = if any_parent {
        if let Some(leaf) = last_id {
            let mut chain = Vec::new();
            let mut visited = HashSet::new();
            let mut cursor = Some(leaf);
            while let Some(cur) = cursor {
                if !visited.insert(cur.clone()) {
                    break;
                }
                let parent = entries.get(&cur).and_then(|(p, _)| p.clone());
                chain.push(cur);
                cursor = parent;
            }
            chain.reverse();
            chain
        } else {
            ordered_ids
        }
    } else {
        ordered_ids
    };

    branch_ids
        .into_iter()
        .filter_map(|id| {
            entries
                .get(&id)
                .and_then(|(_, user_text)| user_text.as_ref().map(|t| (id, t.clone())))
        })
        .collect()
}

pub fn reconcile_user_entry_ids(
    messages: &mut [PiChatMessage],
    canonical_user_entries: &[(String, String)],
) {
    let canonical: Vec<(&str, String)> = canonical_user_entries
        .iter()
        .filter(|(id, _)| !is_synthetic_entry_id(id))
        .map(|(id, text)| (id.as_str(), normalize_reconcile_text(text)))
        .collect();
    if canonical.is_empty() {
        return;
    }

    let user_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == "user")
        .map(|(i, _)| i)
        .collect();
    if user_indices.is_empty() {
        return;
    }

    if user_indices.len() == canonical.len() {
        let all_compatible =
            user_indices
                .iter()
                .zip(canonical.iter())
                .all(|(&idx, (_, canon_norm))| {
                    let msg_norm = normalize_reconcile_text(&messages[idx].content);
                    reconcile_texts_compatible(&msg_norm, canon_norm)
                });
        if all_compatible {
            for (&idx, (canon_id, _)) in user_indices.iter().zip(canonical.iter()) {
                if is_synthetic_entry_id(&messages[idx].id) {
                    messages[idx].id = (*canon_id).to_string();
                }
            }
            return;
        }
    }

    if user_indices.len() < canonical.len() {
        let tail = &canonical[canonical.len() - user_indices.len()..];
        let tail_compatible =
            user_indices
                .iter()
                .zip(tail.iter())
                .all(|(&idx, (_, canon_norm))| {
                    let msg_norm = normalize_reconcile_text(&messages[idx].content);
                    reconcile_texts_compatible(&msg_norm, canon_norm)
                });
        if tail_compatible {
            for (&idx, (canon_id, _)) in user_indices.iter().zip(tail.iter()) {
                if is_synthetic_entry_id(&messages[idx].id) {
                    messages[idx].id = (*canon_id).to_string();
                }
            }
            return;
        }
    }

    let mut cursor = 0usize;
    for &idx in &user_indices {
        if !is_synthetic_entry_id(&messages[idx].id) {
            if let Some(pos) = canonical[cursor..]
                .iter()
                .position(|(cid, _)| *cid == messages[idx].id.as_str())
            {
                cursor += pos + 1;
            }
            continue;
        }
        let msg_norm = normalize_reconcile_text(&messages[idx].content);
        if let Some(pos) = canonical[cursor..]
            .iter()
            .position(|(_, canon_norm)| reconcile_texts_compatible(&msg_norm, canon_norm))
        {
            let matched = cursor + pos;
            messages[idx].id = canonical[matched].0.to_string();
            cursor = matched + 1;
        }
    }
}

pub fn next_untitled_session_name(existing_names: &[String]) -> String {
    let taken: HashSet<String> = existing_names
        .iter()
        .map(|name| name.trim().to_ascii_lowercase())
        .filter(|name| !name.is_empty())
        .collect();
    if !taken.contains("untitled") {
        return "Untitled".to_string();
    }
    let mut index = 2usize;
    loop {
        let candidate = format!("Untitled {index}");
        if !taken.contains(&candidate.to_ascii_lowercase()) {
            return candidate;
        }
        index += 1;
    }
}

pub fn parse_session_summary(
    val: &JsonValue,
    fallback_project_id: &str,
    fallback_id: &str,
    fallback_name: &str,
) -> PiSessionSummary {
    let obj = val.get("session").unwrap_or(val);
    let id =
        opt_str(obj, &["id", "sessionId", "session_id"]).unwrap_or_else(|| fallback_id.to_string());
    let project_id = opt_str(obj, &["projectId", "project_id"])
        .unwrap_or_else(|| fallback_project_id.to_string());
    let name = opt_str(obj, &["name", "sessionName", "session_name", "title"])
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| fallback_name.to_string());
    let path = opt_str(
        obj,
        &[
            "path",
            "sessionPath",
            "session_path",
            "sessionFile",
            "session_file",
        ],
    )
    .unwrap_or_default();
    let updated_at = opt_timestamp(obj, &["updatedAt", "updated_at", "timestamp"])
        .unwrap_or_else(|| "Just now".to_string());
    let message_count = opt_usize(obj, &["messageCount", "message_count"]).unwrap_or(0);
    let parent_session_id = opt_str(obj, &["parentSessionId", "parent_session_id"]);

    let archived = opt_bool(obj, &["archived"]).unwrap_or(false);

    PiSessionSummary {
        id,
        project_id,
        name,
        path,
        updated_at,
        message_count,
        parent_session_id,
        archived,
    }
}

fn build_history_tree_node(
    item: &JsonValue,
    default_depth: usize,
    fallback_index: usize,
) -> HistoryTreeNode {
    let node_obj = item
        .get("entry")
        .filter(|v| v.as_object().is_some())
        .unwrap_or(item);
    let msg_obj = node_obj.get("message").filter(|v| v.as_object().is_some());

    let id = opt_str(node_obj, &["id", "entryId", "entry_id"])
        .unwrap_or_else(|| format!("node-{fallback_index}"));
    let parent_id = opt_str(node_obj, &["parentId", "parent_id"]);
    let custom_type = opt_str(node_obj, &["customType", "custom_type"])
        .or_else(|| msg_obj.and_then(|m| opt_str(m, &["customType", "custom_type"])));
    let raw_entry_type = opt_str(node_obj, &["type"]);
    let raw_role =
        opt_str(node_obj, &["role"]).or_else(|| msg_obj.and_then(|m| opt_str(m, &["role"])));

    let (role, entry_kind, can_fork) = match raw_entry_type.as_deref() {
        Some("compaction") => ("system".to_string(), Some("compaction".to_string()), false),
        Some("branch_summary") => (
            "system".to_string(),
            Some("branch_summary".to_string()),
            false,
        ),
        _ if custom_type.as_deref() == Some("verity-subagent-complete")
            || raw_role.as_deref() == Some("custom")
            || raw_role.as_deref() == Some("notice")
            || raw_entry_type.as_deref() == Some("custom_message") =>
        {
            (
                "notice".to_string(),
                Some(raw_entry_type.unwrap_or_else(|| "custom".to_string())),
                false,
            )
        }
        _ if matches!(
            raw_role.as_deref(),
            Some("bashExecution" | "bash_execution")
        ) =>
        {
            (
                "system".to_string(),
                Some("bashExecution".to_string()),
                false,
            )
        }
        _ => {
            let normalized = normalize_role(raw_role.clone());
            let kind = raw_role
                .or(raw_entry_type)
                .or_else(|| Some(normalized.clone()));
            let forkable = normalized == "user" && kind.as_deref() == Some("user");
            (normalized, kind, forkable)
        }
    };

    let preview = opt_str(node_obj, &["preview", "summary", "text", "content"])
        .or_else(|| msg_obj.map(extract_message_content))
        .unwrap_or_default();
    let timestamp = opt_timestamp(node_obj, &["timestamp", "createdAt", "created_at"])
        .or_else(|| {
            msg_obj.and_then(|m| opt_timestamp(m, &["timestamp", "createdAt", "created_at"]))
        })
        .unwrap_or_else(|| "now".to_string());
    let depth = opt_usize(item, &["depth"])
        .or_else(|| opt_usize(node_obj, &["depth"]))
        .unwrap_or(default_depth);
    let is_active_branch = opt_bool(item, &["isActiveBranch", "is_active_branch"])
        .or_else(|| opt_bool(node_obj, &["isActiveBranch", "is_active_branch"]))
        .unwrap_or(true);

    HistoryTreeNode {
        id,
        parent_id,
        role,
        preview,
        timestamp,
        depth,
        is_active_branch,
        entry_kind,
        can_fork,
    }
}

fn mark_active_branch(nodes: &mut [HistoryTreeNode], leaf_id: Option<&str>) {
    let Some(leaf) = leaf_id.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    let parent_by_id: HashMap<String, Option<String>> = nodes
        .iter()
        .map(|n| (n.id.clone(), n.parent_id.clone()))
        .collect();
    if !parent_by_id.contains_key(leaf) {
        return;
    }
    let mut active_ids = HashSet::new();
    let mut cursor = Some(leaf.to_string());
    while let Some(id) = cursor {
        if !active_ids.insert(id.clone()) {
            break;
        }
        cursor = parent_by_id.get(&id).cloned().flatten();
    }
    for node in nodes.iter_mut() {
        node.is_active_branch = active_ids.contains(&node.id);
    }
}

fn flatten_history_tree_nodes(
    items: &[JsonValue],
    default_depth: usize,
    out: &mut Vec<HistoryTreeNode>,
) {
    let mut stack: Vec<(&[JsonValue], usize)> = vec![(items, default_depth)];
    while let Some((slice, depth)) = stack.pop() {
        for (idx, item) in slice.iter().enumerate() {
            let node = build_history_tree_node(item, depth, out.len() + 1);
            let next_depth = node.depth + 1;
            out.push(node);
            if let Some(children) = item.get("children").and_then(JsonValue::as_array) {
                if !children.is_empty() {
                    if idx + 1 < slice.len() {
                        stack.push((&slice[idx + 1..], depth));
                    }
                    stack.push((children, next_depth));
                    break;
                }
            }
        }
    }
}

pub fn parse_history_tree(val: &JsonValue) -> Vec<HistoryTreeNode> {
    let (items, leaf_id) = match val {
        JsonValue::Array(arr) => (arr.as_slice(), None),
        JsonValue::Object(_) => {
            let leaf = opt_str(
                val,
                &["leafId", "leaf_id", "activeLeafId", "active_leaf_id"],
            );
            match val
                .get("nodes")
                .or_else(|| val.get("tree"))
                .or_else(|| val.get("entries"))
                .and_then(JsonValue::as_array)
            {
                Some(arr) => (arr, leaf),
                None => return Vec::new(),
            }
        }
        _ => return Vec::new(),
    };

    let mut out = Vec::new();
    flatten_history_tree_nodes(items, 0, &mut out);
    mark_active_branch(&mut out, leaf_id.as_deref());
    out
}

fn tree_skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

fn tree_scan_string(bytes: &[u8], start: usize) -> Option<usize> {
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    let mut escaped = false;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
        } else if b == b'\\' {
            escaped = true;
        } else if b == b'"' {
            return Some(i + 1);
        }
        i += 1;
    }
    None
}

fn tree_scan_value(bytes: &[u8], start: usize) -> Option<usize> {
    match bytes.get(start)? {
        b'"' => tree_scan_string(bytes, start),
        b'{' | b'[' => {
            let mut i = start;
            let mut depth: usize = 0;
            let mut in_string = false;
            let mut escaped = false;
            while i < bytes.len() {
                let b = bytes[i];
                if in_string {
                    if escaped {
                        escaped = false;
                    } else if b == b'\\' {
                        escaped = true;
                    } else if b == b'"' {
                        in_string = false;
                    }
                } else {
                    match b {
                        b'"' => in_string = true,
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth = depth.checked_sub(1)?;
                            if depth == 0 {
                                return Some(i + 1);
                            }
                        }
                        _ => {}
                    }
                }
                i += 1;
            }
            None
        }
        _ => {
            let mut i = start;
            while i < bytes.len()
                && !matches!(bytes[i], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
            {
                i += 1;
            }
            (i > start).then_some(i)
        }
    }
}

fn tree_object_fields(raw: &str) -> Option<Vec<(String, &str, &str)>> {
    let bytes = raw.as_bytes();
    let mut i = tree_skip_ws(bytes, 0);
    if bytes.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;
    let mut fields = Vec::new();
    loop {
        i = tree_skip_ws(bytes, i);
        if i >= bytes.len() {
            return None;
        }
        if bytes[i] == b'}' {
            break;
        }
        let key_end = tree_scan_string(bytes, i)?;
        let key_raw = &raw[i..key_end];
        let key: String = serde_json::from_str(key_raw).ok()?;
        i = tree_skip_ws(bytes, key_end);
        if bytes.get(i) != Some(&b':') {
            return None;
        }
        i = tree_skip_ws(bytes, i + 1);
        let val_end = tree_scan_value(bytes, i)?;
        fields.push((key, key_raw, &raw[i..val_end]));
        i = tree_skip_ws(bytes, val_end);
        match bytes.get(i) {
            Some(b',') => i += 1,
            Some(b'}') => break,
            _ => return None,
        }
    }
    Some(fields)
}

fn tree_array_elements(raw: &str) -> Option<Vec<&str>> {
    let bytes = raw.as_bytes();
    let mut i = tree_skip_ws(bytes, 0);
    if bytes.get(i) != Some(&b'[') {
        return None;
    }
    i += 1;
    let mut out = Vec::new();
    loop {
        i = tree_skip_ws(bytes, i);
        if i >= bytes.len() {
            return None;
        }
        if bytes[i] == b']' {
            break;
        }
        let val_end = tree_scan_value(bytes, i)?;
        out.push(&raw[i..val_end]);
        i = tree_skip_ws(bytes, val_end);
        match bytes.get(i) {
            Some(b',') => i += 1,
            Some(b']') => break,
            _ => return None,
        }
    }
    Some(out)
}

pub fn parse_history_tree_raw(raw: &str) -> Vec<HistoryTreeNode> {
    let trimmed = raw.trim().trim_start_matches('\u{feff}');
    if trimmed.is_empty() {
        return Vec::new();
    }
    if let Ok(val) = parse_json(trimmed) {
        return parse_history_tree(&val);
    }

    let (root_array, leaf_id) = if trimmed.starts_with('[') {
        (trimmed, None)
    } else if trimmed.starts_with('{') {
        let Some(fields) = tree_object_fields(trimmed) else {
            return Vec::new();
        };
        let mut leaf = None;
        let mut arr_slice = None;
        for (key, _, val_slice) in fields {
            match key.as_str() {
                "leafId" | "leaf_id" | "activeLeafId" | "active_leaf_id" if leaf.is_none() => {
                    leaf = serde_json::from_str::<String>(val_slice).ok();
                }
                "nodes" | "tree" | "entries"
                    if arr_slice.is_none() && val_slice.trim_start().starts_with('[') =>
                {
                    arr_slice = Some(val_slice);
                }
                _ => {}
            }
        }
        let Some(arr_slice) = arr_slice else {
            return Vec::new();
        };
        (arr_slice, leaf)
    } else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut stack: Vec<(&str, usize)> = Vec::new();
    if let Some(elems) = tree_array_elements(root_array) {
        for elem in elems.into_iter().rev() {
            stack.push((elem, 0));
        }
    }

    while let Some((item_raw, depth)) = stack.pop() {
        let Some(fields) = tree_object_fields(item_raw) else {
            continue;
        };
        let mut children_raw: Option<&str> = None;
        let mut shallow = String::with_capacity(item_raw.len().min(4096));
        shallow.push('{');
        let mut first = true;
        for (key, key_raw, val_slice) in fields {
            if key == "children" {
                children_raw = Some(val_slice);
                continue;
            }
            if !first {
                shallow.push(',');
            }
            first = false;
            shallow.push_str(key_raw);
            shallow.push(':');
            shallow.push_str(val_slice);
        }
        shallow.push('}');

        let Ok(shallow_val) = parse_json(&shallow) else {
            continue;
        };
        let node = build_history_tree_node(&shallow_val, depth, out.len() + 1);
        let next_depth = node.depth + 1;
        out.push(node);

        if let Some(children_slice) = children_raw {
            if let Some(children) = tree_array_elements(children_slice) {
                for child in children.into_iter().rev() {
                    stack.push((child, next_depth));
                }
            }
        }
    }

    mark_active_branch(&mut out, leaf_id.as_deref());
    out
}

pub(super) fn fork_candidate_items(val: &JsonValue) -> Option<&[JsonValue]> {
    match val {
        JsonValue::Array(items) => Some(items),
        JsonValue::Object(_) => val
            .get("messages")
            .or_else(|| val.get("candidates"))
            .or_else(|| val.get("entries"))
            .and_then(JsonValue::as_array),
        _ => None,
    }
}

pub fn parse_fork_candidates(val: &JsonValue) -> Vec<ForkCandidate> {
    fork_candidate_items(val)
        .unwrap_or_default()
        .iter()
        .filter_map(|item| {
            let entry_id = opt_str(item, &["entryId", "entry_id", "id"])?;
            if entry_id.trim().is_empty() {
                return None;
            }
            let role = match opt_str(item, &["role"]).as_deref() {
                Some("assistant") => "assistant".to_string(),
                _ => "user".to_string(),
            };
            Some(ForkCandidate {
                entry_id,
                role,
                preview: opt_str(item, &["preview", "text", "content"]).unwrap_or_default(),
                timestamp: opt_timestamp(item, &["timestamp", "createdAt", "created_at"])
                    .unwrap_or_else(|| "now".to_string()),
            })
        })
        .collect()
}

pub fn parse_model_option(
    val: &JsonValue,
    fallback_provider: &str,
    fallback_model_id: &str,
) -> ModelOption {
    let obj = val.get("model").unwrap_or(val);
    let provider = opt_str(obj, &["provider"]).unwrap_or_else(|| fallback_provider.to_string());
    let model_id = opt_str(obj, &["modelId", "model_id", "id"])
        .unwrap_or_else(|| fallback_model_id.to_string());
    let label = opt_str(obj, &["label", "name"]).unwrap_or_else(|| model_id.clone());
    ModelOption {
        provider,
        model_id,
        label,
    }
}

pub fn try_parse_model_option(val: &JsonValue) -> Option<ModelOption> {
    let obj = val
        .get("model")
        .filter(|v| matches!(v, JsonValue::Object(_)))
        .unwrap_or(val);
    if !matches!(obj, JsonValue::Object(_)) {
        return None;
    }
    let model_id = opt_str(obj, &["modelId", "model_id", "id"])?;
    let provider = opt_str(obj, &["provider"]).unwrap_or_else(|| "default".to_string());
    let label = opt_str(obj, &["label", "name"]).unwrap_or_else(|| model_id.clone());
    Some(ModelOption {
        provider,
        model_id,
        label,
    })
}

pub fn parse_models_list(val: &JsonValue) -> Vec<ModelOption> {
    let items = match val {
        JsonValue::Array(arr) => arr,
        JsonValue::Object(_) => match val.get("models").and_then(JsonValue::as_array) {
            Some(arr) => arr,
            None => return Vec::new(),
        },
        _ => return Vec::new(),
    };

    items.iter().filter_map(try_parse_model_option).collect()
}

pub fn parse_thinking_levels(val: &JsonValue) -> Vec<ThinkingLevel> {
    let items = match val {
        JsonValue::Array(arr) => arr,
        JsonValue::Object(_) => match val
            .get("levels")
            .or_else(|| val.get("thinkingLevels"))
            .or_else(|| val.get("thinking_levels"))
            .and_then(JsonValue::as_array)
        {
            Some(arr) => arr,
            None => return ThinkingLevel::all(),
        },
        _ => return ThinkingLevel::all(),
    };

    let parsed: Vec<ThinkingLevel> = items
        .iter()
        .filter_map(|v| v.as_str().and_then(ThinkingLevel::parse))
        .collect();
    if parsed.is_empty() {
        ThinkingLevel::all()
    } else {
        parsed
    }
}

pub fn parse_commands_list(val: &JsonValue) -> Vec<SlashOrSkillCommand> {
    let items = match val {
        JsonValue::Array(arr) => arr,
        JsonValue::Object(_) => match val.get("commands").and_then(JsonValue::as_array) {
            Some(arr) => arr,
            None => return Vec::new(),
        },
        _ => return Vec::new(),
    };

    items
        .iter()
        .filter_map(|item| {
            let name = opt_str(item, &["name"])?;
            let trigger = match opt_str(item, &["trigger"]).as_deref() {
                Some("$") => "$".to_string(),
                _ => "/".to_string(),
            };
            let description = opt_str(item, &["description"]).unwrap_or_default();
            let insert_text = opt_str(item, &["insertText", "insert_text"])
                .unwrap_or_else(|| format!("{}{} ", trigger, name));
            let source = opt_str(item, &["source"]);
            let location = opt_str(item, &["location", "path"]).or_else(|| {
                item.get("sourceInfo")
                    .or_else(|| item.get("source_info"))
                    .and_then(|info| opt_str(info, &["path", "location"]))
            });
            Some(SlashOrSkillCommand {
                trigger,
                name,
                description,
                insert_text,
                source,
                location,
            })
        })
        .collect()
}

pub(super) fn rpc_response_to_serde_value(resp: &PiRpcResponse) -> serde_json::Value {
    resp.data_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .unwrap_or(serde_json::Value::Null)
}

pub(super) fn normalize_session_stats_value(mut value: serde_json::Value) -> serde_json::Value {
    let Some(obj) = value.as_object_mut() else {
        return value;
    };
    let context_usage = obj
        .get("contextUsage")
        .or_else(|| obj.get("context_usage"))
        .and_then(|v| v.as_object())
        .cloned();
    if let Some(cu) = context_usage {
        let tokens = cu.get("tokens").cloned();
        let window = cu
            .get("contextWindow")
            .or_else(|| cu.get("context_window"))
            .cloned();
        let percent = cu.get("percent").cloned();
        let mut normalized_cu = serde_json::Map::new();
        if let Some(ref t) = tokens {
            normalized_cu.insert("tokens".to_string(), t.clone());
        }
        if let Some(ref w) = window {
            normalized_cu.insert("contextWindow".to_string(), w.clone());
        }
        if let Some(ref p) = percent {
            normalized_cu.insert("percent".to_string(), p.clone());
        }
        for (k, v) in &cu {
            normalized_cu.entry(k.clone()).or_insert_with(|| v.clone());
        }
        obj.insert(
            "contextUsage".to_string(),
            serde_json::Value::Object(normalized_cu),
        );
        if let Some(t) = tokens {
            obj.entry("contextTokens".to_string()).or_insert(t);
        }
        if let Some(w) = window {
            obj.entry("contextWindow".to_string()).or_insert(w);
        }
        if let Some(p) = percent {
            obj.entry("contextUsagePercent".to_string()).or_insert(p);
        }
    }
    value
}

pub(super) fn validate_queue_mode(field: &str, mode: &str) -> Result<String, String> {
    let trimmed = mode.trim();
    match trimmed {
        "all" | "one-at-a-time" => Ok(trimmed.to_string()),
        other => Err(format!(
            "{} must be 'all' or 'one-at-a-time' (got '{}')",
            field, other
        )),
    }
}

pub(super) fn resolve_export_html_path(raw_path: &str, project_root: Option<&Path>) -> PathBuf {
    let candidate = Path::new(raw_path.trim());
    if candidate.is_relative() {
        if let Some(root) = project_root {
            return root.join(candidate);
        }
    }
    candidate.to_path_buf()
}

fn read_allowed_export_html(raw_path: &str, project_root: Option<&Path>) -> Option<String> {
    let resolved = resolve_export_html_path(raw_path, project_root);
    let ext_ok = resolved
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("html") || ext.eq_ignore_ascii_case("htm"));
    if !ext_ok {
        return None;
    }
    let meta = fs::symlink_metadata(&resolved).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    let canonical = fs::canonicalize(&resolved).ok()?;
    let mut allowed_roots = Vec::new();
    if let Ok(tmp) = fs::canonicalize(env::temp_dir()) {
        allowed_roots.push(tmp);
    }
    if let Some(root) = project_root {
        if let Ok(canon_root) = fs::canonicalize(root) {
            allowed_roots.push(canon_root);
        }
    }
    if !allowed_roots.iter().any(|root| canonical.starts_with(root)) {
        return None;
    }
    fs::read_to_string(&canonical).ok()
}

pub fn parse_export_html(
    val: &JsonValue,
    fallback_path: Option<&str>,
    project_root: Option<&Path>,
) -> ExportHtmlResult {
    let raw_path = opt_str(val, &["path", "outputPath", "output_path"])
        .or_else(|| fallback_path.map(ToString::to_string))
        .unwrap_or_default();
    let trimmed = raw_path.trim();
    let path = if trimmed.is_empty() {
        String::new()
    } else {
        resolve_export_html_path(trimmed, project_root)
            .to_string_lossy()
            .to_string()
    };
    let html = opt_str(val, &["html", "content"]).unwrap_or_else(|| {
        if !path.is_empty() {
            read_allowed_export_html(&path, project_root).unwrap_or_default()
        } else {
            String::new()
        }
    });
    ExportHtmlResult { path, html }
}

pub(super) fn models_from_providers(providers: &[PublicProviderProfile]) -> Vec<ModelOption> {
    let mut out = Vec::new();
    for p in providers {
        for m in &p.models {
            out.push(ModelOption {
                provider: p.id.clone(),
                model_id: m.clone(),
                label: m.clone(),
            });
        }
    }
    out
}

pub fn default_catalog_models() -> Vec<ModelOption> {
    vec![
        ModelOption {
            provider: "anthropic".to_string(),
            model_id: "claude-sonnet-5-5".to_string(),
            label: "Claude Sonnet 5.5".to_string(),
        },
        ModelOption {
            provider: "anthropic".to_string(),
            model_id: "claude-opus-5".to_string(),
            label: "Claude Opus 5".to_string(),
        },
        ModelOption {
            provider: "openai".to_string(),
            model_id: "gpt-6.1-sol".to_string(),
            label: "GPT-6.1 Sol".to_string(),
        },
        ModelOption {
            provider: "google".to_string(),
            model_id: "gemini-2.5-pro".to_string(),
            label: "Gemini 2.5 Pro".to_string(),
        },
    ]
}

pub fn parse_pi_agent_models(val: &JsonValue) -> Vec<ModelOption> {
    let mut out = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    let mut push_unique = |provider: String, model_id: String, label: String| {
        let p = provider.trim();
        let m = model_id.trim();
        if p.is_empty() || m.is_empty() {
            return;
        }
        let key = (p.to_string(), m.to_string());
        if seen.insert(key) {
            let lbl = if label.trim().is_empty() {
                m.to_string()
            } else {
                label.trim().to_string()
            };
            out.push(ModelOption {
                provider: p.to_string(),
                model_id: m.to_string(),
                label: lbl,
            });
        }
    };

    if let Some(JsonValue::Object(providers)) = val.get("providers") {
        for (provider_id, provider_cfg) in providers {
            if let Some(models) = provider_cfg.get("models").and_then(JsonValue::as_array) {
                for item in models {
                    match item {
                        JsonValue::String(id) => {
                            push_unique(provider_id.clone(), id.clone(), id.clone());
                        }
                        JsonValue::Object(_) => {
                            if let Some(model_id) = opt_str(item, &["id", "modelId", "model_id"]) {
                                let provider = opt_str(item, &["provider"])
                                    .unwrap_or_else(|| provider_id.clone());
                                let label = opt_str(item, &["label", "name"])
                                    .unwrap_or_else(|| model_id.clone());
                                push_unique(provider, model_id, label);
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    for model in parse_models_list(val) {
        push_unique(model.provider, model.model_id, model.label);
    }

    out
}

pub fn load_pi_agent_models_from_path(path: &Path) -> Vec<ModelOption> {
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(val) = parse_json(&raw) else {
        return Vec::new();
    };
    parse_pi_agent_models(&val)
}

pub fn load_pi_agent_models() -> Vec<ModelOption> {
    let models_path = env::var("PI_CODING_AGENT_DIR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|dir| PathBuf::from(dir).join("models.json"))
        .or_else(|| {
            env::var("HOME")
                .ok()
                .or_else(|| env::var("USERPROFILE").ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(|home| {
                    PathBuf::from(home)
                        .join(".pi")
                        .join("agent")
                        .join("models.json")
                })
        });

    match models_path {
        Some(path) => load_pi_agent_models_from_path(&path),
        None => Vec::new(),
    }
}

pub fn merge_models_with_fallback(
    rpc_models: Vec<ModelOption>,
    provider_models: Vec<ModelOption>,
    agent_models: Vec<ModelOption>,
) -> Vec<ModelOption> {
    let mut seen: HashSet<(String, String)> = HashSet::new();
    let mut merged = Vec::new();
    for model in rpc_models
        .into_iter()
        .chain(provider_models)
        .chain(agent_models)
    {
        let p = model.provider.trim();
        let m = model.model_id.trim();
        if p.is_empty() || m.is_empty() {
            continue;
        }
        let key = (p.to_string(), m.to_string());
        if seen.insert(key) {
            merged.push(model);
        }
    }
    if merged.is_empty() {
        default_catalog_models()
    } else {
        merged
    }
}

pub(super) fn resolve_model_label(provider: &str, model_id: &str) -> String {
    default_catalog_models()
        .into_iter()
        .find(|m| m.provider == provider && m.model_id == model_id)
        .map(|m| m.label)
        .unwrap_or_else(|| model_id.to_string())
}

pub(super) fn fallback_model(models: &[ModelOption]) -> ModelOption {
    models.first().cloned().unwrap_or_else(|| {
        default_catalog_models()
            .into_iter()
            .next()
            .expect("default catalog must not be empty")
    })
}

pub(super) fn require_non_empty(field: &str, value: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(format!("{} must not be empty", field));
    }
    Ok(trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pi_session::MAX_TOOL_OUTPUT_BYTES;

    #[test]
    fn tool_call_and_tool_result_preserve_command_args_summary_exit_code_and_detail() {
        let raw = serde_json::json!({
            "messages": [
                {
                    "id": "a-1",
                    "role": "assistant",
                    "timestamp": "2026-12-03T10:00:00Z",
                    "content": [
                        {
                            "type": "toolCall",
                            "id": "tc-bash",
                            "name": "bash",
                            "arguments": { "command": "cargo test -p verity-core" }
                        },
                        {
                            "type": "toolCall",
                            "id": "tc-read",
                            "name": "read",
                            "arguments": { "path": "crates/verity-core/src/lib.rs" }
                        }
                    ]
                },
                {
                    "role": "toolResult",
                    "toolCallId": "tc-bash",
                    "isError": true,
                    "details": { "exitCode": 101 },
                    "content": [{ "type": "text", "text": "test result: FAILED. 1 failed" }]
                },
                {
                    "role": "toolResult",
                    "toolCallId": "tc-read",
                    "isError": false,
                    "content": [{ "type": "text", "text": "pub mod session;" }]
                }
            ]
        })
        .to_string();
        let parsed = parse_chat_messages(&parse_json(&raw).unwrap());
        assert_eq!(parsed.len(), 1);
        let calls = parsed[0].tool_calls.as_ref().expect("tool calls");
        assert_eq!(calls.len(), 2);

        assert_eq!(calls[0].id, "tc-bash");
        assert_eq!(
            calls[0].command.as_deref(),
            Some("cargo test -p verity-core")
        );
        assert_eq!(calls[0].exit_code, Some(101));
        assert_eq!(
            calls[0].detail.as_deref(),
            Some("test result: FAILED. 1 failed")
        );
        assert_eq!(calls[0].status, "error");

        assert_eq!(calls[1].id, "tc-read");
        assert_eq!(calls[1].command, None);
        assert_eq!(
            calls[1].args_summary.as_deref(),
            Some("crates/verity-core/src/lib.rs")
        );
        assert_eq!(calls[1].detail.as_deref(), Some("pub mod session;"));

        assert_eq!(
            summarize_tool_detail("{\n  \"task_id\": \"t-1\",\n  \"status\": \"cleaned\"\n}")
                .as_deref(),
            Some("t-1 (cleaned)")
        );
        assert_eq!(
            summarize_tool_detail("{\n  \"count\": 2\n}").as_deref(),
            Some("\"count\": 2")
        );
        assert_eq!(summarize_tool_detail("{\n}"), None);

        let oversized = "x".repeat(MAX_TOOL_OUTPUT_BYTES + 2048);
        let capped = truncate_tool_output(oversized);
        assert!(capped.len() <= MAX_TOOL_OUTPUT_BYTES);
        assert!(capped.contains("[truncated "));
    }

    #[test]
    fn custom_subagent_complete_message_reloads_as_notice() {
        let raw = serde_json::json!({
            "messages": [
                {
                    "id": "n-1",
                    "role": "custom",
                    "customType": "verity-subagent-complete",
                    "details": { "task_id": "task-1", "status": "completed" },
                    "timestamp": "2026-12-03T10:01:00Z",
                    "content": "[verity-subagent-complete] Background delegation finished (task-1)"
                },
                {
                    "id": "n-2",
                    "role": "assistant",
                    "timestamp": "2026-12-03T10:02:00Z",
                    "content": "[verity-subagent-complete] Background delegation finished (task-2)"
                }
            ]
        })
        .to_string();
        let parsed = parse_chat_messages(&parse_json(&raw).unwrap());
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].role, "notice");
        assert_eq!(
            parsed[0].custom_type.as_deref(),
            Some("verity-subagent-complete")
        );
        assert_eq!(
            parsed[0].details,
            Some(serde_json::json!({ "task_id": "task-1", "status": "completed" }))
        );
        assert_eq!(parsed[1].role, "notice");
        assert_eq!(parsed[1].details, None);
    }
}
