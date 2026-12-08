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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_mcp_server_names_and_canonical_collisions() {
        assert_eq!(
            validate_mcp_server_name("  github-mcp_1  "),
            Ok("github-mcp_1".to_string())
        );
        assert_eq!(
            mcp_server_canonical_key("github-mcp"),
            mcp_server_canonical_key("github_mcp")
        );
        assert_ne!(
            mcp_server_canonical_key("github"),
            mcp_server_canonical_key("gitlab")
        );
        for invalid in ["", "   ", "my server", "a.b", "a/b", &"x".repeat(65)] {
            assert!(
                validate_mcp_server_name(invalid).is_err(),
                "expected invalid name: {invalid:?}"
            );
        }
    }

    #[test]
    fn validates_mcp_http_urls_against_pi_rules() {
        assert_eq!(
            validate_mcp_http_url("  https://mcp.example.com/mcp?v=2  "),
            Ok("https://mcp.example.com/mcp?v=2".to_string())
        );
        assert_eq!(
            validate_mcp_http_url("http://127.0.0.1:8080/mcp"),
            Ok("http://127.0.0.1:8080/mcp".to_string())
        );
        assert_eq!(
            validate_mcp_http_url("http://localhost:3000/mcp"),
            Ok("http://localhost:3000/mcp".to_string())
        );
        assert_eq!(
            validate_mcp_http_url("http://[::1]:3000/mcp"),
            Ok("http://[::1]:3000/mcp".to_string())
        );

        for invalid in [
            "",
            "http://example.com/mcp",
            "ftp://example.com/mcp",
            "https://user:pass@example.com/mcp",
            "https://example.com/mcp#frag",
            "https://example.com/has space",
        ] {
            assert!(
                validate_mcp_http_url(invalid).is_err(),
                "expected invalid URL: {invalid:?}"
            );
        }
    }

    #[test]
    fn validates_mcp_exposure_modes() {
        assert_eq!(validate_mcp_exposure("codemode"), Ok("codemode"));
        assert_eq!(validate_mcp_exposure("codemode-deferred"), Ok("codemode"));
        assert_eq!(validate_mcp_exposure("deferred"), Ok("deferred"));
        assert_eq!(validate_mcp_exposure("direct"), Ok("direct"));
        assert_eq!(validate_mcp_exposure("hidden"), Ok("hidden"));
        assert!(validate_mcp_exposure("sse").is_err());
    }
}
