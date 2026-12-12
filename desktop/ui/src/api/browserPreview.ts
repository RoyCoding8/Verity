import type { UnlistenFn } from "@tauri-apps/api/event";
import {
  modelKey,
  validateExternalSignInUrl,
  validateProviderBaseUrl,
  type ExportHtmlResult,
  type GitRepoStatus,
  type SubagentTranscriptView,
  type UiSettings,
  type ExtensionUiAnswer,
  type ForkCandidate,
  type HistoryTreeNode,
  type ModelOption,
  type PendingAttachment,
  type PiBashResult,
  type PiBootstrapData,
  type PiChatMessage,
  type PiCycleModelPayload,
  type PiCycleThinkingPayload,
  type PiProject,
  type PiSessionStats,
  type PiSessionSummary,
  type PiUiEvent,
  type ProviderProfileInput,
  type McpScope,
  type McpServerEntry,
  type McpServerInput,
  type McpServerListResponse,
  type PublicProviderProfile,
  type RedoRevertResult,
  type RevertTurnResult,
  type SessionWithMessages,
  type SlashOrSkillCommand,
  type ThinkingLevel,
} from "./tauri";

type EventListener = (event: PiUiEvent) => void;

const THINKING_LEVELS: readonly ThinkingLevel[] = ["off", "minimal", "low", "medium", "high", "xhigh"];

const PREVIEW_COMMANDS: readonly SlashOrSkillCommand[] = [
  { trigger: "/", name: "/compact", description: "Compact conversation history into a summary", insertText: "/compact ", source: "builtin" },
  { trigger: "/", name: "/fork", description: "Fork the current session from a message", insertText: "/fork", source: "builtin" },
  { trigger: "/", name: "/tree", description: "Open searchable session History Tree", insertText: "/tree", source: "builtin" },
  { trigger: "/", name: "/export", description: "Export current session as standalone HTML", insertText: "/export", source: "builtin" },
  { trigger: "/", name: "skill:kani-verify", description: "Run Kani formal verification skill", insertText: "/skill:kani-verify ", source: "skill", location: ".pi/skills/kani-verify/SKILL.md" },
  { trigger: "$", name: "$kani-verify", description: "Run Kani formal verification skill", insertText: "$kani-verify ", source: "skill" },
];

export class BrowserPreviewRuntime {
  private listeners = new Set<EventListener>();
  private seq = 100;
  private steeringQueue: Array<{ text: string; images: readonly PendingAttachment[] }> = [];
  private followUpQueue: Array<{ text: string; images: readonly PendingAttachment[] }> = [];
  private activeTimers: Array<ReturnType<typeof setTimeout>> = [];
  private lastRevertedFiles: string[] = [];

  private projects: PiProject[] = [
    { id: "proj-verity", name: "verity", path: "/workspace/verity" },
    { id: "proj-pi-ext", name: "pi-extensions", path: "/workspace/pi-extensions" },
  ];

  private sessions: PiSessionSummary[] = [
    { id: "sess-1", projectId: "proj-verity", name: "Kani scope verification", path: "/workspace/verity/.pi/sessions/sess-1.jsonl", updatedAt: "2m ago", messageCount: 2 },
    { id: "sess-2", projectId: "proj-verity", name: "MD3 desktop workspace", path: "/workspace/verity/.pi/sessions/sess-2.jsonl", updatedAt: "18m ago", messageCount: 1 },
    { id: "sess-3", projectId: "proj-pi-ext", name: "Extension UI bridge", path: "/workspace/pi-extensions/.pi/sessions/sess-3.jsonl", updatedAt: "1h ago", messageCount: 1 },
  ];

  private activeProjectId = "proj-verity";
  private activeSessionId = "sess-1";

  private messagesBySession = new Map<string, PiChatMessage[]>([
    ["sess-1", [
      { id: "msg-1", role: "user", content: "Verify that `check_scope` rejects path traversal outside the write scope.", timestamp: "10:12 AM" },
      {
        id: "msg-2",
        role: "assistant",
        content: "Checked **write-scope invariants** in `crates/verity-core/src/scope.rs` and ran the Kani harness with 0 hygiene violations.",
        thinking: "Inspecting **`check_scope`** bounds and running `cargo test -p verity-core` to confirm traversal rejection.",
        timestamp: "10:12 AM",
        toolCalls: [
          {
            id: "tc-init-1",
            name: "bash",
            status: "done",
            command: "cargo test -p verity-core --lib scope",
            partialOutput: "running 2 tests\ntest scope::rejects_parent_traversal ... ok\ntest scope::accepts_in_scope_path ... ok",
          },
        ],
        steps: [
          {
            kind: "thinking",
            id: "step-init-think",
            text: "Inspecting **`check_scope`** bounds and running `cargo test -p verity-core` to confirm traversal rejection.",
            streaming: false,
            durationMs: 1400,
          },
          {
            kind: "tool_call",
            tool: {
              id: "tc-init-1",
              name: "bash",
              status: "done",
              command: "cargo test -p verity-core --lib scope",
              partialOutput: "running 2 tests\ntest scope::rejects_parent_traversal ... ok\ntest scope::accepts_in_scope_path ... ok",
            },
          },
          {
            kind: "text",
            id: "step-init-text",
            text: "Checked **write-scope invariants** in `crates/verity-core/src/scope.rs` and ran the Kani harness with 0 hygiene violations.",
            streaming: false,
          },
        ],
      },
      {
        id: "msg-notice-1",
        role: "notice",
        customType: "verity-subagent-complete",
        content: "Subagent **scope-audit** finished with `0` hygiene violations.",
        timestamp: "10:13 AM",
      },
    ]],
    ["sess-2", [{ id: "msg-20", role: "user", content: "Wire up dynamic Material Design 3 tokens from `#1A5FB4`.", timestamp: "9:55 AM" }]],
    ["sess-3", [{ id: "msg-30", role: "assistant", content: "Ready to test FIFO extension dialogs.", timestamp: "9:10 AM" }]],
  ]);

  private models: ModelOption[] = [
    { provider: "anthropic", modelId: "claude-sonnet-5-5", label: "Claude Sonnet 5.5" },
    { provider: "openai", modelId: "gpt-6.1-sol", label: "GPT-6.1 Sol" },
    { provider: "google", modelId: "gemini-2.5-pro", label: "Gemini 2.5 Pro" },
    { provider: "local-vllm", modelId: "qwen-2.5-coder-32b", label: "Qwen 2.5 Coder 32B" },
  ];

  private selectedModel: ModelOption = this.models[0];
  private thinkingLevel: ThinkingLevel = "medium";
  private uiSettings: UiSettings = { autoBackgroundAfterSecs: 120, thinkingDisplayMode: "concise" };
  private gitStatusByPath = new Map<string, GitRepoStatus>([
    [
      "/workspace/verity",
      { isGitRepo: true, branch: "main", detached: false, dirtyCount: 2, stagedCount: 1, untrackedCount: 1, ahead: 1, behind: 0 },
    ],
  ]);

  private mcpServers: Record<string, McpServerEntry[]> = { user: [] };

  private providers: PublicProviderProfile[] = [
    { id: "anthropic", name: "Anthropic", api: "anthropic-messages", base_url: "https://api.anthropic.com/v1", sign_in_url: "https://console.anthropic.com", models: ["claude-sonnet-5-5", "claude-opus-5"], has_api_key: true },
    { id: "local-vllm", name: "Local vLLM", api: "openai-completions", base_url: "http://127.0.0.1:8000/v1", sign_in_url: null, models: ["qwen-2.5-coder-32b"], has_api_key: false },
  ];

  subscribe(listener: EventListener): UnlistenFn {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  }

  private emit(event: PiUiEvent): void {
    for (const listener of this.listeners) listener(event);
  }

  private nowLabel(): string {
    return new Date().toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
  }

  private activeMessages(): PiChatMessage[] {
    return this.messagesBySession.get(this.activeSessionId) ?? [];
  }

  private updateSessionCount(sessionId: string): void {
    const count = (this.messagesBySession.get(sessionId) ?? []).length;
    this.sessions = this.sessions.map((s) => (s.id === sessionId ? { ...s, messageCount: count, updatedAt: "Just now" } : s));
  }

  bootstrap(): PiBootstrapData {
    return {
      projects: [...this.projects],
      sessions: [...this.sessions],
      activeProjectId: this.activeProjectId,
      activeProjectPath: this.projects.find((p) => p.id === this.activeProjectId)?.path,
      activeSessionId: this.activeSessionId,
      messages: [...this.activeMessages()],
      models: [...this.models],
      selectedModel: this.selectedModel,
      thinkingLevels: THINKING_LEVELS,
      thinkingLevel: this.thinkingLevel,
      commands: PREVIEW_COMMANDS,
      providers: [...this.providers],
    };
  }

  switchSession(sessionId: string): SessionWithMessages | null {
    const session = this.sessions.find((s) => s.id === sessionId);
    if (!session) return null;
    this.resetTurnState();
    this.activeSessionId = session.id;
    this.activeProjectId = session.projectId;
    return { session, messages: [...this.activeMessages()] };
  }

  newSession(projectId: string, parentSessionId?: string): PiSessionSummary {
    this.resetTurnState();
    const id = `sess-${++this.seq}`;
    const created: PiSessionSummary = {
      id,
      projectId,
      name: parentSessionId ? `Fork ${this.seq}` : `New session ${this.seq}`,
      path: `/workspace/${projectId}/.pi/sessions/${id}.jsonl`,
      updatedAt: "Just now",
      messageCount: 0,
      parentSessionId,
    };
    this.sessions = [created, ...this.sessions];
    this.messagesBySession.set(id, []);
    this.activeProjectId = projectId;
    this.activeSessionId = id;
    return created;
  }

  renameSession(sessionId: string, name: string): PiSessionSummary | null {
    const trimmed = name.trim();
    if (!trimmed) return null;
    let updated: PiSessionSummary | null = null;
    this.sessions = this.sessions.map((s) => (s.id === sessionId ? (updated = { ...s, name: trimmed }) : s));
    return updated;
  }

  archiveSession(sessionId: string, archived: boolean): PiBootstrapData {
    this.sessions = this.sessions.map((s) => (s.id === sessionId ? { ...s, archived } : s));
    if (archived && this.activeSessionId === sessionId) {
      this.resetTurnState();
      const next =
        this.sessions.find((s) => s.projectId === this.activeProjectId && !s.archived) ??
        this.sessions.find((s) => !s.archived);
      this.activeSessionId = next?.id ?? "";
      if (next) this.activeProjectId = next.projectId;
    }
    return this.bootstrap();
  }

  deleteSession(sessionId: string): PiBootstrapData {
    const wasActive = this.activeSessionId === sessionId;
    if (wasActive) this.resetTurnState();
    this.sessions = this.sessions.filter((s) => s.id !== sessionId);
    this.messagesBySession.delete(sessionId);
    if (wasActive) {
      const next =
        this.sessions.find((s) => s.projectId === this.activeProjectId && !s.archived) ??
        this.newSession(this.activeProjectId);
      this.activeSessionId = next.id;
    }
    return this.bootstrap();
  }

  getHistoryTree(): readonly HistoryTreeNode[] {
    const msgs = this.activeMessages();
    return msgs.map((m, idx) => ({
      id: m.id,
      parentId: idx === 0 ? null : msgs[idx - 1].id,
      role: m.role,
      preview: m.content.replace(/\s+/g, " ").slice(0, 120),
      timestamp: m.timestamp,
      depth: idx,
      isActiveBranch: true,
    }));
  }

  getForkCandidates(): readonly ForkCandidate[] {
    return this.activeMessages()
      .filter((m): m is PiChatMessage & { role: "user" | "assistant" } => m.role !== "system")
      .map((m) => ({ entryId: m.id, role: m.role, preview: m.content.replace(/\s+/g, " ").slice(0, 140), timestamp: m.timestamp }));
  }

  private branchSession(messages: readonly PiChatMessage[], title: string): SessionWithMessages {
    const created = this.newSession(this.activeProjectId, this.activeSessionId);
    const renamed = this.renameSession(created.id, title) ?? created;
    this.messagesBySession.set(renamed.id, [...messages]);
    this.updateSessionCount(renamed.id);
    return { session: { ...renamed, messageCount: messages.length }, messages: [...messages] };
  }

  forkAt(entryId: string): SessionWithMessages {
    const source = this.activeMessages();
    const idx = source.findIndex((m) => m.id === entryId);
    return this.branchSession(idx >= 0 ? source.slice(0, idx + 1) : source, `Fork @ ${entryId}`);
  }

  cloneSession(): SessionWithMessages {
    const current = this.sessions.find((s) => s.id === this.activeSessionId);
    return this.branchSession(this.activeMessages(), `${current?.name ?? "Session"} (clone)`);
  }

  exportHtml(): ExportHtmlResult {
    const title = this.sessions.find((s) => s.id === this.activeSessionId)?.name ?? "Pi Session";
    const esc = (s: string) =>
      s.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;").replace(/"/g, "&quot;").replace(/'/g, "&#39;");
    const body = this.activeMessages()
      .map((m) => {
        const thinking = m.thinking ? `<details><summary>Thinking</summary><pre>${esc(m.thinking)}</pre></details>` : "";
        return `<article><strong>${esc(m.role)}</strong> <small>${esc(m.timestamp)}</small>${thinking}<pre>${esc(m.content)}</pre></article>`;
      })
      .join("\n");
    return {
      path: `/tmp/${this.activeSessionId}.html`,
      html: `<!doctype html><html><head><meta charset="utf-8"><title>${esc(title)}</title></head><body><h1>${esc(title)}</h1>${body}</body></html>`,
    };
  }

  setModel(provider: string, modelId: string): ModelOption {
    this.selectedModel =
      this.models.find((m) => m.provider === provider && m.modelId === modelId) ?? { provider, modelId, label: modelId };
    return this.selectedModel;
  }

  setThinkingLevel(level: ThinkingLevel): ThinkingLevel {
    this.thinkingLevel = level;
    return level;
  }

  private clearTimers(): void {
    for (const timer of this.activeTimers) clearTimeout(timer);
    this.activeTimers = [];
  }

  private resetTurnState(): void {
    this.clearTimers();
    this.steeringQueue = [];
    this.followUpQueue = [];
  }

  private emitQueueUpdate(): void {
    const steering = this.steeringQueue.map((item) => item.text);
    const follow_up = this.followUpQueue.map((item) => item.text);
    this.emit({
      type: "queue_update",
      pending_count: steering.length + follow_up.length,
      steering,
      follow_up,
    });
  }

  private schedule(delayMs: number, fn: () => void): void {
    const timer = setTimeout(() => {
      this.activeTimers = this.activeTimers.filter((t) => t !== timer);
      fn();
    }, delayMs);
    this.activeTimers.push(timer);
  }

  private runTurn(sid: string, promptText: string, includeUserAppend: boolean, images: readonly PendingAttachment[] = []): void {
    const trimmed = promptText.trim();
    if (includeUserAppend) {
      const userMsg: PiChatMessage = {
        id: `msg-${++this.seq}`,
        role: "user",
        content: trimmed,
        timestamp: this.nowLabel(),
        attachments: images.length > 0 ? [...images] : undefined,
      };
      this.messagesBySession.set(sid, [...(this.messagesBySession.get(sid) ?? []), userMsg]);
      this.updateSessionCount(sid);
    }

    const replyId = `msg-${++this.seq}`;
    const toolId = `tc-${++this.seq}`;
    const thinkText = `Reviewing workspace context for "${trimmed || "attachment"}" before running checks.`;
    const introText = "Checking the target module and verifying constraints.";
    const finalText = `[preview · ${this.selectedModel.label}] ${trimmed || "Processed attachment."}`;
    const fullContent = `${introText}\n\n${finalText}`;

    const commitAssistant = () => {
      const assistantMsg: PiChatMessage = {
        id: replyId,
        role: "assistant",
        content: fullContent,
        thinking: thinkText,
        timestamp: this.nowLabel(),
        toolCalls: [{ id: toolId, name: "read", status: "done", detail: "check_scope verified", partialOutput: "check_scope verified" }],
        steps: [
          { kind: "thinking", id: `${replyId}:think:0`, text: thinkText, streaming: false },
          { kind: "text", id: `${replyId}:text:1`, text: introText, streaming: false },
          { kind: "tool_call", tool: { id: toolId, name: "read", status: "done", detail: "check_scope verified", partialOutput: "check_scope verified" } },
          { kind: "text", id: `${replyId}:text:3`, text: finalText, streaming: false },
        ],
      };
      this.messagesBySession.set(sid, [...(this.messagesBySession.get(sid) ?? []), assistantMsg]);
      this.updateSessionCount(sid);
    };

    const promoteNextQueued = () => {
      const next = this.steeringQueue.shift() ?? this.followUpQueue.shift();
      if (!next) {
        this.emit({ type: "agent_settled", summary: "Turn complete" });
        return;
      }
      this.emitQueueUpdate();
      this.emit({ type: "message_end", message_id: `msg-${++this.seq}`, role: "user", stop_reason: null, text: next.text });
      this.runTurn(sid, next.text, true, next.images);
    };

    if (typeof window === "undefined") {
      commitAssistant();
      this.emit({ type: "agent_start" });
      this.emit({ type: "turn_start" });
      this.emit({ type: "message_start", message_id: replyId, role: "assistant" });
      this.emit({ type: "message_update", message_id: replyId, delta: null, thinking_delta: thinkText });
      this.emit({ type: "message_update", message_id: replyId, delta: introText });
      this.emit({ type: "tool_execution_start", tool_call_id: toolId, tool_name: "read" });
      this.emit({ type: "tool_execution_update", tool_call_id: toolId, tool_name: "read", partial_output: "reading crates/verity-core/src/scope.rs..." });
      this.emit({ type: "tool_execution_end", tool_call_id: toolId, tool_name: "read", is_error: false, result: "check_scope verified" });
      this.emit({ type: "message_update", message_id: replyId, delta: finalText });
      this.emit({ type: "message_end", message_id: replyId, stop_reason: "end_turn" });
      promoteNextQueued();
      return;
    }

    this.emit({ type: "agent_start" });
    this.emit({ type: "turn_start" });
    this.emit({ type: "message_start", message_id: replyId, role: "assistant" });
    this.schedule(80, () => {
      this.emit({ type: "message_update", message_id: replyId, delta: null, thinking_delta: thinkText });
    });
    this.schedule(240, () => {
      this.emit({ type: "message_update", message_id: replyId, delta: introText });
    });
    this.schedule(420, () => {
      this.emit({ type: "tool_execution_start", tool_call_id: toolId, tool_name: "read" });
    });
    this.schedule(700, () => {
      this.emit({ type: "tool_execution_update", tool_call_id: toolId, tool_name: "read", partial_output: "reading crates/verity-core/src/scope.rs..." });
    });
    this.schedule(980, () => {
      this.emit({ type: "tool_execution_end", tool_call_id: toolId, tool_name: "read", is_error: false, result: "check_scope verified" });
    });
    this.schedule(1180, () => {
      this.emit({ type: "message_update", message_id: replyId, delta: finalText });
    });
    this.schedule(1360, () => {
      commitAssistant();
      this.emit({ type: "message_end", message_id: replyId, stop_reason: "end_turn" });
      promoteNextQueued();
    });
  }

  sendPrompt(message: string, images: readonly PendingAttachment[]): void {
    this.runTurn(this.activeSessionId, message, true, images);
  }

  steer(message: string, images: readonly PendingAttachment[] = []): void {
    this.steeringQueue.push({ text: message.trim(), images: [...images] });
    this.emitQueueUpdate();
  }

  followUp(message: string, images: readonly PendingAttachment[] = []): void {
    this.followUpQueue.push({ text: message.trim(), images: [...images] });
    this.emitQueueUpdate();
  }

  clearQueue(): void {
    this.steeringQueue = [];
    this.followUpQueue = [];
    this.emitQueueUpdate();
  }

  abort(): void {
    this.resetTurnState();
    this.emitQueueUpdate();
    this.emit({ type: "agent_settled", summary: "Aborted by user" });
  }

  abortRetry(): void {
    this.emit({ type: "auto_retry_end", attempt: 1, success: false, final_error: "Retry aborted by user" });
    this.emit({ type: "agent_settled", summary: "Retry aborted by user" });
  }

  compactSession(customInstructions?: string): void {
    this.emit({ type: "compaction_start", reason: customInstructions ?? "manual" });
    this.emit({ type: "compaction_end", aborted: false, will_retry: false, error_message: null, summary: "Compacted session history." });
  }

  pickProjectFolder(): string | null {
    return `/workspace/project-${++this.seq}`;
  }

  addProject(path: string): PiBootstrapData {
    const trimmed = path.trim();
    if (trimmed) {
      const existing = this.projects.find((p) => p.path === trimmed);
      if (existing) {
        this.activeProjectId = existing.id;
      } else {
        const id = `proj-${++this.seq}`;
        this.projects = [...this.projects, { id, name: trimmed.split("/").filter(Boolean).pop() ?? trimmed, path: trimmed }];
        this.activeSessionId = this.newSession(id).id;
      }
    }
    return this.bootstrap();
  }

  removeProject(path: string): PiBootstrapData {
    const trimmed = path.trim();
    const target = this.projects.find((p) => p.path === trimmed || p.id === trimmed);
    if (target) {
      this.projects = this.projects.filter((p) => p.id !== target.id);
      this.sessions = this.sessions.filter((s) => s.projectId !== target.id);
      if (this.activeProjectId === target.id) {
        this.activeProjectId = this.projects[0]?.id ?? "";
        this.activeSessionId = this.sessions.find((s) => s.projectId === this.activeProjectId)?.id ?? "";
      }
    }
    return this.bootstrap();
  }

  switchProject(path: string): PiBootstrapData {
    this.resetTurnState();
    const trimmed = path.trim();
    const target = this.projects.find((p) => p.path === trimmed || p.id === trimmed);
    if (target) {
      this.activeProjectId = target.id;
      this.activeSessionId = this.sessions.find((s) => s.projectId === target.id)?.id ?? "";
    }
    return this.bootstrap();
  }

  runBash(command: string): PiBashResult {
    return { output: `$ ${command}\n[preview]`, exitCode: 0, cancelled: false, truncated: false, fullOutputPath: null };
  }

  abortBash(): void {}

  getSessionStats(): PiSessionStats {
    const msgs = this.activeMessages();
    return {
      sessionId: this.activeSessionId || null,
      totalMessages: msgs.length,
      contextTokens: 20480,
      contextWindow: 320000,
      contextUsagePercent: 6.4,
    };
  }

  getLastAssistantText(): string | null {
    return [...this.activeMessages()].reverse().find((m) => m.role === "assistant" && m.content.trim().length > 0)?.content ?? null;
  }

  cycleModel(): PiCycleModelPayload | null {
    if (this.models.length === 0) return null;
    const idx = this.models.findIndex((m) => modelKey(m) === modelKey(this.selectedModel));
    this.selectedModel = this.models[(idx + 1) % this.models.length];
    return { provider: this.selectedModel.provider, id: this.selectedModel.modelId, model: this.selectedModel };
  }

  cycleThinkingLevel(): PiCycleThinkingPayload {
    const next = THINKING_LEVELS[(THINKING_LEVELS.indexOf(this.thinkingLevel) + 1) % THINKING_LEVELS.length];
    this.thinkingLevel = next;
    this.emit({ type: "thinking_level_changed", level: next });
    return { level: next };
  }

  revertTurn(entryId: string, revertCode: boolean, userTurnIndex?: number, promptText?: string): RevertTurnResult {
    const source = this.activeMessages();
    let idx = source.findIndex((m) => m.id === entryId);
    if (idx < 0 && userTurnIndex !== undefined && userTurnIndex >= 0) {
      let seen = 0;
      idx = source.findIndex((m) => m.role === "user" && seen++ === userTurnIndex);
    }
    if (idx < 0 && promptText?.trim()) {
      const target = promptText.trim();
      idx = source.findIndex((m) => m.role === "user" && m.content.trim() === target);
    }
    const restoredPrompt = idx >= 0 ? source[idx].content : (promptText ?? null);
    const sliced = idx >= 0 ? source.slice(0, idx) : [...source];
    this.messagesBySession.set(this.activeSessionId, sliced);
    this.updateSessionCount(this.activeSessionId);
    const session: PiSessionSummary = this.sessions.find((s) => s.id === this.activeSessionId) ?? {
      id: this.activeSessionId, projectId: this.activeProjectId, name: "Session",
      path: `/workspace/${this.activeProjectId}/.pi/sessions/${this.activeSessionId}.jsonl`, updatedAt: "Just now", messageCount: sliced.length,
    };
    const revertedFiles = revertCode ? ["crates/verity-core/src/scope.rs"] : [];
    this.lastRevertedFiles = revertedFiles;
    return { session, messages: sliced, restoredPrompt, codeReverted: revertCode, revertedFiles, canRedo: revertCode, codeRevertNote: null };
  }

  redoRevert(): RedoRevertResult {
    const restoredFiles = [...this.lastRevertedFiles];
    this.lastRevertedFiles = [];
    return { restoredFiles };
  }

  respondExtensionUi(dialogId: string, answer: ExtensionUiAnswer): void {
    const label = answer.kind === "cancelled" ? "cancelled" : answer.kind === "confirmed" ? (answer.data ? "confirmed" : "declined") : answer.data;
    this.emit({ type: "extension_snackbar", id: `sb-${++this.seq}`, message: `Extension dialog ${dialogId}: ${label}`, tone: "info" });
  }

  listProviders(): readonly PublicProviderProfile[] {
    return [...this.providers];
  }

  upsertProvider(input: ProviderProfileInput): PublicProviderProfile {
    const baseErr = validateProviderBaseUrl(input.base_url);
    if (baseErr) throw new Error(baseErr);
    if (input.sign_in_url) {
      const signErr = validateExternalSignInUrl(input.sign_in_url);
      if (signErr) throw new Error(signErr);
    }
    const existing = this.providers.find((p) => p.id === input.id);
    const models = Array.from(new Set(input.models.map((model) => model.trim()).filter(Boolean)));
    const modelOverrides = input.model_overrides ?? Object.fromEntries(
      Object.entries(existing?.model_overrides ?? {}).filter(([model]) => models.includes(model)),
    );
    for (const [model, settings] of Object.entries(modelOverrides)) {
      if (!models.includes(model)) throw new Error(`model overrides reference unknown model '${model}'`);
      const context = settings.context_window ?? 128000;
      const output = settings.max_tokens ?? Math.min(16384, context);
      if (!Number.isInteger(context) || context <= 0 || context > 4294967295 ||
          !Number.isInteger(output) || output <= 0 || output > context) {
        throw new Error(`model '${model}' requires positive token limits and max output tokens <= context window`);
      }
    }
    const saved: PublicProviderProfile = {
      id: input.id.trim(),
      name: input.name.trim(),
      api: input.api,
      base_url: input.base_url.trim(),
      sign_in_url: input.sign_in_url?.trim() || null,
      models,
      model_overrides: modelOverrides,
      has_api_key: input.api_key === undefined ? (existing?.has_api_key ?? false) : input.api_key.length > 0,
    };
    this.providers = existing
      ? this.providers.map((p) => (p.id === saved.id ? saved : p))
      : [...this.providers, saved].sort((a, b) => a.id.localeCompare(b.id));
    return saved;
  }

  deleteProvider(id: string): boolean {
    const before = this.providers.length;
    this.providers = this.providers.filter((p) => p.id !== id);
    return this.providers.length < before;
  }

  private mcpKey(scope: McpScope, projectPath: string | null): string {
    return scope === "workspace" ? `workspace:${projectPath ?? ""}` : "user";
  }

  listMcpServers(scope: McpScope, projectPath: string | null): McpServerListResponse {
    const key = this.mcpKey(scope, projectPath);
    const config_path =
      scope === "workspace" && projectPath ? `${projectPath}/.pi/mcp.json` : "~/.pi/agent/mcp.json";
    return { config_path, servers: [...(this.mcpServers[key] ?? [])] };
  }

  upsertMcpServer(
    scope: McpScope,
    input: McpServerInput,
    projectPath: string | null
  ): McpServerEntry {
    const key = this.mcpKey(scope, projectPath);
    const list = this.mcpServers[key] ?? [];
    const saved: McpServerEntry = {
      name: input.name.trim(),
      scope,
      transport: input.transport,
      enabled: input.enabled,
      command: input.transport === "stdio" ? (input.command?.trim() ?? null) : null,
      args: input.transport === "stdio" ? [...(input.args ?? [])] : [],
      cwd: input.transport === "stdio" ? (input.cwd?.trim() || null) : null,
      url: input.transport === "http" ? (input.url?.trim() ?? null) : null,
      env: input.transport === "stdio" ? { ...(input.env ?? {}) } : {},
      headers: input.transport === "http" ? { ...(input.headers ?? {}) } : {},
      description: input.description?.trim() || null,
      timeout: input.timeout ?? null,
      exposure: input.exposure ?? null,
    };
    const next = list.some((s) => s.name === saved.name)
      ? list.map((s) => (s.name === saved.name ? saved : s))
      : [...list, saved].sort((a, b) => a.name.localeCompare(b.name));
    this.mcpServers[key] = next;
    return saved;
  }

  setMcpServerEnabled(
    scope: McpScope,
    name: string,
    enabled: boolean,
    projectPath: string | null
  ): McpServerEntry {
    const key = this.mcpKey(scope, projectPath);
    const list = this.mcpServers[key] ?? [];
    const target = list.find((s) => s.name === name);
    if (!target) throw new Error(`MCP server '${name}' not found`);
    const updated: McpServerEntry = { ...target, enabled };
    this.mcpServers[key] = list.map((s) => (s.name === name ? updated : s));
    return updated;
  }

  deleteMcpServer(scope: McpScope, name: string, projectPath: string | null): boolean {
    const key = this.mcpKey(scope, projectPath);
    const list = this.mcpServers[key] ?? [];
    const next = list.filter((s) => s.name !== name);
    this.mcpServers[key] = next;
    return next.length < list.length;
  }

  getUiSettings(): UiSettings {
    return { ...this.uiSettings };
  }

  setUiSettings(settings: UiSettings): UiSettings {
    this.uiSettings = {
      autoBackgroundAfterSecs: Math.max(0, Math.floor(settings.autoBackgroundAfterSecs)),
      thinkingDisplayMode: settings.thinkingDisplayMode,
    };
    return { ...this.uiSettings };
  }

  openInFileExplorer(path: string): void {
    this.emit({
      type: "extension_snackbar",
      id: `sb-${++this.seq}`,
      message: `Preview: would open "${path}" in File Explorer`,
      tone: "info",
    });
  }

  gitRepoStatus(repoPath: string): GitRepoStatus {
    return (
      this.gitStatusByPath.get(repoPath) ?? {
        isGitRepo: false,
        branch: null,
        detached: false,
        dirtyCount: 0,
        stagedCount: 0,
        untrackedCount: 0,
        ahead: 0,
        behind: 0,
      }
    );
  }

  gitInitRepo(repoPath: string): GitRepoStatus {
    const initialized: GitRepoStatus = {
      isGitRepo: true,
      branch: "main",
      detached: false,
      dirtyCount: 0,
      stagedCount: 0,
      untrackedCount: 0,
      ahead: 0,
      behind: 0,
    };
    this.gitStatusByPath.set(repoPath, initialized);
    return initialized;
  }

  readSubagentTranscript(repoPath: string, taskId: string): SubagentTranscriptView {
    return {
      taskId,
      title: taskId,
      parentSessionId: this.activeSessionId || null,
      prompt: `Delegated task ${taskId} in ${repoPath}.`,
      status: "completed",
      durationMs: 4400,
      entries: [
        {
          id: `${taskId}-entry-1`,
          role: "assistant",
          thinking: "Checked workspace layout and verified constraints.",
          thinkingDurationMs: 4400,
          content: `Subagent ${taskId} completed its check in \`${repoPath}\`.`,
          timestamp: this.nowLabel(),
        },
      ],
      evidence: [`Verified workspace state in ${repoPath}`],
      summary: `Subagent ${taskId} completed cleanly.`,
    };
  }
}
