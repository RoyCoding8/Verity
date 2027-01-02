use super::storage::{private_directory, storage};
use rusqlite::{params, Connection, OptionalExtension, Row, Transaction, TransactionBehavior};
use std::fmt;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use verity_core::sha256::{canonical_json_bytes, domain_separated_digest, CanonicalJsonError};
use verity_core::{DerivationDigest, SpecDigest, TypeError};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const VERIFICATION_DB_FILENAME: &str = "verification.db";

const SCHEMA_SQL: &str = "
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
CREATE INDEX IF NOT EXISTS edge_by_parent ON edge(parent_digest, edge_kind);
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
CREATE INDEX IF NOT EXISTS event_by_job ON event(job_id, seq);
";

macro_rules! str_enum {
    (pub enum $name:ident { $($variant:ident => $str:literal),+ $(,)? }) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name { $($variant),+ }
        impl $name {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $str),+ }
            }
            fn parse(raw: &str) -> Option<Self> {
                match raw { $($str => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

str_enum!(pub enum ObjectKind {
    Plan => "plan", Value => "value", Action => "action", Derivation => "derivation",
    Receipt => "receipt", Counterexample => "counterexample", Evidence => "evidence",
    Tombstone => "tombstone",
});
str_enum!(pub enum EdgeKind {
    DerivesFrom => "derives_from", DependsOnValue => "depends_on_value",
    DependsOnImpl => "depends_on_impl", Evidence => "evidence", PreviousReceipt => "previous_receipt",
});
str_enum!(pub enum EventKind {
    PlanRegistered => "plan_registered", Published => "published", Tombstoned => "tombstoned",
    Cancelled => "cancelled", Failed => "failed",
});

#[derive(Debug)]
pub enum StoreError {
    Io(String),
    Sqlite(rusqlite::Error),
    InvalidInput(String),
    Conflict(String),
    CorruptedObject { digest: SpecDigest, reason: String },
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "verification store I/O error: {msg}"),
            Self::Sqlite(err) => write!(f, "verification store SQLite error: {err}"),
            Self::InvalidInput(msg) => write!(f, "invalid store input: {msg}"),
            Self::Conflict(msg) => f.write_str(msg),
            Self::CorruptedObject { digest, reason } => {
                write!(f, "corrupted object {}: {reason}", digest.to_hex())
            }
        }
    }
}

impl std::error::Error for StoreError {}
impl From<std::io::Error> for StoreError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}
impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sqlite(e)
    }
}
impl From<CanonicalJsonError> for StoreError {
    fn from(e: CanonicalJsonError) -> Self {
        Self::InvalidInput(format!("canonical JSON error: {e}"))
    }
}
impl From<TypeError> for StoreError {
    fn from(e: TypeError) -> Self {
        Self::InvalidInput(format!("invalid stored digest: {e}"))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredObject {
    pub digest: SpecDigest,
    pub kind: ObjectKind,
    pub payload: serde_json::Value,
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotBinding {
    pub job_id: String,
    pub slot: u32,
    pub object_digest: SpecDigest,
    pub plan_id: String,
    pub plan_revision: u64,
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
pub struct ExtraBindingSpec {
    pub slot: u32,
    pub kind: ObjectKind,
    pub payload: serde_json::Value,
    pub edge_kind: EdgeKind,
    pub event_kind: EventKind,
    pub event_detail: serde_json::Value,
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
    pub extra_bindings: Vec<ExtraBindingSpec>,
    pub parent_bindings: Vec<ParentBindingRequirement>,
    pub edges: Vec<EdgeSpec>,
    pub event_kind: EventKind,
    pub event_detail: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishReceipt {
    pub primary_digest: SpecDigest,
}

/// Controller-owned SQLite store for immutable content-addressed objects,
/// edges, versioned plans, invocation-local slot bindings, and audit events.
///
/// Re-binding `(job_id, slot)` to the exact same `(object_digest, plan_id,
/// plan_revision)` is idempotent; conflicting reassignments roll back.
pub struct VerificationStore {
    conn: Connection,
}

impl VerificationStore {
    pub fn open_for_repo(repo: &Path) -> Result<Self, StoreError> {
        let dir = storage(repo).map_err(StoreError::Io)?;
        private_directory(&dir).map_err(StoreError::Io)?;
        Self::open(dir.join(VERIFICATION_DB_FILENAME))
    }

    pub(crate) fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;",
        )?;
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(Self { conn })
    }

    pub fn put_object(
        &mut self,
        kind: ObjectKind,
        payload: &serde_json::Value,
    ) -> Result<SpecDigest, StoreError> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let digest = insert_object_tx(&tx, kind, payload, now_unix_ms())?;
        tx.commit()?;
        Ok(digest)
    }

    pub fn put_derivation(
        &mut self,
        payload: &serde_json::Value,
    ) -> Result<DerivationDigest, StoreError> {
        self.put_object(ObjectKind::Derivation, payload)
            .map(DerivationDigest::from_spec_digest)
    }

    pub fn get_object(&self, digest: SpecDigest) -> Result<Option<StoredObject>, StoreError> {
        get_object_conn(&self.conn, digest)
    }

    /// Registers a new revision of `plan_id` inside `BEGIN IMMEDIATE`.
    pub fn register_plan(
        &mut self,
        plan_id: &str,
        expected_revision: Option<u64>,
        payload: &serde_json::Value,
    ) -> Result<PlanVersion, StoreError> {
        if plan_id.is_empty() {
            return Err(StoreError::InvalidInput("plan_id cannot be empty".into()));
        }
        let now_ms = now_unix_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let current_rev = latest_plan_conn(&tx, plan_id)?.map(|p| p.revision);
        if current_rev != expected_revision {
            return Err(StoreError::Conflict(format!(
                "stale plan revision for '{plan_id}': expected {expected_revision:?}, actual {current_rev:?}"
            )));
        }
        let next_revision = current_rev.unwrap_or(0) + 1;
        let rev_i64 = i64::try_from(next_revision)
            .map_err(|_| StoreError::InvalidInput("plan revision overflow".into()))?;
        let plan_digest = insert_object_tx(&tx, ObjectKind::Plan, payload, now_ms)?;
        let digest_hex = plan_digest.to_hex();

        tx.execute(
            "INSERT INTO plan (plan_id, revision, plan_digest, created_at_ms) VALUES (?1, ?2, ?3, ?4)",
            params![plan_id, rev_i64, digest_hex, now_ms],
        )?;
        insert_event_tx(
            &tx,
            plan_id,
            plan_id,
            rev_i64,
            EventKind::PlanRegistered,
            &digest_hex,
            "{}",
            now_ms,
        )?;
        tx.commit()?;
        Ok(PlanVersion {
            plan_id: plan_id.to_string(),
            revision: next_revision,
            plan_digest,
        })
    }

    pub(crate) fn ensure_plan(
        &mut self,
        plan_id: &str,
        payload: &serde_json::Value,
    ) -> Result<PlanVersion, StoreError> {
        if let Some(existing) = self.latest_plan(plan_id)? {
            return Ok(existing);
        }
        self.register_plan(plan_id, None, payload)
    }

    pub fn latest_plan(&self, plan_id: &str) -> Result<Option<PlanVersion>, StoreError> {
        latest_plan_conn(&self.conn, plan_id)
    }

    /// Atomically verifies plan revision and parent bindings, inserts objects
    /// and edges, binds `(job_id, slot)`, and appends an audit event.
    pub fn publish(&mut self, request: &PublishRequest) -> Result<PublishReceipt, StoreError> {
        if request.job_id.is_empty() || request.plan_id.is_empty() {
            return Err(StoreError::InvalidInput(
                "job_id and plan_id cannot be empty".into(),
            ));
        }
        let detail_json = String::from_utf8(canonical_json_bytes(&request.event_detail)?)
            .map_err(|_| StoreError::InvalidInput("event detail is not valid UTF-8".into()))?;
        let mut extra_detail_jsons = Vec::with_capacity(request.extra_bindings.len());
        for extra in &request.extra_bindings {
            let encoded = String::from_utf8(canonical_json_bytes(&extra.event_detail)?)
                .map_err(|_| StoreError::InvalidInput("event detail is not valid UTF-8".into()))?;
            extra_detail_jsons.push(encoded);
        }
        let now_ms = now_unix_ms();
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;

        let latest = latest_plan_conn(&tx, &request.plan_id)?
            .ok_or_else(|| StoreError::Conflict(format!("plan '{}' not found", request.plan_id)))?;
        if latest.revision != request.expected_plan_revision {
            return Err(StoreError::Conflict(format!(
                "stale plan revision for '{}': expected Some({}), actual Some({})",
                request.plan_id, request.expected_plan_revision, latest.revision
            )));
        }
        if let Some(expected_digest) = request.expected_plan_digest {
            if latest.plan_digest != expected_digest {
                return Err(StoreError::Conflict(format!(
                    "plan digest mismatch for '{}': expected {}, actual {}",
                    request.plan_id,
                    expected_digest.to_hex(),
                    latest.plan_digest.to_hex()
                )));
            }
        }
        let plan_obj = require_object_conn(&tx, latest.plan_digest, "plan object missing")?;
        if plan_obj.kind != ObjectKind::Plan {
            return Err(StoreError::CorruptedObject {
                digest: latest.plan_digest,
                reason: format!("expected plan object kind, found '{}'", plan_obj.kind.as_str()),
            });
        }

        for req in &request.parent_bindings {
            let bound = resolve_binding_conn(&tx, &req.job_id, req.slot)?.ok_or_else(|| {
                StoreError::Conflict(format!(
                    "missing parent binding for job '{}' slot {}",
                    req.job_id, req.slot
                ))
            })?;
            if bound.object_digest != req.expected_digest {
                return Err(StoreError::Conflict(format!(
                    "parent binding mismatch for job '{}' slot {}: expected {}, actual {}",
                    req.job_id,
                    req.slot,
                    req.expected_digest.to_hex(),
                    bound.object_digest.to_hex()
                )));
            }
            require_object_conn(&tx, bound.object_digest, "referenced object missing")?;
        }

        for (kind, payload) in &request.extra_objects {
            insert_object_tx(&tx, *kind, payload, now_ms)?;
        }
        let primary_digest =
            insert_object_tx(&tx, request.primary_kind, &request.primary_payload, now_ms)?;
        let primary_hex = primary_digest.to_hex();

        for edge in &request.edges {
            let child = match edge.child {
                EdgeEndpoint::Primary => primary_digest,
                EdgeEndpoint::Digest(d) => d,
            };
            tx.execute(
                "INSERT OR IGNORE INTO edge (child_digest, parent_digest, edge_kind) VALUES (?1, ?2, ?3)",
                params![child.to_hex(), edge.parent.to_hex(), edge.kind.as_str()],
            )?;
        }

        let rev_i64 = i64::try_from(request.expected_plan_revision)
            .map_err(|_| StoreError::InvalidInput("plan revision overflow".into()))?;
        bind_slot_tx(
            &tx,
            &request.job_id,
            request.slot,
            primary_digest,
            &primary_hex,
            &request.plan_id,
            request.expected_plan_revision,
            rev_i64,
            now_ms,
        )?;
        insert_event_tx(
            &tx,
            &request.job_id,
            &request.plan_id,
            rev_i64,
            request.event_kind,
            &primary_hex,
            &detail_json,
            now_ms,
        )?;

        for (extra, extra_detail_json) in request
            .extra_bindings
            .iter()
            .zip(extra_detail_jsons.iter())
        {
            let extra_digest = insert_object_tx(&tx, extra.kind, &extra.payload, now_ms)?;
            let extra_hex = extra_digest.to_hex();
            tx.execute(
                "INSERT OR IGNORE INTO edge (child_digest, parent_digest, edge_kind) VALUES (?1, ?2, ?3)",
                params![extra_hex, primary_hex, extra.edge_kind.as_str()],
            )?;
            bind_slot_tx(
                &tx,
                &request.job_id,
                extra.slot,
                extra_digest,
                &extra_hex,
                &request.plan_id,
                request.expected_plan_revision,
                rev_i64,
                now_ms,
            )?;
            insert_event_tx(
                &tx,
                &request.job_id,
                &request.plan_id,
                rev_i64,
                extra.event_kind,
                &extra_hex,
                extra_detail_json,
                now_ms,
            )?;
        }

        tx.commit()?;
        Ok(PublishReceipt { primary_digest })
    }

    /// Resolves `(job_id, slot)` and verifies the object digest. Fails closed on corruption.
    pub fn resolve_slot(
        &self,
        job_id: &str,
        slot: u32,
    ) -> Result<Option<(SlotBinding, StoredObject)>, StoreError> {
        let Some(binding) = resolve_binding_conn(&self.conn, job_id, slot)? else {
            return Ok(None);
        };
        let obj = require_object_conn(
            &self.conn,
            binding.object_digest,
            "binding references missing object",
        )?;
        Ok(Some((binding, obj)))
    }

    pub fn list_bindings(&self, job_id: &str) -> Result<Vec<SlotBinding>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT job_id, slot, object_digest, plan_id, plan_revision
             FROM binding WHERE job_id = ?1 ORDER BY slot ASC",
        )?;
        let rows = stmt.query_map(params![job_id], decode_binding_row)?;
        rows.map(|r| parse_binding(r?)).collect()
    }

    /// Returns `(next_slot, latest_receipt_or_tombstone)` for `job_id` in one query.
    pub(crate) fn tombstone_slot_state(
        &self,
        job_id: &str,
    ) -> Result<(u32, Option<(u32, SpecDigest)>), StoreError> {
        let (max_slot, prev_slot, prev_digest): (Option<i64>, Option<i64>, Option<String>) =
            self.conn.query_row(
                "WITH latest AS (
                     SELECT b.slot, b.object_digest FROM binding b
                     JOIN object o ON o.digest = b.object_digest
                     WHERE b.job_id = ?1 AND o.kind IN ('receipt', 'tombstone')
                     ORDER BY b.slot DESC LIMIT 1
                 )
                 SELECT (SELECT MAX(slot) FROM binding WHERE job_id = ?1),
                        (SELECT slot FROM latest),
                        (SELECT object_digest FROM latest)",
                params![job_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
        let next_slot = match max_slot {
            Some(s) => u32::try_from(s)
                .ok()
                .and_then(|n| n.checked_add(1))
                .ok_or_else(|| StoreError::InvalidInput("tombstone slot overflow".into()))?,
            None => 0,
        };
        let previous = match (prev_slot, prev_digest) {
            (Some(s), Some(hex)) => Some((
                u32::try_from(s)
                    .map_err(|_| StoreError::InvalidInput("negative slot in database".into()))?,
                SpecDigest::parse_hex(&hex)?,
            )),
            _ => None,
        };
        Ok((next_slot, previous))
    }

    pub fn parents_of(&self, child: SpecDigest) -> Result<Vec<ObjectEdge>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT child_digest, parent_digest, edge_kind FROM edge
             WHERE child_digest = ?1 ORDER BY parent_digest ASC, edge_kind ASC",
        )?;
        let rows = stmt.query_map(params![child.to_hex()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        rows.map(|row| {
            let (child_hex, parent_hex, kind_str) = row?;
            Ok(ObjectEdge {
                child_digest: SpecDigest::parse_hex(&child_hex)?,
                parent_digest: SpecDigest::parse_hex(&parent_hex)?,
                edge_kind: EdgeKind::parse(&kind_str).ok_or_else(|| {
                    StoreError::InvalidInput("unknown edge_kind in database".into())
                })?,
            })
        })
        .collect()
    }

    pub fn events_for_job(&self, job_id: &str) -> Result<Vec<AuditEvent>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, job_id, plan_id, plan_revision, event_kind, object_digest, detail_json
             FROM event WHERE job_id = ?1 ORDER BY seq ASC",
        )?;
        let rows = stmt.query_map(params![job_id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6)?,
            ))
        })?;
        rows.map(|row| {
            let (seq, job_id, plan_id, plan_rev, kind_str, digest_hex, detail_json) = row?;
            Ok(AuditEvent {
                seq,
                job_id,
                plan_id,
                plan_revision: u64::try_from(plan_rev).map_err(|_| {
                    StoreError::InvalidInput("negative plan revision in database".into())
                })?,
                event_kind: EventKind::parse(&kind_str).ok_or_else(|| {
                    StoreError::InvalidInput("unknown event_kind in database".into())
                })?,
                object_digest: digest_hex
                    .as_deref()
                    .map(SpecDigest::parse_hex)
                    .transpose()?,
                detail: serde_json::from_str(&detail_json).map_err(|_| {
                    StoreError::InvalidInput("invalid event detail_json in database".into())
                })?,
            })
        })
        .collect()
    }
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

fn fetch_raw_object(
    conn: &Connection,
    digest_hex: &str,
) -> rusqlite::Result<Option<(String, Vec<u8>)>> {
    conn.query_row(
        "SELECT kind, body FROM object WHERE digest = ?1",
        params![digest_hex],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .optional()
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
    if let Some((existing_kind, existing_body)) = fetch_raw_object(tx, &digest_hex)? {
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

#[allow(clippy::too_many_arguments)]
fn bind_slot_tx(
    tx: &Transaction<'_>,
    job_id: &str,
    slot: u32,
    digest: SpecDigest,
    digest_hex: &str,
    plan_id: &str,
    plan_revision: u64,
    rev_i64: i64,
    now_ms: i64,
) -> Result<(), StoreError> {
    if let Some(existing) = resolve_binding_conn(tx, job_id, slot)? {
        if existing.object_digest != digest
            || existing.plan_id != plan_id
            || existing.plan_revision != plan_revision
        {
            return Err(StoreError::Conflict(format!(
                "conflicting slot binding for job '{job_id}' slot {slot}: existing {}, attempted {digest_hex}",
                existing.object_digest.to_hex(),
            )));
        }
        return Ok(());
    }
    tx.execute(
        "INSERT INTO binding (job_id, slot, object_digest, plan_id, plan_revision, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![job_id, i64::from(slot), digest_hex, plan_id, rev_i64, now_ms],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_event_tx(
    tx: &Transaction<'_>,
    job_id: &str,
    plan_id: &str,
    plan_revision: i64,
    event_kind: EventKind,
    object_digest_hex: &str,
    detail_json: &str,
    now_ms: i64,
) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO event (job_id, plan_id, plan_revision, event_kind, object_digest, detail_json, created_at_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![job_id, plan_id, plan_revision, event_kind.as_str(), object_digest_hex, detail_json, now_ms],
    )?;
    Ok(())
}

fn get_object_conn(
    conn: &Connection,
    digest: SpecDigest,
) -> Result<Option<StoredObject>, StoreError> {
    let corrupt = |reason: String| StoreError::CorruptedObject { digest, reason };
    let Some((kind_str, body)) = fetch_raw_object(conn, &digest.to_hex())? else {
        return Ok(None);
    };
    let kind = ObjectKind::parse(&kind_str)
        .ok_or_else(|| corrupt(format!("unknown object kind '{kind_str}'")))?;
    let recomputed = domain_separated_digest(&kind_str, &body).map_err(|err| {
        corrupt(format!(
            "invalid stored kind for digest verification: {err}"
        ))
    })?;
    if recomputed != digest {
        return Err(corrupt(format!(
            "digest mismatch: stored body hashes to {}",
            recomputed.to_hex()
        )));
    }
    let payload = serde_json::from_slice(&body)
        .map_err(|err| corrupt(format!("stored body is not valid JSON: {err}")))?;
    Ok(Some(StoredObject {
        digest,
        kind,
        payload,
    }))
}

fn require_object_conn(
    conn: &Connection,
    digest: SpecDigest,
    missing_reason: &str,
) -> Result<StoredObject, StoreError> {
    get_object_conn(conn, digest)?.ok_or_else(|| StoreError::CorruptedObject {
        digest,
        reason: missing_reason.into(),
    })
}

fn latest_plan_conn(conn: &Connection, plan_id: &str) -> Result<Option<PlanVersion>, StoreError> {
    let row: Option<(i64, String)> = conn
        .query_row(
            "SELECT revision, plan_digest FROM plan WHERE plan_id = ?1 ORDER BY revision DESC LIMIT 1",
            params![plan_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    row.map(|(rev, digest_hex)| {
        Ok(PlanVersion {
            plan_id: plan_id.to_string(),
            revision: u64::try_from(rev).map_err(|_| {
                StoreError::InvalidInput("negative plan revision in database".into())
            })?,
            plan_digest: SpecDigest::parse_hex(&digest_hex)?,
        })
    })
    .transpose()
}

fn decode_binding_row(row: &Row<'_>) -> rusqlite::Result<(String, i64, String, String, i64)> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
    ))
}

fn parse_binding(
    (job_id, slot, digest_hex, plan_id, plan_rev): (String, i64, String, String, i64),
) -> Result<SlotBinding, StoreError> {
    Ok(SlotBinding {
        job_id,
        slot: u32::try_from(slot)
            .map_err(|_| StoreError::InvalidInput("negative slot in database".into()))?,
        object_digest: SpecDigest::parse_hex(&digest_hex)?,
        plan_id,
        plan_revision: u64::try_from(plan_rev)
            .map_err(|_| StoreError::InvalidInput("negative plan revision in database".into()))?,
    })
}

fn resolve_binding_conn(
    conn: &Connection,
    job_id: &str,
    slot: u32,
) -> Result<Option<SlotBinding>, StoreError> {
    conn.query_row(
        "SELECT job_id, slot, object_digest, plan_id, plan_revision
         FROM binding WHERE job_id = ?1 AND slot = ?2",
        params![job_id, i64::from(slot)],
        decode_binding_row,
    )
    .optional()?
    .map(parse_binding)
    .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git;
    use serde_json::json;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Barrier};
    use std::thread;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "verity-vstore-{label}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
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

    fn open_with_plan(label: &str, plan_id: &str) -> (TempDir, VerificationStore, PlanVersion) {
        let dir = TempDir::new(label);
        let mut store = VerificationStore::open(dir.path().join(VERIFICATION_DB_FILENAME)).unwrap();
        let plan = store
            .register_plan(plan_id, None, &json!({"v": 1}))
            .unwrap();
        (dir, store, plan)
    }

    fn base_publish(
        job_id: &str,
        plan_id: &str,
        rev: u64,
        slot: u32,
        payload: serde_json::Value,
    ) -> PublishRequest {
        PublishRequest {
            job_id: job_id.into(),
            plan_id: plan_id.into(),
            expected_plan_revision: rev,
            expected_plan_digest: None,
            slot,
            primary_kind: ObjectKind::Receipt,
            primary_payload: payload,
            extra_objects: vec![],
            extra_bindings: vec![],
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
        let store = VerificationStore::open_for_repo(dir.path()).unwrap();
        assert!(dir
            .path()
            .join(".git/verity-delegations")
            .join(VERIFICATION_DB_FILENAME)
            .is_file());
        let fk: i64 = store
            .conn
            .query_row("PRAGMA foreign_keys;", [], |r| r.get(0))
            .unwrap();
        let journal: String = store
            .conn
            .query_row("PRAGMA journal_mode;", [], |r| r.get(0))
            .unwrap();
        assert_eq!((fk, journal.to_ascii_lowercase().as_str()), (1, "wal"));
    }

    #[test]
    fn typed_digests_canonical_json_and_edges_round_trip() {
        let (_dir, mut store, plan) = open_with_plan("typed-digests", "plan-1");
        assert_eq!(plan.revision, 1);

        let val_a = store
            .put_object(ObjectKind::Value, &json!({"b": 2, "a": 1}))
            .unwrap();
        let val_b = store
            .put_object(ObjectKind::Value, &json!({"a": 1, "b": 2}))
            .unwrap();
        let action = store
            .put_object(ObjectKind::Action, &json!({"a": 1, "b": 2}))
            .unwrap();
        let deriv = store.put_derivation(&json!({"a": 1, "b": 2})).unwrap();
        assert_eq!(val_a, val_b);
        assert_ne!(val_a, action);
        assert_ne!(val_a, deriv.as_spec_digest());
        assert_ne!(action, deriv.as_spec_digest());

        let mut req = base_publish("job-1", "plan-1", 1, 0, json!({"status": "passed"}));
        req.edges = vec![
            EdgeSpec {
                child: EdgeEndpoint::Primary,
                parent: val_a,
                kind: EdgeKind::DependsOnValue,
            },
            EdgeSpec {
                child: EdgeEndpoint::Primary,
                parent: deriv.as_spec_digest(),
                kind: EdgeKind::DerivesFrom,
            },
        ];
        let receipt = store.publish(&req).unwrap();
        let parents = store.parents_of(receipt.primary_digest).unwrap();
        assert_eq!(parents.len(), 2);
        assert!(parents
            .iter()
            .any(|e| e.parent_digest == val_a && e.edge_kind == EdgeKind::DependsOnValue));

        let (binding, obj) = store.resolve_slot("job-1", 0).unwrap().unwrap();
        assert_eq!(
            (binding.object_digest, obj.kind, obj.payload),
            (
                receipt.primary_digest,
                ObjectKind::Receipt,
                json!({"status": "passed"})
            )
        );
    }

    #[test]
    fn publish_rejects_conflicts_and_fk_failures_without_partial_writes() {
        let (_dir, mut store, rev1) = open_with_plan("rollback-table", "plan-rb");
        let rev2 = store
            .register_plan("plan-rb", Some(1), &json!({"v": 2}))
            .unwrap();
        assert_eq!((rev1.revision, rev2.revision), (1, 2));
        assert!(matches!(
            store.register_plan("plan-rb", Some(1), &json!({"v": 3})),
            Err(StoreError::Conflict(m)) if m.contains("stale plan revision")
        ));

        let existing_req = base_publish("job-occupied", "plan-rb", 2, 0, json!({"result": "a"}));
        let existing = store.publish(&existing_req).unwrap();
        assert_eq!(
            store.publish(&existing_req).unwrap().primary_digest,
            existing.primary_digest
        );
        let upstream = store
            .publish(&base_publish(
                "upstream-job",
                "plan-rb",
                2,
                0,
                json!({"up": 1}),
            ))
            .unwrap();

        let wrong = SpecDigest::of_spec("wrong-digest");
        let with_parent = |job: &str, parent_job: &str, c: i32| {
            let mut r = base_publish(job, "plan-rb", 2, 0, json!({"c": c}));
            r.parent_bindings.push(ParentBindingRequirement {
                job_id: parent_job.into(),
                slot: 0,
                expected_digest: wrong,
            });
            r
        };
        let mut plan_digest_req = base_publish("job-plan-digest", "plan-rb", 2, 0, json!({"c": 2}));
        plan_digest_req.expected_plan_digest = Some(wrong);
        let mut fk_req = base_publish("job-fk", "plan-rb", 2, 0, json!({"c": 4}));
        fk_req
            .extra_objects
            .push((ObjectKind::Evidence, json!({"ev": "fk"})));
        fk_req.edges.push(EdgeSpec {
            child: EdgeEndpoint::Primary,
            parent: wrong,
            kind: EdgeKind::DerivesFrom,
        });

        let cases: [(&str, PublishRequest, Option<&str>); 6] = [
            (
                "stale_plan_revision",
                base_publish("job-stale", "plan-rb", 1, 0, json!({"c": 1})),
                Some("stale plan revision"),
            ),
            (
                "plan_digest_mismatch",
                plan_digest_req,
                Some("plan digest mismatch"),
            ),
            (
                "conflicting_slot_binding",
                base_publish("job-occupied", "plan-rb", 2, 0, json!({"c": 3})),
                Some("conflicting slot binding"),
            ),
            ("edge_fk_violation", fk_req, None),
            (
                "missing_parent_binding",
                with_parent("job-no-parent", "no-such-job", 5),
                Some("missing parent binding"),
            ),
            (
                "parent_binding_mismatch",
                with_parent("job-bad-parent", "upstream-job", 6),
                Some("parent binding mismatch"),
            ),
        ];

        for (label, req, expect_conflict) in cases {
            let primary = verity_core::canonical_object_digest(
                req.primary_kind.as_str(),
                &req.primary_payload,
            )
            .unwrap();
            let extras: Vec<_> = req
                .extra_objects
                .iter()
                .map(|(k, p)| verity_core::canonical_object_digest(k.as_str(), p).unwrap())
                .collect();
            let err = store.publish(&req).unwrap_err();
            match expect_conflict {
                Some(sub) => assert!(
                    matches!(&err, StoreError::Conflict(m) if m.contains(sub)),
                    "{label}: {err}"
                ),
                None => assert!(matches!(err, StoreError::Sqlite(_)), "{label}: {err}"),
            }
            assert!(
                store.get_object(primary).unwrap().is_none(),
                "{label}: primary leaked"
            );
            for d in extras {
                assert!(
                    store.get_object(d).unwrap().is_none(),
                    "{label}: extra leaked"
                );
            }
            if req.job_id == "job-occupied" {
                assert_eq!(
                    store
                        .resolve_slot("job-occupied", 0)
                        .unwrap()
                        .unwrap()
                        .0
                        .object_digest,
                    existing.primary_digest
                );
            } else {
                assert!(
                    store.list_bindings(&req.job_id).unwrap().is_empty(),
                    "{label}"
                );
                assert!(
                    store.events_for_job(&req.job_id).unwrap().is_empty(),
                    "{label}"
                );
            }
        }
        assert_eq!(
            store
                .resolve_slot("upstream-job", 0)
                .unwrap()
                .unwrap()
                .0
                .object_digest,
            upstream.primary_digest
        );
    }

    #[test]
    fn corrupted_blob_fails_closed_on_read_slot_resolution_and_parent_check() {
        let (_dir, mut store, _) = open_with_plan("corrupt-blob", "plan-c");
        let parent = store
            .publish(&base_publish(
                "parent-job",
                "plan-c",
                1,
                0,
                json!({"ok": true}),
            ))
            .unwrap();
        store
            .conn
            .execute(
                "UPDATE object SET body = ?1 WHERE digest = ?2",
                params![b"{\"ok\":false}".as_slice(), parent.primary_digest.to_hex()],
            )
            .unwrap();

        fn assert_corrupt<T>(r: Result<T, StoreError>, expected: SpecDigest) {
            assert!(
                matches!(r, Err(StoreError::CorruptedObject { digest, .. }) if digest == expected)
            );
        }
        assert_corrupt(
            store.get_object(parent.primary_digest),
            parent.primary_digest,
        );
        assert_corrupt(store.resolve_slot("parent-job", 0), parent.primary_digest);

        let mut child = base_publish("child-job", "plan-c", 1, 0, json!({"derived": true}));
        child.parent_bindings.push(ParentBindingRequirement {
            job_id: "parent-job".into(),
            slot: 0,
            expected_digest: parent.primary_digest,
        });
        assert_corrupt(store.publish(&child), parent.primary_digest);
        assert!(store.list_bindings("child-job").unwrap().is_empty());
    }

    #[test]
    fn concurrent_begin_immediate_writers_serialize_cleanly() {
        let (dir, setup, _) = open_with_plan("concurrent", "shared-plan");
        let db_path = dir.path().join(VERIFICATION_DB_FILENAME);
        drop(setup);

        let workers = 8usize;
        let barrier = Arc::new(Barrier::new(workers));
        let handles: Vec<_> = (0..workers)
            .map(|idx| {
                let (db_path, barrier) = (db_path.clone(), Arc::clone(&barrier));
                thread::spawn(move || {
                    let mut store = VerificationStore::open(&db_path).unwrap();
                    barrier.wait();
                    let unique = store
                        .publish(&base_publish(
                            &format!("worker-{idx}"),
                            "shared-plan",
                            1,
                            0,
                            json!({"worker": idx}),
                        ))
                        .unwrap();
                    let race = store.publish(&base_publish(
                        "contended-job",
                        "shared-plan",
                        1,
                        0,
                        json!({"winner": idx}),
                    ));
                    (idx, unique, race)
                })
            })
            .collect();

        let (mut winners, mut conflicts) = (0usize, 0usize);
        let verify_store = VerificationStore::open(&db_path).unwrap();
        for handle in handles {
            let (idx, unique, race) = handle.join().unwrap();
            let (binding, obj) = verify_store
                .resolve_slot(&format!("worker-{idx}"), 0)
                .unwrap()
                .unwrap();
            assert_eq!(
                (binding.object_digest, obj.payload),
                (unique.primary_digest, json!({"worker": idx}))
            );
            match race {
                Ok(_) => winners += 1,
                Err(StoreError::Conflict(m)) if m.contains("conflicting slot binding") => {
                    conflicts += 1
                }
                Err(other) => panic!("unexpected concurrent publish error: {other}"),
            }
        }
        assert_eq!((winners, conflicts), (1, workers - 1));
        assert_eq!(
            verify_store.events_for_job("contended-job").unwrap().len(),
            1
        );
        assert!(verify_store
            .resolve_slot("contended-job", 0)
            .unwrap()
            .is_some());
    }

    #[test]
    fn publish_commits_extra_bindings_atomically_and_rolls_back_on_conflict() {
        let (_dir, mut store, plan) = open_with_plan("extra-bindings", "plan-eb");
        let mut req = base_publish("job-eb", "plan-eb", 1, 0, json!({"ok": false}));
        req.extra_bindings.push(ExtraBindingSpec {
            slot: 1,
            kind: ObjectKind::Counterexample,
            payload: json!({"ce": 1}),
            edge_kind: EdgeKind::DerivesFrom,
            event_kind: EventKind::Published,
            event_detail: json!({"role": "diag", "ref": 1}),
        });
        let receipt = store.publish(&req).unwrap();
        let (b1, o1) = store.resolve_slot("job-eb", 1).unwrap().unwrap();
        assert_eq!(o1.kind, ObjectKind::Counterexample);
        assert!(store
            .parents_of(b1.object_digest)
            .unwrap()
            .iter()
            .any(|e| e.parent_digest == receipt.primary_digest
                && e.edge_kind == EdgeKind::DerivesFrom));

        // Conflicting extra_binding on slot 0 must roll back primary and all events.
        let mut conflict_req = base_publish("job-rollback", "plan-eb", 1, 0, json!({"ok": false}));
        conflict_req.extra_bindings.push(ExtraBindingSpec {
            slot: 0,
            kind: ObjectKind::Counterexample,
            payload: json!({"ce": "collides"}),
            edge_kind: EdgeKind::DerivesFrom,
            event_kind: EventKind::Published,
            event_detail: json!({"role": "diag", "ref": 0}),
        });
        assert!(matches!(
            store.publish(&conflict_req),
            Err(StoreError::Conflict(m)) if m.contains("conflicting slot binding")
        ));
        assert!(store.list_bindings("job-rollback").unwrap().is_empty());
        assert!(store.events_for_job("job-rollback").unwrap().is_empty());

        // Corrupted plan object must fail closed inside publish.
        store
            .conn
            .execute(
                "UPDATE object SET body = ?1 WHERE digest = ?2",
                params![b"{\"v\":999}".as_slice(), plan.plan_digest.to_hex()],
            )
            .unwrap();
        let err = store
            .publish(&base_publish("job-bad-plan", "plan-eb", 1, 0, json!({"x": 1})))
            .unwrap_err();
        assert!(
            matches!(err, StoreError::CorruptedObject { digest, .. } if digest == plan.plan_digest)
        );
        assert!(store.list_bindings("job-bad-plan").unwrap().is_empty());
    }
}
