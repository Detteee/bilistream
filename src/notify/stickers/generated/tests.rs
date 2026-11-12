use super::*;
use crate::notify::{bot_profile, config::NotifyConfig, groups, store};
use crate::notify::test_support::TestStore;
use serde_json::json;

fn fixture() -> TestStore {
    let fixture = TestStore::new("generated-gallery");
    let mut config = NotifyConfig::default();
    config.qq.app_id = "generated-test-app".into();
    store::save_config(&fixture.1, &config, None).unwrap();
    fixture
        .1
        .write(
            groups::GROUPS_RECORD,
            json!({"groups":[
                {"local_id":1,"openid":"group-one","present":true,"assistant":true},
                {"local_id":2,"openid":"group-two","present":true,"assistant":true}
            ]}),
        )
        .unwrap();
    set_rules(
        &fixture.1,
        Rules {
            default_packs: Vec::new(),
            groups: BTreeMap::from([(1, vec![LOCAL_PACK.into()]), (2, vec![LOCAL_PACK.into()])]),
        },
    )
    .unwrap();
    bot_profile::seed(&fixture.1).unwrap();
    fixture
}

fn png() -> Vec<u8> {
    let mut output = Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(2, 2, image::Rgba([23, 45, 67, 255]))
        .write_to(&mut output, image::ImageFormat::Png)
        .unwrap();
    output.into_inner()
}

fn reservation(store: &Store, message: &str) -> Reservation {
    let group_binding = binding(store, 1).unwrap();
    Reservation {
        operation_id: operation_id(1, &group_binding, message),
        local_id: 1,
        group_binding,
        request_digest: "a".repeat(64),
        model: "fixture-image".into(),
        provider_id: "fixture".into(),
    }
}

fn sent_image(store: &Store, message: &str, handles: &[String]) -> String {
    let request = reservation(store, message);
    let operation = request.operation_id.clone();
    assert!(reserve(store, request, 3, now(), &|| true).unwrap());
    dispatch(store, &operation, &"b".repeat(64), Vec::new(), &|| true).unwrap();
    complete(store, &operation, "测试生成图", &png(), &|| true).unwrap();
    sent(store, &operation, handles, &|| true).unwrap();
    operation
}

#[test]
fn private_artifacts_preserve_resources_until_exact_group_adoption() {
    let fixture = fixture();
    let before = bot_profile::load(&fixture.1)
        .unwrap()
        .unwrap()
        .send_revision;
    let request = reservation(&fixture.1, "generation-1");
    let operation = request.operation_id.clone();
    for phase in 0..4 {
        match phase {
            0 => assert!(reserve(&fixture.1, request.clone(), 3, now(), &|| true).unwrap()),
            1 => dispatch(
                &fixture.1,
                &operation,
                &"b".repeat(64),
                vec![Reference {
                    id: "role_1".into(),
                    sha256: "c".repeat(64),
                    character: Some(CharacterSource {
                        design: None,
                        id: "fixture.role".into(),
                        profile_revision: 7,
                        variant: "original".into(),
                        association: Some(AssociationSource {
                            entry_id: "fixture.association".into(),
                            revision: 8,
                        }),
                    }),
                }],
                &|| true,
            )
            .unwrap(),
            2 => {
                complete(&fixture.1, &operation, "测试生成图", &png(), &|| true).unwrap();
            }
            _ => sent(
                &fixture.1,
                &operation,
                &["accepted-id".into(), "accepted-ref".into()],
                &|| true,
            )
            .unwrap(),
        }
        assert_eq!(
            bot_profile::load(&fixture.1)
                .unwrap()
                .unwrap()
                .send_revision,
            before
        );
        assert!(bot_profile::resources_allowed(&fixture.1));
        assert!(catalog(&fixture.1, Some(1)).keys.is_empty());
        let library = library(&fixture.1).unwrap();
        if phase > 0 {
            let source = library.generated_artifacts[0].references[0]
                .character
                .as_ref()
                .unwrap();
            assert_eq!(source.profile_revision, 7);
            assert_eq!(source.variant, "original");
            assert_eq!(source.association.as_ref().unwrap().revision, 8);
        }
        if let Some(asset) = &library.generated_artifacts[0].asset {
            assert!(
                read(&fixture.1, &asset.file).is_none(),
                "unadopted pixels stay private"
            );
        }
    }
    assert!(adopt(&fixture.1, 2, &["accepted-id".into()], &|| true).is_err());
    assert!(adopt(&fixture.1, 1, &["unknown".into()], &|| true).is_err());
    assert!(adopt(&fixture.1, 1, &["accepted-id".into()], &|| false).is_err());
    let approved = adopt(&fixture.1, 1, &["accepted-ref".into()], &|| true).unwrap();
    assert!(approved.inserted && approved.available);
    let key = format!("item:{}", library(&fixture.1).unwrap().items[0].id);
    assert_eq!(
        catalog(&fixture.1, Some(1))
            .read(&fixture.1, &key)
            .unwrap()
            .1,
        png()
    );
    assert!(catalog(&fixture.1, Some(2)).keys.is_empty());
    assert!(catalog(&fixture.1, None).keys.is_empty());
    assert!(
        bot_profile::load(&fixture.1)
            .unwrap()
            .unwrap()
            .send_revision
            > before
    );
    assert!(bot_profile::resources_allowed(&fixture.1));
    let exported = export_pack(&fixture.1, LOCAL_PACK).unwrap();
    let mut archive = zip::ZipArchive::new(Cursor::new(exported)).unwrap();
    assert!(!(0..archive.len()).any(|index| archive
        .by_index(index)
        .unwrap()
        .name()
        .starts_with("memes/")));
}

#[test]
fn duplicate_concurrent_adoption_and_delete_preserve_one_tombstone() {
    let fixture = fixture();
    sent_image(&fixture.1, "generation-2", &["accepted-2".into()]);
    let (first, second) = std::thread::scope(|scope| {
        let first = scope.spawn(|| adopt(&fixture.1, 1, &["accepted-2".into()], &|| true).unwrap());
        let second =
            scope.spawn(|| adopt(&fixture.1, 1, &["accepted-2".into()], &|| true).unwrap());
        (first.join().unwrap(), second.join().unwrap())
    });
    assert_ne!(first.inserted, second.inserted);
    let library = library(&fixture.1).unwrap();
    assert_eq!(library.items.len(), 1);
    assert_eq!(library.generated_artifacts[0].phase, Phase::Consumed);
    assert!(remove(&fixture.1, &library.items[0].file).unwrap());
    let replay = adopt(&fixture.1, 1, &["accepted-2".into()], &|| true).unwrap();
    assert!(!replay.inserted && !replay.available);
    assert!(super::super::library(&fixture.1).unwrap().items.is_empty());
}

#[test]
fn reservations_are_durable_nonrefundable_and_receipts_expire() {
    let fixture = fixture();
    let request = reservation(&fixture.1, "unknown-outcome");
    let operation = request.operation_id.clone();
    assert!(reserve(&fixture.1, request.clone(), 1, now(), &|| true).unwrap());
    assert!(!reserve(&fixture.1, request, 1, now(), &|| true).unwrap());
    dispatch(&fixture.1, &operation, &"d".repeat(64), Vec::new(), &|| {
        true
    })
    .unwrap();
    failed(&fixture.1, &operation, &|| true).unwrap();
    assert!(reserve(
        &fixture.1,
        reservation(&fixture.1, "different"),
        1,
        now(),
        &|| true
    )
    .is_err());
    assert!(
        dispatch(&fixture.1, &operation, &"d".repeat(64), Vec::new(), &|| {
            true
        })
        .is_err()
    );
    assert_eq!(
        library(&fixture.1).unwrap().generated_artifacts[0].phase,
        Phase::Failed
    );
    let encoded = fs::read(manifest_path(&fixture.1)).unwrap();
    let decoded: Library = serde_json::from_slice(&encoded).unwrap();
    assert_eq!(decoded.generated_artifacts[0].operation_id, operation);
    assert_eq!(decoded.generated_artifacts[0].phase, Phase::Failed);
    let mut downgraded: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
    downgraded["version"] = json!(3);
    crate::config::write_file_atomic(
        &manifest_path(&fixture.1),
        &serde_json::to_vec(&downgraded).unwrap(),
    )
    .unwrap();
    assert!(library(&fixture.1).is_err());
}

#[test]
fn original_scope_and_asset_hash_are_rechecked_at_adoption() {
    let fixture = fixture();
    sent_image(&fixture.1, "corrupt-image", &["accepted-corrupt".into()]);
    let library = library(&fixture.1).unwrap();
    let asset = library.generated_artifacts[0].asset.as_ref().unwrap();
    crate::config::write_file_atomic(&dir(&fixture.1).join(&asset.file), b"replacement").unwrap();
    assert!(adopt(&fixture.1, 1, &["accepted-corrupt".into()], &|| true).is_err());
    crate::config::write_file_atomic(&dir(&fixture.1).join(&asset.file), &png()).unwrap();
    let mut roster = groups::load(&fixture.1).unwrap();
    roster.groups[0].openid = "replacement-group".into();
    fixture
        .1
        .write(groups::GROUPS_RECORD, serde_json::to_value(roster).unwrap())
        .unwrap();
    assert!(adopt(&fixture.1, 1, &["accepted-corrupt".into()], &|| true).is_err());
    assert!(super::super::library(&fixture.1).unwrap().items.is_empty());
}

#[test]
fn adopted_file_read_closes_after_group_rebind() {
    let fixture = fixture();
    sent_image(&fixture.1, "rebind-file", &["rebind-message".into()]);
    adopt(&fixture.1, 1, &["rebind-message".into()], &|| true).unwrap();
    let file = library(&fixture.1).unwrap().items[0].file.clone();
    assert!(read(&fixture.1, &file).is_some());
    let mut roster = groups::load(&fixture.1).unwrap();
    roster.groups[0].openid = "rebound-group".into();
    fixture
        .1
        .write(groups::GROUPS_RECORD, serde_json::to_value(roster).unwrap())
        .unwrap();
    assert!(read(&fixture.1, &file).is_none());
    assert!(catalog(&fixture.1, Some(1)).keys.is_empty());
}

#[test]
fn expired_quote_and_second_writer_without_local_receipt_cannot_adopt() {
    let fixture = fixture();
    sent_image(&fixture.1, "expired", &["expired-message".into()]);
    let mut library = library(&fixture.1).unwrap();
    library.generated_artifacts[0].created_at = now().saturating_sub(TTL + 1);
    library.generated_artifacts[0].expires_at = library.generated_artifacts[0].created_at + TTL;
    crate::config::write_file_atomic(
        &manifest_path(&fixture.1),
        &serde_json::to_vec(&library).unwrap(),
    )
    .unwrap();
    assert!(adopt(&fixture.1, 1, &["expired-message".into()], &|| true).is_err());
    let other = super::tests::fixture();
    assert!(adopt(&other.1, 1, &["expired-message".into()], &|| true).is_err());
    assert!(super::super::library(&other.1).unwrap().items.is_empty());
}
