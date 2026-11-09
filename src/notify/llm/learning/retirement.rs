use super::*;
use lifecycle::{EntryVersion, OperationKey, OperationResult};
use serde_json::json;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    pub id: String,
    pub expected_revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentImpact {
    pub document_id: String,
    pub block_id: String,
    pub document_revision: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeletePreview {
    pub targets: Vec<Target>,
    pub dependents: Vec<Target>,
    pub document_blocks: Vec<DocumentImpact>,
    pub shared_source_preserved: usize,
    pub impact_digest: String,
    pub operation_epoch: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteRequest {
    pub operation: OperationKey,
    pub targets: Vec<Target>,
    pub impact_digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MergeRequest {
    pub operation: OperationKey,
    pub target: Target,
    pub donors: Vec<Target>,
    pub impact_digest: String,
    pub text: String,
    pub context: String,
    pub evidence_ids: Vec<String>,
}

pub(crate) fn merge_entries(
    store: &Store,
    request: &MergeRequest,
    valid: &dyn Fn() -> bool,
) -> Result<OperationReceipt, Error> {
    ensure_operation_capacity(store, &request.operation, valid)?;
    knowledge::replication::edit_with_guarded(store, valid, |tx| {
        if let Some(receipt) = operation_begin_in(tx, &request.operation, "entry_merge", request)? {
            return Ok(receipt);
        }
        if request.donors.is_empty() || request.donors.len() >= 50 {
            return Err(Error::Invalid("merge_targets"));
        }
        let targets = std::iter::once(request.target.clone())
            .chain(request.donors.iter().cloned())
            .collect::<Vec<_>>();
        let preview = preview_in(tx, &targets)?;
        if preview.impact_digest != request.impact_digest {
            return Err(Error::ImpactChanged);
        }
        let before = read_entry(tx, &request.target.id)?.ok_or(Error::NotFound)?;
        if matches!(
            before.value.kind,
            Kind::AdminRule | Kind::CharacterAssociation | Kind::CharacterProfile | Kind::Style
        ) || before.value.status == Status::Retracted
        {
            return Err(Error::Invalid("merge_kind"));
        }
        let mut allowed_sources = before
            .value
            .evidence_ids
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>();
        for donor in &request.donors {
            let donor = read_entry(tx, &donor.id)?.ok_or(Error::NotFound)?;
            if donor.value.kind != before.value.kind
                || donor.value.audience != before.value.audience
                || donor.value.status == Status::Retracted
            {
                return Err(Error::Invalid("merge_scope"));
            }
            allowed_sources.extend(donor.value.evidence_ids);
        }
        if request.evidence_ids.is_empty()
            || request.evidence_ids.len() > MAX_REFERENCES
            || request
                .evidence_ids
                .iter()
                .any(|id| !allowed_sources.contains(id))
            || request.evidence_ids.iter().collect::<BTreeSet<_>>().len()
                != request.evidence_ids.len()
        {
            return Err(Error::Invalid("merge_sources"));
        }
        let at = now();
        let mut independent = BTreeSet::new();
        let mut selected = Vec::new();
        for id in &request.evidence_ids {
            let Some(Record::Evidence(source)) = load(tx, id)? else {
                return Err(Error::Invalid("evidence_missing"));
            };
            check_source(tx, &source, at)?;
            let mut probe = before.clone();
            probe.value.evidence_ids = vec![id.clone()];
            let support = support(tx, &probe)?;
            if !support.complete {
                return Err(Error::Revoked);
            }
            if support
                .leaves
                .iter()
                .any(|leaf| !independent.contains(leaf))
            {
                independent.extend(support.leaves);
                selected.push(id.clone());
            }
        }
        let mut value = before.value.clone();
        value.text = request.text.clone();
        value.context = request.context.clone();
        value.evidence_ids = selected;
        value.status = Status::UserConfirmed;
        validate_value(&value)?;
        let change_id = format!(
            "lc_{}",
            hash_json(&("merge", &request.operation, &before.id))
        );
        let after = Entry {
            revision: lifecycle::advance(before.revision)?,
            change_id: change_id.clone(),
            batch_id: String::new(),
            updated_at: at,
            value,
            ..before.clone()
        };
        if lifecycle::retired_in(tx, &after.id)?.is_some()
            && !lifecycle::retired_allows(tx, &after)?
        {
            return Err(Error::Revoked);
        }
        let mut state = lifecycle_state_in(tx)?.ok_or(Error::LifecycleInactive)?;
        state.retirement_epoch = lifecycle::advance(state.retirement_epoch)?;
        state.revision = lifecycle::advance(state.revision)?;
        write(tx, Record::Lifecycle(state.clone()))?;
        save_change_unpruned(
            tx,
            &mut Change {
                id: change_id,
                target_id: after.id.clone(),
                batch_id: String::new(),
                at,
                author: Author::Operator,
                before: Some(before),
                after: after.clone(),
                reverts: None,
                reviewed_at: Some(at),
                revert_fields: Vec::new(),
                sequence: 0,
            },
        )?;
        let mut versions = vec![EntryVersion {
            id: after.id,
            revision: after.revision,
        }];
        for donor in &request.donors {
            let donor = read_entry(tx, &donor.id)?.ok_or(Error::NotFound)?;
            let after = retract_in(tx, donor, &request.operation, state.retirement_epoch, true)?;
            versions.push(EntryVersion {
                id: after.id,
                revision: after.revision,
            });
        }
        for dependent in &preview.dependents {
            let entry = read_entry(tx, &dependent.id)?.ok_or(Error::NotFound)?;
            retract_in(tx, entry, &request.operation, state.retirement_epoch, false)?;
        }
        let current = read_entry(tx, &request.target.id)?.ok_or(Error::NotFound)?;
        if !entry_eligible_in(store, tx, &current, at)? {
            return Err(Error::Revoked);
        }
        compact(tx, at)?;
        operation_finish_in(
            tx,
            &request.operation,
            "entry_merge",
            request,
            OperationResult::Entries { entries: versions },
        )
    })
}

pub(crate) struct Support {
    pub leaves: Vec<String>,
    pub complete: bool,
}

fn fingerprint(source: &Source) -> Result<String, Error> {
    let normalized = match source {
        Source::Web { url, .. } => {
            let mut url = reqwest::Url::parse(url).map_err(|_| Error::Invalid("source_url"))?;
            url.set_fragment(None);
            json!({"kind":"web","url":url.as_str()})
        }
        Source::Message {
            origin,
            generation,
            message_id,
            ..
        } => {
            json!({"kind":"message","origin":origin,"generation":generation,"message_id":message_id})
        }
        Source::Runtime { reference, subject } => {
            json!({"kind":"runtime","reference":reference,"subject":subject})
        }
        Source::Stream {
            platform,
            stream_id,
            title_revision,
        } => {
            json!({"kind":"stream","platform":platform,"stream_id":stream_id,"title_revision":title_revision})
        }
        Source::Administrator {
            principal,
            operation_id,
        } => json!({"kind":"administrator","principal":principal,"operation_id":operation_id}),
        _ => return Err(Error::Invalid("source_leaf")),
    };
    Ok(hash_json(&("retired-leaf-v1", normalized)))
}

pub(crate) fn support(conn: &Connection, entry: &Entry) -> Result<Support, Error> {
    let mut pending = entry
        .value
        .evidence_ids
        .iter()
        .cloned()
        .map(|id| (id, false))
        .collect::<Vec<_>>();
    let mut visited = BTreeSet::new();
    let mut active = BTreeSet::new();
    let mut leaves = BTreeSet::new();
    let mut complete = true;
    while let Some((id, leaving)) = pending.pop() {
        if leaving {
            active.remove(&id);
            continue;
        }
        if active.contains(&id) {
            complete = false;
            leaves.insert(hash_json(&("retired-cycle-v1", &id)));
            continue;
        }
        if !visited.insert(id.clone()) {
            continue;
        }
        if visited.len() > 64 {
            return Err(Error::Capacity("source_graph"));
        }
        active.insert(id.clone());
        pending.push((id.clone(), true));
        let Some(Record::Evidence(evidence)) = load(conn, &id)? else {
            complete = false;
            leaves.insert(hash_json(&("retired-missing-v1", id)));
            continue;
        };
        match &evidence.source {
            Source::Projection { sources, .. } => {
                pending.extend(sources.iter().cloned().map(|id| (id, false)))
            }
            Source::Knowledge { entry_id, revision } => match read_entry(conn, entry_id)? {
                Some(ancestor) if ancestor.revision == *revision => pending.extend(
                    ancestor
                        .value
                        .evidence_ids
                        .into_iter()
                        .map(|id| (id, false)),
                ),
                _ => {
                    complete = false;
                    leaves.insert(hash_json(&("retired-ancestor-v1", entry_id, revision)));
                }
            },
            source => {
                leaves.insert(fingerprint(source)?);
            }
        }
    }
    if leaves.len() > 128 {
        return Err(Error::Capacity("retirement_sources"));
    }
    Ok(Support {
        leaves: leaves.into_iter().collect(),
        complete,
    })
}

fn references(conn: &Connection, entry: &Entry, targets: &BTreeSet<String>) -> Result<bool, Error> {
    let mut pending = entry.value.evidence_ids.clone();
    let mut visited = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if !visited.insert(id.clone()) {
            continue;
        }
        if visited.len() > 64 {
            return Err(Error::Capacity("source_graph"));
        }
        let Some(Record::Evidence(evidence)) = load(conn, &id)? else {
            continue;
        };
        match evidence.source {
            Source::Knowledge { entry_id, .. } if targets.contains(&entry_id) => return Ok(true),
            Source::Knowledge { entry_id, .. } => {
                if let Some(ancestor) = read_entry(conn, &entry_id)? {
                    pending.extend(ancestor.value.evidence_ids);
                }
            }
            Source::Projection { sources, .. } => pending.extend(sources),
            _ => {}
        }
    }
    Ok(false)
}

fn validate_targets(targets: &[Target]) -> Result<(), Error> {
    let ids = targets
        .iter()
        .map(|target| &target.id)
        .collect::<BTreeSet<_>>();
    if targets.is_empty()
        || targets.len() > 50
        || ids.len() != targets.len()
        || targets.iter().any(|target| {
            !valid_id(&target.id)
                || target.expected_revision == 0
                || target.expected_revision > i64::MAX as u64
        })
    {
        return Err(Error::Invalid("entry_targets"));
    }
    Ok(())
}

pub(crate) fn preview_in(conn: &Connection, targets: &[Target]) -> Result<DeletePreview, Error> {
    validate_targets(targets)?;
    let state = lifecycle_state_in(conn)?.ok_or(Error::LifecycleInactive)?;
    let mut selected = BTreeSet::new();
    let mut source_ids = BTreeSet::new();
    for target in targets {
        let entry = read_entry(conn, &target.id)?.ok_or(Error::NotFound)?;
        if entry.revision != target.expected_revision {
            return Err(Error::Conflict(entry.revision));
        }
        selected.insert(target.id.clone());
        source_ids.extend(support(conn, &entry)?.leaves);
    }
    let mut dependents = Vec::new();
    let mut shared_source_preserved = 0;
    for record in records(conn, "entry", MAX_ENTRIES)? {
        let Record::Entry(entry) = record else {
            continue;
        };
        if selected.contains(&entry.id) || entry.value.status == Status::Retracted {
            continue;
        }
        if references(conn, &entry, &selected)? {
            dependents.push(Target {
                id: entry.id,
                expected_revision: entry.revision,
            });
        } else if support(conn, &entry)?
            .leaves
            .iter()
            .any(|id| source_ids.contains(id))
        {
            shared_source_preserved += 1;
        }
    }
    dependents.sort_by(|left, right| left.id.cmp(&right.id));
    let affected = selected
        .iter()
        .cloned()
        .chain(dependents.iter().map(|target| target.id.clone()))
        .collect::<BTreeSet<_>>();
    let mut document_blocks = Vec::new();
    for publication in publications_in(conn)? {
        for block in publication.blocks {
            if let knowledge::lineage::Origin::Local { entries, .. } = block.origin {
                if entries.iter().any(|entry| affected.contains(&entry.id)) {
                    document_blocks.push(DocumentImpact {
                        document_id: publication.document_id.clone(),
                        block_id: block.id,
                        document_revision: publication.document_revision,
                    });
                }
            }
        }
    }
    document_blocks.sort_by(|left, right| {
        (&left.document_id, &left.block_id).cmp(&(&right.document_id, &right.block_id))
    });
    let mut targets = targets.to_vec();
    targets.sort_by(|left, right| left.id.cmp(&right.id));
    let impact_digest = hash_json(&(&targets, &dependents, &document_blocks));
    Ok(DeletePreview {
        targets,
        dependents,
        document_blocks,
        shared_source_preserved,
        impact_digest,
        operation_epoch: state.operation_epoch,
    })
}

pub(crate) fn delete_preview(store: &Store, targets: &[Target]) -> Result<DeletePreview, Error> {
    preview_in(&knowledge::open(store)?, targets)
}

fn retract_in(
    tx: &Transaction<'_>,
    entry: Entry,
    operation: &OperationKey,
    epoch: u64,
    retired: bool,
) -> Result<Entry, Error> {
    let at = now();
    let mut value = entry.value.clone();
    value.status = Status::Retracted;
    let revision = lifecycle::advance(entry.revision)?;
    let change_id = format!("lc_{}", hash_json(&("retire", operation, &entry.id)));
    let after = Entry {
        revision,
        change_id: change_id.clone(),
        batch_id: String::new(),
        updated_at: at,
        value,
        ..entry.clone()
    };
    if retired {
        let support = support(tx, &entry)?;
        let old = lifecycle::retired_in(tx, &entry.id)?;
        let leaves = old
            .as_ref()
            .map(|old| old.blocked_leaves.clone())
            .unwrap_or_default()
            .into_iter()
            .chain(support.leaves)
            .collect::<BTreeSet<_>>();
        let retired = RetiredEntry {
            entry_id: entry.id.clone(),
            identity_digest: hash_json(&(
                entry.value.kind,
                &entry.value.topic,
                &entry.value.predicate,
                &entry.value.audience,
            )),
            retired_revision: revision,
            retirement_epoch: epoch,
            retired_at: at,
            blocked_leaves: leaves.into_iter().collect(),
            source_cut_complete: support.complete
                && old.as_ref().is_none_or(|old| old.source_cut_complete),
            reopened_revision: None,
        };
        lifecycle::validate_retired(&retired)?;
        write(tx, Record::Retired(retired))?;
    }
    save_change_unpruned(
        tx,
        &mut Change {
            id: change_id,
            target_id: entry.id.clone(),
            batch_id: String::new(),
            at,
            author: Author::Operator,
            before: Some(entry),
            after: after.clone(),
            reverts: None,
            reviewed_at: Some(at),
            revert_fields: Vec::new(),
            sequence: 0,
        },
    )?;
    Ok(after)
}

pub(crate) fn delete_entries(
    store: &Store,
    request: &DeleteRequest,
    valid: &dyn Fn() -> bool,
) -> Result<OperationReceipt, Error> {
    ensure_operation_capacity(store, &request.operation, valid)?;
    knowledge::replication::edit_with_guarded(store, valid, |tx| {
        if let Some(receipt) = operation_begin_in(tx, &request.operation, "entry_delete", request)?
        {
            return Ok(receipt);
        }
        let preview = preview_in(tx, &request.targets)?;
        for target in &preview.targets {
            if read_entry(tx, &target.id)?.is_some_and(|entry| entry.value.kind == Kind::CharacterProfile) {
                return Err(Error::Invalid("specialized_target_editor_required"));
            }
        }
        if preview.impact_digest != request.impact_digest {
            return Err(Error::ImpactChanged);
        }
        let mut state = lifecycle_state_in(tx)?.ok_or(Error::LifecycleInactive)?;
        state.retirement_epoch = lifecycle::advance(state.retirement_epoch)?;
        state.revision = lifecycle::advance(state.revision)?;
        write(tx, Record::Lifecycle(state.clone()))?;
        let mut entries = Vec::new();
        for target in &preview.targets {
            let entry = read_entry(tx, &target.id)?.ok_or(Error::NotFound)?;
            let after = retract_in(tx, entry, &request.operation, state.retirement_epoch, true)?;
            entries.push(EntryVersion {
                id: after.id,
                revision: after.revision,
            });
        }
        for target in &preview.dependents {
            let entry = read_entry(tx, &target.id)?.ok_or(Error::NotFound)?;
            retract_in(tx, entry, &request.operation, state.retirement_epoch, false)?;
        }
        compact(tx, now())?;
        operation_finish_in(
            tx,
            &request.operation,
            "entry_delete",
            request,
            OperationResult::Entries { entries },
        )
    })
}

pub(crate) fn retire_character_in(
    tx: &Transaction<'_>,
    entry: Entry,
    operation: &OperationKey,
) -> Result<Entry, Error> {
    if entry.value.kind != Kind::CharacterProfile {
        return Err(Error::Invalid("character_profile"));
    }
    let mut state = lifecycle_state_in(tx)?.ok_or(Error::LifecycleInactive)?;
    state.retirement_epoch = lifecycle::advance(state.retirement_epoch)?;
    state.revision = lifecycle::advance(state.revision)?;
    write(tx, Record::Lifecycle(state.clone()))?;
    retract_in(tx, entry, operation, state.retirement_epoch, true)
}

pub(crate) fn candidate_value(
    conn: &Connection,
    id: &str,
    value: &mut Value,
) -> Result<Option<u64>, Error> {
    let Some(retired) = lifecycle::retired_in(conn, id)? else {
        return Ok(None);
    };
    if !retired.source_cut_complete
        || retired.identity_digest
            != hash_json(&(value.kind, &value.topic, &value.predicate, &value.audience))
    {
        return Err(Error::Revoked);
    }
    let probe = Entry {
        id: id.into(),
        revision: retired.retired_revision,
        change_id: "probe".into(),
        batch_id: String::new(),
        created_at: 0,
        updated_at: 0,
        value: value.clone(),
    };
    let support = support(conn, &probe)?;
    if !support.complete
        || support
            .leaves
            .iter()
            .any(|leaf| retired.blocked_leaves.contains(leaf))
    {
        return Err(Error::Revoked);
    }
    if retired.reopened_revision.is_none() {
        value.status = Status::Candidate;
    }
    Ok(Some(retired.retired_revision))
}
