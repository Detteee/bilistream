use rusqlite::{params, OptionalExtension};

use super::*;

pub(crate) fn initialize(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS assistant_rules (
        id TEXT PRIMARY KEY, audience TEXT NOT NULL, enabled INTEGER NOT NULL, deleted INTEGER NOT NULL,
        revision INTEGER NOT NULL, bytes INTEGER NOT NULL, meta_json TEXT NOT NULL, digest TEXT NOT NULL, body TEXT NOT NULL
      );
      CREATE INDEX IF NOT EXISTS assistant_rules_scope ON assistant_rules(audience,enabled,deleted);
      CREATE VIEW IF NOT EXISTS assistant_rule_inventory AS SELECT id,bytes,meta_json,digest,body FROM assistant_rules;")?;
    Ok(())
}

pub(super) fn metadata(rule: &Rule, body: &str) -> knowledge::DocMeta {
    knowledge::DocMeta {
        id: format!("rules_{}", rule.id),
        title: String::new(),
        filename: String::new(),
        created_at: rule.created_at,
        bytes: body.len() as u64,
        chunk_count: 0,
        scope: knowledge::Scope::local_ids(Vec::new()),
        source_pack: String::new(),
        source_path: String::new(),
        pack_version: String::new(),
        kind: knowledge::DocKind::Rule,
        revision: rule.revision,
        updated_at: rule.updated_at,
        publication: None,
    }
}

pub(super) fn get_in(conn: &Connection, id: &str) -> Result<Option<Rule>, Error> {
    let body: Option<String> = conn
        .query_row(
            "SELECT body FROM assistant_rules WHERE id=?1",
            [format!("rules_{id}")],
            |row| row.get(0),
        )
        .optional()?;
    body.map(|body| {
        let rule: Rule =
            serde_json::from_str(&body).map_err(|_| Error::Invalid("assistant_rule"))?;
        validate(&rule)?;
        if rule.id != id {
            return Err(Error::Invalid("rule_identity"));
        }
        Ok(rule)
    })
    .transpose()
}

pub(super) fn list_in(conn: &Connection, deleted: bool) -> Result<Vec<Rule>, Error> {
    let mut statement = conn
        .prepare("SELECT body FROM assistant_rules WHERE ?1 OR deleted=0 ORDER BY id LIMIT ?2")?;
    let rows = statement.query_map(params![deleted, MAX_RULES + 1], |row| {
        row.get::<_, String>(0)
    })?;
    let result = rows
        .map(|row| {
            let rule: Rule =
                serde_json::from_str(&row?).map_err(|_| Error::Invalid("assistant_rule"))?;
            validate(&rule)?;
            Ok(rule)
        })
        .collect::<Result<Vec<_>, Error>>()?;
    if result.len() > MAX_RULES {
        return Err(Error::Capacity("assistant_rules"));
    }
    Ok(result)
}

pub(super) fn save_in(tx: &Transaction<'_>, rule: &Rule) -> Result<(), Error> {
    validate(rule)?;
    let body = serde_json::to_string(rule).map_err(|_| Error::Invalid("assistant_rule"))?;
    let meta = metadata(rule, &body);
    let raw = serde_json::to_string(&meta).map_err(|_| Error::Invalid("rule_metadata"))?;
    let digest = knowledge::replication::document_digest(&raw, &body);
    store(tx, rule, &meta, &raw, &body, &digest)?;
    validate_inventory_in(tx)
}

fn store(
    tx: &Transaction<'_>,
    rule: &Rule,
    meta: &knowledge::DocMeta,
    raw: &str,
    body: &str,
    digest: &str,
) -> Result<(), Error> {
    let audience =
        serde_json::to_string(&rule.audience).map_err(|_| Error::Invalid("rule_scope"))?;
    tx.execute("INSERT INTO assistant_rules(id,audience,enabled,deleted,revision,bytes,meta_json,digest,body)
      VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(id) DO UPDATE SET audience=excluded.audience,
      enabled=excluded.enabled,deleted=excluded.deleted,revision=excluded.revision,bytes=excluded.bytes,
      meta_json=excluded.meta_json,digest=excluded.digest,body=excluded.body",
      params![meta.id,audience,rule.enabled,rule.deleted,rule.revision,body.len(),raw,digest,body])?;
    Ok(())
}

pub(crate) fn restore_in(
    tx: &Transaction<'_>,
    meta: &knowledge::DocMeta,
    body: &str,
    digest: &str,
) -> Result<(), Error> {
    let rule: Rule = serde_json::from_str(body).map_err(|_| Error::Invalid("assistant_rule"))?;
    validate(&rule)?;
    let raw = serde_json::to_string(meta).map_err(|_| Error::Invalid("rule_metadata"))?;
    if *meta != metadata(&rule, body)
        || knowledge::replication::document_digest(&raw, body) != digest
    {
        return Err(Error::Invalid("rule_metadata"));
    }
    store(tx, &rule, meta, &raw, body, digest)
}

pub(crate) fn retain_staged_in(tx: &Transaction<'_>) -> Result<(), Error> {
    tx.execute(
        "DELETE FROM assistant_rules WHERE id NOT IN (SELECT id FROM knowledge_staging)",
        [],
    )?;
    Ok(())
}

pub(crate) fn validate_inventory_in(conn: &Connection) -> Result<(), Error> {
    let (count, bytes): (usize, usize) = conn.query_row(
        "SELECT COUNT(*),COALESCE(SUM(bytes),0) FROM assistant_rules",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if count > MAX_RULES || bytes > MAX_TOTAL_BYTES {
        return Err(Error::Capacity("assistant_rules"));
    }
    list_in(conn, true)?;
    Ok(())
}
