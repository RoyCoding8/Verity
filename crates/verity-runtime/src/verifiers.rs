use crate::process::Capture;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{env, fs};
pub(crate) use verity_core::kani_export::discover_kani_proofs;
use verity_core::kani_export::{
    classify_kani_export_with_crate, no_checker_evidence, KaniProofTarget,
};
#[cfg(test)]
use verity_core::RelPath;
use verity_core::{CheckerVerdict, VerdictStatus};

pub(crate) type KaniTarget = KaniProofTarget;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifierError {
    NotAvailable(String),
    Io(String),
}
impl std::fmt::Display for VerifierError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAvailable(reason) => write!(f, "unavailable: {reason}"),
            Self::Io(reason) => write!(f, "checker execution failed: {reason}"),
        }
    }
}
impl std::error::Error for VerifierError {}

const KANI_CRATE: &str = "verity_candidate";
static NEXT_KANI_RUN: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn run_kani_proof_native(
    worktree_dir: &Path,
    target: &KaniTarget,
    evidence: &Path,
    timeout: std::time::Duration,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<CheckerVerdict, VerifierError> {
    let worktree_dir = canonical_path(worktree_dir)?;
    let program = configured_checker_path("VERITY_KANI", &worktree_dir)?;
    let source_path = worktree_dir.join(target.source.as_str());
    if canonical_path(&source_path)? != source_path || !source_path.is_file() {
        return Ok(no_checker_evidence(
            VerdictStatus::InvalidReport,
            "Kani proof source must be a regular file in the worktree",
        ));
    }

    let run_dir = evidence.join(format!(
        "formal-kani-{}-{}",
        std::process::id(),
        NEXT_KANI_RUN.fetch_add(1, Ordering::Relaxed),
    ));
    fs::create_dir(&run_dir).map_err(checker_io)?;
    capture_kani_verdict(
        &program,
        &worktree_dir,
        &source_path,
        &run_dir,
        target,
        timeout,
        cancelled,
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KaniMode {
    Standalone,
    Cargo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct KaniInvocation {
    mode: KaniMode,
    program: PathBuf,
    args: Vec<String>,
}

fn binary_name_matches(path: &Path, name: &str) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|base| {
            base.eq_ignore_ascii_case(name) || base.eq_ignore_ascii_case(&format!("{name}.exe"))
        })
}

fn build_kani_invocation(
    worktree_dir: &Path,
    source_path: &Path,
    run_dir: &Path,
    report_path: &Path,
    target: &KaniTarget,
    kani_program: &Path,
    cargo_kani_env: Option<&str>,
) -> Result<KaniInvocation, VerifierError> {
    let manifest_path = worktree_dir.join("Cargo.toml");
    let has_cargo_manifest = manifest_path.is_file();
    let in_src =
        target.source.as_str().starts_with("src/") || target.source.as_str().starts_with("tests/");
    let is_cargo_kani_bin = binary_name_matches(kani_program, "cargo-kani");
    let cargo_env_enabled = cargo_kani_env
        .is_some_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"));

    if has_cargo_manifest && in_src && (cargo_env_enabled || is_cargo_kani_bin) {
        let program = if let Some(raw_path) = cargo_kani_env
            .filter(|v| cargo_env_enabled && *v != "1" && !v.eq_ignore_ascii_case("true"))
        {
            independent_checker_file(Path::new(raw_path), worktree_dir, "VERITY_CARGO_KANI")?
        } else if is_cargo_kani_bin || binary_name_matches(kani_program, "cargo") {
            kani_program.to_path_buf()
        } else if let Some(sibling) = kani_program
            .parent()
            .map(|dir| dir.join("cargo-kani"))
            .filter(|p| p.is_file())
        {
            independent_checker_file(&sibling, worktree_dir, "VERITY_CARGO_KANI")?
        } else {
            return Err(VerifierError::NotAvailable(
                "VERITY_CARGO_KANI must be an absolute path to a regular file outside the candidate worktree"
                    .into(),
            ));
        };

        let mut args = Vec::new();
        if binary_name_matches(&program, "cargo") {
            args.push("kani".to_string());
        }
        args.extend([
            "--manifest-path".to_string(),
            path_arg(&manifest_path)?.to_string(),
            "-Z".to_string(),
            "unstable-options".to_string(),
            "--harness".to_string(),
            target.name.clone(),
            "--target-dir".to_string(),
            path_arg(run_dir)?.to_string(),
            "--export-json".to_string(),
            path_arg(report_path)?.to_string(),
        ]);
        if target.source.as_str().starts_with("tests/") {
            args.push("--tests".into());
        }
        return Ok(KaniInvocation {
            mode: KaniMode::Cargo,
            program,
            args,
        });
    }

    Ok(KaniInvocation {
        mode: KaniMode::Standalone,
        program: kani_program.to_path_buf(),
        args: vec![
            "-Z".to_string(),
            "unstable-options".to_string(),
            "--harness".to_string(),
            target.name.clone(),
            "--crate-name".to_string(),
            KANI_CRATE.to_string(),
            "--target-dir".to_string(),
            path_arg(run_dir)?.to_string(),
            "--export-json".to_string(),
            path_arg(report_path)?.to_string(),
            path_arg(source_path)?.to_string(),
        ],
    })
}

fn capture_kani_verdict(
    program: &Path,
    worktree_dir: &Path,
    source_path: &Path,
    run_dir: &Path,
    target: &KaniTarget,
    timeout: std::time::Duration,
    cancelled: &std::sync::atomic::AtomicBool,
) -> Result<CheckerVerdict, VerifierError> {
    let report_path = run_dir.join("report.json");
    let cargo_kani_env = env::var("VERITY_CARGO_KANI").ok();
    let invocation = build_kani_invocation(
        worktree_dir,
        source_path,
        run_dir,
        &report_path,
        target,
        program,
        cargo_kani_env.as_deref(),
    )?;
    let isolated_cargo_home = if invocation.mode == KaniMode::Cargo {
        reject_ancestor_cargo_config(worktree_dir).map_err(VerifierError::NotAvailable)?;
        Some(IsolatedCargoHome::new(worktree_dir).map_err(VerifierError::Io)?)
    } else {
        None
    };
    let arg_refs: Vec<&str> = invocation.args.iter().map(String::as_str).collect();
    let mut command = std::process::Command::new(&invocation.program);
    command.args(&arg_refs).current_dir(worktree_dir);
    crate::process::clean_environment(&mut command);
    if let Some(ref home) = isolated_cargo_home {
        command.env("CARGO_HOME", home.path());
    }
    let captured =
        crate::process::capture(&mut command, &run_dir.join("checker"), timeout, cancelled)
            .map_err(|reason| match reason.strip_prefix("unavailable: ") {
                Some(reason) => VerifierError::NotAvailable(reason.into()),
                None => VerifierError::Io(reason),
            })?;
    let expected_crate = match invocation.mode {
        KaniMode::Standalone => Some(KANI_CRATE),
        KaniMode::Cargo => None,
    };
    let worktree_native = crate::checks::external_native_path(worktree_dir);
    let worktree_str = worktree_native.to_string_lossy();
    match fs::symlink_metadata(&report_path) {
        Ok(metadata) if metadata.is_file() => {
            let raw = fs::read_to_string(&report_path).map_err(checker_io)?;
            Ok(classify_kani_export_with_crate(
                &raw,
                captured.status.code(),
                &worktree_str,
                target,
                expected_crate,
            ))
        }
        Ok(_) => Ok(no_checker_evidence(
            VerdictStatus::InvalidReport,
            "Kani report is not a regular file",
        )),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(no_checker_evidence(
            VerdictStatus::Inconclusive,
            format!(
                "Kani produced no report (exit {:?}): {}",
                captured.status.code(),
                checker_diagnostic(&captured),
            ),
        )),
        Err(error) => Err(checker_io(error)),
    }
}

fn checker_diagnostic(captured: &Capture) -> String {
    let output = if captured.stderr.trim().is_empty() {
        captured.stdout.as_str()
    } else {
        captured.stderr.as_str()
    };
    let line = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("no checker output");
    line.chars().take(240).collect()
}

fn checker_io(error: std::io::Error) -> VerifierError {
    VerifierError::Io(error.to_string())
}

fn canonical_path(path: &Path) -> Result<PathBuf, VerifierError> {
    path.canonicalize()
        .map_err(|error| VerifierError::Io(format!("{}: {error}", path.display())))
}

fn path_arg(path: &Path) -> Result<&str, VerifierError> {
    path.to_str()
        .ok_or_else(|| VerifierError::Io("checker path is not UTF-8".to_string()))
}

pub(crate) fn independent_checker_file(
    path: &Path,
    worktree_dir: &Path,
    role: &str,
) -> Result<PathBuf, VerifierError> {
    if path.is_absolute() {
        let canonical = path.canonicalize().map_err(|error| {
            VerifierError::NotAvailable(format!("{role} {}: {error}", path.display()))
        })?;
        if canonical.is_file() && !canonical.starts_with(worktree_dir) {
            return Ok(canonical);
        }
    }
    Err(VerifierError::NotAvailable(format!(
        "{role} must be an absolute path to a regular file outside the candidate worktree"
    )))
}

pub(crate) fn configured_checker_path(
    variable: &str,
    worktree_dir: &Path,
) -> Result<PathBuf, VerifierError> {
    let path = env::var_os(variable)
        .ok_or_else(|| VerifierError::NotAvailable(format!("{variable} is unset")))?;
    independent_checker_file(Path::new(&path), worktree_dir, variable)
}

struct IsolatedCargoHome {
    path: PathBuf,
}

impl IsolatedCargoHome {
    fn new(checkout: &Path) -> Result<Self, String> {
        use std::sync::atomic::AtomicU64;
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let checkout_digest =
            verity_core::SpecDigest::of_spec(&checkout.to_string_lossy()).to_hex();
        let dir = env::temp_dir().join(format!(
            "verity-kani-cargo-home-{}-{}-{seq}",
            std::process::id(),
            &checkout_digest[..12],
        ));
        fs::create_dir_all(&dir)
            .map_err(|e| format!("failed to create isolated cargo home dir: {e}"))?;
        let canonical = crate::checks::external_native_path(&dir.canonicalize().unwrap_or(dir));
        let host_cargo_home = env::var_os("CARGO_HOME")
            .map(PathBuf::from)
            .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo")))
            .or_else(|| env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join(".cargo")));
        if let Some(host_home) = host_cargo_home {
            for cache_dir in ["registry", "git"] {
                let src = host_home.join(cache_dir);
                if src.is_dir() {
                    let dst = canonical.join(cache_dir);
                    #[cfg(unix)]
                    let _ = std::os::unix::fs::symlink(&src, &dst);
                    #[cfg(windows)]
                    let _ = std::process::Command::new(
                        &(env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())
                            + r"\System32\cmd.exe"),
                    )
                    .current_dir(&canonical)
                    .args(["/C", "mklink", "/J"])
                    .arg(crate::checks::external_native_path(&dst))
                    .arg(crate::checks::external_native_path(&src))
                    .output();
                }
            }
        }
        Ok(Self { path: canonical })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for IsolatedCargoHome {
    fn drop(&mut self) {
        for cache_dir in ["registry", "git"] {
            let link = self.path.join(cache_dir);
            #[cfg(unix)]
            let _ = fs::remove_file(&link);
            #[cfg(windows)]
            let _ = fs::remove_dir(&link);
        }
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn reject_ancestor_cargo_config(checkout: &Path) -> Result<(), String> {
    let canonical = checkout
        .canonicalize()
        .map_err(|e| format!("failed to canonicalize checkout for Cargo config check: {e}"))?;
    for ancestor in canonical.ancestors().skip(1) {
        let cargo_dir = ancestor.join(".cargo");
        for name in ["config", "config.toml"] {
            let candidate = cargo_dir.join(name);
            if candidate.symlink_metadata().is_ok() {
                return Err(format!(
                    "rejected ancestor Cargo config outside checkout: {}",
                    candidate.display()
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checker_files_require_independent_absolute_paths() {
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let worktree = canonical_path(&manifest_dir.join("src")).unwrap();
        assert!(independent_checker_file(Path::new("Cargo.toml"), &worktree, "checker").is_err());
        assert!(
            independent_checker_file(&worktree.join("verifiers.rs"), &worktree, "checker").is_err()
        );
        let independent = manifest_dir.join("Cargo.toml");
        assert_eq!(
            independent_checker_file(&independent, &worktree, "checker").unwrap(),
            canonical_path(&independent).unwrap(),
        );
    }

    #[test]
    fn kani_invocation_selects_cargo_or_standalone_mode() {
        let base = env::temp_dir().join(format!("verity-kani-inv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let wt = base.join("wt");
        let bin_dir = base.join("bin");
        fs::create_dir_all(wt.join("src")).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();
        fs::write(wt.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        let src_file = wt.join("src/lib.rs");
        fs::write(&src_file, "#[kani::proof] fn verify_ok() {}\n").unwrap();
        let root_file = wt.join("proof.rs");
        fs::write(&root_file, "#[kani::proof] fn verify_ok() {}\n").unwrap();
        let fake_cargo = bin_dir.join("cargo");
        fs::write(&fake_cargo, "#!/bin/sh\n").unwrap();

        let run_dir = wt.join(".verity-kani-0");
        let report_path = run_dir.join("report.json");
        let src_target = KaniTarget {
            name: "verify_ok".to_string(),
            source: RelPath::parse("src/lib.rs").unwrap(),
            line: 1,
            probes: Vec::new(),
        };
        let root_target = KaniTarget {
            name: "verify_ok".to_string(),
            source: RelPath::parse("proof.rs").unwrap(),
            line: 1,
            probes: Vec::new(),
        };

        let standalone = build_kani_invocation(
            &wt,
            &src_file,
            &run_dir,
            &report_path,
            &src_target,
            Path::new("/usr/local/bin/kani"),
            None,
        )
        .unwrap();
        assert_eq!(standalone.mode, KaniMode::Standalone);
        assert!(standalone.args.contains(&"--crate-name".to_string()));
        assert!(standalone
            .args
            .contains(&src_file.to_string_lossy().into_owned()));

        let cargo_bin = build_kani_invocation(
            &wt,
            &src_file,
            &run_dir,
            &report_path,
            &src_target,
            Path::new("/usr/local/bin/cargo-kani"),
            None,
        )
        .unwrap();
        assert_eq!(cargo_bin.mode, KaniMode::Cargo);
        assert_eq!(
            cargo_bin.program,
            PathBuf::from("/usr/local/bin/cargo-kani")
        );
        assert!(cargo_bin.args.contains(&"--manifest-path".to_string()));
        assert!(!cargo_bin.args.contains(&"--crate-name".to_string()));
        assert!(!cargo_bin.args.contains(&"kani".to_string()));

        let cargo_env = build_kani_invocation(
            &wt,
            &src_file,
            &run_dir,
            &report_path,
            &src_target,
            Path::new("/usr/local/bin/kani"),
            Some(fake_cargo.to_str().unwrap()),
        )
        .unwrap();
        assert_eq!(cargo_env.mode, KaniMode::Cargo);
        assert_eq!(cargo_env.args.first().map(String::as_str), Some("kani"));
        assert!(cargo_env.args.contains(&"--manifest-path".to_string()));

        let non_abs = build_kani_invocation(
            &wt,
            &src_file,
            &run_dir,
            &report_path,
            &src_target,
            Path::new("/usr/local/bin/kani"),
            Some("cargo"),
        );
        assert!(non_abs.is_err());

        let outside_src = build_kani_invocation(
            &wt,
            &root_file,
            &run_dir,
            &report_path,
            &root_target,
            Path::new("/usr/local/bin/cargo-kani"),
            Some("1"),
        )
        .unwrap();
        assert_eq!(outside_src.mode, KaniMode::Standalone);

        fs::remove_file(wt.join("Cargo.toml")).unwrap();
        let no_manifest = build_kani_invocation(
            &wt,
            &src_file,
            &run_dir,
            &report_path,
            &src_target,
            Path::new("/usr/local/bin/cargo-kani"),
            Some("1"),
        )
        .unwrap();
        assert_eq!(no_manifest.mode, KaniMode::Standalone);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn kani_cargo_isolation_blocks_ancestor_config_and_creates_home() {
        let base = env::temp_dir().join(format!("verity-kani-iso-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let checkout = base.join("checkout");
        fs::create_dir_all(&checkout).unwrap();
        reject_ancestor_cargo_config(&checkout).unwrap();

        let home = IsolatedCargoHome::new(&checkout).unwrap();
        assert!(home.path().is_dir());
        let home_path = home.path().to_path_buf();
        drop(home);
        assert!(!home_path.exists());

        fs::create_dir_all(base.join(".cargo")).unwrap();
        fs::write(base.join(".cargo/config.toml"), "[net]\noffline = true\n").unwrap();
        assert!(reject_ancestor_cargo_config(&checkout).is_err());

        let _ = fs::remove_dir_all(&base);
    }
}
