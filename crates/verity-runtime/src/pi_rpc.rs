use crate::process::{cleanup_deadline, join_until, Deadline, ProcessTree};
use std::cell::Cell;
use std::fmt;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};
use verity_core::json::{parse_json, JsonValue};
use verity_core::pi_wire::{
    check_record_depth, protocol_error, verify_selected_state, PiWireError, PromptTurn,
    MAX_RPC_BYTES,
};

pub fn resolve_pi_program(program: &str) -> String {
    #[cfg(windows)]
    {
        if program == "pi" {
            if let Some(paths) = std::env::var_os("PATH") {
                for dir in std::env::split_paths(&paths) {
                    let exe = dir.join("pi.exe");
                    if exe.is_file() {
                        return exe.to_string_lossy().to_string();
                    }
                    let cmd = dir.join("pi.cmd");
                    if cmd.is_file() {
                        return cmd.to_string_lossy().to_string();
                    }
                }
            }
            if let Some(appdata) = std::env::var_os("APPDATA") {
                let npm_cmd = PathBuf::from(appdata).join("npm").join("pi.cmd");
                if npm_cmd.is_file() {
                    return npm_cmd.to_string_lossy().to_string();
                }
            }
            return "pi.cmd".to_string();
        }
    }
    program.to_string()
}

#[derive(Debug, Clone)]
pub struct PiRpcConfig {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub timeout: Duration,
    pub inactivity_timeout: Duration,
    pub max_tool_calls: usize,
}

impl PiRpcConfig {
    pub fn default_pi(cwd: PathBuf) -> Self {
        Self {
            program: resolve_pi_program("pi"),
            args: Vec::new(),
            cwd,
            timeout: Duration::from_secs(1800),
            inactivity_timeout: Duration::from_secs(120),
            max_tool_calls: 64,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PiRpcError {
    SpawnFailed(String),
    Io(String),
    Timeout { tool_calls: usize },
    InactivityTimeout { tool_calls: usize },
    ToolCallBudgetExceeded { used: usize, limit: usize },
    Protocol { message: String, tool_calls: usize },
}

impl PiRpcError {
    pub fn protocol(message: impl Into<String>) -> Self {
        Self::Protocol {
            message: message.into(),
            tool_calls: 0,
        }
    }

    pub fn tool_calls(&self) -> usize {
        match self {
            Self::ToolCallBudgetExceeded { used, .. } => *used,
            Self::Timeout { tool_calls }
            | Self::InactivityTimeout { tool_calls }
            | Self::Protocol { tool_calls, .. } => *tool_calls,
            Self::SpawnFailed(_) | Self::Io(_) => 0,
        }
    }

    pub fn with_tool_calls(self, count: usize) -> Self {
        match self {
            Self::Timeout { .. } => Self::Timeout { tool_calls: count },
            Self::InactivityTimeout { .. } => Self::InactivityTimeout { tool_calls: count },
            Self::Protocol { message, .. } => Self::Protocol {
                message,
                tool_calls: count,
            },
            other => other,
        }
    }
}

impl From<PiWireError> for PiRpcError {
    fn from(err: PiWireError) -> Self {
        match err {
            PiWireError::ToolCallBudgetExceeded { used, limit } => {
                PiRpcError::ToolCallBudgetExceeded { used, limit }
            }
            PiWireError::Protocol(message) => PiRpcError::Protocol {
                message,
                tool_calls: 0,
            },
        }
    }
}

impl fmt::Display for PiRpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PiRpcError::SpawnFailed(m) => write!(f, "failed to spawn pi rpc: {}", m),
            PiRpcError::Io(m) => write!(f, "pi rpc io error: {}", m),
            PiRpcError::Timeout { .. } => write!(f, "pi rpc worker exceeded wall-clock timeout"),
            PiRpcError::InactivityTimeout { .. } => {
                write!(f, "pi rpc worker exceeded inactivity timeout")
            }
            PiRpcError::ToolCallBudgetExceeded { used, limit } => {
                write!(f, "tool call budget exceeded ({}/{})", used, limit)
            }
            PiRpcError::Protocol { message, .. } => write!(f, "pi rpc protocol error: {}", message),
        }
    }
}

impl std::error::Error for PiRpcError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PiPromptResult {
    pub final_text: String,
    pub tool_calls: usize,
    pub settled: bool,
}

struct Watchdog {
    hard: Deadline,
    inactivity_limit: Duration,
    last_activity: Cell<Instant>,
}

impl Watchdog {
    fn new(started: Instant, hard_timeout: Duration, inactivity_limit: Duration) -> Self {
        Self {
            hard: Deadline::new(started, hard_timeout),
            inactivity_limit,
            last_activity: Cell::new(started),
        }
    }

    fn touch(&self) {
        self.last_activity.set(Instant::now());
    }

    fn remaining(&self, cancelled: &AtomicBool) -> Result<Duration, PiRpcError> {
        if cancelled.load(Ordering::Relaxed) {
            return Err(PiRpcError::protocol("cancelled"));
        }
        let hard_remaining = self
            .hard
            .remaining(cancelled)
            .map_err(|_| PiRpcError::Timeout { tool_calls: 0 })?;
        if self.inactivity_limit.is_zero() {
            return Ok(hard_remaining);
        }
        let inactivity_remaining = self
            .inactivity_limit
            .checked_sub(self.last_activity.get().elapsed())
            .filter(|remaining| !remaining.is_zero())
            .ok_or(PiRpcError::InactivityTimeout { tool_calls: 0 })?;
        Ok(hard_remaining.min(inactivity_remaining))
    }
}

fn recv_with_watchdog<T>(
    receiver: &mpsc::Receiver<T>,
    watchdog: &Watchdog,
    cancelled: &AtomicBool,
    disconnected: PiRpcError,
) -> Result<T, PiRpcError> {
    loop {
        let remaining = watchdog.remaining(cancelled)?;
        match receiver.recv_timeout(remaining.min(Duration::from_millis(100))) {
            Ok(value) => return Ok(value),
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return Err(disconnected),
        }
    }
}

pub fn run_selected_pi_prompt(
    cfg: &PiRpcConfig,
    execution: &verity_core::delegation::Execution,
    environment: &[(String, String)],
    prompt_text: &str,
    cancelled: &AtomicBool,
    evidence: &std::path::Path,
) -> Result<PiPromptResult, PiRpcError> {
    run_selected_pi_prompt_with_listener(
        cfg,
        execution,
        environment,
        prompt_text,
        cancelled,
        evidence,
        |_| {},
    )
}

pub fn run_selected_pi_prompt_with_listener<F>(
    cfg: &PiRpcConfig,
    execution: &verity_core::delegation::Execution,
    environment: &[(String, String)],
    prompt_text: &str,
    cancelled: &AtomicBool,
    evidence: &std::path::Path,
    mut on_line: F,
) -> Result<PiPromptResult, PiRpcError>
where
    F: FnMut(&str),
{
    let watchdog = Watchdog::new(Instant::now(), cfg.timeout, cfg.inactivity_timeout);
    watchdog.remaining(cancelled)?;
    let mut cmd = Command::new(resolve_pi_program(&cfg.program));
    cmd.args(&cfg.args).current_dir(&cfg.cwd);
    crate::process::clean_environment(&mut cmd);
    cmd.envs(environment.iter().map(|(k, v)| (k, v)));
    let stderr_path = evidence.with_extension("stderr");
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&stderr_path).map_err(|e| PiRpcError::Io(e.to_string()))?);
    let mut tree =
        ProcessTree::spawn(&mut cmd).map_err(|e| PiRpcError::SpawnFailed(e.to_string()))?;
    let mut writer = None;
    let mut reader_thread = None;
    let result: Result<PiPromptResult, PiRpcError> = (|| {
        let child = tree.child();
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| PiRpcError::Io("missing stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PiRpcError::Io("missing stdout".into()))?;
        let (sender, receiver) = mpsc::sync_channel(8);
        reader_thread = Some(
            std::thread::Builder::new()
                .spawn(move || {
                    let mut reader = BufReader::new(stdout);
                    loop {
                        let mut line = String::new();
                        let value = match reader
                            .by_ref()
                            .take((MAX_RPC_BYTES + 1) as u64)
                            .read_line(&mut line)
                        {
                            Ok(0) => return,
                            Ok(n) if n > MAX_RPC_BYTES || !line.ends_with('\n') => {
                                Err("oversized or unterminated RPC event".to_string())
                            }
                            Ok(_) => Ok(line),
                            Err(e) => Err(e.to_string()),
                        };
                        let stop = value.is_err();
                        if sender.send(value).is_err() || stop {
                            return;
                        }
                    }
                })
                .map_err(|e| PiRpcError::Io(e.to_string()))?,
        );
        let (requests, writes) = mpsc::sync_channel::<String>(1);
        let (written, completions) = mpsc::channel();
        writer = Some(
            std::thread::Builder::new()
                .spawn(move || {
                    while let Ok(payload) = writes.recv() {
                        let result = stdin
                            .write_all(payload.as_bytes())
                            .and_then(|_| stdin.write_all(b"\n"))
                            .and_then(|_| stdin.flush())
                            .map_err(|e| e.to_string());
                        let _ = written.send(result.clone());
                        result?;
                    }
                    Ok::<(), String>(())
                })
                .map_err(|e| PiRpcError::Io(e.to_string()))?,
        );
        let mut transcript = std::fs::File::create(evidence.with_extension("jsonl"))
            .map_err(|e| PiRpcError::Io(e.to_string()))?;
        let mut bytes = 0usize;
        let mut receive = || -> Result<JsonValue, PiRpcError> {
            loop {
                let line = recv_with_watchdog(
                    &receiver,
                    &watchdog,
                    cancelled,
                    PiRpcError::protocol("worker closed stdout before settling"),
                )?
                .map_err(PiRpcError::Io)?;
                watchdog.touch();
                if line.trim().is_empty() {
                    continue;
                }
                bytes = bytes.saturating_add(line.len());
                if bytes > 64 * 1024 * 1024 {
                    return Err(PiRpcError::protocol("RPC transcript limit exceeded"));
                }
                transcript
                    .write_all(line.as_bytes())
                    .and_then(|_| transcript.flush())
                    .map_err(|e| PiRpcError::Io(e.to_string()))?;
                check_record_depth(&line)?;
                on_line(&line);
                return parse_json(&line).map_err(|e| PiRpcError::protocol(e.to_string()));
            }
        };
        let send = |value: serde_json::Value| -> Result<(), PiRpcError> {
            let payload =
                serde_json::to_string(&value).map_err(|e| PiRpcError::protocol(e.to_string()))?;
            if payload.len() > MAX_RPC_BYTES {
                return Err(PiRpcError::protocol("RPC request limit exceeded"));
            }
            requests
                .send(payload)
                .map_err(|e| PiRpcError::Io(e.to_string()))?;
            recv_with_watchdog(
                &completions,
                &watchdog,
                cancelled,
                PiRpcError::Io("RPC stdin writer stopped".into()),
            )?
            .map_err(PiRpcError::Io)
        };
        let mut request = |value: serde_json::Value| -> Result<JsonValue, PiRpcError> {
            let id = value["id"].as_str().unwrap_or_default().to_string();
            send(value)?;
            loop {
                let event = receive()?;
                if event.get("type").and_then(JsonValue::as_str) == Some("error") {
                    return Err(protocol_error(&event, "error", "selection failed").into());
                }
                if event.get("type").and_then(JsonValue::as_str) == Some("response")
                    && event.get("id").and_then(JsonValue::as_str) == Some(&id)
                {
                    if event.get("success").and_then(JsonValue::as_bool) != Some(true) {
                        return Err(protocol_error(&event, "error", "selection rejected").into());
                    }
                    return Ok(event);
                }
            }
        };
        request(
            serde_json::json!({"id":"verity-model", "type":"set_model", "provider":execution.provider, "modelId":execution.model}),
        )?;
        if let Some(thinking) = &execution.thinking {
            request(
                serde_json::json!({"id":"verity-thinking", "type":"set_thinking_level", "level":thinking}),
            )?;
        }
        let state = request(serde_json::json!({"id":"verity-state", "type":"get_state"}))?;
        verify_selected_state(
            &state,
            &execution.provider,
            &execution.model,
            execution.thinking.as_deref(),
        )?;
        drop(request);
        send(serde_json::json!({"id":"verity-task", "type":"prompt", "message":prompt_text}))?;
        let mut turn = PromptTurn::default();
        loop {
            let event = match receive() {
                Ok(event) => event,
                Err(err) => return Err(err.with_tool_calls(turn.tool_calls())),
            };
            match turn.accept(&event, "verity-task", cfg.max_tool_calls) {
                Ok(true) => {
                    let observed = turn.tool_calls();
                    let out = turn
                        .finish()
                        .map_err(|err| PiRpcError::from(err).with_tool_calls(observed))?;
                    return Ok(PiPromptResult {
                        final_text: out.final_text,
                        tool_calls: out.tool_calls,
                        settled: out.settled,
                    });
                }
                Ok(false) => {}
                Err(err) => return Err(PiRpcError::from(err).with_tool_calls(turn.tool_calls())),
            }
        }
    })();
    let until = cleanup_deadline();
    let stopped = tree.stop(until).map_err(|e| PiRpcError::Io(e.to_string()));
    let write_result = writer
        .map(|thread| {
            join_until(thread, until)
                .map_err(|e| e.to_string())
                .and_then(|result| result)
        })
        .unwrap_or(Ok(()));
    if let Err(error) = &write_result {
        let _ = std::fs::write(evidence.with_extension("stdin-error"), error);
    }
    let read_result = reader_thread
        .map(|thread| join_until(thread, until))
        .transpose()
        .map(|_| ())
        .map_err(|e| PiRpcError::Io(e.to_string()));
    if cancelled.load(Ordering::Relaxed) {
        let observed = match &result {
            Ok(out) => out.tool_calls,
            Err(err) => err.tool_calls(),
        };
        Err(PiRpcError::Protocol {
            message: "cancelled".into(),
            tool_calls: observed,
        })
    } else {
        let exit_status = stopped.as_ref().ok().copied();
        let output =
            result.map_err(|err| enrich_transport_error(err, exit_status, &stderr_path))?;
        stopped?;
        write_result.map_err(|err| {
            enrich_transport_error(PiRpcError::Io(err), exit_status, &stderr_path)
        })?;
        read_result.map_err(|err| enrich_transport_error(err, exit_status, &stderr_path))?;
        Ok(output)
    }
}

const MAX_STDERR_TAIL_BYTES: usize = 1024;
const RAW_STDERR_READ_BYTES: u64 = 4096;

fn strip_ansi_and_control(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            i += 1;
            if i < bytes.len() && bytes[i] == b'[' {
                i += 1;
                while i < bytes.len() && !(0x40..=0x7e).contains(&bytes[i]) {
                    i += 1;
                }
                if i < bytes.len() {
                    i += 1;
                }
            } else if i < bytes.len() && bytes[i] == b']' {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == 0x07 {
                        i += 1;
                        break;
                    }
                    if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                        i += 2;
                        break;
                    }
                    i += 1;
                }
            }
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        i += ch.len_utf8();
        if matches!(ch, '\n' | '\r' | '\t') {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    out
}

fn looks_like_secret_token(token: &str) -> bool {
    let trimmed = token.trim_matches(|c: char| {
        matches!(
            c,
            '"' | '\'' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}'
        )
    });
    const PREFIXES: &[&str] = &[
        "sk-", "ghp_", "gho_", "ghu_", "ghs_", "AIza", "xoxb-", "xoxp-", "xoxa-", "xoxr-", "xoxs-",
        "AKIA",
    ];
    trimmed.len() >= 12 && PREFIXES.iter().any(|prefix| trimmed.starts_with(prefix))
}

fn redact_token(token: &str, prev_is_auth_scheme: bool) -> String {
    if prev_is_auth_scheme {
        return "[REDACTED]".into();
    }
    if let Some(pos) = token.find(['=', ':']) {
        let (key, rest) = token.split_at(pos);
        let sep = &rest[..1];
        let val = &rest[1..];
        let upper = key.to_ascii_uppercase();
        const SECRET_KEYS: &[&str] = &[
            "API_KEY",
            "SECRET",
            "TOKEN",
            "PASSWORD",
            "PASSWD",
            "PRIVATE_KEY",
            "AUTHORIZATION",
            "VERITY_DESKTOP_KEY",
        ];
        if !val.is_empty() && SECRET_KEYS.iter().any(|needle| upper.contains(needle)) {
            return format!("{key}{sep}[REDACTED]");
        }
        if looks_like_secret_token(val) {
            return format!("{key}{sep}[REDACTED]");
        }
    }
    if looks_like_secret_token(token) {
        return "[REDACTED]".into();
    }
    token.into()
}

pub(crate) fn bounded_redacted_stderr_tail(path: &std::path::Path) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len == 0 {
        return None;
    }
    if len > RAW_STDERR_READ_BYTES {
        file.seek(SeekFrom::End(-(RAW_STDERR_READ_BYTES as i64)))
            .ok()?;
    }
    let mut raw = Vec::new();
    file.take(RAW_STDERR_READ_BYTES)
        .read_to_end(&mut raw)
        .ok()?;
    let cleaned = strip_ansi_and_control(&String::from_utf8_lossy(&raw));
    let mut prev_is_auth = false;
    let mut tokens = Vec::new();
    for token in cleaned.split_whitespace() {
        tokens.push(redact_token(token, prev_is_auth));
        prev_is_auth = token.eq_ignore_ascii_case("bearer") || token.eq_ignore_ascii_case("basic");
    }
    let joined = tokens.join(" ");
    if joined.is_empty() {
        return None;
    }
    if joined.len() <= MAX_STDERR_TAIL_BYTES {
        return Some(joined);
    }
    let mut start = joined.len() - (MAX_STDERR_TAIL_BYTES - 3);
    while start < joined.len() && !joined.is_char_boundary(start) {
        start += 1;
    }
    Some(format!("...{}", &joined[start..]))
}

fn format_exit_status(status: std::process::ExitStatus) -> String {
    if let Some(code) = status.code() {
        return format!("exit status {code}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return format!("terminated by signal {signal}");
        }
    }
    format!("exit status {status}")
}

fn enrich_transport_error(
    err: PiRpcError,
    exit_status: Option<std::process::ExitStatus>,
    stderr_path: &std::path::Path,
) -> PiRpcError {
    let should_enrich = match &err {
        PiRpcError::Io(_) => true,
        PiRpcError::Protocol { message, .. } => message == "worker closed stdout before settling",
        _ => false,
    };
    if !should_enrich {
        return err;
    }
    let mut details = Vec::new();
    if let Some(status) = exit_status {
        details.push(format_exit_status(status));
    }
    if let Some(tail) = bounded_redacted_stderr_tail(stderr_path) {
        details.push(format!("stderr: {tail}"));
    }
    if details.is_empty() {
        return err;
    }
    let suffix = format!(" ({})", details.join("; "));
    match err {
        PiRpcError::Io(mut msg) => {
            msg.push_str(&suffix);
            PiRpcError::Io(msg)
        }
        PiRpcError::Protocol {
            mut message,
            tool_calls,
        } => {
            message.push_str(&suffix);
            PiRpcError::Protocol {
                message,
                tool_calls,
            }
        }
        other => other,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use verity_core::delegation::Execution;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("verity-pirpc-{label}-{}-{seq}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn run_shell_case(
        label: &str,
        body: &str,
        prompt: &str,
        timeout: Duration,
        inactivity_timeout: Duration,
        inspect_dir: impl FnOnce(&std::path::Path),
    ) -> Result<PiPromptResult, PiRpcError> {
        let dir = TempDir::new(label);
        let script = format!(
            r#"read -r m
printf '%s\n' '{{"type":"response","id":"verity-model","success":true}}'
read -r s
printf '%s\n' '{{"type":"response","id":"verity-state","success":true,"data":{{"model":{{"provider":"openai","id":"gpt-5"}}}}}}'
{body}"#
        );
        let cfg = PiRpcConfig {
            program: "/bin/sh".into(),
            args: vec!["-c".into(), script],
            cwd: std::env::current_dir().unwrap(),
            timeout,
            inactivity_timeout,
            max_tool_calls: 2,
        };
        let execution = Execution {
            provider: "openai".into(),
            model: "gpt-5".into(),
            thinking: None,
            timeout_secs: 5,
            max_tool_calls: 2,
        };
        let cancelled = AtomicBool::new(false);
        let res = run_selected_pi_prompt(
            &cfg,
            &execution,
            &[],
            prompt,
            &cancelled,
            &dir.0.join("worker"),
        );
        inspect_dir(&dir.0);
        res
    }

    fn shell_prompt(body: &str) -> Result<PiPromptResult, PiRpcError> {
        run_shell_case(
            "proto",
            body,
            "test message",
            Duration::from_secs(2),
            Duration::from_secs(120),
            |_| {},
        )
    }

    #[test]
    fn shell_protocol_outcomes() {
        enum Expected {
            Text(&'static str),
            ExactProtocol(&'static str),
            AnyProtocol,
        }
        let cases = [
            (
                "waits for settlement after retry",
                r#"read -r prompt
printf '%s\n' '{"type":"message_update","delta":"discarded"}'
printf '%s\n' '{"type":"agent_end","willRetry":true}'
printf '%s\n' '{"type":"message_update","delta":"answer"}'
printf '%s\n' '{"type":"agent_end","willRetry":false}'
printf '%s\n' '{"type":"agent_settled","aborted":false}'"#,
                Expected::Text("answer"),
            ),
            (
                "keeps stdin open until settled",
                r#"read -r prompt
(sleep 0.15; printf '%s\n' '{"type":"agent_settled","summary":"done"}') &
read -r unexpected || printf '%s\n' '{"type":"error","error":"stdin closed early"}'"#,
                Expected::Text("done"),
            ),
            (
                "uses final assistant message when no text streamed",
                r#"read -r prompt
printf '%s\n' '{"type":"agent_end","messages":[{"role":"assistant","content":[{"type":"text","text":"before tool"}]},{"role":"assistant","stopReason":"stop","content":[{"type":"thinking","thinking":"private"},{"type":"text","text":"final "},{"type":"text","text":"answer"}]}]}'"#,
                Expected::Text("final answer"),
            ),
            (
                "propagates matching prompt rejection",
                r#"read -r prompt
printf '%s\n' '{"type":"response","id":"different","command":"prompt","success":false,"error":"ignored"}'
printf '%s\n' '{"type":"response","id":"verity-task","command":"prompt","success":false,"error":"no model"}'
printf '%s\n' '{"type":"agent_end"}'"#,
                Expected::ExactProtocol("no model"),
            ),
            (
                "rejects assistant failure at settlement",
                r#"read -r prompt
printf '%s\n' '{"type":"message_end","message":{"role":"assistant","stopReason":"error","errorMessage":"provider failed"}}'
printf '%s\n' '{"type":"agent_end","willRetry":false}'
printf '%s\n' '{"type":"agent_settled"}'"#,
                Expected::ExactProtocol("provider failed"),
            ),
            (
                "rejects malformed JSON",
                r#"read -r prompt; printf '%s\n' 'invalid JSON' '{"type":"agent_end"}'"#,
                Expected::AnyProtocol,
            ),
            (
                "rejects close before settlement",
                "read -r prompt",
                Expected::AnyProtocol,
            ),
        ];
        for (name, body, expected) in cases {
            let result = shell_prompt(body);
            match expected {
                Expected::Text(text) => assert_eq!(result.unwrap().final_text, text, "{name}"),
                Expected::ExactProtocol(msg) => {
                    assert_eq!(result, Err(PiRpcError::protocol(msg)), "{name}");
                }
                Expected::AnyProtocol => {
                    assert!(matches!(result, Err(PiRpcError::Protocol { .. })), "{name}");
                }
            }
        }
    }

    #[test]
    fn times_out_when_worker_does_not_read_prompt() {
        let started = Instant::now();
        let result = run_shell_case(
            "to",
            "sleep 5",
            &"a".repeat(256 * 1024),
            Duration::from_millis(200),
            Duration::from_secs(120),
            |_| {},
        );
        assert_eq!(result, Err(PiRpcError::Timeout { tool_calls: 0 }));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn rejects_early_close_with_bounded_redacted_stderr() {
        let mut full_stderr = String::new();
        let err = run_shell_case(
            "stderr",
            r#"read -r prompt
i=0; while [ "$i" -lt 80 ]; do printf 'noise-line-%02d ' "$i" >&2; i=$((i + 1)); done
printf '\033[31mOPENAI_API_KEY=sk-secretvalue1234567890 Bearer tok_supersecret999 fatal boom\033[0m\n' >&2
exit 42"#,
            "stderr test",
            Duration::from_secs(2),
            Duration::from_secs(120),
            |dir| {
                full_stderr = std::fs::read_to_string(dir.join("worker.stderr")).unwrap();
            },
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("exit status 42"), "{msg}");
        assert!(msg.contains("fatal boom"), "{msg}");
        assert!(msg.contains("[REDACTED]"), "{msg}");
        assert!(!msg.contains("sk-secretvalue1234567890"), "{msg}");
        assert!(!msg.contains("tok_supersecret999"), "{msg}");
        assert!(!msg.contains("\x1b["), "{msg}");
        let stderr_part = msg.split("stderr: ").nth(1).unwrap().trim_end_matches(')');
        assert!(
            stderr_part.len() <= MAX_STDERR_TAIL_BYTES,
            "len={}",
            stderr_part.len()
        );
        assert!(full_stderr.contains("noise-line-00"));
        assert!(full_stderr.contains("fatal boom"));
    }

    #[test]
    fn inactivity_watchdog_table() {
        struct Case {
            name: &'static str,
            timeout_ms: u64,
            inactivity_ms: u64,
            body: &'static str,
            expected: Result<&'static str, PiRpcError>,
        }
        let cases = [
            Case {
                name: "active streaming survives past inactivity timeout",
                timeout_ms: 5_000,
                inactivity_ms: 400,
                body: r#"read -r prompt
for chunk in a b c d e f; do
  sleep 0.10
  printf '{"type":"message_update","delta":"%s"}
' "$chunk"
done
printf '%s
' '{"type":"agent_settled","aborted":false}'"#,
                expected: Ok("abcdef"),
            },
            Case {
                name: "silent worker hits inactivity timeout before hard cap",
                timeout_ms: 5_000,
                inactivity_ms: 250,
                body: "read -r prompt\nsleep 3",
                expected: Err(PiRpcError::InactivityTimeout { tool_calls: 0 }),
            },
            Case {
                name: "active worker still respects outer hard-cap timeout",
                timeout_ms: 450,
                inactivity_ms: 400,
                body: r#"read -r prompt
for i in 1 2 3 4 5 6 7 8 9 10; do
  sleep 0.08
  printf '{"type":"message_update","delta":"x"}
'
done"#,
                expected: Err(PiRpcError::Timeout { tool_calls: 0 }),
            },
        ];
        for case in &cases {
            let started = Instant::now();
            let result = run_shell_case(
                "wd",
                case.body,
                "watchdog test",
                Duration::from_millis(case.timeout_ms),
                Duration::from_millis(case.inactivity_ms),
                |_| {},
            );
            match &case.expected {
                Ok(expected_text) => {
                    let out =
                        result.unwrap_or_else(|e| panic!("{}: unexpected err {e}", case.name));
                    assert_eq!(out.final_text, *expected_text, "{}", case.name);
                    assert!(
                        started.elapsed() >= Duration::from_millis(case.inactivity_ms),
                        "{}: expected streaming duration >= inactivity_timeout",
                        case.name
                    );
                }
                Err(expected_err) => {
                    assert_eq!(result, Err(expected_err.clone()), "{}", case.name);
                    if matches!(expected_err, PiRpcError::InactivityTimeout { .. }) {
                        assert!(
                            started.elapsed() < Duration::from_millis(2_500),
                            "{}: inactivity timeout waited too long: {:?}",
                            case.name,
                            started.elapsed()
                        );
                    }
                }
            }
        }
    }
}

#[cfg(all(test, any(unix, windows)))]
mod pipe_join_tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use verity_core::delegation::Execution;

    #[test]
    #[ignore = "spawned by the pipe-join regression"]
    fn hold_pipe_fixture() {
        let ready = PathBuf::from(std::env::var_os("VERITY_TEST_PIPE_READY").unwrap());
        #[cfg(unix)]
        let payload = String::new();
        #[cfg(windows)]
        let payload = duplicate_pipe_into_test_process().to_string();

        let pending = ready.with_extension("pending");
        std::fs::write(&pending, payload).unwrap();
        std::fs::rename(pending, &ready).unwrap();
        let until = Instant::now() + Duration::from_secs(15);
        while ready.is_file() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[cfg(windows)]
    fn duplicate_pipe_into_test_process() -> usize {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
        use std::ptr::null_mut;

        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> RawHandle;
            fn GetCurrentProcess() -> RawHandle;
            fn GetStdHandle(which: u32) -> RawHandle;
            fn DuplicateHandle(
                source_process: RawHandle,
                source: RawHandle,
                target_process: RawHandle,
                target: *mut RawHandle,
                access: u32,
                inherit: i32,
                options: u32,
            ) -> i32;
        }

        const PROCESS_DUP_HANDLE: u32 = 0x0040;
        const STD_ERROR_HANDLE: u32 = -12_i32 as u32;
        const DUPLICATE_SAME_ACCESS: u32 = 0x0002;
        let pid = std::env::var("VERITY_TEST_PIPE_OWNER")
            .unwrap()
            .parse()
            .unwrap();
        let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, pid) };
        assert!(!process.is_null(), "{}", std::io::Error::last_os_error());
        let process = unsafe { OwnedHandle::from_raw_handle(process) };
        let mut pipe = null_mut();
        // Windows jobs also kill detached descendants, so retain the pipe in the test process.
        let duplicated = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                GetStdHandle(STD_ERROR_HANDLE),
                process.as_raw_handle(),
                &mut pipe,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        assert_ne!(duplicated, 0, "{}", std::io::Error::last_os_error());
        pipe as usize
    }

    #[test]
    fn timeout_bounds_join_when_a_detached_process_holds_stdout() {
        let epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("verity-pipe-join-{}-{epoch}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let ready = dir.join("holder-ready");
        let script = r#"
const {spawn} = require("node:child_process");
const [testExe, ready, owner] = process.argv.slice(1);
const send = (value) => process.stdout.write(JSON.stringify(value) + "\n");
require("node:readline").createInterface({input:process.stdin}).on("line", (line) => {
  const request = JSON.parse(line);
  if (request.type === "prompt") {
    const holder = spawn(testExe, [
      "--exact", "pi_rpc::pipe_join_tests::hold_pipe_fixture", "--ignored"
    ], {
      detached:true,
      stdio:["ignore", "ignore", 1],
      env:{...process.env, VERITY_TEST_PIPE_READY:ready, VERITY_TEST_PIPE_OWNER:owner}
    });
    holder.unref();
    return;
  }
  send({type:"response", id:request.id, success:true, data:{model:{provider:"fixture", id:"model"}}});
});
"#;
        let config = PiRpcConfig {
            program: "node".into(),
            args: vec![
                "-e".into(),
                script.into(),
                "--".into(),
                std::env::current_exe()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .to_owned(),
                ready.to_str().unwrap().to_owned(),
                std::process::id().to_string(),
            ],
            cwd: dir.clone(),
            timeout: Duration::from_secs(4),
            inactivity_timeout: Duration::from_secs(120),
            max_tool_calls: 2,
        };
        let evidence = dir.join("worker");
        let execution = Execution {
            provider: "fixture".into(),
            model: "model".into(),
            thinking: None,
            timeout_secs: 4,
            max_tool_calls: 2,
        };
        let (send, recv) = mpsc::channel();
        let until = Instant::now() + Duration::from_secs(8);
        std::thread::spawn(move || {
            let result = run_selected_pi_prompt(
                &config,
                &execution,
                &[],
                "test message",
                &AtomicBool::new(false),
                &evidence,
            );
            let _ = send.send(result);
        });
        let payload = loop {
            if let Ok(payload) = std::fs::read_to_string(&ready) {
                break payload;
            }
            assert!(Instant::now() < until, "stdout holder did not start");
            std::thread::sleep(Duration::from_millis(20));
        };
        #[cfg(windows)]
        let held_pipe = {
            use std::os::windows::io::{FromRawHandle, OwnedHandle, RawHandle};
            let handle = payload.parse::<usize>().unwrap() as RawHandle;
            unsafe { OwnedHandle::from_raw_handle(handle) }
        };
        #[cfg(unix)]
        assert!(payload.is_empty());

        let result = recv.recv_timeout(until.saturating_duration_since(Instant::now()));
        #[cfg(windows)]
        drop(held_pipe);
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(
            result.expect("stdout join hung"),
            Err(PiRpcError::Timeout { tool_calls: 0 })
        );
    }
}
