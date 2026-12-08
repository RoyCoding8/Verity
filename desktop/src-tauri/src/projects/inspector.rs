use crate::pi_ipc::run_blocking;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use crate::pi_ipc::spawn_detached_reaped;
use crate::projects::validate_project_dir;
use serde::{Deserialize, Serialize};
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;
#[cfg(any(target_os = "macos", target_os = "linux", windows))]
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitRepoStatus {
    pub is_git_repo: bool,
    pub branch: Option<String>,
    pub detached: bool,
    pub dirty_count: usize,
    pub staged_count: usize,
    pub untracked_count: usize,
    pub ahead: usize,
    pub behind: usize,
    #[serde(default)]
    pub is_bare: bool,
    #[serde(default)]
    pub has_head_commit: bool,
    #[serde(default)]
    pub is_repo_root: bool,
}

#[cfg(windows)]
fn explorer_target_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(stripped) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{stripped}"))
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

fn launch_file_explorer(dir: &Path) -> Result<(), String> {
    #[cfg(windows)]
    {
        let target = explorer_target_path(dir);
        let mut cmd = Command::new("explorer");
        cmd.arg(&target);
        spawn_detached_reaped(cmd, "failed to open file explorer")
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = Command::new("open");
        cmd.arg(dir);
        spawn_detached_reaped(cmd, "failed to open Finder")
    }
    #[cfg(target_os = "linux")]
    {
        let mut cmd = Command::new("xdg-open");
        cmd.arg(dir);
        spawn_detached_reaped(cmd, "failed to open file manager")
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = dir;
        Err("opening file explorer is not supported on this platform".to_string())
    }
}

pub fn parse_git_status_porcelain_v2(stdout: &str) -> GitRepoStatus {
    let mut status = GitRepoStatus {
        is_git_repo: true,
        ..GitRepoStatus::default()
    };

    for raw_line in stdout.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(oid) = line.strip_prefix("# branch.oid ") {
            let oid = oid.trim();
            status.has_head_commit = !oid.is_empty() && oid != "(initial)";
        } else if let Some(head) = line.strip_prefix("# branch.head ") {
            let head = head.trim();
            if head == "(detached)" {
                status.detached = true;
                status.branch = None;
            } else if !head.is_empty() {
                status.detached = false;
                status.branch = Some(head.to_string());
            }
        } else if let Some(ab) = line.strip_prefix("# branch.ab ") {
            for token in ab.split_whitespace() {
                if let Some(ahead) = token.strip_prefix('+') {
                    if let Ok(n) = ahead.parse::<usize>() {
                        status.ahead = n;
                    }
                } else if let Some(behind) = token.strip_prefix('-') {
                    if let Ok(n) = behind.parse::<usize>() {
                        status.behind = n;
                    }
                }
            }
        } else if line.starts_with("? ") {
            status.untracked_count += 1;
        } else if line.starts_with("1 ") || line.starts_with("2 ") {
            if let Some(xy) = line.split_whitespace().nth(1) {
                let bytes = xy.as_bytes();
                if bytes.len() >= 2 {
                    if bytes[0] != b'.' {
                        status.staged_count += 1;
                    }
                    if bytes[1] != b'.' {
                        status.dirty_count += 1;
                    }
                }
            }
        } else if line.starts_with("u ") {
            status.dirty_count += 1;
        }
    }

    status
}

fn is_bare_git_repo(dir: &Path) -> Result<bool, String> {
    let probe = verity_runtime::git::run_git(dir, &["rev-parse", "--is-bare-repository"])
        .map_err(|e| format!("failed to probe git repository: {e}"))?;
    Ok(probe.status.success() && String::from_utf8_lossy(&probe.stdout).trim() == "true")
}

fn has_git_head_commit(dir: &Path) -> bool {
    verity_runtime::git::run_git(dir, &["rev-parse", "--verify", "HEAD"])
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn is_bare_repo_root(dir: &Path) -> bool {
    verity_runtime::git::run_git(dir, &["rev-parse", "--git-dir"])
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim() == ".")
        .unwrap_or(false)
}

fn is_worktree_repo_root(dir: &Path) -> bool {
    verity_runtime::git::run_git(dir, &["rev-parse", "--show-prefix"])
        .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).trim().is_empty())
        .unwrap_or(false)
}

pub fn read_git_repo_status(project_dir: &Path) -> Result<GitRepoStatus, String> {
    let dir = validate_project_dir(project_dir)?;
    let probe = verity_runtime::git::run_git(&dir, &["rev-parse", "--is-inside-work-tree"])
        .map_err(|e| format!("failed to probe git repository: {e}"))?;

    if !probe.status.success() || String::from_utf8_lossy(&probe.stdout).trim() != "true" {
        if is_bare_git_repo(&dir)? {
            return Ok(GitRepoStatus {
                is_git_repo: true,
                is_bare: true,
                has_head_commit: has_git_head_commit(&dir),
                is_repo_root: is_bare_repo_root(&dir),
                ..GitRepoStatus::default()
            });
        }
        return Ok(GitRepoStatus::default());
    }

    let output = verity_runtime::git::run_git(&dir, &["status", "--porcelain=v2", "--branch"])
        .map_err(|e| format!("failed to read git status: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git status failed: {}", stderr.trim()));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut status = parse_git_status_porcelain_v2(&stdout);
    status.is_repo_root = is_worktree_repo_root(&dir);
    Ok(status)
}

pub fn init_git_repo_at(project_dir: &Path) -> Result<GitRepoStatus, String> {
    let dir = validate_project_dir(project_dir)?;
    if is_bare_git_repo(&dir)? {
        return Err("directory is already a bare git repository".to_string());
    }
    let output = verity_runtime::git::run_git(&dir, &["init"])
        .map_err(|e| format!("failed to run git init: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git init failed: {}", stderr.trim()));
    }
    read_git_repo_status(&dir)
}

#[tauri::command]
pub async fn open_in_file_explorer(project_path: String) -> Result<(), String> {
    run_blocking(move || {
        let dir = validate_project_dir(Path::new(project_path.trim()))?;
        launch_file_explorer(&dir)
    })
    .await
}

#[tauri::command]
pub async fn git_repo_status(project_path: String) -> Result<GitRepoStatus, String> {
    run_blocking(move || read_git_repo_status(Path::new(project_path.trim()))).await
}

#[tauri::command]
pub async fn git_init_repo(project_path: String) -> Result<GitRepoStatus, String> {
    run_blocking(move || init_git_repo_at(Path::new(project_path.trim()))).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs_util::unique_temp_dir;
    use std::fs;

    #[test]
    fn parses_git_status_porcelain_v2_table() {
        let cases = [
            (
                "clean branch with ahead/behind",
                "# branch.oid 1234567890\n# branch.head main\n# branch.upstream origin/main\n# branch.ab +3 -1\n",
                GitRepoStatus {
                    is_git_repo: true,
                    branch: Some("main".to_string()),
                    detached: false,
                    dirty_count: 0,
                    staged_count: 0,
                    untracked_count: 0,
                    ahead: 3,
                    behind: 1,
                    is_bare: false,
                    has_head_commit: true,
                    is_repo_root: false,
                },
            ),
            (
                "detached head with staged, dirty, renamed, unmerged, and untracked",
                concat!(
                    "# branch.oid 1234567890\n",
                    "# branch.head (detached)\n",
                    "1 M. N... 100644 100644 100644 a b staged.rs\n",
                    "1 .M N... 100644 100644 100644 a b dirty.rs\n",
                    "1 MM N... 100644 100644 100644 a b both.rs\n",
                    "2 R. N... 100644 100644 100644 a b R100 new.rs\told.rs\n",
                    "u UU N... 100644 100644 100644 100644 a b c conflict.rs\n",
                    "? untracked-a.txt\n",
                    "? untracked-b.txt\n",
                    "! ignored.log\n",
                ),
                GitRepoStatus {
                    is_git_repo: true,
                    branch: None,
                    detached: true,
                    dirty_count: 3,
                    staged_count: 3,
                    untracked_count: 2,
                    ahead: 0,
                    behind: 0,
                    is_bare: false,
                    has_head_commit: true,
                    is_repo_root: false,
                },
            ),
            (
                "unborn initial branch",
                "# branch.oid (initial)\n# branch.head main\n",
                GitRepoStatus {
                    is_git_repo: true,
                    branch: Some("main".to_string()),
                    detached: false,
                    dirty_count: 0,
                    staged_count: 0,
                    untracked_count: 0,
                    ahead: 0,
                    behind: 0,
                    is_bare: false,
                    has_head_commit: false,
                    is_repo_root: false,
                },
            ),
        ];

        for (label, input, expected) in cases {
            assert_eq!(parse_git_status_porcelain_v2(input), expected, "{label}");
        }
    }

    #[test]
    fn non_git_dir_returns_false_and_git_init_initializes_repo() {
        let dir = unique_temp_dir("git-inspector");
        let before = read_git_repo_status(&dir).unwrap();
        assert_eq!(before, GitRepoStatus::default());
        assert!(!before.is_git_repo);

        fs::write(dir.join("hello.txt"), "hello\n").unwrap();
        let after = init_git_repo_at(&dir).unwrap();
        assert!(after.is_git_repo);
        assert!(!after.detached);
        assert!(!after.is_bare);
        assert!(!after.has_head_commit);
        assert!(after.is_repo_root);
        assert_eq!(after.untracked_count, 1);

        let nested = dir.join("nested");
        fs::create_dir_all(&nested).unwrap();
        let nested_status = read_git_repo_status(&nested).unwrap();
        assert!(nested_status.is_git_repo);
        assert!(!nested_status.is_repo_root);

        let bare = unique_temp_dir("git-inspector-bare");
        assert!(verity_runtime::git::run_git(&bare, &["init", "--bare"])
            .unwrap()
            .status
            .success());
        let bare_status = read_git_repo_status(&bare).unwrap();
        assert!(bare_status.is_git_repo);
        assert!(bare_status.is_bare);
        assert!(!bare_status.has_head_commit);
        assert!(bare_status.is_repo_root);
        assert!(init_git_repo_at(&bare).is_err());
        assert!(!bare.join(".git").exists());

        let _ = fs::remove_dir_all(&bare);
        let _ = fs::remove_dir_all(&dir);
    }
}
