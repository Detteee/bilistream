use super::*;
use crate::notify::llm::knowledge;
use crate::notify::llm::learning::{
    Audience, BatchDraft, Candidate, Evidence, Guard, Kind, Source, Status, StepResult, Usage,
    Value,
};
use crate::notify::{config::NotifyConfig, groups, store as notify_store, test_support::TestStore};

fn setup(label: &str) -> (TestStore, Domain, Domain) {
    let fixture = TestStore::new(label);
    let mut config = crate::test_support::config("cleanup_test", 1);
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
    for identity in ["cleanup_group_first", "cleanup_group_second"] {
        groups::discovered(&fixture.1, identity, 1, "cleanup_test").unwrap();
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
        "cleanup_test",
        2,
    )
    .unwrap();
    let domain = |local_id| {
        let group = roster
            .groups
            .iter()
            .find(|group| group.local_id == local_id)
            .unwrap();
        Domain::QqGroup {
            local_id,
            binding: crate::notify::llm::memory_binding::group_binding(&notify, group).unwrap(),
        }
    };
    let first = domain(1);
    let second = domain(2);
    learning::identity_key(
        &fixture.1,
        &first,
        &origin(&first),
        "cleanup_fixture",
        "cleanup_test",
        Arc::new(|| true),
    )
    .unwrap();
    (fixture, first, second)
}

fn origin(domain: &Domain) -> Origin {
    match domain {
        Domain::QqGroup { local_id, binding } => Origin::QqGroup {
            local_id: *local_id,
            binding: binding.clone(),
        },
        Domain::BiliRoom { room_id } => Origin::BiliRoom {
            room_id: *room_id,
            binding: "cleanup_room".into(),
        },
    }
}

fn runtime_evidence(domain: &Domain, seed: &str) -> Evidence {
    Evidence {
        id: "raw".into(),
        source: Source::Runtime {
            reference: format!("cleanup_event_{seed}"),
            subject: "cleanup_test".into(),
        },
        audience: Audience::Community {
            domain: domain.clone(),
        },
        public_topic: false,
        observed_at: crate::storage::now(),
        occurred_at: None,
        excerpt: format!("cleanup_test {seed} source detail"),
    }
}

fn message_evidence(domain: &Domain, source: Origin, seed: &str) -> Evidence {
    Evidence {
        source: Source::Message {
            origin: source,
            generation: 1,
            message_id: format!("cleanup_message_{seed}"),
            speaker_key: Some("cleanup_member".into()),
        },
        ..runtime_evidence(domain, seed)
    }
}

fn draft(store: &Store, domain: &Domain, seed: &str, kind: Kind, evidence: Evidence) -> BatchDraft {
    let source = match &evidence.source {
        Source::Message { origin, .. } => origin.clone(),
        _ => origin(domain),
    };
    BatchDraft {
        usage_batch_id: None,
        id: format!("lb_{seed}"),
        captured_at: crate::storage::now(),
        guard: Guard {
            domain: domain.clone(),
            deletion_generation: audit::generation(store, domain).unwrap(),
            memory_generation: learning::generation(store, domain).unwrap(),
            source,
            link_generation: 0,
            permission_generation: "cleanup_permission".into(),
            retirement_epoch: 0,
        },
        cursor: 1,
        candidates: vec![Candidate {
            target_id: None,
            expected_revision: 0,
            before: None,
            value: Value {
                kind,
                topic: "cleanup_test".into(),
                predicate: seed.into(),
                text: format!("cleanup_test {seed} retained fact"),
                context: String::new(),
                audience: Audience::Community {
                    domain: domain.clone(),
                },
                status: Status::Observed,
                evidence_ids: vec![evidence.id.clone()],
                valid_from: None,
                expires_at: None,
            },
        }],
        evidence: vec![evidence],
        usage: Usage::default(),
    }
}

fn publish(store: &Store, draft: BatchDraft) -> Entry {
    let frozen = audit::freeze(store, draft).unwrap();
    let candidate = &frozen.draft.candidates[0];
    let committed = audit::commit(store, &frozen.draft.id, &frozen.draft.guard).unwrap();
    assert!(matches!(committed.results[0], StepResult::Applied { .. }));
    let id = candidate
        .target_id
        .clone()
        .unwrap_or_else(|| candidate.value.identity());
    audit::entry(store, &id).unwrap()
}

fn community(store: &Store, domain: &Domain, seed: &str, kind: Kind) -> Entry {
    publish(
        store,
        draft(store, domain, seed, kind, runtime_evidence(domain, seed)),
    )
}

fn public_projection(store: &Store, domain: &Domain, source: &Entry, seed: &str) -> Entry {
    let raw = audit::evidence(store, &source.value.evidence_ids[0]).unwrap();
    let mut draft = draft(store, domain, seed, Kind::Knowledge, raw.clone());
    let value = &mut draft.candidates[0].value;
    value.audience = Audience::Global;
    value.evidence_ids = vec!["projected".into()];
    let projection = Evidence {
        id: "projected".into(),
        source: Source::Projection {
            reviewed: true,
            sources: vec![raw.source_id()],
            subject: value.topic.clone(),
            category: "runtime".into(),
            claim: audit::hash_json(&(
                value.kind,
                &value.topic,
                &value.predicate,
                &value.text,
                &value.context,
            )),
        },
        audience: Audience::Global,
        public_topic: true,
        observed_at: crate::storage::now(),
        occurred_at: None,
        excerpt: value.text.clone(),
    };
    draft.evidence.push(projection);
    publish(store, draft)
}

fn recalled(store: &Store, audience: Audience) -> Vec<Entry> {
    audit::recall(store, "cleanup_test", &audience, crate::storage::now(), 8).unwrap()
}

fn stage_clear(store: &Store, domain: &Domain) -> Deletion {
    let Domain::QqGroup { local_id, .. } = domain else {
        panic!("QQ fixture expected");
    };
    let local_id = *local_id;
    let domain = domain.clone();
    crate::notify::bot_profile::mutate(store, move |tx| {
        let mut record = parse_record(tx.read(MEMORY_RECORD)?.unwrap().value)?;
        record
            .episodes
            .retain(|episode| episode.local_id != local_id);
        record.members.retain(|member| member.local_id != local_id);
        record.generation += 1;
        queue(
            &mut record.cleanup,
            &mut record.clear_heads,
            domain,
            record.generation,
            DeleteSelection::Domain,
        )?;
        let intent = record.cleanup.last().unwrap().clone();
        record.revision += 1;
        record.updated_at = crate::storage::now();
        tx.write(
            MEMORY_RECORD,
            serde_json::to_value(record).map_err(io::Error::other)?,
        )?;
        Ok(intent)
    })
    .unwrap()
}

fn reopen(fixture: &mut TestStore) {
    let placeholder = TestStore::new("cleanup_reopen_placeholder");
    drop(std::mem::replace(
        &mut fixture.1,
        Arc::clone(&placeholder.1),
    ));
    fixture.1 = Store::open(fixture.0.join("data"), fixture.0.join("keys/master.key")).unwrap();
}

#[test]
fn clear_cas_failure_changes_neither_sealed_memory_nor_sql() {
    let (fixture, first, _) = setup("cleanup-cas");
    let store = &fixture.1;
    let episode = community(store, &first, "cas_episode", Kind::Episode);
    let knowledge = community(store, &first, "cas_knowledge", Kind::Knowledge);
    let public = public_projection(store, &first, &knowledge, "cas_public");
    let sealed = store.read(MEMORY_RECORD).unwrap().unwrap();
    let receipt = knowledge::replication::receipt(store).unwrap();
    assert!(learning::ready(store, &first));
    assert!(recalled(store, Audience::Global).contains(&public));

    let error =
        clear_long_memory_checked(store, Some(1), Some(sealed.revision + 1), Arc::new(|| true))
            .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    let after = store.read(MEMORY_RECORD).unwrap().unwrap();
    assert_eq!(after.revision, sealed.revision);
    assert_eq!(after.value, sealed.value);
    assert_eq!(knowledge::replication::receipt(store).unwrap(), receipt);
    assert_eq!(audit::entry(store, &knowledge.id).unwrap(), knowledge);
    assert_eq!(audit::entry(store, &public.id).unwrap(), public);
    assert_eq!(learning::entries(store, &first).unwrap(), vec![episode]);
    assert_eq!(audit::generation(store, &first).unwrap(), 0);
    assert_eq!(learning::generation(store, &first).unwrap(), 0);
    assert!(pending(store).unwrap().is_empty());
    assert!(recalled(store, Audience::Global).contains(&public));
}

#[test]
fn sealed_clear_survives_crash_filters_pending_recall_and_reconciles_after_reopen() {
    let (mut fixture, first, second) = setup("cleanup-crash");
    learning::identity_key(
        &fixture.1,
        &first,
        &origin(&first),
        "stable_member",
        "cleanup_test",
        Arc::new(|| true),
    )
    .unwrap();
    let episode = community(&fixture.1, &first, "crash_episode", Kind::Episode);
    let other_episode = community(&fixture.1, &second, "other_episode", Kind::Episode);
    let knowledge = community(&fixture.1, &first, "crash_knowledge", Kind::Knowledge);
    let other = community(&fixture.1, &second, "other_knowledge", Kind::Knowledge);
    let public = public_projection(&fixture.1, &first, &knowledge, "crash_public");
    let salt = read_record(&fixture.1).unwrap().salt;
    assert!(!salt.is_empty());
    let receipt = knowledge::replication::receipt(&fixture.1).unwrap();
    let intent = stage_clear(&fixture.1, &first);

    assert_eq!(pending(&fixture.1).unwrap(), vec![intent.clone()]);
    assert_eq!(
        knowledge::replication::receipt(&fixture.1).unwrap(),
        receipt
    );
    assert_eq!(audit::entry(&fixture.1, &knowledge.id).unwrap(), knowledge);
    assert_eq!(audit::entry(&fixture.1, &public.id).unwrap(), public);
    let expected_head = ClearHead {
        domain: first.clone(),
        memory_generation: intent.memory_generation,
        deletion_id: intent.id.clone(),
    };
    assert_eq!(
        clear_head(&fixture.1, &first).unwrap(),
        Some(expected_head.clone())
    );
    assert!(audit::clear_head(&fixture.1, &first).unwrap().is_none());
    assert!(!ready(&fixture.1, &first));
    assert!(!learning::ready(&fixture.1, &first));
    assert!(learning::generation(&fixture.1, &first).is_err());
    assert_eq!(
        learning::entries(&fixture.1, &first).unwrap(),
        vec![episode.clone()]
    );
    assert!(learning::recall(
        &fixture.1,
        &first,
        "cleanup_test",
        "",
        crate::storage::now(),
        &Default::default(),
    )
    .is_empty());
    assert!(recalled(&fixture.1, Audience::Global).is_empty());
    assert!(recalled(
        &fixture.1,
        Audience::Community {
            domain: first.clone()
        }
    )
    .is_empty());
    assert!(learning::ready(&fixture.1, &second));
    assert!(recalled(
        &fixture.1,
        Audience::Community {
            domain: second.clone()
        }
    )
    .contains(&other));
    let waiting = reconcile(&fixture.1, "cleanup_test", Arc::new(|| false)).unwrap_err();
    assert!(is_pending(&waiting));
    assert_eq!(
        knowledge::replication::receipt(&fixture.1).unwrap(),
        receipt
    );

    reopen(&mut fixture);
    assert_eq!(pending(&fixture.1).unwrap(), vec![intent]);
    assert!(!learning::ready(&fixture.1, &first));
    assert!(recalled(&fixture.1, Audience::Global).is_empty());
    reconcile(&fixture.1, "cleanup_test", Arc::new(|| true)).unwrap();
    assert!(pending(&fixture.1).unwrap().is_empty());
    assert!(learning::ready(&fixture.1, &first));
    assert!(learning::ready(&fixture.1, &second));
    assert_eq!(audit::generation(&fixture.1, &first).unwrap(), 1);
    assert_eq!(audit::generation(&fixture.1, &second).unwrap(), 0);
    assert_eq!(
        clear_head(&fixture.1, &first).unwrap(),
        Some(expected_head.clone())
    );
    assert_eq!(
        audit::clear_head(&fixture.1, &first).unwrap(),
        Some(expected_head)
    );
    assert!(clear_head(&fixture.1, &second).unwrap().is_none());
    assert!(audit::clear_head(&fixture.1, &second).unwrap().is_none());
    assert_eq!(read_record(&fixture.1).unwrap().salt, salt);
    assert_eq!(
        learning::entries(&fixture.1, &second).unwrap(),
        vec![other_episode]
    );
    assert_eq!(audit::entry(&fixture.1, &other.id).unwrap(), other);
    for original in [&episode, &knowledge, &public] {
        let retracted = audit::entry(&fixture.1, &original.id).unwrap();
        assert_eq!(retracted.value.status, Status::Retracted);
        assert_eq!(retracted.revision, original.revision + 1);
    }
    let receipt = knowledge::replication::receipt(&fixture.1).unwrap();
    let sealed = fixture.1.read(MEMORY_RECORD).unwrap().unwrap();
    reconcile(&fixture.1, "cleanup_test", Arc::new(|| true)).unwrap();
    assert_eq!(
        knowledge::replication::receipt(&fixture.1).unwrap(),
        receipt
    );
    let replayed = fixture.1.read(MEMORY_RECORD).unwrap().unwrap();
    assert_eq!(replayed.revision, sealed.revision);
    assert_eq!(replayed.value, sealed.value);
}

#[test]
fn completed_sql_cleanup_with_unacknowledged_intent_does_not_repeat_retraction() {
    let (mut fixture, first, _) = setup("cleanup-ack-crash");
    community(&fixture.1, &first, "ack_episode", Kind::Episode);
    let knowledge = community(&fixture.1, &first, "ack_knowledge", Kind::Knowledge);
    let intent = stage_clear(&fixture.1, &first);
    audit::apply_deletion(&fixture.1, &intent, &|| true).unwrap();
    let retracted = audit::entry(&fixture.1, &knowledge.id).unwrap();
    assert_eq!(retracted.value.status, Status::Retracted);
    let receipt = knowledge::replication::receipt(&fixture.1).unwrap();
    assert_eq!(pending(&fixture.1).unwrap(), vec![intent]);
    assert!(!learning::ready(&fixture.1, &first));

    reopen(&mut fixture);
    reconcile(&fixture.1, "cleanup_test", Arc::new(|| true)).unwrap();
    assert!(pending(&fixture.1).unwrap().is_empty());
    assert!(learning::ready(&fixture.1, &first));
    assert_eq!(audit::entry(&fixture.1, &knowledge.id).unwrap(), retracted);
    assert_eq!(
        knowledge::replication::receipt(&fixture.1).unwrap(),
        receipt
    );
    assert_eq!(audit::generation(&fixture.1, &first).unwrap(), 1);
}

#[test]
fn clearing_bili_origin_preserves_qq_contributions_in_the_shared_domain() {
    let (fixture, shared, other_domain) = setup("cleanup-origin");
    let store = &fixture.1;
    let bili = Origin::BiliRoom {
        room_id: 77,
        binding: "cleanup_bili_binding".into(),
    };
    let qq_source = message_evidence(&shared, origin(&shared), "qq");
    let bili_source = message_evidence(&shared, bili.clone(), "bili");
    let qq_episode = publish(
        store,
        draft(
            store,
            &shared,
            "qq_episode",
            Kind::Episode,
            qq_source.clone(),
        ),
    );
    let bili_episode = publish(
        store,
        draft(
            store,
            &shared,
            "bili_episode",
            Kind::Episode,
            bili_source.clone(),
        ),
    );
    let qq = publish(
        store,
        draft(store, &shared, "qq_knowledge", Kind::Knowledge, qq_source),
    );
    let bili_knowledge = publish(
        store,
        draft(
            store,
            &shared,
            "bili_knowledge",
            Kind::Knowledge,
            bili_source.clone(),
        ),
    );
    let public = public_projection(store, &shared, &bili_knowledge, "bili_public");
    let other = community(store, &other_domain, "origin_other", Kind::Episode);
    let delayed = audit::freeze(
        store,
        draft(store, &shared, "delayed_bili", Kind::Episode, bili_source),
    )
    .unwrap();
    let revision = store.read(MEMORY_RECORD).unwrap().unwrap().revision;
    clear_origin(
        store,
        &shared,
        &bili,
        revision,
        None,
        "cleanup_test",
        Arc::new(|| true),
    )
    .unwrap();

    assert!(pending(store).unwrap().is_empty());
    assert!(learning::ready(store, &shared));
    assert_eq!(
        learning::entries(store, &shared)
            .unwrap()
            .into_iter()
            .filter(|entry| entry.value.status.usable())
            .collect::<Vec<_>>(),
        vec![qq_episode.clone()]
    );
    assert_eq!(
        learning::entries(store, &other_domain).unwrap(),
        vec![other]
    );
    assert_eq!(
        learning::entry(store, &shared, &bili_episode.id)
            .unwrap()
            .unwrap()
            .value
            .status,
        Status::Retracted
    );
    assert_eq!(audit::entry(store, &qq.id).unwrap(), qq);
    assert_eq!(audit::generation(store, &shared).unwrap(), 0);
    assert_eq!(learning::generation(store, &shared).unwrap(), 1);
    for entry in [&bili_episode, &bili_knowledge, &public] {
        assert_eq!(
            audit::entry(store, &entry.id).unwrap().value.status,
            Status::Retracted
        );
    }
    let visible = recalled(
        store,
        Audience::Community {
            domain: shared.clone(),
        },
    );
    assert_eq!(visible.len(), 2);
    assert!(visible.contains(&qq));
    assert!(visible.contains(&qq_episode));
    assert!(recalled(store, Audience::Global).is_empty());
    let batch = audit::batch(store, &delayed.draft.id).unwrap();
    assert!(batch.complete());
    assert!(matches!(batch.results[0], StepResult::Rejected { .. }));
    let result = audit::commit(store, &delayed.draft.id, &delayed.draft.guard).unwrap();
    assert_eq!(result, batch);
    assert!(matches!(
        audit::entry(store, &delayed.draft.candidates[0].value.identity()),
        Err(audit::Error::NotFound)
    ));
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

#[test]
fn stale_prior_hides_only_affected_sql_entries_and_keeps_domain_ready() {
    let (fixture, domain, _) = setup("cleanup-stale-prior");
    let store = &fixture.1;
    let prior = community(store, &domain, "prior", Kind::Knowledge);
    let mut dependent = draft(
        store,
        &domain,
        "dependent",
        Kind::Episode,
        Evidence {
            id: "raw".into(),
            source: Source::Knowledge {
                entry_id: prior.id.clone(),
                revision: prior.revision,
            },
            audience: prior.value.audience.clone(),
            public_topic: false,
            observed_at: crate::storage::now(),
            occurred_at: None,
            excerpt: prior.value.text.clone(),
        },
    );
    dependent.candidates[0].value.text = "cleanup_test 来自旧知识的事件".into();
    let dependent = publish(store, dependent);
    let independent = community(store, &domain, "independent", Kind::Episode);
    assert!(learning::ready(store, &domain));
    assert!(learning::recall(
        store,
        &domain,
        "cleanup_test",
        "",
        crate::storage::now(),
        &Default::default()
    )
    .join(" ")
    .contains(&dependent.value.text));
    let mut correction = draft(
        store,
        &domain,
        "prior_update",
        Kind::Knowledge,
        runtime_evidence(&domain, "prior_update"),
    );
    correction.candidates[0].target_id = Some(prior.id.clone());
    correction.candidates[0].expected_revision = prior.revision;
    publish(store, correction);
    assert!(learning::ready(store, &domain));
    let recalled = learning::recall(
        store,
        &domain,
        "cleanup_test",
        "",
        crate::storage::now(),
        &Default::default(),
    )
    .join(" ");
    assert!(!recalled.contains(&dependent.value.text));
    assert!(recalled.contains(&independent.value.text));
}

#[test]
fn sql_replication_and_revert_preserve_sealed_identity_and_generation() {
    let (source, domain, _) = setup("cleanup-copy-source");
    let (target, target_domain, _) = setup("cleanup-copy-target");
    assert_eq!(domain, target_domain);
    let source_memory = source.1.read(MEMORY_RECORD).unwrap().unwrap();
    let target_memory = target.1.read(MEMORY_RECORD).unwrap().unwrap();
    let source_generation = learning::generation(&source.1, &domain).unwrap();
    let target_generation = learning::generation(&target.1, &domain).unwrap();
    let episode = community(&source.1, &domain, "replicated_episode", Kind::Episode);
    assert!(learning::entries(&target.1, &domain).unwrap().is_empty());
    copy_sql(&source.1, &target.1);
    assert!(learning::ready(&target.1, &domain));
    assert_eq!(
        learning::entries(&target.1, &domain).unwrap(),
        vec![episode.clone()]
    );
    assert!(learning::recall(
        &target.1,
        &domain,
        "cleanup_test",
        "",
        crate::storage::now(),
        &Default::default(),
    )
    .join(" ")
    .contains(&episode.value.text));

    let reverted = audit::revert(
        &source.1,
        &episode.change_id,
        episode.revision,
        "replicated_revert",
    )
    .unwrap();
    assert_eq!(reverted.value.status, Status::Retracted);
    copy_sql(&source.1, &target.1);
    assert!(learning::ready(&target.1, &domain));
    assert_eq!(
        learning::entries(&target.1, &domain).unwrap(),
        vec![reverted.clone()]
    );
    assert_eq!(audit::entry(&target.1, &episode.id).unwrap(), reverted);
    assert!(learning::recall(
        &target.1,
        &domain,
        "cleanup_test",
        "",
        crate::storage::now(),
        &Default::default(),
    )
    .is_empty());
    for (store, captured, generation) in [
        (&source.1, source_memory, source_generation),
        (&target.1, target_memory, target_generation),
    ] {
        let current = store.read(MEMORY_RECORD).unwrap().unwrap();
        assert_eq!(current.value, captured.value);
        assert_eq!(current.revision, captured.revision);
        assert_eq!(learning::generation(store, &domain).unwrap(), generation);
        assert!(clear_head(store, &domain).unwrap().is_none());
        assert!(audit::clear_head(store, &domain).unwrap().is_none());
    }
}
