use super::journal::RestoreJournal;
use super::{shadow_git_dir_for_project, validate_rel_path, validate_tree_oid, SNAPSHOT_GIT_LOCK};
use crate::projects::normalize_project_path;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

const SHADOW_GIT_EXCLUDE: &str = ".git/\ntarget/\nnode_modules/\n.worktrees/\ndist/\n";
const GIT_COMMAND_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn clean_git_command() -> Command {
    let mut cmd = Command::new("git");
    cmd.stdin(Stdio::null())
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.ignorecase=false",
            "-c",
            "core.longpaths=true",
        ])
        .env("GIT_TERMINAL_PROMPT", "0");
    for v in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(v);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn run_command_with_timeout(
    mut cmd: Command,
    stdin_bytes: Option<Vec<u8>>,
    desc: &str,
) -> Result<Output, String> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to execute {desc}: {e}"))?;

    let stdin_handle = stdin_bytes.map(|bytes| {
        let mut stdin = child.stdin.take().expect("piped stdin");
        thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        })
    });
    let mut stdout_pipe = child.stdout.take().expect("piped stdout");
    let mut stderr_pipe = child.stderr.take().expect("piped stderr");
    let stdout_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let stderr_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + GIT_COMMAND_TIMEOUT;
    let mut sleep_ms = 2u64;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    // Detach pipe reader/writer threads on timeout: an orphaned grandchild
                    // may still hold inherited pipe descriptors, so joining would deadlock.
                    drop(stdin_handle);
                    drop(stdout_handle);
                    drop(stderr_handle);
                    return Err(format!(
                        "{desc} timed out after {}s",
                        GIT_COMMAND_TIMEOUT.as_secs()
                    ));
                }
                thread::sleep(Duration::from_millis(sleep_ms));
                sleep_ms = (sleep_ms * 2).min(25);
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("failed while waiting for {desc}: {e}"));
            }
        }
    };
    if let Some(h) = stdin_handle {
        let _ = h.join();
    }
    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn git_output_with_stdin(
    shadow_git_dir: Option<&Path>,
    work_tree: Option<&Path>,
    args: &[&str],
    stdin_bytes: Option<Vec<u8>>,
) -> Result<Output, String> {
    let mut cmd = clean_git_command();
    if let Some(d) = shadow_git_dir {
        cmd.arg("--git-dir").arg(d);
    }
    if let Some(w) = work_tree {
        cmd.arg("--work-tree").arg(w);
    }
    cmd.args(args);
    run_command_with_timeout(cmd, stdin_bytes, &format!("git {}", args.join(" ")))
}

fn git_output(
    shadow_git_dir: Option<&Path>,
    work_tree: Option<&Path>,
    args: &[&str],
) -> Result<Output, String> {
    git_output_with_stdin(shadow_git_dir, work_tree, args, None)
}

pub(super) fn run_git_with_stdin(
    shadow_git_dir: Option<&Path>,
    work_tree: Option<&Path>,
    args: &[&str],
    stdin_bytes: Option<Vec<u8>>,
) -> Result<Vec<u8>, String> {
    let out = git_output_with_stdin(shadow_git_dir, work_tree, args, stdin_bytes)?;
    if !out.status.success() {
        return Err(format!(
            "git {} failed (exit {:?}): {}",
            args.join(" "),
            out.status.code(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

pub(super) fn run_git(
    shadow_git_dir: Option<&Path>,
    work_tree: Option<&Path>,
    args: &[&str],
) -> Result<Vec<u8>, String> {
    run_git_with_stdin(shadow_git_dir, work_tree, args, None)
}

pub(super) fn ensure_shadow_git_dir(project_dir: &Path) -> Result<(PathBuf, PathBuf), String> {
    if !project_dir.is_dir() {
        return Err(format!(
            "project directory does not exist or is not a directory: {}",
            project_dir.display()
        ));
    }
    let canonical = normalize_project_path(project_dir);
    let shadow = shadow_git_dir_for_project(&canonical);
    if !shadow.join("HEAD").exists() {
        fs::create_dir_all(&shadow).map_err(|e| {
            format!(
                "failed to create shadow git directory {}: {e}",
                shadow.display()
            )
        })?;
        let mut cmd = clean_git_command();
        cmd.args(["init", "--bare"]).arg(&shadow);
        let out = run_command_with_timeout(cmd, None, "git init --bare")?;
        if !out.status.success() {
            return Err(format!(
                "git init --bare failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    RestoreJournal::recover(&canonical, &shadow)?;
    let info = shadow.join("info");
    fs::create_dir_all(&info)
        .map_err(|e| format!("failed to create shadow git info directory: {e}"))?;
    fs::write(info.join("exclude"), SHADOW_GIT_EXCLUDE)
        .map_err(|e| format!("failed to write shadow git exclude file: {e}"))?;
    Ok((canonical, shadow))
}

fn git_add_skipped_path_warning(stderr: &str) -> Option<&str> {
    stderr.lines().map(str::trim).find(|line| {
        if line.is_empty() {
            return false;
        }
        let lower = line.to_ascii_lowercase();
        lower.contains("filename too long")
            || lower.contains("unable to stat")
            || lower.contains("failed to insert into database")
            || lower.contains("unable to index")
            || (lower.starts_with("warning:")
                && (lower.contains("could not open")
                    || lower.contains("permission denied")
                    || lower.contains("not a regular file")))
    })
}

pub(super) fn capture_snapshot_in(project: &Path, shadow: &Path) -> Result<String, String> {
    #[cfg(windows)]
    {
        // Rebuild the shadow index from disk on Windows so case-only renames
        // (e.g. `Foo.txt` -> `foo.txt`) are captured with exact on-disk casing
        // instead of keeping stale index entries.
        run_git(Some(shadow), None, &["read-tree", "--empty"])?;
    }
    let out = git_output(Some(shadow), Some(project), &["add", "-A"])?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    if !out.status.success() {
        return Err(format!(
            "git add -A failed (exit {:?}): {}",
            out.status.code(),
            stderr.trim()
        ));
    }
    if let Some(skipped_line) = git_add_skipped_path_warning(&stderr) {
        return Err(format!(
            "snapshot incomplete: git add -A skipped path(s): {skipped_line}"
        ));
    }
    validate_tree_oid(&String::from_utf8_lossy(&run_git(
        Some(shadow),
        None,
        &["write-tree"],
    )?))
}

pub fn capture_snapshot(project_dir: &Path) -> Result<String, String> {
    let _guard = SNAPSHOT_GIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let (project, shadow) = ensure_shadow_git_dir(project_dir)?;
    capture_snapshot_in(&project, &shadow)
}

pub(super) fn verify_tree_exists(shadow: &Path, tree_oid: &str) -> Result<(), String> {
    let out = run_git(Some(shadow), None, &["cat-file", "-t", tree_oid])?;
    let kind = String::from_utf8_lossy(&out);
    if kind.trim() != "tree" {
        return Err(format!(
            "snapshot object {tree_oid} is '{}' rather than a git tree",
            kind.trim()
        ));
    }
    Ok(())
}

pub(super) fn list_tree_entries(
    shadow: &Path,
    tree_oid: &str,
) -> Result<HashMap<String, String>, String> {
    let raw = run_git(Some(shadow), None, &["ls-tree", "-r", "-z", tree_oid])?;
    let mut entries = HashMap::new();
    for rec in raw.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let tab = rec
            .iter()
            .position(|&b| b == b'\t')
            .ok_or("malformed git ls-tree -z output")?;
        let header = std::str::from_utf8(&rec[..tab])
            .map_err(|e| format!("non-utf8 ls-tree header: {e}"))?;
        let path = std::str::from_utf8(&rec[tab + 1..])
            .map_err(|e| format!("non-utf8 ls-tree path: {e}"))?;
        validate_rel_path(path)?;
        let kind = header
            .split_whitespace()
            .nth(1)
            .ok_or("malformed git ls-tree -z header")?;
        entries.insert(path.to_string(), kind.to_string());
    }
    Ok(entries)
}

pub(super) fn diff_trees(
    shadow: &Path,
    old_oid: &str,
    new_oid: &str,
) -> Result<Vec<(String, String)>, String> {
    let raw = run_git(
        Some(shadow),
        None,
        &[
            "diff-tree",
            "--no-renames",
            "-r",
            "--name-status",
            "-z",
            old_oid,
            new_oid,
        ],
    )?;
    let mut parts = raw.split(|&b| b == 0);
    let mut out = Vec::new();
    while let Some(st) = parts.next() {
        if st.is_empty() {
            continue;
        }
        let p = parts
            .next()
            .ok_or("malformed git diff-tree -z output: missing path")?;
        let status = String::from_utf8(st.to_vec())
            .map_err(|e| format!("non-utf8 diff-tree status: {e}"))?;
        let path =
            String::from_utf8(p.to_vec()).map_err(|e| format!("non-utf8 diff-tree path: {e}"))?;
        out.push((status, path));
    }
    Ok(out)
}

pub(super) fn is_git_ignored(
    shadow: &Path,
    project: &Path,
    rel_path: &str,
) -> Result<bool, String> {
    let out = git_output(
        Some(shadow),
        Some(project),
        &["check-ignore", "--no-index", "-q", "--", rel_path],
    )?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        code => Err(format!(
            "shadow git check-ignore failed for {rel_path} (exit {code:?}): {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

pub(super) fn tree_entry_mode(
    shadow: &Path,
    tree_oid: &str,
    rel: &str,
) -> Result<Option<String>, String> {
    let pathspec = format!(":(literal){rel}");
    let raw = run_git(
        Some(shadow),
        None,
        &["ls-tree", "-r", "-z", tree_oid, "--", &pathspec],
    )?;
    for rec in raw.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let tab = rec
            .iter()
            .position(|&b| b == b'\t')
            .ok_or("malformed git ls-tree -z output")?;
        let path = std::str::from_utf8(&rec[tab + 1..])
            .map_err(|e| format!("non-utf8 ls-tree path: {e}"))?;
        if path == rel {
            let header = std::str::from_utf8(&rec[..tab])
                .map_err(|e| format!("non-utf8 ls-tree header: {e}"))?;
            let mode = header
                .split_whitespace()
                .next()
                .ok_or("malformed git ls-tree -z header")?;
            return Ok(Some(mode.to_string()));
        }
    }
    Ok(None)
}
