mod common;

use common::{git_ok, init_git_repo, TempDir};
use std::fs;
use std::path::Path;
use verity_core::{CommitOid, RelPath, TaskId};
use verity_runtime::git::{
    changed_paths, commit_tree, commit_worktree_changes, create_worktree, merge_tree, read_ref,
    remove_worktree, update_ref_cas, GitError, MergeOutcome,
};

fn init_test_repo(dir: &Path) {
    init_git_repo(
        dir,
        &[("lib.rs", "pub fn add(a: u32, b: u32) -> u32 { a + b }\n")],
        "initial",
    );
}

#[test]
fn git_worktree_merge_tree_and_cas_ref_lifecycle() {
    let root = TempDir::new("verity-git-lifecycle");
    let repo = root.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_test_repo(&repo);

    let file = "café overview.rs";
    fs::rename(repo.join("lib.rs"), repo.join(file)).unwrap();
    commit_worktree_changes(&repo, "rename fixture").unwrap();
    let base = read_ref(&repo, "refs/heads/main").unwrap().unwrap();
    let wt_path = root.path().join("worktrees/task-1");
    let task_id = TaskId::parse("task-1").unwrap();

    create_worktree(&repo, &wt_path, &task_id, &base).unwrap();

    let change = "pub fn add(a: u32, b: u32) -> u32 { a.saturating_add(b) }\n";
    fs::write(wt_path.join(file), change).unwrap();
    assert!(create_worktree(&repo, &wt_path, &task_id, &base).is_err());
    assert_eq!(fs::read_to_string(wt_path.join(file)).unwrap(), change);
    let cand = commit_worktree_changes(&wt_path, "task-1 candidate").unwrap();
    let diffs = changed_paths(&repo, &base, &cand).unwrap();
    assert_eq!(diffs, vec![RelPath::parse(file).unwrap()]);

    let merged_tree = match merge_tree(&repo, &base, &cand).unwrap() {
        MergeOutcome::Clean { tree_oid } => tree_oid,
        MergeOutcome::Conflict { .. } => panic!("expected clean merge"),
    };
    let merged_commit = commit_tree(&repo, &merged_tree, &[&base, &cand], "merge task-1").unwrap();
    update_ref_cas(&repo, "refs/heads/main", &merged_commit, Some(&base)).unwrap();

    assert!(update_ref_cas(&repo, "refs/heads/main", &cand, Some(&base)).is_err());

    let wt2 = root.path().join("worktrees/task-2");
    create_worktree(&repo, &wt2, &TaskId::parse("task-2").unwrap(), &base).unwrap();
    fs::write(
        wt2.join(file),
        "pub fn add(a: u32, b: u32) -> u32 { a.wrapping_add(b) }\n",
    )
    .unwrap();
    let cand2 = commit_worktree_changes(&wt2, "task-2 conflicting").unwrap();
    match merge_tree(&repo, &merged_commit, &cand2).unwrap() {
        MergeOutcome::Conflict { conflicted_paths } => {
            assert_eq!(conflicted_paths, vec![RelPath::parse(file).unwrap()]);
        }
        MergeOutcome::Clean { .. } => panic!("expected conflict"),
    }

    remove_worktree(&repo, &wt_path).unwrap();
    remove_worktree(&repo, &wt2).unwrap();
}

#[test]
fn git_reports_execution_failures_separately_from_missing_refs_and_conflicts() {
    let root = TempDir::new("verity-git-failures");
    assert!(matches!(
        read_ref(root.path(), "refs/heads/main"),
        Err(GitError::CommandFailed {
            code: Some(128),
            ..
        })
    ));
    init_test_repo(root.path());
    assert_eq!(read_ref(root.path(), "refs/heads/missing").unwrap(), None);

    let base = read_ref(root.path(), "HEAD").unwrap().unwrap();
    let missing = CommitOid::parse(&"1".repeat(40)).unwrap();
    let error = merge_tree(root.path(), &base, &missing).unwrap_err();
    assert!(matches!(error, GitError::CommandFailed { .. }), "{error}");
    assert_eq!(read_ref(root.path(), "HEAD").unwrap(), Some(base));
}

#[test]
fn committed_scope_input_rejects_symlink_and_submodule_changes_on_either_side() {
    let repo = TempDir::new("verity-scope-entry-modes");
    init_test_repo(repo.path());
    let base = read_ref(repo.path(), "HEAD").unwrap().unwrap();
    let blob = git_ok(repo.path(), &["rev-parse", "HEAD:lib.rs"]);

    for (mode, object, path) in [
        ("120000", blob.as_str(), "file-link"),
        ("160000", base.as_str(), "nested-module"),
    ] {
        git_ok(
            repo.path(),
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("{mode},{object},{path}"),
            ],
        );
        let tree = CommitOid::parse(&git_ok(repo.path(), &["write-tree"])).unwrap();
        let changed = commit_tree(repo.path(), &tree, &[&base], "fixture entry").unwrap();
        for (from, to) in [(&base, &changed), (&changed, &base)] {
            assert!(
                matches!(changed_paths(repo.path(), from, to), Err(GitError::InvalidOutput(message))
                    if message == format!("non-regular file in committed diff: {path}"))
            );
        }
        git_ok(repo.path(), &["update-index", "--force-remove", "--", path]);
    }
}
