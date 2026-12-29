use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use verity_core::{sha256_bytes, SpecDigest};

const LOGICAL_TOOLS: &[(&str, &[&str], Option<&str>)] = &[
    ("cargo", &["cargo"], None),
    ("rustc", &["rustc"], None),
    ("python", &["python", "python3"], None),
    ("node", &["node"], None),
    ("java", &["java"], None),
    ("lean", &["lean"], Some("VERITY_LEAN")),
    ("lake", &["lake"], Some("VERITY_LAKE")),
    ("verus", &["verus"], Some("VERITY_VERUS")),
];

const PYTHON_SITE_PACKAGES_PROBE: &str =
    "import site; dirs = list(getattr(site, 'getsitepackages', lambda: [])()); \
     u = getattr(site, 'getusersitepackages', lambda: '')(); \
     u and dirs.append(u); print('\\n'.join(dirs))";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTool {
    pub path: PathBuf,
    pub digest: SpecDigest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WatchKind {
    /// Top-level `.pth`, `sitecustomize.py`, and `usercustomize.py` files.
    PythonSitePackages,
    /// Executable entries in a toolchain bin directory.
    BinDir,
    /// Both Python site-packages hooks and executable entries (caller-supplied extra dirs).
    ExtraDir,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainSnapshot {
    pub tools: BTreeMap<String, ResolvedTool>,
    pub watched_files: BTreeMap<PathBuf, SpecDigest>,
    watched_dirs: BTreeMap<PathBuf, WatchKind>,
}

impl ToolchainSnapshot {
    /// Captures absolute paths and SHA-256 digests of known checker binaries,
    /// Python `site-packages` hook files (`.pth`, `sitecustomize.py`, `usercustomize.py`),
    /// user-writable toolchain `bin` directories, and any `extra_watched_dirs`.
    pub fn capture(extra_watched_dirs: &[PathBuf]) -> Result<Self, String> {
        let mut tools = BTreeMap::new();
        let mut watched_dirs = BTreeMap::new();

        for &(logical, candidates, env_var) in LOGICAL_TOOLS {
            if let Some(raw_path) = resolve_tool(candidates, env_var) {
                let path = canonicalize_file(&raw_path)?;
                let digest = hash_file(&path)?;
                tools.insert(logical.to_string(), ResolvedTool { path, digest });
            }
        }

        if let Some(python) = tools.get("python") {
            for dir in discover_python_site_packages(&python.path) {
                if let Ok(canon) = dir.canonicalize() {
                    if canon.is_dir() {
                        watched_dirs
                            .entry(canon)
                            .or_insert(WatchKind::PythonSitePackages);
                    }
                }
            }
        }

        for dir in discover_toolchain_bin_dirs(&tools) {
            if let Ok(canon) = dir.canonicalize() {
                if canon.is_dir() && !is_broad_system_bin_dir(&canon) {
                    watched_dirs.entry(canon).or_insert(WatchKind::BinDir);
                }
            }
        }

        for dir in extra_watched_dirs {
            let canon = dir
                .canonicalize()
                .map_err(|e| format!("failed to canonicalize watched dir {}: {e}", dir.display()))?;
            if !canon.is_dir() {
                return Err(format!("watched path is not a directory: {}", dir.display()));
            }
            watched_dirs.insert(canon, WatchKind::ExtraDir);
        }

        let watched_files = scan_watched_dirs(&watched_dirs)?;

        Ok(Self {
            tools,
            watched_files,
            watched_dirs,
        })
    }

    /// Re-hashes every resolved tool binary and re-scans every watched directory,
    /// failing closed with a diagnostic listing any added, removed, or modified file.
    pub fn verify_unchanged(&self) -> Result<(), String> {
        let mut deltas = Vec::new();

        for (name, expected) in &self.tools {
            match canonicalize_file(&expected.path).and_then(|p| hash_file(&p)) {
                Ok(actual_digest) => {
                    if actual_digest != expected.digest {
                        deltas.push(format!(
                            "modified tool {name} ({}): was {}, now {}",
                            expected.path.display(),
                            expected.digest.to_hex(),
                            actual_digest.to_hex()
                        ));
                    }
                }
                Err(err) => {
                    deltas.push(format!(
                        "missing or unreadable tool {name} ({}): {err}",
                        expected.path.display()
                    ));
                }
            }
        }

        let current_files = scan_watched_dirs(&self.watched_dirs)?;

        for (path, expected_digest) in &self.watched_files {
            match current_files.get(path) {
                None => deltas.push(format!("removed: {}", path.display())),
                Some(actual_digest) if actual_digest != expected_digest => deltas.push(format!(
                    "modified: {} (was {}, now {})",
                    path.display(),
                    expected_digest.to_hex(),
                    actual_digest.to_hex()
                )),
                Some(_) => {}
            }
        }

        for path in current_files.keys() {
            if !self.watched_files.contains_key(path) {
                deltas.push(format!("added: {}", path.display()));
            }
        }

        if deltas.is_empty() {
            Ok(())
        } else {
            Err(format!("toolchain tripwire triggered:\n{}", deltas.join("\n")))
        }
    }

    pub fn resolved_path(&self, logical_name: &str) -> Option<&Path> {
        self.tools.get(logical_name).map(|tool| tool.path.as_path())
    }

    /// Deterministic SHA-256 digest over sorted `(logical_name, digest)` and
    /// `(watched_file, digest)` entries.
    pub fn env_digest(&self) -> SpecDigest {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"verity.toolchain_snapshot.v1\0");
        buf.extend_from_slice(&(self.tools.len() as u64).to_be_bytes());
        for (name, tool) in &self.tools {
            buf.extend_from_slice(&(name.len() as u64).to_be_bytes());
            buf.extend_from_slice(name.as_bytes());
            buf.extend_from_slice(tool.digest.as_bytes());
        }
        buf.extend_from_slice(&(self.watched_files.len() as u64).to_be_bytes());
        for (path, digest) in &self.watched_files {
            let raw = path.to_string_lossy();
            buf.extend_from_slice(&(raw.len() as u64).to_be_bytes());
            buf.extend_from_slice(raw.as_bytes());
            buf.extend_from_slice(digest.as_bytes());
        }
        SpecDigest::from_bytes(sha256_bytes(&buf))
    }

    /// Returns logical tool name -> binary digest, matching `ObligationCone.tools`.
    pub fn tool_digests(&self) -> BTreeMap<String, SpecDigest> {
        self.tools
            .iter()
            .map(|(name, tool)| (name.clone(), tool.digest))
            .collect()
    }
}

fn canonicalize_file(path: &Path) -> Result<PathBuf, String> {
    let canon = path
        .canonicalize()
        .map_err(|e| format!("failed to canonicalize {}: {e}", path.display()))?;
    if !canon.is_file() {
        return Err(format!("not a regular file: {}", canon.display()));
    }
    Ok(canon)
}

fn hash_file(path: &Path) -> Result<SpecDigest, String> {
    let bytes =
        fs::read(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    Ok(SpecDigest::from_bytes(sha256_bytes(&bytes)))
}

fn resolve_tool(candidates: &[&str], env_var: Option<&str>) -> Option<PathBuf> {
    if let Some(var) = env_var {
        if let Some(val) = std::env::var_os(var) {
            let p = PathBuf::from(val);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for &candidate in candidates {
            let direct = dir.join(candidate);
            if is_executable(&direct) {
                return Some(direct);
            }
            #[cfg(windows)]
            for ext in ["exe", "cmd", "bat"] {
                let with_ext = dir.join(format!("{candidate}.{ext}"));
                if with_ext.is_file() {
                    return Some(with_ext);
                }
            }
        }
    }
    None
}

fn discover_python_site_packages(python_path: &Path) -> Vec<PathBuf> {
    let output = Command::new(python_path)
        .args(["-I", "-c", PYTHON_SITE_PACKAGES_PROBE])
        .output();
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .collect()
}

fn discover_toolchain_bin_dirs(tools: &BTreeMap<String, ResolvedTool>) -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    for name in ["cargo", "rustc", "lean", "lake", "verus"] {
        if let Some(tool) = tools.get(name) {
            if let Some(parent) = tool.path.parent() {
                dirs.push(parent.to_path_buf());
            }
        }
    }

    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    if let Some(home) = home {
        dirs.push(home.join(".cargo").join("bin"));
        dirs.push(home.join(".elan").join("bin"));
        let toolchains = home.join(".rustup").join("toolchains");
        if let Ok(entries) = fs::read_dir(toolchains) {
            for entry in entries.flatten() {
                let bin = entry.path().join("bin");
                if bin.is_dir() {
                    dirs.push(bin);
                }
            }
        }
    }

    if let Some(appdata) = std::env::var_os("APPDATA") {
        dirs.push(PathBuf::from(appdata).join("npm"));
    }

    dirs
}

fn is_broad_system_bin_dir(dir: &Path) -> bool {
    const SYSTEM_DIRS: &[&str] = &[
        "/bin",
        "/sbin",
        "/usr/bin",
        "/usr/sbin",
        "/usr/local/bin",
        "/usr/local/sbin",
    ];
    let text = dir.to_string_lossy();
    SYSTEM_DIRS.iter().any(|&sys| text == sys)
}

fn scan_watched_dirs(
    watched_dirs: &BTreeMap<PathBuf, WatchKind>,
) -> Result<BTreeMap<PathBuf, SpecDigest>, String> {
    let mut files = BTreeMap::new();
    for (dir, &kind) in watched_dirs {
        let entries = fs::read_dir(dir)
            .map_err(|e| format!("failed to read watched dir {}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry
                .map_err(|e| format!("failed to read entry in {}: {e}", dir.display()))?;
            let path = entry.path();
            if !matches_watch_kind(&path, kind) {
                continue;
            }
            let canon = match path.canonicalize() {
                Ok(p) if p.is_file() => p,
                Ok(_) => continue,
                Err(e) => {
                    return Err(format!(
                        "failed to canonicalize watched file {}: {e}",
                        path.display()
                    ));
                }
            };
            let digest = hash_file(&canon)?;
            files.insert(canon, digest);
        }
    }
    Ok(files)
}

fn matches_watch_kind(path: &Path, kind: WatchKind) -> bool {
    match kind {
        WatchKind::PythonSitePackages => is_python_hook(path),
        WatchKind::BinDir => is_executable(path),
        WatchKind::ExtraDir => is_python_hook(path) || is_executable(path),
    }
}

fn is_python_hook(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    path.is_file()
        && (name.ends_with(".pth")
            || name == "sitecustomize.py"
            || name == "usercustomize.py")
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .map(|meta| meta.is_file() && (meta.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "verity-tripwire-{label}-{}-{seq}",
                std::process::id()
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_exec(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(path, perms).unwrap();
        }
    }

    #[test]
    fn unchanged_snapshot_verifies_and_has_stable_env_digest() {
        let dir = TempDir::new("stable");
        let bin = dir.path().join("fake-checker");
        write_exec(&bin, b"#!/bin/sh\necho ok\n");

        let snap = ToolchainSnapshot::capture(&[dir.path().to_path_buf()]).unwrap();
        assert!(snap.watched_files.contains_key(&bin.canonicalize().unwrap()));
        assert_eq!(snap.tool_digests().len(), snap.tools.len());
        for (name, tool) in &snap.tools {
            assert_eq!(snap.resolved_path(name), Some(tool.path.as_path()));
        }

        snap.verify_unchanged().unwrap();
        let snap2 = ToolchainSnapshot::capture(&[dir.path().to_path_buf()]).unwrap();
        assert_eq!(snap.env_digest(), snap2.env_digest());
    }

    #[test]
    fn modified_watched_binary_fails_closed() {
        let dir = TempDir::new("mod-bin");
        let bin = dir.path().join("fake-checker");
        write_exec(&bin, b"v1-binary");

        let snap = ToolchainSnapshot::capture(&[dir.path().to_path_buf()]).unwrap();
        write_exec(&bin, b"v2-tampered");

        let err = snap.verify_unchanged().unwrap_err();
        assert!(
            err.contains("modified:") && err.contains("fake-checker"),
            "unexpected diagnostic: {err}"
        );
    }

    #[test]
    fn dropped_python_hooks_fail_closed() {
        for filename in ["evil.pth", "sitecustomize.py", "usercustomize.py"] {
            let dir = TempDir::new("py-hook");
            let snap = ToolchainSnapshot::capture(&[dir.path().to_path_buf()]).unwrap();
            let hook = dir.path().join(filename);
            fs::write(&hook, b"import os\n").unwrap();

            let err = snap.verify_unchanged().unwrap_err();
            assert!(
                err.contains("added:") && err.contains(filename),
                "expected added {filename} diagnostic, got: {err}"
            );
        }
    }
}
