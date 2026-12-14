//! Durable admission, output reservations and actual-attempt budgets. This is
//! workflow accounting, separate from the learned content catalogue.
use super::diagnostics::{Diagnostics, LookupOutcome, StorageSkip};
use crate::notify::assistant_error::Error;
use crate::notify::assistant_operations::hash_json;
use crate::notify::config::LlmLearning;
use crate::notify::llm::{knowledge, learned};
use crate::notify::scope::{Audience, Domain, Origin};
use crate::storage::Store;
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};

const RUN_LIMIT: usize = 200;
const MAX_ATTEMPTS: usize = 2400;
pub(super) const RUN_SECONDS: u64 = 90;
const OUTPUT_BYTES: usize = 8448;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Running,
    Empty,
    Proposed,
    Failed,
    Revoked,
    Capacity,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FailureReason {
    Cancelled,
    BindingChanged,
    AlreadyConsumed,
    Timeout,
    Revoked,
    InputBudget,
    ResponseSize,
    ResponseJson,
    Store,
    Capacity,
    Commit,
    Model,
    SourceCapacity,
    Other,
}

impl FailureReason {
    pub(super) fn from_code(reason: &'static str) -> Self {
        match reason {
            "cancelled" => Self::Cancelled,
            "binding_changed" => Self::BindingChanged,
            "already_consumed" => Self::AlreadyConsumed,
            "timeout" => Self::Timeout,
            "revoked" => Self::Revoked,
            "input_budget" => Self::InputBudget,
            "response_size" => Self::ResponseSize,
            "response_json" => Self::ResponseJson,
            "store" => Self::Store,
            "capacity" => Self::Capacity,
            "commit" => Self::Commit,
            "model" => Self::Model,
            "source_capacity" => Self::SourceCapacity,
            _ => Self::Other,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Run {
    pub id: String,
    pub origin: Origin,
    pub domain: Domain,
    pub audience: Audience,
    pub started_at: u64,
    pub finished_at: Option<u64>,
    pub outcome: Outcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_reason: Option<FailureReason>,
    pub pending_ids: Vec<String>,
    pub accepted_ids: Vec<String>,
    pub received: u64,
    pub admitted: u64,
    pub dropped: u64,
    pub model_attempts: u32,
    pub search_requests: u32,
    pub page_requests: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostics: Option<Diagnostics>,
    pub revision: u64,
    pub epoch: u64,
    pub generation: u64,
    pub link_generation: u64,
    pub event_keys: Vec<String>,
    pub permission_digest: String,
    pub reserved_slots: usize,
    pub reserved_bytes: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub reserved_source_bytes: usize,
}
fn is_zero(value: &usize) -> bool {
    *value == 0
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AttemptKind {
    Batch,
    Model,
    Search,
    Page,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Attempt {
    pub kind: AttemptKind,
    pub source: String,
    pub at: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(
    tag = "record",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Record {
    State {
        revision: u64,
        epoch: u64,
        at: u64,
    },
    Budget {
        revision: u64,
        attempts: Vec<Attempt>,
        at: u64,
    },
    Run(Box<Run>),
}

pub(crate) fn initialize(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS learning_runs (
        id TEXT PRIMARY KEY, source TEXT NOT NULL, outcome TEXT NOT NULL,
        started_at INTEGER NOT NULL, reserved_slots INTEGER NOT NULL, reserved_bytes INTEGER NOT NULL,
        bytes INTEGER NOT NULL, meta_json TEXT NOT NULL,digest TEXT NOT NULL,body TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS learning_runs_latest ON learning_runs(started_at DESC,id);
    CREATE TABLE IF NOT EXISTS learning_accounting (
        id TEXT PRIMARY KEY,bytes INTEGER NOT NULL,meta_json TEXT NOT NULL,digest TEXT NOT NULL,body TEXT NOT NULL
    );
    CREATE VIEW IF NOT EXISTS learning_run_inventory AS
        SELECT id,bytes,meta_json,digest,body FROM learning_runs
        UNION ALL SELECT id,bytes,meta_json,digest,body FROM learning_accounting;")?;
    Ok(())
}
fn encode(value: &impl Serialize) -> Result<String, Error> {
    serde_json::to_string(value).map_err(|_| Error::Invalid("learning_run_encoding"))
}
fn key(record: &Record) -> String {
    match record {
        Record::State { .. } => "learning_run_state".into(),
        Record::Budget { .. } => "learning_run_budget".into(),
        Record::Run(run) => format!("learning_run_{}", run.id),
    }
}
fn meta(record: &Record, body: &str) -> knowledge::DocMeta {
    let (revision, at) = match record {
        Record::State { revision, at, .. } | Record::Budget { revision, at, .. } => {
            (*revision, *at)
        }
        Record::Run(run) => (run.revision, run.finished_at.unwrap_or(run.started_at)),
    };
    knowledge::DocMeta {
        id: key(record),
        title: String::new(),
        filename: String::new(),
        created_at: at,
        bytes: body.len() as u64,
        chunk_count: 0,
        scope: knowledge::Scope::local_ids(vec![]),
        source_pack: String::new(),
        source_path: String::new(),
        pack_version: String::new(),
        kind: knowledge::DocKind::LearningRun,
        publication: None,
        revision,
        updated_at: at,
    }
}
fn validate(record: &Record) -> Result<(), Error> {
    match record {
        Record::Run(run) => {
            if !run.id.starts_with("lr_")
                || run.id.len() != 67
                || !run.id[3..].bytes().all(|b| b.is_ascii_hexdigit())
                || !run.origin.valid()
                || !run.domain.valid()
                || run.audience
                    != (Audience::Community {
                        domain: run.domain.clone(),
                    })
                || run.started_at == 0
                || run.event_keys.is_empty()
                || run.event_keys.len() > 64
                || run.event_keys.iter().any(|key| key.len() != 64)
                || run.model_attempts > 2
                || run.search_requests + run.page_requests > 2
                || run.pending_ids.len() > 8
                || run.accepted_ids.len() > 8
                || run.reserved_slots > 8
                || run.reserved_source_bytes > learned::source_record::MAX_WINDOW_BYTES + 256
                || run.reserved_bytes
                    != run.reserved_slots * OUTPUT_BYTES + run.reserved_source_bytes
                || run.revision == 0
                || run.epoch == 0
                || run.finished_at.is_some_and(|at| at < run.started_at)
                || run.failure_reason.is_some()
                    && !matches!(run.outcome, Outcome::Failed | Outcome::Revoked)
                || (run.outcome != Outcome::Running
                    && (run.reserved_slots != 0
                        || run.reserved_source_bytes != 0
                        || run.finished_at.is_none()))
            {
                return Err(Error::Invalid("learning_run"));
            }
            if let Some(diagnostics) = &run.diagnostics {
                if !diagnostics.valid()
                    || diagnostics.proposed as usize != run.pending_ids.len()
                    || run.model_attempts == 0
                    || (diagnostics.lookup == LookupOutcome::Proposed && run.model_attempts != 2)
                    || run.outcome
                        != if diagnostics.proposed == 0 {
                            Outcome::Empty
                        } else {
                            Outcome::Proposed
                        }
                {
                    return Err(Error::Invalid("learning_diagnostics"));
                }
            }
        }
        Record::State {
            revision,
            epoch,
            at,
        } if *revision == 0 || *epoch == 0 || *at == 0 => {
            return Err(Error::Invalid("learning_state"))
        }
        Record::Budget {
            revision,
            attempts,
            at,
        } if *revision == 0
            || *at == 0
            || attempts.len() > MAX_ATTEMPTS
            || attempts
                .iter()
                .any(|attempt| attempt.at == 0 || attempt.source.len() != 64) =>
        {
            return Err(Error::Invalid("learning_budget"))
        }
        _ => {}
    }
    Ok(())
}
fn write(tx: &Transaction<'_>, record: &Record) -> Result<(), Error> {
    validate(record)?;
    let body = encode(record)?;
    if body.len() > knowledge::MAX_DOC_BYTES {
        return Err(Error::Capacity("learning_run_bytes"));
    }
    let raw = encode(&meta(record, &body))?;
    let digest = knowledge::replication::document_digest(&raw, &body);
    if let Record::Run(run) = record {
        tx.execute("INSERT INTO learning_runs(id,source,outcome,started_at,reserved_slots,reserved_bytes,bytes,meta_json,digest,body) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10) ON CONFLICT(id) DO UPDATE SET source=excluded.source,outcome=excluded.outcome,started_at=excluded.started_at,reserved_slots=excluded.reserved_slots,reserved_bytes=excluded.reserved_bytes,bytes=excluded.bytes,meta_json=excluded.meta_json,digest=excluded.digest,body=excluded.body",params![key(record),hash_json(&run.origin),encode(&run.outcome)?,run.started_at,run.reserved_slots,run.reserved_bytes,body.len(),raw,digest,body])?;
    } else {
        tx.execute("INSERT INTO learning_accounting(id,bytes,meta_json,digest,body) VALUES(?1,?2,?3,?4,?5) ON CONFLICT(id) DO UPDATE SET bytes=excluded.bytes,meta_json=excluded.meta_json,digest=excluded.digest,body=excluded.body",params![key(record),body.len(),raw,digest,body])?;
    }
    Ok(())
}
fn read(conn: &Connection, id: &str) -> Result<Option<Record>, Error> {
    let body: Option<String> = conn
        .query_row(
            "SELECT body FROM learning_run_inventory WHERE id=?1",
            [id],
            |row| row.get(0),
        )
        .optional()?;
    body.map(|body| {
        let record: Record =
            serde_json::from_str(&body).map_err(|_| Error::Invalid("learning_run"))?;
        validate(&record)?;
        Ok(record)
    })
    .transpose()
}
pub(crate) fn initialize_fresh_in(tx: &Transaction<'_>) -> Result<(), Error> {
    if read(tx, "learning_run_state")?.is_none() {
        write(
            tx,
            &Record::State {
                revision: 1,
                epoch: 1,
                at: crate::storage::now(),
            },
        )?;
    }
    Ok(())
}
pub(crate) fn epoch_in(conn: &Connection) -> Result<u64, Error> {
    match read(conn, "learning_run_state")? {
        Some(Record::State { epoch, .. }) => Ok(epoch),
        _ => Err(Error::LifecycleInactive),
    }
}
pub(crate) fn epoch(store: &Store) -> Result<u64, Error> {
    epoch_in(&knowledge::read(store)?)
}

/// Bootstrap is an explicit corpus-adoption decision. Only an untouched local
/// initializer may yield its timestamp to the writer; any budget, run or reset
/// makes the existing state authoritative against rollback.
pub(crate) struct Baseline {
    state: Option<Record>,
    pristine: bool,
}
pub(crate) fn pristine_in(conn: &Connection) -> Result<bool, Error> {
    Ok(baseline_in(conn, true)?.pristine)
}

pub(crate) fn baseline_in(conn: &Connection, pristine: bool) -> Result<Baseline, Error> {
    let state = read(conn, "learning_run_state")?;
    let only_initial_state: bool = conn.query_row(
        "SELECT COUNT(*)=1 AND MIN(id)='learning_run_state' FROM learning_run_inventory",
        [],
        |row| row.get(0),
    )?;
    let pristine = pristine
        && only_initial_state
        && matches!(
            &state,
            Some(Record::State {
                revision: 1,
                epoch: 1,
                ..
            })
        );
    Ok(Baseline { state, pristine })
}
pub(crate) fn adopt_pristine_in(tx: &Transaction<'_>, baseline: &Baseline) -> Result<(), Error> {
    if !baseline.pristine {
        return Ok(());
    }
    let current = baseline_in(tx, true)?;
    if !current.pristine || encode(&current.state)? != encode(&baseline.state)? {
        return Err(Error::Invalid("learning_bootstrap_changed"));
    }
    let staged: Option<String> = tx
        .query_row(
            "SELECT body FROM knowledge_staging WHERE id='learning_run_state'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let incoming: Record = serde_json::from_str(
        staged
            .as_deref()
            .ok_or(Error::Invalid("learning_state_missing"))?,
    )
    .map_err(|_| Error::Invalid("learning_state"))?;
    if !matches!(&incoming, Record::State { .. }) {
        return Err(Error::Invalid("learning_state"));
    }
    validate(&incoming)?;
    tx.execute(
        "DELETE FROM learning_accounting WHERE id='learning_run_state'",
        [],
    )?;
    Ok(())
}
pub(crate) fn validate_transition_in(conn: &Connection, baseline: &Baseline) -> Result<(), Error> {
    validate_inventory_in(conn)?;
    let Some(before) = &baseline.state else {
        return Ok(());
    };
    let after =
        read(conn, "learning_run_state")?.ok_or(Error::Invalid("learning_state_missing"))?;
    if baseline.pristine {
        return Ok(());
    }
    match (before, &after) {
        (
            Record::State {
                revision: before_revision,
                epoch: before_epoch,
                ..
            },
            Record::State {
                revision: after_revision,
                epoch: after_epoch,
                ..
            },
        ) if after_epoch >= before_epoch
            && after_revision >= before_revision
            && (after_revision > before_revision || encode(before)? == encode(&after)?) =>
        {
            Ok(())
        }
        _ => Err(Error::Invalid("learning_run_downgrade")),
    }
}
pub(super) fn get_in(conn: &Connection, id: &str) -> Result<Option<Run>, Error> {
    match read(conn, &format!("learning_run_{id}"))? {
        Some(Record::Run(run)) => Ok(Some(*run)),
        None => Ok(None),
        _ => Err(Error::Invalid("learning_run")),
    }
}
fn running(conn: &Connection) -> Result<Vec<Run>, Error> {
    let mut stmt = conn.prepare("SELECT body FROM learning_runs WHERE outcome='\"running\"'")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    rows.map(|row| {
        match serde_json::from_str(&row?).map_err(|_| Error::Invalid("learning_run"))? {
            Record::Run(run) => Ok(*run),
            _ => Err(Error::Invalid("learning_run")),
        }
    })
    .collect()
}
fn budget(
    tx: &Transaction<'_>,
    origin: &Origin,
    limits: &LlmLearning,
    kind: AttemptKind,
    at: u64,
) -> Result<(), Error> {
    let (revision, mut attempts) = match read(tx, "learning_run_budget")? {
        Some(Record::Budget {
            revision, attempts, ..
        }) => (revision, attempts),
        None => (0, vec![]),
        _ => return Err(Error::Invalid("learning_budget")),
    };
    attempts.retain(|attempt| at.saturating_sub(attempt.at) < 3600);
    let source = hash_json(origin);
    let used = attempts
        .iter()
        .filter(|attempt| match kind {
            AttemptKind::Batch => attempt.kind == kind && attempt.source == source,
            AttemptKind::Model => attempt.kind == kind,
            AttemptKind::Search | AttemptKind::Page => {
                matches!(attempt.kind, AttemptKind::Search | AttemptKind::Page)
            }
        })
        .count();
    let limit = match kind {
        AttemptKind::Batch => limits.batches_per_scope_hour,
        AttemptKind::Model => limits.model_attempts_per_hour,
        AttemptKind::Search | AttemptKind::Page => limits.searches_per_hour,
    } as usize;
    if used >= limit || attempts.len() >= MAX_ATTEMPTS {
        return Err(Error::Capacity("learning_attempt_budget"));
    }
    attempts.push(Attempt { kind, source, at });
    write(
        tx,
        &Record::Budget {
            revision: revision + 1,
            attempts,
            at,
        },
    )
}

/// Reservations are committed before a network attempt. Recovered dispatched
/// runs are never resumed: their exact event identities remain consumed.
pub(super) fn begin(
    store: &Store,
    mut run: Run,
    limits: &LlmLearning,
    current: &dyn Fn() -> bool,
) -> Result<Run, Error> {
    knowledge::replication::edit_accounting_with(store, |tx| {
        if !current() || epoch_in(tx)? != run.epoch {
            return Err(Error::Revoked);
        }
        let at = crate::storage::now();
        for mut old in running(tx)? {
            if at.saturating_sub(old.started_at) >= RUN_SECONDS {
                old.outcome = Outcome::Failed;
                old.failure_reason = Some(FailureReason::Timeout);
                old.finished_at = Some(at);
                old.reserved_slots = 0;
                old.reserved_bytes = 0;
                old.reserved_source_bytes = 0;
                old.revision += 1;
                write(tx, &Record::Run(Box::new(old)))?;
            }
        }
        if let Some(old) = get_in(tx, &run.id)? {
            if old.model_attempts > 0 {
                return Ok(old);
            }
            if old.outcome == Outcome::Running {
                return Err(Error::Capacity("learning_run_inflight"));
            }
            // A proven pre-dispatch refusal can be admitted afresh. Its prior
            // zero-attempt summary grants no model spend and no replay rights.
            run.revision = old.revision + 1;
        }
        let active = running(tx)?;
        if active.len() >= 2 || active.iter().any(|old| old.origin == run.origin) {
            return Err(Error::Capacity("learning_active_runs"));
        }
        let inventory = learned::inventory_in(tx)?;
        let queue = inventory.queue.for_writer(store);
        queue.require_slot()?;
        let slots = 8
            .min(learned::MAX_ITEMS.saturating_sub(inventory.items))
            .min(queue.available())
            .min(
                learned::MAX_BYTES
                    .saturating_sub(inventory.bytes.saturating_add(run.reserved_source_bytes))
                    / OUTPUT_BYTES,
            );
        if slots == 0 {
            return Err(Error::Capacity("learning_output"));
        }
        budget(tx, &run.origin, limits, AttemptKind::Batch, at)?;
        run.reserved_slots = slots;
        run.reserved_bytes = slots * OUTPUT_BYTES + run.reserved_source_bytes;
        write(tx, &Record::Run(Box::new(run.clone())))?;
        tx.execute("DELETE FROM learning_runs WHERE outcome!='\"running\"' AND started_at<?2 AND id NOT IN (SELECT id FROM learning_runs ORDER BY started_at DESC,id DESC LIMIT ?1)",params![RUN_LIMIT,at.saturating_sub(600)])?;
        if !current() {
            return Err(Error::Revoked);
        }
        Ok(run)
    })
}
pub(super) fn attempt(
    store: &Store,
    id: &str,
    kind: AttemptKind,
    limits: &LlmLearning,
    current: &dyn Fn() -> bool,
) -> Result<(), Error> {
    knowledge::replication::edit_accounting_with(store, |tx| {
        if !current() {
            return Err(Error::Revoked);
        }
        let mut run = get_in(tx, id)?.ok_or(Error::NotFound)?;
        let at = crate::storage::now();
        if run.outcome != Outcome::Running
            || epoch_in(tx)? != run.epoch
            || at.saturating_sub(run.started_at) >= RUN_SECONDS
        {
            return Err(Error::Revoked);
        }
        match kind {
            AttemptKind::Model if run.model_attempts < 2 => run.model_attempts += 1,
            AttemptKind::Search if run.search_requests + run.page_requests < 2 => {
                run.search_requests += 1
            }
            AttemptKind::Page if run.search_requests + run.page_requests < 2 => {
                run.page_requests += 1
            }
            _ => return Err(Error::Capacity("learning_run_attempts")),
        }
        budget(tx, &run.origin, limits, kind, at)?;
        run.revision += 1;
        write(tx, &Record::Run(Box::new(run)))
    })
}
pub(super) fn finish(
    store: &Store,
    id: &str,
    proposals: &[learned::Proposal],
    mut diagnostics: Diagnostics,
    current: &dyn Fn() -> bool,
) -> Result<Run, Error> {
    knowledge::replication::edit_with_guarded(store, current, |tx| {
        let mut run = get_in(tx, id)?.ok_or(Error::NotFound)?;
        if run.outcome != Outcome::Running {
            return Ok(run);
        }
        if epoch_in(tx)? != run.epoch {
            return Err(Error::Revoked);
        }
        if proposals.len() > run.reserved_slots {
            return Err(Error::Capacity("learning_output"));
        }
        if !diagnostics.valid_extraction()
            || diagnostics.write_candidates() as usize != proposals.len()
            || !diagnostics.skipped.is_empty()
            || diagnostics.proposed != 0
        {
            return Err(Error::Invalid("learning_diagnostics"));
        }
        let reserved_bytes = run.reserved_bytes;
        let source_budget = run.reserved_source_bytes;
        run.reserved_slots = 0;
        run.reserved_bytes = 0;
        run.reserved_source_bytes = 0;
        run.revision += 1;
        let finished_at = crate::storage::now();
        run.finished_at = Some(finished_at);
        run.outcome = Outcome::Empty;
        let mut bytes = 0;
        let mut source_bytes = 0;
        let mut windows = std::collections::HashSet::new();
        for proposal in proposals {
            if let Some(window) = &proposal.source_window {
                if window.epoch != run.epoch
                    || window.domain != run.domain
                    || window.origin != run.origin
                    || window.generation != run.generation
                    || window.link_generation != run.link_generation
                    || window.audience != run.audience
                {
                    return Err(Error::Invalid("learning_source_binding"));
                }
            }
            if proposal
                .expires_at
                .is_some_and(|expiry| expiry <= finished_at)
            {
                *diagnostics.skipped.entry(StorageSkip::Expired).or_default() += 1;
                continue;
            }
            if !learned::proposal_current_for_publication(store, proposal) {
                return Err(Error::Revoked);
            }
            let reason = match learned::propose_in(store, tx, proposal, finished_at)? {
                learned::ProposalWrite::Created(item) => {
                    bytes += encode(&item)?.len() + 128;
                    if let Some(window) = &proposal.source_window {
                        if windows.insert(window.id()) {
                            source_bytes += learned::source_cost(window)?;
                        }
                    }
                    run.pending_ids.push(item.id);
                    continue;
                }
                learned::ProposalWrite::Existing => StorageSkip::Existing,
                learned::ProposalWrite::Denied => StorageSkip::Denied,
            };
            *diagnostics.skipped.entry(reason).or_default() += 1;
        }
        if source_bytes > source_budget || bytes + source_bytes > reserved_bytes {
            return Err(Error::Capacity("learning_output_bytes"));
        }
        if !run.pending_ids.is_empty() {
            run.outcome = Outcome::Proposed;
        }
        diagnostics.proposed = run.pending_ids.len() as u8;
        run.diagnostics = Some(diagnostics);
        write(tx, &Record::Run(Box::new(run.clone())))?;
        if !run.pending_ids.is_empty() {
            learned::inventory_in(tx)?.validate_output(store)?;
        }
        Ok(run)
    })
}
/// Failed/cancelled work releases output capacity without requiring sources to
/// remain authorized. It cannot write content or erase actual attempts.
pub(super) fn abandon(
    store: &Store,
    id: &str,
    outcome: Outcome,
    reason: Option<FailureReason>,
    current: &dyn Fn() -> bool,
) -> Result<(), Error> {
    knowledge::replication::edit_accounting_with(store, |tx| {
        if !current() {
            return Err(Error::Revoked);
        }
        let Some(mut run) = get_in(tx, id)? else {
            return Ok(());
        };
        if run.outcome != Outcome::Running {
            return Ok(());
        }
        run.outcome = outcome;
        run.failure_reason = reason;
        run.finished_at = Some(crate::storage::now());
        run.reserved_slots = 0;
        run.reserved_bytes = 0;
        run.reserved_source_bytes = 0;
        run.revision += 1;
        write(tx, &Record::Run(Box::new(run)))
    })
}
#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Query {
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}
#[derive(Serialize)]
pub(crate) struct Page {
    pub available: bool,
    pub queue: learned::ReviewQueue,
    pub latest_at: Option<u64>,
    pub items: Vec<Run>,
    pub next_cursor: Option<String>,
}
pub(crate) fn catalogue(store: &Store, query: &Query) -> Result<Page, Error> {
    let limit = query.limit.unwrap_or(25);
    if limit == 0
        || limit > 50
        || query
            .cursor
            .as_ref()
            .is_some_and(|cursor| cursor.len() > 96)
    {
        return Err(Error::Invalid("learning_runs_query"));
    }
    let connection = knowledge::read(store)?;
    let conn = connection.unchecked_transaction()?;
    let cursor = query.cursor.as_deref().unwrap_or("");
    let (before, id) = if cursor.is_empty() {
        (u64::MAX, String::new())
    } else {
        let (at, id) = cursor
            .split_once(':')
            .ok_or(Error::Invalid("learning_runs_cursor"))?;
        (
            at.parse::<u64>()
                .map_err(|_| Error::Invalid("learning_runs_cursor"))?,
            id.to_owned(),
        )
    };
    let mut stmt = conn.prepare(
        "SELECT body FROM (SELECT id,started_at,body FROM learning_runs
         ORDER BY started_at DESC,id DESC LIMIT ?5)
         WHERE (started_at<?1 OR (started_at=?1 AND id<?2)) AND started_at>=?3
         ORDER BY started_at DESC,id DESC LIMIT ?4",
    )?;
    let rows = stmt.query_map(
        params![
            before.min(i64::MAX as u64),
            id,
            crate::storage::now().saturating_sub(7 * 86400),
            limit + 1,
            RUN_LIMIT
        ],
        |row| row.get::<_, String>(0),
    )?;
    let mut items = rows
        .map(|row| {
            match serde_json::from_str(&row?).map_err(|_| Error::Invalid("learning_run"))? {
                Record::Run(run) => Ok(*run),
                _ => Err(Error::Invalid("learning_run")),
            }
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let more = items.len() > limit;
    items.truncate(limit);
    let next_cursor = more
        .then(|| {
            items
                .last()
                .map(|run| format!("{}:learning_run_{}", run.started_at, run.id))
        })
        .flatten();
    Ok(Page {
        available: true,
        queue: learned::review_queue_in(&conn)?.for_writer(store),
        latest_at: conn.query_row("SELECT MAX(started_at) FROM learning_runs", [], |row| {
            row.get(0)
        })?,
        items,
        next_cursor,
    })
}

pub(crate) fn restore_in(
    tx: &Transaction<'_>,
    meta: &knowledge::DocMeta,
    body: &str,
    digest: &str,
) -> Result<(), Error> {
    let record: Record = serde_json::from_str(body).map_err(|_| Error::Invalid("learning_run"))?;
    if self::meta(&record, body) != *meta
        || knowledge::replication::document_digest(&encode(meta)?, body) != digest
    {
        return Err(Error::Invalid("learning_run_metadata"));
    }
    if let Some(old) = read(tx, &key(&record))? {
        match (&old, &record) {
            (Record::State { epoch: before, .. }, Record::State { epoch: after, .. })
                if after < before =>
            {
                return Err(Error::Invalid("learning_epoch_downgrade"))
            }
            (Record::Run(before), Record::Run(after))
                if before.origin != after.origin
                    || before.domain != after.domain
                    || before.epoch != after.epoch
                    || before.event_keys != after.event_keys
                    || after.model_attempts < before.model_attempts
                    || after.search_requests < before.search_requests
                    || after.page_requests < before.page_requests =>
            {
                return Err(Error::Invalid("learning_run_identity_changed"))
            }
            (Record::Run(before), Record::Run(after))
                if (before.diagnostics.is_some()
                    || (before.outcome != Outcome::Running && before.model_attempts > 0))
                    && after.diagnostics != before.diagnostics =>
            {
                return Err(Error::Invalid("learning_diagnostics_changed"))
            }
            (Record::Run(before), Record::Run(after))
                if before.outcome != Outcome::Running
                    && (before.model_attempts > 0 || after.outcome != Outcome::Running)
                    && after.failure_reason != before.failure_reason =>
            {
                return Err(Error::Invalid("learning_failure_reason_changed"))
            }
            (
                Record::Budget {
                    attempts: before, ..
                },
                Record::Budget {
                    attempts: after,
                    at,
                    ..
                },
            ) => {
                let mut remaining = after.clone();
                for spent in before
                    .iter()
                    .filter(|spent| at.saturating_sub(spent.at) < 3600)
                {
                    let Some(index) = remaining.iter().position(|held| held == spent) else {
                        return Err(Error::Invalid("learning_spend_removed"));
                    };
                    remaining.swap_remove(index);
                }
            }
            _ => {}
        }
        let old_meta = self::meta(&old, &encode(&old)?);
        if meta.revision < old_meta.revision
            || meta.revision == old_meta.revision && encode(&old)? != body
        {
            return Err(Error::Invalid("learning_run_downgrade"));
        }
    }
    write(tx, &record)
}
pub(crate) fn retain_staged_in(tx: &Transaction<'_>) -> Result<(), Error> {
    let missing_active: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM learning_runs WHERE id NOT IN (SELECT id FROM knowledge_staging) AND (outcome='\"running\"' OR started_at>=?1))", [crate::storage::now().saturating_sub(600)], |row| row.get(0))?;
    if missing_active {
        return Err(Error::Invalid("learning_recent_run_missing"));
    }
    tx.execute(
        "DELETE FROM learning_runs WHERE id NOT IN(SELECT id FROM knowledge_staging)",
        [],
    )?;
    let missing:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM learning_accounting WHERE id NOT IN(SELECT id FROM knowledge_staging))",[],|row|row.get(0))?;
    if missing {
        return Err(Error::Invalid("learning_accounting_missing"));
    }
    Ok(())
}
pub(crate) fn validate_inventory_in(conn: &Connection) -> Result<(), Error> {
    let mut stmt = conn.prepare("SELECT meta_json,digest,body FROM learning_run_inventory")?;
    for row in stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })? {
        let (raw, digest, body) = row?;
        let record: Record =
            serde_json::from_str(&body).map_err(|_| Error::Invalid("learning_run"))?;
        validate(&record)?;
        if encode(&meta(&record, &body))? != raw
            || knowledge::replication::document_digest(&raw, &body) != digest
        {
            return Err(Error::Invalid("learning_run_metadata"));
        }
    }
    Ok(())
}
#[cfg(test)]
pub(crate) fn seed_budget_in(
    tx: &Transaction<'_>,
    attempts: Vec<Attempt>,
    at: u64,
) -> Result<(), Error> {
    if read(tx, "learning_run_budget")?.is_some() {
        return Err(Error::Invalid("learning_budget_already_seeded"));
    }
    if read(tx, "learning_run_state")?.is_none() {
        return Err(Error::LifecycleInactive);
    }
    write(
        tx,
        &Record::Budget {
            revision: 1,
            attempts,
            at,
        },
    )
}

#[cfg(test)]
pub(crate) fn reset_in(tx: &Transaction<'_>) -> Result<(), Error> {
    let at = crate::storage::now();
    let Some(Record::State {
        revision, epoch, ..
    }) = read(tx, "learning_run_state")?
    else {
        return Err(Error::LifecycleInactive);
    };
    for mut run in running(tx)? {
        run.outcome = Outcome::Revoked;
        run.finished_at = Some(at);
        run.reserved_slots = 0;
        run.reserved_bytes = 0;
        run.reserved_source_bytes = 0;
        run.revision += 1;
        write(tx, &Record::Run(Box::new(run)))?;
    }
    write(
        tx,
        &Record::State {
            revision: revision + 1,
            epoch: epoch + 1,
            at,
        },
    )
}

pub(super) fn consumed_keys(
    store: &Store,
    origin: &Origin,
) -> Result<std::collections::HashSet<String>, Error> {
    let conn = knowledge::read(store)?;
    let mut stmt = conn.prepare("SELECT body FROM learning_runs WHERE source=?1")?;
    let mut keys = std::collections::HashSet::new();
    for row in stmt.query_map([hash_json(origin)], |row| row.get::<_, String>(0))? {
        let record: Record =
            serde_json::from_str(&row?).map_err(|_| Error::Invalid("learning_run"))?;
        if let Record::Run(run) = record {
            if run.model_attempts > 0 {
                keys.extend(run.event_keys);
            }
        }
    }
    Ok(keys)
}

/// Review activity links to the exact resulting item, including replacements
/// that advance an existing identity rather than retaining the proposal ID.
pub(crate) fn accepted_in(
    tx: &Transaction<'_>,
    proposal_id: &str,
    item_id: &str,
) -> Result<(), Error> {
    let mut stmt = tx.prepare("SELECT body FROM learning_runs WHERE instr(body,?1)>0")?;
    let rows = stmt
        .query_map([proposal_id], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);
    for body in rows {
        let Record::Run(mut run) =
            serde_json::from_str(&body).map_err(|_| Error::Invalid("learning_run"))?
        else {
            continue;
        };
        if run.pending_ids.iter().any(|id| id == proposal_id)
            && !run.accepted_ids.iter().any(|id| id == item_id)
        {
            run.accepted_ids.push(item_id.into());
            run.revision += 1;
            write(tx, &Record::Run(run))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn database() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        initialize(&conn).unwrap();
        conn.execute_batch(
            "CREATE TABLE knowledge_staging(id TEXT PRIMARY KEY,body TEXT NOT NULL)",
        )
        .unwrap();
        conn
    }
    fn state(revision: u64, epoch: u64, at: u64) -> Record {
        Record::State {
            revision,
            epoch,
            at,
        }
    }
    fn stage(tx: &Transaction<'_>, incoming: &Record) -> (knowledge::DocMeta, String, String) {
        let body = encode(incoming).unwrap();
        let meta = meta(incoming, &body);
        let digest = knowledge::replication::document_digest(&encode(&meta).unwrap(), &body);
        tx.execute(
            "INSERT INTO knowledge_staging(id,body) VALUES(?1,?2)",
            params![meta.id, body],
        )
        .unwrap();
        (meta, body, digest)
    }
    #[test]
    fn pristine_replica_explicitly_adopts_writer_initializer_timestamp() {
        let mut conn = database();
        let tx = conn.transaction().unwrap();
        write(&tx, &state(1, 1, 10)).unwrap();
        let before = baseline_in(&tx, true).unwrap();
        let (meta, body, digest) = stage(&tx, &state(1, 1, 20));
        // Ordinary restore never treats conflicting equal revisions as fresh.
        assert!(restore_in(&tx, &meta, &body, &digest).is_err());
        adopt_pristine_in(&tx, &before).unwrap();
        restore_in(&tx, &meta, &body, &digest).unwrap();
        retain_staged_in(&tx).unwrap();
        validate_transition_in(&tx, &before).unwrap();
        assert_eq!(
            encode(&read(&tx, "learning_run_state").unwrap()).unwrap(),
            encode(&Some(state(1, 1, 20))).unwrap()
        );
    }
    #[test]
    fn used_replica_never_gets_pristine_adoption_or_epoch_rollback() {
        for usage in ["budget", "reset", "external_used"] {
            let mut conn = database();
            let tx = conn.transaction().unwrap();
            write(&tx, &state(1, 1, 10)).unwrap();
            match usage {
                "budget" => write(
                    &tx,
                    &Record::Budget {
                        revision: 1,
                        attempts: vec![Attempt {
                            kind: AttemptKind::Model,
                            source: "a".repeat(64),
                            at: 10,
                        }],
                        at: 10,
                    },
                )
                .unwrap(),
                "reset" => reset_in(&tx).unwrap(),
                _ => {}
            }
            let before = baseline_in(&tx, usage != "external_used").unwrap();
            assert!(!before.pristine, "{usage}");
            let (meta, body, digest) = stage(&tx, &state(1, 1, 20));
            adopt_pristine_in(&tx, &before).unwrap();
            assert!(restore_in(&tx, &meta, &body, &digest).is_err(), "{usage}");
            assert!(
                read(&tx, "learning_run_state").unwrap().is_some(),
                "{usage}"
            );
        }
    }
    #[test]
    fn bootstrap_cannot_erase_initializer_when_writer_state_is_missing() {
        let mut conn = database();
        let tx = conn.transaction().unwrap();
        write(&tx, &state(1, 1, 10)).unwrap();
        let before = baseline_in(&tx, true).unwrap();
        assert!(adopt_pristine_in(&tx, &before).is_err());
        assert!(read(&tx, "learning_run_state").unwrap().is_some());
    }
    #[test]
    fn replica_refuses_spend_removal_and_changed_consumed_event_identity() {
        let mut conn = database();
        let tx = conn.transaction().unwrap();
        let at = crate::storage::now();
        let spent = Record::Budget {
            revision: 1,
            attempts: vec![Attempt {
                kind: AttemptKind::Model,
                source: "a".repeat(64),
                at,
            }],
            at,
        };
        write(&tx, &spent).unwrap();
        let removed = Record::Budget {
            revision: 2,
            attempts: vec![],
            at,
        };
        let (meta, body, digest) = stage(&tx, &removed);
        assert!(restore_in(&tx, &meta, &body, &digest).is_err());

        let domain = Domain::BiliRoom { room_id: 1 };
        let run = Run {
            id: format!("lr_{}", "b".repeat(64)),
            origin: Origin::BiliRoom {
                room_id: 1,
                binding: hash_json(&("bilistream-bili-origin-v1", 1u64)),
            },
            domain: domain.clone(),
            audience: Audience::Community { domain },
            started_at: at,
            finished_at: Some(at),
            outcome: Outcome::Failed,
            failure_reason: None,
            pending_ids: vec![],
            accepted_ids: vec![],
            received: 1,
            admitted: 1,
            dropped: 0,
            model_attempts: 1,
            search_requests: 0,
            page_requests: 0,
            diagnostics: None,
            revision: 2,
            epoch: 1,
            generation: 0,
            link_generation: 0,
            event_keys: vec!["c".repeat(64)],
            permission_digest: "d".repeat(64),
            reserved_slots: 0,
            reserved_bytes: 0,
            reserved_source_bytes: 0,
        };
        write(&tx, &Record::Run(Box::new(run.clone()))).unwrap();
        let mut changed = run;
        changed.revision += 1;
        changed.event_keys = vec!["e".repeat(64)];
        let (meta, body, digest) = stage(&tx, &Record::Run(Box::new(changed)));
        assert!(restore_in(&tx, &meta, &body, &digest).is_err());
    }
}
