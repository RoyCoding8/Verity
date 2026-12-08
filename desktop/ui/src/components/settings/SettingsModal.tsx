import { useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { tauriApi } from "../../api/tauri";
import type {
  PiProject,
  PiSessionSummary,
  ProviderProfileInput,
  PublicProviderProfile,
} from "../../api/tauri";
import { useEscapeKey } from "../../hooks/useEscapeKey";
import type { ThemeMode } from "../../theme/md3";
import type {
  PiQueueMode,
  PiSessionStats,
  SlashOrSkillCommand,
  ThinkingDisplayMode,
} from "../../types/pi";
import {
  ArchiveIcon,
  ClockIcon,
  CloseIcon,
  CpuIcon,
  MoonIcon,
  PlugIcon,
  SearchIcon,
  SettingsIcon,
  SparklesIcon,
  SunIcon,
} from "../Icons";
import "../ModalsOverlay.css";
import { McpPane } from "./McpPane";
import { ProvidersPane } from "./ProvidersPane";
import { SessionSkillsPane } from "./SessionSkillsPane";
import { SegmentedControl } from "./SettingsControls";
import { ArchivePane, SnapshotsPane } from "./SnapshotsArchivePanes";
import "./SettingsModal.css";

export type SettingsSectionId =
  | "general"
  | "appearance"
  | "providers"
  | "mcp"
  | "session"
  | "snapshots"
  | "archive";

export interface SettingsModalProps {
  readonly open: boolean;
  readonly initialSection?: SettingsSectionId;
  readonly onClose: () => void;
  readonly autoBackgroundAfterSecs?: number;
  readonly thinkingDisplayMode?: ThinkingDisplayMode;
  readonly onChangeAutoBackgroundAfterSecs?: (secs: number) => void;
  readonly onChangeThinkingDisplayMode?: (mode: ThinkingDisplayMode) => void;
  readonly theme: ThemeMode;
  readonly onToggleTheme: () => void;
  readonly providers: readonly PublicProviderProfile[];
  readonly onSaveProvider: (input: ProviderProfileInput) => Promise<void>;
  readonly onDeleteProvider: (id: string) => Promise<void>;
  readonly activeProjectPath?: string | null;
  readonly activeProjectName?: string | null;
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
  readonly canRedoRevert?: boolean;
  readonly lastRevertedFiles?: readonly string[];
  readonly isCompacting?: boolean;
  readonly onRedoRevert?: () => void;
  readonly onOpenHistoryTree?: () => void;
  readonly onOpenFork?: () => void;
  readonly onCompactContext?: () => void;
  readonly sessions?: readonly PiSessionSummary[];
  readonly projects?: readonly PiProject[];
  readonly onArchiveSession?: (sessionId: string, archived: boolean) => void;
  readonly onDeleteSession?: (sessionId: string) => void;
}

interface NavSectionDef {
  readonly id: SettingsSectionId;
  readonly label: string;
  readonly icon: ReactNode;
  readonly keywords: readonly string[];
  readonly badge?: number;
}

const THINKING_DISPLAY_OPTIONS: readonly { readonly value: ThinkingDisplayMode; readonly label: string }[] = [
  { value: "concise", label: "Concise" },
  { value: "verbose", label: "Verbose" },
];

const THEME_OPTIONS: readonly { readonly value: ThemeMode; readonly label: string }[] = [
  { value: "dark", label: "Dark" },
  { value: "light", label: "Light" },
];

export function SettingsModal({
  open,
  initialSection = "general",
  onClose,
  autoBackgroundAfterSecs = 120,
  thinkingDisplayMode = "concise",
  onChangeAutoBackgroundAfterSecs,
  onChangeThinkingDisplayMode,
  theme,
  onToggleTheme,
  providers,
  onSaveProvider,
  onDeleteProvider,
  activeProjectPath = null,
  activeProjectName = null,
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
  canRedoRevert = false,
  lastRevertedFiles = [],
  isCompacting = false,
  onRedoRevert,
  onOpenHistoryTree,
  onOpenFork,
  onCompactContext,
  sessions = [],
  projects = [],
  onArchiveSession,
  onDeleteSession,
}: SettingsModalProps) {
  const [activeSection, setActiveSection] = useState<SettingsSectionId>(initialSection);
  const [searchQuery, setSearchQuery] = useState("");
  const [mcpEnabledCount, setMcpEnabledCount] = useState(0);

  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    void tauriApi
      .listMcpServers("user")
      .then((res) => {
        if (!cancelled) {
          setMcpEnabledCount(res.servers.filter((server) => server.enabled).length);
        }
      })
      .catch(() => {});
    return () => {
      cancelled = true;
    };
  }, [open]);
  const searchInputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    if (!open) return;
    setActiveSection(initialSection);
    setSearchQuery("");
  }, [open, initialSection]);

  useEscapeKey(open, onClose);

  useEffect(() => {
    if (!open) return;
    function handleKeyDown(e: KeyboardEvent) {
      if (e.key !== "/" || e.ctrlKey || e.metaKey || e.altKey) return;
      const target = e.target as HTMLElement | null;
      if (
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable)
      ) {
        return;
      }
      e.preventDefault();
      searchInputRef.current?.focus();
    }
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [open]);

  const archivedCount = useMemo(
    () => sessions.filter((s) => Boolean(s.archived)).length,
    [sessions]
  );

  const navSections = useMemo<readonly NavSectionDef[]>(
    () => [
      {
        id: "general",
        label: "General",
        icon: <SettingsIcon size={15} />,
        keywords: [
          "general",
          "auto-background",
          "background",
          "seconds",
          "thinking",
          "display",
          "concise",
          "verbose",
          "reasoning",
        ],
      },
      {
        id: "appearance",
        label: "Appearance",
        icon: theme === "dark" ? <MoonIcon size={15} /> : <SunIcon size={15} />,
        keywords: ["appearance", "theme", "dark", "light", "color", "mode"],
      },
      {
        id: "providers",
        label: "Providers",
        icon: <CpuIcon size={15} />,
        keywords: [
          "providers",
          "api",
          "key",
          "model",
          "models",
          "base url",
          "endpoint",
          "openai",
          "anthropic",
          "google",
          "scan",
          "credentials",
        ],
        badge: providers.length > 0 ? providers.length : undefined,
      },
      {
        id: "mcp",
        label: "MCP",
        icon: <PlugIcon size={15} />,
        keywords: [
          "mcp",
          "model context protocol",
          "servers",
          "stdio",
          "http",
          "tools",
          "integrations",
        ],
        badge: mcpEnabledCount > 0 ? mcpEnabledCount : undefined,
      },
      {
        id: "session",
        label: "Session & Skills",
        icon: <SparklesIcon size={15} />,
        keywords: [
          "session",
          "skills",
          "commands",
          "slash",
          "compaction",
          "auto-compaction",
          "retry",
          "auto-retry",
          "steering",
          "follow-up",
          "queue",
          "stats",
          "tokens",
          "cost",
          "context",
        ],
      },
      {
        id: "snapshots",
        label: "Snapshots",
        icon: <ClockIcon size={15} />,
        keywords: [
          "snapshots",
          "checkpoint",
          "checkpoints",
          "revert",
          "redo",
          "history",
          "tree",
          "fork",
          "compact",
        ],
      },
      {
        id: "archive",
        label: "Archive",
        icon: <ArchiveIcon size={15} />,
        keywords: ["archive", "archived", "chats", "restore", "delete", "unarchive"],
        badge: archivedCount > 0 ? archivedCount : undefined,
      },
    ],
    [theme, providers.length, archivedCount]
  );

  const filteredSections = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    if (!q) return navSections;
    return navSections.filter(
      (sec) =>
        sec.label.toLowerCase().includes(q) ||
        sec.keywords.some((kw) => kw.includes(q))
    );
  }, [navSections, searchQuery]);

  const effectiveSection: SettingsSectionId | null = useMemo(() => {
    if (filteredSections.length === 0) return null;
    return filteredSections.some((sec) => sec.id === activeSection)
      ? activeSection
      : filteredSections[0].id;
  }, [filteredSections, activeSection]);

  if (!open) return null;

  const activeMeta = navSections.find((sec) => sec.id === effectiveSection) ?? null;

  return (
    <div className="md3-scrim" onClick={onClose}>
      <div
        className="md3-dialog sm-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby="verity-settings-title"
        onClick={(e) => e.stopPropagation()}
      >
        <aside className="sm-rail" aria-label="Settings navigation">
          <h2 id="verity-settings-title" className="sm-rail-title">
            Settings
          </h2>

          <div className="sm-search-box">
            <SearchIcon size={14} className="sm-search-icon" />
            <input
              ref={searchInputRef}
              type="search"
              className="sm-search-input"
              aria-label="Search settings"
              placeholder="Search"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
            />
            <kbd className="sm-kbd" aria-hidden="true">/</kbd>
          </div>

          <nav
            className="sm-nav-list"
            role="tablist"
            aria-label="Settings sections"
            aria-orientation="vertical"
          >
            {filteredSections.map((sec) => {
              const isSelected = effectiveSection === sec.id;
              return (
                <button
                  key={sec.id}
                  type="button"
                  role="tab"
                  id={`sm-tab-${sec.id}`}
                  aria-selected={isSelected}
                  aria-controls={`sm-panel-${sec.id}`}
                  className={`sm-nav-item${isSelected ? " sm-nav-item--active" : ""}`}
                  onClick={() => setActiveSection(sec.id)}
                >
                  <span className="sm-nav-icon" aria-hidden="true">{sec.icon}</span>
                  <span className="sm-nav-label">{sec.label}</span>
                  {sec.badge !== undefined && (
                    <span className="sm-nav-badge">{sec.badge}</span>
                  )}
                </button>
              );
            })}
          </nav>
        </aside>

        <div className="sm-content">
          <header className="sm-content-header">
            <h3 className="sm-content-title">{activeMeta?.label ?? "Settings"}</h3>
            <button
              type="button"
              className="md3-icon-btn"
              aria-label="Close settings"
              onClick={onClose}
            >
              <CloseIcon size={16} />
            </button>
          </header>

          <div className="sm-content-body">
            {effectiveSection === null ? (
              <div className="vo-empty-state">
                <span className="vo-empty-state-icon" aria-hidden="true">
                  <SearchIcon size={18} />
                </span>
                <p className="vo-empty-state-title">No matching settings</p>
                <p className="vo-empty-state-desc">
                  Try a different keyword or clear the search filter.
                </p>
              </div>
            ) : (
              <div
                id={`sm-panel-${effectiveSection}`}
                role="tabpanel"
                aria-labelledby={`sm-tab-${effectiveSection}`}
                className="sm-panel"
              >
                {effectiveSection === "general" && (
                  <div className="sm-pane-stack">
                    <section className="sm-section">
                      <h3 className="sm-section-label">Display &amp; Backgrounding</h3>
                      <div className="sm-setting-list">
                        <div className="sm-setting-row">
                          <div className="sm-setting-copy">
                            <label htmlFor="sm-auto-bg-secs" className="sm-setting-title">
                              Auto-background subagents after (seconds)
                            </label>
                            <span className="sm-setting-desc">
                              Long-running subagent delegations move to the background after this
                              threshold and notify the main agent on completion. Set to 0 to disable.
                            </span>
                          </div>
                          <div className="sm-number-input-wrap">
                            <input
                              id="sm-auto-bg-secs"
                              type="number"
                              min={0}
                              step={10}
                              className="md3-input sm-number-input"
                              value={autoBackgroundAfterSecs}
                              onChange={(e) => {
                                const parsed = Number.parseInt(e.target.value, 10);
                                onChangeAutoBackgroundAfterSecs?.(
                                  Number.isFinite(parsed) && parsed >= 0 ? parsed : 0
                                );
                              }}
                            />
                            <span className="sm-number-unit">
                              {autoBackgroundAfterSecs === 0 ? "off" : "sec"}
                            </span>
                          </div>
                        </div>

                        <SegmentedControl
                          labelId="sm-thinking-display-label"
                          title="Thinking display mode"
                          description="Concise keeps reasoning collapsed by default; Verbose expands reasoning turns automatically. Both support manual per-turn toggle."
                          value={thinkingDisplayMode}
                          options={THINKING_DISPLAY_OPTIONS}
                          onChange={(mode) => onChangeThinkingDisplayMode?.(mode)}
                        />
                      </div>
                    </section>
                  </div>
                )}

                {effectiveSection === "appearance" && (
                  <div className="sm-pane-stack">
                    <section className="sm-section">
                      <h3 className="sm-section-label">Theme</h3>
                      <div className="sm-setting-list">
                        <SegmentedControl
                          labelId="sm-theme-mode-label"
                          title="Color theme"
                          description="Switch between Verity's dark and light surface palettes."
                          value={theme}
                          options={THEME_OPTIONS}
                          onChange={(nextTheme) => {
                            if (nextTheme !== theme) onToggleTheme();
                          }}
                        />
                      </div>
                    </section>
                  </div>
                )}

                {effectiveSection === "providers" && (
                  <ProvidersPane
                    open={open}
                    providers={providers}
                    onSave={onSaveProvider}
                    onDelete={onDeleteProvider}
                  />
                )}

                {effectiveSection === "mcp" && (
                  <McpPane
                    open={open && effectiveSection === "mcp"}
                    activeProjectPath={activeProjectPath}
                    activeProjectName={activeProjectName}
                    onCountChange={setMcpEnabledCount}
                  />
                )}

                {effectiveSection === "session" && (
                  <SessionSkillsPane
                    autoCompactionEnabled={autoCompactionEnabled}
                    autoRetryEnabled={autoRetryEnabled}
                    steeringMode={steeringMode}
                    followUpMode={followUpMode}
                    onToggleAutoCompaction={onToggleAutoCompaction}
                    onToggleAutoRetry={onToggleAutoRetry}
                    onChangeSteeringMode={onChangeSteeringMode}
                    onChangeFollowUpMode={onChangeFollowUpMode}
                    onCycleModel={onCycleModel}
                    onCycleThinkingLevel={onCycleThinkingLevel}
                    stats={stats}
                    statsLoading={statsLoading}
                    onRefreshStats={onRefreshStats}
                    commands={commands}
                    onInsertCommand={onInsertCommand}
                    onClose={onClose}
                  />
                )}

                {effectiveSection === "snapshots" && (
                  <SnapshotsPane
                    canRedoRevert={canRedoRevert}
                    lastRevertedFiles={lastRevertedFiles}
                    isCompacting={isCompacting}
                    onRedoRevert={onRedoRevert}
                    onOpenHistoryTree={onOpenHistoryTree}
                    onOpenFork={onOpenFork}
                    onCompactContext={onCompactContext}
                    onClose={onClose}
                  />
                )}

                {effectiveSection === "archive" && (
                  <ArchivePane
                    sessions={sessions}
                    projects={projects}
                    onArchiveSession={onArchiveSession}
                    onDeleteSession={onDeleteSession}
                  />
                )}
              </div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
