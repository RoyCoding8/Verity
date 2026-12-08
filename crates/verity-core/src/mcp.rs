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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::parse_json;

    #[test]
    fn validate_jsonrpc_id_accepts_safe_ints_and_strings_only() {
        assert_eq!(validate_jsonrpc_id(&JsonValue::Number(0.0)), Ok("0".into()));
        assert_eq!(
            validate_jsonrpc_id(&JsonValue::Number(-0.0)),
            Ok("0".into())
        );
        assert_eq!(
            validate_jsonrpc_id(&JsonValue::Number(MAX_SAFE_JSONRPC_ID)),
            Ok("9007199254740991".into())
        );
        assert_eq!(
            validate_jsonrpc_id(&JsonValue::String("req-1".into())),
            Ok("\"req-1\"".into())
        );

        assert!(validate_jsonrpc_id(&JsonValue::Null).is_err());
        assert!(validate_jsonrpc_id(&JsonValue::Bool(true)).is_err());
        assert!(validate_jsonrpc_id(&JsonValue::Array(vec![])).is_err());
        assert!(validate_jsonrpc_id(&JsonValue::Number(1.5)).is_err());
        assert!(validate_jsonrpc_id(&JsonValue::Number(f64::NAN)).is_err());
        assert!(validate_jsonrpc_id(&JsonValue::Number(f64::INFINITY)).is_err());
        assert!(validate_jsonrpc_id(&JsonValue::Number(9_007_199_254_740_992.0)).is_err());
    }

    #[test]
    fn parse_mcp_envelope_rejects_invalid_version_method_and_id() {
        let ok = parse_json(r#"{"jsonrpc":"2.0","method":"ping","id":42}"#).unwrap();
        assert_eq!(
            parse_mcp_envelope(&ok),
            Ok(McpEnvelope {
                method: "ping",
                id: Some("42".into())
            })
        );

        let notif = parse_json(r#"{"jsonrpc":"2.0","method":"notifications/cancelled"}"#).unwrap();
        assert_eq!(
            parse_mcp_envelope(&notif),
            Ok(McpEnvelope {
                method: "notifications/cancelled",
                id: None
            })
        );

        let bad_id = parse_json(r#"{"jsonrpc":"2.0","method":"ping","id":null}"#).unwrap();
        assert_eq!(
            parse_mcp_envelope(&bad_id),
            Err(McpEnvelopeError {
                code: -32600,
                message: "invalid request id"
            })
        );

        let bad_ver = parse_json(r#"{"jsonrpc":"1.0","method":"ping","id":1}"#).unwrap();
        assert_eq!(
            parse_mcp_envelope(&bad_ver),
            Err(McpEnvelopeError {
                code: -32600,
                message: "invalid JSON-RPC version"
            })
        );
    }
}
