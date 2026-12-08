use super::{for_each_ident_token, push_char_at};
use crate::verdict::{HygieneReport, HygieneViolation};

pub fn tla_code(source: &str) -> String {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut code = String::with_capacity(len + 1);
    let mut depth = 0usize;
    let mut string = false;
    let mut line_comment = false;

    while i < len {
        let b = bytes[i];
        if line_comment {
            if b == b'\n' {
                code.push('\n');
                line_comment = false;
            }
            i += 1;
            continue;
        }
        let next = bytes.get(i + 1).copied();
        if depth == 0 && !string && b == b'\\' && next == Some(b'*') {
            line_comment = true;
            i += 2;
        } else if !string && b == b'(' && next == Some(b'*') {
            depth += 1;
            code.push(' ');
            i += 2;
        } else if depth > 0 && b == b'*' && next == Some(b')') {
            depth -= 1;
            i += 2;
        } else if depth > 0 {
            if b == b'\n' {
                code.push('\n');
            }
            i += 1;
        } else if string && b == b'\\' {
            if next == Some(b'\n') {
                code.push('\n');
            }
            i = (i + 2).min(len);
        } else if b == b'"' {
            string = !string;
            code.push(' ');
            i += 1;
        } else if !string {
            i = push_char_at(source, i, &mut code);
        } else {
            if b == b'\n' {
                code.push('\n');
            }
            i += 1;
        }
    }
    code
}

pub fn hygiene_lint_tlc(rel_path: &str, source: &str) -> HygieneReport {
    let mut violations = Vec::new();
    let stripped = tla_code(source);
    for_each_ident_token(&stripped, false, |token, line_no| {
        if matches!(token, "ASSUME" | "ASSUMPTION" | "AXIOM") {
            violations.push(HygieneViolation {
                rule: "no-tlc-assumption".to_string(),
                path: rel_path.to_string(),
                line: line_no,
                detail: "TLC module assumption requires a separately qualified policy".to_string(),
            });
        }
    });
    HygieneReport { violations }
}
