use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use verity_core::delegation::{DelegationMode, FormalAdapter, TestAdapter};
use verity_core::{sha256_bytes, SpecDigest};

const LOGICAL_TOOLS: &[(&str, &str, Option<&str>)] = &[
    ("cargo", "cargo", None),
    ("rustc", "rustc", None),
    ("rustdoc", "rustdoc", None),
    ("python", PYTHON, Some("VERITY_PYTHON")),
    ("node", "node", None),
    ("npm", NPM, None),
    ("java", "java", None),
    ("lean", "lean", None),
    ("lake", "lake", None),
    ("verus", "verus", Some("VERITY_VERUS")),
    ("kani", "kani", Some("VERITY_KANI")),
    ("cargo-kani", "cargo-kani", Some("VERITY_CARGO_KANI")),
];

pub(super) const PYTHON: &str = if cfg!(windows) { "python" } else { "python3" };
pub(super) const NPM: &str = if cfg!(windows) { "npm.cmd" } else { "npm" };

const PYTHON_LOAD_SET_PROBE: &str = r#"
import os, site, sys, sysconfig
sites = [*getattr(site, "getsitepackages", lambda: [])(), site.getusersitepackages()]
for kind, path in [("tree", sysconfig.get_path("stdlib")), ("tree", sysconfig.get_path("platstdlib")),
                   ("files", os.path.join(sys.base_prefix, "DLLs")),
                   ("files", os.path.dirname(os.path.realpath(sys.executable)))]:
    print(kind, path, sep="\t")
for path in sites:
    print("hooks", path, sep="\t")
try:
    import pytest
except ImportError:
    pytest = None
roots = [os.path.realpath(path) for path in sites]
for module in list(sys.modules.values()) if pytest else []:
    origin = getattr(module, "__file__", None)
    if not origin:
        continue
    origin = os.path.realpath(origin)
    for root in roots:
        if os.path.normcase(origin).startswith(os.path.normcase(root + os.sep)):
            top = os.path.join(root, os.path.relpath(origin, root).split(os.sep)[0])
            print("tree" if os.path.isdir(top) else "file", top, sep="\t")
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTool {
    pub path: PathBuf,
    pub digest: SpecDigest,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Watch {
    File(PathBuf),
    Files(PathBuf),
    Libs(PathBuf),
    Tree(PathBuf),
    Hooks(PathBuf),
}

/// Logical checker programs the checks of `mode` spawn.
pub fn checker_tools(mode: &DelegationMode) -> BTreeSet<&'static str> {
    let tests = match mode {
        DelegationMode::Tested { checks, .. } => checks.iter().map(|c| c.adapter).collect(),
        _ => Vec::new(),
    };
    let formal = match mode {
        DelegationMode::Formal { contract, .. } => {
            contract.checks.iter().map(|c| c.adapter).collect()
        }
        _ => Vec::new(),
    };
    let tests = tests.into_iter().flat_map(|adapter| match adapter {
        TestAdapter::Node => &["node"][..],
        TestAdapter::Vitest => &["node", "npm"],
        TestAdapter::Pytest | TestAdapter::Unittest => &["python"],
        TestAdapter::Cargo => &["cargo", "rustc", "rustdoc"],
    });
    let formal = formal.into_iter().flat_map(|adapter| match adapter {
        FormalAdapter::Kani => &["cargo", "rustc", "kani", "cargo-kani"][..],
        FormalAdapter::Lean => &["lean", "lake"],
        FormalAdapter::Verus => &["verus", "rustc"],
        FormalAdapter::Tlc => &["java"],
        FormalAdapter::Tlaps => &[],
    });
    tests.chain(formal).copied().collect()
}

/// Digests of the checker programs a delegation resolves and the files those programs load:
/// the active Rust sysroot, the Python standard library and pytest's packages, the Lean
/// prefix, the Java home, and the Verus distribution. Library trees outside that load set,
/// such as Rust rlibs, Lean `.olean` files, and other site-packages, are not covered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainSnapshot {
    selected: BTreeSet<&'static str>,
    pub tools: BTreeMap<String, ResolvedTool>,
    pub watched_files: BTreeMap<PathBuf, SpecDigest>,
    watches: BTreeSet<Watch>,
    tlc_jar: Option<ResolvedTool>,
    re_resolved_files: Vec<(PathBuf, ResolvedTool)>,
}

impl ToolchainSnapshot {
    pub fn capture(
        cwd: &Path,
        selected: BTreeSet<&'static str>,
        extra_watched_dirs: &[PathBuf],
    ) -> Result<Self, String> {
        let mut tools = BTreeMap::new();
        let mut watches = BTreeSet::new();
        let mut re_resolved_files = Vec::new();
        for (logical, program, env_var) in selected_tools(&selected) {
            let Some(raw_path) = resolve_logical(program, env_var) else {
                continue;
            };
            watches.extend(runtime_watches(logical, &raw_path, cwd));
            if logical == "kani" {
                for sibling in kani_sibling_paths(&raw_path) {
                    if let Ok(path) = canonicalize_file(&sibling) {
                        let digest = hash_file(&path)?;
                        re_resolved_files.push((sibling, ResolvedTool { path, digest }));
                    }
                }
            }
            let path = canonicalize_file(&raw_path)?;
            let digest = hash_file(&path)?;
            tools.insert(logical.to_string(), ResolvedTool { path, digest });
        }
        let tlc_jar = if selected.contains("java") {
            match std::env::var_os("VERITY_TLC_JAR") {
                Some(raw) => {
                    let path = canonicalize_file(Path::new(&raw))?;
                    let digest = hash_file(&path)?;
                    Some(ResolvedTool { path, digest })
                }
                None => None,
            }
        } else {
            None
        };
        for dir in extra_watched_dirs {
            let canon = dir.canonicalize().map_err(|e| {
                format!("failed to canonicalize watched dir {}: {e}", dir.display())
            })?;
            if !canon.is_dir() {
                return Err(format!(
                    "watched path is not a directory: {}",
                    dir.display()
                ));
            }
            watches.insert(Watch::Files(canon));
        }
        let watched_files = scan(&watches)?;
        Ok(Self {
            selected,
            tools,
            watched_files,
            watches,
            tlc_jar,
            re_resolved_files,
        })
    }

    /// Fails closed when a checker program or `VERITY_TLC_JAR` resolves to a different file,
    /// appears, disappears, or changes, or when any file in the captured load set is added,
    /// removed, or modified.
    pub fn verify_unchanged(&self) -> Result<(), String> {
        let mut deltas = Vec::new();
        for (logical, program, env_var) in selected_tools(&self.selected) {
            let current = resolve_logical(program, env_var).map(|p| canonicalize_file(&p));
            check_resolved(
                &format!("tool {logical}"),
                self.tools.get(logical),
                current,
                &mut deltas,
            );
        }
        if self.selected.contains("java") {
            let current_jar =
                std::env::var_os("VERITY_TLC_JAR").map(|p| canonicalize_file(Path::new(&p)));
            check_resolved(
                "VERITY_TLC_JAR",
                self.tlc_jar.as_ref(),
                current_jar,
                &mut deltas,
            );
        }
        for (unresolved, expected) in &self.re_resolved_files {
            check_resolved(
                &format!("sibling {}", unresolved.display()),
                Some(expected),
                Some(canonicalize_file(unresolved)),
                &mut deltas,
            );
        }
        let current = scan(&self.watches)?;
        for (path, expected) in &self.watched_files {
            match current.get(path) {
                None => deltas.push(format!("removed: {}", path.display())),
                Some(actual) if actual != expected => deltas.push(format!(
                    "modified: {} (was {}, now {})",
                    path.display(),
                    expected.to_hex(),
                    actual.to_hex()
                )),
                Some(_) => {}
            }
        }
        deltas.extend(
            current
                .keys()
                .filter(|path| !self.watched_files.contains_key(*path))
                .map(|path| format!("added: {}", path.display())),
        );
        if deltas.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "toolchain tripwire triggered:\n{}",
                deltas.join("\n")
            ))
        }
    }
}

fn check_resolved(
    label: &str,
    expected: Option<&ResolvedTool>,
    current: Option<Result<PathBuf, String>>,
    deltas: &mut Vec<String>,
) {
    match (expected, current) {
        (None, None) => {}
        (None, Some(path)) => deltas.push(format!(
            "{label} appeared: {}",
            path.map_or_else(|e| e, |p| p.display().to_string())
        )),
        (Some(expected), None) => deltas.push(format!(
            "{label} no longer resolves: {}",
            expected.path.display()
        )),
        (Some(_), Some(Err(err))) => deltas.push(format!("{label} is unreadable: {err}")),
        (Some(expected), Some(Ok(path))) if path != expected.path => deltas.push(format!(
            "{label} now resolves to {} instead of {}",
            path.display(),
            expected.path.display()
        )),
        (Some(expected), Some(Ok(path))) => match hash_file(&path) {
            Ok(digest) if digest == expected.digest => {}
            Ok(digest) => deltas.push(format!(
                "modified {label} ({}): was {}, now {}",
                path.display(),
                expected.digest.to_hex(),
                digest.to_hex()
            )),
            Err(err) => deltas.push(format!("{label} is unreadable: {err}")),
        },
    }
}

/// Resolves a bare program name the way the checks spawn it, so a checker always runs the
/// file the tripwire hashed.
pub(super) fn resolve_program(program: &str) -> Option<PathBuf> {
    let candidate = Path::new(program);
    if candidate.components().count() > 1 || candidate.is_absolute() {
        return candidate.is_file().then(|| candidate.to_path_buf());
    }
    let name = if cfg!(windows) && candidate.extension().is_none() {
        format!("{program}.exe")
    } else {
        program.to_string()
    };
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(&name))
        .find(|path| is_executable(path))
}

fn selected_tools<'a>(
    selected: &'a BTreeSet<&'static str>,
) -> impl Iterator<Item = (&'static str, &'static str, Option<&'static str>)> + 'a {
    LOGICAL_TOOLS
        .iter()
        .copied()
        .filter(|(logical, ..)| selected.contains(logical))
}

fn resolve_logical(program: &str, env_var: Option<&str>) -> Option<PathBuf> {
    env_var
        .and_then(std::env::var_os)
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .or_else(|| resolve_program(program))
}

fn runtime_watches(logical: &str, program: &Path, cwd: &Path) -> Vec<Watch> {
    match logical {
        "rustc" => probe(program, cwd, &["--print", "sysroot"])
            .map(|sysroot| {
                let sysroot = PathBuf::from(sysroot.trim());
                let mut watches = vec![
                    Watch::Files(sysroot.join("bin")),
                    Watch::Libs(sysroot.join("lib")),
                ];
                if let Some(home) = rustup_home() {
                    watches.push(Watch::File(home.join("settings.toml")));
                }
                watches
            })
            .unwrap_or_default(),
        "lean" => probe(program, cwd, &["--print-prefix"])
            .map(|prefix| {
                let prefix = PathBuf::from(prefix.trim());
                vec![
                    Watch::Files(prefix.join("bin")),
                    Watch::Libs(prefix.join("lib").join("lean")),
                ]
            })
            .unwrap_or_default(),
        "java" => probe(program, cwd, &["-XshowSettings:properties", "-version"])
            .and_then(|text| {
                text.lines()
                    .find_map(|line| line.trim().strip_prefix("java.home = ").map(PathBuf::from))
            })
            .map(|home| {
                vec![
                    Watch::Files(home.join("bin")),
                    Watch::Files(home.join("lib")),
                ]
            })
            .unwrap_or_default(),
        "kani" => kani_sibling_paths(program)
            .into_iter()
            .map(Watch::File)
            .collect(),
        "verus" => program
            .canonicalize()
            .ok()
            .and_then(|canon| canon.parent().map(|dir| vec![Watch::Files(dir.into())]))
            .unwrap_or_default(),
        "python" => probe(program, cwd, &["-I", "-B", "-c", PYTHON_LOAD_SET_PROBE])
            .map(|text| {
                text.lines()
                    .filter_map(|line| {
                        let (kind, path) = line.split_once('\t')?;
                        let path = PathBuf::from(path);
                        Some(match kind {
                            "tree" => Watch::Tree(path),
                            "files" => Watch::Files(path),
                            "hooks" => Watch::Hooks(path),
                            "file" => Watch::File(path),
                            _ => return None,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
        _ => Vec::new(),
    }
    .into_iter()
    .filter_map(|watch| watch.canonical())
    .collect()
}

fn kani_sibling_paths(program: &Path) -> Vec<PathBuf> {
    program
        .canonicalize()
        .ok()
        .and_then(|canon| {
            canon
                .parent()
                .map(|dir| vec![dir.join("cargo-kani"), dir.join("cargo-kani.exe")])
        })
        .unwrap_or_default()
}

fn probe(program: &Path, cwd: &Path, args: &[&str]) -> Option<String> {
    let mut command = Command::new(program);
    crate::process::clean_environment(&mut command);
    let output = command.current_dir(cwd).args(args).output().ok()?;
    output.status.success().then(|| {
        String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr)
    })
}

fn rustup_home() -> Option<PathBuf> {
    std::env::var_os("RUSTUP_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
                .map(|home| PathBuf::from(home).join(".rustup"))
        })
}

impl Watch {
    fn canonical(self) -> Option<Self> {
        let canon = |path: &Path, dir: bool| {
            path.canonicalize()
                .ok()
                .filter(|canon| canon.is_dir() == dir && !is_broad_system_dir(canon))
        };
        Some(match self {
            Self::File(path) => Self::File(canon(&path, false)?),
            Self::Files(path) => Self::Files(canon(&path, true)?),
            Self::Libs(path) => Self::Libs(canon(&path, true)?),
            Self::Tree(path) => Self::Tree(canon(&path, true)?),
            Self::Hooks(path) => Self::Hooks(canon(&path, true)?),
        })
    }
}

fn is_broad_system_dir(dir: &Path) -> bool {
    [
        "/bin",
        "/sbin",
        "/usr/bin",
        "/usr/sbin",
        "/usr/local/bin",
        "/usr/local/sbin",
    ]
    .iter()
    .any(|sys| dir == Path::new(sys))
}

fn scan(watches: &BTreeSet<Watch>) -> Result<BTreeMap<PathBuf, SpecDigest>, String> {
    let mut paths = BTreeSet::new();
    for watch in watches {
        match watch {
            Watch::File(path) => {
                paths.insert(path.clone());
            }
            Watch::Files(dir) => collect(dir, false, &|_| true, &mut paths)?,
            Watch::Libs(dir) => collect(dir, false, &is_shared_library, &mut paths)?,
            Watch::Tree(dir) => collect(dir, true, &|_| true, &mut paths)?,
            Watch::Hooks(dir) => collect(dir, false, &is_python_hook, &mut paths)?,
        }
    }
    paths
        .into_iter()
        .filter(|path| path.exists())
        .map(|path| Ok((path.clone(), hash_file(&path)?)))
        .collect()
}

fn collect(
    dir: &Path,
    recursive: bool,
    keep: &dyn Fn(&str) -> bool,
    out: &mut BTreeSet<PathBuf>,
) -> Result<(), String> {
    let read_error =
        |e: std::io::Error| format!("failed to read watched dir {}: {e}", dir.display());
    for entry in fs::read_dir(dir).map_err(read_error)? {
        let entry = entry.map_err(read_error)?;
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let kind = entry.file_type().map_err(read_error)?;
        if kind.is_dir() {
            if recursive && name != "site-packages" && name != "dist-packages" {
                collect(&path, true, keep, out)?;
            }
        } else if keep(&name) {
            if let Ok(canon) = path.canonicalize() {
                if canon.is_file() {
                    out.insert(canon);
                }
            }
        }
    }
    Ok(())
}

fn is_shared_library(name: &str) -> bool {
    [".so", ".dylib", ".dll"]
        .iter()
        .any(|ext| name.ends_with(ext))
        || name.contains(".so.")
}

fn is_python_hook(name: &str) -> bool {
    name.ends_with(".pth") || name == "sitecustomize.py" || name == "usercustomize.py"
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
    let bytes = fs::read(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    Ok(SpecDigest::from_bytes(sha256_bytes(&bytes)))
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

    fn cheap_tools() -> BTreeSet<&'static str> {
        BTreeSet::from(["cargo", "node", "npm"])
    }

    #[test]
    fn unchanged_snapshot_verifies_and_resolves_spawned_programs() {
        let dir = TempDir::new("stable");
        let bin = dir.path().join("fake-checker");
        fs::write(&bin, b"ok").unwrap();

        let snap =
            ToolchainSnapshot::capture(dir.path(), cheap_tools(), &[dir.path().to_path_buf()])
                .unwrap();
        assert!(snap
            .watched_files
            .contains_key(&bin.canonicalize().unwrap()));
        for (logical, program, _) in selected_tools(&cheap_tools()) {
            assert_eq!(
                snap.tools.get(logical).map(|tool| tool.path.clone()),
                resolve_program(program).map(|path| path.canonicalize().unwrap()),
                "{logical}"
            );
        }
        snap.verify_unchanged().unwrap();
    }

    #[test]
    fn changed_watched_files_fail_closed() {
        for (filename, edit) in [("fake-checker", "modified:"), ("evil.pth", "added:")] {
            let dir = TempDir::new("changed");
            fs::write(dir.path().join("fake-checker"), b"v1").unwrap();
            let snap =
                ToolchainSnapshot::capture(dir.path(), cheap_tools(), &[dir.path().to_path_buf()])
                    .unwrap();
            fs::write(dir.path().join(filename), b"v2").unwrap();

            let err = snap.verify_unchanged().unwrap_err();
            assert!(err.contains(edit) && err.contains(filename), "{err}");
        }
    }

    #[test]
    fn python_load_set_covers_stdlib_and_hooks() {
        let Some(python) = resolve_program(PYTHON) else {
            return;
        };
        let watches = runtime_watches("python", &python.canonicalize().unwrap(), Path::new("."));
        let tree = watches
            .iter()
            .any(|w| matches!(w, Watch::Tree(p) if p.join("os.py").is_file()));
        let hooks = watches.iter().any(|w| matches!(w, Watch::Hooks(_)));
        assert!(tree && hooks, "{watches:?}");
        let files = scan(&watches.into_iter().collect()).unwrap();
        assert!(files
            .keys()
            .any(|p| p.ends_with(Path::new("unittest").join("case.py"))));
    }

    #[test]
    fn kani_and_tlc_jar_watches_are_tracked() {
        let dir = TempDir::new("kani-tlc");
        let kani = dir.path().join("kani");
        let cargo_kani = dir.path().join("cargo-kani");
        fs::write(&kani, b"kani").unwrap();
        fs::write(&cargo_kani, b"cargo-kani").unwrap();

        let kani_watches = runtime_watches("kani", &kani, dir.path());
        assert!(kani_watches
            .contains(&Watch::File(cargo_kani.canonicalize().unwrap())));

        let logical: BTreeSet<&str> = selected_tools(&BTreeSet::from(["kani", "cargo-kani"]))
            .map(|(name, ..)| name)
            .collect();
        assert_eq!(logical, BTreeSet::from(["kani", "cargo-kani"]));
    }

    #[cfg(unix)]
    #[test]
    fn kani_and_verus_watch_canonical_sibling_dir() {
        let dir = TempDir::new("canon-siblings");
        let real_kani = dir.path().join("real-kani");
        let real_verus = dir.path().join("real-verus");
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&real_kani).unwrap();
        fs::create_dir_all(&real_verus).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();

        let kani_bin = real_kani.join("kani");
        let cargo_kani = real_kani.join("cargo-kani");
        fs::write(&kani_bin, b"kani").unwrap();
        fs::write(&cargo_kani, b"cargo-kani").unwrap();
        let kani_link = bin_dir.join("kani");
        std::os::unix::fs::symlink(&kani_bin, &kani_link).unwrap();

        let kani_watches = runtime_watches("kani", &kani_link, dir.path());
        assert!(kani_watches.contains(&Watch::File(cargo_kani.canonicalize().unwrap())));

        let verus_bin = real_verus.join("verus");
        fs::write(&verus_bin, b"verus").unwrap();
        let verus_link = bin_dir.join("verus");
        std::os::unix::fs::symlink(&verus_bin, &verus_link).unwrap();

        let verus_watches = runtime_watches("verus", &verus_link, dir.path());
        assert!(verus_watches.contains(&Watch::Files(real_verus.canonicalize().unwrap())));
    }

    #[cfg(unix)]
    #[test]
    fn tlc_jar_retarget_appearance_disappearance_and_edit_fail_closed() {
        struct EnvGuard(Option<std::ffi::OsString>);
        impl Drop for EnvGuard {
            fn drop(&mut self) {
                match &self.0 {
                    Some(val) => std::env::set_var("VERITY_TLC_JAR", val),
                    None => std::env::remove_var("VERITY_TLC_JAR"),
                }
            }
        }
        let _guard = EnvGuard(std::env::var_os("VERITY_TLC_JAR"));

        let dir = TempDir::new("tlc-jar");
        let jar_a = dir.path().join("a.jar");
        let jar_b = dir.path().join("b.jar");
        let link = dir.path().join("tla2tools.jar");
        fs::write(&jar_a, b"same-bytes").unwrap();
        fs::write(&jar_b, b"same-bytes").unwrap();
        std::os::unix::fs::symlink(&jar_a, &link).unwrap();
        std::env::set_var("VERITY_TLC_JAR", &link);

        let mut tools = BTreeMap::new();
        if let Some(raw_java) = resolve_logical("java", None) {
            let path = canonicalize_file(&raw_java).unwrap();
            let digest = hash_file(&path).unwrap();
            tools.insert("java".to_string(), ResolvedTool { path, digest });
        }

        let initial_path = canonicalize_file(&link).unwrap();
        let initial_digest = hash_file(&initial_path).unwrap();
        let snap = ToolchainSnapshot {
            selected: BTreeSet::from(["java"]),
            tools: tools.clone(),
            watched_files: BTreeMap::new(),
            watches: BTreeSet::new(),
            tlc_jar: Some(ResolvedTool {
                path: initial_path,
                digest: initial_digest,
            }),
            re_resolved_files: Vec::new(),
        };
        snap.verify_unchanged().unwrap();

        // Retarget symlink to a different file with identical bytes.
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&jar_b, &link).unwrap();
        let err = snap.verify_unchanged().unwrap_err();
        assert!(err.contains("VERITY_TLC_JAR now resolves to"), "{err}");

        // Restore symlink and modify jar content.
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&jar_a, &link).unwrap();
        fs::write(&jar_a, b"tampered-bytes").unwrap();
        let err = snap.verify_unchanged().unwrap_err();
        assert!(err.contains("modified VERITY_TLC_JAR"), "{err}");

        // Unset VERITY_TLC_JAR.
        std::env::remove_var("VERITY_TLC_JAR");
        let err = snap.verify_unchanged().unwrap_err();
        assert!(err.contains("VERITY_TLC_JAR no longer resolves"), "{err}");

        // Appearance when snapshot had no jar configured.
        let empty_snap = ToolchainSnapshot {
            selected: BTreeSet::from(["java"]),
            tools,
            watched_files: BTreeMap::new(),
            watches: BTreeSet::new(),
            tlc_jar: None,
            re_resolved_files: Vec::new(),
        };
        empty_snap.verify_unchanged().unwrap();
        std::env::set_var("VERITY_TLC_JAR", &link);
        let err = empty_snap.verify_unchanged().unwrap_err();
        assert!(err.contains("VERITY_TLC_JAR appeared"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn kani_sibling_symlink_retarget_and_edit_fail_closed() {
        let dir = TempDir::new("kani-sibling-retarget");
        let real_kani = dir.path().join("real-kani");
        let bin_dir = dir.path().join("bin");
        fs::create_dir_all(&real_kani).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();

        let kani_bin = real_kani.join("kani");
        let target_a = dir.path().join("cargo-kani-a");
        let target_b = dir.path().join("cargo-kani-b");
        let sibling_link = real_kani.join("cargo-kani");
        let kani_link = bin_dir.join("kani");
        fs::write(&kani_bin, b"kani").unwrap();
        fs::write(&target_a, b"same-bytes").unwrap();
        fs::write(&target_b, b"same-bytes").unwrap();
        std::os::unix::fs::symlink(&target_a, &sibling_link).unwrap();
        std::os::unix::fs::symlink(&kani_bin, &kani_link).unwrap();

        let siblings = kani_sibling_paths(&kani_link);
        let path = canonicalize_file(&siblings[0]).unwrap();
        let digest = hash_file(&path).unwrap();
        let watches: BTreeSet<Watch> = runtime_watches("kani", &kani_link, dir.path())
            .into_iter()
            .collect();
        let watched_files = scan(&watches).unwrap();
        let snap = ToolchainSnapshot {
            selected: BTreeSet::new(),
            tools: BTreeMap::new(),
            watched_files,
            watches,
            tlc_jar: None,
            re_resolved_files: vec![(siblings[0].clone(), ResolvedTool { path, digest })],
        };
        snap.verify_unchanged().unwrap();

        // Retarget sibling symlink to a different file with identical bytes while leaving old target untouched.
        fs::remove_file(&sibling_link).unwrap();
        std::os::unix::fs::symlink(&target_b, &sibling_link).unwrap();
        let err = snap.verify_unchanged().unwrap_err();
        assert!(err.contains("now resolves to"), "{err}");

        // Restore symlink and modify target content.
        fs::remove_file(&sibling_link).unwrap();
        std::os::unix::fs::symlink(&target_a, &sibling_link).unwrap();
        fs::write(&target_a, b"tampered").unwrap();
        let err = snap.verify_unchanged().unwrap_err();
        assert!(err.contains("modified sibling"), "{err}");

        // Remove sibling symlink altogether.
        fs::remove_file(&sibling_link).unwrap();
        let err = snap.verify_unchanged().unwrap_err();
        assert!(err.contains("is unreadable"), "{err}");
    }
}
