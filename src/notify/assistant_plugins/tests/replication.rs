use super::*;

#[test]
fn actual_replica_apply_rejects_pre_plugin_marker_and_foreign_origin() {
    let original = TestStore::new("plugin-actual-copy-origin");
    bot_profile::activate_lifecycle(&original.1, &|| true).unwrap();
    let stale = TestStore::new("plugin-actual-copy-stale");
    transfer(&original.1, &stale.1).unwrap();
    let request = WriteRequest {
        operation: key(&original.1, "activate_plugins_after_snapshot"),
        expected_revision: 0,
        command: Command::Initialize {
            expected_config_revision: store::load_config(&original.1).unwrap().1.unwrap_or(0),
        },
    };
    execute_guarded(&original.1, &request, &|| true).unwrap();
    let current = TestStore::new("plugin-actual-copy-current");
    transfer(&original.1, &current.1).unwrap();
    let preserved = registry(&current.1).unwrap();
    assert!(transfer(&stale.1, &current.1).is_err());
    assert_eq!(registry(&current.1).unwrap(), preserved);
    assert!(
        learning::lifecycle_state(&current.1)
            .unwrap()
            .unwrap()
            .plugins_initialized
    );
    let foreign = initialized("plugin-actual-copy-foreign");
    assert!(transfer(&foreign.1, &current.1).is_err());
    assert_eq!(registry(&current.1).unwrap(), preserved);
    assert_eq!(
        learning::lifecycle_state(&current.1)
            .unwrap()
            .unwrap()
            .publication_origin_id,
        learning::lifecycle_state(&original.1)
            .unwrap()
            .unwrap()
            .publication_origin_id
    );
}

#[test]
fn original_sticker_import_receipt_replicates_exact_identity_without_local_gallery() {
    let source = initialized("plugin-import-copy-source");
    install_character(&source.1);
    set_plugin_enabled(&source.1, "enable_import_source", true);
    let artwork = artwork_fixture(&source.1, 1).remove(0);
    let plugin_registry = registry(&source.1).unwrap().unwrap();
    let identity = crate::notify::stickers::plugin::ImportIdentity {
        plugin_id: "test-characters".into(),
        plugin_generation: plugin_registry.plugins["test-characters"].generation,
        artwork_id: artwork.id.clone(),
        source_id: artwork.source_id.clone(),
        work_id: artwork.work_id.clone(),
        content_digest: artwork.content_digest.clone(),
        pack_id: "local".into(),
        category: "legacy".into(),
        name: "导入原图".into(),
        tags: vec!["开心".into()],
        sha256: "d".repeat(64),
    };
    let operation = key(&source.1, "replicated_image_import");
    let receipt = execute_guarded(
        &source.1,
        &WriteRequest {
            operation: operation.clone(),
            expected_revision: 0,
            command: Command::ImportSticker {
                artwork: Box::new(artwork),
                import: identity.clone(),
            },
        },
        &|| true,
    )
    .unwrap();
    let saved_work = saved_artwork(&source.1, &identity.artwork_id);
    let mut appearance = design("replicated-design", Some("test-characters"));
    appearance.reference_bindings.push(DesignReference {
        id: "saved-work".into(),
        source: DesignReferenceSource::Artwork {
            artwork_id: saved_work.id.clone(),
            expected_revision: saved_work.revision,
        },
        purpose: ReferencePurpose::Identity,
        enabled: true,
    });
    execute(
        &source.1,
        "save_replicated_design",
        0,
        Command::SaveDesign {
            design: Box::new(appearance.clone()),
        },
    );
    execute(
        &source.1,
        "set_replicated_default",
        0,
        Command::DefaultDesign {
            character_id: appearance.character_id.clone(),
            design_id: Some(appearance.id.clone()),
        },
    );
    let saved_appearance = saved_design(&source.1, &appearance.id);
    let designs_query = Query::Designs {
        character_id: appearance.character_id.clone(),
        offset: 0,
        limit: None,
    };
    let saved_default = read(&source.1, &designs_query).unwrap()["default"].clone();
    assert_eq!(saved_default["design_id"], appearance.id);
    let mut destination = TestStore::new("plugin-import-copy-destination");
    transfer(&source.1, &destination.1).unwrap();
    assert_eq!(saved_artwork(&destination.1, &saved_work.id), saved_work);
    assert_eq!(
        saved_design(&destination.1, &appearance.id),
        saved_appearance
    );
    assert_eq!(
        read(&destination.1, &designs_query).unwrap()["default"],
        saved_default
    );

    // Keep TestStore's cleanup owner alive while fully closing the copied Store.
    let copied = std::mem::replace(&mut destination.1, std::sync::Arc::clone(&source.1));
    assert_eq!(std::sync::Arc::strong_count(&copied), 1);
    drop(copied);
    destination.1 = crate::storage::Store::open(
        destination.0.join("data"),
        destination.0.join("keys/master.key"),
    )
    .unwrap();
    assert_eq!(saved_artwork(&destination.1, &saved_work.id), saved_work);
    assert_eq!(
        saved_design(&destination.1, &appearance.id),
        saved_appearance
    );
    assert_eq!(
        read(&destination.1, &designs_query).unwrap()["default"],
        saved_default
    );
    assert_eq!(
        knowledge::replication::receipt(&destination.1).unwrap(),
        knowledge::replication::receipt(&source.1).unwrap()
    );
    assert_eq!(
        registry(&source.1).unwrap(),
        registry(&destination.1).unwrap()
    );
    let query = Query::Plugin {
        plugin_id: "test-characters".into(),
    };
    let original_plugin = read(&source.1, &query).unwrap();
    let replicated_plugin = read(&destination.1, &query).unwrap();
    for field in ["plugin", "characters", "source"] {
        assert_eq!(original_plugin[field], replicated_plugin[field], "{field}");
    }
    assert_eq!(
        profiles::lookup(&source.1, "test.cat")
            .unwrap()
            .unwrap()
            .profile,
        profiles::lookup(&destination.1, "test.cat")
            .unwrap()
            .unwrap()
            .profile
    );
    assert_eq!(bot_profile::active_schema(&destination.1).unwrap(), 7);
    let restored = learning::operation_receipt(&destination.1, &operation).unwrap();
    assert_eq!(restored, receipt);
    let learning::OperationResult::PluginChanged {
        import: Some(import),
        ..
    } = restored.result
    else {
        panic!("original receipt carries source and destination identity");
    };
    assert_eq!(import.identity, identity);
    assert_eq!(import.artwork_generation, 1);
    assert!(crate::notify::stickers::library(&destination.1)
        .unwrap()
        .items
        .is_empty());
    assert!(!destination
        .1
        .data_dir()
        .join("assistant-plugin-catalogues")
        .exists());
    let conn = knowledge::open(&destination.1).unwrap();
    let before = learning::lifecycle_baseline(&conn).unwrap();
    conn.execute(
        "DELETE FROM learning_records WHERE kind='plugin_registry'",
        [],
    )
    .unwrap();
    assert!(validate_inventory_in(&conn).is_err());
    assert!(learning::validate_lifecycle_transition(&conn, &before).is_err());
}
