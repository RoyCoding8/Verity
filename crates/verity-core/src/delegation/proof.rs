use super::{AbortSignal, CheckingOutcome, Lifecycle, ModeKind};
use vstd::prelude::*;

verus! {
    pub open spec fn outcome_law(
        abort: AbortSignal,
        mode: ModeKind,
        worker_ok: bool,
        checks_passed: bool,
        outcome: (Lifecycle, CheckingOutcome),
    ) -> bool {
        let checked = mode is Tested || mode is Formal;
        let succeeded = abort is None && worker_ok;
        let (lifecycle, checking) = outcome;
        &&& (lifecycle is Cancelled) == (abort is Cancelled)
        &&& (lifecycle is TimedOut) == (abort is TimedOut)
        &&& (lifecycle is Completed) == (succeeded && (!checked || checks_passed))
        &&& (lifecycle is Failed) == (abort is None && !(worker_ok && (!checked || checks_passed)))
        &&& (checking is NotChecked) == !checked
        &&& (checking is Passed) == (checked && succeeded && checks_passed)
        &&& (checking is Failed) == (checked && !(succeeded && checks_passed))
        &&& !(checking is Pending)
        &&& !(lifecycle is Running)
    }
}
