use super::*;
use crate::notify::assistant_operations as operations;
use crate::notify::assistant_plugins::test_support::{initialized, key};

/// Install the exact predecessor representation in an isolated SQL fixture.
/// No compatibility writer exists in the production repository.
fn predecessor(store: &Store) -> PluginTransition {
    let mut conn = knowledge::open(store).unwrap();
    crate::notify::assistant_transition::predecessor::initialize_fixture(&conn).unwrap();
    let tx = conn.transaction().unwrap();
    let mut records = Vec::new();
    for kind in [
        "plugin_registry",
        "plugin_source",
        "plugin_artwork",
        "character_design",
        "design_default",
    ] {
        records.extend(records_in(&tx, kind, MAX_ROWS).unwrap());
    }
    for record in records {
        let body = serde_json::to_string(&serde_json::json!({
            "schema":3,
            "value":{"record":"plugin","data":record}
        }))
        .unwrap();
        let mut meta = storage::metadata(&record, &body);
        meta.id = format!("learning_{}", record.key());
        meta.kind = knowledge::DocKind::Learning;
        let raw = serde_json::to_string(&meta).unwrap();
        let digest = knowledge::replication::document_digest(&raw, &body);
        tx.execute(
            "INSERT INTO learning_records(id,kind,target,topic,audience,status,updated_at,bytes,meta_json,digest,body)
             VALUES (?1,?2,'','','','',?3,?4,?5,?6,?7)",
            rusqlite::params![meta.id,record.kind(),record.at(),body.len(),raw,digest,body],
        ).unwrap();
    }
    for table in [
        "plugin_registry",
        "plugin_sources",
        "plugin_artworks",
        "character_designs",
        "design_defaults",
    ] {
        tx.execute(&format!("DELETE FROM {table}"), []).unwrap();
    }
    tx.commit().unwrap();
    preview_in(&conn).unwrap()
}

#[test]
fn plugin_transition_is_explicit_preserves_receipts_and_recovers_exact_result() {
    let fixture = initialized("plugin-domain-transition");
    let operation = key(&fixture.1, "plugin_saved_settings");
    execute_guarded(
        &fixture.1,
        &WriteRequest {
            operation: operation.clone(),
            expected_revision: 1,
            command: Command::ResetImageSettings,
        },
        &|| true,
    )
    .unwrap();
    let receipt = operations::operation_receipt(&fixture.1, &operation).unwrap();
    let expected = registry(&fixture.1).unwrap();
    let plan = predecessor(&fixture.1);
    assert_eq!(plan.records.len(), 1);
    assert!(matches!(
        registry(&fixture.1),
        Err(Error::Invalid("plugin_transition_required"))
    ));

    // Opening and previewing are reads: neither converts nor hides the old data.
    let mut conn = knowledge::open(&fixture.1).unwrap();
    assert_eq!(preview_in(&conn).unwrap(), plan);
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM plugin_inventory", [], |r| r
            .get::<_, u64>(0))
            .unwrap(),
        0
    );
    let tx = conn.transaction().unwrap();
    assert!(apply_in(&tx, &plan).unwrap());
    tx.rollback().unwrap();
    assert_eq!(preview_in(&conn).unwrap(), plan);

    let tx = conn.transaction().unwrap();
    assert!(apply_in(&tx, &plan).unwrap());
    tx.commit().unwrap();
    assert_eq!(registry(&fixture.1).unwrap(), expected);
    assert_eq!(
        operations::operation_receipt(&fixture.1, &operation).unwrap(),
        receipt
    );
    let tx = conn.transaction().unwrap();
    assert!(!apply_in(&tx, &plan).unwrap());
    tx.commit().unwrap();
    assert!(preview_in(&conn).unwrap().records.is_empty());
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM learning_records WHERE kind='plugin_registry'",
            [],
            |r| r.get::<_, u64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn plugin_transition_refuses_changed_plan_and_corrupt_or_unsupported_predecessor() {
    let fixture = initialized("plugin-domain-transition-invalid");
    let plan = predecessor(&fixture.1);
    let mut conn = knowledge::open(&fixture.1).unwrap();
    let mut altered = plan.clone();
    let PluginRecord::Registry(registry) = &mut altered.records[0] else {
        panic!()
    };
    registry.revision += 1;
    let tx = conn.transaction().unwrap();
    assert!(apply_in(&tx, &altered).is_err());
    tx.rollback().unwrap();
    assert_eq!(preview_in(&conn).unwrap(), plan);

    conn.execute(
        "UPDATE learning_records SET body=json_set(body,'$.schema',2) WHERE kind='plugin_registry'",
        [],
    )
    .unwrap();
    assert!(preview_in(&conn).is_err());
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM plugin_inventory", [], |r| r
            .get::<_, u64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn domain_plugin_rows_replicate_and_accounting_cannot_mutate_them() {
    let fixture = initialized("plugin-domain-replication");
    let original = registry(&fixture.1).unwrap().unwrap();
    let receipt = knowledge::replication::receipt(&fixture.1).unwrap();
    let page = knowledge::replication::manifest(&fixture.1, &receipt, None).unwrap();
    assert!(page
        .entries
        .iter()
        .any(|entry| entry.meta.kind == knowledge::DocKind::Plugin));
    assert!(page
        .entries
        .iter()
        .all(|entry| !entry.meta.id.starts_with("learning_plugin")));
    let mut changed = original.clone();
    changed.revision += 1;
    let result: Result<(), Error> =
        knowledge::replication::edit_accounting_with(&fixture.1, |tx| {
            save_in(tx, PluginRecord::Registry(changed.clone()))
        });
    assert!(result.is_err());
    let result: Result<(), Error> =
        knowledge::replication::edit_audit_with_guarded(&fixture.1, &|| true, |tx| {
            save_in(tx, PluginRecord::Registry(changed))
        });
    assert!(result.is_err());
    assert_eq!(registry(&fixture.1).unwrap(), Some(original));

    let destination = crate::notify::test_support::TestStore::new("plugin-domain-replica");
    crate::notify::assistant_plugins::test_support::transfer(&fixture.1, &destination.1).unwrap();
    assert_eq!(
        registry(&fixture.1).unwrap(),
        registry(&destination.1).unwrap()
    );
}
