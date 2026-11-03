use super::*;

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
fn legacy_upgrade_keeps_names_tags_multiple_images_and_a_backup() {
    let temp = Temp::new();
    let a = add_with_tags(&temp.1, "开心", &["猫猫".into()], &png(1)).unwrap();
    let b = add(&temp.1, "开心", &png(2)).unwrap();
    let old = serde_json::json!({"items":[{"name":a.name,"file":a.file,"bytes":a.bytes,"sha256":a.sha256,"at":a.at,"tags":a.tags},{"name":b.name,"file":b.file,"bytes":b.bytes,"sha256":b.sha256,"at":b.at}]});
    let bytes = serde_json::to_vec(&old).unwrap();
    fs::write(manifest_path(&temp.1), &bytes).unwrap();
    let loaded = library(&temp.1).unwrap();
    assert_eq!(loaded.items.len(), 2);
    assert!(catalog(&temp.1, Some(1)).keys.contains(&"猫猫".into()));
    assert_eq!(loaded.items[0].tags, ["猫猫"]);
    edit_pack(&temp.1, LOCAL_PACK, "我的收藏", true).unwrap();
    assert_eq!(
        fs::read(temp.1.data_dir().join("stickers.v1.json.bak")).unwrap(),
        bytes
    );
    assert_eq!(library(&temp.1).unwrap().version, 2);
    assert!(read(&temp.1, &a.file).is_some() && read(&temp.1, &b.file).is_some());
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
