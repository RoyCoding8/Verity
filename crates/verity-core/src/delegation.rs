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

#[cfg_attr(
    not(verus_only),
    derive(Serialize, Deserialize),
    serde(rename_all = "snake_case")
)]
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

#[cfg_attr(
    not(verus_only),
    derive(Serialize, Deserialize),
    serde(rename_all = "snake_case")
)]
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

    pub fn budget_conserved(self, plan: RepairPlan) -> bool {
        self.spent
            .checked_add(self.reserved)
            .is_some_and(|total| total <= plan.initial_budget)
    }

    pub fn remaining_spendable(self, plan: RepairPlan) -> u64 {
        plan.initial_budget
            .saturating_sub(self.spent)
            .saturating_sub(plan.effective_reserve())
    }
}

#[cfg_attr(
    not(verus_only),
    derive(Serialize, Deserialize),
    serde(rename_all = "snake_case")
)]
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

#[cfg_attr(
    not(verus_only),
    derive(Serialize, Deserialize),
    serde(rename_all = "snake_case")
)]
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

#[cfg_attr(
    not(verus_only),
    derive(Serialize, Deserialize),
    serde(rename_all = "snake_case")
)]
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

    if state.published {
        let clamped_spent = state.spent.min(plan.initial_budget);
        let clamped = RepairState {
            spent: clamped_spent,
            reserved: state
                .reserved
                .min(effective_reserve)
                .min(plan.initial_budget.saturating_sub(clamped_spent)),
            terminated: true,
            ..state
        };
        return (
            clamped,
            RepairDecision::Terminate {
                reason: RepairStopReason::AlreadyPublished,
            },
        );
    }

    if state.terminated {
        let clamped_spent = state.spent.min(plan.initial_budget);
        let clamped = RepairState {
            spent: clamped_spent,
            reserved: state
                .reserved
                .min(effective_reserve)
                .min(plan.initial_budget.saturating_sub(clamped_spent)),
            ..state
        };
        return (
            clamped,
            RepairDecision::Terminate {
                reason: RepairStopReason::AlreadyTerminated,
            },
        );
    }

    let next_spent = state
        .spent
        .min(plan.initial_budget)
        .saturating_add(input.attempt_cost)
        .min(plan.initial_budget);
    let next_reserved = effective_reserve.min(plan.initial_budget.saturating_sub(next_spent));
    let remaining_spendable = plan
        .initial_budget
        .saturating_sub(next_spent)
        .saturating_sub(effective_reserve);

    if plan.max_attempts == 0 {
        let next = RepairState {
            spent: next_spent,
            reserved: next_reserved,
            attempts_used: state.attempts_used,
            witness_count: state.witness_count,
            published: false,
            terminated: true,
        };
        return (
            next,
            RepairDecision::Terminate {
                reason: RepairStopReason::MaxAttemptsReached,
            },
        );
    }

    let next_attempts = state.attempts_used.saturating_add(1);

    match input.outcome {
        AttemptOutcome::Cancelled => (
            RepairState {
                spent: next_spent,
                reserved: next_reserved,
                attempts_used: next_attempts,
                witness_count: state.witness_count,
                published: false,
                terminated: true,
            },
            RepairDecision::Terminate {
                reason: RepairStopReason::Cancelled,
            },
        ),
        AttemptOutcome::TimedOut => (
            RepairState {
                spent: next_spent,
                reserved: next_reserved,
                attempts_used: next_attempts,
                witness_count: state.witness_count,
                published: false,
                terminated: true,
            },
            RepairDecision::Terminate {
                reason: RepairStopReason::TimedOut,
            },
        ),
        AttemptOutcome::InfrastructureBlocked => (
            RepairState {
                spent: next_spent,
                reserved: next_reserved,
                attempts_used: next_attempts,
                witness_count: state.witness_count,
                published: false,
                terminated: true,
            },
            RepairDecision::Terminate {
                reason: RepairStopReason::InfrastructureBlocked,
            },
        ),
        AttemptOutcome::Passed => (
            RepairState {
                spent: next_spent,
                reserved: next_reserved,
                attempts_used: next_attempts,
                witness_count: state.witness_count,
                published: true,
                terminated: true,
            },
            RepairDecision::Publish,
        ),
        AttemptOutcome::FailedChecks {
            new_witnesses,
            regressed_witnesses,
        } => {
            let next_witness_count = state.witness_count.saturating_add(new_witnesses);
            if input.duplicate_candidate {
                return (
                    RepairState {
                        spent: next_spent,
                        reserved: next_reserved,
                        attempts_used: next_attempts,
                        witness_count: next_witness_count,
                        published: false,
                        terminated: true,
                    },
                    RepairDecision::Terminate {
                        reason: RepairStopReason::DuplicateCandidate,
                    },
                );
            }
            if next_attempts >= plan.max_attempts {
                return (
                    RepairState {
                        spent: next_spent,
                        reserved: next_reserved,
                        attempts_used: next_attempts,
                        witness_count: next_witness_count,
                        published: false,
                        terminated: true,
                    },
                    RepairDecision::Terminate {
                        reason: RepairStopReason::MaxAttemptsReached,
                    },
                );
            }
            if remaining_spendable == 0 || remaining_spendable < plan.min_retry_budget {
                return (
                    RepairState {
                        spent: next_spent,
                        reserved: next_reserved,
                        attempts_used: next_attempts,
                        witness_count: next_witness_count,
                        published: false,
                        terminated: true,
                    },
                    RepairDecision::Terminate {
                        reason: RepairStopReason::BudgetExhausted,
                    },
                );
            }
            let reason = if regressed_witnesses > 0 {
                RepairRetryReason::WitnessRegression
            } else {
                RepairRetryReason::CheckFailure
            };
            (
                RepairState {
                    spent: next_spent,
                    reserved: next_reserved,
                    attempts_used: next_attempts,
                    witness_count: next_witness_count,
                    published: false,
                    terminated: false,
                },
                RepairDecision::RetryPrivate {
                    remaining_spendable,
                    reason,
                },
            )
        }
    }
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

#[cfg_attr(
    not(verus_only),
    derive(Serialize, Deserialize),
    serde(rename_all = "snake_case")
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsumptionIneligibility {
    Aborted,
    UncheckedMode,
    NotCompleted,
    CheckingNotPassed,
    MissingOid,
    MismatchedOid,
    EmptyObligations,
    DuplicateObligation,
    ObligationNotPassed,
    IncompleteObligations,
    UnexpectedObligation,
}

pub fn check_consumption_eligibility<Oid: Eq, Id: Eq>(
    input: &ConsumptionEligibilityInput<'_, Oid, Id>,
) -> Result<(), ConsumptionIneligibility> {
    if input.abort != AbortSignal::None
        || matches!(input.lifecycle, Lifecycle::Cancelled | Lifecycle::TimedOut)
    {
        return Err(ConsumptionIneligibility::Aborted);
    }
    if !matches!(input.mode, ModeKind::Tested | ModeKind::Formal) {
        return Err(ConsumptionIneligibility::UncheckedMode);
    }
    if input.lifecycle != Lifecycle::Completed {
        return Err(ConsumptionIneligibility::NotCompleted);
    }
    if input.checking != CheckingOutcome::Passed {
        return Err(ConsumptionIneligibility::CheckingNotPassed);
    }
    match (input.candidate_oid, input.checked_oid) {
        (Some(candidate), Some(checked)) => {
            if candidate != checked {
                return Err(ConsumptionIneligibility::MismatchedOid);
            }
        }
        _ => return Err(ConsumptionIneligibility::MissingOid),
    }
    if input.planned_obligations.is_empty() {
        return Err(ConsumptionIneligibility::EmptyObligations);
    }

    let mut i = 0;
    while i < input.planned_obligations.len() {
        let mut j = i + 1;
        while j < input.planned_obligations.len() {
            if input.planned_obligations[i] == input.planned_obligations[j] {
                return Err(ConsumptionIneligibility::DuplicateObligation);
            }
            j += 1;
        }
        i += 1;
    }

    let mut i = 0;
    while i < input.observed_obligations.len() {
        if input.observed_obligations[i].outcome != CheckingOutcome::Passed {
            return Err(ConsumptionIneligibility::ObligationNotPassed);
        }
        let mut j = i + 1;
        while j < input.observed_obligations.len() {
            if input.observed_obligations[i].id == input.observed_obligations[j].id {
                return Err(ConsumptionIneligibility::DuplicateObligation);
            }
            j += 1;
        }
        i += 1;
    }

    let mut i = 0;
    while i < input.planned_obligations.len() {
        let mut found = false;
        let mut j = 0;
        while j < input.observed_obligations.len() {
            if input.observed_obligations[j].id == input.planned_obligations[i] {
                found = true;
                break;
            }
            j += 1;
        }
        if !found {
            return Err(ConsumptionIneligibility::IncompleteObligations);
        }
        i += 1;
    }

    if input.observed_obligations.len() != input.planned_obligations.len() {
        return Err(ConsumptionIneligibility::UnexpectedObligation);
    }

    Ok(())
}

pub fn is_eligible_for_consumption<Oid: Eq, Id: Eq>(
    input: &ConsumptionEligibilityInput<'_, Oid, Id>,
) -> bool {
    check_consumption_eligibility(input).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CommitOid;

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

    fn default_plan() -> RepairPlan {
        RepairPlan {
            initial_budget: 100,
            final_check_reserve: 20,
            max_attempts: 4,
            min_retry_budget: 10,
        }
    }

    #[test]
    fn repair_reducer_retries_privately_then_publishes_once() {
        let plan = default_plan();
        let s0 = RepairState::new(plan);
        assert!(s0.budget_conserved(plan));
        assert_eq!(s0.remaining_spendable(plan), 80);

        let (s1, d1) = reduce_repair_step(
            plan,
            s0,
            RepairStepInput {
                outcome: AttemptOutcome::FailedChecks {
                    new_witnesses: 2,
                    regressed_witnesses: 0,
                },
                attempt_cost: 25,
                duplicate_candidate: false,
            },
        );
        assert_eq!(
            d1,
            RepairDecision::RetryPrivate {
                remaining_spendable: 55,
                reason: RepairRetryReason::CheckFailure,
            }
        );
        assert!(s1.budget_conserved(plan));
        assert_eq!(s1.spent, 25);
        assert_eq!(s1.reserved, 20);
        assert_eq!(s1.witness_count, 2);
        assert!(!s1.published && !s1.terminated);

        let (s2, d2) = reduce_repair_step(
            plan,
            s1,
            RepairStepInput {
                outcome: AttemptOutcome::FailedChecks {
                    new_witnesses: 1,
                    regressed_witnesses: 1,
                },
                attempt_cost: 30,
                duplicate_candidate: false,
            },
        );
        assert_eq!(
            d2,
            RepairDecision::RetryPrivate {
                remaining_spendable: 25,
                reason: RepairRetryReason::WitnessRegression,
            }
        );
        assert!(s2.budget_conserved(plan));
        assert_eq!(s2.witness_count, 3);

        let (s3, d3) = reduce_repair_step(
            plan,
            s2,
            RepairStepInput {
                outcome: AttemptOutcome::Passed,
                attempt_cost: 20,
                duplicate_candidate: false,
            },
        );
        assert_eq!(d3, RepairDecision::Publish);
        assert!(s3.published && s3.terminated);
        assert!(s3.budget_conserved(plan));

        let (s4, d4) = reduce_repair_step(
            plan,
            s3,
            RepairStepInput {
                outcome: AttemptOutcome::Passed,
                attempt_cost: 5,
                duplicate_candidate: false,
            },
        );
        assert_eq!(
            d4,
            RepairDecision::Terminate {
                reason: RepairStopReason::AlreadyPublished,
            }
        );
        assert_eq!(s4, s3);
    }

    #[test]
    fn repair_reducer_protects_final_check_reserve_and_budget_conservation() {
        let plan = default_plan();
        let s0 = RepairState::new(plan);

        // Leaves exactly 9 spendable (< min_retry_budget 10), keeping reserve 20 intact.
        let (s1, d1) = reduce_repair_step(
            plan,
            s0,
            RepairStepInput {
                outcome: AttemptOutcome::FailedChecks {
                    new_witnesses: 1,
                    regressed_witnesses: 0,
                },
                attempt_cost: 71,
                duplicate_candidate: false,
            },
        );
        assert_eq!(
            d1,
            RepairDecision::Terminate {
                reason: RepairStopReason::BudgetExhausted,
            }
        );
        assert_eq!(s1.spent, 71);
        assert_eq!(s1.reserved, 20);
        assert!(s1.budget_conserved(plan));
        assert!(s1.terminated && !s1.published);

        // Overrun past initial_budget still clamps spent + reserved <= initial_budget.
        let (s_over, d_over) = reduce_repair_step(
            plan,
            s0,
            RepairStepInput {
                outcome: AttemptOutcome::FailedChecks {
                    new_witnesses: 1,
                    regressed_witnesses: 0,
                },
                attempt_cost: u64::MAX,
                duplicate_candidate: false,
            },
        );
        assert_eq!(
            d_over,
            RepairDecision::Terminate {
                reason: RepairStopReason::BudgetExhausted,
            }
        );
        assert_eq!(s_over.spent, 100);
        assert_eq!(s_over.reserved, 0);
        assert!(s_over.budget_conserved(plan));

        // Reserve exceeding initial_budget clamps cleanly and leaves 0 spendable.
        let tight_plan = RepairPlan {
            initial_budget: 15,
            final_check_reserve: 40,
            max_attempts: 3,
            min_retry_budget: 0,
        };
        let st0 = RepairState::new(tight_plan);
        assert_eq!(st0.reserved, 15);
        assert!(st0.budget_conserved(tight_plan));
        let (st1, dt1) = reduce_repair_step(
            tight_plan,
            st0,
            RepairStepInput {
                outcome: AttemptOutcome::FailedChecks {
                    new_witnesses: 1,
                    regressed_witnesses: 0,
                },
                attempt_cost: 0,
                duplicate_candidate: false,
            },
        );
        assert_eq!(
            dt1,
            RepairDecision::Terminate {
                reason: RepairStopReason::BudgetExhausted,
            }
        );
        assert!(st1.budget_conserved(tight_plan));
    }

    #[test]
    fn repair_reducer_rejects_duplicate_candidates_aborts_and_attempt_caps() {
        let plan = default_plan();
        let s0 = RepairState::new(plan);

        let (s_dup, d_dup) = reduce_repair_step(
            plan,
            s0,
            RepairStepInput {
                outcome: AttemptOutcome::FailedChecks {
                    new_witnesses: 0,
                    regressed_witnesses: 1,
                },
                attempt_cost: 5,
                duplicate_candidate: true,
            },
        );
        assert_eq!(
            d_dup,
            RepairDecision::Terminate {
                reason: RepairStopReason::DuplicateCandidate,
            }
        );
        assert!(s_dup.terminated && !s_dup.published);

        // Once terminated, a subsequent Passed attempt cannot publish.
        let (s_after, d_after) = reduce_repair_step(
            plan,
            s_dup,
            RepairStepInput {
                outcome: AttemptOutcome::Passed,
                attempt_cost: 1,
                duplicate_candidate: false,
            },
        );
        assert_eq!(
            d_after,
            RepairDecision::Terminate {
                reason: RepairStopReason::AlreadyTerminated,
            }
        );
        assert!(!s_after.published);

        for (outcome, expected) in [
            (AttemptOutcome::Cancelled, RepairStopReason::Cancelled),
            (AttemptOutcome::TimedOut, RepairStopReason::TimedOut),
            (
                AttemptOutcome::InfrastructureBlocked,
                RepairStopReason::InfrastructureBlocked,
            ),
        ] {
            let (st, dec) = reduce_repair_step(
                plan,
                s0,
                RepairStepInput {
                    outcome,
                    attempt_cost: 5,
                    duplicate_candidate: false,
                },
            );
            assert_eq!(dec, RepairDecision::Terminate { reason: expected });
            assert!(st.terminated && !st.published);
        }

        let one_shot = RepairPlan {
            max_attempts: 1,
            ..plan
        };
        let (s_cap, d_cap) = reduce_repair_step(
            one_shot,
            RepairState::new(one_shot),
            RepairStepInput {
                outcome: AttemptOutcome::FailedChecks {
                    new_witnesses: 1,
                    regressed_witnesses: 0,
                },
                attempt_cost: 5,
                duplicate_candidate: false,
            },
        );
        assert_eq!(
            d_cap,
            RepairDecision::Terminate {
                reason: RepairStopReason::MaxAttemptsReached,
            }
        );
        assert!(s_cap.terminated && !s_cap.published);

        let zero_shot = RepairPlan {
            max_attempts: 0,
            ..plan
        };
        let (s_zero, d_zero) = reduce_repair_step(
            zero_shot,
            RepairState::new(zero_shot),
            RepairStepInput {
                outcome: AttemptOutcome::Passed,
                attempt_cost: 5,
                duplicate_candidate: false,
            },
        );
        assert_eq!(
            d_zero,
            RepairDecision::Terminate {
                reason: RepairStopReason::MaxAttemptsReached,
            }
        );
        assert!(s_zero.terminated && !s_zero.published);
    }

    #[test]
    fn consumption_eligibility_enforces_oid_status_and_obligation_bijection() {
        let oid_a = CommitOid::parse("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").unwrap();
        let oid_b = CommitOid::parse("bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb").unwrap();
        let planned = ["check-a", "check-b"];
        let observed_reordered = [
            ObligationOutcome {
                id: "check-b",
                outcome: CheckingOutcome::Passed,
            },
            ObligationOutcome {
                id: "check-a",
                outcome: CheckingOutcome::Passed,
            },
        ];

        let valid = ConsumptionEligibilityInput {
            mode: ModeKind::Formal,
            abort: AbortSignal::None,
            lifecycle: Lifecycle::Completed,
            checking: CheckingOutcome::Passed,
            candidate_oid: Some(&oid_a),
            checked_oid: Some(&oid_a),
            planned_obligations: &planned,
            observed_obligations: &observed_reordered,
        };
        assert!(is_eligible_for_consumption(&valid));
        assert_eq!(check_consumption_eligibility(&valid), Ok(()));

        // Missing or mismatched OIDs
        assert_eq!(
            check_consumption_eligibility(&ConsumptionEligibilityInput {
                candidate_oid: None,
                ..valid
            }),
            Err(ConsumptionIneligibility::MissingOid)
        );
        assert_eq!(
            check_consumption_eligibility(&ConsumptionEligibilityInput {
                checked_oid: None,
                ..valid
            }),
            Err(ConsumptionIneligibility::MissingOid)
        );
        assert_eq!(
            check_consumption_eligibility(&ConsumptionEligibilityInput {
                checked_oid: Some(&oid_b),
                ..valid
            }),
            Err(ConsumptionIneligibility::MismatchedOid)
        );

        // Aborted, unchecked, non-completed, or non-passing status
        assert_eq!(
            check_consumption_eligibility(&ConsumptionEligibilityInput {
                abort: AbortSignal::Cancelled,
                ..valid
            }),
            Err(ConsumptionIneligibility::Aborted)
        );
        assert_eq!(
            check_consumption_eligibility(&ConsumptionEligibilityInput {
                lifecycle: Lifecycle::TimedOut,
                ..valid
            }),
            Err(ConsumptionIneligibility::Aborted)
        );
        assert_eq!(
            check_consumption_eligibility(&ConsumptionEligibilityInput {
                mode: ModeKind::Audit,
                ..valid
            }),
            Err(ConsumptionIneligibility::UncheckedMode)
        );
        assert_eq!(
            check_consumption_eligibility(&ConsumptionEligibilityInput {
                lifecycle: Lifecycle::Failed,
                ..valid
            }),
            Err(ConsumptionIneligibility::NotCompleted)
        );
        assert_eq!(
            check_consumption_eligibility(&ConsumptionEligibilityInput {
                checking: CheckingOutcome::Failed,
                ..valid
            }),
            Err(ConsumptionIneligibility::CheckingNotPassed)
        );

        // Obligation coverage edge cases: empty, missing, duplicate, non-passing, unexpected
        assert_eq!(
            check_consumption_eligibility(&ConsumptionEligibilityInput {
                planned_obligations: &[],
                observed_obligations: &[],
                ..valid
            }),
            Err(ConsumptionIneligibility::EmptyObligations)
        );
        assert_eq!(
            check_consumption_eligibility(&ConsumptionEligibilityInput {
                planned_obligations: &["check-a", "check-a"],
                ..valid
            }),
            Err(ConsumptionIneligibility::DuplicateObligation)
        );
        let dup_obs = [
            ObligationOutcome {
                id: "check-a",
                outcome: CheckingOutcome::Passed,
            },
            ObligationOutcome {
                id: "check-a",
                outcome: CheckingOutcome::Passed,
            },
        ];
        assert_eq!(
            check_consumption_eligibility(&ConsumptionEligibilityInput {
                observed_obligations: &dup_obs,
                ..valid
            }),
            Err(ConsumptionIneligibility::DuplicateObligation)
        );
        let failed_obs = [
            ObligationOutcome {
                id: "check-a",
                outcome: CheckingOutcome::Passed,
            },
            ObligationOutcome {
                id: "check-b",
                outcome: CheckingOutcome::Failed,
            },
        ];
        assert_eq!(
            check_consumption_eligibility(&ConsumptionEligibilityInput {
                observed_obligations: &failed_obs,
                ..valid
            }),
            Err(ConsumptionIneligibility::ObligationNotPassed)
        );
        assert_eq!(
            check_consumption_eligibility(&ConsumptionEligibilityInput {
                observed_obligations: &observed_reordered[..1],
                ..valid
            }),
            Err(ConsumptionIneligibility::IncompleteObligations)
        );
        let extra_obs = [
            ObligationOutcome {
                id: "check-a",
                outcome: CheckingOutcome::Passed,
            },
            ObligationOutcome {
                id: "check-b",
                outcome: CheckingOutcome::Passed,
            },
            ObligationOutcome {
                id: "check-c",
                outcome: CheckingOutcome::Passed,
            },
        ];
        assert_eq!(
            check_consumption_eligibility(&ConsumptionEligibilityInput {
                observed_obligations: &extra_obs,
                ..valid
            }),
            Err(ConsumptionIneligibility::UnexpectedObligation)
        );
    }
}
