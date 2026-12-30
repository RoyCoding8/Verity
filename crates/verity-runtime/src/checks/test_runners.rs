use super::baseline::resolve_cargo_targets;
use super::{
    capture_evidence_digest, cargo_command, checker_program, classify_infrastructure_code, command,
    compact_line, evidence_files, external_native_path, failure, files_evidence_digest,
    finalize_check_outcome, infra_blocked, inside, push_code_examples,
    reject_ancestor_cargo_config, run, version, CheckContext, IsolatedCargoHome,
    IsolatedCargoTarget,
};
use crate::process::{Capture, Deadline};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;
use verity_core::check_policy::{accept_counts, parse_libtest};
use verity_core::delegation::{CheckResult, CheckingOutcome, ClaimScope, TestAdapter, TestCheck};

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
        .map(|(name, _)| {
            name.strip_suffix(" - should panic")
                .unwrap_or(name)
                .to_string()
        })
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

fn reject_python_bytecode(root: &Path) -> Result<(), String> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = fs::read_dir(&dir)
            .map_err(|e| format!("failed to scan {} for Python bytecode: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| {
                format!("failed to read directory entry in {}: {e}", dir.display())
            })?;
            let path = entry.path();
            let name = entry.file_name();
            if name == ".git" {
                continue;
            }
            let meta = fs::symlink_metadata(&path).map_err(|e| {
                format!(
                    "failed to inspect {} for Python bytecode: {e}",
                    path.display()
                )
            })?;
            let file_type = meta.file_type();
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if name == "__pycache__" {
                    return Err(format!(
                        "Python check rejected stale __pycache__ directory: {}",
                        path.display()
                    ));
                }
                stack.push(path);
            } else if file_type.is_file() {
                let lower = name.to_string_lossy().to_ascii_lowercase();
                if lower.ends_with(".pyc") || lower.ends_with(".pyo") {
                    return Err(format!(
                        "Python check rejected stale bytecode file: {}",
                        path.display()
                    ));
                }
            }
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
            reject_ancestor_cargo_config(context.checkout)?;
            result.version = Some(version(
                context,
                &deadline,
                &project,
                "cargo",
                &["--version"],
                &format!("{stem}-version"),
            )?);
            let isolated_target = IsolatedCargoTarget::new(context.checkout, &stem)?;
            let isolated_home = IsolatedCargoHome::new(context.checkout, &stem)?;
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
                    cargo_command(&project, isolated_target.path(), isolated_home.path())
                        .args(&args)
                        .args(["--", "--list", "--format=terse"]),
                    &format!("{stem}-{target_index}-list"),
                )?;
                if !list.status.success() {
                    result.counterexamples.push(infra_blocked(
                        &check.id,
                        "cargo",
                        "discovery_failed",
                        ClaimScope::Code,
                        capture_evidence_digest(&list),
                    ));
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
                    cargo_command(&project, isolated_target.path(), isolated_home.path())
                        .args(&args)
                        .args(["--", "--format=pretty", "--test-threads=1"]),
                    &format!("{stem}-{target_index}-run"),
                )?;
                let observed = match parse_libtest(&output.stdout, &required) {
                    Ok(observed) => observed,
                    Err(err) => {
                        result.counterexamples.push(infra_blocked(
                            &check.id,
                            "cargo",
                            "libtest_parse_failed",
                            ClaimScope::Code,
                            capture_evidence_digest(&output),
                        ));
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
                    let failed_cases = libtest_failed_cases(&output.stdout)
                        .into_iter()
                        .map(|name| (format!("{target}::{name}"), name))
                        .collect();
                    push_code_examples(
                        &mut result.counterexamples,
                        &check.id,
                        target,
                        "cargo",
                        failed_cases,
                        None,
                        format!(
                            "cargo test target {target} failed (executed={}, failed={}, skipped={})",
                            observed.0, observed.1, observed.2
                        ),
                        capture_evidence_digest(&output),
                    );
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
                        result.counterexamples.push(infra_blocked(
                            &check.id,
                            "node",
                            "malformed_report",
                            ClaimScope::Code,
                            capture_evidence_digest(&output),
                        ));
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
                    Some(super::tripwire::PYTHON),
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
                        &["-I", "-B", "-m", "pytest", "--version"],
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
                reject_python_bytecode(context.checkout)?;
                let mut cmd = command(&python, &external_native_path(&project));
                cmd.env("PYTHONDONTWRITEBYTECODE", "1")
                    .args(["-I", "-B"])
                    .arg(external_native_path(&script))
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
                        result.counterexamples.push(infra_blocked(
                            &check.id,
                            test_adapter_name(check.adapter),
                            "runner_report_failed",
                            ClaimScope::Code,
                            capture_evidence_digest(&output),
                        ));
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
                let npm = super::tripwire::NPM;
                let empty_user_npmrc = context.evidence.join(format!("{stem}-empty-user.npmrc"));
                let empty_global_npmrc =
                    context.evidence.join(format!("{stem}-empty-global.npmrc"));
                fs::write(&empty_user_npmrc, "").map_err(|e| e.to_string())?;
                fs::write(&empty_global_npmrc, "").map_err(|e| e.to_string())?;
                let empty_user_npmrc = external_native_path(&empty_user_npmrc);
                let empty_global_npmrc = external_native_path(&empty_global_npmrc);
                let empty_home = context.evidence.join(format!("{stem}-npm-home"));
                fs::create_dir_all(&empty_home).map_err(|e| e.to_string())?;
                let empty_home = external_native_path(&empty_home);
                let setup = run(
                    context,
                    &deadline,
                    command(npm, &project)
                        .env("NPM_CONFIG_USERCONFIG", &empty_user_npmrc)
                        .env("NPM_CONFIG_GLOBALCONFIG", &empty_global_npmrc)
                        .env("HOME", &empty_home)
                        .env("USERPROFILE", &empty_home)
                        .args(["ci", "--ignore-scripts", "--no-audit", "--no-fund"]),
                    &format!("{stem}-setup"),
                )?;
                if !setup.status.success() {
                    result.counterexamples.push(infra_blocked(
                        &check.id,
                        "vitest",
                        "dependency_setup_failed",
                        ClaimScope::Code,
                        capture_evidence_digest(&setup),
                    ));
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
                        result.counterexamples.push(infra_blocked(
                            &check.id,
                            "vitest",
                            "malformed_report",
                            ClaimScope::Code,
                            capture_evidence_digest(&output),
                        ));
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
                    result.counterexamples.push(infra_blocked(
                        &check.id,
                        "node",
                        "module_load_failed",
                        ClaimScope::Code,
                        capture_evidence_digest(&output),
                    ));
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
                    result.counterexamples.push(infra_blocked(
                        &check.id,
                        "node",
                        "no_named_tests",
                        ClaimScope::Code,
                        capture_evidence_digest(&output),
                    ));
                    return Err(format!(
                        "no named node:test cases found in {target_rel}; wrap assertions in test('name', () => {{ ... }}) (see evidence logs for {stem})"
                    ));
                }
            }
        }
        if let Err(err) = accept_counts(observed.0, observed.1, observed.2, output.status.success())
        {
            let adapter_name = test_adapter_name(check.adapter);
            let primary_target = check.targets.first().map(String::as_str).unwrap_or("");
            let failed_cases = report
                .get("failed_cases")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .take(16)
                        .map(|s| (s.to_string(), s.to_string()))
                        .collect()
                })
                .unwrap_or_default();
            let fallback_case_id = (result.case_ids.len() == 1).then(|| result.case_ids[0].clone());
            push_code_examples(
                &mut result.counterexamples,
                &check.id,
                primary_target,
                adapter_name,
                failed_cases,
                fallback_case_id,
                format!(
                    "{adapter_name} test check failed (executed={}, failed={}, skipped={})",
                    observed.0, observed.1, observed.2
                ),
                capture_evidence_digest(&output),
            );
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
                result.counterexamples.push(infra_blocked(
                    &check.id,
                    test_adapter_name(check.adapter),
                    classify_infrastructure_code(&reason),
                    ClaimScope::Code,
                    files_evidence_digest(&result.evidence, &reason),
                ));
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
    use crate::checks::tests::{test_check, CheckSandbox};
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;
    use verity_core::delegation::{CheckingOutcome, CounterexampleV1, Language, TestAdapter};

    #[test]
    fn node_runner_reports_load_failures_before_empty_suite_advice() {
        let sb = CheckSandbox::new();
        sb.write_files(&[
            ("tests/missing.test.mjs", "import './does-not-exist.mjs';\n"),
            ("tests/syntax.test.mjs", "const = ;\n"),
            (
                "tests/empty.test.mjs",
                "import assert from 'node:assert/strict'; assert.equal(1, 1);\n",
            ),
        ]);
        let cancelled = AtomicBool::new(false);
        let context = sb.context(Duration::from_secs(30), &cancelled);

        for (idx, (label, targets, expected_substr, forbid_empty_advice, expected_code)) in [
            (
                "missing",
                &["tests/missing.test.mjs"][..],
                "ERR_MODULE_NOT_FOUND",
                true,
                "module_load_failed",
            ),
            (
                "syntax",
                &["tests/syntax.test.mjs"][..],
                "SyntaxError",
                true,
                "module_load_failed",
            ),
            (
                "empty",
                &["tests/empty.test.mjs"][..],
                "no named node:test cases found in tests/empty.test.mjs",
                false,
                "no_named_tests",
            ),
            (
                "combined",
                &["tests/empty.test.mjs", "tests/missing.test.mjs"][..],
                "ERR_MODULE_NOT_FOUND",
                true,
                "module_load_failed",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let res = run_test(
                &context,
                &test_check(
                    "node",
                    Language::JavaScript,
                    TestAdapter::Node,
                    ".",
                    targets,
                ),
                idx,
            );
            assert_eq!(res.outcome, CheckingOutcome::Failed, "{label}: {res:?}");
            assert!(res.reason.contains(expected_substr), "{label}: {res:?}");
            if forbid_empty_advice {
                assert!(
                    !res.reason.contains("no named node:test cases found"),
                    "{label}: {res:?}"
                );
            }
            assert_eq!(res.counterexamples.len(), 1, "{label}: {res:?}");
            assert_eq!(res.counterexamples[0].validate(), Ok(()), "{label}");
            assert!(
                matches!(
                    &res.counterexamples[0],
                    CounterexampleV1::InfrastructureBlocked { tool, code, .. }
                        if tool == "node" && code == expected_code
                ),
                "{label}: {res:?}"
            );
        }
    }

    #[test]
    fn test_runners_emit_code_example_counterexamples_without_raw_4k_stderr() {
        let sb = CheckSandbox::new();
        sb.write_files(&[
            (
                "tests/fail.test.mjs",
                "import { test } from 'node:test';\n                 import assert from 'node:assert/strict';\n                 test('boom', () => {\n                   console.error('X'.repeat(5000));\n                   assert.equal(1, 2);\n                 });\n",
            ),
            (
                "test_fail.py",
                "import sys, unittest\nclass S(unittest.TestCase):\n    def test_fail(self):\n        sys.stderr.write('Y' * 5000 + '\\n')\n        self.assertEqual(1, 2)\n",
            ),
        ]);
        let cancelled = AtomicBool::new(false);
        let context = sb.context(Duration::from_secs(30), &cancelled);

        for (idx, (id, lang, adapter, target, canary)) in [
            (
                "node-fail",
                Language::JavaScript,
                TestAdapter::Node,
                "tests/fail.test.mjs",
                "X",
            ),
            (
                "py-fail",
                Language::Python,
                TestAdapter::Unittest,
                "test_fail.py",
                "Y",
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let res = run_test(
                &context,
                &test_check(id, lang, adapter, ".", &[target]),
                idx,
            );
            assert_eq!(res.outcome, CheckingOutcome::Failed, "{id}: {res:?}");
            assert!(!res.reason.contains(&canary.repeat(256)), "{id}: {res:?}");
            assert!(res.reason.len() < 512, "{id}: {res:?}");
            assert_eq!(res.counterexamples.len(), 1, "{id}: {res:?}");
            assert_eq!(res.counterexamples[0].validate(), Ok(()), "{id}");
            assert!(
                matches!(
                    &res.counterexamples[0],
                    CounterexampleV1::CodeExample { check_id, target: ce_target, .. }
                        if check_id == id && ce_target == target
                ),
                "{id}: {res:?}"
            );
            if adapter == TestAdapter::Unittest {
                let phase_log = res
                    .evidence
                    .iter()
                    .find(|p| p.ends_with(&format!("test-{idx}.phase.jsonl")))
                    .expect("python phase log");
                let log_text = std::fs::read_to_string(phase_log).unwrap();
                let start_line: serde_json::Value = log_text
                    .lines()
                    .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                    .find(|v| v["event"] == "phase_start" && v["stem"] == format!("test-{idx}"))
                    .expect("python phase_start");
                assert_eq!(start_line["args"][0], "-I", "{start_line}");
            }
        }
    }

    #[test]
    fn reject_python_bytecode_blocks_pycache_and_pyc() {
        let base = std::env::temp_dir().join(format!(
            "verity-pyc-check-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("pkg")).unwrap();
        std::fs::write(base.join("pkg/mod.py"), "x = 1\n").unwrap();
        super::reject_python_bytecode(&base).unwrap();

        std::fs::create_dir_all(base.join("pkg/__pycache__")).unwrap();
        assert!(super::reject_python_bytecode(&base).is_err());
        std::fs::remove_dir_all(base.join("pkg/__pycache__")).unwrap();

        std::fs::write(base.join("pkg/mod.pyc"), b"stale").unwrap();
        assert!(super::reject_python_bytecode(&base).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }
}
