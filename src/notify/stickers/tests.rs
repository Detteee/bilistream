use super::*;
use std::io::Write;

struct Temp(PathBuf, std::sync::Arc<Store>);
impl Temp {
    fn new() -> Self {
        let mut random = [0; 16];
        getrandom::fill(&mut random).unwrap();
        let root = std::env::temp_dir().join(format!("bilistream-sticker-packs-{}", hex(&random)));
        fs::create_dir_all(&root).unwrap();
        let store = Store::open(root.join("data"), root.join("key")).unwrap();
        Self(root, store)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn png(color: u8) -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(2, 2, image::Rgba([color, 0, 0, 255]));
    let mut buffer = Cursor::new(Vec::new());
    image
        .write_to(&mut buffer, image::ImageFormat::Png)
        .unwrap();
    buffer.into_inner()
}
fn archive(id: &str, extra: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    let mut manifest =
        serde_json::to_value(PackManifest::local(id, "测试包", "happy", "表达开心或成功")).unwrap();
    manifest["maintainer"] = serde_json::json!("legacy-maintainer");
    zip.start_file("arbitrary-folder/manifest.json", options)
        .unwrap();
    zip.write_all(&serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    zip.start_file("arbitrary-folder/memes/happy/smile.png", options)
        .unwrap();
    zip.write_all(&png(13)).unwrap();
    for (path, bytes) in extra {
        zip.start_file(*path, options).unwrap();
        zip.write_all(bytes).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

#[test]
fn image_validation_accepts_shared_media_dimensions_and_eight_mib_originals() {
    let image = image::RgbaImage::from_pixel(5000, 1, image::Rgba([17, 0, 0, 255]));
    let mut output = Cursor::new(Vec::new());
    image
        .write_to(&mut output, image::ImageFormat::Png)
        .unwrap();
    let mut bytes = output.into_inner();
    bytes.resize(MAX_FILE_BYTES as usize, 0);
    let asset = image_asset(&bytes).unwrap();
    assert_eq!(asset.bytes, MAX_FILE_BYTES);
    assert_eq!(
        asset.sha256,
        hex(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref())
    );
    bytes.push(0);
    assert!(matches!(image_asset(&bytes), Err(Error::TooLarge)));
    let image = image::RgbaImage::from_pixel(16_385, 1, image::Rgba([17, 0, 0, 255]));
    let mut output = Cursor::new(Vec::new());
    image
        .write_to(&mut output, image::ImageFormat::Png)
        .unwrap();
    assert!(matches!(
        image_asset(&output.into_inner()),
        Err(Error::TooLarge | Error::Unsupported)
    ));
}

#[test]
fn gallery_quota_rejects_before_reading_any_lazy_body() {
    let temp = Temp::new();
    let old = library(&temp.1).unwrap();
    let mut next = old.clone();
    for index in 0..=MAX_TOTAL_BYTES / MAX_FILE_BYTES {
        let hash = hex(ring::digest::digest(&ring::digest::SHA256, &index.to_le_bytes()).as_ref());
        next.items.push(Item {
            id: format!("i{index}"),
            name: "边界".into(),
            file: file_for(&hash, "png"),
            bytes: MAX_FILE_BYTES,
            sha256: hash,
            at: 0,
            tags: Vec::new(),
            pack_id: LOCAL_PACK.into(),
            category: DEFAULT_CATEGORY.into(),
            understanding: None,
            generated: None,
            reference_only: false,
            disabled: false,
            state_revision: 0,
            plugin_owner: None,
            source_url: None,
        });
    }
    let reads = std::cell::Cell::new(0);
    let asset = image_asset(&png(1)).unwrap();
    let bodies = std::iter::once_with(|| {
        reads.set(reads.get() + 1);
        Ok((&asset, png(1)))
    });
    assert!(matches!(
        publish_iter(&temp.1, &old, &mut next, bodies),
        Err(Error::Total)
    ));
    assert_eq!(reads.get(), 0);
    assert!(!manifest_path(&temp.1).exists());
    next.items.pop();
    quota(&next).unwrap();
}

#[test]
fn unsupported_flat_gallery_is_refused_without_overwriting_source() {
    let temp = Temp::new();
    let a = add_with_tags(&temp.1, "开心", &["猫猫".into()], &png(1)).unwrap();
    let b = add(&temp.1, "开心", &png(2)).unwrap();
    let old = serde_json::json!({"items":[{"name":a.name,"file":a.file,"bytes":a.bytes,"sha256":a.sha256,"at":a.at,"tags":a.tags},{"name":b.name,"file":b.file,"bytes":b.bytes,"sha256":b.sha256,"at":b.at}]});
    let bytes = serde_json::to_vec(&old).unwrap();
    fs::write(manifest_path(&temp.1), &bytes).unwrap();
    assert!(matches!(library(&temp.1), Err(Error::Corrupt)));
    assert!(edit_pack(&temp.1, LOCAL_PACK, "我的收藏", true).is_err());
    assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), bytes);
    assert_eq!(fs::read(dir(&temp.1).join(&a.file)).unwrap(), png(1));
    assert_eq!(fs::read(dir(&temp.1).join(&b.file)).unwrap(), png(2));
}

#[test]
fn incomplete_current_manifest_is_not_replaced_with_an_empty_library() {
    let temp = Temp::new();
    let library = serde_json::to_value(Library::default()).unwrap();
    for field in ["revision", "items", "packs", "rules"] {
        let mut incomplete = library.clone();
        incomplete.as_object_mut().unwrap().remove(field);
        let bytes = serde_json::to_vec(&incomplete).unwrap();
        fs::write(manifest_path(&temp.1), &bytes).unwrap();
        assert!(matches!(
            edit_pack(&temp.1, LOCAL_PACK, "收藏", true),
            Err(Error::Corrupt)
        ));
        assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), bytes);
    }
}

#[test]
fn chinese_categories_roundtrip_without_changing_membership_identity() {
    let temp = Temp::new();
    create_pack(&temp.1, "reactions", "日常表情").unwrap();
    let item = add_to(&temp.1, "reactions", "general", "打招呼", &[], &png(21)).unwrap();
    set_category(
        &temp.1,
        "reactions",
        Some("general"),
        "常用表情",
        "日常招呼",
    )
    .unwrap();
    let current = library(&temp.1).unwrap();
    assert_eq!(current.items[0].id, item.id);
    assert_eq!(current.items[0].category, "常用表情");
    let other = Temp::new();
    import_archive(
        &other.1,
        &export_pack(&temp.1, "reactions").unwrap(),
        None,
        None,
    )
    .unwrap();
    let imported = library(&other.1).unwrap();
    assert_eq!(imported.items[0].category, "常用表情");
    assert_eq!(read(&other.1, &imported.items[0].file).unwrap().0, png(21));
    let before = fs::read(manifest_path(&temp.1)).unwrap();
    for name in ["../常用", "常用/其他", ".隐藏", "常用.", "常用\\其他"] {
        assert!(set_category(&temp.1, "reactions", None, name, "非法路径").is_err());
        assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), before);
    }
}

#[test]
fn pack_archive_roundtrips_and_invalid_or_duplicate_installs_do_not_publish() {
    let temp = Temp::new();
    import_archive(&temp.1, &archive("reactions", &[]), None, None).unwrap();
    assert_eq!(
        library(&temp.1).unwrap().packs[1].maintainer.as_deref(),
        Some("legacy-maintainer")
    );
    let before = fs::read(manifest_path(&temp.1)).unwrap();
    assert!(matches!(
        import_archive(&temp.1, &archive("reactions", &[]), None, None),
        Err(Error::Conflict)
    ));
    for extra in [
        vec![("../outside.txt", b"escape".as_slice())],
        vec![(
            "arbitrary-folder/memes/happy/script.py",
            b"script".as_slice(),
        )],
        vec![(
            "arbitrary-folder/memes/unknown/a.png",
            b"bad image".as_slice(),
        )],
        vec![(
            "arbitrary-folder/memes/happy/nested/a.png",
            b"bad".as_slice(),
        )],
    ] {
        assert!(import_archive(&temp.1, &archive("invalid-pack", &extra), None, None).is_err());
        assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), before);
    }
    let exported = export_pack(&temp.1, "reactions").unwrap();
    let mut zip = zip::ZipArchive::new(Cursor::new(&exported)).unwrap();
    let manifest: serde_json::Value =
        serde_json::from_reader(zip.by_name("reactions/manifest.json").unwrap()).unwrap();
    assert!(
        manifest.get("maintainer").is_none(),
        "exports use the standard manifest fields"
    );
    let other = Temp::new();
    import_archive(&other.1, &exported, None, None).unwrap();
    let lib = library(&other.1).unwrap();
    assert_eq!(lib.items.len(), 1);
    assert_eq!(
        lib.packs[1].manifest.categories["happy"].description,
        "表达开心或成功"
    );
    assert_eq!(read(&other.1, &lib.items[0].file).unwrap().0, png(13));
    assert_eq!(library(&temp.1).unwrap().rules.default_packs, [LOCAL_PACK]);
}

#[test]
fn legacy_community_manifest_and_archive_above_sixty_four_mib_import_without_enabling_rules() {
    let temp = Temp::new();
    let source = Source {
        kind: "github".into(),
        repo: "synthetic/official-pack".into(),
        reference: "main".into(),
        subpath: ".".into(),
    };
    let mut manifest = serde_json::json!({
        "id":"legacy-community", "name":"Synthetic legacy pack", "version":"1.0.0",
        "description":"Compatible base pack", "maintainer":"synthetic-maintainer",
        "source":source, "license":"CC-BY-NC-SA-4.0", "tags":["starter"],
        "categories":{"happy":{"description":"表达开心"}}
    });
    let make_zip = |manifest: &serde_json::Value, padding: u64| {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zip.start_file("source-main/manifest.json", options)
            .unwrap();
        zip.write_all(&[0xef, 0xbb, 0xbf]).unwrap();
        zip.write_all(&serde_json::to_vec(manifest).unwrap())
            .unwrap();
        zip.start_file("source-main/memes/happy/smile.png", options)
            .unwrap();
        zip.write_all(&png(17)).unwrap();
        if padding > 0 {
            use std::io::Read;
            zip.start_file("source-main/archive-notes.bin", options)
                .unwrap();
            std::io::copy(&mut std::io::repeat(0).take(padding), &mut zip).unwrap();
        }
        zip.finish().unwrap().into_inner()
    };
    let bytes = make_zip(&manifest, 64 * 1024 * 1024);
    assert!(bytes.len() > 64 * 1024 * 1024 && bytes.len() < MAX_ARCHIVE_BYTES);
    let pack = import_archive(&temp.1, &bytes, Some(&source), Some("legacy-community")).unwrap();
    assert_eq!(pack.manifest.schema_version, 1);
    assert_eq!(pack.manifest.source, Some(source.clone()));
    assert_eq!(pack.maintainer.as_deref(), Some("synthetic-maintainer"));
    let lib = library(&temp.1).unwrap();
    assert_eq!(lib.items.len(), 1);
    assert_eq!(read(&temp.1, &lib.items[0].file).unwrap().0, png(17));
    assert_eq!(lib.rules.default_packs, [LOCAL_PACK]);
    let before = fs::read(manifest_path(&temp.1)).unwrap();
    manifest["id"] = serde_json::json!("invalid-version");
    for version in [
        serde_json::Value::Null,
        serde_json::json!(99),
        serde_json::json!(1.5),
    ] {
        manifest["schema_version"] = version;
        assert!(import_archive(&temp.1, &make_zip(&manifest, 0), None, None).is_err());
        assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), before);
    }
    manifest["schema_version"] = serde_json::json!(1);
    manifest["unknown_field"] = serde_json::json!("invalid");
    assert!(import_archive(&temp.1, &make_zip(&manifest, 0), None, None).is_err());
    assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), before);
    let exported = export_pack(&temp.1, "legacy-community").unwrap();
    let mut zip = zip::ZipArchive::new(Cursor::new(exported)).unwrap();
    let normalized: serde_json::Value =
        serde_json::from_reader(zip.by_name("legacy-community/manifest.json").unwrap()).unwrap();
    assert_eq!(normalized["schema_version"], 1);
    let mut stored: serde_json::Value = serde_json::from_slice(&before).unwrap();
    let held = stored["packs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|pack| pack["manifest"]["id"] == "legacy-community")
        .unwrap();
    held["manifest"]
        .as_object_mut()
        .unwrap()
        .remove("schema_version");
    fs::write(manifest_path(&temp.1), serde_json::to_vec(&stored).unwrap()).unwrap();
    assert!(matches!(library(&temp.1), Err(Error::Corrupt)));
}

#[test]
fn an_imported_jpg_name_with_valid_gif_content_keeps_bytes_and_exports_as_gif() {
    let temp = Temp::new();
    let image = image::RgbaImage::from_pixel(2, 2, image::Rgba([17, 0, 0, 255]));
    let mut gif = Cursor::new(Vec::new());
    image.write_to(&mut gif, image::ImageFormat::Gif).unwrap();
    let gif = gif.into_inner();
    let bytes = archive(
        "mislabeled",
        &[("arbitrary-folder/memes/happy/reaction.jpg", &gif)],
    );
    import_archive(&temp.1, &bytes, None, None).unwrap();
    let lib = library(&temp.1).unwrap();
    let item = lib
        .items
        .iter()
        .find(|item| item.name == "reaction")
        .unwrap();
    assert!(item.file.ends_with(".gif"));
    assert_eq!(read(&temp.1, &item.file).unwrap().0, gif);
    assert_eq!(lib.rules.default_packs, [LOCAL_PACK]);
    let mut zip =
        zip::ZipArchive::new(Cursor::new(export_pack(&temp.1, "mislabeled").unwrap())).unwrap();
    let mut exported = Vec::new();
    use std::io::Read;
    zip.by_name(&format!("mislabeled/memes/happy/{}.gif", item.id))
        .unwrap()
        .read_to_end(&mut exported)
        .unwrap();
    assert_eq!(exported, gif);
    let before = fs::read(manifest_path(&temp.1)).unwrap();
    assert!(matches!(
        import_archive(
            &temp.1,
            &archive(
                "invalid-image",
                &[("arbitrary-folder/memes/happy/broken.jpg", b"not an image"),]
            ),
            None,
            None
        ),
        Err(Error::Unsupported)
    ));
    assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), before);
}

#[test]
fn explicit_empty_disabled_and_ordered_group_rules_scope_candidate_sending() {
    let temp = Temp::new();
    for id in ["first", "second"] {
        create_pack(&temp.1, id, id).unwrap();
        add_to(
            &temp.1,
            id,
            "general",
            id,
            &[],
            &png(if id == "first" { 1 } else { 2 }),
        )
        .unwrap();
    }
    set_rules(
        &temp.1,
        Rules {
            default_packs: vec!["second".into(), "first".into()],
            groups: BTreeMap::from([
                (1, vec!["first".into()]),
                (2, vec!["second".into()]),
                (3, Vec::new()),
            ]),
        },
    )
    .unwrap();
    let one = catalog(&temp.1, Some(1));
    let two = catalog(&temp.1, Some(2));
    assert_eq!(one.keys, ["first:general"]);
    assert_eq!(two.keys, ["second:general"]);
    assert_eq!(
        catalog(&temp.1, None).keys,
        ["second:general", "first:general"]
    );
    assert!(catalog(&temp.1, Some(3)).keys.is_empty());
    assert!(one.read(&temp.1, "second:general").is_none());
    assert_eq!(one.read(&temp.1, "first:general").unwrap().1, png(1));
    let id = one.pick("first:general").unwrap().id;
    bulk_items(&temp.1, "first", &[id], Some(("second", "general"))).unwrap();
    assert!(
        one.read(&temp.1, "first:general").is_none(),
        "moved candidates cannot be resolved globally"
    );
    edit_pack(&temp.1, "second", "second", false).unwrap();
    assert!(catalog(&temp.1, Some(2)).keys.is_empty());
}

#[test]
fn shared_content_survives_deleting_a_reference_and_bulk_validation_is_atomic() {
    let temp = Temp::new();
    create_pack(&temp.1, "other", "Other").unwrap();
    let a = add(&temp.1, "开心", &png(4)).unwrap();
    let b = add_to(&temp.1, "other", "general", "same", &[], &png(4)).unwrap();
    assert_eq!(a.file, b.file);
    assert!(bulk_items(&temp.1, LOCAL_PACK, std::slice::from_ref(&b.id), None).is_err());
    assert_eq!(items(&temp.1).len(), 2);
    remove(&temp.1, &a.file).unwrap();
    assert_eq!(read(&temp.1, &b.file).unwrap().0, png(4));
    delete_pack(&temp.1, "other").unwrap();
    assert!(!dir(&temp.1).join(&b.file).exists());
}

#[test]
fn corrupt_metadata_and_fake_image_headers_do_not_overwrite_existing_state() {
    let temp = Temp::new();
    add(&temp.1, "正常", &png(8)).unwrap();
    assert!(add(&temp.1, "坏图", b"\x89PNG\r\n\x1a\nfake").is_err());
    fs::write(manifest_path(&temp.1), b"{invalid}").unwrap();
    assert!(matches!(add(&temp.1, "新图", &png(7)), Err(Error::Corrupt)));
    assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), b"{invalid}");
}

#[test]
fn category_edits_and_readding_moved_content_keep_distinct_memberships() {
    let temp = Temp::new();
    create_pack(&temp.1, "other", "Other").unwrap();
    let first = add(&temp.1, "开心", &png(9)).unwrap();
    bulk_items(
        &temp.1,
        LOCAL_PACK,
        std::slice::from_ref(&first.id),
        Some(("other", "general")),
    )
    .unwrap();
    let second = add(&temp.1, "开心", &png(9)).unwrap();
    assert_ne!(first.id, second.id);
    assert_eq!(first.file, second.file);
    set_category(
        &temp.1,
        "other",
        Some("general"),
        "happy",
        "表达喜悦\n和庆祝",
    )
    .unwrap();
    assert_eq!(
        library(&temp.1)
            .unwrap()
            .items
            .iter()
            .find(|item| item.id == first.id)
            .unwrap()
            .category,
        "happy"
    );
    assert_eq!(items(&temp.1).len(), 2);
}

#[test]
fn symlinks_and_expansion_quotas_are_refused_before_any_publication() {
    let temp = Temp::new();
    add(&temp.1, "原图", &png(2)).unwrap();
    let before = fs::read(manifest_path(&temp.1)).unwrap();
    let original = archive("symlink-pack", &[]);
    let mut reader = zip::ZipArchive::new(Cursor::new(original)).unwrap();
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..reader.len() {
        let mut file = reader.by_index(index).unwrap();
        let mut body = Vec::new();
        std::io::Read::read_to_end(&mut file, &mut body).unwrap();
        writer
            .start_file(file.name(), zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(&body).unwrap();
    }
    writer
        .add_symlink(
            "arbitrary-folder/link",
            "../outside",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    assert!(import_archive(&temp.1, &writer.finish().unwrap().into_inner(), None, None).is_err());
    let mut large = archive("quota-pack", &[("arbitrary-folder/notes.txt", b"notes")]);
    let entries = large
        .windows(4)
        .enumerate()
        .filter_map(|(index, bytes)| (bytes == b"PK\x01\x02").then_some(index))
        .collect::<Vec<_>>();
    let notes = entries[2];
    large[notes + 24..notes + 28].copy_from_slice(&(129u32 * 1024 * 1024).to_le_bytes());
    assert!(import_archive(&temp.1, &large, None, None).is_err());
    assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), before);
}

#[test]
fn broken_zip_checksums_are_invalid_input_and_keep_the_manifest() {
    let temp = Temp::new();
    add(&temp.1, "原图", &png(1)).unwrap();
    let before = fs::read(manifest_path(&temp.1)).unwrap();
    let mut bytes = archive("checksum-pack", &[]);
    let central = bytes
        .windows(4)
        .position(|part| part == b"PK\x01\x02")
        .unwrap();
    bytes[central + 16] ^= 1;
    let error = import_archive(&temp.1, &bytes, None, None).unwrap_err();
    assert_eq!(error.code(), "invalid_pack");
    assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), before);
}

#[test]
fn membership_tag_edits_do_not_change_another_reference_to_the_same_file() {
    let temp = Temp::new();
    create_pack(&temp.1, "other", "Other").unwrap();
    let first = add(&temp.1, "开心", &png(12)).unwrap();
    let second = add_to(&temp.1, "other", "general", "同一图片", &[], &png(12)).unwrap();
    assert_eq!(first.file, second.file);
    set_item_tags(&temp.1, &second.id, &["其他包".into()])
        .unwrap()
        .unwrap();
    let items = items(&temp.1);
    assert!(items
        .iter()
        .find(|item| item.id == first.id)
        .unwrap()
        .tags
        .is_empty());
    assert_eq!(
        items.iter().find(|item| item.id == second.id).unwrap().tags,
        ["其他包"]
    );
    assert_eq!(
        set_item_tags(&temp.1, &second.id, &[])
            .unwrap()
            .unwrap()
            .tags,
        Vec::<String>::new()
    );
}

#[test]
fn a_pack_manifest_missing_its_version_is_not_misread_as_a_flat_legacy_gallery() {
    let temp = Temp::new();
    create_pack(&temp.1, "other", "保留这个包").unwrap();
    let mut data = serde_json::to_value(library(&temp.1).unwrap()).unwrap();
    data.as_object_mut().unwrap().remove("version");
    let bytes = serde_json::to_vec(&data).unwrap();
    fs::write(manifest_path(&temp.1), &bytes).unwrap();
    assert!(matches!(
        create_pack(&temp.1, "new-pack", "新包"),
        Err(Error::Corrupt)
    ));
    assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), bytes);
}

mod understanding {
    use super::*;
    use crate::notify::stickers::understand::{
        self, Approval, CaptureInput, CaptureOutcome, ImageFacts, ImageSource, Perspective,
        SourceKind,
    };

    fn facts() -> ImageFacts {
        ImageFacts {
            visible_text: "我先睡了".into(),
            visual: "一只困倦的小猫".into(),
            suggested_usage: "表示困倦".into(),
            perspective: Perspective::SelfTarget,
        }
    }

    fn capture(store: &Store, group: u32, color: u8) -> CaptureOutcome {
        understand::capture_pending(
            store,
            true,
            CaptureInput {
                local_id: group,
                facts: facts(),
                source: ImageSource {
                    kind: SourceKind::Current,
                    text: "今晚又熬夜了".into(),
                },
            },
            &png(color),
            now(),
        )
        .unwrap()
    }

    fn queued(outcome: CaptureOutcome) -> String {
        let CaptureOutcome::Queued(id) = outcome else {
            panic!("expected queued, got {outcome:?}");
        };
        id
    }

    fn approve(store: &Store, id: &str, group_usage: &str, perspective: Perspective) -> Item {
        understand::approve(
            store,
            id,
            Approval {
                expected_revision: library(store).unwrap().revision,
                pack_id: LOCAL_PACK.into(),
                category: DEFAULT_CATEGORY.into(),
                name: "困猫".into(),
                tags: vec!["熬夜".into()],
                usage: group_usage.into(),
                perspective,
            },
        )
        .unwrap()
    }

    #[test]
    fn file_import_retains_reviewed_pending_and_preview_assets_and_group_rules() {
        let temp = Temp::new();
        let ordinary = add(&temp.1, "普通", &png(1)).unwrap();
        let approved_id = queued(capture(&temp.1, 1, 2));
        let learned = approve(&temp.1, &approved_id, "原群用途", Perspective::SelfTarget);
        queued(capture(&temp.1, 2, 3));
        let preview = Asset::from(&learned);
        mutate(&temp.1, |lib| {
            lib.packs[0]
                .resources
                .insert("previews/shared.png".into(), preview);
            lib.rules.groups.insert(1, Vec::new());
            lib.rules.groups.insert(2, vec![LOCAL_PACK.into()]);
            Ok(())
        })
        .unwrap();
        let before = library(&temp.1).unwrap();
        let path = temp.0.join("import.zip");
        fs::write(&path, archive("retained-pack", &[])).unwrap();
        import_archive_file(&temp.1, &path, None, None).unwrap();
        let after = library(&temp.1).unwrap();
        assert_eq!(after.rules, before.rules);
        assert_eq!(after.revision, before.revision + 1);
        assert_eq!(after.items.len(), before.items.len() + 1);
        assert_eq!(
            after.items.iter().find(|item| item.id == learned.id),
            Some(&learned)
        );
        assert_eq!(
            serde_json::to_value(&after.pending).unwrap(),
            serde_json::to_value(&before.pending).unwrap()
        );
        assert_eq!(after.packs[0].resources, before.packs[0].resources);
        for asset in assets(&before).values() {
            assert!(read_asset(&temp.1, asset).is_some());
        }
        assert_eq!(read(&temp.1, &ordinary.file).unwrap().0, png(1));
    }

    #[test]
    fn pending_review_keeps_its_group_binding_and_does_not_publish_a_profile_revision() {
        let temp = Temp::new();
        crate::notify::groups::discovered(&temp.1, "SYNTHETIC_OLD_GROUP", 1, "local").unwrap();
        let before = crate::notify::bot_profile::load(&temp.1).unwrap();
        let first = queued(capture(&temp.1, 1, 61));
        assert_eq!(crate::notify::bot_profile::load(&temp.1).unwrap(), before);
        let unchanged = queued(capture(&temp.1, 1, 62));
        approve(&temp.1, &unchanged, "原群使用", Perspective::Neutral);

        let mut roster = crate::notify::groups::load(&temp.1).unwrap();
        roster.groups[0].openid = "SYNTHETIC_NEW_GROUP".into();
        temp.1
            .write(
                crate::notify::groups::GROUPS_RECORD,
                serde_json::to_value(roster).unwrap(),
            )
            .unwrap();
        let lib = library(&temp.1).unwrap();
        let result = understand::approve(
            &temp.1,
            &first,
            Approval {
                expected_revision: lib.revision,
                pack_id: LOCAL_PACK.into(),
                category: DEFAULT_CATEGORY.into(),
                name: "旧群待审".into(),
                tags: vec![],
                usage: "不能变成新群的含义".into(),
                perspective: Perspective::Neutral,
            },
        );
        assert!(result.is_err());
        let after = library(&temp.1).unwrap();
        assert_eq!(after.revision, lib.revision);
        assert_eq!(after.items.len(), 1);
        assert!(after.pending.iter().any(|row| row.id == first));
        // Old intake must not suppress a newly observed image for the new group.
        let recollected = queued(capture(&temp.1, 1, 61));
        assert_ne!(recollected, first);
        approve(&temp.1, &recollected, "新群重新审核", Perspective::Neutral);
    }

    #[test]
    fn pending_without_binding_proof_can_be_discarded_but_not_approved() {
        let temp = Temp::new();
        let id = queued(capture(&temp.1, 1, 63));
        let mut lib = library(&temp.1).unwrap();
        let mut old = serde_json::to_value(&lib).unwrap();
        old["pending"][0]
            .as_object_mut()
            .unwrap()
            .remove("group_binding");
        fs::write(manifest_path(&temp.1), serde_json::to_vec(&old).unwrap()).unwrap();
        assert!(understand::approve(
            &temp.1,
            &id,
            Approval {
                expected_revision: lib.revision,
                pack_id: LOCAL_PACK.into(),
                category: DEFAULT_CATEGORY.into(),
                name: "旧格式".into(),
                tags: vec![],
                usage: "旧的待审记录".into(),
                perspective: Perspective::Neutral,
            }
        )
        .is_err());
        understand::reject(&temp.1, &id, lib.revision).unwrap();
        lib = library(&temp.1).unwrap();
        assert!(lib.pending.is_empty() && lib.items.is_empty());
    }

    #[test]
    fn deselecting_a_pack_does_not_forget_its_reviewed_group_meanings() {
        let temp = Temp::new();
        crate::notify::groups::discovered(&temp.1, "SYNTHETIC_MEANING_GROUP", 1, "local").unwrap();
        let queued = queued(capture(&temp.1, 1, 64));
        let item = approve(
            &temp.1,
            &queued,
            "只有原群确认过的含义",
            Perspective::Neutral,
        );
        edit_pack(&temp.1, LOCAL_PACK, "停用的收藏", false).unwrap();
        let mut roster = crate::notify::groups::load(&temp.1).unwrap();
        roster.groups[0].openid = "SYNTHETIC_REPLACEMENT_GROUP".into();
        temp.1
            .write(
                crate::notify::groups::GROUPS_RECORD,
                serde_json::to_value(roster).unwrap(),
            )
            .unwrap();
        edit_pack(&temp.1, LOCAL_PACK, "改名仍不能重新归属", false).unwrap();
        set_rules(
            &temp.1,
            Rules {
                default_packs: vec![],
                groups: Default::default(),
            },
        )
        .unwrap();
        assert!(!crate::notify::bot_profile::resources_allowed(&temp.1));
        edit_pack(&temp.1, LOCAL_PACK, "重新启用仍需旧群证明", true).unwrap();
        assert!(!crate::notify::bot_profile::resources_allowed(&temp.1));
        assert!(remove(&temp.1, &item.file).unwrap());
        assert!(crate::notify::bot_profile::resources_allowed(&temp.1));
    }

    #[test]
    fn only_current_gallery_version_is_accepted_without_automatic_conversion() {
        let temp = Temp::new();
        for version in [1, 2, 3, 4, 5, 7] {
            let mut value = serde_json::to_value(Library::default()).unwrap();
            value["version"] = version.into();
            let original = serde_json::to_vec(&value).unwrap();
            fs::write(manifest_path(&temp.1), &original).unwrap();
            assert!(matches!(library(&temp.1), Err(Error::Corrupt)));
            assert!(create_pack(&temp.1, "fresh", "新包").is_err());
            assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), original);
        }
    }

    #[test]
    fn empty_current_gallery_retains_explicitly_empty_rules_after_writes() {
        let temp = Temp::new();
        let original =
            br#"{"version":6,"revision":0,"items":[],"packs":[],"rules":{"default_packs":[],"groups":{}}}"#;
        fs::write(manifest_path(&temp.1), original).unwrap();
        assert!(library(&temp.1).unwrap().packs.is_empty());
        create_pack(&temp.1, "fresh", "新包").unwrap();
        assert_eq!(library(&temp.1).unwrap().version, LIBRARY_VERSION);
        assert!(library(&temp.1).unwrap().rules.default_packs.is_empty());
    }

    #[test]
    fn prehashed_capture_reuses_original_identity_and_keeps_validation_and_off_boundary() {
        let temp = Temp::new();
        let input = |local_id| CaptureInput {
            local_id,
            facts: facts(),
            source: ImageSource {
                kind: SourceKind::Current,
                text: "熬夜".into(),
            },
        };
        assert_eq!(
            understand::capture_pending_hashed(
                &temp.1,
                false,
                input(0),
                b"invalid",
                "invalid",
                now(),
                || true
            )
            .unwrap(),
            CaptureOutcome::Disabled
        );
        assert!(!manifest_path(&temp.1).exists());
        let bytes = png(16);
        let hash = hex(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref());
        assert!(understand::capture_pending_hashed(
            &temp.1,
            true,
            input(1),
            b"invalid",
            &hash,
            now(),
            || true
        )
        .is_err());
        assert!(understand::capture_pending_hashed(
            &temp.1,
            true,
            input(1),
            &bytes,
            "invalid",
            now(),
            || true
        )
        .is_err());
        assert!(!manifest_path(&temp.1).exists());
        queued(
            understand::capture_pending_hashed(
                &temp.1,
                true,
                input(1),
                &bytes,
                &hash,
                now(),
                || true,
            )
            .unwrap(),
        );
        assert_eq!(capture(&temp.1, 1, 16), CaptureOutcome::Duplicate);
        queued(capture(&temp.1, 2, 16));
        let lib = library(&temp.1).unwrap();
        assert_eq!(lib.pending[0].asset, lib.pending[1].asset);
        assert_eq!(lib.pending[0].asset.sha256, hash);
        assert_eq!(read(&temp.1, lib.pending[0].file()).unwrap().0, bytes);
    }

    #[test]
    fn a_cancelled_capture_waiting_for_the_mutation_lock_never_publishes() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Arc,
        };
        let temp = Temp::new();
        let store = Arc::clone(&temp.1);
        let allowed = Arc::new(AtomicBool::new(true));
        let lease = Arc::clone(&allowed);
        let bytes = png(6);
        let hash = hex(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref());
        let held = MUTATION.lock().unwrap_or_else(|error| error.into_inner());
        let (ready, began) = mpsc::channel();
        let capture = std::thread::spawn(move || {
            ready.send(()).unwrap();
            understand::capture_pending_hashed(
                &store,
                true,
                CaptureInput {
                    local_id: 1,
                    facts: facts(),
                    source: ImageSource {
                        kind: SourceKind::Current,
                        text: "熬夜".into(),
                    },
                },
                &bytes,
                &hash,
                now(),
                || lease.load(Ordering::Acquire),
            )
        });
        began.recv().unwrap();
        allowed.store(false, Ordering::Release);
        drop(held);
        assert_eq!(capture.join().unwrap().unwrap(), CaptureOutcome::Cancelled);
        assert!(!manifest_path(&temp.1).exists());
        assert!(!dir(&temp.1).exists());
    }

    #[test]
    fn cancellation_at_publication_keeps_expired_rows_and_assets_untouched() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let temp = Temp::new();
        queued(capture(&temp.1, 1, 3));
        let mut lib = library(&temp.1).unwrap();
        lib.pending[0].first_seen_at = now() - understand::PENDING_TTL - 1;
        lib.pending[0].expires_at = lib.pending[0].first_seen_at + understand::PENDING_TTL;
        let old = serde_json::to_vec(&lib).unwrap();
        fs::write(manifest_path(&temp.1), &old).unwrap();
        let bytes = png(7);
        let hash = hex(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref());
        let guards = AtomicUsize::new(0);
        let result = understand::capture_pending_hashed(
            &temp.1,
            true,
            CaptureInput {
                local_id: 1,
                facts: facts(),
                source: ImageSource {
                    kind: SourceKind::Current,
                    text: "熬夜".into(),
                },
            },
            &bytes,
            &hash,
            now(),
            || guards.fetch_add(1, Ordering::AcqRel) == 0,
        )
        .unwrap();
        assert_eq!(result, CaptureOutcome::Cancelled);
        assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), old);
        assert_eq!(
            fs::read(dir(&temp.1).join(lib.pending[0].file())).unwrap(),
            png(3)
        );
        assert!(!dir(&temp.1).join(file_for(&hash, "png")).exists());
    }

    #[test]
    fn off_does_not_decode_read_or_write_even_with_a_corrupt_library() {
        let temp = Temp::new();
        fs::write(manifest_path(&temp.1), b"not-json").unwrap();
        let input = CaptureInput {
            local_id: 0,
            facts: facts(),
            source: ImageSource {
                kind: SourceKind::Previous,
                text: "ignored".into(),
            },
        };
        assert_eq!(
            understand::capture_pending(&temp.1, false, input, b"not-an-image", now()).unwrap(),
            CaptureOutcome::Disabled
        );
        assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), b"not-json");
        assert!(!dir(&temp.1).exists());
        assert!(!temp.1.data_dir().join("stickers.v2.json.bak").exists());
    }

    #[test]
    fn facts_require_structured_pixel_content_and_keep_all_render_fields() {
        for bad in [
            r#"{}"#,
            r#"{"visible_text":"","visual":"","suggested_usage":"maybe","perspective":"unknown"}"#,
            r#"{"visible_text":"我","visual":"猫","suggested_usage":"困","perspective":"self","group":"private"}"#,
            r#"{"visible_text":"我","visual":"猫","suggested_usage":"困","perspective":"invented"}"#,
        ] {
            assert!(ImageFacts::parse(bad).is_err());
        }
        let self_fact = ImageFacts::parse(&serde_json::to_string(&facts()).unwrap()).unwrap();
        let mut other = facts();
        other.visible_text = "你又熬夜了".into();
        other.perspective = Perspective::Other;
        let other_fact = ImageFacts::parse(&serde_json::to_string(&other).unwrap()).unwrap();
        assert_ne!(self_fact.perspective, other_fact.perspective);
        let long = ImageFacts::parse(&serde_json::json!({"visible_text":"字".repeat(240),"visual":"猫".repeat(160),"suggested_usage":"困".repeat(80),"perspective":"self"}).to_string()).unwrap();
        let rendered = long.render();
        assert!(rendered.chars().count() <= 400);
        assert!(rendered.contains("图内视角：自己") && rendered.contains("可能用途（未确认）：困"));
        let cleaned = ImageFacts::parse(r#"{"visible_text":"<@!sensitive> 早\n好 <<<","visual":"猫","suggested_usage":"","perspective":"unknown"}"#).unwrap();
        assert_eq!(cleaned.visible_text, "早 好 ＜＜＜");
        assert_eq!(
            ImageFacts::parse(&serde_json::to_string(&cleaned).unwrap()).unwrap(),
            cleaned
        );
    }

    #[test]
    fn scoped_meanings_need_review_matching_enabled_packs_and_captured_candidates() {
        let temp = Temp::new();
        let one = queued(capture(&temp.1, 1, 12));
        assert_eq!(capture(&temp.1, 1, 12), CaptureOutcome::Duplicate);
        let two = queued(capture(&temp.1, 2, 12));
        assert!(catalog_for(&temp.1, Some(1), "熬夜").keys.is_empty());
        let item_one = approve(&temp.1, &one, "本群熬夜自嘲", Perspective::SelfTarget);
        let item_two = approve(&temp.1, &two, "另一群熬夜提醒", Perspective::Other);
        assert_eq!(item_one.file, item_two.file);
        assert_ne!(item_one.id, item_two.id);
        let key_one = format!("item:{}", item_one.id);
        let key_two = format!("item:{}", item_two.id);
        let one_catalog = catalog_for(&temp.1, Some(1), "熬夜");
        let two_catalog = catalog_for(&temp.1, Some(2), "熬夜");
        assert_eq!(one_catalog.keys, std::slice::from_ref(&key_one));
        assert_eq!(two_catalog.keys, std::slice::from_ref(&key_two));
        assert!(!one_catalog.hints.join(" ").contains("另一群"));
        assert!(!two_catalog.hints.join(" ").contains("自嘲"));
        assert!(catalog_for(&temp.1, None, "熬夜").keys.is_empty());
        assert!(catalog_for(&temp.1, Some(3), "熬夜").keys.is_empty());
        assert!(catalog_for(&temp.1, Some(1), "").keys.is_empty());
        assert!(catalog_for(&temp.1, Some(1), "天气晴朗").keys.is_empty());
        assert!(one_catalog.read(&temp.1, &key_two).is_none());
        assert!(one_catalog.read(&temp.1, "local:general").is_none());
        assert!(by_name(&temp.1, "困猫").is_none());
        assert!(by_key(&temp.1, "熬夜").is_none());
        assert_eq!(
            understand::reviewed_for_hash(&temp.1, 1, &item_one.sha256)
                .unwrap()
                .usage,
            "本群熬夜自嘲"
        );
        assert!(understand::reviewed_for_hash(&temp.1, 3, &item_one.sha256).is_none());

        // Unrelated new pending rows do not invalidate an already offered item.
        queued(capture(&temp.1, 3, 21));
        assert_eq!(one_catalog.read(&temp.1, &key_one).unwrap().1, png(12));
        understand::edit_meaning(
            &temp.1,
            &item_one.id,
            library(&temp.1).unwrap().revision,
            "改过的熬夜用途",
            Perspective::Other,
        )
        .unwrap();
        assert!(one_catalog.read(&temp.1, &key_one).is_none());
        let fresh = catalog_for(&temp.1, Some(1), "熬夜");
        edit_pack(&temp.1, LOCAL_PACK, "收藏", false).unwrap();
        assert!(fresh.read(&temp.1, &key_one).is_none());
        assert!(catalog_for(&temp.1, Some(1), "熬夜").keys.is_empty());
        assert!(understand::reviewed_for_hash(&temp.1, 1, &item_one.sha256).is_none());
        edit_pack(&temp.1, LOCAL_PACK, "收藏", true).unwrap();
        let fresh = catalog_for(&temp.1, Some(1), "熬夜");
        set_rules(
            &temp.1,
            Rules {
                default_packs: vec![LOCAL_PACK.into()],
                groups: BTreeMap::from([(1, Vec::new())]),
            },
        )
        .unwrap();
        assert!(fresh.read(&temp.1, &key_one).is_none());
        assert!(catalog_for(&temp.1, Some(1), "熬夜").keys.is_empty());
    }

    #[test]
    fn approval_preserves_pack_selection_and_conflicts_leave_pending_and_bytes_unchanged() {
        let temp = Temp::new();
        create_pack(&temp.1, "waiting", "未启用").unwrap();
        edit_pack(&temp.1, "waiting", "未启用", false).unwrap();
        let pending = queued(capture(&temp.1, 1, 8));
        let before = fs::read(manifest_path(&temp.1)).unwrap();
        let lib = library(&temp.1).unwrap();
        let decision = |revision| Approval {
            expected_revision: revision,
            pack_id: "waiting".into(),
            category: "general".into(),
            name: "困猫".into(),
            tags: vec![],
            usage: "熬夜自嘲".into(),
            perspective: Perspective::SelfTarget,
        };
        assert!(matches!(
            understand::approve(&temp.1, &pending, decision(lib.revision - 1)),
            Err(Error::RevisionConflict)
        ));
        assert!(matches!(
            understand::reject(&temp.1, &pending, lib.revision - 1),
            Err(Error::RevisionConflict)
        ));
        assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), before);
        let approved = understand::approve(&temp.1, &pending, decision(lib.revision)).unwrap();
        let after = library(&temp.1).unwrap();
        assert!(after.pending.is_empty());
        assert_eq!(after.rules, lib.rules);
        assert!(
            !after
                .packs
                .iter()
                .find(|pack| pack.manifest.id == "waiting")
                .unwrap()
                .enabled
        );
        assert!(catalog_for(&temp.1, Some(1), "熬夜").keys.is_empty());
        assert_eq!(capture(&temp.1, 1, 8), CaptureOutcome::Duplicate);
        assert_eq!(read(&temp.1, &approved.file).unwrap().0, png(8));
    }

    #[test]
    fn learned_ranking_is_deterministic_bounded_and_never_rotates_generic_categories() {
        let temp = Temp::new();
        for color in 0..12 {
            let pending = queued(capture(&temp.1, 1, color));
            approve(&temp.1, &pending, "熬夜自嘲", Perspective::SelfTarget);
        }
        let first = catalog_for(&temp.1, Some(1), "今天熬夜");
        let second = catalog_for(&temp.1, Some(1), "今天熬夜");
        assert_eq!(first.keys.len(), understand::MAX_LEARNED_CANDIDATES);
        assert_eq!(first.keys, second.keys);
        assert!(
            first
                .hints
                .iter()
                .map(|line| line.chars().count() + 3)
                .sum::<usize>()
                <= PROMPT_CHARS
        );
        assert!(first.keys.iter().all(|key| key.starts_with("item:")));
        for key in &first.keys {
            assert_eq!(first.pick(key).unwrap().id, first.pick(key).unwrap().id);
        }
        let ordinary = add(&temp.1, "普通", &png(1)).unwrap();
        let catalog = catalog_for(&temp.1, Some(1), "熬夜");
        assert_eq!(catalog.pick("local:general").unwrap().id, ordinary.id);
    }

    #[test]
    fn pending_capacity_and_expiry_prune_before_admission_and_preserve_shared_assets() {
        let temp = Temp::new();
        for color in 0..understand::MAX_PENDING_PER_GROUP as u8 {
            queued(capture(&temp.1, 1, color));
        }
        let before = fs::read(manifest_path(&temp.1)).unwrap();
        assert_eq!(capture(&temp.1, 1, 99), CaptureOutcome::Full);
        assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), before);
        let ordinary = add(&temp.1, "共用图片", &png(0)).unwrap();
        let mut lib = library(&temp.1).unwrap();
        for row in &mut lib.pending {
            row.first_seen_at = now() - understand::PENDING_TTL - 1;
            row.expires_at = now() - 1;
        }
        fs::write(manifest_path(&temp.1), serde_json::to_vec(&lib).unwrap()).unwrap();
        let expired_file = lib.pending[1].file().to_owned();
        queued(capture(&temp.1, 1, 99));
        assert_eq!(library(&temp.1).unwrap().pending.len(), 1);
        assert_eq!(read(&temp.1, &ordinary.file).unwrap().0, png(0));
        assert!(!dir(&temp.1).join(expired_file).exists());

        // Content shared by two groups is accounted once and retained until
        // the final pending, membership or preview reference disappears.
        let temp = Temp::new();
        let first = queued(capture(&temp.1, 1, 44));
        let second = queued(capture(&temp.1, 2, 44));
        let lib = library(&temp.1).unwrap();
        assert_eq!(
            understand::pending_bytes(&lib.pending),
            png(44).len() as u64
        );
        let file = lib.pending[0].file().to_owned();
        let asset = lib.pending[0].asset.clone();
        mutate(&temp.1, |lib| {
            lib.packs[0]
                .resources
                .insert("previews/shared.png".into(), asset);
            Ok(())
        })
        .unwrap();
        understand::reject(&temp.1, &first, library(&temp.1).unwrap().revision).unwrap();
        let approved = approve(&temp.1, &second, "熬夜自嘲", Perspective::SelfTarget);
        bulk_items(&temp.1, LOCAL_PACK, &[approved.id], None).unwrap();
        assert!(
            read(&temp.1, &file).is_some(),
            "preview is still a live reference"
        );
        delete_pack(&temp.1, LOCAL_PACK).unwrap();
        assert!(!dir(&temp.1).join(file).exists());
    }

    #[test]
    fn global_and_unique_byte_limits_skip_capture_without_evicting_library_members() {
        let temp = Temp::new();
        let ordinary = add(&temp.1, "保留", &png(255)).unwrap();
        for group in 1..=8 {
            for color in 0..16 {
                queued(capture(&temp.1, group, color));
            }
        }
        let before = fs::read(manifest_path(&temp.1)).unwrap();
        assert_eq!(capture(&temp.1, 9, 99), CaptureOutcome::Full);
        assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), before);
        assert_eq!(read(&temp.1, &ordinary.file).unwrap().0, png(255));
        let mut rows = library(&temp.1).unwrap().pending;
        rows.truncate((understand::MAX_PENDING_BYTES / MAX_FILE_BYTES) as usize);
        for row in &mut rows {
            row.asset.bytes = MAX_FILE_BYTES;
        }
        assert!(understand::pending_quota(&rows).is_ok());
        let mut extra = rows[0].clone();
        extra.local_id = 2;
        rows.push(extra);
        assert!(
            understand::pending_quota(&rows).is_ok(),
            "same asset is counted once"
        );
        rows.last_mut().unwrap().asset.file = "additional.png".into();
        assert!(understand::pending_quota(&rows).is_err());
    }

    #[test]
    fn scoped_data_cannot_be_downgraded_or_exported_as_an_unscoped_pack() {
        let temp = Temp::new();
        let ordinary = add(&temp.1, "普通", &png(1)).unwrap();
        let pending = queued(capture(&temp.1, 1, 2));
        let learned = approve(&temp.1, &pending, "私有熬夜含义", Perspective::SelfTarget);
        let exported = export_pack(&temp.1, LOCAL_PACK).unwrap();
        let mut zip = zip::ZipArchive::new(Cursor::new(exported)).unwrap();
        let files = zip.file_names().map(str::to_owned).collect::<Vec<_>>();
        assert!(files.iter().any(|name| name.contains(&ordinary.id)));
        assert!(!files.iter().any(|name| name.contains(&learned.id)));
        for name in files.into_iter().filter(|name| name.ends_with(".json")) {
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut zip.by_name(&name).unwrap(), &mut bytes).unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains("私有"));
        }
        let mut raw = serde_json::to_value(library(&temp.1).unwrap()).unwrap();
        raw["version"] = serde_json::json!(2);
        let downgraded = serde_json::to_vec(&raw).unwrap();
        fs::write(manifest_path(&temp.1), &downgraded).unwrap();
        assert!(matches!(library(&temp.1), Err(Error::Corrupt)));
        assert!(catalog_for(&temp.1, Some(1), "熬夜").keys.is_empty());
        assert!(edit_pack(&temp.1, LOCAL_PACK, "拒绝", true).is_err());
        assert_eq!(fs::read(manifest_path(&temp.1)).unwrap(), downgraded);
    }
}
