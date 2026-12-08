use super::PiSessionError;
use crate::attachments::PendingAttachment;
use crate::extension_ui::{
    parse_extension_ui_effect, parse_extension_ui_request, DialogKind, ExtensionUiEffectPayload,
    ExtensionUiResponse,
};
use crate::fs_util::opt_str;
use serde::Serialize;
use std::fmt;
use verity_core::json::{parse_json, to_json_string, JsonValue};
use verity_core::session::SessionCommand;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct RequestId(pub(super) String);

impl RequestId {
    pub fn parse(raw: impl Into<String>) -> Result<Self, PiSessionError> {
        let s = raw.into();
        if s.trim().is_empty() {
            return Err(PiSessionError::Protocol(
                "request id must not be empty".to_string(),
            ));
        }
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PiRpcResponse {
    pub id: RequestId,
    pub command: Option<String>,
    pub success: bool,
    pub data_json: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PiRpcCommand {
    GetState,
    GetMessages,
    GetSessionStats,
    GetAvailableModels,
    SetModel {
        provider: String,
        model_id: String,
    },
    GetAvailableThinkingLevels,
    SetThinkingLevel {
        level: String,
    },
    GetCommands,
    NewSession {
        parent_session: Option<String>,
    },
    SwitchSession {
        session_path: String,
    },
    SetSessionName {
        name: String,
    },
    GetTree,
    GetForkMessages,
    Fork {
        entry_id: String,
    },
    Clone {
        entry_id: Option<String>,
    },
    ExportHtml {
        output_path: Option<String>,
    },
    Prompt {
        message: String,
        images: Vec<PendingAttachment>,
    },
    Compact {
        custom_instructions: Option<String>,
    },
    Steer {
        message: String,
        images: Vec<PendingAttachment>,
    },
    FollowUp {
        message: String,
        images: Vec<PendingAttachment>,
    },
    ClearQueue,
    Abort,
    AbortRetry,
    Bash {
        command: String,
        exclude_from_context: bool,
    },
    AbortBash,
    SetAutoCompaction {
        enabled: bool,
    },
    SetAutoRetry {
        enabled: bool,
    },
    SetSteeringMode {
        mode: String,
    },
    SetFollowUpMode {
        mode: String,
    },
    CycleModel,
    CycleThinkingLevel,
    GetLastAssistantText,
    ExtensionUiResponse(ExtensionUiResponse),
}

impl PiRpcCommand {
    pub fn command_type(&self) -> &'static str {
        match self {
            Self::GetState => "get_state",
            Self::GetMessages => "get_messages",
            Self::GetSessionStats => "get_session_stats",
            Self::GetAvailableModels => "get_available_models",
            Self::SetModel { .. } => "set_model",
            Self::GetAvailableThinkingLevels => "get_available_thinking_levels",
            Self::SetThinkingLevel { .. } => "set_thinking_level",
            Self::GetCommands => "get_commands",
            Self::NewSession { .. } => "new_session",
            Self::SwitchSession { .. } => "switch_session",
            Self::SetSessionName { .. } => "set_session_name",
            Self::GetTree => "get_tree",
            Self::GetForkMessages => "get_fork_messages",
            Self::Fork { .. } => "fork",
            Self::Clone { .. } => "clone",
            Self::ExportHtml { .. } => "export_html",
            Self::Prompt { .. } => "prompt",
            Self::Compact { .. } => "compact",
            Self::Steer { .. } => "steer",
            Self::FollowUp { .. } => "follow_up",
            Self::ClearQueue => "clear_queue",
            Self::Abort => "abort",
            Self::AbortRetry => "abort_retry",
            Self::Bash { .. } => "bash",
            Self::AbortBash => "abort_bash",
            Self::SetAutoCompaction { .. } => "set_auto_compaction",
            Self::SetAutoRetry { .. } => "set_auto_retry",
            Self::SetSteeringMode { .. } => "set_steering_mode",
            Self::SetFollowUpMode { .. } => "set_follow_up_mode",
            Self::CycleModel => "cycle_model",
            Self::CycleThinkingLevel => "cycle_thinking_level",
            Self::GetLastAssistantText => "get_last_assistant_text",
            Self::ExtensionUiResponse(_) => "extension_ui_response",
        }
    }

    pub(super) fn session_command(&self) -> Option<SessionCommand> {
        match self {
            Self::Prompt { .. } => Some(SessionCommand::SendPrompt),
            Self::Steer { .. } => Some(SessionCommand::Steer),
            Self::FollowUp { .. } => Some(SessionCommand::FollowUp),
            Self::ClearQueue => Some(SessionCommand::ClearQueue),
            Self::Compact { .. } => Some(SessionCommand::Compact),
            Self::SwitchSession { .. } => Some(SessionCommand::SwitchSession),
            Self::NewSession { .. } => Some(SessionCommand::NewSession),
            Self::Fork { .. } => Some(SessionCommand::Fork),
            Self::Clone { .. } => Some(SessionCommand::CloneSession),
            _ => None,
        }
    }

    pub fn to_jsonl(&self, request_id: &RequestId) -> String {
        if let Self::ExtensionUiResponse(resp) = self {
            return resp.to_jsonl();
        }

        let mut obj = serde_json::Map::new();
        obj.insert("id".to_string(), serde_json::json!(request_id.0));
        obj.insert("type".to_string(), serde_json::json!(self.command_type()));

        match self {
            Self::SetModel { provider, model_id } => {
                obj.insert("provider".to_string(), serde_json::json!(provider));
                obj.insert("modelId".to_string(), serde_json::json!(model_id));
            }
            Self::SetThinkingLevel { level } => {
                obj.insert("level".to_string(), serde_json::json!(level));
            }
            Self::NewSession {
                parent_session: Some(parent),
            } => {
                obj.insert("parentSession".to_string(), serde_json::json!(parent));
            }
            Self::SwitchSession { session_path } => {
                obj.insert("sessionPath".to_string(), serde_json::json!(session_path));
            }
            Self::SetSessionName { name } => {
                obj.insert("name".to_string(), serde_json::json!(name));
            }
            Self::Fork { entry_id }
            | Self::Clone {
                entry_id: Some(entry_id),
            } => {
                obj.insert("entryId".to_string(), serde_json::json!(entry_id));
            }
            Self::ExportHtml {
                output_path: Some(path),
            } => {
                obj.insert("outputPath".to_string(), serde_json::json!(path));
            }
            Self::Prompt { message, images }
            | Self::Steer { message, images }
            | Self::FollowUp { message, images } => {
                obj.insert("message".to_string(), serde_json::json!(message));
                if !images.is_empty() {
                    obj.insert(
                        "images".to_string(),
                        serde_json::to_value(wire_images(images))
                            .expect("serializing image attachments should not fail"),
                    );
                }
            }
            Self::Compact {
                custom_instructions: Some(instr),
            } => {
                obj.insert("customInstructions".to_string(), serde_json::json!(instr));
            }
            Self::Bash {
                command,
                exclude_from_context,
            } => {
                obj.insert("command".to_string(), serde_json::json!(command));
                obj.insert(
                    "excludeFromContext".to_string(),
                    serde_json::json!(exclude_from_context),
                );
            }
            Self::SetAutoCompaction { enabled } | Self::SetAutoRetry { enabled } => {
                obj.insert("enabled".to_string(), serde_json::json!(enabled));
            }
            Self::SetSteeringMode { mode } | Self::SetFollowUpMode { mode } => {
                obj.insert("mode".to_string(), serde_json::json!(mode));
            }
            _ => {}
        }

        serde_json::Value::Object(obj).to_string()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WireImage<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    mime_type: &'a str,
    data: &'a str,
    filename: &'a str,
}

fn wire_images(images: &[PendingAttachment]) -> Vec<WireImage<'_>> {
    images
        .iter()
        .map(|img| WireImage {
            kind: "image",
            mime_type: &img.mime_type,
            data: &img.base64_data,
            filename: &img.filename,
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TrackedDelegationSummary {
    pub tool_call_id: String,
    pub task_id: String,
    pub repo_path: String,
    pub launch_finished: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PiUiEvent {
    AgentSettled {
        summary: Option<String>,
        raw_json: String,
    },
    MessageStart {
        message_id: Option<String>,
        role: Option<String>,
        raw_json: String,
    },
    MessageUpdate {
        message_id: Option<String>,
        delta: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        thinking_delta: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        thinking_phase: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        thinking_content: Option<String>,
        raw_json: String,
    },
    MessageEnd {
        message_id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        role: Option<String>,
        stop_reason: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_message: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        thinking: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        custom_type: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        details: Option<serde_json::Value>,
        raw_json: String,
    },
    ToolExecutionStart {
        tool_call_id: Option<String>,
        tool_name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        args_summary: Option<String>,
        raw_json: String,
    },
    ToolExecutionUpdate {
        tool_call_id: Option<String>,
        tool_name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        partial_result: Option<String>,
        raw_json: String,
    },
    ToolExecutionEnd {
        tool_call_id: Option<String>,
        tool_name: Option<String>,
        is_error: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<String>,
        raw_json: String,
    },
    CompactionStart {
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        raw_json: String,
    },
    CompactionEnd {
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<String>,
        aborted: bool,
        will_retry: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_message: Option<String>,
        raw_json: String,
    },
    BashExecutionUpdate {
        #[serde(skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        is_error: bool,
        raw_json: String,
    },
    SessionInfoChanged {
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        session_id: Option<String>,
        raw_json: String,
    },
    ThinkingLevelChanged {
        #[serde(skip_serializing_if = "Option::is_none")]
        level: Option<String>,
        raw_json: String,
    },
    TurnStart {
        raw_json: String,
    },
    TurnEnd {
        summary: Option<String>,
        raw_json: String,
    },
    AgentStart {
        raw_json: String,
    },
    QueueUpdate {
        pending_count: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        steering: Option<Vec<String>>,
        #[serde(rename = "followUp", skip_serializing_if = "Option::is_none")]
        follow_up: Option<Vec<String>>,
        raw_json: String,
    },
    AutoRetryStart {
        attempt: Option<u64>,
        max_attempts: Option<u64>,
        delay_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error_message: Option<String>,
        raw_json: String,
    },
    AutoRetryEnd {
        attempt: Option<u64>,
        success: Option<bool>,
        #[serde(skip_serializing_if = "Option::is_none")]
        final_error: Option<String>,
        raw_json: String,
    },
    ExtensionUiRequest {
        id: String,
        kind: DialogKind,
        title: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        placeholder: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefill: Option<String>,
        options: Vec<String>,
        timeout_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        deadline_ms: Option<u64>,
        raw_json: String,
    },
    ExtensionUiClosed {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    #[serde(rename = "extension_ui_effect")]
    ExtensionUiEffect {
        #[serde(flatten)]
        effect: ExtensionUiEffectPayload,
        raw_json: String,
    },
    Error {
        message: String,
        raw_json: String,
    },
    DelegationsChanged {
        delegations: Vec<TrackedDelegationSummary>,
    },
    ProcessExited {
        exit_code: Option<i32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        stderr_tail: Option<String>,
    },
}

pub fn parse_pi_ui_event(val: &JsonValue, raw_json: &str) -> Option<PiUiEvent> {
    let event_type = val.get("type").and_then(JsonValue::as_str)?;
    let raw_json = raw_json.to_string();

    match event_type {
        "agent_settled" => Some(PiUiEvent::AgentSettled {
            summary: opt_str(val, &["summary"]),
            raw_json,
        }),
        "agent_end" => {
            let will_retry = val
                .get("willRetry")
                .or_else(|| val.get("will_retry"))
                .and_then(JsonValue::as_bool);
            let summary = opt_str(val, &["summary"]);
            match will_retry {
                None => Some(PiUiEvent::AgentSettled { summary, raw_json }),
                Some(_) => Some(PiUiEvent::TurnEnd { summary, raw_json }),
            }
        }
        "message_start" => Some(PiUiEvent::MessageStart {
            message_id: opt_str_or_nested(val, "message", &["messageId", "message_id", "id"]),
            role: opt_str_or_nested(val, "message", &["role"]),
            raw_json,
        }),
        "message_update" | "content_block_delta" => {
            let ame = val
                .get("assistantMessageEvent")
                .or_else(|| val.get("assistant_message_event"));
            let ame_type = ame.and_then(|o| o.get("type")).and_then(JsonValue::as_str);

            if matches!(
                ame_type,
                Some(
                    "toolcall_start"
                        | "toolcall_delta"
                        | "toolcall_end"
                        | "text_start"
                        | "start"
                        | "done"
                )
            ) {
                return None;
            }

            let (thinking_phase, thinking_content) = match ame_type {
                Some("thinking_start") => (Some("start".to_string()), None),
                Some("thinking_end") => (
                    Some("end".to_string()),
                    ame.and_then(|o| {
                        opt_non_empty_str(
                            o,
                            &[
                                "content",
                                "thinking",
                                "reasoning",
                                "reasoning_content",
                                "text",
                            ],
                        )
                    }),
                ),
                _ => (None, None),
            };

            let (delta, thinking_delta) = parse_message_update_deltas(val);
            Some(PiUiEvent::MessageUpdate {
                message_id: opt_str_or_nested(val, "message", &["messageId", "message_id", "id"]),
                delta,
                thinking_delta,
                thinking_phase,
                thinking_content,
                raw_json,
            })
        }
        "message_end" => {
            let (text, thinking) = extract_message_end_content(val);
            let custom_type = opt_str_or_nested(val, "message", &["customType", "custom_type"]);
            let details = val
                .get("message")
                .and_then(|m| m.get("details"))
                .and_then(json_value_to_serde)
                .or_else(|| val.get("details").and_then(json_value_to_serde));
            Some(PiUiEvent::MessageEnd {
                message_id: opt_str_or_nested(val, "message", &["messageId", "message_id", "id"]),
                role: opt_str_or_nested(val, "message", &["role"]),
                stop_reason: opt_str_or_nested(val, "message", &["stopReason", "stop_reason"]),
                error_message: opt_str_or_nested(
                    val,
                    "message",
                    &["errorMessage", "error_message", "error"],
                ),
                text,
                thinking,
                custom_type,
                details,
                raw_json,
            })
        }
        "tool_execution_start" => {
            let tool_name = opt_str(val, &["toolName", "tool_name", "name"]);
            let (command, args_summary) = extract_tool_command_and_args_summary(
                val,
                tool_name.as_deref().unwrap_or_default(),
            );
            Some(PiUiEvent::ToolExecutionStart {
                tool_call_id: opt_str(val, &["toolCallId", "tool_call_id", "id"]),
                tool_name,
                command,
                args_summary,
                raw_json,
            })
        }
        "tool_execution_update" => Some(PiUiEvent::ToolExecutionUpdate {
            tool_call_id: opt_str(val, &["toolCallId", "tool_call_id", "id"]),
            tool_name: opt_str(val, &["toolName", "tool_name", "name"]),
            partial_result: opt_tool_output_text(
                val,
                &["partialResult", "partial_result", "output", "delta"],
            )
            .map(truncate_tool_output),
            raw_json: truncate_tool_output(raw_json),
        }),
        "tool_execution_end" => Some(PiUiEvent::ToolExecutionEnd {
            tool_call_id: opt_str(val, &["toolCallId", "tool_call_id", "id"]),
            tool_name: opt_str(val, &["toolName", "tool_name", "name"]),
            is_error: val
                .get("isError")
                .or_else(|| val.get("is_error"))
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            exit_code: extract_tool_exit_code(val),
            result: opt_tool_output_text(
                val,
                &[
                    "result",
                    "output",
                    "content",
                    "partialResult",
                    "partial_result",
                ],
            )
            .map(truncate_tool_output),
            raw_json: truncate_tool_output(raw_json),
        }),
        "compaction_start" => Some(PiUiEvent::CompactionStart {
            reason: opt_str(val, &["reason"]),
            raw_json,
        }),
        "compaction_end" => Some(PiUiEvent::CompactionEnd {
            result: opt_str_or_json(val, &["result", "summary"]),
            aborted: val
                .get("aborted")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            will_retry: val
                .get("willRetry")
                .or_else(|| val.get("will_retry"))
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            error_message: opt_str(val, &["errorMessage", "error_message", "error"]),
            raw_json,
        }),
        "bash_execution_update" => Some(PiUiEvent::BashExecutionUpdate {
            command: opt_str(val, &["command"]),
            output: opt_str(val, &["output", "chunk", "delta", "text"]).map(truncate_tool_output),
            is_error: val
                .get("isError")
                .or_else(|| val.get("is_error"))
                .and_then(JsonValue::as_bool)
                .unwrap_or(false),
            raw_json: truncate_tool_output(raw_json),
        }),
        "session_info_changed" => Some(PiUiEvent::SessionInfoChanged {
            name: opt_str(val, &["name", "sessionName", "session_name"]),
            session_id: opt_str(val, &["sessionId", "session_id", "id"]),
            raw_json,
        }),
        "thinking_level_changed" => Some(PiUiEvent::ThinkingLevelChanged {
            level: opt_str(val, &["level", "thinkingLevel", "thinking_level"]),
            raw_json,
        }),
        "turn_start" => Some(PiUiEvent::TurnStart { raw_json }),
        "turn_end" => Some(PiUiEvent::TurnEnd {
            summary: opt_str(val, &["summary"]),
            raw_json,
        }),
        "agent_start" => Some(PiUiEvent::AgentStart { raw_json }),
        "queue_update" => {
            let steering = opt_string_array(val, &["steering"]);
            let follow_up = opt_string_array(val, &["followUp", "follow_up"]);
            let pending_count =
                opt_u64(val, &["pendingCount", "pending_count", "count"]).or_else(|| {
                    (steering.is_some() || follow_up.is_some()).then(|| {
                        let s_len = steering.as_ref().map_or(0, Vec::len);
                        let f_len = follow_up.as_ref().map_or(0, Vec::len);
                        (s_len + f_len) as u64
                    })
                });
            Some(PiUiEvent::QueueUpdate {
                pending_count,
                steering,
                follow_up,
                raw_json,
            })
        }
        "auto_retry_start" => Some(PiUiEvent::AutoRetryStart {
            attempt: opt_u64(val, &["attempt"]),
            max_attempts: opt_u64(val, &["maxAttempts", "max_attempts"]),
            delay_ms: opt_u64(val, &["delayMs", "delay_ms"]),
            error_message: opt_str(val, &["errorMessage", "error_message", "error", "reason"]),
            raw_json,
        }),
        "auto_retry_end" => Some(PiUiEvent::AutoRetryEnd {
            attempt: opt_u64(val, &["attempt"]),
            success: val.get("success").and_then(JsonValue::as_bool),
            final_error: opt_str(
                val,
                &[
                    "finalError",
                    "final_error",
                    "errorMessage",
                    "error_message",
                    "error",
                ],
            ),
            raw_json,
        }),
        "extension_ui_request" => {
            if let Ok(parsed) = parse_extension_ui_request(val) {
                return Some(PiUiEvent::ExtensionUiRequest {
                    id: parsed.id.as_str().to_string(),
                    kind: parsed.kind,
                    title: parsed.title,
                    message: parsed.message,
                    placeholder: parsed.placeholder,
                    prefill: parsed.prefill,
                    options: parsed.options,
                    timeout_ms: parsed.timeout_ms,
                    deadline_ms: parsed.deadline_ms,
                    raw_json,
                });
            }
            let effect = parse_extension_ui_effect(val)?;
            Some(PiUiEvent::ExtensionUiEffect { effect, raw_json })
        }
        "error" | "extension_error" => {
            let message = opt_str(
                val,
                &[
                    "error",
                    "message",
                    "errorMessage",
                    "error_message",
                    "reason",
                ],
            )
            .unwrap_or_else(|| "Pi reported an error".to_string());
            Some(PiUiEvent::Error { message, raw_json })
        }
        _ => None,
    }
}

fn opt_str_or_json(val: &JsonValue, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| match val.get(k) {
        Some(JsonValue::String(s)) => Some(s.clone()),
        Some(JsonValue::Null) | None => None,
        Some(other) => Some(to_json_string(other)),
    })
}

pub const MAX_TOOL_OUTPUT_BYTES: usize = 64 * 1024;

pub fn truncate_tool_output(text: String) -> String {
    truncate_head_tail(&text, MAX_TOOL_OUTPUT_BYTES)
}

pub fn truncate_head_tail(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let omitted = text.len().saturating_sub(max_bytes);
    let marker = format!("\n... [truncated {omitted} bytes] ...\n");
    if max_bytes <= marker.len() {
        let mut end = max_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        return text[..end].to_string();
    }
    let budget = max_bytes - marker.len();
    let head_budget = budget / 2;
    let tail_budget = budget - head_budget;

    let mut head_end = head_budget.min(text.len());
    while head_end > 0 && !text.is_char_boundary(head_end) {
        head_end -= 1;
    }

    let mut tail_start = text.len().saturating_sub(tail_budget);
    while tail_start < text.len() && !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    if tail_start < head_end {
        tail_start = head_end;
    }

    let mut out = String::with_capacity(head_end + marker.len() + (text.len() - tail_start));
    out.push_str(&text[..head_end]);
    out.push_str(&marker);
    out.push_str(&text[tail_start..]);
    out
}

pub fn extract_tool_output_text(val: &JsonValue) -> Option<String> {
    match val {
        JsonValue::Null => None,
        JsonValue::String(s) => Some(s.clone()),
        JsonValue::Object(_) => {
            if let Some(content) = val.get("content") {
                match content {
                    JsonValue::String(s) => return Some(s.clone()),
                    JsonValue::Array(blocks) => {
                        let mut parts = Vec::new();
                        for block in blocks {
                            if let Some(s) = block.as_str() {
                                parts.push(s.to_string());
                            } else if block.as_object().is_some() {
                                let is_text_or_untyped = matches!(
                                    block.get("type").and_then(JsonValue::as_str),
                                    Some("text") | None
                                );
                                if is_text_or_untyped {
                                    if let Some(t) = opt_str(block, &["text", "content"]) {
                                        parts.push(t);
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
            if let Some(s) = opt_str(val, &["output", "text"]) {
                return Some(s);
            }
            Some(to_json_string(val))
        }
        other => Some(to_json_string(other)),
    }
}

fn opt_i32_from_obj(val: &JsonValue, keys: &[&str]) -> Option<i32> {
    keys.iter().find_map(|k| match val.get(k) {
        Some(JsonValue::Number(n))
            if n.is_finite()
                && n.fract() == 0.0
                && *n >= i32::MIN as f64
                && *n <= i32::MAX as f64 =>
        {
            Some(*n as i32)
        }
        _ => None,
    })
}

pub fn extract_tool_exit_code(val: &JsonValue) -> Option<i32> {
    const KEYS: &[&str] = &["exitCode", "exit_code"];
    if let Some(code) = opt_i32_from_obj(val, KEYS) {
        return Some(code);
    }
    for container in ["details", "metadata"] {
        if let Some(nested) = val.get(container) {
            if let Some(code) = opt_i32_from_obj(nested, KEYS) {
                return Some(code);
            }
        }
    }
    for wrapper in ["result", "output", "partialResult", "partial_result"] {
        if let Some(wrapped) = val.get(wrapper) {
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

fn opt_tool_output_text(val: &JsonValue, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| val.get(k).and_then(extract_tool_output_text))
}

fn opt_str_or_nested(val: &JsonValue, nested_key: &str, keys: &[&str]) -> Option<String> {
    opt_str(val, keys).or_else(|| val.get(nested_key).and_then(|obj| opt_str(obj, keys)))
}

fn opt_non_empty_str(val: &JsonValue, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| {
            val.get(k)
                .and_then(JsonValue::as_str)
                .filter(|s| !s.is_empty())
        })
        .map(ToString::to_string)
}

pub(super) fn serde_value_to_json_value(v: serde_json::Value) -> JsonValue {
    match v {
        serde_json::Value::Null => JsonValue::Null,
        serde_json::Value::Bool(b) => JsonValue::Bool(b),
        serde_json::Value::Number(n) => JsonValue::Number(n.as_f64().unwrap_or(0.0)),
        serde_json::Value::String(s) => JsonValue::String(s),
        serde_json::Value::Array(arr) => {
            JsonValue::Array(arr.into_iter().map(serde_value_to_json_value).collect())
        }
        serde_json::Value::Object(map) => JsonValue::Object(
            map.into_iter()
                .map(|(k, v)| (k, serde_value_to_json_value(v)))
                .collect(),
        ),
    }
}

pub fn json_value_to_serde(val: &JsonValue) -> Option<serde_json::Value> {
    if matches!(val, JsonValue::Null) {
        return None;
    }
    serde_json::from_str(&to_json_string(val)).ok()
}

fn is_shell_tool_name(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "bash" | "shell" | "run_command" | "pwsh" | "sh" | "zsh" | "cmd" | "powershell"
    )
}

fn extract_tool_args_object(item: &JsonValue) -> Option<JsonValue> {
    let raw = item
        .get("arguments")
        .or_else(|| item.get("args"))
        .or_else(|| item.get("input"))?;
    match raw {
        JsonValue::Object(_) => Some(raw.clone()),
        JsonValue::String(s) => parse_json(s)
            .ok()
            .filter(|parsed| parsed.as_object().is_some()),
        _ => None,
    }
}

fn extract_mode_summary(args: &JsonValue) -> Option<String> {
    match args.get("mode") {
        Some(JsonValue::String(s)) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Some(JsonValue::Object(_)) => opt_str(args.get("mode")?, &["kind"])
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        _ => None,
    }
}

fn truncate_detail_str(text: &str) -> String {
    const MAX_DETAIL_BYTES: usize = 200;
    if text.len() > MAX_DETAIL_BYTES {
        let mut end = MAX_DETAIL_BYTES;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &text[..end])
    } else {
        text.to_string()
    }
}

fn is_bare_json_delimiter(line: &str) -> bool {
    matches!(line, "{" | "[" | "}" | "]" | "}," | "],")
}

pub fn summarize_tool_detail(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') {
        if let Ok(parsed) = parse_json(trimmed) {
            if parsed.as_object().is_some() {
                let task_id = opt_str(&parsed, &["task_id", "taskId"])
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let status = opt_str(&parsed, &["status", "lifecycle", "state"])
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let summary = opt_str(&parsed, &["summary", "message", "error", "reason"])
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty());
                let compact = match (task_id, status, summary) {
                    (Some(tid), Some(st), _) => Some(format!("{tid} ({st})")),
                    (Some(tid), None, _) => Some(tid),
                    (None, Some(st), Some(sum)) => Some(format!("{st}: {sum}")),
                    (None, None, Some(sum)) => Some(sum),
                    (None, Some(st), None) => Some(st),
                    (None, None, None) => None,
                };
                if let Some(line) = compact {
                    return Some(truncate_detail_str(&line));
                }
            }
        }
    }
    let first = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !is_bare_json_delimiter(line))?;
    Some(truncate_detail_str(first))
}

fn summarize_tool_args(args: &JsonValue) -> Option<String> {
    if let Some(task_id) = opt_str(args, &["task_id", "taskId"]).filter(|s| !s.trim().is_empty()) {
        let summary = match extract_mode_summary(args) {
            Some(mode) => format!("{} ({})", task_id.trim(), mode),
            None => task_id.trim().to_string(),
        };
        return summarize_tool_detail(&summary);
    }
    if let Some(primary) = opt_str(
        args,
        &[
            "path",
            "file_path",
            "filePath",
            "pattern",
            "query",
            "url",
            "target",
            "command",
            "goal",
        ],
    )
    .filter(|s| !s.trim().is_empty())
    {
        return summarize_tool_detail(primary.trim());
    }
    if let Some(mode) = extract_mode_summary(args) {
        return summarize_tool_detail(&mode);
    }
    None
}

pub fn extract_tool_command_and_args_summary(
    item: &JsonValue,
    tool_name: &str,
) -> (Option<String>, Option<String>) {
    let args_obj = extract_tool_args_object(item);
    let command = opt_str(item, &["command"])
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            if is_shell_tool_name(tool_name) {
                args_obj
                    .as_ref()
                    .and_then(|args| opt_str(args, &["command", "cmd"]))
                    .filter(|s| !s.trim().is_empty())
            } else {
                None
            }
        });
    let args_summary = opt_str(item, &["argsSummary", "args_summary"])
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            if command.is_none() {
                args_obj.as_ref().and_then(summarize_tool_args)
            } else {
                None
            }
        });
    (command, args_summary)
}

pub fn parse_jsonl_line(raw: &str) -> Option<JsonValue> {
    let trimmed = raw.trim().trim_start_matches('\u{feff}');
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(v) = parse_json(trimmed) {
        return Some(v);
    }
    serde_json::from_str::<serde_json::Value>(trimmed)
        .ok()
        .map(serde_value_to_json_value)
}

fn parse_nested_delta_object(delta_obj: &JsonValue) -> (Option<String>, Option<String>) {
    match delta_obj.get("type").and_then(JsonValue::as_str) {
        Some("text_delta") => (opt_non_empty_str(delta_obj, &["text", "delta"]), None),
        Some("thinking_delta") | Some("reasoning_delta") => (
            None,
            opt_non_empty_str(
                delta_obj,
                &[
                    "thinking",
                    "reasoning",
                    "reasoning_content",
                    "text",
                    "delta",
                ],
            ),
        ),
        None => (
            opt_non_empty_str(delta_obj, &["text", "delta"]),
            opt_non_empty_str(delta_obj, &["thinking", "reasoning", "reasoning_content"]),
        ),
        Some(_) => (None, None),
    }
}

fn parse_message_update_deltas(val: &JsonValue) -> (Option<String>, Option<String>) {
    if let Some(ame) = val
        .get("assistantMessageEvent")
        .or_else(|| val.get("assistant_message_event"))
    {
        if let Some(ame_type) = ame.get("type").and_then(JsonValue::as_str) {
            return match ame_type {
                "text_delta" => (opt_non_empty_str(ame, &["delta", "text"]), None),
                "thinking_delta" | "reasoning_delta" => (
                    None,
                    opt_non_empty_str(
                        ame,
                        &[
                            "delta",
                            "thinking",
                            "reasoning",
                            "reasoning_content",
                            "text",
                        ],
                    ),
                ),
                "content_block_delta" => {
                    if let Some(delta_obj) = ame.get("delta").filter(|d| d.as_object().is_some()) {
                        parse_nested_delta_object(delta_obj)
                    } else {
                        (
                            opt_non_empty_str(ame, &["delta", "text"]),
                            opt_non_empty_str(
                                ame,
                                &[
                                    "thinking",
                                    "thinking_delta",
                                    "thinkingDelta",
                                    "reasoning",
                                    "reasoning_content",
                                    "reasoning_delta",
                                    "reasoningDelta",
                                ],
                            ),
                        )
                    }
                }
                _ => (None, None),
            };
        }
    }

    parse_object_deltas(val)
        .or_else(|| val.get("message").and_then(parse_object_deltas))
        .unwrap_or((None, None))
}

fn parse_object_deltas(obj: &JsonValue) -> Option<(Option<String>, Option<String>)> {
    if let Some(delta_obj) = obj.get("delta").filter(|d| d.as_object().is_some()) {
        return Some(parse_nested_delta_object(delta_obj));
    }
    let text = opt_non_empty_str(obj, &["delta", "text"]);
    let thinking = opt_non_empty_str(
        obj,
        &[
            "thinking_delta",
            "thinkingDelta",
            "reasoning_delta",
            "reasoningDelta",
            "reasoning",
            "reasoning_content",
        ],
    );
    (text.is_some() || thinking.is_some()).then_some((text, thinking))
}

fn extract_message_end_content(val: &JsonValue) -> (Option<String>, Option<String>) {
    let Some(content) = val
        .get("message")
        .and_then(|m| m.get("content"))
        .or_else(|| val.get("content"))
    else {
        return (None, None);
    };

    match content {
        JsonValue::String(s) => {
            if s.is_empty() {
                (None, None)
            } else {
                (Some(s.clone()), None)
            }
        }
        JsonValue::Array(blocks) => {
            let mut text_parts = Vec::new();
            let mut thinking_parts = Vec::new();

            for block in blocks {
                if let Some(s) = block.as_str() {
                    if !s.is_empty() {
                        text_parts.push(s.to_string());
                    }
                    continue;
                }
                match block.get("type").and_then(JsonValue::as_str) {
                    Some("thinking") | Some("reasoning") => {
                        if let Some(t) = opt_str(block, &["thinking", "text", "content"]) {
                            if !t.is_empty() {
                                thinking_parts.push(t);
                            }
                        }
                    }
                    Some("text") => {
                        if let Some(t) = opt_str(block, &["text", "content"]) {
                            if !t.is_empty() {
                                text_parts.push(t);
                            }
                        }
                    }
                    None => {
                        if let Some(t) = opt_str(block, &["thinking"]) {
                            if !t.is_empty() {
                                thinking_parts.push(t);
                            }
                        } else if let Some(t) = opt_str(block, &["text", "content"]) {
                            if !t.is_empty() {
                                text_parts.push(t);
                            }
                        }
                    }
                    Some(_) => {}
                }
            }

            let text = if text_parts.is_empty() {
                None
            } else {
                Some(text_parts.join("\n"))
            };
            let thinking = if thinking_parts.is_empty() {
                None
            } else {
                Some(thinking_parts.join("\n"))
            };
            (text, thinking)
        }
        _ => (None, None),
    }
}

fn opt_u64(val: &JsonValue, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| match val.get(k) {
        Some(JsonValue::Number(n)) if *n >= 0.0 && n.is_finite() => Some(*n as u64),
        _ => None,
    })
}

fn opt_string_array(val: &JsonValue, keys: &[&str]) -> Option<Vec<String>> {
    let arr = keys.iter().find_map(|k| val.get(k)?.as_array())?;
    Some(
        arr.iter()
            .filter_map(|item| item.as_str().map(ToString::to_string))
            .collect(),
    )
}

pub(super) fn parse_rpc_response(val: &JsonValue) -> Option<PiRpcResponse> {
    if val.get("type").and_then(JsonValue::as_str) != Some("response") {
        return None;
    }
    let id = val
        .get("id")
        .and_then(JsonValue::as_str)
        .and_then(|s| RequestId::parse(s).ok())?;
    let command = opt_str(val, &["command"]);
    let error = opt_str(val, &["error", "errorMessage", "error_message"]);
    let success = val
        .get("success")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false)
        && error.is_none();
    let data_json = val.get("data").map(to_json_string);
    Some(PiRpcResponse {
        id,
        command,
        success,
        data_json,
        error,
    })
}

pub(super) fn parse_idless_response_error(val: &JsonValue, raw_json: &str) -> Option<PiUiEvent> {
    if val.get("type").and_then(JsonValue::as_str) != Some("response") {
        return None;
    }
    let has_valid_id = val
        .get("id")
        .and_then(JsonValue::as_str)
        .and_then(|s| RequestId::parse(s).ok())
        .is_some();
    if has_valid_id {
        return None;
    }
    let error = opt_str(val, &["error", "errorMessage", "error_message", "message"]);
    let explicit_failure = val.get("success").and_then(JsonValue::as_bool) == Some(false);
    if error.is_some() || explicit_failure {
        Some(PiUiEvent::Error {
            message: error.unwrap_or_else(|| "Pi RPC response error".to_string()),
            raw_json: raw_json.to_string(),
        })
    } else {
        None
    }
}

fn skip_json_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\r' | b'\n') {
        i += 1;
    }
    i
}

fn scan_json_string(bytes: &[u8], start: usize) -> Option<usize> {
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

fn scan_json_value(bytes: &[u8], start: usize) -> Option<usize> {
    match bytes.get(start)? {
        b'"' => scan_json_string(bytes, start),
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

pub(super) fn parse_deep_rpc_response(raw: &str) -> Option<PiRpcResponse> {
    let trimmed = raw.trim().trim_start_matches('\u{feff}');
    let bytes = trimmed.as_bytes();
    if bytes.first() != Some(&b'{') {
        return None;
    }

    let mut i = 1;
    let mut msg_type: Option<String> = None;
    let mut id_str: Option<String> = None;
    let mut command: Option<String> = None;
    let mut success_flag: Option<bool> = None;
    let mut error: Option<String> = None;
    let mut data_json: Option<String> = None;

    loop {
        i = skip_json_ws(bytes, i);
        if i >= bytes.len() {
            return None;
        }
        if bytes[i] == b'}' {
            break;
        }
        let key_end = scan_json_string(bytes, i)?;
        let key: String = serde_json::from_str(&trimmed[i..key_end]).ok()?;
        i = skip_json_ws(bytes, key_end);
        if bytes.get(i) != Some(&b':') {
            return None;
        }
        i = skip_json_ws(bytes, i + 1);
        let val_start = i;
        let val_end = scan_json_value(bytes, val_start)?;
        let val_slice = &trimmed[val_start..val_end];

        match key.as_str() {
            "type" => msg_type = serde_json::from_str::<String>(val_slice).ok(),
            "id" => id_str = serde_json::from_str::<String>(val_slice).ok(),
            "command" => command = serde_json::from_str::<String>(val_slice).ok(),
            "success" => success_flag = serde_json::from_str::<bool>(val_slice).ok(),
            "error" | "errorMessage" | "error_message" => {
                if error.is_none() {
                    error = serde_json::from_str::<String>(val_slice).ok();
                }
            }
            "data" => data_json = Some(val_slice.to_string()),
            _ => {}
        }

        i = skip_json_ws(bytes, val_end);
        match bytes.get(i) {
            Some(b',') => i += 1,
            Some(b'}') => break,
            _ => return None,
        }
    }

    if msg_type.as_deref() != Some("response") {
        return None;
    }
    let id = RequestId::parse(id_str?).ok()?;
    let success = success_flag.unwrap_or(false) && error.is_none();
    Some(PiRpcResponse {
        id,
        command,
        success,
        data_json,
        error,
    })
}
