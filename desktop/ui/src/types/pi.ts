export type ProviderApiKind =
  | "openai-completions"
  | "openai-responses"
  | "anthropic-messages"
  | "google-generative-ai";

export interface ModelOverrides {
  readonly context_window?: number;
  readonly max_tokens?: number;
  readonly reasoning?: boolean;
  readonly image_input?: boolean;
}

export interface PublicProviderProfile {
  readonly id: string;
  readonly name: string;
  readonly api: ProviderApiKind;
  readonly base_url: string;
  readonly sign_in_url: string | null;
  readonly models: readonly string[];
  readonly model_overrides?: Readonly<Record<string, ModelOverrides>>;
  readonly has_api_key: boolean;
}

export interface ProviderProfileInput {
  readonly id: string;
  readonly name: string;
  readonly api: ProviderApiKind;
  readonly base_url: string;
  readonly sign_in_url?: string | null;
  readonly models: readonly string[];
  /** Omitted preserves settings for retained models; an empty object clears all overrides. */
  readonly model_overrides?: Readonly<Record<string, ModelOverrides>>;
  /** `undefined` preserves existing key, `""` clears it, non-empty replaces it. */
  readonly api_key?: string;
}

export type ProviderModelScanInput = Pick<ProviderProfileInput, "api" | "base_url" | "api_key"> & {
  readonly provider_id?: string;
};

export type McpScope = "user" | "workspace";

export type McpTransport = "stdio" | "http";

export type McpExposure = "codemode" | "deferred" | "direct" | "hidden";

export interface McpServerEntry {
  readonly name: string;
  readonly scope: McpScope;
  readonly transport: McpTransport;
  readonly enabled: boolean;
  readonly command: string | null;
  readonly args: readonly string[];
  readonly cwd: string | null;
  readonly url: string | null;
  readonly env: Readonly<Record<string, string>>;
  readonly headers: Readonly<Record<string, string>>;
  readonly description: string | null;
  readonly timeout: number | null;
  readonly exposure: McpExposure | null;
}

export interface McpServerListResponse {
  readonly config_path: string;
  readonly servers: readonly McpServerEntry[];
}

export interface McpServerInput {
  readonly name: string;
  readonly transport: McpTransport;
  readonly enabled: boolean;
  readonly command?: string | null;
  readonly args?: readonly string[];
  readonly cwd?: string | null;
  readonly url?: string | null;
  readonly env?: Readonly<Record<string, string>>;
  readonly headers?: Readonly<Record<string, string>>;
  readonly description?: string | null;
  readonly timeout?: number | null;
  readonly exposure?: McpExposure | null;
}

export type AllowedRasterMime = "image/png" | "image/jpeg" | "image/webp" | "image/gif";

export const ALLOWED_RASTER_MIMES: ReadonlySet<string> = new Set<AllowedRasterMime>([
  "image/png",
  "image/jpeg",
  "image/webp",
  "image/gif",
]);

export function isAllowedRasterMime(mime: string): mime is AllowedRasterMime {
  return ALLOWED_RASTER_MIMES.has(mime.trim().toLowerCase());
}

export interface PendingAttachment {
  readonly id?: string;
  readonly filename: string;
  readonly mime_type: AllowedRasterMime;
  readonly base64_data: string;
  readonly size_bytes: number;
}

export interface PendingQueueItem {
  readonly id: string;
  readonly kind: "steer" | "followUp";
  readonly text: string;
  readonly attachments?: readonly PendingAttachment[];
  readonly createdAtMs: number;
}

export type ThinkingLevel = "off" | "minimal" | "low" | "medium" | "high" | "xhigh";

export function isThinkingLevel(raw: string | null): raw is ThinkingLevel {
  return (
    raw === "off" ||
    raw === "minimal" ||
    raw === "low" ||
    raw === "medium" ||
    raw === "high" ||
    raw === "xhigh"
  );
}

export interface ModelOption {
  readonly provider: string;
  readonly modelId: string;
  readonly label: string;
}

export function modelKey(model: Pick<ModelOption, "provider" | "modelId">): string {
  return `${model.provider}::${model.modelId}`;
}

export type PiCommandSource = "skill" | "prompt" | "extension" | "builtin" | string;

export interface SlashOrSkillCommand {
  readonly trigger: "/" | "$";
  readonly name: string;
  readonly description: string;
  readonly insertText: string;
  readonly source?: PiCommandSource;
  readonly location?: string;
}

export type PiCommandInfo = SlashOrSkillCommand;

export type PiQueueMode = "all" | "one-at-a-time";

export type SessionSettingsTab = "behavior" | "stats" | "commands";

export interface PiContextUsage {
  readonly tokens?: number | null;
  readonly contextWindow?: number | null;
  readonly percent?: number | null;
}

export interface PiSessionStats {
  readonly sessionFile?: string | null;
  readonly sessionId?: string | null;
  readonly userMessages?: number;
  readonly assistantMessages?: number;
  readonly toolCalls?: number;
  readonly toolResults?: number;
  readonly totalMessages?: number;
  readonly tokens?: {
    readonly input?: number;
    readonly output?: number;
    readonly cacheRead?: number;
    readonly cacheWrite?: number;
    readonly total?: number;
  };
  readonly cost?: number;
  readonly contextUsage?: PiContextUsage | null;
  readonly contextTokens?: number | null;
  readonly contextWindow?: number | null;
  readonly contextUsagePercent?: number | null;
}

export interface ResolvedContextUsage {
  readonly tokens: number | null;
  readonly contextWindow: number | null;
  readonly percent: number | null;
}

export function resolveContextUsage(stats: PiSessionStats | null | undefined): ResolvedContextUsage {
  if (!stats) return { tokens: null, contextWindow: null, percent: null };
  const nested = stats.contextUsage;
  const rawTokens = nested?.tokens ?? stats.contextTokens;
  const tokens = typeof rawTokens === "number" && Number.isFinite(rawTokens) && rawTokens >= 0 ? rawTokens : null;
  const rawWindow = nested?.contextWindow ?? stats.contextWindow;
  const contextWindow =
    typeof rawWindow === "number" && Number.isFinite(rawWindow) && rawWindow > 0 ? rawWindow : null;
  const rawPercent = nested?.percent ?? stats.contextUsagePercent;
  const percent =
    typeof rawPercent === "number" && Number.isFinite(rawPercent)
      ? Math.max(0, Math.min(100, rawPercent))
      : tokens !== null && contextWindow !== null
        ? Math.max(0, Math.min(100, (tokens / contextWindow) * 100))
        : null;
  return { tokens, contextWindow, percent };
}

export interface PiBashResult {
  readonly output: string;
  readonly exitCode: number | null;
  readonly cancelled: boolean;
  readonly truncated: boolean;
  readonly fullOutputPath?: string | null;
}

export interface ExtensionToastItem {
  readonly id: string;
  readonly message: string;
  readonly notifyType: "info" | "warning" | "error";
  readonly timestamp: string;
  readonly sessionId?: string;
}

export interface PiProject {
  readonly id: string;
  readonly name: string;
  readonly path: string;
}

export interface PiSessionSummary {
  readonly id: string;
  readonly projectId: string;
  readonly name: string;
  readonly path: string;
  readonly updatedAt: string;
  readonly messageCount: number;
  readonly parentSessionId?: string;
  readonly archived?: boolean;
}

export interface PiToolCallState {
  readonly id: string;
  readonly name: string;
  readonly status: "running" | "done" | "error";
  readonly command?: string;
  readonly argsSummary?: string;
  readonly exitCode?: number;
  readonly detail?: string;
  readonly partialOutput?: string;
}

export type PiTurnStep =
  | {
      readonly kind: "thinking";
      readonly id: string;
      readonly text: string;
      readonly streaming?: boolean;
      readonly startedAtMs?: number;
      readonly durationMs?: number;
    }
  | {
      readonly kind: "text";
      readonly id: string;
      readonly text: string;
      readonly streaming?: boolean;
    }
  | {
      readonly kind: "tool_call";
      readonly tool: PiToolCallState;
    };

export interface TrackedDelegationSummary {
  readonly tool_call_id: string;
  readonly task_id: string;
  readonly repo_path: string;
  readonly launch_finished: boolean;
}

export interface SubagentCompletionNotice {
  readonly taskId: string;
  readonly mode: string;
  readonly elapsedSecs: number;
  readonly status: string;
  readonly lifecycle?: string;
  readonly checking?: string;
  readonly reason?: string;
  readonly failureKind?: string;
  readonly evidencePath?: string;
  readonly phase?: string;
  readonly summary: string;
  readonly isError: boolean;
}

export interface SubagentNoticeDetails {
  readonly notices: readonly SubagentCompletionNotice[];
}

export interface PiChatMessage {
  readonly id: string;
  readonly role: "user" | "assistant" | "system" | "notice";
  readonly customType?: string;
  readonly custom_type?: string | null;
  readonly details?: unknown;
  readonly noticeDetails?: SubagentNoticeDetails;
  readonly content: string;
  readonly thinking?: string;
  readonly thinkingStartedAtMs?: number;
  readonly thinkingDurationMs?: number;
  readonly thinkingStreaming?: boolean;
  readonly timestamp: string;
  readonly streaming?: boolean;
  readonly attachments?: readonly PendingAttachment[];
  readonly toolCalls?: readonly PiToolCallState[];
  readonly steps?: readonly PiTurnStep[];
  readonly turnStartedAtMs?: number;
  readonly turnEndedAtMs?: number;
  readonly stopReason?: string | null;
  readonly errorMessage?: string | null;
}

export interface PiRetryBanner {
  readonly attempt: number;
  readonly maxAttempts: number;
  readonly delayMs: number;
  readonly errorMessage?: string | null;
}

export interface HistoryTreeNode {
  readonly id: string;
  readonly parentId: string | null;
  readonly role: "user" | "assistant" | "system" | "notice" | string;
  readonly preview: string;
  readonly timestamp: string;
  readonly depth: number;
  readonly isActiveBranch: boolean;
  readonly isActive?: boolean;
  readonly canFork?: boolean;
  readonly entryKind?: string | null;
  readonly summary?: string | null;
}

export interface ForkCandidate {
  readonly entryId: string;
  readonly role: "user" | "assistant";
  readonly preview: string;
  readonly timestamp: string;
}

export type DialogKind = "select" | "confirm" | "input" | "editor";

export type ExtensionUiAnswer =
  | { readonly kind: "cancelled" }
  | { readonly kind: "confirmed"; readonly data: boolean }
  | { readonly kind: "value"; readonly data: string };

export type PiUiEvent =
  | { readonly type: "agent_settled"; readonly summary: string | null }
  | { readonly type: "message_start"; readonly message_id: string | null; readonly role: string | null; readonly custom_type?: string | null }
  | {
      readonly type: "message_update";
      readonly message_id: string | null;
      readonly delta: string | null;
      readonly thinking_delta?: string | null;
      readonly content?: string | null;
      readonly thinking_content?: string | null;
      readonly thinking_phase?: "start" | "delta" | "end" | null;
    }
  | {
      readonly type: "message_end";
      readonly message_id: string | null;
      readonly stop_reason: string | null;
      readonly role?: string | null;
      readonly custom_type?: string | null;
      readonly details?: SubagentNoticeDetails | null;
      readonly text?: string | null;
      readonly thinking?: string | null;
      readonly attachments?: readonly PendingAttachment[] | null;
      readonly error_message?: string | null;
    }
  | { readonly type: "delegations_changed"; readonly delegations: readonly TrackedDelegationSummary[] }
  | { readonly type: "agent_start" }
  | { readonly type: "turn_start" }
  | { readonly type: "turn_end"; readonly summary: string | null }
  | { readonly type: "tool_execution_start"; readonly tool_call_id: string | null; readonly tool_name: string | null; readonly command?: string | null; readonly args_summary?: string | null }
  | { readonly type: "tool_execution_update"; readonly tool_call_id: string | null; readonly tool_name: string | null; readonly partial_output: string | null; readonly command?: string | null; readonly args_summary?: string | null }
  | { readonly type: "tool_execution_end"; readonly tool_call_id: string | null; readonly tool_name: string | null; readonly is_error: boolean; readonly result?: string | null; readonly exit_code?: number | null; readonly command?: string | null; readonly args_summary?: string | null }
  | { readonly type: "compaction_start"; readonly reason: string | null }
  | { readonly type: "compaction_end"; readonly aborted: boolean; readonly will_retry: boolean; readonly error_message: string | null; readonly summary: string | null }
  | {
      readonly type: "bash_execution_update";
      readonly command?: string | null;
      readonly output?: string | null;
      readonly is_error?: boolean;
      readonly chunk: string | null;
      readonly done: boolean;
      readonly exit_code: number | null;
      readonly truncated?: boolean;
      readonly full_output_path?: string | null;
    }
  | { readonly type: "session_info_changed"; readonly session_id: string | null; readonly name: string | null }
  | { readonly type: "thinking_level_changed"; readonly level: ThinkingLevel }
  | {
      readonly type: "queue_update";
      readonly pending_count: number | null;
      readonly steering?: readonly string[] | null;
      readonly follow_up?: readonly string[] | null;
    }
  | { readonly type: "auto_retry_start"; readonly attempt: number | null; readonly max_attempts: number | null; readonly delay_ms: number | null; readonly error_message?: string | null }
  | { readonly type: "auto_retry_end"; readonly attempt: number | null; readonly success: boolean | null; readonly final_error?: string | null }
  | { readonly type: "error"; readonly message: string }
  | { readonly type: "process_exited"; readonly exit_code: number | null; readonly stderr_tail: string | null }
  | {
      readonly type: "extension_ui_request";
      readonly id: string;
      readonly kind: DialogKind;
      readonly title: string | null;
      readonly description?: string | null;
      readonly message?: string | null;
      readonly placeholder?: string | null;
      readonly prefill?: string | null;
      readonly options: readonly string[];
      readonly timeout_ms: number | null;
      readonly deadline_ms?: number | null;
    }
  | { readonly type: "extension_ui_closed"; readonly id: string }
  | { readonly type: "extension_snackbar"; readonly id: string; readonly message: string; readonly tone: "info" | "error" }
  | { readonly type: "extension_widget"; readonly id: string; readonly title: string; readonly body: string; readonly dismissed?: boolean }
  | {
      readonly type: "extension_ui_effect";
      readonly method: string;
      readonly requestId?: string | null;
      readonly message?: string | null;
      readonly notifyType?: string | null;
      readonly statusKey?: string | null;
      readonly statusText?: string | null;
      readonly widgetKey?: string | null;
      readonly widgetLines?: readonly string[] | null;
      readonly title?: string | null;
      readonly text?: string | null;
    };

export interface PiBootstrapData {
  readonly projects: readonly PiProject[];
  readonly sessions: readonly PiSessionSummary[];
  readonly activeProjectId: string;
  readonly activeProjectPath?: string;
  readonly activeSessionId: string;
  readonly messages: readonly PiChatMessage[];
  readonly models: readonly ModelOption[];
  readonly selectedModel?: ModelOption | null;
  readonly thinkingLevels: readonly ThinkingLevel[];
  readonly thinkingLevel: ThinkingLevel;
  readonly commands: readonly SlashOrSkillCommand[];
  readonly providers: readonly PublicProviderProfile[];
  readonly autoCompactionEnabled?: boolean;
  readonly autoRetryEnabled?: boolean;
  readonly steeringMode?: PiQueueMode;
  readonly followUpMode?: PiQueueMode;
}

export type PiWorkspaceEvent =
  | { readonly kind: "workspace"; readonly generation: string; readonly payload: {
      readonly phase: "connected" | "switching" | "disconnected";
      readonly data: PiBootstrapData | null;
      readonly streaming: boolean;
    } }
  | { readonly kind: "pi"; readonly generation: string; readonly sessionId?: string | null; readonly payload: PiUiEvent }
  | { readonly kind: "bash_started"; readonly generation: string; readonly payload: string }
  | { readonly kind: "bash_finished"; readonly generation: string; readonly payload: { readonly command: string; readonly response: PiBashResult } }
  | { readonly kind: "bash_aborted"; readonly generation: string }
  | { readonly kind: "turn_reverted"; readonly generation: string; readonly payload: RevertTurnResult }
  | { readonly kind: "revert_redone"; readonly generation: string };

export interface ExportHtmlResult {
  readonly path: string;
  readonly html: string;
}

export interface PiCycleModelPayload {
  readonly provider?: string;
  readonly id?: string;
  readonly modelId?: string;
  readonly label?: string;
  readonly name?: string;
  readonly model?: unknown;
  readonly thinkingLevel?: string;
  readonly thinking_level?: string;
}

export interface PiCycleThinkingPayload {
  readonly level?: string;
  readonly thinkingLevel?: string;
  readonly thinking_level?: string;
}

export interface SessionWithMessages {
  readonly session: PiSessionSummary;
  readonly messages: readonly PiChatMessage[];
  readonly restoredPrompt?: string | null;
  readonly restoredAttachments?: readonly PendingAttachment[] | null;
}

export interface RevertTurnResult extends SessionWithMessages {
  readonly restoredPrompt: string | null;
  readonly restoredAttachments?: readonly PendingAttachment[] | null;
  readonly codeReverted: boolean;
  readonly revertedFiles: readonly string[];
  readonly canRedo: boolean;
  readonly codeRevertNote: string | null;
}

export type RevertTurnReport = Pick<RevertTurnResult, "codeReverted" | "revertedFiles" | "codeRevertNote">;

export interface RedoRevertResult {
  readonly restoredFiles: readonly string[];
}

export type ThinkingDisplayMode = "concise" | "verbose";

export function isThinkingDisplayMode(raw: unknown): raw is ThinkingDisplayMode {
  return raw === "concise" || raw === "verbose";
}

export interface UiSettings {
  readonly autoBackgroundAfterSecs: number;
  readonly thinkingDisplayMode: ThinkingDisplayMode;
}

export const DEFAULT_UI_SETTINGS: UiSettings = {
  autoBackgroundAfterSecs: 120,
  thinkingDisplayMode: "concise",
};

export interface GitRepoStatus {
  readonly isGitRepo: boolean;
  readonly branch: string | null;
  readonly detached: boolean;
  readonly dirtyCount: number;
  readonly stagedCount: number;
  readonly untrackedCount: number;
  readonly ahead: number;
  readonly behind: number;
}

export const EMPTY_GIT_REPO_STATUS: GitRepoStatus = {
  isGitRepo: false,
  branch: null,
  detached: false,
  dirtyCount: 0,
  stagedCount: 0,
  untrackedCount: 0,
  ahead: 0,
  behind: 0,
};
