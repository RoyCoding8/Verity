#[cfg(not(verus_only))]
use serde::{Deserialize, Serialize};

#[cfg(verus_only)]
use self::proof::outcome_law;
#[cfg(verus_only)]
use vstd::prelude::*;
#[cfg(verus_only)]
pub(crate) mod proof;

#[cfg(not(verus_only))]
mod schema;

#[cfg(not(verus_only))]
pub use schema::*;

#[cfg_attr(verus_only, verus_verify)]
#[cfg_attr(
    not(verus_only),
    derive(Serialize, Deserialize),
    serde(rename_all = "snake_case")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lifecycle {
    Running,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
}

#[cfg_attr(verus_only, verus_verify)]
#[cfg_attr(
    not(verus_only),
    derive(Serialize, Deserialize),
    serde(rename_all = "snake_case")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckingOutcome {
    Pending,
    Passed,
    Failed,
    NotChecked,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AbortSignal {
    None,
    Cancelled,
    TimedOut,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeKind {
    Audit,
    Unchecked,
    Tested,
    Formal,
}

#[cfg_attr(verus_only, verus_spec(outcome =>
    ensures outcome_law(abort, mode, worker_ok, checks_passed, outcome),
    no_unwind
))]
pub fn resolve_delegation_outcome(
    abort: AbortSignal,
    mode: ModeKind,
    worker_ok: bool,
    checks_passed: bool,
) -> (Lifecycle, CheckingOutcome) {
    let checked_mode = matches!(mode, ModeKind::Tested | ModeKind::Formal);
    let lifecycle = match abort {
        AbortSignal::Cancelled => Lifecycle::Cancelled,
        AbortSignal::TimedOut => Lifecycle::TimedOut,
        AbortSignal::None => {
            if worker_ok && (!checked_mode || checks_passed) {
                Lifecycle::Completed
            } else {
                Lifecycle::Failed
            }
        }
    };
    let checking = if !checked_mode {
        CheckingOutcome::NotChecked
    } else if matches!(abort, AbortSignal::None) && worker_ok && checks_passed {
        CheckingOutcome::Passed
    } else {
        CheckingOutcome::Failed
    };
    (lifecycle, checking)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_delegation_outcome_enforces_precedence_and_mode_invariants() {
        assert_eq!(
            serde_json::to_string(&CheckingOutcome::Pending).unwrap(),
            "\"pending\""
        );
        assert_eq!(
            resolve_delegation_outcome(AbortSignal::Cancelled, ModeKind::Formal, true, true),
            (Lifecycle::Cancelled, CheckingOutcome::Failed)
        );
        assert_eq!(
            resolve_delegation_outcome(AbortSignal::TimedOut, ModeKind::Tested, false, false),
            (Lifecycle::TimedOut, CheckingOutcome::Failed)
        );
        assert_eq!(
            resolve_delegation_outcome(AbortSignal::None, ModeKind::Formal, true, true),
            (Lifecycle::Completed, CheckingOutcome::Passed)
        );
        assert_eq!(
            resolve_delegation_outcome(AbortSignal::None, ModeKind::Tested, true, false),
            (Lifecycle::Failed, CheckingOutcome::Failed)
        );
        assert_eq!(
            resolve_delegation_outcome(AbortSignal::None, ModeKind::Audit, true, false),
            (Lifecycle::Completed, CheckingOutcome::NotChecked)
        );
        assert_eq!(
            resolve_delegation_outcome(AbortSignal::None, ModeKind::Unchecked, false, true),
            (Lifecycle::Failed, CheckingOutcome::NotChecked)
        );
        for abort in [
            AbortSignal::None,
            AbortSignal::Cancelled,
            AbortSignal::TimedOut,
        ] {
            for mode in [
                ModeKind::Audit,
                ModeKind::Unchecked,
                ModeKind::Tested,
                ModeKind::Formal,
            ] {
                for worker_ok in [false, true] {
                    for checks_passed in [false, true] {
                        let (lifecycle, checking) =
                            resolve_delegation_outcome(abort, mode, worker_ok, checks_passed);
                        assert_ne!(lifecycle, Lifecycle::Running);
                        assert_ne!(checking, CheckingOutcome::Pending);
                    }
                }
            }
        }
    }
}
