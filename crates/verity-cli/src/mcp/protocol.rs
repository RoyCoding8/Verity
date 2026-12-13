use crate::{cmd_cancel, cmd_cleanup, cmd_merge_approved, cmd_results, cmd_review};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use verity_core::delegation::Lifecycle;
use verity_core::json::{to_json_string, JsonValue};
use verity_core::mcp::McpEnvelope;
use verity_core::TaskId;

fn parse_id(id_str: &str) -> Value {
    serde_json::from_str(id_str).unwrap_or(Value::Null)
}

fn jsonrpc_result(id_str: &str, result: Value) -> String {
    format!(
        "{}\n",
        json!({"jsonrpc": "2.0", "id": parse_id(id_str), "result": result})
    )
}

pub(super) fn jsonrpc_error(id_str: &str, code: i32, message: &str) -> String {
    format!(
        "{}\n",
        json!({
            "jsonrpc": "2.0",
            "id": parse_id(id_str),
            "error": {"code": code, "message": message}
        })
    )
}

fn tool_text_response(id_str: &str, text: &str, is_error: bool) -> String {
    jsonrpc_result(
        id_str,
        json!({"content": [{"type": "text", "text": text}], "isError": is_error}),
    )
}

fn arg_str<'a>(args: &'a JsonValue, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(|v| v.as_str())
        .ok_or_else(|| format!("missing required string argument '{}'", key))
}

fn exec_delegate(
    args: &JsonValue,
    cancelled: Option<Arc<AtomicBool>>,
) -> Result<(String, bool), String> {
    let request = verity_core::delegation::DelegationRequest::from_json(&to_json_string(args))?;
    let mut options = verity_runtime::delegation::DelegateOptions::from_environment();
    if let Some(token) = cancelled {
        options.cancelled = token;
    }
    verity_runtime::delegation::delegate_with_options(request, options).map(|result| {
        let is_error = result.lifecycle != Lifecycle::Completed;
        let dto = result.to_consumer_dto(None, Vec::new());
        (dto.to_json(), is_error)
    })
}

fn tool_catalog() -> Value {
    let text = json!({"type": "string"});
    let repo = json!({"type": "object", "additionalProperties": false, "required": ["repo_path"], "properties": {"repo_path": text}});
    let review = json!({"type": "object", "additionalProperties": false, "required": ["repo_path", "task_id"], "properties": {"repo_path": text, "task_id": text}});
    let cleanup = json!({"type": "object", "additionalProperties": false, "required": ["repo_path", "task_id", "expected_candidate"], "properties": {"repo_path": text, "task_id": text, "expected_candidate": text}});
    json!({"tools": [
        {"name": "verity_delegate", "description": "Delegate audit, tested, formal, or explicitly unchecked native Pi work. Every writable worker receives a retained worktree. No automatic merge.", "inputSchema": verity_core::delegation::request_schema()},
        {"name": "verity_results", "description": "Read four-mode results with exact candidate identities and evidence.", "inputSchema": repo},
        {"name": "verity_review", "description": "Read a delegation result or legacy formal handoff without upgrading its claims.", "inputSchema": review},
        {"name": "verity_cleanup", "description": "Explicitly remove the matching clean inactive worker and candidate ref, retaining a tombstone.", "inputSchema": cleanup},
        {"name": "verity_cancel", "description": "Request cooperative controller cancellation; the running controller stops its worker/checker process tree and persists the outcome.", "inputSchema": review},
        {"name": "verity_capabilities", "description": "Describe supported adapters and their limits.", "inputSchema": {"type": "object", "additionalProperties": false}},
        {"name": "verity_merge_approved", "description": "Strict legacy formal approval with digest and compare-and-swap merge gate. Four-mode results do not authorize this operation.", "inputSchema": {"type": "object", "additionalProperties": false, "required": ["repo", "task_id", "target_ref", "approved_digest"], "properties": {"repo": {"type": "string", "description": "Repository root path."}, "task_id": {"type": "string", "description": "Legacy formal handoff task identifier."}, "target_ref": {"type": "string", "description": "Target branch or ref to merge into."}, "ref_name": {"type": "string", "description": "Legacy alias for target_ref."}, "approved_digest": {"type": "string", "description": "Approved 64-hex-character spec digest."}}}}
    ]})
}

fn exec_merge_approved(args: &JsonValue) -> Result<(String, bool), String> {
    let repo = Path::new(arg_str(args, "repo")?);
    let approved_digest = arg_str(args, "approved_digest")?;
    let task_id = TaskId::parse(arg_str(args, "task_id")?).map_err(|e| e.to_string())?;
    let target_ref = args
        .get("target_ref")
        .or_else(|| args.get("ref_name"))
        .and_then(JsonValue::as_str)
        .ok_or_else(|| "missing required string argument 'target_ref'".to_string())?;
    cmd_merge_approved(repo, &task_id, target_ref, approved_digest)
}

fn exec_results(repo: &Path) -> Result<(String, bool), String> {
    let (array_json, unreadable) = cmd_results(repo, true)?;
    if unreadable.is_empty() {
        return Ok((array_json, false));
    }
    let results: Value = serde_json::from_str(&array_json).map_err(|e| e.to_string())?;
    Ok((
        json!({
            "results": results,
            "unreadable": unreadable.iter().map(|e| json!({"task_id": e.task_id, "error": e.error})).collect::<Vec<_>>(),
        })
        .to_string(),
        false,
    ))
}

pub(super) fn handle_mcp_envelope(
    req: &JsonValue,
    envelope: McpEnvelope<'_>,
    cancelled: Option<Arc<AtomicBool>>,
) -> Option<String> {
    let id_str = envelope.id?;

    match envelope.method {
        "initialize" => Some(jsonrpc_result(
            &id_str,
            json!({
                "protocolVersion": "2025-03-26",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "verity-mcp", "version": env!("CARGO_PKG_VERSION")}
            }),
        )),
        "ping" => Some(jsonrpc_result(&id_str, json!({}))),
        "tools/list" => Some(jsonrpc_result(&id_str, tool_catalog())),
        "tools/call" => {
            let Some(params) = req.get("params") else {
                return Some(jsonrpc_error(&id_str, -32602, "missing params"));
            };
            let Some(tool_name) = params.get("name").and_then(|v| v.as_str()) else {
                return Some(jsonrpc_error(&id_str, -32602, "missing tool name"));
            };
            let empty_args = JsonValue::Object(Default::default());
            let tool_args = params.get("arguments").unwrap_or(&empty_args);
            if !matches!(tool_args, JsonValue::Object(_)) {
                return Some(jsonrpc_error(
                    &id_str,
                    -32602,
                    "arguments must be an object",
                ));
            }

            let outcome = match tool_name {
                "verity_delegate" => exec_delegate(tool_args, cancelled),
                "verity_results" => {
                    arg_str(tool_args, "repo_path").and_then(|repo| exec_results(Path::new(repo)))
                }
                "verity_review" => arg_str(tool_args, "repo_path")
                    .and_then(|repo| Ok((repo, arg_str(tool_args, "task_id")?)))
                    .and_then(|(repo, task)| cmd_review(Path::new(repo), task, true))
                    .map(|p| (p, false)),
                "verity_cleanup" => arg_str(tool_args, "repo_path")
                    .and_then(|repo| {
                        Ok((
                            repo,
                            arg_str(tool_args, "task_id")?,
                            arg_str(tool_args, "expected_candidate")?,
                        ))
                    })
                    .and_then(|(repo, task, expected)| {
                        cmd_cleanup(Path::new(repo), task, expected, true)
                    })
                    .map(|p| (p, false)),
                "verity_cancel" => arg_str(tool_args, "repo_path")
                    .and_then(|repo| Ok((repo, arg_str(tool_args, "task_id")?)))
                    .and_then(|(repo, task)| cmd_cancel(Path::new(repo), task))
                    .map(|p| (p, false)),
                "verity_capabilities" => {
                    Ok((verity_core::delegation::capabilities().to_string(), false))
                }
                "verity_run_readonly" | "verity_spawn_write" => Err(
                    "legacy execution tool retired; use verity_delegate with explicit execution and mode"
                        .to_string(),
                ),
                "verity_merge_approved" => exec_merge_approved(tool_args),
                _ => {
                    return Some(jsonrpc_error(
                        &id_str,
                        -32602,
                        &format!("unknown tool '{}'", tool_name),
                    ));
                }
            };
            match outcome {
                Ok((payload, is_err)) => Some(tool_text_response(&id_str, &payload, is_err)),
                Err(error) => Some(tool_text_response(&id_str, &error, true)),
            }
        }
        "notifications/initialized" => None,
        _ => Some(jsonrpc_error(&id_str, -32601, "method not found")),
    }
}
