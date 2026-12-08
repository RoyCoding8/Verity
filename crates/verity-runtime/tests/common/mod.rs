use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use verity_runtime::git::{commit_worktree_changes, run_git};

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

#[allow(dead_code)]
pub struct TempDir(pub PathBuf);

#[allow(dead_code)]
impl TempDir {
    pub fn new(prefix: &str) -> Self {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = loop {
            let path = std::env::temp_dir().join(format!(
                "{prefix}-{}-{timestamp}-{}",
                std::process::id(),
                NEXT_DIR.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => panic!("create temp dir {}: {error}", path.display()),
            }
        };
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[allow(dead_code)]
pub fn git_ok(dir: &Path, args: &[&str]) -> String {
    let output = run_git(dir, args).unwrap();
    assert!(
        output.status.success(),
        "git {args:?} in {} failed: {}\nstdout: {}\nstderr: {}",
        dir.display(),
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

#[allow(dead_code)]
pub fn init_git_repo(dir: &Path, files: &[(&str, &str)], message: &str) {
    git_ok(dir, &["init", "-b", "main"]);
    git_ok(dir, &["config", "user.name", "Test"]);
    git_ok(dir, &["config", "user.email", "test@local"]);
    for (rel, content) in files {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }
    commit_worktree_changes(dir, message).unwrap();
}

#[allow(dead_code)]
pub fn wait_for(mut ready: impl FnMut() -> bool, timeout: Duration, label: &str) {
    let until = Instant::now() + timeout;
    while !ready() {
        assert!(Instant::now() < until, "timed out waiting for {label}");
        thread::sleep(Duration::from_millis(20));
    }
}
