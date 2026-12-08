#!/usr/bin/env node
import assert from "node:assert/strict";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createServer } from "vite";

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const uiRoot = path.resolve(__dirname, "../..");

function createPrng(seed) {
  let a = seed >>> 0;
  return function next() {
    a = (a + 0x6d2b79f5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const pick = (rand, arr) => arr[Math.floor(rand() * arr.length)];
const countAssistantMessages = (state) => state.messages.filter((m) => m.role === "assistant").length;

function hasVisibleError(state) {
  return (
    (state.error !== null && state.error.trim().length > 0) ||
    state.extensionSnackbars.some((s) => s.tone === "error" && s.message.trim().length > 0) ||
    state.messages.some((m) => m.stopReason === "error" || Boolean(m.errorMessage?.trim().length))
  );
}

function assertNoDuplicateToolIds(state, context) {
  const seen = new Set();
  for (const msg of state.messages) {
    for (const tool of msg.toolCalls ?? []) {
      assert.ok(!seen.has(tool.id), `${context}: duplicate tool ID "${tool.id}" found in message "${msg.id}"`);
      seen.add(tool.id);
    }
  }
  for (const tool of state.liveTools) {
    assert.ok(!seen.has(tool.id), `${context}: duplicate tool ID "${tool.id}" found in liveTools`);
    seen.add(tool.id);
  }
}

function isNonProseToolcallRaw(rawPayload) {
  if (!rawPayload || typeof rawPayload !== "object") return false;
  const checkNested = (obj) => {
    if (!obj || typeof obj !== "object") return false;
    if (obj.type === "toolcall_delta" || obj.type === "input_json_delta") return true;
    return Boolean(obj.delta && typeof obj.delta === "object" && (obj.delta.type === "toolcall_delta" || obj.delta.type === "input_json_delta"));
  };
  if (checkNested(rawPayload.assistantMessageEvent) || checkNested(rawPayload.assistant_message_event) || checkNested(rawPayload.delta)) {
    return true;
  }
  if (typeof rawPayload.raw_json === "string") {
    try {
      const p = JSON.parse(rawPayload.raw_json);
      if (checkNested(p) || checkNested(p?.assistantMessageEvent) || checkNested(p?.assistant_message_event) || checkNested(p?.delta)) return true;
    } catch {}
  }
  return false;
}

function assertStepInvariants(prevState, action, nextState, context, rawPayload = null) {
  assertNoDuplicateToolIds(nextState, context);

  if (!nextState.isStreaming) {
    assert.equal(nextState.pendingQueueCount, 0, `${context}: Law 5 violated (pendingQueueCount=${nextState.pendingQueueCount} while isStreaming=false)`);
  }

  if (action.type === "turn_aborted" && (action.generation === undefined || action.generation === prevState.generation)) {
    assert.equal(nextState.isStreaming, false, `${context}: Law 1 violated (isStreaming !== false)`);
    assert.equal(nextState.retryBanner, null, `${context}: Law 1 violated (retryBanner !== null)`);
    assert.equal(nextState.pendingQueueCount, 0, `${context}: Law 1 violated (pendingQueueCount !== 0)`);
    assert.equal(nextState.messages.filter((m) => m.streaming === true).length, 0, `${context}: Law 1 violated (messages still streaming)`);
  }

  if (action.type === "pi_event" && action.event.type === "process_exited") {
    assert.equal(nextState.isStreaming, false, `${context}: Law 2 violated (isStreaming !== false)`);
    assert.equal(nextState.connectionState, "disconnected", `${context}: Law 2 violated (connectionState !== "disconnected")`);
    assert.equal(hasVisibleError(nextState), true, `${context}: Law 2 violated (hasVisibleError !== true after process_exited)`);
  }

  if (action.type === "pi_event" && (action.event.type === "message_start" || action.event.type === "message_end") && action.event.role === "user") {
    assert.equal(countAssistantMessages(nextState), countAssistantMessages(prevState), `${context}: Law 3 violated (${action.event.type}(user) changed assistant message count)`);
  }

  if (action.type === "pi_event" && isNonProseToolcallRaw(rawPayload)) {
    assert.equal(action.event.delta ?? null, null, `${context}: Law 6 violated (toolcall_delta leaked into event.delta)`);
    assert.equal(action.event.thinking_delta ?? null, null, `${context}: Law 6 violated (toolcall_delta leaked into event.thinking_delta)`);
    const prevById = new Map(prevState.messages.map((m) => [m.id, m]));
    for (const msg of nextState.messages) {
      if (msg.role !== "assistant") continue;
      const prev = prevById.get(msg.id);
      assert.equal(msg.content, prev ? prev.content : "", `${context}: Law 6 violated (msg "${msg.id}" content mutated by toolcall_delta)`);
      assert.equal(msg.thinking ?? "", prev ? (prev.thinking ?? "") : "", `${context}: Law 6 violated (msg "${msg.id}" thinking mutated by toolcall_delta)`);
    }
  }

  const allTools = [...nextState.liveTools, ...nextState.messages.flatMap((m) => m.toolCalls ?? [])];
  for (const tool of allTools) {
    if (tool.partialOutput !== undefined) assert.equal(typeof tool.partialOutput, "string", `${context}: Law 7 violated (non-string partialOutput)`);
    if (tool.detail !== undefined) assert.equal(typeof tool.detail, "string", `${context}: Law 7 violated (non-string detail)`);
  }

  for (const msg of nextState.messages) {
    if (msg.thinkingStartedAtMs !== undefined && (msg.thinkingStreaming === false || msg.streaming !== true)) {
      assert.ok(
        typeof msg.thinkingDurationMs === "number" && Number.isFinite(msg.thinkingDurationMs) && msg.thinkingDurationMs >= 0,
        `${context}: Law 8 violated (msg "${msg.id}" missing valid thinkingDurationMs=${msg.thinkingDurationMs})`
      );
    }
  }
}

async function main() {
  const server = await createServer({
    root: uiRoot,
    server: { middlewareMode: true, ws: false },
    optimizeDeps: { noDiscovery: true, include: [] },
    appType: "custom",
    logLevel: "error",
  });

  try {
    const tauriMod = await server.ssrLoadModule("/src/api/tauri.ts");
    const storeMod = await server.ssrLoadModule("/src/state/piStore.ts");
    const reducerMod = await server.ssrLoadModule("/src/state/piReducer.ts");
    const slashMod = await server.ssrLoadModule("/src/lib/slashCommands.ts");
    const structuredMod = await server.ssrLoadModule("/src/lib/formatStructured.ts");
    const { classifyMarkdownHref, parseMarkdownSegments, stripMarkdownToPlainText, extractThinkingPreview } = await server.ssrLoadModule("/src/lib/markdown.ts");
    const { summarizeActivitySteps } = await server.ssrLoadModule("/src/lib/activitySummary.ts");
    const { parseSubagentTranscriptView } = await server.ssrLoadModule("/src/types/verity.ts");

    const { parsePiUiEventPayload, parsePiBashResult, resolveContextUsage, tauriApi } = tauriMod;
    const { createInitialPiState, piReducer, matchModelOption, resolveCycledModel, resolveCycledThinkingLevel, formatChatTranscriptMarkdown, isThinkingExpanded, mainTabId, subagentTabId, workspaceTabId, displaySessionName } = storeMod;
    const { parseStructuredSegments } = structuredMod;
    const {
      normalizeSlashName, displaySlashName, BUILTIN_SLASH_COMMANDS, mergeSlashCommands,
      filterSlashCommands, localCommandQueueRejection, parseBashPrefix,
      parseBuiltinSlashInvocation, parseOptionalPathArg,
    } = slashMod;

    function dispatchEvent(state, rawPayload, label) {
      const event = parsePiUiEventPayload(rawPayload);
      assert.ok(event !== null, `${label}: parsePiUiEventPayload returned null`);
      const action = { type: "pi_event", event };
      const next = piReducer(state, action);
      assertStepInvariants(state, action, next, label, rawPayload);
      return next;
    }

    function dispatchAction(state, action, label) {
      const next = piReducer(state, action);
      assertStepInvariants(state, action, next, label);
      return next;
    }

    const scenarios = [];

    const mkSession = (id, extra = {}) => ({
      id, projectId: "proj-1", name: id, path: `/tmp/${id}.jsonl`, updatedAt: "now", messageCount: 0, ...extra,
    });
    const defaultModel = { provider: "anthropic", modelId: "claude-sonnet-5-5", label: "Claude" };
    const mkBootstrap = (overrides = {}) => ({
      projects: [{ id: "p1", name: "P1", path: "/tmp/p1" }],
      sessions: [mkSession("s1", { projectId: "p1", name: "S1" })],
      activeProjectId: "p1", activeSessionId: "s1", messages: [],
      models: [defaultModel], selectedModel: defaultModel,
      thinkingLevels: ["off", "medium"], thinkingLevel: "medium", commands: [], providers: [],
      ...overrides,
    });
    const workspace = (state, generation, phase, data, streaming = false) =>
      piReducer(state, { type: "workspace_event", event: { kind: "workspace", generation, payload: { phase, data, streaming } } });
    const wsPi = (generation, payload, sessionId) => ({
      type: "workspace_event",
      event: { kind: "pi", generation, ...(sessionId ? { sessionId } : {}), payload },
    });
    const dialogReq = (id, extra = {}) => ({
      type: "extension_ui_request", id, kind: "confirm", title: "Continue?", options: [], timeout_ms: null, ...extra,
    });
    const imgAttachment = (filename, base64_data = "AA==", size_bytes = 2) => ({
      filename, mime_type: "image/png", base64_data, size_bytes,
    });
    async function confirmedFixture() {
      const data = await tauriApi.bootstrapPiWorkspace();
      return { ...data, messages: [{ id: "confirmed", role: "user", content: "Confirmed chat" }] };
    }
    async function bootstrappedState(generation = "1") {
      const data = await confirmedFixture();
      return { state: workspace(createInitialPiState(), generation, "connected", data), data };
    }

    const userMsg = (id, content, timestamp = "10:00", extra = {}) => ({ id, role: "user", content, timestamp, ...extra });
    const submitPrompt = (state, id, content, label, timestamp = "10:00", extra = {}) =>
      dispatchAction(state, { type: "prompt_submitted", message: userMsg(id, content, timestamp, extra) }, label);
    const msgStart = (id, role = "assistant", nested = false) =>
      nested ? { type: "message_start", message: { id, role } } : { type: "message_start", message_id: id, role };
    const msgUpdate = (id, extra = {}) => ({ type: "message_update", message_id: id, ...extra });
    const assistantEvent = (id, event, snake = false) =>
      snake ? { type: "message_update", message_id: id, assistant_message_event: event } : { type: "message_update", message: { id }, assistantMessageEvent: event };
    const msgEnd = (id, extra = {}) => ({ type: "message_end", message_id: id, role: "assistant", ...extra });
    const toolEvent = (kind, id, name, extra = {}, camel = false) =>
      camel ? { type: `tool_execution_${kind}`, toolCallId: id, toolName: name, ...extra } : { type: `tool_execution_${kind}`, tool_call_id: id, tool_name: name, ...extra };
    const findMsg = (state, id) => state.messages.find((m) => m.id === id);
    const getTool = (state, id) => state.messages.flatMap((m) => m.toolCalls ?? []).find((t) => t.id === id);

    function streamTurn(state, promptText, assistantId, deltas, label, promptId = `u-${label}`, timestamp = "10:00") {
      let next = submitPrompt(state, promptId, promptText, `${label}.prompt`, timestamp);
      next = dispatchEvent(next, msgStart(assistantId), `${label}.start`);
      for (const [i, delta] of deltas.entries()) next = dispatchEvent(next, msgUpdate(assistantId, { delta }), `${label}.d${i}`);
      return next;
    }

    async function withTauriInvoke(invoke, fn, extra = {}) {
      const prevWindow = globalThis.window;
      try {
        globalThis.window = { __TAURI_INTERNALS__: { invoke, ...extra } };
        return await fn();
      } finally {
        if (prevWindow === undefined) delete globalThis.window;
        else globalThis.window = prevWindow;
      }
    }

    scenarios.push(["NoStaleApply drops old bash output and fork candidates", async () => {
      const { state: old, data } = await bootstrappedState("1");
      const staged = workspace(old, "1", "switching", data);
      const current = workspace(staged, "2", "connected", { ...data, activeSessionId: "B", messages: [{ id: "b", role: "user", content: "Chat B" }] });
      const reply = piReducer(current, { type: "workspace_event", event: {
        kind: "bash_finished", generation: "1", payload: { command: "echo A", response: { output: "A", exitCode: 0, cancelled: false, truncated: false } },
      } });
      assert.deepEqual(reply.messages.map((m) => m.content), ["Chat B"]);
      const withStaleFork = piReducer(reply, { type: "workspace_modal", generation: "1", modal: {
        kind: "fork", candidates: [{ entryId: "old", role: "user", preview: "Chat A", timestamp: "" }],
      } });
      assert.deepEqual(withStaleFork.modal, { kind: "none" });
    }]);

    scenarios.push(["ShownIsConfirmed preserves the chat during staging and resets extension widgets on promotion", async () => {
      let { state, data } = await bootstrappedState("3");
      state = dispatchEvent(state, { type: "extension_ui_effect", method: "setWidget", widget_key: "build", widget_lines: ["Build running"] }, "setWidget");
      assert.deepEqual(state.extensionWidgets[0].lines, ["Build running"]);
      state = workspace(state, "3", "switching", data);
      assert.equal(state.connectionState, "connecting");
      assert.deepEqual(state.messages.map((m) => m.content), ["Confirmed chat"]);
      state = workspace(state, "4", "connected", { ...data, activeSessionId: "new-chat", messages: [{ id: "new", role: "user", content: "New chat" }] });
      assert.equal(state.activeSessionId, "new-chat");
      assert.deepEqual(state.messages.map((m) => m.content), ["New chat"]);
      assert.deepEqual(state.extensionWidgets, []);
    }]);

    scenarios.push(["FailedSwitchKeepsState closes the attempt dialog and preserves disconnected transcript", async () => {
      let { state, data } = await bootstrappedState("4");
      state = workspace(state, "4", "switching", data);
      state = piReducer(state, wsPi("4", dialogReq("2:gate")));
      assert.equal(state.extensionDialogs[0].title, "Continue?");
      for (const phase of ["connected", "disconnected"]) {
        const failed = workspace(state, "4", phase, data);
        assert.equal(failed.connectionState, phase);
        assert.equal(failed.activeSessionId, data.activeSessionId);
        assert.equal(failed.messages[0].content, "Confirmed chat");
        assert.deepEqual(failed.extensionDialogs, []);
      }
    }]);

    scenarios.push(["OpenRouter streaming + surrogate-pair emojis + turn_end/agent_end", () => {
      let s = submitPrompt(createInitialPiState(), "u-1", "Say hi with emojis", "S1.prompt");
      s = dispatchEvent(s, msgStart("or-msg-1", "assistant", true), "S1.message_start");
      assert.equal(s.isStreaming, true);

      s = dispatchEvent(s, assistantEvent("or-msg-1", { type: "thinking_start" }), "S1.thinking_start");
      assert.equal(findMsg(s, "or-msg-1")?.thinkingStreaming, true);
      assert.equal(typeof findMsg(s, "or-msg-1")?.thinkingStartedAtMs, "number");

      s = dispatchEvent(s, assistantEvent("or-msg-1", { type: "thinking_delta", delta: "Planning 🚀" }), "S1.thinking_delta");
      s = dispatchEvent(s, assistantEvent("or-msg-1", { type: "reasoning_delta", delta: " + math ∑" }), "S1.reasoning_delta");
      s = dispatchEvent(s, assistantEvent("or-msg-1", { type: "thinking_end", content: "Planning 🚀 + math ∑" }), "S1.thinking_end");
      const afterThinkingEnd = findMsg(s, "or-msg-1");
      assert.equal(afterThinkingEnd?.thinkingStreaming, false);
      assert.ok(typeof afterThinkingEnd?.thinkingDurationMs === "number" && afterThinkingEnd.thinkingDurationMs >= 0);

      s = dispatchEvent(s, assistantEvent("or-msg-1", { type: "text_delta", delta: "Hello 🌍✨" }), "S1.text_delta_1");
      s = dispatchEvent(s, assistantEvent("or-msg-1", { type: "text_delta", delta: " — OpenRouter works! 🎉" }), "S1.text_delta_2");
      s = dispatchEvent(s, {
        type: "message_end",
        message: {
          id: "or-msg-1", role: "assistant", stopReason: "stop",
          content: [{ type: "thinking", thinking: "Planning 🚀 + math ∑" }, { type: "text", text: "Hello 🌍✨ — OpenRouter works! 🎉" }],
        },
      }, "S1.message_end");
      const msg = findMsg(s, "or-msg-1");
      assert.ok(msg);
      assert.equal(msg.streaming, false);
      assert.equal(s.isStreaming, true);
      assert.equal(msg.content, "Hello 🌍✨ — OpenRouter works! 🎉");
      assert.equal(msg.thinking, "Planning 🚀 + math ∑");

      s = dispatchEvent(s, { type: "queue_update", pending_count: 2 }, "S1.queue");
      s = dispatchEvent(s, { type: "turn_end" }, "S1.turn_end");
      assert.equal(s.isStreaming, true);
      assert.equal(s.pendingQueueCount, 2);
      s = dispatchEvent(s, { type: "agent_end" }, "S1.agent_end");
      assert.equal(s.isStreaming, false);
      assert.equal(s.pendingQueueCount, 0);
    }]);

    scenarios.push(["Non-streaming message_end-only hydration", () => {
      let s = submitPrompt(createInitialPiState(), "u-2", "Hydrate me", "S2.prompt", "10:01");
      const rawJson = JSON.stringify({
        type: "message_end",
        message: { id: "hydrated-1", role: "assistant", stopReason: "end_turn", content: [{ type: "thinking", thinking: "Computed offline." }, { type: "text", text: "Hydrated answer 🧠" }] },
      });
      s = dispatchEvent(s, msgEnd("hydrated-1", { stop_reason: "end_turn", text: "Hydrated answer 🧠", thinking: "Computed offline.", raw_json: rawJson }), "S2.message_end");
      const msg = findMsg(s, "hydrated-1");
      assert.ok(msg);
      assert.equal(msg.content, "Hydrated answer 🧠");
      assert.equal(msg.thinking, "Computed offline.");
      assert.equal(msg.streaming, false);
      assert.equal(msg.stopReason, "end_turn");
      assert.equal(s.isStreaming, true);

      const multiBlock = parsePiUiEventPayload({
        type: "message_end",
        message: {
          id: "hydrated-multi", role: "assistant", stopReason: "stop",
          content: [{ type: "thinking", thinking: "First thought" }, { type: "thinking", thinking: "Second thought" }, { type: "text", text: "Line one" }, { type: "text", text: "Line two" }],
        },
      });
      assert.equal(multiBlock?.type, "message_end");
      assert.equal(multiBlock.thinking, "First thought\nSecond thought");
      assert.equal(multiBlock.text, "Line one\nLine two");
    }]);

    scenarios.push(["IdleMeansSettled keeps the queue through terminal message reasons", () => {
      for (const stopReason of ["stop", "end_turn", "length", "max_tokens", "error", "aborted", "cancelled", "canceled"]) {
        let s = streamTurn(createInitialPiState(), "test", `a-${stopReason}`, [], `S3.${stopReason}`, `u-${stopReason}`, "10:02");
        s = dispatchEvent(s, { type: "queue_update", pending_count: 2 }, `S3.${stopReason}.queue`);
        s = dispatchEvent(s, msgEnd(`a-${stopReason}`, {
          stop_reason: stopReason, text: stopReason === "error" ? null : "done", error_message: stopReason === "error" ? "boom" : null,
        }), `S3.${stopReason}.end`);
        assert.equal(s.isStreaming, true, `S3: ${stopReason} must keep the run active`);
        assert.equal(s.pendingQueueCount, 2, `S3: ${stopReason} must keep pendingQueueCount`);
        assert.equal(s.messages.some((m) => m.streaming), false, `S3: ${stopReason} must clear message.streaming`);
      }

      let s = dispatchEvent(createInitialPiState(), msgStart("a-tool"), "S3.toolUse.start");
      s = dispatchEvent(s, msgEnd("a-tool", { stop_reason: "toolUse", text: "Calling tool..." }), "S3.toolUse.end");
      assert.equal(s.isStreaming, true);
      assert.equal(findMsg(s, "a-tool")?.streaming, false);
    }]);

    scenarios.push(["Multi-step tool calls + toolResult role ignored", () => {
      let s = streamTurn(createInitialPiState(), "Inspect repo", "m-step1", ["Reading file..."], "S4.m1", "u-4", "10:03");
      s = dispatchEvent(s, msgEnd("m-step1", { stop_reason: "toolUse" }), "S4.m1.end");
      s = dispatchEvent(s, toolEvent("start", "tc-1", "read", {}, true), "S4.tc1.start");
      s = dispatchEvent(s, toolEvent("end", "tc-1", "read", { isError: false }, true), "S4.tc1.end");
      const beforeToolResult = countAssistantMessages(s);
      s = dispatchEvent(s, msgStart("tr-1", "toolResult", true), "S4.tr1.start");
      s = dispatchEvent(s, { type: "message_end", message: { id: "tr-1", role: "toolResult", content: [{ type: "text", text: "raw tool output" }] } }, "S4.tr1.end");
      assert.equal(countAssistantMessages(s), beforeToolResult);

      s = dispatchEvent(s, msgStart("m-step2"), "S4.m2.start");
      s = dispatchEvent(s, toolEvent("start", "tc-2", "bash", {}, true), "S4.tc2.start");
      s = dispatchEvent(s, toolEvent("end", "tc-2", "bash", { isError: true }, true), "S4.tc2.end");
      s = dispatchEvent(s, msgUpdate("m-step2", { delta: "All done." }), "S4.m2.update");
      s = dispatchEvent(s, msgEnd("m-step2", { stop_reason: "stop" }), "S4.m2.end");
      s = dispatchEvent(s, { type: "agent_settled", summary: "done" }, "S4.settled");
      assert.equal(s.isStreaming, false);
      assert.equal(s.liveTools.length, 0);
      assertNoDuplicateToolIds(s, "S4.final");
    }]);

    scenarios.push(["Provider HTTP 500 message_end(error) + agent_settled", () => {
      let s = streamTurn(createInitialPiState(), "Trigger 500", "m-500", [], "S5", "u-5", "10:04");
      s = dispatchEvent(s, { type: "message_end", message: { id: "m-500", role: "assistant", stopReason: "error", errorMessage: "OpenRouter HTTP 500: Internal Server Error" } }, "S5.end");
      assert.equal(s.isStreaming, true);
      s = dispatchEvent(s, { type: "agent_settled", summary: null }, "S5.settled");
      assert.equal(s.isStreaming, false);
      const errMsg = findMsg(s, "m-500");
      assert.equal(errMsg?.stopReason, "error");
      assert.equal(errMsg?.errorMessage, "OpenRouter HTTP 500: Internal Server Error");
      assert.equal(hasVisibleError(s), true);
    }]);

    scenarios.push(["process_exited + trailing agent_settled preserves error", () => {
      let s = submitPrompt(createInitialPiState(), "u-6", "Run", "S6.prompt", "10:05");
      s = dispatchEvent(s, toolEvent("start", "tc-crash", "bash"), "S6.tool");
      const dialog = dialogReq("dialog-6");
      s = dispatchEvent(s, dialog, "S6.dialog");
      assert.equal(s.extensionDialogs.length, 1);
      s = dispatchEvent(s, { type: "process_exited", exit_code: 137, stderr_tail: "OOMKilled" }, "S6.process_exited");
      assert.equal(s.isStreaming, false);
      assert.equal(s.connectionState, "disconnected");
      assert.equal(hasVisibleError(s), true);
      assert.deepEqual(s.extensionDialogs, []);

      s = dispatchEvent(s, { type: "agent_settled", summary: "exited" }, "S6.trailing_settled");
      assert.equal(s.isStreaming, false);
      assert.equal(s.connectionState, "disconnected");
      assert.equal(hasVisibleError(s), true);

      s = dispatchEvent(s, { ...dialog, title: "Continue after restart?" }, "S6.restarted_dialog");
      assert.equal(s.extensionDialogs.length, 1);
      assert.equal(s.extensionDialogs[0].title, "Continue after restart?");
    }]);

    scenarios.push(["auto_retry_start -> auto_retry_end (failure exhaustion and success recovery)", async () => {
      let s = submitPrompt(createInitialPiState(), "u-7", "Retry me", "S7.prompt", "10:06");
      s = dispatchEvent(s, { type: "queue_update", pending_count: 2 }, "S7.queue");
      s = dispatchEvent(s, { type: "auto_retry_start", attempt: 1, maxAttempts: 3, delayMs: 2500, errorMessage: "429 Too Many Requests" }, "S7.retry_start");
      assert.ok(s.retryBanner !== null);
      s = dispatchEvent(s, { type: "auto_retry_end", attempt: 3, success: false, finalError: "429 exhausted after 3 attempts" }, "S7.retry_end_false");
      assert.equal(s.isStreaming, true);
      assert.equal(s.retryBanner, null);
      assert.equal(s.pendingQueueCount, 2);
      assert.equal(hasVisibleError(s), true);
      s = dispatchEvent(s, { type: "agent_settled" }, "S7.settled");
      assert.equal(s.isStreaming, false);
      assert.equal(s.pendingQueueCount, 0);
      assert.equal(s.messages.some((m) => m.streaming), false);

      const { state: base } = await bootstrappedState("1");
      let retry = dispatchAction(base, { type: "prompt_submitted", message: userMsg("u-r1", "Hi"), nowMs: 400 }, "retry.sub");
      retry = dispatchEvent(retry, msgEnd("a-err", { stop_reason: "error", error_message: "429 rate limited" }), "retry.err");
      retry = dispatchEvent(retry, { type: "auto_retry_start", attempt: 1, max_attempts: 3, delay_ms: 1000 }, "retry.start");
      retry = dispatchEvent(retry, { type: "auto_retry_end", success: true }, "retry.ok");
      retry = dispatchEvent(retry, msgEnd("a-ok", { text: "Recovered answer", stop_reason: "stop" }), "retry.ans");
      assert.equal(retry.messages.some((m) => m.stopReason === "error" || Boolean(m.errorMessage)), false);
      assert.equal(retry.messages[retry.messages.length - 1].content, "Recovered answer");
    }]);

    scenarios.push(["turn_aborted clears streaming, retryBanner, queue, and liveTools", () => {
      let s = streamTurn(createInitialPiState(), "Abort me", "m-8", [], "S8", "u-8", "10:07");
      s = dispatchEvent(s, toolEvent("start", "tc-8", "bash"), "S8.tool");
      s = dispatchEvent(s, { type: "queue_update", pending_count: 3 }, "S8.queue");
      s = dispatchEvent(s, { type: "auto_retry_start", attempt: 2, max_attempts: 3, delay_ms: 1000 }, "S8.retry");
      s = dispatchAction(s, { type: "turn_aborted" }, "S8.abort");
      assert.equal(s.isStreaming, false);
      assert.equal(s.retryBanner, null);
      assert.equal(s.pendingQueueCount, 0);
      assert.equal(s.liveTools.length, 0);
      assert.equal(s.messages.some((m) => m.streaming), false);
    }]);

    scenarios.push(["listenPiEvents ACL rejection sets error, snackbar, disconnected, and settles streaming", async () => {
      await withTauriInvoke(
        async (cmd) => { throw new Error(`ACL denied command: ${cmd}`); },
        async () => {
          let rejectedErr = null;
          try { await tauriApi.listenPiEvents(() => {}); } catch (err) { rejectedErr = err; }
          assert.ok(rejectedErr !== null);
          const errMsg = rejectedErr instanceof Error ? rejectedErr.message : String(rejectedErr);

          let s = submitPrompt(createInitialPiState(), "u-9", "Hello", "S9.prompt", "10:08");
          s = dispatchEvent(s, { type: "queue_update", pending_count: 1 }, "S9.queue");
          s = dispatchAction(s, { type: "event_stream_failed", error: errMsg }, "S9.acl_failed");
          assert.ok(s.error?.includes("Event stream unavailable"));
          assert.equal(s.connectionState, "disconnected");
          assert.equal(s.isStreaming, false);
          assert.equal(s.pendingQueueCount, 0);
          assert.ok(s.extensionSnackbars.some((sb) => sb.tone === "error" && sb.message.includes("Event stream unavailable")));

          let raceState = dispatchAction(createInitialPiState(), { type: "bootstrap_start" }, "S9.race.start");
          raceState = dispatchAction(raceState, { type: "event_stream_failed", error: errMsg }, "S9.race.acl");
          raceState = dispatchAction(raceState, { type: "bootstrap_loaded", data: mkBootstrap({ projects: [], sessions: [] }) }, "S9.race.loaded");
          assert.equal(raceState.connectionState, "disconnected");
          assert.ok(raceState.error !== null);
        },
        { transformCallback: () => 1, unregisterCallback: () => {} }
      );
    }]);

    scenarios.push(["session_switched / session_created isolate stale events from prior turn", () => {
      let s = streamTurn(createInitialPiState(), "Session A prompt", "m-a", [], "S10.A", "u-a", "10:09");
      const sessionBMessages = [userMsg("b-u1", "Old B question", "09:00"), { id: "b-a1", role: "assistant", content: "Old B answer", timestamp: "09:01" }];
      s = dispatchAction(s, {
        type: "session_switched",
        session: mkSession("sess-b", { projectId: "proj-b", name: "Saved chat", updatedAt: "09:01", messageCount: 2 }),
        messages: sessionBMessages,
      }, "S10.switchB");
      assert.equal(s.activeProjectId, "proj-b");
      assert.equal(s.activeSessionId, "sess-b");
      assert.equal(s.sessions.find((session) => session.id === s.activeSessionId)?.path, "/tmp/sess-b.jsonl");

      s = dispatchEvent(s, msgUpdate("m-a", { delta: "STALE A" }), "S10.staleUpdate1");
      s = dispatchEvent(s, msgUpdate(null, { delta: "STALE NULL" }), "S10.staleUpdate2");
      s = dispatchEvent(s, { type: "message_end", message_id: "m-a", stop_reason: "stop", text: "STALE END" }, "S10.staleEnd");
      s = dispatchEvent(s, toolEvent("start", "stale-tc", "bash"), "S10.staleTool");
      assert.deepEqual(s.messages, sessionBMessages);
      assert.equal(s.isStreaming, false);
      assert.equal(s.liveTools.length, 0);

      s = dispatchAction(s, { type: "session_created", session: mkSession("sess-c", { name: "New C", updatedAt: "Just now" }), messages: [] }, "S10.createC");
      s = dispatchEvent(s, msgUpdate("m-a", { delta: "STALE C" }), "S10.staleC");
      assert.equal(s.messages.length, 0);

      s = streamTurn(s, "Fresh C prompt", "m-c", ["Fresh reply!"], "S10.C", "u-c", "10:10");
      s = dispatchEvent(s, { type: "message_end", message_id: "m-c", stop_reason: "stop" }, "S10.endC");
      assert.equal(findMsg(s, "m-c")?.content, "Fresh reply!");
      assert.equal(s.isStreaming, true);
    }]);

    scenarios.push(["system/developer message_start & message_end never leave empty System bubbles", () => {
      let s = submitPrompt(createInitialPiState(), "u-sys-1", "Hey", "S11.prompt", "11:16 PM");
      s = dispatchEvent(s, msgStart("sys-1", "system", true), "S11.system_start");
      s = dispatchEvent(s, msgStart("asst-1", "assistant", true), "S11.assistant_start");
      s = dispatchEvent(s, assistantEvent("asst-1", { type: "thinking_delta", delta: "Greeting user." }), "S11.thinking_delta");
      s = dispatchEvent(s, assistantEvent("asst-1", { type: "text_delta", delta: "Hello!" }), "S11.text_delta");
      s = dispatchEvent(s, { type: "message_end", message: { id: "asst-1", role: "assistant", stopReason: "stop" } }, "S11.message_end");
      s = dispatchEvent(s, { type: "agent_end" }, "S11.agent_end");
      assert.equal(s.messages.some((m) => m.role === "system"), false);
      assert.equal(s.messages.length, 2);
      assert.equal(s.messages[1].content, "Hello!");
      assert.equal(s.isStreaming, false);
    }]);

    scenarios.push(["Slash command normalization, merging, filtering, /clone, queue guard, and path arg parsing", () => {
      assert.equal(normalizeSlashName("/skill:foo"), "skill:foo");
      assert.equal(normalizeSlashName("  ///compact  "), "compact");
      assert.equal(displaySlashName("skill:foo"), "/skill:foo");
      assert.equal(displaySlashName("/compact"), "/compact");
      assert.ok(BUILTIN_SLASH_COMMANDS.length >= 11);

      const merged = mergeSlashCommands([
        { trigger: "/", name: "skill:foo", description: "Run foo skill", insertText: "/skill:foo ", source: "skill", location: ".pi/skills/foo/SKILL.md" },
        { trigger: "/", name: "/prompt:audit", description: "Audit codebase", insertText: "/prompt:audit ", source: "prompt", location: ".pi/prompts/audit.md" },
        { trigger: "/", name: "compact", description: "Compact conversation context with optional focus instructions", insertText: "/compact ", source: "builtin" },
      ]);
      assert.equal(merged.filter((c) => c.normalizedName === "compact").length, 1);
      assert.ok(merged.some((c) => c.normalizedName === "clone"));

      for (const query of ["/ski", "ski"]) {
        const hits = filterSlashCommands(merged, query);
        assert.ok(hits.length >= 1);
        assert.equal(hits[0].normalizedName, "skill:foo");
        assert.equal(hits[0].name, "/skill:foo");
        assert.equal(hits[0].source, "skill");
        assert.equal(hits[0].location, ".pi/skills/foo/SKILL.md");
      }

      for (const [input, expected] of [
        ["/compact focus on scope.rs", { command: "compact", args: "focus on scope.rs" }],
        ["/name My Session", { command: "name", args: "My Session" }],
        ["/session", { command: "session", args: "" }],
        ["/clone", { command: "clone", args: "" }],
        ["/skill:foo arg1", null],
        ["/prompt:audit", null],
      ]) {
        assert.deepEqual(parseBuiltinSlashInvocation(input), expected, `parseBuiltinSlashInvocation(${input})`);
      }

      for (const [input, blocked] of [
        ["!ls", true], ["!!git status", true], ["/compact", true], ["/model opus", true],
        ["/new", true], ["normal follow-up", false], ["/custom-skill arg", false],
      ]) {
        assert.equal(localCommandQueueRejection(input) !== null, blocked, `queue guard: ${input}`);
      }

      for (const [raw, expected] of [
        ["", undefined], ["   ", undefined], ["report.html", "report.html"],
        ['"C:\\Users\\Jane Doe\\session export.html"', "C:\\Users\\Jane Doe\\session export.html"],
        ["'out/my file.html'", "out/my file.html"],
      ]) {
        assert.equal(parseOptionalPathArg(raw), expected);
      }
    }]);

    scenarios.push(["Bash prefix parsing, null response fallback, streaming updates, and truncation", async () => {
      for (const [input, expected] of [
        ["!git status", { kind: "bash", command: "git status", excludeFromContext: false }],
        ["!!cargo test --workspace", { kind: "bash", command: "cargo test --workspace", excludeFromContext: true }],
        ["  !  ls -la  ", { kind: "bash", command: "ls -la", excludeFromContext: false }],
        ["!", null], ["!!   ", null], ["hello !world", null],
      ]) {
        assert.deepEqual(parseBashPrefix(input), expected, `parseBashPrefix(${input})`);
      }

      let s = piReducer(createInitialPiState(), { type: "bash_started", command: "echo ok" });
      s = piReducer(s, { type: "workspace_event", event: {
        kind: "bash_finished", generation: "0", payload: { command: "echo ok", response: parsePiBashResult(null) },
      } });
      assert.equal(s.bashRunning, false);
      assert.match(s.messages[0].content, /\(no output\)/);

      const { state: base } = await bootstrappedState("1");
      let bState = dispatchAction(base, { type: "bash_started", command: "cat big.log" }, "bash.start");
      bState = dispatchEvent(bState, { type: "bash_execution_update", output: "line 1\n", done: false }, "bash.chunk");
      assert.equal(bState.bashRunning, true);
      assert.ok(bState.bashOutput.includes("line 1"));
      bState = dispatchAction(bState, {
        type: "bash_finished", command: "cat big.log",
        result: parsePiBashResult({ output: "tail", exit_code: 0, cancelled: false, truncated: true, full_output_path: "/tmp/full.log" }),
      }, "bash.end");
      assert.equal(bState.bashRunning, false);
      assert.ok(bState.messages[bState.messages.length - 1].content.includes("/tmp/full.log"));
    }]);

    scenarios.push(["compaction_start and compaction_end state transitions (result/summary preference and error toast)", () => {
      for (const [wire, expectedSummary] of [
        [{ type: "compaction_end", aborted: false, will_retry: false, error_message: null, result: "Compacted via result", summary: "Legacy summary" }, "Compacted via result"],
        [{ type: "compaction_end", aborted: false, will_retry: false, error_message: null, summary: "Fallback summary" }, "Fallback summary"],
      ]) {
        const parsed = parsePiUiEventPayload(wire);
        assert.equal(parsed?.type, "compaction_end");
        assert.equal(parsed.summary, expectedSummary);
      }

      let s = createInitialPiState();
      assert.equal(s.isCompacting, false);
      s = dispatchEvent(s, { type: "compaction_start", reason: "threshold" }, "S14.start");
      assert.equal(s.isCompacting, true);
      s = dispatchEvent(s, { type: "compaction_end", aborted: false, will_retry: false, result: "Compacted via result" }, "S14.end_ok");
      assert.equal(s.isCompacting, false);
      assert.equal(s.extensionToasts.length, 0);

      s = dispatchEvent(s, { type: "compaction_start", reason: "manual" }, "S14.start2");
      assert.equal(s.isCompacting, true);
      s = dispatchEvent(s, { type: "compaction_end", aborted: true, willRetry: false, errorMessage: "Context limit exceeded" }, "S14.end_err");
      assert.equal(s.isCompacting, false);
      assert.equal(s.extensionToasts.length, 1);
      assert.equal(s.extensionToasts[0].notifyType, "error");
      assert.equal(s.extensionToasts[0].message, "Context limit exceeded");
    }]);

    scenarios.push(["Tool execution streaming updates, command/args/exitCode preservation, and JSON detail formatting", () => {
      let s = dispatchEvent(createInitialPiState(), toolEvent("start", "tc-stream-1", "bash"), "S15.start");
      s = dispatchEvent(s, toolEvent("update", "tc-stream-1", "bash", { partialResult: { content: [{ type: "text", text: "running test 1/3..." }] } }, true), "S15.update1");
      assert.equal(s.liveTools.length, 0);
      assert.equal(getTool(s, "tc-stream-1")?.partialOutput, "running test 1/3...");
      assert.equal(getTool(s, "tc-stream-1")?.detail, "running test 1/3...");

      const literalJson = JSON.stringify({ content: [{ text: "literal-json-output" }] });
      s = dispatchEvent(s, toolEvent("update", "tc-stream-1", "bash", { partial_output: literalJson }), "S15.update_literal_json_str");
      assert.equal(getTool(s, "tc-stream-1")?.partialOutput, literalJson);

      s = dispatchEvent(s, toolEvent("update", "tc-stream-1", "bash", { partial_output: "running test 3/3... ok" }), "S15.update2");
      assert.equal(getTool(s, "tc-stream-1")?.partialOutput, "running test 3/3... ok");
      s = dispatchEvent(s, toolEvent("end", "tc-stream-1", "bash", { is_error: false }), "S15.end");
      assert.equal(getTool(s, "tc-stream-1")?.status, "done");
      assert.equal(getTool(s, "tc-stream-1")?.partialOutput, "running test 3/3... ok");

      s = dispatchEvent(s, toolEvent("start", "tc-stream-2", "read"), "S15.start2");
      s = dispatchEvent(s, toolEvent("end", "tc-stream-2", "read", { is_error: false, result: { content: [{ text: "fn main() {}\nline 2" }] } }, true), "S15.end2");
      const t2 = getTool(s, "tc-stream-2");
      assert.equal(t2?.status, "done");
      assert.equal(t2?.partialOutput, "fn main() {}\nline 2");
      assert.equal(t2?.detail, "fn main() {}");
      assert.equal(s.liveTools.length, 0);

      let c = dispatchAction(createInitialPiState(), { type: "prompt_submitted", message: userMsg("u-cmd", "Run tests"), nowMs: 1_000 }, "cmd.submit");
      c = dispatchEvent(c, toolEvent("start", "tc-bash-1", "bash", { args: { command: "cargo test -p verity-core" } }, true), "cmd.start");
      c = dispatchEvent(c, toolEvent("update", "tc-bash-1", "bash", { partial_output: "running 4 tests\ntest scope::ok ... FAILED" }, true), "cmd.update");
      c = dispatchEvent(c, toolEvent("end", "tc-bash-1", "bash", { is_error: true, exit_code: 101, result: "test result: FAILED" }, true), "cmd.end");
      const cmdTool = getTool(c, "tc-bash-1");
      assert.equal(cmdTool?.command, "cargo test -p verity-core");
      assert.equal(cmdTool?.exitCode, 101);
      assert.equal(cmdTool?.status, "error");
      assert.equal(cmdTool?.partialOutput, "test result: FAILED");

      c = dispatchEvent(c, toolEvent("start", "tc-read-1", "read", { input: { file_path: "crates/verity-core/src/scope.rs" } }, true), "cmd.read_start");
      c = dispatchEvent(c, toolEvent("end", "tc-read-1", "read", { is_error: false, result: "pub fn check_scope() {}" }, true), "cmd.read_end");
      assert.equal(getTool(c, "tc-read-1")?.argsSummary, "crates/verity-core/src/scope.rs");

      c = dispatchEvent(c, toolEvent("start", "tc-json-1", "verity_delegate", {}, true), "cmd.json_start");
      c = dispatchEvent(c, toolEvent("end", "tc-json-1", "verity_delegate", { is_error: false, result: '{\n  "task_id": "audit-1",\n  "status": "backgrounded"\n}' }, true), "cmd.json_end");
      assert.equal(getTool(c, "tc-json-1")?.detail, "task_id: audit-1 · status: backgrounded");
    }]);

    scenarios.push(["extension_ui_effect handles setTitle, notify, setStatus, setWidget, and set_editor_text", () => {
      let s = dispatchEvent(createInitialPiState(), { type: "extension_ui_effect", method: "setTitle", title: "Build review" }, "S16.title");
      assert.equal(s.extensionTitle, "Build review");

      s = dispatchEvent(s, { type: "extension_ui_effect", method: "notify", message: "Build succeeded", notify_type: "info" }, "S16.notify_info");
      assert.equal(s.extensionToasts.length, 1);
      assert.equal(s.extensionToasts[0].message, "Build succeeded");
      assert.equal(s.extensionToasts[0].notifyType, "info");

      s = dispatchEvent(s, { type: "extension_ui_effect", method: "setStatus", statusKey: "git", statusText: "wt/frontend-store-and-api" }, "S16.status_set");
      assert.equal(s.extensionStatus["git"], "wt/frontend-store-and-api");
      s = dispatchEvent(s, { type: "extension_ui_effect", method: "setStatus", status_key: "git", status_text: "" }, "S16.status_clear");
      assert.equal("git" in s.extensionStatus, false);

      s = dispatchEvent(s, { type: "extension_ui_effect", method: "setWidget", widget_key: "coverage", widget_lines: ["Lines: 94%", "Branches: 88%"] }, "S16.widget_set");
      assert.equal(s.extensionWidgets.length, 1);
      assert.deepEqual(s.extensionWidgets[0].lines, ["Lines: 94%", "Branches: 88%"]);
      assert.equal(s.extensionWidgets[0].id, "coverage");
      assert.equal(s.extensionWidgets[0].body, "Lines: 94%\nBranches: 88%");

      s = dispatchEvent(s, { type: "extension_ui_effect", method: "setWidget", widgetKey: "coverage", widgetLines: [] }, "S16.widget_clear");
      assert.equal(s.extensionWidgets.length, 0);

      s = dispatchEvent(s, { type: "extension_ui_effect", method: "set_editor_text", text: "/skill:kani-verify scope.rs" }, "S16.prefill");
      assert.equal(s.editorPrefillText, "/skill:kani-verify scope.rs");
      s = dispatchAction(s, { type: "consume_editor_prefill" }, "S16.consume");
      assert.equal(s.editorPrefillText, null);
    }]);

    scenarios.push(["Model cycling, thinking level cycling, and /model exact/fuzzy matching", () => {
      const models = [
        { provider: "anthropic", modelId: "claude-sonnet-5-5", label: "Claude Sonnet 5.5" },
        { provider: "openai", modelId: "gpt-6.1-sol", label: "GPT-6.1 Sol" },
        { provider: "google", modelId: "gemini-2.5-pro", label: "Gemini 2.5 Pro" },
      ];
      const nested = resolveCycledModel(models, models[0], { model: { provider: "openai", id: "gpt-6.1-sol", name: "GPT-6.1 Sol" }, thinkingLevel: "high" });
      assert.deepEqual(nested, { kind: "cycled", model: models[1], thinkingLevel: "high" });
      const flat = resolveCycledModel(models, models[0], { provider: "anthropic", modelId: "claude-opus-5", label: "Claude Opus 5" });
      assert.equal(flat.kind, "cycled");
      assert.deepEqual(flat.model, { provider: "anthropic", modelId: "claude-opus-5", label: "Claude Opus 5" });
      assert.equal(resolveCycledModel(models, models[0], null).kind, "no_change");
      const unchanged = resolveCycledModel(models, models[2], { model: { provider: "google", modelId: "gemini-2.5-pro" } });
      assert.equal(unchanged.kind, "unchanged");
      assert.equal(unchanged.model.modelId, "gemini-2.5-pro");
      assert.equal(resolveCycledModel([models[0]], models[0], null).kind, "no_change");
      assert.equal(resolveCycledModel([models[0]], models[0], { provider: "anthropic", id: "claude-sonnet-5-5" }).kind, "unchanged");

      const thinkingLevels = ["off", "low", "medium", "high"];
      assert.deepEqual(resolveCycledThinkingLevel(thinkingLevels, "medium", { thinkingLevel: "high" }), { kind: "cycled", level: "high" });
      assert.deepEqual(resolveCycledThinkingLevel(thinkingLevels, "high", { level: "high" }), { kind: "unchanged", level: "high" });
      assert.deepEqual(resolveCycledThinkingLevel(thinkingLevels, "low", null), { kind: "no_change" });

      const modelList = [
        { provider: "anthropic", modelId: "claude-sonnet-4-5", label: "Claude Sonnet 4.5" },
        { provider: "anthropic", modelId: "claude-sonnet-4", label: "Claude Sonnet 4" },
      ];
      for (const [arg, expectedId] of [
        ["claude-sonnet-4", "claude-sonnet-4"],
        ["anthropic/claude-sonnet-4-5", "claude-sonnet-4-5"],
        ["Claude Sonnet 4", "claude-sonnet-4"],
        ["4-5", "claude-sonnet-4-5"],
        ["missing", undefined],
      ]) {
        assert.equal(matchModelOption(modelList, arg)?.modelId, expectedId, `/model match: ${arg}`);
      }
    }]);

    scenarios.push(["Revert turn (chat-only & chat+code) + redo state transitions and HTML export", async () => {
      let s = createInitialPiState();
      assert.equal(s.canRedoRevert, false);
      assert.deepEqual(s.lastRevertedFiles, []);

      const baseSession = mkSession("sess-rev", { projectId: "proj-verity", name: "Revert test", updatedAt: "Just now", messageCount: 4 });
      const msgs = [
        userMsg("u-1", "First prompt", "10:00"),
        { id: "a-1", role: "assistant", content: "First reply", timestamp: "10:00" },
        userMsg("u-2", "Second prompt", "10:01"),
        { id: "a-2", role: "assistant", content: "Second reply", timestamp: "10:01" },
      ];
      s = dispatchAction(s, { type: "session_created", session: baseSession, messages: msgs }, "S18.seed");
      assert.equal(formatChatTranscriptMarkdown(s.messages), "## You\nFirst prompt\n\n## Verity\nFirst reply\n\n## You\nSecond prompt\n\n## Verity\nSecond reply");

      s = dispatchAction(s, {
        type: "turn_reverted", session: { ...baseSession, messageCount: 2 }, messages: msgs.slice(0, 2),
        restoredPrompt: "Second prompt", canRedo: true, revertedFiles: ["src/a.ts", "src/b.ts"],
      }, "S18.revert_code");
      assert.equal(s.messages.length, 2);
      assert.equal(s.canRedoRevert, true);
      assert.deepEqual(s.lastRevertedFiles, ["src/a.ts", "src/b.ts"]);
      assert.equal(s.editorPrefillText, "Second prompt");
      assert.equal(s.isStreaming, false);
      assert.equal(s.pendingQueueCount, 0);

      s = dispatchAction(s, { type: "revert_redone" }, "S18.redo");
      assert.equal(s.canRedoRevert, false);
      assert.deepEqual(s.lastRevertedFiles, []);

      s = dispatchAction(s, {
        type: "turn_reverted", session: { ...baseSession, messageCount: 0 }, messages: [],
        restoredPrompt: "First prompt", canRedo: false, revertedFiles: [],
      }, "S18.revert_chat_only");
      assert.equal(s.messages.length, 0);
      assert.equal(s.canRedoRevert, false);
      assert.equal(s.editorPrefillText, "First prompt");

      const fresh = await tauriApi.newSession("proj-verity");
      assert.ok(fresh);
      const target = { projectId: fresh.session.projectId, sessionId: fresh.session.id };
      await tauriApi.sendPrompt("Local turn one", [], target);
      await tauriApi.abort();
      await tauriApi.sendPrompt("Local turn two", [], target);
      await tauriApi.abort();

      const revLocal2 = await tauriApi.piRevertTurn("local-2", false, 1, "Local turn two");
      assert.equal(revLocal2.restoredPrompt, "Local turn two");
      assert.equal(revLocal2.messages.filter((m) => m.role === "user").length, 1);

      const revLocal1 = await tauriApi.piRevertTurn("local-1", true, undefined, "Local turn one");
      assert.equal(revLocal1.restoredPrompt, "Local turn one");
      assert.equal(revLocal1.messages.length, 0);
      assert.equal(revLocal1.codeReverted, true);
      assert.equal(revLocal1.canRedo, true);
      assert.ok((await tauriApi.piRedoRevert()).restoredFiles.length >= 1);

      await tauriApi.sendPrompt("Export <script>&check</script>", [], target);
      const exported = await tauriApi.exportSessionHtml();
      assert.ok(exported.html.includes("Export &lt;script&gt;&amp;check&lt;/script&gt;"));
      assert.equal(exported.html.includes("<script>"), false);
      await tauriApi.piDeleteSession(fresh.session.id);
    }]);

    scenarios.push(["Incremental message_update streaming deltas (whitespace, snake_case, content_block_delta, text_end)", () => {
      let s = submitPrompt(createInitialPiState(), "u-19", "Stream incrementally", "S19.prompt", "10:19");
      s = dispatchEvent(s, msgStart("m-19", null), "S19.start");
      assert.equal(s.isStreaming, true);
      assert.equal(findMsg(s, "m-19")?.streaming, true);

      s = dispatchEvent(s, { type: "content_block_delta", message_id: "m-19", delta: { type: "thinking_delta", thinking: "Step 1" } }, "S19.thinking_cbd");
      s = dispatchEvent(s, assistantEvent("m-19", { type: "thinking_delta", delta: "\nStep 2" }, true), "S19.thinking_snake");
      assert.equal(findMsg(s, "m-19")?.thinking, "Step 1\nStep 2");

      for (const [ev, expected, tag] of [
        [msgUpdate("m-19", { delta: "Hello" }), "Hello", "d1"],
        [msgUpdate("m-19", { delta: " " }), "Hello ", "d2_space"],
        [{ type: "content_block_delta", message_id: "m-19", delta: { type: "text_delta", text: "world" } }, "Hello world", "d3_cbd"],
        [assistantEvent("m-19", { type: "text_delta", delta: "\n" }, true), "Hello world\n", "d4_newline"],
        [msgUpdate("m-19", { delta: { type: "text_delta", text: "Line 2" } }), "Hello world\nLine 2", "d5_nested_delta"],
      ]) {
        s = dispatchEvent(s, ev, `S19.${tag}`);
        assert.equal(findMsg(s, "m-19")?.content, expected);
      }

      s = dispatchEvent(s, msgUpdate("m-19", {
        delta: null,
        raw_json: JSON.stringify({ type: "message_update", message: { id: "m-19", role: "assistant" }, assistantMessageEvent: { type: "toolcall_delta", delta: '{"path":"crates/verity-core/src/scope.rs"}' } }),
      }), "S19.toolcall_delta_raw_json");
      s = dispatchEvent(s, { type: "content_block_delta", message_id: "m-19", delta: { type: "input_json_delta", partial_json: '{"command":"cargo test"}', delta: '{"command":"cargo test"}' } }, "S19.input_json_delta");
      assert.equal(findMsg(s, "m-19")?.content, "Hello world\nLine 2");
      assert.equal(findMsg(s, "m-19")?.thinking, "Step 1\nStep 2");

      s = dispatchEvent(s, msgUpdate("m-19", { assistantMessageEvent: { type: "text_end", content: "SHOULD_NOT_OVERWRITE" } }), "S19.text_end_noop");
      assert.equal(findMsg(s, "m-19")?.content, "Hello world\nLine 2");
      s = dispatchEvent(s, msgEnd("m-19", { stop_reason: "stop" }), "S19.end");
      assert.equal(s.isStreaming, true);
      assert.equal(findMsg(s, "m-19")?.streaming, false);

      s = streamTurn(s, "Text end only", "m-19b", [], "S19b", "u-19b", "10:20");
      s = dispatchEvent(s, assistantEvent("m-19b", { type: "text_end", content: "Hydrated via text_end" }, true), "S19b.text_end");
      assert.equal(findMsg(s, "m-19b")?.content, "Hydrated via text_end");
      assert.equal(findMsg(s, "m-19b")?.streaming, true);
    }]);

    scenarios.push(["Session archive/unarchive, delete active fallback, and project grouping", async () => {
      let s = dispatchAction(createInitialPiState(), { type: "bootstrap_loaded", data: await tauriApi.bootstrapPiWorkspace() }, "S20.bootstrap");
      const activeProj = s.projects[0];
      assert.ok(activeProj);
      assert.ok(s.sessions.filter((sess) => sess.projectId === activeProj.id && !sess.archived).length >= 2);
      const targetId = s.activeSessionId;
      assert.ok(targetId);

      s = dispatchAction(s, { type: "bootstrap_loaded", data: await tauriApi.piArchiveSession(targetId, true) }, "S20.archive");
      assert.equal(s.sessions.find((sess) => sess.id === targetId)?.archived, true);
      assert.notEqual(s.activeSessionId, targetId);
      assert.equal(s.sessions.filter((sess) => sess.projectId === activeProj.id && !sess.archived).some((sess) => sess.id === targetId), false);
      assert.equal(s.sessions.filter((sess) => Boolean(sess.archived)).length, 1);

      s = dispatchAction(s, { type: "bootstrap_loaded", data: await tauriApi.piArchiveSession(targetId, false) }, "S20.restore");
      assert.equal(s.sessions.find((sess) => sess.id === targetId)?.archived, false);
      assert.equal(s.sessions.filter((sess) => Boolean(sess.archived)).length, 0);

      const toDeleteId = s.activeSessionId;
      const countBeforeDelete = s.sessions.length;
      s = dispatchAction(s, { type: "bootstrap_loaded", data: await tauriApi.piDeleteSession(toDeleteId) }, "S20.delete");
      assert.equal(s.sessions.length, countBeforeDelete - 1);
      assert.equal(s.sessions.some((sess) => sess.id === toDeleteId), false);
      assert.notEqual(s.activeSessionId, toDeleteId);
      assert.ok(s.activeSessionId.length > 0);
    }]);

    scenarios.push(["Desktop IPC commands and piDiscardInterruptedRestore forward project, chat, and expectedGeneration", async () => {
      const calls = [];
      const session = { id: "saved-chat", projectId: "other-project" };
      const target = { sessionId: session.id, projectId: session.projectId };
      await withTauriInvoke(async (command, args) => {
        calls.push([command, args]);
        if (command === "pi_get_session_stats") return { sessionId: "sess-3", totalMessages: 1 };
        if (command === "pi_set_model") return { provider: args.provider, modelId: args.modelId, label: args.modelId };
        if (command === "pi_set_thinking_level") return args.level;
        if (command === "pi_discard_interrupted_restore") return true;
        return null;
      }, async () => {
        const expectedGeneration = "17";
        assert.equal(await tauriApi.switchSession(session, expectedGeneration), null);
        assert.equal(await tauriApi.newSession(session.projectId, undefined, expectedGeneration), null);
        await tauriApi.renameSession(session, "Renamed chat", expectedGeneration);
        await tauriApi.sendPrompt("Check the project", [], target, expectedGeneration);
        const bash = parseBashPrefix("!!echo review");
        await tauriApi.piBash(bash.command, bash.excludeFromContext, expectedGeneration);
        await tauriApi.piGetSessionStats("3");
        await tauriApi.setModel("openai", "gpt-6.1-sol", "3");
        await tauriApi.setThinkingLevel("high", "3");
        await tauriApi.abort("3");
        await tauriApi.abortRetry("3");
        assert.equal(await tauriApi.piDiscardInterruptedRestore("/tmp/proj", "7"), true);
        assert.deepEqual(calls, [
          ["pi_switch_session", { ...target, expectedGeneration }],
          ["pi_new_session", { projectId: target.projectId, parentSession: null, expectedGeneration }],
          ["pi_set_session_name", { ...target, name: "Renamed chat", expectedGeneration }],
          ["pi_prompt", { ...target, message: "Check the project", images: [], expectedGeneration }],
          ["pi_bash", { command: "echo review", excludeFromContext: true, expectedGeneration }],
          ["pi_get_session_stats", { expectedGeneration: "3" }],
          ["pi_set_model", { provider: "openai", modelId: "gpt-6.1-sol", expectedGeneration: "3" }],
          ["pi_set_thinking_level", { level: "high", expectedGeneration: "3" }],
          ["pi_abort", { expectedGeneration: "3" }],
          ["pi_abort_retry", { expectedGeneration: "3" }],
          ["pi_discard_interrupted_restore", { expectedGeneration: "7", projectDir: "/tmp/proj" }],
        ]);
      });
    }]);

    scenarios.push(["prompt_failed and restore_composer (orphan cleanup, draft/attachment restore, edit preservation, generation fencing)", () => {
      let s1 = piReducer(createInitialPiState(), { type: "set_draft", draft: "First draft" });
      const edit1 = s1.composerEdit;
      s1 = piReducer(s1, { type: "prompt_submitted", message: userMsg("pending", "First draft", "") });
      s1 = piReducer(s1, { type: "set_draft", draft: "New draft" });
      s1 = piReducer(s1, { type: "prompt_failed", messageId: "pending", composerEdit: edit1, draft: "First draft", attachments: [] });
      assert.equal(s1.draft, "New draft");
      assert.deepEqual(s1.messages, []);

      const att = imgAttachment("diagram.png", "iVBORw0KGgo=", 12);
      let s2 = submitPrompt(createInitialPiState(), "u-existing", "Prior message", "S23.existing");
      s2 = dispatchEvent(s2, msgEnd("a-existing", { stop_reason: "stop", text: "Prior reply" }), "S23.existing_reply");
      s2 = dispatchAction(s2, { type: "set_draft", draft: "  Retry this prompt  " }, "S23.draft");
      s2 = dispatchAction(s2, { type: "add_attachment", attachment: att }, "S23.attach");
      const optimisticMsg = userMsg("local-orphan-1", "Retry this prompt", "10:05", { attachments: [att] });
      s2 = dispatchAction(s2, { type: "prompt_submitted", message: optimisticMsg }, "S23.submit");
      assert.equal(s2.isStreaming, true);
      assert.equal(s2.draft, "");
      assert.deepEqual(s2.attachments, []);
      s2 = dispatchAction(s2, { type: "prompt_failed", messageId: optimisticMsg.id, composerEdit: s2.composerEdit, draft: "  Retry this prompt  ", attachments: [att] }, "S23.failed");
      assert.equal(s2.isStreaming, false);
      assert.equal(s2.messages.some((m) => m.id === "local-orphan-1"), false);
      assert.equal(s2.messages.some((m) => m.id === "u-existing"), true);
      assert.equal(s2.messages.some((m) => m.id === "a-existing"), true);
      assert.equal(s2.draft, "  Retry this prompt  ");
      assert.deepEqual(s2.attachments, [att]);

      let s3 = workspace(createInitialPiState(), "2", "connected", null, false);
      s3 = piReducer(s3, { type: "set_draft", draft: "new workspace draft" });
      const editInNewGen = s3.composerEdit;
      s3 = workspace(s3, "2", "connected", null, true);
      const staleAtt = [{ filename: "old.png", mimeType: "image/png", dataBase64: "AA==" }];
      const afterStaleFail = piReducer(s3, { type: "prompt_failed", generation: "1", composerEdit: editInNewGen, draft: "stale draft", attachments: staleAtt });
      assert.equal(afterStaleFail.draft, "new workspace draft");
      assert.equal(afterStaleFail.attachments.length, 0);
      assert.equal(afterStaleFail.isStreaming, true);

      const afterStaleRestore = piReducer(s3, { type: "restore_composer", generation: "1", composerEdit: editInNewGen, draft: "stale queued draft", attachments: staleAtt });
      assert.equal(afterStaleRestore.draft, "new workspace draft");
      assert.equal(afterStaleRestore.attachments.length, 0);

      const afterMatchingRestore = piReducer(s3, { type: "restore_composer", generation: "2", composerEdit: editInNewGen, draft: "restored draft", attachments: [] });
      assert.equal(afterMatchingRestore.draft, "restored draft");
    }]);

    scenarios.push(["Generation fencing & cross-workspace resets (sessionStats, error unstick, active vs background settle)", async () => {
      let { state: s, data } = await bootstrappedState("1");
      s = dispatchAction(s, { type: "set_session_stats", stats: { sessionId: "sess-1", totalMessages: 4 } }, "P2.stats");
      assert.equal(s.sessionStats?.totalMessages, 4);
      s = streamTurn(s, "Trigger error", "m-err-p2", ["partial"], "P2.stream");
      s = dispatchEvent(s, { type: "queue_update", pending_count: 2 }, "P2.queue");
      s = dispatchEvent(s, { type: "error", message: "Provider dropped connection" }, "P2.error");
      assert.equal(s.isStreaming, false);
      assert.equal(s.pendingQueueCount, 0);

      const switched = workspace(s, "2", "connected", { ...data, activeSessionId: "sess-2" });
      assert.equal(switched.generation, "2");
      assert.equal(switched.sessionStats, null);

      let s2 = dispatchAction(switched, { type: "set_session_stats", stats: { sessionId: "sess-2", totalMessages: 7 } }, "P2.stats2");
      s2 = dispatchAction(s2, { type: "session_switched", session: mkSession("sess-3", { projectId: data.activeProjectId, name: "S3" }), messages: [] }, "P2.switch");
      assert.equal(s2.generation, "3");
      assert.equal(s2.sessionStats, null);

      let s3 = dispatchAction(switched, { type: "set_session_stats", stats: { contextTokens: 1000, contextWindow: 100000 } }, "stats.set");
      const settledEv = parsePiUiEventPayload({ type: "agent_settled", summary: null });
      s3 = dispatchAction(s3, wsPi(s3.generation, settledEv, "sess-other"), "stats.bgSettle");
      assert.notEqual(s3.sessionStats, null);
      s3 = dispatchAction(s3, { type: "pi_event", event: settledEv }, "stats.activeSettle");
      assert.equal(s3.sessionStats, null);
    }]);

    scenarios.push(["Extension dialogs lifecycle (same-gen preservation, disconnect/gen-bump clear, metadata/deadline/close)", async () => {
      let s = workspace(createInitialPiState(), "5", "connected", mkBootstrap(), true);
      assert.equal(s.generation, "5");
      assert.equal(s.isStreaming, true);

      s = piReducer(s, { type: "pi_event", event: { type: "extension_ui_request", id: "dlg-1", kind: "confirm", title: "Confirm?" } });
      assert.equal(s.extensionDialogs.length, 1);
      s = workspace(s, "5", "connected", null, true);
      assert.equal(s.extensionDialogs.length, 1);
      assert.equal(s.extensionDialogs[0].id, "dlg-1");
      assert.equal(workspace(s, "5", "disconnected", null, false).extensionDialogs.length, 0);
      assert.equal(workspace(s, "6", "connected", null, false).extensionDialogs.length, 0);

      const { state: base } = await bootstrappedState("10");
      const sessA = base.sessions[0];
      const sessB = mkSession("sess-b", { projectId: base.activeProjectId, name: "Chat B", updatedAt: "Just now" });
      let d = dispatchAction(base, {
        type: "pi_event", nowMs: 1000,
        event: parsePiUiEventPayload({ type: "extension_ui_request", id: "dlg-c", kind: "confirm", title: "Deploy?", message: "Push to prod", timeoutMs: 5000, deadlineMs: 99999 }),
      }, "dialog.confirm");
      d = dispatchAction(d, {
        type: "pi_event", nowMs: 1000,
        event: parsePiUiEventPayload({ type: "extension_ui_request", id: "dlg-i", kind: "input", title: "Tag", description: "Release tag", placeholder: "v1.0.0", prefill: "v0.9.0", timeout_ms: 4000 }),
      }, "dialog.input");
      assert.equal(d.extensionDialogs[0].description, "Push to prod");
      assert.equal(d.extensionDialogs[0].deadlineMs, 99999);
      assert.equal(d.extensionDialogs[1].description, "Release tag");
      assert.equal(d.extensionDialogs[1].placeholder, "v1.0.0");
      assert.equal(d.extensionDialogs[1].prefill, "v0.9.0");
      assert.equal(d.extensionDialogs[1].deadlineMs, 5000);

      let multi = dispatchAction(d, { type: "session_switched", session: sessB, messages: [] }, "dialog.switchB");
      multi = dispatchEvent(multi, dialogReq("dlg-b", { title: "B?" }), "dialog.reqB");
      multi = dispatchAction(multi, { type: "pi_event", event: parsePiUiEventPayload({ type: "extension_ui_closed", id: "dlg-b" }) }, "dialog.closeActive");
      multi = dispatchAction(multi, { type: "pi_event", event: parsePiUiEventPayload({ type: "extension_ui_effect", method: "close_dialog", requestId: "dlg-c" }) }, "dialog.closeBuffered");
      assert.equal(multi.extensionDialogs.length, 0);
      assert.deepEqual(multi.sessionBuffers[sessA.id].extensionDialogs.map((x) => x.id), ["dlg-i"]);
    }]);

    scenarios.push(["Thinking display modes, per-turn toggle isolation, and tab open/close/forget lifecycle", () => {
      let s = createInitialPiState();
      assert.equal(s.thinkingDisplayMode, "concise");
      assert.equal(s.autoBackgroundAfterSecs, 120);
      assert.equal(isThinkingExpanded(s.thinkingDisplayMode, s.thinkingExpandedOverrides, "m1"), false);
      assert.equal(isThinkingExpanded(s.thinkingDisplayMode, s.thinkingExpandedOverrides, "m2"), false);

      s = dispatchAction(s, { type: "toggle_thinking_expanded", messageId: "m1" }, "thinking.toggle_m1_concise");
      assert.equal(isThinkingExpanded(s.thinkingDisplayMode, s.thinkingExpandedOverrides, "m1"), true);
      assert.equal(isThinkingExpanded(s.thinkingDisplayMode, s.thinkingExpandedOverrides, "m2"), false);

      s = dispatchAction(s, { type: "set_ui_settings", settings: { thinkingDisplayMode: "verbose", autoBackgroundAfterSecs: -5 } }, "ui_settings.verbose");
      assert.equal(s.thinkingDisplayMode, "verbose");
      assert.equal(s.autoBackgroundAfterSecs, 0);
      assert.equal(isThinkingExpanded(s.thinkingDisplayMode, s.thinkingExpandedOverrides, "m2"), true);
      s = dispatchAction(s, { type: "toggle_thinking_expanded", messageId: "m2" }, "thinking.toggle_m2_verbose");
      assert.equal(isThinkingExpanded(s.thinkingDisplayMode, s.thinkingExpandedOverrides, "m2"), false);
      assert.equal(isThinkingExpanded(s.thinkingDisplayMode, s.thinkingExpandedOverrides, "m1"), true);

      s = dispatchAction(s, { type: "session_switched", session: mkSession("sess-main", { name: "Launch test subagent", messageCount: 1 }), messages: [] }, "tabs.switch_main");
      assert.equal(s.activeTabId, mainTabId("sess-main"));
      assert.equal(s.openTabs.length, 1);

      s = dispatchAction(s, { type: "open_subagent_tab", taskId: "sub-1", parentSessionId: "sess-main", title: "Test subagent", status: "completed" }, "tabs.open_sub");
      assert.equal(s.activeTabId, subagentTabId("sub-1"));
      assert.equal(s.openTabs.length, 2);
      s = dispatchAction(s, { type: "select_tab", tabId: mainTabId("sess-main") }, "tabs.select_main");
      assert.equal(s.activeTabId, mainTabId("sess-main"));
      s = dispatchAction(s, { type: "select_tab", tabId: subagentTabId("sub-1") }, "tabs.select_sub");
      assert.equal(s.activeTabId, subagentTabId("sub-1"));

      s = dispatchAction(s, { type: "close_tab", tabId: subagentTabId("sub-1") }, "tabs.close_sub");
      assert.equal(s.openTabs.length, 1);
      assert.equal(s.activeTabId, mainTabId("sess-main"));
      assert.equal(workspaceTabId(s.openTabs[0]), mainTabId("sess-main"));

      s = dispatchAction(s, { type: "close_tab", tabId: mainTabId("sess-main") }, "tabs.close_sole_main");
      assert.equal(s.openTabs.length, 1);
      assert.equal(s.activeTabId, mainTabId("sess-main"));

      const sess1 = mkSession("s-keep", { projectId: "p1", name: "Keep" });
      const sess2 = mkSession("s-del", { projectId: "p1", name: "Delete me" });
      let ts = dispatchAction(createInitialPiState(), { type: "session_switched", session: sess1, messages: [] }, "tab.s1");
      ts = dispatchAction(ts, { type: "session_switched", session: sess2, messages: [] }, "tab.s2");
      ts = dispatchAction(ts, { type: "open_subagent_tab", taskId: "sub-del", parentSessionId: "s-del", title: "Child of deleted", status: "running" }, "tab.sub_del");
      assert.equal(ts.openTabs.length, 3);
      ts = dispatchAction(ts, { type: "forget_session", sessionId: "s-del" }, "tab.forget");
      assert.deepEqual(ts.openTabs.map(workspaceTabId), [mainTabId("s-keep")]);
      assert.equal(ts.activeTabId, mainTabId("s-keep"));

      let mc = dispatchAction(createInitialPiState(), { type: "session_switched", session: sess1, messages: [] }, "close.s1");
      mc = dispatchAction(mc, { type: "session_switched", session: sess2, messages: [] }, "close.s2");
      mc = dispatchAction(mc, { type: "close_tab", tabId: mainTabId("s-del") }, "close.main2");
      assert.deepEqual(mc.openTabs.map(workspaceTabId), [mainTabId("s-keep")]);
      assert.equal(mc.activeTabId, mainTabId("s-keep"));
    }]);

    scenarios.push(["steer and follow-up stay in pendingQueue without splitting turns, promote on message_end(user), and roll back on failure", () => {
      let s = streamTurn(createInitialPiState(), "First turn", "a-1", ["Working..."], "steer.t1", "u-1");
      s = dispatchAction(s, { type: "set_draft", draft: "Actually focus on scope.rs" }, "steer.draft");
      const edit = s.composerEdit;
      s = dispatchAction(s, { type: "queued_prompt_submitted", item: { id: "steer-1", kind: "steer", text: "Actually focus on scope.rs", createdAtMs: 1000 }, nowMs: 1000 }, "steer.submit");
      assert.equal(s.isStreaming, true);
      assert.equal(s.draft, "");
      assert.equal(s.messages.filter((m) => m.role === "user").length, 1);
      assert.equal(s.pendingQueue.length, 1);
      assert.equal(s.pendingQueue[0].kind, "steer");
      assert.equal(s.pendingQueueCount, 1);

      s = dispatchEvent(s, { type: "queue_update", steering: ["Actually focus on scope.rs"], followUp: ["Then run cargo test"] }, "steer.queue_update");
      assert.equal(s.pendingQueue.length, 2);
      assert.equal(s.pendingQueue[1].kind, "followUp");
      assert.equal(s.pendingQueueCount, 2);

      s = dispatchEvent(s, { type: "message_end", message_id: "srv-u2", role: "user", text: "Actually focus on scope.rs" }, "steer.promote");
      assert.equal(s.messages.filter((m) => m.role === "user").length, 2);
      assert.equal(s.messages[s.messages.length - 1].id, "srv-u2");
      assert.equal(s.pendingQueue.length, 1);
      assert.equal(s.pendingQueue[0].text, "Then run cargo test");

      const draft2 = "Queued follow-up that fails";
      s = dispatchAction(s, { type: "set_draft", draft: draft2 }, "steer.draft2");
      const edit2 = s.composerEdit;
      s = dispatchAction(s, { type: "queued_prompt_submitted", item: { id: "followUp-2", kind: "followUp", text: draft2, createdAtMs: 2000 }, nowMs: 2000 }, "steer.submit2");
      assert.ok(s.pendingQueue.some((i) => i.id === "followUp-2"));
      s = dispatchAction(s, { type: "queued_prompt_failed", generation: s.generation, composerEdit: edit2, itemId: "followUp-2", draft: draft2, attachments: [] }, "steer.fail2");
      assert.equal(s.pendingQueue.some((i) => i.id === "followUp-2"), false);
      assert.equal(s.draft, draft2);
      assert.equal(s.isStreaming, true);
      assert.notEqual(edit, edit2);
    }]);

    scenarios.push(["multi-chat switching while streaming isolates buffers, tracks streamingSessionIds, and uses Untitled fallback", () => {
      const sessA = mkSession("sess-a", { name: "Current session" });
      const sessB = mkSession("sess-b", { name: "   " });
      let s = dispatchAction(createInitialPiState(), { type: "session_switched", session: sessA, messages: [] }, "mc.initA");
      assert.equal(s.openTabs[0]?.title, "Untitled");
      assert.equal(displaySessionName("Current session"), "Untitled");
      assert.equal(displaySessionName(""), "Untitled");
      assert.equal(displaySessionName("Real title"), "Real title");

      s = streamTurn(s, "Long task in A", "a-stream", ["Partial A"], "mc.streamA", "u-a1");
      s = dispatchEvent(s, toolEvent("start", "tc-a1", "bash"), "mc.toolA");
      assert.deepEqual(s.streamingSessionIds, ["sess-a"]);

      s = dispatchAction(s, { type: "session_switched", session: sessB, messages: [userMsg("u-b1", "B prompt")] }, "mc.switchB");
      assert.equal(s.activeSessionId, "sess-b");
      assert.equal(s.isStreaming, false);
      assert.deepEqual(s.streamingSessionIds, ["sess-a"]);
      assert.equal(s.openTabs.find((t) => t.kind === "main" && t.sessionId === "sess-b")?.title, "Untitled");

      s = dispatchAction(s, { type: "session_switched", session: sessA, messages: [] }, "mc.backA");
      assert.equal(s.activeSessionId, "sess-a");
      assert.equal(s.isStreaming, true);
      assert.equal(findMsg(s, "a-stream")?.content, "Partial A");
      assert.equal(findMsg(s, "a-stream")?.toolCalls?.length, 1);
      assert.equal(s.liveTools.length, 0);
      assert.deepEqual(s.streamingSessionIds, ["sess-a"]);

      s = dispatchEvent(s, { type: "agent_settled", summary: "done" }, "mc.settleA");
      assert.equal(s.isStreaming, false);
      assert.deepEqual(s.streamingSessionIds, []);
    }]);

    scenarios.push(["Structured JSON/handoff parsing, GFM markdown, link classification, and cross-fence reference links", () => {
      const handoff = parseStructuredSegments('{"candidate_commit":"abcdef1234567890","summary":"Verified scope bounds."}');
      assert.equal(handoff.length, 1);
      assert.equal(handoff[0].kind, "handoff");
      assert.equal(handoff[0].handoff.shortCommit, "abcdef12");
      assert.equal(handoff[0].handoff.summary, "Verified scope bounds.");

      assert.equal(parseStructuredSegments('Result:\n{"ok":true,"count":3}\nDone.').map((seg) => seg.kind).join(","), "text,json,text");
      assert.equal(parseStructuredSegments('```json\n{"keep":"fenced"}\n```')[0].kind, "text");
      assert.equal(parseStructuredSegments('Pass {"mode":"fast"} to the CLI.')[0].kind, "text");

      const mdSegs = parseMarkdownSegments('**bold with `code`** [bad](javascript:alert(1)) <script>x</script>');
      assert.equal(mdSegs.length, 1);
      assert.equal(mdSegs[0].kind, "html");
      assert.match(mdSegs[0].html, /<strong>bold with <code>code<\/code><\/strong>/);
      assert.doesNotMatch(mdSegs[0].html, /javascript:|<script>/i);
      assert.equal(stripMarkdownToPlainText("## **Check `scope.rs`** with [link](https://example.com)"), "Check scope.rs with link");
      assert.equal(extractThinkingPreview("## Inspecting scope\n\nChecking **bounds**\nChecking `tests`"), "Inspecting scope · Checking bounds · Checking tests");
      const tableSegs = parseMarkdownSegments("| Col A | Col B |\n| --- | --- |\n| `1` | ok |");
      assert.match(tableSegs[0].html, /<div class="pi-md-table-wrap"><table class="pi-md-table">[\s\S]*<\/table><\/div>/);

      for (const [href, expectedKind] of [
        ["https://github.com/example/verity-demo", "external"],
        ["http://127.0.0.1:8080/docs", "external"],
        ["file:///C:/Users/tester/repo/mod.rs", "local"],
        ["file://localhost/tmp/report.md", "local"],
        ["C:\\Users\\tester\\repo", "local"],
        ["D:/work/verity/README.md#L12", "local"],
        ["crates/verity-core/src/url.rs:355", "local"],
        ["README.md:10", "local"],
        ["~/notes/plan.md", "local"],
        ["javascript:alert(1)", "blocked"],
        ["data:text/html,<h1>x</h1>", "blocked"],
        ["file://evil.example/share/a.txt", "blocked"],
        ["//evil.example/share", "blocked"],
        ["\\\\evil.example\\share", "blocked"],
        ["#section-only", "blocked"],
      ]) {
        assert.equal(classifyMarkdownHref(href).kind, expectedKind, `classifyMarkdownHref(${href})`);
      }
      assert.deepEqual(classifyMarkdownHref("https://example.com/report?view=full&page=2"), { kind: "external", href: "https://example.com/report?view=full&page=2" });

      const html = parseMarkdownSegments([
        "[repo](https://github.com/example/verity-demo)",
        "[query](https://example.com/report?view=full&page=2)",
        "[`url.rs`](crates/verity-core/src/url.rs:355)",
        "[win](C:/Temp/report.md)",
        "[fileuri](file:///C:/Temp/report.md)",
        "[readme](README.md:10)",
        "[bad](javascript:alert(1))",
        "![ok-https](https://example.com/a.png?w=1&h=2)",
        "![ok-loopback](http://127.0.0.1:8080/p.png)",
        "![bad-file](file:///C:/Temp/secret.png)",
        "![bad-http](http://example.com/p.png)",
        "![bad-data](data:image/svg+xml,<svg/>)",
      ].join(" "))[0].html;
      assert.match(html, /data-verity-link="external"/);
      assert.match(html, /href="https:\/\/example\.com\/report\?view=full&amp;page=2"/);
      assert.doesNotMatch(html, /&amp;amp;/);
      for (const expectedPath of ["crates/verity-core/src/url.rs:355", "C:/Temp/report.md", "file:///C:/Temp/report.md", "README.md:10"]) {
        assert.ok(html.includes(`href="#" data-verity-link="local" data-verity-path="${expectedPath}"`), `expected rendered local link for ${expectedPath}`);
      }
      assert.match(html, /<span class="pi-md-blocked-link">bad<\/span>/);
      assert.match(html, /<img[^>]*src="https:\/\/example\.com\/a\.png\?w=1&amp;h=2"/);
      assert.match(html, /<img[^>]*src="http:\/\/127\.0\.0\.1:8080\/p\.png"/);
      assert.doesNotMatch(html, /secret\.png|example\.com\/p\.png|data:image/);

      for (const [md, mustContain, mustNotContain] of [
        ["See [docs][d].\n\n```ts\nconst x = 1;\n```\n\n[d]: https://example.com/docs", 'href="https://example.com/docs"', null],
        ["[g]: https://example.com/guide\n\n```ts\nconst y = 2;\n```\n\nRead [guide][g].", 'href="https://example.com/guide"', null],
        ["Try [fake][f].\n\n```md\n[f]: https://evil.example/x\n```", "[fake][f]", "evil.example"],
      ]) {
        const refHtml = parseMarkdownSegments(md).filter((seg) => seg.kind === "html").map((seg) => seg.html).join("");
        assert.ok(refHtml.includes(mustContain), `markdown ref link missing ${mustContain}`);
        if (mustNotContain) assert.equal(refHtml.includes(mustNotContain), false, `markdown leaked ${mustNotContain}`);
      }
    }]);

    scenarios.push(["interleaved steps, agent_end(willRetry) vs agent_settled, turn timestamps, background sessionId isolation, and subagent transcript parsing", () => {
      let s = dispatchAction(createInitialPiState(), { type: "prompt_submitted", message: userMsg("u-steps", "Inspect scope.rs"), nowMs: 10_000 }, "steps.submit");
      assert.equal(s.activeTurnStartedAtMs, 10_000);
      s = dispatchEvent(s, msgStart("a-steps"), "steps.ms");
      s = dispatchEvent(s, msgUpdate("a-steps", { delta: null, thinking_delta: "Plan first." }), "steps.think");
      s = dispatchEvent(s, msgUpdate("a-steps", { delta: "Reading scope.rs now." }), "steps.text1");
      s = dispatchEvent(s, toolEvent("start", "tc-steps-1", "read"), "steps.tool_start");
      s = dispatchEvent(s, toolEvent("end", "tc-steps-1", "read", { is_error: false, result: "ok" }), "steps.tool_end");
      s = dispatchEvent(s, msgUpdate("a-steps", { delta: "All bounds verified." }), "steps.text2");
      const msg = findMsg(s, "a-steps");
      assert.deepEqual(msg?.steps?.map((st) => st.kind), ["thinking", "text", "tool_call", "text"]);
      assert.equal(msg?.steps?.[1].kind === "text" ? msg.steps[1].text : "", "Reading scope.rs now.");
      assert.equal(msg?.steps?.[3].kind === "text" ? msg.steps[3].text : "", "All bounds verified.");
      assert.equal(s.liveTools.length, 0);

      for (const tc of [
        { wire: { type: "agent_end", willRetry: true }, expectedType: "turn_end", staysStreaming: true },
        { wire: { type: "agent_end", willRetry: false }, expectedType: "turn_end", staysStreaming: true },
        { wire: { type: "agent_end", will_retry: true }, expectedType: "turn_end", staysStreaming: true },
        { wire: { type: "agent_end" }, expectedType: "agent_settled", staysStreaming: false },
      ]) {
        const parsed = parsePiUiEventPayload(tc.wire);
        assert.equal(parsed?.type, tc.expectedType);
        const next = piReducer(s, { type: "pi_event", event: parsed, nowMs: 14_500 });
        assert.equal(next.isStreaming, tc.staysStreaming);
        if (!tc.staysStreaming) {
          assert.equal(findMsg(next, "a-steps")?.turnStartedAtMs, 10_000);
          assert.equal(findMsg(next, "a-steps")?.turnEndedAtMs, 14_500);
          assert.equal(next.activeTurnStartedAtMs, null);
        }
      }

      const sessA = mkSession("sess-a", { name: "Active" });
      const sessB = mkSession("sess-b", { name: "Background" });
      let bg = dispatchAction(createInitialPiState(), { type: "session_switched", session: sessA, messages: [userMsg("ua", "Hi A")] }, "bg.init");
      bg = dispatchAction(bg, { ...wsPi(bg.generation, msgStart("b-msg-1"), sessB.id), nowMs: 20_000 }, "bg.start");
      bg = dispatchAction(bg, { ...wsPi(bg.generation, msgUpdate("b-msg-1", { delta: "Background output" }), sessB.id), nowMs: 20_500 }, "bg.delta");
      assert.equal(bg.isStreaming, false);
      assert.equal(bg.messages.length, 1);
      assert.equal(bg.sessionBuffers[sessB.id]?.isStreaming, true);
      assert.equal(bg.sessionBuffers[sessB.id]?.messages[0]?.content, "Background output");
      assert.deepEqual(bg.streamingSessionIds, [sessB.id]);

      bg = dispatchAction(bg, { ...wsPi(bg.generation, dialogReq("bg-dlg-1", { title: "Approve background step?", options: ["Yes", "No"] }), sessB.id), nowMs: 20_600 }, "bg.dialog");
      assert.deepEqual(bg.extensionDialogs, []);
      assert.equal(bg.sessionBuffers[sessB.id]?.extensionDialogs[0]?.id, "bg-dlg-1");
      bg = dispatchAction(bg, { type: "session_switched", session: sessB, messages: [] }, "bg.switch_to_b");
      assert.equal(bg.extensionDialogs[0]?.title, "Approve background step?");
      bg = dispatchAction(bg, { type: "session_switched", session: sessA, messages: [userMsg("ua", "Hi A")] }, "bg.switch_back_a");
      assert.deepEqual(bg.extensionDialogs, []);
      assert.equal(bg.sessionBuffers[sessB.id]?.extensionDialogs.length, 1);
      bg = dispatchAction(bg, { type: "session_switched", session: sessB, messages: [] }, "bg.switch_to_b_again");
      bg = dispatchAction(bg, { type: "shift_extension_dialog", dialogId: "bg-dlg-1" }, "bg.answer_dialog");
      assert.deepEqual(bg.extensionDialogs, []);
      bg = dispatchAction(bg, { type: "session_switched", session: sessA, messages: [userMsg("ua", "Hi A")] }, "bg.switch_a_after_answer");
      assert.deepEqual(bg.sessionBuffers[sessB.id]?.extensionDialogs, []);

      for (const tc of [
        {
          label: "camelCase native Rust wire shape",
          raw: {
            taskId: "sub-native", prompt: "Audit URL parser", summary: "All good", workedDurationSecs: 12.345,
            entries: [
              { id: "e1", role: "tool", text: "cargo test passed", toolName: "bash", timestampMs: 1_700_000_000_000 },
              { id: "e2", role: "assistant", text: "Final answer.", thinking: "Checked bounds", timestampMs: 1_700_000_005_000 },
            ],
          },
          expectedDurationMs: 12345, expectedToolContent: "cargo test passed", expectedAnswer: "Final answer.",
          expectedTs: new Date(1_700_000_005_000).toISOString(),
        },
        {
          label: "snake_case + legacy content fallback",
          raw: {
            task_id: "sub-legacy", goal: "Legacy task", worked_duration_secs: 4.5,
            entries: [
              { id: "l1", role: "tool", content: "tool output", tool_name: "read", timestamp_ms: 1_700_000_010_000 },
              { id: "l2", role: "assistant", content: "Legacy answer.", timestamp_ms: 1_700_000_020_000 },
            ],
          },
          expectedDurationMs: 4500, expectedToolContent: "tool output", expectedAnswer: "Legacy answer.",
          expectedTs: new Date(1_700_000_020_000).toISOString(),
        },
      ]) {
        const parsed = parseSubagentTranscriptView(tc.raw, "fallback");
        assert.equal(parsed.durationMs, tc.expectedDurationMs, tc.label);
        assert.equal(parsed.entries[0]?.content, tc.expectedToolContent, tc.label);
        assert.equal(parsed.entries[1]?.content, tc.expectedAnswer, tc.label);
        assert.equal(parsed.entries[1]?.timestamp, tc.expectedTs, tc.label);
      }
      const parsedErrTr = parseSubagentTranscriptView({
        task_id: "sub-err",
        entries: [
          { id: "e1", role: "assistant", text: "Final verified answer" },
          { id: "e2", role: "toolResult", tool_name: "bash", args: { command: "cargo test" }, is_error: true, exit_code: 101, text: "test failed" },
        ],
      }, "sub-err");
      assert.equal(parsedErrTr.entries[0].role, "assistant");
      assert.equal(parsedErrTr.entries[1].role, "tool");
      assert.equal(parsedErrTr.entries[1].toolStatus, "error");
      assert.equal(parsedErrTr.entries[1].command, "cargo test");
      assert.equal(parsedErrTr.entries[1].exitCode, 101);
      assert.equal(parsedErrTr.entries[1].isError, true);

      let settled = piReducer(s, { type: "pi_event", event: parsePiUiEventPayload({ type: "agent_settled", summary: "done" }), nowMs: 14_500 });
      const prevEndedAt = findMsg(settled, "a-steps")?.turnEndedAtMs;
      assert.equal(prevEndedAt, 14_500);
      settled = dispatchAction(settled, { type: "prompt_submitted", message: userMsg("u-next", "Follow-up"), nowMs: 20_000 }, "steps.next_prompt");
      assert.equal(findMsg(settled, "a-steps")?.turnEndedAtMs, prevEndedAt);
      assert.equal(findMsg(settled, "a-steps")?.streaming, false);
      settled = dispatchEvent(settled, msgStart("a-steps"), "steps.reused_id");
      assert.equal(findMsg(settled, "a-steps")?.turnEndedAtMs, prevEndedAt);
      assert.equal(findMsg(settled, "a-steps")?.streaming, false);
      const newestMsg = settled.messages[settled.messages.length - 1];
      assert.notEqual(newestMsg.id, "a-steps");
      assert.equal(newestMsg.streaming, true);

      const activity = summarizeActivitySteps([
        { kind: "thinking", id: "th-1", text: "Plan", durationMs: 3000 },
        ...[["t1", "bash", "done"], ["t2", "ctx_execute", "error"], ["t3", "read", "done"], ["t4", "edit", "done"],
          ["t5", "grep", "done"], ["t6", "verity_delegate", "done"], ["t7", "custom_tool", "done"], ["t8", "custom_tool", "done"]]
          .map(([id, name, status]) => ({ kind: "tool_call", tool: { id, name, status } })),
      ], 14_000);
      assert.equal(activity.hasError, true);
      assert.equal(activity.failedCount, 1);
      assert.equal(activity.label, "Worked for 14s · 2 commands · 1 read · 1 edit · 1 search · 1 agent · 2 tools · 1 failed");
      const thinkOnly = summarizeActivitySteps([{ kind: "thinking", id: "th-only", text: "Just thinking", durationMs: 8000 }], 8000);
      assert.equal(thinkOnly.hasError, false);
      assert.equal(thinkOnly.label, "Thought for 8s");
    }]);

    scenarios.push(["Custom notices, delegations_changed parsing, and per-session isolation", () => {
      let ns = streamTurn(createInitialPiState(), "Delegate work", "a-live", ["Working on main..."], "notice.t1", "u-live");
      ns = dispatchEvent(ns, { type: "message_start", message_id: "n-sub-1", role: "custom", customType: "verity-subagent-complete" }, "notice.start");
      ns = dispatchEvent(ns, {
        type: "message_end", message_id: "n-sub-1", role: "custom", customType: "verity-subagent-complete",
        details: { notices: [{ taskId: "scope-audit", mode: "audit", elapsedSecs: 110.4, status: "completed", checking: "not_checked", phase: "finished", reason: "0 violations", summary: "All checks clean.", isError: false }] },
        text: "Subagent **scope-audit** finished with 0 violations.",
      }, "notice.end");
      assert.equal(ns.isStreaming, true);
      const noticeMsg = findMsg(ns, "n-sub-1");
      assert.equal(noticeMsg?.role, "notice");
      assert.equal(noticeMsg?.customType, "verity-subagent-complete");
      assert.equal(noticeMsg?.noticeDetails?.notices.length, 1);
      assert.equal(noticeMsg?.noticeDetails?.notices[0]?.taskId, "scope-audit");
      assert.equal(noticeMsg?.noticeDetails?.notices[0]?.phase, "finished");
      assert.equal(findMsg(ns, "a-live")?.streaming, true);

      const parsedRawNotice = parsePiUiEventPayload({
        type: "message_end", message_id: "n-sub-raw", role: "custom",
        text: "[verity-subagent-complete] Background delegation finished (raw-task)",
        raw_json: JSON.stringify({
          customType: "verity-subagent-complete",
          details: { notices: [{ taskId: "raw-task", mode: "tested", elapsedSecs: 12.5, status: "timed_out", failureKind: "timeout", summary: "", isError: true }] },
        }),
      });
      assert.equal(parsedRawNotice?.type, "message_end");
      assert.equal(parsedRawNotice?.custom_type, "verity-subagent-complete");
      assert.equal(parsedRawNotice?.details?.notices[0]?.failureKind, "timeout");
      const parsedDelegations = parsePiUiEventPayload({
        type: "delegations_changed",
        delegations: [{ tool_call_id: "tc-d1", task_id: "live-1", repo_path: "/tmp/repo", launch_finished: false }],
      });
      assert.equal(parsedDelegations?.type, "delegations_changed");
      assert.equal(parsedDelegations?.delegations.length, 1);
      assert.equal(parsedDelegations?.delegations[0]?.task_id, "live-1");

      const sess1 = mkSession("s-keep", { projectId: "p1", name: "Keep" });
      const sess2 = mkSession("s-del", { projectId: "p1", name: "Delete me" });
      let iso = dispatchAction(createInitialPiState(), { type: "session_switched", session: sess1, messages: [userMsg("u1", "A")] }, "iso.s1");
      iso = dispatchEvent(iso, { type: "compaction_start", reason: "manual" }, "iso.compactA");
      iso = dispatchAction(iso, { type: "turn_reverted", session: sess1, messages: [userMsg("u1", "A")], restoredPrompt: null, canRedo: true, revertedFiles: ["src/a.ts"] }, "iso.revertA");
      assert.equal(iso.isCompacting, true);
      assert.equal(iso.canRedoRevert, true);
      iso = dispatchAction(iso, { type: "session_switched", session: sess2, messages: [userMsg("u2", "B")] }, "iso.s2");
      assert.equal(iso.isCompacting, false);
      assert.equal(iso.canRedoRevert, false);
      iso = dispatchAction(iso, wsPi("1", { type: "compaction_end", aborted: false, will_retry: false, error_message: null, summary: null }, sess1.id), "iso.bgCompactEnd");
      assert.equal(iso.sessionBuffers[sess1.id]?.isCompacting, false);
      iso = dispatchAction(iso, { type: "bootstrap_loaded", data: mkBootstrap({ sessions: [sess1, sess2], activeSessionId: sess1.id, messages: [userMsg("u1", "A")] }) }, "iso.backToS1");
      assert.equal(iso.isCompacting, false);
      assert.equal(iso.canRedoRevert, true);
      assert.deepEqual(iso.lastRevertedFiles, ["src/a.ts"]);

      let live = dispatchAction(iso, { type: "prompt_submitted", message: userMsg("u-live", "Go"), nowMs: 10_000 }, "iso.live");
      live = workspace(live, live.generation, "switching", null, false);
      assert.equal(live.isStreaming, true);
      live = dispatchAction(live, { type: "turn_aborted", generation: "0", nowMs: 11_000 }, "iso.staleAbort");
      assert.equal(live.isStreaming, true);
      live = dispatchAction(live, { type: "queued_prompt_submitted", item: { id: "fu-1", kind: "followUp", text: "Next step", createdAtMs: 12_000 }, nowMs: 12_000 }, "iso.fuSubmit");
      live = dispatchAction(live, { type: "pi_event", event: { type: "message_end", message_id: "fu-u1", role: "user", text: "Next step", thinking: null, stop_reason: null, error_message: null, custom_type: null, details: null }, nowMs: 25_000 }, "iso.fuPromote");
      assert.equal(live.activeTurnStartedAtMs, 25_000);
    }]);

    scenarios.push(["Wire-parity state transitions (catalog, settings hydration, providers_updated, live queue, drafts, contextUsage, optimistic settle, FIFO attachments, fork prefill)", async () => {
      const fresh = createInitialPiState();
      assert.deepEqual(fresh.models, []);
      assert.equal(fresh.selectedModel, null);

      const { state: base, data: fixture } = await bootstrappedState("1");
      const hydrated = dispatchAction(base, {
        type: "bootstrap_loaded",
        data: { ...fixture, autoCompactionEnabled: false, autoRetryEnabled: false, steeringMode: "all", followUpMode: "all" },
      }, "bootstrap.settings");
      assert.equal(hydrated.autoCompactionEnabled, false);
      assert.equal(hydrated.autoRetryEnabled, false);
      assert.equal(hydrated.steeringMode, "all");
      assert.equal(hydrated.followUpMode, "all");

      const customProv = (models) => [{ id: "custom-a", name: "Custom A", api: "openai-completions", base_url: "http://127.0.0.1:8080/v1", models, sign_in_url: null, has_api_key: true }];
      let prov = dispatchAction(hydrated, { type: "providers_updated", providers: customProv(["m-old", "m-keep"]) }, "providers.add");
      prov = dispatchAction(prov, { type: "model_selected", model: { provider: "custom-a", modelId: "m-old", label: "m-old" } }, "providers.sel");
      prov = dispatchAction(prov, { type: "providers_updated", providers: customProv(["m-keep"]) }, "providers.trim");
      assert.equal(prov.models.some((m) => m.provider === "custom-a" && m.modelId === "m-old"), false);
      assert.notEqual(prov.selectedModel?.modelId, "m-old");

      let liveQ = dispatchAction(hydrated, { type: "prompt_submitted", message: userMsg("local-q1", "Start"), nowMs: 100 }, "liveQueue.start");
      liveQ = dispatchAction(liveQ, { type: "queued_prompt_submitted", item: { id: "st-1", kind: "steer", text: "Steer now", createdAtMs: 120 }, nowMs: 120 }, "liveQueue.q");
      liveQ = dispatchAction(liveQ, { type: "bootstrap_loaded", data: { ...fixture, messages: [...liveQ.messages, { id: "a-extra", role: "assistant", content: "Partial", timestamp: "10:01" }] } }, "liveQueue.refresh");
      assert.equal(liveQ.isStreaming, true);
      assert.equal(liveQ.pendingQueue.length, 1);
      assert.equal(liveQ.pendingQueue[0].text, "Steer now");

      const imgA = imgAttachment("a.png", "AA==");
      const imgB = imgAttachment("b.png", "BB==");
      let d = dispatchAction(hydrated, { type: "set_draft", draft: "Draft in A" }, "drafts.draftA");
      d = dispatchAction(d, { type: "add_attachment", attachment: imgA }, "drafts.attA");
      const sessA = d.sessions.find((s) => s.id === d.activeSessionId);
      const sessB = mkSession("sess-b", { projectId: d.activeProjectId, name: "Chat B", updatedAt: "Just now" });
      d = dispatchAction(d, { type: "session_switched", session: sessB, messages: [] }, "drafts.toB");
      assert.equal(d.draft, "");
      assert.deepEqual(d.attachments, []);
      d = dispatchAction(d, { type: "session_switched", session: sessA, messages: d.messages }, "drafts.backA");
      assert.equal(d.draft, "Draft in A");
      assert.equal(d.attachments.length, 1);
      assert.ok(typeof d.attachments[0].id === "string" && d.attachments[0].id.length > 0);
      assert.deepEqual(d.attachments.map(({ id: _id, ...rest }) => rest), [imgA]);

      for (const [stats, expected] of [
        [{ tokens: { total: 95000 }, contextWindow: 200000, contextUsage: { tokens: 12000, contextWindow: 200000, percent: 6 } }, { tokens: 12000, contextWindow: 200000, percent: 6 }],
        [{ tokens: { total: 95000 }, contextWindow: 200000 }, { tokens: null, contextWindow: 200000, percent: null }],
        [{ contextTokens: 50000, contextWindow: 100000 }, { tokens: 50000, contextWindow: 100000, percent: 50 }],
      ]) {
        assert.deepEqual(resolveContextUsage(stats), expected);
      }

      let extCmd = dispatchAction(hydrated, { type: "prompt_submitted", message: userMsg("local-ext", "/custom-ext"), nowMs: 200 }, "extCmd.sub");
      extCmd = dispatchEvent(extCmd, { type: "agent_settled", summary: null }, "extCmd.settle");
      assert.equal(extCmd.isStreaming, false);
      assert.equal(extCmd.activeTurnStartedAtMs, null);

      let qState = dispatchAction(hydrated, { type: "prompt_submitted", message: userMsg("local-sk", "/skill:audit"), nowMs: 300 }, "skill.sub");
      qState = dispatchEvent(qState, { type: "message_end", message_id: "srv-sk", role: "user", text: "Expanded audit instructions..." }, "skill.echo");
      assert.equal(qState.messages.filter((m) => m.role === "user" && (m.id === "srv-sk" || m.id === "local-sk")).length, 1);
      qState = dispatchAction(qState, { type: "queued_prompt_submitted", item: { id: "q-1", kind: "followUp", text: "Check", attachments: [imgA], createdAtMs: 310 }, nowMs: 310 }, "fifo.q1");
      qState = dispatchAction(qState, { type: "queued_prompt_submitted", item: { id: "q-2", kind: "followUp", text: "Check", attachments: [imgB], createdAtMs: 320 }, nowMs: 320 }, "fifo.q2");
      qState = dispatchEvent(qState, { type: "queue_update", steering: [], follow_up: ["Check"], pending_count: 1 }, "fifo.fifo");
      assert.equal(qState.pendingQueue.length, 1);
      assert.deepEqual(qState.pendingQueue[0].attachments, [imgB]);

      let forked = dispatchAction(hydrated, { type: "session_created", session: sessB, messages: [], restoredPrompt: "Retry image", restoredAttachments: [imgA] }, "forkPrefill.fork");
      assert.equal(forked.editorPrefillText, "Retry image");
      assert.deepEqual(forked.editorPrefillAttachments, [imgA]);
      forked = dispatchAction(forked, { type: "consume_editor_prefill" }, "forkPrefill.consume");
      assert.equal(forked.editorPrefillText, null);
      assert.equal(forked.editorPrefillAttachments, null);
    }]);

    scenarios.push(["Disconnected catalog and background extension effects", async () => {
      const { state: base, data: fixture } = await bootstrappedState("10");
      const sessA = base.sessions[0];
      const sessB = mkSession("sess-b", { projectId: base.activeProjectId, name: "Chat B", updatedAt: "Just now" });

      let disc = workspace(base, "10", "disconnected", { ...fixture, sessions: [sessA, sessB] });
      assert.equal(disc.connectionState, "disconnected");
      assert.equal(disc.sessions.length, 2);
      disc = workspace(disc, "10", "disconnected", { ...fixture, sessions: [sessA] });
      assert.deepEqual(disc.sessions.map((s) => s.id), [sessA.id]);

      let bg = dispatchAction(base, { type: "session_switched", session: sessB, messages: [] }, "bgEffect.seedB");
      bg = dispatchAction(bg, { type: "session_switched", session: sessA, messages: base.messages }, "bgEffect.toA");
      for (const raw of [
        { type: "extension_ui_effect", method: "notify", message: "Build ready", notifyType: "info" },
        { type: "extension_ui_effect", method: "setStatus", statusKey: "ci", statusText: "passing" },
        { type: "extension_ui_effect", method: "setWidget", widgetKey: "lint", widgetLines: ["0 errors"] },
      ]) {
        bg = dispatchAction(bg, wsPi(bg.generation, parsePiUiEventPayload(raw), sessB.id), "bgEffect.bg");
      }
      assert.ok(bg.extensionToasts.some((t) => t.message.includes("[Chat B]") && t.message.includes("Build ready")));
      assert.equal(bg.sessionBuffers[sessB.id].extensionStatus.ci, "passing");
      assert.deepEqual(bg.sessionBuffers[sessB.id].extensionWidgets[0].lines, ["0 errors"]);
      const backB = dispatchAction(bg, { type: "session_switched", session: sessB, messages: [] }, "bgEffect.restoreB");
      assert.equal(backB.extensionStatus.ci, "passing");
      assert.deepEqual(backB.extensionWidgets[0].lines, ["0 errors"]);
    }]);

    scenarios.push(["Modal fencing, unique attachment IDs, project tab persistence, and optimistic setting tracker", async () => {
      const { createOptimisticSettingTracker, persistProjectTabIds } = reducerMod;
      const { state: base, data: fixture } = await bootstrappedState("10");
      const sessA = base.sessions[0];
      const sessB = mkSession("sess-b", { projectId: base.activeProjectId, name: "Chat B", updatedAt: "Just now" });

      const forkModal = { kind: "fork", candidates: [{ entryId: "e1", preview: "Hi", timestamp: "10:00", canFork: true }] };
      const histModal = { kind: "history", nodes: [{ id: "n1", parentId: null, role: "user", preview: "x", timestamp: "10:00", depth: 0, isActiveBranch: true }] };
      let mState = dispatchAction(base, { type: "begin_workspace_modal", requestId: 1 }, "modalFence.open1");
      mState = dispatchAction(mState, { type: "set_modal", modal: null }, "modalFence.close");
      mState = dispatchAction(mState, { type: "workspace_modal", generation: mState.generation, requestId: 1, modal: forkModal }, "modalFence.lateAfterClose");
      assert.equal(mState.modal, null);
      mState = dispatchAction(mState, { type: "begin_workspace_modal", requestId: 2 }, "modalFence.open2");
      mState = dispatchAction(mState, { type: "begin_workspace_modal", requestId: 3 }, "modalFence.open3");
      mState = dispatchAction(mState, { type: "workspace_modal", generation: mState.generation, requestId: 2, modal: histModal }, "modalFence.stale2");
      assert.equal(mState.modal, null);
      mState = dispatchAction(mState, { type: "workspace_modal", generation: mState.generation, requestId: 3, modal: forkModal }, "modalFence.fresh3");
      assert.equal(mState.modal?.kind, "fork");

      let aState = dispatchAction(base, { type: "add_attachment", attachment: imgAttachment("screenshot.png", "MQ==", 1) }, "attachId.add1");
      aState = dispatchAction(aState, { type: "add_attachment", attachment: imgAttachment("screenshot.png", "Mg==", 2) }, "attachId.add2");
      assert.equal(aState.attachments.length, 2);
      assert.notEqual(aState.attachments[0].id, aState.attachments[1].id);
      const keepId = aState.attachments[1].id;
      aState = dispatchAction(aState, { type: "remove_attachment", id: aState.attachments[0].id, filename: "screenshot.png" }, "attachId.rm1");
      assert.deepEqual(aState.attachments.map((a) => [a.id, a.base64_data]), [[keepId, "Mg=="]]);

      const memStorage = new Map();
      const prevStorage = globalThis.localStorage;
      try {
        globalThis.localStorage = {
          getItem: (k) => (memStorage.has(k) ? memStorage.get(k) : null),
          setItem: (k, v) => { memStorage.set(k, String(v)); },
        };
        persistProjectTabIds(base.activeProjectId, [
          { kind: "main", sessionId: sessA.id, title: sessA.name },
          { kind: "main", sessionId: sessB.id, title: sessB.name },
          { kind: "main", sessionId: "deleted-sess", title: "Gone" },
        ]);
        const restored = dispatchAction(createInitialPiState(), { type: "bootstrap_loaded", data: { ...fixture, sessions: [sessA, sessB] } }, "openTabs.restore");
        assert.deepEqual(restored.openTabs.map((t) => (t.kind === "main" ? t.sessionId : t.taskId)), [sessA.id, sessB.id]);
      } finally {
        if (prevStorage === undefined) delete globalThis.localStorage;
        else globalThis.localStorage = prevStorage;
      }

      const tracker = createOptimisticSettingTracker();
      tracker.confirmExternal("mode", "one-at-a-time");
      const r1 = tracker.begin("mode", "one-at-a-time");
      const r2 = tracker.begin("mode", "all");
      assert.deepEqual(tracker.confirm("mode", r1, "all"), { isLatest: false });
      assert.equal(tracker.getConfirmed("mode"), "all");
      assert.deepEqual(tracker.reject("mode", r2), { isLatest: true, rollbackValue: "all" });
      const r3 = tracker.begin("mode", "all");
      const r4 = tracker.begin("mode", "one-at-a-time");
      assert.deepEqual(tracker.confirm("mode", r4, "one-at-a-time"), { isLatest: true });
      assert.equal(tracker.reject("mode", r3).isLatest, false);

      let qState = dispatchAction(base, { type: "prompt_submitted", message: userMsg("local-u1", "First turn") }, "imgQueue.submit");
      qState = dispatchAction(qState, {
        type: "queued_prompt_submitted",
        item: { id: "q-img-a", kind: "followUp", text: "", attachments: [imgAttachment("a.png", "QUFB", 3)], createdAtMs: 10 },
      }, "imgQueue.enqueueA");
      qState = dispatchAction(qState, {
        type: "queued_prompt_submitted",
        item: { id: "q-img-b", kind: "followUp", text: "", attachments: [imgAttachment("b.png", "QkJC", 3)], createdAtMs: 20 },
      }, "imgQueue.enqueueB");
      qState = dispatchAction(qState, {
        type: "pi_event",
        event: parsePiUiEventPayload({ type: "queue_update", steering: [], follow_up: [], pending_count: 1 }),
      }, "imgQueue.queueUpdateAfterA");
      const imgEndA = parsePiUiEventPayload({
        type: "message_end",
        message_id: "u-img-a",
        message: { role: "user", content: [{ type: "image", mimeType: "image/png", data: "QUFB" }] },
      });
      assert.equal(imgEndA?.attachments?.[0]?.base64_data, "QUFB");
      qState = dispatchAction(qState, { type: "pi_event", event: imgEndA }, "imgQueue.deliverA");
      qState = dispatchAction(qState, {
        type: "pi_event",
        event: parsePiUiEventPayload({ type: "queue_update", steering: [], follow_up: [], pending_count: 0 }),
      }, "imgQueue.queueUpdateAfterB");
      const imgEndB = parsePiUiEventPayload({
        type: "message_end",
        message_id: "u-img-b",
        message: { role: "user", content: [{ type: "image", mimeType: "image/png", data: "QkJC" }] },
      });
      qState = dispatchAction(qState, { type: "pi_event", event: imgEndB }, "imgQueue.deliverB");
      assert.deepEqual(
        qState.messages.filter((m) => m.id === "u-img-a" || m.id === "u-img-b").map((m) => m.attachments?.[0]?.base64_data),
        ["QUFB", "QkJC"]
      );
    }]);

    let scenariosPassed = 0;
    for (const [name, fn] of scenarios) {
      await fn();
      scenariosPassed += 1;
      console.log(`  [PASS] Scenario ${scenariosPassed}: ${name}`);
    }

    const TRACE_COUNT = 500;
    const rand = createPrng(0x5eed2026);
    const msgIdPool = ["m-1", "m-2", "m-3", "u-1", null];
    const toolIdPool = ["tc-1", "tc-2", "tc-3", "tc-4", null];
    const toolNamePool = ["read", "write", "bash", "grep"];
    const stopReasons = ["stop", "end_turn", "length", "max_tokens", "error", "aborted", "cancelled", "canceled", "toolUse", null];
    const roles = ["assistant", "user", "toolResult", "system", null];
    const textPool = ["hello ", "🌍✨", "chunk ", "", null];

    let totalSteps = 0;

    function randomAction(stepIdx) {
      const r = rand();
      if (r < 0.08) return { type: "prompt_submitted", message: userMsg(`u-fuzz-${stepIdx}`, `Prompt ${stepIdx}`) };
      if (r < 0.12) return { type: "prompt_failed" };
      if (r < 0.18) return { type: "turn_aborted" };
      if (r < 0.21) return { type: "session_switched", session: { id: `sess-${stepIdx}`, projectId: "proj-1" }, messages: [userMsg(`hist-u-${stepIdx}`, "hist", "09:00")] };
      if (r < 0.24) return { type: "session_created", session: mkSession(`sess-new-${stepIdx}`, { name: `Session ${stepIdx}`, path: `/tmp/${stepIdx}.jsonl`, updatedAt: "Just now" }), messages: [] };
      if (r < 0.27) return { type: "event_stream_failed", error: "ACL denied pi:event" };
      if (r < 0.30) return { type: "set_error", error: rand() < 0.5 ? "IPC error" : null };

      let raw;
      const er = rand();
      if (er < 0.12) {
        raw = msgStart(pick(rand, msgIdPool), pick(rand, roles));
      } else if (er < 0.22) {
        raw = msgUpdate(pick(rand, msgIdPool), { delta: pick(rand, textPool), thinking_delta: pick(rand, textPool) });
      } else if (er < 0.28) {
        const nestedKind = pick(rand, ["thinking_start", "thinking_delta", "thinking_end", "toolcall_delta", "input_json_delta"]);
        const msgId = pick(rand, msgIdPool);
        if (nestedKind === "thinking_start") raw = msgUpdate(msgId, { delta: null, thinking_phase: "start" });
        else if (nestedKind === "thinking_end") raw = msgUpdate(msgId, { delta: null, thinking_phase: "end", thinking_content: "thought summary" });
        else if (nestedKind === "thinking_delta") raw = msgUpdate(msgId, { delta: null, thinking_delta: "hmm " });
        else raw = msgUpdate(msgId, { delta: null, raw_json: JSON.stringify({ type: "message_update", assistantMessageEvent: { type: nestedKind, delta: '{"arg":"val"}' } }) });
      } else if (er < 0.44) {
        const sr = pick(rand, stopReasons);
        raw = { type: "message_end", message_id: pick(rand, msgIdPool), role: pick(rand, roles), stop_reason: sr, text: pick(rand, textPool), thinking: pick(rand, textPool), error_message: sr === "error" ? "HTTP 500" : null };
      } else if (er < 0.56) {
        raw = toolEvent("start", pick(rand, toolIdPool), pick(rand, toolNamePool));
      } else if (er < 0.61) {
        const wrapped = rand() < 0.5;
        raw = toolEvent("update", pick(rand, toolIdPool), pick(rand, toolNamePool), { partial_output: wrapped ? JSON.stringify({ content: [{ text: "unwrapped chunk" }] }) : pick(rand, textPool) });
      } else if (er < 0.66) {
        const withWrappedResult = rand() < 0.4;
        raw = toolEvent("end", pick(rand, toolIdPool), pick(rand, toolNamePool), { is_error: rand() < 0.3, ...(withWrappedResult ? { result: JSON.stringify({ content: [{ text: "final tool text" }] }) } : {}) });
      } else if (er < 0.74) {
        raw = { type: "queue_update", pending_count: pick(rand, [0, 1, 2, 5]) };
      } else if (er < 0.80) {
        raw = { type: "auto_retry_start", attempt: 1, max_attempts: 3, delay_ms: 1500, error_message: "429" };
      } else if (er < 0.86) {
        raw = { type: "auto_retry_end", attempt: 2, success: rand() < 0.5, final_error: "Retry failed" };
      } else if (er < 0.90) {
        raw = { type: "error", message: "Runtime error" };
      } else if (er < 0.94) {
        raw = { type: "process_exited", exit_code: 1, stderr_tail: "crash" };
      } else {
        raw = { type: pick(rand, ["agent_settled", "agent_end", "turn_end"]), summary: "done" };
      }

      const event = parsePiUiEventPayload(raw);
      assert.ok(event !== null, `Fuzzer generated unparseable event: ${JSON.stringify(raw)}`);
      return { type: "pi_event", event, __raw: raw };
    }

    for (let trace = 0; trace < TRACE_COUNT; trace += 1) {
      let state = createInitialPiState();
      const steps = 25 + Math.floor(rand() * 21);
      for (let step = 0; step < steps; step += 1) {
        const actionWithMeta = randomAction(step);
        const rawPayload = actionWithMeta.__raw ?? null;
        const action = actionWithMeta.type === "pi_event" ? { type: "pi_event", event: actionWithMeta.event } : actionWithMeta;
        const ctx = `Trace ${trace + 1} step ${step + 1} (${action.type}${action.type === "pi_event" ? `:${action.event.type}` : ""})`;
        const next = piReducer(state, action);
        assertStepInvariants(state, action, next, ctx, rawPayload);

        if (action.type === "pi_event" && action.event.type === "process_exited") {
          const settledEvent = parsePiUiEventPayload({ type: "agent_settled", summary: "trailing" });
          const afterSettled = piReducer(next, { type: "pi_event", event: settledEvent });
          assert.equal(afterSettled.isStreaming, false, `${ctx}+agent_settled: isStreaming !== false`);
          assert.equal(afterSettled.connectionState, "disconnected", `${ctx}+agent_settled: connectionState !== disconnected`);
          assert.equal(hasVisibleError(afterSettled), true, `${ctx}+agent_settled: hasVisibleError lost after trailing agent_settled`);
          assertStepInvariants(next, { type: "pi_event", event: settledEvent }, afterSettled, `${ctx}+agent_settled`);
        }

        state = next;
        totalSteps += 1;
      }
    }

    console.log(
      `\nALL PASSED: ${scenariosPassed}/${scenarios.length} realistic scenarios + ${TRACE_COUNT}/${TRACE_COUNT} property-based traces (${totalSteps} steps, 8 laws verified at every step).`
    );
  } finally {
    await server.close();
  }
}

main().catch((err) => {
  console.error("\nVERIFICATION FAILED:", err);
  process.exit(1);
});
