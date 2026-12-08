import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  tauriApi,
  type ModelOption,
  type ThinkingLevel,
  type TrackedDelegationSummary,
} from "../api/tauri";
import type { DelegationResult } from "../types/delegation";
import { appendMissingDelegations, delegationTask } from "../types/delegationTask";
import {
  parseVerdictStatus,
  type HandoffView,
  type MergeQueueEntry,
  type SpawnSubagentRequest,
  type SubagentBudget,
  type SubagentTaskItem,
} from "../types/verity";

export interface UseDelegationWorkspaceParams {
  readonly desktopRuntime: boolean;
  readonly activeProjectPath: string | null;
  readonly activeSessionId?: string | null;
  readonly generation: string;
  readonly isStreaming: boolean;
  readonly selectedModel: ModelOption | null;
  readonly thinkingLevel: ThinkingLevel;
  readonly onSpecApproved?: () => void;
}

export function revokeSpecApproval(
  approvedIds: Readonly<Record<string, boolean>>,
  mergeEntries: readonly MergeQueueEntry[],
  taskId: string
): {
  readonly approvedIds: Record<string, boolean>;
  readonly mergeEntries: MergeQueueEntry[];
} {
  const nextApproved = { ...approvedIds };
  delete nextApproved[taskId];
  const nextEntries = mergeEntries.filter(
    (entry) => entry.taskId !== taskId || entry.mergeState === "merged"
  );
  return { approvedIds: nextApproved, mergeEntries: nextEntries };
}

export function delegationIdentityKey(
  repoPath: string | null | undefined,
  taskId: string
): string {
  const normalizedRepo = (repoPath ?? "").trim();
  return normalizedRepo ? `${normalizedRepo}::${taskId}` : taskId;
}

export function findDelegationBySelection(
  subagents: readonly SubagentTaskItem[],
  selectionKey: string | null
): SubagentTaskItem | null {
  if (!selectionKey) return null;
  return (
    subagents.find((t) => delegationIdentityKey(t.repoPath, t.taskId) === selectionKey) ??
    subagents.find((t) => t.taskId === selectionKey) ??
    null
  );
}

export interface PolledRepoDelegationBatch {
  readonly repoPath: string;
  readonly results: readonly DelegationResult[];
  readonly links: Readonly<Record<string, string>>;
}

export function mergePolledDelegations(
  batches: readonly PolledRepoDelegationBatch[]
): {
  readonly entries: readonly { readonly key: string; readonly repoPath: string; readonly result: DelegationResult }[];
  readonly resultsByKey: ReadonlyMap<string, DelegationResult>;
  readonly linksByKey: ReadonlyMap<string, string>;
} {
  const entryMap = new Map<string, { readonly key: string; readonly repoPath: string; readonly result: DelegationResult }>();
  const resultsByKey = new Map<string, DelegationResult>();
  const linksByKey = new Map<string, string>();
  for (const batch of batches) {
    for (const [taskId, parentSessionId] of Object.entries(batch.links)) {
      linksByKey.set(delegationIdentityKey(batch.repoPath, taskId), parentSessionId);
    }
    for (const res of batch.results) {
      const key = delegationIdentityKey(batch.repoPath, res.task_id);
      const existing = resultsByKey.get(key);
      if (!existing || (existing.lifecycle === "running" && res.lifecycle !== "running")) {
        resultsByKey.set(key, res);
        entryMap.set(key, { key, repoPath: batch.repoPath, result: res });
      }
    }
  }
  return { entries: Array.from(entryMap.values()), resultsByKey, linksByKey };
}

export function resolveDelegationRepoPath(
  taskId: string,
  subagents: readonly SubagentTaskItem[],
  tracked: readonly TrackedDelegationSummary[],
  activeProjectPath: string | null,
  explicitRepoPath?: string | null
): string | null {
  const matchingSubagents = subagents.filter((task) => task.taskId === taskId);
  const activeSubagent = activeProjectPath
    ? matchingSubagents.find((task) => task.repoPath === activeProjectPath)
    : undefined;
  const matchingTracked = tracked.filter((item) => item.task_id === taskId);
  const activeTracked = activeProjectPath
    ? matchingTracked.find((item) => item.repo_path === activeProjectPath)
    : undefined;
  const candidate =
    explicitRepoPath ??
    activeSubagent?.repoPath ??
    matchingSubagents[0]?.repoPath ??
    activeTracked?.repo_path ??
    matchingTracked[0]?.repo_path ??
    activeProjectPath;
  return candidate && candidate.trim().length > 0 ? candidate : null;
}

function launchingPlaceholderTask(tracked: TrackedDelegationSummary): SubagentTaskItem {
  const placeholderResult: DelegationResult = {
    schema_version: 1,
    task_id: tracked.task_id,
    mode: "audit",
    lifecycle: "running",
    checking: "pending",
    phase: tracked.launch_finished ? "running" : "launching",
    reason: tracked.launch_finished
      ? "Subagent running (waiting for first result snapshot)."
      : "Launching subagent…",
    provider: "",
    model: "",
    thinking: null,
    worktree_path: null,
    base_commit: null,
    candidate_commit: null,
    checked_commit: null,
    request_digest: "0".repeat(64),
    checks: [],
    evidence: [],
    summary: "",
    elapsed_ms: 0,
    tool_calls: 0,
    cleaned_up: false,
    claim_limits: [],
  };
  return { ...delegationTask(placeholderResult), repoPath: tracked.repo_path || null };
}

function mergeTrackedIntoSubagents(
  previous: readonly SubagentTaskItem[],
  tracked: readonly TrackedDelegationSummary[]
): SubagentTaskItem[] {
  if (tracked.length === 0) return [...previous];
  const next = [...previous];
  for (const item of tracked) {
    const key = delegationIdentityKey(item.repo_path, item.task_id);
    if (!next.some((existing) => delegationIdentityKey(existing.repoPath, existing.taskId) === key)) {
      next.unshift(launchingPlaceholderTask(item));
    }
  }
  return next;
}

export function useDelegationWorkspace({
  desktopRuntime,
  activeProjectPath,
  activeSessionId = null,
  generation,
  isStreaming,
  selectedModel,
  thinkingLevel,
  onSpecApproved,
}: UseDelegationWorkspaceParams) {
  const [subagents, setSubagents] = useState<SubagentTaskItem[]>([]);
  const subagentsRef = useRef<readonly SubagentTaskItem[]>([]);
  subagentsRef.current = subagents;
  const [trackedDelegations, setTrackedDelegations] = useState<readonly TrackedDelegationSummary[]>([]);
  const trackedDelegationsRef = useRef<readonly TrackedDelegationSummary[]>([]);
  trackedDelegationsRef.current = trackedDelegations;

  const pollInFlightRef = useRef(false);
  const pollDirtyRef = useRef(false);
  const cleanupsDuringPollRef = useRef<Set<string>>(new Set());
  const manualParentsRef = useRef<Map<string, string>>(new Map());
  const localLimitsRef = useRef<Map<string, SubagentBudget>>(new Map());
  const latestRefreshRef = useRef<(() => Promise<void>) | null>(null);
  const generationRef = useRef(generation);
  generationRef.current = generation;

  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const [approvedIds, setApprovedIds] = useState<Record<string, boolean>>({});
  const [mergeEntries, setMergeEntries] = useState<MergeQueueEntry[]>([]);
  const [rawLogLines, setRawLogLines] = useState<string[]>([]);
  const [spawning, setSpawning] = useState(false);
  const [manualTask, setManualTask] = useState<{ taskId: string; repoPath: string } | null>(null);
  const [cancellingManual, setCancellingManual] = useState(false);
  const [shellError, setShellError] = useState<string | null>(null);

  const refreshRunLog = useCallback(async () => {
    if (!desktopRuntime || !activeProjectPath) return;
    try {
      const logs = await tauriApi.listRunLog(activeProjectPath);
      setRawLogLines((previous) => [...new Set([...previous, ...logs])]);
    } catch {
    }
  }, [desktopRuntime, activeProjectPath]);

  useEffect(() => {
    if (!desktopRuntime) return;
    let cancelled = false;
    void tauriApi
      .listTrackedDelegations()
      .then((tracked) => {
        if (cancelled) return;
        trackedDelegationsRef.current = tracked;
        setTrackedDelegations(tracked);
        if (tracked.length > 0) {
          setSubagents((previous) => mergeTrackedIntoSubagents(previous, tracked));
          setSelectedTaskId((previous) => previous ?? (tracked[0] ? delegationIdentityKey(tracked[0].repo_path, tracked[0].task_id) : null));
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [desktopRuntime, activeProjectPath]);

  useEffect(() => {
    if (!desktopRuntime || !activeProjectPath) return;
    let cancelled = false;
    Promise.all([
      tauriApi.listHandoffs(activeProjectPath),
      tauriApi.listRunLog(activeProjectPath).catch(() => []),
    ])
      .then(([handoffs, logs]) => {
        if (cancelled) return;
        const mapped: SubagentTaskItem[] = handoffs.map((h) => ({
          taskId: h.task_id,
          goal: `Write task ${h.task_id}`,
          repoPath: activeProjectPath,
          mode: "formal",
          status: "awaiting_spec_review",
          verifier: h.verifier === "lean" ? "lean" : "kani",
          worktreePath: null,
          writeScope: [...h.changed_paths],
          budget: null,
          handoff: {
            ...h,
            verifier: h.verifier === "lean" ? "lean" : "kani",
            changed_paths: [...h.changed_paths],
            hygiene_violations: [...h.hygiene_violations],
            verdict: { ...h.verdict, status: parseVerdictStatus(h.verdict.status) },
          },
        }));
        setSubagents((previous) => appendMissingDelegations(previous, mapped));
        setSelectedTaskId((previous) => previous ?? (mapped[0] ? delegationIdentityKey(mapped[0].repoPath, mapped[0].taskId) : null));
        setRawLogLines((previous) => [...new Set([...previous, ...logs])]);
      })
      .catch((error) => {
        if (!cancelled) setShellError(`Cannot load delegation review: ${String(error)}`);
      });
    return () => {
      cancelled = true;
    };
  }, [desktopRuntime, activeProjectPath]);

  const watchingDelegations =
    spawning ||
    isStreaming ||
    trackedDelegations.length > 0 ||
    subagents.some((task) => task.status === "running");

  useEffect(() => {
    if (!desktopRuntime || (!activeProjectPath && trackedDelegationsRef.current.length === 0)) return;
    let cancelled = false;
    async function refresh() {
      if (cancelled) return;
      const repoPaths = Array.from(
        new Set(
          [
            activeProjectPath,
            ...trackedDelegationsRef.current.map((item) => item.repo_path),
          ].filter((p): p is string => typeof p === "string" && p.trim().length > 0)
        )
      );
      if (repoPaths.length === 0) return;
      if (pollInFlightRef.current) {
        pollDirtyRef.current = true;
        return;
      }
      pollInFlightRef.current = true;
      pollDirtyRef.current = false;
      const confirmedCleanups = new Set<string>();
      cleanupsDuringPollRef.current = confirmedCleanups;
      try {
        const repoResponses = await Promise.all(
          repoPaths.map(async (repoPath) => {
            try {
              const [repoResults, repoLinks] = await Promise.all([
                tauriApi.listDelegationResults(repoPath),
                tauriApi.listSessionLinks(repoPath).catch(() => ({} as Record<string, string>)),
              ]);
              return { ok: true as const, repoPath, results: repoResults, links: repoLinks };
            } catch (error) {
              return { ok: false as const, error };
            }
          })
        );
        if (cancelled) return;

        const succeeded = repoResponses.filter((r) => r.ok);
        if (succeeded.length === 0) {
          const firstFailure = repoResponses.find((r) => !r.ok);
          if (firstFailure && !firstFailure.ok) {
            setShellError(`Cannot refresh delegation results: ${String(firstFailure.error)}`);
          }
          return;
        }

        const { entries, resultsByKey, linksByKey } = mergePolledDelegations(succeeded);
        const liveTracked = trackedDelegationsRef.current;
        const newlyCompleted = entries.some(({ key, result }) => {
          if (result.lifecycle === "running") return false;
          const prev = subagentsRef.current.find(
            (task) => delegationIdentityKey(task.repoPath ?? activeProjectPath, task.taskId) === key
          );
          return !prev || prev.status === "running" || prev.result?.lifecycle === "running";
        });

        setSubagents((previous) => {
          const current = entries.map(({ key, repoPath, result }) => {
            const old = previous.find(
              (task) =>
                delegationIdentityKey(task.repoPath ?? activeProjectPath, task.taskId) === key ||
                (!task.repoPath && task.taskId === result.task_id && repoPath === activeProjectPath)
            );
            const parentSessionId =
              linksByKey.get(key) ??
              old?.parentSessionId ??
              manualParentsRef.current.get(key) ??
              null;
            const knownBudget = old?.budget ?? localLimitsRef.current.get(key) ?? null;
            if (old && confirmedCleanups.has(key)) return { ...old, parentSessionId, repoPath };
            if (old?.result && old.result.lifecycle !== "running" && result.lifecycle === "running") {
              return { ...old, parentSessionId, repoPath };
            }
            const projected = delegationTask(result, undefined, knownBudget);
            if (projected.budget && (projected.budget.toolCallsLimit > 0 || projected.budget.wallClockSecsLimit > 0)) {
              localLimitsRef.current.set(key, projected.budget);
            }
            return { ...projected, goal: old?.goal ?? result.task_id, parentSessionId, repoPath };
          });
          const launching: SubagentTaskItem[] = [];
          for (const tracked of liveTracked) {
            const trackedKey = delegationIdentityKey(tracked.repo_path || activeProjectPath, tracked.task_id);
            if (resultsByKey.has(trackedKey)) continue;
            const existing = previous.find(
              (task) => delegationIdentityKey(task.repoPath ?? activeProjectPath, task.taskId) === trackedKey
            );
            launching.push(
              existing
                ? { ...existing, repoPath: existing.repoPath ?? (tracked.repo_path || null) }
                : launchingPlaceholderTask(tracked)
            );
          }
          return [
            ...launching,
            ...current,
            ...previous.filter((task) => {
              const key = delegationIdentityKey(task.repoPath ?? activeProjectPath, task.taskId);
              return (
                Boolean(task.handoff) &&
                !resultsByKey.has(key) &&
                !liveTracked.some(
                  (tracked) => delegationIdentityKey(tracked.repo_path || activeProjectPath, tracked.task_id) === key
                )
              );
            }),
          ];
        });
        setSelectedTaskId((previous) => previous ?? (entries[0] ? entries[0].key : liveTracked[0] ? delegationIdentityKey(liveTracked[0].repo_path, liveTracked[0].task_id) : null));
        if (newlyCompleted) {
          void refreshRunLog();
        }
      } catch (error) {
        if (!cancelled) setShellError(`Cannot refresh delegation results: ${String(error)}`);
      } finally {
        pollInFlightRef.current = false;
        if (cleanupsDuringPollRef.current === confirmedCleanups) {
          cleanupsDuringPollRef.current = new Set();
        }
        if (pollDirtyRef.current) {
          pollDirtyRef.current = false;
          void latestRefreshRef.current?.();
        }
      }
    }
    latestRefreshRef.current = refresh;
    void refresh();
    const timer = watchingDelegations ? window.setInterval(() => void refresh(), 1000) : undefined;
    const listening = tauriApi.listenPiEvents((event, eventGeneration) => {
      if (eventGeneration !== undefined && eventGeneration !== generationRef.current) return;
      if (event.type === "delegations_changed") {
        trackedDelegationsRef.current = event.delegations;
        setTrackedDelegations(event.delegations);
        if (event.delegations.length > 0) {
          setSubagents((previous) => mergeTrackedIntoSubagents(previous, event.delegations));
          setSelectedTaskId((previous) => previous ?? (event.delegations[0] ? delegationIdentityKey(event.delegations[0].repo_path, event.delegations[0].task_id) : null));
        }
        void refresh();
        return;
      }
      if (event.type === "message_end" && event.custom_type === "verity-subagent-complete") {
        void refresh();
        void refreshRunLog();
        return;
      }
      if (
        event.type === "agent_settled" ||
        event.type === "tool_execution_end" ||
        (event.type === "tool_execution_start" && event.tool_name === "verity_delegate")
      ) {
        void refresh();
      }
    });
    return () => {
      cancelled = true;
      if (latestRefreshRef.current === refresh) {
        latestRefreshRef.current = null;
      }
      window.clearInterval(timer);
      void listening.then((unlisten) => unlisten()).catch(() => {});
    };
  }, [desktopRuntime, activeProjectPath, watchingDelegations, refreshRunLog]);

  const selectedTask = useMemo(
    () => findDelegationBySelection(subagents, selectedTaskId),
    [subagents, selectedTaskId]
  );

  const pendingHandoffCount = useMemo(
    () => subagents.filter((t) => t.status === "awaiting_spec_review").length,
    [subagents]
  );

  const handleSpawnSubagent = useCallback(
    async (req: SpawnSubagentRequest) => {
      setSpawning(true);
      setShellError(null);
      try {
        if (!activeProjectPath) throw new Error("Select a project before delegation");
        if (!desktopRuntime) {
          throw new Error("Native delegation is unavailable in browser preview. No worker or checker ran.");
        }
        if (!selectedModel) {
          throw new Error("Configure a provider and model before delegating.");
        }
        const ownerSessionId = activeSessionId && activeSessionId.trim().length > 0 ? activeSessionId : null;
        if (ownerSessionId) {
          manualParentsRef.current.set(delegationIdentityKey(activeProjectPath, req.taskId), ownerSessionId);
        }
        localLimitsRef.current.set(delegationIdentityKey(activeProjectPath, req.taskId), {
          toolCallsUsed: 0,
          toolCallsLimit: req.maxToolCalls,
          wallClockSecsUsed: 0,
          wallClockSecsLimit: req.timeoutSecs,
        });
        setSelectedTaskId(delegationIdentityKey(activeProjectPath, req.taskId));
        setManualTask({ taskId: req.taskId, repoPath: activeProjectPath });
        setCancellingManual(false);
        const result = await tauriApi.delegate({
          repo_path: activeProjectPath,
          task_id: req.taskId,
          goal: req.goal,
          mode: req.mode,
          execution: {
            provider: selectedModel.provider,
            model: selectedModel.modelId,
            thinking: thinkingLevel,
            timeout_secs: req.timeoutSecs,
            max_tool_calls: req.maxToolCalls,
          },
        });
        const item: SubagentTaskItem = {
          ...delegationTask(result, req, localLimitsRef.current.get(delegationIdentityKey(activeProjectPath, req.taskId)) ?? null),
          parentSessionId: ownerSessionId,
          repoPath: activeProjectPath,
        };
        setSubagents((prev) => [item, ...prev.filter((t) => delegationIdentityKey(t.repoPath, t.taskId) !== delegationIdentityKey(item.repoPath, item.taskId))]);
        setSelectedTaskId(delegationIdentityKey(item.repoPath, item.taskId));
        setRawLogLines((prev) => [
          JSON.stringify({ task_id: result.task_id, kind: result.lifecycle, detail: result.reason }),
          ...prev,
        ]);
        void refreshRunLog();
      } catch (err: unknown) {
        const message = err instanceof Error ? err.message : String(err);
        setShellError(`Failed to spawn subagent: ${message}`);
      } finally {
        setSpawning(false);
        setManualTask(null);
      }
    },
    [activeProjectPath, activeSessionId, desktopRuntime, selectedModel, thinkingLevel, refreshRunLog]
  );

  const handleCancelManualTask = useCallback(async () => {
    if (!manualTask) return;
    setCancellingManual(true);
    try {
      await tauriApi.cancelDelegation(manualTask.repoPath, manualTask.taskId);
    } catch (error) {
      setShellError(`Cannot cancel task: ${String(error)}`);
      setCancellingManual(false);
    }
  }, [manualTask]);

  const handleCancelTask = useCallback(
    async (taskId: string, repoPath?: string | null) => {
      const targetRepoPath = resolveDelegationRepoPath(
        taskId,
        subagentsRef.current,
        trackedDelegationsRef.current,
        activeProjectPath,
        repoPath
      );
      if (!targetRepoPath) throw new Error("Select a project before cancellation");
      await tauriApi.cancelDelegation(targetRepoPath, taskId);
    },
    [activeProjectPath]
  );

  const handleCleanupTask = useCallback(
    async (taskId: string, expectedCandidate: string, repoPath?: string | null) => {
      const targetRepoPath = resolveDelegationRepoPath(
        taskId,
        subagentsRef.current,
        trackedDelegationsRef.current,
        activeProjectPath,
        repoPath
      );
      if (!targetRepoPath) throw new Error("Select a project before cleanup");
      const cleaned = await tauriApi.cleanupDelegation(targetRepoPath, taskId, expectedCandidate);
      const cleanedKey = delegationIdentityKey(targetRepoPath, cleaned.task_id);
      cleanupsDuringPollRef.current.add(cleanedKey);
      setSubagents((prev) =>
        prev.map((task) =>
          delegationIdentityKey(task.repoPath ?? activeProjectPath, task.taskId) === cleanedKey && task.result
            ? { ...task, result: cleaned }
            : task
        )
      );
    },
    [activeProjectPath]
  );

  const handleApproveSpec = useCallback(
    (handoff: HandoffView) => {
      setApprovedIds((prev) => ({ ...prev, [handoff.task_id]: true }));
      setSubagents((prev) =>
        prev.map((t) =>
          t.taskId === handoff.task_id ? { ...t, status: "approved_for_merge" } : t
        )
      );
      setMergeEntries((prev) => {
        if (prev.some((e) => e.taskId === handoff.task_id)) return prev;
        return [
          {
            taskId: handoff.task_id,
            targetRef: "HEAD",
            worktreePath:
              subagents.find((t) => t.taskId === handoff.task_id)?.worktreePath ??
              "Not recorded in legacy handoff",
            handoff,
            approvedDigest: handoff.spec_digest,
            mergeTree: { kind: "unchecked" },
            mergeState: "ready",
          },
          ...prev,
        ];
      });
      onSpecApproved?.();
    },
    [subagents, onSpecApproved]
  );

  const handleRejectSpec = useCallback((handoff: HandoffView, reason?: string) => {
    setApprovedIds((prev) => {
      if (!(handoff.task_id in prev)) return prev;
      const next = { ...prev };
      delete next[handoff.task_id];
      return next;
    });
    setMergeEntries((prev) =>
      prev.filter((entry) => entry.taskId !== handoff.task_id || entry.mergeState === "merged")
    );
    setSubagents((prev) =>
      prev.map((t) => (t.taskId === handoff.task_id ? { ...t, status: "rejected" } : t))
    );
    setRawLogLines((prev) => [
      JSON.stringify({
        task_id: handoff.task_id,
        kind: "rejected",
        detail: reason || "Spec rejected by reviewer",
      }),
      ...prev,
    ]);
  }, []);

  const handleTriggerMerge = useCallback(
    async (entry: MergeQueueEntry) => {
      const repoPath = activeProjectPath ?? ".";
      setMergeEntries((prev) =>
        prev.map((e) =>
          e.taskId === entry.taskId
            ? { ...e, mergeState: "merging", errorMessage: undefined }
            : e
        )
      );
      try {
        const res = await tauriApi.approveAndMergeHandoff({
          repoPath,
          taskId: entry.taskId,
          targetRef: entry.targetRef,
          approvedDigest: entry.approvedDigest,
        });
        setMergeEntries((prev) =>
          prev.map((e) =>
            e.taskId === entry.taskId
              ? {
                  ...e,
                  mergeState: res.status === "merged" ? "merged" : "conflict",
                  mergedCommit: res.commit ?? undefined,
                  alreadyMerged: res.already_merged,
                  errorMessage: undefined,
                  mergeTree:
                    res.conflicts.length > 0
                      ? { kind: "conflict", conflictedPaths: [...res.conflicts] }
                      : { kind: "clean" },
                }
              : e
          )
        );
        if (res.status === "merged") {
          setSubagents((prev) =>
            prev.map((t) => (t.taskId === entry.taskId ? { ...t, status: "merged" } : t))
          );
          setRawLogLines((prev) => [
            JSON.stringify({
              task_id: entry.taskId,
              kind: "merged",
              detail: res.commit ?? entry.approvedDigest,
            }),
            ...prev,
          ]);
        }
      } catch (err: unknown) {
        const message = err instanceof Error ? err.message : String(err);
        setMergeEntries((prev) =>
          prev.map((e) =>
            e.taskId === entry.taskId
              ? { ...e, mergeState: "error", errorMessage: message }
              : e
          )
        );
      }
    },
    [activeProjectPath]
  );

  const handleSessionDeleted = useCallback((sessionId: string, purgeUnlinked: boolean) => {
    setSubagents((prev) =>
      prev.filter((task) => {
        if (task.parentSessionId === sessionId) return false;
        if (purgeUnlinked && !task.parentSessionId) return false;
        return true;
      })
    );
    setSelectedTaskId(null);
    void latestRefreshRef.current?.();
  }, []);

  return {
    subagents,
    selectedTaskId,
    setSelectedTaskId,
    selectedTask,
    pendingHandoffCount,
    approvedIds,
    mergeEntries,
    rawLogLines,
    spawning,
    manualTask,
    cancellingManual,
    shellError,
    setShellError,
    handleSpawnSubagent,
    handleCancelManualTask,
    handleCancelTask,
    handleCleanupTask,
    handleSessionDeleted,
    refreshRunLog,
    handleApproveSpec,
    handleRejectSpec,
    handleTriggerMerge,
  };
}
