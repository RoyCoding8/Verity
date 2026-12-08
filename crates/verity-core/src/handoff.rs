#[cfg(verus_only)]
use self::proof::approval_law;
use crate::hygiene::{hygiene_lint_lean, hygiene_lint_rust};
use crate::types::{CommitOid, RelPath, SpecDigest, TaskId, VerifierKind};
use crate::verdict::{
    can_approve_gate_core, CheckerVerdict, GateError, HygieneReport, VerdictStatus,
};
#[cfg(verus_only)]
use vstd::prelude::*;
#[cfg(verus_only)]
pub(crate) mod proof;

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecHandoff {
    pub candidate_commit: CommitOid,
    pub changed_paths: Vec<RelPath>,
    pub extracted_spec: String,
    pub back_translation: Option<String>,
    pub hygiene: HygieneReport,
    pub verdict: CheckerVerdict,
    pub spec_digest: SpecDigest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedHandoff {
    pub task_id: TaskId,
    pub base_commit: CommitOid,
    pub verifier: VerifierKind,
    pub handoff: SpecHandoff,
}

#[cfg_attr(verus_only, verus_verify)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandoffApprovalError {
    DigestMismatch,
    Gate(GateError),
}

#[cfg_attr(verus_only, verus_spec(result =>
    ensures approval_law(
        expected_digest, approved_digest, hygiene_violations as nat, verdict_status, result,
    ),
))]
pub fn can_approve_with_digest_core(
    expected_digest: SpecDigest,
    approved_digest: SpecDigest,
    hygiene_violations: usize,
    verdict_status: VerdictStatus,
) -> Result<(), HandoffApprovalError> {
    if expected_digest.as_bytes() != approved_digest.as_bytes() {
        return Err(HandoffApprovalError::DigestMismatch);
    }
    match can_approve_gate_core(hygiene_violations, verdict_status) {
        Ok(()) => Ok(()),
        Err(error) => Err(HandoffApprovalError::Gate(error)),
    }
}

#[cfg_attr(verus_only, verus_spec(result =>
    ensures approval_law(
        handoff.spec_digest, *approved_digest, handoff.hygiene.violations@.len(),
        handoff.verdict.status, result,
    ),
))]
pub fn can_approve_with_digest(
    handoff: &SpecHandoff,
    approved_digest: &SpecDigest,
) -> Result<(), HandoffApprovalError> {
    can_approve_with_digest_core(
        handoff.spec_digest,
        *approved_digest,
        handoff.hygiene.violations.len(),
        handoff.verdict.status,
    )
}

pub fn extract_spec_only(verifier: VerifierKind, files: &[(RelPath, String)]) -> String {
    let mut sections = Vec::new();
    for (rel, content) in files {
        let mut kept = Vec::new();
        for (idx, line) in content.lines().enumerate() {
            let trimmed = line.trim();
            let include = match verifier {
                VerifierKind::RustKani => {
                    trimmed.starts_with("pub fn ")
                        || trimmed.starts_with("pub struct ")
                        || trimmed.starts_with("pub enum ")
                        || trimmed.starts_with("#[kani::")
                        || trimmed.contains("kani::assume(")
                        || trimmed.contains("kani::cover!(")
                        || trimmed.starts_with("assert!(")
                        || trimmed.starts_with("assert_eq!(")
                }
                VerifierKind::Lean4Comparator => {
                    trimmed.starts_with("structure ")
                        || trimmed.starts_with("inductive ")
                        || trimmed.starts_with("theorem ")
                        || trimmed.starts_with("lemma ")
                        || trimmed.starts_with("def ")
                        || trimmed.starts_with("axiom ")
                }
            };
            if include {
                let sanitized = match verifier {
                    VerifierKind::Lean4Comparator => {
                        if let Some(pos) = trimmed.find(":= by") {
                            trimmed[..pos].trim_end().to_string()
                        } else {
                            trimmed.to_string()
                        }
                    }
                    VerifierKind::RustKani => trimmed.to_string(),
                };
                kept.push(format!("{}: {}", idx + 1, sanitized));
            }
        }
        if !kept.is_empty() {
            sections.push(format!("// {}\n{}", rel.as_str(), kept.join("\n")));
        }
    }
    sections.join("\n\n")
}

pub fn build_spec_handoff(
    candidate_commit: CommitOid,
    files: &[(RelPath, String)],
    verifier: VerifierKind,
    verdict: CheckerVerdict,
    back_translation: Option<String>,
) -> SpecHandoff {
    let mut violations = Vec::new();
    let mut changed_paths = Vec::with_capacity(files.len());

    for (rel, src) in files {
        changed_paths.push(rel.clone());
        let report = match verifier {
            VerifierKind::RustKani => hygiene_lint_rust(rel.as_str(), src),
            VerifierKind::Lean4Comparator => hygiene_lint_lean(rel.as_str(), src),
        };
        violations.extend(report.violations);
    }

    let hygiene = HygieneReport { violations };
    let extracted_spec = extract_spec_only(verifier, files);
    let spec_digest = candidate_spec_digest(
        &candidate_commit,
        &changed_paths,
        verifier,
        &verdict,
        &hygiene,
        &extracted_spec,
        back_translation.as_deref(),
    );

    SpecHandoff {
        candidate_commit,
        changed_paths,
        extracted_spec,
        back_translation,
        hygiene,
        verdict,
        spec_digest,
    }
}

fn push_digest_field(buf: &mut String, value: &str) {
    use std::fmt::Write;
    let _ = writeln!(buf, "{}:{value}", value.len());
}

pub fn candidate_spec_digest(
    candidate: &CommitOid,
    changed_paths: &[RelPath],
    verifier: VerifierKind,
    verdict: &CheckerVerdict,
    hygiene: &HygieneReport,
    spec: &str,
    back_translation: Option<&str>,
) -> SpecDigest {
    use std::fmt::Write;
    let mut preimage = String::from("verity-handoff-v4\n");
    push_digest_field(&mut preimage, candidate.as_str());
    let _ = writeln!(preimage, "paths:{}", changed_paths.len());
    for path in changed_paths {
        push_digest_field(&mut preimage, path.as_str());
    }
    push_digest_field(&mut preimage, verifier_kind_str(verifier));
    push_digest_field(&mut preimage, verdict_status_str(verdict.status));
    push_digest_field(&mut preimage, &verdict.reason);
    let _ = writeln!(
        preimage,
        "{}\n{}\n{}\nviolations:{}",
        verdict.checks_passed,
        verdict.probes_satisfied,
        hygiene.is_clean(),
        hygiene.violations.len(),
    );
    for violation in &hygiene.violations {
        push_digest_field(&mut preimage, &violation.rule);
        push_digest_field(&mut preimage, &violation.path);
        let _ = writeln!(preimage, "{}", violation.line);
        push_digest_field(&mut preimage, &violation.detail);
    }
    match back_translation {
        Some(text) => {
            let _ = writeln!(preimage, "some");
            push_digest_field(&mut preimage, text);
        }
        None => {
            let _ = writeln!(preimage, "none");
        }
    }
    push_digest_field(&mut preimage, spec);
    SpecDigest::of_spec(&preimage)
}

pub fn persisted_handoff_digest(
    task_id: &TaskId,
    base_commit: &CommitOid,
    spec_digest: &SpecDigest,
) -> SpecDigest {
    let mut preimage = String::from("verity-persisted-handoff-v1\n");
    push_digest_field(&mut preimage, task_id.as_str());
    push_digest_field(&mut preimage, base_commit.as_str());
    push_digest_field(&mut preimage, &spec_digest.to_hex());
    SpecDigest::of_spec(&preimage)
}

pub fn verifier_kind_str(verifier: VerifierKind) -> &'static str {
    match verifier {
        VerifierKind::RustKani => "kani",
        VerifierKind::Lean4Comparator => "lean",
    }
}

pub fn parse_verifier_kind(raw: &str) -> Result<VerifierKind, String> {
    match raw {
        "kani" | "rust-kani" | "rust" => Ok(VerifierKind::RustKani),
        "lean" | "lean4" | "lean4-comparator" => Ok(VerifierKind::Lean4Comparator),
        other => Err(format!(
            "unsupported verifier '{}' (expected 'kani' or 'lean')",
            other
        )),
    }
}

pub fn verdict_status_str(status: VerdictStatus) -> &'static str {
    match status {
        VerdictStatus::Pass => "pass",
        VerdictStatus::Counterexample => "counterexample",
        VerdictStatus::Inconclusive => "inconclusive",
        VerdictStatus::InvalidReport => "invalid_report",
    }
}

pub fn parse_verdict_status(raw: &str) -> Result<VerdictStatus, String> {
    match raw {
        "pass" => Ok(VerdictStatus::Pass),
        "counterexample" => Ok(VerdictStatus::Counterexample),
        "inconclusive" => Ok(VerdictStatus::Inconclusive),
        "invalid_report" => Ok(VerdictStatus::InvalidReport),
        other => Err(format!("unknown verdict status '{}'", other)),
    }
}

#[cfg(not(verus_only))]
mod json_codec {
    use super::{
        candidate_spec_digest, parse_verdict_status, parse_verifier_kind, persisted_handoff_digest,
        verdict_status_str, verifier_kind_str, PersistedHandoff, SpecHandoff,
    };
    use crate::mcp::MAX_SAFE_JSONRPC_ID;
    use crate::types::{CommitOid, RelPath, SpecDigest, TaskId};
    use crate::verdict::{CheckerVerdict, HygieneReport, HygieneViolation};
    use serde::{Deserialize, Serialize};

    #[derive(Serialize, Deserialize)]
    struct ViolationDto {
        rule: String,
        path: String,
        line: usize,
        detail: String,
    }

    #[derive(Serialize, Deserialize)]
    struct HygieneDto {
        #[serde(default)]
        clean: Option<bool>,
        violations: Vec<ViolationDto>,
    }

    #[derive(Serialize, Deserialize)]
    struct VerdictDto {
        status: String,
        reason: String,
        checks_passed: usize,
        probes_satisfied: usize,
    }

    #[derive(Serialize, Deserialize)]
    struct PersistedHandoffDto {
        task_id: String,
        base_commit: String,
        verifier: String,
        candidate_commit: String,
        changed_paths: Vec<String>,
        extracted_spec: String,
        #[serde(default)]
        back_translation: Option<String>,
        hygiene: HygieneDto,
        verdict: VerdictDto,
        spec_digest: String,
        record_digest: String,
    }

    fn check_safe_usize(value: usize, field: &str) -> Result<usize, String> {
        if (value as u64) > MAX_SAFE_JSONRPC_ID as u64 {
            return Err(format!("out-of-range integer field '{field}'"));
        }
        Ok(value)
    }

    pub fn handoff_to_json(record: &PersistedHandoff) -> String {
        let h = &record.handoff;
        let dto = PersistedHandoffDto {
            task_id: record.task_id.as_str().to_string(),
            base_commit: record.base_commit.as_str().to_string(),
            verifier: verifier_kind_str(record.verifier).to_string(),
            candidate_commit: h.candidate_commit.as_str().to_string(),
            changed_paths: h
                .changed_paths
                .iter()
                .map(|p| p.as_str().to_string())
                .collect(),
            extracted_spec: h.extracted_spec.clone(),
            back_translation: h.back_translation.clone(),
            hygiene: HygieneDto {
                clean: Some(h.hygiene.is_clean()),
                violations: h
                    .hygiene
                    .violations
                    .iter()
                    .map(|v| ViolationDto {
                        rule: v.rule.clone(),
                        path: v.path.clone(),
                        line: v.line,
                        detail: v.detail.clone(),
                    })
                    .collect(),
            },
            verdict: VerdictDto {
                status: verdict_status_str(h.verdict.status).to_string(),
                reason: h.verdict.reason.clone(),
                checks_passed: h.verdict.checks_passed,
                probes_satisfied: h.verdict.probes_satisfied,
            },
            spec_digest: h.spec_digest.to_hex(),
            record_digest: persisted_handoff_digest(
                &record.task_id,
                &record.base_commit,
                &h.spec_digest,
            )
            .to_hex(),
        };
        serde_json::to_string(&dto).expect("serializable handoff")
    }

    pub fn parse_handoff_json(raw: &str) -> Result<PersistedHandoff, String> {
        let dto: PersistedHandoffDto = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        let task_id = TaskId::parse(&dto.task_id).map_err(|e| e.to_string())?;
        let base_commit = CommitOid::parse(&dto.base_commit).map_err(|e| e.to_string())?;
        let verifier = parse_verifier_kind(&dto.verifier)?;
        let candidate_commit =
            CommitOid::parse(&dto.candidate_commit).map_err(|e| e.to_string())?;

        let changed_paths = dto
            .changed_paths
            .iter()
            .map(|p| RelPath::parse(p).map_err(|e| e.to_string()))
            .collect::<Result<Vec<_>, _>>()?;

        let violations = dto
            .hygiene
            .violations
            .into_iter()
            .map(|v| {
                Ok(HygieneViolation {
                    rule: v.rule,
                    path: v.path,
                    line: check_safe_usize(v.line, "line")?,
                    detail: v.detail,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let hygiene = HygieneReport { violations };
        if let Some(clean_val) = dto.hygiene.clean {
            if clean_val != hygiene.is_clean() {
                return Err("handoff hygiene.clean disagrees with hygiene.violations".into());
            }
        }

        let verdict = CheckerVerdict {
            status: parse_verdict_status(&dto.verdict.status)?,
            reason: dto.verdict.reason,
            checks_passed: check_safe_usize(dto.verdict.checks_passed, "checks_passed")?,
            probes_satisfied: check_safe_usize(dto.verdict.probes_satisfied, "probes_satisfied")?,
        };

        let spec_digest = SpecDigest::parse_hex(&dto.spec_digest).map_err(|e| e.to_string())?;
        if candidate_spec_digest(
            &candidate_commit,
            &changed_paths,
            verifier,
            &verdict,
            &hygiene,
            &dto.extracted_spec,
            dto.back_translation.as_deref(),
        ) != spec_digest
        {
            return Err("handoff spec_digest integrity check failed".into());
        }
        let record_digest = SpecDigest::parse_hex(&dto.record_digest).map_err(|e| e.to_string())?;
        if persisted_handoff_digest(&task_id, &base_commit, &spec_digest) != record_digest {
            return Err("handoff spec_digest integrity check failed".into());
        }

        Ok(PersistedHandoff {
            task_id,
            base_commit,
            verifier,
            handoff: SpecHandoff {
                candidate_commit,
                changed_paths,
                extracted_spec: dto.extracted_spec,
                back_translation: dto.back_translation,
                hygiene,
                verdict,
                spec_digest,
            },
        })
    }
}

#[cfg(not(verus_only))]
pub use json_codec::{handoff_to_json, parse_handoff_json};
