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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    fn mock_sh_in(script: &str, cwd: PathBuf) -> PiSessionConfig {
        PiSessionConfig {
            program: "sh".to_string(),
            args: vec!["-c".to_string(), script.to_string()],
            cwd,
            env: Vec::new(),
            command_timeout: Duration::from_secs(5),
            no_session: false,
        }
    }

    fn mock_sh_config(script: &str) -> PiSessionConfig {
        mock_sh_in(script, std::env::temp_dir())
    }

    fn noop_reload() -> ReloadHook {
        Arc::new(|| {})
    }

    fn prompt_cmd(message: &str) -> PiRpcCommand {
        PiRpcCommand::Prompt {
            message: message.into(),
            images: vec![],
        }
    }

    fn event_channel_sink() -> (EventSink, mpsc::Receiver<PiUiEvent>) {
        let (tx, rx) = mpsc::channel();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = tx.send(ev);
        });
        (sink, rx)
    }

    fn wait_for_event(
        rx: &mpsc::Receiver<PiUiEvent>,
        timeout: Duration,
        pred: impl Fn(&PiUiEvent) -> bool,
        label: &str,
    ) -> PiUiEvent {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for {label}");
            let ev = rx
                .recv_timeout(remaining)
                .unwrap_or_else(|_| panic!("timed out waiting for {label}"));
            if pred(&ev) {
                return ev;
            }
        }
    }

    #[test]
    fn serializes_all_33_rpc_commands_with_exact_wire_types() {
        let img = PendingAttachment {
            filename: "a.png".to_string(),
            mime_type: "image/png".to_string(),
            base64_data: "YWJj".to_string(),
            size_bytes: 3,
        };
        let ext_resp = ExtensionUiResponse {
            id: DialogId::parse("dlg-1").unwrap(),
            answer: ExtensionUiAnswer::Confirmed(true),
        };

        let all_cmds: Vec<(PiRpcCommand, &str)> = vec![
            (PiRpcCommand::GetState, "get_state"),
            (PiRpcCommand::GetMessages, "get_messages"),
            (PiRpcCommand::GetSessionStats, "get_session_stats"),
            (PiRpcCommand::GetAvailableModels, "get_available_models"),
            (
                PiRpcCommand::SetModel {
                    provider: "anthropic".to_string(),
                    model_id: "claude-sonnet-5-5".to_string(),
                },
                "set_model",
            ),
            (
                PiRpcCommand::GetAvailableThinkingLevels,
                "get_available_thinking_levels",
            ),
            (
                PiRpcCommand::SetThinkingLevel {
                    level: "high".to_string(),
                },
                "set_thinking_level",
            ),
            (PiRpcCommand::GetCommands, "get_commands"),
            (
                PiRpcCommand::NewSession {
                    parent_session: None,
                },
                "new_session",
            ),
            (
                PiRpcCommand::SwitchSession {
                    session_path: "/tmp/s.jsonl".to_string(),
                },
                "switch_session",
            ),
            (
                PiRpcCommand::SetSessionName {
                    name: "Sprint".to_string(),
                },
                "set_session_name",
            ),
            (PiRpcCommand::GetTree, "get_tree"),
            (PiRpcCommand::GetForkMessages, "get_fork_messages"),
            (
                PiRpcCommand::Fork {
                    entry_id: "e1".to_string(),
                },
                "fork",
            ),
            (
                PiRpcCommand::Clone {
                    entry_id: Some("e1".to_string()),
                },
                "clone",
            ),
            (
                PiRpcCommand::ExportHtml {
                    output_path: Some("/tmp/out.html".to_string()),
                },
                "export_html",
            ),
            (
                PiRpcCommand::Prompt {
                    message: "hi".to_string(),
                    images: vec![img],
                },
                "prompt",
            ),
            (
                PiRpcCommand::Compact {
                    custom_instructions: Some("brief".to_string()),
                },
                "compact",
            ),
            (
                PiRpcCommand::Steer {
                    message: "pivot".to_string(),
                    images: vec![],
                },
                "steer",
            ),
            (
                PiRpcCommand::FollowUp {
                    message: "next".to_string(),
                    images: vec![],
                },
                "follow_up",
            ),
            (PiRpcCommand::ClearQueue, "clear_queue"),
            (PiRpcCommand::Abort, "abort"),
            (PiRpcCommand::AbortRetry, "abort_retry"),
            (
                PiRpcCommand::ExtensionUiResponse(ext_resp),
                "extension_ui_response",
            ),
            (
                PiRpcCommand::Bash {
                    command: "ls -la".to_string(),
                    exclude_from_context: false,
                },
                "bash",
            ),
            (PiRpcCommand::AbortBash, "abort_bash"),
            (
                PiRpcCommand::SetAutoCompaction { enabled: true },
                "set_auto_compaction",
            ),
            (
                PiRpcCommand::SetAutoRetry { enabled: false },
                "set_auto_retry",
            ),
            (
                PiRpcCommand::SetSteeringMode {
                    mode: "one-at-a-time".to_string(),
                },
                "set_steering_mode",
            ),
            (
                PiRpcCommand::SetFollowUpMode {
                    mode: "all".to_string(),
                },
                "set_follow_up_mode",
            ),
            (PiRpcCommand::CycleModel, "cycle_model"),
            (PiRpcCommand::CycleThinkingLevel, "cycle_thinking_level"),
            (
                PiRpcCommand::GetLastAssistantText,
                "get_last_assistant_text",
            ),
        ];

        assert_eq!(all_cmds.len(), 33);
        let req_id = RequestId::parse("req-42").unwrap();
        for (cmd, expected_type) in all_cmds {
            assert_eq!(cmd.command_type(), expected_type);
            let parsed = parse_json(&cmd.to_jsonl(&req_id)).expect("valid jsonl");
            assert_eq!(
                parsed.get("type").and_then(JsonValue::as_str),
                Some(expected_type)
            );
            if expected_type != "extension_ui_response" {
                assert_eq!(parsed.get("id").and_then(JsonValue::as_str), Some("req-42"));
            }
        }

        let bash_json = parse_json(
            &PiRpcCommand::Bash {
                command: "echo hi".to_string(),
                exclude_from_context: true,
            }
            .to_jsonl(&req_id),
        )
        .unwrap();
        assert_eq!(
            bash_json.get("command").and_then(JsonValue::as_str),
            Some("echo hi")
        );
        assert_eq!(
            bash_json
                .get("excludeFromContext")
                .and_then(JsonValue::as_bool),
            Some(true)
        );
        let compact_json =
            parse_json(&PiRpcCommand::SetAutoCompaction { enabled: true }.to_jsonl(&req_id))
                .unwrap();
        assert_eq!(
            compact_json.get("enabled").and_then(JsonValue::as_bool),
            Some(true)
        );
        let steer_mode_json = parse_json(
            &PiRpcCommand::SetSteeringMode {
                mode: "one-at-a-time".to_string(),
            }
            .to_jsonl(&req_id),
        )
        .unwrap();
        assert_eq!(
            steer_mode_json.get("mode").and_then(JsonValue::as_str),
            Some("one-at-a-time")
        );
    }

    #[test]
    fn parses_all_24_ui_events_and_extension_ui_effects() {
        let cases = [
            (
                r#"{"type":"agent_settled","summary":"done"}"#,
                "agent_settled",
            ),
            (
                r#"{"type":"message_start","messageId":"m1","role":"assistant"}"#,
                "message_start",
            ),
            (
                r#"{"type":"message_update","messageId":"m1","delta":"hel"}"#,
                "message_update",
            ),
            (
                r#"{"type":"message_end","messageId":"m1","stopReason":"end_turn"}"#,
                "message_end",
            ),
            (
                r#"{"type":"tool_execution_start","toolCallId":"t1","toolName":"read"}"#,
                "tool_execution_start",
            ),
            (
                r#"{"type":"tool_execution_end","toolCallId":"t1","toolName":"read","isError":false}"#,
                "tool_execution_end",
            ),
            (
                r#"{"type":"queue_update","pendingCount":2}"#,
                "queue_update",
            ),
            (
                r#"{"type":"auto_retry_start","attempt":1,"maxAttempts":3,"delayMs":500,"errorMessage":"rate limited"}"#,
                "auto_retry_start",
            ),
            (
                r#"{"type":"auto_retry_end","attempt":1,"success":false,"finalError":"quota exceeded"}"#,
                "auto_retry_end",
            ),
            (
                r#"{"type":"extension_ui_request","id":"ui-1","method":"confirm","title":"Sure?"}"#,
                "extension_ui_request",
            ),
            (
                r#"{"type":"tool_execution_update","toolCallId":"tc1","toolName":"bash","partialResult":"line 1"}"#,
                "tool_execution_update",
            ),
            (
                r#"{"type":"compaction_start","reason":"threshold"}"#,
                "compaction_start",
            ),
            (
                r#"{"type":"compaction_end","result":"summarized","aborted":false,"willRetry":false}"#,
                "compaction_end",
            ),
            (
                r#"{"type":"bash_execution_update","command":"cargo test","output":"ok","isError":false}"#,
                "bash_execution_update",
            ),
            (
                r#"{"type":"session_info_changed","name":"Sprint 4","sessionId":"s-42"}"#,
                "session_info_changed",
            ),
            (
                r#"{"type":"thinking_level_changed","level":"high"}"#,
                "thinking_level_changed",
            ),
            (r#"{"type":"turn_start"}"#, "turn_start"),
            (r#"{"type":"turn_end"}"#, "turn_end"),
            (r#"{"type":"agent_start"}"#, "agent_start"),
            (
                r#"{"type":"extension_ui_request","id":"fx-1","method":"notify","message":"Done","notifyType":"info"}"#,
                "extension_ui_effect",
            ),
            (
                r#"{"type":"extension_ui_request","id":"fx-2","method":"setStatus","statusKey":"branch","statusText":"main"}"#,
                "extension_ui_effect",
            ),
            (
                r#"{"type":"extension_ui_request","id":"fx-3","method":"setWidget","widgetKey":"ci","widgetLines":["green"]}"#,
                "extension_ui_effect",
            ),
            (
                r#"{"type":"extension_ui_request","id":"fx-4","method":"setTitle","title":"Verity"}"#,
                "extension_ui_effect",
            ),
            (
                r#"{"type":"extension_ui_request","id":"fx-5","method":"set_editor_text","text":"/help"}"#,
                "extension_ui_effect",
            ),
        ];

        assert_eq!(cases.len(), 24);
        for (raw, expected_tag) in cases {
            let val = parse_json(raw).unwrap();
            let ev = parse_pi_ui_event(&val, raw).expect("must parse known ui event");
            let serialized = serde_json::to_value(&ev).expect("must serialize PiUiEvent");
            assert_eq!(
                serialized.get("type").and_then(|v| v.as_str()),
                Some(expected_tag),
                "unexpected serialized tag for {}",
                raw
            );
        }
    }

    #[test]
    fn parses_error_events_and_rejects_missing_success_in_rpc_response() {
        for (raw, expected_msg) in [
            (
                r#"{"type":"error","error":"provider auth failed"}"#,
                "provider auth failed",
            ),
            (
                r#"{"type":"extension_error","message":"extension crashed"}"#,
                "extension crashed",
            ),
        ] {
            assert_eq!(
                parse_pi_ui_event(&parse_json(raw).unwrap(), raw).unwrap(),
                PiUiEvent::Error {
                    message: expected_msg.to_string(),
                    raw_json: raw.to_string(),
                }
            );
        }

        let missing_success =
            parse_json(r#"{"type":"response","id":"req-1","error":"bad params"}"#).unwrap();
        let resp = parse_rpc_response(&missing_success).unwrap();
        assert!(!resp.success);
        assert_eq!(resp.error.as_deref(), Some("bad params"));

        let empty_resp = parse_json(r#"{"type":"response","id":"req-2"}"#).unwrap();
        assert!(!parse_rpc_response(&empty_resp).unwrap().success);

        let idless_raw = r#"{"type":"response","success":false,"error":"invalid json line"}"#;
        let idless_val = parse_json(idless_raw).unwrap();
        assert!(parse_rpc_response(&idless_val).is_none());
        assert_eq!(
            parse_idless_response_error(&idless_val, idless_raw),
            Some(PiUiEvent::Error {
                message: "invalid json line".to_string(),
                raw_json: idless_raw.to_string(),
            })
        );
    }

    #[test]
    fn mock_sh_prompt_streaming_steer_followup_deferred_reload_and_clean_shutdown() {
        let cfg = FakePiHarness::new()
            .reply("get_state", r#"{"model":"mock"}"#)
            .on(
                "prompt",
                concat!(
                    r#"printf '{"type":"response","id":"%s","command":"prompt","success":true}\n' "$id""#,
                    "\n",
                    r#"printf '{"type":"message_start","messageId":"m1","role":"assistant"}\n'"#,
                    "\n",
                    r#"printf '{"type":"message_update","messageId":"m1","delta":"hello "}\n'"#,
                    "\n",
                    r#"printf '{"type":"tool_execution_start","toolCallId":"tc1","toolName":"read"}\n'"#,
                    "\n",
                    r#"printf '{"type":"tool_execution_end","toolCallId":"tc1","toolName":"read","isError":false}\n'"#,
                ),
            )
            .on(
                "steer",
                concat!(
                    r#"printf '{"type":"response","id":"%s","command":"steer","success":true}\n' "$id""#,
                    "\n",
                    r#"printf '{"type":"queue_update","pendingCount":1}\n'"#,
                ),
            )
            .on(
                "follow_up",
                concat!(
                    r#"printf '{"type":"response","id":"%s","command":"follow_up","success":true}\n' "$id""#,
                    "\n",
                    r#"printf '{"type":"queue_update","pendingCount":2}\n'"#,
                    "\n",
                    r#"printf '{"type":"message_update","messageId":"m1","delta":"world"}\n'"#,
                    "\n",
                    r#"printf '{"type":"message_end","messageId":"m1","stopReason":"end_turn"}\n'"#,
                    "\n",
                    r#"printf '{"type":"agent_settled","summary":"hello world"}\n'"#,
                ),
            )
            .build_config(std::env::temp_dir());

        let events: Arc<Mutex<Vec<PiUiEvent>>> = Arc::new(Mutex::new(Vec::new()));
        let (settled_tx, settled_rx) = mpsc::channel();
        let events_clone = Arc::clone(&events);
        let sink: EventSink = Arc::new(move |ev| {
            let is_settled = matches!(ev, PiUiEvent::AgentSettled { .. });
            events_clone.lock().unwrap().push(ev);
            if is_settled {
                let _ = settled_tx.send(());
            }
        });

        let reloads = Arc::new(AtomicUsize::new(0));
        let reloads_clone = Arc::clone(&reloads);
        let reload_hook: ReloadHook = Arc::new(move || {
            reloads_clone.fetch_add(1, Ordering::SeqCst);
        });

        let sup = PiSessionSupervisor::spawn(cfg, sink, reload_hook).expect("spawn mock pi");

        assert_eq!(
            sup.request_provider_reload().unwrap(),
            ReloadDisposition::ExecutedImmediately
        );
        assert_eq!(reloads.load(Ordering::SeqCst), 1);

        assert_eq!(
            sup.rpc(PiRpcCommand::Steer {
                message: "too early".into(),
                images: vec![]
            }),
            Err(PiSessionError::Session(SessionError::NotStreaming))
        );

        let state = sup.rpc(PiRpcCommand::GetState).expect("get_state");
        assert!(state.success);
        assert_eq!(state.command.as_deref(), Some("get_state"));

        assert!(sup.rpc(prompt_cmd("say hi")).expect("prompt").success);
        assert!(sup.activity().is_streaming());

        assert_eq!(
            sup.rpc(prompt_cmd("overlap")),
            Err(PiSessionError::Session(SessionError::NotIdle))
        );

        assert_eq!(
            sup.request_provider_reload().unwrap(),
            ReloadDisposition::DeferredUntilSettled
        );
        assert_eq!(reloads.load(Ordering::SeqCst), 1);
        assert!(sup.activity().reload_deferred());

        let steer_resp = sup
            .rpc(PiRpcCommand::Steer {
                message: "focus".into(),
                images: vec![],
            })
            .expect("steer");
        assert!(steer_resp.success);
        assert_eq!(sup.activity().pending_queue(), 1);

        let fu_resp = sup
            .rpc(PiRpcCommand::FollowUp {
                message: "finish".into(),
                images: vec![],
            })
            .expect("follow_up");
        assert!(fu_resp.success);

        settled_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("should receive agent_settled");

        let deadline = Instant::now() + Duration::from_secs(2);
        while reloads.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(reloads.load(Ordering::SeqCst), 2);
        assert_eq!(sup.activity(), SessionActivity::Idle);

        let recorded = events.lock().unwrap();
        assert!(recorded
            .iter()
            .any(|e| matches!(e, PiUiEvent::MessageStart { .. })));
        assert!(recorded.iter().any(
            |e| matches!(e, PiUiEvent::MessageUpdate { delta: Some(d), .. } if d == "hello ")
        ));
        assert!(recorded
            .iter()
            .any(|e| matches!(e, PiUiEvent::ToolExecutionStart { .. })));
        assert!(recorded
            .iter()
            .any(|e| matches!(e, PiUiEvent::ToolExecutionEnd { .. })));
        assert!(recorded
            .iter()
            .any(|e| matches!(e, PiUiEvent::QueueUpdate { .. })));
        assert!(recorded
            .iter()
            .any(|e| matches!(e, PiUiEvent::MessageEnd { .. })));
        assert!(recorded
            .iter()
            .any(|e| matches!(e, PiUiEvent::AgentSettled { .. })));
        drop(recorded);

        sup.shutdown();
        sup.shutdown();
        assert_eq!(
            sup.rpc(PiRpcCommand::GetState),
            Err(PiSessionError::AlreadyShutdown)
        );
    }

    #[test]
    fn unexpected_child_exit_captures_stderr_resets_activity_and_emits_process_exited() {
        let cfg = FakePiHarness::new()
            .on(
                "prompt",
                concat!(
                    r#"printf '{"type":"response","id":"%s","command":"prompt","success":true}\n' "$id""#,
                    "\n",
                    r#"printf 'fatal provider crash\n' >&2"#,
                    "\n",
                    "exit 42",
                ),
            )
            .build_config(std::env::temp_dir());

        let (sink, rx) = event_channel_sink();
        let sup = PiSessionSupervisor::spawn(cfg, sink, noop_reload()).expect("spawn mock pi");
        sup.rpc(prompt_cmd("boom")).expect("prompt");
        let PiUiEvent::ProcessExited { stderr_tail, .. } = wait_for_event(
            &rx,
            Duration::from_secs(3),
            |ev| matches!(ev, PiUiEvent::ProcessExited { .. }),
            "ProcessExited on unexpected EOF",
        ) else {
            unreachable!()
        };
        assert_eq!(sup.activity(), SessionActivity::Idle);
        assert!(
            stderr_tail
                .as_deref()
                .is_some_and(|s| s.contains("fatal provider crash"))
                || sup
                    .stderr_tail()
                    .as_deref()
                    .is_some_and(|s| s.contains("fatal provider crash"))
        );
        sup.shutdown();
    }

    #[test]
    fn shutdown_finishes_while_pi_is_not_reading_stdin() {
        let (sink, rx) = event_channel_sink();
        let sup = Arc::new(
            PiSessionSupervisor::spawn(
                mock_sh_config(
                    "printf '%s\\n' '{\"type\":\"queue_update\",\"pending_count\":0}'; sleep 15",
                ),
                sink,
                noop_reload(),
            )
            .unwrap(),
        );
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let writer = sup.clone();
        let (write_tx, write_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = write_tx.send(writer.rpc(prompt_cmd(&"x".repeat(1024 * 1024))));
        });
        assert!(matches!(
            write_rx.recv_timeout(Duration::from_millis(200)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ));

        let (done_tx, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            sup.shutdown();
            let _ = done_tx.send(sup.is_alive());
        });
        assert!(!done_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("shutdown blocked behind a pipe write"));
        assert!(write_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .is_err());
    }

    #[test]
    fn stdout_reader_failure_terminates_a_pi_that_is_still_running() {
        let (sink, rx) = event_channel_sink();
        let sup = PiSessionSupervisor::spawn(
            mock_sh_config("printf '\\377\\n'; sleep 15"),
            sink,
            noop_reload(),
        )
        .unwrap();
        wait_for_event(
            &rx,
            Duration::from_secs(3),
            |ev| matches!(ev, PiUiEvent::ProcessExited { .. }),
            "ProcessExited after stdout reader failure",
        );
        assert!(!sup.is_alive());
    }

    #[test]
    fn rpc_command_timeout_stops_pi_resets_idle_and_emits_process_exited() {
        for cmd in [prompt_cmd("start"), PiRpcCommand::GetState] {
            let (sink, rx) = event_channel_sink();
            let mut cfg = mock_sh_config("read -r _line; sleep 15");
            cfg.command_timeout = Duration::from_millis(300);
            let sup = PiSessionSupervisor::spawn(cfg, sink, noop_reload()).unwrap();
            let err = sup.rpc(cmd).unwrap_err();
            assert!(matches!(err, PiSessionError::Timeout { .. }), "{err:?}");
            assert_eq!(sup.activity(), SessionActivity::Idle);
            assert!(!sup.is_alive());
            wait_for_event(
                &rx,
                Duration::from_secs(2),
                |ev| matches!(ev, PiUiEvent::ProcessExited { .. }),
                "ProcessExited when an RPC command times out",
            );
        }
    }

    #[test]
    fn abort_timeout_kills_wedged_process_and_emits_agent_settled_then_process_exited() {
        let cfg = FakePiHarness::new()
            .reply("prompt", "{}")
            .on("abort", "sleep 30")
            .timeout(Duration::from_millis(300))
            .build_config(std::env::temp_dir());

        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_clone = Arc::clone(&seen);
        let sink: EventSink = Arc::new(move |ev| {
            let label = match ev {
                PiUiEvent::AgentSettled { .. } => Some("agent_settled"),
                PiUiEvent::ProcessExited { .. } => Some("process_exited"),
                _ => None,
            };
            if let Some(label) = label {
                seen_clone.lock().unwrap().push(label);
            }
        });
        let sup = PiSessionSupervisor::spawn(cfg, sink, noop_reload()).expect("spawn mock pi");
        sup.rpc_with_timeout(prompt_cmd("hang"), Duration::from_secs(5))
            .expect("prompt");
        assert!(sup.activity().is_streaming());

        sup.rpc(PiRpcCommand::Abort)
            .expect("wedged abort must recover cleanly");
        assert_eq!(sup.activity(), SessionActivity::Idle);
        assert!(!sup.is_alive());
        assert_eq!(
            *seen.lock().unwrap(),
            vec!["agent_settled", "process_exited"]
        );
    }

    fn delegation_test_repo() -> PathBuf {
        let repo = crate::fs_util::unique_temp_dir("pi-shutdown");
        assert!(Command::new("git")
            .args(["init", "-q"])
            .arg(&repo)
            .status()
            .unwrap()
            .success());
        repo
    }

    fn write_delegation_test_result(repo: &Path, lifecycle: &str) {
        let directory = repo.join(".git/verity-delegations/fixture");
        std::fs::create_dir_all(&directory).unwrap();
        let result = serde_json::json!({
            "schema_version": 1, "task_id": "fixture", "mode": "audit", "lifecycle": lifecycle,
            "checking": "not_checked", "reason": "fixture", "provider": "p", "model": "m",
            "thinking": "high", "worktree_path": null, "base_commit": null, "candidate_commit": null,
            "checked_commit": null, "request_digest": "digest", "checks": [], "evidence": [],
            "summary": "fixture", "elapsed_ms": 0, "tool_calls": 0, "claim_limits": [], "cleaned_up": false,
        }).to_string();
        verity_core::delegation::DelegationResult::from_json(&result).unwrap();
        std::fs::write(directory.join("result.json"), result).unwrap();
    }

    #[test]
    fn delegation_shutdown_reaps_exited_pi_without_tool_end_or_terminal_result() {
        for persisted in [false, true] {
            let repo = delegation_test_repo();
            if persisted {
                write_delegation_test_result(&repo, "running");
            }
            let script = r#"
IFS= read -r line
printf '{"type":"tool_execution_start","toolCallId":"tc","toolName":"verity_delegate","args":{"repo_path":".","task_id":"fixture"}}\n'
exit 1
"#;
            let (sink, rx) = event_channel_sink();
            let sup =
                PiSessionSupervisor::spawn(mock_sh_in(script, repo.clone()), sink, noop_reload())
                    .unwrap();
            sup.write_jsonl(r#"{"type":"prompt"}"#).unwrap();
            wait_for_event(
                &rx,
                Duration::from_secs(2),
                |ev| matches!(ev, PiUiEvent::ToolExecutionStart { .. }),
                "ToolExecutionStart",
            );
            assert_eq!(
                sup.delegations.lock().unwrap()["tc"]
                    .repo
                    .canonicalize()
                    .unwrap(),
                repo.canonicalize().unwrap()
            );
            let until = Instant::now() + Duration::from_secs(2);
            while sup
                .child
                .lock()
                .unwrap()
                .as_mut()
                .is_some_and(|tree| matches!(tree.child().try_wait(), Ok(None)))
            {
                assert!(Instant::now() < until, "mock Pi did not exit");
                std::thread::sleep(Duration::from_millis(20));
            }
            sup.shutdown_until(Instant::now() + Duration::from_secs(5));
            assert!(!sup.is_alive());
            assert!(sup.reader_handle.lock().unwrap().is_none());
            assert!(sup.stderr_handle.lock().unwrap().is_none());
            assert!(sup.delegations.lock().unwrap().is_empty());
            std::fs::remove_dir_all(repo).unwrap();
        }
    }

    #[test]
    fn cancelled_switch_cancels_blocking_dialogs_from_retained_draining_pi() {
        let repo = delegation_test_repo();
        write_delegation_test_result(&repo, "completed");
        let active = repo.join(".git/verity-delegations/fixture/active");
        std::fs::write(&active, "fixture controller").unwrap();
        let script = r#"
const fs = require("node:fs");
const send = (event) => process.stdout.write(JSON.stringify(event) + "\n");
const confirm = (id) => send({type:"extension_ui_request", id, method:"confirm", title:"Continue?"});
let promptedDuringDrain = false;
require("node:readline").createInterface({input:process.stdin}).on("line", (line) => {
  const request = JSON.parse(line);
  switch (request.type) {
    case "get_state":
      confirm("visible");
      break;
    case "new_session":
      send({type:"tool_execution_start", toolCallId:"tc", toolName:"verity_delegate", args:{repo_path:".", task_id:"fixture"}});
      send({type:"tool_execution_end", toolCallId:"tc", toolName:"verity_delegate", isError:true});
      send({type:"agent_end"});
      break;
    case "abort":
      if (!promptedDuringDrain) {
        promptedDuringDrain = true;
        confirm("suppressed");
      }
      return;
    case "extension_ui_response":
      fs.writeFileSync(request.id + ".json", line);
      return;
  }
  send({type:"response", id:request.id, command:request.type, success:true,
    data:request.type === "new_session" ? {cancelled:true} : {}});
});
"#;
        let config = PiSessionConfig {
            program: "node".into(),
            args: vec!["-e".into(), script.into()],
            cwd: repo.clone(),
            env: vec![],
            command_timeout: Duration::from_secs(5),
            no_session: false,
        };
        let (dialogs, shown) = mpsc::channel();
        let sink: EventSink = Arc::new(move |event| {
            if matches!(event, PiUiEvent::ExtensionUiRequest { .. }) {
                let _ = dialogs.send(());
            }
        });
        let supervisor = PiSessionSupervisor::spawn(config, sink, noop_reload()).unwrap();
        supervisor.rpc(PiRpcCommand::GetState).unwrap();
        shown.recv_timeout(Duration::from_secs(2)).unwrap();
        let switched = supervisor
            .rpc(PiRpcCommand::NewSession {
                parent_session: None,
            })
            .unwrap();
        assert_eq!(switched.data_json.as_deref(), Some(r#"{"cancelled":true}"#));
        supervisor.shutdown_until(Instant::now());
        assert!(supervisor.shutdown_status() == ShutdownState::Draining);

        let visible = DialogId::parse("visible").unwrap();
        let rejected =
            supervisor.extension_ui_response(&visible, ExtensionUiAnswer::Confirmed(true));
        let allowed = supervisor.extension_ui_response(&visible, ExtensionUiAnswer::Cancelled);
        let until = Instant::now() + Duration::from_secs(3);
        let received = ["suppressed", "visible"].map(|id| loop {
            let response = std::fs::read_to_string(repo.join(format!("{id}.json")))
                .ok()
                .and_then(|line| serde_json::from_str::<serde_json::Value>(&line).ok());
            if response.is_some() || Instant::now() >= until {
                break response;
            }
            std::thread::sleep(Duration::from_millis(10));
        });
        std::fs::remove_file(active).unwrap();
        supervisor.shutdown_until(Instant::now() + Duration::from_secs(2));
        std::fs::remove_dir_all(repo).unwrap();

        assert_eq!(rejected, Err(PiSessionError::AlreadyShutdown));
        assert_eq!(allowed.unwrap().answer, ExtensionUiAnswer::Cancelled);
        assert!(shown.try_recv().is_err(), "draining dialog was forwarded");
        for (id, response) in ["suppressed", "visible"].into_iter().zip(received) {
            assert_eq!(
                response,
                Some(
                    serde_json::json!({"type":"extension_ui_response", "id":id, "cancelled":true})
                ),
                "Pi did not receive cancellation for {id}",
            );
        }
    }

    #[test]
    fn delegation_shutdown_retains_pending_launch_until_pi_settles() {
        let repo = delegation_test_repo();
        let script = r#"
while IFS= read -r line; do
  case "$line" in
    *prompt*) printf '{"type":"tool_execution_start","toolCallId":"tc","toolName":"verity_delegate","args":{"task_id":"fixture"}}\n' ;;
    *release*) printf '{"type":"agent_end"}\n' ;;
  esac
done
"#;
        let (sink, rx) = event_channel_sink();
        let sup = PiSessionSupervisor::spawn(mock_sh_in(script, repo.clone()), sink, noop_reload())
            .unwrap();
        sup.write_jsonl(r#"{"type":"prompt"}"#).unwrap();
        wait_for_event(
            &rx,
            Duration::from_secs(2),
            |ev| matches!(ev, PiUiEvent::ToolExecutionStart { .. }),
            "ToolExecutionStart",
        );
        sup.shutdown_until(Instant::now());
        assert!(sup.is_alive());
        assert!(!sup.activity().is_idle());
        assert!(matches!(
            sup.child
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .child()
                .try_wait(),
            Ok(None)
        ));
        assert!(sup.finish_abort_recovery(None).is_err());
        assert_eq!(
            sup.rpc(PiRpcCommand::GetState),
            Err(PiSessionError::AlreadyShutdown)
        );
        sup.write_jsonl(r#"{"type":"release"}"#).unwrap();
        sup.shutdown_until(Instant::now() + Duration::from_secs(2));
        assert!(!sup.is_alive());
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn delegation_shutdown_retains_active_controller_after_tool_end_and_terminal_result() {
        let repo = delegation_test_repo();
        write_delegation_test_result(&repo, "completed");
        let directory = repo.join(".git/verity-delegations/fixture");
        std::fs::write(directory.join("active"), "fixture controller").unwrap();
        let script = r#"
while IFS= read -r line; do
  case "$line" in
    *prompt*)
      printf '{"type":"tool_execution_start","toolCallId":"tc","toolName":"verity_delegate","args":{"task_id":"fixture"}}\n'
      printf '{"type":"tool_execution_end","toolCallId":"tc","toolName":"verity_delegate","isError":true}\n'
      printf '{"type":"agent_end"}\n'
      ;;
  esac
done
"#;
        let events = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&events);
        let (settled_tx, settled_rx) = mpsc::channel();
        let sink: EventSink = Arc::new(move |event| {
            let settled = matches!(event, PiUiEvent::AgentSettled { .. });
            recorded.lock().unwrap().push(event);
            if settled {
                let _ = settled_tx.send(());
            }
        });
        let sup = PiSessionSupervisor::spawn(mock_sh_in(script, repo.clone()), sink, noop_reload())
            .unwrap();
        sup.write_jsonl(r#"{"type":"prompt"}"#).unwrap();
        settled_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(sup.activity(), SessionActivity::Idle);
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, PiUiEvent::AgentSettled { .. })));
        sup.shutdown_until(Instant::now());
        assert!(sup.is_alive());
        assert!(!sup.activity().is_idle());
        assert!(sup.finish_abort_recovery(None).is_err());
        assert!(matches!(
            sup.child
                .lock()
                .unwrap()
                .as_mut()
                .unwrap()
                .child()
                .try_wait(),
            Ok(None)
        ));
        sup.shutdown_until(Instant::now() + Duration::from_secs(5));
        assert!(
            directory.join("cancel-requested").is_file(),
            "{:?}",
            sup.stderr_tail()
        );
        assert!(sup.is_alive());
        std::fs::remove_file(directory.join("active")).unwrap();
        sup.shutdown_until(Instant::now() + Duration::from_secs(5));
        sup.finish_abort_recovery(None).unwrap();
        assert!(!sup.is_alive());
        assert!(sup.activity().is_idle());
        assert!(sup.reader_handle.lock().unwrap().is_none());
        assert!(sup.stderr_handle.lock().unwrap().is_none());
        assert_eq!(
            events
                .lock()
                .unwrap()
                .iter()
                .filter(|event| matches!(event, PiUiEvent::AgentSettled { .. }))
                .count(),
            2
        );
        std::fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn parses_nested_streaming_thinking_tool_wrappers_and_extension_ui_events() {
        let start_raw =
            r#"{"type":"message_start","message":{"id":"msg-42","role":"assistant","content":[]}}"#;
        assert_eq!(
            parse_pi_ui_event(&parse_json(start_raw).unwrap(), start_raw).unwrap(),
            PiUiEvent::MessageStart {
                message_id: Some("msg-42".to_string()),
                role: Some("assistant".to_string()),
                raw_json: start_raw.to_string(),
            }
        );

        type UpdateCase<'a> = (
            &'a str,
            Option<&'a str>,
            Option<&'a str>,
            Option<&'a str>,
            Option<&'a str>,
            Option<&'a str>,
        );
        let update_cases: &[UpdateCase<'_>] = &[
            (
                r#"{"type":"message_update","message":{"id":"msg-42","role":"assistant"},"assistantMessageEvent":{"type":"thinking_delta","delta":"Checking imports"}}"#,
                Some("msg-42"),
                None,
                Some("Checking imports"),
                None,
                None,
            ),
            (
                r#"{"type":"message_update","message":{"id":"msg-42"},"assistantMessageEvent":{"type":"reasoning_delta","delta":"Step 2"}}"#,
                Some("msg-42"),
                None,
                Some("Step 2"),
                None,
                None,
            ),
            (
                r#"{"type":"message_update","message":{"id":"msg-42","role":"assistant"},"assistantMessageEvent":{"type":"text_delta","delta":"Hello!"}}"#,
                Some("msg-42"),
                Some("Hello!"),
                None,
                None,
                None,
            ),
            (
                r#"{"type":"message_update","message":{"id":"msg-42"},"assistantMessageEvent":{"type":"text_end","content":"Hello!"}}"#,
                Some("msg-42"),
                None,
                None,
                None,
                None,
            ),
            (
                r#"{"type":"message_update","messageId":"m-flat","thinkingDelta":"flat thought"}"#,
                Some("m-flat"),
                None,
                Some("flat thought"),
                None,
                None,
            ),
            (
                r#"{"type":"message_update","message":{"id":"m1"},"assistant_message_event":{"type":"text_delta","delta":" "}}"#,
                Some("m1"),
                Some(" "),
                None,
                None,
                None,
            ),
            (
                r#"{"type":"message_update","message":{"id":"m1"},"assistant_message_event":{"type":"text_delta","delta":"\n"}}"#,
                Some("m1"),
                Some("\n"),
                None,
                None,
                None,
            ),
            (
                r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"chunk-a"}}"#,
                None,
                Some("chunk-a"),
                None,
                None,
                None,
            ),
            (
                r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"a.rs\"}","delta":"{\"path\":\"a.rs\"}"}}"#,
                None,
                None,
                None,
                None,
                None,
            ),
            (
                r#"{"type":"message_update","message":{"id":"m2"},"assistantMessageEvent":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"deep thought"}}}"#,
                Some("m2"),
                None,
                Some("deep thought"),
                None,
                None,
            ),
            (
                r#"{"type":"message_update","message":{"id":"m3","delta":"inc"}}"#,
                Some("m3"),
                Some("inc"),
                None,
                None,
                None,
            ),
            (
                r#"{"type":"message_update","message":{"id":"m-th"},"assistantMessageEvent":{"type":"thinking_start"}}"#,
                Some("m-th"),
                None,
                None,
                Some("start"),
                None,
            ),
            (
                r#"{"type":"message_update","message":{"id":"m-th"},"assistantMessageEvent":{"type":"thinking_end","content":"Full reasoning trace"}}"#,
                Some("m-th"),
                None,
                None,
                Some("end"),
                Some("Full reasoning trace"),
            ),
            (
                r#"{"type":"message_update","messageId":"m-rc","reasoning_content":"step by step"}"#,
                Some("m-rc"),
                None,
                Some("step by step"),
                None,
                None,
            ),
        ];
        for &(raw, msg_id, delta, thinking_delta, thinking_phase, thinking_content) in update_cases
        {
            assert_eq!(
                parse_pi_ui_event(&parse_jsonl_line(raw).unwrap(), raw).unwrap(),
                PiUiEvent::MessageUpdate {
                    message_id: msg_id.map(str::to_string),
                    delta: delta.map(str::to_string),
                    thinking_delta: thinking_delta.map(str::to_string),
                    thinking_phase: thinking_phase.map(str::to_string),
                    thinking_content: thinking_content.map(str::to_string),
                    raw_json: raw.to_string(),
                },
                "mismatch for {raw}"
            );
        }

        for raw in [
            r#"{"type":"message_update","message":{"id":"m1"},"assistantMessageEvent":{"type":"toolcall_start","toolCall":{"id":"tc1","name":"bash"}}}"#,
            r#"{"type":"message_update","message":{"id":"m1"},"assistantMessageEvent":{"type":"toolcall_delta","delta":"{\"cmd\":\"ls\"}"}}"#,
            r#"{"type":"message_update","message":{"id":"m1"},"assistantMessageEvent":{"type":"toolcall_end","toolCall":{"id":"tc1"}}}"#,
            r#"{"type":"message_update","message":{"id":"m1"},"assistantMessageEvent":{"type":"text_start"}}"#,
            r#"{"type":"message_update","message":{"id":"m1"},"assistantMessageEvent":{"type":"start"}}"#,
            r#"{"type":"message_update","message":{"id":"m1"},"assistantMessageEvent":{"type":"done"}}"#,
        ] {
            assert!(
                parse_pi_ui_event(&parse_json(raw).unwrap(), raw).is_none(),
                "expected None for non-prose assistantMessageEvent: {raw}"
            );
        }

        let end_raw = r#"{"type":"message_end","message":{"id":"msg-42","role":"assistant","stopReason":"stop","errorMessage":"partial warning","content":[{"type":"thinking","thinking":"First thought"},{"type":"thinking","thinking":"Second thought"},{"type":"toolCall","id":"tc-1","name":"read"},{"type":"text","text":"Final answer"}]}}"#;
        assert_eq!(
            parse_pi_ui_event(&parse_json(end_raw).unwrap(), end_raw).unwrap(),
            PiUiEvent::MessageEnd {
                message_id: Some("msg-42".to_string()),
                role: Some("assistant".to_string()),
                stop_reason: Some("stop".to_string()),
                error_message: Some("partial warning".to_string()),
                text: Some("Final answer".to_string()),
                thinking: Some("First thought\nSecond thought".to_string()),
                custom_type: None,
                details: None,
                raw_json: end_raw.to_string(),
            }
        );

        let notice_raw = r#"{"type":"message_end","message":{"id":"n-1","role":"custom","customType":"verity-subagent-complete","details":{"task_id":"w-1","status":"completed"},"content":"done"}}"#;
        assert_eq!(
            parse_pi_ui_event(&parse_json(notice_raw).unwrap(), notice_raw).unwrap(),
            PiUiEvent::MessageEnd {
                message_id: Some("n-1".to_string()),
                role: Some("custom".to_string()),
                stop_reason: None,
                error_message: None,
                text: Some("done".to_string()),
                thinking: None,
                custom_type: Some("verity-subagent-complete".to_string()),
                details: Some(serde_json::json!({"task_id": "w-1", "status": "completed"})),
                raw_json: notice_raw.to_string(),
            }
        );

        let bash_start = r#"{"type":"tool_execution_start","toolCallId":"tc-b","toolName":"bash","args":{"command":"cargo test"}}"#;
        assert_eq!(
            parse_pi_ui_event(&parse_json(bash_start).unwrap(), bash_start).unwrap(),
            PiUiEvent::ToolExecutionStart {
                tool_call_id: Some("tc-b".to_string()),
                tool_name: Some("bash".to_string()),
                command: Some("cargo test".to_string()),
                args_summary: None,
                raw_json: bash_start.to_string(),
            }
        );
        let delegate_start = r#"{"type":"tool_execution_start","toolCallId":"tc-d","toolName":"verity_delegate","args":{"task_id":"t-9","mode":"direct"}}"#;
        assert_eq!(
            parse_pi_ui_event(&parse_json(delegate_start).unwrap(), delegate_start).unwrap(),
            PiUiEvent::ToolExecutionStart {
                tool_call_id: Some("tc-d".to_string()),
                tool_name: Some("verity_delegate".to_string()),
                command: None,
                args_summary: Some("t-9 (direct)".to_string()),
                raw_json: delegate_start.to_string(),
            }
        );
        let upd_raw = r#"{"type":"tool_execution_update","toolCallId":"tc-1","toolName":"bash","partialResult":{"content":[{"type":"text","text":"line 1"},{"text":"line 2"}]}}"#;
        assert_eq!(
            parse_pi_ui_event(&parse_json(upd_raw).unwrap(), upd_raw).unwrap(),
            PiUiEvent::ToolExecutionUpdate {
                tool_call_id: Some("tc-1".to_string()),
                tool_name: Some("bash".to_string()),
                partial_result: Some("line 1\nline 2".to_string()),
                raw_json: upd_raw.to_string(),
            }
        );
        let end_tool_raw = r#"{"type":"tool_execution_end","toolCallId":"tc-1","toolName":"read","isError":false,"result":{"content":[{"type":"text","text":"file body"}],"details":{"exitCode":0}}}"#;
        assert_eq!(
            parse_pi_ui_event(&parse_json(end_tool_raw).unwrap(), end_tool_raw).unwrap(),
            PiUiEvent::ToolExecutionEnd {
                tool_call_id: Some("tc-1".to_string()),
                tool_name: Some("read".to_string()),
                is_error: false,
                exit_code: Some(0),
                result: Some("file body".to_string()),
                raw_json: end_tool_raw.to_string(),
            }
        );
        let literal_json = r#"{"content":[{"type":"text","text":"inner"}]}"#;
        assert_eq!(
            extract_tool_output_text(&JsonValue::String(literal_json.to_string())),
            Some(literal_json.to_string())
        );
        assert_eq!(
            extract_tool_output_text(&parse_json(r#"{"output":"clean output"}"#).unwrap()),
            Some("clean output".to_string())
        );
        assert_eq!(
            extract_tool_output_text(&parse_json(r#"{"text":"clean text"}"#).unwrap()),
            Some("clean text".to_string())
        );

        let del_ev = PiUiEvent::DelegationsChanged {
            delegations: vec![TrackedDelegationSummary {
                tool_call_id: "tc-d".to_string(),
                task_id: "t-9".to_string(),
                repo_path: "/tmp/repo".to_string(),
                launch_finished: false,
            }],
        };
        assert_eq!(
            serde_json::to_value(&del_ev).unwrap(),
            serde_json::json!({
                "type": "delegations_changed",
                "delegations": [{
                    "tool_call_id": "tc-d",
                    "task_id": "t-9",
                    "repo_path": "/tmp/repo",
                    "launch_finished": false
                }]
            })
        );

        for (raw, expected) in [
            (
                r#"{"type":"agent_end","messages":[]}"#,
                PiUiEvent::AgentSettled {
                    summary: None,
                    raw_json: r#"{"type":"agent_end","messages":[]}"#.to_string(),
                },
            ),
            (
                r#"{"type":"agent_end","willRetry":true,"summary":"retrying"}"#,
                PiUiEvent::TurnEnd {
                    summary: Some("retrying".to_string()),
                    raw_json: r#"{"type":"agent_end","willRetry":true,"summary":"retrying"}"#
                        .to_string(),
                },
            ),
            (
                r#"{"type":"agent_end","will_retry":false}"#,
                PiUiEvent::TurnEnd {
                    summary: None,
                    raw_json: r#"{"type":"agent_end","will_retry":false}"#.to_string(),
                },
            ),
            (
                r#"{"type":"agent_settled","willRetry":true,"summary":"done"}"#,
                PiUiEvent::AgentSettled {
                    summary: Some("done".to_string()),
                    raw_json: r#"{"type":"agent_settled","willRetry":true,"summary":"done"}"#
                        .to_string(),
                },
            ),
            (
                r#"{"type":"queue_update","steering":["fix lint"],"followUp":["run tests","ship"]}"#,
                PiUiEvent::QueueUpdate {
                    pending_count: Some(3),
                    steering: Some(vec!["fix lint".to_string()]),
                    follow_up: Some(vec!["run tests".to_string(), "ship".to_string()]),
                    raw_json: r#"{"type":"queue_update","steering":["fix lint"],"followUp":["run tests","ship"]}"#
                        .to_string(),
                },
            ),
        ] {
            assert_eq!(
                parse_pi_ui_event(&parse_json(raw).unwrap(), raw).unwrap(),
                expected,
                "mismatch for {raw}"
            );
        }

        let bom_val = parse_jsonl_line("\u{feff}{\"type\":\"message_update\",\"delta\":\"ok\"}")
            .expect("must strip BOM and parse");
        assert_eq!(bom_val.get("delta").and_then(JsonValue::as_str), Some("ok"));
        let converted = serde_value_to_json_value(serde_json::json!({
            "type": "message_update",
            "delta": "fallback",
            "count": 42,
            "ok": true,
            "tags": ["a", null]
        }));
        assert_eq!(
            converted.get("delta").and_then(JsonValue::as_str),
            Some("fallback")
        );

        for (raw, id, title, expected_timeout) in [
            (
                r#"{"type":"extension_ui_request","id":"dlg-huge","method":"confirm","title":"Huge","timeout":1e20}"#,
                "dlg-huge",
                "Huge",
                None,
            ),
            (
                r#"{"type":"extension_ui_request","id":"dlg-ok","method":"confirm","title":"Ok","timeoutMs":2500}"#,
                "dlg-ok",
                "Ok",
                Some(2500),
            ),
        ] {
            match parse_pi_ui_event(&parse_json(raw).unwrap(), raw).unwrap() {
                PiUiEvent::ExtensionUiRequest {
                    id: parsed_id,
                    kind,
                    title: parsed_title,
                    message,
                    placeholder,
                    prefill,
                    options,
                    timeout_ms,
                    deadline_ms,
                    raw_json,
                } => {
                    assert_eq!(parsed_id, id);
                    assert_eq!(kind, DialogKind::Confirm);
                    assert_eq!(parsed_title.as_deref(), Some(title));
                    assert_eq!(message, None);
                    assert_eq!(placeholder, None);
                    assert_eq!(prefill, None);
                    assert!(options.is_empty());
                    assert_eq!(timeout_ms, expected_timeout);
                    assert_eq!(deadline_ms.is_some(), expected_timeout.is_some());
                    assert_eq!(raw_json, raw);
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }
    }

    #[test]
    fn mock_sh_streams_nested_chunks_incrementally_and_settles_on_agent_end() {
        let cfg = FakePiHarness::new()
            .on(
                "prompt",
                concat!(
                    r#"printf '{"type":"response","id":"%s","command":"prompt","success":true}\n' "$id""#,
                    "\n",
                    r#"printf '{"type":"message_start","message":{"id":"m99","role":"assistant","content":[]}}\n'"#,
                    "\n",
                    r#"printf '{"type":"message_update","message":{"id":"m99"},"assistantMessageEvent":{"type":"thinking_delta","delta":"hmm"}}\n'"#,
                    "\n",
                    r#"printf '{"type":"message_update","message":{"id":"m99"},"assistantMessageEvent":{"type":"text_delta","delta":"first "}}\n'"#,
                    "\n",
                    "sleep 0.25\n",
                    r#"printf '{"type":"message_update","message":{"id":"m99"},"assistantMessageEvent":{"type":"text_delta","delta":"second"}}\n'"#,
                    "\n",
                    r#"printf '{"type":"message_end","message":{"id":"m99","role":"assistant","stopReason":"stop","content":[{"type":"thinking","thinking":"hmm"},{"type":"text","text":"first second"}]}}\n'"#,
                    "\n",
                    r#"printf '{"type":"agent_end","messages":[]}\n'"#,
                ),
            )
            .build_config(std::env::temp_dir());

        let (ev_tx, ev_rx) = mpsc::channel::<(PiUiEvent, Instant)>();
        let sink: EventSink = Arc::new(move |ev| {
            let _ = ev_tx.send((ev, Instant::now()));
        });
        let sup = PiSessionSupervisor::spawn(cfg, sink, noop_reload()).expect("spawn mock pi");
        sup.rpc(prompt_cmd("stream nested")).expect("prompt");

        let mut recorded = Vec::new();
        let mut text_chunks = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "agent_end must settle session");
            let (ev, at) = ev_rx.recv_timeout(remaining).expect("expected event");
            if let PiUiEvent::MessageUpdate {
                delta: Some(ref d),
                thinking_delta: None,
                ..
            } = ev
            {
                text_chunks.push((d.clone(), at));
            }
            let settled = matches!(ev, PiUiEvent::AgentSettled { .. });
            recorded.push(ev);
            if settled {
                break;
            }
        }
        assert_eq!(sup.activity(), SessionActivity::Idle);
        assert_eq!(text_chunks.len(), 2);
        assert_eq!(text_chunks[0].0, "first ");
        assert_eq!(text_chunks[1].0, "second");
        let gap = text_chunks[1].1.saturating_duration_since(text_chunks[0].1);
        assert!(
            gap >= Duration::from_millis(120),
            "expected incremental arrival gap >= 120ms between chunk 1 and chunk 2, got {gap:?}"
        );
        assert!(recorded.iter().any(|e| matches!(
            e,
            PiUiEvent::MessageStart {
                message_id: Some(id),
                role: Some(role),
                ..
            } if id == "m99" && role == "assistant"
        )));
        assert!(recorded.iter().any(|e| matches!(
            e,
            PiUiEvent::MessageUpdate {
                thinking_delta: Some(t),
                delta: None,
                ..
            } if t == "hmm"
        )));
        assert!(recorded.iter().any(|e| matches!(
            e,
            PiUiEvent::MessageEnd {
                role: Some(role),
                stop_reason: Some(sr),
                text: Some(txt),
                thinking: Some(th),
                ..
            } if role == "assistant" && sr == "stop" && txt == "first second" && th == "hmm"
        )));
        sup.shutdown();
    }

    #[test]
    fn default_pi_with_extension_appends_extension_cli_flag() {
        let cfg = PiSessionConfig::default_pi(PathBuf::from("/tmp/repo")).with_extension(
            Path::new("/Users/alice/.verity/extensions/verity-providers.js"),
        );
        assert!(!cfg.no_session);
        assert_eq!(
            cfg.args,
            vec![
                "--mode",
                "rpc",
                "--extension",
                "/Users/alice/.verity/extensions/verity-providers.js",
            ]
        );
        let ephemeral = cfg.with_no_session(true);
        assert!(ephemeral.no_session);
    }

    #[test]
    fn extension_ui_response_preserves_dialog_on_stdin_write_failure() {
        let script = r#"
printf '{"type":"extension_ui_request","id":"dlg-keep","method":"confirm","title":"Keep?"}
'
sleep 0.2
"#;
        let (sink, rx) = event_channel_sink();
        let sup = PiSessionSupervisor::spawn(mock_sh_config(script), sink, noop_reload()).unwrap();
        wait_for_event(
            &rx,
            Duration::from_secs(3),
            |ev| matches!(ev, PiUiEvent::ExtensionUiRequest { id, .. } if id == "dlg-keep"),
            "extension_ui_request dlg-keep",
        );

        {
            let mut stdin = sup.stdin.lock().expect("stdin lock poisoned");
            *stdin = None;
        }
        let dlg_id = DialogId::parse("dlg-keep").unwrap();
        let err = sup
            .extension_ui_response(&dlg_id, ExtensionUiAnswer::Confirmed(true))
            .unwrap_err();
        assert!(
            matches!(
                err,
                PiSessionError::AlreadyShutdown
                    | PiSessionError::ProcessExited { .. }
                    | PiSessionError::Io(_)
            ),
            "{err:?}"
        );
        assert!(
            sup.extension_ui
                .lock()
                .expect("extension_ui lock poisoned")
                .get(&dlg_id)
                .is_some(),
            "dialog must remain tracked when stdin write fails"
        );
        sup.shutdown();
    }

    #[test]
    fn agent_start_syncs_idle_to_streaming_and_will_retry_keeps_streaming_for_steer() {
        let script = concat!(
            r#"printf '{"type":"agent_start"}\n'"#,
            "\n",
            r#"printf '{"type":"agent_end","willRetry":true,"summary":"retry"}\n'"#,
            "\n",
            r#"while IFS= read -r line; do"#,
            "\n",
            r#"  id=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')"#,
            "\n",
            r#"  case "$line" in"#,
            "\n",
            r#"    *'"type":"steer"'*)"#,
            "\n",
            r#"      printf '{"type":"response","id":"%s","command":"steer","success":true}\n' "$id""#,
            "\n",
            r#"      printf '{"type":"agent_settled","summary":"done"}\n'"#,
            "\n",
            r#"      ;;"#,
            "\n",
            r#"  esac"#,
            "\n",
            r#"done"#,
            "\n",
        );
        let (sink, rx) = event_channel_sink();
        let sup = PiSessionSupervisor::spawn(mock_sh_config(script), sink, noop_reload()).unwrap();

        wait_for_event(
            &rx,
            Duration::from_secs(3),
            |ev| matches!(ev, PiUiEvent::TurnEnd { .. }),
            "TurnEnd from agent_end with willRetry",
        );
        assert!(
            sup.activity().is_streaming(),
            "activity must stay Streaming"
        );

        sup.rpc(PiRpcCommand::Steer {
            message: "adjust course".into(),
            images: vec![],
        })
        .expect("steer must succeed after agent_start sync");

        wait_for_event(
            &rx,
            Duration::from_secs(3),
            |ev| matches!(ev, PiUiEvent::AgentSettled { .. }),
            "AgentSettled",
        );
        assert_eq!(sup.activity(), SessionActivity::Idle);
        sup.shutdown();
    }
}
