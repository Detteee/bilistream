use super::*;
use crate::notify::test_support::TestStore;

fn source(seed: &str) -> Evidence {
    Evidence {
        id: "source".into(),
        source: Source::Administrator {
            principal: "lifecycle_test".into(),
            operation_id: seed.into(),
        },
        audience: Audience::Global,
        public_topic: true,
        observed_at: now(),
        occurred_at: None,
        excerpt: format!("Explicit source {seed}"),
    }
}

fn value(seed: &str) -> Value {
    Value {
        kind: Kind::Knowledge,
        topic: seed.into(),
        predicate: "meaning".into(),
        text: format!("Verified explanation {seed}"),
        context: "Operator-reviewed public information".into(),
        audience: Audience::Global,
        status: Status::Observed,
        evidence_ids: vec!["source".into()],
        valid_from: None,
        expires_at: None,
    }
}

fn create(store: &Store, seed: &str) -> Entry {
    let value = value(seed);
    update(
        store,
        &value.identity(),
        0,
        value,
        vec![source(seed)],
        Author::Operator,
        seed,
    )
    .unwrap()
}

fn activate(store: &Store) -> LifecycleState {
    knowledge::replication::edit_with(store, activate_in).unwrap()
}

fn operation(store: &Store, id: &str) -> OperationKey {
    OperationKey {
        epoch: lifecycle_state(store).unwrap().unwrap().operation_epoch,
        id: id.into(),
    }
}

fn clear_request(store: &Store, id: &str) -> history::ClearRequest {
    let preview = clear_preview(store, "test_writer_namespace").unwrap();
    history::ClearRequest {
        operation: OperationKey {
            epoch: preview.operation_epoch,
            id: id.into(),
        },
        selection: history::ClearSelection::All {
            cutoff: preview.cutoff,
            clear_token: preview.clear_token,
        },
    }
}

fn delete_request(store: &Store, entry: &Entry, id: &str) -> DeleteRequest {
    let targets = vec![Target {
        id: entry.id.clone(),
        expected_revision: entry.revision,
    }];
    let preview = delete_preview(store, &targets).unwrap();
    DeleteRequest {
        operation: OperationKey {
            epoch: preview.operation_epoch,
            id: id.into(),
        },
        targets,
        impact_digest: preview.impact_digest,
    }
}

fn managed_edit(store: &Store, entry: &Entry, seed: &str) -> OperationReceipt {
    let detail = entry_detail(store, &entry.id).unwrap();
    let mut value = entry.value.clone();
    value.text = format!("Updated explanation {seed}");
    update_managed_guarded(
        store,
        &entry.id,
        entry.revision,
        value,
        detail.evidence,
        (Author::Operator, &operation(store, seed)),
        &|| true,
    )
    .unwrap()
}

#[test]
fn migration_keeps_current_content_and_canonical_usage_while_numbering_history() {
    let fixture = TestStore::new("lifecycle-migration");
    let store = &fixture.1;
    let first = create(store, "migration_first");
    let second = create(store, "migration_second");
    let mut pending = proposal(
        "canonical_usage",
        value("pending_batch"),
        web("https://example.com/pending", "test", "provider"),
        0,
    );
    pending.usage.model_attempts = 2;
    pending.usage.search_requests = 1;
    let mut batch_before = freeze(store, pending).unwrap();
    let before = records(&knowledge::open(store).unwrap(), "evidence", MAX_EVIDENCE).unwrap();
    knowledge::replication::edit_accounting_with(store, |tx| {
        write(
            tx,
            Record::Budget(vec![Attempt {
                kind: AttemptKind::Model,
                source: "physical_request".into(),
                at: now(),
            }]),
        )
    })
    .unwrap();
    let state = activate(store);
    assert_eq!(state.last_change_sequence, 2);
    assert_eq!(state.operation_epoch, 1);
    assert_eq!(entry(store, &first.id).unwrap(), first);
    assert_eq!(entry(store, &second.id).unwrap(), second);
    batch_before.draft.guard.retirement_epoch = 1;
    assert_eq!(batch(store, &batch_before.draft.id).unwrap(), batch_before);
    let conn = knowledge::open(store).unwrap();
    assert_eq!(records(&conn, "evidence", MAX_EVIDENCE).unwrap(), before);
    assert!(
        matches!(load(&conn, "budget").unwrap(), Some(Record::Budget(attempts)) if attempts.len() == 1)
    );
    validate_replica(&conn).unwrap();
    assert_eq!(activate(store), state);
    let legacy = serde_json::to_string(&Envelope {
        schema: BRIDGE_SCHEMA,
        value: Record::Lifecycle(state),
    })
    .unwrap();
    assert!(decode(&legacy).is_err());
    let mut change = read_change(&conn, &first.change_id).unwrap();
    change.sequence = 0;
    assert!(decode(
        &serde_json::to_string(&Envelope {
            schema: SCHEMA,
            value: Record::Change(Box::new(change))
        })
        .unwrap()
    )
    .is_err());
}

#[test]
fn clear_uses_preview_cutoff_preserves_later_changes_and_current_editing() {
    let fixture = TestStore::new("lifecycle-clear-cutoff");
    let store = &fixture.1;
    let original = create(store, "history_original");
    activate(store);
    let request = clear_request(store, "clear_original");
    let evidence = entry_detail(store, &original.id).unwrap().evidence;
    managed_edit(store, &original, "new_after_preview");
    let current = entry(store, &original.id).unwrap();
    let stamp_before = context_stamp(store, &Audience::Global).unwrap();
    let receipt = clear_history(store, "test_writer_namespace", &request, &|| {
        crate::notify::bot_profile::load(store)
            .unwrap()
            .is_some_and(|profile| !profile.text_pending)
    })
    .unwrap();
    assert!(matches!(
        receipt.result,
        OperationResult::HistoryCleared {
            through_sequence: Some(1),
            removed_count: 1
        }
    ));
    assert_eq!(entry(store, &original.id).unwrap(), current);
    assert_eq!(
        entry_detail(store, &original.id).unwrap().evidence,
        evidence
    );
    assert_eq!(
        context_stamp(store, &Audience::Global).unwrap(),
        stamp_before
    );
    assert!(matches!(
        revert_preview(store, &original.change_id),
        Err(Error::HistoryPruned)
    ));
    assert_eq!(
        history_page(store, &HistoryQuery::default())
            .unwrap()
            .items
            .len(),
        1
    );
    let second = clear_request(store, "clear_remaining");
    clear_history(store, "test_writer_namespace", &second, &|| true).unwrap();
    assert!(!entry_detail(store, &original.id).unwrap().change_available);
    let last_clear = lifecycle_state(store).unwrap().unwrap().last_clear;
    let mut late_preview = request.clone();
    late_preview.operation.id = "late_older_preview".into();
    clear_history(store, "test_writer_namespace", &late_preview, &|| true).unwrap();
    assert_eq!(
        lifecycle_state(store).unwrap().unwrap().last_clear,
        last_clear
    );
    managed_edit(store, &current, "edit_without_history");
    assert_eq!(
        entry(store, &original.id).unwrap().revision,
        current.revision + 1
    );
    let saved = lifecycle_state(store).unwrap();
    assert_eq!(
        clear_history(store, "test_writer_namespace", &request, &|| true).unwrap(),
        receipt
    );
    assert_eq!(lifecycle_state(store).unwrap(), saved);
    let mut changed = request;
    changed.selection = history::ClearSelection::Selected {
        changes: Vec::new(),
    };
    assert!(matches!(
        clear_history(store, "test_writer_namespace", &changed, &|| true),
        Err(Error::OperationReused)
    ));
}

#[test]
fn audit_refuses_fact_changes_and_operation_rotation_expires_old_requests() {
    let fixture = TestStore::new("lifecycle-audit-rotation");
    let store = &fixture.1;
    let original = create(store, "audit_original");
    activate(store);
    let rejected = knowledge::replication::edit_audit_with_guarded(store, &|| true, |tx| {
        let mut entry = original.clone();
        entry.value.text = "Forbidden audit rewrite".into();
        write(tx, Record::Entry(entry))
    });
    assert!(
        matches!(rejected, Err(Error::Knowledge(knowledge::Error::Sync(problem))) if problem.to_string() == "audit_content_changed")
    );
    assert_eq!(entry(store, &original.id).unwrap(), original);
    knowledge::replication::edit_audit_with_guarded(store, &|| true, |tx| {
        for index in 0..128 {
            operation_finish_in(
                tx,
                &OperationKey {
                    epoch: 1,
                    id: format!("review_{index}"),
                },
                "change_review",
                &index,
                OperationResult::Reviewed {
                    change_id: original.change_id.clone(),
                },
            )?;
        }
        Ok::<_, Error>(())
    })
    .unwrap();
    let next = history::ReviewRequest {
        operation: operation(store, "next_review"),
        change_id: original.change_id.clone(),
    };
    assert!(matches!(
        review_managed(store, &next, &|| true),
        Err(Error::OperationEpochChanged)
    ));
    assert_eq!(lifecycle_state(store).unwrap().unwrap().operation_epoch, 2);
    assert!(matches!(
        review_managed(store, &next, &|| true),
        Err(Error::OperationEpochChanged)
    ));
    assert!(matches!(
        operation_receipt(
            store,
            &OperationKey {
                epoch: 1,
                id: "review_0".into()
            }
        ),
        Err(Error::ReceiptExpired)
    ));
    assert_eq!(entry(store, &original.id).unwrap(), original);
}

#[test]
fn exact_delete_preserves_shared_sources_and_retracts_only_real_dependents() {
    let fixture = TestStore::new("lifecycle-exact-delete");
    let store = &fixture.1;
    let original_value = value("delete_original");
    let original = update(
        store,
        &original_value.identity(),
        0,
        original_value,
        vec![web("https://example.com/shared-facts", "facts", "test")],
        Author::Operator,
        "delete_original",
    )
    .unwrap();
    let mut shared = value("independent_fact");
    shared.evidence_ids = original.value.evidence_ids.clone();
    let evidence = entry_detail(store, &original.id).unwrap().evidence;
    let retained = update(
        store,
        &shared.identity(),
        0,
        shared,
        evidence,
        Author::Operator,
        "shared_fact",
    )
    .unwrap();
    let dependent = value("dependent_fact");
    let evidence = Evidence {
        source: Source::Knowledge {
            entry_id: original.id.clone(),
            revision: original.revision,
        },
        ..source("dependent")
    };
    let dependent = update(
        store,
        &dependent.identity(),
        0,
        dependent,
        vec![evidence],
        Author::Operator,
        "derived_fact",
    )
    .unwrap();
    activate(store);
    let request = delete_request(store, &original, "precise_delete");
    let preview = delete_preview(store, &request.targets).unwrap();
    assert_eq!(preview.shared_source_preserved, 1);
    assert_eq!(
        preview.dependents,
        vec![Target {
            id: dependent.id.clone(),
            expected_revision: dependent.revision
        }]
    );
    delete_entries(store, &request, &|| true).unwrap();
    assert_eq!(entry(store, &retained.id).unwrap(), retained);
    assert_eq!(
        entry(store, &dependent.id).unwrap().value.status,
        Status::Retracted
    );
    assert_eq!(
        entry(store, &original.id).unwrap().value.status,
        Status::Retracted
    );
    let conn = knowledge::open(store).unwrap();
    assert!(lifecycle::retired_in(&conn, &original.id)
        .unwrap()
        .is_some());
    assert!(lifecycle::retired_in(&conn, &dependent.id)
        .unwrap()
        .is_none());
    assert_eq!(records(&conn, "deletion", MAX_FENCES).unwrap().len(), 0);
}

fn web(url: &str, query: &str, provider: &str) -> Evidence {
    Evidence {
        source: Source::Web {
            url: url.into(),
            query: query.into(),
            provider: provider.into(),
            page: true,
        },
        ..source("web")
    }
}

fn proposal(seed: &str, value: Value, evidence: Evidence, epoch: u64) -> BatchDraft {
    BatchDraft {
        id: format!("lb_{seed}"),
        usage_batch_id: Some(format!("lb_{seed}")),
        captured_at: now(),
        cursor: 10,
        guard: Guard {
            domain: Domain::BiliRoom { room_id: 77 },
            source: Origin::BiliRoom {
                room_id: 77,
                binding: "b".repeat(64),
            },
            deletion_generation: 0,
            memory_generation: 0,
            link_generation: 0,
            permission_generation: "test_permission".into(),
            retirement_epoch: epoch,
        },
        evidence: vec![evidence],
        candidates: vec![Candidate {
            target_id: None,
            expected_revision: 0,
            before: None,
            value,
        }],
        usage: Usage::default(),
    }
}

fn commit_proposal(store: &Store, draft: BatchDraft) -> Batch {
    let frozen = freeze(store, draft).unwrap();
    commit(store, &frozen.draft.id, &frozen.draft.guard).unwrap()
}

#[test]
fn retirement_survives_body_gc_blocks_same_url_and_requires_new_source_confirmation() {
    let fixture = TestStore::new("lifecycle-retired-replay");
    let store = &fixture.1;
    let value = value("retired_web");
    let original = update(
        store,
        &value.identity(),
        0,
        value.clone(),
        vec![web(
            "https://example.com/fact#first",
            "old query",
            "engine_a",
        )],
        Author::Operator,
        "web_original",
    )
    .unwrap();
    activate(store);
    let stale = freeze(
        store,
        proposal(
            "old_flight",
            value.clone(),
            web("https://example.com/new", "fresh", "engine_a"),
            1,
        ),
    )
    .unwrap();
    delete_entries(
        store,
        &delete_request(store, &original, "retire_web"),
        &|| true,
    )
    .unwrap();
    let rejected = commit(store, &stale.draft.id, &stale.draft.guard).unwrap();
    assert!(matches!(rejected.results[0], StepResult::Rejected { .. }));
    knowledge::replication::edit_with(store, |tx| {
        remove(tx, &original.id)?;
        for change in records(tx, "change", MAX_CHANGES)? {
            if let Record::Change(change) = change {
                remove(tx, &change.id)?;
            }
        }
        compact(tx, now().saturating_add(BATCH_LIFETIME + 1))
    })
    .unwrap();
    assert!(matches!(entry(store, &original.id), Err(Error::NotFound)));
    let epoch = retirement_epoch(store).unwrap();
    let same = commit_proposal(
        store,
        proposal(
            "same_url",
            value.clone(),
            web(
                "https://EXAMPLE.com:443/fact#other",
                "different query",
                "engine_b",
            ),
            epoch,
        ),
    );
    assert!(
        matches!(&same.results[0], StepResult::Rejected { reason } if reason == "retired_source")
    );
    let fresh = commit_proposal(
        store,
        proposal(
            "new_url",
            value,
            web("https://example.com/new-fact", "new query", "engine_b"),
            epoch,
        ),
    );
    assert!(matches!(fresh.results[0], StepResult::Applied { .. }));
    let candidate = entry(store, &original.id).unwrap();
    assert_eq!(candidate.value.status, Status::Candidate);
    assert!(candidate.revision > original.revision + 1);
    assert!(
        !entry_detail(store, &candidate.id)
            .unwrap()
            .qualification
            .usable
    );
    let detail = entry_detail(store, &candidate.id).unwrap();
    let mut confirmed = candidate.value;
    confirmed.status = Status::UserConfirmed;
    update_managed_guarded(
        store,
        &candidate.id,
        candidate.revision,
        confirmed,
        detail.evidence,
        (Author::Operator, &operation(store, "confirm_new_source")),
        &|| true,
    )
    .unwrap();
    assert!(
        entry_detail(store, &candidate.id)
            .unwrap()
            .qualification
            .usable
    );
}

#[test]
fn expired_or_missing_ancestor_can_be_deleted_without_reopening_an_incomplete_cut() {
    let fixture = TestStore::new("lifecycle-incomplete-source");
    let store = &fixture.1;
    let mut original = create(store, "missing_ancestor");
    activate(store);
    knowledge::replication::edit_with(store, |tx| {
        original.value.expires_at = Some(now().saturating_sub(1));
        write(tx, Record::Entry(original.clone()))?;
        for source in &original.value.evidence_ids {
            remove(tx, source)?;
        }
        Ok::<_, Error>(())
    })
    .unwrap();
    delete_entries(
        store,
        &delete_request(store, &original, "incomplete_delete"),
        &|| true,
    )
    .unwrap();
    let conn = knowledge::open(store).unwrap();
    let retired = lifecycle::retired_in(&conn, &original.id).unwrap().unwrap();
    assert!(!retired.source_cut_complete);
    assert_eq!(retired.blocked_leaves.len(), 1);
    assert_eq!(
        entry_detail(store, &original.id)
            .unwrap()
            .qualification
            .reason,
        "retracted"
    );
    let mut new = original.value;
    assert!(matches!(
        retirement::candidate_value(&conn, &original.id, &mut new),
        Err(Error::Revoked)
    ));
}

#[test]
fn catalogue_filters_all_rows_and_keeps_cursor_across_accounting_and_audit() {
    let fixture = TestStore::new("lifecycle-catalogue");
    let store = &fixture.1;
    knowledge::replication::edit_with(store, |tx| {
        for index in 0..130 {
            let mut value = value(&format!("catalogue_{index:03}"));
            value.status = if index % 2 == 0 {
                Status::Candidate
            } else {
                Status::Disabled
            };
            let id = value.identity();
            update_in(
                tx,
                Update {
                    id: &id,
                    expected_revision: 0,
                    value,
                    evidence: vec![source(&format!("row_{index}"))],
                    author: Author::Operator,
                },
                &format!("row_{index}"),
                format!("lc_{index}"),
            )?;
        }
        Ok::<_, Error>(())
    })
    .unwrap();
    activate(store);
    let mut query = CatalogueQuery {
        statuses: vec![Status::Candidate, Status::Disabled],
        q: "catalogue_".into(),
        ..CatalogueQuery::default()
    };
    let first = catalogue(store, "writer", &query).unwrap();
    assert_eq!(first.total, 130);
    assert_eq!(first.items.len(), 25);
    knowledge::replication::edit_accounting_with(store, |tx| write(tx, Record::Budget(Vec::new())))
        .unwrap();
    clear_history(
        store,
        "test_writer_namespace",
        &clear_request(store, "catalogue_history_clear"),
        &|| true,
    )
    .unwrap();
    query.cursor = first.next_cursor;
    let second = catalogue(store, "writer", &query).unwrap();
    assert_eq!(second.total, 130);
    assert_eq!(second.catalogue_stamp, first.catalogue_stamp);
    assert!(first.items.iter().all(|left| second
        .items
        .iter()
        .all(|right| left.entry.id != right.entry.id)));
    managed_edit(store, &second.items[0].entry, "catalogue_content_change");
    assert!(matches!(
        catalogue(store, "writer", &query),
        Err(Error::CatalogueChanged)
    ));
    query.cursor = None;
    query.q = "catalogue_%".into();
    assert_eq!(catalogue(store, "writer", &query).unwrap().total, 0);
}

fn transfer(source: &Store, destination: &Store) -> std::io::Result<bool> {
    use knowledge::replication;
    let receipt = replication::receipt(source)?;
    replication::begin(destination, &receipt)?;
    let mut cursor = None;
    loop {
        let page = replication::manifest(source, &receipt, cursor.as_deref())?;
        for id in replication::stage_manifest(destination, &page)? {
            replication::stage_body(destination, &replication::body(source, &receipt, &id)?)?;
        }
        if page.complete {
            break;
        }
        cursor = page.entries.last().map(|entry| entry.meta.id.clone());
    }
    replication::apply(destination, &receipt)
}

#[test]
fn actual_replica_rejects_old_schema_missing_tombstone_and_lower_watermark() {
    let writer = TestStore::new("lifecycle-replica-writer");
    let follower = TestStore::new("lifecycle-replica-follower");
    let old = TestStore::new("lifecycle-replica-old");
    let original = create(&writer.1, "replicated_fact");
    transfer(&writer.1, &old.1).unwrap();
    activate(&writer.1);
    delete_entries(
        &writer.1,
        &delete_request(&writer.1, &original, "replica_delete"),
        &|| true,
    )
    .unwrap();
    transfer(&writer.1, &follower.1).unwrap();
    assert!(transfer(&old.1, &follower.1).is_err());
    clear_history(
        &writer.1,
        "test_writer_namespace",
        &clear_request(&writer.1, "replica_clear"),
        &|| true,
    )
    .unwrap();
    transfer(&writer.1, &follower.1).unwrap();
    let receipt = knowledge::replication::receipt(&follower.1).unwrap();
    knowledge::replication::edit_with(&writer.1, |tx| {
        remove(tx, &format!("lr_{}", hash_json(&original.id)))
    })
    .unwrap();
    assert!(transfer(&writer.1, &follower.1).is_err());
    assert_eq!(
        knowledge::replication::receipt(&follower.1).unwrap(),
        receipt
    );
}

#[test]
fn edit_and_revert_replay_receipts_survive_later_changes_and_cleared_history() {
    let fixture = TestStore::new("lifecycle-edit-replay");
    let store = &fixture.1;
    let original = create(store, "edit_replay");
    activate(store);
    let request = lifecycle::EditRequest {
        operation: operation(store, "first_edit"),
        id: original.id.clone(),
        expected_revision: original.revision,
        text: "First edited fact".into(),
        context: original.value.context.clone(),
        status: Status::UserConfirmed,
        valid_from: None,
        expires_at: None,
    };
    let first = lifecycle::edit_entry(store, &request, &|| true).unwrap();
    let edited = entry(store, &original.id).unwrap();
    let revert = history::RevertRequest {
        operation: operation(store, "revert_edit"),
        change_id: edited.change_id,
        expected_revision: edited.revision,
        fields: Vec::new(),
    };
    let reverted = revert_managed(store, &revert, &|| true).unwrap();
    clear_history(
        store,
        "test_writer_namespace",
        &clear_request(store, "clear_edit_replay"),
        &|| true,
    )
    .unwrap();
    let before_replay = entry(store, &original.id).unwrap();
    assert_eq!(
        lifecycle::edit_entry(store, &request, &|| true).unwrap(),
        first
    );
    assert_eq!(revert_managed(store, &revert, &|| true).unwrap(), reverted);
    assert_eq!(entry(store, &original.id).unwrap(), before_replay);
    let mut changed = request;
    changed.text = "Changed request under the same ID".into();
    assert!(matches!(
        lifecycle::edit_entry(store, &changed, &|| true),
        Err(Error::OperationReused)
    ));
}

#[test]
fn merge_keeps_target_identity_and_independent_sources_while_retiring_donor() {
    let fixture = TestStore::new("lifecycle-merge");
    let store = &fixture.1;
    let target = create(store, "merge_target");
    let donor = create(store, "merge_donor");
    activate(store);
    let targets = [
        Target {
            id: target.id.clone(),
            expected_revision: target.revision,
        },
        Target {
            id: donor.id.clone(),
            expected_revision: donor.revision,
        },
    ];
    let preview = delete_preview(store, &targets).unwrap();
    let request = retirement::MergeRequest {
        operation: operation(store, "merge"),
        target: targets[0].clone(),
        donors: vec![targets[1].clone()],
        impact_digest: preview.impact_digest,
        text: "Combined explicit facts".into(),
        context: target.value.context.clone(),
        evidence_ids: target
            .value
            .evidence_ids
            .iter()
            .chain(donor.value.evidence_ids.iter())
            .cloned()
            .collect(),
    };
    let receipt = retirement::merge_entries(store, &request, &|| true).unwrap();
    assert_eq!(entry(store, &target.id).unwrap().value.text, request.text);
    assert_eq!(
        entry(store, &target.id).unwrap().value.evidence_ids.len(),
        2
    );
    assert_eq!(
        entry(store, &donor.id).unwrap().value.status,
        Status::Retracted
    );
    assert!(
        lifecycle::retired_in(&knowledge::open(store).unwrap(), &donor.id)
            .unwrap()
            .is_some()
    );
    assert!(
        entry_detail(store, &target.id)
            .unwrap()
            .qualification
            .usable
    );
    assert_eq!(
        retirement::merge_entries(store, &request, &|| true).unwrap(),
        receipt
    );
}

#[test]
fn retirement_capacity_refuses_exact_delete_without_changing_facts_or_source_cleanup() {
    let fixture = TestStore::new("lifecycle-retirement-capacity");
    let store = &fixture.1;
    let original = create(store, "capacity_target");
    activate(store);
    knowledge::replication::edit_with(store, |tx| {
        for index in 0..4096 {
            write(
                tx,
                Record::Retired(RetiredEntry {
                    entry_id: format!("le_capacity_{index}"),
                    identity_digest: hash_json(&index),
                    retired_revision: 2,
                    retirement_epoch: 1,
                    retired_at: now(),
                    blocked_leaves: vec![hash_json(&("leaf", index))],
                    source_cut_complete: true,
                    reopened_revision: None,
                }),
            )?;
        }
        enforce_caps(tx)
    })
    .unwrap();
    let state = lifecycle_state(store).unwrap();
    let request = delete_request(store, &original, "cannot_retire");
    assert!(matches!(
        delete_entries(store, &request, &|| true),
        Err(Error::Capacity("retired"))
    ));
    assert_eq!(entry(store, &original.id).unwrap(), original);
    assert_eq!(lifecycle_state(store).unwrap(), state);
    assert!(matches!(
        operation_receipt(store, &request.operation),
        Err(Error::NotFound)
    ));
    reject_source(store, &original.value.evidence_ids[0]).unwrap();
    assert_eq!(
        entry(store, &original.id).unwrap().value.status,
        Status::Retracted
    );
    assert_eq!(
        records(&knowledge::open(store).unwrap(), "retired", 4097)
            .unwrap()
            .len(),
        4096
    );
}

#[test]
fn invalid_clear_token_namespace_and_selected_digest_leave_history_untouched() {
    let fixture = TestStore::new("lifecycle-clear-integrity");
    let store = &fixture.1;
    create(store, "clear_integrity");
    activate(store);
    let request = clear_request(store, "clear_integrity_request");
    assert!(clear_history(store, "different_namespace", &request, &|| true).is_err());
    let mut corrupted = request.clone();
    if let history::ClearSelection::All { clear_token, .. } = &mut corrupted.selection {
        clear_token.push('x');
    }
    assert!(clear_history(store, "test_writer_namespace", &corrupted, &|| true).is_err());
    let page = history_page(store, &HistoryQuery::default()).unwrap();
    let selected = history::ClearRequest {
        operation: operation(store, "selected_clear"),
        selection: history::ClearSelection::Selected {
            changes: vec![history::SelectedChange {
                id: page.items[0].change.id.clone(),
                digest: "0".repeat(64),
            }],
        },
    };
    assert!(clear_history(store, "test_writer_namespace", &selected, &|| true).is_err());
    assert_eq!(
        history_page(store, &HistoryQuery::default()).unwrap().total,
        1
    );
    assert_eq!(lifecycle_state(store).unwrap().unwrap().cleared_through, 0);
}
