use crate::hygiene::{
    is_ident_byte, parse_rust_string_literal, skip_rust_literal, skip_ws, starts_with_ident,
    strip_rust_source,
};
use crate::types::RelPath;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KaniProofTarget {
    pub name: String,
    pub source: RelPath,
    pub line: usize,
    pub probes: Vec<String>,
}

fn extract_cover_label(source: &str, open_pos: usize) -> (Option<String>, usize) {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = open_pos + 1;
    let mut depth = 1usize;
    let mut after_first_comma: Option<usize> = None;

    while i < len && depth > 0 {
        if let Some(next_i) = skip_rust_literal(bytes, i) {
            i = next_i;
            continue;
        }

        match bytes[i] {
            b'(' | b'[' | b'{' => {
                depth += 1;
                i += 1;
            }
            b')' | b']' | b'}' => {
                depth -= 1;
                i += 1;
            }
            b',' if depth == 1 && after_first_comma.is_none() => {
                after_first_comma = Some(i + 1);
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    let label = after_first_comma.and_then(|comma_end| {
        let lit_start = skip_ws(bytes, comma_end);
        parse_rust_string_literal(source, lit_start).map(|(s, _)| s)
    });
    (label, i)
}

fn is_kani_proof_attr(compact: &str) -> bool {
    if compact == "kani::proof" {
        return true;
    }
    if let Some(inner) = compact
        .strip_prefix("cfg_attr(")
        .and_then(|rest| rest.strip_suffix(')'))
    {
        if let Some((pred, attrs)) = inner.split_once(',') {
            if pred == "kani" {
                return attrs.split(',').any(|attr| attr == "kani::proof");
            }
        }
    }
    false
}

pub fn discover_kani_proofs(files: &[(RelPath, String)]) -> Vec<KaniProofTarget> {
    let mut targets: Vec<KaniProofTarget> = Vec::new();

    for (rel, source) in files {
        if !rel.as_str().ends_with(".rs") {
            continue;
        }
        let stripped = strip_rust_source(source, false);
        let bytes = stripped.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;
        let mut pending_proof = false;
        let mut active_proof = None;
        let mut body_depth = 0usize;

        while i < len {
            if let Some(next_i) = skip_rust_literal(bytes, i) {
                i = next_i;
                continue;
            }

            if bytes[i] == b'#' {
                let bracket = skip_ws(bytes, i + 1);
                if bytes.get(bracket) == Some(&b'[') {
                    let attr_start = bracket + 1;
                    let mut j = attr_start;
                    let mut depth = 1usize;
                    while j < len && depth > 0 {
                        if let Some(next_j) = skip_rust_literal(bytes, j) {
                            j = next_j;
                            continue;
                        }
                        match bytes[j] {
                            b'[' => depth += 1,
                            b']' => depth -= 1,
                            _ => {}
                        }
                        j += 1;
                    }
                    let attr_end = if depth == 0 { j - 1 } else { j };
                    let compact: String = stripped[attr_start..attr_end]
                        .chars()
                        .filter(|c| !c.is_whitespace())
                        .collect();
                    if is_kani_proof_attr(&compact) && active_proof.is_none() {
                        pending_proof = true;
                    }
                    i = j;
                    continue;
                }
            }

            if pending_proof {
                if bytes[i] == b';' || bytes[i] == b'{' {
                    pending_proof = false;
                    i += 1;
                    continue;
                }
                if starts_with_ident(bytes, i, b"fn") {
                    let name_start = skip_ws(bytes, i + 2);
                    let mut name_end = name_start;
                    while name_end < len && is_ident_byte(bytes[name_end]) {
                        name_end += 1;
                    }
                    if name_end > name_start {
                        active_proof = Some(targets.len());
                        targets.push(KaniProofTarget {
                            name: stripped[name_start..name_end].to_string(),
                            source: rel.clone(),
                            line: 1 + bytes[..i].iter().filter(|&&b| b == b'\n').count(),
                            probes: Vec::new(),
                        });
                        pending_proof = false;
                        i = name_end;
                        continue;
                    }
                }
            }

            if let Some(target) = active_proof {
                match bytes[i] {
                    b'{' => body_depth += 1,
                    b'}' if body_depth > 0 => {
                        body_depth -= 1;
                        if body_depth == 0 {
                            active_proof = None;
                        }
                    }
                    b';' if body_depth == 0 => active_proof = None,
                    _ => {}
                }

                if body_depth > 0 && starts_with_ident(bytes, i, b"kani") {
                    let mut j = skip_ws(bytes, i + 4);
                    if bytes.get(j..j + 2) == Some(b"::") {
                        j = skip_ws(bytes, j + 2);
                        if starts_with_ident(bytes, j, b"cover") {
                            j = skip_ws(bytes, j + 5);
                            if bytes.get(j) == Some(&b'!') {
                                j = skip_ws(bytes, j + 1);
                                if matches!(bytes.get(j), Some(b'(' | b'[' | b'{')) {
                                    let (label, next_i) = extract_cover_label(&stripped, j);
                                    if let Some(desc) = label.filter(|label| !label.is_empty()) {
                                        targets[target].probes.push(desc);
                                    }
                                    i = next_i;
                                    continue;
                                }
                            }
                        }
                    }
                }
            }

            let ch = stripped[i..].chars().next().unwrap();
            i += ch.len_utf8();
        }
    }

    targets
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discover_kani_targets_ignores_comments_and_strings_and_extracts_real_targets() {
        let src = r##"
// #[kani::proof]
// fn commented_line_proof() {
//     kani::cover!(true, "line_comment_probe");
// }

/*
#[kani::proof]
/* nested #[kani::proof] fn nested_comment_proof() {} */
fn block_comment_proof() {
    kani::cover!(true, "block_comment_probe");
}
*/

pub fn decoy() -> &'static str {
    let _s = "#[kani::proof]\nfn string_proof() { kani::cover!(true, \"string_probe\"); }";
    let _r = r#"#[kani::proof] fn raw_proof() { kani::cover!(true, "raw_probe"); }"#;
    "ok"
}

#[kani::proof]
#[kani::unwind(8)]
pub(crate) fn verify_safe_sub() {
    let a: u32 = kani::any();
    let b: u32 = kani::any();
    kani::cover!(a > b, "positive_diff");
    kani::cover!(
        a.checked_sub(b).is_none() && helper(1, 2) == 3,
        "underflow_saturates",
    );
    kani::cover!(a == 0);
}

#[kani::proof]
fn second_harness() {
    kani::cover!(true, r#"raw_label_probe"#);
}

fn helper() {
    kani::cover!(true, "outside_probe");
}
"##;
        let files = vec![
            (
                RelPath::parse("README.md").unwrap(),
                "#[kani::proof]\nfn md_fake() { kani::cover!(true, \"md_probe\"); }\n".to_string(),
            ),
            (RelPath::parse("src/math.rs").unwrap(), src.to_string()),
        ];

        let targets = discover_kani_proofs(&files);
        let [first, second] = targets.as_slice() else {
            panic!("expected two proof harnesses, got {targets:?}");
        };
        assert_eq!(first.name, "verify_safe_sub");
        assert_eq!(first.source.as_str(), "src/math.rs");
        assert_eq!(first.probes, ["positive_diff", "underflow_saturates"]);
        assert_eq!(second.name, "second_harness");
        assert_eq!(second.probes, ["raw_label_probe"]);
    }

    #[test]
    fn discover_kani_proofs_returns_empty_when_only_commented_proofs_exist() {
        let src = r#"
// #[kani::proof]
// fn fake() {}
/* #[kani::proof] fn fake2() { kani::cover!(true, "hidden"); } */
pub fn add(a: u32, b: u32) -> u32 { a.saturating_add(b) }
"#;
        let files = vec![(RelPath::parse("src/lib.rs").unwrap(), src.to_string())];
        assert!(discover_kani_proofs(&files).is_empty());
    }

    #[test]
    fn discover_kani_proofs_recognizes_cfg_attr_kani_proof() {
        let src = r#"
#[cfg_attr(kani, kani::proof)]
fn verify_cfg_attr_harness() {
    kani::cover!(true, "cfg_probe");
}
"#;
        let files = vec![(RelPath::parse("src/cfg.rs").unwrap(), src.to_string())];
        let targets = discover_kani_proofs(&files);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].name, "verify_cfg_attr_harness");
        assert_eq!(targets[0].probes, ["cfg_probe"]);
    }

    #[test]
    fn discover_kani_proofs_allows_whitespace_after_hash() {
        let src = "# [kani::proof]\nfn verify_spaced_attr() { kani::cover!(true, \"spaced\"); }\n";
        let files = vec![(RelPath::parse("src/spaced.rs").unwrap(), src.to_string())];
        let targets = discover_kani_proofs(&files);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].name, "verify_spaced_attr");
        assert_eq!(targets[0].probes, ["spaced"]);

        let vtab = "#\x0b[kani::proof]\nfn verify_vtab_attr() { kani::cover!(true, \"vtab\"); }\n";
        let files = vec![(RelPath::parse("src/vtab.rs").unwrap(), vtab.to_string())];
        let targets = discover_kani_proofs(&files);
        assert_eq!(targets.len(), 1);
        assert_eq!(targets[0].name, "verify_vtab_attr");
        assert_eq!(targets[0].probes, ["vtab"]);
    }
}
