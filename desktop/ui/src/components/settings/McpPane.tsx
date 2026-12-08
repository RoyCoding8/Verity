import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import {
  tauriApi,
  type McpExposure,
  type McpScope,
  type McpServerEntry,
  type McpServerInput,
  type McpTransport,
} from "../../api/tauri";
import {
  AlertIcon,
  CheckIcon,
  EditIcon,
  PlugIcon,
  PlusIcon,
  RefreshIcon,
  TrashIcon,
} from "../Icons";
import { Md3Select, type Md3SelectOption } from "../Md3Select";

export interface McpPaneProps {
  readonly open: boolean;
  readonly activeProjectPath: string | null;
  readonly activeProjectName: string | null;
  readonly initialServers?: readonly McpServerEntry[];
  readonly onCountChange?: (count: number) => void;
}

type EditorMode = "form" | "json";

interface McpFormState {
  readonly name: string;
  readonly transport: McpTransport;
  readonly enabled: boolean;
  readonly command: string;
  readonly argsText: string;
  readonly cwd: string;
  readonly url: string;
  readonly envText: string;
  readonly headersText: string;
  readonly description: string;
  readonly timeoutText: string;
  readonly exposure: McpExposure;
  readonly isEditing: boolean;
}

const EMPTY_FORM: McpFormState = {
  name: "",
  transport: "stdio",
  enabled: true,
  command: "",
  argsText: "",
  cwd: "",
  url: "",
  envText: "",
  headersText: "",
  description: "",
  timeoutText: "",
  exposure: "codemode",
  isEditing: false,
};

const TRANSPORT_OPTIONS: readonly Md3SelectOption[] = [
  { value: "stdio", label: "Local command (stdio)", description: "Run a local executable" },
  { value: "http", label: "Remote server (HTTP)", description: "Streamable HTTP endpoint" },
];

const EXPOSURE_OPTIONS: readonly Md3SelectOption[] = [
  { value: "codemode", label: "codemode (default)", description: "Callable from codemode scripts" },
  { value: "deferred", label: "deferred", description: "Loaded on demand via tool_search" },
  { value: "direct", label: "direct", description: "Always declared to the model" },
  { value: "hidden", label: "hidden", description: "Registered but unreachable" },
];

const MCP_NAME_RE = /^[A-Za-z0-9_-]{1,64}$/;

export function parseArgsString(raw: string): string[] {
  const args: string[] = [];
  let current = "";
  let quote: "'" | '"' | null = null;
  let hasToken = false;

  for (let i = 0; i < raw.length; i += 1) {
    const ch = raw[i];
    if (quote !== null) {
      if (ch === "\\" && quote === '"' && i + 1 < raw.length) {
        current += raw[++i];
      } else if (ch === quote) {
        quote = null;
      } else {
        current += ch;
      }
      continue;
    }
    if (ch === "'" || ch === '"') {
      quote = ch;
      hasToken = true;
      continue;
    }
    if (/\s/.test(ch)) {
      if (hasToken) {
        args.push(current);
        current = "";
        hasToken = false;
      }
      continue;
    }
    current += ch;
    hasToken = true;
  }
  if (hasToken) args.push(current);
  return args;
}

export function formatArgsString(args: readonly string[]): string {
  return args
    .map((arg) => (/[\s"'\\]/.test(arg) ? `"${arg.replace(/(["\\])/g, "\\$1")}"` : arg))
    .join(" ");
}

export function parseKeyValueLines(
  raw: string,
  separator: "=" | ":",
  label: string
): { readonly entries: Record<string, string> } | { readonly error: string } {
  const entries: Record<string, string> = {};
  const lines = raw.split(/\r?\n/);
  for (let i = 0; i < lines.length; i += 1) {
    const trimmed = lines[i].trim();
    if (!trimmed) continue;
    let idx = trimmed.indexOf(separator);
    if (idx <= 0 && separator === ":") {
      idx = trimmed.indexOf("=");
    }
    if (idx <= 0) {
      return {
        error: `${label} line ${i + 1} must use ${separator === ":" ? "Header-Name: value" : "KEY=VALUE"} format.`,
      };
    }
    const key = trimmed.slice(0, idx).trim();
    const val = trimmed.slice(idx + 1).trim();
    if (!key) {
      return { error: `${label} line ${i + 1} has an empty key.` };
    }
    entries[key] = val;
  }
  return { entries };
}

function formatKeyValueLines(
  record: Readonly<Record<string, string>>,
  separator: "=" | ":"
): string {
  const joiner = separator === ":" ? ": " : "=";
  return Object.entries(record)
    .map(([k, v]) => `${k}${joiner}${v}`)
    .join("\n");
}

function isMcpExposure(value: string): value is McpExposure {
  return value === "codemode" || value === "deferred" || value === "direct" || value === "hidden";
}

function toStringRecord(raw: unknown): Record<string, string> {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(raw as Record<string, unknown>)) {
    if (typeof v === "string") out[k] = v;
  }
  return out;
}

export function parseMcpJsonImport(
  rawJson: string
): { readonly servers: readonly McpServerInput[] } | { readonly error: string } {
  let parsed: unknown;
  try {
    parsed = JSON.parse(rawJson);
  } catch (err: unknown) {
    return {
      error: `Invalid JSON: ${err instanceof Error ? err.message : String(err)}`,
    };
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    return { error: 'JSON must be an object like {"mcpServers": { "name": { ... } }}.' };
  }
  const root = parsed as Record<string, unknown>;
  const container =
    root.mcpServers && typeof root.mcpServers === "object" && !Array.isArray(root.mcpServers)
      ? (root.mcpServers as Record<string, unknown>)
      : root;

  const entries = Object.entries(container);
  if (entries.length === 0) {
    return { error: "No MCP server entries found in JSON." };
  }

  const servers: McpServerInput[] = [];
  for (const [name, value] of entries) {
    if (!MCP_NAME_RE.test(name.trim())) {
      return {
        error: `Invalid server name "${name}". Use 1–64 ASCII letters, digits, '-' or '_'.`,
      };
    }
    if (!value || typeof value !== "object" || Array.isArray(value)) {
      return { error: `Server "${name}" must be a JSON object.` };
    }
    const cfg = value as Record<string, unknown>;
    const rawType = typeof cfg.type === "string" ? cfg.type.trim().toLowerCase() : null;
    if (rawType === "sse") {
      return {
        error: `Server "${name}" uses legacy SSE transport, which Pi does not support. Use streamable HTTP (often at /mcp instead of /sse).`,
      };
    }
    const url = typeof cfg.url === "string" ? cfg.url.trim() : "";
    const command = typeof cfg.command === "string" ? cfg.command.trim() : "";
    let transport: McpTransport;
    if (rawType === "http" || rawType === "streamable-http") {
      transport = "http";
    } else if (rawType === "stdio") {
      transport = "stdio";
    } else if (rawType !== null) {
      return { error: `Server "${name}" has unsupported type "${rawType}".` };
    } else if (url && !command) {
      transport = "http";
    } else if (command) {
      transport = "stdio";
    } else {
      return { error: `Server "${name}" must specify either "command" (stdio) or "url" (HTTP).` };
    }

    if (transport === "stdio" && !command) {
      return { error: `Stdio server "${name}" requires a "command" string.` };
    }
    if (transport === "http" && !url) {
      return { error: `HTTP server "${name}" requires a "url" string.` };
    }

    const args = Array.isArray(cfg.args)
      ? cfg.args.filter((item): item is string => typeof item === "string")
      : [];
    const cwd = typeof cfg.cwd === "string" && cfg.cwd.trim() ? cfg.cwd.trim() : null;
    const description =
      typeof cfg.description === "string" && cfg.description.trim() ? cfg.description.trim() : null;
    const timeout =
      typeof cfg.timeout === "number" && Number.isFinite(cfg.timeout) && cfg.timeout > 0
        ? Math.floor(cfg.timeout)
        : null;
    const rawExposure = typeof cfg.exposure === "string" ? cfg.exposure.trim() : "";
    const exposure =
      rawExposure === "codemode-deferred"
        ? "codemode"
        : isMcpExposure(rawExposure)
          ? rawExposure
          : null;

    servers.push({
      name: name.trim(),
      transport,
      enabled: cfg.enabled !== false,
      command: transport === "stdio" ? command : null,
      args: transport === "stdio" ? args : [],
      cwd: transport === "stdio" ? cwd : null,
      url: transport === "http" ? url : null,
      env: transport === "stdio" ? toStringRecord(cfg.env) : {},
      headers: transport === "http" ? toStringRecord(cfg.headers) : {},
      description,
      timeout,
      exposure,
    });
  }

  return { servers };
}

export function McpPane({
  open,
  activeProjectPath,
  activeProjectName,
  initialServers,
  onCountChange,
}: McpPaneProps) {
  const [scope, setScope] = useState<McpScope>("user");
  const [servers, setServers] = useState<readonly McpServerEntry[]>(initialServers ?? []);
  const [configPath, setConfigPath] = useState<string>("");
  const [loading, setLoading] = useState(false);
  const [editorMode, setEditorMode] = useState<EditorMode>("form");
  const [form, setForm] = useState<McpFormState>(EMPTY_FORM);
  const [jsonText, setJsonText] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [submitting, setSubmitting] = useState(false);
  const [togglingName, setTogglingName] = useState<string | null>(null);
  const [pendingDeleteName, setPendingDeleteName] = useState<string | null>(null);
  const [deletingName, setDeletingName] = useState<string | null>(null);
  const loadGen = useRef(0);

  const hasWorkspace = Boolean(activeProjectPath && activeProjectPath.trim().length > 0);
  const effectiveScope: McpScope = scope === "workspace" && !hasWorkspace ? "user" : scope;
  const isBusy = submitting || deletingName !== null || togglingName !== null;

  const refreshServers = useCallback(
    async (targetScope: McpScope) => {
      const gen = ++loadGen.current;
      setLoading(true);
      setError(null);
      try {
        const res = await tauriApi.listMcpServers(
          targetScope,
          targetScope === "workspace" ? activeProjectPath : null
        );
        if (gen === loadGen.current) {
          setServers(res.servers);
          setConfigPath(res.config_path);
          if (targetScope === "user") {
            onCountChange?.(res.servers.filter((s) => s.enabled).length);
          }
        }
      } catch (err: unknown) {
        if (gen === loadGen.current) {
          setError(err instanceof Error ? err.message : String(err));
        }
      } finally {
        if (gen === loadGen.current) {
          setLoading(false);
        }
      }
    },
    [activeProjectPath, onCountChange]
  );

  useEffect(() => {
    if (!open) {
      loadGen.current += 1;
      setForm(EMPTY_FORM);
      setJsonText("");
      setEditorMode("form");
      setError(null);
      setPendingDeleteName(null);
      setSubmitting(false);
      setDeletingName(null);
      setTogglingName(null);
      return;
    }
    void refreshServers(effectiveScope);
  }, [open, effectiveScope, refreshServers]);

  function resetForm() {
    setForm(EMPTY_FORM);
    setJsonText("");
    setError(null);
  }

  function loadForEdit(entry: McpServerEntry) {
    setError(null);
    setPendingDeleteName(null);
    setEditorMode("form");
    setForm({
      name: entry.name,
      transport: entry.transport,
      enabled: entry.enabled,
      command: entry.command ?? "",
      argsText: formatArgsString(entry.args),
      cwd: entry.cwd ?? "",
      url: entry.url ?? "",
      envText: formatKeyValueLines(entry.env, "="),
      headersText: formatKeyValueLines(entry.headers, ":"),
      description: entry.description ?? "",
      timeoutText: entry.timeout ? String(entry.timeout) : "",
      exposure: entry.exposure && isMcpExposure(entry.exposure) ? entry.exposure : "codemode",
      isEditing: true,
    });
  }

  async function handleToggle(entry: McpServerEntry) {
    if (isBusy) return;
    setTogglingName(entry.name);
    setError(null);
    try {
      await tauriApi.setMcpServerEnabled(
        effectiveScope,
        entry.name,
        !entry.enabled,
        effectiveScope === "workspace" ? activeProjectPath : null
      );
      await refreshServers(effectiveScope);
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setTogglingName(null);
    }
  }

  async function handleConfirmDelete(name: string) {
    if (isBusy) return;
    setDeletingName(name);
    setError(null);
    try {
      await tauriApi.deleteMcpServer(
        effectiveScope,
        name,
        effectiveScope === "workspace" ? activeProjectPath : null
      );
      if (form.isEditing && form.name === name) resetForm();
      setPendingDeleteName(null);
      await refreshServers(effectiveScope);
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setDeletingName(null);
    }
  }

  async function handleSubmit(e: FormEvent) {
    e.preventDefault();
    if (isBusy) return;
    setError(null);

    if (editorMode === "json" && !form.isEditing) {
      const parsed = parseMcpJsonImport(jsonText);
      if ("error" in parsed) {
        setError(parsed.error);
        return;
      }
      setSubmitting(true);
      try {
        for (const server of parsed.servers) {
          await tauriApi.upsertMcpServer(
            effectiveScope,
            server,
            effectiveScope === "workspace" ? activeProjectPath : null
          );
        }
        resetForm();
        await refreshServers(effectiveScope);
      } catch (err: unknown) {
        setError(err instanceof Error ? err.message : String(err));
      } finally {
        setSubmitting(false);
      }
      return;
    }

    const name = form.name.trim();
    if (!MCP_NAME_RE.test(name)) {
      setError("Server name must be 1–64 ASCII letters, digits, '-' or '_'.");
      return;
    }

    let timeout: number | null = null;
    if (form.timeoutText.trim()) {
      const parsedTimeout = Number(form.timeoutText.trim());
      if (!Number.isInteger(parsedTimeout) || parsedTimeout <= 0) {
        setError("Timeout must be a positive whole number of seconds.");
        return;
      }
      timeout = parsedTimeout;
    }

    let input: McpServerInput;
    if (form.transport === "stdio") {
      const command = form.command.trim();
      if (!command) {
        setError("Command is required for a local stdio MCP server.");
        return;
      }
      const envParsed = parseKeyValueLines(form.envText, "=", "Environment variable");
      if ("error" in envParsed) {
        setError(envParsed.error);
        return;
      }
      input = {
        name,
        transport: "stdio",
        enabled: form.enabled,
        command,
        args: parseArgsString(form.argsText),
        cwd: form.cwd.trim() || null,
        url: null,
        env: envParsed.entries,
        headers: {},
        description: form.description.trim() || null,
        timeout,
        exposure: form.exposure,
      };
    } else {
      const url = form.url.trim();
      if (!url) {
        setError("Server URL is required for a remote HTTP MCP server.");
        return;
      }
      const headersParsed = parseKeyValueLines(form.headersText, ":", "Header");
      if ("error" in headersParsed) {
        setError(headersParsed.error);
        return;
      }
      input = {
        name,
        transport: "http",
        enabled: form.enabled,
        command: null,
        args: [],
        cwd: null,
        url,
        env: {},
        headers: headersParsed.entries,
        description: form.description.trim() || null,
        timeout,
        exposure: form.exposure,
      };
    }

    setSubmitting(true);
    try {
      await tauriApi.upsertMcpServer(
        effectiveScope,
        input,
        effectiveScope === "workspace" ? activeProjectPath : null
      );
      resetForm();
      await refreshServers(effectiveScope);
    } catch (err: unknown) {
      setError(err instanceof Error ? err.message : String(err));
    } finally {
      setSubmitting(false);
    }
  }

  return (
    <div className="sm-pane-stack">
      <div className="sm-mcp-toolbar">
        <div className="sm-segmented" role="radiogroup" aria-label="MCP configuration scope">
          <button
            type="button"
            role="radio"
            aria-checked={effectiveScope === "user"}
            className={`sm-segmented-btn${effectiveScope === "user" ? " sm-segmented-btn--active" : ""}`}
            onClick={() => {
              setScope("user");
              resetForm();
              setPendingDeleteName(null);
            }}
          >
            {effectiveScope === "user" && <CheckIcon size={12} strokeWidth={2.4} />}
            User (Global)
          </button>
          <button
            type="button"
            role="radio"
            aria-checked={effectiveScope === "workspace"}
            disabled={!hasWorkspace}
            title={
              hasWorkspace
                ? `Manage .pi/mcp.json for ${activeProjectName ?? activeProjectPath}`
                : "Open a project to manage workspace MCP servers"
            }
            className={`sm-segmented-btn${effectiveScope === "workspace" ? " sm-segmented-btn--active" : ""}`}
            onClick={() => {
              if (!hasWorkspace) return;
              setScope("workspace");
              resetForm();
              setPendingDeleteName(null);
            }}
          >
            {effectiveScope === "workspace" && <CheckIcon size={12} strokeWidth={2.4} />}
            {activeProjectName ? `Workspace (${activeProjectName})` : "Workspace"}
          </button>
        </div>

        <button
          type="button"
          className="md3-btn-tonal"
          disabled={loading || isBusy}
          onClick={() => void refreshServers(effectiveScope)}
        >
          <RefreshIcon size={14} />
          {loading ? "Refreshing..." : "Refresh"}
        </button>
      </div>

      <p className="sm-pane-lead">
        {effectiveScope === "user"
          ? "User MCP servers are available in every project."
          : "Workspace MCP servers apply only to this project and override matching user entries."}{" "}
        New sessions pick up changes automatically; run <code>/reload</code> in an open session to
        apply them.
        {configPath && (
          <span className="sm-mcp-config-path" title={configPath}>
            {" "}
            Config: <code>{configPath}</code>
          </span>
        )}
      </p>

      {servers.length === 0 ? (
        <div className="vo-empty-state">
          <span className="vo-empty-state-icon" aria-hidden="true">
            <PlugIcon size={18} />
          </span>
          <p className="vo-empty-state-title">No MCP servers configured</p>
          <p className="vo-empty-state-desc">
            Add a local stdio command or remote streamable HTTP server below, or paste an{" "}
            <code>mcpServers</code> JSON snippet.
          </p>
        </div>
      ) : (
        <div className="vo-provider-list">
          {servers.map((server) => {
            const isConfirmingDelete = pendingDeleteName === server.name;
            const isDeleting = deletingName === server.name;
            const isBeingEdited = form.isEditing && form.name === server.name;
            const isToggling = togglingName === server.name;
            const envCount = Object.keys(server.env).length;
            const headerCount = Object.keys(server.headers).length;
            const detailLine =
              server.transport === "stdio"
                ? [server.command ?? "", formatArgsString(server.args)].filter(Boolean).join(" ")
                : (server.url ?? "");
            const cardClass = isConfirmingDelete
              ? "vo-provider-card vo-provider-card--confirm-delete"
              : isBeingEdited
                ? "vo-provider-card vo-provider-card--editing"
                : !server.enabled
                  ? "vo-provider-card sm-mcp-card--disabled"
                  : "vo-provider-card";

            return (
              <div key={server.name} className={cardClass}>
                <div className="vo-provider-info">
                  <div className="vo-provider-header">
                    <strong className="vo-provider-name">{server.name}</strong>
                    <span className="verity-badge verity-badge--info">{server.transport}</span>
                    {server.exposure && server.exposure !== "codemode" && (
                      <span className="verity-badge verity-badge--neutral">{server.exposure}</span>
                    )}
                    {!server.enabled && (
                      <span className="verity-badge verity-badge--neutral">Disabled</span>
                    )}
                    {envCount > 0 && (
                      <span className="verity-badge verity-badge--neutral">
                        {envCount} {envCount === 1 ? "env var" : "env vars"}
                      </span>
                    )}
                    {headerCount > 0 && (
                      <span className="verity-badge verity-badge--neutral">
                        {headerCount} {headerCount === 1 ? "header" : "headers"}
                      </span>
                    )}
                  </div>
                  <div className="vo-provider-url" title={detailLine}>
                    {detailLine}
                  </div>
                  {server.description && (
                    <div className="vo-provider-models">{server.description}</div>
                  )}
                </div>

                <div className="vo-provider-actions">
                  {isConfirmingDelete ? (
                    <div className="vo-confirm-delete-group">
                      <button
                        type="button"
                        className="md3-btn-danger"
                        disabled={isBusy}
                        onClick={() => void handleConfirmDelete(server.name)}
                      >
                        <TrashIcon size={14} />
                        {isDeleting ? "Removing..." : "Confirm remove"}
                      </button>
                      <button
                        type="button"
                        className="md3-btn-text"
                        disabled={isBusy}
                        onClick={() => setPendingDeleteName(null)}
                      >
                        Cancel
                      </button>
                    </div>
                  ) : (
                    <>
                      <button
                        type="button"
                        role="switch"
                        aria-checked={server.enabled}
                        aria-label={`Enable ${server.name}`}
                        disabled={isBusy}
                        className={`sm-switch${server.enabled ? " sm-switch--checked" : ""}`}
                        onClick={() => void handleToggle(server)}
                      >
                        <span className="sm-switch-thumb" aria-hidden="true">
                          {server.enabled && !isToggling && <CheckIcon size={12} strokeWidth={2.5} />}
                        </span>
                      </button>
                      <button
                        type="button"
                        className="md3-btn-tonal"
                        disabled={isBusy}
                        onClick={() => loadForEdit(server)}
                      >
                        <EditIcon size={14} />
                        Edit
                      </button>
                      <button
                        type="button"
                        className="md3-btn-danger"
                        disabled={isBusy}
                        onClick={() => {
                          setError(null);
                          setPendingDeleteName(server.name);
                        }}
                      >
                        <TrashIcon size={14} />
                        Remove
                      </button>
                    </>
                  )}
                </div>
              </div>
            );
          })}
        </div>
      )}

      <form className="vo-provider-form" onSubmit={(e) => void handleSubmit(e)}>
        <div className="vo-provider-form-header">
          <h3 className="vo-provider-form-title">
            {form.isEditing ? <EditIcon size={15} /> : <PlusIcon size={15} />}
            {form.isEditing ? `Edit "${form.name}"` : "Add MCP server"}
          </h3>

          {form.isEditing ? (
            <button
              type="button"
              className="md3-btn-text"
              disabled={isBusy}
              onClick={resetForm}
            >
              Cancel edit
            </button>
          ) : (
            <div className="sm-segmented" role="radiogroup" aria-label="Add MCP server input mode">
              <button
                type="button"
                role="radio"
                aria-checked={editorMode === "form"}
                className={`sm-segmented-btn${editorMode === "form" ? " sm-segmented-btn--active" : ""}`}
                onClick={() => {
                  setEditorMode("form");
                  setError(null);
                }}
              >
                Form
              </button>
              <button
                type="button"
                role="radio"
                aria-checked={editorMode === "json"}
                className={`sm-segmented-btn${editorMode === "json" ? " sm-segmented-btn--active" : ""}`}
                onClick={() => {
                  setEditorMode("json");
                  setError(null);
                }}
              >
                JSON
              </button>
            </div>
          )}
        </div>

        {error && (
          <div className="md3-error-banner vo-error-banner" role="alert">
            <AlertIcon size={15} className="vo-error-banner-icon" />
            <span>{error}</span>
          </div>
        )}

        {editorMode === "json" && !form.isEditing ? (
          <label className="md3-field">
            <span className="md3-field-label">
              Paste MCP JSON (supports <code>{"{\"mcpServers\": {...}}"}</code> or{" "}
              <code>{"{\"server-name\": {...}}"}</code>)
            </span>
            <textarea
              className="md3-input sm-mcp-textarea"
              rows={8}
              spellCheck={false}
              disabled={isBusy}
              placeholder={`{\n  "mcpServers": {\n    "filesystem": {\n      "command": "npx",\n      "args": ["-y", "@modelcontextprotocol/server-filesystem", "."]\n    }\n  }\n}`}
              value={jsonText}
              onChange={(e) => setJsonText(e.target.value)}
            />
          </label>
        ) : (
          <div className="md3-form-grid">
            <label className="md3-field">
              <span className="md3-field-label">Server Name</span>
              <input
                className="md3-input"
                placeholder="e.g. filesystem"
                value={form.name}
                disabled={form.isEditing || isBusy}
                onChange={(e) => setForm({ ...form, name: e.target.value })}
              />
            </label>

            <div className="md3-field">
              <span className="md3-field-label">Transport</span>
              <Md3Select
                variant="field"
                placement="bottom"
                align="start"
                ariaLabel="MCP transport"
                disabled={isBusy}
                value={form.transport}
                options={TRANSPORT_OPTIONS}
                onChange={(nextValue) => {
                  if (nextValue === "stdio" || nextValue === "http") {
                    setForm({ ...form, transport: nextValue });
                  }
                }}
              />
            </div>

            {form.transport === "stdio" ? (
              <>
                <label className="md3-field">
                  <span className="md3-field-label">Command</span>
                  <input
                    className="md3-input"
                    placeholder="e.g. npx or uvx"
                    value={form.command}
                    disabled={isBusy}
                    onChange={(e) => setForm({ ...form, command: e.target.value })}
                  />
                </label>

                <label className="md3-field">
                  <span className="md3-field-label">Arguments (space-separated)</span>
                  <input
                    className="md3-input"
                    placeholder="e.g. -y @modelcontextprotocol/server-filesystem ."
                    value={form.argsText}
                    disabled={isBusy}
                    onChange={(e) => setForm({ ...form, argsText: e.target.value })}
                  />
                </label>

                <label className="md3-field vo-models-field">
                  <span className="md3-field-label">Working Directory (optional)</span>
                  <input
                    className="md3-input"
                    placeholder="Relative to session directory or ~/path"
                    value={form.cwd}
                    disabled={isBusy}
                    onChange={(e) => setForm({ ...form, cwd: e.target.value })}
                  />
                </label>

                <label className="md3-field vo-models-field">
                  <span className="md3-field-label">
                    Environment Variables (optional, one <code>KEY=VALUE</code> per line)
                  </span>
                  <textarea
                    className="md3-input sm-mcp-textarea"
                    rows={3}
                    spellCheck={false}
                    placeholder={"GITHUB_TOKEN=${GITHUB_TOKEN}"}
                    value={form.envText}
                    disabled={isBusy}
                    onChange={(e) => setForm({ ...form, envText: e.target.value })}
                  />
                </label>
              </>
            ) : (
              <>
                <label className="md3-field vo-models-field">
                  <span className="md3-field-label">Server URL (https:// or localhost)</span>
                  <input
                    className="md3-input"
                    placeholder="https://example.com/mcp"
                    value={form.url}
                    disabled={isBusy}
                    onChange={(e) => setForm({ ...form, url: e.target.value })}
                  />
                </label>

                <label className="md3-field vo-models-field">
                  <span className="md3-field-label">
                    Headers (optional, one <code>Header-Name: Value</code> per line)
                  </span>
                  <textarea
                    className="md3-input sm-mcp-textarea"
                    rows={3}
                    spellCheck={false}
                    placeholder={"Authorization: Bearer ${DOCS_TOKEN}"}
                    value={form.headersText}
                    disabled={isBusy}
                    onChange={(e) => setForm({ ...form, headersText: e.target.value })}
                  />
                </label>
              </>
            )}

            <label className="md3-field vo-models-field">
              <span className="md3-field-label">Description (optional)</span>
              <input
                className="md3-input"
                placeholder="Short summary of what this server provides"
                value={form.description}
                disabled={isBusy}
                onChange={(e) => setForm({ ...form, description: e.target.value })}
              />
            </label>

            <div className="md3-field">
              <span className="md3-field-label">Tool Exposure</span>
              <Md3Select
                variant="field"
                placement="bottom"
                align="start"
                ariaLabel="MCP tool exposure"
                disabled={isBusy}
                value={form.exposure}
                options={EXPOSURE_OPTIONS}
                onChange={(nextValue) => {
                  if (isMcpExposure(nextValue)) {
                    setForm({ ...form, exposure: nextValue });
                  }
                }}
              />
            </div>

            <label className="md3-field">
              <span className="md3-field-label">Timeout (seconds, optional)</span>
              <input
                className="md3-input"
                type="number"
                min={1}
                step={1}
                placeholder="60"
                value={form.timeoutText}
                disabled={isBusy}
                onChange={(e) => setForm({ ...form, timeoutText: e.target.value })}
              />
            </label>
          </div>
        )}

        <div className="sm-form-actions">
          <button type="submit" className="md3-btn-filled" disabled={isBusy}>
            {form.isEditing ? <EditIcon size={14} /> : <PlusIcon size={14} />}
            {submitting
              ? "Saving..."
              : form.isEditing
                ? "Update MCP server"
                : editorMode === "json"
                  ? "Import MCP servers"
                  : "Add MCP server"}
          </button>
        </div>
      </form>
    </div>
  );
}
