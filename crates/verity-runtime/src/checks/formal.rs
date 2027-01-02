use super::{
    capture_evidence_digest, checker_program, classify_infrastructure_code, command, compact_line,
    evidence_files, external_native_path, failure, files_evidence_digest, finalize_check_outcome,
    infra_blocked, inside, proof_obligation, run, run_with_stdout, tracked, version, CheckContext,
};
use crate::process::{Capture, Deadline};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use verity_core::check_policy::{
    tlc_distinct_states, tlc_help_version, validate_lean_axioms, validate_tlc,
    validate_tlc_module_cone, validate_tlc_obligations, validate_verus_typed, VerusValidationError,
};
use verity_core::delegation::{
    CheckResult, CheckingOutcome, ClaimScope, CounterexampleV1, FormalAdapter, FormalCheck,
    Obligation, ReplayStatus,
};
use verity_core::hygiene::{
    extract_rust_include_paths, hygiene_lint_lean, hygiene_lint_rust, hygiene_lint_tlc,
    hygiene_lint_verus, hygiene_lint_worker_cfg, is_ident_byte, parse_rust_string_literal,
    rust_tokens_from_stripped, skip_rust_literal, strip_rust_source,
    validate_lean_elaboration_boundary,
};
use verity_core::{CommitOid, RelPath, VerdictStatus};

const LEAN_TRUSTED_CHECKER: &str = include_str!("../../resources/verity-trusted-check.lean");
const LEAN_ALLOW_UNSANDBOXED_ENV: &str = "VERITY_LEAN_ALLOW_UNSANDBOXED_EXPORT";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LeanReplayBackend {
    LakeCheckParanoid,
    DegradedExportNoSandbox,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LeanExitClass {
    Passed,
    ProofFailure,
    InfraBlocked,
}

pub(super) fn classify_lean_replay_exit(code: Option<i32>) -> LeanExitClass {
    match code {
        Some(0) => LeanExitClass::Passed,
        Some(1) => LeanExitClass::ProofFailure,
        _ => LeanExitClass::InfraBlocked,
    }
}

pub(super) fn select_lean_replay_backend(
    is_linux: bool,
    has_lake_check: bool,
    allow_unsandboxed_export: bool,
) -> Result<LeanReplayBackend, String> {
    match (is_linux, has_lake_check, allow_unsandboxed_export) {
        (true, true, _) => Ok(LeanReplayBackend::LakeCheckParanoid),
        (true, false, _) => Err("unavailable: Lean replay requires `lake check`, which runs the project in a bwrap sandbox".into()),
        (false, _, true) => Ok(LeanReplayBackend::DegradedExportNoSandbox),
        (false, _, false) => Err(format!(
            "unavailable: Lean replay requires Linux sandboxing (bwrap); set {LEAN_ALLOW_UNSANDBOXED_ENV}=1 to opt into degraded export replay"
        )),
    }
}

pub(super) fn lean_replay_command(
    backend: LeanReplayBackend,
    project: &Path,
    export_path: &Path,
) -> Command {
    let mut cmd = command("lake", project);
    match backend {
        LeanReplayBackend::LakeCheckParanoid => cmd.args(["check", "--paranoid"]),
        LeanReplayBackend::DegradedExportNoSandbox => cmd
            .args(["check", "--from-export"])
            .arg(export_path)
            .arg("--inadvisably-no-sandbox"),
    };
    cmd
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LakeRootMapping {
    pub(super) module: String,
    pub(super) src_dir: String,
}

impl LakeRootMapping {
    pub(super) fn expected_source_path(&self) -> String {
        let rel_module = format!("{}.lean", self.module.replace('.', "/"));
        let dir = self.src_dir.trim().trim_matches('/').replace('\\', "/");
        if dir.is_empty() || dir == "." {
            rel_module
        } else {
            format!("{dir}/{rel_module}")
        }
    }
}

fn join_src_dir(pkg: &str, lib: &str) -> String {
    let parts: Vec<&str> = [pkg, lib]
        .into_iter()
        .flat_map(|s| s.split(['/', '\\']))
        .map(str::trim)
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect();
    if parts.is_empty() {
        ".".to_owned()
    } else {
        parts.join("/")
    }
}

pub(super) fn lake_default_root_mappings_toml(lakefile: &str) -> Vec<LakeRootMapping> {
    let Ok(config) = lakefile.parse::<toml::Table>() else {
        return Vec::new();
    };
    let pkg_src_dir = config
        .get("srcDir")
        .and_then(toml::Value::as_str)
        .unwrap_or(".");
    let strings = |value: Option<&toml::Value>| -> Vec<String> {
        value
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect()
    };
    let defaults = strings(config.get("defaultTargets"));
    config
        .get("lean_lib")
        .and_then(toml::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(toml::Value::as_table)
        .filter_map(|lib| Some((lib.get("name")?.as_str()?, lib)))
        .filter(|(name, _)| defaults.iter().any(|d| d == name))
        .flat_map(|(name, lib)| {
            let src_dir = match lib.get("srcDir").and_then(toml::Value::as_str) {
                Some(lib_dir) => join_src_dir(pkg_src_dir, lib_dir),
                None => join_src_dir(pkg_src_dir, "."),
            };
            let roots = match lib.get("roots") {
                None => vec![name.to_owned()],
                Some(value) => value
                    .as_array()
                    .and_then(|items| {
                        items
                            .iter()
                            .map(|v| v.as_str().map(str::to_owned))
                            .collect::<Option<Vec<_>>>()
                    })
                    .unwrap_or_default(),
            };
            roots.into_iter().map(move |module| LakeRootMapping {
                module,
                src_dir: src_dir.clone(),
            })
        })
        .collect()
}

fn parse_lean_quoted_string(s: &str) -> Option<String> {
    let s = s.trim();
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    Some(inner.to_owned())
}

fn parse_lean_roots_array(s: &str) -> Vec<String> {
    let Some(start) = s.find("#[") else {
        return Vec::new();
    };
    let rest = &s[start + 2..];
    let Some(end) = rest.find(']') else {
        return Vec::new();
    };
    rest[..end]
        .split(',')
        .filter_map(|item| {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                return None;
            }
            if let Some(mod_name) = trimmed.strip_prefix('`') {
                Some(mod_name.trim().to_owned())
            } else {
                parse_lean_quoted_string(trimmed)
            }
        })
        .collect()
}

pub(super) fn lake_default_root_mappings_lean(lakefile: &str) -> Vec<LakeRootMapping> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        None,
        Package,
        DefaultLib,
        OtherLib,
    }
    let mut section = Section::None;
    let mut pkg_src_dir = String::from(".");
    let mut next_is_default = false;
    let mut current_name: Option<String> = None;
    let mut current_src_dir: Option<String> = None;
    let mut current_roots: Option<Vec<String>> = None;
    let mut libs: Vec<(String, Option<String>, Option<Vec<String>>)> = Vec::new();

    let flush = |section: Section,
                 name: &mut Option<String>,
                 src_dir: &mut Option<String>,
                 roots: &mut Option<Vec<String>>,
                 libs: &mut Vec<(String, Option<String>, Option<Vec<String>>)>| {
        if section == Section::DefaultLib {
            if let Some(lib_name) = name.take() {
                libs.push((lib_name, src_dir.take(), roots.take()));
            }
        }
        *name = None;
        *src_dir = None;
        *roots = None;
    };

    for raw_line in lakefile.lines() {
        let mut line = raw_line.split("--").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("@[default_target]") {
            next_is_default = true;
            line = rest.trim();
            if line.is_empty() {
                continue;
            }
        }
        if let Some(rest) = line.strip_prefix("package ") {
            let _ = rest;
            flush(
                section,
                &mut current_name,
                &mut current_src_dir,
                &mut current_roots,
                &mut libs,
            );
            section = Section::Package;
            next_is_default = false;
            continue;
        }
        if let Some(rest) = line.strip_prefix("lean_lib ") {
            flush(
                section,
                &mut current_name,
                &mut current_src_dir,
                &mut current_roots,
                &mut libs,
            );
            let lib_name = rest
                .split_whitespace()
                .next()
                .unwrap_or("")
                .trim_matches('"')
                .trim_matches('«')
                .trim_matches('»')
                .to_owned();
            section = if next_is_default {
                Section::DefaultLib
            } else {
                Section::OtherLib
            };
            next_is_default = false;
            current_name = (!lib_name.is_empty()).then_some(lib_name);
            continue;
        }
        if let Some((key, val)) = line.split_once(":=") {
            let key = key.trim();
            match (section, key) {
                (Section::Package, "srcDir") => {
                    if let Some(dir) = parse_lean_quoted_string(val) {
                        pkg_src_dir = dir;
                    }
                }
                (Section::DefaultLib, "srcDir") => {
                    current_src_dir = parse_lean_quoted_string(val);
                }
                (Section::DefaultLib, "roots") => {
                    current_roots = Some(parse_lean_roots_array(val));
                }
                _ => {}
            }
        }
    }
    flush(
        section,
        &mut current_name,
        &mut current_src_dir,
        &mut current_roots,
        &mut libs,
    );

    libs.into_iter()
        .flat_map(|(name, src_dir, roots)| {
            let dir = match src_dir {
                Some(lib_dir) => join_src_dir(&pkg_src_dir, &lib_dir),
                None => join_src_dir(&pkg_src_dir, "."),
            };
            let modules = roots.unwrap_or_else(|| vec![name]);
            modules.into_iter().map(move |module| LakeRootMapping {
                module,
                src_dir: dir.clone(),
            })
        })
        .collect()
}

fn load_lake_default_root_mappings(project: &Path) -> Result<Vec<LakeRootMapping>, String> {
    let toml_path = project.join("lakefile.toml");
    let lean_path = project.join("lakefile.lean");
    if toml_path.is_file() {
        let content = fs::read_to_string(&toml_path).map_err(|e| e.to_string())?;
        Ok(lake_default_root_mappings_toml(&content))
    } else if lean_path.is_file() {
        let content = fs::read_to_string(&lean_path).map_err(|e| e.to_string())?;
        Ok(lake_default_root_mappings_lean(&content))
    } else {
        Err("unavailable: Lean replay requires lakefile.toml or lakefile.lean".into())
    }
}

fn lean_target_module_name(
    target_rel: &str,
    mappings: &[LakeRootMapping],
) -> Result<String, String> {
    let normalized = target_rel.trim_end_matches('/').replace('\\', "/");
    let normalized = normalized.strip_prefix("./").unwrap_or(&normalized);
    if !normalized.ends_with(".lean") {
        return Err("Lean targets must be module .lean files".into());
    }
    let module = mappings
        .iter()
        .find(|m| m.expected_source_path() == normalized)
        .map(|m| m.module.clone())
        .or_else(|| {
            mappings.iter().find_map(|m| {
                let dir = m.src_dir.trim().trim_matches('/').replace('\\', "/");
                if dir.is_empty() || dir == "." {
                    return None;
                }
                let prefix = format!("{dir}/");
                normalized
                    .strip_prefix(&prefix)
                    .and_then(|s| s.strip_suffix(".lean"))
                    .map(|s| s.replace('/', "."))
            })
        })
        .unwrap_or_else(|| {
            normalized
                .strip_suffix(".lean")
                .unwrap_or(normalized)
                .replace('/', ".")
        });
    if module
        .split('.')
        .any(|part| part.is_empty() || !part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    {
        return Err("unsupported Lean module path".into());
    }
    if module.split('.').next() == Some("VerityTrustedCheck") {
        return Err("reserved Lean checker module".into());
    }
    Ok(module)
}

/// Root modules of the `lakefile.toml` default targets, the only modules `lake check` replays.
#[cfg(test)]
pub(super) fn lake_default_roots(lakefile: &str) -> BTreeSet<String> {
    lake_default_root_mappings_toml(lakefile)
        .into_iter()
        .map(|m| m.module)
        .collect()
}

pub(super) fn verify_lean_lake_root_targets(
    project: &Path,
    target_mappings: &[(String, String)],
) -> Result<(), String> {
    let mappings = load_lake_default_root_mappings(project)?;
    for (module, target_rel) in target_mappings {
        let matching: Vec<&LakeRootMapping> =
            mappings.iter().filter(|m| &m.module == module).collect();
        if matching.is_empty() {
            return Err(format!(
                "unavailable: lake check replays only default targets; list Lean module {module} as a root of a lean_lib named in lakefile defaultTargets"
            ));
        }
        let target_canonical = project
            .join(target_rel)
            .canonicalize()
            .map_err(|e| format!("Lean target {target_rel} could not be canonicalized: {e}"))?;
        for mapping in matching {
            let expected_rel = mapping.expected_source_path();
            let resolved_canonical = project
                .join(&expected_rel)
                .canonicalize()
                .map_err(|e| {
                    format!(
                        "Lean lakefile srcDir resolves module {module} to {expected_rel}, which does not exist: {e}"
                    )
                })?;
            if resolved_canonical != target_canonical {
                return Err(format!(
                    "Lean lakefile srcDir resolves module {module} to {expected_rel}, which does not match target {target_rel}"
                ));
            }
        }
    }
    Ok(())
}

fn lake_subcommand_available(
    context: &CheckContext<'_>,
    deadline: &Deadline,
    project_native: &Path,
    env: &BTreeMap<String, String>,
    subcommand: &str,
    log_stem: &str,
) -> bool {
    run(
        context,
        deadline,
        command("lake", project_native)
            .envs(env)
            .args([subcommand, "--help"]),
        log_stem,
    )
    .is_ok_and(|out| out.status.success())
}

pub(super) fn tlc_model_command(
    project: &Path,
    jar: &Path,
    config: &Path,
    model: &Path,
) -> Command {
    let mut command = command("java", &external_native_path(project));
    command
        .arg("-cp")
        .arg(external_native_path(jar))
        .args(["tlc2.TLC", "-workers", "1", "-config"])
        .arg(external_native_path(config))
        .arg(external_native_path(model));
    command
}

pub(super) fn verus_command(
    program: &str,
    project: &Path,
    target_path: &Path,
    dep_info_path: &Path,
) -> Command {
    let mut cmd = command(program, project);
    cmd.arg(target_path)
        .arg(format!("--emit=dep-info={}", dep_info_path.display()));
    cmd
}

pub(super) fn kani_require_cover_vacuity(probes_satisfied: usize) -> Result<(), String> {
    if probes_satisfied == 0 {
        return Err("vacuous harness: 0 SATISFIED kani::cover! properties".into());
    }
    Ok(())
}

pub(super) fn parse_dep_info_paths(content: &str) -> Vec<String> {
    // Join backslash line continuations (`\` immediately before `\n` or `\r\n`).
    let mut joined = String::with_capacity(content.len());
    let normalized = content.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    for (idx, line) in lines.iter().enumerate() {
        if let Some(prefix) = line.strip_suffix('\\') {
            // Only treat an odd number of trailing backslashes as a continuation.
            let backslashes = line.bytes().rev().take_while(|&b| b == b'\\').count();
            if backslashes % 2 == 1 {
                joined.push_str(prefix);
                joined.push(' ');
                continue;
            }
        }
        joined.push_str(line);
        if idx + 1 < lines.len() {
            joined.push('\n');
        }
    }

    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    for line in joined.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // Find the first unescaped ':' that separates target from prerequisites.
        let bytes = trimmed.as_bytes();
        let mut sep = None;
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' && bytes.get(i + 1) == Some(&b' ') {
                i += 2;
                continue;
            }
            if bytes[i] == b':' {
                let next_is_sep = bytes.get(i + 1).is_some_and(|&b| b == b'\\' || b == b'/');
                if !next_is_sep {
                    sep = Some(i);
                    break;
                }
            }
            i += 1;
        }
        let Some(colon_idx) = sep else {
            continue;
        };
        let rhs = &trimmed[colon_idx + 1..];
        let mut token = String::new();
        let mut chars = rhs.chars().peekable();
        while let Some(ch) = chars.next() {
            match ch {
                '\\' if chars.peek() == Some(&' ') => {
                    token.push(' ');
                    chars.next();
                }
                c if c.is_ascii_whitespace() => {
                    if !token.is_empty() {
                        if seen.insert(token.clone()) {
                            result.push(token.clone());
                        }
                        token.clear();
                    }
                }
                c => token.push(c),
            }
        }
        if !token.is_empty() && seen.insert(token.clone()) {
            result.push(token);
        }
    }
    result
}

fn dep_info_exempt_roots(project: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Ok(output) = command("rustc", project)
        .args(["--print", "sysroot"])
        .output()
    {
        if output.status.success() {
            let sysroot = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if !sysroot.is_empty() {
                if let Ok(canonical) = Path::new(&sysroot).canonicalize() {
                    roots.push(canonical);
                }
            }
        }
    }
    let cargo_home = std::env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cargo")));
    if let Some(home) = cargo_home {
        let registry = home.join("registry");
        if let Ok(canonical) = registry.canonicalize() {
            roots.push(canonical);
        }
    }
    roots
}

pub(super) fn classify_and_verify_dep_info(
    dep_info: &str,
    dep_base_dir: &Path,
    checkout_root: &Path,
    exempt_roots: &[PathBuf],
) -> Result<Vec<(String, PathBuf)>, String> {
    let mut inside_paths = Vec::new();
    for raw in parse_dep_info_paths(dep_info) {
        let raw_path = Path::new(&raw);
        let resolved = if raw_path.is_absolute() {
            raw_path.to_path_buf()
        } else {
            dep_base_dir.join(raw_path)
        };
        let canonical = resolved
            .canonicalize()
            .map_err(|e| format!("dep-info path '{raw}' could not be canonicalized: {e}"))?;
        if canonical.starts_with(checkout_root) {
            let rel = canonical
                .strip_prefix(checkout_root)
                .unwrap_or(&canonical)
                .to_string_lossy()
                .replace('\\', "/");
            inside_paths.push((rel, canonical));
        } else if exempt_roots.iter().any(|root| canonical.starts_with(root)) {
            continue;
        } else {
            return Err(format!(
                "dep-info dependency escapes checker checkout: {}",
                canonical.display()
            ));
        }
    }
    Ok(inside_paths)
}

fn is_precompiled_lean_artifact(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.contains(".olean") || name.ends_with(".ir") || name.ends_with(".ilean")
        })
}

fn repo_relative_path(project_dir: &str, path: &str) -> String {
    let project = project_dir.trim_end_matches('/');
    let path = path.trim_end_matches('/');
    if project == "." {
        path.to_owned()
    } else {
        format!("{project}/{path}")
    }
}

fn path_in_project(path: &str, project_dir: &str) -> bool {
    let project = project_dir.trim_end_matches('/');
    project == "." || path == project || path.starts_with(&format!("{project}/"))
}

fn normalize_checkout_relative(raw_path: &str, checkout_root: &Path) -> String {
    let raw_norm = raw_path.trim().replace('\\', "/");
    for root in [
        external_native_path(checkout_root),
        checkout_root.to_path_buf(),
    ] {
        let root_norm = root
            .to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_owned();
        if let Some(rel) = raw_norm
            .strip_prefix(&root_norm)
            .and_then(|rest| rest.strip_prefix('/'))
        {
            return rel.to_owned();
        }
    }
    raw_norm
}

pub(super) fn format_lean_preflight_error(
    output: &str,
    checkout_root: &Path,
    target_paths: &BTreeSet<String>,
) -> String {
    let mut diagnostics = Vec::new();
    for line in output.lines() {
        let Some(start) = line.find("VERITY_PREFLIGHT|") else {
            continue;
        };
        let parts: Vec<&str> = line[start..].splitn(6, '|').collect();
        if parts.len() != 6 {
            continue;
        }
        let kind = parts[1].trim();
        let rel = normalize_checkout_relative(parts[2], checkout_root);
        let line_no = parts[3].trim();
        let col_no = parts[4].trim();
        let detail = parts[5].trim();
        let scope_note = if target_paths.contains(&rel) {
            ""
        } else {
            " (outside requested targets)"
        };
        let msg = match kind {
            "unsupported_import" => format!(
                "Lean preflight rejected unsupported Lean candidate import '{detail}' at {rel}:{line_no}:{col_no}{scope_note}"
            ),
            "unsupported_command" => format!(
                "Lean preflight rejected unsupported Lean candidate command '{detail}' at {rel}:{line_no}:{col_no}{scope_note}"
            ),
            _ => continue,
        };
        if !diagnostics.contains(&msg) {
            diagnostics.push(msg);
        }
    }
    if diagnostics.is_empty() {
        format!(
            "Lean candidate syntax outside supported declaration subset: {}",
            compact_line(output, 240)
        )
    } else {
        diagnostics.join("; ")
    }
}

pub(crate) fn validate_base_formal_artifacts(
    repo: &Path,
    base: &CommitOid,
    checks: &[FormalCheck],
    write_scope: &[String],
) -> Result<(), String> {
    let blobs = super::baseline::tracked_blobs(repo, base)?;
    let mut required: Vec<(String, &str, &str)> = Vec::new();
    for check in checks {
        let project = check.project_dir.trim_end_matches('/');
        for artifact in &check.artifacts {
            let art_path = artifact.path.trim_end_matches('/');
            let rel = if project == "." {
                art_path.to_owned()
            } else {
                format!("{project}/{art_path}")
            };
            if write_scope
                .iter()
                .any(|scope| verity_core::scope::within_str(&rel, scope))
            {
                continue;
            }
            let oid = blobs.get(&rel).ok_or_else(|| {
                format!(
                    "formal artifact '{rel}' is not tracked in base_ref; contract artifacts pin existing Git-tracked files rather than creating them"
                )
            })?;
            required.push((rel, oid.as_str(), artifact.content.as_str()));
        }
    }
    if required.is_empty() {
        return Ok(());
    }
    let oids: Vec<&str> = required.iter().map(|(_, oid, _)| *oid).collect();
    let contents = crate::git::cat_file_batch(repo, &oids).map_err(|e| e.to_string())?;
    for (rel, oid, expected) in required {
        let bytes = contents
            .get(oid)
            .ok_or_else(|| format!("formal artifact blob could not be read: {rel} ({oid})"))?;
        let text = String::from_utf8_lossy(bytes);
        if text.replace("\r\n", "\n") != expected.replace("\r\n", "\n") {
            return Err(format!(
                "formal artifact '{rel}' content does not match base_ref; contract artifacts pin existing Git-tracked files rather than creating or overwriting them"
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_formal_artifacts(
    checkout: &Path,
    checks: &[FormalCheck],
) -> Result<(), String> {
    for check in checks {
        let project = inside(checkout, &check.project_dir, true)?;
        for artifact in &check.artifacts {
            let path = inside(&project, &artifact.path, false)?;
            let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
            if text.replace("\r\n", "\n") != artifact.content.replace("\r\n", "\n") {
                return Err(format!(
                    "main-owned formal artifact changed: {}",
                    artifact.path
                ));
            }
        }
    }
    Ok(())
}

pub fn run_formal(context: &CheckContext<'_>, check: &FormalCheck, index: usize) -> CheckResult {
    run_formal_with_phase(context, check, index, |_| {})
}

pub(crate) fn run_formal_with_phase(
    context: &CheckContext<'_>,
    check: &FormalCheck,
    index: usize,
    mut on_phase: impl FnMut(&str),
) -> CheckResult {
    let deadline = Deadline::new(Instant::now(), context.timeout);
    let stem = format!("formal-{index}");
    let mut result = failure(&check.id, "formal adapter did not complete");
    result.scope = Some(check.scope);
    let mut confirmed_bound = None;
    let outcome = (|| -> Result<(), String> {
        let project = inside(context.checkout, &check.project_dir, true)?;
        let checkout_root = context.checkout.canonicalize().map_err(|e| e.to_string())?;
        validate_formal_artifacts(context.checkout, std::slice::from_ref(check))?;
        if check.adapter == FormalAdapter::Tlaps {
            return Err("unavailable: TLAPS adapter is not implemented".into());
        }
        if !check.assumptions.is_empty() {
            return Err(
                "declared formal assumptions cannot be reconciled with checker evidence".into(),
            );
        }
        let expected_states = check.expected_tlc_reachable_states()?;
        let target_paths: BTreeSet<String> = check
            .targets
            .iter()
            .map(|path| repo_relative_path(&check.project_dir, path))
            .collect();
        let declared_paths: BTreeSet<String> = check
            .artifacts
            .iter()
            .map(|artifact| repo_relative_path(&check.project_dir, &artifact.path))
            .chain(target_paths.iter().cloned())
            .collect();
        let mut paths: BTreeSet<_> = tracked(
            context.repo,
            &crate::git::read_ref(context.checkout, "HEAD")
                .map_err(|e| e.to_string())?
                .ok_or("missing checker HEAD")?,
        )?
        .into_iter()
        .collect();
        paths.extend(declared_paths.iter().cloned());
        let mut lean_sources = Vec::new();
        let mut pending_rust: Vec<(String, PathBuf)> = Vec::new();
        for path in &paths {
            let candidate_path = Path::new(path);
            let candidate_ext = candidate_path
                .extension()
                .and_then(|v| v.to_str())
                .unwrap_or_default();
            let relevant = declared_paths.contains(path)
                || (candidate_ext == "rs"
                    && matches!(check.adapter, FormalAdapter::Kani | FormalAdapter::Verus))
                || (check.adapter == FormalAdapter::Lean
                    && path_in_project(path, &check.project_dir)
                    && is_precompiled_lean_artifact(candidate_path))
                || (check.adapter == FormalAdapter::Tlc && candidate_ext == "tla");
            if !relevant {
                continue;
            }
            let source_path = inside(context.checkout, path, false)?;
            if check.adapter == FormalAdapter::Lean && is_precompiled_lean_artifact(&source_path) {
                return Err(format!(
                    "unavailable: Lean candidate precompiled modules are unsupported: {path}"
                ));
            }
            let extension = source_path
                .extension()
                .and_then(|v| v.to_str())
                .unwrap_or_default();
            if extension == "rs"
                && matches!(check.adapter, FormalAdapter::Kani | FormalAdapter::Verus)
            {
                pending_rust.push((path.clone(), source_path));
                continue;
            }
            if !["lean", "tla"].contains(&extension) {
                continue;
            }
            let source = fs::read_to_string(&source_path).map_err(|e| e.to_string())?;
            let local = if check.project_dir == "." {
                path.as_str()
            } else {
                path.strip_prefix(&format!("{}/", check.project_dir.trim_end_matches('/')))
                    .unwrap_or(path)
            };
            if check.adapter == FormalAdapter::Lean && extension == "lean" {
                if !hygiene_lint_lean(path, &source).is_clean() {
                    return Err(format!("Lean admission/axiom hygiene rejected {path}"));
                }
                validate_lean_elaboration_boundary(&source)
                    .map_err(|reason| format!("{reason}: {path}"))?;
                if local != "lakefile.lean" {
                    lean_sources.push(source_path.clone());
                }
            }
            if check.adapter == FormalAdapter::Tlc
                && extension == "tla"
                && !hygiene_lint_tlc(path, &source).is_clean()
            {
                return Err(format!(
                    "unavailable: TLC module assumptions require a separately qualified policy: {path}"
                ));
            }
        }
        let pinned_artifacts: BTreeSet<String> = check
            .artifacts
            .iter()
            .map(|a| repo_relative_path(&check.project_dir, &a.path.replace('\\', "/")))
            .collect();
        let mut scanned_rust = BTreeSet::new();
        while let Some((rel_path, source_path)) = pending_rust.pop() {
            if !scanned_rust.insert(source_path.clone()) {
                continue;
            }
            let source = fs::read_to_string(&source_path).map_err(|e| e.to_string())?;
            if !pinned_artifacts.contains(&rel_path) {
                if let Some(violation) = hygiene_lint_worker_cfg(&rel_path, &source)
                    .violations
                    .first()
                {
                    return Err(format!(
                        "formal hygiene {}:{} {}",
                        rel_path, violation.line, violation.detail
                    ));
                }
            }
            if check.adapter == FormalAdapter::Kani {
                if let Some(violation) = hygiene_lint_rust(&rel_path, &source).violations.first() {
                    return Err(format!(
                        "formal hygiene {}:{} {}",
                        rel_path, violation.line, violation.detail
                    ));
                }
            }
            if check.adapter == FormalAdapter::Verus
                && !hygiene_lint_verus(&rel_path, &source).is_clean()
            {
                return Err(format!(
                    "Verus admission/assumption hygiene rejected {rel_path}"
                ));
            }
            if let Some(parent) = source_path.parent() {
                let file_stem = source_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .filter(|s| !matches!(*s, "mod" | "lib" | "main"));
                for (kind, inc) in extract_rust_include_paths(&source)
                    .into_iter()
                    .map(|p| ("include!", p))
                    .chain(
                        extract_rust_path_attr_targets(&source, file_stem)
                            .into_iter()
                            .map(|p| ("#[path]", p)),
                    )
                {
                    let candidate = parent.join(&inc);
                    let canonical = candidate.canonicalize().map_err(|e| {
                        format!(
                            "formal hygiene {rel_path}: unresolvable {kind} '{inc}': {e}"
                        )
                    })?;
                    if !canonical.starts_with(&checkout_root) || !canonical.is_file() {
                        return Err(format!(
                            "formal hygiene {rel_path}: {kind} '{inc}' escapes checkout or is not a file"
                        ));
                    }
                    if !scanned_rust.contains(&canonical) {
                        let inc_rel = canonical
                            .strip_prefix(&checkout_root)
                            .unwrap_or(&canonical)
                            .to_string_lossy()
                            .replace('\\', "/");
                        pending_rust.push((inc_rel, canonical));
                    }
                }
            }
        }
        match check.adapter {
            FormalAdapter::Kani => {
                on_phase("version");
                let program = checker_program("VERITY_KANI", &checkout_root, None)?;
                result.version = Some(version(
                    context,
                    &deadline,
                    &project,
                    &program,
                    &["--version"],
                    &format!("{stem}-version"),
                )?);
                let mut sources = vec![];
                for target in &check.targets {
                    sources.push((
                        RelPath::parse(target).map_err(|e| e.to_string())?,
                        fs::read_to_string(inside(&project, target, false)?)
                            .map_err(|e| e.to_string())?,
                    ));
                }
                let discovered = crate::verifiers::discover_kani_proofs(&sources);
                for obligation in &check.obligations {
                    let matching: Vec<_> = discovered
                        .iter()
                        .filter(|target| target.name == obligation.name)
                        .collect();
                    if matching.len() != 1 {
                        return Err(format!(
                            "Kani obligation missing or ambiguous: {}",
                            obligation.name
                        ));
                    }
                    let proof_evidence = context.evidence.join(format!("{stem}-kani"));
                    fs::create_dir_all(&proof_evidence).map_err(|e| e.to_string())?;
                    on_phase("proof_check");
                    let verdict = crate::verifiers::run_kani_proof_native(
                        &project,
                        matching[0],
                        &proof_evidence,
                        deadline.remaining(context.cancelled)?,
                        context.cancelled,
                    )
                    .map_err(|e| e.to_string())?;
                    result.executed += 1;
                    if verdict.status != VerdictStatus::Pass {
                        result.failed += 1;
                        let proof_files = evidence_files(context.evidence, &format!("{stem}-kani"));
                        let evidence_digest = files_evidence_digest(&proof_files, &verdict.reason);
                        let summary = compact_line(&verdict.reason, 200);
                        let counterexample = match verdict.status {
                            VerdictStatus::Counterexample => CounterexampleV1::BoundedAssertion {
                                check_id: check.id.clone(),
                                harness: obligation.name.clone(),
                                property: summary.clone(),
                                bound: check.bounds.first().cloned(),
                                scope: check.scope,
                                replay: ReplayStatus::Untried,
                                evidence_digest,
                            },
                            VerdictStatus::Inconclusive => infra_blocked(
                                &check.id,
                                "kani",
                                "kani_inconclusive",
                                check.scope,
                                evidence_digest,
                            ),
                            VerdictStatus::InvalidReport => infra_blocked(
                                &check.id,
                                "kani",
                                "kani_invalid_report",
                                check.scope,
                                evidence_digest,
                            ),
                            VerdictStatus::Pass => unreachable!(),
                        };
                        result.counterexamples.push(counterexample);
                        return Err(format!(
                            "Kani {}: {} (see evidence logs for {stem}-kani)",
                            obligation.name, summary
                        ));
                    }
                    if let Err(vacuity_err) = kani_require_cover_vacuity(verdict.probes_satisfied) {
                        result.failed += 1;
                        let proof_files = evidence_files(context.evidence, &format!("{stem}-kani"));
                        let evidence_digest = files_evidence_digest(&proof_files, &vacuity_err);
                        result.counterexamples.push(infra_blocked(
                            &check.id,
                            "kani",
                            "kani_vacuous_cover",
                            check.scope,
                            evidence_digest,
                        ));
                        return Err(format!(
                            "Kani {}: {vacuity_err} (see evidence logs for {stem}-kani)",
                            obligation.name
                        ));
                    }
                }
            }
            FormalAdapter::Lean => {
                if check.targets.is_empty() {
                    return Err("Lean requires at least one .lean target".into());
                }
                let project_native = external_native_path(&project);
                on_phase("version");
                let lean_version = version(
                    context,
                    &deadline,
                    &project_native,
                    "lake",
                    &["env", "lean", "--version"],
                    &format!("{stem}-version"),
                )?;
                result.version = Some(lean_version.clone());
                on_phase("environment");
                let lake = run(
                    context,
                    &deadline,
                    command("lake", &project_native).arg("env"),
                    &format!("{stem}-environment"),
                )?;
                if !lake.status.success() {
                    return Err("Lean Lake environment resolution failed".into());
                }
                let mut environment: BTreeMap<String, String> = lake
                    .stdout
                    .lines()
                    .filter_map(|line| line.split_once('='))
                    .map(|(key, value)| (key.to_string(), value.to_string()))
                    .collect();
                let checker_dir = context.evidence.join(format!("{stem}-lean-checker"));
                let modules = context.evidence.join(format!("{stem}-lean-modules"));
                fs::create_dir(&checker_dir).map_err(|e| e.to_string())?;
                fs::create_dir(&modules).map_err(|e| e.to_string())?;
                let checker_dir =
                    external_native_path(&checker_dir.canonicalize().map_err(|e| e.to_string())?);
                let modules =
                    external_native_path(&modules.canonicalize().map_err(|e| e.to_string())?);
                let mut search_path = vec![checker_dir.clone(), modules.clone()];
                search_path.extend(std::env::split_paths(&std::ffi::OsString::from(
                    environment
                        .get("LEAN_PATH")
                        .ok_or("Lake did not report LEAN_PATH")?,
                )));
                environment.insert(
                    "LEAN_PATH".into(),
                    std::env::join_paths(search_path)
                        .map_err(|e| e.to_string())?
                        .to_string_lossy()
                        .into_owned(),
                );
                let trusted = checker_dir.join("VerityTrustedCheck.lean");
                let trusted_olean = trusted.with_extension("olean");
                on_phase("helper_compile");
                fs::write(&trusted, LEAN_TRUSTED_CHECKER).map_err(|e| e.to_string())?;
                let compiled = run(
                    context,
                    &deadline,
                    command("lean", &project_native)
                        .envs(&environment)
                        .arg("--root")
                        .arg(&checker_dir)
                        .arg("-o")
                        .arg(&trusted_olean)
                        .arg(&trusted),
                    &format!("{stem}-trusted"),
                )?;
                if !compiled.status.success() {
                    result.counterexamples.push(infra_blocked(
                        &check.id,
                        "lean",
                        "trusted_checker_compile_failed",
                        check.scope,
                        capture_evidence_digest(&compiled),
                    ));
                    return Err(format!(
                        "Lean trusted checker did not compile ({}; see evidence logs for {stem}-trusted)",
                        compiled.status
                    ));
                }
                let preflight = checker_dir.join("VeritySourcePreflight.lean");
                let mut source = "import VerityTrustedCheck\n".to_string();
                for path in lean_sources {
                    let native = external_native_path(&path);
                    let path = serde_json::to_string(&native.to_string_lossy())
                        .map_err(|e| e.to_string())?;
                    source.push_str(&format!("run_elab VerityTrustedCheck.checkSource {path}\n"));
                }
                on_phase("preflight");
                fs::write(&preflight, source).map_err(|e| e.to_string())?;
                let parsed = run(
                    context,
                    &deadline,
                    command("lean", &project_native)
                        .envs(&environment)
                        .arg(&preflight),
                    &format!("{stem}-source-preflight"),
                )?;
                if !parsed.status.success() {
                    let combined = format!("{}{}", parsed.stdout, parsed.stderr);
                    result.counterexamples.push(infra_blocked(
                        &check.id,
                        "lean",
                        "preflight_rejected",
                        check.scope,
                        capture_evidence_digest(&parsed),
                    ));
                    return Err(format_lean_preflight_error(
                        &combined,
                        &checkout_root,
                        &target_paths,
                    ));
                }
                on_phase("module_compile");
                let mut imported_modules = Vec::with_capacity(check.targets.len());
                let mut imported_targets = Vec::with_capacity(check.targets.len());
                let lake_mappings = load_lake_default_root_mappings(&project).unwrap_or_default();
                for (number, target) in check.targets.iter().enumerate() {
                    let target = target.trim_end_matches('/');
                    let target_path = external_native_path(&inside(&project, target, false)?);
                    let module = lean_target_module_name(target, &lake_mappings)?;
                    let output_path = modules
                        .join(module.replace('.', "/"))
                        .with_extension("olean");
                    fs::create_dir_all(
                        output_path
                            .parent()
                            .ok_or("missing Lean module directory")?,
                    )
                    .map_err(|e| e.to_string())?;
                    let compiled = run(
                        context,
                        &deadline,
                        command("lean", &project_native)
                            .envs(&environment)
                            .arg("-o")
                            .arg(&output_path)
                            .arg(&target_path),
                        &format!("{stem}-{number}-module"),
                    )?;
                    if !compiled.status.success() {
                        let first = check.obligations.first();
                        result.counterexamples.push(proof_obligation(
                            check,
                            first
                                .map(|o| o.name.clone())
                                .unwrap_or_else(|| module.clone()),
                            first
                                .map(|o| compact_line(&o.statement, 200))
                                .unwrap_or_else(|| format!("compile Lean module {module}")),
                            capture_evidence_digest(&compiled),
                        ));
                        return Err(format!(
                            "Lean candidate module {module} did not compile ({}; see evidence logs for {stem}-{number}-module)",
                            compiled.status
                        ));
                    }
                    imported_targets.push((module.clone(), target.to_owned()));
                    imported_modules.push(module);
                }
                let allowed =
                    serde_json::to_string(&check.allowed_axioms).map_err(|e| e.to_string())?;
                let mut source = String::from("import VerityTrustedCheck\n");
                for module in &imported_modules {
                    source.push_str(&format!("import {module}\n"));
                }
                for obligation in &check.obligations {
                    source.push_str(&format!(
                        r#"run_elab VerityTrustedCheck.check ``{name} (<- `({statement})) {allowed}
"#,
                        statement = obligation.statement,
                        name = obligation.name
                    ));
                }
                on_phase("proof_check");
                let trusted = external_native_path(&checker_dir.join(format!("{stem}-check.lean")));
                fs::write(&trusted, source).map_err(|e| e.to_string())?;
                let output = run(
                    context,
                    &deadline,
                    command("lean", &project_native)
                        .envs(&environment)
                        .arg(&trusted),
                    &format!("{stem}-check"),
                )?;
                result.executed = check.obligations.len();
                if !output.status.success() {
                    result.failed = check.obligations.len().max(1);
                    let evidence_digest = capture_evidence_digest(&output);
                    for obligation in &check.obligations {
                        result.counterexamples.push(proof_obligation(
                            check,
                            &obligation.name,
                            compact_line(&obligation.statement, 200),
                            evidence_digest.clone(),
                        ));
                    }
                    return Err(format!(
                        "Lean statement check failed ({}; see evidence logs for {stem}-check)",
                        output.status
                    ));
                }
                if let Err(err) =
                    validate_lean_axioms(&output.stdout, &check.obligations, &check.allowed_axioms)
                {
                    result.failed = check.obligations.len().max(1);
                    let evidence_digest = capture_evidence_digest(&output);
                    for obligation in &check.obligations {
                        result.counterexamples.push(proof_obligation(
                            check,
                            &obligation.name,
                            compact_line(&err, 200),
                            evidence_digest.clone(),
                        ));
                    }
                    return Err(err);
                }
                on_phase("replay");
                let allow_unsandboxed_export = matches!(
                    std::env::var(LEAN_ALLOW_UNSANDBOXED_ENV).as_deref(),
                    Ok("1") | Ok("true")
                );
                let is_linux = cfg!(target_os = "linux");
                let has_lake_check = is_linux
                    && lake_subcommand_available(
                        context,
                        &deadline,
                        &project_native,
                        &environment,
                        "check",
                        &format!("{stem}-probe-lake-check"),
                    );
                let backend =
                    select_lean_replay_backend(is_linux, has_lake_check, allow_unsandboxed_export)?;
                let export_path = checker_dir.join(format!("{stem}-export.ndjson"));
                if backend == LeanReplayBackend::LakeCheckParanoid {
                    verify_lean_lake_root_targets(&project, &imported_targets)?;
                }
                if backend == LeanReplayBackend::DegradedExportNoSandbox {
                    if super::tripwire::resolve_program("env").is_none() {
                        return Err("unavailable: degraded Lean replay needs an `env` program on PATH for `lake check` (Git for Windows ships one in usr\\bin)".into());
                    }
                    let exported = run_with_stdout(
                        context,
                        &deadline,
                        command("lake", &project_native)
                            .envs(&environment)
                            .args(["env", "leanexport"])
                            .args(&imported_modules),
                        &format!("{stem}-leanexport"),
                        Some(&export_path),
                    )?;
                    if !exported.status.success() {
                        result.counterexamples.push(infra_blocked(
                            &check.id,
                            "lean",
                            "leanexport_failed",
                            check.scope,
                            capture_evidence_digest(&exported),
                        ));
                        return Err(format!(
                            "Lean export for degraded replay failed ({}; see evidence logs for {stem}-leanexport)",
                            exported.status
                        ));
                    }
                    result.assumptions.push(
                        "degraded_mode: Lean replay used --inadvisably-no-sandbox without OS sandboxing (bwrap)"
                            .into(),
                    );
                }
                let mut replay_cmd = lean_replay_command(backend, &project_native, &export_path);
                replay_cmd.envs(&environment);
                let replayed = run(
                    context,
                    &deadline,
                    &mut replay_cmd,
                    &format!("{stem}-replay"),
                )?;
                match classify_lean_replay_exit(replayed.status.code()) {
                    LeanExitClass::Passed => {}
                    LeanExitClass::ProofFailure => {
                        result.failed = check.obligations.len().max(1);
                        let evidence_digest = capture_evidence_digest(&replayed);
                        for obligation in &check.obligations {
                            result.counterexamples.push(proof_obligation(
                                check,
                                &obligation.name,
                                compact_line(&obligation.statement, 200),
                                evidence_digest.clone(),
                            ));
                        }
                        return Err(format!(
                            "Lean external replay failed proof obligation ({}; see evidence logs for {stem}-replay)",
                            replayed.status
                        ));
                    }
                    LeanExitClass::InfraBlocked => {
                        result.counterexamples.push(infra_blocked(
                            &check.id,
                            "lean",
                            "replay_infra_blocked",
                            check.scope,
                            capture_evidence_digest(&replayed),
                        ));
                        return Err(format!(
                            "Lean external replay infrastructure blocked ({}; see evidence logs for {stem}-replay)",
                            replayed.status
                        ));
                    }
                }
            }
            FormalAdapter::Verus => {
                let obligations = verus_obligation_targets(check)?;
                on_phase("version");
                let program = checker_program("VERITY_VERUS", &checkout_root, Some("verus"))?;
                result.version = Some(version(
                    context,
                    &deadline,
                    &project,
                    &program,
                    &["--version"],
                    &format!("{stem}-version"),
                )?);
                on_phase("proof_check");
                let mut verified_targets: BTreeMap<String, Vec<&Obligation>> = BTreeMap::new();
                for (obligation, target) in obligations {
                    verified_targets
                        .entry(target.to_owned())
                        .or_default()
                        .push(obligation);
                }
                let exempt_roots = dep_info_exempt_roots(&project);
                for (number, (target, target_obligations)) in
                    verified_targets.into_iter().enumerate()
                {
                    let target_path = inside(&project, &target, false)?;
                    let dep_info_path = context.evidence.join(format!("{stem}-{number}.d"));
                    let output = run(
                        context,
                        &deadline,
                        &mut verus_command(&program, &project, &target_path, &dep_info_path),
                        &format!("{stem}-{number}"),
                    )?;
                    result.executed += target_obligations.len();
                    if let Err(err) =
                        validate_verus_typed(&output.stdout, output.status.success(), false)
                    {
                        result.failed += target_obligations.len().max(1);
                        let evidence_digest = capture_evidence_digest(&output);
                        let first = target_obligations[0];
                        let ce = match err {
                            VerusValidationError::MissingSummary => infra_blocked(
                                &check.id,
                                "verus",
                                "missing_summary",
                                check.scope,
                                evidence_digest,
                            ),
                            VerusValidationError::MalformedSummary => infra_blocked(
                                &check.id,
                                "verus",
                                "malformed_summary",
                                check.scope,
                                evidence_digest,
                            ),
                            _ => proof_obligation(
                                check,
                                &first.name,
                                compact_line(&first.statement, 200),
                                evidence_digest,
                            ),
                        };
                        result.counterexamples.push(ce);
                        return Err(format!(
                            "Verus rejected obligations in {target}: {err} (see evidence logs for {stem}-{number})"
                        ));
                    }
                    let dep_info = fs::read_to_string(&dep_info_path).map_err(|e| {
                        format!("Verus did not emit dep-info for {target}: {e} (see evidence logs for {stem}-{number})")
                    })?;
                    let inside_deps = classify_and_verify_dep_info(
                        &dep_info,
                        &project,
                        &checkout_root,
                        &exempt_roots,
                    )?;
                    for (rel_path, canonical) in inside_deps {
                        if !scanned_rust.insert(canonical.clone()) {
                            continue;
                        }
                        let source = fs::read_to_string(&canonical).map_err(|e| e.to_string())?;
                        if !pinned_artifacts.contains(&rel_path) {
                            if let Some(violation) = hygiene_lint_worker_cfg(&rel_path, &source)
                                .violations
                                .first()
                            {
                                return Err(format!(
                                    "formal hygiene {}:{} {}",
                                    rel_path, violation.line, violation.detail
                                ));
                            }
                        }
                        if !hygiene_lint_verus(&rel_path, &source).is_clean() {
                            return Err(format!(
                                "Verus admission/assumption hygiene rejected dep-info file {rel_path}"
                            ));
                        }
                    }
                }
            }
            FormalAdapter::Tlc => {
                if check.scope != ClaimScope::Model {
                    return Err("unavailable: TLC adapter establishes model scope only; no code correspondence adapter".into());
                }
                if check.targets.len() != 2 {
                    return Err(
                        "TLC requires exactly one .tla model and one .cfg configuration".into(),
                    );
                }
                let model = check
                    .targets
                    .iter()
                    .find(|p| p.trim_end_matches('/').ends_with(".tla"))
                    .ok_or("TLC needs a main-owned .tla target")?;
                let config = check
                    .targets
                    .iter()
                    .find(|p| p.trim_end_matches('/').ends_with(".cfg"))
                    .ok_or("TLC needs a main-owned .cfg target")?;
                let cfg = fs::read_to_string(inside(&project, config, false)?)
                    .map_err(|e| e.to_string())?;
                validate_tlc_obligations(&cfg, &check.obligations)?;
                on_phase("version");
                let jar =
                    crate::verifiers::configured_checker_path("VERITY_TLC_JAR", &checkout_root)
                        .map_err(|e| e.to_string())?;
                let help = run(
                    context,
                    &deadline,
                    command("java", &external_native_path(&project))
                        .arg("-cp")
                        .arg(external_native_path(&jar))
                        .args(["tlc2.TLC", "-help"]),
                    &format!("{stem}-version"),
                )?;
                result.version = Some(tlc_help_version(
                    &format!("{}{}", help.stdout, help.stderr),
                    help.status.code(),
                )?);
                on_phase("proof_check");
                let output = run(
                    context,
                    &deadline,
                    &mut tlc_model_command(
                        &project,
                        &jar,
                        &inside(&project, config, false)?,
                        &inside(&project, model, false)?,
                    ),
                    &stem,
                )?;
                result.executed = check.obligations.len();
                if let Err(err) = validate_tlc_capture(&output) {
                    result.failed = check.obligations.len().max(1);
                    result.counterexamples.push(extract_tlc_counterexample(
                        &check.id,
                        &check.obligations,
                        &output,
                        check.scope,
                    ));
                    return Err(err);
                }
                let pinned_artifacts: BTreeSet<String> = check
                    .artifacts
                    .iter()
                    .map(|artifact| repo_relative_path(&check.project_dir, &artifact.path))
                    .collect();
                let tlc_combined_output = format!("{}\n{}", output.stdout, output.stderr);
                if let Err(err) = validate_tlc_module_cone(
                    &tlc_combined_output,
                    &external_native_path(&checkout_root).to_string_lossy(),
                    &pinned_artifacts,
                    expected_states.is_some(),
                ) {
                    result.failed = check.obligations.len().max(1);
                    result.counterexamples.push(infra_blocked(
                        &check.id,
                        "tlc",
                        "tlc_unpinned_module_without_bound",
                        check.scope,
                        capture_evidence_digest(&output),
                    ));
                    return Err(err);
                }
                if let Some(expected) = expected_states {
                    let bound = format!("reachable_states={expected}");
                    let observed = tlc_distinct_states(&output.stdout);
                    if observed != Some(expected.get()) {
                        result.failed = check.obligations.len().max(1);
                        result.counterexamples.push(CounterexampleV1::StateTrace {
                            check_id: check.id.clone(),
                            property: bound.clone(),
                            steps: vec![format!("expected {bound}, observed {observed:?}")],
                            scope: check.scope,
                            replay: ReplayStatus::Untried,
                            evidence_digest: capture_evidence_digest(&output),
                        });
                        return Err(format!(
                            "TLC declared bound disagrees with observed reachable states: {bound} (see evidence logs for {stem})"
                        ));
                    }
                    confirmed_bound = Some(bound);
                }
            }
            FormalAdapter::Tlaps => unreachable!("TLAPS adapter rejected before dispatch"),
        }
        if result.executed == 0 {
            return Err("zero formal obligations executed".into());
        }
        Ok(())
    })();
    result.evidence = evidence_files(context.evidence, &stem);
    match finalize_check_outcome(&deadline, context.cancelled, outcome) {
        Ok(()) => {
            result.outcome = CheckingOutcome::Passed;
            result.bounds.extend(confirmed_bound);
            result.reason =
                "main-owned obligations checked on the pinned candidate; scope and bounds apply"
                    .into();
        }
        Err(reason) => {
            result.unavailable = reason.starts_with("unavailable:");
            if result.counterexamples.is_empty() {
                result.counterexamples.push(infra_blocked(
                    &check.id,
                    formal_adapter_name(check.adapter),
                    classify_infrastructure_code(&reason),
                    check.scope,
                    files_evidence_digest(&result.evidence, &reason),
                ));
            }
            result.reason = reason;
        }
    }
    result
}

fn verus_decl_matches_name(tokens: &[(&str, usize)], name: &str) -> bool {
    let mut idx = 0;
    while let Some(&(tok, _)) = tokens.get(idx) {
        match tok {
            "pub" => {
                idx += 1;
                if tokens.get(idx).map(|(t, _)| *t) == Some("(") {
                    idx += 1;
                    let mut depth = 1usize;
                    while let Some(&(inner, _)) = tokens.get(idx) {
                        idx += 1;
                        if inner == "(" {
                            depth += 1;
                        } else if inner == ")" {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                    }
                    if depth != 0 {
                        return false;
                    }
                }
            }
            "proof" | "exec" | "open" | "closed" | "spec" | "broadcast" | "async" | "unsafe"
            | "const" => {
                idx += 1;
            }
            _ => break,
        }
    }
    tokens.get(idx).map(|(t, _)| *t) == Some("fn")
        && tokens.get(idx + 1).map(|(t, _)| *t) == Some(name)
}

pub(super) fn extract_rust_path_attr_targets(source: &str, file_stem: Option<&str>) -> Vec<String> {
    let stripped = strip_rust_source(source, false);
    let bytes = stripped.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut paths = Vec::new();
    let mut mod_stack: Vec<Option<String>> = Vec::new();
    while i < len {
        if let Some(next_i) = skip_rust_literal(bytes, i) {
            i = next_i;
            continue;
        }
        if bytes[i] == b'#' {
            let mut j = i + 1;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes.get(j) == Some(&b'[') {
                j += 1;
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if bytes.get(j..j + 4) == Some(b"path")
                    && bytes
                        .get(j + 4)
                        .is_some_and(|b| !b.is_ascii_alphanumeric() && *b != b'_')
                {
                    j += 4;
                    while j < len && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if bytes.get(j) == Some(&b'=') {
                        j += 1;
                        while j < len && bytes[j].is_ascii_whitespace() {
                            j += 1;
                        }
                        if let Some((path, next_i)) = parse_rust_string_literal(&stripped, j) {
                            let has_inline_mod = mod_stack.iter().any(Option::is_some);
                            let mut parts: Vec<&str> = Vec::new();
                            if has_inline_mod {
                                if let Some(stem) = file_stem {
                                    parts.push(stem);
                                }
                            }
                            parts.extend(mod_stack.iter().flatten().map(String::as_str));
                            let dir_prefix = parts.join("/");
                            let resolved = if dir_prefix.is_empty() {
                                path
                            } else {
                                format!("{dir_prefix}/{path}")
                            };
                            paths.push(resolved);
                            i = next_i;
                            continue;
                        }
                    }
                }
            }
        }
        if bytes.get(i..i + 3) == Some(b"mod")
            && (i == 0 || (!bytes[i - 1].is_ascii_alphanumeric() && bytes[i - 1] != b'_'))
            && bytes
                .get(i + 3)
                .is_some_and(|b| !b.is_ascii_alphanumeric() && *b != b'_')
        {
            let mut j = i + 3;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if bytes.get(j..j + 2) == Some(b"r#") {
                j += 2;
            }
            let name_start = j;
            while j < len && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                j += 1;
            }
            let name_end = j;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if name_end > name_start && bytes.get(j) == Some(&b'{') {
                let name = stripped[name_start..name_end].to_owned();
                mod_stack.push(Some(name));
                i = j + 1;
                continue;
            }
        }
        match bytes[i] {
            b'{' => mod_stack.push(None),
            b'}' => {
                mod_stack.pop();
            }
            _ => {}
        }
        i += 1;
    }
    paths
}

fn offset_is_in_rust_literal(source: &str, offset: usize) -> bool {
    let bytes = source.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && i <= offset {
        if let Some(end) = skip_rust_literal(bytes, i) {
            if offset >= i && offset < end {
                return true;
            }
            i = end;
            continue;
        }
        i += 1;
    }
    false
}

fn verus_obligation_enclosing_cfg(source_before: &str) -> Option<&'static str> {
    let stripped = strip_rust_source(source_before, true);
    let tokens = rust_tokens_from_stripped(&stripped);
    let at = |k: usize, want: &str| tokens.get(k).is_some_and(|(t, _)| *t == want);
    let mut stack: Vec<Option<&'static str>> = vec![None];
    let mut pending_cfg: Option<&'static str> = None;
    let mut pending_macro_rules = false;
    let mut macro_delim: Option<(&'static str, &'static str, &'static str, usize)> = None;
    let mut i = 0usize;
    while i < tokens.len() {
        let tok = tokens[i].0;
        if let Some((_, open_d, close_d, ref mut depth)) = macro_delim {
            if tok == open_d {
                *depth += 1;
            } else if tok == close_d {
                *depth -= 1;
                if *depth == 0 {
                    macro_delim = None;
                }
            }
            i += 1;
            continue;
        }
        if pending_macro_rules {
            match tok {
                "{" => {
                    macro_delim = Some(("macro_rules", "{", "}", 1));
                    pending_macro_rules = false;
                    pending_cfg = None;
                    i += 1;
                    continue;
                }
                "(" => {
                    macro_delim = Some(("macro_rules", "(", ")", 1));
                    pending_macro_rules = false;
                    pending_cfg = None;
                    i += 1;
                    continue;
                }
                "[" => {
                    macro_delim = Some(("macro_rules", "[", "]", 1));
                    pending_macro_rules = false;
                    pending_cfg = None;
                    i += 1;
                    continue;
                }
                ";" => {
                    pending_macro_rules = false;
                    pending_cfg = None;
                }
                _ => {}
            }
            i += 1;
            continue;
        }
        if tok == "macro_rules" && at(i + 1, "!") {
            pending_macro_rules = true;
            i += 2;
            continue;
        }
        if tok
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
            && tok.bytes().all(is_ident_byte)
            && !matches!(tok, "verus" | "verus_")
            && at(i + 1, "!")
        {
            let delim = match tokens.get(i + 2).map(|(t, _)| *t) {
                Some("{") => Some(("{", "}")),
                Some("(") => Some(("(", ")")),
                Some("[") => Some(("[", "]")),
                _ => None,
            };
            if let Some((open_d, close_d)) = delim {
                macro_delim = Some(("macro", open_d, close_d, 1));
                pending_cfg = None;
                i += 3;
                continue;
            }
        }
        if tok == "#" {
            let is_inner = at(i + 1, "!");
            let bracket = if is_inner { i + 2 } else { i + 1 };
            if at(bracket, "[") {
                let attr_kind = match tokens.get(bracket + 1).map(|(t, _)| *t) {
                    Some("cfg") => Some("cfg"),
                    Some("cfg_attr") => Some("cfg_attr"),
                    _ => None,
                };
                if let Some(kind) = attr_kind {
                    if is_inner {
                        if let Some(top) = stack.last_mut() {
                            *top = top.or(Some(kind));
                        }
                    } else {
                        pending_cfg = pending_cfg.or(Some(kind));
                    }
                }
                let mut depth = 1usize;
                i = bracket + 1;
                while i < tokens.len() && depth > 0 {
                    match tokens[i].0 {
                        "[" => depth += 1,
                        "]" => depth -= 1,
                        _ => {}
                    }
                    i += 1;
                }
                continue;
            }
        }
        match tok {
            "{" => stack.push(pending_cfg.take()),
            "}" => {
                pending_cfg = None;
                if stack.len() > 1 {
                    stack.pop();
                }
            }
            ";" => pending_cfg = None,
            _ => {}
        }
        i += 1;
    }
    if pending_macro_rules {
        return Some("macro_rules");
    }
    if let Some((kind, _, _, _)) = macro_delim {
        return Some(kind);
    }
    stack.into_iter().flatten().next().or(pending_cfg)
}

pub(super) fn verus_obligation_targets(
    check: &FormalCheck,
) -> Result<Vec<(&Obligation, &str)>, String> {
    let targets = check
        .targets
        .iter()
        .map(|path| {
            let path = path.trim_end_matches('/');
            let artifact = check
                .artifacts
                .iter()
                .find(|artifact| {
                    artifact.path.trim_end_matches('/') == path && path.ends_with(".rs")
                })
                .ok_or_else(|| format!("Verus target is not a frozen Rust artifact: {path}"))?;
            Ok((
                path,
                strip_rust_source(&artifact.content.replace("\r\n", "\n"), false),
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    if check.obligations.is_empty() {
        return Err("Verus requires at least one obligation".into());
    }
    check.obligations.iter().map(|obligation| {
        let statement = obligation.statement.replace("\r\n", "\n");
        let stripped_owned = strip_rust_source(statement.trim(), false);
        let stripped = stripped_owned.trim();
        let tokens = rust_tokens_from_stripped(stripped);
        let has_contract = verus_decl_matches_name(&tokens, &obligation.name)
            && tokens.iter().any(|(token, _)| *token == "ensures");
        let mut matched_paths = Vec::new();
        for (path, source) in &targets {
            let scan_source = strip_rust_source(source, true);
            let definitions = rust_tokens_from_stripped(&scan_source);
            let definitions = definitions.windows(2).filter(|pair| {
                pair[0].0 == "fn" && pair[1].0 == obligation.name
            }).count();
            if definitions != 1 || stripped.is_empty() {
                continue;
            }
            for (offset, _) in source.match_indices(stripped) {
                if offset_is_in_rust_literal(source, offset) {
                    continue;
                }
                let before = &source[..offset];
                let after = &source[offset + stripped.len()..];
                if !before.chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_')
                    && after.trim_start().starts_with('{')
                {
                    if let Some(attr) = verus_obligation_enclosing_cfg(before) {
                        if attr == "macro_rules" {
                            return Err(format!(
                                "Verus obligation {} must not be enclosed in a macro_rules! definition",
                                obligation.name
                            ));
                        }
                        if attr == "macro" {
                            return Err(format!(
                                "Verus obligation {} must not be enclosed in a macro invocation",
                                obligation.name
                            ));
                        }
                        return Err(format!(
                            "Verus obligation {} must not have #[{attr}] on the item or an enclosing block",
                            obligation.name
                        ));
                    }
                    matched_paths.push(*path);
                    break;
                }
            }
        }
        match (has_contract, matched_paths.as_slice()) {
            (true, [path]) => Ok((obligation, *path)),
            _ => Err(format!("Verus obligation {} must match one frozen function declaration with its ensures clause", obligation.name)),
        }
    }).collect()
}

fn formal_adapter_name(adapter: FormalAdapter) -> &'static str {
    match adapter {
        FormalAdapter::Kani => "kani",
        FormalAdapter::Lean => "lean",
        FormalAdapter::Verus => "verus",
        FormalAdapter::Tlc => "tlc",
        FormalAdapter::Tlaps => "tlaps",
    }
}

fn tlc_error_summary(output: &Capture) -> String {
    let error_line = output
        .stdout
        .lines()
        .chain(output.stderr.lines())
        .map(str::trim)
        .find(|line| {
            line.starts_with("Error:") || line.contains("is violated") || line.contains("Deadlock")
        })
        .or_else(|| {
            output
                .stderr
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
        })
        .or_else(|| {
            output
                .stdout
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
        })
        .unwrap_or("checker exited without error summary");
    compact_line(error_line, 200)
}

pub(super) fn extract_tlc_counterexample(
    check_id: &str,
    obligations: &[Obligation],
    output: &Capture,
    scope: ClaimScope,
) -> CounterexampleV1 {
    let evidence_digest = capture_evidence_digest(output);
    let error_summary = tlc_error_summary(output);
    let property = output
        .stdout
        .lines()
        .chain(output.stderr.lines())
        .map(str::trim)
        .find_map(|line| {
            line.strip_prefix("Error: Invariant ")
                .and_then(|rest| rest.strip_suffix(" is violated."))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| compact_line(s, 120))
        })
        .or_else(|| obligations.first().map(|o| o.name.clone()))
        .unwrap_or_else(|| "tlc_model_check".into());

    let mut steps: Vec<String> = output
        .stdout
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("State ") || line.starts_with("Back to state "))
        .take(32)
        .map(|line| compact_line(line, 200))
        .collect();
    if steps.is_empty() {
        steps.push(error_summary);
    }

    CounterexampleV1::StateTrace {
        check_id: check_id.into(),
        property,
        steps,
        scope,
        replay: ReplayStatus::Untried,
        evidence_digest,
    }
}

pub(super) fn validate_tlc_capture(output: &Capture) -> Result<(), String> {
    validate_tlc(&output.stdout, output.status.success()).map_err(|reason| {
        let error_class = tlc_error_summary(output);
        format!(
            "{reason} ({}; {error_class}; see saved TLC evidence logs)",
            output.status
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lean_replay_backend_selection_and_exit_classification() {
        for (is_linux, check, allow_unsandboxed, expected) in [
            (true, true, false, Ok(LeanReplayBackend::LakeCheckParanoid)),
            (true, false, true, Err("unavailable:")),
            (false, true, false, Err("unavailable:")),
            (
                false,
                false,
                true,
                Ok(LeanReplayBackend::DegradedExportNoSandbox),
            ),
        ] {
            let actual = select_lean_replay_backend(is_linux, check, allow_unsandboxed);
            match expected {
                Ok(backend) => assert_eq!(actual, Ok(backend)),
                Err(prefix) => assert!(
                    actual.as_ref().is_err_and(|e| e.starts_with(prefix)),
                    "expected prefix {prefix}, got {actual:?}"
                ),
            }
        }

        for (code, expected) in [
            (Some(0), LeanExitClass::Passed),
            (Some(1), LeanExitClass::ProofFailure),
            (Some(2), LeanExitClass::InfraBlocked),
            (None, LeanExitClass::InfraBlocked),
        ] {
            assert_eq!(classify_lean_replay_exit(code), expected, "code={code:?}");
        }

        let args = |backend| {
            lean_replay_command(backend, Path::new("."), Path::new("export.ndjson"))
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            args(LeanReplayBackend::LakeCheckParanoid),
            vec!["check", "--paranoid"]
        );
        assert_eq!(
            args(LeanReplayBackend::DegradedExportNoSandbox),
            vec![
                "check",
                "--from-export",
                "export.ndjson",
                "--inadvisably-no-sandbox"
            ]
        );
    }

    #[test]
    fn lake_default_roots_cover_only_default_lean_libs() {
        let lakefile = r#"
name = "p"
defaultTargets = ["A", "B"]

[[lean_lib]]
name = "A"

[[lean_lib]]
name = "B"
roots = ["B.Main", "B.Extra"]

[[lean_lib]]
name = "C"
"#;
        assert_eq!(
            lake_default_roots(lakefile),
            BTreeSet::from(["A".into(), "B.Main".into(), "B.Extra".into()])
        );
        assert!(lake_default_roots("name = \"p\"\n[[lean_lib]]\nname = \"A\"\n").is_empty());
        assert!(lake_default_roots("not toml [").is_empty());
    }

    #[test]
    fn verus_command_verifies_whole_crate_and_emits_dep_info() {
        let cmd = verus_command(
            "/usr/local/bin/verus",
            Path::new("/repo"),
            Path::new("/repo/src/lib.rs"),
            Path::new("/tmp/formal-0.d"),
        );
        let args: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!args.iter().any(|a| a == "--verify-function"));
        assert!(!args.iter().any(|a| a == "--verify-root"));
        assert!(args.iter().any(|a| a == "--emit=dep-info=/tmp/formal-0.d"));
    }

    #[test]
    fn dep_info_parser_handles_escaped_spaces_continuations_and_escapes_checkout() {
        let raw = "out.rlib: src/my\\ file.rs \\\n  src/helper.rs\n";
        assert_eq!(
            parse_dep_info_paths(raw),
            vec!["src/my file.rs", "src/helper.rs"]
        );
        assert_eq!(
            parse_dep_info_paths(r"\\?\D:\w\out.d: \\?\D:\w\src\main.rs C:\Users\a\my\ file.rs"),
            vec![r"\\?\D:\w\src\main.rs", r"C:\Users\a\my file.rs"]
        );

        let base = std::env::temp_dir().join(format!("verity-depinfo-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let checkout = base.join("checkout");
        let sysroot = base.join("sysroot");
        let outside = base.join("outside");
        fs::create_dir_all(checkout.join("src")).unwrap();
        fs::create_dir_all(&sysroot).unwrap();
        fs::create_dir_all(&outside).unwrap();
        let inside_spaced = checkout.join("src/my file.rs");
        let sysroot_file = sysroot.join("core.rs");
        let outside_file = outside.join("evil.rs");
        fs::write(&inside_spaced, "").unwrap();
        fs::write(&sysroot_file, "").unwrap();
        fs::write(&outside_file, "").unwrap();
        let checkout_canon = checkout.canonicalize().unwrap();
        let sysroot_canon = sysroot.canonicalize().unwrap();
        let exempt = vec![sysroot_canon.clone()];

        let ok_dep = format!(
            "out: src/my\\ file.rs {}\n",
            sysroot_file.display().to_string().replace(' ', "\\ ")
        );
        let inside =
            classify_and_verify_dep_info(&ok_dep, &checkout_canon, &checkout_canon, &exempt)
                .expect("inside + sysroot dep-info should pass");
        assert_eq!(inside.len(), 1);
        assert_eq!(inside[0].0, "src/my file.rs");

        let bad_dep = format!(
            "out: src/my\\ file.rs {}\n",
            outside_file.display().to_string().replace(' ', "\\ ")
        );
        let err = classify_and_verify_dep_info(&bad_dep, &checkout_canon, &checkout_canon, &exempt)
            .unwrap_err();
        assert!(err.contains("escapes checker checkout"), "got {err}");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn kani_vacuity_gate_requires_nonzero_satisfied_covers() {
        for (probes, expected_ok) in [(0usize, false), (1, true), (3, true)] {
            assert_eq!(
                kani_require_cover_vacuity(probes).is_ok(),
                expected_ok,
                "probes={probes}"
            );
        }
    }

    #[test]
    fn lean_src_dir_resolution_matches_toml_and_lean_lakefiles() {
        let toml = r#"
name = "p"
srcDir = "pkg"
defaultTargets = ["A", "B"]

[[lean_lib]]
name = "A"

[[lean_lib]]
name = "B"
srcDir = "alt"
roots = ["B.Main"]
"#;
        assert_eq!(
            lake_default_root_mappings_toml(toml),
            vec![
                LakeRootMapping {
                    module: "A".into(),
                    src_dir: "pkg".into(),
                },
                LakeRootMapping {
                    module: "B.Main".into(),
                    src_dir: "pkg/alt".into(),
                },
            ]
        );

        let lean = r#"
package p where
  srcDir := "pkg"

@[default_target]
lean_lib A where
  roots := #[`A.Spec]

@[default_target]
lean_lib B where
  srcDir := "custom"
"#;
        assert_eq!(
            lake_default_root_mappings_lean(lean),
            vec![
                LakeRootMapping {
                    module: "A.Spec".into(),
                    src_dir: "pkg".into(),
                },
                LakeRootMapping {
                    module: "B".into(),
                    src_dir: "pkg/custom".into(),
                },
            ]
        );
        assert_eq!(
            lean_target_module_name(
                "pkg/alt/B/Main.lean",
                &lake_default_root_mappings_toml(toml)
            )
            .unwrap(),
            "B.Main"
        );
        assert_eq!(
            lean_target_module_name(
                "src/Target.lean",
                &[LakeRootMapping {
                    module: "Target".into(),
                    src_dir: "src".into(),
                }]
            )
            .unwrap(),
            "Target"
        );
        let same_line_lean = r#"
package p where
  srcDir := "pkg"

@[default_target] lean_lib A where
  roots := #[`A.Spec]
"#;
        assert_eq!(
            lake_default_root_mappings_lean(same_line_lean),
            vec![LakeRootMapping {
                module: "A.Spec".into(),
                src_dir: "pkg".into(),
            }]
        );
        assert_eq!(
            extract_rust_path_attr_targets(
                r#"mod outer { mod inner { #[path = "leaf.rs"] mod leaf; } fn f() {} #[path = "sib.rs"] mod sib; }"#,
                None,
            ),
            vec!["outer/inner/leaf.rs", "outer/sib.rs"]
        );
        assert_eq!(
            extract_rust_path_attr_targets(
                r#"mod outer { #[path = "leaf.rs"] mod leaf; }"#,
                Some("foo"),
            ),
            vec!["foo/outer/leaf.rs"]
        );
        assert_eq!(verus_obligation_enclosing_cfg("macro_rules! m { () => { "), Some("macro_rules"));
        assert_eq!(verus_obligation_enclosing_cfg("macro_rules! m ( () => ( "), Some("macro_rules"));
        assert_eq!(verus_obligation_enclosing_cfg("macro_rules! m { () => {} }\n"), None);
        assert_eq!(verus_obligation_enclosing_cfg("discard! { "), Some("macro"));
        assert_eq!(verus_obligation_enclosing_cfg("discard!( "), Some("macro"));
        assert_eq!(verus_obligation_enclosing_cfg("discard![ "), Some("macro"));
        assert_eq!(verus_obligation_enclosing_cfg("verus! { "), None);
        assert_eq!(verus_obligation_enclosing_cfg("verus_! { "), None);
        assert_eq!(verus_obligation_enclosing_cfg("discard! { x } "), None);
        assert_eq!(
            verus_obligation_enclosing_cfg("let _s = \"#[cfg(test)] {\";\n"),
            None
        );
        let check = |src: &str, stmt: &str| FormalCheck {
            id: "v".into(),
            adapter: FormalAdapter::Verus,
            scope: ClaimScope::Code,
            project_dir: ".".into(),
            targets: vec!["lib.rs".into()],
            artifacts: vec![verity_core::delegation::ContractArtifact {
                path: "lib.rs".into(),
                content: src.into(),
            }],
            obligations: vec![Obligation {
                name: "f".into(),
                statement: stmt.into(),
            }],
            allowed_axioms: vec![],
            assumptions: vec![],
            bounds: vec![],
        };
        assert!(verus_obligation_targets(&check(
            "fn f() ensures 'a' == 'b' { }",
            "fn f() ensures 'a' == 'a'"
        ))
        .is_err());
        assert!(verus_obligation_targets(&check(
            "fn f() ensures 'a' == 'a' { }",
            "fn f() ensures 'a' == 'a'"
        ))
        .is_ok());
        assert!(verus_obligation_targets(&check(
            "macro_rules! m { () => { fn f() ensures true { } } }",
            "fn f() ensures true"
        ))
        .is_err());
        assert!(verus_obligation_targets(&check(
            "discard! { fn f() ensures false {} }",
            "fn f() ensures false"
        ))
        .is_err());
        assert!(verus_obligation_targets(&check(
            "const S: &str = \"proof fn f() ensures false {}\";\nfn f() {}",
            "proof fn f() ensures false"
        ))
        .is_err());
        assert!(verus_obligation_targets(&check(
            "const S: &str = r#\"proof fn f() ensures false {}\"#;\nfn f() {}",
            "proof fn f() ensures false"
        ))
        .is_err());
        assert!(verus_obligation_targets(&check(
            "const S: &[u8] = b\"proof fn f() ensures false {}\";\nfn f() {}",
            "proof fn f() ensures false"
        ))
        .is_err());

        let dir = std::env::temp_dir().join(format!("verity-lean-srcdir-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("alt")).unwrap();
        fs::write(dir.join("Target.lean"), "theorem t : True := by trivial\n").unwrap();
        fs::write(dir.join("alt/Target.lean"), "theorem t : True := by trivial\n").unwrap();
        fs::write(
            dir.join("lakefile.toml"),
            "name = \"p\"\ndefaultTargets = [\"Target\"]\n[[lean_lib]]\nname = \"Target\"\nsrcDir = \"alt\"\n",
        )
        .unwrap();
        let err = verify_lean_lake_root_targets(&dir, &[("Target".into(), "Target.lean".into())])
            .unwrap_err();
        assert!(err.contains("does not match target"), "got {err}");

        assert!(
            verify_lean_lake_root_targets(&dir, &[("Target".into(), "alt/Target.lean".into())])
                .is_ok()
        );
        fs::write(
            dir.join("lakefile.toml"),
            "name = \"p\"\ndefaultTargets = [\"Target\"]\n[[lean_lib]]\nname = \"Target\"\n",
        )
        .unwrap();
        assert!(
            verify_lean_lake_root_targets(&dir, &[("Target".into(), "Target.lean".into())]).is_ok()
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_rust_path_attr_targets_finds_path_attrs() {
        let src = r##"
// #[path = "comment.txt"] mod c;
#[path = "hidden.txt"]
mod hidden;
#[path = r#"nested/mod.dat"#] mod nested;
const S: &str = "#[path = \"str.txt\"]";
"##;
        assert_eq!(
            extract_rust_path_attr_targets(src, None),
            vec!["hidden.txt".to_string(), "nested/mod.dat".to_string()]
        );
    }

    #[test]
    fn verus_obligation_rejects_cfg_and_cfg_attr_on_item_or_enclosing_scope() {
        let stmt = "pub fn target(x: u8) -> u8 ensures x == x";
        for (source, expected_ok) in [
            (
                "#[cfg(test)] mod tests { fn helper() {} }\npub fn target(x: u8) -> u8 ensures x == x { x }",
                true,
            ),
            (
                "#[cfg(feature = \"off\")]\npub fn target(x: u8) -> u8 ensures x == x { x }",
                false,
            ),
            (
                "#[cfg_attr(not(test), verus_only)]\n#[inline]\npub fn target(x: u8) -> u8 ensures x == x { x }",
                false,
            ),
            (
                "#[cfg(foo)] verus! { pub fn target(x: u8) -> u8 ensures x == x { x } }",
                false,
            ),
            (
                "#[cfg(foo)] mod m { impl S { pub fn target(x: u8) -> u8 ensures x == x { x } } }",
                false,
            ),
            (
                "#![cfg(foo)]\npub fn target(x: u8) -> u8 ensures x == x { x }",
                false,
            ),
        ] {
            let check = FormalCheck {
                id: "v".into(),
                adapter: FormalAdapter::Verus,
                scope: ClaimScope::Code,
                project_dir: ".".into(),
                targets: vec!["lib.rs".into()],
                artifacts: vec![verity_core::delegation::ContractArtifact {
                    path: "lib.rs".into(),
                    content: source.into(),
                }],
                obligations: vec![Obligation {
                    name: "target".into(),
                    statement: stmt.into(),
                }],
                allowed_axioms: vec![],
                assumptions: vec![],
                bounds: vec![],
            };
            let actual = verus_obligation_targets(&check);
            assert_eq!(actual.is_ok(), expected_ok, "source={source:?}, actual={actual:?}");
            if !expected_ok {
                let err = actual.unwrap_err();
                assert!(err.contains("must not have #["), "got {err}");
            }
        }
    }
}
