use super::storage::{private_directory, storage};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use verity_core::sha256::{
    canonical_json_bytes, domain_separated_digest, CanonicalJsonError,
};
use verity_core::{ActionDigest, DerivationDigest, SpecDigest, TypeError, ValueDigest};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const VERIFICATION_DB_FILENAME: &str = "verification.db";

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS object (
    digest TEXT PRIMARY KEY NOT NULL CHECK(length(digest) = 64),
    kind TEXT NOT NULL CHECK(length(kind) > 0),
    body BLOB NOT NULL,
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS edge (
    child_digest TEXT NOT NULL REFERENCES object(digest),
    parent_digest TEXT NOT NULL REFERENCES object(digest),
    edge_kind TEXT NOT NULL CHECK(length(edge_kind) > 0),
    PRIMARY KEY (child_digest, parent_digest, edge_kind)
) STRICT;

CREATE INDEX IF NOT EXISTS edge_by_parent
    ON edge(parent_digest, edge_kind);

CREATE TABLE IF NOT EXISTS plan (
    plan_id TEXT NOT NULL CHECK(length(plan_id) > 0),
    revision INTEGER NOT NULL CHECK(revision >= 1),
    plan_digest TEXT NOT NULL REFERENCES object(digest),
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (plan_id, revision)
) STRICT;

CREATE TABLE IF NOT EXISTS binding (
    job_id TEXT NOT NULL CHECK(length(job_id) > 0),
    slot INTEGER NOT NULL CHECK(slot >= 0),
    object_digest TEXT NOT NULL REFERENCES object(digest),
    plan_id TEXT NOT NULL,
    plan_revision INTEGER NOT NULL,
    created_at_ms INTEGER NOT NULL,
    PRIMARY KEY (job_id, slot),
    FOREIGN KEY (plan_id, plan_revision) REFERENCES plan(plan_id, revision)
) STRICT;

CREATE TABLE IF NOT EXISTS event (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id TEXT NOT NULL CHECK(length(job_id) > 0),
    plan_id TEXT NOT NULL,
    plan_revision INTEGER NOT NULL,
    event_kind TEXT NOT NULL CHECK(length(event_kind) > 0),
    object_digest TEXT REFERENCES object(digest),
    detail_json TEXT NOT NULL,
    created_at_ms INTEGER NOT NULL,
    FOREIGN KEY (plan_id, plan_revision) REFERENCES plan(plan_id, revision)
) STRICT;

CREATE INDEX IF NOT EXISTS event_by_job
    ON event(job_id, seq);
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObjectKind {
    Plan,
    Value,
    Action,
    Derivation,
    Receipt,
    Counterexample,
    Evidence,
    Tombstone,
}

impl ObjectKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Value => "value",
            Self::Action => "action",
            Self::Derivation => "derivation",
            Self::Receipt => "receipt",
            Self::Counterexample => "counterexample",
            Self::Evidence => "evidence",
            Self::Tombstone => "tombstone",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "plan" => Some(Self::Plan),
            "value" => Some(Self::Value),
            "action" => Some(Self::Action),
            "derivation" => Some(Self::Derivation),
            "receipt" => Some(Self::Receipt),
            "counterexample" => Some(Self::Counterexample),
            "evidence" => Some(Self::Evidence),
            "tombstone" => Some(Self::Tombstone),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EdgeKind {
    DerivesFrom,
    DependsOnValue,
    DependsOnImpl,
    Evidence,
    PreviousReceipt,
}

impl EdgeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DerivesFrom => "derives_from",
            Self::DependsOnValue => "depends_on_value",
            Self::DependsOnImpl => "depends_on_impl",
            Self::Evidence => "evidence",
            Self::PreviousReceipt => "previous_receipt",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "derives_from" => Some(Self::DerivesFrom),
            "depends_on_value" => Some(Self::DependsOnValue),
            "depends_on_impl" => Some(Self::DependsOnImpl),
            "evidence" => Some(Self::Evidence),
            "previous_receipt" => Some(Self::PreviousReceipt),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventKind {
    PlanRegistered,
    Published,
    Tombstoned,
    Cancelled,
    Failed,
}

impl EventKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PlanRegistered => "plan_registered",
            Self::Published => "published",
            Self::Tombstoned => "tombstoned",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "plan_registered" => Some(Self::PlanRegistered),
            "published" => Some(Self::Published),
            "tombstoned" => Some(Self::Tombstoned),
            "cancelled" => Some(Self::Cancelled),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

#[derive(Debug)]
pub enum StoreError {
    StoragePath(String),
    Io(std::io::Error),
    Sqlite(rusqlite::Error),
    CanonicalJson(CanonicalJsonError),
    InvalidDigest(TypeError),
    InvalidInput(&'static str),
    PlanNotFound {
        plan_id: String,
    },
    StalePlanRevision {
        plan_id: String,
        expected: Option<u64>,
        actual: Option<u64>,
    },
    PlanDigestMismatch {
        plan_id: String,
        expected: SpecDigest,
        actual: SpecDigest,
    },
    MissingParentBinding {
        job_id: String,
        slot: u32,
    },
    ParentBindingMismatch {
        job_id: String,
        slot: u32,
        expected: SpecDigest,
        actual: SpecDigest,
    },
    ConflictingSlotBinding {
        job_id: String,
        slot: u32,
        existing_digest: SpecDigest,
        new_digest: SpecDigest,
    },
    CorruptedObject {
        digest: SpecDigest,
        reason: String,
    },
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StoragePath(msg) => write!(f, "verification store path error: {msg}"),
            Self::Io(err) => write!(f, "verification store I/O error: {err}"),
            Self::Sqlite(err) => write!(f, "verification store SQLite error: {err}"),
            Self::CanonicalJson(err) => write!(f, "canonical JSON error: {err}"),
            Self::InvalidDigest(err) => write!(f, "invalid stored digest: {err}"),
            Self::InvalidInput(msg) => write!(f, "invalid store input: {msg}"),
            Self::PlanNotFound { plan_id } => write!(f, "plan '{plan_id}' not found"),
            Self::StalePlanRevision {
                plan_id,
                expected,
                actual,
            } => write!(
                f,
                "stale plan revision for '{plan_id}': expected {expected:?}, actual {actual:?}"
            ),
            Self::PlanDigestMismatch {
                plan_id,
                expected,
                actual,
            } => write!(
                f,
                "plan digest mismatch for '{plan_id}': expected {}, actual {}",
                expected.to_hex(),
                actual.to_hex()
            ),
            Self::MissingParentBinding { job_id, slot } => {
                write!(f, "missing parent binding for job '{job_id}' slot {slot}")
            }
            Self::ParentBindingMismatch {
                job_id,
                slot,
                expected,
                actual,
            } => write!(
                f,
                "parent binding mismatch for job '{job_id}' slot {slot}: expected {}, actual {}",
                expected.to_hex(),
                actual.to_hex()
            ),
            Self::ConflictingSlotBinding {
                job_id,
                slot,
                existing_digest,
                new_digest,
            } => write!(
                f,
                "conflicting slot binding for job '{job_id}' slot {slot}: existing {}, attempted {}",
                existing_digest.to_hex(),
                new_digest.to_hex()
            ),
            Self::CorruptedObject { digest, reason } => {
                write!(f, "corrupted object {}: {reason}", digest.to_hex())
            }
        }
    }
}

impl std::error::Error for StoreError {}

impl From<std::io::Error> for StoreError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Sqlite(value)
    }
}

impl From<CanonicalJsonError> for StoreError {
    fn from(value: CanonicalJsonError) -> Self {
        Self::CanonicalJson(value)
    }
}

impl From<TypeError> for StoreError {
    fn from(value: TypeError) -> Self {
        Self::InvalidDigest(value)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredObject {
    pub digest: SpecDigest,
    pub kind: ObjectKind,
    pub canonical_bytes: Vec<u8>,
    pub payload: serde_json::Value,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectEdge {
    pub child_digest: SpecDigest,
    pub parent_digest: SpecDigest,
    pub edge_kind: EdgeKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanVersion {
    pub plan_id: String,
    pub revision: u64,
    pub plan_digest: SpecDigest,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotBinding {
    pub job_id: String,
    pub slot: u32,
    pub object_digest: SpecDigest,
    pub plan_id: String,
    pub plan_revision: u64,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AuditEvent {
    pub seq: i64,
    pub job_id: String,
    pub plan_id: String,
    pub plan_revision: u64,
    pub event_kind: EventKind,
    pub object_digest: Option<SpecDigest>,
    pub detail: serde_json::Value,
    pub created_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParentBindingRequirement {
    pub job_id: String,
    pub slot: u32,
    pub expected_digest: SpecDigest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EdgeEndpoint {
    Primary,
    Digest(SpecDigest),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeSpec {
    pub child: EdgeEndpoint,
    pub parent: SpecDigest,
    pub kind: EdgeKind,
}

#[derive(Debug, Clone)]
pub struct PublishRequest {
    pub job_id: String,
    pub plan_id: String,
    pub expected_plan_revision: u64,
    pub expected_plan_digest: Option<SpecDigest>,
    pub slot: u32,
    pub primary_kind: ObjectKind,
    pub primary_payload: serde_json::Value,
    pub extra_objects: Vec<(ObjectKind, serde_json::Value)>,
    pub parent_bindings: Vec<ParentBindingRequirement>,
    pub edges: Vec<EdgeSpec>,
    pub event_kind: EventKind,
    pub event_detail: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishReceipt {
    pub primary_digest: SpecDigest,
    pub slot: u32,
    pub plan_id: String,
    pub plan_revision: u64,
    pub event_seq: i64,
}

/// Controller-owned storage path for the SQLite verification database:
/// `<git_common_dir>/verity-delegations/verification.db`.
pub fn verification_db_path(repo: &Path) -> Result<PathBuf, StoreError> {
    let dir = storage(repo).map_err(StoreError::StoragePath)?;
    Ok(dir.join(VERIFICATION_DB_FILENAME))
}

/// Controller-owned SQLite store for immutable content-addressed objects,
/// derivation/dependency edges, versioned plans, invocation-local slot bindings,
/// and append-only audit events.
///
/// Slot binding policy: re-binding `(job_id, slot)` to the exact same
/// `(object_digest, plan_id, plan_revision)` is idempotent; attempting to
/// reassign an occupied slot to a different digest or plan revision is strictly
/// rejected and rolls back the enclosing transaction.
pub struct VerificationStore {
    conn: Connection,
}

impl VerificationStore {
    pub fn open_for_repo(repo: &Path) -> Result<Self, StoreError> {
        let dir = storage(repo).map_err(StoreError::StoragePath)?;
        private_directory(&dir).map_err(StoreError::StoragePath)?;
        Self::open(dir.join(VERIFICATION_DB_FILENAME))
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;",
        )?;
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(Self { conn })
    }

    pub fn put_object(
        &mut self,
        kind: ObjectKind,
        payload: &serde_json::Value,
    ) -> Result<SpecDigest, StoreError> {
        let now_ms = now_unix_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let digest = insert_object_tx(&tx, kind, payload, now_ms)?;
        tx.commit()?;
        Ok(digest)
    }

    pub fn put_value(&mut self, payload: &serde_json::Value) -> Result<ValueDigest, StoreError> {
        let digest = self.put_object(ObjectKind::Value, payload)?;
        Ok(ValueDigest::from_spec_digest(digest))
    }

    pub fn put_action(&mut self, payload: &serde_json::Value) -> Result<ActionDigest, StoreError> {
        let digest = self.put_object(ObjectKind::Action, payload)?;
        Ok(ActionDigest::from_spec_digest(digest))
    }

    pub fn put_derivation(
        &mut self,
        payload: &serde_json::Value,
    ) -> Result<DerivationDigest, StoreError> {
        let digest = self.put_object(ObjectKind::Derivation, payload)?;
        Ok(DerivationDigest::from_spec_digest(digest))
    }

    pub fn get_object(&self, digest: SpecDigest) -> Result<Option<StoredObject>, StoreError> {
        get_object_conn(&self.conn, digest)
    }

    /// Registers a new revision of `plan_id` inside a `BEGIN IMMEDIATE` transaction.
    ///
    /// Pass `expected_revision = None` when creating revision 1 of a new plan, or
    /// `Some(rev)` to atomically advance from `rev` to `rev + 1`.
    pub fn register_plan(
        &mut self,
        plan_id: &str,
        expected_revision: Option<u64>,
        payload: &serde_json::Value,
    ) -> Result<PlanVersion, StoreError> {
        if plan_id.is_empty() {
            return Err(StoreError::InvalidInput("plan_id cannot be empty"));
        }
        let now_ms = now_unix_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let current_rev = latest_plan_tx(&tx, plan_id)?.map(|p| p.revision);
        if current_rev != expected_revision {
            return Err(StoreError::StalePlanRevision {
                plan_id: plan_id.to_string(),
                expected: expected_revision,
                actual: current_rev,
            });
        }

        let next_revision = current_rev.unwrap_or(0) + 1;
        let next_revision_i64 = i64::try_from(next_revision)
            .map_err(|_| StoreError::InvalidInput("plan revision overflow"))?;
        let plan_digest = insert_object_tx(&tx, ObjectKind::Plan, payload, now_ms)?;
        let digest_hex = plan_digest.to_hex();

        tx.execute(
            "INSERT INTO plan (plan_id, revision, plan_digest, created_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![plan_id, next_revision_i64, digest_hex, now_ms],
        )?;

        tx.execute(
            "INSERT INTO event (job_id, plan_id, plan_revision, event_kind, object_digest, detail_json, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                plan_id,
                plan_id,
                next_revision_i64,
                EventKind::PlanRegistered.as_str(),
                digest_hex,
                "{}",
                now_ms
            ],
        )?;

        tx.commit()?;
        Ok(PlanVersion {
            plan_id: plan_id.to_string(),
            revision: next_revision,
            plan_digest,
            created_at_ms: now_ms,
        })
    }

    pub fn latest_plan(&self, plan_id: &str) -> Result<Option<PlanVersion>, StoreError> {
        latest_plan_conn(&self.conn, plan_id)
    }

    /// Atomically verifies plan revision and parent bindings, inserts canonical
    /// objects and edges, binds the invocation-local `slot`, and appends an
    /// audit event inside a single `BEGIN IMMEDIATE` transaction.
    pub fn publish(&mut self, request: &PublishRequest) -> Result<PublishReceipt, StoreError> {
        if request.job_id.is_empty() {
            return Err(StoreError::InvalidInput("job_id cannot be empty"));
        }
        if request.plan_id.is_empty() {
            return Err(StoreError::InvalidInput("plan_id cannot be empty"));
        }
        let detail_bytes = canonical_json_bytes(&request.event_detail)?;
        let detail_json = String::from_utf8(detail_bytes)
            .map_err(|_| StoreError::InvalidInput("event detail is not valid UTF-8"))?;
        let now_ms = now_unix_ms();

        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let latest = latest_plan_tx(&tx, &request.plan_id)?.ok_or_else(|| {
            StoreError::PlanNotFound {
                plan_id: request.plan_id.clone(),
            }
        })?;
        if latest.revision != request.expected_plan_revision {
            return Err(StoreError::StalePlanRevision {
                plan_id: request.plan_id.clone(),
                expected: Some(request.expected_plan_revision),
                actual: Some(latest.revision),
            });
        }
        if let Some(expected_digest) = request.expected_plan_digest {
            if latest.plan_digest != expected_digest {
                return Err(StoreError::PlanDigestMismatch {
                    plan_id: request.plan_id.clone(),
                    expected: expected_digest,
                    actual: latest.plan_digest,
                });
            }
        }

        for req in &request.parent_bindings {
            let bound = resolve_binding_row_tx(&tx, &req.job_id, req.slot)?.ok_or_else(|| {
                StoreError::MissingParentBinding {
                    job_id: req.job_id.clone(),
                    slot: req.slot,
                }
            })?;
            if bound.object_digest != req.expected_digest {
                return Err(StoreError::ParentBindingMismatch {
                    job_id: req.job_id.clone(),
                    slot: req.slot,
                    expected: req.expected_digest,
                    actual: bound.object_digest,
                });
            }
            verify_object_present_tx(&tx, bound.object_digest)?;
        }

        for (kind, payload) in &request.extra_objects {
            insert_object_tx(&tx, *kind, payload, now_ms)?;
        }
        let primary_digest =
            insert_object_tx(&tx, request.primary_kind, &request.primary_payload, now_ms)?;
        let primary_hex = primary_digest.to_hex();

        for edge in &request.edges {
            let child_digest = match edge.child {
                EdgeEndpoint::Primary => primary_digest,
                EdgeEndpoint::Digest(d) => d,
            };
            tx.execute(
                "INSERT OR IGNORE INTO edge (child_digest, parent_digest, edge_kind)
                 VALUES (?1, ?2, ?3)",
                params![
                    child_digest.to_hex(),
                    edge.parent.to_hex(),
                    edge.kind.as_str()
                ],
            )?;
        }

        let slot_i64 = i64::from(request.slot);
        let plan_rev_i64 = i64::try_from(request.expected_plan_revision)
            .map_err(|_| StoreError::InvalidInput("plan revision overflow"))?;

        if let Some(existing) = resolve_binding_row_tx(&tx, &request.job_id, request.slot)? {
            if existing.object_digest != primary_digest
                || existing.plan_id != request.plan_id
                || existing.plan_revision != request.expected_plan_revision
            {
                return Err(StoreError::ConflictingSlotBinding {
                    job_id: request.job_id.clone(),
                    slot: request.slot,
                    existing_digest: existing.object_digest,
                    new_digest: primary_digest,
                });
            }
        } else {
            tx.execute(
                "INSERT INTO binding (job_id, slot, object_digest, plan_id, plan_revision, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    request.job_id,
                    slot_i64,
                    primary_hex,
                    request.plan_id,
                    plan_rev_i64,
                    now_ms
                ],
            )?;
        }

        tx.execute(
            "INSERT INTO event (job_id, plan_id, plan_revision, event_kind, object_digest, detail_json, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                request.job_id,
                request.plan_id,
                plan_rev_i64,
                request.event_kind.as_str(),
                primary_hex,
                detail_json,
                now_ms
            ],
        )?;
        let event_seq = tx.last_insert_rowid();

        tx.commit()?;
        Ok(PublishReceipt {
            primary_digest,
            slot: request.slot,
            plan_id: request.plan_id.clone(),
            plan_revision: request.expected_plan_revision,
            event_seq,
        })
    }

    /// Resolves `(job_id, slot)` and verifies the referenced object's stored
    /// digest before returning. Fails closed on corrupted blobs.
    pub fn resolve_slot(
        &self,
        job_id: &str,
        slot: u32,
    ) -> Result<Option<(SlotBinding, StoredObject)>, StoreError> {
        let Some(binding) = resolve_binding_row_conn(&self.conn, job_id, slot)? else {
            return Ok(None);
        };
        let obj = get_object_conn(&self.conn, binding.object_digest)?.ok_or_else(|| {
            StoreError::CorruptedObject {
                digest: binding.object_digest,
                reason: "binding references missing object".into(),
            }
        })?;
        Ok(Some((binding, obj)))
    }

    pub fn list_bindings(&self, job_id: &str) -> Result<Vec<SlotBinding>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT job_id, slot, object_digest, plan_id, plan_revision, created_at_ms
             FROM binding
             WHERE job_id = ?1
             ORDER BY slot ASC",
        )?;
        let rows = stmt.query_map(params![job_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (job_id, slot, digest_hex, plan_id, plan_rev, created_at_ms) = row?;
            out.push(SlotBinding {
                job_id,
                slot: u32::try_from(slot)
                    .map_err(|_| StoreError::InvalidInput("negative slot in database"))?,
                object_digest: SpecDigest::parse_hex(&digest_hex)?,
                plan_id,
                plan_revision: u64::try_from(plan_rev)
                    .map_err(|_| StoreError::InvalidInput("negative plan revision in database"))?,
                created_at_ms,
            });
        }
        Ok(out)
    }

    pub fn parents_of(&self, child: SpecDigest) -> Result<Vec<ObjectEdge>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT child_digest, parent_digest, edge_kind
             FROM edge
             WHERE child_digest = ?1
             ORDER BY parent_digest ASC, edge_kind ASC",
        )?;
        collect_edges(&mut stmt, &child.to_hex())
    }

    pub fn children_of(&self, parent: SpecDigest) -> Result<Vec<ObjectEdge>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT child_digest, parent_digest, edge_kind
             FROM edge
             WHERE parent_digest = ?1
             ORDER BY child_digest ASC, edge_kind ASC",
        )?;
        collect_edges(&mut stmt, &parent.to_hex())
    }

    pub fn events_for_job(&self, job_id: &str) -> Result<Vec<AuditEvent>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, job_id, plan_id, plan_revision, event_kind, object_digest, detail_json, created_at_ms
             FROM event
             WHERE job_id = ?1
             ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(params![job_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, String>(6)?,
                row.get::<_, i64>(7)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (
                seq,
                job_id,
                plan_id,
                plan_rev,
                event_kind_str,
                object_digest_hex,
                detail_json,
                created_at_ms,
            ) = row?;
            let event_kind = EventKind::parse(&event_kind_str)
                .ok_or(StoreError::InvalidInput("unknown event_kind in database"))?;
            let object_digest = match object_digest_hex {
                Some(hex) => Some(SpecDigest::parse_hex(&hex)?),
                None => None,
            };
            let detail: serde_json::Value = serde_json::from_str(&detail_json)
                .map_err(|_| StoreError::InvalidInput("invalid event detail_json in database"))?;
            out.push(AuditEvent {
                seq,
                job_id,
                plan_id,
                plan_revision: u64::try_from(plan_rev)
                    .map_err(|_| StoreError::InvalidInput("negative plan revision in database"))?,
                event_kind,
                object_digest,
                detail,
                created_at_ms,
            });
        }
        Ok(out)
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn insert_object_tx(
    tx: &Transaction<'_>,
    kind: ObjectKind,
    payload: &serde_json::Value,
    now_ms: i64,
) -> Result<SpecDigest, StoreError> {
    let canonical = canonical_json_bytes(payload)?;
    let digest = domain_separated_digest(kind.as_str(), &canonical)?;
    let digest_hex = digest.to_hex();

    let existing: Option<(String, Vec<u8>)> = tx
        .query_row(
            "SELECT kind, body FROM object WHERE digest = ?1",
            params![digest_hex],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    if let Some((existing_kind, existing_body)) = existing {
        if existing_kind != kind.as_str() || existing_body != canonical {
            return Err(StoreError::CorruptedObject {
                digest,
                reason: "existing stored object does not match canonical bytes for digest".into(),
            });
        }
        return Ok(digest);
    }

    tx.execute(
        "INSERT INTO object (digest, kind, body, created_at_ms) VALUES (?1, ?2, ?3, ?4)",
        params![digest_hex, kind.as_str(), canonical, now_ms],
    )?;
    Ok(digest)
}

fn get_object_conn(
    conn: &Connection,
    digest: SpecDigest,
) -> Result<Option<StoredObject>, StoreError> {
    let digest_hex = digest.to_hex();
    let row: Option<(String, Vec<u8>, i64)> = conn
        .query_row(
            "SELECT kind, body, created_at_ms FROM object WHERE digest = ?1",
            params![digest_hex],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((kind_str, body, created_at_ms)) = row else {
        return Ok(None);
    };
    verify_stored_object(digest, &kind_str, body, created_at_ms).map(Some)
}

fn verify_object_present_tx(tx: &Transaction<'_>, digest: SpecDigest) -> Result<StoredObject, StoreError> {
    get_object_conn(tx, digest)?.ok_or_else(|| StoreError::CorruptedObject {
        digest,
        reason: "referenced object missing".into(),
    })
}

fn verify_stored_object(
    digest: SpecDigest,
    kind_str: &str,
    body: Vec<u8>,
    created_at_ms: i64,
) -> Result<StoredObject, StoreError> {
    let kind = ObjectKind::parse(kind_str).ok_or_else(|| StoreError::CorruptedObject {
        digest,
        reason: format!("unknown object kind '{kind_str}'"),
    })?;
    let recomputed = domain_separated_digest(kind_str, &body).map_err(|err| {
        StoreError::CorruptedObject {
            digest,
            reason: format!("invalid stored kind for digest verification: {err}"),
        }
    })?;
    if recomputed != digest {
        return Err(StoreError::CorruptedObject {
            digest,
            reason: format!(
                "digest mismatch: stored body hashes to {}",
                recomputed.to_hex()
            ),
        });
    }
    let payload: serde_json::Value =
        serde_json::from_slice(&body).map_err(|err| StoreError::CorruptedObject {
            digest,
            reason: format!("stored body is not valid JSON: {err}"),
        })?;
    Ok(StoredObject {
        digest,
        kind,
        canonical_bytes: body,
        payload,
        created_at_ms,
    })
}

fn latest_plan_conn(
    conn: &Connection,
    plan_id: &str,
) -> Result<Option<PlanVersion>, StoreError> {
    let row: Option<(i64, String, i64)> = conn
        .query_row(
            "SELECT revision, plan_digest, created_at_ms
             FROM plan
             WHERE plan_id = ?1
             ORDER BY revision DESC
             LIMIT 1",
            params![plan_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((rev, digest_hex, created_at_ms)) = row else {
        return Ok(None);
    };
    let revision = u64::try_from(rev)
        .map_err(|_| StoreError::InvalidInput("negative plan revision in database"))?;
    Ok(Some(PlanVersion {
        plan_id: plan_id.to_string(),
        revision,
        plan_digest: SpecDigest::parse_hex(&digest_hex)?,
        created_at_ms,
    }))
}

fn latest_plan_tx(
    tx: &Transaction<'_>,
    plan_id: &str,
) -> Result<Option<PlanVersion>, StoreError> {
    latest_plan_conn(tx, plan_id)
}

fn resolve_binding_row_conn(
    conn: &Connection,
    job_id: &str,
    slot: u32,
) -> Result<Option<SlotBinding>, StoreError> {
    let row: Option<(String, String, i64, i64)> = conn
        .query_row(
            "SELECT object_digest, plan_id, plan_revision, created_at_ms
             FROM binding
             WHERE job_id = ?1 AND slot = ?2",
            params![job_id, i64::from(slot)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((digest_hex, plan_id, plan_rev, created_at_ms)) = row else {
        return Ok(None);
    };
    Ok(Some(SlotBinding {
        job_id: job_id.to_string(),
        slot,
        object_digest: SpecDigest::parse_hex(&digest_hex)?,
        plan_id,
        plan_revision: u64::try_from(plan_rev)
            .map_err(|_| StoreError::InvalidInput("negative plan revision in database"))?,
        created_at_ms,
    }))
}

fn resolve_binding_row_tx(
    tx: &Transaction<'_>,
    job_id: &str,
    slot: u32,
) -> Result<Option<SlotBinding>, StoreError> {
    resolve_binding_row_conn(tx, job_id, slot)
}

fn collect_edges(
    stmt: &mut rusqlite::Statement<'_>,
    digest_hex: &str,
) -> Result<Vec<ObjectEdge>, StoreError> {
    let rows = stmt.query_map(params![digest_hex], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (child_hex, parent_hex, kind_str) = row?;
        let edge_kind = EdgeKind::parse(&kind_str)
            .ok_or(StoreError::InvalidInput("unknown edge_kind in database"))?;
        out.push(ObjectEdge {
            child_digest: SpecDigest::parse_hex(&child_hex)?,
            parent_digest: SpecDigest::parse_hex(&parent_hex)?,
            edge_kind,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git;
    use serde_json::json;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "verity-vstore-{label}-{}-{seq}",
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

    fn base_publish(
        job_id: &str,
        plan_id: &str,
        expected_plan_revision: u64,
        slot: u32,
        payload: serde_json::Value,
    ) -> PublishRequest {
        PublishRequest {
            job_id: job_id.into(),
            plan_id: plan_id.into(),
            expected_plan_revision,
            expected_plan_digest: None,
            slot,
            primary_kind: ObjectKind::Receipt,
            primary_payload: payload,
            extra_objects: vec![],
            parent_bindings: vec![],
            edges: vec![],
            event_kind: EventKind::Published,
            event_detail: json!({"slot": slot}),
        }
    }

    #[test]
    fn db_path_lives_under_git_common_dir_with_wal_and_foreign_keys() {
        let dir = TempDir::new("repo-path");
        assert!(git::run_git(dir.path(), &["init", "-b", "main"])
            .unwrap()
            .status
            .success());

        let db_path = verification_db_path(dir.path()).unwrap();
        assert!(db_path.ends_with(Path::new("verity-delegations").join("verification.db")));
        assert!(db_path
            .components()
            .any(|c| c.as_os_str() == ".git"));

        let store = VerificationStore::open_for_repo(dir.path()).unwrap();
        assert!(db_path.is_file());

        let fk: i64 = store
            .conn
            .query_row("PRAGMA foreign_keys;", [], |row| row.get(0))
            .unwrap();
        let journal: String = store
            .conn
            .query_row("PRAGMA journal_mode;", [], |row| row.get(0))
            .unwrap();
        assert_eq!(fk, 1);
        assert_eq!(journal.to_ascii_lowercase(), "wal");
    }

    #[test]
    fn typed_digests_canonical_json_and_edges_round_trip() {
        let dir = TempDir::new("typed-digests");
        let mut store = VerificationStore::open(dir.path().join("verification.db")).unwrap();

        let val_a = store.put_value(&json!({"b": 2, "a": 1})).unwrap();
        let val_b = store.put_value(&json!({"a": 1, "b": 2})).unwrap();
        assert_eq!(val_a, val_b);

        let action = store.put_action(&json!({"a": 1, "b": 2})).unwrap();
        let deriv = store.put_derivation(&json!({"a": 1, "b": 2})).unwrap();
        assert_ne!(val_a.as_spec_digest(), action.as_spec_digest());
        assert_ne!(val_a.as_spec_digest(), deriv.as_spec_digest());
        assert_ne!(action.as_spec_digest(), deriv.as_spec_digest());

        let plan = store
            .register_plan("plan-1", None, &json!({"goal": "verify"}))
            .unwrap();
        assert_eq!(plan.revision, 1);

        let mut req = base_publish("job-1", "plan-1", 1, 0, json!({"status": "passed"}));
        req.edges.push(EdgeSpec {
            child: EdgeEndpoint::Primary,
            parent: val_a.as_spec_digest(),
            kind: EdgeKind::DependsOnValue,
        });
        req.edges.push(EdgeSpec {
            child: EdgeEndpoint::Primary,
            parent: deriv.as_spec_digest(),
            kind: EdgeKind::DerivesFrom,
        });
        let receipt = store.publish(&req).unwrap();

        let parents = store.parents_of(receipt.primary_digest).unwrap();
        assert_eq!(parents.len(), 2);
        let children = store.children_of(val_a.as_spec_digest()).unwrap();
        assert_eq!(
            children,
            vec![ObjectEdge {
                child_digest: receipt.primary_digest,
                parent_digest: val_a.as_spec_digest(),
                edge_kind: EdgeKind::DependsOnValue,
            }]
        );

        let (binding, obj) = store.resolve_slot("job-1", 0).unwrap().unwrap();
        assert_eq!(binding.object_digest, receipt.primary_digest);
        assert_eq!(obj.kind, ObjectKind::Receipt);
        assert_eq!(obj.payload, json!({"status": "passed"}));
    }

    #[test]
    fn stale_plan_revision_is_rejected_without_partial_writes() {
        let dir = TempDir::new("stale-plan");
        let mut store = VerificationStore::open(dir.path().join("verification.db")).unwrap();

        let rev1 = store
            .register_plan("plan-a", None, &json!({"step": 1}))
            .unwrap();
        let rev2 = store
            .register_plan("plan-a", Some(1), &json!({"step": 2}))
            .unwrap();
        assert_eq!(rev1.revision, 1);
        assert_eq!(rev2.revision, 2);

        let err = store
            .register_plan("plan-a", Some(1), &json!({"step": 3}))
            .unwrap_err();
        assert!(matches!(
            err,
            StoreError::StalePlanRevision {
                expected: Some(1),
                actual: Some(2),
                ..
            }
        ));

        let stale_payload = json!({"stale": true});
        let stale_digest =
            verity_core::canonical_object_digest(ObjectKind::Receipt.as_str(), &stale_payload)
                .unwrap();
        let req = base_publish("job-stale", "plan-a", 1, 0, stale_payload);
        let err = store.publish(&req).unwrap_err();
        assert!(matches!(
            err,
            StoreError::StalePlanRevision {
                expected: Some(1),
                actual: Some(2),
                ..
            }
        ));

        assert!(store.get_object(stale_digest).unwrap().is_none());
        assert!(store.list_bindings("job-stale").unwrap().is_empty());
        assert!(store.events_for_job("job-stale").unwrap().is_empty());
    }

    #[test]
    fn conflicting_slot_reassignment_is_rejected_while_same_digest_is_idempotent() {
        let dir = TempDir::new("slot-conflict");
        let mut store = VerificationStore::open(dir.path().join("verification.db")).unwrap();
        store
            .register_plan("plan-slot", None, &json!({"v": 1}))
            .unwrap();

        let first_req = base_publish("job-1", "plan-slot", 1, 0, json!({"result": "a"}));
        let first = store.publish(&first_req).unwrap();

        // Idempotent re-binding to the exact same digest and plan revision succeeds.
        let idempotent = store.publish(&first_req).unwrap();
        assert_eq!(idempotent.primary_digest, first.primary_digest);

        // Conflicting reassignment to a different payload on the same slot fails and rolls back.
        let conflict_payload = json!({"result": "b"});
        let conflict_digest =
            verity_core::canonical_object_digest(ObjectKind::Receipt.as_str(), &conflict_payload)
                .unwrap();
        let conflict_req = base_publish("job-1", "plan-slot", 1, 0, conflict_payload);
        let err = store.publish(&conflict_req).unwrap_err();
        assert!(matches!(
            err,
            StoreError::ConflictingSlotBinding {
                slot: 0,
                existing_digest,
                new_digest,
                ..
            } if existing_digest == first.primary_digest && new_digest == conflict_digest
        ));

        assert!(store.get_object(conflict_digest).unwrap().is_none());
        let (binding, _) = store.resolve_slot("job-1", 0).unwrap().unwrap();
        assert_eq!(binding.object_digest, first.primary_digest);
    }

    #[test]
    fn transaction_rolls_back_completely_on_edge_fk_or_parent_binding_failure() {
        let dir = TempDir::new("rollback");
        let mut store = VerificationStore::open(dir.path().join("verification.db")).unwrap();
        store
            .register_plan("plan-rb", None, &json!({"v": 1}))
            .unwrap();

        let missing_parent = SpecDigest::of_spec("nonexistent-parent");
        let primary_payload = json!({"attempt": 1});
        let extra_payload = json!({"evidence": "raw"});
        let primary_digest =
            verity_core::canonical_object_digest(ObjectKind::Receipt.as_str(), &primary_payload)
                .unwrap();
        let extra_digest =
            verity_core::canonical_object_digest(ObjectKind::Evidence.as_str(), &extra_payload)
                .unwrap();

        let mut fk_fail = base_publish("job-fk", "plan-rb", 1, 0, primary_payload.clone());
        fk_fail
            .extra_objects
            .push((ObjectKind::Evidence, extra_payload.clone()));
        fk_fail.edges.push(EdgeSpec {
            child: EdgeEndpoint::Primary,
            parent: missing_parent,
            kind: EdgeKind::DerivesFrom,
        });
        assert!(matches!(store.publish(&fk_fail), Err(StoreError::Sqlite(_))));
        assert!(store.get_object(primary_digest).unwrap().is_none());
        assert!(store.get_object(extra_digest).unwrap().is_none());
        assert!(store.list_bindings("job-fk").unwrap().is_empty());
        assert!(store.events_for_job("job-fk").unwrap().is_empty());

        let mut parent_fail = base_publish("job-parent", "plan-rb", 1, 0, primary_payload);
        parent_fail.parent_bindings.push(ParentBindingRequirement {
            job_id: "upstream-job".into(),
            slot: 0,
            expected_digest: missing_parent,
        });
        assert!(matches!(
            store.publish(&parent_fail),
            Err(StoreError::MissingParentBinding { slot: 0, .. })
        ));
        assert!(store.get_object(primary_digest).unwrap().is_none());
        assert!(store.list_bindings("job-parent").unwrap().is_empty());
        assert!(store.events_for_job("job-parent").unwrap().is_empty());
    }

    #[test]
    fn corrupted_blob_fails_closed_on_read_slot_resolution_and_parent_check() {
        let dir = TempDir::new("corrupt-blob");
        let mut store = VerificationStore::open(dir.path().join("verification.db")).unwrap();
        store
            .register_plan("plan-c", None, &json!({"v": 1}))
            .unwrap();

        let parent = store
            .publish(&base_publish(
                "parent-job",
                "plan-c",
                1,
                0,
                json!({"ok": true}),
            ))
            .unwrap();

        // Tamper directly with the stored blob in SQLite.
        store
            .conn
            .execute(
                "UPDATE object SET body = ?1 WHERE digest = ?2",
                params![b"{\"ok\":false}".as_slice(), parent.primary_digest.to_hex()],
            )
            .unwrap();

        assert!(matches!(
            store.get_object(parent.primary_digest),
            Err(StoreError::CorruptedObject { digest, .. }) if digest == parent.primary_digest
        ));
        assert!(matches!(
            store.resolve_slot("parent-job", 0),
            Err(StoreError::CorruptedObject { digest, .. }) if digest == parent.primary_digest
        ));

        let mut child = base_publish("child-job", "plan-c", 1, 0, json!({"derived": true}));
        child.parent_bindings.push(ParentBindingRequirement {
            job_id: "parent-job".into(),
            slot: 0,
            expected_digest: parent.primary_digest,
        });
        assert!(matches!(
            store.publish(&child),
            Err(StoreError::CorruptedObject { digest, .. }) if digest == parent.primary_digest
        ));
        assert!(store.list_bindings("child-job").unwrap().is_empty());
    }

    #[test]
    fn concurrent_begin_immediate_writers_serialize_cleanly() {
        let dir = TempDir::new("concurrent");
        let db_path = dir.path().join("verification.db");
        {
            let mut setup = VerificationStore::open(&db_path).unwrap();
            setup
                .register_plan("shared-plan", None, &json!({"goal": "parallel"}))
                .unwrap();
        }

        let workers = 8usize;
        let barrier = Arc::new(Barrier::new(workers));
        let mut handles = Vec::with_capacity(workers);

        for idx in 0..workers {
            let db_path = db_path.clone();
            let barrier = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                let mut store = VerificationStore::open(&db_path).unwrap();
                barrier.wait();

                // Each writer publishes to its own unique job/slot.
                let unique_req = base_publish(
                    &format!("worker-{idx}"),
                    "shared-plan",
                    1,
                    0,
                    json!({"worker": idx}),
                );
                let unique_receipt = store.publish(&unique_req).unwrap();

                // All writers also race on one shared (job, slot) with distinct payloads.
                let race_req = base_publish(
                    "contended-job",
                    "shared-plan",
                    1,
                    0,
                    json!({"winner": idx}),
                );
                let race_outcome = store.publish(&race_req);
                (idx, unique_receipt, race_outcome)
            }));
        }

        let mut winners = 0usize;
        let mut conflicts = 0usize;
        for handle in handles {
            let (idx, unique_receipt, race_outcome) = handle.join().unwrap();
            let verify_store = VerificationStore::open(&db_path).unwrap();
            let (binding, obj) = verify_store
                .resolve_slot(&format!("worker-{idx}"), 0)
                .unwrap()
                .unwrap();
            assert_eq!(binding.object_digest, unique_receipt.primary_digest);
            assert_eq!(obj.payload, json!({"worker": idx}));

            match race_outcome {
                Ok(_) => winners += 1,
                Err(StoreError::ConflictingSlotBinding { .. }) => conflicts += 1,
                Err(other) => panic!("unexpected concurrent publish error: {other}"),
            }
        }

        assert_eq!(winners, 1);
        assert_eq!(conflicts, workers - 1);

        let store = VerificationStore::open(&db_path).unwrap();
        assert_eq!(store.events_for_job("contended-job").unwrap().len(), 1);
        assert!(store.resolve_slot("contended-job", 0).unwrap().is_some());
    }
}
