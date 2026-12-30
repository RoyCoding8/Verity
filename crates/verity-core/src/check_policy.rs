use crate::delegation::Obligation;
use crate::hygiene::{rust_tokens_from_stripped, strip_rust_source, tla_code};
use std::collections::BTreeSet;
use std::fmt;

pub fn runner_config(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    let name = lower.rsplit('/').next().unwrap_or(&lower);
    let parent = lower.rsplit_once('/').map(|(parent, _)| parent);
    [
        "conftest.py",
        "pytest.ini",
        ".pytest.ini",
        "pytest.toml",
        ".pytest.toml",
        "pyproject.toml",
        "tox.ini",
        "setup.cfg",
        "setup.py",
        "sitecustomize.py",
        "usercustomize.py",
        "package.json",
        "package-lock.json",
        "npm-shrinkwrap.json",
        "pnpm-lock.yaml",
        "yarn.lock",
        "cargo.toml",
        "cargo.lock",
        "requirements.txt",
        "rust-toolchain",
        "rust-toolchain.toml",
        ".npmrc",
        ".yarnrc",
        ".yarnrc.yml",
        ".pnp.cjs",
        "build.rs",
        "lakefile.lean",
        "lakefile.toml",
        "lake-manifest.json",
        "lean-toolchain",
        ".gitattributes",
        ".gitignore",
    ]
    .contains(&name)
        || (["config", "config.toml"].contains(&name)
            && parent.is_some_and(|parent| parent == ".cargo" || parent.ends_with("/.cargo")))
        || (["vitest.config.", "vitest.workspace.", "vite.config."]
            .iter()
            .any(|prefix| {
                name.strip_prefix(prefix).is_some_and(|extension| {
                    ["js", "ts", "mjs", "mts", "cjs", "cts"].contains(&extension)
                })
            }))
        || (name == "tsconfig.json" || (name.starts_with("tsconfig.") && name.ends_with(".json")))
        || (name == "__init__.py"
            && lower
                .split('/')
                .any(|part| ["test", "tests"].contains(&part)))
}

pub fn relevant_config(path: &str, project: &str) -> bool {
    if !runner_config(path) {
        return false;
    }
    let path = path.to_ascii_lowercase();
    let project = project.trim_end_matches('/').to_ascii_lowercase();
    project == "."
        || path.starts_with(&format!("{project}/"))
        || path.rsplit_once('/').is_none_or(|(parent, _)| {
            project == parent
                || project.starts_with(&format!("{parent}/"))
                || parent
                    .strip_suffix("/.cargo")
                    .is_some_and(|root| project == root || project.starts_with(&format!("{root}/")))
                || parent == ".cargo"
        })
}

pub fn baseline_file(path: &str, content: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_ascii_lowercase();
    let lower = path.to_ascii_lowercase();
    lower
        .split('/')
        .any(|part| ["test", "tests", "__tests__", "spec", "specs"].contains(&part))
        || name.contains(".test.")
        || name.contains(".spec.")
        || name.starts_with("test_")
        || name.ends_with("_test.py")
        || runner_config(path)
        || (name.ends_with(".rs") && rust_test_attribute(content))
        || ["node:test", "unittest.TestCase"]
            .iter()
            .any(|pattern| content.contains(pattern))
        || content.lines().any(|line| {
            ["def test_", "async def test_", "test(", "it(", "describe("]
                .iter()
                .any(|pattern| line.trim_start().starts_with(pattern))
        })
}

#[derive(Clone, Copy)]
enum RustMeta {
    Attribute,
    Predicate,
    CfgAttrPredicate,
    Opaque,
}

fn rust_meta_path<'a>(tokens: &[(&'a str, usize)]) -> Option<(&'a str, usize)> {
    let start = if matches!(tokens, [(":", _), (":", _), ..]) {
        2
    } else {
        0
    };
    let (mut name, _) = *tokens.get(start)?;
    if !name.starts_with(|c: char| c == '_' || c.is_alphabetic()) {
        return None;
    }
    let mut end = start + 1;
    while let [(":", _), (":", _), (segment, _), ..] = &tokens[end..] {
        name = segment;
        end += 3;
    }
    Some((name, end))
}

fn rust_test_attribute(content: &str) -> bool {
    use RustMeta::*;

    if !content.contains('#') || !content.contains("test") {
        return false;
    }
    let stripped = strip_rust_source(content, true);
    let tokens = rust_tokens_from_stripped(&stripped);
    let mut groups = Vec::new();
    let mut found = false;
    let mut at_item = false;
    let mut i = 0;
    while let Some(&(token, _)) = tokens.get(i) {
        i += 1;
        let Some(&mut (close, ref mut meta)) = groups.last_mut() else {
            if token == "#" {
                if matches!(tokens.get(i), Some(("!", _))) {
                    i += 1;
                }
                if matches!(tokens.get(i), Some(("[", _))) {
                    i += 1;
                    groups.push(("]", Attribute));
                    at_item = true;
                    found = false;
                }
            }
            continue;
        };
        if std::mem::take(&mut at_item) && !matches!(meta, Opaque) {
            if let Some((name, len)) = rust_meta_path(&tokens[i - 1..]) {
                i += len - 1;
                let next = tokens.get(i).map(|&(token, _)| token);
                let bare = next == Some(close) || next == Some(",");
                found |= name == "test"
                    && (bare || matches!(meta, Attribute) && matches!(next, Some("(" | "[" | "{")));
                if next == Some("(") {
                    let kind = match (*meta, name, len) {
                        (Attribute, "cfg", 1) => Predicate,
                        (Attribute, "cfg_attr", 1) => CfgAttrPredicate,
                        (Predicate | CfgAttrPredicate, "all" | "any" | "not", 1) => Predicate,
                        _ => Opaque,
                    };
                    i += 1;
                    groups.push((")", kind));
                    at_item = true;
                }
                continue;
            }
        }
        match token {
            "(" => groups.push((")", Opaque)),
            "[" => groups.push(("]", Opaque)),
            "{" => groups.push(("}", Opaque)),
            "," => {
                if matches!(meta, CfgAttrPredicate) {
                    *meta = Attribute;
                }
                at_item = true;
            }
            ")" | "]" | "}" if token == close => {
                groups.pop();
                if groups.is_empty() && found {
                    return true;
                }
            }
            ")" | "]" | "}" => groups.clear(),
            _ => {}
        }
    }
    false
}

pub fn accept_counts_core(executed: usize, failed: usize, skipped: usize, success: bool) -> bool {
    success && executed > 0 && failed == 0 && skipped == 0
}

pub fn accept_counts(
    executed: usize,
    failed: usize,
    skipped: usize,
    success: bool,
) -> Result<(), String> {
    if !accept_counts_core(executed, failed, skipped, success) {
        return Err(format!(
            "required tests did not pass: executed={executed}, failed={failed}, skipped={skipped}, process_success={success}"
        ));
    }
    Ok(())
}

pub fn parse_libtest(
    output: &str,
    required: &BTreeSet<String>,
) -> Result<(usize, usize, usize), String> {
    let mut observed = BTreeSet::new();
    let mut failed = 0;
    let mut skipped = 0;
    let mut summary = None;
    for line in output.lines() {
        if let Some(fields) = line.strip_prefix("test result: ") {
            if summary.replace(fields).is_some() {
                return Err("duplicate libtest summary".into());
            }
            continue;
        }
        let Some(case) = line.strip_prefix("test ") else {
            continue;
        };
        let Some((name, status)) = case.rsplit_once(" ... ") else {
            continue;
        };
        let name = name.strip_suffix(" - should panic").unwrap_or(name);
        if summary.is_some() || !required.contains(name) || !observed.insert(name.to_string()) {
            return Err("unexpected or duplicate libtest case".into());
        }
        match status {
            "ok" => {}
            "FAILED" => failed += 1,
            value if value.starts_with("ignored") => skipped += 1,
            _ => return Err("unsupported libtest status".into()),
        }
    }
    if observed != *required {
        return Err("libtest omitted required cases or final summary".into());
    }
    let (status, fields) = summary
        .and_then(|summary| summary.split_once(". "))
        .ok_or("missing or malformed libtest summary")?;
    let mut fields = fields.split("; ");
    let passed = observed.len() - failed - skipped;
    for (suffix, expected) in [
        (" passed", passed),
        (" failed", failed),
        (" ignored", skipped),
        (" measured", 0),
        (" filtered out", 0),
    ] {
        let count = fields
            .next()
            .and_then(|field| field.strip_suffix(suffix))
            .filter(|count| count.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|count| count.parse::<usize>().ok());
        if count != Some(expected) {
            return Err("libtest summary counts disagree with case lines".into());
        }
    }
    let elapsed = fields
        .next()
        .and_then(|field| field.strip_prefix("finished in "))
        .and_then(|field| field.strip_suffix('s'))
        .and_then(|field| field.split_once('.'));
    if status != if failed == 0 { "ok" } else { "FAILED" }
        || !elapsed.is_some_and(|(seconds, fraction)| {
            !seconds.is_empty()
                && !fraction.is_empty()
                && seconds
                    .bytes()
                    .chain(fraction.bytes())
                    .all(|byte| byte.is_ascii_digit())
        })
        || fields.next().is_some()
    {
        return Err("malformed or contradictory libtest summary".into());
    }
    Ok((observed.len() - skipped, failed, skipped))
}

pub fn validate_lean_axioms(
    stdout: &str,
    obligations: &[Obligation],
    allowed: &[String],
) -> Result<(), String> {
    if obligations.is_empty() {
        return Err("Lean requires nonempty fixed obligations".into());
    }
    for obligation in obligations {
        let prefix = format!("'{}' ", obligation.name);
        let line = stdout
            .lines()
            .find(|line| line.starts_with(&prefix))
            .ok_or_else(|| format!("Lean did not report axioms for {}", obligation.name))?;
        if line.contains("does not depend on any axioms") {
            continue;
        }
        let axioms = line
            .split_once('[')
            .and_then(|(_, rest)| rest.split_once(']'))
            .map(|(inner, _)| inner)
            .ok_or("malformed Lean axiom report")?;
        if axioms.trim().is_empty() {
            continue;
        }
        for raw in axioms.split(',') {
            let axiom = raw.trim();
            if axiom.is_empty() {
                return Err("malformed Lean axiom report".into());
            }
            if axiom == "sorryAx"
                || axiom.contains("._native.")
                || !allowed.iter().any(|name| name == axiom)
            {
                return Err(format!("unauthorized Lean axiom {axiom}"));
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerusValidationError {
    ProcessFailed,
    MissingSummary,
    MalformedSummary,
    ErrorsReported(usize),
    ZeroVerified,
    PartialVerification,
}

impl fmt::Display for VerusValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProcessFailed => write!(f, "Verus rejected the obligation"),
            Self::MissingSummary => write!(f, "missing Verus verification summary"),
            Self::MalformedSummary => write!(f, "malformed Verus summary"),
            Self::ErrorsReported(n) => write!(f, "Verus reported {n} verification error(s)"),
            Self::ZeroVerified => write!(f, "Verus executed zero obligations"),
            Self::PartialVerification => {
                write!(
                    f,
                    "Verus ran partial verification when full verification was required"
                )
            }
        }
    }
}

impl std::error::Error for VerusValidationError {}

pub fn validate_verus_typed(
    stdout: &str,
    success: bool,
    allow_partial: bool,
) -> Result<usize, VerusValidationError> {
    let Some(summary) = stdout
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("verification results:: "))
    else {
        return Err(if success {
            VerusValidationError::MissingSummary
        } else {
            VerusValidationError::ProcessFailed
        });
    };

    let Some((verified_raw, errors_raw)) = summary.split_once(" verified, ") else {
        return Err(if success {
            VerusValidationError::MalformedSummary
        } else {
            VerusValidationError::ProcessFailed
        });
    };

    let trimmed_errors = errors_raw.trim();
    let (errors_part, is_partial) = match trimmed_errors.split_once(" (partial verification") {
        Some((rest, _)) => (rest.trim(), true),
        None => (trimmed_errors, false),
    };

    let error_count = errors_part
        .strip_suffix(" errors")
        .or_else(|| errors_part.strip_suffix(" error"))
        .and_then(|n| n.trim().parse::<usize>().ok());

    match error_count {
        Some(n) if n > 0 => return Err(VerusValidationError::ErrorsReported(n)),
        Some(0) => {}
        None => {
            return Err(if success {
                VerusValidationError::MalformedSummary
            } else {
                VerusValidationError::ProcessFailed
            });
        }
        _ => unreachable!(),
    }

    if !success {
        return Err(VerusValidationError::ProcessFailed);
    }
    if is_partial && !allow_partial {
        return Err(VerusValidationError::PartialVerification);
    }
    let verified = verified_raw
        .trim()
        .parse::<usize>()
        .map_err(|_| VerusValidationError::MalformedSummary)?;
    if verified == 0 {
        return Err(VerusValidationError::ZeroVerified);
    }
    Ok(verified)
}

pub fn validate_verus(stdout: &str, success: bool) -> Result<(), String> {
    validate_verus_typed(stdout, success, false)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn validate_tlc_obligations(config: &str, obligations: &[Obligation]) -> Result<(), String> {
    let code = tla_code(config);
    let headers = [
        "INIT",
        "NEXT",
        "SPECIFICATION",
        "CONSTANT",
        "CONSTANTS",
        "CONSTRAINT",
        "CONSTRAINTS",
        "ACTION_CONSTRAINT",
        "ACTION_CONSTRAINTS",
        "SYMMETRY",
        "VIEW",
        "CHECK_DEADLOCK",
        "POSTCONDITION",
        "ALIAS",
        "INVARIANT",
        "INVARIANTS",
        "PROPERTY",
        "PROPERTIES",
    ];
    let mut checking = false;
    let mut names = BTreeSet::new();
    for token in code.split_whitespace() {
        if headers.contains(&token) {
            checking = ["INVARIANT", "INVARIANTS", "PROPERTY", "PROPERTIES"].contains(&token);
        } else if checking {
            names.insert(token);
        }
    }
    if obligations.is_empty() {
        return Err("TLC requires nonempty fixed obligations".into());
    }
    for obligation in obligations {
        if !names.contains(obligation.name.as_str()) {
            return Err(format!(
                "TLC configuration omits required obligation {}",
                obligation.name
            ));
        }
    }
    Ok(())
}

pub fn tlc_help_version(output: &str, exit_code: Option<i32>) -> Result<String, String> {
    let version = output.lines().find_map(|line| {
        line.trim()
            .strip_prefix("TLC - ")?
            .split_once(" - Version ")
            .map(|(_, version)| version.trim())
            .filter(|version| !version.is_empty())
    });
    match (exit_code, version) {
        (Some(0 | 1), Some(version)) => Ok(format!("TLC Version {version}")),
        _ => Err(format!(
            "unavailable: TLC help/version query failed (exit {exit_code:?}): {output}"
        )),
    }
}

pub fn tlc_distinct_states(stdout: &str) -> Option<u64> {
    stdout.lines().rev().find_map(|line| {
        let (_, after_generated) = line.split_once(" states generated, ")?;
        let (distinct, _) = after_generated.split_once(" distinct states found")?;
        distinct.trim().replace(',', "").parse().ok()
    })
}

pub fn validate_tlc(stdout: &str, success: bool) -> Result<(), String> {
    if !success
        || !stdout.contains("Model checking completed. No error has been found.")
        || !tlc_distinct_states(stdout).is_some_and(|count| count > 0)
    {
        return Err("TLC did not finish a nonempty exhaustive exploration".into());
    }
    Ok(())
}

pub fn validate_kani_cover_vacuity(output: &str) -> Result<usize, String> {
    let mut in_cover_check = false;
    let mut satisfied = 0usize;
    for raw_line in output.lines() {
        let line = raw_line.trim();
        if line.starts_with("Check ") {
            let lower = line.to_ascii_lowercase();
            in_cover_check = lower.contains(".cover.") || lower.contains("cover");
            continue;
        }
        if let Some(status) = line
            .strip_prefix("- Status:")
            .or_else(|| line.strip_prefix("Status:"))
        {
            if !in_cover_check {
                continue;
            }
            let status = status.trim().to_ascii_uppercase();
            if status.contains("UNSATISFIABLE") {
                return Err("Kani reported UNSATISFIABLE kani::cover! property".into());
            }
            if status.contains("UNREACHABLE") {
                return Err("Kani reported UNREACHABLE kani::cover! property".into());
            }
            if status == "SATISFIED" {
                satisfied += 1;
            }
            in_cover_check = false;
            continue;
        }
        if let Some(rest) = line.strip_prefix("** ") {
            if let Some(counts) = rest.strip_suffix(" cover properties satisfied") {
                if let Some((sat_raw, total_raw)) = counts.split_once(" of ") {
                    let sat = sat_raw.trim().parse::<usize>().ok();
                    let total = total_raw.trim().parse::<usize>().ok();
                    match (sat, total) {
                        (Some(0), _) => {
                            return Err(
                                "Kani harness is vacuous: 0 cover properties satisfied".into()
                            );
                        }
                        (Some(s), Some(t)) if s < t => {
                            return Err(format!(
                                "Kani reported unsatisfied cover properties ({s} of {t} satisfied)"
                            ));
                        }
                        (Some(s), Some(_)) => {
                            satisfied = satisfied.max(s);
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    if satisfied == 0 {
        return Err("Kani harness is vacuous: 0 SATISFIED kani::cover! properties".into());
    }
    Ok(satisfied)
}

pub fn validate_kani(stdout: &str, success: bool) -> Result<usize, String> {
    if !success {
        return Err("Kani process did not exit successfully".into());
    }
    validate_kani_cover_vacuity(stdout)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TlcModuleClass {
    PinnedArtifact,
    StandardLibrary,
    WorkerEditable,
}

const TLC_STANDARD_MODULES: &[&str] = &[
    "Naturals.tla",
    "Integers.tla",
    "Reals.tla",
    "Sequences.tla",
    "FiniteSets.tla",
    "Bags.tla",
    "TLC.tla",
    "TLCExt.tla",
    "Json.tla",
    "IOUtils.tla",
    "Randomization.tla",
    "Relations.tla",
    "SequencesExt.tla",
    "FiniteSetsExt.tla",
    "Functions.tla",
    "Option.tla",
    "Bitwise.tla",
    "DyadicRationals.tla",
    "RealTime.tla",
    "Apalache.tla",
    "CSV.tla",
    "Folds.tla",
    "Graphs.tla",
    "NaturalsInduction.tla",
    "SequenceTheorems.tla",
    "FiniteSetTheorems.tla",
    "WellFoundedInduction.tla",
    "TLAPS.tla",
    "PTL.tla",
];

pub fn tlc_parsed_files(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim();
            let path = trimmed.strip_prefix("Parsing file ")?.trim();
            if path.is_empty() {
                None
            } else {
                Some(path.to_owned())
            }
        })
        .collect()
}

pub fn classify_tlc_parsed_file(
    raw_path: &str,
    checkout_root: &str,
    pinned_artifacts: &BTreeSet<String>,
) -> TlcModuleClass {
    let norm = raw_path.trim().replace('\\', "/");
    let root = checkout_root.trim().replace('\\', "/");
    let root = root.trim_end_matches('/');

    if let Some(rel) = norm
        .strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
    {
        return if pinned_artifacts.contains(rel) {
            TlcModuleClass::PinnedArtifact
        } else {
            TlcModuleClass::WorkerEditable
        };
    }

    if norm.starts_with("jar:") || norm.contains(".jar!") || norm.contains(".jar/") {
        return TlcModuleClass::StandardLibrary;
    }

    let file_name = norm.rsplit('/').next().unwrap_or(&norm);
    if TLC_STANDARD_MODULES.contains(&file_name) {
        return TlcModuleClass::StandardLibrary;
    }

    TlcModuleClass::WorkerEditable
}

pub fn validate_tlc_module_cone(
    output: &str,
    checkout_root: &str,
    pinned_artifacts: &BTreeSet<String>,
    _has_expected_states: bool,
) -> Result<(), String> {
    let parsed = tlc_parsed_files(output);
    if parsed.is_empty() {
        return Err("TLC output did not report any parsed modules".into());
    }
    let mut worker_editable = BTreeSet::new();
    for path in parsed {
        if classify_tlc_parsed_file(&path, checkout_root, pinned_artifacts)
            == TlcModuleClass::WorkerEditable
        {
            worker_editable.insert(path);
        }
    }
    if !worker_editable.is_empty() {
        let joined: Vec<&str> = worker_editable.iter().map(String::as_str).collect();
        return Err(format!(
            "TLC parsed unpinned worker-editable module(s) [{}]",
            joined.join(", ")
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn libtest_rejects_malformed_or_contradictory_case_summaries() {
        let required = BTreeSet::from(["required".into()]);
        for summary in [
            "test result: arbitrary",
            "test result: ok. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
        ] {
            let output = format!("test required ... ok\n{summary}\n");
            assert!(parse_libtest(&output, &required).is_err(), "{summary}");
        }
    }

    #[test]
    fn validate_lean_axioms_rejects_sorry_and_native_even_if_allowlisted() {
        let obligations = [Obligation {
            name: "r".into(),
            statement: "T".into(),
        }];
        for (stdout, allowed, expected_ok) in [
            ("'r' [sorryAx]", vec![], false),
            ("'r' [sorryAx]", vec!["sorryAx".into()], false),
            ("'r' [foo._native.bv_decide.ax_1]", vec![], false),
            (
                "'r' [foo._native.bv_decide.ax_1]",
                vec!["foo._native.bv_decide.ax_1".into()],
                false,
            ),
            ("'r' [C]", vec!["C".into()], true),
            ("'r' [C]", vec![], false),
            ("'r' does not depend on any axioms", vec![], true),
            ("no report", vec![], false),
            ("'r' malformed", vec![], false),
            ("'r' []", vec![], true),
            ("'r' [ , ]", vec![], false),
        ] {
            assert_eq!(
                validate_lean_axioms(stdout, &obligations, &allowed).is_ok(),
                expected_ok,
                "stdout={stdout:?}, allowed={allowed:?}"
            );
        }
        assert!(validate_lean_axioms("'r' does not depend on any axioms", &[], &[]).is_err());
    }

    #[test]
    fn validate_verus_typed_distinguishes_all_error_kinds() {
        assert_eq!(
            validate_verus_typed("verification results:: 2 verified, 0 errors", true, false),
            Ok(2)
        );
        assert_eq!(
            validate_verus_typed(
                "verification results:: 1 verified, 0 errors (partial verification with `--verify-*`)",
                true,
                true
            ),
            Ok(1)
        );
        assert_eq!(
            validate_verus_typed(
                "verification results:: 1 verified, 0 errors (partial verification with `--verify-*`)",
                true,
                false
            ),
            Err(VerusValidationError::PartialVerification)
        );
        assert_eq!(
            validate_verus_typed("verification results:: 0 verified, 0 errors", true, true),
            Err(VerusValidationError::ZeroVerified)
        );
        assert_eq!(
            validate_verus_typed("verification results:: 0 verified, 2 errors", false, true),
            Err(VerusValidationError::ErrorsReported(2))
        );
        assert_eq!(
            validate_verus_typed("no summary", true, true),
            Err(VerusValidationError::MissingSummary)
        );
        assert_eq!(
            validate_verus_typed("ok", false, true),
            Err(VerusValidationError::ProcessFailed)
        );
        assert_eq!(
            validate_verus_typed(
                "verification results:: 2 verified, 0 errors\nverification results:: 0 verified, 1 error",
                false,
                false
            ),
            Err(VerusValidationError::ErrorsReported(1))
        );
        assert!(validate_verus("verification results:: 1 verified, 0 errors", true).is_ok());
        assert!(validate_verus(
            "verification results:: 1 verified, 0 errors (partial verification with `--verify-*`)",
            true
        )
        .is_err());
        assert!(validate_verus("ok", false).is_err());
    }

    #[test]
    fn validate_tlc_and_obligations_and_version_work() {
        let ok_stdout = "1,234 states generated, 567 distinct states found
Model checking completed. No error has been found.
";
        assert!(validate_tlc(ok_stdout, true).is_ok());
        assert!(validate_tlc(ok_stdout, false).is_err());
        let progress_stdout = "Progress(0) at 2026-01-01 00:00:00: 0 states generated, 0 distinct states found\n10 states generated, 5 distinct states found\nModel checking completed. No error has been found.\n";
        assert_eq!(tlc_distinct_states(progress_stdout), Some(5));
        assert!(validate_tlc(progress_stdout, true).is_ok());
        assert!(validate_tlc(
            "0 distinct states found
Model checking completed. No error has been found.",
            true
        )
        .is_err());
        assert!(validate_tlc(
            "5 distinct states found
",
            true
        )
        .is_err());

        let obligations = [Obligation {
            name: "TypeOK".into(),
            statement: "inv".into(),
        }];
        let cfg = "\\* comment\nINIT Init\nNEXT Next\nINVARIANT TypeOK\n";
        assert!(validate_tlc_obligations(cfg, &obligations).is_ok());
        assert!(validate_tlc_obligations(
            "INIT Init
NEXT Next
",
            &obligations
        )
        .is_err());
        assert!(validate_tlc_obligations(cfg, &[]).is_err());

        assert_eq!(
            tlc_help_version(
                "TLC - foo - Version 2.18 of 2023
",
                Some(0)
            ),
            Ok("TLC Version 2.18 of 2023".into())
        );
        assert_eq!(
            tlc_help_version(
                "TLC - foo - Version 2.19
",
                Some(1)
            ),
            Ok("TLC Version 2.19".into())
        );
        assert!(tlc_help_version(
            "TLC - foo - Version 2.19
",
            Some(2)
        )
        .is_err());
        assert!(tlc_help_version("unrelated", Some(0)).is_err());
    }

    #[test]
    fn runner_config_matches_expected_paths() {
        for path in [
            "Cargo.toml",
            "sub/.cargo/config.toml",
            ".cargo/config",
            "vitest.config.ts",
            "tsconfig.base.json",
            "tests/__init__.py",
            "pkg/pytest.toml",
            "pkg/.pytest.toml",
            "lakefile.lean",
        ] {
            assert!(runner_config(path), "expected runner_config({path})");
        }
        for path in ["src/lib.rs", "pkg/__init__.py", "config.toml"] {
            assert!(!runner_config(path), "expected !runner_config({path})");
        }
    }

    #[test]
    fn validate_verus_whole_crate_and_partial_rejection() {
        for (stdout, success, allow_partial, expected) in [
            ("verification results:: 5 verified, 0 errors", true, false, Ok(5)),
            (
                "verification results:: 1 verified, 0 errors (partial verification with `--verify-*`)",
                true,
                false,
                Err(VerusValidationError::PartialVerification),
            ),
            (
                "verification results:: 3 verified, 0 errors (partial verification with --verify-function)",
                true,
                false,
                Err(VerusValidationError::PartialVerification),
            ),
            (
                "verification results:: 0 verified, 0 errors",
                true,
                false,
                Err(VerusValidationError::ZeroVerified),
            ),
        ] {
            assert_eq!(
                validate_verus_typed(stdout, success, allow_partial),
                expected,
                "stdout={stdout:?}"
            );
        }
    }

    #[test]
    fn validate_kani_cover_vacuity_gate() {
        for (output, success, expected_ok) in [
            (
                "Check 1: harness.assertion.1\n\t - Status: SUCCESS\n** 1 of 1 failed (0)\n",
                true,
                false,
            ),
            (
                "Check 1: harness.cover.1\n\t - Status: UNSATISFIABLE\n\t - Description: \"reach\"\n",
                true,
                false,
            ),
            (
                "Check 1: harness.cover.1\n\t - Status: UNREACHABLE\n\t - Description: \"reach\"\n",
                true,
                false,
            ),
            (
                "Check 1: harness.cover.1\n\t - Status: SATISFIED\n\t - Description: \"reach\"\n** 0 of 1 cover properties satisfied\n",
                true,
                false,
            ),
            (
                "Check 1: harness.cover.1\n\t - Status: SATISFIED\n\t - Description: \"reach\"\nCheck 2: harness.cover.2\n\t - Status: SATISFIED\n** 2 of 2 cover properties satisfied\n",
                true,
                true,
            ),
            (
                "Check 1: harness.cover.1\n\t - Status: SATISFIED\n",
                false,
                false,
            ),
        ] {
            assert_eq!(
                validate_kani(output, success).is_ok(),
                expected_ok,
                "output={output:?}, success={success}"
            );
        }
    }

    #[test]
    fn validate_tlc_module_cone_enforces_reachable_states_for_worker_modules() {
        let root = "/repo";
        let pinned = BTreeSet::from(["spec/Model.tla".to_string()]);
        let pinned_and_std = "\
Parsing file /repo/spec/Model.tla
Parsing file jar:file:/opt/tla2tools.jar!/tla2sany/StandardModules/Naturals.tla
Parsing file /tmp/tlc-123/Sequences.tla
";
        let with_worker = "\
Parsing file /repo/spec/Model.tla
Parsing file /repo/spec/Helper.tla
Parsing file /tmp/tlc-123/Naturals.tla
";
        let shadowed_std = "\
Parsing file /repo/spec/Model.tla
Parsing file /repo/spec/Naturals.tla
";
        let outside_unknown = "\
Parsing file /repo/spec/Model.tla
Parsing file /other/Evil.tla
";
        for (output, has_expected_states, expected_ok) in [
            ("", false, false),
            ("", true, false),
            (pinned_and_std, false, true),
            (pinned_and_std, true, true),
            (with_worker, false, false),
            (with_worker, true, false),
            (shadowed_std, false, false),
            (shadowed_std, true, false),
            (outside_unknown, false, false),
            (outside_unknown, true, false),
        ] {
            assert_eq!(
                validate_tlc_module_cone(output, root, &pinned, has_expected_states).is_ok(),
                expected_ok,
                "output={output:?}, has_expected_states={has_expected_states}"
            );
        }
    }

    #[test]
    fn relevant_config_is_case_insensitive() {
        assert!(relevant_config("PKG/Conftest.py", "pkg"));
        assert!(relevant_config("pkg/.CARGO/config.toml", "PKG/sub"));
        assert!(relevant_config("Apps/Web/Package.json", "apps/web"));
        assert!(!relevant_config("OTHER/Conftest.py", "pkg"));
    }
}
