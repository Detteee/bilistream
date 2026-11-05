use super::*;
use super::super::{library, read, Rules};
use crate::notify::test_support::TestStore;
use std::fs;
use std::io::{SeekFrom, Write};

fn png(color: u8) -> Vec<u8> {
    let image = image::RgbaImage::from_pixel(2, 2, image::Rgba([color, 0, 0, 255]));
    let mut buffer = Cursor::new(Vec::new());
    image
        .write_to(&mut buffer, image::ImageFormat::Png)
        .unwrap();
    buffer.into_inner()
}

fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    writer.start_file("root/manifest.json", options).unwrap();
    writer
        .write_all(
            &serde_json::to_vec(&PackManifest::local(
                "bounded-pack",
                "测试包",
                "happy",
                "表达开心",
            ))
            .unwrap(),
        )
        .unwrap();
    for (path, bytes) in files {
        writer.start_file(*path, options).unwrap();
        writer.write_all(bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
#[ignore = "requires the pinned original Kipfel ZIP via KIPFEL_ARCHIVE"]
fn kipfel_original_archive_preserves_every_image_hash_categories_and_rules() {
    let path =
        std::env::var_os("KIPFEL_ARCHIVE").expect("set KIPFEL_ARCHIVE to the pinned original ZIP");
    let mut input = File::open(&path).unwrap();
    assert_eq!(input.metadata().unwrap().len(), 327_867_553);
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buffer = [0; 64 * 1024];
    loop {
        let count = input.read(&mut buffer).unwrap();
        if count == 0 {
            break;
        }
        digest.update(&buffer[..count]);
    }
    assert_eq!(
        super::super::hex(digest.finish().as_ref()),
        "e642efed99fb87b8658edcafea2bb27a06698b7bc59293438c114dd26156e412"
    );
    drop(input);
    let temp = TestStore::new("kipfel-original");
    let rules = Rules {
        default_packs: vec![super::super::LOCAL_PACK.into()],
        groups: BTreeMap::from([(1, Vec::new()), (2, vec![super::super::LOCAL_PACK.into()])]),
    };
    super::super::set_rules(&temp.1, rules.clone()).unwrap();
    let source = Source {
        kind: "github".into(),
        repo: "momo-OwO-qwq/astrbot-meme-pack-kipfel".into(),
        reference: "master".into(),
        subpath: ".".into(),
    };
    let pack = import_archive_file(&temp.1, Path::new(&path), Some(&source), None).unwrap();
    assert_eq!(pack.manifest.categories.len(), 11);
    assert_eq!(pack.manifest.source, Some(source));
    let lib = library(&temp.1).unwrap();
    assert_eq!(lib.items.len(), 285);
    assert_eq!(
        lib.items.iter().map(|item| item.bytes).sum::<u64>(),
        329_871_524
    );
    assert_eq!(lib.rules, rules);
    let mut original = ZipArchive::new(BufReader::new(File::open(path).unwrap())).unwrap();
    let mut verified = HashSet::new();
    for index in 0..original.len() {
        let entry = original.by_index(index).unwrap();
        let entry_path = entry.name().to_owned();
        if entry.is_dir() || !entry_path.contains("/memes/") {
            continue;
        }
        drop(entry);
        let bytes = read_entry(&mut original, index, super::super::MAX_FILE_BYTES).unwrap();
        let sha256 =
            super::super::hex(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref());
        let relative = entry_path.split_once("/memes/").unwrap().1;
        let (category, filename) = relative.split_once('/').unwrap();
        let name = filename
            .rsplit_once('.')
            .unwrap()
            .0
            .chars()
            .take(super::super::MAX_LABEL_CHARS)
            .collect::<String>();
        let item = lib
            .items
            .iter()
            .find(|item| item.category == category && item.name == name && item.sha256 == sha256)
            .unwrap();
        assert_eq!(read(&temp.1, &item.file).unwrap().0, bytes);
        assert!(verified.insert(item.id.clone()));
    }
    assert_eq!(verified.len(), 285);
    println!("Kipfel import: {} original images, {} categories, {} bytes; every SHA-256 and existing rule verified", verified.len(), pack.manifest.categories.len(), lib.items.iter().map(|item| item.bytes).sum::<u64>());
}

#[test]
fn filename_double_dots_are_preserved_and_traversal_components_rejected() {
    let temp = TestStore::new("sticker-double-dot");
    let bytes = png(13);
    let input = archive(&[("root/memes/happy/靠近哈气..png", &bytes)]);
    let path = temp.0.join("readonly.zip");
    fs::write(&path, &input).unwrap();
    let mut permissions = fs::metadata(&path).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&path, permissions).unwrap();
    import_archive_file(&temp.1, &path, None, None).unwrap();
    let lib = library(&temp.1).unwrap();
    assert_eq!(lib.items[0].name, "靠近哈气.");
    assert_eq!(read(&temp.1, &lib.items[0].file).unwrap().0, bytes);
    assert_eq!(fs::read(&path).unwrap(), input);
    for path in [
        "../outside",
        "memes/../escape.png",
        "memes/./image.png",
        "memes//image.png",
        "/image.png",
        "a\\image.png",
    ] {
        assert!(relative_path(path).is_err(), "{path}");
    }
}

#[test]
fn failed_second_pass_removes_only_new_assets_and_keeps_the_manifest_and_rules() {
    let temp = TestStore::new("sticker-two-pass-rollback");
    super::super::add(&temp.1, "原图", &png(1)).unwrap();
    let before = fs::read(super::super::manifest_path(&temp.1)).unwrap();
    let old = library(&temp.1).unwrap();
    let input = archive(&[
        ("root/memes/happy/a.png", &png(21)),
        ("root/memes/happy/z.png", &png(22)),
    ]);
    let metadata = Cell::new(true);
    let mut zip = super::super::archive::open(
        Cursor::new(&input),
        &metadata,
        MAX_ARCHIVE_BYTES,
        MAX_ENTRIES,
    )
    .unwrap();
    let mut prepared = prepare(&mut zip, None, None, MAX_ARCHIVE_BYTES as u64).unwrap();
    let first_asset = prepared.blobs[0].asset.clone();
    let last = prepared.blobs.last_mut().unwrap();
    last.asset.sha256 = "0".repeat(64);
    assert!(matches!(
        publish_prepared(&temp.1, &mut zip, prepared),
        Err(Error::Invalid(_))
    ));
    assert!(!super::super::dir(&temp.1).join(first_asset.file).exists());
    assert_eq!(
        fs::read(super::super::manifest_path(&temp.1)).unwrap(),
        before
    );
    assert_eq!(library(&temp.1).unwrap().rules, old.rules);
    assert_eq!(read(&temp.1, &old.items[0].file).unwrap().0, png(1));
}

#[test]
fn corrupt_unselected_members_and_false_sizes_fail_before_publication() {
    let temp = TestStore::new("sticker-all-entry-validation");
    super::super::add(&temp.1, "原图", &png(1)).unwrap();
    let before = fs::read(super::super::manifest_path(&temp.1)).unwrap();
    let input = archive(&[
        ("root/memes/happy/a.png", &png(21)),
        ("root/readme.txt", b"unchanged text"),
    ]);
    let (data, central) = {
        let mut zip = ZipArchive::new(Cursor::new(&input)).unwrap();
        let entry = zip.by_name("root/readme.txt").unwrap();
        (
            entry.data_start().unwrap() as usize,
            entry.central_header_start() as usize,
        )
    };
    let mut corrupt = input.clone();
    corrupt[data] ^= 1;
    let mut false_size = input;
    false_size[central + 24..central + 28].copy_from_slice(&1u32.to_le_bytes());
    for bytes in [corrupt, false_size] {
        assert!(import_archive(&temp.1, &bytes, None, None).is_err());
        assert_eq!(
            fs::read(super::super::manifest_path(&temp.1)).unwrap(),
            before
        );
    }
}

#[test]
fn export_capacity_is_enforced_while_writing_without_changing_the_gallery() {
    let temp = TestStore::new("sticker-export-limit");
    import_archive(
        &temp.1,
        &archive(&[("root/memes/happy/a.png", &png(21))]),
        None,
        None,
    )
    .unwrap();
    let before = fs::read(super::super::manifest_path(&temp.1)).unwrap();
    assert!(matches!(
        export_pack_limited(&temp.1, "bounded-pack", 200),
        Err(Error::Invalid(_))
    ));
    assert_eq!(
        fs::read(super::super::manifest_path(&temp.1)).unwrap(),
        before
    );
    let result = export_pack(&temp.1, "bounded-pack").unwrap();
    assert!(ZipArchive::new(Cursor::new(result)).is_ok());
}

#[test]
fn file_and_manual_archive_limits_apply_before_reading_payloads() {
    let temp = TestStore::new("sticker-file-limit");
    let path = temp.0.join("oversized.zip");
    let mut file = File::create(&path).unwrap();
    file.set_len(MAX_COMMUNITY_ARCHIVE_BYTES as u64 + 1)
        .unwrap();
    let error = import_archive_file(&temp.1, &path, None, None).unwrap_err();
    assert!(matches!(error, Error::Invalid(message) if message.contains("512 MiB")));
    file.set_len(MAX_ARCHIVE_BYTES as u64 + 1).unwrap();
    file.seek(SeekFrom::Start(0)).unwrap();
    let error = import_reader(&temp.1, file, None, None, MAX_ARCHIVE_BYTES).unwrap_err();
    assert!(matches!(error, Error::Invalid(message) if message.contains("128 MiB")));
    assert!(library(&temp.1).unwrap().items.is_empty());
}

#[test]
fn manual_compressed_archive_can_expand_above_128_mib_but_never_above_512_mib() {
    let temp = TestStore::new("sticker-expanded-limit");
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    writer.start_file("root/manifest.json", options).unwrap();
    writer
        .write_all(
            &serde_json::to_vec(&PackManifest::local(
                "expanded-pack",
                "测试包",
                "happy",
                "表达开心",
            ))
            .unwrap(),
        )
        .unwrap();
    writer
        .start_file("root/memes/happy/a.png", options)
        .unwrap();
    writer.write_all(&png(21)).unwrap();
    writer.start_file("root/notes.bin", options).unwrap();
    std::io::copy(
        &mut std::io::repeat(0).take(MAX_ARCHIVE_BYTES as u64 + 1),
        &mut writer,
    )
    .unwrap();
    let mut bytes = writer.finish().unwrap().into_inner();
    assert!(bytes.len() < 1024 * 1024);
    import_archive(&temp.1, &bytes, None, None).unwrap();
    assert_eq!(library(&temp.1).unwrap().items.len(), 1);
    let before = fs::read(super::super::manifest_path(&temp.1)).unwrap();
    let central = {
        let mut archive = ZipArchive::new(Cursor::new(&bytes)).unwrap();
        let central = archive
            .by_name("root/notes.bin")
            .unwrap()
            .central_header_start() as usize;
        central
    };
    bytes[central + 24..central + 28]
        .copy_from_slice(&((MAX_EXPANDED_BYTES + 1) as u32).to_le_bytes());
    assert!(
        matches!(import_archive(&temp.1, &bytes, None, None), Err(Error::Invalid(message)) if message.contains("解压后最多 512 MiB"))
    );
    assert_eq!(
        fs::read(super::super::manifest_path(&temp.1)).unwrap(),
        before
    );
}
