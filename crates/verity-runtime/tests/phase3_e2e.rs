mod common;

use common::{init_git_repo, TempDir};
use std::fs;
use std::path::{Path, PathBuf};
use verity_core::{CheckerVerdict, CommitOid, RelPath, TaskId, VerdictStatus, VerifierKind};
use verity_runtime::git::{
    commit_tree, commit_worktree_changes, create_worktree, read_ref, remove_worktree, run_git,
    update_ref_cas,
};
use verity_runtime::handoff::{build_spec_handoff, extract_spec_only, RunLog};
use verity_runtime::orchestrator::{
    approve_and_merge, handoff_path_for, handoff_to_json, worktree_path_for, MergeResult,
    OrchestratorError, PersistedHandoff,
};

struct DemoRepo {
    dir: TempDir,
    base: CommitOid,
}

impl DemoRepo {
    fn new(prefix: &str) -> Self {
        let dir = TempDir::new(prefix);
        init_git_repo(
            dir.path(),
            &[
                ("src/lib.rs", "pub fn base() -> u32 { 0 }\n"),
                ("Cargo.toml", "[package]\nname = \"demo\"\n"),
            ],
            "initial",
        );
        let base = read_ref(dir.path(), "refs/heads/main").unwrap().unwrap();
        Self { dir, base }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn commit_candidate(&self, task_id: &TaskId, rel_path: &str, source: &str) -> CommitOid {
        let worktree = worktree_path_for(self.path(), task_id);
        create_worktree(self.path(), &worktree, task_id, &self.base).unwrap();
        fs::write(worktree.join(rel_path), source).unwrap();
        let candidate = commit_worktree_changes(&worktree, "candidate").unwrap();
        remove_worktree(self.path(), &worktree).unwrap();
        candidate
    }

    fn handoff(
        &self,
        task_id: &TaskId,
        candidate: CommitOid,
        rel_path: &str,
        source: &str,
        status: VerdictStatus,
    ) -> (PersistedHandoff, PathBuf) {
        let verifier = VerifierKind::RustKani;
        let handoff = build_spec_handoff(
            candidate,
            &[(RelPath::parse(rel_path).unwrap(), source.to_string())],
            verifier,
            CheckerVerdict {
                status,
                reason: "fixture verdict".to_string(),
                checks_passed: usize::from(status == VerdictStatus::Pass),
                probes_satisfied: 0,
            },
            None,
        );
        let path = handoff_path_for(self.path(), task_id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let persisted = PersistedHandoff {
            task_id: task_id.clone(),
            base_commit: self.base.clone(),
            verifier,
            handoff,
        };
        (persisted, path)
    }

    fn assert_corrupt_rejected(&self, task_id: &TaskId, digest: &str) {
        let err = approve_and_merge(self.path(), task_id, "refs/heads/main", digest).unwrap_err();
        assert!(
            matches!(
                err,
                OrchestratorError::CorruptHandoff(ref msg)
                    if msg.contains("spec_digest integrity check failed")
            ),
            "expected CorruptHandoff integrity error, got: {err:?}"
        );
        assert_eq!(
            read_ref(self.path(), "refs/heads/main").unwrap().as_ref(),
            Some(&self.base)
        );
    }
}

#[test]
fn spec_only_handoff_preserves_contract_and_records_candidate_digest() {
    let dir = TempDir::new("verity-p3-handoff");
    let src = r#"
pub fn safe_sub(a: u32, b: u32) -> u32 {
    let secret_internal_body = a.saturating_sub(b);
    secret_internal_body
}
#[kani::proof]
fn verify_safe_sub() {
    let a: u32 = kani::any();
    let b: u32 = kani::any();
    let r = safe_sub(a, b);
    assert!(r <= a);
    kani::cover!(a > b, "positive_diff");
}
"#;
    let files = vec![(RelPath::parse("src/math.rs").unwrap(), src.to_string())];
    let spec = extract_spec_only(VerifierKind::RustKani, &files);
    assert!(spec.contains("pub fn safe_sub"));
    assert!(spec.contains("assert!(r <= a);"));
    assert!(spec.contains("kani::cover!(a > b"));
    assert!(!spec.contains("secret_internal_body"));

    let oid_b = CommitOid::parse(&"b".repeat(40)).unwrap();

    let handoff = build_spec_handoff(
        oid_b,
        &files,
        VerifierKind::RustKani,
        CheckerVerdict {
            status: VerdictStatus::Pass,
            reason: "ok".to_string(),
            checks_passed: 2,
            probes_satisfied: 1,
        },
        Some("safe_sub never exceeds its first argument.".to_string()),
    );
    let digest = handoff.spec_digest;

    assert_eq!(handoff.extracted_spec, spec);
    assert_eq!(handoff.candidate_commit.as_str(), "b".repeat(40));

    let log = RunLog::open(dir.path()).unwrap();
    log.append_event("math-1", "merged", &digest.to_hex())
        .unwrap();
    let lines = log.read_lines().unwrap();
    let [line] = lines.as_slice() else {
        panic!("expected one run-log entry: {lines:?}");
    };
    let event = verity_core::json::parse_json(line).unwrap();
    assert_eq!(
        event
            .get("kind")
            .and_then(verity_core::json::JsonValue::as_str),
        Some("merged")
    );
    assert_eq!(
        event
            .get("detail")
            .and_then(verity_core::json::JsonValue::as_str),
        Some(digest.to_hex().as_str())
    );
}

#[test]
fn approval_rejects_changed_candidate_and_advances_clean_checkout_once() {
    let repo = DemoRepo::new("verity-p3-approve");
    let task_id = TaskId::parse("approve").unwrap();
    let source = "pub fn safe_add(a: u32, b: u32) -> u32 { a.saturating_add(b) }\n";
    let candidate = repo.commit_candidate(&task_id, "src/math.rs", source);
    let (mut verified, handoff_path) = repo.handoff(
        &task_id,
        candidate.clone(),
        "src/math.rs",
        source,
        VerdictStatus::Pass,
    );
    let digest_hex = verified.handoff.spec_digest.to_hex();
    let verified_json = handoff_to_json(&verified);
    verified.handoff.candidate_commit = repo.base.clone();
    fs::write(&handoff_path, handoff_to_json(&verified)).unwrap();
    repo.assert_corrupt_rejected(&task_id, &digest_hex);

    fs::write(&handoff_path, verified_json).unwrap();
    let base_tree = read_ref(repo.path(), "HEAD^{tree}").unwrap().unwrap();
    let advanced = commit_tree(repo.path(), &base_tree, &[&repo.base], "advanced target").unwrap();
    update_ref_cas(repo.path(), "refs/heads/advanced", &advanced, None).unwrap();
    assert!(matches!(
        approve_and_merge(repo.path(), &task_id, "advanced", &digest_hex),
        Err(OrchestratorError::TargetMoved)
    ));
    assert_eq!(
        read_ref(repo.path(), "refs/heads/advanced").unwrap(),
        Some(advanced)
    );
    assert!(run_git(repo.path(), &["checkout", "--detach", "HEAD"])
        .unwrap()
        .status
        .success());
    assert!(matches!(
        approve_and_merge(repo.path(), &task_id, "HEAD", &digest_hex),
        Err(OrchestratorError::RefNotFound(_))
    ));
    assert!(run_git(repo.path(), &["checkout", "main"])
        .unwrap()
        .status
        .success());
    let replacement_source = "pub fn local_replacement() -> u32 { 7 }\n";
    let replacement = repo.commit_candidate(
        &TaskId::parse("replacement").unwrap(),
        "src/math.rs",
        replacement_source,
    );
    let plain_git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(repo.path())
            .env_remove("GIT_NO_REPLACE_OBJECTS")
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        output.stdout
    };
    plain_git(&["replace", candidate.as_str(), replacement.as_str()]);
    assert_eq!(
        plain_git(&["show", &format!("{}:src/math.rs", candidate.as_str())]),
        replacement_source.as_bytes()
    );
    let MergeResult::Merged {
        commit,
        already_merged: false,
    } = approve_and_merge(repo.path(), &task_id, "HEAD", &digest_hex).unwrap()
    else {
        panic!("expected clean merge");
    };
    assert_eq!(
        read_ref(repo.path(), "refs/heads/main").unwrap().as_ref(),
        Some(&commit)
    );
    for revision in ["refs/heads/main:src/math.rs", ":src/math.rs"] {
        let show = run_git(repo.path(), &["show", revision]).unwrap();
        assert!(show.status.success(), "{revision}");
        assert_eq!(show.stdout, source.as_bytes(), "{revision}");
    }
    assert_eq!(
        fs::read(repo.path().join("src/math.rs")).unwrap(),
        source.as_bytes()
    );
    assert_eq!(
        approve_and_merge(repo.path(), &task_id, "refs/heads/main", &digest_hex).unwrap(),
        MergeResult::Merged {
            commit,
            already_merged: true
        }
    );
}

#[test]
fn approve_and_merge_rejects_tampered_verdict_and_hygiene_on_disk() {
    let repo = DemoRepo::new("verity-p3-tamper-handoff");

    let task_id = TaskId::parse("tampered-verdict").unwrap();
    let source = "pub fn safe_add(a: u32, b: u32) -> u32 { a.saturating_add(b) }\n";
    let candidate = repo.commit_candidate(&task_id, "src/math.rs", source);
    let (persisted, handoff_path) = repo.handoff(
        &task_id,
        candidate.clone(),
        "src/math.rs",
        source,
        VerdictStatus::Counterexample,
    );
    let digest_hex = persisted.handoff.spec_digest.to_hex();
    let raw_json = handoff_to_json(&persisted);
    let tampered_json = raw_json.replacen(r#""status":"counterexample""#, r#""status":"pass""#, 1);
    assert_ne!(raw_json, tampered_json);
    fs::write(&handoff_path, tampered_json).unwrap();
    repo.assert_corrupt_rejected(&task_id, &digest_hex);

    let hygiene_task = TaskId::parse("tampered-hygiene").unwrap();
    let dirty_source = "pub fn cheat(x: u32) -> u32 { kani::assume(false); x }\n";
    let (dirty_persisted, dirty_path) = repo.handoff(
        &hygiene_task,
        candidate,
        "src/cheat.rs",
        dirty_source,
        VerdictStatus::Pass,
    );
    assert!(!dirty_persisted.handoff.hygiene.is_clean());
    let dirty_digest = dirty_persisted.handoff.spec_digest.to_hex();
    let dirty_json = handoff_to_json(&dirty_persisted);
    let start = dirty_json.find(r#""hygiene":{"clean":false,"#).unwrap();
    let end = dirty_json[start..].find(r#","verdict":"#).unwrap() + start;
    let tampered_hygiene = format!(
        "{}{}{}",
        &dirty_json[..start],
        r#""hygiene":{"clean":true,"violations":[]}"#,
        &dirty_json[end..]
    );
    fs::write(&dirty_path, tampered_hygiene).unwrap();
    repo.assert_corrupt_rejected(&hygiene_task, &dirty_digest);
}
