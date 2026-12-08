import { useCallback, useEffect, useMemo, useReducer, useRef, useState } from "react";
import {
  isThinkingLevel,
  tauriApi,
  type ExtensionToastItem,
  type ExtensionUiAnswer,
  type ModelOption,
  type PendingAttachment,
  type PendingQueueItem,
  type PiBootstrapData,
  type PiChatMessage,
  type PiQueueMode,
  type PiSessionSummary,
  type ProviderProfileInput,
  type SessionWithMessages,
  type ThinkingLevel,
  type UiSettings,
} from "../api/tauri";
import type { SubagentStatus } from "../types/verity";
import { localCommandQueueRejection, parseBashPrefix, parseBuiltinSlashInvocation, parseOptionalPathArg } from "../lib/slashCommands";
import { applyMd3Theme } from "../theme/md3";
import {
  computeCloseTabState,
  createInitialPiState,
  createOptimisticSettingTracker,
  formatChatTranscriptMarkdown,
  formatErrorMessage,
  mainTabId,
  matchModelOption,
  nextClientId,
  nowTimeLabel,
  persistTheme,
  piReducer,
  resolveCycledModel,
  resolveCycledThinkingLevel,
  workspaceTabId,
  type ActiveModal,
  type ExtensionSnackbarAction,
  type SettingsModalTab,
} from "./piReducer";

export * from "./piReducer";

export function usePiWorkspace() {
  const [state, dispatch] = useReducer(piReducer, undefined, createInitialPiState);
  const [bootstrapNonce, setBootstrapNonce] = useState(0);

  const stateRef = useRef(state);
  stateRef.current = state;

  const providerRequestIdRef = useRef(0);
  const modalRequestIdRef = useRef(0);
  const sessionStatsInFlightRef = useRef<string | null>(null);
  const settingTrackerRef = useRef(createOptimisticSettingTracker());
  const uiSettingsTrackerRef = useRef(createOptimisticSettingTracker());
  const submittingRef = useRef(false);
  const slashExecutingRef = useRef(false);
  const changingWorkspaceRef = useRef(false);

  useEffect(() => {
    let active = true;
    void tauriApi
      .getUiSettings()
      .then((settings) => {
        if (active) {
          uiSettingsTrackerRef.current.confirmExternal("uiSettings", settings);
          dispatch({ type: "set_ui_settings", settings });
        }
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    applyMd3Theme(state.theme);
    persistTheme(state.theme);
  }, [state.theme]);

  useEffect(() => {
    settingTrackerRef.current.reset();
  }, [state.generation]);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | null = null;
    dispatch({ type: "bootstrap_start" });

    void (async () => {
      try {
        const fn = tauriApi.isDesktop()
          ? await tauriApi.listenWorkspaceEvents((event) => {
              if (!active) return;
              if (event.kind === "workspace" && event.generation !== stateRef.current.generation) {
                settingTrackerRef.current.reset();
              }
              dispatch({ type: "workspace_event", event, nowMs: Date.now() });
            })
          : await tauriApi.listenPiEvents((event) => {
              if (active) dispatch({ type: "pi_event", event, nowMs: Date.now() });
            });
        if (active) unlisten = fn;
        else { fn(); return; }
      } catch (err: unknown) {
        if (active) dispatch({ type: "event_stream_failed", error: formatErrorMessage(err), nowMs: Date.now() });
        return;
      }

      try {
        const data = await tauriApi.bootstrapPiWorkspace("0");
        if (!active || !data) return;
        settingTrackerRef.current.reset();
        dispatch({ type: "bootstrap_loaded", data });
      } catch (err: unknown) {
        if (active) dispatch({ type: "set_error", error: formatErrorMessage(err), nowMs: Date.now() });
      }
    })();

    return () => {
      active = false;
      unlisten?.();
    };
  }, [bootstrapNonce]);

  const notify = useCallback(
    (message: string, tone: "info" | "error" = "info", action?: ExtensionSnackbarAction) => {
      dispatch({
        type: "push_snackbar",
        snackbar: { id: nextClientId("sb"), message, tone, ...(action ? { action } : {}) },
      });
    },
    []
  );

  const pushToast = useCallback((message: string, notifyType: ExtensionToastItem["notifyType"] = "info") => {
    dispatch({
      type: "push_toast",
      toast: { id: nextClientId("toast"), message, notifyType, timestamp: nowTimeLabel() },
    });
  }, []);

  const retryBootstrap = useCallback(() => setBootstrapNonce((n) => n + 1), []);

  const discardInterruptedRestore = useCallback(
    async (projectDir: string): Promise<boolean> => {
      const trimmed = projectDir.trim();
      if (!trimmed) return false;
      try {
        const discarded = await tauriApi.piDiscardInterruptedRestore(trimmed, stateRef.current.generation);
        if (discarded) {
          pushToast("Discarded interrupted restore journal. Retrying workspace load.");
          retryBootstrap();
        }
        return discarded;
      } catch (err: unknown) {
        notify(`Failed to discard interrupted restore: ${formatErrorMessage(err)}`, "error");
        return false;
      }
    },
    [notify, pushToast, retryBootstrap]
  );

  const hydrateBootstrap = useCallback((data: PiBootstrapData) => {
    settingTrackerRef.current.reset();
    dispatch({ type: "bootstrap_loaded", data });
  }, []);

  const runGuardedOp = useCallback(async (errorPrefix: string, op: (gen: string) => Promise<void>) => {
    try {
      await op(stateRef.current.generation);
    } catch (err: unknown) {
      notify(`${errorPrefix}: ${formatErrorMessage(err)}`, "error");
    }
  }, [notify]);

  const runWorkspaceOp = useCallback(async (errorPrefix: string, op: (gen: string) => Promise<void>): Promise<boolean> => {
    if (changingWorkspaceRef.current || (submittingRef.current && !slashExecutingRef.current)) {
      return false;
    }
    changingWorkspaceRef.current = true;
    try {
      await op(stateRef.current.generation);
      return true;
    } catch (err: unknown) {
      notify(`${errorPrefix}: ${formatErrorMessage(err)}`, "error");
      return false;
    } finally {
      changingWorkspaceRef.current = false;
    }
  }, [notify]);

  const selectProject = useCallback(
    (pathOrId: string) => runWorkspaceOp("Failed to switch project", async (gen) => {
      const targetPath = stateRef.current.projects.find((p) => p.path === pathOrId || p.id === pathOrId)?.path ?? pathOrId;
      const data = await tauriApi.piSwitchProject(targetPath, gen);
      if (data) hydrateBootstrap(data);
    }),
    [hydrateBootstrap, runWorkspaceOp]
  );

  const addProject = useCallback(
    (path: string) => runWorkspaceOp("Failed to add project", async (gen) => {
      const trimmed = path.trim();
      if (!trimmed) return;
      const data = await tauriApi.piAddProject(trimmed, gen);
      if (data) hydrateBootstrap(data);
      notify(`Added project "${trimmed}"`);
    }),
    [hydrateBootstrap, notify, runWorkspaceOp]
  );

  const pickAndAddProject = useCallback(
    () => runGuardedOp("Failed to pick project folder", async () => {
      const picked = await tauriApi.piPickProjectFolder();
      if (picked) await addProject(picked);
    }),
    [addProject, runGuardedOp]
  );

  const removeProject = useCallback(
    (path: string) => runWorkspaceOp("Failed to remove project", async (gen) => {
      const trimmed = path.trim();
      if (!trimmed) return;
      const data = await tauriApi.piRemoveProject(trimmed, gen);
      if (data) hydrateBootstrap(data);
      notify(`Removed project "${trimmed}"`);
    }),
    [hydrateBootstrap, notify, runWorkspaceOp]
  );

  const activateSession = useCallback(async (
    type: "session_switched" | "session_created",
    result: SessionWithMessages
  ) => {
    settingTrackerRef.current.reset();
    if (result.session.projectId !== stateRef.current.activeProjectId) {
      const data = await tauriApi.bootstrapPiWorkspace().catch(() => null);
      if (data?.activeProjectId === result.session.projectId && data.activeSessionId === result.session.id) {
        hydrateBootstrap(data);
      }
    }
    dispatch({ type, ...result });
  }, [hydrateBootstrap]);

  const switchSession = useCallback(
    (session: PiSessionSummary): Promise<boolean> => {
      if (session.id === stateRef.current.activeSessionId) {
        dispatch({ type: "select_tab", tabId: mainTabId(session.id) });
        return Promise.resolve(true);
      }
      return runWorkspaceOp("Failed to switch session", async (gen) => {
        const result = await tauriApi.switchSession(session, gen);
        if (result && !tauriApi.isDesktop()) await activateSession("session_switched", result);
      });
    },
    [activateSession, runWorkspaceOp]
  );

  const createSession = useCallback(
    (projectPathOrId?: string) => runWorkspaceOp("Failed to create session", async (gen) => {
      const current = stateRef.current;
      const project = current.projects.find((p) => p.path === projectPathOrId || p.id === (projectPathOrId ?? current.activeProjectId));
      if (!project) throw new Error("Select a project first.");
      const result = await tauriApi.newSession(project.id, undefined, gen);
      if (result && !tauriApi.isDesktop()) await activateSession("session_created", result);
    }),
    [activateSession, runWorkspaceOp]
  );

  const renameSession = useCallback(
    (sessionId: string, name: string) => runWorkspaceOp("Failed to rename session", async (gen) => {
      const session = stateRef.current.sessions.find((entry) => entry.id === sessionId);
      if (!session) throw new Error("The selected chat is unavailable.");
      const updated = await tauriApi.renameSession(session, name, gen);
      if (updated) dispatch({ type: "session_renamed", session: updated });
    }),
    [runWorkspaceOp]
  );

  const archiveSession = useCallback(
    (sessionId: string, archived: boolean) => runWorkspaceOp(`Failed to ${archived ? "archive" : "restore"} chat`, async (gen) => {
      const data = await tauriApi.piArchiveSession(sessionId, archived, gen);
      if (data) hydrateBootstrap(data);
      pushToast(archived ? "Chat archived." : "Chat restored.");
    }),
    [hydrateBootstrap, pushToast, runWorkspaceOp]
  );

  const deleteSession = useCallback(
    async (sessionId: string): Promise<boolean> => {
      let deleted = false;
      await runWorkspaceOp("Failed to delete chat", async (gen) => {
        const data = await tauriApi.piDeleteSession(sessionId, gen);
        dispatch({ type: "forget_session", sessionId });
        if (data) hydrateBootstrap(data);
        pushToast("Chat deleted.");
        deleted = true;
      });
      return deleted;
    },
    [hydrateBootstrap, pushToast, runWorkspaceOp]
  );

  const loadWorkspaceModal = useCallback(
    async (name: string, load: (generation: string) => Promise<ActiveModal>) => {
      const generation = stateRef.current.generation;
      const requestId = Math.max(modalRequestIdRef.current, stateRef.current.modalRequestId) + 1;
      modalRequestIdRef.current = requestId;
      dispatch({ type: "begin_workspace_modal", requestId });
      try {
        const modal = await load(generation);
        if (requestId !== modalRequestIdRef.current) return;
        dispatch({ type: "workspace_modal", generation, requestId, modal });
      } catch (err: unknown) {
        if (requestId !== modalRequestIdRef.current) return;
        dispatch({
          type: "workspace_modal",
          generation,
          requestId,
          snackbar: { id: nextClientId("sb"), message: `Failed to load ${name}: ${formatErrorMessage(err)}`, tone: "error" },
        });
      }
    },
    []
  );

  const openHistoryTree = useCallback(() => loadWorkspaceModal("history tree", async (gen) => ({
    kind: "history_tree", nodes: await tauriApi.getHistoryTree(gen),
  })), [loadWorkspaceModal]);

  const openForkModal = useCallback(() => loadWorkspaceModal("fork points", async (gen) => ({
    kind: "fork", candidates: await tauriApi.getForkCandidates(gen),
  })), [loadWorkspaceModal]);

  const openProvidersModal = useCallback(() => {
    modalRequestIdRef.current = Math.max(modalRequestIdRef.current, stateRef.current.modalRequestId) + 1;
    dispatch({ type: "set_modal", modal: { kind: "providers" } });
  }, []);
  const closeModal = useCallback(() => {
    modalRequestIdRef.current = Math.max(modalRequestIdRef.current, stateRef.current.modalRequestId) + 1;
    dispatch({ type: "set_modal", modal: { kind: "none" } });
  }, []);

  const forkAtEntry = useCallback(
    async (entryId: string): Promise<void> => {
      await runWorkspaceOp("Failed to fork session", async (gen) => {
        const matchedTurn = stateRef.current.messages.find((m) => m.role === "user" && m.id === entryId);
        const result = await tauriApi.forkSession(entryId, gen);
        if (result) {
          const restoredPrompt = result.restoredPrompt ?? matchedTurn?.content ?? null;
          const restoredAttachments =
            result.restoredAttachments && result.restoredAttachments.length > 0
              ? result.restoredAttachments
              : matchedTurn?.attachments && matchedTurn.attachments.length > 0
                ? matchedTurn.attachments
                : null;
          dispatch({
            type: "session_created",
            ...result,
            restoredPrompt,
            restoredAttachments,
          });
        }
        notify(result ? `Forked session "${result.session.name}"` : "Forked session.");
      });
    },
    [notify, runWorkspaceOp]
  );

  const cloneCurrentSession = useCallback(
    () => runWorkspaceOp("Failed to clone session", async (gen) => {
      const result = await tauriApi.cloneSession(undefined, gen);
      if (result) dispatch({ type: "session_created", ...result });
      notify(result ? `Cloned session "${result.session.name}"` : "Cloned session.");
    }),
    [notify, runWorkspaceOp]
  );

  const exportSessionHtml = useCallback(
    (outputPath?: string) => runGuardedOp("Failed to export HTML", async (gen) => {
      const exported = await tauriApi.exportSessionHtml(outputPath, gen);
      if (!tauriApi.isDesktop() && typeof document !== "undefined") {
        const url = URL.createObjectURL(new Blob([exported.html], { type: "text/html;charset=utf-8" }));
        const link = document.createElement("a");
        link.href = url;
        link.download = `${stateRef.current.activeSessionId || "pi-session"}.html`;
        link.click();
        URL.revokeObjectURL(url);
      }
      const resolvedPath = exported.path.trim();
      notify(
        `Exported HTML to ${resolvedPath}`,
        "info",
        tauriApi.isDesktop() && resolvedPath.length > 0
          ? { label: "Open", path: resolvedPath }
          : undefined
      );
    }),
    [notify, runGuardedOp]
  );

  const compactSession = useCallback(
    (customInstructions?: string) => runGuardedOp("Failed to compact session", async (gen) => {
      await tauriApi.compactSession(customInstructions, gen);
      notify("Compacted session context.");
    }),
    [notify, runGuardedOp]
  );

  const runBash = useCallback(async (command: string, excludeFromContext = false) => {
    const trimmed = command.trim();
    if (!trimmed) return;
    const generation = stateRef.current.generation;
    const preview = !tauriApi.isDesktop();
    if (preview) dispatch({ type: "workspace_event", event: { kind: "bash_started", generation, payload: trimmed } });
    try {
      const response = await tauriApi.piBash(trimmed, excludeFromContext, generation);
      if (preview && response) {
        dispatch({ type: "workspace_event", event: { kind: "bash_finished", generation, payload: { command: trimmed, response } } });
      }
    } catch (err: unknown) {
      if (preview) dispatch({ type: "workspace_event", event: { kind: "bash_aborted", generation } });
      notify(`Bash execution failed: ${formatErrorMessage(err)}`, "error");
    }
  }, [notify]);

  const abortBash = useCallback(async () => {
    const gen = stateRef.current.generation;
    try {
      await tauriApi.piAbortBash(gen);
    } catch (err: unknown) {
      if (stateRef.current.generation !== gen) return;
      notify(`Failed to abort bash: ${formatErrorMessage(err)}`, "error");
    } finally {
      if (stateRef.current.generation === gen) dispatch({ type: "bash_aborted" });
    }
  }, [notify]);

  const refreshSessionStats = useCallback(async () => {
    const gen = stateRef.current.generation;
    if (sessionStatsInFlightRef.current === gen) return;
    sessionStatsInFlightRef.current = gen;
    try {
      const stats = await tauriApi.piGetSessionStats(gen);
      if (stateRef.current.generation !== gen) return;
      dispatch({ type: "set_session_stats", stats });
    } catch (err: unknown) {
      if (stateRef.current.generation !== gen) return;
      notify(`Failed to load session stats: ${formatErrorMessage(err)}`, "error");
    } finally {
      if (sessionStatsInFlightRef.current === gen) {
        sessionStatsInFlightRef.current = null;
      }
    }
  }, [notify]);

  const updateOptimisticSetting = useCallback(
    async <T,>(
      key: string,
      value: T,
      readCurrent: () => T,
      apply: (next: T) => void,
      persist: (next: T, gen: string) => Promise<T | void>,
      label: string
    ): Promise<boolean> => {
      const gen = stateRef.current.generation;
      const reqId = settingTrackerRef.current.begin(key, readCurrent());
      apply(value);
      try {
        const confirmed = await persist(value, gen);
        if (stateRef.current.generation !== gen) return false;
        const resolved = confirmed !== undefined ? confirmed : value;
        const { isLatest } = settingTrackerRef.current.confirm(key, reqId, resolved);
        if (!isLatest) return false;
        if (confirmed !== undefined) apply(confirmed);
        return true;
      } catch (err: unknown) {
        if (stateRef.current.generation !== gen) return false;
        const { isLatest, rollbackValue } = settingTrackerRef.current.reject<T>(key, reqId);
        if (!isLatest) return false;
        if (rollbackValue !== undefined) apply(rollbackValue);
        notify(`Failed to update ${label}: ${formatErrorMessage(err)}`, "error");
        return false;
      }
    },
    [notify]
  );

  const setAutoCompaction = useCallback(
    (enabled: boolean) => updateOptimisticSetting("autoCompaction", enabled, () => stateRef.current.autoCompactionEnabled, (v) => dispatch({ type: "set_auto_compaction", enabled: v }), tauriApi.piSetAutoCompaction, "auto-compaction"),
    [updateOptimisticSetting]
  );

  const setAutoRetry = useCallback(
    (enabled: boolean) => updateOptimisticSetting("autoRetry", enabled, () => stateRef.current.autoRetryEnabled, (v) => dispatch({ type: "set_auto_retry", enabled: v }), tauriApi.piSetAutoRetry, "auto-retry"),
    [updateOptimisticSetting]
  );

  const setSteeringMode = useCallback(
    (mode: PiQueueMode) => updateOptimisticSetting("steeringMode", mode, () => stateRef.current.steeringMode, (v) => dispatch({ type: "set_steering_mode", mode: v }), tauriApi.piSetSteeringMode, "steering mode"),
    [updateOptimisticSetting]
  );

  const setFollowUpMode = useCallback(
    (mode: PiQueueMode) => updateOptimisticSetting("followUpMode", mode, () => stateRef.current.followUpMode, (v) => dispatch({ type: "set_follow_up_mode", mode: v }), tauriApi.piSetFollowUpMode, "follow-up mode"),
    [updateOptimisticSetting]
  );

  const selectModel = useCallback(
    (provider: string, modelId: string) => {
      const optimistic: ModelOption =
        stateRef.current.models.find((m) => m.provider === provider && m.modelId === modelId) ?? { provider, modelId, label: modelId };
      return updateOptimisticSetting<ModelOption | null>(
        "model",
        optimistic,
        () => stateRef.current.selectedModel,
        (model) => dispatch({ type: "model_selected", model }),
        (m, gen) => (m ? tauriApi.setModel(m.provider, m.modelId, gen) : Promise.resolve(null)),
        "model"
      );
    },
    [updateOptimisticSetting]
  );

  const selectThinkingLevel = useCallback(
    async (level: ThinkingLevel): Promise<boolean> => {
      const gen = stateRef.current.generation;
      const key = "thinkingLevel";
      const reqId = settingTrackerRef.current.begin(key, stateRef.current.thinkingLevel);
      dispatch({ type: "thinking_selected", level });
      try {
        const confirmed = await tauriApi.setThinkingLevel(level, gen);
        if (stateRef.current.generation !== gen) return false;
        if (confirmed === null) {
          const { isLatest, rollbackValue } = settingTrackerRef.current.reject<ThinkingLevel>(key, reqId);
          if (!isLatest) return false;
          if (rollbackValue !== undefined) dispatch({ type: "thinking_selected", level: rollbackValue });
          pushToast(`Thinking level "${level}" is not supported by the current model.`, "warning");
          return false;
        }
        const { isLatest } = settingTrackerRef.current.confirm(key, reqId, confirmed);
        if (!isLatest) return false;
        dispatch({ type: "thinking_selected", level: confirmed });
        return true;
      } catch (err: unknown) {
        if (stateRef.current.generation !== gen) return false;
        const { isLatest, rollbackValue } = settingTrackerRef.current.reject<ThinkingLevel>(key, reqId);
        if (!isLatest) return false;
        if (rollbackValue !== undefined) dispatch({ type: "thinking_selected", level: rollbackValue });
        notify(`Failed to update thinking level: ${formatErrorMessage(err)}`, "error");
        return false;
      }
    },
    [notify, pushToast]
  );

  const cycleModel = useCallback(async () => {
    const gen = stateRef.current.generation;
    const reqId = settingTrackerRef.current.begin("model", stateRef.current.selectedModel);
    try {
      const cycled = await tauriApi.piCycleModel(gen);
      if (stateRef.current.generation !== gen) return;
      const current = stateRef.current;
      const resolution = resolveCycledModel(current.models, current.selectedModel, cycled);
      if (resolution.kind === "cycled") {
        const { isLatest } = settingTrackerRef.current.confirm("model", reqId, resolution.model);
        if (!isLatest) return;
        dispatch({ type: "model_selected", model: resolution.model });
        if (resolution.thinkingLevel) {
          settingTrackerRef.current.confirmExternal("thinkingLevel", resolution.thinkingLevel);
          dispatch({ type: "thinking_selected", level: resolution.thinkingLevel });
        }
        pushToast(`Switched model to ${resolution.model.label}`);
      } else if (resolution.kind === "unchanged") {
        const { isLatest } = settingTrackerRef.current.confirm("model", reqId, resolution.model);
        if (!isLatest) return;
        if (resolution.thinkingLevel) {
          settingTrackerRef.current.confirmExternal("thinkingLevel", resolution.thinkingLevel);
          dispatch({ type: "thinking_selected", level: resolution.thinkingLevel });
        }
        pushToast(`Model unchanged (${resolution.model.label}).`, "info");
      } else {
        const { isLatest } = settingTrackerRef.current.reject("model", reqId);
        if (isLatest) pushToast("No other models available to cycle.", "warning");
      }
    } catch (err: unknown) {
      if (stateRef.current.generation === gen && settingTrackerRef.current.reject("model", reqId).isLatest) {
        notify(`Failed to cycle model: ${formatErrorMessage(err)}`, "error");
      }
    }
  }, [notify, pushToast]);

  const cycleThinkingLevel = useCallback(async () => {
    const gen = stateRef.current.generation;
    const reqId = settingTrackerRef.current.begin("thinkingLevel", stateRef.current.thinkingLevel);
    try {
      const cycled = await tauriApi.piCycleThinkingLevel(gen);
      if (stateRef.current.generation !== gen) return;
      const current = stateRef.current;
      const resolution = resolveCycledThinkingLevel(current.thinkingLevels, current.thinkingLevel, cycled);
      if (resolution.kind === "cycled") {
        const { isLatest } = settingTrackerRef.current.confirm("thinkingLevel", reqId, resolution.level);
        if (!isLatest) return;
        dispatch({ type: "thinking_selected", level: resolution.level });
        pushToast(`Thinking level set to ${resolution.level}`);
      } else if (resolution.kind === "unchanged") {
        settingTrackerRef.current.confirm("thinkingLevel", reqId, resolution.level);
      } else {
        const { isLatest } = settingTrackerRef.current.reject("thinkingLevel", reqId);
        if (isLatest) pushToast("Current model does not support cycling thinking levels.", "warning");
      }
    } catch (err: unknown) {
      if (stateRef.current.generation === gen && settingTrackerRef.current.reject("thinkingLevel", reqId).isLatest) {
        notify(`Failed to cycle thinking level: ${formatErrorMessage(err)}`, "error");
      }
    }
  }, [notify, pushToast]);

  const revertTurn = useCallback(
    (entryId: string, revertCode: boolean, fallbackPromptText?: string, userTurnIndex?: number) =>
      runWorkspaceOp("Failed to revert turn", async (gen) => {
        const userMessages = stateRef.current.messages.filter((m) => m.role === "user");
        const resolvedIdx =
          userTurnIndex !== undefined
            ? userTurnIndex
            : (() => {
                const idx = userMessages.findIndex((m) => m.id === entryId);
                return idx >= 0 ? idx : undefined;
              })();
        const matchedTurn =
          userMessages.find((m) => m.id === entryId) ??
          (resolvedIdx !== undefined ? userMessages[resolvedIdx] : undefined);
        const result = await tauriApi.piRevertTurn(entryId, revertCode, resolvedIdx, fallbackPromptText, gen);
        if ("session" in result) {
          const restoredAttachments =
            result.restoredAttachments && result.restoredAttachments.length > 0
              ? result.restoredAttachments
              : matchedTurn?.attachments && matchedTurn.attachments.length > 0
                ? matchedTurn.attachments
                : undefined;
          dispatch({
            ...result,
            type: "turn_reverted",
            restoredPrompt: result.restoredPrompt ?? fallbackPromptText ?? matchedTurn?.content ?? null,
            restoredAttachments,
          });
        }
        if (result.codeRevertNote) {
          pushToast(result.codeRevertNote, "warning");
        } else if (result.codeReverted) {
          const count = result.revertedFiles.length;
          pushToast(count === 1 ? "Reverted chat and 1 file." : `Reverted chat and ${count} files.`);
        } else {
          pushToast("Reverted chat only.");
        }
      }),
    [pushToast, runWorkspaceOp]
  );

  const redoRevert = useCallback(
    () => runWorkspaceOp("Failed to restore reverted files", async (gen) => {
      const result = await tauriApi.piRedoRevert(gen);
      if (!tauriApi.isDesktop()) dispatch({ type: "revert_redone" });
      const count = result.restoredFiles.length;
      pushToast(count === 1 ? "Restored 1 reverted file." : `Restored ${count} reverted files.`);
    }),
    [pushToast, runWorkspaceOp]
  );

  const copyToClipboard = useCallback(
    (loadText: (gen: string) => Promise<string | null> | string | null, emptyMsg: string, successMsg: string, errorPrefix: string) =>
      runGuardedOp(errorPrefix, async (gen) => {
        const text = await loadText(gen);
        if (!text?.trim()) { pushToast(emptyMsg, "warning"); return; }
        if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
          await navigator.clipboard.writeText(text);
          pushToast(successMsg);
        } else {
          pushToast("Clipboard API unavailable in this environment.", "warning");
        }
      }),
    [pushToast, runGuardedOp]
  );

  const copyFullChat = useCallback(
    () => copyToClipboard(() => formatChatTranscriptMarkdown(stateRef.current.messages), "No messages available to copy.", "Copied full chat to clipboard.", "Failed to copy chat"),
    [copyToClipboard]
  );

  const copyLastAssistantText = useCallback(
    () => copyToClipboard((gen) => tauriApi.piGetLastAssistantText(gen), "No assistant response available to copy.", "Copied last assistant response to clipboard.", "Failed to copy response"),
    [copyToClipboard]
  );

  const openSettingsModal = useCallback((tab?: SettingsModalTab) => {
    dispatch({ type: "open_settings_modal", tab });
    if (tab === "stats") void refreshSessionStats();
  }, [refreshSessionStats]);

  const closeSettingsModal = useCallback(() => dispatch({ type: "close_settings_modal" }), []);
  const dismissToast = useCallback((id: string) => dispatch({ type: "dismiss_toast", id }), []);

  const consumeEditorPrefill = useCallback((): {
    readonly text: string | null;
    readonly attachments: readonly PendingAttachment[] | null;
  } => {
    const text = stateRef.current.editorPrefillText;
    const attachments = stateRef.current.editorPrefillAttachments;
    if (text !== null || (attachments && attachments.length > 0)) {
      dispatch({ type: "consume_editor_prefill" });
    }
    return { text, attachments };
  }, []);

  const submitQueuedPrompt = useCallback(
    async (
      kind: "steer" | "followUp",
      send: (text: string, attachments: readonly PendingAttachment[], gen: string) => Promise<void>,
      errorPrefix: string
    ) => {
      if (submittingRef.current || changingWorkspaceRef.current) return;
      const { draft: prevDraft, attachments: prevAttachments, composerEdit, generation: gen } = stateRef.current;
      const text = prevDraft.trim();
      if (!text && prevAttachments.length === 0) return;
      const localRejection = localCommandQueueRejection(text);
      if (localRejection) {
        pushToast(localRejection, "warning");
        return;
      }
      submittingRef.current = true;
      const nowMs = Date.now();
      const item: PendingQueueItem = {
        id: nextClientId(kind),
        kind,
        text,
        attachments: prevAttachments.length > 0 ? prevAttachments : undefined,
        createdAtMs: nowMs,
      };
      dispatch({ type: "queued_prompt_submitted", item, nowMs });
      try {
        await send(text, prevAttachments, gen);
      } catch (err: unknown) {
        dispatch({
          type: "queued_prompt_failed",
          generation: gen,
          composerEdit,
          itemId: item.id,
          draft: prevDraft,
          attachments: prevAttachments,
        });
        if (stateRef.current.generation === gen) {
          notify(`${errorPrefix}: ${formatErrorMessage(err)}`, "error");
        }
      } finally {
        submittingRef.current = false;
      }
    },
    [notify, pushToast]
  );

  const steerPrompt = useCallback(() => submitQueuedPrompt("steer", tauriApi.steer, "Failed to send steering instruction"), [submitQueuedPrompt]);
  const followUpPrompt = useCallback(() => submitQueuedPrompt("followUp", tauriApi.followUp, "Failed to queue follow-up"), [submitQueuedPrompt]);
  const clearQueue = useCallback(
    () =>
      runGuardedOp("Failed to clear queue", async (gen) => {
        await tauriApi.clearQueue(gen);
        if (stateRef.current.generation === gen) dispatch({ type: "queue_cleared" });
      }),
    [runGuardedOp]
  );

  const abortTurn = useCallback(async () => {
    const gen = stateRef.current.generation;
    try {
      if (stateRef.current.retryBanner) {
        const [abortResult, retryResult] = await Promise.allSettled([
          tauriApi.abort(gen),
          tauriApi.abortRetry(gen),
        ]);
        const rejected = [abortResult, retryResult].find(
          (r): r is PromiseRejectedResult => r.status === "rejected"
        );
        if (rejected) {
          if (stateRef.current.generation === gen) {
            pushToast(`Failed to abort turn: ${formatErrorMessage(rejected.reason)}`, "error");
          }
          if (abortResult.status === "rejected") return;
        }
      } else {
        await tauriApi.abort(gen);
      }
      if (stateRef.current.generation === gen) {
        dispatch({ type: "turn_aborted", generation: gen, nowMs: Date.now() });
      }
    } catch (err: unknown) {
      if (stateRef.current.generation === gen) {
        pushToast(`Failed to abort turn: ${formatErrorMessage(err)}`, "error");
      }
    }
  }, [pushToast]);

  const abortRetry = useCallback(async () => {
    const gen = stateRef.current.generation;
    try {
      const [abortResult, retryResult] = await Promise.allSettled([
        tauriApi.abort(gen),
        tauriApi.abortRetry(gen),
      ]);
      const rejected = [abortResult, retryResult].find(
        (r): r is PromiseRejectedResult => r.status === "rejected"
      );
      if (rejected && stateRef.current.generation === gen) {
        pushToast(`Failed to cancel retry: ${formatErrorMessage(rejected.reason)}`, "error");
      }
      // Keep streaming UI active until Pi emits agent_settled so an in-flight retry HTTP request is never masked.
    } catch (err: unknown) {
      if (stateRef.current.generation === gen) {
        pushToast(`Failed to cancel retry: ${formatErrorMessage(err)}`, "error");
      }
    }
  }, [pushToast]);

  const sendPrompt = useCallback(async () => {
    if (submittingRef.current || stateRef.current.isStreaming) return;
    if (changingWorkspaceRef.current) {
      notify("Wait for the current chat operation to finish.", "error");
      return;
    }
    const { draft: prevDraft, attachments, composerEdit, generation: gen } = stateRef.current;
    const text = prevDraft.trim();
    if (!text && attachments.length === 0) return;

    const bashInvocation = parseBashPrefix(text);
    if (bashInvocation) {
      submittingRef.current = true;
      dispatch({ type: "set_draft", draft: "" });
      try {
        await runBash(bashInvocation.command, bashInvocation.excludeFromContext);
      } finally {
        submittingRef.current = false;
      }
      return;
    }

    const slashInvocation = parseBuiltinSlashInvocation(text);
    if (slashInvocation) {
      submittingRef.current = true;
      slashExecutingRef.current = true;
      dispatch({ type: "set_draft", draft: "" });
      try {
        switch (slashInvocation.command) {
          case "new": await createSession(); return;
          case "name": {
            const title = slashInvocation.args.trim();
            if (!title) { pushToast("Usage: /name <title>", "warning"); return; }
            if (stateRef.current.activeSessionId) await renameSession(stateRef.current.activeSessionId, title);
            return;
          }
          case "compact": await compactSession(slashInvocation.args || undefined); return;
          case "fork": await openForkModal(); return;
          case "clone": await cloneCurrentSession(); return;
          case "tree": await openHistoryTree(); return;
          case "export": await exportSessionHtml(parseOptionalPathArg(slashInvocation.args)); return;
          case "session": openSettingsModal("stats"); return;
          case "copy": await copyLastAssistantText(); return;
          case "model": {
            const arg = slashInvocation.args.trim();
            if (!arg) { await cycleModel(); return; }
            const matched = matchModelOption(stateRef.current.models, arg);
            if (matched) await selectModel(matched.provider, matched.modelId);
            else pushToast(`No model matching "${arg}".`, "warning");
            return;
          }
          case "thinking": {
            const arg = slashInvocation.args.trim().toLowerCase();
            if (!arg) { await cycleThinkingLevel(); return; }
            if (isThinkingLevel(arg)) await selectThinkingLevel(arg);
            else pushToast(`Invalid thinking level "${slashInvocation.args.trim()}". Use off, minimal, low, medium, high, or xhigh.`, "warning");
            return;
          }
          case "settings": openSettingsModal("behavior"); return;
          default: {
            const _exhaustive: never = slashInvocation.command;
            return _exhaustive;
          }
        }
      } finally {
        slashExecutingRef.current = false;
        submittingRef.current = false;
      }
    }

    if (!stateRef.current.selectedModel || stateRef.current.models.length === 0) {
      pushToast("Configure a provider and model in Provider Settings before sending a message.", "warning");
      return;
    }

    submittingRef.current = true;
    const optimisticMsg: PiChatMessage = {
      id: nextClientId("local"),
      role: "user",
      content: text,
      timestamp: nowTimeLabel(),
      attachments: attachments.length > 0 ? attachments : undefined,
    };
    dispatch({ type: "prompt_submitted", message: optimisticMsg, nowMs: Date.now() });
    try {
      await tauriApi.sendPrompt(
        text,
        attachments,
        { projectId: stateRef.current.activeProjectId, sessionId: stateRef.current.activeSessionId },
        gen
      );
    } catch (err: unknown) {
      dispatch({ type: "prompt_failed", generation: gen, messageId: optimisticMsg.id, composerEdit, draft: prevDraft, attachments, nowMs: Date.now() });
      if (stateRef.current.generation === gen) {
        notify(`Failed to send prompt: ${formatErrorMessage(err)}`, "error");
      }
    } finally {
      submittingRef.current = false;
    }
  }, [
    runBash, createSession, renameSession, compactSession, openForkModal, cloneCurrentSession,
    openHistoryTree, exportSessionHtml, openSettingsModal, copyLastAssistantText, cycleModel,
    selectModel, cycleThinkingLevel, selectThinkingLevel, pushToast, notify,
  ]);

  const mutateProvider = useCallback(
    async (mutate: () => Promise<unknown>, successMsg: string, errorPrefix: string, deletedProviderId?: string) => {
      const reqId = ++providerRequestIdRef.current;
      try {
        await mutate();
        const [list, refreshed] = await Promise.all([
          tauriApi.listProviders(),
          tauriApi.isDesktop() ? null : tauriApi.bootstrapPiWorkspace().catch(() => null),
        ]);
        if (reqId === providerRequestIdRef.current) {
          if (deletedProviderId && !list.some((p) => p.id === deletedProviderId)) {
            const cached = settingTrackerRef.current.getConfirmed<ModelOption>("model");
            if (cached?.provider === deletedProviderId) settingTrackerRef.current.deleteKey("model");
          }
          dispatch({ type: "providers_updated", providers: list, refreshedModels: refreshed?.models, deletedProviderId });
          notify(successMsg);
        }
      } catch (err: unknown) {
        if (reqId === providerRequestIdRef.current) notify(`${errorPrefix}: ${formatErrorMessage(err)}`, "error");
        throw err;
      }
    },
    [notify]
  );

  const upsertProvider = useCallback(
    (input: ProviderProfileInput) => mutateProvider(() => tauriApi.upsertProvider(input), `Saved provider "${input.name}"`, "Failed to save provider"),
    [mutateProvider]
  );

  const deleteProvider = useCallback(
    (id: string) => mutateProvider(() => tauriApi.deleteProvider(id), `Deleted provider "${id}"`, "Failed to delete provider", id),
    [mutateProvider]
  );

  const respondExtensionDialog = useCallback(
    async (dialogId: string, answer: ExtensionUiAnswer) => {
      const gen = stateRef.current.generation;
      try {
        await tauriApi.respondExtensionUi(dialogId, answer, gen);
      } catch (err: unknown) {
        notify(`Failed to send dialog response: ${formatErrorMessage(err)}`, "error");
      } finally {
        dispatch({ type: "shift_extension_dialog", dialogId });
      }
    },
    [notify]
  );

  const projectSessions = useMemo(
    () => (state.activeProjectId ? state.sessions.filter((s) => s.projectId === state.activeProjectId) : state.sessions),
    [state.sessions, state.activeProjectId]
  );

  const activeSession = useMemo(
    () => state.sessions.find((s) => s.id === state.activeSessionId) ?? null,
    [state.sessions, state.activeSessionId]
  );

  const toggleTheme = useCallback(() => dispatch({ type: "toggle_theme" }), []);
  const setDraft = useCallback((draft: string) => dispatch({ type: "set_draft", draft }), []);
  const recallUpAction = useCallback(() => dispatch({ type: "recall_up" }), []);
  const recallDownAction = useCallback(() => dispatch({ type: "recall_down" }), []);
  const addAttachment = useCallback((attachment: PendingAttachment) => dispatch({ type: "add_attachment", attachment }), []);
  const removeAttachment = useCallback((idOrFilename: string) => dispatch({ type: "remove_attachment", id: idOrFilename, filename: idOrFilename }), []);
  const dismissSnackbar = useCallback((id: string) => dispatch({ type: "dismiss_snackbar", id }), []);
  const dismissWidget = useCallback((id: string) => dispatch({ type: "dismiss_widget", id }), []);

  const setUiSettings = useCallback(
    async (patch: Partial<UiSettings>) => {
      const current: UiSettings = {
        autoBackgroundAfterSecs: stateRef.current.autoBackgroundAfterSecs,
        thinkingDisplayMode: stateRef.current.thinkingDisplayMode,
      };
      const next: UiSettings = {
        autoBackgroundAfterSecs:
          patch.autoBackgroundAfterSecs ?? current.autoBackgroundAfterSecs,
        thinkingDisplayMode:
          patch.thinkingDisplayMode ?? current.thinkingDisplayMode,
      };
      const reqId = uiSettingsTrackerRef.current.begin("uiSettings", current);
      dispatch({ type: "set_ui_settings", settings: next });
      try {
        const activeProject = stateRef.current.projects.find((item) => item.id === stateRef.current.activeProjectId);
        const saved = await tauriApi.setUiSettings(next, activeProject?.path ?? null);
        const { isLatest } = uiSettingsTrackerRef.current.confirm("uiSettings", reqId, saved);
        if (isLatest) dispatch({ type: "set_ui_settings", settings: saved });
      } catch (err: unknown) {
        const { isLatest, rollbackValue } = uiSettingsTrackerRef.current.reject<UiSettings>("uiSettings", reqId);
        if (isLatest) {
          if (rollbackValue) dispatch({ type: "set_ui_settings", settings: rollbackValue });
          notify(`Failed to save UI settings: ${formatErrorMessage(err)}`, "error");
        }
      }
    },
    [notify]
  );

  const toggleThinkingExpanded = useCallback(
    (messageId: string) => dispatch({ type: "toggle_thinking_expanded", messageId }),
    []
  );

  const openSubagentTab = useCallback(
    (args: {
      readonly taskId: string;
      readonly parentSessionId?: string;
      readonly title: string;
      readonly status: SubagentStatus;
      readonly repoPath?: string | null;
    }) => {
      dispatch({
        type: "open_subagent_tab",
        taskId: args.taskId,
        parentSessionId: args.parentSessionId ?? stateRef.current.activeSessionId,
        title: args.title,
        status: args.status,
        repoPath: args.repoPath,
      });
    },
    []
  );

  const selectTab = useCallback((tabId: string) => {
    const current = stateRef.current;
    const matched = current.openTabs.find((tab) => workspaceTabId(tab) === tabId);
    if (!matched) return;
    if (matched.kind === "main" && matched.sessionId !== current.activeSessionId) {
      const targetSession = current.sessions.find((s) => s.id === matched.sessionId);
      if (targetSession) {
        void switchSession(targetSession);
        return;
      }
    }
    dispatch({ type: "select_tab", tabId });
  }, [switchSession]);

  const closeTab = useCallback(async (tabId: string) => {
    const current = stateRef.current;
    const next = computeCloseTabState(current.openTabs, current.activeTabId, tabId);
    if (!next) return;
    if (current.activeTabId === tabId) {
      const nextActiveTab = next.openTabs.find((tab) => workspaceTabId(tab) === next.activeTabId);
      if (nextActiveTab?.kind === "main" && nextActiveTab.sessionId !== current.activeSessionId) {
        const targetSession = current.sessions.find((s) => s.id === nextActiveTab.sessionId);
        if (!targetSession) return;
        const switched = await switchSession(targetSession);
        if (!switched || stateRef.current.activeSessionId !== targetSession.id) return;
      }
    }
    dispatch({ type: "close_tab", tabId });
  }, [switchSession]);

  const actions = useMemo(
    () => ({
      toggleTheme,
      retryBootstrap,
      discardInterruptedRestore,
      selectProject,
      pickAndAddProject,
      addProject,
      removeProject,
      switchSession,
      createSession,
      renameSession,
      archiveSession,
      deleteSession,
      openHistoryTree,
      openForkModal,
      openProvidersModal,
      closeModal,
      forkAtEntry,
      cloneCurrentSession,
      exportSessionHtml,
      compactSession,
      setDraft,
      recallUp: recallUpAction,
      recallDown: recallDownAction,
      addAttachment,
      removeAttachment,
      sendPrompt,
      steerPrompt,
      followUpPrompt,
      clearQueue,
      abortTurn,
      abortRetry,
      selectModel,
      selectThinkingLevel,
      upsertProvider,
      deleteProvider,
      respondExtensionDialog,
      runBash,
      abortBash,
      refreshSessionStats,
      setAutoCompaction,
      setAutoRetry,
      setSteeringMode,
      setFollowUpMode,
      cycleModel,
      cycleThinkingLevel,
      revertTurn,
      redoRevert,
      copyFullChat,
      copyLastAssistantText,
      notify,
      dismissToast,
      openSettingsModal,
      closeSettingsModal,
      consumeEditorPrefill,
      dismissSnackbar,
      dismissWidget,
      setUiSettings,
      toggleThinkingExpanded,
      openSubagentTab,
      selectTab,
      closeTab,
    }),
    [
      toggleTheme,
      retryBootstrap,
      discardInterruptedRestore,
      selectProject,
      pickAndAddProject,
      addProject,
      removeProject,
      switchSession,
      createSession,
      renameSession,
      archiveSession,
      deleteSession,
      openHistoryTree,
      openForkModal,
      openProvidersModal,
      closeModal,
      forkAtEntry,
      cloneCurrentSession,
      exportSessionHtml,
      compactSession,
      setDraft,
      recallUpAction,
      recallDownAction,
      addAttachment,
      removeAttachment,
      sendPrompt,
      steerPrompt,
      followUpPrompt,
      clearQueue,
      abortTurn,
      abortRetry,
      selectModel,
      selectThinkingLevel,
      upsertProvider,
      deleteProvider,
      respondExtensionDialog,
      runBash,
      abortBash,
      refreshSessionStats,
      setAutoCompaction,
      setAutoRetry,
      setSteeringMode,
      setFollowUpMode,
      cycleModel,
      cycleThinkingLevel,
      revertTurn,
      redoRevert,
      copyFullChat,
      copyLastAssistantText,
      notify,
      dismissToast,
      openSettingsModal,
      closeSettingsModal,
      consumeEditorPrefill,
      dismissSnackbar,
      dismissWidget,
      setUiSettings,
      toggleThinkingExpanded,
      openSubagentTab,
      selectTab,
      closeTab,
    ]
  );

  return {
    state,
    projectSessions,
    activeSession,
    actions,
  };
}
