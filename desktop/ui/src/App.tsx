import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import "./md3-tokens.css";
import "./components/AppShell.css";
import {
  isTauriRuntime,
  tauriApi,
  type ExtensionUiAnswer,
  type PendingAttachment,
} from "./api/tauri";
import { ChatTranscript, STARTER_SUGGESTIONS } from "./components/ChatTranscript";
import { Composer } from "./components/Composer";
import { DelegationReview } from "./components/DelegationReview";
import { ExtensionToastLayer } from "./components/ExtensionToastLayer";
import { ExtensionUiLayer } from "./components/ExtensionUiLayer";
import { ForkModal } from "./components/ForkModal";
import { HistoryTreeModal } from "./components/HistoryTreeModal";
import {
  AlertIcon,
  CloseIcon,
  CpuIcon,
  MessageIcon,
  PanelRightIcon,
  PlusIcon,
} from "./components/Icons";
import { InspectorPanel } from "./components/InspectorPanel";
import { MergeQueueModal } from "./components/MergeQueueModal";
import { RunLogDrawer } from "./components/RunLogDrawer";
import { SettingsModal, type SettingsSectionId } from "./components/settings/SettingsModal";
import { Sidebar } from "./components/Sidebar";
import { SpecReviewDrawer } from "./components/SpecReviewDrawer";
import { SubagentRail } from "./components/SubagentRail";
import { SubagentTabView } from "./components/SubagentTabView";
import { delegationIdentityKey, findDelegationBySelection, useDelegationWorkspace } from "./hooks/useDelegationWorkspace";
import {
  mainTabId,
  persistProjectTabIds,
  usePiWorkspace,
  workspaceTabId,
} from "./state/piStore";
import type { SubagentTaskItem } from "./types/verity";

function extractInterruptedRestoreProjectDir(
  errorText: string | null,
  fallbackProjectPath: string | null
): string | null {
  if (!errorText || !/interrupted restore/i.test(errorText)) return null;
  const quoted = /Could not recover interrupted restore in '([^']+)'/i.exec(errorText);
  if (quoted && quoted[1].trim().length > 0) return quoted[1].trim();
  return fallbackProjectPath && fallbackProjectPath.trim().length > 0 ? fallbackProjectPath.trim() : null;
}

export function App() {
  const workspace = usePiWorkspace();
  return <ProjectShell key={workspace.state.activeProjectId} workspace={workspace} />;
}

function ProjectShell({ workspace }: { workspace: ReturnType<typeof usePiWorkspace> }) {
  const { state, activeSession, actions } = workspace;
  const desktopRuntime = isTauriRuntime();

  const [inspectorOpen, setInspectorOpen] = useState(
    () => typeof window === "undefined" || window.innerWidth >= 1100
  );
  const hadSubagentsRef = useRef(false);
  const [verityPanelOpen, setVerityPanelOpen] = useState(false);
  const [mergeQueueOpen, setMergeQueueOpen] = useState(false);
  const [runLogOpen, setRunLogOpen] = useState(false);
  const [pendingComposerInsert, setPendingComposerInsert] = useState<string | null>(
    null
  );
  const [dismissedStoreError, setDismissedStoreError] = useState<string | null>(
    null
  );
  const [confirmDiscardRestore, setConfirmDiscardRestore] = useState(false);
  const [discardingRestore, setDiscardingRestore] = useState(false);

  useEffect(() => {
    if (state.error === null) {
      setDismissedStoreError(null);
    }
    setConfirmDiscardRestore(false);
  }, [state.error]);

  useEffect(() => {
    if (inspectorOpen && state.connectionState === "connected" && state.sessionStats === null) {
      void actions.refreshSessionStats();
    }
  }, [inspectorOpen, state.connectionState, state.sessionStats, actions.refreshSessionStats]);

  const activeProject = useMemo(
    () => state.projects.find((p) => p.id === state.activeProjectId) ?? null,
    [state.projects, state.activeProjectId]
  );
  const activeProjectPath = activeProject?.path ?? null;

  const handleOpenMergeQueueOnApprove = useCallback(() => {
    setMergeQueueOpen(true);
  }, []);

  const delegation = useDelegationWorkspace({
    desktopRuntime,
    activeProjectPath,
    activeSessionId: state.activeSessionId,
    generation: state.generation,
    isStreaming: state.isStreaming,
    selectedModel: state.selectedModel,
    thinkingLevel: state.thinkingLevel,
    onSpecApproved: handleOpenMergeQueueOnApprove,
  });

  useEffect(() => {
    if (state.activeProjectId && state.openTabs.length > 0) {
      persistProjectTabIds(state.activeProjectId, state.openTabs);
    }
  }, [state.activeProjectId, state.openTabs]);

  const activeSessionSubagents = useMemo(
    () =>
      delegation.subagents.filter(
        (task) => task.parentSessionId === state.activeSessionId
      ),
    [delegation.subagents, state.activeSessionId]
  );

  useEffect(() => {
    const hasSubagents = delegation.subagents.length > 0;
    if (hasSubagents && !hadSubagentsRef.current) {
      setInspectorOpen(true);
    }
    hadSubagentsRef.current = hasSubagents;
  }, [delegation.subagents.length]);

  const activeTab = useMemo(
    () =>
      state.openTabs.find((tab) => workspaceTabId(tab) === state.activeTabId) ??
      state.openTabs[0] ??
      null,
    [state.openTabs, state.activeTabId]
  );

  const activeSubagentTask = useMemo(
    () =>
      activeTab?.kind === "subagent"
        ? findDelegationBySelection(delegation.subagents, delegationIdentityKey(activeTab.repoPath, activeTab.taskId))
        : null,
    [activeTab, delegation.subagents]
  );

  const activeParentTitle = useMemo(() => {
    if (activeTab?.kind !== "subagent") return null;
    const parentTab = state.openTabs.find(
      (t) => t.kind === "main" && t.sessionId === activeTab.parentSessionId
    );
    if (parentTab) return parentTab.title;
    const parentSession = state.sessions.find((s) => s.id === activeTab.parentSessionId);
    return parentSession?.name ?? activeSession?.name ?? "Main chat";
  }, [activeTab, state.openTabs, state.sessions, activeSession]);

  const handleOpenSubagentTab = useCallback(
    (task: SubagentTaskItem) => {
      delegation.setSelectedTaskId(delegationIdentityKey(task.repoPath, task.taskId));
      actions.openSubagentTab({
        taskId: task.taskId,
        parentSessionId: task.parentSessionId ?? state.activeSessionId,
        title: task.goal.trim() || task.taskId,
        status: task.status,
        repoPath: task.repoPath ?? activeProjectPath,
      });
    },
    [delegation.setSelectedTaskId, actions.openSubagentTab, state.activeSessionId, activeProjectPath]
  );

  const handleJumpToParent = useCallback(() => {
    if (activeTab?.kind === "subagent") {
      actions.selectTab(mainTabId(activeTab.parentSessionId));
    }
  }, [activeTab, actions.selectTab]);

  const handleOpenSpecReview = useCallback(
    (taskId?: string) => {
      if (taskId) delegation.setSelectedTaskId(taskId);
      setInspectorOpen(true);
      setVerityPanelOpen(true);
    },
    [delegation.setSelectedTaskId]
  );

  const handleOpenInFileExplorer = useCallback(
    (path: string) => {
      void tauriApi.openInFileExplorer(path).catch((err: unknown) => {
        actions.notify(
          `Failed to open File Explorer: ${err instanceof Error ? err.message : String(err)}`,
          "error"
        );
      });
    },
    [actions.notify]
  );

  const handleOpenSnackbarPath = useCallback(
    (path: string) => {
      void tauriApi.openLocalPath(path, activeProjectPath).catch((err: unknown) => {
        actions.notify(
          `Failed to open path: ${err instanceof Error ? err.message : String(err)}`,
          "error"
        );
      });
    },
    [actions.notify, activeProjectPath]
  );

  const extensionStatusEntries = useMemo(
    () => Object.entries(state.extensionStatus),
    [state.extensionStatus]
  );

  const effectiveEditorPrefill = pendingComposerInsert ?? state.editorPrefillText;
  const effectiveEditorPrefillAttachments =
    pendingComposerInsert !== null ? null : state.editorPrefillAttachments;

  const handleConsumeEditorPrefill = useCallback((): {
    readonly text: string | null;
    readonly attachments: readonly PendingAttachment[] | null;
  } => {
    if (pendingComposerInsert !== null) {
      const next = pendingComposerInsert;
      setPendingComposerInsert(null);
      return { text: next, attachments: null };
    }
    return actions.consumeEditorPrefill();
  }, [pendingComposerInsert, actions.consumeEditorPrefill]);

  const handleInsertCommand = useCallback(
    (commandText: string) => {
      setPendingComposerInsert(commandText);
      actions.closeSettingsModal();
    },
    [actions.closeSettingsModal]
  );

  const handleRespondExtensionDialog = useCallback(
    (id: string, ans: ExtensionUiAnswer) => actions.respondExtensionDialog(id, ans),
    [actions.respondExtensionDialog]
  );

  function handleToggleRunLog() {
    setRunLogOpen((open) => {
      const next = !open;
      if (next) void delegation.refreshRunLog();
      return next;
    });
  }

  const visibleError =
    delegation.shellError ??
    (state.error !== null && state.error !== dismissedStoreError
      ? state.error
      : null);

  const interruptedRestoreDir = useMemo(
    () => extractInterruptedRestoreProjectDir(visibleError, activeProjectPath),
    [visibleError, activeProjectPath]
  );

  async function handleConfirmDiscardRestore() {
    if (!interruptedRestoreDir || discardingRestore) return;
    setDiscardingRestore(true);
    try {
      const ok = await actions.discardInterruptedRestore(interruptedRestoreDir);
      if (ok) setConfirmDiscardRestore(false);
    } finally {
      setDiscardingRestore(false);
    }
  }

  function handleDismissError() {
    setConfirmDiscardRestore(false);
    if (delegation.shellError !== null) {
      delegation.setShellError(null);
    } else if (state.error !== null) {
      setDismissedStoreError(state.error);
    }
  }

  const hasMessages = state.messages.length > 0;
  const isHeroEmpty = !hasMessages && state.liveTools.length === 0 && !state.bashRunning;
  const rightRailOpen = inspectorOpen || verityPanelOpen || runLogOpen;
  const activeTabTitle =
    activeTab?.title ?? state.extensionTitle ?? activeSession?.name ?? "Verity";

  const composerElement = (variant: "hero" | "docked") => (
    state.connectionState === "disconnected" ? (
      <button type="button" onClick={actions.retryBootstrap}>Reconnect</button>
    ) : state.connectionState === "connecting" ? null : <Composer
      draft={state.draft}
      attachments={state.attachments}
      models={state.models}
      selectedModel={state.selectedModel}
      thinkingLevels={state.thinkingLevels}
      thinkingLevel={state.thinkingLevel}
      commands={state.commands}
      isStreaming={state.isStreaming}
      pendingQueue={state.pendingQueue}
      pendingQueueCount={state.pendingQueueCount}
      bashRunning={state.bashRunning}
      bashOutput={state.bashOutput}
      editorPrefillText={effectiveEditorPrefill}
      editorPrefillAttachments={effectiveEditorPrefillAttachments}
      extensionDialogActive={state.extensionDialogs.length > 0}
      variant={variant}
      onDraftChange={actions.setDraft}
      onConsumeEditorPrefill={handleConsumeEditorPrefill}
      onRecallUp={actions.recallUp}
      onRecallDown={actions.recallDown}
      onAddAttachment={actions.addAttachment}
      onRemoveAttachment={actions.removeAttachment}
      onSelectModel={(p, m) => void actions.selectModel(p, m)}
      onSelectThinkingLevel={(l) => void actions.selectThinkingLevel(l)}
      onSend={() => void actions.sendPrompt()}
      onSteer={() => void actions.steerPrompt()}
      onFollowUp={() => void actions.followUpPrompt()}
      onClearQueue={() => void actions.clearQueue()}
      onAbort={() => void actions.abortTurn()}
      onAbortBash={() => void actions.abortBash()}
    />
  );

  const handleDeleteSession = useCallback(
    async (sessionId: string) => {
      const activeProjectSessions = state.sessions.filter(
        (item) => item.projectId === state.activeProjectId && !item.archived
      );
      const isLastActiveChat =
        activeProjectSessions.length <= 1 &&
        activeProjectSessions.every((item) => item.id === sessionId);
      const deleted = await actions.deleteSession(sessionId);
      if (deleted) {
        delegation.handleSessionDeleted(sessionId, isLastActiveChat);
      }
    },
    [actions, delegation, state.activeProjectId, state.sessions]
  );

  return (
    <div
      className={
        rightRailOpen
          ? "verity-shell verity-shell--panel-open"
          : "verity-shell"
      }
    >
      <Sidebar
        projects={state.projects}
        activeProjectId={state.activeProjectId}
        sessions={state.sessions}
        activeSessionId={state.activeSessionId}
        theme={state.theme}
        isDesktop={desktopRuntime}
        subagents={delegation.subagents}
        activeTabId={state.activeTabId}
        onOpenSubagentTab={handleOpenSubagentTab}
        onSelectProject={(path) => void actions.selectProject(path)}
        onPickAndAddProject={() => void actions.pickAndAddProject()}
        onAddProject={(path) => void actions.addProject(path)}
        onRemoveProject={(path) => void actions.removeProject(path)}
        onSelectSession={(s) => {
          if (s.id === state.activeSessionId && activeTab?.kind === "subagent") {
            actions.selectTab(mainTabId(s.id));
          } else {
            void actions.switchSession(s);
          }
        }}
        onCreateSession={(projectPath) => void actions.createSession(projectPath)}
        onRenameSession={(id, name) => void actions.renameSession(id, name)}
        onArchiveSession={(id, archived) => void actions.archiveSession(id, archived)}
        onDeleteSession={(id) => void handleDeleteSession(id)}
        onOpenHistoryTree={() => void actions.openHistoryTree()}
        onOpenFork={() => void actions.openForkModal()}
        onCloneSession={() => void actions.cloneCurrentSession()}
        onExportHtml={() => void actions.exportSessionHtml()}
        onOpenProviders={() => void actions.openProvidersModal()}
        onToggleTheme={actions.toggleTheme}
        streamingSessionIds={state.streamingSessionIds}
        onSelectMainTab={(sessionId) => {
          const targetId = mainTabId(sessionId);
          if (state.openTabs.some((t) => workspaceTabId(t) === targetId)) {
            actions.selectTab(targetId);
          } else {
            const session = state.sessions.find((s) => s.id === sessionId);
            if (session) void actions.switchSession(session);
          }
        }}
      />

      <main className="verity-main">
        <header className="verity-topbar">
          <div className="verity-topbar-left">
            {state.openTabs.length > 0 ? (
              <div className="verity-tabbar" role="tablist" aria-label="Workspace tabs">
                {state.openTabs.map((tab) => {
                  const id = workspaceTabId(tab);
                  const isActive = id === (activeTab ? workspaceTabId(activeTab) : "");
                  const subTone =
                    tab.kind === "subagent"
                      ? tab.status === "running"
                        ? "running"
                        : tab.status === "failed" || tab.status === "timed_out" || tab.status === "rejected"
                          ? "danger"
                          : tab.status === "awaiting_spec_review"
                            ? "warning"
                            : "success"
                      : null;
                  return (
                    <div
                      key={id}
                      role="tab"
                      tabIndex={0}
                      aria-selected={isActive}
                      className={isActive ? "verity-tab verity-tab--active" : "verity-tab"}
                      title={tab.title}
                      onClick={() => actions.selectTab(id)}
                      onKeyDown={(e) => {
                        if (e.key === "Enter" || e.key === " ") {
                          e.preventDefault();
                          actions.selectTab(id);
                        }
                      }}
                    >
                      {tab.kind === "main" ? (
                        <MessageIcon size={13} />
                      ) : (
                        <>
                          <CpuIcon size={13} />
                          {subTone && (
                            <span className={`verity-tab-dot verity-tab-dot--${subTone}`} aria-hidden="true" />
                          )}
                        </>
                      )}
                      <span className="verity-tab-label">{tab.title}</span>
                      <button
                        type="button"
                        className="verity-tab-close"
                        aria-label={`Close ${tab.title}`}
                        disabled={state.openTabs.length <= 1}
                        onClick={(e) => {
                          e.stopPropagation();
                          void actions.closeTab(id);
                        }}
                      >
                        <CloseIcon size={11} />
                      </button>
                    </div>
                  );
                })}
                <button
                  type="button"
                  className="verity-tab-new-btn"
                  title="New chat"
                  aria-label="New chat"
                  onClick={() => void actions.createSession()}
                >
                  <PlusIcon size={15} />
                </button>
              </div>
            ) : (
              hasMessages && (
                <h1 className="verity-topbar-title">
                  {state.extensionTitle ?? activeSession?.name ?? "Verity"}
                </h1>
              )
            )}
            {state.isStreaming && (
              <span className="verity-status-pill" role="status">
                <span className="verity-status-dot" aria-hidden="true" />
                Running
              </span>
            )}
            {state.isCompacting && isHeroEmpty && (
              <span className="verity-status-pill verity-status-pill--compacting" role="status">
                <span className="verity-status-dot" aria-hidden="true" />
                Compacting...
              </span>
            )}
            {extensionStatusEntries.length > 0 && (
              <div className="verity-ext-status-strip" aria-label="Extension status">
                {extensionStatusEntries.map(([key, text]) => (
                  <span
                    key={key}
                    className="verity-ext-status-pill"
                    title={`${key}: ${text}`}
                  >
                    <span className="verity-ext-status-key">{key}</span>
                    <span className="verity-ext-status-text">{text}</span>
                  </span>
                ))}
              </div>
            )}
          </div>

          <div className="verity-topbar-actions">
            <button
              type="button"
              className={
                inspectorOpen
                  ? "verity-topbar-pill verity-topbar-pill--icon verity-topbar-pill--active"
                  : "verity-topbar-pill verity-topbar-pill--icon"
              }
              aria-pressed={inspectorOpen}
              aria-label={inspectorOpen ? "Hide inspector panel" : "Show inspector panel"}
              onClick={() => setInspectorOpen((v) => !v)}
              title={inspectorOpen ? "Hide inspector panel" : "Show inspector panel"}
            >
              <PanelRightIcon size={15} />
            </button>
          </div>
        </header>

        {visibleError && (
          <div className="verity-error-banner" role="alert">
            <span className="verity-error-banner-content">
              <AlertIcon size={15} className="verity-error-banner-icon" />
              <span>{visibleError}</span>
            </span>
            {interruptedRestoreDir && (
              <span className="verity-error-banner-actions">
                {confirmDiscardRestore ? (
                  <>
                    <button
                      type="button"
                      className="md3-btn-tonal"
                      disabled={discardingRestore}
                      onClick={() => void handleConfirmDiscardRestore()}
                    >
                      {discardingRestore ? "Discarding..." : "Confirm discard"}
                    </button>
                    <button
                      type="button"
                      className="md3-btn-text"
                      disabled={discardingRestore}
                      onClick={() => setConfirmDiscardRestore(false)}
                    >
                      Cancel
                    </button>
                  </>
                ) : (
                  <button
                    type="button"
                    className="md3-btn-outlined"
                    onClick={() => setConfirmDiscardRestore(true)}
                  >
                    Discard interrupted restore
                  </button>
                )}
              </span>
            )}
            <button
              type="button"
              className="md3-icon-btn md3-icon-btn-sm"
              aria-label="Dismiss error"
              onClick={handleDismissError}
            >
              <CloseIcon size={14} />
            </button>
          </div>
        )}

        {state.loading ? (
          <div className="verity-loading-stage" role="status" aria-live="polite">
            <div className="verity-loading-indicator">
              <span className="verity-loading-dot" aria-hidden="true" />
              <span>Loading workspace...</span>
            </div>
          </div>
        ) : activeTab?.kind === "subagent" ? (
          <div className="verity-transcript-stage">
            <SubagentTabView
              taskId={activeTab.taskId}
              title={activeTab.title}
              parentTitle={activeParentTitle ?? "Main chat"}
              repoPath={activeSubagentTask?.repoPath ?? activeTab.repoPath ?? activeProjectPath}
              task={activeSubagentTask}
              thinkingDisplayMode={state.thinkingDisplayMode}
              thinkingExpandedOverrides={state.thinkingExpandedOverrides}
              onToggleThinkingExpanded={actions.toggleThinkingExpanded}
              onJumpToParent={handleJumpToParent}
              onOpenSpecReview={handleOpenSpecReview}
              onExternalLinkError={actions.notify}
            />
          </div>
        ) : isHeroEmpty ? (
          <div className="verity-hero-stage">
            <div className="verity-hero-content">
              <h1 className="verity-hero-headline">Where should we start?</h1>

              {state.retryBanner && (
                <div className="pi-retry-banner" role="status">
                  <span className="pi-retry-banner-text">
                    <AlertIcon size={15} />
                    <span>
                      Auto-retrying request (attempt {state.retryBanner.attempt} of{" "}
                      {state.retryBanner.maxAttempts},{" "}
                      {Math.ceil(state.retryBanner.delayMs / 1000)}s backoff)...
                    </span>
                  </span>
                  <button
                    type="button"
                    className="md3-btn-outlined"
                    onClick={() => void actions.abortRetry()}
                  >
                    Abort retry
                  </button>
                </div>
              )}

              {composerElement("hero")}

              <div className="verity-hero-suggestions">
                {STARTER_SUGGESTIONS.map((item) => (
                  <button
                    key={item.id}
                    type="button"
                    className="verity-suggestion-line"
                    onClick={() => actions.setDraft(item.prompt)}
                  >
                    <span className="verity-suggestion-icon" aria-hidden="true">
                      {item.icon}
                    </span>
                    <span>{item.label}</span>
                  </button>
                ))}
              </div>
            </div>
          </div>
        ) : (
          <>
            <div className="verity-transcript-stage">
              <ChatTranscript
                sessionId={state.activeSessionId}
                workspacePath={activeProjectPath}
                messages={state.messages}
                isStreaming={state.isStreaming}
                liveTools={state.liveTools}
                activeTurnStartedAtMs={state.activeTurnStartedAtMs}
                retryBanner={state.retryBanner}
                onExternalLinkError={actions.notify}
                isCompacting={state.isCompacting}
                bashRunning={state.bashRunning}
                bashOutput={state.bashOutput}
                canRedoRevert={state.canRedoRevert}
                lastRevertedFiles={state.lastRevertedFiles}
                thinkingDisplayMode={state.thinkingDisplayMode}
                thinkingExpandedOverrides={state.thinkingExpandedOverrides}
                onToggleThinkingExpanded={actions.toggleThinkingExpanded}
                subagents={activeSessionSubagents}
                onOpenSubagentTab={handleOpenSubagentTab}
                onAbortRetry={() => void actions.abortRetry()}
                onRevertTurn={(entryId, revertCode, fallbackPromptText) =>
                  void actions.revertTurn(entryId, revertCode, fallbackPromptText)
                }
                onRedoRevert={() => void actions.redoRevert()}
              />
            </div>

            {composerElement("docked")}
          </>
        )}
      </main>

      {rightRailOpen && (
        <aside
          className="verity-right-rail"
          aria-label={
            inspectorOpen
              ? "Workspace inspector"
              : verityPanelOpen
                ? "Verification workspace"
                : "Run log"
          }
        >
          {inspectorOpen && (
            <InspectorPanel
              activeTitle={activeTabTitle}
              projectName={activeProject?.name ?? "Workspace"}
              projectPath={activeProjectPath}
              stats={state.sessionStats}
              isCompacting={state.isCompacting}
              onCompactContext={() => void actions.compactSession()}
              onOpenInFileExplorer={handleOpenInFileExplorer}
              subagents={delegation.subagents}
              activeTab={activeTab}
              parentTitle={activeParentTitle}
              parentRunning={state.isStreaming}
              onJumpToParent={handleJumpToParent}
              onOpenSubagentTab={handleOpenSubagentTab}
              onOpenSpecReview={handleOpenSpecReview}
              onOpenMergeQueue={() => setMergeQueueOpen(true)}
              mergeQueueCount={delegation.mergeEntries.length}
              onToggleRunLog={handleToggleRunLog}
              runLogOpen={runLogOpen}
              verificationOpen={verityPanelOpen}
              onToggleVerification={() => setVerityPanelOpen((v) => !v)}
              pendingHandoffCount={delegation.pendingHandoffCount}
              canCopyChat={state.messages.length > 0}
              onCopyChat={() => void actions.copyFullChat()}
            />
          )}
          {runLogOpen && (
            <RunLogDrawer
              rawLines={delegation.rawLogLines}
              open={runLogOpen}
              onSelectTask={(taskId) => {
                delegation.setSelectedTaskId(taskId);
                setVerityPanelOpen(true);
              }}
              onClose={() => setRunLogOpen(false)}
            />
          )}
          {verityPanelOpen && (
            <section aria-label="Verification workspace">
              <SubagentRail
                tasks={delegation.subagents}
                selectedTaskId={delegation.selectedTaskId}
                onSelectTask={delegation.setSelectedTaskId}
                onSpawnSubagent={delegation.handleSpawnSubagent}
                spawning={delegation.spawning}
              />
              {delegation.manualTask?.repoPath === activeProjectPath &&
                !delegation.subagents.some((task) => task.taskId === delegation.manualTask?.taskId) && (
                <section className="vr-panel" aria-label="Active delegation">
                  <p>Task {delegation.manualTask.taskId}. Waiting for the runtime to publish its worktree and initial result.</p>
                  <button
                    type="button"
                    className="vr-btn"
                    disabled={delegation.cancellingManual}
                    onClick={() => void delegation.handleCancelManualTask()}
                  >
                    {delegation.cancellingManual ? "Cancellation requested" : "Cancel task"}
                  </button>
                </section>
              )}
              {delegation.selectedTask?.result && (
                <DelegationReview
                  key={delegationIdentityKey(delegation.selectedTask.repoPath, delegation.selectedTask.taskId)}
                  result={delegation.selectedTask.result}
                  onCancel={() =>
                    delegation.handleCancelTask(
                      delegation.selectedTask!.taskId,
                      delegation.selectedTask!.repoPath
                    )
                  }
                  onCleanup={(expectedCandidate) =>
                    delegation.handleCleanupTask(
                      delegation.selectedTask!.taskId,
                      expectedCandidate,
                      delegation.selectedTask!.repoPath
                    )
                  }
                />
              )}
              {!delegation.selectedTask?.result && (
                <SpecReviewDrawer
                  handoff={delegation.selectedTask?.handoff ?? null}
                  diffText={
                    delegation.selectedTask?.handoff?.diff_text ??
                    delegation.selectedTask?.diffText ??
                    undefined
                  }
                  approved={
                    delegation.selectedTask
                      ? Boolean(delegation.approvedIds[delegation.selectedTask.taskId])
                      : false
                  }
                  onApprove={delegation.handleApproveSpec}
                  onReject={delegation.handleRejectSpec}
                />
              )}
            </section>
          )}
        </aside>
      )}

      <HistoryTreeModal
        open={state.modal.kind === "history_tree"}
        nodes={state.modal.kind === "history_tree" ? state.modal.nodes : []}
        onForkFromNode={actions.forkAtEntry}
        onClose={actions.closeModal}
      />
      <ForkModal
        open={state.modal.kind === "fork"}
        candidates={state.modal.kind === "fork" ? state.modal.candidates : []}
        onFork={actions.forkAtEntry}
        onClose={actions.closeModal}
      />
      <SettingsModal
        open={state.settingsModalOpen || state.modal.kind === "providers"}
        initialSection={
          (state.modal.kind === "providers"
            ? "providers"
            : state.settingsModalTab === "stats" || state.settingsModalTab === "commands"
              ? "session"
              : "general") as SettingsSectionId
        }
        onClose={() => {
          if (state.modal.kind === "providers") actions.closeModal();
          if (state.settingsModalOpen) actions.closeSettingsModal();
        }}
        autoBackgroundAfterSecs={state.autoBackgroundAfterSecs}
        thinkingDisplayMode={state.thinkingDisplayMode}
        onChangeAutoBackgroundAfterSecs={(secs) =>
          void actions.setUiSettings({ autoBackgroundAfterSecs: secs })
        }
        onChangeThinkingDisplayMode={(mode) =>
          void actions.setUiSettings({ thinkingDisplayMode: mode })
        }
        theme={state.theme}
        onToggleTheme={actions.toggleTheme}
        providers={state.providers}
        onSaveProvider={actions.upsertProvider}
        onDeleteProvider={actions.deleteProvider}
        activeProjectPath={activeProjectPath}
        activeProjectName={activeProject?.name ?? null}
        autoCompactionEnabled={state.autoCompactionEnabled}
        autoRetryEnabled={state.autoRetryEnabled}
        steeringMode={state.steeringMode}
        followUpMode={state.followUpMode}
        onToggleAutoCompaction={(enabled) => void actions.setAutoCompaction(enabled)}
        onToggleAutoRetry={(enabled) => void actions.setAutoRetry(enabled)}
        onChangeSteeringMode={(mode) => void actions.setSteeringMode(mode)}
        onChangeFollowUpMode={(mode) => void actions.setFollowUpMode(mode)}
        onCycleModel={() => void actions.cycleModel()}
        onCycleThinkingLevel={() => void actions.cycleThinkingLevel()}
        stats={state.sessionStats}
        onRefreshStats={() => void actions.refreshSessionStats()}
        commands={state.commands}
        onInsertCommand={handleInsertCommand}
        canRedoRevert={state.canRedoRevert}
        lastRevertedFiles={state.lastRevertedFiles}
        isCompacting={state.isCompacting}
        onRedoRevert={() => void actions.redoRevert()}
        onOpenHistoryTree={() => void actions.openHistoryTree()}
        onOpenFork={() => void actions.openForkModal()}
        onCompactContext={() => void actions.compactSession()}
        sessions={state.sessions}
        projects={state.projects}
        onArchiveSession={(id, archived) => void actions.archiveSession(id, archived)}
        onDeleteSession={(id) => void handleDeleteSession(id)}
      />
      <MergeQueueModal
        open={mergeQueueOpen}
        entries={delegation.mergeEntries}
        onTriggerMerge={delegation.handleTriggerMerge}
        onInspectSpec={(id) => {
          delegation.setSelectedTaskId(id);
          setMergeQueueOpen(false);
          setInspectorOpen(true);
          setVerityPanelOpen(true);
        }}
        onClose={() => setMergeQueueOpen(false)}
      />
      <ExtensionUiLayer
        dialogs={state.extensionDialogs}
        snackbars={state.extensionSnackbars}
        widgets={state.extensionWidgets}
        onRespond={handleRespondExtensionDialog}
        onDismissSnackbar={actions.dismissSnackbar}
        onDismissWidget={actions.dismissWidget}
        onOpenSnackbarPath={handleOpenSnackbarPath}
      />
      <ExtensionToastLayer
        toasts={state.extensionToasts}
        onDismissToast={actions.dismissToast}
      />
    </div>
  );
}
