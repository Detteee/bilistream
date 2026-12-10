//! Logical text replication. Pages are immutable for one complete-corpus digest.
//! The single staging inventory is private until every body and the full digest
//! agree. Only publication serializes with Store profile commits; network waits
//! and normal knowledge reads never hold that guard.
use std::io;
use std::sync::{Mutex, MutexGuard};

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{documents, DocMeta, Error, Scope, Store, MAX_DOC_BYTES};

pub(crate) const MAX_MANIFEST_BYTES: usize = 256 * 1024;
pub(crate) const MAX_BODY_BYTES: usize = MAX_DOC_BYTES * 6 + 8192;
const MAX_PAGE: usize = 128;
const MAX_META_BYTES: usize = 8192;
const MAX_DOCUMENTS: u64 = 16_384;
const MAX_CORPUS_BYTES: u64 = 1024 * 1024 * 1024;
const RECEIPT: &str = "replication_receipt_v1";
const REPLICA_ADOPTED: &str = "replication_adopted_v1";
static PUBLICATION: Mutex<()> = Mutex::new(());

/// Lock order: publication -> knowledge transaction (commit) -> Store transaction.
/// The Store worker must never acquire this guard. Callers run in spawn_blocking.
pub(crate) fn publication(_store: &Store) -> io::Result<MutexGuard<'static, ()>> {
    Ok(PUBLICATION.lock().unwrap_or_else(|poisoned| {
        // SQLite drops the interrupted transaction and the durable pending
        // profile prevents activation. Recovery must remain possible.
        PUBLICATION.clear_poison();
        tracing::warn!("检测到 Poisoned 锁，已强制恢复（知识同步发布）");
        poisoned.into_inner()
    }))
}

fn invalid(code: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, code)
}
fn stale() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "knowledge_receipt_changed")
}
fn sql(_: rusqlite::Error) -> io::Error {
    io::Error::other("knowledge_replication_io")
}
fn domain(error: Error) -> io::Error {
    match error {
        Error::Sync(error) => error,
        Error::Db(_) => io::Error::other("knowledge_replication_io"),
        _ => invalid("knowledge_copy_invalid"),
    }
}

pub(crate) fn valid_receipt(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}
fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub meta: DocMeta,
    pub digest: String,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManifestPage {
    pub receipt: String,
    pub after: Option<String>,
    pub entries: Vec<Entry>,
    pub complete: bool,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Body {
    pub receipt: String,
    pub id: String,
    pub digest: String,
    pub body: String,
}
impl std::fmt::Debug for ManifestPage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManifestPage")
            .field("entries", &self.entries.len())
            .field("complete", &self.complete)
            .finish_non_exhaustive()
    }
}
impl std::fmt::Debug for Body {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Body")
            .field("bytes", &self.body.len())
            .finish_non_exhaustive()
    }
}

pub(super) fn initialize_schema(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS knowledge_digests (
           doc_id TEXT PRIMARY KEY REFERENCES docs(id) ON DELETE CASCADE,
           digest TEXT NOT NULL, meta_json TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS knowledge_transfer (
           singleton INTEGER PRIMARY KEY CHECK(singleton=1), receipt TEXT NOT NULL,
           last_id TEXT, complete INTEGER NOT NULL DEFAULT 0,
           doc_count INTEGER NOT NULL DEFAULT 0, total_bytes INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS knowledge_staging (
           id TEXT PRIMARY KEY, digest TEXT NOT NULL, meta_json TEXT NOT NULL, body TEXT
         );",
    )
    .map_err(Error::Db)
}

fn held_receipt(conn: &Connection) -> io::Result<Option<String>> {
    conn.query_row(
        "SELECT value FROM knowledge_meta WHERE name=?1",
        [RECEIPT],
        |row| row.get(0),
    )
    .optional()
    .map_err(sql)
}

fn seal_bootstrap(tx: &Transaction<'_>) -> io::Result<()> {
    // This local marker is deliberately outside the replicated inventory. An
    // adopted default-only corpus must never regain fresh-install privileges.
    tx.execute(
        "INSERT OR IGNORE INTO knowledge_meta(name,value) VALUES (?1,'1')",
        [REPLICA_ADOPTED],
    )
    .map_err(sql)?;
    Ok(())
}

/// A one-time streaming backfill for existing corpora. Subsequent reads look up
/// one marker; document bodies are hashed only when that document changes.
pub(super) fn initialize(conn: &mut Connection) -> Result<(), Error> {
    if held_receipt(conn).map_err(Error::Sync)?.is_some() {
        return Ok(());
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(Error::Db)?;
    if held_receipt(&tx).map_err(Error::Sync)?.is_some() {
        return Ok(());
    }
    let mut after = String::new();
    loop {
        let id: Option<String> = tx
            .query_row(
                "SELECT id FROM docs WHERE id>?1 ORDER BY id LIMIT 1",
                [&after],
                |row| row.get(0),
            )
            .optional()
            .map_err(Error::Db)?;
        let Some(id) = id else { break };
        let document = documents::read(&tx, &id)?.ok_or(Error::NotFound)?;
        record_document(&tx, &document.meta, &document.body)?;
        after = id;
    }
    refresh_receipt(&tx)?;
    tx.commit().map_err(Error::Db)
}

pub(crate) fn document_digest(meta_json: &str, body: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(b"bilistream/knowledge/document/v1\0");
    hash.update((meta_json.len() as u64).to_be_bytes());
    hash.update(meta_json.as_bytes());
    hash.update(body.as_bytes());
    format!("{:x}", hash.finalize())
}

pub(super) fn record_document(
    tx: &Transaction<'_>,
    meta: &DocMeta,
    body: &str,
) -> Result<(), Error> {
    let raw = serde_json::to_string(meta).map_err(|_| Error::BadScope)?;
    tx.execute(
        "INSERT INTO knowledge_digests(doc_id,digest,meta_json) VALUES (?1,?2,?3)
        ON CONFLICT(doc_id) DO UPDATE SET digest=excluded.digest,meta_json=excluded.meta_json",
        params![meta.id, document_digest(&raw, body), raw],
    )
    .map_err(Error::Db)?;
    tx.execute("DELETE FROM knowledge_meta WHERE name=?1", [RECEIPT])
        .map_err(Error::Db)?;
    Ok(())
}

fn inventory_digest(conn: &Connection, staged: bool) -> io::Result<String> {
    let query = if staged {
        "SELECT id,digest FROM knowledge_staging ORDER BY id"
    } else {
        "SELECT doc_id,digest FROM knowledge_digests UNION ALL SELECT id,digest FROM plugin_inventory UNION ALL SELECT id,digest FROM assistant_operation_inventory UNION ALL SELECT id,digest FROM assistant_rule_inventory UNION ALL SELECT id,digest FROM learned_inventory UNION ALL SELECT id,digest FROM publication_inventory UNION ALL SELECT id,digest FROM character_inventory UNION ALL SELECT id,digest FROM learning_run_inventory ORDER BY 1"
    };
    query_digest(conn, query)
}

fn query_digest(conn: &Connection, query: &str) -> io::Result<String> {
    let mut stmt = conn.prepare(query).map_err(sql)?;
    let mut rows = stmt.query([]).map_err(sql)?;
    let mut hash = Sha256::new();
    hash.update(b"bilistream/knowledge/corpus/v1\0");
    while let Some(row) = rows.next().map_err(sql)? {
        let id: String = row.get(0).map_err(sql)?;
        let digest: String = row.get(1).map_err(sql)?;
        hash.update((id.len() as u64).to_be_bytes());
        hash.update(id.as_bytes());
        hash.update(digest.as_bytes());
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub(crate) fn refresh_receipt(tx: &Transaction<'_>) -> Result<String, Error> {
    let (count, bytes): (u64, u64) = tx.query_row(
        "SELECT COUNT(*),COALESCE(SUM(bytes),0) FROM (SELECT bytes FROM docs UNION ALL SELECT bytes FROM plugin_inventory UNION ALL SELECT bytes FROM assistant_operation_inventory UNION ALL SELECT bytes FROM assistant_rule_inventory UNION ALL SELECT bytes FROM learned_inventory UNION ALL SELECT bytes FROM publication_inventory UNION ALL SELECT bytes FROM character_inventory UNION ALL SELECT bytes FROM learning_run_inventory)", [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    ).map_err(Error::Db)?;
    if count > MAX_DOCUMENTS || bytes > MAX_CORPUS_BYTES {
        return Err(Error::Sync(invalid("knowledge_corpus_too_large")));
    }
    let receipt = inventory_digest(tx, false).map_err(Error::Sync)?;
    tx.execute(
        "INSERT INTO knowledge_meta(name,value) VALUES (?1,?2)
        ON CONFLICT(name) DO UPDATE SET value=excluded.value",
        params![RECEIPT, receipt],
    )
    .map_err(Error::Db)?;
    Ok(receipt)
}

pub(crate) fn receipt(store: &Store) -> io::Result<String> {
    let conn = super::read(store).map_err(domain)?;
    let held = held_receipt(&conn)?.ok_or_else(|| invalid("knowledge_receipt_missing"))?;
    if !valid_receipt(&held) {
        return Err(invalid("knowledge_receipt_invalid"));
    }
    Ok(held)
}

#[cfg(test)]
pub(crate) fn documents_stamp(store: &Store) -> io::Result<String> {
    documents_stamp_in(&super::read(store).map_err(domain)?)
}

#[cfg(test)]
pub(crate) fn documents_stamp_in(conn: &Connection) -> io::Result<String> {
    query_digest(
        conn,
        "SELECT doc_id,digest FROM knowledge_digests ORDER BY doc_id",
    )
}

/// Every durable document mutation uses this path, including tool and pack writes.
/// The pending profile commits first. A Store failure after the KB commit is a
/// saved-but-pending result, never a claim that both databases rolled back.
#[cfg(test)]
pub(crate) fn edit<T>(
    store: &Store,
    change: impl FnOnce(&Transaction<'_>) -> Result<T, Error>,
) -> Result<T, Error> {
    edit_with(store, change)
}

#[cfg(test)]
pub(crate) fn edit_with<T, Failure: From<Error>>(
    store: &Store,
    change: impl FnOnce(&Transaction<'_>) -> Result<T, Failure>,
) -> Result<T, Failure> {
    edit_internal(store, EditKind::Content, &|| true, change)
}

pub(crate) fn edit_with_guarded<T, Failure: From<Error>>(
    store: &Store,
    current: &dyn Fn() -> bool,
    change: impl FnOnce(&Transaction<'_>) -> Result<T, Failure>,
) -> Result<T, Failure> {
    edit_internal(store, EditKind::Content, current, change)
}

pub(crate) fn edit_accounting_with<T, Failure: From<Error>>(
    store: &Store,
    change: impl FnOnce(&Transaction<'_>) -> Result<T, Failure>,
) -> Result<T, Failure> {
    edit_internal(store, EditKind::Accounting, &|| true, change)
}

pub(crate) fn edit_audit_with_guarded<T, Failure: From<Error>>(
    store: &Store,
    current: &dyn Fn() -> bool,
    change: impl FnOnce(&Transaction<'_>) -> Result<T, Failure>,
) -> Result<T, Failure> {
    edit_internal(store, EditKind::Audit, current, change)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum EditKind {
    Content,
    Accounting,
    Audit,
}

fn edit_internal<T, Failure: From<Error>>(
    store: &Store,
    kind: EditKind,
    current: &dyn Fn() -> bool,
    change: impl FnOnce(&Transaction<'_>) -> Result<T, Failure>,
) -> Result<T, Failure> {
    let _guard = publication(store).map_err(Error::Sync)?;
    let check = || {
        if current() {
            Ok(())
        } else {
            Err(Error::Revoked)
        }
    };
    check()?;
    let mut conn = super::open(store)?;
    let old = held_receipt(&conn)
        .map_err(Error::Sync)?
        .ok_or_else(|| Error::Sync(invalid("knowledge_receipt_missing")))?;
    if kind != EditKind::Content {
        crate::notify::bot_profile::check_accounting_edit(store, &old).map_err(Error::Sync)?;
    } else {
        crate::notify::bot_profile::begin_text_edit(store, &old).map_err(Error::Sync)?;
    }
    let result = (|| {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(Error::Db)?;
        let semantic_query = match kind {
            EditKind::Audit => "SELECT doc_id,digest FROM knowledge_digests UNION ALL SELECT id,digest FROM plugin_inventory UNION ALL SELECT id,digest FROM assistant_rule_inventory UNION ALL SELECT id,digest FROM learned_inventory UNION ALL SELECT id,digest FROM publication_inventory UNION ALL SELECT id,digest FROM character_inventory UNION ALL SELECT id,digest FROM learning_run_inventory ORDER BY 1",
            _ => "SELECT doc_id,digest FROM knowledge_digests UNION ALL SELECT id,digest FROM plugin_inventory UNION ALL SELECT id,digest FROM assistant_operation_inventory UNION ALL SELECT id,digest FROM assistant_rule_inventory UNION ALL SELECT id,digest FROM learned_inventory UNION ALL SELECT id,digest FROM publication_inventory UNION ALL SELECT id,digest FROM character_inventory ORDER BY 1",
        };
        let before = (kind != EditKind::Content)
            .then(|| query_digest(&tx, semantic_query))
            .transpose()
            .map_err(Error::Sync)?;
        let audit = (kind == EditKind::Audit)
            .then(|| crate::notify::assistant_operations::baseline_in(&tx, false))
            .transpose()
            .map_err(|_| Error::Sync(invalid("audit_snapshot_invalid")))?;
        check()?;
        let value = change(&tx)?;
        if before
            .is_some_and(|before| query_digest(&tx, semantic_query).ok().as_ref() != Some(&before))
        {
            return Err(Failure::from(Error::Sync(invalid(
                "accounting_content_changed",
            ))));
        }
        if let Some(audit) = audit {
            crate::notify::assistant_operations::validate_transition_in(&tx, &audit)
                .map_err(|_| Error::Sync(invalid("audit_content_changed")))?;
        }
        let next = refresh_receipt(&tx)?;
        check()?;
        tx.commit().map_err(Error::Db)?;
        Ok((value, next))
    })();
    match result {
        Ok((value, next)) => {
            crate::notify::bot_profile::publish_text(store, &next)
                .map_err(|_| Error::PublicationPending)?;
            Ok(value)
        }
        Err(error) => {
            // A failed commit can be ambiguous. Clear pending only if a fresh
            // committed read proves that the old corpus is still authoritative.
            if held_receipt(&conn).ok().flatten().as_ref() == Some(&old) {
                let _ = crate::notify::bot_profile::publish_text(store, &old);
            }
            Err(error)
        }
    }
}

fn expect_receipt(conn: &Connection, expected: &str) -> io::Result<()> {
    if !valid_receipt(expected) {
        return Err(invalid("knowledge_receipt_invalid"));
    }
    if held_receipt(conn)?.as_deref() != Some(expected) {
        return Err(stale());
    }
    Ok(())
}

fn validate_entry(entry: &Entry) -> io::Result<String> {
    let meta = &entry.meta;
    let internal_prefix = match meta.kind {
        super::DocKind::Learning => return Err(invalid("knowledge_kind_unsupported")),
        super::DocKind::Plugin => Some("plugin_"),
        super::DocKind::Operation => Some("operations_"),
        super::DocKind::Rule => Some("rules_"),
        super::DocKind::Learned => Some("learned_"),
        super::DocKind::LearningRun => Some("learning_run_"),
        super::DocKind::Character => Some("character_"),
        super::DocKind::Publication => Some("publication_"),
        _ => None,
    };
    if !valid_id(&meta.id)
        || !valid_receipt(&entry.digest)
        || meta.bytes == 0
        || meta.bytes > MAX_DOC_BYTES as u64
        || meta.revision == 0
        || meta.revision > i64::MAX as u64
        || meta.created_at > i64::MAX as u64
        || meta.updated_at > i64::MAX as u64
        || (internal_prefix.is_none() && !super::extension_ok(&meta.filename))
        || (internal_prefix.is_some_and(|prefix| !meta.id.starts_with(prefix)))
        || (internal_prefix.is_some()
            && (!meta.title.is_empty()
                || !meta.filename.is_empty()
                || meta.scope != Scope::local_ids(Vec::new())
                || meta.chunk_count != 0
                || !meta.source_pack.is_empty()
                || !meta.source_path.is_empty()
                || !meta.pack_version.is_empty()
                || meta.publication.is_some()))
        || (internal_prefix.is_none()
            && (meta.id.starts_with("learning_")
                || meta.id.starts_with("plugin_")
                || meta.id.starts_with("operations_")
                || meta.id.starts_with("rules_")
                || meta.id.starts_with("learned_")
                || meta.id.starts_with("character_")
                || meta.id.starts_with("publication_")))
        || matches!(&meta.scope, Scope::Local { local_ids } if local_ids.contains(&0))
    {
        return Err(invalid("knowledge_manifest_invalid"));
    }
    let raw = serde_json::to_string(meta).map_err(|_| invalid("knowledge_manifest_invalid"))?;
    if raw.len() > MAX_META_BYTES {
        return Err(invalid("knowledge_metadata_too_large"));
    }
    Ok(raw)
}

pub(crate) fn manifest(
    store: &Store,
    expected: &str,
    after: Option<&str>,
) -> io::Result<ManifestPage> {
    if after.is_some_and(|id| !valid_id(id)) {
        return Err(invalid("knowledge_cursor_invalid"));
    }
    let mut conn = super::read(store).map_err(domain)?;
    let tx = conn.transaction().map_err(sql)?;
    expect_receipt(&tx, expected)?;
    let (count, bytes): (u64, u64) = tx
        .query_row(
            "SELECT COUNT(*),COALESCE(SUM(bytes),0) FROM (SELECT bytes FROM docs UNION ALL SELECT bytes FROM plugin_inventory UNION ALL SELECT bytes FROM assistant_operation_inventory UNION ALL SELECT bytes FROM assistant_rule_inventory UNION ALL SELECT bytes FROM learned_inventory UNION ALL SELECT bytes FROM publication_inventory UNION ALL SELECT bytes FROM character_inventory UNION ALL SELECT bytes FROM learning_run_inventory)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(sql)?;
    if count > MAX_DOCUMENTS || bytes > MAX_CORPUS_BYTES {
        return Err(invalid("knowledge_corpus_too_large"));
    }
    let mut page = ManifestPage {
        receipt: expected.into(),
        after: after.map(str::to_string),
        entries: Vec::new(),
        complete: true,
    };
    let mut stmt = tx.prepare("SELECT meta_json,digest FROM (SELECT doc_id AS id,meta_json,digest FROM knowledge_digests UNION ALL SELECT id,meta_json,digest FROM plugin_inventory UNION ALL SELECT id,meta_json,digest FROM assistant_operation_inventory UNION ALL SELECT id,meta_json,digest FROM assistant_rule_inventory UNION ALL SELECT id,meta_json,digest FROM learned_inventory UNION ALL SELECT id,meta_json,digest FROM publication_inventory UNION ALL SELECT id,meta_json,digest FROM character_inventory UNION ALL SELECT id,meta_json,digest FROM learning_run_inventory) WHERE id>?1 ORDER BY id LIMIT ?2").map_err(sql)?;
    let mut rows = stmt
        .query(params![after.unwrap_or_default(), (MAX_PAGE + 1) as i64])
        .map_err(sql)?;
    // Start with the exact serialized empty envelope, then count array commas.
    let mut used = serde_json::to_vec(&page)
        .map_err(|_| invalid("knowledge_manifest_invalid"))?
        .len();
    while let Some(row) = rows.next().map_err(sql)? {
        let raw: String = row.get(0).map_err(sql)?;
        if raw.len() > MAX_META_BYTES {
            return Err(invalid("knowledge_metadata_too_large"));
        }
        let entry = Entry {
            meta: serde_json::from_str(&raw).map_err(|_| invalid("knowledge_manifest_invalid"))?,
            digest: row.get(1).map_err(sql)?,
        };
        validate_entry(&entry)?;
        let cost = serde_json::to_vec(&entry)
            .map_err(|_| invalid("knowledge_manifest_invalid"))?
            .len()
            + usize::from(!page.entries.is_empty());
        if page.entries.len() == MAX_PAGE || used + cost + 1 > MAX_MANIFEST_BYTES {
            page.complete = false;
            break;
        }
        used += cost;
        page.entries.push(entry);
    }
    Ok(page)
}

pub(crate) fn body(store: &Store, expected: &str, id: &str) -> io::Result<Body> {
    if !valid_id(id) {
        return Err(invalid("knowledge_document_invalid"));
    }
    let mut conn = super::read(store).map_err(domain)?;
    let tx = conn.transaction().map_err(sql)?;
    expect_receipt(&tx, expected)?;
    let (digest, body): (String, String) = tx.query_row("SELECT h.digest,d.body FROM docs d JOIN knowledge_digests h ON h.doc_id=d.id WHERE d.id=?1 UNION ALL SELECT digest,body FROM plugin_inventory WHERE id=?1 UNION ALL SELECT digest,body FROM assistant_operation_inventory WHERE id=?1 UNION ALL SELECT digest,body FROM assistant_rule_inventory WHERE id=?1 UNION ALL SELECT digest,body FROM learned_inventory WHERE id=?1 UNION ALL SELECT digest,body FROM publication_inventory WHERE id=?1 UNION ALL SELECT digest,body FROM character_inventory WHERE id=?1 UNION ALL SELECT digest,body FROM learning_run_inventory WHERE id=?1", [id], |row| Ok((row.get(0)?, row.get(1)?))).optional().map_err(sql)?.ok_or_else(|| invalid("knowledge_document_missing"))?;
    if body.len() > MAX_DOC_BYTES {
        return Err(invalid("knowledge_body_too_large"));
    }
    Ok(Body {
        receipt: expected.into(),
        id: id.into(),
        digest,
        body,
    })
}

/// The authenticated profile receiver chooses the target explicitly. Late pages
/// never reset it. Retrying the same target retains already verified bodies.
pub(crate) fn begin(store: &Store, expected: &str) -> io::Result<()> {
    if !valid_receipt(expected) {
        return Err(invalid("knowledge_receipt_invalid"));
    }
    let mut conn = super::open(store).map_err(domain)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    let current: Option<String> = tx
        .query_row(
            "SELECT receipt FROM knowledge_transfer WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?;
    if current.as_deref() != Some(expected) {
        tx.execute("DELETE FROM knowledge_staging", [])
            .map_err(sql)?;
        tx.execute("INSERT INTO knowledge_transfer(singleton,receipt) VALUES (1,?1)
            ON CONFLICT(singleton) DO UPDATE SET receipt=excluded.receipt,last_id=NULL,complete=0,doc_count=0,total_bytes=0", [expected]).map_err(sql)?;
    }
    tx.commit().map_err(sql)
}

fn staged_receipt(conn: &Connection, expected: &str) -> io::Result<()> {
    let current: Option<String> = conn
        .query_row(
            "SELECT receipt FROM knowledge_transfer WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(sql)?;
    if current.as_deref() != Some(expected) {
        return Err(stale());
    }
    Ok(())
}

pub(crate) fn stage_manifest(store: &Store, page: &ManifestPage) -> io::Result<Vec<String>> {
    if !valid_receipt(&page.receipt)
        || page.entries.len() > MAX_PAGE
        || page.after.as_deref().is_some_and(|id| !valid_id(id))
        || (!page.complete && page.entries.is_empty())
        || serde_json::to_vec(page)
            .map_err(|_| invalid("knowledge_manifest_invalid"))?
            .len()
            > MAX_MANIFEST_BYTES
    {
        return Err(invalid("knowledge_manifest_invalid"));
    }
    let mut previous = page.after.as_deref().unwrap_or_default();
    let mut prepared = Vec::with_capacity(page.entries.len());
    for entry in &page.entries {
        if entry.meta.id.as_str() <= previous {
            return Err(invalid("knowledge_cursor_invalid"));
        }
        prepared.push(validate_entry(entry)?);
        previous = &entry.meta.id;
    }
    let mut conn = super::open(store).map_err(domain)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    staged_receipt(&tx, &page.receipt)?;
    let (cursor, complete, count, bytes): (Option<String>, bool, u64, u64) = tx.query_row("SELECT last_id,complete,doc_count,total_bytes FROM knowledge_transfer WHERE singleton=1", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))).map_err(sql)?;
    let replay = page.after != cursor;
    if replay
        && page.entries.last().is_none_or(|entry| {
            cursor
                .as_deref()
                .is_none_or(|held| entry.meta.id.as_str() > held)
        })
    {
        return Err(invalid("knowledge_cursor_invalid"));
    }
    if !replay && complete {
        // Retrying an empty final page (including the authoritative empty corpus)
        // is harmless; it must never manufacture completeness for a new target.
        if page.complete && page.entries.is_empty() {
            return Ok(Vec::new());
        }
        return Err(invalid("knowledge_inventory_complete"));
    }
    let mut total_count = count;
    let mut total_bytes = bytes;
    let mut missing = Vec::new();
    for (entry, raw) in page.entries.iter().zip(&prepared) {
        if replay {
            let matched: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM knowledge_staging WHERE id=?1 AND digest=?2 AND meta_json=?3)", params![entry.meta.id, entry.digest, raw], |row| row.get(0)).map_err(sql)?;
            if !matched {
                return Err(invalid("knowledge_manifest_mismatch"));
            }
        } else {
            total_count += 1;
            total_bytes += entry.meta.bytes;
            if total_count > MAX_DOCUMENTS || total_bytes > MAX_CORPUS_BYTES {
                return Err(invalid("knowledge_corpus_too_large"));
            }
            tx.execute("INSERT INTO knowledge_staging(id,digest,meta_json,body) VALUES (?1,?2,?3,
                (SELECT d.body FROM docs d JOIN knowledge_digests h ON h.doc_id=d.id WHERE d.id=?1 AND h.digest=?2 UNION ALL SELECT body FROM plugin_inventory WHERE id=?1 AND digest=?2 UNION ALL SELECT body FROM assistant_operation_inventory WHERE id=?1 AND digest=?2 UNION ALL SELECT body FROM assistant_rule_inventory WHERE id=?1 AND digest=?2 UNION ALL SELECT body FROM learned_inventory WHERE id=?1 AND digest=?2 UNION ALL SELECT body FROM publication_inventory WHERE id=?1 AND digest=?2 UNION ALL SELECT body FROM character_inventory WHERE id=?1 AND digest=?2 UNION ALL SELECT body FROM learning_run_inventory WHERE id=?1 AND digest=?2))", params![entry.meta.id, entry.digest, raw]).map_err(sql)?;
        }
        let needed: bool = tx
            .query_row(
                "SELECT body IS NULL FROM knowledge_staging WHERE id=?1",
                [&entry.meta.id],
                |row| row.get(0),
            )
            .map_err(sql)?;
        if needed {
            missing.push(entry.meta.id.clone());
        }
    }
    if !replay {
        if page.complete && inventory_digest(&tx, true)? != page.receipt {
            return Err(invalid("knowledge_inventory_mismatch"));
        }
        let last = page
            .entries
            .last()
            .map(|entry| entry.meta.id.as_str())
            .or(page.after.as_deref());
        tx.execute("UPDATE knowledge_transfer SET last_id=?1,complete=?2,doc_count=?3,total_bytes=?4 WHERE singleton=1", params![last, page.complete, total_count, total_bytes]).map_err(sql)?;
    }
    tx.commit().map_err(sql)?;
    Ok(missing)
}

pub(crate) fn stage_body(store: &Store, document: &Body) -> io::Result<()> {
    if !valid_receipt(&document.receipt)
        || !valid_receipt(&document.digest)
        || !valid_id(&document.id)
        || document.body.len() > MAX_DOC_BYTES
    {
        return Err(invalid("knowledge_body_invalid"));
    }
    let mut conn = super::open(store).map_err(domain)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    staged_receipt(&tx, &document.receipt)?;
    let (raw, digest): (String, String) = tx
        .query_row(
            "SELECT meta_json,digest FROM knowledge_staging WHERE id=?1",
            [&document.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()
        .map_err(sql)?
        .ok_or_else(|| invalid("knowledge_document_unlisted"))?;
    let meta: DocMeta =
        serde_json::from_str(&raw).map_err(|_| invalid("knowledge_manifest_invalid"))?;
    if meta.bytes != document.body.len() as u64
        || digest != document.digest
        || document_digest(&raw, &document.body) != digest
    {
        return Err(invalid("knowledge_body_mismatch"));
    }
    tx.execute(
        "UPDATE knowledge_staging SET body=?1 WHERE id=?2",
        params![document.body, document.id],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)
}

/// Publish the entire verified inventory in one knowledge transaction. The caller
/// then takes publication again, compares this receipt, and commits its pending
/// profile in Store. A crash in between leaves mismatched markers, hence not ready.
#[cfg(test)]
pub(crate) fn apply(store: &Store, expected: &str) -> io::Result<bool> {
    if !valid_receipt(expected) {
        return Err(invalid("knowledge_receipt_invalid"));
    }
    let _guard = publication(store)?;
    apply_locked(store, expected)
}

/// The notifier has already acquired publication and checked its pending
/// profile/membership. Keep that check and the corpus replacement indivisible.
pub(crate) fn apply_locked(store: &Store, expected: &str) -> io::Result<bool> {
    if !valid_receipt(expected) {
        return Err(invalid("knowledge_receipt_invalid"));
    }
    let mut conn = super::open(store).map_err(domain)?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sql)?;
    if held_receipt(&tx)?.as_deref() == Some(expected) {
        if staged_receipt(&tx, expected).is_ok() {
            seal_bootstrap(&tx)?;
            tx.execute("DELETE FROM knowledge_staging", [])
                .map_err(sql)?;
            tx.execute("DELETE FROM knowledge_transfer", [])
                .map_err(sql)?;
            tx.commit().map_err(sql)?;
        }
        return Ok(false);
    }
    staged_receipt(&tx, expected)?;
    let complete: bool = tx
        .query_row(
            "SELECT complete FROM knowledge_transfer WHERE singleton=1",
            [],
            |row| row.get(0),
        )
        .map_err(sql)?;
    let missing: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM knowledge_staging WHERE body IS NULL)",
            [],
            |row| row.get(0),
        )
        .map_err(sql)?;
    if !complete || missing {
        return Err(invalid("knowledge_transfer_incomplete"));
    }
    if inventory_digest(&tx, true)? != expected {
        return Err(invalid("knowledge_inventory_mismatch"));
    }
    let content_pristine: bool = tx.query_row("SELECT NOT EXISTS(SELECT 1 FROM docs UNION ALL SELECT 1 FROM assistant_rule_inventory UNION ALL SELECT 1 FROM learned_inventory UNION ALL SELECT 1 FROM assistant_operation_receipts UNION ALL SELECT 1 FROM publication_inventory UNION ALL SELECT 1 FROM knowledge_meta WHERE name=?1)",[REPLICA_ADOPTED],|row|row.get(0)).map_err(sql)?;
    let pristine = content_pristine
        && crate::notify::assistant_plugins::pristine_in(&tx)
            .map_err(|_| invalid("plugin_copy_invalid"))?
        && super::super::learner::storage::pristine_in(&tx)
            .map_err(|_| invalid("learning_run_copy_invalid"))?
        && super::super::characters::storage::pristine_in(&tx)
            .map_err(|_| invalid("character_copy_invalid"))?;
    let runs_before = super::super::learner::storage::baseline_in(&tx, pristine)
        .map_err(|_| invalid("learning_run_copy_invalid"))?;
    let characters_before = super::super::characters::storage::baseline_in(&tx, pristine)
        .map_err(|_| invalid("character_copy_invalid"))?;
    let operations_before = crate::notify::assistant_operations::baseline_in(&tx, pristine)
        .map_err(|_| invalid("operation_copy_invalid"))?;
    let rules_before = crate::notify::assistant_rules::baseline_in(&tx)
        .map_err(|_| invalid("rule_copy_invalid"))?;
    let plugins_before = crate::notify::assistant_plugins::baseline_in(&tx, pristine)
        .map_err(|_| invalid("plugin_copy_invalid"))?;
    super::super::learner::storage::adopt_pristine_in(&tx, &runs_before)
        .map_err(|_| invalid("learning_run_copy_invalid"))?;
    super::super::characters::storage::adopt_pristine_in(&tx, &characters_before)
        .map_err(|_| invalid("character_copy_invalid"))?;
    crate::notify::assistant_plugins::adopt_pristine_in(&tx, &plugins_before)
        .map_err(|_| invalid("plugin_copy_invalid"))?;
    // Domain bodies precede authored documents so provenance validation observes
    // the same staged corpus. Each closed domain restores its own typed rows.
    for kind in [
        "operation",
        "plugin",
        "rule",
        "learned",
        "learning_run",
        "character",
        "publication",
        "document",
    ] {
        if kind == "learned" {
            super::super::learned::restore_sources_in(&tx)
                .map_err(|_| invalid("learned_source_copy_invalid"))?;
        }
        let mut cursor = String::new();
        loop {
            let row: Option<(String, String, String, String)> = tx.query_row("SELECT id,meta_json,digest,body FROM knowledge_staging WHERE id>?1 AND CASE WHEN json_extract(meta_json,'$.kind') IN ('plugin','operation','rule','learned','learning_run','character','publication') THEN json_extract(meta_json,'$.kind') ELSE 'document' END=?2 ORDER BY id LIMIT 1", params![cursor, kind], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))).optional().map_err(sql)?;
            let Some((id, raw, digest, body)) = row else {
                break;
            };
            let meta: DocMeta =
                serde_json::from_str(&raw).map_err(|_| invalid("knowledge_manifest_invalid"))?;
            if document_digest(&raw, &body) != digest {
                return Err(invalid("knowledge_body_mismatch"));
            }
            let unchanged: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM knowledge_digests WHERE doc_id=?1 AND digest=?2 UNION ALL SELECT 1 FROM plugin_inventory WHERE id=?1 AND digest=?2 UNION ALL SELECT 1 FROM assistant_operation_inventory WHERE id=?1 AND digest=?2 UNION ALL SELECT 1 FROM assistant_rule_inventory WHERE id=?1 AND digest=?2 UNION ALL SELECT 1 FROM learned_inventory WHERE id=?1 AND digest=?2 UNION ALL SELECT 1 FROM publication_inventory WHERE id=?1 AND digest=?2 UNION ALL SELECT 1 FROM character_inventory WHERE id=?1 AND digest=?2 UNION ALL SELECT 1 FROM learning_run_inventory WHERE id=?1 AND digest=?2)",
                params![id, digest],
                |row| row.get(0),
            )
            .map_err(sql)?;
            if !unchanged {
                if meta.kind == super::DocKind::Operation {
                    crate::notify::assistant_operations::restore_in(&tx, &meta, &body, &digest)
                        .map_err(|_| invalid("operation_copy_invalid"))?;
                } else if meta.kind == super::DocKind::Rule {
                    crate::notify::assistant_rules::restore_in(&tx, &meta, &body, &digest)
                        .map_err(|_| invalid("rule_copy_invalid"))?;
                } else if meta.kind == super::DocKind::Learned {
                    super::super::learned::restore_in(&tx, &meta, &body, &digest)
                        .map_err(|_| invalid("learned_copy_invalid"))?;
                } else if meta.kind == super::DocKind::LearningRun {
                    super::super::learner::storage::restore_in(&tx, &meta, &body, &digest)
                        .map_err(|_| invalid("learning_run_copy_invalid"))?;
                } else if meta.kind == super::DocKind::Character {
                    super::super::characters::storage::restore_in(&tx, &meta, &body, &digest)
                        .map_err(|_| invalid("character_copy_invalid"))?;
                } else if meta.kind == super::DocKind::Publication {
                    super::publication::restore_in(&tx, &meta, &body, &digest)
                        .map_err(|_| invalid("publication_copy_invalid"))?;
                } else if meta.kind == super::DocKind::Plugin {
                    crate::notify::assistant_plugins::restore_in(&tx, &meta, &body, &digest)
                        .map_err(|_| invalid("plugin_copy_invalid"))?;
                } else {
                    documents::restore(&tx, &meta, &body).map_err(domain)?;
                }
            }
            cursor = id;
        }
        if kind == "operation" {
            crate::notify::assistant_operations::retain_staged_in(&tx)
                .map_err(|_| invalid("operation_copy_invalid"))?;
        } else if kind == "rule" {
            crate::notify::assistant_rules::retain_staged_in(&tx)
                .map_err(|_| invalid("rule_copy_invalid"))?;
        } else if kind == "learned" {
            super::super::learned::retain_staged_in(&tx)
                .map_err(|_| invalid("learned_copy_invalid"))?;
        } else if kind == "learning_run" {
            super::super::learner::storage::retain_staged_in(&tx)
                .map_err(|_| invalid("learning_run_copy_invalid"))?;
        } else if kind == "character" {
            super::super::characters::storage::retain_staged_in(&tx)
                .map_err(|_| invalid("character_copy_invalid"))?;
        } else if kind == "publication" {
            super::publication::retain_staged_in(&tx)
                .map_err(|_| invalid("publication_copy_invalid"))?;
        } else if kind == "plugin" {
            crate::notify::assistant_plugins::retain_staged_in(&tx)
                .map_err(|_| invalid("plugin_copy_invalid"))?;
        }
    }
    tx.execute(
        "DELETE FROM chunks_fts WHERE doc_id NOT IN (SELECT id FROM knowledge_staging)",
        [],
    )
    .map_err(sql)?;
    tx.execute(
        "DELETE FROM docs WHERE id NOT IN (SELECT id FROM knowledge_staging)",
        [],
    )
    .map_err(sql)?;
    crate::notify::assistant_operations::validate_transition_in(&tx, &operations_before)
        .map_err(|_| invalid("operation_copy_downgrade"))?;
    crate::notify::assistant_rules::validate_transition_in(&tx, &rules_before)
        .map_err(|_| invalid("rule_copy_downgrade"))?;
    crate::notify::assistant_plugins::validate_transition_in(&tx, &plugins_before)
        .map_err(|_| invalid("plugin_copy_downgrade"))?;
    super::super::learned::validate_inventory_in(&tx)
        .map_err(|_| invalid("learned_copy_invalid"))?;
    super::super::learner::storage::validate_inventory_in(&tx)
        .map_err(|_| invalid("learning_run_copy_invalid"))?;
    super::super::characters::storage::validate_inventory_in(&tx)
        .map_err(|_| invalid("character_copy_invalid"))?;
    super::publication::validate_inventory_in(&tx)
        .map_err(|_| invalid("publication_copy_invalid"))?;
    super::super::learner::storage::validate_transition_in(&tx, &runs_before)
        .map_err(|_| invalid("learning_run_copy_downgrade"))?;
    super::super::characters::storage::validate_transition_in(&tx, &characters_before)
        .map_err(|_| invalid("character_copy_downgrade"))?;
    let published = refresh_receipt(&tx).map_err(domain)?;
    if published != expected {
        return Err(invalid("knowledge_inventory_mismatch"));
    }
    seal_bootstrap(&tx)?;
    tx.execute("DELETE FROM knowledge_staging", [])
        .map_err(sql)?;
    tx.execute("DELETE FROM knowledge_transfer", [])
        .map_err(sql)?;
    tx.commit().map_err(sql)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::super::{
        create_document, delete, get_document, save_document, DocDraft, DocKind, PackMeta,
        SourcePlan,
    };
    use super::*;
    use std::path::PathBuf;
    use std::sync::Arc;

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let mut id = [0u8; 8];
            getrandom::fill(&mut id).unwrap();
            Self(std::env::temp_dir().join(format!(
                "bilistream-knowledge-copy-{:x}",
                u64::from_le_bytes(id)
            )))
        }
        fn open(&self) -> Arc<Store> {
            Store::open(self.0.join("data"), self.0.join("keys/master.key")).unwrap()
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn draft(body: &str) -> DocDraft {
        DocDraft {
            title: "同步文本".into(),
            filename: "说明.md".into(),
            body: body.into(),
            scope: Scope::local_ids(vec![7]),
            kind: DocKind::Document,
        }
    }
    fn transfer(source: &Store, destination: &Store) -> (String, usize) {
        let expected = receipt(source).unwrap();
        begin(destination, &expected).unwrap();
        let mut cursor = None;
        let mut fetched = 0;
        loop {
            let page = manifest(source, &expected, cursor.as_deref()).unwrap();
            for id in stage_manifest(destination, &page).unwrap() {
                stage_body(destination, &body(source, &expected, &id).unwrap()).unwrap();
                fetched += 1;
            }
            if page.complete {
                break;
            }
            cursor = page.entries.last().map(|entry| entry.meta.id.clone());
        }
        apply(destination, &expected).unwrap();
        (expected, fetched)
    }

    #[test]
    fn complete_copy_preserves_identity_scope_provenance_and_rebuilds_indexes() {
        let source_dir = Temp::new();
        let source = source_dir.open();
        let target_dir = Temp::new();
        let target = target_dir.open();
        // The nodes share one installation before independent offline changes.
        transfer(&source, &target);
        let unrelated = create_document(&target, draft("本地旧的 unrelated 文档")).unwrap();
        let pack = super::super::upload_with_meta(
            &source,
            "pack.md",
            "知识包说明",
            "oreapo 来自导入后编辑的包".as_bytes(),
            Scope::local_ids(vec![7]),
            PackMeta {
                source_pack: "group-words".into(),
                source_path: "docs/words.md".into(),
                pack_version: "v3".into(),
            },
        )
        .unwrap();
        let edited = save_document(
            &source,
            &pack.id,
            pack.revision,
            draft("oreapo 编辑后的含义，不重新下载"),
        )
        .unwrap();
        let mut glossary = draft("# 本群梗词\nOTBN = 本群释义 | 顺着话题接一句\n");
        glossary.kind = DocKind::Glossary;
        let terms = create_document(&source, glossary).unwrap();
        let profile_before = crate::notify::bot_profile::load(&target).unwrap().unwrap();
        let (expected, count) = transfer(&source, &target);
        assert_eq!(count, 2);
        assert_eq!(get_document(&target, &pack.id).unwrap().meta, edited);
        assert_eq!(get_document(&target, &terms.id).unwrap().meta, terms);
        assert!(matches!(
            get_document(&target, &unrelated.id),
            Err(Error::NotFound)
        ));
        for query in ["oreapo", "OTBN"] {
            let plan = SourcePlan::default();
            assert_eq!(
                plan.tool_search(&source, query, Some(7)).unwrap(),
                plan.tool_search(&target, query, Some(7)).unwrap()
            );
            assert!(!plan
                .tool_search(&target, query, Some(7))
                .unwrap()
                .is_empty());
            assert!(plan
                .tool_search(&target, query, Some(8))
                .unwrap()
                .is_empty());
        }
        assert_eq!(
            crate::notify::llm::meme::terms_in_with_sources(
                &target,
                "OTBN",
                Some(7),
                &SourcePlan::default()
            ),
            vec!["OTBN"]
        );
        // The KB commit deliberately cannot pretend to commit the other DB.
        assert_eq!(receipt(&target).unwrap(), expected);
        assert_eq!(
            crate::notify::bot_profile::load(&target).unwrap().unwrap(),
            profile_before
        );
        assert_ne!(profile_before.knowledge_receipt, expected);
        assert!(!apply(&target, &expected).unwrap());
        assert_eq!(transfer(&source, &target).1, 0);
    }

    #[test]
    fn used_installation_cannot_adopt_another_operation_origin() {
        let source_dir = Temp::new();
        let source = source_dir.open();
        let target_dir = Temp::new();
        let target = target_dir.open();
        let retained = create_document(&target, draft("本安装的文档")).unwrap();
        let expected = receipt(&source).unwrap();
        let before = receipt(&target).unwrap();
        begin(&target, &expected).unwrap();
        let page = manifest(&source, &expected, None).unwrap();
        for id in stage_manifest(&target, &page).unwrap() {
            stage_body(&target, &body(&source, &expected, &id).unwrap()).unwrap();
        }
        assert!(apply(&target, &expected).is_err());
        assert_eq!(receipt(&target).unwrap(), before);
        assert_eq!(get_document(&target, &retained.id).unwrap().meta, retained);
    }

    #[test]
    fn replica_bootstrap_seal_commits_with_the_corpus_and_survives_later_copies() {
        let source_dir = Temp::new();
        let source = source_dir.open();
        let target_dir = Temp::new();
        let target = target_dir.open();
        let before = receipt(&target).unwrap();
        let expected = receipt(&source).unwrap();
        assert_ne!(before, expected);
        begin(&target, &expected).unwrap();
        let page = manifest(&source, &expected, None).unwrap();
        assert!(page.complete);
        for id in stage_manifest(&target, &page).unwrap() {
            stage_body(&target, &body(&source, &expected, &id).unwrap()).unwrap();
        }
        let conn = super::super::open(&target).unwrap();
        // Fail after restoring all domains and writing the local adoption seal.
        conn.execute_batch(
            "CREATE TRIGGER fail_copy_finish BEFORE DELETE ON knowledge_transfer
             BEGIN SELECT RAISE(ABORT,'copy_finish_failed'); END;",
        )
        .unwrap();
        assert!(apply(&target, &expected).is_err());
        assert_eq!(receipt(&target).unwrap(), before);
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM knowledge_meta WHERE name=?1",
                [REPLICA_ADOPTED],
                |row| row.get::<_, u64>(0),
            )
            .unwrap(),
            0
        );
        conn.execute_batch("DROP TRIGGER fail_copy_finish").unwrap();
        assert!(apply(&target, &expected).unwrap());
        let sealed: String = conn
            .query_row(
                "SELECT value FROM knowledge_meta WHERE name=?1",
                [REPLICA_ADOPTED],
                |row| row.get(0),
            )
            .unwrap();
        create_document(&source, draft("后续合法同步")).unwrap();
        transfer(&source, &target);
        assert_eq!(
            conn.query_row(
                "SELECT value FROM knowledge_meta WHERE name=?1",
                [REPLICA_ADOPTED],
                |row| row.get::<_, String>(0),
            )
            .unwrap(),
            sealed
        );
    }

    #[test]
    fn partial_inventory_missing_body_and_corrupt_body_leave_live_corpus_untouched() {
        let source_dir = Temp::new();
        let source = source_dir.open();
        let target_dir = Temp::new();
        let target = target_dir.open();
        // The nodes share one installation before independent offline changes.
        transfer(&source, &target);
        let old = create_document(&target, draft("old information 保留到完整提交")).unwrap();
        let next = create_document(&source, draft("new information 完整正文")).unwrap();
        let expected = receipt(&source).unwrap();
        let before = receipt(&target).unwrap();
        begin(&target, &expected).unwrap();
        assert!(apply(&target, &expected).is_err());
        let mut page = manifest(&source, &expected, None).unwrap();
        let valid = page.clone();
        page.entries.clear();
        assert!(stage_manifest(&target, &page).is_err());
        assert_eq!(receipt(&target).unwrap(), before);
        assert_eq!(
            stage_manifest(&target, &valid).unwrap(),
            vec![next.id.clone()]
        );
        assert!(apply(&target, &expected).is_err());
        let mut data = body(&source, &expected, &next.id).unwrap();
        data.body.push_str("corrupted");
        assert!(stage_body(&target, &data).is_err());
        assert!(apply(&target, &expected).is_err());
        assert_eq!(get_document(&target, &old.id).unwrap().meta, old);
        assert!(matches!(
            get_document(&target, &next.id),
            Err(Error::NotFound)
        ));
        assert_eq!(receipt(&target).unwrap(), before);
        assert!(!format!("{data:?}").contains("corrupted"));
    }

    #[test]
    fn interrupted_transfer_resumes_and_late_pages_cannot_replace_the_new_target() {
        let source_dir = Temp::new();
        let source = source_dir.open();
        let target_dir = Temp::new();
        let target = target_dir.open();
        // The nodes share one installation before independent offline changes.
        transfer(&source, &target);
        let first = create_document(&source, draft("first version of source")).unwrap();
        let old_receipt = receipt(&source).unwrap();
        let old_page = manifest(&source, &old_receipt, None).unwrap();
        let old_body = body(&source, &old_receipt, &first.id).unwrap();
        begin(&target, &old_receipt).unwrap();
        stage_manifest(&target, &old_page).unwrap();
        stage_body(&target, &old_body).unwrap();
        drop(target);
        let target = target_dir.open();
        begin(&target, &old_receipt).unwrap();
        assert!(stage_manifest(&target, &old_page).unwrap().is_empty());
        save_document(
            &source,
            &first.id,
            first.revision,
            draft("second version of source"),
        )
        .unwrap();
        let current = receipt(&source).unwrap();
        assert_eq!(
            manifest(&source, &old_receipt, None).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert_eq!(
            body(&source, &old_receipt, &first.id).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        begin(&target, &current).unwrap();
        assert!(stage_manifest(&target, &old_page).is_err());
        assert!(stage_body(&target, &old_body).is_err());
        assert!(apply(&target, &old_receipt).is_err());
        assert_eq!(transfer(&source, &target).0, current);
        assert_eq!(
            get_document(&target, &first.id).unwrap().body,
            "second version of source"
        );
    }

    #[test]
    fn deletion_and_authoritative_empty_replace_offline_copies_without_resurrection() {
        let source_dir = Temp::new();
        let source = source_dir.open();
        let target_dir = Temp::new();
        let target = target_dir.open();
        let empty = receipt(&source).unwrap();
        assert!(valid_receipt(&empty));
        let first = create_document(&source, draft("delete me first")).unwrap();
        let second = create_document(&source, draft("delete me last")).unwrap();
        transfer(&source, &target);
        assert!(delete(&source, &first.id).unwrap());
        assert_eq!(transfer(&source, &target).1, 0);
        assert!(matches!(
            get_document(&target, &first.id),
            Err(Error::NotFound)
        ));
        assert!(delete(&source, &second.id).unwrap());
        assert_eq!(receipt(&source).unwrap(), empty);
        begin(&target, &empty).unwrap();
        assert!(apply(&target, &empty).is_err());
        let page = manifest(&source, &empty, None).unwrap();
        assert!(
            page.complete
                && page
                    .entries
                    .iter()
                    .all(|entry| !matches!(entry.meta.kind, DocKind::Document | DocKind::Glossary))
        );
        stage_manifest(&target, &page).unwrap();
        stage_manifest(&target, &page).unwrap();
        assert!(apply(&target, &empty).unwrap());
        assert!(super::super::list(&target).unwrap().is_empty());
        assert!(SourcePlan::default()
            .tool_search(&target, "delete", Some(7))
            .unwrap()
            .is_empty());
        assert_eq!(receipt(&target).unwrap(), empty);
    }

    #[test]
    fn pages_are_bounded_and_out_of_order_inventory_is_rejected() {
        let source_dir = Temp::new();
        let source = source_dir.open();
        let target_dir = Temp::new();
        let target = target_dir.open();
        // The nodes share one installation before independent offline changes.
        transfer(&source, &target);
        let initialized = manifest(&source, &receipt(&source).unwrap(), None)
            .unwrap()
            .entries
            .len();
        edit(&source, |tx| {
            for index in 0..130 {
                documents::write(
                    tx,
                    &format!("k{index:016x}"),
                    None,
                    &draft("small bounded body"),
                    &PackMeta::default(),
                )?;
            }
            Ok(())
        })
        .unwrap();
        let expected = receipt(&source).unwrap();
        let first = manifest(&source, &expected, None).unwrap();
        assert_eq!(first.entries.len(), MAX_PAGE);
        assert!(!first.complete);
        assert!(serde_json::to_vec(&first).unwrap().len() <= MAX_MANIFEST_BYTES);
        let next = manifest(
            &source,
            &expected,
            first.entries.last().map(|entry| entry.meta.id.as_str()),
        )
        .unwrap();
        assert_eq!(next.entries.len(), 130 + initialized - MAX_PAGE);
        assert!(next.complete);
        begin(&target, &expected).unwrap();
        assert!(stage_manifest(&target, &next).is_err());
        for page in [&first, &next] {
            let expected = page
                .entries
                .iter()
                .filter(|entry| entry.meta.kind == DocKind::Document)
                .map(|entry| entry.meta.id.clone())
                .collect::<Vec<_>>();
            assert_eq!(stage_manifest(&target, page).unwrap(), expected);
        }
        assert!(apply(&target, &expected).is_err());
        // Metadata-heavy but individually valid documents also obey the byte cap.
        edit(&source, |tx| {
            for index in 0..50 {
                let mut value = draft("metadata limited body");
                value.filename = format!("{}.md", "x".repeat(7000));
                documents::write(
                    tx,
                    &format!("m{index:016x}"),
                    None,
                    &value,
                    &PackMeta::default(),
                )?;
            }
            Ok(())
        })
        .unwrap();
        let heavy = manifest(&source, &receipt(&source).unwrap(), Some("l")).unwrap();
        assert!(!heavy.complete && heavy.entries.len() < 50);
        assert!(serde_json::to_vec(&heavy).unwrap().len() <= MAX_MANIFEST_BYTES);
    }

    #[test]
    fn maximum_body_uses_escaped_wire_bound_and_invalid_glossary_cannot_publish() {
        let source_dir = Temp::new();
        let source = source_dir.open();
        let target_dir = Temp::new();
        let target = target_dir.open();
        let text = "\u{1}".repeat(MAX_DOC_BYTES);
        let large = create_document(&source, draft(&text)).unwrap();
        let expected = receipt(&source).unwrap();
        let copy = body(&source, &expected, &large.id).unwrap();
        assert!(serde_json::to_vec(&copy).unwrap().len() <= MAX_BODY_BYTES);
        let mut oversized = copy.clone();
        oversized.body.push('x');
        assert!(stage_body(&target, &oversized).is_err());
        assert!(matches!(
            create_document(&source, draft(&oversized.body)),
            Err(Error::TooLarge)
        ));

        // A peer can provide a self-consistent digest for invalid domain content.
        // Hash verification is necessary, but the normal glossary parser is final.
        let old = create_document(&target, draft("safe live corpus")).unwrap();
        let before = receipt(&target).unwrap();
        let mut meta = large;
        meta.kind = DocKind::Glossary;
        meta.bytes = 3;
        meta.chunk_count = 1;
        let raw = serde_json::to_string(&meta).unwrap();
        let digest = document_digest(&raw, "bad");
        let mut hash = Sha256::new();
        hash.update(b"bilistream/knowledge/corpus/v1\0");
        hash.update((meta.id.len() as u64).to_be_bytes());
        hash.update(meta.id.as_bytes());
        hash.update(digest.as_bytes());
        let receipt = format!("{:x}", hash.finalize());
        begin(&target, &receipt).unwrap();
        let page = ManifestPage {
            receipt: receipt.clone(),
            after: None,
            entries: vec![Entry {
                meta: meta.clone(),
                digest: digest.clone(),
            }],
            complete: true,
        };
        stage_manifest(&target, &page).unwrap();
        stage_body(
            &target,
            &Body {
                receipt: receipt.clone(),
                id: meta.id,
                digest,
                body: "bad".into(),
            },
        )
        .unwrap();
        assert!(apply(&target, &receipt).is_err());
        assert_eq!(
            get_document(&target, &old.id).unwrap().body,
            "safe live corpus"
        );
        assert_eq!(super::receipt(&target).unwrap(), before);
    }

    #[test]
    fn committed_source_edit_stays_pending_when_store_publication_fails_and_can_repair() {
        let root = Temp::new();
        let store = root.open();
        let old = create_document(&store, draft("before failed publication")).unwrap();
        let profile = crate::notify::bot_profile::load(&store).unwrap().unwrap();
        let fault = Connection::open(store.data_dir().join("bilistream.db")).unwrap();
        fault.execute_batch("CREATE TABLE text_failpoint (writes INTEGER NOT NULL);
            INSERT INTO text_failpoint VALUES (0);
            CREATE TRIGGER fail_text_publication BEFORE UPDATE ON documents
            WHEN NEW.name='notify-bot-profile' BEGIN
              UPDATE text_failpoint SET writes=writes+1;
              SELECT CASE WHEN (SELECT writes FROM text_failpoint)>1 THEN RAISE(ABORT,'synthetic publish failure') END;
            END;").unwrap();
        assert!(matches!(
            save_document(
                &store,
                &old.id,
                old.revision,
                draft("committed body awaiting profile")
            ),
            Err(Error::PublicationPending)
        ));
        assert_eq!(
            get_document(&store, &old.id).unwrap().body,
            "committed body awaiting profile"
        );
        let pending = crate::notify::bot_profile::load(&store).unwrap().unwrap();
        assert!(pending.text_pending);
        assert_eq!(pending.knowledge_receipt, profile.knowledge_receipt);
        assert_ne!(receipt(&store).unwrap(), pending.knowledge_receipt);
        fault
            .execute_batch("DROP TRIGGER fail_text_publication; DROP TABLE text_failpoint;")
            .unwrap();
        // The notifier invokes this on its blocking reload path in standalone
        // mode too; no member push or second operator edit is required.
        drop(fault);
        drop(store);
        let store = root.open();
        let committed = receipt(&store).unwrap();
        crate::notify::bot_profile::repair_publication(&store).unwrap();
        let repaired = crate::notify::bot_profile::load(&store).unwrap().unwrap();
        assert!(!repaired.text_pending);
        assert_eq!(repaired.knowledge_receipt, committed);
        assert_eq!(repaired.send_revision, profile.send_revision);
    }

    #[tokio::test]
    async fn backfill_is_complete_and_reference_observations_do_not_change_the_semantic_receipt() {
        let root = Temp::new();
        let store = root.open();
        let first = create_document(&store, draft("an existing document")).unwrap();
        let mut glossary = draft("OTBN = meaning for testing\n");
        glossary.kind = DocKind::Glossary;
        create_document(&store, glossary).unwrap();
        let expected = receipt(&store).unwrap();
        let conn = super::super::open(&store).unwrap();
        conn.execute("DELETE FROM knowledge_digests WHERE doc_id=?1", [&first.id])
            .unwrap();
        conn.execute("DELETE FROM knowledge_meta WHERE name=?1", [RECEIPT])
            .unwrap();
        assert!(receipt(&store).is_err());
        drop(conn);
        drop(store);
        let store = root.open();
        assert_eq!(receipt(&store).unwrap(), expected);
        super::super::reference_usage::successful_fixture(Arc::clone(&store)).await;
        assert!(!super::super::reference_usage::snapshot(&store)
            .unwrap()
            .is_empty());
        assert_eq!(receipt(&store).unwrap(), expected);
        let before = get_document(&store, &first.id).unwrap();
        assert!(matches!(
            save_document(&store, &first.id, first.revision + 5, draft("stale write")),
            Err(Error::Conflict(_))
        ));
        assert_eq!(get_document(&store, &first.id).unwrap().body, before.body);
        assert_eq!(receipt(&store).unwrap(), expected);
        assert!(
            !crate::notify::bot_profile::load(&store)
                .unwrap()
                .unwrap()
                .text_pending
        );
    }
}
