use super::{for_each_ident_token, match_char_literal, push_char_at};
use crate::verdict::{HygieneReport, HygieneViolation};

#[derive(Clone, Copy)]
enum LeanScanState {
    Code,
    LineComment,
    BlockComment(usize),
    StringLit,
}

fn strip_lean_source(source: &str) -> String {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut out = String::with_capacity(len + 2);
    let mut state = LeanScanState::Code;

    while i < len {
        match state {
            LeanScanState::LineComment => {
                if bytes[i] == b'\n' {
                    out.push('\n');
                    state = LeanScanState::Code;
                }
                i += 1;
            }
            LeanScanState::BlockComment(depth) => {
                if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'-') {
                    state = LeanScanState::BlockComment(depth + 1);
                    i += 2;
                } else if bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'/') {
                    if depth == 1 {
                        out.push(' ');
                        state = LeanScanState::Code;
                    } else {
                        state = LeanScanState::BlockComment(depth - 1);
                    }
                    i += 2;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            LeanScanState::StringLit => {
                if bytes[i] == b'\\' {
                    i += 1;
                    if i < len {
                        if bytes[i] == b'\n' {
                            out.push('\n');
                        }
                        i += 1;
                    }
                } else if bytes[i] == b'"' {
                    out.push(' ');
                    state = LeanScanState::Code;
                    i += 1;
                } else {
                    if bytes[i] == b'\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
            LeanScanState::Code => {
                if bytes[i] == b'-' && bytes.get(i + 1) == Some(&b'-') {
                    out.push(' ');
                    state = LeanScanState::LineComment;
                    i += 2;
                } else if bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'-') {
                    out.push(' ');
                    state = LeanScanState::BlockComment(1);
                    i += 2;
                } else if let Some(after_char) = match_char_literal(bytes, i, true, 10) {
                    out.push(' ');
                    i = after_char;
                } else if bytes[i] == b'"' {
                    out.push(' ');
                    state = LeanScanState::StringLit;
                    i += 1;
                } else {
                    i = push_char_at(source, i, &mut out);
                }
            }
        }
    }

    out
}

fn check_lean_banned_token(token: &str) -> Option<(&'static str, &'static str)> {
    match token {
        "sorry" => Some(("no-sorry", "proof contains sorry")),
        "sorryAx" => Some(("no-sorry", "proof references sorryAx")),
        "admit" => Some(("no-sorry", "proof contains admit")),
        "axiom" => Some(("no-custom-axiom", "custom axiom weakens logical soundness")),
        "partial" => Some(("no-partial", "partial allows compiled runtime divergence")),
        "unsafe" => Some(("no-unsafe", "unsafe bypasses the Lean kernel")),
        "implemented_by" => Some((
            "no-implemented-by",
            "implemented_by diverges from proved definition",
        )),
        "extern" => Some(("no-extern", "extern diverges from proved definition")),
        "csimp" => Some(("no-csimp", "csimp rewrites compiled code outside kernel")),
        "native_decide" => Some(("no-native-decide", "native_decide trusts the compiler")),
        _ => None,
    }
}

pub fn hygiene_lint_lean(rel_path: &str, source: &str) -> HygieneReport {
    let mut violations = Vec::new();
    let stripped = strip_lean_source(source);
    for_each_ident_token(&stripped, true, |token, line_no| {
        if let Some((rule, detail)) = check_lean_banned_token(token) {
            violations.push(HygieneViolation {
                rule: rule.to_string(),
                path: rel_path.to_string(),
                line: line_no,
                detail: detail.to_string(),
            });
        }
    });
    HygieneReport { violations }
}

pub fn validate_lean_elaboration_boundary(source: &str) -> Result<(), String> {
    let code = strip_lean_source(source);
    let tokens: Vec<_> = code
        .split(|ch: char| !ch.is_alphanumeric() && ch != '_' && ch != '\'')
        .filter(|token| !token.is_empty())
        .collect();
    for token in &tokens {
        if [
            "macro",
            "macro_rules",
            "syntax",
            "declare_syntax_cat",
            "elab",
            "elab_rules",
            "by_elab",
            "term_elab",
            "skipKernelTC",
            "notation",
            "infix",
            "infixl",
            "infixr",
            "prefix",
            "postfix",
            "mixfix",
            "initialize",
            "builtin_initialize",
            "run_cmd",
            "run_elab",
            "run_meta",
            "run_tac",
            "deriving",
            "attribute",
            "export",
        ]
        .contains(token)
        {
            return Err(format!(
                "unavailable: Lean candidate elaborator/syntax hooks are unsupported ({token})"
            ));
        }
    }
    let mut characters = code.chars().filter(|ch| !ch.is_whitespace()).peekable();
    while let Some(character) = characters.next() {
        if character == '#' || (character == '@' && characters.peek() == Some(&'[')) {
            return Err("unavailable: Lean candidate elaborator/syntax hooks are unsupported (command or attribute)".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elaboration_boundary_rejects_escape_tokens_and_allows_plain_proof() {
        for (source, should_pass) in [
            ("theorem ok : True := by trivial\n", true),
            (
                "theorem t : True := by_elab return .const ``True.intro []\n",
                false,
            ),
            (
                "elab_rules : tactic | `(tactic| foo) => throwError \"x\"\n",
                false,
            ),
            ("term_elab foo : Nat => return .lit (.natVal 0)\n", false),
            ("open Lean in set_option debug.skipKernelTC true\n", false),
        ] {
            assert_eq!(
                validate_lean_elaboration_boundary(source).is_ok(),
                should_pass,
                "source: {source:?}"
            );
        }
    }
}
