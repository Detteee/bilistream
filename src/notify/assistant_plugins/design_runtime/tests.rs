use super::*;
use crate::notify::assistant_operations as operations;
use crate::notify::assistant_plugins::{
    test_support::{design_fixture, execute, initialized, key as operation, saved_design as saved},
    Command, DesignReference, ReferencePurpose,
};
use crate::notify::stickers;

fn design(id: &str, description: &str) -> CharacterDesign {
    design_fixture(id, "gemini.cat", description, None)
}

#[test]
fn version_ids_match_whole_names_and_ambiguous_selection_is_explicit() {
    let fixture = initialized("design-version-names");
    save(&fixture.1, "save_short", design("a", "短标识外观"));
    save(&fixture.1, "save_default", design("normal", "默认外观"));
    execute(
        &fixture.1,
        "default_normal",
        0,
        Command::DefaultDesign {
            character_id: "gemini.cat".into(),
            design_id: Some("normal".into()),
        },
    );
    let ids = vec!["gemini.cat".into()];
    let default = DesignSnapshot::for_request(&fixture.1, &ids, "Gemini cafe").unwrap();
    assert_eq!(default.designs()[0].id, "normal");
    let explicit = DesignSnapshot::for_request(&fixture.1, &ids, "Gemini 外观版本 a").unwrap();
    assert_eq!(explicit.designs()[0].id, "a");
    assert!(matches!(
        DesignSnapshot::for_request(&fixture.1, &ids, "Gemini 版本 a 和 normal"),
        Err(Error::Invalid("ambiguous_character_design"))
    ));
}

fn save(store: &Arc<Store>, id: &str, design: CharacterDesign) {
    execute(
        store,
        id,
        design.revision,
        Command::SaveDesign {
            design: Box::new(design),
        },
    );
}

fn reference(store: &Store, color: u8, id: &str) -> characters::assets::Handle {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(2, 2, image::Rgba([color, 21, 31, 255]))
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    let bytes = bytes.into_inner();
    let hash = characters::fingerprint(&bytes);
    stickers::references::add(store, &format!("r{hash}"), "设计参考", &bytes, &|| true).unwrap();
    let receipt = characters::save_managed_guarded(
        store,
        characters::Association::Asset {
            sha256: hash.clone(),
            depicted: vec![characters::Depiction {
                character_id: "gemini.cat".into(),
                region: "中央".into(),
                role: "外观参考".into(),
            }],
            variant: id.into(),
            source: "管理员测试参考".into(),
            reference: true,
        },
        crate::notify::scope::Audience::Global,
        0,
        &operation(store, id),
        true,
        &|| true,
    )
    .unwrap();
    let operations::OperationResult::Entries { entries } = receipt.result else {
        panic!("association result");
    };
    characters::assets::Handle {
        entry_id: entries[0].id.clone(),
        revision: entries[0].revision,
        sha256: hash,
        audience: crate::notify::scope::Audience::Global,
        characters: vec!["gemini.cat".into()],
    }
}

#[test]
fn default_switch_revokes_implicit_selection_and_preserves_explicit_version() {
    let fixture = initialized("design-default-guard");
    let store = &fixture.1;
    save(
        store,
        "save_a",
        design("design-a", "角色自身右眼粉红，左眼金色。"),
    );
    save(store, "save_b", design("design-b", "另一套衣服。"));
    execute(
        store,
        "default_a",
        0,
        Command::DefaultDesign {
            character_id: "gemini.cat".into(),
            design_id: Some("design-a".into()),
        },
    );
    let implicit = DesignSnapshot::capture(store, &["gemini.cat".into()], &[]).unwrap();
    let explicit = DesignSnapshot::capture(
        store,
        &["gemini.cat".into()],
        &[("gemini.cat".into(), "design-a".into())],
    )
    .unwrap();
    execute(
        store,
        "default_b",
        1,
        Command::DefaultDesign {
            character_id: "gemini.cat".into(),
            design_id: Some("design-b".into()),
        },
    );
    assert!(!implicit.current(store));
    assert!(explicit.current(store));
    assert_eq!(
        DesignSnapshot::capture(store, &["gemini.cat".into()], &[])
            .unwrap()
            .designs()[0]
            .id,
        "design-b"
    );
    assert_eq!(
        DesignSnapshot::for_request(store, &["gemini.cat".into()], "请用版本 design-a画一张头像")
            .unwrap()
            .designs()[0]
            .id,
        "design-a"
    );
}

#[test]
fn absent_and_cleared_defaults_are_captured_without_choosing_an_arbitrary_version() {
    let fixture = initialized("design-empty-default-guard");
    let store = &fixture.1;
    let absent = DesignSnapshot::capture(store, &["gemini.cat".into()], &[]).unwrap();
    assert!(absent.designs().is_empty());
    save(store, "save_available", design("design-first", "版本原文"));
    assert!(absent.current(store));
    execute(
        store,
        "first_default",
        0,
        Command::DefaultDesign {
            character_id: "gemini.cat".into(),
            design_id: Some("design-first".into()),
        },
    );
    assert!(!absent.current(store));
    execute(
        store,
        "clear_default",
        1,
        Command::DefaultDesign {
            character_id: "gemini.cat".into(),
            design_id: None,
        },
    );
    let cleared = DesignSnapshot::capture(store, &["gemini.cat".into()], &[]).unwrap();
    assert!(cleared.designs().is_empty());
    assert!(cleared.current(store));
    execute(
        store,
        "reselect_default",
        2,
        Command::DefaultDesign {
            character_id: "gemini.cat".into(),
            design_id: Some("design-first".into()),
        },
    );
    assert!(!cleared.current(store));
}

#[test]
fn raw_description_and_reference_changes_revoke_only_the_used_design() {
    let fixture = initialized("design-body-reference-guard");
    let store = &fixture.1;
    let first = reference(store, 71, "first_reference");
    let second = reference(store, 72, "second_reference");
    let raw = include_str!("../../../../tests/fixtures/character-design.txt");
    let mut primary = design("design-a", raw);
    primary.reference_bindings = vec![
        DesignReference {
            id: "identity".into(),
            source: DesignReferenceSource::Association {
                handle: first.clone(),
            },
            purpose: ReferencePurpose::Identity,
            enabled: true,
        },
        DesignReference {
            id: "style".into(),
            source: DesignReferenceSource::Association {
                handle: second.clone(),
            },
            purpose: ReferencePurpose::Style,
            enabled: true,
        },
    ];
    save(store, "save_primary", primary);
    save(store, "save_alternative", design("design-b", "另外版本"));
    let selected = || {
        DesignSnapshot::capture(
            store,
            &["gemini.cat".into()],
            &[("gemini.cat".into(), "design-a".into())],
        )
        .unwrap()
    };
    let captured = selected();
    assert_eq!(captured.designs()[0].description, raw);
    let references = captured.references(store).unwrap();
    assert_eq!(
        references
            .iter()
            .map(|binding| binding.handle.sha256.as_str())
            .collect::<Vec<_>>(),
        [first.sha256.as_str(), second.sha256.as_str()]
    );
    assert_eq!(references[0].purpose, ReferencePurpose::Identity);
    let mut alternative = saved(store, "design-b");
    alternative.description = "另一个版本编辑不撤销当前请求".into();
    save(store, "edit_alternative", alternative);
    assert!(captured.current(store));
    let mut primary = saved(store, "design-a");
    primary.description.push_str("\n只在这个版本增加外套。");
    save(store, "edit_description", primary);
    assert!(!captured.current(store));
    let before_reorder = selected();
    let mut primary = saved(store, "design-a");
    primary.reference_bindings.reverse();
    save(store, "reorder_references", primary);
    assert!(!before_reorder.current(store));
    let reordered = selected();
    assert_eq!(
        reordered.references(store).unwrap()[0].handle.sha256,
        second.sha256
    );
    let mut primary = saved(store, "design-a");
    primary.description.clear();
    primary.reference_bindings.clear();
    save(store, "clear_description_and_refs", primary);
    assert!(!reordered.current(store));
    let cleared = selected();
    assert!(cleared.designs()[0].description.is_empty());
    assert!(cleared.references(store).unwrap().is_empty());
}

#[test]
fn missing_reference_bytes_revoke_only_the_selected_local_reference() {
    let fixture = initialized("design-reference-missing");
    let store = &fixture.1;
    let handle = reference(store, 73, "missing_reference");
    let unrelated = reference(store, 74, "unused_reference");
    let mut primary = design("design-local", "设计保持原文");
    primary.reference_bindings.push(DesignReference {
        id: "identity".into(),
        source: DesignReferenceSource::Association {
            handle: handle.clone(),
        },
        purpose: ReferencePurpose::Identity,
        enabled: true,
    });
    save(store, "save_local", primary);
    let captured = DesignSnapshot::capture(
        store,
        &["gemini.cat".into()],
        &[("gemini.cat".into(), "design-local".into())],
    )
    .unwrap();
    let items = stickers::library(store).unwrap().items;
    let unused = items
        .iter()
        .find(|item| item.sha256 == unrelated.sha256)
        .unwrap();
    std::fs::remove_file(store.data_dir().join("stickers").join(&unused.file)).unwrap();
    assert!(captured.current(store));
    let selected = items
        .iter()
        .find(|item| item.sha256 == handle.sha256)
        .unwrap();
    std::fs::remove_file(store.data_dir().join("stickers").join(&selected.file)).unwrap();
    assert!(!captured.current(store));
}

#[test]
fn nine_reference_guards_use_metadata_without_redecoding_profiles_and_revoke_disabled_profile() {
    use characters::profiles;
    let fixture = initialized("design-nine-reference-guard");
    let store = &fixture.1;
    let mut primary = design("design-nine", "保留九张参考图并使用当前指定的图片。");
    let handles = (1..=9)
        .map(|index| reference(store, index, &format!("reference_{index}")))
        .collect::<Vec<_>>();
    primary.reference_bindings = handles
        .iter()
        .enumerate()
        .map(|(index, handle)| DesignReference {
            id: format!("reference_{}", index + 1),
            source: DesignReferenceSource::Association {
                handle: handle.clone(),
            },
            purpose: ReferencePurpose::Identity,
            enabled: true,
        })
        .collect();
    save(store, "save_nine_references", primary);
    let (captured, capture_reads) = profiles::measure_reads(|| {
        DesignSnapshot::capture(
            store,
            &["gemini.cat".into()],
            &[("gemini.cat".into(), "design-nine".into())],
        )
        .unwrap()
    });
    assert_eq!(
        capture_reads.selected_profile_rows + capture_reads.cold_profile_rows,
        0
    );
    let (references, guard_reads) = profiles::measure_reads(|| {
        for _ in 0..4 {
            assert!(captured.current(store));
        }
        captured.references(store).unwrap()
    });
    assert_eq!(
        guard_reads.selected_profile_rows + guard_reads.cold_profile_rows,
        0
    );
    assert_eq!(references.len(), 9);
    assert_eq!(references[8].handle, handles[8]);

    let original = profiles::lookup(store, "gemini.cat").unwrap().unwrap();
    let impact = profiles::delete_preview(
        store,
        &profiles::Target {
            id: original.profile.id.clone(),
            expected_revision: original.revision,
        },
    )
    .unwrap();
    profiles::save_guarded(
        store,
        &profiles::SaveRequest {
            profile: original.profile,
            expected_revision: original.revision,
            operation: operation(store, "disable_referenced_profile"),
            enabled: false,
            impact_hash: Some(impact.impact_hash),
        },
        &|| true,
    )
    .unwrap();
    let (_, revoked_reads) = profiles::measure_reads(|| {
        assert!(!captured.current(store));
        assert!(characters::assets::authorized(store, &handles[8]).is_err());
    });
    assert_eq!(
        revoked_reads.selected_profile_rows + revoked_reads.cold_profile_rows,
        0
    );
}
