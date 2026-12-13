mod mcp;

use std::env;
use std::path::{Path, PathBuf};
use std::process;
use verity_core::TaskId;
use verity_runtime::delegation::UnreadableTaskResult;
use verity_runtime::handoff::RunLog;
use verity_runtime::orchestrator::{approve_and_merge, handoff_to_json, load_handoff, MergeResult};

fn usage() {
    eprintln!("Verity {}\nCommands:\n  verity delegate <request-json|@request-file|->\n  verity results <repo>\n  verity review <repo> <task-id>\n  verity cancel <repo> <task-id>\n  verity cleanup <repo> <task-id> <expected-candidate>\n  verity merge <repo> <task-id> <target-ref> <approved-digest>\n  verity capabilities\n  verity schema\n  verity log <repo>\n  verity mcp", env!("CARGO_PKG_VERSION"));
}

const MAX_DELEGATE_INPUT_BYTES: usize = 4 * 1024 * 1024;

fn read_bounded_utf8(mut reader: impl std::io::Read, max_bytes: usize) -> Result<String, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > max_bytes {
        return Err(format!(
            "delegation request input exceeds maximum size of {max_bytes} bytes"
        ));
    }
    String::from_utf8(bytes)
        .map_err(|error| format!("delegation request is not valid UTF-8: {error}"))
}

fn fail(error: &str) -> ! {
    eprintln!("{error}");
    process::exit(1)
}

fn write_stdout_line(line: &str) {
    use std::io::Write;
    let mut stdout = std::io::stdout().lock();
    if let Err(error) = writeln!(stdout, "{line}").and_then(|()| stdout.flush()) {
        if error.kind() == std::io::ErrorKind::BrokenPipe {
            process::exit(0);
        }
        fail(&format!("stdout write failed: {error}"));
    }
}

fn serialize_result(
    result: &verity_core::delegation::DelegationResult,
    consumer_view: bool,
) -> String {
    if consumer_view {
        result.to_consumer_dto(None, Vec::new()).to_json()
    } else {
        result.to_json()
    }
}

pub(crate) fn cmd_results(
    repo: &Path,
    consumer_view: bool,
) -> Result<(String, Vec<UnreadableTaskResult>), String> {
    let (results, unreadable) = verity_runtime::delegation::list_results_with_errors(repo)?;
    let array_json = format!(
        "[{}]",
        results
            .iter()
            .map(|result| serialize_result(result, consumer_view))
            .collect::<Vec<_>>()
            .join(",")
    );
    Ok((array_json, unreadable))
}

pub(crate) fn cmd_review(repo: &Path, task: &str, consumer_view: bool) -> Result<String, String> {
    if let Some(result) = verity_runtime::delegation::try_load_result(repo, task)? {
        return Ok(serialize_result(&result, consumer_view));
    }
    let id = TaskId::parse(task).map_err(|e| e.to_string())?;
    load_handoff(repo, &id)
        .map(|record| handoff_to_json(&record))
        .map_err(|e| e.to_string())
}

pub(crate) fn cmd_cleanup(
    repo: &Path,
    task: &str,
    expected_candidate: &str,
    consumer_view: bool,
) -> Result<String, String> {
    verity_runtime::delegation::cleanup(repo, task, expected_candidate)
        .map(|result| serialize_result(&result, consumer_view))
}

pub(crate) fn cmd_cancel(repo: &Path, task: &str) -> Result<String, String> {
    verity_runtime::delegation::cancel(repo, task)?;
    Ok(serde_json::json!({"status": "cancellation_requested", "task_id": task}).to_string())
}

pub(crate) fn cmd_merge_approved(
    repo: &Path,
    task_id: &TaskId,
    target_ref: &str,
    approved_digest: &str,
) -> Result<(String, bool), String> {
    match approve_and_merge(repo, task_id, target_ref, approved_digest) {
        Ok(MergeResult::Merged {
            commit,
            already_merged,
        }) => Ok((
            serde_json::json!({
                "status": "merged",
                "commit": commit.as_str(),
                "already_merged": already_merged,
            })
            .to_string(),
            false,
        )),
        Ok(MergeResult::Conflict { conflicted_paths }) => {
            let paths: Vec<&str> = conflicted_paths.iter().map(|p| p.as_str()).collect();
            Ok((
                serde_json::json!({
                    "status": "conflict",
                    "paths": paths,
                })
                .to_string(),
                true,
            ))
        }
        Err(e) => Err(e.to_string()),
    }
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        usage();
        process::exit(2);
    }

    match args[0].as_str() {
        "mcp" => {
            if let Err(e) = mcp::run_mcp_stdio() {
                eprintln!("mcp error: {}", e);
                process::exit(1);
            }
        }
        "capabilities" => write_stdout_line(&verity_core::delegation::capabilities().to_string()),
        "schema" => write_stdout_line(&verity_core::delegation::request_schema().to_string()),
        "delegate" => {
            if args.len() != 2 {
                usage();
                process::exit(2);
            }
            let raw = if args[1] == "-" {
                read_bounded_utf8(std::io::stdin().lock(), MAX_DELEGATE_INPUT_BYTES)
                    .unwrap_or_else(|error| fail(&error))
            } else if let Some(path) = args[1].strip_prefix('@') {
                let file = std::fs::File::open(path)
                    .unwrap_or_else(|error| fail(&error.to_string()));
                read_bounded_utf8(file, MAX_DELEGATE_INPUT_BYTES)
                    .unwrap_or_else(|error| fail(&error))
            } else if args[1].len() > MAX_DELEGATE_INPUT_BYTES {
                fail(&format!(
                    "delegation request input exceeds maximum size of {MAX_DELEGATE_INPUT_BYTES} bytes"
                ))
            } else {
                args[1].clone()
            };
            let request = verity_core::delegation::DelegationRequest::from_json(&raw)
                .unwrap_or_else(|error| fail(&error));
            let options = verity_runtime::delegation::DelegateOptions::from_environment();
            let cancelled = options.cancelled.clone();
            ctrlc::set_handler(move || {
                cancelled.store(true, std::sync::atomic::Ordering::Relaxed)
            })
            .unwrap_or_else(|error| fail(&format!("cannot install native cancellation handler: {error}")));
            let result = verity_runtime::delegation::delegate_with_options(request, options)
                .unwrap_or_else(|error| fail(&error));
            write_stdout_line(&result.to_json());
            if result.lifecycle != verity_core::delegation::Lifecycle::Completed {
                process::exit(1);
            }
        }
        "results" | "delegation-results" => {
            if args.len() != 2 {
                usage();
                process::exit(2);
            }
            let (json, unreadable) =
                cmd_results(Path::new(&args[1]), false).unwrap_or_else(|error| fail(&error));
            for entry in unreadable {
                eprintln!(
                    "warning: unreadable delegation result '{}': {}",
                    entry.task_id, entry.error
                );
            }
            write_stdout_line(&json);
        }
        "cleanup" | "delegation-cleanup" => {
            if args.len() != 4 {
                usage();
                process::exit(2);
            }
            let json = cmd_cleanup(Path::new(&args[1]), &args[2], &args[3], false)
                .unwrap_or_else(|error| fail(&error));
            write_stdout_line(&json);
        }
        "cancel" | "delegation-cancel" => {
            if args.len() != 3 {
                usage();
                process::exit(2);
            }
            let json = cmd_cancel(Path::new(&args[1]), &args[2])
                .unwrap_or_else(|error| fail(&error));
            write_stdout_line(&json);
        }
        "spawn" | "run-readonly" => fail("legacy execution command retired; use verity delegate with an explicit provider, model and four-mode request"),
        "review" => {
            if args.len() != 3 {
                usage();
                process::exit(2);
            }
            let repo_dir = PathBuf::from(&args[1]);
            TaskId::parse(&args[2]).unwrap_or_else(|e| {
                eprintln!("invalid task id: {}", e);
                process::exit(2);
            });
            match cmd_review(&repo_dir, &args[2], false) {
                Ok(json) => write_stdout_line(&json),
                Err(e) => {
                    eprintln!("review failed: {}", e);
                    process::exit(1);
                }
            }
        }
        "merge" => {
            if args.len() == 5 {
                let repo = PathBuf::from(&args[1]);
                let task_id = TaskId::parse(&args[2]).unwrap_or_else(|e| {
                    eprintln!("invalid task id: {}", e);
                    process::exit(2);
                });
                match cmd_merge_approved(&repo, &task_id, &args[3], &args[4]) {
                    Ok((json, is_conflict)) => {
                        write_stdout_line(&json);
                        if is_conflict {
                            process::exit(1);
                        }
                    }
                    Err(e) => {
                        eprintln!("merge failed: {}", e);
                        process::exit(1);
                    }
                }
            } else {
                usage();
                process::exit(2);
            }
        }
        "log" => {
            if args.len() != 2 {
                usage();
                process::exit(2);
            }
            let repo = PathBuf::from(&args[1]);
            if !repo.is_dir() {
                eprintln!(
                    "log error: repository directory does not exist or is not a directory: {}",
                    repo.display()
                );
                process::exit(1);
            }
            match RunLog::open(&repo).and_then(|l| l.read_lines()) {
                Ok(lines) => {
                    for line in lines {
                        write_stdout_line(&line);
                    }
                }
                Err(e) => {
                    eprintln!("log error: {}", e);
                    process::exit(1);
                }
            }
        }
        _ => {
            usage();
            process::exit(2);
        }
    }
}
