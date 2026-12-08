import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ChangeEvent,
  type ClipboardEvent,
  type DragEvent,
  type KeyboardEvent,
} from "react";
import { nextClientId, normalizeModels, normalizeThinkingLevels } from "../state/piStore";
import {
  isAllowedRasterMime,
  isThinkingLevel,
  modelKey,
  type ModelOption,
  type PendingAttachment,
  type PendingQueueItem,
  type PiCommandSource,
  type SlashOrSkillCommand,
  type ThinkingLevel,
} from "../api/tauri";
import {
  displaySlashName,
  filterSlashCommands,
  mergeSlashCommands,
  parseBashPrefix,
  parseBuiltinSlashInvocation,
  sourceBadgeMeta,
  type MergedSlashCommand,
} from "../lib/slashCommands";
import {
  CloseIcon,
  CpuIcon,
  PlusIcon,
  SendIcon,
  SparklesIcon,
  StopIcon,
  TerminalIcon,
} from "./Icons";
import { Md3Select, type Md3SelectOption } from "./Md3Select";
import "./Composer.css";

export interface ComposerProps {
  readonly draft: string;
  readonly attachments: readonly PendingAttachment[];
  readonly models: readonly ModelOption[];
  readonly selectedModel: ModelOption | null;
  readonly thinkingLevels: readonly ThinkingLevel[];
  readonly thinkingLevel: ThinkingLevel;
  readonly commands: readonly SlashOrSkillCommand[];
  readonly isStreaming: boolean;
  readonly pendingQueue?: readonly PendingQueueItem[];
  readonly pendingQueueCount: number;
  readonly bashRunning?: boolean;
  readonly bashOutput?: string;
  readonly editorPrefillText?: string | null;
  readonly editorPrefillAttachments?: readonly PendingAttachment[] | null;
  readonly extensionDialogActive?: boolean;
  readonly variant?: "hero" | "docked";
  readonly onDraftChange: (value: string) => void;
  readonly onConsumeEditorPrefill?: () =>
    | string
    | null
    | {
        readonly text: string | null;
        readonly attachments: readonly PendingAttachment[] | null;
      };
  readonly onRecallUp: () => void;
  readonly onRecallDown: () => void;
  readonly onAddAttachment: (attachment: PendingAttachment) => void;
  readonly onRemoveAttachment: (filename: string) => void;
  readonly onSelectModel: (provider: string, modelId: string) => void;
  readonly onSelectThinkingLevel: (level: ThinkingLevel) => void;
  readonly onSend: () => void;
  readonly onSteer: () => void;
  readonly onFollowUp: () => void;
  readonly onClearQueue: () => void;
  readonly onAbort: () => void;
  readonly onAbortBash?: () => void;
}

const MAX_IMAGE_BYTES = 10 * 1024 * 1024;
const MAX_TEXTAREA_HEIGHT_PX = 200;

function formatThinkingLevel(level: ThinkingLevel): string {
  switch (level) {
    case "off":
      return "Off";
    case "minimal":
      return "Minimal";
    case "low":
      return "Low";
    case "medium":
      return "Medium";
    case "high":
      return "High";
    case "xhigh":
      return "XHigh";
    default: {
      const _exhaustive: never = level;
      return _exhaustive;
    }
  }
}

export interface CompletionItem {
  readonly key: string;
  readonly displayName: string;
  readonly description: string;
  readonly insertText: string;
  readonly source: PiCommandSource;
}

export interface CompletionMatch {
  readonly trigger: "/" | "$";
  readonly triggerStart: number;
  readonly triggerEnd: number;
  readonly items: readonly CompletionItem[];
}

export function resolveCompletions(
  draft: string,
  caretPos: number,
  mergedSlashCommands: readonly MergedSlashCommand[],
  dollarCommands: readonly SlashOrSkillCommand[]
): CompletionMatch | null {
  const clampedCaret = Math.max(0, Math.min(caretPos, draft.length));
  const beforeCaret = draft.slice(0, clampedCaret);
  const tokenMatch = /(^|\s)([/$][^\s]*)$/.exec(beforeCaret);
  if (!tokenMatch) return null;
  const rawToken = tokenMatch[2];
  const trigger = rawToken[0];
  if (trigger !== "/" && trigger !== "$") return null;

  const triggerStart = beforeCaret.length - rawToken.length;
  let triggerEnd = clampedCaret;
  while (triggerEnd < draft.length && !/\s/.test(draft[triggerEnd])) {
    triggerEnd += 1;
  }

  if (trigger === "/") {
    const filtered = filterSlashCommands(mergedSlashCommands, rawToken);
    if (filtered.length === 0) return null;
    if (
      filtered.length === 1 &&
      displaySlashName(filtered[0].name).toLowerCase() === rawToken.toLowerCase() &&
      filtered[0].insertText === displaySlashName(filtered[0].name) &&
      triggerEnd === clampedCaret
    ) {
      return null;
    }
    const items: CompletionItem[] = filtered.map((cmd) => ({
      key: `${cmd.source}:${cmd.normalizedName}`,
      displayName: displaySlashName(cmd.name),
      description: cmd.description,
      insertText: cmd.insertText,
      source: cmd.source,
    }));
    return { trigger: "/", triggerStart, triggerEnd, items };
  }

  const query = rawToken.toLowerCase();
  const matchedDollar = dollarCommands.filter(
    (cmd) =>
      cmd.name.toLowerCase().startsWith(query) ||
      cmd.description.toLowerCase().includes(query.slice(1))
  );
  if (matchedDollar.length === 0) return null;
  if (
    matchedDollar.length === 1 &&
    matchedDollar[0].name.toLowerCase() === query &&
    matchedDollar[0].insertText === matchedDollar[0].name &&
    triggerEnd === clampedCaret
  ) {
    return null;
  }
  const items: CompletionItem[] = matchedDollar.map((cmd) => ({
    key: `dollar:${cmd.name}`,
    displayName: cmd.name,
    description: cmd.description,
    insertText: cmd.insertText,
    source: cmd.source ?? "skill",
  }));
  return { trigger: "$", triggerStart, triggerEnd, items };
}

export function applyCompletionText(
  draft: string,
  completion: Pick<CompletionMatch, "triggerStart" | "triggerEnd">,
  insertText: string
): { readonly nextDraft: string; readonly nextCaret: number } {
  const suffix = draft.slice(completion.triggerEnd);
  const collapseSpace = insertText.endsWith(" ") && suffix.startsWith(" ");
  const insertion = collapseSpace ? insertText.slice(0, -1) : insertText;
  const nextDraft = draft.slice(0, completion.triggerStart) + insertion + suffix;
  const nextCaret = completion.triggerStart + insertion.length + (collapseSpace ? 1 : 0);
  return { nextDraft, nextCaret };
}

function resolveAttachmentFilename(
  file: File,
  mimeType: PendingAttachment["mime_type"],
  index: number
): string {
  const trimmed = file.name.trim();
  if (trimmed.length > 0) {
    return trimmed;
  }
  const ext = mimeType.slice("image/".length);
  const suffix = index > 0 ? `-${index + 1}` : "";
  return `pasted-image-${Date.now()}${suffix}.${ext}`;
}

export function Composer({
  draft,
  attachments,
  models,
  selectedModel,
  thinkingLevels,
  thinkingLevel,
  commands,
  isStreaming,
  pendingQueue = [],
  pendingQueueCount,
  bashRunning = false,
  bashOutput = "",
  editorPrefillText = null,
  editorPrefillAttachments = null,
  extensionDialogActive = false,
  variant = "docked",
  onDraftChange,
  onConsumeEditorPrefill,
  onRecallUp,
  onRecallDown,
  onAddAttachment,
  onRemoveAttachment,
  onSelectModel,
  onSelectThinkingLevel,
  onSend,
  onSteer,
  onFollowUp,
  onClearQueue,
  onAbort,
  onAbortBash,
}: ComposerProps) {
  const containerRef = useRef<HTMLDivElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const completionListRef = useRef<HTMLDivElement | null>(null);
  const activeReadersRef = useRef<Set<FileReader>>(new Set());
  const isMountedRef = useRef(true);
  const lastTextareaWidthRef = useRef<number>(-1);
  const pendingCaretRef = useRef<number | null>(null);

  const [caretPos, setCaretPos] = useState(draft.length);
  const [selectedCompletionIdx, setSelectedCompletionIdx] = useState(0);
  const [completionDismissed, setCompletionDismissed] = useState(false);
  const [attachError, setAttachError] = useState<string | null>(null);
  const [isDragOver, setIsDragOver] = useState(false);

  const mergedSlashCommands = useMemo(
    () => mergeSlashCommands(commands),
    [commands]
  );

  const dollarCommands = useMemo(
    () => commands.filter((cmd) => cmd.trigger === "$" || cmd.name.trim().startsWith("$")),
    [commands]
  );

  const bashPrefix = useMemo(() => parseBashPrefix(draft), [draft]);

  const completion = useMemo(() => {
    if (completionDismissed) return null;
    return resolveCompletions(draft, caretPos, mergedSlashCommands, dollarCommands);
  }, [draft, caretPos, mergedSlashCommands, dollarCommands, completionDismissed]);

  const activeCompletionIdx = completion
    ? Math.min(selectedCompletionIdx, completion.items.length - 1)
    : 0;

  const effectiveModels = useMemo<readonly ModelOption[]>(
    () => normalizeModels(models, selectedModel),
    [models, selectedModel]
  );
  const hasRunnableModel = selectedModel !== null && effectiveModels.length > 0;
  const isLocalCommand =
    bashPrefix !== null || parseBuiltinSlashInvocation(draft.trim()) !== null;
  const canSubmit =
    (draft.trim().length > 0 || attachments.length > 0) &&
    (hasRunnableModel || isLocalCommand);
  const selectedModelKey = selectedModel ? modelKey(selectedModel) : "";

  const modelOptions = useMemo<readonly Md3SelectOption[]>(
    () =>
      effectiveModels.map((m) => ({
        value: modelKey(m),
        label: m.label,
        description: m.provider,
      })),
    [effectiveModels]
  );

  const effectiveThinkingLevels = useMemo<readonly ThinkingLevel[]>(
    () => normalizeThinkingLevels(thinkingLevels, thinkingLevel),
    [thinkingLevels, thinkingLevel]
  );

  const thinkingOptions = useMemo<readonly Md3SelectOption[]>(
    () =>
      effectiveThinkingLevels.map((lvl) => ({
        value: lvl,
        label: formatThinkingLevel(lvl),
      })),
    [effectiveThinkingLevels]
  );

  const syncTextareaHeight = useCallback(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    const nextHeight = Math.min(el.scrollHeight, MAX_TEXTAREA_HEIGHT_PX);
    el.style.height = `${nextHeight}px`;
    el.style.overflowY = el.scrollHeight > MAX_TEXTAREA_HEIGHT_PX ? "auto" : "hidden";
  }, []);

  useEffect(() => {
    const hasPrefillAttachments = Boolean(
      editorPrefillAttachments && editorPrefillAttachments.length > 0
    );
    if (editorPrefillText === null && !hasPrefillAttachments) return;
    const rawConsumed = onConsumeEditorPrefill
      ? onConsumeEditorPrefill()
      : { text: editorPrefillText, attachments: editorPrefillAttachments };
    const consumedText =
      typeof rawConsumed === "string" || rawConsumed === null
        ? rawConsumed
        : rawConsumed.text;
    const consumedAttachments =
      typeof rawConsumed === "string" || rawConsumed === null
        ? editorPrefillAttachments
        : rawConsumed.attachments;
    if (consumedText !== null) {
      pendingCaretRef.current = consumedText.length;
      setCaretPos(consumedText.length);
      setCompletionDismissed(true);
      setSelectedCompletionIdx(0);
      onDraftChange(consumedText);
    }
    if (consumedAttachments && consumedAttachments.length > 0) {
      for (const att of consumedAttachments) {
        onAddAttachment(att);
      }
    }
    textareaRef.current?.focus();
  }, [
    editorPrefillText,
    editorPrefillAttachments,
    onConsumeEditorPrefill,
    onDraftChange,
    onAddAttachment,
  ]);

  useLayoutEffect(() => {
    syncTextareaHeight();
    if (pendingCaretRef.current !== null && textareaRef.current) {
      const pos = Math.min(pendingCaretRef.current, draft.length);
      pendingCaretRef.current = null;
      textareaRef.current.setSelectionRange(pos, pos);
    }
  }, [draft, syncTextareaHeight]);

  useEffect(() => {
    const el = textareaRef.current;
    if (!el || typeof ResizeObserver === "undefined") {
      return;
    }
    const observer = new ResizeObserver((entries) => {
      const entry = entries[0];
      if (!entry) return;
      const width = entry.contentRect.width;
      if (width !== lastTextareaWidthRef.current) {
        lastTextareaWidthRef.current = width;
        syncTextareaHeight();
      }
    });
    observer.observe(el);
    return () => {
      observer.disconnect();
    };
  }, [syncTextareaHeight]);

  useEffect(() => {
    isMountedRef.current = true;
    const readers = activeReadersRef.current;
    return () => {
      isMountedRef.current = false;
      for (const reader of readers) {
        if (reader.readyState === FileReader.LOADING) {
          reader.abort();
        }
      }
      readers.clear();
    };
  }, []);

  useEffect(() => {
    if (!completion || !completionListRef.current) return;
    const selectedEl = completionListRef.current.children[activeCompletionIdx];
    if (selectedEl instanceof HTMLElement) {
      selectedEl.scrollIntoView({ block: "nearest" });
    }
  }, [completion, activeCompletionIdx]);

  useEffect(() => {
    if (!completion) {
      return;
    }
    const handlePointerDown = (event: PointerEvent) => {
      const target = event.target;
      if (
        containerRef.current &&
        target instanceof Node &&
        !containerRef.current.contains(target)
      ) {
        setCompletionDismissed(true);
      }
    };
    document.addEventListener("pointerdown", handlePointerDown);
    return () => {
      document.removeEventListener("pointerdown", handlePointerDown);
    };
  }, [completion]);

  const hasActiveExtensionDialog = useCallback(
    () =>
      extensionDialogActive ||
      (typeof document !== "undefined" &&
        Boolean(document.querySelector(".vo-ext-scrim, [data-extension-dialog='true']"))),
    [extensionDialogActive]
  );

  useEffect(() => {
    const canAbortBash = bashRunning && Boolean(onAbortBash);
    if ((!isStreaming && !canAbortBash) || extensionDialogActive) {
      return;
    }
    const handleWindowKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented) {
        return;
      }
      if (event.isComposing || event.keyCode === 229) {
        return;
      }
      if (completion || hasActiveExtensionDialog()) {
        return;
      }
      if (
        document.querySelector(
          ".md3-scrim, .md3-select-menu, .pi-completion-popover"
        )
      ) {
        return;
      }
      event.preventDefault();
      if (canAbortBash) {
        onAbortBash!();
      } else if (isStreaming) {
        onAbort();
      }
    };
    window.addEventListener("keydown", handleWindowKeyDown);
    return () => {
      window.removeEventListener("keydown", handleWindowKeyDown);
    };
  }, [bashRunning, completion, extensionDialogActive, hasActiveExtensionDialog, isStreaming, onAbort, onAbortBash]);

  const processImageFiles = useCallback(
    (files: readonly File[]) => {
      if (files.length === 0) return;

      let firstError: string | null = null;
      const validFiles: Array<{
        readonly file: File;
        readonly mimeType: PendingAttachment["mime_type"];
        readonly filename: string;
      }> = [];

      files.forEach((file, index) => {
        const rawMime = file.type;
        if (!isAllowedRasterMime(rawMime)) {
          firstError ??= "Only PNG, JPEG, WebP, and GIF images are supported.";
          return;
        }
        if (file.size === 0) {
          firstError ??= `Image "${file.name || "clipboard"}" is empty.`;
          return;
        }
        if (file.size > MAX_IMAGE_BYTES) {
          firstError ??= "Image exceeds the 10 MiB attachment limit.";
          return;
        }
        validFiles.push({
          file,
          mimeType: rawMime,
          filename: resolveAttachmentFilename(file, rawMime, index),
        });
      });

      setAttachError(firstError);

      for (const { file, mimeType, filename } of validFiles) {
        const reader = new FileReader();
        activeReadersRef.current.add(reader);

        reader.onload = () => {
          activeReadersRef.current.delete(reader);
          if (!isMountedRef.current) return;
          const result = typeof reader.result === "string" ? reader.result : "";
          const comma = result.indexOf(",");
          const base64 = (comma >= 0 ? result.slice(comma + 1) : result).trim();
          if (!base64) {
            setAttachError(`Failed to read image "${filename}".`);
            return;
          }
          onAddAttachment({
            id: nextClientId("att"),
            filename,
            mime_type: mimeType,
            base64_data: base64,
            size_bytes: file.size,
          });
        };

        reader.onerror = () => {
          activeReadersRef.current.delete(reader);
          if (!isMountedRef.current) return;
          setAttachError(`Failed to read image "${filename}".`);
        };

        reader.onabort = () => {
          activeReadersRef.current.delete(reader);
        };

        reader.readAsDataURL(file);
      }
    },
    [onAddAttachment]
  );

  function applyCompletion(cmd: CompletionItem) {
    if (!completion) return;
    const { nextDraft, nextCaret } = applyCompletionText(draft, completion, cmd.insertText);
    pendingCaretRef.current = nextCaret;
    setCaretPos(nextCaret);
    setCompletionDismissed(true);
    setSelectedCompletionIdx(0);
    onDraftChange(nextDraft);
    textareaRef.current?.focus();
  }

  function handleKeyDown(e: KeyboardEvent<HTMLTextAreaElement>) {
    if (e.nativeEvent.isComposing || e.keyCode === 229) {
      return;
    }
    if ((e.key === "Escape" || e.key === "Enter") && hasActiveExtensionDialog()) {
      return;
    }

    if (completion) {
      if (e.key === "ArrowDown") {
        e.preventDefault();
        setSelectedCompletionIdx((prev) => (prev + 1) % completion.items.length);
        return;
      }
      if (e.key === "ArrowUp") {
        e.preventDefault();
        setSelectedCompletionIdx(
          (prev) => (prev - 1 + completion.items.length) % completion.items.length
        );
        return;
      }
      if ((e.key === "Tab" && !e.shiftKey) || (e.key === "Enter" && !e.shiftKey)) {
        e.preventDefault();
        if (!e.repeat) {
          applyCompletion(completion.items[activeCompletionIdx]);
        }
        return;
      }
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        setCompletionDismissed(true);
        return;
      }
    } else if (e.key === "Escape" && (isStreaming || (bashRunning && onAbortBash))) {
      if (
        typeof document !== "undefined" &&
        document.querySelector(".md3-scrim, .md3-select-menu, .pi-completion-popover")
      ) {
        return;
      }
      e.preventDefault();
      e.stopPropagation();
      if (bashRunning && onAbortBash) {
        onAbortBash();
      } else if (isStreaming) {
        onAbort();
      }
      return;
    }

    const el = e.currentTarget;
    const atStart = el.selectionStart === 0 && el.selectionEnd === 0;
    const atEnd =
      el.selectionStart === draft.length && el.selectionEnd === draft.length;

    if (e.key === "ArrowUp" && atStart && !draft.includes("\n")) {
      e.preventDefault();
      onRecallUp();
      return;
    }
    if (e.key === "ArrowDown" && atEnd && !draft.includes("\n")) {
      e.preventDefault();
      onRecallDown();
      return;
    }

    if (e.key === "Enter" && !e.shiftKey) {
      e.preventDefault();
      if (e.repeat) {
        return;
      }
      if (isStreaming) {
        if (canSubmit) {
          if (e.ctrlKey || e.metaKey) {
            onSteer();
          } else {
            onFollowUp();
          }
        }
      } else if (canSubmit) {
        onSend();
      }
    }
  }

  function handleFileChange(e: ChangeEvent<HTMLInputElement>) {
    const files = e.target.files ? Array.from(e.target.files) : [];
    e.target.value = "";
    processImageFiles(files);
  }

  function handlePaste(e: ClipboardEvent<HTMLTextAreaElement>) {
    const items = e.clipboardData?.items;
    if (!items || items.length === 0) return;

    const imageFiles: File[] = [];
    for (let i = 0; i < items.length; i += 1) {
      const item = items[i];
      if (item && item.kind === "file" && item.type.startsWith("image/")) {
        const file = item.getAsFile();
        if (file) {
          imageFiles.push(file);
        }
      }
    }

    if (imageFiles.length > 0) {
      e.preventDefault();
      processImageFiles(imageFiles);
    }
  }

  function handleDragOver(e: DragEvent<HTMLDivElement>) {
    if (!Array.from(e.dataTransfer.types).includes("Files")) {
      return;
    }
    e.preventDefault();
    e.dataTransfer.dropEffect = "copy";
    if (!isDragOver) {
      setIsDragOver(true);
    }
  }

  function handleDragLeave(e: DragEvent<HTMLDivElement>) {
    const related = e.relatedTarget;
    if (related instanceof Node && e.currentTarget.contains(related)) {
      return;
    }
    setIsDragOver(false);
  }

  function handleDrop(e: DragEvent<HTMLDivElement>) {
    if (!Array.from(e.dataTransfer.types).includes("Files")) {
      return;
    }
    e.preventDefault();
    setIsDragOver(false);
    const files = Array.from(e.dataTransfer.files);
    if (files.length > 0) {
      processImageFiles(files);
    }
  }

  return (
    <div
      className={
        variant === "hero"
          ? "pi-composer-shell pi-composer-shell--hero"
          : "pi-composer-shell"
      }
    >
      <div
        ref={containerRef}
        className={`pi-composer-container${isDragOver ? " is-drag-over" : ""}`}
        onDragOver={handleDragOver}
        onDragLeave={handleDragLeave}
        onDrop={handleDrop}
      >
        {completion && (
          <div
            className="pi-completion-popover"
            role="listbox"
            aria-label="Command completions"
          >
            <div className="pi-completion-header">
              <span>{completion.trigger === "/" ? "Commands & skills" : "Workspace skills"}</span>
              <span>Tab or Enter to insert · Esc to dismiss</span>
            </div>
            <div ref={completionListRef} className="pi-completion-list">
              {completion.items.map((item, idx) => {
                const badge = sourceBadgeMeta(item.source, "pi-completion-badge");
                return (
                  <button
                    key={item.key}
                    type="button"
                    role="option"
                    aria-selected={idx === activeCompletionIdx}
                    className={`pi-completion-item${idx === activeCompletionIdx ? " selected" : ""}`}
                    onMouseEnter={() => setSelectedCompletionIdx(idx)}
                    onMouseDown={(e) => {
                      e.preventDefault();
                      applyCompletion(item);
                    }}
                  >
                    <span className="pi-completion-left">
                      <span className="pi-completion-name">{item.displayName}</span>
                      <span className={`pi-completion-badge ${badge.className}`}>
                        {badge.label}
                      </span>
                    </span>
                    <span className="pi-completion-desc">{item.description}</span>
                  </button>
                );
              })}
            </div>
          </div>
        )}

        {(bashPrefix !== null || bashRunning) && (
          <div
            className={`pi-composer-bash-bar${
              bashPrefix?.excludeFromContext ? " pi-composer-bash-bar--excluded" : ""
            }`}
            role="status"
          >
            <span className="pi-composer-bash-info">
              <TerminalIcon size={13} />
              {bashRunning ? (
                <span>Running shell command...</span>
              ) : bashPrefix?.excludeFromContext ? (
                <span>Shell command (excluded from context)</span>
              ) : (
                <span>Shell command (added to context)</span>
              )}
            </span>
            {bashRunning && onAbortBash && (
              <button
                type="button"
                className="pi-composer-bash-stop-btn"
                onClick={onAbortBash}
              >
                <StopIcon size={11} />
                <span>Stop bash</span>
              </button>
            )}
          </div>
        )}

        {bashRunning && bashOutput.trim().length > 0 && (
          <pre className="pi-composer-bash-live" aria-live="polite">
            {bashOutput}
          </pre>
        )}

        {(pendingQueue.length > 0 || pendingQueueCount > 0) && (
          <div className="pi-composer-queue-dock" role="status" aria-label="Queued messages">
            <div className="pi-composer-queue-header">
              <span className="pi-composer-queue-title">
                {Math.max(pendingQueue.length, pendingQueueCount)}{" "}
                {Math.max(pendingQueue.length, pendingQueueCount) === 1 ? "queued message" : "queued messages"}
              </span>
              <button
                type="button"
                className="pi-composer-queue-clear"
                onClick={onClearQueue}
              >
                Clear Queue
              </button>
            </div>
            {pendingQueue.length > 0 && (
              <div className="pi-composer-queue-list">
                {pendingQueue.map((item) => {
                  const preview =
                    item.text.trim() ||
                    (item.attachments && item.attachments.length > 0
                      ? item.attachments.map((a) => a.filename).join(", ")
                      : "(attachment)");
                  return (
                    <div key={item.id} className="pi-composer-queue-item">
                      <span
                        className={`pi-queue-kind-badge ${
                          item.kind === "steer"
                            ? "pi-queue-kind-badge--steer"
                            : "pi-queue-kind-badge--follow-up"
                        }`}
                      >
                        {item.kind === "steer" ? "Steer" : "Follow-up"}
                      </span>
                      <span className="pi-composer-queue-preview" title={preview}>
                        {preview}
                      </span>
                    </div>
                  );
                })}
              </div>
            )}
          </div>
        )}

        {attachments.length > 0 && (
          <div className="pi-composer-attachments">
            {attachments.map((att, idx) => {
              const attKey = att.id ?? `${att.filename}-${idx}`;
              const removeTarget = att.id ?? att.filename;
              return (
                <span key={attKey} className="pi-attachment-chip">
                  <img
                    src={`data:${att.mime_type};base64,${att.base64_data}`}
                    alt={att.filename}
                  />
                  <span className="pi-attachment-name">{att.filename}</span>
                  <button
                    type="button"
                    className="pi-attachment-remove"
                    aria-label={`Remove ${att.filename}`}
                    onClick={() => onRemoveAttachment(removeTarget)}
                  >
                    <CloseIcon size={12} />
                  </button>
                </span>
              );
            })}
          </div>
        )}

        {attachError && (
          <div className="md3-error-banner pi-composer-error" role="alert">
            <span className="pi-composer-error-text">{attachError}</span>
            <button
              type="button"
              className="pi-composer-error-dismiss"
              aria-label="Dismiss attachment error"
              title="Dismiss"
              onClick={() => setAttachError(null)}
            >
              <CloseIcon size={12} />
            </button>
          </div>
        )}

        <div className="pi-composer-input-slot">
          <textarea
            ref={textareaRef}
            className="pi-composer-textarea"
            aria-label="Ask Verity"
            placeholder={
              isStreaming
                ? "Follow-up (Enter) or steer (Ctrl+Enter)..."
                : "Ask Verity, type / for commands, or ! for shell"
            }
            value={draft}
            rows={1}
            onChange={(e) => {
              setCaretPos(e.target.selectionStart ?? e.target.value.length);
              setCompletionDismissed(false);
              setSelectedCompletionIdx(0);
              onDraftChange(e.target.value);
            }}
            onSelect={(e) => {
              setCaretPos(e.currentTarget.selectionStart ?? e.currentTarget.value.length);
            }}
            onClick={(e) => {
              setCaretPos(e.currentTarget.selectionStart ?? e.currentTarget.value.length);
            }}
            onKeyUp={(e) => {
              setCaretPos(e.currentTarget.selectionStart ?? e.currentTarget.value.length);
            }}
            onPaste={handlePaste}
            onKeyDown={handleKeyDown}
          />
        </div>

        <div className="pi-composer-toolbar">
          <div className="pi-composer-toolbar-left">
            <input
              ref={fileInputRef}
              type="file"
              multiple
              accept="image/png,image/jpeg,image/webp,image/gif"
              style={{ display: "none" }}
              onChange={handleFileChange}
            />
            <button
              type="button"
              className="pi-composer-attach-btn"
              title="Attach image"
              aria-label="Attach image"
              onClick={() => fileInputRef.current?.click()}
            >
              <PlusIcon size={18} />
            </button>

            <Md3Select
              className="pi-composer-model-select"
              variant="pill"
              placement="top"
              align="start"
              ariaLabel="Select model"
              placeholder={selectedModel ? selectedModel.label : "No model configured"}
              leadingIcon={<CpuIcon size={14} />}
              value={selectedModelKey}
              options={modelOptions}
              disabled={isStreaming || effectiveModels.length === 0}
              onChange={(nextValue) => {
                const matched = effectiveModels.find(
                  (m) => modelKey(m) === nextValue
                );
                if (matched) {
                  onSelectModel(matched.provider, matched.modelId);
                  return;
                }
                const sepIdx = nextValue.indexOf("::");
                if (sepIdx > 0 && sepIdx + 2 < nextValue.length) {
                  onSelectModel(
                    nextValue.slice(0, sepIdx),
                    nextValue.slice(sepIdx + 2)
                  );
                }
              }}
            />

            <Md3Select
              className="pi-composer-thinking-select"
              variant="pill"
              placement="top"
              align="start"
              ariaLabel="Thinking level"
              leadingIcon={<SparklesIcon size={14} />}
              value={thinkingLevel}
              options={thinkingOptions}
              disabled={isStreaming}
              onChange={(nextValue) => {
                if (isThinkingLevel(nextValue)) {
                  onSelectThinkingLevel(nextValue);
                }
              }}
            />
          </div>

          <div className="pi-composer-toolbar-right">
            {isStreaming ? (
              <>
                <button
                  type="button"
                  className="pi-composer-stream-pill"
                  disabled={!canSubmit}
                  title="Steer current turn (Ctrl+Enter)"
                  aria-label="Steer current turn (Ctrl+Enter)"
                  onClick={onSteer}
                >
                  <span>Steer</span>
                  <kbd className="pi-composer-kbd">Ctrl+↵</kbd>
                </button>
                <button
                  type="button"
                  className="pi-composer-stream-pill"
                  disabled={!canSubmit}
                  title="Queue follow-up (Enter)"
                  aria-label="Queue follow-up (Enter)"
                  onClick={onFollowUp}
                >
                  <span>Follow-up</span>
                  <kbd className="pi-composer-kbd">↵</kbd>
                </button>
                <button
                  type="button"
                  className="pi-composer-stop-circle"
                  title="Stop (Esc)"
                  aria-label="Stop generation (Esc)"
                  onClick={onAbort}
                >
                  <StopIcon size={14} />
                </button>
              </>
            ) : (
              <button
                type="button"
                className="pi-composer-send-circle"
                disabled={!canSubmit}
                title={
                  hasRunnableModel || isLocalCommand
                    ? "Send message"
                    : "Configure a provider and model in Provider Settings first"
                }
                aria-label="Send message"
                onClick={onSend}
              >
                <SendIcon size={15} />
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
