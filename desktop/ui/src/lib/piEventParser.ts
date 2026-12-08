import { isRecord } from "../types/delegation";
import {
  isAllowedRasterMime,
  isThinkingLevel,
  type DialogKind,
  type PendingAttachment,
  type PiBashResult,
  type PiUiEvent,
  type SubagentCompletionNotice,
  type SubagentNoticeDetails,
  type TrackedDelegationSummary,
} from "../types/pi";

function readFirstString(obj: Record<string, unknown>, ...keys: string[]): string | null {
  for (const key of keys) {
    const v = obj[key];
    if (typeof v === "string") return v;
  }
  return null;
}

function readFirstNonEmpty(obj: Record<string, unknown>, ...keys: string[]): string | null {
  for (const key of keys) {
    const v = obj[key];
    if (typeof v === "string" && v.length > 0) return v;
  }
  return null;
}

function readFirstNumber(obj: Record<string, unknown>, ...keys: string[]): number | null {
  for (const key of keys) {
    const v = obj[key];
    if (typeof v === "number" && Number.isFinite(v)) return v;
  }
  return null;
}

function readFirstBool(obj: Record<string, unknown>, ...keys: string[]): boolean | null {
  for (const key of keys) {
    const v = obj[key];
    if (typeof v === "boolean") return v;
  }
  return null;
}

function readStringArray(obj: Record<string, unknown>, ...keys: string[]): readonly string[] | null {
  for (const key of keys) {
    const v = obj[key];
    if (Array.isArray(v)) return v.filter((item): item is string => typeof item === "string");
  }
  return null;
}

function readToolArgsRecord(raw: Record<string, unknown>): Record<string, unknown> | null {
  for (const key of ["args", "arguments", "input"]) {
    const val = raw[key];
    if (isRecord(val)) return val;
    if (typeof val === "string" && val.trim().startsWith("{")) {
      try {
        const parsed: unknown = JSON.parse(val);
        if (isRecord(parsed)) return parsed;
      } catch {
      }
    }
  }
  return null;
}

function readToolCommandAndArgs(raw: Record<string, unknown>): {
  readonly command?: string | null;
  readonly args_summary?: string | null;
} {
  const args = readToolArgsRecord(raw);
  const command =
    (args ? readFirstString(args, "command", "cmd") : null) ??
    readFirstString(raw, "command", "cmd");
  const argsSummary =
    readFirstString(raw, "args_summary", "argsSummary") ??
    (args
      ? readFirstString(
          args,
          "path",
          "file_path",
          "filePath",
          "pattern",
          "query",
          "mode",
          "task_id",
          "taskId"
        )
      : null);
  return {
    ...(command !== null && command.trim().length > 0 ? { command: command.trim() } : {}),
    ...(argsSummary !== null && argsSummary.trim().length > 0
      ? { args_summary: argsSummary.trim() }
      : {}),
  };
}

function readToolExitCode(raw: Record<string, unknown>): number | null {
  const direct = readFirstNumber(raw, "exit_code", "exitCode");
  if (direct !== null) return direct;
  const details = raw["details"];
  if (isRecord(details)) {
    const fromDetails = readFirstNumber(details, "exit_code", "exitCode");
    if (fromDetails !== null) return fromDetails;
  }
  const result = raw["result"];
  if (isRecord(result)) {
    const fromResult = readFirstNumber(result, "exit_code", "exitCode");
    if (fromResult !== null) return fromResult;
    const resDetails = result["details"];
    if (isRecord(resDetails)) {
      const fromResDetails = readFirstNumber(resDetails, "exit_code", "exitCode");
      if (fromResDetails !== null) return fromResDetails;
    }
  }
  return null;
}

function readToolMeta(raw: Record<string, unknown>): {
  readonly tool_call_id: string | null;
  readonly tool_name: string | null;
} {
  return {
    tool_call_id: readFirstString(raw, "tool_call_id", "toolCallId", "id"),
    tool_name: readFirstString(raw, "tool_name", "toolName", "name"),
  };
}

type ThinkingPhase = "start" | "delta" | "end";

interface ExtractedStreamingDelta {
  readonly delta: string | null;
  readonly thinkingDelta: string | null;
  readonly content: string | null;
  readonly thinkingContent: string | null;
  readonly thinkingPhase: ThinkingPhase | null;
}

const EMPTY_STREAMING_DELTA: ExtractedStreamingDelta = {
  delta: null,
  thinkingDelta: null,
  content: null,
  thinkingContent: null,
  thinkingPhase: null,
};

function readThinkingPhase(obj: Record<string, unknown>): ThinkingPhase | null {
  const raw = readFirstString(obj, "thinking_phase", "thinkingPhase");
  return raw === "start" || raw === "delta" || raw === "end" ? raw : null;
}

function extractDeltaFromNestedEvent(ev: Record<string, unknown> | null): ExtractedStreamingDelta {
  if (!ev) return EMPTY_STREAMING_DELTA;
  const evType = readFirstString(ev, "type");
  if (evType === "thinking_start") {
    return {
      ...EMPTY_STREAMING_DELTA,
      thinkingDelta: readFirstNonEmpty(ev, "delta", "thinking", "reasoning", "reasoning_content"),
      thinkingPhase: "start",
    };
  }
  if (evType === "thinking_end") {
    return {
      ...EMPTY_STREAMING_DELTA,
      thinkingContent: readFirstNonEmpty(ev, "content", "thinking", "reasoning", "reasoning_content", "text"),
      thinkingPhase: "end",
    };
  }
  if (evType === "thinking_delta" || evType === "reasoning_delta") {
    return {
      ...EMPTY_STREAMING_DELTA,
      thinkingDelta: readFirstNonEmpty(ev, "delta", "thinking", "reasoning", "reasoning_content", "text"),
      thinkingPhase: "delta",
    };
  }
  if (evType === "text_delta") {
    return { ...EMPTY_STREAMING_DELTA, delta: readFirstNonEmpty(ev, "delta", "text") };
  }
  if (evType === "text_end") {
    return { ...EMPTY_STREAMING_DELTA, content: readFirstNonEmpty(ev, "content", "text") };
  }
  // Guard: never let non-prose nested event types (e.g. toolcall_delta, input_json_delta) leak into prose.
  if (evType !== null && evType !== "content_block_delta") {
    return EMPTY_STREAMING_DELTA;
  }
  const innerDelta = ev["delta"];
  if (isRecord(innerDelta)) {
    return extractDeltaFromNestedEvent(innerDelta);
  }
  const thinkingDelta = readFirstNonEmpty(ev, "thinking_delta", "thinkingDelta", "thinking", "reasoning", "reasoning_content");
  return {
    ...EMPTY_STREAMING_DELTA,
    delta: readFirstNonEmpty(ev, "delta", "text"),
    thinkingDelta,
    thinkingPhase: thinkingDelta !== null ? "delta" : null,
  };
}

function isDialogKind(raw: string | null): raw is DialogKind {
  return raw === "select" || raw === "confirm" || raw === "input" || raw === "editor";
}

function extractPartialToolOutput(raw: Record<string, unknown>): string | null {
  const direct = readFirstString(raw, "partial_output", "partialOutput", "output", "delta", "text", "result");
  if (direct !== null) return direct;

  const partialResult = raw["partialResult"] ?? raw["partial_result"] ?? raw["result"];
  if (typeof partialResult === "string") return partialResult;
  if (isRecord(partialResult)) {
    const extracted = extractMessageContentParts(partialResult);
    if (extracted.text !== null) return extracted.text;
    const resultText = readFirstString(partialResult, "output", "text");
    if (resultText !== null) return resultText;
  }
  return null;
}

function readMessageId(raw: Record<string, unknown>, directMsg: Record<string, unknown> | null): string | null {
  return (
    readFirstString(raw, "message_id", "messageId") ??
    (directMsg ? readFirstString(directMsg, "id", "messageId", "message_id") : null)
  );
}

function extractMessageContentParts(
  messageObj: Record<string, unknown> | null
): { readonly text: string | null; readonly thinking: string | null } {
  if (!messageObj) return { text: null, thinking: null };
  const fallbackThinking = readFirstString(messageObj, "thinking", "reasoning", "reasoning_content");
  const rawContent = messageObj["content"];
  if (typeof rawContent === "string") {
    return { text: rawContent || null, thinking: fallbackThinking || null };
  }
  if (!Array.isArray(rawContent)) {
    return { text: null, thinking: fallbackThinking || null };
  }
  const textParts: string[] = [];
  const thinkingParts: string[] = [];
  for (const item of rawContent) {
    if (!isRecord(item)) continue;
    const blockType = readFirstString(item, "type");
    if (blockType === "text" || blockType === null) {
      const t = readFirstString(item, "text");
      if (t) textParts.push(t);
    } else if (blockType === "thinking" || blockType === "reasoning" || blockType === "reasoning_content") {
      const th = readFirstString(item, "thinking", "reasoning", "reasoning_content", "text");
      if (th) thinkingParts.push(th);
    }
  }
  const combinedThinking = thinkingParts.length > 0 ? thinkingParts.join("\n") : fallbackThinking;
  return {
    text: textParts.length > 0 ? textParts.join("\n") : null,
    thinking: combinedThinking || null,
  };
}

function parseImageAttachment(raw: Record<string, unknown>, idx: number): PendingAttachment | null {
  const source = isRecord(raw["source"]) ? raw["source"] : null;
  const mime =
    readFirstString(raw, "mime_type", "mimeType", "media_type", "mediaType") ??
    (source ? readFirstString(source, "media_type", "mediaType", "mime_type", "mimeType") : null);
  const data =
    readFirstString(raw, "base64_data", "base64Data", "data") ??
    (source ? readFirstString(source, "data", "base64_data", "base64Data") : null);
  if (!mime || !isAllowedRasterMime(mime) || !data) return null;
  const ext = mime.split("/")[1] || "png";
  const filename = readFirstString(raw, "filename", "name") ?? `image-${idx + 1}.${ext}`;
  const rawSize = raw["size_bytes"] ?? raw["sizeBytes"];
  const size_bytes =
    typeof rawSize === "number" && Number.isFinite(rawSize) && rawSize >= 0
      ? rawSize
      : Math.floor((data.length * 3) / 4);
  return { filename, mime_type: mime, base64_data: data, size_bytes };
}

function collectAttachmentsFromContainer(container: Record<string, unknown> | null): PendingAttachment[] {
  if (!container) return [];
  const out: PendingAttachment[] = [];
  const rawAttachments = container["attachments"];
  if (Array.isArray(rawAttachments)) {
    for (const item of rawAttachments) {
      if (!isRecord(item)) continue;
      const parsed = parseImageAttachment(item, out.length);
      if (parsed) out.push(parsed);
    }
  }
  const rawContent = container["content"];
  if (Array.isArray(rawContent)) {
    for (const item of rawContent) {
      if (!isRecord(item)) continue;
      const blockType = readFirstString(item, "type");
      if (blockType !== "image" && blockType !== "input_image") continue;
      const parsed = parseImageAttachment(item, out.length);
      if (parsed) out.push(parsed);
    }
  }
  return out;
}

function extractMessageAttachments(
  raw: Record<string, unknown>,
  directMsg: Record<string, unknown> | null
): readonly PendingAttachment[] {
  const fromDirect = [
    ...collectAttachmentsFromContainer(raw),
    ...collectAttachmentsFromContainer(directMsg),
  ];
  if (fromDirect.length > 0) return fromDirect;
  const rawParsed = parseRawJsonRecord(raw);
  if (!rawParsed) return [];
  const rawMsg = isRecord(rawParsed["message"]) ? rawParsed["message"] : null;
  return [
    ...collectAttachmentsFromContainer(rawParsed),
    ...collectAttachmentsFromContainer(rawMsg),
  ];
}

export function parseTrackedDelegations(raw: unknown): readonly TrackedDelegationSummary[] {
  if (!Array.isArray(raw)) return [];
  const items: TrackedDelegationSummary[] = [];
  for (const entry of raw) {
    if (!isRecord(entry)) continue;
    const tool_call_id = readFirstString(entry, "tool_call_id", "toolCallId") ?? "";
    const task_id = readFirstString(entry, "task_id", "taskId");
    const repo_path = readFirstString(entry, "repo_path", "repoPath") ?? "";
    if (!task_id || !task_id.trim()) continue;
    items.push({
      tool_call_id: tool_call_id.trim(),
      task_id: task_id.trim(),
      repo_path: repo_path.trim(),
      launch_finished: readFirstBool(entry, "launch_finished", "launchFinished") ?? false,
    });
  }
  return items;
}

export function parseSubagentNoticeDetails(raw: unknown): SubagentNoticeDetails | null {
  if (!isRecord(raw) || !Array.isArray(raw["notices"])) return null;
  const notices: SubagentCompletionNotice[] = [];
  for (const item of raw["notices"]) {
    if (!isRecord(item)) continue;
    const taskId = readFirstString(item, "taskId", "task_id");
    if (!taskId || !taskId.trim()) continue;
    const mode = readFirstString(item, "mode") ?? "audit";
    const elapsedSecs = readFirstNumber(item, "elapsedSecs", "elapsed_secs") ?? 0;
    const lifecycle = readFirstString(item, "lifecycle") ?? undefined;
    const status = readFirstString(item, "status", "lifecycle") ?? "completed";
    const checking = readFirstString(item, "checking") ?? undefined;
    const reason = readFirstString(item, "reason") ?? undefined;
    const failureKind = readFirstString(item, "failureKind", "failure_kind") ?? undefined;
    const evidencePath = readFirstString(item, "evidencePath", "evidence_path") ?? undefined;
    const phase = readFirstString(item, "phase") ?? undefined;
    const summary = readFirstString(item, "summary") ?? "";
    const isError =
      readFirstBool(item, "isError", "is_error") ??
      (status === "failed" || status === "timed_out" || checking === "failed");
    notices.push({
      taskId: taskId.trim(),
      mode,
      elapsedSecs,
      status,
      ...(lifecycle ? { lifecycle } : {}),
      ...(checking ? { checking } : {}),
      ...(reason ? { reason } : {}),
      ...(failureKind ? { failureKind } : {}),
      ...(evidencePath ? { evidencePath } : {}),
      ...(phase ? { phase } : {}),
      summary,
      isError,
    });
  }
  return notices.length > 0 ? { notices } : null;
}

function parseRawJsonRecord(raw: Record<string, unknown>): Record<string, unknown> | null {
  const rawJson = raw["raw_json"];
  if (typeof rawJson !== "string" || !rawJson.trim().startsWith("{")) return null;
  try {
    const parsed: unknown = JSON.parse(rawJson);
    return isRecord(parsed) ? parsed : null;
  } catch {
    return null;
  }
}

export function parsePiUiEventPayload(raw: unknown): PiUiEvent | null {
  if (!isRecord(raw)) return null;
  const type = readFirstString(raw, "type");
  switch (type) {
    case "agent_start":
      return { type: "agent_start" };
    case "turn_start":
      return { type: "turn_start" };
    case "turn_end":
      return { type: "turn_end", summary: readFirstString(raw, "summary") };
    case "agent_settled":
      return { type: "agent_settled", summary: readFirstString(raw, "summary") };
    case "agent_end": {
      const willRetry = readFirstBool(raw, "willRetry", "will_retry");
      return willRetry !== null
        ? { type: "turn_end", summary: readFirstString(raw, "summary") }
        : { type: "agent_settled", summary: readFirstString(raw, "summary") };
    }
    case "message_start": {
      const directMsg = isRecord(raw["message"]) ? raw["message"] : null;
      const customType =
        readFirstString(raw, "custom_type", "customType") ??
        (directMsg ? readFirstString(directMsg, "customType", "custom_type") : null);
      return {
        type,
        message_id: readMessageId(raw, directMsg),
        role: readFirstString(raw, "role") ?? (directMsg ? readFirstString(directMsg, "role") : null),
        ...(customType !== null ? { custom_type: customType } : {}),
      };
    }
    case "message_update":
    case "content_block_delta": {
      const directMsg = isRecord(raw["message"]) ? raw["message"] : null;
      let delta = readFirstNonEmpty(raw, "delta");
      let thinkingDelta = readFirstNonEmpty(raw, "thinking_delta", "thinkingDelta", "reasoning_delta", "reasoningDelta", "reasoning", "reasoning_content");
      let content: string | null = null;
      let thinkingContent = readFirstNonEmpty(raw, "thinking_content", "thinkingContent");
      let thinkingPhase = readThinkingPhase(raw);

      if (!delta && !thinkingDelta && !thinkingContent && !thinkingPhase) {
        const nested = ["delta", "assistantMessageEvent", "assistant_message_event", "content_block_delta"]
          .map((k) => raw[k])
          .find(isRecord) ?? null;
        if (nested) {
          ({ delta, thinkingDelta, content, thinkingContent, thinkingPhase } = extractDeltaFromNestedEvent(nested));
        }
      }
      return {
        type: "message_update",
        message_id: readMessageId(raw, directMsg),
        delta,
        thinking_delta: thinkingDelta,
        ...(content !== null ? { content } : {}),
        ...(thinkingContent !== null ? { thinking_content: thinkingContent } : {}),
        ...(thinkingPhase !== null ? { thinking_phase: thinkingPhase } : {}),
      };
    }
    case "message_end": {
      const directMsg = isRecord(raw["message"]) ? raw["message"] : null;
      const directExtracted = extractMessageContentParts(directMsg);
      let customType =
        readFirstString(raw, "custom_type", "customType") ??
        (directMsg ? readFirstString(directMsg, "customType", "custom_type") : null);
      let details =
        parseSubagentNoticeDetails(raw["details"]) ??
        (directMsg ? parseSubagentNoticeDetails(directMsg["details"]) : null);
      if (customType === null || details === null) {
        const rawParsed = parseRawJsonRecord(raw);
        if (rawParsed) {
          const rawMsg = isRecord(rawParsed["message"]) ? rawParsed["message"] : null;
          if (customType === null) {
            customType =
              readFirstString(rawParsed, "custom_type", "customType") ??
              (rawMsg ? readFirstString(rawMsg, "customType", "custom_type") : null);
          }
          if (details === null) {
            details =
              parseSubagentNoticeDetails(rawParsed["details"]) ??
              (rawMsg ? parseSubagentNoticeDetails(rawMsg["details"]) : null);
          }
        }
      }
      const attachments = extractMessageAttachments(raw, directMsg);
      return {
        type,
        message_id: readMessageId(raw, directMsg),
        stop_reason:
          readFirstString(raw, "stop_reason", "stopReason") ??
          (directMsg ? readFirstString(directMsg, "stopReason", "stop_reason") : null),
        role: readFirstString(raw, "role") ?? (directMsg ? readFirstString(directMsg, "role") : null),
        ...(customType !== null ? { custom_type: customType } : {}),
        ...(details !== null ? { details } : {}),
        ...(attachments.length > 0 ? { attachments } : {}),
        text: readFirstString(raw, "text") ?? directExtracted.text,
        thinking: readFirstString(raw, "thinking") ?? directExtracted.thinking,
        error_message:
          readFirstString(raw, "error_message", "errorMessage") ??
          (directMsg ? readFirstString(directMsg, "errorMessage", "error_message", "error") : null),
      };
    }
    case "delegations_changed":
      return {
        type,
        delegations: parseTrackedDelegations(raw["delegations"]),
      };
    case "tool_execution_start":
      return { type, ...readToolMeta(raw), ...readToolCommandAndArgs(raw) };
    case "tool_execution_update":
      return {
        type,
        ...readToolMeta(raw),
        ...readToolCommandAndArgs(raw),
        partial_output: extractPartialToolOutput(raw),
      };
    case "tool_execution_end": {
      const result = extractPartialToolOutput(raw);
      const exitCode = readToolExitCode(raw);
      return {
        type,
        ...readToolMeta(raw),
        ...readToolCommandAndArgs(raw),
        is_error: readFirstBool(raw, "is_error", "isError") ?? false,
        ...(result !== null ? { result } : {}),
        ...(exitCode !== null ? { exit_code: exitCode } : {}),
      };
    }
    case "queue_update": {
      const steering = readStringArray(raw, "steering");
      const follow_up = readStringArray(raw, "follow_up", "followUp");
      const rawCount = readFirstNumber(raw, "pending_count", "pendingCount", "count");
      const pending_count =
        rawCount !== null
          ? rawCount
          : steering !== null || follow_up !== null
            ? (steering?.length ?? 0) + (follow_up?.length ?? 0)
            : null;
      return {
        type,
        pending_count,
        ...(steering !== null ? { steering } : {}),
        ...(follow_up !== null ? { follow_up } : {}),
      };
    }
    case "auto_retry_start":
      return {
        type,
        attempt: readFirstNumber(raw, "attempt"),
        max_attempts: readFirstNumber(raw, "max_attempts", "maxAttempts"),
        delay_ms: readFirstNumber(raw, "delay_ms", "delayMs"),
        error_message: readFirstString(raw, "error_message", "errorMessage", "error", "reason"),
      };
    case "auto_retry_end":
      return {
        type,
        attempt: readFirstNumber(raw, "attempt"),
        success: readFirstBool(raw, "success"),
        final_error: readFirstString(raw, "final_error", "finalError", "errorMessage", "error_message", "error"),
      };
    case "error":
    case "extension_error": {
      const message = readFirstString(raw, "message", "error", "errorMessage", "error_message", "detail", "reason");
      return { type: "error", message: message && message.trim().length > 0 ? message : "Unknown error" };
    }
    case "process_exited":
      return {
        type,
        exit_code: readFirstNumber(raw, "exit_code", "exitCode"),
        stderr_tail: readFirstString(raw, "stderr_tail", "stderrTail"),
      };
    case "extension_ui_request": {
      const id = readFirstString(raw, "id");
      const kind = readFirstString(raw, "kind");
      if (!id || !isDialogKind(kind)) return null;
      const description = readFirstString(raw, "description");
      const message = readFirstString(raw, "message");
      const placeholder = readFirstString(raw, "placeholder");
      const prefill = readFirstString(raw, "prefill");
      const deadlineMs = readFirstNumber(raw, "deadline_ms", "deadlineMs");
      return {
        type,
        id,
        kind,
        title: readFirstString(raw, "title"),
        ...(description !== null ? { description } : {}),
        ...(message !== null ? { message } : {}),
        ...(placeholder !== null ? { placeholder } : {}),
        ...(prefill !== null ? { prefill } : {}),
        options: readStringArray(raw, "options") ?? [],
        timeout_ms: readFirstNumber(raw, "timeout_ms", "timeoutMs"),
        ...(deadlineMs !== null ? { deadline_ms: deadlineMs } : {}),
      };
    }
    case "extension_ui_closed": {
      const id = readFirstString(raw, "id", "requestId", "request_id", "dialogId", "dialog_id");
      if (!id) return null;
      return { type, id };
    }
    case "extension_snackbar": {
      const id = readFirstString(raw, "id");
      const message = readFirstString(raw, "message");
      if (!id || !message) return null;
      return { type, id, message, tone: readFirstString(raw, "tone") === "error" ? "error" : "info" };
    }
    case "extension_widget": {
      const id = readFirstString(raw, "id");
      const title = readFirstString(raw, "title");
      const body = readFirstString(raw, "body");
      if (!id || !title || !body) return null;
      return { type, id, title, body, dismissed: readFirstBool(raw, "dismissed") ?? false };
    }
    case "compaction_start":
      return { type, reason: readFirstString(raw, "reason") };
    case "compaction_end":
      return {
        type,
        aborted: readFirstBool(raw, "aborted") ?? false,
        will_retry: readFirstBool(raw, "will_retry", "willRetry") ?? false,
        error_message: readFirstString(raw, "error_message", "errorMessage"),
        summary: readFirstString(raw, "result", "summary"),
      };
    case "bash_execution_update": {
      const output = readFirstString(raw, "chunk", "delta", "output", "partial_output", "partialOutput", "stdout", "stderr");
      const fullOutputPath = readFirstString(raw, "full_output_path", "fullOutputPath");
      const truncated = readFirstBool(raw, "truncated");
      return {
        type,
        command: readFirstString(raw, "command"),
        output,
        is_error: readFirstBool(raw, "is_error", "isError") ?? false,
        chunk: output,
        done: readFirstBool(raw, "done") ?? false,
        exit_code: readFirstNumber(raw, "exit_code", "exitCode"),
        ...(truncated !== null ? { truncated } : {}),
        ...(fullOutputPath !== null ? { full_output_path: fullOutputPath } : {}),
      };
    }
    case "session_info_changed":
      return {
        type,
        session_id: readFirstString(raw, "session_id", "sessionId"),
        name: readFirstString(raw, "name", "sessionName", "session_name"),
      };
    case "thinking_level_changed": {
      const rawLevel = readFirstString(raw, "level", "thinkingLevel", "thinking_level");
      return isThinkingLevel(rawLevel) ? { type, level: rawLevel } : null;
    }
    case "extension_ui_effect": {
      const method = readFirstString(raw, "method");
      if (!method) return null;
      const requestId = readFirstString(raw, "requestId", "request_id", "dialogId", "dialog_id", "id");
      return {
        type,
        method,
        ...(requestId !== null ? { requestId } : {}),
        message: readFirstString(raw, "message"),
        notifyType: readFirstString(raw, "notifyType", "notify_type"),
        statusKey: readFirstString(raw, "statusKey", "status_key"),
        statusText: readFirstString(raw, "statusText", "status_text"),
        widgetKey: readFirstString(raw, "widgetKey", "widget_key"),
        widgetLines: readStringArray(raw, "widgetLines", "widget_lines"),
        title: readFirstString(raw, "title"),
        text: readFirstString(raw, "text"),
      };
    }
    default:
      return null;
  }
}

export function parsePiBashResult(raw: unknown): PiBashResult {
  const data = isRecord(raw) ? raw : {};
  return {
    output: readFirstString(data, "output") ?? "",
    exitCode: readFirstNumber(data, "exitCode", "exit_code"),
    cancelled: data.cancelled === true,
    truncated: data.truncated === true,
    fullOutputPath: readFirstString(data, "fullOutputPath", "full_output_path"),
  };
}

export function validateProviderBaseUrl(url: string): string | null {
  const trimmed = url.trim();
  if (!trimmed) return "Base URL is required.";
  if (/\s/.test(trimmed)) return "Base URL must not contain whitespace.";
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== "https:" && parsed.protocol !== "http:") {
      return "Base URL must start with https:// or http://.";
    }
    if (parsed.username || parsed.password) return "Base URL must not embed credentials.";
    if (parsed.search || parsed.hash) return "Base URL must not contain query parameters or fragments.";
    return null;
  } catch {
    return "Base URL is not a valid URL.";
  }
}

export function validateExternalSignInUrl(url: string): string | null {
  const trimmed = url.trim();
  if (!trimmed) return null;
  try {
    return new URL(trimmed).protocol === "https:" ? null : "External sign-in URL must use https://.";
  } catch {
    return "External sign-in URL is not a valid URL.";
  }
}
