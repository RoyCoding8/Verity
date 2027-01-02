use super::{
    is_ident_byte, is_rust_ascii_ws, match_char_literal, push_char_at, skip_ws, starts_with_ident,
    utf8_char_width,
};
use crate::verdict::{HygieneReport, HygieneViolation};
use std::collections::BTreeSet;

pub fn match_rust_raw_string_start(bytes: &[u8], pos: usize) -> Option<(usize, usize)> {
    if pos > 0 && is_ident_byte(bytes[pos - 1]) {
        return None;
    }
    let mut i = pos;
    if matches!(bytes.get(i), Some(b'b' | b'c')) {
        i += 1;
    }
    if bytes.get(i) != Some(&b'r') {
        return None;
    }
    i += 1;
    let mut hashes = 0usize;
    while bytes.get(i) == Some(&b'#') {
        hashes += 1;
        i += 1;
    }
    if bytes.get(i) == Some(&b'"') {
        Some((i + 1, hashes))
    } else {
        None
    }
}

pub fn find_rust_raw_string_end(
    bytes: &[u8],
    content_start: usize,
    hashes: usize,
) -> Option<usize> {
    let mut i = content_start;
    let len = bytes.len();
    while i < len {
        if bytes[i] == b'"' {
            let mut matched = 0usize;
            while matched < hashes && bytes.get(i + 1 + matched) == Some(&b'#') {
                matched += 1;
            }
            if matched == hashes {
                return Some(i + 1 + hashes);
            }
        }
        i += 1;
    }
    None
}

pub fn find_rust_string_end(bytes: &[u8], pos: usize) -> usize {
    let mut i = pos + 1;
    let len = bytes.len();
    while i < len {
        if bytes[i] == b'\\' {
            i = (i + 2).min(len);
        } else if bytes[i] == b'"' {
            return i + 1;
        } else {
            i += 1;
        }
    }
    len
}

pub fn match_rust_char_literal(bytes: &[u8], pos: usize) -> Option<usize> {
    match_char_literal(bytes, pos, false, 14)
}

pub fn skip_rust_literal(bytes: &[u8], pos: usize) -> Option<usize> {
    if let Some((content_start, hashes)) = match_rust_raw_string_start(bytes, pos) {
        return Some(find_rust_raw_string_end(bytes, content_start, hashes).unwrap_or(bytes.len()));
    }
    if bytes.get(pos) == Some(&b'"') {
        return Some(find_rust_string_end(bytes, pos));
    }
    match_rust_char_literal(bytes, pos)
}

pub fn parse_rust_string_literal(source: &str, pos: usize) -> Option<(String, usize)> {
    let bytes = source.as_bytes();
    if let Some((content_start, hashes)) = match_rust_raw_string_start(bytes, pos) {
        let end = find_rust_raw_string_end(bytes, content_start, hashes)?;
        let content_end = end - (1 + hashes);
        return Some((source[content_start..content_end].to_string(), end));
    }

    if bytes.get(pos) != Some(&b'"') {
        return None;
    }
    let mut i = pos + 1;
    let len = bytes.len();
    let mut out = String::with_capacity(len.saturating_sub(i));
    while i < len {
        if bytes[i] == b'\\' {
            i += 1;
            if i >= len {
                return None;
            }
            match bytes[i] {
                b'n' => {
                    out.push('\n');
                    i += 1;
                }
                b'r' => {
                    out.push('\r');
                    i += 1;
                }
                b't' => {
                    out.push('\t');
                    i += 1;
                }
                b'0' => {
                    out.push('\0');
                    i += 1;
                }
                b'\\' => {
                    out.push('\\');
                    i += 1;
                }
                b'"' => {
                    out.push('"');
                    i += 1;
                }
                b'\'' => {
                    out.push('\'');
                    i += 1;
                }
                b'x' => {
                    let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
                    let value = u8::from_str_radix(hex, 16).ok()?;
                    if value > 0x7f {
                        return None;
                    }
                    out.push(value as char);
                    i += 3;
                }
                b'u' => {
                    if bytes.get(i + 1) != Some(&b'{') {
                        return None;
                    }
                    let start = i + 2;
                    let mut end = start;
                    while end < len && bytes[end] != b'}' {
                        end += 1;
                    }
                    if end >= len || end == start {
                        return None;
                    }
                    let raw_hex = &bytes[start..end];
                    if !raw_hex[0].is_ascii_hexdigit()
                        || !raw_hex.iter().all(|b| b.is_ascii_hexdigit() || *b == b'_')
                    {
                        return None;
                    }
                    let hex: String = raw_hex
                        .iter()
                        .filter(|b| **b != b'_')
                        .map(|b| *b as char)
                        .collect();
                    if hex.is_empty() || hex.len() > 6 {
                        return None;
                    }
                    let code = u32::from_str_radix(&hex, 16).ok()?;
                    let ch = char::from_u32(code)?;
                    out.push(ch);
                    i = end + 1;
                }
                _ => return None,
            }
        } else if bytes[i] == b'"' {
            return Some((out, i + 1));
        } else {
            i = push_char_at(source, i, &mut out);
        }
    }
    None
}

#[derive(Clone, Copy)]
enum RustScanState {
    Code,
    LineComment,
    BlockComment(usize),
    StringLit,
    RawStringLit(usize),
}

pub fn strip_rust_source(source: &str, strip_literals: bool) -> String {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = String::with_capacity(len + 2);
    let mut state = RustScanState::Code;

    while i < len {
        match state {
            RustScanState::LineComment => {
                if bytes[i] == b'\n' {
                    out.push('\n');
                    state = RustScanState::Code;
                }
                i += 1;
            }
            RustScanState::BlockComment(depth) => {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    state = RustScanState::BlockComment(depth + 1);
                    i += 2;
                } else if bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/') {
                    if depth == 1 {
                        out.push(' ');
                        state = RustScanState::Code;
                    } else {
                        state = RustScanState::BlockComment(depth - 1);
                    }
                    i += 2;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            RustScanState::StringLit => {
                if bytes[i] == b'\\' {
                    if !strip_literals {
                        out.push('\\');
                    }
                    i += 1;
                    if i < len {
                        if bytes[i] == b'\n' {
                            out.push('\n');
                            i += 1;
                        } else if !strip_literals {
                            i = push_char_at(source, i, &mut out);
                        } else {
                            i += 1;
                        }
                    }
                } else if bytes[i] == b'"' {
                    out.push(if strip_literals { ' ' } else { '"' });
                    state = RustScanState::Code;
                    i += 1;
                } else if bytes[i] == b'\n' {
                    out.push('\n');
                    i += 1;
                } else if strip_literals {
                    i += 1;
                } else {
                    i = push_char_at(source, i, &mut out);
                }
            }
            RustScanState::RawStringLit(hashes) => {
                if bytes[i] == b'"' {
                    let mut matched = 0usize;
                    while matched < hashes && bytes.get(i + 1 + matched) == Some(&b'#') {
                        matched += 1;
                    }
                    if matched == hashes {
                        if strip_literals {
                            out.push(' ');
                        } else {
                            out.push_str(&source[i..i + 1 + hashes]);
                        }
                        state = RustScanState::Code;
                        i += 1 + hashes;
                        continue;
                    }
                }
                if bytes[i] == b'\n' {
                    out.push('\n');
                    i += 1;
                } else if strip_literals {
                    i += 1;
                } else {
                    i = push_char_at(source, i, &mut out);
                }
            }
            RustScanState::Code => {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/') {
                    out.push(' ');
                    state = RustScanState::LineComment;
                    i += 2;
                } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'*') {
                    out.push(' ');
                    state = RustScanState::BlockComment(1);
                    i += 2;
                } else if let Some((content_start, hashes)) = match_rust_raw_string_start(bytes, i)
                {
                    if strip_literals {
                        out.push(' ');
                    } else {
                        out.push_str(&source[i..content_start]);
                    }
                    state = RustScanState::RawStringLit(hashes);
                    i = content_start;
                } else if bytes[i] == b'"' {
                    if strip_literals {
                        out.push(' ');
                    } else {
                        out.push('"');
                    }
                    state = RustScanState::StringLit;
                    i += 1;
                } else if let Some(after_char) = match_rust_char_literal(bytes, i) {
                    if strip_literals {
                        out.push(' ');
                    } else {
                        out.push_str(&source[i..after_char]);
                    }
                    i = after_char;
                } else {
                    i = push_char_at(source, i, &mut out);
                }
            }
        }
    }

    out
}

pub(super) fn for_each_rust_token<'a>(stripped: &'a str, mut emit: impl FnMut(&'a str, usize)) {
    let bytes = stripped.as_bytes();
    let len = bytes.len();
    let mut line_no = 1usize;
    let mut i = 0usize;
    let mut word_start: Option<usize> = None;

    let flush = |word_start: &mut Option<usize>,
                 end: usize,
                 line_no: usize,
                 emit: &mut dyn FnMut(&'a str, usize)| {
        if let Some(start) = word_start.take() {
            let slice = &stripped[start..end];
            let token = match slice.strip_prefix("r#") {
                Some(ident) if !matches!(ident, "use" | "as" | "self") => ident,
                _ => slice,
            };
            emit(token, line_no);
        }
    };

    while i < len {
        let b = bytes[i];
        if is_rust_ascii_ws(b) {
            flush(&mut word_start, i, line_no, &mut emit);
            if b == b'\n' {
                line_no += 1;
            }
            i += 1;
            continue;
        }
        if word_start.is_none()
            && b == b'r'
            && i + 2 < len
            && bytes[i + 1] == b'#'
            && is_ident_byte(bytes[i + 2])
        {
            word_start = Some(i);
            i += 3;
            continue;
        }
        if is_ident_byte(b) {
            if word_start.is_none() {
                word_start = Some(i);
            }
            i += 1;
            continue;
        }
        if b < 0x80 {
            flush(&mut word_start, i, line_no, &mut emit);
            emit(&stripped[i..i + 1], line_no);
            i += 1;
            continue;
        }
        let Some(ch) = stripped[i..].chars().next() else {
            break;
        };
        let w = ch.len_utf8();
        if matches!(
            ch,
            '\u{0085}' | '\u{200E}' | '\u{200F}' | '\u{2028}' | '\u{2029}'
        ) {
            flush(&mut word_start, i, line_no, &mut emit);
            i += w;
            continue;
        }
        if word_start.is_none() {
            word_start = Some(i);
        }
        i += w;
    }
    flush(&mut word_start, len, line_no, &mut emit);
}

pub fn rust_tokens_from_stripped(stripped: &str) -> Vec<(&str, usize)> {
    let mut tokens = Vec::with_capacity(stripped.len() + 1);
    for_each_rust_token(stripped, |token, line_no| tokens.push((token, line_no)));
    tokens
}

pub fn extract_rust_include_paths(source: &str) -> Vec<String> {
    let stripped = strip_rust_source(source, false);
    let bytes = stripped.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut paths = Vec::new();

    while i < len {
        if let Some(next_i) = skip_rust_literal(bytes, i) {
            i = next_i;
            continue;
        }
        if starts_with_ident(bytes, i, b"include") {
            let mut j = skip_ws(bytes, i + 7);
            if bytes.get(j) == Some(&b'!') {
                j = skip_ws(bytes, j + 1);
                if matches!(bytes.get(j), Some(b'(' | b'[' | b'{')) {
                    j = skip_ws(bytes, j + 1);
                    if let Some((path, next_i)) = parse_rust_string_literal(&stripped, j) {
                        paths.push(path);
                        i = next_i;
                        continue;
                    }
                }
            }
        }
        i += utf8_char_width(bytes[i]).min(len - i);
    }

    paths
}

fn kani_namespaces<'a>(tokens: &[(&'a str, usize)]) -> BTreeSet<&'a str> {
    let mut namespaces = BTreeSet::from(["kani"]);
    loop {
        let previous = namespaces.len();
        for triple in tokens.windows(3) {
            if namespaces.contains(triple[0].0) && triple[1].0 == "as" {
                namespaces.insert(triple[2].0);
            }
        }
        for statement in tokens.split(|(token, _)| *token == ";") {
            if statement.iter().any(|(token, _)| *token == "use")
                && statement
                    .iter()
                    .any(|(token, _)| namespaces.contains(*token))
            {
                for triple in statement.windows(3) {
                    if triple[0].0 == "self" && triple[1].0 == "as" {
                        namespaces.insert(triple[2].0);
                    }
                }
            }
        }
        if namespaces.len() == previous {
            break;
        }
    }
    namespaces
}

fn kani_assumption_lines(tokens: &[(&str, usize)]) -> (BTreeSet<usize>, BTreeSet<usize>) {
    let namespaces = kani_namespaces(tokens);
    let mut aliases = BTreeSet::new();
    let mut imports = BTreeSet::new();
    for statement in tokens.split(|(token, _)| *token == ";") {
        let Some(start) = statement.iter().position(|(token, _)| *token == "use") else {
            continue;
        };
        let import = &statement[start + 1..];
        if !import.iter().any(|(token, _)| namespaces.contains(*token)) {
            continue;
        }
        let has_glob = import.iter().any(|(token, _)| *token == "*");
        let has_assume = import.iter().any(|(token, _)| *token == "assume");
        let has_any_where = import.iter().any(|(token, _)| *token == "any_where");
        if has_glob || has_assume || has_any_where {
            imports.insert(statement[start].1);
            if has_glob || has_assume {
                aliases.insert("assume");
            }
            if has_glob || has_any_where {
                aliases.insert("any_where");
            }
            for triple in import.windows(3) {
                if (triple[0].0 == "assume" || triple[0].0 == "any_where") && triple[1].0 == "as" {
                    aliases.insert(triple[2].0);
                }
            }
        }
    }
    let mut lines = BTreeSet::new();
    let mut in_import = false;
    for (index, (token, line)) in tokens.iter().enumerate() {
        if *token == "use" {
            in_import = true;
        }
        if *token == ";" {
            in_import = false;
        }
        let qualified = (*token == "assume" || *token == "any_where")
            && index >= 3
            && tokens[index - 1].0 == ":"
            && tokens[index - 2].0 == ":"
            && namespaces.contains(tokens[index - 3].0);
        if (qualified || aliases.contains(*token)) && !in_import {
            lines.insert(*line);
        }
    }
    (lines, imports)
}

pub fn hygiene_lint_rust(rel_path: &str, source: &str) -> HygieneReport {
    let mut violations = Vec::new();
    let stripped = strip_rust_source(source, true);
    let uncommented = strip_rust_source(source, false);
    let tokens = rust_tokens_from_stripped(&stripped);
    let namespaces = kani_namespaces(&tokens);
    let (assumption_lines, assumption_imports) = kani_assumption_lines(&tokens);
    let attribute_lines = |attribute: &str| -> BTreeSet<usize> {
        tokens
            .windows(4)
            .filter(|part| {
                namespaces.contains(part[0].0)
                    && part[1].0 == ":"
                    && part[2].0 == ":"
                    && part[3].0 == attribute
            })
            .map(|part| part[0].1)
            .chain(
                tokens
                    .split(|(token, _)| *token == ";")
                    .filter_map(|statement| {
                        let start = statement.iter().position(|(token, _)| *token == "use")?;
                        let import = &statement[start + 1..];
                        (import.iter().any(|(token, _)| namespaces.contains(*token))
                            && import.iter().any(|(token, _)| *token == attribute))
                        .then_some(statement[start].1)
                    }),
            )
            .collect()
    };
    let stub_lines = attribute_lines("stub");
    let panic_lines = attribute_lines("should_panic");
    for (idx, code) in uncommented.lines().enumerate() {
        let line_no = idx + 1;
        if assumption_imports.contains(&line_no) {
            violations.push(HygieneViolation {
                rule: "no-kani-assume-import".into(),
                path: rel_path.into(),
                line: line_no,
                detail: "Kani assumption imports/reexports are unsupported; use fully qualified calls in main-owned artifacts".into(),
            });
        }
        if stub_lines.contains(&line_no) {
            violations.push(HygieneViolation {
                rule: "no-kani-stub".to_string(),
                path: rel_path.to_string(),
                line: line_no,
                detail: "kani::stub mocks out real implementation logic".to_string(),
            });
        }
        if panic_lines.contains(&line_no) {
            violations.push(HygieneViolation {
                rule: "no-should-panic".to_string(),
                path: rel_path.to_string(),
                line: line_no,
                detail: "kani::should_panic weakens proof obligations".to_string(),
            });
        }
        if code.contains("no-unwinding-assertions") {
            violations.push(HygieneViolation {
                rule: "require-unwinding-assertions".to_string(),
                path: rel_path.to_string(),
                line: line_no,
                detail: "disabling unwinding assertions allows vacuous loop bounds".to_string(),
            });
        }
        if assumption_lines.contains(&line_no) {
            violations.push(HygieneViolation {
                rule: "unreviewed-kani-assume".to_string(),
                path: rel_path.to_string(),
                line: line_no,
                detail:
                    "kani::assume requires a frozen main-owned assumption; comments cannot authorize it"
                        .to_string(),
            });
        }
    }
    HygieneReport { violations }
}

const BANNED_WORKER_CFGS: &[&str] = &[
    "verus_keep_ghost",
    "verus_keep_ghost_body",
    "verus_only",
    "kani",
];

fn worker_cfg_open(
    tokens: &[(&str, usize)],
    i: usize,
) -> Option<(usize, &'static str, &'static str)> {
    let at = |k: usize, want: &str| tokens.get(k).is_some_and(|(t, _)| *t == want);
    if tokens[i].0 == "#" {
        let bracket = if at(i + 1, "!") { i + 2 } else { i + 1 };
        if !at(bracket, "[") || !(at(bracket + 1, "cfg") || at(bracket + 1, "cfg_attr")) {
            return None;
        }
        let open = bracket + 2;
        return at(open, "(").then_some((open, "(", ")"));
    }
    if tokens[i].0 == "cfg" && at(i + 1, "!") {
        let open = i + 2;
        return match tokens.get(open).map(|(t, _)| *t) {
            Some("(") => Some((open, "(", ")")),
            Some("[") => Some((open, "[", "]")),
            Some("{") => Some((open, "{", "}")),
            _ => None,
        };
    }
    None
}

/// Reject checker-specific predicates in `cfg`, `cfg_attr`, and `cfg!` in worker-editable files.
pub fn hygiene_lint_worker_cfg(rel_path: &str, source: &str) -> HygieneReport {
    let stripped = strip_rust_source(source, true);
    let tokens = rust_tokens_from_stripped(&stripped);
    let mut violations = Vec::new();
    for w in tokens.windows(4) {
        if w[0].0 == "$"
            && w[1]
                .0
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
            && w[1].0.bytes().all(is_ident_byte)
            && w[2].0 == "!"
            && matches!(w[3].0, "(" | "[" | "{")
        {
            violations.push(HygieneViolation {
                rule: "no-worker-checker-cfg".into(),
                path: rel_path.into(),
                line: w[0].1,
                detail: "worker-editable files must not invoke macro metavariables".into(),
            });
        }
    }
    let mut i = 0usize;

    while i < tokens.len() {
        let Some((open, open_delim, close_delim)) = worker_cfg_open(&tokens, i) else {
            i += 1;
            continue;
        };
        let mut depth = 1usize;
        let mut j = open + 1;
        while j < tokens.len() && depth > 0 {
            let (tok, line) = tokens[j];
            match tok {
                t if t == open_delim => depth += 1,
                t if t == close_delim => depth -= 1,
                "$" => {
                    violations.push(HygieneViolation {
                        rule: "no-worker-checker-cfg".into(),
                        path: rel_path.into(),
                        line,
                        detail: "worker-editable files must not use macro metavariables in cfg predicates".into(),
                    });
                }
                _ if BANNED_WORKER_CFGS.contains(&tok) => {
                    violations.push(HygieneViolation {
                        rule: "no-worker-checker-cfg".into(),
                        path: rel_path.into(),
                        line,
                        detail: format!(
                            "worker-editable files must not diverge on checker cfg `{tok}`"
                        ),
                    });
                }
                _ => {}
            }
            j += 1;
        }
        i = j;
    }

    for statement in tokens.split(|(t, _)| *t == ";") {
        if let Some(use_idx) = statement.iter().position(|(t, _)| *t == "use") {
            let prefix = &statement[..use_idx];
            let is_pub = prefix.iter().any(|(t, _)| *t == "pub");
            let import = &statement[use_idx + 1..];
            for (pos, &(tok, line)) in import.iter().enumerate() {
                if (tok == "cfg" || tok == "cfg_attr")
                    && import.get(pos + 1).map(|(t, _)| *t) != Some(":")
                {
                    violations.push(HygieneViolation {
                        rule: "no-worker-cfg-alias".into(),
                        path: rel_path.into(),
                        line,
                        detail: format!(
                            "worker-editable files must not import or alias `{tok}`"
                        ),
                    });
                }
            }
            let mentions_kani = import.iter().any(|(t, _)| *t == "kani");
            if mentions_kani {
                let line = statement[use_idx].1;
                if is_pub {
                    violations.push(HygieneViolation {
                        rule: "no-worker-kani-reexport".into(),
                        path: rel_path.into(),
                        line,
                        detail: "worker-editable files must not re-export `kani`".into(),
                    });
                }
                let has_kani_alias = import.windows(2).any(|w| w[0].0 == "kani" && w[1].0 == "as")
                    || import.windows(2).any(|w| w[0].0 == "self" && w[1].0 == "as");
                if has_kani_alias {
                    violations.push(HygieneViolation {
                        rule: "no-worker-kani-alias".into(),
                        path: rel_path.into(),
                        line,
                        detail: "worker-editable files must not alias the `kani` namespace".into(),
                    });
                }
            }
        } else if let Some(ec_idx) = statement.iter().position(|(t, _)| *t == "extern") {
            let is_pub = statement[..ec_idx].iter().any(|(t, _)| *t == "pub");
            let rest = &statement[ec_idx + 1..];
            if rest.first().map(|(t, _)| *t) == Some("crate")
                && rest.get(1).map(|(t, _)| *t) == Some("kani")
                && (is_pub || rest.iter().any(|(t, _)| *t == "as"))
            {
                violations.push(HygieneViolation {
                    rule: "no-worker-kani-alias".into(),
                    path: rel_path.into(),
                    line: statement[ec_idx].1,
                    detail: "worker-editable files must not alias or re-export `kani`".into(),
                });
            }
        }
    }

    HygieneReport { violations }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kani_any_where_is_blocked_like_assume() {
        for (src, expected_rule) in [
            (
                "fn h() { let _ = kani::any_where(|x: u8| x < 3); }",
                Some("unreviewed-kani-assume"),
            ),
            (
                "fn h() { let _ = kani::\nany_where(|x: u8| x < 3); }",
                Some("unreviewed-kani-assume"),
            ),
            (
                "use kani::any_where;\nfn h() { let _ = any_where(|x: u8| x < 3); }",
                Some("no-kani-assume-import"),
            ),
            (
                "use kani::any_where as pick;\nfn h() { let _ = pick(|x: u8| x < 3); }",
                Some("unreviewed-kani-assume"),
            ),
            (
                "use kani::*;\nfn h() { let _ = any_where(|x: u8| x < 3); }",
                Some("no-kani-assume-import"),
            ),
            (
                "use kani as k;\nfn h() { let _ = k::any_where(|x: u8| x < 3); }",
                Some("unreviewed-kani-assume"),
            ),
            (
                "use kani::assume;\nfn h() { let _ = local::any_where(1); }",
                None,
            ),
        ] {
            let report = hygiene_lint_rust("proof.rs", src);
            match expected_rule {
                Some(rule) => assert!(
                    report.violations.iter().any(|v| v.rule == rule),
                    "expected {rule} for {src:?}, got {report:?}"
                ),
                None => assert!(
                    report
                        .violations
                        .iter()
                        .all(|v| v.rule != "unreviewed-kani-assume"),
                    "unexpected unreviewed-kani-assume for {src:?}, got {report:?}"
                ),
            }
        }
    }

    #[test]
    fn worker_cfg_lint_rejects_checker_cfgs_in_attributes_and_cfg_macro() {
        for (src, should_reject) in [
            ("#[cfg(verus_only)] fn f() {}", true),
            ("#![cfg(verus_keep_ghost)]", true),
            (
                "#[cfg(all(not(verus_keep_ghost_body), test))] fn f() {}",
                true,
            ),
            ("#[cfg_attr(kani, kani::proof)] fn f() {}", true),
            (
                "fn f() -> u8 { if cfg!(verus_keep_ghost) { 1 } else { 2 } }",
                true,
            ),
            ("fn f() -> bool { cfg!(all(test, not(kani))) }", true),
            ("fn f() -> bool { cfg ! ( verus_only ) }", true),
            ("fn f() -> bool { cfg!{ verus_keep_ghost } }", true),
            ("fn f() -> bool { cfg![kani] }", true),
            ("fn f() -> bool { std::cfg!(verus_only) }", true),
            ("#[cfg(feature = \"verus_only\")] fn f() {}", false),
            ("fn f() -> bool { cfg!(feature = \"kani\") }", false),
            ("fn f() -> bool { cfg!(kani_helper) }", false),
            ("fn f() { let cfg = 1; let _ = cfg; }", false),
            ("// #[cfg(verus_only)]\nfn f() { let kani = 1; }", false),
            ("#[cfg(kani_helper)] fn f() {}", false),
            ("#[cfg(test)] mod tests {}", false),
            ("use std::cfg;\nfn f() -> bool { cfg!(kani) }", true),
            ("use core::cfg as configured;\nfn f() -> bool { configured!(kani) }", true),
            ("use std::{cfg as c, path::Path};", true),
            ("use std::cfg_attr as ca;", true),
            ("use kani as k;", true),
            ("use ::kani as k;", true),
            ("pub use kani;", true),
            ("pub use ::kani::assume;", true),
            ("use kani::{self as k};", true),
            ("extern crate kani as k;", true),
            ("pub extern crate kani;", true),
            ("use my_mod::cfg::Helper;", false),
            ("fn f() { let _ = kani::any(); }", false),
            ("macro_rules! m { ($x:ident) => { fn f() -> bool { cfg!($x) } } }", true),
            ("macro_rules! m { ($x:ident) => { #[cfg($x)] fn f() {} } }", true),
            ("macro_rules! call { ($m:ident) => { $m!(kani) } }", true),
            ("macro_rules! call { ($m:ident) => { $m![kani] } }", true),
            ("macro_rules! call { ($m:ident) => { $m!{kani} } }", true),
            ("macro_rules! add { ($x:expr) => { $x + 1 } }", false),
            ("#\x0b[cfg(verus_only)] fn f() {}", true),
            ("fn f() -> bool { cfg\x0b!(kani) }", true),
            ("#[cfg(all(\u{200E}kani\u{200E}))]\nfn f() {}", true),
        ] {
            let report = hygiene_lint_worker_cfg("worker.rs", src);
            assert_eq!(
                !report.is_clean(),
                should_reject,
                "src={src:?}, report={report:?}"
            );
        }
        assert_eq!(
            parse_rust_string_literal(r#""a\0b\x41\u{200E}c""#, 0),
            Some(("a\0bA\u{200E}c".to_string(), 19))
        );
        assert_eq!(
            parse_rust_string_literal(r#""\u{6_1}.inc""#, 0),
            Some(("a.inc".to_string(), 13))
        );
        assert_eq!(
            parse_rust_string_literal(r#""\u{0_0_0_0_6_1}.inc""#, 0),
            Some(("a.inc".to_string(), 21))
        );
        assert_eq!(parse_rust_string_literal(r#""\u{_61}""#, 0), None);
        assert_eq!(parse_rust_string_literal(r#""\u{1_234_567}""#, 0), None);
        assert_eq!(
            extract_rust_include_paths(r#"include!("\u{6_1}.inc");"#),
            vec!["a.inc".to_string()]
        );
        assert_eq!(parse_rust_string_literal(r#""\q""#, 0), None);
        assert_eq!(parse_rust_string_literal(r#""\xGG""#, 0), None);
        assert_eq!(parse_rust_string_literal(r#""\u{}"#, 0), None);
        assert_eq!(parse_rust_string_literal(r#""\x80""#, 0), None);
    }
}
