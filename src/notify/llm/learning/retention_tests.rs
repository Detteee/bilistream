use super::*;
use crate::notify::test_support::TestStore;

#[test]
fn no_op_maintenance_does_not_publish_or_enter_text_pending() {
    let fixture = TestStore::new("retention-noop-publication");
    let store = &fixture.1;
    let entry = create(
        store,
        "current",
        Kind::Knowledge,
        Status::Observed,
        None,
        source("current"),
    );
    let receipt = knowledge::replication::receipt(store).unwrap();
    let profile = store
        .read(crate::notify::bot_profile::RECORD)
        .unwrap()
        .unwrap();
    let valid = || {
        crate::notify::bot_profile::load(store)
            .unwrap()
            .is_some_and(|meta| !meta.text_pending)
    };
    for _attempt in 0..3 {
        compact_guarded(store, &valid).unwrap();
    }
    assert_eq!(knowledge::replication::receipt(store).unwrap(), receipt);
    assert_eq!(
        store
            .read(crate::notify::bot_profile::RECORD)
            .unwrap()
            .unwrap()
            .revision,
        profile.revision
    );
    assert_eq!(
        read_entry(&knowledge::open(store).unwrap(), &entry.id).unwrap(),
        Some(entry)
    );
    assert!(matches!(
        compact_guarded(store, &|| false),
        Err(Error::Revoked)
    ));
}

fn source(seed: &str) -> Evidence {
    Evidence {
        id: "retention_source".into(),
        source: Source::Administrator {
            principal: "retention_test".into(),
            operation_id: seed.into(),
        },
        audience: Audience::Global,
        public_topic: true,
        observed_at: now(),
        occurred_at: None,
        excerpt: format!("retention {seed} evidence"),
    }
}

fn create(
    store: &Store,
    seed: &str,
    kind: Kind,
    status: Status,
    expires_at: Option<u64>,
    evidence: Evidence,
) -> Entry {
    let value = Value {
        kind,
        topic: "retention".into(),
        predicate: seed.into(),
        text: format!("retention {seed} fact"),
        context: String::new(),
        audience: Audience::Global,
        status,
        evidence_ids: vec![evidence.id.clone()],
        valid_from: None,
        expires_at,
    };
    update(
        store,
        &value.identity(),
        0,
        value,
        vec![evidence],
        Author::Operator,
        seed,
    )
    .unwrap()
}

fn age(tx: &Transaction<'_>, entry: &Entry, updated_at: u64) -> Result<Entry, Error> {
    let mut aged = entry.clone();
    aged.created_at = aged.created_at.min(updated_at);
    aged.updated_at = updated_at;
    let mut change = read_change(tx, &aged.change_id)?;
    change.at = updated_at;
    change.after = aged.clone();
    validate_entry(&aged)?;
    write(tx, Record::Entry(aged.clone()))?;
    write(tx, Record::Change(Box::new(change)))?;
    Ok(aged)
}

fn proposal(previous: &Entry, seed: &str) -> BatchDraft {
    let evidence = source(seed);
    let mut value = previous.value.clone();
    value.text = format!("retention {seed} revised fact");
    value.status = Status::Observed;
    value.expires_at = None;
    value.evidence_ids = vec![evidence.id.clone()];
    BatchDraft {
        id: format!("lb_{seed}"),
        usage_batch_id: None,
        captured_at: now(),
        guard: Guard {
            domain: Domain::BiliRoom { room_id: 77 },
            deletion_generation: 0,
            memory_generation: 0,
            source: Origin::BiliRoom {
                room_id: 77,
                binding: "retention_room".into(),
            },
            link_generation: 0,
            permission_generation: "retention_permission".into(),
            retirement_epoch: 0,
        },
        cursor: 1,
        evidence: vec![evidence],
        candidates: vec![Candidate {
            target_id: Some(previous.id.clone()),
            expected_revision: previous.revision,
            before: Some(previous.clone()),
            value,
        }],
        usage: Usage::default(),
    }
}

#[test]
fn compact_reclaims_old_expired_and_retracted_entries_but_keeps_active_values_and_rules() {
    let fixture = TestStore::new("retention-inactive");
    let store = &fixture.1;
    let at = now();
    let cutoff = at - BATCH_LIFETIME;
    let expired = create(
        store,
        "expired",
        Kind::Knowledge,
        Status::Observed,
        Some(cutoff),
        source("expired"),
    );
    let retracted = create(
        store,
        "retracted",
        Kind::Glossary,
        Status::Retracted,
        None,
        source("retracted"),
    );
    let active = create(
        store,
        "active",
        Kind::Knowledge,
        Status::Observed,
        Some(at + BATCH_LIFETIME),
        source("active"),
    );
    let disabled = create(
        store,
        "disabled",
        Kind::Style,
        Status::Disabled,
        None,
        source("disabled"),
    );
    let rule = create(
        store,
        "active_rule",
        Kind::AdminRule,
        Status::UserConfirmed,
        None,
        source("active_rule"),
    );
    let retracted_rule = create(
        store,
        "retracted_rule",
        Kind::AdminRule,
        Status::Retracted,
        None,
        source("retracted_rule"),
    );
    let retained = knowledge::replication::edit_with(store, |tx| {
        age(tx, &expired, cutoff)?;
        age(tx, &retracted, cutoff)?;
        let retained = [&active, &disabled, &rule, &retracted_rule]
            .into_iter()
            .map(|entry| age(tx, entry, cutoff - 1))
            .collect::<Result<Vec<_>, _>>()?;
        compact(tx, at)?;
        Ok::<_, Error>(retained)
    })
    .unwrap();
    let conn = knowledge::open(store).unwrap();
    for removed in [&expired, &retracted] {
        assert!(matches!(entry(store, &removed.id), Err(Error::NotFound)));
        let indexed: u64 = conn
            .query_row(
                "SELECT COUNT(*) FROM learning_fts WHERE entry_id=?1",
                [&removed.id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(indexed, 0);
        let preview = revert_preview(store, &removed.change_id).unwrap();
        assert_eq!(preview.change.target_id, removed.id);
        assert!(preview.current.is_none());
        assert!(!preview.can_revert);
        assert!(matches!(
            revert(
                store,
                &removed.change_id,
                removed.revision,
                "cannot_recreate"
            ),
            Err(Error::NotFound)
        ));
    }
    for preserved in retained {
        assert_eq!(entry(store, &preserved.id).unwrap(), preserved);
    }
    validate_replica(&conn).unwrap();
}

#[test]
fn compact_preserves_recent_retraction_expiration_and_recently_edited_expired_values() {
    let fixture = TestStore::new("retention-horizon");
    let store = &fixture.1;
    let at = now();
    let cutoff = at - BATCH_LIFETIME;
    let retracted = create(
        store,
        "recent_retraction",
        Kind::Knowledge,
        Status::Retracted,
        None,
        source("recent_retraction"),
    );
    let expired = create(
        store,
        "recent_expiration",
        Kind::Glossary,
        Status::Observed,
        Some(cutoff + 1),
        source("recent_expiration"),
    );
    let edited = create(
        store,
        "recent_edit",
        Kind::Style,
        Status::Observed,
        Some(cutoff - 1),
        source("recent_edit"),
    );
    let preserved = knowledge::replication::edit_with(store, |tx| {
        let preserved = vec![
            age(tx, &retracted, cutoff + 1)?,
            age(tx, &expired, cutoff - 1)?,
            age(tx, &edited, cutoff + 1)?,
        ];
        compact(tx, at)?;
        Ok::<_, Error>(preserved)
    })
    .unwrap();
    for preserved in &preserved {
        assert_eq!(entry(store, &preserved.id).unwrap(), *preserved);
    }
    knowledge::replication::edit_with(store, |tx| compact(tx, at + 1)).unwrap();
    for removed in preserved {
        assert!(matches!(entry(store, &removed.id), Err(Error::NotFound)));
    }
}

#[test]
fn unfinished_frozen_target_survives_compaction_until_its_batch_expires() {
    let fixture = TestStore::new("retention-frozen");
    let store = &fixture.1;
    let at = now();
    let previous = create(
        store,
        "pending_target",
        Kind::Knowledge,
        Status::Observed,
        Some(at - BATCH_LIFETIME - 1),
        source("pending_target"),
    );
    let frozen = freeze(store, proposal(&previous, "pending_update")).unwrap();
    let preserved = knowledge::replication::edit_with(store, |tx| {
        let aged = age(tx, &previous, at - BATCH_LIFETIME - 1)?;
        let mut held = read_batch(tx, &frozen.draft.id)?;
        held.draft.candidates[0].before = Some(aged.clone());
        write(tx, Record::Batch(held))?;
        compact(tx, at)?;
        Ok::<_, Error>(aged)
    })
    .unwrap();
    assert_eq!(entry(store, &previous.id).unwrap(), preserved);
    assert!(batch(store, &frozen.draft.id).unwrap().unfinished());

    knowledge::replication::edit_with(store, |tx| {
        compact(tx, frozen.draft.captured_at + BATCH_LIFETIME)
    })
    .unwrap();
    let expired = batch(store, &frozen.draft.id).unwrap();
    assert!(!expired.unfinished());
    assert_eq!(
        expired.results,
        vec![StepResult::Rejected {
            reason: "batch_expired".into()
        }]
    );
    assert!(matches!(entry(store, &previous.id), Err(Error::NotFound)));
}

#[test]
fn knowledge_dependency_chain_keeps_inactive_ancestors_until_dependent_audit_is_removed() {
    let fixture = TestStore::new("retention-dependencies");
    let store = &fixture.1;
    let at = now();
    let cutoff = at - BATCH_LIFETIME;
    let ancestor = create(
        store,
        "ancestor",
        Kind::Knowledge,
        Status::Observed,
        None,
        source("ancestor"),
    );
    let mut dependency = source("intermediate");
    dependency.source = Source::Knowledge {
        entry_id: ancestor.id.clone(),
        revision: ancestor.revision,
    };
    let intermediate = create(
        store,
        "intermediate",
        Kind::Knowledge,
        Status::Observed,
        None,
        dependency,
    );
    let mut dependency = source("active_root");
    dependency.source = Source::Knowledge {
        entry_id: intermediate.id.clone(),
        revision: intermediate.revision,
    };
    let root = create(
        store,
        "active_root",
        Kind::Knowledge,
        Status::Observed,
        None,
        dependency,
    );
    let ancestors = knowledge::replication::edit_with(store, |tx| {
        let mut ancestors = Vec::new();
        for entry in [&ancestor, &intermediate] {
            let mut expired = entry.clone();
            expired.value.expires_at = Some(cutoff);
            ancestors.push(age(tx, &expired, cutoff)?);
        }
        compact(tx, at)?;
        Ok::<_, Error>(ancestors)
    })
    .unwrap();
    for preserved in &ancestors {
        assert_eq!(entry(store, &preserved.id).unwrap(), *preserved);
    }
    assert_eq!(entry(store, &root.id).unwrap(), root);

    knowledge::replication::edit_with(store, |tx| {
        let mut retired = root.clone();
        retired.value.status = Status::Retracted;
        age(tx, &retired, cutoff)?;
        compact(tx, at)
    })
    .unwrap();
    assert!(matches!(entry(store, &root.id), Err(Error::NotFound)));
    for preserved in &ancestors {
        assert_eq!(entry(store, &preserved.id).unwrap(), *preserved);
    }
    let conn = knowledge::open(store).unwrap();
    assert_eq!(
        read_change(&conn, &root.change_id)
            .unwrap()
            .after
            .value
            .status,
        Status::Retracted
    );
    assert!(read_change(&conn, &intermediate.change_id).is_ok());
    validate_replica(&conn).unwrap();
    drop(conn);

    knowledge::replication::edit_with(store, |tx| {
        remove(tx, &root.change_id)?;
        remove(tx, &intermediate.change_id)?;
        compact(tx, at)
    })
    .unwrap();
    for removed in [&ancestor, &intermediate, &root] {
        assert!(matches!(entry(store, &removed.id), Err(Error::NotFound)));
    }
}

#[test]
fn stale_expected_revision_cannot_recreate_a_collected_target() {
    let fixture = TestStore::new("retention-stale-replay");
    let store = &fixture.1;
    let at = now();
    let previous = create(
        store,
        "collected_target",
        Kind::Knowledge,
        Status::Retracted,
        None,
        source("collected_target"),
    );
    let previous = knowledge::replication::edit_with(store, |tx| {
        let aged = age(tx, &previous, at - BATCH_LIFETIME - 1)?;
        compact(tx, at)?;
        Ok::<_, Error>(aged)
    })
    .unwrap();
    assert!(matches!(entry(store, &previous.id), Err(Error::NotFound)));
    let frozen = freeze(store, proposal(&previous, "late_result")).unwrap();
    let committed = commit(store, &frozen.draft.id, &frozen.draft.guard).unwrap();
    assert_eq!(
        committed.results,
        vec![StepResult::Conflict {
            current_revision: 0
        }]
    );
    assert!(matches!(entry(store, &previous.id), Err(Error::NotFound)));
    assert_eq!(
        commit(store, &frozen.draft.id, &frozen.draft.guard).unwrap(),
        committed
    );
    let mut manual = previous.value.clone();
    manual.status = Status::UserConfirmed;
    manual.evidence_ids = vec!["retention_source".into()];
    assert!(matches!(
        update(
            store,
            &previous.id,
            previous.revision,
            manual,
            vec![source("stale_manual")],
            Author::Operator,
            "stale_manual",
        ),
        Err(Error::Conflict(0)) | Err(Error::NotFound)
    ));
    assert!(matches!(entry(store, &previous.id), Err(Error::NotFound)));
}

#[test]
fn sql_episode_retention_reclaims_expired_targets_and_preserves_current_payload_without_audit() {
    let fixture = TestStore::new("retention-sql-episodes");
    let store = &fixture.1;
    let at = now();
    let cutoff = at - BATCH_LIFETIME;
    let template = create(
        store,
        "episode_template",
        Kind::Knowledge,
        Status::Observed,
        None,
        source("episode_template"),
    );
    let mut episodes = Vec::new();
    for seed in [
        "expired_episode",
        "recent_episode",
        "pending_episode",
        "live_episode",
    ] {
        let mut draft = proposal(&template, seed);
        let value = &mut draft.candidates[0].value;
        value.kind = Kind::Episode;
        value.predicate = seed.into();
        value.audience = Audience::Community {
            domain: draft.guard.domain.clone(),
        };
        value.expires_at = (seed != "live_episode").then_some(cutoff - 1);
        draft.candidates[0].target_id = None;
        draft.candidates[0].expected_revision = 0;
        draft.candidates[0].before = None;
        let frozen = freeze(store, draft).unwrap();
        let completed = commit(store, &frozen.draft.id, &frozen.draft.guard).unwrap();
        assert_eq!(completed.results, vec![StepResult::Applied { revision: 1 }]);
        episodes.push(entry(store, &frozen.draft.candidates[0].value.identity()).unwrap());
    }
    let pending = freeze(store, proposal(&episodes[2], "episode_pending")).unwrap();
    let aged = knowledge::replication::edit_with(store, |tx| {
        let aged = episodes
            .iter()
            .enumerate()
            .map(|(index, episode)| {
                age(
                    tx,
                    episode,
                    if index == 1 { cutoff + 1 } else { cutoff - 1 },
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        remove(tx, &aged[3].change_id)?;
        compact(tx, at)?;
        Ok::<_, Error>(aged)
    })
    .unwrap();
    let conn = knowledge::open(store).unwrap();
    assert!(matches!(entry(store, &aged[0].id), Err(Error::NotFound)));
    let indexed: u64 = conn
        .query_row(
            "SELECT COUNT(*) FROM learning_fts WHERE entry_id=?1",
            [&aged[0].id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(indexed, 0);
    for preserved in &aged[1..] {
        assert_eq!(entry(store, &preserved.id).unwrap(), *preserved);
    }
    assert!(matches!(
        read_change(&conn, &aged[3].change_id),
        Err(Error::HistoryPruned)
    ));
    let recalled = recall(store, "retention", &aged[3].value.audience, at, 8).unwrap();
    assert!(recalled.contains(&aged[3]));
    assert!(aged[..3].iter().all(|expired| !recalled.contains(expired)));
    assert!(batch(store, &pending.draft.id).unwrap().unfinished());
    validate_replica(&conn).unwrap();
}
