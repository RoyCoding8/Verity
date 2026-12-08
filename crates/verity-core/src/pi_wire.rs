use crate::json::JsonValue;
use std::collections::BTreeSet;
use std::fmt;

pub const MAX_RPC_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_RPC_DEPTH: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireRole {
    User,
    Assistant,
    ToolResult,
    Other,
}

impl WireRole {
    pub fn parse_str(raw: &str) -> Self {
        match raw {
            "user" => Self::User,
            "assistant" => Self::Assistant,
            "toolResult" | "tool_result" | "tool" => Self::ToolResult,
            _ => Self::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireStopReason {
    Stop,
    Length,
    ToolUse,
    Aborted,
    Error,
    Unknown,
}

impl WireStopReason {
    pub fn parse_str(raw: &str) -> Self {
        match raw {
            "stop" | "end_turn" => Self::Stop,
            "length" | "max_tokens" => Self::Length,
            "toolUse" | "tool_use" | "tool_calls" => Self::ToolUse,
            "aborted" | "cancelled" | "canceled" => Self::Aborted,
            "error" => Self::Error,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PiWireError {
    ToolCallBudgetExceeded { used: usize, limit: usize },
    Protocol(String),
}

impl fmt::Display for PiWireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PiWireError::ToolCallBudgetExceeded { used, limit } => {
                write!(f, "tool call budget exceeded ({}/{})", used, limit)
            }
            PiWireError::Protocol(m) => write!(f, "pi rpc protocol error: {}", m),
        }
    }
}

impl std::error::Error for PiWireError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiTurnResult {
    pub final_text: String,
    pub tool_calls: usize,
    pub settled: bool,
}

pub fn check_record_depth_bytes(bytes: &[u8], max_depth: usize) -> bool {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let byte = bytes[i];
        if escaped {
            escaped = false;
        } else {
            match byte {
                b'\\' if in_string => escaped = true,
                b'"' => in_string = !in_string,
                b'[' | b'{' if !in_string => {
                    depth = depth.saturating_add(1);
                    if depth > max_depth {
                        return false;
                    }
                }
                b']' | b'}' if !in_string => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        i += 1;
    }
    true
}

pub fn check_record_depth(line: &str) -> Result<(), PiWireError> {
    if check_record_depth_bytes(line.as_bytes(), MAX_RPC_DEPTH) {
        Ok(())
    } else {
        Err(PiWireError::Protocol(
            "RPC record exceeds nesting limit".into(),
        ))
    }
}

pub fn extract_text_delta(val: &JsonValue) -> Option<&str> {
    if let Some(ame) = val.get("assistantMessageEvent") {
        return match ame.get("type").and_then(JsonValue::as_str) {
            Some("text_delta") => ame
                .get("delta")
                .or_else(|| ame.get("text"))
                .and_then(JsonValue::as_str),
            _ => None,
        };
    }
    val.get("delta").and_then(JsonValue::as_str)
}

pub fn verify_selected_state(
    state: &JsonValue,
    expected_provider: &str,
    expected_model: &str,
    expected_thinking: Option<&str>,
) -> Result<(), PiWireError> {
    let data = state
        .get("data")
        .ok_or_else(|| PiWireError::Protocol("missing state data".into()))?;
    let model = data
        .get("model")
        .ok_or_else(|| PiWireError::Protocol("missing selected model".into()))?;
    if model.get("provider").and_then(JsonValue::as_str) != Some(expected_provider)
        || model
            .get("id")
            .or_else(|| model.get("modelId"))
            .and_then(JsonValue::as_str)
            != Some(expected_model)
    {
        return Err(PiWireError::Protocol(
            "selected model/provider mismatch; no fallback allowed".into(),
        ));
    }
    if expected_thinking
        .is_some_and(|level| data.get("thinkingLevel").and_then(JsonValue::as_str) != Some(level))
    {
        return Err(PiWireError::Protocol(
            "selected thinking level mismatch".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Default)]
pub struct PromptTurn {
    text: String,
    tool_calls: usize,
    assistant_failure: Option<String>,
    seen_tool_call_ids: BTreeSet<String>,
    pending_unnamed_tool_calls: usize,
    settled: bool,
}

impl PromptTurn {
    pub fn accept(
        &mut self,
        event: &JsonValue,
        prompt_id: &str,
        tool_limit: usize,
    ) -> Result<bool, PiWireError> {
        let event_type = event
            .get("type")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| PiWireError::Protocol("missing RPC event type".into()))?;
        match event_type {
            "response" if event.get("id").and_then(JsonValue::as_str) == Some(prompt_id) => {
                if event.get("command").and_then(JsonValue::as_str) != Some("prompt") {
                    return Err(PiWireError::Protocol(
                        "unexpected command in prompt response".into(),
                    ));
                }
                match event.get("success").and_then(JsonValue::as_bool) {
                    Some(true) => {
                        if event
                            .get("data")
                            .and_then(|data| data.get("disposition"))
                            .and_then(JsonValue::as_str)
                            == Some("handled")
                        {
                            return Err(PiWireError::Protocol(
                                "worker handled the prompt without starting a run".into(),
                            ));
                        }
                    }
                    Some(false) => {
                        return Err(protocol_error(event, "error", "prompt rejected"));
                    }
                    None => {
                        return Err(PiWireError::Protocol(
                            "missing prompt response status".into(),
                        ));
                    }
                }
            }
            "error" => return Err(protocol_error(event, "error", "worker error")),
            "agent_settled" if event.get("aborted").and_then(JsonValue::as_bool) == Some(true) => {
                return Err(PiWireError::Protocol("prompt aborted".into()));
            }
            "agent_start" => {
                self.assistant_failure = None;
                self.text.clear();
                self.pending_unnamed_tool_calls = 0;
            }
            "message_start" if event.get("message").is_some_and(is_assistant) => {
                self.text.clear();
                self.pending_unnamed_tool_calls = 0;
            }
            "message_update" => {
                if let Some(delta) = extract_text_delta(event) {
                    if self.text.len().saturating_add(delta.len()) > MAX_RPC_BYTES {
                        return Err(PiWireError::Protocol(
                            "RPC answer exceeds size limit".into(),
                        ));
                    }
                    self.text.push_str(delta);
                }
            }
            "message_end" => {
                if let Some(message) = event.get("message").filter(|message| is_assistant(message))
                {
                    self.record_message(message)?;
                }
            }
            "tool_call" => {
                let counted = if let Some(call_id) = extract_tool_call_id(event) {
                    self.seen_tool_call_ids.insert(call_id.to_string())
                } else {
                    self.pending_unnamed_tool_calls =
                        self.pending_unnamed_tool_calls.saturating_add(1);
                    true
                };
                if counted {
                    self.count_tool_call(tool_limit)?;
                }
            }
            "tool_execution_start" => {
                let counted = if let Some(call_id) = extract_tool_call_id(event) {
                    self.seen_tool_call_ids.insert(call_id.to_string())
                } else if self.pending_unnamed_tool_calls > 0 {
                    self.pending_unnamed_tool_calls -= 1;
                    false
                } else {
                    true
                };
                if counted {
                    self.count_tool_call(tool_limit)?;
                }
            }
            "auto_retry_end"
                if event.get("success").and_then(JsonValue::as_bool) == Some(false) =>
            {
                return Err(protocol_error(
                    event,
                    "finalError",
                    "automatic retry failed",
                ));
            }
            "agent_end" => {
                self.pending_unnamed_tool_calls = 0;
                if let Some(message) = event
                    .get("messages")
                    .and_then(JsonValue::as_array)
                    .and_then(|messages| {
                        messages.iter().rev().find(|message| is_assistant(message))
                    })
                {
                    self.record_message(message)?;
                }
                match event.get("willRetry").and_then(JsonValue::as_bool) {
                    Some(true) => {
                        self.text.clear();
                        self.assistant_failure = None;
                    }
                    Some(false) => {}
                    None => return self.settle(event),
                }
            }
            "agent_settled" => return self.settle(event),
            _ => {}
        }
        Ok(false)
    }

    fn count_tool_call(&mut self, tool_limit: usize) -> Result<(), PiWireError> {
        self.tool_calls = self.tool_calls.saturating_add(1);
        if self.tool_calls > tool_limit {
            return Err(PiWireError::ToolCallBudgetExceeded {
                used: self.tool_calls,
                limit: tool_limit,
            });
        }
        Ok(())
    }

    fn record_message(&mut self, message: &JsonValue) -> Result<(), PiWireError> {
        let reason = message
            .get("stopReason")
            .or_else(|| message.get("stop_reason"))
            .and_then(JsonValue::as_str)
            .map(WireStopReason::parse_str);
        let error = message
            .get("errorMessage")
            .and_then(JsonValue::as_str)
            .filter(|s| !s.is_empty());
        self.assistant_failure = match reason {
            Some(WireStopReason::Error) => Some(error.unwrap_or("assistant failed").into()),
            Some(WireStopReason::Aborted) => Some(error.unwrap_or("prompt aborted").into()),
            Some(WireStopReason::Length) => {
                Some(error.unwrap_or("assistant reached the token limit").into())
            }
            _ => error.map(str::to_string),
        };
        if let Some(parts) = message.get("content").and_then(JsonValue::as_array) {
            let mut next_text = String::new();
            for text in parts
                .iter()
                .filter(|part| part.get("type").and_then(JsonValue::as_str) == Some("text"))
                .filter_map(|part| part.get("text").and_then(JsonValue::as_str))
            {
                if next_text.len().saturating_add(text.len()) > MAX_RPC_BYTES {
                    return Err(PiWireError::Protocol(
                        "RPC answer exceeds size limit".into(),
                    ));
                }
                next_text.push_str(text);
            }
            self.text = next_text;
        }
        Ok(())
    }

    fn settle(&mut self, event: &JsonValue) -> Result<bool, PiWireError> {
        if self.text.is_empty() {
            if let Some(summary) = event.get("summary").and_then(JsonValue::as_str) {
                if summary.len() > MAX_RPC_BYTES {
                    return Err(PiWireError::Protocol(
                        "RPC answer exceeds size limit".into(),
                    ));
                }
                self.text.push_str(summary);
            }
        }
        self.settled = true;
        Ok(true)
    }

    pub fn tool_calls(&self) -> usize {
        self.tool_calls
    }

    pub fn finish(self) -> Result<PiTurnResult, PiWireError> {
        if let Some(error) = self.assistant_failure {
            return Err(PiWireError::Protocol(error));
        }
        Ok(PiTurnResult {
            final_text: self.text,
            tool_calls: self.tool_calls,
            settled: self.settled,
        })
    }
}

fn extract_tool_call_id(event: &JsonValue) -> Option<&str> {
    event
        .get("toolCallId")
        .or_else(|| event.get("tool_call_id"))
        .or_else(|| event.get("id"))
        .and_then(JsonValue::as_str)
        .filter(|s| !s.is_empty())
}

fn is_assistant(message: &JsonValue) -> bool {
    message
        .get("role")
        .and_then(JsonValue::as_str)
        .map(WireRole::parse_str)
        == Some(WireRole::Assistant)
}

pub fn protocol_error(event: &JsonValue, key: &str, fallback: &str) -> PiWireError {
    PiWireError::Protocol(
        event
            .get(key)
            .and_then(JsonValue::as_str)
            .unwrap_or(fallback)
            .into(),
    )
}

fn contains_status_code(haystack: &str, code: &str) -> bool {
    let bytes = haystack.as_bytes();
    let needle = code.as_bytes();
    if bytes.len() < needle.len() {
        return false;
    }
    for i in 0..=bytes.len() - needle.len() {
        if &bytes[i..i + needle.len()] == needle {
            let before_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
            let after_ok =
                i + needle.len() == bytes.len() || !bytes[i + needle.len()].is_ascii_digit();
            if before_ok && after_ok {
                return true;
            }
        }
    }
    false
}

pub fn is_upstream_unavailable_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    contains_status_code(&lower, "503")
        || contains_status_code(&lower, "429")
        || lower.contains("auth_unavailable")
        || lower.contains("overload")
        || lower.contains("service unavailable")
}
