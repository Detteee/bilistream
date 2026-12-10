use super::*;
use crate::notify::test_support::TestStore;
use axum::{body::Body, routing::get, Router};
use std::sync::atomic::{AtomicUsize, Ordering};

fn keys(fetched_at: u64) -> Keys {
    Keys {
        img: "0123456789abcdef0123456789abcdef".into(),
        sub: "fedcba9876543210fedcba9876543210".into(),
        fetched_at,
    }
}

fn nav() -> String {
    let keys = keys(0);
    serde_json::json!({"code":-101,"data":{"wbi_img":{
        "img_url":format!("https://i0.hdslb.com/bfs/wbi/{}.png",keys.img),
        "sub_url":format!("https://i0.hdslb.com/bfs/wbi/{}.png",keys.sub)
    }}})
    .to_string()
}

async fn server(app: Router) -> (String, tokio::task::JoinHandle<()>) {
    crate::install_crypto_provider();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, task)
}

#[tokio::test]
async fn concurrent_refresh_publishes_one_complete_pair_and_reopens_without_http() {
    let mut fixture = TestStore::new("wbi-atomic-cache");
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let (url, task) = server(Router::new().route(
        "/",
        get(move || {
            calls.fetch_add(1, Ordering::SeqCst);
            async { nav() }
        }),
    ))
    .await;
    let client = reqwest::Client::new();
    let refresh = Arc::new(tokio::sync::Mutex::new(()));
    let results = futures_util::future::join_all(
        (0..8).map(|_| get_mixin_key(&client, fixture.1.clone(), refresh.clone(), &url)),
    )
    .await;
    for result in results {
        assert_eq!(result.unwrap(), keys(0).mixin().unwrap());
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let saved = fixture.1.read(WBI_CACHE_RECORD).unwrap().unwrap();
    let saved_keys: Keys = serde_json::from_value(saved.value.clone()).unwrap();
    assert!(saved_keys.valid(current_unix_time_secs()));
    task.abort();
    let holder = TestStore::new("wbi-holder");
    drop(std::mem::replace(&mut fixture.1, holder.1.clone()));
    fixture.1 =
        crate::storage::Store::open(fixture.0.join("data"), fixture.0.join("keys/master.key"))
            .unwrap();
    assert_eq!(
        get_mixin_key(&client, fixture.1.clone(), refresh, &url)
            .await
            .unwrap(),
        saved_keys.mixin().unwrap()
    );
    assert_eq!(
        fixture.1.read(WBI_CACHE_RECORD).unwrap().unwrap().revision,
        saved.revision
    );
}

#[tokio::test]
async fn invalid_or_excessive_refresh_preserves_the_previous_record() {
    let fixture = TestStore::new("wbi-refused-refresh");
    fixture
        .1
        .write(WBI_CACHE_RECORD, serde_json::to_value(keys(1)).unwrap())
        .unwrap();
    let saved = fixture.1.read(WBI_CACHE_RECORD).unwrap().unwrap();
    for mode in ["invalid", "oversized", "http"] {
        let (url, task) = server(Router::new().route("/", get(move || async move {
            match mode {
                "invalid" => (axum::http::StatusCode::OK, Body::from("{\"data\":{\"wbi_img\":{\"img_url\":\"invalid\",\"sub_url\":\"invalid\"}}}")),
                "http" => (axum::http::StatusCode::FORBIDDEN, Body::from(nav())),
                _ => (axum::http::StatusCode::OK, Body::from_stream(futures_util::stream::iter(
                    (0..5).map(|_| Ok::<_, io::Error>(vec![b' '; 64 * 1024]))
                ))),
            }
        }))).await;
        assert!(get_mixin_key(
            &reqwest::Client::new(),
            fixture.1.clone(),
            Arc::new(tokio::sync::Mutex::new(())),
            &url
        )
        .await
        .is_err());
        let after = fixture.1.read(WBI_CACHE_RECORD).unwrap().unwrap();
        assert_eq!(after.value, saved.value);
        assert_eq!(after.revision, saved.revision);
        task.abort();
    }
}

#[test]
fn future_expired_and_partial_pairs_are_never_used() {
    let now = WBI_CACHE_DURATION * 2;
    assert!(keys(now).valid(now));
    assert!(!keys(now + 1).valid(now));
    assert!(!keys(now - WBI_CACHE_DURATION).valid(now));
    let mut partial = keys(now);
    partial.sub.clear();
    assert!(!partial.valid(now));
    assert!(!wbi_key_from_url(
        "https://example.test/private-invalid.png?token=private",
        "img_url"
    )
    .unwrap_err()
    .to_string()
    .contains("private"));
}
