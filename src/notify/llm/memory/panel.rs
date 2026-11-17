//! Read and remove scoped member identities and explicitly authored notes.
use super::*;
use crate::notify::scope::{Audience, Domain, Origin};

pub(crate) struct PanelSnapshot {
    pub members: Vec<Member>,
    pub notes: Vec<curated::Note>,
    pub revision: u64,
    pub generation: u64,
}

pub(crate) struct MemberSelection {
    pub domain: Option<Domain>,
    pub origin: Option<Origin>,
}

impl<'de> serde::Deserialize<'de> for MemberSelection {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            domain: serde_json::Value,
            origin: serde_json::Value,
        }
        let raw = Raw::deserialize(deserializer)?;
        Ok(Self {
            domain: serde_json::from_value(raw.domain).map_err(serde::de::Error::custom)?,
            origin: serde_json::from_value(raw.origin).map_err(serde::de::Error::custom)?,
        })
    }
}

pub(super) fn domain_for(member: &Member, current_qq: Option<&Domain>) -> Option<Domain> {
    match &member.origin {
        Some(Origin::QqGroup { local_id, binding }) if *local_id == member.local_id => {
            Some(Domain::QqGroup {
                local_id: *local_id,
                binding: binding.clone(),
            })
        }
        Some(Origin::BiliRoom { .. }) => current_qq.cloned(),
        _ => None,
    }
}

pub(super) fn qq_domain(store: &Store, local_id: u32) -> Option<Domain> {
    match crate::notify::llm::memory_binding::origin_for_scope(store, Scope::Group(local_id))
        .ok()?
    {
        Origin::QqGroup { local_id, binding } => Some(Domain::QqGroup { local_id, binding }),
        _ => None,
    }
}

pub(crate) fn panel_snapshot(store: &Store) -> std::io::Result<PanelSnapshot> {
    let document = store.read(MEMORY_RECORD)?;
    let revision = document.as_ref().map_or(0, |document| document.revision);
    let record = document
        .map(|document| parse_record(document.value))
        .transpose()?
        .unwrap_or_default();
    Ok(PanelSnapshot {
        members: record.members,
        notes: record.notes,
        revision,
        generation: record.generation,
    })
}

/// Member rows include orphaned explicit notes, with exact origin selection for deletion.
pub(crate) fn member_rows(
    store: &Store,
    snapshot: &PanelSnapshot,
    names: &std::collections::HashMap<u32, String>,
) -> Vec<serde_json::Value> {
    use serde_json::json;
    let mut domains = std::collections::HashMap::new();
    for member in &snapshot.members {
        domains
            .entry(member.local_id)
            .or_insert_with(|| qq_domain(store, member.local_id));
    }
    for note in &snapshot.notes {
        if let Some(Domain::QqGroup { local_id, .. }) = note.audience.domain() {
            domains
                .entry(*local_id)
                .or_insert_with(|| qq_domain(store, *local_id));
        }
    }
    let mut members = snapshot.members.iter().map(|member| {
        let domain=domain_for(member,domains.get(&member.local_id).and_then(Option::as_ref));
        let audience=domain.as_ref().zip(member.origin.as_ref()).map(|(domain,origin)| Audience::Member {
            domain:domain.clone(),origin:origin.clone(),key:member.key.clone() });
        let notes = snapshot.notes.iter().filter(|note| Some(&note.audience) == audience.as_ref()).collect::<Vec<_>>();
        json!({"local_id":member.local_id,"group":names.get(&member.local_id).cloned().unwrap_or_default(),
            "key":member.key,"label":member.label,"display_name":member.display_name(),"names":member.names,
            "origin":member.origin,"domain":domain,"notes":notes,
            "current_domain":domain.as_ref().is_some_and(|domain|domains.get(&member.local_id).and_then(Option::as_ref)==Some(domain)),
            "selection":{"domain":domain,"origin":member.origin},"name_editable":true,"at":member.at,
            "memory_revision":snapshot.revision,"memory_generation":snapshot.generation})
    }).collect::<Vec<_>>();
    for note in &snapshot.notes {
        let Audience::Member {
            domain: domain @ Domain::QqGroup { local_id, .. },
            origin,
            key,
        } = &note.audience
        else {
            continue;
        };
        if members.iter().any(|row| {
            row["key"] == *key
                && row["origin"] == json!(origin)
                && row["domain"] == json!(domain)
                && row["local_id"] == *local_id
        }) {
            continue;
        }
        let notes = snapshot
            .notes
            .iter()
            .filter(|held| held.audience == note.audience)
            .collect::<Vec<_>>();
        members.push(json!({"local_id":local_id,"group":names.get(local_id).cloned().unwrap_or_default(),
            "key":key,"label":"","display_name":format!("成员#{key}"),"names":{},"origin":origin,"domain":domain,"notes":notes,
            "current_domain":domains.get(local_id).and_then(Option::as_ref)==Some(domain),
            "selection":{"domain":domain,"origin":origin},"name_editable":false,"at":note.at,
            "memory_revision":snapshot.revision,"memory_generation":snapshot.generation}));
    }
    members
}

pub(crate) fn delete_member_checked(
    store: &Store,
    local_id: u32,
    key: &str,
    expected: Option<(u64, u64)>,
    selection: MemberSelection,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> std::io::Result<u64> {
    let (expected_revision, expected_generation) =
        expected.ok_or_else(|| invalid("成员删除需要原读取版本"))?;
    if local_id == 0 || key.len() != 16 || !key.bytes().all(|ch| ch.is_ascii_hexdigit()) {
        return Err(invalid("成员删除范围无效"));
    }
    if selection
        .domain
        .as_ref()
        .is_some_and(|domain| !matches!(domain,Domain::QqGroup{local_id:id,..} if *id==local_id))
    {
        return Err(invalid("成员删除范围无效"));
    }
    let names = [
        crate::notify::store::CONFIG_RECORD,
        crate::notify::groups::GROUPS_RECORD,
    ];
    let records = store.read_many(&names)?;
    let revisions = names.map(|name| (name, records.get(name).map(|doc| doc.revision)));
    let current_qq = qq_domain(store, local_id);
    let key = key.to_owned();
    crate::notify::bot_profile::mutate(store, move |tx| {
        if !current() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "成员修改权限已失效",
            ));
        }
        for (name, revision) in &revisions {
            if tx.revision(name)? != *revision {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "成员范围已变化，请重新读取",
                ));
            }
        }
        let document = tx.read(MEMORY_RECORD)?;
        let revision = document.as_ref().map_or(0, |document| document.revision);
        let mut record = document
            .map(|document| parse_record(document.value))
            .transpose()?
            .unwrap_or_default();
        if revision != expected_revision || record.generation != expected_generation {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "成员资料已更新，请重新读取",
            ));
        }
        let count = record.members.len() + record.notes.len();
        record.members.retain(|row| {
            row.local_id != local_id
                || row.key != key
                || row.origin != selection.origin
                || domain_for(row, current_qq.as_ref()) != selection.domain
        });
        record.notes.retain(|note| !matches!(&note.audience, Audience::Member {domain,origin,key:held_key}
            if held_key==&key && Some(domain)==selection.domain.as_ref() && Some(origin)==selection.origin.as_ref()));
        if count == record.members.len() + record.notes.len() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "成员资料已不存在",
            ));
        }
        record.revision = record
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("成员版本已用尽"))?;
        record.generation = record
            .generation
            .checked_add(1)
            .ok_or_else(|| invalid("成员版本已用尽"))?;
        record.updated_at = crate::storage::now();
        if !current() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "成员修改权限已失效",
            ));
        }
        tx.write(
            MEMORY_RECORD,
            serde_json::to_value(record).map_err(std::io::Error::other)?,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn selection_requires_both_explicit_nullable_scope_fields() {
        for value in [json!({}), json!({"origin":null}), json!({"domain":null})] {
            assert!(serde_json::from_value::<MemberSelection>(value).is_err());
        }
        assert!(
            serde_json::from_value::<MemberSelection>(json!({"domain":null,"origin":null})).is_ok()
        );
    }

    #[test]
    fn linked_origins_keep_historical_domains_visible_and_delete_only_the_selected_domain() {
        let fixture = crate::notify::test_support::TestStore::new("member-panel-domains");
        let store = &fixture.1;
        let mut config = crate::notify::config::NotifyConfig::default();
        config.qq.app_id = "123456789".into();
        crate::notify::store::save_config(store, &config, None).unwrap();
        crate::notify::groups::discovered(store, "opaque-group", 1, "local").unwrap();
        observe_member_from(
            store,
            1,
            Scope::Bilibili(42),
            "opaque-user",
            ObservedName::new("观众", names::NameSource::Bilibili, 10).unwrap(),
            Arc::new(|| true),
        )
        .unwrap();
        let member = load_members(store).unwrap().remove(0);
        let current = qq_domain(store, 1).unwrap();
        let historical = Domain::QqGroup {
            local_id: 1,
            binding: "b".repeat(64),
        };
        let origin = member.origin.clone().unwrap();
        let notes = [
            (&current, "current", "当前备注"),
            (&historical, "historical", "旧关联备注"),
        ]
        .map(|(domain, id, text)| curated::Note {
            id: id.into(),
            revision: 1,
            audience: Audience::Member {
                domain: domain.clone(),
                origin: origin.clone(),
                key: member.key.clone(),
            },
            text: text.into(),
            principal: "operator".into(),
            operation_id: format!("op_{id}"),
            at: 10,
            enabled: true,
            valid_from: None,
            expires_at: None,
        });
        let mut document = store.read(MEMORY_RECORD).unwrap().unwrap().value;
        document["notes"] = json!(notes);
        store.write(MEMORY_RECORD, document).unwrap();
        let snapshot = panel_snapshot(store).unwrap();
        let rows = member_rows(store, &snapshot, &Default::default());
        assert_eq!(rows.len(), 2);
        let old = rows
            .iter()
            .find(|row| row["domain"] == json!(historical))
            .unwrap();
        assert_eq!(old["name_editable"], false);
        assert_eq!(old["notes"][0]["text"], "旧关联备注");
        assert_eq!(old["current_domain"], false);
        delete_member_checked(
            store,
            1,
            &member.key,
            Some((snapshot.revision, snapshot.generation)),
            MemberSelection {
                domain: Some(historical),
                origin: Some(origin),
            },
            Arc::new(|| true),
        )
        .unwrap();
        let after = panel_snapshot(store).unwrap();
        assert_eq!(after.members.len(), 1);
        assert_eq!(after.notes.len(), 1);
        assert_eq!(after.notes[0].text, "当前备注");
    }
}
