use super::*;
use crate::notify::test_support::TestStore;

/// Encode only the installed predecessor fixture; runtime writers never emit
/// this envelope. The document and publication root bytes are unchanged.
pub(crate) fn predecessor(store: &Store) -> (String, String, RootOrigin) {
    let source = super::super::tests::source(store, "transition_source");
    let id = super::super::tests::publish(
        store,
        super::super::tests::request(store, &source, "transition_publish"),
    );
    let document = super::super::super::get_document(store, &id).unwrap();
    let document = super::super::super::save_document(
        store,
        &id,
        document.meta.revision,
        DocDraft {
            title: document.meta.title,
            filename: document.meta.filename,
            body: format!("人工资料保持 🐷\r\n{}", document.body),
            scope: document.meta.scope,
            kind: DocKind::Document,
        },
    )
    .unwrap();
    let body = super::super::super::get_document(store, &id).unwrap().body;
    let mut conn = super::super::super::open(store).unwrap();
    crate::notify::assistant_transition::predecessor::initialize_fixture(&conn).unwrap();
    let tx = conn.transaction().unwrap();
    let mut publication = get_in(&tx, &id).unwrap().unwrap();
    let Origin::Local { entries, root } = &mut publication.blocks[0].origin else {
        panic!()
    };
    entries[0].id = "le_predecessor_source".into();
    let root = root.clone();
    let envelope = serde_json::to_string(&serde_json::json!({"schema":3,"value":{"record":"document_publication","data":publication}})).unwrap();
    let meta = super::super::super::DocMeta {
        id: format!("learning_{}", lineage::record_id(&id)),
        title: String::new(),
        filename: String::new(),
        created_at: publication.metadata_revision,
        updated_at: publication.metadata_revision,
        bytes: envelope.len() as u64,
        chunk_count: 0,
        scope: Scope::local_ids(vec![]),
        source_pack: String::new(),
        source_path: String::new(),
        pack_version: String::new(),
        kind: DocKind::Learning,
        revision: publication.metadata_revision,
        publication: None,
    };
    let raw = serde_json::to_string(&meta).unwrap();
    let digest = super::super::super::replication::document_digest(&raw, &envelope);
    tx.execute("INSERT INTO learning_records(id,kind,target,topic,audience,status,updated_at,bytes,meta_json,digest,body) VALUES(?1,'document_publication',?2,'','','',?3,?4,?5,?6,?7)", params![meta.id,id,meta.updated_at,envelope.len(),raw,digest,envelope]).unwrap();
    tx.execute("DELETE FROM document_publications", []).unwrap();
    tx.execute("DELETE FROM learned_items", []).unwrap();
    let receipt = super::super::super::replication::refresh_receipt(&tx).unwrap();
    tx.commit().unwrap();
    crate::notify::bot_profile::publish_text(store, &receipt).unwrap();
    assert_eq!(document.id, id);
    (id, body, root)
}

#[test]
fn conversion_preserves_authored_bytes_and_permanently_denies_local_roots() {
    let fixture = TestStore::new("publication-reset");
    let (id, body, root) = predecessor(&fixture.1);
    let mut conn = super::super::super::open(&fixture.1).unwrap();
    let plan = preview_in(&conn, 10).unwrap();
    assert_eq!(plan.denied_roots, vec![root.clone()]);
    let tx = conn.transaction().unwrap();
    assert!(apply_in(&tx, &plan).unwrap());
    tx.rollback().unwrap();
    assert!(!root_denied_in(&conn, &root).unwrap());
    assert_eq!(preview_in(&conn, 10).unwrap(), plan);
    let tx = conn.transaction().unwrap();
    assert!(apply_in(&tx, &plan).unwrap());
    tx.commit().unwrap();
    let tx = conn.transaction().unwrap();
    assert!(!apply_in(&tx, &plan).unwrap());
    tx.commit().unwrap();
    let document = super::super::super::get_document(&fixture.1, &id).unwrap();
    assert_eq!(document.body, body);
    let publication = get_in(&conn, &id).unwrap().unwrap();
    let (usable, _) = lineage::mask(&fixture.1, &conn, &document.meta, &body, false).unwrap();
    assert!(usable.contains("人工资料保持 🐷"));
    assert!(!usable.contains("小猪指代"));
    assert_eq!(
        lineage::document_view(&fixture.1, &id).unwrap().unwrap()["blocks"][0]
            ["unavailable_reason"],
        "learning_reset"
    );
    let mut returned = publication.blocks[0].clone();
    returned.origin = Origin::PublishedSnapshot {
        roots: vec![root.clone()],
    };
    assert!(!lineage::block_current(&fixture.1, &conn, &returned, 11).unwrap());
    let tx = conn.transaction().unwrap();
    remove_in(&tx, &id).unwrap();
    assert!(root_denied_in(&tx, &root).unwrap());
    assert!(!lineage::block_current(&fixture.1, &tx, &returned, 11).unwrap());
    tx.rollback().unwrap();
}

#[test]
fn root_denial_replication_is_immutable_and_cannot_disappear() {
    let mut conn = Connection::open_in_memory().unwrap();
    initialize(&conn).unwrap();
    conn.execute_batch("CREATE TABLE knowledge_staging(id TEXT PRIMARY KEY)")
        .unwrap();
    let record = storage::Record::RootDenied {
        root: RootOrigin {
            publisher: "a".repeat(32),
            publication_reference: "document__block".into(),
            source_text_sha256: "b".repeat(64),
        },
        reason: "learning_reset".into(),
        at: 10,
    };
    let body = serde_json::to_string(&record).unwrap();
    let meta = storage::metadata(&record, &body);
    let raw = serde_json::to_string(&meta).unwrap();
    let digest = super::super::super::replication::document_digest(&raw, &body);
    let tx = conn.transaction().unwrap();
    restore_in(&tx, &meta, &body, &digest).unwrap();
    tx.commit().unwrap();
    let tx = conn.transaction().unwrap();
    assert!(retain_staged_in(&tx).is_err());
    tx.execute("INSERT INTO knowledge_staging(id) VALUES(?1)", [&meta.id])
        .unwrap();
    retain_staged_in(&tx).unwrap();
    restore_in(&tx, &meta, &body, &digest).unwrap();
    let storage::Record::RootDenied { root, reason, .. } = record else {
        panic!()
    };
    let changed = storage::Record::RootDenied {
        root,
        reason,
        at: 11,
    };
    let changed_body = serde_json::to_string(&changed).unwrap();
    let changed_meta = storage::metadata(&changed, &changed_body);
    let changed_raw = serde_json::to_string(&changed_meta).unwrap();
    let changed_digest =
        super::super::super::replication::document_digest(&changed_raw, &changed_body);
    assert!(restore_in(&tx, &changed_meta, &changed_body, &changed_digest).is_err());
    validate_inventory_in(&tx).unwrap();
}
