use super::super::test_support::design_fixture;
use super::*;
use crate::notify::assistant_operations as operations;

#[test]
fn full_artwork_selection_persists_late_items_and_retained_design_dependencies() {
    let fixture = initialized("plugin-selected-works");
    let store = &fixture.1;
    install_character(store);
    let artworks = artwork_fixture(store, 30);
    for index in [3, 8, 25, 29] {
        execute(
            store,
            &format!("select_{index}"),
            0,
            Command::SaveArtwork {
                artwork: Box::new(artworks[index].clone()),
            },
        );
    }
    let selected = read(
        store,
        &Query::Artworks {
            plugin_id: None,
            character_id: Some("test.cat".into()),
            offset: 0,
            limit: Some(2),
        },
    )
    .unwrap();
    assert_eq!(selected["total"], 4);
    assert_eq!(selected["items"].as_array().unwrap().len(), 2);
    let last = saved_artwork(store, &artworks[29].id);
    let mut retained = design("independent-design", None);
    retained.reference_bindings.push(DesignReference {
        id: "late-work".into(),
        purpose: ReferencePurpose::Identity,
        enabled: true,
        source: DesignReferenceSource::Artwork {
            artwork_id: last.id.clone(),
            expected_revision: last.revision,
        },
    });
    execute(
        store,
        "save_retained_design",
        0,
        Command::SaveDesign {
            design: Box::new(retained),
        },
    );
    let preview = impact(store, "test-characters").unwrap();
    assert!(preview["references"]
        .as_array()
        .unwrap()
        .iter()
        .any(|reference| reference["id"] == "independent-design"));
    let before = registry(store).unwrap().unwrap();
    let request = WriteRequest {
        operation: key(store, "delete_with_retained_dependency"),
        expected_revision: before.plugins["test-characters"].revision,
        command: Command::Uninstall {
            plugin_id: "test-characters".into(),
            impact_hash: preview["impact_hash"].as_str().unwrap().into(),
            mode: Disposition::Delete,
            dispositions: BTreeMap::new(),
        },
    };
    assert!(execute_guarded(store, &request, &|| true).is_err());
    assert_eq!(registry(store).unwrap().unwrap(), before);
    assert_eq!(saved_artwork(store, &last.id), last);
    assert!(operations::operation_receipt(store, &request.operation).is_err());
    execute(
        store,
        "keep_selected_works",
        before.plugins["test-characters"].revision,
        Command::Uninstall {
            plugin_id: "test-characters".into(),
            impact_hash: preview["impact_hash"].as_str().unwrap().into(),
            mode: Disposition::Keep,
            dispositions: BTreeMap::new(),
        },
    );
    let kept = saved_artwork(store, &last.id);
    assert!(kept.plugin_id.is_none());
    assert_eq!(kept.description, last.description);
    assert_eq!(kept.work_url, last.work_url);
    let retained = saved_design(store, "independent-design");
    assert!(
        matches!(retained.reference_bindings[0].source, DesignReferenceSource::Artwork { expected_revision, .. } if expected_revision == kept.revision)
    );
    let destination = TestStore::new("plugin-retained-works-copy");
    transfer(store, &destination.1).unwrap();
    assert_eq!(saved_artwork(&destination.1, &last.id), kept);
    assert_eq!(saved_design(&destination.1, &retained.id), retained);
    assert!(!destination
        .1
        .data_dir()
        .join("assistant-plugin-catalogues")
        .exists());
}

#[test]
fn owned_reference_binding_revokes_on_disable_and_keeps_independent_only_explicitly() {
    let fixture = initialized("plugin-owned-reference");
    let store = &fixture.1;
    install_character(store);
    set_plugin_enabled(store, "enable_for_reference", true);
    let artwork = artwork_fixture(store, 1).remove(0);
    execute(
        store,
        "select_reference_work",
        0,
        Command::SaveArtwork {
            artwork: Box::new(artwork.clone()),
        },
    );
    let mut buffer = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        12,
        12,
        image::Rgba([40, 80, 160, 255]),
    ))
    .write_to(&mut buffer, image::ImageFormat::Png)
    .unwrap();
    let bytes = buffer.into_inner();
    let hash = crate::notify::llm::characters::fingerprint(&bytes);
    crate::notify::stickers::references::add(
        store,
        &format!("r{hash}"),
        "选定参考",
        &bytes,
        &|| true,
    )
    .unwrap();
    let request = WriteRequest {
        operation: key(store, "bind_original_reference"),
        expected_revision: 1,
        command: Command::BindReference {
            artwork_id: artwork.id.clone(),
            character_id: "test.cat".into(),
            sha256: hash.clone(),
        },
    };
    let receipt = execute_guarded(store, &request, &|| true).unwrap();
    assert_eq!(execute_guarded(store, &request, &|| true).unwrap(), receipt);
    let saved = saved_artwork(store, &artwork.id);
    assert!(saved.reference_owned);
    let handle = saved.reference.unwrap();
    let stamp = reference_stamp(store, &handle).unwrap();
    assert!(!stamp.is_empty());
    assert_eq!(
        crate::notify::llm::characters::assets::read_local(store, &handle)
            .unwrap()
            .0,
        bytes
    );
    assert!(!association_edit_allowed(store, &handle.entry_id));
    set_plugin_enabled(store, "disable_reference_source", false);
    assert!(reference_stamp(store, &handle).is_err());
    assert!(crate::notify::llm::characters::assets::read_local(store, &handle).is_err());
    set_plugin_enabled(store, "reenable_reference_source", true);
    assert_ne!(reference_stamp(store, &handle).unwrap(), stamp);
    let preview = impact(store, "test-characters").unwrap();
    let plugin = registry(store).unwrap().unwrap().plugins["test-characters"].clone();
    execute(
        store,
        "keep_reference_source",
        plugin.revision,
        Command::Uninstall {
            plugin_id: plugin.id,
            impact_hash: preview["impact_hash"].as_str().unwrap().into(),
            mode: Disposition::Keep,
            dispositions: BTreeMap::new(),
        },
    );
    assert_ne!(reference_stamp(store, &handle).unwrap(), stamp);
    assert!(saved_artwork(store, &artwork.id).plugin_id.is_none());
    assert!(!association_edit_allowed(store, &handle.entry_id));
    assert_eq!(
        crate::notify::llm::characters::assets::read_local(store, &handle)
            .unwrap()
            .0,
        bytes
    );
    let mut retained = saved_artwork(store, &artwork.id);
    retained.enabled = false;
    execute(
        store,
        "disable_independent_artwork",
        retained.revision,
        Command::SaveArtwork {
            artwork: Box::new(retained),
        },
    );
    assert!(crate::notify::llm::characters::assets::read_local(store, &handle).is_err());
    let mut retained = saved_artwork(store, &artwork.id);
    retained.reference = None;
    retained.reference_owned = false;
    execute(
        store,
        "unlink_independent_artwork",
        retained.revision,
        Command::SaveArtwork {
            artwork: Box::new(retained),
        },
    );
    assert!(association_edit_allowed(store, &handle.entry_id));
    assert!(crate::notify::llm::characters::assets::read_local(store, &handle).is_err());
}

#[test]
fn deleting_managed_designs_and_artworks_clears_defaults_without_resurrection() {
    let fixture = initialized("plugin-delete-designs");
    let store = &fixture.1;
    install_character(store);
    let artwork = artwork_fixture(store, 1).remove(0);
    execute(
        store,
        "select_to_delete",
        0,
        Command::SaveArtwork {
            artwork: Box::new(artwork.clone()),
        },
    );
    let mut owned = design("owned-design", Some("test-characters"));
    owned.reference_bindings.push(DesignReference {
        id: "owned-work".into(),
        enabled: true,
        purpose: ReferencePurpose::Identity,
        source: DesignReferenceSource::Artwork {
            artwork_id: artwork.id.clone(),
            expected_revision: 1,
        },
    });
    execute(
        store,
        "save_owned_design",
        0,
        Command::SaveDesign {
            design: Box::new(owned),
        },
    );
    execute(
        store,
        "choose_owned_default",
        0,
        Command::DefaultDesign {
            character_id: "test.cat".into(),
            design_id: Some("owned-design".into()),
        },
    );
    let preview = impact(store, "test-characters").unwrap();
    execute(
        store,
        "delete_entire_plugin",
        registry(store).unwrap().unwrap().plugins["test-characters"].revision,
        Command::Uninstall {
            plugin_id: "test-characters".into(),
            impact_hash: preview["impact_hash"].as_str().unwrap().into(),
            mode: Disposition::Delete,
            dispositions: BTreeMap::new(),
        },
    );
    assert!(saved_artwork(store, &artwork.id).deleted);
    assert!(!profiles::lookup(store, "test.cat").unwrap().unwrap().usable);
    let designs = read(
        store,
        &Query::Designs {
            character_id: "test.cat".into(),
            offset: 0,
            limit: None,
        },
    )
    .unwrap();
    assert_eq!(designs["total"], 0);
    assert!(designs["default"]["design_id"].is_null());
    execute(
        store,
        "reinstall_deleted_plugin",
        registry(store).unwrap().unwrap().revision,
        Command::Install {
            package: Box::new(package()),
        },
    );
    assert!(saved_artwork(store, &artwork.id).deleted);
    let request = WriteRequest {
        operation: key(store, "restore_deleted_artwork"),
        expected_revision: 2,
        command: Command::SaveArtwork {
            artwork: Box::new(artwork),
        },
    };
    assert!(matches!(
        execute_guarded(store, &request, &|| true),
        Err(Error::Revoked)
    ));
}

#[test]
fn full_user_design_preserves_utf8_whitespace_empty_edits_and_capacity_rollback() {
    let fixture = initialized("plugin-user-design-capacity");
    let store = &fixture.1;
    let original = include_str!("../../../../tests/fixtures/character-design.txt").trim_end();
    let mut value = design_fixture("user-gemini", "gemini.cat", original, None);
    execute(
        store,
        "save_full_user_text",
        0,
        Command::SaveDesign {
            design: Box::new(value.clone()),
        },
    );
    assert_eq!(
        read(
            store,
            &Query::Design {
                id: value.id.clone()
            }
        )
        .unwrap()["design"]["description"],
        original
    );
    value.description = format!("{}  \n\n", original);
    execute(
        store,
        "preserve_user_whitespace",
        1,
        Command::SaveDesign {
            design: Box::new(value.clone()),
        },
    );
    assert_eq!(
        read(
            store,
            &Query::Design {
                id: value.id.clone()
            }
        )
        .unwrap()["design"]["description"],
        value.description
    );
    value.description = "字".repeat(8192 / 3 + 1);
    let before = registry(store).unwrap();
    let request = WriteRequest {
        operation: key(store, "overlong_design"),
        expected_revision: 2,
        command: Command::SaveDesign {
            design: Box::new(value.clone()),
        },
    };
    assert!(execute_guarded(store, &request, &|| true).is_err());
    assert_eq!(registry(store).unwrap(), before);
    assert!(operations::operation_receipt(store, &request.operation).is_err());
    value.description.clear();
    execute(
        store,
        "clear_user_text",
        2,
        Command::SaveDesign {
            design: Box::new(value.clone()),
        },
    );
    assert_eq!(
        read(
            store,
            &Query::Design {
                id: value.id.clone()
            }
        )
        .unwrap()["design"]["description"],
        ""
    );
    value.reference_bindings.push(DesignReference {
        id: "private-reference".into(),
        enabled: true,
        purpose: ReferencePurpose::Identity,
        source: DesignReferenceSource::Association {
            handle: crate::notify::llm::characters::assets::Handle {
                entry_id: "le_private".into(),
                revision: 1,
                sha256: "a".repeat(64),
                audience: crate::notify::scope::Audience::Community {
                    domain: crate::notify::scope::Domain::BiliRoom { room_id: 123 },
                },
                characters: vec!["gemini.cat".into()],
            },
        },
    });
    let request = WriteRequest {
        operation: key(store, "global_design_private_reference"),
        expected_revision: 3,
        command: Command::SaveDesign {
            design: Box::new(value),
        },
    };
    assert!(matches!(
        execute_guarded(store, &request, &|| true),
        Err(Error::Invalid("design_reference_character"))
    ));
    let design = saved_design(store, "user-gemini");
    assert_eq!(design.revision, 3);
    assert_eq!(design.generation, 3);
    execute(
        store,
        "choose_user_default",
        0,
        Command::DefaultDesign {
            character_id: design.character_id.clone(),
            design_id: Some(design.id.clone()),
        },
    );
    let defaults = Query::Designs {
        character_id: design.character_id,
        offset: 0,
        limit: None,
    };
    let before = read(store, &defaults).unwrap();
    assert_eq!(before["default"]["design_id"], design.id);
    execute(
        store,
        "delete_user_design",
        design.revision,
        Command::DeleteDesign {
            id: design.id.clone(),
        },
    );
    let after = read(store, &defaults).unwrap();
    assert_eq!(after["total"], 0);
    assert!(after["default"]["design_id"].is_null());
    assert_eq!(after["default"]["revision"], 2);
    assert_eq!(after["default"]["generation"], 2);
    let deleted = saved_design(store, &design.id);
    assert!(deleted.deleted && !deleted.enabled);
    assert_eq!(deleted.revision, 4);
    assert_eq!(deleted.generation, 4);
    assert!(validate_inventory_in(&knowledge::open(store).unwrap()).is_ok());
}
