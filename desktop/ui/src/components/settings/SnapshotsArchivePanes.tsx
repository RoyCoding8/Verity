import { useMemo, useState } from "react";
import type { PiProject, PiSessionSummary } from "../../api/tauri";
import {
  ArchiveIcon,
  ChevronRightIcon,
  GitBranchIcon,
  GitForkIcon,
  MinimizeArrowsIcon,
  RevertArrowIcon,
  TrashIcon,
  UnarchiveIcon,
} from "../Icons";

export interface SnapshotsPaneProps {
  readonly canRedoRevert: boolean;
  readonly lastRevertedFiles: readonly string[];
  readonly isCompacting: boolean;
  readonly onRedoRevert?: () => void;
  readonly onOpenHistoryTree?: () => void;
  readonly onOpenFork?: () => void;
  readonly onCompactContext?: () => void;
  readonly onClose: () => void;
}

export function SnapshotsPane({
  canRedoRevert,
  lastRevertedFiles,
  isCompacting,
  onRedoRevert,
  onOpenHistoryTree,
  onOpenFork,
  onCompactContext,
  onClose,
}: SnapshotsPaneProps) {
  return (
    <div className="sm-pane-stack">
      <p className="sm-pane-lead">
        Inspect session checkpoints, branch from an earlier turn, or redo your most recent file revert.
      </p>

      <section className="sm-section">
        <h3 className="sm-section-label">Workspace Checkpoints</h3>
        <div className="sm-quick-actions">
          <button
            type="button"
            className="sm-action-card"
            disabled={!onOpenHistoryTree}
            onClick={() => {
              onClose();
              onOpenHistoryTree?.();
            }}
          >
            <span className="sm-action-card-main">
              <span className="sm-action-icon" aria-hidden="true"><GitBranchIcon size={15} /></span>
              <span className="sm-action-text">
                <span className="sm-action-title">History Tree</span>
                <span className="sm-action-sub">Inspect session branches and fork from any user checkpoint</span>
              </span>
            </span>
            <ChevronRightIcon size={14} className="sm-action-chevron" />
          </button>

          <button
            type="button"
            className="sm-action-card"
            disabled={!onOpenFork}
            onClick={() => {
              onClose();
              onOpenFork?.();
            }}
          >
            <span className="sm-action-card-main">
              <span className="sm-action-icon" aria-hidden="true"><GitForkIcon size={15} /></span>
              <span className="sm-action-text">
                <span className="sm-action-title">Fork from Checkpoint</span>
                <span className="sm-action-sub">Start a parallel session from a prior turn</span>
              </span>
            </span>
            <ChevronRightIcon size={14} className="sm-action-chevron" />
          </button>

          <button
            type="button"
            className="sm-action-card"
            disabled={!onCompactContext || isCompacting}
            onClick={() => onCompactContext?.()}
          >
            <span className="sm-action-card-main">
              <span className="sm-action-icon" aria-hidden="true"><MinimizeArrowsIcon size={15} /></span>
              <span className="sm-action-text">
                <span className="sm-action-title">
                  {isCompacting ? "Compacting Context..." : "Compact Context Snapshot"}
                </span>
                <span className="sm-action-sub">Summarize older turns to free context headroom</span>
              </span>
            </span>
            <ChevronRightIcon size={14} className="sm-action-chevron" />
          </button>
        </div>
      </section>

      <section className="sm-section">
        <h3 className="sm-section-label">Revert Status</h3>
        <div className="sm-setting-list">
          <div className="sm-setting-row">
            <div className="sm-setting-copy">
              <span className="sm-setting-title">Redo last revert</span>
              <span className="sm-setting-desc">
                {canRedoRevert
                  ? lastRevertedFiles.length > 0
                    ? `Restore ${lastRevertedFiles.length} reverted file(s) from the last checkpoint.`
                    : "Restore the turn state from your last revert."
                  : "No pending revert to redo in this session."}
              </span>
            </div>
            <button
              type="button"
              className="md3-btn-tonal"
              disabled={!canRedoRevert || !onRedoRevert}
              onClick={() => onRedoRevert?.()}
            >
              <RevertArrowIcon size={14} />
              Redo revert
            </button>
          </div>
          {lastRevertedFiles.length > 0 && (
            <div className="sm-snapshot-files">
              {lastRevertedFiles.map((filePath) => (
                <code key={filePath} className="vo-entry-id">{filePath}</code>
              ))}
            </div>
          )}
        </div>
      </section>
    </div>
  );
}

export interface ArchivePaneProps {
  readonly sessions: readonly PiSessionSummary[];
  readonly projects: readonly PiProject[];
  readonly onArchiveSession?: (sessionId: string, archived: boolean) => void;
  readonly onDeleteSession?: (sessionId: string) => void;
}

export function ArchivePane({
  sessions,
  projects,
  onArchiveSession,
  onDeleteSession,
}: ArchivePaneProps) {
  const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);

  const archivedSessions = useMemo(
    () => sessions.filter((s) => Boolean(s.archived)),
    [sessions]
  );

  const projectNameById = useMemo(() => {
    const map = new Map<string, string>();
    for (const p of projects) {
      map.set(p.id, p.name);
    }
    return map;
  }, [projects]);

  return (
    <div className="sm-pane-stack">
      <p className="sm-pane-lead">
        Archived chats stay out of your sidebar until you restore or permanently delete them.
      </p>

      {archivedSessions.length === 0 ? (
        <div className="vo-empty-state">
          <span className="vo-empty-state-icon" aria-hidden="true">
            <ArchiveIcon size={18} />
          </span>
          <p className="vo-empty-state-title">No archived chats</p>
          <p className="vo-empty-state-desc">
            Archive a conversation from the sidebar to keep your active list focused.
          </p>
        </div>
      ) : (
        <div className="sm-archive-list">
          {archivedSessions.map((session) => {
            const projectName = session.projectId ? projectNameById.get(session.projectId) : null;
            const isConfirming = confirmDeleteId === session.id;
            return (
              <div key={session.id} className="sm-archive-row">
                <div className="sm-archive-meta">
                  <span className="sm-archive-name">{session.name || "Untitled chat"}</span>
                  {projectName && <span className="sm-archive-project">{projectName}</span>}
                </div>
                <div className="sm-archive-actions">
                  {isConfirming ? (
                    <>
                      <button
                        type="button"
                        className="md3-btn-danger"
                        onClick={() => {
                          setConfirmDeleteId(null);
                          onDeleteSession?.(session.id);
                        }}
                      >
                        <TrashIcon size={14} />
                        Confirm delete
                      </button>
                      <button
                        type="button"
                        className="md3-btn-text"
                        onClick={() => setConfirmDeleteId(null)}
                      >
                        Cancel
                      </button>
                    </>
                  ) : (
                    <>
                      <button
                        type="button"
                        className="md3-btn-tonal"
                        disabled={!onArchiveSession}
                        onClick={() => onArchiveSession?.(session.id, false)}
                      >
                        <UnarchiveIcon size={14} />
                        Restore
                      </button>
                      <button
                        type="button"
                        className="md3-btn-danger"
                        disabled={!onDeleteSession}
                        onClick={() => setConfirmDeleteId(session.id)}
                      >
                        <TrashIcon size={14} />
                        Delete
                      </button>
                    </>
                  )}
                </div>
              </div>
            );
          })}
        </div>
      )}
    </div>
  );
}
