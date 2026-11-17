//! Reads only the installed predecessor format; ordinary operations never decode it.
use rusqlite::{params, OptionalExtension};

use super::*;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OperationTransition {
    pub source_digest: String,
    pub target_digest: String,
    pub state: Option<OperationState>,
    pub receipts: Vec<OperationReceipt>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyEnvelope {
    schema: u8,
    value: LegacyReceipt,
}

#[derive(Deserialize)]
#[serde(
    tag = "record",
    content = "data",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum LegacyReceipt {
    Operation(OperationReceipt),
}

fn encoded(record: &Record) -> Result<(knowledge::DocMeta, String, String), Error> {
    let body = encode(record)?;
    let meta = storage::metadata(record, &body);
    let raw = encode(&meta)?;
    let digest = knowledge::replication::document_digest(&raw, &body);
    Ok((meta, body, digest))
}

fn records(plan: &OperationTransition) -> Result<Vec<Record>, Error> {
    if plan.receipts.len() > MAX_RECEIPTS || encode(&plan.receipts)?.len() > MAX_BYTES {
        return Err(Error::Capacity("operation_transition"));
    }
    if plan.state.as_ref().is_some_and(|state| {
        state.revision == 0
            || state.revision > i64::MAX as u64
            || state.epoch == 0
            || state.epoch > i64::MAX as u64
            || !valid_origin(&state.origin_id)
    }) {
        return Err(Error::Invalid("operation_transition_state"));
    }
    let mut result = plan
        .state
        .clone()
        .map(Record::State)
        .into_iter()
        .collect::<Vec<_>>();
    for receipt in &plan.receipts {
        validate_receipt(receipt)?;
        if plan
            .state
            .as_ref()
            .is_none_or(|state| state.epoch != receipt.epoch)
        {
            return Err(Error::Invalid("operation_transition_epoch"));
        }
        result.push(Record::Receipt(receipt.clone()));
    }
    Ok(result)
}

fn target_digest(plan: &OperationTransition) -> Result<String, Error> {
    let mut inventory = records(plan)?
        .iter()
        .map(|record| encoded(record).map(|(meta, _, digest)| (meta.id, digest)))
        .collect::<Result<Vec<_>, _>>()?;
    inventory.sort();
    if inventory.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(Error::Invalid("operation_transition_duplicate"));
    }
    Ok(hash_json(&inventory))
}

fn held_target_digest(conn: &Connection) -> Result<String, Error> {
    let mut statement = conn.prepare(
        "SELECT id,meta_json,digest,body FROM assistant_operation_inventory ORDER BY id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut inventory = Vec::new();
    for row in rows {
        let (id, raw, digest, body) = row?;
        let record: Record = serde_json::from_str(&body)
            .map_err(|_| Error::Invalid("operation_transition_target"))?;
        let (meta, expected_body, expected_digest) = encoded(&record)?;
        if meta.id != id
            || encode(&meta)? != raw
            || expected_digest != digest
            || body != expected_body
        {
            return Err(Error::Invalid("operation_transition_target"));
        }
        inventory.push((id, digest));
    }
    Ok(hash_json(&inventory))
}

pub(crate) fn preview_in(conn: &Connection) -> Result<OperationTransition, Error> {
    let source_state: Option<(String,String,String)> = conn.query_row(
        "SELECT meta_json,digest,body FROM learning_records WHERE id='learning_lifecycle' AND kind='lifecycle'",
        [], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
    ).optional()?;
    let state = source_state
        .as_ref()
        .map(|(raw, digest, body)| {
            let value: serde_json::Value = serde_json::from_str(body)
                .map_err(|_| Error::Invalid("operation_transition_lifecycle"))?;
            let epoch = value
                .pointer("/value/data/operation_epoch")
                .and_then(|v| v.as_u64())
                .ok_or(Error::Invalid("operation_transition_epoch"))?;
            let origin_id = value
                .pointer("/value/data/publication_origin_id")
                .and_then(|v| v.as_str())
                .ok_or(Error::Invalid("operation_transition_origin"))?;
            if value.get("schema").and_then(|v| v.as_u64()) != Some(3)
                || value.pointer("/value/record").and_then(|v| v.as_str()) != Some("lifecycle")
                || knowledge::replication::document_digest(raw, body) != *digest
                || epoch == 0
                || epoch > i64::MAX as u64
                || !valid_origin(origin_id)
            {
                return Err(Error::Invalid("operation_transition_lifecycle"));
            }
            Ok(OperationState {
                revision: 1,
                epoch,
                origin_id: origin_id.into(),
            })
        })
        .transpose()?;
    let (count,bytes):(usize,usize) = conn.query_row("SELECT COUNT(*),COALESCE(SUM(length(body)),0) FROM learning_records WHERE kind='operation'", [], |row|Ok((row.get(0)?,row.get(1)?)))?;
    if count > MAX_RECEIPTS || bytes > MAX_BYTES {
        return Err(Error::Capacity("operation_transition"));
    }
    let mut statement = conn.prepare(
        "SELECT id,meta_json,digest,body FROM learning_records WHERE kind='operation' ORDER BY id",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut source = Vec::new();
    let mut receipts = Vec::new();
    for row in rows {
        let (id, raw, digest, body) = row?;
        let envelope: LegacyEnvelope = serde_json::from_str(&body)
            .map_err(|_| Error::Invalid("operation_transition_receipt"))?;
        let LegacyReceipt::Operation(receipt) = envelope.value;
        validate_receipt(&receipt)?;
        let record = Record::Receipt(receipt.clone());
        let mut expected = storage::metadata(&record, &body);
        expected.id = format!(
            "learning_lo_{}",
            hash_json(&(receipt.epoch, &receipt.operation_id))
        );
        expected.kind = knowledge::DocKind::Learning;
        if envelope.schema != 3
            || expected.id != id
            || encode(&expected)? != raw
            || knowledge::replication::document_digest(&raw, &body) != digest
            || state
                .as_ref()
                .is_none_or(|state| state.epoch != receipt.epoch)
        {
            return Err(Error::Invalid("operation_transition_receipt"));
        }
        source.push((id, raw, digest, body));
        receipts.push(receipt);
    }
    let mut plan = OperationTransition {
        source_digest: hash_json(&(source_state, source)),
        target_digest: String::new(),
        state,
        receipts,
    };
    plan.target_digest = target_digest(&plan)?;
    Ok(plan)
}

pub(crate) fn apply_in(tx: &Transaction<'_>, plan: &OperationTransition) -> Result<bool, Error> {
    if !knowledge::replication::valid_receipt(&plan.source_digest)
        || target_digest(plan)? != plan.target_digest
    {
        return Err(Error::Invalid("operation_transition_plan"));
    }
    let current = preview_in(tx)?;
    if current.receipts.is_empty() && held_target_digest(tx)? == plan.target_digest {
        validate_inventory_in(tx)?;
        return Ok(false);
    }
    let existing: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM assistant_operation_inventory)",
        [],
        |row| row.get(0),
    )?;
    if current != *plan || existing {
        return Err(Error::Invalid("operation_transition_changed"));
    }
    for record in records(plan)? {
        storage::write(tx, record)?;
    }
    tx.execute(
        "DELETE FROM learning_records WHERE kind='operation'",
        params![],
    )?;
    validate_inventory_in(tx)?;
    if held_target_digest(tx)? != plan.target_digest {
        return Err(Error::Invalid("operation_transition_target"));
    }
    Ok(true)
}
