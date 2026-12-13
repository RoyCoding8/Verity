import * as path from "node:path";
import { access, mkdir, mkdtemp, readFile, stat, writeFile, unlink, rmdir } from "node:fs/promises";
import { homedir, tmpdir } from "node:os";
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { Type } from "typebox";

const DEFAULT_CONTEXT_WINDOW = 128000;
const DEFAULT_MAX_TOKENS = 16384;
const DEFAULT_COST = Object.freeze({
  input: 0,
  output: 0,
  cacheRead: 0,
  cacheWrite: 0,
});
const KEYLESS_FALLBACK_API_KEY = "verity-no-key";
const VERITY_TOOLS = new Set(["verity_delegate", "verity_list_results", "verity_cleanup", "verity_cancel"]);
const DEFAULT_AUTO_BACKGROUND_AFTER_SECS = 120;

const API_MAP: Readonly<Record<string, string>> = Object.freeze({
  "openai-completions": "openai-completions",
  openai_compatible: "openai-completions",
  custom: "openai-completions",
  "openai-responses": "openai-responses",
  "anthropic-messages": "anthropic-messages",
  anthropic: "anthropic-messages",
  "google-generative-ai": "google-generative-ai",
  google: "google-generative-ai",
});

interface RawProviderEntry {
  id?: unknown;
  name?: unknown;
  api?: unknown;
  base_url?: unknown;
  models?: unknown;
  model_overrides?: unknown;
  api_key_env?: unknown;
}

const ALLOWED_OVERRIDE_KEYS = new Set(["context_window", "max_tokens", "reasoning", "image_input"]);

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  if (!isRecord(value)) {
    return false;
  }
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

function resolvePiApi(rawApi: unknown): string {
  if (typeof rawApi !== "string") {
    return "openai-completions";
  }
  const normalized = rawApi.trim();
  if (!normalized) {
    return "openai-completions";
  }
  return API_MAP[normalized] || normalized;
}

export function buildModels(rawModels: unknown, rawOverrides: unknown) {
  const modelIds: string[] = [];
  const seen = new Set<string>();
  if (Array.isArray(rawModels)) {
    for (const item of rawModels) {
      if (typeof item !== "string") {
        continue;
      }
      const id = item.trim();
      if (!id || seen.has(id)) {
        continue;
      }
      seen.add(id);
      modelIds.push(id);
    }
  }

  let validatedOverrides: Record<string, unknown> = {};
  if (rawOverrides !== undefined) {
    if (!isPlainObject(rawOverrides)) {
      throw new Error("Invalid model_overrides");
    }
    for (const key of Object.keys(rawOverrides)) {
      if (!seen.has(key)) {
        throw new Error(`Model overrides reference unknown model '${key}'`);
      }
    }
    validatedOverrides = rawOverrides;
  }

  const models: Array<{
    id: string;
    name: string;
    reasoning: boolean;
    input: ("text" | "image")[];
    cost: {
      input: number;
      output: number;
      cacheRead: number;
      cacheWrite: number;
    };
    contextWindow: number;
    maxTokens: number;
  }> = [];
  for (const id of modelIds) {
    let overrides: Record<string, unknown> = {};
    if (Object.hasOwn(validatedOverrides, id)) {
      const settings = validatedOverrides[id];
      if (!isPlainObject(settings)) {
        throw new Error(`Invalid model overrides for ${id}`);
      }
      overrides = settings;
    }
    for (const key of Object.keys(overrides)) {
      if (!ALLOWED_OVERRIDE_KEYS.has(key)) {
        throw new Error(`Invalid model overrides for ${id}`);
      }
    }
    const contextWindow = Object.hasOwn(overrides, "context_window")
      ? overrides.context_window
      : DEFAULT_CONTEXT_WINDOW;
    if (
      typeof contextWindow !== "number" ||
      !Number.isInteger(contextWindow) ||
      contextWindow <= 0 ||
      contextWindow > 0xffffffff
    ) {
      throw new Error(`Invalid model overrides for ${id}`);
    }
    const maxTokens = Object.hasOwn(overrides, "max_tokens")
      ? overrides.max_tokens
      : Math.min(DEFAULT_MAX_TOKENS, contextWindow);
    if (
      typeof maxTokens !== "number" ||
      !Number.isInteger(maxTokens) ||
      maxTokens <= 0 ||
      maxTokens > contextWindow
    ) {
      throw new Error(`Invalid model overrides for ${id}`);
    }
    if (Object.hasOwn(overrides, "reasoning") && typeof overrides.reasoning !== "boolean") {
      throw new Error(`Invalid model overrides for ${id}`);
    }
    if (Object.hasOwn(overrides, "image_input") && typeof overrides.image_input !== "boolean") {
      throw new Error(`Invalid model overrides for ${id}`);
    }
    const reasoning = Object.hasOwn(overrides, "reasoning")
      ? (overrides.reasoning as boolean)
      : true;
    const imageInput = Object.hasOwn(overrides, "image_input")
      ? (overrides.image_input as boolean)
      : true;
    models.push({
      id,
      name: id,
      reasoning,
      input: imageInput ? ["text", "image"] : ["text"],
      cost: { ...DEFAULT_COST },
      contextWindow,
      maxTokens,
    });
  }
  return models;
}

function isLocalhostBaseUrl(baseUrl: string): boolean {
  try {
    const parsed = new URL(baseUrl);
    const host = parsed.hostname.toLowerCase();
    return (
      host === "localhost" ||
      host === "127.0.0.1" ||
      host === "::1" ||
      host === "[::1]"
    );
  } catch {
    return false;
  }
}

function resolveApiKeyConfig(
  entry: RawProviderEntry,
  baseUrl: string,
): string | undefined {
  if (typeof entry.api_key_env === "string") {
    const envName = entry.api_key_env.trim();
    if (envName) {
      return `$${envName}`;
    }
  }
  if (isLocalhostBaseUrl(baseUrl)) {
    return KEYLESS_FALLBACK_API_KEY;
  }
  return undefined;
}

function registerConfiguredProviders(pi: ExtensionAPI): void {
  if (typeof pi.registerProvider !== "function") {
    return;
  }

  const raw = process.env.VERITY_DESKTOP_PROVIDERS;
  if (typeof raw !== "string" || !raw.trim()) {
    return;
  }

  let providers: unknown;
  try {
    providers = JSON.parse(raw);
  } catch (err) {
    console.error(
      "[verity-providers] failed to parse VERITY_DESKTOP_PROVIDERS:",
      err,
    );
    return;
  }

  if (!Array.isArray(providers)) {
    return;
  }

  for (const rawEntry of providers) {
    if (!isRecord(rawEntry)) {
      continue;
    }
    const entry: RawProviderEntry = rawEntry;

    const id = typeof entry.id === "string" ? entry.id.trim() : "";
    const baseUrl =
      typeof entry.base_url === "string" ? entry.base_url.trim() : "";
    if (!id || !baseUrl) {
      continue;
    }

    const name =
      typeof entry.name === "string" && entry.name.trim()
        ? entry.name.trim()
        : id;
    let models: ReturnType<typeof buildModels>;
    try {
      models = buildModels(entry.models, entry.model_overrides);
    } catch (err) {
      console.error(`[verity-providers] invalid models for provider "${id}":`, err);
      continue;
    }

    const config: Parameters<ExtensionAPI["registerProvider"]>[1] = {
      name,
      baseUrl,
      api: resolvePiApi(entry.api),
    };

    const apiKey = resolveApiKeyConfig(entry, baseUrl);
    if (apiKey !== undefined) {
      config.apiKey = apiKey;
    }

    if (models.length > 0) {
      config.models = models;
    }

    try {
      pi.registerProvider(id, config);
    } catch (err) {
      console.error(
        `[verity-providers] failed to register provider "${id}":`,
        err,
      );
    }
  }
}

function projectSubagentCheck(entry: unknown): Record<string, unknown> | undefined {
  if (!isRecord(entry)) return undefined;
  const projected: Record<string, unknown> = {};
  if (typeof entry.id === "string") projected.id = entry.id;
  if (typeof entry.outcome === "string") projected.outcome = entry.outcome;
  if (typeof entry.unavailable === "boolean") projected.unavailable = entry.unavailable;
  if (typeof entry.executed === "number") projected.executed = entry.executed;
  if (typeof entry.failed === "number") projected.failed = entry.failed;
  if (typeof entry.skipped === "number") projected.skipped = entry.skipped;
  if (Array.isArray(entry.case_ids)) {
    projected.case_ids = entry.case_ids.filter((item): item is string => typeof item === "string");
  }
  if (typeof entry.version === "string") projected.version = entry.version;
  if (typeof entry.scope === "string") projected.scope = entry.scope;
  if (Array.isArray(entry.assumptions)) {
    projected.assumptions = entry.assumptions.filter((item): item is string => typeof item === "string");
  }
  if (Array.isArray(entry.bounds)) {
    projected.bounds = entry.bounds.filter((item): item is string => typeof item === "string");
  }
  return Object.keys(projected).length > 0 ? projected : undefined;
}

function projectSubagentReceipt(
  parsed: Record<string, unknown>,
  code?: number | null,
): Record<string, unknown> {
  const projected: Record<string, unknown> = {};
  if (typeof parsed.schema_version === "number") projected.schema_version = parsed.schema_version;
  const taskId = readNonEmptyString(parsed.task_id);
  if (taskId) projected.task_id = taskId;
  const mode = readNonEmptyString(parsed.mode);
  if (mode) projected.mode = mode;
  const lifecycle = readNonEmptyString(parsed.lifecycle) ?? readNonEmptyString(parsed.status);
  if (lifecycle) projected.lifecycle = lifecycle;
  const checking = readNonEmptyString(parsed.checking);
  if (checking) projected.checking = checking;
  const failureKind =
    readNonEmptyString(parsed.failure_kind) ?? readNonEmptyString(parsed.failureKind);
  if (failureKind) projected.failure_kind = failureKind;
  const phase = readNonEmptyString(parsed.phase);
  if (phase) projected.phase = phase;
  const baseCommit = readNonEmptyString(parsed.base_commit);
  if (baseCommit) projected.base_commit = baseCommit;
  const candidateCommit = readNonEmptyString(parsed.candidate_commit);
  if (candidateCommit) projected.candidate_commit = candidateCommit;
  const checkedCommit = readNonEmptyString(parsed.checked_commit);
  if (checkedCommit) projected.checked_commit = checkedCommit;
  const planDigest =
    readNonEmptyString(parsed.plan_digest) ?? readNonEmptyString(parsed.request_digest);
  if (planDigest) projected.plan_digest = planDigest;
  if (typeof parsed.elapsed_ms === "number") projected.elapsed_ms = parsed.elapsed_ms;
  if (typeof parsed.tool_calls === "number") projected.tool_calls = parsed.tool_calls;
  if (Array.isArray(parsed.claim_limits)) {
    projected.claim_limits = parsed.claim_limits.filter((item): item is string => typeof item === "string");
  }
  if (typeof parsed.cleaned_up === "boolean") projected.cleaned_up = parsed.cleaned_up;
  if (typeof parsed.cleaned === "boolean") projected.cleaned = parsed.cleaned;
  if (typeof parsed.ref_slot === "number") projected.ref_slot = parsed.ref_slot;
  const counterexamples: unknown[] = [];
  if (Array.isArray(parsed.checks)) {
    const projectedChecks: Record<string, unknown>[] = [];
    for (const check of parsed.checks) {
      if (isRecord(check) && Array.isArray(check.counterexamples)) {
        counterexamples.push(...check.counterexamples);
      }
      const projectedCheck = projectSubagentCheck(check);
      if (projectedCheck !== undefined) projectedChecks.push(projectedCheck);
    }
    projected.checks = projectedChecks;
  }
  if (Array.isArray(parsed.counterexamples)) {
    counterexamples.push(...parsed.counterexamples);
  }
  if (counterexamples.length > 0 || Array.isArray(parsed.counterexamples)) {
    projected.counterexamples = counterexamples;
  }
  if (code !== 0 && code !== null && code !== undefined) {
    projected.exit_code = code;
  }
  return projected;
}

function classifySubagentFailure(
  stdout: string,
  stderr: string,
  code: number | null | undefined,
): string {
  const combined = `${stdout}\n${stderr}`.toLowerCase();
  if (
    combined.includes("task_id already reserved") ||
    combined.includes("task already active") ||
    combined.includes("already reserved")
  ) {
    return "duplicate_task";
  }
  if (
    combined.includes("invalid") ||
    combined.includes("missing field") ||
    combined.includes("unknown field") ||
    combined.includes("path cannot contain") ||
    combined.includes("usage") ||
    code === 2
  ) {
    return "invalid_arguments";
  }
  if (combined.includes("not found") || combined.includes("no such file")) {
    return "not_found";
  }
  if (combined.includes("timed out") || combined.includes("timeout")) {
    return "timed_out";
  }
  if (combined.includes("cancel")) {
    return "cancelled";
  }
  if (code === null || code === undefined) {
    return "terminated";
  }
  if (code === 0) {
    return "no_output";
  }
  return "cli_error";
}

export function formatSubagentOutput(
  stdout: string,
  stderr: string,
  code: number | null | undefined,
): string {
  const trimmedStdout = stdout.trim();
  if (trimmedStdout) {
    try {
      const parsed: unknown = JSON.parse(trimmedStdout);
      if (
        isRecord(parsed) &&
        (typeof parsed.lifecycle === "string" ||
          typeof parsed.status === "string" ||
          typeof parsed.checking === "string" ||
          typeof parsed.task_id === "string")
      ) {
        return JSON.stringify(projectSubagentReceipt(parsed, code), null, 2);
      }
    } catch {
      // Non-JSON stdout falls through to concise structured failure formatting.
    }
  }
  const errorClass = classifySubagentFailure(stdout, stderr, code);
  if (code !== 0 && code !== null && code !== undefined) {
    return `verity subagent failed (error_class=${errorClass}, exit_code=${code})`;
  }
  if (code === null || code === undefined) {
    return `verity subagent failed (error_class=${errorClass}, exit_code=unknown)`;
  }
  return `verity subagent produced no structured receipt (error_class=${errorClass})`;
}

const strings = () => Type.Array(Type.String());
const nonemptyStrings = () => Type.Array(Type.String({ minLength: 1 }), { minItems: 1 });
const workspace = {
  base_ref: Type.String({ minLength: 1 }),
  write_scope: nonemptyStrings(),
  forbidden: strings(),
};
const testCheck = Type.Object({
  id: Type.String({ minLength: 1 }),
  language: Type.Union([Type.Literal("javascript"), Type.Literal("typescript"), Type.Literal("python"), Type.Literal("rust")]),
  adapter: Type.Union([Type.Literal("node"), Type.Literal("vitest"), Type.Literal("pytest"), Type.Literal("unittest"), Type.Literal("cargo")]),
  project_dir: Type.String({ minLength: 1 }), targets: nonemptyStrings(), protected_paths: Type.Optional(strings()),
}, { additionalProperties: false });
const formalCheck = Type.Object({
  id: Type.String({ minLength: 1 }),
  adapter: Type.Union([Type.Literal("kani"), Type.Literal("lean"), Type.Literal("verus"), Type.Literal("tlc")]),
  project_dir: Type.String({ minLength: 1 }), targets: nonemptyStrings(),
  obligations: Type.Array(Type.Object({ name: Type.String(), statement: Type.String() }, { additionalProperties: false }), { minItems: 1 }),
  artifacts: Type.Array(Type.Object({ path: Type.String(), content: Type.String() }, { additionalProperties: false }), { minItems: 1 }),
  scope: Type.Union([Type.Literal("code"), Type.Literal("model"), Type.Literal("correspondence")]),
  assumptions: strings(), bounds: strings(), allowed_axioms: strings(),
}, { additionalProperties: false });
const modeSchema = Type.Union([
  Type.Object({ kind: Type.Literal("audit") }, { additionalProperties: false }),
  Type.Object({ kind: Type.Literal("tested"), ...workspace, acceptance: Type.String({ minLength: 1 }), checks: Type.Array(testCheck, { minItems: 1 }) }, { additionalProperties: false }),
  Type.Object({ kind: Type.Literal("formal"), ...workspace, contract: Type.Object({ identity: Type.String({ minLength: 1 }), checks: Type.Array(formalCheck, { minItems: 1 }) }, { additionalProperties: false }) }, { additionalProperties: false }),
  Type.Object({ kind: Type.Literal("unchecked"), ...workspace, exception_reason: Type.String({ minLength: 1 }) }, { additionalProperties: false }),
]);

function parseCliJson(stdout: string): unknown {
  try { return JSON.parse(stdout); }
  catch { throw new Error("Verity CLI returned malformed JSON; no verdict is available"); }
}

const DESKTOP_APP_IDENTIFIER = "dev.verity.desktop";
const UI_SETTINGS_FILENAME = "ui-settings.json";

function extractParentSessionId(ctx: unknown): string | undefined {
  const rec = ctx as { sessionId?: unknown; sessionManager?: { getSessionId?: () => unknown } } | null | undefined;
  const rawId = typeof rec?.sessionManager?.getSessionId === "function"
    ? rec.sessionManager.getSessionId()
    : rec?.sessionId;
  return typeof rawId === "string" && rawId.trim() ? rawId.trim() : undefined;
}

async function resolveDelegationsDir(repo: string): Promise<string> {
  const dotGit = path.join(repo, ".git");
  try {
    const info = await stat(dotGit);
    if (info.isDirectory()) {
      return path.join(dotGit, "verity-delegations");
    }
    if (info.isFile()) {
      const raw = (await readFile(dotGit, "utf8")).trim();
      if (raw.startsWith("gitdir:")) {
        const gitDir = path.resolve(repo, raw.slice("gitdir:".length).trim());
        try {
          const commonRel = (await readFile(path.join(gitDir, "commondir"), "utf8")).trim();
          if (commonRel) {
            return path.resolve(gitDir, commonRel, "verity-delegations");
          }
        } catch {}
        return path.join(gitDir, "verity-delegations");
      }
    }
  } catch {}
  return path.join(dotGit, "verity-delegations");
}

async function taskExistsInDelegations(repo: string, taskId: string): Promise<boolean> {
  const trimmed = taskId.trim();
  if (!trimmed || trimmed === "." || trimmed === ".." || trimmed.includes("/") || trimmed.includes("\\")) {
    return false;
  }
  const delegationsDir = await resolveDelegationsDir(repo);
  const taskDir = path.join(delegationsDir, trimmed);
  for (const marker of ["active", "result.json"]) {
    try {
      await access(path.join(taskDir, marker));
      return true;
    } catch {}
  }
  return false;
}

function isDuplicateTaskRejection(
  result: Awaited<ReturnType<ExtensionAPI["exec"]>>,
): boolean {
  if (result.code === 0) return false;
  const output = `${result.stdout}\n${result.stderr}`.toLowerCase();
  return (
    output.includes("task_id already reserved or unavailable") ||
    output.includes("task already active") ||
    output.includes("already reserved")
  );
}

async function recordParentSessionLink(repo: string, taskId: string, sessionId: string | undefined): Promise<boolean> {
  if (!sessionId) return false;
  try {
    const verityDir = path.join(repo, ".verity");
    const linksPath = path.join(verityDir, "session-links.json");
    let links: Record<string, string> = {};
    try {
      const existing = await readFile(linksPath, "utf8");
      const parsed = JSON.parse(existing);
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        links = parsed as Record<string, string>;
      }
    } catch {
    }
    const existingOwner = typeof links[taskId] === "string" ? links[taskId].trim() : "";
    if (existingOwner) return false;
    links[taskId] = sessionId;
    await mkdir(verityDir, { recursive: true });
    await writeFile(linksPath, JSON.stringify(links, null, 2), "utf8");
    return true;
  } catch {
    return false;
  }
}

async function removeParentSessionLinkIfOwner(repo: string, taskId: string, sessionId: string): Promise<void> {
  try {
    const linksPath = path.join(repo, ".verity", "session-links.json");
    const existing = await readFile(linksPath, "utf8");
    const parsed = JSON.parse(existing);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return;
    const links = parsed as Record<string, string>;
    if (links[taskId] !== sessionId) return;
    delete links[taskId];
    await writeFile(linksPath, JSON.stringify(links, null, 2), "utf8");
  } catch {
  }
}

function resolveDesktopUiSettingsPath(): string | undefined {
  try {
    const home = homedir();
    if (process.platform === "darwin") {
      return home
        ? path.join(home, "Library", "Application Support", DESKTOP_APP_IDENTIFIER, UI_SETTINGS_FILENAME)
        : undefined;
    }
    if (process.platform === "win32") {
      const base = process.env.APPDATA?.trim() || (home ? path.join(home, "AppData", "Roaming") : "");
      return base ? path.join(base, DESKTOP_APP_IDENTIFIER, UI_SETTINGS_FILENAME) : undefined;
    }
    const base = process.env.XDG_CONFIG_HOME?.trim() || (home ? path.join(home, ".config") : "");
    return base ? path.join(base, DESKTOP_APP_IDENTIFIER, UI_SETTINGS_FILENAME) : undefined;
  } catch {
    return undefined;
  }
}

async function readAutoBackgroundFromFile(filePath: string): Promise<number | undefined> {
  try {
    const raw = await readFile(filePath, "utf8");
    const parsed: unknown = JSON.parse(raw);
    if (
      isRecord(parsed) &&
      typeof parsed.autoBackgroundAfterSecs === "number" &&
      Number.isFinite(parsed.autoBackgroundAfterSecs) &&
      parsed.autoBackgroundAfterSecs >= 0
    ) {
      return parsed.autoBackgroundAfterSecs;
    }
  } catch {}
  return undefined;
}

export async function readAutoBackgroundAfterSecs(repo: string): Promise<number> {
  const candidates: string[] = [];
  const explicitPath = process.env.VERITY_UI_SETTINGS_PATH?.trim();
  if (explicitPath) candidates.push(explicitPath);
  const globalPath = resolveDesktopUiSettingsPath();
  if (globalPath && !candidates.includes(globalPath)) candidates.push(globalPath);
  candidates.push(path.join(repo, ".verity", UI_SETTINGS_FILENAME));

  for (const candidate of candidates) {
    const value = await readAutoBackgroundFromFile(candidate);
    if (value !== undefined) return value;
  }
  return DEFAULT_AUTO_BACKGROUND_AFTER_SECS;
}

interface BackgroundJob {
  taskId: string;
  repo: string;
  mode: string;
  startedAt: number;
  notified: boolean;
}

export interface CompletedWake {
  taskId: string;
  mode: string;
  elapsedSecs: number;
  status: string;
  checking?: string;
  reason?: string;
  failureKind?: string;
  evidencePath?: string;
  phase?: string;
  summary?: string;
  isError: boolean;
}

const COMPLETION_FLUSH_DELAY_MS = 350;
const MAX_COMPLETION_SEND_ATTEMPTS = 3;

function readNonEmptyString(value: unknown): string | undefined {
  return typeof value === "string" && value.trim() ? value.trim() : undefined;
}

function extractEvidencePath(delegated: Record<string, unknown> | undefined): string | undefined {
  if (!delegated) return undefined;
  const direct = readNonEmptyString(delegated.evidence_path) ?? readNonEmptyString(delegated.evidencePath);
  if (direct) return direct;
  if (Array.isArray(delegated.evidence)) {
    for (const item of delegated.evidence) {
      const candidate = readNonEmptyString(item);
      if (candidate) return candidate;
    }
  }
  return undefined;
}

export function formatWakeBatch(batch: readonly CompletedWake[]): string {
  const header =
    batch.length === 1
      ? `[verity-subagent-complete] Background delegation finished (${batch[0].taskId})`
      : `[verity-subagent-complete] ${batch.length} background delegations finished`;
  const lines = batch.map((item) => {
    const meta: string[] = [item.mode, `status=${item.status}`];
    if (item.checking) meta.push(`checking=${item.checking}`);
    if (item.failureKind) meta.push(`failureKind=${item.failureKind}`);
    if (item.phase) meta.push(`phase=${item.phase}`);
    meta.push(`${item.elapsedSecs}s`);
    const reasonText = item.reason?.trim() || (item.isError ? "failed" : "completed");
    const evidencePart = item.evidencePath ? ` [evidence: ${item.evidencePath}]` : "";
    return `- ${item.taskId} (${meta.join(", ")}): ${reasonText}${evidencePart}`;
  });
  return `${header}\n${lines.join("\n")}`;
}

function registerVeritySubagentTools(pi: ExtensionAPI): void {
  if (process.env.VERITY_DISABLE_SUBAGENT_TOOLS === "1") return;
  const verityBin = process.env.VERITY_MCP_BIN?.trim();
  let suspendedTools: string[] = [];
  pi.on("session_start", async (_event, ctx) => {
    const activeTools = pi.getActiveTools();
    suspendedTools = [...new Set([...suspendedTools, ...activeTools.filter(name => VERITY_TOOLS.has(name))])];
    pi.setActiveTools(activeTools.filter(name => !VERITY_TOOLS.has(name)));
    let problem = process.env.VERITY_MCP_ERROR?.trim();
    if (!problem && !verityBin) {
      problem = "Verity CLI was not found. Rebuild the desktop app or set VERITY_MCP_BIN to the CLI's absolute path.";
    } else if (!problem && verityBin && !path.isAbsolute(verityBin)) {
      problem = `VERITY_MCP_BIN must be an absolute path: ${verityBin}`;
    } else if (!problem && verityBin) {
      try {
        const result = await pi.exec(verityBin, [], { timeout: 5_000 });
        const output = `${result.stdout}\n${result.stderr}`;
        if (result.code !== 2 || !output.includes("Verity ") || !output.includes("verity delegate ") || !output.includes("verity cleanup ") || !output.includes("verity results ")) {
          problem = `Verity CLI at ${verityBin} failed its startup check (exit ${result.code}). Rebuild the desktop app or check VERITY_MCP_BIN.`;
        }
      } catch (error) { problem = `Verity CLI at ${verityBin} could not start: ${String(error)}`; }
    }
    if (problem) {
      ctx.ui.setStatus("verity-delegation", "Verity delegation unavailable");
      ctx.ui.notify(problem, "warning");
    } else {
      pi.setActiveTools([...new Set([...pi.getActiveTools(), ...suspendedTools])]);
      suspendedTools = [];
      ctx.ui.setStatus("verity-delegation", undefined);
    }
  });
  if (!verityBin) return;

  const backgroundJobs = new Map<string, BackgroundJob>();
  const completionQueue: CompletedWake[] = [];
  let flushTimer: ReturnType<typeof setTimeout> | undefined;
  let flushing = false;
  let failedAttempts = 0;

  const scheduleFlush = (): void => {
    if (flushing || flushTimer !== undefined || completionQueue.length === 0 ||
        failedAttempts >= MAX_COMPLETION_SEND_ATTEMPTS) return;
    flushTimer = setTimeout(() => {
      flushTimer = undefined;
      flushCompletions();
    }, COMPLETION_FLUSH_DELAY_MS);
  };

  const flushCompletions = (): void => {
    if (flushing || completionQueue.length === 0 || typeof pi.sendMessage !== "function") return;
    flushing = true;
    const batchSize = completionQueue.length;
    const batch = completionQueue.slice(0, batchSize);
    const finish = () => {
      flushing = false;
      scheduleFlush();
    };
    const accept = () => {
      completionQueue.splice(0, batchSize);
      failedAttempts = 0;
      finish();
    };
    const fail = (error: unknown) => {
      console.error("[verity-subagent] failed to deliver completion wake:", error);
      failedAttempts++;
      finish();
    };
    try {
      const maybePromise: unknown = pi.sendMessage(
        {
          customType: "verity-subagent-complete",
          content: formatWakeBatch(batch),
          display: true,
          details: { notices: batch },
        },
        {
          deliverAs: "followUp",
          triggerTurn: true,
        },
      );
      if (
        maybePromise !== null &&
        (typeof maybePromise === "object" || typeof maybePromise === "function") &&
        "then" in maybePromise &&
        typeof maybePromise.then === "function"
      ) {
        void Promise.resolve(maybePromise).then(accept, fail);
        return;
      }
      accept();
    } catch (error) {
      fail(error);
    }
  };

  const enqueueCompletion = (job: BackgroundJob, wake: CompletedWake): void => {
    if (job.notified) return;
    job.notified = true;
    backgroundJobs.delete(job.taskId);
    completionQueue.push(wake);
    failedAttempts = 0;
    scheduleFlush();
  };

  const finalizeDelegationResult = (
    result: Awaited<ReturnType<ExtensionAPI["exec"]>>,
    params: { task_id: string; mode: { kind: string } },
    cancellationError: string | undefined,
  ) => {
    if (result.killed) {
      return {
        isError: true,
        content: [{ type: "text" as const, text: formatSubagentOutput(result.stdout, result.stderr, result.code) }],
        details: { exitCode: result.code, killed: result.killed, verdictAvailable: false },
      };
    }
    let delegated: unknown;
    try { delegated = parseCliJson(result.stdout); }
    catch (error) {
      if (result.code === 0) throw error;
      return {
        isError: true,
        content: [{ type: "text" as const, text: formatSubagentOutput(result.stdout, result.stderr, result.code) }],
        details: { exitCode: result.code, killed: false, verdictAvailable: false },
      };
    }
    if (!isRecord(delegated) || delegated.schema_version !== 1 || delegated.task_id !== params.task_id ||
      delegated.mode !== params.mode.kind || typeof delegated.reason !== "string" ||
      !["completed", "failed", "cancelled", "timed_out"].includes(String(delegated.lifecycle)) ||
      !["passed", "failed", "not_checked"].includes(String(delegated.checking)) ||
      ((params.mode.kind === "tested" || params.mode.kind === "formal") && delegated.checking === "not_checked")) {
      throw new Error("Verity returned an invalid delegation identity or result");
    }
    const projected = projectSubagentReceipt(delegated, result.code);
    return {
      isError: Boolean(cancellationError) || delegated.lifecycle !== "completed" || delegated.checking === "failed",
      content: [
        { type: "text" as const, text: JSON.stringify(projected, null, 2) },
        ...(cancellationError ? [{ type: "text" as const, text: `Cancellation failed: ${cancellationError}` }] : []),
      ],
      details: { result: delegated, ...(cancellationError ? { cancellationError } : {}) },
    };
  };

  pi.registerTool({
    name: "verity_delegate", label: "Verity Delegate",
    description: "Delegate a native audit, tested, formal, or explicitly discouraged unchecked task. The runtime creates every writable worktree and independently checks submissions. No automatic merge or fallback.",
    promptSnippet: "Delegate using audit, tested, formal, or discouraged unchecked mode with the current provider/model/thinking.",
    promptGuidelines: [
      "Audit creates no worktree and has no edit/write tools. Use it to inspect and report.",
      "Tested requires acceptance text and supported check entries. Formal requires a main-owned contract and obligations. Never supply arbitrary checker commands.",
      "In formal mode, artifacts pins Git-tracked files (it does not create them), assumptions must be empty, bounds is TLC-only, and #print axioms / # commands are rejected in Lean targets.",
      "Every writable mode gets an automatic worktree. Do not create one yourself. Both agents receive the exact path. Dedicated edit/write tools are bounded to that tree, including unchecked.",
      "Native shell remains cooperative. This is not an OS sandbox; no WSL, containers, bwrap, or sandbox-exec.",
      "Unchecked is discouraged. Stop and choose a checked mode unless supported checks genuinely cannot apply. Explain the exception. Failed checks never trigger unchecked fallback.",
      "Results retain candidate identity, reason, measured usage, and evidence. Passing tests do not prove complete acceptance coverage. Formal scope/assumptions/bounds limit the claim. Review is separate from strict formal merge approval.",
    ],
    parameters: Type.Object({
      task_id: Type.String({ minLength: 1 }), goal: Type.String({ minLength: 1 }),
      repo_path: Type.Optional(Type.String()), retry_of: Type.Optional(Type.String()),
      background: Type.Optional(Type.Boolean()),
      timeout_secs: Type.Integer({ minimum: 1, maximum: 86400 }), max_tool_calls: Type.Integer({ minimum: 1 }), mode: modeSchema,
    }, { additionalProperties: false }),
    async execute(_id, params, signal, onUpdate, ctx) {
      if (!ctx.model) throw new Error("Select a provider and model before delegation");
      const repo = path.resolve(ctx.cwd, params.repo_path?.trim() || ".");
      const startedAt = Date.now();
      const autoBackgroundAfterSecs = await readAutoBackgroundAfterSecs(repo);
      const existedBeforeSpawn = await taskExistsInDelegations(repo, params.task_id);
      const parentSessionId = extractParentSessionId(ctx);
      let ownedByThisCall = !existedBeforeSpawn;
      let wroteParentLink = false;
      if (ownedByThisCall && parentSessionId) {
        wroteParentLink = await recordParentSessionLink(repo, params.task_id, parentSessionId);
      }
      const thinking = ctx.thinkingLevel ?? pi.getThinkingLevel();
      const routeLabel = `${ctx.model.provider}/${ctx.model.id} (thinking=${thinking})`;
      const request = {
        repo_path: repo, task_id: params.task_id, goal: params.goal, retry_of: params.retry_of,
        execution: { provider: ctx.model.provider, model: ctx.model.id, thinking, timeout_secs: params.timeout_secs, max_tool_calls: params.max_tool_calls },
        mode: params.mode,
      };
      onUpdate?.({ content: [{ type: "text", text: params.mode.kind === "audit"
        ? `Auditing ${repo} with ${routeLabel}; no worktree or edit/write tools.`
        : `Runtime is provisioning the ${params.mode.kind} worktree for ${params.task_id} using ${routeLabel}. The exact path will be returned by the runtime.` }], details: { request } });
      const directory = await mkdtemp(path.join(tmpdir(), "verity-request-"));
      const requestFile = path.join(directory, "request.json");
      let settled = false;
      let handedOff = false;
      let cancellation: Promise<void> | undefined;
      let cancellationError: string | undefined;
      const cancel = () => {
        if (!ownedByThisCall || settled) return;
        cancellation ??= (async () => {
          for (let attempt = 0; attempt < 50 && !settled && ownedByThisCall; attempt++) {
            const response = await pi.exec(verityBin, ["cancel", repo, params.task_id], { cwd: repo, timeout: 5_000 });
            if (response.code === 0) return;
            if (!`${response.stdout}
${response.stderr}`.includes("task is not active")) {
              throw new Error(formatSubagentOutput(response.stdout, response.stderr, response.code));
            }
            await new Promise(resolve => setTimeout(resolve, 100));
          }
          if (!settled && ownedByThisCall) {
            throw new Error("Cancellation could not reach the controller after task reservation retries");
          }
        })().catch(error => {
          cancellationError = String(error);
          onUpdate?.({ content: [{ type: "text", text: `Cancellation failed: ${cancellationError}. Waiting for the controller's result.` }],
            details: { cancellationError, taskId: params.task_id } });
        });
      };
      const cleanupTempFiles = async (suppressUnlinkError: boolean) => {
        let unlinkError: unknown;
        try { await unlink(requestFile); }
        catch (error) {
          if ((error as NodeJS.ErrnoException)?.code !== "ENOENT") unlinkError = error;
        }
        try { await rmdir(directory); } catch {}
        if (!suppressUnlinkError && unlinkError !== undefined) throw unlinkError;
      };
      let result: Awaited<ReturnType<ExtensionAPI["exec"]>>;
      let deadline: ReturnType<typeof setTimeout> | undefined;
      let handoffTimer: ReturnType<typeof setTimeout> | undefined;
      let primaryFailed = false;

      const transitionToBackground = (
        running: Promise<Awaited<ReturnType<ExtensionAPI["exec"]>>>,
      ) => {
        handedOff = true;
        // One-way handoff: detach parent abort listener so Esc in parent chat does not kill the backgrounded worker.
        signal?.removeEventListener("abort", cancel);
        const job: BackgroundJob = {
          taskId: params.task_id,
          repo,
          mode: params.mode.kind,
          startedAt,
          notified: false,
        };
        backgroundJobs.set(params.task_id, job);
        void running.then(
          (bgResult) => {
            settled = true;
            clearTimeout(deadline);
            void Promise.resolve(cancellation).finally(() => cleanupTempFiles(true));
            const elapsedSecs = Math.round(((Date.now() - startedAt) / 1000) * 1000) / 1000;
            if (ownedByThisCall && !wroteParentLink && parentSessionId && !isDuplicateTaskRejection(bgResult)) {
              void recordParentSessionLink(repo, params.task_id, parentSessionId);
            }
            try {
              const finalized = finalizeDelegationResult(bgResult, params, cancellationError);
              const delegated = isRecord(finalized.details?.result) ? finalized.details.result : undefined;
              const failureKind = readNonEmptyString(delegated?.failure_kind)
                ?? readNonEmptyString(delegated?.failureKind);
              const status = typeof delegated?.lifecycle === "string"
                ? delegated.lifecycle
                : (finalized.isError ? "failed" : "completed");
              enqueueCompletion(
                job,
                {
                  taskId: params.task_id,
                  mode: params.mode.kind,
                  elapsedSecs,
                  status,
                  checking: typeof delegated?.checking === "string" ? delegated.checking : undefined,
                  reason: delegated
                    ? (failureKind ?? status)
                    : readNonEmptyString(finalized.content[0]?.text),
                  failureKind,
                  evidencePath: extractEvidencePath(delegated),
                  phase: readNonEmptyString(delegated?.phase),
                  summary: "",
                  isError: Boolean(finalized.isError),
                },
              );
            } catch (error) {
              const concise = error instanceof Error ? error.message.split(/\r?\n/, 1)[0] : "execution_error";
              enqueueCompletion(
                job,
                {
                  taskId: params.task_id,
                  mode: params.mode.kind,
                  elapsedSecs,
                  status: "failed",
                  reason: concise,
                  summary: "",
                  isError: true,
                },
              );
            }
          },
          (error) => {
            settled = true;
            clearTimeout(deadline);
            void Promise.resolve(cancellation).finally(() => cleanupTempFiles(true));
            const elapsedSecs = Math.round(((Date.now() - startedAt) / 1000) * 1000) / 1000;
            const concise = error instanceof Error ? error.message.split(/\r?\n/, 1)[0] : "execution_error";
            enqueueCompletion(
              job,
              {
                taskId: params.task_id,
                mode: params.mode.kind,
                elapsedSecs,
                status: "failed",
                reason: concise,
                summary: "",
                isError: true,
              },
            );
          },
        );
        const elapsedSecs = Math.round(((Date.now() - startedAt) / 1000) * 1000) / 1000;
        const receipt = {
          task_id: params.task_id,
          status: "backgrounded" as const,
          elapsed_secs: elapsedSecs,
        };
        onUpdate?.({
          content: [{ type: "text", text: JSON.stringify(receipt) }],
          details: { backgrounded: true, ...receipt },
        });
        return {
          content: [{ type: "text" as const, text: JSON.stringify(receipt, null, 2) }],
          details: { backgrounded: true, ...receipt },
        };
      };

      try {
        await writeFile(requestFile, JSON.stringify(request), { flag: "wx", mode: 0o600 });
        const running = pi.exec(verityBin, ["delegate", `@${requestFile}`], { cwd: repo });
        void running.then(
          (res) => {
            if (isDuplicateTaskRejection(res)) {
              ownedByThisCall = false;
              settled = true;
              if (wroteParentLink && parentSessionId) {
                void removeParentSessionLinkIfOwner(repo, params.task_id, parentSessionId);
              }
            }
          },
          () => {},
        );
        deadline = setTimeout(cancel, Math.min((params.timeout_secs + 120) * 1000, 2_147_483_647));
        if (params.background === true) {
          return transitionToBackground(running);
        }
        signal?.addEventListener("abort", cancel, { once: true });
        if (signal?.aborted) cancel();
        if (autoBackgroundAfterSecs > 0 && autoBackgroundAfterSecs < params.timeout_secs) {
          const outcome = await Promise.race([
            running.then(
              (value) => ({ kind: "settled" as const, value }),
              (error) => ({ kind: "rejected" as const, error }),
            ),
            new Promise<{ kind: "backgrounded" }>((resolve) => {
              handoffTimer = setTimeout(
                () => resolve({ kind: "backgrounded" }),
                Math.min(Math.round(autoBackgroundAfterSecs * 1000), 2_147_483_647),
              );
            }),
          ]);
          clearTimeout(handoffTimer);
          if (outcome.kind === "backgrounded") {
            return transitionToBackground(running);
          }
          if (outcome.kind === "rejected") {
            throw outcome.error;
          }
          result = outcome.value;
        } else {
          result = await running;
        }
      } catch (error) {
        primaryFailed = true;
        if (wroteParentLink && parentSessionId) {
          await removeParentSessionLinkIfOwner(repo, params.task_id, parentSessionId);
        }
        throw error;
      } finally {
        clearTimeout(handoffTimer);
        if (!handedOff) {
          settled = true;
          signal?.removeEventListener("abort", cancel);
          clearTimeout(deadline);
          await cancellation;
          await cleanupTempFiles(primaryFailed);
        }
      }
      const finalized = finalizeDelegationResult(result, params, cancellationError);
      if (ownedByThisCall && !wroteParentLink && parentSessionId && isRecord(finalized.details?.result)) {
        await recordParentSessionLink(repo, params.task_id, parentSessionId);
      }
      if (isRecord(finalized.details?.result)) {
        const projectedText =
          finalized.content[0]?.text ??
          JSON.stringify(projectSubagentReceipt(finalized.details.result, result.code));
        onUpdate?.({ content: [{ type: "text", text: projectedText }], details: { result: finalized.details.result } });
      }
      return finalized;
    },
  });
  pi.registerTool({
    name: "verity_cancel", label: "Verity Cancel",
    description: "Request cooperative cancellation of one active task. Its controller stops native worker/checker groups and persists the result.",
    parameters: Type.Object({ repo_path: Type.Optional(Type.String()), task_id: Type.String({ minLength: 1 }) }, { additionalProperties: false }),
    async execute(_id, params, _signal, _onUpdate, ctx) {
      const repo = path.resolve(ctx.cwd, params.repo_path?.trim() || ".");
      const response = await pi.exec(verityBin, ["cancel", repo, params.task_id], { cwd: repo, timeout: 5_000 });
      if (response.code !== 0) throw new Error(formatSubagentOutput(response.stdout, response.stderr, response.code));
      return { content: [{ type: "text", text: response.stdout }], details: { cancellationRequested: true, taskId: params.task_id } };
    },
  });
  pi.registerTool({
    name: "verity_list_results", label: "Verity Results",
    description: "Load persisted results for all four delegation modes. Legacy formal handoffs remain available through desktop review.",
    parameters: Type.Object({ repo_path: Type.Optional(Type.String()) }, { additionalProperties: false }),
    async execute(_id, params, signal, _onUpdate, ctx) {
      const repo = path.resolve(ctx.cwd, params.repo_path?.trim() || ".");
      const result = await pi.exec(verityBin, ["results", repo], { cwd: repo, signal, timeout: 10_000 });
      if (result.code !== 0) throw new Error(formatSubagentOutput(result.stdout, result.stderr, result.code));
      const results = parseCliJson(result.stdout);
      if (!Array.isArray(results)) throw new Error("Verity returned invalid result listing");
      const projectedResults = results
        .filter(isRecord)
        .map((entry) => projectSubagentReceipt(entry, 0));
      return { content: [{ type: "text", text: JSON.stringify(projectedResults, null, 2) }], details: { results } };
    },
  });
  pi.registerTool({
    name: "verity_cleanup", label: "Verity Cleanup",
    description: "Explicitly remove a retained worker worktree and matching candidate ref after review. Requires expected candidate identity. Runtime refuses active, dirty, changed, or unknown workspaces and preserves the result.",
    parameters: Type.Object({ repo_path: Type.Optional(Type.String()), task_id: Type.String(), expected_candidate: Type.String() }, { additionalProperties: false }),
    async execute(_id, params, signal, _onUpdate, ctx) {
      const repo = path.resolve(ctx.cwd, params.repo_path?.trim() || ".");
      const result = await pi.exec(verityBin, ["cleanup", repo, params.task_id, params.expected_candidate], { cwd: repo, signal, timeout: 30_000 });
      if (result.code !== 0) throw new Error(formatSubagentOutput(result.stdout, result.stderr, result.code));
      const cleanup = parseCliJson(result.stdout);
      const projectedCleanup = isRecord(cleanup) ? projectSubagentReceipt(cleanup, 0) : {};
      return { content: [{ type: "text", text: JSON.stringify(projectedCleanup, null, 2) }], details: { cleanup } };
    },
  });
}

export default function verityExtension(pi: ExtensionAPI): void {
  registerConfiguredProviders(pi);
  registerVeritySubagentTools(pi);
}
