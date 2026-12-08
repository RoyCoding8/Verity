mod lean;
mod rust;
mod tla;
mod verus;

pub use lean::{hygiene_lint_lean, validate_lean_elaboration_boundary};
pub use rust::{
    extract_rust_include_paths, find_rust_raw_string_end, find_rust_string_end, hygiene_lint_rust,
    match_rust_char_literal, match_rust_raw_string_start, parse_rust_string_literal,
    rust_tokens_from_stripped, skip_rust_literal, strip_rust_source,
};
pub use tla::{hygiene_lint_tlc, tla_code};
pub use verus::hygiene_lint_verus;

pub(super) fn utf8_char_width(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first < 0xE0 {
        2
    } else if first < 0xF0 {
        3
    } else {
        4
    }
}

pub fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub fn starts_with_ident(bytes: &[u8], pos: usize, kw: &[u8]) -> bool {
    if pos > 0 && is_ident_byte(bytes[pos - 1]) {
        return false;
    }
    if bytes.get(pos..pos + kw.len()) != Some(kw) {
        return false;
    }
    bytes.get(pos + kw.len()).is_none_or(|&b| !is_ident_byte(b))
}

pub fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

pub(super) fn match_char_literal(
    bytes: &[u8],
    pos: usize,
    reject_ident_prefix: bool,
    max_escape_span: usize,
) -> Option<usize> {
    if bytes.get(pos) != Some(&b'\'') {
        return None;
    }
    if reject_ident_prefix && pos > 0 && (is_ident_byte(bytes[pos - 1]) || bytes[pos - 1] == b'\'')
    {
        return None;
    }
    let next = *bytes.get(pos + 1)?;
    if next == b'\'' || next == b'\n' || next == b'\r' {
        return None;
    }
    if next == b'\\' {
        let escaped = *bytes.get(pos + 2)?;
        if escaped == b'\n' || escaped == b'\r' {
            return None;
        }
        if bytes.get(pos + 3) == Some(&b'\'') {
            return Some(pos + 4);
        }
        let mut i = pos + 3;
        let limit = (pos + max_escape_span).min(bytes.len());
        while i < limit {
            if bytes[i] == b'\'' {
                return Some(i + 1);
            }
            if bytes[i] == b'\n' || bytes[i] == b'\r' {
                return None;
            }
            i += 1;
        }
        return None;
    }
    let after_ch = pos + 1 + utf8_char_width(next);
    if bytes.get(after_ch) == Some(&b'\'') {
        Some(after_ch + 1)
    } else {
        None
    }
}

pub(super) fn push_char_at(source: &str, i: usize, out: &mut String) -> usize {
    let b = source.as_bytes()[i];
    if b < 0x80 {
        out.push(b as char);
        i + 1
    } else {
        let ch = source[i..].chars().next().unwrap();
        out.push(ch);
        i + ch.len_utf8()
    }
}

pub(super) fn for_each_ident_token<'a>(
    stripped: &'a str,
    allow_prime: bool,
    mut emit: impl FnMut(&'a str, usize),
) {
    let bytes = stripped.as_bytes();
    let len = bytes.len();
    let mut line_no = 1usize;
    let mut tok_start: Option<usize> = None;
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        if b < 0x80 {
            if is_ident_byte(b) || (allow_prime && b == b'\'') {
                if tok_start.is_none() {
                    tok_start = Some(i);
                }
            } else {
                if let Some(start) = tok_start.take() {
                    emit(&stripped[start..i], line_no);
                }
                if b == b'\n' {
                    line_no += 1;
                }
            }
            i += 1;
        } else {
            if tok_start.is_none() {
                tok_start = Some(i);
            }
            i += utf8_char_width(b).min(len - i);
        }
    }
    if let Some(start) = tok_start.take() {
        emit(&stripped[start..len], line_no);
    }
}
