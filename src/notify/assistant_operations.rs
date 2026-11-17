//! Bounded mutation outcomes shared by the assistant's concrete domains.
//! Receipts preserve unknown-result recovery independently of learned content.
mod storage;
#[cfg(test)]
mod tests;
mod transition;
mod types;
mod validation;

use rusqlite::{Connection, Transaction};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::notify::assistant_error::Error;
use crate::notify::llm::knowledge;
use crate::storage::Store;

pub(crate) use storage::{
    initialize, initialize_in, restore_in, retain_staged_in, state_in, validate_inventory_in,
};
pub(crate) use transition::{
    apply_in as apply_transition_in, preview_in as preview_transition_in, OperationTransition,
};
pub(crate) use types::*;
pub(crate) use validation::validate_receipt;

const MAX_RECEIPTS: usize = 128;
const MAX_RECEIPT_BYTES: usize = 8192;
const MAX_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OperationState {
    pub revision: u64,
    pub epoch: u64,
    pub origin_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    content = "value",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum Record {
    State(OperationState),
    Receipt(OperationReceipt),
}

pub(crate) fn hash_json(value: &(impl Serialize + ?Sized)) -> String {
    let bytes = serde_json::to_vec(value).expect("assistant domain types serialize to JSON");
    format!("{:x}", Sha256::digest(bytes))
}

fn encode(value: &impl Serialize) -> Result<String, Error> {
    serde_json::to_string(value).map_err(|_| Error::Invalid("operation_serialization"))
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn valid_origin(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn advance(value: u64) -> Result<u64, Error> {
    value
        .checked_add(1)
        .filter(|value| *value <= i64::MAX as u64)
        .ok_or(Error::Capacity("operation_revision"))
}

pub(crate) fn epoch_in(conn: &Connection) -> Result<u64, Error> {
    Ok(state_in(conn)?.map_or(0, |state| state.epoch))
}

pub(crate) fn operation_begin_in(
    conn: &Connection,
    key: &OperationKey,
    kind: &str,
    payload: &(impl Serialize + ?Sized),
) -> Result<Option<OperationReceipt>, Error> {
    if !valid_id(&key.id) || !valid_id(kind) || key.epoch == 0 || key.epoch > i64::MAX as u64 {
        return Err(Error::Invalid("operation"));
    }
    let state = state_in(conn)?.ok_or(Error::LifecycleInactive)?;
    if let Some(receipt) = storage::receipt_in(conn, key)? {
        return if receipt.operation_kind == kind
            && receipt.request_digest == hash_json(&(kind, payload))
        {
            Ok(Some(receipt))
        } else {
            Err(Error::OperationReused)
        };
    }
    if state.epoch != key.epoch {
        return Err(Error::OperationEpochChanged);
    }
    if !storage::has_capacity(conn)? {
        return Err(Error::Capacity("operation_receipts"));
    }
    Ok(None)
}

pub(crate) fn operation_finish_in(
    tx: &Transaction<'_>,
    key: &OperationKey,
    kind: &str,
    payload: &(impl Serialize + ?Sized),
    result: OperationResult,
) -> Result<OperationReceipt, Error> {
    if let Some(receipt) = operation_begin_in(tx, key, kind, payload)? {
        return Ok(receipt);
    }
    let receipt = OperationReceipt {
        epoch: key.epoch,
        operation_id: key.id.clone(),
        request_digest: hash_json(&(kind, payload)),
        operation_kind: kind.into(),
        at: crate::storage::now(),
        result,
    };
    validate_receipt(&receipt)?;
    storage::write(tx, Record::Receipt(receipt.clone()))?;
    validate_inventory_in(tx)?;
    Ok(receipt)
}

pub(crate) fn operation_receipt(
    store: &Store,
    key: &OperationKey,
) -> Result<OperationReceipt, Error> {
    let conn = knowledge::open(store)?;
    match storage::receipt_in(&conn, key)? {
        Some(receipt) => Ok(receipt),
        None if state_in(&conn)?.is_some_and(|state| state.epoch != key.epoch) => {
            Err(Error::ReceiptExpired)
        }
        None => Err(Error::NotFound),
    }
}

pub(crate) fn ensure_operation_capacity(
    store: &Store,
    key: &OperationKey,
    current: &dyn Fn() -> bool,
) -> Result<(), Error> {
    if !current() {
        return Err(Error::Revoked);
    }
    let conn = knowledge::open(store)?;
    let state = state_in(&conn)?.ok_or(Error::LifecycleInactive)?;
    if storage::receipt_in(&conn, key)?.is_some() {
        return Ok(());
    }
    if state.epoch != key.epoch {
        return Err(Error::OperationEpochChanged);
    }
    if storage::has_capacity(&conn)? {
        return Ok(());
    }
    knowledge::replication::edit_audit_with_guarded(store, current, |tx| {
        let mut state = state_in(tx)?.ok_or(Error::LifecycleInactive)?;
        if state.epoch == key.epoch {
            state.epoch = advance(state.epoch)?;
            state.revision = advance(state.revision)?;
            tx.execute("DELETE FROM assistant_operation_receipts", [])?;
            storage::write(tx, Record::State(state))?;
        }
        Ok::<_, Error>(())
    })?;
    Err(Error::OperationEpochChanged)
}

/// A received corpus cannot remove receipts within the same epoch or regress its
/// immutable origin/epoch. Capacity rotation may remove them only in a new epoch.
pub(crate) struct OperationBaseline {
    state: Option<OperationState>,
    receipts: std::collections::BTreeMap<String, String>,
    pristine: bool,
}

pub(crate) fn baseline_in(conn: &Connection, pristine: bool) -> Result<OperationBaseline, Error> {
    let mut statement =
        conn.prepare("SELECT id,digest FROM assistant_operation_receipts ORDER BY id")?;
    let receipts = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(OperationBaseline {
        state: state_in(conn)?,
        receipts,
        pristine,
    })
}

pub(crate) fn validate_transition_in(
    conn: &Connection,
    previous: &OperationBaseline,
) -> Result<(), Error> {
    validate_inventory_in(conn)?;
    if let Some(old) = &previous.state {
        let current = state_in(conn)?.ok_or(Error::Invalid("operation_state_removed"))?;
        if previous.pristine && previous.receipts.is_empty() && old.epoch == 1 && old.revision == 1
        {
            return Ok(());
        }
        if current.origin_id != old.origin_id
            || current.epoch < old.epoch
            || current.revision < old.revision
            || current.revision == old.revision && current != *old
        {
            return Err(Error::Invalid("operation_state_downgrade"));
        }
        if current.epoch == old.epoch {
            let current = baseline_in(conn, false)?;
            if previous
                .receipts
                .iter()
                .any(|(id, digest)| current.receipts.get(id) != Some(digest))
            {
                return Err(Error::Invalid("operation_receipt_removed"));
            }
        }
    }
    Ok(())
}
