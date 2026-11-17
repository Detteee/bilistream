//! Exact predecessor removal after retained domains have been copied. Budget
//! events are actual attempts and survive both conversion and epoch reset.
use super::*;
use crate::notify::llm::learner::storage::{self as runs, Attempt};
use rusqlite::{Connection, Transaction};

const MAX_ROWS: usize = 32768;
const MAX_BYTES: usize = 64 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct LearningReset {
    pub source_digest: String,
    pub inventory: Vec<(String, String)>,
    pub attempts: Vec<Attempt>,
    /// Exact predecessor batches that had not reached a known final outcome.
    /// They remain only in this sealed transition checkpoint with an unknown
    /// retirement outcome; no model work or usage is replayed.
    pub unfinished: Vec<PreservedBatch>,
    pub target_occupied: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreservedBatch {
    pub id: String,
    pub digest: String,
    pub body: String,
    pub retirement_status: String,
}

pub(super) fn prepare(conn: &Connection) -> io::Result<LearningReset> {
    let mut statement = conn.prepare("SELECT id,kind,bytes,meta_json,digest,body FROM learning_records ORDER BY id LIMIT 32769").map_err(domain)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, usize>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .map_err(domain)?;
    let mut inventory = Vec::new();
    let mut attempts = Vec::new();
    let mut unfinished = Vec::new();
    let mut bytes = 0usize;
    for row in rows {
        let (id, kind, size, raw, digest, body) = row.map_err(domain)?;
        bytes = bytes
            .checked_add(body.len())
            .ok_or_else(|| invalid("assistant_reset_capacity"))?;
        if inventory.len() == MAX_ROWS || bytes > MAX_BYTES {
            return Err(invalid("assistant_reset_capacity"));
        }
        let meta: knowledge::DocMeta = serde_json::from_str(&raw).map_err(domain)?;
        let envelope: serde_json::Value = serde_json::from_str(&body).map_err(domain)?;
        let record = envelope
            .pointer("/value/record")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| invalid("assistant_reset_source"))?;
        let plugin = matches!(
            kind.as_str(),
            "plugin_registry"
                | "plugin_source"
                | "plugin_artwork"
                | "character_design"
                | "design_default"
        );
        if envelope.get("schema").and_then(serde_json::Value::as_u64) != Some(3)
            || if plugin {
                record != "plugin"
            } else {
                record != kind
            }
            || !matches!(
                record,
                "entry"
                    | "evidence"
                    | "change"
                    | "batch"
                    | "fence"
                    | "denial"
                    | "budget"
                    | "deletion"
                    | "clear_head"
                    | "lifecycle"
                    | "retired"
                    | "document_publication"
                    | "operation"
                    | "plugin"
            )
            || meta.id != id
            || !id.starts_with("learning_")
            || meta.kind != knowledge::DocKind::Learning
            || size != body.len()
            || meta.bytes != body.len() as u64
            || knowledge::replication::document_digest(&raw, &body) != digest
        {
            return Err(invalid("assistant_reset_source"));
        }
        let data = envelope
            .pointer("/value/data")
            .ok_or_else(|| invalid("assistant_reset_source"))?;
        match record {
            "budget" => {
                if id != "learning_budget" {
                    return Err(invalid("assistant_reset_budget"));
                }
                attempts = serde_json::from_value(data.clone()).map_err(domain)?;
                if attempts.len() > 2400
                    || attempts.iter().any(|attempt: &Attempt| {
                        attempt.at == 0
                            || attempt.at > i64::MAX as u64
                            || !knowledge::replication::valid_receipt(&attempt.source)
                    })
                {
                    return Err(invalid("assistant_reset_budget"));
                }
            }
            "batch" => {
                let results = data
                    .get("results")
                    .and_then(serde_json::Value::as_array)
                    .ok_or_else(|| invalid("assistant_reset_batch"))?;
                if data
                    .get("finished_at")
                    .and_then(serde_json::Value::as_u64)
                    .is_none()
                    || data
                        .get("usage_complete")
                        .and_then(serde_json::Value::as_bool)
                        != Some(true)
                    || results.iter().any(|step| {
                        step.get("status").and_then(serde_json::Value::as_str) == Some("pending")
                    })
                {
                    if body.len() > 36 * 1024 || unfinished.len() == 68 {
                        return Err(invalid("assistant_reset_batch"));
                    }
                    unfinished.push(PreservedBatch {
                        id: id.clone(),
                        digest: digest.clone(),
                        body: body.clone(),
                        retirement_status: "unknown".into(),
                    });
                }
            }
            _ => {}
        }
        inventory.push((id, digest));
    }
    let target_occupied: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM learned_inventory UNION ALL SELECT 1 FROM learning_runs UNION ALL SELECT 1 FROM learning_accounting WHERE id!='learning_run_state')", [], |row| row.get(0)).map_err(domain)?;
    Ok(LearningReset {
        source_digest: operations::hash_json(&inventory),
        inventory,
        attempts,
        unfinished,
        target_occupied,
    })
}

pub(super) fn verify_before_in(conn: &Connection, plan: &LearningReset) -> io::Result<()> {
    if plan.target_occupied || prepare(conn)? != *plan {
        return Err(stale());
    }
    Ok(())
}

/// The coordinator has verified the complete original receipt in this same
/// transaction. Retained converters may remove rows but cannot introduce any.
pub(super) fn apply_in(tx: &Transaction<'_>, plan: &LearningReset, at: u64) -> io::Result<()> {
    if plan.source_digest != operations::hash_json(&plan.inventory) || plan.target_occupied {
        return Err(invalid("assistant_reset_plan"));
    }
    let remaining = prepare(tx)?;
    if remaining.target_occupied
        || remaining.attempts != plan.attempts
        || remaining.unfinished != plan.unfinished
        || remaining
            .inventory
            .iter()
            .any(|row| plan.inventory.binary_search(row).is_err())
    {
        return Err(stale());
    }
    let retained: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM learning_records WHERE kind IN ('plugin_registry','plugin_source','plugin_artwork','character_design','design_default','operation','document_publication') OR (kind='entry' AND json_extract(body,'$.value.data.value.kind') IN ('character_profile','character_association','admin_rule')))", [], |row| row.get(0)).map_err(domain)?;
    if retained {
        return Err(invalid("assistant_reset_retained_domain"));
    }
    runs::import_budget_in(tx, plan.attempts.clone(), at).map_err(domain)?;
    runs::reset_at_in(tx, at).map_err(domain)?;
    tx.execute_batch("DROP TABLE learning_fts; DROP TABLE learning_records;")
        .map_err(domain)?;
    Ok(())
}
