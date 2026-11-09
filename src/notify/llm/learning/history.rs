use std::sync::OnceLock;

use base64::Engine;
use ring::hmac;

use super::*;
use lifecycle::{OperationKey, OperationResult};

static PREVIEW_KEY: OnceLock<Option<[u8; 32]>> = OnceLock::new();

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RevertRequest {
    pub operation: OperationKey,
    pub change_id: String,
    pub expected_revision: u64,
    #[serde(default)]
    pub fields: Vec<RevertField>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewRequest {
    pub operation: OperationKey,
    pub change_id: String,
}

pub(crate) fn revert_managed(
    store: &Store,
    request: &RevertRequest,
    valid: &dyn Fn() -> bool,
) -> Result<OperationReceipt, Error> {
    ensure_operation_capacity(store, &request.operation, valid)?;
    knowledge::replication::edit_with_guarded(store, valid, |tx| {
        if let Some(receipt) = operation_begin_in(tx, &request.operation, "change_revert", request)?
        {
            return Ok(receipt);
        }
        let operation_id = format!("op_{}", hash_json(&request.operation));
        let entry = if request.fields.is_empty() {
            revert_in(
                tx,
                &request.change_id,
                request.expected_revision,
                &operation_id,
            )?
        } else {
            fields::revert_fields_in(
                tx,
                &request.change_id,
                request.expected_revision,
                &operation_id,
                &request.fields,
            )?
        };
        if entry.value.status.usable() && !entry_eligible_in(store, tx, &entry, now())? {
            return Err(Error::Revoked);
        }
        operation_finish_in(
            tx,
            &request.operation,
            "change_revert",
            request,
            OperationResult::Entries {
                entries: vec![lifecycle::EntryVersion {
                    id: entry.id,
                    revision: entry.revision,
                }],
            },
        )
    })
}

pub(crate) fn review_managed(
    store: &Store,
    request: &ReviewRequest,
    valid: &dyn Fn() -> bool,
) -> Result<OperationReceipt, Error> {
    ensure_operation_capacity(store, &request.operation, valid)?;
    knowledge::replication::edit_audit_with_guarded(store, valid, |tx| {
        if let Some(receipt) = operation_begin_in(tx, &request.operation, "change_review", request)?
        {
            return Ok(receipt);
        }
        let mut change = read_change(tx, &request.change_id)?;
        if change.reviewed_at.is_none() {
            change.reviewed_at = Some(now());
            write(tx, Record::Change(Box::new(change)))?;
        }
        operation_finish_in(
            tx,
            &request.operation,
            "change_review",
            request,
            OperationResult::Reviewed {
                change_id: request.change_id.clone(),
            },
        )
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClearPreview {
    pub writer_namespace: String,
    pub operation_epoch: u64,
    pub cutoff: u64,
    pub preview_count: u64,
    pub expires_at: u64,
    pub clear_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Token {
    purpose: String,
    writer_namespace: String,
    operation_epoch: u64,
    cutoff: u64,
    preview_count: u64,
    expires_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SelectedChange {
    pub id: String,
    pub digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum ClearSelection {
    All { cutoff: u64, clear_token: String },
    Selected { changes: Vec<SelectedChange> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClearRequest {
    pub operation: OperationKey,
    pub selection: ClearSelection,
}

fn key() -> Result<hmac::Key, Error> {
    let secret = PREVIEW_KEY
        .get_or_init(|| {
            let mut secret = [0u8; 32];
            getrandom::fill(&mut secret).ok().map(|_| secret)
        })
        .as_ref()
        .ok_or(Error::Invalid("random_unavailable"))?;
    Ok(hmac::Key::new(hmac::HMAC_SHA256, secret))
}

pub(crate) fn clear_preview(store: &Store, namespace: &str) -> Result<ClearPreview, Error> {
    let conn = knowledge::open(store)?;
    let state = lifecycle_state_in(&conn)?.ok_or(Error::LifecycleInactive)?;
    let count = conn.query_row(
        "SELECT COUNT(*) FROM learning_records WHERE kind='change'",
        [],
        |row| row.get(0),
    )?;
    let token = Token {
        purpose: "history_clear_all_v1".into(),
        writer_namespace: namespace.into(),
        operation_epoch: state.operation_epoch,
        cutoff: state.last_change_sequence,
        preview_count: count,
        expires_at: now().saturating_add(300),
    };
    let bytes = serde_json::to_vec(&token).map_err(|_| Error::Invalid("clear_preview"))?;
    let tag = hmac::sign(&key()?, &bytes);
    let encoding = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    Ok(ClearPreview {
        writer_namespace: token.writer_namespace,
        operation_epoch: token.operation_epoch,
        cutoff: token.cutoff,
        preview_count: count,
        expires_at: token.expires_at,
        clear_token: format!(
            "{}.{}",
            encoding.encode(&bytes),
            encoding.encode(tag.as_ref())
        ),
    })
}

fn verify_token(raw: &str, namespace: &str, epoch: u64, cutoff: u64) -> Result<(), Error> {
    if raw.len() > 2048 {
        return Err(Error::Invalid("clear_preview"));
    }
    let (body, signature) = raw.split_once('.').ok_or(Error::Invalid("clear_preview"))?;
    let encoding = base64::engine::general_purpose::URL_SAFE_NO_PAD;
    let body = encoding
        .decode(body)
        .map_err(|_| Error::Invalid("clear_preview"))?;
    let signature = encoding
        .decode(signature)
        .map_err(|_| Error::Invalid("clear_preview"))?;
    hmac::verify(&key()?, &body, &signature).map_err(|_| Error::Invalid("clear_preview"))?;
    let token: Token =
        serde_json::from_slice(&body).map_err(|_| Error::Invalid("clear_preview"))?;
    if token.purpose != "history_clear_all_v1"
        || token.writer_namespace != namespace
        || token.operation_epoch != epoch
        || token.cutoff != cutoff
        || token.expires_at <= now()
    {
        return Err(Error::Revoked);
    }
    Ok(())
}

pub(crate) fn clear_history(
    store: &Store,
    namespace: &str,
    request: &ClearRequest,
    valid: &dyn Fn() -> bool,
) -> Result<OperationReceipt, Error> {
    ensure_operation_capacity(store, &request.operation, valid)?;
    knowledge::replication::edit_audit_with_guarded(store, valid, |tx| {
        if let Some(receipt) = operation_begin_in(tx, &request.operation, "history_clear", request)?
        {
            return Ok(receipt);
        }
        let mut state = lifecycle_state_in(tx)?.ok_or(Error::LifecycleInactive)?;
        let (through_sequence, removed_count) = match &request.selection {
            ClearSelection::All {
                cutoff,
                clear_token,
            } => {
                verify_token(clear_token, namespace, request.operation.epoch, *cutoff)?;
                if *cutoff > state.last_change_sequence {
                    return Err(Error::Invalid("clear_cutoff"));
                }
                let removed = tx.execute("DELETE FROM learning_records WHERE kind='change' AND json_extract(body,'$.value.data.sequence')<=?1", [*cutoff])? as u64;
                if *cutoff >= state.cleared_through {
                    state.last_clear = Some(ClearReceipt {
                        epoch: request.operation.epoch,
                        operation_id: request.operation.id.clone(),
                        request_digest: hash_json(&("history_clear", request)),
                        through_sequence: *cutoff,
                        removed_count: removed,
                        at: now(),
                    });
                }
                state.cleared_through = state.cleared_through.max(*cutoff);
                (Some(*cutoff), removed)
            }
            ClearSelection::Selected { changes } => {
                if changes.is_empty()
                    || changes.len() > 50
                    || changes
                        .iter()
                        .map(|change| &change.id)
                        .collect::<BTreeSet<_>>()
                        .len()
                        != changes.len()
                {
                    return Err(Error::Invalid("history_selection"));
                }
                for change in changes {
                    let digest: Option<String> = tx
                        .query_row(
                            "SELECT digest FROM learning_records WHERE kind='change' AND id=?1",
                            [format!("learning_{}", change.id)],
                            |row| row.get(0),
                        )
                        .optional()?;
                    if digest.as_deref() != Some(&change.digest) {
                        return Err(Error::CatalogueChanged);
                    }
                }
                for change in changes {
                    remove(tx, &change.id)?;
                }
                (None, changes.len() as u64)
            }
        };
        state.revision = lifecycle::advance(state.revision)?;
        write(tx, Record::Lifecycle(state))?;
        operation_finish_in(
            tx,
            &request.operation,
            "history_clear",
            request,
            OperationResult::HistoryCleared {
                through_sequence,
                removed_count,
            },
        )
    })
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct HistoryQuery {
    pub target_id: Option<String>,
    pub before_sequence: Option<u64>,
    pub limit: Option<usize>,
    pub history_stamp: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct HistoryItem {
    pub change: Change,
    pub digest: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct HistoryPage {
    pub items: Vec<HistoryItem>,
    pub total: u64,
    pub next_sequence: Option<u64>,
    pub operation_epoch: u64,
    pub cleared_through: u64,
    pub history_stamp: String,
}

pub(crate) struct ChangeContext {
    pub current: Option<Entry>,
    pub qualification: Option<catalogue::Qualification>,
    pub usage_batch_id: Option<String>,
    pub evidence: Vec<Evidence>,
}

pub(crate) fn change_contexts(store: &Store, changes: &[Change]) -> Result<Vec<ChangeContext>, Error> {
    use std::collections::btree_map::Entry as MapEntry;
    if changes.len() > 100 {
        return Err(Error::Invalid("history_context_limit"));
    }
    let mut conn = knowledge::open(store)?;
    let tx = conn.transaction()?;
    let mut eligibility = catalogue::Eligibility::new(store, &tx)?;
    let mut current = std::collections::BTreeMap::new();
    let mut batches = std::collections::BTreeMap::new();
    let mut evidence = std::collections::BTreeMap::new();
    let at = now();
    let mut result = Vec::with_capacity(changes.len());
    for change in changes {
        if let MapEntry::Vacant(slot) = current.entry(change.target_id.clone()) {
            let entry = read_entry(&tx, &change.target_id)?;
            let qualification = entry.as_ref().map(|entry| eligibility.qualification(entry, at)).transpose()?;
            slot.insert((entry, qualification));
        }
        if let MapEntry::Vacant(slot) = batches.entry(change.batch_id.clone()) {
            let usage_batch_id = match load(&tx, &change.batch_id)? {
                Some(Record::Batch(batch)) => batch.draft.usage_batch_id,
                _ => None,
            };
            slot.insert(usage_batch_id);
        }
        let evidence_key = hash_json(&change.after.value.evidence_ids);
        if let MapEntry::Vacant(slot) = evidence.entry(evidence_key.clone()) {
            slot.insert(lifecycle::entry_evidence_in(&tx, &change.after)?);
        }
        let (entry, qualification) = current.get(&change.target_id).ok_or(Error::Invalid("history_context"))?;
        result.push(ChangeContext {
            current: entry.clone(),
            qualification: qualification.clone(),
            usage_batch_id: batches.get(&change.batch_id).cloned().flatten(),
            evidence: evidence.get(&evidence_key).cloned().unwrap_or_default(),
        });
    }
    if !eligibility.unchanged(store) {
        return Err(Error::CatalogueChanged);
    }
    Ok(result)
}

pub(crate) fn history_page(store: &Store, query: &HistoryQuery) -> Result<HistoryPage, Error> {
    let mut conn = knowledge::open(store)?;
    let tx = conn.transaction()?;
    let state = lifecycle_state_in(&tx)?.ok_or(Error::LifecycleInactive)?;
    let limit = query.limit.unwrap_or(25);
    if limit == 0 || limit > 50 || query.target_id.as_ref().is_some_and(|id| !valid_id(id)) {
        return Err(Error::Invalid("history_query"));
    }
    let mut inventory =
        tx.prepare("SELECT id,digest FROM learning_records WHERE kind='change' ORDER BY id")?;
    let held = inventory
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let history_stamp = hash_json(&(held, state.cleared_through));
    if query.before_sequence.is_some() && query.history_stamp.as_ref() != Some(&history_stamp) {
        return Err(Error::CatalogueChanged);
    }
    let total = tx.query_row(
        "SELECT COUNT(*) FROM learning_records WHERE kind='change' AND (?1 IS NULL OR target=?1)",
        [&query.target_id],
        |row| row.get(0),
    )?;
    let mut statement = tx.prepare("SELECT body,digest FROM learning_records WHERE kind='change' AND (?1 IS NULL OR target=?1) AND (?2 IS NULL OR json_extract(body,'$.value.data.sequence')<?2) ORDER BY json_extract(body,'$.value.data.sequence') DESC LIMIT ?3")?;
    let mut items = statement
        .query_map(
            params![query.target_id, query.before_sequence, limit + 1],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)),
        )?
        .map(|row| {
            let (body, digest) = row?;
            match decode(&body)? {
                Record::Change(change) => Ok(HistoryItem {
                    change: *change,
                    digest,
                }),
                _ => Err(Error::Invalid("change")),
            }
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let more = items.len() > limit;
    items.truncate(limit);
    let next_sequence = more
        .then(|| items.last().map(|item| item.change.sequence))
        .flatten();
    Ok(HistoryPage {
        items,
        total,
        next_sequence,
        operation_epoch: state.operation_epoch,
        cleared_through: state.cleared_through,
        history_stamp,
    })
}
