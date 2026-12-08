use verity_core::check_policy::accept_counts_core;

#[kani::proof]
pub fn prove_accept_counts_and_policy_laws() {
    let executed: usize = kani::any();
    let failed: usize = kani::any();
    let skipped: usize = kani::any();
    let success: bool = kani::any();

    let accepted = accept_counts_core(executed, failed, skipped, success);
    let expected = success && executed > 0 && failed == 0 && skipped == 0;
    assert_eq!(accepted, expected);

    kani::cover!(accepted, "accept_counts_pass");
    kani::cover!(!accepted && !success, "accept_counts_process_fail");
    kani::cover!(
        !accepted && success && executed == 0,
        "accept_counts_zero_executed"
    );
    kani::cover!(!accepted && success && failed > 0, "accept_counts_failed");
    kani::cover!(!accepted && success && skipped > 0, "accept_counts_skipped");
}
