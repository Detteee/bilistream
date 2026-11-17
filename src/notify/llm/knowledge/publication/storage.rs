use rusqlite::{params, OptionalExtension, Transaction};

use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "record",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
pub(super) enum Record {
    Document(DocumentPublication),
    RootDenied {
        root: RootOrigin,
        reason: String,
        at: u64,
    },
}

pub(crate) fn initialize(conn: &Connection) -> Result<(), DomainError> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS document_publications (
       id TEXT PRIMARY KEY,bytes INTEGER NOT NULL,meta_json TEXT NOT NULL,digest TEXT NOT NULL,body TEXT NOT NULL
     );
     CREATE TABLE IF NOT EXISTS publication_root_denials (
       id TEXT PRIMARY KEY,bytes INTEGER NOT NULL,meta_json TEXT NOT NULL,digest TEXT NOT NULL,body TEXT NOT NULL
     );
     CREATE VIEW IF NOT EXISTS publication_inventory AS
       SELECT * FROM document_publications UNION ALL SELECT * FROM publication_root_denials;")?;
    Ok(())
}

fn key(record: &Record) -> String {
    match record {
        Record::Document(publication) => format!(
            "publication_doc_{}",
            operations::hash_json(&publication.document_id)
        ),
        Record::RootDenied { root, .. } => {
            format!("publication_root_{}", operations::hash_json(root))
        }
    }
}

fn validate(record: &Record) -> Result<(), DomainError> {
    match record {
        Record::Document(publication) => publication.validate().map_err(DomainError::from),
        Record::RootDenied { root, reason, at } => {
            root.validate()?;
            if reason != "learning_reset" || *at == 0 || *at > i64::MAX as u64 {
                return Err(invalid("publication_root_denial"));
            }
            Ok(())
        }
    }
}

pub(super) fn metadata(record: &Record, body: &str) -> super::super::DocMeta {
    let (revision, at) = match record {
        Record::Document(value) => (value.metadata_revision, 0),
        Record::RootDenied { at, .. } => (1, *at),
    };
    super::super::DocMeta {
        id: key(record),
        title: String::new(),
        filename: String::new(),
        created_at: at,
        bytes: body.len() as u64,
        chunk_count: 0,
        scope: Scope::local_ids(vec![]),
        source_pack: String::new(),
        source_path: String::new(),
        pack_version: String::new(),
        kind: DocKind::Publication,
        revision,
        updated_at: at,
        publication: None,
    }
}

pub(super) fn write_in(tx: &Transaction<'_>, record: &Record) -> Result<(), DomainError> {
    validate(record)?;
    let body = serde_json::to_string(record).map_err(|_| invalid("publication_record"))?;
    let meta = metadata(record, &body);
    let raw = serde_json::to_string(&meta).map_err(|_| invalid("publication_metadata"))?;
    let digest = super::super::replication::document_digest(&raw, &body);
    store_in(tx, record, &meta, &raw, &body, &digest)
}

fn store_in(
    tx: &Transaction<'_>,
    record: &Record,
    meta: &super::super::DocMeta,
    raw: &str,
    body: &str,
    digest: &str,
) -> Result<(), DomainError> {
    let table = match record {
        Record::Document(_) => "document_publications",
        Record::RootDenied { .. } => "publication_root_denials",
    };
    let previous: Option<(String, String)> = tx
        .query_row(
            &format!("SELECT meta_json,body FROM {table} WHERE id=?1"),
            [&meta.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((old_meta, old_body)) = previous {
        let old_meta: super::super::DocMeta =
            serde_json::from_str(&old_meta).map_err(|_| invalid("publication_metadata"))?;
        if matches!(record, Record::RootDenied { .. }) && old_body != body
            || meta.revision < old_meta.revision
            || meta.revision == old_meta.revision && old_body != body
        {
            return Err(invalid("publication_record_downgrade"));
        }
    }
    tx.execute(&format!("INSERT INTO {table}(id,bytes,meta_json,digest,body)VALUES(?1,?2,?3,?4,?5)
      ON CONFLICT(id)DO UPDATE SET bytes=excluded.bytes,meta_json=excluded.meta_json,digest=excluded.digest,body=excluded.body"),params![meta.id,body.len(),raw,digest,body])?;
    Ok(())
}

pub(crate) fn restore_in(
    tx: &Transaction<'_>,
    meta: &super::super::DocMeta,
    body: &str,
    digest: &str,
) -> Result<(), DomainError> {
    let record: Record = serde_json::from_str(body).map_err(|_| invalid("publication_record"))?;
    validate(&record)?;
    let raw = serde_json::to_string(meta).map_err(|_| invalid("publication_metadata"))?;
    if *meta != metadata(&record, body)
        || super::super::replication::document_digest(&raw, body) != digest
    {
        return Err(invalid("publication_metadata"));
    }
    store_in(tx, &record, meta, &raw, body, digest)
}

pub(crate) fn retain_staged_in(tx: &Transaction<'_>) -> Result<(), DomainError> {
    let removed:bool=tx.query_row("SELECT EXISTS(SELECT 1 FROM publication_root_denials WHERE id NOT IN(SELECT id FROM knowledge_staging))",[],|row|row.get(0))?;
    if removed {
        return Err(invalid("publication_root_denial_removed"));
    }
    tx.execute(
        "DELETE FROM document_publications WHERE id NOT IN(SELECT id FROM knowledge_staging)",
        [],
    )?;
    Ok(())
}

pub(crate) fn get_in(
    conn: &Connection,
    id: &str,
) -> Result<Option<DocumentPublication>, DomainError> {
    let key = format!("publication_doc_{}", operations::hash_json(id));
    let body: Option<String> = conn
        .query_row(
            "SELECT body FROM document_publications WHERE id=?1",
            [key],
            |row| row.get(0),
        )
        .optional()?;
    body.map(|body| {
        let record: Record =
            serde_json::from_str(&body).map_err(|_| invalid("publication_record"))?;
        validate(&record)?;
        match record {
            Record::Document(publication) if publication.document_id == id => Ok(publication),
            _ => Err(invalid("publication_record")),
        }
    })
    .transpose()
}

pub(crate) fn list_in(conn: &Connection) -> Result<Vec<DocumentPublication>, DomainError> {
    let mut statement =
        conn.prepare("SELECT body FROM document_publications ORDER BY id LIMIT 1025")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    rows.map(|row| {
        let record: Record =
            serde_json::from_str(&row?).map_err(|_| invalid("publication_record"))?;
        validate(&record)?;
        match record {
            Record::Document(publication) => Ok(publication),
            _ => Err(invalid("publication_record")),
        }
    })
    .collect()
}

pub(crate) fn save_in(
    tx: &Transaction<'_>,
    publication: &DocumentPublication,
) -> Result<(), DomainError> {
    write_in(tx, &Record::Document(publication.clone()))?;
    validate_inventory_in(tx)
}

pub(crate) fn remove_in(tx: &Transaction<'_>, id: &str) -> Result<(), DomainError> {
    tx.execute(
        "DELETE FROM document_publications WHERE id=?1",
        [format!("publication_doc_{}", operations::hash_json(id))],
    )?;
    Ok(())
}

pub(crate) fn origin_in(conn: &Connection) -> Result<String, DomainError> {
    Ok(operations::state_in(conn)?
        .ok_or(DomainError::LifecycleInactive)?
        .origin_id)
}

pub(crate) fn root_denied_in(conn: &Connection, root: &RootOrigin) -> Result<bool, DomainError> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM publication_root_denials WHERE id=?1)",
        [format!("publication_root_{}", operations::hash_json(root))],
        |row| row.get(0),
    )?)
}

pub(crate) fn validate_inventory_in(conn: &Connection) -> Result<(), DomainError> {
    let publications = list_in(conn)?;
    let publication_bytes: usize = conn.query_row(
        "SELECT COALESCE(SUM(bytes),0) FROM document_publications",
        [],
        |row| row.get(0),
    )?;
    let (denials, bytes): (usize, usize) = conn.query_row(
        "SELECT COUNT(*),COALESCE(SUM(bytes),0) FROM publication_root_denials",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if publications.len() > lineage::MAX_PUBLICATIONS
        || publications.iter().map(|p| p.blocks.len()).sum::<usize>() > lineage::MAX_TOTAL_BLOCKS
        || publication_bytes > lineage::MAX_TOTAL_METADATA_BYTES
        || denials > lineage::MAX_TOTAL_BLOCKS
        || bytes > 8 * 1024 * 1024
    {
        return Err(DomainError::Capacity("publication_inventory"));
    }
    let mut statement =
        conn.prepare("SELECT id,bytes,meta_json,digest,body FROM publication_inventory")?;
    for row in statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, usize>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ))
    })? {
        let (id, bytes, raw, digest, body) = row?;
        let record: Record =
            serde_json::from_str(&body).map_err(|_| invalid("publication_record"))?;
        validate(&record)?;
        let expected = metadata(&record, &body);
        if key(&record) != id
            || bytes != body.len()
            || serde_json::to_string(&expected).map_err(|_| invalid("publication_metadata"))? != raw
            || super::super::replication::document_digest(&raw, &body) != digest
        {
            return Err(invalid("publication_metadata"));
        }
    }
    Ok(())
}
