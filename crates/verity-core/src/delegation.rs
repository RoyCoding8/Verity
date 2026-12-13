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
        use AbortSignal as A;
        use CheckingOutcome as C;
        use Lifecycle as L;
        use ModeKind as M;

        assert_eq!(
            serde_json::to_string(&CheckingOutcome::Pending).unwrap(),
            "\"pending\""
        );

        let expected_table: [(A, M, bool, bool, (L, C)); 48] = [
            // AbortSignal::None
            (A::None, M::Audit, false, false, (L::Failed, C::NotChecked)),
            (A::None, M::Audit, false, true, (L::Failed, C::NotChecked)),
            (A::None, M::Audit, true, false, (L::Completed, C::NotChecked)),
            (A::None, M::Audit, true, true, (L::Completed, C::NotChecked)),
            (A::None, M::Unchecked, false, false, (L::Failed, C::NotChecked)),
            (A::None, M::Unchecked, false, true, (L::Failed, C::NotChecked)),
            (A::None, M::Unchecked, true, false, (L::Completed, C::NotChecked)),
            (A::None, M::Unchecked, true, true, (L::Completed, C::NotChecked)),
            (A::None, M::Tested, false, false, (L::Failed, C::Failed)),
            (A::None, M::Tested, false, true, (L::Failed, C::Failed)),
            (A::None, M::Tested, true, false, (L::Failed, C::Failed)),
            (A::None, M::Tested, true, true, (L::Completed, C::Passed)),
            (A::None, M::Formal, false, false, (L::Failed, C::Failed)),
            (A::None, M::Formal, false, true, (L::Failed, C::Failed)),
            (A::None, M::Formal, true, false, (L::Failed, C::Failed)),
            (A::None, M::Formal, true, true, (L::Completed, C::Passed)),
            // AbortSignal::Cancelled
            (A::Cancelled, M::Audit, false, false, (L::Cancelled, C::NotChecked)),
            (A::Cancelled, M::Audit, false, true, (L::Cancelled, C::NotChecked)),
            (A::Cancelled, M::Audit, true, false, (L::Cancelled, C::NotChecked)),
            (A::Cancelled, M::Audit, true, true, (L::Cancelled, C::NotChecked)),
            (A::Cancelled, M::Unchecked, false, false, (L::Cancelled, C::NotChecked)),
            (A::Cancelled, M::Unchecked, false, true, (L::Cancelled, C::NotChecked)),
            (A::Cancelled, M::Unchecked, true, false, (L::Cancelled, C::NotChecked)),
            (A::Cancelled, M::Unchecked, true, true, (L::Cancelled, C::NotChecked)),
            (A::Cancelled, M::Tested, false, false, (L::Cancelled, C::Failed)),
            (A::Cancelled, M::Tested, false, true, (L::Cancelled, C::Failed)),
            (A::Cancelled, M::Tested, true, false, (L::Cancelled, C::Failed)),
            (A::Cancelled, M::Tested, true, true, (L::Cancelled, C::Failed)),
            (A::Cancelled, M::Formal, false, false, (L::Cancelled, C::Failed)),
            (A::Cancelled, M::Formal, false, true, (L::Cancelled, C::Failed)),
            (A::Cancelled, M::Formal, true, false, (L::Cancelled, C::Failed)),
            (A::Cancelled, M::Formal, true, true, (L::Cancelled, C::Failed)),
            // AbortSignal::TimedOut
            (A::TimedOut, M::Audit, false, false, (L::TimedOut, C::NotChecked)),
            (A::TimedOut, M::Audit, false, true, (L::TimedOut, C::NotChecked)),
            (A::TimedOut, M::Audit, true, false, (L::TimedOut, C::NotChecked)),
            (A::TimedOut, M::Audit, true, true, (L::TimedOut, C::NotChecked)),
            (A::TimedOut, M::Unchecked, false, false, (L::TimedOut, C::NotChecked)),
            (A::TimedOut, M::Unchecked, false, true, (L::TimedOut, C::NotChecked)),
            (A::TimedOut, M::Unchecked, true, false, (L::TimedOut, C::NotChecked)),
            (A::TimedOut, M::Unchecked, true, true, (L::TimedOut, C::NotChecked)),
            (A::TimedOut, M::Tested, false, false, (L::TimedOut, C::Failed)),
            (A::TimedOut, M::Tested, false, true, (L::TimedOut, C::Failed)),
            (A::TimedOut, M::Tested, true, false, (L::TimedOut, C::Failed)),
            (A::TimedOut, M::Tested, true, true, (L::TimedOut, C::Failed)),
            (A::TimedOut, M::Formal, false, false, (L::TimedOut, C::Failed)),
            (A::TimedOut, M::Formal, false, true, (L::TimedOut, C::Failed)),
            (A::TimedOut, M::Formal, true, false, (L::TimedOut, C::Failed)),
            (A::TimedOut, M::Formal, true, true, (L::TimedOut, C::Failed)),
        ];

        let mut index = 0;
        for abort in [A::None, A::Cancelled, A::TimedOut] {
            for mode in [M::Audit, M::Unchecked, M::Tested, M::Formal] {
                for worker_ok in [false, true] {
                    for checks_passed in [false, true] {
                        let (row_abort, row_mode, row_worker_ok, row_checks_passed, expected) =
                            expected_table[index];
                        assert_eq!(
                            (row_abort, row_mode, row_worker_ok, row_checks_passed),
                            (abort, mode, worker_ok, checks_passed)
                        );
                        assert_eq!(
                            resolve_delegation_outcome(abort, mode, worker_ok, checks_passed),
                            expected,
                            "mismatch for ({abort:?}, {mode:?}, worker_ok={worker_ok}, checks_passed={checks_passed})"
                        );
                        index += 1;
                    }
                }
            }
        }
        assert_eq!(index, expected_table.len());
    }
}
