use super::baseline::resolve_cargo_targets;
use super::{
    capture_evidence_digest, cargo_command, checker_program, classify_infrastructure_code, command,
    compact_line, evidence_files, external_native_path, failure, files_evidence_digest,
    finalize_check_outcome, inside, run, version, CheckContext, IsolatedCargoTarget,
};
use crate::process::{Capture, Deadline};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;
use verity_core::check_policy::{accept_counts, parse_libtest};
use verity_core::delegation::{
    CheckResult, CheckingOutcome, ClaimScope, CounterexampleV1, ReplayStatus, TestAdapter,
    TestCheck,
};

fn test_adapter_name(adapter: TestAdapter) -> &'static str {
    match adapter {
        TestAdapter::Node => "node",
        TestAdapter::Vitest => "vitest",
        TestAdapter::Pytest => "pytest",
        TestAdapter::Unittest => "unittest",
        TestAdapter::Cargo => "cargo",
    }
}

fn libtest_failed_cases(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| line.strip_prefix("test "))
        .filter_map(|rest| rest.rsplit_once(" ... "))
        .filter(|(_, status)| *status == "FAILED")
        .map(|(name, _)| name.strip_suffix(" - should panic").unwrap_or(name).to_string())
        .take(16)
        .collect()
}

fn counts(value: &Value) -> Result<(usize, usize, usize), String> {
    let count = |key: &str| {
        value[key]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| format!("missing/malformed runner count {key}"))
    };
    Ok((count("executed")?, count("failed")?, count("skipped")?))
}

pub(super) fn python_report(output: &Capture) -> Result<Value, String> {
    let reports: Vec<_> = output
        .stdout
        .lines()
        .filter_map(|line| line.strip_prefix("VERITY_RESULT="))
        .collect();
    if reports.len() != 1 {
        let diag = compact_line(&output.stderr, 200);
        return Err(format!(
            "missing or duplicate Python runner report (reports={}, {}): {} (see saved Python evidence logs)",
            reports.len(),
            output.status,
            if diag.is_empty() { "no stderr output" } else { &diag }
        ));
    }
    serde_json::from_str(reports[0]).map_err(|e| format!("malformed Python report: {e}"))
}

fn accept_files(report: &Value, targets: &[PathBuf]) -> Result<(), String> {
    let files = report["files"]
        .as_array()
        .ok_or("runner did not identify executed files")?;
    for target in targets {
        if !files
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|path| Path::new(path).canonicalize().ok())
            .any(|path| path == *target)
        {
            return Err(format!(
                "required target did not execute: {}",
                target.display()
            ));
        }
    }
    Ok(())
}

pub fn run_test(context: &CheckContext<'_>, check: &TestCheck, index: usize) -> CheckResult {
    let deadline = Deadline::new(Instant::now(), context.timeout);
    let stem = format!("test-{index}");
    let mut result = failure(&check.id, "runner did not complete");
    let outcome = (|| -> Result<(), String> {
        let project = inside(context.checkout, &check.project_dir, true)?;
        if check.adapter == TestAdapter::Cargo {
            if check.targets.is_empty() {
                return Err("Cargo test check requires at least one target".into());
            }
            let targets = resolve_cargo_targets(context.checkout, &project, &check.targets)?;
            if targets.paths.iter().any(Option::is_none) {
                return Err("Cargo test target source is missing".into());
            }
            result.version = Some(version(
                context,
                &deadline,
                &project,
                "cargo",
                &["--version"],
                &format!("{stem}-version"),
            )?);
            let isolated_target = IsolatedCargoTarget::new(context.checkout, &stem)?;
            for (target_index, target) in check.targets.iter().enumerate() {
                let mut args = vec![
                    "test".to_string(),
                    "--offline".into(),
                    "--locked".into(),
                    "--color=never".into(),
                    "--manifest-path".into(),
                    "Cargo.toml".into(),
                    "--package".into(),
                    targets.package.clone(),
                ];
                if target == "lib" {
                    args.push("--lib".into());
                } else {
                    args.extend([
                        "--test".into(),
                        target.strip_prefix("test:").unwrap_or(target).into(),
                    ]);
                }
                let list = run(
                    context,
                    &deadline,
                    cargo_command(&project, isolated_target.path())
                        .args(&args)
                        .args(["--", "--list", "--format=terse"]),
                    &format!("{stem}-{target_index}-list"),
                )?;
                if !list.status.success() {
                    result
                        .counterexamples
                        .push(CounterexampleV1::InfrastructureBlocked {
                            check_id: check.id.clone(),
                            tool: "cargo".into(),
                            code: "discovery_failed".into(),
                            scope: ClaimScope::Code,
                            replay: ReplayStatus::Unavailable,
                            evidence_digest: capture_evidence_digest(&list),
                        });
                    return Err(format!(
                        "Cargo test discovery failed for {target} ({}; see evidence logs for {stem}-{target_index}-list)",
                        list.status
                    ));
                }
                let required: BTreeSet<_> = list
                    .stdout
                    .lines()
                    .filter_map(|line| line.strip_suffix(": test"))
                    .map(str::to_string)
                    .collect();
                if required.is_empty() {
                    return Err(
                        "Cargo discovered zero stable libtest cases; custom harnesses unsupported"
                            .into(),
                    );
                }
                let output = run(
                    context,
                    &deadline,
                    cargo_command(&project, isolated_target.path())
                        .args(&args)
                        .args(["--", "--format=pretty", "--test-threads=1"]),
                    &format!("{stem}-{target_index}-run"),
                )?;
                let observed = match parse_libtest(&output.stdout, &required) {
                    Ok(observed) => observed,
                    Err(err) => {
                        result
                            .counterexamples
                            .push(CounterexampleV1::InfrastructureBlocked {
                                check_id: check.id.clone(),
                                tool: "cargo".into(),
                                code: "libtest_parse_failed".into(),
                                scope: ClaimScope::Code,
                                replay: ReplayStatus::Unavailable,
                                evidence_digest: capture_evidence_digest(&output),
                            });
                        return Err(format!(
                            "{err} (see evidence logs for {stem}-{target_index}-run)"
                        ));
                    }
                };
                result
                    .case_ids
                    .extend(required.iter().map(|name| format!("{target}::{name}")));
                result.executed += observed.0;
                result.failed += observed.1;
                result.skipped += observed.2;
                if let Err(err) =
                    accept_counts(observed.0, observed.1, observed.2, output.status.success())
                {
                    let evidence_digest = capture_evidence_digest(&output);
                    let failed_cases = libtest_failed_cases(&output.stdout);
                    if failed_cases.is_empty() {
                        result.counterexamples.push(CounterexampleV1::CodeExample {
                            check_id: check.id.clone(),
                            target: target.clone(),
                            case_id: None,
                            summary: format!(
                                "cargo test target {target} failed (executed={}, failed={}, skipped={})",
                                observed.0, observed.1, observed.2
                            ),
                            scope: ClaimScope::Code,
                            replay: ReplayStatus::Untried,
                            evidence_digest,
                        });
                    } else {
                        for case_name in failed_cases {
                            result.counterexamples.push(CounterexampleV1::CodeExample {
                                check_id: check.id.clone(),
                                target: target.clone(),
                                case_id: Some(format!("{target}::{case_name}")),
                                summary: format!("cargo test case {case_name} failed"),
                                scope: ClaimScope::Code,
                                replay: ReplayStatus::Untried,
                                evidence_digest: evidence_digest.clone(),
                            });
                        }
                    }
                    return Err(format!(
                        "{err} (see evidence logs for {stem}-{target_index}-run)"
                    ));
                }
            }
            return Ok(());
        }
        let targets = check
            .targets
            .iter()
            .map(|target| inside(&project, target, false))
            .collect::<Result<Vec<_>, _>>()?;
        let (output, report) = match check.adapter {
            TestAdapter::Node => {
                result.version = Some(version(
                    context,
                    &deadline,
                    &external_native_path(&project),
                    "node",
                    &["--version"],
                    &format!("{stem}-version"),
                )?);
                let script = context.evidence.join("test-node.mjs");
                fs::write(&script, include_str!("../../resources/test-node.mjs"))
                    .map_err(|e| e.to_string())?;
                let mut cmd = command("node", &external_native_path(&project));
                cmd.arg(external_native_path(&script))
                    .args(targets.iter().map(|target| external_native_path(target)));
                let output = run(context, &deadline, &mut cmd, &stem)?;
                let report: Value = match serde_json::from_str(output.stdout.trim()) {
                    Ok(report) => report,
                    Err(e) => {
                        result
                            .counterexamples
                            .push(CounterexampleV1::InfrastructureBlocked {
                                check_id: check.id.clone(),
                                tool: "node".into(),
                                code: "malformed_report".into(),
                                scope: ClaimScope::Code,
                                replay: ReplayStatus::Unavailable,
                                evidence_digest: capture_evidence_digest(&output),
                            });
                        return Err(format!(
                            "malformed Node event report: {e} (see evidence logs for {stem})"
                        ));
                    }
                };
                (output, report)
            }
            TestAdapter::Pytest | TestAdapter::Unittest => {
                let checkout_root = context.checkout.canonicalize().map_err(|e| e.to_string())?;
                let python = checker_program(
                    "VERITY_PYTHON",
                    &checkout_root,
                    Some(if cfg!(windows) { "python" } else { "python3" }),
                )?;
                result.version = Some(version(
                    context,
                    &deadline,
                    &project,
                    &python,
                    &["--version"],
                    &format!("{stem}-version"),
                )?);
                if check.adapter == TestAdapter::Pytest {
                    let pytest_version = version(
                        context,
                        &deadline,
                        &project,
                        &python,
                        &["-m", "pytest", "--version"],
                        &format!("{stem}-pytest-version"),
                    )?;
                    result.version = Some(format!(
                        "{}; {pytest_version}",
                        result.version.as_deref().unwrap_or_default()
                    ));
                }
                let script = context.evidence.join("test-python.py");
                fs::write(&script, include_str!("../../resources/test-python.py"))
                    .map_err(|e| e.to_string())?;
                let mut cmd = command(&python, &external_native_path(&project));
                cmd.arg(external_native_path(&script))
                    .arg(if check.adapter == TestAdapter::Pytest {
                        "pytest"
                    } else {
                        "unittest"
                    })
                    .args(targets.iter().map(|target| external_native_path(target)));
                let output = run(context, &deadline, &mut cmd, &stem)?;
                let report = match python_report(&output) {
                    Ok(report) => report,
                    Err(err) => {
                        result
                            .counterexamples
                            .push(CounterexampleV1::InfrastructureBlocked {
                                check_id: check.id.clone(),
                                tool: test_adapter_name(check.adapter).into(),
                                code: "runner_report_failed".into(),
                                scope: ClaimScope::Code,
                                replay: ReplayStatus::Unavailable,
                                evidence_digest: capture_evidence_digest(&output),
                            });
                        return Err(err);
                    }
                };
                (output, report)
            }
            TestAdapter::Vitest => {
                if !project.join("package-lock.json").is_file()
                    || !project.join("package.json").is_file()
                {
                    return Err("unavailable: Vitest requires frozen package.json and package-lock.json for npm ci --ignore-scripts".into());
                }
                let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
                let setup = run(
                    context,
                    &deadline,
                    command(npm, &project).args([
                        "ci",
                        "--ignore-scripts",
                        "--no-audit",
                        "--no-fund",
                    ]),
                    &format!("{stem}-setup"),
                )?;
                if !setup.status.success() {
                    result
                        .counterexamples
                        .push(CounterexampleV1::InfrastructureBlocked {
                            check_id: check.id.clone(),
                            tool: "vitest".into(),
                            code: "dependency_setup_failed".into(),
                            scope: ClaimScope::Code,
                            replay: ReplayStatus::Unavailable,
                            evidence_digest: capture_evidence_digest(&setup),
                        });
                    return Err(format!(
                        "unavailable: pinned Vitest dependency setup failed ({}; see evidence logs for {stem}-setup)",
                        setup.status
                    ));
                }
                let cli = project
                    .join("node_modules/vitest/vitest.mjs")
                    .canonicalize()
                    .map_err(|e| {
                        format!("unavailable: locked project does not contain Vitest: {e}")
                    })?;
                let cli = external_native_path(&cli);
                result.version = Some(version(
                    context,
                    &deadline,
                    &external_native_path(&project),
                    "node",
                    &[cli.to_str().ok_or("non-UTF8 Vitest path")?, "--version"],
                    &format!("{stem}-version"),
                )?);
                let mut cmd = command("node", &external_native_path(&project));
                cmd.arg(cli)
                    .args(["run", "--reporter=json"])
                    .args(targets.iter().map(|target| external_native_path(target)));
                let output = run(context, &deadline, &mut cmd, &stem)?;
                let value: Value = match serde_json::from_str(output.stdout.trim()) {
                    Ok(value) => value,
                    Err(e) => {
                        result
                            .counterexamples
                            .push(CounterexampleV1::InfrastructureBlocked {
                                check_id: check.id.clone(),
                                tool: "vitest".into(),
                                code: "malformed_report".into(),
                                scope: ClaimScope::Code,
                                replay: ReplayStatus::Unavailable,
                                evidence_digest: capture_evidence_digest(&output),
                            });
                        return Err(format!(
                            "malformed Vitest JSON: {e} (see evidence logs for {stem})"
                        ));
                    }
                };
                let report = normalize_vitest(&value, &targets, &project)?;
                (output, report)
            }
            TestAdapter::Cargo => return Err("unsupported Cargo runner dispatch".into()),
        };
        let observed = counts(&report)?;
        result.executed = observed.0;
        result.failed = observed.1;
        result.skipped = observed.2;
        result.case_ids = report["case_ids"]
            .as_array()
            .ok_or("runner omitted case identities")?
            .iter()
            .map(|case| {
                case.as_str()
                    .map(str::to_string)
                    .ok_or_else(|| "malformed case identity".to_string())
            })
            .collect::<Result<Vec<_>, _>>()?;
        if let Some(load_failures) = report.get("load_failures").and_then(Value::as_array) {
            for (target_rel, target_canon) in check.targets.iter().zip(targets.iter()) {
                if let Some(entry) = load_failures.iter().find(|entry| {
                    entry
                        .get("file")
                        .and_then(Value::as_str)
                        .and_then(|path| Path::new(path).canonicalize().ok())
                        .is_some_and(|path| path == *target_canon)
                }) {
                    let detail = entry
                        .get("error")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("module load failed");
                    let concise = compact_line(detail, 240);
                    result
                        .counterexamples
                        .push(CounterexampleV1::InfrastructureBlocked {
                            check_id: check.id.clone(),
                            tool: "node".into(),
                            code: "module_load_failed".into(),
                            scope: ClaimScope::Code,
                            replay: ReplayStatus::Unavailable,
                            evidence_digest: capture_evidence_digest(&output),
                        });
                    return Err(format!(
                        "node:test failed to load {target_rel}: {concise} (see evidence logs for {stem})"
                    ));
                }
            }
        }
        if let Some(synthetic) = report.get("synthetic_files").and_then(Value::as_array) {
            for (target_rel, target_canon) in check.targets.iter().zip(targets.iter()) {
                if synthetic
                    .iter()
                    .filter_map(Value::as_str)
                    .filter_map(|path| Path::new(path).canonicalize().ok())
                    .any(|path| path == *target_canon)
                {
                    result
                        .counterexamples
                        .push(CounterexampleV1::InfrastructureBlocked {
                            check_id: check.id.clone(),
                            tool: "node".into(),
                            code: "no_named_tests".into(),
                            scope: ClaimScope::Code,
                            replay: ReplayStatus::Unavailable,
                            evidence_digest: capture_evidence_digest(&output),
                        });
                    return Err(format!(
                        "no named node:test cases found in {target_rel}; wrap assertions in test('name', () => {{ ... }}) (see evidence logs for {stem})"
                    ));
                }
            }
        }
        if let Err(err) =
            accept_counts(observed.0, observed.1, observed.2, output.status.success())
        {
            let evidence_digest = capture_evidence_digest(&output);
            let adapter_name = test_adapter_name(check.adapter);
            let primary_target = check.targets.first().cloned().unwrap_or_default();
            let failed_cases: Vec<String> = report
                .get("failed_cases")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .take(16)
                        .collect()
                })
                .unwrap_or_default();
            if failed_cases.is_empty() {
                let case_id = if result.case_ids.len() == 1 {
                    result.case_ids.first().cloned()
                } else {
                    None
                };
                result.counterexamples.push(CounterexampleV1::CodeExample {
                    check_id: check.id.clone(),
                    target: primary_target,
                    case_id,
                    summary: format!(
                        "{adapter_name} test check failed (executed={}, failed={}, skipped={})",
                        observed.0, observed.1, observed.2
                    ),
                    scope: ClaimScope::Code,
                    replay: ReplayStatus::Untried,
                    evidence_digest,
                });
            } else {
                for case_id in failed_cases {
                    result.counterexamples.push(CounterexampleV1::CodeExample {
                        check_id: check.id.clone(),
                        target: primary_target.clone(),
                        case_id: Some(case_id.clone()),
                        summary: format!("{adapter_name} test case {case_id} failed"),
                        scope: ClaimScope::Code,
                        replay: ReplayStatus::Untried,
                        evidence_digest: evidence_digest.clone(),
                    });
                }
            }
            return Err(format!("{err} (see evidence logs for {stem})"));
        }
        let identities: BTreeSet<_> = result.case_ids.iter().collect();
        if identities.len() != result.case_ids.len()
            || result.case_ids.len() != observed.0 + observed.2
        {
            return Err(
                "runner case identities/counts do not match; ambiguous or unsupported layout"
                    .into(),
            );
        }
        accept_files(&report, &targets)
    })();
    result.evidence = evidence_files(context.evidence, &stem);
    match finalize_check_outcome(&deadline, context.cancelled, outcome) {
        Ok(()) => {
            result.outcome = CheckingOutcome::Passed;
            result.reason = "all required targets executed and passed".into();
        }
        Err(reason) => {
            result.unavailable = reason.starts_with("unavailable:");
            if result.counterexamples.is_empty() {
                result
                    .counterexamples
                    .push(CounterexampleV1::InfrastructureBlocked {
                        check_id: check.id.clone(),
                        tool: test_adapter_name(check.adapter).into(),
                        code: classify_infrastructure_code(&reason).into(),
                        scope: ClaimScope::Code,
                        replay: ReplayStatus::Unavailable,
                        evidence_digest: files_evidence_digest(&result.evidence, &reason),
                    });
            }
            result.reason = reason;
        }
    }
    result
}

pub(super) fn normalize_vitest(
    value: &Value,
    targets: &[PathBuf],
    project: &Path,
) -> Result<Value, String> {
    let suites = value["testResults"]
        .as_array()
        .ok_or("missing Vitest testResults")?;
    let mut executed = 0;
    let mut failed = 0;
    let mut skipped = 0;
    let mut files = vec![];
    let mut case_ids = vec![];
    let mut failed_cases = vec![];
    for suite in suites {
        let name = suite["name"].as_str().ok_or("missing Vitest suite name")?;
        let path = Path::new(name).canonicalize().map_err(|e| e.to_string())?;
        if !targets.contains(&path) {
            return Err("Vitest ran an undeclared target".into());
        }
        let assertions = suite["assertionResults"]
            .as_array()
            .ok_or("missing Vitest assertionResults")?;
        if assertions.is_empty() {
            return Err("Vitest required target has zero tests".into());
        }
        files.push(name);
        for assertion in assertions {
            let case = assertion["fullName"]
                .as_str()
                .ok_or("Vitest omitted full case name")?;
            let relative = path
                .strip_prefix(project)
                .map_err(|_| "Vitest suite escapes project")?
                .to_string_lossy()
                .replace('\\', "/");
            let case_id = serde_json::to_string(&(relative, case)).map_err(|e| e.to_string())?;
            case_ids.push(case_id.clone());
            match assertion["status"].as_str() {
                Some("passed") => executed += 1,
                Some("failed") => {
                    executed += 1;
                    failed += 1;
                    failed_cases.push(case_id);
                }
                Some("pending" | "todo" | "skipped" | "disabled") => skipped += 1,
                _ => return Err("unsupported Vitest assertion status".into()),
            }
        }
    }
    if value["success"].as_bool() != Some(true) && failed == 0 {
        failed += 1;
    }
    Ok(
        serde_json::json!({"executed":executed,"failed":failed,"skipped":skipped,"files":files,"case_ids":case_ids,"failed_cases":failed_cases}),
    )
}

#[cfg(test)]
mod tests {
    use super::run_test;
    use crate::checks::CheckContext;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;
    use verity_core::delegation::{CheckingOutcome, Language, TestAdapter, TestCheck};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "verity-test-runners-{label}-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn node_runner_reports_load_failures_before_empty_suite_advice() {
        let dir = TempDir::new("node-load");
        let checkout = dir.0.join("checkout");
        let evidence = dir.0.join("evidence");
        fs::create_dir_all(checkout.join("tests")).unwrap();
        fs::create_dir_all(&evidence).unwrap();
        fs::write(
            checkout.join("tests/missing.test.mjs"),
            "import './does-not-exist.mjs';\n",
        )
        .unwrap();
        fs::write(checkout.join("tests/syntax.test.mjs"), "const = ;\n").unwrap();
        fs::write(
            checkout.join("tests/empty.test.mjs"),
            "import assert from 'node:assert/strict'; assert.equal(1, 1);\n",
        )
        .unwrap();

        let cancelled = AtomicBool::new(false);
        let context = CheckContext {
            repo: &checkout,
            checkout: &checkout,
            evidence: &evidence,
            timeout: Duration::from_secs(30),
            cancelled: &cancelled,
        };
        let make_check = |targets: &[&str]| TestCheck {
            id: "node".into(),
            language: Language::JavaScript,
            adapter: TestAdapter::Node,
            project_dir: ".".into(),
            targets: targets.iter().map(|s| (*s).into()).collect(),
            protected_paths: vec![],
        };

        let missing = run_test(&context, &make_check(&["tests/missing.test.mjs"]), 0);
        assert_eq!(missing.outcome, CheckingOutcome::Failed, "{missing:?}");
        assert!(
            missing.reason.contains("ERR_MODULE_NOT_FOUND"),
            "{missing:?}"
        );
        assert!(
            !missing.reason.contains("no named node:test cases found"),
            "{missing:?}"
        );

        let syntax = run_test(&context, &make_check(&["tests/syntax.test.mjs"]), 1);
        assert_eq!(syntax.outcome, CheckingOutcome::Failed, "{syntax:?}");
        assert!(syntax.reason.contains("SyntaxError"), "{syntax:?}");
        assert!(
            !syntax.reason.contains("no named node:test cases found"),
            "{syntax:?}"
        );

        let empty = run_test(&context, &make_check(&["tests/empty.test.mjs"]), 2);
        assert_eq!(empty.outcome, CheckingOutcome::Failed, "{empty:?}");
        assert!(
            empty
                .reason
                .contains("no named node:test cases found in tests/empty.test.mjs"),
            "{empty:?}"
        );

        let combined = run_test(
            &context,
            &make_check(&["tests/empty.test.mjs", "tests/missing.test.mjs"]),
            3,
        );
        assert_eq!(combined.outcome, CheckingOutcome::Failed, "{combined:?}");
        assert!(
            combined.reason.contains("ERR_MODULE_NOT_FOUND"),
            "{combined:?}"
        );
        assert!(
            !combined.reason.contains("no named node:test cases found"),
            "{combined:?}"
        );

        for (label, res, expected_code) in [
            ("missing", &missing, "module_load_failed"),
            ("syntax", &syntax, "module_load_failed"),
            ("empty", &empty, "no_named_tests"),
            ("combined", &combined, "module_load_failed"),
        ] {
            assert_eq!(res.counterexamples.len(), 1, "{label}: {res:?}");
            assert_eq!(res.counterexamples[0].validate(), Ok(()), "{label}");
            assert!(
                matches!(
                    &res.counterexamples[0],
                    verity_core::delegation::CounterexampleV1::InfrastructureBlocked {
                        tool,
                        code,
                        ..
                    } if tool == "node" && code == expected_code
                ),
                "{label}: {res:?}"
            );
        }
    }

    #[test]
    fn test_runners_emit_code_example_counterexamples_without_raw_4k_stderr() {
        let dir = TempDir::new("ce-emit");
        let checkout = dir.0.join("checkout");
        let evidence = dir.0.join("evidence");
        fs::create_dir_all(checkout.join("tests")).unwrap();
        fs::create_dir_all(&evidence).unwrap();
        fs::write(
            checkout.join("tests/fail.test.mjs"),
            "import { test } from 'node:test';\n\
             import assert from 'node:assert/strict';\n\
             test('boom', () => {\n\
               console.error('X'.repeat(5000));\n\
               assert.equal(1, 2);\n\
             });\n",
        )
        .unwrap();
        fs::write(
            checkout.join("test_fail.py"),
            "import sys, unittest\nclass S(unittest.TestCase):\n    def test_fail(self):\n        sys.stderr.write('Y' * 5000 + '\\n')\n        self.assertEqual(1, 2)\n",
        )
        .unwrap();

        let cancelled = AtomicBool::new(false);
        let context = CheckContext {
            repo: &checkout,
            checkout: &checkout,
            evidence: &evidence,
            timeout: Duration::from_secs(30),
            cancelled: &cancelled,
        };

        let node_check = TestCheck {
            id: "node-fail".into(),
            language: Language::JavaScript,
            adapter: TestAdapter::Node,
            project_dir: ".".into(),
            targets: vec!["tests/fail.test.mjs".into()],
            protected_paths: vec![],
        };
        let node_res = run_test(&context, &node_check, 0);
        assert_eq!(node_res.outcome, CheckingOutcome::Failed, "{node_res:?}");
        assert!(!node_res.reason.contains(&"X".repeat(256)), "{node_res:?}");
        assert!(node_res.reason.len() < 512, "{node_res:?}");
        assert_eq!(node_res.counterexamples.len(), 1, "{node_res:?}");
        assert_eq!(node_res.counterexamples[0].validate(), Ok(()));
        assert!(
            matches!(
                &node_res.counterexamples[0],
                verity_core::delegation::CounterexampleV1::CodeExample {
                    check_id,
                    target,
                    ..
                } if check_id == "node-fail" && target == "tests/fail.test.mjs"
            ),
            "{node_res:?}"
        );

        let py_check = TestCheck {
            id: "py-fail".into(),
            language: Language::Python,
            adapter: TestAdapter::Unittest,
            project_dir: ".".into(),
            targets: vec!["test_fail.py".into()],
            protected_paths: vec![],
        };
        let py_res = run_test(&context, &py_check, 1);
        assert_eq!(py_res.outcome, CheckingOutcome::Failed, "{py_res:?}");
        assert!(!py_res.reason.contains(&"Y".repeat(256)), "{py_res:?}");
        assert!(py_res.reason.len() < 512, "{py_res:?}");
        assert_eq!(py_res.counterexamples.len(), 1, "{py_res:?}");
        assert_eq!(py_res.counterexamples[0].validate(), Ok(()));
        assert!(
            matches!(
                &py_res.counterexamples[0],
                verity_core::delegation::CounterexampleV1::CodeExample {
                    check_id,
                    target,
                    ..
                } if check_id == "py-fail" && target == "test_fail.py"
            ),
            "{py_res:?}"
        );
    }
}
