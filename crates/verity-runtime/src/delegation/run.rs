use super::locks::{with_cleanup_git, CancellationMonitor, CheckerTree};
use super::storage::{
    atomic_write, private_directory, repository, reserve_task_directory, task_dir,
    TranscriptBuilder,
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
