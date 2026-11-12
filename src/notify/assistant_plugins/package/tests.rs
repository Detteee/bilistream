use super::*;
use std::io::{Cursor, Read, Write};

use crate::notify::assistant_plugins::source;
use serde_json::json;
use zip::write::SimpleFileOptions;

fn archive(transform: impl FnOnce(&mut BTreeMap<String, Vec<u8>>)) -> Vec<u8> {
    let descriptor = SourceDescriptor {
        id: "fixture-source".into(),
        kind: "bluedafeiyu_archive_v1".into(),
        base_url: "https://xn--pssy23gqgbz2d718b.com/".into(),
        catalogue_url: "https://xn--pssy23gqgbz2d718b.com/archive-data.json".into(),
        allowed_media_origins: vec![
            "https://xn--pssy23gqgbz2d718b.com".into(),
            "https://raw.githubusercontent.com".into(),
        ],
        character_mappings: vec![source::CharacterMapping {
            source_character_id: "deepseek".into(),
            character_id: "deepseek.whale".into(),
            work_slugs: vec![],
        }],
    };
    let profile = Profile {
        id: "deepseek.whale".into(),
        name: "鲸鱼娘".into(),
        aliases: vec!["大肥鱼".into()],
        context_aliases: vec![],
        description: "独立安装的角色资料，具体版本以来源为准。".into(),
        sources: vec![crate::notify::llm::characters::profiles::Source {
            id: "site".into(),
            url: "https://xn--pssy23gqgbz2d718b.com/zh-hant/characters/deepseek.html".into(),
            version: "fixture".into(),
        }],
        variants: vec![],
    };
    let source = serde_json::to_vec(&descriptor).unwrap();
    let body = serde_json::to_vec(&profile).unwrap();
    let manifest = json!({
        "schema_version":1,"id":"fixture.characters","name":"资料插件","version":"1.0.0",
        "description":"完整作品库来源","author":"测试","homepage":"https://xn--pssy23gqgbz2d718b.com/",
        "minimum_reader":7,"source":{"path":"source.json","sha256":fingerprint(&source)},
        "profiles":[{"path":"characters/deepseek.json","sha256":fingerprint(&body)}],"files":[]
    });
    let mut members = BTreeMap::from([
        (
            "manifest.json".into(),
            serde_json::to_vec(&manifest).unwrap(),
        ),
        ("source.json".into(), source),
        ("characters/deepseek.json".into(), body),
    ]);
    transform(&mut members);
    let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in members {
        writer
            .start_file(name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(&bytes).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
fn independent_zip_has_valid_typed_profiles_and_stable_archive_digest() {
    let bytes = archive(|_| {});
    let package = parse(&bytes).unwrap();
    assert_eq!(package.manifest.id, "fixture.characters");
    assert_eq!(package.profiles.len(), 1);
    assert_eq!(package.profiles[0].id, "deepseek.whale");
    assert_eq!(package.digest, fingerprint(&bytes));
}

#[test]
fn undeclared_paths_wrong_hash_and_unsupported_plugin_contract_are_rejected() {
    let extra = archive(|members| {
        members.insert("executable.py".into(), b"print('unexpected')".to_vec());
    });
    assert!(parse(&extra).is_err());
    let traversal = archive(|members| {
        members.insert("../outside.txt".into(), b"escape".to_vec());
    });
    assert!(parse(&traversal).is_err());
    let modified = archive(|members| {
        members
            .get_mut("characters/deepseek.json")
            .unwrap()
            .push(b' ');
    });
    assert!(parse(&modified).is_err());
    let wrong_reader = archive(|members| {
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&members["manifest.json"]).unwrap();
        manifest["minimum_reader"] = json!(200);
        members.insert(
            "manifest.json".into(),
            serde_json::to_vec(&manifest).unwrap(),
        );
    });
    assert!(parse(&wrong_reader).is_err());
    let oversized = vec![0; MAX_ARCHIVE_BYTES + 1];
    assert!(matches!(parse(&oversized), Err(Error::Capacity(_))));
}

#[test]
fn published_character_package_types_cannot_point_to_unrelated_profiles() {
    let mut package = parse(&archive(|_| {})).unwrap();
    package.source.character_mappings[0].character_id = "missing.character".into();
    assert!(package.validate().is_err());
    package = parse(&archive(|_| {})).unwrap();
    package.profiles[0].description = "x".repeat(9000);
    assert!(package.validate().is_err());
}

#[test]
#[ignore = "build independent ZIP and set BILISTREAM_CHARACTER_PACKAGE to its path"]
fn reviewed_external_artifact_parses_with_twenty_four_profiles_and_preserved_aliases() {
    let path = std::env::var("BILISTREAM_CHARACTER_PACKAGE").unwrap();
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .unwrap()
        .take(MAX_ARCHIVE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .unwrap();
    let package = parse(&bytes).unwrap();
    assert_eq!(package.manifest.id, "bluedafeiyu.characters");
    assert_eq!(package.profiles.len(), 24);
    assert!(!package
        .profiles
        .iter()
        .any(|profile| ["other", "owner-picks", "git"].contains(&profile.id.as_str())));
    let gemini = package
        .profiles
        .iter()
        .find(|profile| profile.id == "gemini.cat")
        .unwrap();
    assert!(gemini.context_aliases.contains(&"哈基米".into()));
    assert!(!gemini.aliases.contains(&"猫".into()));
    assert!(package.profiles.iter().all(|profile| profile
        .variants
        .iter()
        .all(|variant| variant.reference.is_none())));
}
