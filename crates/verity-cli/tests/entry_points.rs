use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use verity_core::json::{escape_json_string, parse_json, JsonValue};
use verity_core::{CheckerVerdict, CommitOid, RelPath, TaskId, VerdictStatus, VerifierKind};
use verity_runtime::git::{
    commit_worktree_changes, create_worktree, read_ref, remove_worktree, run_git,
};
use verity_runtime::handoff::build_spec_handoff;
use verity_runtime::orchestrator::{handoff_path_for, handoff_to_json, PersistedHandoff};

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!("verity-cli-{label}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn verity(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_verity"))
        .args(args)
        .output()
        .unwrap()
}

fn git(repo: &Path, args: &[&str]) {
    let out = run_git(repo, args).unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_repo(repo: &Path, files: &[(&str, &str)]) -> CommitOid {
    fs::create_dir_all(repo).unwrap();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Test"]);
    git(repo, &["config", "user.email", "test@local"]);
    for (rel, content) in files {
        fs::write(repo.join(rel), content).unwrap();
    }
    commit_worktree_changes(repo, "base").unwrap()
}

fn expect_failure(out: Output, exit_code: i32, diagnostic: &str) {
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(exit_code), "{stderr}");
    assert!(stderr.contains(diagnostic), "{stderr}");
    assert!(out.stdout.is_empty());
}

fn stdout_json(out: Output) -> JsonValue {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    parse_json(std::str::from_utf8(&out.stdout).unwrap()).unwrap()
}

fn json_str<'a>(val: &'a JsonValue, key: &str) -> Option<&'a str> {
    val.get(key).and_then(JsonValue::as_str)
}

fn call(id: i32, name: &str, arguments: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{name}","arguments":{arguments}}}}}"#
    )
}

fn mcp_exchange(requests: &[String]) -> Vec<JsonValue> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_verity"))
        .arg("mcp")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut input = child.stdin.take().unwrap();
        for request in requests {
            writeln!(input, "{request}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|line| parse_json(line).unwrap())
        .collect()
}

fn tool_text(reply: &JsonValue, is_error: bool) -> &str {
    let result = reply.get("result").unwrap();
    assert_eq!(
        result.get("isError").and_then(JsonValue::as_bool),
        Some(is_error)
    );
    result.get("content").unwrap().as_array().unwrap()[0]
        .get("text")
        .and_then(JsonValue::as_str)
        .unwrap()
}

#[test]
fn cli_rejects_legacy_execution_and_exposes_shared_schema() {
    for legacy in ["spawn", "run-readonly"] {
        expect_failure(verity(&[legacy]), 1, "legacy execution command retired");
    }
    assert_eq!(
        stdout_json(verity(&["capabilities"])).get("schema_version"),
        Some(&JsonValue::Number(1.0))
    );
    assert!(stdout_json(verity(&["schema"]))
        .get("properties")
        .unwrap()
        .get("mode")
        .is_some());

    let mut pipe_child = Command::new(env!("CARGO_BIN_EXE_verity"))
        .arg("schema")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    drop(pipe_child.stdout.take());
    let pipe_out = pipe_child.wait_with_output().unwrap();
    let pipe_stderr = String::from_utf8_lossy(&pipe_out.stderr);
    assert!(pipe_out.status.success(), "{pipe_stderr}");
    assert!(!pipe_stderr.contains("panicked"), "{pipe_stderr}");
    expect_failure(verity(&["delegate", "{}"]), 1, "missing field");

    let temp = TempDir::new("delegate-size-cap");
    let huge_file = temp.0.join("huge.json");
    fs::write(&huge_file, vec![b' '; 4 * 1024 * 1024 + 1]).unwrap();
    expect_failure(
        verity(&["delegate", &format!("@{}", huge_file.display())]),
        1,
        "exceeds maximum size",
    );
    let mut stdin_child = Command::new(env!("CARGO_BIN_EXE_verity"))
        .args(["delegate", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = stdin_child.stdin.take().unwrap();
        let _ = stdin.write_all(&vec![b' '; 4 * 1024 * 1024 + 64]);
    }
    expect_failure(
        stdin_child.wait_with_output().unwrap(),
        1,
        "exceeds maximum size",
    );
}

#[test]
fn cli_log_on_clean_repo_does_not_create_verity_dir() {
    let temp = TempDir::new("clean-log");
    let log = verity(&["log", temp.0.to_str().unwrap()]);
    assert!(log.status.success());
    assert!(log.stdout.is_empty());
    assert!(!temp.0.join(".verity").exists());

    let missing = temp.0.join("does-not-exist");
    let file = temp.0.join("not-a-dir");
    fs::write(&file, "x").unwrap();
    for (path, diagnostic) in [(&missing, "does not exist"), (&file, "not a directory")] {
        expect_failure(verity(&["log", path.to_str().unwrap()]), 1, diagnostic);
    }
}

#[test]
fn cli_routes_review_approval_and_checkout_errors() {
    let temp = TempDir::new("approval");
    let repo = temp.0.join("repo");
    let base = init_repo(&repo, &[("math.rs", "pub fn zero() -> u8 { 0 }\n")]);

    let task = "fixture-review";
    let task_id = TaskId::parse(task).unwrap();
    let worktree = temp.0.join("candidate");
    create_worktree(&repo, &worktree, &task_id, &base).unwrap();
    let source = "pub fn one() -> u8 { 1 }\n";
    fs::write(worktree.join("math.rs"), source).unwrap();
    let candidate = commit_worktree_changes(&worktree, "candidate").unwrap();
    remove_worktree(&repo, &worktree).unwrap();
    let verifier = VerifierKind::RustKani;
    let handoff = build_spec_handoff(
        candidate.clone(),
        &[(RelPath::parse("math.rs").unwrap(), source.into())],
        verifier,
        CheckerVerdict {
            status: VerdictStatus::Pass,
            reason: "fixture controller verdict".into(),
            checks_passed: 1,
            probes_satisfied: 0,
        },
        None,
    );
    let digest = handoff.spec_digest.to_hex();
    let path = handoff_path_for(&repo, &task_id);
    let record = PersistedHandoff {
        task_id,
        base_commit: base.clone(),
        verifier,
        handoff,
    };
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, handoff_to_json(&record)).unwrap();
    let repo_arg = repo.to_str().unwrap();

    expect_failure(verity(&["review", repo_arg]), 2, "verity review");
    expect_failure(
        verity(&["review", repo_arg, "absent"]),
        1,
        "handoff not found",
    );
    let reviewed = stdout_json(verity(&["review", repo_arg, task]));
    assert_eq!(json_str(&reviewed, "spec_digest"), Some(digest.as_str()));
    assert_eq!(
        json_str(&reviewed, "candidate_commit"),
        Some(candidate.as_str())
    );

    let merge = |branch: &str, approved: &str| verity(&["merge", repo_arg, task, branch, approved]);
    let zero_digest = "0".repeat(64);
    for (branch, approved, diagnostic) in [
        ("main", "bad-digest", "invalid spec digest"),
        ("main", zero_digest.as_str(), "approved digest mismatch"),
        ("missing", digest.as_str(), "git ref not found"),
    ] {
        expect_failure(merge(branch, approved), 1, diagnostic);
    }

    git(&repo, &["branch", "other-checkout"]);
    let other = temp.0.join("other");
    git(
        &repo,
        &["worktree", "add", other.to_str().unwrap(), "other-checkout"],
    );
    expect_failure(merge("other-checkout", &digest), 1, "checked out elsewhere");
    git(&repo, &["checkout", "--detach", "HEAD"]);
    expect_failure(merge("other-checkout", &digest), 1, "checked out elsewhere");
    git(&repo, &["checkout", "main"]);
    assert_eq!(read_ref(&other, "HEAD").unwrap(), Some(base.clone()));
    remove_worktree(&repo, &other).unwrap();

    let dirty = "pub fn two() -> u8 { 2 }\n";
    fs::write(repo.join("math.rs"), dirty).unwrap();
    expect_failure(merge("main", &digest), 1, "contains tracked changes");
    assert_eq!(fs::read_to_string(repo.join("math.rs")).unwrap(), dirty);
    assert_eq!(read_ref(&repo, "HEAD").unwrap(), Some(base));
    git(&repo, &["restore", "math.rs"]);

    git(&repo, &["checkout", "--detach", "HEAD"]);
    expect_failure(merge("HEAD", &digest), 1, "detached");
    git(&repo, &["checkout", "main"]);

    let merged = stdout_json(merge("HEAD", &digest));
    let commit = read_ref(&repo, "HEAD").unwrap().unwrap();
    assert_eq!(json_str(&merged, "commit"), Some(commit.as_str()));
    assert_eq!(
        merged.get("already_merged").and_then(JsonValue::as_bool),
        Some(false)
    );
    assert_eq!(fs::read_to_string(repo.join("math.rs")).unwrap(), source);

    let reply = mcp_exchange(&[call(
        1,
        "verity_merge_approved",
        &format!(
            r#"{{"repo":{},"task_id":"{task}","ref_name":"main","approved_digest":"{digest}"}}"#,
            escape_json_string(repo_arg)
        ),
    )]);
    let retry = parse_json(tool_text(&reply[0], false)).unwrap();
    assert_eq!(
        retry.get("already_merged").and_then(JsonValue::as_bool),
        Some(true)
    );
    assert_eq!(json_str(&retry, "commit"), Some(commit.as_str()));
    let log = verity(&["log", repo_arg]);
    assert!(log.status.success());
    let lines = String::from_utf8(log.stdout).unwrap();
    assert_eq!(lines.lines().count(), 1);
    assert_eq!(
        json_str(&parse_json(lines.trim()).unwrap(), "kind"),
        Some("merged")
    );

    let corrupt_dir = repo.join(".git/verity-delegations/corrupt-entry");
    fs::create_dir_all(&corrupt_dir).unwrap();
    fs::write(corrupt_dir.join("result.json"), "{bad json").unwrap();
    let cli_results = verity(&["results", repo_arg]);
    assert!(cli_results.status.success());
    assert_eq!(
        parse_json(std::str::from_utf8(&cli_results.stdout).unwrap()).unwrap(),
        JsonValue::Array(vec![])
    );
    let cli_stderr = String::from_utf8_lossy(&cli_results.stderr);
    assert!(cli_stderr.contains("corrupt-entry"), "{cli_stderr}");
    let mcp_results = mcp_exchange(&[call(
        2,
        "verity_results",
        &format!(r#"{{"repo_path":{}}}"#, escape_json_string(repo_arg)),
    )]);
    let mcp_payload = parse_json(tool_text(&mcp_results[0], false)).unwrap();
    assert_eq!(
        mcp_payload
            .get("results")
            .and_then(JsonValue::as_array)
            .map(|a| a.len()),
        Some(0)
    );
    let unreadable = mcp_payload
        .get("unreadable")
        .and_then(JsonValue::as_array)
        .unwrap();
    assert_eq!(unreadable.len(), 1);
    assert_eq!(json_str(&unreadable[0], "task_id"), Some("corrupt-entry"));
}

#[test]
fn current_mcp_delegate_refuses_executable_and_checker_command_before_launch() {
    let temp = TempDir::new("mcp-delegate-reject");
    let base = init_repo(&temp.0, &[("index.mjs", "export {};\n")]);
    let repo = escape_json_string(temp.0.to_str().unwrap());
    let requests = [
        (1, r#","pi_bin":"unexpected-worker""#, ""),
        (2, "", r#","command":["unexpected-checker"]"#),
    ]
    .map(|(id, request_extra, check_extra)| {
        call(id, "verity_delegate", &format!(
            r#"{{"repo_path":{repo},"task_id":"refused-{id}","goal":"verify the committed fixture",
            "execution":{{"provider":"openai","model":"fixture","max_tool_calls":1,"timeout_secs":5}},
            "mode":{{"kind":"tested","base_ref":"HEAD","write_scope":["index.mjs"],"forbidden":[],
            "acceptance":"fixed Node check","checks":[{{"id":"check","language":"javascript","adapter":"node",
            "project_dir":".","targets":["index.mjs"]{check_extra}}}]}}{request_extra}}}"#
        ))
        .replace('\n', "")
    });
    let replies = mcp_exchange(&requests);
    assert_eq!(replies.len(), 2);
    for (id, field) in [(1.0, "pi_bin"), (2.0, "command")] {
        let reply = replies
            .iter()
            .find(|reply| reply.get("id") == Some(&JsonValue::Number(id)))
            .unwrap();
        let message = tool_text(reply, true);
        assert!(
            message.contains(&format!("unknown field `{field}`")),
            "{message}"
        );
    }
    assert!(!temp.0.join(".git/verity-delegations").exists());
    assert!(!temp.0.join(".verity/worktrees").exists());
    assert_eq!(read_ref(&temp.0, "HEAD").unwrap(), Some(base));
}

#[test]
fn mcp_stdio_routes_protocol_and_tool_errors_and_continues_after_invalid_input() {
    let temp = TempDir::new("mcp");
    let repo = escape_json_string(temp.0.to_str().unwrap());
    let requests = [
        r#"{"jsonrpc":"2.0","method":"initialize","id":"init"}"#.into(),
        r#"{"jsonrpc":"2.0","method":"notifications/cancelled"}"#.into(),
        "{".into(),
        r#"{"jsonrpc":"1.0","method":"ping","id":1}"#.into(),
        r#"{"jsonrpc":"2.0","method":"ping","id":null}"#.into(),
        r#"{"jsonrpc":"2.0","method":"ping","id":9007199254740993}"#.into(),
        r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"verity_delegate","arguments":{}},"id":null}"#.into(),
        r#"{"jsonrpc":"2.0","method":"other","id":2}"#.into(),
        call(3, "verity_run_readonly", "[]"),
        call(
            4,
            "verity_run_readonly",
            r#"{"goal":"summarize","pi_bin":"other-pi"}"#,
        ),
        call(5, "verity_spawn_write", r#"{"goal":"verify","pi_args":[]}"#),
        call(
            6,
            "verity_spawn_write",
            &format!(
                r#"{{"repo":{repo},"task_id":"fixture","write_scope":["src"],"verifier":"kani","goal":"verify","base_ref":null}}"#
            ),
        ),
        call(
            7,
            "verity_merge_approved",
            &format!(
                r#"{{"repo":{repo},"task_id":"absent","target_ref":"main","approved_digest":"{}"}}"#,
                "0".repeat(64)
            ),
        ),
        r#"{"jsonrpc":"2.0","method":"tools/list","id":8}"#.into(),
        r#"{"jsonrpc":"2.0","method":"ping","id":"check"}"#.into(),
    ];
    let replies = mcp_exchange(&requests);
    assert_eq!(replies.len(), requests.len() - 1);
    assert_eq!(json_str(&replies[0], "id"), Some("init"));
    let init_res = replies[0].get("result").unwrap();
    assert_eq!(
        json_str(init_res.get("serverInfo").unwrap(), "version"),
        Some(env!("CARGO_PKG_VERSION"))
    );
    assert!(init_res.get("capabilities").unwrap().get("tools").is_some());
    for (reply, expected) in replies[1..8]
        .iter()
        .zip([-32700, -32600, -32600, -32600, -32600, -32601, -32602])
    {
        assert_eq!(
            reply.get("error").unwrap().get("code"),
            Some(&JsonValue::Number(f64::from(expected)))
        );
    }
    assert_eq!(replies[5].get("id"), Some(&JsonValue::Null));
    for (reply, expected) in replies[8..12].iter().zip([
        "legacy execution tool retired",
        "legacy execution tool retired",
        "legacy execution tool retired",
        "handoff not found",
    ]) {
        let message = tool_text(reply, true);
        assert!(message.contains(expected), "{message}");
    }
    let tools = replies[12]
        .get("result")
        .unwrap()
        .get("tools")
        .unwrap()
        .as_array()
        .unwrap();
    let names: Vec<_> = tools
        .iter()
        .map(|tool| json_str(tool, "name").unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "verity_delegate",
            "verity_results",
            "verity_review",
            "verity_cleanup",
            "verity_cancel",
            "verity_capabilities",
            "verity_merge_approved"
        ]
    );
    assert_eq!(
        tools[6]
            .get("inputSchema")
            .unwrap()
            .get("additionalProperties"),
        Some(&JsonValue::Bool(false))
    );
    assert_eq!(json_str(&replies[13], "id"), Some("check"));
    assert!(replies[13].get("result").is_some());
}

#[cfg(unix)]
fn mcp_delegate_call(
    pi_script: &Path,
    id: i32,
    req: &str,
    cancel_after_ms: Option<u64>,
) -> JsonValue {
    let mut child = Command::new(env!("CARGO_BIN_EXE_verity"))
        .arg("mcp")
        .env("VERITY_PI_BIN", pi_script)
        .env("OPENAI_API_KEY", "test-key")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    writeln!(stdin, "{}", call(id, "verity_delegate", req)).unwrap();
    stdin.flush().unwrap();
    if let Some(delay_ms) = cancel_after_ms {
        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","method":"notifications/cancelled","params":{{"requestId":{id}}}}}"#
        )
        .unwrap();
        stdin.flush().unwrap();
    }
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success());
    parse_json(line.trim()).unwrap()
}

#[cfg(unix)]
#[test]
fn cli_and_mcp_delegate_return_error_status_with_full_receipt_on_non_completed_lifecycles() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new("delegate-exit-contract");
    let repo = temp.0.join("repo");
    init_repo(&repo, &[("README.md", "fixture\n")]);

    let pi_script = temp.0.join("fake-pi.sh");
    fs::write(
        &pi_script,
        r#"#!/bin/sh
read -r m
printf '%s\n' '{"type":"response","id":"verity-model","success":true}'
read -r s
printf '%s\n' '{"type":"response","id":"verity-state","success":true,"data":{"model":{"provider":"openai","id":"gpt-5"}}}'
read -r p
case "$p" in
  *MODE_PASS*)
    printf '%s\n' 'CANARY_WORKER_STDERR_7d6e5f' >&2
    printf '%s\n' '{"type":"agent_settled","summary":"audit ok"}'
    ;;
  *MODE_FAIL*)
    printf '%s\n' 'CANARY_WORKER_STDERR_7d6e5f' >&2
    printf '%s\n' '{"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"simulated worker failure"}}'
    printf '%s\n' '{"type":"agent_end","willRetry":false}'
    printf '%s\n' '{"type":"agent_settled"}'
    ;;
  *MODE_TIMEOUT*)
    sleep 5
    ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&pi_script, fs::Permissions::from_mode(0o755)).unwrap();

    let repo_json = escape_json_string(repo.to_str().unwrap());
    let make_req = |task_id: &str, goal: &str, timeout_secs: u64| {
        format!(
            r#"{{"repo_path":{repo_json},"task_id":"{task_id}","goal":"{goal}","execution":{{"provider":"openai","model":"gpt-5","max_tool_calls":2,"timeout_secs":{timeout_secs}}},"mode":{{"kind":"audit"}}}}"#
        )
    };

    for (label, goal, timeout_secs, expected_lifecycle, expect_ok) in [
        ("pass", "MODE_PASS", 5, "completed", true),
        ("fail", "MODE_FAIL", 5, "failed", false),
        ("timeout", "MODE_TIMEOUT", 1, "timed_out", false),
    ] {
        let cli_req = make_req(&format!("cli-{label}"), goal, timeout_secs);
        let out = Command::new(env!("CARGO_BIN_EXE_verity"))
            .args(["delegate", &cli_req])
            .env("VERITY_PI_BIN", &pi_script)
            .env("OPENAI_API_KEY", "test-key")
            .output()
            .unwrap();
        assert_eq!(
            out.status.success(),
            expect_ok,
            "cli {label}: {:?}",
            out.status
        );
        let receipt = parse_json(std::str::from_utf8(&out.stdout).unwrap()).unwrap();
        assert_eq!(
            json_str(&receipt, "task_id"),
            Some(format!("cli-{label}").as_str())
        );
        assert_eq!(json_str(&receipt, "lifecycle"), Some(expected_lifecycle));

        let mcp_req = make_req(&format!("mcp-{label}"), goal, timeout_secs);
        let reply = mcp_delegate_call(&pi_script, 1, &mcp_req, None);
        let mcp_raw = tool_text(&reply, !expect_ok);
        let mcp_receipt = parse_json(mcp_raw).unwrap();
        assert_eq!(
            json_str(&mcp_receipt, "task_id"),
            Some(format!("mcp-{label}").as_str())
        );
        assert_eq!(
            json_str(&mcp_receipt, "lifecycle"),
            Some(expected_lifecycle)
        );
        assert!(json_str(&mcp_receipt, "plan_digest").is_some());
        assert!(mcp_receipt.get("request_digest").is_none());
        assert!(mcp_receipt.get("summary").is_none());
        assert!(mcp_receipt.get("reason").is_none());
        assert!(!mcp_raw.contains("audit ok"));
        assert!(!mcp_raw.contains("simulated worker failure"));
        assert!(!mcp_raw.contains("CANARY_WORKER_STDERR_7d6e5f"));
    }

    let cancel_req = make_req("mcp-cancel", "MODE_TIMEOUT", 10);
    let cancel_reply = mcp_delegate_call(&pi_script, 42, &cancel_req, Some(200));
    let cancel_receipt = parse_json(tool_text(&cancel_reply, true)).unwrap();
    assert_eq!(json_str(&cancel_receipt, "lifecycle"), Some("cancelled"));
}

#[test]
fn mcp_results_review_and_cleanup_strip_worker_prose_and_stderr_canaries() {
    use verity_core::delegation::{
        CheckResult, CheckingOutcome, ClaimScope, CounterexampleV1, DelegationResult, FailureKind,
        Lifecycle, ReplayStatus, SCHEMA_VERSION,
    };

    let temp = TempDir::new("mcp-canary-filter");
    let repo = temp.0.join("repo");
    let base = init_repo(&repo, &[("lib.rs", "pub fn x() -> u8 { 1 }
")]);

    let summary_canary = "CANARY_WORKER_SUMMARY_9f8a7b";
    let reason_canary = "CANARY_DELEGATION_REASON_6c5d4e";
    let check_reason_canary = "CANARY_CHECK_REASON_3a2b1c";
    let worker_stderr_canary = "CANARY_WORKER_STDERR_4b5c6d";
    let checker_stderr_canary = "CANARY_CHECKER_STDERR_8e9f0a";

    let persisted = DelegationResult {
        schema_version: SCHEMA_VERSION,
        task_id: "canary-task".into(),
        mode: "tested".into(),
        lifecycle: Lifecycle::Failed,
        checking: CheckingOutcome::Failed,
        reason: reason_canary.into(),
        provider: "openai".into(),
        model: "gpt-5".into(),
        thinking: Some("medium".into()),
        worktree_path: Some("/tmp/wt".into()),
        base_commit: Some(base.as_str().into()),
        candidate_commit: Some(base.as_str().into()),
        checked_commit: Some(base.as_str().into()),
        request_digest: "a".repeat(64),
        checks: vec![CheckResult {
            id: "unit-check".into(),
            outcome: CheckingOutcome::Failed,
            reason: format!("{check_reason_canary}: {checker_stderr_canary}"),
            unavailable: false,
            executed: 3,
            failed: 1,
            skipped: 0,
            case_ids: vec!["case_alpha".into()],
            version: Some("1.0.0".into()),
            evidence: vec![format!("checker-stderr-{checker_stderr_canary}.log")],
            scope: None,
            assumptions: vec![],
            bounds: vec![],
            counterexamples: vec![CounterexampleV1::CodeExample {
                check_id: "unit-check".into(),
                target: "lib.rs".into(),
                case_id: Some("case_alpha".into()),
                summary: "assertion failed".into(),
                scope: ClaimScope::Code,
                replay: ReplayStatus::Confirmed,
                evidence_digest: "c".repeat(64),
            }],
        }],
        evidence: vec![format!("worker-stderr-{worker_stderr_canary}.log")],
        summary: summary_canary.into(),
        elapsed_ms: 420,
        tool_calls: 2,
        claim_limits: vec!["passing tests do not prove full spec coverage".into()],
        cleaned_up: true,
        failure_kind: Some(FailureKind::CheckerFailed),
        phase: Some("checking".into()),
    };

    let task_dir = repo.join(".git/verity-delegations/canary-task");
    fs::create_dir_all(&task_dir).unwrap();
    fs::write(task_dir.join("result.json"), persisted.to_json()).unwrap();
    fs::write(task_dir.join("worker.stderr"), worker_stderr_canary).unwrap();
    fs::write(task_dir.join("checker.stderr"), checker_stderr_canary).unwrap();

    let repo_json = escape_json_string(repo.to_str().unwrap());
    let candidate_json = escape_json_string(base.as_str());
    let replies = mcp_exchange(&[
        call(1, "verity_results", &format!(r#"{{"repo_path":{repo_json}}}"#)),
        call(
            2,
            "verity_review",
            &format!(r#"{{"repo_path":{repo_json},"task_id":"canary-task"}}"#),
        ),
        call(
            3,
            "verity_cleanup",
            &format!(
                r#"{{"repo_path":{repo_json},"task_id":"canary-task","expected_candidate":{candidate_json}}}"#
            ),
        ),
    ]);
    assert_eq!(replies.len(), 3);

    for reply in &replies {
        let raw_text = tool_text(reply, false);
        for canary in [
            summary_canary,
            reason_canary,
            check_reason_canary,
            worker_stderr_canary,
            checker_stderr_canary,
        ] {
            assert!(
                !raw_text.contains(canary),
                "MCP response leaked canary {canary}: {raw_text}"
            );
        }
    }

    let results_arr = parse_json(tool_text(&replies[0], false)).unwrap();
    let results_item = &results_arr.as_array().unwrap()[0];
    let review_item = parse_json(tool_text(&replies[1], false)).unwrap();
    let cleanup_item = parse_json(tool_text(&replies[2], false)).unwrap();

    for item in [results_item, &review_item, &cleanup_item] {
        assert_eq!(json_str(item, "task_id"), Some("canary-task"));
        assert_eq!(json_str(item, "plan_digest"), Some("a".repeat(64).as_str()));
        assert_eq!(json_str(item, "lifecycle"), Some("failed"));
        assert_eq!(json_str(item, "checking"), Some("failed"));
        assert!(item.get("summary").is_none());
        assert!(item.get("reason").is_none());
        assert!(item.get("request_digest").is_none());
        assert!(item.get("evidence").is_none());
        assert!(item.get("worktree_path").is_none());
        let checks = item.get("checks").and_then(JsonValue::as_array).unwrap();
        assert_eq!(checks.len(), 1);
        assert_eq!(json_str(&checks[0], "id"), Some("unit-check"));
        assert_eq!(json_str(&checks[0], "outcome"), Some("failed"));
        assert!(checks[0].get("reason").is_none());
        let counterexamples = item
            .get("counterexamples")
            .and_then(JsonValue::as_array)
            .unwrap();
        assert_eq!(counterexamples.len(), 1);
        assert_eq!(json_str(&counterexamples[0], "kind"), Some("code_example"));
        assert_eq!(json_str(&counterexamples[0], "check_id"), Some("unit-check"));
    }
}
