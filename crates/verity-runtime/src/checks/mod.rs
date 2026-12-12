mod baseline;
mod formal;
mod test_runners;

use crate::process::{capture, clean_environment, Capture, Deadline};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
pub use verity_core::check_policy::{
    parse_libtest, validate_lean_axioms, validate_tlc, validate_verus,
};
use verity_core::delegation::{CheckResult, CheckingOutcome};

pub(crate) use baseline::{
    baseline_cargo_targets, freeze_cargo_targets, freeze_runner_configs, validate_added_configs,
};
pub use baseline::{freeze_baseline, tracked, validate_added_runner_configs, validate_baseline};
pub use formal::run_formal;
pub(crate) use formal::{
    run_formal_with_phase, validate_base_formal_artifacts, validate_formal_artifacts,
};
pub use test_runners::run_test;

pub struct CheckContext<'a> {
    pub repo: &'a Path,
    pub checkout: &'a Path,
    pub evidence: &'a Path,
    pub timeout: Duration,
    pub cancelled: &'a AtomicBool,
}

pub fn failure(id: &str, reason: impl Into<String>) -> CheckResult {
    let reason = reason.into();
    CheckResult {
        id: id.into(),
        outcome: CheckingOutcome::Failed,
        unavailable: reason.starts_with("unavailable:"),
        reason,
        executed: 0,
        failed: 0,
        skipped: 0,
        case_ids: vec![],
        version: None,
        evidence: vec![],
        scope: None,
        assumptions: vec![],
        bounds: vec![],
    }
}

pub fn inside(root: &Path, relative: &str, directory: bool) -> Result<PathBuf, String> {
    verity_core::delegation::relative(relative, directory)?;
    let path = root
        .join(relative.trim_end_matches('/'))
        .canonicalize()
        .map_err(|e| format!("missing target {relative}: {e}"))?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    if !path.starts_with(&root) || (directory && !path.is_dir()) || (!directory && !path.is_file())
    {
        return Err(format!(
            "target escapes checkout or has wrong file type: {relative}"
        ));
    }
    Ok(path)
}

pub(super) fn command(program: &str, cwd: &Path) -> Command {
    let mut command = Command::new(program);
    clean_environment(&mut command);
    command.current_dir(cwd);
    command
}

pub(super) fn checker_program(
    variable: &str,
    checkout_root: &Path,
    default: Option<&str>,
) -> Result<String, String> {
    if std::env::var_os(variable).is_none() {
        if let Some(fallback) = default {
            return Ok(fallback.to_string());
        }
    }
    crate::verifiers::configured_checker_path(variable, checkout_root)
        .map_err(|e| e.to_string())?
        .into_os_string()
        .into_string()
        .map_err(|_| format!("unavailable: {variable} path is not UTF-8"))
}

pub(crate) fn external_native_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(text) = path.to_str() {
        if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(native) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(native);
        }
    }
    path.to_path_buf()
}

pub(super) fn run(
    context: &CheckContext<'_>,
    deadline: &Deadline,
    command: &mut Command,
    stem: &str,
) -> Result<Capture, String> {
    let remaining = deadline.remaining(context.cancelled).map_err(|err| {
        if err.contains("wall-clock timeout") {
            format!("{err} (phase: {stem})")
        } else {
            err
        }
    })?;
    capture(
        command,
        &context.evidence.join(stem),
        remaining,
        context.cancelled,
    )
}

pub(super) fn finalize_check_outcome(
    deadline: &Deadline,
    cancelled: &AtomicBool,
    outcome: Result<(), String>,
) -> Result<(), String> {
    match deadline.abort_signal(cancelled) {
        verity_core::AbortSignal::Cancelled => Err("cancelled".into()),
        verity_core::AbortSignal::TimedOut => match outcome {
            Err(reason) if reason.contains("wall-clock timeout") => Err(reason),
            _ => Err("delegation wall-clock timeout".into()),
        },
        verity_core::AbortSignal::None => outcome,
    }
}

pub(super) fn version(
    context: &CheckContext<'_>,
    deadline: &Deadline,
    cwd: &Path,
    program: &str,
    args: &[&str],
    stem: &str,
) -> Result<String, String> {
    let output = run(context, deadline, command(program, cwd).args(args), stem)?;
    if !output.status.success() {
        return Err(format!(
            "unavailable: {program} version query failed ({}): {}{}",
            output.status, output.stdout, output.stderr
        ));
    }
    let version = format!("{}{}", output.stdout, output.stderr)
        .trim()
        .to_string();
    if version.is_empty() {
        return Err(format!("unavailable: {program} did not report a version"));
    }
    Ok(version)
}

pub(super) fn evidence_files(directory: &Path, prefix: &str) -> Vec<String> {
    fn collect(directory: &Path, files: &mut Vec<String>) {
        for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                collect(&entry.path(), files);
            } else if kind.is_file()
                && [
                    "report.json",
                    "checker.stdout",
                    "checker.stderr",
                    "checker.phase.jsonl",
                ]
                .iter()
                .any(|name| entry.file_name() == *name)
            {
                files.push(entry.path().to_string_lossy().into_owned());
            }
        }
    }
    let mut files = vec![];
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(suffix) = name.to_str().and_then(|name| name.strip_prefix(prefix)) else {
            continue;
        };
        if !suffix.is_empty() && !suffix.starts_with(['-', '.']) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_file() {
            files.push(entry.path().to_string_lossy().into_owned());
        } else if kind.is_dir() {
            collect(&entry.path(), &mut files);
        }
    }
    files.sort();
    files
}

#[cfg(test)]
mod tests {
    use super::baseline::{extract_python_deps, extract_rust_deps};
    use super::formal::{
        format_lean_preflight_error, tlc_model_command, validate_tlc_capture,
        verus_obligation_targets,
    };
    use super::test_runners::{normalize_vitest, python_report};
    use super::*;
    use std::time::Instant;
    use verity_core::delegation::*;

    struct CheckSandbox {
        root: PathBuf,
        repo: PathBuf,
        evidence: PathBuf,
    }

    impl CheckSandbox {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "verity-evidence-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let repo = root.join("repo");
            let evidence = root.join("evidence");
            fs::create_dir_all(&repo).unwrap();
            fs::create_dir_all(&evidence).unwrap();
            Self {
                root,
                repo,
                evidence,
            }
        }

        fn git_repo(files: &[(&str, &str)], canonicalize: bool) -> Self {
            let mut sb = Self::new();
            sb.git_ok(&["init"]);
            sb.git_ok(&["config", "user.email", "test@example.invalid"]);
            sb.git_ok(&["config", "user.name", "Test"]);
            sb.write_files(files);
            sb.git_ok(&["add", "."]);
            sb.git_ok(&["commit", "-m", "init"]);
            if canonicalize {
                sb.repo = sb.repo.canonicalize().unwrap();
                sb.evidence = sb.evidence.canonicalize().unwrap();
            }
            sb
        }

        fn git_ok(&self, args: &[&str]) {
            let out = crate::git::run_git(&self.repo, args).unwrap();
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        fn write_files(&self, files: &[(&str, &str)]) {
            for (rel, content) in files {
                let path = self.repo.join(rel);
                if let Some(parent) = path.parent() {
                    fs::create_dir_all(parent).unwrap();
                }
                fs::write(path, content).unwrap();
            }
        }

        fn commit_file(&self, rel: &str, content: &str, msg: &str) {
            self.write_files(&[(rel, content)]);
            self.git_ok(&["add", rel]);
            self.git_ok(&["commit", "-m", msg]);
        }

        fn context<'a>(&'a self, timeout: Duration, cancelled: &'a AtomicBool) -> CheckContext<'a> {
            CheckContext {
                repo: &self.repo,
                checkout: &self.repo,
                evidence: &self.evidence,
                timeout,
                cancelled,
            }
        }
    }

    impl Drop for CheckSandbox {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn obligation(name: &str) -> Obligation {
        Obligation {
            name: name.into(),
            statement: "fixed statement".into(),
        }
    }

    fn test_check(
        id: &str,
        language: Language,
        adapter: TestAdapter,
        project_dir: &str,
        targets: &[&str],
    ) -> TestCheck {
        TestCheck {
            id: id.into(),
            language,
            adapter,
            project_dir: project_dir.into(),
            targets: targets.iter().map(|&t| t.into()).collect(),
            protected_paths: vec![],
        }
    }

    fn formal_check(
        id: &str,
        adapter: FormalAdapter,
        project_dir: &str,
        targets: &[&str],
        obligations: Vec<Obligation>,
        artifacts: Vec<ContractArtifact>,
    ) -> FormalCheck {
        FormalCheck {
            id: id.into(),
            adapter,
            project_dir: project_dir.into(),
            targets: targets.iter().map(|&t| t.into()).collect(),
            artifacts,
            obligations,
            allowed_axioms: vec![],
            scope: ClaimScope::Code,
            assumptions: vec![],
            bounds: vec![],
        }
    }

    #[test]
    fn formal_kani_rejects_non_rs_include_with_unreviewed_assume() {
        let sb = CheckSandbox::git_repo(
            &[
                (
                    "src/lib.rs",
                    "#[kani::proof]\nfn verify_it() {\n    include!(\"payload.inc\");\n}\n",
                ),
                ("src/payload.inc", "kani::assume(false);\n"),
            ],
            true,
        );
        let cancelled = AtomicBool::new(false);
        let context = sb.context(Duration::from_secs(15), &cancelled);
        let check = formal_check(
            "kani-include",
            FormalAdapter::Kani,
            ".",
            &["src/lib.rs"],
            vec![obligation("verify_it")],
            vec![],
        );
        let result = run_formal(&context, &check, 0);
        assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
        assert!(
            result.reason.contains("formal hygiene") && result.reason.contains("payload.inc"),
            "expected formal hygiene rejection on payload.inc, got: {}",
            result.reason
        );

        fs::write(sb.root.join("outside.inc"), "let _ = 1;\n").unwrap();
        for (inc_expr, expected_substr) in [
            ("missing.inc", "unresolvable include!"),
            ("../../outside.inc", "escapes checkout"),
        ] {
            sb.commit_file(
                "src/lib.rs",
                &format!("#[kani::proof]\nfn verify_it() {{\n    include!(\"{inc_expr}\");\n}}\n"),
                inc_expr,
            );
            let res = run_formal(&context, &check, 1);
            assert_eq!(res.outcome, CheckingOutcome::Failed, "{res:?}");
            assert!(
                res.reason.contains(expected_substr),
                "expected '{expected_substr}' for {inc_expr}, got: {}",
                res.reason
            );
        }
    }

    #[test]
    fn normalize_vitest_accepts_passing_and_rejects_empty_or_undeclared_targets() {
        let sb = CheckSandbox::new();
        sb.write_files(&[
            ("tests/sample.test.ts", "export {};\n"),
            ("tests/other.test.ts", "export {};\n"),
        ]);
        let canon_project = sb.repo.canonicalize().unwrap();
        let canon_target = sb.repo.join("tests/sample.test.ts").canonicalize().unwrap();
        let canon_other = sb.repo.join("tests/other.test.ts").canonicalize().unwrap();
        let target_name = canon_target.to_string_lossy().into_owned();
        let other_name = canon_other.to_string_lossy().into_owned();

        let payload = |success: bool, name: &str, assertions: serde_json::Value| {
            serde_json::json!({
                "success": success,
                "testResults": [{ "name": name, "assertionResults": assertions }]
            })
        };

        for (case, input, expected) in [
            (
                "passing",
                payload(
                    true,
                    &target_name,
                    serde_json::json!([{ "fullName": "adds numbers", "status": "passed" }]),
                ),
                Ok((1, 0, 0)),
            ),
            (
                "one failure",
                payload(
                    false,
                    &target_name,
                    serde_json::json!([{ "fullName": "fails once", "status": "failed" }]),
                ),
                Ok((1, 1, 0)),
            ),
            (
                "suite failure with passing assertion",
                payload(
                    false,
                    &target_name,
                    serde_json::json!([{ "fullName": "passes", "status": "passed" }]),
                ),
                Ok((1, 1, 0)),
            ),
            (
                "empty",
                payload(true, &target_name, serde_json::json!([])),
                Err("zero tests"),
            ),
            (
                "undeclared target",
                payload(
                    true,
                    &other_name,
                    serde_json::json!([{ "fullName": "x", "status": "passed" }]),
                ),
                Err("undeclared target"),
            ),
        ] {
            let res = normalize_vitest(&input, std::slice::from_ref(&canon_target), &canon_project);
            match expected {
                Ok((exec, fail, skip)) => {
                    let report = res.unwrap_or_else(|e| panic!("{case}: {e}"));
                    assert_eq!(report["executed"], exec, "{case}");
                    assert_eq!(report["failed"], fail, "{case}");
                    assert_eq!(report["skipped"], skip, "{case}");
                }
                Err(substr) => {
                    let err = res.unwrap_err();
                    assert!(err.contains(substr), "{case}: {err}");
                }
            }
        }
    }

    #[test]
    fn python_runners_preserve_observed_counts_and_reject_skips() {
        let sb = CheckSandbox::new();
        let cancelled = AtomicBool::new(false);
        let context = sb.context(Duration::from_secs(30), &cancelled);
        for (index, (adapter, source, expected)) in [
            (TestAdapter::Unittest,
                "import unittest\nclass S(unittest.TestCase):\n    def test_ok(self):\n        self.assertEqual(2 + 2, 4)\n",
                (1, 0, 0)),
            (TestAdapter::Unittest,
                "import unittest\nclass S(unittest.TestCase):\n    @unittest.skip('later')\n    def test_skip(self):\n        self.assertTrue(True)\n",
                (0, 0, 1)),
            (TestAdapter::Pytest, "def test_ok():\n    assert 2 + 2 == 4\n", (1, 0, 0)),
            (TestAdapter::Pytest,
                "import pytest\n@pytest.fixture\ndef resource():\n    yield\n    pytest.skip('finalizer')\ndef test_ok(resource):\n    pass\n",
                (1, 0, 1)),
        ].into_iter().enumerate() {
            sb.write_files(&[("test_sample.py", source)]);
            let check = test_check("python", Language::Python, adapter, ".", &["test_sample.py"]);
            let result = run_test(&context, &check, index);
            let outcome = if expected.2 == 0 {
                CheckingOutcome::Passed
            } else {
                CheckingOutcome::Failed
            };
            assert_eq!(result.outcome, outcome, "{result:?}");
            assert_eq!((result.executed, result.failed, result.skipped), expected, "{result:?}");
            assert_eq!(result.case_ids.len(), 1, "{result:?}");
            assert!(!result.evidence.is_empty());
        }
    }

    #[test]
    fn cargo_test_check_rejects_empty_targets() {
        let sb = CheckSandbox::new();
        let cancelled = AtomicBool::new(false);
        let context = sb.context(Duration::from_secs(5), &cancelled);
        let check = test_check("empty-cargo", Language::Rust, TestAdapter::Cargo, ".", &[]);
        let result = run_test(&context, &check, 0);
        assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
        assert!(result.reason.contains("at least one target"), "{result:?}");
    }

    #[test]
    fn verus_obligation_targets_accepts_visibility_mode_modifiers_and_comments() {
        let source = "verus! {\npub(crate) broadcast proof fn lemma_ok(x: int) /* note */\n    ensures x == x,\n{\n}\n}\n";
        let check = formal_check(
            "verus-mods",
            FormalAdapter::Verus,
            ".",
            &["proof.rs"],
            vec![Obligation {
                name: "lemma_ok".into(),
                statement:
                    "pub(crate) broadcast proof fn lemma_ok(x: int) /* note */\n    ensures x == x,"
                        .into(),
            }],
            vec![ContractArtifact {
                path: "proof.rs".into(),
                content: source.into(),
            }],
        );
        let resolved = verus_obligation_targets(&check).unwrap();
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].1, "proof.rs");

        let mut missing_ensures = check;
        missing_ensures.obligations[0].statement =
            "pub(crate) broadcast proof fn lemma_ok(x: int)".into();
        assert!(verus_obligation_targets(&missing_ensures).is_err());
    }

    #[test]
    fn node_runner_checks_canonical_paths_and_keeps_case_identities() {
        let sb = CheckSandbox::new();
        let checkout = sb.root.join("project with spaces");
        fs::create_dir_all(checkout.join("tests")).unwrap();
        let checkout = checkout.canonicalize().unwrap();
        let evidence = sb.evidence.canonicalize().unwrap();
        let cancelled = AtomicBool::new(false);
        let context = CheckContext {
            repo: &checkout,
            checkout: &checkout,
            evidence: &evidence,
            timeout: Duration::from_secs(15),
            cancelled: &cancelled,
        };
        let check = test_check(
            "canonical-node",
            Language::JavaScript,
            TestAdapter::Node,
            ".",
            &["tests/required test.cjs"],
        );
        for (body, expected) in [
            ("test('required', () => {});", CheckingOutcome::Passed),
            (
                "test('required', () => {throw Error('counterexample')});",
                CheckingOutcome::Failed,
            ),
        ] {
            fs::write(
                checkout.join("tests/required test.cjs"),
                format!("const {{test}} = require('node:test'); {body}\n"),
            )
            .unwrap();
            let result = run_test(&context, &check, 0);
            assert_eq!(result.outcome, expected, "{result:?}");
            assert_eq!(result.executed, 1, "{result:?}");
            assert_eq!(
                result.failed,
                usize::from(expected == CheckingOutcome::Failed)
            );
            assert_eq!(result.skipped, 0);
            assert_eq!(
                result.case_ids,
                vec![r#"["tests/required test.cjs","required"]"#]
            );
        }
        fs::write(
            checkout.join("tests/required test.cjs"),
            "const assert = require('node:assert/strict'); assert.equal(1, 1);\n",
        )
        .unwrap();
        let synthetic = run_test(&context, &check, 1);
        assert_eq!(synthetic.outcome, CheckingOutcome::Failed, "{synthetic:?}");
        assert!(
            synthetic.reason.contains(
                "no named node:test cases found in tests/required test.cjs; wrap assertions in test('name', () => { ... })"
            ),
            "{synthetic:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn external_native_paths_preserve_drive_and_unc_locations() {
        for (canonical, native) in [
            (
                r"\\?\C:\project with spaces\cli.mjs",
                r"C:\project with spaces\cli.mjs",
            ),
            (r"\\?\UNC\server\share\cli.mjs", r"\\server\share\cli.mjs"),
            (r"C:\project\cli.mjs", r"C:\project\cli.mjs"),
            (r"\\server\share\cli.mjs", r"\\server\share\cli.mjs"),
        ] {
            assert_eq!(
                external_native_path(Path::new(canonical)),
                Path::new(native)
            );
        }
    }

    #[test]
    fn tlc_command_keeps_canonical_artifacts_and_native_filesystem_paths() {
        let sb = CheckSandbox::new();
        let project = sb.root.join("project with spaces");
        fs::create_dir_all(project.join("nested models")).unwrap();
        for (path, content) in [
            ("nested models/Counter.tla", "frozen model"),
            ("nested models/Counter.cfg", "frozen config"),
            ("tla tools.jar", "checker classpath"),
        ] {
            fs::write(project.join(path), content).unwrap();
        }
        let project = inside(&sb.root, "project with spaces", true).unwrap();
        let config = inside(&project, "nested models/Counter.cfg", false).unwrap();
        let model = inside(&project, "nested models/Counter.tla", false).unwrap();
        let jar = inside(&project, "tla tools.jar", false).unwrap();
        let command = tlc_model_command(&project, &jar, &config, &model);
        assert_eq!(command.get_program(), "java");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args.len(), 8);
        for (index, expected) in [
            (0, "-cp"),
            (2, "tlc2.TLC"),
            (3, "-workers"),
            (4, "1"),
            (5, "-config"),
        ] {
            assert_eq!(args[index], expected);
        }
        for (native, canonical) in [
            (command.get_current_dir().unwrap(), project.as_path()),
            (Path::new(args[1]), jar.as_path()),
            (Path::new(args[6]), config.as_path()),
            (Path::new(args[7]), model.as_path()),
        ] {
            assert!(native.is_absolute());
            assert_eq!(native.canonicalize().unwrap(), canonical);
            #[cfg(windows)]
            {
                assert!(canonical.to_str().unwrap().starts_with(r"\\?\"));
                assert!(!native.to_str().unwrap().starts_with(r"\\?\"));
            }
        }
        assert_eq!(
            fs::read_to_string(Path::new(args[6])).unwrap(),
            "frozen config"
        );
        assert_eq!(
            fs::read_to_string(Path::new(args[7])).unwrap(),
            "frozen model"
        );
        assert!(inside(&project, "../outside.tla", false).is_err());
    }

    #[test]
    fn tlc_rejection_includes_status_and_bounded_checker_streams() {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;

        let mut output = Capture {
            status: std::process::ExitStatus::from_raw(0),
            stdout: "Model checking completed. No error has been found.\n4 states generated, 2 distinct states found"
                .into(),
            stderr: String::new(),
        };
        assert!(validate_tlc_capture(&output).is_ok());
        output.status = std::process::ExitStatus::from_raw(256);
        output.stderr = "checker error".into();
        let reason = validate_tlc_capture(&output).unwrap_err();
        assert!(reason.contains(&output.status.to_string()), "{reason}");
        assert!(reason.contains(&output.stdout), "{reason}");
        assert!(reason.contains(&output.stderr), "{reason}");
        output.stdout = format!("{}stdout-omitted", "界".repeat(4096));
        output.stderr = format!("{}stderr-omitted", "é".repeat(4096));
        let reason = validate_tlc_capture(&output).unwrap_err();
        assert!(reason.contains(&"界".repeat(4096)));
        assert!(reason.contains(&"é".repeat(4096)));
        assert!(!reason.contains("omitted"));
        assert!(reason.chars().count() < 8500);
    }

    #[test]
    fn recursive_kani_evidence_contains_readable_diagnostics_and_no_directories() {
        let sb = CheckSandbox::new();
        let run = sb.evidence.join("formal-1-kani/formal-kani-123/nested");
        fs::create_dir_all(&run).unwrap();
        for name in ["report.json", "checker.stdout", "checker.stderr"] {
            fs::write(run.join(name), "diagnostic").unwrap();
        }
        fs::write(
            sb.evidence.join("formal-1-version.stdout"),
            "checker version",
        )
        .unwrap();
        fs::write(sb.evidence.join("formal-10.stdout"), "unrelated check").unwrap();
        let files = evidence_files(&sb.evidence, "formal-1");
        assert_eq!(files.len(), 4);
        for name in ["report.json", "checker.stdout", "checker.stderr"] {
            assert!(files.iter().any(|file| Path::new(file)
                .file_name()
                .is_some_and(|value| value == name)));
        }
        assert!(files.iter().all(|file| fs::read_to_string(file).is_ok()));
    }

    #[test]
    fn python_reports_reject_missing_duplicate_and_malformed_reports_with_diagnostics() {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;

        let mut output = Capture {
            status: std::process::ExitStatus::from_raw(0),
            stdout: String::new(),
            stderr: "ValueError: path is on mount".into(),
        };
        for stdout in ["", "VERITY_RESULT={}\nVERITY_RESULT={}\n"] {
            output.stdout = stdout.into();
            let error = python_report(&output).unwrap_err();
            assert!(error.starts_with("missing or duplicate Python runner report"));
            assert!(error.contains(&output.status.to_string()), "{error}");
            assert!(error.contains(&output.stderr), "{error}");
        }
        output.stderr = "diagnostic\n".repeat(1000);
        assert!(python_report(&output).unwrap_err().len() < 4500);
        output.stdout = "VERITY_RESULT=invalid\n".into();
        assert!(python_report(&output)
            .unwrap_err()
            .starts_with("malformed Python report"));
        output.stdout = "runner chatter\nVERITY_RESULT={\"executed\":1}\n".into();
        assert_eq!(python_report(&output).unwrap()["executed"], 1);
    }

    #[test]
    fn missing_checker_is_unavailable() {
        let sb = CheckSandbox::new();
        let cancelled = AtomicBool::new(false);
        let context = CheckContext {
            repo: Path::new("."),
            checkout: Path::new("."),
            evidence: &sb.evidence,
            timeout: Duration::from_secs(1),
            cancelled: &cancelled,
        };
        let deadline = Deadline::new(Instant::now(), context.timeout);
        let error = version(
            &context,
            &deadline,
            Path::new("."),
            "verity-checker-that-does-not-exist",
            &["--version"],
            "unused",
        )
        .unwrap_err();
        assert!(error.starts_with("unavailable:"), "{error}");
    }

    #[test]
    fn aborts_take_precedence_over_input_errors_and_cannot_pass() {
        let sb = CheckSandbox::new();
        let cancelled = AtomicBool::new(true);
        let context = sb.context(Duration::ZERO, &cancelled);
        let check = test_check(
            "aborted",
            Language::JavaScript,
            TestAdapter::Node,
            "missing",
            &["missing.test.mjs"],
        );
        let result = run_test(&context, &check, 0);
        assert_eq!(
            (result.outcome, result.reason.as_str()),
            (CheckingOutcome::Failed, "cancelled")
        );
        cancelled.store(false, std::sync::atomic::Ordering::Relaxed);
        let result = run_test(&context, &check, 0);
        assert_eq!(result.outcome, CheckingOutcome::Failed);
        assert!(result.reason.contains("wall-clock timeout"));
        let zero_deadline = Deadline::new(Instant::now(), Duration::ZERO);
        let phase_err = Err("delegation wall-clock timeout (phase: formal-0-preflight)".into());
        assert_eq!(
            finalize_check_outcome(&zero_deadline, &cancelled, phase_err.clone()),
            phase_err
        );
        cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            finalize_check_outcome(&zero_deadline, &cancelled, phase_err),
            Err("cancelled".into())
        );
    }

    #[test]
    fn baseline_freeze_resolves_rust_stem_submodules_python_local_imports_and_rejects_oversized_blobs(
    ) {
        let rust_deps = extract_rust_deps("tests/common/helpers.rs", "mod sub;\n");
        assert!(rust_deps.contains(&"tests/common/helpers/sub.rs".to_string()));
        assert!(rust_deps.contains(&"tests/common/helpers/sub/mod.rs".to_string()));

        let py_deps = extract_python_deps(
            "pkg/tests/test_app.py",
            "pkg/",
            "from fixtures.data import helper\nimport shared_utils as su\n",
        );
        for expected in [
            "pkg/fixtures/__init__.py",
            "pkg/fixtures/data.py",
            "pkg/fixtures/data/helper.py",
            "pkg/shared_utils.py",
        ] {
            assert!(py_deps.contains(&expected.to_string()), "{expected}");
        }

        let sb = CheckSandbox::new();
        sb.git_ok(&["init"]);
        fs::write(sb.repo.join("huge.py"), vec![b'a'; 4 * 1024 * 1024 + 1]).unwrap();
        let base = crate::git::commit_worktree_changes(&sb.repo, "huge").unwrap();
        let check = test_check(
            "py",
            Language::Python,
            TestAdapter::Unittest,
            ".",
            &["test_a.py"],
        );
        let err = freeze_baseline(&sb.repo, &base, &[check], &[]).unwrap_err();
        assert!(err.contains("4 MiB"), "{err}");
    }

    #[test]
    fn lean_preflight_error_parser_formats_structured_and_fallback_diagnostics() {
        let root = Path::new("/repo/worktree");
        let targets: std::collections::BTreeSet<String> =
            ["Retry.lean".to_string()].into_iter().collect();
        let cases = [
            (
                "VeritySourcePreflight.lean:2:0: error: VERITY_PREFLIGHT|unsupported_import|/repo/worktree/Retry.lean|3|1|Implementation",
                &[
                    "unsupported Lean candidate import 'Implementation'",
                    "Retry.lean:3:1",
                ][..],
                Some("outside requested targets"),
            ),
            (
                "VERITY_PREFLIGHT|unsupported_import|/repo/worktree/FormalSpec.lean|1|8|OtherMod",
                &[
                    "unsupported Lean candidate import 'OtherMod'",
                    "FormalSpec.lean:1:8",
                    "(outside requested targets)",
                ][..],
                None,
            ),
            (
                "error: VERITY_PREFLIGHT|unsupported_command|/repo/worktree/FormalSpec.lean|12|3|Lean.Parser.Command.eval",
                &[
                    "unsupported Lean candidate command 'Lean.Parser.Command.eval'",
                    "FormalSpec.lean:12:3",
                    "(outside requested targets)",
                ][..],
                None,
            ),
            (
                "plain lean parse failure without marker",
                &[
                    "Lean candidate syntax outside supported declaration subset:",
                    "plain lean parse failure without marker",
                ][..],
                Some("unavailable:"),
            ),
        ];
        for (raw, expected_parts, forbidden) in cases {
            let formatted = format_lean_preflight_error(raw, root, &targets);
            assert!(!formatted.starts_with("unavailable:"), "{formatted}");
            for part in expected_parts {
                assert!(
                    formatted.contains(part),
                    "missing '{part}' in '{formatted}'"
                );
            }
            if let Some(bad) = forbidden {
                assert!(
                    !formatted.contains(bad),
                    "unexpected '{bad}' in '{formatted}'"
                );
            }
        }
    }

    #[test]
    fn lean_preflight_scopes_sources_to_declared_paths_and_precompiled_artifacts_to_project_dir() {
        let spec = "theorem spec_ok : True := by trivial\n";
        let sb = CheckSandbox::git_repo(
            &[
                (
                    "lean_pkg/Retry.lean",
                    "theorem retry_ok : True := by trivial\n",
                ),
                ("lean_pkg/FormalSpec.lean", spec),
                (
                    "other_dir/Unrelated.lean",
                    "import Implementation\ntheorem bad : False := by sorry\n",
                ),
                ("other_dir/Stale.olean", "precompiled"),
            ],
            false,
        );
        let check = formal_check(
            "lean-scoped",
            FormalAdapter::Lean,
            "lean_pkg",
            &["Retry.lean"],
            vec![obligation("retry_ok")],
            vec![ContractArtifact {
                path: "FormalSpec.lean".into(),
                content: spec.into(),
            }],
        );
        let cancelled = AtomicBool::new(false);
        let context = sb.context(Duration::from_secs(5), &cancelled);
        let mut phases = Vec::new();
        let result = run_formal_with_phase(&context, &check, 0, |p| phases.push(p.to_string()));
        assert!(
            !result.reason.contains("Unrelated.lean")
                && !result.reason.contains("Stale.olean")
                && !result.reason.contains("hygiene"),
            "unrelated files must not block scoped Lean preflight: {result:?}"
        );
        assert_eq!(phases.first().map(String::as_str), Some("version"));

        sb.commit_file(
            "lean_pkg/InProject.olean",
            "precompiled",
            "add in-project olean",
        );
        let blocked = run_formal(&context, &check, 1);
        assert_eq!(blocked.outcome, CheckingOutcome::Failed);
        assert!(
            blocked
                .reason
                .contains("precompiled modules are unsupported"),
            "{blocked:?}"
        );
        assert!(
            blocked.reason.contains("lean_pkg/InProject.olean"),
            "{blocked:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn formal_proof_failure_reports_nonzero_executed_and_failed_counts() {
        use std::os::unix::fs::PermissionsExt;

        struct RestoreEnv(Option<std::ffi::OsString>);
        impl Drop for RestoreEnv {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(val) => std::env::set_var("VERITY_VERUS", val),
                    None => std::env::remove_var("VERITY_VERUS"),
                }
            }
        }

        let spec = "proof fn req() ensures true {}\n";
        let sb = CheckSandbox::git_repo(&[("spec.rs", spec)], false);
        let fake_verus = sb.root.join("fake-verus.sh");
        fs::write(
            &fake_verus,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'Verus 0.1'; exit 0; fi\necho 'verification results:: 0 verified, 1 errors'\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&fake_verus, fs::Permissions::from_mode(0o755)).unwrap();

        let _restore = RestoreEnv(std::env::var_os("VERITY_VERUS"));
        std::env::set_var("VERITY_VERUS", &fake_verus);

        let check = formal_check(
            "verus-fail-count",
            FormalAdapter::Verus,
            ".",
            &["spec.rs"],
            vec![Obligation {
                name: "req".into(),
                statement: "proof fn req() ensures true".into(),
            }],
            vec![ContractArtifact {
                path: "spec.rs".into(),
                content: spec.into(),
            }],
        );
        let cancelled = AtomicBool::new(false);
        let context = sb.context(Duration::from_secs(5), &cancelled);
        let result = run_formal(&context, &check, 0);
        assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
        assert_eq!((result.executed, result.failed), (1, 1), "{result:?}");
    }
}
