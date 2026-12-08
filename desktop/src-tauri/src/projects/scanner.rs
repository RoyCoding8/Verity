use super::registry::{non_empty_env, normalize_project_path, PiSessionSummary};
use crate::fs_util::opt_non_empty_str;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use verity_core::json::{parse_json, JsonValue};

pub fn encode_pi_session_dir_name(cwd: &Path) -> String {
    let raw = cwd.to_string_lossy();
    let (path, prefix) = if let Some(path) = raw.strip_prefix(r"\\?\UNC\") {
        (path, "-")
    } else {
        let path = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
        (path.strip_prefix(['/', '\\']).unwrap_or(path), "")
    };
    let replaced: String = path
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' => '-',
            other => other,
        })
        .collect();
    format!("--{prefix}{replaced}--")
}

pub fn default_pi_sessions_root() -> Option<PathBuf> {
    if let Some(agent_dir) = non_empty_env("PI_CODING_AGENT_DIR") {
        return Some(PathBuf::from(agent_dir).join("sessions"));
    }
    non_empty_env("HOME")
        .or_else(|| non_empty_env("USERPROFILE"))
        .map(|home| {
            PathBuf::from(home)
                .join(".pi")
                .join("agent")
                .join("sessions")
        })
}

pub fn scan_project_sessions_with_archived(
    project_id: &str,
    project_cwd: &Path,
    archived_ids: &HashSet<String>,
) -> Vec<PiSessionSummary> {
    let global_root = default_pi_sessions_root();
    scan_project_sessions_with_root_and_archived(
        project_id,
        project_cwd,
        global_root.as_deref(),
        archived_ids,
    )
}

fn scan_sessions_in_dir(
    dir: &Path,
    project_id: &str,
    canonical_cwd: &Path,
    require_cwd_match: bool,
    archived_ids: &HashSet<String>,
    seen_files: &mut HashSet<PathBuf>,
    sessions: &mut Vec<PiSessionSummary>,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let file_path = entry.path();
        if !file_path.is_file() {
            continue;
        }
        if !file_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"))
        {
            continue;
        }
        let norm_file = normalize_project_path(&file_path);
        if !seen_files.insert(norm_file) {
            continue;
        }
        if let Some(mut summary) =
            parse_jsonl_session_file(&file_path, project_id, canonical_cwd, require_cwd_match)
        {
            summary.archived = archived_ids.contains(&summary.id);
            sessions.push(summary);
        }
    }
}

pub fn scan_project_sessions_with_root_and_archived(
    project_id: &str,
    project_cwd: &Path,
    pi_sessions_root: Option<&Path>,
    archived_ids: &HashSet<String>,
) -> Vec<PiSessionSummary> {
    let canonical_cwd = normalize_project_path(project_cwd);
    let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
    let mut seen_files: HashSet<PathBuf> = HashSet::new();
    let mut sessions = Vec::new();

    let project_local = canonical_cwd.join(".pi").join("sessions");
    if project_local.is_dir() {
        let canonical_local = normalize_project_path(&project_local);
        if seen_dirs.insert(canonical_local.clone()) {
            scan_sessions_in_dir(
                &canonical_local,
                project_id,
                &canonical_cwd,
                false,
                archived_ids,
                &mut seen_files,
                &mut sessions,
            );
        }
    }

    if let Some(root) = pi_sessions_root.filter(|r| r.is_dir()) {
        for cwd in [canonical_cwd.as_path(), project_cwd] {
            let encoded_dir = root.join(encode_pi_session_dir_name(cwd));
            if encoded_dir.is_dir() && seen_dirs.insert(normalize_project_path(&encoded_dir)) {
                scan_sessions_in_dir(
                    &encoded_dir,
                    project_id,
                    &canonical_cwd,
                    true,
                    archived_ids,
                    &mut seen_files,
                    &mut sessions,
                );
            }
        }
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() && seen_dirs.insert(normalize_project_path(&path)) {
                    scan_sessions_in_dir(
                        &path,
                        project_id,
                        &canonical_cwd,
                        true,
                        archived_ids,
                        &mut seen_files,
                        &mut sessions,
                    );
                }
            }
        }
    }

    sessions.sort_by(|a, b| {
        updated_at_sort_key(&b.updated_at)
            .cmp(&updated_at_sort_key(&a.updated_at))
            .then_with(|| b.path.cmp(&a.path))
    });
    sessions
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let d = u64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn parse_iso8601_epoch_ms(s: &str) -> Option<i128> {
    let bytes = s.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let rest = s.get(10..)?;
    if rest.is_empty() {
        return Some(i128::from(days) * 86_400_000);
    }
    let sep = *rest.as_bytes().first()?;
    if sep != b'T' && sep != b't' && sep != b' ' {
        return None;
    }
    let time_part = &rest[1..];
    if time_part.len() < 8 || time_part.as_bytes()[2] != b':' || time_part.as_bytes()[5] != b':' {
        return None;
    }
    let hour: i64 = time_part.get(0..2)?.parse().ok()?;
    let minute: i64 = time_part.get(3..5)?.parse().ok()?;
    let second: i64 = time_part.get(6..8)?.parse().ok()?;
    if !(0..=23).contains(&hour) || !(0..=59).contains(&minute) || !(0..=60).contains(&second) {
        return None;
    }
    let mut tail = &time_part[8..];
    let mut millis: i64 = 0;
    if let Some(after_dot) = tail.strip_prefix('.') {
        let digits_len = after_dot.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits_len == 0 {
            return None;
        }
        let frac = &after_dot[..digits_len];
        let mut scale = 100i64;
        for b in frac.bytes().take(3) {
            millis += i64::from(b - b'0') * scale;
            scale /= 10;
        }
        tail = &after_dot[digits_len..];
    }
    let tz_offset_secs: i64 = if tail.is_empty() || tail == "Z" || tail == "z" {
        0
    } else if tail.starts_with('+') || tail.starts_with('-') {
        let sign: i64 = if tail.starts_with('-') { -1 } else { 1 };
        let tz = &tail[1..];
        let (tz_h, tz_m) = if tz.len() == 5 && tz.as_bytes()[2] == b':' {
            (
                tz.get(0..2)?.parse::<i64>().ok()?,
                tz.get(3..5)?.parse::<i64>().ok()?,
            )
        } else if tz.len() == 4 {
            (
                tz.get(0..2)?.parse::<i64>().ok()?,
                tz.get(2..4)?.parse::<i64>().ok()?,
            )
        } else {
            return None;
        };
        if !(0..=23).contains(&tz_h) || !(0..=59).contains(&tz_m) {
            return None;
        }
        sign * (tz_h * 3_600 + tz_m * 60)
    } else {
        return None;
    };
    let total_secs = i128::from(days) * 86_400
        + i128::from(hour) * 3_600
        + i128::from(minute) * 60
        + i128::from(second)
        - i128::from(tz_offset_secs);
    Some(total_secs * 1_000 + i128::from(millis))
}

pub(super) fn updated_at_sort_key(raw: &str) -> (u8, i128, &str) {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("just now") {
        return (2, i128::MAX, trimmed);
    }
    if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        if let Ok(val) = trimmed.parse::<i128>() {
            let epoch_ms = if val <= 99_999_999_999 {
                val * 1_000
            } else {
                val
            };
            return (1, epoch_ms, trimmed);
        }
    }
    if let Some(epoch_ms) = parse_iso8601_epoch_ms(trimmed) {
        return (1, epoch_ms, trimmed);
    }
    (0, 0, trimmed)
}

fn file_mtime_string(path: &Path) -> String {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs().to_string())
        .unwrap_or_else(|| "0".to_string())
}

fn read_lossy_line(reader: &mut BufReader<File>, buf: &mut Vec<u8>) -> Option<String> {
    buf.clear();
    match reader.read_until(b'\n', buf) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(String::from_utf8_lossy(buf).into_owned()),
    }
}

pub fn parse_jsonl_session_file(
    file_path: &Path,
    project_id: &str,
    expected_cwd: &Path,
    require_cwd_match: bool,
) -> Option<PiSessionSummary> {
    let file = File::open(file_path).ok()?;
    let mut reader = BufReader::new(file);
    let mut line_buf = Vec::new();

    let header_line = loop {
        let line = read_lossy_line(&mut reader, &mut line_buf)?;
        if !line.trim().is_empty() {
            break line;
        }
    };
    let header = parse_json(&header_line).ok()?;

    match opt_non_empty_str(&header, &["cwd"]) {
        Some(cwd) if normalize_project_path(Path::new(&cwd)) != expected_cwd => return None,
        None if require_cwd_match => return None,
        _ => {}
    }

    let file_stem = file_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("session")
        .to_string();

    let id = opt_non_empty_str(&header, &["id", "sessionId", "session_id"])
        .unwrap_or_else(|| file_stem.clone());
    let mut name = opt_non_empty_str(&header, &["name", "sessionName", "session_name", "title"]);
    let mut updated_at = opt_non_empty_str(&header, &["timestamp", "updatedAt", "updated_at"])
        .unwrap_or_else(|| file_mtime_string(file_path));
    let parent_session_id = opt_non_empty_str(
        &header,
        &["parentSession", "parentSessionId", "parent_session_id"],
    );

    let mut message_count: usize = 0;
    while let Some(line) = read_lossy_line(&mut reader, &mut line_buf) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = parse_json(trimmed) else {
            continue;
        };
        let entry_type = entry.get("type").and_then(JsonValue::as_str);
        match entry_type {
            Some("message") => {
                message_count += 1;
            }
            Some("session_info") => {
                if let Some(n) = opt_non_empty_str(&entry, &["name", "sessionName", "title"]) {
                    name = Some(n);
                }
            }
            _ => {
                if entry.get("role").and_then(JsonValue::as_str).is_some() {
                    message_count += 1;
                }
            }
        }
        if let Some(ts) = opt_non_empty_str(&entry, &["timestamp"]) {
            updated_at = ts;
        }
    }

    Some(PiSessionSummary {
        id,
        project_id: project_id.to_string(),
        name: name.unwrap_or(file_stem),
        path: file_path.to_string_lossy().to_string(),
        updated_at,
        message_count,
        parent_session_id,
        archived: false,
    })
}

pub fn merge_live_sessions_and_disk(
    disk_sessions: Vec<PiSessionSummary>,
    live_sessions: Vec<PiSessionSummary>,
) -> Vec<PiSessionSummary> {
    if live_sessions.is_empty() {
        return disk_sessions;
    }
    let mut merged = Vec::with_capacity(live_sessions.len() + disk_sessions.len());
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut seen_paths: HashSet<PathBuf> = HashSet::new();

    for live in live_sessions {
        let live_path_norm =
            (!live.path.trim().is_empty()).then(|| normalize_project_path(Path::new(&live.path)));
        let dup_id = !live.id.is_empty() && seen_ids.contains(&live.id);
        let dup_path = live_path_norm
            .as_ref()
            .is_some_and(|lp| seen_paths.contains(lp));
        if dup_id || dup_path {
            continue;
        }
        if !live.id.is_empty() {
            seen_ids.insert(live.id.clone());
        }
        if let Some(lp) = live_path_norm {
            seen_paths.insert(lp);
        }
        merged.push(live);
    }

    for s in disk_sessions {
        let same_id = !s.id.is_empty() && seen_ids.contains(&s.id);
        let same_path = !s.path.trim().is_empty()
            && seen_paths.contains(&normalize_project_path(Path::new(&s.path)));
        if !same_id && !same_path {
            merged.push(s);
        }
    }
    merged
}

pub fn merge_live_and_disk_sessions(
    disk_sessions: Vec<PiSessionSummary>,
    live_session: Option<PiSessionSummary>,
) -> Vec<PiSessionSummary> {
    merge_live_sessions_and_disk(disk_sessions, live_session.into_iter().collect())
}
