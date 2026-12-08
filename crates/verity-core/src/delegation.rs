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
