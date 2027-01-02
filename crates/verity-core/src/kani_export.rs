use crate::json::{parse_json, JsonValue};
pub use crate::kani_discover::{discover_kani_proofs, KaniProofTarget};
use crate::verdict::{
    classify_kani_report, CheckKind, CheckStatus, CheckerVerdict, KaniCheck, KaniReport,
    VerdictStatus,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KaniExport {
    pub report: KaniReport,
    pub crate_name: String,
    pub source: String,
    pub start_line: usize,
    pub end_line: usize,
    pub succeeded: bool,
    pub total_properties: usize,
    pub has_unwind_or_recursion: bool,
}

fn kani_text<'a>(object: &'a JsonValue, field: &str) -> Result<&'a str, String> {
    object
        .get(field)
        .and_then(JsonValue::as_str)
        .ok_or_else(|| format!("missing or invalid Kani field '{field}'"))
}

fn kani_bool(object: &JsonValue, field: &str) -> Result<bool, String> {
    object
        .get(field)
        .and_then(JsonValue::as_bool)
        .ok_or_else(|| format!("missing or invalid Kani field '{field}'"))
}

fn kani_array<'a>(object: &'a JsonValue, field: &str) -> Result<&'a [JsonValue], String> {
    object
        .get(field)
        .and_then(JsonValue::as_array)
        .ok_or_else(|| format!("missing or invalid Kani array '{field}'"))
}

fn kani_one<'a>(object: &'a JsonValue, field: &str) -> Result<&'a JsonValue, String> {
    match kani_array(object, field)? {
        [item] => Ok(item),
        _ => Err(format!("expected one item in Kani array '{field}'")),
    }
}

fn kani_line(source: &JsonValue, field: &str) -> Result<usize, String> {
    match source.get(field) {
        Some(JsonValue::Number(line))
            if *line >= 1.0 && *line < usize::MAX as f64 && line.fract() == 0.0 =>
        {
            Ok(*line as usize)
        }
        _ => Err(format!("missing or invalid Kani source line '{field}'")),
    }
}

pub fn parse_kani_export(raw: &str) -> Result<KaniExport, String> {
    let root = parse_json(raw).map_err(|e| e.to_string())?;
    let metadata = root.get("metadata").ok_or("missing Kani export metadata")?;
    if kani_text(metadata, "version")? != "1.0" || kani_text(metadata, "kani_version")? != "0.68.0"
    {
        return Err("unsupported Kani export schema or version (expected Kani 0.68.0)".to_string());
    }

    let harness = kani_one(&root, "harness_metadata")?;
    let harness_name = kani_text(harness, "pretty_name")?;
    let crate_name = kani_text(harness, "crate_name")?;
    let attributes = harness
        .get("attributes")
        .ok_or("missing Kani harness attributes")?;
    if harness_name.is_empty()
        || crate_name.is_empty()
        || kani_text(attributes, "kind")? != "Proof"
        || kani_bool(harness, "is_automatically_generated")?
    {
        return Err("invalid Kani proof harness metadata".to_string());
    }
    let should_panic = kani_bool(attributes, "should_panic")?;
    let source = harness.get("source").ok_or("missing Kani harness source")?;
    let source_file = kani_text(source, "file")?;
    let start_line = kani_line(source, "start_line")?;
    let end_line = kani_line(source, "end_line")?;
    if source_file.is_empty() || start_line > end_line {
        return Err("invalid Kani harness source span".to_string());
    }

    let verification = root
        .get("verification_results")
        .ok_or("missing Kani verification results")?;
    let result = kani_one(verification, "results")?;
    let errors = kani_one(&root, "error_details")?;
    let properties = kani_one(&root, "property_details")?;
    if kani_text(result, "harness_id")? != harness_name
        || kani_text(errors, "harness_id")? != harness_name
        || kani_text(properties, "harness_id")? != harness_name
    {
        return Err("Kani export records disagree on harness identity".to_string());
    }
    let succeeded = match kani_text(result, "status")? {
        "Success" => true,
        "Failure" => false,
        other => return Err(format!("invalid Kani harness status '{other}'")),
    };
    let summary = verification
        .get("summary")
        .ok_or("missing Kani verification summary")?;
    for (field, count) in [
        ("total_harnesses", 1.0),
        ("executed", 1.0),
        ("successful", f64::from(succeeded)),
        ("failed", f64::from(!succeeded)),
    ] {
        if summary.get(field) != Some(&JsonValue::Number(count)) {
            return Err(format!("inconsistent Kani verification count '{field}'"));
        }
    }
    if kani_text(summary, "status")? != "completed" || kani_bool(errors, "has_errors")? == succeeded
    {
        return Err("incomplete or inconsistent Kani verification outcome".to_string());
    }

    let checks_array = kani_array(result, "checks")?;
    let property_count = properties
        .get("property_details")
        .and_then(|counts| counts.get("total_properties"));
    if property_count != Some(&JsonValue::Number(checks_array.len() as f64)) {
        return Err("Kani verification checks disagree with the property count".to_string());
    }
    let property_counts = properties
        .get("property_details")
        .ok_or_else(|| "missing Kani property_details".to_string())?;
    let total_properties = checks_array.len();
    let mut checks = Vec::with_capacity(checks_array.len());
    let mut has_unwind_or_recursion = false;
    let mut count_passed = 0usize;
    let mut count_failed = 0usize;
    let mut count_unreachable = 0usize;
    let mut count_undetermined = 0usize;
    let mut count_solver_error = 0usize;
    let mut count_satisfied = 0usize;
    let mut count_unsatisfiable = 0usize;
    let mut count_covered = 0usize;
    let mut count_uncovered = 0usize;
    let mut solver_error = !succeeded
        && (kani_text(errors, "exit_status")? != "properties_failed"
            || !matches!(
                kani_text(errors, "error_type")?,
                "assertion_failure" | "verification_failure"
            ));
    for item in checks_array {
        let category = kani_text(item, "category")?;
        let kind = match category {
            "assertion" => CheckKind::Assertion,
            "cover" => CheckKind::Cover,
            _ => CheckKind::Safety,
        };
        let status = match kani_text(item, "status")? {
            "Success" => {
                count_passed += 1;
                CheckStatus::Success
            }
            "Failure" if matches!(category, "unwind" | "recursion") => {
                count_failed += 1;
                has_unwind_or_recursion = true;
                CheckStatus::Undetermined
            }
            "Failure" => {
                count_failed += 1;
                CheckStatus::Failure
            }
            "Unreachable" => {
                count_unreachable += 1;
                CheckStatus::Unreachable
            }
            "Satisfied" => {
                count_satisfied += 1;
                CheckStatus::Satisfied
            }
            "Unsatisfiable" => {
                count_unsatisfiable += 1;
                CheckStatus::Unsatisfiable
            }
            "Undetermined" | "Unknown" => {
                count_undetermined += 1;
                if matches!(category, "unwind" | "recursion") {
                    has_unwind_or_recursion = true;
                }
                CheckStatus::Undetermined
            }
            "Covered" => {
                count_covered += 1;
                if matches!(category, "unwind" | "recursion") {
                    has_unwind_or_recursion = true;
                }
                CheckStatus::Undetermined
            }
            "Uncovered" => {
                count_uncovered += 1;
                if matches!(category, "unwind" | "recursion") {
                    has_unwind_or_recursion = true;
                }
                CheckStatus::Undetermined
            }
            "Error" => {
                count_solver_error += 1;
                if matches!(category, "unwind" | "recursion") {
                    has_unwind_or_recursion = true;
                }
                solver_error = true;
                CheckStatus::Undetermined
            }
            other => return Err(format!("invalid Kani check status '{other}'")),
        };
        checks.push(KaniCheck {
            kind,
            description: kani_text(item, "description")?.to_string(),
            status,
        });
    }
    for (field, actual) in [
        ("passed", count_passed),
        ("failed", count_failed),
        ("unreachable", count_unreachable),
        ("undetermined", count_undetermined),
        ("solver_error", count_solver_error),
        ("satisfied", count_satisfied),
        ("unsatisfiable", count_unsatisfiable),
        ("covered", count_covered),
        ("uncovered", count_uncovered),
    ] {
        if property_counts.get(field) != Some(&JsonValue::Number(actual as f64)) {
            return Err(format!(
                "Kani verification checks disagree with property_details '{field}'"
            ));
        }
    }

    let has_failed_check = checks
        .iter()
        .any(|check| check.kind != CheckKind::Cover && check.status == CheckStatus::Failure);
    if succeeded && has_failed_check {
        return Err("Kani reported a successful harness with failed checks".to_string());
    }
    if !succeeded
        && !has_failed_check
        && !checks
            .iter()
            .any(|check| check.status == CheckStatus::Undetermined)
    {
        solver_error = true;
    }

    Ok(KaniExport {
        report: KaniReport {
            harness_name: harness_name.to_string(),
            should_panic,
            solver_error,
            checks,
        },
        crate_name: crate_name.to_string(),
        source: source_file.to_string(),
        start_line,
        end_line,
        succeeded,
        total_properties,
        has_unwind_or_recursion,
    })
}

pub fn no_checker_evidence(status: VerdictStatus, reason: impl Into<String>) -> CheckerVerdict {
    CheckerVerdict {
        status,
        reason: reason.into(),
        checks_passed: 0,
        probes_satisfied: 0,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn validate_kani_export_summary_core(
    exit_ok: bool,
    total_properties: usize,
    checks_len: usize,
    verified: usize,
    failed: usize,
    undetermined: usize,
    unreachable: usize,
    has_passing_assertion: bool,
    has_unwind_or_recursion: bool,
) -> Result<(), &'static str> {
    if !exit_ok {
        return Err("Kani process did not exit successfully");
    }
    if total_properties != checks_len {
        return Err("Kani verification checks disagree with the property count");
    }
    let Some(sum) = verified
        .checked_add(failed)
        .and_then(|s| s.checked_add(undetermined))
        .and_then(|s| s.checked_add(unreachable))
    else {
        return Err("Kani property summary counts overflow");
    };
    if sum != total_properties {
        return Err("Kani property summary counts do not sum to total_properties");
    }
    if failed > 0 {
        return Err("Kani reported failed properties");
    }
    if undetermined > 0 {
        return Err("Kani reported undetermined properties");
    }
    if has_unwind_or_recursion {
        return Err("Kani reported an unwind or recursion bound failure");
    }
    if verified == 0 || !has_passing_assertion {
        return Err("Kani did not report a successful assertion for the requested proof");
    }
    Ok(())
}

fn strip_windows_verbatim_prefix(path: &str) -> String {
    if let Some(unc) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{unc}");
    }
    if let Some(native) = path.strip_prefix(r"\\?\") {
        return native.to_string();
    }
    path.to_string()
}

fn is_absolute_path_str(path: &str) -> bool {
    if path.starts_with('/') || path.starts_with('\\') {
        return true;
    }
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}

pub fn normalize_kani_source_path(worktree_dir: &str, raw: &str) -> String {
    let base = strip_windows_verbatim_prefix(worktree_dir);
    let raw_clean = strip_windows_verbatim_prefix(raw);
    let combined = if is_absolute_path_str(&raw_clean) || base.is_empty() {
        raw_clean
    } else {
        format!("{base}/{raw_clean}")
    };
    let unified = combined.replace('\\', "/");
    let prefix = if unified.starts_with("//") {
        "//"
    } else if unified.starts_with('/') {
        "/"
    } else {
        ""
    };
    let rest = &unified[prefix.len()..];
    let is_drive = |seg: &str| {
        let bytes = seg.as_bytes();
        bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
    };
    let mut parts: Vec<&str> = Vec::new();
    for segment in rest.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            if !prefix.is_empty() {
                parts.pop();
            } else if parts.first().is_some_and(|first| is_drive(first)) {
                if parts.len() > 1 {
                    parts.pop();
                }
            } else if parts.last().is_some_and(|last| *last != "..") {
                parts.pop();
            } else {
                parts.push("..");
            }
            continue;
        }
        parts.push(segment);
    }
    format!("{prefix}{}", parts.join("/"))
}

pub fn classify_kani_export_with_crate(
    raw: &str,
    exit_code: Option<i32>,
    worktree_dir: &str,
    target: &KaniProofTarget,
    expected_crate: Option<&str>,
) -> CheckerVerdict {
    let export = match parse_kani_export(raw) {
        Ok(export) => export,
        Err(reason) => return no_checker_evidence(VerdictStatus::InvalidReport, reason),
    };
    if expected_crate.is_some_and(|expected| export.crate_name != expected)
        || export.report.harness_name.rsplit("::").next() != Some(target.name.as_str())
        || normalize_kani_source_path(worktree_dir, &export.source)
            != normalize_kani_source_path(worktree_dir, target.source.as_str())
        || !(export.start_line..=export.end_line).contains(&target.line)
    {
        return no_checker_evidence(
            VerdictStatus::InvalidReport,
            format!(
                "Kani report does not identify requested harness '{}' in {}",
                target.name,
                target.source.as_str()
            ),
        );
    }
    if exit_code != Some(i32::from(!export.succeeded)) {
        return no_checker_evidence(
            VerdictStatus::Inconclusive,
            format!("Kani exit {exit_code:?} disagrees with the verification report"),
        );
    }
    let expected_probes: Vec<&str> = target.probes.iter().map(String::as_str).collect();
    let verdict = classify_kani_report(&export.report, &expected_probes);
    if verdict.status == VerdictStatus::Pass {
        let mut verified = 0usize;
        let mut failed = 0usize;
        let mut undetermined = 0usize;
        let mut unreachable = 0usize;
        let mut has_passing_assertion = false;
        for check in &export.report.checks {
            match check.status {
                CheckStatus::Success => {
                    verified += 1;
                    if check.kind == CheckKind::Assertion {
                        has_passing_assertion = true;
                    }
                }
                CheckStatus::Satisfied => verified += 1,
                CheckStatus::Failure | CheckStatus::Unsatisfiable => failed += 1,
                CheckStatus::Undetermined => undetermined += 1,
                CheckStatus::Unreachable => unreachable += 1,
            }
        }
        if let Err(reason) = validate_kani_export_summary_core(
            exit_code == Some(0),
            export.total_properties,
            export.report.checks.len(),
            verified,
            failed,
            undetermined,
            unreachable,
            has_passing_assertion,
            export.has_unwind_or_recursion,
        ) {
            return no_checker_evidence(VerdictStatus::InvalidReport, reason);
        }
    }
    verdict
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::RelPath;

    const KANI_CRATE: &str = "verity_candidate";
    const KANI_PASS: &str = include_str!("../tests/fixtures/kani-0.68.0-pass.json");

    fn classify_kani_export(
        raw: &str,
        exit_code: Option<i32>,
        worktree_dir: &str,
        target: &KaniProofTarget,
    ) -> CheckerVerdict {
        classify_kani_export_with_crate(raw, exit_code, worktree_dir, target, Some(KANI_CRATE))
    }

    #[test]
    fn pinned_kani_exports_distinguish_assertion_failure_from_insufficient_unwind() {
        let cases = [
            (
                include_str!("../tests/fixtures/kani-0.68.0-failure.json"),
                "verify_failure",
                10,
                VerdictStatus::Counterexample,
            ),
            (
                include_str!("../tests/fixtures/kani-0.68.0-bound.json"),
                "verify_bound",
                18,
                VerdictStatus::Inconclusive,
            ),
        ];
        for (raw, name, line, expected) in cases {
            let target = KaniProofTarget {
                name: name.to_string(),
                source: RelPath::parse("proof.rs").unwrap(),
                line,
                probes: Vec::new(),
            };
            let verdict = classify_kani_export(raw, Some(1), "/worktree", &target);
            assert_eq!(verdict.status, expected, "{}", verdict.reason);
        }
    }

    #[test]
    fn pinned_kani_export_requires_requested_source_and_successful_process() {
        let mut target = KaniProofTarget {
            name: "verify_pass".to_string(),
            source: RelPath::parse("proof.rs").unwrap(),
            line: 3,
            probes: vec!["forty_two".to_string()],
        };
        let classify = |raw, exit_code, target: &KaniProofTarget| {
            classify_kani_export(raw, exit_code, "/worktree", target).status
        };
        assert_eq!(classify(KANI_PASS, Some(0), &target), VerdictStatus::Pass);
        let dot_prefixed = KANI_PASS.replace(r#""file": "proof.rs""#, r#""file": "./proof.rs""#);
        assert_eq!(
            classify(&dot_prefixed, Some(0), &target),
            VerdictStatus::Pass
        );
        assert_eq!(
            classify(KANI_PASS, Some(1), &target),
            VerdictStatus::Inconclusive
        );
        let other_crate = KANI_PASS.replace(
            r#""crate_name": "verity_candidate""#,
            r#""crate_name": "other_crate""#,
        );
        assert_eq!(
            classify(&other_crate, Some(0), &target),
            VerdictStatus::InvalidReport
        );
        target.name = "pass".to_string();
        assert_eq!(
            classify(KANI_PASS, Some(0), &target),
            VerdictStatus::InvalidReport
        );
        target.name = "verify_pass".to_string();
        target.line = 8;
        assert_eq!(
            classify(KANI_PASS, Some(0), &target),
            VerdictStatus::InvalidReport
        );
        target.line = 3;
        target.source = RelPath::parse("src/other.rs").unwrap();
        assert_eq!(
            classify(KANI_PASS, Some(0), &target),
            VerdictStatus::InvalidReport
        );
        target.source = RelPath::parse("proof.rs").unwrap();
        target.probes.push("missing_probe".to_string());
        assert_eq!(
            classify(KANI_PASS, Some(0), &target),
            VerdictStatus::InvalidReport
        );
    }

    #[test]
    fn pinned_kani_export_requires_consistent_completed_harness_evidence() {
        assert!(parse_kani_export(r#"{"harness":"verify_pass","checks":[]}"#).is_err());
        for (from, to) in [
            (r#""executed": 1"#, r#""executed": 0"#),
            (r#""total_properties": 2"#, r#""total_properties": 3"#),
            (r#""status": "completed""#, r#""status": "incomplete""#),
            (
                r#""harness_id": "proofs::verify_pass""#,
                r#""harness_id": "proofs::other""#,
            ),
            (r#""kani_version": "0.68.0""#, r#""kani_version": "0.67.0""#),
        ] {
            let raw = KANI_PASS.replacen(from, to, 1);
            assert_ne!(raw, KANI_PASS, "fixture field {from} is missing");
            assert!(parse_kani_export(&raw).is_err(), "accepted {to}");
        }
    }

    #[test]
    fn candidate_kani_report_requires_more_than_implicit_safety_and_cover_checks() {
        let target = KaniProofTarget {
            name: "verify_pass".into(),
            source: RelPath::parse("proof.rs").unwrap(),
            line: 3,
            probes: vec!["forty_two".into()],
        };
        let safety_only =
            KANI_PASS.replace(r#""category": "assertion""#, r#""category": "overflow""#);
        assert_ne!(safety_only, KANI_PASS);
        let verdict = classify_kani_export(&safety_only, Some(0), "/worktree", &target);
        assert_eq!(verdict.status, VerdictStatus::InvalidReport);
        assert!(verdict.reason.contains("successful assertion"));
    }

    #[test]
    fn normalize_kani_source_path_handles_dot_segments_and_separators() {
        assert_eq!(
            normalize_kani_source_path("/worktree", "./proof.rs"),
            "/worktree/proof.rs"
        );
        assert_eq!(
            normalize_kani_source_path("/worktree/", "src/./lib.rs"),
            "/worktree/src/lib.rs"
        );
        assert_eq!(
            normalize_kani_source_path("/worktree", "/worktree/proof.rs"),
            "/worktree/proof.rs"
        );
        assert_eq!(
            normalize_kani_source_path(r"\\?\C:\worktree", r".\src\lib.rs"),
            "C:/worktree/src/lib.rs"
        );
        assert_eq!(
            normalize_kani_source_path("/worktree", "src/../proof.rs"),
            "/worktree/proof.rs"
        );
        assert_eq!(
            normalize_kani_source_path("/worktree", "../../proof.rs"),
            "/proof.rs"
        );
        assert_eq!(
            normalize_kani_source_path(r"\\?\C:\worktree", r"..\..\lib.rs"),
            "C:/lib.rs"
        );
        assert_eq!(normalize_kani_source_path("", "a/../../b.rs"), "../b.rs");
    }

    #[test]
    fn validate_kani_export_summary_core_enforces_fail_closed_gate() {
        assert!(validate_kani_export_summary_core(true, 2, 2, 2, 0, 0, 0, true, false).is_ok());
        assert!(validate_kani_export_summary_core(true, 3, 3, 2, 0, 0, 1, true, false).is_ok());
        assert!(validate_kani_export_summary_core(false, 2, 2, 2, 0, 0, 0, true, false).is_err());
        assert!(validate_kani_export_summary_core(true, 3, 2, 2, 0, 0, 0, true, false).is_err());
        assert!(validate_kani_export_summary_core(true, 2, 2, 1, 0, 0, 0, true, false).is_err());
        assert!(validate_kani_export_summary_core(true, 2, 2, 1, 1, 0, 0, true, false).is_err());
        assert!(validate_kani_export_summary_core(true, 2, 2, 1, 0, 1, 0, true, false).is_err());
        assert!(validate_kani_export_summary_core(true, 2, 2, 2, 0, 0, 0, false, false).is_err());
        assert!(validate_kani_export_summary_core(true, 2, 2, 2, 0, 0, 0, true, true).is_err());
        assert!(validate_kani_export_summary_core(true, 0, 0, 0, 0, 0, 0, true, false).is_err());
    }

    #[test]
    fn parse_kani_export_rejects_mismatched_property_details_counter() {
        let tampered = KANI_PASS.replace("\"passed\": 1,", "\"passed\": 0,");
        let err = parse_kani_export(&tampered).unwrap_err();
        assert!(err.contains("passed"), "got {err}");
    }
}
