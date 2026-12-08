use crate::provider::validate_provider_id_bytes;
use crate::url::validate_external_open_url;

pub fn validate_mcp_server_name(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    validate_provider_id_bytes(trimmed.as_bytes()).map_err(|_| {
        "MCP server name must be 1..=64 ASCII letters, digits, '-' or '_'".to_string()
    })?;
    Ok(trimmed.to_string())
}

pub fn mcp_server_canonical_key(name: &str) -> String {
    name.bytes()
        .map(|b| if b == b'-' { '_' } else { b as char })
        .collect()
}

pub fn validate_mcp_http_url(raw: &str) -> Result<String, String> {
    let validated = validate_external_open_url(raw).map_err(|err| err.to_string())?;
    if validated.contains('#') {
        return Err("MCP server URL cannot contain '#' fragment".to_string());
    }
    Ok(validated)
}

pub fn validate_mcp_exposure(raw: &str) -> Result<&'static str, String> {
    match raw.trim() {
        "codemode" | "codemode-deferred" => Ok("codemode"),
        "deferred" => Ok("deferred"),
        "direct" => Ok("direct"),
        "hidden" => Ok("hidden"),
        other => Err(format!(
            "unsupported MCP exposure '{other}' (expected codemode, deferred, direct, or hidden)"
        )),
    }
}
