//! Converts current publication metadata and denies discarded local learned roots.
use rusqlite::{params, Transaction};

use super::*;

#[cfg(test)]
pub(crate) mod tests;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PublicationTransition {
    pub source_digest: String,
    pub target_digest: String,
    pub publications: Vec<DocumentPublication>,
    pub denied_roots: Vec<RootOrigin>,
    pub at: u64,
}

fn converted(mut raw: serde_json::Value) -> Result<DocumentPublication, DomainError> {
    if let Some(routes) = raw
        .get_mut("routes")
        .and_then(serde_json::Value::as_array_mut)
    {
        for route in routes {
            let kind = route
                .get("claim_kind")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| invalid("publication_transition_route"))?;
            let kind = match kind {
                "knowledge" => "fact",
                "glossary" => "term",
                _ => return Err(invalid("publication_transition_route")),
            };
            route["claim_kind"] = serde_json::json!(kind);
            route["predicate"] = serde_json::json!(kind);
        }
    }
    let publication: DocumentPublication =
        serde_json::from_value(raw).map_err(|_| invalid("publication_transition_source"))?;
    publication.validate()?;
    Ok(publication)
}

fn target_digest(plan: &PublicationTransition) -> Result<String, DomainError> {
    let mut inventory = Vec::new();
    let records = plan
        .publications
        .iter()
        .cloned()
        .map(storage::Record::Document)
        .chain(
            plan.denied_roots
                .iter()
                .cloned()
                .map(|root| storage::Record::RootDenied {
                    root,
                    reason: "learning_reset".into(),
                    at: plan.at,
                }),
        );
    for record in records {
        let body = serde_json::to_string(&record).map_err(|_| invalid("publication_record"))?;
        let meta = storage::metadata(&record, &body);
        let raw = serde_json::to_string(&meta).map_err(|_| invalid("publication_metadata"))?;
        inventory.push((
            meta.id,
            super::super::replication::document_digest(&raw, &body),
        ));
    }
    inventory.sort();
    if inventory.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(invalid("publication_transition_duplicate"));
    }
    Ok(operations::hash_json(&inventory))
}

fn held_digest(conn: &Connection) -> Result<String, DomainError> {
    let mut statement = conn.prepare("SELECT id,digest FROM publication_inventory ORDER BY id")?;
    let inventory = statement
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(operations::hash_json(&inventory))
}

pub(crate) fn preview_in(conn: &Connection, at: u64) -> Result<PublicationTransition, DomainError> {
    let mut statement=conn.prepare("SELECT id,meta_json,digest,body FROM learning_records WHERE kind='document_publication' ORDER BY id LIMIT 1025")?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut source = Vec::new();
    let mut publications = Vec::new();
    let mut roots = BTreeSet::new();
    let mut bytes = 0;
    for row in rows {
        let (id, raw, digest, body) = row?;
        bytes += body.len();
        if publications.len() == lineage::MAX_PUBLICATIONS
            || bytes > lineage::MAX_TOTAL_METADATA_BYTES
        {
            return Err(DomainError::Capacity("publication_transition"));
        }
        let envelope: serde_json::Value =
            serde_json::from_str(&body).map_err(|_| invalid("publication_transition_source"))?;
        let value = envelope
            .pointer("/value/data")
            .cloned()
            .ok_or_else(|| invalid("publication_transition_source"))?;
        if envelope.get("schema").and_then(|v| v.as_u64()) != Some(3)
            || envelope.pointer("/value/record").and_then(|v| v.as_str())
                != Some("document_publication")
            || super::super::replication::document_digest(&raw, &body) != digest
        {
            return Err(invalid("publication_transition_source"));
        }
        let publication = converted(value)?;
        if id != format!("learning_{}", lineage::record_id(&publication.document_id)) {
            return Err(invalid("publication_transition_identity"));
        }
        let meta: super::super::DocMeta =
            serde_json::from_str(&raw).map_err(|_| invalid("publication_transition_metadata"))?;
        if meta.id != id
            || meta.kind != DocKind::Learning
            || meta.bytes != body.len() as u64
            || meta.revision != publication.metadata_revision
            || meta.created_at != publication.metadata_revision
            || meta.updated_at != publication.metadata_revision
            || !meta.title.is_empty()
            || !meta.filename.is_empty()
            || meta.chunk_count != 0
            || meta.scope != Scope::local_ids(vec![])
            || !meta.source_pack.is_empty()
            || !meta.source_path.is_empty()
            || !meta.pack_version.is_empty()
            || meta.publication.is_some()
        {
            return Err(invalid("publication_transition_metadata"));
        }
        let doc = documents::read(conn, &publication.document_id)?
            .ok_or_else(|| invalid("publication_transition_document"))?;
        if doc.meta.publication.as_deref()
            != Some(lineage::record_id(&publication.document_id).as_str())
            || doc.meta.revision != publication.document_revision
        {
            return Err(invalid("publication_transition_document"));
        }
        publication.validate_body(&doc.body)?;
        for block in &publication.blocks {
            if let Origin::Local { root, .. } = &block.origin {
                roots.insert(root.clone());
            }
        }
        source.push((id, raw, digest, body));
        publications.push(publication);
    }
    if roots.len() > lineage::MAX_TOTAL_BLOCKS {
        return Err(DomainError::Capacity("publication_transition"));
    }
    let mut plan = PublicationTransition {
        source_digest: operations::hash_json(&source),
        target_digest: String::new(),
        publications,
        denied_roots: roots.into_iter().collect(),
        at,
    };
    plan.target_digest = target_digest(&plan)?;
    Ok(plan)
}

pub(crate) fn apply_in(
    tx: &Transaction<'_>,
    plan: &PublicationTransition,
) -> Result<bool, DomainError> {
    if !super::super::replication::valid_receipt(&plan.source_digest)
        || target_digest(plan)? != plan.target_digest
    {
        return Err(invalid("publication_transition_plan"));
    }
    let current = preview_in(tx, plan.at)?;
    if current.publications.is_empty() && held_digest(tx)? == plan.target_digest {
        validate_inventory_in(tx)?;
        return Ok(false);
    }
    let any: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM publication_inventory)",
        [],
        |row| row.get(0),
    )?;
    if current != *plan || any {
        return Err(invalid("publication_transition_changed"));
    }
    for publication in &plan.publications {
        storage::write_in(tx, &storage::Record::Document(publication.clone()))?;
    }
    for root in &plan.denied_roots {
        storage::write_in(
            tx,
            &storage::Record::RootDenied {
                root: root.clone(),
                reason: "learning_reset".into(),
                at: plan.at,
            },
        )?;
    }
    tx.execute(
        "DELETE FROM learning_records WHERE kind='document_publication'",
        params![],
    )?;
    validate_inventory_in(tx)?;
    if held_digest(tx)? != plan.target_digest {
        return Err(invalid("publication_transition_target"));
    }
    Ok(true)
}
