use super::{behavior, memory::names, memory_binding};
use crate::notify::{assistant_operations, groups, scope::Origin, store};
use crate::storage::{Document, Store, Transaction};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, io};

pub(crate) const RECORD: &str = "notify-administrator-candidates-v1";
const TTL_SECS: u64 = 600;
const MAX_CANDIDATES: usize = 64;
const MAX_PER_SCOPE: usize = 16;
const MAX_BYTES: usize = 64 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Candidate {
    id: String,
    origin: Origin,
    principal: String,
    label: String,
    observed_at: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u8,
    candidates: Vec<Candidate>,
}

impl Default for Record {
    fn default() -> Self {
        Self {
            version: 1,
            candidates: Vec::new(),
        }
    }
}

#[derive(Serialize)]
pub(crate) struct View {
    id: String,
    label: String,
    scope_binding: String,
    observed_at: u64,
    expires_at: u64,
}

pub(crate) struct Selection {
    pub principal: String,
    candidate: Candidate,
    revision: u64,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "最近发言成员记录无效")
}

fn changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::WouldBlock,
        "最近发言成员或授权范围已变化，请重新读取后选择",
    )
}

fn identifier() -> io::Result<String> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| invalid())?;
    Ok(format!(
        "ac_{}",
        bytes
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    ))
}

fn fresh(candidate: &Candidate, now: u64) -> bool {
    candidate.observed_at <= now && now.saturating_sub(candidate.observed_at) < TTL_SECS
}

fn parse(document: Option<Document>) -> io::Result<Record> {
    let Some(document) = document else {
        return Ok(Record::default());
    };
    if serde_json::to_vec(&document.value)
        .map_err(|_| invalid())?
        .len()
        > MAX_BYTES
    {
        return Err(invalid());
    }
    let record: Record = serde_json::from_value(document.value).map_err(|_| invalid())?;
    let mut identifiers = HashSet::new();
    if record.version != 1
        || record.candidates.len() > MAX_CANDIDATES
        || record.candidates.iter().any(|candidate| {
            !matches!(&candidate.origin, Origin::QqGroup { local_id, binding }
                if *local_id > 0 && crate::notify::bot_profile::valid_receipt(binding))
                || !crate::notify::bot_profile::valid_receipt(&candidate.principal)
                || !candidate
                    .id
                    .strip_prefix("ac_")
                    .is_some_and(crate::notify::bot_profile::valid_receipt)
                || !identifiers.insert(&candidate.id)
                || candidate.label.is_empty()
                || names::clean(&candidate.label) != candidate.label
                || candidate.observed_at == 0
                || record
                    .candidates
                    .iter()
                    .filter(|other| other.origin == candidate.origin)
                    .count()
                    > MAX_PER_SCOPE
        })
    {
        return Err(invalid());
    }
    Ok(record)
}

fn current_origin(
    config: &crate::notify::config::NotifyConfig,
    roster: &groups::Roster,
    local_id: u32,
) -> Option<Origin> {
    let group = roster
        .groups
        .iter()
        .find(|group| group.local_id == local_id && group.present)?;
    Some(Origin::QqGroup {
        local_id,
        binding: memory_binding::group_binding(config, group)?,
    })
}

pub(crate) fn observe(
    store: &Store,
    origin: Origin,
    actor: &str,
    name: Option<&super::memory::ObservedName>,
    at: u64,
    current: behavior::Current,
) -> io::Result<bool> {
    let Origin::QqGroup { local_id, .. } = &origin else {
        return Ok(false);
    };
    let now = crate::storage::now();
    if !current()
        || crate::notify::config::validate_openid(actor).is_err()
        || at == 0
        || at > now
        || now.saturating_sub(at) >= TTL_SECS
    {
        return Ok(false);
    }
    let records = store.read_many(&[store::CONFIG_RECORD, groups::GROUPS_RECORD, RECORD])?;
    let config = store::parse_config(records.get(store::CONFIG_RECORD).cloned())?.0;
    let roster = groups::parse_roster(records.get(groups::GROUPS_RECORD).cloned())?;
    if !config.enabled || current_origin(&config, &roster, *local_id).as_ref() != Some(&origin) {
        return Ok(false);
    }
    let principal = behavior::principal(&origin, actor);
    let mut record = parse(records.get(RECORD).cloned())?;
    if record.candidates.iter().any(|candidate| {
        candidate.origin == origin
            && candidate.principal == principal
            && candidate.observed_at >= at
    }) {
        return Ok(false);
    }
    let existing = record
        .candidates
        .iter()
        .find(|candidate| {
            candidate.origin == origin && candidate.principal == principal && fresh(candidate, now)
        })
        .map(|candidate| candidate.id.clone());
    let id = match existing {
        Some(id) => id,
        None => identifier()?,
    };
    record.candidates.retain(|candidate| {
        (candidate.origin != origin || candidate.principal != principal) && fresh(candidate, now)
    });
    record
        .candidates
        .sort_by_key(|candidate| candidate.observed_at);
    if record
        .candidates
        .iter()
        .filter(|candidate| candidate.origin == origin)
        .count()
        >= MAX_PER_SCOPE
    {
        if let Some(index) = record
            .candidates
            .iter()
            .position(|candidate| candidate.origin == origin)
        {
            record.candidates.remove(index);
        }
    }
    if record.candidates.len() >= MAX_CANDIDATES {
        record.candidates.remove(0);
    }
    let label = name
        .filter(|name| name.source != names::NameSource::Manual)
        .map(|name| names::clean(&name.value))
        .filter(|name| !name.is_empty() && !name.contains(actor))
        .unwrap_or_else(|| "最近发言成员".into());
    record.candidates.push(Candidate {
        id,
        origin,
        principal,
        label,
        observed_at: at,
    });
    let expected = [store::CONFIG_RECORD, groups::GROUPS_RECORD, RECORD]
        .map(|name| (name, records.get(name).map(|document| document.revision)));
    let value = serde_json::to_value(record).map_err(io::Error::other)?;
    store.transaction(move |transaction| {
        if !current() {
            return Ok(false);
        }
        for (name, revision) in expected {
            if transaction.revision(name)? != revision {
                return Err(changed());
            }
        }
        transaction.write(RECORD, value)?;
        if !current() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "成员观察权限已失效",
            ));
        }
        Ok(true)
    })
}

pub(crate) fn view(store: &Store, scope_bindings: &[String]) -> io::Result<Vec<View>> {
    let now = crate::storage::now();
    let mut candidates = parse(store.read(RECORD)?)?
        .candidates
        .into_iter()
        .filter(|candidate| fresh(candidate, now))
        .filter_map(|candidate| {
            let scope_binding = assistant_operations::hash_json(&candidate.origin);
            scope_bindings.contains(&scope_binding).then_some(View {
                id: candidate.id,
                label: candidate.label,
                scope_binding,
                observed_at: candidate.observed_at,
                expires_at: candidate.observed_at.saturating_add(TTL_SECS),
            })
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.observed_at));
    Ok(candidates)
}

pub(crate) fn resolve(store: &Store, origin: &Origin, id: &str) -> io::Result<Selection> {
    if !id
        .strip_prefix("ac_")
        .is_some_and(crate::notify::bot_profile::valid_receipt)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "请选择列表中的最近发言成员",
        ));
    }
    let document = store.read(RECORD)?.ok_or_else(changed)?;
    let revision = document.revision;
    let candidate = parse(Some(document))?
        .candidates
        .into_iter()
        .find(|candidate| {
            candidate.id == id
                && &candidate.origin == origin
                && fresh(candidate, crate::storage::now())
        })
        .ok_or_else(changed)?;
    Ok(Selection {
        principal: candidate.principal.clone(),
        candidate,
        revision,
    })
}

impl Selection {
    pub(crate) fn check(&self, transaction: &Transaction<'_>) -> io::Result<()> {
        let document = transaction.read(RECORD)?.ok_or_else(changed)?;
        if document.revision != self.revision {
            return Err(changed());
        }
        let config = store::parse_config(transaction.read(store::CONFIG_RECORD)?)?.0;
        let roster = groups::parse_roster(transaction.read(groups::GROUPS_RECORD)?)?;
        let Origin::QqGroup { local_id, .. } = &self.candidate.origin else {
            return Err(changed());
        };
        if current_origin(&config, &roster, *local_id).as_ref() != Some(&self.candidate.origin)
            || !parse(Some(document))?.candidates.iter().any(|candidate| {
                candidate.id == self.candidate.id
                    && candidate.origin == self.candidate.origin
                    && candidate.principal == self.principal
                    && fresh(candidate, crate::storage::now())
            })
        {
            return Err(changed());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn fixture() -> crate::notify::test_support::TestStore {
        let fixture = crate::notify::test_support::TestStore::new("administrator-candidates");
        let mut config = crate::notify::config::NotifyConfig {
            enabled: true,
            ..Default::default()
        };
        config.qq.app_id = "123456789".into();
        store::save_config(&fixture.1, &config, None).unwrap();
        for group in ["FirstGroupIdentity", "SecondGroupIdentity"] {
            groups::discovered(&fixture.1, group, 1, "local").unwrap();
        }
        fixture
    }

    fn origin(store: &Store, local_id: u32) -> Origin {
        let config = store::load_config(store).unwrap().0;
        current_origin(&config, &groups::load(store).unwrap(), local_id).unwrap()
    }

    fn observe_at(store: &Store, origin: &Origin, actor: &str, at: u64) -> bool {
        observe(store, origin.clone(), actor, None, at, Arc::new(|| true)).unwrap()
    }

    #[test]
    fn candidate_capture_is_bounded_local_encrypted_and_independent_of_member_learning() {
        let fixture = fixture();
        let store = &fixture.1;
        let now = crate::storage::now();
        let origin = origin(store, 1);
        let before = store::load_config(store).unwrap();
        let profile = crate::notify::bot_profile::load(store).unwrap();
        let profile_revision = store.revision(crate::notify::bot_profile::RECORD).unwrap();
        assert!(observe_at(store, &origin, "FirstMemberIdentity", now - 31));
        assert!(observe_at(store, &origin, "FirstMemberIdentity", now - 20));
        assert!(!observe_at(store, &origin, "FirstMemberIdentity", now - 20));
        let binding = assistant_operations::hash_json(&origin);
        let rows = view(store, std::slice::from_ref(&binding)).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label, "最近发言成员");
        assert_eq!(rows[0].observed_at, now - 20);
        assert_eq!(rows[0].expires_at, now - 20 + TTL_SECS);
        assert_eq!(store::load_config(store).unwrap(), before);
        assert_eq!(
            store.revision(crate::notify::bot_profile::RECORD).unwrap(),
            profile_revision
        );
        assert_eq!(
            crate::notify::bot_profile::load(store)
                .unwrap()
                .map(|meta| meta.stamp),
            profile.map(|meta| meta.stamp)
        );
        assert!(store
            .read(super::super::memory::MEMORY_RECORD)
            .unwrap()
            .is_none());
        let projected = serde_json::to_string(&rows).unwrap();
        let persisted = serde_json::to_string(&store.read(RECORD).unwrap().unwrap().value).unwrap();
        for hidden in ["FirstMemberIdentity", "FirstGroupIdentity"] {
            assert!(!projected.contains(hidden));
            assert!(!persisted.contains(hidden));
        }
        assert!(!projected.contains("principal"));
        assert!(!crate::storage::NAMES.contains(&RECORD));
        let connection =
            rusqlite::Connection::open(store.data_dir().join("bilistream.db")).unwrap();
        assert_eq!(
            connection
                .query_row(
                    "SELECT encrypted FROM documents WHERE name=?1",
                    [RECORD],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        let mut grants = 0;
        for group in 1..=2 {
            let origin = origin_for(store, group);
            for index in 0..MAX_PER_SCOPE + 2 {
                assert!(observe_at(
                    store,
                    &origin,
                    &format!("Member{group}Number{index}"),
                    now - 10 + group as u64
                ));
            }
            grants += MAX_PER_SCOPE;
        }
        assert_eq!(
            parse(store.read(RECORD).unwrap()).unwrap().candidates.len(),
            grants
        );
        assert!(view(store, &[binding])
            .unwrap()
            .iter()
            .all(|row| row.label == "最近发言成员"));
    }

    fn origin_for(store: &Store, local_id: u32) -> Origin {
        origin(store, local_id)
    }

    #[test]
    fn candidate_selection_rechecks_scope_expiry_record_and_permission_without_granting() {
        let fixture = fixture();
        let store = &fixture.1;
        let now = crate::storage::now();
        let selected_origin = origin(store, 1);
        assert!(observe_at(
            store,
            &selected_origin,
            "ActualMemberIdentity",
            now
        ));
        let row = view(store, &[assistant_operations::hash_json(&selected_origin)])
            .unwrap()
            .remove(0);
        assert!(resolve(store, &origin(store, 2), &row.id).is_err());
        assert!(resolve(store, &selected_origin, &format!("ac_{}", "a".repeat(64))).is_err());
        assert!(!observe(
            store,
            selected_origin.clone(),
            "RefusedMember",
            None,
            now,
            Arc::new(|| false)
        )
        .unwrap());
        let selected = resolve(store, &selected_origin, &row.id).unwrap();
        assert_eq!(
            selected.principal,
            behavior::principal(&selected_origin, "ActualMemberIdentity")
        );
        store
            .transaction(move |transaction| selected.check(transaction))
            .unwrap();
        let selected = resolve(store, &selected_origin, &row.id).unwrap();
        let mut record = parse(store.read(RECORD).unwrap()).unwrap();
        record.candidates[0].observed_at = now.saturating_sub(TTL_SECS);
        store
            .write(RECORD, serde_json::to_value(record).unwrap())
            .unwrap();
        assert!(
            view(store, &[assistant_operations::hash_json(&selected_origin)])
                .unwrap()
                .is_empty()
        );
        assert!(resolve(store, &selected_origin, &row.id).is_err());
        assert!(store
            .transaction(move |transaction| selected.check(transaction))
            .is_err());
        assert!(store::load_config(store)
            .unwrap()
            .0
            .llm
            .administrators
            .is_empty());
        assert!(observe_at(
            store,
            &selected_origin,
            "ActualMemberIdentity",
            now
        ));
        let replacement = view(store, &[assistant_operations::hash_json(&selected_origin)])
            .unwrap()
            .remove(0);
        assert_ne!(replacement.id, row.id);
        let selected = resolve(store, &selected_origin, &replacement.id).unwrap();
        let mut roster = groups::load(store).unwrap();
        roster.groups[0].present = false;
        store
            .write(groups::GROUPS_RECORD, serde_json::to_value(roster).unwrap())
            .unwrap();
        assert!(store
            .transaction(move |transaction| selected.check(transaction))
            .is_err());
        assert!(!observe_at(
            store,
            &selected_origin,
            "ActualMemberIdentity",
            now
        ));
    }

    #[test]
    fn same_name_candidates_remain_distinct_and_limits_evict_oldest() {
        let fixture = fixture();
        let store = &fixture.1;
        let now = crate::storage::now();
        let origin = origin(store, 1);
        for (actor, value) in [
            ("FirstMemberIdentity", "同名成员"),
            ("SecondMemberIdentity", "同名成员"),
        ] {
            let name =
                super::super::memory::ObservedName::new(value, names::NameSource::QqNickname, now)
                    .unwrap();
            assert!(observe(
                store,
                origin.clone(),
                actor,
                Some(&name),
                now,
                Arc::new(|| true)
            )
            .unwrap());
        }
        let rows = view(store, &[assistant_operations::hash_json(&origin)]).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].label, rows[1].label);
        assert_ne!(rows[0].id, rows[1].id);
        let name = super::super::memory::ObservedName {
            value: "Third\u{200b}MemberIdentity".into(),
            source: names::NameSource::QqNickname,
            at: now,
        };
        assert!(observe(
            store,
            origin.clone(),
            "ThirdMemberIdentity",
            Some(&name),
            now,
            Arc::new(|| true)
        )
        .unwrap());
        assert!(view(store, &[assistant_operations::hash_json(&origin)])
            .unwrap()
            .iter()
            .all(|row| !row.label.contains("MemberIdentity")));
        store
            .write(RECORD, serde_json::to_value(Record::default()).unwrap())
            .unwrap();
        for group in 3..=5 {
            groups::discovered(store, &format!("Group{group}"), now, "local").unwrap();
        }
        for group in 1..=5 {
            let origin = origin_for(store, group);
            for index in 0..MAX_PER_SCOPE {
                assert!(observe_at(
                    store,
                    &origin,
                    &format!("Member{group}Number{index}"),
                    now - 20 + group as u64
                ));
            }
        }
        let record = parse(store.read(RECORD).unwrap()).unwrap();
        assert_eq!(record.candidates.len(), MAX_CANDIDATES);
        assert!(!record
            .candidates
            .iter()
            .any(|candidate| candidate.origin == origin));
    }
}
