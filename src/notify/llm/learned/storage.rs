use super::*;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

pub(crate) fn initialize(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS learned_items (
        id TEXT PRIMARY KEY, kind TEXT NOT NULL, state TEXT NOT NULL, audience TEXT NOT NULL,
        revision INTEGER NOT NULL, bytes INTEGER NOT NULL, meta_json TEXT NOT NULL,
        digest TEXT NOT NULL, body TEXT NOT NULL, search_text TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS learned_selection ON learned_items(state,kind,audience,id);
    CREATE TABLE IF NOT EXISTS learned_denials (
        id TEXT PRIMARY KEY, bytes INTEGER NOT NULL, meta_json TEXT NOT NULL,
        digest TEXT NOT NULL, body TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS learned_source_windows (
        id TEXT PRIMARY KEY, bytes INTEGER NOT NULL, meta_json TEXT NOT NULL,
        digest TEXT NOT NULL, body TEXT NOT NULL
    );
    CREATE VIEW IF NOT EXISTS learned_inventory AS
        SELECT id,bytes,meta_json,digest,body FROM learned_items
        UNION ALL SELECT id,bytes,meta_json,digest,body FROM learned_denials
        UNION ALL SELECT id,bytes,meta_json,digest,body FROM learned_source_windows;",
    )?;
    let view: String = conn.query_row(
        "SELECT sql FROM sqlite_master WHERE name='learned_inventory'",
        [],
        |row| row.get(0),
    )?;
    if !view.contains("learned_source_windows") {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "DROP VIEW learned_inventory;
             CREATE VIEW learned_inventory AS
             SELECT id,bytes,meta_json,digest,body FROM learned_items
             UNION ALL SELECT id,bytes,meta_json,digest,body FROM learned_denials
             UNION ALL SELECT id,bytes,meta_json,digest,body FROM learned_source_windows;",
        )?;
        tx.commit()?;
    }
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(
    tag = "record",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Record {
    Item(Box<Item>),
    SourceWindow(Box<source_record::SourceWindow>),
    Denied { id: String, revision: u64, at: u64 },
}

fn key(record: &Record) -> String {
    match record {
        Record::Item(item) => item.id.clone(),
        Record::SourceWindow(window) => window.id(),
        Record::Denied { id, .. } => id.clone(),
    }
}
fn metadata(record: &Record, body: &str) -> knowledge::DocMeta {
    let (revision, at) = match record {
        Record::Item(item) => (item.revision, item.updated_at),
        Record::SourceWindow(window) => (
            1,
            window
                .messages
                .iter()
                .map(|message| message.observed_at)
                .max()
                .unwrap_or(0),
        ),
        Record::Denied { revision, at, .. } => (*revision, *at),
    };
    knowledge::DocMeta {
        id: format!("learned_{}", key(record)),
        title: String::new(),
        filename: String::new(),
        created_at: at,
        bytes: body.len() as u64,
        chunk_count: 0,
        scope: knowledge::Scope::local_ids(vec![]),
        source_pack: String::new(),
        source_path: String::new(),
        pack_version: String::new(),
        kind: knowledge::DocKind::Learned,
        publication: None,
        revision,
        updated_at: at,
    }
}

fn store_record(tx: &Transaction<'_>, record: &Record) -> Result<(), Error> {
    let body = encode(record)?;
    let meta = metadata(record, &body);
    let raw = encode(&meta)?;
    let digest = knowledge::replication::document_digest(&raw, &body);
    match record {
        Record::Item(item) => {
            validate(item)?;
            let window = source_record::window_in(tx, item)?;
            let hints = match &item.content {
                Content::Fact {
                    retrieval_phrases, ..
                } => retrieval_phrases.join(" "),
                Content::Term { aliases, .. } => aliases.join(" "),
                Content::Expression { .. } => String::new(),
            };
            if denied_in(tx, &item.id)? {
                return Err(Error::Revoked);
            }
            tx.execute("INSERT INTO learned_items(id,kind,state,audience,revision,bytes,meta_json,digest,body,search_text) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
            ON CONFLICT(id) DO UPDATE SET kind=excluded.kind,state=excluded.state,audience=excluded.audience,revision=excluded.revision,bytes=excluded.bytes,meta_json=excluded.meta_json,digest=excluded.digest,body=excluded.body,search_text=excluded.search_text",
                params![meta.id, encode(&item.content.kind())?, encode(&item.state)?, encode(&item.audience)?, item.revision, body.len(), raw,digest,body, knowledge::retrieval::normalize(&format!("{} {} {}", item.content.text(), hints, window.map(|window| window.messages.into_iter().map(|message| message.text).collect::<Vec<_>>().join("\n")).unwrap_or_default()))])?;
        }
        Record::SourceWindow(window) => {
            window.validate()?;
            if let Some(existing) = source_window_in(tx, &window.id())? {
                if &existing != window.as_ref() {
                    return Err(Error::Invalid("learned_source_changed"));
                }
            }
            tx.execute("INSERT OR IGNORE INTO learned_source_windows(id,bytes,meta_json,digest,body) VALUES(?1,?2,?3,?4,?5)",
                params![meta.id,body.len(),raw,digest,body])?;
        }
        Record::Denied { id, revision, at } => {
            if !id.starts_with("li_")
                || !valid_id(id)
                || *revision == 0
                || *revision > i64::MAX as u64
                || *at == 0
                || *at > i64::MAX as u64
            {
                return Err(Error::Invalid("learned_denial"));
            }
            tx.execute("DELETE FROM learned_items WHERE id=?1", [&meta.id])?;
            tx.execute("INSERT INTO learned_denials(id,bytes,meta_json,digest,body) VALUES(?1,?2,?3,?4,?5)
            ON CONFLICT(id) DO UPDATE SET bytes=excluded.bytes,meta_json=excluded.meta_json,digest=excluded.digest,body=excluded.body", params![meta.id,body.len(),raw,digest,body])?;
        }
    }
    Ok(())
}

pub(super) fn write_in(tx: &Transaction<'_>, item: &Item) -> Result<(), Error> {
    store_record(tx, &Record::Item(Box::new(item.clone())))?;
    capacity_in(tx, 0, 0)
}

pub(crate) fn source_cost(window: &source_record::SourceWindow) -> Result<usize, Error> {
    window.validate()?;
    Ok(encode(&Record::SourceWindow(Box::new(window.clone())))?.len() + 128)
}

pub(crate) fn save_source_in(
    tx: &Transaction<'_>,
    window: &source_record::SourceWindow,
) -> Result<usize, Error> {
    if source_window_in(tx, &window.id())?.is_some() {
        return Ok(0);
    }
    store_record(tx, &Record::SourceWindow(Box::new(window.clone())))?;
    source_cost(window)
}

pub(crate) fn source_window_in(
    conn: &Connection,
    id: &str,
) -> Result<Option<source_record::SourceWindow>, Error> {
    let body: Option<String> = conn
        .query_row(
            "SELECT body FROM learned_source_windows WHERE id=?1",
            [format!("learned_{id}")],
            |row| row.get(0),
        )
        .optional()?;
    body.map(|body| {
        match serde_json::from_str(&body).map_err(|_| Error::Invalid("learned_source_encoding"))? {
            Record::SourceWindow(window) => {
                window.validate()?;
                if window.id() != id {
                    return Err(Error::Invalid("learned_source_identity"));
                }
                Ok(*window)
            }
            _ => Err(Error::Invalid("learned_source_record")),
        }
    })
    .transpose()
}

pub(crate) fn used_bytes_in(conn: &Connection) -> Result<usize, Error> {
    Ok(conn.query_row("SELECT COALESCE(SUM(bytes),0) FROM (SELECT bytes FROM learned_items UNION ALL SELECT bytes FROM learned_source_windows)", [], |row| row.get(0))?)
}
pub(super) fn deny_in(tx: &Transaction<'_>, item: &Item, at: u64) -> Result<(), Error> {
    store_record(
        tx,
        &Record::Denied {
            id: item.id.clone(),
            revision: advance(item.revision)?,
            at,
        },
    )?;
    capacity_in(tx, 0, 0)
}
pub(super) fn denied_in(conn: &Connection, id: &str) -> Result<bool, Error> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM learned_denials WHERE id=?1)",
        [format!("learned_{id}")],
        |row| row.get(0),
    )?)
}
pub(crate) fn item_in(conn: &Connection, id: &str) -> Result<Option<Item>, Error> {
    let body: Option<String> = conn
        .query_row(
            "SELECT body FROM learned_items WHERE id=?1",
            [format!("learned_{id}")],
            |row| row.get(0),
        )
        .optional()?;
    body.map(|body| decode_item(&body)).transpose()
}

fn decode_item(body: &str) -> Result<Item, Error> {
    match serde_json::from_str(body).map_err(|_| Error::Invalid("learned_record"))? {
        Record::Item(item) => {
            validate(&item)?;
            Ok(*item)
        }
        _ => Err(Error::Invalid("learned_record")),
    }
}

pub(super) fn capacity_in(conn: &Connection, pending: usize, bytes: usize) -> Result<(), Error> {
    let (count, pending_count): (usize, usize) = conn.query_row(
        "SELECT COUNT(*),COALESCE(SUM(state='\"pending\"'),0) FROM learned_items",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let total = used_bytes_in(conn)?;
    let denied: usize =
        conn.query_row("SELECT COUNT(*) FROM learned_denials", [], |row| row.get(0))?;
    let (reserved_slots, reserved_bytes): (usize, usize) = conn.query_row(
        "SELECT COALESCE(SUM(reserved_slots),0), COALESCE(SUM(reserved_bytes),0) FROM learning_runs",
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if count.saturating_add(pending).saturating_add(reserved_slots) > MAX_ITEMS
        || total.saturating_add(bytes).saturating_add(reserved_bytes) > MAX_BYTES
        || pending_count
            .saturating_add(pending)
            .saturating_add(reserved_slots)
            > MAX_PENDING
        || denied > MAX_ITEMS
    {
        return Err(Error::Capacity("learned_items"));
    }
    Ok(())
}

pub(super) fn query_in(
    conn: &Connection,
    query: &Query,
    maximum: usize,
) -> Result<Vec<Item>, Error> {
    let mut stmt=conn.prepare("SELECT body FROM learned_items WHERE (?1 IS NULL OR kind=?1) AND (?2 IS NULL OR state=?2) AND (?3 IS NULL OR audience=?3) AND (?4='' OR instr(search_text,?4)>0) AND (?6='' OR id>?6) ORDER BY id LIMIT ?5")?;
    let rows = stmt.query_map(
        params![
            query.kind.map(|kind| encode(&kind)).transpose()?,
            query.state.map(|state| encode(&state)).transpose()?,
            query.audience.as_ref().map(encode).transpose()?,
            knowledge::retrieval::normalize(query.q.trim()),
            maximum,
            query
                .cursor
                .as_ref()
                .map(|id| format!("learned_{id}"))
                .unwrap_or_default()
        ],
        |row| row.get::<_, String>(0),
    )?;
    rows.map(|row| {
        match serde_json::from_str::<Record>(&row?).map_err(|_| Error::Invalid("learned_record"))? {
            Record::Item(item) => {
                validate(&item)?;
                Ok(*item)
            }
            _ => Err(Error::Invalid("learned_record")),
        }
    })
    .collect()
}

pub(crate) fn restore_in(
    tx: &Transaction<'_>,
    meta: &knowledge::DocMeta,
    body: &str,
    digest: &str,
) -> Result<(), Error> {
    let record: Record =
        serde_json::from_str(body).map_err(|_| Error::Invalid("learned_record"))?;
    if metadata(&record, body) != *meta
        || knowledge::replication::document_digest(&encode(meta)?, body) != digest
    {
        return Err(Error::Invalid("learned_metadata"));
    }
    if let Some(old) = item_in(tx, &key(&record))? {
        let changed = match &record {
            Record::Item(item) => {
                // MarkSeen changes only this observation without advancing the
                // content revision. All other fields are protected by CAS,
                // including expiry, replacement target and prior provenance.
                let mut semantic = item.as_ref().clone();
                semantic.seen_at = old.seen_at;
                item.revision < old.revision || item.revision == old.revision && semantic != old
            }
            Record::Denied { revision, .. } => *revision <= old.revision,
            Record::SourceWindow(_) => return Err(Error::Invalid("learned_source_identity")),
        };
        if changed {
            return Err(Error::Invalid("learned_downgrade"));
        }
    }
    if let Record::Denied { revision, at, .. } = &record {
        let previous: Option<String> = tx
            .query_row(
                "SELECT body FROM learned_denials WHERE id=?1",
                [&meta.id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(previous) = previous {
            let Record::Denied {
                revision: old_revision,
                at: old_at,
                ..
            } = serde_json::from_str::<Record>(&previous)
                .map_err(|_| Error::Invalid("learned_record"))?
            else {
                return Err(Error::Invalid("learned_record"));
            };
            if *revision < old_revision
                || *at < old_at
                || *revision == old_revision && *at != old_at
            {
                return Err(Error::Invalid("learned_downgrade"));
            }
        }
    }
    store_record(tx, &record)
}
pub(crate) fn retain_staged_in(tx: &Transaction<'_>) -> Result<(), Error> {
    let missing_items:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM learned_items WHERE id NOT IN(SELECT id FROM knowledge_staging))",[],|row|row.get(0))?;
    if missing_items {
        return Err(Error::Invalid("learned_item_missing"));
    }
    // Missing known tombstones may not revive a rejected identity on a replica.
    let missing:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM learned_denials WHERE id NOT IN(SELECT id FROM knowledge_staging))",[],|row|row.get(0))?;
    if missing {
        return Err(Error::Invalid("learned_denial_missing"));
    }
    tx.execute(
        "DELETE FROM learned_items WHERE id NOT IN(SELECT id FROM knowledge_staging)",
        [],
    )?;
    tx.execute(
        "DELETE FROM learned_source_windows WHERE id NOT IN(SELECT id FROM knowledge_staging)",
        [],
    )?;
    validate_sources_in(tx)?;
    Ok(())
}

pub(crate) fn restore_sources_in(tx: &Transaction<'_>) -> Result<(), Error> {
    let mut query = tx.prepare("SELECT meta_json,digest,body FROM knowledge_staging WHERE json_extract(meta_json,'$.kind')='learned' AND json_extract(body,'$.record')='source_window'")?;
    for row in query.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })? {
        let (raw, digest, body) = row?;
        let meta =
            serde_json::from_str(&raw).map_err(|_| Error::Invalid("learned_source_metadata"))?;
        restore_in(tx, &meta, &body, &digest)?;
    }
    Ok(())
}

fn validate_sources_in(conn: &Connection) -> Result<(), Error> {
    let mut query = conn.prepare("SELECT body FROM learned_items")?;
    for body in query.query_map([], |row| row.get::<_, String>(0))? {
        let item = decode_item(&body?)?;
        source_record::window_in(conn, &item)?;
        for prior in &item.prior {
            let mut earlier = item.clone();
            earlier.content = prior.content.clone();
            earlier.evidence = prior.evidence.clone();
            source_record::window_in(conn, &earlier)?;
        }
    }
    Ok(())
}

pub(crate) fn collect_sources_in(tx: &Transaction<'_>) -> Result<(), Error> {
    tx.execute("DELETE FROM learned_source_windows WHERE id NOT IN (
        SELECT 'learned_'||json_extract(body,'$.value.content.source_record.window_id') FROM learned_items WHERE json_extract(body,'$.value.content.source_record.window_id') IS NOT NULL
        UNION SELECT 'learned_'||json_extract(prior.value,'$.content.content.source_record.window_id') FROM learned_items,json_each(learned_items.body,'$.value.prior') prior WHERE json_extract(prior.value,'$.content.content.source_record.window_id') IS NOT NULL)", [])?;
    validate_sources_in(tx)
}
pub(crate) fn validate_inventory_in(conn: &Connection) -> Result<(), Error> {
    capacity_in(conn, 0, 0)?;
    let mut stmt = conn.prepare("SELECT meta_json,digest,body FROM learned_inventory")?;
    for row in stmt.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })? {
        let (raw, digest, body) = row?;
        let record: Record =
            serde_json::from_str(&body).map_err(|_| Error::Invalid("learned_record"))?;
        if let Record::Item(item) = &record {
            validate(item)?;
        }
        if let Record::SourceWindow(window) = &record {
            window.validate()?;
        }
        if encode(&metadata(&record, &body))? != raw
            || knowledge::replication::document_digest(&raw, &body) != digest
        {
            return Err(Error::Invalid("learned_metadata"));
        }
    }
    validate_sources_in(conn)?;
    Ok(())
}

pub(super) fn count_in(conn: &Connection, query: &Query) -> Result<usize, Error> {
    Ok(conn.query_row("SELECT COUNT(*) FROM learned_items WHERE (?1 IS NULL OR kind=?1) AND (?2 IS NULL OR state=?2) AND (?3 IS NULL OR audience=?3) AND (?4='' OR instr(search_text,?4)>0)",
        params![query.kind.map(|kind|encode(&kind)).transpose()?,query.state.map(|state|encode(&state)).transpose()?,query.audience.as_ref().map(encode).transpose()?,knowledge::retrieval::normalize(query.q.trim())],|row|row.get(0))?)
}
