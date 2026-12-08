import { micromark } from "micromark";
import { gfm, gfmHtml } from "micromark-extension-gfm";
import { sanitizeUri } from "micromark-util-sanitize-uri";

const ALLOWED_EXTERNAL_URL_RE = /^https?:\/\//i;
const DANGEROUS_SCHEME_RE = /^(?:javascript|vbscript|data|blob|about|ms-msdt|search-ms|smb|ftp|mailto|tel):/i;
const FILE_URI_LOCAL_RE = /^file:\/\/(?:localhost)?\//i;
const WINDOWS_DRIVE_RE = /^[A-Za-z]:[\\/]/;
const SCHEME_PREFIX_RE = /^([a-zA-Z][a-zA-Z0-9+.-]+):(.*)$/;
const LINE_COL_SUFFIX_RE = /^\d+(?::\d+)?(?:#.*)?$/;
const CONTROL_CHAR_RE = /[\u0000-\u001f\u007f]/;

export type MarkdownLinkTarget =
  | { readonly kind: "external"; readonly href: string }
  | { readonly kind: "local"; readonly path: string }
  | { readonly kind: "blocked" };

function decodeHtmlEntities(raw: string): string {
  return raw
    .replace(/&amp;/gi, "&")
    .replace(/&#x([0-9a-f]+);/gi, (_, hex) => String.fromCodePoint(parseInt(hex, 16)))
    .replace(/&#(\d+);/g, (_, dec) => String.fromCodePoint(parseInt(dec, 10)));
}

function escapeHtmlAttr(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/"/g, "&quot;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;");
}

export function isAllowedExternalUrl(url: string): boolean {
  const trimmed = url.trim();
  if (!trimmed || CONTROL_CHAR_RE.test(trimmed) || DANGEROUS_SCHEME_RE.test(trimmed)) return false;
  return ALLOWED_EXTERNAL_URL_RE.test(trimmed);
}

export function classifyMarkdownHref(rawHref: string): MarkdownLinkTarget {
  const entityDecoded = decodeHtmlEntities(rawHref).trim();
  if (!entityDecoded || CONTROL_CHAR_RE.test(entityDecoded)) {
    return { kind: "blocked" };
  }

  const schemeProbe = entityDecoded.replace(/[\u0000-\u001f\u007f\s]+/g, "");
  if (!schemeProbe || DANGEROUS_SCHEME_RE.test(schemeProbe)) {
    return { kind: "blocked" };
  }

  if (ALLOWED_EXTERNAL_URL_RE.test(schemeProbe)) {
    if (/\s/.test(entityDecoded)) return { kind: "blocked" };
    return { kind: "external", href: decodeHtmlEntities(sanitizeUri(entityDecoded)) };
  }

  if (/^file:/i.test(schemeProbe)) {
    if (!FILE_URI_LOCAL_RE.test(entityDecoded)) {
      return { kind: "blocked" };
    }
    return { kind: "local", path: entityDecoded };
  }

  // Reject protocol-relative / UNC network paths (prevents Windows NTLM leaks)
  if (
    entityDecoded.startsWith("//") ||
    entityDecoded.startsWith("\\\\") ||
    entityDecoded.startsWith("#") ||
    entityDecoded.startsWith("?")
  ) {
    return { kind: "blocked" };
  }

  if (WINDOWS_DRIVE_RE.test(entityDecoded)) {
    return { kind: "local", path: entityDecoded };
  }

  const schemeMatch = SCHEME_PREFIX_RE.exec(schemeProbe);
  if (schemeMatch) {
    const [, prefix, rest] = schemeMatch;
    const isFileWithLineNumber = prefix.includes(".") && LINE_COL_SUFFIX_RE.test(rest);
    if (!isFileWithLineNumber) {
      return { kind: "blocked" };
    }
  }

  return { kind: "local", path: entityDecoded };
}

export function sanitizeMarkdownHref(rawHref: string): string | null {
  const target = classifyMarkdownHref(rawHref);
  return target.kind === "external" ? target.href : null;
}

export type MarkdownSegment =
  | { readonly kind: "html"; readonly html: string }
  | { readonly kind: "code"; readonly lang: string; readonly code: string };

const FENCE_OPEN_RE = /^ {0,3}(`{3,}|~{3,})(.*)$/;

function parseFenceOpen(line: string): { char: "`" | "~"; length: number; lang: string } | null {
  const match = FENCE_OPEN_RE.exec(line);
  if (!match) return null;
  const marker = match[1];
  const info = match[2];
  const char = marker[0] === "~" ? "~" : "`";
  if (char === "`" && info.includes("`")) return null;
  return { char, length: marker.length, lang: info.trim().split(/\s+/)[0] ?? "" };
}

function isFenceClose(line: string, fenceChar: "`" | "~", fenceLength: number): boolean {
  const withoutIndent = line.replace(/^ {0,3}/, "");
  let count = 0;
  while (count < withoutIndent.length && withoutIndent[count] === fenceChar) {
    count += 1;
  }
  if (count < fenceLength) return false;
  return /^[ \t]*$/.test(withoutIndent.slice(count));
}

function sanitizeRenderedLinks(html: string): string {
  return html
    .replace(/<a\s+([^>]*?)href="([^"]*)"([^>]*)>/gi, (_full, before: string, href: string, after: string) => {
      const target = classifyMarkdownHref(href);
      if (target.kind === "external") {
        return `<a ${before}href="${escapeHtmlAttr(target.href)}" data-verity-link="external" target="_blank" rel="noopener noreferrer"${after}>`;
      }
      if (target.kind === "local") {
        const hasTitle = /\btitle=/i.test(before) || /\btitle=/i.test(after);
        const titleAttr = hasTitle ? "" : ` title="${escapeHtmlAttr(target.path)}"`;
        return `<a ${before}href="#" data-verity-link="local" data-verity-path="${escapeHtmlAttr(target.path)}"${titleAttr} class="pi-md-local-link"${after}>`;
      }
      return `<span class="pi-md-blocked-link">`;
    })
    .replace(/<span class="pi-md-blocked-link">([\s\S]*?)<\/a>/gi, '<span class="pi-md-blocked-link">$1</span>');
}

const IPV4_LOOPBACK_RE = /^127(?:\.(?:25[0-5]|2[0-4]\d|1?\d?\d)){3}$/;

function isAllowedImageSrc(rawSrc: string): string | null {
  const entityDecoded = decodeHtmlEntities(rawSrc).trim();
  if (!entityDecoded || CONTROL_CHAR_RE.test(entityDecoded) || /\s/.test(entityDecoded)) {
    return null;
  }
  const normalized = decodeHtmlEntities(sanitizeUri(entityDecoded));
  let parsed: URL;
  try {
    parsed = new URL(normalized);
  } catch {
    return null;
  }
  if (parsed.username || parsed.password) return null;
  if (parsed.protocol === "https:") {
    return normalized;
  }
  if (parsed.protocol === "http:") {
    const host = parsed.hostname.toLowerCase();
    if (host === "localhost" || host === "[::1]" || host === "::1" || IPV4_LOOPBACK_RE.test(host)) {
      return normalized;
    }
  }
  return null;
}

function sanitizeRenderedImages(html: string): string {
  return html.replace(/<img\b([^>]*)>/gi, (_full, attrs: string) => {
    const srcMatch = /\bsrc="([^"]*)"/i.exec(attrs);
    if (!srcMatch) return "";
    const allowedSrc = isAllowedImageSrc(srcMatch[1]);
    if (!allowedSrc) return "";
    const sanitizedAttrs = attrs.replace(/\bsrc="[^"]*"/i, `src="${escapeHtmlAttr(allowedSrc)}"`);
    return `<img${sanitizedAttrs}>`;
  });
}

function wrapRenderedTables(html: string): string {
  return html
    .replace(/<table>/g, '<div class="pi-md-table-wrap"><table class="pi-md-table">')
    .replace(/<\/table>/g, "</table></div>");
}

function renderGfmChunk(markdown: string): string {
  const rawHtml = micromark(markdown, {
    allowDangerousHtml: false,
    allowDangerousProtocol: true,
    extensions: [gfm()],
    htmlExtensions: [gfmHtml()],
  });
  return wrapRenderedTables(sanitizeRenderedImages(sanitizeRenderedLinks(rawHtml)));
}

const REF_DEF_START_RE = /^ {0,3}\[(?:[^\]\\]|\\.)+\]:(?:[ \t]*$|[ \t]+\S)/;
const REF_DEF_LABEL_ONLY_RE = /^ {0,3}\[(?:[^\]\\]|\\.)+\]:[ \t]*$/;
const REF_DEF_TITLE_LINE_RE = /^ {0,3}(?:"[^"]*"|'[^']*'|\([^)]*\))[ \t]*$/;

function extractReferenceDefinitions(lines: readonly string[]): string[] {
  const defs: string[] = [];
  let canStartDef = true;
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (line.trim().length === 0) {
      canStartDef = true;
      i += 1;
      continue;
    }
    if (canStartDef && REF_DEF_START_RE.test(line)) {
      const defLines = [line];
      let nextIdx = i + 1;
      if (REF_DEF_LABEL_ONLY_RE.test(line) && nextIdx < lines.length && lines[nextIdx].trim().length > 0) {
        defLines.push(lines[nextIdx]);
        nextIdx += 1;
      }
      if (nextIdx < lines.length && REF_DEF_TITLE_LINE_RE.test(lines[nextIdx])) {
        defLines.push(lines[nextIdx]);
        nextIdx += 1;
      }
      defs.push(defLines.join("\n"));
      canStartDef = true;
      i = nextIdx;
      continue;
    }
    canStartDef = false;
    i += 1;
  }
  return defs;
}

export function parseMarkdownSegments(source: string): readonly MarkdownSegment[] {
  if (!source) return [];
  const normalized = source.replace(/\r\n?/g, "\n");
  const lines = normalized.split("\n");
  type RawPart =
    | { readonly kind: "prose"; readonly lines: readonly string[] }
    | { readonly kind: "code"; readonly lang: string; readonly code: string };
  const parts: RawPart[] = [];
  let proseLines: string[] = [];

  const flushProse = () => {
    if (proseLines.length === 0) return;
    parts.push({ kind: "prose", lines: proseLines });
    proseLines = [];
  };

  let i = 0;
  while (i < lines.length) {
    const fence = parseFenceOpen(lines[i]);
    if (fence) {
      flushProse();
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length && !isFenceClose(lines[i], fence.char, fence.length)) {
        codeLines.push(lines[i]);
        i += 1;
      }
      if (i < lines.length) i += 1;
      parts.push({
        kind: "code",
        lang: fence.lang,
        code: codeLines.join("\n"),
      });
      continue;
    }
    proseLines.push(lines[i]);
    i += 1;
  }
  flushProse();

  const proseCount = parts.reduce((acc, part) => acc + (part.kind === "prose" ? 1 : 0), 0);
  const sharedRefDefs =
    proseCount > 1
      ? parts.flatMap((part) => (part.kind === "prose" ? extractReferenceDefinitions(part.lines) : []))
      : [];
  const refDefBlock = sharedRefDefs.length > 0 ? sharedRefDefs.join("\n") : "";

  const segments: MarkdownSegment[] = [];
  for (const part of parts) {
    if (part.kind === "code") {
      segments.push(part);
      continue;
    }
    const chunk = part.lines.join("\n");
    if (chunk.trim().length === 0) continue;
    const withDefs = refDefBlock ? `${chunk}\n\n${refDefBlock}` : chunk;
    const html = renderGfmChunk(withDefs);
    if (html.trim().length > 0) {
      segments.push({ kind: "html", html });
    }
  }
  return segments;
}

export function stripMarkdownToPlainText(markdown: string): string {
  if (!markdown) return "";
  return markdown
    .replace(/\r\n?/g, "\n")
    .replace(/```[\s\S]*?```/g, (block) =>
      block.replace(/^```[^\n]*\n?/, "").replace(/```$/, "")
    )
    .replace(/^ {0,3}#{1,6}\s+/gm, "")
    .replace(/^ {0,3}>\s?/gm, "")
    .replace(/^ {0,3}(?:[-*+]|\d+\.)\s+(?:\[[ xX]\]\s+)?/gm, "")
    .replace(/!\[([^\]]*)\]\([^)]+\)/g, "$1")
    .replace(/\[([^\]]+)\]\([^)]+\)/g, "$1")
    .replace(/`+([^`]+)`+/g, "$1")
    .replace(/(\*\*|__)(.*?)\1/g, "$2")
    .replace(/~~(.*?)~~/g, "$1")
    .replace(/(^|[\s(])([*_])([^\s*_](?:.*?[^\s*_])?)\2(?=[\s).,!?:;]|$)/g, "$1$3")
    .replace(/\\([\\`*_{}[\]()#+\-.!>~|])/g, "$1")
    .replace(/\s+/g, " ")
    .trim();
}

export function extractThinkingPreview(markdown: string): string {
  if (!markdown) return "";
  const lines = markdown
    .replace(/\r\n?/g, "\n")
    .replace(/^ {0,3}(?:`{3,}|~{3,})[^\n]*$/gm, "")
    .split("\n");
  const parts: string[] = [];
  for (const rawLine of lines) {
    const cleaned = stripMarkdownToPlainText(rawLine);
    if (!cleaned) continue;
    if (parts[parts.length - 1] !== cleaned) {
      parts.push(cleaned);
    }
  }
  return parts.join(" · ");
}
