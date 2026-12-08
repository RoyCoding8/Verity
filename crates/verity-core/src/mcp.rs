use crate::json::{escape_json_string, JsonValue};

pub const MAX_SAFE_JSONRPC_ID: f64 = 9_007_199_254_740_991.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpEnvelope<'a> {
    pub method: &'a str,
    pub id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct McpEnvelopeError {
    pub code: i32,
    pub message: &'static str,
}

pub fn is_valid_jsonrpc_number_id(n: f64) -> bool {
    n.is_finite() && n.fract() == 0.0 && n.abs() <= MAX_SAFE_JSONRPC_ID
}

pub fn validate_jsonrpc_id(id: &JsonValue) -> Result<String, &'static str> {
    match id {
        JsonValue::Number(n) if is_valid_jsonrpc_number_id(*n) => Ok((*n as i64).to_string()),
        JsonValue::String(s) => Ok(escape_json_string(s)),
        _ => Err("invalid request id"),
    }
}

pub fn parse_mcp_envelope(req: &JsonValue) -> Result<McpEnvelope<'_>, McpEnvelopeError> {
    let Some(method) = req.get("method").and_then(JsonValue::as_str) else {
        return Err(McpEnvelopeError {
            code: -32600,
            message: "invalid request",
        });
    };
    if req.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0") {
        return Err(McpEnvelopeError {
            code: -32600,
            message: "invalid JSON-RPC version",
        });
    }
    let id = match req.get("id") {
        None => None,
        Some(raw_id) => match validate_jsonrpc_id(raw_id) {
            Ok(canonical) => Some(canonical),
            Err(message) => {
                return Err(McpEnvelopeError {
                    code: -32600,
                    message,
                })
            }
        },
    };
    Ok(McpEnvelope { method, id })
}
