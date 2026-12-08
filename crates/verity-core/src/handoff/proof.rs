use super::{GateError, HandoffApprovalError, SpecDigest, VerdictStatus};
use vstd::prelude::*;

verus! {
    pub open spec fn approval_law(
        expected: SpecDigest,
        approved: SpecDigest,
        violations: nat,
        verdict: VerdictStatus,
        result: Result<(), HandoffApprovalError>,
    ) -> bool {
        let matching = expected.digest_bytes() =~= approved.digest_bytes();
        match result {
            Ok(()) => matching && violations == 0 && verdict is Pass,
            Err(HandoffApprovalError::DigestMismatch) => !matching,
            Err(HandoffApprovalError::Gate(GateError::HygieneFailed(count))) =>
                matching && violations != 0 && count == violations,
            Err(HandoffApprovalError::Gate(GateError::VerdictNotPass(status))) =>
                matching && violations == 0 && !(verdict is Pass) && status == verdict,
        }
    }
}
