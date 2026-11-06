use super::*;
use crate::notify::llm::learning::{
    self as audit, ClearHead, DeleteSelection, Deletion, Domain, Entry, Origin,
};
use std::io;

#[cfg(test)]
mod head_tests;
#[cfg(test)]
mod tests;

type Current = Arc<dyn Fn() -> bool + Send + Sync>;
const MAX_PENDING: usize = 32;
const MAX_BYTES: usize = 32 * 1024;

#[derive(Debug)]
pub(crate) struct PendingCleanup;

impl std::fmt::Display for PendingCleanup {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("记忆已清除，关联知识清理待完成")
    }
}
impl std::error::Error for PendingCleanup {}

pub(crate) fn is_pending(error: &io::Error) -> bool {
    error
        .get_ref()
        .is_some_and(|error| error.is::<PendingCleanup>())
}

fn pending_error() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, PendingCleanup)
}

pub(super) fn validate(pending: &[Deletion]) -> io::Result<()> {
    if pending.len() > MAX_PENDING
        || serde_json::to_vec(pending).map_err(io::Error::other)?.len() > MAX_BYTES
    {
        return Err(invalid("记忆清理尚未完成，请稍后重试"));
    }
    let mut domains = Vec::new();
    for deletion in pending {
        audit::validate_deletion(deletion).map_err(|_| invalid("记忆清理记录无效"))?;
        if domains.contains(&deletion.domain) {
            return Err(invalid("同一记忆域的清理尚未完成"));
        }
        domains.push(deletion.domain.clone());
    }
    Ok(())
}

pub(super) fn validate_heads(
    pending: &[Deletion],
    heads: &[ClearHead],
    generation: u64,
) -> io::Result<()> {
    validate(pending)?;
    audit::validate_clear_heads(heads, generation).map_err(io::Error::other)?;
    if pending.iter().any(|deletion| {
        !heads.iter().any(|head| {
            head.domain == deletion.domain
                && head.memory_generation == deletion.memory_generation
                && head.deletion_id == deletion.id
        })
    }) {
        return Err(invalid("记忆清理版本不完整"));
    }
    Ok(())
}

pub(super) fn queue(
    pending: &mut Vec<Deletion>,
    heads: &mut Vec<ClearHead>,
    domain: Domain,
    generation: u64,
    selection: DeleteSelection,
) -> io::Result<()> {
    if pending.iter().any(|deletion| deletion.domain == domain) {
        return Err(pending_error());
    }
    let at = crate::storage::now();
    let previous_head = heads.iter().find(|head| head.domain == domain).cloned();
    let id = format!(
        "ldel_{}",
        audit::hash_json(&(&domain, generation, at, &selection, &previous_head))
    );
    let deletion = Deletion {
        id: id.clone(),
        domain: domain.clone(),
        memory_generation: generation,
        at,
        selection,
        previous_head,
    };
    audit::validate_deletion(&deletion).map_err(io::Error::other)?;
    let mut next_heads = heads.clone();
    next_heads.retain(|head| head.domain != domain);
    next_heads.push(ClearHead {
        domain,
        memory_generation: generation,
        deletion_id: id,
    });
    next_heads.sort_by_key(|head| audit::hash_json(&head.domain));
    audit::validate_clear_heads(&next_heads, generation).map_err(io::Error::other)?;
    let mut next_pending = pending.clone();
    next_pending.push(deletion);
    validate(&next_pending)?;
    *pending = next_pending;
    *heads = next_heads;
    Ok(())
}

pub(super) fn domains(
    tx: &crate::storage::Transaction<'_>,
    entries: &[Entry],
    selected: Option<u32>,
) -> io::Result<Vec<Domain>> {
    let config =
        crate::notify::store::parse_config(tx.read(crate::notify::store::CONFIG_RECORD)?)?.0;
    let roster =
        crate::notify::groups::parse_roster(tx.read(crate::notify::groups::GROUPS_RECORD)?)?;
    let mut domains = Vec::new();
    for group in roster
        .groups
        .iter()
        .filter(|group| selected.is_none_or(|id| group.local_id == id))
    {
        if let Some(binding) = crate::notify::llm::memory_binding::group_binding(&config, group) {
            domains.push(Domain::QqGroup {
                local_id: group.local_id,
                binding,
            });
        }
    }
    for entry in entries {
        if let Some(domain) = entry.value.audience.domain() {
            if matches!(domain, Domain::QqGroup { local_id, .. } if selected.is_none_or(|id| id == *local_id))
                && !domains.contains(domain)
            {
                domains.push(domain.clone());
            }
        }
    }
    Ok(domains)
}

pub(crate) fn pending(store: &Store) -> io::Result<Vec<Deletion>> {
    let mut pending = store
        .read(MEMORY_RECORD)?
        .map(|document| parse_record(document.value))
        .transpose()?
        .map_or_else(Vec::new, |record| record.cleanup);
    pending.extend(bilibili::load(store)?.map_or_else(Vec::new, |record| record.cleanup));
    Ok(pending)
}

pub(crate) fn clear_head(store: &Store, domain: &Domain) -> io::Result<Option<ClearHead>> {
    let heads = match domain {
        Domain::QqGroup { .. } => store
            .read(MEMORY_RECORD)?
            .map(|document| parse_record(document.value))
            .transpose()?
            .map_or_else(Vec::new, |record| record.clear_heads),
        Domain::BiliRoom { .. } => {
            bilibili::load(store)?.map_or_else(Vec::new, |record| record.clear_heads)
        }
    };
    Ok(heads.into_iter().find(|head| &head.domain == domain))
}

pub(crate) fn ready(store: &Store, domain: &Domain) -> bool {
    let Ok(before) = clear_head(store, domain) else {
        return false;
    };
    let Ok(sql) = audit::clear_head(store, domain) else {
        return false;
    };
    before == sql
        && pending(store)
            .is_ok_and(|pending| pending.iter().all(|deletion| &deletion.domain != domain))
        && clear_head(store, domain).is_ok_and(|after| after == before)
}

pub(crate) fn reconcile(store: &Store, writer: &str, current: Current) -> io::Result<()> {
    let deletions = pending(store)?;
    if deletions.is_empty() {
        return Ok(());
    }
    crate::notify::bot_profile::repair_publication(store).map_err(|_| pending_error())?;
    for deletion in deletions {
        if !current() {
            return Err(pending_error());
        }
        audit::apply_deletion(store, &deletion, &|| current()).map_err(|_| pending_error())?;
        let id = deletion.id;
        let valid = Arc::clone(&current);
        match deletion.domain {
            Domain::QqGroup { .. } => crate::notify::bot_profile::mutate(store, move |tx| {
                if !valid() {
                    return Err(invalid("记忆清理权限已失效"));
                }
                let mut record = tx
                    .read(MEMORY_RECORD)?
                    .map(|document| parse_record(document.value))
                    .transpose()?
                    .unwrap_or_default();
                record.cleanup.retain(|deletion| deletion.id != id);
                tx.write(
                    MEMORY_RECORD,
                    serde_json::to_value(record).map_err(io::Error::other)?,
                )?;
                Ok(())
            })
            .map_err(|_| pending_error())?,
            Domain::BiliRoom { .. } => bilibili::mutate(store, writer, valid, move |record| {
                record.cleanup.retain(|deletion| deletion.id != id);
                Ok(())
            })
            .map_err(|_| pending_error())?,
        }
    }
    Ok(())
}

pub(crate) fn compact(store: &Store, writer: &str, current: Current) -> io::Result<()> {
    reconcile(store, writer, Arc::clone(&current))?;
    audit::compact_guarded(store, &|| current()).map_err(io::Error::other)
}

pub(super) fn selected(entries: &[Entry], matching: impl Fn(&Entry) -> bool) -> DeleteSelection {
    let mut targets = Vec::new();
    let mut sources = Vec::new();
    for entry in entries.iter().filter(|entry| matching(entry)) {
        targets.push(entry.id.clone());
        sources.extend(entry.value.evidence_ids.iter().cloned());
    }
    sources.sort();
    sources.dedup();
    DeleteSelection::Entries { targets, sources }
}

pub(super) fn queue_entries(record: &mut MemoryRecord, removed: &[Entry]) -> io::Result<()> {
    let mut domains = Vec::new();
    for entry in removed {
        if let Some(domain) = entry.value.audience.domain() {
            if !domains.contains(domain) {
                domains.push(domain.clone());
            }
        }
    }
    for domain in domains {
        let selection = selected(removed, |entry| {
            entry.value.audience.domain() == Some(&domain)
        });
        queue(
            &mut record.cleanup,
            &mut record.clear_heads,
            domain,
            record.generation,
            selection,
        )?;
    }
    Ok(())
}

pub(crate) fn clear_origin(
    store: &Store,
    domain: &Domain,
    origin: &Origin,
    expected_revision: u64,
    expected_knowledge_receipt: Option<&str>,
    writer: &str,
    current: Current,
) -> io::Result<()> {
    let expected = match expected_knowledge_receipt {
        Some(receipt) => receipt.to_owned(),
        None => crate::notify::llm::knowledge::replication::receipt(store)?,
    };
    let domain = domain.clone();
    let origin = origin.clone();
    let valid = Arc::clone(&current);
    let saved_domain = domain.clone();
    match domain {
        Domain::QqGroup { local_id, .. } => {
            crate::notify::bot_profile::mutate_with_knowledge_receipt(
                store,
                &expected,
                || Ok(()),
                move |tx| {
                    if !valid() || tx.revision(MEMORY_RECORD)?.unwrap_or(0) != expected_revision {
                        return Err(io::Error::new(
                            io::ErrorKind::WouldBlock,
                            "记忆或关联已更新，请重新读取",
                        ));
                    }
                    let mut record = tx
                        .read(MEMORY_RECORD)?
                        .map(|document| parse_record(document.value))
                        .transpose()?
                        .unwrap_or_default();
                    record.members.retain(|member| {
                        member.local_id != local_id || member.origin.as_ref() != Some(&origin)
                    });
                    record.generation = record
                        .generation
                        .checked_add(1)
                        .ok_or_else(|| invalid("记忆版本已用尽"))?;
                    queue(
                        &mut record.cleanup,
                        &mut record.clear_heads,
                        saved_domain,
                        record.generation,
                        DeleteSelection::Origin { origin },
                    )?;
                    if !valid() {
                        return Err(io::Error::new(
                            io::ErrorKind::WouldBlock,
                            "记忆清理权限已失效",
                        ));
                    }
                    tx.write(
                        MEMORY_RECORD,
                        serde_json::to_value(record).map_err(io::Error::other)?,
                    )?;
                    Ok(())
                },
            )?
        }
        Domain::BiliRoom { room_id } => bilibili::clear_with_knowledge_receipt(
            store,
            room_id,
            expected_revision,
            Some(&expected),
            writer,
            Arc::clone(&current),
        )?,
    }
    reconcile(store, writer, current)
}
