mod baseline;
mod test_runners;

use crate::process::{capture, clean_environment, Capture, Deadline};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;
pub use verity_core::check_policy::{
    parse_libtest, validate_lean_axioms, validate_tlc, validate_verus,
};
use verity_core::delegation::{CheckResult, CheckingOutcome};

pub(crate) use baseline::{
    baseline_cargo_targets, freeze_cargo_targets, freeze_runner_configs, validate_added_configs,
};
pub use baseline::{freeze_baseline, tracked, validate_added_runner_configs, validate_baseline};
pub use test_runners::run_test;

pub struct CheckContext<'a> {
    pub repo: &'a Path,
    pub checkout: &'a Path,
    pub evidence: &'a Path,
    pub timeout: Duration,
    pub cancelled: &'a AtomicBool,
}

pub fn failure(id: &str, reason: impl Into<String>) -> CheckResult {
    let reason = reason.into();
    CheckResult {
        id: id.into(),
        outcome: CheckingOutcome::Failed,
        unavailable: reason.starts_with("unavailable:"),
        reason,
        executed: 0,
        failed: 0,
        skipped: 0,
        case_ids: vec![],
        version: None,
        evidence: vec![],
        scope: None,
        assumptions: vec![],
        bounds: vec![],
    }
}

pub fn inside(root: &Path, relative: &str, directory: bool) -> Result<PathBuf, String> {
    verity_core::delegation::relative(relative, directory)?;
    let path = root
        .join(relative.trim_end_matches('/'))
        .canonicalize()
        .map_err(|e| format!("missing target {relative}: {e}"))?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    if !path.starts_with(&root) || (directory && !path.is_dir()) || (!directory && !path.is_file())
    {
        return Err(format!(
            "target escapes checkout or has wrong file type: {relative}"
        ));
    }
    Ok(path)
}

pub(super) fn command(program: &str, cwd: &Path) -> Command {
    let mut command = Command::new(program);
    clean_environment(&mut command);
    command.current_dir(cwd);
    command
}

pub(super) fn checker_program(
    variable: &str,
    checkout_root: &Path,
    default: Option<&str>,
) -> Result<String, String> {
    if std::env::var_os(variable).is_none() {
        if let Some(fallback) = default {
            return Ok(fallback.to_string());
        }
    }
    crate::verifiers::configured_checker_path(variable, checkout_root)
        .map_err(|e| e.to_string())?
        .into_os_string()
        .into_string()
        .map_err(|_| format!("unavailable: {variable} path is not UTF-8"))
}

pub(crate) fn external_native_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    if let Some(text) = path.to_str() {
        if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{unc}"));
        }
        if let Some(native) = text.strip_prefix(r"\\?\") {
            return PathBuf::from(native);
        }
    }
    path.to_path_buf()
}

pub(super) fn run(
    context: &CheckContext<'_>,
    deadline: &Deadline,
    command: &mut Command,
    stem: &str,
) -> Result<Capture, String> {
    let remaining = deadline.remaining(context.cancelled).map_err(|err| {
        if err.contains("wall-clock timeout") {
            format!("{err} (phase: {stem})")
        } else {
            err
        }
    })?;
    capture(
        command,
        &context.evidence.join(stem),
        remaining,
        context.cancelled,
    )
}

pub(super) fn finalize_check_outcome(
    deadline: &Deadline,
    cancelled: &AtomicBool,
    outcome: Result<(), String>,
) -> Result<(), String> {
    match deadline.abort_signal(cancelled) {
        verity_core::AbortSignal::Cancelled => Err("cancelled".into()),
        verity_core::AbortSignal::TimedOut => match outcome {
            Err(reason) if reason.contains("wall-clock timeout") => Err(reason),
            _ => Err("delegation wall-clock timeout".into()),
        },
        verity_core::AbortSignal::None => outcome,
    }
}

pub(super) fn version(
    context: &CheckContext<'_>,
    deadline: &Deadline,
    cwd: &Path,
    program: &str,
    args: &[&str],
    stem: &str,
) -> Result<String, String> {
    let output = run(context, deadline, command(program, cwd).args(args), stem)?;
    if !output.status.success() {
        return Err(format!(
            "unavailable: {program} version query failed ({}): {}{}",
            output.status, output.stdout, output.stderr
        ));
    }
    let version = format!("{}{}", output.stdout, output.stderr)
        .trim()
        .to_string();
    if version.is_empty() {
        return Err(format!("unavailable: {program} did not report a version"));
    }
    Ok(version)
}

pub(super) fn evidence_files(directory: &Path, prefix: &str) -> Vec<String> {
    fn collect(directory: &Path, files: &mut Vec<String>) {
        for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                collect(&entry.path(), files);
            } else if kind.is_file()
                && [
                    "report.json",
                    "checker.stdout",
                    "checker.stderr",
                    "checker.phase.jsonl",
                ]
                .iter()
                .any(|name| entry.file_name() == *name)
            {
                files.push(entry.path().to_string_lossy().into_owned());
            }
        }
    }
    let mut files = vec![];
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let Some(suffix) = name.to_str().and_then(|name| name.strip_prefix(prefix)) else {
            continue;
        };
        if !suffix.is_empty() && !suffix.starts_with(['-', '.']) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_file() {
            files.push(entry.path().to_string_lossy().into_owned());
        } else if kind.is_dir() {
            collect(&entry.path(), &mut files);
        }
    }
    files.sort();
    files
}
