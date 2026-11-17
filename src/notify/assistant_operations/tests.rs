use super::*;
use rusqlite::params;

fn operation(id: &str) -> OperationKey {
    OperationKey {
        epoch: 1,
        id: id.into(),
    }
}

fn reviewed(id: &str) -> OperationResult {
    OperationResult::Reviewed {
        change_id: id.into(),
    }
}

#[test]
fn receipts_are_atomic_replayable_and_do_not_require_learning_tables() {
    let mut conn = Connection::open_in_memory().unwrap();
    initialize(&conn).unwrap();
    assert_eq!(epoch_in(&conn).unwrap(), 0);
    let tx = conn.transaction().unwrap();
    initialize_in(&tx, &"a".repeat(32)).unwrap();
    tx.commit().unwrap();
    let before = state_in(&conn).unwrap();
    let key = operation("save");
    let tx = conn.transaction().unwrap();
    assert!(operation_begin_in(&tx, &key, "save_rule", &"first")
        .unwrap()
        .is_none());
    let original =
        operation_finish_in(&tx, &key, "save_rule", &"first", reviewed("rule_1")).unwrap();
    tx.rollback().unwrap();
    assert!(storage::receipt_in(&conn, &key).unwrap().is_none());

    let tx = conn.transaction().unwrap();
    let saved = operation_finish_in(&tx, &key, "save_rule", &"first", reviewed("rule_1")).unwrap();
    tx.commit().unwrap();
    assert_eq!(saved.result, original.result);
    assert_eq!(
        operation_begin_in(&conn, &key, "save_rule", &"first").unwrap(),
        Some(saved)
    );
    assert!(matches!(
        operation_begin_in(&conn, &key, "save_rule", &"different"),
        Err(Error::OperationReused)
    ));
    assert_eq!(state_in(&conn).unwrap(), before);
    assert!(!conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='learning_records')",
            [],
            |r| r.get::<_, bool>(0)
        )
        .unwrap());
}

#[test]
fn replica_rejects_missing_or_changed_receipts_until_epoch_advances() {
    let mut conn = Connection::open_in_memory().unwrap();
    initialize(&conn).unwrap();
    let tx = conn.transaction().unwrap();
    initialize_in(&tx, &"b".repeat(32)).unwrap();
    operation_finish_in(
        &tx,
        &operation("kept"),
        "save_rule",
        &"payload",
        reviewed("rule_1"),
    )
    .unwrap();
    tx.commit().unwrap();
    let before = baseline_in(&conn, false).unwrap();
    let tx = conn.transaction().unwrap();
    tx.execute("DELETE FROM assistant_operation_receipts", [])
        .unwrap();
    assert!(validate_transition_in(&tx, &before).is_err());
    tx.rollback().unwrap();
    let tx = conn.transaction().unwrap();
    tx.execute("DELETE FROM assistant_operation_receipts", [])
        .unwrap();
    let mut state = state_in(&tx).unwrap().unwrap();
    state.epoch += 1;
    state.revision += 1;
    storage::write(&tx, Record::State(state)).unwrap();
    validate_transition_in(&tx, &before).unwrap();
    tx.commit().unwrap();
}

#[test]
fn transition_preserves_exact_receipt_and_epoch_without_learning_writeback() {
    let fixture = crate::notify::test_support::TestStore::new("operation-domain-transition");
    let key = operation("retained");
    let saved = knowledge::replication::edit_with(&fixture.1, |tx| {
        operation_finish_in(tx, &key, "save_rule", &"payload", reviewed("rule_1"))
    })
    .unwrap();
    let mut conn = knowledge::open(&fixture.1).unwrap();
    crate::notify::assistant_transition::predecessor::initialize_fixture(&conn).unwrap();
    let state = state_in(&conn).unwrap().unwrap();
    let lifecycle = serde_json::to_string(
        &serde_json::json!({"schema":3,"value":{"record":"lifecycle","data":{
            "operation_epoch":state.epoch,"publication_origin_id":state.origin_id
        }}}),
    )
    .unwrap();
    let mut lifecycle_meta = storage::metadata(&Record::State(state), &lifecycle);
    lifecycle_meta.id = "learning_lifecycle".into();
    lifecycle_meta.kind = knowledge::DocKind::Learning;
    let lifecycle_raw = encode(&lifecycle_meta).unwrap();
    let lifecycle_digest = knowledge::replication::document_digest(&lifecycle_raw, &lifecycle);
    conn.execute("INSERT INTO learning_records(id,kind,target,topic,audience,status,updated_at,bytes,meta_json,digest,body) VALUES('learning_lifecycle','lifecycle','','','','',1,?1,?2,?3,?4)",params![lifecycle.len(),lifecycle_raw,lifecycle_digest,lifecycle]).unwrap();
    let tx = conn.transaction().unwrap();
    let body = serde_json::to_string(
        &serde_json::json!({"schema":3,"value":{"record":"operation","data":saved}}),
    )
    .unwrap();
    let mut meta = storage::metadata(&Record::Receipt(saved.clone()), &body);
    meta.id = format!(
        "learning_lo_{}",
        hash_json(&(saved.epoch, &saved.operation_id))
    );
    meta.kind = knowledge::DocKind::Learning;
    let raw = encode(&meta).unwrap();
    let digest = knowledge::replication::document_digest(&raw, &body);
    tx.execute("INSERT INTO learning_records(id,kind,target,topic,audience,status,updated_at,bytes,meta_json,digest,body)
        VALUES(?1,'operation','','','','',?2,?3,?4,?5,?6)",params![meta.id,saved.at,body.len(),raw,digest,body]).unwrap();
    tx.execute("DELETE FROM assistant_operation_receipts", [])
        .unwrap();
    tx.execute("DELETE FROM assistant_operation_state", [])
        .unwrap();
    tx.commit().unwrap();
    let plan = preview_transition_in(&conn).unwrap();
    assert_eq!(plan.receipts, vec![saved.clone()]);
    assert_eq!(epoch_in(&conn).unwrap(), 0);
    let tx = conn.transaction().unwrap();
    assert!(apply_transition_in(&tx, &plan).unwrap());
    tx.rollback().unwrap();
    assert_eq!(preview_transition_in(&conn).unwrap(), plan);
    let tx = conn.transaction().unwrap();
    assert!(apply_transition_in(&tx, &plan).unwrap());
    tx.commit().unwrap();
    assert_eq!(operation_receipt(&fixture.1, &key).unwrap(), saved);
    assert_eq!(epoch_in(&conn).unwrap(), 1);
    let tx = conn.transaction().unwrap();
    assert!(!apply_transition_in(&tx, &plan).unwrap());
    tx.commit().unwrap();
    assert_eq!(
        conn.query_row(
            "SELECT body FROM learning_records WHERE kind='lifecycle'",
            [],
            |r| r.get::<_, String>(0)
        )
        .unwrap(),
        lifecycle
    );
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM learning_records WHERE kind='operation'",
            [],
            |r| r.get::<_, u64>(0)
        )
        .unwrap(),
        0
    );
}
