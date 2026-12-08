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
