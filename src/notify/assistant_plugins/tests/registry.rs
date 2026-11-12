use super::*;
use crate::notify::config::{ModelRoute, NotifyConfig};

#[test]
fn initialization_preserves_legacy_image_settings_and_blocks_old_mutation() {
    let fixture = TestStore::new("plugin-image-migration");
    let mut config = NotifyConfig::default();
    config.llm.planner_routes = vec![ModelRoute {
        provider_id: "test".into(),
        model_id: "planner".into(),
    }];
    config.llm.image_generation.provider_id = "test".into();
    config.llm.image_generation.model_id = "image".into();
    config.llm.image_generation.enabled = true;
    config.llm.image_generation.per_group_hourly = 7;
    store::save_config(&fixture.1, &config, None).unwrap();
    bot_profile::activate_lifecycle(&fixture.1, &|| true).unwrap();
    assert_eq!(bot_profile::active_schema(&fixture.1).unwrap(), 6);
    assert!(registry(&fixture.1).unwrap().is_none());
    assert!(
        !learning::lifecycle_state(&fixture.1)
            .unwrap()
            .unwrap()
            .plugins_initialized
    );
    assert_eq!(
        image_projection(&fixture.1, &config.llm).unwrap(),
        config.llm
    );
    assert!(!read(&fixture.1, &Query::Registry).unwrap()["initialized"]
        .as_bool()
        .unwrap());
    assert!(registry(&fixture.1).unwrap().is_none());
    let revision = store::load_config(&fixture.1).unwrap().1.unwrap();
    let request = WriteRequest {
        operation: key(&fixture.1, "initialize_exact"),
        expected_revision: 0,
        command: Command::Initialize {
            expected_config_revision: revision,
        },
    };
    let receipt = execute_guarded(&fixture.1, &request, &|| true).unwrap();
    assert_eq!(
        execute_guarded(&fixture.1, &request, &|| true).unwrap(),
        receipt
    );
    assert_eq!(bot_profile::active_schema(&fixture.1).unwrap(), 7);
    assert_eq!(
        image_projection(&fixture.1, &config.llm).unwrap(),
        config.llm
    );
    config.llm.image_generation.per_group_hourly = 12;
    assert!(store::save_config(&fixture.1, &config, Some(revision)).is_err());
    assert_eq!(
        image_configuration(&fixture.1, &config.llm)
            .unwrap()
            .settings
            .per_group_hourly,
        7
    );
    let old = registry(&fixture.1).unwrap().unwrap();
    assert!(plugin_current(
        &fixture.1,
        IMAGE_PLUGIN,
        old.plugins[IMAGE_PLUGIN].generation
    ));
    let preview = impact(&fixture.1, IMAGE_PLUGIN).unwrap();
    execute(
        &fixture.1,
        "image_disable",
        old.plugins[IMAGE_PLUGIN].revision,
        Command::Toggle {
            plugin_id: IMAGE_PLUGIN.into(),
            enabled: false,
            impact_hash: Some(preview["impact_hash"].as_str().unwrap().into()),
        },
    );
    let stopped = registry(&fixture.1).unwrap().unwrap().plugins[IMAGE_PLUGIN].clone();
    assert!(!stopped.enabled);
    assert!(!plugin_current(
        &fixture.1,
        IMAGE_PLUGIN,
        old.plugins[IMAGE_PLUGIN].generation
    ));
    execute(
        &fixture.1,
        "image_enable",
        stopped.revision,
        Command::Toggle {
            plugin_id: IMAGE_PLUGIN.into(),
            enabled: true,
            impact_hash: None,
        },
    );
    assert!(!plugin_current(
        &fixture.1,
        IMAGE_PLUGIN,
        old.plugins[IMAGE_PLUGIN].generation
    ));
}

#[test]
fn managed_role_edits_respect_plugin_disable_and_keep_uninstall_detaches() {
    let fixture = initialized("plugin-role-intent");
    let store = &fixture.1;
    install_character(store);
    let record = profiles::lookup(store, "test.cat").unwrap().unwrap();
    assert_eq!(record.status, learning::Status::Disabled);
    let mut profile = record.profile;
    profile.description = "管理员改写，保留完整正文".into();
    profiles::save_guarded(
        store,
        &profiles::SaveRequest {
            profile: profile.clone(),
            expected_revision: record.revision,
            operation: key(store, "edit_owned_disabled"),
            enabled: true,
            impact_hash: None,
        },
        &|| true,
    )
    .unwrap();
    assert!(!profiles::lookup(store, "test.cat").unwrap().unwrap().usable);
    let current = registry(store).unwrap().unwrap().plugins["test-characters"].clone();
    execute(
        store,
        "enable_owned",
        current.revision,
        Command::Toggle {
            plugin_id: current.id.clone(),
            enabled: true,
            impact_hash: None,
        },
    );
    assert!(profiles::lookup(store, "test.cat").unwrap().unwrap().usable);
    let current = registry(store).unwrap().unwrap().plugins["test-characters"].clone();
    let preview = impact(store, &current.id).unwrap();
    execute(
        store,
        "keep_uninstall",
        current.revision,
        Command::Uninstall {
            plugin_id: current.id,
            impact_hash: preview["impact_hash"].as_str().unwrap().into(),
            mode: Disposition::Keep,
            dispositions: BTreeMap::new(),
        },
    );
    let retained = profiles::lookup(store, "test.cat").unwrap().unwrap();
    assert!(retained.usable);
    assert_eq!(retained.profile.description, profile.description);
    assert!(!registry(store).unwrap().unwrap().plugins["test-characters"].installed);
    assert!(read(
        store,
        &Query::Source {
            plugin_id: "test-characters".into(),
            character_id: "test.cat".into()
        }
    )
    .is_err());
}

#[test]
fn conflict_and_revocation_roll_back_all_plugin_state() {
    let fixture = initialized("plugin-transaction-conflict");
    let store = &fixture.1;
    let before = registry(store).unwrap().unwrap();
    let request = WriteRequest {
        operation: key(store, "stale_install"),
        expected_revision: before.revision + 1,
        command: Command::Install {
            package: Box::new(package()),
        },
    };
    assert!(matches!(
        execute_guarded(store, &request, &|| true),
        Err(learning::Error::Conflict(_))
    ));
    assert_eq!(registry(store).unwrap().unwrap(), before);
    let rejected = WriteRequest {
        operation: key(store, "revoked_install"),
        expected_revision: before.revision,
        command: Command::Install {
            package: Box::new(package()),
        },
    };
    assert!(matches!(
        execute_guarded(store, &rejected, &|| false),
        Err(learning::Error::Revoked)
    ));
    assert_eq!(registry(store).unwrap().unwrap(), before);
    assert!(learning::operation_receipt(store, &rejected.operation).is_err());
}

#[test]
fn individually_deleted_role_never_returns_when_plugin_reenabled() {
    let fixture = initialized("plugin-no-resurrection");
    let store = &fixture.1;
    install_character(store);
    let profile = profiles::lookup(store, "test.cat").unwrap().unwrap();
    let preview = profiles::delete_preview(
        store,
        &profiles::Target {
            id: "test.cat".into(),
            expected_revision: profile.revision,
        },
    )
    .unwrap();
    profiles::delete_guarded(
        store,
        &profiles::DeleteRequest {
            id: "test.cat".into(),
            expected_revision: profile.revision,
            impact_hash: preview.impact_hash,
            operation: key(store, "delete_owned"),
        },
        &|| true,
    )
    .unwrap();
    let plugin = registry(store).unwrap().unwrap().plugins["test-characters"].clone();
    assert!(plugin.characters["test.cat"].deleted);
    execute(
        store,
        "enable_after_delete",
        plugin.revision,
        Command::Toggle {
            plugin_id: plugin.id,
            enabled: true,
            impact_hash: None,
        },
    );
    assert!(!profiles::lookup(store, "test.cat").unwrap().unwrap().usable);
    let command = Command::AdoptCharacters {
        plugin_id: "test-characters".into(),
        characters: vec![CharacterAdoption {
            character_id: "test.cat".into(),
            expected_revision: profile.revision + 1,
            adopt_existing: true,
            enabled: true,
            profile: None,
        }],
    };
    let request = WriteRequest {
        operation: key(store, "attempt_restore"),
        expected_revision: registry(store).unwrap().unwrap().plugins["test-characters"].revision,
        command,
    };
    assert!(execute_guarded(store, &request, &|| true).is_err());
}

#[test]
fn stale_dependency_preview_and_multi_character_adoption_are_atomic() {
    let fixture = initialized("plugin-dependent-conflict");
    let store = &fixture.1;
    install_character(store);
    let first = design("retained-version", None);
    execute(
        store,
        "first_design",
        0,
        Command::SaveDesign {
            design: Box::new(first.clone()),
        },
    );
    let preview = impact(store, "test-characters").unwrap();
    let mut changed = first;
    changed.description = "保留后来编辑的描述".into();
    execute(
        store,
        "edit_design",
        1,
        Command::SaveDesign {
            design: Box::new(changed),
        },
    );
    let plugin = registry(store).unwrap().unwrap().plugins["test-characters"].clone();
    let request = WriteRequest {
        operation: key(store, "stale_dependency_preview"),
        expected_revision: plugin.revision,
        command: Command::Uninstall {
            plugin_id: plugin.id,
            impact_hash: preview["impact_hash"].as_str().unwrap().into(),
            mode: Disposition::Keep,
            dispositions: BTreeMap::new(),
        },
    };
    assert!(matches!(
        execute_guarded(store, &request, &|| true),
        Err(learning::Error::ImpactChanged)
    ));
    let mut second_package = package();
    let mut new_profile = second_package.profiles[0].clone();
    new_profile.id = "second.cat".into();
    new_profile.name = "第二角色".into();
    second_package.profiles.push(new_profile);
    second_package
        .source
        .character_mappings
        .push(source::CharacterMapping {
            source_character_id: "second".into(),
            character_id: "second.cat".into(),
            work_slugs: vec![],
        });
    second_package.digest = "b".repeat(64);
    execute(
        store,
        "update_source",
        registry(store).unwrap().unwrap().revision,
        Command::Install {
            package: Box::new(second_package),
        },
    );
    let before = registry(store).unwrap().unwrap();
    let profile = profiles::lookup(store, "test.cat").unwrap().unwrap();
    let request = WriteRequest {
        operation: key(store, "adopt_second_then_conflict"),
        expected_revision: before.plugins["test-characters"].revision,
        command: Command::AdoptCharacters {
            plugin_id: "test-characters".into(),
            characters: vec![
                CharacterAdoption {
                    character_id: "second.cat".into(),
                    expected_revision: 0,
                    adopt_existing: false,
                    enabled: true,
                    profile: None,
                },
                CharacterAdoption {
                    character_id: "test.cat".into(),
                    expected_revision: profile.revision + 1,
                    adopt_existing: true,
                    enabled: true,
                    profile: None,
                },
            ],
        },
    };
    assert!(matches!(
        execute_guarded(store, &request, &|| true),
        Err(learning::Error::Conflict(_))
    ));
    assert!(profiles::lookup(store, "second.cat").unwrap().is_none());
    assert_eq!(registry(store).unwrap().unwrap(), before);
}

#[test]
fn system_plugin_uninstall_is_rejected_without_changing_installation_or_data() {
    let fixture = initialized("system-plugin-uninstall-refused");
    let store = &fixture.1;
    let before_registry = registry(store).unwrap().unwrap();
    let before_plugin = before_registry.plugins[IMAGE_PLUGIN].clone();
    let before_config = store::load_config(store).unwrap();
    let before_image = image_configuration(store, &before_config.0.llm).unwrap();
    let before_current = plugin_current(store, IMAGE_PLUGIN, before_plugin.generation);
    let preview = impact(store, IMAGE_PLUGIN).unwrap();
    let request = WriteRequest {
        operation: key(store, "system_uninstall"),
        expected_revision: before_plugin.revision,
        command: Command::Uninstall {
            plugin_id: IMAGE_PLUGIN.into(),
            impact_hash: preview["impact_hash"].as_str().unwrap().into(),
            mode: Disposition::Keep,
            dispositions: BTreeMap::new(),
        },
    };
    assert!(matches!(
        execute_guarded(store, &request, &|| true),
        Err(learning::Error::Invalid("system_plugin_reset_only"))
    ));
    let after_registry = registry(store).unwrap().unwrap();
    let after_config = store::load_config(store).unwrap();
    let after_image = image_configuration(store, &after_config.0.llm).unwrap();
    assert_eq!(after_registry, before_registry);
    assert_eq!(after_config, before_config);
    assert_eq!(after_image, before_image);
    assert_eq!(
        plugin_current(store, IMAGE_PLUGIN, before_plugin.generation),
        before_current
    );
    assert_eq!(before_plugin.origin, "system");
    assert!(after_registry.plugins[IMAGE_PLUGIN].installed);
}
