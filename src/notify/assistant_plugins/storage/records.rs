//! Canonical plugin-owned SQL tables and finite replication inventory.
use rusqlite::{params, Connection, OptionalExtension, Transaction};

use super::*;

pub(crate) fn initialize(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS plugin_registry (
           id TEXT PRIMARY KEY, updated_at INTEGER NOT NULL, bytes INTEGER NOT NULL,
           meta_json TEXT NOT NULL, digest TEXT NOT NULL, body TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS plugin_sources (
           id TEXT PRIMARY KEY, updated_at INTEGER NOT NULL, bytes INTEGER NOT NULL,
           meta_json TEXT NOT NULL, digest TEXT NOT NULL, body TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS plugin_sources_owner ON plugin_sources(json_extract(body,'$.value.plugin_id'));
         CREATE TABLE IF NOT EXISTS plugin_artworks (
           id TEXT PRIMARY KEY, updated_at INTEGER NOT NULL, bytes INTEGER NOT NULL,
           meta_json TEXT NOT NULL, digest TEXT NOT NULL, body TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS plugin_artworks_reference ON plugin_artworks(
           json_extract(body,'$.value.reference.entry_id'),json_extract(body,'$.value.reference.revision'));
         CREATE TABLE IF NOT EXISTS character_designs (
           id TEXT PRIMARY KEY, updated_at INTEGER NOT NULL, bytes INTEGER NOT NULL,
           meta_json TEXT NOT NULL, digest TEXT NOT NULL, body TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS character_designs_character ON character_designs(json_extract(body,'$.value.character_id'));
         CREATE TABLE IF NOT EXISTS design_defaults (
           id TEXT PRIMARY KEY, updated_at INTEGER NOT NULL, bytes INTEGER NOT NULL,
           meta_json TEXT NOT NULL, digest TEXT NOT NULL, body TEXT NOT NULL
         );
         CREATE VIEW IF NOT EXISTS plugin_inventory AS
           SELECT 'plugin_registry' AS kind,* FROM plugin_registry
           UNION ALL SELECT 'plugin_source',* FROM plugin_sources
           UNION ALL SELECT 'plugin_artwork',* FROM plugin_artworks
           UNION ALL SELECT 'character_design',* FROM character_designs
           UNION ALL SELECT 'design_default',* FROM design_defaults;",
    )?;
    Ok(())
}

fn table(kind: &str) -> Result<&'static str, Error> {
    match kind {
        "plugin_registry" => Ok("plugin_registry"),
        "plugin_source" => Ok("plugin_sources"),
        "plugin_artwork" => Ok("plugin_artworks"),
        "character_design" => Ok("character_designs"),
        "design_default" => Ok("design_defaults"),
        _ => Err(Error::Invalid("plugin_record_kind")),
    }
}

fn decode(body: &str) -> Result<PluginRecord, Error> {
    let record = serde_json::from_str(body).map_err(|_| Error::Invalid("plugin_record"))?;
    validate_record(&record)?;
    Ok(record)
}

pub(crate) fn record_in(conn: &Connection, key: &str) -> Result<Option<PluginRecord>, Error> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT kind,body FROM plugin_inventory WHERE id=?1",
            [format!("plugin_{key}")],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    row.map(|(kind, body)| {
        let record = decode(&body)?;
        if record.key() != key || record.kind() != kind {
            return Err(Error::Invalid("plugin_record_identity"));
        }
        Ok(record)
    })
    .transpose()
}

pub(crate) fn metadata(record: &PluginRecord, body: &str) -> knowledge::DocMeta {
    knowledge::DocMeta {
        id: format!("plugin_{}", record.key()),
        title: String::new(),
        filename: String::new(),
        created_at: record.at(),
        bytes: body.len() as u64,
        chunk_count: 0,
        scope: knowledge::Scope::local_ids(Vec::new()),
        source_pack: String::new(),
        source_path: String::new(),
        pack_version: String::new(),
        kind: knowledge::DocKind::Plugin,
        publication: None,
        revision: record.revision(),
        updated_at: record.at(),
    }
}

pub(crate) fn save_in(tx: &Transaction<'_>, record: PluginRecord) -> Result<(), Error> {
    validate_record(&record)?;
    let body = serde_json::to_string(&record).map_err(|_| Error::Invalid("plugin_record"))?;
    let meta = metadata(&record, &body);
    let raw = serde_json::to_string(&meta).map_err(|_| Error::Invalid("plugin_metadata"))?;
    let digest = knowledge::replication::document_digest(&raw, &body);
    store_in(tx, &record, &meta, &raw, &body, &digest)?;
    enforce_caps(tx)
}

fn store_in(
    tx: &Transaction<'_>,
    record: &PluginRecord,
    meta: &knowledge::DocMeta,
    raw: &str,
    body: &str,
    digest: &str,
) -> Result<(), Error> {
    let table = table(record.kind())?;
    tx.execute(
        &format!(
            "INSERT INTO {table}(id,updated_at,bytes,meta_json,digest,body)
         VALUES (?1,?2,?3,?4,?5,?6) ON CONFLICT(id) DO UPDATE SET
         updated_at=excluded.updated_at,bytes=excluded.bytes,meta_json=excluded.meta_json,
         digest=excluded.digest,body=excluded.body"
        ),
        params![meta.id, record.at(), body.len() as i64, raw, digest, body],
    )?;
    Ok(())
}

pub(crate) fn restore_in(
    tx: &Transaction<'_>,
    meta: &knowledge::DocMeta,
    body: &str,
    digest: &str,
) -> Result<(), Error> {
    let record = decode(body)?;
    let expected = metadata(&record, body);
    let raw = serde_json::to_string(meta).map_err(|_| Error::Invalid("plugin_metadata"))?;
    if &expected != meta || knowledge::replication::document_digest(&raw, body) != digest {
        return Err(Error::Invalid("plugin_metadata"));
    }
    store_in(tx, &record, meta, &raw, body, digest)
}

pub(crate) fn retain_staged_in(tx: &Transaction<'_>) -> Result<(), Error> {
    for table in [
        "plugin_registry",
        "plugin_sources",
        "plugin_artworks",
        "character_designs",
        "design_defaults",
    ] {
        tx.execute(
            &format!("DELETE FROM {table} WHERE id NOT IN (SELECT id FROM knowledge_staging)"),
            [],
        )?;
    }
    Ok(())
}

pub(super) fn enforce_caps(conn: &Connection) -> Result<(), Error> {
    for (kind, count, bytes) in [
        ("plugin_registry", 1, MAX_REGISTRY_BYTES),
        ("plugin_source", MAX_SOURCE_RECORDS, MAX_SOURCE_BYTES),
        ("plugin_artwork", 4096, MAX_ARTWORK_BYTES),
        ("character_design", 1024, MAX_DESIGN_BYTES),
        ("design_default", MAX_CHARACTERS, 256 * 1024),
    ] {
        let (actual_count, actual_bytes): (u64, u64) = conn.query_row(
            &format!(
                "SELECT COUNT(*),COALESCE(SUM(bytes),0) FROM {}",
                table(kind)?
            ),
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if actual_count > count as u64 || actual_bytes > bytes as u64 {
            return Err(Error::Capacity(kind));
        }
    }
    Ok(())
}

pub(crate) fn sources_in(conn: &Connection, plugin: &str) -> Result<Vec<PluginSource>, Error> {
    let mut statement = conn.prepare("SELECT body FROM plugin_sources WHERE json_extract(body,'$.value.plugin_id')=?1 ORDER BY updated_at DESC,id DESC LIMIT ?2")?;
    let rows = statement.query_map(params![plugin, MAX_CHARACTERS + 2], |row| {
        row.get::<_, String>(0)
    })?;
    let sources = rows
        .map(|row| match decode(&row?)? {
            PluginRecord::Source(source) => Ok(source),
            _ => Err(Error::Invalid("plugin_source")),
        })
        .collect::<Result<Vec<_>, _>>()?;
    if sources.len() > MAX_CHARACTERS + 1 {
        return Err(Error::Capacity("plugin_source"));
    }
    Ok(sources)
}

pub(crate) fn remove_sources_in(tx: &Transaction<'_>, plugin: &str) -> Result<(), Error> {
    tx.execute(
        "DELETE FROM plugin_sources WHERE json_extract(body,'$.value.plugin_id')=?1",
        [plugin],
    )?;
    Ok(())
}

pub(crate) fn records_in(
    conn: &Connection,
    kind: &str,
    limit: usize,
) -> Result<Vec<PluginRecord>, Error> {
    let mut statement = conn.prepare(&format!(
        "SELECT body FROM {} ORDER BY updated_at DESC,id DESC LIMIT ?1",
        table(kind)?
    ))?;
    let rows = statement.query_map([limit.min(8193) as i64], |row| row.get::<_, String>(0))?;
    rows.map(|row| {
        let record = decode(&row?)?;
        if record.kind() != kind {
            return Err(Error::Invalid("plugin_record_kind"));
        }
        Ok(record)
    })
    .collect()
}
