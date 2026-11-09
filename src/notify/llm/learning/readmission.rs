use super::*;

#[cfg(test)]
#[path = "readmission_tests.rs"]
mod tests;

pub(super) fn after_clear(
    tx: &Transaction<'_>,
    before: &Entry,
    candidate: &Candidate,
    batch: &BatchDraft,
    at: u64,
) -> Result<Option<Value>, Error> {
    if before.value.status != Status::Retracted
        || candidate.target_id.is_some()
        || candidate.expected_revision != 0
        || candidate.value.identity() != before.id
        || candidate.value.kind != before.value.kind
        || candidate.value.audience != before.value.audience
        || !before.batch_id.is_empty()
        || before.revision < 2
        || at
            .checked_sub(before.updated_at)
            .is_none_or(|elapsed| elapsed >= BATCH_LIFETIME)
        || before.change_id
            != format!(
                "lc_{}",
                hash_json(&("source_rejected", &before.id, before.revision - 1,))
            )
    {
        return Ok(None);
    }
    let Some((deletion, cutoff)) = clearing(tx, before, &batch.guard)? else {
        return Ok(None);
    };
    let Some(previous) = leaves(tx, &before.value.evidence_ids, true, at)? else {
        return Ok(None);
    };
    if before.value.audience.domain() != Some(&deletion.domain)
        && !previous
            .iter()
            .any(|source| deleted_evidence(&deletion, source))
    {
        return Ok(None);
    }
    let value = resolve_value(tx, &candidate.value, &batch.evidence)?;
    let Some(sources) = leaves(tx, &value.evidence_ids, false, at)? else {
        return Ok(None);
    };
    let previous_messages = previous
        .iter()
        .filter_map(message_identity)
        .collect::<BTreeSet<_>>();
    for source in &sources {
        let Source::Message { origin, .. } = &source.source else {
            return Ok(None);
        };
        if origin != &batch.guard.source
            || source.audience.domain() != Some(&deletion.domain)
            || source.observed_at <= cutoff
            || check_source(tx, source, at).is_err()
            || message_identity(source).is_none_or(|identity| previous_messages.contains(&identity))
        {
            return Ok(None);
        }
    }
    Ok(Some(value))
}

fn message_identity(source: &Evidence) -> Option<String> {
    match &source.source {
        Source::Message {
            origin, message_id, ..
        } => Some(hash_json(&(origin, message_id))),
        _ => None,
    }
}

fn clearing(
    conn: &Connection,
    before: &Entry,
    guard: &Guard,
) -> Result<Option<(Deletion, u64)>, Error> {
    let mut head = read_clear_head(conn, &guard.domain)?;
    let mut visited = BTreeSet::new();
    let mut cutoff = 0;
    for _step in 0..64 {
        let Some(current) = head else {
            return Ok(None);
        };
        if current.domain != guard.domain
            || current.memory_generation > guard.memory_generation
            || !visited.insert(current.deletion_id.clone())
        {
            return Ok(None);
        }
        let Some(Record::Deletion(deletion)) = load(conn, &current.deletion_id)? else {
            return Ok(None);
        };
        if deletion.domain != current.domain
            || deletion.memory_generation != current.memory_generation
        {
            return Ok(None);
        }
        if matches!(deletion.selection, DeleteSelection::Domain) {
            cutoff = cutoff.max(deletion.at);
            if deletion.at == before.updated_at {
                return Ok(Some((deletion, cutoff)));
            }
        }
        if deletion
            .previous_head
            .as_ref()
            .is_some_and(|previous| previous.memory_generation >= current.memory_generation)
        {
            return Ok(None);
        }
        head = deletion.previous_head;
    }
    Ok(None)
}

fn leaves(
    conn: &Connection,
    ids: &[String],
    allow_knowledge: bool,
    at: u64,
) -> Result<Option<Vec<Evidence>>, Error> {
    let mut pending = ids
        .iter()
        .cloned()
        .map(|id| (id, false))
        .collect::<Vec<_>>();
    let mut active = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut sources = Vec::new();
    while let Some((id, leaving)) = pending.pop() {
        if leaving {
            active.remove(&id);
            continue;
        }
        if active.contains(&id) {
            return Ok(None);
        }
        if !visited.insert(id.clone()) {
            continue;
        }
        if visited.len() > 64 {
            return Ok(None);
        }
        if allow_knowledge && denied(conn, &id, at)? {
            return Ok(None);
        }
        let Some(Record::Evidence(source)) = load(conn, &id)? else {
            return Ok(None);
        };
        active.insert(id.clone());
        pending.push((id, true));
        match &source.source {
            Source::Projection { sources, .. } => {
                pending.extend(sources.iter().cloned().map(|id| (id, false)))
            }
            Source::Knowledge { entry_id, revision } if allow_knowledge => {
                let Some(entry) = read_entry(conn, entry_id)? else {
                    return Ok(None);
                };
                if entry.revision != *revision {
                    return Ok(None);
                }
                pending.extend(entry.value.evidence_ids.into_iter().map(|id| (id, false)));
            }
            Source::Knowledge { .. } => return Ok(None),
            _ => sources.push(source),
        }
    }
    Ok((!sources.is_empty()).then_some(sources))
}
