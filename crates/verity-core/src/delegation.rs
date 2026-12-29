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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepairPlan {
    pub initial_budget: u64,
    pub final_check_reserve: u64,
    pub max_attempts: u32,
    pub min_retry_budget: u64,
}

impl RepairPlan {
    pub fn effective_reserve(self) -> u64 {
        self.final_check_reserve.min(self.initial_budget)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepairState {
    pub spent: u64,
    pub reserved: u64,
    pub attempts_used: u32,
    pub witness_count: u32,
    pub published: bool,
    pub terminated: bool,
}

impl RepairState {
    pub fn new(plan: RepairPlan) -> Self {
        Self {
            spent: 0,
            reserved: plan.effective_reserve(),
            attempts_used: 0,
            witness_count: 0,
            published: false,
            terminated: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AttemptOutcome {
    Passed,
    FailedChecks {
        new_witnesses: u32,
        regressed_witnesses: u32,
    },
    InfrastructureBlocked,
    Cancelled,
    TimedOut,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepairStepInput {
    pub outcome: AttemptOutcome,
    pub attempt_cost: u64,
    pub duplicate_candidate: bool,
}

#[cfg_attr(
    not(verus_only),
    derive(Serialize, Deserialize),
    serde(rename_all = "snake_case")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairRetryReason {
    CheckFailure,
    WitnessRegression,
}

#[cfg_attr(
    not(verus_only),
    derive(Serialize, Deserialize),
    serde(rename_all = "snake_case")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairStopReason {
    AlreadyPublished,
    AlreadyTerminated,
    Cancelled,
    TimedOut,
    DuplicateCandidate,
    BudgetExhausted,
    MaxAttemptsReached,
    InfrastructureBlocked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairDecision {
    Publish,
    RetryPrivate {
        remaining_spendable: u64,
        reason: RepairRetryReason,
    },
    Terminate {
        reason: RepairStopReason,
    },
}

pub fn reduce_repair_step(
    plan: RepairPlan,
    state: RepairState,
    input: RepairStepInput,
) -> (RepairState, RepairDecision) {
    let effective_reserve = plan.effective_reserve();

    if state.published || state.terminated {
        let spent = state.spent.min(plan.initial_budget);
        let clamped = RepairState {
            spent,
            reserved: state
                .reserved
                .min(effective_reserve)
                .min(plan.initial_budget.saturating_sub(spent)),
            terminated: true,
            ..state
        };
        let reason = if state.published {
            RepairStopReason::AlreadyPublished
        } else {
            RepairStopReason::AlreadyTerminated
        };
        return (clamped, RepairDecision::Terminate { reason });
    }

    let spent = state
        .spent
        .min(plan.initial_budget)
        .saturating_add(input.attempt_cost)
        .min(plan.initial_budget);
    let reserved = effective_reserve.min(plan.initial_budget.saturating_sub(spent));
    let remaining_spendable = plan
        .initial_budget
        .saturating_sub(spent)
        .saturating_sub(effective_reserve);

    let mut next = RepairState {
        spent,
        reserved,
        attempts_used: state.attempts_used,
        witness_count: state.witness_count,
        published: false,
        terminated: true,
    };

    if plan.max_attempts == 0 {
        return (
            next,
            RepairDecision::Terminate {
                reason: RepairStopReason::MaxAttemptsReached,
            },
        );
    }

    next.attempts_used = state.attempts_used.saturating_add(1);

    let decision = match input.outcome {
        AttemptOutcome::Cancelled => RepairDecision::Terminate {
            reason: RepairStopReason::Cancelled,
        },
        AttemptOutcome::TimedOut => RepairDecision::Terminate {
            reason: RepairStopReason::TimedOut,
        },
        AttemptOutcome::InfrastructureBlocked => RepairDecision::Terminate {
            reason: RepairStopReason::InfrastructureBlocked,
        },
        AttemptOutcome::Passed => {
            next.published = true;
            RepairDecision::Publish
        }
        AttemptOutcome::FailedChecks {
            new_witnesses,
            regressed_witnesses,
        } => {
            next.witness_count = state.witness_count.saturating_add(new_witnesses);
            if input.duplicate_candidate {
                RepairDecision::Terminate {
                    reason: RepairStopReason::DuplicateCandidate,
                }
            } else if next.attempts_used >= plan.max_attempts {
                RepairDecision::Terminate {
                    reason: RepairStopReason::MaxAttemptsReached,
                }
            } else if remaining_spendable == 0 || remaining_spendable < plan.min_retry_budget {
                RepairDecision::Terminate {
                    reason: RepairStopReason::BudgetExhausted,
                }
            } else {
                next.terminated = false;
                let reason = if regressed_witnesses > 0 {
                    RepairRetryReason::WitnessRegression
                } else {
                    RepairRetryReason::CheckFailure
                };
                RepairDecision::RetryPrivate {
                    remaining_spendable,
                    reason,
                }
            }
        }
    };
    (next, decision)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ObligationOutcome<Id> {
    pub id: Id,
    pub outcome: CheckingOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsumptionEligibilityInput<'a, Oid, Id> {
    pub mode: ModeKind,
    pub abort: AbortSignal,
    pub lifecycle: Lifecycle,
    pub checking: CheckingOutcome,
    pub candidate_oid: Option<&'a Oid>,
    pub checked_oid: Option<&'a Oid>,
    pub planned_obligations: &'a [Id],
    pub observed_obligations: &'a [ObligationOutcome<Id>],
}

pub fn is_eligible_for_consumption<Oid: Eq, Id: Eq>(
    input: &ConsumptionEligibilityInput<'_, Oid, Id>,
) -> bool {
    if input.abort != AbortSignal::None
        || !matches!(input.mode, ModeKind::Tested | ModeKind::Formal)
        || input.lifecycle != Lifecycle::Completed
        || input.checking != CheckingOutcome::Passed
    {
        return false;
    }
    let (Some(candidate), Some(checked)) = (input.candidate_oid, input.checked_oid) else {
        return false;
    };
    let planned = input.planned_obligations;
    let observed = input.observed_obligations;
    if candidate != checked || planned.is_empty() || observed.len() != planned.len() {
        return false;
    }
    let mut i = 0;
    while i < planned.len() {
        if observed[i].outcome != CheckingOutcome::Passed {
            return false;
        }
        let mut j = i + 1;
        while j < planned.len() {
            if planned[i] == planned[j] || observed[i].id == observed[j].id {
                return false;
            }
            j += 1;
        }
        let mut found = false;
        let mut k = 0;
        while k < observed.len() {
            if observed[k].id == planned[i] {
                found = true;
                break;
            }
            k += 1;
        }
        if !found {
            return false;
        }
        i += 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CommitOid;

    #[test]
    fn resolve_delegation_outcome_smoke_and_pending_serde() {
        use AbortSignal as A;
        use CheckingOutcome as C;
        use Lifecycle as L;
        use ModeKind as M;

        assert_eq!(
            serde_json::to_string(&CheckingOutcome::Pending).unwrap(),
            "\"pending\""
        );
        for (abort, mode, worker_ok, checks_passed, expected) in [
            (
                A::None,
                M::Audit,
                true,
                false,
                (L::Completed, C::NotChecked),
            ),
            (
                A::None,
                M::Unchecked,
                false,
                true,
                (L::Failed, C::NotChecked),
            ),
            (A::None, M::Tested, true, true, (L::Completed, C::Passed)),
            (A::None, M::Formal, true, false, (L::Failed, C::Failed)),
            (
                A::Cancelled,
                M::Audit,
                true,
                true,
                (L::Cancelled, C::NotChecked),
            ),
            (
                A::Cancelled,
                M::Tested,
                true,
                true,
                (L::Cancelled, C::Failed),
            ),
            (A::TimedOut, M::Formal, true, true, (L::TimedOut, C::Failed)),
        ] {
            assert_eq!(
                resolve_delegation_outcome(abort, mode, worker_ok, checks_passed),
                expected
            );
        }
    }

    #[test]
    fn repair_reducer_trace_and_stop_conditions() {
        let plan = RepairPlan {
            initial_budget: 100,
            final_check_reserve: 20,
            max_attempts: 4,
            min_retry_budget: 10,
        };
        let fail = |new_witnesses, regressed_witnesses| AttemptOutcome::FailedChecks {
            new_witnesses,
            regressed_witnesses,
        };
        let step = |outcome, attempt_cost, duplicate_candidate| RepairStepInput {
            outcome,
            attempt_cost,
            duplicate_candidate,
        };

        let s0 = RepairState::new(plan);
        let (s1, d1) = reduce_repair_step(plan, s0, step(fail(2, 0), 25, false));
        assert_eq!(
            d1,
            RepairDecision::RetryPrivate {
                remaining_spendable: 55,
                reason: RepairRetryReason::CheckFailure,
            }
        );
        assert_eq!((s1.spent, s1.reserved, s1.witness_count), (25, 20, 2));

        let (s2, d2) = reduce_repair_step(plan, s1, step(fail(1, 1), 30, false));
        assert_eq!(
            d2,
            RepairDecision::RetryPrivate {
                remaining_spendable: 25,
                reason: RepairRetryReason::WitnessRegression,
            }
        );
        let (s3, d3) = reduce_repair_step(plan, s2, step(AttemptOutcome::Passed, 20, false));
        assert_eq!(d3, RepairDecision::Publish);
        assert!(s3.published && s3.terminated);

        let (s4, d4) = reduce_repair_step(plan, s3, step(AttemptOutcome::Passed, 5, false));
        assert_eq!(
            d4,
            RepairDecision::Terminate {
                reason: RepairStopReason::AlreadyPublished,
            }
        );
        assert_eq!(s4, s3);

        let tight = RepairPlan {
            initial_budget: 15,
            final_check_reserve: 40,
            max_attempts: 3,
            min_retry_budget: 0,
        };
        for (p, input, expected_reason) in [
            (
                plan,
                step(fail(1, 0), 71, false),
                RepairStopReason::BudgetExhausted,
            ),
            (
                plan,
                step(fail(1, 0), u64::MAX, false),
                RepairStopReason::BudgetExhausted,
            ),
            (
                tight,
                step(fail(1, 0), 0, false),
                RepairStopReason::BudgetExhausted,
            ),
            (
                plan,
                step(fail(0, 1), 5, true),
                RepairStopReason::DuplicateCandidate,
            ),
            (
                plan,
                step(AttemptOutcome::Cancelled, 5, false),
                RepairStopReason::Cancelled,
            ),
            (
                plan,
                step(AttemptOutcome::TimedOut, 5, false),
                RepairStopReason::TimedOut,
            ),
            (
                plan,
                step(AttemptOutcome::InfrastructureBlocked, 5, false),
                RepairStopReason::InfrastructureBlocked,
            ),
            (
                RepairPlan {
                    max_attempts: 1,
                    ..plan
                },
                step(fail(1, 0), 5, false),
                RepairStopReason::MaxAttemptsReached,
            ),
            (
                RepairPlan {
                    max_attempts: 0,
                    ..plan
                },
                step(AttemptOutcome::Passed, 5, false),
                RepairStopReason::MaxAttemptsReached,
            ),
        ] {
            let (st, dec) = reduce_repair_step(p, RepairState::new(p), input);
            assert_eq!(
                dec,
                RepairDecision::Terminate {
                    reason: expected_reason
                }
            );
            assert!(st.terminated && !st.published);
            assert!(st.spent + st.reserved <= p.initial_budget);
        }

        let (s_dup, _) = reduce_repair_step(plan, s0, step(fail(0, 1), 5, true));
        let (s_after, d_after) =
            reduce_repair_step(plan, s_dup, step(AttemptOutcome::Passed, 1, false));
        assert_eq!(
            d_after,
            RepairDecision::Terminate {
                reason: RepairStopReason::AlreadyTerminated,
            }
        );
        assert!(!s_after.published);
    }

    #[test]
    fn consumption_eligibility_enforces_bijection_beyond_kani_bound() {
        let oid_a = CommitOid::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        let oid_b = CommitOid::parse("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
        let pass = |id| ObligationOutcome {
            id,
            outcome: CheckingOutcome::Passed,
        };
        let planned3 = ["a", "b", "c"];
        let reordered3 = [pass("c"), pass("a"), pass("b")];
        let dup3 = [pass("a"), pass("b"), pass("a")];
        let failed3 = [
            pass("a"),
            pass("b"),
            ObligationOutcome {
                id: "c",
                outcome: CheckingOutcome::Failed,
            },
        ];
        let extra4 = [pass("a"), pass("b"), pass("c"), pass("d")];
        let valid = || ConsumptionEligibilityInput {
            mode: ModeKind::Formal,
            abort: AbortSignal::None,
            lifecycle: Lifecycle::Completed,
            checking: CheckingOutcome::Passed,
            candidate_oid: Some(&oid_a),
            checked_oid: Some(&oid_a),
            planned_obligations: &planned3,
            observed_obligations: &reordered3,
        };
        for (input, expected) in [
            (valid(), true),
            (
                ConsumptionEligibilityInput {
                    checked_oid: Some(&oid_b),
                    ..valid()
                },
                false,
            ),
            (
                ConsumptionEligibilityInput {
                    candidate_oid: None,
                    ..valid()
                },
                false,
            ),
            (
                ConsumptionEligibilityInput {
                    abort: AbortSignal::Cancelled,
                    ..valid()
                },
                false,
            ),
            (
                ConsumptionEligibilityInput {
                    mode: ModeKind::Audit,
                    ..valid()
                },
                false,
            ),
            (
                ConsumptionEligibilityInput {
                    planned_obligations: &[],
                    observed_obligations: &[],
                    ..valid()
                },
                false,
            ),
            (
                ConsumptionEligibilityInput {
                    planned_obligations: &["a", "b", "a"],
                    ..valid()
                },
                false,
            ),
            (
                ConsumptionEligibilityInput {
                    observed_obligations: &dup3,
                    ..valid()
                },
                false,
            ),
            (
                ConsumptionEligibilityInput {
                    observed_obligations: &failed3,
                    ..valid()
                },
                false,
            ),
            (
                ConsumptionEligibilityInput {
                    observed_obligations: &reordered3[..2],
                    ..valid()
                },
                false,
            ),
            (
                ConsumptionEligibilityInput {
                    observed_obligations: &extra4,
                    ..valid()
                },
                false,
            ),
        ] {
            assert_eq!(is_eligible_for_consumption(&input), expected);
        }
    }
}
