mod baseline;
mod formal;
mod test_runners;
pub mod tripwire;

use crate::process::{clean_environment, Capture, Deadline};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
pub use verity_core::check_policy::{
    parse_libtest, validate_lean_axioms, validate_tlc, validate_verus,
};
use verity_core::delegation::{
    CheckResult, CheckingOutcome, ClaimScope, CounterexampleV1, FormalCheck, ReplayStatus,
};

pub(crate) use baseline::{
    baseline_cargo_targets, freeze_cargo_targets, freeze_runner_configs, validate_added_configs,
};
pub use baseline::{freeze_baseline, tracked, validate_added_runner_configs, validate_baseline};
pub use formal::run_formal;
pub(crate) use formal::{
    run_formal_with_phase, validate_base_formal_artifacts, validate_formal_artifacts,
};
pub use test_runners::run_test;
pub use tripwire::{ResolvedTool, ToolchainSnapshot};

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
        counterexamples: Vec::new(),
    }
}

pub(super) fn text_evidence_digest(text: &str) -> String {
    verity_core::SpecDigest::of_spec(text).to_hex()
}

pub(super) fn capture_evidence_digest(output: &Capture) -> String {
    let mut combined = String::with_capacity(output.stdout.len() + output.stderr.len() + 32);
    combined.push_str(&output.status.to_string());
    combined.push('\n');
    combined.push_str(&output.stdout);
    combined.push_str("\n---stderr---\n");
    combined.push_str(&output.stderr);
    verity_core::SpecDigest::of_spec(&combined).to_hex()
}

pub(super) fn files_evidence_digest(files: &[String], fallback: &str) -> String {
    let mut entries = Vec::new();
    for file in files {
        if let Ok(bytes) = fs::read(file) {
            let label = Path::new(file)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| file.replace('\\', "/"));
            entries.push((label, bytes));
        }
    }
    if entries.is_empty() {
        return text_evidence_digest(fallback);
    }
    entries.sort();
    let mut combined = String::new();
    for (label, bytes) in entries {
        combined.push_str(&label);
        combined.push('\n');
        combined.push_str(&String::from_utf8_lossy(&bytes));
        combined.push('\n');
    }
    text_evidence_digest(&combined)
}

pub(crate) fn compact_line(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut count = 0usize;
    for word in text.split_whitespace() {
        if count > 0 {
            if count + 1 >= max_chars {
                break;
            }
            out.push(' ');
            count += 1;
        }
        for ch in word.chars() {
            if count >= max_chars {
                return out;
            }
            out.push(ch);
            count += 1;
        }
    }
    out
}

pub(super) fn infra_blocked(
    check_id: &str,
    tool: &str,
    code: &str,
    scope: ClaimScope,
    evidence_digest: String,
) -> CounterexampleV1 {
    CounterexampleV1::InfrastructureBlocked {
        check_id: check_id.into(),
        tool: tool.into(),
        code: code.into(),
        scope,
        replay: ReplayStatus::Unavailable,
        evidence_digest,
    }
}

pub(super) fn proof_obligation(
    check: &FormalCheck,
    obligation: impl Into<String>,
    goal: impl Into<String>,
    evidence_digest: String,
) -> CounterexampleV1 {
    CounterexampleV1::ProofObligation {
        check_id: check.id.clone(),
        obligation: obligation.into(),
        goal: goal.into(),
        scope: check.scope,
        replay: ReplayStatus::Untried,
        evidence_digest,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_code_examples(
    out: &mut Vec<CounterexampleV1>,
    check_id: &str,
    target: &str,
    adapter_name: &str,
    failed_cases: Vec<(String, String)>,
    fallback_case_id: Option<String>,
    fallback_summary: String,
    evidence_digest: String,
) {
    if failed_cases.is_empty() {
        out.push(CounterexampleV1::CodeExample {
            check_id: check_id.into(),
            target: target.into(),
            case_id: fallback_case_id,
            summary: fallback_summary,
            scope: ClaimScope::Code,
            replay: ReplayStatus::Untried,
            evidence_digest,
        });
    } else {
        for (case_id, label) in failed_cases {
            out.push(CounterexampleV1::CodeExample {
                check_id: check_id.into(),
                target: target.into(),
                case_id: Some(case_id),
                summary: format!("{adapter_name} test case {label} failed"),
                scope: ClaimScope::Code,
                replay: ReplayStatus::Untried,
                evidence_digest: evidence_digest.clone(),
            });
        }
    }
}

pub(super) fn classify_infrastructure_code(reason: &str) -> &'static str {
    if reason.starts_with("unavailable:") {
        "tool_unavailable"
    } else if reason.contains("wall-clock timeout") {
        "timeout"
    } else if reason == "cancelled" {
        "cancelled"
    } else if reason.contains("hygiene") {
        "hygiene_rejected"
    } else if reason.contains("artifact") {
        "artifact_invalid"
    } else {
        "checker_blocked"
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

pub const CARGO_TARGET_ISOLATION_MODE: &str = "isolated_per_checkout";

pub(super) struct IsolatedCargoTarget {
    path: PathBuf,
}

impl IsolatedCargoTarget {
    pub(super) fn new(checkout: &Path, stem: &str) -> Result<Self, String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let checkout_digest =
            verity_core::SpecDigest::of_spec(&checkout.to_string_lossy()).to_hex();
        let safe_stem: String = stem
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let dir = std::env::temp_dir().join(format!(
            "verity-cargo-target-{}-{safe_stem}-{}-{seq}",
            std::process::id(),
            &checkout_digest[..12],
        ));
        fs::create_dir_all(&dir)
            .map_err(|e| format!("failed to create isolated cargo target dir: {e}"))?;
        let canonical = external_native_path(&dir.canonicalize().unwrap_or(dir));
        Ok(Self { path: canonical })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for IsolatedCargoTarget {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(super) struct IsolatedCargoHome {
    path: PathBuf,
}

impl IsolatedCargoHome {
    pub(super) fn new(checkout: &Path, stem: &str) -> Result<Self, String> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let checkout_digest =
            verity_core::SpecDigest::of_spec(&checkout.to_string_lossy()).to_hex();
        let safe_stem: String = stem
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let dir = std::env::temp_dir().join(format!(
            "verity-cargo-home-{}-{safe_stem}-{}-{seq}",
            std::process::id(),
            &checkout_digest[..12],
        ));
        fs::create_dir_all(&dir)
            .map_err(|e| format!("failed to create isolated cargo home dir: {e}"))?;
        let canonical = external_native_path(&dir.canonicalize().unwrap_or(dir));
        let host_cargo_home = std::env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo")))
            .or_else(|| std::env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join(".cargo")));
        if let Some(host_home) = host_cargo_home {
            for cache_dir in ["registry", "git"] {
                let src = host_home.join(cache_dir);
                if src.is_dir() {
                    let dst = canonical.join(cache_dir);
                    #[cfg(unix)]
                    let _ = std::os::unix::fs::symlink(&src, &dst);
                    #[cfg(windows)]
                    let _ = command(
                        &(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())
                            + r"\System32\cmd.exe"),
                        &canonical,
                    )
                    .args(["/C", "mklink", "/J"])
                    .arg(external_native_path(&dst))
                    .arg(external_native_path(&src))
                    .output();
                }
            }
        }
        Ok(Self { path: canonical })
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for IsolatedCargoHome {
    fn drop(&mut self) {
        for cache_dir in ["registry", "git"] {
            let link = self.path.join(cache_dir);
            #[cfg(unix)]
            let _ = fs::remove_file(&link);
            #[cfg(windows)]
            let _ = fs::remove_dir(&link);
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(super) fn reject_ancestor_cargo_config(checkout: &Path) -> Result<(), String> {
    let canonical = checkout
        .canonicalize()
        .map_err(|e| format!("failed to canonicalize checkout for Cargo config check: {e}"))?;
    for ancestor in canonical.ancestors().skip(1) {
        let cargo_dir = ancestor.join(".cargo");
        for name in ["config", "config.toml"] {
            let candidate = cargo_dir.join(name);
            if candidate.symlink_metadata().is_ok() {
                return Err(format!(
                    "rejected ancestor Cargo config outside checkout: {}",
                    candidate.display()
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn command(program: &str, cwd: &Path) -> Command {
    let mut command =
        Command::new(tripwire::resolve_program(program).unwrap_or_else(|| program.into()));
    clean_environment(&mut command);
    command.current_dir(cwd);
    command
}

pub(super) fn cargo_command(cwd: &Path, target_dir: &Path, cargo_home: &Path) -> Command {
    let mut cmd = command("cargo", cwd);
    for (variable, tool) in [("RUSTC", "rustc"), ("RUSTDOC", "rustdoc")] {
        if let Some(path) = tripwire::resolve_program(tool) {
            cmd.env(variable, path);
        }
    }
    cmd.env("CARGO_TARGET_DIR", target_dir)
        .env("CARGO_HOME", cargo_home)
        .env("CARGO_INCREMENTAL", "0");
    cmd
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
    run_with_stdout(context, deadline, command, stem, None)
}

pub(super) fn run_with_stdout(
    context: &CheckContext<'_>,
    deadline: &Deadline,
    command: &mut Command,
    stem: &str,
    stdout_file: Option<&Path>,
) -> Result<Capture, String> {
    let remaining = deadline.remaining(context.cancelled).map_err(|err| {
        if err.contains("wall-clock timeout") {
            format!("{err} (phase: {stem})")
        } else {
            err
        }
    })?;
    crate::process::capture_with_stdout(
        command,
        &context.evidence.join(stem),
        stdout_file,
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
            "unavailable: {program} version query failed ({}; see evidence logs for {stem})",
            output.status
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

    pub(super) struct CheckSandbox {
        root: PathBuf,
        repo: PathBuf,
        evidence: PathBuf,
    }

    impl CheckSandbox {
        pub(super) fn new() -> Self {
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

        pub(super) fn write_files(&self, files: &[(&str, &str)]) {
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

        pub(super) fn context<'a>(
            &'a self,
            timeout: Duration,
            cancelled: &'a AtomicBool,
        ) -> CheckContext<'a> {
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

    pub(super) fn test_check(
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
        assert_eq!(
            Path::new(command.get_program()).file_stem().unwrap(),
            "java"
        );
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
        assert!(reason.contains("checker error"), "{reason}");
        output.stdout = format!("{}stdout-omitted", "界".repeat(4096));
        output.stderr = format!("{}stderr-omitted", "é".repeat(4096));
        let reason = validate_tlc_capture(&output).unwrap_err();
        assert!(reason.contains(&output.status.to_string()), "{reason}");
        assert!(!reason.contains(&"界".repeat(256)), "{reason}");
        assert!(!reason.contains(&"é".repeat(256)), "{reason}");
        assert!(!reason.contains("omitted"), "{reason}");
        assert!(reason.chars().count() < 512, "{reason}");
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
        assert!(python_report(&output).unwrap_err().len() < 512);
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
    struct RestoreEnv(&'static str, Option<std::ffi::OsString>);
    #[cfg(unix)]
    impl Drop for RestoreEnv {
        fn drop(&mut self) {
            match self.1.take() {
                Some(val) => std::env::set_var(self.0, val),
                None => std::env::remove_var(self.0),
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn formal_proof_failure_reports_nonzero_executed_and_failed_counts() {
        use std::os::unix::fs::PermissionsExt;

        let spec = "proof fn req() ensures true {}\n";
        let sb = CheckSandbox::git_repo(&[("spec.rs", spec)], false);
        let fake_verus = sb.root.join("fake-verus.sh");
        fs::write(
            &fake_verus,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'Verus 0.1'; exit 0; fi\necho 'verification results:: 0 verified, 1 errors'\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&fake_verus, fs::Permissions::from_mode(0o755)).unwrap();

        let _restore = RestoreEnv("VERITY_VERUS", std::env::var_os("VERITY_VERUS"));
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
        assert_eq!(result.counterexamples.len(), 1, "{result:?}");
        assert_eq!(result.counterexamples[0].validate(), Ok(()));
        assert!(
            matches!(
                &result.counterexamples[0],
                CounterexampleV1::ProofObligation {
                    check_id,
                    obligation,
                    ..
                } if check_id == "verus-fail-count" && obligation == "req"
            ),
            "{result:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn formal_adapters_emit_structured_counterexamples_without_embedding_raw_stderr() {
        use std::os::unix::fs::PermissionsExt;

        // 1. Unavailable formal tool (TLAPS) -> InfrastructureBlocked with valid 64-hex digest.
        let sb = CheckSandbox::git_repo(&[("Spec.tla", "---- MODULE Spec ----\n====\n")], false);
        let cancelled = AtomicBool::new(false);
        let context = sb.context(Duration::from_secs(5), &cancelled);
        let tlaps_check = formal_check(
            "tlaps-unavail",
            FormalAdapter::Tlaps,
            ".",
            &["Spec.tla"],
            vec![obligation("Safety")],
            vec![ContractArtifact {
                path: "Spec.tla".into(),
                content: "---- MODULE Spec ----\n====\n".into(),
            }],
        );
        let tlaps_res = run_formal(&context, &tlaps_check, 0);
        assert_eq!(tlaps_res.outcome, CheckingOutcome::Failed);
        assert!(tlaps_res.unavailable);
        assert_eq!(tlaps_res.counterexamples.len(), 1, "{tlaps_res:?}");
        assert_eq!(tlaps_res.counterexamples[0].validate(), Ok(()));
        assert!(
            matches!(
                &tlaps_res.counterexamples[0],
                CounterexampleV1::InfrastructureBlocked { tool, code, .. }
                    if tool == "tlaps" && code == "tool_unavailable"
            ),
            "{tlaps_res:?}"
        );

        // 2. Kani assertion counterexample -> BoundedAssertion without embedding 4 KiB stderr.
        let kani_src =
            "\n\n\n\n\n\n\n\n\n#[kani::proof]\nfn verify_failure() {\n    assert!(false);\n}\n";
        let kani_sb = CheckSandbox::git_repo(&[("proof.rs", kani_src)], true);
        let fixture_path = kani_sb.root.join("kani-failure-fixture.json");
        fs::write(
            &fixture_path,
            include_str!("../../../verity-core/tests/fixtures/kani-0.68.0-failure.json"),
        )
        .unwrap();
        let fake_kani = kani_sb.root.join("fake-kani.sh");
        let kani_script = format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'kani 0.68.0'; exit 0; fi\n\
report=\"\"\n\
while [ $# -gt 0 ]; do\n\
  if [ \"$1\" = \"--export-json\" ]; then report=\"$2\"; shift 2; else shift; fi\n\
done\n\
printf '%s\\n' \"{}\" >&2\n\
cp \"{}\" \"$report\"\n\
exit 1\n",
            "K".repeat(4500),
            fixture_path.display()
        );
        fs::write(&fake_kani, kani_script).unwrap();
        fs::set_permissions(&fake_kani, fs::Permissions::from_mode(0o755)).unwrap();

        let _restore_kani = RestoreEnv("VERITY_KANI", std::env::var_os("VERITY_KANI"));
        std::env::set_var("VERITY_KANI", &fake_kani);

        let kani_check = formal_check(
            "kani-ce",
            FormalAdapter::Kani,
            ".",
            &["proof.rs"],
            vec![obligation("verify_failure")],
            vec![ContractArtifact {
                path: "proof.rs".into(),
                content: kani_src.into(),
            }],
        );
        let kani_ctx = kani_sb.context(Duration::from_secs(10), &cancelled);
        let kani_res = run_formal(&kani_ctx, &kani_check, 0);
        assert_eq!(kani_res.outcome, CheckingOutcome::Failed, "{kani_res:?}");
        assert!(!kani_res.reason.contains(&"K".repeat(256)), "{kani_res:?}");
        assert!(kani_res.reason.len() < 512, "{kani_res:?}");
        assert_eq!(kani_res.counterexamples.len(), 1, "{kani_res:?}");
        assert_eq!(kani_res.counterexamples[0].validate(), Ok(()));
        assert!(
            matches!(
                &kani_res.counterexamples[0],
                CounterexampleV1::BoundedAssertion { check_id, harness, .. }
                    if check_id == "kani-ce" && harness == "verify_failure"
            ),
            "{kani_res:?}"
        );
    }

    #[test]
    fn tlc_counterexample_extraction_emits_valid_state_trace_without_raw_4k_stderr() {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;

        let output = Capture {
            status: std::process::ExitStatus::from_raw(256),
            stdout: format!(
                "TLC2 Version 2.18\nError: Invariant Safety is violated.\nState 1: <Initial predicate>\n/\\ x = 0\nState 2: <Next>\n/\\ x = -1\n{}",
                "T".repeat(4500)
            ),
            stderr: "E".repeat(4500),
        };
        let ce = super::formal::extract_tlc_counterexample(
            "tlc-1",
            &[obligation("Safety")],
            &output,
            ClaimScope::Model,
        );
        assert_eq!(ce.validate(), Ok(()));
        match ce {
            CounterexampleV1::StateTrace {
                check_id,
                property,
                steps,
                scope,
                ..
            } => {
                assert_eq!(check_id, "tlc-1");
                assert!(property.contains("Safety"), "{property}");
                assert_eq!(scope, ClaimScope::Model);
                assert!(steps.len() >= 2, "{steps:?}");
                assert!(steps.iter().all(|s| s.len() <= 240));
            }
            other => panic!("expected StateTrace, got {other:?}"),
        }
    }

    #[test]
    fn files_evidence_digest_is_path_independent_and_sensitive_to_name_and_content() {
        let sb = CheckSandbox::new();
        let dir_a = sb.root.join("worktree-alpha/evidence");
        let dir_b = sb.root.join("nested/worktree-beta/evidence");
        fs::create_dir_all(&dir_a).unwrap();
        fs::create_dir_all(&dir_b).unwrap();

        let write = |dir: &Path, name: &str, body: &str| {
            let path = dir.join(name);
            fs::write(&path, body).unwrap();
            path.to_string_lossy().into_owned()
        };

        let files_a = vec![
            write(&dir_a, "checker.stdout", "violation at step 2\n"),
            write(&dir_a, "checker.stderr", "exit status 1\n"),
        ];
        let files_b = vec![
            write(&dir_b, "checker.stderr", "exit status 1\n"),
            write(&dir_b, "checker.stdout", "violation at step 2\n"),
        ];

        let digest_a = files_evidence_digest(&files_a, "fallback");
        let digest_b = files_evidence_digest(&files_b, "fallback");
        assert_eq!(digest_a.len(), 64);
        assert!(digest_a
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
        assert_eq!(digest_a, digest_b);

        let diff_content = vec![
            write(&dir_b, "checker.stdout", "violation at step 3\n"),
            files_b[0].clone(),
        ];
        assert_ne!(files_evidence_digest(&diff_content, "fallback"), digest_a);

        let diff_name = vec![
            write(&dir_b, "report.stdout", "violation at step 2\n"),
            files_b[0].clone(),
        ];
        assert_ne!(files_evidence_digest(&diff_name, "fallback"), digest_a);
    }

    #[test]
    fn isolated_cargo_target_uses_distinct_dirs_and_cleans_up_on_drop() {
        let sb = CheckSandbox::new();
        let checkout_a = sb.root.join("candidate-a");
        let checkout_b = sb.root.join("candidate-b");
        fs::create_dir_all(&checkout_a).unwrap();
        fs::create_dir_all(&checkout_b).unwrap();

        let path_a;
        let path_b;
        {
            let target_a = IsolatedCargoTarget::new(&checkout_a, "test-0").unwrap();
            let target_b = IsolatedCargoTarget::new(&checkout_b, "test-0").unwrap();
            path_a = target_a.path().to_path_buf();
            path_b = target_b.path().to_path_buf();
            assert_ne!(path_a, path_b);
            assert!(path_a.is_dir());
            assert!(path_b.is_dir());
            if let Ok(host_target) = std::env::var("CARGO_TARGET_DIR") {
                assert_ne!(path_a, Path::new(&host_target));
                assert_ne!(path_b, Path::new(&host_target));
            }
            let home_a = IsolatedCargoHome::new(&checkout_a, "test-0").unwrap();
            let cmd = cargo_command(&checkout_a, target_a.path(), home_a.path());
            assert!(!home_a.path().join("config").exists());
            assert!(!home_a.path().join("config.toml").exists());
            let envs: std::collections::BTreeMap<_, _> = cmd
                .get_envs()
                .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
                .collect();
            assert_eq!(
                envs.get("CARGO_TARGET_DIR").map(String::as_str),
                Some(path_a.to_str().unwrap())
            );
            assert_eq!(
                envs.get("CARGO_HOME").map(String::as_str),
                Some(home_a.path().to_str().unwrap())
            );
            assert_eq!(envs.get("CARGO_INCREMENTAL").map(String::as_str), Some("0"));
        }
        assert!(!path_a.exists());
        assert!(!path_b.exists());
    }

    #[test]
    fn reject_ancestor_cargo_config_blocks_parent_config_toml_only() {
        let sb = CheckSandbox::new();
        let checkout = sb.root.join("parent/checkout");
        fs::create_dir_all(&checkout).unwrap();
        assert!(reject_ancestor_cargo_config(&checkout).is_ok());

        // Inside the checkout itself is allowed (outside-checkout check only).
        fs::create_dir_all(checkout.join(".cargo")).unwrap();
        fs::write(checkout.join(".cargo/config.toml"), "[build]\n").unwrap();
        assert!(reject_ancestor_cargo_config(&checkout).is_ok());

        // Ancestor directory .cargo/config.toml must fail closed.
        let parent_cargo = sb.root.join("parent/.cargo");
        fs::create_dir_all(&parent_cargo).unwrap();
        fs::write(parent_cargo.join("config.toml"), "[build]\n").unwrap();
        let err = reject_ancestor_cargo_config(&checkout).unwrap_err();
        assert!(err.contains("ancestor Cargo config"), "{err}");
    }

    #[test]
    fn isolated_cargo_home_links_host_caches_and_keeps_them_on_drop() {
        struct RestoreCargoHome(Option<std::ffi::OsString>);
        impl Drop for RestoreCargoHome {
            fn drop(&mut self) {
                match self.0.take() {
                    Some(val) => std::env::set_var("CARGO_HOME", val),
                    None => std::env::remove_var("CARGO_HOME"),
                }
            }
        }

        let sb = CheckSandbox::new();
        let host = sb.root.join("host cargo home");
        fs::create_dir_all(host.join("registry/src/x")).unwrap();
        fs::write(host.join("registry/src/x/lib.rs"), "pub fn x() {}\n").unwrap();
        fs::create_dir_all(host.join("git/db")).unwrap();
        fs::write(host.join("git/db/y"), "y\n").unwrap();
        let checkout = sb.root.join("checkout");
        fs::create_dir_all(&checkout).unwrap();

        let _restore = RestoreCargoHome(std::env::var_os("CARGO_HOME"));
        std::env::set_var("CARGO_HOME", &host);
        let home = IsolatedCargoHome::new(&checkout, "test-cargo-home").unwrap();
        let isolated = home.path().to_path_buf();
        assert_eq!(
            fs::read_to_string(isolated.join("registry/src/x/lib.rs")).unwrap(),
            "pub fn x() {}\n"
        );
        fs::write(isolated.join("registry/marker"), "m").unwrap();
        assert!(host.join("registry/marker").is_file());
        drop(home);

        assert!(!isolated.exists());
        assert!(host.join("registry/src/x/lib.rs").is_file());
        assert!(host.join("git/db/y").is_file());
        assert!(host.join("registry/marker").is_file());
    }
}
