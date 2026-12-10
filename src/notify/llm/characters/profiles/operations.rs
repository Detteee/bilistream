use super::*;
use crate::notify::assistant_operations::{
    EntryVersion, OperationKey, OperationReceipt, OperationResult,
};
use rusqlite::Transaction;
use std::cell::{Cell, RefCell};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveRequest {
    pub profile: Profile,
    pub expected_revision: u64,
    pub operation: OperationKey,
    pub enabled: bool,
    #[serde(default)]
    pub impact_hash: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    pub id: String,
    pub expected_revision: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteRequest {
    pub id: String,
    pub expected_revision: u64,
    pub impact_hash: String,
    pub operation: OperationKey,
}
#[derive(Debug, Serialize)]
pub(crate) struct Impact {
    pub id: String,
    pub expected_revision: u64,
    pub impact_hash: String,
    pub references: Vec<serde_json::Value>,
}

pub(crate) fn edit_guarded<Output>(
    store: &Store,
    current: &dyn Fn() -> bool,
    change: impl FnOnce(&Transaction<'_>) -> Result<Output, Error>,
) -> Result<Output, Error> {
    let checked = Cell::new(false);
    let refusal = RefCell::new(None);
    let result = knowledge::replication::edit_with_guarded(
        store,
        &|| {
            if !current() {
                return false;
            }
            if checked.replace(true) {
                return true;
            }
            match knowledge::replication::receipt(store).and_then(|receipt| {
                crate::notify::bot_profile::check_accounting_edit(store, &receipt)
            }) {
                Ok(()) => true,
                Err(problem) => {
                    *refusal.borrow_mut() = Some(problem);
                    false
                }
            }
        },
        change,
    );
    match refusal.into_inner() {
        Some(problem) => Err(Error::Knowledge(knowledge::Error::Sync(problem))),
        None => result,
    }
}

fn replay(
    store: &Store,
    key: &OperationKey,
    kind: &str,
    request: &impl Serialize,
    current: &dyn Fn() -> bool,
) -> Result<Option<OperationReceipt>, Error> {
    if !current() {
        return Err(Error::Revoked);
    }
    match receipts::operation_receipt(store, key) {
        Ok(receipt)
            if receipt.operation_kind == kind
                && receipt.request_digest == receipts::hash_json(&(kind, request)) =>
        {
            Ok(Some(receipt))
        }
        Ok(_) => Err(Error::OperationReused),
        Err(Error::NotFound) => Ok(None),
        Err(problem) => Err(problem),
    }
}
fn versions(record: &StoredProfile) -> OperationResult {
    OperationResult::Entries {
        entries: vec![EntryVersion {
            id: record.entry_id.clone(),
            revision: record.revision,
        }],
    }
}

/// Concrete typed write used by the character editor and plugin owner within
/// their own mutation transaction. It never writes learner content/history.
pub(crate) fn save_profile_in(
    tx: &Transaction<'_>,
    profile: &Profile,
    expected: u64,
    enabled: bool,
    operation: &OperationKey,
) -> Result<StoredProfile, Error> {
    profile.validate()?;
    if storage::state_in(tx)?.is_none() {
        return Err(Error::Invalid("characters_not_initialized"));
    }
    if storage::denied_in(tx, &entry_id(&profile.id))? {
        return Err(Error::Revoked);
    }
    let before = storage::profile_in(tx, &profile.id)?;
    if before
        .as_ref()
        .is_some_and(|record| record.status == Status::Retracted)
    {
        return Err(Error::Revoked);
    }
    let revision = before.as_ref().map_or(0, |record| record.revision);
    if revision != expected {
        return Err(Error::Conflict(revision));
    }
    let at = crate::storage::now();
    let record = StoredProfile {
        profile: profile.clone(),
        entry_id: entry_id(&profile.id),
        revision: storage::advance(revision)?,
        status: if enabled {
            Status::UserConfirmed
        } else {
            Status::Disabled
        },
        created_at: before.as_ref().map_or(at, |record| record.created_at),
        updated_at: at,
        author: Authorship {
            principal: "webui_operator".into(),
            operation_id: operation.id.clone(),
        },
    };
    storage::write_profile_in(tx, &record)?;
    validate_inventory_in(tx)?;
    Ok(record)
}

pub(crate) fn save_guarded(
    store: &Store,
    request: &SaveRequest,
    current: &dyn Fn() -> bool,
) -> Result<OperationReceipt, Error> {
    request.profile.validate()?;
    if let Some(receipt) = replay(
        store,
        &request.operation,
        "character_profile_save",
        request,
        current,
    )? {
        return Ok(receipt);
    }
    receipts::ensure_operation_capacity(store, &request.operation, current)?;
    edit_guarded(store, current, |tx| {
        if let Some(receipt) =
            receipts::operation_begin_in(tx, &request.operation, "character_profile_save", request)?
        {
            return Ok(receipt);
        }
        let before = storage::profile_in(tx, &request.profile.id)?;
        if before.as_ref().is_some_and(|record| record.status.usable()) && !request.enabled {
            let impact = impact_in(
                store,
                tx,
                &Target {
                    id: request.profile.id.clone(),
                    expected_revision: request.expected_revision,
                },
            )?;
            if request.impact_hash.as_ref() != Some(&impact.impact_hash) {
                return Err(Error::ImpactChanged);
            }
        }
        let effective = crate::notify::assistant_plugins::effective_character_enabled_in(
            tx,
            &request.profile.id,
            request.enabled,
        )?;
        let record = save_profile_in(
            tx,
            &request.profile,
            request.expected_revision,
            effective,
            &request.operation,
        )?;
        receipts::operation_finish_in(
            tx,
            &request.operation,
            "character_profile_save",
            request,
            versions(&record),
        )
    })
}

fn impact_in(store: &Store, conn: &Connection, target: &Target) -> Result<Impact, Error> {
    if !valid_id(&target.id) {
        return Err(Error::Invalid("character_id"));
    }
    let record = storage::profile_in(conn, &target.id)?.ok_or(Error::NotFound)?;
    if record.revision != target.expected_revision {
        return Err(Error::Conflict(record.revision));
    }
    let mut references=storage::associations_in(conn)?.into_iter().filter(|record|record.status!=Status::Retracted && record.association.character_ids().contains(&target.id.as_str()))
        .map(|record|json!({"entry_id":record.id,"revision":record.revision,"status":record.status,"association":record.association})).collect::<Vec<_>>();
    let (personas, revision) =
        crate::notify::store::load_personas(store).map_err(|_| Error::Revoked)?;
    references.extend(personas.cards.iter().filter(|card|card.depiction.as_ref().is_some_and(|depiction|depiction.character_id==target.id)).map(|card|json!({"kind":"persona","persona_id":card.id,"persona_revision":revision,"enabled":card.depiction.as_ref().is_some_and(|depiction|depiction.enabled)})));
    references.extend(crate::notify::assistant_plugins::character_dependencies_in(
        conn, &target.id,
    )?);
    Ok(Impact {
        id: target.id.clone(),
        expected_revision: target.expected_revision,
        impact_hash: receipts::hash_json(&(target, &references)),
        references,
    })
}

pub(crate) fn delete_preview(store: &Store, target: &Target) -> Result<Impact, Error> {
    impact_in(store, &knowledge::read(store)?, target)
}

pub(crate) fn retire_profile_in(
    tx: &Transaction<'_>,
    mut record: StoredProfile,
    operation: &OperationKey,
) -> Result<StoredProfile, Error> {
    if record.status == Status::Retracted {
        return Err(Error::Revoked);
    }
    let held = storage::profile_in(tx, &record.profile.id)?.ok_or(Error::NotFound)?;
    if held != record {
        return Err(Error::Conflict(held.revision));
    }
    record.status = Status::Retracted;
    record.revision = storage::advance(record.revision)?;
    record.updated_at = crate::storage::now();
    record.author = Authorship {
        principal: "webui_operator".into(),
        operation_id: operation.id.clone(),
    };
    storage::write_profile_in(tx, &record)?;
    storage::write_denial_in(
        tx,
        &storage::Denial {
            entry_id: record.entry_id.clone(),
            revision: record.revision,
            at: record.updated_at,
        },
    )?;
    Ok(record)
}

pub(crate) fn delete_guarded(
    store: &Store,
    request: &DeleteRequest,
    current: &dyn Fn() -> bool,
) -> Result<OperationReceipt, Error> {
    if let Some(receipt) = replay(
        store,
        &request.operation,
        "character_profile_delete",
        request,
        current,
    )? {
        return Ok(receipt);
    }
    receipts::ensure_operation_capacity(store, &request.operation, current)?;
    edit_guarded(store, current, |tx| {
        if let Some(receipt) = receipts::operation_begin_in(
            tx,
            &request.operation,
            "character_profile_delete",
            request,
        )? {
            return Ok(receipt);
        }
        let impact = impact_in(
            store,
            tx,
            &Target {
                id: request.id.clone(),
                expected_revision: request.expected_revision,
            },
        )?;
        if impact.impact_hash != request.impact_hash {
            return Err(Error::ImpactChanged);
        }
        let mut record = storage::profile_in(tx, &request.id)?.ok_or(Error::NotFound)?;
        if record.status == Status::Retracted {
            return Err(Error::Revoked);
        }
        record.status = Status::Retracted;
        record.revision = storage::advance(record.revision)?;
        record.updated_at = crate::storage::now();
        record.author = Authorship {
            principal: "webui_operator".into(),
            operation_id: request.operation.id.clone(),
        };
        storage::write_profile_in(tx, &record)?;
        storage::write_denial_in(
            tx,
            &storage::Denial {
                entry_id: record.entry_id.clone(),
                revision: record.revision,
                at: record.updated_at,
            },
        )?;
        crate::notify::assistant_plugins::character_deleted_in(tx, &request.id)?;
        receipts::operation_finish_in(
            tx,
            &request.operation,
            "character_profile_delete",
            request,
            versions(&record),
        )
    })
}
