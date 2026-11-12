use super::*;
use crate::notify::{
    bot_profile, group_send,
    qq::token::TokenCache,
    store,
    test_support::{MockQq, TestStore},
};
use serde_json::json;

const PLUGIN: &str = "test-characters";

fn key(store: &Store, id: &str) -> learning::OperationKey {
    learning::OperationKey {
        epoch: learning::lifecycle_state(store)
            .unwrap()
            .unwrap()
            .operation_epoch,
        id: id.into(),
    }
}

fn fixture(label: &str) -> TestStore {
    let fixture = TestStore::new(label);
    bot_profile::activate_lifecycle(&fixture.1, &|| true).unwrap();
    plugins::execute_guarded(
        &fixture.1,
        &plugins::WriteRequest {
            operation: key(&fixture.1, "plugins_initialize"),
            expected_revision: 0,
            command: plugins::Command::Initialize {
                expected_config_revision: store::load_config(&fixture.1).unwrap().1.unwrap_or(0),
            },
        },
        &|| true,
    )
    .unwrap();
    let mut conn = knowledge::open(&fixture.1).unwrap();
    let tx = conn.transaction().unwrap();
    let mut registry = plugins::registry_in(&tx).unwrap().unwrap();
    registry.plugins.insert(
        PLUGIN.into(),
        plugins::InstalledPlugin {
            id: PLUGIN.into(),
            name: "来源测试".into(),
            kind: "characters".into(),
            origin: "external".into(),
            version: "1.0".into(),
            description: String::new(),
            author: String::new(),
            homepage: String::new(),
            installed: true,
            enabled: true,
            revision: 1,
            generation: 1,
            digest: "a".repeat(64),
            settings: None,
            characters: BTreeMap::new(),
        },
    );
    registry.revision += 1;
    plugins::save_in(&tx, PluginRecord::Registry(registry)).unwrap();
    let profile = crate::notify::llm::characters::profiles::Profile {
        id: "test.cat".into(),
        name: "测试角色".into(),
        aliases: vec![],
        context_aliases: vec![],
        description: "插件来源候选".into(),
        sources: vec![crate::notify::llm::characters::profiles::Source {
            id: "source".into(),
            url: "https://example.com/character".into(),
            version: "1".into(),
        }],
        variants: vec![],
    };
    let descriptor = plugins::source::SourceDescriptor {
        id: "test-source".into(),
        kind: "bluedafeiyu_archive_v1".into(),
        base_url: "https://xn--pssy23gqgbz2d718b.com/".into(),
        catalogue_url: "https://xn--pssy23gqgbz2d718b.com/archive-data.json".into(),
        allowed_media_origins: vec!["https://xn--pssy23gqgbz2d718b.com/".into()],
        character_mappings: vec![plugins::source::CharacterMapping {
            source_character_id: "gemini".into(),
            character_id: profile.id.clone(),
            work_slugs: vec![],
        }],
    };
    for candidate in [None, Some(profile)] {
        plugins::save_in(
            &tx,
            PluginRecord::Source(plugins::PluginSource {
                plugin_id: PLUGIN.into(),
                character_id: candidate
                    .as_ref()
                    .map_or_else(String::new, |value| value.id.clone()),
                revision: 1,
                updated_at: crate::storage::now(),
                descriptor: descriptor.clone(),
                digest: candidate
                    .as_ref()
                    .map_or_else(|| learning::hash_json(&descriptor), learning::hash_json),
                profile: candidate,
            }),
        )
        .unwrap();
    }
    plugins::save_in(&tx, PluginRecord::Artwork(Box::new(artwork_fixture()))).unwrap();
    tx.commit().unwrap();
    fixture
}

fn artwork_fixture() -> plugins::AdoptedArtwork {
    serde_json::from_value(json!({
        "id":plugins::artwork_id("test-source", "work-one"), "source_id":"test-source", "work_id":"work-one", "slug":"work-one",
        "catalogue_stamp":"b".repeat(64), "content_digest":"c".repeat(64), "revision":1, "generation":1,
        "updated_at":crate::storage::now(), "plugin_id":PLUGIN, "enabled":true, "deleted":false,
        "roles":[], "name":"完整的来源标题", "description":"完整的来源说明", "types":["meme"], "tags":[],
        "author":"原作者", "submission_credit":"投稿者", "work_url":"https://example.com/work-one",
        "original_source_url":"https://example.com/original", "preview_url":"https://example.com/preview.webp",
        "original_url":"https://example.com/original.gif", "license":"unknown", "license_note":"保留来源说明", "reference":null
    })).unwrap()
}

fn png() -> Vec<u8> {
    let mut output = Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(2, 2, image::Rgba([20, 40, 50, 255]))
        .write_to(&mut output, image::ImageFormat::Png)
        .unwrap();
    output.into_inner()
}

fn request(store: &Store, id: &str, bytes: &[u8]) -> ImportRequest {
    let artwork = artwork_fixture();
    let identity = ImportIdentity {
        plugin_id: PLUGIN.into(),
        plugin_generation: 1,
        artwork_id: artwork.id,
        source_id: artwork.source_id,
        work_id: artwork.work_id,
        content_digest: artwork.content_digest,
        pack_id: LOCAL_PACK.into(),
        category: LEGACY_CATEGORY.into(),
        name: "来源梗图".into(),
        tags: vec!["开心".into()],
        sha256: image_asset(bytes).unwrap().sha256,
    };
    ImportRequest {
        request_digest: learning::hash_json(&("plugin_write", &identity)),
        identity,
        operation: key(store, id),
        artwork_generation: 1,
        expected_gallery_revision: library(store).unwrap().revision,
    }
}

fn commit_receipt(store: &Store, request: &ImportRequest) {
    let mut conn = knowledge::open(store).unwrap();
    let tx = conn.transaction().unwrap();
    learning::operation_finish_in(
        &tx,
        &request.operation,
        "plugin_write",
        &request.identity,
        learning::OperationResult::PluginChanged {
            plugin_id: PLUGIN.into(),
            revision: 2,
            generation: 1,
            affected_count: 1,
            outcome_digest: "d".repeat(64),
            import: Some(Box::new(plugins::PluginImportReceipt {
                identity: request.identity.clone(),
                artwork_generation: request.artwork_generation,
            })),
        },
    )
    .unwrap();
    tx.commit().unwrap();
}

fn imported(store: &Store, id: &str, bytes: &[u8]) -> (ImportRequest, Item) {
    let request = request(store, id, bytes);
    stage(store, &request, bytes, &|| true).unwrap();
    commit_receipt(store, &request);
    let item = promote(store, &request.operation, &|| true).unwrap();
    (request, item)
}

fn toggle(store: &Arc<Store>, enabled: bool, operation: &str) {
    let registry = plugins::registry(store).unwrap().unwrap();
    let preview = plugins::impact(store, PLUGIN).unwrap();
    plugins::execute_guarded(
        store,
        &plugins::WriteRequest {
            operation: key(store, operation),
            expected_revision: registry.plugins[PLUGIN].revision,
            command: plugins::Command::Toggle {
                plugin_id: PLUGIN.into(),
                enabled,
                impact_hash: Some(preview["impact_hash"].as_str().unwrap().into()),
            },
        },
        &|| true,
    )
    .unwrap();
}

fn uninstall(store: &Arc<Store>, disposition: plugins::Disposition) {
    let preview = plugins::impact(store, PLUGIN).unwrap();
    plugins::execute_guarded(
        store,
        &plugins::WriteRequest {
            operation: key(store, "uninstall_source"),
            expected_revision: preview["expected_revision"].as_u64().unwrap(),
            command: plugins::Command::Uninstall {
                plugin_id: PLUGIN.into(),
                impact_hash: preview["impact_hash"].as_str().unwrap().into(),
                mode: disposition,
                dispositions: BTreeMap::new(),
            },
        },
        &|| true,
    )
    .unwrap();
}

#[test]
fn staged_import_needs_its_exact_receipt_and_preserves_rules_and_independent_members() {
    let fixture = fixture("plugin-gallery-stage");
    let store = &fixture.1;
    let bytes = png();
    let independent = add_to(store, LOCAL_PACK, LEGACY_CATEGORY, "来源梗图", &[], &bytes).unwrap();
    let rules = library(store).unwrap().rules;
    let request = request(store, "first_import", &bytes);
    let staged = stage(store, &request, &bytes, &|| true).unwrap();
    assert_ne!(staged.id, independent.id);
    assert_eq!(staged.file, independent.file);
    assert!(!visible(store, &staged));
    assert!(promote(store, &request.operation, &|| true).is_err());
    let revision = library(store).unwrap().revision;
    assert_eq!(stage(store, &request, &bytes, &|| true).unwrap(), staged);
    assert_eq!(library(store).unwrap().revision, revision);
    commit_receipt(store, &request);
    let promoted = promote(store, &request.operation, &|| true).unwrap();
    assert!(visible(store, &promoted));
    assert_eq!(library(store).unwrap().rules, rules);
    assert!(promoted.understanding.is_none());
    assert_eq!(
        promoted.source_url.as_deref(),
        Some("https://example.com/work-one")
    );
    let revision = library(store).unwrap().revision;
    assert_eq!(
        promote(store, &request.operation, &|| true).unwrap(),
        promoted
    );
    assert_eq!(library(store).unwrap().revision, revision);
    let readded = add_to(store, LOCAL_PACK, LEGACY_CATEGORY, "来源梗图", &[], &bytes).unwrap();
    assert_eq!(readded.id, independent.id);
    assert_eq!(library(store).unwrap().items.len(), 2);
    let exported = export_pack(store, LOCAL_PACK).unwrap();
    let mut archive = zip::ZipArchive::new(Cursor::new(exported)).unwrap();
    let images = (0..archive.len())
        .filter(|index| archive.by_index(*index).unwrap().name().ends_with(".png"))
        .count();
    assert_eq!(images, 1);
}

#[test]
fn ownership_is_a_monotonic_manifest_fence_and_stale_targets_do_not_stage() {
    let fixture = fixture("plugin-gallery-fence");
    let store = &fixture.1;
    let bytes = png();
    let mut request = request(store, "manifest_import", &bytes);
    request.expected_gallery_revision += 1;
    assert!(matches!(
        stage(store, &request, &bytes, &|| true),
        Err(Error::RevisionConflict)
    ));
    assert!(library(store).unwrap().items.is_empty());
    request.expected_gallery_revision = 0;
    stage(store, &request, &bytes, &|| true).unwrap();
    let original = fs::read(manifest_path(store)).unwrap();
    let mut downgraded: serde_json::Value = serde_json::from_slice(&original).unwrap();
    assert_eq!(downgraded["version"], 6);
    downgraded["version"] = json!(5);
    fs::write(
        manifest_path(store),
        serde_json::to_vec(&downgraded).unwrap(),
    )
    .unwrap();
    assert!(matches!(library(store), Err(Error::Corrupt)));
    fs::write(manifest_path(store), &original).unwrap();
    commit_receipt(store, &request);
    promote(store, &request.operation, &|| true).unwrap();
    uninstall(store, plugins::Disposition::Keep);
    let result = reconcile(store, PLUGIN, &|| true).unwrap();
    assert_eq!(result.detached, 1);
    assert_eq!(library(store).unwrap().version, 6);
    assert!(library(store).unwrap().items[0].plugin_owner.is_none());
    assert_eq!(
        library(store).unwrap().items[0].source_url.as_deref(),
        Some("https://example.com/work-one")
    );
}

#[test]
fn disable_then_enable_does_not_revalidate_a_captured_catalog() {
    let fixture = fixture("plugin-gallery-generations");
    let store = &fixture.1;
    let bytes = png();
    let (_, item) = imported(store, "catalog_import", &bytes);
    let independent = add(store, "独立", &bytes).unwrap();
    let catalog = catalog(store, None);
    assert!(bot_profile::resources_allowed(store));
    assert!(catalog.item_current(store, &item));
    toggle(store, false, "source_off");
    assert!(bot_profile::resources_allowed(store));
    assert!(!catalog.item_current(store, &item));
    assert!(catalog.item_current(store, &independent));
    assert!(!super::super::catalog(store, None)
        .keys
        .contains(&"来源梗图".into()));
    toggle(store, true, "source_on");
    assert!(bot_profile::resources_allowed(store));
    assert!(!catalog.item_current(store, &item));
    assert!(super::super::catalog(store, None).item_current(store, &item));
}

#[test]
fn uninstall_delete_removes_only_owned_members_and_retains_shared_bytes() {
    let fixture = fixture("plugin-gallery-delete");
    let store = &fixture.1;
    let bytes = png();
    let (_, item) = imported(store, "delete_import", &bytes);
    let independent = add(store, "独立", &bytes).unwrap();
    uninstall(store, plugins::Disposition::Delete);
    assert!(!visible(store, &item));
    assert!(visible(store, &independent));
    let result = reconcile(store, PLUGIN, &|| true).unwrap();
    assert_eq!(result.deleted, 1);
    let library = library(store).unwrap();
    assert_eq!(library.items.as_slice(), std::slice::from_ref(&independent));
    assert_eq!(read(store, &independent.file).unwrap().0, bytes);
}

#[test]
fn lost_stage_and_disabled_promotion_stay_unavailable() {
    let fixture = fixture("plugin-gallery-pending");
    let store = &fixture.1;
    let bytes = png();
    let request = request(store, "pending_import", &bytes);
    stage(store, &request, &bytes, &|| true).unwrap();
    commit_receipt(store, &request);
    toggle(store, false, "before_promote_off");
    toggle(store, true, "before_promote_on");
    assert!(matches!(
        promote(store, &request.operation, &|| true),
        Err(Error::RevisionConflict)
    ));
    assert!(
        !status(store, &request.operation)
            .unwrap()
            .unwrap()
            .plugin_owner
            .unwrap()
            .ready
    );
    assert!(catalog(store, None).keys.is_empty());
}

#[test]
fn only_uncommitted_original_stage_can_be_cancelled() {
    let fixture = fixture("plugin-cancel-stage");
    let bytes = png();
    let staged = request(&fixture.1, "cancel_original_stage", &bytes);
    stage(&fixture.1, &staged, &bytes, &|| true).unwrap();
    let revision = library(&fixture.1).unwrap().revision;
    assert!(cancel_staged(&fixture.1, &staged.operation, revision - 1, &|| true).is_err());
    assert!(status(&fixture.1, &staged.operation).unwrap().is_some());
    cancel_staged(&fixture.1, &staged.operation, revision, &|| true).unwrap();
    assert!(status(&fixture.1, &staged.operation).unwrap().is_none());
    assert!(matches!(
        learning::operation_receipt(&fixture.1, &staged.operation),
        Err(learning::Error::NotFound)
    ));
    let committed = request(&fixture.1, "cancel_committed_refused", &bytes);
    stage(&fixture.1, &committed, &bytes, &|| true).unwrap();
    commit_receipt(&fixture.1, &committed);
    assert!(cancel_staged(
        &fixture.1,
        &committed.operation,
        library(&fixture.1).unwrap().revision,
        &|| true
    )
    .is_err());
    assert!(status(&fixture.1, &committed.operation).unwrap().is_some());
}

#[test]
fn originals_keep_gif_frames_and_invalid_bodies_never_stage() {
    let fixture = fixture("plugin-gallery-original-gif");
    let store = &fixture.1;
    let mut bytes = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
        encoder
            .set_repeat(image::codecs::gif::Repeat::Infinite)
            .unwrap();
        for color in [[200, 10, 20, 255], [10, 20, 200, 255]] {
            encoder
                .encode_frame(image::Frame::from_parts(
                    image::RgbaImage::from_pixel(2, 2, image::Rgba(color)),
                    0,
                    0,
                    image::Delay::from_numer_denom_ms(100, 1),
                ))
                .unwrap();
        }
    }
    let (_, item) = imported(store, "gif_import", &bytes);
    assert!(item.file.ends_with(".gif"));
    assert_eq!(read(store, &item.file).unwrap().0, bytes);
    use image::AnimationDecoder;
    let frames = image::codecs::gif::GifDecoder::new(Cursor::new(bytes.clone()))
        .unwrap()
        .into_frames()
        .collect_frames()
        .unwrap();
    assert_eq!(frames.len(), 2);
    let before = library(store).unwrap().revision;
    let request = request(store, "invalid_import", &bytes);
    assert!(matches!(
        stage(store, &request, b"GIF89a-invalid", &|| true),
        Err(Error::Unsupported)
    ));
    let oversized = vec![0; MAX_FILE_BYTES as usize + 1];
    assert!(matches!(
        stage(store, &request, &oversized, &|| true),
        Err(Error::TooLarge)
    ));
    assert_eq!(library(store).unwrap().revision, before);
    assert_eq!(library(store).unwrap().items.len(), 1);
}

#[test]
fn independent_character_pins_are_reported_and_protect_the_last_scoped_copy() {
    use crate::notify::llm::characters::{self, Association, Depiction};
    let fixture = fixture("plugin-gallery-pins");
    let store = &fixture.1;
    bot_profile::initialize_characters(store, &key(store, "pin_characters"), &|| true).unwrap();
    let bytes = png();
    let (_, item) = imported(store, "pin_import", &bytes);
    let receipt = characters::save_managed_guarded(
        store,
        Association::Asset {
            sha256: item.sha256.clone(),
            depicted: vec![Depiction {
                character_id: "gemini.cat".into(),
                region: "中央".into(),
                role: "参考".into(),
            }],
            variant: "自选版本".into(),
            source: "管理员选用来源图片".into(),
            reference: true,
        },
        learning::Audience::Global,
        0,
        &key(store, "independent_reference"),
        true,
        &|| true,
    )
    .unwrap();
    let learning::OperationResult::Entries { entries } = receipt.result else {
        panic!("association receipt");
    };
    let dependencies = delete_impact(store, PLUGIN).unwrap();
    assert_eq!(dependencies.len(), 1);
    assert_eq!(dependencies[0].entry_id, entries[0].id);
    assert_eq!(dependencies[0].characters, ["gemini.cat"]);
    assert!(!dependencies[0].independent_copy);
    toggle(store, false, "pin_source_off");
    assert_eq!(delete_impact(store, PLUGIN).unwrap(), dependencies);
    assert!(bulk_items(store, LOCAL_PACK, std::slice::from_ref(&item.id), None).is_err());
    let independent = add(store, "独立参考", &bytes).unwrap();
    assert!(delete_impact(store, PLUGIN).unwrap()[0].independent_copy);
    bulk_items(store, LOCAL_PACK, &[item.id], None).unwrap();
    assert_eq!(read(store, &independent.file).unwrap().0, bytes);
}

#[tokio::test]
async fn source_revocation_during_qq_upload_prevents_final_send() {
    crate::install_crypto_provider();
    let fixture = fixture("plugin-gallery-qq-guard");
    let store = &fixture.1;
    let bytes = png();
    let (_, item) = imported(store, "send_import", &bytes);
    let catalog = catalog(store, None);
    let mock = MockQq::start().await;
    mock.script([(200, json!({"file_info":"held-upload", "ttl":300}))]);
    let gate = mock.hold_next_message();
    let sender = group_send::Sender {
        http: reqwest::Client::new(),
        tokens: Arc::new(TokenCache::default()),
        app_id: "1234567890".into(),
        secret: store::AppSecret::new("synthetic-secret"),
        api_base: mock.base.clone(),
        token_url: mock.token_url(),
        permit: None,
        current: Some(guard(Arc::clone(store), catalog, item.clone())),
    };
    let send = tokio::spawn(async move {
        group_send::reply_sticker(
            &sender,
            "test-group",
            "message-one",
            1,
            "看看",
            &item.file,
            &bytes,
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(5), gate.entered.notified())
        .await
        .unwrap();
    toggle(store, false, "upload_source_off");
    toggle(store, true, "upload_source_on");
    gate.release.notify_one();
    assert!(!send.await.unwrap().sent);
    assert_eq!(mock.messages().len(), 1);
}

#[test]
fn explicit_reacquire_keeps_the_original_member_and_operator_edits() {
    let fixture = fixture("plugin-gallery-reacquire");
    let store = &fixture.1;
    let bytes = png();
    let (mut request, item) = imported(store, "reacquire_import", &bytes);
    set_item_tags(store, &item.id, &["保留标签".into()]).unwrap();
    fs::remove_file(dir(store).join(&item.file)).unwrap();
    assert!(read(store, &item.file).is_none());
    toggle(store, false, "reacquire_source_off");
    toggle(store, true, "reacquire_source_on");
    request.expected_gallery_revision = library(store).unwrap().revision;
    assert!(matches!(
        reacquire(store, &request, &bytes, 1, &|| true),
        Err(Error::RevisionConflict)
    ));
    let generation = plugins::registry(store).unwrap().unwrap().plugins[PLUGIN].generation;
    let recovered = reacquire(store, &request, &bytes, generation, &|| true).unwrap();
    assert_eq!(recovered.id, item.id);
    assert_eq!(recovered.tags, ["保留标签"]);
    assert_eq!(library(store).unwrap().items.len(), 1);
    assert_eq!(read(store, &item.file).unwrap().0, bytes);
    assert!(catalog(store, None).item_current(store, &recovered));
}

#[test]
fn independently_retained_disabled_artwork_stays_disabled_until_explicit_item_edit() {
    let fixture = fixture("plugin-gallery-disabled-keep");
    let store = &fixture.1;
    let bytes = png();
    let (_, owned) = imported(store, "disabled_import", &bytes);
    let independent = add(store, "独立正例", &bytes).unwrap();
    let mut art = artwork_fixture();
    art.enabled = false;
    plugins::execute_guarded(
        store,
        &plugins::WriteRequest {
            operation: key(store, "disable_work"),
            expected_revision: art.revision,
            command: plugins::Command::SaveArtwork {
                artwork: Box::new(art),
            },
        },
        &|| true,
    )
    .unwrap();
    uninstall(store, plugins::Disposition::Keep);
    assert_eq!(reconcile(store, PLUGIN, &|| true).unwrap().detached, 1);
    let current = library(store).unwrap();
    let retained = current
        .items
        .iter()
        .find(|item| item.id == owned.id)
        .unwrap();
    assert!(retained.plugin_owner.is_none());
    assert!(retained.disabled);
    let available = catalog(store, None);
    assert!(!available.keys.contains(&owned.name));
    assert!(available.item_current(store, &independent));
    let mut lowered = serde_json::to_value(&current).unwrap();
    lowered["version"] = json!(5);
    let valid = fs::read(manifest_path(store)).unwrap();
    fs::write(manifest_path(store), serde_json::to_vec(&lowered).unwrap()).unwrap();
    assert!(matches!(library(store), Err(Error::Corrupt)));
    fs::write(manifest_path(store), valid).unwrap();
    let enabled = set_item_edit(
        store,
        &owned.id,
        &retained.tags,
        Some(false),
        Some(current.revision),
        &|| true,
    )
    .unwrap()
    .unwrap();
    assert!(catalog(store, None).item_current(store, &enabled));
    let captured = catalog(store, None);
    let revision = library(store).unwrap().revision;
    assert!(set_item_edit(store, &owned.id, &[], Some(true), None, &|| true).is_err());
    set_item_edit(
        store,
        &owned.id,
        &enabled.tags,
        Some(true),
        Some(revision),
        &|| true,
    )
    .unwrap();
    let revision = library(store).unwrap().revision;
    let restored = set_item_edit(
        store,
        &owned.id,
        &enabled.tags,
        Some(false),
        Some(revision),
        &|| true,
    )
    .unwrap()
    .unwrap();
    assert!(!captured.item_current(store, &enabled));
    assert!(catalog(store, None).item_current(store, &restored));
}

#[test]
fn import_receipt_rehydrates_exact_member_without_local_owner_and_rejects_changed_identity() {
    let fixture = fixture("plugin-gallery-rehydrate");
    let store = &fixture.1;
    let bytes = png();
    let (request, item) = imported(store, "original_import", &bytes);
    let receipt = learning::operation_receipt(store, &request.operation).unwrap();
    let learning::OperationResult::PluginChanged {
        import: Some(saved),
        ..
    } = receipt.result
    else {
        panic!("import identity persists in original receipt");
    };
    bulk_items(store, LOCAL_PACK, std::slice::from_ref(&item.id), None).unwrap();
    let mut recovery = ImportRequest {
        identity: saved.identity,
        operation: request.operation,
        request_digest: receipt.request_digest,
        artwork_generation: saved.artwork_generation,
        expected_gallery_revision: library(store).unwrap().revision,
    };
    let mut changed = recovery.identity.clone();
    changed.name = "伪造目标".into();
    recovery.identity = changed;
    assert!(matches!(
        reacquire(store, &recovery, &bytes, 1, &|| true),
        Err(Error::RevisionConflict)
    ));
    recovery.identity = request.identity;
    let recovered = reacquire(store, &recovery, &bytes, 1, &|| true).unwrap();
    assert_eq!(recovered.id, item.id);
    assert_eq!(read(store, &recovered.file).unwrap().0, bytes);
}
