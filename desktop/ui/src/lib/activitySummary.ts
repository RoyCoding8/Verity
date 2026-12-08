import type { PiTurnStep } from "../types/pi";
import { formatDurationSecs } from "../types/verity";

export interface ActivitySummary {
  readonly label: string;
  readonly hasError: boolean;
  readonly failedCount: number;
  readonly counts: {
    readonly thinking: number;
    readonly commands: number;
    readonly reads: number;
    readonly edits: number;
    readonly searches: number;
    readonly agents: number;
    readonly other: Readonly<Record<string, number>>;
  };
}

function formatCompactDuration(durationMs: number): string {
  const secs = durationMs / 1000;
  if (secs < 10) {
    const rounded = Math.max(0.1, Math.round(secs * 10) / 10);
    return Number.isInteger(rounded) ? `${rounded}s` : `${rounded.toFixed(1)}s`;
  }
  if (secs < 60) {
    return `${Math.round(secs)}s`;
  }
  return formatDurationSecs(secs);
}

type ToolBucket = "commands" | "reads" | "edits" | "searches" | "agents" | "other";

function classifyToolBucket(toolName: string): ToolBucket {
  const normalized = toolName.trim().toLowerCase();
  if (
    normalized === "bash" ||
    normalized === "shell" ||
    normalized === "ctx_execute" ||
    normalized === "run_command" ||
    normalized === "exec"
  ) {
    return "commands";
  }
  if (normalized === "read" || normalized === "read_file" || normalized === "view_file") {
    return "reads";
  }
  if (
    normalized === "edit" ||
    normalized === "write" ||
    normalized === "edit_file" ||
    normalized === "write_file" ||
    normalized === "multi_edit" ||
    normalized === "patch"
  ) {
    return "edits";
  }
  if (
    normalized === "grep" ||
    normalized === "find" ||
    normalized === "glob" ||
    normalized === "search" ||
    normalized === "rg" ||
    normalized === "ripgrep" ||
    normalized === "ctx_search"
  ) {
    return "searches";
  }
  if (normalized === "verity_delegate" || normalized.includes("delegate") || normalized.includes("subagent")) {
    return "agents";
  }
  return "other";
}

export function summarizeActivitySteps(
  steps: readonly PiTurnStep[],
  durationMs?: number | null,
  stopped = false
): ActivitySummary {
  let thinking = 0;
  let thinkingDurationMs = 0;
  let hasThinkingDuration = false;
  let commands = 0;
  let reads = 0;
  let edits = 0;
  let searches = 0;
  let agents = 0;
  let failedCount = 0;
  const other: Record<string, number> = {};

  for (const step of steps) {
    if (step.kind === "thinking") {
      thinking += 1;
      if (typeof step.durationMs === "number" && Number.isFinite(step.durationMs) && step.durationMs >= 0) {
        thinkingDurationMs += step.durationMs;
        hasThinkingDuration = true;
      }
      continue;
    }
    if (step.kind !== "tool_call") continue;
    if (step.tool.status === "error") {
      failedCount += 1;
    }
    const bucket = classifyToolBucket(step.tool.name);
    switch (bucket) {
      case "commands":
        commands += 1;
        break;
      case "reads":
        reads += 1;
        break;
      case "edits":
        edits += 1;
        break;
      case "searches":
        searches += 1;
        break;
      case "agents":
        agents += 1;
        break;
      case "other": {
        const key = step.tool.name.trim() || "tool";
        other[key] = (other[key] ?? 0) + 1;
        break;
      }
    }
  }

  const otherTotal = Object.values(other).reduce((acc, n) => acc + n, 0);
  const totalTools = commands + reads + edits + searches + agents + otherTotal;
  const validDuration =
    typeof durationMs === "number" && Number.isFinite(durationMs) && durationMs >= 0
      ? durationMs
      : null;

  let lead: string;
  if (stopped) {
    lead = validDuration !== null ? `Stopped after ${formatCompactDuration(validDuration)}` : "Stopped";
  } else if (thinking > 0 && totalTools === 0) {
    const thinkMs = validDuration ?? (hasThinkingDuration ? thinkingDurationMs : null);
    lead = thinkMs !== null ? `Thought for ${formatCompactDuration(thinkMs)}` : "Thought";
  } else if (validDuration !== null) {
    lead = `Worked for ${formatCompactDuration(validDuration)}`;
  } else if (thinking > 0 && hasThinkingDuration) {
    lead = `Thought for ${formatCompactDuration(thinkingDurationMs)}`;
  } else {
    lead = "Worked";
  }

  const phrases: string[] = [lead];
  if (commands > 0) phrases.push(`${commands} ${commands === 1 ? "command" : "commands"}`);
  if (reads > 0) phrases.push(`${reads} ${reads === 1 ? "read" : "reads"}`);
  if (edits > 0) phrases.push(`${edits} ${edits === 1 ? "edit" : "edits"}`);
  if (searches > 0) phrases.push(`${searches} ${searches === 1 ? "search" : "searches"}`);
  if (agents > 0) phrases.push(`${agents} ${agents === 1 ? "agent" : "agents"}`);
  if (otherTotal > 0) phrases.push(`${otherTotal} ${otherTotal === 1 ? "tool" : "tools"}`);
  if (failedCount > 0) {
    phrases.push(`${failedCount} failed`);
  }

  return {
    label: phrases.join(" · "),
    hasError: failedCount > 0,
    failedCount,
    counts: {
      thinking,
      commands,
      reads,
      edits,
      searches,
      agents,
      other,
    },
  };
}
