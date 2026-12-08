use crate::types::RelPath;
use std::fmt;

#[cfg(verus_only)]
use self::proof::{
    approved_path, matches_prefix, path_bytes, scope_error, scope_result, stable_path_view,
    within_prefix,
};
#[cfg(verus_only)]
use vstd::prelude::*;
#[cfg(verus_only)]
use vstd::string::StringSliceAdditionalSpecFns;
#[cfg(verus_only)]
pub(crate) mod proof;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeError {
    EmptyDiff,
    OutsideWriteScope(RelPath),
    ForbiddenPath(RelPath),
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeViolationKind {
    EmptyDiff,
    OutsideWriteScope { index: usize },
    ForbiddenPath { index: usize },
}

impl fmt::Display for ScopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScopeError::EmptyDiff => write!(f, "write task produced an empty diff"),
            ScopeError::OutsideWriteScope(p) => {
                write!(
                    f,
                    "changed path '{}' is outside approved write scope",
                    p.as_str()
                )
            }
            ScopeError::ForbiddenPath(p) => {
                write!(f, "changed path '{}' hits a forbidden path", p.as_str())
            }
        }
    }
}

impl std::error::Error for ScopeError {}

#[cfg_attr(verus_only, verus_spec(result =>
    ensures result == within_prefix(path@, prefix@),
    no_unwind
))]
pub fn within_bytes(path: &[u8], prefix: &[u8]) -> bool {
    if prefix.is_empty() || path.len() < prefix.len() {
        return false;
    }
    let mut i = 0usize;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            i <= prefix@.len() <= path@.len(),
            0 < prefix@.len(),
            forall|j: int| 0 <= j < i ==> path@[j] == prefix@[j],
        decreases prefix@.len() - i,
    ))]
    while i < prefix.len() {
        if path[i] != prefix[i] {
            return false;
        }
        i += 1;
    }
    path.len() == prefix.len() || path[prefix.len()] == b'/'
}

#[cfg_attr(verus_only, verus_spec(result =>
    ensures result == within_prefix(path.spec_bytes(), prefix.spec_bytes()),
    no_unwind
))]
pub fn within_str(path: &str, prefix: &str) -> bool {
    within_bytes(path.as_bytes(), prefix.as_bytes())
}

#[cfg_attr(verus_only, verus_spec(result =>
    requires stable_path_view::<P>(),
    ensures result == matches_prefix(path.spec_bytes(), prefixes@),
    no_unwind
))]
fn matches_scope<P: AsRef<str>>(path: &str, prefixes: &[P]) -> bool {
    let mut index = 0usize;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            stable_path_view::<P>(),
            index <= prefixes@.len(),
            forall|i: int| 0 <= i < index ==>
                !within_prefix(path.spec_bytes(), #[trigger] path_bytes(&prefixes@[i])),
        decreases prefixes@.len() - index,
    ))]
    while index < prefixes.len() {
        if within_str(path, prefixes[index].as_ref()) {
            #[cfg(verus_only)]
            proof! {
                assert(within_prefix(path.spec_bytes(), path_bytes(&prefixes@[index as int])));
            }
            return true;
        }
        index += 1;
    }
    false
}

#[cfg_attr(verus_only, verus_spec(result =>
    requires stable_path_view::<P>(),
    ensures scope_result(result, changed_paths@, write_scope@, forbidden@),
    no_unwind
))]
pub fn check_scope_core<P: AsRef<str>>(
    changed_paths: &[P],
    write_scope: &[P],
    forbidden: &[P],
) -> Result<(), ScopeViolationKind> {
    if changed_paths.is_empty() {
        return Err(ScopeViolationKind::EmptyDiff);
    }
    let mut index = 0usize;
    #[cfg_attr(verus_only, verus_spec(
        invariant
            stable_path_view::<P>(),
            0 < changed_paths@.len(),
            index <= changed_paths@.len(),
            forall|i: int| 0 <= i < index ==>
                approved_path(#[trigger] path_bytes(&changed_paths@[i]), write_scope@, forbidden@),
        decreases changed_paths@.len() - index,
    ))]
    while index < changed_paths.len() {
        let path = changed_paths[index].as_ref();
        if matches_scope(path, forbidden) {
            return Err(ScopeViolationKind::ForbiddenPath { index });
        }
        if !matches_scope(path, write_scope) {
            return Err(ScopeViolationKind::OutsideWriteScope { index });
        }
        index += 1;
    }
    Ok(())
}

#[cfg_attr(verus_only, verus_spec(result =>
    ensures scope_error(result, changed_paths@, write_scope@, forbidden@),
))]
pub fn check_scope(
    changed_paths: &[RelPath],
    write_scope: &[RelPath],
    forbidden: &[RelPath],
) -> Result<(), ScopeError> {
    match check_scope_core(changed_paths, write_scope, forbidden) {
        Ok(()) => Ok(()),
        Err(ScopeViolationKind::EmptyDiff) => Err(ScopeError::EmptyDiff),
        Err(ScopeViolationKind::ForbiddenPath { index }) => {
            Err(ScopeError::ForbiddenPath(changed_paths[index].clone()))
        }
        Err(ScopeViolationKind::OutsideWriteScope { index }) => {
            Err(ScopeError::OutsideWriteScope(changed_paths[index].clone()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{check_scope_core, ScopeViolationKind};

    #[test]
    fn scope_decision_smoke_cases() {
        use ScopeViolationKind::*;
        type Case<'a> = (
            &'a str,
            &'a [&'a str],
            &'a [&'a str],
            &'a [&'a str],
            Result<(), ScopeViolationKind>,
        );
        let cases: &[Case<'_>] = &[
            ("empty diff", &[], &["a/b"], &["a/b/s"], Err(EmptyDiff)),
            ("exact allowed", &["a/b"], &["a/b"], &[], Ok(())),
            (
                "nested allowed",
                &["a/b/c", "r/x"],
                &["a/b", "r"],
                &["a/b/s"],
                Ok(()),
            ),
            (
                "forbidden overrides allowed (exact)",
                &["a/b/s"],
                &["a/b"],
                &["a/b/s"],
                Err(ForbiddenPath { index: 0 }),
            ),
            (
                "forbidden overrides allowed (nested)",
                &["a/b/c", "a/b/s/x"],
                &["a/b"],
                &["a/b/s"],
                Err(ForbiddenPath { index: 1 }),
            ),
            (
                "forbidden precedes out-of-scope",
                &["r"],
                &["a/b"],
                &["r"],
                Err(ForbiddenPath { index: 0 }),
            ),
            (
                "out-of-scope reports index",
                &["a/b/c", "r"],
                &["a/b"],
                &[],
                Err(OutsideWriteScope { index: 1 }),
            ),
            (
                "empty write scope rejects path",
                &["a/b"],
                &[],
                &[],
                Err(OutsideWriteScope { index: 0 }),
            ),
            (
                "component boundary blocks sibling allowed",
                &["a/b_2/c"],
                &["a/b"],
                &[],
                Err(OutsideWriteScope { index: 0 }),
            ),
            (
                "component boundary skips sibling forbidden",
                &["a/b_2/c"],
                &["a/b_2"],
                &["a/b"],
                Ok(()),
            ),
            (
                "empty prefix never matches",
                &["a/b"],
                &[""],
                &[""],
                Err(OutsideWriteScope { index: 0 }),
            ),
        ];
        for &(name, changed, allowed, forbidden, expected) in cases {
            assert_eq!(
                check_scope_core(changed, allowed, forbidden),
                expected,
                "{name}"
            );
        }
    }
}
