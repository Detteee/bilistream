use rusqlite::{params, OptionalExtension};

use super::*;

pub(crate) fn initialize(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS assistant_operation_state (
           id TEXT PRIMARY KEY CHECK(id='operations_state'), bytes INTEGER NOT NULL,
           meta_json TEXT NOT NULL, digest TEXT NOT NULL, body TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS assistant_operation_receipts (
           id TEXT PRIMARY KEY, bytes INTEGER NOT NULL,
           meta_json TEXT NOT NULL, digest TEXT NOT NULL, body TEXT NOT NULL
         );
         CREATE VIEW IF NOT EXISTS assistant_operation_inventory AS
           SELECT * FROM assistant_operation_state UNION ALL SELECT * FROM assistant_operation_receipts;",
    )?;
    Ok(())
}

fn key(key: &OperationKey) -> String {
    format!("operations_{}", hash_json(&(key.epoch, &key.id)))
}

fn record_key(record: &Record) -> String {
    match record {
        Record::State(_) => "operations_state".into(),
        Record::Receipt(receipt) => key(&OperationKey {
            epoch: receipt.epoch,
            id: receipt.operation_id.clone(),
        }),
    }
}

fn validate(record: &Record) -> Result<(), Error> {
    match record {
        Record::State(state)
            if state.epoch == 0
                || state.epoch > i64::MAX as u64
                || state.revision == 0
                || state.revision > i64::MAX as u64
                || !valid_origin(&state.origin_id) =>
        {
            Err(Error::Invalid("operation_state"))
        }
        Record::State(_) => Ok(()),
        Record::Receipt(receipt) => validate_receipt(receipt),
    }
}

pub(super) fn metadata(record: &Record, body: &str) -> knowledge::DocMeta {
    let (revision, at) = match record {
        Record::State(state) => (state.revision, 0),
        Record::Receipt(receipt) => (1, receipt.at),
    };
    knowledge::DocMeta {
        id: record_key(record),
        title: String::new(),
        filename: String::new(),
        created_at: at,
        bytes: body.len() as u64,
        chunk_count: 0,
        scope: knowledge::Scope::local_ids(Vec::new()),
        source_pack: String::new(),
        source_path: String::new(),
        pack_version: String::new(),
        kind: knowledge::DocKind::Operation,
        revision,
        updated_at: at,
        publication: None,
    }
}

pub(super) fn write(tx: &Transaction<'_>, record: Record) -> Result<(), Error> {
    validate(&record)?;
    let body = encode(&record)?;
    let meta = metadata(&record, &body);
    let raw = encode(&meta)?;
    let digest = knowledge::replication::document_digest(&raw, &body);
    store(tx, &record, &meta, &raw, &body, &digest)
}

fn store(
    tx: &Transaction<'_>,
    record: &Record,
    meta: &knowledge::DocMeta,
    raw: &str,
    body: &str,
    digest: &str,
) -> Result<(), Error> {
    let table = match record {
        Record::State(_) => "assistant_operation_state",
        Record::Receipt(_) => "assistant_operation_receipts",
    };
    tx.execute(&format!("INSERT INTO {table}(id,bytes,meta_json,digest,body) VALUES (?1,?2,?3,?4,?5)
        ON CONFLICT(id) DO UPDATE SET bytes=excluded.bytes,meta_json=excluded.meta_json,digest=excluded.digest,body=excluded.body"),
        params![meta.id, body.len(), raw, digest, body])?;
    Ok(())
}

pub(crate) fn restore_in(
    tx: &Transaction<'_>,
    meta: &knowledge::DocMeta,
    body: &str,
    digest: &str,
) -> Result<(), Error> {
    let record: Record =
        serde_json::from_str(body).map_err(|_| Error::Invalid("operation_record"))?;
    validate(&record)?;
    let raw = encode(meta)?;
    if *meta != metadata(&record, body)
        || knowledge::replication::document_digest(&raw, body) != digest
    {
        return Err(Error::Invalid("operation_metadata"));
    }
    store(tx, &record, meta, &raw, body, digest)
}

pub(crate) fn retain_staged_in(tx: &Transaction<'_>) -> Result<(), Error> {
    tx.execute(
        "DELETE FROM assistant_operation_state WHERE id NOT IN (SELECT id FROM knowledge_staging)",
        [],
    )?;
    tx.execute("DELETE FROM assistant_operation_receipts WHERE id NOT IN (SELECT id FROM knowledge_staging)", [])?;
    Ok(())
}

pub(crate) fn state_in(conn: &Connection) -> Result<Option<OperationState>, Error> {
    let body: Option<String> = conn
        .query_row(
            "SELECT body FROM assistant_operation_state WHERE id='operations_state'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    body.map(|body| {
        let record: Record =
            serde_json::from_str(&body).map_err(|_| Error::Invalid("operation_state"))?;
        validate(&record)?;
        match record {
            Record::State(state) => Ok(state),
            _ => Err(Error::Invalid("operation_state")),
        }
    })
    .transpose()
}

pub(crate) fn initialize_in(tx: &Transaction<'_>, origin_id: &str) -> Result<(), Error> {
    if let Some(state) = state_in(tx)? {
        return if state.origin_id == origin_id {
            Ok(())
        } else {
            Err(Error::Invalid("operation_origin"))
        };
    }
    write(
        tx,
        Record::State(OperationState {
            revision: 1,
            epoch: 1,
            origin_id: origin_id.into(),
        }),
    )
}

pub(super) fn receipt_in(
    conn: &Connection,
    operation: &OperationKey,
) -> Result<Option<OperationReceipt>, Error> {
    let body: Option<String> = conn
        .query_row(
            "SELECT body FROM assistant_operation_receipts WHERE id=?1",
            [key(operation)],
            |row| row.get(0),
        )
        .optional()?;
    body.map(|body| {
        let record: Record =
            serde_json::from_str(&body).map_err(|_| Error::Invalid("operation_receipt"))?;
        validate(&record)?;
        match record {
            Record::Receipt(receipt)
                if receipt.epoch == operation.epoch && receipt.operation_id == operation.id =>
            {
                Ok(receipt)
            }
            _ => Err(Error::Invalid("operation_receipt")),
        }
    })
    .transpose()
}

pub(super) fn has_capacity(conn: &Connection) -> Result<bool, Error> {
    let (count, bytes): (usize, usize) = conn.query_row(
        "SELECT COUNT(*),COALESCE(SUM(bytes),0) FROM assistant_operation_receipts",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(count < MAX_RECEIPTS && bytes <= MAX_BYTES - MAX_RECEIPT_BYTES - 128)
}

pub(crate) fn validate_inventory_in(conn: &Connection) -> Result<(), Error> {
    let state = state_in(conn)?;
    let (count, bytes): (usize, usize) = conn.query_row(
        "SELECT COUNT(*),COALESCE(SUM(bytes),0) FROM assistant_operation_receipts",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if count > MAX_RECEIPTS || bytes > MAX_BYTES {
        return Err(Error::Capacity("operation_receipts"));
    }
    let mut statement = conn.prepare("SELECT id,body FROM assistant_operation_receipts")?;
    for row in statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })? {
        let (id, body) = row?;
        let record: Record =
            serde_json::from_str(&body).map_err(|_| Error::Invalid("operation_receipt"))?;
        validate(&record)?;
        match record {
            Record::Receipt(ref receipt)
                if id == record_key(&record)
                    && state
                        .as_ref()
                        .is_some_and(|state| state.epoch == receipt.epoch) => {}
            _ => return Err(Error::Invalid("operation_epoch")),
        }
    }
    Ok(())
}
