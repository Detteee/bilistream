use std::collections::BTreeSet;

use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::*;
use crate::notify::config::LlmLearning;
use crate::storage::Store;

#[path = "storage/debug.rs"]
pub(crate) mod debug;
#[path = "fields.rs"]
mod fields;
pub(crate) use fields::{revert_fields_guarded, RevertField};
#[path = "catalogue.rs"]
pub(crate) mod catalogue;
#[path = "history.rs"]
pub(crate) mod history;
#[path = "lifecycle.rs"]
pub(crate) mod lifecycle;
#[cfg(test)]
#[path = "lifecycle_tests.rs"]
mod lifecycle_tests;
#[cfg(test)]
#[path = "retention_tests.rs"]
mod retention_tests;
#[path = "retirement.rs"]
pub(crate) mod retirement;
#[path = "readmission.rs"]
mod readmission;

const SCHEMA: u8 = 3;
const BRIDGE_SCHEMA: u8 = 2;
const MAX_DENIALS: usize = MAX_CHANGES;
const MAX_FENCES: usize = 4096;
const MAX_BUDGET_EVENTS: usize = 2400;
const MAX_FINISHED_BATCHES: usize = 64;
const MAX_STORED_BATCHES: usize = MAX_FINISHED_BATCHES + MAX_BATCHES * 2;
const MAX_STORED_BATCH_BYTES: usize = MAX_STORED_BATCHES * (MAX_BATCH_BYTES + 4096);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "record",
    content = "data",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Record {
    Entry(Entry),
    Evidence(Evidence),
    Change(Box<Change>),
    Batch(Batch),
    Fence {
        domain: Domain,
        generation: u64,
        at: u64,
    },
    Denial {
        id: String,
        until: u64,
    },
    Budget(Vec<Attempt>),
    Deletion(Deletion),
    ClearHead(ClearHead),
    Lifecycle(LifecycleState),
    Retired(RetiredEntry),
    Operation(OperationReceipt),
    DocumentPublication(Box<super::super::knowledge::lineage::DocumentPublication>),
    Plugin(Box<crate::notify::assistant_plugins::PluginRecord>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    schema: u8,
    value: Record,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AttemptKind {
    Batch,
    Model,
    Search,
    Page,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Attempt {
    kind: AttemptKind,
    source: String,
    at: u64,
}

impl Record {
    fn key(&self) -> String {
        match self {
            Self::Entry(entry) => entry.id.clone(),
            Self::Evidence(evidence) => evidence.id.clone(),
            Self::Change(change) => change.id.clone(),
            Self::Batch(batch) => batch.draft.id.clone(),
            Self::Fence { domain, .. } => format!("lf_{}", hash_json(domain)),
            Self::Denial { id, .. } => format!("ld_{}", hash_json(id)),
            Self::Budget(_) => "budget".into(),
            Self::Deletion(deletion) => deletion.id.clone(),
            Self::ClearHead(head) => format!("lh_{}", hash_json(&head.domain)),
            Self::Lifecycle(_) => "lifecycle".into(),
            Self::Retired(retired) => format!("lr_{}", hash_json(&retired.entry_id)),
            Self::Operation(receipt) => {
                format!("lo_{}", hash_json(&(receipt.epoch, &receipt.operation_id)))
            }
            Self::DocumentPublication(publication) => {
                format!("lp_{}", hash_json(&publication.document_id))
            }
            Self::Plugin(record) => record.key(),
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Entry(_) => "entry",
            Self::Evidence(_) => "evidence",
            Self::Change(_) => "change",
            Self::Batch(_) => "batch",
            Self::Fence { .. } => "fence",
            Self::Denial { .. } => "denial",
            Self::Budget(_) => "budget",
            Self::Deletion(_) => "deletion",
            Self::ClearHead(_) => "clear_head",
            Self::Lifecycle(_) => "lifecycle",
            Self::Retired(_) => "retired",
            Self::Operation(_) => "operation",
            Self::DocumentPublication(_) => "document_publication",
            Self::Plugin(record) => record.kind(),
        }
    }

    fn revision(&self) -> u64 {
        match self {
            Self::Entry(entry) => entry.revision,
            Self::Change(change) => change.after.revision,
            Self::Batch(batch) => batch.revision,
            Self::Fence { generation, .. } => *generation,
            Self::ClearHead(head) => head.memory_generation,
            Self::Lifecycle(state) => state.revision,
            Self::Retired(retired) => retired.retired_revision,
            Self::DocumentPublication(publication) => publication.metadata_revision,
            Self::Plugin(record) => record.revision(),
            _ => 1,
        }
    }

    fn at(&self) -> u64 {
        match self {
            Self::Entry(entry) => entry.updated_at,
            Self::Evidence(evidence) => evidence.observed_at,
            Self::Change(change) => change.at,
            Self::Batch(batch) => batch.finished_at.unwrap_or(batch.draft.captured_at),
            Self::Fence { at, .. } => *at,
            Self::Denial { until, .. } => *until,
            Self::Budget(attempts) => attempts.last().map_or(0, |attempt| attempt.at),
            Self::Deletion(deletion) => deletion.at,
            Self::ClearHead(head) => head.memory_generation,
            Self::Lifecycle(state) => state.revision,
            Self::Retired(retired) => retired.retired_at,
            Self::Operation(receipt) => receipt.at,
            Self::DocumentPublication(publication) => publication.metadata_revision,
            Self::Plugin(record) => record.at(),
        }
    }

    fn target(&self) -> &str {
        match self {
            Self::Entry(entry) => &entry.id,
            Self::Change(change) => &change.target_id,
            Self::Retired(retired) => &retired.entry_id,
            Self::DocumentPublication(publication) => &publication.document_id,
            _ => "",
        }
    }
}

pub(crate) fn initialize(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS learning_records (
           id TEXT PRIMARY KEY, kind TEXT NOT NULL, target TEXT NOT NULL, topic TEXT NOT NULL,
           audience TEXT NOT NULL, status TEXT NOT NULL, updated_at INTEGER NOT NULL,
           bytes INTEGER NOT NULL, meta_json TEXT NOT NULL, digest TEXT NOT NULL, body TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS learning_kind ON learning_records(kind, updated_at, id);
         CREATE INDEX IF NOT EXISTS learning_target ON learning_records(kind, target, updated_at);
         CREATE INDEX IF NOT EXISTS learning_topic ON learning_records(kind, topic);
         CREATE INDEX IF NOT EXISTS learning_typed_entry ON learning_records(
           json_extract(body,'$.value.data.value.kind'),id,digest) WHERE kind='entry';
         CREATE VIRTUAL TABLE IF NOT EXISTS learning_fts USING fts5(
           text, entry_id UNINDEXED, tokenize = 'trigram'
         );",
    )?;
    debug::initialize(conn)
}

fn json(value: &impl Serialize) -> Result<String, Error> {
    serde_json::to_string(value).map_err(|_| Error::Invalid("serialization"))
}

fn decode(body: &str) -> Result<Record, Error> {
    let envelope: Envelope = serde_json::from_str(body).map_err(|_| Error::Invalid("record"))?;
    if !matches!(envelope.schema, BRIDGE_SCHEMA | SCHEMA) {
        return Err(Error::Invalid("schema"));
    }
    let modern = matches!(
        envelope.value,
        Record::Lifecycle(_)
            | Record::Retired(_)
            | Record::Operation(_)
            | Record::DocumentPublication(_)
            | Record::Plugin(_)
    ) || matches!(&envelope.value, Record::Entry(entry) if entry.value.kind == Kind::CharacterProfile)
        || matches!(&envelope.value, Record::Change(change) if change.after.value.kind == Kind::CharacterProfile);
    let bridge_has_new_fields = if envelope.schema == BRIDGE_SCHEMA
        && matches!(envelope.value, Record::Change(_) | Record::Batch(_))
    {
        let raw: serde_json::Value =
            serde_json::from_str(body).map_err(|_| Error::Invalid("record"))?;
        raw.pointer("/value/data/sequence").is_some()
            || raw
                .pointer("/value/data/draft/guard/retirement_epoch")
                .is_some()
    } else {
        false
    };
    if envelope.schema == BRIDGE_SCHEMA
        && (modern
            || bridge_has_new_fields
            || matches!(&envelope.value, Record::Change(change) if change.sequence != 0)
            || matches!(&envelope.value, Record::Batch(batch) if batch.draft.guard.retirement_epoch != 0))
        || envelope.schema == SCHEMA
            && (matches!(&envelope.value, Record::Change(change) if change.sequence == 0)
                || matches!(&envelope.value, Record::Batch(batch) if batch.draft.guard.retirement_epoch == 0))
    {
        return Err(Error::Invalid("record_schema"));
    }
    Ok(envelope.value)
}

fn load(conn: &Connection, key: &str) -> Result<Option<Record>, Error> {
    let body: Option<String> = conn
        .query_row(
            "SELECT body FROM learning_records WHERE id=?1",
            [format!("learning_{key}")],
            |row| row.get(0),
        )
        .optional()?;
    body.as_deref().map(decode).transpose()
}

fn records(conn: &Connection, kind: &str, limit: usize) -> Result<Vec<Record>, Error> {
    let mut statement = conn.prepare(
        "SELECT body FROM learning_records WHERE kind=?1 ORDER BY updated_at DESC,id DESC LIMIT ?2",
    )?;
    let bodies = statement.query_map(params![kind, limit as i64], |row| row.get::<_, String>(0))?;
    bodies.map(|body| decode(&body?)).collect()
}

fn write(tx: &Transaction<'_>, record: Record) -> Result<(), Error> {
    let id = format!("learning_{}", record.key());
    let at = record.at();
    let revision = record.revision();
    let body = json(&Envelope {
        schema: if matches!(&record, Record::Lifecycle(_)) || lifecycle_state_in(tx)?.is_some() {
            SCHEMA
        } else {
            BRIDGE_SCHEMA
        },
        value: record.clone(),
    })?;
    if body.len() > knowledge::MAX_DOC_BYTES {
        return Err(Error::Capacity("record_bytes"));
    }
    let meta = knowledge::DocMeta {
        id,
        title: String::new(),
        filename: String::new(),
        created_at: at,
        bytes: body.len() as u64,
        chunk_count: 0,
        scope: knowledge::Scope::local_ids(Vec::new()),
        source_pack: String::new(),
        source_path: String::new(),
        pack_version: String::new(),
        kind: knowledge::DocKind::Learning,
        publication: None,
        revision,
        updated_at: at,
    };
    let metadata = json(&meta)?;
    let digest = knowledge::replication::document_digest(&metadata, &body);
    store_record(tx, &meta, &body, &digest, &record)
}

fn store_record(
    tx: &Transaction<'_>,
    meta: &knowledge::DocMeta,
    body: &str,
    digest: &str,
    record: &Record,
) -> Result<(), Error> {
    let (topic, audience, status) = match record {
        Record::Entry(entry) => (
            entry.value.topic.clone(),
            json(&entry.value.audience)?,
            json(&entry.value.status)?,
        ),
        _ => (String::new(), String::new(), String::new()),
    };
    tx.execute(
        "INSERT INTO learning_records(id,kind,target,topic,audience,status,updated_at,bytes,meta_json,digest,body)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
         ON CONFLICT(id) DO UPDATE SET kind=excluded.kind,target=excluded.target,topic=excluded.topic,
         audience=excluded.audience,status=excluded.status,updated_at=excluded.updated_at,
         bytes=excluded.bytes,meta_json=excluded.meta_json,digest=excluded.digest,body=excluded.body",
        params![meta.id, record.kind(), record.target(), topic, audience, status,
            record.at(), body.len() as i64, json(meta)?, digest, body],
    )?;
    if let Record::Entry(entry) = record {
        tx.execute("DELETE FROM learning_fts WHERE entry_id=?1", [&entry.id])?;
        if entry.value.status.usable() {
            let text = if entry.value.kind == Kind::CharacterProfile {
                super::super::characters::profiles::search_text(&entry.value)?
            } else {
                format!("{} {} {} {}", entry.value.topic, entry.value.predicate,
                    entry.value.text, entry.value.context)
            };
            tx.execute(
                "INSERT INTO learning_fts(text,entry_id) VALUES (?1,?2)",
                params![
                    text,
                    entry.id,
                ],
            )?;
        }
    }
    Ok(())
}

fn remove(tx: &Transaction<'_>, key: &str) -> Result<(), Error> {
    tx.execute("DELETE FROM learning_fts WHERE entry_id=?1", [key])?;
    tx.execute(
        "DELETE FROM learning_records WHERE id=?1",
        [format!("learning_{key}")],
    )?;
    Ok(())
}

pub(crate) fn plugin_record_in(conn: &Connection, key: &str) -> Result<Option<crate::notify::assistant_plugins::PluginRecord>, Error> {
    match load(conn, key)? {
        Some(Record::Plugin(record)) => Ok(Some(*record)),
        None => Ok(None),
        _ => Err(Error::Invalid("plugin_record")),
    }
}

pub(crate) fn plugin_records_in(conn: &Connection, kind: &str, limit: usize) -> Result<Vec<crate::notify::assistant_plugins::PluginRecord>, Error> {
    records(conn, kind, limit)?.into_iter().map(|record| match record {
        Record::Plugin(record) => Ok(*record),
        _ => Err(Error::Invalid("plugin_record")),
    }).collect()
}

pub(crate) fn plugin_sources_in(conn: &Connection, plugin_id: &str) -> Result<Vec<crate::notify::assistant_plugins::PluginSource>, Error> {
    use crate::notify::assistant_plugins::{PluginRecord, MAX_CHARACTERS};
    let mut statement = conn.prepare(
        "SELECT body FROM learning_records WHERE kind='plugin_source' AND json_extract(body,'$.value.data.value.plugin_id')=?1 ORDER BY updated_at DESC,id DESC LIMIT ?2",
    )?;
    let bodies = statement.query_map(params![plugin_id, MAX_CHARACTERS + 2], |row| row.get::<_, String>(0))?;
    let sources = bodies.map(|body| match decode(&body?)? {
        Record::Plugin(record) => match *record {
            PluginRecord::Source(source) => Ok(source),
            _ => Err(Error::Invalid("plugin_source")),
        },
        _ => Err(Error::Invalid("plugin_source")),
    }).collect::<Result<Vec<_>, _>>()?;
    if sources.len() > MAX_CHARACTERS + 1 { return Err(Error::Capacity("plugin_source")); }
    Ok(sources)
}

pub(crate) fn save_plugin_in(tx: &Transaction<'_>, record: crate::notify::assistant_plugins::PluginRecord) -> Result<(), Error> {
    crate::notify::assistant_plugins::validate_record(&record)?;
    write(tx, Record::Plugin(Box::new(record)))?;
    enforce_caps(tx)
}

pub(crate) fn remove_plugin_sources_in(tx: &Transaction<'_>, plugin_id: &str) -> Result<(), Error> {
    tx.execute(
        "DELETE FROM learning_records WHERE kind='plugin_source' AND json_extract(body,'$.value.data.value.plugin_id')=?1",
        [plugin_id],
    )?;
    Ok(())
}

fn read_entry(conn: &Connection, id: &str) -> Result<Option<Entry>, Error> {
    match load(conn, id)? {
        Some(Record::Entry(entry)) => Ok(Some(entry)),
        None => Ok(None),
        _ => Err(Error::Invalid("target_type")),
    }
}

fn read_supported_entry(conn: &Connection, id: &str) -> Result<Option<Entry>, Error> {
    Ok(read_entry(conn, id)?.filter(|entry| entry.value.kind != Kind::CharacterProfile))
}

pub(crate) fn domain_entries(store: &Store, domain: &Domain) -> Result<Vec<Entry>, Error> {
    Ok(memory_entries(store)?
        .into_iter()
        .filter(|entry| entry.value.audience.domain() == Some(domain))
        .collect())
}

pub(crate) fn memory_entries(store: &Store) -> Result<Vec<Entry>, Error> {
    Ok(records(&knowledge::open(store)?, "entry", MAX_ENTRIES)?
        .into_iter()
        .filter_map(|record| match record {
            Record::Entry(entry)
                if matches!(entry.value.kind, Kind::Episode | Kind::MemberNote) =>
            {
                Some(entry)
            }
            _ => None,
        })
        .collect())
}

fn read_clear_head(conn: &Connection, domain: &Domain) -> Result<Option<ClearHead>, Error> {
    match load(conn, &format!("lh_{}", hash_json(domain)))? {
        Some(Record::ClearHead(head)) => Ok(Some(head)),
        None => Ok(None),
        _ => Err(Error::Invalid("clear_head")),
    }
}

pub(crate) fn clear_head(store: &Store, domain: &Domain) -> Result<Option<ClearHead>, Error> {
    read_clear_head(&knowledge::open(store)?, domain)
}

fn read_batch(conn: &Connection, id: &str) -> Result<Batch, Error> {
    match load(conn, id)? {
        Some(Record::Batch(batch)) => Ok(batch),
        _ => Err(Error::NotFound),
    }
}

pub(crate) fn entry(store: &Store, id: &str) -> Result<Entry, Error> {
    read_entry(&knowledge::open(store)?, id)?.ok_or(Error::NotFound)
}

pub(crate) fn batch(store: &Store, id: &str) -> Result<Batch, Error> {
    read_batch(&knowledge::open(store)?, id)
}

pub(crate) fn batches(store: &Store, limit: usize) -> Result<Vec<Batch>, Error> {
    Ok(records(&knowledge::open(store)?, "batch", limit.min(20))?
        .into_iter()
        .filter_map(|record| match record {
            Record::Batch(batch) => Some(batch),
            _ => None,
        })
        .collect())
}

pub(crate) fn retained_batches(store: &Store) -> Result<Vec<Batch>, Error> {
    Ok(
        records(&knowledge::open(store)?, "batch", MAX_STORED_BATCHES)?
            .into_iter()
            .filter_map(|record| match record {
                Record::Batch(batch) => Some(batch),
                _ => None,
            })
            .collect(),
    )
}

pub(crate) fn close_workflow(
    store: &Store,
    id: &str,
    current: &Guard,
    valid: &dyn Fn() -> bool,
) -> Result<Batch, Error> {
    knowledge::replication::edit_accounting_with(store, |tx| {
        if !valid() {
            return Err(Error::Revoked);
        }
        let mut batch = read_batch(tx, id)?;
        if batch.draft.guard.source != current.source {
            return Err(Error::Revoked);
        }
        if batch.usage_complete && batch.complete() {
            return Ok(batch);
        }
        let reason = if batch
            .draft
            .guard
            .permission_generation
            .starts_with("comparison1:")
        {
            "comparison_context_changed"
        } else {
            "legacy_comparison_missing"
        };
        for result in &mut batch.results {
            if matches!(result, StepResult::Pending) {
                *result = StepResult::Rejected {
                    reason: reason.into(),
                };
            }
        }
        batch.finished_at.get_or_insert_with(now);
        batch.usage_complete = true;
        batch.revision += 1;
        write(tx, Record::Batch(batch.clone()))?;
        Ok(batch)
    })
}

pub(crate) fn export_public(store: &Store) -> Result<String, Error> {
    let at = now();
    let mut text = String::new();
    let conn = knowledge::open(store)?;
    let pending = super::super::memory::cleanup::pending(store)
        .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?;
    let mut heads = ReadHeads::new(store, &conn);
    for record in records(&conn, "entry", MAX_ENTRIES)? {
        let Record::Entry(entry) = record else {
            continue;
        };
        if entry.value.audience == Audience::Global
            && entry.value.status.usable()
            && matches!(entry.value.kind, Kind::Knowledge | Kind::Glossary)
            && entry.value.expires_at.is_none_or(|expires| expires > at)
            && entry.value.valid_from.is_none_or(|start| start <= at)
            && entry_sources_current(&conn, &entry, &pending, at, &mut heads)
        {
            text.push_str(&format!(
                "## {}\n\n{}\n",
                entry.value.topic, entry.value.text
            ));
            if !entry.value.context.is_empty() {
                text.push_str(&format!("\n{}\n", entry.value.context));
            }
            text.push('\n');
        }
    }
    if !heads.unchanged() {
        return Err(Error::Revoked);
    }
    Ok(text)
}

#[cfg(test)]
pub(crate) fn list(store: &Store, limit: usize) -> Result<Vec<Entry>, Error> {
    Ok(records(&knowledge::open(store)?, "entry", limit.min(200))?
        .into_iter()
        .filter_map(|record| match record {
            Record::Entry(entry) => Some(entry),
            _ => None,
        })
        .collect())
}

pub(crate) fn kind_entries(
    store: &Store,
    kind: Kind,
    audience: Option<&Audience>,
    limit: usize,
) -> Result<Vec<Entry>, Error> {
    let conn = knowledge::open(store)?;
    let pending = super::super::memory::cleanup::pending(store)
        .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?;
    let mut heads = ReadHeads::new(store, &conn);
    let allowed = audience.map(|audience| vec![Audience::Global, audience.clone()]);
    let mut statement = conn.prepare(
        "SELECT body FROM learning_records WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind')=?1
         AND (?2 IS NULL OR audience IN (SELECT value FROM json_each(?2))) ORDER BY updated_at DESC,id DESC LIMIT ?3",
    )?;
    let kind = serde_json::to_value(kind).map_err(|_| Error::Invalid("kind"))?;
    let allowed = allowed
        .map(|audiences| audiences.iter().map(json).collect::<Result<Vec<_>, _>>())
        .transpose()?
        .map(|values| json(&values))
        .transpose()?;
    let rows = statement.query_map(
        params![
            kind.as_str().ok_or(Error::Invalid("kind"))?,
            allowed,
            limit.min(MAX_ENTRIES) as i64
        ],
        |row| row.get::<_, String>(0),
    )?;
    let mut entries = Vec::new();
    for row in rows {
        let Record::Entry(entry) = decode(&row?)? else {
            return Err(Error::Invalid("entry"));
        };
        if !entry.value.status.usable()
            || entry_sources_current(&conn, &entry, &pending, now(), &mut heads)
        {
            entries.push(entry);
        }
    }
    if !heads.unchanged() {
        return Err(Error::Revoked);
    }
    Ok(entries)
}

pub(crate) fn changes(store: &Store, limit: usize) -> Result<Vec<Change>, Error> {
    Ok(records(&knowledge::open(store)?, "change", limit.min(100))?
        .into_iter()
        .filter_map(|record| match record {
            Record::Change(change) => Some(*change),
            _ => None,
        })
        .collect())
}

pub(crate) fn pending(store: &Store) -> Result<Vec<Batch>, Error> {
    Ok(
        records(&knowledge::open(store)?, "batch", MAX_CHANGES + MAX_BATCHES)?
            .into_iter()
            .filter_map(|record| match record {
                Record::Batch(batch) if batch.unfinished() => Some(batch),
                _ => None,
            })
            .collect(),
    )
}

fn review_parent<'a>(draft: &BatchDraft, batches: &'a [Batch]) -> Result<Option<&'a Batch>, Error> {
    for parent in batches {
        let id = public_review_batch_id(&parent.draft.id);
        if draft.id != id {
            continue;
        }
        if parent.draft.guard != draft.guard
            || parent.draft.cursor != draft.cursor
            || parent.draft.captured_at != draft.captured_at
            || parent.usage.model_attempts == 0
        {
            return Err(Error::Invalid("review_parent"));
        }
        return Ok(Some(parent));
    }
    Ok(None)
}

fn workflow_count(batches: &[Batch]) -> Result<usize, Error> {
    let mut roots = BTreeSet::new();
    for batch in batches.iter().filter(|batch| batch.unfinished()) {
        roots.insert(
            review_parent(&batch.draft, batches)?
                .map_or_else(|| batch.draft.id.clone(), |parent| parent.draft.id.clone()),
        );
    }
    Ok(roots.len())
}

fn workflow_parents(batches: &[Batch]) -> Result<BTreeSet<&str>, Error> {
    let mut needed = BTreeSet::new();
    for batch in batches.iter().filter(|batch| batch.unfinished()) {
        if let Some(parent) = review_parent(&batch.draft, batches)? {
            needed.insert(parent.draft.id.as_str());
        }
    }
    Ok(needed)
}

fn completed_overflow<'a>(
    batches: &'a [Batch],
    keep: Option<&str>,
) -> Result<Vec<&'a Batch>, Error> {
    let parents = workflow_parents(batches)?;
    Ok(batches
        .iter()
        .filter(|batch| {
            !batch.unfinished()
                && !parents.contains(batch.draft.id.as_str())
                && Some(batch.draft.id.as_str()) != keep
        })
        .skip(MAX_FINISHED_BATCHES - usize::from(keep.is_some()))
        .collect())
}

fn read_generation(conn: &Connection, domain: &Domain) -> Result<u64, Error> {
    match load(conn, &format!("lf_{}", hash_json(domain)))? {
        Some(Record::Fence { generation, .. }) => Ok(generation),
        None => Ok(0),
        _ => Err(Error::Invalid("generation")),
    }
}

pub(crate) fn generation(store: &Store, domain: &Domain) -> Result<u64, Error> {
    read_generation(&knowledge::open(store)?, domain)
}

fn check_source_guard(conn: &Connection, guard: &Guard) -> Result<(), Error> {
    if !valid_domain(&guard.domain)
        || !valid_origin(&guard.source)
        || guard.permission_generation.is_empty()
        || guard.permission_generation.len() > 256
        || read_generation(conn, &guard.domain)? != guard.deletion_generation
    {
        return Err(Error::Revoked);
    }
    Ok(())
}

fn check_guard(conn: &Connection, guard: &Guard) -> Result<(), Error> {
    check_source_guard(conn, guard)?;
    if lifecycle_state_in(conn)?.map_or(0, |state| state.retirement_epoch) != guard.retirement_epoch
    {
        return Err(Error::Revoked);
    }
    if let Some(comparison) = guard.permission_generation.strip_prefix("comparison1:") {
        let (policy, documents) = comparison.split_once(':').ok_or(Error::Revoked)?;
        if [policy, documents]
            .iter()
            .any(|value| value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()))
            || knowledge::replication::documents_stamp_in(conn)
                .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?
                != documents
        {
            return Err(Error::Revoked);
        }
    } else if guard.permission_generation.starts_with("comparison") {
        return Err(Error::Revoked);
    }
    Ok(())
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

fn denied(conn: &Connection, id: &str, at: u64) -> Result<bool, Error> {
    Ok(
        matches!(load(conn, &format!("ld_{}", hash_json(id)))?, Some(Record::Denial { until, .. }) if until >= at),
    )
}

fn check_source(conn: &Connection, evidence: &Evidence, at: u64) -> Result<(), Error> {
    check_source_inner(conn, evidence, at, &mut BTreeSet::new())
}

fn check_source_inner(
    conn: &Connection,
    evidence: &Evidence,
    at: u64,
    visited: &mut BTreeSet<String>,
) -> Result<(), Error> {
    if visited.len() >= 64 || !visited.insert(evidence.source_id()) {
        return Err(Error::Invalid("evidence_cycle"));
    }
    if denied(conn, &evidence.source_id(), at)? {
        return Err(Error::Revoked);
    }
    for record in records(conn, "deletion", MAX_FENCES)? {
        if let Record::Deletion(deletion) = record {
            if deleted_evidence(&deletion, evidence) {
                return Err(Error::Revoked);
            }
        }
    }
    if matches!(evidence.source, Source::Message { .. }) {
        if let Some(domain) = evidence.audience.domain() {
            if matches!(load(conn, &format!("lf_{}", hash_json(domain)))?,
                Some(Record::Fence { at: cleared_at, .. }) if evidence.observed_at <= cleared_at)
            {
                return Err(Error::Revoked);
            }
        }
    }
    if let Source::Knowledge { entry_id, revision } = &evidence.source {
        let Some(entry) = read_supported_entry(conn, entry_id)? else {
            return Err(Error::Revoked);
        };
        if entry.revision != *revision
            || !entry.value.status.usable()
            || !lifecycle::retired_allows(conn, &entry)?
            || !entry.value.audience.permits(&evidence.audience)
            || entry.value.valid_from.is_some_and(|start| start > at)
            || entry.value.expires_at.is_some_and(|end| end <= at)
        {
            return Err(Error::Revoked);
        }
        for id in &entry.value.evidence_ids {
            let Some(Record::Evidence(dependency)) = load(conn, id)? else {
                return Err(Error::Revoked);
            };
            check_source_inner(conn, &dependency, at, visited)?;
        }
    }
    if let Source::Projection {
        sources,
        subject,
        category,
        ..
    } = &evidence.source
    {
        if sources.is_empty()
            || sources.len() > 8
            || subject.is_empty()
            || !matches!(
                category.as_str(),
                "public_person" | "character" | "game" | "term" | "runtime" | "style"
            )
        {
            return Err(Error::Revoked);
        }
        let mut domain = None;
        for source in sources {
            let Some(Record::Evidence(dependency)) = load(conn, source)? else {
                return Err(Error::Revoked);
            };
            check_source_inner(conn, &dependency, at, visited)?;
            if matches!(
                dependency.audience,
                Audience::Member { .. } | Audience::Conversation { .. }
            ) {
                return Err(Error::Revoked);
            }
            if let Some(source_domain) = dependency.audience.domain() {
                if domain
                    .as_ref()
                    .is_some_and(|domain| domain != source_domain)
                {
                    return Err(Error::Revoked);
                }
                domain = Some(source_domain.clone());
            }
            if let Source::Knowledge { entry_id, revision } = &dependency.source {
                let Some(entry) = read_entry(conn, entry_id)? else {
                    return Err(Error::Revoked);
                };
                if entry.revision != *revision
                    || !entry.value.status.usable()
                    || entry.value.audience != Audience::Global
                {
                    return Err(Error::Revoked);
                }
            }
        }
    }
    visited.remove(&evidence.source_id());
    Ok(())
}

fn deleted_evidence(deletion: &Deletion, evidence: &Evidence) -> bool {
    match &deletion.selection {
        DeleteSelection::Domain => {
            evidence.audience.domain() == Some(&deletion.domain)
                && evidence.observed_at <= deletion.at
        }
        DeleteSelection::Origin { origin } => {
            evidence.audience.domain() == Some(&deletion.domain)
                && evidence.observed_at <= deletion.at
                && matches!(&evidence.source, Source::Message { origin: held, .. } if held == origin)
        }
        DeleteSelection::Entries { targets, sources } => {
            sources.contains(&evidence.source_id())
                || matches!(&evidence.source, Source::Knowledge { entry_id, .. } if targets.contains(entry_id))
        }
    }
}

pub(crate) fn apply_deletion(
    store: &Store,
    deletion: &Deletion,
    valid: &dyn Fn() -> bool,
) -> Result<(), Error> {
    validate_deletion(deletion)?;
    knowledge::replication::edit_with_guarded(store, valid, |tx| {
        if !valid() {
            return Err(Error::Revoked);
        }
        if let Some(Record::Deletion(previous)) = load(tx, &deletion.id)? {
            return if previous == *deletion {
                Ok(())
            } else {
                Err(Error::Invalid("deletion_replay"))
            };
        }
        if read_clear_head(tx, &deletion.domain)? != deletion.previous_head {
            return Err(Error::Invalid("deletion_predecessor"));
        }
        let sources = records(tx, "evidence", MAX_EVIDENCE)?
            .into_iter()
            .filter_map(|record| match record {
                Record::Evidence(evidence) if deleted_evidence(deletion, &evidence) => {
                    Some(evidence.id)
                }
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        write(tx, Record::Deletion(deletion.clone()))?;
        if matches!(deletion.selection, DeleteSelection::Domain) {
            let generation = read_generation(tx, &deletion.domain)?
                .checked_add(1)
                .ok_or(Error::Capacity("generation"))?;
            write(
                tx,
                Record::Fence {
                    domain: deletion.domain.clone(),
                    generation,
                    at: deletion.at,
                },
            )?;
        }
        let domain =
            matches!(deletion.selection, DeleteSelection::Domain).then_some(&deletion.domain);
        let targets = match &deletion.selection {
            DeleteSelection::Entries { targets, .. } => targets.iter().cloned().collect(),
            DeleteSelection::Origin { origin } => records(tx, "entry", MAX_ENTRIES)?.into_iter()
                .filter_map(|record| match record {
                    Record::Entry(entry) if matches!(&entry.value.audience, Audience::Member { domain, origin: held, .. } if domain == &deletion.domain && held == origin) => Some(entry.id),
                    _ => None,
                }).collect(),
            _ => BTreeSet::new(),
        };
        retract_sources(tx, sources, targets, domain, deletion.at)?;
        write(
            tx,
            Record::ClearHead(ClearHead {
                domain: deletion.domain.clone(),
                memory_generation: deletion.memory_generation,
                deletion_id: deletion.id.clone(),
            }),
        )?;
        for record in records(tx, "batch", MAX_FINISHED_BATCHES + MAX_BATCHES)? {
            let Record::Batch(mut batch) = record else {
                continue;
            };
            if !batch.complete()
                && batch.draft.guard.domain == deletion.domain
                && batch.draft.guard.memory_generation < deletion.memory_generation
            {
                finish_pending(&mut batch, deletion.at, "memory_deleted");
                write(tx, Record::Batch(batch))?;
            }
        }
        compact(tx, now())?;
        enforce_caps(tx)?;
        if !valid() {
            return Err(Error::Revoked);
        }
        Ok(())
    })
}

pub(crate) fn validate_deletion(deletion: &Deletion) -> Result<(), Error> {
    if !valid_id(&deletion.id)
        || !deletion.id.starts_with("ldel_")
        || !valid_domain(&deletion.domain)
        || deletion.memory_generation == 0
        || deletion.memory_generation > i64::MAX as u64
        || deletion.at == 0
        || deletion.at > i64::MAX as u64
    {
        return Err(Error::Invalid("deletion"));
    }
    if let Some(previous) = &deletion.previous_head {
        validate_clear_head(previous)?;
        if previous.domain != deletion.domain
            || previous.memory_generation >= deletion.memory_generation
        {
            return Err(Error::Invalid("deletion_predecessor"));
        }
    }
    match &deletion.selection {
        DeleteSelection::Domain => {}
        DeleteSelection::Origin { origin } if valid_origin(origin) => {}
        DeleteSelection::Entries { targets, sources }
            if targets.len() <= 1000
                && sources.len() <= MAX_EVIDENCE
                && targets.iter().chain(sources).all(|id| valid_id(id)) => {}
        _ => return Err(Error::Invalid("deletion_selection")),
    }
    Ok(())
}

fn validate_clear_head(head: &ClearHead) -> Result<(), Error> {
    if !valid_domain(&head.domain)
        || head.memory_generation == 0
        || head.memory_generation > i64::MAX as u64
        || !valid_id(&head.deletion_id)
        || !head.deletion_id.starts_with("ldel_")
    {
        return Err(Error::Invalid("clear_head"));
    }
    Ok(())
}

pub(crate) fn validate_clear_heads(heads: &[ClearHead], generation: u64) -> Result<(), Error> {
    if heads.len() > MAX_FENCES || json(&heads)?.len() > 128 * 1024 {
        return Err(Error::Capacity("clear_heads"));
    }
    let mut previous = None;
    for head in heads {
        validate_clear_head(head)?;
        let key = hash_json(&head.domain);
        if previous.as_ref().is_some_and(|previous| previous >= &key)
            || head.memory_generation > generation
        {
            return Err(Error::Invalid("clear_heads"));
        }
        previous = Some(key);
    }
    Ok(())
}

fn deny(tx: &Transaction<'_>, id: &str, at: u64) -> Result<(), Error> {
    write(
        tx,
        Record::Denial {
            id: id.into(),
            until: at.saturating_add(BATCH_LIFETIME),
        },
    )
}

fn validate_batch(draft: &BatchDraft) -> Result<(), Error> {
    if !valid_id(&draft.id)
        || !draft.id.starts_with("lb_")
        || draft.usage_batch_id.as_ref().is_some_and(|id| {
            !valid_id(id)
                || !id.starts_with("lb_")
                || (id != &draft.id && public_review_batch_id(id) != draft.id)
        })
        || draft.captured_at == 0
        || draft.captured_at > i64::MAX as u64
        || draft.evidence.is_empty()
        || draft.evidence.len() > MAX_BATCH_EVIDENCE
        || draft.candidates.len() > MAX_BATCH_CHANGES
        || json(draft)?.len() > MAX_BATCH_BYTES
        || !valid_domain(&draft.guard.domain)
        || !valid_origin(&draft.guard.source)
    {
        return Err(Error::Invalid("batch"));
    }
    let mut ids = BTreeSet::new();
    for evidence in &draft.evidence {
        validate_evidence(evidence)?;
        if !ids.insert(evidence.id.clone()) {
            return Err(Error::Invalid("duplicate_evidence_id"));
        }
        if evidence
            .audience
            .domain()
            .is_some_and(|domain| domain != &draft.guard.domain)
        {
            return Err(Error::Invalid("evidence_domain"));
        }
    }
    let mut targets = BTreeSet::new();
    for candidate in &draft.candidates {
        validate_value(&candidate.value)?;
        if candidate.target_id.as_ref().is_some_and(|id| !valid_id(id))
            || candidate
                .target_id
                .as_ref()
                .is_some_and(|id| !id.starts_with("le_"))
            || !targets.insert(
                candidate
                    .target_id
                    .clone()
                    .unwrap_or_else(|| candidate.value.identity()),
            )
            || candidate
                .value
                .evidence_ids
                .iter()
                .any(|id| !ids.contains(id))
            || candidate
                .value
                .audience
                .domain()
                .is_some_and(|domain| domain != &draft.guard.domain)
            || matches!(candidate.value.kind, Kind::AdminRule | Kind::CharacterProfile)
            || candidate.value.status == Status::UserConfirmed
        {
            return Err(Error::Invalid("candidate"));
        }
        if let Some(before) = &candidate.before {
            validate_entry(before)?;
            if candidate.target_id.as_deref() != Some(&before.id)
                || candidate.expected_revision != before.revision
                || before.value.kind != candidate.value.kind
                || before.value.audience != candidate.value.audience
            {
                return Err(Error::Invalid("candidate_baseline"));
            }
        }
        if candidate.value.audience == Audience::Global {
            if !matches!(
                candidate.value.kind,
                Kind::Knowledge | Kind::Glossary | Kind::Style | Kind::CharacterAssociation
            ) || candidate.value.evidence_ids.iter().any(|id| {
                let Some(evidence) = draft.evidence.iter().find(|evidence| &evidence.id == id)
                else {
                    return true;
                };
                match &evidence.source {
                    Source::Projection {
                        reviewed,
                        subject,
                        claim,
                        ..
                    } => {
                        !reviewed
                            || evidence.audience != Audience::Global
                            || !evidence.public_topic
                            || subject != &candidate.value.topic
                            || claim
                                != &hash_json(&(
                                    candidate.value.kind,
                                    &candidate.value.topic,
                                    &candidate.value.predicate,
                                    &candidate.value.text,
                                    &candidate.value.context,
                                ))
                    }
                    _ => evidence.audience != Audience::Global || !evidence.public_topic,
                }
            }) {
                return Err(Error::Invalid("private_input_for_global_output"));
            }
        } else if candidate.value.evidence_ids.iter().any(|id| {
            draft.evidence.iter().any(|evidence| {
                &evidence.id == id
                    && matches!(
                        evidence.source,
                        Source::Projection {
                            reviewed: false,
                            ..
                        }
                    )
                    && !matches!(
                        candidate.value.status,
                        Status::Candidate | Status::Retracted
                    )
            })
        }) {
            return Err(Error::Invalid("unreviewed_projection"));
        } else if matches!(&candidate.value.audience,Audience::Conversation{origin} if origin == &draft.guard.source)
        {
            if draft.evidence.iter().filter(|evidence| candidate.value.evidence_ids.contains(&evidence.id))
                .any(|evidence| !matches!(&evidence.source,Source::Message{origin,..} if origin==&draft.guard.source)) {
                return Err(Error::Invalid("conversation_source"));
            }
        } else if draft
            .evidence
            .iter()
            .filter(|evidence| candidate.value.evidence_ids.contains(&evidence.id))
            .any(|evidence| !evidence.audience.permits(&candidate.value.audience))
        {
            return Err(Error::Invalid("audience_expansion"));
        }
        if candidate.value.status == Status::PublicSource
            && !candidate.value.evidence_ids.iter().any(|id| {
                draft.evidence.iter().any(|evidence| {
                    &evidence.id == id && matches!(evidence.source, Source::Web { .. })
                })
            })
        {
            return Err(Error::Invalid("public_source_missing"));
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn freeze(store: &Store, draft: BatchDraft) -> Result<Batch, Error> {
    freeze_guarded(store, draft, &|| true)
}

pub(crate) fn freeze_guarded(
    store: &Store,
    draft: BatchDraft,
    valid: &dyn Fn() -> bool,
) -> Result<Batch, Error> {
    validate_batch(&draft)?;
    let at = now();
    if at.saturating_sub(draft.captured_at) >= BATCH_LIFETIME
        || draft.captured_at > at.saturating_add(60)
    {
        return Err(Error::Expired);
    }
    knowledge::replication::edit_with(store, |tx| {
        if !valid() {
            return Err(Error::Revoked);
        }
        check_guard(tx, &draft.guard)?;
        if denied(tx, &draft.id, at)? {
            return Err(Error::Revoked);
        }
        if let Some(Record::Batch(existing)) = load(tx, &draft.id)? {
            return if existing.draft == draft {
                Ok(existing)
            } else {
                Err(Error::Invalid("batch_replay_changed"))
            };
        }
        compact(tx, at)?;
        let mut held = records(tx, "batch", MAX_STORED_BATCHES)?
            .into_iter()
            .filter_map(|record| match record {
                Record::Batch(batch) => Some(batch),
                _ => None,
            })
            .collect::<Vec<_>>();
        let batch = Batch {
            usage: draft.usage.clone(),
            usage_complete: false,
            results: vec![StepResult::Pending; draft.candidates.len()],
            finished_at: draft.candidates.is_empty().then_some(at),
            revision: 1,
            draft,
        };
        held.push(batch.clone());
        if workflow_count(&held)? > MAX_BATCHES {
            return Err(Error::Capacity("pending_batches"));
        }
        for evidence in &batch.draft.evidence {
            canonical_supplied(tx, evidence, &batch.draft.evidence, &mut BTreeSet::new())?;
            if validate_graph(tx, evidence, &mut BTreeSet::new())?
                .is_some_and(|domain| domain != batch.draft.guard.domain)
            {
                return Err(Error::Invalid("projection_domain"));
            }
        }
        write(tx, Record::Batch(batch.clone()))?;
        enforce_caps(tx)?;
        Ok(batch)
    })
}

fn canonical_evidence(tx: &Transaction<'_>, evidence: &Evidence) -> Result<String, Error> {
    validate_evidence(evidence)?;
    let key = evidence.source_id();
    check_source(tx, evidence, now())?;
    match load(tx, &key)? {
        Some(Record::Evidence(existing)) => {
            check_source(tx, &existing, now())?;
            if existing.source_id() != evidence.source_id()
                || existing.audience != evidence.audience
                || existing.public_topic != evidence.public_topic
            {
                return Err(Error::Invalid("evidence_identity_changed"));
            }
        }
        None => {
            let mut canonical = evidence.clone();
            canonical.id = key.clone();
            write(tx, Record::Evidence(canonical))?;
        }
        _ => return Err(Error::Invalid("evidence_type")),
    }
    Ok(key)
}

fn canonical_supplied(
    tx: &Transaction<'_>,
    evidence: &Evidence,
    supplied: &[Evidence],
    visited: &mut BTreeSet<String>,
) -> Result<String, Error> {
    let key = evidence.source_id();
    if visited.len() >= 64 || !visited.insert(key.clone()) {
        return Err(Error::Invalid("evidence_cycle"));
    }
    if let Source::Projection { sources, .. } = &evidence.source {
        for id in sources {
            if let Some(source) = supplied.iter().find(|source| source.source_id() == *id) {
                canonical_supplied(tx, source, supplied, visited)?;
            } else if !matches!(load(tx, id)?, Some(Record::Evidence(_))) {
                return Err(Error::Invalid("evidence_dependency"));
            }
        }
    }
    let result = canonical_evidence(tx, evidence);
    visited.remove(&key);
    result
}

pub(crate) fn finish_usage(
    store: &Store,
    id: &str,
    usage: Usage,
    valid: &dyn Fn() -> bool,
) -> Result<Batch, Error> {
    finish_usage_with_debug(store, id, usage, valid, None)
}

pub(crate) fn finish_usage_with_debug(
    store: &Store,
    id: &str,
    usage: Usage,
    valid: &dyn Fn() -> bool,
    completion: Option<&(debug::Token, debug::Completion)>,
) -> Result<Batch, Error> {
    knowledge::replication::edit_accounting_with(store, |tx| {
        if !valid() {
            return Err(Error::Revoked);
        }
        let mut batch = read_batch(tx, id)?;
        if batch.usage_complete
            && (usage.model_attempts < batch.usage.model_attempts
                || usage.search_requests < batch.usage.search_requests
                || usage.page_requests < batch.usage.page_requests)
        {
            return Err(Error::Invalid("usage_regression"));
        }
        batch.usage = usage;
        batch.usage_complete = true;
        batch.revision += 1;
        write(tx, Record::Batch(batch.clone()))?;
        if let Some((token, completion)) = completion.filter(|(token, _)| {
            batch.draft.usage_batch_id.as_deref() == Some(token.id.as_str())
        }) {
            debug::complete_in(store, tx, token, completion)?;
        }
        Ok(batch)
    })
}

#[cfg(test)]
pub(crate) fn finish_unapplied(
    store: &Store,
    draft: BatchDraft,
    valid: &dyn Fn() -> bool,
) -> Result<Batch, Error> {
    finish_unapplied_with_debug(store, draft, valid, None)
}

pub(crate) fn finish_unapplied_with_debug(
    store: &Store,
    mut draft: BatchDraft,
    valid: &dyn Fn() -> bool,
    completion: Option<&(debug::Token, debug::Completion)>,
) -> Result<Batch, Error> {
    if draft.usage.model_attempts == 0 || !draft.candidates.is_empty() {
        return Err(Error::Invalid("unapplied_usage"));
    }
    draft.evidence.retain(|source| {
        matches!(&source.source, Source::Message { origin, .. } if origin == &draft.guard.source)
    });
    validate_batch(&draft)?;
    knowledge::replication::edit_accounting_with(store, |tx| {
        if !valid() {
            return Err(Error::Revoked);
        }
        check_source_guard(tx, &draft.guard)?;
        if denied(tx, &draft.id, now())? {
            return Err(Error::Revoked);
        }
        if load(tx, &draft.id)?.is_some() {
            return Err(Error::Invalid("batch_exists"));
        }
        for evidence in &draft.evidence {
            check_source(tx, evidence, now())?;
        }
        let batch = Batch {
            usage: draft.usage.clone(),
            usage_complete: true,
            results: Vec::new(),
            finished_at: Some(now()),
            revision: 1,
            draft,
        };
        write(tx, Record::Batch(batch.clone()))?;
        let held = records(tx, "batch", MAX_STORED_BATCHES + 1)?
            .into_iter()
            .filter_map(|record| match record {
                Record::Batch(batch) => Some(batch),
                _ => None,
            })
            .collect::<Vec<_>>();
        for finished in completed_overflow(&held, Some(&batch.draft.id))? {
            remove(tx, &finished.draft.id)?;
        }
        enforce_caps(tx)?;
        if let Some((token, completion)) = completion.filter(|(token, _)| {
            batch.draft.usage_batch_id.as_deref() == Some(token.id.as_str())
        }) {
            debug::complete_in(store, tx, token, completion)?;
        }
        Ok(batch)
    })
}

pub(crate) fn record_usage(
    store: &Store,
    id: &str,
    usage: Usage,
    valid: &dyn Fn() -> bool,
) -> Result<Batch, Error> {
    knowledge::replication::edit_accounting_with(store, |tx| {
        if !valid() {
            return Err(Error::Revoked);
        }
        let mut batch = read_batch(tx, id)?;
        if usage.model_attempts < batch.usage.model_attempts
            || usage.search_requests < batch.usage.search_requests
            || usage.page_requests < batch.usage.page_requests
        {
            return Err(Error::Invalid("usage_regression"));
        }
        batch.usage = usage;
        batch.usage_complete = false;
        batch.revision += 1;
        write(tx, Record::Batch(batch.clone()))?;
        Ok(batch)
    })
}

fn resolve_value(
    tx: &Transaction<'_>,
    value: &Value,
    evidence: &[Evidence],
) -> Result<Value, Error> {
    let mut resolved = value.clone();
    resolved.evidence_ids.clear();
    for id in &value.evidence_ids {
        let supplied = evidence
            .iter()
            .find(|evidence| &evidence.id == id)
            .ok_or(Error::Invalid("evidence_missing"))?;
        let canonical = canonical_supplied(tx, supplied, evidence, &mut BTreeSet::new())?;
        if !resolved.evidence_ids.contains(&canonical) {
            resolved.evidence_ids.push(canonical);
        }
    }
    validate_value(&resolved)?;
    Ok(resolved)
}

fn save_change(tx: &Transaction<'_>, mut change: Change) -> Result<(), Error> {
    save_change_unpruned(tx, &mut change)?;
    compact(tx, now())?;
    enforce_caps(tx)
}

fn save_change_unpruned(tx: &Transaction<'_>, change: &mut Change) -> Result<(), Error> {
    if let Some(mut state) = lifecycle_state_in(tx)? {
        state.last_change_sequence = lifecycle::advance(state.last_change_sequence)?;
        state.revision = lifecycle::advance(state.revision)?;
        change.sequence = state.last_change_sequence;
        write(tx, Record::Lifecycle(state))?;
    }
    write(tx, Record::Entry(change.after.clone()))?;
    write(tx, Record::Change(Box::new(change.clone())))
}

fn apply_candidate(
    tx: &Transaction<'_>,
    batch: &Batch,
    index: usize,
    at: u64,
) -> Result<StepResult, Error> {
    let candidate = &batch.draft.candidates[index];
    if candidate.value.predicate == super::super::expression::PREDICATE
        && !matches!(
            candidate.value.status,
            Status::Candidate | Status::Retracted
        )
    {
        return Ok(StepResult::Rejected {
            reason: "expression_requires_review".into(),
        });
    }
    let id = candidate
        .target_id
        .clone()
        .unwrap_or_else(|| candidate.value.identity());
    let change_id = batch.change_id(index);
    if denied(tx, &change_id, at)? {
        return Ok(StepResult::Rejected {
            reason: "change_reverted".into(),
        });
    }
    let before = read_entry(tx, &id)?;
    if before
        .as_ref()
        .is_some_and(|entry| entry.change_id == change_id)
    {
        return Ok(StepResult::Applied {
            revision: before.as_ref().map_or(0, |entry| entry.revision),
        });
    }
    let mut revision = before.as_ref().map_or(0, |entry| entry.revision);
    let retired = lifecycle::retired_in(tx, &id)?;
    let reintroducing = retired
        .as_ref()
        .is_some_and(|retired| retired.reopened_revision.is_none())
        && before
            .as_ref()
            .is_none_or(|entry| entry.value.status == Status::Retracted)
        && candidate.expected_revision == 0
        && candidate.target_id.is_none();
    let relearned = if retired.is_none() {
        match before.as_ref() {
            Some(before) => readmission::after_clear(tx, before, candidate, &batch.draft, at)?,
            None => None,
        }
    } else {
        None
    };
    let relearning = relearned.is_some();
    if revision != candidate.expected_revision && !reintroducing && !relearning {
        return Ok(StepResult::Conflict {
            current_revision: revision,
        });
    }
    if candidate.target_id.is_some() && before.is_none() && candidate.expected_revision > 0 {
        return Ok(StepResult::Rejected {
            reason: "target_deleted".into(),
        });
    }
    let mut value = match relearned {
        Some(value) => value,
        None => resolve_value(tx, &candidate.value, &batch.draft.evidence)?,
    };
    match retirement::candidate_value(tx, &id, &mut value) {
        Ok(Some(retired_revision)) => revision = revision.max(retired_revision),
        Ok(None) => {}
        Err(Error::Revoked) => {
            return Ok(StepResult::Rejected {
                reason: "retired_source".into(),
            })
        }
        Err(error) => return Err(error),
    }
    if let Some(before) = &before {
        if before.value == value {
            return Ok(StepResult::Unchanged { revision });
        }
        if before.value.kind != value.kind || before.value.audience != value.audience {
            return Ok(StepResult::Rejected {
                reason: "target_identity_changed".into(),
            });
        }
        if matches!(before.value.status, Status::Retracted | Status::Disabled)
            && !reintroducing && !relearning
        {
            return Ok(StepResult::Rejected {
                reason: "target_inactive".into(),
            });
        }
    }
    let after = Entry {
        id: id.clone(),
        revision: revision.checked_add(1).ok_or(Error::Capacity("revision"))?,
        change_id: change_id.clone(),
        batch_id: batch.draft.id.clone(),
        created_at: before.as_ref().map_or(at, |entry| entry.created_at),
        updated_at: at,
        value,
    };
    save_change(
        tx,
        Change {
            id: change_id,
            target_id: id,
            batch_id: batch.draft.id.clone(),
            at,
            author: Author::Learning,
            before,
            after: after.clone(),
            reverts: None,
            reviewed_at: None,
            revert_fields: Vec::new(),
            sequence: 0,
        },
    )?;
    Ok(StepResult::Applied {
        revision: after.revision,
    })
}

#[cfg(test)]
pub(crate) fn commit(store: &Store, id: &str, current: &Guard) -> Result<Batch, Error> {
    commit_guarded(store, id, current, &|| true)
}

#[cfg(test)]
thread_local! {
    pub(super) static AFTER_STEP_TEST: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn commit_guarded(
    store: &Store,
    id: &str,
    current: &Guard,
    valid: &dyn Fn() -> bool,
) -> Result<Batch, Error> {
    crate::notify::bot_profile::repair_publication(store)
        .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?;
    let frozen = batch(store, id)?;
    for index in 0..frozen.results.len() {
        if !matches!(frozen.results[index], StepResult::Pending) {
            continue;
        }
        let at = now();
        knowledge::replication::edit_with(store, |tx| -> Result<(), Error> {
            let mut batch = read_batch(tx, id)?;
            if !matches!(batch.results[index], StepResult::Pending) {
                return Ok(());
            }
            let result =
                if !valid() || batch.draft.guard != *current || check_guard(tx, current).is_err() {
                    StepResult::Rejected {
                        reason: "authorization_changed".into(),
                    }
                } else if at.saturating_sub(batch.draft.captured_at) >= BATCH_LIFETIME {
                    StepResult::Rejected {
                        reason: "batch_expired".into(),
                    }
                } else if batch
                    .draft
                    .evidence
                    .iter()
                    .filter(|evidence| {
                        batch.draft.candidates[index]
                            .value
                            .evidence_ids
                            .contains(&evidence.id)
                    })
                    .any(|evidence| check_source(tx, evidence, at).is_err())
                {
                    StepResult::Rejected {
                        reason: "source_rejected".into(),
                    }
                } else {
                    apply_candidate(tx, &batch, index, at)?
                };
            batch.results[index] = result;
            batch.revision += 1;
            if batch.complete() {
                batch.finished_at = Some(at);
            }
            write(tx, Record::Batch(batch))?;
            compact(tx, at)?;
            enforce_caps(tx)?;
            Ok(())
        })?;
        #[cfg(test)]
        if let Some(callback) = AFTER_STEP_TEST.with_borrow_mut(Option::take) {
            callback();
        }
    }
    batch(store, id)
}

#[cfg(test)]
pub(crate) fn reserve_attempt(
    store: &Store,
    guard: &Guard,
    limits: &LlmLearning,
    kind: AttemptKind,
    at: u64,
) -> Result<(), Error> {
    reserve_attempt_guarded(store, guard, limits, kind, at, &|| true)
}

pub(crate) fn reserve_attempt_guarded(
    store: &Store,
    guard: &Guard,
    limits: &LlmLearning,
    kind: AttemptKind,
    at: u64,
    valid: &dyn Fn() -> bool,
) -> Result<(), Error> {
    knowledge::replication::edit_accounting_with(store, |tx| {
        if !valid() {
            return Err(Error::Revoked);
        }
        check_guard(tx, guard)?;
        let mut attempts = match load(tx, "budget")? {
            Some(Record::Budget(attempts)) => attempts,
            None => Vec::new(),
            _ => return Err(Error::Invalid("budget")),
        };
        attempts.retain(|attempt| at.saturating_sub(attempt.at) < 3600);
        let source = hash_json(&guard.source);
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
        if used >= limit || attempts.len() >= MAX_BUDGET_EVENTS {
            return Err(Error::Capacity("attempt_budget"));
        }
        attempts.push(Attempt { kind, source, at });
        write(tx, Record::Budget(attempts))
    })
}

#[cfg(test)]
pub(crate) fn update(
    store: &Store,
    id: &str,
    expected_revision: u64,
    value: Value,
    evidence: Vec<Evidence>,
    author: Author,
    operation_id: &str,
) -> Result<Entry, Error> {
    update_guarded(
        store,
        id,
        expected_revision,
        value,
        evidence,
        (author, operation_id),
        &|| true,
    )
}

pub(crate) fn update_guarded(
    store: &Store,
    id: &str,
    expected_revision: u64,
    value: Value,
    evidence: Vec<Evidence>,
    operation: (Author, &str),
    valid: &dyn Fn() -> bool,
) -> Result<Entry, Error> {
    if value.kind == Kind::CharacterProfile {
        return Err(Error::Invalid("specialized_target_editor_required"));
    }
    let request = Update {
        id,
        expected_revision,
        value,
        evidence,
        author: operation.0,
    };
    knowledge::replication::edit_with_guarded(store, valid, |tx| {
        if lifecycle_state_in(tx)?.is_some() {
            return Err(Error::Invalid("operation_epoch_required"));
        }
        let change_id = format!("lc_{}", hash_json(&(id, operation.1)));
        if let Some(Record::Change(change)) = load(tx, &change_id)? {
            return if change.target_id == id {
                Ok(change.after)
            } else {
                Err(Error::Invalid("operation_replay"))
            };
        }
        super::super::characters::profiles::validate_association_in(store, tx, &request.value)?;
        update_in(tx, request, operation.1, change_id)
    })
}

#[derive(Serialize)]
struct Update<'request> {
    id: &'request str,
    expected_revision: u64,
    value: Value,
    evidence: Vec<Evidence>,
    author: Author,
}

pub(crate) fn update_managed_guarded(
    store: &Store,
    id: &str,
    expected_revision: u64,
    value: Value,
    evidence: Vec<Evidence>,
    operation: (Author, &OperationKey),
    valid: &dyn Fn() -> bool,
) -> Result<OperationReceipt, Error> {
    if value.kind == Kind::CharacterProfile {
        return Err(Error::Invalid("specialized_target_editor_required"));
    }
    let request = Update {
        id,
        expected_revision,
        value,
        evidence,
        author: operation.0,
    };
    let key = operation.1;
    ensure_operation_capacity(store, key, valid)?;
    knowledge::replication::edit_with_guarded(store, valid, |tx| {
        let sources = request
            .evidence
            .iter()
            .map(|source| {
                (
                    &source.id,
                    &source.source,
                    &source.audience,
                    source.public_topic,
                    &source.excerpt,
                )
            })
            .collect::<Vec<_>>();
        let payload = serde_json::to_value((
            request.id,
            request.expected_revision,
            &request.value,
            sources,
            request.author,
        ))
        .map_err(|_| Error::Invalid("operator_update"))?;
        if let Some(receipt) = operation_begin_in(tx, key, "entry_update", &payload)? {
            return Ok(receipt);
        }
        let change_id = format!("lc_{}", hash_json(&(id, key)));
        super::super::characters::profiles::validate_association_in(store, tx, &request.value)?;
        let after = update_in(tx, request, &key.id, change_id)?;
        if after.value.status.usable() && !entry_eligible_in(store, tx, &after, now())? {
            return Err(Error::Revoked);
        }
        operation_finish_in(
            tx,
            key,
            "entry_update",
            &payload,
            OperationResult::Entries {
                entries: vec![lifecycle::EntryVersion {
                    id: after.id,
                    revision: after.revision,
                }],
            },
        )
    })
}

pub(crate) fn update_typed_in(
    tx: &Transaction<'_>,
    expected_revision: u64,
    value: Value,
    evidence: Vec<Evidence>,
    operation: &OperationKey,
) -> Result<Entry, Error> {
    let id = value.identity();
    let change_id = format!("lc_{}", hash_json(&(&id, operation)));
    update_in(tx, Update { id: &id, expected_revision, value, evidence, author: Author::Operator }, &operation.id, change_id)
}

fn update_in(
    tx: &Transaction<'_>,
    request: Update<'_>,
    operation_id: &str,
    change_id: String,
) -> Result<Entry, Error> {
    let Update {
        id,
        expected_revision,
        value,
        evidence,
        author,
    } = request;
    validate_value(&value)?;
    if value.kind == Kind::CharacterProfile
        && (id != value.identity()
            || !lifecycle_state_in(tx)?.is_some_and(|state| state.characters_initialized))
    {
        return Err(Error::Invalid("character_profile_identity"));
    }
    if value.kind == Kind::AdminRule && (value.valid_from.is_some() || value.expires_at.is_some()) {
        return Err(Error::Invalid("timed_admin_rule"));
    }
    if author == Author::Learning
        || !valid_id(id)
        || !id.starts_with("le_")
        || !valid_id(operation_id)
    {
        return Err(Error::Invalid("operator_update"));
    }
    for evidence in &evidence {
        validate_evidence(evidence)?;
    }
    let before = read_entry(tx, id)?;
    let admin_sources = evidence
        .iter()
        .filter(|evidence| matches!(evidence.source, Source::Administrator { .. }))
        .map(Evidence::source_id)
        .collect::<BTreeSet<_>>();
    if lifecycle_state_in(tx)?.is_none()
        && !admin_sources.is_empty()
        && records(tx, "change", MAX_CHANGES)?.iter().any(|record| {
            matches!(record, Record::Change(change) if change.target_id != id
                && change.after.value.evidence_ids.iter().any(|id| admin_sources.contains(id)))
        })
    {
        return Err(Error::Invalid("operation_target_changed"));
    }
    let current = before.as_ref().map_or(0, |entry| entry.revision);
    if current != expected_revision {
        return Err(Error::Conflict(current));
    }
    if current == 0 && expected_revision > 0 {
        return Err(Error::NotFound);
    }
    if before.as_ref().is_some_and(|entry| {
        entry.value.kind != value.kind
            || entry.value.audience != value.audience
            || entry.value.topic != value.topic
            || entry.value.predicate != value.predicate
    }) {
        return Err(Error::Invalid("target_kind_changed"));
    }
    if value.kind == Kind::AdminRule
        && !evidence
            .iter()
            .any(|evidence| matches!(evidence.source, Source::Administrator { .. }))
    {
        return Err(Error::Invalid("admin_evidence_required"));
    }
    let at = now();
    let retaining_inactive = !value.status.usable()
        && before
            .as_ref()
            .is_some_and(|before| before.value.evidence_ids == value.evidence_ids);
    let value = if retaining_inactive {
        value
    } else {
        resolve_value(tx, &value, &evidence)?
    };
    if !retaining_inactive
        && value
            .evidence_ids
            .iter()
            .any(|id| denied(tx, id, at).unwrap_or(true))
    {
        return Err(Error::Revoked);
    }
    let after = Entry {
        id: id.into(),
        revision: lifecycle::advance(current)?,
        change_id: change_id.clone(),
        batch_id: String::new(),
        created_at: before.as_ref().map_or(at, |entry| entry.created_at),
        updated_at: at,
        value,
    };
    if let Some(mut retired) =
        lifecycle::retired_in(tx, id)?.filter(|_| after.value.status.usable())
    {
        if !retired.source_cut_complete || after.revision <= retired.retired_revision {
            return Err(Error::Revoked);
        }
        let support = retirement::support(tx, &after)?;
        if !support.complete
            || support
                .leaves
                .iter()
                .any(|leaf| retired.blocked_leaves.contains(leaf))
        {
            return Err(Error::Revoked);
        }
        if retired.reopened_revision.is_none() && after.value.status.usable() {
            if after.value.status != Status::UserConfirmed {
                return Err(Error::Invalid("retired_requires_review"));
            }
            retired.reopened_revision = Some(after.revision);
            write(tx, Record::Retired(retired))?;
        }
    }
    save_change(
        tx,
        Change {
            id: change_id,
            target_id: id.into(),
            batch_id: String::new(),
            at,
            author,
            before,
            after: after.clone(),
            reverts: None,
            reviewed_at: None,
            revert_fields: Vec::new(),
            sequence: 0,
        },
    )?;
    Ok(after)
}

fn read_change(conn: &Connection, id: &str) -> Result<Change, Error> {
    match load(conn, id)? {
        Some(Record::Change(change)) => Ok(*change),
        _ => Err(Error::HistoryPruned),
    }
}

pub(crate) fn revert_preview(store: &Store, id: &str) -> Result<ChangeView, Error> {
    let conn = knowledge::open(store)?;
    let change = read_change(&conn, id)?;
    let current = read_entry(&conn, &change.target_id)?;
    let can_revert = current.as_ref().is_some_and(|entry| entry == &change.after)
        && !denied(&conn, id, now())?
        && current
            .as_ref()
            .is_some_and(|entry| entry.value.status != Status::Retracted);
    let mut evidence = change
        .after
        .value
        .evidence_ids
        .iter()
        .map(|id| match load(&conn, id)? {
            Some(Record::Evidence(evidence)) => Ok(evidence),
            _ => Err(Error::Invalid("evidence_missing")),
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let mut offset = 0;
    while offset < evidence.len() && evidence.len() < MAX_BATCH_EVIDENCE {
        let sources = match &evidence[offset].source {
            Source::Projection { sources, .. } => sources.clone(),
            _ => Vec::new(),
        };
        for id in sources {
            if evidence.iter().any(|evidence| evidence.id == id) {
                continue;
            }
            let Some(Record::Evidence(source)) = load(&conn, &id)? else {
                return Err(Error::Invalid("evidence_dependency"));
            };
            evidence.push(source);
        }
        offset += 1;
    }
    let (reversible_fields, conflicting_fields) = if denied(&conn, id, now())? {
        (Vec::new(), Vec::new())
    } else {
        fields::preview_fields(&change, current.as_ref())
    };
    Ok(ChangeView {
        change,
        evidence,
        current,
        can_revert,
        reversible_fields,
        conflicting_fields,
    })
}

#[cfg(test)]
pub(crate) fn revert(
    store: &Store,
    id: &str,
    expected_revision: u64,
    operation_id: &str,
) -> Result<Entry, Error> {
    revert_guarded(store, id, expected_revision, operation_id, &|| true)
}

pub(crate) fn revert_guarded(
    store: &Store,
    id: &str,
    expected_revision: u64,
    operation_id: &str,
    valid: &dyn Fn() -> bool,
) -> Result<Entry, Error> {
    knowledge::replication::edit_with_guarded(store, valid, |tx| {
        if lifecycle_state_in(tx)?.is_some() {
            return Err(Error::Invalid("operation_epoch_required"));
        }
        revert_in(tx, id, expected_revision, operation_id)
    })
}

fn revert_in(
    tx: &Transaction<'_>,
    id: &str,
    expected_revision: u64,
    operation_id: &str,
) -> Result<Entry, Error> {
    if !valid_id(operation_id) {
        return Err(Error::Invalid("operation_id"));
    }
    let original = read_change(tx, id)?;
    if original.after.value.kind == Kind::CharacterProfile {
        return Err(Error::Invalid("specialized_target_editor_required"));
    }
    let change_id = format!("lc_{}", hash_json(&(id, operation_id)));
    if let Some(Record::Change(change)) = load(tx, &change_id)? {
        return if change.reverts.as_deref() == Some(id) && change.revert_fields.is_empty() {
            Ok(change.after)
        } else {
            Err(Error::Invalid("operation_replay"))
        };
    }
    let before = read_entry(tx, &original.target_id)?.ok_or(Error::NotFound)?;
    if before.revision != expected_revision || before != original.after {
        return Err(Error::Conflict(before.revision));
    }
    if before.value.status == Status::Retracted || denied(tx, id, now())? {
        return Err(Error::Revoked);
    }
    let value = match &original.before {
        Some(previous) => {
            if !before.value.audience.permits(&previous.value.audience) {
                return Err(Error::Invalid("revert_audience_expansion"));
            }
            previous.value.clone()
        }
        None => {
            let mut value = before.value.clone();
            value.status = Status::Retracted;
            value
        }
    };
    if value
        .evidence_ids
        .iter()
        .any(|id| denied(tx, id, now()).unwrap_or(true))
    {
        return Err(Error::Revoked);
    }
    let at = now();
    let after = Entry {
        revision: lifecycle::advance(before.revision)?,
        change_id: change_id.clone(),
        batch_id: String::new(),
        updated_at: at,
        value,
        ..before.clone()
    };
    if after.value.status.usable() && !lifecycle::retired_allows(tx, &after)? {
        return Err(Error::Revoked);
    }
    deny(tx, id, at)?;
    save_change(
        tx,
        Change {
            id: change_id,
            target_id: original.target_id,
            batch_id: String::new(),
            at,
            author: Author::Operator,
            before: Some(before),
            after: after.clone(),
            reverts: Some(id.into()),
            reviewed_at: None,
            revert_fields: Vec::new(),
            sequence: 0,
        },
    )?;
    Ok(after)
}

pub(crate) fn mark_reviewed_guarded(
    store: &Store,
    id: &str,
    valid: &dyn Fn() -> bool,
) -> Result<Change, Error> {
    knowledge::replication::edit_audit_with_guarded(store, valid, |tx| {
        if !valid() {
            return Err(Error::Revoked);
        }
        if lifecycle_state_in(tx)?.is_some() {
            return Err(Error::Invalid("operation_epoch_required"));
        }
        let mut change = read_change(tx, id)?;
        if change.reviewed_at.is_none() {
            change.reviewed_at = Some(now());
            write(tx, Record::Change(Box::new(change.clone())))?;
        }
        Ok(change)
    })
}

pub(crate) fn filter_current_sources(
    store: &Store,
    entries: &mut Vec<Entry>,
    at: u64,
) -> Result<(), Error> {
    let conn = knowledge::open(store)?;
    let pending = super::super::memory::cleanup::pending(store)
        .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?;
    let mut heads = ReadHeads::new(store, &conn);
    entries.retain(|entry| entry_sources_current(&conn, entry, &pending, at, &mut heads));
    if !heads.unchanged() {
        entries.clear();
        return Err(Error::Revoked);
    }
    Ok(())
}

pub(crate) fn source_leaves(store: &Store, sources: &[Evidence]) -> Result<Vec<Evidence>, Error> {
    let conn = knowledge::open(store)?;
    let pending = super::super::memory::cleanup::pending(store)
        .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?;
    let mut heads = ReadHeads::new(store, &conn);
    for source in sources {
        check_source(&conn, source, now())?;
        if source_pending(&conn, source, &pending, &mut BTreeSet::new(), &mut heads) {
            return Err(Error::Revoked);
        }
    }
    let mut held = sources.to_vec();
    let mut visited = BTreeSet::new();
    let mut leaves = Vec::new();
    while let Some(source) = held.pop() {
        if !visited.insert(source.source_id()) {
            continue;
        }
        if visited.len() > 64 {
            return Err(Error::Capacity("source_graph"));
        }
        let dependencies = match &source.source {
            Source::Projection { sources, .. } => sources.clone(),
            Source::Knowledge { entry_id, .. } => {
                read_supported_entry(&conn, entry_id)?
                    .ok_or(Error::Revoked)?
                    .value
                    .evidence_ids
            }
            _ => {
                leaves.push(source);
                if leaves.len() > MAX_REFERENCES {
                    return Err(Error::Capacity("source_leaves"));
                }
                continue;
            }
        };
        for id in dependencies {
            if !visited.contains(&id) {
                let Some(Record::Evidence(dependency)) = load(&conn, &id)? else {
                    return Err(Error::Invalid("evidence_dependency"));
                };
                held.push(dependency);
            }
        }
    }
    if !heads.unchanged() {
        return Err(Error::Revoked);
    }
    leaves.sort_by_key(Evidence::source_id);
    Ok(leaves)
}

pub(crate) fn context_stamp(store: &Store, audience: &Audience) -> Result<String, Error> {
    context_stamp_in(store, audience, true)
}

pub(crate) fn context_stamp_without_character_inventory(
    store: &Store,
    audience: &Audience,
) -> Result<String, Error> {
    context_stamp_in(store, audience, false)
}

fn context_stamp_in(
    store: &Store,
    audience: &Audience,
    include_character_inventory: bool,
) -> Result<String, Error> {
    if !valid_audience(audience) {
        return Err(Error::Invalid("audience"));
    }
    let sealed_head = audience
        .domain()
        .map(|domain| super::super::memory::cleanup::clear_head(store, domain))
        .transpose()
        .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?;
    let pending = super::super::memory::cleanup::pending(store)
        .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?;
    let conn = knowledge::open(store)?;
    let tx = conn.unchecked_transaction()?;
    let head = audience
        .domain()
        .map(|domain| read_clear_head(&tx, domain))
        .transpose()?;
    if sealed_head != head
        || audience
            .domain()
            .is_some_and(|domain| pending.iter().any(|deletion| &deletion.domain == domain))
    {
        return Err(Error::Revoked);
    }
    let at = now();
    let mut heads = ReadHeads::new(store, &tx);
    let mut statement = tx.prepare("SELECT body FROM learning_records INDEXED BY learning_typed_entry WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind')!='character_profile' LIMIT ?1")?;
    let records = statement.query_map([MAX_ENTRIES as i64], |row| row.get::<_, String>(0))?
        .map(|row| decode(&row?)).collect::<Result<Vec<_>, Error>>()?;
    let mut entries = records
        .into_iter()
        .filter_map(|record| match record {
            Record::Entry(entry)
                if entry.value.audience.permits(audience)
                    && entry.value.status.usable()
                    && entry.value.valid_from.is_none_or(|start| start <= at)
                    && entry.value.expires_at.is_none_or(|end| end > at)
                    && entry_sources_current(&tx, &entry, &pending, at, &mut heads) =>
            {
                Some(entry)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    entries.sort_by(|left, right| left.id.cmp(&right.id));
    if !heads.unchanged() {
        return Err(Error::Revoked);
    }
    if let Some(domain) = audience.domain() {
        let current = super::super::memory::cleanup::clear_head(store, domain)
            .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?;
        if Some(current) != sealed_head {
            return Err(Error::Revoked);
        }
    }
    if include_character_inventory {
        let profiles = super::super::characters::profiles::inventory_in(&tx)?;
        let initialized =
            lifecycle_state_in(&tx)?.is_some_and(|state| state.characters_initialized);
        Ok(hash_json(&(audience, head, entries, profiles, initialized)))
    } else {
        Ok(hash_json(&(audience, head, entries)))
    }
}

pub(crate) fn evidence(store: &Store, id: &str) -> Result<Evidence, Error> {
    let conn = knowledge::open(store)?;
    match load(&conn, id)? {
        Some(Record::Evidence(evidence)) => Ok(evidence),
        _ => Err(Error::NotFound),
    }
}

pub(crate) fn recall(
    store: &Store,
    query: &str,
    audience: &Audience,
    at: u64,
    limit: usize,
) -> Result<Vec<Entry>, Error> {
    recall_kinds(store, query, audience, at, &[], limit)
}

pub(crate) fn recall_kinds(
    store: &Store,
    query: &str,
    audience: &Audience,
    at: u64,
    kinds: &[Kind],
    limit: usize,
) -> Result<Vec<Entry>, Error> {
    let raw_query = query.trim();
    let query = knowledge::fts_query(raw_query);
    if raw_query.is_empty() || limit == 0 || !valid_audience(audience) {
        return Ok(Vec::new());
    }
    let conn = knowledge::open(store)?;
    let pending = super::super::memory::cleanup::pending(store)
        .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?;
    let mut heads = ReadHeads::new(store, &conn);
    let mut allowed = vec![json(&Audience::Global)?, json(audience)?];
    if let Audience::Member { domain, .. } = audience {
        allowed.push(json(&Audience::Community {
            domain: domain.clone(),
        })?);
    }
    let sql = if query.is_empty() {
        "SELECT body FROM learning_records WHERE kind='entry' AND audience IN (SELECT value FROM json_each(?2))
         AND json_extract(body,'$.value.data.value.kind')!='character_profile'
         AND (topic=?1 COLLATE NOCASE OR json_extract(body,'$.value.data.value.predicate')=?1 COLLATE NOCASE)
         AND json_extract(body,'$.value.data.value.status') IN ('observed','user_confirmed','public_source')
         AND (json_array_length(?4)=0 OR json_extract(body,'$.value.data.value.kind') IN (SELECT value FROM json_each(?4)))
         AND (json_extract(body,'$.value.data.value.valid_from') IS NULL OR json_extract(body,'$.value.data.value.valid_from')<=?3)
         AND (json_extract(body,'$.value.data.value.expires_at') IS NULL OR json_extract(body,'$.value.data.value.expires_at')>?3)
         ORDER BY updated_at DESC,id DESC LIMIT 32"
    } else {
        "SELECT record.body FROM learning_fts JOIN learning_records record ON record.id='learning_'||learning_fts.entry_id
         WHERE learning_fts MATCH ?1 AND record.audience IN (SELECT value FROM json_each(?2))
         AND json_extract(record.body,'$.value.data.value.kind')!='character_profile'
         AND json_extract(record.body,'$.value.data.value.status') IN ('observed','user_confirmed','public_source')
         AND (json_array_length(?4)=0 OR json_extract(record.body,'$.value.data.value.kind') IN (SELECT value FROM json_each(?4)))
         AND (json_extract(record.body,'$.value.data.value.valid_from') IS NULL OR json_extract(record.body,'$.value.data.value.valid_from')<=?3)
         AND (json_extract(record.body,'$.value.data.value.expires_at') IS NULL OR json_extract(record.body,'$.value.data.value.expires_at')>?3)
         ORDER BY learning_fts.rank LIMIT 32"
    };
    let mut statement = conn.prepare(sql)?;
    let rows = statement.query_map(
        params![
            if query.is_empty() { raw_query } else { &query },
            json(&allowed)?,
            at,
            json(&kinds)?
        ],
        |row| row.get::<_, String>(0),
    )?;
    let mut eligible = |entry: &Entry| {
        entry.value.status.usable()
            && entry.value.kind != Kind::CharacterProfile
            && (kinds.is_empty() || kinds.contains(&entry.value.kind))
            && entry.value.audience.permits(audience)
            && entry.value.valid_from.is_none_or(|start| start <= at)
            && entry.value.expires_at.is_none_or(|end| end > at)
            && entry_sources_current(&conn, entry, &pending, at, &mut heads)
    };
    let mut read = 0;
    let mut entries = Vec::new();
    for row in rows {
        read += 1;
        let Record::Entry(entry) = decode(&row?)? else {
            return Err(Error::Invalid("entry_index"));
        };
        if eligible(&entry) {
            entries.push(entry);
        }
        if entries.len() >= limit.min(8) {
            break;
        }
    }
    if entries.is_empty() && read < 32 {
        let normalized_query = super::super::identities::normalized(raw_query);
        let matching = topic_anchor_ids(&conn, &normalized_query, &allowed, kinds, at, 32 - read)?;
        let mut statement = conn.prepare("SELECT body FROM learning_records WHERE id=?1")?;
        for id in matching {
            let Some(body) = statement.query_row([id], |row| row.get::<_, String>(0)).optional()? else {
                continue;
            };
            let Record::Entry(entry) = decode(&body)? else {
                return Err(Error::Invalid("entry_index"));
            };
            if matches!(entry.value.kind, Kind::Knowledge | Kind::Glossary)
                && topic_anchor_matches(&normalized_query, &entry.value.topic)
                && eligible(&entry)
            {
                entries.push(entry);
            }
            if entries.len() >= limit.min(8) {
                break;
            }
        }
    }
    if !heads.unchanged() {
        return Err(Error::Revoked);
    }
    Ok(entries)
}

fn topic_anchor_matches(normalized_query: &str, topic: &str) -> bool {
    let topic = super::super::identities::normalized(topic);
    topic.chars().count() >= 2
        && super::super::identities::contains_name(normalized_query, &topic)
}

fn topic_anchor_ids(conn: &Connection, query: &str, allowed: &[String], kinds: &[Kind], at: u64, limit: usize) -> Result<Vec<String>, Error> {
    let mut statement = conn.prepare(
        "SELECT id,topic FROM learning_records WHERE kind='entry'
         AND audience IN (SELECT value FROM json_each(?1))
         AND json_extract(body,'$.value.data.value.kind') IN ('knowledge','glossary')
         AND (json_array_length(?2)=0 OR json_extract(body,'$.value.data.value.kind') IN (SELECT value FROM json_each(?2)))
         AND json_extract(body,'$.value.data.value.status') IN ('observed','user_confirmed','public_source')
         AND (json_extract(body,'$.value.data.value.valid_from') IS NULL OR json_extract(body,'$.value.data.value.valid_from')<=?3)
         AND (json_extract(body,'$.value.data.value.expires_at') IS NULL OR json_extract(body,'$.value.data.value.expires_at')>?3)
         ORDER BY updated_at DESC,id DESC LIMIT ?4"
    )?;
    let rows = statement.query_map(params![json(&allowed)?,json(&kinds)?,at,MAX_ENTRIES as i64], |row| {
        Ok((row.get::<_, String>(0)?,row.get::<_, String>(1)?))
    })?;
    let mut matching = Vec::new();
    for row in rows {
        let (id, topic) = row?;
        if topic_anchor_matches(query, &topic) {
            matching.push(id);
            if matching.len() == limit {
                break;
            }
        }
    }
    Ok(matching)
}

pub(crate) fn comparison_candidates(
    store: &Store,
    query: &str,
    audiences: &[Audience],
    at: u64,
) -> Result<Vec<Entry>, Error> {
    if query.trim().is_empty() || audiences.is_empty() || audiences.len() > 8 {
        return Ok(Vec::new());
    }
    let conn = knowledge::open(store)?;
    let pending = super::super::memory::cleanup::pending(store)
        .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?;
    let mut heads = ReadHeads::new(store, &conn);
    let allowed = audiences.iter().map(json).collect::<Result<Vec<_>, _>>()?;
    let mut statement = conn.prepare(
        "SELECT id,topic FROM learning_records WHERE kind='entry'
         AND audience IN (SELECT value FROM json_each(?1))
         AND json_extract(body,'$.value.data.value.status')='candidate'
         AND (json_extract(body,'$.value.data.value.valid_from') IS NULL OR json_extract(body,'$.value.data.value.valid_from')<=?2)
         AND (json_extract(body,'$.value.data.value.expires_at') IS NULL OR json_extract(body,'$.value.data.value.expires_at')>?2)
         ORDER BY updated_at DESC,id DESC LIMIT ?3",
    )?;
    let rows = statement.query_map(params![json(&allowed)?, at, MAX_ENTRIES as i64], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let query = query.to_lowercase();
    let mut matching = Vec::new();
    for row in rows {
        let (id, topic) = row?;
        if query.contains(&topic.to_lowercase()) {
            matching.push(id);
        }
        if matching.len() == 32 {
            break;
        }
    }
    drop(statement);
    let mut statement = conn.prepare("SELECT body FROM learning_records WHERE id=?1")?;
    let mut entries = Vec::new();
    for id in matching {
        let Some(body) = statement
            .query_row([id], |row| row.get::<_, String>(0))
            .optional()?
        else {
            continue;
        };
        let Record::Entry(entry) = decode(&body)? else {
            return Err(Error::Invalid("entry_index"));
        };
        if entry.value.status == Status::Candidate
            && audiences.contains(&entry.value.audience)
            && entry.value.valid_from.is_none_or(|start| start <= at)
            && entry.value.expires_at.is_none_or(|end| end > at)
            && query.contains(&entry.value.topic.to_lowercase())
            && entry_sources_current(&conn, &entry, &pending, at, &mut heads)
        {
            entries.push(entry);
        }
        if entries.len() == 2 {
            break;
        }
    }
    if !heads.unchanged() {
        return Err(Error::Revoked);
    }
    Ok(entries)
}

pub(crate) fn rules(store: &Store, audience: &Audience) -> Result<Vec<Entry>, Error> {
    if !valid_audience(audience) {
        return Err(Error::Invalid("audience"));
    }
    let conn = knowledge::open(store)?;
    let pending = super::super::memory::cleanup::pending(store)
        .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?;
    let mut heads = ReadHeads::new(store, &conn);
    let mut allowed = vec![json(&Audience::Global)?, json(audience)?];
    if let Audience::Member { domain, .. } = audience {
        allowed.push(json(&Audience::Community {
            domain: domain.clone(),
        })?);
    }
    let mut statement = conn.prepare(
        "SELECT body FROM learning_records WHERE kind='entry' AND audience IN (SELECT value FROM json_each(?1))
         AND json_extract(body,'$.value.data.value.kind') IN ('admin_rule','style')
         AND json_extract(body,'$.value.data.value.status') IN ('observed','user_confirmed','public_source')
         AND (json_extract(body,'$.value.data.value.valid_from') IS NULL OR json_extract(body,'$.value.data.value.valid_from')<=?2)
         AND (json_extract(body,'$.value.data.value.expires_at') IS NULL OR json_extract(body,'$.value.data.value.expires_at')>?2)
         ORDER BY id LIMIT 65",
    )?;
    let at = now();
    let rows = statement.query_map(params![json(&allowed)?, at], |row| row.get::<_, String>(0))?;
    let mut out = Vec::new();
    for row in rows {
        let Record::Entry(entry) = decode(&row?)? else {
            return Err(Error::Invalid("rule_index"));
        };
        if entry.value.status.usable()
            && entry_sources_current(&conn, &entry, &pending, at, &mut heads)
            && entry.value.audience.permits(audience)
            && entry.value.valid_from.is_none_or(|start| start <= at)
            && entry.value.expires_at.is_none_or(|end| end > at)
        {
            out.push(entry);
        }
    }
    if out.len() > 64 {
        return Err(Error::Capacity("behavior_rules"));
    }
    if !heads.unchanged() {
        return Err(Error::Revoked);
    }
    Ok(out)
}

struct ReadHeads<'a> {
    store: &'a Store,
    conn: &'a Connection,
    accepted: std::collections::BTreeMap<String, (Domain, Option<ClearHead>)>,
    rejected: BTreeSet<String>,
}

impl<'a> ReadHeads<'a> {
    fn new(store: &'a Store, conn: &'a Connection) -> Self {
        Self {
            store,
            conn,
            accepted: Default::default(),
            rejected: Default::default(),
        }
    }

    fn current(&mut self, domain: &Domain) -> bool {
        let key = hash_json(domain);
        if self.accepted.contains_key(&key) {
            return true;
        }
        if self.rejected.contains(&key) || self.accepted.len() + self.rejected.len() >= MAX_FENCES {
            return false;
        }
        let sealed = super::super::memory::cleanup::clear_head(self.store, domain);
        let sql = read_clear_head(self.conn, domain);
        if let (Ok(sealed), Ok(sql)) = (sealed, sql) {
            if sealed == sql {
                self.accepted.insert(key, (domain.clone(), sealed));
                return true;
            }
        }
        self.rejected.insert(key);
        false
    }

    fn unchanged(&self) -> bool {
        self.accepted.values().all(|(domain, expected)| {
            super::super::memory::cleanup::clear_head(self.store, domain)
                .is_ok_and(|head| &head == expected)
                && read_clear_head(self.conn, domain).is_ok_and(|head| &head == expected)
        })
    }
}

fn entry_sources_current(
    conn: &Connection,
    entry: &Entry,
    pending: &[Deletion],
    at: u64,
    heads: &mut ReadHeads<'_>,
) -> bool {
    if !lifecycle::retired_allows(conn, entry).unwrap_or(false) {
        return false;
    }
    if entry
        .value
        .audience
        .domain()
        .is_some_and(|domain| !heads.current(domain))
    {
        return false;
    }
    if pending.iter().any(|deletion| match &deletion.selection {
        DeleteSelection::Domain => entry.value.audience.domain() == Some(&deletion.domain),
        DeleteSelection::Entries { targets, .. } => targets.contains(&entry.id),
        DeleteSelection::Origin { origin } => matches!(&entry.value.audience,
            Audience::Member { domain, origin: held, .. } if domain == &deletion.domain && held == origin),
    }) {
        return false;
    }
    entry.value.evidence_ids.iter().all(|id| {
        let Ok(Some(Record::Evidence(evidence))) = load(conn, id) else {
            return false;
        };
        check_source(conn, &evidence, at).is_ok()
            && !source_pending(conn, &evidence, pending, &mut BTreeSet::new(), heads)
    })
}

fn source_pending(
    conn: &Connection,
    evidence: &Evidence,
    pending: &[Deletion],
    visited: &mut BTreeSet<String>,
    heads: &mut ReadHeads<'_>,
) -> bool {
    if visited.len() >= 64 || !visited.insert(evidence.id.clone()) {
        return true;
    }
    if pending
        .iter()
        .any(|deletion| deleted_evidence(deletion, evidence))
    {
        return true;
    }
    if evidence
        .audience
        .domain()
        .is_some_and(|domain| !heads.current(domain))
    {
        return true;
    }
    let sources = match &evidence.source {
        Source::Projection { sources, .. } => sources.clone(),
        Source::Knowledge { entry_id, .. } => match read_supported_entry(conn, entry_id) {
            Ok(Some(entry)) => {
                if entry
                    .value
                    .audience
                    .domain()
                    .is_some_and(|domain| !heads.current(domain))
                {
                    return true;
                }
                entry.value.evidence_ids
            }
            _ => return true,
        },
        _ => Vec::new(),
    };
    for id in sources {
        let Ok(Some(Record::Evidence(dependency))) = load(conn, &id) else {
            return true;
        };
        if source_pending(conn, &dependency, pending, visited, heads) {
            return true;
        }
    }
    visited.remove(&evidence.id);
    false
}

pub(crate) fn behavior_fingerprint(entries: &[Entry]) -> String {
    let mut keys = entries
        .iter()
        .filter(|entry| entry.value.kind == Kind::AdminRule)
        .map(|entry| (&entry.id, entry.revision))
        .collect::<Vec<_>>();
    keys.sort();
    hash_json(&keys)
}

pub(crate) fn behavior_index(
    store: &Store,
) -> Result<std::collections::BTreeMap<String, String>, Error> {
    let conn = knowledge::open(store)?;
    let mut statement = conn.prepare("SELECT body FROM learning_records WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind')='admin_rule' ORDER BY id LIMIT 257")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut audiences = std::collections::BTreeMap::<String, Vec<Entry>>::new();
    let mut count = 0;
    for row in rows {
        let Record::Entry(entry) = decode(&row?)? else {
            return Err(Error::Invalid("rule_index"));
        };
        if !entry.value.status.usable() {
            continue;
        }
        count += 1;
        if count > 256 {
            return Err(Error::Capacity("behavior_index"));
        }
        audiences
            .entry(hash_json(&entry.value.audience))
            .or_default()
            .push(entry);
    }
    Ok(audiences
        .into_iter()
        .map(|(key, entries)| (key, behavior_fingerprint(&entries)))
        .collect())
}

#[cfg(test)]
pub(crate) fn reject_source(store: &Store, source_id: &str) -> Result<usize, Error> {
    if !valid_id(source_id) {
        return Err(Error::Invalid("source_id"));
    }
    knowledge::replication::edit_with(store, |tx| {
        let at = now();
        let changed = retract_sources(
            tx,
            BTreeSet::from([source_id.to_owned()]),
            BTreeSet::new(),
            None,
            at,
        )?;
        compact(tx, at)?;
        enforce_caps(tx)?;
        Ok(changed)
    })
}

#[cfg(test)]
pub(crate) fn revoke_domain(
    store: &Store,
    domain: &Domain,
    expected_generation: u64,
) -> Result<u64, Error> {
    if !valid_domain(domain) {
        return Err(Error::Invalid("domain"));
    }
    knowledge::replication::edit_with(store, |tx| {
        let generation = read_generation(tx, domain)?;
        if generation != expected_generation {
            return Err(Error::Conflict(generation));
        }
        let at = now();
        let next = generation
            .checked_add(1)
            .ok_or(Error::Capacity("generation"))?;
        write(
            tx,
            Record::Fence {
                domain: domain.clone(),
                generation: next,
                at,
            },
        )?;
        let sources = records(tx, "evidence", MAX_EVIDENCE)?
            .into_iter()
            .filter_map(|record| match record {
                Record::Evidence(evidence) if evidence.audience.domain() == Some(domain) => {
                    Some(evidence.id)
                }
                _ => None,
            })
            .collect();
        retract_sources(tx, sources, BTreeSet::new(), Some(domain), at)?;
        compact(tx, at)?;
        enforce_caps(tx)?;
        Ok(next)
    })
}

fn retract_sources(
    tx: &Transaction<'_>,
    mut sources: BTreeSet<String>,
    targets: BTreeSet<String>,
    domain: Option<&Domain>,
    at: u64,
) -> Result<usize, Error> {
    let entries = records(tx, "entry", MAX_ENTRIES)?
        .into_iter()
        .filter_map(|record| match record {
            Record::Entry(entry) => Some(entry),
            _ => None,
        })
        .collect::<Vec<_>>();
    let dependencies = records(tx, "evidence", MAX_EVIDENCE)?
        .into_iter()
        .filter_map(|record| match record {
            Record::Evidence(Evidence {
                id,
                source: Source::Knowledge { entry_id, .. },
                ..
            }) => Some((entry_id, id)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let projections = records(tx, "evidence", MAX_EVIDENCE)?
        .into_iter()
        .filter_map(|record| match record {
            Record::Evidence(Evidence {
                id,
                source: Source::Projection { sources, .. },
                ..
            }) => Some((id, sources)),
            _ => None,
        })
        .collect::<Vec<_>>();
    let mut affected = targets.clone();
    loop {
        let previous = affected.len();
        let previous_sources = sources.len();
        for (id, dependencies) in &projections {
            if dependencies
                .iter()
                .any(|dependency| sources.contains(dependency))
            {
                sources.insert(id.clone());
            }
        }
        for entry in &entries {
            if (domain.is_some() && entry.value.audience.domain() == domain)
                || entry
                    .value
                    .evidence_ids
                    .iter()
                    .any(|id| sources.contains(id))
            {
                affected.insert(entry.id.clone());
            }
        }
        for (entry_id, source_id) in &dependencies {
            if affected.contains(entry_id) {
                sources.insert(source_id.clone());
            }
        }
        if affected.len() == previous && sources.len() == previous_sources {
            break;
        }
    }
    let mut changed = 0;
    for before in entries {
        if !affected.contains(&before.id) || before.value.status == Status::Retracted {
            continue;
        }
        let remaining = before
            .value
            .evidence_ids
            .iter()
            .filter(|id| !sources.contains(*id))
            .cloned()
            .collect::<Vec<_>>();
        let mut after = before.clone();
        after.revision = after
            .revision
            .checked_add(1)
            .ok_or(Error::Capacity("revision"))?;
        after.updated_at = at;
        after.change_id = format!(
            "lc_{}",
            hash_json(&("source_rejected", &before.id, before.revision))
        );
        after.batch_id.clear();
        if targets.contains(&before.id)
            || remaining.is_empty()
            || (domain.is_some() && before.value.audience.domain() == domain)
        {
            after.value.status = Status::Retracted;
        } else {
            after.value.evidence_ids = remaining;
            after.value.status = Status::Candidate;
        }
        save_change(
            tx,
            Change {
                id: after.change_id.clone(),
                target_id: before.id.clone(),
                batch_id: String::new(),
                at,
                author: Author::Operator,
                before: Some(before),
                after,
                reverts: None,
                reviewed_at: None,
                revert_fields: Vec::new(),
                sequence: 0,
            },
        )?;
        changed += 1;
    }
    if domain.is_none() {
        for source in &sources {
            deny(tx, source, at)?;
        }
    }
    for record in records(tx, "batch", MAX_FINISHED_BATCHES + MAX_BATCHES)? {
        let Record::Batch(mut batch) = record else {
            continue;
        };
        if !batch.unfinished() {
            continue;
        }
        let cleared = domain.is_some_and(|domain| &batch.draft.guard.domain == domain);
        if cleared {
            finish_pending(&mut batch, at, "domain_cleared");
            batch.usage_complete = true;
            write(tx, Record::Batch(batch))?;
            continue;
        }
        let mut rejected = false;
        for (candidate, result) in batch.draft.candidates.iter().zip(&mut batch.results) {
            if matches!(result, StepResult::Pending) && batch.draft.evidence.iter()
                .filter(|evidence| candidate.value.evidence_ids.contains(&evidence.id))
                .any(|evidence| sources.contains(&evidence.source_id())
                    || matches!(&evidence.source, Source::Knowledge { entry_id, .. } if affected.contains(entry_id))) {
                *result = StepResult::Rejected { reason: "source_rejected".into() };
                rejected = true;
            }
        }
        if rejected {
            batch.revision += 1;
            if batch.complete() {
                batch.finished_at = Some(at);
            }
            write(tx, Record::Batch(batch))?;
        }
    }
    Ok(changed)
}

fn finish_pending(batch: &mut Batch, at: u64, reason: &str) {
    for result in &mut batch.results {
        if matches!(result, StepResult::Pending) {
            *result = StepResult::Rejected {
                reason: reason.into(),
            };
        }
    }
    batch.finished_at = Some(at);
    batch.revision += 1;
}

fn retention_eligible(entry: &Entry, at: u64) -> bool {
    let Some(cutoff) = at.checked_sub(BATCH_LIFETIME) else {
        return false;
    };
    entry.value.kind != Kind::AdminRule
        && entry.value.status != Status::Candidate
        && entry.updated_at <= cutoff
        && (entry.value.status == Status::Retracted
            || entry
                .value
                .expires_at
                .is_some_and(|expires| expires <= cutoff))
}

fn retention_protected(conn: &Connection, at: u64) -> Result<BTreeSet<String>, Error> {
    let mut protected = BTreeSet::new();
    let mut sources = Vec::new();
    let mut entries = Vec::new();
    for record in records(conn, "entry", MAX_ENTRIES + MAX_BATCH_CHANGES)? {
        if let Record::Entry(entry) = record {
            entries.push(entry);
        }
    }
    for entry in entries {
        if !retention_eligible(&entry, at) {
            protected.insert(entry.id);
            sources.extend(entry.value.evidence_ids);
        }
    }
    for record in records(conn, "change", MAX_CHANGES + MAX_BATCH_CHANGES)? {
        if let Record::Change(change) = record {
            for entry in change.before.iter().chain(std::iter::once(&change.after)) {
                sources.extend(entry.value.evidence_ids.iter().cloned());
            }
        }
    }
    for record in records(conn, "batch", MAX_STORED_BATCHES)? {
        let Record::Batch(batch) = record else {
            continue;
        };
        if !batch.unfinished() || at.saturating_sub(batch.draft.captured_at) >= BATCH_LIFETIME {
            continue;
        }
        for candidate in &batch.draft.candidates {
            protected.insert(
                candidate
                    .target_id
                    .clone()
                    .unwrap_or_else(|| candidate.value.identity()),
            );
            if let Some(before) = &candidate.before {
                protected.insert(before.id.clone());
                sources.extend(before.value.evidence_ids.iter().cloned());
            }
        }
        sources.extend(batch.draft.evidence.iter().map(Evidence::source_id));
    }
    let mut visited = BTreeSet::new();
    while let Some(id) = sources.pop() {
        if !visited.insert(id.clone()) {
            continue;
        }
        let Some(Record::Evidence(evidence)) = load(conn, &id)? else {
            continue;
        };
        match evidence.source {
            Source::Projection {
                sources: dependencies,
                ..
            } => sources.extend(dependencies),
            Source::Knowledge { entry_id, .. } => {
                if protected.insert(entry_id.clone()) {
                    if let Some(entry) = read_supported_entry(conn, &entry_id)? {
                        sources.extend(entry.value.evidence_ids);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(protected)
}

fn compact_entries(tx: &Transaction<'_>, at: u64) -> Result<(), Error> {
    let protected = retention_protected(tx, at)?;
    for record in records(tx, "entry", MAX_ENTRIES + MAX_BATCH_CHANGES)? {
        if let Record::Entry(entry) = record {
            if retention_eligible(&entry, at) && !protected.contains(&entry.id) {
                remove(tx, &entry.id)?;
            }
        }
    }
    Ok(())
}

pub(crate) fn compact_guarded(store: &Store, valid: &dyn Fn() -> bool) -> Result<(), Error> {
    if !valid() {
        return Err(Error::Revoked);
    }
    let conn = knowledge::open(store)?;
    let snapshot = conn.unchecked_transaction()?;
    let needed = needs_compaction(&snapshot, now())?;
    drop(snapshot);
    drop(conn);
    if !valid() {
        return Err(Error::Revoked);
    }
    if !needed {
        return Ok(());
    }
    knowledge::replication::edit_with(store, |tx| {
        if !valid() {
            return Err(Error::Revoked);
        }
        compact(tx, now())?;
        enforce_caps(tx)?;
        if !valid() {
            return Err(Error::Revoked);
        }
        Ok(())
    })
}

fn needs_compaction(conn: &Connection, at: u64) -> Result<bool, Error> {
    let held = records(conn, "batch", MAX_STORED_BATCHES)?
        .into_iter()
        .filter_map(|record| match record {
            Record::Batch(batch) => Some(batch),
            _ => None,
        })
        .collect::<Vec<_>>();
    let needed_parents = workflow_parents(&held)?;
    let mut pending_sources = BTreeSet::new();
    for batch in held.iter().filter(|batch| batch.unfinished()) {
        pending_sources.extend(batch.draft.evidence.iter().map(Evidence::source_id));
    }
    if held.iter().any(|batch| {
        at.saturating_sub(batch.draft.captured_at) >= BATCH_LIFETIME
            && (batch.unfinished() || !needed_parents.contains(batch.draft.id.as_str()))
    }) || !completed_overflow(&held, None)?.is_empty()
    {
        return Ok(true);
    }
    let protected = retention_protected(conn, at)?;
    if records(conn, "entry", MAX_ENTRIES)?
        .into_iter()
        .any(|record| {
            matches!(record,
        Record::Entry(entry) if retention_eligible(&entry, at) && !protected.contains(&entry.id))
        })
    {
        return Ok(true);
    }
    let maintenance: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM learning_records WHERE kind='denial' AND updated_at<?1)
         OR (SELECT COUNT(*)>?2 OR COALESCE(SUM(bytes),0)>?3 FROM learning_records WHERE kind='change')
         OR EXISTS(SELECT 1 FROM learning_records WHERE kind='change' GROUP BY target HAVING COUNT(*)>?4)",
        params![at, MAX_CHANGES as i64, MAX_CHANGE_BYTES as i64, MAX_TARGET_CHANGES as i64], |row| row.get(0))?;
    if maintenance {
        return Ok(true);
    }
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM learning_records WHERE kind='evidence' AND substr(id,10) NOT IN (
           SELECT refs.value FROM learning_records entry,json_each(entry.body,'$.value.data.value.evidence_ids') refs WHERE entry.kind='entry'
           UNION SELECT refs.value FROM learning_records change,json_each(change.body,'$.value.data.before.value.evidence_ids') refs WHERE change.kind='change'
           UNION SELECT refs.value FROM learning_records change,json_each(change.body,'$.value.data.after.value.evidence_ids') refs WHERE change.kind='change'
           UNION SELECT refs.value FROM learning_records evidence,json_each(evidence.body,'$.value.data.source.sources') refs WHERE evidence.kind='evidence'
           UNION SELECT value FROM json_each(?1)
         ) LIMIT 1)", [json(&pending_sources)?], |row| row.get(0))?)
}

fn compact(tx: &Transaction<'_>, at: u64) -> Result<(), Error> {
    let held = records(tx, "batch", MAX_STORED_BATCHES)?
        .into_iter()
        .filter_map(|record| match record {
            Record::Batch(batch) => Some(batch),
            _ => None,
        })
        .collect::<Vec<_>>();
    let needed_parents = workflow_parents(&held)?;
    for record in records(tx, "batch", MAX_CHANGES + MAX_BATCHES + 1)? {
        let Record::Batch(mut batch) = record else {
            continue;
        };
        if at.saturating_sub(batch.draft.captured_at) >= BATCH_LIFETIME {
            if batch.unfinished() {
                finish_pending(&mut batch, at, "batch_expired");
                batch.usage_complete = true;
                write(tx, Record::Batch(batch))?;
            } else if !needed_parents.contains(batch.draft.id.as_str()) {
                remove(tx, &batch.draft.id)?;
            }
        }
    }
    compact_entries(tx, at)?;
    tx.execute(
        "DELETE FROM learning_records WHERE kind='denial' AND updated_at<?1",
        [at],
    )?;
    tx.execute(
        "DELETE FROM learning_records WHERE id IN (
           SELECT id FROM (SELECT id,ROW_NUMBER() OVER (PARTITION BY target ORDER BY json_extract(body,'$.value.data.after.revision') DESC,id DESC) AS number
           FROM learning_records WHERE kind='change') WHERE number>?1
         )", [MAX_TARGET_CHANGES as i64],
    )?;
    tx.execute(
        "DELETE FROM learning_records WHERE id IN (
           SELECT id FROM (SELECT id,ROW_NUMBER() OVER (ORDER BY updated_at DESC,rowid DESC) AS number,
           SUM(bytes) OVER (ORDER BY updated_at DESC,rowid DESC) AS total_bytes
           FROM learning_records WHERE kind='change') WHERE (number>?1 OR total_bytes>?2)
         )",
        params![MAX_CHANGES as i64, MAX_CHANGE_BYTES as i64],
    )?;
    let held = records(tx, "batch", MAX_CHANGES + MAX_BATCHES + 1)?
        .into_iter()
        .filter_map(|record| match record {
            Record::Batch(batch) => Some(batch),
            _ => None,
        })
        .collect::<Vec<_>>();
    for batch in completed_overflow(&held, None)? {
        deny(tx, &batch.draft.id, at)?;
        remove(tx, &batch.draft.id)?;
    }
    let pending_sources = records(tx, "batch", MAX_STORED_BATCHES)?
        .into_iter()
        .filter_map(|record| match record {
            Record::Batch(batch) if batch.unfinished() => Some(batch),
            _ => None,
        })
        .flat_map(|batch| {
            batch
                .draft
                .evidence
                .into_iter()
                .map(|evidence| evidence.source_id())
        })
        .collect::<BTreeSet<_>>();
    tx.execute(
        "DELETE FROM learning_records WHERE kind='evidence' AND substr(id,10) NOT IN (
           SELECT refs.value FROM learning_records entry,json_each(entry.body,'$.value.data.value.evidence_ids') refs WHERE entry.kind='entry'
           UNION SELECT refs.value FROM learning_records change,json_each(change.body,'$.value.data.before.value.evidence_ids') refs WHERE change.kind='change'
           UNION SELECT refs.value FROM learning_records change,json_each(change.body,'$.value.data.after.value.evidence_ids') refs WHERE change.kind='change'
           UNION SELECT refs.value FROM learning_records evidence,json_each(evidence.body,'$.value.data.source.sources') refs WHERE evidence.kind='evidence'
           UNION SELECT value FROM json_each(?1)
         )", [json(&pending_sources)?],
    )?;
    Ok(())
}

fn enforce_caps(conn: &Connection) -> Result<(), Error> {
    let blocks: u64 = conn.query_row("SELECT COALESCE(SUM(json_array_length(body,'$.value.data.blocks')),0) FROM learning_records WHERE kind='document_publication'", [], |row| row.get(0))?;
    if blocks > 8192 {
        return Err(Error::Capacity("publication_blocks"));
    }
    let rules: u64 = conn.query_row("SELECT COUNT(*) FROM learning_records WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind')='admin_rule'", [], |row|row.get(0))?;
    if rules > 256 {
        return Err(Error::Capacity("behavior_rules"));
    }
    for (kind, max_count, max_bytes) in [
        ("entry", MAX_ENTRIES, MAX_CONTENT_BYTES),
        ("evidence", MAX_EVIDENCE, MAX_EVIDENCE_BYTES),
        ("change", MAX_CHANGES, MAX_CHANGE_BYTES),
        ("denial", MAX_DENIALS, MAX_DENIALS * 1024),
        ("fence", MAX_FENCES, MAX_FENCES * 1024),
        ("deletion", MAX_FENCES, MAX_CHANGE_BYTES),
        ("clear_head", MAX_FENCES, 128 * 1024),
        ("budget", 1, knowledge::MAX_DOC_BYTES),
        ("batch", MAX_STORED_BATCHES, MAX_STORED_BATCH_BYTES),
        ("lifecycle", 1, 4096),
        ("retired", 4096, 16 * 1024 * 1024),
        ("operation", 128, 1024 * 1024),
        ("document_publication", 1024, 8 * 1024 * 1024),
        ("plugin_registry", 1, crate::notify::assistant_plugins::MAX_REGISTRY_BYTES),
        ("plugin_source", crate::notify::assistant_plugins::MAX_SOURCE_RECORDS, crate::notify::assistant_plugins::MAX_SOURCE_BYTES),
        ("plugin_artwork", 4096, crate::notify::assistant_plugins::MAX_ARTWORK_BYTES),
        ("character_design", 1024, crate::notify::assistant_plugins::MAX_DESIGN_BYTES),
        ("design_default", 256, 256 * 1024),
    ] {
        let (count, bytes): (u64, u64) = conn.query_row(
            "SELECT COUNT(*),COALESCE(SUM(bytes),0) FROM learning_records WHERE kind=?1",
            [kind],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if count > max_count as u64 || bytes > max_bytes as u64 {
            return Err(Error::Capacity(kind));
        }
    }
    let max_topic: u64 = conn.query_row(
        "SELECT COALESCE(MAX(total),0) FROM (SELECT COUNT(*) AS total FROM learning_records WHERE kind='entry' GROUP BY topic)",
        [], |row| row.get(0),
    )?;
    if max_topic > MAX_TOPIC_ENTRIES as u64 {
        return Err(Error::Capacity("topic_entries"));
    }
    Ok(())
}

pub(crate) fn restore(
    tx: &Transaction<'_>,
    meta: &knowledge::DocMeta,
    body: &str,
    digest: &str,
) -> Result<(), Error> {
    let record = decode(body)?;
    if meta.id != format!("learning_{}", record.key())
        || meta.bytes != body.len() as u64
        || meta.kind != knowledge::DocKind::Learning
        || meta.revision != record.revision()
        || meta.updated_at != record.at()
        || meta.created_at != record.at()
        || !meta.title.is_empty()
        || !meta.filename.is_empty()
        || meta.scope != knowledge::Scope::local_ids(Vec::new())
        || meta.chunk_count != 0
        || !meta.source_pack.is_empty()
        || !meta.source_path.is_empty()
        || !meta.pack_version.is_empty()
        || knowledge::replication::document_digest(&json(meta)?, body) != digest
    {
        return Err(Error::Invalid("record_metadata"));
    }
    validate_record(&record)?;
    store_record(tx, meta, body, digest, &record)
}

fn validate_entry(entry: &Entry) -> Result<(), Error> {
    validate_value(&entry.value)?;
    if !valid_id(&entry.id)
        || entry.value.kind == Kind::CharacterProfile && entry.id != entry.value.identity()
        || !entry.id.starts_with("le_")
        || entry.revision == 0
        || entry.revision > i64::MAX as u64
        || !valid_id(&entry.change_id)
        || (!entry.batch_id.is_empty() && !valid_id(&entry.batch_id))
        || entry.created_at > entry.updated_at
        || entry.updated_at > i64::MAX as u64
    {
        return Err(Error::Invalid("entry_metadata"));
    }
    Ok(())
}

fn validate_record(record: &Record) -> Result<(), Error> {
    match record {
        Record::Entry(entry) => {
            validate_entry(entry)?;
        }
        Record::Evidence(evidence) => {
            validate_evidence(evidence)?;
            if evidence.id != evidence.source_id() {
                return Err(Error::Invalid("evidence_identity"));
            }
        }
        Record::Change(change) => {
            validate_entry(&change.after)?;
            if let Some(before) = &change.before {
                validate_entry(before)?;
            }
            if change.id != change.after.change_id
                || change.target_id != change.after.id
                || change.before.as_ref().is_some_and(|before| {
                    before.id != change.target_id || before.revision >= change.after.revision
                })
                || change.at != change.after.updated_at
            {
                return Err(Error::Invalid("change"));
            }
            if !change.revert_fields.is_empty()
                && (change.before.is_none()
                    || change.reverts.is_none()
                    || !matches!(
                        change.after.value.kind,
                        Kind::Knowledge | Kind::Glossary | Kind::Style
                    )
                    || !change
                        .revert_fields
                        .windows(2)
                        .all(|fields| fields[0] < fields[1]))
            {
                return Err(Error::Invalid("revert_fields"));
            }
        }
        Record::Batch(batch) => {
            validate_batch(&batch.draft)?;
            if batch.revision == 0 || batch.results.len() != batch.draft.candidates.len()
                || batch.complete() != batch.finished_at.is_some()
                || batch.results.iter().any(|result| matches!(result, StepResult::Rejected { reason } if reason.len() > 128))
            { return Err(Error::Invalid("batch_results")); }
        }
        Record::Fence {
            domain,
            generation,
            at,
        } => {
            if !valid_domain(domain)
                || *generation == 0
                || *generation > i64::MAX as u64
                || *at > i64::MAX as u64
            {
                return Err(Error::Invalid("fence"));
            }
        }
        Record::Denial { id, until } => {
            if !valid_id(id) || *until > i64::MAX as u64 {
                return Err(Error::Invalid("denial"));
            }
        }
        Record::Budget(attempts) => {
            if attempts.len() > MAX_BUDGET_EVENTS
                || attempts
                    .iter()
                    .any(|attempt| !valid_id(&attempt.source) || attempt.at > i64::MAX as u64)
            {
                return Err(Error::Invalid("budget"));
            }
        }
        Record::Deletion(deletion) => validate_deletion(deletion)?,
        Record::ClearHead(head) => validate_clear_head(head)?,
        Record::Lifecycle(state) => lifecycle::validate_state(state)?,
        Record::Retired(retired) => lifecycle::validate_retired(retired)?,
        Record::Operation(receipt) => lifecycle::validate_receipt(receipt)?,
        Record::DocumentPublication(publication) => publication.validate().map_err(Error::from)?,
        Record::Plugin(record) => crate::notify::assistant_plugins::validate_record(record)?,
    }
    Ok(())
}

pub(crate) fn validate_replica(conn: &Connection) -> Result<(), Error> {
    enforce_caps(conn)?;
    super::super::characters::profiles::validate_inventory_in(conn)?;
    lifecycle::validate_inventory(conn)?;
    crate::notify::assistant_plugins::validate_inventory_in(conn)?;
    knowledge::lineage::validate_corpus(conn)?;
    let mut statement = conn.prepare("SELECT body FROM learning_records")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    let mut batches = Vec::new();
    for row in rows {
        let record = decode(&row?)?;
        validate_record(&record)?;
        if let Record::Evidence(evidence) = &record {
            validate_graph(conn, evidence, &mut BTreeSet::new())?;
        }
        if let Record::ClearHead(head) = &record {
            let Some(Record::Deletion(deletion)) = load(conn, &head.deletion_id)? else {
                return Err(Error::Invalid("clear_head_dependency"));
            };
            if deletion.domain != head.domain
                || deletion.memory_generation != head.memory_generation
            {
                return Err(Error::Invalid("clear_head_dependency"));
            }
        }
        let entries = match &record {
            Record::Entry(entry) => vec![entry],
            Record::Change(change) => change
                .before
                .iter()
                .chain(std::iter::once(&change.after))
                .collect(),
            Record::Batch(batch) => {
                batches.push(batch.clone());
                Vec::new()
            }
            _ => Vec::new(),
        };
        for entry in entries {
            for id in &entry.value.evidence_ids {
                if !matches!(load(conn, id)?, Some(Record::Evidence(_)))
                    && !lifecycle::retired_in(conn, &entry.id)?.is_some_and(|retired| {
                        !retired.source_cut_complete && entry.revision <= retired.retired_revision
                    })
                {
                    return Err(Error::Invalid("evidence_dependency"));
                }
            }
        }
    }
    if workflow_count(&batches)? > MAX_BATCHES {
        return Err(Error::Capacity("pending_batches"));
    }
    Ok(())
}

fn validate_graph(
    conn: &Connection,
    evidence: &Evidence,
    visited: &mut BTreeSet<String>,
) -> Result<Option<Domain>, Error> {
    if visited.len() >= 64 || !visited.insert(evidence.id.clone()) {
        return Err(Error::Invalid("evidence_cycle"));
    }
    let mut domain = evidence.audience.domain().cloned();
    if let Source::Projection {
        sources, reviewed, ..
    } = &evidence.source
    {
        if *reviewed && (!evidence.public_topic || evidence.audience != Audience::Global)
            || !*reviewed && (evidence.public_topic || evidence.audience == Audience::Global)
        {
            return Err(Error::Invalid("projection_audience"));
        }
        for id in sources {
            let Some(Record::Evidence(dependency)) = load(conn, id)? else {
                return Err(Error::Invalid("evidence_dependency"));
            };
            if matches!(
                dependency.audience,
                Audience::Member { .. } | Audience::Conversation { .. }
            ) || matches!(dependency.source, Source::Knowledge { .. })
                && dependency.audience != Audience::Global
            {
                return Err(Error::Invalid("projection_private_dependency"));
            }
            if let Some(ancestor) = validate_graph(conn, &dependency, visited)? {
                if domain.as_ref().is_some_and(|domain| *domain != ancestor) {
                    return Err(Error::Invalid("projection_domain"));
                }
                domain = Some(ancestor);
            }
        }
    }
    visited.remove(&evidence.id);
    Ok(domain)
}
