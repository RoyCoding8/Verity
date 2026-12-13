use super::locks::{with_cleanup_git, CancellationMonitor, CheckerTree};
use super::storage::{
    atomic_write, private_directory, repository, reserve_task_directory, task_dir,
    TranscriptBuilder,
};
use super::verification_store::{
    EdgeEndpoint, EdgeKind, EdgeSpec, EventKind, ObjectKind, ParentBindingRequirement, PlanVersion,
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
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use verity_core::delegation::*;
use verity_core::sha256::canonical_object_digest;
use verity_core::{
    check_scope, resolve_delegation_outcome, AbortSignal, CommitOid, RelPath, TaskId,
};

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
    atomic_write(&directory.join("result.json"), &result.to_json())?;
    let mut worker_timed_out = false;
    let outcome = git::with_deadline(started, timeout, &options.cancelled, || {
        deadline.remaining(&options.cancelled)?;
        execute(
            &request,
            &task,
            &candidate_reference,
            &options,
            &repo,
            &directory,
            &deadline,
            &mut result,
            &mut worker_timed_out,
        )
    });
    if result.checked_commit.is_none() {
        if let Some(worktree) = &result.worktree_path {
            with_cleanup_git(|| {
                if let Ok(Some(candidate)) = git::read_ref(Path::new(worktree), "HEAD") {
                    if let Ok(Some(old)) = git::read_ref(&repo, &candidate_reference) {
                        if git::update_ref_cas(&repo, &candidate_reference, &candidate, Some(&old))
                            .is_ok()
                        {
                            result.candidate_commit = Some(candidate.as_str().into());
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
    if directory.join("cancel-requested").is_file() {
        options.cancelled.store(true, Ordering::Relaxed);
    }
    let abort = match deadline.abort_signal(&options.cancelled) {
        AbortSignal::None if worker_timed_out => AbortSignal::TimedOut,
        signal => signal,
    };
    let worker_ok = outcome.is_ok();
    let checks_passed = worker_ok
        && !result.checks.is_empty()
        && result
            .checks
            .iter()
            .all(|check| check.outcome == CheckingOutcome::Passed);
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
    result.elapsed_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    atomic_write(&directory.join("result.json"), &result.to_json())?;
    publish_terminal_receipt(&repo, &plan_version, &request, &result)?;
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
    if git::read_ref(worktree, "HEAD").map_err(ge)?.as_ref() != Some(expected) {
        return Err("checker HEAD changed from the pinned commit; verdict rejected".into());
    }
    let diff =
        git::run_git(worktree, &["diff", "--exit-code", expected.as_str(), "--"]).map_err(ge)?;
    if !diff.status.success() {
        return Err("checker changed tracked candidate inputs; verdict rejected".into());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn execute(
    request: &DelegationRequest,
    task: &TaskId,
    candidate_reference: &str,
    options: &DelegateOptions,
    repo: &Path,
    directory: &Path,
    deadline: &Deadline,
    result: &mut DelegationResult,
    worker_timed_out: &mut bool,
) -> Result<(), String> {
    let mut frozen = BTreeMap::new();
    let formal_projects: Vec<_> = match &request.mode {
        DelegationMode::Formal { contract, .. } => contract
            .checks
            .iter()
            .map(|check| check.project_dir.as_str())
            .collect(),
        _ => vec![],
    };
    let authoritative: BTreeSet<String> = match &request.mode {
        DelegationMode::Formal { contract, .. } => contract
            .checks
            .iter()
            .flat_map(|check| {
                check.artifacts.iter().map(|artifact| {
                    if check.project_dir == "." {
                        artifact.path.trim_end_matches('/').to_owned()
                    } else {
                        format!(
                            "{}/{}",
                            check.project_dir.trim_end_matches('/'),
                            artifact.path.trim_end_matches('/')
                        )
                    }
                })
            })
            .collect(),
        _ => BTreeSet::new(),
    };
    let mut baseline_cases: BTreeMap<String, Vec<String>> = BTreeMap::new();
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
        git::update_ref_cas(repo, candidate_reference, &base, None).map_err(ge)?;
        result.candidate_commit = Some(base.as_str().into());
        atomic_write(&directory.join("result.json"), &result.to_json())?;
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
        let base = CommitOid::parse(
            result
                .base_commit
                .as_deref()
                .ok_or("missing base identity")?,
        )
        .map_err(|e| e.to_string())?;
        let path = repo
            .join(".verity/checker-worktrees")
            .join(format!("{}-baseline", task.as_str()));
        create_delegation_worktree(repo, &path, task, &base)?;
        let baseline = CheckerTree {
            repo: repo.to_path_buf(),
            path,
        };
        let evidence = directory.join("baseline-checks");
        private_directory(&evidence)?;
        let mut number = 0;
        for check in required {
            let mut identities = vec![];
            let project = baseline.path.join(check.project_dir.trim_end_matches('/'));
            let cargo_targets = if check.adapter == TestAdapter::Cargo {
                let context = check_context(
                    repo,
                    &baseline.path,
                    &evidence,
                    deadline,
                    &options.cancelled,
                )?;
                let paths = checks::baseline_cargo_targets(&context, check)?;
                checks::freeze_cargo_targets(repo, &base, check, &paths, write_scope, &mut frozen)?;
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
                let context = check_context(
                    repo,
                    &baseline.path,
                    &evidence,
                    deadline,
                    &options.cancelled,
                )?;
                let discovery = checks::run_test(&context, &single, number);
                deadline.remaining(&options.cancelled)?;
                verify_checker_checkout(&baseline.path, &base)?;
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
    atomic_write(&directory.join("result.json"), &result.to_json())?;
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
    cfg.timeout = deadline.remaining(&options.cancelled)?;
    cfg.max_tool_calls = request.execution.max_tool_calls;
    let prompt = if matches!(request.mode, DelegationMode::Audit) {
        format!("Read-only audit. Repository {}. No worktree was created. Do not modify files or Git state. Only inspect and report.\n\n{}", repo.display(), request.goal)
    } else {
        let warning = if let DelegationMode::Unchecked {
            exception_reason, ..
        } = &request.mode
        {
            format!("WARNING: unchecked work is discouraged. Stop and use a checked mode unless supported testing/formal paths genuinely cannot apply. Exception supplied by the main agent: {exception_reason}\n")
        } else {
            String::new()
        };
        format!("{warning}Assigned worktree: {}\nWork and commit ONLY in this exact worktree. Do not create another worktree. Do not edit shared Git/controller metadata. Dedicated edit/write tools are restricted to this tree; native shell commands remain cooperative. The fixed main-owned request follows. Do not weaken baseline tests, configuration or formal artifacts. Commit all intended files. Your FINAL answer must be a JSON object {{\"candidate_commit\":\"<full HEAD SHA>\",\"summary\":\"what changed\"}}. The controller independently checks the committed candidate; never report a checker verdict.\n\n{}\n\n{}", cwd.display(), request.to_json(), request.goal)
    };
    result.phase = Some("worker".into());
    atomic_write(&directory.join("result.json"), &result.to_json())?;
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
    let worker = worker_outcome.map_err(|error| {
        result.tool_calls = error.tool_calls();
        match error {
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
        }
    })?;
    result.tool_calls = worker.tool_calls;
    result.summary = worker.final_text.clone();
    deadline.remaining(&options.cancelled)?;
    if !worker.settled {
        return Err(
            match bounded_redacted_stderr_tail(&directory.join("worker.stderr")) {
                Some(tail) => format!("worker did not settle (stderr: {tail})"),
                None => "worker did not settle".into(),
            },
        );
    }
    if matches!(request.mode, DelegationMode::Audit) {
        result.reason = "audit completed without a worker worktree or checking operation".into();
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
    let base = CommitOid::parse(
        result
            .base_commit
            .as_deref()
            .ok_or("missing base identity")?,
    )
    .map_err(|e| e.to_string())?;
    if head == base {
        return Err("worker did not commit a candidate".into());
    }
    clean_candidate(&cwd)?;
    if !git::is_ancestor(repo, &base, &head).map_err(ge)? {
        return Err("candidate is not descended from the assigned base".into());
    }
    git::update_ref_cas(repo, candidate_reference, &head, Some(&base)).map_err(ge)?;
    result.candidate_commit = Some(head.as_str().into());
    atomic_write(&directory.join("result.json"), &result.to_json())?;
    let changed = git::changed_paths(repo, &base, &head).map_err(ge)?;
    let (_, scope, forbidden) = request.mode.workspace().ok_or("missing write scope")?;
    let paths = |values: &[String]| {
        values
            .iter()
            .map(|p| RelPath::parse(p).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()
    };
    check_scope(&changed, &paths(scope)?, &paths(forbidden)?).map_err(|e| e.to_string())?;
    checks::validate_baseline(repo, &head, &frozen)?;
    if let DelegationMode::Tested { checks, .. } = &request.mode {
        checks::validate_added_runner_configs(repo, &base, &head, checks)?;
    } else if !formal_projects.is_empty() {
        checks::validate_added_configs(repo, &base, &head, &formal_projects, &authoritative)?;
    }
    if matches!(request.mode, DelegationMode::Unchecked { .. }) {
        result.reason =
            "unchecked candidate retained; no tests or formal obligations were run".into();
        return Ok(());
    }
    result.phase = Some("checking".into());
    let _ = atomic_write(&directory.join("result.json"), &result.to_json());
    let checker_path = repo.join(".verity/checker-worktrees").join(task.as_str());
    create_delegation_worktree(repo, &checker_path, task, &head)?;
    let checker = CheckerTree {
        repo: repo.to_path_buf(),
        path: checker_path,
    };
    verify_checker_checkout(&checker.path, &head)?;
    if let DelegationMode::Formal { contract, .. } = &request.mode {
        checks::validate_formal_artifacts(&checker.path, &contract.checks)?;
    }
    let record = |result: &mut DelegationResult, mut checked: CheckResult| -> Result<(), String> {
        let verified = with_cleanup_git(|| verify_checker_checkout(&checker.path, &head));
        if let Err(reason) = &verified {
            checked.outcome = CheckingOutcome::Failed;
            checked.reason.clone_from(reason);
        }
        let check_reason = checked.reason.clone();
        result.checks.push(checked);
        verified?;
        if let Err(err) = deadline.remaining(&options.cancelled) {
            if !result.checks.iter().any(|check| check.unavailable) {
                result.checked_commit = Some(head.as_str().into());
            }
            if err.contains("wall-clock timeout") && check_reason.contains("wall-clock timeout") {
                return Err(check_reason);
            }
            return Err(err);
        }
        Ok(())
    };
    match &request.mode {
        DelegationMode::Tested { checks, .. } => {
            for (index, check) in checks.iter().enumerate() {
                let context =
                    check_context(repo, &checker.path, directory, deadline, &options.cancelled)?;
                let mut checked = checks::run_test(&context, check, index);
                if let Some(required) = baseline_cases.get(&check.id) {
                    if let Some(missing) = required
                        .iter()
                        .find(|identity| !checked.case_ids.contains(identity))
                    {
                        checked.outcome = CheckingOutcome::Failed;
                        checked.reason =
                            format!("required baseline test case did not execute: {missing}");
                    }
                }
                record(result, checked)?;
            }
        }
        DelegationMode::Formal { contract, .. } => {
            result.phase = Some("formal".into());
            let _ = atomic_write(&directory.join("result.json"), &result.to_json());
            for (index, check) in contract.checks.iter().enumerate() {
                let context =
                    check_context(repo, &checker.path, directory, deadline, &options.cancelled)?;
                let checked = checks::run_formal_with_phase(&context, check, index, |phase| {
                    result.phase = Some(phase.to_string());
                    let _ = atomic_write(&directory.join("result.json"), &result.to_json());
                });
                record(result, checked)?;
            }
        }
        _ => unreachable!(),
    }
    if git::read_ref(&cwd, "HEAD").map_err(ge)?.as_ref() != Some(&head)
        || git::read_ref(repo, candidate_reference)
            .map_err(ge)?
            .as_ref()
            != Some(&head)
    {
        return Err("candidate identity changed during checking".into());
    }
    clean_candidate(&cwd)?;
    if !result.checks.iter().any(|check| check.unavailable) {
        result.checked_commit = Some(head.as_str().into());
    }
    deadline.remaining(&options.cancelled)?;
    if !result.checks.is_empty()
        && result
            .checks
            .iter()
            .all(|check| check.outcome == CheckingOutcome::Passed)
    {
        result.reason = "every required check passed on the exact candidate commit".into();
    } else {
        result.reason = result
            .checks
            .iter()
            .filter(|check| check.outcome != CheckingOutcome::Passed)
            .map(|check| format!("{}: {}", check.id, check.reason))
            .collect::<Vec<_>>()
            .join("; ");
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
    if let Some(existing) = store.latest_plan(task.as_str()).map_err(|e| e.to_string())? {
        if existing.plan_digest == expected_digest {
            return Ok(existing);
        }
        return store
            .register_plan(task.as_str(), Some(existing.revision), &plan_payload)
            .map_err(|e| e.to_string());
    }
    store
        .register_plan(task.as_str(), None, &plan_payload)
        .map_err(|e| e.to_string())
}

fn publish_terminal_receipt(
    repo: &Path,
    plan: &PlanVersion,
    request: &DelegationRequest,
    result: &DelegationResult,
) -> Result<(), String> {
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
    let derivation_payload = serde_json::json!({
        "schema_version": SCHEMA_VERSION,
        "mode": result.mode,
        "target_isolation": target_isolation,
        "cargo_incremental": if has_cargo_check { serde_json::json!(0) } else { serde_json::Value::Null },
        "base_commit": result.base_commit,
        "candidate_commit": result.candidate_commit,
        "checked_commit": result.checked_commit,
        "checks": check_versions,
    });
    let derivation_digest = store
        .put_derivation(&derivation_payload)
        .map_err(|e| e.to_string())?;

    let mut edges = vec![
        EdgeSpec {
            child: EdgeEndpoint::Primary,
            parent: plan.plan_digest,
            kind: EdgeKind::DerivesFrom,
        },
        EdgeSpec {
            child: EdgeEndpoint::Primary,
            parent: derivation_digest.as_spec_digest(),
            kind: EdgeKind::DerivesFrom,
        },
    ];

    for check in &result.checks {
        let check_dto = ConsumerCheckDto::from(check);
        let evidence_payload = serde_json::json!({
            "schema_version": SCHEMA_VERSION,
            "check": check_dto,
            "evidence_artifact_count": check.evidence.len(),
        });
        let ev_digest = store
            .put_object(ObjectKind::Evidence, &evidence_payload)
            .map_err(|e| e.to_string())?;
        edges.push(EdgeSpec {
            child: EdgeEndpoint::Primary,
            parent: ev_digest,
            kind: EdgeKind::Evidence,
        });
    }

    let counterexamples: Vec<&CounterexampleV1> = result
        .checks
        .iter()
        .flat_map(|check| check.counterexamples.iter())
        .collect();
    let mut diagnostic_entries = Vec::with_capacity(counterexamples.len());
    let mut diagnostic_refs = Vec::with_capacity(counterexamples.len());
    for (idx, ce) in counterexamples.into_iter().enumerate() {
        let slot = u32::try_from(idx + 1).map_err(|_| "diagnostic slot overflow".to_string())?;
        let ce_payload = serde_json::to_value(ce).map_err(|e| e.to_string())?;
        let ce_digest = store
            .put_object(ObjectKind::Counterexample, &ce_payload)
            .map_err(|e| e.to_string())?;
        edges.push(EdgeSpec {
            child: EdgeEndpoint::Primary,
            parent: ce_digest,
            kind: EdgeKind::Evidence,
        });
        diagnostic_refs.push(serde_json::json!({
            "ref": slot,
            "check_id": ce.check_id(),
        }));
        diagnostic_entries.push((slot, ce.check_id().to_string(), ce_payload));
    }

    let consumer_dto = result.to_consumer_dto(Some(0), Vec::new());
    let receipt_payload = serde_json::json!({
        "schema_version": SCHEMA_VERSION,
        "plan_id": plan.plan_id,
        "plan_revision": plan.revision,
        "ref_slot": 0u64,
        "consumer_receipt": consumer_dto,
        "build_derivation": {
            "target_isolation": target_isolation,
            "derivation_digest": derivation_digest.as_spec_digest().to_hex(),
        },
        "diagnostic_refs": diagnostic_refs,
    });

    let event_kind = match result.lifecycle {
        Lifecycle::Completed => EventKind::Published,
        Lifecycle::Cancelled => EventKind::Cancelled,
        Lifecycle::Failed | Lifecycle::TimedOut | Lifecycle::Running => EventKind::Failed,
    };
    let receipt_pub = store
        .publish(&PublishRequest {
            job_id: result.task_id.clone(),
            plan_id: plan.plan_id.clone(),
            expected_plan_revision: plan.revision,
            expected_plan_digest: Some(plan.plan_digest),
            slot: 0,
            primary_kind: ObjectKind::Receipt,
            primary_payload: receipt_payload,
            extra_objects: Vec::new(),
            parent_bindings: Vec::new(),
            edges,
            event_kind,
            event_detail: serde_json::json!({
                "role": "terminal_receipt",
                "lifecycle": result.lifecycle,
                "checking": result.checking,
                "target_isolation": target_isolation,
            }),
        })
        .map_err(|e| e.to_string())?;

    for (slot, check_id, ce_payload) in diagnostic_entries {
        store
            .publish(&PublishRequest {
                job_id: result.task_id.clone(),
                plan_id: plan.plan_id.clone(),
                expected_plan_revision: plan.revision,
                expected_plan_digest: Some(plan.plan_digest),
                slot,
                primary_kind: ObjectKind::Counterexample,
                primary_payload: ce_payload,
                extra_objects: Vec::new(),
                parent_bindings: vec![ParentBindingRequirement {
                    job_id: result.task_id.clone(),
                    slot: 0,
                    expected_digest: receipt_pub.primary_digest,
                }],
                edges: vec![EdgeSpec {
                    child: EdgeEndpoint::Primary,
                    parent: receipt_pub.primary_digest,
                    kind: EdgeKind::DerivesFrom,
                }],
                event_kind: EventKind::Published,
                event_detail: serde_json::json!({
                    "role": "repair_diagnostic",
                    "check_id": check_id,
                    "ref": slot,
                }),
            })
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}

#[cfg(test)]
fn resolve_consumer_receipt(
    store: &VerificationStore,
    job_id: &str,
    slot: u32,
) -> Result<Option<ConsumerReceiptDto>, String> {
    let Some((_, obj)) = store.resolve_slot(job_id, slot).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    if !matches!(obj.kind, ObjectKind::Receipt | ObjectKind::Tombstone) {
        return Err(format!("slot {slot} is not a receipt or tombstone"));
    }
    let raw = obj
        .payload
        .get("consumer_receipt")
        .ok_or_else(|| format!("slot {slot} missing consumer_receipt"))?;
    let mut dto: ConsumerReceiptDto =
        serde_json::from_value(raw.clone()).map_err(|e| e.to_string())?;
    dto.ref_slot = Some(u64::from(slot));
    Ok(Some(dto))
}

#[cfg(test)]
fn resolve_repair_diagnostic(
    store: &VerificationStore,
    job_id: &str,
    slot: u32,
) -> Result<Option<CounterexampleV1>, String> {
    let Some((_, obj)) = store.resolve_slot(job_id, slot).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    if obj.kind != ObjectKind::Counterexample {
        return Err(format!("slot {slot} is not a counterexample"));
    }
    let ce: CounterexampleV1 =
        serde_json::from_value(obj.payload).map_err(|e| e.to_string())?;
    Ok(Some(ce))
}

#[cfg(test)]
mod store_projection_tests {
    use super::*;
    use crate::git;

    #[test]
    fn publish_and_resolve_slots_project_consumer_receipt_and_repair_diagnostics() {
        let root = std::env::temp_dir().join(format!(
            "verity-run-store-proj-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        assert!(git::run_git(&root, &["init", "-b", "main"])
            .unwrap()
            .status
            .success());

        let request = DelegationRequest {
            repo_path: root.to_string_lossy().into_owned(),
            task_id: "slot-proj-task".into(),
            retry_of: None,
            goal: "verify slot projection".into(),
            execution: Execution {
                provider: "fixture".into(),
                model: "model".into(),
                thinking: None,
                timeout_secs: 15,
                max_tool_calls: 4,
            },
            mode: DelegationMode::Audit,
        };
        let task = TaskId::parse(&request.task_id).unwrap();
        let plan = register_delegation_plan(&root, &task, &request).unwrap();
        assert_eq!(plan.revision, 1);

        let ce = CounterexampleV1::CodeExample {
            check_id: "unit".into(),
            target: "lib".into(),
            case_id: Some("lib::fails".into()),
            summary: "case failed".into(),
            scope: ClaimScope::Code,
            replay: ReplayStatus::Untried,
            evidence_digest: "a".repeat(64),
        };
        let result = DelegationResult {
            schema_version: SCHEMA_VERSION,
            task_id: request.task_id.clone(),
            mode: "audit".into(),
            lifecycle: Lifecycle::Failed,
            checking: CheckingOutcome::Failed,
            reason: "unit failed".into(),
            provider: "fixture".into(),
            model: "model".into(),
            thinking: None,
            worktree_path: None,
            base_commit: None,
            candidate_commit: None,
            checked_commit: None,
            request_digest: request.digest(),
            checks: vec![CheckResult {
                id: "unit".into(),
                outcome: CheckingOutcome::Failed,
                reason: "failed".into(),
                unavailable: false,
                executed: 1,
                failed: 1,
                skipped: 0,
                case_ids: vec!["lib::fails".into()],
                version: Some("cargo 1.0.0".into()),
                evidence: vec![],
                scope: Some(ClaimScope::Code),
                assumptions: vec![],
                bounds: vec![],
                counterexamples: vec![ce.clone()],
            }],
            evidence: vec![],
            summary: "CANARY_PROSE_MUST_NOT_LEAK".into(),
            elapsed_ms: 5,
            tool_calls: 1,
            claim_limits: vec![],
            cleaned_up: false,
            failure_kind: Some(FailureKind::CheckerFailed),
            phase: None,
        };

        publish_terminal_receipt(&root, &plan, &request, &result).unwrap();

        let store = VerificationStore::open_for_repo(&root).unwrap();
        let dto = resolve_consumer_receipt(&store, "slot-proj-task", 0)
            .unwrap()
            .expect("slot 0 receipt");
        assert_eq!(dto.ref_slot, Some(0));
        assert_eq!(dto.lifecycle, Lifecycle::Failed);
        assert!(!dto.to_json().contains("CANARY_PROSE_MUST_NOT_LEAK"));

        let diag = resolve_repair_diagnostic(&store, "slot-proj-task", 1)
            .unwrap()
            .expect("slot 1 diagnostic");
        assert_eq!(diag, ce);
        assert!(resolve_repair_diagnostic(&store, "slot-proj-task", 99)
            .unwrap()
            .is_none());

        let _ = fs::remove_dir_all(&root);
    }
}
