import { isRecord, type DelegationMode, type DelegationResult, type ModeKind } from "./delegation";
export { isRecord };

export type VerifierKind = "kani" | "lean";

export type VerdictStatus =
  | "pass"
  | "counterexample"
  | "inconclusive"
  | "invalid_report";

export interface HygieneViolationView {
  rule: string;
  path: string;
  line: number;
  detail: string;
}

export interface VerdictView {
  status: VerdictStatus;
  reason: string;
  checks_passed: number;
  probes_satisfied: number;
}

export interface HandoffView {
  task_id: string;
  base_commit: string;
  verifier: VerifierKind;
  candidate_commit: string;
  changed_paths: string[];
  extracted_spec: string;
  back_translation: string | null;
  hygiene_clean: boolean;
  hygiene_violations: HygieneViolationView[];
  verdict: VerdictView;
  spec_digest: string;
  diff_text?: string | null;
}

export interface MergeResponse {
  status: "merged" | "conflict";
  commit: string | null;
  already_merged: boolean;
  conflicts: string[];
}

export type SubagentMode = ModeKind;

export type SubagentStatus =
  | "running"
  | "awaiting_spec_review"
  | "approved_for_merge"
  | "merged"
  | "rejected"
  | "completed_readonly"
  | "completed"
  | "failed"
  | "timed_out";

export interface SubagentBudget {
  toolCallsUsed: number;
  toolCallsLimit: number;
  wallClockSecsUsed: number;
  wallClockSecsLimit: number;
}

interface SubagentTaskDetails {
  taskId: string;
  goal: string;
  status: SubagentStatus;
  verifier: VerifierKind | null;
  worktreePath: string | null;
  writeScope: string[];
  budget: SubagentBudget | null;
  diffText?: string;
}

export type SubagentTaskItem = SubagentTaskDetails & { readonly parentSessionId?: string | null; readonly repoPath?: string | null } & (
  | { mode: "formal"; handoff: HandoffView; result?: never }
  | { mode: SubagentMode; result: DelegationResult; handoff?: never }
);

export type SpawnSubagentRequest = {
  taskId: string;
  goal: string;
  mode: DelegationMode;
  timeoutSecs: number;
  maxToolCalls: number;
};

export type MergeTreeStatus =
  | { kind: "clean" }
  | { kind: "conflict"; conflictedPaths: string[] }
  | { kind: "unchecked" };

export type MergeQueueState =
  | "ready"
  | "merging"
  | "merged"
  | "conflict"
  | "error";

export interface MergeQueueEntry {
  taskId: string;
  targetRef: string;
  worktreePath: string;
  handoff: HandoffView;
  approvedDigest: string;
  mergeTree: MergeTreeStatus;
  mergeState: MergeQueueState;
  mergedCommit?: string;
  alreadyMerged?: boolean;
  errorMessage?: string;
}

export type RunLogFilter = "All" | "Merged" | "Handoff" | "ReadOnly";
export type RunLogCategory = "Merged" | "Handoff" | "ReadOnly" | "Other";

export interface RunLogEntry {
  task_id: string;
  kind: string;
  detail: string;
  lineNumber?: number;
  timestamp?: string;
}

export function formatVerifierLabel(verifier: VerifierKind | null): string {
  if (verifier === null) {
    return "No verifier";
  }
  switch (verifier) {
    case "kani":
      return "Rust + Kani";
    case "lean":
      return "Lean 4";
    default: {
      const _exhaustive: never = verifier;
      return _exhaustive;
    }
  }
}

export function parseVerdictStatus(raw: string): VerdictStatus {
  const lower = raw.toLowerCase();
  if (lower === "pass") return "pass";
  if (lower === "counterexample") return "counterexample";
  if (lower === "inconclusive") return "inconclusive";
  return "invalid_report";
}

export function formatVerdictStatus(status: VerdictStatus): string {
  switch (status) {
    case "pass":
      return "Pass";
    case "counterexample":
      return "Counterexample";
    case "inconclusive":
      return "Inconclusive";
    case "invalid_report":
      return "Invalid report";
    default: {
      const _exhaustive: never = status;
      return _exhaustive;
    }
  }
}

export function canApproveHandoff(handoff: HandoffView): boolean {
  return (
    handoff.hygiene_clean &&
    handoff.hygiene_violations.length === 0 &&
    handoff.verdict.status === "pass"
  );
}

export function approvalBlockers(handoff: HandoffView): string[] {
  const blockers: string[] = [];
  if (!handoff.hygiene_clean || handoff.hygiene_violations.length > 0) {
    const count = handoff.hygiene_violations.length;
    blockers.push(
      count > 0
        ? `Layer 1 AST hygiene reported ${count} violation${count === 1 ? "" : "s"}`
        : "Layer 1 AST hygiene check did not pass"
    );
  }
  if (handoff.verdict.status !== "pass") {
    blockers.push(
      `Layer 2 verifier verdict is ${formatVerdictStatus(handoff.verdict.status)}`
    );
  }
  return blockers;
}

export function digestsMatch(
  handoffDigest: string,
  approvedDigest: string
): boolean {
  const left = handoffDigest.trim().toLowerCase();
  const right = approvedDigest.trim().toLowerCase();
  return left.length > 0 && left === right;
}

export function shortenDigest(digest: string, head = 12, tail = 6): string {
  const trimmed = digest.trim();
  if (trimmed.length <= head + tail + 3) {
    return trimmed;
  }
  return `${trimmed.slice(0, head)}…${trimmed.slice(-tail)}`;
}

export function budgetRatio(used: number, limit: number): number {
  if (limit <= 0) {
    return 0;
  }
  return Math.max(0, Math.min(1, used / limit));
}

export function formatDurationSecs(totalSeconds: number): string {
  const clamped = Math.max(0, Math.floor(totalSeconds));
  if (clamped < 60) {
    return `${clamped}s`;
  }
  const mins = Math.floor(clamped / 60);
  const secs = clamped % 60;
  return secs === 0 ? `${mins}m` : `${mins}m ${secs}s`;
}

export function classifyRunLogKind(kind: string): RunLogCategory {
  const normalized = kind.trim().toLowerCase();
  if (normalized === "merged" || normalized === "merge_conflict") {
    return "Merged";
  }
  if (
    normalized === "handoff_ready" ||
    normalized === "awaiting_spec_review" ||
    normalized === "approved_for_merge" ||
    normalized === "rejected_scope" ||
    normalized === "rejected_spec"
  ) {
    return "Handoff";
  }
  if (normalized === "completed_readonly" || normalized === "readonly") {
    return "ReadOnly";
  }
  return "Other";
}

export function parseRunLogLine(
  rawLine: string,
  lineNumber: number
): RunLogEntry | null {
  const trimmed = rawLine.trim();
  if (trimmed.length === 0) {
    return null;
  }
  try {
    const parsed: unknown = JSON.parse(trimmed);
    if (
      isRecord(parsed) &&
      typeof parsed.task_id === "string" &&
      typeof parsed.kind === "string" &&
      typeof parsed.detail === "string"
    ) {
      return {
        task_id: parsed.task_id,
        kind: parsed.kind,
        detail: parsed.detail,
        lineNumber,
        timestamp:
          typeof parsed.timestamp === "string" ? parsed.timestamp : undefined,
      };
    }
  } catch {
  }
  return {
    task_id: `line-${lineNumber}`,
    kind: "unparsed",
    detail: trimmed,
    lineNumber,
  };
}

export function parseRunLogLines(rawLines: readonly string[]): RunLogEntry[] {
  const entries: RunLogEntry[] = [];
  for (let i = 0; i < rawLines.length; i += 1) {
    const entry = parseRunLogLine(rawLines[i], i + 1);
    if (entry !== null) {
      entries.push(entry);
    }
  }
  return entries;
}

export interface SubagentTranscriptEntry {
  readonly id: string;
  readonly role: "user" | "assistant" | "tool" | "system";
  readonly content: string;
  readonly thinking?: string;
  readonly thinkingDurationMs?: number;
  readonly toolName?: string;
  readonly toolStatus?: "running" | "done" | "error";
  readonly command?: string;
  readonly argsSummary?: string;
  readonly isError?: boolean;
  readonly exitCode?: number;
  readonly timestamp?: string;
}

export interface SubagentTranscriptView {
  readonly taskId: string;
  readonly title: string;
  readonly parentSessionId?: string | null;
  readonly prompt: string;
  readonly status: SubagentStatus;
  readonly durationMs?: number | null;
  readonly entries: readonly SubagentTranscriptEntry[];
  readonly evidence: readonly string[];
  readonly summary?: string | null;
}

export function isSubagentStatus(raw: unknown): raw is SubagentStatus {
  return (
    raw === "running" ||
    raw === "awaiting_spec_review" ||
    raw === "approved_for_merge" ||
    raw === "merged" ||
    raw === "rejected" ||
    raw === "completed_readonly" ||
    raw === "completed" ||
    raw === "failed" ||
    raw === "timed_out"
  );
}

export function parseSubagentTranscriptView(
  raw: unknown,
  fallbackTaskId: string
): SubagentTranscriptView {
  if (!isRecord(raw)) {
    return {
      taskId: fallbackTaskId,
      title: fallbackTaskId,
      prompt: "",
      status: "completed",
      entries: [],
      evidence: [],
    };
  }
  const str = (...keys: string[]): string | undefined => {
    for (const k of keys) {
      const val = raw[k];
      if (typeof val === "string") return val;
    }
    return undefined;
  };
  const num = (...keys: string[]): number | null => {
    for (const k of keys) {
      const val = raw[k];
      if (typeof val === "number" && Number.isFinite(val)) return val;
    }
    return null;
  };
  const readEntryStr = (obj: Record<string, unknown>, ...keys: string[]): string | undefined => {
    for (const k of keys) {
      const v = obj[k];
      if (typeof v === "string" && v.trim().length > 0) return v.trim();
    }
    return undefined;
  };
  const readEntryNum = (obj: Record<string, unknown>, ...keys: string[]): number | undefined => {
    for (const k of keys) {
      const v = obj[k];
      if (typeof v === "number" && Number.isFinite(v)) return v;
    }
    return undefined;
  };
  const rawEntries = Array.isArray(raw.entries) ? raw.entries : [];
  const entries: SubagentTranscriptEntry[] = rawEntries
    .filter(isRecord)
    .map((entry, idx) => {
      const toolName = readEntryStr(entry, "toolName", "tool_name");
      const roleRaw = typeof entry.role === "string" ? entry.role.trim() : "";
      const roleLower = roleRaw.toLowerCase();
      const role: SubagentTranscriptEntry["role"] =
        roleLower === "user"
          ? "user"
          : roleLower === "assistant"
            ? "assistant"
            : roleLower === "tool" ||
                roleLower === "toolresult" ||
                roleLower === "tool_result" ||
                roleLower === "toolcall" ||
                roleLower === "tool_call"
              ? "tool"
              : roleLower === "system" ||
                  roleLower === "developer" ||
                  roleLower === "notice" ||
                  roleLower === "custom"
                ? "system"
                : toolName !== undefined
                  ? "tool"
                  : "system";
      const details = isRecord(entry.details) ? entry.details : null;
      const isError =
        entry.isError === true ||
        entry.is_error === true ||
        (details !== null && (details.isError === true || details.is_error === true));
      const exitCode =
        readEntryNum(entry, "exitCode", "exit_code") ??
        (details ? readEntryNum(details, "exitCode", "exit_code") : undefined);
      const hasToolFailure = isError || (exitCode !== undefined && exitCode !== 0);
      const toolStatusRaw = entry.toolStatus ?? entry.tool_status;
      const parsedToolStatus: SubagentTranscriptEntry["toolStatus"] =
        toolStatusRaw === "running" || toolStatusRaw === "done" || toolStatusRaw === "error"
          ? toolStatusRaw
          : undefined;
      const toolStatus: SubagentTranscriptEntry["toolStatus"] =
        hasToolFailure ? "error" : parsedToolStatus ?? (role === "tool" ? "done" : undefined);
      const rawArgs = entry.args ?? entry.arguments ?? entry.toolArgs ?? entry.tool_args ?? entry.input;
      const argsObj = isRecord(rawArgs) ? rawArgs : null;
      const command =
        readEntryStr(entry, "command", "cmd") ??
        (argsObj ? readEntryStr(argsObj, "command", "cmd") : undefined);
      let argsSummary =
        readEntryStr(entry, "argsSummary", "args_summary") ??
        (typeof rawArgs === "string" && rawArgs.trim().length > 0 ? rawArgs.trim() : undefined) ??
        (argsObj
          ? readEntryStr(argsObj, "path", "file_path", "filePath", "pattern", "query", "mode", "task_id", "taskId")
          : undefined);
      if (!argsSummary && !command && argsObj && Object.keys(argsObj).length > 0) {
        argsSummary = JSON.stringify(argsObj);
      }
      const thinkingDuration = readEntryNum(entry, "thinkingDurationMs", "thinking_duration_ms");
      const content =
        typeof entry.text === "string"
          ? entry.text
          : typeof entry.content === "string"
            ? entry.content
            : "";
      const rawTimestampMs = readEntryNum(entry, "timestampMs", "timestamp_ms");
      const timestamp =
        typeof entry.timestamp === "string" && entry.timestamp.trim().length > 0
          ? entry.timestamp
          : rawTimestampMs !== undefined && !Number.isNaN(new Date(rawTimestampMs).getTime())
            ? new Date(rawTimestampMs).toISOString()
            : undefined;
      return {
        id: typeof entry.id === "string" && entry.id.trim() ? entry.id : `entry-${idx}`,
        role,
        content,
        thinking: typeof entry.thinking === "string" ? entry.thinking : undefined,
        thinkingDurationMs: thinkingDuration,
        toolName,
        toolStatus,
        ...(command !== undefined ? { command } : {}),
        ...(argsSummary !== undefined ? { argsSummary } : {}),
        ...(isError ? { isError: true } : {}),
        ...(exitCode !== undefined ? { exitCode } : {}),
        timestamp,
      };
    });
  const evidence = Array.isArray(raw.evidence)
    ? raw.evidence.filter((item): item is string => typeof item === "string")
    : [];
  const statusRaw = raw.status;
  const status: SubagentStatus = isSubagentStatus(statusRaw) ? statusRaw : "completed";
  const explicitDurationMs = num("durationMs", "duration_ms", "elapsed_ms");
  const workedDurationSecs = num("workedDurationSecs", "worked_duration_secs");
  const durationMs =
    explicitDurationMs ??
    (workedDurationSecs !== null ? Math.round(workedDurationSecs * 1000) : null);
  return {
    taskId: str("taskId", "task_id") ?? fallbackTaskId,
    title: str("title", "goal") ?? str("taskId", "task_id") ?? fallbackTaskId,
    parentSessionId: str("parentSessionId", "parent_session_id") ?? null,
    prompt: str("prompt", "goal") ?? "",
    status,
    durationMs,
    entries,
    evidence,
    summary: str("summary") ?? null,
  };
}
