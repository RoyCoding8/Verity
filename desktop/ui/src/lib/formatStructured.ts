export interface VerityHandoffPayload {
  readonly candidateCommit: string;
  readonly shortCommit: string;
  readonly summary: string;
  readonly rawJson: string;
  readonly extraFields: Readonly<Record<string, unknown>>;
}

export type StructuredSegment =
  | { readonly kind: "text"; readonly text: string }
  | { readonly kind: "handoff"; readonly handoff: VerityHandoffPayload }
  | { readonly kind: "json"; readonly formatted: string; readonly summary: string; readonly raw: string };

function isPlainObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

export function summarizeJson(value: unknown): string {
  if (Array.isArray(value)) {
    return `[${value.length} ${value.length === 1 ? "item" : "items"}]`;
  }
  if (isPlainObject(value)) {
    const keys = Object.keys(value);
    if (keys.length === 0) return "{}";
    const preview = keys.slice(0, 3).join(", ");
    return keys.length > 3 ? `{ ${preview}, +${keys.length - 3} }` : `{ ${preview} }`;
  }
  return String(value);
}

function tryBuildHandoff(parsed: unknown, rawJson: string): VerityHandoffPayload | null {
  if (!isPlainObject(parsed)) return null;
  const rawCommit = parsed.candidate_commit ?? parsed.candidateCommit;
  const rawSummary = parsed.summary;
  if (typeof rawCommit !== "string" || typeof rawSummary !== "string") return null;
  const candidateCommit = rawCommit.trim();
  if (!candidateCommit) return null;

  const extraFields: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(parsed)) {
    if (k === "candidate_commit" || k === "candidateCommit" || k === "summary") continue;
    extraFields[k] = v;
  }

  return {
    candidateCommit,
    shortCommit: candidateCommit.slice(0, 8),
    summary: rawSummary.trim(),
    rawJson,
    extraFields,
  };
}

function classifyParsedJson(parsed: unknown, raw: string): StructuredSegment | null {
  if (!isPlainObject(parsed) && !Array.isArray(parsed)) return null;
  const handoff = tryBuildHandoff(parsed, raw);
  if (handoff) {
    return { kind: "handoff", handoff };
  }
  if (Array.isArray(parsed) && parsed.length === 0) return null;
  return {
    kind: "json",
    formatted: JSON.stringify(parsed, null, 2),
    summary: summarizeJson(parsed),
    raw,
  };
}

function findMatchingClose(input: string, start: number): number {
  const open = input[start];
  const close = open === "{" ? "}" : "]";
  let depth = 0;
  let inString = false;
  let escaped = false;

  for (let i = start; i < input.length; i += 1) {
    const ch = input[i];
    if (inString) {
      if (escaped) {
        escaped = false;
      } else if (ch === "\\") {
        escaped = true;
      } else if (ch === '"') {
        inString = false;
      }
      continue;
    }
    if (ch === '"') {
      inString = true;
    } else if (ch === open) {
      depth += 1;
    } else if (ch === close) {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function isStandaloneJsonStart(input: string, idx: number): boolean {
  const ch = input[idx];
  if (ch !== "{" && ch !== "[") return false;
  let k = idx - 1;
  while (k >= 0 && (input[k] === " " || input[k] === "\t")) k -= 1;
  if (k >= 0 && input[k] !== "\n" && input[k] !== "\r") return false;

  let j = idx + 1;
  while (j < input.length && /\s/.test(input[j])) j += 1;
  if (j >= input.length) return false;
  const next = input[j];
  if (ch === "{") return next === '"';
  return next === "{" || next === "[" || next === '"';
}

function isStandaloneJsonEnd(input: string, closeIdx: number): boolean {
  let k = closeIdx + 1;
  while (k < input.length && (input[k] === " " || input[k] === "\t")) k += 1;
  return k >= input.length || input[k] === "\n" || input[k] === "\r";
}

export function parseStructuredSegments(input: string): readonly StructuredSegment[] {
  if (!input) return [];
  if (!input.includes("{") && !input.includes("[")) {
    return [{ kind: "text", text: input }];
  }

  const trimmed = input.trim();
  if (
    (trimmed.startsWith("{") && trimmed.endsWith("}")) ||
    (trimmed.startsWith("[") && trimmed.endsWith("]"))
  ) {
    try {
      const parsed: unknown = JSON.parse(trimmed);
      const classified = classifyParsedJson(parsed, trimmed);
      if (classified) return [classified];
    } catch {
    }
  }

  const segments: StructuredSegment[] = [];
  let cursor = 0;
  let i = 0;

  while (i < input.length) {
    if (input.startsWith("```", i)) {
      const fenceEnd = input.indexOf("```", i + 3);
      if (fenceEnd === -1) break;
      i = fenceEnd + 3;
      continue;
    }

    if (isStandaloneJsonStart(input, i)) {
      const closeIdx = findMatchingClose(input, i);
      if (closeIdx > i && isStandaloneJsonEnd(input, closeIdx)) {
        const candidate = input.slice(i, closeIdx + 1);
        try {
          const parsed: unknown = JSON.parse(candidate);
          const classified = classifyParsedJson(parsed, candidate);
          if (classified) {
            if (i > cursor) {
              const before = input.slice(cursor, i);
              if (before.trim().length > 0) {
                segments.push({ kind: "text", text: before.trimEnd() });
              }
            }
            segments.push(classified);
            cursor = closeIdx + 1;
            i = cursor;
            continue;
          }
        } catch {
        }
      }
    }
    i += 1;
  }

  if (segments.length === 0) {
    return [{ kind: "text", text: input }];
  }
  if (cursor < input.length) {
    const tail = input.slice(cursor);
    if (tail.trim().length > 0) {
      segments.push({ kind: "text", text: tail.trimStart() });
    }
  }
  return segments;
}
