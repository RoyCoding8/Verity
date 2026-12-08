export type ThemeMode = "light" | "dark";

export function applyMd3Theme(
  mode: ThemeMode,
  target: HTMLElement = document.documentElement
): void {
  target.dataset.theme = mode;
  target.style.colorScheme = mode;
}

export function detectPreferredTheme(): ThemeMode {
  if (
    typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-color-scheme: light)").matches
  ) {
    return "light";
  }
  return "dark";
}
