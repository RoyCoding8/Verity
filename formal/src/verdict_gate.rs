use verity_core::{
    classify_kani_core, validate_kani_export_summary_core, CheckKind, CheckStatus, KaniCheckRef,
    VerdictReason, VerdictStatus,
};

fn any_check_ref() -> KaniCheckRef<'static> {
    KaniCheckRef {
        kind: crate::pick(&[CheckKind::Assertion, CheckKind::Cover, CheckKind::Safety]),
        description: crate::pick(&["p", "c", "other"]),
        status: crate::pick(&[
            CheckStatus::Success,
            CheckStatus::Failure,
            CheckStatus::Unreachable,
            CheckStatus::Undetermined,
            CheckStatus::Satisfied,
            CheckStatus::Unsatisfiable,
        ]),
    }
}

#[kani::proof]
#[kani::unwind(5)]
pub fn prove_verdict_and_hygiene_gate() {
    let checks_buf = [any_check_ref(), any_check_ref(), any_check_ref()];
    let len: usize = kani::any();
    kani::assume(len <= checks_buf.len());
    let checks = &checks_buf[..len];
    let probe_names = [
        if kani::any() { "p" } else { "c" },
        if kani::any() { "p" } else { "c" },
    ];
    let probe_count: usize = kani::any();
    kani::assume(probe_count <= probe_names.len());
    let expected_probes = &probe_names[..probe_count];
    let named: bool = kani::any();
    let should_panic: bool = kani::any();
    let solver_error: bool = kani::any();
    let verdict = classify_kani_core(named, should_panic, solver_error, checks, expected_probes);

    let successes = checks
        .iter()
        .filter(|check| {
            matches!(check.kind, CheckKind::Assertion | CheckKind::Safety)
                && check.status == CheckStatus::Success
        })
        .count();
    let all_checks_acceptable = checks.iter().all(|check| {
        matches!(
            (check.kind, check.status),
            (
                CheckKind::Assertion | CheckKind::Safety,
                CheckStatus::Success
            ) | (CheckKind::Safety, CheckStatus::Unreachable)
                | (CheckKind::Cover, CheckStatus::Satisfied)
        )
    });
    let unique_expected_covers = expected_probes.iter().enumerate().all(|(idx, expected)| {
        expected_probes
            .iter()
            .enumerate()
            .all(|(other, name)| other == idx || name != expected)
            && checks
                .iter()
                .filter(|check| check.kind == CheckKind::Cover && check.description == *expected)
                .count()
                == 1
    });
    let metadata_valid = named && !should_panic && !solver_error;
    let should_pass =
        metadata_valid && successes > 0 && all_checks_acceptable && unique_expected_covers;
    assert_eq!(verdict.status == VerdictStatus::Pass, should_pass);

    let first_failure = checks.iter().position(|check| {
        matches!(check.kind, CheckKind::Assertion | CheckKind::Safety)
            && check.status == CheckStatus::Failure
    });
    if !named || should_panic {
        assert_eq!(verdict.status, VerdictStatus::InvalidReport);
        assert_eq!(verdict.reason, VerdictReason::InvalidMetadataOrShouldPanic);
    } else if solver_error {
        assert_eq!(verdict.status, VerdictStatus::Inconclusive);
        assert_eq!(verdict.reason, VerdictReason::SolverError);
    } else if let Some(check_index) = first_failure {
        assert_eq!(verdict.status, VerdictStatus::Counterexample);
        assert_eq!(verdict.reason, VerdictReason::CheckFailed { check_index });
    } else if all_checks_acceptable && !unique_expected_covers && successes > 0 {
        assert_eq!(verdict.status, VerdictStatus::InvalidReport);
        assert!(matches!(
            verdict.reason,
            VerdictReason::ProbeMatchCountMismatch { .. }
        ));
    }
    let expected_probes_satisfied = if probe_count == 0 {
        checks
            .iter()
            .filter(|check| check.kind == CheckKind::Cover && check.status == CheckStatus::Satisfied)
            .count()
    } else {
        probe_count
    };
    if should_pass {
        assert_eq!(verdict.checks_passed, successes);
        assert_eq!(verdict.probes_satisfied, expected_probes_satisfied);
        assert_eq!(verdict.reason, VerdictReason::AllPassed);
    }

    kani::cover!(
        verdict.status == VerdictStatus::Pass
            && probe_count == 2
            && probe_names[0] != probe_names[1],
        "verdict_accept_two_distinct_probes"
    );
    kani::cover!(
        metadata_valid && len == 0 && verdict.status == VerdictStatus::InvalidReport,
        "vacuous_empty_rejected"
    );
    kani::cover!(
        matches!(verdict.reason, VerdictReason::CoverUnsatisfied { .. }),
        "cover_unsatisfied_rejected"
    );
    kani::cover!(
        successes > 0 && matches!(verdict.reason, VerdictReason::CheckFailed { .. }),
        "failure_overrides_pass"
    );
    kani::cover!(
        matches!(verdict.reason, VerdictReason::AssertionUnreachable { .. }),
        "unreachable_assertion_rejected"
    );
    kani::cover!(
        matches!(
            verdict.reason,
            VerdictReason::ProbeMatchCountMismatch {
                matched_count: 0,
                ..
            }
        ) && successes > 0,
        "missing_required_probe_rejected"
    );
    kani::cover!(
        matches!(
            verdict.reason,
            VerdictReason::ProbeMatchCountMismatch {
                matched_count: 2,
                ..
            }
        ) && successes > 0,
        "duplicate_required_probe_rejected"
    );
}

#[kani::proof]
pub fn prove_kani_export_summary_gate_laws() {
    let exit_ok: bool = kani::any();
    let total_properties: usize = kani::any();
    let checks_len: usize = kani::any();
    let verified: usize = kani::any();
    let failed: usize = kani::any();
    let undetermined: usize = kani::any();
    let unreachable: usize = kani::any();
    let has_passing_assertion: bool = kani::any();
    let has_unwind_or_recursion: bool = kani::any();

    let res = validate_kani_export_summary_core(
        exit_ok,
        total_properties,
        checks_len,
        verified,
        failed,
        undetermined,
        unreachable,
        has_passing_assertion,
        has_unwind_or_recursion,
    );

    let sum_matches = verified
        .checked_add(failed)
        .and_then(|s| s.checked_add(undetermined))
        .and_then(|s| s.checked_add(unreachable))
        == Some(total_properties);

    let should_pass = exit_ok
        && total_properties == checks_len
        && sum_matches
        && failed == 0
        && undetermined == 0
        && !has_unwind_or_recursion
        && has_passing_assertion
        && verified > 0;

    assert_eq!(res.is_ok(), should_pass);
    if !exit_ok
        || total_properties != checks_len
        || !sum_matches
        || failed > 0
        || undetermined > 0
        || has_unwind_or_recursion
        || !has_passing_assertion
        || verified == 0
    {
        assert!(res.is_err());
    }

    kani::cover!(res.is_ok(), "summary_gate_accept_reachable");
    kani::cover!(
        res.is_ok() && unreachable > 0,
        "summary_gate_accept_with_unreachable_reachable"
    );
    kani::cover!(!exit_ok && res.is_err(), "summary_gate_reject_exit_not_ok");
    kani::cover!(
        exit_ok && total_properties != checks_len && res.is_err(),
        "summary_gate_reject_checks_len_mismatch"
    );
    kani::cover!(
        exit_ok && total_properties == checks_len && !sum_matches && res.is_err(),
        "summary_gate_reject_sum_mismatch"
    );
    kani::cover!(
        exit_ok && total_properties == checks_len && sum_matches && failed > 0 && res.is_err(),
        "summary_gate_reject_failed"
    );
    kani::cover!(
        exit_ok
            && total_properties == checks_len
            && sum_matches
            && failed == 0
            && undetermined > 0
            && res.is_err(),
        "summary_gate_reject_undetermined"
    );
    kani::cover!(
        exit_ok
            && total_properties == checks_len
            && sum_matches
            && failed == 0
            && undetermined == 0
            && has_unwind_or_recursion
            && res.is_err(),
        "summary_gate_reject_unwind_or_recursion"
    );
    kani::cover!(
        exit_ok
            && total_properties == checks_len
            && sum_matches
            && failed == 0
            && undetermined == 0
            && !has_unwind_or_recursion
            && !has_passing_assertion
            && res.is_err(),
        "summary_gate_reject_missing_assertion"
    );
}
