use super::{
    capture_evidence_digest, checker_program, classify_infrastructure_code, command, compact_line,
    evidence_files, external_native_path, failure, files_evidence_digest, finalize_check_outcome,
    inside, run, tracked, version, CheckContext,
};
use crate::process::{Capture, Deadline};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use verity_core::check_policy::{
    tlc_distinct_states, tlc_help_version, validate_lean_axioms, validate_tlc,
    validate_tlc_obligations, validate_verus_typed, VerusValidationError,
};
use verity_core::delegation::{
    CheckResult, CheckingOutcome, ClaimScope, CounterexampleV1, FormalAdapter, FormalCheck,
    Obligation, ReplayStatus,
};
use verity_core::hygiene::{
    extract_rust_include_paths, hygiene_lint_lean, hygiene_lint_rust, hygiene_lint_tlc,
    hygiene_lint_verus, rust_tokens_from_stripped, strip_rust_source,
    validate_lean_elaboration_boundary,
};
use verity_core::{CommitOid, RelPath, SpecDigest, VerdictStatus};

const LEAN_TRUSTED_CHECKER: &str = include_str!("../../resources/verity-trusted-check.lean");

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
        let mut scanned_rust = BTreeSet::new();
        while let Some((rel_path, source_path)) = pending_rust.pop() {
            if !scanned_rust.insert(source_path.clone()) {
                continue;
            }
            let source = fs::read_to_string(&source_path).map_err(|e| e.to_string())?;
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
                for inc in extract_rust_include_paths(&source) {
                    let candidate = parent.join(&inc);
                    let canonical = candidate.canonicalize().map_err(|e| {
                        format!(
                            "formal hygiene {rel_path}: unresolvable include! target '{inc}': {e}"
                        )
                    })?;
                    if !canonical.starts_with(&checkout_root) || !canonical.is_file() {
                        return Err(format!(
                            "formal hygiene {rel_path}: include! target '{inc}' escapes checkout or is not a file"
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
                            VerdictStatus::Inconclusive => CounterexampleV1::InfrastructureBlocked {
                                check_id: check.id.clone(),
                                tool: "kani".into(),
                                code: "kani_inconclusive".into(),
                                scope: check.scope,
                                replay: ReplayStatus::Unavailable,
                                evidence_digest,
                            },
                            VerdictStatus::InvalidReport => CounterexampleV1::InfrastructureBlocked {
                                check_id: check.id.clone(),
                                tool: "kani".into(),
                                code: "kani_invalid_report".into(),
                                scope: check.scope,
                                replay: ReplayStatus::Unavailable,
                                evidence_digest,
                            },
                            VerdictStatus::Pass => unreachable!(),
                        };
                        result.counterexamples.push(counterexample);
                        return Err(format!(
                            "Kani {}: {} (see evidence logs for {stem}-kani)",
                            obligation.name, summary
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
                let modules = context.evidence.join(format!("{stem}-lean-modules"));
                fs::create_dir(&modules).map_err(|e| e.to_string())?;
                let modules =
                    external_native_path(&modules.canonicalize().map_err(|e| e.to_string())?);
                let mut search_path = vec![modules.clone()];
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
                let trusted = modules.join("VerityTrustedCheck.lean");
                let trusted_olean = trusted.with_extension("olean");
                let cache_key =
                    SpecDigest::of_spec(&format!("{lean_version}\n{LEAN_TRUSTED_CHECKER}"))
                        .to_hex();
                let cache_dir = external_native_path(
                    &std::env::temp_dir()
                        .join("verity-lean-cache")
                        .join(&cache_key),
                );
                let cached_olean = cache_dir.join("VerityTrustedCheck.olean");
                let used_cache =
                    cached_olean.is_file() && fs::copy(&cached_olean, &trusted_olean).is_ok();
                if !used_cache {
                    on_phase("helper_compile");
                    fs::write(&trusted, LEAN_TRUSTED_CHECKER).map_err(|e| e.to_string())?;
                    let compiled = run(
                        context,
                        &deadline,
                        command("lean", &project_native)
                            .envs(&environment)
                            .arg("--root")
                            .arg(&modules)
                            .arg("-o")
                            .arg(&trusted_olean)
                            .arg(&trusted),
                        &format!("{stem}-trusted"),
                    )?;
                    if !compiled.status.success() {
                        result.counterexamples.push(CounterexampleV1::InfrastructureBlocked {
                            check_id: check.id.clone(),
                            tool: "lean".into(),
                            code: "trusted_checker_compile_failed".into(),
                            scope: check.scope,
                            replay: ReplayStatus::Unavailable,
                            evidence_digest: capture_evidence_digest(&compiled),
                        });
                        return Err(format!(
                            "Lean trusted checker did not compile ({}; see evidence logs for {stem}-trusted)",
                            compiled.status
                        ));
                    }
                    if fs::create_dir_all(&cache_dir).is_ok() {
                        let tmp = cache_dir
                            .join(format!("VerityTrustedCheck.{}.tmp", std::process::id()));
                        if fs::copy(&trusted_olean, &tmp).is_ok() {
                            let _ = fs::rename(&tmp, &cached_olean);
                        }
                    }
                }
                let preflight = modules.join("VeritySourcePreflight.lean");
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
                    result.counterexamples.push(CounterexampleV1::InfrastructureBlocked {
                        check_id: check.id.clone(),
                        tool: "lean".into(),
                        code: "preflight_rejected".into(),
                        scope: check.scope,
                        replay: ReplayStatus::Unavailable,
                        evidence_digest: capture_evidence_digest(&parsed),
                    });
                    return Err(format_lean_preflight_error(
                        &combined,
                        &checkout_root,
                        &target_paths,
                    ));
                }
                on_phase("module_compile");
                let mut imported_modules = Vec::with_capacity(check.targets.len());
                for (number, target) in check.targets.iter().enumerate() {
                    let target = target.trim_end_matches('/');
                    let target_path = external_native_path(&inside(&project, target, false)?);
                    let module = target
                        .strip_suffix(".lean")
                        .ok_or("Lean targets must be module .lean files")?
                        .replace('/', ".");
                    if module.split('.').any(|part| {
                        part.is_empty()
                            || !part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                    }) {
                        return Err("unsupported Lean module path".into());
                    }
                    if module.split('.').next() == Some("VerityTrustedCheck") {
                        return Err("reserved Lean checker module".into());
                    }
                    let output_path = modules.join(target).with_extension("olean");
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
                        result.counterexamples.push(CounterexampleV1::ProofObligation {
                            check_id: check.id.clone(),
                            obligation: first
                                .map(|o| o.name.clone())
                                .unwrap_or_else(|| module.clone()),
                            goal: first
                                .map(|o| compact_line(&o.statement, 200))
                                .unwrap_or_else(|| format!("compile Lean module {module}")),
                            scope: check.scope,
                            replay: ReplayStatus::Untried,
                            evidence_digest: capture_evidence_digest(&compiled),
                        });
                        return Err(format!(
                            "Lean candidate module {module} did not compile ({}; see evidence logs for {stem}-{number}-module)",
                            compiled.status
                        ));
                    }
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
                let trusted =
                    external_native_path(&context.evidence.join(format!("{stem}-check.lean")));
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
                        result.counterexamples.push(CounterexampleV1::ProofObligation {
                            check_id: check.id.clone(),
                            obligation: obligation.name.clone(),
                            goal: compact_line(&obligation.statement, 200),
                            scope: check.scope,
                            replay: ReplayStatus::Untried,
                            evidence_digest: evidence_digest.clone(),
                        });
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
                        result.counterexamples.push(CounterexampleV1::ProofObligation {
                            check_id: check.id.clone(),
                            obligation: obligation.name.clone(),
                            goal: compact_line(&err, 200),
                            scope: check.scope,
                            replay: ReplayStatus::Untried,
                            evidence_digest: evidence_digest.clone(),
                        });
                    }
                    return Err(err);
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
                for (number, (obligation, target)) in obligations.into_iter().enumerate() {
                    let output = run(
                        context,
                        &deadline,
                        command(&program, &project)
                            .arg(inside(&project, target, false)?)
                            .args(["--verify-root", "--verify-function", &obligation.name]),
                        &format!("{stem}-{number}"),
                    )?;
                    result.executed += 1;
                    let verified =
                        match validate_verus_typed(&output.stdout, output.status.success(), true) {
                            Ok(verified) => verified,
                            Err(err) => {
                                result.failed += 1;
                                let evidence_digest = capture_evidence_digest(&output);
                                let ce = match err {
                                    VerusValidationError::MissingSummary => {
                                        CounterexampleV1::InfrastructureBlocked {
                                            check_id: check.id.clone(),
                                            tool: "verus".into(),
                                            code: "missing_summary".into(),
                                            scope: check.scope,
                                            replay: ReplayStatus::Unavailable,
                                            evidence_digest,
                                        }
                                    }
                                    VerusValidationError::MalformedSummary => {
                                        CounterexampleV1::InfrastructureBlocked {
                                            check_id: check.id.clone(),
                                            tool: "verus".into(),
                                            code: "malformed_summary".into(),
                                            scope: check.scope,
                                            replay: ReplayStatus::Unavailable,
                                            evidence_digest,
                                        }
                                    }
                                    _ => CounterexampleV1::ProofObligation {
                                        check_id: check.id.clone(),
                                        obligation: obligation.name.clone(),
                                        goal: compact_line(&obligation.statement, 200),
                                        scope: check.scope,
                                        replay: ReplayStatus::Untried,
                                        evidence_digest,
                                    },
                                };
                                result.counterexamples.push(ce);
                                return Err(format!(
                                    "Verus rejected the obligation {} in {target}: {err} (see evidence logs for {stem}-{number})",
                                    obligation.name
                                ));
                            }
                        };
                    if verified != 1 {
                        result.failed += 1;
                        result.counterexamples.push(CounterexampleV1::ProofObligation {
                            check_id: check.id.clone(),
                            obligation: obligation.name.clone(),
                            goal: compact_line(&obligation.statement, 200),
                            scope: check.scope,
                            replay: ReplayStatus::Untried,
                            evidence_digest: capture_evidence_digest(&output),
                        });
                        return Err(format!(
                            "Verus did not uniquely verify obligation {} (see evidence logs for {stem}-{number})",
                            obligation.name
                        ));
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
                result
                    .counterexamples
                    .push(CounterexampleV1::InfrastructureBlocked {
                        check_id: check.id.clone(),
                        tool: formal_adapter_name(check.adapter).into(),
                        code: classify_infrastructure_code(&reason).into(),
                        scope: check.scope,
                        replay: ReplayStatus::Unavailable,
                        evidence_digest: files_evidence_digest(&result.evidence, &reason),
                    });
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
                strip_rust_source(&artifact.content.replace("\r\n", "\n"), true),
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    if check.obligations.is_empty() {
        return Err("Verus requires at least one obligation".into());
    }
    check.obligations.iter().map(|obligation| {
        let statement = obligation.statement.replace("\r\n", "\n");
        let stripped_owned = strip_rust_source(statement.trim(), true);
        let stripped = stripped_owned.trim();
        let tokens = rust_tokens_from_stripped(stripped);
        let has_contract = verus_decl_matches_name(&tokens, &obligation.name)
            && tokens.iter().any(|(token, _)| *token == "ensures");
        let matches: Vec<_> = targets.iter().filter(|(_, source)| {
            let definitions = rust_tokens_from_stripped(source);
            let definitions = definitions.windows(2).filter(|pair| {
                pair[0].0 == "fn" && pair[1].0 == obligation.name
            }).count();
            definitions == 1 && !stripped.is_empty() && source.match_indices(stripped).any(|(offset, _)| {
                let before = &source[..offset];
                let after = &source[offset + stripped.len()..];
                !before.chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_')
                    && after.trim_start().starts_with('{')
            })
        }).collect();
        match (has_contract, matches.as_slice()) {
            (true, [(path, _)]) => Ok((obligation, *path)),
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
        .find(|line| line.starts_with("Error:") || line.contains("is violated") || line.contains("Deadlock"))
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
        format!("{reason} ({}; {error_class}; see saved TLC evidence logs)", output.status)
    })
}
