use super::*;

#[test]
fn keep_uninstall_preserves_stale_references_and_updates_current_designs_once() {
    let fixture = initialized("plugin-keep-reference-revisions");
    let store = &fixture.1;
    install_character(store);
    set_plugin_enabled(store, "enable_kept_source", true);
    let artwork = artwork_fixture(store, 1).remove(0);
    execute(
        store,
        "select_kept_work",
        0,
        Command::SaveArtwork {
            artwork: Box::new(artwork.clone()),
        },
    );
    for (id, owner) in [
        ("current-owned", Some("test-characters")),
        ("current-independent", None),
        ("stale-independent", None),
    ] {
        let mut design = design(id, owner);
        design.reference_bindings.push(DesignReference {
            id: "work-reference".into(),
            source: DesignReferenceSource::Artwork {
                artwork_id: artwork.id.clone(),
                expected_revision: 1,
            },
            purpose: ReferencePurpose::Identity,
            enabled: true,
        });
        execute(
            store,
            &format!("save-{id}"),
            0,
            Command::SaveDesign {
                design: Box::new(design),
            },
        );
    }
    let mut changed_artwork = saved_artwork(store, &artwork.id);
    changed_artwork.enabled = false;
    execute(
        store,
        "disable_kept_artwork",
        1,
        Command::SaveArtwork {
            artwork: Box::new(changed_artwork),
        },
    );
    for id in ["current-owned", "current-independent"] {
        let PluginRecord::Design(mut current) =
            record_in(&knowledge::open(store).unwrap(), &design_key(id))
                .unwrap()
                .unwrap()
        else {
            panic!("saved design missing");
        };
        let DesignReferenceSource::Artwork {
            expected_revision, ..
        } = &mut current.reference_bindings[0].source
        else {
            panic!("saved artwork reference missing");
        };
        *expected_revision = 2;
        execute(
            store,
            &format!("refresh-{id}"),
            1,
            Command::SaveDesign {
                design: Box::new(current),
            },
        );
    }

    let preview = impact(store, "test-characters").unwrap();
    execute(
        store,
        "keep_source_with_references",
        preview["expected_revision"].as_u64().unwrap(),
        Command::Uninstall {
            plugin_id: "test-characters".into(),
            impact_hash: preview["impact_hash"].as_str().unwrap().into(),
            mode: Disposition::Keep,
            dispositions: BTreeMap::new(),
        },
    );
    let retained = saved_artwork(store, &artwork.id);
    assert_eq!(retained.revision, 3);
    assert!(!retained.enabled);
    assert!(retained.plugin_id.is_none());
    for (id, revision, reference_revision) in [
        ("stale-independent", 1, 1),
        ("current-owned", 3, 3),
        ("current-independent", 3, 3),
    ] {
        let PluginRecord::Design(retained) =
            record_in(&knowledge::open(store).unwrap(), &design_key(id))
                .unwrap()
                .unwrap()
        else {
            panic!("retained design missing");
        };
        assert_eq!(retained.revision, revision, "{id}");
        assert_eq!(retained.generation, revision, "{id}");
        assert!(retained.plugin_id.is_none());
        assert_eq!(
            retained.reference_bindings[0].source,
            DesignReferenceSource::Artwork {
                artwork_id: artwork.id.clone(),
                expected_revision: reference_revision,
            },
            "{id}"
        );
    }
}

#[test]
fn uninstall_and_reinstall_preserve_other_plugins_sources_and_adopted_profiles() {
    let fixture = initialized("plugin-source-isolation");
    let store = &fixture.1;
    install_character(store);
    let mut other = package();
    other.manifest.id = "other-characters".into();
    other.source.id = "other-source".into();
    other.profiles[0].id = "other.cat".into();
    other.source.character_mappings[0].character_id = "other.cat".into();
    other.digest = "b".repeat(64);
    execute(
        store,
        "install_other",
        registry(store).unwrap().unwrap().revision,
        Command::Install {
            package: Box::new(other),
        },
    );
    let other_before = read(
        store,
        &Query::Plugin {
            plugin_id: "other-characters".into(),
        },
    )
    .unwrap();
    assert_eq!(other_before["characters"].as_array().unwrap().len(), 1);
    assert_eq!(other_before["characters"][0]["id"], "other.cat");
    let profile = profiles::lookup(store, "test.cat")
        .unwrap()
        .unwrap()
        .profile;
    let preview = impact(store, "test-characters").unwrap();
    execute(
        store,
        "uninstall_one_source",
        preview["expected_revision"].as_u64().unwrap(),
        Command::Uninstall {
            plugin_id: "test-characters".into(),
            impact_hash: preview["impact_hash"].as_str().unwrap().into(),
            mode: Disposition::Keep,
            dispositions: BTreeMap::new(),
        },
    );
    assert!(read(
        store,
        &Query::Source {
            plugin_id: "test-characters".into(),
            character_id: "test.cat".into()
        }
    )
    .is_err());
    assert_eq!(
        read(
            store,
            &Query::Plugin {
                plugin_id: "other-characters".into()
            }
        )
        .unwrap(),
        other_before
    );
    execute(
        store,
        "reinstall_one_source",
        registry(store).unwrap().unwrap().revision,
        Command::Install {
            package: Box::new(package()),
        },
    );
    assert_eq!(
        read(
            store,
            &Query::Plugin {
                plugin_id: "other-characters".into()
            }
        )
        .unwrap(),
        other_before
    );
    let reinstalled = read(
        store,
        &Query::Plugin {
            plugin_id: "test-characters".into(),
        },
    )
    .unwrap();
    assert_eq!(reinstalled["characters"].as_array().unwrap().len(), 1);
    assert!(reinstalled["plugin"]["characters"]
        .as_object()
        .unwrap()
        .is_empty());
    assert_eq!(
        profiles::lookup(store, "test.cat")
            .unwrap()
            .unwrap()
            .profile,
        profile
    );
}
