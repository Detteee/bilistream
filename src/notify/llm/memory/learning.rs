use super::*;
use crate::notify::llm::learning::{self as audit, Audience, Domain, Entry, Kind, Origin};
use std::io;

type Current = Arc<dyn Fn() -> bool + Send + Sync>;

pub(crate) fn generation(store: &Store, domain: &Domain) -> io::Result<u64> {
    if !cleanup::ready(store, domain) {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "记忆关联清理待完成",
        ));
    }
    sealed_generation(store, domain)
}

/// Caller validates SQL clear heads on its existing connection.
pub(crate) fn sealed_generation(store: &Store, domain: &Domain) -> io::Result<u64> {
    match domain {
        Domain::QqGroup { .. } => Ok(store
            .read(MEMORY_RECORD)?
            .map(|doc| parse_record(doc.value))
            .transpose()?
            .map_or(0, |record| record.generation)),
        Domain::BiliRoom { .. } => {
            Ok(bilibili::load(store)?.map_or(0, |record| record.facts_generation))
        }
    }
}

pub(crate) fn entries(store: &Store, domain: &Domain) -> io::Result<Vec<Entry>> {
    audit::domain_entries(store, domain).map_err(io::Error::other)
}

pub(crate) fn ready(store: &Store, domain: &Domain) -> bool {
    cleanup::ready(store, domain)
}

#[cfg(test)]
pub(crate) fn entry(store: &Store, domain: &Domain, id: &str) -> io::Result<Option<Entry>> {
    Ok(entries(store, domain)?
        .into_iter()
        .find(|entry| entry.id == id))
}

fn source_scope(origin: &Origin) -> io::Result<Scope> {
    match origin {
        Origin::QqGroup { local_id, .. } if *local_id > 0 => Ok(Scope::Group(*local_id)),
        Origin::BiliRoom { room_id, .. } if *room_id > 0 => Ok(Scope::Bilibili(*room_id)),
        _ => Err(invalid("社区成员来源无效")),
    }
}

pub(crate) fn identity_key(
    store: &Store,
    domain: &Domain,
    origin: &Origin,
    identity: &str,
    writer: &str,
    current: Current,
) -> io::Result<String> {
    let scope = source_scope(origin)?;
    if identity.is_empty() || !current() {
        return Err(invalid("成员身份不可用"));
    }
    let salt = match domain {
        Domain::QqGroup { .. } => store
            .read(MEMORY_RECORD)?
            .map(|doc| parse_record(doc.value))
            .transpose()?
            .map(|record| record.salt),
        Domain::BiliRoom { .. } => bilibili::load(store)?.map(|record| record.salt),
    };
    if let Some(key) = salt.and_then(|salt| member_key(&salt, scope, identity)) {
        return Ok(key);
    }
    let identity = identity.to_owned();
    match domain {
        Domain::QqGroup { .. } => crate::notify::bot_profile::mutate(store, move |tx| {
            if !current() {
                return Err(invalid("成员身份权限已失效"));
            }
            let mut record = tx
                .read(MEMORY_RECORD)?
                .map(|doc| parse_record(doc.value))
                .transpose()?
                .unwrap_or_default();
            if record.salt.is_empty() {
                record.salt = new_salt()?;
            }
            let key = member_key(&record.salt, scope, &identity)
                .ok_or_else(|| invalid("成员身份无效"))?;
            record.revision = record.revision.saturating_add(1);
            tx.write(
                MEMORY_RECORD,
                serde_json::to_value(record).map_err(io::Error::other)?,
            )?;
            Ok(key)
        }),
        Domain::BiliRoom { .. } => bilibili::mutate(store, writer, current, move |record| {
            if record.salt.is_empty() {
                record.salt = new_salt()?;
            }
            member_key(&record.salt, scope, &identity).ok_or_else(|| invalid("成员身份无效"))
        }),
    }
}

fn read_stamp(store: &Store, domain: &Domain) -> Option<(u64, String)> {
    Some((
        generation(store, domain).ok()?,
        audit::context_stamp(
            store,
            &Audience::Community {
                domain: domain.clone(),
            },
        )
        .ok()?,
    ))
}

fn stamp_current(store: &Store, domain: &Domain, stamp: &(u64, String)) -> bool {
    read_stamp(store, domain).as_ref() == Some(stamp)
}

pub(crate) fn recall(
    store: &Store,
    domain: &Domain,
    query: &str,
    context: &str,
    now: u64,
    policy: &crate::notify::config::LlmMemory,
) -> Vec<String> {
    let Some(stamp) = read_stamp(store, domain) else {
        return Vec::new();
    };
    let Ok(mut entries) = entries(store, domain) else {
        return Vec::new();
    };
    if audit::filter_current_sources(store, &mut entries, now).is_err() {
        return Vec::new();
    }
    let rows = entries
        .iter()
        .filter(|entry| entry.value.kind == Kind::Episode)
        .map(|entry| format!("{}\n{}", entry.value.topic, entry.value.text))
        .collect::<Vec<_>>();
    let recalled = recall_rows(
        entries
            .iter()
            .filter(|entry| entry.value.kind == Kind::Episode)
            .zip(&rows)
            .filter(|(entry, _)| {
                entry.value.status.usable() && entry.value.valid_from.is_none_or(|at| at <= now)
            })
            .map(|(entry, text)| EpisodeView {
                text,
                at: entry.updated_at,
                importance: IMPORTANCE_DEFAULT,
                expires_at: entry.value.expires_at.unwrap_or(0),
            }),
        query,
        context,
        now,
        policy,
    );
    if stamp_current(store, domain, &stamp) {
        recalled
    } else {
        Vec::new()
    }
}

pub(crate) fn profile(store: &Store, domain: &Domain, origin: &Origin, key: &str) -> Vec<String> {
    let audience = Audience::Member {
        domain: domain.clone(),
        origin: origin.clone(),
        key: key.into(),
    };
    let Some(stamp) = member_read_stamp(store, domain, &audience) else {
        return Vec::new();
    };
    let now = crate::storage::now();
    let Ok(mut entries) = entries(store, domain) else {
        return Vec::new();
    };
    if audit::filter_current_sources(store, &mut entries, now).is_err() {
        return Vec::new();
    }
    let facts = entries
        .into_iter()
        .filter(|entry| {
            entry.value.kind == Kind::MemberNote
                && entry.value.status.usable()
                && entry.value.expires_at.is_none_or(|at| at > now)
                && entry.value.valid_from.is_none_or(|at| at <= now)
                && matches!(&entry.value.audience, Audience::Member { origin: held, key: held_key, .. }
                    if held == origin && held_key == key)
        })
        .take(4)
        .map(|entry| entry.value.text)
        .collect();
    if member_read_stamp(store, domain, &audience).as_ref() == Some(&stamp) {
        facts
    } else {
        Vec::new()
    }
}

pub(crate) fn profile_for(
    store: &Store,
    domain: &Domain,
    origin: &Origin,
    identity: &str,
) -> Option<String> {
    let generation = generation(store, domain).ok()?;
    let scope = source_scope(origin).ok()?;
    let (key, old) = match domain {
        Domain::QqGroup { local_id, .. } => {
            let record = store.read(MEMORY_RECORD).ok()??;
            let record = parse_record(record.value).ok()?;
            let key = member_key(&record.salt, scope, identity)?;
            let old = record
                .members
                .iter()
                .find(|member| member.local_id == *local_id && member.key == key)
                .map(|member| member_line(member, crate::storage::now()));
            (key, old)
        }
        Domain::BiliRoom { room_id } => {
            let record = bilibili::load(store).ok()??;
            let key = member_key(&record.salt, scope, identity)?;
            (key, bilibili::profile(store, *room_id, identity))
        }
    };
    let audience = Audience::Member {
        domain: domain.clone(),
        origin: origin.clone(),
        key: key.clone(),
    };
    let stamp = member_read_stamp(store, domain, &audience)?;
    if stamp.0 != generation {
        return None;
    }
    let mut lines = old.into_iter().collect::<Vec<_>>();
    lines.extend(profile(store, domain, origin, &key));
    let text = clip(&lines.join("；"), MEMBER_FACTS_CHARS);
    (!text.is_empty() && member_read_stamp(store, domain, &audience).as_ref() == Some(&stamp))
        .then_some(text)
}

fn member_read_stamp(store: &Store, domain: &Domain, audience: &Audience) -> Option<(u64, String)> {
    Some((
        generation(store, domain).ok()?,
        audit::context_stamp(store, audience).ok()?,
    ))
}

pub(crate) fn member_audience_for(
    store: &Store,
    domain: &Domain,
    origin: &Origin,
    identity: &str,
) -> Option<Audience> {
    let scope = source_scope(origin).ok()?;
    let salt = match domain {
        Domain::QqGroup { .. } => {
            parse_record(store.read(MEMORY_RECORD).ok()??.value)
                .ok()?
                .salt
        }
        Domain::BiliRoom { .. } => bilibili::load(store).ok()??.salt,
    };
    Some(Audience::Member {
        domain: domain.clone(),
        origin: origin.clone(),
        key: member_key(&salt, scope, identity)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::llm::learning::{
        Batch, BatchDraft, Candidate, Evidence, Guard, Source, Status, StepResult, Usage, Value,
    };
    use crate::notify::test_support::TestStore;

    fn qq() -> Domain {
        Domain::QqGroup {
            local_id: 7,
            binding: "a".repeat(64),
        }
    }

    fn origin(domain: &Domain) -> Origin {
        match domain {
            Domain::QqGroup { local_id, binding } => Origin::QqGroup {
                local_id: *local_id,
                binding: binding.clone(),
            },
            Domain::BiliRoom { room_id } => Origin::BiliRoom {
                room_id: *room_id,
                binding: "room_binding".into(),
            },
        }
    }

    fn draft(store: &Store, domain: &Domain, seed: &str, text: &str) -> BatchDraft {
        BatchDraft {
            id: format!("lb_{seed}"),
            usage_batch_id: None,
            captured_at: crate::storage::now(),
            guard: Guard {
                domain: domain.clone(),
                deletion_generation: audit::generation(store, domain).unwrap(),
                memory_generation: generation(store, domain).unwrap(),
                source: origin(domain),
                link_generation: 0,
                permission_generation: "memory_sql_test".into(),
                retirement_epoch: 0,
            },
            cursor: 1,
            evidence: vec![Evidence {
                id: "source".into(),
                source: Source::Runtime {
                    reference: format!("event_{seed}"),
                    subject: "memory_sql".into(),
                },
                audience: Audience::Community {
                    domain: domain.clone(),
                },
                public_topic: false,
                observed_at: crate::storage::now(),
                occurred_at: None,
                excerpt: text.into(),
            }],
            candidates: vec![Candidate {
                target_id: None,
                expected_revision: 0,
                before: None,
                value: Value {
                    kind: Kind::Episode,
                    topic: "测试活动".into(),
                    predicate: "活动时间".into(),
                    text: text.into(),
                    context: String::new(),
                    audience: Audience::Community {
                        domain: domain.clone(),
                    },
                    status: Status::Observed,
                    evidence_ids: vec!["source".into()],
                    valid_from: None,
                    expires_at: None,
                },
            }],
            usage: Usage::default(),
        }
    }

    fn publish(store: &Store, draft: BatchDraft) -> (Batch, Entry) {
        let frozen = audit::freeze(store, draft).unwrap();
        let committed = audit::commit(store, &frozen.draft.id, &frozen.draft.guard).unwrap();
        assert!(matches!(committed.results[0], StepResult::Applied { .. }));
        let id = frozen.draft.candidates[0]
            .target_id
            .clone()
            .unwrap_or_else(|| frozen.draft.candidates[0].value.identity());
        (committed, audit::entry(store, &id).unwrap())
    }

    fn revision(mut draft: BatchDraft, before: &Entry) -> BatchDraft {
        draft.candidates[0].target_id = Some(before.id.clone());
        draft.candidates[0].expected_revision = before.revision;
        draft.candidates[0].before = Some(before.clone());
        draft
    }

    fn member_draft(
        store: &Store,
        domain: &Domain,
        source: &Origin,
        key: &str,
        seed: &str,
        text: &str,
    ) -> BatchDraft {
        let mut draft = draft(store, domain, seed, text);
        draft.guard.source = source.clone();
        let value = &mut draft.candidates[0].value;
        value.kind = Kind::MemberNote;
        value.topic = "成员偏好".into();
        value.predicate = "饮品".into();
        value.audience = Audience::Member {
            domain: domain.clone(),
            origin: source.clone(),
            key: key.into(),
        };
        draft
    }

    #[test]
    fn sql_episode_commit_replay_and_cas_preserve_current_fact_without_sealed_payload() {
        let fixture = TestStore::new("memory-sql-cas");
        let store = &fixture.1;
        let (first, previous) = publish(store, draft(store, &qq(), "first", "活动时间周六"));
        assert_eq!(
            audit::commit(store, &first.draft.id, &first.draft.guard).unwrap(),
            first
        );
        assert_eq!(entries(store, &qq()).unwrap(), vec![previous.clone()]);
        assert!(store.read(MEMORY_RECORD).unwrap().is_none());
        assert!(bilibili::load(store).unwrap().is_none());
        let (_, current) = publish(
            store,
            revision(draft(store, &qq(), "second", "活动时间周日"), &previous),
        );
        let stale = audit::freeze(
            store,
            revision(draft(store, &qq(), "stale", "活动时间周一"), &previous),
        )
        .unwrap();
        assert_eq!(
            audit::commit(store, &stale.draft.id, &stale.draft.guard)
                .unwrap()
                .results,
            vec![StepResult::Conflict {
                current_revision: current.revision
            }]
        );
        assert_eq!(entry(store, &qq(), &current.id).unwrap(), Some(current));
        assert!(recall(
            store,
            &qq(),
            "测试活动",
            "",
            crate::storage::now(),
            &Default::default()
        )
        .join(" ")
        .contains("周日"));
    }

    #[test]
    fn sql_episode_recall_isolated_by_group_binding_and_independent_room() {
        let fixture = TestStore::new("memory-sql-domains");
        let store = &fixture.1;
        let other = Domain::QqGroup {
            local_id: 7,
            binding: "b".repeat(64),
        };
        let room = Domain::BiliRoom { room_id: 42 };
        let (_, own) = publish(store, draft(store, &qq(), "own", "活动时间周六"));
        let (_, rebound) = publish(store, draft(store, &other, "rebound", "活动时间周日"));
        let (_, independent) = publish(store, draft(store, &room, "room", "活动时间周一"));
        for (domain, expected) in [(&qq(), &own), (&other, &rebound), (&room, &independent)] {
            assert!(ready(store, domain));
            assert_eq!(entries(store, domain).unwrap(), vec![expected.clone()]);
            let recalled = recall(
                store,
                domain,
                "测试活动",
                "",
                crate::storage::now(),
                &Default::default(),
            )
            .join(" ");
            assert!(recalled.contains(&expected.value.text));
            for different in [&own, &rebound, &independent] {
                if expected.id != different.id {
                    assert!(!recalled.contains(&different.value.text));
                }
            }
        }
        assert!(store.read(MEMORY_RECORD).unwrap().is_none());
        assert!(bilibili::load(store).unwrap().is_none());
    }

    #[test]
    fn sql_member_notes_preserve_legacy_salt_and_exact_qq_bili_origin_identity() {
        let fixture = TestStore::new("memory-sql-members");
        let store = &fixture.1;
        let domain = qq();
        let qq_origin = origin(&domain);
        let bili_origin = Origin::BiliRoom {
            room_id: 42,
            binding: "linked_room".into(),
        };
        save_member(
            store,
            7,
            "same_identity",
            "旧称呼",
            "喜欢安静",
            crate::storage::now(),
        )
        .unwrap();
        let qq_key = identity_key(
            store,
            &domain,
            &qq_origin,
            "same_identity",
            "holder",
            Arc::new(|| true),
        )
        .unwrap();
        let bili_key = identity_key(
            store,
            &domain,
            &bili_origin,
            "same_identity",
            "holder",
            Arc::new(|| true),
        )
        .unwrap();
        assert_ne!(qq_key, bili_key);
        let legacy = store.read(MEMORY_RECORD).unwrap().unwrap();
        publish(
            store,
            member_draft(store, &domain, &qq_origin, &qq_key, "qq_member", "喜欢绿茶"),
        );
        publish(
            store,
            member_draft(
                store,
                &domain,
                &bili_origin,
                &bili_key,
                "bili_member",
                "喜欢红茶",
            ),
        );
        assert_eq!(profile(store, &domain, &qq_origin, &qq_key), ["喜欢绿茶"]);
        assert_eq!(
            profile(store, &domain, &bili_origin, &bili_key),
            ["喜欢红茶"]
        );
        assert!(profile(store, &domain, &qq_origin, &bili_key).is_empty());
        assert!(profile(store, &domain, &bili_origin, &qq_key).is_empty());
        let qq_profile = profile_for(store, &domain, &qq_origin, "same_identity").unwrap();
        assert!(qq_profile.contains("喜欢安静"));
        assert!(qq_profile.contains("喜欢绿茶"));
        assert!(!qq_profile.contains("喜欢红茶"));
        let bili_profile = profile_for(store, &domain, &bili_origin, "same_identity").unwrap();
        assert_eq!(bili_profile, "喜欢红茶");
        assert!(profile_for(store, &domain, &bili_origin, "another_identity").is_none());
        let after = store.read(MEMORY_RECORD).unwrap().unwrap();
        assert_eq!(after.value, legacy.value);
        assert_eq!(after.revision, legacy.revision);
        assert!(bilibili::load(store).unwrap().is_none());
    }

    #[test]
    fn sql_episode_revert_is_cas_safe_idempotent_and_immediately_changes_recall() {
        let fixture = TestStore::new("memory-sql-revert");
        let store = &fixture.1;
        let (_, previous) = publish(store, draft(store, &qq(), "before", "活动时间周六"));
        let (updated_batch, current) = publish(
            store,
            revision(draft(store, &qq(), "after", "活动时间周日"), &previous),
        );
        assert!(matches!(
            audit::revert(store, &previous.change_id, current.revision, "stale_revert"),
            Err(audit::Error::Conflict(_))
        ));
        let restored =
            audit::revert(store, &current.change_id, current.revision, "restore").unwrap();
        assert_eq!(restored.value, previous.value);
        assert_eq!(restored.revision, current.revision + 1);
        assert_eq!(
            audit::revert(store, &current.change_id, current.revision, "restore").unwrap(),
            restored
        );
        audit::commit(store, &updated_batch.draft.id, &updated_batch.draft.guard).unwrap();
        assert_eq!(
            entry(store, &qq(), &restored.id).unwrap(),
            Some(restored.clone())
        );
        let recalled = recall(
            store,
            &qq(),
            "测试活动",
            "",
            crate::storage::now(),
            &Default::default(),
        )
        .join(" ");
        assert!(recalled.contains("周六"));
        assert!(!recalled.contains("周日"));
        let view = audit::revert_preview(store, &restored.change_id).unwrap();
        assert_eq!(view.change.reverts, Some(current.change_id));
        assert_eq!(view.current, Some(restored));
    }

    #[test]
    fn sql_member_revert_and_revoked_or_expired_sources_stop_profile_and_episode_use() {
        let fixture = TestStore::new("memory-sql-source-lifetime");
        let store = &fixture.1;
        let domain = qq();
        let member_origin = origin(&domain);
        let (_, member) = publish(
            store,
            member_draft(
                store,
                &domain,
                &member_origin,
                "member_key",
                "member",
                "喜欢红茶",
            ),
        );
        assert_eq!(
            profile(store, &domain, &member_origin, "member_key"),
            ["喜欢红茶"]
        );
        audit::revert(store, &member.change_id, member.revision, "remove_member").unwrap();
        assert!(profile(store, &domain, &member_origin, "member_key").is_empty());
        assert_eq!(
            audit::entry(store, &member.id).unwrap().value.status,
            Status::Retracted
        );
        let (_, episode) = publish(store, draft(store, &domain, "episode", "活动时间周六"));
        let at = crate::storage::now();
        let mut expired = draft(store, &domain, "expired", "活动时间已经过期");
        expired.candidates[0].value.predicate = "旧活动".into();
        expired.candidates[0].value.expires_at = Some(at);
        publish(store, expired);
        assert!(
            recall(store, &domain, "测试活动", "", at, &Default::default())
                .join(" ")
                .contains("周六")
        );
        assert!(
            !recall(store, &domain, "测试活动", "", at, &Default::default())
                .join(" ")
                .contains("已经过期")
        );
        audit::reject_source(store, &episode.value.evidence_ids[0]).unwrap();
        assert!(recall(store, &domain, "测试活动", "", at, &Default::default()).is_empty());
    }

    #[test]
    fn read_stamp_detects_sql_reversal_without_changing_legacy_generation() {
        let fixture = TestStore::new("memory-sql-read-stamp");
        let store = &fixture.1;
        let (_, episode) = publish(store, draft(store, &qq(), "stamp", "活动时间周六"));
        let captured = read_stamp(store, &qq()).unwrap();
        assert!(stamp_current(store, &qq(), &captured));
        audit::revert(store, &episode.change_id, episode.revision, "revoke").unwrap();
        assert_eq!(generation(store, &qq()).unwrap(), captured.0);
        assert!(!stamp_current(store, &qq(), &captured));
    }
}
