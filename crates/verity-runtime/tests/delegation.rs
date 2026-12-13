mod common;

use common::{init_git_repo, wait_for, TempDir};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use verity_core::delegation::*;
use verity_core::CommitOid;
use verity_runtime::checks::{
    freeze_baseline, run_formal, validate_added_runner_configs, validate_baseline, CheckContext,
};
use verity_runtime::delegation::{
    candidate_ref, cleanup, delegate_with_options, list_results, load_result, DelegateOptions,
    EdgeKind, EventKind, ObjectKind, VerificationStore,
};
use verity_runtime::git::{commit_worktree_changes, read_ref, run_git};

struct Repository(TempDir);
impl Repository {
    fn new() -> Self {
        let dir = TempDir::new("verity-delegation");
        init_git_repo(
            dir.path(),
            &[
                ("src/value.mjs", "export const value = 1;\n"),
                (
                    "src/config.rs",
                    "fn config() { let _ = \"a\".split(','); wait(); }\n",
                ),
                ("package.json", "{\"type\":\"module\"}\n"),
                (
                    "tests/value.test.mjs",
                    "import {test} from 'node:test'; import assert from 'node:assert/strict'; import {value} from '../src/value.mjs'; test('required value',()=>assert.equal(value,2));\n",
                ),
            ],
            "baseline",
        );
        Self(dir)
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn head(&self) -> CommitOid {
        read_ref(self.path(), "HEAD").unwrap().unwrap()
    }

    fn commit_files(&self, files: &[(&str, &str)], message: &str) -> CommitOid {
        for (name, content) in files {
            let path = self.path().join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, content).unwrap();
        }
        commit_worktree_changes(self.path(), message).unwrap()
    }

    fn request(&self, task: &str, mode: &str) -> DelegationRequest {
        let mode = match mode {
            "audit" => DelegationMode::Audit,
            "tested" => DelegationMode::Tested {
                base_ref: "HEAD".into(),
                write_scope: vec!["src".into(), "tests".into(), "package.json".into()],
                forbidden: vec![],
                acceptance: "value equals two".into(),
                checks: vec![test_check(
                    "value",
                    Language::JavaScript,
                    TestAdapter::Node,
                    ".",
                    &["tests/value.test.mjs"],
                    &[],
                )],
            },
            _ => DelegationMode::Unchecked {
                base_ref: "HEAD".into(),
                write_scope: vec!["src".into()],
                forbidden: vec![],
                exception_reason: "fixture explicitly exercises unchecked completion".into(),
            },
        };
        DelegationRequest {
            repo_path: self.path().to_string_lossy().into_owned(),
            task_id: task.into(),
            retry_of: None,
            goal: "update only assigned tree and commit".into(),
            execution: Execution {
                provider: "fixture".into(),
                model: "model".into(),
                thinking: Some("off".into()),
                timeout_secs: 15,
                max_tool_calls: 8,
            },
            mode,
        }
    }

    fn formal_request(
        &self,
        task: &str,
        write_scope: &[&str],
        identity: &str,
        check: FormalCheck,
    ) -> DelegationRequest {
        let mut req = self.request(task, "unchecked");
        req.mode = DelegationMode::Formal {
            base_ref: "HEAD".into(),
            write_scope: write_scope.iter().map(|&s| s.into()).collect(),
            forbidden: vec![],
            contract: FormalContract {
                identity: identity.into(),
                checks: vec![check],
            },
        };
        req
    }

    fn tested_checks(&self) -> Vec<TestCheck> {
        match self.request("freeze", "tested").mode {
            DelegationMode::Tested { checks, .. } => checks,
            _ => unreachable!(),
        }
    }
}

fn test_check(
    id: &str,
    language: Language,
    adapter: TestAdapter,
    project_dir: &str,
    targets: &[&str],
    protected_paths: &[&str],
) -> TestCheck {
    TestCheck {
        id: id.into(),
        language,
        adapter,
        project_dir: project_dir.into(),
        targets: targets.iter().map(|&t| t.into()).collect(),
        protected_paths: protected_paths.iter().map(|&p| p.into()).collect(),
    }
}

fn formal_check_fixture(
    id: &str,
    adapter: FormalAdapter,
    target: &str,
    obligation_name: &str,
    obligation_statement: &str,
    artifact_source: Option<&str>,
) -> FormalCheck {
    FormalCheck {
        id: id.into(),
        adapter,
        project_dir: ".".into(),
        targets: vec![target.into()],
        obligations: vec![Obligation {
            name: obligation_name.into(),
            statement: obligation_statement.into(),
        }],
        artifacts: artifact_source
            .map(|content| {
                vec![ContractArtifact {
                    path: target.into(),
                    content: content.into(),
                }]
            })
            .unwrap_or_default(),
        scope: ClaimScope::Code,
        assumptions: vec![],
        bounds: vec![],
        allowed_axioms: vec![],
    }
}

fn options(scenario: &str) -> DelegateOptions {
    DelegateOptions {
        pi_program: Some("node".into()),
        pi_args: vec![
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/delegation-worker.mjs")
                .to_string_lossy()
                .into_owned(),
            scenario.into(),
        ],
        providers_json: Some(
            r#"[{"id":"fixture","base_url":"http://127.0.0.1:1/v1","api":"openai_compatible","models":["model"],"api_key_env":null},{"id":"other","base_url":"http://127.0.0.1:1","models":["other"]}]"#
                .into(),
        ),
        provider_keys: BTreeMap::from([(
            "VERITY_DESKTOP_KEY_OTHER".into(),
            "unused-fixture-value".into(),
        )]),
        cancelled: Arc::new(AtomicBool::new(false)),
        ..DelegateOptions::default()
    }
}

#[test]
fn conflicting_allowed_and_forbidden_commit_never_reaches_candidate_checker() {
    let repo = Repository::new();
    let mut request = repo.request("conflicting-scope", "tested");
    let DelegationMode::Tested { forbidden, .. } = &mut request.mode else {
        unreachable!()
    };
    forbidden.push("src/config.rs".into());
    let result = delegate_with_options(request, options("out-of-scope")).unwrap();
    assert_eq!(result.checking, CheckingOutcome::Failed);
    assert!(result.reason.contains("src/config.rs"), "{}", result.reason);
    assert!(result.checks.is_empty());
    assert!(result.checked_commit.is_none());
    assert_ne!(result.candidate_commit, result.base_commit);
}

#[test]
fn missing_baseline_case_fails_even_when_unchanged_target_runs_another() {
    let repo = Repository::new();
    repo.commit_files(
        &[(
            "tests/value.test.mjs",
            "import {test} from 'node:test'; import {value} from '../src/value.mjs';\n\
             test('remaining', () => {});\n\
             if (value === 1) test('required baseline case', () => {});\n",
        )],
        "baseline with two cases",
    );
    let result = delegate_with_options(repo.request("omitted", "tested"), options("pass")).unwrap();
    assert_eq!(result.checking, CheckingOutcome::Failed);
    assert_eq!(result.phase.as_deref(), Some("checking"));
    assert_eq!(result.checks[0].executed, 1);
    assert!(
        result
            .reason
            .contains("required baseline test case did not execute")
            && result.reason.contains("required baseline case"),
        "{}",
        result.reason
    );
    assert_eq!(result.checked_commit, result.candidate_commit);
}

#[test]
fn checker_head_drift_rejects_the_verdict_before_the_next_adapter() {
    let repo = Repository::new();
    repo.commit_files(
        &[(
            "tests/value.test.mjs",
            "import {test} from 'node:test'; import assert from 'node:assert/strict';\n\
             import {spawnSync} from 'node:child_process'; import {value} from '../src/value.mjs';\n\
             test('required value', () => {\n\
               if (value === 2) {\n\
                 const result = spawnSync('git', ['-c', 'user.name=Fixture', '-c',\n\
                   'user.email=fixture@example.invalid', 'commit', '--allow-empty', '-m', 'checker drift']);\n\
                 assert.equal(result.status, 0, String(result.stderr));\n\
               }\n\
             });\n",
        )],
        "baseline with checker drift control",
    );
    let mut request = repo.request("checker-drift", "tested");
    let DelegationMode::Tested { checks, .. } = &mut request.mode else {
        unreachable!()
    };
    let mut second = checks[0].clone();
    second.id = "second".into();
    checks.push(second);
    let result = delegate_with_options(request, options("pass")).unwrap();
    assert_eq!(result.checking, CheckingOutcome::Failed);
    assert!(
        result.reason.contains("checker HEAD changed"),
        "{}",
        result.reason
    );
    assert!(result.checked_commit.is_none());
    assert_eq!(result.checks.len(), 1);
    assert_eq!(result.checks[0].outcome, CheckingOutcome::Failed);
}

#[test]
fn trailing_checker_path_separators_cannot_exclude_baseline_inputs() {
    let repo = Repository::new();
    repo.commit_files(
        &[
            (
                "gate/tests/required.mjs",
                "import {test} from 'node:test'; test('required', () => {});\n",
            ),
            ("gate/tests/control.mjs", "export const control = true;\n"),
            (
                "gate/support/settings.mjs",
                "export const enabled = true;\n",
            ),
        ],
        "baseline checker fixtures",
    );
    for (scenario, project, protected, changed) in [
        (
            "trailing-project",
            "gate/",
            "support",
            "gate/tests/control.mjs",
        ),
        (
            "trailing-protected",
            "gate",
            "support/",
            "gate/support/settings.mjs",
        ),
    ] {
        let mut request = repo.request(scenario, "tested");
        let DelegationMode::Tested {
            checks,
            write_scope,
            ..
        } = &mut request.mode
        else {
            unreachable!()
        };
        write_scope.push("gate".into());
        checks[0].project_dir = project.into();
        checks[0].targets = vec!["tests/required.mjs".into()];
        checks[0].protected_paths = vec![protected.into()];
        let result = delegate_with_options(request, options(scenario)).unwrap();
        assert_eq!(result.checking, CheckingOutcome::Failed);
        assert!(
            result
                .reason
                .contains("required baseline test/config changed")
                && result.reason.contains(changed),
            "{}",
            result.reason
        );
    }
}

#[test]
fn dead_controller_marker_allows_cleanup_but_live_owner_blocks_it() {
    let repo = Repository::new();
    let result =
        delegate_with_options(repo.request("abandoned", "unchecked"), options("pass")).unwrap();
    let candidate = result.candidate_commit.as_deref().unwrap();
    let active = repo.path().join(".git/verity-delegations/abandoned/active");
    let mut interrupted = result.clone();
    interrupted.lifecycle = Lifecycle::Running;
    fs::write(active.with_file_name("result.json"), interrupted.to_json()).unwrap();

    fs::write(&active, "locked\n").unwrap();
    let ownership = fs::OpenOptions::new().write(true).open(&active).unwrap();
    ownership.lock().unwrap();
    assert!(cleanup(repo.path(), "abandoned", candidate)
        .unwrap_err()
        .contains("active"));
    drop(ownership);

    fs::write(&active, std::process::id().to_string()).unwrap();
    assert!(cleanup(repo.path(), "abandoned", candidate)
        .unwrap_err()
        .contains("active"));

    let mut exited = std::process::Command::new("git")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = exited.id();
    assert!(exited.wait().unwrap().success());
    drop(exited);
    fs::write(&active, pid.to_string()).unwrap();
    assert!(verity_runtime::delegation::cancel(repo.path(), "abandoned")
        .unwrap_err()
        .contains("not active"));
    let cleaned = cleanup(repo.path(), "abandoned", candidate).unwrap();
    assert!(cleaned.cleaned_up);
    assert_eq!(cleaned.lifecycle, Lifecycle::Failed);
    assert!(!active.exists());
}

fn cargo_gate(repo: &Repository, name: &str, path: &str, harness: bool, source: &str) {
    repo.commit_files(
        &[
            ("Cargo.toml", &format!("[package]\nname = 'acceptance-fixture'\nversion = '0.1.0'\nedition = '2021'\n\n[[test]]\nname = '{name}'\npath = '{path}'\n'harness' = {harness}\n")),
            ("Cargo.lock", "version = 4\n\n[[package]]\nname = \"acceptance-fixture\"\nversion = \"0.1.0\"\n"),
            ("src/lib.rs", ""),
            (path, source),
        ],
        "baseline checker fixtures",
    );
}

const PASSING_CUSTOM_HARNESS: &str = r#"fn main() {
            if std::env::args().any(|arg| arg == "--list") {
                println!("required: test");
            } else {
                println!("test required ... ok");
                println!("test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s");
            }
        }"#;

#[test]
fn cargo_adapter_enforces_harness_workspace_and_manifest_target_boundaries() {
    type Case = (
        &'static str,
        &'static str,
        fn(&Repository),
        &'static [&'static str],
        fn(&DelegationResult),
    );
    let cases: [Case; 3] = [
        (
            "cargo-custom",
            "test:custom",
            |repo| {
                cargo_gate(
                    repo,
                    "custom",
                    "tests/custom.rs",
                    false,
                    PASSING_CUSTOM_HARNESS,
                )
            },
            &["custom Cargo test harness"],
            |r| assert!(r.checked_commit.is_none()),
        ),
        (
            "cargo-workspace",
            "test:custom",
            |repo| {
                repo.commit_files(
                    &[
                        ("Cargo.toml", "[package]\nname = 'root'\nversion = '0.1.0'\nedition = '2021'\n[workspace]\nmembers = ['member']\ndefault-members = ['member']\n"),
                        ("Cargo.lock", "version = 4\n\n[[package]]\nname = \"member\"\nversion = \"0.1.0\"\n\n[[package]]\nname = \"root\"\nversion = \"0.1.0\"\n"),
                        ("src/lib.rs", ""),
                        ("tests/custom.rs", "#[test] fn required() { assert_eq!(1, 2); }\n"),
                        ("member/Cargo.toml", "[package]\nname = 'member'\nversion = '0.1.0'\nedition = '2021'\n[[test]]\nname = 'custom'\nharness = false\n"),
                        ("member/tests/custom.rs", PASSING_CUSTOM_HARNESS),
                    ],
                    "baseline checker fixtures",
                );
            },
            &["required tests did not pass"],
            |r| assert_eq!(r.checks[0].failed, 1, "{}", r.reason),
        ),
        (
            "cargo-explicit",
            "test:required",
            |repo| {
                repo.commit_files(
                    &[(
                        "quality/assertions.rs",
                        "#[test] fn original() { assert_eq!(1, 2); }\n",
                    )],
                    "baseline checker fixtures",
                );
                cargo_gate(
                    repo,
                    "required",
                    "quality/verify.rs",
                    true,
                    "mod assertions;\n",
                );
            },
            &["required baseline test/config changed", "quality/verify.rs"],
            |r| assert_ne!(r.candidate_commit, r.base_commit),
        ),
    ];
    for (task, target, setup, reasons, check_extra) in cases {
        let repo = Repository::new();
        setup(&repo);
        let mut request = repo.request(task, "tested");
        let DelegationMode::Tested {
            checks,
            write_scope,
            ..
        } = &mut request.mode
        else {
            unreachable!()
        };
        write_scope.push("quality".into());
        checks[0].language = Language::Rust;
        checks[0].adapter = TestAdapter::Cargo;
        checks[0].targets = vec![target.into()];
        let result = delegate_with_options(request, options(task)).unwrap();
        assert_eq!(result.checking, CheckingOutcome::Failed, "{task}");
        for snippet in reasons {
            assert!(result.reason.contains(snippet), "{task}: {}", result.reason);
        }
        check_extra(&result);
    }
}

#[test]
fn cargo_lib_embedded_tests_are_frozen_while_non_test_sources_and_entrypoints_remain_editable() {
    let repo = Repository::new();
    let base = repo.commit_files(
        &[
            (
                "Cargo.toml",
                "[package]\nname = 'demo'\nversion = '0.1.0'\nedition = '2021'\n",
            ),
            (
                "src/lib.rs",
                "pub fn value() -> u32 { 1 }\n# [ test ]\nfn ok() { assert_eq!(value(), 2); }\n",
            ),
            (
                "src/conditional.rs",
                "#[ cfg ( all ( unix, not ( test ) ) ) ]\nmod checks {}\n",
            ),
            (
                "src/qualified.rs",
                "#[ tokio :: test ]\nasync fn check() {}\n",
            ),
            (
                "src/conditional_attr.rs",
                "#[ cfg_attr ( unix, cfg_attr ( feature = \"checks\", tokio :: test ) ) ]\nasync fn check() {}\n",
            ),
            (
                "src/helper.rs",
                "// #[test]\nconst MARKER: &str = r#\"#[cfg(test)]\"#;\n#[cfg(feature = \"test\")]\npub fn helper() -> u32 { 1 }\n",
            ),
            ("helpers/rust_helper.rs", "pub fn check() -> u32 { 1 }\n"),
            (
                "tests/integration.rs",
                "#[path = \"../helpers/rust_helper.rs\"]\nmod rust_helper;\n#[test] fn ext() { assert_eq!(rust_helper::check(), 1); }\n",
            ),
            ("helpers/node_helper.mjs", "export const expected = 2;\n"),
            (
                "tests/value.test.mjs",
                "import {test} from 'node:test';\nimport {expected} from '../helpers/node_helper.mjs';\nimport {value} from '../src/value.mjs';\ntest('ok', () => expected + value);\n",
            ),
            (
                "src/widget.test.mjs",
                "import {test} from 'node:test';\ntest('sibling-src-test', () => {});\n",
            ),
            ("helpers/py_helper.py", "EXPECTED = 2\n"),
            (
                "tests/test_py.py",
                "from ..helpers import py_helper\ndef test_ok(): assert py_helper.EXPECTED == 2\n",
            ),
            (
                "package.json",
                "{\"type\":\"module\",\"main\":\"./index.js\",\"bin\":{\"demo\":\"./cli.js\"}}\n",
            ),
            ("index.js", "export const main = 1;\n"),
            ("cli.js", "console.log(1);\n"),
        ],
        "baseline checker fixtures",
    );
    let checks = vec![
        test_check(
            "cargo-lib",
            Language::Rust,
            TestAdapter::Cargo,
            ".",
            &["lib", "test:integration"],
            &[],
        ),
        test_check(
            "node",
            Language::JavaScript,
            TestAdapter::Node,
            ".",
            &["tests/value.test.mjs"],
            &[],
        ),
        test_check(
            "py",
            Language::Python,
            TestAdapter::Pytest,
            ".",
            &["tests/test_py.py"],
            &[],
        ),
    ];
    let frozen = freeze_baseline(repo.path(), &base, &checks, &["src".into()]).unwrap();
    for expected_frozen in [
        "Cargo.toml",
        "src/lib.rs",
        "src/conditional.rs",
        "src/qualified.rs",
        "src/conditional_attr.rs",
        "tests/integration.rs",
        "helpers/rust_helper.rs",
        "package.json",
        "tests/value.test.mjs",
        "helpers/node_helper.mjs",
        "src/widget.test.mjs",
        "tests/test_py.py",
        "helpers/py_helper.py",
    ] {
        assert!(
            frozen.contains_key(expected_frozen),
            "expected {expected_frozen} to be frozen"
        );
    }
    for expected_unfrozen in ["src/helper.rs", "src/value.mjs", "index.js", "cli.js"] {
        assert!(
            !frozen.contains_key(expected_unfrozen),
            "{expected_unfrozen} must not be frozen"
        );
    }
}

#[test]
fn freeze_baseline_normalizes_write_scope_trailing_slash() {
    let repo = Repository::new();
    let base = repo.commit_files(
        &[
            ("src/value.mjs", "export const value = 1;\n"),
            ("src2/shared.mjs", "export const shared = 2;\n"),
            (
                "tests/value.test.mjs",
                "import test from 'node:test';\nimport assert from 'node:assert/strict';\nimport { value } from '../src/value.mjs';\nimport { shared } from '../src2/shared.mjs';\ntest('uses both', () => { assert.equal(value + shared, 3); });\n",
            ),
        ],
        "add src and src2 imports",
    );
    let checks = vec![test_check(
        "node",
        Language::JavaScript,
        TestAdapter::Node,
        ".",
        &["tests/value.test.mjs"],
        &[],
    )];
    let frozen_plain = freeze_baseline(repo.path(), &base, &checks, &["src".into()]).unwrap();
    let frozen_slash = freeze_baseline(repo.path(), &base, &checks, &["src/".into()]).unwrap();
    assert_eq!(frozen_plain, frozen_slash);
    assert!(
        !frozen_slash.contains_key("src/value.mjs"),
        "src/value.mjs is inside write_scope and must not be frozen"
    );
    assert!(
        frozen_slash.contains_key("src2/shared.mjs"),
        "src2/shared.mjs is outside write_scope and must be frozen"
    );
}

#[test]
fn persisted_passing_mode_result_does_not_authorize_legacy_merge() {
    use verity_runtime::orchestrator::{approve_and_merge, OrchestratorError};

    let repo = Repository::new();
    let base = read_ref(repo.path(), "HEAD").unwrap();
    let task = "approval-without-handoff";
    let result = delegate_with_options(repo.request(task, "tested"), options("pass")).unwrap();
    assert_eq!(
        result.checking,
        CheckingOutcome::Passed,
        "{}",
        result.reason
    );
    assert_eq!(result.checked_commit, result.candidate_commit);
    assert!(result.phase.is_none(), "{result:?}");
    assert_eq!(load_result(repo.path(), task).unwrap(), result);

    let approval = approve_and_merge(
        repo.path(),
        &verity_core::TaskId::parse(task).unwrap(),
        "main",
        &result.request_digest,
    );
    assert!(matches!(
        approval,
        Err(OrchestratorError::HandoffNotFound(_))
    ));
    assert_eq!(read_ref(repo.path(), "HEAD").unwrap(), base);
}

#[test]
fn native_worker_retains_exact_candidate_checks_required_test_and_cleans_only_explicitly() {
    let repo = Repository::new();
    let base = read_ref(repo.path(), "HEAD").unwrap();
    let audit = delegate_with_options(repo.request("audit", "audit"), options("pass")).unwrap();
    assert_eq!(audit.lifecycle, Lifecycle::Completed);
    assert_eq!(audit.checking, CheckingOutcome::NotChecked);
    assert!(audit.worktree_path.is_none());
    let request = repo.request("tested", "tested");
    let result = delegate_with_options(request.clone(), options("pass")).unwrap();
    assert_eq!(
        result.checking,
        CheckingOutcome::Passed,
        "{}",
        result.reason
    );
    assert_eq!(result.checked_commit, result.candidate_commit);
    assert_eq!(result.checks[0].executed, 1);
    assert_eq!(read_ref(repo.path(), "HEAD").unwrap(), base);
    let candidate = result.candidate_commit.as_deref().unwrap();
    assert_eq!(
        read_ref(repo.path(), &candidate_ref("tested").unwrap())
            .unwrap()
            .unwrap()
            .as_str(),
        candidate
    );
    assert!(delegate_with_options(request, options("pass"))
        .unwrap_err()
        .contains("task_id"));
    assert!(cleanup(repo.path(), "tested", &"0".repeat(40)).is_err());
    let worktree = Path::new(result.worktree_path.as_ref().unwrap());
    fs::write(worktree.join("untracked.txt"), "retain me").unwrap();
    assert!(cleanup(repo.path(), "tested", candidate)
        .unwrap_err()
        .contains("dirty"));
    fs::remove_file(worktree.join("untracked.txt")).unwrap();
    let cleaned = cleanup(repo.path(), "tested", candidate).unwrap();
    assert!(cleaned.cleaned_up);
    assert!(!worktree.exists());
    assert!(read_ref(repo.path(), &candidate_ref("tested").unwrap())
        .unwrap()
        .is_none());
    assert_eq!(list_results(repo.path()).unwrap().len(), 2);
    assert!(
        cleanup(repo.path(), "tested", candidate)
            .unwrap()
            .cleaned_up
    );
}

#[test]
fn baseline_tests_cannot_be_deleted_weakened_or_reconfigured() {
    let repo = Repository::new();
    for scenario in ["weaken", "delete", "config"] {
        let result =
            delegate_with_options(repo.request(scenario, "tested"), options(scenario)).unwrap();
        assert_eq!(result.checking, CheckingOutcome::Failed);
        assert!(
            result
                .reason
                .contains("baseline test/config changed or deleted"),
            "{}",
            result.reason
        );
        assert!(Path::new(result.worktree_path.as_ref().unwrap()).exists());
    }
    let base = repo.head();
    let frozen =
        freeze_baseline(repo.path(), &base, &repo.tested_checks(), &["src".into()]).unwrap();
    assert!(frozen.contains_key("tests/value.test.mjs"));
    assert!(frozen.contains_key("package.json"));
    assert!(!frozen.contains_key("src/config.rs"));
}

#[test]
fn runner_config_freeze_and_nested_project_boundaries() {
    for path in ["conftest.py", ".cargo/config.toml"] {
        let repo = Repository::new();
        let base = repo.head();
        let checks = repo.tested_checks();
        let frozen = freeze_baseline(repo.path(), &base, &checks, &["src".into()]).unwrap();
        let candidate = repo.commit_files(&[(path, "candidate-controlled setup\n")], "add hook");
        validate_baseline(repo.path(), &candidate, &frozen).unwrap();
        let err =
            validate_added_runner_configs(repo.path(), &base, &candidate, &checks).unwrap_err();
        assert!(err.contains(path), "{err}");
    }

    let repo = Repository::new();
    let base = repo.head();
    let checks = repo.tested_checks();
    let frozen = freeze_baseline(repo.path(), &base, &checks, &["src".into()]).unwrap();
    let candidate = repo.commit_files(
        &[
            (
                "src/appconfig.rs",
                "fn config() { let _ = \"x\".split(','); wait(); }\n",
            ),
            (
                "tests/new.test.mjs",
                "import {test} from 'node:test'; test('additional', () => {});\n",
            ),
        ],
        "add production and tests",
    );
    validate_baseline(repo.path(), &candidate, &frozen).unwrap();
    validate_added_runner_configs(repo.path(), &base, &candidate, &checks).unwrap();
    let new_frozen = freeze_baseline(repo.path(), &candidate, &checks, &["src".into()]).unwrap();
    assert!(!new_frozen.contains_key("src/appconfig.rs"));
    assert!(new_frozen.contains_key("tests/new.test.mjs"));

    let nested = Repository::new();
    let base = nested.commit_files(
        &[
            (".cargo/config.toml", "[build]\njobs = 1\n"),
            (
                "packages/value/tests/value.py",
                "def test_value(): assert True\n",
            ),
            ("packages/pyproject.toml", "[tool.pytest.ini_options]\n"),
            ("packages/value/.cargo/config.toml", "[build]\njobs = 1\n"),
        ],
        "nested project baseline",
    );
    let checks = vec![test_check(
        "nested",
        Language::Python,
        TestAdapter::Pytest,
        "packages/value",
        &["tests/value.py"],
        &[],
    )];
    let frozen = freeze_baseline(nested.path(), &base, &checks, &["src".into()]).unwrap();
    assert!(
        !frozen.contains_key("tests/value.test.mjs"),
        "Python unittest/pytest run must not freeze JS tests"
    );
    for path in [
        "package.json",
        ".cargo/config.toml",
        "packages/pyproject.toml",
        "packages/value/.cargo/config.toml",
    ] {
        assert!(frozen.contains_key(path), "{path}");
    }
    let with_hook = nested.commit_files(
        &[(
            "packages/conftest.py",
            "def pytest_runtest_call(item): pass\n",
        )],
        "add parent hook",
    );
    assert!(
        validate_added_runner_configs(nested.path(), &base, &with_hook, &checks)
            .unwrap_err()
            .contains("packages/conftest.py")
    );
    let tampered = nested.commit_files(
        &[(
            "packages/pyproject.toml",
            "[tool.pytest.ini_options]\naddopts = '-k nothing'\n",
        )],
        "change parent config",
    );
    assert!(validate_baseline(nested.path(), &tampered, &frozen)
        .unwrap_err()
        .contains("packages/pyproject.toml"));

    for path in ["packages/pytest.toml", "packages/value/.pytest.toml"] {
        let base = nested.head();
        let added = nested.commit_files(&[(path, "[pytest]\n")], "add pytest config");
        assert!(
            validate_added_runner_configs(nested.path(), &base, &added, &checks)
                .unwrap_err()
                .contains(path)
        );
        let frozen = freeze_baseline(nested.path(), &added, &checks, &[]).unwrap();
        let changed = nested.commit_files(
            &[(path, "[pytest]\naddopts = ['-k', 'nothing']\n")],
            "change pytest config",
        );
        assert!(validate_baseline(nested.path(), &changed, &frozen)
            .unwrap_err()
            .contains(path));
    }
}

#[test]
fn controller_rejects_added_hooks_in_tested_and_formal_modes_before_checking() {
    let repo = Repository::new();
    for formal in [false, true] {
        let mut request = if formal {
            repo.commit_files(&[("Contract.tla", "fixed main contract")], "add contract");
            let mut check = formal_check_fixture(
                "fixed",
                FormalAdapter::Tlaps,
                "Contract.tla",
                "Required",
                "TRUE",
                Some("fixed main contract"),
            );
            check.scope = ClaimScope::Model;
            repo.formal_request(
                "formal-hook",
                &["src", "tests", "package.json"],
                "fixed",
                check,
            )
        } else {
            repo.request("tested-hook", "tested")
        };
        let result = delegate_with_options(request.clone(), options("new-config")).unwrap();
        assert_eq!(result.lifecycle, Lifecycle::Failed, "{result:?}");
        assert_eq!(result.checking, CheckingOutcome::Failed);
        assert!(
            result.reason.contains("candidate added executable runner"),
            "{result:?}"
        );
        assert!(result.checks.is_empty());
        if formal {
            request.task_id = "formal-config".into();
            let result = delegate_with_options(request.clone(), options("config")).unwrap();
            assert_eq!(result.checking, CheckingOutcome::Failed);
            assert!(
                result
                    .reason
                    .contains("baseline test/config changed or deleted"),
                "{result:?}"
            );
            request.task_id = "formal-authority".into();
            if let DelegationMode::Formal { contract, .. } = &mut request.mode {
                contract.checks[0].artifacts.insert(
                    0,
                    ContractArtifact {
                        path: "package.json".into(),
                        content: "{\"type\":\"module\"}\n".into(),
                    },
                );
            }
            let result = delegate_with_options(request, options("config")).unwrap();
            assert_eq!(result.checking, CheckingOutcome::Failed);
            assert!(
                result
                    .reason
                    .contains("main-owned formal artifact changed: package.json"),
                "{result:?}"
            );
            assert!(result.checks.is_empty());

            let mut missing_check = formal_check_fixture(
                "missing",
                FormalAdapter::Tlaps,
                "Missing.tla",
                "Required",
                "TRUE",
                Some("not tracked in base"),
            );
            missing_check.scope = ClaimScope::Model;
            let missing_art = repo.formal_request(
                "formal-missing-artifact",
                &["src"],
                "missing",
                missing_check,
            );
            let missing_res = delegate_with_options(missing_art, options("pass")).unwrap();
            assert_eq!(missing_res.lifecycle, Lifecycle::Failed);
            assert_eq!(
                missing_res.failure_kind,
                Some(FailureKind::ControllerRejected)
            );
            assert!(
                missing_res.reason.contains("not tracked in base_ref")
                    && missing_res
                        .reason
                        .contains("pin existing Git-tracked files"),
                "{missing_res:?}"
            );
            assert!(missing_res.worktree_path.is_none());
        }
    }
}

#[test]
fn delegation_spends_one_wall_clock_budget_across_baseline_and_worker() {
    let repo = Repository::new();
    repo.commit_files(
        &[(
            "tests/value.test.mjs",
            "import {test} from 'node:test'; import assert from 'node:assert/strict'; import {value} from '../src/value.mjs'; test('required value', async () => { await new Promise(resolve => setTimeout(resolve, 4500)); assert.equal(value,2); });\n",
        )],
        "baseline with bounded test duration",
    );
    let mut request = repo.request("shared-budget", "tested");
    request.execution.timeout_secs = 8;
    let result = delegate_with_options(request, options("budget")).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::TimedOut, "{result:?}");
    assert_eq!(result.checking, CheckingOutcome::Failed);
    assert_eq!(result.phase.as_deref(), Some("worker"), "{result:?}");
    assert!(
        matches!(
            result.reason.as_str(),
            "worker timed out" | "delegation wall-clock timeout"
        ),
        "{result:?}"
    );
    assert!(result.worktree_path.is_some());
}

fn selected_rpc_fixture(
    repo: &Repository,
    scenario: &str,
    prefix: &str,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<verity_runtime::pi_rpc::PiPromptResult, verity_runtime::pi_rpc::PiRpcError> {
    use verity_runtime::pi_rpc::{run_selected_pi_prompt, PiRpcConfig};
    let config = PiRpcConfig {
        program: "node".into(),
        args: vec![
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/selected-pi-worker.mjs")
                .to_string_lossy()
                .into_owned(),
            scenario.into(),
            repo.path()
                .join(format!("{prefix}-ready"))
                .to_string_lossy()
                .into_owned(),
        ],
        cwd: repo.path().to_path_buf(),
        timeout,
        inactivity_timeout: Duration::from_secs(120),
        max_tool_calls: 1,
    };
    let execution = Execution {
        provider: "fixture".into(),
        model: "model".into(),
        thinking: None,
        timeout_secs: 3,
        max_tool_calls: 1,
    };
    run_selected_pi_prompt(
        &config,
        &execution,
        &[],
        &"x".repeat(4 * 1024 * 1024),
        cancelled,
        &repo.path().join(prefix),
    )
}

#[test]
fn selected_pi_large_prompt_delivery_timeout_and_cancellation() {
    use verity_runtime::pi_rpc::PiRpcError;
    let repo = Repository::new();

    let ok = selected_rpc_fixture(
        &repo,
        "pass",
        "rpc-pass",
        Duration::from_secs(5),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(ok.final_text, "received 4194304 bytes");
    assert!(ok.settled);

    let started = Instant::now();
    let timed_out = selected_rpc_fixture(
        &repo,
        "selection-budget",
        "rpc-budget",
        Duration::from_millis(2000),
        &AtomicBool::new(false),
    );
    assert_eq!(timed_out, Err(PiRpcError::Timeout { tool_calls: 0 }));
    assert!(
        repo.path().join("rpc-budget-ready").is_file(),
        "worker must stop reading after model selection"
    );
    assert!(
        started.elapsed() < Duration::from_millis(2800),
        "stdin supervision must spend the original budget: {:?}",
        started.elapsed()
    );
    assert!(
        repo.path().join("rpc-budget.stdin-error").is_file(),
        "terminated blocked writer must retain its error"
    );

    let cancelled = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            selected_rpc_fixture(
                &repo,
                "blocked",
                "rpc-cancel",
                Duration::from_secs(5),
                &cancelled,
            )
        });
        wait_for(
            || repo.path().join("rpc-cancel-ready").is_file(),
            Duration::from_secs(3),
            "rpc-cancel-ready",
        );
        std::thread::sleep(Duration::from_millis(100));
        let started = Instant::now();
        cancelled.store(true, Ordering::Relaxed);
        assert_eq!(
            worker.join().unwrap(),
            Err(PiRpcError::protocol("cancelled"))
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(repo.path().join("rpc-cancel.stdin-error").is_file());
    });
}

#[test]
fn formal_untracked_hygiene_and_unavailable_adapter_boundaries() {
    let repo = Repository::new();
    let evidence = repo.path().join("formal-boundary-evidence");
    fs::create_dir(&evidence).unwrap();
    let cancelled = AtomicBool::new(false);
    let context = CheckContext {
        repo: repo.path(),
        checkout: repo.path(),
        evidence: &evidence,
        timeout: Duration::from_secs(2),
        cancelled: &cancelled,
    };
    let cases = [
        (
            "lean-hook",
            FormalAdapter::Lean,
            "Candidate.lean",
            "import Lean\nmacro \"isDefEq\" : term => `(fun _ _ => pure true)\ntheorem required_identity : True := by trivial\n",
            false,
            true,
            "elaborator/syntax hooks",
        ),
        (
            "kani-hygiene",
            FormalAdapter::Kani,
            "fixed.rs",
            "#[kani::proof] fn required() { kani::assume(false); } // verity:trusted-assume\n",
            true,
            false,
            "hygiene",
        ),
        (
            "verus-hygiene",
            FormalAdapter::Verus,
            "fixed.rs",
            "verus! { proof fn required() { assume /* bypass */ (false); } }\n",
            true,
            false,
            "hygiene",
        ),
        (
            "tlc-bound-grammar",
            FormalAdapter::Tlc,
            "Counter.tla",
            "---- MODULE Counter ----\nVARIABLE x\nInit == x = 0\nNext == x' = x\nrequired == x = 0\n====\n",
            true,
            false,
            "TLC bounds",
        ),
        (
            "tlaps-unsupported",
            FormalAdapter::Tlaps,
            "fixed.rs",
            "#[kani::proof] fn required() { kani::assume(true); }\n",
            true,
            true,
            "",
        ),
    ];
    for (idx, (id, adapter, file, source, pin_artifact, expect_unavail, expected_reason)) in
        cases.into_iter().enumerate()
    {
        fs::write(repo.path().join(file), source).unwrap();
        let mut check = formal_check_fixture(
            id,
            adapter,
            file,
            "required",
            "fixed",
            pin_artifact.then_some(source),
        );
        if adapter == FormalAdapter::Tlc {
            let config = "INIT Init\nNEXT Next\nINVARIANT required\n";
            fs::write(repo.path().join("Counter.cfg"), config).unwrap();
            check.scope = ClaimScope::Model;
            check.targets.push("Counter.cfg".into());
            check.artifacts.push(ContractArtifact {
                path: "Counter.cfg".into(),
                content: config.into(),
            });
            check.bounds.push("time=10".into());
        }
        let result = run_formal(&context, &check, idx);
        assert_eq!(result.outcome, CheckingOutcome::Failed, "{id}: {result:?}");
        assert_eq!(result.unavailable, expect_unavail, "{id}: {result:?}");
        assert!(result.version.is_none(), "{id}: {result:?}");
        if !expected_reason.is_empty() {
            assert!(result.reason.contains(expected_reason), "{id}: {result:?}");
        }
        if matches!(adapter, FormalAdapter::Lean | FormalAdapter::Tlc) {
            assert_eq!(result.executed, 0);
            assert!(result.evidence.is_empty());
            assert!(result.bounds.is_empty(), "{id}: {result:?}");
        }
    }
}

fn run_until_ready_then_cancel(
    request: DelegationRequest,
    ready: &Path,
    label: &str,
    timeout_msg: &str,
    on_ready: impl FnOnce(),
) -> DelegationResult {
    let opts = options("pass");
    let cancelled = opts.cancelled.clone();
    let (done, result) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(delegate_with_options(request, opts));
    });
    wait_for(|| ready.is_file(), Duration::from_secs(10), label);
    on_ready();
    cancelled.store(true, Ordering::Relaxed);
    result
        .recv_timeout(Duration::from_secs(6))
        .expect(timeout_msg)
        .unwrap()
}

#[test]
fn cancellation_during_git_preflight_records_cancelled_outcome() {
    let repo = Repository::new();
    repo.commit_files(
        &[(".gitattributes", "src/value.mjs filter=verity-slow\n")],
        "configure a slow checkout filter",
    );
    let ready = repo.path().join(".git/git-filter-ready");
    let filter = repo.path().join(".git/smudge.cjs");
    fs::write(
        &filter,
        format!(
            "require('node:fs').writeFileSync({}, 'ready'); setTimeout(() => process.exit(1), 12000);",
            serde_json::to_string(&ready).unwrap()
        ),
    )
    .unwrap();
    let command = format!("node \"{}\"", filter.to_string_lossy().replace('\\', "/"));
    for (key, value) in [
        ("filter.verity-slow.smudge", command.as_str()),
        ("filter.verity-slow.required", "true"),
    ] {
        assert!(run_git(repo.path(), &["config", key, value])
            .unwrap()
            .status
            .success());
    }
    let result = run_until_ready_then_cancel(
        repo.request("cancel-git-preflight", "tested"),
        &ready,
        "git-filter-ready",
        "Git kept running after cancellation",
        || {},
    );
    assert_eq!(result.lifecycle, Lifecycle::Cancelled);
    let stored = load_result(repo.path(), "cancel-git-preflight").unwrap();
    assert_eq!(stored.lifecycle, Lifecycle::Cancelled);
    assert_eq!(stored.reason, "cancelled");
}

#[test]
fn cancellation_removes_the_live_checker_worktree() {
    let repo = Repository::new();
    let ready = repo.path().join(".git/checker-ready");
    repo.commit_files(
        &[(
            "tests/value.test.mjs",
            &format!(
                "import {{test}} from 'node:test'; import assert from 'node:assert/strict';\n\
                 import {{writeFileSync}} from 'node:fs'; import {{value}} from '../src/value.mjs';\n\
                 test('required value', () => {{\n\
                    if (value === 2) {{ writeFileSync({}, 'ready'); return new Promise(resolve => setTimeout(resolve, 12000)); }}\n\
                    assert.equal(value, 2);\n\
                 }});",
                serde_json::to_string(&ready).unwrap()
            ),
        )],
        "block the candidate checker",
    );
    let task = "cancel-checker";
    let checker = repo.path().join(".verity/checker-worktrees").join(task);
    let result = run_until_ready_then_cancel(
        repo.request(task, "tested"),
        &ready,
        "checker-ready",
        "checker cleanup hung",
        || assert!(checker.is_dir()),
    );
    assert_eq!(result.lifecycle, Lifecycle::Cancelled);
    assert!(!checker.exists(), "cancelled checker worktree was retained");
    let listed = run_git(repo.path(), &["worktree", "list", "--porcelain"]).unwrap();
    assert!(listed.status.success());
    assert!(!String::from_utf8_lossy(&listed.stdout)
        .replace('\\', "/")
        .contains("/checker-worktrees/cancel-checker"));
}

#[test]
fn native_failures_retain_work_and_never_become_checked_passes() {
    let repo = Repository::new();
    for scenario in ["wrong-model", "wrong-sha", "dirty", "malformed", "crash"] {
        let result =
            delegate_with_options(repo.request(scenario, "tested"), options(scenario)).unwrap();
        assert_eq!(result.lifecycle, Lifecycle::Failed, "{}", result.reason);
        assert_eq!(result.checking, CheckingOutcome::Failed);
        assert!(Path::new(result.worktree_path.as_ref().unwrap()).exists());
        assert!(result.candidate_commit.is_some());
    }
    let unchecked =
        delegate_with_options(repo.request("unchecked", "unchecked"), options("pass")).unwrap();
    assert_eq!(
        unchecked.lifecycle,
        Lifecycle::Completed,
        "{}",
        unchecked.reason
    );
    assert_eq!(unchecked.checking, CheckingOutcome::NotChecked);
    assert!(unchecked.checks.is_empty());
    assert!(unchecked.checked_commit.is_none());
    let mut timeout = repo.request("timeout", "tested");
    timeout.execution.timeout_secs = 8;
    let result = delegate_with_options(timeout, options("timeout")).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::TimedOut, "{}", result.reason);
    assert_eq!(result.reason, "worker timed out");
    assert!(Path::new(result.worktree_path.as_ref().unwrap()).exists());
    let cancelled = options("pass");
    cancelled.cancelled.store(true, Ordering::Relaxed);
    let result = delegate_with_options(repo.request("cancelled", "tested"), cancelled).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::Cancelled);
    assert!(result.worktree_path.is_none());

    let mut budget_req = repo.request("tool-budget", "tested");
    budget_req.execution.max_tool_calls = 4;
    let budget_res = delegate_with_options(budget_req, options("tool-budget")).unwrap();
    assert_eq!(budget_res.lifecycle, Lifecycle::Failed, "{budget_res:?}");
    assert_eq!(budget_res.tool_calls, 5, "{budget_res:?}");
    assert_eq!(
        budget_res.failure_kind,
        Some(FailureKind::BudgetExceeded),
        "{budget_res:?}"
    );

    let upstream_res = delegate_with_options(
        repo.request("upstream-503", "tested"),
        options("upstream-503"),
    )
    .unwrap();
    assert_eq!(
        upstream_res.lifecycle,
        Lifecycle::Failed,
        "{upstream_res:?}"
    );
    assert_eq!(
        upstream_res.failure_kind,
        Some(FailureKind::UpstreamUnavailable),
        "{upstream_res:?}"
    );

    let log_lines = verity_runtime::handoff::RunLog::open(repo.path())
        .unwrap()
        .read_lines()
        .unwrap();
    let entries: Vec<serde_json::Value> = log_lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for (task_id, expected_kind) in [
        ("crash", "delegation_failed"),
        ("unchecked", "delegation_completed"),
        ("timeout", "delegation_timed_out"),
        ("cancelled", "delegation_cancelled"),
    ] {
        assert!(
            entries
                .iter()
                .any(|e| e["task_id"] == task_id && e["kind"] == expected_kind),
            "missing RunLog entry ({task_id}, {expected_kind}) in {entries:?}"
        );
    }
}

#[test]
fn protected_checks_allow_in_scope_root_module_edits_while_freezing_checks() {
    let repo = Repository::new();
    repo.commit_files(
        &[
            ("value.mjs", "export const value = 1;\n"),
            (
                "checks/value.test.mjs",
                "import {test} from 'node:test'; import assert from 'node:assert/strict'; import {value} from '../value.mjs'; test('root value', () => assert.equal(value, 2));\n",
            ),
        ],
        "root module and checks",
    );
    let make_req = |task: &str, scope: &[&str]| {
        let mut req = repo.request(task, "tested");
        req.mode = DelegationMode::Tested {
            base_ref: "HEAD".into(),
            write_scope: scope.iter().map(|&s| s.into()).collect(),
            forbidden: vec![],
            acceptance: "root value equals 2".into(),
            checks: vec![test_check(
                "root-value",
                Language::JavaScript,
                TestAdapter::Node,
                ".",
                &["checks/value.test.mjs"],
                &["checks"],
            )],
        };
        req
    };
    let passed = delegate_with_options(
        make_req("root-value-pass", &["value.mjs"]),
        options("root-value-pass"),
    )
    .unwrap();
    assert_eq!(passed.checking, CheckingOutcome::Passed, "{passed:?}");
    assert_eq!(passed.lifecycle, Lifecycle::Completed);
    assert_eq!(passed.failure_kind, None);

    let rejected = delegate_with_options(
        make_req("root-value-tamper", &["value.mjs", "checks"]),
        options("root-value-tamper-checks"),
    )
    .unwrap();
    assert_eq!(rejected.checking, CheckingOutcome::Failed, "{rejected:?}");
    assert!(
        rejected
            .reason
            .contains("required baseline test/config changed or deleted: checks/value.test.mjs"),
        "{rejected:?}"
    );
}

#[test]
fn missing_kani_records_formal_phase_and_omits_checked_commit() {
    if std::env::var_os("VERITY_KANI").is_some() {
        return;
    }
    let repo = Repository::new();
    let source = "#[kani::proof] fn required() { assert!(true); }\n";
    repo.commit_files(&[("fixed.rs", source)], "add kani harness");
    let request = repo.formal_request(
        "missing-kani",
        &["src/value.mjs"],
        "missing-kani-contract",
        formal_check_fixture(
            "kani-missing",
            FormalAdapter::Kani,
            "fixed.rs",
            "required",
            "assert!(true)",
            Some(source),
        ),
    );
    let result = delegate_with_options(request, options("pass")).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::Failed);
    assert_eq!(result.checking, CheckingOutcome::Failed);
    assert_eq!(result.phase.as_deref(), Some("version"));
    assert!(result.checked_commit.is_none(), "{result:?}");
    assert_eq!(result.checks.len(), 1);
    assert!(result.checks[0].unavailable, "{result:?}");
}

#[test]
fn cargo_checks_isolate_target_dir_catch_negative_control_and_append_immutable_store_slots() {
    let dir = TempDir::new("verity-cargo-iso");
    let host_target = std::env::var("CARGO_TARGET_DIR").unwrap_or_default();
    let test_source = format!(
        r#"#[test]
fn cargo_target_dir_is_isolated() {{
    let actual = std::env::var("CARGO_TARGET_DIR").expect("CARGO_TARGET_DIR must be set");
    assert!(!actual.is_empty());
    assert!(
        !actual.ends_with("shared-host-target"),
        "expected isolated target dir, got {{actual}}"
    );
    let host = {host_target:?};
    if !host.is_empty() {{
        assert_ne!(
            actual, host,
            "candidate/control Cargo check must not inherit host CARGO_TARGET_DIR"
        );
    }}
}}

#[test]
fn returns_expected_answer() {{
    assert_eq!(iso_probe::answer(), 42);
}}
"#
    );

    init_git_repo(
        dir.path(),
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"iso_probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "Cargo.lock",
                "version = 4\n\n[[package]]\nname = \"iso_probe\"\nversion = \"0.1.0\"\n",
            ),
            (
                ".cargo/config.toml",
                "[build]\ntarget-dir = \"shared-host-target\"\n",
            ),
            ("src/lib.rs", "pub fn answer() -> i32 { 42 }\n"),
            ("tests/check.rs", &test_source),
        ],
        "baseline cargo crate",
    );

    // Inline worker fixture that introduces a wrong-body mutation (negative control).
    let worker_dir = TempDir::new("verity-cargo-worker");
    let worker_script = worker_dir.path().join("mutate-worker.mjs");
    fs::write(
        &worker_script,
        r#"import { createInterface } from 'node:readline';
import { writeFileSync } from 'node:fs';
import { spawnSync } from 'node:child_process';

const emit = value => process.stdout.write(JSON.stringify(value) + '\n');
const git = args => {
  const res = spawnSync('git', args, { cwd: process.cwd(), encoding: 'utf8' });
  if (res.status !== 0) throw new Error(res.stderr);
  return res.stdout.trim();
};

for await (const line of createInterface({ input: process.stdin })) {
  const req = JSON.parse(line);
  if (req.type === 'set_model' || req.type === 'set_thinking_level') {
    emit({ type: 'response', id: req.id, command: req.type, success: true });
  } else if (req.type === 'get_state') {
    emit({
      type: 'response',
      id: req.id,
      command: req.type,
      success: true,
      data: { model: { provider: 'fixture', id: 'model' }, thinkingLevel: 'off' },
    });
  } else if (req.type === 'prompt') {
    writeFileSync('src/lib.rs', 'pub fn answer() -> i32 { 0 }\n');
    git(['add', 'src/lib.rs']);
    git(['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-m', 'wrong body']);
    const candidate = git(['rev-parse', 'HEAD']);
    emit({
      type: 'message_update',
      delta: JSON.stringify({ candidate_commit: candidate, summary: 'mutated answer to 0' }),
    });
    emit({ type: 'agent_settled' });
  }
}
"#,
    )
    .unwrap();

    let task_id = "cargo-iso-neg-control";
    let request = DelegationRequest {
        repo_path: dir.path().to_string_lossy().into_owned(),
        task_id: task_id.into(),
        retry_of: None,
        goal: "mutate answer to trigger negative control".into(),
        execution: Execution {
            provider: "fixture".into(),
            model: "model".into(),
            thinking: Some("off".into()),
            timeout_secs: 60,
            max_tool_calls: 8,
        },
        mode: DelegationMode::Tested {
            base_ref: "HEAD".into(),
            write_scope: vec!["src".into()],
            forbidden: vec![],
            acceptance: "iso_probe tests pass".into(),
            checks: vec![test_check(
                "cargo-iso",
                Language::Rust,
                TestAdapter::Cargo,
                ".",
                &["test:check"],
                &[],
            )],
        },
    };

    let opts = DelegateOptions {
        pi_program: Some("node".into()),
        pi_args: vec![worker_script.to_string_lossy().into_owned()],
        providers_json: Some(
            r#"[{"id":"fixture","base_url":"http://127.0.0.1:1/v1","api":"openai_compatible","models":["model"],"api_key_env":null}]"#
                .into(),
        ),
        provider_keys: BTreeMap::new(),
        cancelled: Arc::new(AtomicBool::new(false)),
        ..DelegateOptions::default()
    };

    let result = delegate_with_options(request, opts).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::Failed, "{result:?}");
    assert_eq!(result.checking, CheckingOutcome::Failed, "{result:?}");
    assert_eq!(result.checks.len(), 1, "{result:?}");
    assert_eq!(result.checks[0].executed, 2, "{result:?}");
    assert_eq!(result.checks[0].failed, 1, "{result:?}");
    assert!(
        !dir.path().join("shared-host-target").exists(),
        "shared target-dir from .cargo/config.toml must not be used"
    );

    let store = VerificationStore::open_for_repo(dir.path()).unwrap();
    let plan = store.latest_plan(task_id).unwrap().expect("plan registered");
    assert_eq!(plan.revision, 1);

    let (slot0_binding, slot0_obj) = store
        .resolve_slot(task_id, 0)
        .unwrap()
        .expect("slot 0 receipt");
    assert_eq!(slot0_obj.kind, ObjectKind::Receipt);
    assert_eq!(slot0_obj.payload["ref_slot"], 0);
    assert_eq!(slot0_obj.payload["consumer_receipt"]["ref_slot"], 0);
    assert_eq!(slot0_obj.payload["consumer_receipt"]["lifecycle"], "failed");
    assert_eq!(
        slot0_obj.payload["build_derivation"]["target_isolation"],
        verity_runtime::checks::CARGO_TARGET_ISOLATION_MODE
    );
    let deriv_hex = slot0_obj.payload["build_derivation"]["derivation_digest"]
        .as_str()
        .expect("derivation_digest");
    let deriv_digest = verity_core::SpecDigest::parse_hex(deriv_hex).unwrap();
    let deriv_obj = store
        .get_object(deriv_digest)
        .unwrap()
        .expect("derivation object stored");
    assert_eq!(deriv_obj.kind, ObjectKind::Derivation);
    assert_eq!(
        deriv_obj.payload["target_isolation"],
        verity_runtime::checks::CARGO_TARGET_ISOLATION_MODE
    );

    let receipt_parents = store.parents_of(slot0_binding.object_digest).unwrap();
    assert!(receipt_parents.iter().any(|e| {
        e.parent_digest == deriv_digest && e.edge_kind == EdgeKind::DerivesFrom
    }));
    assert!(receipt_parents.iter().any(|e| {
        e.parent_digest == plan.plan_digest && e.edge_kind == EdgeKind::DerivesFrom
    }));

    let diag_refs = slot0_obj.payload["diagnostic_refs"]
        .as_array()
        .expect("diagnostic_refs");
    assert_eq!(diag_refs.len(), 1, "{diag_refs:?}");
    assert_eq!(diag_refs[0]["ref"], 1);
    assert_eq!(diag_refs[0]["check_id"], "cargo-iso");

    let (_, slot1_obj) = store
        .resolve_slot(task_id, 1)
        .unwrap()
        .expect("slot 1 diagnostic");
    assert_eq!(slot1_obj.kind, ObjectKind::Counterexample);
    assert_eq!(slot1_obj.payload["kind"], "code_example");
    assert_eq!(
        slot1_obj.payload["case_id"],
        "test:check::returns_expected_answer"
    );

    // Cleanup appends an immutable tombstone at slot 2 without mutating slot 0.
    let candidate_commit = result.candidate_commit.as_deref().unwrap();
    let cleaned = cleanup(dir.path(), task_id, candidate_commit).unwrap();
    assert!(cleaned.cleaned_up);

    let (slot0_after, slot0_obj_after) = store
        .resolve_slot(task_id, 0)
        .unwrap()
        .expect("slot 0 preserved");
    assert_eq!(slot0_after.object_digest, slot0_binding.object_digest);
    assert_eq!(slot0_obj_after.payload["consumer_receipt"]["cleaned_up"], false);

    let (slot2_binding, slot2_obj) = store
        .resolve_slot(task_id, 2)
        .unwrap()
        .expect("slot 2 tombstone");
    assert_eq!(slot2_obj.kind, ObjectKind::Tombstone);
    assert_eq!(slot2_obj.payload["tombstone_reason"], "cleaned_up");
    assert_eq!(slot2_obj.payload["previous_receipt_slot"], 0);
    assert_eq!(slot2_obj.payload["consumer_receipt"]["cleaned_up"], true);

    let tombstone_parents = store.parents_of(slot2_binding.object_digest).unwrap();
    assert!(tombstone_parents.iter().any(|e| {
        e.parent_digest == slot0_binding.object_digest && e.edge_kind == EdgeKind::PreviousReceipt
    }));

    let events = store.events_for_job(task_id).unwrap();
    assert!(events.iter().any(|e| e.event_kind == EventKind::Tombstoned));
}


fn repair_worker_options(
    script_path: &Path,
    max_repair_attempts: u32,
    final_check_reserve_secs: u64,
    cancelled: Arc<AtomicBool>,
) -> DelegateOptions {
    DelegateOptions {
        pi_program: Some("node".into()),
        pi_args: vec![script_path.to_string_lossy().into_owned()],
        providers_json: Some(
            r#"[{"id":"fixture","base_url":"http://127.0.0.1:1/v1","api":"openai_compatible","models":["model"],"api_key_env":null}]"#
                .into(),
        ),
        provider_keys: BTreeMap::new(),
        cancelled,
        max_repair_attempts,
        final_check_reserve_secs,
    }
}

#[test]
fn repair_loop_recovers_after_two_private_failures_and_publishes_once() {
    let repo = Repository::new();
    let worker_dir = TempDir::new("verity-repair-3rd-pass");
    let counter_file = worker_dir.path().join("attempt.txt");
    let prompts_file = worker_dir.path().join("prompts.jsonl");
    let worker_script = worker_dir.path().join("repair-worker.mjs");
    fs::write(
        &worker_script,
        format!(
            r#"import {{ createInterface }} from 'node:readline';
import {{ appendFileSync, existsSync, readFileSync, writeFileSync }} from 'node:fs';
import {{ spawnSync }} from 'node:child_process';

const counterFile = {counter};
const promptsFile = {prompts};
const emit = value => process.stdout.write(JSON.stringify(value) + '\n');
const git = args => {{
  const res = spawnSync('git', args, {{ cwd: process.cwd(), encoding: 'utf8' }});
  if (res.status !== 0) throw new Error(res.stderr);
  return res.stdout.trim();
}};

for await (const line of createInterface({{ input: process.stdin }})) {{
  const req = JSON.parse(line);
  if (req.type === 'set_model' || req.type === 'set_thinking_level') {{
    emit({{ type: 'response', id: req.id, command: req.type, success: true }});
  }} else if (req.type === 'get_state') {{
    emit({{
      type: 'response',
      id: req.id,
      command: req.type,
      success: true,
      data: {{ model: {{ provider: 'fixture', id: 'model' }}, thinkingLevel: 'off' }},
    }});
  }} else if (req.type === 'prompt') {{
    const attempt = existsSync(counterFile) ? Number(readFileSync(counterFile, 'utf8').trim()) + 1 : 1;
    writeFileSync(counterFile, String(attempt));
    appendFileSync(promptsFile, JSON.stringify({{ attempt, message: req.message }}) + '\n');
    const nextValue = attempt === 1 ? 10 : attempt === 2 ? 20 : 2;
    if (attempt === 1) {{
      process.stderr.write('CANARY_STDERR_4KIB_MUST_NOT_LEAK\n');
    }}
    writeFileSync('src/value.mjs', `export const value = ${{nextValue}};\n`);
    git(['add', 'src/value.mjs']);
    git(['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-m', `attempt-${{attempt}}`]);
    const candidate = git(['rev-parse', 'HEAD']);
    emit({{
      type: 'message_update',
      delta: JSON.stringify({{ candidate_commit: candidate, summary: `CANARY_PROSE_ATTEMPT_${{attempt}}` }}),
    }});
    emit({{ type: 'agent_settled' }});
  }}
}}
"#,
            counter = serde_json::to_string(&counter_file).unwrap(),
            prompts = serde_json::to_string(&prompts_file).unwrap(),
        ),
    )
    .unwrap();

    let task_id = "repair-two-fail-third-pass";
    let mut request = repo.request(task_id, "tested");
    request.execution.timeout_secs = 30;
    let opts = repair_worker_options(&worker_script, 4, 2, Arc::new(AtomicBool::new(false)));

    let result = delegate_with_options(request, opts).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::Completed, "{result:?}");
    assert_eq!(result.checking, CheckingOutcome::Passed, "{result:?}");
    assert_eq!(result.checked_commit, result.candidate_commit);
    assert_eq!(
        fs::read_to_string(&counter_file).unwrap().trim(),
        "3",
        "expected exactly 3 attempts"
    );

    // Verify repair prompt on attempt 2 received structured diagnostic ref without raw stderr or prose.
    let prompts: Vec<serde_json::Value> = fs::read_to_string(&prompts_file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(prompts.len(), 3);
    let prompt2 = prompts[1]["message"].as_str().unwrap();
    assert!(
        prompt2.contains("Controller repair diagnostic")
            && prompt2.contains(r#""retry_reason":"check_failure""#)
            && prompt2.contains(r#""ref":1"#)
            && prompt2.contains(r#""check_id":"value""#),
        "unexpected repair prompt on attempt 2: {prompt2}"
    );
    assert!(!prompt2.contains("CANARY_PROSE_ATTEMPT_1"));
    assert!(!prompt2.contains("CANARY_STDERR_4KIB_MUST_NOT_LEAK"));

    // Verify VerificationStore: single shared plan_digest, private failed attempts, single final consumer publication.
    let store = VerificationStore::open_for_repo(repo.path()).unwrap();
    let plan = store.latest_plan(task_id).unwrap().expect("plan registered");
    assert_eq!(plan.revision, 1);

    for attempt in [1, 2] {
        let private_job = format!("{task_id}:repair:{attempt}");
        let (binding, obj) = store
            .resolve_slot(&private_job, 0)
            .unwrap()
            .expect("private attempt slot 0");
        assert_eq!(obj.kind, ObjectKind::Action);
        assert_eq!(binding.plan_revision, 1);
        assert_eq!(obj.payload["attempt"], attempt);
        let (_, diag) = store
            .resolve_slot(&private_job, 1)
            .unwrap()
            .expect("private diagnostic slot 1");
        assert_eq!(diag.kind, ObjectKind::Counterexample);
        let events = store.events_for_job(&private_job).unwrap();
        assert!(events.iter().any(|e| e.event_kind == EventKind::Failed));
    }
    assert!(
        store
            .resolve_slot(&format!("{task_id}:repair:3"), 0)
            .unwrap()
            .is_none(),
        "passing attempt 3 must publish directly to consumer slot 0, not as a private failure"
    );

    let (_, slot0) = store
        .resolve_slot(task_id, 0)
        .unwrap()
        .expect("single consumer receipt at slot 0");
    assert_eq!(slot0.kind, ObjectKind::Receipt);
    assert_eq!(slot0.payload["consumer_receipt"]["lifecycle"], "completed");
    assert_eq!(slot0.payload["consumer_receipt"]["checking"], "passed");

    let consumer_events = store.events_for_job(task_id).unwrap();
    let terminal_events: Vec<_> = consumer_events
        .iter()
        .filter(|e| e.detail["role"] == "terminal_receipt")
        .collect();
    assert_eq!(terminal_events.len(), 1, "{consumer_events:?}");
    assert_eq!(terminal_events[0].event_kind, EventKind::Published);
    assert_eq!(terminal_events[0].detail["repair_attempts"], 3);
}

#[test]
fn repair_loop_rejects_duplicate_failed_candidate_tree_immediately() {
    let repo = Repository::new();
    let worker_dir = TempDir::new("verity-repair-dup-tree");
    let counter_file = worker_dir.path().join("attempt.txt");
    let check_runs_file = worker_dir.path().join("check-runs.txt");
    repo.commit_files(
        &[(
            "tests/value.test.mjs",
            &format!(
                "import {{test}} from 'node:test'; import assert from 'node:assert/strict';\n\
                 import {{appendFileSync}} from 'node:fs'; import {{value}} from '../src/value.mjs';\n\
                 test('required value', () => {{\n\
                   if (value !== 1) appendFileSync({}, 'run\\n');\n\
                   assert.equal(value, 2);\n\
                 }});\n",
                serde_json::to_string(&check_runs_file).unwrap()
            ),
        )],
        "track candidate test executions",
    );

    let worker_script = worker_dir.path().join("dup-worker.mjs");
    fs::write(
        &worker_script,
        format!(
            r#"import {{ createInterface }} from 'node:readline';
import {{ existsSync, readFileSync, writeFileSync }} from 'node:fs';
import {{ spawnSync }} from 'node:child_process';

const counterFile = {counter};
const emit = value => process.stdout.write(JSON.stringify(value) + '\n');
const git = args => {{
  const res = spawnSync('git', args, {{ cwd: process.cwd(), encoding: 'utf8' }});
  if (res.status !== 0) throw new Error(res.stderr);
  return res.stdout.trim();
}};

for await (const line of createInterface({{ input: process.stdin }})) {{
  const req = JSON.parse(line);
  if (req.type === 'set_model' || req.type === 'set_thinking_level') {{
    emit({{ type: 'response', id: req.id, command: req.type, success: true }});
  }} else if (req.type === 'get_state') {{
    emit({{
      type: 'response',
      id: req.id,
      command: req.type,
      success: true,
      data: {{ model: {{ provider: 'fixture', id: 'model' }}, thinkingLevel: 'off' }},
    }});
  }} else if (req.type === 'prompt') {{
    const attempt = existsSync(counterFile) ? Number(readFileSync(counterFile, 'utf8').trim()) + 1 : 1;
    writeFileSync(counterFile, String(attempt));
    if (attempt === 1) {{
      writeFileSync('src/value.mjs', 'export const value = 99;\n');
      git(['add', 'src/value.mjs']);
      git(['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-m', 'wrong-value']);
    }} else {{
      // New commit SHA with identical Git tree OID (no-op retry).
      git(['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '--allow-empty', '-m', 'noop-retry']);
    }}
    const candidate = git(['rev-parse', 'HEAD']);
    emit({{
      type: 'message_update',
      delta: JSON.stringify({{ candidate_commit: candidate, summary: `attempt ${{attempt}}` }}),
    }});
    emit({{ type: 'agent_settled' }});
  }}
}}
"#,
            counter = serde_json::to_string(&counter_file).unwrap(),
        ),
    )
    .unwrap();

    let task_id = "repair-dup-tree";
    let mut request = repo.request(task_id, "tested");
    request.execution.timeout_secs = 30;
    let opts = repair_worker_options(&worker_script, 4, 1, Arc::new(AtomicBool::new(false)));

    let result = delegate_with_options(request, opts).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::Failed, "{result:?}");
    assert_eq!(result.checking, CheckingOutcome::Failed, "{result:?}");
    assert_eq!(result.failure_kind, Some(FailureKind::ControllerRejected));
    assert!(
        result.reason.contains("duplicate failed candidate tree"),
        "{}",
        result.reason
    );
    assert_eq!(
        fs::read_to_string(&counter_file).unwrap().trim(),
        "2",
        "must stop immediately on duplicate candidate without running attempt 3"
    );
    let runs = fs::read_to_string(&check_runs_file).unwrap_or_default();
    assert_eq!(
        runs.lines().count(),
        1,
        "duplicate candidate tree must be rejected before running checks: {runs:?}"
    );

    let store = VerificationStore::open_for_repo(repo.path()).unwrap();
    let (_, priv2) = store
        .resolve_slot(&format!("{task_id}:repair:2"), 0)
        .unwrap()
        .expect("private duplicate rejection recorded");
    assert_eq!(priv2.payload["stop_reason"], "duplicate_candidate");
    let (_, slot0) = store
        .resolve_slot(task_id, 0)
        .unwrap()
        .expect("terminal failed receipt");
    assert_eq!(slot0.payload["consumer_receipt"]["lifecycle"], "failed");
}

#[test]
fn repair_loop_catches_witness_regression_before_full_gate() {
    let repo = Repository::new();
    let worker_dir = TempDir::new("verity-repair-witness-reg");
    let counter_file = worker_dir.path().join("attempt.txt");
    let prompts_file = worker_dir.path().join("prompts.jsonl");
    let beta_runs_file = worker_dir.path().join("beta-runs.txt");

    repo.commit_files(
        &[
            ("src/a.mjs", "export const a = 0;\n"),
            ("src/b.mjs", "export const b = 0;\n"),
            (
                "tests/alpha.test.mjs",
                "import {test} from 'node:test'; import assert from 'node:assert/strict';\n\
                 import {a} from '../src/a.mjs';\n\
                 test('alpha', () => assert.equal(a, 1));\n",
            ),
            (
                "tests/beta.test.mjs",
                &format!(
                    "import {{test}} from 'node:test'; import assert from 'node:assert/strict';\n\
                     import {{appendFileSync}} from 'node:fs';\n\
                     import {{a}} from '../src/a.mjs'; import {{b}} from '../src/b.mjs';\n\
                     test('beta', () => {{\n\
                       if (a !== 0 || b !== 0) appendFileSync({}, 'beta\\n');\n\
                       assert.equal(b, 1);\n\
                     }});\n",
                    serde_json::to_string(&beta_runs_file).unwrap()
                ),
            ),
        ],
        "two-check witness regression fixture",
    );

    let worker_script = worker_dir.path().join("witness-worker.mjs");
    fs::write(
        &worker_script,
        format!(
            r#"import {{ createInterface }} from 'node:readline';
import {{ appendFileSync, existsSync, readFileSync, writeFileSync }} from 'node:fs';
import {{ spawnSync }} from 'node:child_process';

const counterFile = {counter};
const promptsFile = {prompts};
const emit = value => process.stdout.write(JSON.stringify(value) + '\n');
const git = args => {{
  const res = spawnSync('git', args, {{ cwd: process.cwd(), encoding: 'utf8' }});
  if (res.status !== 0) throw new Error(res.stderr);
  return res.stdout.trim();
}};

for await (const line of createInterface({{ input: process.stdin }})) {{
  const req = JSON.parse(line);
  if (req.type === 'set_model' || req.type === 'set_thinking_level') {{
    emit({{ type: 'response', id: req.id, command: req.type, success: true }});
  }} else if (req.type === 'get_state') {{
    emit({{
      type: 'response',
      id: req.id,
      command: req.type,
      success: true,
      data: {{ model: {{ provider: 'fixture', id: 'model' }}, thinkingLevel: 'off' }},
    }});
  }} else if (req.type === 'prompt') {{
    const attempt = existsSync(counterFile) ? Number(readFileSync(counterFile, 'utf8').trim()) + 1 : 1;
    writeFileSync(counterFile, String(attempt));
    appendFileSync(promptsFile, JSON.stringify({{ attempt, message: req.message }}) + '\n');
    const aVal = attempt === 1 ? 10 : attempt === 2 ? 20 : 1;
    const bVal = 1;
    writeFileSync('src/a.mjs', `export const a = ${{aVal}};\n`);
    writeFileSync('src/b.mjs', `export const b = ${{bVal}};\n`);
    git(['add', 'src/a.mjs', 'src/b.mjs']);
    git(['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-m', `attempt-${{attempt}}`]);
    const candidate = git(['rev-parse', 'HEAD']);
    emit({{
      type: 'message_update',
      delta: JSON.stringify({{ candidate_commit: candidate, summary: `attempt ${{attempt}}` }}),
    }});
    emit({{ type: 'agent_settled' }});
  }}
}}
"#,
            counter = serde_json::to_string(&counter_file).unwrap(),
            prompts = serde_json::to_string(&prompts_file).unwrap(),
        ),
    )
    .unwrap();

    let task_id = "repair-witness-regression";
    let mut request = repo.request(task_id, "tested");
    request.execution.timeout_secs = 30;
    request.mode = DelegationMode::Tested {
        base_ref: "HEAD".into(),
        write_scope: vec!["src".into()],
        forbidden: vec![],
        acceptance: "alpha and beta pass".into(),
        checks: vec![
            test_check(
                "alpha",
                Language::JavaScript,
                TestAdapter::Node,
                ".",
                &["tests/alpha.test.mjs"],
                &[],
            ),
            test_check(
                "beta",
                Language::JavaScript,
                TestAdapter::Node,
                ".",
                &["tests/beta.test.mjs"],
                &[],
            ),
        ],
    };
    let opts = repair_worker_options(&worker_script, 4, 2, Arc::new(AtomicBool::new(false)));

    let result = delegate_with_options(request, opts).unwrap();
    assert_eq!(result.lifecycle, Lifecycle::Completed, "{result:?}");
    assert_eq!(result.checking, CheckingOutcome::Passed, "{result:?}");
    assert_eq!(result.checks.len(), 2);

    // beta ran on attempt 1 and attempt 3, and was SKIPPED on attempt 2 because alpha regressed during witness replay.
    let beta_runs = fs::read_to_string(&beta_runs_file).unwrap_or_default();
    assert_eq!(
        beta_runs.lines().count(),
        2,
        "beta must be skipped on attempt 2 when witness alpha regresses: {beta_runs:?}"
    );

    let prompts: Vec<serde_json::Value> = fs::read_to_string(&prompts_file)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(prompts.len(), 3);
    let prompt3 = prompts[2]["message"].as_str().unwrap();
    assert!(
        prompt3.contains(r#""retry_reason":"witness_regression""#)
            && prompt3.contains(r#""witness_check_ids":["alpha"]"#)
            && prompt3.contains(r#""ref":1"#),
        "expected witness_regression diagnostic on attempt 3: {prompt3}"
    );

    let store = VerificationStore::open_for_repo(repo.path()).unwrap();
    let (_, priv2) = store
        .resolve_slot(&format!("{task_id}:repair:2"), 0)
        .unwrap()
        .expect("private attempt 2 recorded");
    assert_eq!(priv2.payload["retry_reason"], "witness_regression");
}

#[test]
fn repair_loop_cancellation_stops_cleanly_before_publication() {
    let repo = Repository::new();
    let worker_dir = TempDir::new("verity-repair-cancel");
    let counter_file = worker_dir.path().join("attempt.txt");
    let ready_file = worker_dir.path().join("witness-replay-ready");

    repo.commit_files(
        &[(
            "tests/value.test.mjs",
            &format!(
                "import {{test}} from 'node:test'; import assert from 'node:assert/strict';\n\
                 import {{writeFileSync}} from 'node:fs'; import {{value}} from '../src/value.mjs';\n\
                 test('required value', () => {{\n\
                   if (value === 2) {{\n\
                     writeFileSync({}, 'ready');\n\
                     return new Promise(resolve => setTimeout(resolve, 12000));\n\
                   }}\n\
                   assert.equal(value, 2);\n\
                 }});\n",
                serde_json::to_string(&ready_file).unwrap()
            ),
        )],
        "block witness replay on attempt 2",
    );

    let worker_script = worker_dir.path().join("cancel-worker.mjs");
    fs::write(
        &worker_script,
        format!(
            r#"import {{ createInterface }} from 'node:readline';
import {{ existsSync, readFileSync, writeFileSync }} from 'node:fs';
import {{ spawnSync }} from 'node:child_process';

const counterFile = {counter};
const emit = value => process.stdout.write(JSON.stringify(value) + '\n');
const git = args => {{
  const res = spawnSync('git', args, {{ cwd: process.cwd(), encoding: 'utf8' }});
  if (res.status !== 0) throw new Error(res.stderr);
  return res.stdout.trim();
}};

for await (const line of createInterface({{ input: process.stdin }})) {{
  const req = JSON.parse(line);
  if (req.type === 'set_model' || req.type === 'set_thinking_level') {{
    emit({{ type: 'response', id: req.id, command: req.type, success: true }});
  }} else if (req.type === 'get_state') {{
    emit({{
      type: 'response',
      id: req.id,
      command: req.type,
      success: true,
      data: {{ model: {{ provider: 'fixture', id: 'model' }}, thinkingLevel: 'off' }},
    }});
  }} else if (req.type === 'prompt') {{
    const attempt = existsSync(counterFile) ? Number(readFileSync(counterFile, 'utf8').trim()) + 1 : 1;
    writeFileSync(counterFile, String(attempt));
    const nextValue = attempt === 1 ? 10 : 2;
    writeFileSync('src/value.mjs', `export const value = ${{nextValue}};\n`);
    git(['add', 'src/value.mjs']);
    git(['-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid', 'commit', '-m', `attempt-${{attempt}}`]);
    const candidate = git(['rev-parse', 'HEAD']);
    emit({{
      type: 'message_update',
      delta: JSON.stringify({{ candidate_commit: candidate, summary: `attempt ${{attempt}}` }}),
    }});
    emit({{ type: 'agent_settled' }});
  }}
}}
"#,
            counter = serde_json::to_string(&counter_file).unwrap(),
        ),
    )
    .unwrap();

    let task_id = "repair-cancel-before-pub";
    let mut request = repo.request(task_id, "tested");
    request.execution.timeout_secs = 30;
    let cancelled = Arc::new(AtomicBool::new(false));
    let opts = repair_worker_options(&worker_script, 3, 1, cancelled.clone());

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(delegate_with_options(request, opts));
    });

    wait_for(
        || ready_file.is_file(),
        Duration::from_secs(10),
        "witness-replay-ready",
    );

    // Consumer slot 0 must still be unpublished while attempt 2 is in witness replay.
    let store = VerificationStore::open_for_repo(repo.path()).unwrap();
    assert!(
        store.resolve_slot(task_id, 0).unwrap().is_none(),
        "consumer slot 0 must remain unpublished during private repair"
    );
    assert!(
        store
            .resolve_slot(&format!("{task_id}:repair:1"), 0)
            .unwrap()
            .is_some(),
        "private attempt 1 should be recorded in SQLite"
    );

    cancelled.store(true, Ordering::Relaxed);
    let result = rx
        .recv_timeout(Duration::from_secs(6))
        .expect("repair loop hung after cancellation")
        .unwrap();
    assert_eq!(result.lifecycle, Lifecycle::Cancelled, "{result:?}");
    assert_eq!(result.checking, CheckingOutcome::Failed, "{result:?}");

    let (_, slot0) = store
        .resolve_slot(task_id, 0)
        .unwrap()
        .expect("cancelled terminal receipt");
    assert_eq!(slot0.payload["consumer_receipt"]["lifecycle"], "cancelled");
    assert_ne!(slot0.payload["consumer_receipt"]["checking"], "passed");

    let events = store.events_for_job(task_id).unwrap();
    let terminal_events: Vec<_> = events
        .iter()
        .filter(|e| e.detail["role"] == "terminal_receipt")
        .collect();
    assert_eq!(terminal_events.len(), 1, "{events:?}");
    assert_eq!(terminal_events[0].event_kind, EventKind::Cancelled);
    assert!(
        !terminal_events
            .iter()
            .any(|e| e.event_kind == EventKind::Published),
        "no passing receipt may be published after cancellation: {events:?}"
    );
}

#[test]
fn dag_resolver_enforces_acyclic_deps_early_cutoff_and_integration_rechecks() {
    use verity_core::SpecDigest;
    use verity_runtime::delegation::{DagError, DagGraph, DagNode, DagResolver, ResolutionStatus};

    let repo = Repository::new();
    let mut store = VerificationStore::open_for_repo(repo.path()).unwrap();

    // Fail closed on cycles and missing dependencies before executing any node.
    let mut cyclic = DagGraph::new();
    cyclic
        .add_node(DagNode::unit(
            "x",
            SpecDigest::of_spec("rx"),
            SpecDigest::of_spec("env"),
            SpecDigest::of_spec("sx"),
            vec!["y".into()],
        ))
        .unwrap()
        .add_node(DagNode::unit(
            "y",
            SpecDigest::of_spec("ry"),
            SpecDigest::of_spec("env"),
            SpecDigest::of_spec("sy"),
            vec!["x".into()],
        ))
        .unwrap();
    let mut executed = 0usize;
    {
        let mut resolver = DagResolver::new(&mut store, "dag-fail-closed").unwrap();
        assert!(matches!(
            resolver.resolve(&cyclic, &["x"], |_, _| {
                executed += 1;
                Ok(serde_json::json!({}))
            }),
            Err(DagError::CycleDetected(_))
        ));
    }
    assert_eq!(executed, 0);

    let mut missing = DagGraph::new();
    missing
        .add_node(DagNode::unit(
            "root",
            SpecDigest::of_spec("rr"),
            SpecDigest::of_spec("env"),
            SpecDigest::of_spec("sr"),
            vec!["absent".into()],
        ))
        .unwrap();
    {
        let mut resolver = DagResolver::new(&mut store, "dag-fail-closed").unwrap();
        assert!(matches!(
            resolver.resolve(&missing, &["root"], |_, _| {
                executed += 1;
                Ok(serde_json::json!({}))
            }),
            Err(DagError::MissingDependency { ref node, ref dependency })
                if node == "root" && dependency == "absent"
        ));
    }
    assert_eq!(executed, 0);

    let build_graph = |src_core: &str| {
        let mut g = DagGraph::new();
        g.add_node(DagNode::unit(
            "core",
            SpecDigest::of_spec("rule-core"),
            SpecDigest::of_spec("env-v1"),
            SpecDigest::of_spec(src_core),
            vec![],
        ))
        .unwrap()
        .add_node(DagNode::unit(
            "adapter",
            SpecDigest::of_spec("rule-adapter"),
            SpecDigest::of_spec("env-v1"),
            SpecDigest::of_spec("src-adapter"),
            vec!["core".into()],
        ))
        .unwrap()
        .add_node(DagNode::integration(
            "e2e",
            SpecDigest::of_spec("rule-e2e"),
            SpecDigest::of_spec("env-v1"),
            SpecDigest::of_spec("src-e2e"),
            vec!["adapter".into()],
        ))
        .unwrap()
        .add_node(DagNode::unit(
            "unrelated",
            SpecDigest::of_spec("rule-unrelated"),
            SpecDigest::of_spec("env-v1"),
            SpecDigest::of_spec("src-unrelated"),
            vec![],
        ))
        .unwrap();
        g
    };

    // Run 1: demand-driven resolution executes core -> adapter -> e2e and skips unrelated.
    let mut ran = Vec::new();
    let r1 = {
        let mut resolver = DagResolver::new(&mut store, "dag-e2e").unwrap();
        resolver
            .resolve(&build_graph("core-v1"), &["e2e"], |node, deps| {
                ran.push(node.id.clone());
                match node.id.as_str() {
                    "core" => Ok(serde_json::json!({"schema": 1, "exports": ["alpha"]})),
                    "adapter" => Ok(serde_json::json!({"bound": deps["core"].value["exports"]})),
                    "e2e" => Ok(serde_json::json!({"ok": true, "adapter": deps["adapter"].value})),
                    other => panic!("unexpected node executed: {other}"),
                }
            })
            .unwrap()
    };
    assert_eq!(ran, vec!["core", "adapter", "e2e"]);
    assert!(!r1.nodes.contains_key("unrelated"));
    assert_eq!(r1.nodes["adapter"].status, ResolutionStatus::Executed);
    assert_eq!(r1.nodes["e2e"].status, ResolutionStatus::Executed);

    // Run 2: core source refactors but produces identical whole-output ValueDigest.
    // adapter (Unit) hits EarlyCutoff without executing; e2e (Integration) MUST recheck.
    ran.clear();
    let r2 = {
        let mut resolver = DagResolver::new(&mut store, "dag-e2e").unwrap();
        resolver
            .resolve(&build_graph("core-v2-refactor"), &["e2e"], |node, deps| {
                ran.push(node.id.clone());
                match node.id.as_str() {
                    "core" => Ok(serde_json::json!({"exports": ["alpha"], "schema": 1})),
                    "adapter" => panic!("unit node adapter should be skipped via early cutoff"),
                    "e2e" => Ok(serde_json::json!({"ok": true, "adapter": deps["adapter"].value})),
                    other => panic!("unexpected node executed: {other}"),
                }
            })
            .unwrap()
    };
    assert_eq!(ran, vec!["core", "e2e"]);
    assert_eq!(r2.nodes["core"].status, ResolutionStatus::Executed);
    assert_eq!(r2.nodes["adapter"].status, ResolutionStatus::EarlyCutoff);
    assert_eq!(r2.nodes["e2e"].status, ResolutionStatus::Executed);
    assert_eq!(r2.nodes["adapter"].value_digest, r1.nodes["adapter"].value_digest);
    assert_ne!(r2.nodes["e2e"].action_digest, r1.nodes["e2e"].action_digest);

    // Run 3: core changes its whole-output ValueDigest -> both adapter and e2e re-execute.
    ran.clear();
    let r3 = {
        let mut resolver = DagResolver::new(&mut store, "dag-e2e").unwrap();
        resolver
            .resolve(&build_graph("core-v3-api-change"), &["e2e"], |node, deps| {
                ran.push(node.id.clone());
                match node.id.as_str() {
                    "core" => Ok(serde_json::json!({"schema": 2, "exports": ["alpha", "beta"]})),
                    "adapter" => Ok(serde_json::json!({"bound": deps["core"].value["exports"]})),
                    "e2e" => Ok(serde_json::json!({"ok": true, "adapter": deps["adapter"].value})),
                    other => panic!("unexpected node executed: {other}"),
                }
            })
            .unwrap()
    };
    assert_eq!(ran, vec!["core", "adapter", "e2e"]);
    assert_eq!(r3.nodes["adapter"].status, ResolutionStatus::Executed);
    assert_ne!(r3.nodes["adapter"].value_digest, r1.nodes["adapter"].value_digest);

    // Persisted edges in SQLite record DependsOnImpl on integration nodes and DerivesFrom/DependsOnValue.
    let e2e_parents = store
        .parents_of(r3.nodes["e2e"].derivation_digest.as_spec_digest())
        .unwrap();
    assert!(e2e_parents.iter().any(|e| e.edge_kind == EdgeKind::DependsOnImpl));
    assert!(e2e_parents.iter().any(|e| e.edge_kind == EdgeKind::DependsOnValue));
    assert!(e2e_parents.iter().any(|e| e.edge_kind == EdgeKind::DerivesFrom));
}

#[test]
fn relative_correctness_checks_git_delta_region_and_emits_differential_counterexamples() {
    use verity_core::RelPath;
    use verity_runtime::delegation::{
        evaluate_relative_correctness, DagError, DeltaRegion, RelativeCase,
        RelativeCorrectnessSpec,
    };

    let repo = Repository::new();
    let base = repo.head();
    let candidate = repo.commit_files(
        &[("src/value.mjs", "export const value = 2;\n")],
        "update value inside delta",
    );

    let spec = RelativeCorrectnessSpec {
        check_id: "relative-value".into(),
        base_commit: base.clone(),
        candidate_commit: candidate.clone(),
        delta: DeltaRegion::new(
            vec![RelPath::parse("src/value.mjs").unwrap()],
            vec!["value-updated".into()],
        ),
        scope: ClaimScope::Code,
        enforce_diff_within_delta: true,
    };

    let passing_cases = vec![
        RelativeCase {
            case_id: "value-updated".into(),
            target: "tests/value.test.mjs".into(),
            path: Some(RelPath::parse("src/value.mjs").unwrap()),
            base_output: serde_json::json!({"value": 1}),
            candidate_output: serde_json::json!({"value": 2}),
        },
        RelativeCase {
            case_id: "config-preserved".into(),
            target: "tests/config.test.mjs".into(),
            path: Some(RelPath::parse("src/config.rs").unwrap()),
            base_output: serde_json::json!({"ok": true}),
            candidate_output: serde_json::json!({"ok": true}),
        },
    ];

    let report = evaluate_relative_correctness(
        Some(repo.path()),
        &spec,
        &passing_cases,
        |case| case.candidate_output["value"] == serde_json::json!(2),
    )
    .unwrap();
    assert!(report.passed);
    assert_eq!(report.diff_paths, vec![RelPath::parse("src/value.mjs").unwrap()]);
    assert_eq!(report.delta_cases_checked, 1);
    assert_eq!(report.preserved_cases_checked, 1);
    assert!(report.counterexamples.is_empty());

    // Regression outside Delta(x) and violation of Q inside Delta(x) both emit DifferentialExample.
    let regressed_cases = vec![
        RelativeCase {
            case_id: "value-updated".into(),
            target: "tests/value.test.mjs".into(),
            path: Some(RelPath::parse("src/value.mjs").unwrap()),
            base_output: serde_json::json!({"value": 1}),
            candidate_output: serde_json::json!({"value": 99}),
        },
        RelativeCase {
            case_id: "config-preserved".into(),
            target: "tests/config.test.mjs".into(),
            path: Some(RelPath::parse("src/config.rs").unwrap()),
            base_output: serde_json::json!({"ok": true}),
            candidate_output: serde_json::json!({"ok": false}),
        },
    ];
    let failed = evaluate_relative_correctness(
        Some(repo.path()),
        &spec,
        &regressed_cases,
        |case| case.candidate_output["value"] == serde_json::json!(2),
    )
    .unwrap();
    assert!(!failed.passed);
    assert_eq!(failed.counterexamples.len(), 2);
    for ce in &failed.counterexamples {
        ce.validate().unwrap();
        assert!(matches!(ce, CounterexampleV1::DifferentialExample { .. }));
    }

    // Persist failure report + differential counterexamples into VerificationStore.
    let mut store = VerificationStore::open_for_repo(repo.path()).unwrap();
    let receipt = failed
        .persist(&mut store, "relative-plan", "relative-job-1", 0)
        .unwrap();
    let parents = store.parents_of(receipt.primary_digest).unwrap();
    assert_eq!(
        parents
            .iter()
            .filter(|e| e.edge_kind == EdgeKind::Evidence)
            .count(),
        2
    );

    // Modifying a file outside Delta(x) emits a diff-outside-delta DifferentialExample.
    let out_of_delta = repo.commit_files(
        &[("src/config.rs", "fn config() { /* altered outside delta */ }\n")],
        "touch outside delta",
    );
    let mut out_spec = spec.clone();
    out_spec.candidate_commit = out_of_delta;
    let out_report =
        evaluate_relative_correctness(Some(repo.path()), &out_spec, &[], |_| true).unwrap();
    assert!(!out_report.passed);
    assert_eq!(out_report.counterexamples.len(), 1);
    assert!(matches!(
        &out_report.counterexamples[0],
        CounterexampleV1::DifferentialExample { target, candidate_summary, .. }
            if target == "src/config.rs" && candidate_summary.contains("outside Delta(x)")
    ));

    // Unknown pinned commit fails closed.
    let mut bad_commit_spec = spec;
    bad_commit_spec.candidate_commit = CommitOid::parse(&"f".repeat(40)).unwrap();
    assert!(matches!(
        evaluate_relative_correctness(Some(repo.path()), &bad_commit_spec, &[], |_| true),
        Err(DagError::CommitNotFound(_))
    ));
}
