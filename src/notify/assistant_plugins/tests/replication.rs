use super::*;
use crate::notify::assistant_operations as operations;

#[test]
fn actual_replica_apply_rejects_old_registry_and_foreign_origin() {
    let original = TestStore::new("plugin-actual-copy-origin");
    let stale = TestStore::new("plugin-actual-copy-stale");
    transfer(&original.1, &stale.1).unwrap();
    let request = WriteRequest {
        operation: key(&original.1, "change_plugins_after_snapshot"),
        expected_revision: 1,
        command: Command::ResetImageSettings,
    };
    execute_guarded(&original.1, &request, &|| true).unwrap();
    let current = TestStore::new("plugin-actual-copy-current");
    transfer(&original.1, &current.1).unwrap();
    let preserved = registry(&current.1).unwrap();
    assert!(transfer(&stale.1, &current.1).is_err());
    assert_eq!(registry(&current.1).unwrap(), preserved);
    assert!(registry(&current.1).unwrap().is_some());
    let foreign = initialized("plugin-actual-copy-foreign");
    assert!(transfer(&foreign.1, &current.1).is_err());
    assert_eq!(registry(&current.1).unwrap(), preserved);
    assert_eq!(
        operations::state_in(&knowledge::open(&current.1).unwrap())
            .unwrap()
            .unwrap()
            .origin_id,
        operations::state_in(&knowledge::open(&original.1).unwrap())
            .unwrap()
            .unwrap()
            .origin_id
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
    assert_eq!(
        bot_profile::active_schema(&destination.1).unwrap(),
        bot_profile::SUPPORTED_SCHEMA
    );
    let restored = operations::operation_receipt(&destination.1, &operation).unwrap();
    assert_eq!(restored, receipt);
    let operations::OperationResult::PluginChanged {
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
    conn.execute("DELETE FROM plugin_registry", []).unwrap();
    assert!(validate_inventory_in(&conn).is_err());
}

#[test]
fn replica_baseline_rejects_registry_rollback_rewrite_and_disappearance() {
    let fixture = initialized("plugin-replica-registry-guard");
    execute(
        &fixture.1,
        "reset_image_before_copy",
        1,
        Command::ResetImageSettings,
    );
    let mut conn = knowledge::open(&fixture.1).unwrap();
    let baseline = baseline_in(&conn, false).unwrap();
    let original = registry_in(&conn).unwrap().unwrap();
    for change in [
        "rewrite",
        "rollback",
        "generation",
        "nested_revision",
        "remove",
    ] {
        let transaction = conn.transaction().unwrap();
        let mut changed = original.clone();
        match change {
            "rewrite" => changed
                .plugins
                .get_mut(IMAGE_PLUGIN)
                .unwrap()
                .name
                .push('新'),
            "rollback" => changed.revision -= 1,
            "generation" => {
                changed.revision += 1;
                let plugin = changed.plugins.get_mut(IMAGE_PLUGIN).unwrap();
                plugin.revision += 1;
                plugin.name.push('新');
            }
            "nested_revision" => {
                changed.revision += 1;
                let plugin = changed.plugins.get_mut(IMAGE_PLUGIN).unwrap();
                plugin.revision -= 1;
                plugin.generation -= 1;
            }
            "remove" => {
                transaction
                    .execute("DELETE FROM plugin_registry", [])
                    .unwrap();
            }
            _ => unreachable!(),
        }
        if change != "remove" {
            save_in(&transaction, PluginRecord::Registry(changed)).unwrap();
        }
        if change == "remove" {
            assert!(validate_inventory_in(&transaction).is_err());
        } else {
            validate_inventory_in(&transaction).unwrap();
        }
        assert!(
            validate_transition_in(&transaction, &baseline).is_err(),
            "{change}"
        );
        transaction.rollback().unwrap();
    }
    assert_eq!(registry_in(&conn).unwrap(), Some(original));
}

#[test]
fn replica_baseline_keeps_deleted_artwork_and_design_tombstones() {
    let fixture = initialized("plugin-replica-tombstones");
    install_character(&fixture.1);
    let artwork = artwork_fixture(&fixture.1, 1).remove(0);
    execute(
        &fixture.1,
        "save_tombstone_artwork",
        0,
        Command::SaveArtwork {
            artwork: Box::new(artwork.clone()),
        },
    );
    execute(
        &fixture.1,
        "delete_tombstone_artwork",
        1,
        Command::DeleteArtwork {
            id: artwork.id.clone(),
        },
    );
    let appearance = design("replica-tombstone", None);
    execute(
        &fixture.1,
        "save_tombstone_design",
        0,
        Command::SaveDesign {
            design: Box::new(appearance.clone()),
        },
    );
    execute(
        &fixture.1,
        "delete_tombstone_design",
        1,
        Command::DeleteDesign {
            id: appearance.id.clone(),
        },
    );
    let mut conn = knowledge::open(&fixture.1).unwrap();
    let baseline = baseline_in(&conn, false).unwrap();
    for (table, key) in [
        ("plugin_artworks", artwork_key(&artwork.id)),
        ("character_designs", design_key(&appearance.id)),
    ] {
        for change in ["remove", "resurrect"] {
            let transaction = conn.transaction().unwrap();
            let mut record = record_in(&transaction, &key).unwrap().unwrap();
            if change == "remove" {
                transaction
                    .execute(
                        &format!("DELETE FROM {table} WHERE id=?1"),
                        [format!("plugin_{key}")],
                    )
                    .unwrap();
            } else {
                match &mut record {
                    PluginRecord::Artwork(artwork) => {
                        artwork.revision += 1;
                        artwork.generation += 1;
                        artwork.deleted = false;
                    }
                    PluginRecord::Design(design) => {
                        design.revision += 1;
                        design.generation += 1;
                        design.deleted = false;
                    }
                    _ => unreachable!(),
                }
                save_in(&transaction, record).unwrap();
            }
            validate_inventory_in(&transaction).unwrap();
            assert!(
                validate_transition_in(&transaction, &baseline).is_err(),
                "{table}:{change}"
            );
            transaction.rollback().unwrap();
        }
    }
}

#[test]
fn replica_baseline_allows_reviewed_package_replacement_and_keep_uninstall() {
    let fixture = initialized("plugin-replica-source-replacement");
    install_character(&fixture.1);
    let artwork = artwork_fixture(&fixture.1, 1).remove(0);
    execute(
        &fixture.1,
        "save_retained_artwork",
        0,
        Command::SaveArtwork {
            artwork: Box::new(artwork.clone()),
        },
    );
    let appearance = design("replica-retained", Some("test-characters"));
    execute(
        &fixture.1,
        "save_retained_design",
        0,
        Command::SaveDesign {
            design: Box::new(appearance.clone()),
        },
    );
    let mut conn = knowledge::open(&fixture.1).unwrap();
    let baseline = baseline_in(&conn, false).unwrap();
    let transaction = conn.transaction().unwrap();
    let mut source = source_in(&transaction, "test-characters", "test.cat")
        .unwrap()
        .unwrap();
    source.revision += 1;
    source.profile.as_mut().unwrap().description = "未随插件更新的来源改写".into();
    source.digest = operations::hash_json(source.profile.as_ref().unwrap());
    save_in(&transaction, PluginRecord::Source(source)).unwrap();
    validate_inventory_in(&transaction).unwrap();
    assert!(validate_transition_in(&transaction, &baseline).is_err());
    transaction.rollback().unwrap();

    let mut next = package();
    next.digest = "b".repeat(64);
    next.manifest.version = "2.0".into();
    next.profiles[0].id = "test.other".into();
    next.source.character_mappings[0].character_id = "test.other".into();
    execute(
        &fixture.1,
        "replace_plugin_sources",
        registry(&fixture.1).unwrap().unwrap().revision,
        Command::Install {
            package: Box::new(next),
        },
    );
    validate_transition_in(&conn, &baseline).unwrap();
    assert!(source_in(&conn, "test-characters", "test.cat")
        .unwrap()
        .is_none());
    let updated = baseline_in(&conn, false).unwrap();
    let preview = impact(&fixture.1, "test-characters").unwrap();
    execute(
        &fixture.1,
        "detach_retained_plugin_data",
        preview["expected_revision"].as_u64().unwrap(),
        Command::Uninstall {
            plugin_id: "test-characters".into(),
            impact_hash: preview["impact_hash"].as_str().unwrap().into(),
            mode: Disposition::Keep,
            dispositions: BTreeMap::new(),
        },
    );
    validate_transition_in(&conn, &updated).unwrap();
    assert!(saved_artwork(&fixture.1, &artwork.id).plugin_id.is_none());
    assert!(saved_design(&fixture.1, &appearance.id).plugin_id.is_none());
}

#[test]
fn actual_replica_rejects_same_revision_plugin_rewrite_with_unchanged_operation_state() {
    let source = initialized("plugin-replica-rewrite-source");
    let mut target = TestStore::new("plugin-replica-rewrite-target");
    transfer(&source.1, &target.1).unwrap();
    let original = registry(&target.1).unwrap();
    let before = knowledge::replication::receipt(&target.1).unwrap();
    let copied = std::mem::replace(&mut target.1, std::sync::Arc::clone(&source.1));
    assert_eq!(std::sync::Arc::strong_count(&copied), 1);
    drop(copied);
    target.1 = crate::storage::Store::open(target.0.join("data"), target.0.join("keys/master.key"))
        .unwrap();
    let foreign = TestStore::new("plugin-replica-rewrite-foreign");
    let adopted_origin = operations::state_in(&knowledge::open(&target.1).unwrap())
        .unwrap()
        .unwrap()
        .origin_id;
    assert_ne!(
        operations::state_in(&knowledge::open(&foreign.1).unwrap())
            .unwrap()
            .unwrap()
            .origin_id,
        adopted_origin
    );
    assert!(transfer(&foreign.1, &target.1).is_err());
    assert_eq!(knowledge::replication::receipt(&target.1).unwrap(), before);
    assert_eq!(
        operations::state_in(&knowledge::open(&target.1).unwrap())
            .unwrap()
            .unwrap()
            .origin_id,
        adopted_origin
    );
    let mut conn = knowledge::open(&source.1).unwrap();
    let transaction = conn.transaction().unwrap();
    let mut changed = registry_in(&transaction).unwrap().unwrap();
    changed.plugins.get_mut(IMAGE_PLUGIN).unwrap().name = "同版本改写".into();
    save_in(&transaction, PluginRecord::Registry(changed)).unwrap();
    knowledge::replication::refresh_receipt(&transaction).unwrap();
    transaction.commit().unwrap();
    assert!(transfer(&source.1, &target.1).is_err());
    assert_eq!(registry(&target.1).unwrap(), original);
    assert_eq!(knowledge::replication::receipt(&target.1).unwrap(), before);
}
