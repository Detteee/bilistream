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
    CREATE VIEW IF NOT EXISTS learned_review_queue AS
        SELECT id,kind,CASE WHEN kind='\"fact\"'
            AND json_extract(body,'$.value.content.source_record') IS NULL
            AND EXISTS (SELECT 1 FROM json_each(body,'$.value.evidence')
                        WHERE json_extract(value,'$.source.kind')='message')
            THEN 1 ELSE 0 END AS historical
        FROM learned_items WHERE state='\"pending\"';
    CREATE TABLE IF NOT EXISTS learned_denials (
        id TEXT PRIMARY KEY, bytes INTEGER NOT NULL, meta_json TEXT NOT NULL,
        digest TEXT NOT NULL, body TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS learned_source_windows (
        id TEXT PRIMARY KEY, bytes INTEGER NOT NULL, meta_json TEXT NOT NULL,
        digest TEXT NOT NULL, body TEXT NOT NULL
    );
    ",
    )?;
    let view: Option<String> = conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type='view' AND name='learned_inventory'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    if view.is_none_or(|sql| !sql.contains("learned_source_windows")) {
        let tx = conn.unchecked_transaction()?;
        tx.execute_batch(
            "DROP VIEW IF EXISTS learned_inventory;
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
    inventory_in(tx)?.validate()
}

#[cfg(test)]
pub(super) fn write_historical_fixture_in(tx: &Transaction<'_>, item: &Item) -> Result<(), Error> {
    store_record(tx, &Record::Item(Box::new(item.clone())))
}

pub(crate) fn source_cost(window: &source_record::SourceWindow) -> Result<usize, Error> {
    window.validate()?;
    Ok(encode(&Record::SourceWindow(Box::new(window.clone())))?.len() + 128)
}

pub(super) fn stage_proposal_in(
    tx: &Transaction<'_>,
    item: &Item,
    window: Option<&source_record::SourceWindow>,
) -> Result<(), Error> {
    if let Some(window) = window {
        store_record(tx, &Record::SourceWindow(Box::new(window.clone())))?;
    }
    store_record(tx, &Record::Item(Box::new(item.clone())))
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

#[derive(Debug, Serialize)]
pub(crate) struct ReviewQueue {
    pub facts: usize,
    pub terms: usize,
    pub expressions: usize,
    pub historical: usize,
    pub reserved: usize,
    pub limit: usize,
    pub shared_limit: bool,
}

impl ReviewQueue {
    fn active(&self) -> usize {
        self.facts + self.terms + self.expressions + self.reserved
    }

    fn occupied(&self) -> usize {
        self.active()
            + if self.shared_limit {
                self.historical
            } else {
                0
            }
    }

    pub(crate) fn available(&self) -> usize {
        self.limit.saturating_sub(self.occupied())
    }

    pub(crate) fn for_writer(mut self, store: &Store) -> Self {
        self.shared_limit =
            self.historical > 0 && !crate::notify::bot_profile::separate_historical_reviews(store);
        self
    }

    pub(crate) fn require_slot(&self) -> Result<(), Error> {
        if self.available() > 0 {
            return Ok(());
        }
        let reason = if self.shared_limit && self.active() < self.limit {
            "learning_peer_capacity"
        } else {
            "learning_review_queue"
        };
        Err(Error::Capacity(reason))
    }
}

pub(crate) struct Inventory {
    pub queue: ReviewQueue,
    pub items: usize,
    pub bytes: usize,
    denied: usize,
}

impl Inventory {
    fn validate(&self) -> Result<(), Error> {
        if self.items > MAX_ITEMS
            || self.bytes > MAX_BYTES
            || self.queue.occupied() > MAX_PENDING
            || self.denied > MAX_ITEMS
        {
            return Err(Error::Capacity("learned_items"));
        }
        Ok(())
    }

    pub(crate) fn validate_output(mut self, store: &Store) -> Result<(), Error> {
        self.queue = self.queue.for_writer(store);
        self.validate()
    }
}

pub(crate) fn review_queue_in(conn: &Connection) -> Result<ReviewQueue, Error> {
    Ok(conn.query_row(
        "SELECT COUNT(*) FILTER (WHERE kind='\"fact\"'),
                COUNT(*) FILTER (WHERE kind='\"term\"'),
                COUNT(*) FILTER (WHERE kind='\"expression\"'),
                COUNT(*) FILTER (WHERE historical=1),
                (SELECT COALESCE(SUM(reserved_slots),0) FROM learning_runs)
         FROM learned_review_queue",
        [],
        |row| {
            let historical: usize = row.get(3)?;
            Ok(ReviewQueue {
                facts: row.get::<_, usize>(0)? - historical,
                terms: row.get(1)?,
                expressions: row.get(2)?,
                historical,
                reserved: row.get(4)?,
                limit: MAX_PENDING,
                shared_limit: false,
            })
        },
    )?)
}

pub(crate) fn inventory_in(conn: &Connection) -> Result<Inventory, Error> {
    let queue = review_queue_in(conn)?;
    Ok(conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(bytes),0) +
                (SELECT COALESCE(SUM(bytes),0) FROM learned_source_windows) +
                (SELECT COALESCE(SUM(reserved_bytes),0) FROM learning_runs),
                (SELECT COUNT(*) FROM learned_denials)
         FROM learned_items",
        [],
        |row| {
            Ok(Inventory {
                items: row.get::<_, usize>(0)? + queue.reserved,
                bytes: row.get(1)?,
                denied: row.get(2)?,
                queue,
            })
        },
    )?)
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
    inventory_in(tx)?.validate()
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

pub(super) fn query_in(
    conn: &Connection,
    query: &Query,
    maximum: usize,
) -> Result<(Vec<Item>, usize), Error> {
    const FILTER: &str = "(?1 IS NULL OR kind=?1) AND (?2 IS NULL OR state=?2)
        AND (?3 IS NULL OR audience=?3) AND (?4='' OR instr(search_text,?4)>0)
        AND (?5 IS NULL OR id IN (SELECT id FROM learned_review_queue WHERE historical=?5))";
    let filters = params![
        query.kind.map(|kind| encode(&kind)).transpose()?,
        query.state.map(|state| encode(&state)).transpose()?,
        query.audience.as_ref().map(encode).transpose()?,
        knowledge::retrieval::normalize(query.q.trim()),
        query.historical,
    ];
    let total = conn.query_row(
        &format!("SELECT COUNT(*) FROM learned_items WHERE {FILTER}"),
        filters,
        |row| row.get(0),
    )?;
    let cursor = query
        .cursor
        .as_ref()
        .map(|id| format!("learned_{id}"))
        .unwrap_or_default();
    let mut stmt = conn.prepare(&format!(
        "SELECT body FROM learned_items WHERE {FILTER} AND id>?6 ORDER BY id LIMIT ?7"
    ))?;
    let page = params![cursor, maximum];
    let parameters = rusqlite::params_from_iter(filters.iter().chain(page));
    let items = stmt
        .query_map(parameters, |row| row.get::<_, String>(0))?
        .map(|body| decode_item(&body?))
        .collect::<Result<_, _>>()?;
    Ok((items, total))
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
    inventory_in(conn)?.validate()?;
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
