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

impl DelegationResult {
    pub fn from_json(raw: &str) -> Result<Self, String> {
        serde_json::from_str(raw).map_err(|e| e.to_string())
    }
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("serializable result")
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
}
