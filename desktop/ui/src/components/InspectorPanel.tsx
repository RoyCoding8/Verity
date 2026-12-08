import { useEffect, useMemo, useState } from "react";
import {
  EMPTY_GIT_REPO_STATUS,
  tauriApi,
  type GitRepoStatus,
  type PiSessionStats,
} from "../api/tauri";
import { resolveContextUsage } from "../types/pi";
import type { WorkspaceTab } from "../state/piStore";
import { useVisibleElapsedSeconds } from "../hooks/useVisibleTimer";
import { formatDurationSecs, type SubagentStatus, type SubagentTaskItem } from "../types/verity";
import {
  ChevronRightIcon,
  CopyIcon,
  FolderIcon,
  GitBranchIcon,
  GitMergeIcon,
  MinimizeArrowsIcon,
  RefreshIcon,
  ShieldCheckIcon,
  TerminalIcon,
} from "./Icons";
import "./InspectorPanel.css";

export interface InspectorPanelProps {
  readonly activeTitle: string;
  readonly projectName: string;
  readonly projectPath: string | null;
  readonly stats: PiSessionStats | null;
  readonly isCompacting: boolean;
  readonly onCompactContext: () => void;
  readonly onOpenInFileExplorer: (path: string) => void;
  readonly subagents: readonly SubagentTaskItem[];
  readonly activeTab: WorkspaceTab | null;
  readonly parentTitle: string | null;
  readonly parentRunning: boolean;
  readonly onJumpToParent: () => void;
  readonly onOpenSubagentTab: (task: SubagentTaskItem) => void;
  readonly onOpenSpecReview: (taskId?: string) => void;
  readonly onOpenMergeQueue: () => void;
  readonly mergeQueueCount: number;
  readonly onToggleRunLog: () => void;
  readonly runLogOpen: boolean;
  readonly verificationOpen: boolean;
  readonly onToggleVerification: () => void;
  readonly pendingHandoffCount: number;
  readonly canCopyChat?: boolean;
  readonly onCopyChat?: () => void;
}

function formatCompactTokens(tokens: number | null | undefined): string {
  if (typeof tokens !== "number" || !Number.isFinite(tokens) || tokens < 0) return "—";
  if (tokens >= 1_000_000) return `${(tokens / 1_000_000).toFixed(1)}M`;
  if (tokens >= 1_000) return `${Math.round(tokens / 1_000)}k`;
  return String(Math.round(tokens));
}

function computeContextSummary(stats: PiSessionStats | null): {
  percent: number | null;
  used: number | null;
  limit: number | null;
} {
  const usage = resolveContextUsage(stats);
  return { percent: usage.percent, used: usage.tokens, limit: usage.contextWindow };
}

function lineageStatusLabel(status: SubagentStatus): string {
  switch (status) {
    case "running":
      return "Running";
    case "awaiting_spec_review":
      return "Review";
    case "approved_for_merge":
      return "Approved";
    case "merged":
      return "Merged";
    case "completed":
    case "completed_readonly":
      return "Done";
    case "rejected":
      return "Rejected";
    case "failed":
      return "Failed";
    case "timed_out":
      return "Timed out";
    default: {
      const _exhaustive: never = status;
      return _exhaustive;
    }
  }
}

function RunningLineageRow({
  task,
  onOpenSubagentTab,
}: {
  readonly task: SubagentTaskItem;
  readonly onOpenSubagentTab: (task: SubagentTaskItem) => void;
}) {
  const elapsedSecs = useVisibleElapsedSeconds(
    task.status === "running",
    task.budget?.wallClockSecsUsed ?? 0
  );
  return (
    <button
      type="button"
      className="ip-lineage-agent-row ip-lineage-agent-row--running"
      onClick={() => onOpenSubagentTab(task)}
    >
      <span className="ip-lineage-dot ip-lineage-dot--running" aria-hidden="true" />
      <span className="ip-lineage-agent-title">{task.goal.trim() || task.taskId}</span>
      <span className="ip-lineage-timer tabular-nums" aria-label={`Running for ${formatDurationSecs(elapsedSecs)}`}>
        {formatDurationSecs(elapsedSecs)}
      </span>
    </button>
  );
}

export function InspectorPanel({
  activeTitle,
  projectName,
  projectPath,
  stats,
  isCompacting,
  onCompactContext,
  onOpenInFileExplorer,
  subagents,
  activeTab,
  parentTitle,
  parentRunning,
  onJumpToParent,
  onOpenSubagentTab,
  onOpenSpecReview,
  onOpenMergeQueue,
  mergeQueueCount,
  onToggleRunLog,
  runLogOpen,
  verificationOpen,
  onToggleVerification,
  pendingHandoffCount,
  canCopyChat = false,
  onCopyChat,
}: InspectorPanelProps) {
  const [gitStatus, setGitStatus] = useState<GitRepoStatus>(EMPTY_GIT_REPO_STATUS);
  const [gitBusy, setGitBusy] = useState(false);

  const runningAgents = useMemo(
    () => subagents.filter((t) => t.status === "running"),
    [subagents]
  );
  const previousAgents = useMemo(
    () => subagents.filter((t) => t.status !== "running"),
    [subagents]
  );

  const [lineageExpanded, setLineageExpanded] = useState(
    () => previousAgents.length > 0 || runningAgents.length > 0
  );

  useEffect(() => {
    if (runningAgents.length > 0 || previousAgents.length > 0) {
      setLineageExpanded(true);
    }
  }, [runningAgents.length, previousAgents.length]);

  useEffect(() => {
    let cancelled = false;
    if (!projectPath) {
      setGitStatus(EMPTY_GIT_REPO_STATUS);
      return;
    }
    setGitBusy(true);
    void tauriApi
      .gitRepoStatus(projectPath)
      .then((status) => {
        if (!cancelled) setGitStatus(status);
      })
      .catch(() => {
        if (!cancelled) setGitStatus(EMPTY_GIT_REPO_STATUS);
      })
      .finally(() => {
        if (!cancelled) setGitBusy(false);
      });
    return () => {
      cancelled = true;
    };
  }, [projectPath]);

  async function handleRefreshGit() {
    if (!projectPath || gitBusy) return;
    setGitBusy(true);
    try {
      setGitStatus(await tauriApi.gitRepoStatus(projectPath));
    } catch {
    } finally {
      setGitBusy(false);
    }
  }

  async function handleInitGit() {
    if (!projectPath || gitBusy) return;
    setGitBusy(true);
    try {
      setGitStatus(await tauriApi.gitInitRepo(projectPath));
    } finally {
      setGitBusy(false);
    }
  }

  const context = computeContextSummary(stats);
  const contextLabel =
    context.percent !== null
      ? `${context.percent.toFixed(1)}%${
          context.used !== null && context.limit !== null
            ? ` · ${formatCompactTokens(context.used)}/${formatCompactTokens(context.limit)}`
            : ""
        }`
      : "—";
  const progressTone =
    context.percent !== null && context.percent >= 90
      ? "ip-progress-fill--danger"
      : context.percent !== null && context.percent >= 75
        ? "ip-progress-fill--warning"
        : "";

  return (
    <section className="ip-card" aria-label="Workspace inspector">
      <div className="ip-section ip-header-section">
        <div className="ip-active-title" title={activeTitle}>
          {activeTitle}
        </div>
        <div className="ip-project-row" title={projectPath ?? projectName}>
          <FolderIcon size={15} className="ip-project-icon" />
          <span className="ip-project-name">{projectName}</span>
        </div>
        <button
          type="button"
          className="ip-action-row-btn"
          disabled={!projectPath}
          onClick={() => {
            if (projectPath) onOpenInFileExplorer(projectPath);
          }}
        >
          <FolderIcon size={14} className="ip-explorer-icon" />
          <span>Open in File Explorer</span>
        </button>
      </div>

      <div className="ip-section">
        {gitStatus.isGitRepo ? (
          <div className="ip-git-status">
            <div className="ip-git-top">
              <span className="ip-git-branch">
                <GitBranchIcon size={14} />
                <span>
                  {gitStatus.branch ?? (gitStatus.detached ? "HEAD (detached)" : "HEAD")}
                </span>
              </span>
              <button
                type="button"
                className="ip-icon-btn"
                disabled={gitBusy}
                aria-label="Refresh Git status"
                title="Refresh Git status"
                onClick={() => void handleRefreshGit()}
              >
                <RefreshIcon size={13} />
              </button>
            </div>
            <div className="ip-git-counts">
              <span className="ip-git-chip">{gitStatus.dirtyCount} dirty</span>
              <span className="ip-git-chip">{gitStatus.stagedCount} staged</span>
              <span className="ip-git-chip">{gitStatus.untrackedCount} untracked</span>
              {(gitStatus.ahead > 0 || gitStatus.behind > 0) && (
                <span className="ip-git-chip">
                  ↑{gitStatus.ahead} ↓{gitStatus.behind}
                </span>
              )}
            </div>
          </div>
        ) : (
          <button
            type="button"
            className="ip-action-row-btn"
            disabled={!projectPath || gitBusy}
            onClick={() => void handleInitGit()}
          >
            <GitBranchIcon size={14} />
            <span>{gitBusy ? "Initializing Git..." : "Initialize Git"}</span>
          </button>
        )}
      </div>

      <div className="ip-section ip-context-section">
        <div className="ip-context-header">
          <span className="ip-section-title">Context Window</span>
          <span className="ip-context-value">{contextLabel}</span>
        </div>
        <div
          className="ip-progress-track"
          role="progressbar"
          aria-label="Context window usage"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={context.percent !== null ? Math.round(context.percent) : 0}
        >
          <div
            className={`ip-progress-fill ${progressTone}`}
            style={{ width: `${context.percent ?? 0}%` }}
          />
        </div>
        <p className="ip-context-note">
          {context.limit !== null
            ? `Limit reported by the provider for this model: ${formatCompactTokens(context.limit)}. `
            : ""}
          Context compacts automatically when needed.
        </p>
        <button
          type="button"
          className="ip-compact-btn"
          disabled={isCompacting}
          onClick={onCompactContext}
        >
          <MinimizeArrowsIcon size={13} />
          <span>{isCompacting ? "Compacting..." : "Compact context"}</span>
        </button>
      </div>

      <div className="ip-section ip-lineage-section">
        <div className="ip-lineage-header">
          <span className="ip-section-title">Lineage</span>
        </div>

        {activeTab?.kind === "subagent" && parentTitle && (
          <button
            type="button"
            className="ip-lineage-parent-row"
            onClick={onJumpToParent}
            title={`Jump to parent chat: ${parentTitle}`}
          >
            <span className="ip-lineage-parent-left">
              <span className="ip-lineage-parent-arrow" aria-hidden="true">↑</span>
              <span className="ip-lineage-parent-title">{parentTitle}</span>
            </span>
            <span className="ip-lineage-status">
              {parentRunning ? "Running" : "Done"}
            </span>
          </button>
        )}

        {runningAgents.length > 0 && (
          <div className="ip-lineage-group">
            <div className="ip-lineage-group-label">Running ({runningAgents.length})</div>
            {runningAgents.map((task) => (
              <RunningLineageRow
                key={task.taskId}
                task={task}
                onOpenSubagentTab={onOpenSubagentTab}
              />
            ))}
          </div>
        )}

        <button
          type="button"
          className="ip-lineage-collapse-btn"
          aria-expanded={lineageExpanded}
          onClick={() => setLineageExpanded((prev) => !prev)}
        >
          <span className="ip-lineage-collapse-label">
            Previous agents ({previousAgents.length})
          </span>
          <span className="ip-lineage-rule" aria-hidden="true" />
          <ChevronRightIcon
            size={13}
            className={`ip-lineage-chevron${lineageExpanded ? " expanded" : ""}`}
          />
        </button>

        {lineageExpanded && (
          <div className="ip-lineage-list">
            {previousAgents.length === 0 ? (
              <div className="ip-lineage-empty">No previous agents yet.</div>
            ) : (
              previousAgents.map((task) => (
                <button
                  key={task.taskId}
                  type="button"
                  className="ip-lineage-agent-row"
                  onClick={() => onOpenSubagentTab(task)}
                >
                  <span
                    className={`ip-lineage-dot ip-lineage-dot--${
                      task.status === "failed" || task.status === "timed_out" || task.status === "rejected"
                        ? "danger"
                        : task.status === "awaiting_spec_review"
                          ? "warning"
                          : "success"
                    }`}
                    aria-hidden="true"
                  />
                  <span className="ip-lineage-agent-title">{task.goal.trim() || task.taskId}</span>
                  <span className="ip-lineage-status">{lineageStatusLabel(task.status)}</span>
                </button>
              ))
            )}
          </div>
        )}
      </div>

      <div className="ip-section">
        <span className="ip-section-title">Workspace Actions</span>
        <div className="ip-verity-tools">
          <button
            type="button"
            className="ip-tool-pill"
            disabled={!canCopyChat || !onCopyChat}
            onClick={() => onCopyChat?.()}
            title="Copy full chat as Markdown"
          >
            <CopyIcon size={13} />
            <span>Copy chat</span>
          </button>
          <button
            type="button"
            className="ip-tool-pill"
            onClick={onOpenMergeQueue}
            title="Open merge queue"
          >
            <GitMergeIcon size={13} />
            <span>Merge Queue</span>
            {mergeQueueCount > 0 && (
              <span className="ip-pill-badge">{mergeQueueCount}</span>
            )}
          </button>
          <button
            type="button"
            className={`ip-tool-pill${runLogOpen ? " is-active" : ""}`}
            aria-pressed={runLogOpen}
            aria-label={runLogOpen ? "Hide run log" : "Show run log"}
            onClick={onToggleRunLog}
            title={runLogOpen ? "Hide run log" : "Show run log"}
          >
            <TerminalIcon size={13} />
            <span>Run Log</span>
          </button>
          <button
            type="button"
            className={`ip-tool-pill${verificationOpen ? " is-active" : ""}`}
            aria-pressed={verificationOpen}
            onClick={() => {
              if (!verificationOpen) {
                onOpenSpecReview(activeTab?.kind === "subagent" ? activeTab.taskId : undefined);
              } else {
                onToggleVerification();
              }
            }}
            title={verificationOpen ? "Hide verification panel" : "Show verification panel"}
          >
            <ShieldCheckIcon size={13} />
            <span>Verification</span>
            {pendingHandoffCount > 0 ? (
              <span className="ip-pill-badge">{pendingHandoffCount}</span>
            ) : (
              subagents.length > 0 && <span className="ip-pill-dot" aria-hidden="true" />
            )}
          </button>
        </div>
      </div>
    </section>
  );
}
