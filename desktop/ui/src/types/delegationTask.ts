import type { DelegationResult } from "./delegation";
import type { SpawnSubagentRequest, SubagentBudget, SubagentTaskItem } from "./verity";

export function appendMissingDelegations(
  current: readonly SubagentTaskItem[],
  loaded: readonly SubagentTaskItem[],
): SubagentTaskItem[] {
  const ids = new Set(current.map(task => task.taskId));
  return [...current, ...loaded.filter(task => !ids.has(task.taskId))];
}

function firstPositive(...values: ReadonlyArray<number | null | undefined>): number {
  for (const v of values) {
    if (typeof v === "number" && Number.isFinite(v) && v > 0) return v;
  }
  return 0;
}

export function delegationTask(
  result: DelegationResult,
  request?: SpawnSubagentRequest,
  previousBudget?: SubagentBudget | null,
): SubagentTaskItem {
  return {
    taskId: result.task_id, goal: request?.goal ?? result.task_id, mode: result.mode,
    status: result.lifecycle === "running"
      ? "running"
      : result.lifecycle === "timed_out"
        ? "timed_out"
        : result.lifecycle === "completed" &&
            (result.mode === "audit" || result.mode === "unchecked" || result.checking === "passed")
          ? "completed"
          : "failed",
    verifier: null, worktreePath: result.worktree_path,
    writeScope: request && request.mode.kind !== "audit" ? request.mode.write_scope : [],
    budget: {
      toolCallsUsed: result.tool_calls,
      toolCallsLimit: firstPositive(result.limits?.max_tool_calls, request?.maxToolCalls, previousBudget?.toolCallsLimit),
      wallClockSecsUsed: result.elapsed_ms / 1000,
      wallClockSecsLimit: firstPositive(result.limits?.timeout_secs, request?.timeoutSecs, previousBudget?.wallClockSecsLimit),
    },
    result,
  };
}
