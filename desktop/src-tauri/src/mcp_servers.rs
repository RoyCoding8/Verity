use crate::fs_util::{acquire_store_lock, atomic_write_bytes};
use crate::pi_ipc::run_blocking;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use verity_core::mcp_config::{
    mcp_server_canonical_key, validate_mcp_exposure, validate_mcp_http_url,
    validate_mcp_server_name,
};

static MCP_STORE_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpScope {
    User,
    Workspace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpTransport {
    Stdio,
    Http,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerEntry {
    pub name: String,
    pub scope: McpScope,
    pub transport: McpTransport,
    pub enabled: bool,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    pub url: Option<String>,
    pub env: BTreeMap<String, String>,
    pub headers: BTreeMap<String, String>,
    pub description: Option<String>,
    pub timeout: Option<u64>,
    pub exposure: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerListResponse {
    pub config_path: String,
    pub servers: Vec<McpServerEntry>,
}

fn default_enabled() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct McpServerInput {
    pub name: String,
    pub transport: McpTransport,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub timeout: Option<u64>,
    #[serde(default)]
    pub exposure: Option<String>,
}

fn non_empty_env(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

pub fn default_pi_agent_dir() -> Result<PathBuf, String> {
    if let Some(agent_dir) = non_empty_env("PI_CODING_AGENT_DIR") {
        return Ok(PathBuf::from(agent_dir));
    }
    if let Some(home) = non_empty_env("HOME").or_else(|| non_empty_env("USERPROFILE")) {
        return Ok(PathBuf::from(home).join(".pi").join("agent"));
    }
    if let (Some(drive), Some(path)) = (non_empty_env("HOMEDRIVE"), non_empty_env("HOMEPATH")) {
        return Ok(PathBuf::from(format!("{drive}{path}"))
            .join(".pi")
            .join("agent"));
    }
    Err("could not determine user home directory for Pi MCP config".to_string())
}

pub fn resolve_mcp_config_path(
    scope: McpScope,
    project_path: Option<&str>,
) -> Result<PathBuf, String> {
    match scope {
        McpScope::User => Ok(default_pi_agent_dir()?.join("mcp.json")),
        McpScope::Workspace => {
            let raw = project_path
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    "a workspace project must be active to manage workspace MCP servers".to_string()
                })?;
            let dir = PathBuf::from(raw);
            if !dir.is_dir() {
                return Err(format!(
                    "workspace directory does not exist: {}",
                    dir.display()
                ));
            }
            Ok(dir.join(".pi").join("mcp.json"))
        }
    }
}

fn read_root_object(path: &Path) -> Result<Map<String, Value>, String> {
    let raw = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Map::new()),
        Err(err) => return Err(format!("failed to read {}: {err}", path.display())),
    };
    if raw.trim().is_empty() {
        return Ok(Map::new());
    }
    let parsed: Value = serde_json::from_str(&raw)
        .map_err(|err| format!("failed to parse {}: {err}", path.display()))?;
    match parsed {
        Value::Object(map) => Ok(map),
        _ => Err(format!("{} must contain a JSON object", path.display())),
    }
}

fn write_root_object(path: &Path, root: &Map<String, Value>) -> Result<(), String> {
    let mut rendered = serde_json::to_string_pretty(&Value::Object(root.clone()))
        .map_err(|err| format!("failed to serialize MCP config: {err}"))?;
    rendered.push('\n');
    atomic_write_bytes(path, rendered.as_bytes(), true)
}

fn parse_string_map(value: Option<&Value>) -> BTreeMap<String, String> {
    let Some(obj) = value.and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    obj.iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
        .collect()
}

fn parse_server_entry(name: &str, scope: McpScope, value: &Value) -> Option<McpServerEntry> {
    let obj = value.as_object()?;
    let explicit_type = obj.get("type").and_then(Value::as_str).map(str::trim);
    let url = obj
        .get("url")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let command = obj
        .get("command")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let transport = match explicit_type {
        Some("http") | Some("streamable-http") => McpTransport::Http,
        Some("stdio") => McpTransport::Stdio,
        Some(_) => return None,
        None => {
            if url.is_some() && command.is_none() {
                McpTransport::Http
            } else if command.is_some() {
                McpTransport::Stdio
            } else {
                return None;
            }
        }
    };

    let args = obj
        .get("args")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    let cwd = obj
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
    let description = obj
        .get("description")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let timeout = obj
        .get("timeout")
        .and_then(Value::as_u64)
        .filter(|secs| *secs > 0);
    let exposure = obj
        .get("exposure")
        .and_then(Value::as_str)
        .and_then(|raw| validate_mcp_exposure(raw).ok())
        .map(ToString::to_string);

    Some(McpServerEntry {
        name: name.to_string(),
        scope,
        transport,
        enabled,
        command,
        args,
        cwd,
        url,
        env: parse_string_map(obj.get("env")),
        headers: parse_string_map(obj.get("headers")),
        description,
        timeout,
        exposure,
    })
}

fn sanitize_kv_map(
    raw: &BTreeMap<String, String>,
    label: &str,
) -> Result<BTreeMap<String, String>, String> {
    let mut cleaned = BTreeMap::new();
    for (k, v) in raw {
        let key = k.trim();
        if key.is_empty() {
            return Err(format!("{label} key cannot be empty"));
        }
        if key.chars().any(|c| c.is_control() || c == '=') {
            return Err(format!("invalid {label} key '{key}'"));
        }
        cleaned.insert(key.to_string(), v.clone());
    }
    Ok(cleaned)
}

fn kv_map_to_json(map: &BTreeMap<String, String>) -> Value {
    let mut obj = Map::new();
    for (k, v) in map {
        obj.insert(k.clone(), Value::String(v.clone()));
    }
    Value::Object(obj)
}

pub fn list_mcp_servers_at(path: &Path, scope: McpScope) -> Result<McpServerListResponse, String> {
    let root = read_root_object(path)?;
    let mut servers = Vec::new();
    if let Some(mcp_servers) = root.get("mcpServers").and_then(Value::as_object) {
        for (name, value) in mcp_servers {
            if let Some(entry) = parse_server_entry(name, scope, value) {
                servers.push(entry);
            }
        }
    }
    servers.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(McpServerListResponse {
        config_path: path.to_string_lossy().to_string(),
        servers,
    })
}

pub fn upsert_mcp_server_at(
    path: &Path,
    scope: McpScope,
    input: McpServerInput,
) -> Result<McpServerEntry, String> {
    let name = validate_mcp_server_name(&input.name)?;
    let canonical = mcp_server_canonical_key(&name);

    let mut root = read_root_object(path)?;
    let servers_val = root
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let servers_obj = servers_val
        .as_object_mut()
        .ok_or_else(|| format!("mcpServers in {} must be a JSON object", path.display()))?;

    for existing_name in servers_obj.keys() {
        if existing_name != &name && mcp_server_canonical_key(existing_name) == canonical {
            return Err(format!(
                "MCP server name '{name}' collides with existing server '{existing_name}' ('-' and '_' are equivalent in Pi)"
            ));
        }
    }

    let mut entry_obj = servers_obj
        .get(&name)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    match input.transport {
        McpTransport::Stdio => {
            let cmd = input
                .command
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "stdio MCP server requires a command".to_string())?;
            let env_map = sanitize_kv_map(&input.env, "environment variable")?;
            let args: Vec<Value> = input
                .args
                .iter()
                .map(|a| Value::String(a.clone()))
                .collect();
            entry_obj.remove("type");
            entry_obj.remove("url");
            entry_obj.remove("headers");
            entry_obj.insert("command".to_string(), Value::String(cmd.to_string()));
            if args.is_empty() {
                entry_obj.remove("args");
            } else {
                entry_obj.insert("args".to_string(), Value::Array(args));
            }
            if let Some(cwd) = input
                .cwd
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                entry_obj.insert("cwd".to_string(), Value::String(cwd.to_string()));
            } else {
                entry_obj.remove("cwd");
            }
            if env_map.is_empty() {
                entry_obj.remove("env");
            } else {
                entry_obj.insert("env".to_string(), kv_map_to_json(&env_map));
            }
        }
        McpTransport::Http => {
            let raw_url = input
                .url
                .as_deref()
                .ok_or_else(|| "HTTP MCP server requires a URL".to_string())?;
            let url = validate_mcp_http_url(raw_url)?;
            let headers_map = sanitize_kv_map(&input.headers, "header")?;
            if entry_obj.get("type").and_then(Value::as_str) == Some("stdio") {
                entry_obj.remove("type");
            }
            entry_obj.remove("command");
            entry_obj.remove("args");
            entry_obj.remove("cwd");
            entry_obj.remove("env");
            entry_obj.insert("url".to_string(), Value::String(url));
            if headers_map.is_empty() {
                entry_obj.remove("headers");
            } else {
                entry_obj.insert("headers".to_string(), kv_map_to_json(&headers_map));
            }
        }
    }

    if input.enabled {
        entry_obj.remove("enabled");
    } else {
        entry_obj.insert("enabled".to_string(), Value::Bool(false));
    }

    if let Some(desc) = input
        .description
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        entry_obj.insert("description".to_string(), Value::String(desc.to_string()));
    } else {
        entry_obj.remove("description");
    }

    if let Some(secs) = input.timeout.filter(|secs| *secs > 0) {
        entry_obj.insert("timeout".to_string(), Value::Number(secs.into()));
    } else {
        entry_obj.remove("timeout");
    }

    if let Some(raw_exposure) = input
        .exposure
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let validated = validate_mcp_exposure(raw_exposure)?;
        if validated == "codemode" {
            entry_obj.remove("exposure");
        } else {
            entry_obj.insert("exposure".to_string(), Value::String(validated.to_string()));
        }
    } else {
        entry_obj.remove("exposure");
    }

    let entry_value = Value::Object(entry_obj);
    let parsed = parse_server_entry(&name, scope, &entry_value)
        .ok_or_else(|| "failed to build MCP server entry".to_string())?;
    servers_obj.insert(name, entry_value);
    write_root_object(path, &root)?;
    Ok(parsed)
}

pub fn set_mcp_server_enabled_at(
    path: &Path,
    scope: McpScope,
    name: &str,
    enabled: bool,
) -> Result<McpServerEntry, String> {
    let name = validate_mcp_server_name(name)?;
    let mut root = read_root_object(path)?;
    let servers_obj = root
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .ok_or_else(|| format!("MCP server '{name}' not found"))?;
    let entry_obj = servers_obj
        .get_mut(&name)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| format!("MCP server '{name}' not found"))?;

    if enabled {
        entry_obj.remove("enabled");
    } else {
        entry_obj.insert("enabled".to_string(), Value::Bool(false));
    }

    let parsed = parse_server_entry(&name, scope, &Value::Object(entry_obj.clone()))
        .ok_or_else(|| format!("MCP server '{name}' has an unsupported configuration"))?;
    write_root_object(path, &root)?;
    Ok(parsed)
}

pub fn delete_mcp_server_at(path: &Path, name: &str) -> Result<bool, String> {
    let name = validate_mcp_server_name(name)?;
    let mut root = read_root_object(path)?;
    let removed = root
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .and_then(|servers| servers.remove(&name))
        .is_some();
    if removed {
        write_root_object(path, &root)?;
    }
    Ok(removed)
}

#[tauri::command]
pub async fn list_mcp_servers(
    scope: McpScope,
    project_path: Option<String>,
) -> Result<McpServerListResponse, String> {
    run_blocking(move || {
        let _guard = MCP_STORE_LOCK.lock().expect("mcp store lock poisoned");
        let path = resolve_mcp_config_path(scope, project_path.as_deref())?;
        list_mcp_servers_at(&path, scope)
    })
    .await
}

#[tauri::command]
pub async fn upsert_mcp_server(
    scope: McpScope,
    project_path: Option<String>,
    input: McpServerInput,
) -> Result<McpServerEntry, String> {
    run_blocking(move || {
        let _guard = MCP_STORE_LOCK.lock().expect("mcp store lock poisoned");
        let path = resolve_mcp_config_path(scope, project_path.as_deref())?;
        let _file_lock = acquire_store_lock(&path)?;
        upsert_mcp_server_at(&path, scope, input)
    })
    .await
}

#[tauri::command]
pub async fn set_mcp_server_enabled(
    scope: McpScope,
    project_path: Option<String>,
    name: String,
    enabled: bool,
) -> Result<McpServerEntry, String> {
    run_blocking(move || {
        let _guard = MCP_STORE_LOCK.lock().expect("mcp store lock poisoned");
        let path = resolve_mcp_config_path(scope, project_path.as_deref())?;
        let _file_lock = acquire_store_lock(&path)?;
        set_mcp_server_enabled_at(&path, scope, &name, enabled)
    })
    .await
}

#[tauri::command]
pub async fn delete_mcp_server(
    scope: McpScope,
    project_path: Option<String>,
    name: String,
) -> Result<bool, String> {
    run_blocking(move || {
        let _guard = MCP_STORE_LOCK.lock().expect("mcp store lock poisoned");
        let path = resolve_mcp_config_path(scope, project_path.as_deref())?;
        let _file_lock = acquire_store_lock(&path)?;
        delete_mcp_server_at(&path, &name)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_util::unique_temp_dir;

    #[test]
    fn roundtrips_stdio_and_http_servers_preserving_unknown_fields_and_0600() {
        let dir = unique_temp_dir("mcp-servers");
        let path = dir.join("mcp.json");
        fs::write(
            &path,
            r#"{
  "$schema": "https://pi.dev/schemas/mcp.schema.json",
  "autoEnableCodemode": false,
  "mcpServers": {
    "docs": {
      "url": "https://docs.example.com/mcp",
      "oauth": { "clientName": "Verity" },
      "toolExposure": { "search": "direct" }
    }
  }
}"#,
        )
        .unwrap();

        let listed = list_mcp_servers_at(&path, McpScope::User).unwrap();
        assert_eq!(listed.servers.len(), 1);
        assert_eq!(listed.servers[0].name, "docs");
        assert_eq!(listed.servers[0].transport, McpTransport::Http);
        assert!(listed.servers[0].enabled);

        let mut env = BTreeMap::new();
        env.insert("API_TOKEN".to_string(), "${MY_TOKEN}".to_string());
        let saved = upsert_mcp_server_at(
            &path,
            McpScope::User,
            McpServerInput {
                name: "filesystem".to_string(),
                transport: McpTransport::Stdio,
                enabled: true,
                command: Some("npx".to_string()),
                args: vec![
                    "-y".to_string(),
                    "@modelcontextprotocol/server-filesystem".to_string(),
                    ".".to_string(),
                ],
                cwd: Some("~/projects".to_string()),
                url: None,
                env,
                headers: BTreeMap::new(),
                description: Some("Local file access".to_string()),
                timeout: Some(30),
                exposure: Some("direct".to_string()),
            },
        )
        .unwrap();
        assert_eq!(saved.transport, McpTransport::Stdio);
        assert_eq!(saved.exposure.as_deref(), Some("direct"));
        assert_eq!(saved.timeout, Some(30));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let toggled = set_mcp_server_enabled_at(&path, McpScope::User, "docs", false).unwrap();
        assert!(!toggled.enabled);

        let raw: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(raw["$schema"], "https://pi.dev/schemas/mcp.schema.json");
        assert_eq!(raw["autoEnableCodemode"], false);
        assert_eq!(raw["mcpServers"]["docs"]["oauth"]["clientName"], "Verity");
        assert_eq!(
            raw["mcpServers"]["docs"]["toolExposure"]["search"],
            "direct"
        );
        assert_eq!(raw["mcpServers"]["docs"]["enabled"], false);

        assert!(delete_mcp_server_at(&path, "filesystem").unwrap());
        assert!(!delete_mcp_server_at(&path, "filesystem").unwrap());

        let after = list_mcp_servers_at(&path, McpScope::User).unwrap();
        assert_eq!(after.servers.len(), 1);
        assert_eq!(after.servers[0].name, "docs");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_hyphen_underscore_collisions_and_insecure_urls() {
        let dir = unique_temp_dir("mcp-collisions");
        let path = dir.join("mcp.json");

        upsert_mcp_server_at(
            &path,
            McpScope::User,
            McpServerInput {
                name: "my-tools".to_string(),
                transport: McpTransport::Stdio,
                enabled: true,
                command: Some("uvx".to_string()),
                args: vec!["tools-mcp".to_string()],
                cwd: None,
                url: None,
                env: BTreeMap::new(),
                headers: BTreeMap::new(),
                description: None,
                timeout: None,
                exposure: None,
            },
        )
        .unwrap();

        let err = upsert_mcp_server_at(
            &path,
            McpScope::User,
            McpServerInput {
                name: "my_tools".to_string(),
                transport: McpTransport::Stdio,
                enabled: true,
                command: Some("uvx".to_string()),
                args: vec![],
                cwd: None,
                url: None,
                env: BTreeMap::new(),
                headers: BTreeMap::new(),
                description: None,
                timeout: None,
                exposure: None,
            },
        )
        .unwrap_err();
        assert!(err.contains("collides"), "{err}");

        let url_err = upsert_mcp_server_at(
            &path,
            McpScope::User,
            McpServerInput {
                name: "remote".to_string(),
                transport: McpTransport::Http,
                enabled: true,
                command: None,
                args: vec![],
                cwd: None,
                url: Some("http://example.com/mcp".to_string()),
                env: BTreeMap::new(),
                headers: BTreeMap::new(),
                description: None,
                timeout: None,
                exposure: None,
            },
        )
        .unwrap_err();
        assert!(url_err.contains("https://"), "{url_err}");

        let _ = fs::remove_dir_all(&dir);
    }
}
