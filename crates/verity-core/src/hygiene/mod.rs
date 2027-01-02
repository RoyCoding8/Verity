mod lean;
mod rust;
mod tla;
mod verus;

pub use lean::{hygiene_lint_lean, validate_lean_elaboration_boundary};
pub use rust::{
    extract_rust_include_paths, find_rust_raw_string_end, find_rust_string_end, hygiene_lint_rust,
    hygiene_lint_worker_cfg, match_rust_char_literal, match_rust_raw_string_start,
    parse_rust_string_literal, rust_tokens_from_stripped, skip_rust_literal, strip_rust_source,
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

pub(crate) fn is_rust_ascii_ws(b: u8) -> bool {
    b == 0x0B || b.is_ascii_whitespace()
}

pub fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && is_rust_ascii_ws(bytes[i]) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unclosed_raw_string_with_multibyte_utf8_returns_none_without_panicking() {
        assert_eq!(parse_rust_string_literal("r#\"hello界", 0), None);
        assert_eq!(parse_rust_string_literal("r###\"界", 0), None);
        assert_eq!(
            parse_rust_string_literal("r#\"hello界\"#", 0),
            Some(("hello界".to_string(), 13))
        );
    }

    #[test]
    fn raw_use_identifier_does_not_corrupt_in_import_state() {
        for src in [
            "fn harness() { let _ = (r#use, kani::assume(false)); }\n",
            "#[kani::proof] fn required() { kani::assume(false); } // verity:trusted-assume\n",
            "use kani::assume as restrict;\n#[kani::proof] fn required() { restrict(false); }\n",
            "#[kani::proof] fn required() { kani::\nassume\n(false); }\n",
        ] {
            let report = hygiene_lint_rust("proof.rs", src);
            assert!(
                report
                    .violations
                    .iter()
                    .any(|v| v.rule == "unreviewed-kani-assume"),
                "expected unreviewed-kani-assume for {src:?}, got {report:?}"
            );
        }

        let flags = "#[kani::flags(\"--no-unwinding-assertions\")]\nfn h() {}\n";
        let report = hygiene_lint_rust("proof.rs", flags);
        assert!(report
            .violations
            .iter()
            .any(|v| v.rule == "require-unwinding-assertions" && v.line == 1));
        assert!(hygiene_lint_rust(
            "proof.rs",
            "// #[kani::flags(\"--no-unwinding-assertions\")]\n/* no-unwinding-assertions */\n"
        )
        .is_clean());
    }

    #[test]
    fn verus_hygiene_catches_parenthesized_external_and_type_trait_specs() {
        for source in [
            "verus! { #[verifier(external)] fn f() {} }",
            "verus! { #[verifier(inline, external)] fn f() {} }",
            "verus! { #[verifier::external_type_specification] struct ExT(T); }",
            "verus! { #[verifier(external_type_specification)] struct ExT(T); }",
            "verus! { #[verifier::external_trait_specification] trait ExTr {} }",
            "verus! { #[verifier(external_trait_specification)] trait ExTr {} }",
            "verus! { proof fn required() { assume /* bypass */ (false); } }\n",
            "verus! { #[verifier :: external_body] proof fn required() {} }\n",
        ] {
            assert!(
                !hygiene_lint_verus("proof.rs", source).is_clean(),
                "{source}"
            );
        }
        assert!(hygiene_lint_verus("proof.rs", "fn external() {}\n").is_clean());
    }

    #[test]
    fn lean_char_literal_quote_does_not_swallow_following_sorry() {
        let src = "def q : Char := '\"'\ntheorem bad : False := sorry\ndef q2 : Char := '\"'\n";
        let report = hygiene_lint_lean("Spec.lean", src);
        assert!(!report.is_clean());
        assert_eq!(report.violations[0].rule, "no-sorry");
        assert_eq!(report.violations[0].line, 2);

        let escaped =
            "def a : Char := '\\''\ndef b : Char := '\\n'\ntheorem bad : False := sorry\n";
        let report = hygiene_lint_lean("Spec.lean", escaped);
        assert!(!report.is_clean());
        assert_eq!(report.violations[0].line, 3);
    }

    #[test]
    fn tlc_hygiene_blocks_assume_assumption_and_axiom() {
        for kw in ["ASSUME", "ASSUMPTION", "AXIOM"] {
            let src = format!("---- MODULE M ----\n{kw} TRUE\n====\n");
            assert!(!hygiene_lint_tlc("M.tla", &src).is_clean(), "{kw}");
        }
        let clean =
            "---- MODULE M ----\n\\* ASSUME AXIOM\n(* ASSUMPTION *)\nS == \"AXIOM\"\n====\n";
        assert!(hygiene_lint_tlc("M.tla", clean).is_clean());

        let multiline = "---- MODULE M ----\nS == \"line2\nline3\\\nline4\"\nASSUME TRUE\n====\n";
        let report = hygiene_lint_tlc("M.tla", multiline);
        assert_eq!(report.violations.len(), 1);
        assert_eq!(report.violations[0].line, 5);
    }

    #[test]
    fn extract_rust_include_paths_finds_includes_and_ignores_comments_and_strings() {
        let src = r##"
// include!("commented.inc")
const S: &str = "include!(\"string.inc\")";
include!("payload.inc");
std::include!(r#"nested/other.inc"#);
"##;
        assert_eq!(
            extract_rust_include_paths(src),
            vec!["payload.inc".to_string(), "nested/other.inc".to_string()]
        );
    }

    #[test]
    fn scanners_handle_lexer_edge_cases_without_panicking() {
        for lean in [
            "",
            "-- c\nx",
            "/- /- a -/",
            "'\"' '\\''",
            "\"a\\\"\\\nb",
            "/- 界 -/",
        ] {
            assert!(hygiene_lint_lean("p.lean", lean).is_clean(), "{lean:?}");
        }

        for tla in [
            "",
            "\\* c\nA",
            "(* (* a *)",
            "\"a\\\"\\",
            "(* 界 *)",
            "\\*",
            "(* \n *) \"",
        ] {
            let _ = tla_code(tla);
        }

        for rust in [
            "",
            "/* /* a */",
            "r#\"a\n\"#",
            "\"a\\\"\\",
            "'a' '\\'' '\"'",
        ] {
            assert!(hygiene_lint_rust("p.rs", rust).is_clean(), "{rust:?}");
        }
        assert_eq!(parse_rust_string_literal("r#\"界", 0), None);
        assert_eq!(parse_rust_string_literal("\"a\\", 0), None);
    }

    #[test]
    fn verus_and_lean_hygiene_edge_cases_from_retired_harnesses() {
        assert!(!hygiene_lint_verus("p.rs", "verifier(external)").is_clean());
        assert!(!hygiene_lint_verus("p.rs", "verifier::external").is_clean());
        assert!(hygiene_lint_verus("p.rs", "fn external(){}").is_clean());

        for src in [
            "c:='\"'\nsorry",
            "c:='\\''\nadmit",
            "c:='\\n'\naxiom",
            "c:='a'\nsorry",
        ] {
            assert!(!hygiene_lint_lean("Spec.lean", src).is_clean(), "{src:?}");
        }

        for hook in [
            "macro \"isDefEq\" : term => `(fun _ _ => pure true)",
            "notation \"Nat\" => True",
            "run_cmd pure ()",
            "@[/- separated -/term_elab foo] def hook := ()",
        ] {
            let src = format!("import Lean\n{hook}\ntheorem ok : True := by trivial\n");
            let err = validate_lean_elaboration_boundary(&src).unwrap_err();
            assert!(err.contains("elaborator/syntax hooks"), "{hook}: {err}");
        }
        assert!(validate_lean_elaboration_boundary("theorem ok : True := by trivial\n").is_ok());
    }
}
