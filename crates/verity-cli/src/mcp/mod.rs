mod protocol;

use protocol::{handle_mcp_envelope, jsonrpc_error};
use std::collections::BTreeMap;
use std::io::{self, BufRead, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use verity_core::json::{parse_json, JsonValue};
use verity_core::mcp::{parse_mcp_envelope, validate_jsonrpc_id, McpEnvelope};
use verity_runtime::process::join_until;

fn prune_finished_delegates(delegates: &mut Vec<JoinHandle<()>>) {
    let mut i = 0;
    while i < delegates.len() {
        if delegates[i].is_finished() {
            let handle = delegates.swap_remove(i);
            let _ = handle.join();
        } else {
            i += 1;
        }
    }
}

const MAX_CONCURRENT_DELEGATES: usize = 8;

type ActiveTasks = Arc<Mutex<BTreeMap<String, Arc<AtomicBool>>>>;

struct ActiveTaskGuard {
    tasks: ActiveTasks,
    id: String,
}

impl Drop for ActiveTaskGuard {
    fn drop(&mut self) {
        let mut tasks = self.tasks.lock().unwrap_or_else(|error| error.into_inner());
        tasks.remove(&self.id);
    }
}

fn cancel_active(tasks: &ActiveTasks) {
    let tasks = tasks.lock().unwrap_or_else(|error| error.into_inner());
    for token in tasks.values() {
        token.store(true, Ordering::Relaxed);
    }
}

enum StdioEvent {
    Input(io::Result<String>),
    Eof,
    Shutdown,
    OutputError(io::Error),
}

pub fn run_mcp_stdio() -> io::Result<()> {
    let stdout = Arc::new(Mutex::new(io::stdout()));
    let active = ActiveTasks::default();
    let shutdown = Arc::new(AtomicBool::new(false));
    let (events, incoming) = mpsc::sync_channel(4);
    let signal_tasks = active.clone();
    let signal_events = events.clone();
    let signal_shutdown = shutdown.clone();
    ctrlc::set_handler(move || {
        signal_shutdown.store(true, Ordering::Relaxed);
        cancel_active(&signal_tasks);
        let _ = signal_events.try_send(StdioEvent::Shutdown);
    })
    .map_err(io::Error::other)?;
    let write = move |response: &str| -> io::Result<()> {
        let mut output = stdout
            .lock()
            .map_err(|_| io::Error::other("MCP output lock poisoned"))?;
        output.write_all(response.as_bytes())?;
        output.flush()
    };
    let input = events.clone();
    std::thread::Builder::new().spawn(move || {
        for line in io::stdin().lock().lines() {
            let failed = line.is_err();
            if input.send(StdioEvent::Input(line)).is_err() || failed {
                return;
            }
        }
        let _ = input.send(StdioEvent::Eof);
    })?;
    serve_mcp(
        incoming,
        events,
        &active,
        &shutdown,
        write,
        handle_mcp_envelope,
    )
}

fn take_output_error(output_error: &Mutex<Option<io::Error>>) -> Option<io::Error> {
    output_error
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
}

fn serve_mcp(
    incoming: mpsc::Receiver<StdioEvent>,
    events: mpsc::SyncSender<StdioEvent>,
    active: &ActiveTasks,
    shutdown: &AtomicBool,
    write: impl Fn(&str) -> io::Result<()> + Clone + Send + 'static,
    handle: impl Fn(&JsonValue, McpEnvelope<'_>, Option<Arc<AtomicBool>>) -> Option<String>
        + Clone
        + Send
        + 'static,
) -> io::Result<()> {
    let mut delegates: Vec<JoinHandle<()>> = vec![];
    let output_failed = Arc::new(AtomicBool::new(false));
    let output_error: Arc<Mutex<Option<io::Error>>> = Arc::new(Mutex::new(None));
    let result = monitor_mcp(
        &incoming,
        &events,
        active,
        shutdown,
        &output_failed,
        &output_error,
        &write,
        &handle,
        &mut delegates,
    );
    drop(incoming);
    cancel_active(active);
    let until = Instant::now() + Duration::from_secs(20);
    let mut cleanup = Ok(());
    for delegate in delegates {
        cleanup = cleanup.and(join_until(delegate, until));
    }
    let result = result.and_then(|()| {
        if let Some(error) = take_output_error(&output_error) {
            Err(error)
        } else {
            Ok(())
        }
    });
    result.and(cleanup)
}

#[allow(clippy::too_many_arguments)]
fn monitor_mcp(
    incoming: &mpsc::Receiver<StdioEvent>,
    events: &mpsc::SyncSender<StdioEvent>,
    active: &ActiveTasks,
    shutdown: &AtomicBool,
    output_failed: &Arc<AtomicBool>,
    output_error: &Arc<Mutex<Option<io::Error>>>,
    write: &(impl Fn(&str) -> io::Result<()> + Clone + Send + 'static),
    handle: &(impl Fn(&JsonValue, McpEnvelope<'_>, Option<Arc<AtomicBool>>) -> Option<String>
          + Clone
          + Send
          + 'static),
    delegates: &mut Vec<JoinHandle<()>>,
) -> io::Result<()> {
    while let Ok(event) = incoming.recv() {
        let line = match event {
            StdioEvent::OutputError(error) => return Err(error),
            StdioEvent::Input(line) => {
                if output_failed.load(Ordering::Relaxed) {
                    if let Some(error) = take_output_error(output_error) {
                        return Err(error);
                    }
                    return Err(io::Error::other("MCP output failed"));
                }
                if shutdown.load(Ordering::Relaxed) {
                    break;
                }
                line?
            }
            StdioEvent::Eof | StdioEvent::Shutdown => break,
        };
        prune_finished_delegates(delegates);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req = match parse_json(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err_resp = jsonrpc_error("null", -32700, &e.to_string());
                write(&err_resp)?;
                continue;
            }
        };

        let envelope = match parse_mcp_envelope(&req) {
            Ok(env) => env,
            Err(err) => {
                write(&jsonrpc_error("null", err.code, err.message))?;
                continue;
            }
        };

        if envelope.method == "notifications/cancelled" {
            if let Some(id) = req
                .get("params")
                .and_then(|params| params.get("requestId"))
                .and_then(|raw_id| validate_jsonrpc_id(raw_id).ok())
            {
                if let Some(token) = active
                    .lock()
                    .map_err(|_| io::Error::other("MCP task lock poisoned"))?
                    .get(&id)
                {
                    token.store(true, Ordering::Relaxed);
                }
            }
            continue;
        }

        if envelope.method == "tools/call"
            && req
                .get("params")
                .and_then(|params| params.get("name"))
                .and_then(JsonValue::as_str)
                == Some("verity_delegate")
        {
            if let Some(id) = envelope.id {
                let token = Arc::new(AtomicBool::new(false));
                enum SlotError {
                    Duplicate,
                    CapacityExceeded,
                }
                let slot = {
                    let mut tasks = active
                        .lock()
                        .map_err(|_| io::Error::other("MCP task lock poisoned"))?;
                    if tasks.contains_key(&id) {
                        Err(SlotError::Duplicate)
                    } else if tasks.len() >= MAX_CONCURRENT_DELEGATES {
                        Err(SlotError::CapacityExceeded)
                    } else {
                        tasks.insert(id.clone(), token.clone());
                        Ok(())
                    }
                };
                match slot {
                    Ok(()) => {}
                    Err(SlotError::Duplicate) => {
                        write(&jsonrpc_error(&id, -32600, "request id is already active"))?;
                        continue;
                    }
                    Err(SlotError::CapacityExceeded) => {
                        write(&jsonrpc_error(
                            &id,
                            -32000,
                            "too many concurrent verity_delegate requests (limit 8)",
                        ))?;
                        continue;
                    }
                }
                let write = write.clone();
                let handle = handle.clone();
                let events = events.clone();
                let tasks = active.clone();
                let output_failed = output_failed.clone();
                let output_error = output_error.clone();
                delegates.push(std::thread::spawn(move || {
                    let _guard = ActiveTaskGuard {
                        tasks: tasks.clone(),
                        id: id.clone(),
                    };
                    let delegate_envelope = McpEnvelope {
                        method: "tools/call",
                        id: Some(id),
                    };
                    let result = handle(&req, delegate_envelope, Some(token))
                        .map_or(Ok(()), |response| write(&response));
                    drop(_guard);
                    if let Err(error) = result {
                        cancel_active(&tasks);
                        output_failed.store(true, Ordering::Relaxed);
                        if let Err(mpsc::TrySendError::Full(StdioEvent::OutputError(error))) =
                            events.try_send(StdioEvent::OutputError(error))
                        {
                            let mut slot = output_error
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            if slot.is_none() {
                                *slot = Some(error);
                            }
                        }
                    }
                }));
                continue;
            }
        }

        if let Some(response) = handle(&req, envelope, None) {
            write(&response)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delegate_request(id: u32) -> StdioEvent {
        StdioEvent::Input(Ok(format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"verity_delegate"}}}}"#
        )))
    }

    #[derive(Clone, Copy)]
    enum CancelTrigger {
        StdinError,
        StdoutError,
        Shutdown,
    }

    fn cancel_trigger_stops_active_delegate(trigger: CancelTrigger) {
        let (events, incoming) = mpsc::sync_channel(4);
        let worker_events = events.clone();
        let (started, started_rx) = mpsc::channel();
        let (finished, finished_rx) = mpsc::channel();
        let (done, done_rx) = mpsc::channel();
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shutdown = shutdown.clone();
        let fail_stdout = !matches!(trigger, CancelTrigger::Shutdown);
        std::thread::spawn(move || {
            let result = serve_mcp(
                incoming,
                worker_events,
                &ActiveTasks::default(),
                &server_shutdown,
                move |_| {
                    if fail_stdout {
                        Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdout failed"))
                    } else {
                        Ok(())
                    }
                },
                move |_, envelope, token| {
                    if envelope.id.as_deref() != Some("1") {
                        return Some("response".into());
                    }
                    started.send(()).unwrap();
                    let until = Instant::now() + Duration::from_secs(8);
                    let token = token.unwrap();
                    while !token.load(Ordering::Relaxed) {
                        if Instant::now() >= until {
                            return None;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    finished.send(()).unwrap();
                    None
                },
            );
            let _ = done.send(result);
        });
        events.send(delegate_request(1)).unwrap();
        started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let expected_err = match trigger {
            CancelTrigger::StdinError => {
                events
                    .send(StdioEvent::Input(Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "stdin failed",
                    ))))
                    .unwrap();
                Some(io::ErrorKind::InvalidData)
            }
            CancelTrigger::StdoutError => {
                events.send(delegate_request(2)).unwrap();
                Some(io::ErrorKind::BrokenPipe)
            }
            CancelTrigger::Shutdown => {
                shutdown.store(true, Ordering::Relaxed);
                events.send(StdioEvent::Shutdown).unwrap();
                None
            }
        };
        let result = done_rx.recv_timeout(Duration::from_secs(4)).unwrap();
        match expected_err {
            Some(kind) => assert_eq!(result.unwrap_err().kind(), kind),
            None => result.expect("shutdown should exit cleanly"),
        }
        finished_rx
            .try_recv()
            .expect("server returned before the active delegate stopped");
    }

    #[test]
    fn stdio_and_shutdown_triggers_cancel_active_delegate() {
        for trigger in [
            CancelTrigger::StdinError,
            CancelTrigger::StdoutError,
            CancelTrigger::Shutdown,
        ] {
            cancel_trigger_stops_active_delegate(trigger);
        }
    }

    #[test]
    fn panicking_delegate_releases_active_request_id() {
        let active = ActiveTasks::default();
        let (events, incoming) = mpsc::sync_channel(4);
        let worker_events = events.clone();
        let server_active = active.clone();
        let (done, done_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = serve_mcp(
                incoming,
                worker_events,
                &server_active,
                &AtomicBool::new(false),
                |_| Ok(()),
                |_, _, _| panic!("simulated worker panic"),
            );
            let _ = done.send(result);
        });
        events.send(delegate_request(7)).unwrap();
        events.send(StdioEvent::Eof).unwrap();
        let _ = done_rx.recv_timeout(Duration::from_secs(4)).unwrap();
        assert!(active.lock().unwrap().is_empty());
    }

    #[test]
    fn concurrent_delegate_cap_rejects_excess_and_output_error_never_blocks_on_full_channel() {
        let (events, incoming) = mpsc::sync_channel(16);
        let worker_events = events.clone();
        let (started_tx, started_rx) = mpsc::channel();
        let (written_tx, written_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let shutdown = Arc::new(AtomicBool::new(false));
        let server_shutdown = shutdown.clone();
        std::thread::spawn(move || {
            let result = serve_mcp(
                incoming,
                worker_events,
                &ActiveTasks::default(),
                &server_shutdown,
                move |resp| {
                    let _ = written_tx.send(resp.to_string());
                    Ok(())
                },
                move |_, _, token| {
                    let _ = started_tx.send(());
                    let token = token.unwrap();
                    let until = Instant::now() + Duration::from_secs(5);
                    while !token.load(Ordering::Relaxed) && Instant::now() < until {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    None
                },
            );
            let _ = done_tx.send(result);
        });
        for id in 1..=(MAX_CONCURRENT_DELEGATES as u32) {
            events.send(delegate_request(id)).unwrap();
        }
        for _ in 0..MAX_CONCURRENT_DELEGATES {
            started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        }
        events
            .send(delegate_request((MAX_CONCURRENT_DELEGATES + 1) as u32))
            .unwrap();
        let rejected = written_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(rejected.contains("-32000"), "{rejected}");
        assert!(rejected.contains("too many concurrent"), "{rejected}");
        shutdown.store(true, Ordering::Relaxed);
        events.send(StdioEvent::Shutdown).unwrap();
        done_rx
            .recv_timeout(Duration::from_secs(4))
            .unwrap()
            .unwrap();

        let (events, incoming) = mpsc::sync_channel(1);
        let worker_events = events.clone();
        let (done_tx, done_rx) = mpsc::channel();
        let (failing_tx, failing_rx) = mpsc::channel();
        std::thread::spawn(move || {
            let result = serve_mcp(
                incoming,
                worker_events,
                &ActiveTasks::default(),
                &AtomicBool::new(false),
                |_| Err(io::Error::new(io::ErrorKind::BrokenPipe, "stdout full")),
                move |_, _, _| {
                    let _ = failing_tx.send(());
                    std::thread::sleep(Duration::from_millis(50));
                    Some("payload".into())
                },
            );
            let _ = done_tx.send(result);
        });
        events.send(delegate_request(1)).unwrap();
        failing_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let _ = events.try_send(StdioEvent::Input(Ok(" ".into())));
        let _ = events.try_send(StdioEvent::Eof);
        let err = done_rx
            .recv_timeout(Duration::from_secs(4))
            .unwrap()
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    }
}
