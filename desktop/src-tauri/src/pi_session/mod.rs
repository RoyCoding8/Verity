#[cfg(test)]
use crate::attachments::PendingAttachment;
mod protocol;
pub use protocol::*;

#[cfg(test)]
use crate::extension_ui::DialogKind;
use crate::extension_ui::{
    parse_extension_ui_request, DialogId, ExtensionUiAnswer, ExtensionUiError, ExtensionUiResponse,
    ExtensionUiTracker,
};
#[cfg(test)]
use protocol::serde_value_to_json_value;
use protocol::{parse_deep_rpc_response, parse_idless_response_error, parse_rpc_response};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
#[cfg(test)]
use verity_core::json::parse_json;
use verity_core::json::JsonValue;
use verity_core::session::{transition_session, SessionActivity, SessionCommand, SessionError};
use verity_runtime::process::{cleanup_deadline, join_until, ProcessTree};

const MAX_STDERR_LINES: usize = 32;
const MAX_STDERR_LINE_BYTES: usize = 512;
const ABORT_COMMAND_TIMEOUT: Duration = Duration::from_secs(3);
pub const BASH_COMMAND_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone)]
pub struct PiSessionConfig {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    pub command_timeout: Duration,
    pub no_session: bool,
}

pub use verity_runtime::pi_rpc::resolve_pi_program;

impl PiSessionConfig {
    pub fn default_pi(cwd: PathBuf) -> Self {
        Self {
            program: resolve_pi_program("pi"),
            args: vec!["--mode".to_string(), "rpc".to_string()],
            cwd,
            env: Vec::new(),
            command_timeout: Duration::from_secs(30),
            no_session: false,
        }
    }

    pub fn with_no_session(mut self, no_session: bool) -> Self {
        self.no_session = no_session;
        self
    }

    pub fn with_extension(mut self, extension_path: &Path) -> Self {
        self.args.push("--extension".to_string());
        self.args.push(extension_path.to_string_lossy().to_string());
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PiSessionError {
    SpawnFailed(String),
    Io(String),
    Session(SessionError),
    ExtensionUi(ExtensionUiError),
    RpcError {
        command: String,
        message: String,
    },
    Timeout {
        request_id: RequestId,
        command: String,
        stderr_tail: Option<String>,
    },
    ProcessExited {
        stderr_tail: Option<String>,
    },
    AlreadyShutdown,
    Protocol(String),
}

impl fmt::Display for PiSessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SpawnFailed(m) => write!(f, "failed to spawn pi rpc process: {}", m),
            Self::Io(m) => write!(f, "pi rpc io error: {}", m),
            Self::Session(e) => write!(f, "session state error: {}", e),
            Self::ExtensionUi(e) => write!(f, "extension ui error: {}", e),
            Self::RpcError { command, message } => {
                write!(f, "pi rpc '{}' failed: {}", command, message)
            }
            Self::Timeout {
                request_id,
                command,
                stderr_tail,
            } => match stderr_tail {
                Some(tail) => write!(
                    f,
                    "pi rpc '{}' (id={}) timed out waiting for response; stderr: {}",
                    command, request_id, tail
                ),
                None => write!(
                    f,
                    "pi rpc '{}' (id={}) timed out waiting for response",
                    command, request_id
                ),
            },
            Self::ProcessExited { stderr_tail } => match stderr_tail {
                Some(tail) => write!(f, "pi rpc process exited unexpectedly; stderr: {}", tail),
                None => write!(f, "pi rpc process exited unexpectedly"),
            },
            Self::AlreadyShutdown => write!(f, "pi rpc supervisor has already shut down"),
            Self::Protocol(m) => write!(f, "pi rpc protocol error: {}", m),
        }
    }
}

impl std::error::Error for PiSessionError {}

impl From<SessionError> for PiSessionError {
    fn from(value: SessionError) -> Self {
        Self::Session(value)
    }
}

impl From<ExtensionUiError> for PiSessionError {
    fn from(value: ExtensionUiError) -> Self {
        Self::ExtensionUi(value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReloadDisposition {
    ExecutedImmediately,
    DeferredUntilSettled,
}

fn push_stderr_line(buf: &Mutex<VecDeque<String>>, line: String) {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return;
    }
    let clipped = if trimmed.len() > MAX_STDERR_LINE_BYTES {
        let mut end = MAX_STDERR_LINE_BYTES;
        while !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &trimmed[..end])
    } else {
        trimmed.to_string()
    };
    let mut guard = buf.lock().expect("stderr_buf lock poisoned");
    if guard.len() >= MAX_STDERR_LINES {
        guard.pop_front();
    }
    guard.push_back(clipped);
}

fn format_stderr_tail(buf: &Mutex<VecDeque<String>>) -> Option<String> {
    let guard = buf.lock().expect("stderr_buf lock poisoned");
    if guard.is_empty() {
        None
    } else {
        let lines: Vec<&str> = guard.iter().map(String::as_str).collect();
        Some(lines.join("\n"))
    }
}

pub type EventSink = Arc<dyn Fn(PiUiEvent) + Send + Sync>;

pub type ReloadHook = Arc<dyn Fn() + Send + Sync>;

type PendingMap = HashMap<RequestId, mpsc::Sender<Result<PiRpcResponse, PiSessionError>>>;
type StdinSender = Mutex<Option<mpsc::Sender<(String, mpsc::Sender<io::Result<()>>)>>>;

fn queue_jsonl(stdin: &StdinSender, line: String) -> io::Result<mpsc::Receiver<io::Result<()>>> {
    let (done, completion) = mpsc::channel();
    stdin
        .lock()
        .expect("stdin lock poisoned")
        .as_ref()
        .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "Pi stdin closed"))?
        .send((line, done))
        .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "Pi stdin writer stopped"))?;
    Ok(completion)
}

fn close_transport(
    child: &Mutex<Option<ProcessTree>>,
    stdin: &StdinSender,
    until: Instant,
) -> Option<i32> {
    stdin.lock().expect("stdin lock poisoned").take();
    child
        .lock()
        .expect("child lock poisoned")
        .take()
        .and_then(|mut child| child.stop(until).ok())
        .and_then(|status| status.code())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShutdownState {
    Running,
    Draining,
    Stopped,
}

#[derive(Clone)]
struct TrackedDelegation {
    repo: PathBuf,
    task: String,
    launch_finished: bool,
}

fn delegation_is_inactive(task: &TrackedDelegation) -> bool {
    let Ok(common) = verity_runtime::git::git_common_dir(&task.repo) else {
        return false;
    };
    matches!(std::fs::metadata(common.join("verity-delegations").join(&task.task).join("active")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound)
}

fn snapshot_tracked_delegations(
    tasks: &HashMap<String, TrackedDelegation>,
) -> Vec<TrackedDelegationSummary> {
    let mut out: Vec<TrackedDelegationSummary> = tasks
        .iter()
        .map(|(tool_call_id, task)| TrackedDelegationSummary {
            tool_call_id: tool_call_id.clone(),
            task_id: task.task.clone(),
            repo_path: task.repo.to_string_lossy().into_owned(),
            launch_finished: task.launch_finished,
        })
        .collect();
    out.sort_by(|a, b| {
        a.task_id
            .cmp(&b.task_id)
            .then_with(|| a.tool_call_id.cmp(&b.tool_call_id))
    });
    out
}

fn flush_expired_extension_ui(ext_ui: &Mutex<ExtensionUiTracker>, stdin: &StdinSender) {
    let expired = ext_ui
        .lock()
        .expect("extension_ui lock poisoned")
        .purge_expired();
    for response in expired {
        let _ = queue_jsonl(stdin, response.to_jsonl());
    }
}

pub struct PiSessionSupervisor {
    config: PiSessionConfig,
    child: Arc<Mutex<Option<ProcessTree>>>,
    stdin: Arc<StdinSender>,
    writer_handle: Mutex<Option<JoinHandle<()>>>,
    reader_handle: Mutex<Option<JoinHandle<()>>>,
    stderr_handle: Mutex<Option<JoinHandle<()>>>,
    stderr_buf: Arc<Mutex<VecDeque<String>>>,
    activity: Arc<Mutex<SessionActivity>>,
    pending: Arc<Mutex<PendingMap>>,
    extension_ui: Arc<Mutex<ExtensionUiTracker>>,
    event_sink: EventSink,
    reload_hook: ReloadHook,
    next_id: AtomicU64,
    shutdown_state: Arc<Mutex<ShutdownState>>,
    shutdown_lock: Mutex<()>,
    exit_emitted: Arc<AtomicBool>,
    delegations: Arc<Mutex<HashMap<String, TrackedDelegation>>>,
    provider_config_rev: AtomicU64,
}

fn emit_process_exited(
    sink: &EventSink,
    exit_emitted: &AtomicBool,
    exit_code: Option<i32>,
    stderr_tail: Option<String>,
) {
    if !exit_emitted.swap(true, Ordering::AcqRel) {
        sink(PiUiEvent::ProcessExited {
            exit_code,
            stderr_tail,
        });
    }
}

fn abort_ok_response(id: RequestId) -> PiRpcResponse {
    PiRpcResponse {
        id,
        command: Some("abort".to_string()),
        success: true,
        data_json: None,
        error: None,
    }
}

impl PiSessionSupervisor {
    pub fn spawn(
        mut config: PiSessionConfig,
        event_sink: EventSink,
        reload_hook: ReloadHook,
    ) -> Result<Self, PiSessionError> {
        config.cwd = std::path::absolute(&config.cwd)
            .map_err(|error| PiSessionError::Io(error.to_string()))?;
        let resolved_program = resolve_pi_program(&config.program);
        let mut cmd = Command::new(&resolved_program);
        cmd.args(&config.args);
        if config.no_session && !config.args.iter().any(|a| a == "--no-session") {
            cmd.arg("--no-session");
        }
        cmd.current_dir(&config.cwd)
            .envs(config.env.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut tree =
            ProcessTree::spawn(&mut cmd).map_err(|e| PiSessionError::SpawnFailed(e.to_string()))?;

        let child = tree.child();
        let mut pipe = child
            .stdin
            .take()
            .ok_or_else(|| PiSessionError::Io("missing child stdin pipe".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PiSessionError::Io("missing child stdout pipe".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| PiSessionError::Io("missing child stderr pipe".to_string()))?;

        let (send, writes) = mpsc::channel::<(String, mpsc::Sender<io::Result<()>>)>();
        let stdin = Arc::new(Mutex::new(Some(send)));
        let writer_handle = std::thread::Builder::new()
            .name("pi-rpc-stdin".to_string())
            .spawn(move || {
                while let Ok((line, done)) = writes.recv() {
                    let result = pipe
                        .write_all(line.as_bytes())
                        .and_then(|_| pipe.write_all(b"\n"))
                        .and_then(|_| pipe.flush());
                    let failed = result.is_err();
                    let _ = done.send(result);
                    if failed {
                        break;
                    }
                }
            })
            .map_err(|error| {
                let _ = tree.stop(cleanup_deadline());
                PiSessionError::SpawnFailed(error.to_string())
            })?;
        let child_arc = Arc::new(Mutex::new(Some(tree)));
        let stderr_buf = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_STDERR_LINES)));
        let activity = Arc::new(Mutex::new(SessionActivity::Idle));
        let pending: Arc<Mutex<PendingMap>> = Arc::new(Mutex::new(HashMap::new()));
        let extension_ui = Arc::new(Mutex::new(ExtensionUiTracker::new()));
        let shutdown_state = Arc::new(Mutex::new(ShutdownState::Running));
        let exit_emitted = Arc::new(AtomicBool::new(false));
        let delegations = Arc::new(Mutex::new(HashMap::new()));

        let s_buf = Arc::clone(&stderr_buf);
        let stderr_handle = std::thread::Builder::new()
            .name("pi-rpc-stderr".to_string())
            .spawn(move || {
                let reader = BufReader::new(stderr);
                for line_res in reader.lines() {
                    let line = match line_res {
                        Ok(l) => l,
                        Err(_) => break,
                    };
                    push_stderr_line(&s_buf, line);
                }
            })
            .map_err(|e| {
                close_transport(&child_arc, &stdin, cleanup_deadline());
                PiSessionError::SpawnFailed(e.to_string())
            })?;

        let r_child = Arc::clone(&child_arc);
        let r_stdin = Arc::clone(&stdin);
        let r_stderr = Arc::clone(&stderr_buf);
        let r_activity = Arc::clone(&activity);
        let r_pending = Arc::clone(&pending);
        let r_ext_ui = Arc::clone(&extension_ui);
        let r_reload = Arc::clone(&reload_hook);
        let r_sink = Arc::clone(&event_sink);
        let r_shutdown = Arc::clone(&shutdown_state);
        let r_exit_emitted = Arc::clone(&exit_emitted);
        let r_delegations = Arc::clone(&delegations);
        let delegation_cwd = config.cwd.clone();

        let reader_handle = match std::thread::Builder::new()
            .name("pi-rpc-stdout".to_string())
            .spawn(move || {
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut reader = BufReader::with_capacity(4096, stdout);
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {}
                        }
                        let trimmed = line.trim().trim_start_matches('\u{feff}');
                        if trimmed.is_empty() {
                            continue;
                        }
                        let Some(val) = parse_jsonl_line(trimmed) else {
                            if let Some(resp) = parse_deep_rpc_response(trimmed) {
                                let waiter = {
                                    let mut map = r_pending.lock().expect("pending lock poisoned");
                                    map.remove(&resp.id)
                                };
                                if let Some(tx) = waiter {
                                    let _ = tx.send(Ok(resp));
                                }
                            }
                            continue;
                        };

                        if let Some(resp) = parse_rpc_response(&val) {
                            let waiter = {
                                let mut map = r_pending.lock().expect("pending lock poisoned");
                                map.remove(&resp.id)
                            };
                            if let Some(tx) = waiter {
                                let _ = tx.send(Ok(resp));
                            }
                            continue;
                        }

                        if let Some(err_event) = parse_idless_response_error(&val, trimmed) {
                            if *r_shutdown.lock().expect("shutdown lock poisoned")
                                == ShutdownState::Running
                            {
                                r_sink(err_event);
                            }
                            continue;
                        }

                        if let Some(event) = parse_pi_ui_event(&val, trimmed) {
                            if *r_shutdown.lock().expect("shutdown lock poisoned")
                                == ShutdownState::Running
                            {
                                flush_expired_extension_ui(&r_ext_ui, &r_stdin);
                            }
                            let mut trigger_reload = false;
                            let mut delegations_changed: Option<Vec<TrackedDelegationSummary>> =
                                None;
                            match &event {
                                PiUiEvent::ToolExecutionStart {
                                    tool_call_id: Some(id),
                                    tool_name: Some(name),
                                    ..
                                } if name == "verity_delegate" => {
                                    if let Some(args) = val.get("args") {
                                        if let Some(task) = args
                                            .get("task_id")
                                            .and_then(JsonValue::as_str)
                                            .filter(|task| verity_core::TaskId::parse(task).is_ok())
                                        {
                                            let repo = args
                                                .get("repo_path")
                                                .and_then(JsonValue::as_str)
                                                .filter(|repo| !repo.trim().is_empty())
                                                .map(|repo| delegation_cwd.join(repo.trim()))
                                                .unwrap_or_else(|| delegation_cwd.clone());
                                            let mut tasks = r_delegations
                                                .lock()
                                                .expect("delegation lock poisoned");
                                            tasks.insert(
                                                id.clone(),
                                                TrackedDelegation {
                                                    repo,
                                                    task: task.to_string(),
                                                    launch_finished: false,
                                                },
                                            );
                                            delegations_changed =
                                                Some(snapshot_tracked_delegations(&tasks));
                                        }
                                    }
                                }
                                PiUiEvent::ToolExecutionEnd {
                                    tool_call_id: Some(id),
                                    ..
                                } => {
                                    let mut tasks =
                                        r_delegations.lock().expect("delegation lock poisoned");
                                    if let Some(task) = tasks.get_mut(id) {
                                        let was_finished = task.launch_finished;
                                        task.launch_finished = true;
                                        let removed = if delegation_is_inactive(task) {
                                            tasks.remove(id);
                                            true
                                        } else {
                                            false
                                        };
                                        if !was_finished || removed {
                                            delegations_changed =
                                                Some(snapshot_tracked_delegations(&tasks));
                                        }
                                    }
                                }
                                PiUiEvent::AgentStart { .. } | PiUiEvent::TurnStart { .. } => {
                                    if *r_shutdown.lock().expect("shutdown lock poisoned")
                                        == ShutdownState::Running
                                    {
                                        let mut act =
                                            r_activity.lock().expect("activity lock poisoned");
                                        if act.is_idle() {
                                            if let Ok(tr) =
                                                transition_session(*act, SessionCommand::SendPrompt)
                                            {
                                                *act = tr.activity;
                                            }
                                        }
                                    }
                                }
                                PiUiEvent::AgentSettled { .. } => {
                                    {
                                        let mut tasks =
                                            r_delegations.lock().expect("delegation lock poisoned");
                                        let before_len = tasks.len();
                                        let mut changed = false;
                                        for task in tasks.values_mut() {
                                            if !task.launch_finished {
                                                task.launch_finished = true;
                                                changed = true;
                                            }
                                        }
                                        tasks.retain(|_, task| !delegation_is_inactive(task));
                                        if changed || tasks.len() != before_len {
                                            delegations_changed =
                                                Some(snapshot_tracked_delegations(&tasks));
                                        }
                                    }
                                    if *r_shutdown.lock().expect("shutdown lock poisoned")
                                        != ShutdownState::Running
                                    {
                                        continue;
                                    }
                                    let mut act =
                                        r_activity.lock().expect("activity lock poisoned");
                                    if let Ok(tr) =
                                        transition_session(*act, SessionCommand::AgentSettled)
                                    {
                                        *act = tr.activity;
                                        trigger_reload = tr.run_provider_reload;
                                    }
                                }
                                PiUiEvent::ExtensionUiRequest { .. } => {
                                    let state = *r_shutdown.lock().expect("shutdown lock poisoned");
                                    match state {
                                        ShutdownState::Running => {
                                            if let Ok(dlg) = parse_extension_ui_request(&val) {
                                                let expired = {
                                                    let mut tracker = r_ext_ui
                                                        .lock()
                                                        .expect("extension_ui lock poisoned");
                                                    match tracker.register(dlg) {
                                                        Ok(expired) => expired,
                                                        Err(_) => tracker.purge_expired(),
                                                    }
                                                };
                                                for response in expired {
                                                    let _ =
                                                        queue_jsonl(&r_stdin, response.to_jsonl());
                                                }
                                            }
                                            r_sink(event);
                                        }
                                        ShutdownState::Draining => {
                                            if let Ok(dlg) = parse_extension_ui_request(&val) {
                                                let response = ExtensionUiResponse {
                                                    id: dlg.id,
                                                    answer: ExtensionUiAnswer::Cancelled,
                                                };
                                                let _ = queue_jsonl(&r_stdin, response.to_jsonl());
                                            }
                                        }
                                        ShutdownState::Stopped => {}
                                    }
                                    continue;
                                }
                                _ => {}
                            }

                            if *r_shutdown.lock().expect("shutdown lock poisoned")
                                == ShutdownState::Running
                            {
                                r_sink(event);
                                if let Some(delegations) = delegations_changed {
                                    r_sink(PiUiEvent::DelegationsChanged { delegations });
                                }
                                if trigger_reload {
                                    r_reload();
                                }
                            }
                        }
                    }
                }));
                let was_shutdown = {
                    let mut state = r_shutdown.lock().expect("shutdown lock poisoned");
                    let was_shutdown = *state != ShutdownState::Running;
                    if !was_shutdown {
                        *state = ShutdownState::Draining;
                    }
                    was_shutdown
                };
                let exit_code = close_transport(&r_child, &r_stdin, cleanup_deadline());
                let tail = format_stderr_tail(&r_stderr);

                if !was_shutdown {
                    let tasks = r_delegations.lock().expect("delegation lock poisoned");
                    let drained = tasks.is_empty();
                    if drained {
                        *r_shutdown.lock().expect("shutdown lock poisoned") =
                            ShutdownState::Stopped;
                    }
                    drop(tasks);
                    {
                        let mut act = r_activity.lock().expect("activity lock poisoned");
                        if let Ok(tr) = transition_session(*act, SessionCommand::ProcessExited) {
                            *act = tr.activity;
                        }
                    }
                    {
                        let mut tracker = r_ext_ui.lock().expect("extension_ui lock poisoned");
                        *tracker = ExtensionUiTracker::new();
                    }
                }

                {
                    let mut map = r_pending.lock().expect("pending lock poisoned");
                    for (_, tx) in map.drain() {
                        let _ = tx.send(Err(PiSessionError::ProcessExited {
                            stderr_tail: tail.clone(),
                        }));
                    }
                }

                if !was_shutdown {
                    emit_process_exited(&r_sink, &r_exit_emitted, exit_code, tail);
                }
            }) {
            Ok(h) => h,
            Err(e) => {
                let until = cleanup_deadline();
                close_transport(&child_arc, &stdin, until);
                let _ = join_until(stderr_handle, until);
                let _ = join_until(writer_handle, until);
                return Err(PiSessionError::SpawnFailed(e.to_string()));
            }
        };

        Ok(Self {
            config,
            child: child_arc,
            stdin,
            writer_handle: Mutex::new(Some(writer_handle)),
            reader_handle: Mutex::new(Some(reader_handle)),
            stderr_handle: Mutex::new(Some(stderr_handle)),
            stderr_buf,
            activity,
            pending,
            extension_ui,
            event_sink,
            reload_hook,
            next_id: AtomicU64::new(1),
            shutdown_state,
            shutdown_lock: Mutex::new(()),
            exit_emitted,
            delegations,
            provider_config_rev: AtomicU64::new(0),
        })
    }

    pub fn activity(&self) -> SessionActivity {
        let activity = *self.activity.lock().expect("activity lock poisoned");
        let draining =
            *self.shutdown_state.lock().expect("shutdown lock poisoned") == ShutdownState::Draining;
        if activity.is_idle() && draining {
            SessionActivity::Streaming {
                pending_queue: 0,
                reload_deferred: false,
            }
        } else {
            activity
        }
    }

    pub fn is_alive(&self) -> bool {
        match *self.shutdown_state.lock().expect("shutdown lock poisoned") {
            ShutdownState::Stopped => return false,
            ShutdownState::Draining => return true,
            ShutdownState::Running => {}
        }
        let mut child_guard = self.child.lock().expect("child lock poisoned");
        let child_running = match child_guard.as_mut() {
            Some(child) => matches!(child.child().try_wait(), Ok(None)),
            None => false,
        };
        child_running
            || !self
                .delegations
                .lock()
                .expect("delegation lock poisoned")
                .is_empty()
    }

    pub(crate) fn shutdown_status(&self) -> ShutdownState {
        *self.shutdown_state.lock().expect("shutdown lock poisoned")
    }

    pub(crate) fn cwd(&self) -> &Path {
        &self.config.cwd
    }

    pub(crate) fn provider_config_rev(&self) -> u64 {
        self.provider_config_rev.load(Ordering::Acquire)
    }

    pub(crate) fn set_provider_config_rev(&self, rev: u64) {
        self.provider_config_rev.store(rev, Ordering::Release);
    }

    pub fn stderr_tail(&self) -> Option<String> {
        format_stderr_tail(&self.stderr_buf)
    }

    pub fn tracked_delegations(&self) -> Vec<TrackedDelegationSummary> {
        let tasks = self.delegations.lock().expect("delegation lock poisoned");
        snapshot_tracked_delegations(&tasks)
    }

    pub fn request_provider_reload(&self) -> Result<ReloadDisposition, PiSessionError> {
        if *self.shutdown_state.lock().expect("shutdown lock poisoned") != ShutdownState::Running {
            return Err(PiSessionError::AlreadyShutdown);
        }
        let has_delegations = !self
            .delegations
            .lock()
            .expect("delegation lock poisoned")
            .is_empty();
        let run_now = {
            let mut act = self.activity.lock().expect("activity lock poisoned");
            if act.is_idle() && has_delegations {
                return Err(PiSessionError::Session(SessionError::Busy));
            }
            let tr = transition_session(*act, SessionCommand::RequestProviderReload)?;
            *act = tr.activity;
            tr.run_provider_reload
        };

        if run_now {
            (self.reload_hook)();
            Ok(ReloadDisposition::ExecutedImmediately)
        } else {
            Ok(ReloadDisposition::DeferredUntilSettled)
        }
    }

    fn rollback_pre_transition(&self, cmd: &PiRpcCommand, previous: SessionActivity) {
        let mut trigger_reload = false;
        {
            let mut act = self.activity.lock().expect("activity lock poisoned");
            if act.is_idle() {
                return;
            }
            if let PiRpcCommand::ClearQueue = cmd {
                if let (
                    SessionActivity::Streaming {
                        reload_deferred, ..
                    },
                    SessionActivity::Streaming {
                        pending_queue: prev_queue,
                        reload_deferred: prev_reload,
                    },
                ) = (*act, previous)
                {
                    *act = SessionActivity::Streaming {
                        pending_queue: prev_queue,
                        reload_deferred: reload_deferred || prev_reload,
                    };
                }
            } else if let Some(session_cmd) = cmd.session_command() {
                let had_deferred_reload = matches!(
                    *act,
                    SessionActivity::Streaming {
                        reload_deferred: true,
                        ..
                    }
                );
                let next = verity_core::rollback_session_command(*act, session_cmd);
                if next.is_idle() && had_deferred_reload {
                    trigger_reload = true;
                }
                *act = next;
            }
        }
        if trigger_reload {
            (self.reload_hook)();
        }
    }

    fn force_abort_recovery(&self) -> Result<(), PiSessionError> {
        self.shutdown();
        self.finish_abort_recovery(None)
    }

    fn finish_abort_recovery(&self, exit_code: Option<i32>) -> Result<(), PiSessionError> {
        if *self.shutdown_state.lock().expect("shutdown lock poisoned") != ShutdownState::Stopped {
            return Err(PiSessionError::Protocol(
                "Delegation cancellation has not settled; the Pi supervisor is retained"
                    .to_string(),
            ));
        }
        let trigger_reload = {
            let mut act = self.activity.lock().expect("activity lock poisoned");
            if let Ok(tr) = transition_session(*act, SessionCommand::Abort) {
                *act = tr.activity;
                tr.run_provider_reload
            } else {
                *act = SessionActivity::Idle;
                false
            }
        };
        {
            let mut tracker = self
                .extension_ui
                .lock()
                .expect("extension_ui lock poisoned");
            *tracker = ExtensionUiTracker::new();
        }
        (self.event_sink)(PiUiEvent::AgentSettled {
            summary: Some("aborted".to_string()),
            raw_json: r#"{"type":"agent_settled","summary":"aborted"}"#.to_string(),
        });
        emit_process_exited(
            &self.event_sink,
            &self.exit_emitted,
            exit_code,
            self.stderr_tail(),
        );
        if trigger_reload {
            (self.reload_hook)();
        }
        Ok(())
    }

    pub(crate) fn settle_handled_prompt(&self) {
        let trigger_reload = {
            let mut act = self.activity.lock().expect("activity lock poisoned");
            if let Ok(tr) = transition_session(*act, SessionCommand::AgentSettled) {
                *act = tr.activity;
                tr.run_provider_reload
            } else {
                false
            }
        };
        if trigger_reload {
            (self.reload_hook)();
        }
    }

    pub fn send_command(&self, cmd: PiRpcCommand) -> Result<Option<PiRpcResponse>, PiSessionError> {
        self.send_command_with_timeout(cmd, None)
    }

    fn send_command_with_timeout(
        &self,
        cmd: PiRpcCommand,
        timeout_override: Option<Duration>,
    ) -> Result<Option<PiRpcResponse>, PiSessionError> {
        let state = self.shutdown_status();
        let cancels_dialog = matches!(
            &cmd,
            PiRpcCommand::ExtensionUiResponse(response)
                if response.answer == ExtensionUiAnswer::Cancelled
        );
        if state != ShutdownState::Running && !(state == ShutdownState::Draining && cancels_dialog)
        {
            if matches!(cmd, PiRpcCommand::Abort) {
                self.force_abort_recovery()?;
                return Ok(Some(abort_ok_response(self.allocate_request_id())));
            }
            return Err(PiSessionError::AlreadyShutdown);
        }

        if let PiRpcCommand::ExtensionUiResponse(ref resp) = cmd {
            let deadline = Instant::now() + self.config.command_timeout;
            if let Err(error) = self.write_jsonl_until(resp.to_jsonl(), deadline) {
                if error.kind() == io::ErrorKind::TimedOut {
                    self.shutdown_unresponsive_transport(true);
                }
                return Err(PiSessionError::Io(error.to_string()));
            }
            return Ok(None);
        }

        let timeout = match &cmd {
            PiRpcCommand::Abort | PiRpcCommand::AbortRetry | PiRpcCommand::AbortBash => {
                self.config.command_timeout.min(ABORT_COMMAND_TIMEOUT)
            }
            _ => timeout_override.unwrap_or(self.config.command_timeout),
        };
        let deadline = Instant::now() + timeout;

        let pre_transition = cmd.session_command();

        let previous_activity = if let Some(scmd) = pre_transition {
            let mut act = self.activity.lock().expect("activity lock poisoned");
            let prev = *act;
            let tr = transition_session(prev, scmd)?;
            *act = tr.activity;
            Some(prev)
        } else {
            None
        };

        let request_id = self.allocate_request_id();
        let line = cmd.to_jsonl(&request_id);
        let (tx, rx) = mpsc::channel();

        {
            let mut map = self.pending.lock().expect("pending lock poisoned");
            map.insert(request_id.clone(), tx);
        }

        let wait_result = match self.write_jsonl_until(line, deadline) {
            Ok(()) => rx.recv_timeout(deadline.saturating_duration_since(Instant::now())),
            Err(error) if error.kind() == io::ErrorKind::TimedOut => {
                Err(mpsc::RecvTimeoutError::Timeout)
            }
            Err(error) => {
                self.pending
                    .lock()
                    .expect("pending lock poisoned")
                    .remove(&request_id);
                Ok(Err(PiSessionError::Io(error.to_string())))
            }
        };
        if matches!(wait_result, Err(mpsc::RecvTimeoutError::Timeout)) {
            self.pending
                .lock()
                .expect("pending lock poisoned")
                .remove(&request_id);
            let is_abort = matches!(cmd, PiRpcCommand::Abort);
            let exit_code = self.shutdown_unresponsive_transport(!is_abort);
            if is_abort {
                self.finish_abort_recovery(exit_code)?;
                return Ok(Some(abort_ok_response(request_id)));
            }
            return Err(PiSessionError::Timeout {
                request_id,
                command: cmd.command_type().to_string(),
                stderr_tail: self.stderr_tail(),
            });
        }

        match &cmd {
            PiRpcCommand::Compact { .. } => {
                let mut act = self.activity.lock().expect("activity lock poisoned");
                if let Ok(tr) = transition_session(*act, SessionCommand::FinishCompacting) {
                    *act = tr.activity;
                }
            }
            PiRpcCommand::SwitchSession { .. }
            | PiRpcCommand::NewSession { .. }
            | PiRpcCommand::Fork { .. }
            | PiRpcCommand::Clone { .. } => {
                let mut act = self.activity.lock().expect("activity lock poisoned");
                if let Ok(tr) = transition_session(*act, SessionCommand::FinishSwitch) {
                    *act = tr.activity;
                }
            }
            _ => {}
        }

        match wait_result {
            Ok(Ok(resp)) => {
                if !resp.success {
                    if let Some(prev) = previous_activity {
                        self.rollback_pre_transition(&cmd, prev);
                    }
                    return Err(PiSessionError::RpcError {
                        command: cmd.command_type().to_string(),
                        message: resp
                            .error
                            .unwrap_or_else(|| "unknown pi rpc error".to_string()),
                    });
                }
                if matches!(cmd, PiRpcCommand::Abort) {
                    let trigger_reload = {
                        let mut act = self.activity.lock().expect("activity lock poisoned");
                        if let Ok(tr) = transition_session(*act, SessionCommand::Abort) {
                            *act = tr.activity;
                            tr.run_provider_reload
                        } else {
                            false
                        }
                    };
                    if trigger_reload {
                        (self.reload_hook)();
                    }
                }
                Ok(Some(resp))
            }
            Ok(Err(e)) => {
                if matches!(cmd, PiRpcCommand::Abort) {
                    self.force_abort_recovery()?;
                    return Ok(Some(abort_ok_response(request_id)));
                }
                if let Some(prev) = previous_activity {
                    self.rollback_pre_transition(&cmd, prev);
                }
                Err(e)
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                unreachable!("timeout handled before settlement")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if matches!(cmd, PiRpcCommand::Abort) {
                    self.force_abort_recovery()?;
                    return Ok(Some(abort_ok_response(request_id)));
                }
                if let Some(prev) = previous_activity {
                    self.rollback_pre_transition(&cmd, prev);
                }
                Err(PiSessionError::ProcessExited {
                    stderr_tail: self.stderr_tail(),
                })
            }
        }
    }

    pub(crate) fn rpc(&self, cmd: PiRpcCommand) -> Result<PiRpcResponse, PiSessionError> {
        self.send_command(cmd)?
            .ok_or_else(|| PiSessionError::Protocol("expected correlated rpc response".to_string()))
    }

    pub(crate) fn rpc_with_timeout(
        &self,
        cmd: PiRpcCommand,
        timeout: Duration,
    ) -> Result<PiRpcResponse, PiSessionError> {
        self.send_command_with_timeout(cmd, Some(timeout))?
            .ok_or_else(|| PiSessionError::Protocol("expected correlated rpc response".to_string()))
    }

    pub fn extension_ui_response(
        &self,
        dialog_id: &DialogId,
        answer: ExtensionUiAnswer,
    ) -> Result<ExtensionUiResponse, PiSessionError> {
        let (validated, expired) = {
            let mut tracker = self
                .extension_ui
                .lock()
                .expect("extension_ui lock poisoned");
            let validated = tracker.validate_resolve(dialog_id, answer);
            let expired = tracker.purge_expired();
            (validated, expired)
        };
        for response in expired {
            let _ = queue_jsonl(&self.stdin, response.to_jsonl());
        }
        let resp = match validated {
            Ok(resp) => resp,
            Err(ExtensionUiError::Expired(expired_id)) => {
                let cancelled = ExtensionUiResponse {
                    id: expired_id.clone(),
                    answer: ExtensionUiAnswer::Cancelled,
                };
                let _ = queue_jsonl(&self.stdin, cancelled.to_jsonl());
                return Err(PiSessionError::ExtensionUi(ExtensionUiError::Expired(
                    expired_id,
                )));
            }
            Err(err) => return Err(PiSessionError::ExtensionUi(err)),
        };
        self.send_command(PiRpcCommand::ExtensionUiResponse(resp.clone()))?;
        self.extension_ui
            .lock()
            .expect("extension_ui lock poisoned")
            .remove(dialog_id);
        Ok(resp)
    }

    pub fn shutdown(&self) {
        self.shutdown_until(Instant::now() + Duration::from_secs(30));
    }

    fn shutdown_unresponsive_transport(&self, emit_exit: bool) -> Option<i32> {
        {
            let mut state = self.shutdown_state.lock().expect("shutdown lock poisoned");
            if *state == ShutdownState::Stopped {
                return None;
            }
            *state = ShutdownState::Draining;
        }
        let until = cleanup_deadline();
        let exit_code = close_transport(&self.child, &self.stdin, until);
        self.shutdown_until(until);
        if self.shutdown_status() == ShutdownState::Stopped || emit_exit {
            let mut activity = self.activity.lock().expect("activity lock poisoned");
            if let Ok(transition) = transition_session(*activity, SessionCommand::ProcessExited) {
                *activity = transition.activity;
            }
            *self
                .extension_ui
                .lock()
                .expect("extension_ui lock poisoned") = ExtensionUiTracker::new();
            if emit_exit {
                emit_process_exited(
                    &self.event_sink,
                    &self.exit_emitted,
                    exit_code,
                    self.stderr_tail(),
                );
            }
        }
        exit_code
    }

    fn shutdown_until(&self, deadline: Instant) {
        let _shutdown = loop {
            match self.shutdown_lock.try_lock() {
                Ok(guard) => break guard,
                Err(std::sync::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(std::sync::TryLockError::WouldBlock) => return,
                Err(std::sync::TryLockError::Poisoned(_)) => panic!("shutdown lock poisoned"),
            }
        };
        {
            let mut state = self.shutdown_state.lock().expect("shutdown lock poisoned");
            if *state == ShutdownState::Stopped {
                return;
            }
            *state = ShutdownState::Draining;
        }
        if !self
            .delegations
            .lock()
            .expect("delegation lock poisoned")
            .is_empty()
        {
            let _ = queue_jsonl(
                &self.stdin,
                PiRpcCommand::Abort.to_jsonl(&self.allocate_request_id()),
            );
        }
        let started = Instant::now();
        let cancel_budget = deadline
            .saturating_duration_since(started)
            .max(Duration::from_millis(500));
        let cancel = Arc::new(AtomicBool::new(false));
        loop {
            let tasks: Vec<_> = self
                .delegations
                .lock()
                .expect("delegation lock poisoned")
                .iter()
                .map(|(id, task)| (id.clone(), task.clone()))
                .collect();
            if tasks.is_empty() {
                break;
            }
            let pi_exited = self
                .child
                .lock()
                .expect("child lock poisoned")
                .as_mut()
                .is_none_or(|child| matches!(child.child().try_wait(), Ok(Some(_))));
            for (id, task) in tasks {
                let requested =
                    verity_runtime::git::with_deadline(started, cancel_budget, &cancel, || {
                        verity_runtime::delegation::cancel(&task.repo, &task.task)
                    });
                match requested {
                    Err(error)
                        if error == "task is not active" && (task.launch_finished || pi_exited) =>
                    {
                        self.delegations
                            .lock()
                            .expect("delegation lock poisoned")
                            .remove(&id);
                    }
                    Err(error) if error != "task is not active" => {
                        push_stderr_line(
                            &self.stderr_buf,
                            format!("Cannot cancel delegation {}: {error}", task.task),
                        );
                    }
                    _ => {}
                }
            }
            if self
                .delegations
                .lock()
                .expect("delegation lock poisoned")
                .is_empty()
            {
                break;
            }
            if Instant::now() >= deadline {
                let message = "Delegation cancellation has not settled. The Pi/controller processes were retained to preserve their results.".to_string();
                eprintln!("{message}");
                (self.event_sink)(PiUiEvent::Error {
                    message,
                    raw_json: String::new(),
                });
                return;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let until = deadline.min(cleanup_deadline());
        close_transport(&self.child, &self.stdin, until);

        {
            let mut map = self.pending.lock().expect("pending lock poisoned");
            for (_, tx) in map.drain() {
                let _ = tx.send(Err(PiSessionError::AlreadyShutdown));
            }
        }

        for slot in [
            &self.writer_handle,
            &self.reader_handle,
            &self.stderr_handle,
        ] {
            let handle = slot.lock().expect("I/O thread lock poisoned").take();
            if let Some(handle) = handle {
                let _ = join_until(handle, until);
            }
        }
        *self.shutdown_state.lock().expect("shutdown lock poisoned") = ShutdownState::Stopped;
    }

    fn allocate_request_id(&self) -> RequestId {
        let n = self.next_id.fetch_add(1, Ordering::Relaxed);
        RequestId(format!("req-{}", n))
    }

    fn write_jsonl_until(&self, line: String, deadline: Instant) -> io::Result<()> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Pi stdin write timed out",
            ));
        }
        queue_jsonl(&self.stdin, line)?
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| match error {
                mpsc::RecvTimeoutError::Timeout => {
                    io::Error::new(io::ErrorKind::TimedOut, "Pi stdin write timed out")
                }
                mpsc::RecvTimeoutError::Disconnected => {
                    io::Error::new(io::ErrorKind::BrokenPipe, "Pi stdin writer stopped")
                }
            })?
    }

    #[cfg(test)]
    fn write_jsonl(&self, line: &str) -> io::Result<()> {
        self.write_jsonl_until(
            line.to_string(),
            Instant::now() + self.config.command_timeout,
        )
    }
}

impl Drop for PiSessionSupervisor {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
pub(crate) struct FakePiHarness {
    preamble: String,
    cases: Vec<(String, String)>,
    default_body: String,
    command_timeout: Duration,
}

#[cfg(test)]
impl FakePiHarness {
    pub(crate) fn new() -> Self {
        Self {
            preamble: String::new(),
            cases: Vec::new(),
            default_body:
                r#"printf '{"type":"response","id":"%s","command":"%s","success":true,"data":{}}\n' "$id" "$typ""#
                    .to_string(),
            command_timeout: Duration::from_secs(5),
        }
    }

    pub(crate) fn preamble(mut self, line: impl Into<String>) -> Self {
        self.preamble.push_str(&line.into());
        self.preamble.push('\n');
        self
    }

    pub(crate) fn on(mut self, cmd: impl Into<String>, body: impl Into<String>) -> Self {
        self.cases.push((cmd.into(), body.into()));
        self
    }

    pub(crate) fn reply(self, cmd: impl Into<String>, data_json: &str) -> Self {
        let cmd = cmd.into();
        let body = format!(
            r#"printf '{{"type":"response","id":"%s","command":"{cmd}","success":true,"data":{data_json}}}\n' "$id""#
        );
        self.on(cmd, body)
    }

    pub(crate) fn timeout(mut self, timeout: Duration) -> Self {
        self.command_timeout = timeout;
        self
    }

    pub(crate) fn build_config(self, cwd: PathBuf) -> PiSessionConfig {
        let mut script = self.preamble;
        script.push_str(
            r#"while IFS= read -r line; do
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
  typ=$(printf '%s\n' "$line" | sed -n 's/.*"type":"\([^"]*\)".*/\1/p')
  case "$typ" in
"#,
        );
        for (cmd, body) in self.cases {
            script.push_str(&format!("    {cmd})\n      {body}\n      ;;\n"));
        }
        script.push_str(&format!(
            "    *)\n      {}\n      ;;\n  esac\ndone\n",
            self.default_body
        ));
        PiSessionConfig {
            program: "sh".to_string(),
            args: vec!["-c".to_string(), script],
            cwd,
            env: Vec::new(),
            command_timeout: self.command_timeout,
            no_session: false,
        }
    }
}
