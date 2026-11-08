use super::*;
use crate::notify::llm::knowledge;
use crate::notify::llm::learning::{
    Audience, BatchDraft, Candidate, ClearHead, Evidence, Guard, Kind, Source, Status, StepResult,
    Usage, Value,
};
use crate::notify::{config::NotifyConfig, groups, store as notify_store, test_support::TestStore};

fn setup(label: &str) -> (TestStore, [Domain; 2]) {
    let fixture = TestStore::new(label);
    let mut config = crate::test_support::config("clear_head_test", 1);
    config.cluster.enabled = false;
    fixture
        .1
        .write("config.json", serde_json::to_value(config).unwrap())
        .unwrap();
    let mut notify = NotifyConfig {
        enabled: true,
        ..Default::default()
    };
    notify.qq.app_id = "123456789".into();
    notify.llm.enabled = true;
    notify_store::save_config(&fixture.1, &notify, None).unwrap();
    for identity in ["clear_head_group_first", "clear_head_group_second"] {
        groups::discovered(&fixture.1, identity, 1, "clear_head_test").unwrap();
    }
    let roster = groups::load(&fixture.1).unwrap();
    groups::save_changes(
        &fixture.1,
        roster.revision,
        groups::RosterEdit {
            enabled: &[(1, true), (2, true)],
            assistant: &[(1, true), (2, true)],
            rename: None,
        },
        "clear_head_test",
        2,
    )
    .unwrap();
    let domains = [1, 2].map(|local_id| {
        let group = roster
            .groups
            .iter()
            .find(|group| group.local_id == local_id)
            .unwrap();
        Domain::QqGroup {
            local_id,
            binding: crate::notify::llm::memory_binding::group_binding(&notify, group).unwrap(),
        }
    });
    crate::notify::bot_profile::mutate(&fixture.1, |transaction| {
        transaction.write(
            MEMORY_RECORD,
            serde_json::to_value(MemoryRecord::default()).map_err(io::Error::other)?,
        )
    })
    .unwrap();
    bilibili::mutate(&fixture.1, "clear_head_test", Arc::new(|| true), |_| Ok(())).unwrap();
    (fixture, domains)
}

fn selected_domains(qq: [Domain; 2], bili: bool) -> [Domain; 2] {
    if bili {
        [
            Domain::BiliRoom { room_id: 71 },
            Domain::BiliRoom { room_id: 72 },
        ]
    } else {
        qq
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
            binding: "clear_head_room".into(),
        },
    }
}

fn publish(store: &Store, domain: &Domain, seed: &str, kind: Kind) -> Entry {
    let source = origin(domain);
    let evidence = Evidence {
        id: "source".into(),
        source: Source::Message {
            origin: source.clone(),
            generation: 1,
            message_id: format!("clear_head_message_{seed}"),
            speaker_key: Some("clear_head_member".into()),
        },
        audience: Audience::Community {
            domain: domain.clone(),
        },
        public_topic: false,
        observed_at: crate::storage::now(),
        occurred_at: None,
        excerpt: format!("clear_head_test {seed} supporting message"),
    };
    let value = Value {
        kind,
        topic: "clear_head_test".into(),
        predicate: seed.into(),
        text: format!("clear_head_test {seed} retained fact"),
        context: String::new(),
        audience: if kind == Kind::MemberNote {
            Audience::Member {
                domain: domain.clone(),
                origin: source.clone(),
                key: "clear_head_member".into(),
            }
        } else {
            Audience::Community {
                domain: domain.clone(),
            }
        },
        status: Status::Observed,
        evidence_ids: vec![evidence.id.clone()],
        valid_from: None,
        expires_at: None,
    };
    let target = value.identity();
    let frozen = audit::freeze(
        store,
        BatchDraft {
            id: format!("lb_{seed}"),
            usage_batch_id: None,
            captured_at: crate::storage::now(),
            guard: Guard {
                domain: domain.clone(),
                deletion_generation: audit::generation(store, domain).unwrap(),
                memory_generation: learning::generation(store, domain).unwrap(),
                source,
                link_generation: 0,
                permission_generation: "clear_head_permission".into(),
                retirement_epoch: 0,
            },
            cursor: 1,
            evidence: vec![evidence],
            candidates: vec![Candidate {
                target_id: None,
                expected_revision: 0,
                before: None,
                value,
            }],
            usage: Usage::default(),
        },
    )
    .unwrap();
    let committed = audit::commit(store, &frozen.draft.id, &frozen.draft.guard).unwrap();
    assert_eq!(committed.results, vec![StepResult::Applied { revision: 1 }]);
    audit::entry(store, &target).unwrap()
}

fn public_derivatives(store: &Store, domain: &Domain, episode: &Entry, seed: &str) -> [Entry; 2] {
    let raw = audit::evidence(store, &episode.value.evidence_ids[0]).unwrap();
    let mut entries: Vec<Entry> = Vec::new();
    for (kind, suffix) in [(Kind::Knowledge, "knowledge"), (Kind::Style, "style")] {
        let value = Value {
            kind,
            topic: "clear_head_test".into(),
            predicate: format!("{seed}_{suffix}"),
            text: format!("clear_head_test {seed} public {suffix}"),
            context: String::new(),
            audience: Audience::Global,
            status: Status::Observed,
            evidence_ids: vec!["support".into()],
            valid_from: None,
            expires_at: None,
        };
        let source = match entries.last() {
            Some(prior) => Source::Knowledge {
                entry_id: prior.id.clone(),
                revision: prior.revision,
            },
            None => Source::Projection {
                reviewed: true,
                sources: vec![raw.source_id()],
                subject: value.topic.clone(),
                category: "term".into(),
                claim: audit::hash_json(&(
                    value.kind,
                    &value.topic,
                    &value.predicate,
                    &value.text,
                    &value.context,
                )),
            },
        };
        let mut evidence = vec![Evidence {
            id: "support".into(),
            source,
            audience: Audience::Global,
            public_topic: true,
            observed_at: crate::storage::now(),
            occurred_at: None,
            excerpt: entries
                .last()
                .map_or_else(|| value.text.clone(), |prior| prior.value.text.clone()),
        }];
        if entries.is_empty() {
            evidence.push(raw.clone());
        }
        let target = value.identity();
        let frozen = audit::freeze(
            store,
            BatchDraft {
                id: format!("lb_{seed}_{suffix}"),
                usage_batch_id: None,
                captured_at: crate::storage::now(),
                guard: Guard {
                    domain: domain.clone(),
                    deletion_generation: audit::generation(store, domain).unwrap(),
                    memory_generation: learning::generation(store, domain).unwrap(),
                    source: origin(domain),
                    link_generation: 0,
                    permission_generation: "clear_head_permission".into(),
                    retirement_epoch: 0,
                },
                cursor: 1,
                evidence,
                candidates: vec![Candidate {
                    target_id: None,
                    expected_revision: 0,
                    before: None,
                    value,
                }],
                usage: Usage::default(),
            },
        )
        .unwrap();
        let committed = audit::commit(store, &frozen.draft.id, &frozen.draft.guard).unwrap();
        assert_eq!(committed.results, vec![StepResult::Applied { revision: 1 }]);
        entries.push(audit::entry(store, &target).unwrap());
    }
    entries.try_into().unwrap()
}

fn stage(store: &Store, domain: &Domain, selection: DeleteSelection) -> Deletion {
    let domain = domain.clone();
    match &domain {
        Domain::QqGroup { .. } => crate::notify::bot_profile::mutate(store, move |transaction| {
            let mut record = parse_record(transaction.read(MEMORY_RECORD)?.unwrap().value)?;
            record.generation += 1;
            queue(
                &mut record.cleanup,
                &mut record.clear_heads,
                domain,
                record.generation,
                selection,
            )?;
            let deletion = record.cleanup.last().unwrap().clone();
            record.revision += 1;
            record.updated_at = crate::storage::now();
            transaction.write(
                MEMORY_RECORD,
                serde_json::to_value(record).map_err(io::Error::other)?,
            )?;
            Ok(deletion)
        })
        .unwrap(),
        Domain::BiliRoom { .. } => {
            bilibili::mutate(store, "clear_head_test", Arc::new(|| true), move |record| {
                record.facts_generation += 1;
                queue(
                    &mut record.cleanup,
                    &mut record.clear_heads,
                    domain,
                    record.facts_generation,
                    selection,
                )?;
                Ok(record.cleanup.last().unwrap().clone())
            })
            .unwrap()
        }
    }
}

fn expected_head(deletion: &Deletion) -> ClearHead {
    ClearHead {
        domain: deletion.domain.clone(),
        memory_generation: deletion.memory_generation,
        deletion_id: deletion.id.clone(),
    }
}

fn finish(store: &Store) {
    reconcile(store, "clear_head_test", Arc::new(|| true)).unwrap();
}

fn sealed_name(domain: &Domain) -> &'static str {
    match domain {
        Domain::QqGroup { .. } => MEMORY_RECORD,
        Domain::BiliRoom { .. } => bilibili::RECORD,
    }
}

fn copy_sealed(source: &Store, target: &Store, domain: &Domain) {
    let name = sealed_name(domain);
    let value = source.read(name).unwrap().unwrap().value;
    match domain {
        Domain::QqGroup { .. } => validate_copy(&value).unwrap(),
        Domain::BiliRoom { .. } => {
            serde_json::from_value::<bilibili::Record>(value.clone())
                .unwrap()
                .validate()
                .unwrap();
        }
    }
    target.write(name, value).unwrap();
}

fn copy_sql(source: &Store, target: &Store) {
    let receipt = knowledge::replication::receipt(source).unwrap();
    knowledge::replication::begin(target, &receipt).unwrap();
    let mut after = None;
    loop {
        let page = knowledge::replication::manifest(source, &receipt, after.as_deref()).unwrap();
        for id in knowledge::replication::stage_manifest(target, &page).unwrap() {
            let body = knowledge::replication::body(source, &receipt, &id).unwrap();
            knowledge::replication::stage_body(target, &body).unwrap();
        }
        if page.complete {
            break;
        }
        after = page.entries.last().map(|entry| entry.meta.id.clone());
    }
    knowledge::replication::apply(target, &receipt).unwrap();
    assert_eq!(knowledge::replication::receipt(target).unwrap(), receipt);
}

fn reopen(fixture: &mut TestStore) {
    let placeholder = TestStore::new("clear-head-reopen-placeholder");
    drop(std::mem::replace(
        &mut fixture.1,
        Arc::clone(&placeholder.1),
    ));
    fixture.1 = Store::open(fixture.0.join("data"), fixture.0.join("keys/master.key")).unwrap();
}

#[test]
fn interleaved_domain_clears_keep_independent_heads_in_both_sealed_records() {
    for bili in [false, true] {
        let (fixture, qq) = setup("clear-head-domain-sequence");
        let [first, second] = selected_domains(qq, bili);
        let store = &fixture.1;
        assert_eq!(clear_head(store, &first).unwrap(), None);
        assert_eq!(audit::clear_head(store, &first).unwrap(), None);
        assert!(ready(store, &first));
        assert!(ready(store, &second));

        let first_clear = stage(store, &first, DeleteSelection::Domain);
        assert_eq!(first_clear.memory_generation, 1);
        assert_eq!(first_clear.previous_head, None);
        assert!(!ready(store, &first));
        assert!(ready(store, &second));
        finish(store);
        let first_head = expected_head(&first_clear);
        assert_eq!(
            audit::clear_head(store, &first).unwrap(),
            Some(first_head.clone())
        );

        let second_clear = stage(store, &second, DeleteSelection::Domain);
        assert_eq!(second_clear.memory_generation, 2);
        assert_eq!(second_clear.previous_head, None);
        assert!(ready(store, &first));
        finish(store);
        let second_head = expected_head(&second_clear);

        let third_clear = stage(store, &first, DeleteSelection::Domain);
        assert_eq!(third_clear.memory_generation, 3);
        assert_eq!(third_clear.previous_head, Some(first_head));
        assert!(ready(store, &second));
        finish(store);
        assert_eq!(
            clear_head(store, &first).unwrap(),
            Some(expected_head(&third_clear))
        );
        assert_eq!(
            clear_head(store, &first).unwrap(),
            audit::clear_head(store, &first).unwrap()
        );
        assert_eq!(
            clear_head(store, &second).unwrap(),
            Some(second_head.clone())
        );
        assert_eq!(
            audit::clear_head(store, &second).unwrap(),
            Some(second_head)
        );
        assert!(ready(store, &first));
        assert!(ready(store, &second));
    }
}

#[test]
fn acknowledged_clear_requires_both_copies_in_either_arrival_order() {
    for bili in [false, true] {
        for sql_first in [false, true] {
            let (source, qq) = setup("clear-head-copy-source");
            let (target, _) = setup("clear-head-copy-target");
            let [domain, other] = selected_domains(qq, bili);
            let episode = publish(&source.1, &domain, "copy_episode", Kind::Episode);
            let preserved = publish(&source.1, &other, "copy_other", Kind::Episode);
            let [public, style] = public_derivatives(&source.1, &domain, &episode, "copy_affected");
            let [other_public, other_style] =
                public_derivatives(&source.1, &other, &preserved, "copy_preserved");
            copy_sql(&source.1, &target.1);
            copy_sealed(&source.1, &target.1, &domain);
            assert!(ready(&target.1, &domain));
            let baseline = audit::context_stamp(&target.1, &Audience::Global).unwrap();
            let recalled = audit::recall(
                &target.1,
                "clear_head_test",
                &Audience::Global,
                crate::storage::now(),
                8,
            )
            .unwrap();
            for expected in [&public, &style, &other_public, &other_style] {
                assert!(recalled.contains(expected));
            }
            let exported = audit::export_public(&target.1).unwrap();
            assert!(exported.contains(&public.value.text));
            assert!(exported.contains(&other_public.value.text));
            let rules = audit::rules(&target.1, &Audience::Global).unwrap();
            assert!(rules.contains(&style));
            assert!(rules.contains(&other_style));

            let deletion = stage(&source.1, &domain, DeleteSelection::Domain);
            finish(&source.1);
            assert!(pending(&source.1).unwrap().is_empty());
            let cleared = audit::context_stamp(&source.1, &Audience::Global).unwrap();
            assert_ne!(cleared, baseline);
            if sql_first {
                copy_sql(&source.1, &target.1);
            } else {
                copy_sealed(&source.1, &target.1, &domain);
            }
            assert!(pending(&target.1).unwrap().is_empty());
            assert!(!ready(&target.1, &domain));
            assert!(!learning::ready(&target.1, &domain));
            assert!(ready(&target.1, &other));
            assert!(learning::recall(
                &target.1,
                &domain,
                "clear_head_test",
                "",
                crate::storage::now(),
                &Default::default()
            )
            .is_empty());
            let recalled = audit::recall(
                &target.1,
                "clear_head_test",
                &Audience::Global,
                crate::storage::now(),
                8,
            )
            .unwrap();
            assert!(!recalled
                .iter()
                .any(|entry| entry.id == public.id || entry.id == style.id));
            assert!(recalled.contains(&other_public));
            assert!(recalled.contains(&other_style));
            let exported = audit::export_public(&target.1).unwrap();
            assert!(!exported.contains(&public.value.text));
            assert!(exported.contains(&other_public.value.text));
            assert_eq!(
                audit::rules(&target.1, &Audience::Global).unwrap(),
                vec![other_style.clone()]
            );
            let filtered = audit::context_stamp(&target.1, &Audience::Global).unwrap();
            assert_ne!(filtered, baseline);
            assert_eq!(filtered, cleared);
            if sql_first {
                copy_sealed(&source.1, &target.1, &domain);
            } else {
                copy_sql(&source.1, &target.1);
            }
            assert!(ready(&target.1, &domain));
            assert_eq!(
                clear_head(&target.1, &domain).unwrap(),
                Some(expected_head(&deletion))
            );
            assert_eq!(
                audit::entry(&target.1, &episode.id).unwrap().value.status,
                Status::Retracted
            );
            assert_eq!(audit::entry(&target.1, &preserved.id).unwrap(), preserved);
            assert_eq!(
                audit::context_stamp(&target.1, &Audience::Global).unwrap(),
                cleared
            );
            assert_eq!(
                audit::rules(&target.1, &Audience::Global).unwrap(),
                vec![other_style]
            );
        }
    }
}

#[test]
fn clear_head_and_pending_ack_survive_each_commit_boundary() {
    for bili in [false, true] {
        for boundary in 0..3 {
            let (mut fixture, qq) = setup("clear-head-crash-boundary");
            let [domain, _] = selected_domains(qq, bili);
            let episode = publish(&fixture.1, &domain, "crash_episode", Kind::Episode);
            let deletion = stage(&fixture.1, &domain, DeleteSelection::Domain);
            if boundary >= 1 {
                audit::apply_deletion(&fixture.1, &deletion, &|| true).unwrap();
            }
            if boundary == 2 {
                finish(&fixture.1);
            }
            reopen(&mut fixture);
            assert_eq!(
                clear_head(&fixture.1, &domain).unwrap(),
                Some(expected_head(&deletion))
            );
            assert_eq!(ready(&fixture.1, &domain), boundary == 2);
            finish(&fixture.1);
            assert!(pending(&fixture.1).unwrap().is_empty());
            assert!(ready(&fixture.1, &domain));
            let retracted = audit::entry(&fixture.1, &episode.id).unwrap();
            assert_eq!(retracted.value.status, Status::Retracted);
            assert_eq!(retracted.revision, episode.revision + 1);
            let receipt = knowledge::replication::receipt(&fixture.1).unwrap();
            let sealed = fixture.1.read(sealed_name(&domain)).unwrap().unwrap();
            reopen(&mut fixture);
            finish(&fixture.1);
            assert_eq!(audit::entry(&fixture.1, &episode.id).unwrap(), retracted);
            assert_eq!(
                knowledge::replication::receipt(&fixture.1).unwrap(),
                receipt
            );
            let current = fixture.1.read(sealed_name(&domain)).unwrap().unwrap();
            assert_eq!(current.revision, sealed.revision);
            assert_eq!(current.value, sealed.value);
        }
    }
}

#[test]
fn predecessor_and_payload_conflicts_never_move_a_committed_clear_head() {
    let (source, [domain, _]) = setup("clear-head-predecessor-source");
    let (target, _) = setup("clear-head-predecessor-target");
    let first = stage(&source.1, &domain, DeleteSelection::Domain);
    finish(&source.1);
    let second = stage(&source.1, &domain, DeleteSelection::Domain);
    finish(&source.1);
    let untouched = knowledge::replication::receipt(&target.1).unwrap();
    assert!(audit::apply_deletion(&target.1, &second, &|| true).is_err());
    assert_eq!(audit::clear_head(&target.1, &domain).unwrap(), None);
    assert_eq!(
        knowledge::replication::receipt(&target.1).unwrap(),
        untouched
    );
    audit::apply_deletion(&target.1, &first, &|| true).unwrap();
    audit::apply_deletion(&target.1, &second, &|| true).unwrap();
    let head = audit::clear_head(&target.1, &domain).unwrap();
    let receipt = knowledge::replication::receipt(&target.1).unwrap();
    audit::apply_deletion(&target.1, &first, &|| true).unwrap();
    assert_eq!(audit::clear_head(&target.1, &domain).unwrap(), head);
    assert_eq!(knowledge::replication::receipt(&target.1).unwrap(), receipt);
    let mut rebound = second.clone();
    rebound.selection = DeleteSelection::Entries {
        targets: vec!["le_different_target".into()],
        sources: Vec::new(),
    };
    assert!(audit::apply_deletion(&target.1, &rebound, &|| true).is_err());
    assert_eq!(audit::clear_head(&target.1, &domain).unwrap(), head);
    assert_eq!(knowledge::replication::receipt(&target.1).unwrap(), receipt);
    copy_sealed(&source.1, &target.1, &domain);
    assert!(ready(&target.1, &domain));
}

#[test]
fn explicit_target_clear_retracts_sql_episode_and_member_note_without_source_selection() {
    for kind in [Kind::Episode, Kind::MemberNote] {
        let (fixture, [domain, other]) = setup("clear-head-target-selection");
        let removed = publish(&fixture.1, &domain, "selected_target", kind);
        let retained = publish(&fixture.1, &domain, "retained_target", kind);
        let other = publish(&fixture.1, &other, "other_domain_target", kind);
        let deletion = stage(
            &fixture.1,
            &domain,
            DeleteSelection::Entries {
                targets: vec![removed.id.clone()],
                sources: Vec::new(),
            },
        );
        finish(&fixture.1);
        assert_eq!(
            audit::entry(&fixture.1, &removed.id).unwrap().value.status,
            Status::Retracted
        );
        assert_eq!(audit::entry(&fixture.1, &retained.id).unwrap(), retained);
        assert_eq!(audit::entry(&fixture.1, &other.id).unwrap(), other);
        assert_eq!(audit::generation(&fixture.1, &domain).unwrap(), 0);
        assert_eq!(
            audit::clear_head(&fixture.1, &domain).unwrap(),
            Some(expected_head(&deletion))
        );
        assert!(ready(&fixture.1, &domain));
    }
}

#[test]
fn missing_current_schema_clear_heads_never_looks_like_an_absent_clear() {
    for bili in [false, true] {
        let (fixture, qq) = setup("clear-head-strict-schema");
        let [domain, _] = selected_domains(qq, bili);
        let name = sealed_name(&domain);
        let mut malformed = fixture.1.read(name).unwrap().unwrap().value;
        assert!(malformed
            .as_object_mut()
            .unwrap()
            .remove("clear_heads")
            .is_some());
        if bili {
            assert!(serde_json::from_value::<bilibili::Record>(malformed.clone()).is_err());
        } else {
            assert!(validate_copy(&malformed).is_err());
        }
        fixture.1.write(name, malformed.clone()).unwrap();
        assert!(clear_head(&fixture.1, &domain).is_err());
        assert!(!ready(&fixture.1, &domain));
        assert_eq!(fixture.1.read(name).unwrap().unwrap().value, malformed);
    }
}
