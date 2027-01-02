use super::locks::{
    claim_outcome, read_outcome_claim, with_cleanup_git, CancellationMonitor, OutcomeClaim,
    CANCEL_PENDING_FILE, CANCEL_REQUESTED_FILE,
};
use super::storage::{
    atomic_write, clear_pending_candidate, private_directory, repository, reserve_task_directory,
    task_dir, write_pending_candidate, TranscriptBuilder,
};
use super::verification_store::{
    EdgeEndpoint, EdgeKind, EdgeSpec, EventKind, ExtraBindingSpec, ObjectKind, PlanVersion,
    PublishRequest, VerificationStore,
};
use super::{candidate_ref_for, ge, io, DelegateOptions};
use crate::checks::{self, CheckContext};
use crate::git;
use crate::handoff::RunLog;
use crate::pi_rpc::{
    bounded_redacted_stderr_tail, run_selected_pi_prompt_with_listener, PiRpcConfig, PiRpcError,
};
use crate::process::Deadline;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use verity_core::delegation::*;
use verity_core::sha256::canonical_object_digest;
use verity_core::{
    check_scope, resolve_delegation_outcome, AbortSignal, CommitOid, RelPath, SpecDigest, TaskId,
};

fn scratch_checker_path(task: &str, suffix: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir()
        .join("verity-checker-checkouts")
        .join(format!("{task}-{suffix}-{}-{seq}", std::process::id()))
}

struct ScratchCheckerDir {
    path: PathBuf,
}

impl Drop for ScratchCheckerDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn create_delegation_worktree(
    repo: &Path,
    path: &Path,
    task: &TaskId,
    commit: &CommitOid,
) -> Result<(), String> {
    let existed = path.exists();
    git::create_worktree(repo, path, task, commit)
        .map(|_| ())
        .map_err(|error| {
            if !existed && path.exists() {
                let _ = with_cleanup_git(|| git::remove_worktree(repo, path));
            }
            ge(error)
        })
}

fn check_context<'a>(
    repo: &'a Path,
    checkout: &'a Path,
    evidence: &'a Path,
    deadline: &Deadline,
    cancelled: &'a AtomicBool,
) -> Result<CheckContext<'a>, String> {
    Ok(CheckContext {
        repo,
        checkout,
        evidence,
        timeout: deadline.remaining(cancelled)?,
        cancelled,
    })
}

fn elapsed_ms(since: Instant) -> u64 {
    since.elapsed().as_millis().min(u64::MAX as u128) as u64
}

fn write_result(directory: &Path, result: &DelegationResult) -> Result<(), String> {
    atomic_write(&directory.join("result.json"), &result.to_json())
}

fn all_checks_passed(checks: &[CheckResult]) -> bool {
    !checks.is_empty() && checks.iter().all(|c| c.outcome == CheckingOutcome::Passed)
}

pub fn delegate_with_options(
    request: DelegationRequest,
    options: DelegateOptions,
) -> Result<DelegationResult, String> {
    request.validate()?;
    let task = TaskId::parse(&request.task_id).map_err(|e| e.to_string())?;
    let candidate_reference = candidate_ref_for(&task);
    let started = Instant::now();
    let timeout = Duration::from_secs(request.execution.timeout_secs);
    let deadline = Deadline::new(started, timeout);
    let locate = || {
        let repo = repository(Path::new(&request.repo_path))?;
        let directory = task_dir(&repo, &task)?;
        Ok::<_, String>((repo, directory))
    };
    let (repo, directory) = match git::with_deadline(started, timeout, &options.cancelled, locate) {
        Err(reason) if deadline.abort_signal(&options.cancelled) != AbortSignal::None => {
            with_cleanup_git(locate).map_err(|_| reason)?
        }
        located => located?,
    };
    if crate::orchestrator::handoff_path_for(&repo, &task).exists() {
        return Err("task_id belongs to a legacy formal handoff; retry with a new task_id".into());
    }
    private_directory(directory.parent().ok_or("missing controller directory")?)?;
    let _active = reserve_task_directory(&repo, &directory, &task, &candidate_reference)?;
    let cancellation = CancellationMonitor::start(&directory, options.cancelled.clone());
    atomic_write(&directory.join("request.json"), &request.to_json())?;
    let plan_version = register_delegation_plan(&repo, &task, &request)?;
    let mut result = DelegationResult {
        schema_version: SCHEMA_VERSION,
        task_id: request.task_id.clone(),
        mode: request.mode.kind().into(),
        lifecycle: Lifecycle::Running,
        checking: if matches!(
            request.mode,
            DelegationMode::Tested { .. } | DelegationMode::Formal { .. }
        ) {
            CheckingOutcome::Pending
        } else {
            CheckingOutcome::NotChecked
        },
        reason: "delegation in progress".into(),
        provider: request.execution.provider.clone(),
        model: request.execution.model.clone(),
        thinking: request.execution.thinking.clone(),
        worktree_path: None,
        base_commit: None,
        candidate_commit: None,
        checked_commit: None,
        request_digest: request.digest(),
        checks: vec![],
        evidence: vec![directory
            .join("request.json")
            .to_string_lossy()
            .into_owned()],
        summary: String::new(),
        elapsed_ms: 0,
        tool_calls: 0,
        cleaned_up: false,
        claim_limits: vec![
            "Native shell commands are cooperative. Dedicated edit/write guards are not OS filesystem isolation.".into(),
            "Passing tests establish the observed cases, not complete capture of the requested goal.".into(),
            "Formal scope, assumptions and bounds belong to each required check. A model check does not prove production code.".into(),
            "No candidate is automatically accepted or merged. Later edits require checking again.".into(),
        ],
        failure_kind: None,
        phase: None,
    };
    write_result(&directory, &result)?;
    let mut worker_timed_out = false;
    let mut repair_state = None;
    let outcome = git::with_deadline(started, timeout, &options.cancelled, || {
        deadline.remaining(&options.cancelled)?;
        execute(
            &request,
            &task,
            &plan_version,
            &candidate_reference,
            &options,
            &repo,
            &directory,
            &deadline,
            &mut result,
            &mut worker_timed_out,
            &mut repair_state,
        )
    });
    if result.checked_commit.is_none() {
        if let Some(worktree) = &result.worktree_path {
            with_cleanup_git(|| {
                if let Ok(Some(candidate)) = git::read_ref(Path::new(worktree), "HEAD") {
                    if let Ok(Some(old)) = git::read_ref(&repo, &candidate_reference) {
                        if write_pending_candidate(&directory, &candidate).is_ok()
                            && git::update_ref_cas(&repo, &candidate_reference, &candidate, Some(&old))
                                .is_ok()
                        {
                            result.candidate_commit = Some(candidate.as_str().into());
                            let _ = clear_pending_candidate(&directory);
                        }
                    }
                }
            });
        }
    }
    for name in [
        "worker.jsonl",
        "worker.stderr",
        "transcript.json",
        "baseline.json",
    ] {
        let path = directory.join(name);
        let text = path.to_string_lossy().into_owned();
        if path.is_file() && !result.evidence.contains(&text) {
            result.evidence.push(text);
        }
    }
    drop(cancellation);
    let claimed = claim_outcome(&directory, OutcomeClaim::Finish)?;
    if claimed == OutcomeClaim::Cancel || directory.join(CANCEL_REQUESTED_FILE).is_file() {
        options.cancelled.store(true, Ordering::Relaxed);
    } else {
        let _ = fs::remove_file(directory.join(CANCEL_PENDING_FILE));
    }
    let abort = match deadline.abort_signal(&options.cancelled) {
        AbortSignal::None if worker_timed_out => AbortSignal::TimedOut,
        signal => signal,
    };
    let worker_ok = outcome.is_ok();
    let checks_passed = worker_ok && all_checks_passed(&result.checks);
    let (lifecycle, checking) =
        resolve_delegation_outcome(abort, request.mode.mode_kind(), worker_ok, checks_passed);
    result.lifecycle = lifecycle;
    result.checking = checking;
    if lifecycle == Lifecycle::Completed {
        result.phase = None;
    }
    match abort {
        AbortSignal::Cancelled => {
            result.reason = "cancelled".into();
            result.failure_kind = None;
        }
        AbortSignal::TimedOut => {
            result.reason = match outcome {
                Err(reason) if worker_timed_out => reason,
                Err(reason) if reason.contains("wall-clock timeout") => reason,
                _ => "delegation wall-clock timeout".into(),
            };
            result.failure_kind = Some(FailureKind::Timeout);
        }
        AbortSignal::None => {
            if let Err(reason) = outcome {
                if result.failure_kind.is_none() {
                    result.failure_kind = if !result.checks.is_empty() {
                        Some(FailureKind::CheckerFailed)
                    } else if verity_core::pi_wire::is_upstream_unavailable_error(&reason) {
                        Some(FailureKind::UpstreamUnavailable)
                    } else {
                        Some(FailureKind::ControllerRejected)
                    };
                }
                result.reason = reason;
            } else if lifecycle == Lifecycle::Failed && result.failure_kind.is_none() {
                result.failure_kind = Some(FailureKind::CheckerFailed);
            } else if lifecycle == Lifecycle::Completed {
                result.failure_kind = None;
            }
        }
    }
    result.elapsed_ms = elapsed_ms(started);
    publish_verification_bundle(
        &repo,
        &plan_version,
        &request,
        &result,
        PublishBundleKind::TerminalReceipt { repair_state },
    )?;
    write_result(&directory, &result)?;
    record_terminal_run_log(&repo, &result);
    Ok(result)
}

fn record_terminal_run_log(repo: &Path, result: &DelegationResult) {
    let kind = match result.lifecycle {
        Lifecycle::Completed => "delegation_completed",
        Lifecycle::Failed => "delegation_failed",
        Lifecycle::Cancelled => "delegation_cancelled",
        Lifecycle::TimedOut => "delegation_timed_out",
        Lifecycle::Running => return,
    };
    let checking = match result.checking {
        CheckingOutcome::NotChecked => "not_checked",
        CheckingOutcome::Pending => "pending",
        CheckingOutcome::Passed => "passed",
        CheckingOutcome::Failed => "failed",
    };
    let detail = match result.candidate_commit.as_deref() {
        Some(commit) => format!(
            "{} ({}, {}): {}",
            result.mode, checking, commit, result.reason
        ),
        None => format!("{} ({}): {}", result.mode, checking, result.reason),
    };
    if let Ok(log) = RunLog::open(repo) {
        let _ = log.append_event(&result.task_id, kind, &detail);
    }
}

fn worker_environment(
    request: &DelegationRequest,
    options: &DelegateOptions,
    directory: &Path,
    cwd: &Path,
) -> Result<Vec<(String, String)>, String> {
    let mut env = vec![
        ("VERITY_WORKER_MODE".into(), request.mode.kind().into()),
        (
            "VERITY_WORKTREE".into(),
            if matches!(request.mode, DelegationMode::Audit) {
                String::new()
            } else {
                cwd.to_string_lossy().into_owned()
            },
        ),
        ("VERITY_DISABLE_SUBAGENT_TOOLS".into(), "1".into()),
        (
            "PI_CODING_AGENT_DIR".into(),
            directory.join("pi-agent").to_string_lossy().into_owned(),
        ),
    ];
    private_directory(&directory.join("pi-agent"))?;
    if let Some(raw) = &options.providers_json {
        let providers: Vec<serde_json::Value> = serde_json::from_str(raw)
            .map_err(|e| format!("invalid controller provider registration: {e}"))?;
        let matching: Vec<_> = providers
            .into_iter()
            .filter(|entry| entry["id"].as_str() == Some(request.execution.provider.as_str()))
            .collect();
        if matching.len() > 1 {
            return Err("duplicate selected provider registration".into());
        }
        if let Some(provider) = matching.first() {
            if !provider["models"].as_array().is_some_and(|models| {
                models
                    .iter()
                    .any(|model| model.as_str() == Some(request.execution.model.as_str()))
            }) {
                return Err("selected model is absent from selected provider registration".into());
            }
            if let Some(key_name) = provider["api_key_env"]
                .as_str()
                .filter(|key| !key.is_empty())
            {
                if !key_name.starts_with("VERITY_DESKTOP_KEY_")
                    || !key_name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
                {
                    return Err("invalid selected credential variable".into());
                }
                let key = options
                    .provider_keys
                    .get(key_name)
                    .ok_or("selected provider credential unavailable")?;
                env.push((key_name.into(), key.clone()));
            }
            env.push((
                "VERITY_DESKTOP_PROVIDERS".into(),
                serde_json::to_string(&matching).map_err(|e| e.to_string())?,
            ));
            return Ok(env);
        }
    }
    env.push(("VERITY_DESKTOP_PROVIDERS".into(), "[]".into()));
    let key_name = match request.execution.provider.as_str() {
        "openai" => "OPENAI_API_KEY",
        "anthropic" => "ANTHROPIC_API_KEY",
        "google" | "gemini" => "GEMINI_API_KEY",
        "openrouter" => "OPENROUTER_API_KEY",
        _ => return Err("selected provider registration unavailable".into()),
    };
    if let Some(key) = options.provider_keys.get(key_name) {
        env.push((key_name.into(), key.clone()));
    } else {
        return Err(
            "selected provider credential unavailable; no user-wide authentication fallback".into(),
        );
    }
    Ok(env)
}

fn clean_candidate(worktree: &Path) -> Result<(), String> {
    let output = git::run_git(
        worktree,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    )
    .map_err(ge)?;
    if !output.status.success() || !output.stdout.is_empty() {
        return Err("candidate contains uncommitted or untracked files".into());
    }
    Ok(())
}

fn verify_checker_checkout(worktree: &Path, expected: &CommitOid) -> Result<(), String> {
    git::verify_checkout_integrity(worktree, expected).map_err(ge)
}

fn read_tree_oid(repo: &Path, commit: &CommitOid) -> Result<String, String> {
    let output = git::run_git(
        repo,
        &["rev-parse", &format!("{}^{{tree}}", commit.as_str())],
    )
    .map_err(ge)?;
    if !output.status.success() {
        return Err(format!(
            "failed to resolve candidate tree OID for {}: {}",
            commit.as_str(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let tree = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if tree.is_empty() {
        return Err("empty candidate tree OID".into());
    }
    Ok(tree)
}

fn sync_live_cancel(
    directory: &Path,
    deadline: &Deadline,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    if directory.join(CANCEL_REQUESTED_FILE).is_file()
        || matches!(
            read_outcome_claim(directory),
            Ok(Some(OutcomeClaim::Cancel))
        )
    {
        cancelled.store(true, Ordering::Relaxed);
    }
    deadline.remaining(cancelled).map(|_| ())
}

fn planned_check_ids(mode: &DelegationMode) -> Vec<&str> {
    match mode {
        DelegationMode::Tested { checks, .. } => checks.iter().map(|c| c.id.as_str()).collect(),
        DelegationMode::Formal { contract, .. } => {
            contract.checks.iter().map(|c| c.id.as_str()).collect()
        }
        _ => Vec::new(),
    }
}

fn build_worker_prompt(
    request: &DelegationRequest,
    repo: &Path,
    cwd: &Path,
    repair_feedback: Option<&serde_json::Value>,
) -> Result<String, String> {
    if matches!(request.mode, DelegationMode::Audit) {
        return Ok(format!(
            "Read-only audit. Repository {}. No worktree was created. Do not modify files or Git state. Only inspect and report.\n\n{}",
            repo.display(),
            request.goal
        ));
    }
    let warning = if let DelegationMode::Unchecked {
        exception_reason, ..
    } = &request.mode
    {
        format!("WARNING: unchecked work is discouraged. Stop and use a checked mode unless supported testing/formal paths genuinely cannot apply. Exception supplied by the main agent: {exception_reason}\n")
    } else {
        String::new()
    };
    let mut prompt = format!(
        "{warning}Assigned worktree: {}\nWork and commit ONLY in this exact worktree. Do not create another worktree. Do not edit shared Git/controller metadata. Dedicated edit/write tools are restricted to this tree; native shell commands remain cooperative. The fixed main-owned request follows. Do not weaken baseline tests, configuration or formal artifacts. Commit all intended files. Your FINAL answer must be a JSON object {{\"candidate_commit\":\"<full HEAD SHA>\",\"summary\":\"what changed\"}}. The controller independently checks the committed candidate; never report a checker verdict.\n\n{}\n\n{}",
        cwd.display(),
        request.to_json(),
        request.goal
    );
    if let Some(feedback) = repair_feedback {
        let encoded = serde_json::to_string(feedback).map_err(|e| e.to_string())?;
        prompt.push_str("\n\nController repair diagnostic (strict JSON; invocation-local ref slots bound in VerificationStore):\n");
        prompt.push_str(&encoded);
    }
    Ok(prompt)
}

#[allow(clippy::too_many_arguments)]
fn run_planned_check(
    request: &DelegationRequest,
    baseline_cases: &BTreeMap<String, Vec<String>>,
    repo: &Path,
    checker_path: &Path,
    evidence_dir: &Path,
    directory: &Path,
    deadline: &Deadline,
    cancelled: &AtomicBool,
    check_index: usize,
    result: &mut DelegationResult,
) -> Result<CheckResult, String> {
    let context = check_context(repo, checker_path, evidence_dir, deadline, cancelled)?;
    match &request.mode {
        DelegationMode::Tested { checks, .. } => {
            let check = &checks[check_index];
            let mut checked = checks::run_test(&context, check, check_index);
            if let Some(required) = baseline_cases
                .get(&check.id)
                .filter(|_| checked.outcome == CheckingOutcome::Passed)
            {
                if let Some(missing) = required
                    .iter()
                    .find(|identity| !checked.case_ids.contains(identity))
                {
                    checked.outcome = CheckingOutcome::Failed;
                    checked.reason =
                        format!("required baseline test case did not execute: {missing}");
                }
            }
            Ok(checked)
        }
        DelegationMode::Formal { contract, .. } => {
            result.phase = Some("formal".into());
            let _ = write_result(directory, result);
            let check = &contract.checks[check_index];
            Ok(checks::run_formal_with_phase(
                &context,
                check,
                check_index,
                |phase| {
                    result.phase = Some(phase.to_string());
                    let _ = write_result(directory, result);
                },
            ))
        }
        _ => unreachable!(),
    }
}

fn failed_checks_summary(checks: &[CheckResult]) -> String {
    checks
        .iter()
        .filter(|check| check.outcome != CheckingOutcome::Passed)
        .map(|check| format!("{}: {}", check.id, check.reason))
        .collect::<Vec<_>>()
        .join("; ")
}

fn extract_attempt_counterexamples(result: &DelegationResult) -> Vec<CounterexampleV1> {
    let mut out = Vec::new();
    for check in &result.checks {
        if check.outcome == CheckingOutcome::Passed {
            continue;
        }
        if !check.counterexamples.is_empty() {
            out.extend(check.counterexamples.iter().cloned());
        } else {
            out.push(CounterexampleV1::CodeExample {
                check_id: check.id.clone(),
                target: check.id.clone(),
                case_id: None,
                summary: checks::compact_line(&check.reason, 240),
                scope: check.scope.unwrap_or(ClaimScope::Code),
                replay: ReplayStatus::Confirmed,
                evidence_digest: SpecDigest::of_spec(&check.reason).to_hex(),
            });
        }
    }
    out
}

fn build_repair_feedback(
    next_attempt: u32,
    max_attempts: u32,
    previous_attempt: u32,
    retry_reason: RepairRetryReason,
    confirmed_witnesses: &BTreeSet<String>,
    diagnostics: &[(u32, CounterexampleV1)],
) -> serde_json::Value {
    let entries: Vec<serde_json::Value> = diagnostics
        .iter()
        .map(|(slot, ce)| {
            serde_json::json!({
                "ref": slot,
                "check_id": ce.check_id(),
                "counterexample": ce,
            })
        })
        .collect();
    serde_json::json!({
        "attempt": next_attempt,
        "max_attempts": max_attempts,
        "previous_attempt": previous_attempt,
        "retry_reason": retry_reason,
        "witness_check_ids": confirmed_witnesses,
        "diagnostics": entries,
    })
}

#[allow(clippy::too_many_arguments)]
fn execute(
    request: &DelegationRequest,
    task: &TaskId,
    plan_version: &PlanVersion,
    candidate_reference: &str,
    options: &DelegateOptions,
    repo: &Path,
    directory: &Path,
    deadline: &Deadline,
    result: &mut DelegationResult,
    worker_timed_out: &mut bool,
    repair_state_out: &mut Option<RepairState>,
) -> Result<(), String> {
    let mut frozen = BTreeMap::new();
    let (formal_projects, authoritative): (Vec<&str>, BTreeSet<String>) = match &request.mode {
        DelegationMode::Formal { contract, .. } => (
            contract
                .checks
                .iter()
                .map(|c| c.project_dir.as_str())
                .collect(),
            contract
                .checks
                .iter()
                .flat_map(|check| {
                    check.artifacts.iter().map(|artifact| {
                        let path = artifact.path.trim_end_matches('/');
                        if check.project_dir == "." {
                            path.to_owned()
                        } else {
                            format!("{}/{path}", check.project_dir.trim_end_matches('/'))
                        }
                    })
                })
                .collect(),
        ),
        _ => (vec![], BTreeSet::new()),
    };
    let mut baseline_cases: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut base_commit: Option<CommitOid> = None;
    let cwd = if let Some((base_ref, _, _)) = request.mode.workspace() {
        let base = git::read_ref(repo, &format!("{base_ref}^{{commit}}"))
            .map_err(ge)?
            .ok_or("base_ref does not identify a commit")?;
        if let DelegationMode::Tested {
            checks,
            write_scope,
            ..
        } = &request.mode
        {
            frozen = checks::freeze_baseline(repo, &base, checks, write_scope)?;
        } else if let DelegationMode::Formal {
            contract,
            write_scope,
            ..
        } = &request.mode
        {
            checks::validate_base_formal_artifacts(repo, &base, &contract.checks, write_scope)?;
            frozen = checks::freeze_runner_configs(repo, &base, &formal_projects)?;
            frozen.retain(|path, _| !authoritative.contains(path));
        }
        let worktree = repo.join(".verity/worktrees").join(task.as_str());
        create_delegation_worktree(repo, &worktree, task, &base)?;
        let worktree = checks::external_native_path(&worktree.canonicalize().map_err(io)?);
        result.worktree_path = Some(worktree.to_string_lossy().into_owned());
        result.base_commit = Some(base.as_str().into());
        result.candidate_commit = Some(base.as_str().into());
        write_result(directory, result)?;
        git::update_ref_cas(repo, candidate_reference, &base, None).map_err(ge)?;
        base_commit = Some(base);
        worktree
    } else {
        repo.to_path_buf()
    };
    if let DelegationMode::Tested {
        checks: required,
        write_scope,
        ..
    } = &request.mode
    {
        let base = base_commit.as_ref().ok_or("missing base identity")?;
        let path = scratch_checker_path(task.as_str(), "baseline");
        git::create_scratch_checkout(repo, &path, base).map_err(ge)?;
        let baseline = ScratchCheckerDir { path };
        verify_checker_checkout(&baseline.path, base)?;
        let evidence = directory.join("baseline-checks");
        private_directory(&evidence)?;
        let baseline_ctx = || {
            check_context(
                repo,
                &baseline.path,
                &evidence,
                deadline,
                &options.cancelled,
            )
        };
        let mut number = 0;
        for check in required {
            let mut identities = vec![];
            let project = baseline.path.join(check.project_dir.trim_end_matches('/'));
            let cargo_targets = if check.adapter == TestAdapter::Cargo {
                let paths = checks::baseline_cargo_targets(&baseline_ctx()?, check)?;
                checks::freeze_cargo_targets(repo, base, check, &paths, write_scope, &mut frozen)?;
                paths
            } else {
                vec![]
            };
            for (index, target) in check.targets.iter().enumerate() {
                let existed = if check.adapter == TestAdapter::Cargo {
                    cargo_targets[index].is_some()
                } else {
                    project.join(target.trim_end_matches('/')).is_file()
                };
                if !existed {
                    continue;
                }
                let mut single = check.clone();
                single.targets = vec![target.clone()];
                let context = baseline_ctx()?;
                let discovery = checks::run_test(&context, &single, number);
                deadline.remaining(&options.cancelled)?;
                verify_checker_checkout(&baseline.path, base)?;
                number += 1;
                if discovery.case_ids.is_empty()
                    || discovery.unavailable
                    || !(discovery.outcome == CheckingOutcome::Passed
                        || discovery.reason.starts_with("required tests did not pass:"))
                {
                    return Err(format!(
                        "unavailable: cannot freeze required baseline case identities for {}: {}",
                        check.id, discovery.reason
                    ));
                }
                identities.extend(discovery.case_ids);
            }
            baseline_cases.insert(check.id.clone(), identities);
        }
        atomic_write(
            &directory.join("baseline-case-ids.json"),
            &serde_json::to_string(&baseline_cases).map_err(|e| e.to_string())?,
        )?;
        result
            .evidence
            .push(evidence.to_string_lossy().into_owned());
    }
    if result.base_commit.is_some() {
        atomic_write(
            &directory.join("baseline.json"),
            &serde_json::to_string(&frozen).map_err(|e| e.to_string())?,
        )?;
    }
    write_result(directory, result)?;
    let bootstrap = directory.join("verity-worker.ts");
    fs::write(&bootstrap, include_str!("../../resources/verity-worker.ts")).map_err(io)?;
    fs::write(
        directory.join("worker-policy.mjs"),
        include_str!("../../resources/worker-policy.mjs"),
    )
    .map_err(io)?;
    let environment = worker_environment(request, options, directory, &cwd)?;
    let mut cfg = PiRpcConfig::default_pi(cwd.clone());
    if let Some(program) = &options.pi_program {
        cfg.program = program.clone();
    }
    cfg.args = options.pi_args.clone();
    cfg.args.extend(
        [
            "--mode",
            "rpc",
            "--no-session",
            "--no-extensions",
            "--no-skills",
            "--no-prompt-templates",
            "--no-themes",
            "-e",
        ]
        .into_iter()
        .map(str::to_string),
    );
    cfg.args.push(bootstrap.to_string_lossy().into_owned());
    if matches!(request.mode, DelegationMode::Audit) {
        cfg.args
            .extend(["--tools".into(), "read,grep,find,ls".into()]);
    }
    cfg.max_tool_calls = request.execution.max_tool_calls;

    let checked_mode = matches!(
        request.mode,
        DelegationMode::Tested { .. } | DelegationMode::Formal { .. }
    );
    let max_attempts = if checked_mode {
        options.max_repair_attempts.max(1)
    } else {
        1
    };
    let multi_attempt = checked_mode && max_attempts > 1;
    let repair_plan = RepairPlan {
        initial_budget: request.execution.timeout_secs.saturating_mul(1_000),
        final_check_reserve: if multi_attempt {
            options.final_check_reserve_secs.saturating_mul(1_000)
        } else {
            0
        },
        max_attempts,
        min_retry_budget: if multi_attempt { 1_000 } else { 0 },
    };
    let record_private = |result: &DelegationResult,
                          attempt_index: u32,
                          retry_reason: Option<RepairRetryReason>,
                          stop_reason: Option<RepairStopReason>| {
        publish_verification_bundle(
            repo,
            plan_version,
            request,
            result,
            PublishBundleKind::PrivateRepairAttempt {
                attempt_index,
                retry_reason,
                stop_reason,
            },
        )
    };
    let record_stop = |result: &DelegationResult, attempt_index: u32, reason: RepairStopReason| {
        if max_attempts > 1 {
            let _ = record_private(result, attempt_index, None, Some(reason));
        }
    };
    let mut repair_state = RepairState::new(repair_plan);
    let mut step_repair =
        |outcome: AttemptOutcome, attempt_cost: u64, duplicate_candidate: bool| {
            let (next_state, decision) = reduce_repair_step(
                repair_plan,
                repair_state,
                RepairStepInput {
                    outcome,
                    attempt_cost,
                    duplicate_candidate,
                },
            );
            repair_state = next_state;
            *repair_state_out = Some(repair_state);
            decision
        };
    let mut seen_failed_trees: BTreeSet<String> = BTreeSet::new();
    let mut confirmed_witnesses: BTreeSet<String> = BTreeSet::new();
    let mut repair_feedback: Option<serde_json::Value> = None;
    let toolchain_tripwire = if matches!(
        request.mode,
        DelegationMode::Tested { .. } | DelegationMode::Formal { .. }
    ) {
        Some(checks::ToolchainSnapshot::capture(
            repo,
            checks::tripwire::checker_tools(&request.mode),
            &[],
        )?)
    } else {
        None
    };
    let mut current_ref_commit = base_commit.clone();
    let mut total_tool_calls: usize = 0;

    for attempt_index in 1..=max_attempts {
        if let Err(err) = sync_live_cancel(directory, deadline, &options.cancelled) {
            let outcome = if deadline.abort_signal(&options.cancelled) == AbortSignal::Cancelled {
                AttemptOutcome::Cancelled
            } else {
                AttemptOutcome::TimedOut
            };
            step_repair(outcome, 0, false);
            return Err(err);
        }

        let attempt_started = Instant::now();
        let remaining = deadline.remaining(&options.cancelled)?;
        let reserve = Duration::from_millis(repair_plan.effective_reserve());
        let min_retry_budget = Duration::from_millis(repair_plan.min_retry_budget);
        if multi_attempt
            && (remaining <= reserve
                || (attempt_index > 1 && remaining.saturating_sub(reserve) < min_retry_budget))
        {
            result.failure_kind = Some(FailureKind::BudgetExceeded);
            record_stop(result, attempt_index, RepairStopReason::BudgetExhausted);
            return Err("repair budget exhausted before final-check reserve".into());
        }
        let remaining_calls = request
            .execution
            .max_tool_calls
            .saturating_sub(total_tool_calls);
        if remaining_calls == 0 {
            result.failure_kind = Some(FailureKind::BudgetExceeded);
            record_stop(result, attempt_index, RepairStopReason::BudgetExhausted);
            return Err("tool-call budget exhausted".into());
        }
        cfg.max_tool_calls = remaining_calls;
        cfg.timeout = if multi_attempt {
            remaining.saturating_sub(reserve)
        } else {
            remaining
        };
        if attempt_index > 1 {
            result.checks.clear();
            result.checked_commit = None;
            result.failure_kind = None;
        }

        let prompt = build_worker_prompt(request, repo, &cwd, repair_feedback.as_ref())?;
        result.phase = Some("worker".into());
        write_result(directory, result)?;
        let worker_started = Instant::now();
        let transcript_path = directory.join("transcript.json");
        let mut transcript_builder = TranscriptBuilder::new(task.as_str(), &prompt);
        let _ = atomic_write(&transcript_path, &transcript_builder.render(0.0));
        let mut last_transcript_flush = Instant::now();
        let worker_outcome = run_selected_pi_prompt_with_listener(
            &cfg,
            &request.execution,
            &environment,
            &prompt,
            &options.cancelled,
            &directory.join("worker"),
            |line| {
                let milestone = transcript_builder.push_line(line);
                if milestone || last_transcript_flush.elapsed() >= Duration::from_millis(250) {
                    let _ = atomic_write(
                        &transcript_path,
                        &transcript_builder.render(worker_started.elapsed().as_secs_f64()),
                    );
                    last_transcript_flush = Instant::now();
                }
            },
        );
        let worked_duration_secs = worker_started.elapsed().as_secs_f64();
        let _ = atomic_write(
            &transcript_path,
            &transcript_builder.render(worked_duration_secs),
        );
        let worker = match worker_outcome {
            Ok(worker) => worker,
            Err(error) => {
                total_tool_calls = total_tool_calls.saturating_add(error.tool_calls());
                result.tool_calls = total_tool_calls;
                let err_msg = match error {
                    PiRpcError::Timeout { .. } => {
                        *worker_timed_out = true;
                        result.failure_kind = Some(FailureKind::Timeout);
                        "worker timed out".to_string()
                    }
                    PiRpcError::InactivityTimeout { .. } => {
                        *worker_timed_out = true;
                        result.failure_kind = Some(FailureKind::Timeout);
                        "worker timed out due to inactivity".to_string()
                    }
                    PiRpcError::ToolCallBudgetExceeded { .. } => {
                        result.failure_kind = Some(FailureKind::BudgetExceeded);
                        error.to_string()
                    }
                    PiRpcError::Protocol { ref message, .. }
                        if verity_core::pi_wire::is_upstream_unavailable_error(message) =>
                    {
                        result.failure_kind = Some(FailureKind::UpstreamUnavailable);
                        error.to_string()
                    }
                    other => {
                        result.failure_kind = Some(FailureKind::WorkerError);
                        other.to_string()
                    }
                };
                let attempt_cost = elapsed_ms(attempt_started);
                let step_outcome = match deadline.abort_signal(&options.cancelled) {
                    AbortSignal::Cancelled => AttemptOutcome::Cancelled,
                    AbortSignal::TimedOut => AttemptOutcome::TimedOut,
                    AbortSignal::None if *worker_timed_out => AttemptOutcome::TimedOut,
                    AbortSignal::None => AttemptOutcome::InfrastructureBlocked,
                };
                step_repair(step_outcome, attempt_cost, false);
                return Err(err_msg);
            }
        };
        total_tool_calls = total_tool_calls.saturating_add(worker.tool_calls);
        result.tool_calls = total_tool_calls;
        result.summary = worker.final_text.clone();
        sync_live_cancel(directory, deadline, &options.cancelled)?;
        if !worker.settled {
            return Err(
                match bounded_redacted_stderr_tail(&directory.join("worker.stderr")) {
                    Some(tail) => format!("worker did not settle (stderr: {tail})"),
                    None => "worker did not settle".into(),
                },
            );
        }
        if matches!(request.mode, DelegationMode::Audit) {
            result.reason =
                "audit completed without a worker worktree or checking operation".into();
            return Ok(());
        }
        let submission: serde_json::Value = serde_json::from_str(worker.final_text.trim())
            .map_err(|e| format!("missing or malformed structured candidate submission: {e}"))?;
        result.summary = submission["summary"]
            .as_str()
            .filter(|summary| !summary.trim().is_empty())
            .ok_or("submission requires a readable summary")?
            .into();
        let declared = CommitOid::parse(
            submission["candidate_commit"]
                .as_str()
                .ok_or("submission requires candidate_commit")?,
        )
        .map_err(|e| e.to_string())?;
        let head = git::read_ref(&cwd, "HEAD^{commit}")
            .map_err(ge)?
            .ok_or("missing worker HEAD")?;
        if declared != head {
            return Err("submitted candidate does not match stopped worker HEAD".into());
        }
        let base = base_commit.as_ref().ok_or("missing base identity")?;
        if head == *base {
            return Err("worker did not commit a candidate".into());
        }
        clean_candidate(&cwd)?;
        if !git::is_ancestor(repo, base, &head).map_err(ge)? {
            return Err("candidate is not descended from the assigned base".into());
        }
        if current_ref_commit.as_ref() != Some(&head) {
            let expected_old = current_ref_commit.as_ref().ok_or("missing candidate ref")?;
            write_pending_candidate(directory, &head)?;
            git::update_ref_cas(repo, candidate_reference, &head, Some(expected_old))
                .map_err(ge)?;
            current_ref_commit = Some(head.clone());
        }
        result.candidate_commit = Some(head.as_str().into());
        write_result(directory, result)?;
        let _ = clear_pending_candidate(directory);
        let changed = git::changed_paths(repo, base, &head).map_err(ge)?;
        let (_, scope, forbidden) = request.mode.workspace().ok_or("missing write scope")?;
        let paths = |values: &[String]| {
            values
                .iter()
                .map(|p| RelPath::parse(p).map_err(|e| e.to_string()))
                .collect::<Result<Vec<_>, _>>()
        };
        let mut forbidden_paths = paths(forbidden)?;
        for artifact in &authoritative {
            let rel = RelPath::parse(artifact).map_err(|e| e.to_string())?;
            if changed.iter().any(|c| c == &rel) {
                return Err(format!("main-owned formal artifact changed: {artifact}"));
            }
            forbidden_paths.push(rel);
        }
        check_scope(&changed, &paths(scope)?, &forbidden_paths).map_err(|e| e.to_string())?;
        checks::validate_baseline(repo, &head, &frozen)?;
        if let DelegationMode::Tested { checks, .. } = &request.mode {
            checks::validate_added_runner_configs(repo, base, &head, checks)?;
        } else if !formal_projects.is_empty() {
            checks::validate_added_configs(repo, base, &head, &formal_projects, &authoritative)?;
        }
        if matches!(request.mode, DelegationMode::Unchecked { .. }) {
            result.reason =
                "unchecked candidate retained; no tests or formal obligations were run".into();
            return Ok(());
        }

        let candidate_tree = read_tree_oid(repo, &head)?;
        if seen_failed_trees.contains(&candidate_tree) {
            let decision = step_repair(
                AttemptOutcome::FailedChecks {
                    new_witnesses: 0,
                    regressed_witnesses: 0,
                },
                elapsed_ms(attempt_started),
                true,
            );
            let stop_reason = match decision {
                RepairDecision::Terminate { reason } => reason,
                _ => RepairStopReason::DuplicateCandidate,
            };
            result.failure_kind = Some(FailureKind::ControllerRejected);
            result.reason =
                format!("duplicate failed candidate tree {candidate_tree} rejected by repair loop");
            record_stop(result, attempt_index, stop_reason);
            return Err(result.reason.clone());
        }

        if let Some(ref snapshot) = toolchain_tripwire {
            snapshot.verify_unchanged()?;
        }
        result.phase = Some("checking".into());
        let _ = write_result(directory, result);
        let evidence_dir = if attempt_index == 1 {
            directory.to_path_buf()
        } else {
            let attempt_dir = directory.join(format!("repair-attempt-{attempt_index}"));
            private_directory(&attempt_dir)?;
            attempt_dir
        };
        let checker_path = scratch_checker_path(task.as_str(), "candidate");
        git::create_scratch_checkout(repo, &checker_path, &head).map_err(ge)?;
        let checker = ScratchCheckerDir { path: checker_path };
        verify_checker_checkout(&checker.path, &head)?;
        if let DelegationMode::Formal { contract, .. } = &request.mode {
            checks::validate_formal_artifacts(&checker.path, &contract.checks)?;
        }

        let record = |result: &mut DelegationResult,
                      mut checked: CheckResult|
         -> Result<(), String> {
            let verified = with_cleanup_git(|| verify_checker_checkout(&checker.path, &head));
            if let Err(reason) = &verified {
                checked.outcome = CheckingOutcome::Failed;
                checked.reason.clone_from(reason);
            }
            let check_reason = checked.reason.clone();
            result.checks.push(checked);
            verified?;
            if let Err(err) = sync_live_cancel(directory, deadline, &options.cancelled) {
                if !result.checks.iter().any(|check| check.unavailable) {
                    result.checked_commit = Some(head.as_str().into());
                }
                if err.contains("wall-clock timeout") && check_reason.contains("wall-clock timeout")
                {
                    return Err(check_reason);
                }
                return Err(err);
            }
            Ok(())
        };

        let planned_ids = planned_check_ids(&request.mode);
        let (witness_indices, remaining_indices): (Vec<usize>, Vec<usize>) =
            (0..planned_ids.len()).partition(|&idx| confirmed_witnesses.contains(planned_ids[idx]));
        let run_and_record =
            |check_index: usize, result: &mut DelegationResult| -> Result<(bool, bool), String> {
                sync_live_cancel(directory, deadline, &options.cancelled)?;
                with_cleanup_git(|| git::clean_ignored(&checker.path).map_err(ge))?;
                let checked = run_planned_check(
                    request,
                    &baseline_cases,
                    repo,
                    &checker.path,
                    &evidence_dir,
                    directory,
                    deadline,
                    &options.cancelled,
                    check_index,
                    result,
                )?;
                let (failed, unavailable) = (
                    checked.outcome != CheckingOutcome::Passed,
                    checked.unavailable,
                );
                record(result, checked)?;
                Ok((failed, unavailable))
            };

        // Phase A: Replay accumulated confirmed witnesses W before running the full frozen gate.
        let mut regressed_witnesses: u32 = 0;
        let mut witness_regressed = false;
        for check_index in witness_indices {
            let (failed, unavailable) = run_and_record(check_index, result)?;
            if unavailable || failed {
                if !unavailable {
                    regressed_witnesses = regressed_witnesses.saturating_add(1);
                }
                witness_regressed = true;
                break;
            }
        }

        // Phase B: Run remaining frozen gate checks only if all confirmed witnesses passed.
        if !witness_regressed {
            for check_index in remaining_indices {
                run_and_record(check_index, result)?;
            }
        }

        drop(checker);

        if git::read_ref(&cwd, "HEAD").map_err(ge)?.as_ref() != Some(&head)
            || git::read_ref(repo, candidate_reference)
                .map_err(ge)?
                .as_ref()
                != Some(&head)
        {
            return Err("candidate identity changed during checking".into());
        }
        clean_candidate(&cwd)?;
        if !witness_regressed && !result.checks.iter().any(|check| check.unavailable) {
            result.checked_commit = Some(head.as_str().into());
        }
        sync_live_cancel(directory, deadline, &options.cancelled)?;

        let attempt_cost = elapsed_ms(attempt_started);
        if result.checks.iter().any(|check| check.unavailable) {
            result.reason = failed_checks_summary(&result.checks);
            step_repair(AttemptOutcome::InfrastructureBlocked, attempt_cost, false);
            record_stop(
                result,
                attempt_index,
                RepairStopReason::InfrastructureBlocked,
            );
            return Ok(());
        }

        let observed: Vec<ObligationOutcome<&str>> = result
            .checks
            .iter()
            .map(|check| ObligationOutcome {
                id: check.id.as_str(),
                outcome: check.outcome,
            })
            .collect();
        let eligible = !witness_regressed
            && all_checks_passed(&result.checks)
            && is_eligible_for_consumption(&ConsumptionEligibilityInput {
                mode: request.mode.mode_kind(),
                abort: deadline.abort_signal(&options.cancelled),
                lifecycle: Lifecycle::Completed,
                checking: CheckingOutcome::Passed,
                candidate_oid: result.candidate_commit.as_ref(),
                checked_oid: result.checked_commit.as_ref(),
                planned_obligations: &planned_ids,
                observed_obligations: &observed,
            });

        if eligible {
            if step_repair(AttemptOutcome::Passed, attempt_cost, false) == RepairDecision::Publish {
                result.reason = "every required check passed on the exact candidate commit".into();
                return Ok(());
            }
            return Err("repair controller declined publication of eligible candidate".into());
        }

        seen_failed_trees.insert(candidate_tree);
        let mut new_witnesses: u32 = 0;
        for check in &result.checks {
            if check.outcome != CheckingOutcome::Passed
                && confirmed_witnesses.insert(check.id.clone())
            {
                new_witnesses = new_witnesses.saturating_add(1);
            }
        }
        let summary = failed_checks_summary(&result.checks);
        result.reason = if witness_regressed {
            format!("witness regression: {summary}")
        } else {
            summary
        };

        let decision = step_repair(
            AttemptOutcome::FailedChecks {
                new_witnesses,
                regressed_witnesses,
            },
            attempt_cost,
            false,
        );
        match decision {
            RepairDecision::RetryPrivate { reason, .. } => {
                let diagnostics = record_private(result, attempt_index, Some(reason), None)?;
                repair_feedback = Some(build_repair_feedback(
                    attempt_index + 1,
                    max_attempts,
                    attempt_index,
                    reason,
                    &confirmed_witnesses,
                    &diagnostics,
                ));
            }
            RepairDecision::Terminate {
                reason: stop_reason,
            } => {
                record_stop(result, attempt_index, stop_reason);
                return Ok(());
            }
            RepairDecision::Publish => {
                return Err("repair reducer unexpectedly authorized publication on failure".into());
            }
        }
    }

    Ok(())
}
fn register_delegation_plan(
    repo: &Path,
    task: &TaskId,
    request: &DelegationRequest,
) -> Result<PlanVersion, String> {
    let mut store = VerificationStore::open_for_repo(repo).map_err(|e| e.to_string())?;
    let plan_payload = serde_json::to_value(request).map_err(|e| e.to_string())?;
    let expected_digest = canonical_object_digest(ObjectKind::Plan.as_str(), &plan_payload)
        .map_err(|e| e.to_string())?;
    let existing_rev = match store
        .latest_plan(task.as_str())
        .map_err(|e| e.to_string())?
    {
        Some(existing) if existing.plan_digest == expected_digest => return Ok(existing),
        Some(existing) => Some(existing.revision),
        None => None,
    };
    store
        .register_plan(task.as_str(), existing_rev, &plan_payload)
        .map_err(|e| e.to_string())
}

enum PublishBundleKind {
    PrivateRepairAttempt {
        attempt_index: u32,
        retry_reason: Option<RepairRetryReason>,
        stop_reason: Option<RepairStopReason>,
    },
    TerminalReceipt {
        repair_state: Option<RepairState>,
    },
}

fn publish_verification_bundle(
    repo: &Path,
    plan: &PlanVersion,
    request: &DelegationRequest,
    result: &DelegationResult,
    kind: PublishBundleKind,
) -> Result<Vec<(u32, CounterexampleV1)>, String> {
    let mut store = VerificationStore::open_for_repo(repo).map_err(|e| e.to_string())?;
    let has_cargo_check = matches!(
        &request.mode,
        DelegationMode::Tested { checks, .. }
            if checks.iter().any(|check| check.adapter == TestAdapter::Cargo)
    );
    let target_isolation = if has_cargo_check {
        checks::CARGO_TARGET_ISOLATION_MODE
    } else {
        "not_applicable"
    };
    let check_versions: Vec<serde_json::Value> = result
        .checks
        .iter()
        .map(|check| {
            serde_json::json!({
                "id": check.id,
                "outcome": check.outcome,
                "version": check.version,
            })
        })
        .collect();
    let attempt_field = match kind {
        PublishBundleKind::PrivateRepairAttempt { attempt_index, .. } => Some(attempt_index),
        PublishBundleKind::TerminalReceipt { .. } => None,
    };
    let mut derivation_payload = serde_json::json!({
        "schema_version": SCHEMA_VERSION,
        "mode": result.mode,
        "target_isolation": target_isolation,
        "base_commit": result.base_commit,
        "candidate_commit": result.candidate_commit,
        "checked_commit": result.checked_commit,
        "checks": check_versions,
    });
    if let Some(attempt_index) = attempt_field {
        derivation_payload["attempt"] = serde_json::json!(attempt_index);
    } else {
        derivation_payload["cargo_incremental"] = if has_cargo_check {
            serde_json::json!(0)
        } else {
            serde_json::Value::Null
        };
    }
    let derivation_digest = store
        .put_derivation(&derivation_payload)
        .map_err(|e| e.to_string())?;

    let primary_edge = |parent, kind| EdgeSpec {
        child: EdgeEndpoint::Primary,
        parent,
        kind,
    };
    let mut edges = vec![
        primary_edge(plan.plan_digest, EdgeKind::DerivesFrom),
        primary_edge(derivation_digest.as_spec_digest(), EdgeKind::DerivesFrom),
    ];

    for check in &result.checks {
        let mut evidence_payload = serde_json::json!({
            "schema_version": SCHEMA_VERSION,
            "check": ConsumerCheckDto::from(check),
            "evidence_artifact_count": check.evidence.len(),
        });
        if let Some(attempt_index) = attempt_field {
            evidence_payload["attempt"] = serde_json::json!(attempt_index);
        }
        let ev_digest = store
            .put_object(ObjectKind::Evidence, &evidence_payload)
            .map_err(|e| e.to_string())?;
        edges.push(primary_edge(ev_digest, EdgeKind::Evidence));
    }

    let counterexamples = match kind {
        PublishBundleKind::PrivateRepairAttempt { .. } => extract_attempt_counterexamples(result),
        PublishBundleKind::TerminalReceipt { .. } => result
            .checks
            .iter()
            .flat_map(|check| check.counterexamples.iter().cloned())
            .collect(),
    };
    let mut diagnostic_entries = Vec::with_capacity(counterexamples.len());
    let mut diagnostic_refs = Vec::with_capacity(counterexamples.len());
    let mut bound_diagnostics = Vec::with_capacity(counterexamples.len());
    for (idx, ce) in counterexamples.into_iter().enumerate() {
        let slot = u32::try_from(idx + 1).map_err(|_| "diagnostic slot overflow".to_string())?;
        let ce_payload = serde_json::to_value(&ce).map_err(|e| e.to_string())?;
        let ce_digest = store
            .put_object(ObjectKind::Counterexample, &ce_payload)
            .map_err(|e| e.to_string())?;
        edges.push(primary_edge(ce_digest, EdgeKind::Evidence));
        diagnostic_refs.push(serde_json::json!({
            "ref": slot,
            "check_id": ce.check_id(),
        }));
        diagnostic_entries.push((slot, ce.check_id().to_string(), ce_payload));
        bound_diagnostics.push((slot, ce));
    }

    let (job_id, primary_kind, primary_payload, event_kind, event_detail) = match kind {
        PublishBundleKind::PrivateRepairAttempt {
            attempt_index,
            retry_reason,
            stop_reason,
        } => (
            format!("{}:repair:{}", result.task_id, attempt_index),
            ObjectKind::Action,
            serde_json::json!({
                "schema_version": SCHEMA_VERSION,
                "plan_id": plan.plan_id,
                "plan_revision": plan.revision,
                "attempt": attempt_index,
                "candidate_commit": result.candidate_commit,
                "checked_commit": result.checked_commit,
                "checks": result.checks.iter().map(ConsumerCheckDto::from).collect::<Vec<_>>(),
                "retry_reason": retry_reason,
                "stop_reason": stop_reason,
                "diagnostic_refs": diagnostic_refs,
            }),
            EventKind::Failed,
            serde_json::json!({
                "role": "private_repair_attempt",
                "attempt": attempt_index,
                "retry_reason": retry_reason,
                "stop_reason": stop_reason,
            }),
        ),
        PublishBundleKind::TerminalReceipt { repair_state } => {
            let event_kind = match result.lifecycle {
                Lifecycle::Completed => EventKind::Published,
                Lifecycle::Cancelled => EventKind::Cancelled,
                Lifecycle::Failed | Lifecycle::TimedOut | Lifecycle::Running => EventKind::Failed,
            };
            (
                result.task_id.clone(),
                ObjectKind::Receipt,
                serde_json::json!({
                    "schema_version": SCHEMA_VERSION,
                    "plan_id": plan.plan_id,
                    "plan_revision": plan.revision,
                    "ref_slot": 0u64,
                    "consumer_receipt": result.to_consumer_dto(Some(0), Vec::new()),
                    "build_derivation": {
                        "target_isolation": target_isolation,
                        "derivation_digest": derivation_digest.as_spec_digest().to_hex(),
                    },
                    "diagnostic_refs": diagnostic_refs,
                }),
                event_kind,
                serde_json::json!({
                    "role": "terminal_receipt",
                    "lifecycle": result.lifecycle,
                    "checking": result.checking,
                    "target_isolation": target_isolation,
                    "repair_attempts": repair_state.map(|s| s.attempts_used),
                    "witness_count": repair_state.map(|s| s.witness_count),
                }),
            )
        }
    };

    let extra_bindings: Vec<ExtraBindingSpec> = diagnostic_entries
        .into_iter()
        .map(|(slot, check_id, ce_payload)| {
            let mut diag_detail = serde_json::json!({
                "role": "repair_diagnostic",
                "check_id": check_id,
                "ref": slot,
            });
            if let Some(attempt_index) = attempt_field {
                diag_detail["attempt"] = serde_json::json!(attempt_index);
            }
            ExtraBindingSpec {
                slot,
                kind: ObjectKind::Counterexample,
                payload: ce_payload,
                edge_kind: EdgeKind::DerivesFrom,
                event_kind: EventKind::Published,
                event_detail: diag_detail,
            }
        })
        .collect();

    store
        .publish(&PublishRequest {
            job_id,
            plan_id: plan.plan_id.clone(),
            expected_plan_revision: plan.revision,
            expected_plan_digest: Some(plan.plan_digest),
            slot: 0,
            primary_kind,
            primary_payload,
            extra_objects: Vec::new(),
            extra_bindings,
            parent_bindings: Vec::new(),
            edges,
            event_kind,
            event_detail,
        })
        .map_err(|e| e.to_string())?;

    Ok(bound_diagnostics)
}
