import { useEffect, useMemo, useRef, useState } from "react";
import { resolveContextUsage, type PiQueueMode, type PiSessionStats, type SlashOrSkillCommand } from "../../types/pi";
import {
  displaySlashName,
  mergeSlashCommands,
  normalizeCommandSource,
  sourceBadgeMeta,
} from "../../lib/slashCommands";
import {
  ChevronRightIcon,
  CpuIcon,
  RefreshIcon,
  SearchIcon,
  SparklesIcon,
  TerminalIcon,
} from "../Icons";
import { SegmentedControl, SwitchRow } from "./SettingsControls";

export interface SessionSkillsPaneProps {
  readonly autoCompactionEnabled: boolean;
  readonly autoRetryEnabled: boolean;
  readonly steeringMode: PiQueueMode;
  readonly followUpMode: PiQueueMode;
  readonly onToggleAutoCompaction: (enabled: boolean) => void;
  readonly onToggleAutoRetry: (enabled: boolean) => void;
  readonly onChangeSteeringMode: (mode: PiQueueMode) => void;
  readonly onChangeFollowUpMode: (mode: PiQueueMode) => void;
  readonly onCycleModel: () => void;
  readonly onCycleThinkingLevel: () => void;
  readonly stats: PiSessionStats | null;
  readonly statsLoading?: boolean;
  readonly onRefreshStats: () => void;
  readonly commands: readonly SlashOrSkillCommand[];
  readonly onInsertCommand: (commandText: string) => void;
  readonly onClose: () => void;
}

type CommandSourceFilter = "all" | "skill" | "prompt" | "extension" | "builtin";

const SOURCE_FILTERS: readonly { readonly id: CommandSourceFilter; readonly label: string }[] = [
  { id: "all", label: "All" },
  { id: "skill", label: "Skills" },
  { id: "prompt", label: "Prompts" },
  { id: "extension", label: "Extensions" },
  { id: "builtin", label: "Built-in" },
];

const MODE_OPTIONS: readonly { readonly value: PiQueueMode; readonly label: string }[] = [
  { value: "all", label: "All" },
  { value: "one-at-a-time", label: "One at a time" },
];

const NUMBER_FORMAT = new Intl.NumberFormat();

function formatCount(value: number | null | undefined): string {
  return typeof value === "number" && Number.isFinite(value)
    ? NUMBER_FORMAT.format(Math.round(value))
    : "—";
}

function formatCost(cost: number | undefined): string {
  if (cost === undefined || !Number.isFinite(cost)) return "—";
  if (cost === 0) return "$0.00";
  return cost < 0.01 ? `$${cost.toFixed(4)}` : `$${cost.toFixed(2)}`;
}

function computeTotalTokens(stats: PiSessionStats): number | undefined {
  const total = stats.tokens?.total;
  if (total !== undefined && Number.isFinite(total)) return total;
  const parts = [
    stats.tokens?.input,
    stats.tokens?.output,
    stats.tokens?.cacheRead,
    stats.tokens?.cacheWrite,
  ].filter((v): v is number => v !== undefined && Number.isFinite(v));
  return parts.length > 0 ? parts.reduce((sum, n) => sum + n, 0) : undefined;
}

function computeContextPercent(stats: PiSessionStats): number | undefined {
  const usage = resolveContextUsage(stats);
  return usage.percent ?? undefined;
}

function StatTile({ label, value, sub }: { label: string; value: string; sub: string }) {
  return (
    <div className="sm-metric-card">
      <span className="sm-metric-label">{label}</span>
      <span className="sm-metric-value">{value}</span>
      <span className="sm-metric-sub">{sub}</span>
    </div>
  );
}

export function SessionSkillsPane({
  autoCompactionEnabled,
  autoRetryEnabled,
  steeringMode,
  followUpMode,
  onToggleAutoCompaction,
  onToggleAutoRetry,
  onChangeSteeringMode,
  onChangeFollowUpMode,
  onCycleModel,
  onCycleThinkingLevel,
  stats,
  statsLoading = false,
  onRefreshStats,
  commands,
  onInsertCommand,
  onClose,
}: SessionSkillsPaneProps) {
  const [commandQuery, setCommandQuery] = useState("");
  const [sourceFilter, setSourceFilter] = useState<CommandSourceFilter>("all");
  const lastRequestedStatsRef = useRef<PiSessionStats | null | undefined>(undefined);

  useEffect(() => {
    if (stats === null && lastRequestedStatsRef.current !== null && !statsLoading) {
      lastRequestedStatsRef.current = null;
      onRefreshStats();
    } else if (stats !== null) {
      lastRequestedStatsRef.current = stats;
    }
  }, [stats, statsLoading, onRefreshStats]);

  const directoryCommands = useMemo(
    () =>
      mergeSlashCommands(commands).map((cmd) => ({
        name: cmd.normalizedName,
        displayName: displaySlashName(cmd.name),
        description: cmd.description || undefined,
        source: cmd.source,
        location: cmd.location,
        usage: cmd.usage,
      })),
    [commands]
  );

  const sourceCounts = useMemo(() => {
    const counts: Record<CommandSourceFilter, number> = {
      all: directoryCommands.length,
      skill: 0,
      prompt: 0,
      extension: 0,
      builtin: 0,
    };
    for (const cmd of directoryCommands) {
      const norm = normalizeCommandSource(cmd.source);
      if (norm === "skill" || norm === "prompt" || norm === "extension" || norm === "builtin") {
        counts[norm] += 1;
      }
    }
    return counts;
  }, [directoryCommands]);

  const filteredCommands = useMemo(() => {
    const query = commandQuery.trim().toLowerCase();
    return directoryCommands.filter((cmd) => {
      if (sourceFilter !== "all" && normalizeCommandSource(cmd.source) !== sourceFilter) {
        return false;
      }
      if (!query) return true;
      return (
        cmd.displayName.toLowerCase().includes(query) ||
        cmd.name.toLowerCase().includes(query) ||
        (cmd.description?.toLowerCase().includes(query) ?? false) ||
        (cmd.location?.toLowerCase().includes(query) ?? false)
      );
    });
  }, [directoryCommands, commandQuery, sourceFilter]);

  const totalTokens = stats ? computeTotalTokens(stats) : undefined;
  const contextUsage = resolveContextUsage(stats);
  const contextPercent = stats ? computeContextPercent(stats) : undefined;
  const totalMessages = stats
    ? stats.totalMessages ??
      (stats.userMessages !== undefined || stats.assistantMessages !== undefined
        ? (stats.userMessages ?? 0) + (stats.assistantMessages ?? 0)
        : undefined)
    : undefined;
  const progressToneClass =
    contextPercent !== undefined && contextPercent >= 90
      ? "sm-progress-fill--danger"
      : contextPercent !== undefined && contextPercent >= 75
        ? "sm-progress-fill--warning"
        : "";

  return (
    <div className="sm-pane-stack">
      <section className="sm-section">
        <h3 className="sm-section-label">Automation</h3>
        <div className="sm-setting-list">
          <SwitchRow
            labelId="sm-auto-compaction-label"
            title="Auto-Compaction"
            description="Automatically compact older turns when approaching the context window limit."
            checked={autoCompactionEnabled}
            onToggle={onToggleAutoCompaction}
          />
          <SwitchRow
            labelId="sm-auto-retry-label"
            title="Auto-Retry"
            description="Automatically retry transient provider or network errors with backoff."
            checked={autoRetryEnabled}
            onToggle={onToggleAutoRetry}
          />
        </div>
      </section>

      <section className="sm-section">
        <h3 className="sm-section-label">Queue Dispatch</h3>
        <div className="sm-setting-list">
          <SegmentedControl
            labelId="sm-steering-mode-label"
            title="Steering Mode"
            description="Deliver queued steering messages together or one at a time during an active turn."
            value={steeringMode}
            options={MODE_OPTIONS}
            onChange={onChangeSteeringMode}
          />
          <SegmentedControl
            labelId="sm-followup-mode-label"
            title="Follow-Up Mode"
            description="Dispatch queued follow-up prompts all at once or one at a time after a turn finishes."
            value={followUpMode}
            options={MODE_OPTIONS}
            onChange={onChangeFollowUpMode}
          />
        </div>
      </section>

      <section className="sm-section">
        <h3 className="sm-section-label">Quick Actions</h3>
        <div className="sm-quick-actions">
          {[
            {
              title: "Cycle Model",
              sub: "Switch to the next configured model",
              icon: <CpuIcon size={15} />,
              onClick: onCycleModel,
            },
            {
              title: "Cycle Thinking Level",
              sub: "Step through reasoning effort levels",
              icon: <SparklesIcon size={15} />,
              onClick: onCycleThinkingLevel,
            },
          ].map((item) => (
            <button key={item.title} type="button" className="sm-action-card" onClick={item.onClick}>
              <span className="sm-action-card-main">
                <span className="sm-action-icon" aria-hidden="true">{item.icon}</span>
                <span className="sm-action-text">
                  <span className="sm-action-title">{item.title}</span>
                  <span className="sm-action-sub">{item.sub}</span>
                </span>
              </span>
              <ChevronRightIcon size={14} className="sm-action-chevron" />
            </button>
          ))}
        </div>
      </section>

      <section className="sm-section">
        <div className="sm-section-header-row">
          <h3 className="sm-section-label">Session Stats</h3>
          <button
            type="button"
            className="md3-btn-tonal"
            disabled={statsLoading}
            onClick={onRefreshStats}
          >
            <RefreshIcon size={13} className={statsLoading ? "sm-spin" : undefined} />
            {statsLoading ? "Refreshing..." : "Refresh"}
          </button>
        </div>

        {stats === null ? (
          <div className="vo-empty-state">
            <span className="vo-empty-state-icon" aria-hidden="true"><CpuIcon size={18} /></span>
            <p className="vo-empty-state-title">
              {statsLoading ? "Loading session statistics..." : "No session statistics available"}
            </p>
            <p className="vo-empty-state-desc">
              Send a message or click Refresh to load token usage, context utilization, and estimated cost.
            </p>
          </div>
        ) : (
          <div className="sm-stats-stack">
            <div className="sm-context-card">
              <div className="sm-context-header">
                <span className="sm-setting-title">Context Usage</span>
                <span className="sm-context-values">
                  <span className="sm-context-percent">
                    {contextPercent !== undefined ? `${contextPercent.toFixed(1)}%` : "—"}
                  </span>
                  <span className="sm-context-tokens">
                    {formatCount(contextUsage.tokens)}
                    {contextUsage.contextWindow != null ? ` / ${formatCount(contextUsage.contextWindow)} tokens` : " tokens"}
                  </span>
                </span>
              </div>
              <div
                className="sm-progress-track"
                role="progressbar"
                aria-label="Context window usage"
                aria-valuemin={0}
                aria-valuemax={100}
                aria-valuenow={contextPercent !== undefined ? Math.round(contextPercent) : 0}
              >
                <div
                  className={`sm-progress-fill ${progressToneClass}`}
                  style={{ width: `${contextPercent ?? 0}%` }}
                />
              </div>
            </div>

            <div className="sm-metrics-grid">
              <StatTile
                label="Total Tokens"
                value={formatCount(totalTokens)}
                sub={contextUsage.contextWindow != null ? `Window: ${formatCount(contextUsage.contextWindow)}` : "Across current session"}
              />
              <StatTile label="Estimated Cost" value={formatCost(stats.cost)} sub="Session cumulative" />
              <StatTile
                label="Messages"
                value={formatCount(totalMessages)}
                sub={`${formatCount(stats.userMessages)} user · ${formatCount(stats.assistantMessages)} assistant`}
              />
              <StatTile label="Tool Calls" value={formatCount(stats.toolCalls)} sub="Executed this session" />
            </div>

            <div className="sm-breakdown-card">
              <span className="sm-section-label">Token Breakdown</span>
              <div className="sm-breakdown-grid">
                {[
                  ["Input", stats.tokens?.input],
                  ["Output", stats.tokens?.output],
                  ["Cache Read", stats.tokens?.cacheRead],
                  ["Cache Write", stats.tokens?.cacheWrite],
                ].map(([label, val]) => (
                  <div key={label as string} className="sm-breakdown-cell">
                    <span className="sm-breakdown-label">{label}</span>
                    <span className="sm-breakdown-val">{formatCount(val as number | undefined)}</span>
                  </div>
                ))}
              </div>
            </div>
          </div>
        )}
      </section>

      <section className="sm-section">
        <h3 className="sm-section-label">Slash Commands &amp; Skills</h3>
        <div className="vo-search-row">
          <div className="vo-search-wrap">
            <span className="vo-search-icon" aria-hidden="true"><SearchIcon size={15} /></span>
            <input
              type="search"
              className="md3-input vo-search-input"
              aria-label="Search commands and skills"
              placeholder="Search slash commands, skills, or paths..."
              value={commandQuery}
              onChange={(e) => setCommandQuery(e.target.value)}
            />
          </div>
          <span className="vo-search-count">{filteredCommands.length} / {directoryCommands.length}</span>
        </div>

        <div className="sm-filter-pills" role="group" aria-label="Filter commands by source">
          {SOURCE_FILTERS.map((filter) => {
            const active = sourceFilter === filter.id;
            return (
              <button
                key={filter.id}
                type="button"
                aria-pressed={active}
                className={`sm-filter-pill${active ? " sm-filter-pill--active" : ""}`}
                onClick={() => setSourceFilter(filter.id)}
              >
                <span>{filter.label}</span>
                <span className="sm-filter-pill-count">{sourceCounts[filter.id]}</span>
              </button>
            );
          })}
        </div>

        {filteredCommands.length === 0 ? (
          <div className="vo-empty-state">
            <span className="vo-empty-state-icon" aria-hidden="true"><TerminalIcon size={18} /></span>
            <p className="vo-empty-state-title">No matching commands</p>
            <p className="vo-empty-state-desc">
              {directoryCommands.length === 0
                ? "No slash commands or skills are registered for this session."
                : "Try clearing your search query or selecting a different source filter."}
            </p>
          </div>
        ) : (
          <div className="sm-command-list">
            {filteredCommands.map((cmd) => {
              const sourceMeta = sourceBadgeMeta(cmd.source, "sm-source-badge");
              return (
                <button
                  key={`${cmd.source}:${cmd.name}:${cmd.displayName}`}
                  type="button"
                  className="sm-command-item"
                  onClick={() => {
                    onInsertCommand(`${cmd.displayName} `);
                    onClose();
                  }}
                >
                  <div className="sm-command-main">
                    <div className="sm-command-top">
                      <span className="sm-command-name">{cmd.displayName}</span>
                      <span className={`sm-source-badge ${sourceMeta.className}`}>{sourceMeta.label}</span>
                      {cmd.usage && <span className="sm-command-usage">{cmd.usage}</span>}
                    </div>
                    {cmd.description && <span className="sm-command-desc">{cmd.description}</span>}
                    {cmd.location && (
                      <span className="sm-command-location" title={cmd.location}>
                        {cmd.location}
                      </span>
                    )}
                  </div>
                  <span className="sm-command-insert">
                    Insert <ChevronRightIcon size={13} />
                  </span>
                </button>
              );
            })}
          </div>
        )}
      </section>
    </div>
  );
}
