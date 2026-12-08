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

            if bytes[i] == b'#' && bytes.get(i + 1) == Some(&b'[') {
                let attr_start = i + 2;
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
