use super::{CheckingOutcome, Lifecycle, ModeKind};
use crate::{RelPath, SpecDigest, TaskId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::num::NonZeroU64;

pub const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DelegationRequest {
    pub repo_path: String,
    pub task_id: String,
    #[serde(default)]
    pub retry_of: Option<String>,
    pub goal: String,
    pub execution: Execution,
    pub mode: DelegationMode,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Execution {
    pub provider: String,
    pub model: String,
    pub thinking: Option<String>,
    pub timeout_secs: u64,
    pub max_tool_calls: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum DelegationMode {
    Audit,
    Tested {
        base_ref: String,
        write_scope: Vec<String>,
        forbidden: Vec<String>,
        acceptance: String,
        checks: Vec<TestCheck>,
    },
    Formal {
        base_ref: String,
        write_scope: Vec<String>,
        forbidden: Vec<String>,
        contract: FormalContract,
    },
    Unchecked {
        base_ref: String,
        write_scope: Vec<String>,
        forbidden: Vec<String>,
        exception_reason: String,
    },
}

impl DelegationMode {
    pub fn mode_kind(&self) -> ModeKind {
        match self {
            Self::Audit => ModeKind::Audit,
            Self::Unchecked { .. } => ModeKind::Unchecked,
            Self::Tested { .. } => ModeKind::Tested,
            Self::Formal { .. } => ModeKind::Formal,
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Audit => "audit",
            Self::Tested { .. } => "tested",
            Self::Formal { .. } => "formal",
            Self::Unchecked { .. } => "unchecked",
        }
    }

    pub fn workspace(&self) -> Option<(&str, &[String], &[String])> {
        match self {
            Self::Audit => None,
            Self::Tested {
                base_ref,
                write_scope,
                forbidden,
                ..
            }
            | Self::Formal {
                base_ref,
                write_scope,
                forbidden,
                ..
            }
            | Self::Unchecked {
                base_ref,
                write_scope,
                forbidden,
                ..
            } => Some((base_ref, write_scope, forbidden)),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Language {
    #[serde(rename = "javascript")]
    JavaScript,
    #[serde(rename = "typescript")]
    TypeScript,
    Python,
    Rust,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TestAdapter {
    Node,
    Vitest,
    Pytest,
    Unittest,
    Cargo,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TestCheck {
    pub id: String,
    pub language: Language,
    pub adapter: TestAdapter,
    pub project_dir: String,
    pub targets: Vec<String>,
    #[serde(default)]
    pub protected_paths: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FormalAdapter {
    Kani,
    Lean,
    Verus,
    Tlc,
    Tlaps,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ClaimScope {
    Code,
    Model,
    Correspondence,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ContractArtifact {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Obligation {
    pub name: String,
    pub statement: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FormalCheck {
    pub id: String,
    pub adapter: FormalAdapter,
    pub project_dir: String,
    pub targets: Vec<String>,
    pub obligations: Vec<Obligation>,
    pub artifacts: Vec<ContractArtifact>,
    pub scope: ClaimScope,
    pub assumptions: Vec<String>,
    pub bounds: Vec<String>,
    pub allowed_axioms: Vec<String>,
}

impl FormalCheck {
    pub fn expected_tlc_reachable_states(&self) -> Result<Option<NonZeroU64>, String> {
        match self.bounds.as_slice() {
            [] => return Ok(None),
            _ if self.adapter != FormalAdapter::Tlc => {
                return Err(
                    "declared formal bounds cannot be reconciled with checker evidence".into(),
                );
            }
            [bound] => bound
                .strip_prefix("reachable_states=")
                .filter(|digits| digits.bytes().all(|byte| byte.is_ascii_digit()))
                .and_then(|digits| digits.parse().ok()),
            _ => None,
        }
        .map(Some)
        .ok_or_else(|| {
            "TLC bounds must be empty or contain one reachable_states=<positive u64>".into()
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FormalContract {
    pub identity: String,
    pub checks: Vec<FormalCheck>,
}

impl DelegationRequest {
    pub fn from_json(raw: &str) -> Result<Self, String> {
        let request: Self = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        request.validate()?;
        Ok(request)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("serializable request")
    }

    pub fn digest(&self) -> String {
        SpecDigest::of_spec(&self.to_json()).to_hex()
    }

    pub fn validate(&self) -> Result<(), String> {
        TaskId::parse(&self.task_id).map_err(|e| e.to_string())?;
        if let Some(previous) = &self.retry_of {
            TaskId::parse(previous).map_err(|e| e.to_string())?;
            if previous == &self.task_id {
                return Err("retry requires a new task_id".into());
            }
        }
        nonempty(&self.repo_path, "repo_path")?;
        nonempty(&self.goal, "goal")?;
        nonempty(&self.execution.provider, "provider")?;
        nonempty(&self.execution.model, "model")?;
        if self.execution.timeout_secs == 0 || self.execution.max_tool_calls == 0 {
            return Err("timeout_secs and max_tool_calls must be positive".into());
        }
        if let Some(thinking) = &self.execution.thinking {
            if !["off", "minimal", "low", "medium", "high", "xhigh"].contains(&thinking.as_str()) {
                return Err("unsupported thinking level".into());
            }
        }
        if let Some((base, scope, forbidden)) = self.mode.workspace() {
            nonempty(base, "base_ref")?;
            if scope.is_empty() {
                return Err("write_scope must not be empty".into());
            }
            for path in scope.iter().chain(forbidden) {
                relative(path, false)?;
            }
        }
        match &self.mode {
            DelegationMode::Audit => Ok(()),
            DelegationMode::Unchecked {
                exception_reason, ..
            } => nonempty(exception_reason, "exception_reason"),
            DelegationMode::Tested {
                acceptance, checks, ..
            } => {
                nonempty(acceptance, "acceptance")?;
                ids(checks.iter().map(|c| c.id.as_str()))?;
                for check in checks {
                    project_targets(&check.project_dir, &check.targets)?;
                    for path in &check.protected_paths {
                        relative(path, false)?;
                    }
                    if !matches!(
                        (check.language, check.adapter),
                        (
                            Language::JavaScript,
                            TestAdapter::Node | TestAdapter::Vitest
                        ) | (Language::TypeScript, TestAdapter::Vitest)
                            | (
                                Language::Python,
                                TestAdapter::Pytest | TestAdapter::Unittest
                            )
                            | (Language::Rust, TestAdapter::Cargo)
                    ) {
                        return Err(format!("unsupported language/adapter for {}", check.id));
                    }
                    let mut seen_targets = BTreeSet::new();
                    for target in &check.targets {
                        if check.adapter == TestAdapter::Cargo {
                            if target != "lib"
                                && !target.strip_prefix("test:").is_some_and(identifier)
                            {
                                return Err(
                                    "Cargo targets must be lib or test:<integration-name>".into()
                                );
                            }
                        } else {
                            let norm = parse_rel(target)?;
                            if !seen_targets.insert(norm) {
                                return Err("duplicate target".into());
                            }
                        }
                    }
                }
                Ok(())
            }
            DelegationMode::Formal { contract, .. } => {
                nonempty(&contract.identity, "contract.identity")?;
                ids(contract.checks.iter().map(|c| c.id.as_str()))?;
                for check in &contract.checks {
                    // FormalAdapter::Tlaps is intentionally accepted here so runtime
                    // delegation tests and run_formal surface it as Unavailable rather than
                    // failing request validation up front.
                    project_targets(&check.project_dir, &check.targets)?;
                    ids(check.obligations.iter().map(|o| o.name.as_str()))?;
                    if check.artifacts.is_empty() {
                        return Err("formal checks need main-owned artifacts".into());
                    }
                    if !check.assumptions.is_empty() {
                        return Err(
                            "declared formal assumptions cannot be reconciled with checker evidence"
                                .into(),
                        );
                    }
                    check.expected_tlc_reachable_states()?;
                    if check.adapter == FormalAdapter::Tlc {
                        if check.scope != ClaimScope::Model {
                            return Err("TLC adapter establishes model scope only".into());
                        }
                        let has_tla = check
                            .targets
                            .iter()
                            .any(|p| p.trim_end_matches('/').ends_with(".tla"));
                        let has_cfg = check
                            .targets
                            .iter()
                            .any(|p| p.trim_end_matches('/').ends_with(".cfg"));
                        if check.targets.len() != 2 || !has_tla || !has_cfg {
                            return Err(
                                "TLC requires exactly one .tla model and one .cfg configuration"
                                    .into(),
                            );
                        }
                    }
                    let mut paths = BTreeSet::new();
                    for artifact in &check.artifacts {
                        let norm = parse_rel(&artifact.path)?;
                        nonempty(&artifact.content, "artifact.content")?;
                        if artifact.path.trim_end_matches('/').ends_with(".lean") {
                            if !crate::hygiene::hygiene_lint_lean(&artifact.path, &artifact.content)
                                .is_clean()
                            {
                                return Err(format!(
                                    "Lean admission/axiom hygiene rejected {}",
                                    artifact.path
                                ));
                            }
                            crate::hygiene::validate_lean_elaboration_boundary(&artifact.content)
                                .map_err(|reason| format!("{reason}: {}", artifact.path))?;
                        }
                        if !paths.insert(norm) {
                            return Err("duplicate contract artifact".into());
                        }
                    }
                    let mut target_paths = BTreeSet::new();
                    for target in &check.targets {
                        let norm = parse_rel(target)?;
                        if !target_paths.insert(norm) {
                            return Err("duplicate target".into());
                        }
                    }
                    for obligation in &check.obligations {
                        if !qualified_identifier(&obligation.name) {
                            return Err("invalid obligation name".into());
                        }
                        nonempty(&obligation.statement, "obligation.statement")?;
                    }
                    if check.adapter != FormalAdapter::Lean
                        && !target_paths.iter().all(|t| paths.contains(t))
                    {
                        return Err(
                            "formal checker targets must be bound to main-owned artifacts".into(),
                        );
                    }
                }
                Ok(())
            }
        }
    }
}

fn nonempty(value: &str, field: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        Err(format!("{field} must not be empty"))
    } else {
        Ok(())
    }
}

fn parse_rel(path: &str) -> Result<RelPath, String> {
    RelPath::parse(path).map_err(|e| format!("invalid path {path}: {e}"))
}

pub fn relative(path: &str, allow_root: bool) -> Result<(), String> {
    if allow_root && path == "." {
        return Ok(());
    }
    parse_rel(path).map(|_| ())
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn qualified_identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .any(|b| b.is_ascii_alphanumeric() || b == b'_')
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':' || b == b'.' || b == b'\'')
}

fn ids<'a>(values: impl Iterator<Item = &'a str>) -> Result<(), String> {
    let mut seen = BTreeSet::new();
    for id in values {
        nonempty(id, "check/obligation id")?;
        if !seen.insert(id) {
            return Err(format!("duplicate check/obligation id {id}"));
        }
    }
    if seen.is_empty() {
        return Err("required checks/obligations must not be empty".into());
    }
    Ok(())
}

fn project_targets(project: &str, targets: &[String]) -> Result<(), String> {
    relative(project, true)?;
    if targets.is_empty() {
        return Err("targets must not be empty".into());
    }
    let mut seen = BTreeSet::new();
    if targets.iter().any(|target| !seen.insert(target)) {
        return Err("duplicate target".into());
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct CheckResult {
    pub id: String,
    pub outcome: CheckingOutcome,
    pub reason: String,
    pub unavailable: bool,
    pub executed: usize,
    pub failed: usize,
    pub skipped: usize,
    #[serde(default)]
    pub case_ids: Vec<String>,
    pub version: Option<String>,
    pub evidence: Vec<String>,
    pub scope: Option<ClaimScope>,
    pub assumptions: Vec<String>,
    pub bounds: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub counterexamples: Vec<CounterexampleV1>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    UpstreamUnavailable,
    WorkerError,
    BudgetExceeded,
    ControllerRejected,
    CheckerFailed,
    Timeout,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DelegationResult {
    pub schema_version: u32,
    pub task_id: String,
    pub mode: String,
    pub lifecycle: Lifecycle,
    pub checking: CheckingOutcome,
    pub reason: String,
    pub provider: String,
    pub model: String,
    pub thinking: Option<String>,
    pub worktree_path: Option<String>,
    pub base_commit: Option<String>,
    pub candidate_commit: Option<String>,
    pub checked_commit: Option<String>,
    pub request_digest: String,
    pub checks: Vec<CheckResult>,
    pub evidence: Vec<String>,
    pub summary: String,
    pub elapsed_ms: u64,
    pub tool_calls: usize,
    pub claim_limits: Vec<String>,
    #[serde(default)]
    pub cleaned_up: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<FailureKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ReplayStatus {
    Confirmed,
    Diverged,
    Unavailable,
    Untried,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CounterexampleV1 {
    CodeExample {
        check_id: String,
        target: String,
        case_id: Option<String>,
        summary: String,
        scope: ClaimScope,
        replay: ReplayStatus,
        evidence_digest: String,
    },
    DifferentialExample {
        check_id: String,
        target: String,
        base_summary: String,
        candidate_summary: String,
        scope: ClaimScope,
        replay: ReplayStatus,
        evidence_digest: String,
    },
    StateTrace {
        check_id: String,
        property: String,
        steps: Vec<String>,
        scope: ClaimScope,
        replay: ReplayStatus,
        evidence_digest: String,
    },
    ProofObligation {
        check_id: String,
        obligation: String,
        goal: String,
        scope: ClaimScope,
        replay: ReplayStatus,
        evidence_digest: String,
    },
    BoundedAssertion {
        check_id: String,
        harness: String,
        property: String,
        bound: Option<String>,
        scope: ClaimScope,
        replay: ReplayStatus,
        evidence_digest: String,
    },
    InfrastructureBlocked {
        check_id: String,
        tool: String,
        code: String,
        scope: ClaimScope,
        replay: ReplayStatus,
        evidence_digest: String,
    },
}

impl CounterexampleV1 {
    pub fn check_id(&self) -> &str {
        match self {
            Self::CodeExample { check_id, .. }
            | Self::DifferentialExample { check_id, .. }
            | Self::StateTrace { check_id, .. }
            | Self::ProofObligation { check_id, .. }
            | Self::BoundedAssertion { check_id, .. }
            | Self::InfrastructureBlocked { check_id, .. } => check_id,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        nonempty(self.check_id(), "check_id")?;
        let digest = match self {
            Self::CodeExample {
                evidence_digest, ..
            }
            | Self::DifferentialExample {
                evidence_digest, ..
            }
            | Self::StateTrace {
                evidence_digest, ..
            }
            | Self::ProofObligation {
                evidence_digest, ..
            }
            | Self::BoundedAssertion {
                evidence_digest, ..
            }
            | Self::InfrastructureBlocked {
                evidence_digest, ..
            } => evidence_digest,
        };
        SpecDigest::parse_hex(digest)
            .map(|_| ())
            .map_err(|e| format!("invalid evidence_digest: {e}"))
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SpecRefutationKind {
    KernelCheckedNegation,
    ReplayedCounterexample,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SpecRefutationEvidence {
    obligation: String,
    kind: SpecRefutationKind,
    evidence_digest: String,
    summary: String,
}

impl SpecRefutationEvidence {
    pub fn new(
        obligation: impl Into<String>,
        kind: SpecRefutationKind,
        evidence_digest: impl Into<String>,
        summary: impl Into<String>,
    ) -> Result<Self, String> {
        let evidence = Self {
            obligation: obligation.into(),
            kind,
            evidence_digest: evidence_digest.into(),
            summary: summary.into(),
        };
        evidence.validate()?;
        Ok(evidence)
    }

    pub fn obligation(&self) -> &str {
        &self.obligation
    }

    pub fn kind(&self) -> SpecRefutationKind {
        self.kind
    }

    pub fn evidence_digest(&self) -> &str {
        &self.evidence_digest
    }

    pub fn summary(&self) -> &str {
        &self.summary
    }

    pub fn validate(&self) -> Result<(), String> {
        if !qualified_identifier(&self.obligation) {
            return Err("invalid obligation name".into());
        }
        SpecDigest::parse_hex(&self.evidence_digest)
            .map_err(|e| format!("invalid evidence_digest: {e}"))?;
        nonempty(&self.summary, "summary")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SpecRefuted {
    pub evidence: SpecRefutationEvidence,
}

impl SpecRefuted {
    pub fn new(evidence: SpecRefutationEvidence) -> Result<Self, String> {
        evidence.validate()?;
        Ok(Self { evidence })
    }

    pub fn from_json(raw: &str) -> Result<Self, String> {
        let state: Self = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        state.evidence.validate()?;
        Ok(state)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("serializable spec_refuted")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ConsumerCheckDto {
    pub id: String,
    pub outcome: CheckingOutcome,
    pub unavailable: bool,
    pub executed: usize,
    pub failed: usize,
    pub skipped: usize,
    #[serde(default)]
    pub case_ids: Vec<String>,
    pub version: Option<String>,
    pub scope: Option<ClaimScope>,
    pub assumptions: Vec<String>,
    pub bounds: Vec<String>,
}

impl From<&CheckResult> for ConsumerCheckDto {
    fn from(check: &CheckResult) -> Self {
        Self {
            id: check.id.clone(),
            outcome: check.outcome,
            unavailable: check.unavailable,
            executed: check.executed,
            failed: check.failed,
            skipped: check.skipped,
            case_ids: check.case_ids.clone(),
            version: check.version.clone(),
            scope: check.scope,
            assumptions: check.assumptions.clone(),
            bounds: check.bounds.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ConsumerReceiptDto {
    pub schema_version: u32,
    pub task_id: String,
    pub mode: String,
    pub plan_digest: String,
    pub base_commit: Option<String>,
    pub candidate_commit: Option<String>,
    pub checked_commit: Option<String>,
    pub lifecycle: Lifecycle,
    pub checking: CheckingOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<FailureKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    pub elapsed_ms: u64,
    pub tool_calls: usize,
    pub claim_limits: Vec<String>,
    #[serde(default)]
    pub cleaned_up: bool,
    pub checks: Vec<ConsumerCheckDto>,
    #[serde(default)]
    pub counterexamples: Vec<CounterexampleV1>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ref_slot: Option<u64>,
}

impl ConsumerReceiptDto {
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("serializable consumer receipt")
    }
}

impl DelegationResult {
    pub fn from_json(raw: &str) -> Result<Self, String> {
        serde_json::from_str(raw).map_err(|e| e.to_string())
    }
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("serializable result")
    }
    pub fn validate_persisted(&self) -> Result<(), String> {
        for check in &self.checks {
            for ce in &check.counterexamples {
                ce.validate()?;
            }
        }
        if self.lifecycle == Lifecycle::Completed
            && self.checking == CheckingOutcome::Passed
            && matches!(self.mode.as_str(), "tested" | "formal")
        {
            if self.candidate_commit.is_none() {
                return Err("completed checked result missing candidate_commit".into());
            }
            if self.candidate_commit != self.checked_commit {
                return Err(
                    "completed checked result candidate_commit does not match checked_commit"
                        .into(),
                );
            }
            if self.checks.is_empty() {
                return Err("completed checked result has no checks".into());
            }
            if self
                .checks
                .iter()
                .any(|check| check.outcome != CheckingOutcome::Passed)
            {
                return Err("completed checked result contains non-passing check".into());
            }
        }
        Ok(())
    }
    pub fn to_consumer_dto(
        &self,
        ref_slot: Option<u64>,
        extra_counterexamples: Vec<CounterexampleV1>,
    ) -> ConsumerReceiptDto {
        let mut counterexamples: Vec<CounterexampleV1> = self
            .checks
            .iter()
            .flat_map(|check| check.counterexamples.iter().cloned())
            .collect();
        counterexamples.extend(extra_counterexamples);
        ConsumerReceiptDto {
            schema_version: self.schema_version,
            task_id: self.task_id.clone(),
            mode: self.mode.clone(),
            plan_digest: self.request_digest.clone(),
            base_commit: self.base_commit.clone(),
            candidate_commit: self.candidate_commit.clone(),
            checked_commit: self.checked_commit.clone(),
            lifecycle: self.lifecycle,
            checking: self.checking,
            failure_kind: self.failure_kind,
            phase: self.phase.clone(),
            elapsed_ms: self.elapsed_ms,
            tool_calls: self.tool_calls,
            claim_limits: self.claim_limits.clone(),
            cleaned_up: self.cleaned_up,
            checks: self.checks.iter().map(ConsumerCheckDto::from).collect(),
            counterexamples,
            ref_slot,
        }
    }
}

pub fn capabilities() -> serde_json::Value {
    serde_json::json!({
        "schema_version": SCHEMA_VERSION,
        "modes": ["audit", "tested", "formal", "unchecked"],
        "test_adapters": [
            {"adapter":"node", "languages":["javascript"], "targets":"test file paths", "version":"installed Node with node:test run API"},
            {"adapter":"vitest", "languages":["javascript","typescript"], "targets":"test file paths", "version":"project-installed Vitest JSON reporter"},
            {"adapter":"pytest", "languages":["python"], "targets":"test file paths", "version":"installed pytest plugin API"},
            {"adapter":"unittest", "languages":["python"], "targets":"test file paths", "version":"installed Python unittest"},
            {"adapter":"cargo", "languages":["rust"], "targets":"lib or test:<name>", "version":"installed stable Cargo/libtest; no doctests or custom harnesses"}
        ],
        "formal_adapters":["kani","lean","verus","tlc"],
        "unsupported_formal_adapters":["tlaps"],
        "execution":"native cooperative processes; dedicated edit/write guards are not OS isolation",
        "merge":"separate strict legacy formal approval only",
        "version_qualification":"runtime versions are recorded; platform qualification requires CI"
    })
}

pub fn request_schema() -> serde_json::Value {
    use serde_json::json;
    let text = json!({"type":"string","minLength":1});
    let strings = json!({"type":"array","items":{"type":"string"}});
    let test = json!({"type":"object","additionalProperties":false,
        "required":["id","language","adapter","project_dir","targets"],
        "properties":{"id":text,"language":{"enum":["javascript","typescript","python","rust"]},
        "adapter":{"enum":["node","vitest","pytest","unittest","cargo"]},"project_dir":text,
        "targets":{"type":"array","minItems":1,"uniqueItems":true,"items":text},"protected_paths":strings}});
    let formal = json!({"type":"object","additionalProperties":false,
        "required":["id","adapter","project_dir","targets","obligations","artifacts","scope","assumptions","bounds","allowed_axioms"],
        "properties":{"id":text,"adapter":{"enum":["kani","lean","verus","tlc","tlaps"]},"project_dir":text,"targets":{"type":"array","minItems":1,"uniqueItems":true,"items":text},
        "obligations":{"type":"array","minItems":1,"items":{"type":"object","additionalProperties":false,"required":["name","statement"],"properties":{"name":text,"statement":text}}},
        "artifacts":{"type":"array","minItems":1,"items":{"type":"object","additionalProperties":false,"required":["path","content"],"properties":{"path":text,"content":text}}},
        "scope":{"enum":["code","model","correspondence"]},"assumptions":strings,"bounds":strings,"allowed_axioms":strings}});
    let writable = |kind: &str, extra: (&str, serde_json::Value), acceptance: bool| {
        let mut value = json!({"type":"object","additionalProperties":false,
            "required":["kind","base_ref","write_scope","forbidden",extra.0],
            "properties":{"kind":{"const":kind},"base_ref":text,"write_scope":{"type":"array","minItems":1,"items":text},"forbidden":strings}});
        value["properties"][extra.0] = extra.1;
        if acceptance {
            value["properties"]["acceptance"] = text.clone();
            value["required"]
                .as_array_mut()
                .expect("array")
                .push(json!("acceptance"));
        }
        value
    };
    json!({"type":"object","additionalProperties":false,"required":["repo_path","task_id","goal","execution","mode"],
        "properties":{"repo_path":text,"task_id":text,"retry_of":{"type":["string","null"]},"goal":text,
        "execution":{"type":"object","additionalProperties":false,"required":["provider","model","timeout_secs","max_tool_calls"],
            "properties":{"provider":text,"model":text,"thinking":{"enum":[null,"off","minimal","low","medium","high","xhigh"]},"timeout_secs":{"type":"integer","minimum":1},"max_tool_calls":{"type":"integer","minimum":1}}},
        "mode":{"oneOf":[{"type":"object","additionalProperties":false,"required":["kind"],"properties":{"kind":{"const":"audit"}}},
            writable("tested",("checks",json!({"type":"array","minItems":1,"items":test})),true),
            writable("formal",("contract",json!({"type":"object","additionalProperties":false,"required":["identity","checks"],"properties":{"identity":text,"checks":{"type":"array","minItems":1,"items":formal}}})),false),
            writable("unchecked",("exception_reason",text.clone()),false)]}}})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_execution() -> Execution {
        Execution {
            provider: "openai".into(),
            model: "gpt-5".into(),
            thinking: None,
            timeout_secs: 60,
            max_tool_calls: 10,
        }
    }

    fn formal_request(targets: Vec<&str>, artifacts: Vec<&str>) -> DelegationRequest {
        DelegationRequest {
            repo_path: "/repo".into(),
            task_id: "task-1".into(),
            retry_of: None,
            goal: "verify".into(),
            execution: base_execution(),
            mode: DelegationMode::Formal {
                base_ref: "HEAD".into(),
                write_scope: vec!["src".into()],
                forbidden: vec![],
                contract: FormalContract {
                    identity: "contract-1".into(),
                    checks: vec![FormalCheck {
                        id: "check-1".into(),
                        adapter: FormalAdapter::Kani,
                        project_dir: ".".into(),
                        targets: targets.into_iter().map(String::from).collect(),
                        obligations: vec![Obligation {
                            name: "prove_ok".into(),
                            statement: "holds".into(),
                        }],
                        artifacts: artifacts
                            .into_iter()
                            .map(|path| ContractArtifact {
                                path: path.into(),
                                content: "fn main() {}".into(),
                            })
                            .collect(),
                        scope: ClaimScope::Code,
                        assumptions: vec![],
                        bounds: vec![],
                        allowed_axioms: vec![],
                    }],
                },
            },
        }
    }

    #[test]
    fn normalizes_trailing_slashes_for_artifact_duplicates_and_binding() {
        let dup_artifact = formal_request(vec!["foo"], vec!["foo", "foo/"]);
        assert_eq!(
            dup_artifact.validate(),
            Err("duplicate contract artifact".into())
        );

        let dup_formal_target = formal_request(vec!["foo", "foo/"], vec!["foo"]);
        assert_eq!(dup_formal_target.validate(), Err("duplicate target".into()));

        let bound_target_slash = formal_request(vec!["foo/"], vec!["foo"]);
        assert!(bound_target_slash.validate().is_ok());

        let bound_artifact_slash = formal_request(vec!["foo"], vec!["foo/"]);
        assert!(bound_artifact_slash.validate().is_ok());

        let dup_tested_target = DelegationRequest {
            repo_path: "/repo".into(),
            task_id: "task-2".into(),
            retry_of: None,
            goal: "test".into(),
            execution: base_execution(),
            mode: DelegationMode::Tested {
                base_ref: "HEAD".into(),
                write_scope: vec!["src".into()],
                forbidden: vec![],
                acceptance: "passes".into(),
                checks: vec![TestCheck {
                    id: "check-1".into(),
                    language: Language::Python,
                    adapter: TestAdapter::Pytest,
                    project_dir: ".".into(),
                    targets: vec!["foo".into(), "foo/".into()],
                    protected_paths: vec![],
                }],
            },
        };
        assert_eq!(dup_tested_target.validate(), Err("duplicate target".into()));

        for bad_name in ["::.", "...", "'''", ":"] {
            let mut req = formal_request(vec!["foo"], vec!["foo"]);
            if let DelegationMode::Formal {
                ref mut contract, ..
            } = req.mode
            {
                contract.checks[0].obligations[0].name = bad_name.into();
            }
            assert_eq!(req.validate(), Err("invalid obligation name".into()));
        }

        let schema = request_schema();
        let formal_targets = &schema["properties"]["mode"]["oneOf"][2]["properties"]["contract"]
            ["properties"]["checks"]["items"]["properties"]["targets"];
        assert_eq!(formal_targets["uniqueItems"], serde_json::json!(true));
    }

    #[test]
    fn formal_validation_rejects_assumptions_bounds_tlc_misconfig_and_lean_hygiene() {
        let mut with_assumptions = formal_request(vec!["foo"], vec!["foo"]);
        if let DelegationMode::Formal {
            ref mut contract, ..
        } = with_assumptions.mode
        {
            contract.checks[0].assumptions.push("trusted".into());
        }
        assert!(with_assumptions
            .validate()
            .unwrap_err()
            .contains("assumptions"));

        let mut with_bounds = formal_request(vec!["foo"], vec!["foo"]);
        if let DelegationMode::Formal {
            ref mut contract, ..
        } = with_bounds.mode
        {
            contract.checks[0].bounds.push("unwind=4".into());
        }
        assert!(with_bounds.validate().unwrap_err().contains("bounds"));

        for (scope, targets, expected) in [
            (ClaimScope::Code, vec!["M.tla", "M.cfg"], "model scope only"),
            (
                ClaimScope::Model,
                vec!["M.tla"],
                "one .tla model and one .cfg",
            ),
            (
                ClaimScope::Model,
                vec!["M.tla", "M.txt"],
                "one .tla model and one .cfg",
            ),
        ] {
            let mut tlc = formal_request(targets.clone(), targets);
            if let DelegationMode::Formal {
                ref mut contract, ..
            } = tlc.mode
            {
                contract.checks[0].adapter = FormalAdapter::Tlc;
                contract.checks[0].scope = scope;
            }
            assert!(
                tlc.validate().unwrap_err().contains(expected),
                "expected {expected}"
            );
        }

        for (bounds, valid) in [
            (&["time=10"][..], false),
            (&[], true),
            (&["reachable_states=1"], true),
            (&["reachable_states=18446744073709551615"], true),
            (&["reachable_states=2", "reachable_states=2"], false),
            (&["reachable_states=2", "time=10"], false),
            (&["reachable_states="], false),
            (&["reachable_states=0"], false),
            (&["reachable_states=+2"], false),
            (&["reachable_states=2 "], false),
            (&["reachable_states=18446744073709551616"], false),
        ] {
            let targets = vec!["M.tla", "M.cfg"];
            let mut tlc = formal_request(targets.clone(), targets);
            if let DelegationMode::Formal {
                ref mut contract, ..
            } = tlc.mode
            {
                contract.checks[0].adapter = FormalAdapter::Tlc;
                contract.checks[0].scope = ClaimScope::Model;
                contract.checks[0].bounds = bounds.iter().map(|&value| value.into()).collect();
            }
            let result = tlc.validate();
            if valid {
                assert_eq!(result, Ok(()), "{bounds:?}");
            } else {
                assert!(
                    matches!(result, Err(ref reason) if reason.contains("TLC bounds")),
                    "{bounds:?}: {result:?}"
                );
            }
        }

        for (content, expected) in [
            (
                "theorem t : True := by sorry
",
                "hygiene",
            ),
            (
                "#print axioms Nat.add_comm
",
                "elaborator/syntax hooks",
            ),
        ] {
            let mut lean = formal_request(vec!["Spec.lean"], vec!["Spec.lean"]);
            if let DelegationMode::Formal {
                ref mut contract, ..
            } = lean.mode
            {
                contract.checks[0].adapter = FormalAdapter::Lean;
                contract.checks[0].artifacts[0].content = content.into();
            }
            assert!(
                lean.validate().unwrap_err().contains(expected),
                "expected {expected} for {content}"
            );
        }
    }

    fn sample_check_result(reason: &str, evidence: &str) -> CheckResult {
        CheckResult {
            id: "check-1".into(),
            outcome: CheckingOutcome::Failed,
            reason: reason.into(),
            unavailable: false,
            executed: 3,
            failed: 1,
            skipped: 0,
            case_ids: vec!["tests::fails".into()],
            version: Some("1.0.0".into()),
            evidence: vec![evidence.into()],
            scope: Some(ClaimScope::Code),
            assumptions: vec![],
            bounds: vec!["unwind=4".into()],
            counterexamples: vec![],
        }
    }

    fn sample_delegation_result(
        summary: &str,
        reason: &str,
        evidence: &str,
        check: CheckResult,
    ) -> DelegationResult {
        DelegationResult {
            schema_version: SCHEMA_VERSION,
            task_id: "task-1".into(),
            mode: "tested".into(),
            lifecycle: Lifecycle::Failed,
            checking: CheckingOutcome::Failed,
            reason: reason.into(),
            provider: "openai".into(),
            model: "gpt-5".into(),
            thinking: Some("medium".into()),
            worktree_path: Some("/tmp/wt".into()),
            base_commit: Some("a".repeat(40)),
            candidate_commit: Some("b".repeat(40)),
            checked_commit: Some("b".repeat(40)),
            request_digest: "c".repeat(64),
            checks: vec![check],
            evidence: vec![evidence.into()],
            summary: summary.into(),
            elapsed_ms: 1234,
            tool_calls: 5,
            claim_limits: vec!["tests only".into()],
            cleaned_up: true,
            failure_kind: Some(FailureKind::CheckerFailed),
            phase: Some("checking".into()),
        }
    }

    fn assert_rejects_unknown_field<
        T: serde::Serialize + serde::de::DeserializeOwned + std::fmt::Debug,
    >(
        value: &T,
        field: &str,
    ) {
        let mut obj = serde_json::to_value(value).unwrap();
        obj.as_object_mut()
            .unwrap()
            .insert(field.into(), serde_json::json!("unexpected"));
        let err = serde_json::from_value::<T>(obj).unwrap_err();
        assert!(err.to_string().contains("unknown field"), "{err}");
    }

    #[test]
    fn counterexample_v1_round_trips_validates_and_rejects_unknown_fields() {
        let digest = SpecDigest::of_spec("evidence-payload").to_hex();
        let variants = [
            CounterexampleV1::CodeExample {
                check_id: "cargo-1".into(),
                target: "test:integration".into(),
                case_id: Some("case_a".into()),
                summary: "assertion failed".into(),
                scope: ClaimScope::Code,
                replay: ReplayStatus::Confirmed,
                evidence_digest: digest.clone(),
            },
            CounterexampleV1::DifferentialExample {
                check_id: "diff-1".into(),
                target: "src/lib.rs".into(),
                base_summary: "returned 1".into(),
                candidate_summary: "returned 2".into(),
                scope: ClaimScope::Correspondence,
                replay: ReplayStatus::Diverged,
                evidence_digest: digest.clone(),
            },
            CounterexampleV1::StateTrace {
                check_id: "tlc-1".into(),
                property: "Safety".into(),
                steps: vec!["Init".into(), "Step1".into()],
                scope: ClaimScope::Model,
                replay: ReplayStatus::Untried,
                evidence_digest: digest.clone(),
            },
            CounterexampleV1::ProofObligation {
                check_id: "lean-1".into(),
                obligation: "Spec.sound".into(),
                goal: "x = y".into(),
                scope: ClaimScope::Model,
                replay: ReplayStatus::Unavailable,
                evidence_digest: digest.clone(),
            },
            CounterexampleV1::BoundedAssertion {
                check_id: "kani-1".into(),
                harness: "verify_bounds".into(),
                property: "no_overflow".into(),
                bound: Some("unwind=4".into()),
                scope: ClaimScope::Code,
                replay: ReplayStatus::Confirmed,
                evidence_digest: digest.clone(),
            },
            CounterexampleV1::InfrastructureBlocked {
                check_id: "verus-1".into(),
                tool: "verus".into(),
                code: "tool_missing".into(),
                scope: ClaimScope::Code,
                replay: ReplayStatus::Unavailable,
                evidence_digest: digest.clone(),
            },
        ];
        for variant in &variants {
            assert_eq!(variant.validate(), Ok(()));
            let decoded: CounterexampleV1 =
                serde_json::from_str(&serde_json::to_string(variant).unwrap()).unwrap();
            assert_eq!(&decoded, variant);
            assert_rejects_unknown_field(variant, "raw_stderr");
        }

        for (check_id, evidence_digest, expected_err) in [
            ("   ", digest.as_str(), "check_id"),
            ("kani-1", "abcd", "evidence_digest"),
        ] {
            let bad = CounterexampleV1::InfrastructureBlocked {
                check_id: check_id.into(),
                tool: "kani".into(),
                code: "missing".into(),
                scope: ClaimScope::Code,
                replay: ReplayStatus::Unavailable,
                evidence_digest: evidence_digest.into(),
            };
            assert!(bad.validate().unwrap_err().contains(expected_err));
        }
    }

    #[test]
    fn consumer_receipt_dto_strips_prose_merges_counterexamples_and_denies_unknown_fields() {
        let canaries = [
            "CANARY_RESULT_SUMMARY_PROSE_918273",
            "CANARY_RESULT_REASON_RAW_465738",
            "CANARY_CHECK_REASON_RAW_291045",
            "/var/tmp/CANARY_RESULT_EVIDENCE_PATH",
            "/var/tmp/CANARY_CHECK_EVIDENCE_PATH",
        ];
        let mut check = sample_check_result(canaries[2], canaries[4]);
        assert!(!serde_json::to_value(&check)
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("counterexamples"));
        assert_rejects_unknown_field(&check, "unexpected");

        let check_ce = CounterexampleV1::CodeExample {
            check_id: "check-1".into(),
            target: "lib".into(),
            case_id: Some("tests::fails".into()),
            summary: "assertion left != right".into(),
            scope: ClaimScope::Code,
            replay: ReplayStatus::Confirmed,
            evidence_digest: SpecDigest::of_spec("check-1-log").to_hex(),
        };
        let extra_ce = CounterexampleV1::InfrastructureBlocked {
            check_id: "check-2".into(),
            tool: "kani".into(),
            code: "tool_unavailable".into(),
            scope: ClaimScope::Code,
            replay: ReplayStatus::Unavailable,
            evidence_digest: SpecDigest::of_spec("extra-log").to_hex(),
        };
        check.counterexamples.push(check_ce.clone());
        let decoded_check: CheckResult =
            serde_json::from_str(&serde_json::to_string(&check).unwrap()).unwrap();
        assert_eq!(decoded_check.counterexamples, vec![check_ce.clone()]);

        let result = sample_delegation_result(canaries[0], canaries[1], canaries[3], check);
        assert_rejects_unknown_field(&result, "extra_field");

        let dto = result.to_consumer_dto(Some(7), vec![extra_ce.clone()]);
        assert_eq!(dto.counterexamples, vec![check_ce, extra_ce]);
        let json = dto.to_json();
        for canary in canaries {
            assert!(!json.contains(canary), "consumer DTO leaked {canary}");
        }

        let val: serde_json::Value = serde_json::from_str(&json).unwrap();
        let obj = val.as_object().unwrap();
        for key in ["summary", "reason", "evidence"] {
            assert!(!obj.contains_key(key));
        }
        assert_eq!(obj["plan_digest"], serde_json::json!(result.request_digest));
        assert_eq!(obj["ref_slot"], serde_json::json!(7));
        let check_obj = obj["checks"][0].as_object().unwrap();
        assert!(!check_obj.contains_key("reason") && !check_obj.contains_key("evidence"));

        assert_eq!(
            serde_json::from_str::<ConsumerReceiptDto>(&json).unwrap(),
            dto
        );
        assert_rejects_unknown_field(&dto, "summary");
        assert_rejects_unknown_field(&dto.checks[0], "reason");
    }

    #[test]
    fn spec_refuted_requires_backed_evidence_and_round_trips() {
        let digest = SpecDigest::of_spec("negation-proof").to_hex();
        for kind in [
            SpecRefutationKind::KernelCheckedNegation,
            SpecRefutationKind::ReplayedCounterexample,
        ] {
            let evidence =
                SpecRefutationEvidence::new("Spec.invariant", kind, digest.clone(), "refuted")
                    .unwrap();
            let state = SpecRefuted::new(evidence).unwrap();
            let decoded = SpecRefuted::from_json(&state.to_json()).unwrap();
            assert_eq!(decoded, state);
            assert_rejects_unknown_field(&state, "unprovable");
        }

        for (obligation, bad_digest, summary, expected_err) in [
            ("::.", digest.as_str(), "refuted", "obligation"),
            ("Spec.inv", "abcd", "refuted", "evidence_digest"),
            ("Spec.inv", digest.as_str(), "   ", "summary"),
        ] {
            let err = SpecRefutationEvidence::new(
                obligation,
                SpecRefutationKind::KernelCheckedNegation,
                bad_digest,
                summary,
            )
            .unwrap_err();
            assert!(err.contains(expected_err), "{err}");
        }

        let bad_json = serde_json::json!({
            "evidence": {
                "obligation": "Spec.inv",
                "kind": "unprovable",
                "evidence_digest": digest,
                "summary": "solver timed out"
            }
        })
        .to_string();
        assert!(SpecRefuted::from_json(&bad_json).is_err());
    }

    #[test]
    fn validate_persisted_rejects_tampered_completed_checked_results() {
        let mut passed = sample_check_result("ok", "ev.log");
        passed.outcome = CheckingOutcome::Passed;
        passed.failed = 0;

        let mut valid = sample_delegation_result("ok", "ok", "ev.log", passed.clone());
        valid.lifecycle = Lifecycle::Completed;
        valid.checking = CheckingOutcome::Passed;
        valid.failure_kind = None;
        valid.phase = None;
        assert_eq!(valid.validate_persisted(), Ok(()));

        let mut missing_candidate = valid.clone();
        missing_candidate.candidate_commit = None;
        assert!(missing_candidate
            .validate_persisted()
            .unwrap_err()
            .contains("candidate_commit"));

        let mut mismatched = valid.clone();
        mismatched.checked_commit = Some("d".repeat(40));
        assert!(mismatched
            .validate_persisted()
            .unwrap_err()
            .contains("does not match"));

        let mut empty_checks = valid.clone();
        empty_checks.checks.clear();
        assert!(empty_checks
            .validate_persisted()
            .unwrap_err()
            .contains("no checks"));

        let mut non_passing = valid.clone();
        non_passing.checks[0].outcome = CheckingOutcome::Failed;
        assert!(non_passing
            .validate_persisted()
            .unwrap_err()
            .contains("non-passing"));

        let mut bad_ce = valid;
        bad_ce.checks[0]
            .counterexamples
            .push(CounterexampleV1::InfrastructureBlocked {
                check_id: "check-1".into(),
                tool: "kani".into(),
                code: "err".into(),
                scope: ClaimScope::Code,
                replay: ReplayStatus::Unavailable,
                evidence_digest: "not-hex".into(),
            });
        assert!(bad_ce
            .validate_persisted()
            .unwrap_err()
            .contains("evidence_digest"));
    }
}
