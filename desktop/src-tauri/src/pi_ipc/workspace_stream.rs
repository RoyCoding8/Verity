use super::parsers::PiBootstrapData;
use crate::pi_session::{PiSessionSupervisor, PiUiEvent, ShutdownState};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};

pub(super) type WorkspaceEmitter = Arc<dyn Fn(serde_json::Value) + Send + Sync>;

#[derive(Default)]
pub(super) struct WorkspaceStream {
    pub(super) emit: Option<WorkspaceEmitter>,
    pub(super) generation: u64,
    pub(super) next_source: u64,
    pub(super) next_attempt: u64,
    pub(super) next_dialog: u64,
    pub(super) phase: WorkspacePhase,
    pub(super) confirmed: Option<PiBootstrapData>,
    pub(super) last_error: Option<String>,
    pub(super) active_source: Option<u64>,
    pending_bash: Option<WorkspaceEpoch>,
    pub(super) children: HashMap<u64, Weak<PiSessionSupervisor>>,
    pub(super) source_sessions: HashMap<u64, String>,
    pub(super) streaming_sources: HashSet<u64>,
    pub(super) staged_effects: Vec<(u64, PiUiEvent)>,
    pub(super) dialogs: HashMap<String, WorkspaceDialog>,
    pub(super) streaming: bool,
}

#[derive(Default)]
pub(super) enum WorkspacePhase {
    Connected,
    Switching {
        attempt: u64,
        after_source: u64,
    },
    #[default]
    Disconnected,
}

pub(super) struct WorkspaceDialog {
    pub(super) source: u64,
    pub(super) id: String,
    pub(super) attempt: Option<u64>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct WorkspaceEpoch {
    generation: u64,
    pub(super) source: u64,
}

pub(super) struct WorkspaceRequestOwner {
    pub(super) epoch: WorkspaceEpoch,
    pub(super) child: Arc<PiSessionSupervisor>,
}

fn format_process_exit_error(exit_code: Option<i32>, stderr_tail: Option<&str>) -> String {
    let base = match exit_code {
        Some(code) => format!("Pi process exited with status {code}"),
        None => "Pi process exited unexpectedly".to_string(),
    };
    match stderr_tail.map(str::trim).filter(|s| !s.is_empty()) {
        Some(tail) => format!("{base}: {tail}"),
        None => base,
    }
}

impl WorkspaceStream {
    pub(super) fn send(&self, kind: &str, payload: impl Serialize) {
        if let Some(emit) = &self.emit {
            emit(serde_json::json!({
                "kind": kind,
                "generation": self.generation.to_string(),
                "attempt": match self.phase {
                    WorkspacePhase::Switching { attempt, .. } => Some(attempt),
                    _ => None,
                },
                "payload": payload,
            }));
        }
    }

    pub(super) fn send_pi(&self, event: PiUiEvent, session_id: Option<&str>) {
        #[derive(Serialize)]
        struct PiEventEnvelope<'a> {
            kind: &'static str,
            generation: String,
            attempt: Option<u64>,
            #[serde(rename = "sessionId", skip_serializing_if = "Option::is_none")]
            session_id: Option<&'a str>,
            payload: serde_json::Value,
        }

        if let Some(emit) = &self.emit {
            let sid = session_id.map(str::trim).filter(|s| !s.is_empty());
            let mut payload = serde_json::to_value(event).unwrap_or(serde_json::Value::Null);
            if let Some(sid) = sid {
                if let Some(payload_obj) = payload.as_object_mut() {
                    payload_obj
                        .entry("sessionId".to_string())
                        .or_insert_with(|| serde_json::json!(sid));
                }
            }
            let envelope = serde_json::to_value(PiEventEnvelope {
                kind: "pi",
                generation: self.generation.to_string(),
                attempt: match self.phase {
                    WorkspacePhase::Switching { attempt, .. } => Some(attempt),
                    _ => None,
                },
                session_id: sid,
                payload,
            })
            .unwrap_or(serde_json::Value::Null);
            emit(envelope);
        }
    }

    pub(super) fn publish(&self) {
        let (phase, attempt) = match self.phase {
            WorkspacePhase::Connected => ("connected", None),
            WorkspacePhase::Switching { attempt, .. } => ("switching", Some(attempt)),
            WorkspacePhase::Disconnected => ("disconnected", None),
        };
        self.send(
            "workspace",
            serde_json::json!({
                "phase": phase,
                "attempt": attempt,
                "data": self.confirmed,
                "streaming": self.streaming,
                "error": self.last_error,
            }),
        );
    }

    pub(super) fn begin(&mut self) {
        self.next_attempt += 1;
        self.last_error = None;
        self.phase = WorkspacePhase::Switching {
            attempt: self.next_attempt,
            after_source: self.next_source,
        };
        self.publish();
    }

    pub(super) fn check(&self, expected: u64) -> Result<(), String> {
        if self.generation != expected {
            return Err("StaleGeneration".to_string());
        }
        Ok(())
    }

    pub(super) fn request_owner(
        &self,
        expected: u64,
    ) -> Result<Option<WorkspaceRequestOwner>, String> {
        self.check(expected)?;
        match self.phase {
            WorkspacePhase::Connected => Ok(self.active_source.and_then(|source| {
                let child = self.children.get(&source)?.upgrade()?;
                (child.shutdown_status() == ShutdownState::Running && child.is_alive()).then_some(
                    WorkspaceRequestOwner {
                        epoch: WorkspaceEpoch {
                            generation: self.generation,
                            source,
                        },
                        child,
                    },
                )
            })),
            WorkspacePhase::Switching { .. } => Err("Pi is switching workspaces.".into()),
            WorkspacePhase::Disconnected => Err("Reconnect Pi before retrying.".into()),
        }
    }

    pub(super) fn owns(&self, epoch: WorkspaceEpoch) -> bool {
        self.generation == epoch.generation && self.active_source == Some(epoch.source)
    }

    pub(super) fn promote(&mut self, source: u64) {
        self.generation += 1;
        self.active_source = Some(source);
        self.pending_bash = None;
    }

    pub(super) fn replace_active_source(&mut self, source: Option<u64>) {
        if self.active_source != source {
            self.active_source = source;
            if self.pending_bash.take().is_some() {
                self.send("bash_aborted", ());
            }
        }
    }

    pub(super) fn start_bash(
        &mut self,
        epoch: WorkspaceEpoch,
        command: &str,
    ) -> Result<(), String> {
        if !self.owns(epoch) {
            return Err("StaleGeneration".into());
        }
        if self.pending_bash.is_some() {
            return Err("Bash is already running.".into());
        }
        self.pending_bash = Some(epoch);
        self.send("bash_started", command);
        Ok(())
    }

    pub(super) fn finish_bash(
        &mut self,
        epoch: WorkspaceEpoch,
        command: String,
        result: &Result<serde_json::Value, String>,
    ) {
        if self.pending_bash != Some(epoch) {
            return;
        }
        self.pending_bash = None;
        match result {
            Ok(response) => self.send(
                "bash_finished",
                serde_json::json!({ "command": command, "response": response }),
            ),
            Err(_) => self.send("bash_aborted", ()),
        }
    }

    pub(super) fn bind_source_session(&mut self, source: u64, session_id: &str) {
        let trimmed = session_id.trim();
        if !trimmed.is_empty() {
            self.source_sessions.insert(source, trimmed.to_string());
        }
    }

    pub(super) fn close_source_dialogs(
        &mut self,
        source: u64,
        reason: &str,
        session_id: Option<&str>,
    ) {
        let mut closed_routes: Vec<String> = Vec::new();
        self.dialogs.retain(|route, dialog| {
            if dialog.source == source {
                closed_routes.push(route.clone());
                false
            } else {
                true
            }
        });
        for route in closed_routes {
            self.send_pi(
                PiUiEvent::ExtensionUiClosed {
                    id: route,
                    reason: Some(reason.to_string()),
                },
                session_id,
            );
        }
    }

    pub(super) fn prune_dead_children(&mut self) {
        self.children.retain(|_, child| child.upgrade().is_some());
        let mut dead_dialogs: Vec<(String, Option<String>)> = Vec::new();
        self.dialogs.retain(|route, dialog| {
            if self.children.contains_key(&dialog.source) {
                true
            } else {
                let sid = self.source_sessions.get(&dialog.source).cloned();
                dead_dialogs.push((route.clone(), sid));
                false
            }
        });
        for (route, sid) in dead_dialogs {
            self.send_pi(
                PiUiEvent::ExtensionUiClosed {
                    id: route,
                    reason: Some("process_exited".to_string()),
                },
                sid.as_deref(),
            );
        }
        self.source_sessions
            .retain(|source, _| self.children.contains_key(source));
        self.streaming_sources
            .retain(|source| self.children.contains_key(source));
        self.streaming = self
            .active_source
            .is_some_and(|source| self.streaming_sources.contains(&source));
    }

    pub(super) fn forward(&mut self, source: u64, mut event: PiUiEvent) {
        let active = self.active_source == Some(source);
        let pooled_background = !active && self.source_sessions.contains_key(&source);
        let attempt = match self.phase {
            WorkspacePhase::Switching {
                attempt,
                after_source,
            } if active || source > after_source => Some(attempt),
            WorkspacePhase::Switching { .. } => return,
            _ if !active && !pooled_background => return,
            _ => None,
        };
        if let PiUiEvent::ExtensionUiRequest { id, .. } = &mut event {
            self.next_dialog += 1;
            let route = format!("{source}:{}:{id}", self.next_dialog);
            self.dialogs.insert(
                route.clone(),
                WorkspaceDialog {
                    source,
                    id: std::mem::replace(id, route),
                    attempt,
                },
            );
        } else if attempt.is_some() {
            if !active && matches!(event, PiUiEvent::ExtensionUiEffect { .. }) {
                self.staged_effects.push((source, event));
            }
            return;
        }

        let session_id = self.source_sessions.get(&source).cloned().or_else(|| {
            active
                .then(|| {
                    self.confirmed
                        .as_ref()
                        .map(|data| data.active_session_id.clone())
                })
                .flatten()
                .filter(|id| !id.is_empty())
        });

        match &event {
            PiUiEvent::AgentStart { .. } | PiUiEvent::TurnStart { .. } => {
                self.streaming_sources.insert(source);
                if active {
                    self.streaming = true;
                }
            }
            PiUiEvent::AgentSettled { .. } | PiUiEvent::Error { .. } => {
                self.streaming_sources.remove(&source);
                if active {
                    self.streaming = false;
                }
            }
            PiUiEvent::ProcessExited {
                exit_code,
                stderr_tail,
            } => {
                self.close_source_dialogs(source, "process_exited", session_id.as_deref());
                self.streaming_sources.remove(&source);
                self.source_sessions.remove(&source);
                self.children.remove(&source);
                if active {
                    self.streaming = false;
                    self.replace_active_source(None);
                    self.phase = WorkspacePhase::Disconnected;
                    self.last_error = Some(format_process_exit_error(
                        *exit_code,
                        stderr_tail.as_deref(),
                    ));
                    self.publish();
                }
            }
            _ => {}
        }
        self.send_pi(event, session_id.as_deref());
    }
}
