use super::*;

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
