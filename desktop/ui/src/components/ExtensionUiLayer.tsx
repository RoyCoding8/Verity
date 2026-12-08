import { useCallback, useEffect, useRef, useState } from "react";
import { tauriApi, type ExtensionUiAnswer } from "../api/tauri";
import type {
  ExtensionSnackbar,
  ExtensionWidget,
  QueuedExtensionDialog,
} from "../state/piStore";
import {
  CheckIcon,
  ClockIcon,
  CloseIcon,
  InfoIcon,
  XCircleIcon,
} from "./Icons";
import "./ModalsOverlay.css";

export interface ExtensionUiLayerProps {
  readonly dialogs: readonly QueuedExtensionDialog[];
  readonly snackbars: readonly ExtensionSnackbar[];
  readonly widgets: readonly ExtensionWidget[];
  readonly onRespond: (dialogId: string, answer: ExtensionUiAnswer) => void | Promise<void>;
  readonly onDismissSnackbar: (id: string) => void;
  readonly onDismissWidget: (id: string) => void;
  readonly onOpenSnackbarPath?: (path: string) => void | Promise<void>;
}

export function ExtensionUiLayer({
  dialogs,
  snackbars,
  widgets,
  onRespond,
  onDismissSnackbar,
  onDismissWidget,
  onOpenSnackbarPath,
}: ExtensionUiLayerProps) {
  const activeDialog = dialogs[0] ?? null;
  const activeDialogId = activeDialog?.id ?? null;
  const activeDialogKind = activeDialog?.kind ?? null;
  const activeDialogOptions = activeDialog?.options ?? [];
  const activeDialogDefaultIndex = activeDialogOptions.length > 0 ? 0 : null;
  const activeDialogPrefill = activeDialog?.prefill ?? "";
  const activeDialogTimeoutMs = activeDialog?.timeoutMs ?? null;
  const activeDialogDeadlineMs = activeDialog?.deadlineMs ?? null;

  const [textValue, setTextValue] = useState(() => activeDialogPrefill);
  const [selectedOptionIndex, setSelectedOptionIndex] = useState<number | null>(() => activeDialogDefaultIndex);
  const [remainingMs, setRemainingMs] = useState<number | null>(() =>
    activeDialogDeadlineMs !== null
      ? Math.max(0, activeDialogDeadlineMs - Date.now())
      : activeDialogTimeoutMs
  );
  const [respondingId, setRespondingId] = useState<string | null>(null);

  const dialogRef = useRef<HTMLDivElement | null>(null);
  const textValueRef = useRef(textValue);
  textValueRef.current = textValue;
  const selectedOptionIndexRef = useRef<number | null>(selectedOptionIndex);
  selectedOptionIndexRef.current = selectedOptionIndex;
  const activeDialogOptionsRef = useRef<readonly string[]>(activeDialogOptions);
  activeDialogOptionsRef.current = activeDialogOptions;
  const respondingIdRef = useRef<string | null>(null);
  const snackbarTimersRef = useRef<Map<string, number>>(new Map());
  const onRespondRef = useRef(onRespond);
  onRespondRef.current = onRespond;
  const onDismissSnackbarRef = useRef(onDismissSnackbar);
  onDismissSnackbarRef.current = onDismissSnackbar;

  const submitResponse = useCallback((dialogId: string, answer: ExtensionUiAnswer) => {
    if (respondingIdRef.current === dialogId) return;
    respondingIdRef.current = dialogId;
    setRespondingId(dialogId);
    void Promise.resolve(onRespondRef.current(dialogId, answer)).finally(() => {
      if (respondingIdRef.current === dialogId) {
        respondingIdRef.current = null;
        setRespondingId((prev) => (prev === dialogId ? null : prev));
      }
    });
  }, []);

  const isResponding = activeDialogId !== null && respondingId === activeDialogId;

  useEffect(() => {
    setTextValue(activeDialogPrefill);
    setSelectedOptionIndex(activeDialogDefaultIndex);
    setRemainingMs(
      activeDialogDeadlineMs !== null
        ? Math.max(0, activeDialogDeadlineMs - Date.now())
        : activeDialogTimeoutMs
    );
    if (activeDialogId && dialogRef.current) {
      const focusTarget = dialogRef.current.querySelector<HTMLElement>(
        "input, textarea, button.md3-btn-filled, button"
      );
      (focusTarget ?? dialogRef.current).focus();
    }
  }, [activeDialogId, activeDialogDefaultIndex, activeDialogPrefill, activeDialogTimeoutMs, activeDialogDeadlineMs]);

  useEffect(() => {
    if (!activeDialogId) return;
    const deadline =
      activeDialogDeadlineMs !== null
        ? activeDialogDeadlineMs
        : activeDialogTimeoutMs !== null
          ? Date.now() + activeDialogTimeoutMs
          : null;
    if (deadline === null) return;
    const initialLeft = deadline - Date.now();
    if (initialLeft <= 0) {
      setRemainingMs(0);
      submitResponse(activeDialogId, { kind: "cancelled" });
      return;
    }
    setRemainingMs(initialLeft);
    const interval = window.setInterval(() => {
      const left = deadline - Date.now();
      if (left <= 0) {
        window.clearInterval(interval);
        setRemainingMs(0);
        submitResponse(activeDialogId, { kind: "cancelled" });
      } else {
        setRemainingMs(left);
      }
    }, 250);
    return () => window.clearInterval(interval);
  }, [activeDialogId, activeDialogTimeoutMs, activeDialogDeadlineMs, submitResponse]);

  // Capture-phase Escape/Enter handling so Composer cannot intercept keys while a dialog is open
  useEffect(() => {
    if (!activeDialogId || !activeDialogKind) return;
    const dialogId = activeDialogId;
    const kind = activeDialogKind;
    function handleKeyDown(e: KeyboardEvent) {
      if (e.isComposing || e.keyCode === 229) return;
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        submitResponse(dialogId, { kind: "cancelled" });
        return;
      }
      if (e.key === "Enter" && !e.shiftKey) {
        const target = e.target;
        const insideDialog = Boolean(
          dialogRef.current && target instanceof Node && dialogRef.current.contains(target)
        );
        if (insideDialog && target instanceof HTMLTextAreaElement) {
          e.stopPropagation();
          return;
        }
        if (insideDialog && target instanceof HTMLButtonElement) {
          e.stopPropagation();
          return;
        }
        e.preventDefault();
        e.stopPropagation();
        if (kind === "input") {
          submitResponse(dialogId, { kind: "value", data: textValueRef.current });
        } else if (kind === "select" && selectedOptionIndexRef.current !== null) {
          const chosen = activeDialogOptionsRef.current[selectedOptionIndexRef.current];
          if (chosen !== undefined) {
            submitResponse(dialogId, { kind: "value", data: chosen });
          }
        } else if (kind === "confirm") {
          submitResponse(dialogId, { kind: "confirmed", data: true });
        }
      }
    }
    window.addEventListener("keydown", handleKeyDown, true);
    return () => window.removeEventListener("keydown", handleKeyDown, true);
  }, [activeDialogId, activeDialogKind, submitResponse]);

  useEffect(() => {
    const timers = snackbarTimersRef.current;
    const activeIds = new Set(snackbars.map((sb) => sb.id));

    for (const [id, timerId] of timers) {
      if (!activeIds.has(id)) {
        window.clearTimeout(timerId);
        timers.delete(id);
      }
    }

    for (const sb of snackbars) {
      if (!timers.has(sb.id)) {
        const delayMs = sb.tone === "error" ? 6500 : 4500;
        const timerId = window.setTimeout(() => {
          timers.delete(sb.id);
          onDismissSnackbarRef.current(sb.id);
        }, delayMs);
        timers.set(sb.id, timerId);
      }
    }
  }, [snackbars]);

  useEffect(() => {
    const timers = snackbarTimersRef.current;
    return () => {
      for (const timerId of timers.values()) {
        window.clearTimeout(timerId);
      }
      timers.clear();
    };
  }, []);

  const remainingSeconds =
    remainingMs !== null ? Math.max(0, Math.ceil(remainingMs / 1000)) : null;
  const countdownTone =
    remainingSeconds !== null && remainingSeconds <= 5
      ? "verity-badge--danger"
      : remainingSeconds !== null && remainingSeconds <= 10
        ? "verity-badge--warning"
        : "verity-badge--neutral";

  return (
    <>
      {widgets.length > 0 && (
        <div className="pi-extension-widgets" aria-label="Extension widgets">
          {widgets.map((widget) => (
            <div
              key={widget.id}
              className="pi-extension-widget vo-widget-card"
            >
              <div className="vo-widget-header">
                <div className="vo-widget-title-wrap">
                  <InfoIcon size={13} />
                  <div className="pi-extension-widget-title">
                    {widget.title}
                  </div>
                </div>
                <button
                  type="button"
                  className="md3-icon-btn md3-icon-btn-sm"
                  aria-label={`Dismiss ${widget.title}`}
                  onClick={() => onDismissWidget(widget.id)}
                >
                  <CloseIcon size={13} />
                </button>
              </div>
              <div className="vo-widget-body">{widget.body}</div>
            </div>
          ))}
        </div>
      )}

      {activeDialog && (
        <div
          className="md3-scrim vo-ext-scrim"
          onClick={() => submitResponse(activeDialog.id, { kind: "cancelled" })}
        >
          <div
            ref={dialogRef}
            tabIndex={-1}
            data-extension-dialog="true"
            className="md3-dialog"
            role="dialog"
            aria-modal="true"
            aria-labelledby="ext-dialog-title"
            onClick={(e) => e.stopPropagation()}
          >
            <header className="md3-dialog-header">
              <div className="vo-dialog-heading">
                <span className="vo-dialog-icon" aria-hidden="true">
                  <InfoIcon size={17} />
                </span>
                <div className="vo-dialog-header-text">
                  <h2 id="ext-dialog-title" className="md3-dialog-title">
                    {activeDialog.title}
                  </h2>
                  <div className="vo-ext-meta">
                    <span className="verity-badge verity-badge--info">
                      {activeDialog.kind}
                    </span>
                    {dialogs.length > 1 && (
                      <span className="verity-badge verity-badge--neutral">
                        1 of {dialogs.length} queued
                      </span>
                    )}
                    {remainingSeconds !== null && (
                      <span className={`verity-badge ${countdownTone}`}>
                        <ClockIcon size={12} />
                        {remainingSeconds}s left
                      </span>
                    )}
                  </div>
                </div>
              </div>
              <button
                type="button"
                className="md3-icon-btn"
                aria-label="Cancel extension dialog"
                disabled={isResponding}
                onClick={() =>
                  submitResponse(activeDialog.id, { kind: "cancelled" })
                }
              >
                <CloseIcon size={16} />
              </button>
            </header>

            <div className="md3-dialog-body">
              {activeDialog.kind === "confirm" ? (
                <p className="vo-ext-confirm-copy">
                  {activeDialog.description?.trim() ||
                    "Confirm whether Pi should proceed with this extension action."}
                </p>
              ) : (
                activeDialog.description?.trim() && (
                  <p className="vo-ext-confirm-copy">{activeDialog.description}</p>
                )
              )}

              {activeDialog.kind === "select" &&
                (activeDialog.options.length === 0 ? (
                  <div className="vo-empty-state">
                    <span className="vo-empty-state-icon" aria-hidden="true">
                      <InfoIcon size={18} />
                    </span>
                    <p className="vo-empty-state-title">No options available</p>
                    <p className="vo-empty-state-desc">
                      This extension request did not provide any choices to
                      select. Cancel to continue.
                    </p>
                  </div>
                ) : (
                  <div
                    className="pi-option-list"
                    role="radiogroup"
                    aria-label={activeDialog.title}
                  >
                    {activeDialog.options.map((option, idx) => {
                      const isSelected = selectedOptionIndex === idx;
                      return (
                        <button
                          key={`${idx}:${option}`}
                          type="button"
                          role="radio"
                          aria-checked={isSelected}
                          className={`pi-option-btn vo-option-btn ${isSelected ? "selected" : ""}`}
                          onClick={() => setSelectedOptionIndex(idx)}
                        >
                          <span className="vo-option-label">
                            <span className="vo-radio-dot" aria-hidden="true" />
                            <span>{option === "" ? "(empty)" : option}</span>
                          </span>
                          {isSelected && <CheckIcon size={15} />}
                        </button>
                      );
                    })}
                  </div>
                ))}

              {activeDialog.kind === "input" && (
                <input
                  className="md3-input"
                  autoFocus
                  placeholder={activeDialog.placeholder || "Enter value..."}
                  value={textValue}
                  onChange={(e) => setTextValue(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Enter" && !e.nativeEvent.isComposing) {
                      e.preventDefault();
                      e.stopPropagation();
                      submitResponse(activeDialog.id, {
                        kind: "value",
                        data: textValue,
                      });
                    }
                  }}
                />
              )}

              {activeDialog.kind === "editor" && (
                <textarea
                  className="md3-textarea"
                  autoFocus
                  placeholder={activeDialog.placeholder || "Enter multiline text..."}
                  value={textValue}
                  onChange={(e) => setTextValue(e.target.value)}
                />
              )}
            </div>

            <footer className="md3-dialog-footer">
              <button
                type="button"
                className="md3-btn-text"
                disabled={isResponding}
                onClick={() =>
                  submitResponse(activeDialog.id, { kind: "cancelled" })
                }
              >
                Cancel
              </button>

              {activeDialog.kind === "confirm" && (
                <>
                  <button
                    type="button"
                    className="md3-btn-outlined"
                    disabled={isResponding}
                    onClick={() =>
                      submitResponse(activeDialog.id, {
                        kind: "confirmed",
                        data: false,
                      })
                    }
                  >
                    Decline
                  </button>
                  <button
                    type="button"
                    className="md3-btn-filled"
                    disabled={isResponding}
                    onClick={() =>
                      submitResponse(activeDialog.id, {
                        kind: "confirmed",
                        data: true,
                      })
                    }
                  >
                    <CheckIcon size={14} />
                    Confirm
                  </button>
                </>
              )}

              {activeDialog.kind === "select" && (
                <button
                  type="button"
                  className="md3-btn-filled"
                  disabled={
                    selectedOptionIndex === null ||
                    activeDialog.options[selectedOptionIndex] === undefined ||
                    isResponding
                  }
                  onClick={() => {
                    if (selectedOptionIndex === null) return;
                    const chosen = activeDialog.options[selectedOptionIndex];
                    if (chosen !== undefined) {
                      submitResponse(activeDialog.id, {
                        kind: "value",
                        data: chosen,
                      });
                    }
                  }}
                >
                  <CheckIcon size={14} />
                  Select
                </button>
              )}

              {(activeDialog.kind === "input" ||
                activeDialog.kind === "editor") && (
                <button
                  type="button"
                  className="md3-btn-filled"
                  disabled={isResponding}
                  onClick={() =>
                    submitResponse(activeDialog.id, {
                      kind: "value",
                      data: textValue,
                    })
                  }
                >
                  <CheckIcon size={14} />
                  Submit
                </button>
              )}
            </footer>
          </div>
        </div>
      )}

      {snackbars.length > 0 && (
        <div className="pi-snackbar-stack" role="status" aria-live="polite">
          {snackbars.map((sb) => (
            <div key={sb.id} className={`pi-snackbar vo-snackbar ${sb.tone}`}>
              <span className="vo-snackbar-content">
                {sb.tone === "error" ? (
                  <XCircleIcon size={16} className="vo-snackbar-icon" />
                ) : (
                  <InfoIcon size={16} className="vo-snackbar-icon" />
                )}
                <span>{sb.message}</span>
              </span>
              {sb.action && (
                <button
                  type="button"
                  className="vo-snackbar-action"
                  onClick={() => {
                    const targetPath = sb.action!.path;
                    if (onOpenSnackbarPath) {
                      void onOpenSnackbarPath(targetPath);
                    } else {
                      void tauriApi.openLocalPath(targetPath).catch(() => {});
                    }
                  }}
                >
                  {sb.action.label}
                </button>
              )}
              <button
                type="button"
                className="vo-snackbar-dismiss"
                aria-label="Dismiss notification"
                onClick={() => onDismissSnackbar(sb.id)}
              >
                <CloseIcon size={14} />
              </button>
            </div>
          ))}
        </div>
      )}
    </>
  );
}
