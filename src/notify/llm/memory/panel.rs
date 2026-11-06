use super::*;
use crate::notify::llm::learning::{self as audit, Audience, Domain, Entry, Kind};

pub(crate) struct PanelSnapshot {
    pub episodes: Vec<Episode>,
    pub members: Vec<Member>,
    pub learned: Vec<super::super::learning::Entry>,
    pub revision: u64,
    pub generation: u64,
    pub knowledge_receipt: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberSelection {
    pub legacy: bool,
    pub legacy_origin: Option<super::super::learning::Origin>,
    pub audience: Option<super::super::learning::Audience>,
    pub include_learned: bool,
}

pub(crate) fn panel_snapshot(store: &Store) -> std::io::Result<PanelSnapshot> {
    let _publication = super::super::knowledge::replication::publication(store)?;
    let knowledge_receipt = super::super::knowledge::replication::receipt(store)?;
    let document = store.read(MEMORY_RECORD)?;
    let revision = document.as_ref().map_or(0, |document| document.revision);
    let record = document
        .map(|document| parse_record(document.value))
        .transpose()?
        .unwrap_or_default();
    let mut learned = audit::memory_entries(store).map_err(std::io::Error::other)?;
    learned.retain(|entry| {
        matches!(
            entry.value.audience,
            Audience::Community {
                domain: Domain::QqGroup { .. }
            } | Audience::Member {
                domain: Domain::QqGroup { .. },
                ..
            }
        )
    });
    Ok(PanelSnapshot {
        episodes: record.episodes,
        members: record.members,
        learned,
        revision,
        generation: record.generation,
        knowledge_receipt,
    })
}

fn remove_checked(
    store: &Store,
    local_id: u32,
    id: &str,
    expected: Option<(u64, u64)>,
    expected_knowledge_receipt: Option<String>,
    member: Option<MemberSelection>,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> std::io::Result<u64> {
    let id = id.to_owned();
    if let Some(selection) = &member {
        if selection.audience.as_ref().is_some_and(|audience| {
            !matches!(audience, super::super::learning::Audience::Member {
                domain: super::super::learning::Domain::QqGroup { local_id: held, .. }, key, ..
            } if *held == local_id && key == &id)
        }) || !selection.legacy && !selection.include_learned
            || selection.include_learned && (expected.is_none() || expected_knowledge_receipt.is_none() || selection.audience.is_none())
            || selection.legacy && selection.audience.as_ref().is_some_and(|audience| {
                !matches!(audience, super::super::learning::Audience::Member {
                    domain: super::super::learning::Domain::QqGroup { local_id: held, binding },
                    origin: super::super::learning::Origin::QqGroup {local_id:source,binding:source_binding}, ..
                } if held == source && binding == source_binding
                    && selection.legacy_origin.as_ref()==Some(&super::super::learning::Origin::QqGroup { local_id:*source,binding:source_binding.clone() }))
            })
        {
            return Err(invalid("成员删除范围无效，请重新读取"));
        }
    }
    let snapshot = panel_snapshot(store)?;
    if expected_knowledge_receipt
        .as_ref()
        .is_some_and(|expected| expected != &snapshot.knowledge_receipt)
        || id.starts_with("le_") && (expected.is_none() || expected_knowledge_receipt.is_none())
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            "学习记忆已更新，请重新读取",
        ));
    }
    let matching = |entry: &Entry| {
        matches!(&entry.value.audience, Audience::Community {domain:Domain::QqGroup {local_id:held,..}}
            | Audience::Member {domain:Domain::QqGroup {local_id:held,..},..} if *held==local_id)
            && if let Some(selection) = &member {
                selection.include_learned
                    && selection.audience.as_ref() == Some(&entry.value.audience)
                    && entry.value.kind == Kind::MemberNote
                    && !matches!(
                        entry.value.status,
                        audit::Status::Retracted | audit::Status::Disabled
                    )
            } else {
                entry.id == id && entry.value.kind == Kind::Episode
            }
    };
    let removed = snapshot
        .learned
        .into_iter()
        .filter(matching)
        .collect::<Vec<_>>();
    if member
        .as_ref()
        .is_some_and(|selection| selection.include_learned && removed.is_empty())
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::WouldBlock,
            "成员删除目标已更新，请重新读取",
        ));
    }
    let checking = Arc::clone(&current);
    let revision = crate::notify::bot_profile::mutate_with_knowledge_receipt(
        store,
        &snapshot.knowledge_receipt,
        || Ok(()),
        move |tx| {
            if !checking() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "记忆修改权限已失效",
                ));
            }
            let document = tx.read(MEMORY_RECORD)?;
            let revision = document.as_ref().map_or(0, |document| document.revision);
            let mut record = document
                .map(|document| parse_record(document.value))
                .transpose()?
                .unwrap_or_default();
            if expected.is_some_and(|(expected_revision, expected_generation)| {
                expected_revision != revision || expected_generation != record.generation
            }) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "记忆已更新，请重新读取后重试",
                ));
            }
            if let Some(selection) = &member {
                if selection.legacy
                    && !record.members.iter().any(|row| {
                        row.local_id == local_id
                            && row.key == id
                            && row.origin == selection.legacy_origin
                    })
                {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WouldBlock,
                        "成员删除目标已更新，请重新读取",
                    ));
                }
            }
            let before = record.members.len() + record.episodes.len();
            if let Some(selection) = &member {
                if selection.legacy {
                    record.members.retain(|row| {
                        row.local_id != local_id
                            || row.key != id
                            || row.origin != selection.legacy_origin
                    });
                }
            } else {
                record
                    .episodes
                    .retain(|row| row.local_id != local_id || episode_id(row) != id);
            }
            if before == record.members.len() + record.episodes.len() && removed.is_empty() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "记忆已不存在",
                ));
            }
            record.generation = record
                .generation
                .checked_add(1)
                .ok_or_else(|| invalid("记忆版本已用尽"))?;
            cleanup::queue_entries(&mut record, &removed)?;
            record.revision = record.revision.saturating_add(1);
            record.updated_at = crate::storage::now();
            if !checking() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "记忆修改权限已失效",
                ));
            }
            tx.write(
                MEMORY_RECORD,
                serde_json::to_value(record).map_err(std::io::Error::other)?,
            )
        },
    )?;
    cleanup::reconcile(store, &crate::notify::local_node_id(), current)?;
    Ok(revision)
}

pub(crate) fn delete_episode_checked(
    store: &Store,
    local_id: u32,
    id: &str,
    expected: Option<(u64, u64)>,
    expected_knowledge_receipt: Option<String>,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> std::io::Result<u64> {
    remove_checked(
        store,
        local_id,
        id,
        expected,
        expected_knowledge_receipt,
        None,
        current,
    )
}

pub(crate) fn delete_member_checked(
    store: &Store,
    local_id: u32,
    key: &str,
    expected: Option<(u64, u64)>,
    expected_knowledge_receipt: Option<String>,
    selection: MemberSelection,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> std::io::Result<u64> {
    remove_checked(
        store,
        local_id,
        key,
        expected,
        expected_knowledge_receipt,
        Some(selection),
        current,
    )
}
