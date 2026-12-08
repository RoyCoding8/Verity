#[cfg(verus_only)]
use self::proof::{
    checkpoint_law, eligible_checkpoint, entry_action_law, legacy_checkpoint, resolved_session,
};
#[cfg(verus_only)]
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;
#[cfg(verus_only)]
pub(crate) mod proof;

#[cfg_attr(verus_only, verus_verify)]
const UNRESOLVED_IDS: [&str; 3] = ["default-session", "session-new", "session-revert"];

pub const UNRESOLVED_SESSION_IDS: &[&str] = &UNRESOLVED_IDS;

#[cfg_attr(verus_only, verus_spec(result =>
    ensures match result {
        Some(id) => resolved_session(session_id@) == Some(id@),
        None => resolved_session(session_id@) is None,
    },
))]
pub fn resolved_session_id(session_id: &str) -> Option<&str> {
    let trimmed = session_id.trim_ascii();
    if trimmed.is_empty() || UNRESOLVED_IDS.contains(&trimmed) {
        None
    } else {
        Some(trimmed)
    }
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreDiffStatus {
    Added,
    Modified,
    Deleted,
    TypeChanged,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreEntryAction {
    RemoveOnly,
    RestoreOverwrite,
    RefuseIfPresent,
}

#[cfg_attr(verus_only, verus_spec(action =>
    ensures entry_action_law(status, in_target_tree, action),
    no_unwind
))]
pub fn classify_restore_entry(
    status: RestoreDiffStatus,
    in_target_tree: bool,
) -> RestoreEntryAction {
    if !in_target_tree {
        return RestoreEntryAction::RemoveOnly;
    }
    match status {
        RestoreDiffStatus::Added => RestoreEntryAction::RemoveOnly,
        RestoreDiffStatus::Modified | RestoreDiffStatus::TypeChanged => {
            RestoreEntryAction::RestoreOverwrite
        }
        RestoreDiffStatus::Deleted => RestoreEntryAction::RefuseIfPresent,
    }
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointMatch {
    Matched(usize),
    Ambiguous,
    None,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckpointCandidate<'a> {
    pub session_id: &'a str,
    pub entry_id: &'a str,
    pub valid_tree_oid: bool,
}

#[cfg_attr(verus_only, verus_spec(result =>
    ensures checkpoint_law(candidates@, lineage_session_ids@, target_entry_id, result),
))]
pub fn select_checkpoint_index(
    candidates: &[CheckpointCandidate<'_>],
    lineage_session_ids: &[&str],
    target_entry_id: &str,
) -> CheckpointMatch {
    if target_entry_id.is_empty() || is_legacy_checkpoint(target_entry_id) {
        return CheckpointMatch::None;
    }
    let mut matched: Option<usize> = None;
    let mut idx = 0usize;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            idx <= candidates@.len(),
            target_entry_id@.len() != 0,
            !legacy_checkpoint(target_entry_id.spec_bytes()),
            match matched {
                Some(i) => i < idx && eligible_checkpoint(
                    candidates@[i as int], lineage_session_ids@, target_entry_id,
                ),
                None => true,
            },
            forall|i: int| 0 <= i < idx &&
                #[trigger] eligible_checkpoint(candidates@[i], lineage_session_ids@, target_entry_id)
                ==> matched == Some(i as usize),
        decreases candidates@.len() - idx,
    ))]
    while idx < candidates.len() {
        if matches_checkpoint(&candidates[idx], lineage_session_ids, target_entry_id) {
            if let Some(previous) = matched {
                #[cfg(verus_only)]
                proof! {
                    assert(previous < idx);
                    assert(eligible_checkpoint(candidates@[idx as int], lineage_session_ids@, target_entry_id));
                }
                let _ = previous;
                return CheckpointMatch::Ambiguous;
            }
            matched = Some(idx);
        }
        idx += 1;
    }
    match matched {
        Some(i) => CheckpointMatch::Matched(i),
        None => CheckpointMatch::None,
    }
}

#[cfg_attr(verus_only, verus_spec(result =>
    ensures result == eligible_checkpoint(*candidate, lineage@, target),
))]
fn matches_checkpoint(candidate: &CheckpointCandidate<'_>, lineage: &[&str], target: &str) -> bool {
    let in_lineage = match resolved_session_id(candidate.session_id) {
        Some(session) => lineage.contains(&session),
        None => false,
    };
    candidate.valid_tree_oid
        && in_lineage
        && !is_legacy_checkpoint(candidate.entry_id)
        && candidate.entry_id == target
}

pub fn collect_ancestors(rel_path: &str) -> Vec<String> {
    let parts: Vec<&str> = rel_path
        .split(['/', '\\'])
        .filter(|segment| !segment.is_empty())
        .collect();
    if parts.len() <= 1 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(parts.len() - 1);
    let mut rel = String::new();
    for part in &parts[..parts.len() - 1] {
        if !rel.is_empty() {
            rel.push('/');
        }
        rel.push_str(part);
        out.push(rel.clone());
    }
    out
}

pub fn paths_overlap(a: &str, b: &str) -> bool {
    paths_overlap_bytes(a.as_bytes(), b.as_bytes())
}

fn is_path_sep(b: u8) -> bool {
    b == b'/' || b == b'\\'
}

pub fn paths_overlap_bytes(a: &[u8], b: &[u8]) -> bool {
    let mut ia = 0usize;
    let mut ib = 0usize;
    let mut in_seg = false;
    let mut matched_any = false;

    let max_steps = a.len().saturating_add(b.len()).saturating_add(1);
    for _ in 0..max_steps {
        if !in_seg {
            if ia < a.len() && is_path_sep(a[ia]) {
                ia += 1;
                continue;
            }
            if ib < b.len() && is_path_sep(b[ib]) {
                ib += 1;
                continue;
            }
            if ia >= a.len() || ib >= b.len() {
                return matched_any;
            }
            if a[ia] != b[ib] {
                return false;
            }
            ia += 1;
            ib += 1;
            in_seg = true;
        } else {
            let end_a = ia >= a.len() || is_path_sep(a[ia]);
            let end_b = ib >= b.len() || is_path_sep(b[ib]);
            if end_a && end_b {
                matched_any = true;
                in_seg = false;
            } else if end_a || end_b {
                return false;
            } else {
                if a[ia] != b[ib] {
                    return false;
                }
                ia += 1;
                ib += 1;
            }
        }
    }
    matched_any
}

#[cfg_attr(verus_only, verus_spec(result =>
    ensures result == legacy_checkpoint(entry_id.spec_bytes()),
    no_unwind
))]
pub fn is_legacy_checkpoint(entry_id: &str) -> bool {
    let bytes = entry_id.as_bytes();
    if bytes.len() <= 5
        || bytes[0] != b't'
        || bytes[1] != b'u'
        || bytes[2] != b'r'
        || bytes[3] != b'n'
        || bytes[4] != b'-'
    {
        return false;
    }
    let mut index = 5;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            bytes@ == entry_id.spec_bytes(),
            5 <= index <= bytes@.len(),
            bytes@.len() > 5,
            bytes@[0] == b't',
            bytes@[1] == b'u',
            bytes@[2] == b'r',
            bytes@[3] == b'n',
            bytes@[4] == b'-',
            forall|i: int| 5 <= i < index ==> b'0' <= #[trigger] bytes@[i] <= b'9',
        decreases bytes@.len() - index,
    ))]
    while index < bytes.len() {
        let byte = bytes[index];
        if !byte.is_ascii_digit() {
            #[cfg(verus_only)]
            proof! {
                assert(!(b'0' <= bytes@[index as int] <= b'9'));
            }
            return false;
        }
        index += 1;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolved_session_id_rejects_empty_and_placeholders() {
        for bad in [
            "",
            "   ",
            "default-session",
            " default-session ",
            "session-new",
            "session-revert",
        ] {
            assert_eq!(resolved_session_id(bad), None, "should reject {bad:?}");
        }
        assert_eq!(resolved_session_id("sess-1"), Some("sess-1"));
        assert_eq!(resolved_session_id("  Parent  "), Some("Parent"));
    }

    #[test]
    fn classify_restore_entry_matches_snapshot_policy() {
        assert_eq!(
            classify_restore_entry(RestoreDiffStatus::Added, false),
            RestoreEntryAction::RemoveOnly
        );
        assert_eq!(
            classify_restore_entry(RestoreDiffStatus::Added, true),
            RestoreEntryAction::RemoveOnly
        );
        assert_eq!(
            classify_restore_entry(RestoreDiffStatus::Modified, true),
            RestoreEntryAction::RestoreOverwrite
        );
        assert_eq!(
            classify_restore_entry(RestoreDiffStatus::TypeChanged, true),
            RestoreEntryAction::RestoreOverwrite
        );
        assert_eq!(
            classify_restore_entry(RestoreDiffStatus::Deleted, true),
            RestoreEntryAction::RefuseIfPresent
        );
        assert_eq!(
            classify_restore_entry(RestoreDiffStatus::Deleted, false),
            RestoreEntryAction::RemoveOnly
        );
    }

    #[test]
    fn select_checkpoint_index_enforces_lineage_uniqueness_and_rejects_legacy() {
        let lineage = ["sess-child", "sess-parent"];
        let candidates = [
            CheckpointCandidate {
                session_id: "sess-other",
                entry_id: "entry-1",
                valid_tree_oid: true,
            },
            CheckpointCandidate {
                session_id: "sess-parent",
                entry_id: "entry-1",
                valid_tree_oid: true,
            },
            CheckpointCandidate {
                session_id: "sess-child",
                entry_id: "turn-0",
                valid_tree_oid: true,
            },
        ];
        assert_eq!(
            select_checkpoint_index(&candidates, &lineage, "entry-1"),
            CheckpointMatch::Matched(1)
        );
        assert_eq!(
            select_checkpoint_index(&candidates, &lineage, "turn-0"),
            CheckpointMatch::None
        );

        let ambiguous = [
            CheckpointCandidate {
                session_id: "sess-child",
                entry_id: "entry-2",
                valid_tree_oid: true,
            },
            CheckpointCandidate {
                session_id: "sess-parent",
                entry_id: "entry-2",
                valid_tree_oid: true,
            },
        ];
        assert_eq!(
            select_checkpoint_index(&ambiguous, &lineage, "entry-2"),
            CheckpointMatch::Ambiguous
        );
    }

    #[test]
    fn collect_ancestors_handles_forward_and_backslashes() {
        assert_eq!(collect_ancestors(""), Vec::<String>::new());
        assert_eq!(collect_ancestors("file.txt"), Vec::<String>::new());
        assert_eq!(collect_ancestors("a/b/c.txt"), vec!["a", "a/b"]);
        assert_eq!(collect_ancestors("a\\b\\c.txt"), vec!["a", "a/b"]);
        assert_eq!(collect_ancestors("a\\b/c\\d.rs"), vec!["a", "a/b", "a/b/c"]);
    }

    #[test]
    fn paths_overlap_is_reflexive_symmetric_and_separator_invariant() {
        assert!(!paths_overlap("", ""));
        assert!(!paths_overlap("", "a"));
        assert!(!paths_overlap("/", "a"));
        assert!(!paths_overlap("a/b", "a/bc"));
        assert!(!paths_overlap("a/b", "a/c"));

        assert!(paths_overlap("a/b", "a/b"));
        assert!(paths_overlap("a/b", "a\\b"));
        assert!(paths_overlap("a/b", "a\\b\\c.txt"));
        assert!(paths_overlap("a\\b\\c.txt", "a/b"));
        assert!(paths_overlap("a", "a/b/c"));
    }

    #[test]
    fn is_legacy_checkpoint_matches_only_turn_digits() {
        assert!(is_legacy_checkpoint("turn-0"));
        assert!(is_legacy_checkpoint("turn-123"));
        assert!(!is_legacy_checkpoint("turn-"));
        assert!(!is_legacy_checkpoint("turn-1a"));
        assert!(!is_legacy_checkpoint("entry-1"));
        assert!(!is_legacy_checkpoint(""));
    }
}
