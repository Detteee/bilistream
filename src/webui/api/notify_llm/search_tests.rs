use super::*;
use super::search::run_search_probe;
use crate::notify::test_support::TestStore;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};

fn body(mode: Option<&str>, key: Option<&str>) -> Value {
    let mut body = json!({
        "enabled": true,
        "active_id": "s1",
        "max_uses": 2,
        "providers": [{"id": "s1", "kind": "brave", "enabled": true}],
    });
    if let Some(mode) = mode {
        body["mode"] = json!(mode);
    }
    if let Some(key) = key {
        body["providers"][0]["api_key"] = json!(key);
    }
    body
}

fn save(store: &crate::storage::Store, body: Value) -> Result<Value, RelayError> {
    apply_search(store, &mut serde_json::from_value(body).unwrap())
}

#[test]
fn search_modes_round_trip_and_omitted_mode_and_keys_preserve_saved_values() {
    let store = TestStore::new("llm-search-mode");
    let old = save(&store.1, body(None, Some("synthetic-search-key"))).unwrap();
    assert_eq!(old["search"]["mode"], "priority");
    let aggregate = save(&store.1, body(Some("aggregate"), None)).unwrap();
    assert_eq!(aggregate["search"]["mode"], "aggregate");
    assert_eq!(aggregate["search"]["providers"][0]["key_set"], true);
    let omitted = save(&store.1, body(None, None)).unwrap();
    assert_eq!(omitted["search"]["mode"], "aggregate");
    let (saved, _) = store::load_config(&store.1).unwrap();
    let (keys, _) = store::load_llm_search_keys(&store.1).unwrap();
    assert_eq!(saved.llm.search.mode, SearchMode::Aggregate);
    assert_eq!(keys["s1"].as_str(), "synthetic-search-key");
    assert_eq!(search_view(&saved.llm.search, &keys), omitted["search"]);
    assert!(!omitted.to_string().contains("synthetic-search-key"));

    save(&store.1, body(None, Some("synthetic-replacement"))).unwrap();
    assert_eq!(
        store::load_llm_search_keys(&store.1).unwrap().0["s1"].as_str(),
        "synthetic-replacement"
    );
    let cleared = save(&store.1, body(None, Some(""))).unwrap();
    assert_eq!(cleared["search"]["providers"][0]["key_set"], false);
    assert_eq!(cleared["search"]["mode"], "aggregate");
    assert!(store::load_llm_search_keys(&store.1).unwrap().0.is_empty());
    let priority = save(&store.1, body(Some("priority"), None)).unwrap();
    assert_eq!(priority["search"]["mode"], "priority");
    assert_eq!(
        store::load_config(&store.1).unwrap().0.llm.search.mode,
        SearchMode::Priority
    );
}

#[test]
fn search_mode_and_key_changes_are_atomic_on_config_and_secret_conflicts() {
    let store = TestStore::new("llm-search-mode-conflict");
    let before = save(
        &store.1,
        body(Some("aggregate"), Some("synthetic-original")),
    )
    .unwrap();
    for stale_field in ["expected_revision", "expected_secret_revision"] {
        let mut request = body(Some("priority"), Some("synthetic-uncommitted"));
        request["expected_revision"] = before["revision"].clone();
        request["expected_secret_revision"] = before["secret_revision"].clone();
        request[stale_field] = json!(0);
        let error = save(&store.1, request).unwrap_err();
        assert!(
            matches!(error, RelayError::Refused(ref refusal) if refusal.code() == "revision_conflict")
        );
        let (cfg, _) = store::load_config(&store.1).unwrap();
        let (keys, _) = store::load_llm_search_keys(&store.1).unwrap();
        assert_eq!(cfg.llm.search.mode, SearchMode::Aggregate);
        assert_eq!(keys["s1"].as_str(), "synthetic-original");
    }
}

#[tokio::test]
async fn an_unknown_search_mode_has_the_existing_safe_http_error() {
    crate::install_crypto_provider();
    let store = TestStore::new("llm-search-mode-invalid");
    let auth = AuthState::open(Arc::clone(&store.1), None).unwrap();
    let response = update_llm_search(
        Extension(auth),
        None,
        HeaderMap::new(),
        axum::body::Bytes::from(
            body(Some("unknown-synthetic-mode"), Some("synthetic-key")).to_string(),
        ),
    )
    .await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024)
        .await
        .unwrap();
    let view: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(view["success"], false);
    assert_eq!(view["data"]["code"], "invalid_field");
    assert_eq!(view["data"]["field"], "llm.search");
    assert!(!view.to_string().contains("unknown-synthetic-mode"));
    assert!(!view.to_string().contains("synthetic-key"));
}

#[test]
fn invalid_search_endpoints_are_rejected_before_saving_either_mode() {
    let store = TestStore::new("llm-search-mode-address");
    for mode in ["priority", "aggregate"] {
        let mut request = body(Some(mode), None);
        request["providers"][0]["base_url"] = json!("http://remote.example/search");
        assert!(matches!(
            save(&store.1, request),
            Err(RelayError::Invalid("llm.search", _))
        ));
    }
    assert!(store::load_config(&store.1)
        .unwrap()
        .0
        .llm
        .search
        .providers
        .is_empty());
}

#[tokio::test]
async fn aggregate_single_source_probe_never_calls_the_other_ready_row() {
    crate::install_crypto_provider();
    let calls = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
    let mut app = axum::Router::new();
    for (index, path) in ["/first", "/second"].into_iter().enumerate() {
        let calls = Arc::clone(&calls);
        app = app.route(
            path,
            axum::routing::get(move || {
                let calls = Arc::clone(&calls);
                async move {
                    calls[index].fetch_add(1, Ordering::SeqCst);
                    "<rss><channel></channel></rss>"
                }
            }),
        );
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let settings: LlmSearch = serde_json::from_value(json!({
        "enabled": true, "mode": "aggregate", "active_id": "s2", "max_uses": 3,
        "providers": [
            {"id": "s1", "kind": "bing", "enabled": true, "base_url": format!("{base}/first")},
            {"id": "s2", "kind": "bing", "enabled": true, "base_url": format!("{base}/second")},
        ],
    }))
    .unwrap();
    let response = run_search_probe(settings.clone(), &BTreeMap::new(), Some("bare probe")).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        (
            calls[0].load(Ordering::SeqCst),
            calls[1].load(Ordering::SeqCst)
        ),
        (0, 1)
    );
    let mut row_only = settings;
    row_only.active_id = "s1".into();
    row_only.providers.truncate(1);
    let response = run_search_probe(row_only, &BTreeMap::new(), Some("row probe")).await;
    task.abort();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        (
            calls[0].load(Ordering::SeqCst),
            calls[1].load(Ordering::SeqCst)
        ),
        (1, 1)
    );
}

#[tokio::test]
async fn a_changed_key_probe_makes_a_real_request_even_after_cached_success() {
    crate::install_crypto_provider();
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let app = axum::Router::new().route(
        "/search",
        axum::routing::get(move |headers: HeaderMap| {
            let seen = Arc::clone(&seen);
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                if headers
                    .get("X-Subscription-Token")
                    .and_then(|value| value.to_str().ok())
                    == Some("working-test-key")
                {
                    (StatusCode::OK, axum::Json(json!({"web": {"results": []}})))
                } else {
                    (
                        StatusCode::FORBIDDEN,
                        axum::Json(json!({"error": "rejected"})),
                    )
                }
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/search", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let settings: LlmSearch = serde_json::from_value(json!({
        "enabled": true, "active_id": "s1", "providers": [{
            "id": "s1", "kind": "brave", "enabled": true, "base_url": base
        }]
    }))
    .unwrap();
    let mut keys = BTreeMap::from([(
        "s1".into(),
        zeroize::Zeroizing::new("working-test-key".into()),
    )]);
    let search = crate::notify::llm::search::Search::new(&settings, &keys).unwrap();
    assert!(search
        .run(&crate::notify::llm::complete::client(), "cached probe")
        .await
        .is_ok());
    assert!(search
        .run(&crate::notify::llm::complete::client(), "cached probe")
        .await
        .is_ok());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    keys.insert(
        "s1".into(),
        zeroize::Zeroizing::new("rejected-test-key".into()),
    );
    let response = run_search_probe(settings.clone(), &keys, Some("cached probe")).await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    keys.insert(
        "s1".into(),
        zeroize::Zeroizing::new("working-test-key".into()),
    );
    assert_eq!(
        run_search_probe(settings, &keys, Some("cached probe"))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    server.abort();
}

#[tokio::test]
async fn malformed_successful_http_search_probe_returns_safe_protocol_error() {
    crate::install_crypto_provider();
    for body in [
        "not-json",
        r#"{"error":"test-upstream-secret","web":{"results":[]}}"#,
        r#"{"unexpected":[]}"#,
        r#"{"web":{"results":null}}"#,
        r#"{"web":{"results":[]}}"#,
    ] {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let app = axum::Router::new().route(
            "/search",
            axum::routing::get(move || {
                let seen = Arc::clone(&seen);
                async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    (
                        [(axum::http::header::CONTENT_TYPE, "application/json")],
                        body,
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/search", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let settings: LlmSearch = serde_json::from_value(json!({
            "enabled":true,"active_id":"probe","max_uses":2,
            "providers":[{"id":"probe","kind":"brave","enabled":true,"base_url":endpoint}]
        }))
        .unwrap();
        let keys = BTreeMap::from([(
            "probe".into(),
            zeroize::Zeroizing::new("test-probe-key".into()),
        )]);
        let response = run_search_probe(settings, &keys, Some("test-private-query")).await;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 16 * 1024)
            .await
            .unwrap();
        let view: Value = serde_json::from_slice(&bytes).unwrap();
        server.abort();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        if body == r#"{"web":{"results":[]}}"# {
            assert_eq!(status, StatusCode::OK);
            assert_eq!(view["data"]["hits"], 0);
        } else {
            assert_eq!(status, StatusCode::BAD_GATEWAY);
            assert_eq!(view["success"], false);
            assert_eq!(view["data"]["code"], "search_protocol");
            assert!(!view.to_string().contains("test-upstream-secret"));
            assert!(!view.to_string().contains("test-probe-key"));
            assert!(!view.to_string().contains("test-private-query"));
        }
    }
}
