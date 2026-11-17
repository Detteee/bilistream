use super::memory::Scope;
use crate::danmaku_bot::policy::{self, MemoryLink};
use crate::notify::scope::Domain;
use crate::notify::{bot_profile, config::NotifyConfig, credentials, groups, store};
use crate::storage::{Document, Store, Transaction};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, io};

const RECORDS: [&str; 8] = [
    policy::RECORD,
    store::CONFIG_RECORD,
    groups::GROUPS_RECORD,
    bot_profile::RECORD,
    bot_profile::PENDING_META_RECORD,
    credentials::CREDENTIALS_RECORD,
    store::OPENID_RECORD,
    "config.json",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MemoryBinding {
    pub domain: Domain,
    pub source_scope: Scope,
    pub source_binding: (u64, u64, u64, u64),
    pub link_generation: u64,
}

impl MemoryBinding {
    pub(crate) fn is_current(&self, store: &Store, source_binding: (u64, u64, u64, u64)) -> bool {
        snapshot(store, self.source_scope, source_binding).is_ok_and(|current| current == *self)
    }

    #[cfg(test)]
    pub(crate) fn check_tx(
        &self,
        transaction: &Transaction<'_>,
        source_binding: (u64, u64, u64, u64),
    ) -> io::Result<()> {
        let records = transaction_records(transaction)?;
        if resolve(&records, self.source_scope, source_binding, false)? != *self {
            return Err(unavailable("memory_binding_changed"));
        }
        Ok(())
    }
}

fn unavailable(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, reason)
}

fn transaction_records(transaction: &Transaction<'_>) -> io::Result<HashMap<String, Document>> {
    let mut records = HashMap::new();
    for name in RECORDS {
        if let Some(document) = transaction.read(name)? {
            records.insert(name.to_owned(), document);
        }
    }
    Ok(records)
}

pub(crate) fn group_binding(config: &NotifyConfig, group: &groups::GroupEntry) -> Option<String> {
    let app_id = config.qq.app_id.trim();
    if app_id.is_empty() || group.local_id == 0 || group.openid.is_empty() {
        return None;
    }
    let mut digest = Sha256::new();
    digest.update(b"bilistream-community-qq-v1");
    digest.update((app_id.len() as u64).to_be_bytes());
    digest.update(app_id.as_bytes());
    digest.update(group.local_id.to_be_bytes());
    digest.update((group.openid.len() as u64).to_be_bytes());
    digest.update(group.openid.as_bytes());
    Some(format!("{:x}", digest.finalize()))
}

fn target_reason(config: &NotifyConfig, group: &groups::GroupEntry) -> Option<&'static str> {
    if group_binding(config, group).is_none() {
        Some("group_binding_unavailable")
    } else if !group.present {
        Some("group_left")
    } else if !group.enabled || !group.active || !group.assistant {
        Some("group_memory_disabled")
    } else if !config.enabled || !config.llm.enabled {
        Some("assistant_disabled")
    } else {
        None
    }
}

fn profile_ready(records: &HashMap<String, Document>, publishing: bool) -> io::Result<()> {
    let meta = bot_profile::parse_meta(records.get(bot_profile::RECORD).cloned())?
        .ok_or_else(|| unavailable("profile_missing"))?;
    let credentials =
        credentials::parse_meta(records.get(credentials::CREDENTIALS_RECORD).cloned())?;
    let openid = store::parse_openid(records.get(store::OPENID_RECORD).cloned())?;
    if !bot_profile::supported_schema(meta.schema)
        || (meta.text_pending && !publishing)
        || bot_profile::pending_stamp(records.get(bot_profile::PENDING_META_RECORD).cloned())?
            .is_some()
    {
        return Err(unavailable("profile_pending"));
    }
    if meta.credentials_generation != credentials.generation
        || meta.binding.revision != openid.revision
        || meta.binding.writer != openid.writer
    {
        return Err(unavailable("credentials_pending"));
    }
    Ok(())
}

fn target(records: &HashMap<String, Document>, local_id: u32) -> io::Result<Domain> {
    let config = store::parse_config(records.get(store::CONFIG_RECORD).cloned())?.0;
    let roster = groups::parse_roster(records.get(groups::GROUPS_RECORD).cloned())?;
    let group = roster
        .groups
        .iter()
        .find(|group| group.local_id == local_id)
        .ok_or_else(|| unavailable("group_missing"))?;
    if let Some(reason) = target_reason(&config, group) {
        return Err(unavailable(reason));
    }
    let binding =
        group_binding(&config, group).ok_or_else(|| unavailable("group_binding_unavailable"))?;
    Ok(Domain::QqGroup { local_id, binding })
}

fn resolve(
    records: &HashMap<String, Document>,
    source_scope: Scope,
    source_binding: (u64, u64, u64, u64),
    publishing: bool,
) -> io::Result<MemoryBinding> {
    let (domain, link_generation) = match source_scope {
        Scope::Group(local_id) => {
            profile_ready(records, publishing)?;
            (target(records, local_id)?, 0)
        }
        Scope::Bilibili(room_id) => {
            let configured_room = records
                .get("config.json")
                .and_then(|document| document.value.pointer("/bililive/room"))
                .and_then(Value::as_u64);
            if room_id == 0 || configured_room != Some(room_id) {
                return Err(unavailable("room_binding_changed"));
            }
            let (record, _) = policy::parse(records.get(policy::RECORD).cloned())?;
            let domain = match record.policy.memory_link {
                None => Domain::BiliRoom { room_id },
                Some(link) => {
                    if link.room_id != room_id {
                        return Err(unavailable("memory_link_room_changed"));
                    }
                    profile_ready(records, publishing)?;
                    let domain = target(records, link.group_local_id)?;
                    if domain
                        != (Domain::QqGroup {
                            local_id: link.group_local_id,
                            binding: link.group_binding,
                        })
                    {
                        return Err(unavailable("group_binding_changed"));
                    }
                    domain
                }
            };
            (domain, record.memory_link_generation)
        }
        Scope::Direct => return Err(unavailable("private_memory_scope")),
    };
    Ok(MemoryBinding {
        domain,
        source_scope,
        source_binding,
        link_generation,
    })
}

pub(crate) fn snapshot(
    store: &Store,
    source_scope: Scope,
    source_binding: (u64, u64, u64, u64),
) -> io::Result<MemoryBinding> {
    resolve(
        &store.read_many(&RECORDS)?,
        source_scope,
        source_binding,
        false,
    )
}

pub(crate) fn snapshot_for_publication(
    store: &Store,
    source_scope: Scope,
    source_binding: (u64, u64, u64, u64),
) -> io::Result<MemoryBinding> {
    resolve(
        &store.read_many(&RECORDS)?,
        source_scope,
        source_binding,
        true,
    )
}

pub(crate) fn origin_for_scope(
    store: &Store,
    scope: Scope,
) -> io::Result<crate::notify::scope::Origin> {
    use crate::notify::{assistant_operations::hash_json, scope::Origin};
    let records = store.read_many(&[
        store::CONFIG_RECORD,
        groups::GROUPS_RECORD,
        store::OPENID_RECORD,
    ])?;
    let config = store::parse_config(records.get(store::CONFIG_RECORD).cloned())?.0;
    match scope {
        Scope::Group(local_id) => {
            let roster = groups::parse_roster(records.get(groups::GROUPS_RECORD).cloned())?;
            let group = roster
                .groups
                .iter()
                .find(|group| group.local_id == local_id)
                .ok_or_else(|| unavailable("group_missing"))?;
            Ok(Origin::QqGroup {
                local_id,
                binding: group_binding(&config, group)
                    .ok_or_else(|| unavailable("group_binding_unavailable"))?,
            })
        }
        Scope::Bilibili(room_id) if room_id > 0 => Ok(Origin::BiliRoom {
            room_id,
            binding: hash_json(&("bilistream-bili-origin-v1", room_id)),
        }),
        Scope::Direct => {
            let record = store::parse_openid(records.get(store::OPENID_RECORD).cloned())?;
            let openid = record
                .openid
                .as_ref()
                .ok_or_else(|| unavailable("private_binding_missing"))?;
            Ok(Origin::Direct {
                binding: hash_json(&(
                    "bilistream-direct-origin-v1",
                    config.qq.app_id.trim(),
                    record.revision,
                    &record.writer,
                    openid.expose(),
                )),
            })
        }
        _ => Err(unavailable("room_binding_changed")),
    }
}

pub(crate) fn validate_link_tx(
    transaction: &Transaction<'_>,
    link: &MemoryLink,
    config: &crate::config::Config,
) -> io::Result<()> {
    if u64::try_from(config.bililive.room).ok() != Some(link.room_id) {
        return Err(unavailable("memory_link_room_changed"));
    }
    let domain = target(&transaction_records(transaction)?, link.group_local_id)?;
    if domain
        != (Domain::QqGroup {
            local_id: link.group_local_id,
            binding: link.group_binding.clone(),
        })
    {
        return Err(unavailable("group_binding_changed"));
    }
    Ok(())
}

pub(crate) fn status(store: &Store, room_id: u64) -> io::Result<Value> {
    let records = store.read_many(&RECORDS)?;
    let config = store::parse_config(records.get(store::CONFIG_RECORD).cloned())?.0;
    let roster = groups::parse_roster(records.get(groups::GROUPS_RECORD).cloned())?;
    let (record, _) = policy::parse(records.get(policy::RECORD).cloned())?;
    let profile = profile_ready(&records, false);
    let candidates: Vec<Value> = roster
        .groups
        .iter()
        .map(|group| {
            let reason = target_reason(&config, group);
            json!({
                "group_local_id": group.local_id,
                "name": group.display(),
                "group_binding": group_binding(&config, group),
                "available": reason.is_none(),
                "reason": reason,
                "memory_ready": reason.is_none() && profile.is_ok(),
            })
        })
        .collect();
    let resolved = resolve(&records, Scope::Bilibili(room_id), (0, 0, 0, 0), false);
    let (domain, reason) = match resolved {
        Ok(binding) => (Some(binding.domain), None),
        Err(error) => (None, Some(error.to_string())),
    };
    Ok(json!({
        "generation": record.memory_link_generation,
        "selected": record.policy.memory_link,
        "domain": domain,
        "ready": reason.is_none(),
        "reason": reason,
        "candidates": candidates,
        "independent_room_preserved": record.policy.memory_link.is_some(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::danmaku_bot::account::WriterGuard;
    use crate::notify::{config::AssistantMode, test_support::TestStore};

    fn setup(label: &str) -> (TestStore, crate::config::Config) {
        let temporary = TestStore::new(label);
        let mut config = crate::test_support::config("memory-binding-test", 1);
        config.cluster.enabled = false;
        config.bililive.room = 77;
        temporary
            .1
            .write("config.json", serde_json::to_value(&config).unwrap())
            .unwrap();
        let mut notify = NotifyConfig {
            enabled: true,
            ..Default::default()
        };
        notify.llm.enabled = true;
        notify.qq.app_id = "123456789".into();
        store::save_config(&temporary.1, &notify, None).unwrap();
        for identity in ["group-alpha", "group-beta"] {
            groups::discovered(&temporary.1, identity, 1, "memory-binding-test").unwrap();
        }
        let roster = groups::load(&temporary.1).unwrap();
        groups::save_changes(
            &temporary.1,
            roster.revision,
            groups::RosterEdit {
                enabled: &[(1, true), (2, true)],
                assistant: &[(1, true), (2, true)],
                rename: None,
            },
            "memory-binding-test",
            2,
        )
        .unwrap();
        (temporary, config)
    }

    fn select(store: &Store, config: &crate::config::Config, local_id: Option<u32>) -> u64 {
        let (mut policy, revision) = policy::load(store).unwrap();
        policy.memory_link = local_id.map(|local_id| {
            let settings = store::load_settings(store).unwrap();
            let group = settings
                .groups
                .groups
                .iter()
                .find(|group| group.local_id == local_id)
                .unwrap();
            MemoryLink {
                room_id: 77,
                group_local_id: local_id,
                group_binding: group_binding(&settings.config.0, group).unwrap(),
            }
        });
        policy::save(
            store,
            revision,
            policy,
            WriterGuard::capture(store, config).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn link_switch_clear_and_unrelated_save_preserve_separate_domain_generations() {
        let (temporary, config) = setup("binding-generations");
        let store = &temporary.1;
        let source = (23, 4, 5, 6);
        let independent = snapshot(store, Scope::Bilibili(77), source).unwrap();
        assert_eq!(independent.domain, Domain::BiliRoom { room_id: 77 });
        assert_eq!(independent.link_generation, 0);
        select(store, &config, Some(1));
        let linked = snapshot(store, Scope::Bilibili(77), source).unwrap();
        assert_eq!(
            linked.domain,
            snapshot(store, Scope::Group(1), (0, 0, 0, 0))
                .unwrap()
                .domain
        );
        assert_eq!(linked.source_scope, Scope::Bilibili(77));
        assert_eq!(linked.link_generation, 1);
        assert!(!independent.is_current(store, source));
        let (mut policy, revision) = policy::load(store).unwrap();
        policy.mode = Some(AssistantMode::Learn);
        policy.live_view = true;
        policy::save(
            store,
            revision,
            policy,
            WriterGuard::capture(store, &config).unwrap(),
        )
        .unwrap();
        assert!(linked.is_current(store, source));
        assert!(!linked.is_current(store, (23, 4, 6, 6)));
        select(store, &config, Some(2));
        let switched = snapshot(store, Scope::Bilibili(77), source).unwrap();
        assert_eq!(switched.link_generation, 2);
        assert!(!linked.is_current(store, source));
        let stale = linked.clone();
        assert!(store
            .transaction(move |transaction| stale.check_tx(transaction, source))
            .is_err());
        select(store, &config, None);
        let cleared = snapshot(store, Scope::Bilibili(77), source).unwrap();
        assert_eq!(cleared.domain, independent.domain);
        assert_eq!(cleared.link_generation, 3);
        assert!(!switched.is_current(store, source));
        assert!(!independent.is_current(store, source));
    }

    #[test]
    fn names_do_not_rebind_but_local_id_and_bot_identity_replacements_do() {
        let (temporary, config) = setup("binding-identities");
        let store = &temporary.1;
        select(store, &config, Some(1));
        let original = snapshot(store, Scope::Bilibili(77), (23, 1, 1, 0)).unwrap();
        let roster = groups::load(store).unwrap();
        groups::save_changes(
            store,
            roster.revision,
            groups::RosterEdit {
                rename: Some((1, Some("A new display name".into()))),
                ..Default::default()
            },
            "memory-binding-test",
            3,
        )
        .unwrap();
        groups::discovered(store, "group-alpha", 10, "memory-binding-test").unwrap();
        assert!(original.is_current(store, original.source_binding));
        let view = status(store, 77).unwrap();
        assert_eq!(view["candidates"][0]["name"], "A new display name");
        let text = view.to_string();
        assert!(!text.contains("group-alpha"));
        assert!(!text.contains("123456789"));
        let mut roster = groups::load(store).unwrap();
        roster.groups[0].openid = "different-group".into();
        store
            .write(
                groups::GROUPS_RECORD,
                serde_json::to_value(&roster).unwrap(),
            )
            .unwrap();
        assert!(!original.is_current(store, original.source_binding));
        assert_eq!(
            status(store, 77).unwrap()["reason"],
            "group_binding_changed"
        );
        roster.groups[0].openid = "group-alpha".into();
        store
            .write(groups::GROUPS_RECORD, serde_json::to_value(roster).unwrap())
            .unwrap();
        let (mut notify, revision) = store::load_config(store).unwrap();
        notify.qq.app_id = "987654321".into();
        store::save_config(store, &notify, revision).unwrap();
        assert!(!original.is_current(store, original.source_binding));
        assert_eq!(
            status(store, 77).unwrap()["reason"],
            "group_binding_changed"
        );
    }

    #[test]
    fn dangling_links_and_partial_profiles_never_fall_back_to_room_memory() {
        let (temporary, config) = setup("binding-unavailable");
        let store = &temporary.1;
        select(store, &config, Some(1));
        let captured = snapshot(store, Scope::Bilibili(77), (23, 1, 1, 0)).unwrap();
        groups::left(store, "group-alpha", 3, "memory-binding-test").unwrap();
        assert_eq!(status(store, 77).unwrap()["reason"], "group_left");
        assert!(!captured.is_current(store, captured.source_binding));
        groups::discovered(store, "group-alpha", 4, "memory-binding-test").unwrap();
        let profile = store.read(bot_profile::RECORD).unwrap().unwrap();
        let mut pending = profile.value.clone();
        pending["text_pending"] = json!(true);
        store.write(bot_profile::RECORD, pending).unwrap();
        assert_eq!(status(store, 77).unwrap()["reason"], "profile_pending");
        store.write(bot_profile::RECORD, profile.value).unwrap();
        let mut changed = config.clone();
        changed.bililive.room = 88;
        store
            .write("config.json", serde_json::to_value(changed).unwrap())
            .unwrap();
        assert!(snapshot(store, Scope::Bilibili(77), captured.source_binding).is_err());
        let view = status(store, 88).unwrap();
        assert_eq!(view["reason"], "memory_link_room_changed");
        assert!(view["domain"].is_null());
    }

    #[test]
    fn save_rechecks_selected_roster_binding_inside_policy_transaction() {
        let (temporary, config) = setup("binding-cas");
        let store = &temporary.1;
        select(store, &config, Some(1));
        let (mut desired, revision) = policy::load(store).unwrap();
        let notify = store::load_config(store).unwrap().0;
        let mut roster = groups::load(store).unwrap();
        desired.memory_link = Some(MemoryLink {
            room_id: 77,
            group_local_id: 2,
            group_binding: group_binding(&notify, &roster.groups[1]).unwrap(),
        });
        let guard = WriterGuard::capture(store, &config).unwrap();
        roster.groups[1].openid = "replacement".into();
        store
            .write(groups::GROUPS_RECORD, serde_json::to_value(roster).unwrap())
            .unwrap();
        let error = policy::save(store, revision, desired, guard).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        let (record, current_revision) =
            policy::parse(store.read(policy::RECORD).unwrap()).unwrap();
        assert_eq!(current_revision, revision);
        assert_eq!(record.memory_link_generation, 1);
        assert_eq!(record.policy.memory_link.unwrap().group_local_id, 1);
    }
}
