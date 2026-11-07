use super::*;

fn document(store: &Store, text: &str) -> knowledge::DocMeta {
    knowledge::create_document(
        store,
        knowledge::DocDraft {
            title: "testgame".into(),
            filename: "testgame.md".into(),
            body: text.into(),
            scope: knowledge::Scope::all(),
            kind: knowledge::DocKind::Document,
        },
    )
    .unwrap()
}

fn comparison_guard(store: &Store) -> Guard {
    Guard {
        permission_generation: format!(
            "comparison1:{}:{}",
            "a".repeat(64),
            knowledge::replication::documents_stamp(store).unwrap()
        ),
        ..guard()
    }
}

#[test]
fn each_candidate_rechecks_document_stamp_after_the_previous_transaction() {
    let temporary = Temp::new();
    let store = temporary.open();
    let doc = document(&store, "testgame 旧资料");
    let mut batch = draft("between_steps", "testgame 第一项");
    batch.guard = comparison_guard(&store);
    batch.candidates[0].value.audience = Audience::Community {
        domain: batch.guard.domain.clone(),
    };
    batch.evidence = vec![evidence("e1", "between_steps")];
    let mut second = batch.candidates[0].clone();
    second.value.predicate = "second".into();
    second.value.text = "testgame 第二项".into();
    batch.candidates.push(second);
    let current = batch.guard.clone();
    let frozen = freeze(&store, batch).unwrap();
    let changing = Arc::clone(&store);
    storage::AFTER_STEP_TEST.with_borrow_mut(|hook| {
        *hook = Some(Box::new(move || {
            knowledge::save_document(
                &changing,
                &doc.id,
                doc.revision,
                knowledge::DocDraft {
                    title: doc.title,
                    filename: doc.filename,
                    body: "testgame 人工修改资料".into(),
                    scope: knowledge::Scope::all(),
                    kind: knowledge::DocKind::Document,
                },
            )
            .unwrap();
        }))
    });
    let committed = commit(&store, &frozen.draft.id, &current).unwrap();
    assert_eq!(
        committed.results,
        vec![
            StepResult::Applied { revision: 1 },
            StepResult::Rejected {
                reason: "authorization_changed".into()
            }
        ]
    );
    assert_eq!(list(&store, 20).unwrap().len(), 1);
    assert_eq!(list(&store, 20).unwrap()[0].value.text, "testgame 第一项");
    assert_eq!(committed.usage, frozen.usage);
}

#[test]
fn comparison_guard_rejects_malformed_or_changed_snapshots_before_admission() {
    let temporary = Temp::new();
    let store = temporary.open();
    document(&store, "testgame 当前资料");
    for token in [
        "comparison0:old".to_string(),
        "comparison1:short:short".into(),
        format!("comparison1:{}:{}:suffix", "a".repeat(64), "b".repeat(64)),
        format!("comparison1:{}:{}", "a".repeat(64), "g".repeat(64)),
        format!("comparison1:{}:{}", "a".repeat(64), "0".repeat(64)),
    ] {
        let mut held = guard();
        held.permission_generation = token;
        assert!(matches!(
            reserve_attempt(
                &store,
                &held,
                &Default::default(),
                AttemptKind::Model,
                now()
            ),
            Err(Error::Revoked)
        ));
    }
    reserve_attempt(
        &store,
        &comparison_guard(&store),
        &Default::default(),
        AttemptKind::Model,
        now(),
    )
    .unwrap();
}

#[test]
fn unapplied_actual_usage_stays_accounting_only_bounded_and_replicable() {
    let temporary = Temp::new();
    let store = temporary.open();
    document(&store, "testgame curated");
    let before = knowledge::replication::documents_stamp(&store).unwrap();
    let mut parent = draft("accounting_parent", "testgame frozen");
    parent.candidates.clear();
    let parent = freeze(&store, parent).unwrap();
    finish_usage(&store, &parent.draft.id, parent.usage.clone(), &|| true).unwrap();
    let mut child = draft("accounting_review", "testgame public pending");
    child.id = public_review_batch_id(&parent.draft.id);
    child.guard = parent.draft.guard.clone();
    child.cursor = parent.draft.cursor;
    child.captured_at = parent.draft.captured_at;
    let child = freeze(&store, child).unwrap();
    let valid = || {
        crate::notify::bot_profile::load(&store)
            .unwrap()
            .is_some_and(|meta| !meta.text_pending)
    };
    for index in 0..70 {
        let mut empty = draft(&format!("zero_{index:02}"), "unused");
        empty.guard = comparison_guard(&store);
        empty.candidates.clear();
        empty.usage.processed = 0;
        let saved = finish_unapplied(&store, empty, &valid).unwrap();
        assert!(saved.usage_complete && saved.complete());
        assert_eq!(saved.usage.model_attempts, 1);
    }
    let held = retained_batches(&store).unwrap();
    assert_eq!(held.len(), 66);
    assert!(held.iter().any(|batch| batch.draft.id == parent.draft.id));
    assert!(held.iter().any(|batch| batch.draft.id == child.draft.id));
    assert_eq!(
        knowledge::replication::documents_stamp(&store).unwrap(),
        before
    );
    assert!(list(&store, 20).unwrap().is_empty());
    validate_replica(&knowledge::open(&store).unwrap()).unwrap();
    let last = batch(&store, "lb_zero_69").unwrap();
    drop(store);
    let reopened = temporary.open();
    assert_eq!(batch(&reopened, "lb_zero_69").unwrap(), last);
    let target = Temp::new();
    let peer = target.open();
    transfer(&reopened, &peer);
    assert_eq!(batch(&peer, "lb_zero_69").unwrap(), last);
    assert!(batch(&peer, &child.draft.id).unwrap().unfinished());
    assert_eq!(retained_batches(&peer).unwrap().len(), 66);
}

#[test]
fn old_workflow_closure_preserves_applied_steps_and_actual_usage() {
    let temporary = Temp::new();
    let store = temporary.open();
    let mut old = draft("old_steps", "testgame first");
    old.candidates[0].value.audience = Audience::Community {
        domain: old.guard.domain.clone(),
    };
    old.evidence = vec![evidence("e1", "old_steps")];
    let mut second = old.candidates[0].clone();
    second.value.predicate = "second".into();
    old.candidates.push(second);
    let frozen = freeze(&store, old).unwrap();
    let changing = Arc::clone(&store);
    let id = frozen.draft.id.clone();
    let current = comparison_guard(&store);
    storage::AFTER_STEP_TEST.with_borrow_mut(|hook| {
        *hook = Some(Box::new(move || {
            close_workflow(&changing, &id, &current, &|| true).unwrap();
        }))
    });
    let result = commit(&store, &frozen.draft.id, &frozen.draft.guard).unwrap();
    assert_eq!(
        result.results,
        vec![
            StepResult::Applied { revision: 1 },
            StepResult::Rejected {
                reason: "legacy_comparison_missing".into()
            }
        ]
    );
    assert!(result.usage_complete);
    assert_eq!(result.usage, frozen.usage);
    assert_eq!(list(&store, 20).unwrap().len(), 1);
}

#[test]
fn source_leaves_deduplicate_projection_paths_without_promoting_them() {
    let temporary = Temp::new();
    let store = temporary.open();
    let first = draft("leaf_source", "testgame 已核对命题");
    let frozen = freeze(&store, first).unwrap();
    let projection = frozen.draft.evidence[0].clone();
    let raw = frozen.draft.evidence[1].clone();
    let leaves = source_leaves(&store, &[projection, raw.clone()]).unwrap();
    assert_eq!(leaves.len(), 1);
    assert_eq!(leaves[0].source_id(), raw.source_id());
    assert!(matches!(leaves[0].source, Source::Message { .. }));
    reject_source(&store, &raw.source_id()).unwrap();
    assert!(source_leaves(&store, &[raw]).is_err());
}
