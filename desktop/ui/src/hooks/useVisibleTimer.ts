import { useEffect, useRef, useState } from "react";

export function useVisibleElapsedSeconds(
  active: boolean,
  initialSecs = 0
): number {
  const baseSecsRef = useRef<number>(Math.max(0, Math.floor(initialSecs)));
  const startedPerfRef = useRef<number>(
    typeof performance !== "undefined" ? performance.now() : Date.now()
  );
  const [elapsed, setElapsed] = useState<number>(() => Math.max(0, Math.floor(initialSecs)));

  useEffect(() => {
    const nextBase = Math.max(0, Math.floor(initialSecs));
    baseSecsRef.current = nextBase;
    startedPerfRef.current =
      typeof performance !== "undefined" ? performance.now() : Date.now();
    setElapsed(nextBase);
  }, [initialSecs, active]);

  useEffect(() => {
    if (!active || typeof window === "undefined") return;

    const sample = () => {
      if (typeof document !== "undefined" && document.hidden) return;
      const now = typeof performance !== "undefined" ? performance.now() : Date.now();
      const deltaSecs = Math.max(0, Math.floor((now - startedPerfRef.current) / 1000));
      setElapsed(baseSecsRef.current + deltaSecs);
    };

    const intervalId = window.setInterval(sample, 1000);
    const onVisibility = () => {
      if (typeof document !== "undefined" && !document.hidden) sample();
    };
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisibility);
    }

    return () => {
      window.clearInterval(intervalId);
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisibility);
      }
    };
  }, [active]);

  return elapsed;
}
