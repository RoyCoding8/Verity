mod checkpoints;
mod git;
mod journal;

pub use checkpoints::*;
pub use git::capture_snapshot;
pub use journal::{
    discard_interrupted_restore, recover_project_restore, redo_targeted_revert,
    redo_targeted_revert_checked, revert_to_snapshot, revert_to_snapshot_for_session,
};

use crate::fs_util::default_verity_home;
#[cfg(test)]
use crate::fs_util::read_json_or_default;
use crate::projects::normalize_project_path;
#[cfg(test)]
use checkpoints::CHECKPOINT_TMP_COUNTER;
#[cfg(test)]
use git::{clean_git_command, run_git};
#[cfg(test)]
use journal::RestoreJournal;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use std::fs;
#[cfg(test)]
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::process::Command;
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::sync::Mutex;
#[cfg(test)]
use std::thread;
#[cfg(test)]
use std::time::Duration;
use verity_core::types::{sha256_bytes, CommitOid, RelPath};

static SNAPSHOT_GIT_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TargetedRevertOutcome {
    pub reverted_files: Vec<String>,
    pub redo_tree_oid: String,
    pub target_tree_oid: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnCheckpoint {
    pub session_id: String,
    pub entry_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_index: Option<usize>,
    pub prompt_preview: String,
    pub tree_oid: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LastRedoState {
    pub redo_tree_oid: String,
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_tree_oid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckpointStore {
    #[serde(default)]
    pub checkpoints: Vec<TurnCheckpoint>,
    #[serde(default)]
    pub last_redo: Option<LastRedoState>,
}

fn sha256_hex(data: &[u8]) -> String {
    use std::fmt::Write;
    sha256_bytes(data)
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(&mut s, "{b:02x}");
            s
        })
}

pub fn project_snapshot_hash(project_dir: &Path) -> String {
    let canonical = normalize_project_path(project_dir);
    sha256_hex(canonical.to_string_lossy().as_bytes())[..16].to_string()
}

pub fn snapshot_dir_for_project(project_dir: &Path) -> PathBuf {
    default_verity_home()
        .join("snapshots")
        .join(project_snapshot_hash(project_dir))
}

pub fn shadow_git_dir_for_project(project_dir: &Path) -> PathBuf {
    snapshot_dir_for_project(project_dir).join("git")
}

pub fn checkpoints_path_for_project(project_dir: &Path) -> PathBuf {
    snapshot_dir_for_project(project_dir).join("checkpoints.json")
}

fn validate_tree_oid(oid: &str) -> Result<String, String> {
    let trimmed = oid.trim();
    let lowered = trimmed.to_ascii_lowercase();
    CommitOid::parse(&lowered)
        .map(|parsed| parsed.as_str().to_string())
        .map_err(|_| format!("invalid git tree OID: '{trimmed}'"))
}

fn validate_rel_path(rel_path: &str) -> Result<PathBuf, String> {
    let parsed = RelPath::parse(rel_path)
        .map_err(|e| format!("refusing unsafe path in snapshot '{rel_path}': {e}"))?;
    Ok(PathBuf::from(parsed.as_str()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::env;

    pub(crate) static TEST_ENV_LOCK: Mutex<()> = Mutex::new(());

    pub(crate) struct TestEnv {
        pub(crate) root: PathBuf,
        pub(crate) project: PathBuf,
        prev_vh: Option<String>,
        _lock: std::sync::MutexGuard<'static, ()>,
    }

    impl TestEnv {
        pub(crate) fn new(prefix: &str, init_git: bool) -> Self {
            let lock = TEST_ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            let root = crate::fs_util::unique_temp_dir(&format!("snap-{prefix}"));
            let (home, project) = (root.join("home"), root.join("project"));
            fs::create_dir_all(&home).unwrap();
            fs::create_dir_all(&project).unwrap();
            let prev_vh = env::var("VERITY_HOME").ok();
            env::set_var("VERITY_HOME", &home);
            if init_git {
                run_git(None, None, &["init", project.to_str().unwrap()]).unwrap();
            }
            Self {
                root,
                project,
                prev_vh,
                _lock: lock,
            }
        }
        fn path(&self, rel: &str) -> PathBuf {
            self.project.join(rel)
        }
        pub(crate) fn write(&self, rel: &str, content: &str) {
            let full = self.path(rel);
            if let Some(p) = full.parent() {
                fs::create_dir_all(p).unwrap();
            }
            fs::write(full, content).unwrap();
        }
        fn read(&self, rel: &str) -> String {
            fs::read_to_string(self.path(rel)).unwrap()
        }
        fn rm(&self, rel: &str) {
            let full = self.path(rel);
            if full.is_dir() {
                fs::remove_dir_all(full).unwrap();
            } else {
                fs::remove_file(full).unwrap();
            }
        }
        pub(crate) fn capture(&self) -> String {
            capture_snapshot(&self.project).unwrap()
        }
        fn revert(&self, oid: &str) -> Result<TargetedRevertOutcome, String> {
            revert_to_snapshot(&self.project, oid)
        }
        fn redo(&self, o: &TargetedRevertOutcome) -> Result<Vec<String>, String> {
            redo_targeted_revert(&self.project, &o.redo_tree_oid, &o.reverted_files)
        }
    }

    impl Drop for TestEnv {
        fn drop(&mut self) {
            match &self.prev_vh {
                Some(v) => env::set_var("VERITY_HOME", v),
                None => env::remove_var("VERITY_HOME"),
            }
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[derive(Debug, Deserialize, Serialize)]
    pub(crate) struct RestoreObservation(
        pub(crate) String,
        pub(crate) [String; 2],
        pub(crate) String,
        pub(crate) String,
        pub(crate) bool,
    );

    pub(crate) fn observe_restore(
        project: &Path,
        event: &str,
        session: &str,
    ) -> RestoreObservation {
        let read = |path| match fs::read_to_string(project.join(path)) {
            Ok(content) => content.trim().to_owned(),
            Err(err) if err.kind() == ErrorKind::NotFound => "Missing".into(),
            Err(err) => panic!("failed to read {path}: {err}"),
        };
        RestoreObservation(
            event.into(),
            [read("a.txt"), read("z.txt")],
            read("sibling.txt"),
            session.into(),
            load_checkpoint_store(project).unwrap().last_redo.is_some(),
        )
    }

    pub(crate) fn print_restore_trace(case: &str, steps: &[RestoreObservation]) {
        println!(
            "VERITY_RESTORE_TRACE {}",
            serde_json::to_string(&(case, steps)).unwrap()
        );
    }

    pub(crate) fn with_checkpoint_write_blocked<T>(project: &Path, run: impl FnOnce() -> T) -> T {
        let seq = CHECKPOINT_TMP_COUNTER.load(Ordering::Relaxed);
        let tmp = checkpoints_path_for_project(project)
            .with_extension(format!("json.tmp.{}.{seq}", std::process::id()));
        fs::create_dir(&tmp).unwrap();
        let result = run();
        fs::remove_dir(tmp).unwrap();
        result
    }

    static RESTORE_CRASH: Mutex<Option<(&str, usize)>> = Mutex::new(None);

    pub(super) fn restore_boundary(boundary: &str) {
        if let Some((phase, remaining)) = RESTORE_CRASH.lock().unwrap().as_mut() {
            if *phase == boundary {
                if *remaining == 0 {
                    std::process::exit(86);
                }
                *remaining -= 1;
            }
        }
    }

    #[test]
    fn restore_child_process() {
        let Some(project) = env::var_os("VERITY_TEST_RESTORE_PROJECT") else {
            return;
        };
        let project = Path::new(&project);
        let phase = match env::var("VERITY_TEST_RESTORE_PHASE").unwrap().as_str() {
            "prepared" => "prepared",
            "staging" => "staging",
            "before" => "before",
            "after" => "after",
            phase => panic!("unknown restore boundary {phase}"),
        };
        let count = env::var("VERITY_TEST_RESTORE_COUNT")
            .unwrap()
            .parse()
            .unwrap();
        *RESTORE_CRASH.lock().unwrap() = Some((phase, count));
        match env::var("VERITY_TEST_RESTORE_OPERATION").unwrap().as_str() {
            "revert" => {
                revert_to_snapshot(project, &env::var("VERITY_TEST_RESTORE_TREE").unwrap())
                    .unwrap();
            }
            "redo" => {
                redo_last_revert(project, Some("Child")).unwrap();
            }
            "reopen" => {
                load_checkpoint_store(project).unwrap();
            }
            other => panic!("unknown restore operation {other}"),
        }
    }

    pub(crate) fn interrupt_restore(
        env: &TestEnv,
        operation: &str,
        tree: &str,
        phase: &str,
        count: usize,
    ) {
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "snapshots::tests::restore_child_process"])
            .env("VERITY_TEST_RESTORE_PROJECT", &env.project)
            .env("VERITY_TEST_RESTORE_OPERATION", operation)
            .env("VERITY_TEST_RESTORE_TREE", tree)
            .env("VERITY_TEST_RESTORE_PHASE", phase)
            .env("VERITY_TEST_RESTORE_COUNT", count.to_string())
            .output()
            .unwrap();
        assert_eq!(
            child.status.code(),
            Some(86),
            "{operation}/{phase}/{count}: {}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr),
        );
    }

    #[test]
    fn restore_replaces_and_removes_readonly_files() {
        for remove in [false, true] {
            let env = TestEnv::new("restore-readonly", false);
            if !remove {
                env.write("a.txt", "checkpoint");
            }
            let checkpoint = env.capture();
            env.write("a.txt", "before");
            let file = env.path("a.txt");
            let mut perms = fs::metadata(&file).unwrap().permissions();
            perms.set_readonly(true);
            fs::set_permissions(&file, perms).unwrap();

            env.revert(&checkpoint).unwrap();
            if remove {
                assert!(!file.exists());
            } else {
                assert_eq!(env.read("a.txt"), "checkpoint");
            }
        }
    }

    #[test]
    fn restore_and_redo_recover_at_every_project_mutation() {
        let env = TestEnv::new("restore-crash-boundaries", false);
        env.write(".gitignore", "*.ignored\n");
        env.write("a.txt", "old a");
        env.write("z.txt", "old z");
        env.write("shape", "old shape");
        env.write("shared/untouched", "untouched");
        env.write("shared/local.ignored", "local");
        let checkpoint = env.capture();
        let untouched_mtime = fs::metadata(env.path("shared/untouched"))
            .unwrap()
            .modified()
            .unwrap();
        env.rm("shape");
        env.write("a.txt", "new a");
        env.write("z.txt", "new z");
        env.write("shape/a/leaf", "new shape");
        env.write("shared/removed", "new sibling");
        let before = env.capture();
        let files = vec![
            "a.txt".into(),
            "shape".into(),
            "shape/a/leaf".into(),
            "shared/removed".into(),
            "z.txt".into(),
        ];

        for (phase, count) in [("prepared", 0)]
            .into_iter()
            .chain((0..5).flat_map(|count| [("before", count), ("after", count)]))
        {
            interrupt_restore(&env, "revert", &checkpoint, phase, count);
            assert!(load_checkpoint_store(&env.project)
                .unwrap()
                .last_redo
                .is_none());
            assert_eq!(env.capture(), checkpoint);
            save_last_redo(
                &env.project,
                before.clone(),
                files.clone(),
                checkpoint.clone(),
                "Child",
            )
            .unwrap();

            let (redo_phase, redo_count) = if phase == "prepared" {
                ("before", 0)
            } else {
                (phase, count)
            };
            interrupt_restore(&env, "redo", "", redo_phase, redo_count);
            assert_eq!(env.capture(), before);
            assert!(redo_last_revert(&env.project, Some("Child"))
                .unwrap_err()
                .contains("stale redo"));
            assert_eq!(env.read("shared/local.ignored"), "local");
            assert_eq!(
                fs::metadata(env.path("shared/untouched"))
                    .unwrap()
                    .modified()
                    .unwrap(),
                untouched_mtime
            );

            let mut store = load_checkpoint_store(&env.project).unwrap();
            store.last_redo = None;
            save_checkpoint_store(&env.project, &store).unwrap();
        }
    }

    #[test]
    fn recovery_refuses_edits_and_corrupt_journals_without_more_writes() {
        let env = TestEnv::new("restore-crash-conflict", false);
        env.write(".gitignore", "*.ignored\n");
        env.write("a.txt", "old a");
        env.write("shape", "old shape");
        env.write("z.txt", "old z");
        let checkpoint = env.capture();
        env.rm("shape");
        env.write("shape/leaf", "new shape");
        env.write("a.txt", "new a");
        env.write("z.txt", "new z");

        interrupt_restore(&env, "revert", &checkpoint, "after", 0);
        env.write("shape/local.ignored", "new ignored");
        assert!(load_checkpoint_store(&env.project)
            .unwrap_err()
            .contains("ignored or unrelated"));
        assert_eq!(env.read("shape/local.ignored"), "new ignored");
        assert_eq!(env.read("a.txt"), "new a");
        env.rm("shape/local.ignored");

        env.write(".gitignore", "*.ignored\nz.txt\n");
        assert!(load_checkpoint_store(&env.project)
            .unwrap_err()
            .contains("is now ignored by Git"));
        assert_eq!(env.read("a.txt"), "new a");
        assert_eq!(env.read("z.txt"), "new z");
        env.write(".gitignore", "*.ignored\n");

        env.write("z.txt", "user edit");
        assert!(env
            .revert(&checkpoint)
            .unwrap_err()
            .contains("conflicts with changes at 'z.txt'"));
        assert_eq!(env.read("a.txt"), "new a");
        assert_eq!(env.read("z.txt"), "user edit");

        let journal = RestoreJournal::path(&shadow_git_dir_for_project(&env.project));
        let mut corrupt = fs::read(&journal).unwrap();
        corrupt.pop();
        corrupt.push(b' ');
        fs::write(&journal, &corrupt).unwrap();
        assert!(capture_snapshot(&env.project)
            .unwrap_err()
            .contains("invalid restore journal checksum"));
        assert_eq!(fs::read(&journal).unwrap(), corrupt);
        assert_eq!(env.read("a.txt"), "new a");
        assert_eq!(env.read("z.txt"), "user edit");

        assert!(discard_interrupted_restore(&env.project).unwrap());
        assert!(!discard_interrupted_restore(&env.project).unwrap());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            env.write("script.sh", "#!/bin/sh\n");
            fs::set_permissions(env.path("script.sh"), fs::Permissions::from_mode(0o740)).unwrap();
            let mode_cp = env.capture();
            fs::set_permissions(env.path("script.sh"), fs::Permissions::from_mode(0o641)).unwrap();
            interrupt_restore(&env, "revert", &mode_cp, "before", 0);
            load_checkpoint_store(&env.project).unwrap();
            assert_ne!(
                fs::metadata(env.path("script.sh"))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o100,
                0
            );
        }
        assert!(!journal.exists());
    }

    #[test]
    fn recovery_succeeds_after_crash_during_staging_with_fresh_stage_dir() {
        let env = TestEnv::new("restore-crash-staging", false);
        env.write("a.txt", "old a");
        env.write("z.txt", "old z");
        let checkpoint = env.capture();
        env.write("a.txt", "new a");
        env.write("z.txt", "new z");
        interrupt_restore(&env, "revert", &checkpoint, "staging", 0);

        for entry in fs::read_dir(&env.project).unwrap() {
            let name = entry.unwrap().file_name().to_string_lossy().into_owned();
            assert!(!name.starts_with(".verity-restore-"), "unexpected {name}");
        }

        load_checkpoint_store(&env.project).unwrap();
        assert_eq!([env.read("a.txt"), env.read("z.txt")], ["old a", "old z"]);
    }

    #[test]
    fn recovery_preserves_a_new_ignored_sibling_during_optional_prune() {
        let env = TestEnv::new("restore-crash-sibling", false);
        env.write(".gitignore", "*.ignored\n");
        env.write("z.txt", "old");
        let checkpoint = env.capture();
        env.write("shared/removed.txt", "new");
        env.write("z.txt", "new");
        interrupt_restore(&env, "revert", &checkpoint, "before", 1);
        env.write("shared/local.ignored", "created while stopped");

        assert_eq!(env.capture(), checkpoint);
        assert_eq!(env.read("shared/local.ignored"), "created while stopped");
    }

    #[test]
    fn recovery_refuses_an_edit_to_the_already_written_file() {
        let env = TestEnv::new("restore-crash-written-edit", false);
        env.write("a.txt", "old a");
        env.write("z.txt", "old z");
        let checkpoint = env.capture();
        env.write("a.txt", "new a");
        env.write("z.txt", "new z");
        interrupt_restore(&env, "revert", &checkpoint, "after", 0);
        env.write("a.txt", "user edit");

        assert!(load_checkpoint_store(&env.project)
            .unwrap_err()
            .contains("conflicts with changes at 'a.txt'"));
        assert_eq!(env.read("a.txt"), "user edit");
        assert_eq!(env.read("z.txt"), "new z");
    }

    #[cfg(unix)]
    #[test]
    fn recovery_refuses_an_ancestor_replaced_by_a_symlink() {
        let env = TestEnv::new("restore-crash-symlink", false);
        env.write("a.txt", "old a");
        env.write("shape/leaf", "old leaf");
        let checkpoint = env.capture();
        env.write("a.txt", "new a");
        env.write("shape/leaf", "new leaf");
        interrupt_restore(&env, "revert", &checkpoint, "after", 0);

        let outside = env.root.join("outside");
        fs::rename(env.path("shape"), &outside).unwrap();
        std::os::unix::fs::symlink(&outside, env.path("shape")).unwrap();
        assert!(load_checkpoint_store(&env.project)
            .unwrap_err()
            .contains("conflicts with changes at 'shape'"));
        assert_eq!(
            fs::read_to_string(outside.join("leaf")).unwrap(),
            "new leaf"
        );
    }

    #[test]
    fn restore_model_snapshot_boundaries() {
        let env = TestEnv::new("restore-model-files", true);
        env.write("a.txt", "Checkpoint\n");
        env.write("z.txt", "Checkpoint\n");
        env.write("sibling.txt", "Before\n");
        env.write(".gitattributes", "z.txt filter=verity-test\n");
        let target = env.capture();
        env.write("a.txt", "Before\n");
        env.write("z.txt", "Before\n");

        env.write(".gitignore", "z.txt\n");
        let refusal = env.revert(&target).unwrap_err();
        assert!(refusal.contains("preflight collision"), "{refusal}");
        assert_eq!(env.read("a.txt"), "Before\n");
        assert_eq!(env.read("z.txt"), "Before\n");
        print_restore_trace(
            "preflight",
            &[observe_restore(&env.project, "PreflightRefused", "Parent")],
        );
        env.rm(".gitignore");

        let shadow = shadow_git_dir_for_project(&env.project);
        for (key, value) in [
            ("filter.verity-test.clean", "cat"),
            ("filter.verity-test.smudge", "exit 1"),
            ("filter.verity-test.required", "true"),
        ] {
            run_git(Some(&shadow), Some(&env.project), &["config", key, value]).unwrap();
        }
        let failure = env.revert(&target).unwrap_err();
        assert!(failure.contains("smudge filter"), "{failure}");
        assert_eq!(env.read("a.txt"), "Before\n");
        assert_eq!(env.read("z.txt"), "Before\n");
        assert!(load_checkpoint_store(&env.project)
            .unwrap_err()
            .contains("smudge filter"));
        let persisted: CheckpointStore = read_json_or_default(
            &checkpoints_path_for_project(&env.project),
            "checkpoints file",
        )
        .unwrap();
        print_restore_trace(
            "partial_apply",
            &[RestoreObservation(
                "ApplyFailed".into(),
                [
                    env.read("a.txt").trim().into(),
                    env.read("z.txt").trim().into(),
                ],
                env.read("sibling.txt").trim().into(),
                "Parent".into(),
                persisted.last_redo.is_some(),
            )],
        );
        run_git(
            Some(&shadow),
            Some(&env.project),
            &["config", "filter.verity-test.smudge", "cat"],
        )
        .unwrap();
        load_checkpoint_store(&env.project).unwrap();
        assert_eq!(env.read("z.txt"), "Checkpoint\n");
    }

    #[test]
    fn snapshots_belong_to_the_canonical_project() {
        let env = TestEnv::new("project-isolation", false);
        let sibling = env.root.join("sibling");
        fs::create_dir(&sibling).unwrap();
        fs::write(sibling.join("notes.txt"), "other project").unwrap();
        env.write("notes.txt", "original");
        let tree = env.capture();
        assert_eq!(capture_snapshot(&env.project.join(".")).unwrap(), tree);
        capture_snapshot(&sibling).unwrap();

        assert!(revert_to_snapshot(&sibling, &tree).is_err());
        assert_eq!(
            fs::read_to_string(sibling.join("notes.txt")).unwrap(),
            "other project"
        );

        env.write("notes.txt", "changed");
        revert_to_snapshot(&env.project.join("."), &tree).unwrap();
        assert_eq!(env.read("notes.txt"), "original");
    }

    fn quarantined_checkpoints(cp_path: &Path) -> Vec<PathBuf> {
        fs::read_dir(cp_path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("checkpoints.corrupt.") && n.ends_with(".json"))
            })
            .collect()
    }

    #[test]
    fn targeted_revert_restores_modified_deletes_new_and_preserves_untouched_mtime() {
        let env = TestEnv::new("revert", false);
        env.write("untouched.txt", "never changed\n");
        env.write("src/app.rs", "fn main() { println!(\"v1\"); }\n");
        env.write("keep_me.txt", "important data\n");
        let mtime_before = fs::metadata(env.path("untouched.txt"))
            .unwrap()
            .modified()
            .unwrap();

        let snap1 = env.capture();
        assert_eq!(snap1.len(), 40);
        assert!(!env.path(".git").exists());
        assert!(shadow_git_dir_for_project(&env.project)
            .join("HEAD")
            .exists());

        thread::sleep(Duration::from_millis(30));
        assert!(env.revert(&snap1).unwrap().reverted_files.is_empty());
        assert_eq!(
            mtime_before,
            fs::metadata(env.path("untouched.txt"))
                .unwrap()
                .modified()
                .unwrap()
        );
        let missing_oid = "a".repeat(40);
        assert!(redo_targeted_revert_checked(&env.project, &missing_oid, &[], None).is_err());

        env.write("src/app.rs", "fn main() { println!(\"v2-broken\"); }\n");
        env.rm("keep_me.txt");
        env.write("generated/extra.txt", "unwanted file\n");

        let outcome = env.revert(&snap1).unwrap();
        assert_eq!(outcome.target_tree_oid, snap1);
        assert_ne!(outcome.redo_tree_oid, snap1);
        assert!(outcome.reverted_files.contains(&"src/app.rs".into()));
        assert!(outcome.reverted_files.contains(&"keep_me.txt".into()));
        assert!(outcome
            .reverted_files
            .contains(&"generated/extra.txt".into()));
        assert!(!outcome.reverted_files.contains(&"untouched.txt".into()));

        assert_eq!(env.read("src/app.rs"), "fn main() { println!(\"v1\"); }\n");
        assert_eq!(env.read("keep_me.txt"), "important data\n");
        assert!(!env.path("generated").exists());
        assert_eq!(
            mtime_before,
            fs::metadata(env.path("untouched.txt"))
                .unwrap()
                .modified()
                .unwrap()
        );

        thread::sleep(Duration::from_millis(30));
        assert_eq!(
            env.redo(&outcome).unwrap().len(),
            outcome.reverted_files.len()
        );
        assert_eq!(
            env.read("src/app.rs"),
            "fn main() { println!(\"v2-broken\"); }\n"
        );
        assert!(!env.path("keep_me.txt").exists());
        assert_eq!(env.read("generated/extra.txt"), "unwanted file\n");
        assert_eq!(
            mtime_before,
            fs::metadata(env.path("untouched.txt"))
                .unwrap()
                .modified()
                .unwrap()
        );
        assert!(!env.path(".git").exists());
    }

    #[test]
    fn revert_and_redo_preserve_sibling_ignored_files_and_handle_dir_to_file_transition() {
        let env = TestEnv::new("sib-ign", true);
        env.write(".gitignore", "*.ignored\n");
        env.write("shape/keep.txt", "v1");
        env.write("shape/local.ignored", "stay safe");
        fs::create_dir(env.path("shape/local-empty")).unwrap();
        env.write("file_to_dir", "original file");
        let snap1 = env.capture();

        env.write("shape/keep.txt", "v2");
        env.write("shape/added.txt", "extra");
        env.rm("file_to_dir");
        env.write("file_to_dir/visible.txt", "dir file");
        let outcome = env.revert(&snap1).unwrap();
        assert_eq!(env.read("shape/keep.txt"), "v1");
        assert!(!env.path("shape/added.txt").exists());
        assert_eq!(env.read("shape/local.ignored"), "stay safe");
        assert!(env.path("shape/local-empty").is_dir());
        assert_eq!(env.read("file_to_dir"), "original file");

        env.redo(&outcome).unwrap();
        assert_eq!(env.read("shape/keep.txt"), "v2");
        assert_eq!(env.read("shape/added.txt"), "extra");
        assert_eq!(env.read("shape/local.ignored"), "stay safe");
        assert!(env.path("shape/local-empty").is_dir());
        assert_eq!(env.read("file_to_dir/visible.txt"), "dir file");
    }

    #[test]
    fn revert_refuses_ignored_and_dir_to_file_collisions() {
        #[derive(Default)]
        struct Case {
            prefix: &'static str,
            initial: &'static [(&'static str, &'static str)],
            rm_before_snap2: Option<&'static str>,
            rm_after_snap: Option<&'static str>,
            after_writes: &'static [(&'static str, &'static str)],
            after_dir: Option<&'static str>,
            err: &'static str,
            expect_files: &'static [(&'static str, &'static str)],
            expect_dir: Option<&'static str>,
        }

        let cases = [
            Case {
                prefix: "rev-anc-ign",
                initial: &[("shape/visible.txt", "v1")],
                rm_before_snap2: Some("shape"),
                after_writes: &[
                    (".gitignore", "shape\n"),
                    ("shape", "ignored file blocking dir"),
                ],
                err: "preflight collision",
                expect_files: &[("shape", "ignored file blocking dir")],
                ..Default::default()
            },
            Case {
                prefix: "rev-exact-ign",
                initial: &[("secret.env", "tracked-v1")],
                rm_before_snap2: Some("secret.env"),
                after_writes: &[
                    (".gitignore", "secret.env\n"),
                    ("secret.env", "local-secret-do-not-overwrite"),
                ],
                err: "preflight collision",
                expect_files: &[("secret.env", "local-secret-do-not-overwrite")],
                ..Default::default()
            },
            Case {
                prefix: "rev-reign",
                initial: &[("secret.env", "tracked-v1")],
                after_writes: &[
                    (".gitignore", "secret.env\n"),
                    ("secret.env", "local-secret-edited"),
                ],
                err: "preflight collision",
                expect_files: &[("secret.env", "local-secret-edited")],
                ..Default::default()
            },
            Case {
                prefix: "rev-nested-ign",
                initial: &[(".gitignore", "*.ignored\n"), ("shape", "original file")],
                rm_after_snap: Some("shape"),
                after_writes: &[
                    ("shape/visible.txt", "current file"),
                    ("shape/local.ignored", "keep local ignored"),
                    ("shape/nested/deep.ignored", "keep deep ignored"),
                ],
                err: "preflight collision",
                expect_files: &[
                    ("shape/visible.txt", "current file"),
                    ("shape/local.ignored", "keep local ignored"),
                    ("shape/nested/deep.ignored", "keep deep ignored"),
                ],
                expect_dir: Some("shape"),
                ..Default::default()
            },
            Case {
                prefix: "shape-empty-sub",
                initial: &[("shape", "original file")],
                rm_after_snap: Some("shape"),
                after_writes: &[("shape/visible.txt", "dir file")],
                after_dir: Some("shape/empty_sub"),
                err: "empty directory",
                expect_files: &[("shape/visible.txt", "dir file")],
                expect_dir: Some("shape/empty_sub"),
                ..Default::default()
            },
        ];

        for case in cases {
            let env = TestEnv::new(case.prefix, true);
            env.write("aaa.txt", "before");
            for &(path, content) in case.initial {
                env.write(path, content);
            }
            let snap1 = env.capture();
            if let Some(rm_path) = case.rm_before_snap2 {
                env.rm(rm_path);
                let _snap2 = env.capture();
            }
            if let Some(rm_path) = case.rm_after_snap {
                env.rm(rm_path);
            }
            env.write("aaa.txt", "after");
            for &(path, content) in case.after_writes {
                env.write(path, content);
            }
            if let Some(dir) = case.after_dir {
                fs::create_dir_all(env.path(dir)).unwrap();
            }

            let err = env.revert(&snap1).unwrap_err();
            assert!(err.contains(case.err), "{}: {err}", case.prefix);
            assert_eq!(env.read("aaa.txt"), "after", "{}", case.prefix);
            for &(path, expected) in case.expect_files {
                assert_eq!(env.read(path), expected, "{}: {path}", case.prefix);
            }
            if let Some(dir) = case.expect_dir {
                assert!(env.path(dir).is_dir(), "{}: {dir}", case.prefix);
            }
        }
    }

    #[test]
    fn redo_refuses_ignored_and_unrelated_file_collisions() {
        struct Case {
            prefix: &'static str,
            initial: &'static [(&'static str, &'static str)],
            rm_before_revert: &'static str,
            write_before_revert: &'static [(&'static str, &'static str)],
            write_after_revert: &'static [(&'static str, &'static str)],
            expect_files: &'static [(&'static str, &'static str)],
        }

        let cases = [
            Case {
                prefix: "redo-coll",
                initial: &[
                    (".gitignore", "*.ignored\n"),
                    ("shape/visible.txt", "original dir file"),
                ],
                rm_before_revert: "shape",
                write_before_revert: &[("shape", "current file")],
                write_after_revert: &[
                    ("shape/local.ignored", "keep ignored"),
                    ("shape/unrelated.txt", "keep unrelated"),
                ],
                expect_files: &[
                    ("shape/visible.txt", "original dir file"),
                    ("shape/local.ignored", "keep ignored"),
                    ("shape/unrelated.txt", "keep unrelated"),
                ],
            },
            Case {
                prefix: "redo-ign-rm",
                initial: &[("temp.dat", "tracked-v1")],
                rm_before_revert: "temp.dat",
                write_before_revert: &[],
                write_after_revert: &[
                    (".gitignore", "temp.dat\n"),
                    ("temp.dat", "local-ignored-keep"),
                ],
                expect_files: &[("temp.dat", "local-ignored-keep")],
            },
        ];

        for case in cases {
            let env = TestEnv::new(case.prefix, true);
            env.write("aaa.txt", "before");
            for &(path, content) in case.initial {
                env.write(path, content);
            }
            let snap1 = env.capture();
            env.write("aaa.txt", "after");
            env.rm(case.rm_before_revert);
            for &(path, content) in case.write_before_revert {
                env.write(path, content);
            }
            let outcome = env.revert(&snap1).unwrap();
            for &(path, content) in case.write_after_revert {
                env.write(path, content);
            }

            let err = env.redo(&outcome).unwrap_err();
            assert!(
                err.contains("preflight collision"),
                "{}: {err}",
                case.prefix
            );
            assert_eq!(env.read("aaa.txt"), "before", "{}", case.prefix);
            for &(path, expected) in case.expect_files {
                assert_eq!(env.read(path), expected, "{}: {path}", case.prefix);
            }
        }
    }

    #[test]
    fn redo_last_revert_enforces_session_ownership_and_refuses_stale_affected_paths() {
        let env = TestEnv::new("redo-stale", false);
        env.write("affected.txt", "v1");
        env.write("unrelated.txt", "u1");
        let snap1 = env.capture();
        env.write("affected.txt", "v2");
        let outcome = env.revert(&snap1).unwrap();
        save_last_redo(
            &env.project,
            outcome.redo_tree_oid.clone(),
            outcome.reverted_files.clone(),
            outcome.target_tree_oid.clone(),
            "sess-a",
        )
        .unwrap();

        for caller in [None, Some(""), Some("default-session"), Some("sess-b")] {
            assert!(redo_last_revert(&env.project, caller)
                .unwrap_err()
                .contains("refusing redo"));
        }

        env.write("affected.txt", "v3-later");
        assert!(redo_last_revert(&env.project, Some("sess-a"))
            .unwrap_err()
            .contains("stale redo"));
        assert_eq!(env.read("affected.txt"), "v3-later");
        assert!(load_checkpoint_store(&env.project)
            .unwrap()
            .last_redo
            .is_some());

        env.write("affected.txt", "v1");
        env.write("unrelated.txt", "u2-unrelated");
        assert_eq!(
            redo_last_revert(&env.project, Some("sess-a")).unwrap(),
            vec!["affected.txt".to_string()]
        );
        assert_eq!(env.read("affected.txt"), "v2");
        assert_eq!(env.read("unrelated.txt"), "u2-unrelated");
        assert!(load_checkpoint_store(&env.project)
            .unwrap()
            .last_redo
            .is_none());
    }

    #[test]
    fn redo_refuses_a_directory_to_file_transition_with_an_empty_subdirectory() {
        let env = TestEnv::new("redo-shape-empty-sub", false);
        env.write("aaa.txt", "before");
        env.write("shape/visible.txt", "dir file");
        let snap1 = env.capture();
        env.write("aaa.txt", "after");
        env.rm("shape");
        env.write("shape", "replacement file");
        let outcome = env.revert(&snap1).unwrap();
        save_last_redo(
            &env.project,
            outcome.redo_tree_oid,
            outcome.reverted_files,
            outcome.target_tree_oid,
            "session-a",
        )
        .unwrap();
        fs::create_dir_all(env.path("shape/nested/empty_sub")).unwrap();

        assert!(redo_last_revert(&env.project, Some("session-a"))
            .unwrap_err()
            .contains("empty directory"));
        assert_eq!(env.read("aaa.txt"), "before");
        assert_eq!(env.read("shape/visible.txt"), "dir file");
        assert!(env.path("shape/nested/empty_sub").is_dir());
        fs::remove_dir(env.path("shape/nested/empty_sub")).unwrap();
        fs::remove_dir(env.path("shape/nested")).unwrap();
        redo_last_revert(&env.project, Some("session-a")).unwrap();
        assert_eq!(env.read("aaa.txt"), "after");
        assert_eq!(env.read("shape"), "replacement file");
    }

    #[test]
    fn clean_git_command_disables_terminal_prompts() {
        let cmd = clean_git_command();
        assert!(cmd
            .get_envs()
            .any(|(k, v)| k == "GIT_TERMINAL_PROMPT" && v == Some(std::ffi::OsStr::new("0"))));
    }

    #[test]
    fn corrupt_checkpoints_store_is_quarantined_on_record_and_revert() {
        use crate::pi_ipc::PiAppState;
        use crate::pi_session::{EventSink, PiSessionConfig};
        use std::sync::Arc;

        let env = TestEnv::new("corrupt-store", false);
        env.write("a.txt", "v1");
        let oid = env.capture();
        let cp_path = checkpoints_path_for_project(&env.project);
        fs::create_dir_all(cp_path.parent().unwrap()).unwrap();
        fs::write(&cp_path, "{not valid json").unwrap();

        let cp = record_turn_checkpoint(
            &env.project,
            "sess-1".into(),
            "e-1".into(),
            Some(0),
            "prompt".into(),
            oid,
        )
        .expect("corrupt store should quarantine and allow recording new checkpoints");
        assert_eq!(cp.entry_id, "e-1");

        let quarantined = quarantined_checkpoints(&cp_path);
        assert_eq!(quarantined.len(), 1);
        assert_eq!(
            fs::read_to_string(&quarantined[0]).unwrap(),
            "{not valid json"
        );
        let reloaded = load_checkpoint_store(&env.project).unwrap();
        assert_eq!(reloaded.checkpoints.len(), 1);
        assert_eq!(reloaded.checkpoints[0].entry_id, "e-1");
        fs::remove_file(&quarantined[0]).unwrap();

        let corrupt = b"{malformed checkpoints";
        fs::write(&cp_path, corrupt).unwrap();
        let script = r#"
const replies = {
  get_state: { id: "original-chat" },
  get_fork_messages: { messages: [{ entryId: "u-1", role: "user", preview: "Hello" }] },
  fork: { id: "forked-chat", messages: [] },
};
require("node:readline").createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, type } = JSON.parse(line);
  console.log(JSON.stringify({ id, type: "response", command: type, success: true, data: replies[type] }));
});
"#;
        let state = PiAppState::with_config(
            env.project.clone(),
            env.root.join("providers.json"),
            PiSessionConfig {
                program: "node".into(),
                args: vec!["-e".into(), script.into()],
                cwd: env.project.clone(),
                env: Vec::new(),
                command_timeout: Duration::from_secs(5),
                no_session: false,
            },
        );
        let sink: EventSink = Arc::new(|_| {});
        let result = state
            .revert_turn_with_sink(sink, "u-1".into(), true, None, None)
            .unwrap();
        assert_eq!(result.session.id, "forked-chat");
        assert!(!result.code_reverted);
        assert_eq!(
            result.code_revert_note.as_deref(),
            Some("No code snapshot was recorded for this turn.")
        );
        assert!(!cp_path.exists());
        let quarantined = quarantined_checkpoints(&cp_path);
        assert_eq!(quarantined.len(), 1);
        assert_eq!(fs::read(&quarantined[0]).unwrap(), corrupt);
        state.shutdown();
    }

    #[test]
    fn session_lineage_persists_across_reloads_and_filters_invalid_edges() {
        let env = TestEnv::new("session-lineage", false);
        assert!(load_session_lineage(&env.project).unwrap().is_empty());

        record_session_lineage_edges(
            &env.project,
            &[
                ("sess-b".into(), "sess-a".into()),
                ("sess-c".into(), "sess-b".into()),
                ("sess-x".into(), "sess-x".into()),
                ("default-session".into(), "sess-a".into()),
                ("".into(), "sess-a".into()),
            ],
        )
        .unwrap();

        let persisted = load_session_lineage(&env.project).unwrap();
        assert_eq!(persisted.len(), 2);
        assert_eq!(persisted.get("sess-b").map(String::as_str), Some("sess-a"));
        assert_eq!(persisted.get("sess-c").map(String::as_str), Some("sess-b"));
        assert!(session_lineage_path_for_project(&env.project).is_file());
    }
}
