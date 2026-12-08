export type SyntaxLang = "rust" | "ts" | "lean" | "json" | "bash" | "plain";
export type TokenKind = "plain" | "keyword" | "string" | "comment" | "number" | "type" | "property";

export interface CodeToken {
  readonly kind: TokenKind;
  readonly text: string;
}

const LANG_ALIASES: Record<string, SyntaxLang> = {
  rust: "rust", rs: "rust",
  ts: "ts", tsx: "ts", typescript: "ts", js: "ts", jsx: "ts", javascript: "ts",
  lean: "lean", lean4: "lean",
  json: "json", jsonc: "json",
  bash: "bash", sh: "bash", shell: "bash", zsh: "bash",
};

function normalizeLang(raw: string): SyntaxLang {
  return LANG_ALIASES[raw.trim().toLowerCase()] ?? "plain";
}

interface TokenRule {
  readonly kind: TokenKind;
  readonly pattern: string;
}

const LANGUAGE_RULES: Record<Exclude<SyntaxLang, "plain">, readonly TokenRule[]> = {
  rust: [
    { kind: "comment", pattern: "//[^\\n]*|/\\*[\\s\\S]*?\\*/" },
    {
      kind: "string",
      pattern:
        'b?r(?<rawHashes>#*)"[\\s\\S]*?"\\k<rawHashes>|"(?:\\\\.|[^"\\\\])*"|\'(?:\\\\.|[^\'\\\\])\'',
    },
    { kind: "property", pattern: "#!?\\[[^\\]]*\\]" },
    {
      kind: "keyword",
      pattern:
        "\\b(?:as|async|await|break|const|continue|crate|dyn|else|enum|extern|false|fn|for|if|impl|in|let|loop|match|mod|move|mut|pub|ref|return|self|Self|static|struct|super|trait|true|type|unsafe|use|where|while)\\b",
    },
    {
      kind: "type",
      pattern:
        "\\b(?:bool|char|f32|f64|i8|i16|i32|i64|i128|isize|str|u8|u16|u32|u64|u128|usize|String|Vec|Option|Result|Box|Arc|Rc|HashMap|HashSet|PathBuf|Path|[A-Z][A-Za-z0-9_]*)\\b",
    },
    {
      kind: "number",
      pattern:
        "\\b(?:0x[0-9a-fA-F_]+|0b[01_]+|0o[0-7_]+|\\d[\\d_]*(?:\\.\\d[\\d_]*)?(?:[uif](?:8|16|32|64|128|size))?)\\b",
    },
  ],
  ts: [
    { kind: "comment", pattern: "//[^\\n]*|/\\*[\\s\\S]*?\\*/" },
    { kind: "string", pattern: "`(?:\\\\.|[^`\\\\])*`|\"(?:\\\\.|[^\"\\\\])*\"|'(?:\\\\.|[^'\\\\])*'" },
    {
      kind: "keyword",
      pattern:
        "\\b(?:as|async|await|break|case|catch|class|const|continue|default|delete|do|else|enum|export|extends|false|finally|for|from|function|if|implements|import|in|instanceof|interface|keyof|let|new|null|of|readonly|return|satisfies|static|super|switch|this|throw|true|try|type|typeof|undefined|var|void|while|yield)\\b",
    },
    {
      kind: "type",
      pattern:
        "\\b(?:string|number|boolean|unknown|never|any|bigint|symbol|object|Promise|Record|Array|ReadonlyArray|Partial|Pick|Omit|Map|Set|[A-Z][A-Za-z0-9_]*)\\b",
    },
    { kind: "number", pattern: "\\b(?:0x[0-9a-fA-F_]+|\\d[\\d_]*(?:\\.\\d[\\d_]*)?n?)\\b" },
  ],
  lean: [
    { kind: "comment", pattern: "--[^\\n]*|/-[\\s\\S]*?-/" },
    { kind: "string", pattern: '"(?:\\\\.|[^"\\\\])*"' },
    {
      kind: "keyword",
      pattern:
        "\\b(?:abbrev|apply|axiom|by|calc|cases|class|decide|def|deriving|do|else|end|exact|example|exists|false|forall|fun|have|if|import|in|induction|inductive|instance|intro|intros|lemma|let|match|namespace|noncomputable|omega|open|private|protected|rfl|rw|section|set_option|show|simp|sorry|structure|then|theorem|true|variable|where|with)\\b",
    },
    {
      kind: "type",
      pattern: "\\b(?:Prop|Type|Sort|Nat|Int|Bool|String|Char|List|Array|Option|Fin|Unit|Empty|[A-Z][A-Za-z0-9_]*)\\b",
    },
    { kind: "number", pattern: "\\b\\d+(?:\\.\\d+)?\\b" },
  ],
  json: [
    { kind: "comment", pattern: "//[^\\n]*" },
    { kind: "property", pattern: '"(?:\\\\.|[^"\\\\])*"(?=\\s*:)' },
    { kind: "string", pattern: '"(?:\\\\.|[^"\\\\])*"' },
    { kind: "keyword", pattern: "\\b(?:true|false|null)\\b" },
    { kind: "number", pattern: "-?\\b\\d+(?:\\.\\d+)?(?:[eE][+-]?\\d+)?\\b" },
  ],
  bash: [
    { kind: "comment", pattern: "#[^\\n]*" },
    { kind: "string", pattern: '"(?:\\\\.|[^"\\\\])*"|\'[^\']*\'' },
    { kind: "property", pattern: "\\$\\{[^}]+\\}|\\$[A-Za-z_][A-Za-z0-9_]*|--?[A-Za-z][A-Za-z0-9_-]*" },
    {
      kind: "keyword",
      pattern:
        "\\b(?:case|cd|do|done|echo|elif|else|esac|exit|export|false|fi|for|function|if|in|local|return|set|then|true|unset|while)\\b",
    },
    { kind: "number", pattern: "\\b\\d+\\b" },
  ],
};

interface CompiledRule {
  readonly kind: TokenKind;
  readonly groupIndex: number;
}

interface CompiledLanguage {
  readonly regex: RegExp;
  readonly rules: readonly CompiledRule[];
}

function countCaptureGroups(pattern: string): number {
  const probe = new RegExp(`(?:${pattern})|`).exec("");
  return probe ? probe.length - 1 : 0;
}

function compileLanguage(rules: readonly TokenRule[]): CompiledLanguage {
  const compiledRules: CompiledRule[] = [];
  let nextGroupIndex = 1;
  for (const rule of rules) {
    compiledRules.push({ kind: rule.kind, groupIndex: nextGroupIndex });
    nextGroupIndex += 1 + countCaptureGroups(rule.pattern);
  }
  const regex = new RegExp(rules.map((rule) => `(${rule.pattern})`).join("|"), "g");
  return { regex, rules: compiledRules };
}

const COMPILED_LANGUAGES: Record<Exclude<SyntaxLang, "plain">, CompiledLanguage> = {
  rust: compileLanguage(LANGUAGE_RULES.rust),
  ts: compileLanguage(LANGUAGE_RULES.ts),
  lean: compileLanguage(LANGUAGE_RULES.lean),
  json: compileLanguage(LANGUAGE_RULES.json),
  bash: compileLanguage(LANGUAGE_RULES.bash),
};

export function tokenizeCode(code: string, rawLang: string): readonly CodeToken[] {
  const lang = normalizeLang(rawLang);
  if (lang === "plain" || code.length === 0) {
    return [{ kind: "plain", text: code }];
  }

  const compiled = COMPILED_LANGUAGES[lang];
  const { regex, rules } = compiled;
  regex.lastIndex = 0;

  const tokens: CodeToken[] = [];
  let lastIndex = 0;
  let match = regex.exec(code);

  while (match !== null) {
    if (match.index > lastIndex) {
      tokens.push({ kind: "plain", text: code.slice(lastIndex, match.index) });
    }
    let matchedKind: TokenKind = "plain";
    for (let i = 0; i < rules.length; i += 1) {
      if (match[rules[i].groupIndex] !== undefined) {
        matchedKind = rules[i].kind;
        break;
      }
    }
    tokens.push({ kind: matchedKind, text: match[0] });
    lastIndex = match.index + match[0].length;
    if (match[0].length === 0) {
      regex.lastIndex += 1;
    }
    match = regex.exec(code);
  }

  regex.lastIndex = 0;

  if (lastIndex < code.length) {
    tokens.push({ kind: "plain", text: code.slice(lastIndex) });
  }
  return tokens;
}
