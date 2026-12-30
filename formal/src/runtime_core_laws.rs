use verity_core::background::{
    parent_abort_cancels, record_completion, transition_to_background, BackgroundThreshold,
    BoundedWakeQueue, TaskRunState,
};
use verity_core::delegation::{
    is_eligible_for_consumption, reduce_repair_step, AbortSignal, AttemptOutcome, CheckingOutcome,
    ConsumptionEligibilityInput, Lifecycle, ModeKind, ObligationOutcome, RepairDecision,
    RepairPlan, RepairRetryReason, RepairState, RepairStepInput, RepairStopReason,
};
use verity_core::git_parse::{
    is_regular_git_mode, normalize_branch_ref_bytes, raw_diff_header_is_regular, BRANCH_REF_PREFIX,
};
use verity_core::json::JsonValue;
use verity_core::mcp::{is_valid_jsonrpc_number_id, validate_jsonrpc_id, MAX_SAFE_JSONRPC_ID};
use verity_core::pi_wire::check_record_depth_bytes;
use verity_core::watchdog::{evaluate_watchdog, WatchdogConfig, WatchdogVerdict};

#[kani::proof]
#[kani::unwind(20)]
pub fn prove_merge_decision_and_ref_laws() {
    let prefix = BRANCH_REF_PREFIX.as_bytes();
    let already_prefixed: bool = kani::any();
    let suffix_len: usize = kani::any();
    kani::assume(suffix_len <= 2);
    let b0: u8 = kani::any();
    let b1: u8 = kani::any();

    let mut input = [0u8; 16];
    let input_len = if already_prefixed {
        input[..11].copy_from_slice(prefix);
        input[11] = b0;
        input[12] = b1;
        11 + suffix_len
    } else {
        input[0] = b0;
        input[1] = b1;
        suffix_len
    };
    let raw = &input[..input_len];

    let mut buf1 = [0u8; 16];
    let norm = normalize_branch_ref_bytes(raw, &mut buf1).expect("buffer fits");
    assert!(norm.starts_with(prefix));
    if already_prefixed {
        assert_eq!(norm, raw);
    } else {
        assert_eq!(&norm[prefix.len()..], raw);
    }

    let mut buf2 = [0u8; 16];
    let norm2 = normalize_branch_ref_bytes(norm, &mut buf2).expect("buffer fits");
    assert_eq!(norm2, norm);

    let small_len: usize = kani::any();
    kani::assume(small_len <= 16);
    let mut small_buf = [0u8; 16];
    let small_res = normalize_branch_ref_bytes(raw, &mut small_buf[..small_len]);
    let expected_len = if already_prefixed {
        input_len
    } else {
        prefix.len() + input_len
    };
    assert_eq!(small_res.is_some(), small_len >= expected_len);

    kani::cover!(already_prefixed, "ref_already_prefixed_reachable");
    kani::cover!(
        !already_prefixed && suffix_len == 0,
        "ref_empty_unprefixed_reachable"
    );
    kani::cover!(
        !already_prefixed && suffix_len > 0,
        "ref_short_unprefixed_reachable"
    );
    kani::cover!(small_res.is_none(), "ref_small_buffer_none_reachable");
}

#[kani::proof]
#[kani::unwind(16)]
pub fn prove_git_raw_diff_mode_laws() {
    let old_mode: [u8; 6] = kani::any();
    let new_mode: [u8; 6] = kani::any();

    let old_ok = old_mode == *b"000000" || old_mode == *b"100644" || old_mode == *b"100755";
    let new_ok = new_mode == *b"000000" || new_mode == *b"100644" || new_mode == *b"100755";

    assert_eq!(is_regular_git_mode(&old_mode), old_ok);
    assert_eq!(is_regular_git_mode(&new_mode), new_ok);
    assert!(!is_regular_git_mode(b"120000"));
    assert!(!is_regular_git_mode(b"160000"));
    assert!(!is_regular_git_mode(b"040000"));

    kani::assume(!old_mode.contains(&b' ') && !new_mode.contains(&b' '));
    let mut header = [0u8; 14];
    header[0] = b':';
    header[1..7].copy_from_slice(&old_mode);
    header[7] = b' ';
    header[8..14].copy_from_slice(&new_mode);
    assert_eq!(raw_diff_header_is_regular(&header), old_ok && new_ok);
}

#[kani::proof]
#[kani::unwind(8)]
pub fn prove_check_record_depth_laws() {
    let max_depth: usize = kani::any();
    kani::assume(max_depth <= 3);

    let mut buf = [0u8; 4];
    let mut i = 0;
    while i < 4 {
        buf[i] = crate::pick(&[b'[', b']', b'{', b'}', b'"', b'\\', b'a']);
        i += 1;
    }
    let len: usize = kani::any();
    kani::assume(len <= 4);
    let ok = check_record_depth_bytes(&buf[..len], max_depth);

    let mut depth = 0usize;
    let mut peak = 0usize;
    let mut in_str = false;
    let mut esc = false;
    let mut j = 0;
    while j < len {
        let b = buf[j];
        if esc {
            esc = false;
        } else if in_str {
            if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else {
            match b {
                b'"' => in_str = true,
                b'[' | b'{' => {
                    depth += 1;
                    if depth > peak {
                        peak = depth;
                    }
                }
                b']' | b'}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        j += 1;
    }
    assert_eq!(ok, peak <= max_depth);

    let quoted = [b'"', b'[', b'{', b'\\', b'"', b'[', b'"'];
    assert!(check_record_depth_bytes(&quoted, 0));
}

#[kani::proof]
pub fn prove_mcp_id_validation_laws() {
    assert!(validate_jsonrpc_id(&JsonValue::Null).is_err());
    let b: bool = kani::any();
    assert!(validate_jsonrpc_id(&JsonValue::Bool(b)).is_err());

    let safe_int: i64 = kani::any();
    kani::assume(safe_int >= -9_007_199_254_740_991 && safe_int <= 9_007_199_254_740_991);
    assert!(is_valid_jsonrpc_number_id(safe_int as f64));

    assert!(!is_valid_jsonrpc_number_id(f64::NAN));
    assert!(!is_valid_jsonrpc_number_id(f64::INFINITY));
    assert!(!is_valid_jsonrpc_number_id(f64::NEG_INFINITY));
    assert!(!is_valid_jsonrpc_number_id(MAX_SAFE_JSONRPC_ID + 1.0));
    assert!(!is_valid_jsonrpc_number_id(-(MAX_SAFE_JSONRPC_ID + 1.0)));

    let frac_base: i16 = kani::any();
    let frac = (frac_base as f64) + 0.5;
    assert!(!is_valid_jsonrpc_number_id(frac));
}

#[kani::proof]
pub fn prove_background_handoff_and_abort_detachment_laws() {
    let threshold_secs: u64 = kani::any();
    let elapsed_secs: u64 = kani::any();
    assert!(!BackgroundThreshold::disabled().should_auto_background(elapsed_secs));
    assert_eq!(
        BackgroundThreshold::new(threshold_secs).should_auto_background(elapsed_secs),
        threshold_secs > 0 && elapsed_secs >= threshold_secs
    );

    let state = crate::pick(&[
        TaskRunState::Foreground,
        TaskRunState::Backgrounded,
        TaskRunState::CompletedPendingWake,
        TaskRunState::Notified,
    ]);
    assert_eq!(
        parent_abort_cancels(state),
        state == TaskRunState::Foreground
    );

    match transition_to_background(state) {
        Ok(next) => {
            assert_eq!(state, TaskRunState::Foreground);
            assert_eq!(next, TaskRunState::Backgrounded);
            assert!(!parent_abort_cancels(next));
            assert!(transition_to_background(next).is_err());

            let pending = record_completion(next);
            assert_eq!(pending, TaskRunState::CompletedPendingWake);
            assert!(!parent_abort_cancels(pending));
            assert_eq!(record_completion(pending), pending);
            assert!(transition_to_background(pending).is_err());
        }
        Err(_) => {
            assert_ne!(state, TaskRunState::Foreground);
            assert!(!parent_abort_cancels(state));
        }
    }

    let done = record_completion(state);
    assert!(!parent_abort_cancels(done));
    assert_eq!(record_completion(done), done);

    kani::cover!(
        state == TaskRunState::Foreground,
        "bg_handoff_from_foreground_reachable"
    );
    kani::cover!(
        state == TaskRunState::Backgrounded,
        "bg_handoff_already_backgrounded_rejected"
    );
}

#[kani::proof]
#[kani::unwind(5)]
pub fn prove_wake_queue_at_most_once_and_fifo_laws() {
    let ids = [1u8, 2u8, 3u8];
    let seq = [crate::pick(&ids), crate::pick(&ids), crate::pick(&ids)];
    let first_batch_cap: usize = kani::any();
    kani::assume(first_batch_cap <= 3);

    let mut queue: BoundedWakeQueue<u8, 3> = BoundedWakeQueue::new();
    let mut expected: [u8; 3] = [0; 3];
    let mut expected_len = 0usize;

    let mut i = 0;
    while i < 3 {
        let id = seq[i];
        let mut already_seen = false;
        let mut k = 0;
        while k < expected_len {
            if expected[k] == id {
                already_seen = true;
            }
            k += 1;
        }
        let accepted = queue.enqueue_once(id);
        assert_eq!(accepted, !already_seen);
        if !already_seen {
            expected[expected_len] = id;
            expected_len += 1;
        }
        i += 1;
    }

    if expected_len > 0 {
        assert!(!queue.enqueue_once(expected[0]));
    }

    let mut batch1 = [0u8; 3];
    let b1_len = queue.drain_batch(first_batch_cap, &mut batch1);
    let expected_b1 = if first_batch_cap < expected_len {
        first_batch_cap
    } else {
        expected_len
    };
    assert_eq!(b1_len, expected_b1);
    let mut j = 0;
    while j < expected_b1 {
        assert_eq!(batch1[j], expected[j]);
        assert!(!queue.enqueue_once(expected[j]));
        j += 1;
    }

    let mut batch2 = [0u8; 3];
    let b2_len = queue.drain_batch(3, &mut batch2);
    assert_eq!(b1_len + b2_len, expected_len);
    let mut m = 0;
    while m < b2_len {
        assert_eq!(batch2[m], expected[expected_b1 + m]);
        m += 1;
    }
    assert!(queue.is_empty());

    kani::cover!(
        expected_len == 3 && expected_b1 == 1,
        "wake_queue_split_batch_fifo"
    );
    kani::cover!(expected_len < 3, "wake_queue_duplicate_suppressed");
}

#[kani::proof]
pub fn prove_watchdog_monotonicity_and_hard_cap_laws() {
    let cfg = WatchdogConfig {
        inactivity_secs: kani::any(),
        hard_cap_secs: kani::any(),
    };
    let started_at_secs: u64 = kani::any();
    let last_activity_secs: u64 = kani::any();
    let now1: u64 = kani::any();
    let now2: u64 = kani::any();
    kani::assume(now1 <= now2);

    let v1 = evaluate_watchdog(cfg, started_at_secs, last_activity_secs, now1);
    let v2 = evaluate_watchdog(cfg, started_at_secs, last_activity_secs, now2);

    match v1 {
        WatchdogVerdict::HardCapTimeout => {
            assert_eq!(v2, WatchdogVerdict::HardCapTimeout);
        }
        WatchdogVerdict::InactivityTimeout => {
            assert!(matches!(
                v2,
                WatchdogVerdict::InactivityTimeout | WatchdogVerdict::HardCapTimeout
            ));
        }
        WatchdogVerdict::Continue { next_deadline_secs } => {
            assert!(next_deadline_secs <= started_at_secs.saturating_add(cfg.hard_cap_secs));
            assert!(next_deadline_secs >= now1);
        }
    }

    let reset_activity: u64 = kani::any();
    if now2.saturating_sub(started_at_secs) >= cfg.hard_cap_secs {
        assert_eq!(
            evaluate_watchdog(cfg, started_at_secs, reset_activity, now2),
            WatchdogVerdict::HardCapTimeout
        );
        assert_eq!(
            evaluate_watchdog(cfg, started_at_secs, now2, now2),
            WatchdogVerdict::HardCapTimeout
        );
    }

    kani::cover!(
        matches!(v1, WatchdogVerdict::Continue { .. }),
        "watchdog_continue_reachable"
    );
    kani::cover!(
        v1 == WatchdogVerdict::InactivityTimeout,
        "watchdog_inactivity_timeout_reachable"
    );
    kani::cover!(
        v2 == WatchdogVerdict::HardCapTimeout && cfg.inactivity_secs > 0,
        "watchdog_hard_cap_dominance_reachable"
    );
}

fn repair_state_invariant(state: &RepairState, plan: &RepairPlan) -> bool {
    let effective_reserve = plan.effective_reserve();
    let budget_ok = state.spent <= plan.initial_budget
        && state.reserved == effective_reserve.min(plan.initial_budget - state.spent)
        && state
            .spent
            .checked_add(state.reserved)
            .is_some_and(|total| total <= plan.initial_budget);
    let attempts_bound = state.attempts_used <= plan.max_attempts
        && (state.terminated
            || state.attempts_used < plan.max_attempts
            || (plan.max_attempts == 0 && state.attempts_used == 0));
    let reserve_if_active = state.terminated
        || (state.reserved == effective_reserve
            && (state.attempts_used == 0
                || plan
                    .initial_budget
                    .saturating_sub(state.spent)
                    .saturating_sub(state.reserved)
                    >= plan.min_retry_budget.max(1)));
    let published_implies_terminated = !state.published || state.terminated;

    budget_ok && attempts_bound && reserve_if_active && published_implies_terminated
}

#[kani::proof]
pub fn prove_repair_decision_budget_and_single_publication_laws() {
    let plan = RepairPlan {
        initial_budget: kani::any(),
        final_check_reserve: kani::any(),
        max_attempts: kani::any(),
        min_retry_budget: kani::any(),
    };
    let effective_reserve = plan.effective_reserve();

    // Base case: RepairState::new(plan) satisfies the full inductive invariant for any plan.
    let initial = RepairState::new(plan);
    assert_eq!(initial.spent, 0);
    assert_eq!(initial.reserved, effective_reserve);
    assert_eq!(initial.attempts_used, 0);
    assert_eq!(initial.witness_count, 0);
    assert!(!initial.published);
    assert!(!initial.terminated);
    assert!(repair_state_invariant(&initial, &plan));

    // Inductive step: assume an arbitrary state satisfying the invariant.
    let state = RepairState {
        spent: kani::any(),
        reserved: kani::any(),
        attempts_used: kani::any(),
        witness_count: kani::any(),
        published: kani::any(),
        terminated: kani::any(),
    };
    kani::assume(repair_state_invariant(&state, &plan));

    let outcome_tag: u8 = crate::pick(&[0, 1, 2, 3, 4]);
    let new_witnesses: u32 = kani::any();
    let regressed_witnesses: u32 = kani::any();
    let outcome = match outcome_tag {
        0 => AttemptOutcome::Passed,
        1 => AttemptOutcome::FailedChecks {
            new_witnesses,
            regressed_witnesses,
        },
        2 => AttemptOutcome::InfrastructureBlocked,
        3 => AttemptOutcome::Cancelled,
        _ => AttemptOutcome::TimedOut,
    };
    let input = RepairStepInput {
        outcome,
        attempt_cost: kani::any(),
        duplicate_candidate: kani::any(),
    };

    let (next, decision) = reduce_repair_step(plan, state, input);

    // (a) Full inductive invariant is preserved for any number of steps N >= 0.
    assert!(repair_state_invariant(&next, &plan));
    assert!(next.spent.checked_add(next.reserved).unwrap() <= plan.initial_budget);
    assert!(next.spent >= state.spent);
    assert!(next.attempts_used >= state.attempts_used);
    assert!(next.witness_count >= state.witness_count);

    if state.published {
        assert_eq!(
            decision,
            RepairDecision::Terminate {
                reason: RepairStopReason::AlreadyPublished,
            }
        );
        assert_eq!(next, state);
        assert!(next.published && next.terminated);
    } else if state.terminated {
        assert_eq!(
            decision,
            RepairDecision::Terminate {
                reason: RepairStopReason::AlreadyTerminated,
            }
        );
        assert_eq!(next, state);
        assert!(!next.published && next.terminated);
    } else {
        match decision {
            // (c) Publish occurs at most once and transitions to published/terminal state.
            RepairDecision::Publish => {
                assert_eq!(outcome, AttemptOutcome::Passed);
                assert!(plan.max_attempts > 0);
                assert_eq!(next.attempts_used, state.attempts_used + 1);
                assert!(next.published && next.terminated);
            }
            // (b) Retry strictly increases attempts and never publishes.
            RepairDecision::RetryPrivate {
                remaining_spendable,
                reason: _,
            } => {
                assert!(plan.max_attempts > 0);
                assert_eq!(next.attempts_used, state.attempts_used + 1);
                assert!(next.attempts_used > state.attempts_used);
                assert!(!next.published && !next.terminated);
                assert!(!input.duplicate_candidate);
                assert_eq!(next.reserved, effective_reserve);
                assert!(remaining_spendable > 0);
                assert!(remaining_spendable >= plan.min_retry_budget);
                assert_eq!(
                    next.spent + next.reserved + remaining_spendable,
                    plan.initial_budget
                );
                assert!(next.attempts_used < plan.max_attempts);
            }
            // (d) Terminate never publishes.
            RepairDecision::Terminate { .. } => {
                assert!(!next.published && next.terminated);
            }
        }

        if input.duplicate_candidate
            && plan.max_attempts > 0
            && matches!(outcome, AttemptOutcome::FailedChecks { .. })
        {
            assert_eq!(
                decision,
                RepairDecision::Terminate {
                    reason: RepairStopReason::DuplicateCandidate,
                }
            );
        }
    }

    // Non-vacuity witnesses for assumed state space and key transitions.
    kani::cover!(
        !state.published && !state.terminated && state.attempts_used > 0,
        "repair_inductive_active_midrun_reachable"
    );
    kani::cover!(
        state.published,
        "repair_inductive_already_published_reachable"
    );
    kani::cover!(
        !state.published && state.terminated,
        "repair_inductive_already_terminated_reachable"
    );
    kani::cover!(
        matches!(decision, RepairDecision::Publish),
        "repair_publish_once_reachable"
    );
    kani::cover!(
        matches!(
            decision,
            RepairDecision::RetryPrivate {
                reason: RepairRetryReason::CheckFailure,
                ..
            }
        ),
        "repair_retry_check_failure_reachable"
    );
    kani::cover!(
        matches!(
            decision,
            RepairDecision::RetryPrivate {
                reason: RepairRetryReason::WitnessRegression,
                ..
            }
        ),
        "repair_retry_witness_regression_reachable"
    );
    kani::cover!(
        matches!(
            decision,
            RepairDecision::Terminate {
                reason: RepairStopReason::DuplicateCandidate,
            }
        ),
        "repair_duplicate_candidate_stop_reachable"
    );
    kani::cover!(
        matches!(
            decision,
            RepairDecision::Terminate {
                reason: RepairStopReason::BudgetExhausted,
            }
        ),
        "repair_budget_exhausted_stop_reachable"
    );
}

#[kani::proof]
#[kani::unwind(5)]
pub fn prove_consumption_eligibility_laws() {
    let mode = crate::pick(&[
        ModeKind::Audit,
        ModeKind::Unchecked,
        ModeKind::Tested,
        ModeKind::Formal,
    ]);
    let abort = crate::pick(&[
        AbortSignal::None,
        AbortSignal::Cancelled,
        AbortSignal::TimedOut,
    ]);
    let lifecycle = crate::pick(&[
        Lifecycle::Running,
        Lifecycle::Completed,
        Lifecycle::Failed,
        Lifecycle::Cancelled,
        Lifecycle::TimedOut,
    ]);
    let checking = crate::pick(&[
        CheckingOutcome::Pending,
        CheckingOutcome::Passed,
        CheckingOutcome::Failed,
        CheckingOutcome::NotChecked,
    ]);

    let has_cand_oid: bool = kani::any();
    let cand_oid: u8 = crate::pick(&[1, 2]);
    let has_chk_oid: bool = kani::any();
    let chk_oid: u8 = crate::pick(&[1, 2]);

    let planned_len: usize = kani::any();
    kani::assume(planned_len <= 2);
    let planned_arr = [crate::pick(&[1u8, 2, 3]), crate::pick(&[1u8, 2, 3])];

    let obs_len: usize = kani::any();
    kani::assume(obs_len <= 2);
    let obs_arr = [
        ObligationOutcome {
            id: crate::pick(&[1u8, 2, 3]),
            outcome: crate::pick(&[
                CheckingOutcome::Passed,
                CheckingOutcome::Failed,
                CheckingOutcome::Pending,
            ]),
        },
        ObligationOutcome {
            id: crate::pick(&[1u8, 2, 3]),
            outcome: crate::pick(&[
                CheckingOutcome::Passed,
                CheckingOutcome::Failed,
                CheckingOutcome::Pending,
            ]),
        },
    ];

    let input = ConsumptionEligibilityInput {
        mode,
        abort,
        lifecycle,
        checking,
        candidate_oid: if has_cand_oid { Some(&cand_oid) } else { None },
        checked_oid: if has_chk_oid { Some(&chk_oid) } else { None },
        planned_obligations: &planned_arr[..planned_len],
        observed_obligations: &obs_arr[..obs_len],
    };

    let eligible = is_eligible_for_consumption(&input);

    let status_ok = abort == AbortSignal::None
        && matches!(mode, ModeKind::Tested | ModeKind::Formal)
        && lifecycle == Lifecycle::Completed
        && checking == CheckingOutcome::Passed;
    let oids_match = has_cand_oid && has_chk_oid && cand_oid == chk_oid;
    let planned_distinct = planned_len > 0 && (planned_len < 2 || planned_arr[0] != planned_arr[1]);
    let obs_valid = obs_len == planned_len
        && (obs_len < 1 || obs_arr[0].outcome == CheckingOutcome::Passed)
        && (obs_len < 2
            || (obs_arr[1].outcome == CheckingOutcome::Passed && obs_arr[0].id != obs_arr[1].id));
    let all_covered = (planned_len == 1 && obs_len == 1 && obs_arr[0].id == planned_arr[0])
        || (planned_len == 2
            && obs_len == 2
            && ((obs_arr[0].id == planned_arr[0] && obs_arr[1].id == planned_arr[1])
                || (obs_arr[0].id == planned_arr[1] && obs_arr[1].id == planned_arr[0])));

    assert_eq!(
        eligible,
        status_ok && oids_match && planned_distinct && obs_valid && all_covered
    );

    kani::cover!(eligible, "consumption_eligible_reachable");
    kani::cover!(
        !eligible && !oids_match,
        "consumption_rejected_oid_mismatch_reachable"
    );
    kani::cover!(
        !eligible && abort != AbortSignal::None,
        "consumption_rejected_aborted_reachable"
    );
    kani::cover!(
        !eligible && planned_len == 2 && obs_len == 2 && obs_arr[0].id == obs_arr[1].id,
        "consumption_rejected_duplicate_obligation_reachable"
    );
}
