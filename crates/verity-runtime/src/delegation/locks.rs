use super::io;
use crate::git;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub(super) struct ActiveTask {
    file: Option<File>,
    path: PathBuf,
    unlink_on_drop: bool,
}

#[cfg(unix)]
pub(super) fn sync_parent(path: &Path) -> std::io::Result<()> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    File::open(parent)?.sync_all()
}

#[cfg(not(unix))]
pub(super) fn sync_parent(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

impl ActiveTask {
    pub(super) fn acquire_new(path: PathBuf) -> Result<Self, String> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let temp = path.with_extension(format!("{}.{seq}.tmp", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(io)?;
        let published = (|| -> Result<(), String> {
            file.lock().map_err(io)?;
            file.write_all(b"locked\n").map_err(io)?;
            file.sync_all().map_err(io)?;
            fs::hard_link(&temp, &path).map_err(io)?;
            sync_parent(&path).map_err(io)?;
            Ok(())
        })();
        if let Err(error) = published {
            drop(file);
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
        let _ = fs::remove_file(&temp);
        Ok(Self {
            file: Some(file),
            path,
            unlink_on_drop: true,
        })
    }

    pub(super) fn try_acquire(path: PathBuf) -> Result<Self, String> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .map_err(|e| format!("cleanup already active or unknown: {e}"))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err("cleanup already active or unknown: lock held".into());
            }
            Err(TryLockError::Error(error)) => {
                return Err(format!("cleanup already active or unknown: {error}"));
            }
        }
        Ok(Self {
            file: Some(file),
            path,
            unlink_on_drop: false,
        })
    }
}

impl Drop for ActiveTask {
    fn drop(&mut self) {
        if self.unlink_on_drop {
            let _ = fs::remove_file(&self.path);
        }
        drop(self.file.take());
    }
}

pub(super) fn controller_active(marker: &Path) -> Result<bool, String> {
    let mut file = match OpenOptions::new().read(true).write(true).open(marker) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(io(error)),
    };
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Ok(true),
        Err(TryLockError::Error(error)) => return Err(io(error)),
    }
    let mut owner = String::new();
    file.read_to_string(&mut owner).map_err(io)?;
    if owner == "locked\n" {
        return Ok(false);
    }
    match owner.trim().parse::<u32>() {
        Ok(pid) if pid != 0 => legacy_controller_alive(pid),
        _ => Ok(true),
    }
}

#[cfg(unix)]
fn legacy_controller_alive(pid: u32) -> Result<bool, String> {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    let pid = i32::try_from(pid).map_err(|_| "invalid controller PID")?;
    if unsafe { kill(pid, 0) } == 0 {
        return Ok(true);
    }
    const ESRCH: i32 = 3;
    Ok(std::io::Error::last_os_error().raw_os_error() != Some(ESRCH))
}

#[cfg(windows)]
fn legacy_controller_alive(pid: u32) -> Result<bool, String> {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn WaitForSingleObject(handle: *mut c_void, timeout: u32) -> u32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    const SYNCHRONIZE: u32 = 0x0010_0000;
    const ERROR_INVALID_PARAMETER: i32 = 87;
    const WAIT_OBJECT_0: u32 = 0;
    let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return Ok(std::io::Error::last_os_error().raw_os_error() != Some(ERROR_INVALID_PARAMETER));
    }
    let status = unsafe { WaitForSingleObject(handle, 0) };
    unsafe { CloseHandle(handle) };
    Ok(status != WAIT_OBJECT_0)
}

pub(super) const OUTCOME_CLAIM_FILE: &str = "outcome-claim";
pub(super) const CANCEL_REQUESTED_FILE: &str = "cancel-requested";
pub(super) const CANCEL_PENDING_FILE: &str = "cancel-pending";
pub(super) const CANCEL_PROMOTING_FILE: &str = "cancel-promoting";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OutcomeClaim {
    Finish,
    Cancel,
}

impl OutcomeClaim {
    fn as_marker(self) -> &'static [u8] {
        match self {
            Self::Finish => b"finish\n",
            Self::Cancel => b"cancel\n",
        }
    }

    fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "finish" => Some(Self::Finish),
            "cancel" => Some(Self::Cancel),
            _ => None,
        }
    }
}

pub(super) fn read_outcome_claim(directory: &Path) -> Result<Option<OutcomeClaim>, String> {
    let path = directory.join(OUTCOME_CLAIM_FILE);
    let raw = match fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io(error)),
    };
    OutcomeClaim::parse(&raw)
        .map(Some)
        .ok_or_else(|| format!("invalid outcome-claim marker: {:?}", raw.trim()))
}

pub(super) fn publish_new_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let temp = path.with_extension(format!("{}.{seq}.tmp", std::process::id()));
    let published = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::hard_link(&temp, path)?;
        sync_parent(path)
    })();
    let _ = fs::remove_file(&temp);
    published
}

pub(super) fn claim_outcome(directory: &Path, claim: OutcomeClaim) -> Result<OutcomeClaim, String> {
    let path = directory.join(OUTCOME_CLAIM_FILE);
    match publish_new_file(&path, claim.as_marker()) {
        Ok(()) => Ok(claim),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let raw = fs::read_to_string(&path).map_err(io)?;
            OutcomeClaim::parse(&raw)
                .ok_or_else(|| format!("invalid outcome-claim marker: {:?}", raw.trim()))
        }
        Err(error) => Err(io(error)),
    }
}

pub(super) fn write_cancel_requested(directory: &Path) -> Result<(), String> {
    let path = directory.join(CANCEL_REQUESTED_FILE);
    match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(mut file) => file
            .write_all(b"requested\n")
            .and_then(|_| file.sync_all())
            .and_then(|_| sync_parent(&path))
            .map_err(io),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(io(error)),
    }
}

pub(super) fn parse_pending_cancel(raw: &str) -> Option<(String, u64)> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let nonce = value.get("nonce")?.as_str()?.to_owned();
    let grace_ms = value.get("grace_ms")?.as_u64()?;
    if nonce.is_empty() {
        return None;
    }
    Some((nonce, grace_ms))
}

fn restore_pending_without_overwrite(promoting: &Path, pending: &Path) {
    if fs::hard_link(promoting, pending).is_ok() {
        let _ = sync_parent(pending);
    }
    let _ = fs::remove_file(promoting);
    let _ = sync_parent(promoting);
}

fn promoted_cancel_matches_nonce(promoting: &Path, expected_nonce: &str) -> bool {
    fs::read_to_string(promoting)
        .ok()
        .and_then(|raw| parse_pending_cancel(&raw))
        .is_some_and(|(nonce, _)| nonce == expected_nonce)
}

pub(super) struct CancellationMonitor {
    finished: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl CancellationMonitor {
    pub(super) fn start(directory: &Path, cancelled: Arc<AtomicBool>) -> Self {
        let finished = Arc::new(AtomicBool::new(false));
        let stopped = finished.clone();
        let dir = directory.to_path_buf();
        let marker = dir.join(CANCEL_REQUESTED_FILE);
        let pending = dir.join(CANCEL_PENDING_FILE);
        let promoting = dir.join(CANCEL_PROMOTING_FILE);
        let thread = std::thread::spawn(move || {
            let mut pending_seen: Option<(String, Instant)> = None;
            while !stopped.load(Ordering::Relaxed) {
                if marker.exists()
                    || matches!(read_outcome_claim(&dir), Ok(Some(OutcomeClaim::Cancel)))
                {
                    cancelled.store(true, Ordering::Relaxed);
                    return;
                }
                match fs::read_to_string(&pending) {
                    Ok(raw) => {
                        if let Some((nonce, grace_ms)) = parse_pending_cancel(&raw) {
                            let seen_at = match &pending_seen {
                                Some((seen_nonce, instant)) if seen_nonce == &nonce => *instant,
                                _ => {
                                    let now = Instant::now();
                                    pending_seen = Some((nonce.clone(), now));
                                    now
                                }
                            };
                            if seen_at.elapsed() >= Duration::from_millis(grace_ms)
                                && fs::rename(&pending, &promoting).is_ok()
                            {
                                let _ = sync_parent(&promoting);
                                if !promoted_cancel_matches_nonce(&promoting, &nonce) {
                                    restore_pending_without_overwrite(&promoting, &pending);
                                    pending_seen = None;
                                    continue;
                                }
                                let claim = claim_outcome(&dir, OutcomeClaim::Cancel);
                                if claim.is_err() {
                                    restore_pending_without_overwrite(&promoting, &pending);
                                } else {
                                    let _ = fs::remove_file(&promoting);
                                    let _ = sync_parent(&promoting);
                                }
                                match claim {
                                    Ok(OutcomeClaim::Cancel) => {
                                        let _ = write_cancel_requested(&dir);
                                        cancelled.store(true, Ordering::Relaxed);
                                        return;
                                    }
                                    Ok(OutcomeClaim::Finish) => pending_seen = None,
                                    Err(_) => {}
                                }
                            }
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        pending_seen = None;
                    }
                    Err(_) => {}
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
        Self {
            finished,
            thread: Some(thread),
        }
    }
}
impl Drop for CancellationMonitor {
    fn drop(&mut self) {
        self.finished.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub(super) fn with_cleanup_git<T>(run: impl FnOnce() -> T) -> T {
    git::with_deadline(
        Instant::now(),
        Duration::from_secs(15),
        &Arc::new(AtomicBool::new(false)),
        run,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let unique = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "verity-locks-{}-{unique}-{label}",
                std::process::id()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn cancellation_monitor_observes_committed_outcome_claim_without_marker() {
        let dir = TempDir::new("outcome-claim-cancel");
        claim_outcome(&dir.0, OutcomeClaim::Cancel).unwrap();
        assert!(!dir.0.join(CANCEL_REQUESTED_FILE).exists());

        let cancelled = Arc::new(AtomicBool::new(false));
        let monitor = CancellationMonitor::start(&dir.0, cancelled.clone());
        let deadline = Instant::now() + Duration::from_secs(2);
        while !cancelled.load(Ordering::Relaxed) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(monitor);
        assert!(cancelled.load(Ordering::Relaxed));
    }

    #[test]
    fn restore_pending_does_not_overwrite_newer_pending_cancel() {
        let dir = TempDir::new("restore-no-overwrite");
        let promoting = dir.0.join(CANCEL_PROMOTING_FILE);
        let pending = dir.0.join(CANCEL_PENDING_FILE);
        publish_new_file(&promoting, br#"{"nonce":"old","grace_ms":50}"#).unwrap();
        publish_new_file(&pending, br#"{"nonce":"new","grace_ms":500}"#).unwrap();

        assert!(!promoted_cancel_matches_nonce(&promoting, "seen"));
        restore_pending_without_overwrite(&promoting, &pending);

        assert!(!promoting.exists());
        let raw = fs::read_to_string(&pending).unwrap();
        assert_eq!(parse_pending_cancel(&raw), Some(("new".into(), 500)));
    }
}
