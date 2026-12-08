use super::rust::{for_each_rust_token, strip_rust_source};
use crate::verdict::{HygieneReport, HygieneViolation};

#[derive(Default)]
struct VerusScanState<'a> {
    prev3: &'a str,
    prev2: &'a str,
    prev1: &'a str,
    verifier_paren_depth: usize,
}

impl<'a> VerusScanState<'a> {
    fn check_token(
        &mut self,
        token: &'a str,
        line: usize,
        rel_path: &str,
        violations: &mut Vec<HygieneViolation>,
    ) {
        if self.verifier_paren_depth == 0 {
            if token == "(" && self.prev1 == "verifier" {
                self.verifier_paren_depth = 1;
            }
        } else if token == "(" {
            self.verifier_paren_depth += 1;
        } else if token == ")" {
            self.verifier_paren_depth -= 1;
        }

        let external = token.len() == 8
            && token == "external"
            && (self.verifier_paren_depth > 0
                || (self.prev3 == "verifier" && self.prev2 == ":" && self.prev1 == ":"));
        let banned = match token.len() {
            5 => token == "admit",
            6 => token == "assume",
            13 => token == "external_body" || token == "uninterpreted",
            20 => token == "assume_specification",
            25 => token == "external_fn_specification",
            27 => token == "external_type_specification",
            28 => token == "external_trait_specification",
            _ => false,
        };
        if external || banned {
            violations.push(HygieneViolation {
                rule: "no-verus-admission".into(),
                path: rel_path.into(),
                line,
                detail: "Verus admissions and external specifications are unsupported".into(),
            });
        }
        self.prev3 = self.prev2;
        self.prev2 = self.prev1;
        self.prev1 = token;
    }
}

pub fn hygiene_lint_verus(rel_path: &str, source: &str) -> HygieneReport {
    let stripped = strip_rust_source(source, true);
    let mut violations = Vec::new();
    let mut state = VerusScanState::default();
    for_each_rust_token(&stripped, |token, line_no| {
        state.check_token(token, line_no, rel_path, &mut violations);
    });
    HygieneReport { violations }
}
