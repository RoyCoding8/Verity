use super::verification_store::{
    EdgeEndpoint, EdgeKind, EdgeSpec, EventKind, ObjectKind, PublishReceipt, PublishRequest,
    StoreError, VerificationStore,
};
use crate::git::{self, GitError};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::Path;
use verity_core::delegation::{ClaimScope, CounterexampleV1, ReplayStatus};
use verity_core::scope::within_str;
use verity_core::sha256::{canonical_json_bytes, canonical_object_digest, CanonicalJsonError};
use verity_core::{
    ActionDigest, CommitOid, DerivationDigest, RelPath, SpecDigest, TypeError, ValueDigest,
};

const DAG_ACTION_SCHEMA: &str = "verity.dag.action.v1";
const DAG_DERIVATION_SCHEMA: &str = "verity.dag.derivation.v1";
const DAG_PLAN_SCHEMA: &str = "verity.dag.plan.v1";
const RELATIVE_RECEIPT_SCHEMA: &str = "verity.relative_correctness.v1";

#[derive(Debug)]
pub enum DagError {
    Store(StoreError),
    Git(GitError),
    CanonicalJson(CanonicalJsonError),
    InvalidDigest(TypeError),
    InvalidInput(String),
    DuplicateNode(String),
    MissingNode(String),
    MissingDependency {
        node: String,
        dependency: String,
    },
    CycleDetected(Vec<String>),
    ExecutionFailed {
        node: String,
        reason: String,
    },
    CommitNotFound(CommitOid),
    CorruptedCache {
        action_digest: ActionDigest,
        reason: String,
    },
}

impl fmt::Display for DagError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(err) => write!(f, "verification store error: {err}"),
            Self::Git(err) => write!(f, "git error: {err}"),
            Self::CanonicalJson(err) => write!(f, "canonical JSON error: {err}"),
            Self::InvalidDigest(err) => write!(f, "invalid digest: {err}"),
            Self::InvalidInput(msg) => write!(f, "invalid DAG input: {msg}"),
            Self::DuplicateNode(id) => write!(f, "duplicate DAG node '{id}'"),
            Self::MissingNode(id) => write!(f, "requested DAG node '{id}' does not exist"),
            Self::MissingDependency { node, dependency } => {
                write!(f, "DAG node '{node}' depends on missing node '{dependency}'")
            }
            Self::CycleDetected(cycle) => {
                write!(f, "cycle detected in DAG: {}", cycle.join(" -> "))
            }
            Self::ExecutionFailed { node, reason } => {
                write!(f, "DAG node '{node}' execution failed: {reason}")
            }
            Self::CommitNotFound(oid) => {
                write!(f, "pinned commit '{}' not found in repository", oid.as_str())
            }
            Self::CorruptedCache {
                action_digest,
                reason,
            } => write!(
                f,
                "corrupted cached derivation for action {}: {reason}",
                action_digest.to_hex()
            ),
        }
    }
}

impl std::error::Error for DagError {}

impl From<StoreError> for DagError {
    fn from(value: StoreError) -> Self {
        Self::Store(value)
    }
}

impl From<GitError> for DagError {
    fn from(value: GitError) -> Self {
        Self::Git(value)
    }
}

impl From<CanonicalJsonError> for DagError {
    fn from(value: CanonicalJsonError) -> Self {
        Self::CanonicalJson(value)
    }
}

impl From<TypeError> for DagError {
    fn from(value: TypeError) -> Self {
        Self::InvalidDigest(value)
    }
}

/// Execution boundary kind for a DAG verification node.
///
/// - `Unit`: eligible for whole-output early cutoff when upstream `ValueDigest`s
///   are unchanged under the same rule and environment.
/// - `Integration`: concrete integration node whose `ActionDigest` also commits
///   to every transitive source input digest, forcing recheck whenever any
///   transitive source changes even if intermediate `ValueDigest`s stayed identical.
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
    pub fn unit(
        id: impl Into<String>,
        rule_digest: SpecDigest,
        env_digest: SpecDigest,
        source_digest: SpecDigest,
        dependencies: Vec<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: NodeKind::Unit,
            rule_digest,
            env_digest,
            source_digest,
            dependencies,
        }
    }

    pub fn integration(
        id: impl Into<String>,
        rule_digest: SpecDigest,
        env_digest: SpecDigest,
        source_digest: SpecDigest,
        dependencies: Vec<String>,
    ) -> Self {
        Self {
            id: id.into(),
            kind: NodeKind::Integration,
            rule_digest,
            env_digest,
            source_digest,
            dependencies,
        }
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

    pub fn get(&self, id: &str) -> Option<&DagNode> {
        self.nodes.get(id)
    }

    /// Validates the entire graph for missing dependencies and cycles and returns
    /// a deterministic topological order (dependencies before dependents).
    pub fn validate(&self) -> Result<Vec<String>, DagError> {
        let targets: Vec<&str> = self.nodes.keys().map(String::as_str).collect();
        self.validate_reachable(&targets)
    }

    /// Validates only the demand-driven closure reachable from `targets`.
    /// Fails closed on unknown targets, missing dependencies, or cycles.
    pub fn validate_reachable(&self, targets: &[&str]) -> Result<Vec<String>, DagError> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum Color {
            Visiting,
            Visited,
        }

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
                    let start = stack
                        .iter()
                        .position(|item| item == node_id)
                        .unwrap_or(0);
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

            let mut sorted_deps: Vec<&str> =
                node.dependencies.iter().map(String::as_str).collect();
            sorted_deps.sort_unstable();
            sorted_deps.dedup();

            for dep in sorted_deps {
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

        let mut colors = BTreeMap::new();
        let mut stack = Vec::new();
        let mut order = Vec::new();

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

impl ResolutionStatus {
    pub fn is_cache_hit(self) -> bool {
        matches!(self, Self::Cached | Self::EarlyCutoff)
    }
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

    /// Demand-driven DAG resolution over `VerificationStore`.
    ///
    /// Validates the reachable subgraph before executing any node. Persists
    /// newly executed derivations, outputs, and dependency edges atomically via
    /// `VerificationStore::publish` (`BEGIN IMMEDIATE`).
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

            let mut upstream_values: BTreeMap<String, ValueDigest> = BTreeMap::new();
            let mut upstream_derivations: BTreeMap<String, DerivationDigest> = BTreeMap::new();
            let mut transitive_sources: BTreeMap<String, SpecDigest> = BTreeMap::new();
            transitive_sources.insert(node.id.clone(), node.source_digest);

            let mut any_upstream_rebuilt = false;
            for dep_id in &node.dependencies {
                let dep = resolved.get(dep_id).ok_or_else(|| DagError::MissingDependency {
                    node: node.id.clone(),
                    dependency: dep_id.clone(),
                })?;
                upstream_values.insert(dep_id.clone(), dep.value_digest);
                upstream_derivations.insert(dep_id.clone(), dep.derivation_digest);
                for (src_node, src_digest) in &dep.transitive_sources {
                    transitive_sources.insert(src_node.clone(), *src_digest);
                }
                if rebuilt_in_subgraph.get(dep_id).copied().unwrap_or(false) {
                    any_upstream_rebuilt = true;
                }
            }

            let action_payload = build_action_payload(node, &upstream_values, &transitive_sources);
            let action_digest = ActionDigest::from_spec_digest(canonical_object_digest(
                ObjectKind::Action.as_str(),
                &action_payload,
            )?);

            let cache_job_id = action_cache_job_id(action_digest);
            if let Some(cached) = lookup_cached_derivation(self.store, action_digest, &cache_job_id)?
            {
                let status = if any_upstream_rebuilt {
                    ResolutionStatus::EarlyCutoff
                } else {
                    ResolutionStatus::Cached
                };
                resolved.insert(
                    node_id.clone(),
                    ResolvedNode {
                        node_id: node.id.clone(),
                        kind: node.kind,
                        action_digest,
                        derivation_digest: cached.derivation_digest,
                        value_digest: cached.value_digest,
                        value: cached.value,
                        status,
                        transitive_sources,
                    },
                );
                rebuilt_in_subgraph.insert(node_id.clone(), any_upstream_rebuilt);
                continue;
            }

            let dep_views: BTreeMap<String, &ResolvedNode> = node
                .dependencies
                .iter()
                .filter_map(|dep_id| resolved.get(dep_id).map(|r| (dep_id.clone(), r)))
                .collect();

            let output_value =
                execute(node, &dep_views).map_err(|reason| DagError::ExecutionFailed {
                    node: node.id.clone(),
                    reason,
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
            for dep_val in upstream_values.values() {
                edges.push(EdgeSpec {
                    child: EdgeEndpoint::Primary,
                    parent: dep_val.as_spec_digest(),
                    kind: EdgeKind::DependsOnValue,
                });
            }
            let dep_deriv_edge_kind = match node.kind {
                NodeKind::Unit => EdgeKind::DerivesFrom,
                NodeKind::Integration => EdgeKind::DependsOnImpl,
            };
            for dep_deriv in upstream_derivations.values() {
                edges.push(EdgeSpec {
                    child: EdgeEndpoint::Primary,
                    parent: dep_deriv.as_spec_digest(),
                    kind: dep_deriv_edge_kind,
                });
            }

            let request = PublishRequest {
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
            };
            let receipt = self.store.publish(&request)?;
            debug_assert_eq!(receipt.primary_digest, derivation_digest.as_spec_digest());

            resolved.insert(
                node_id.clone(),
                ResolvedNode {
                    node_id: node.id.clone(),
                    kind: node.kind,
                    action_digest,
                    derivation_digest,
                    value_digest,
                    value: output_value,
                    status: ResolutionStatus::Executed,
                    transitive_sources,
                },
            );
            rebuilt_in_subgraph.insert(node_id.clone(), true);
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

fn action_cache_job_id(action_digest: ActionDigest) -> String {
    format!("dag:action:{}", action_digest.to_hex())
}

fn ensure_plan(
    store: &mut VerificationStore,
    plan_id: &str,
) -> Result<super::verification_store::PlanVersion, DagError> {
    if let Some(existing) = store.latest_plan(plan_id)? {
        return Ok(existing);
    }
    let payload = json!({
        "schema": DAG_PLAN_SCHEMA,
        "plan_id": plan_id,
    });
    Ok(store.register_plan(plan_id, None, &payload)?)
}

fn build_action_payload(
    node: &DagNode,
    upstream_values: &BTreeMap<String, ValueDigest>,
    transitive_sources: &BTreeMap<String, SpecDigest>,
) -> serde_json::Value {
    let upstream_val_map: serde_json::Map<String, serde_json::Value> = upstream_values
        .iter()
        .map(|(k, v)| (k.clone(), json!(v.to_hex())))
        .collect();

    let mut map = serde_json::Map::new();
    map.insert("schema".into(), json!(DAG_ACTION_SCHEMA));
    map.insert("node_id".into(), json!(node.id));
    map.insert("kind".into(), json!(node.kind.as_str()));
    map.insert("rule_digest".into(), json!(node.rule_digest.to_hex()));
    map.insert("env_digest".into(), json!(node.env_digest.to_hex()));
    map.insert("source_digest".into(), json!(node.source_digest.to_hex()));
    map.insert(
        "upstream_values".into(),
        serde_json::Value::Object(upstream_val_map),
    );
    if node.kind == NodeKind::Integration {
        let src_map: serde_json::Map<String, serde_json::Value> = transitive_sources
            .iter()
            .map(|(k, v)| (k.clone(), json!(v.to_hex())))
            .collect();
        map.insert(
            "transitive_sources".into(),
            serde_json::Value::Object(src_map),
        );
    }
    serde_json::Value::Object(map)
}

fn build_derivation_payload(
    node: &DagNode,
    action_digest: ActionDigest,
    value_digest: ValueDigest,
    upstream_values: &BTreeMap<String, ValueDigest>,
    upstream_derivations: &BTreeMap<String, DerivationDigest>,
    transitive_sources: &BTreeMap<String, SpecDigest>,
) -> serde_json::Value {
    let upstream_val_map: serde_json::Map<String, serde_json::Value> = upstream_values
        .iter()
        .map(|(k, v)| (k.clone(), json!(v.to_hex())))
        .collect();
    let upstream_deriv_map: serde_json::Map<String, serde_json::Value> = upstream_derivations
        .iter()
        .map(|(k, v)| (k.clone(), json!(v.to_hex())))
        .collect();
    let src_map: serde_json::Map<String, serde_json::Value> = transitive_sources
        .iter()
        .map(|(k, v)| (k.clone(), json!(v.to_hex())))
        .collect();

    json!({
        "schema": DAG_DERIVATION_SCHEMA,
        "node_id": node.id,
        "kind": node.kind.as_str(),
        "action_digest": action_digest.to_hex(),
        "value_digest": value_digest.to_hex(),
        "rule_digest": node.rule_digest.to_hex(),
        "env_digest": node.env_digest.to_hex(),
        "source_digest": node.source_digest.to_hex(),
        "upstream_values": upstream_val_map,
        "upstream_derivations": upstream_deriv_map,
        "transitive_sources": src_map,
    })
}

fn lookup_cached_derivation(
    store: &VerificationStore,
    action_digest: ActionDigest,
    cache_job_id: &str,
) -> Result<Option<CachedDerivation>, DagError> {
    let Some((_, deriv_obj)) = store.resolve_slot(cache_job_id, 0)? else {
        return Ok(None);
    };
    if deriv_obj.kind != ObjectKind::Derivation {
        return Err(DagError::CorruptedCache {
            action_digest,
            reason: format!("expected derivation object, found {:?}", deriv_obj.kind),
        });
    }
    let stored_action = deriv_obj
        .payload
        .get("action_digest")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| DagError::CorruptedCache {
            action_digest,
            reason: "cached derivation missing action_digest".into(),
        })?;
    if stored_action != action_digest.to_hex() {
        return Err(DagError::CorruptedCache {
            action_digest,
            reason: format!("cached derivation action_digest mismatch: {stored_action}"),
        });
    }
    let value_hex = deriv_obj
        .payload
        .get("value_digest")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| DagError::CorruptedCache {
            action_digest,
            reason: "cached derivation missing value_digest".into(),
        })?;
    let value_digest = ValueDigest::parse(value_hex).map_err(|err| DagError::CorruptedCache {
        action_digest,
        reason: format!("invalid cached value_digest: {err}"),
    })?;
    let value_obj = store
        .get_object(value_digest.as_spec_digest())?
        .ok_or_else(|| DagError::CorruptedCache {
            action_digest,
            reason: format!("cached value object {} missing", value_digest.to_hex()),
        })?;
    if value_obj.kind != ObjectKind::Value {
        return Err(DagError::CorruptedCache {
            action_digest,
            reason: format!("expected value object, found {:?}", value_obj.kind),
        });
    }

    Ok(Some(CachedDerivation {
        derivation_digest: DerivationDigest::from_spec_digest(deriv_obj.digest),
        value_digest,
        value: value_obj.payload,
    }))
}

/// Controller-owned change region `Delta(x)` partitioning paths and test cases
/// into the changed region (where new property `Q` is enforced) vs. the
/// unchanged region (where `candidate_commit` must preserve `base_commit`
/// behavior without regression).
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
        Self {
            changed_paths,
            case_ids: case_ids.into_iter().collect(),
        }
    }

    pub fn contains_path(&self, path: &RelPath) -> bool {
        self.changed_paths
            .iter()
            .any(|prefix| within_str(path.as_str(), prefix.as_str()))
    }

    pub fn contains_case(&self, case_id: &str, path: Option<&RelPath>) -> bool {
        self.case_ids.contains(case_id)
            || path.is_some_and(|rel| self.contains_path(rel))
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
    /// Persists the relative-correctness verdict and any emitted
    /// `CounterexampleV1::DifferentialExample` records atomically into
    /// `VerificationStore` via `BEGIN IMMEDIATE`.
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
            let ce_val = serde_json::to_value(ce)
                .map_err(|err| DagError::InvalidInput(format!("failed to serialize counterexample: {err}")))?;
            let ce_digest = canonical_object_digest(ObjectKind::Counterexample.as_str(), &ce_val)?;
            extra_objects.push((ObjectKind::Counterexample, ce_val));
            edges.push(EdgeSpec {
                child: EdgeEndpoint::Primary,
                parent: ce_digest,
                kind: EdgeKind::Evidence,
            });
        }

        let diff_paths: Vec<&str> = self.diff_paths.iter().map(RelPath::as_str).collect();
        let primary_payload = json!({
            "schema": RELATIVE_RECEIPT_SCHEMA,
            "check_id": self.check_id,
            "passed": self.passed,
            "base_commit": self.base_commit.as_str(),
            "candidate_commit": self.candidate_commit.as_str(),
            "diff_paths": diff_paths,
            "delta_cases_checked": self.delta_cases_checked,
            "preserved_cases_checked": self.preserved_cases_checked,
            "counterexample_count": self.counterexamples.len(),
        });

        let request = PublishRequest {
            job_id: job_id.to_string(),
            plan_id: plan.plan_id.clone(),
            expected_plan_revision: plan.revision,
            expected_plan_digest: Some(plan.plan_digest),
            slot,
            primary_kind: ObjectKind::Receipt,
            primary_payload,
            extra_objects,
            parent_bindings: vec![],
            edges,
            event_kind: if self.passed {
                EventKind::Published
            } else {
                EventKind::Failed
            },
            event_detail: json!({
                "check_id": self.check_id,
                "passed": self.passed,
                "counterexample_count": self.counterexamples.len(),
            }),
        };

        Ok(store.publish(&request)?)
    }
}

/// Evaluates relative correctness between pinned `base_commit` and
/// `candidate_commit` over change region `Delta(x)`.
///
/// - When `repo` is provided, verifies both pinned commits exist in Git, computes
///   the exact changed path set via `git diff`, and (if `enforce_diff_within_delta`
///   is enabled) emits a `CounterexampleV1::DifferentialExample` for any changed
///   path outside `Delta(x)`.
/// - For every case inside `Delta(x)`, enforces `property_q(case)`.
/// - For every case outside `Delta(x)`, enforces exact canonical JSON output
///   preservation (`base_output == candidate_output`).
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
        return Err(DagError::InvalidInput(
            "relative correctness check_id cannot be empty".into(),
        ));
    }

    let mut counterexamples = Vec::new();
    let mut diff_paths = Vec::new();

    if let Some(repo_dir) = repo {
        verify_pinned_commit(repo_dir, &spec.base_commit)?;
        verify_pinned_commit(repo_dir, &spec.candidate_commit)?;
        diff_paths = git::changed_paths(repo_dir, &spec.base_commit, &spec.candidate_commit)?;

        if spec.enforce_diff_within_delta && !spec.delta.changed_paths.is_empty() {
            for changed in &diff_paths {
                if !spec.delta.contains_path(changed) {
                    let evidence = json!({
                        "kind": "diff_outside_delta",
                        "check_id": spec.check_id,
                        "base_commit": spec.base_commit.as_str(),
                        "candidate_commit": spec.candidate_commit.as_str(),
                        "path": changed.as_str(),
                    });
                    let evidence_digest =
                        canonical_object_digest(ObjectKind::Evidence.as_str(), &evidence)?.to_hex();
                    counterexamples.push(CounterexampleV1::DifferentialExample {
                        check_id: spec.check_id.clone(),
                        target: changed.as_str().to_string(),
                        base_summary: format!(
                            "commit {} expected unchanged outside Delta(x)",
                            spec.base_commit.as_str()
                        ),
                        candidate_summary: format!(
                            "commit {} modified path '{}' outside Delta(x)",
                            spec.candidate_commit.as_str(),
                            changed.as_str()
                        ),
                        scope: spec.scope,
                        replay: ReplayStatus::Confirmed,
                        evidence_digest,
                    });
                }
            }
        }
    }

    let mut delta_cases_checked = 0usize;
    let mut preserved_cases_checked = 0usize;

    for case in cases {
        let base_bytes = canonical_json_bytes(&case.base_output)?;
        let candidate_bytes = canonical_json_bytes(&case.candidate_output)?;
        let base_text = String::from_utf8(base_bytes)
            .map_err(|_| DagError::InvalidInput("non-UTF-8 canonical base output".into()))?;
        let candidate_text = String::from_utf8(candidate_bytes)
            .map_err(|_| DagError::InvalidInput("non-UTF-8 canonical candidate output".into()))?;

        let in_delta = spec.delta.contains_case(&case.case_id, case.path.as_ref());
        if in_delta {
            delta_cases_checked += 1;
            if !property_q(case) {
                let evidence = json!({
                    "kind": "delta_property_violation",
                    "check_id": spec.check_id,
                    "base_commit": spec.base_commit.as_str(),
                    "candidate_commit": spec.candidate_commit.as_str(),
                    "case_id": case.case_id,
                    "target": case.target,
                    "base_output": case.base_output,
                    "candidate_output": case.candidate_output,
                });
                let evidence_digest =
                    canonical_object_digest(ObjectKind::Evidence.as_str(), &evidence)?.to_hex();
                counterexamples.push(CounterexampleV1::DifferentialExample {
                    check_id: spec.check_id.clone(),
                    target: format!("{}::{}", case.target, case.case_id),
                    base_summary: format!("base {} output={base_text}", spec.base_commit.as_str()),
                    candidate_summary: format!(
                        "candidate {} violated property Q inside Delta(x): output={candidate_text}",
                        spec.candidate_commit.as_str()
                    ),
                    scope: spec.scope,
                    replay: ReplayStatus::Confirmed,
                    evidence_digest,
                });
            }
        } else {
            preserved_cases_checked += 1;
            if base_text != candidate_text {
                let evidence = json!({
                    "kind": "outside_delta_regression",
                    "check_id": spec.check_id,
                    "base_commit": spec.base_commit.as_str(),
                    "candidate_commit": spec.candidate_commit.as_str(),
                    "case_id": case.case_id,
                    "target": case.target,
                    "base_output": case.base_output,
                    "candidate_output": case.candidate_output,
                });
                let evidence_digest =
                    canonical_object_digest(ObjectKind::Evidence.as_str(), &evidence)?.to_hex();
                counterexamples.push(CounterexampleV1::DifferentialExample {
                    check_id: spec.check_id.clone(),
                    target: format!("{}::{}", case.target, case.case_id),
                    base_summary: format!("base {} output={base_text}", spec.base_commit.as_str()),
                    candidate_summary: format!(
                        "candidate {} regressed outside Delta(x): output={candidate_text}",
                        spec.candidate_commit.as_str()
                    ),
                    scope: spec.scope,
                    replay: ReplayStatus::Confirmed,
                    evidence_digest,
                });
            }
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

fn verify_pinned_commit(repo_dir: &Path, oid: &CommitOid) -> Result<(), DagError> {
    let query = format!("{}^{{commit}}", oid.as_str());
    match git::read_ref(repo_dir, &query)? {
        Some(resolved) if resolved == *oid => Ok(()),
        _ => Err(DagError::CommitNotFound(oid.clone())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "verity-dag-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            Self(root)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn digest(label: &str) -> SpecDigest {
        SpecDigest::of_spec(label)
    }

    #[test]
    fn detects_cycles_and_missing_dependencies_before_execution() {
        let dir = TempDir::new("cycle-missing");
        let mut store = VerificationStore::open(dir.path().join("verification.db")).unwrap();

        let mut cyclic = DagGraph::new();
        cyclic
            .add_node(DagNode::unit(
                "a",
                digest("r"),
                digest("e"),
                digest("sa"),
                vec!["b".into()],
            ))
            .unwrap()
            .add_node(DagNode::unit(
                "b",
                digest("r"),
                digest("e"),
                digest("sb"),
                vec!["c".into()],
            ))
            .unwrap()
            .add_node(DagNode::unit(
                "c",
                digest("r"),
                digest("e"),
                digest("sc"),
                vec!["a".into()],
            ))
            .unwrap();

        let mut executed = 0usize;
        let mut resolver = DagResolver::new(&mut store, "plan-cycle").unwrap();
        let err = resolver
            .resolve(&cyclic, &["a"], |_, _| {
                executed += 1;
                Ok(json!({}))
            })
            .unwrap_err();
        assert!(matches!(err, DagError::CycleDetected(ref path) if path.len() == 4));
        assert_eq!(executed, 0);

        let mut missing = DagGraph::new();
        missing
            .add_node(DagNode::unit(
                "leaf",
                digest("r"),
                digest("e"),
                digest("s"),
                vec!["ghost".into()],
            ))
            .unwrap();
        let err = resolver
            .resolve(&missing, &["leaf"], |_, _| {
                executed += 1;
                Ok(json!({}))
            })
            .unwrap_err();
        assert!(matches!(
            err,
            DagError::MissingDependency { ref node, ref dependency }
                if node == "leaf" && dependency == "ghost"
        ));
        assert_eq!(executed, 0);
    }

    #[test]
    fn whole_output_early_cutoff_reuses_unit_downstream_and_rebuilds_on_value_change() {
        let dir = TempDir::new("early-cutoff");
        let mut store = VerificationStore::open(dir.path().join("verification.db")).unwrap();
        let mut resolver = DagResolver::new(&mut store, "plan-cutoff").unwrap();

        let build_graph = |src_a: &str| {
            let mut g = DagGraph::new();
            g.add_node(DagNode::unit(
                "a",
                digest("rule-a"),
                digest("env"),
                digest(src_a),
                vec![],
            ))
            .unwrap()
            .add_node(DagNode::unit(
                "b",
                digest("rule-b"),
                digest("env"),
                digest("src-b"),
                vec!["a".into()],
            ))
            .unwrap();
            g
        };

        // Run 1: both execute.
        let mut ran = Vec::new();
        let r1 = resolver
            .resolve(&build_graph("src-a-v1"), &["b"], |node, deps| {
                ran.push(node.id.clone());
                match node.id.as_str() {
                    "a" => Ok(json!({"api": "stable"})),
                    "b" => Ok(json!({"uses": deps["a"].value["api"]})),
                    _ => unreachable!(),
                }
            })
            .unwrap();
        assert_eq!(ran, vec!["a", "b"]);
        assert_eq!(r1.nodes["a"].status, ResolutionStatus::Executed);
        assert_eq!(r1.nodes["b"].status, ResolutionStatus::Executed);

        // Run 2: upstream source changes, but produces the exact same whole-output ValueDigest.
        // Downstream unit node `b` must hit EarlyCutoff without re-executing.
        ran.clear();
        let r2 = resolver
            .resolve(&build_graph("src-a-v2-refactored"), &["b"], |node, _| {
                ran.push(node.id.clone());
                match node.id.as_str() {
                    "a" => Ok(json!({"api": "stable"})),
                    "b" => panic!("downstream unit node b must not re-execute on early cutoff"),
                    _ => unreachable!(),
                }
            })
            .unwrap();
        assert_eq!(ran, vec!["a"]);
        assert_eq!(r2.nodes["a"].status, ResolutionStatus::Executed);
        assert_eq!(r2.nodes["b"].status, ResolutionStatus::EarlyCutoff);
        assert!(r2.nodes["b"].status.is_cache_hit());
        assert_eq!(r2.nodes["b"].value_digest, r1.nodes["b"].value_digest);
        assert_eq!(r2.nodes["b"].derivation_digest, r1.nodes["b"].derivation_digest);

        // Run 3: upstream produces a different ValueDigest -> downstream unit node `b` re-executes.
        ran.clear();
        let r3 = resolver
            .resolve(&build_graph("src-a-v3-breaking"), &["b"], |node, deps| {
                ran.push(node.id.clone());
                match node.id.as_str() {
                    "a" => Ok(json!({"api": "v2"})),
                    "b" => Ok(json!({"uses": deps["a"].value["api"]})),
                    _ => unreachable!(),
                }
            })
            .unwrap();
        assert_eq!(ran, vec!["a", "b"]);
        assert_eq!(r3.nodes["b"].status, ResolutionStatus::Executed);
        assert_eq!(r3.nodes["b"].value, json!({"uses": "v2"}));
        assert_ne!(r3.nodes["b"].value_digest, r1.nodes["b"].value_digest);
    }

    #[test]
    fn concrete_integration_node_always_rechecks_on_transitive_source_change() {
        let dir = TempDir::new("integration-recheck");
        let mut store = VerificationStore::open(dir.path().join("verification.db")).unwrap();
        let mut resolver = DagResolver::new(&mut store, "plan-int").unwrap();

        let build_graph = |src_a: &str| {
            let mut g = DagGraph::new();
            g.add_node(DagNode::unit(
                "a",
                digest("rule-a"),
                digest("env"),
                digest(src_a),
                vec![],
            ))
            .unwrap()
            .add_node(DagNode::unit(
                "b",
                digest("rule-b"),
                digest("env"),
                digest("src-b"),
                vec!["a".into()],
            ))
            .unwrap()
            .add_node(DagNode::integration(
                "e2e",
                digest("rule-e2e"),
                digest("env"),
                digest("src-e2e"),
                vec!["b".into()],
            ))
            .unwrap();
            g
        };

        let mut ran = Vec::new();
        let r1 = resolver
            .resolve(&build_graph("src-a-v1"), &["e2e"], |node, _| {
                ran.push(node.id.clone());
                Ok(json!({"node": node.id, "ok": true}))
            })
            .unwrap();
        assert_eq!(ran, vec!["a", "b", "e2e"]);

        // Change `a`'s source while keeping `a`'s output identical.
        // `b` (Unit) hits EarlyCutoff, but `e2e` (Integration) MUST re-execute!
        ran.clear();
        let r2 = resolver
            .resolve(&build_graph("src-a-v2"), &["e2e"], |node, _| {
                ran.push(node.id.clone());
                Ok(json!({"node": node.id, "ok": true}))
            })
            .unwrap();
        assert_eq!(ran, vec!["a", "e2e"]);
        assert_eq!(r2.nodes["a"].status, ResolutionStatus::Executed);
        assert_eq!(r2.nodes["b"].status, ResolutionStatus::EarlyCutoff);
        assert_eq!(r2.nodes["e2e"].status, ResolutionStatus::Executed);
        assert_ne!(r2.nodes["e2e"].action_digest, r1.nodes["e2e"].action_digest);

        // Re-running with no source changes hits Cached for all three nodes.
        ran.clear();
        let r3 = resolver
            .resolve(&build_graph("src-a-v2"), &["e2e"], |node, _| {
                ran.push(node.id.clone());
                Ok(json!({"node": node.id, "ok": true}))
            })
            .unwrap();
        assert!(ran.is_empty());
        assert_eq!(r3.nodes["a"].status, ResolutionStatus::Cached);
        assert_eq!(r3.nodes["b"].status, ResolutionStatus::Cached);
        assert_eq!(r3.nodes["e2e"].status, ResolutionStatus::Cached);

        // Verify persisted edges on the concrete integration derivation include DependsOnImpl.
        let edges = store
            .parents_of(r2.nodes["e2e"].derivation_digest.as_spec_digest())
            .unwrap();
        assert!(edges.iter().any(|e| e.edge_kind == EdgeKind::DependsOnImpl));
        assert!(edges.iter().any(|e| e.edge_kind == EdgeKind::DependsOnValue));
        assert!(edges.iter().any(|e| e.edge_kind == EdgeKind::DerivesFrom));
    }

    #[test]
    fn relative_correctness_enforces_q_inside_delta_and_preservation_outside() {
        let base = CommitOid::parse(&"1".repeat(40)).unwrap();
        let cand = CommitOid::parse(&"2".repeat(40)).unwrap();
        let spec = RelativeCorrectnessSpec {
            check_id: "rel-check".into(),
            base_commit: base,
            candidate_commit: cand,
            delta: DeltaRegion::new(
                vec![RelPath::parse("src/changed.rs").unwrap()],
                vec!["case-delta".into()],
            ),
            scope: ClaimScope::Code,
            enforce_diff_within_delta: false,
        };

        let passing_cases = vec![
            RelativeCase {
                case_id: "case-delta".into(),
                target: "suite".into(),
                path: Some(RelPath::parse("src/changed.rs").unwrap()),
                base_output: json!({"limit": 128000}),
                candidate_output: json!({"limit": 64000, "validated": true}),
            },
            RelativeCase {
                case_id: "case-unchanged".into(),
                target: "suite".into(),
                path: Some(RelPath::parse("src/stable.rs").unwrap()),
                base_output: json!({"a": 1, "b": 2}),
                candidate_output: json!({"b": 2, "a": 1}),
            },
        ];

        let ok = evaluate_relative_correctness(None, &spec, &passing_cases, |case| {
            case.candidate_output["validated"] == json!(true)
        })
        .unwrap();
        assert!(ok.passed);
        assert_eq!(ok.delta_cases_checked, 1);
        assert_eq!(ok.preserved_cases_checked, 1);
        assert!(ok.counterexamples.is_empty());

        let failing_cases = vec![
            RelativeCase {
                case_id: "case-delta".into(),
                target: "suite".into(),
                path: None,
                base_output: json!({"limit": 128000}),
                candidate_output: json!({"limit": 64000, "validated": false}),
            },
            RelativeCase {
                case_id: "case-unchanged".into(),
                target: "suite".into(),
                path: Some(RelPath::parse("src/stable.rs").unwrap()),
                base_output: json!({"status": "ok"}),
                candidate_output: json!({"status": "broken"}),
            },
        ];

        let bad = evaluate_relative_correctness(None, &spec, &failing_cases, |case| {
            case.candidate_output["validated"] == json!(true)
        })
        .unwrap();
        assert!(!bad.passed);
        assert_eq!(bad.counterexamples.len(), 2);
        for ce in &bad.counterexamples {
            ce.validate().unwrap();
            assert!(matches!(ce, CounterexampleV1::DifferentialExample { .. }));
        }
        let CounterexampleV1::DifferentialExample {
            candidate_summary: delta_summary,
            ..
        } = &bad.counterexamples[0]
        else {
            unreachable!()
        };
        assert!(delta_summary.contains("violated property Q inside Delta(x)"));
        let CounterexampleV1::DifferentialExample {
            candidate_summary: reg_summary,
            ..
        } = &bad.counterexamples[1]
        else {
            unreachable!()
        };
        assert!(reg_summary.contains("regressed outside Delta(x)"));
    }
}
