import { useEffect, useRef } from "react";
import type { ExtensionToastItem } from "../api/tauri";
import {
  AlertIcon,
  CloseIcon,
  InfoIcon,
  XCircleIcon,
} from "./Icons";
import "./ExtensionToastLayer.css";

export type { ExtensionToastItem };

export interface ExtensionToastLayerProps {
  toasts: readonly ExtensionToastItem[];
  onDismissToast: (id: string) => void;
}

function ToastLevelIcon({ level }: { readonly level: ExtensionToastItem["notifyType"] }) {
  switch (level) {
    case "error":
      return <XCircleIcon size={16} className="etl-toast-icon" />;
    case "warning":
      return <AlertIcon size={16} className="etl-toast-icon" />;
    case "info":
      return <InfoIcon size={16} className="etl-toast-icon" />;
    default: {
      const _exhaustive: never = level;
      return _exhaustive;
    }
  }
}

export function ExtensionToastLayer({
  toasts,
  onDismissToast,
}: ExtensionToastLayerProps) {
  const toastTimersRef = useRef<Map<string, number>>(new Map());
  const onDismissToastRef = useRef(onDismissToast);
  onDismissToastRef.current = onDismissToast;

  useEffect(() => {
    const timers = toastTimersRef.current;
    const activeIds = new Set(toasts.map((toast) => toast.id));

    for (const [id, timerId] of timers) {
      if (!activeIds.has(id)) {
        window.clearTimeout(timerId);
        timers.delete(id);
      }
    }

    for (const toast of toasts) {
      if (!timers.has(toast.id)) {
        const delayMs = toast.notifyType === "error" ? 6500 : 5000;
        const timerId = window.setTimeout(() => {
          timers.delete(toast.id);
          onDismissToastRef.current(toast.id);
        }, delayMs);
        timers.set(toast.id, timerId);
      }
    }
  }, [toasts]);

  useEffect(() => {
    const timers = toastTimersRef.current;
    return () => {
      for (const timerId of timers.values()) {
        window.clearTimeout(timerId);
      }
      timers.clear();
    };
  }, []);

  if (toasts.length === 0) {
    return null;
  }

  return (
    <div
      className="etl-toast-stack"
      aria-live="polite"
      aria-relevant="additions removals"
    >
      {toasts.map((toast) => (
        <div
          key={toast.id}
          className={`etl-toast etl-toast--${toast.notifyType}`}
          role={toast.notifyType === "error" ? "alert" : "status"}
        >
          <div className="etl-toast-body">
            <ToastLevelIcon level={toast.notifyType} />
            <span className="etl-toast-message">{toast.message}</span>
          </div>
          <button
            type="button"
            className="etl-toast-dismiss"
            aria-label="Dismiss notification"
            onClick={() => onDismissToast(toast.id)}
          >
            <CloseIcon size={14} />
          </button>
        </div>
      ))}
    </div>
  );
}
