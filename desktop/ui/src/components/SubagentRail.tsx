import { useState, type FormEvent } from "react";
import {
  budgetRatio,
  formatDurationSecs,
  formatVerifierLabel,
  type SpawnSubagentRequest,
  type SubagentMode,
  type SubagentStatus,
  type SubagentTaskItem,
} from "../types/verity";
import {
  AlertIcon,
  ClockIcon,
  CloseIcon,
  CpuIcon,
  PlusIcon,
  RefreshIcon,
  ShieldCheckIcon,
  TerminalIcon,
} from "./Icons";
import { delegationIdentityKey } from "../hooks/useDelegationWorkspace";
import { parseDelegationMode, parseModeKind } from "../types/delegation";
import "./VerificationRail.css";

export interface SubagentRailProps {
  tasks: readonly SubagentTaskItem[];
  selectedTaskId: string | null;
  onSelectTask: (taskId: string) => void;
  onSpawnSubagent?: (request: SpawnSubagentRequest) => void | Promise<void>;
  spawning?: boolean;
}

type StatusTone = "info" | "warning" | "success" | "danger" | "neutral";

interface StatusPresentation {
  label: string;
  tone: StatusTone;
}

export function statusPresentation(
  status: SubagentStatus,
  mode?: SubagentMode,
  phase?: string | null
): StatusPresentation {
  switch (status) {
    case "running":
      if (
        (mode === "tested" || mode === "formal") &&
        typeof phase === "string" &&
        phase.trim().toLowerCase() === "checking"
      ) {
        return { label: "Checking", tone: "info" };
      }
      return { label: "Running", tone: "info" };
    case "awaiting_spec_review":
      return { label: "Review", tone: "warning" };
    case "approved_for_merge":
      return { label: "Approved", tone: "success" };
    case "merged":
      return { label: "Merged", tone: "success" };
    case "completed":
    case "completed_readonly":
      return { label: "Done", tone: "neutral" };
    case "rejected":
      return { label: "Rejected", tone: "danger" };
    case "failed":
      return { label: "Failed", tone: "danger" };
    case "timed_out":
      return { label: "Timed out", tone: "danger" };
    default: {
      const _exhaustive: never = status;
      return _exhaustive;
    }
  }
}

function isActiveStatus(status: SubagentStatus): boolean {
  return (
    status === "running" ||
    status === "awaiting_spec_review" ||
    status === "approved_for_merge"
  );
}

function ratioSeverity(ratio: number): "normal" | "warn" | "danger" {
  if (ratio >= 0.95) {
    return "danger";
  }
  if (ratio >= 0.85) {
    return "warn";
  }
  return "normal";
}

function parseScopeInput(raw: string): string[] {
  return raw
    .split(/[,\n]/)
    .map((part) => part.trim())
    .filter((part) => part.length > 0);
}

interface BudgetMeterProps {
  label: string;
  valueText: string;
  ratio: number;
  icon: "tools" | "clock";
}

function BudgetMeter({ label, valueText, ratio, icon }: BudgetMeterProps) {
  const pct = Math.round(ratio * 100);
  const severity = ratioSeverity(ratio);
  return (
    <div className="vr-budget-row">
      <div className="vr-budget-meta">
        <span className="vr-budget-label">
          {icon === "tools" ? <CpuIcon size={12} /> : <ClockIcon size={12} />}
          {label}
        </span>
        <span className="vr-budget-value">{valueText}</span>
      </div>
      <div
        className="vr-progress-track"
        role="progressbar"
        aria-label={label}
        aria-valuenow={pct}
        aria-valuemin={0}
        aria-valuemax={100}
      >
        <div
          className={`vr-progress-fill vr-progress-fill--${severity}`}
          style={{ width: `${pct}%` }}
        />
      </div>
    </div>
  );
}

export function SubagentRail({
  tasks,
  selectedTaskId,
  onSelectTask,
  onSpawnSubagent,
  spawning = false,
}: SubagentRailProps) {
  const [formOpen, setFormOpen] = useState(false);
  const [mode, setMode] = useState<SubagentMode>("tested");
  const [taskId, setTaskId] = useState("");
  const [goal, setGoal] = useState("");
  const [scopeInput, setScopeInput] = useState("");
  const [baseRef, setBaseRef] = useState("HEAD");
  const [forbidden, setForbidden] = useState("");
  const [acceptance, setAcceptance] = useState("");
  const [checkJson, setCheckJson] = useState("[]");
  const [contractJson, setContractJson] = useState('{"identity":"","checks":[]}');
  const [exceptionReason, setExceptionReason] = useState("");
  const [timeoutSecs, setTimeoutSecs] = useState(300);
  const [maxToolCalls, setMaxToolCalls] = useState(64);
  const [formError, setFormError] = useState<string | null>(null);

  const activeTasks = tasks.filter((t) => isActiveStatus(t.status));
  const completedTasks = tasks.filter((t) => !isActiveStatus(t.status));

  function handleSpawnSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!onSpawnSubagent) {
      return;
    }

    const trimmedGoal = goal.trim();
    if (trimmedGoal.length === 0) {
      setFormError("Describe the task goal before spawning.");
      return;
    }

    try {
      const trimmedId = taskId.trim();
      if (!/^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(trimmedId)) throw new Error("Use a unique kebab-case task ID.");
      if (!Number.isSafeInteger(timeoutSecs) || timeoutSecs <= 0 || !Number.isSafeInteger(maxToolCalls) || maxToolCalls <= 0) throw new Error("Budgets must be positive integers.");
      const workspace = { base_ref: baseRef.trim(), write_scope: parseScopeInput(scopeInput), forbidden: parseScopeInput(forbidden) };
      const rawMode = mode === "audit" ? { kind: mode }
        : mode === "tested" ? { kind: mode, ...workspace, acceptance, checks: JSON.parse(checkJson) }
        : mode === "formal" ? { kind: mode, ...workspace, contract: JSON.parse(contractJson) }
        : { kind: mode, ...workspace, exception_reason: exceptionReason };
      const parsed = parseDelegationMode(rawMode);
      setFormError(null);
      void Promise.resolve(onSpawnSubagent({ taskId: trimmedId, goal: trimmedGoal, mode: parsed, timeoutSecs, maxToolCalls }))
        .catch(error => setFormError(String(error)));
    } catch (error) { setFormError(error instanceof Error ? error.message : String(error)); }
  }

  function renderTaskCard(task: SubagentTaskItem) {
    const taskKey = delegationIdentityKey(task.repoPath, task.taskId);
    const selected =
      selectedTaskId === taskKey ||
      (selectedTaskId !== null && !selectedTaskId.includes("::") && task.taskId === selectedTaskId);
    const statusInfo = statusPresentation(task.status, task.mode, task.result?.phase);
    const toolRatio = budgetRatio(
      task.budget?.toolCallsUsed ?? 0,
      task.budget?.toolCallsLimit ?? 0
    );
    const clockRatio = budgetRatio(
      task.budget?.wallClockSecsUsed ?? 0,
      task.budget?.wallClockSecsLimit ?? 0
    );
    const maxSeverity = ratioSeverity(Math.max(toolRatio, clockRatio));
    const showMeters = task.budget !== null && task.budget.toolCallsLimit > 0 && task.budget.wallClockSecsLimit > 0 && (selected || task.status === "running");
    const headline =
      task.goal.trim().length > 0 ? task.goal.trim() : task.taskId;
    const verifierText =
      task.verifier !== null
        ? formatVerifierLabel(task.verifier)
        : task.mode === "audit"
          ? "Audit"
          : task.mode;

    return (
      <button
        key={taskKey}
        type="button"
        onClick={() => onSelectTask(taskKey)}
        aria-pressed={selected}
        className={`vr-task-card${selected ? " is-selected" : ""}`}
      >
        <div className="vr-task-top">
          <div className="vr-task-lead">
            <span
              className={`vr-status-dot vr-status-dot--${statusInfo.tone}`}
              aria-hidden="true"
            />
            <span className="vr-task-goal" title={headline}>
              {headline}
            </span>
          </div>
          <span
            className={`vr-status-label vr-status-label--${statusInfo.tone}`}
          >
            {statusInfo.label}
          </span>
        </div>

        <div className="vr-task-meta">
          <span className="vr-task-id" title={task.taskId}>
            {task.taskId}
          </span>
          <span className="vr-meta-sep" aria-hidden="true">
            ·
          </span>
          <span className="vr-verifier-tag">
            {task.verifier !== null ? (
              <ShieldCheckIcon size={12} />
            ) : (
              <TerminalIcon size={12} />
            )}
            {verifierText}
          </span>
          <span
            className={`vr-budget-compact${
              maxSeverity === "danger"
                ? " vr-budget-compact--danger"
                : maxSeverity === "warn"
                  ? " vr-budget-compact--warn"
                  : ""
            }`}
          >
            {task.budget ? `${task.budget.toolCallsUsed} tools · ${formatDurationSecs(task.budget.wallClockSecsUsed)}` : "Usage not recorded"}
          </span>
          {task.result?.failure_kind && (
            <>
              <span className="vr-meta-sep" aria-hidden="true">·</span>
              <span className="vr-failure-kind" title={task.result.failure_kind}>
                {task.result.failure_kind}
              </span>
            </>
          )}
        </div>

        {showMeters && (
          <div className="vr-budget-block">
            <BudgetMeter
              label="Tool calls"
              valueText={`${task.budget?.toolCallsUsed ?? 0}/${task.budget?.toolCallsLimit ?? 0}`}
              ratio={toolRatio}
              icon="tools"
            />
            <BudgetMeter
              label="Wall clock"
              valueText={`${formatDurationSecs(task.budget?.wallClockSecsUsed ?? 0)} / ${formatDurationSecs(task.budget?.wallClockSecsLimit ?? 0)}`}
              ratio={clockRatio}
              icon="clock"
            />
          </div>
        )}
      </button>
    );
  }

  return (
    <aside className="vr-panel" aria-label="Verity subagent rail">
      <div className="vr-header">
        <div className="vr-title-row">
          <CpuIcon size={16} />
          <h2 className="vr-title">Subagents</h2>
          <span className="vr-count-pill">{tasks.length}</span>
        </div>
        {onSpawnSubagent && (
          <button
            type="button"
            className={`vr-btn vr-btn--sm ${formOpen ? "vr-btn--ghost" : "vr-btn--primary"}`}
            aria-expanded={formOpen}
            onClick={() => {
              setFormOpen((prev) => !prev);
              setFormError(null);
            }}
          >
            {formOpen ? (
              <>
                <CloseIcon size={13} />
                Close
              </>
            ) : (
              <>
                <PlusIcon size={13} />
                Spawn
              </>
            )}
          </button>
        )}
      </div>

      {formOpen && onSpawnSubagent && (
        <form className="vr-spawn-form" onSubmit={handleSpawnSubmit}>
          <div className="vr-segmented" role="group" aria-label="Subagent mode">
            {(["audit", "tested", "formal", "unchecked"] satisfies SubagentMode[]).map(kind => (
              <button type="button" key={kind} className={`vr-segmented-btn${mode === kind ? " is-active" : ""}`}
                aria-pressed={mode === kind} onClick={() => setMode(parseModeKind(kind))}>{kind === "unchecked" ? "Unchecked" : kind}</button>
            ))}
          </div>
          <p className="vr-empty-state">{mode === "audit" ? "Audit has no worktree or edit/write tools." : "The harness creates the worktree automatically. Dedicated edit/write tools are restricted to it. Shell remains cooperative; no OS sandbox."}</p>
          <label className="vr-field">Task ID<input className="vr-input" value={taskId} onChange={e => setTaskId(e.target.value)} placeholder="unique-task-id" required /></label>
          {mode !== "audit" && <>
            <label className="vr-field">Base ref<input className="vr-input" value={baseRef} onChange={e => setBaseRef(e.target.value)} required /></label>
            <label className="vr-field">Write scope (relative paths)<input className="vr-input" value={scopeInput} onChange={e => setScopeInput(e.target.value)} required /></label>
            <label className="vr-field">Forbidden paths<input className="vr-input" value={forbidden} onChange={e => setForbidden(e.target.value)} /></label>
          </>}
          {mode === "tested" && <>
            <label className="vr-field">Acceptance requirements<textarea className="vr-textarea" value={acceptance} onChange={e => setAcceptance(e.target.value)} required /></label>
            <label className="vr-field">Required check entries (JSON)<textarea className="vr-textarea" value={checkJson} onChange={e => setCheckJson(e.target.value)} required /></label>
            <p className="vr-empty-state">Supported combinations: JavaScript with node or vitest; TypeScript with vitest; Python with pytest or unittest; Rust with cargo. Each entry requires id, language, adapter, project_dir, targets. protected_paths freezes baseline artifacts. Cargo targets use lib or test:name. No arbitrary commands.</p>
          </>}
          {mode === "formal" && <>
            <label className="vr-field">Main-owned formal contract (JSON)<textarea className="vr-textarea" value={contractJson} onChange={e => setContractJson(e.target.value)} required /></label>
            <p className="vr-empty-state">Contract has identity and checks. Each check declares id, adapter (kani, lean, verus, tlc), project_dir, targets, obligations (name/statement), artifacts (path/content), scope (code/model/correspondence), assumptions, bounds, and allowed_axioms. Formal review and merge approval remain separate.</p>
          </>}
          {mode === "unchecked" && <>
            <p className="vr-form-error" role="alert">Unchecked is discouraged. Stop and use a checked mode unless supported checks genuinely cannot apply. Completion carries no verification claim.</p>
            <label className="vr-field">Exception reason<textarea className="vr-textarea" value={exceptionReason} onChange={e => setExceptionReason(e.target.value)} required /></label>
          </>}
          <div className="vr-field-grid">
            <label className="vr-field">Timeout seconds<input type="number" min="1" className="vr-input" value={timeoutSecs} onChange={e => setTimeoutSecs(Number(e.target.value))} /></label>
            <label className="vr-field">Tool call limit<input type="number" min="1" className="vr-input" value={maxToolCalls} onChange={e => setMaxToolCalls(Number(e.target.value))} /></label>
          </div>

          <label className="vr-field">
            Goal
            <textarea
              className="vr-textarea"
              value={goal}
              onChange={(e) => setGoal(e.target.value)}
              placeholder={
                mode === "audit"
                  ? "Inspect code and report findings..."
                  : "Implement the change and submit the required evidence..."
              }
            />
          </label>

          {formError !== null && (
            <p className="vr-form-error" role="alert">
              <AlertIcon size={14} />
              <span>{formError}</span>
            </p>
          )}

          <button
            type="submit"
            disabled={spawning}
            className="vr-btn vr-btn--primary vr-btn--full"
          >
            {spawning ? (
              <>
                <RefreshIcon size={14} />
                Spawning…
              </>
            ) : mode === "audit" ? (
              "Run Audit"
            ) : (
              "Delegate in Automatic Worktree"
            )}
          </button>
        </form>
      )}

      {tasks.length === 0 ? (
        <div className="vr-empty-state">
          No subagents yet. Choose audit, tested, formal, or discouraged unchecked delegation.
        </div>
      ) : (
        <>
          {activeTasks.length > 0 && (
            <>
              <div className="vr-section-label">
                <span>Active</span>
                <span className="tabular-nums">{activeTasks.length}</span>
              </div>
              <div className="vr-task-list">
                {activeTasks.map(renderTaskCard)}
              </div>
            </>
          )}

          {completedTasks.length > 0 && (
            <>
              <div className="vr-section-label">
                <span>Completed</span>
                <span className="tabular-nums">{completedTasks.length}</span>
              </div>
              <div className="vr-task-list">
                {completedTasks.map(renderTaskCard)}
              </div>
            </>
          )}
        </>
      )}
    </aside>
  );
}
