import {
  DEFAULT_UI_SETTINGS,
  isThinkingDisplayMode,
  isThinkingLevel,
  modelKey,
  type DialogKind,
  type ExtensionToastItem,
  type ForkCandidate,
  type HistoryTreeNode,
  type ModelOption,
  type PendingAttachment,
  type PendingQueueItem,
  type PiBashResult,
  type PiBootstrapData,
  type PiChatMessage,
  type PiProject,
  type PiQueueMode,
  type PiRetryBanner,
  type PiSessionStats,
  type PiSessionSummary,
  type PiToolCallState,
  type PiTurnStep,
  type PiUiEvent,
  type PiWorkspaceEvent,
  type PublicProviderProfile,
  type SessionSettingsTab,
  type SlashOrSkillCommand,
  type ThinkingDisplayMode,
  type ThinkingLevel,
  type UiSettings,
} from "../types/pi";
import type { SubagentStatus } from "../types/verity";
import { detectPreferredTheme, type ThemeMode } from "../theme/md3";
import { isRecord } from "../types/delegation";
import { parseSubagentNoticeDetails } from "../lib/piEventParser";

export interface SessionBuffer {
  readonly messages: readonly PiChatMessage[];
  readonly isStreaming: boolean;
  readonly isCompacting: boolean;
  readonly liveTools: readonly PiToolCallState[];
  readonly retryBanner: RetryBannerState | null;
  readonly pendingQueue: readonly PendingQueueItem[];
  readonly deliveredImageQueue?: readonly PendingQueueItem[];
  readonly serverPendingQueueCount: number;
  readonly pendingQueueCount: number;
  readonly activeTurnStartedAtMs: number | null;
  readonly extensionDialogs: readonly QueuedExtensionDialog[];
  readonly extensionWidgets: readonly ExtensionWidget[];
  readonly extensionStatus: Readonly<Record<string, string>>;
  readonly canRedoRevert: boolean;
  readonly lastRevertedFiles: readonly string[];
  readonly draft: string;
  readonly attachments: readonly PendingAttachment[];
}

export function displaySessionName(name?: string | null): string {
  const trimmed = (name ?? "").trim();
  if (!trimmed || trimmed === "Current session") return "Untitled";
  return trimmed;
}

export type ConnectionState = "connecting" | "connected" | "degraded" | "disconnected";

export interface RetryBannerState extends PiRetryBanner {}

export interface QueuedExtensionDialog {
  readonly id: string;
  readonly kind: DialogKind;
  readonly title: string;
  readonly description?: string | null;
  readonly placeholder?: string | null;
  readonly prefill?: string | null;
  readonly options: readonly string[];
  readonly timeoutMs: number | null;
  readonly deadlineMs?: number | null;
}

export interface ExtensionSnackbarAction {
  readonly label: string;
  readonly path: string;
}

export interface ExtensionSnackbar {
  readonly id: string;
  readonly message: string;
  readonly tone: "info" | "error";
  readonly action?: ExtensionSnackbarAction;
}

export interface ExtensionWidget {
  readonly id: string;
  readonly title: string;
  readonly body: string;
  readonly lines?: readonly string[];
}

export type SettingsModalTab = SessionSettingsTab;

export type ActiveModal =
  | { readonly kind: "none" }
  | { readonly kind: "history_tree"; readonly nodes: readonly HistoryTreeNode[] }
  | { readonly kind: "fork"; readonly candidates: readonly ForkCandidate[] }
  | { readonly kind: "providers" };

export interface ComposerRecallState {
  readonly history: readonly string[];
  readonly index: number | null;
  readonly draftSnapshot: string;
}

export type WorkspaceTab =
  | { readonly kind: "main"; readonly sessionId: string; readonly title: string }
  | {
      readonly kind: "subagent";
      readonly taskId: string;
      readonly parentSessionId: string;
      readonly title: string;
      readonly status: SubagentStatus;
      readonly repoPath?: string | null;
    };

export function mainTabId(sessionId: string): string {
  return `main:${sessionId}`;
}

export function subagentTabId(taskId: string): string {
  return `subagent:${taskId}`;
}

export function workspaceTabId(tab: WorkspaceTab): string {
  return tab.kind === "main" ? mainTabId(tab.sessionId) : subagentTabId(tab.taskId);
}

export function isThinkingExpanded(
  mode: ThinkingDisplayMode,
  overrides: Readonly<Record<string, boolean>>,
  messageId: string
): boolean {
  return overrides[messageId] ?? (mode === "verbose");
}

export interface PiWorkspaceState {
  readonly generation: string;
  readonly theme: ThemeMode;
  readonly connectionState: ConnectionState;
  readonly loading: boolean;
  readonly error: string | null;
  readonly projects: readonly PiProject[];
  readonly sessions: readonly PiSessionSummary[];
  readonly activeProjectId: string;
  readonly activeSessionId: string;
  readonly messages: readonly PiChatMessage[];
  readonly isStreaming: boolean;
  readonly ignoreStaleTurnEvents: boolean;
  readonly liveTools: readonly PiToolCallState[];
  readonly retryBanner: RetryBannerState | null;
  readonly pendingQueue: readonly PendingQueueItem[];
  readonly deliveredImageQueue?: readonly PendingQueueItem[];
  readonly serverPendingQueueCount: number;
  readonly pendingQueueCount: number;
  readonly activeTurnStartedAtMs: number | null;
  readonly models: readonly ModelOption[];
  readonly selectedModel: ModelOption | null;
  readonly thinkingLevels: readonly ThinkingLevel[];
  readonly thinkingLevel: ThinkingLevel;
  readonly commands: readonly SlashOrSkillCommand[];
  readonly providers: readonly PublicProviderProfile[];
  readonly draft: string;
  readonly attachments: readonly PendingAttachment[];
  readonly recall: ComposerRecallState;
  readonly composerEdit: number;
  readonly modal: ActiveModal;
  readonly modalRequestId: number;
  readonly extensionDialogs: readonly QueuedExtensionDialog[];
  readonly extensionSnackbars: readonly ExtensionSnackbar[];
  readonly extensionWidgets: readonly ExtensionWidget[];
  readonly extensionTitle: string | null;
  readonly extensionToasts: readonly ExtensionToastItem[];
  readonly extensionStatus: Readonly<Record<string, string>>;
  readonly editorPrefillText: string | null;
  readonly editorPrefillAttachments: readonly PendingAttachment[] | null;
  readonly autoCompactionEnabled: boolean;
  readonly autoRetryEnabled: boolean;
  readonly steeringMode: PiQueueMode;
  readonly followUpMode: PiQueueMode;
  readonly sessionStats: PiSessionStats | null;
  readonly isCompacting: boolean;
  readonly bashRunning: boolean;
  readonly bashOutput: string;
  readonly settingsModalOpen: boolean;
  readonly settingsModalTab: SettingsModalTab;
  readonly canRedoRevert: boolean;
  readonly lastRevertedFiles: readonly string[];
  readonly thinkingDisplayMode: ThinkingDisplayMode;
  readonly autoBackgroundAfterSecs: number;
  readonly thinkingExpandedOverrides: Readonly<Record<string, boolean>>;
  readonly openTabs: readonly WorkspaceTab[];
  readonly activeTabId: string;
  readonly sessionBuffers: Readonly<Record<string, SessionBuffer>>;
  readonly streamingSessionIds: readonly string[];
}

const THEME_STORAGE_KEY = "verity.desktop.theme";
const OPEN_TABS_STORAGE_PREFIX = "verity.desktop.openTabs.";

export function readStoredProjectTabIds(projectId: string): readonly string[] {
  if (!projectId) return [];
  try {
    if (typeof localStorage === "undefined") return [];
    const raw = localStorage.getItem(`${OPEN_TABS_STORAGE_PREFIX}${projectId}`);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter((item): item is string => typeof item === "string" && item.trim().length > 0);
  } catch {
    return [];
  }
}

export function persistProjectTabIds(projectId: string, openTabs: readonly WorkspaceTab[]): void {
  if (!projectId) return;
  try {
    if (typeof localStorage === "undefined") return;
    const sessionIds = openTabs
      .filter((tab): tab is Extract<WorkspaceTab, { kind: "main" }> => tab.kind === "main")
      .map((tab) => tab.sessionId);
    localStorage.setItem(`${OPEN_TABS_STORAGE_PREFIX}${projectId}`, JSON.stringify(sessionIds));
  } catch {
  }
}

export interface OptimisticSettingTracker {
  begin<T>(key: string, currentValue: T): number;
  confirm<T>(key: string, reqId: number, resolvedValue: T): { readonly isLatest: boolean };
  confirmExternal<T>(key: string, resolvedValue: T): void;
  reject<T>(key: string, reqId: number): { readonly isLatest: boolean; readonly rollbackValue: T | undefined };
  getConfirmed<T>(key: string): T | undefined;
  deleteKey(key: string): void;
  reset(): void;
}

export function createOptimisticSettingTracker(): OptimisticSettingTracker {
  const latestReqIds: Record<string, number> = {};
  const confirmedReqIds: Record<string, number> = {};
  const confirmedValues: Record<string, unknown> = {};

  return {
    begin<T>(key: string, currentValue: T): number {
      if (!(key in confirmedValues)) {
        confirmedValues[key] = currentValue;
        confirmedReqIds[key] = confirmedReqIds[key] ?? 0;
      }
      const reqId = (latestReqIds[key] ?? 0) + 1;
      latestReqIds[key] = reqId;
      return reqId;
    },
    confirm<T>(key: string, reqId: number, resolvedValue: T): { readonly isLatest: boolean } {
      if (reqId > (confirmedReqIds[key] ?? 0)) {
        confirmedReqIds[key] = reqId;
        confirmedValues[key] = resolvedValue;
      }
      return { isLatest: reqId === latestReqIds[key] };
    },
    confirmExternal<T>(key: string, resolvedValue: T): void {
      const nextId = (latestReqIds[key] ?? 0) + 1;
      latestReqIds[key] = nextId;
      confirmedReqIds[key] = nextId;
      confirmedValues[key] = resolvedValue;
    },
    reject<T>(key: string, reqId: number): { readonly isLatest: boolean; readonly rollbackValue: T | undefined } {
      const isLatest = reqId === latestReqIds[key];
      return {
        isLatest,
        rollbackValue: key in confirmedValues ? (confirmedValues[key] as T) : undefined,
      };
    },
    getConfirmed<T>(key: string): T | undefined {
      return key in confirmedValues ? (confirmedValues[key] as T) : undefined;
    },
    deleteKey(key: string): void {
      delete confirmedValues[key];
      delete confirmedReqIds[key];
    },
    reset(): void {
      for (const k of Object.keys(confirmedValues)) delete confirmedValues[k];
      for (const k of Object.keys(confirmedReqIds)) delete confirmedReqIds[k];
    },
  };
}

const DEFAULT_THINKING_LEVELS: readonly ThinkingLevel[] = [
  "off",
  "minimal",
  "low",
  "medium",
  "high",
  "xhigh",
];

let clientIdCounter = 0;
export function nextClientId(prefix: string): string {
  return `${prefix}-${++clientIdCounter}`;
}

function resolveNowMs(nowMs?: number): number {
  return typeof nowMs === "number" && Number.isFinite(nowMs) ? nowMs : 0;
}

function derivePendingQueueCount(
  isStreaming: boolean,
  pendingQueue: readonly PendingQueueItem[],
  serverPendingQueueCount: number
): number {
  if (!isStreaming) return 0;
  return Math.max(pendingQueue.length, Math.max(0, serverPendingQueueCount));
}

function readStoredTheme(): ThemeMode {
  try {
    const stored = typeof window !== "undefined" ? window.localStorage?.getItem(THEME_STORAGE_KEY) : null;
    if (stored === "light" || stored === "dark") return stored;
  } catch {
  }
  return detectPreferredTheme();
}

export function persistTheme(theme: ThemeMode): void {
  try {
    if (typeof window !== "undefined") window.localStorage?.setItem(THEME_STORAGE_KEY, theme);
  } catch {
  }
}

function providerProfilesToModels(providers: readonly PublicProviderProfile[]): ModelOption[] {
  const result: ModelOption[] = [];
  for (const provider of providers) {
    const providerId = provider.id.trim();
    if (!providerId) continue;
    for (const rawModelId of provider.models) {
      const modelId = rawModelId.trim();
      if (modelId) result.push({ provider: providerId, modelId, label: modelId });
    }
  }
  return result;
}

function collectModels(
  models: readonly ModelOption[],
  providers: readonly PublicProviderProfile[] = []
): ModelOption[] {
  const byKey = new Map<string, ModelOption>();
  for (const model of models) {
    const key = modelKey(model);
    const existing = byKey.get(key);
    if (!existing || (existing.label === existing.modelId && model.label !== model.modelId)) {
      byKey.set(key, model);
    }
  }
  for (const providerModel of providerProfilesToModels(providers)) {
    const key = modelKey(providerModel);
    if (!byKey.has(key)) byKey.set(key, providerModel);
  }
  return Array.from(byKey.values());
}

export function normalizeModels(
  models: readonly ModelOption[],
  selectedModel: ModelOption | null | undefined,
  providers: readonly PublicProviderProfile[] = []
): readonly ModelOption[] {
  const collected = collectModels(models, providers);
  if (selectedModel && selectedModel.provider.trim() && selectedModel.modelId.trim()) {
    const selectedKey = modelKey(selectedModel);
    if (!collected.some((m) => modelKey(m) === selectedKey)) collected.push(selectedModel);
  }
  return collected;
}

export function matchModelOption(
  models: readonly ModelOption[],
  rawArg: string
): ModelOption | undefined {
  const arg = rawArg.trim().toLowerCase();
  if (!arg) return undefined;
  return (
    models.find(
      (m) =>
        m.modelId.toLowerCase() === arg ||
        m.label.toLowerCase() === arg ||
        `${m.provider}/${m.modelId}`.toLowerCase() === arg
    ) ??
    models.find(
      (m) =>
        m.modelId.toLowerCase().includes(arg) ||
        m.label.toLowerCase().includes(arg)
    )
  );
}

export function normalizeThinkingLevels(
  levels: readonly ThinkingLevel[],
  selectedLevel: ThinkingLevel
): readonly ThinkingLevel[] {
  const seen = new Set<ThinkingLevel>();
  const result: ThinkingLevel[] = [];
  for (const level of levels.length > 0 ? levels : DEFAULT_THINKING_LEVELS) {
    if (!seen.has(level)) {
      seen.add(level);
      result.push(level);
    }
  }
  if (!seen.has(selectedLevel)) result.push(selectedLevel);
  return result;
}

export function formatErrorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

function readNonEmptyString(obj: Record<string, unknown>, ...keys: string[]): string | null {
  for (const key of keys) {
    const value = obj[key];
    if (typeof value === "string" && value.trim().length > 0) return value.trim();
  }
  return null;
}

export type ResolveCycledModelResult =
  | { readonly kind: "cycled"; readonly model: ModelOption; readonly thinkingLevel?: ThinkingLevel }
  | { readonly kind: "unchanged"; readonly model: ModelOption; readonly thinkingLevel?: ThinkingLevel }
  | { readonly kind: "no_change" };

export function resolveCycledModel(
  models: readonly ModelOption[],
  selectedModel: ModelOption | null,
  wirePayload: unknown
): ResolveCycledModelResult {
  if (wirePayload === null || wirePayload === undefined) {
    return { kind: "no_change" };
  }
  let parsedProvider: string | null = null;
  let parsedModelId: string | null = null;
  let parsedLabel: string | null = null;
  let parsedThinkingLevel: ThinkingLevel | undefined;

  if (isRecord(wirePayload)) {
    const nested = isRecord(wirePayload["model"]) ? wirePayload["model"] : null;
    parsedProvider = (nested ? readNonEmptyString(nested, "provider") : null) ?? readNonEmptyString(wirePayload, "provider");
    parsedModelId = (nested ? readNonEmptyString(nested, "modelId", "id") : null) ?? readNonEmptyString(wirePayload, "modelId", "id");
    parsedLabel = (nested ? readNonEmptyString(nested, "label", "name") : null) ?? readNonEmptyString(wirePayload, "label", "name");
    const rawThinking =
      readNonEmptyString(wirePayload, "thinkingLevel", "thinking_level") ??
      (nested ? readNonEmptyString(nested, "thinkingLevel", "thinking_level") : null);
    if (isThinkingLevel(rawThinking)) parsedThinkingLevel = rawThinking;
  }

  if (parsedModelId && !parsedProvider) {
    parsedProvider = models.find((m) => m.modelId === parsedModelId)?.provider ?? selectedModel?.provider ?? null;
  }

  if (!parsedProvider || !parsedModelId) {
    return { kind: "no_change" };
  }

  const existing = models.find((m) => m.provider === parsedProvider && m.modelId === parsedModelId);
  const model: ModelOption = existing ?? { provider: parsedProvider, modelId: parsedModelId, label: parsedLabel ?? parsedModelId };

  if (selectedModel && parsedProvider === selectedModel.provider && parsedModelId === selectedModel.modelId) {
    return parsedThinkingLevel ? { kind: "unchanged", model, thinkingLevel: parsedThinkingLevel } : { kind: "unchanged", model };
  }

  return parsedThinkingLevel ? { kind: "cycled", model, thinkingLevel: parsedThinkingLevel } : { kind: "cycled", model };
}

export type ResolveCycledThinkingResult =
  | { readonly kind: "cycled"; readonly level: ThinkingLevel }
  | { readonly kind: "unchanged"; readonly level: ThinkingLevel }
  | { readonly kind: "no_change" };

export function resolveCycledThinkingLevel(
  _thinkingLevels: readonly ThinkingLevel[],
  currentLevel: ThinkingLevel,
  wirePayload: unknown
): ResolveCycledThinkingResult {
  if (wirePayload === null || wirePayload === undefined) {
    return { kind: "no_change" };
  }
  const raw = isRecord(wirePayload) ? readNonEmptyString(wirePayload, "level", "thinkingLevel", "thinking_level") : null;
  const parsedLevel = isThinkingLevel(raw) ? raw : undefined;

  if (!parsedLevel) {
    return { kind: "no_change" };
  }
  if (parsedLevel === currentLevel) {
    return { kind: "unchanged", level: parsedLevel };
  }
  return { kind: "cycled", level: parsedLevel };
}

export function extractInterruptedRestoreProjectDir(
  error: string | null,
  fallbackProjectPath: string | null
): string | null {
  if (!error || !/interrupted restore/i.test(error)) return null;
  const match = /Could not recover interrupted restore in '([^']+)'/i.exec(error);
  if (match && match[1].trim().length > 0) return match[1].trim();
  return fallbackProjectPath && fallbackProjectPath.trim().length > 0 ? fallbackProjectPath.trim() : null;
}

export function formatChatTranscriptMarkdown(messages: readonly PiChatMessage[]): string {
  const sections: string[] = [];
  for (const msg of messages) {
    const content = msg.content.trim();
    if (!content) continue;
    const heading = msg.role === "user" ? "## You" : msg.role === "assistant" ? "## Verity" : "## System";
    sections.push(`${heading}\n${content}`);
  }
  return sections.join("\n\n");
}

export function createInitialPiState(): PiWorkspaceState {
  return {
    generation: "0",
    theme: readStoredTheme(),
    connectionState: "connecting",
    loading: true,
    error: null,
    projects: [],
    sessions: [],
    activeProjectId: "",
    activeSessionId: "",
    messages: [],
    isStreaming: false,
    ignoreStaleTurnEvents: false,
    liveTools: [],
    retryBanner: null,
    pendingQueue: [],
    serverPendingQueueCount: 0,
    pendingQueueCount: 0,
    activeTurnStartedAtMs: null,
    models: [],
    selectedModel: null,
    thinkingLevels: DEFAULT_THINKING_LEVELS,
    thinkingLevel: "medium",
    commands: [],
    providers: [],
    draft: "",
    attachments: [],
    recall: { history: [], index: null, draftSnapshot: "" },
    composerEdit: 0,
    modal: { kind: "none" },
    modalRequestId: 0,
    extensionDialogs: [],
    extensionSnackbars: [],
    extensionWidgets: [],
    extensionTitle: null,
    extensionToasts: [],
    extensionStatus: {},
    editorPrefillText: null,
    editorPrefillAttachments: null,
    autoCompactionEnabled: true,
    autoRetryEnabled: true,
    steeringMode: "one-at-a-time",
    followUpMode: "one-at-a-time",
    sessionStats: null,
    isCompacting: false,
    bashRunning: false,
    bashOutput: "",
    settingsModalOpen: false,
    settingsModalTab: "behavior",
    canRedoRevert: false,
    lastRevertedFiles: [],
    thinkingDisplayMode: DEFAULT_UI_SETTINGS.thinkingDisplayMode,
    autoBackgroundAfterSecs: DEFAULT_UI_SETTINGS.autoBackgroundAfterSecs,
    thinkingExpandedOverrides: {},
    openTabs: [],
    activeTabId: "",
    sessionBuffers: {},
    streamingSessionIds: [],
  };
}

export function recallUp(
  recall: ComposerRecallState,
  currentDraft: string
): { recall: ComposerRecallState; nextDraft: string } {
  if (recall.history.length === 0) return { recall, nextDraft: currentDraft };
  if (recall.index === null) {
    const idx = recall.history.length - 1;
    return { recall: { ...recall, index: idx, draftSnapshot: currentDraft }, nextDraft: recall.history[idx] };
  }
  const nextIdx = Math.max(0, recall.index - 1);
  return { recall: { ...recall, index: nextIdx }, nextDraft: recall.history[nextIdx] };
}

export function recallDown(
  recall: ComposerRecallState,
  currentDraft: string
): { recall: ComposerRecallState; nextDraft: string } {
  if (recall.index === null) return { recall, nextDraft: currentDraft };
  if (recall.index >= recall.history.length - 1) {
    return { recall: { ...recall, index: null }, nextDraft: recall.draftSnapshot };
  }
  const nextIdx = recall.index + 1;
  return { recall: { ...recall, index: nextIdx }, nextDraft: recall.history[nextIdx] };
}

export type PiAction =
  | { readonly type: "workspace_event"; readonly event: PiWorkspaceEvent; readonly nowMs?: number }
  | { readonly type: "begin_workspace_modal"; readonly requestId: number }
  | ({ readonly type: "workspace_modal"; readonly generation: string; readonly requestId?: number } &
      ({ readonly modal: ActiveModal } | { readonly snackbar: ExtensionSnackbar }))
  | { readonly type: "bootstrap_start" }
  | { readonly type: "bootstrap_loaded"; readonly data: PiBootstrapData }
  | { readonly type: "set_error"; readonly error: string | null; readonly nowMs?: number }
  | { readonly type: "event_stream_failed"; readonly error: string; readonly nowMs?: number }
  | { readonly type: "toggle_theme" }
  | {
      readonly type: "session_switched" | "session_created";
      readonly session: PiSessionSummary;
      readonly messages: readonly PiChatMessage[];
      readonly restoredPrompt?: string | null;
      readonly restoredAttachments?: readonly PendingAttachment[] | null;
    }
  | { readonly type: "session_renamed"; readonly session: PiSessionSummary }
  | { readonly type: "set_draft"; readonly draft: string }
  | { readonly type: "clear_composer" }
  | { readonly type: "restore_composer"; readonly generation?: string; readonly composerEdit: number; readonly draft: string; readonly attachments: readonly PendingAttachment[] }
  | { readonly type: "recall_up" }
  | { readonly type: "recall_down" }
  | { readonly type: "add_attachment"; readonly attachment: PendingAttachment }
  | { readonly type: "remove_attachment"; readonly id?: string; readonly filename?: string }
  | { readonly type: "prompt_submitted"; readonly message: PiChatMessage; readonly nowMs?: number }
  | { readonly type: "prompt_failed"; readonly generation?: string; readonly composerEdit?: number; readonly messageId?: string; readonly draft?: string; readonly attachments?: readonly PendingAttachment[]; readonly nowMs?: number }
  | { readonly type: "queued_prompt_submitted"; readonly item: PendingQueueItem; readonly nowMs?: number }
  | { readonly type: "queued_prompt_failed"; readonly generation?: string; readonly composerEdit: number; readonly itemId: string; readonly draft: string; readonly attachments: readonly PendingAttachment[] }
  | { readonly type: "queue_cleared" }
  | { readonly type: "turn_aborted"; readonly generation?: string; readonly nowMs?: number }
  | { readonly type: "model_selected"; readonly model: ModelOption | null }
  | { readonly type: "thinking_selected"; readonly level: ThinkingLevel }
  | { readonly type: "set_modal"; readonly modal: ActiveModal }
  | { readonly type: "providers_updated"; readonly providers: readonly PublicProviderProfile[]; readonly refreshedModels?: readonly ModelOption[]; readonly deletedProviderId?: string }
  | { readonly type: "pi_event"; readonly event: PiUiEvent; readonly nowMs?: number }
  | { readonly type: "shift_extension_dialog"; readonly dialogId: string }
  | { readonly type: "push_snackbar"; readonly snackbar: ExtensionSnackbar }
  | { readonly type: "dismiss_snackbar"; readonly id: string }
  | { readonly type: "push_toast"; readonly toast: ExtensionToastItem }
  | { readonly type: "dismiss_toast"; readonly id: string }
  | { readonly type: "dismiss_widget"; readonly id: string }
  | { readonly type: "set_auto_compaction"; readonly enabled: boolean }
  | { readonly type: "set_auto_retry"; readonly enabled: boolean }
  | { readonly type: "set_steering_mode"; readonly mode: PiQueueMode }
  | { readonly type: "set_follow_up_mode"; readonly mode: PiQueueMode }
  | { readonly type: "set_session_stats"; readonly stats: PiSessionStats | null }
  | { readonly type: "bash_started"; readonly command: string }
  | { readonly type: "bash_finished"; readonly command: string; readonly result: PiBashResult }
  | { readonly type: "bash_aborted" }
  | { readonly type: "open_settings_modal"; readonly tab?: SettingsModalTab }
  | { readonly type: "close_settings_modal" }
  | { readonly type: "set_editor_prefill"; readonly text: string | null; readonly attachments?: readonly PendingAttachment[] | null }
  | { readonly type: "consume_editor_prefill" }
  | {
      readonly type: "turn_reverted";
      readonly session: PiSessionSummary;
      readonly messages: readonly PiChatMessage[];
      readonly restoredPrompt: string | null;
      readonly restoredAttachments?: readonly PendingAttachment[] | null;
      readonly canRedo: boolean;
      readonly revertedFiles: readonly string[];
    }
  | { readonly type: "revert_redone" }
  | { readonly type: "set_ui_settings"; readonly settings: Partial<UiSettings> }
  | { readonly type: "toggle_thinking_expanded"; readonly messageId: string }
  | {
      readonly type: "open_subagent_tab";
      readonly taskId: string;
      readonly parentSessionId: string;
      readonly title: string;
      readonly status: SubagentStatus;
      readonly repoPath?: string | null;
    }
  | { readonly type: "select_tab"; readonly tabId: string }
  | { readonly type: "close_tab"; readonly tabId: string }
  | { readonly type: "forget_session"; readonly sessionId: string }
  | { readonly type: "close_session_subagent_tabs"; readonly sessionId: string };

export function nowTimeLabel(): string {
  return new Date().toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
}

const TERMINAL_ASSISTANT_STOP_REASONS = new Set([
  "stop", "end_turn", "length", "max_tokens", "error", "aborted", "cancelled", "canceled",
]);

const NON_ASSISTANT_ROLES = new Set(["user", "system", "developer", "toolResult", "tool_result", "tool", "custom", "notice"]);

const TURN_SCOPED_EVENTS = new Set<PiUiEvent["type"]>([
  "agent_start", "turn_start", "turn_end", "message_start", "message_update", "message_end",
  "tool_execution_start", "tool_execution_update", "tool_execution_end",
  "queue_update", "auto_retry_start", "auto_retry_end", "agent_settled",
]);

function isNonAssistantMessageRole(role: string | null | undefined): boolean {
  return Boolean(role && NON_ASSISTANT_ROLES.has(role));
}

function ensureMessageSteps(m: PiChatMessage): readonly PiTurnStep[] {
  if (m.steps !== undefined) return m.steps;
  const steps: PiTurnStep[] = [];
  if (m.thinking && m.thinking.length > 0) {
    steps.push({
      kind: "thinking",
      id: `${m.id}:think`,
      text: m.thinking,
      streaming: m.thinkingStreaming,
      startedAtMs: m.thinkingStartedAtMs,
      durationMs: m.thinkingDurationMs,
    });
  }
  if (m.content.length > 0) {
    steps.push({
      kind: "text",
      id: `${m.id}:text`,
      text: m.content,
      streaming: m.streaming,
    });
  }
  for (const tool of m.toolCalls ?? []) {
    steps.push({ kind: "tool_call", tool });
  }
  return steps;
}

function deriveFieldsFromSteps(steps: readonly PiTurnStep[]): {
  readonly content: string;
  readonly thinking: string | undefined;
  readonly toolCalls: readonly PiToolCallState[];
} {
  const textParts: string[] = [];
  const thinkingParts: string[] = [];
  const toolCalls: PiToolCallState[] = [];
  for (const step of steps) {
    if (step.kind === "text") {
      if (step.text.length > 0) textParts.push(step.text);
    } else if (step.kind === "thinking") {
      if (step.text.length > 0) thinkingParts.push(step.text);
    } else {
      toolCalls.push(step.tool);
    }
  }
  const content = textParts.length <= 1 ? (textParts[0] ?? "") : textParts.join("\n\n");
  const thinking = thinkingParts.length > 0 ? thinkingParts.join("\n") : undefined;
  return { content, thinking, toolCalls };
}

function withSteps(m: PiChatMessage, steps: readonly PiTurnStep[]): PiChatMessage {
  const derived = deriveFieldsFromSteps(steps);
  return {
    ...m,
    steps,
    content: derived.content,
    thinking: derived.thinking ?? m.thinking,
    toolCalls: derived.toolCalls,
  };
}

function closeStreamingSteps(
  steps: readonly PiTurnStep[],
  nowMs: number,
  settleTools = false
): readonly PiTurnStep[] {
  let changed = false;
  const next = steps.map((step): PiTurnStep => {
    if (step.kind === "thinking") {
      const needsDuration = step.startedAtMs !== undefined && step.durationMs === undefined;
      if (step.streaming !== true && !needsDuration) return step;
      changed = true;
      return {
        ...step,
        streaming: false,
        ...(needsDuration && step.startedAtMs !== undefined
          ? { durationMs: Math.max(0, nowMs - step.startedAtMs) }
          : {}),
      };
    }
    if (step.kind === "text") {
      if (step.streaming !== true) return step;
      changed = true;
      return { ...step, streaming: false };
    }
    if (settleTools && step.tool.status === "running") {
      changed = true;
      return { kind: "tool_call", tool: { ...step.tool, status: "error" } };
    }
    return step;
  });
  return changed ? next : steps;
}

function hasToolIdInMessages(messages: readonly PiChatMessage[], id: string): boolean {
  return messages.some(
    (m) =>
      Boolean(m.toolCalls?.some((t) => t.id === id)) ||
      Boolean(m.steps?.some((s) => s.kind === "tool_call" && s.tool.id === id))
  );
}

function updateToolInMessage(
  m: PiChatMessage,
  predicate: (t: PiToolCallState) => boolean,
  updater: (t: PiToolCallState) => PiToolCallState
): PiChatMessage {
  const steps = ensureMessageSteps(m);
  let matched = false;
  const nextSteps = steps.map((step): PiTurnStep => {
    if (step.kind === "tool_call" && !matched && predicate(step.tool)) {
      matched = true;
      return { kind: "tool_call", tool: updater(step.tool) };
    }
    return step;
  });
  if (!matched) return m;
  return withSteps(m, nextSteps);
}

function updateToolInMessagesById(
  messages: readonly PiChatMessage[],
  id: string,
  updater: (tool: PiToolCallState) => PiToolCallState
): readonly PiChatMessage[] {
  return messages.map((m) => {
    const hasInTools = m.toolCalls?.some((t) => t.id === id);
    const hasInSteps = m.steps?.some((s) => s.kind === "tool_call" && s.tool.id === id);
    if (!hasInTools && !hasInSteps) return m;
    return updateToolInMessage(m, (t) => t.id === id, updater);
  });
}

function findLatestAssistantIndexInCurrentTurn(messages: readonly PiChatMessage[]): number {
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    if (messages[i].role === "assistant") return i;
    if (messages[i].role === "user") return -1;
  }
  return -1;
}

function findCurrentTurnStartIndex(messages: readonly PiChatMessage[]): number {
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    if (messages[i].role === "user") return i + 1;
  }
  return 0;
}

function finalizeMessageThinking(
  m: PiChatMessage,
  nowMs: number,
  settleTools = false
): PiChatMessage {
  const needsDuration = m.thinkingStartedAtMs !== undefined && m.thinkingDurationMs === undefined;
  const nextSteps = m.steps !== undefined ? closeStreamingSteps(m.steps, nowMs, settleTools) : undefined;
  const nextToolCalls =
    settleTools && m.toolCalls?.some((t) => t.status === "running")
      ? m.toolCalls.map((t) => (t.status === "running" ? { ...t, status: "error" as const } : t))
      : m.toolCalls;

  if (
    m.streaming !== true &&
    m.thinkingStreaming !== true &&
    !needsDuration &&
    nextSteps === m.steps &&
    nextToolCalls === m.toolCalls
  ) {
    return m;
  }
  return {
    ...m,
    ...(nextSteps !== undefined ? { steps: nextSteps } : {}),
    ...(nextToolCalls !== undefined ? { toolCalls: nextToolCalls } : {}),
    streaming: false,
    ...(m.thinkingStreaming !== undefined ? { thinkingStreaming: false } : {}),
    ...(needsDuration && m.thinkingStartedAtMs !== undefined
      ? { thinkingDurationMs: Math.max(0, nowMs - m.thinkingStartedAtMs) }
      : {}),
  };
}

function finalizeActiveTurnMessages(
  messages: readonly PiChatMessage[],
  nowMs: number,
  activeTurnStartedAtMs: number | null,
  options?: { readonly markAborted?: boolean; readonly stampTurnEnd?: boolean }
): readonly PiChatMessage[] {
  const turnStartIdx = findCurrentTurnStartIndex(messages);
  const latestIdx = findLatestAssistantIndexInCurrentTurn(messages);
  const stampEnd = options?.stampTurnEnd ?? true;
  return messages.map((m, idx) => {
    const isInCurrentTurn = idx >= turnStartIdx && m.role === "assistant";
    const finalized = finalizeMessageThinking(m, nowMs, isInCurrentTurn);
    if (!isInCurrentTurn) return finalized;
    const resolvedStart = finalized.turnStartedAtMs ?? activeTurnStartedAtMs ?? nowMs;
    const resolvedEnd = stampEnd ? Math.max(resolvedStart, nowMs) : finalized.turnEndedAtMs;
    const shouldMarkAborted = Boolean(options?.markAborted && idx === latestIdx);
    return {
      ...finalized,
      turnStartedAtMs: resolvedStart,
      ...(resolvedEnd !== undefined ? { turnEndedAtMs: resolvedEnd } : {}),
      ...(shouldMarkAborted ? { stopReason: finalized.stopReason ?? "aborted" } : {}),
    };
  });
}

function attachErrorToActiveTurn(
  messages: readonly PiChatMessage[],
  isStreaming: boolean,
  errorMessage: string,
  nowMs: number,
  activeTurnStartedAtMs: number | null
): readonly PiChatMessage[] {
  const latestIdx = findLatestAssistantIndexInCurrentTurn(messages);
  if (latestIdx >= 0 && (messages[latestIdx].streaming || isStreaming)) {
    const finalizedAll = finalizeActiveTurnMessages(messages, nowMs, activeTurnStartedAtMs, {
      stampTurnEnd: true,
    });
    return finalizedAll.map((m, idx) =>
      idx === latestIdx
        ? { ...m, streaming: false, stopReason: "error", errorMessage }
        : m
    );
  }
  if (!isStreaming) {
    return messages.map((m) => finalizeMessageThinking(m, nowMs, false));
  }
  const resolvedStart = activeTurnStartedAtMs ?? nowMs;
  return [
    ...messages.map((m) => finalizeMessageThinking(m, nowMs, false)),
    {
      id: nextClientId("stream"),
      role: "assistant",
      content: "",
      timestamp: nowTimeLabel(),
      streaming: false,
      stopReason: "error",
      errorMessage,
      steps: [],
      toolCalls: [],
      turnStartedAtMs: resolvedStart,
      turnEndedAtMs: Math.max(resolvedStart, nowMs),
    },
  ];
}

function clearTransientTurnErrors(messages: readonly PiChatMessage[]): readonly PiChatMessage[] {
  const turnStartIdx = findCurrentTurnStartIndex(messages);
  let changed = false;
  const next: PiChatMessage[] = [];
  for (let i = 0; i < messages.length; i += 1) {
    const m = messages[i];
    if (i < turnStartIdx || m.role !== "assistant" || (m.stopReason !== "error" && !m.errorMessage?.trim())) {
      next.push(m);
      continue;
    }
    changed = true;
    const hasSubstance = Boolean(
      m.content.trim() || m.thinking?.trim() || m.toolCalls?.length || m.steps?.length
    );
    if (!hasSubstance) {
      continue;
    }
    next.push({ ...m, stopReason: null, errorMessage: null });
  }
  return changed ? next : messages;
}

function isNonEmptyAssistantMessage(m: PiChatMessage): boolean {
  if (m.role === "system" || m.role === "notice") return m.content.trim().length > 0 || Boolean(m.attachments?.length);
  if (m.role !== "assistant") return true;
  return Boolean(
    m.content.trim() ||
    m.thinking?.trim() ||
    m.toolCalls?.length ||
    m.steps?.length ||
    m.stopReason === "error" ||
    m.errorMessage?.trim()
  );
}

type AssistantTarget =
  | { readonly kind: "found"; readonly index: number }
  | { readonly kind: "user_message" }
  | { readonly kind: "none" };

const BARE_JSON_DELIM_RE = /^[{}\[\],]+$/;

export function extractToolDetailLine(raw: string): string | undefined {
  const trimmed = raw.trim();
  if (!trimmed) return undefined;
  if (trimmed.startsWith("{")) {
    try {
      const parsed: unknown = JSON.parse(trimmed);
      if (isRecord(parsed)) {
        const summaryParts: string[] = [];
        for (const key of ["task_id", "taskId", "status", "lifecycle", "mode", "error", "message", "reason"]) {
          const val = parsed[key];
          if (typeof val === "string" && val.trim().length > 0) {
            summaryParts.push(`${key}: ${val.trim()}`);
            if (summaryParts.length >= 2) break;
          }
        }
        if (summaryParts.length > 0) {
          return summaryParts.join(" · ").slice(0, 120);
        }
      }
    } catch {
    }
  }
  for (const line of trimmed.split(/\r?\n/)) {
    const candidate = line.trim();
    if (!candidate || BARE_JSON_DELIM_RE.test(candidate)) continue;
    return candidate.slice(0, 120);
  }
  return undefined;
}

function normalizeHydratedMessages(messages: readonly PiChatMessage[]): readonly PiChatMessage[] {
  let changed = false;
  const next = messages.map((msg) => {
    const normalizedCustomType =
      msg.customType ??
      (typeof msg.custom_type === "string" && msg.custom_type.trim() ? msg.custom_type.trim() : undefined);
    const parsedDetails =
      msg.noticeDetails ??
      (msg.details !== undefined ? parseSubagentNoticeDetails(msg.details) ?? undefined : undefined);
    if (normalizedCustomType === msg.customType && parsedDetails === msg.noticeDetails) {
      return msg;
    }
    changed = true;
    return {
      ...msg,
      ...(normalizedCustomType !== undefined ? { customType: normalizedCustomType } : {}),
      ...(parsedDetails !== undefined ? { noticeDetails: parsedDetails } : {}),
    };
  });
  return changed ? next : messages;
}

function allocateUniqueMessageId(
  messages: readonly PiChatMessage[],
  candidate: string | null | undefined,
  prefix = "stream"
): string {
  if (candidate && !messages.some((m) => m.id === candidate)) {
    return candidate;
  }
  return nextClientId(prefix);
}

function findLastUserIndex(messages: readonly PiChatMessage[]): number {
  for (let i = messages.length - 1; i >= 0; i -= 1) {
    if (messages[i].role === "user") return i;
  }
  return -1;
}

function resolveAssistantTarget(messages: readonly PiChatMessage[], targetId: string | null): AssistantTarget {
  const lastUserIdx = findLastUserIndex(messages);
  if (targetId) {
    for (let i = messages.length - 1; i > lastUserIdx; i -= 1) {
      if (messages[i].id === targetId) {
        if (messages[i].role === "user" || messages[i].role === "notice") {
          return { kind: "user_message" };
        }
        if (messages[i].turnEndedAtMs === undefined) {
          return { kind: "found", index: i };
        }
      }
    }
    const earlierIdx = messages.findIndex((m) => m.id === targetId);
    if (earlierIdx >= 0 && (messages[earlierIdx].role === "user" || messages[earlierIdx].role === "notice")) {
      return { kind: "user_message" };
    }
  }
  for (let i = messages.length - 1; i > lastUserIdx; i -= 1) {
    if (messages[i].role === "assistant" && messages[i].streaming && messages[i].turnEndedAtMs === undefined) {
      return { kind: "found", index: i };
    }
  }
  return { kind: "none" };
}

function appendToolStepToCurrentTurn(
  state: PiWorkspaceState,
  tool: PiToolCallState,
  nowMs: number
): PiWorkspaceState {
  const turnStart = state.activeTurnStartedAtMs ?? nowMs;
  const latestIdx = findLatestAssistantIndexInCurrentTurn(state.messages);
  if (latestIdx >= 0) {
    const messages = state.messages.map((m, idx) => {
      if (idx !== latestIdx) return m;
      const baseSteps = closeStreamingSteps(ensureMessageSteps(m), nowMs, false);
      const nextSteps: readonly PiTurnStep[] = [...baseSteps, { kind: "tool_call", tool }];
      const nextMsg = withSteps(m, nextSteps);
      return {
        ...nextMsg,
        streaming: true,
        thinkingStreaming: m.thinkingStreaming ? false : m.thinkingStreaming,
        thinkingDurationMs:
          m.thinkingStreaming && m.thinkingStartedAtMs !== undefined && m.thinkingDurationMs === undefined
            ? Math.max(0, nowMs - m.thinkingStartedAtMs)
            : m.thinkingDurationMs,
        turnStartedAtMs: m.turnStartedAtMs ?? turnStart,
      };
    });
    return { ...state, isStreaming: true, activeTurnStartedAtMs: turnStart, messages, liveTools: [] };
  }
  return {
    ...state,
    isStreaming: true,
    activeTurnStartedAtMs: turnStart,
    liveTools: [],
    messages: [
      ...state.messages,
      {
        id: nextClientId("stream"),
        role: "assistant",
        content: "",
        timestamp: nowTimeLabel(),
        streaming: true,
        steps: [{ kind: "tool_call", tool }],
        toolCalls: [tool],
        turnStartedAtMs: turnStart,
      },
    ],
  };
}

function updateToolCall(
  state: PiWorkspaceState,
  id: string | null,
  matchFallback: (t: PiToolCallState) => boolean,
  updater: (t: PiToolCallState) => PiToolCallState,
  nowMs: number,
  options?: { readonly createIfMissing?: PiToolCallState; readonly markStreaming?: boolean }
): PiWorkspaceState {
  const turnStart = options?.markStreaming ? (state.activeTurnStartedAtMs ?? nowMs) : state.activeTurnStartedAtMs;
  const streamingPatch = options?.markStreaming
    ? { isStreaming: true, activeTurnStartedAtMs: turnStart }
    : {};

  if (id) {
    if (hasToolIdInMessages(state.messages, id)) {
      return {
        ...state,
        ...streamingPatch,
        liveTools: [],
        messages: updateToolInMessagesById(state.messages, id, updater),
      };
    }
    return options?.createIfMissing
      ? appendToolStepToCurrentTurn(state, options.createIfMissing, nowMs)
      : state;
  }

  const turnStartIdx = findCurrentTurnStartIndex(state.messages);
  for (let i = state.messages.length - 1; i >= turnStartIdx; i -= 1) {
    const m = state.messages[i];
    if (m.role !== "assistant") continue;
    const steps = ensureMessageSteps(m);
    if (steps.some((s) => s.kind === "tool_call" && matchFallback(s.tool))) {
      const updatedMsg = updateToolInMessage(m, matchFallback, updater);
      return {
        ...state,
        ...streamingPatch,
        liveTools: [],
        messages: state.messages.map((item, idx) => (idx === i ? updatedMsg : item)),
      };
    }
  }
  return state;
}

function insertPendingQueueItem(
  queue: readonly PendingQueueItem[],
  item: PendingQueueItem
): readonly PendingQueueItem[] {
  if (item.kind === "followUp") return [...queue, item];
  const firstFollowUpIdx = queue.findIndex((entry) => entry.kind === "followUp");
  if (firstFollowUpIdx < 0) return [...queue, item];
  return [...queue.slice(0, firstFollowUpIdx), item, ...queue.slice(firstFollowUpIdx)];
}

function reconcilePendingQueue(
  existing: readonly PendingQueueItem[],
  steering: readonly string[] | null | undefined,
  followUp: readonly string[] | null | undefined,
  nowMs: number,
  pendingCount?: number | null
): readonly PendingQueueItem[] {
  const pool = [...existing];
  const reconcileKind = (
    kind: "steer" | "followUp",
    incoming: readonly string[] | null | undefined
  ): PendingQueueItem[] => {
    const texts = incoming ?? [];
    if (texts.length === 0) return [];
    const kindIndices: number[] = [];
    for (let i = 0; i < pool.length; i += 1) {
      if (pool[i].kind === kind) kindIndices.push(i);
    }
    if (kindIndices.length > texts.length) {
      const tailIndices = kindIndices.slice(kindIndices.length - texts.length);
      const tailAllMatch = texts.every(
        (raw, offset) => pool[tailIndices[offset]].text.trim() === raw.trim()
      );
      if (tailAllMatch) {
        const matched = tailIndices.map((idx) => pool[idx]);
        for (let i = tailIndices.length - 1; i >= 0; i -= 1) {
          pool.splice(tailIndices[i], 1);
        }
        return matched;
      }
    }
    const result: PendingQueueItem[] = [];
    for (const raw of texts) {
      const trimmed = raw.trim();
      const idx = pool.findIndex((item) => item.kind === kind && item.text.trim() === trimmed);
      if (idx >= 0) {
        const [matched] = pool.splice(idx, 1);
        result.push(matched);
      } else {
        result.push({
          id: nextClientId(kind),
          kind,
          text: trimmed,
          createdAtMs: nowMs,
        });
      }
    }
    return result;
  };
  const next: PendingQueueItem[] = [
    ...reconcileKind("steer", steering),
    ...reconcileKind("followUp", followUp),
  ];
  // Preserve image-only queued items when string-only queue arrays omit empty-text entries.
  const expectedCount = typeof pendingCount === "number" && Number.isFinite(pendingCount) ? pendingCount : 0;
  if (expectedCount > next.length) {
    const imageOnly = pool.filter((item) => item.text.trim().length === 0 && Boolean(item.attachments?.length));
    const missing = expectedCount - next.length;
    const kept = imageOnly.slice(Math.max(0, imageOnly.length - missing));
    for (const item of kept) {
      next.push(item);
    }
  }
  return next;
}

function extractRemovedImageOnlyItems(
  before: readonly PendingQueueItem[],
  after: readonly PendingQueueItem[]
): readonly PendingQueueItem[] {
  const keptIds = new Set(after.map((item) => item.id));
  return before.filter(
    (item) => !keptIds.has(item.id) && item.text.trim().length === 0 && Boolean(item.attachments?.length)
  );
}

function pushSnackbarState(state: PiWorkspaceState, snackbar: ExtensionSnackbar): readonly ExtensionSnackbar[] {
  return [...state.extensionSnackbars.slice(-3), snackbar];
}

function pushToastState(state: PiWorkspaceState, toast: ExtensionToastItem): readonly ExtensionToastItem[] {
  return [...state.extensionToasts.slice(-5), toast];
}

function upsertWidgetState(state: PiWorkspaceState, widget: ExtensionWidget): readonly ExtensionWidget[] {
  return state.extensionWidgets.some((w) => w.id === widget.id)
    ? state.extensionWidgets.map((w) => (w.id === widget.id ? widget : w))
    : [...state.extensionWidgets, widget];
}

function removeExtensionDialog(state: PiWorkspaceState, dialogId: string): PiWorkspaceState {
  const nextDialogs = state.extensionDialogs.filter((d) => d.id !== dialogId);
  let buffersChanged = false;
  const nextBuffers: Record<string, SessionBuffer> = {};
  for (const [sid, buf] of Object.entries(state.sessionBuffers)) {
    const filtered = buf.extensionDialogs.filter((d) => d.id !== dialogId);
    if (filtered.length !== buf.extensionDialogs.length) {
      buffersChanged = true;
      nextBuffers[sid] = { ...buf, extensionDialogs: filtered };
    } else {
      nextBuffers[sid] = buf;
    }
  }
  if (nextDialogs.length === state.extensionDialogs.length && !buffersChanged) return state;
  return {
    ...state,
    extensionDialogs: nextDialogs,
    ...(buffersChanged ? { sessionBuffers: nextBuffers } : {}),
  };
}

export function applyPiEvent(state: PiWorkspaceState, event: PiUiEvent, nowMsArg?: number): PiWorkspaceState {
  if (state.ignoreStaleTurnEvents && TURN_SCOPED_EVENTS.has(event.type)) return state;
  const nowMs = resolveNowMs(nowMsArg);

  switch (event.type) {
    case "agent_start":
    case "turn_start": {
      const activeTurnStartedAtMs = state.activeTurnStartedAtMs ?? nowMs;
      if (state.isStreaming && state.activeTurnStartedAtMs !== null) return state;
      return {
        ...state,
        isStreaming: true,
        activeTurnStartedAtMs,
        pendingQueueCount: derivePendingQueueCount(true, state.pendingQueue, state.serverPendingQueueCount),
      };
    }

    case "message_start": {
      if (event.role === "custom" || event.role === "notice") {
        return state;
      }
      const turnStart = state.activeTurnStartedAtMs ?? nowMs;
      if (isNonAssistantMessageRole(event.role)) {
        return state.isStreaming && state.activeTurnStartedAtMs !== null
          ? state
          : { ...state, isStreaming: true, activeTurnStartedAtMs: turnStart };
      }
      const lastUserIdx = findLastUserIndex(state.messages);
      let id = event.message_id ?? nextClientId("stream");
      const existingIdx = state.messages.findIndex((m) => m.id === id);
      if (existingIdx >= 0) {
        const existing = state.messages[existingIdx];
        if (existing.role === "user") {
          return state.isStreaming && state.activeTurnStartedAtMs !== null
            ? state
            : { ...state, isStreaming: true, activeTurnStartedAtMs: turnStart };
        }
        if (existing.turnEndedAtMs === undefined && existingIdx >= lastUserIdx) {
          return {
            ...state,
            isStreaming: true,
            activeTurnStartedAtMs: turnStart,
            messages: state.messages.map((m, idx) =>
              idx === existingIdx ? { ...m, streaming: true, turnStartedAtMs: m.turnStartedAtMs ?? turnStart } : m
            ),
          };
        }
        id = nextClientId("stream");
      }
      return {
        ...state,
        isStreaming: true,
        activeTurnStartedAtMs: turnStart,
        messages: [
          ...state.messages,
          {
            id,
            role: "assistant",
            content: "",
            timestamp: nowTimeLabel(),
            streaming: true,
            steps: [],
            toolCalls: [],
            turnStartedAtMs: turnStart,
          },
        ],
      };
    }

    case "message_update": {
      const delta = event.delta ?? "";
      const thinkingDelta = event.thinking_delta ?? "";
      const textEndContent = event.content ?? "";
      const thinkingEndContent = event.thinking_content ?? "";
      const thinkingPhase = event.thinking_phase ?? null;
      const turnStart = state.activeTurnStartedAtMs ?? nowMs;

      if (!delta && !thinkingDelta && !textEndContent && !thinkingEndContent && !thinkingPhase) {
        return state.isStreaming && state.activeTurnStartedAtMs !== null
          ? state
          : { ...state, isStreaming: true, activeTurnStartedAtMs: turnStart };
      }

      const target = resolveAssistantTarget(state.messages, event.message_id);
      if (target.kind === "user_message") return state;

      const applyUpdateToSteps = (baseSteps: readonly PiTurnStep[]): readonly PiTurnStep[] => {
        let steps = [...baseSteps];

        if (thinkingPhase === "start" || thinkingDelta.length > 0) {
          if (steps.length > 0) {
            const last = steps[steps.length - 1];
            if (last.kind === "text" && last.streaming) {
              steps[steps.length - 1] = { ...last, streaming: false };
            }
          }
          const last = steps[steps.length - 1];
          if (last && last.kind === "thinking" && last.streaming) {
            steps[steps.length - 1] = { ...last, text: last.text + thinkingDelta };
          } else {
            steps.push({
              kind: "thinking",
              id: nextClientId("step-think"),
              text: thinkingDelta,
              streaming: true,
              startedAtMs: nowMs,
            });
          }
        }

        if (thinkingPhase === "end") {
          let lastThinkIdx = -1;
          for (let i = steps.length - 1; i >= 0; i -= 1) {
            if (steps[i].kind === "thinking") {
              lastThinkIdx = i;
              break;
            }
          }
          if (lastThinkIdx >= 0) {
            const prev = steps[lastThinkIdx] as Extract<PiTurnStep, { kind: "thinking" }>;
            steps[lastThinkIdx] = {
              ...prev,
              text: prev.text || thinkingEndContent,
              streaming: false,
              durationMs:
                prev.startedAtMs !== undefined
                  ? Math.max(0, nowMs - prev.startedAtMs)
                  : prev.durationMs,
            };
          } else if (thinkingEndContent) {
            steps.push({
              kind: "thinking",
              id: nextClientId("step-think"),
              text: thinkingEndContent,
              streaming: false,
              startedAtMs: nowMs,
              durationMs: 0,
            });
          }
        }

        if (delta.length > 0) {
          steps = steps.map((step): PiTurnStep => {
            if (step.kind === "thinking" && step.streaming) {
              return {
                ...step,
                streaming: false,
                durationMs:
                  step.startedAtMs !== undefined
                    ? Math.max(0, nowMs - step.startedAtMs)
                    : step.durationMs,
              };
            }
            return step;
          });
          const last = steps[steps.length - 1];
          if (last && last.kind === "text") {
            steps[steps.length - 1] = { ...last, text: last.text + delta, streaming: true };
          } else {
            steps.push({
              kind: "text",
              id: nextClientId("step-text"),
              text: delta,
              streaming: true,
            });
          }
        } else if (textEndContent.length > 0) {
          const last = steps[steps.length - 1];
          if (last && last.kind === "text") {
            steps[steps.length - 1] = {
              ...last,
              text: last.text || textEndContent,
              streaming: false,
            };
          } else if (!steps.some((s) => s.kind === "text" && s.text.length > 0)) {
            steps.push({
              kind: "text",
              id: nextClientId("step-text"),
              text: textEndContent,
              streaming: false,
            });
          }
        }

        return steps;
      };

      if (target.kind === "found") {
        const messages = state.messages.map((m, idx) => {
          if (idx !== target.index) return m;
          const nextSteps = applyUpdateToSteps(ensureMessageSteps(m));
          const updated = withSteps(m, nextSteps);
          let nextThinkingStreaming = m.thinkingStreaming;
          let nextThinkingStartedAtMs = m.thinkingStartedAtMs;
          let nextThinkingDurationMs = m.thinkingDurationMs;
          if (thinkingPhase === "start" || thinkingDelta.length > 0) {
            nextThinkingStreaming = true;
            nextThinkingStartedAtMs = m.thinkingStartedAtMs ?? nowMs;
          }
          if (thinkingPhase === "end" || (delta.length > 0 && (nextThinkingStreaming === true || m.thinkingStreaming === true))) {
            nextThinkingStreaming = false;
            if (nextThinkingStartedAtMs !== undefined) {
              nextThinkingDurationMs = Math.max(0, nowMs - nextThinkingStartedAtMs);
            }
          }
          return {
            ...updated,
            thinkingStreaming: nextThinkingStreaming,
            thinkingStartedAtMs: nextThinkingStartedAtMs,
            thinkingDurationMs: nextThinkingDurationMs,
            streaming: true,
            turnStartedAtMs: m.turnStartedAtMs ?? turnStart,
          };
        });
        return { ...state, isStreaming: true, activeTurnStartedAtMs: turnStart, messages };
      }

      const startsThinking = thinkingPhase === "start" || thinkingDelta.length > 0;
      const endsThinking = thinkingPhase === "end" || (delta.length > 0 && startsThinking);
      const thinkingStartedAtMs = startsThinking ? nowMs : undefined;
      const initialSteps = applyUpdateToSteps([]);
      const derived = deriveFieldsFromSteps(initialSteps);
      return {
        ...state,
        isStreaming: true,
        activeTurnStartedAtMs: turnStart,
        messages: [
          ...state.messages,
          {
            id: allocateUniqueMessageId(state.messages, event.message_id, "stream"),
            role: "assistant",
            content: derived.content,
            thinking: derived.thinking,
            thinkingStartedAtMs,
            thinkingDurationMs:
              endsThinking && thinkingStartedAtMs !== undefined
                ? Math.max(0, nowMs - thinkingStartedAtMs)
                : undefined,
            thinkingStreaming: endsThinking ? false : startsThinking ? true : undefined,
            timestamp: nowTimeLabel(),
            streaming: true,
            steps: initialSteps,
            toolCalls: derived.toolCalls,
            turnStartedAtMs: turnStart,
          },
        ],
      };
    }

    case "message_end": {
      if (event.role === "user") {
        const userText = (event.text ?? "").trim();
        const incomingId = event.message_id;
        if (incomingId && state.messages.some((m) => m.id === incomingId)) {
          return state;
        }

        const lastUserIdx = findLastUserIndex(state.messages);
        const hasAssistantAfterLastUser =
          lastUserIdx >= 0 && state.messages.slice(lastUserIdx + 1).some((m) => m.role === "assistant");
        if (lastUserIdx >= 0 && !hasAssistantAfterLastUser) {
          const lastUser = state.messages[lastUserIdx];
          const lastUserText = lastUser.content.trim();
          const isOptimistic = lastUser.id.startsWith("local-");
          const isExactMatch = userText.length > 0 && lastUserText === userText;
          const isImageOnlyMatch =
            userText.length === 0 && lastUserText.length === 0 && Boolean(lastUser.attachments?.length);
          const isExpandedTemplateMatch =
            isOptimistic && userText.length > 0 && (lastUserText.startsWith("/") || lastUserText.startsWith("$"));
          if (isOptimistic && (isExactMatch || isImageOnlyMatch || isExpandedTemplateMatch)) {
            const confirmedId = incomingId ?? lastUser.id.replace(/^local-/, "confirmed-");
            return {
              ...state,
              messages: state.messages.map((m, idx) =>
                idx === lastUserIdx ? { ...m, id: confirmedId } : m
              ),
            };
          }
        }

        const eventAttachments =
          event.attachments && event.attachments.length > 0 ? event.attachments : undefined;

        const deliveredImages = state.deliveredImageQueue ?? [];
        if (userText.length === 0 && deliveredImages.length > 0) {
          const [promoted, ...restDelivered] = deliveredImages;
          const startsNewTurn = promoted.kind === "followUp" || state.isStreaming;
          const priorMessages = startsNewTurn
            ? finalizeActiveTurnMessages(state.messages, nowMs, state.activeTurnStartedAtMs, { stampTurnEnd: true })
            : state.messages;
          return {
            ...state,
            deliveredImageQueue: restDelivered,
            activeTurnStartedAtMs: startsNewTurn ? nowMs : state.activeTurnStartedAtMs,
            messages: [
              ...priorMessages,
              {
                id: incomingId ?? promoted.id,
                role: "user",
                content: "",
                attachments: eventAttachments ?? promoted.attachments,
                timestamp: nowTimeLabel(),
              },
            ],
          };
        }

        let queueIdx = state.pendingQueue.findIndex((item) => {
          const itemText = item.text.trim();
          if (userText.length > 0) return itemText === userText;
          return itemText.length === 0 && Boolean(item.attachments?.length);
        });
        if (queueIdx < 0 && userText.length > 0) {
          queueIdx = state.pendingQueue.findIndex((item) => {
            const itemText = item.text.trim();
            return itemText.startsWith("/") || itemText.startsWith("$");
          });
        }
        if (queueIdx >= 0) {
          const promoted = state.pendingQueue[queueIdx];
          const nextQueue = state.pendingQueue.filter((_, idx) => idx !== queueIdx);
          const nextServerCount = Math.max(0, state.serverPendingQueueCount - 1);
          const startsNewTurn = promoted.kind === "followUp" || state.isStreaming;
          const priorMessages = startsNewTurn
            ? finalizeActiveTurnMessages(state.messages, nowMs, state.activeTurnStartedAtMs, { stampTurnEnd: true })
            : state.messages;
          const promotedText = promoted.text.trim();
          return {
            ...state,
            pendingQueue: nextQueue,
            serverPendingQueueCount: nextServerCount,
            pendingQueueCount: derivePendingQueueCount(state.isStreaming, nextQueue, nextServerCount),
            activeTurnStartedAtMs: startsNewTurn ? nowMs : state.activeTurnStartedAtMs,
            messages: [
              ...priorMessages,
              {
                id: incomingId ?? promoted.id,
                role: "user",
                content: promotedText || userText,
                attachments: eventAttachments ?? promoted.attachments,
                timestamp: nowTimeLabel(),
              },
            ],
          };
        }

        if (!userText && !eventAttachments) return state;

        if (lastUserIdx >= 0 && !hasAssistantAfterLastUser) {
          const prevUser = state.messages[lastUserIdx];
          if (userText.length > 0 && prevUser.content.trim() === userText) {
            return state;
          }
          if (
            userText.length === 0 &&
            eventAttachments &&
            prevUser.content.trim().length === 0 &&
            prevUser.attachments?.length === eventAttachments.length &&
            prevUser.attachments[0]?.base64_data === eventAttachments[0]?.base64_data
          ) {
            return state;
          }
        }

        const priorMessages = state.isStreaming
          ? finalizeActiveTurnMessages(state.messages, nowMs, state.activeTurnStartedAtMs, { stampTurnEnd: true })
          : state.messages;
        return {
          ...state,
          activeTurnStartedAtMs: state.isStreaming ? nowMs : state.activeTurnStartedAtMs,
          messages: [
            ...priorMessages,
            {
              id: incomingId ?? nextClientId("user"),
              role: "user",
              content: userText,
              ...(eventAttachments ? { attachments: eventAttachments } : {}),
              timestamp: nowTimeLabel(),
            },
          ],
        };
      }

      if (event.role === "custom" || event.role === "notice") {
        const noticeText = (event.text ?? "").trim();
        if (!noticeText) return state;
        const incomingId = event.message_id;
        if (incomingId && state.messages.some((m) => m.id === incomingId)) {
          return state;
        }
        return {
          ...state,
          messages: [
            ...state.messages,
            {
              id: incomingId ?? nextClientId("notice"),
              role: "notice",
              customType: event.custom_type ?? undefined,
              ...(event.details ? { noticeDetails: event.details } : {}),
              content: noticeText,
              timestamp: nowTimeLabel(),
            },
          ],
        };
      }

      if (isNonAssistantMessageRole(event.role)) return state;
      const finalText = event.text ?? null;
      const finalThinking = event.thinking ?? null;
      const stopReason = event.stop_reason ?? null;
      const errorMessage = event.error_message ?? null;
      const isTerminalStop = stopReason !== null && TERMINAL_ASSISTANT_STOP_REASONS.has(stopReason);
      const hasError = stopReason === "error" || Boolean(errorMessage?.trim());
      const target = resolveAssistantTarget(state.messages, event.message_id);
      if (target.kind === "user_message") return state;

      if (target.kind === "found") {
        const updatedMessages = state.messages.map((m, idx) => {
          if (idx !== target.index) {
            return isTerminalStop ? finalizeMessageThinking(m, nowMs, true) : m;
          }
          const finalized = finalizeMessageThinking(m, nowMs, isTerminalStop);
          let nextSteps = ensureMessageSteps(finalized);
          if (!finalized.thinking && finalThinking) {
            nextSteps = [
              {
                kind: "thinking",
                id: nextClientId("step-think"),
                text: finalThinking,
                streaming: false,
              },
              ...nextSteps,
            ];
          }
          if (!finalized.content && finalText) {
            nextSteps = [
              ...nextSteps,
              {
                kind: "text",
                id: nextClientId("step-text"),
                text: finalText,
                streaming: false,
              },
            ];
          }
          const hydrated = withSteps(finalized, nextSteps);
          return {
            ...hydrated,
            streaming: false,
            thinkingStreaming: false,
            stopReason: hasError ? (stopReason ?? m.stopReason) : (stopReason ?? null),
            errorMessage: hasError ? (errorMessage ?? m.errorMessage) : null,
          };
        });
        const messages = !hasError ? clearTransientTurnErrors(updatedMessages) : updatedMessages;
        return { ...state, messages, liveTools: [] };
      }

      if (!finalText && !finalThinking && !hasError) {
        return isTerminalStop
          ? { ...state, liveTools: [], messages: state.messages.map((m) => finalizeMessageThinking(m, nowMs, true)) }
          : state;
      }

      const hydratedSteps: PiTurnStep[] = [];
      if (finalThinking) {
        hydratedSteps.push({
          kind: "thinking",
          id: nextClientId("step-think"),
          text: finalThinking,
          streaming: false,
        });
      }
      if (finalText) {
        hydratedSteps.push({
          kind: "text",
          id: nextClientId("step-text"),
          text: finalText,
          streaming: false,
        });
      }
      const turnStart = state.activeTurnStartedAtMs ?? nowMs;
      const finalizedBase = isTerminalStop
        ? state.messages.map((m) => finalizeMessageThinking(m, nowMs, true))
        : state.messages;
      const baseMessages = !hasError ? clearTransientTurnErrors(finalizedBase) : finalizedBase;
      return {
        ...state,
        liveTools: [],
        messages: [
          ...baseMessages,
          {
            id: allocateUniqueMessageId(baseMessages, event.message_id, "stream"),
            role: "assistant",
            content: finalText ?? "",
            thinking: finalThinking ?? undefined,
            thinkingStreaming: false,
            timestamp: nowTimeLabel(),
            streaming: false,
            stopReason,
            errorMessage,
            steps: hydratedSteps,
            toolCalls: [],
            turnStartedAtMs: turnStart,
          },
        ],
      };
    }

    case "tool_execution_start": {
      const id = event.tool_call_id ?? nextClientId("tool");
      const command = event.command?.trim() || undefined;
      const argsSummary = event.args_summary?.trim() || undefined;
      const nextTool: PiToolCallState = {
        id,
        name: event.tool_name ?? "tool",
        status: "running",
        ...(command !== undefined ? { command } : {}),
        ...(argsSummary !== undefined ? { argsSummary, detail: argsSummary } : {}),
      };
      return updateToolCall(state, id, () => false, (prev) => ({
        ...prev,
        ...nextTool,
        command: command ?? prev.command,
        argsSummary: argsSummary ?? prev.argsSummary,
      }), nowMs, {
        createIfMissing: nextTool,
        markStreaming: true,
      });
    }

    case "tool_execution_update": {
      const partial = event.partial_output;
      if (partial === null) return state;
      const detail = extractToolDetailLine(partial);
      const evCommand = event.command?.trim() || undefined;
      const evArgsSummary = event.args_summary?.trim() || undefined;
      return updateToolCall(
        state,
        event.tool_call_id,
        (t) => (event.tool_name ? t.name === event.tool_name : true) && t.status === "running",
        (t) => ({
          ...t,
          command: t.command ?? evCommand,
          argsSummary: t.argsSummary ?? evArgsSummary,
          partialOutput: partial,
          detail: t.command || t.argsSummary ? (t.detail ?? detail) : (detail ?? t.detail),
        }),
        nowMs,
        {
          createIfMissing: event.tool_call_id
            ? {
                id: event.tool_call_id,
                name: event.tool_name ?? "tool",
                status: "running",
                ...(evCommand !== undefined ? { command: evCommand } : {}),
                ...(evArgsSummary !== undefined ? { argsSummary: evArgsSummary } : {}),
                detail,
                partialOutput: partial,
              }
            : undefined,
          markStreaming: true,
        }
      );
    }

    case "tool_execution_end": {
      const nextStatus: PiToolCallState["status"] = event.is_error ? "error" : "done";
      const endResult = event.result ?? null;
      const endDetail = endResult !== null ? extractToolDetailLine(endResult) : undefined;
      const evCommand = event.command?.trim() || undefined;
      const evArgsSummary = event.args_summary?.trim() || undefined;
      const evExitCode = typeof event.exit_code === "number" && Number.isFinite(event.exit_code) ? event.exit_code : undefined;
      return updateToolCall(
        state,
        event.tool_call_id,
        (t) => t.name === event.tool_name && t.status === "running",
        (t) => ({
          ...t,
          status: nextStatus,
          command: t.command ?? evCommand,
          argsSummary: t.argsSummary ?? evArgsSummary,
          exitCode: evExitCode ?? t.exitCode,
          partialOutput:
            endResult !== null && endResult.trim().length > 0
              ? endResult
              : (t.partialOutput ?? (endResult ?? undefined)),
          detail: t.command || t.argsSummary ? (t.detail ?? endDetail) : (endDetail ?? t.detail),
        }),
        nowMs
      );
    }

    case "queue_update": {
      if (!state.isStreaming) {
        return {
          ...state,
          pendingQueue: [],
          serverPendingQueueCount: 0,
          pendingQueueCount: 0,
        };
      }
      if (event.steering !== undefined || event.follow_up !== undefined) {
        const reconciled = reconcilePendingQueue(
          state.pendingQueue,
          event.steering,
          event.follow_up,
          nowMs,
          event.pending_count
        );
        const removedImageOnly = extractRemovedImageOnlyItems(state.pendingQueue, reconciled);
        const nextDeliveredImages =
          removedImageOnly.length > 0
            ? [...(state.deliveredImageQueue ?? []), ...removedImageOnly].slice(-4)
            : state.deliveredImageQueue;
        const serverCount = Math.max(reconciled.length, Math.max(0, event.pending_count ?? 0));
        return {
          ...state,
          pendingQueue: reconciled,
          deliveredImageQueue: nextDeliveredImages,
          serverPendingQueueCount: serverCount,
          pendingQueueCount: derivePendingQueueCount(true, reconciled, serverCount),
        };
      }
      const serverCount = Math.max(0, event.pending_count ?? 0);
      const nextQueue = serverCount === 0 ? [] : state.pendingQueue;
      const removedImageOnly = extractRemovedImageOnlyItems(state.pendingQueue, nextQueue);
      const nextDeliveredImages =
        removedImageOnly.length > 0
          ? [...(state.deliveredImageQueue ?? []), ...removedImageOnly].slice(-4)
          : state.deliveredImageQueue;
      return {
        ...state,
        pendingQueue: nextQueue,
        deliveredImageQueue: nextDeliveredImages,
        serverPendingQueueCount: serverCount,
        pendingQueueCount: derivePendingQueueCount(true, nextQueue, serverCount),
      };
    }

    case "auto_retry_start":
      return {
        ...state,
        isStreaming: true,
        activeTurnStartedAtMs: state.activeTurnStartedAtMs ?? nowMs,
        retryBanner: {
          attempt: event.attempt ?? 1,
          maxAttempts: event.max_attempts ?? 3,
          delayMs: event.delay_ms ?? 2000,
          errorMessage: event.error_message ?? null,
        },
      };

    case "auto_retry_end": {
      if (event.success !== false) {
        return {
          ...state,
          retryBanner: null,
          messages: clearTransientTurnErrors(state.messages),
        };
      }
      const finalError = event.final_error?.trim() || "Auto-retry failed.";
      return {
        ...state,
        retryBanner: null,
        liveTools: [],
        messages: attachErrorToActiveTurn(
          state.messages,
          state.isStreaming,
          finalError,
          nowMs,
          state.activeTurnStartedAtMs
        ),
        extensionSnackbars: pushSnackbarState(state, { id: nextClientId("sb"), message: finalError, tone: "error" }),
      };
    }

    case "error": {
      const errMessage = event.message.trim() || "Unknown runtime error.";
      return {
        ...state,
        isStreaming: false,
        pendingQueue: [],
        serverPendingQueueCount: 0,
        pendingQueueCount: 0,
        activeTurnStartedAtMs: null,
        retryBanner: null,
        liveTools: [],
        messages: attachErrorToActiveTurn(
          state.messages,
          state.isStreaming,
          errMessage,
          nowMs,
          state.activeTurnStartedAtMs
        ),
        extensionSnackbars: pushSnackbarState(state, { id: nextClientId("sb"), message: errMessage, tone: "error" }),
      };
    }

    case "process_exited": {
      const tail = event.stderr_tail?.trim();
      const exitLabel = event.exit_code !== null ? `code ${event.exit_code}` : "unknown code";
      const errMessage = tail
        ? `Pi process exited (${exitLabel}): ${tail}`
        : `Pi process exited unexpectedly (${exitLabel}).`;
      return {
        ...state,
        connectionState: "disconnected",
        isStreaming: false,
        isCompacting: false,
        retryBanner: null,
        pendingQueue: [],
        serverPendingQueueCount: 0,
        pendingQueueCount: 0,
        activeTurnStartedAtMs: null,
        liveTools: [],
        messages: attachErrorToActiveTurn(
          state.messages,
          state.isStreaming,
          errMessage,
          nowMs,
          state.activeTurnStartedAtMs
        ),
        extensionDialogs: [],
        extensionSnackbars: pushSnackbarState(state, { id: nextClientId("sb"), message: errMessage, tone: "error" }),
      };
    }

    case "delegations_changed":
    case "turn_end":
      return state;

    case "agent_settled":
      return {
        ...state,
        isStreaming: false,
        liveTools: [],
        retryBanner: null,
        pendingQueue: [],
        deliveredImageQueue: [],
        serverPendingQueueCount: 0,
        pendingQueueCount: 0,
        activeTurnStartedAtMs: null,
        sessionStats: null,
        messages: finalizeActiveTurnMessages(state.messages, nowMs, state.activeTurnStartedAtMs, {
          stampTurnEnd: true,
        }).filter(isNonEmptyAssistantMessage),
      };

    case "extension_ui_request": {
      if (state.extensionDialogs.some((d) => d.id === event.id)) return state;
      const description = event.description ?? event.message ?? undefined;
      const deadlineMs =
        typeof event.deadline_ms === "number" && Number.isFinite(event.deadline_ms)
          ? event.deadline_ms
          : typeof event.timeout_ms === "number" && Number.isFinite(event.timeout_ms)
            ? (nowMsArg !== undefined ? nowMs : Date.now()) + event.timeout_ms
            : null;
      return {
        ...state,
        extensionDialogs: [
          ...state.extensionDialogs,
          {
            id: event.id,
            kind: event.kind,
            title: event.title ?? "Extension prompt",
            ...(description !== undefined ? { description } : {}),
            ...(event.placeholder !== undefined ? { placeholder: event.placeholder } : {}),
            ...(event.prefill !== undefined ? { prefill: event.prefill } : {}),
            options: event.options,
            timeoutMs: event.timeout_ms,
            deadlineMs,
          },
        ],
      };
    }

    case "extension_ui_closed":
      return removeExtensionDialog(state, event.id);

    case "extension_snackbar":
      return {
        ...state,
        extensionSnackbars: pushSnackbarState(state, { id: event.id, message: event.message, tone: event.tone }),
      };

    case "extension_widget": {
      if (event.dismissed) {
        return { ...state, extensionWidgets: state.extensionWidgets.filter((w) => w.id !== event.id) };
      }
      const widget: ExtensionWidget = { id: event.id, title: event.title, body: event.body, lines: event.body.split(/\r?\n/) };
      return { ...state, extensionWidgets: upsertWidgetState(state, widget) };
    }

    case "compaction_start":
      return { ...state, isCompacting: true };

    case "compaction_end": {
      const errText = event.error_message?.trim();
      if (!errText) return { ...state, isCompacting: false };
      return {
        ...state,
        isCompacting: false,
        extensionToasts: pushToastState(state, { id: nextClientId("toast"), message: errText, notifyType: "error", timestamp: nowTimeLabel() }),
      };
    }

    case "bash_execution_update":
      return { ...state, bashRunning: !event.done, bashOutput: event.chunk ? state.bashOutput + event.chunk : state.bashOutput };

    case "session_info_changed": {
      const nextName = event.name?.trim();
      const targetId = event.session_id ?? state.activeSessionId;
      if (!nextName || !targetId) return state;
      return {
        ...state,
        sessions: state.sessions.map((s) => (s.id === targetId ? { ...s, name: nextName } : s)),
        openTabs: renameMainTab(state.openTabs, targetId, nextName),
      };
    }

    case "thinking_level_changed":
      return { ...state, thinkingLevel: event.level, thinkingLevels: normalizeThinkingLevels(state.thinkingLevels, event.level) };

    case "extension_ui_effect": {
      const { method } = event;
      if (method === "notify") {
        const message = (event.message ?? event.text ?? "").trim();
        if (!message) return state;
        const rawType = (event.notifyType ?? "info").toLowerCase();
        const notifyType: ExtensionToastItem["notifyType"] =
          rawType === "error" ? "error" : rawType === "warning" || rawType === "warn" ? "warning" : "info";
        return {
          ...state,
          extensionToasts: pushToastState(state, { id: nextClientId("toast"), message, notifyType, timestamp: nowTimeLabel() }),
        };
      }
      if (method === "setStatus" || method === "set_status") {
        const key = (event.statusKey ?? "").trim();
        if (!key) return state;
        const nextStatus = { ...state.extensionStatus };
        if (!event.statusText?.trim()) delete nextStatus[key];
        else nextStatus[key] = event.statusText;
        return { ...state, extensionStatus: nextStatus };
      }
      if (method === "setWidget" || method === "set_widget") {
        const key = (event.widgetKey ?? "").trim();
        if (!key) return state;
        const lines = event.widgetLines;
        if (!lines || lines.length === 0) {
          return { ...state, extensionWidgets: state.extensionWidgets.filter((w) => w.id !== key) };
        }
        const copiedLines = [...lines];
        const widget: ExtensionWidget = { id: key, title: event.title?.trim() || key, body: copiedLines.join("\n"), lines: copiedLines };
        return { ...state, extensionWidgets: upsertWidgetState(state, widget) };
      }
      if (method === "set_title" || method === "setTitle") {
        return { ...state, extensionTitle: event.title?.trim() || null };
      }
      if (method === "set_editor_text" || method === "setEditorText") {
        return { ...state, editorPrefillText: event.text ?? event.message ?? "" };
      }
      if (
        (method === "close_dialog" || method === "closeDialog" || method === "cancel_dialog" || method === "cancelDialog") &&
        event.requestId
      ) {
        return removeExtensionDialog(state, event.requestId);
      }
      return state;
    }

    default: {
      const _exhaustive: never = event;
      return _exhaustive;
    }
  }
}

function upsertMainTab(
  openTabs: readonly WorkspaceTab[],
  sessionId: string,
  title?: string
): readonly WorkspaceTab[] {
  if (!sessionId) return openTabs;
  const resolvedTitle = displaySessionName(title);
  const existingIdx = openTabs.findIndex(
    (tab) => tab.kind === "main" && tab.sessionId === sessionId
  );
  if (existingIdx >= 0) {
    const existing = openTabs[existingIdx];
    if (existing.title === resolvedTitle) return openTabs;
    return openTabs.map((tab, idx) =>
      idx === existingIdx ? { kind: "main", sessionId, title: resolvedTitle } : tab
    );
  }
  return [{ kind: "main", sessionId, title: resolvedTitle }, ...openTabs];
}

function renameMainTab(
  openTabs: readonly WorkspaceTab[],
  sessionId: string,
  title?: string
): readonly WorkspaceTab[] {
  const resolvedTitle = (title ?? "").trim();
  if (!sessionId || !resolvedTitle) return openTabs;
  return openTabs.map((tab) =>
    tab.kind === "main" && tab.sessionId === sessionId
      ? { ...tab, title: resolvedTitle }
      : tab
  );
}

function resetWorkspaceEffects() {
  return {
    extensionDialogs: [],
    extensionTitle: null,
    extensionWidgets: [],
    extensionStatus: {},
    sessionStats: null,
    bashRunning: false,
    bashOutput: "",
    modal: { kind: "none" } satisfies ActiveModal,
  };
}

function syncStreamingSessionIds(
  ids: readonly string[],
  sessionId: string,
  isStreaming: boolean
): readonly string[] {
  if (!sessionId) return ids;
  const has = ids.includes(sessionId);
  if (isStreaming) return has ? ids : [...ids, sessionId];
  return has ? ids.filter((id) => id !== sessionId) : ids;
}

const EMPTY_SESSION_BUFFER: SessionBuffer = {
  messages: [],
  isStreaming: false,
  isCompacting: false,
  liveTools: [],
  retryBanner: null,
  pendingQueue: [],
  serverPendingQueueCount: 0,
  pendingQueueCount: 0,
  activeTurnStartedAtMs: null,
  extensionDialogs: [],
  extensionWidgets: [],
  extensionStatus: {},
  canRedoRevert: false,
  lastRevertedFiles: [],
  draft: "",
  attachments: [],
};

function snapshotActiveSession(state: PiWorkspaceState): {
  readonly sessionBuffers: Readonly<Record<string, SessionBuffer>>;
  readonly streamingSessionIds: readonly string[];
} {
  if (!state.activeSessionId) {
    return {
      sessionBuffers: state.sessionBuffers,
      streamingSessionIds: state.streamingSessionIds,
    };
  }
  return {
    sessionBuffers: {
      ...state.sessionBuffers,
      [state.activeSessionId]: {
        messages: state.messages,
        isStreaming: state.isStreaming,
        isCompacting: state.isCompacting,
        liveTools: state.liveTools,
        retryBanner: state.retryBanner,
        pendingQueue: state.pendingQueue,
        serverPendingQueueCount: state.serverPendingQueueCount,
        pendingQueueCount: state.pendingQueueCount,
        activeTurnStartedAtMs: state.activeTurnStartedAtMs,
        extensionDialogs: state.extensionDialogs,
        extensionWidgets: state.extensionWidgets,
        extensionStatus: state.extensionStatus,
        canRedoRevert: state.canRedoRevert,
        lastRevertedFiles: state.lastRevertedFiles,
        draft: state.draft,
        attachments: state.attachments,
      },
    },
    streamingSessionIds: syncStreamingSessionIds(
      state.streamingSessionIds,
      state.activeSessionId,
      state.isStreaming
    ),
  };
}

function applyWorkspaceCatalog(state: PiWorkspaceState, data: PiBootstrapData): PiWorkspaceState {
  const validIds = new Set(data.sessions.map((s) => s.id));
  const pruneByCatalog = validIds.size > 0 || state.sessions.length > 0;
  const nextBuffers: Record<string, SessionBuffer> = {};
  for (const [id, buf] of Object.entries(state.sessionBuffers)) {
    if (!pruneByCatalog || validIds.has(id) || buf.isStreaming) nextBuffers[id] = buf;
  }
  const nextStreamingIds = state.streamingSessionIds.filter(
    (id) => !pruneByCatalog || validIds.has(id) || Boolean(nextBuffers[id]?.isStreaming)
  );
  const nextOpenTabs = pruneByCatalog
    ? state.openTabs.filter((tab) =>
        tab.kind === "main" ? validIds.has(tab.sessionId) : validIds.has(tab.parentSessionId)
      )
    : state.openTabs;
  const stillActive = nextOpenTabs.some((tab) => workspaceTabId(tab) === state.activeTabId);
  const fallbackTab = nextOpenTabs.find((tab) => tab.kind === "main") ?? nextOpenTabs[0];
  return {
    ...state,
    projects: data.projects,
    sessions: data.sessions,
    openTabs: nextOpenTabs,
    activeTabId: stillActive ? state.activeTabId : (fallbackTab ? workspaceTabId(fallbackTab) : ""),
    sessionBuffers: nextBuffers,
    streamingSessionIds: nextStreamingIds,
  };
}

function applyBackgroundPiEvent(
  state: PiWorkspaceState,
  sessionId: string,
  event: PiUiEvent,
  nowMs?: number
): PiWorkspaceState {
  const existing = state.sessionBuffers[sessionId] ?? EMPTY_SESSION_BUFFER;
  const projected: PiWorkspaceState = {
    ...state,
    activeSessionId: sessionId,
    ignoreStaleTurnEvents: false,
    messages: existing.messages,
    isStreaming: existing.isStreaming,
    isCompacting: existing.isCompacting,
    liveTools: existing.liveTools,
    retryBanner: existing.retryBanner,
    pendingQueue: existing.pendingQueue,
    serverPendingQueueCount: existing.serverPendingQueueCount,
    pendingQueueCount: existing.pendingQueueCount,
    activeTurnStartedAtMs: existing.activeTurnStartedAtMs,
    extensionDialogs: existing.extensionDialogs,
    extensionWidgets: existing.extensionWidgets,
    extensionStatus: existing.extensionStatus,
    extensionToasts: state.extensionToasts,
    canRedoRevert: existing.canRedoRevert,
    lastRevertedFiles: existing.lastRevertedFiles,
  };
  const nextProjected = applyPiEvent(projected, event, nowMs);
  const nextBuffer: SessionBuffer = {
    messages: nextProjected.messages,
    isStreaming: nextProjected.isStreaming,
    isCompacting: nextProjected.isCompacting,
    liveTools: nextProjected.liveTools,
    retryBanner: nextProjected.retryBanner,
    pendingQueue: nextProjected.pendingQueue,
    serverPendingQueueCount: nextProjected.serverPendingQueueCount,
    pendingQueueCount: nextProjected.pendingQueueCount,
    activeTurnStartedAtMs: nextProjected.activeTurnStartedAtMs,
    extensionDialogs: nextProjected.extensionDialogs,
    extensionWidgets: nextProjected.extensionWidgets,
    extensionStatus: nextProjected.extensionStatus,
    canRedoRevert: nextProjected.canRedoRevert,
    lastRevertedFiles: nextProjected.lastRevertedFiles,
    draft: existing.draft,
    attachments: existing.attachments,
  };
  let nextToasts = state.extensionToasts;
  if (nextProjected.extensionToasts !== state.extensionToasts) {
    const prevIds = new Set(state.extensionToasts.map((t) => t.id));
    const bgSession = state.sessions.find((s) => s.id === sessionId);
    const label = bgSession ? displaySessionName(bgSession.name) : sessionId;
    nextToasts = nextProjected.extensionToasts.map((toast) => {
      if (prevIds.has(toast.id)) return toast;
      const prefix = `[${label}] `;
      const message = toast.message.startsWith(prefix) ? toast.message : `${prefix}${toast.message}`;
      return { ...toast, message, sessionId };
    });
  }
  const closedDialogId =
    event.type === "extension_ui_closed"
      ? event.id
      : event.type === "extension_ui_effect" &&
          (event.method === "close_dialog" || event.method === "closeDialog" || event.method === "cancel_dialog" || event.method === "cancelDialog")
        ? (event.requestId ?? null)
        : null;
  const nextActiveDialogs = closedDialogId
    ? state.extensionDialogs.filter((d) => d.id !== closedDialogId)
    : state.extensionDialogs;
  return {
    ...state,
    sessions: nextProjected.sessions,
    openTabs: nextProjected.openTabs,
    extensionToasts: nextToasts,
    extensionDialogs: nextActiveDialogs,
    sessionBuffers: {
      ...nextProjected.sessionBuffers,
      [sessionId]: nextBuffer,
    },
    streamingSessionIds: syncStreamingSessionIds(
      state.streamingSessionIds,
      sessionId,
      nextBuffer.isStreaming
    ),
  };
}

function piReducerCore(state: PiWorkspaceState, action: PiAction): PiWorkspaceState {
  switch (action.type) {
    case "workspace_event": {
      const { event } = action;
      if (event.kind === "workspace") {
        if (BigInt(event.generation) < BigInt(state.generation)) return state;
        const { data, phase, streaming } = event.payload;
        const changed = event.generation !== state.generation;
        const confirmed = data
          ? (changed || state.projects.length === 0
              ? piReducer(state, { type: "bootstrap_loaded", data })
              : applyWorkspaceCatalog(state, data))
          : state;
        const preserveLiveTurn =
          (!changed && (phase === "connected" || phase === "switching")) ||
          (changed && !data && phase === "switching");
        const nextIsStreaming = preserveLiveTurn ? (streaming || confirmed.isStreaming) : streaming;
        const nextPendingQueue = nextIsStreaming ? confirmed.pendingQueue : [];
        const nextServerCount = nextIsStreaming ? confirmed.serverPendingQueueCount : 0;
        const nextActiveTurnStart = nextIsStreaming
          ? (confirmed.activeTurnStartedAtMs ?? (action.nowMs !== undefined ? resolveNowMs(action.nowMs) : null))
          : null;
        return {
          ...confirmed,
          ...(changed ? resetWorkspaceEffects() : {}),
          generation: event.generation,
          loading: false,
          connectionState: phase === "switching" ? "connecting" : phase,
          isStreaming: nextIsStreaming,
          isCompacting: phase === "disconnected" ? false : confirmed.isCompacting,
          pendingQueue: nextPendingQueue,
          serverPendingQueueCount: nextServerCount,
          pendingQueueCount: derivePendingQueueCount(nextIsStreaming, nextPendingQueue, nextServerCount),
          activeTurnStartedAtMs: nextActiveTurnStart,
          extensionDialogs:
            phase === "disconnected" ||
            (changed && !data) ||
            (!changed && state.connectionState === "connecting" && phase !== "switching")
              ? []
              : confirmed.extensionDialogs,
        };
      }
      if (
        event.kind === "pi" &&
        event.sessionId &&
        state.activeSessionId &&
        event.sessionId !== state.activeSessionId
      ) {
        return BigInt(event.generation) <= BigInt(state.generation)
          ? applyBackgroundPiEvent(state, event.sessionId, event.payload, action.nowMs)
          : state;
      }
      if (event.generation !== state.generation) return state;
      switch (event.kind) {
        case "pi":
          return applyPiEvent(state, event.payload, action.nowMs);
        case "bash_started":
          return piReducer(state, { type: "bash_started", command: event.payload });
        case "bash_finished":
          return piReducer(state, { type: "bash_finished", command: event.payload.command, result: event.payload.response });
        case "bash_aborted":
          return piReducer(state, { type: "bash_aborted" });
        case "turn_reverted":
          return piReducer(state, { type: "turn_reverted", ...event.payload });
        case "revert_redone":
          return piReducer(state, { type: "revert_redone" });
      }
    }

    case "begin_workspace_modal":
      return {
        ...state,
        modalRequestId: Math.max(state.modalRequestId, action.requestId),
      };

    case "workspace_modal":
      if (action.generation !== state.generation || state.connectionState === "connecting") return state;
      if (action.requestId !== undefined && action.requestId !== state.modalRequestId) return state;
      return "modal" in action
        ? { ...state, modal: action.modal }
        : piReducer(state, { type: "push_snackbar", snackbar: action.snackbar });

    case "bootstrap_start":
      return { ...state, loading: true, error: null, connectionState: "connecting" };

    case "bootstrap_loaded": {
      const listenerAlreadyFailed = state.connectionState === "disconnected" && state.error !== null;
      const changed = state.activeSessionId !== action.data.activeSessionId || state.activeProjectId !== action.data.activeProjectId;
      const snapshot = changed
        ? snapshotActiveSession(state)
        : { sessionBuffers: state.sessionBuffers, streamingSessionIds: state.streamingSessionIds };
      const validIds = new Set(action.data.sessions.map((s) => s.id));
      const pruneByCatalog = validIds.size > 0 || state.sessions.length > 0;
      const nextBuffers: Record<string, SessionBuffer> = {};
      for (const [id, buf] of Object.entries(snapshot.sessionBuffers)) {
        if (!pruneByCatalog || validIds.has(id) || buf.isStreaming) nextBuffers[id] = buf;
      }
      const nextStreamingIds = snapshot.streamingSessionIds.filter(
        (id) => !pruneByCatalog || validIds.has(id) || Boolean(nextBuffers[id]?.isStreaming)
      );
      const targetBuffer = action.data.activeSessionId ? nextBuffers[action.data.activeSessionId] : undefined;
      const restoreBufferedStream = Boolean(
        changed &&
        !listenerAlreadyFailed &&
        targetBuffer?.isStreaming &&
        action.data.messages.length <= targetBuffer.messages.length
      );
      const sameSessionLive = Boolean(
        !changed &&
        !listenerAlreadyFailed &&
        state.isStreaming
      );
      const preserveSameSessionMessages = Boolean(
        sameSessionLive &&
        action.data.messages.length <= state.messages.length
      );
      const activeSessionName = displaySessionName(
        action.data.sessions.find((s) => s.id === action.data.activeSessionId)?.name
      );
      const sessionById = new Map(action.data.sessions.map((s) => [s.id, s]));
      const restoredTabs: WorkspaceTab[] = [];
      if (state.activeProjectId !== action.data.activeProjectId || state.openTabs.length === 0) {
        const storedIds = readStoredProjectTabIds(action.data.activeProjectId);
        const seen = new Set<string>();
        for (const sid of storedIds) {
          if (seen.has(sid)) continue;
          const sess = sessionById.get(sid);
          if (sess && sess.projectId === action.data.activeProjectId && !sess.archived) {
            seen.add(sid);
            restoredTabs.push({ kind: "main", sessionId: sess.id, title: displaySessionName(sess.name) });
          }
        }
      }
      const rawBaseTabs =
        state.activeProjectId !== action.data.activeProjectId
          ? restoredTabs
          : state.openTabs.length > 0
            ? state.openTabs
            : restoredTabs;
      const baseTabs = !pruneByCatalog
        ? rawBaseTabs
        : rawBaseTabs.filter((tab) =>
            tab.kind === "main" ? validIds.has(tab.sessionId) : validIds.has(tab.parentSessionId)
          );
      const nextOpenTabs = upsertMainTab(baseTabs, action.data.activeSessionId, activeSessionName);
      const priorStillOpen = nextOpenTabs.some((tab) => workspaceTabId(tab) === state.activeTabId);
      const fallbackActiveTabId = action.data.activeSessionId
        ? mainTabId(action.data.activeSessionId)
        : (nextOpenTabs[0] ? workspaceTabId(nextOpenTabs[0]) : "");
      const nextActiveTabId =
        changed || !state.activeTabId || !priorStillOpen
          ? fallbackActiveTabId
          : state.activeTabId;
      const nextIsStreaming = restoreBufferedStream || sameSessionLive;
      const nextPendingQueue =
        restoreBufferedStream && targetBuffer
          ? targetBuffer.pendingQueue
          : sameSessionLive
            ? state.pendingQueue
            : [];
      const nextServerCount =
        restoreBufferedStream && targetBuffer
          ? targetBuffer.serverPendingQueueCount
          : sameSessionLive
            ? state.serverPendingQueueCount
            : 0;
      const normalizedModels = normalizeModels(action.data.models, action.data.selectedModel ?? null, action.data.providers);
      const resolvedSelectedModel = action.data.selectedModel ?? normalizedModels[0] ?? null;
      return {
        ...state,
        ...(changed ? resetWorkspaceEffects() : {}),
        ...(changed
          ? {
              extensionDialogs: !listenerAlreadyFailed && targetBuffer ? targetBuffer.extensionDialogs : [],
              extensionWidgets: !listenerAlreadyFailed && targetBuffer ? targetBuffer.extensionWidgets : [],
              extensionStatus: !listenerAlreadyFailed && targetBuffer ? targetBuffer.extensionStatus : {},
              draft: targetBuffer?.draft ?? "",
              attachments: targetBuffer?.attachments ?? [],
              recall: { ...state.recall, index: null },
            }
          : {}),
        generation: changed ? String(BigInt(state.generation) + 1n) : state.generation,
        loading: false,
        error: listenerAlreadyFailed ? state.error : null,
        connectionState: listenerAlreadyFailed ? "disconnected" : "connected",
        isStreaming: nextIsStreaming,
        isCompacting: listenerAlreadyFailed ? false : changed ? (targetBuffer?.isCompacting ?? false) : state.isCompacting,
        ignoreStaleTurnEvents: false,
        liveTools: [],
        retryBanner:
          restoreBufferedStream && targetBuffer
            ? targetBuffer.retryBanner
            : sameSessionLive
              ? state.retryBanner
              : null,
        pendingQueue: nextPendingQueue,
        serverPendingQueueCount: nextServerCount,
        pendingQueueCount: derivePendingQueueCount(nextIsStreaming, nextPendingQueue, nextServerCount),
        activeTurnStartedAtMs:
          restoreBufferedStream && targetBuffer
            ? targetBuffer.activeTurnStartedAtMs
            : sameSessionLive
              ? state.activeTurnStartedAtMs
              : null,
        projects: action.data.projects,
        sessions: action.data.sessions,
        activeProjectId: action.data.activeProjectId,
        activeSessionId: action.data.activeSessionId,
        messages:
          restoreBufferedStream && targetBuffer
            ? targetBuffer.messages
            : preserveSameSessionMessages
              ? state.messages
              : normalizeHydratedMessages(action.data.messages),
        models: normalizedModels,
        selectedModel: resolvedSelectedModel,
        thinkingLevels: normalizeThinkingLevels(action.data.thinkingLevels, action.data.thinkingLevel),
        thinkingLevel: action.data.thinkingLevel,
        commands: action.data.commands,
        providers: action.data.providers,
        autoCompactionEnabled: action.data.autoCompactionEnabled ?? state.autoCompactionEnabled,
        autoRetryEnabled: action.data.autoRetryEnabled ?? state.autoRetryEnabled,
        steeringMode: action.data.steeringMode ?? state.steeringMode,
        followUpMode: action.data.followUpMode ?? state.followUpMode,
        canRedoRevert: changed ? (targetBuffer?.canRedoRevert ?? false) : state.canRedoRevert,
        lastRevertedFiles: changed ? (targetBuffer?.lastRevertedFiles ?? []) : state.lastRevertedFiles,
        ...(changed ? { thinkingExpandedOverrides: {} } : {}),
        openTabs: nextOpenTabs,
        activeTabId: nextActiveTabId,
        sessionBuffers: nextBuffers,
        streamingSessionIds: nextStreamingIds,
      };
    }

    case "set_error": {
      if (!action.error) return { ...state, error: null, loading: false };
      const nowMs = resolveNowMs(action.nowMs);
      return {
        ...state,
        error: action.error,
        loading: false,
        connectionState: "disconnected",
        isStreaming: false,
        isCompacting: false,
        liveTools: [],
        retryBanner: null,
        pendingQueue: [],
        serverPendingQueueCount: 0,
        pendingQueueCount: 0,
        activeTurnStartedAtMs: null,
        messages: finalizeActiveTurnMessages(state.messages, nowMs, state.activeTurnStartedAtMs, {
          stampTurnEnd: true,
        }),
      };
    }

    case "event_stream_failed": {
      const nowMs = resolveNowMs(action.nowMs);
      const detail = action.error.trim() || "Unknown event stream error";
      const message = detail.startsWith("Event stream unavailable:") ? detail : `Event stream unavailable: ${detail}`;
      return {
        ...state,
        error: message,
        loading: false,
        connectionState: "disconnected",
        isStreaming: false,
        isCompacting: false,
        liveTools: [],
        retryBanner: null,
        pendingQueue: [],
        serverPendingQueueCount: 0,
        pendingQueueCount: 0,
        activeTurnStartedAtMs: null,
        messages: finalizeActiveTurnMessages(state.messages, nowMs, state.activeTurnStartedAtMs, {
          stampTurnEnd: true,
        }),
        extensionSnackbars: pushSnackbarState(state, { id: nextClientId("sb"), message, tone: "error" }),
      };
    }

    case "toggle_theme":
      return { ...state, theme: state.theme === "dark" ? "light" : "dark" };

    case "session_switched":
    case "session_created": {
      const { session } = action;
      const snapshot = state.activeSessionId !== session.id
        ? snapshotActiveSession(state)
        : { sessionBuffers: state.sessionBuffers, streamingSessionIds: state.streamingSessionIds };
      const targetBuffer = action.type === "session_switched" ? snapshot.sessionBuffers[session.id] : undefined;
      const restoreBufferedStream = Boolean(targetBuffer?.isStreaming);
      const updateExisting = action.type === "session_switched" && state.sessions.some((s) => s.id === session.id);
      const sessions = updateExisting
        ? state.sessions.map((s) => (s.id === session.id ? session : s))
        : [session, ...state.sessions.filter((s) => s.id !== session.id)];
      const nextPendingQueue = restoreBufferedStream && targetBuffer ? targetBuffer.pendingQueue : [];
      const nextServerCount = restoreBufferedStream && targetBuffer ? targetBuffer.serverPendingQueueCount : 0;
      return {
        ...state,
        ...resetWorkspaceEffects(),
        extensionDialogs: targetBuffer?.extensionDialogs ?? [],
        extensionWidgets: targetBuffer?.extensionWidgets ?? [],
        extensionStatus: targetBuffer?.extensionStatus ?? {},
        generation: String(BigInt(state.generation) + 1n),
        sessions,
        activeProjectId: session.projectId,
        activeSessionId: session.id,
        messages: restoreBufferedStream && targetBuffer
          ? (action.messages.length > targetBuffer.messages.length ? normalizeHydratedMessages(action.messages) : targetBuffer.messages)
          : normalizeHydratedMessages(action.messages),
        isStreaming: restoreBufferedStream,
        isCompacting: targetBuffer?.isCompacting ?? false,
        ignoreStaleTurnEvents: !restoreBufferedStream,
        liveTools: [],
        retryBanner: restoreBufferedStream && targetBuffer ? targetBuffer.retryBanner : null,
        pendingQueue: nextPendingQueue,
        serverPendingQueueCount: nextServerCount,
        pendingQueueCount: derivePendingQueueCount(restoreBufferedStream, nextPendingQueue, nextServerCount),
        activeTurnStartedAtMs: restoreBufferedStream && targetBuffer ? targetBuffer.activeTurnStartedAtMs : null,
        draft: targetBuffer?.draft ?? "",
        attachments: targetBuffer?.attachments ?? [],
        recall: { ...state.recall, index: null },
        editorPrefillText:
          action.restoredPrompt !== undefined && action.restoredPrompt !== null
            ? action.restoredPrompt
            : null,
        editorPrefillAttachments:
          action.restoredAttachments && action.restoredAttachments.length > 0
            ? action.restoredAttachments
            : null,
        canRedoRevert: targetBuffer?.canRedoRevert ?? false,
        lastRevertedFiles: targetBuffer?.lastRevertedFiles ?? [],
        thinkingExpandedOverrides: {},
        openTabs: upsertMainTab(state.openTabs, session.id, displaySessionName(session.name)),
        activeTabId: mainTabId(session.id),
        sessionBuffers: snapshot.sessionBuffers,
        streamingSessionIds: snapshot.streamingSessionIds,
      };
    }

    case "session_renamed":
      return {
        ...state,
        sessions: state.sessions.map((s) => (s.id === action.session.id ? action.session : s)),
        openTabs: renameMainTab(state.openTabs, action.session.id, action.session.name),
      };

    case "set_draft":
      return { ...state, draft: action.draft, composerEdit: state.composerEdit + 1, recall: { ...state.recall, index: null } };

    case "clear_composer":
      return { ...state, draft: "", attachments: [], recall: { ...state.recall, index: null } };

    case "restore_composer":
      if (action.generation !== undefined && action.generation !== state.generation) return state;
      return action.composerEdit !== state.composerEdit
        ? state
        : { ...state, draft: action.draft, attachments: action.attachments, recall: { ...state.recall, index: null } };

    case "recall_up": {
      const res = recallUp(state.recall, state.draft);
      return { ...state, draft: res.nextDraft, recall: res.recall, composerEdit: state.composerEdit + 1 };
    }

    case "recall_down": {
      const res = recallDown(state.recall, state.draft);
      return { ...state, draft: res.nextDraft, recall: res.recall, composerEdit: state.composerEdit + 1 };
    }

    case "add_attachment": {
      const id = action.attachment.id ?? nextClientId("att");
      if (action.attachment.id && state.attachments.some((a) => a.id === id)) {
        return state;
      }
      const normalized: PendingAttachment =
        action.attachment.id === id ? action.attachment : { ...action.attachment, id };
      return {
        ...state,
        attachments: [...state.attachments, normalized],
        composerEdit: state.composerEdit + 1,
      };
    }

    case "remove_attachment": {
      const target = action.id ?? action.filename;
      return {
        ...state,
        attachments: state.attachments.filter((a) => (a.id ?? a.filename) !== target),
        composerEdit: state.composerEdit + 1,
      };
    }

    case "prompt_submitted": {
      const nowMs = resolveNowMs(action.nowMs);
      const trimmed = action.message.content.trim();
      const nextHistory =
        trimmed && state.recall.history[state.recall.history.length - 1] !== trimmed
          ? [...state.recall.history.slice(-49), trimmed]
          : state.recall.history;
      return {
        ...state,
        messages: [...state.messages, action.message],
        isStreaming: true,
        activeTurnStartedAtMs: nowMs,
        ignoreStaleTurnEvents: false,
        draft: "",
        attachments: [],
        recall: { history: nextHistory, index: null, draftSnapshot: "" },
        canRedoRevert: false,
        lastRevertedFiles: [],
      };
    }

    case "prompt_failed": {
      if (action.generation !== undefined && action.generation !== state.generation) return state;
      const nowMs = resolveNowMs(action.nowMs);
      const filteredMessages = action.messageId ? state.messages.filter((m) => m.id !== action.messageId) : state.messages;
      return {
        ...state,
        isStreaming: false,
        liveTools: [],
        retryBanner: null,
        pendingQueue: [],
        serverPendingQueueCount: 0,
        pendingQueueCount: 0,
        activeTurnStartedAtMs: null,
        messages: filteredMessages.map((m) => finalizeMessageThinking(m, nowMs, true)),
        ...(action.composerEdit === state.composerEdit
          ? { draft: action.draft ?? state.draft, attachments: action.attachments ?? state.attachments }
          : {}),
      };
    }

    case "queued_prompt_submitted": {
      const trimmed = action.item.text.trim();
      const nextHistory =
        trimmed && state.recall.history[state.recall.history.length - 1] !== trimmed
          ? [...state.recall.history.slice(-49), trimmed]
          : state.recall.history;
      const nextQueue = insertPendingQueueItem(state.pendingQueue, action.item);
      return {
        ...state,
        pendingQueue: nextQueue,
        pendingQueueCount: derivePendingQueueCount(state.isStreaming, nextQueue, state.serverPendingQueueCount),
        draft: "",
        attachments: [],
        recall: { history: nextHistory, index: null, draftSnapshot: "" },
      };
    }

    case "queued_prompt_failed": {
      if (action.generation !== undefined && action.generation !== state.generation) return state;
      const nextQueue = state.pendingQueue.filter((item) => item.id !== action.itemId);
      return {
        ...state,
        pendingQueue: nextQueue,
        pendingQueueCount: derivePendingQueueCount(state.isStreaming, nextQueue, state.serverPendingQueueCount),
        ...(action.composerEdit === state.composerEdit
          ? { draft: action.draft, attachments: action.attachments, recall: { ...state.recall, index: null } }
          : {}),
      };
    }

    case "queue_cleared":
      return {
        ...state,
        pendingQueue: [],
        serverPendingQueueCount: 0,
        pendingQueueCount: 0,
      };

    case "turn_aborted": {
      if (action.generation !== undefined && action.generation !== state.generation) return state;
      const nowMs = resolveNowMs(action.nowMs);
      return {
        ...state,
        isStreaming: false,
        retryBanner: null,
        pendingQueue: [],
        serverPendingQueueCount: 0,
        pendingQueueCount: 0,
        activeTurnStartedAtMs: null,
        liveTools: [],
        messages: finalizeActiveTurnMessages(state.messages, nowMs, state.activeTurnStartedAtMs, {
          markAborted: true,
          stampTurnEnd: true,
        }),
      };
    }

    case "model_selected":
      return { ...state, selectedModel: action.model, models: normalizeModels(state.models, action.model) };

    case "thinking_selected":
      return { ...state, thinkingLevel: action.level, thinkingLevels: normalizeThinkingLevels(state.thinkingLevels, action.level) };

    case "set_modal":
      return { ...state, modal: action.modal, modalRequestId: state.modalRequestId + 1 };

    case "providers_updated": {
      const baseModels = action.refreshedModels ?? state.models;
      const customProviderIds = new Set<string>([
        ...state.providers.map((p) => p.id),
        ...action.providers.map((p) => p.id),
        ...(action.deletedProviderId ? [action.deletedProviderId] : []),
      ]);
      const filteredBase = baseModels.filter((m) => !customProviderIds.has(m.provider));
      const remainingModels = collectModels(filteredBase, action.providers);
      const selectedStillExists =
        state.selectedModel !== null &&
        remainingModels.some((m) => modelKey(m) === modelKey(state.selectedModel!));
      const nextSelectedModel = selectedStillExists
        ? state.selectedModel
        : (remainingModels[0] ?? null);
      return {
        ...state,
        providers: action.providers,
        selectedModel: nextSelectedModel,
        models: normalizeModels(filteredBase, nextSelectedModel, action.providers),
      };
    }

    case "pi_event":
      return applyPiEvent(state, action.event, action.nowMs);

    case "shift_extension_dialog":
      return { ...state, extensionDialogs: state.extensionDialogs.filter((d) => d.id !== action.dialogId) };

    case "push_snackbar":
      return { ...state, extensionSnackbars: pushSnackbarState(state, action.snackbar) };

    case "dismiss_snackbar":
      return { ...state, extensionSnackbars: state.extensionSnackbars.filter((s) => s.id !== action.id) };

    case "push_toast":
      return { ...state, extensionToasts: pushToastState(state, action.toast) };

    case "dismiss_toast":
      return { ...state, extensionToasts: state.extensionToasts.filter((t) => t.id !== action.id) };

    case "dismiss_widget":
      return { ...state, extensionWidgets: state.extensionWidgets.filter((w) => w.id !== action.id) };

    case "set_auto_compaction":
      return { ...state, autoCompactionEnabled: action.enabled };

    case "set_auto_retry":
      return { ...state, autoRetryEnabled: action.enabled };

    case "set_steering_mode":
      return { ...state, steeringMode: action.mode };

    case "set_follow_up_mode":
      return { ...state, followUpMode: action.mode };

    case "set_session_stats":
      return { ...state, sessionStats: action.stats };

    case "bash_started":
      return { ...state, bashRunning: true, bashOutput: `$ ${action.command}\n` };

    case "bash_finished": {
      const exitLabel = action.result.exitCode !== null ? `exit ${action.result.exitCode}` : "finished";
      const statusSuffix = action.result.cancelled ? " (cancelled)" : "";
      const bodyText = action.result.output.trim().length > 0 ? action.result.output : "(no output)";
      const truncationNote = action.result.truncated
        ? action.result.fullOutputPath
          ? `\n\n_Output truncated. Full output: \`${action.result.fullOutputPath}\`_`
          : "\n\n_Output truncated._"
        : "";
      return {
        ...state,
        bashRunning: false,
        bashOutput: action.result.output,
        messages: [
          ...state.messages,
          {
            id: nextClientId("bash"),
            role: "system",
            content: `\`$ ${action.command}\` — ${exitLabel}${statusSuffix}\n\n\`\`\`\n${bodyText}\n\`\`\`${truncationNote}`,
            timestamp: nowTimeLabel(),
          },
        ],
      };
    }

    case "bash_aborted":
      return { ...state, bashRunning: false };

    case "open_settings_modal":
      return { ...state, settingsModalOpen: true, settingsModalTab: action.tab ?? state.settingsModalTab };

    case "close_settings_modal":
      return { ...state, settingsModalOpen: false };

    case "set_editor_prefill":
      return {
        ...state,
        editorPrefillText: action.text,
        editorPrefillAttachments:
          action.attachments && action.attachments.length > 0 ? action.attachments : null,
      };

    case "consume_editor_prefill":
      return { ...state, editorPrefillText: null, editorPrefillAttachments: null };

    case "turn_reverted": {
      const hasSession = state.sessions.some((s) => s.id === action.session.id);
      const nextSessions = hasSession
        ? state.sessions.map((s) => (s.id === action.session.id ? action.session : s))
        : [action.session, ...state.sessions];
      return {
        ...state,
        sessions: nextSessions,
        activeProjectId: action.session.projectId || state.activeProjectId,
        activeSessionId: action.session.id,
        messages: action.messages,
        isStreaming: false,
        ignoreStaleTurnEvents: true,
        liveTools: [],
        retryBanner: null,
        pendingQueue: [],
        serverPendingQueueCount: 0,
        pendingQueueCount: 0,
        activeTurnStartedAtMs: null,
        canRedoRevert: action.canRedo,
        lastRevertedFiles: action.revertedFiles,
        editorPrefillText: action.restoredPrompt !== null ? action.restoredPrompt : state.editorPrefillText,
        editorPrefillAttachments:
          action.restoredAttachments && action.restoredAttachments.length > 0
            ? action.restoredAttachments
            : state.editorPrefillAttachments,
      };
    }

    case "revert_redone":
      return { ...state, canRedoRevert: false, lastRevertedFiles: [] };

    case "set_ui_settings": {
      const nextSecs =
        action.settings.autoBackgroundAfterSecs !== undefined &&
        Number.isFinite(action.settings.autoBackgroundAfterSecs)
          ? Math.max(0, Math.floor(action.settings.autoBackgroundAfterSecs))
          : state.autoBackgroundAfterSecs;
      const nextMode =
        action.settings.thinkingDisplayMode !== undefined &&
        isThinkingDisplayMode(action.settings.thinkingDisplayMode)
          ? action.settings.thinkingDisplayMode
          : state.thinkingDisplayMode;
      return {
        ...state,
        autoBackgroundAfterSecs: nextSecs,
        thinkingDisplayMode: nextMode,
      };
    }

    case "toggle_thinking_expanded": {
      const current = isThinkingExpanded(
        state.thinkingDisplayMode,
        state.thinkingExpandedOverrides,
        action.messageId
      );
      return {
        ...state,
        thinkingExpandedOverrides: {
          ...state.thinkingExpandedOverrides,
          [action.messageId]: !current,
        },
      };
    }

    case "open_subagent_tab": {
      const parentTitle = displaySessionName(
        state.sessions.find((s) => s.id === action.parentSessionId)?.name
      );
      const tabsWithParent = upsertMainTab(state.openTabs, action.parentSessionId, parentTitle);
      const nextSubTab: WorkspaceTab = {
        kind: "subagent",
        taskId: action.taskId,
        parentSessionId: action.parentSessionId,
        title: action.title.trim() || action.taskId,
        status: action.status,
        ...(action.repoPath !== undefined ? { repoPath: action.repoPath } : {}),
      };
      const existingIdx = tabsWithParent.findIndex(
        (tab) => tab.kind === "subagent" && tab.taskId === action.taskId
      );
      const nextTabs =
        existingIdx >= 0
          ? tabsWithParent.map((tab, idx) => (idx === existingIdx ? nextSubTab : tab))
          : [...tabsWithParent, nextSubTab];
      return {
        ...state,
        openTabs: nextTabs,
        activeTabId: subagentTabId(action.taskId),
      };
    }

    case "select_tab": {
      const matched = state.openTabs.find((tab) => workspaceTabId(tab) === action.tabId);
      if (!matched) return state;
      return {
        ...state,
        activeTabId: action.tabId,
      };
    }

    case "forget_session": {
      const targetId = action.sessionId;
      const nextTabs = state.openTabs.filter((tab) =>
        tab.kind === "main" ? tab.sessionId !== targetId : tab.parentSessionId !== targetId
      );
      const nextBuffers = { ...state.sessionBuffers };
      delete nextBuffers[targetId];
      const nextStreamingIds = state.streamingSessionIds.filter((id) => id !== targetId);
      const stillActive = nextTabs.some((tab) => workspaceTabId(tab) === state.activeTabId);
      const fallback = nextTabs.find((tab) => tab.kind === "main") ?? nextTabs[0];
      return {
        ...state,
        openTabs: nextTabs,
        activeTabId: stillActive ? state.activeTabId : (fallback ? workspaceTabId(fallback) : ""),
        sessionBuffers: nextBuffers,
        streamingSessionIds: nextStreamingIds,
      };
    }

    case "close_session_subagent_tabs": {
      const remaining = state.openTabs.filter(
        (tab) => !(tab.kind === "subagent" && tab.parentSessionId === action.sessionId)
      );
      if (remaining.length === state.openTabs.length) return state;
      const stillActive = remaining.some((tab) => workspaceTabId(tab) === state.activeTabId);
      const fallback = remaining.find((tab) => tab.kind === "main") ?? remaining[0];
      return {
        ...state,
        openTabs: remaining,
        activeTabId: stillActive ? state.activeTabId : (fallback ? workspaceTabId(fallback) : ""),
      };
    }

    case "close_tab": {
      const next = computeCloseTabState(state.openTabs, state.activeTabId, action.tabId);
      if (!next) return state;
      return {
        ...state,
        openTabs: next.openTabs,
        activeTabId: next.activeTabId,
      };
    }

    default: {
      const _exhaustive: never = action;
      return _exhaustive;
    }
  }
}

export function computeCloseTabState(
  openTabs: readonly WorkspaceTab[],
  activeTabId: string,
  closingTabId: string
): { readonly openTabs: readonly WorkspaceTab[]; readonly activeTabId: string } | null {
  const closingIdx = openTabs.findIndex((tab) => workspaceTabId(tab) === closingTabId);
  if (closingIdx < 0) return null;
  const closingTab = openTabs[closingIdx];
  if (openTabs.length <= 1) return null;
  const nextTabs = openTabs.filter((tab) => workspaceTabId(tab) !== closingTabId);
  if (activeTabId !== closingTabId) {
    return { openTabs: nextTabs, activeTabId };
  }
  let nextActiveTabId = "";
  if (closingTab.kind === "subagent") {
    const parentId = mainTabId(closingTab.parentSessionId);
    if (nextTabs.some((tab) => workspaceTabId(tab) === parentId)) {
      nextActiveTabId = parentId;
    }
  }
  if (!nextActiveTabId) {
    const neighbor = nextTabs[Math.min(closingIdx, nextTabs.length - 1)];
    const fallbackMain = nextTabs.find((tab) => tab.kind === "main");
    nextActiveTabId = fallbackMain
      ? workspaceTabId(fallbackMain)
      : neighbor
        ? workspaceTabId(neighbor)
        : "";
  }
  return { openTabs: nextTabs, activeTabId: nextActiveTabId };
}

export function piReducer(state: PiWorkspaceState, action: PiAction): PiWorkspaceState {
  const next = piReducerCore(state, action);
  if (!next.activeSessionId) return next;
  const syncedIds = syncStreamingSessionIds(
    next.streamingSessionIds,
    next.activeSessionId,
    next.isStreaming
  );
  return syncedIds === next.streamingSessionIds
    ? next
    : { ...next, streamingSessionIds: syncedIds };
}
