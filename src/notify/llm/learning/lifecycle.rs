use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::notify::llm::knowledge::lineage::DocumentPublication;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LifecycleState {
    pub revision: u64,
    pub retirement_epoch: u64,
    pub last_change_sequence: u64,
    pub cleared_through: u64,
    pub operation_epoch: u64,
    pub last_clear: Option<ClearReceipt>,
    pub publication_origin_id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub characters_initialized: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub plugins_initialized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClearReceipt {
    pub epoch: u64,
    pub operation_id: String,
    pub request_digest: String,
    pub through_sequence: u64,
    pub removed_count: u64,
    pub at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RetiredEntry {
    pub entry_id: String,
    pub identity_digest: String,
    pub retired_revision: u64,
    pub retirement_epoch: u64,
    pub retired_at: u64,
    pub blocked_leaves: Vec<String>,
    pub source_cut_complete: bool,
    pub reopened_revision: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OperationKey {
    pub epoch: u64,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EntryVersion {
    pub id: String,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum OperationResult {
    Entries {
        entries: Vec<EntryVersion>,
    },
    HistoryCleared {
        through_sequence: Option<u64>,
        removed_count: u64,
    },
    Reviewed {
        change_id: String,
    },
    Publication {
        document_id: String,
        revision: u64,
        body_sha256: String,
        block_ids: Vec<String>,
    },
    PluginChanged {
        plugin_id: String,
        revision: u64,
        generation: u64,
        affected_count: u64,
        outcome_digest: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        import: Option<Box<crate::notify::assistant_plugins::PluginImportReceipt>>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OperationReceipt {
    pub epoch: u64,
    pub operation_id: String,
    pub request_digest: String,
    pub operation_kind: String,
    pub at: u64,
    pub result: OperationResult,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditRequest {
    pub operation: OperationKey,
    pub id: String,
    pub expected_revision: u64,
    pub text: String,
    pub context: String,
    pub status: Status,
    pub valid_from: Option<u64>,
    pub expires_at: Option<u64>,
}

pub(crate) fn edit_entry(
    store: &Store,
    request: &EditRequest,
    valid: &dyn Fn() -> bool,
) -> Result<OperationReceipt, Error> {
    ensure_operation_capacity(store, &request.operation, valid)?;
    knowledge::replication::edit_with_guarded(store, valid, |tx| {
        if let Some(receipt) = operation_begin_in(tx, &request.operation, "entry_edit", request)? {
            return Ok(receipt);
        }
        let entry = read_entry(tx, &request.id)?.ok_or(Error::NotFound)?;
        if matches!(
            entry.value.kind,
            Kind::AdminRule | Kind::CharacterAssociation | Kind::CharacterProfile
        ) {
            return Err(Error::Invalid("specialized_target_editor_required"));
        }
        if request.status == Status::Retracted {
            return Err(Error::Invalid("use_entry_delete"));
        }
        if request.status == Status::PublicSource
            && (entry.value.status != request.status
                || entry.value.text != request.text
                || entry.value.context != request.context)
        {
            return Err(Error::Invalid("public_source_requires_verified_evidence"));
        }
        if entry.value.kind == Kind::Style
            && entry.value.predicate == "expression_sample"
            && (entry.value.text != request.text || entry.value.context != request.context)
        {
            return Err(Error::Invalid("expression_sample_approval"));
        }
        let evidence = entry_evidence_in(tx, &entry)?;
        let mut value = entry.value;
        value.text = request.text.clone();
        value.context = request.context.clone();
        value.status = request.status;
        value.valid_from = request.valid_from;
        value.expires_at = request.expires_at;
        let change_id = format!("lc_{}", hash_json(&(&request.id, &request.operation)));
        let after = update_in(
            tx,
            Update {
                id: &request.id,
                expected_revision: request.expected_revision,
                value,
                evidence,
                author: Author::Operator,
            },
            &request.operation.id,
            change_id,
        )?;
        if after.value.status.usable() && !entry_eligible_in(store, tx, &after, now())? {
            return Err(Error::Revoked);
        }
        operation_finish_in(
            tx,
            &request.operation,
            "entry_edit",
            request,
            OperationResult::Entries {
                entries: vec![EntryVersion {
                    id: after.id,
                    revision: after.revision,
                }],
            },
        )
    })
}

pub(crate) fn advance(value: u64) -> Result<u64, Error> {
    value
        .checked_add(1)
        .filter(|value| *value <= i64::MAX as u64)
        .ok_or(Error::Capacity("revision"))
}

pub(crate) fn lifecycle_state_in(conn: &Connection) -> Result<Option<LifecycleState>, Error> {
    match load(conn, "lifecycle")? {
        Some(Record::Lifecycle(state)) => Ok(Some(state)),
        None => Ok(None),
        _ => Err(Error::Invalid("lifecycle")),
    }
}

pub(crate) fn lifecycle_state(store: &Store) -> Result<Option<LifecycleState>, Error> {
    lifecycle_state_in(&knowledge::open(store)?)
}

pub(crate) fn retirement_epoch(store: &Store) -> Result<u64, Error> {
    Ok(lifecycle_state(store)?.map_or(0, |state| state.retirement_epoch))
}

pub(crate) fn publication_origin_in(conn: &Connection) -> Result<String, Error> {
    Ok(lifecycle_state_in(conn)?
        .ok_or(Error::LifecycleInactive)?
        .publication_origin_id)
}

pub(crate) fn entry_in(conn: &Connection, id: &str) -> Result<Option<Entry>, Error> {
    read_entry(conn, id)
}

pub(crate) fn entry_eligible_in(
    store: &Store,
    conn: &Connection,
    entry: &Entry,
    at: u64,
) -> Result<bool, Error> {
    if !entry.value.status.usable()
        || entry.value.valid_from.is_some_and(|start| start > at)
        || entry.value.expires_at.is_some_and(|end| end <= at)
    {
        return Ok(false);
    }
    let pending = super::super::super::memory::cleanup::pending(store)
        .map_err(|error| Error::Knowledge(knowledge::Error::Sync(error)))?;
    let mut heads = ReadHeads::new(store, conn);
    let result = entry_sources_current(conn, entry, &pending, at, &mut heads);
    if !heads.unchanged() {
        return Err(Error::Revoked);
    }
    Ok(result)
}

pub(crate) fn entry_evidence_in(conn: &Connection, entry: &Entry) -> Result<Vec<Evidence>, Error> {
    let mut pending = entry.value.evidence_ids.clone();
    let mut visited = BTreeSet::new();
    let mut evidence = Vec::new();
    while let Some(id) = pending.pop() {
        if !visited.insert(id.clone()) {
            continue;
        }
        if visited.len() > 64 {
            return Err(Error::Capacity("source_graph"));
        }
        let Some(Record::Evidence(source)) = load(conn, &id)? else {
            continue;
        };
        match &source.source {
            Source::Projection { sources, .. } => pending.extend(sources.iter().cloned()),
            Source::Knowledge { entry_id, revision } => {
                if let Some(ancestor) = read_entry(conn, entry_id)? {
                    if ancestor.revision == *revision {
                        pending.extend(ancestor.value.evidence_ids);
                    }
                }
            }
            _ => {}
        }
        evidence.push(source);
    }
    evidence.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(evidence)
}

pub(crate) fn entry_sources_in(
    store: &Store,
    conn: &Connection,
    entry: &Entry,
    at: u64,
) -> Result<Vec<Evidence>, Error> {
    if !entry_eligible_in(store, conn, entry, at)? {
        return Err(Error::Revoked);
    }
    entry_evidence_in(conn, entry)
}

pub(crate) fn publication_in(
    conn: &Connection,
    id: &str,
) -> Result<Option<DocumentPublication>, Error> {
    match load(conn, &format!("lp_{}", hash_json(id)))? {
        Some(Record::DocumentPublication(publication)) => Ok(Some(*publication)),
        None => Ok(None),
        _ => Err(Error::Invalid("document_publication")),
    }
}

pub(crate) fn publications_in(conn: &Connection) -> Result<Vec<DocumentPublication>, Error> {
    records(conn, "document_publication", 1025)?
        .into_iter()
        .map(|record| match record {
            Record::DocumentPublication(publication) => Ok(*publication),
            _ => Err(Error::Invalid("document_publication")),
        })
        .collect::<Result<Vec<_>, _>>()
        .and_then(|records| {
            if records.len() > 1024 {
                Err(Error::Capacity("document_publication"))
            } else {
                Ok(records)
            }
        })
}

pub(crate) fn save_publication_in(
    tx: &Transaction<'_>,
    publication: &DocumentPublication,
) -> Result<(), Error> {
    lifecycle_state_in(tx)?.ok_or(Error::LifecycleInactive)?;
    publication.validate()?;
    if json(publication)?.len() > 64 * 1024 {
        return Err(Error::Capacity("document_publication"));
    }
    write(
        tx,
        Record::DocumentPublication(Box::new(publication.clone())),
    )?;
    enforce_caps(tx)
}

pub(crate) fn remove_publication_in(tx: &Transaction<'_>, id: &str) -> Result<(), Error> {
    remove(tx, &format!("lp_{}", hash_json(id)))
}

fn operation_key(key: &OperationKey) -> String {
    format!("lo_{}", hash_json(&(key.epoch, &key.id)))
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
    let state = lifecycle_state_in(conn)?.ok_or(Error::LifecycleInactive)?;
    if let Some(Record::Operation(receipt)) = load(conn, &operation_key(key))? {
        return if receipt.operation_kind == kind
            && receipt.request_digest == hash_json(&(kind, payload))
        {
            Ok(Some(receipt))
        } else {
            Err(Error::OperationReused)
        };
    }
    if state.operation_epoch != key.epoch {
        return Err(Error::OperationEpochChanged);
    }
    let (count, bytes): (u64, u64) = conn.query_row(
        "SELECT COUNT(*),COALESCE(SUM(bytes),0) FROM learning_records WHERE kind='operation'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if count >= 128 || bytes > 1024 * 1024 - 8192 {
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
        at: now(),
        result,
    };
    validate_receipt(&receipt)?;
    write(tx, Record::Operation(receipt.clone()))?;
    let mut state = lifecycle_state_in(tx)?.ok_or(Error::LifecycleInactive)?;
    state.revision = advance(state.revision)?;
    write(tx, Record::Lifecycle(state))?;
    enforce_caps(tx)?;
    Ok(receipt)
}

pub(crate) fn operation_receipt(
    store: &Store,
    key: &OperationKey,
) -> Result<OperationReceipt, Error> {
    let conn = knowledge::open(store)?;
    match load(&conn, &operation_key(key))? {
        Some(Record::Operation(receipt)) => Ok(receipt),
        _ if lifecycle_state_in(&conn)?.is_some_and(|state| state.operation_epoch != key.epoch) => {
            Err(Error::ReceiptExpired)
        }
        _ => Err(Error::NotFound),
    }
}

pub(crate) fn ensure_operation_capacity(
    store: &Store,
    key: &OperationKey,
    valid: &dyn Fn() -> bool,
) -> Result<(), Error> {
    let conn = knowledge::open(store)?;
    let state = lifecycle_state_in(&conn)?.ok_or(Error::LifecycleInactive)?;
    if load(&conn, &operation_key(key))?.is_some() {
        return Ok(());
    }
    if state.operation_epoch != key.epoch {
        return Err(Error::OperationEpochChanged);
    }
    let (count, bytes): (u64, u64) = conn.query_row(
        "SELECT COUNT(*),COALESCE(SUM(bytes),0) FROM learning_records WHERE kind='operation'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if count < 128 && bytes <= 1024 * 1024 - 8192 {
        return Ok(());
    }
    knowledge::replication::edit_audit_with_guarded(store, valid, |tx| {
        let mut state = lifecycle_state_in(tx)?.ok_or(Error::LifecycleInactive)?;
        if state.operation_epoch == key.epoch {
            state.operation_epoch = advance(state.operation_epoch)?;
            state.revision = advance(state.revision)?;
            tx.execute("DELETE FROM learning_records WHERE kind='operation'", [])?;
            write(tx, Record::Lifecycle(state))?;
        }
        Ok::<_, Error>(())
    })?;
    Err(Error::OperationEpochChanged)
}

pub(crate) fn activate_in(tx: &Transaction<'_>) -> Result<LifecycleState, Error> {
    if let Some(state) = lifecycle_state_in(tx)? {
        return Ok(state);
    }
    let mut rows = tx.prepare("SELECT body FROM learning_records ORDER BY updated_at,id")?;
    let records = rows
        .query_map([], |row| row.get::<_, String>(0))?
        .map(|row| decode(&row?))
        .collect::<Result<Vec<_>, _>>()?;
    let mut origin = [0u8; 16];
    getrandom::fill(&mut origin).map_err(|_| Error::Invalid("random_unavailable"))?;
    let mut state = LifecycleState {
        revision: 1,
        retirement_epoch: 1,
        last_change_sequence: 0,
        cleared_through: 0,
        operation_epoch: 1,
        last_clear: None,
        publication_origin_id: origin.iter().map(|byte| format!("{byte:02x}")).collect(),
        characters_initialized: false,
        plugins_initialized: false,
    };
    write(tx, Record::Lifecycle(state.clone()))?;
    for mut record in records {
        match &mut record {
            Record::Change(change) => {
                state.last_change_sequence = advance(state.last_change_sequence)?;
                change.sequence = state.last_change_sequence;
            }
            Record::Batch(batch) => batch.draft.guard.retirement_epoch = state.retirement_epoch,
            _ => {}
        }
        write(tx, record)?;
    }
    write(tx, Record::Lifecycle(state.clone()))?;
    validate_inventory(tx)?;
    enforce_caps(tx)?;
    Ok(state)
}

pub(crate) fn initialize_characters_in(tx: &Transaction<'_>) -> Result<(), Error> {
    let mut state = lifecycle_state_in(tx)?.ok_or(Error::LifecycleInactive)?;
    state.characters_initialized = true;
    state.revision = advance(state.revision)?;
    write(tx, Record::Lifecycle(state))
}

pub(crate) fn initialize_plugins_in(tx: &Transaction<'_>) -> Result<(), Error> {
    let mut state = lifecycle_state_in(tx)?.ok_or(Error::LifecycleInactive)?;
    state.plugins_initialized = true;
    state.revision = advance(state.revision)?;
    write(tx, Record::Lifecycle(state))
}

pub(crate) fn validate_state(state: &LifecycleState) -> Result<(), Error> {
    if [
        state.revision,
        state.retirement_epoch,
        state.operation_epoch,
    ]
    .iter()
    .any(|value| *value == 0 || *value > i64::MAX as u64)
        || state.last_change_sequence > i64::MAX as u64
        || state.cleared_through > state.last_change_sequence
        || state.publication_origin_id.len() != 32
        || !state
            .publication_origin_id
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        || state.last_clear.as_ref().is_some_and(|clear| {
            clear.through_sequence > state.cleared_through
                || clear.epoch == 0
                || clear.epoch > state.operation_epoch
                || clear.at > i64::MAX as u64
                || clear.removed_count > MAX_CHANGES as u64
                || !valid_id(&clear.operation_id)
                || !knowledge::replication::valid_receipt(&clear.request_digest)
        })
    {
        return Err(Error::Invalid("lifecycle"));
    }
    Ok(())
}

pub(crate) fn validate_retired(retired: &RetiredEntry) -> Result<(), Error> {
    if !valid_id(&retired.entry_id)
        || !retired.entry_id.starts_with("le_")
        || !knowledge::replication::valid_receipt(&retired.identity_digest)
        || retired.retired_revision == 0
        || retired.retirement_epoch == 0
        || retired.retired_revision > i64::MAX as u64
        || retired.retirement_epoch > i64::MAX as u64
        || retired.retired_at > i64::MAX as u64
        || retired.blocked_leaves.len() > 128
        || retired
            .blocked_leaves
            .iter()
            .any(|leaf| !knowledge::replication::valid_receipt(leaf))
        || !retired
            .blocked_leaves
            .windows(2)
            .all(|pair| pair[0] < pair[1])
        || retired.reopened_revision.is_some_and(|revision| {
            revision <= retired.retired_revision || revision > i64::MAX as u64
        })
        || json(retired)?.len() > 16 * 1024
    {
        return Err(Error::Invalid("retired_entry"));
    }
    Ok(())
}

pub(crate) fn validate_receipt(receipt: &OperationReceipt) -> Result<(), Error> {
    if receipt.epoch == 0
        || receipt.epoch > i64::MAX as u64
        || receipt.at > i64::MAX as u64
        || !valid_id(&receipt.operation_id)
        || !valid_id(&receipt.operation_kind)
        || !knowledge::replication::valid_receipt(&receipt.request_digest)
        || json(receipt)?.len() > 8192
    {
        return Err(Error::Invalid("operation_receipt"));
    }
    match &receipt.result {
        OperationResult::Entries { entries }
            if entries.len() > 50
                || entries.iter().any(|entry| {
                    !valid_id(&entry.id) || entry.revision == 0 || entry.revision > i64::MAX as u64
                }) =>
        {
            Err(Error::Invalid("operation_receipt"))
        }
        OperationResult::Publication {
            document_id,
            revision,
            body_sha256,
            block_ids,
        } if !valid_id(document_id)
            || *revision == 0
            || *revision > i64::MAX as u64
            || !knowledge::replication::valid_receipt(body_sha256)
            || block_ids.len() > 128
            || block_ids.iter().any(|id| !valid_id(id)) =>
        {
            Err(Error::Invalid("operation_receipt"))
        }
        OperationResult::PluginChanged { plugin_id, revision, generation, affected_count, outcome_digest, import }
            if !crate::notify::llm::characters::profiles::valid_id(plugin_id)
                || *revision == 0 || *revision > i64::MAX as u64
                || *generation > i64::MAX as u64 || *affected_count > 16384
                || !knowledge::replication::valid_receipt(outcome_digest)
                || import.as_ref().is_some_and(|import| !import.identity.valid()
                    || import.identity.plugin_id != *plugin_id
                    || import.artwork_generation == 0 || import.artwork_generation > i64::MAX as u64) => {
            Err(Error::Invalid("operation_receipt"))
        }
        _ => Ok(()),
    }
}

pub(crate) fn validate_inventory(conn: &Connection) -> Result<(), Error> {
    let state = lifecycle_state_in(conn)?;
    let modern: u64 = conn.query_row(
        "SELECT COUNT(*) FROM learning_records WHERE json_extract(body,'$.schema')=3",
        [],
        |row| row.get(0),
    )?;
    if state.is_none() {
        return if modern == 0 {
            Ok(())
        } else {
            Err(Error::Invalid("lifecycle_missing"))
        };
    }
    let state = state.unwrap();
    validate_state(&state)?;
    let old: u64 = conn.query_row(
        "SELECT COUNT(*) FROM learning_records WHERE json_extract(body,'$.schema')<>3",
        [],
        |row| row.get(0),
    )?;
    if old != 0 {
        return Err(Error::Invalid("mixed_learning_schema"));
    }
    let mut sequences = BTreeSet::new();
    for record in records(conn, "change", MAX_CHANGES + 1)? {
        let Record::Change(change) = record else {
            return Err(Error::Invalid("change"));
        };
        if change.sequence <= state.cleared_through
            || change.sequence > state.last_change_sequence
            || !sequences.insert(change.sequence)
        {
            return Err(Error::Invalid("change_sequence"));
        }
    }
    for record in records(conn, "operation", 129)? {
        let Record::Operation(receipt) = record else {
            return Err(Error::Invalid("operation"));
        };
        if receipt.epoch != state.operation_epoch {
            return Err(Error::Invalid("operation_epoch"));
        }
    }
    for record in records(conn, "retired", 4097)? {
        let Record::Retired(retired) = record else {
            return Err(Error::Invalid("retired_entry"));
        };
        if retired.retirement_epoch > state.retirement_epoch {
            return Err(Error::Invalid("retirement_epoch"));
        }
    }
    Ok(())
}

pub(crate) fn retired_in(conn: &Connection, id: &str) -> Result<Option<RetiredEntry>, Error> {
    match load(conn, &format!("lr_{}", hash_json(id)))? {
        Some(Record::Retired(retired)) => Ok(Some(retired)),
        None => Ok(None),
        _ => Err(Error::Invalid("retired_entry")),
    }
}

pub(crate) fn retired_allows(conn: &Connection, entry: &Entry) -> Result<bool, Error> {
    let Some(retired) = retired_in(conn, &entry.id)? else {
        return Ok(true);
    };
    if entry.revision <= retired.retired_revision
        || !retired.source_cut_complete
        || retired
            .reopened_revision
            .is_none_or(|revision| entry.revision < revision)
    {
        return Ok(false);
    }
    let support = super::retirement::support(conn, entry)?;
    Ok(support.complete
        && support
            .leaves
            .iter()
            .all(|leaf| !retired.blocked_leaves.contains(leaf)))
}

pub(crate) struct LifecycleBaseline {
    state: Option<LifecycleState>,
    retired: BTreeMap<String, RetiredEntry>,
    plugins: Vec<crate::notify::assistant_plugins::PluginRecord>,
}

pub(crate) fn lifecycle_baseline(conn: &Connection) -> Result<LifecycleBaseline, Error> {
    Ok(LifecycleBaseline {
        state: lifecycle_state_in(conn)?,
        retired: records(conn, "retired", 4097)?
            .into_iter()
            .filter_map(|record| match record {
                Record::Retired(retired) => Some((retired.entry_id.clone(), retired)),
                _ => None,
            })
            .collect(),
        plugins: ["plugin_registry", "plugin_artwork", "character_design", "design_default"].into_iter().map(|kind| crate::notify::assistant_plugins::records_in(conn,kind,4097)).collect::<Result<Vec<_>,_>>()?.into_iter().flatten().collect(),
    })
}

pub(crate) fn validate_lifecycle_transition(
    conn: &Connection,
    previous: &LifecycleBaseline,
) -> Result<(), Error> {
    crate::notify::assistant_plugins::transition_in(conn, &previous.plugins)?;
    if let Some(old) = &previous.state {
        let current = lifecycle_state_in(conn)?.ok_or(Error::Invalid("lifecycle_downgrade"))?;
        if current.revision < old.revision
            || current.retirement_epoch < old.retirement_epoch
            || current.operation_epoch < old.operation_epoch
            || current.last_change_sequence < old.last_change_sequence
            || current.cleared_through < old.cleared_through
            || current.publication_origin_id != old.publication_origin_id
            || old.characters_initialized && !current.characters_initialized
            || old.plugins_initialized && !current.plugins_initialized
            || current.revision == old.revision && current != *old
            || old.last_clear.as_ref().is_some_and(|clear| {
                current
                    .last_clear
                    .as_ref()
                    .is_none_or(|current| current.through_sequence < clear.through_sequence)
            })
        {
            return Err(Error::Invalid("lifecycle_downgrade"));
        }
    }
    for (id, old) in &previous.retired {
        let current = retired_in(conn, id)?.ok_or(Error::Invalid("retired_missing"))?;
        if current.retired_revision < old.retired_revision
            || current.retirement_epoch < old.retirement_epoch
            || current.identity_digest != old.identity_digest
            || !old.source_cut_complete && current.source_cut_complete
            || old
                .blocked_leaves
                .iter()
                .any(|leaf| !current.blocked_leaves.contains(leaf))
            || current.retired_revision == old.retired_revision
                && old.reopened_revision.is_some()
                && current.reopened_revision != old.reopened_revision
            || current.retired_revision > old.retired_revision
                && current.retirement_epoch <= old.retirement_epoch
        {
            return Err(Error::Invalid("retired_downgrade"));
        }
    }
    Ok(())
}

pub(crate) struct AuditSnapshot {
    semantic: Vec<(String, String)>,
    changes: BTreeMap<String, Change>,
    state: Option<LifecycleState>,
}

pub(crate) fn audit_snapshot(conn: &Connection) -> Result<AuditSnapshot, Error> {
    let mut statement = conn.prepare("SELECT doc_id,digest FROM knowledge_digests UNION ALL SELECT id,digest FROM learning_records WHERE kind NOT IN ('change','operation','lifecycle') ORDER BY 1")?;
    let semantic = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    let changes = records(conn, "change", MAX_CHANGES + 1)?
        .into_iter()
        .filter_map(|record| match record {
            Record::Change(change) => Some((change.id.clone(), *change)),
            _ => None,
        })
        .collect();
    Ok(AuditSnapshot {
        semantic,
        changes,
        state: lifecycle_state_in(conn)?,
    })
}

pub(crate) fn validate_audit(conn: &Connection, before: &AuditSnapshot) -> Result<(), Error> {
    let after = audit_snapshot(conn)?;
    if before.semantic != after.semantic {
        return Err(Error::Invalid("audit_content_changed"));
    }
    match (&before.state, &after.state) {
        (None, None) => {}
        (Some(old), Some(current))
            if current.retirement_epoch == old.retirement_epoch
                && current.last_change_sequence == old.last_change_sequence
                && current.publication_origin_id == old.publication_origin_id
                && current.characters_initialized == old.characters_initialized
                && current.plugins_initialized == old.plugins_initialized
                && current.revision >= old.revision
                && current.operation_epoch >= old.operation_epoch
                && current.cleared_through >= old.cleared_through => {}
        _ => return Err(Error::Invalid("audit_lifecycle_changed")),
    }
    if let Some(state) = &after.state {
        validate_state(state)?;
    }
    for (id, mut change) in after.changes {
        let old = before
            .changes
            .get(&id)
            .ok_or(Error::Invalid("audit_change_created"))?;
        if old.reviewed_at.is_some() && old.reviewed_at != change.reviewed_at {
            return Err(Error::Invalid("audit_review_changed"));
        }
        change.reviewed_at = old.reviewed_at;
        if &change != old {
            return Err(Error::Invalid("audit_change_changed"));
        }
    }
    validate_inventory(conn)
}
