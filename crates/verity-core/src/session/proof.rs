use super::{SessionActivity, SessionCommand, SessionError, SessionTransition, MAX_PENDING_QUEUE};
use vstd::prelude::*;

verus! {
    pub open spec fn queue(activity: SessionActivity) -> u16 {
        match activity {
            SessionActivity::Streaming { pending_queue, .. } => pending_queue,
            _ => 0,
        }
    }

    pub open spec fn deferred(activity: SessionActivity) -> bool {
        match activity {
            SessionActivity::Streaming { reload_deferred, .. } => reload_deferred,
            _ => false,
        }
    }

    pub open spec fn transition_law(
        before: SessionActivity,
        command: SessionCommand,
        result: Result<SessionTransition, SessionError>,
    ) -> bool {
        let pending = queue(before);
        let waiting = deferred(before);
        let idle = before is Idle;
        let streaming = before is Streaming;
        match result {
            Ok(step) => {
                let after = step.activity;
                &&& step.run_provider_reload == (
                    (command is RequestProviderReload && idle)
                    || ((command is AgentSettled || command is Abort) && waiting)
                )
                &&& (step.run_provider_reload ==> after is Idle)
                &&& match command {
                    SessionCommand::SendPrompt =>
                        idle && after is Streaming && queue(after) == 0 && !deferred(after),
                    SessionCommand::Compact => idle && after is Compacting,
                    SessionCommand::SwitchSession | SessionCommand::NewSession
                    | SessionCommand::Fork | SessionCommand::CloneSession =>
                        idle && after is SwitchingSession,
                    SessionCommand::Steer | SessionCommand::FollowUp =>
                        streaming && after is Streaming && queue(after) == pending + 1
                            && deferred(after) == waiting,
                    SessionCommand::ClearQueue =>
                        streaming && after is Streaming && queue(after) == 0
                            && deferred(after) == waiting,
                    SessionCommand::RequestProviderReload =>
                        if streaming {
                            after is Streaming && queue(after) == pending && deferred(after)
                        } else {
                            idle && after is Idle
                        },
                    SessionCommand::AgentSettled => streaming && after is Idle,
                    SessionCommand::FinishCompacting => before is Compacting && after is Idle,
                    SessionCommand::FinishSwitch => before is SwitchingSession && after is Idle,
                    SessionCommand::Abort | SessionCommand::ProcessExited => after is Idle,
                }
            }
            Err(error) => match error {
                SessionError::NotIdle =>
                    !idle && (command is SendPrompt || command is Compact || command is SwitchSession
                        || command is NewSession || command is Fork || command is CloneSession),
                SessionError::NotStreaming =>
                    !streaming && (command is Steer || command is FollowUp || command is ClearQueue
                        || command is AgentSettled),
                SessionError::NotCompacting => command is FinishCompacting && !(before is Compacting),
                SessionError::NotSwitching => command is FinishSwitch && !(before is SwitchingSession),
                SessionError::QueueFull =>
                    pending == MAX_PENDING_QUEUE && streaming && (command is Steer || command is FollowUp),
                SessionError::Busy => command is RequestProviderReload && !idle && !streaming,
            },
        }
    }

    pub open spec fn rollback_law(
        before: SessionActivity,
        command: SessionCommand,
        after: SessionActivity,
    ) -> bool {
        let pending = queue(before);
        match command {
            SessionCommand::SendPrompt if before is Streaming && pending == 0 => after is Idle,
            SessionCommand::Steer | SessionCommand::FollowUp => {
                if before is Streaming {
                    &&& after is Streaming
                    &&& queue(after) == if pending == 0 { 0 } else { pending - 1 }
                    &&& deferred(after) == deferred(before)
                } else {
                    after == before
                }
            }
            SessionCommand::Compact if before is Compacting => after is Idle,
            SessionCommand::SwitchSession | SessionCommand::NewSession
            | SessionCommand::Fork | SessionCommand::CloneSession =>
                if before is SwitchingSession { after is Idle } else { after == before },
            _ => after == before,
        }
    }

    pub open spec fn is_pre_transition_command(command: SessionCommand) -> bool {
        command is SendPrompt
            || command is Steer
            || command is FollowUp
            || command is Compact
            || command is SwitchSession
            || command is NewSession
            || command is Fork
            || command is CloneSession
    }

    pub proof fn abort_and_exit_idempotent_on_idle(
        command: SessionCommand,
        result: Result<SessionTransition, SessionError>,
    )
        requires
            command is Abort || command is ProcessExited,
            transition_law(SessionActivity::Idle, command, result),
        ensures
            result == Ok(SessionTransition {
                activity: SessionActivity::Idle,
                run_provider_reload: false,
            }),
    {}

    pub proof fn rollback_inverts_pre_transition(
        before: SessionActivity,
        command: SessionCommand,
        step: SessionTransition,
        rolled: SessionActivity,
    )
        requires
            is_pre_transition_command(command),
            transition_law(before, command, Ok(step)),
            rollback_law(step.activity, command, rolled),
        ensures
            rolled == before,
    {}
}
