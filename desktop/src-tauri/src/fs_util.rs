use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime};
use verity_core::json::JsonValue;

static ATOMIC_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
const STORE_LOCK_TIMEOUT: Duration = Duration::from_secs(10);
const STORE_LOCK_STALE_AGE: Duration = Duration::from_secs(30);
#[cfg(any(unix, windows))]
const STORE_LOCK_PID_GRACE: Duration = Duration::from_millis(100);

#[derive(Debug)]
pub(crate) enum JsonReadError {
    Io(io::Error),
    Parse(String),
}

impl JsonReadError {
    pub(crate) fn format(&self, path: &Path, label: &str) -> String {
        match self {
            Self::Io(e) => format!("failed to read {label} {}: {e}", path.display()),
            Self::Parse(e) => format!("failed to parse {label} {}: {e}", path.display()),
        }
    }
}

pub(crate) fn read_json_or_default_typed<T: serde::de::DeserializeOwned + Default>(
    path: &Path,
) -> Result<T, JsonReadError> {
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(T::default()),
        Err(e) => return Err(JsonReadError::Io(e)),
    };
    let text = std::str::from_utf8(&raw).map_err(|e| JsonReadError::Parse(e.to_string()))?;
    serde_json::from_str(text).map_err(|e| JsonReadError::Parse(e.to_string()))
}

pub(crate) fn read_json_or_default<T: serde::de::DeserializeOwned + Default>(
    path: &Path,
    label: &str,
) -> Result<T, String> {
    read_json_or_default_typed(path).map_err(|e| e.format(path, label))
}

pub(crate) fn opt_str(val: &JsonValue, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| val.get(k).and_then(JsonValue::as_str))
        .map(ToString::to_string)
}

pub(crate) fn opt_non_empty_str(val: &JsonValue, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| val.get(k).and_then(JsonValue::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn non_empty_env_str(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|v| !v.is_empty())
}

pub fn resolve_verity_home_from_env(
    verity_home: Option<&str>,
    home: Option<&str>,
    userprofile: Option<&str>,
    homedrive: Option<&str>,
    homepath: Option<&str>,
) -> PathBuf {
    if let Some(vh) = non_empty_env_str(verity_home) {
        return PathBuf::from(vh);
    }
    if let Some(dir) = non_empty_env_str(home).or_else(|| non_empty_env_str(userprofile)) {
        return PathBuf::from(dir).join(".verity");
    }
    if let (Some(drive), Some(path)) = (non_empty_env_str(homedrive), non_empty_env_str(homepath)) {
        return PathBuf::from(format!("{drive}{path}")).join(".verity");
    }
    PathBuf::from(".verity")
}

pub fn default_verity_home() -> PathBuf {
    let verity_home = env::var("VERITY_HOME").ok();
    let home = env::var("HOME").ok();
    let userprofile = env::var("USERPROFILE").ok();
    let homedrive = env::var("HOMEDRIVE").ok();
    let homepath = env::var("HOMEPATH").ok();
    resolve_verity_home_from_env(
        verity_home.as_deref(),
        home.as_deref(),
        userprofile.as_deref(),
        homedrive.as_deref(),
        homepath.as_deref(),
    )
}

pub fn atomic_write_bytes_with_tmp(
    path: &Path,
    tmp_path: &Path,
    bytes: &[u8],
    _owner_only_unix: bool,
) -> Result<(), String> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
    }

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    if _owner_only_unix {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let mut file = opts
        .open(tmp_path)
        .map_err(|e| format!("failed to create temp file {}: {e}", tmp_path.display()))?;

    let write_result = (|| -> Result<(), String> {
        file.write_all(bytes)
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("failed to write temp file {}: {e}", tmp_path.display()))?;
        drop(file);

        #[cfg(unix)]
        if _owner_only_unix {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(tmp_path, fs::Permissions::from_mode(0o600)).map_err(|e| {
                format!(
                    "failed to enforce 0o600 permissions on {}: {e}",
                    tmp_path.display()
                )
            })?;
        }

        fs::rename(tmp_path, path).map_err(|e| {
            format!(
                "failed to rename {} -> {}: {e}",
                tmp_path.display(),
                path.display()
            )
        })
    })();

    if write_result.is_err() {
        let _ = fs::remove_file(tmp_path);
    }
    write_result
}

pub fn atomic_write_bytes(path: &Path, bytes: &[u8], owner_only_unix: bool) -> Result<(), String> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid target filename: {}", path.display()))?;
    let seq = ATOMIC_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}.{seq}", std::process::id()));
    atomic_write_bytes_with_tmp(path, &tmp_path, bytes, owner_only_unix)
}

pub(crate) struct FileLockGuard {
    path: PathBuf,
}

impl Drop for FileLockGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(unix)]
fn process_is_alive(pid: u32) -> bool {
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }
    let Ok(pid) = i32::try_from(pid) else {
        return true;
    };
    if unsafe { kill(pid, 0) } == 0 {
        return true;
    }
    const ESRCH: i32 = 3;
    std::io::Error::last_os_error().raw_os_error() != Some(ESRCH)
}

#[cfg(windows)]
fn process_is_alive(pid: u32) -> bool {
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
        return std::io::Error::last_os_error().raw_os_error() != Some(ERROR_INVALID_PARAMETER);
    }
    let status = unsafe { WaitForSingleObject(handle, 0) };
    unsafe { CloseHandle(handle) };
    status != WAIT_OBJECT_0
}

fn store_lock_is_stale(lock_path: &Path) -> bool {
    let Ok(meta) = fs::metadata(lock_path) else {
        return false;
    };
    let age = meta
        .modified()
        .ok()
        .and_then(|mtime| SystemTime::now().duration_since(mtime).ok());
    if age.is_some_and(|d| d >= STORE_LOCK_STALE_AGE) {
        return true;
    }
    #[cfg(any(unix, windows))]
    if age.is_some_and(|d| d >= STORE_LOCK_PID_GRACE) {
        if let Ok(raw) = fs::read_to_string(lock_path) {
            if let Ok(pid) = raw.trim().parse::<u32>() {
                if pid > 0 && pid != std::process::id() && !process_is_alive(pid) {
                    return true;
                }
            }
        }
    }
    false
}

pub(crate) fn acquire_store_lock(store_path: &Path) -> Result<FileLockGuard, String> {
    let parent = store_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)
        .map_err(|e| format!("failed to create directory {}: {e}", parent.display()))?;
    let file_name = store_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| format!("invalid store filename: {}", store_path.display()))?;
    let lock_path = parent.join(format!(".{file_name}.lock"));

    let deadline = Instant::now() + STORE_LOCK_TIMEOUT;
    let mut sleep_ms = 5u64;
    loop {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(mut file) => {
                let _ = write!(file, "{}", std::process::id());
                return Ok(FileLockGuard { path: lock_path });
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                if store_lock_is_stale(&lock_path) {
                    let _ = fs::remove_file(&lock_path);
                    continue;
                }
                if Instant::now() >= deadline {
                    return Err(format!(
                        "timed out waiting for store lock {}",
                        lock_path.display()
                    ));
                }
                thread::sleep(Duration::from_millis(sleep_ms));
                sleep_ms = (sleep_ms * 2).min(50);
            }
            Err(e) => {
                return Err(format!(
                    "failed to acquire store lock {}: {e}",
                    lock_path.display()
                ));
            }
        }
    }
}

#[cfg(test)]
pub(crate) fn unique_temp_dir(label: &str) -> PathBuf {
    static TEMP_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = TEMP_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = env::temp_dir().join(format!(
        "verity-{label}-{}-{nanos}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_json_or_default_typed_distinguishes_io_and_parse_errors() {
        let dir = unique_temp_dir("json-typed");

        let missing: Vec<String> = read_json_or_default_typed(&dir.join("missing.json")).unwrap();
        assert!(missing.is_empty());

        let bad_utf8 = dir.join("bad-utf8.json");
        fs::write(&bad_utf8, [0xff, 0xfe, 0xfd]).unwrap();
        assert!(matches!(
            read_json_or_default_typed::<Vec<String>>(&bad_utf8),
            Err(JsonReadError::Parse(_))
        ));

        let bad_json = dir.join("bad.json");
        fs::write(&bad_json, b"{not json").unwrap();
        assert!(matches!(
            read_json_or_default_typed::<Vec<String>>(&bad_json),
            Err(JsonReadError::Parse(_))
        ));

        let is_dir = dir.join("subdir");
        fs::create_dir(&is_dir).unwrap();
        assert!(matches!(
            read_json_or_default_typed::<Vec<String>>(&is_dir),
            Err(JsonReadError::Io(_))
        ));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_verity_home_prefers_verity_home_then_home_then_windows_fallbacks() {
        assert_eq!(
            resolve_verity_home_from_env(
                Some("/custom/verity"),
                Some("/Users/alice"),
                Some("C:\\Users\\alice"),
                Some("C:"),
                Some("\\Users\\bob"),
            ),
            PathBuf::from("/custom/verity")
        );
        assert_eq!(
            resolve_verity_home_from_env(Some("  "), Some("/Users/alice"), None, None, None),
            PathBuf::from("/Users/alice").join(".verity")
        );
        assert_eq!(
            resolve_verity_home_from_env(None, None, Some("C:\\Users\\alice"), None, None),
            PathBuf::from("C:\\Users\\alice").join(".verity")
        );
        assert_eq!(
            resolve_verity_home_from_env(None, None, None, Some("C:"), Some("\\Users\\alice")),
            PathBuf::from("C:\\Users\\alice").join(".verity")
        );
        assert_eq!(
            resolve_verity_home_from_env(None, None, None, None, None),
            PathBuf::from(".verity")
        );
    }

    #[test]
    fn atomic_write_bytes_creates_file_enforces_owner_only_and_cleans_up_on_error() {
        let dir = unique_temp_dir("atomic");
        let target = dir.join("nested").join("secret.json");
        atomic_write_bytes(&target, b"{\"ok\":true}", true).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"{\"ok\":true}");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let blocking_dir = dir.join("is-a-dir");
        fs::create_dir_all(&blocking_dir).unwrap();
        let err = atomic_write_bytes(&blocking_dir, b"data", false).unwrap_err();
        assert!(!err.is_empty());
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temp file must be cleaned up on error"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
