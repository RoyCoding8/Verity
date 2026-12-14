use super::verification_store::{
    EdgeEndpoint, EdgeKind, EdgeSpec, EventKind, ObjectKind, PlanVersion, PublishReceipt,
    PublishRequest, StoreError, VerificationStore,
};
use crate::git::{self, GitError};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use verity_core::delegation::{ClaimScope, CounterexampleV1, ReplayStatus};
use verity_core::scope::within_str;
use verity_core::sha256::{canonical_json_bytes, canonical_object_digest, CanonicalJsonError};
use verity_core::{ActionDigest, CommitOid, DerivationDigest, RelPath, SpecDigest, ValueDigest};

const DAG_ACTION_SCHEMA: &str = "verity.dag.action.v1";
const DAG_DERIVATION_SCHEMA: &str = "verity.dag.derivation.v1";
const DAG_PLAN_SCHEMA: &str = "verity.dag.plan.v1";
const RELATIVE_RECEIPT_SCHEMA: &str = "verity.relative_correctness.v1";

#[derive(Debug)]
pub enum DagError {
    Store(StoreError),
    Git(GitError),
    CanonicalJson(CanonicalJsonError),
    InvalidInput(String),
    DuplicateNode(String),
    MissingNode(String),
    MissingDependency { node: String, dependency: String },
    CycleDetected(Vec<String>),
    ExecutionFailed { node: String, reason: String },
    CommitNotFound(CommitOid),
    CorruptedCache { action_digest: ActionDigest, reason: String },
}

impl fmt::Display for DagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(err) => write!(f, "verification store error: {err}"),
            Self::Git(err) => write!(f, "git error: {err}"),
            Self::CanonicalJson(err) => write!(f, "canonical JSON error: {err}"),
            Self::InvalidInput(msg) => write!(f, "invalid DAG input: {msg}"),
            Self::DuplicateNode(id) => write!(f, "duplicate DAG node '{id}'"),
            Self::MissingNode(id) => write!(f, "requested DAG node '{id}' does not exist"),
            Self::MissingDependency { node, dependency } => {
                write!(f, "DAG node '{node}' depends on missing node '{dependency}'")
            }
            Self::CycleDetected(cycle) => write!(f, "cycle detected in DAG: {}", cycle.join(" -> ")),
            Self::ExecutionFailed { node, reason } => {
                write!(f, "DAG node '{node}' execution failed: {reason}")
            }
            Self::CommitNotFound(oid) => {
                write!(f, "pinned commit '{}' not found in repository", oid.as_str())
            }
            Self::CorruptedCache { action_digest, reason } => write!(
                f,
                "corrupted cached derivation for action {}: {reason}",
                action_digest.to_hex()
            ),
        }
    }
}

impl std::error::Error for DagError {}
impl From<StoreError> for DagError {
    fn from(value: StoreError) -> Self { Self::Store(value) }
}
impl From<GitError> for DagError {
    fn from(value: GitError) -> Self { Self::Git(value) }
}
impl From<CanonicalJsonError> for DagError {
    fn from(value: CanonicalJsonError) -> Self { Self::CanonicalJson(value) }
}

/// Execution boundary kind for a DAG verification node:
/// - `Unit`: eligible for whole-output early cutoff when upstream `ValueDigest`s are unchanged.
/// - `Integration`: commits to all transitive source digests, forcing recheck on any source change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeKind {
    Unit,
    Integration,
}

impl NodeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unit => "unit",
            Self::Integration => "integration",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DagNode {
    pub id: String,
    pub kind: NodeKind,
    pub rule_digest: SpecDigest,
    pub env_digest: SpecDigest,
    pub source_digest: SpecDigest,
    pub dependencies: Vec<String>,
}

impl DagNode {
    fn new(
        kind: NodeKind,
        id: impl Into<String>,
        rule_digest: SpecDigest,
        env_digest: SpecDigest,
        source_digest: SpecDigest,
        dependencies: Vec<String>,
    ) -> Self {
        Self { id: id.into(), kind, rule_digest, env_digest, source_digest, dependencies }
    }

    pub fn unit(
        id: impl Into<String>,
        rule: SpecDigest,
        env: SpecDigest,
        source: SpecDigest,
        deps: Vec<String>,
    ) -> Self {
        Self::new(NodeKind::Unit, id, rule, env, source, deps)
    }

    pub fn integration(
        id: impl Into<String>,
        rule: SpecDigest,
        env: SpecDigest,
        source: SpecDigest,
        deps: Vec<String>,
    ) -> Self {
        Self::new(NodeKind::Integration, id, rule, env, source, deps)
    }
}

#[derive(Debug, Clone, Default)]
pub struct DagGraph {
    nodes: BTreeMap<String, DagNode>,
}

impl DagGraph {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add_node(&mut self, node: DagNode) -> Result<&mut Self, DagError> {
        if node.id.is_empty() {
            return Err(DagError::InvalidInput("DAG node id cannot be empty".into()));
        }
        if node.dependencies.iter().any(String::is_empty) {
            return Err(DagError::InvalidInput(format!(
                "DAG node '{}' has an empty dependency id",
                node.id
            )));
        }
        if self.nodes.contains_key(&node.id) {
            return Err(DagError::DuplicateNode(node.id));
        }
        self.nodes.insert(node.id.clone(), node);
        Ok(self)
    }

    /// Validates only the demand-driven closure reachable from `targets`.
    /// Fails closed on unknown targets, missing dependencies, or cycles.
    pub fn validate_reachable(&self, targets: &[&str]) -> Result<Vec<String>, DagError> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Color { Visiting, Visited }

        fn dfs(
            graph: &DagGraph,
            node_id: &str,
            colors: &mut BTreeMap<String, Color>,
            stack: &mut Vec<String>,
            order: &mut Vec<String>,
        ) -> Result<(), DagError> {
            match colors.get(node_id).copied() {
                Some(Color::Visited) => return Ok(()),
                Some(Color::Visiting) => {
                    let start = stack.iter().position(|item| item == node_id).unwrap_or(0);
                    let mut cycle = stack[start..].to_vec();
                    cycle.push(node_id.to_string());
                    return Err(DagError::CycleDetected(cycle));
                }
                None => {}
            }
            let node = graph
                .nodes
                .get(node_id)
                .ok_or_else(|| DagError::MissingNode(node_id.to_string()))?;

            colors.insert(node_id.to_string(), Color::Visiting);
            stack.push(node_id.to_string());

            let mut deps: Vec<&str> = node.dependencies.iter().map(String::as_str).collect();
            deps.sort_unstable();
            deps.dedup();
            for dep in deps {
                if !graph.nodes.contains_key(dep) {
                    return Err(DagError::MissingDependency {
                        node: node_id.to_string(),
                        dependency: dep.to_string(),
                    });
                }
                dfs(graph, dep, colors, stack, order)?;
            }

            stack.pop();
            colors.insert(node_id.to_string(), Color::Visited);
            order.push(node_id.to_string());
            Ok(())
        }

        let (mut colors, mut stack, mut order) = (BTreeMap::new(), Vec::new(), Vec::new());
        for &target in targets {
            if !self.nodes.contains_key(target) {
                return Err(DagError::MissingNode(target.to_string()));
            }
            dfs(self, target, &mut colors, &mut stack, &mut order)?;
        }
        Ok(order)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolutionStatus {
    Executed,
    Cached,
    EarlyCutoff,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedNode {
    pub node_id: String,
    pub kind: NodeKind,
    pub action_digest: ActionDigest,
    pub derivation_digest: DerivationDigest,
    pub value_digest: ValueDigest,
    pub value: serde_json::Value,
    pub status: ResolutionStatus,
    pub transitive_sources: BTreeMap<String, SpecDigest>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DagResolution {
    pub plan_id: String,
    pub plan_revision: u64,
    pub order: Vec<String>,
    pub nodes: BTreeMap<String, ResolvedNode>,
}

pub struct DagResolver<'a> {
    store: &'a mut VerificationStore,
    plan_id: String,
}

fn ensure_plan(store: &mut VerificationStore, plan_id: &str) -> Result<PlanVersion, DagError> {
    if let Some(existing) = store.latest_plan(plan_id)? {
        return Ok(existing);
    }
    let payload = json!({ "schema": DAG_PLAN_SCHEMA, "plan_id": plan_id });
    Ok(store.register_plan(plan_id, None, &payload)?)
}

fn verify_pinned_commit(repo_dir: &Path, oid: &CommitOid) -> Result<(), DagError> {
    let query = format!("{}^{{commit}}", oid.as_str());
    match git::read_ref(repo_dir, &query)? {
        Some(resolved) if resolved == *oid => Ok(()),
        _ => Err(DagError::CommitNotFound(oid.clone())),
    }
}

impl<'a> DagResolver<'a> {
    pub fn new(
        store: &'a mut VerificationStore,
        plan_id: impl Into<String>,
    ) -> Result<Self, DagError> {
        let plan_id = plan_id.into();
        if plan_id.is_empty() {
            return Err(DagError::InvalidInput("plan_id cannot be empty".into()));
        }
        Ok(Self { store, plan_id })
    }

    /// Demand-driven DAG resolution over `VerificationStore`, publishing newly
    /// executed derivations, outputs, and edges atomically via `BEGIN IMMEDIATE`.
    pub fn resolve<F>(
        &mut self,
        graph: &DagGraph,
        targets: &[&str],
        mut execute: F,
    ) -> Result<DagResolution, DagError>
    where
        F: FnMut(&DagNode, &BTreeMap<String, &ResolvedNode>) -> Result<serde_json::Value, String>,
    {
        let order = graph.validate_reachable(targets)?;
        let plan = ensure_plan(self.store, &self.plan_id)?;
        let mut resolved: BTreeMap<String, ResolvedNode> = BTreeMap::new();
        let mut rebuilt_in_subgraph: BTreeMap<String, bool> = BTreeMap::new();

        for node_id in &order {
            let node = graph
                .nodes
                .get(node_id)
                .ok_or_else(|| DagError::MissingNode(node_id.clone()))?;

            let mut upstream_values = BTreeMap::new();
            let mut upstream_derivations = BTreeMap::new();
            let mut transitive_sources = BTreeMap::from([(node.id.clone(), node.source_digest)]);
            let mut any_upstream_rebuilt = false;

            for dep_id in &node.dependencies {
                let dep = resolved.get(dep_id).ok_or_else(|| DagError::MissingDependency {
                    node: node.id.clone(),
                    dependency: dep_id.clone(),
                })?;
                upstream_values.insert(dep_id.clone(), dep.value_digest);
                upstream_derivations.insert(dep_id.clone(), dep.derivation_digest);
                transitive_sources.extend(dep.transitive_sources.iter().map(|(k, v)| (k.clone(), *v)));
                any_upstream_rebuilt |= rebuilt_in_subgraph.get(dep_id).copied().unwrap_or(false);
            }

            let action_payload = build_action_payload(node, &upstream_values, &transitive_sources);
            let action_digest = ActionDigest::from_spec_digest(canonical_object_digest(
                ObjectKind::Action.as_str(),
                &action_payload,
            )?);

            let cache_job_id = format!("dag:action:{}", action_digest.to_hex());
            let (derivation_digest, value_digest, value, status, rebuilt) = if let Some(cached) =
                lookup_cached_derivation(self.store, action_digest, &cache_job_id)?
            {
                let status = if any_upstream_rebuilt {
                    ResolutionStatus::EarlyCutoff
                } else {
                    ResolutionStatus::Cached
                };
                (cached.derivation_digest, cached.value_digest, cached.value, status, any_upstream_rebuilt)
            } else {
                let dep_views: BTreeMap<String, &ResolvedNode> = node
                    .dependencies
                    .iter()
                    .filter_map(|dep_id| resolved.get(dep_id).map(|r| (dep_id.clone(), r)))
                    .collect();

                let output_value = execute(node, &dep_views).map_err(|reason| {
                    DagError::ExecutionFailed { node: node.id.clone(), reason }
                })?;
                let value_digest = ValueDigest::from_spec_digest(canonical_object_digest(
                    ObjectKind::Value.as_str(),
                    &output_value,
                )?);
                let derivation_payload = build_derivation_payload(
                    node,
                    action_digest,
                    value_digest,
                    &upstream_values,
                    &upstream_derivations,
                    &transitive_sources,
                );
                let derivation_digest = DerivationDigest::from_spec_digest(canonical_object_digest(
                    ObjectKind::Derivation.as_str(),
                    &derivation_payload,
                )?);

                let dep_kind = match node.kind {
                    NodeKind::Unit => EdgeKind::DerivesFrom,
                    NodeKind::Integration => EdgeKind::DependsOnImpl,
                };
                let mut edges = vec![
                    EdgeSpec {
                        child: EdgeEndpoint::Primary,
                        parent: action_digest.as_spec_digest(),
                        kind: EdgeKind::DerivesFrom,
                    },
                    EdgeSpec {
                        child: EdgeEndpoint::Digest(value_digest.as_spec_digest()),
                        parent: derivation_digest.as_spec_digest(),
                        kind: EdgeKind::DerivesFrom,
                    },
                ];
                edges.extend(upstream_values.values().map(|v| EdgeSpec {
                    child: EdgeEndpoint::Primary,
                    parent: v.as_spec_digest(),
                    kind: EdgeKind::DependsOnValue,
                }));
                edges.extend(upstream_derivations.values().map(|d| EdgeSpec {
                    child: EdgeEndpoint::Primary,
                    parent: d.as_spec_digest(),
                    kind: dep_kind,
                }));

                let receipt = self.store.publish(&PublishRequest {
                    job_id: cache_job_id,
                    plan_id: plan.plan_id.clone(),
                    expected_plan_revision: plan.revision,
                    expected_plan_digest: Some(plan.plan_digest),
                    slot: 0,
                    primary_kind: ObjectKind::Derivation,
                    primary_payload: derivation_payload,
                    extra_objects: vec![
                        (ObjectKind::Action, action_payload),
                        (ObjectKind::Value, output_value.clone()),
                    ],
                    parent_bindings: vec![],
                    edges,
                    event_kind: EventKind::Published,
                    event_detail: json!({
                        "node_id": node.id,
                        "kind": node.kind.as_str(),
                        "action_digest": action_digest.to_hex(),
                        "value_digest": value_digest.to_hex(),
                    }),
                })?;
                debug_assert_eq!(receipt.primary_digest, derivation_digest.as_spec_digest());

                (derivation_digest, value_digest, output_value, ResolutionStatus::Executed, true)
            };

            resolved.insert(
                node_id.clone(),
                ResolvedNode {
                    node_id: node.id.clone(),
                    kind: node.kind,
                    action_digest,
                    derivation_digest,
                    value_digest,
                    value,
                    status,
                    transitive_sources,
                },
            );
            rebuilt_in_subgraph.insert(node_id.clone(), rebuilt);
        }

        Ok(DagResolution {
            plan_id: plan.plan_id,
            plan_revision: plan.revision,
            order,
            nodes: resolved,
        })
    }
}

struct CachedDerivation {
    derivation_digest: DerivationDigest,
    value_digest: ValueDigest,
    value: serde_json::Value,
}

fn hex_digest_map<T>(
    map: &BTreeMap<String, T>,
    to_hex: impl Fn(&T) -> String,
) -> serde_json::Value {
    serde_json::Value::Object(map.iter().map(|(k, v)| (k.clone(), json!(to_hex(v)))).collect())
}

fn build_action_payload(
    node: &DagNode,
    upstream_values: &BTreeMap<String, ValueDigest>,
    transitive_sources: &BTreeMap<String, SpecDigest>,
) -> serde_json::Value {
    let mut payload = json!({
        "schema": DAG_ACTION_SCHEMA,
        "node_id": node.id,
        "kind": node.kind.as_str(),
        "rule_digest": node.rule_digest.to_hex(),
        "env_digest": node.env_digest.to_hex(),
        "source_digest": node.source_digest.to_hex(),
        "upstream_values": hex_digest_map(upstream_values, |d| d.to_hex()),
    });
    if node.kind == NodeKind::Integration {
        payload["transitive_sources"] = hex_digest_map(transitive_sources, |d| d.to_hex());
    }
    payload
}

fn build_derivation_payload(
    node: &DagNode,
    action_digest: ActionDigest,
    value_digest: ValueDigest,
    upstream_values: &BTreeMap<String, ValueDigest>,
    upstream_derivations: &BTreeMap<String, DerivationDigest>,
    transitive_sources: &BTreeMap<String, SpecDigest>,
) -> serde_json::Value {
    json!({
        "schema": DAG_DERIVATION_SCHEMA,
        "node_id": node.id,
        "kind": node.kind.as_str(),
        "action_digest": action_digest.to_hex(),
        "value_digest": value_digest.to_hex(),
        "rule_digest": node.rule_digest.to_hex(),
        "env_digest": node.env_digest.to_hex(),
        "source_digest": node.source_digest.to_hex(),
        "upstream_values": hex_digest_map(upstream_values, |d| d.to_hex()),
        "upstream_derivations": hex_digest_map(upstream_derivations, |d| d.to_hex()),
        "transitive_sources": hex_digest_map(transitive_sources, |d| d.to_hex()),
    })
}

fn lookup_cached_derivation(
    store: &VerificationStore,
    action_digest: ActionDigest,
    cache_job_id: &str,
) -> Result<Option<CachedDerivation>, DagError> {
    let corrupt = |reason: String| DagError::CorruptedCache { action_digest, reason };
    let Some((_, deriv_obj)) = store.resolve_slot(cache_job_id, 0)? else {
        return Ok(None);
    };
    if deriv_obj.kind != ObjectKind::Derivation {
        return Err(corrupt(format!("expected derivation object, found {:?}", deriv_obj.kind)));
    }
    let field = |k: &str| {
        deriv_obj
            .payload
            .get(k)
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| corrupt(format!("cached derivation missing {k}")))
    };
    let stored_action = field("action_digest")?;
    if stored_action != action_digest.to_hex() {
        return Err(corrupt(format!("cached derivation action_digest mismatch: {stored_action}")));
    }
    let value_digest = ValueDigest::parse(field("value_digest")?)
        .map_err(|err| corrupt(format!("invalid cached value_digest: {err}")))?;
    let value_obj = store
        .get_object(value_digest.as_spec_digest())?
        .ok_or_else(|| corrupt(format!("cached value object {} missing", value_digest.to_hex())))?;
    if value_obj.kind != ObjectKind::Value {
        return Err(corrupt(format!("expected value object, found {:?}", value_obj.kind)));
    }
    Ok(Some(CachedDerivation {
        derivation_digest: DerivationDigest::from_spec_digest(deriv_obj.digest),
        value_digest,
        value: value_obj.payload,
    }))
}

/// Controller-owned change region `Delta(x)` partitioning paths and test cases
/// into the changed region (property `Q`) vs. unchanged region (preservation).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeltaRegion {
    pub changed_paths: Vec<RelPath>,
    pub case_ids: BTreeSet<String>,
}

impl DeltaRegion {
    pub fn new(
        changed_paths: Vec<RelPath>,
        case_ids: impl IntoIterator<Item = String>,
    ) -> Self {
        Self { changed_paths, case_ids: case_ids.into_iter().collect() }
    }

    pub fn contains_path(&self, path: &RelPath) -> bool {
        self.changed_paths.iter().any(|prefix| within_str(path.as_str(), prefix.as_str()))
    }

    pub fn contains_case(&self, case_id: &str, path: Option<&RelPath>) -> bool {
        self.case_ids.contains(case_id) || path.is_some_and(|rel| self.contains_path(rel))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelativeCorrectnessSpec {
    pub check_id: String,
    pub base_commit: CommitOid,
    pub candidate_commit: CommitOid,
    pub delta: DeltaRegion,
    pub scope: ClaimScope,
    pub enforce_diff_within_delta: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RelativeCase {
    pub case_id: String,
    pub target: String,
    pub path: Option<RelPath>,
    pub base_output: serde_json::Value,
    pub candidate_output: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelativeCorrectnessReport {
    pub check_id: String,
    pub passed: bool,
    pub base_commit: CommitOid,
    pub candidate_commit: CommitOid,
    pub diff_paths: Vec<RelPath>,
    pub delta_cases_checked: usize,
    pub preserved_cases_checked: usize,
    pub counterexamples: Vec<CounterexampleV1>,
}

impl RelativeCorrectnessReport {
    /// Persists the relative-correctness verdict and emitted `DifferentialExample`
    /// records atomically into `VerificationStore` via `BEGIN IMMEDIATE`.
    pub fn persist(
        &self,
        store: &mut VerificationStore,
        plan_id: &str,
        job_id: &str,
        slot: u32,
    ) -> Result<PublishReceipt, DagError> {
        let plan = ensure_plan(store, plan_id)?;
        let mut extra_objects = Vec::with_capacity(self.counterexamples.len());
        let mut edges = Vec::with_capacity(self.counterexamples.len());

        for ce in &self.counterexamples {
            let ce_val = serde_json::to_value(ce).map_err(|err| {
                DagError::InvalidInput(format!("failed to serialize counterexample: {err}"))
            })?;
            let ce_digest = canonical_object_digest(ObjectKind::Counterexample.as_str(), &ce_val)?;
            extra_objects.push((ObjectKind::Counterexample, ce_val));
            edges.push(EdgeSpec {
                child: EdgeEndpoint::Primary,
                parent: ce_digest,
                kind: EdgeKind::Evidence,
            });
        }

        let diff_paths: Vec<&str> = self.diff_paths.iter().map(RelPath::as_str).collect();
        Ok(store.publish(&PublishRequest {
            job_id: job_id.to_string(),
            plan_id: plan.plan_id.clone(),
            expected_plan_revision: plan.revision,
            expected_plan_digest: Some(plan.plan_digest),
            slot,
            primary_kind: ObjectKind::Receipt,
            primary_payload: json!({
                "schema": RELATIVE_RECEIPT_SCHEMA,
                "check_id": self.check_id,
                "passed": self.passed,
                "base_commit": self.base_commit.as_str(),
                "candidate_commit": self.candidate_commit.as_str(),
                "diff_paths": diff_paths,
                "delta_cases_checked": self.delta_cases_checked,
                "preserved_cases_checked": self.preserved_cases_checked,
                "counterexample_count": self.counterexamples.len(),
            }),
            extra_objects,
            parent_bindings: vec![],
            edges,
            event_kind: if self.passed { EventKind::Published } else { EventKind::Failed },
            event_detail: json!({
                "check_id": self.check_id,
                "passed": self.passed,
                "counterexample_count": self.counterexamples.len(),
            }),
        })?)
    }
}

fn push_differential_ce(
    out: &mut Vec<CounterexampleV1>,
    spec: &RelativeCorrectnessSpec,
    target: String,
    base_summary: String,
    candidate_summary: String,
    evidence: serde_json::Value,
) -> Result<(), DagError> {
    let evidence_digest =
        canonical_object_digest(ObjectKind::Evidence.as_str(), &evidence)?.to_hex();
    out.push(CounterexampleV1::DifferentialExample {
        check_id: spec.check_id.clone(),
        target,
        base_summary,
        candidate_summary,
        scope: spec.scope,
        replay: ReplayStatus::Confirmed,
        evidence_digest,
    });
    Ok(())
}

/// Evaluates relative correctness between pinned `base_commit` and `candidate_commit`
/// over change region `Delta(x)`, checking optional Git diff containment, `property_q`
/// inside `Delta(x)`, and exact canonical JSON preservation outside `Delta(x)`.
pub fn evaluate_relative_correctness<F>(
    repo: Option<&Path>,
    spec: &RelativeCorrectnessSpec,
    cases: &[RelativeCase],
    mut property_q: F,
) -> Result<RelativeCorrectnessReport, DagError>
where
    F: FnMut(&RelativeCase) -> bool,
{
    if spec.check_id.trim().is_empty() {
        return Err(DagError::InvalidInput("relative correctness check_id cannot be empty".into()));
    }

    let (mut counterexamples, mut diff_paths) = (Vec::new(), Vec::new());
    if let Some(repo_dir) = repo {
        verify_pinned_commit(repo_dir, &spec.base_commit)?;
        verify_pinned_commit(repo_dir, &spec.candidate_commit)?;
        diff_paths = git::changed_paths(repo_dir, &spec.base_commit, &spec.candidate_commit)?;

        if spec.enforce_diff_within_delta && !spec.delta.changed_paths.is_empty() {
            for changed in diff_paths.iter().filter(|p| !spec.delta.contains_path(p)) {
                push_differential_ce(
                    &mut counterexamples,
                    spec,
                    changed.as_str().to_string(),
                    format!("commit {} expected unchanged outside Delta(x)", spec.base_commit.as_str()),
                    format!(
                        "commit {} modified path '{}' outside Delta(x)",
                        spec.candidate_commit.as_str(),
                        changed.as_str()
                    ),
                    json!({
                        "kind": "diff_outside_delta",
                        "check_id": spec.check_id,
                        "base_commit": spec.base_commit.as_str(),
                        "candidate_commit": spec.candidate_commit.as_str(),
                        "path": changed.as_str(),
                    }),
                )?;
            }
        }
    }

    let (mut delta_cases_checked, mut preserved_cases_checked) = (0usize, 0usize);
    for case in cases {
        let base_text = String::from_utf8(canonical_json_bytes(&case.base_output)?)
            .map_err(|_| DagError::InvalidInput("non-UTF-8 canonical base output".into()))?;
        let candidate_text = String::from_utf8(canonical_json_bytes(&case.candidate_output)?)
            .map_err(|_| DagError::InvalidInput("non-UTF-8 canonical candidate output".into()))?;

        let violation = if spec.delta.contains_case(&case.case_id, case.path.as_ref()) {
            delta_cases_checked += 1;
            (!property_q(case))
                .then_some(("delta_property_violation", "violated property Q inside Delta(x)"))
        } else {
            preserved_cases_checked += 1;
            (base_text != candidate_text)
                .then_some(("outside_delta_regression", "regressed outside Delta(x)"))
        };

        if let Some((kind, reason)) = violation {
            push_differential_ce(
                &mut counterexamples,
                spec,
                format!("{}::{}", case.target, case.case_id),
                format!("base {} output={base_text}", spec.base_commit.as_str()),
                format!("candidate {} {reason}: output={candidate_text}", spec.candidate_commit.as_str()),
                json!({
                    "kind": kind,
                    "check_id": spec.check_id,
                    "base_commit": spec.base_commit.as_str(),
                    "candidate_commit": spec.candidate_commit.as_str(),
                    "case_id": case.case_id,
                    "target": case.target,
                    "base_output": case.base_output,
                    "candidate_output": case.candidate_output,
                }),
            )?;
        }
    }

    Ok(RelativeCorrectnessReport {
        check_id: spec.check_id.clone(),
        passed: counterexamples.is_empty(),
        base_commit: spec.base_commit.clone(),
        candidate_commit: spec.candidate_commit.clone(),
        diff_paths,
        delta_cases_checked,
        preserved_cases_checked,
        counterexamples,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(label: &str) -> SpecDigest {
        SpecDigest::of_spec(label)
    }

    #[test]
    fn pure_graph_validation_cutoff_payloads_and_delta_partition() {
        let mut g = DagGraph::new();
        g.add_node(DagNode::unit("a", d("r"), d("e"), d("sa"), vec!["b".into()])).unwrap();
        g.add_node(DagNode::unit("b", d("r"), d("e"), d("sb"), vec!["a".into()])).unwrap();
        assert!(matches!(g.validate_reachable(&["a"]), Err(DagError::CycleDetected(p)) if p.len() == 3));

        let mut missing = DagGraph::new();
        missing.add_node(DagNode::unit("leaf", d("r"), d("e"), d("s"), vec!["ghost".into()])).unwrap();
        assert!(matches!(
            missing.validate_reachable(&["leaf"]),
            Err(DagError::MissingDependency { node, dependency }) if node == "leaf" && dependency == "ghost"
        ));

        let vals = BTreeMap::from([("a".into(), ValueDigest::from_spec_digest(d("v1")))]);
        let src1 = BTreeMap::from([("a".into(), d("s1")), ("b".into(), d("sb"))]);
        let src2 = BTreeMap::from([("a".into(), d("s2")), ("b".into(), d("sb"))]);
        let unit = DagNode::unit("b", d("r"), d("e"), d("sb"), vec!["a".into()]);
        let intg = DagNode::integration("b", d("r"), d("e"), d("sb"), vec!["a".into()]);
        assert_eq!(build_action_payload(&unit, &vals, &src1), build_action_payload(&unit, &vals, &src2));
        assert_ne!(build_action_payload(&intg, &vals, &src1), build_action_payload(&intg, &vals, &src2));

        let delta = DeltaRegion::new(vec![RelPath::parse("src/changed.rs").unwrap()], vec!["c1".into()]);
        assert!(delta.contains_case("c1", None) && !delta.contains_case("c2", Some(&RelPath::parse("src/stable.rs").unwrap())));
        let spec = RelativeCorrectnessSpec {
            check_id: "rel".into(),
            base_commit: CommitOid::parse(&"1".repeat(40)).unwrap(),
            candidate_commit: CommitOid::parse(&"2".repeat(40)).unwrap(),
            delta,
            scope: ClaimScope::Code,
            enforce_diff_within_delta: false,
        };
        let cases = vec![
            RelativeCase { case_id: "c1".into(), target: "t".into(), path: None, base_output: json!({"v": 1}), candidate_output: json!({"v": 2}) },
            RelativeCase { case_id: "c2".into(), target: "t".into(), path: None, base_output: json!({"a": 1, "b": 2}), candidate_output: json!({"b": 2, "a": 1}) },
        ];
        let rep = evaluate_relative_correctness(None, &spec, &cases, |c| c.candidate_output["v"] == 2).unwrap();
        assert!(rep.passed && rep.delta_cases_checked == 1 && rep.preserved_cases_checked == 1);
    }
}
