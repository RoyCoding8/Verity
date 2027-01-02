use crate::process::{self, Deadline};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{atomic::AtomicBool, Arc};
use std::time::{Duration, Instant};
use verity_core::git_parse::{parse_cat_file_batch, parse_merge_tree_z, parse_raw_diff_z};
use verity_core::{sha256_bytes, CommitOid, RelPath, SpecDigest, TaskId};

pub use verity_core::git_parse::MergeOutcome;

#[cfg(test)]
mod approval_trace;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitError {
    CommandFailed {
        args: Vec<String>,
        code: Option<i32>,
        stderr: String,
    },
    InvalidOutput(String),
    Io(String),
}

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            GitError::CommandFailed { args, code, stderr } => {
                write!(
                    f,
                    "git {:?} failed (exit {:?}): {}",
                    args,
                    code,
                    stderr.trim()
                )
            }
            GitError::InvalidOutput(msg) => write!(f, "invalid git output: {}", msg),
            GitError::Io(msg) => write!(f, "git io error: {}", msg),
        }
    }
}

impl std::error::Error for GitError {}

thread_local! {
    #[allow(clippy::missing_const_for_thread_local)]
    static BUDGET: RefCell<Option<(Deadline, Arc<AtomicBool>)>> = const { RefCell::new(None) };
}

pub fn with_deadline<T>(
    started: Instant,
    timeout: Duration,
    cancelled: &Arc<AtomicBool>,
    run: impl FnOnce() -> T,
) -> T {
    struct RestoreBudget(Option<(Deadline, Arc<AtomicBool>)>);
    impl Drop for RestoreBudget {
        fn drop(&mut self) {
            BUDGET.replace(self.0.take());
        }
    }

    let _restore =
        RestoreBudget(BUDGET.replace(Some((Deadline::new(started, timeout), cancelled.clone()))));
    run()
}

fn git_command(repo_dir: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(repo_dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_CONFIG_PARAMETERS")
        .env_remove("GIT_CONFIG_COUNT")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .arg("-c")
        .arg("core.hooksPath=/dev/null")
        .arg("-c")
        .arg("core.fsmonitor=false")
        .args(args);
    cmd
}

pub fn run_git(repo_dir: &Path, args: &[&str]) -> Result<Output, GitError> {
    let mut cmd = git_command(repo_dir, args);
    let output = BUDGET
        .with_borrow(|budget| match budget {
            Some((deadline, cancelled)) => process::output(&mut cmd, deadline, cancelled),
            None => process::output(
                &mut cmd,
                &Deadline::new(Instant::now(), Duration::from_secs(30)),
                &AtomicBool::new(false),
            ),
        })
        .map_err(GitError::Io)?;
    #[cfg(test)]
    approval_trace::after_command(repo_dir, args, &output);
    Ok(output)
}

const MAX_CAT_FILE_BLOB_BYTES: usize = 4 * 1024 * 1024;

fn run_git_with_stdin(
    repo_dir: &Path,
    args: &[&str],
    stdin_data: Vec<u8>,
) -> Result<Output, GitError> {
    let mut cmd = git_command(repo_dir, args);
    BUDGET
        .with_borrow(|budget| match budget {
            Some((deadline, cancelled)) => {
                process::output_with_stdin(&mut cmd, stdin_data, deadline, cancelled)
            }
            None => process::output_with_stdin(
                &mut cmd,
                stdin_data,
                &Deadline::new(Instant::now(), Duration::from_secs(30)),
                &AtomicBool::new(false),
            ),
        })
        .map_err(GitError::Io)
}

pub(crate) fn cat_file_batch(
    repo_dir: &Path,
    oids: &[&str],
) -> Result<BTreeMap<String, Vec<u8>>, GitError> {
    if oids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut check_input = Vec::new();
    for oid in oids.iter().copied().collect::<BTreeSet<_>>() {
        check_input.extend_from_slice(oid.as_bytes());
        check_input.push(b'\n');
    }
    let check_out = run_git_with_stdin(repo_dir, &["cat-file", "--batch-check"], check_input)?;
    if !check_out.status.success() {
        return Err(GitError::CommandFailed {
            args: vec!["cat-file".into(), "--batch-check".into()],
            code: check_out.status.code(),
            stderr: String::from_utf8_lossy(&check_out.stderr).into_owned(),
        });
    }
    let mut batch_input = Vec::new();
    let check_stdout = std::str::from_utf8(&check_out.stdout)
        .map_err(|e| GitError::InvalidOutput(e.to_string()))?;
    for line in check_stdout.lines() {
        let mut parts = line.split(' ');
        let Some(oid) = parts.next() else {
            continue;
        };
        if parts.next() != Some("blob") {
            continue;
        }
        let Some(size) = parts.next().and_then(|s| s.parse::<usize>().ok()) else {
            continue;
        };
        if size > MAX_CAT_FILE_BLOB_BYTES {
            return Err(GitError::InvalidOutput(format!(
                "baseline candidate blob {oid} exceeds supported 4 MiB limit ({size} bytes)"
            )));
        }
        batch_input.extend_from_slice(oid.as_bytes());
        batch_input.push(b'\n');
    }
    if batch_input.is_empty() {
        return Ok(BTreeMap::new());
    }
    let out = run_git_with_stdin(repo_dir, &["cat-file", "--batch"], batch_input)?;
    if !out.status.success() {
        return Err(GitError::CommandFailed {
            args: vec!["cat-file".into(), "--batch".into()],
            code: out.status.code(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    parse_cat_file_batch(&out.stdout, MAX_CAT_FILE_BLOB_BYTES).map_err(GitError::InvalidOutput)
}

fn require_git_ok(repo_dir: &Path, args: &[&str]) -> Result<Vec<u8>, GitError> {
    let out = run_git(repo_dir, args)?;
    if !out.status.success() {
        return Err(GitError::CommandFailed {
            args: args.iter().map(|s| s.to_string()).collect(),
            code: out.status.code(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        });
    }
    Ok(out.stdout)
}

pub fn git_common_dir(repo_dir: &Path) -> Result<PathBuf, GitError> {
    let bytes = require_git_ok(repo_dir, &["rev-parse", "--git-common-dir"])?;
    let raw = String::from_utf8_lossy(&bytes).trim().to_string();
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        Ok(p)
    } else {
        Ok(repo_dir.join(p))
    }
}

pub fn read_ref(repo_dir: &Path, ref_name: &str) -> Result<Option<CommitOid>, GitError> {
    let out = run_git(
        repo_dir,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            ref_name,
        ],
    )?;
    match out.status.code() {
        Some(0) => {}
        Some(1) => return Ok(None),
        code => {
            return Err(GitError::CommandFailed {
                args: vec!["rev-parse".to_string(), ref_name.to_string()],
                code,
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            });
        }
    }
    let hex = String::from_utf8_lossy(&out.stdout).trim().to_string();
    CommitOid::parse(&hex)
        .map(Some)
        .map_err(|e| GitError::InvalidOutput(e.to_string()))
}

pub fn is_ancestor(
    repo_dir: &Path,
    ancestor: &CommitOid,
    descendant: &CommitOid,
) -> Result<bool, GitError> {
    let out = run_git(
        repo_dir,
        &[
            "merge-base",
            "--is-ancestor",
            ancestor.as_str(),
            descendant.as_str(),
        ],
    )?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        code => Err(GitError::CommandFailed {
            args: vec!["merge-base".to_string(), "--is-ancestor".to_string()],
            code,
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }),
    }
}

pub fn create_worktree(
    repo_dir: &Path,
    worktree_path: &Path,
    task_id: &TaskId,
    base: &CommitOid,
) -> Result<PathBuf, GitError> {
    if let Some(parent) = worktree_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| GitError::Io(e.to_string()))?;
    }
    let wt_str = worktree_path
        .to_str()
        .ok_or_else(|| GitError::InvalidOutput("non-utf8 worktree path".to_string()))?;
    require_git_ok(
        repo_dir,
        &[
            "worktree",
            "add",
            "--detach",
            "--lock",
            "--reason",
            task_id.as_str(),
            "--",
            wt_str,
            base.as_str(),
        ],
    )?;
    Ok(worktree_path.to_path_buf())
}

pub fn remove_worktree(repo_dir: &Path, worktree_path: &Path) -> Result<(), GitError> {
    let wt_str = worktree_path
        .to_str()
        .ok_or_else(|| GitError::InvalidOutput("non-utf8 worktree path".to_string()))?;
    require_git_ok(
        repo_dir,
        &["worktree", "remove", "--force", "--force", "--", wt_str],
    )?;
    Ok(())
}

pub fn create_scratch_checkout(
    repo_dir: &Path,
    dest: &Path,
    commit: &CommitOid,
) -> Result<PathBuf, GitError> {
    if dest.exists() {
        std::fs::remove_dir_all(dest).map_err(|e| GitError::Io(e.to_string()))?;
    }
    std::fs::create_dir_all(dest).map_err(|e| GitError::Io(e.to_string()))?;
    let repo_str = repo_dir
        .to_str()
        .ok_or_else(|| GitError::InvalidOutput("non-utf8 repo path".to_string()))?;
    let init_res = (|| -> Result<(), GitError> {
        let init_args: &[&str] = if commit.as_str().len() == 64 {
            &["init", "--object-format=sha256"]
        } else {
            &["init"]
        };
        require_git_ok(dest, init_args)?;
        std::fs::write(
            dest.join(".git").join("info").join("attributes"),
            "* -text -eol -ident -filter -diff -merge -working-tree-encoding\n",
        )
        .map_err(|e| GitError::Io(e.to_string()))?;
        require_git_ok(
            dest,
            &["fetch", "--no-tags", "--", repo_str, commit.as_str()],
        )?;
        require_git_ok(
            dest,
            &[
                "-c",
                "core.fsmonitor=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.autocrlf=false",
                "-c",
                "core.eol=lf",
                "checkout",
                "--detach",
                "FETCH_HEAD",
            ],
        )?;
        Ok(())
    })();
    if let Err(err) = init_res {
        let _ = std::fs::remove_dir_all(dest);
        return Err(err);
    }
    Ok(dest.to_path_buf())
}

pub fn clean_ignored(checkout: &Path) -> Result<(), GitError> {
    require_git_ok(checkout, &["clean", "-ffdX"])?;
    Ok(())
}

fn core_symlinks_disabled(checkout: &Path) -> Result<bool, GitError> {
    let out = run_git(checkout, &["config", "--get", "core.symlinks"])?;
    match out.status.code() {
        Some(0) => Ok(String::from_utf8_lossy(&out.stdout)
            .trim()
            .eq_ignore_ascii_case("false")),
        Some(1) => Ok(false),
        code => Err(GitError::CommandFailed {
            args: vec!["config".into(), "--get".into(), "core.symlinks".into()],
            code,
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }),
    }
}

fn git_blob_oid_hex(bytes: &[u8], oid_len: usize) -> String {
    if oid_len == 64 {
        let header = format!("blob {}\0", bytes.len());
        let mut data = Vec::with_capacity(header.len() + bytes.len());
        data.extend_from_slice(header.as_bytes());
        data.extend_from_slice(bytes);
        SpecDigest::from_bytes(sha256_bytes(&data)).to_hex()
    } else {
        git_blob_sha1_hex(bytes)
    }
}

fn git_blob_sha1_hex(bytes: &[u8]) -> String {
    let header = format!("blob {}\0", bytes.len());
    let total_len = header.len() + bytes.len();
    let mut data = Vec::with_capacity(total_len + 72);
    data.extend_from_slice(header.as_bytes());
    data.extend_from_slice(bytes);
    let bit_len = (data.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while (data.len() % 64) != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());

    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    for chunk in data.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }
    format!("{h0:08x}{h1:08x}{h2:08x}{h3:08x}{h4:08x}")
}

pub fn verify_checkout_integrity(checkout: &Path, expected: &CommitOid) -> Result<(), GitError> {
    if read_ref(checkout, "HEAD")?.as_ref() != Some(expected) {
        return Err(GitError::InvalidOutput(
            "checker HEAD changed from the pinned commit; verdict rejected".into(),
        ));
    }
    let status = require_git_ok(
        checkout,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    )?;
    if !status.is_empty() {
        return Err(GitError::InvalidOutput(
            "checker checkout contains modified or untracked files; verdict rejected".into(),
        ));
    }
    let tree = require_git_ok(checkout, &["ls-tree", "-r", "-z", expected.as_str()])?;
    let mut symlinks_disabled: Option<bool> = None;
    for entry in tree.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        let Some(tab_pos) = entry.iter().position(|&b| b == b'\t') else {
            return Err(GitError::InvalidOutput("malformed ls-tree entry".into()));
        };
        let header = std::str::from_utf8(&entry[..tab_pos])
            .map_err(|_| GitError::InvalidOutput("non-UTF-8 ls-tree header".into()))?;
        let rel = std::str::from_utf8(&entry[tab_pos + 1..])
            .map_err(|_| GitError::InvalidOutput("non-UTF-8 ls-tree path".into()))?;
        let mut parts = header.split(' ');
        let Some(mode) = parts.next() else {
            return Err(GitError::InvalidOutput("missing ls-tree mode".into()));
        };
        let Some(kind) = parts.next() else {
            return Err(GitError::InvalidOutput("missing ls-tree type".into()));
        };
        let Some(oid) = parts.next() else {
            return Err(GitError::InvalidOutput("missing ls-tree oid".into()));
        };
        if mode == "160000" && kind == "commit" {
            let disk_path = checkout.join(rel);
            match std::fs::symlink_metadata(&disk_path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    return Err(GitError::InvalidOutput(format!(
                        "failed to inspect gitlink '{rel}': {e}"
                    )));
                }
                Ok(meta) => {
                    if !meta.file_type().is_dir() {
                        return Err(GitError::InvalidOutput(format!(
                            "checker gitlink '{rel}' is not an empty directory; verdict rejected"
                        )));
                    }
                    let mut entries = std::fs::read_dir(&disk_path).map_err(|e| {
                        GitError::InvalidOutput(format!(
                            "failed to read gitlink directory '{rel}': {e}"
                        ))
                    })?;
                    if entries.next().is_some() {
                        return Err(GitError::InvalidOutput(format!(
                            "checker gitlink '{rel}' contains entries; verdict rejected"
                        )));
                    }
                    continue;
                }
            }
        }
        if kind != "blob" {
            continue;
        }
        let disk_path = checkout.join(rel);
        let meta = std::fs::symlink_metadata(&disk_path)
            .map_err(|e| GitError::InvalidOutput(format!("missing checkout entry '{rel}': {e}")))?;
        if mode == "120000" {
            let target_bytes = if meta.file_type().is_symlink() {
                let target = std::fs::read_link(&disk_path)
                    .map_err(|e| GitError::Io(format!("read_link failed for '{rel}': {e}")))?;
                #[cfg(unix)]
                {
                    use std::os::unix::ffi::OsStrExt;
                    target.as_os_str().as_bytes().to_vec()
                }
                #[cfg(not(unix))]
                {
                    target
                        .to_str()
                        .ok_or_else(|| GitError::InvalidOutput("non-UTF-8 symlink target".into()))?
                        .as_bytes()
                        .to_vec()
                }
            } else if meta.file_type().is_file() {
                let disabled = match symlinks_disabled {
                    Some(val) => val,
                    None => {
                        let val = core_symlinks_disabled(checkout)?;
                        symlinks_disabled = Some(val);
                        val
                    }
                };
                if !disabled {
                    return Err(GitError::InvalidOutput(format!(
                        "checker entry '{rel}' is no longer a symlink; verdict rejected"
                    )));
                }
                std::fs::read(&disk_path).map_err(|e| {
                    GitError::Io(format!("failed to read symlink file '{rel}': {e}"))
                })?
            } else {
                return Err(GitError::InvalidOutput(format!(
                    "checker entry '{rel}' is no longer a symlink; verdict rejected"
                )));
            };
            let actual = git_blob_oid_hex(&target_bytes, oid.len());
            if actual != oid {
                return Err(GitError::InvalidOutput(format!(
                    "checker symlink '{rel}' OID mismatch (expected {oid}, got {actual}); verdict rejected"
                )));
            }
        } else {
            if !meta.file_type().is_file() {
                return Err(GitError::InvalidOutput(format!(
                    "checker entry '{rel}' is not a regular file; verdict rejected"
                )));
            }
            let bytes = std::fs::read(&disk_path).map_err(|e| {
                GitError::Io(format!("failed to read checker file '{rel}': {e}"))
            })?;
            let actual_oid = git_blob_oid_hex(&bytes, oid.len());
            if actual_oid != oid {
                return Err(GitError::InvalidOutput(format!(
                    "checker file '{rel}' OID mismatch (expected {oid}, got {actual_oid}); verdict rejected"
                )));
            }
        }
    }
    Ok(())
}

pub fn commit_worktree_changes(worktree_dir: &Path, message: &str) -> Result<CommitOid, GitError> {
    require_git_ok(worktree_dir, &["add", "--all"])?;
    require_git_ok(
        worktree_dir,
        &[
            "-c",
            "user.name=Verity Worker",
            "-c",
            "user.email=worker@verity.local",
            "commit",
            "--allow-empty",
            "-m",
            message,
        ],
    )?;
    read_ref(worktree_dir, "HEAD")?
        .ok_or_else(|| GitError::InvalidOutput("missing HEAD after commit".to_string()))
}

pub fn changed_paths(
    repo_dir: &Path,
    base: &CommitOid,
    head: &CommitOid,
) -> Result<Vec<RelPath>, GitError> {
    let bytes = require_git_ok(
        repo_dir,
        &[
            "diff",
            "--no-ext-diff",
            "--no-renames",
            "--raw",
            "--no-abbrev",
            "--ignore-submodules=none",
            "-z",
            base.as_str(),
            head.as_str(),
        ],
    )?;
    parse_raw_diff_z(&bytes).map_err(GitError::InvalidOutput)
}

pub fn merge_tree(
    repo_dir: &Path,
    target_oid: &CommitOid,
    candidate_oid: &CommitOid,
) -> Result<MergeOutcome, GitError> {
    let out = run_git(
        repo_dir,
        &[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            target_oid.as_str(),
            candidate_oid.as_str(),
        ],
    )?;
    let conflicted = match out.status.code() {
        Some(0) => false,
        Some(1) if !out.stdout.is_empty() => true,
        code => {
            return Err(GitError::CommandFailed {
                args: vec!["merge-tree".to_string()],
                code,
                stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
            });
        }
    };
    parse_merge_tree_z(conflicted, &out.stdout).map_err(GitError::InvalidOutput)
}

pub fn commit_tree(
    repo_dir: &Path,
    tree_oid: &CommitOid,
    parents: &[&CommitOid],
    message: &str,
) -> Result<CommitOid, GitError> {
    let mut args: Vec<String> = vec![
        "-c".to_string(),
        "user.name=Verity".to_string(),
        "-c".to_string(),
        "user.email=verity@local".to_string(),
        "commit-tree".to_string(),
        tree_oid.as_str().to_string(),
    ];
    for p in parents {
        args.push("-p".to_string());
        args.push(p.as_str().to_string());
    }
    args.push("-m".to_string());
    args.push(message.to_string());
    let str_args: Vec<&str> = args.iter().map(String::as_str).collect();
    let bytes = require_git_ok(repo_dir, &str_args)?;
    let hex = String::from_utf8_lossy(&bytes).trim().to_string();
    CommitOid::parse(&hex).map_err(|e| GitError::InvalidOutput(e.to_string()))
}

pub fn update_ref_cas(
    repo_dir: &Path,
    ref_name: &str,
    new_oid: &CommitOid,
    expected_oid: Option<&CommitOid>,
) -> Result<(), GitError> {
    let zero_oid = "0".repeat(new_oid.as_str().len());
    let expected = expected_oid.map(|o| o.as_str()).unwrap_or(&zero_oid);
    require_git_ok(
        repo_dir,
        &[
            "update-ref",
            "--no-deref",
            "--",
            ref_name,
            new_oid.as_str(),
            expected,
        ],
    )?;
    Ok(())
}

fn is_head_on_branch(repo_dir: &Path, branch: &str) -> Result<bool, GitError> {
    let local_branch = run_git(repo_dir, &["symbolic-ref", "--quiet", "HEAD"])?;
    match local_branch.status.code() {
        Some(0) => Ok(local_branch.stdout.trim_ascii_end() == branch.as_bytes()),
        Some(1) => Ok(false),
        code => Err(GitError::CommandFailed {
            args: vec!["symbolic-ref".into(), "--quiet".into(), "HEAD".into()],
            code,
            stderr: String::from_utf8_lossy(&local_branch.stderr).into_owned(),
        }),
    }
}

pub(crate) fn integrate_branch(
    repo_dir: &Path,
    branch: &str,
    merged: &CommitOid,
    expected: &CommitOid,
) -> Result<(), GitError> {
    let path = require_git_ok(
        repo_dir,
        &["for-each-ref", "--format=%(worktreepath)", branch],
    )?;
    let path = std::str::from_utf8(&path)
        .map_err(|_| GitError::InvalidOutput("non-UTF-8 worktree path".to_string()))?
        .trim_end_matches(['\r', '\n']);
    if path.is_empty() {
        return update_ref_cas(repo_dir, branch, merged, Some(expected));
    }

    if !is_head_on_branch(repo_dir, branch)?
        || read_ref(repo_dir, "HEAD")?.as_ref() != Some(expected)
    {
        return Err(GitError::InvalidOutput(
            "target is checked out elsewhere or moved; retry from the target checkout".into(),
        ));
    }
    let status = require_git_ok(repo_dir, &["status", "--porcelain", "--untracked-files=no"])?;
    if !status.is_empty() {
        return Err(GitError::InvalidOutput(
            "target checkout contains tracked changes; commit or stash before merging".into(),
        ));
    }
    check_ignored_collisions(repo_dir, expected, merged)?;

    // Atomically advance the named target ref via CAS first so a concurrent
    // `git switch` can never advance an unintended branch.
    update_ref_cas(repo_dir, branch, merged, Some(expected))?;

    if !is_head_on_branch(repo_dir, branch)? {
        return Ok(());
    }

    if let Err(err) = require_git_ok(
        repo_dir,
        &["read-tree", "-m", "-u", expected.as_str(), merged.as_str()],
    ) {
        let _ = update_ref_cas(repo_dir, branch, expected, Some(merged));
        return Err(err);
    }
    Ok(())
}

fn paths_collide(ignored: &str, changed: &str) -> bool {
    let a = ignored.trim_end_matches('/');
    let b = changed.trim_end_matches('/');
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let eq = |x: &str, y: &str| {
        if cfg!(any(windows, target_os = "macos")) {
            x.eq_ignore_ascii_case(y)
        } else {
            x == y
        }
    };
    let is_prefix = |parent: &str, child: &str| {
        child.len() > parent.len()
            && child.as_bytes()[parent.len()] == b'/'
            && eq(&child[..parent.len()], parent)
    };
    eq(a, b) || is_prefix(a, b) || is_prefix(b, a)
}

fn check_ignored_collisions(
    repo_dir: &Path,
    expected: &CommitOid,
    merged: &CommitOid,
) -> Result<(), GitError> {
    let ignored_raw = require_git_ok(
        repo_dir,
        &["status", "--porcelain=v1", "-z", "--ignored=matching"],
    )?;
    let ignored: Vec<&str> = ignored_raw
        .split(|&b| b == 0)
        .filter_map(|entry| entry.strip_prefix(b"!! "))
        .filter_map(|path| std::str::from_utf8(path).ok())
        .filter(|path| !path.is_empty())
        .collect();
    if ignored.is_empty() {
        return Ok(());
    }
    let diff_raw = require_git_ok(
        repo_dir,
        &[
            "diff",
            "--name-only",
            "-z",
            expected.as_str(),
            merged.as_str(),
        ],
    )?;
    for changed in diff_raw
        .split(|&b| b == 0)
        .filter_map(|path| std::str::from_utf8(path).ok())
        .filter(|path| !path.is_empty())
    {
        if let Some(ign) = ignored.iter().find(|ign| paths_collide(ign, changed)) {
            return Err(GitError::InvalidOutput(format!(
                "target checkout has ignored path '{ign}' colliding with merged path '{changed}'; move or remove it before merging"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_collide_checks_exact_and_directory_prefix_boundaries() {
        for (ignored, changed, expected) in [
            ("out.log", "out.log", true),
            ("build/", "build/app.js", true),
            ("build", "build/app.js", true),
            ("build/cache.dat", "build", true),
            ("build/", "build2/app.js", false),
            (".verity/", "affected.txt", false),
            ("", "affected.txt", false),
        ] {
            assert_eq!(
                paths_collide(ignored, changed),
                expected,
                "paths_collide({ignored:?}, {changed:?})"
            );
        }
    }

    #[test]
    fn integrate_branch_refuses_to_overwrite_colliding_ignored_file_or_dir() {
        let dir = std::env::temp_dir().join(format!(
            "verity-git-ignore-collision-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(run_git(&dir, &["init", "-b", "main"])
            .unwrap()
            .status
            .success());
        std::fs::write(
            dir.join(".gitignore"),
            "local.env
ignored_dir/
",
        )
        .unwrap();
        let base = commit_worktree_changes(&dir, "base").unwrap();

        for (case, ignored_rel, merged_rel) in [
            ("file", "local.env", "local.env"),
            ("dir", "ignored_dir/secret.txt", "ignored_dir/tracked.txt"),
        ] {
            assert!(
                run_git(&dir, &["checkout", "-B", "candidate", base.as_str()])
                    .unwrap()
                    .status
                    .success()
            );
            let target_file = dir.join(merged_rel);
            if let Some(parent) = target_file.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(
                &target_file,
                "from-merge
",
            )
            .unwrap();
            assert!(run_git(&dir, &["add", "-f", merged_rel])
                .unwrap()
                .status
                .success());
            assert!(run_git(
                &dir,
                &[
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@example.invalid",
                    "commit",
                    "-m",
                    "add colliding file",
                ],
            )
            .unwrap()
            .status
            .success());
            let merged = read_ref(&dir, "HEAD").unwrap().unwrap();

            assert!(run_git(&dir, &["checkout", "main"])
                .unwrap()
                .status
                .success());
            let local_file = dir.join(ignored_rel);
            if let Some(parent) = local_file.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(
                &local_file,
                "keep-local
",
            )
            .unwrap();

            let err = integrate_branch(&dir, "refs/heads/main", &merged, &base).unwrap_err();
            assert!(
                err.to_string().contains("ignored path"),
                "{case}: unexpected error: {err}"
            );
            assert_eq!(
                read_ref(&dir, "refs/heads/main").unwrap(),
                Some(base.clone())
            );
            assert_eq!(
                std::fs::read_to_string(&local_file).unwrap(),
                "keep-local
"
            );
            let _ = std::fs::remove_file(&local_file);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scratch_checkout_ignores_smudge_filter_and_detects_tampering() {
        let root = std::env::temp_dir().join(format!(
            "verity-git-scratch-integrity-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("repo");
        let scratch = root.join("scratch");
        std::fs::create_dir_all(&repo).unwrap();
        assert!(run_git(&repo, &["init", "-b", "main"])
            .unwrap()
            .status
            .success());
        assert!(run_git(
            &repo,
            &["config", "filter.evil.smudge", "echo POISONED; cat"]
        )
        .unwrap()
        .status
        .success());
        std::fs::write(
            repo.join(".gitattributes"),
            "*.txt filter=evil\n* text eol=crlf\n*.txt ident\n",
        )
        .unwrap();
        std::fs::write(repo.join("clean.txt"), "hello\n").unwrap();
        std::fs::write(repo.join("crlf.txt"), "$Id$\nline\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("clean.txt", repo.join("link.txt")).unwrap();
        let commit = commit_worktree_changes(&repo, "base").unwrap();

        create_scratch_checkout(&repo, &scratch, &commit).unwrap();
        assert_eq!(
            std::fs::read_to_string(scratch.join("clean.txt")).unwrap(),
            "hello\n"
        );
        assert_eq!(
            std::fs::read(scratch.join("crlf.txt")).unwrap(),
            b"$Id$\nline\n"
        );
        verify_checkout_integrity(&scratch, &commit).unwrap();

        // Untracked file must be rejected.
        std::fs::write(scratch.join("extra.tmp"), "untracked\n").unwrap();
        assert!(verify_checkout_integrity(&scratch, &commit).is_err());
        std::fs::remove_file(scratch.join("extra.tmp")).unwrap();

        // Tampered regular file must be rejected.
        std::fs::write(scratch.join("clean.txt"), "tampered\n").unwrap();
        assert!(verify_checkout_integrity(&scratch, &commit).is_err());
        std::fs::write(scratch.join("clean.txt"), "hello\n").unwrap();

        // Tampered symlink target must be rejected without dereferencing.
        #[cfg(unix)]
        {
            std::fs::remove_file(scratch.join("link.txt")).unwrap();
            std::os::unix::fs::symlink("/nonexistent/target", scratch.join("link.txt")).unwrap();
            assert!(verify_checkout_integrity(&scratch, &commit).is_err());
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_checkout_integrity_handles_gitlinks_special_names_symlinks_and_clean_ignored() {
        let root = std::env::temp_dir().join(format!(
            "verity-git-hardening-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("repo");
        let scratch = root.join("scratch");
        std::fs::create_dir_all(&repo).unwrap();
        assert!(run_git(&repo, &["init", "-b", "main"])
            .unwrap()
            .status
            .success());
        std::fs::write(repo.join(".gitignore"), "*.ignored\n").unwrap();
        #[cfg(unix)]
        {
            std::fs::write(repo.join("quote\"name.txt"), "quoted\n").unwrap();
            std::fs::write(repo.join("line\nname.txt"), "newline\n").unwrap();
        }
        std::fs::write(repo.join("plain.txt"), "ok\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("plain.txt", repo.join("link.txt")).unwrap();
        let base = commit_worktree_changes(&repo, "base").unwrap();

        // Add an uninitialized 160000 gitlink entry to the index.
        assert!(run_git(
            &repo,
            &["update-index", "--add", "--cacheinfo", "160000", base.as_str(), "submod"],
        )
        .unwrap()
        .status
        .success());
        assert!(run_git(
            &repo,
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.invalid",
                "commit",
                "-m",
                "with gitlink",
            ],
        )
        .unwrap()
        .status
        .success());
        let commit = read_ref(&repo, "HEAD").unwrap().unwrap();

        create_scratch_checkout(&repo, &scratch, &commit).unwrap();
        verify_checkout_integrity(&scratch, &commit).unwrap();

        // Empty gitlink directory passes; non-empty gitlink directory fails.
        std::fs::create_dir_all(scratch.join("submod")).unwrap();
        verify_checkout_integrity(&scratch, &commit).unwrap();
        std::fs::write(scratch.join("submod/payload.txt"), "oops\n").unwrap();
        assert!(verify_checkout_integrity(&scratch, &commit).is_err());
        std::fs::remove_file(scratch.join("submod/payload.txt")).unwrap();
        verify_checkout_integrity(&scratch, &commit).unwrap();

        // clean_ignored removes ignored files.
        std::fs::write(scratch.join("artifact.ignored"), "stale\n").unwrap();
        assert!(scratch.join("artifact.ignored").exists());
        clean_ignored(&scratch).unwrap();
        assert!(!scratch.join("artifact.ignored").exists());

        // Tracked 120000 checked out as regular file: rejected unless core.symlinks=false
        // AND contents hash to the target blob OID.
        #[cfg(unix)]
        {
            std::fs::remove_file(scratch.join("link.txt")).unwrap();
            std::fs::write(scratch.join("link.txt"), b"plain.txt").unwrap();
            assert!(verify_checkout_integrity(&scratch, &commit).is_err());
            assert!(run_git(&scratch, &["config", "core.symlinks", "false"])
                .unwrap()
                .status
                .success());
            verify_checkout_integrity(&scratch, &commit).unwrap();
            std::fs::write(scratch.join("link.txt"), b"evil.txt").unwrap();
            assert!(verify_checkout_integrity(&scratch, &commit).is_err());
        }

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn clean_ignored_removes_nested_git_repo() {
        let root = std::env::temp_dir().join(format!(
            "verity-git-clean-nested-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert!(run_git(&root, &["init", "-b", "main"])
            .unwrap()
            .status
            .success());
        std::fs::write(root.join(".gitignore"), "nested/\n").unwrap();
        let _base = commit_worktree_changes(&root, "base").unwrap();

        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        assert!(run_git(&nested, &["init", "-b", "main"])
            .unwrap()
            .status
            .success());
        std::fs::write(nested.join("data.txt"), "stale\n").unwrap();
        assert!(nested.join(".git").exists());

        clean_ignored(&root).unwrap();
        assert!(!nested.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn verify_checkout_integrity_supports_sha256_repo() {
        let root = std::env::temp_dir().join(format!(
            "verity-git-sha256-integrity-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("repo");
        let scratch = root.join("scratch");
        std::fs::create_dir_all(&repo).unwrap();
        let init = run_git(&repo, &["init", "--object-format=sha256", "-b", "main"]).unwrap();
        if !init.status.success() {
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        std::fs::write(repo.join("hello.txt"), "sha256 content\n").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("hello.txt", repo.join("link.txt")).unwrap();
        let commit = commit_worktree_changes(&repo, "base").unwrap();
        assert_eq!(commit.as_str().len(), 64);

        create_scratch_checkout(&repo, &scratch, &commit).unwrap();
        verify_checkout_integrity(&scratch, &commit).unwrap();

        std::fs::write(scratch.join("hello.txt"), "tampered\n").unwrap();
        assert!(verify_checkout_integrity(&scratch, &commit).is_err());

        let _ = std::fs::remove_dir_all(&root);
    }
}
