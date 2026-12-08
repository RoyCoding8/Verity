use std::fmt;

#[cfg(verus_only)]
use self::proof::{deferred, queue, rollback_law, transition_law};
#[cfg(verus_only)]
use vstd::prelude::*;
#[cfg(verus_only)]
pub(crate) mod proof;

#[cfg_attr(verus_only, verus_verify)]
pub const MAX_PENDING_QUEUE: u16 = u16::MAX;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionActivity {
    Idle,
    Streaming {
        pending_queue: u16,
        reload_deferred: bool,
    },
    Compacting,
    SwitchingSession,
}

impl SessionActivity {
    #[cfg_attr(verus_only, verus_spec(result => ensures result == (*self is Idle), no_unwind))]
    pub fn is_idle(&self) -> bool {
        matches!(self, Self::Idle)
    }

    #[cfg_attr(verus_only, verus_spec(result => ensures result == (*self is Streaming), no_unwind))]
    pub fn is_streaming(&self) -> bool {
        matches!(self, Self::Streaming { .. })
    }

    #[cfg_attr(verus_only, verus_spec(result => ensures result == queue(*self), no_unwind))]
    pub fn pending_queue(&self) -> u16 {
        match *self {
            Self::Streaming { pending_queue, .. } => pending_queue,
            Self::Idle | Self::Compacting | Self::SwitchingSession => 0,
        }
    }

    #[cfg_attr(verus_only, verus_spec(result => ensures result == deferred(*self), no_unwind))]
    pub fn reload_deferred(&self) -> bool {
        match *self {
            Self::Streaming {
                reload_deferred, ..
            } => reload_deferred,
            Self::Idle | Self::Compacting | Self::SwitchingSession => false,
        }
    }
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionCommand {
    SendPrompt,
    Steer,
    FollowUp,
    ClearQueue,
    Compact,
    SwitchSession,
    NewSession,
    Fork,
    CloneSession,
    RequestProviderReload,
    AgentSettled,
    FinishCompacting,
    FinishSwitch,
    Abort,
    ProcessExited,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionError {
    NotIdle,
    NotStreaming,
    NotCompacting,
    NotSwitching,
    QueueFull,
    Busy,
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SessionError::NotIdle => write!(f, "command requires an idle session"),
            SessionError::NotStreaming => write!(f, "command requires an active streaming turn"),
            SessionError::NotCompacting => write!(f, "session is not currently compacting"),
            SessionError::NotSwitching => write!(f, "session is not currently switching"),
            SessionError::QueueFull => write!(f, "pending steer/follow-up queue is full"),
            SessionError::Busy => write!(f, "session is busy and cannot reload providers now"),
        }
    }
}

impl std::error::Error for SessionError {}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionTransition {
    pub activity: SessionActivity,
    pub run_provider_reload: bool,
}

#[cfg_attr(verus_only, verus_spec(result =>
    ensures transition_law(activity, command, result),
    no_unwind
))]
pub fn transition_session(
    activity: SessionActivity,
    command: SessionCommand,
) -> Result<SessionTransition, SessionError> {
    match (activity, command) {
        (SessionActivity::Idle, SessionCommand::SendPrompt) => Ok(SessionTransition {
            activity: SessionActivity::Streaming {
                pending_queue: 0,
                reload_deferred: false,
            },
            run_provider_reload: false,
        }),
        (_, SessionCommand::SendPrompt) => Err(SessionError::NotIdle),

        (SessionActivity::Idle, SessionCommand::Compact) => Ok(SessionTransition {
            activity: SessionActivity::Compacting,
            run_provider_reload: false,
        }),
        (_, SessionCommand::Compact) => Err(SessionError::NotIdle),

        (
            SessionActivity::Idle,
            SessionCommand::SwitchSession
            | SessionCommand::NewSession
            | SessionCommand::Fork
            | SessionCommand::CloneSession,
        ) => Ok(SessionTransition {
            activity: SessionActivity::SwitchingSession,
            run_provider_reload: false,
        }),
        (
            _,
            SessionCommand::SwitchSession
            | SessionCommand::NewSession
            | SessionCommand::Fork
            | SessionCommand::CloneSession,
        ) => Err(SessionError::NotIdle),

        (
            SessionActivity::Streaming {
                pending_queue,
                reload_deferred,
            },
            SessionCommand::Steer | SessionCommand::FollowUp,
        ) => {
            let Some(next_queue) = pending_queue.checked_add(1) else {
                return Err(SessionError::QueueFull);
            };
            Ok(SessionTransition {
                activity: SessionActivity::Streaming {
                    pending_queue: next_queue,
                    reload_deferred,
                },
                run_provider_reload: false,
            })
        }
        (_, SessionCommand::Steer | SessionCommand::FollowUp) => Err(SessionError::NotStreaming),

        (
            SessionActivity::Streaming {
                reload_deferred, ..
            },
            SessionCommand::ClearQueue,
        ) => Ok(SessionTransition {
            activity: SessionActivity::Streaming {
                pending_queue: 0,
                reload_deferred,
            },
            run_provider_reload: false,
        }),
        (_, SessionCommand::ClearQueue) => Err(SessionError::NotStreaming),

        (
            SessionActivity::Streaming { pending_queue, .. },
            SessionCommand::RequestProviderReload,
        ) => Ok(SessionTransition {
            activity: SessionActivity::Streaming {
                pending_queue,
                reload_deferred: true,
            },
            run_provider_reload: false,
        }),
        (SessionActivity::Idle, SessionCommand::RequestProviderReload) => Ok(SessionTransition {
            activity: SessionActivity::Idle,
            run_provider_reload: true,
        }),
        (
            SessionActivity::Compacting | SessionActivity::SwitchingSession,
            SessionCommand::RequestProviderReload,
        ) => Err(SessionError::Busy),

        (
            SessionActivity::Streaming {
                reload_deferred, ..
            },
            SessionCommand::AgentSettled,
        ) => Ok(SessionTransition {
            activity: SessionActivity::Idle,
            run_provider_reload: reload_deferred,
        }),
        (_, SessionCommand::AgentSettled) => Err(SessionError::NotStreaming),

        (SessionActivity::Compacting, SessionCommand::FinishCompacting) => Ok(SessionTransition {
            activity: SessionActivity::Idle,
            run_provider_reload: false,
        }),
        (_, SessionCommand::FinishCompacting) => Err(SessionError::NotCompacting),

        (SessionActivity::SwitchingSession, SessionCommand::FinishSwitch) => {
            Ok(SessionTransition {
                activity: SessionActivity::Idle,
                run_provider_reload: false,
            })
        }
        (_, SessionCommand::FinishSwitch) => Err(SessionError::NotSwitching),

        (
            SessionActivity::Streaming {
                reload_deferred, ..
            },
            SessionCommand::Abort,
        ) => Ok(SessionTransition {
            activity: SessionActivity::Idle,
            run_provider_reload: reload_deferred,
        }),
        (
            SessionActivity::Idle | SessionActivity::Compacting | SessionActivity::SwitchingSession,
            SessionCommand::Abort,
        ) => Ok(SessionTransition {
            activity: SessionActivity::Idle,
            run_provider_reload: false,
        }),

        (_, SessionCommand::ProcessExited) => Ok(SessionTransition {
            activity: SessionActivity::Idle,
            run_provider_reload: false,
        }),
    }
}

#[cfg_attr(verus_only, verus_spec(result =>
    ensures rollback_law(activity, command, result),
    no_unwind
))]
pub fn rollback_session_command(
    activity: SessionActivity,
    command: SessionCommand,
) -> SessionActivity {
    match (activity, command) {
        (
            SessionActivity::Streaming {
                pending_queue: 0, ..
            },
            SessionCommand::SendPrompt,
        ) => SessionActivity::Idle,
        (
            SessionActivity::Streaming {
                pending_queue,
                reload_deferred,
            },
            SessionCommand::Steer | SessionCommand::FollowUp,
        ) => SessionActivity::Streaming {
            pending_queue: pending_queue.saturating_sub(1),
            reload_deferred,
        },
        (SessionActivity::Compacting, SessionCommand::Compact) => SessionActivity::Idle,
        (
            SessionActivity::SwitchingSession,
            SessionCommand::SwitchSession
            | SessionCommand::NewSession
            | SessionCommand::Fork
            | SessionCommand::CloneSession,
        ) => SessionActivity::Idle,
        _ => activity,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rollback_prompt_preserves_nonzero_queue_and_recovers_empty_stream() {
        assert_eq!(
            rollback_session_command(
                SessionActivity::Streaming {
                    pending_queue: 0,
                    reload_deferred: false,
                },
                SessionCommand::SendPrompt,
            ),
            SessionActivity::Idle
        );
        let queued = SessionActivity::Streaming {
            pending_queue: 2,
            reload_deferred: true,
        };
        assert_eq!(
            rollback_session_command(queued, SessionCommand::SendPrompt),
            queued
        );
    }

    #[test]
    fn rollback_steer_followup_compact_and_switch_behave_safely() {
        assert_eq!(
            rollback_session_command(
                SessionActivity::Streaming {
                    pending_queue: 0,
                    reload_deferred: true,
                },
                SessionCommand::Steer,
            ),
            SessionActivity::Streaming {
                pending_queue: 0,
                reload_deferred: true,
            }
        );
        assert_eq!(
            rollback_session_command(
                SessionActivity::Streaming {
                    pending_queue: 3,
                    reload_deferred: false,
                },
                SessionCommand::FollowUp,
            ),
            SessionActivity::Streaming {
                pending_queue: 2,
                reload_deferred: false,
            }
        );
        assert_eq!(
            rollback_session_command(SessionActivity::Compacting, SessionCommand::Compact),
            SessionActivity::Idle
        );
        for cmd in [
            SessionCommand::SwitchSession,
            SessionCommand::NewSession,
            SessionCommand::Fork,
            SessionCommand::CloneSession,
        ] {
            assert_eq!(
                rollback_session_command(SessionActivity::SwitchingSession, cmd),
                SessionActivity::Idle
            );
        }
    }
}
