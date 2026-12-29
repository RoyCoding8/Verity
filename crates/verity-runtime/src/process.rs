use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const POLL_INTERVAL: Duration = Duration::from_millis(20);
#[cfg(target_os = "macos")]
const EPERM: i32 = 1;

pub(crate) struct Deadline {
    started: Instant,
    timeout: Duration,
}

impl Deadline {
    pub(crate) fn new(started: Instant, timeout: Duration) -> Self {
        Self { started, timeout }
    }

    pub(crate) fn abort_signal(&self, cancelled: &AtomicBool) -> verity_core::AbortSignal {
        if cancelled.load(Ordering::Relaxed) {
            verity_core::AbortSignal::Cancelled
        } else if self
            .timeout
            .checked_sub(self.started.elapsed())
            .is_none_or(|remaining| remaining.is_zero())
        {
            verity_core::AbortSignal::TimedOut
        } else {
            verity_core::AbortSignal::None
        }
    }

    pub(crate) fn remaining(&self, cancelled: &AtomicBool) -> Result<Duration, String> {
        match self.abort_signal(cancelled) {
            verity_core::AbortSignal::Cancelled => Err("cancelled".into()),
            verity_core::AbortSignal::TimedOut => Err("delegation wall-clock timeout".into()),
            verity_core::AbortSignal::None => self
                .timeout
                .checked_sub(self.started.elapsed())
                .filter(|remaining| !remaining.is_zero())
                .ok_or_else(|| "delegation wall-clock timeout".into()),
        }
    }
}

pub struct ProcessTree {
    child: Child,
    signalled: bool,
    reaped: bool,
    #[cfg(windows)]
    job: windows::Job,
}

impl ProcessTree {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        #[cfg(unix)]
        let child = {
            use std::os::unix::process::CommandExt;
            command.process_group(0).spawn()?
        };
        #[cfg(windows)]
        let (child, job) = windows::Job::spawn(command)?;
        Ok(Self {
            child,
            signalled: false,
            reaped: false,
            #[cfg(windows)]
            job,
        })
    }

    pub fn child(&mut self) -> &mut Child {
        &mut self.child
    }

    pub fn stop(&mut self, until: Instant) -> io::Result<ExitStatus> {
        #[cfg(not(target_os = "macos"))]
        self.signal_tree()?;
        #[cfg(target_os = "macos")]
        loop {
            match self.signal_tree() {
                Ok(()) => break,
                // A dying process can be excluded from group signalling before it
                // becomes waitable. Retry under the same cleanup deadline.
                Err(error) if error.raw_os_error() == Some(EPERM) && Instant::now() < until => {
                    pause_until(until, "process tree did not stop")?;
                }
                Err(error) => return Err(error),
            }
        }
        loop {
            if let Some(status) = self.child.try_wait()? {
                self.reaped = true;
                #[cfg(unix)]
                return Ok(status);
                #[cfg(windows)]
                if self.job.is_empty()? {
                    return Ok(status);
                }
            }
            pause_until(until, "process tree did not stop")?;
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn child_exited_unreaped(&self) -> io::Result<bool> {
        #[repr(C, align(8))]
        struct SigInfo([u8; 256]);
        unsafe extern "C" {
            fn waitid(idtype: i32, id: u32, infop: *mut SigInfo, options: i32) -> i32;
        }
        const P_PID: i32 = 1;
        const WNOHANG: i32 = 1;
        const WEXITED: i32 = 4;
        #[cfg(target_os = "linux")]
        const WNOWAIT: i32 = 0x0100_0000;
        #[cfg(target_os = "macos")]
        const WNOWAIT: i32 = 0x0000_0020;

        let mut info = SigInfo([0u8; 256]);
        let rc = unsafe {
            waitid(
                P_PID,
                self.child.id(),
                &mut info,
                WNOHANG | WEXITED | WNOWAIT,
            )
        };
        if rc != 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                return Ok(false);
            }
            return Err(error);
        }
        Ok(info.0.iter().any(|&b| b != 0))
    }

    fn signal_tree(&mut self) -> io::Result<()> {
        if self.signalled {
            return Ok(());
        }
        #[cfg(unix)]
        if !self.reaped {
            unsafe extern "C" {
                fn kill(pid: i32, signal: i32) -> i32;
            }
            if let Ok(pgid) = i32::try_from(self.child.id()) {
                if pgid > 0 && unsafe { kill(-pgid, 9) } != 0 {
                    let error = io::Error::last_os_error();
                    const ESRCH: i32 = 3;
                    let already_exited = error.raw_os_error() == Some(ESRCH);
                    // XNU reports EPERM if an existing group contains only zombies.
                    #[cfg(target_os = "macos")]
                    let already_exited = already_exited
                        || error.raw_os_error() == Some(EPERM) && {
                            let exited = self.child.try_wait()?.is_some();
                            if exited {
                                self.reaped = true;
                            }
                            exited
                        };
                    if !already_exited {
                        return Err(error);
                    }
                }
            }
        }
        #[cfg(windows)]
        self.job.terminate()?;
        self.signalled = true;
        Ok(())
    }

    fn wait(
        &mut self,
        deadline: &Deadline,
        cancelled: &AtomicBool,
        limit_exceeded: &AtomicBool,
    ) -> Result<ExitStatus, String> {
        loop {
            let remaining = deadline.remaining(cancelled)?;
            if limit_exceeded.load(Ordering::Relaxed) {
                return Err(CAPTURE_LIMIT_ERROR.into());
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if self.child_exited_unreaped().map_err(|e| e.to_string())? {
                // Signal the process group while the child is still an unreaped zombie
                // so its PID/PGID cannot be recycled before descendants are stopped.
                let _ = self.signal_tree();
                if let Some(status) = self.child.try_wait().map_err(|e| e.to_string())? {
                    self.reaped = true;
                    return Ok(status);
                }
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            if let Some(status) = self.child.try_wait().map_err(|e| e.to_string())? {
                self.reaped = true;
                return Ok(status);
            }
            thread::sleep(remaining.min(POLL_INTERVAL));
        }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        if self.signal_tree().is_err() {
            let _ = self.child.kill();
        }
        if !self.reaped {
            let until = Instant::now() + Duration::from_millis(500);
            loop {
                match self.child.try_wait() {
                    Ok(Some(_)) => {
                        self.reaped = true;
                        break;
                    }
                    Ok(None) => {
                        if Instant::now() >= until {
                            break;
                        }
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        }
    }
}

pub fn cleanup_deadline() -> Instant {
    Instant::now() + Duration::from_secs(2)
}

fn pause_until(until: Instant, message: &str) -> io::Result<()> {
    let remaining = until.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err(io::Error::new(io::ErrorKind::TimedOut, message));
    }
    thread::sleep(remaining.min(POLL_INTERVAL));
    Ok(())
}

pub fn join_until<T>(handle: JoinHandle<T>, until: Instant) -> io::Result<T> {
    if handle.thread().id() == thread::current().id() {
        return Err(io::Error::other("cannot join the current thread"));
    }
    while !handle.is_finished() {
        pause_until(until, "I/O thread did not stop")?;
    }
    handle
        .join()
        .map_err(|_| io::Error::other("I/O thread panicked"))
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
    use std::os::windows::process::CommandExt;
    use std::ptr::{null, null_mut};

    const CREATE_SUSPENDED: u32 = 0x0000_0004;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;
    const EXTENDED_LIMIT_INFORMATION: i32 = 9;
    const BASIC_ACCOUNTING_INFORMATION: i32 = 1;
    const SNAP_THREAD: u32 = 0x0000_0004;
    const THREAD_SUSPEND_RESUME: u32 = 0x0000_0002;

    #[derive(Default)]
    #[repr(C)]
    struct BasicLimits {
        per_process_user_time: i64,
        per_job_user_time: i64,
        flags: u32,
        min_working_set: usize,
        max_working_set: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[derive(Default)]
    #[repr(C)]
    struct ExtendedLimits {
        basic: BasicLimits,
        io_counters: [u64; 6],
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }

    #[derive(Default)]
    #[repr(C)]
    struct Accounting {
        total_user_time: i64,
        total_kernel_time: i64,
        period_user_time: i64,
        period_kernel_time: i64,
        page_faults: u32,
        total_processes: u32,
        active_processes: u32,
        terminated_processes: u32,
    }

    #[derive(Default)]
    #[repr(C)]
    struct ThreadEntry {
        size: u32,
        usage: u32,
        thread_id: u32,
        owner_pid: u32,
        base_priority: i32,
        delta_priority: i32,
        flags: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateJobObjectW(attributes: *const c_void, name: *const u16) -> RawHandle;
        fn SetInformationJobObject(
            job: RawHandle,
            class: i32,
            information: *const c_void,
            length: u32,
        ) -> i32;
        fn QueryInformationJobObject(
            job: RawHandle,
            class: i32,
            information: *mut c_void,
            length: u32,
            written: *mut u32,
        ) -> i32;
        fn AssignProcessToJobObject(job: RawHandle, process: RawHandle) -> i32;
        fn TerminateJobObject(job: RawHandle, exit_code: u32) -> i32;
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> RawHandle;
        fn Thread32First(snapshot: RawHandle, entry: *mut ThreadEntry) -> i32;
        fn Thread32Next(snapshot: RawHandle, entry: *mut ThreadEntry) -> i32;
        fn OpenThread(access: u32, inherit: i32, id: u32) -> RawHandle;
        fn ResumeThread(thread: RawHandle) -> u32;
    }

    pub(super) struct Job(OwnedHandle);

    impl Job {
        pub(super) fn spawn(command: &mut Command) -> io::Result<(Child, Self)> {
            let job = Self(owned_handle(unsafe { CreateJobObjectW(null(), null()) })?);
            let limits = ExtendedLimits {
                basic: BasicLimits {
                    flags: KILL_ON_JOB_CLOSE,
                    ..BasicLimits::default()
                },
                ..ExtendedLimits::default()
            };
            check(unsafe {
                SetInformationJobObject(
                    job.0.as_raw_handle(),
                    EXTENDED_LIMIT_INFORMATION,
                    (&raw const limits).cast(),
                    size_of::<ExtendedLimits>() as u32,
                )
            })?;

            // The child must be in the job before any of its code can spawn descendants.
            let mut child = command
                .creation_flags(CREATE_NO_WINDOW | CREATE_SUSPENDED)
                .spawn()?;
            let started = check(unsafe {
                AssignProcessToJobObject(job.0.as_raw_handle(), child.as_raw_handle())
            })
            .and_then(|()| resume_primary_thread(child.id()));
            if let Err(error) = started {
                let _ = child.kill();
                return Err(error);
            }
            Ok((child, job))
        }

        pub(super) fn terminate(&self) -> io::Result<()> {
            check(unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) })
        }

        pub(super) fn is_empty(&self) -> io::Result<bool> {
            let mut accounting = Accounting::default();
            check(unsafe {
                QueryInformationJobObject(
                    self.0.as_raw_handle(),
                    BASIC_ACCOUNTING_INFORMATION,
                    (&raw mut accounting).cast(),
                    size_of::<Accounting>() as u32,
                    null_mut(),
                )
            })?;
            Ok(accounting.active_processes == 0)
        }
    }

    fn check(success: i32) -> io::Result<()> {
        if success == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn owned_handle(handle: RawHandle) -> io::Result<OwnedHandle> {
        if handle.is_null() || handle == (-1isize) as RawHandle {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
        }
    }

    fn resume_primary_thread(pid: u32) -> io::Result<()> {
        // std::process exposes the process handle only. Before resume it has one thread.
        let snapshot = owned_handle(unsafe { CreateToolhelp32Snapshot(SNAP_THREAD, 0) })?;
        let mut entry = ThreadEntry {
            size: size_of::<ThreadEntry>() as u32,
            ..ThreadEntry::default()
        };
        let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
        while found != 0 {
            if entry.owner_pid == pid {
                let thread =
                    owned_handle(unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.thread_id) })?;
                return match unsafe { ResumeThread(thread.as_raw_handle()) } {
                    1 => Ok(()),
                    u32::MAX => Err(io::Error::last_os_error()),
                    _ => Err(io::Error::other("unexpected suspended thread count")),
                };
            }
            entry.size = size_of::<ThreadEntry>() as u32;
            found = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
        }
        Err(io::Error::other(
            "could not find the suspended child thread",
        ))
    }
}

pub fn clean_environment(command: &mut Command) {
    clean_environment_from(command, |key| std::env::var_os(key));
}

fn clean_environment_from(
    command: &mut Command,
    mut get_env: impl FnMut(&str) -> Option<std::ffi::OsString>,
) {
    command.env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
        "TEMP",
        "TMP",
        "TMPDIR",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "CARGO_HOME",
        "RUSTUP_HOME",
        "ELAN_HOME",
        "LAKE_HOME",
        "LEAN_PATH",
        #[cfg(windows)]
        "ProgramFiles",
        #[cfg(windows)]
        "ProgramFiles(x86)",
        #[cfg(windows)]
        "ProgramData",
        #[cfg(windows)]
        "ALLUSERSPROFILE",
    ] {
        if let Some(value) = get_env(key) {
            command.env(key, value);
        }
    }
    command
        .env("NO_COLOR", "1")
        .env("TERM", "dumb")
        .env("CI", "1");
}

const MAX_CAPTURE_BYTES: u64 = 16 * 1024 * 1024;
const CAPTURE_LIMIT_ERROR: &str = "checker output exceeds supported 16 MiB capture limit";

pub struct Capture {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

fn phase_log_path(evidence: &Path) -> std::path::PathBuf {
    let mut os = evidence.as_os_str().to_os_string();
    os.push(".phase.jsonl");
    std::path::PathBuf::from(os)
}

fn append_phase_event(path: &Path, event: &serde_json::Value) {
    if let Ok(mut file) = fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{event}");
    }
}

pub fn capture(
    command: &mut Command,
    evidence: &Path,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<Capture, String> {
    capture_with_stdout(command, evidence, None, timeout, cancelled)
}

/// Like `capture`, but writes stdout to `stdout_file` without the capture size limit.
pub fn capture_with_stdout(
    command: &mut Command,
    evidence: &Path,
    stdout_file: Option<&Path>,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<Capture, String> {
    let started = Instant::now();
    let deadline = Deadline::new(started, timeout);
    deadline.remaining(cancelled)?;
    let stem = evidence
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("check");
    let phase_path = phase_log_path(evidence);
    let program = command.get_program().to_string_lossy().into_owned();
    let args: Vec<String> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let cwd = command
        .get_current_dir()
        .map(|dir| dir.to_string_lossy().into_owned());
    append_phase_event(
        &phase_path,
        &serde_json::json!({
            "event": "phase_start",
            "stem": stem,
            "program": program,
            "args": args,
            "cwd": cwd,
        }),
    );
    let stdout_path =
        stdout_file.map_or_else(|| evidence.with_extension("stdout"), Path::to_path_buf);
    let stderr_path = evidence.with_extension("stderr");
    let stdout = File::create(&stdout_path).map_err(|e| e.to_string())?;
    let stderr = File::create(&stderr_path).map_err(|e| e.to_string())?;
    let stdout_limit = if stdout_file.is_some() {
        u64::MAX
    } else {
        MAX_CAPTURE_BYTES
    };
    let outcome = run(command, &deadline, cancelled, stdout, stderr, stdout_limit);
    let elapsed_ms = started.elapsed().as_millis().min(u64::MAX as u128) as u64;
    let (status, _, _) = match outcome {
        Ok(res) => {
            append_phase_event(
                &phase_path,
                &serde_json::json!({
                    "event": "phase_end",
                    "stem": stem,
                    "program": program,
                    "args": args,
                    "cwd": cwd,
                    "elapsed_ms": elapsed_ms,
                    "exit_code": res.0.code(),
                    "status": res.0.to_string(),
                    "timeout_stem": serde_json::Value::Null,
                }),
            );
            res
        }
        Err(err) => {
            let timed_out = err.contains("wall-clock timeout");
            let formatted = if timed_out {
                format!("{err} (phase: {stem})")
            } else {
                err
            };
            append_phase_event(
                &phase_path,
                &serde_json::json!({
                    "event": "phase_end",
                    "stem": stem,
                    "program": program,
                    "args": args,
                    "cwd": cwd,
                    "elapsed_ms": elapsed_ms,
                    "exit_code": serde_json::Value::Null,
                    "status": serde_json::Value::Null,
                    "error": formatted,
                    "timeout_stem": timed_out.then_some(stem),
                }),
            );
            return Err(formatted);
        }
    };
    let limited = if stdout_file.is_some() {
        vec![&stderr_path]
    } else {
        vec![&stdout_path, &stderr_path]
    };
    for path in limited {
        if fs::metadata(path).map_err(|e| e.to_string())?.len() > MAX_CAPTURE_BYTES {
            return Err(CAPTURE_LIMIT_ERROR.into());
        }
    }
    Ok(Capture {
        status,
        stdout: match stdout_file {
            Some(_) => String::new(),
            None => fs::read_to_string(stdout_path).map_err(|e| e.to_string())?,
        },
        stderr: fs::read_to_string(stderr_path).map_err(|e| e.to_string())?,
    })
}

pub(crate) fn output(
    command: &mut Command,
    deadline: &Deadline,
    cancelled: &AtomicBool,
) -> Result<Output, String> {
    let (status, stdout, stderr) = run(
        command,
        deadline,
        cancelled,
        Vec::new(),
        Vec::new(),
        MAX_CAPTURE_BYTES,
    )?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

pub(crate) fn output_with_stdin(
    command: &mut Command,
    stdin_data: Vec<u8>,
    deadline: &Deadline,
    cancelled: &AtomicBool,
) -> Result<Output, String> {
    let (status, stdout, stderr) = run_with_stdin(
        command,
        Some(stdin_data),
        deadline,
        cancelled,
        Vec::new(),
        Vec::new(),
        MAX_CAPTURE_BYTES,
    )?;
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

fn drain<W: Write + Send + 'static>(
    mut pipe: impl Read + Send + 'static,
    mut output: W,
    limit: u64,
    limit_exceeded: Arc<AtomicBool>,
) -> io::Result<JoinHandle<io::Result<W>>> {
    thread::Builder::new().spawn(move || {
        let mut buf = [0u8; 8192];
        let mut written = 0u64;
        loop {
            let n = pipe.read(&mut buf)?;
            if n == 0 {
                break;
            }
            written = written.saturating_add(n as u64);
            if written > limit {
                limit_exceeded.store(true, Ordering::Relaxed);
                return Err(io::Error::other(CAPTURE_LIMIT_ERROR));
            }
            output.write_all(&buf[..n])?;
        }
        Ok(output)
    })
}

fn run<W: Write + Send + 'static>(
    command: &mut Command,
    deadline: &Deadline,
    cancelled: &AtomicBool,
    stdout: W,
    stderr: W,
    stdout_limit: u64,
) -> Result<(ExitStatus, W, W), String> {
    run_with_stdin(
        command,
        None,
        deadline,
        cancelled,
        stdout,
        stderr,
        stdout_limit,
    )
}

fn run_with_stdin<W: Write + Send + 'static>(
    command: &mut Command,
    stdin_data: Option<Vec<u8>>,
    deadline: &Deadline,
    cancelled: &AtomicBool,
    stdout: W,
    stderr: W,
    stdout_limit: u64,
) -> Result<(ExitStatus, W, W), String> {
    deadline.remaining(cancelled)?;
    command
        .stdin(if stdin_data.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut tree = ProcessTree::spawn(command).map_err(|e| format!("unavailable: {e}"))?;
    let writer = stdin_data.map(|data| {
        let mut stdin = tree.child().stdin.take().expect("piped stdin");
        thread::Builder::new().spawn(move || {
            let _ = stdin.write_all(&data);
        })
    });
    let limit_exceeded = Arc::new(AtomicBool::new(false));
    let stdout = drain(
        tree.child().stdout.take().expect("piped stdout"),
        stdout,
        stdout_limit,
        limit_exceeded.clone(),
    );
    let stderr = drain(
        tree.child().stderr.take().expect("piped stderr"),
        stderr,
        MAX_CAPTURE_BYTES,
        limit_exceeded.clone(),
    );
    let status = match (&writer, &stdout, &stderr) {
        (Some(Err(error)), _, _) | (_, Err(error), _) | (_, _, Err(error)) => {
            Err(error.to_string())
        }
        _ => tree.wait(deadline, cancelled, &limit_exceeded),
    };
    let until = cleanup_deadline();
    let stopped = tree.stop(until);
    if let Some(Ok(handle)) = writer {
        let _ = join_until(handle, until);
    }
    let stdout = stdout
        .and_then(|handle| join_until(handle, until))
        .and_then(|result| result);
    let stderr = stderr
        .and_then(|handle| join_until(handle, until))
        .and_then(|result| result);
    let status = status?;
    stopped.map_err(|e| e.to_string())?;
    Ok((
        status,
        stdout.map_err(|e| e.to_string())?,
        stderr.map_err(|e| e.to_string())?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_environment_preserves_host_discovery_without_overrides_or_secrets() {
        use std::collections::BTreeMap;
        use std::ffi::OsString;

        let host = BTreeMap::from([
            ("PATH", "host-bin"),
            ("TEMP", "host-temp"),
            ("CARGO_HOME", "host-cargo"),
            ("RUSTUP_HOME", "host-rustup"),
            ("ELAN_HOME", "host-elan"),
            ("LAKE_HOME", "host-lake"),
            ("LEAN_PATH", "host-lean-path"),
            ("ProgramFiles", "host-programs"),
            ("ProgramFiles(x86)", "host-programs-x86"),
            ("ProgramData", "host-program-data"),
            ("ALLUSERSPROFILE", "host-all-users"),
            ("OPENAI_API_KEY", "secret"),
            ("ANTHROPIC_API_KEY", "secret"),
            ("GITHUB_TOKEN", "secret"),
            ("NODE_OPTIONS", "--require=untrusted"),
            ("PYTHONPATH", "untrusted"),
            ("RUSTFLAGS", "-Clinker=untrusted"),
            ("CARGO_ENCODED_RUSTFLAGS", "-Clinker=untrusted"),
            ("RUSTC_WRAPPER", "untrusted"),
            ("RUSTC_WORKSPACE_WRAPPER", "untrusted"),
            ("CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER", "untrusted"),
            ("LIB", "untrusted"),
            ("INCLUDE", "untrusted"),
            ("VSINSTALLDIR", "untrusted"),
            ("VCINSTALLDIR", "untrusted"),
        ]);
        let mut command = Command::new("not-spawned");
        command.envs(host.iter());
        clean_environment_from(&mut command, |key| host.get(key).map(OsString::from));
        let selected: BTreeMap<_, _> = command
            .get_envs()
            .map(|(key, value)| (key.to_str().unwrap(), value.unwrap().to_str().unwrap()))
            .collect();
        let mut expected = BTreeMap::from([
            ("PATH", "host-bin"),
            ("TEMP", "host-temp"),
            ("CARGO_HOME", "host-cargo"),
            ("RUSTUP_HOME", "host-rustup"),
            ("ELAN_HOME", "host-elan"),
            ("LAKE_HOME", "host-lake"),
            ("LEAN_PATH", "host-lean-path"),
            ("CI", "1"),
            ("NO_COLOR", "1"),
            ("TERM", "dumb"),
        ]);
        if cfg!(windows) {
            expected.insert("ProgramFiles", "host-programs");
            expected.insert("ProgramFiles(x86)", "host-programs-x86");
            expected.insert("ProgramData", "host-program-data");
            expected.insert("ALLUSERSPROFILE", "host-all-users");
        }
        assert_eq!(selected, expected);

        clean_environment_from(&mut command, |_| None);
        let selected: BTreeMap<_, _> = command
            .get_envs()
            .map(|(key, value)| (key.to_str().unwrap(), value.unwrap().to_str().unwrap()))
            .collect();
        assert_eq!(
            selected,
            BTreeMap::from([("CI", "1"), ("NO_COLOR", "1"), ("TERM", "dumb")])
        );
    }

    #[test]
    fn deadline_spends_one_budget_across_phases_and_cancellation_has_precedence() {
        let cancelled = AtomicBool::new(false);
        let deadline = Deadline::new(
            Instant::now() - Duration::from_secs(7),
            Duration::from_secs(10),
        );
        let baseline_remaining = deadline.remaining(&cancelled).unwrap();
        let worker_remaining = deadline.remaining(&cancelled).unwrap();
        let check_remaining = deadline.remaining(&cancelled).unwrap();
        assert!(baseline_remaining <= Duration::from_secs(3));
        assert!(worker_remaining <= baseline_remaining);
        assert!(check_remaining <= worker_remaining);
        let expired = Deadline::new(
            Instant::now() - Duration::from_secs(11),
            Duration::from_secs(10),
        );
        assert!(expired
            .remaining(&cancelled)
            .unwrap_err()
            .contains("wall-clock timeout"));
        cancelled.store(true, Ordering::Relaxed);
        assert_eq!(expired.remaining(&cancelled).unwrap_err(), "cancelled");
    }

    #[test]
    fn cancelled_or_expired_capture_does_not_spawn_a_checker() {
        let evidence = Path::new("this-directory-must-not-be-created/checker");
        let mut command = Command::new("this-program-must-not-run");
        let cancelled = AtomicBool::new(true);
        assert_eq!(
            capture(&mut command, evidence, Duration::from_secs(1), &cancelled)
                .err()
                .unwrap(),
            "cancelled"
        );
        cancelled.store(false, Ordering::Relaxed);
        assert!(capture(&mut command, evidence, Duration::ZERO, &cancelled)
            .err()
            .unwrap()
            .contains("wall-clock timeout"));
    }

    #[test]
    fn drain_enforces_byte_limit_during_streaming() {
        struct InfiniteZeros;
        impl Read for InfiniteZeros {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                buf.fill(b'x');
                Ok(buf.len())
            }
        }
        let exceeded = Arc::new(AtomicBool::new(false));
        let handle = drain(InfiniteZeros, Vec::new(), 64 * 1024, exceeded.clone()).unwrap();
        let err = handle.join().unwrap().unwrap_err();
        assert!(exceeded.load(Ordering::Relaxed));
        assert!(err.to_string().contains("16 MiB"), "{err}");
    }

    #[cfg(unix)]
    #[test]
    fn process_tree_drop_reaps_killed_child_without_zombie() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30");
        let tree = ProcessTree::spawn(&mut cmd).unwrap();
        let pid = tree.child.id() as i32;
        drop(tree);
        unsafe extern "C" {
            fn kill(pid: i32, signal: i32) -> i32;
        }
        let rc = unsafe { kill(pid, 0) };
        assert_ne!(
            rc, 0,
            "dropped ProcessTree child {pid} is still alive or unreaped"
        );
        assert_eq!(io::Error::last_os_error().raw_os_error(), Some(3));
    }
}
