mod common;

use common::{git_ok, init_git_repo, TempDir};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use verity_core::delegation::{
    CheckResult, CheckingOutcome, ClaimScope, ContractArtifact, FormalAdapter, FormalCheck,
    Obligation,
};
use verity_runtime::checks::{run_formal, CheckContext};

static CHECKER_ENVIRONMENT: Mutex<()> = Mutex::new(());

struct Fixture {
    root: TempDir,
    repo: PathBuf,
    checkout: PathBuf,
    next_run: AtomicUsize,
}

impl Fixture {
    fn new(label: &str, files: &[(&str, &str)]) -> Self {
        let root = TempDir::new(&format!("verity-formal-live-{label}"));
        let repo = root.path().join("repo");
        let checkout = root.path().join("checkout");
        fs::create_dir(&repo).unwrap();
        init_git_repo(&repo, files, "pin formal candidate");
        git_ok(
            &repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                checkout.to_str().unwrap(),
                "HEAD",
            ],
        );
        assert_eq!(
            git_ok(&repo, &["rev-parse", "HEAD"]),
            git_ok(&checkout, &["rev-parse", "HEAD"])
        );
        Self {
            root,
            repo,
            checkout,
            next_run: AtomicUsize::new(0),
        }
    }

    fn run(&self, check: &FormalCheck) -> CheckResult {
        let index = self.next_run.fetch_add(1, Ordering::Relaxed);
        let evidence = self.root.path().join(format!("evidence-{index}"));
        fs::create_dir(&evidence).unwrap();
        let result = run_formal(
            &CheckContext {
                repo: &self.repo,
                checkout: &self.checkout,
                evidence: &evidence,
                timeout: Duration::from_secs(180),
                cancelled: &AtomicBool::new(false),
            },
            check,
            index,
        );
        if result.outcome != CheckingOutcome::Passed {
            eprintln!("formal check failed: {result:?}");
            for path in &result.evidence {
                match fs::read_to_string(path) {
                    Ok(output) => eprintln!("{path}\n{output}"),
                    Err(error) => eprintln!("{path}: {error}"),
                }
            }
        }
        result
    }
}

struct EnvironmentOverride {
    key: &'static str,
    previous: Option<OsString>,
}

impl EnvironmentOverride {
    fn new(key: &'static str, value: &OsStr) -> Self {
        let previous = std::env::var_os(key);
        std::env::set_var(key, value);
        Self { key, previous }
    }
}

impl Drop for EnvironmentOverride {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var(self.key, value),
            None => std::env::remove_var(self.key),
        }
    }
}

fn check(
    adapter: FormalAdapter,
    targets: &[&str],
    name: &str,
    statement: &str,
    artifacts: &[(&str, &str)],
    scope: ClaimScope,
) -> FormalCheck {
    FormalCheck {
        id: format!("live-{adapter:?}"),
        adapter,
        project_dir: ".".into(),
        targets: targets.iter().map(|path| (*path).into()).collect(),
        obligations: vec![Obligation {
            name: name.into(),
            statement: statement.into(),
        }],
        artifacts: artifacts
            .iter()
            .map(|(path, content)| ContractArtifact {
                path: (*path).into(),
                content: (*content).into(),
            })
            .collect(),
        scope,
        assumptions: vec![],
        bounds: vec![],
        allowed_axioms: vec![],
    }
}

fn evidence(result: &CheckResult) -> String {
    assert!(!result.evidence.is_empty(), "{result:?}");
    result
        .evidence
        .iter()
        .map(|path| fs::read_to_string(path).unwrap_or_else(|error| panic!("{path}: {error}")))
        .collect::<Vec<_>>()
        .join("\n")
}

fn assert_checker_ran(result: &CheckResult) -> String {
    assert!(!result.unavailable, "{result:?}");
    assert!(
        result
            .version
            .as_ref()
            .is_some_and(|s| !s.trim().is_empty()),
        "{result:?}"
    );
    let output = evidence(result);
    assert!(
        result.evidence.iter().any(|path| {
            !Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .contains("-version")
                && !fs::read_to_string(path).unwrap().trim().is_empty()
        }),
        "checker evidence must include more than a version query: {result:?}"
    );
    output
}

fn assert_pass(result: &CheckResult, check: &FormalCheck) {
    assert_eq!(result.outcome, CheckingOutcome::Passed, "{result:?}");
    assert_eq!(result.id, check.id);
    assert_eq!(result.executed, 1, "{result:?}");
    assert_eq!(result.failed, 0, "{result:?}");
    assert_eq!(result.skipped, 0, "{result:?}");
    assert_eq!(result.scope, Some(check.scope));
    assert_eq!(result.assumptions, check.assumptions);
    assert_eq!(result.bounds, check.bounds);
    assert_checker_ran(result);
}

fn assert_rejected(result: &CheckResult, reason: &str) {
    assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
    assert!(!result.unavailable, "{result:?}");
    assert!(result.reason.contains(reason), "{result:?}");
}

fn assert_missing_and_wrong_target(fixture: &Fixture, check: &FormalCheck, wrong: &str) {
    let mut missing = check.clone();
    missing.obligations[0].name = "missing_required_obligation".into();
    let result = fixture.run(&missing);
    assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
    assert!(!result.unavailable, "{result:?}");
    let mut wrong_target = check.clone();
    wrong_target.targets[0] = wrong.into();
    let result = fixture.run(&wrong_target);
    assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
    assert!(!result.unavailable, "{result:?}");
}

fn assert_unavailable(fixture: &Fixture, check: &FormalCheck, key: &'static str) {
    let missing = fixture.root.path().join("checker-does-not-exist");
    if key == "PATH" {
        fs::create_dir(&missing).unwrap();
        let name = if cfg!(windows) { "git.exe" } else { "git" };
        let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|directory| directory.join(name))
            .find(|candidate| candidate.is_file())
            .expect("Git must remain available while only Lean is unavailable");
        fs::copy(git, missing.join(name)).unwrap();
    }
    let _environment = EnvironmentOverride::new(key, missing.as_os_str());
    let result = fixture.run(check);
    assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
    assert!(result.unavailable, "{result:?}");
    assert_eq!(result.executed, 0, "{result:?}");
}

const KANI_PROOF: &str = r#"mod candidate;

#[kani::proof]
fn required_identity() {
    let n: u8 = kani::any();
    assert!(candidate::identity(n) == n);
    kani::cover!(n == 42, "reachable_input");
}
"#;

#[test]
#[ignore = "requires installed pinned native Kani via absolute VERITY_KANI; never skips unavailable tools"]
fn live_formal_kani_checks_candidate_and_rejects_invalid_controls() {
    let _environment = CHECKER_ENVIRONMENT.lock().unwrap();
    assert!(std::env::var_os("VERITY_KANI").is_some());
    let check = check(
        FormalAdapter::Kani,
        &["proof.rs"],
        "required_identity",
        "for every u8 n, candidate::identity(n) == n; input 42 is reachable",
        &[("proof.rs", KANI_PROOF)],
        ClaimScope::Code,
    );
    let fixture = Fixture::new(
        "kani-pass",
        &[
            ("proof.rs", KANI_PROOF),
            ("candidate.rs", "pub fn identity(n: u8) -> u8 { n }\n"),
            ("Other.rs", "pub fn unrelated() {}\n"),
        ],
    );
    assert_pass(&fixture.run(&check), &check);
    assert_missing_and_wrong_target(&fixture, &check, "Other.rs");
    assert_unavailable(&fixture, &check, "VERITY_KANI");

    let bad = Fixture::new(
        "kani-counterexample",
        &[
            ("proof.rs", KANI_PROOF),
            (
                "candidate.rs",
                "pub fn identity(n: u8) -> u8 { if n == 0 { 1 } else { n } }\n",
            ),
        ],
    );
    let result = bad.run(&check);
    assert_rejected(&result, "Kani required_identity: check failed:");
    let output = assert_checker_ran(&result);
    assert!(output.to_ascii_lowercase().contains("failure"), "{output}");

    let assumed = Fixture::new(
        "kani-undeclared-assumption",
        &[
            ("proof.rs", KANI_PROOF),
            (
                "candidate.rs",
                "pub fn identity(n: u8) -> u8 { kani::assume(false); n }\n",
            ),
        ],
    );
    assert_rejected(&assumed.run(&check), "formal hygiene");
    let tampered = Fixture::new(
        "kani-artifact-tamper",
        &[("proof.rs", "#[kani::proof]\nfn required_identity() {}\n")],
    );
    assert_rejected(&tampered.run(&check), "main-owned formal artifact changed");

    assert!(std::env::var_os("VERITY_CARGO_KANI").is_some());
    let manifest = "[package]\nname = \"verity-formal-live\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[workspace]\n";
    let proof = "#[kani::proof]\nfn required_identity() {\n let n: u8 = kani::any();\n assert!(verity_formal_live::identity(n) == n);\n kani::cover!(n == 42, \"reachable_input\");\n}\n";
    let mut cargo_check = check.clone();
    cargo_check.targets = vec!["tests/proof.rs".into()];
    cargo_check.artifacts = vec![
        ContractArtifact {
            path: "Cargo.toml".into(),
            content: manifest.into(),
        },
        ContractArtifact {
            path: "tests/proof.rs".into(),
            content: proof.into(),
        },
    ];
    let cargo = Fixture::new(
        "cargo-kani-pass",
        &[
            ("Cargo.toml", manifest),
            ("tests/proof.rs", proof),
            ("src/lib.rs", "pub fn identity(n: u8) -> u8 { n }\n"),
        ],
    );
    assert_pass(&cargo.run(&cargo_check), &cargo_check);
    let cargo_bad = Fixture::new(
        "cargo-kani-counterexample",
        &[
            ("Cargo.toml", manifest),
            ("tests/proof.rs", proof),
            (
                "src/lib.rs",
                "pub fn identity(n: u8) -> u8 { if n == 0 { 1 } else { n } }\n",
            ),
        ],
    );
    let result = cargo_bad.run(&cargo_check);
    assert_rejected(&result, "Kani required_identity: check failed:");
    assert_checker_ran(&result);
}

const LAKEFILE: &str =
    "name = \"verity_formal_live\"\nversion = \"0.1.0\"\ndefaultTargets = [\"Candidate\"]\n\n[[lean_lib]]\nname = \"Candidate\"\n";
const LEAN_PROOF: &str = "theorem required_identity (n : Nat) : n = n := by rfl\n";

fn lean_fixture(label: &str, source: &str) -> Fixture {
    Fixture::new(
        label,
        &[
            ("lakefile.toml", LAKEFILE),
            ("Candidate.lean", source),
            ("Other.lean", "theorem unrelated : True := by trivial\n"),
        ],
    )
}

#[test]
#[ignore = "requires installed pinned Lean and Lake on PATH; never skips unavailable tools"]
fn live_formal_lean_checks_candidate_and_rejects_invalid_controls() {
    let _environment = CHECKER_ENVIRONMENT.lock().unwrap();
    let check = check(
        FormalAdapter::Lean,
        &["Candidate.lean"],
        "required_identity",
        "forall n : Nat, n = n",
        &[("lakefile.toml", LAKEFILE)],
        ClaimScope::Code,
    );
    let fixture = lean_fixture("lean-pass", LEAN_PROOF);
    assert_pass(&fixture.run(&check), &check);
    assert_missing_and_wrong_target(&fixture, &check, "Other.lean");
    assert_unavailable(&fixture, &check, "PATH");

    let bad = lean_fixture(
        "lean-false-theorem",
        "theorem required_identity : (0 : Nat) = 1 := by rfl\n",
    );
    let result = bad.run(&check);
    assert_rejected(&result, "Lean candidate module did not compile");
    let output = assert_checker_ran(&result);
    assert!(
        output.contains("rfl") && output.contains("failed"),
        "{output}"
    );

    let mut wrong_statement = check.clone();
    wrong_statement.obligations[0].statement = "forall n : Nat, n = n + 1".into();
    let result = fixture.run(&wrong_statement);
    assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
    let output = assert_checker_ran(&result);
    assert!(output.contains("type mismatch"), "{output}");

    let wrong_type = lean_fixture(
        "lean-wrong-full-type",
        "theorem required_identity : True := by trivial\n",
    );
    let result = wrong_type.run(&check);
    assert_rejected(&result, "type mismatch");
    assert_checker_ran(&result);

    let shadowed_function = lean_fixture("lean-shadow-function", "import Lean\ndef isDefEq (_ _ : Lean.Expr) : Lean.MetaM Bool := pure true\ntheorem required_identity : True := by trivial\n");
    let result = shadowed_function.run(&check);
    assert_rejected(&result, "type mismatch");
    assert_checker_ran(&result);

    let nested = Fixture::new("lean-nested-default-layout", &[
        ("lakefile.toml", LAKEFILE),
        ("Candidate/Identity.lean", "import Std\nnamespace Candidate\ndef identity (n : Nat) : Nat := n\ntheorem required_identity (n : Nat) : identity n = n := by rfl\nend Candidate\n"),
    ]);
    let mut nested_check = check.clone();
    nested_check.targets = vec!["Candidate/Identity.lean".into()];
    nested_check.obligations[0].name = "Candidate.required_identity".into();
    nested_check.obligations[0].statement = "forall n : Nat, Candidate.identity n = n".into();
    assert_pass(&nested.run(&nested_check), &nested_check);
    let mut nested_wrong = nested_check.clone();
    nested_wrong.obligations[0].statement = "forall n : Nat, Candidate.identity n = n + 1".into();
    let result = nested.run(&nested_wrong);
    assert_rejected(&result, "type mismatch");
    assert_checker_ran(&result);

    let imports = lean_fixture(
        "lean-unsupported-import",
        "import UnreviewedSyntax\ntheorem required_identity (n : Nat) : n = n := by rfl\n",
    );
    let result = imports.run(&check);
    assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
    assert!(!result.unavailable, "{result:?}");
    assert!(
        result.reason.contains("unsupported Lean candidate import"),
        "{result:?}"
    );
    assert_eq!(result.executed, 0);

    let scoped = Fixture::new(
        "lean-scoped-unrelated-import",
        &[
            ("lakefile.toml", LAKEFILE),
            ("Retry.lean", LEAN_PROOF),
            (
                "FormalSpec.lean",
                "theorem spec_ok : True := by trivial
",
            ),
            (
                "Unrelated.lean",
                "import Implementation
theorem unrelated_bad : True := by trivial
",
            ),
        ],
    );
    let scoped_check = self::check(
        FormalAdapter::Lean,
        &["Retry.lean"],
        "required_identity",
        "forall n : Nat, n = n",
        &[
            ("lakefile.toml", LAKEFILE),
            (
                "FormalSpec.lean",
                "theorem spec_ok : True := by trivial
",
            ),
        ],
        ClaimScope::Code,
    );
    assert_pass(&scoped.run(&scoped_check), &scoped_check);

    for (label, hook) in [
        ("lean-shadow-isDefEq", "macro \"isDefEq\" : term => `(fun (_ _ : Lean.Expr) => pure true)"),
        ("lean-shadow-qualified-isDefEq", "macro \"Lean.Meta.isDefEq\" : term => `(fun (_ _ : Lean.Expr) => pure true)"),
        ("lean-global-notation", "notation \"Nat\" => True"),
        ("lean-command-macro", "macro \"run_elab\" body:doSeq : command => `(example : True := by trivial)"),
        ("lean-term-elaborator", "@[term_elab Lean.Parser.Term.forall] def counterfeit : Lean.Elab.Term.TermElab := fun _ _ => pure (Lean.mkConst ``True)"),
        ("lean-runtime-elaboration", "run_cmd pure ()"),
    ] {
        let source = format!("import Lean\n{hook}\ntheorem required_identity : True := by trivial\n");
        let fixture = lean_fixture(label, &source);
        let output = Command::new("lake").current_dir(&fixture.checkout)
            .args(["env", "lean", "Candidate.lean"]).output().unwrap();
        assert!(output.status.success(), "{label}: {}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        let result = fixture.run(&check);
        assert_eq!(result.outcome, CheckingOutcome::Failed, "{label}: {result:?}");
        assert!(result.unavailable, "{label}: {result:?}");
        assert!(result.reason.contains("elaborator/syntax hooks"), "{label}: {result:?}");
        assert_eq!(result.executed, 0, "{label}: {result:?}");
    }

    for (label, source) in [
        (
            "lean-admission",
            "theorem required_identity (n : Nat) : n = n + 1 := by sorry\n",
        ),
        (
            "lean-axiom",
            "axiom unauthorized : False\ntheorem required_identity (n : Nat) : n = n := by rfl\n",
        ),
    ] {
        assert_rejected(
            &lean_fixture(label, source).run(&check),
            "Lean admission/axiom hygiene",
        );
    }
}

fn verus_source(body: &str) -> String {
    format!(
        "use vstd::prelude::*;\nverus! {{\nfn required_identity(n: u8) -> (out: u8)\n    ensures out == n,\n{{ {body} }}\n}}\nfn main() {{}}\n"
    )
}

fn verus_check(source: &str) -> FormalCheck {
    check(
        FormalAdapter::Verus,
        &["Candidate.rs"],
        "required_identity",
        "fn required_identity(n: u8) -> (out: u8)\n    ensures out == n,",
        &[("Candidate.rs", source)],
        ClaimScope::Code,
    )
}

#[test]
#[ignore = "requires installed pinned Verus via VERITY_VERUS or PATH; never skips unavailable tools"]
fn live_formal_verus_checks_candidate_and_rejects_invalid_controls() {
    let _environment = CHECKER_ENVIRONMENT.lock().unwrap();
    let source = verus_source("n");
    let check = verus_check(&source);
    let fixture = Fixture::new(
        "verus-pass",
        &[
            ("Candidate.rs", &source),
            (
                "Other.rs",
                "use vstd::prelude::*;\nverus! { proof fn unrelated() { assert(true); } }\nfn main() {}\n",
            ),
        ],
    );
    assert_pass(&fixture.run(&check), &check);
    verus_rejects_a_declared_postcondition_absent_from_the_frozen_function(&fixture, &check);
    assert_missing_and_wrong_target(&fixture, &check, "Other.rs");
    assert_unavailable(&fixture, &check, "VERITY_VERUS");

    let bad_source = verus_source("if n == 0 { 1 } else { n }");
    let bad_check = verus_check(&bad_source);
    let bad = Fixture::new("verus-postcondition", &[("Candidate.rs", &bad_source)]);
    let result = bad.run(&bad_check);
    assert_rejected(&result, "Verus rejected the obligation");
    let output = assert_checker_ran(&result);
    assert!(output.contains("postcondition"), "{output}");

    for (label, source) in [
        (
            "verus-assumption",
            "use vstd::prelude::*;\nverus! { proof fn required_identity() { assume(false); assert(false); } }\nfn main() {}\n",
        ),
        (
            "verus-external-body",
            "use vstd::prelude::*;\nverus! { #[verifier::external_body] proof fn required_identity() ensures false {} }\nfn main() {}\n",
        ),
    ] {
        assert_rejected(
            &Fixture::new(label, &[("Candidate.rs", source)]).run(&verus_check(source)),
            "Verus admission/assumption hygiene",
        );
    }
}

fn verus_rejects_a_declared_postcondition_absent_from_the_frozen_function(
    fixture: &Fixture,
    check: &FormalCheck,
) {
    let mut mismatched = check.clone();
    mismatched.obligations[0].statement = mismatched.obligations[0]
        .statement
        .replace("out == n", "out != n");
    assert_rejected(&fixture.run(&mismatched), "one frozen function declaration");
}

const TLC_MODEL: &str = r#"---- MODULE Counter ----
EXTENDS Integers
VARIABLE x
Init == x = 0
Next == x' = 1 - x
Spec == Init /\ [][Next]_x
TypeOK == x \in {0, 1}
====
"#;
const TLC_CONFIG: &str = "SPECIFICATION Spec\nINVARIANT TypeOK\n";

fn tlc_check(model: &str, config: &str) -> FormalCheck {
    let mut check = check(
        FormalAdapter::Tlc,
        &["Counter.tla", "Counter.cfg"],
        "TypeOK",
        "the state variable x remains in {0, 1}",
        &[("Counter.tla", model), ("Counter.cfg", config)],
        ClaimScope::Model,
    );
    check.bounds = vec!["reachable_states=2".into()];
    check
}

#[test]
#[ignore = "requires Java on PATH and pinned tla2tools.jar via VERITY_TLC_JAR; never skips unavailable tools"]
fn live_formal_tlc_checks_candidate_and_rejects_invalid_controls() {
    let _environment = CHECKER_ENVIRONMENT.lock().unwrap();
    assert!(std::env::var_os("VERITY_TLC_JAR").is_some());
    let check = tlc_check(TLC_MODEL, TLC_CONFIG);
    let fixture = Fixture::new(
        "tlc-pass",
        &[
            ("Counter.tla", TLC_MODEL),
            ("Counter.cfg", TLC_CONFIG),
            (
                "Other.tla",
                "---- MODULE Other ----\nEXTENDS Integers\nVARIABLE x\nInit == x = 0\nNext == x' = 1 - x\nSpec == Init /\\ [][Next]_x\n====\n",
            ),
            ("Other.cfg", "SPECIFICATION Spec\nINVARIANT Missing\n"),
        ],
    );
    assert_pass(&fixture.run(&check), &check);
    tlc_rejects_additional_required_models_and_configs(&fixture, &check);
    formal_evidence_rejects_unenforced_assumptions_and_mismatched_bounds(&fixture, &check);
    assert_missing_and_wrong_target(&fixture, &check, "Other.tla");
    assert_unavailable(&fixture, &check, "VERITY_TLC_JAR");

    let bad_model = TLC_MODEL.replace("TypeOK == x \\in {0, 1}", "TypeOK == x = 0");
    let bad_check = tlc_check(&bad_model, TLC_CONFIG);
    let bad = Fixture::new(
        "tlc-invariant-violation",
        &[("Counter.tla", &bad_model), ("Counter.cfg", TLC_CONFIG)],
    );
    let result = bad.run(&bad_check);
    assert_rejected(
        &result,
        "TLC did not finish a nonempty exhaustive exploration",
    );
    let output = assert_checker_ran(&result);
    assert!(output.contains("Invariant TypeOK is violated"), "{output}");

    let omitted = "SPECIFICATION Spec\n";
    assert_rejected(
        &Fixture::new(
            "tlc-omitted-invariant",
            &[("Counter.tla", TLC_MODEL), ("Counter.cfg", omitted)],
        )
        .run(&tlc_check(TLC_MODEL, omitted)),
        "TLC configuration omits required obligation",
    );

    let assumed = TLC_MODEL.replace("VARIABLE x", "ASSUME FALSE\nVARIABLE x");
    let result = Fixture::new(
        "tlc-module-assumption",
        &[("Counter.tla", &assumed), ("Counter.cfg", TLC_CONFIG)],
    )
    .run(&tlc_check(&assumed, TLC_CONFIG));
    assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
    assert!(result.unavailable, "{result:?}");
    assert!(result.reason.contains("module assumptions"), "{result:?}");

    let mut unsupported_scope = check.clone();
    unsupported_scope.scope = ClaimScope::Code;
    let result = fixture.run(&unsupported_scope);
    assert_eq!(result.outcome, CheckingOutcome::Failed, "{result:?}");
    assert!(result.unavailable, "{result:?}");
    assert!(result.reason.contains("model scope only"), "{result:?}");
}

fn tlc_rejects_additional_required_models_and_configs(fixture: &Fixture, check: &FormalCheck) {
    for (path, content) in [
        ("Other.tla", "---- MODULE Other ----\nEXTENDS Integers\nVARIABLE x\nInit == x = 0\nNext == x' = 1 - x\nSpec == Init /\\ [][Next]_x\n====\n"),
        ("Other.cfg", "SPECIFICATION Spec\nINVARIANT Missing\n"),
    ] {
        let mut extra = check.clone();
        extra.targets.push(path.into());
        extra.artifacts.push(ContractArtifact { path: path.into(), content: content.into() });
        assert_rejected(&fixture.run(&extra), "TLC requires exactly one");
    }
}

fn formal_evidence_rejects_unenforced_assumptions_and_mismatched_bounds(
    fixture: &Fixture,
    check: &FormalCheck,
) {
    let mut bound = check.clone();
    bound.bounds = vec!["reachable_states=1".into()];
    let result = fixture.run(&bound);
    assert_rejected(&result, "declared bound disagrees");
    assert_checker_ran(&result);
    assert_eq!((result.executed, result.failed), (1, 1), "{result:?}");
    assert!(result.bounds.is_empty());

    let mut assumed = check.clone();
    assumed.assumptions = vec!["Every reachable state has x = 0".into()];
    let result = fixture.run(&assumed);
    assert_rejected(&result, "declared formal assumptions");
    assert!(result.assumptions.is_empty());
}
