import { useCallback, useEffect, useMemo, useState } from "react";
import { tauriApi, type PiToolCallState, type ThinkingDisplayMode } from "../api/tauri";
import type { SubagentTaskItem, SubagentTranscriptView } from "../types/verity";
import {
  StructuredContent,
  ThinkingRow,
  ToolCallRow,
  WorkedSection,
} from "./ChatTranscript";
import { CpuIcon, ShieldCheckIcon } from "./Icons";
import "./SubagentTabView.css";

export interface SubagentTabViewProps {
  readonly taskId: string;
  readonly title: string;
  readonly parentTitle: string;
  readonly repoPath: string | null;
  readonly task: SubagentTaskItem | null;
  readonly thinkingDisplayMode: ThinkingDisplayMode;
  readonly thinkingExpandedOverrides: Readonly<Record<string, boolean>>;
  readonly onToggleThinkingExpanded: (messageId: string) => void;
  readonly onJumpToParent: () => void;
  readonly onOpenSpecReview: (taskId: string) => void;
  readonly onExternalLinkError?: (message: string, tone: "error") => void;
}

export function SubagentTabView({
  taskId,
  title,
  parentTitle,
  repoPath,
  task,
  thinkingDisplayMode,
  thinkingExpandedOverrides,
  onToggleThinkingExpanded,
  onJumpToParent,
  onOpenSpecReview,
  onExternalLinkError,
}: SubagentTabViewProps) {
  const [transcript, setTranscript] = useState<SubagentTranscriptView | null>(null);
  const [loading, setLoading] = useState(false);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [linkError, setLinkError] = useState<string | null>(null);

  const handleLinkError = useCallback(
    (message: string, tone: "error") => {
      setLinkError(message);
      onExternalLinkError?.(message, tone);
    },
    [onExternalLinkError]
  );

  const effectiveRepoPath = task?.repoPath ?? repoPath;
  const taskStatus = task?.status ?? null;
  const taskSummary = task?.result?.summary ?? null;

  useEffect(() => {
    let cancelled = false;
    setTranscript(null);
    setLoadError(null);
    setLinkError(null);
    if (!effectiveRepoPath) {
      setLoading(false);
      return;
    }
    setLoading(true);
    void tauriApi
      .readSubagentTranscript(effectiveRepoPath, taskId)
      .then((view) => {
        if (!cancelled) {
          setTranscript(view);
          setLoading(false);
        }
      })
      .catch((err: unknown) => {
        if (!cancelled) {
          setTranscript(null);
          setLoadError(err instanceof Error ? err.message : String(err));
          setLoading(false);
        }
      });
    return () => {
      cancelled = true;
    };
  }, [effectiveRepoPath, taskId, taskStatus, taskSummary]);

  const effectivePrompt =
    transcript?.prompt?.trim() ||
    task?.goal?.trim() ||
    `Delegated task ${title}`;
  const effectiveDurationMs =
    transcript?.durationMs ??
    (task?.budget ? Math.round(task.budget.wallClockSecsUsed * 1000) : null);
  const entries = transcript?.entries ?? [];
  const evidence =
    transcript && transcript.evidence.length > 0
      ? transcript.evidence
      : (task?.result?.evidence ?? []);
  const fallbackSummary =
    transcript?.summary?.trim() ||
    task?.result?.summary?.trim() ||
    task?.handoff?.verdict.reason?.trim() ||
    null;

  const { finalEntryIdx, finalAnswer, lastTimestamp, hasWorkSteps } = useMemo(() => {
    let idx = -1;
    for (let i = entries.length - 1; i >= 0; i -= 1) {
      const entry = entries[i];
      if (entry.role === "assistant" && entry.content.trim().length > 0) {
        idx = i;
        break;
      }
    }
    const answer = idx >= 0 ? entries[idx].content : (fallbackSummary ?? "");
    let ts: string | undefined;
    for (let i = entries.length - 1; i >= 0; i -= 1) {
      if (entries[i].timestamp) {
        ts = entries[i].timestamp;
        break;
      }
    }
    const workExists = entries.some(
      (entry, i) =>
        Boolean(entry.thinking?.trim()) ||
        entry.role === "tool" ||
        (i !== idx && entry.content.trim().length > 0)
    );
    return {
      finalEntryIdx: idx,
      finalAnswer: answer,
      lastTimestamp: ts,
      hasWorkSteps: workExists,
    };
  }, [entries, fallbackSummary]);

  const turnId = `subagent:${taskId}:work`;

  return (
    <div className="stv-shell">
      <div className="stv-scroll" role="log" aria-label={`Subagent transcript for ${title}`}>
        <div className="stv-inner">
          <div className="stv-parent-divider">
            <span className="stv-divider-line" aria-hidden="true" />
            <button
              type="button"
              className="stv-parent-pill"
              onClick={onJumpToParent}
              title={`Return to parent chat: ${parentTitle}`}
            >
              <CpuIcon size={13} />
              <span>Subagent of</span>
              <span className="stv-parent-sep" aria-hidden="true">·</span>
              <span className="stv-parent-name">{parentTitle}</span>
            </button>
            <span className="stv-divider-line" aria-hidden="true" />
          </div>

          <div className="stv-prompt-block">
            <span className="stv-sent-label">Sent by another agent</span>
            <div className="stv-prompt-bubble">{effectivePrompt}</div>
          </div>

          {linkError && (
            <div className="md3-error-banner" role="alert">
              <span>{linkError}</span>
              <button
                type="button"
                className="md3-btn-text"
                onClick={() => setLinkError(null)}
              >
                Dismiss
              </button>
            </div>
          )}

          {loading ? (
            <div className="stv-loading" role="status">
              Loading subagent transcript...
            </div>
          ) : (
            <>
              {(hasWorkSteps || effectiveDurationMs !== null) && (
                <WorkedSection
                  turnId={turnId}
                  durationMs={effectiveDurationMs}
                  timestamp={lastTimestamp}
                  thinkingDisplayMode={thinkingDisplayMode}
                  thinkingExpandedOverrides={thinkingExpandedOverrides}
                  onToggleThinkingExpanded={onToggleThinkingExpanded}
                >
                  {hasWorkSteps ? (
                    <div className="pi-work-items">
                      {entries.map((entry, idx) => {
                        const hasThinking = Boolean(entry.thinking && entry.thinking.trim().length > 0);
                        const isIntermediateProse =
                          idx !== finalEntryIdx &&
                          entry.role !== "tool" &&
                          entry.content.trim().length > 0;
                        const isToolError =
                          entry.toolStatus === "error" ||
                          entry.isError === true ||
                          (typeof entry.exitCode === "number" && entry.exitCode !== 0);
                        const toolState: PiToolCallState | null =
                          entry.role === "tool"
                            ? {
                                id: entry.id,
                                name: entry.toolName ?? "tool",
                                status: isToolError ? "error" : (entry.toolStatus ?? "done"),
                                ...(entry.command ? { command: entry.command } : {}),
                                ...(entry.argsSummary ? { argsSummary: entry.argsSummary } : {}),
                                ...(entry.exitCode !== undefined ? { exitCode: entry.exitCode } : {}),
                                detail:
                                  entry.argsSummary ||
                                  entry.content.trim().split(/\r?\n/)[0]?.slice(0, 120) ||
                                  undefined,
                                partialOutput: entry.content || undefined,
                              }
                            : null;

                        return (
                          <div key={entry.id} className="pi-work-step-group">
                            {hasThinking && (
                              <ThinkingRow
                                thinking={entry.thinking ?? ""}
                                defaultExpanded={thinkingDisplayMode === "verbose"}
                                workspacePath={effectiveRepoPath}
                                onExternalLinkError={handleLinkError}
                              />
                            )}
                            {toolState && <ToolCallRow tool={toolState} />}
                            {isIntermediateProse && (
                              <div className="pi-intermediate-prose">
                                <StructuredContent
                                  content={entry.content}
                                  workspacePath={effectiveRepoPath}
                                  onExternalLinkError={handleLinkError}
                                />
                              </div>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  ) : (
                    <div className="stv-empty-trace">
                      {loadError
                        ? `Transcript unavailable (${loadError}). Showing recorded summary.`
                        : "No detailed reasoning trace recorded for this subagent run."}
                    </div>
                  )}
                </WorkedSection>
              )}

              {finalAnswer.trim().length > 0 && (
                <div className="stv-entry-body">
                  <StructuredContent
                    content={finalAnswer}
                    workspacePath={effectiveRepoPath}
                    onExternalLinkError={handleLinkError}
                  />
                </div>
              )}

              {evidence.length > 0 && (
                <section className="stv-evidence-card" aria-label="Verification evidence">
                  <h3 className="stv-evidence-title">Evidence</h3>
                  <ul className="stv-evidence-list">
                    {evidence.map((item, idx) => (
                      <li key={idx}>{item}</li>
                    ))}
                  </ul>
                </section>
              )}

              <div className="stv-footer-actions">
                <button
                  type="button"
                  className="md3-btn-tonal"
                  onClick={() => onOpenSpecReview(taskId)}
                >
                  <ShieldCheckIcon size={15} />
                  <span>Open Spec Review</span>
                </button>
              </div>
            </>
          )}
        </div>
      </div>
    </div>
  );
}
