use super::{CheckpointCandidate, CheckpointMatch, RestoreDiffStatus, RestoreEntryAction};
use vstd::prelude::*;
use vstd::string::StringSliceAdditionalSpecFns;

verus! {
    pub open spec fn entry_action_law(
        status: RestoreDiffStatus, in_target: bool, action: RestoreEntryAction,
    ) -> bool {
        &&& (action is RemoveOnly) == (!in_target || status is Added)
        &&& (action is RestoreOverwrite) == (in_target && (status is Modified || status is TypeChanged))
        &&& (action is RefuseIfPresent) == (in_target && status is Deleted)
    }

    pub open spec fn legacy_checkpoint(bytes: Seq<u8>) -> bool {
        &&& bytes.len() > 5
        &&& bytes[0] == b't' && bytes[1] == b'u' && bytes[2] == b'r'
            && bytes[3] == b'n' && bytes[4] == b'-'
        &&& forall|i: int| 5 <= i < bytes.len() ==> b'0' <= #[trigger] bytes[i] <= b'9'
    }

    pub open spec fn ascii_whitespace(c: char) -> bool {
        c == ' ' || c == '\t' || c == '\n' || c == '\x0c' || c == '\r'
    }

    pub open spec fn ascii_trimmed(chars: Seq<char>) -> Seq<char> {
        let (start, end) = choose|start: int, end: int| {
            &&& 0 <= start <= end <= chars.len()
            &&& forall|i: int| 0 <= i < start || end <= i < chars.len() ==>
                ascii_whitespace(#[trigger] chars[i])
            &&& (start < end ==>
                !ascii_whitespace(#[trigger] chars[start]) && !ascii_whitespace(#[trigger] chars[end - 1]))
        };
        chars.subrange(start, end)
    }

    pub assume_specification[str::trim_ascii](text: &str) -> (trimmed: &str)
        ensures trimmed@ == ascii_trimmed(text@),
        no_unwind;

    pub assume_specification[u8::is_ascii_digit](byte: &u8) -> (result: bool)
        ensures result == (b'0' <= *byte <= b'9'),
        no_unwind;

    pub open spec fn session_member(sessions: Seq<&str>, id: Seq<char>) -> bool {
        exists|i: int| 0 <= i < sessions.len() && #[trigger] sessions[i]@ == id
    }

    pub open spec fn resolved_session(chars: Seq<char>) -> Option<Seq<char>> {
        let trimmed = ascii_trimmed(chars);
        if trimmed.len() == 0 || trimmed == "default-session"@ || trimmed == "session-new"@
            || trimmed == "session-revert"@ {
            None
        } else {
            Some(trimmed)
        }
    }

    pub open spec fn eligible_checkpoint(
        candidate: CheckpointCandidate<'_>, lineage: Seq<&str>, target: &str,
    ) -> bool {
        &&& candidate.valid_tree_oid
        &&& match resolved_session(candidate.session_id@) {
            Some(session) => session_member(lineage, session),
            None => false,
        }
        &&& !legacy_checkpoint(candidate.entry_id.spec_bytes())
        &&& candidate.entry_id@ == target@
    }

    pub open spec fn checkpoint_law(
        candidates: Seq<CheckpointCandidate<'_>>, lineage: Seq<&str>, target: &str,
        result: CheckpointMatch,
    ) -> bool {
        if target@.len() == 0 || legacy_checkpoint(target.spec_bytes()) {
            result is None
        } else {
            match result {
                CheckpointMatch::None => forall|i: int| 0 <= i < candidates.len() ==>
                    !#[trigger] eligible_checkpoint(candidates[i], lineage, target),
                CheckpointMatch::Matched(index) => {
                    &&& index < candidates.len()
                    &&& eligible_checkpoint(candidates[index as int], lineage, target)
                    &&& forall|i: int| 0 <= i < candidates.len() &&
                        #[trigger] eligible_checkpoint(candidates[i], lineage, target)
                        ==> i == index
                }
                CheckpointMatch::Ambiguous => exists|i: int, j: int| {
                    &&& 0 <= i < j < candidates.len()
                    &&& #[trigger] eligible_checkpoint(candidates[i], lineage, target)
                    &&& #[trigger] eligible_checkpoint(candidates[j], lineage, target)
                },
            }
        }
    }
}
