export type ModeKind = "audit" | "tested" | "formal" | "unchecked";
export type CheckingOutcome = "passed" | "failed" | "not_checked" | "pending";
type Workspace = { base_ref: string; write_scope: string[]; forbidden: string[] };
export type TestCheck = {
  id: string;
  language: "javascript" | "typescript" | "python" | "rust";
  adapter: "node" | "vitest" | "pytest" | "unittest" | "cargo";
  project_dir: string;
  targets: string[];
  protected_paths: string[];
};
export type FormalCheck = {
  id: string;
  adapter: "kani" | "lean" | "verus" | "tlc";
  project_dir: string;
  targets: string[];
  obligations: { name: string; statement: string }[];
  artifacts: { path: string; content: string }[];
  scope: "code" | "model" | "correspondence";
  assumptions: string[];
  bounds: string[];
  allowed_axioms: string[];
};
export type FormalContract = { identity: string; checks: FormalCheck[] };
export type DelegationMode =
  | { kind: "audit" }
  | (Workspace & { kind: "tested"; acceptance: string; checks: TestCheck[] })
  | (Workspace & { kind: "formal"; contract: FormalContract })
  | (Workspace & { kind: "unchecked"; exception_reason: string });
export type Execution = {
  provider: string; model: string; thinking: string | null;
  timeout_secs: number; max_tool_calls: number;
};
export type DelegationRequest = {
  repo_path: string; task_id: string; goal: string; retry_of?: string;
  execution: Execution; mode: DelegationMode;
};
export type CheckResult = {
  id: string; outcome: CheckingOutcome; reason: string; unavailable: boolean;
  executed: number; failed: number; skipped: number; version: string | null;
  evidence: string[]; scope: "code" | "model" | "correspondence" | null;
  assumptions: string[]; bounds: string[]; case_ids: string[];
};
type ResultIdentity = {
  schema_version: number; task_id: string;
  lifecycle: "running" | "completed" | "failed" | "cancelled" | "timed_out";
  checking: CheckingOutcome; reason: string; provider: string; model: string;
  thinking: string | null; worktree_path: string | null;
  base_commit: string | null; candidate_commit: string | null; checked_commit: string | null;
  request_digest: string; checks: CheckResult[]; evidence: string[]; summary: string;
  elapsed_ms: number; tool_calls: number; cleaned_up: boolean; claim_limits: string[];
  phase?: string | null;
  failure_kind?: string | null;
  limits?: { timeout_secs: number; max_tool_calls: number } | null;
};
export type DelegationResult = ResultIdentity & (
  | { mode: "audit"; lifecycle: "running"; checking: "not_checked" | "pending"; worktree_path: null }
  | { mode: "audit"; lifecycle: Exclude<ResultIdentity["lifecycle"], "running">; checking: "not_checked"; worktree_path: null }
  | { mode: "unchecked"; lifecycle: "running"; checking: "not_checked" | "pending" }
  | { mode: "unchecked"; lifecycle: Exclude<ResultIdentity["lifecycle"], "running">; checking: "not_checked" }
  | { mode: "tested" | "formal"; lifecycle: "running"; checking: "not_checked" | "pending" | "failed" }
  | { mode: "tested" | "formal"; lifecycle: Exclude<ResultIdentity["lifecycle"], "running">; checking: "passed" | "failed" }
);

export function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}
function record(value: unknown): Record<string, unknown> {
  if (!isRecord(value)) throw new Error("Expected an object");
  return value;
}
function text(value: unknown): string {
  if (typeof value !== "string") throw new Error("Expected a string");
  return value;
}
function strings(value: unknown): string[] {
  if (!Array.isArray(value)) throw new Error("Expected a string array");
  return value.map(text);
}
function nullableText(value: unknown): string | null { return value === null ? null : text(value); }
function count(value: unknown): number {
  if (typeof value !== "number" || !Number.isSafeInteger(value) || value < 0) throw new Error("Invalid count");
  return value;
}
function nonempty(value: unknown): string {
  const parsed = text(value);
  if (!parsed.trim()) throw new Error("Required text is empty");
  return parsed;
}
function exact(value: Record<string, unknown>, allowed: string[]): void {
  const unexpected = Object.keys(value).find(key => !allowed.includes(key));
  if (unexpected) throw new Error(`Unknown field ${unexpected}`);
}
function commit(value: unknown): string | null {
  const parsed = nullableText(value);
  if (parsed !== null && !/^[0-9a-f]{40}$/.test(parsed)) throw new Error("Invalid commit identity");
  return parsed;
}
function entries<T>(value: unknown, parse: (item: unknown) => T): T[] {
  if (!Array.isArray(value) || value.length === 0) throw new Error("Required entries are empty");
  return value.map(parse);
}
export function parseModeKind(value: unknown): ModeKind {
  switch (value) {
    case "audit": case "tested": case "formal": case "unchecked": return value;
    default: throw new Error(`Unknown delegation mode ${String(value)}`);
  }
}
function outcome(value: unknown): CheckingOutcome {
  switch (value) {
    case "passed": case "failed": case "not_checked": case "pending": return value;
    default: throw new Error("Unknown checking outcome");
  }
}
function scope(value: unknown): FormalCheck["scope"] {
  switch (value) {
    case "code": case "model": case "correspondence": return value;
    default: throw new Error("Unknown claim scope");
  }
}
function parseTestCheck(value: unknown): TestCheck {
  const v = record(value);
  exact(v, ["id", "language", "adapter", "project_dir", "targets", "protected_paths"]);
  const { language, adapter } = v;
  if (language !== "javascript" && language !== "typescript" && language !== "python" && language !== "rust") throw new Error("Unsupported language");
  if (adapter !== "node" && adapter !== "vitest" && adapter !== "pytest" && adapter !== "unittest" && adapter !== "cargo") throw new Error("Unsupported test adapter");
  const supported = language === "javascript" ? adapter === "node" || adapter === "vitest"
    : language === "typescript" ? adapter === "vitest"
    : language === "python" ? adapter === "pytest" || adapter === "unittest" : adapter === "cargo";
  if (!supported) throw new Error("Unsupported language/adapter combination");
  return { id: nonempty(v.id), language, adapter, project_dir: nonempty(v.project_dir),
    targets: entries(v.targets, nonempty), protected_paths: v.protected_paths === undefined ? [] : strings(v.protected_paths) };
}
function parseFormalCheck(value: unknown): FormalCheck {
  const v = record(value);
  exact(v, ["id", "adapter", "project_dir", "targets", "obligations", "artifacts", "scope", "assumptions", "bounds", "allowed_axioms"]);
  const { adapter } = v;
  if (adapter !== "kani" && adapter !== "lean" && adapter !== "verus" && adapter !== "tlc") throw new Error("Unsupported formal adapter");
  return { id: nonempty(v.id), adapter, project_dir: nonempty(v.project_dir), targets: entries(v.targets, nonempty),
    obligations: entries(v.obligations, value => { const o = record(value); exact(o, ["name", "statement"]); return { name: nonempty(o.name), statement: nonempty(o.statement) }; }),
    artifacts: entries(v.artifacts, value => { const a = record(value); exact(a, ["path", "content"]); return { path: nonempty(a.path), content: nonempty(a.content) }; }),
    scope: scope(v.scope), assumptions: strings(v.assumptions), bounds: strings(v.bounds), allowed_axioms: strings(v.allowed_axioms) };
}
export function parseDelegationMode(value: unknown): DelegationMode {
  const v = record(value);
  const kind = parseModeKind(v.kind);
  const common = ["kind", "base_ref", "write_scope", "forbidden"];
  if (kind === "audit") { exact(v, ["kind"]); return { kind }; }
  exact(v, [...common, ...(kind === "tested" ? ["acceptance", "checks"] : kind === "formal" ? ["contract"] : ["exception_reason"])]);
  const workspace = { base_ref: nonempty(v.base_ref), write_scope: entries(v.write_scope, nonempty), forbidden: strings(v.forbidden) };
  switch (kind) {
    case "tested": return { kind, ...workspace, acceptance: nonempty(v.acceptance), checks: entries(v.checks, parseTestCheck) };
    case "formal": {
      const c = record(v.contract);
      exact(c, ["identity", "checks"]);
      return { kind, ...workspace, contract: { identity: nonempty(c.identity), checks: entries(c.checks, parseFormalCheck) } };
    }
    case "unchecked": return { kind, ...workspace, exception_reason: nonempty(v.exception_reason) };
  }
}
function parseCheckResult(value: unknown): CheckResult {
  const v = record(value);
  if (typeof v.unavailable !== "boolean") throw new Error("Invalid unavailable flag");
  return { id: text(v.id), outcome: outcome(v.outcome), reason: text(v.reason), unavailable: v.unavailable,
    executed: count(v.executed), failed: count(v.failed), skipped: count(v.skipped), version: nullableText(v.version),
    evidence: strings(v.evidence), scope: v.scope === null ? null : scope(v.scope), assumptions: strings(v.assumptions), bounds: strings(v.bounds), case_ids: strings(v.case_ids) };
}
export function parseDelegationResult(value: unknown): DelegationResult {
  const v = record(value);
  if (v.schema_version !== 1) throw new Error("Unsupported result schema version");
  const mode = parseModeKind(v.mode);
  const lifecycle = v.lifecycle;
  if (lifecycle !== "running" && lifecycle !== "completed" && lifecycle !== "failed" && lifecycle !== "cancelled" && lifecycle !== "timed_out") throw new Error("Unknown lifecycle");
  if (!Array.isArray(v.checks)) throw new Error("Invalid checks");
  if (v.cleaned_up !== undefined && typeof v.cleaned_up !== "boolean") throw new Error("Invalid cleanup state");
  const digest = text(v.request_digest);
  if (!/^[0-9a-f]{64}$/.test(digest)) throw new Error("Invalid request digest");
  const parsedPhase = v.phase === undefined ? undefined : nullableText(v.phase);
  const parsedFailureKind = v.failure_kind === undefined ? undefined : nullableText(v.failure_kind);
  let parsedLimits: { timeout_secs: number; max_tool_calls: number } | null | undefined;
  if (v.limits === null) {
    parsedLimits = null;
  } else if (v.limits !== undefined) {
    const lim = record(v.limits);
    parsedLimits = {
      timeout_secs: count(lim.timeout_secs),
      max_tool_calls: count(lim.max_tool_calls),
    };
  }
  const common = { schema_version: 1, task_id: text(v.task_id), lifecycle,
    checking: outcome(v.checking), reason: text(v.reason), provider: text(v.provider), model: text(v.model),
    thinking: nullableText(v.thinking), worktree_path: nullableText(v.worktree_path), base_commit: commit(v.base_commit),
    candidate_commit: commit(v.candidate_commit), checked_commit: commit(v.checked_commit), request_digest: digest,
    checks: v.checks.map(parseCheckResult), evidence: strings(v.evidence), summary: text(v.summary),
    elapsed_ms: count(v.elapsed_ms), tool_calls: count(v.tool_calls), cleaned_up: v.cleaned_up === true, claim_limits: strings(v.claim_limits),
    ...(parsedPhase !== undefined ? { phase: parsedPhase } : {}),
    ...(parsedFailureKind !== undefined ? { failure_kind: parsedFailureKind } : {}),
    ...(parsedLimits !== undefined ? { limits: parsedLimits } : {}) } satisfies ResultIdentity;
  if (mode === "audit") {
    if (common.worktree_path !== null || common.checked_commit !== null || common.checks.length !== 0) {
      throw new Error("Audit cannot have a worktree or checked pass");
    }
    if (lifecycle === "running") {
      if (common.checking !== "not_checked" && common.checking !== "pending") {
        throw new Error("Audit cannot have a worktree or checked pass");
      }
      return { ...common, mode, lifecycle, checking: common.checking, worktree_path: null };
    }
    if (common.checking !== "not_checked") throw new Error("Audit cannot have a worktree or checked pass");
    return { ...common, mode, lifecycle, checking: "not_checked", worktree_path: null };
  }
  if (mode === "unchecked") {
    if (common.checked_commit !== null || common.checks.length !== 0) {
      throw new Error("Unchecked cannot have a checked pass");
    }
    if (lifecycle === "running") {
      if (common.checking !== "not_checked" && common.checking !== "pending") {
        throw new Error("Unchecked cannot have a checked pass");
      }
      return { ...common, mode, lifecycle, checking: common.checking };
    }
    if (common.checking !== "not_checked") throw new Error("Unchecked cannot have a checked pass");
    return { ...common, mode, lifecycle, checking: "not_checked" };
  }
  if (lifecycle === "running") {
    if (common.checking === "passed") throw new Error("Active tasks cannot have a checked pass");
    return { ...common, mode, lifecycle, checking: common.checking };
  }
  if (common.checking === "not_checked" || common.checking === "pending") {
    throw new Error("Checked modes require a checking verdict");
  }
  if (common.checking === "passed" && (lifecycle !== "completed" || !common.candidate_commit || common.checked_commit !== common.candidate_commit ||
    common.checks.length === 0 || common.checks.some(c => c.outcome !== "passed" || c.unavailable || c.executed === 0 || c.failed !== 0 || c.skipped !== 0))) {
    throw new Error("Checked pass has missing or inconsistent candidate evidence");
  }
  return { ...common, mode, lifecycle, checking: common.checking };
}
