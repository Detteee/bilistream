use super::*;
use crate::notify::llm::{memory, memory_binding};
use crate::notify::test_support::TestStore;
use std::sync::Arc;

fn domain() -> Domain {
    Domain::BiliRoom { room_id: 42 }
}

fn source(store: &Store, message: &str, observed_at: u64) -> Evidence {
    Evidence {
        id: "raw".into(),
        source: Source::Message {
            origin: memory_binding::origin_for_scope(store, memory::Scope::Bilibili(42)).unwrap(),
            generation: 1,
            message_id: message.into(),
            speaker_key: Some("synthetic_member".into()),
        },
        audience: Audience::Community { domain: domain() },
        public_topic: false,
        observed_at,
        occurred_at: None,
        excerpt: "合成消息：本次活动使用夜航员称呼".into(),
    }
}

fn draft(store: &Store, seed: &str, observed_at: u64, global: bool) -> BatchDraft {
    let raw = source(store, seed, observed_at);
    let origin = memory_binding::origin_for_scope(store, memory::Scope::Bilibili(42)).unwrap();
    let mut value = Value {
        kind: Kind::Glossary,
        topic: "夜航员".into(),
        predicate: "activity_alias".into(),
        text: "夜航员用于本次活动称呼".into(),
        context: "保留本次活动限定".into(),
        audience: if global {
            Audience::Global
        } else {
            raw.audience.clone()
        },
        status: Status::Observed,
        evidence_ids: vec![raw.id.clone()],
        valid_from: None,
        expires_at: None,
    };
    let mut evidence = vec![raw];
    if global {
        let projection = Evidence {
            id: "projection".into(),
            source: Source::Projection {
                reviewed: true,
                sources: vec![evidence[0].source_id()],
                subject: value.topic.clone(),
                category: "term".into(),
                claim: hash_json(&(
                    value.kind,
                    &value.topic,
                    &value.predicate,
                    &value.text,
                    &value.context,
                )),
            },
            audience: Audience::Global,
            public_topic: true,
            observed_at,
            occurred_at: None,
            excerpt: value.text.clone(),
        };
        value.evidence_ids = vec![projection.id.clone()];
        evidence.push(projection);
    }
    BatchDraft {
        id: format!("lb_{seed}"),
        usage_batch_id: None,
        captured_at: now(),
        guard: Guard {
            domain: domain(),
            deletion_generation: generation(store, &domain()).unwrap(),
            memory_generation: memory::learning::generation(store, &domain()).unwrap(),
            source: origin,
            link_generation: 0,
            permission_generation: "readmission_test".into(),
            retirement_epoch: lifecycle::retirement_epoch(store).unwrap(),
        },
        cursor: 1,
        evidence,
        candidates: vec![Candidate {
            target_id: None,
            expected_revision: 0,
            before: None,
            value,
        }],
        usage: Usage {
            model_attempts: 1,
            ..Default::default()
        },
    }
}

fn apply(store: &Store, draft: BatchDraft) -> Batch {
    let frozen = freeze(store, draft).unwrap();
    commit(store, &frozen.draft.id, &frozen.draft.guard).unwrap()
}

fn created(store: &Store, global: bool) -> Entry {
    let batch = apply(
        store,
        draft(store, "original_message", now().saturating_sub(5), global),
    );
    assert!(matches!(
        batch.results[0],
        StepResult::Applied { revision: 1 }
    ));
    entry(store, &batch.draft.candidates[0].value.identity()).unwrap()
}

fn clear(store: &Store) -> Deletion {
    let view = memory::bilibili::view(store, 42).unwrap();
    memory::bilibili::clear(
        store,
        42,
        view["revision"].as_u64().unwrap(),
        "holder",
        Arc::new(|| true),
    )
    .unwrap();
    let head = read_clear_head(&knowledge::open(store).unwrap(), &domain())
        .unwrap()
        .unwrap();
    let Some(Record::Deletion(deletion)) =
        load(&knowledge::open(store).unwrap(), &head.deletion_id).unwrap()
    else {
        panic!("durable domain clear");
    };
    deletion
}

#[test]
fn domain_clear_allows_new_independent_message_to_relearn_same_identity() {
    for global in [false, true] {
        let fixture = TestStore::new("readmission-fresh-message");
        let store = &fixture.1;
        let before = created(store, global);
        let deletion = clear(store);
        let cleared = entry(store, &before.id).unwrap();
        assert_eq!(cleared.value.status, Status::Retracted);
        assert!(
            lifecycle::retired_in(&knowledge::open(store).unwrap(), &before.id)
                .unwrap()
                .is_none()
        );
        let batch = apply(
            store,
            draft(store, "independent_message", deletion.at + 1, global),
        );
        assert_eq!(
            batch.results,
            [StepResult::Applied {
                revision: cleared.revision + 1
            }]
        );
        let after = entry(store, &before.id).unwrap();
        assert_eq!(after.value.status, Status::Observed);
        assert_eq!(after.created_at, before.created_at);
        assert_eq!(after.value.identity(), before.id);
        assert_eq!(after.value.audience, before.value.audience);
        let once = commit(store, &batch.draft.id, &batch.draft.guard).unwrap();
        assert_eq!(once, batch);
        assert_eq!(entry(store, &before.id).unwrap(), after);
        assert_eq!(
            recall(store, "夜航员", &after.value.audience, now(), 8).unwrap(),
            [after]
        );
        validate_replica(&knowledge::open(store).unwrap()).unwrap();
    }
}

#[test]
fn source_clear_relearning_does_not_depend_on_retained_change_history() {
    let fixture = TestStore::new("readmission-pruned-history");
    let store = &fixture.1;
    let before = created(store, false);
    knowledge::replication::edit_with(store, activate_in).unwrap();
    let deletion = clear(store);
    let preview = history::clear_preview(store, "readmission_namespace").unwrap();
    history::clear_history(
        store,
        "readmission_namespace",
        &history::ClearRequest {
            operation: OperationKey {
                epoch: preview.operation_epoch,
                id: "clear_history_for_relearn".into(),
            },
            selection: history::ClearSelection::All {
                cutoff: preview.cutoff,
                clear_token: preview.clear_token,
            },
        },
        &|| true,
    )
    .unwrap();
    assert!(changes(store, 100).unwrap().is_empty());
    let batch = apply(
        store,
        draft(store, "after_history_clear", deletion.at + 1, false),
    );
    assert_eq!(
        batch.results,
        [StepResult::Applied {
            revision: before.revision + 2
        }]
    );
    assert_eq!(
        entry(store, &before.id).unwrap().value.status,
        Status::Observed
    );
}

#[test]
fn old_message_ids_and_mixed_metadata_cannot_reopen_source_cleared_identity() {
    for variant in [
        "same_id",
        "old_time",
        "metadata",
        "knowledge",
        "old_projection",
    ] {
        let fixture = TestStore::new("readmission-rejected-sources");
        let store = &fixture.1;
        let before = created(store, false);
        let deletion = clear(store);
        let mut next = draft(store, &format!("relearn_{variant}"), deletion.at + 1, false);
        match variant {
            "same_id" => {
                let Source::Message {
                    message_id,
                    generation,
                    ..
                } = &mut next.evidence[0].source
                else {
                    panic!("message");
                };
                *message_id = "original_message".into();
                *generation = 2;
            }
            "old_time" => next.evidence[0].observed_at = deletion.at,
            "metadata" => {
                let metadata = Evidence {
                    id: "metadata".into(),
                    source: Source::Stream {
                        platform: "youtube".into(),
                        stream_id: "synthetic_stream".into(),
                        title_revision: "a".repeat(64),
                    },
                    audience: Audience::Global,
                    public_topic: true,
                    observed_at: deletion.at + 1,
                    occurred_at: None,
                    excerpt: "当场标题元数据".into(),
                };
                next.candidates[0]
                    .value
                    .evidence_ids
                    .push(metadata.id.clone());
                next.evidence.push(metadata);
            }
            "knowledge" => {
                next.evidence[0].source = Source::Knowledge {
                    entry_id: before.id.clone(),
                    revision: before.revision,
                };
            }
            "old_projection" => {
                next.evidence[0].source = Source::Projection {
                    reviewed: false,
                    sources: before.value.evidence_ids.clone(),
                    subject: "夜航员".into(),
                    category: "term".into(),
                    claim: "b".repeat(64),
                };
                next.candidates[0].value.status = Status::Candidate;
            }
            _ => unreachable!(),
        }
        match freeze(store, next) {
            Ok(frozen) => {
                let result = commit(store, &frozen.draft.id, &frozen.draft.guard).unwrap();
                assert!(
                    !matches!(result.results[0], StepResult::Applied { .. }),
                    "{variant}"
                );
            }
            Err(Error::Revoked | Error::Invalid(_)) => {}
            Err(error) => panic!("unexpected {variant} error: {error}"),
        }
        assert_eq!(
            entry(store, &before.id).unwrap().value.status,
            Status::Retracted
        );
    }
}

#[test]
fn exact_retirement_and_operator_inactive_states_keep_their_original_contracts() {
    for variant in ["retired", "disabled", "manual_retracted", "source_rejected"] {
        let fixture = TestStore::new("readmission-manual-boundaries");
        let store = &fixture.1;
        let before = created(store, false);
        let at = match variant {
            "retired" => {
                knowledge::replication::edit_with(store, activate_in).unwrap();
                let preview = retirement::delete_preview(
                    store,
                    &[retirement::Target {
                        id: before.id.clone(),
                        expected_revision: before.revision,
                    }],
                )
                .unwrap();
                retirement::delete_entries(
                    store,
                    &retirement::DeleteRequest {
                        operation: OperationKey {
                            epoch: preview.operation_epoch,
                            id: "exact_retirement".into(),
                        },
                        targets: preview.targets,
                        impact_digest: preview.impact_digest,
                    },
                    &|| true,
                )
                .unwrap();
                clear(store).at
            }
            "source_rejected" => {
                reject_source(store, &before.value.evidence_ids[0]).unwrap();
                now()
            }
            _ => {
                let mut value = before.value.clone();
                value.status = if variant == "disabled" {
                    Status::Disabled
                } else {
                    Status::Retracted
                };
                update(
                    store,
                    &before.id,
                    before.revision,
                    value,
                    Vec::new(),
                    Author::Operator,
                    variant,
                )
                .unwrap();
                now()
            }
        };
        let result = apply(
            store,
            draft(store, &format!("fresh_{variant}"), at + 1, false),
        );
        let after = entry(store, &before.id).unwrap();
        if variant == "retired" {
            assert!(matches!(result.results[0], StepResult::Applied { .. }));
            assert_eq!(after.value.status, Status::Candidate);
            assert!(
                lifecycle::retired_in(&knowledge::open(store).unwrap(), &before.id)
                    .unwrap()
                    .is_some()
            );
        } else {
            assert!(
                !matches!(result.results[0], StepResult::Applied { .. }),
                "{variant}"
            );
            assert!(!after.value.status.usable(), "{variant}");
        }
    }
}

#[test]
fn frozen_preclear_batch_and_wrong_domain_cannot_reopen_a_cleared_entry() {
    let fixture = TestStore::new("readmission-old-guard");
    let store = &fixture.1;
    let before = created(store, false);
    let frozen = freeze(store, draft(store, "frozen_before_clear", now() + 1, false)).unwrap();
    let deletion = clear(store);
    let closed = commit(store, &frozen.draft.id, &frozen.draft.guard).unwrap();
    assert!(closed
        .results
        .iter()
        .all(|result| !matches!(result, StepResult::Applied { .. })));
    assert_eq!(
        entry(store, &before.id).unwrap().value.status,
        Status::Retracted
    );
    let mut wrong = draft(store, "wrong_source_origin", deletion.at + 1, false);
    let Source::Message { origin, .. } = &mut wrong.evidence[0].source else {
        panic!("message");
    };
    *origin = memory_binding::origin_for_scope(store, memory::Scope::Bilibili(43)).unwrap();
    let result = apply(store, wrong);
    assert!(!matches!(result.results[0], StepResult::Applied { .. }));
    assert_eq!(
        entry(store, &before.id).unwrap().value.status,
        Status::Retracted
    );
}

#[test]
fn same_second_source_rejection_then_domain_clear_does_not_authorize_relearning() {
    for (global, origin_clear) in [(false, false), (true, false), (false, true), (true, true)] {
        let fixture = TestStore::new("readmission-ambiguous-cause");
        let store = &fixture.1;
        let before = created(store, global);
        let at = now();
        let mut next = draft(
            store,
            &format!("fresh_ambiguous_{global}_{origin_clear}"),
            at + 1,
            global,
        );
        if origin_clear {
            apply_deletion(
                store,
                &Deletion {
                    id: "ldel_origin_same_second".into(),
                    domain: domain(),
                    memory_generation: 1,
                    at,
                    selection: DeleteSelection::Origin {
                        origin: next.guard.source.clone(),
                    },
                    previous_head: None,
                },
                &|| true,
            )
            .unwrap();
        } else {
            knowledge::replication::edit_with(store, |tx| {
                retract_sources(
                    tx,
                    BTreeSet::from([before.value.evidence_ids[0].clone()]),
                    BTreeSet::new(),
                    None,
                    at,
                )
            })
            .unwrap();
        }
        let deletion = Deletion {
            id: format!("ldel_same_second_{global}"),
            domain: domain(),
            memory_generation: 2,
            at,
            selection: DeleteSelection::Domain,
            previous_head: read_clear_head(&knowledge::open(store).unwrap(), &domain()).unwrap(),
        };
        apply_deletion(store, &deletion, &|| true).unwrap();
        let held = entry(store, &before.id).unwrap();
        assert_eq!(held.updated_at, deletion.at);
        assert_eq!(
            held.change_id,
            format!(
                "lc_{}",
                hash_json(&("source_rejected", &before.id, before.revision))
            )
        );
        next.guard.deletion_generation = generation(store, &domain()).unwrap();
        next.guard.memory_generation = deletion.memory_generation;
        let frozen = freeze(store, next).unwrap();
        let result = commit(store, &frozen.draft.id, &frozen.draft.guard).unwrap();
        assert!(!matches!(result.results[0], StepResult::Applied { .. }));
        assert_eq!(entry(store, &before.id).unwrap(), held);
    }
}

#[test]
fn legacy_readmission_time_proof_excludes_future_and_expired_denial_horizons() {
    let fixture = TestStore::new("readmission-window-boundary");
    let store = &fixture.1;
    let before = created(store, false);
    let deletion = clear(store);
    let held = entry(store, &before.id).unwrap();
    let next = draft(store, "window_boundary_fresh", deletion.at + 1, false);
    for (evaluated_at, accepted) in [
        (deletion.at, true),
        (deletion.at + BATCH_LIFETIME - 1, true),
        (deletion.at + BATCH_LIFETIME, false),
        (deletion.at + BATCH_LIFETIME + 1, false),
        (deletion.at - 1, false),
    ] {
        let result = knowledge::replication::edit_with(store, |tx| {
            after_clear(tx, &held, &next.candidates[0], &next, evaluated_at)
        })
        .unwrap();
        assert_eq!(result.is_some(), accepted, "evaluated at {evaluated_at}");
    }
}
