//! One-time conversion of the installed learning envelope into plugin-owned tables.
//! The parent transition owns admission fencing, durable checkpoints and Store publication.
use crate::notify::assistant_operations as operations;
use rusqlite::{Connection, Transaction};
use serde::{Deserialize, Serialize};

use super::*;
use crate::notify::assistant_error::Error;
use crate::notify::llm::knowledge;

const KINDS: &str =
    "('plugin_registry','plugin_source','plugin_artwork','character_design','design_default')";
const MAX_ROWS: usize = 1 + MAX_SOURCE_RECORDS + 4096 + 1024 + MAX_CHARACTERS;
const MAX_BYTES: usize =
    MAX_REGISTRY_BYTES + MAX_SOURCE_BYTES + MAX_ARTWORK_BYTES + MAX_DESIGN_BYTES + 256 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PluginTransition {
    pub source_digest: String,
    pub target_digest: String,
    pub records: Vec<PluginRecord>,
    pub image: Option<PluginRegistry>,
}

/// The old shared image settings are read once into a typed, recorded target.
/// Current configuration never owns these settings after this conversion.
pub(crate) fn prepare_image(
    conn: &Connection,
    plan: &mut PluginTransition,
    raw: Option<&crate::storage::Document>,
    at: u64,
) -> Result<(), Error> {
    if plan
        .records
        .iter()
        .any(|record| matches!(record, PluginRecord::Registry(_)))
        || storage::record_in(conn, "plugin_registry")?.is_some()
    {
        return Ok(());
    }
    let llm = raw.and_then(|document| document.value.get("llm"));
    let image: crate::notify::config::ImageGeneration = llm
        .and_then(|llm| llm.get("image_generation"))
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| Error::Invalid("plugin_image_transition"))?
        .unwrap_or_default();
    let routes = llm
        .and_then(|llm| llm.get("planner_routes"))
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| Error::Invalid("plugin_image_transition"))?
        .unwrap_or_default();
    image
        .validate()
        .map_err(|_| Error::Invalid("plugin_image_transition"))?;
    let settings = ImageSettings {
        planner_routes: routes,
        provider_id: image.provider_id,
        model_id: image.model_id,
        per_group_hourly: image.per_group_hourly,
    };
    settings.validate()?;
    let registry = storage::initial_registry(at, image.enabled, settings);
    validate_record(&PluginRecord::Registry(registry.clone()))?;
    plan.image = Some(registry);
    plan.target_digest = target_digest(&target_records(plan))?;
    Ok(())
}

fn target_records(plan: &PluginTransition) -> Vec<PluginRecord> {
    plan.records
        .iter()
        .cloned()
        .chain(plan.image.iter().cloned().map(PluginRecord::Registry))
        .collect()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyEnvelope {
    schema: u8,
    value: LegacyRecord,
}

#[derive(Deserialize)]
#[serde(
    tag = "record",
    content = "data",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum LegacyRecord {
    Plugin(PluginRecord),
}

fn encoded(record: &PluginRecord) -> Result<(knowledge::DocMeta, String, String), Error> {
    validate_record(record)?;
    let body =
        serde_json::to_string(record).map_err(|_| Error::Invalid("plugin_transition_record"))?;
    let meta = storage::metadata(record, &body);
    let raw =
        serde_json::to_string(&meta).map_err(|_| Error::Invalid("plugin_transition_metadata"))?;
    let digest = knowledge::replication::document_digest(&raw, &body);
    Ok((meta, body, digest))
}

fn target_digest(records: &[PluginRecord]) -> Result<String, Error> {
    if records.len() > MAX_ROWS {
        return Err(Error::Capacity("plugin_transition"));
    }
    let mut inventory = Vec::with_capacity(records.len());
    let mut bytes = 0;
    for record in records {
        let (meta, body, digest) = encoded(record)?;
        bytes += body.len();
        if bytes > MAX_BYTES {
            return Err(Error::Capacity("plugin_transition"));
        }
        inventory.push((meta.id, digest));
    }
    inventory.sort();
    if inventory.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(Error::Invalid("plugin_transition_duplicate"));
    }
    Ok(operations::hash_json(&inventory))
}

fn held_target_digest(conn: &Connection) -> Result<String, Error> {
    let mut statement =
        conn.prepare("SELECT id,kind,meta_json,digest,body FROM plugin_inventory ORDER BY id")?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ))
    })?;
    let mut inventory = Vec::new();
    for row in rows {
        let (id, kind, raw, digest, body) = row?;
        let record: PluginRecord =
            serde_json::from_str(&body).map_err(|_| Error::Invalid("plugin_transition_target"))?;
        let (meta, expected_body, expected_digest) = encoded(&record)?;
        if id != meta.id
            || kind != record.kind()
            || body != expected_body
            || serde_json::to_string(&meta).ok().as_ref() != Some(&raw)
            || digest != expected_digest
        {
            return Err(Error::Invalid("plugin_transition_target"));
        }
        inventory.push((id, digest));
    }
    Ok(operations::hash_json(&inventory))
}

pub(crate) fn preview_in(conn: &Connection) -> Result<PluginTransition, Error> {
    let (count, bytes): (usize, usize) = conn.query_row(
        &format!("SELECT COUNT(*),COALESCE(SUM(length(body)+length(meta_json)),0) FROM learning_records WHERE kind IN {KINDS}"),
        [], |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if count > MAX_ROWS || bytes > MAX_BYTES + MAX_ROWS * 1024 {
        return Err(Error::Capacity("plugin_transition"));
    }
    let mut statement = conn.prepare(&format!("SELECT id,kind,meta_json,digest,body FROM learning_records WHERE kind IN {KINDS} ORDER BY id"))?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
            row.get::<_, String>(4)?,
        ))
    })?;
    let mut source = Vec::with_capacity(count);
    let mut records = Vec::with_capacity(count);
    for row in rows {
        let (id, kind, raw, digest, body) = row?;
        let envelope: LegacyEnvelope =
            serde_json::from_str(&body).map_err(|_| Error::Invalid("plugin_transition_source"))?;
        let LegacyRecord::Plugin(record) = envelope.value;
        validate_record(&record)?;
        let mut expected = storage::metadata(&record, &body);
        expected.id = format!("learning_{}", record.key());
        expected.kind = knowledge::DocKind::Learning;
        if envelope.schema != 3
            || kind != record.kind()
            || id != expected.id
            || serde_json::to_string(&expected).ok().as_ref() != Some(&raw)
            || knowledge::replication::document_digest(&raw, &body) != digest
        {
            return Err(Error::Invalid("plugin_transition_source"));
        }
        source.push((id, kind, raw, digest, body));
        records.push(record);
    }
    Ok(PluginTransition {
        source_digest: operations::hash_json(&source),
        target_digest: target_digest(&records)?,
        records,
        image: None,
    })
}

/// Apply only the exact recorded preview, or acknowledge its exact already-committed
/// result. The caller must return errors from this transaction without committing.
pub(crate) fn apply_in(tx: &Transaction<'_>, plan: &PluginTransition) -> Result<bool, Error> {
    if !knowledge::replication::valid_receipt(&plan.source_digest)
        || target_digest(&target_records(plan))? != plan.target_digest
    {
        return Err(Error::Invalid("plugin_transition_plan"));
    }
    let current = preview_in(tx)?;
    if current.records.is_empty() && held_target_digest(tx)? == plan.target_digest {
        validate_inventory_in(tx)?;
        return Ok(false);
    }
    let existing: bool =
        tx.query_row("SELECT EXISTS(SELECT 1 FROM plugin_inventory)", [], |row| {
            row.get(0)
        })?;
    if current.source_digest != plan.source_digest || current.records != plan.records || existing {
        return Err(Error::Invalid("plugin_transition_changed"));
    }
    for record in &target_records(plan) {
        let (meta, body, digest) = encoded(record)?;
        storage::restore_in(tx, &meta, &body, &digest)?;
    }
    tx.execute(
        &format!("DELETE FROM learning_records WHERE kind IN {KINDS}"),
        [],
    )?;
    validate_inventory_in(tx)?;
    if held_target_digest(tx)? != plan.target_digest {
        return Err(Error::Invalid("plugin_transition_target"));
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
