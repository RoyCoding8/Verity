import {
  createContext,
  memo,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
  type MouseEvent,
  type ReactNode,
} from "react";
import {
  isAllowedRasterMime,
  tauriApi,
  type PiChatMessage,
  type PiToolCallState,
  type PiTurnStep,
  type SubagentCompletionNotice,
  type ThinkingDisplayMode,
} from "../api/tauri";
import { summarizeActivitySteps, type ActivitySummary } from "../lib/activitySummary";
import { parseStructuredSegments, type VerityHandoffPayload } from "../lib/formatStructured";
import {
  extractThinkingPreview,
  isAllowedExternalUrl,
  parseMarkdownSegments,
  stripMarkdownToPlainText,
} from "../lib/markdown";
import { useVisibleElapsedSeconds } from "../hooks/useVisibleTimer";
import { tokenizeCode } from "../lib/syntaxHighlight";
import { isThinkingExpanded, type RetryBannerState } from "../state/piStore";
import { formatDurationSecs, type SubagentStatus, type SubagentTaskItem } from "../types/verity";
import {
  AlertIcon,
  CheckIcon,
  ChevronDownIcon,
  ChevronRightIcon,
  CopyIcon,
  CpuIcon,
  ExternalLinkIcon,
  GitBranchIcon,
  InfoIcon,
  RevertArrowIcon,
  ShieldCheckIcon,
  TerminalIcon,
  VerityLogoMark,
} from "./Icons";
import "./ChatTranscript.css";

type ExternalLinkError = (message: string, tone: "error") => void;

const WorkspacePathContext = createContext<string | null>(null);

export interface ChatTranscriptProps {
  readonly sessionId?: string;
  readonly workspacePath?: string | null;
  readonly messages: readonly PiChatMessage[];
  readonly isStreaming: boolean;
  readonly liveTools: readonly PiToolCallState[];
  readonly activeTurnStartedAtMs?: number | null;
  readonly retryBanner: RetryBannerState | null;
  readonly isCompacting?: boolean;
  readonly bashRunning?: boolean;
  readonly bashOutput?: string;
  readonly canRedoRevert?: boolean;
  readonly lastRevertedFiles?: readonly string[];
  readonly onAbortRetry: () => void;
  readonly onExternalLinkError: ExternalLinkError;
  readonly onRevertTurn?: (
    entryId: string,
    revertCode: boolean,
    fallbackPromptText?: string,
    userTurnIndex?: number
  ) => void;
  readonly onRedoRevert?: () => void;
  readonly thinkingDisplayMode?: ThinkingDisplayMode;
  readonly thinkingExpandedOverrides?: Readonly<Record<string, boolean>>;
  readonly onToggleThinkingExpanded?: (messageId: string) => void;
  readonly subagents?: readonly SubagentTaskItem[];
  readonly onOpenSubagentTab?: (task: SubagentTaskItem) => void;
}

export function BrainIcon({ size = 14, className }: { readonly size?: number; readonly className?: string }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={1.7}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      className={className}
    >
      <path d="M9.5 2A2.5 2.5 0 0 1 12 4.5v15a2.5 2.5 0 0 1-4.96.44 2.5 2.5 0 0 1-2.96-3.08 3 3 0 0 1-.34-5.58 2.5 2.5 0 0 1 1.32-4.24 2.5 2.5 0 0 1 4.44-1.54Z" />
      <path d="M14.5 2A2.5 2.5 0 0 0 12 4.5v15a2.5 2.5 0 0 0 4.96.44 2.5 2.5 0 0 0 2.96-3.08 3 3 0 0 0 .34-5.58 2.5 2.5 0 0 0-1.32-4.24 2.5 2.5 0 0 0-4.44-1.54Z" />
    </svg>
  );
}

export async function handleExternalLinkClick(
  event: MouseEvent<HTMLAnchorElement>,
  url: string,
  onError: ExternalLinkError
): Promise<void> {
  event.preventDefault();
  if (!isAllowedExternalUrl(url)) {
    return;
  }
  try {
    await tauriApi.openExternalUrl(url);
  } catch (error) {
    onError(error instanceof Error ? error.message : String(error), "error");
  }
}

export async function handleLocalPathClick(
  event: MouseEvent<HTMLAnchorElement>,
  rawPath: string,
  workspacePath: string | null,
  onError: ExternalLinkError
): Promise<void> {
  event.preventDefault();
  const trimmed = rawPath.trim();
  if (!trimmed) {
    return;
  }
  try {
    await tauriApi.openLocalPath(trimmed, workspacePath);
  } catch (error) {
    onError(error instanceof Error ? error.message : String(error), "error");
  }
}

const HIGHLIGHT_CHAR_LIMIT = 1000;

type CopyState = "idle" | "copied" | "failed";

const CodeBlock = memo(function CodeBlock({
  lang,
  code,
}: {
  readonly lang: string;
  readonly code: string;
}) {
  const [copyState, setCopyState] = useState<CopyState>("idle");
  const timerRef = useRef<number | null>(null);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null && typeof window !== "undefined") {
        window.clearTimeout(timerRef.current);
      }
    };
  }, []);

  async function handleCopy(): Promise<void> {
    let succeeded = false;
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      try {
        await navigator.clipboard.writeText(code);
        succeeded = true;
      } catch {
        succeeded = false;
      }
    }

    setCopyState(succeeded ? "copied" : "failed");
    if (typeof window !== "undefined") {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
      }
      timerRef.current = window.setTimeout(() => {
        setCopyState("idle");
        timerRef.current = null;
      }, 1800);
    }
  }

  const tokens = useMemo(
    () => (code.length > HIGHLIGHT_CHAR_LIMIT ? null : tokenizeCode(code, lang)),
    [code, lang]
  );

  return (
    <div className="pi-code-wrap">
      <div className="pi-code-header">
        <span className="pi-code-lang">{lang || "text"}</span>
        <button
          type="button"
          className={`pi-code-copy-btn${
            copyState === "copied" ? " copied" : copyState === "failed" ? " failed" : ""
          }`}
          onClick={() => void handleCopy()}
          aria-label={
            copyState === "copied"
              ? "Copied code"
              : copyState === "failed"
                ? "Copy failed"
                : "Copy code"
          }
        >
          {copyState === "copied" ? (
            <CheckIcon size={13} />
          ) : copyState === "failed" ? (
            <AlertIcon size={13} />
          ) : (
            <CopyIcon size={13} />
          )}
          <span>
            {copyState === "copied"
              ? "Copied"
              : copyState === "failed"
                ? "Copy failed"
                : "Copy"}
          </span>
        </button>
      </div>
      <pre className="pi-code-block">
        <code>
          {tokens === null
            ? code
            : tokens.map((tok, idx) =>
                tok.kind === "plain" ? (
                  tok.text
                ) : (
                  <span key={idx} className={`pi-tok-${tok.kind}`}>
                    {tok.text}
                  </span>
                )
              )}
        </code>
      </pre>
    </div>
  );
});

const MarkdownView = memo(function MarkdownView({
  content,
  streaming,
  variant = "default",
  workspacePath: explicitWorkspacePath,
  onExternalLinkError,
}: {
  readonly content: string;
  readonly streaming?: boolean;
  readonly variant?: "default" | "compact";
  readonly workspacePath?: string | null;
  readonly onExternalLinkError: ExternalLinkError;
}) {
  const contextWorkspacePath = useContext(WorkspacePathContext);
  const workspacePath =
    explicitWorkspacePath !== undefined ? explicitWorkspacePath : contextWorkspacePath;
  const segments = useMemo(() => parseMarkdownSegments(content), [content]);

  function handleContainerClick(event: MouseEvent<HTMLDivElement>): void {
    const target = event.target as HTMLElement | null;
    const anchor = target?.closest?.("a[href]") as HTMLAnchorElement | null;
    if (!anchor) return;
    const linkKind = anchor.getAttribute("data-verity-link");
    if (linkKind === "local") {
      const rawPath = anchor.getAttribute("data-verity-path");
      if (!rawPath) return;
      void handleLocalPathClick(
        event as unknown as MouseEvent<HTMLAnchorElement>,
        rawPath,
        workspacePath,
        onExternalLinkError
      );
      return;
    }
    const href = anchor.getAttribute("href");
    if (!href) return;
    void handleExternalLinkClick(
      event as unknown as MouseEvent<HTMLAnchorElement>,
      href,
      onExternalLinkError
    );
  }

  return (
    <div
      className={variant === "compact" ? "pi-md pi-md--compact" : "pi-md"}
      onClick={handleContainerClick}
    >
      {segments.map((seg, index) =>
        seg.kind === "code" ? (
          <CodeBlock key={`code-${index}`} lang={seg.lang} code={seg.code} />
        ) : (
          <div
            key={`html-${index}`}
            className="pi-md-html"
            dangerouslySetInnerHTML={{ __html: seg.html }}
          />
        )
      )}
      {streaming && <span className="pi-streaming-caret" aria-label="Streaming" />}
    </div>
  );
});

const CollapsibleJsonBlock = memo(function CollapsibleJsonBlock({
  formatted,
  summary,
  defaultOpen = false,
}: {
  readonly formatted: string;
  readonly summary: string;
  readonly defaultOpen?: boolean;
}) {
  const [open, setOpen] = useState(defaultOpen);
  const tokens = useMemo(() => (open ? tokenizeCode(formatted, "json") : []), [open, formatted]);

  return (
    <div className="pi-json-block">
      <button
        type="button"
        className="pi-json-toggle"
        aria-expanded={open}
        onClick={() => setOpen((prev) => !prev)}
      >
        <span className="pi-json-badge">JSON</span>
        <span className="pi-json-summary">{summary}</span>
        <span className={`pi-row-chevron${open ? " expanded" : ""}`}>
          <ChevronRightIcon size={13} />
        </span>
      </button>
      {open && (
        <pre className="pi-json-pre">
          <code>
            {tokens.map((tok, idx) =>
              tok.kind === "plain" ? (
                tok.text
              ) : (
                <span key={idx} className={`pi-tok-${tok.kind}`}>
                  {tok.text}
                </span>
              )
            )}
          </code>
        </pre>
      )}
    </div>
  );
});

function VerityHandoffView({
  handoff,
  onExternalLinkError,
}: {
  readonly handoff: VerityHandoffPayload;
  readonly onExternalLinkError: ExternalLinkError;
}) {
  const [showRaw, setShowRaw] = useState(false);
  const formattedRaw = useMemo(() => {
    try {
      return JSON.stringify(JSON.parse(handoff.rawJson), null, 2);
    } catch {
      return handoff.rawJson;
    }
  }, [handoff.rawJson]);

  return (
    <div className="pi-handoff-block">
      {handoff.summary && (
        <MarkdownView
          content={handoff.summary}
          onExternalLinkError={onExternalLinkError}
        />
      )}
      <div className="pi-handoff-meta">
        <span
          className="pi-handoff-commit"
          title={`Candidate commit ${handoff.candidateCommit}`}
        >
          <GitBranchIcon size={11} />
          <span>{handoff.shortCommit}</span>
        </span>
        <button
          type="button"
          className="pi-handoff-raw-btn"
          aria-expanded={showRaw}
          onClick={() => setShowRaw((prev) => !prev)}
        >
          {showRaw ? "Hide JSON" : "View JSON"}
        </button>
      </div>
      {showRaw && (
        <CollapsibleJsonBlock formatted={formattedRaw} summary="handoff payload" defaultOpen />
      )}
    </div>
  );
}

const NOOP_LINK_ERROR: ExternalLinkError = () => {};

export const StructuredContent = memo(function StructuredContent({
  content,
  streaming,
  mode = "markdown",
  workspacePath,
  onExternalLinkError = NOOP_LINK_ERROR,
}: {
  readonly content: string;
  readonly streaming?: boolean;
  readonly mode?: "markdown" | "plain";
  readonly workspacePath?: string | null;
  readonly onExternalLinkError?: ExternalLinkError;
}) {
  const segments = useMemo(() => parseStructuredSegments(content), [content]);

  const body =
    segments.length === 1 && segments[0].kind === "text" ? (
      mode === "markdown" ? (
        <MarkdownView
          content={segments[0].text}
          streaming={streaming}
          onExternalLinkError={onExternalLinkError}
        />
      ) : (
        <pre className="pi-tool-output-pre">{segments[0].text}</pre>
      )
    ) : (
      <div className="pi-structured-content">
        {segments.map((seg, idx) => {
          const isLast = idx === segments.length - 1;
          switch (seg.kind) {
            case "handoff":
              return (
                <VerityHandoffView
                  key={`h-${idx}`}
                  handoff={seg.handoff}
                  onExternalLinkError={onExternalLinkError}
                />
              );
            case "json":
              return (
                <CollapsibleJsonBlock
                  key={`j-${idx}`}
                  formatted={seg.formatted}
                  summary={seg.summary}
                />
              );
            case "text":
              return mode === "markdown" ? (
                <MarkdownView
                  key={`t-${idx}`}
                  content={seg.text}
                  streaming={Boolean(streaming && isLast)}
                  onExternalLinkError={onExternalLinkError}
                />
              ) : (
                <pre key={`t-${idx}`} className="pi-tool-output-pre">
                  {seg.text}
                </pre>
              );
            default: {
              const _exhaustive: never = seg;
              return _exhaustive;
            }
          }
        })}
      </div>
    );

  if (workspacePath !== undefined) {
    return (
      <WorkspacePathContext.Provider value={workspacePath}>
        {body}
      </WorkspacePathContext.Provider>
    );
  }
  return body;
});

const ANSI_ESC_RE = /(?:\u001b\[[0-9;?]*[ -/]*[@-~]|\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\))/g;
const TERMINAL_FOLD_THRESHOLD = 16;
const TERMINAL_HEAD_LINES = 8;
const TERMINAL_TAIL_LINES = 8;

export function sanitizeTerminalOutput(raw: string): string {
  const stripped = raw.replace(ANSI_ESC_RE, "");
  return stripped
    .replace(/\r\n/g, "\n")
    .split("\n")
    .map((line) => {
      if (!line.includes("\r")) return line;
      const parts = line.split("\r");
      for (let i = parts.length - 1; i >= 0; i -= 1) {
        if (parts[i].length > 0) return parts[i];
      }
      return "";
    })
    .join("\n");
}

function formatToolRowHeader(tool: PiToolCallState): {
  readonly prompt: string;
  readonly label: string;
} {
  const cmd = tool.command?.replace(/\s+/g, " ").trim();
  if (cmd) {
    return { prompt: "$", label: cmd };
  }
  const argSummary = tool.argsSummary?.replace(/\s+/g, " ").trim();
  if (argSummary) {
    return { prompt: ">_", label: `${tool.name}  ${argSummary}` };
  }
  const fallback = tool.detail?.replace(/\s+/g, " ").trim();
  const isShell = tool.name === "bash" || tool.name === "shell" || tool.name === "run_command";
  if (isShell && fallback) {
    return { prompt: "$", label: fallback };
  }
  return { prompt: ">_", label: fallback ? `${tool.name}  ${fallback}` : tool.name };
}

function FoldedTerminalOutput({
  text,
  streaming = false,
  onExternalLinkError,
}: {
  readonly text: string;
  readonly streaming?: boolean;
  readonly onExternalLinkError: ExternalLinkError;
}) {
  const [showAll, setShowAll] = useState(false);
  const cleaned = useMemo(() => sanitizeTerminalOutput(text), [text]);
  const lines = useMemo(() => cleaned.split("\n"), [cleaned]);
  const isFoldable = lines.length > TERMINAL_FOLD_THRESHOLD;

  if (!isFoldable || showAll) {
    return (
      <div className="pi-terminal-output-wrap">
        {streaming ? (
          <pre className="pi-tool-output-pre pi-tool-output-pre--streaming">{cleaned}</pre>
        ) : (
          <StructuredContent
            content={cleaned}
            mode="plain"
            onExternalLinkError={onExternalLinkError}
          />
        )}
        {isFoldable && (
          <button
            type="button"
            className="pi-terminal-fold-btn"
            onClick={() => setShowAll(false)}
          >
            Collapse output ({lines.length} lines)
          </button>
        )}
      </div>
    );
  }

  const head = lines.slice(0, TERMINAL_HEAD_LINES).join("\n");
  const tail = lines.slice(-TERMINAL_TAIL_LINES).join("\n");
  const omitted = lines.length - TERMINAL_HEAD_LINES - TERMINAL_TAIL_LINES;

  return (
    <div className="pi-terminal-output-wrap">
      <pre className={streaming ? "pi-tool-output-pre pi-tool-output-pre--streaming" : "pi-tool-output-pre"}>
        {head}
      </pre>
      <button
        type="button"
        className="pi-terminal-fold-btn"
        onClick={() => setShowAll(true)}
      >
        Show {omitted} hidden {omitted === 1 ? "line" : "lines"} ({lines.length} total)
      </button>
      <pre className={streaming ? "pi-tool-output-pre pi-tool-output-pre--streaming" : "pi-tool-output-pre"}>
        {tail}
      </pre>
    </div>
  );
}

export function ToolCallRow({
  tool,
  onExternalLinkError = NOOP_LINK_ERROR,
}: {
  readonly tool: PiToolCallState;
  readonly onExternalLinkError?: ExternalLinkError;
}) {
  const [expanded, setExpanded] = useState(false);
  const outputText =
    tool.partialOutput && tool.partialOutput.trim().length > 0
      ? tool.partialOutput
      : !tool.command && !tool.argsSummary && tool.detail && tool.detail.trim().length > 0
        ? tool.detail
        : undefined;
  const header = formatToolRowHeader(tool);
  const showDot = tool.status === "running" || tool.status === "error";
  const showExitCodePill =
    tool.status === "error" &&
    typeof tool.exitCode === "number" &&
    Number.isFinite(tool.exitCode) &&
    tool.exitCode !== 0;
  const showLivePartial =
    !expanded &&
    tool.status === "running" &&
    Boolean(tool.partialOutput && tool.partialOutput.trim().length > 0);

  return (
    <div className={`pi-tool-row${expanded ? " pi-tool-row--expanded" : ""}`}>
      <button
        type="button"
        className="pi-tool-row-btn"
        aria-expanded={expanded}
        onClick={() => setExpanded((prev) => !prev)}
      >
        <span className="pi-tool-prompt" aria-hidden="true">
          {header.prompt}
        </span>
        {showDot && (
          <span
            className={`pi-tool-status-dot ${tool.status}`}
            aria-label={tool.status === "running" ? "Running" : "Failed"}
          />
        )}
        <span className="pi-tool-summary" title={header.label}>
          {header.label}
        </span>
        {showExitCodePill && (
          <span className="pi-tool-exit-pill" title={`Exited with code ${tool.exitCode}`}>
            exit {tool.exitCode}
          </span>
        )}
        <span className={`pi-row-chevron${expanded ? " expanded" : ""}`}>
          <ChevronRightIcon size={13} />
        </span>
      </button>

      {showLivePartial && tool.partialOutput && (
        <div className="pi-tool-row-live">
          <FoldedTerminalOutput
            text={tool.partialOutput}
            streaming
            onExternalLinkError={onExternalLinkError}
          />
        </div>
      )}

      {expanded && (
        <div className="pi-tool-row-body">
          {outputText ? (
            <FoldedTerminalOutput
              text={outputText}
              onExternalLinkError={onExternalLinkError}
            />
          ) : (
            <div className="pi-tool-empty-note">No output recorded.</div>
          )}
        </div>
      )}
    </div>
  );
}

export function ThinkingRow({
  thinking,
  streaming = false,
  defaultExpanded = false,
  workspacePath,
  onExternalLinkError = NOOP_LINK_ERROR,
}: {
  readonly thinking: string;
  readonly streaming?: boolean;
  readonly defaultExpanded?: boolean;
  readonly workspacePath?: string | null;
  readonly onExternalLinkError?: ExternalLinkError;
}) {
  const [expanded, setExpanded] = useState(defaultExpanded);
  const proseRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    setExpanded(defaultExpanded);
  }, [defaultExpanded]);

  useEffect(() => {
    if (streaming && expanded && proseRef.current) {
      proseRef.current.scrollTop = proseRef.current.scrollHeight;
    }
  }, [streaming, expanded, thinking]);

  const preview = useMemo(() => extractThinkingPreview(thinking), [thinking]);

  return (
    <div className={`pi-thinking-row${streaming ? " pi-thinking-row--streaming" : ""}`}>
      <button
        type="button"
        className="pi-thinking-row-btn"
        aria-expanded={expanded}
        onClick={() => setExpanded((prev) => !prev)}
      >
        <span className="pi-thinking-row-icon" aria-hidden="true">
          {streaming ? <ThinkingConstellation animated /> : <BrainIcon size={14} />}
        </span>
        <span className="pi-thinking-row-preview">
          {preview || (streaming ? "Thinking..." : "Reasoning")}
        </span>
        <span className={`pi-row-chevron${expanded ? " expanded" : ""}`}>
          <ChevronRightIcon size={13} />
        </span>
      </button>

      {expanded && (
        <div ref={proseRef} className="pi-thinking-row-prose">
          <MarkdownView
            content={thinking}
            variant="compact"
            streaming={streaming}
            workspacePath={workspacePath}
            onExternalLinkError={onExternalLinkError}
          />
        </div>
      )}
    </div>
  );
}

export function formatWorkedDuration(durationMs?: number | null, stopped = false): string {
  const prefix = stopped ? "Stopped after" : "Worked for";
  if (typeof durationMs !== "number" || !Number.isFinite(durationMs) || durationMs < 0) {
    return stopped ? "Stopped" : "Worked";
  }
  const secs = durationMs / 1000;
  if (secs < 10) {
    const rounded = Math.max(0.1, Math.round(secs * 10) / 10);
    return `${prefix} ${Number.isInteger(rounded) ? `${rounded}s` : `${rounded.toFixed(1)}s`}`;
  }
  if (secs < 60) {
    return `${prefix} ${Math.round(secs)}s`;
  }
  return `${prefix} ${formatDurationSecs(secs)}`;
}

function formatLiveWorkingSecs(elapsedSecs: number): string {
  const clamped = Math.max(0, Math.floor(elapsedSecs));
  if (clamped < 60) return `Working for ${clamped}s`;
  return `Working for ${formatDurationSecs(clamped)}`;
}

function LiveWorkingHeader({
  startedAtMs,
}: {
  readonly startedAtMs: number | null;
}) {
  const nowPerf = () => (typeof performance !== "undefined" ? performance.now() : Date.now());
  const computeInitialMs = (startMs: number | null): number =>
    typeof startMs === "number" && Number.isFinite(startMs) && startMs > 0
      ? Math.max(0, Date.now() - startMs)
      : 0;

  const baseElapsedMsRef = useRef<number>(computeInitialMs(startedAtMs));
  const anchorPerfRef = useRef<number>(nowPerf());
  const maxElapsedSecsRef = useRef<number>(Math.floor(baseElapsedMsRef.current / 1000));
  const [elapsedSecs, setElapsedSecs] = useState<number>(maxElapsedSecsRef.current);

  useEffect(() => {
    const nextBase = Math.max(
      maxElapsedSecsRef.current * 1000,
      computeInitialMs(startedAtMs)
    );
    baseElapsedMsRef.current = nextBase;
    anchorPerfRef.current = nowPerf();
    const nextSecs = Math.max(maxElapsedSecsRef.current, Math.floor(nextBase / 1000));
    maxElapsedSecsRef.current = nextSecs;
    setElapsedSecs(nextSecs);
  }, [startedAtMs]);

  useEffect(() => {
    const id = window.setInterval(() => {
      const totalMs = baseElapsedMsRef.current + Math.max(0, nowPerf() - anchorPerfRef.current);
      const nextSecs = Math.max(maxElapsedSecsRef.current, Math.floor(totalMs / 1000));
      if (nextSecs !== maxElapsedSecsRef.current) {
        maxElapsedSecsRef.current = nextSecs;
        setElapsedSecs(nextSecs);
      }
    }, 1000);
    return () => window.clearInterval(id);
  }, []);

  return (
    <div className="pi-working-header" role="status" aria-live="polite">
      <ThinkingConstellation animated />
      <span className="pi-working-label">{formatLiveWorkingSecs(elapsedSecs)}</span>
    </div>
  );
}

export function WorkedSection({
  turnId,
  durationMs,
  stopped = false,
  summary,
  timestamp,
  thinkingDisplayMode,
  thinkingExpandedOverrides,
  onToggleThinkingExpanded,
  children,
}: {
  readonly turnId: string;
  readonly durationMs?: number | null;
  readonly stopped?: boolean;
  readonly summary?: ActivitySummary;
  readonly timestamp?: string;
  readonly thinkingDisplayMode: ThinkingDisplayMode;
  readonly thinkingExpandedOverrides: Readonly<Record<string, boolean>>;
  readonly onToggleThinkingExpanded?: (id: string) => void;
  readonly children: ReactNode;
}) {
  const [localOverride, setLocalOverride] = useState<boolean | undefined>(undefined);
  const expanded = onToggleThinkingExpanded
    ? isThinkingExpanded(thinkingDisplayMode, thinkingExpandedOverrides, turnId)
    : (localOverride ?? thinkingDisplayMode === "verbose");

  const label = summary ? summary.label : formatWorkedDuration(durationMs, stopped);
  const hasError = Boolean(summary?.hasError);

  return (
    <div className={`pi-worked-section${expanded ? " pi-worked-section--expanded" : ""}`}>
      <button
        type="button"
        className={`pi-worked-header${hasError ? " pi-worked-header--error" : ""}`}
        aria-expanded={expanded}
        onClick={() => {
          if (onToggleThinkingExpanded) {
            onToggleThinkingExpanded(turnId);
          } else {
            setLocalOverride((prev) => !(prev ?? thinkingDisplayMode === "verbose"));
          }
        }}
      >
        <span className="pi-worked-header-left">
          {hasError && (
            <span
              className="pi-worked-status-dot pi-worked-status-dot--error"
              aria-label="Failed tool call"
            />
          )}
          <span className="pi-worked-label">{label}</span>
          <span className={`pi-worked-chevron${expanded ? " expanded" : ""}`}>
            <ChevronDownIcon size={13} />
          </span>
        </span>
        {timestamp && <span className="pi-thinking-time">{timestamp}</span>}
      </button>

      {expanded && <div className="pi-worked-body">{children}</div>}
    </div>
  );
}

export interface StarterSuggestion {
  readonly id: string;
  readonly label: string;
  readonly prompt: string;
  readonly icon: ReactNode;
}

export const STARTER_SUGGESTIONS: readonly StarterSuggestion[] = [
  {
    id: "kani-verify",
    label: "Verify a Rust module with Kani",
    prompt:
      "Verify a Rust module with Kani: inspect check_scope bounds in crates/verity-core/src/scope.rs and prove write-scope invariants.",
    icon: <ShieldCheckIcon size={15} />,
  },
  {
    id: "scope-diff",
    label: "Review this diff for scope violations",
    prompt:
      "Review this diff for scope violations and inspect the dedicated edit/write guards in crates/verity-runtime/resources/worker-policy.mjs.",
    icon: <GitBranchIcon size={15} />,
  },
  {
    id: "state-invariant",
    label: "Trace a state-machine invariant",
    prompt:
      "Trace a state-machine invariant across Pi session exclusivity transitions and deferred provider reloads in crates/verity-core.",
    icon: <TerminalIcon size={15} />,
  },
];

function ThinkingConstellation({ animated }: { readonly animated: boolean }) {
  return (
    <span
      className={`pi-constellation${animated ? " pi-constellation--animated" : ""}`}
      aria-hidden="true"
    >
      <span className="pi-constellation-dot pi-constellation-dot--1" />
      <span className="pi-constellation-dot pi-constellation-dot--2" />
      <span className="pi-constellation-dot pi-constellation-dot--3" />
    </span>
  );
}

function subagentStatusMeta(status: SubagentStatus): { label: string; tone: "running" | "success" | "warning" | "danger" } {
  switch (status) {
    case "running":
      return { label: "Running", tone: "running" };
    case "awaiting_spec_review":
      return { label: "Review", tone: "warning" };
    case "approved_for_merge":
      return { label: "Approved", tone: "success" };
    case "merged":
      return { label: "Merged", tone: "success" };
    case "completed":
    case "completed_readonly":
      return { label: "Finished", tone: "success" };
    case "rejected":
      return { label: "Rejected", tone: "danger" };
    case "failed":
      return { label: "Failed", tone: "danger" };
    case "timed_out":
      return { label: "Timed out", tone: "danger" };
    default: {
      const _exhaustive: never = status;
      return _exhaustive;
    }
  }
}

function InlineSubagentCard({
  task,
  onOpenTab,
  onExternalLinkError,
}: {
  readonly task: SubagentTaskItem;
  readonly onOpenTab?: (task: SubagentTaskItem) => void;
  readonly onExternalLinkError: ExternalLinkError;
}) {
  const [expanded, setExpanded] = useState(false);
  const statusInfo = subagentStatusMeta(task.status);
  const title = task.goal.trim() || task.taskId;
  const fullSummary =
    task.result?.summary?.trim() ||
    task.handoff?.verdict.reason?.trim() ||
    task.result?.reason?.trim() ||
    "Delegated task recorded.";
  const snippet = useMemo(() => stripMarkdownToPlainText(fullSummary), [fullSummary]);
  const liveSecs = useVisibleElapsedSeconds(
    task.status === "running",
    task.budget?.wallClockSecsUsed ?? 0
  );
  const durationLabel =
    task.status === "running"
      ? formatDurationSecs(liveSecs)
      : task.budget && task.budget.wallClockSecsUsed > 0
        ? formatDurationSecs(task.budget.wallClockSecsUsed)
        : task.mode;

  return (
    <div className={`pi-subagent-card pi-subagent-card--${statusInfo.tone}`}>
      <div className="pi-subagent-card-row">
        <button
          type="button"
          className="pi-subagent-card-toggle"
          aria-expanded={expanded}
          onClick={() => setExpanded((prev) => !prev)}
        >
          <span className="pi-subagent-avatar" aria-hidden="true">
            <CpuIcon size={14} />
            <span className={`pi-subagent-status-dot pi-subagent-status-dot--${statusInfo.tone}`} />
          </span>
          <span className="pi-subagent-copy">
            <span className="pi-subagent-headline">
              <span className="pi-subagent-title">{title}</span>
              <span className={`pi-subagent-status-pill pi-subagent-status-pill--${statusInfo.tone}`}>
                {statusInfo.label}
              </span>
            </span>
            <span className="pi-subagent-snippet">{snippet}</span>
          </span>
          <span className="pi-subagent-meta-right">
            <span className="pi-subagent-time">{durationLabel}</span>
            <span className={`pi-subagent-chevron${expanded ? " expanded" : ""}`}>
              <ChevronRightIcon size={14} />
            </span>
          </span>
        </button>

        {onOpenTab && (
          <button
            type="button"
            className="pi-subagent-open-btn"
            onClick={() => onOpenTab(task)}
            title={`Open ${title} in a dedicated tab`}
          >
            <ExternalLinkIcon size={12} />
            <span>Open tab</span>
          </button>
        )}
      </div>

      {expanded && (
        <div className="pi-subagent-card-body">
          <div className="pi-subagent-summary">
            <StructuredContent
              content={fullSummary}
              onExternalLinkError={onExternalLinkError}
            />
          </div>
          <div className="pi-subagent-meta-chips">
            <span className="pi-subagent-chip">{task.taskId}</span>
            <span className="pi-subagent-chip">mode: {task.mode}</span>
            {task.budget && (
              <span className="pi-subagent-chip">
                {task.budget.toolCallsUsed} tool calls · {formatDurationSecs(task.budget.wallClockSecsUsed)}
              </span>
            )}
          </div>
          {task.result && task.result.evidence.length > 0 && (
            <ul className="pi-subagent-evidence">
              {task.result.evidence.slice(0, 4).map((line, idx) => (
                <li key={idx}>{line}</li>
              ))}
            </ul>
          )}
        </div>
      )}
    </div>
  );
}

const LEGACY_NOTICE_LINE_RE = /^-\s+([^\s(]+)\s+\(([^)]+)\):\s*(.+)$/;
const LEGACY_EVIDENCE_RE = /\s*\[evidence:\s*([^\]]+)\]\s*$/;

function parseLegacySubagentNotices(content: string): readonly SubagentCompletionNotice[] {
  const lines = content.replace(/\r\n?/g, "\n").split("\n");
  const notices: SubagentCompletionNotice[] = [];
  for (let i = 0; i < lines.length; i += 1) {
    const trimmed = lines[i].trim();
    const match = LEGACY_NOTICE_LINE_RE.exec(trimmed);
    if (!match) continue;
    const taskId = match[1].trim();
    const metaTokens = match[2].split(",").map((tok) => tok.trim()).filter(Boolean);
    let reasonRaw = match[3].trim();
    let evidencePath: string | undefined;
    const evMatch = LEGACY_EVIDENCE_RE.exec(reasonRaw);
    if (evMatch) {
      evidencePath = evMatch[1].trim();
      reasonRaw = reasonRaw.slice(0, evMatch.index).trim();
    }
    let mode = "audit";
    let status = "completed";
    let checking: string | undefined;
    let failureKind: string | undefined;
    let phase: string | undefined;
    let elapsedSecs = 0;
    for (const tok of metaTokens) {
      if (tok.startsWith("status=")) status = tok.slice("status=".length);
      else if (tok.startsWith("checking=")) checking = tok.slice("checking=".length);
      else if (tok.startsWith("failureKind=")) failureKind = tok.slice("failureKind=".length);
      else if (tok.startsWith("phase=")) phase = tok.slice("phase=".length);
      else if (/^\d+(?:\.\d+)?s$/.test(tok)) elapsedSecs = Number.parseFloat(tok.slice(0, -1)) || 0;
      else if (tok === "audit" || tok === "tested" || tok === "formal" || tok === "unchecked") mode = tok;
    }
    let summary = "";
    const nextLine = lines[i + 1];
    if (nextLine && nextLine.trim().startsWith("Worker summary:")) {
      summary = nextLine.trim().slice("Worker summary:".length).trim();
      i += 1;
    }
    const isError =
      status === "failed" ||
      status === "timed_out" ||
      checking === "failed" ||
      Boolean(failureKind);
    notices.push({
      taskId,
      mode,
      elapsedSecs,
      status,
      ...(checking ? { checking } : {}),
      ...(reasonRaw ? { reason: reasonRaw } : {}),
      ...(failureKind ? { failureKind } : {}),
      ...(evidencePath ? { evidencePath } : {}),
      ...(phase ? { phase } : {}),
      summary,
      isError,
    });
  }
  return notices;
}

function formatNoticeDuration(elapsedSecs: number): string {
  if (!Number.isFinite(elapsedSecs) || elapsedSecs <= 0) return "0s";
  if (elapsedSecs < 60) {
    const rounded = Math.round(elapsedSecs * 10) / 10;
    return Number.isInteger(rounded) ? `${rounded}s` : `${rounded.toFixed(1)}s`;
  }
  return formatDurationSecs(elapsedSecs);
}

export function resolveNoticeTone(
  item: SubagentCompletionNotice
): { readonly label: string; readonly tone: "success" | "warning" | "danger" } {
  const lifecycle = (item.lifecycle ?? item.status).trim().toLowerCase();
  if (lifecycle === "cancelled") {
    return { label: "Cancelled", tone: "warning" };
  }
  if (lifecycle === "timed_out" || item.failureKind === "timeout") {
    return { label: "Timed out", tone: "warning" };
  }
  if (lifecycle === "failed" || item.isError || item.checking === "failed") {
    return { label: "Failed", tone: "danger" };
  }
  return { label: "Completed", tone: "success" };
}

function SubagentNoticeCard({
  notices,
  timestamp,
  subagents,
  onOpenSubagentTab,
  onExternalLinkError,
}: {
  readonly notices: readonly SubagentCompletionNotice[];
  readonly timestamp?: string;
  readonly subagents: readonly SubagentTaskItem[];
  readonly onOpenSubagentTab?: (task: SubagentTaskItem) => void;
  readonly onExternalLinkError: ExternalLinkError;
}) {
  const [copiedPath, setCopiedPath] = useState<string | null>(null);

  const resolvedTones = notices.map(resolveNoticeTone);
  const anyFailed = resolvedTones.some((t) => t.tone === "danger");
  const anyTimedOut = resolvedTones.some((t) => t.label === "Timed out");
  const anyCancelled = resolvedTones.some((t) => t.label === "Cancelled");
  const cardTone: "success" | "warning" | "danger" = anyFailed
    ? "danger"
    : anyTimedOut || anyCancelled
      ? "warning"
      : "success";
  const headerTitle =
    notices.length === 1
      ? anyCancelled
        ? "Subagent cancelled"
        : anyTimedOut
          ? "Subagent timed out"
          : anyFailed
            ? "Subagent failed"
            : "Subagent completed"
      : anyFailed
        ? `${notices.length} subagents finished (with failures)`
        : anyTimedOut
          ? `${notices.length} subagents finished (timed out)`
          : anyCancelled
            ? `${notices.length} subagents finished (cancelled)`
            : `${notices.length} subagents completed`;

  async function handleCopyEvidence(path: string): Promise<void> {
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      try {
        await navigator.clipboard.writeText(path);
        setCopiedPath(path);
        if (typeof window !== "undefined") {
          window.setTimeout(() => {
            setCopiedPath((prev) => (prev === path ? null : prev));
          }, 1800);
        }
      } catch {
      }
    }
  }

  return (
    <aside
      className={`pi-notice-card pi-notice-card--subagent pi-notice-card--${cardTone}`}
      role="status"
    >
      <div className="pi-notice-header">
        <span className={`pi-notice-icon pi-notice-icon--${cardTone}`} aria-hidden="true">
          {cardTone === "success" ? <CpuIcon size={13} /> : <AlertIcon size={13} />}
        </span>
        <span className="pi-notice-title">{headerTitle}</span>
        {timestamp && <span className="pi-notice-time">{timestamp}</span>}
      </div>

      <div className="pi-notice-items">
        {notices.map((item, idx) => {
          const itemTone = resolveNoticeTone(item);
          const matchedTask = subagents.find((t) => t.taskId === item.taskId) ?? null;
          const statusDetailParts = [itemTone.label];
          if (item.checking && item.checking !== "not_checked") {
            statusDetailParts.push(item.checking);
          }
          if (item.failureKind) {
            statusDetailParts.push(item.failureKind);
          }
          const durationLabel = formatNoticeDuration(item.elapsedSecs);

          return (
            <div key={`${item.taskId}-${idx}`} className="pi-notice-item">
              <div className="pi-notice-item-top">
                <code className="pi-notice-task-id">{item.taskId}</code>
                <div className="pi-notice-pills">
                  <span className="pi-notice-pill pi-notice-pill--mode">{item.mode}</span>
                  <span className={`pi-notice-pill pi-notice-pill--${itemTone.tone}`}>
                    {statusDetailParts.join(" · ")}
                  </span>
                  {item.phase && (
                    <span className="pi-notice-pill pi-notice-pill--phase">{item.phase}</span>
                  )}
                  <span className="pi-notice-duration">{durationLabel}</span>
                </div>
              </div>

              {item.reason && <p className="pi-notice-reason">{item.reason}</p>}

              {item.summary.trim().length > 0 && (
                <div className="pi-notice-summary">
                  <MarkdownView
                    content={item.summary}
                    variant="compact"
                    onExternalLinkError={onExternalLinkError}
                  />
                </div>
              )}

              {(matchedTask && onOpenSubagentTab) || item.evidencePath ? (
                <div className="pi-notice-actions">
                  {matchedTask && onOpenSubagentTab && (
                    <button
                      type="button"
                      className="pi-notice-action-btn"
                      onClick={() => onOpenSubagentTab(matchedTask)}
                    >
                      <ExternalLinkIcon size={12} />
                      <span>Inspect in Lineage</span>
                    </button>
                  )}
                  {item.evidencePath && (
                    <button
                      type="button"
                      className="pi-notice-action-btn"
                      onClick={() => void handleCopyEvidence(item.evidencePath!)}
                      title={item.evidencePath}
                    >
                      {copiedPath === item.evidencePath ? (
                        <CheckIcon size={12} />
                      ) : (
                        <CopyIcon size={12} />
                      )}
                      <span>
                        {copiedPath === item.evidencePath ? "Evidence path copied" : "Copy evidence path"}
                      </span>
                    </button>
                  )}
                </div>
              ) : null}
            </div>
          );
        })}
      </div>
    </aside>
  );
}

type TranscriptBlock =
  | { readonly kind: "user"; readonly message: PiChatMessage; readonly userTurnIndex: number }
  | { readonly kind: "system"; readonly message: PiChatMessage }
  | { readonly kind: "notice"; readonly message: PiChatMessage }
  | { readonly kind: "assistant_turn"; readonly id: string; readonly messages: readonly PiChatMessage[] };

function groupTranscriptBlocks(messages: readonly PiChatMessage[]): readonly TranscriptBlock[] {
  const blocks: TranscriptBlock[] = [];
  let userTurnIndex = 0;
  let pendingAssistant: PiChatMessage[] = [];

  const flushAssistant = () => {
    if (pendingAssistant.length === 0) return;
    blocks.push({
      kind: "assistant_turn",
      id: `turn:${pendingAssistant[0].id}`,
      messages: pendingAssistant,
    });
    pendingAssistant = [];
  };

  for (const msg of messages) {
    if (msg.role === "assistant") {
      pendingAssistant.push(msg);
    } else if (msg.role === "user") {
      flushAssistant();
      blocks.push({ kind: "user", message: msg, userTurnIndex });
      userTurnIndex += 1;
    } else if (msg.role === "notice") {
      if (msg.content.trim().length > 0) {
        flushAssistant();
        blocks.push({ kind: "notice", message: msg });
      }
    } else {
      const hasContent = msg.content.trim().length > 0;
      const hasAttachments = Boolean(msg.attachments && msg.attachments.length > 0);
      if (hasContent || hasAttachments) {
        flushAssistant();
        blocks.push({ kind: "system", message: msg });
      }
    }
  }
  flushAssistant();
  return blocks;
}

function isDelegateToolName(name: string): boolean {
  const lower = name.toLowerCase();
  return lower.includes("delegate") || lower.includes("subagent");
}

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

export function containsExactTaskId(text: string | undefined | null, taskId: string): boolean {
  if (!text || !taskId) return false;
  const pattern = new RegExp(`(?<![A-Za-z0-9_-])${escapeRegExp(taskId)}(?![A-Za-z0-9_-])`);
  return pattern.test(text);
}
