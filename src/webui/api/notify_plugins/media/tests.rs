use super::*;
use crate::notify::test_support::TestStore;
use axum::{body::Body, routing::get, Router};

fn independent_artwork() -> plugins::AdoptedArtwork {
    plugins::AdoptedArtwork {
        id: plugins::artwork_id("fixture-source", "fixture-work"),
        source_id: "fixture-source".into(),
        work_id: "fixture-work".into(),
        slug: "fixture-work".into(),
        catalogue_stamp: "a".repeat(64),
        content_digest: "b".repeat(64),
        revision: 1,
        generation: 1,
        updated_at: 1,
        plugin_id: None,
        enabled: true,
        deleted: false,
        roles: vec![plugins::ArtworkRole {
            character_id: "gemini.cat".into(),
            variant: String::new(),
        }],
        name: "保存的作品".into(),
        description: "保留来源说明".into(),
        types: vec!["meme".into()],
        tags: Vec::new(),
        author: "原作者".into(),
        submission_credit: String::new(),
        rights: Default::default(),
        work_url: "https://xn--pssy23gqgbz2d718b.com/zh-hant/works/fixture-work.html".into(),
        original_source_url: String::new(),
        preview_url: String::new(),
        original_url: "https://xn--pssy23gqgbz2d718b.com/media/fixture.png".into(),
        license: String::new(),
        license_note: String::new(),
        reference: None,
        reference_owned: false,
    }
}

#[test]
fn imported_snapshot_fields_and_inflight_selected_revision_are_not_reinterpreted() {
    let fixture = TestStore::new("plugin-api-selected-cas");
    bot_profile::activate_lifecycle(&fixture.1, &|| true).unwrap();
    let state = learning::lifecycle_state(&fixture.1).unwrap().unwrap();
    plugins::execute_guarded(
        &fixture.1,
        &plugins::WriteRequest {
            operation: learning::OperationKey {
                epoch: state.operation_epoch,
                id: "initialize_api_plugins".into(),
            },
            expected_revision: 0,
            command: plugins::Command::Initialize {
                expected_config_revision: crate::notify::store::load_config(&fixture.1)
                    .unwrap()
                    .1
                    .unwrap_or(0),
            },
        },
        &|| true,
    )
    .unwrap();
    let selected = independent_artwork();
    let mut conn = knowledge::open(&fixture.1).unwrap();
    let tx = conn.transaction().unwrap();
    plugins::save_in(
        &tx,
        plugins::PluginRecord::Artwork(Box::new(selected.clone())),
    )
    .unwrap();
    tx.commit().unwrap();
    assert!(media_current(&fixture.1, None, &selected, false));
    let mut changed = selected.clone();
    changed.revision += 1;
    changed.generation += 1;
    let tx = conn.transaction().unwrap();
    plugins::save_in(&tx, plugins::PluginRecord::Artwork(Box::new(changed))).unwrap();
    tx.commit().unwrap();
    assert!(!media_current(&fixture.1, None, &selected, false));

    let mut request = protocol::StickerImport {
        plugin_id: String::new(),
        artwork_id: Some(selected.id.clone()),
        source_id: selected.source_id.clone(),
        work_id: selected.work_id.clone(),
        work_digest: selected.content_digest.clone(),
        catalogue_stamp: selected.catalogue_stamp.clone(),
        roles: None,
        pack_id: "local".into(),
        category: "legacy".into(),
        name: "原图".into(),
        tags: Vec::new(),
        expected_gallery_revision: 0,
    };
    assert!(validate_saved_selection(&request, &selected).is_ok());
    request.work_id = "different-work".into();
    assert!(validate_saved_selection(&request, &selected).is_err());
    request.work_id = selected.work_id.clone();
    request.roles = Some(vec![plugins::ArtworkRole {
        character_id: "other.cat".into(),
        variant: String::new(),
    }]);
    assert!(validate_saved_selection(&request, &selected).is_err());
}

#[test]
fn copied_import_receipt_reports_missing_local_bytes_instead_of_success() {
    let fixture = TestStore::new("plugin-api-import-status");
    let receipt = learning::OperationReceipt {
        epoch: 1,
        operation_id: "original_import".into(),
        request_digest: "c".repeat(64),
        operation_kind: "plugin_write".into(),
        at: 1,
        result: learning::OperationResult::PluginChanged {
            plugin_id: "fixture-plugin".into(),
            revision: 2,
            generation: 1,
            affected_count: 1,
            outcome_digest: "d".repeat(64),
            import: Some(Box::new(plugins::PluginImportReceipt {
                identity: stickers::plugin::ImportIdentity {
                    plugin_id: "fixture-plugin".into(),
                    plugin_generation: 1,
                    artwork_id: plugins::artwork_id("fixture-source", "fixture-work"),
                    source_id: "fixture-source".into(),
                    work_id: "fixture-work".into(),
                    content_digest: "b".repeat(64),
                    pack_id: "local".into(),
                    category: "legacy".into(),
                    name: "原图".into(),
                    tags: Vec::new(),
                    sha256: "e".repeat(64),
                },
                artwork_generation: 1,
            })),
        },
    };
    let view = operation_view(&fixture.1, receipt.clone());
    assert_eq!(view["receipt"], serde_json::to_value(receipt).unwrap());
    assert_eq!(view["local_import"]["phase"], "unavailable");
    assert_eq!(view["local_import"]["available"], false);
    assert!(view["local_import"]["item"].is_null());
    assert!(stickers::library(&fixture.1).unwrap().items.is_empty());
}

#[tokio::test]
async fn original_download_preserves_bytes_and_refuses_streams_over_limit() {
    crate::install_crypto_provider();
    let original = b"GIF89a-original-animation".to_vec();
    let served = original.clone();
    let app = Router::new()
        .route(
            "/original",
            get(move || {
                let body = served.clone();
                async move { body }
            }),
        )
        .route(
            "/large",
            get(|| async {
                Body::from_stream(futures_util::stream::iter(
                    (0..4).map(|_| Ok::<_, std::io::Error>(vec![b'x'; 16])),
                ))
            }),
        )
        .route("/missing", get(|| async { StatusCode::NOT_FOUND }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .retry(reqwest::retry::never())
        .build()
        .unwrap();
    let fetched = download_with(&client, &format!("http://{address}/original"), 64)
        .await
        .unwrap();
    assert_eq!(fetched, original);
    assert!(
        download_with(&client, &format!("http://{address}/large"), 32)
            .await
            .is_err()
    );
    assert!(
        download_with(&client, &format!("http://{address}/missing"), 64)
            .await
            .is_err()
    );
    server.abort();
    let _ = server.await;
}
