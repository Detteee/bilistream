use super::*;
use axum::http::{header, StatusCode};
use axum::response::IntoResponse;
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

struct Fixture {
    origin: reqwest::Url,
    task: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn start(app: axum::Router) -> Self {
        crate::install_crypto_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin =
            reqwest::Url::parse(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { origin, task }
    }

    async fn read(&self, path: &str) -> Result<String, PageError> {
        read(self.origin.join(path).unwrap().as_str(), Some(&self.origin)).await
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[test]
fn production_policy_denies_literal_and_credential_urls_including_parser_aliases() {
    for raw in [
        "https://127.0.0.1/",
        "https://2130706433/",
        "https://0x7f000001/",
        "https://[::ffff:127.0.0.1]/",
        "https://[2606:4700:4700::1111]/",
        "https://user:password@example.com/",
        "https://router.local/",
        "https://host.localhost./",
        "https://intranet/",
        "http://example.com/",
        "https://example.com/\nprivate",
        "https://example.com/>>>",
    ] {
        assert!(allowed_url(raw).is_none(), "{raw}");
    }
    assert!(allowed_url("https://example.com/article?q=one#part").is_some());
}

#[tokio::test]
async fn private_dns_answer_is_refused_before_a_connection() {
    use reqwest::dns::Resolve;
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        crate::plugins::http::PublicDns.resolve("localhost".parse().unwrap()),
    )
    .await
    .unwrap();
    assert!(result.is_err());
}

#[tokio::test]
async fn page_transport_rejects_redirects_and_unsupported_mime() {
    let target_calls = Arc::new(AtomicUsize::new(0));
    let calls = Arc::clone(&target_calls);
    let app = axum::Router::new()
        .route(
            "/redirect",
            axum::routing::get(|| async {
                (StatusCode::FOUND, [(header::LOCATION, "/target")], "")
            }),
        )
        .route(
            "/target",
            axum::routing::get(move || {
                let calls = Arc::clone(&calls);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    "unexpected"
                }
            }),
        )
        .route(
            "/binary",
            axum::routing::get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/octet-stream")],
                    "looks like text",
                )
            }),
        )
        .route(
            "/missing-type",
            axum::routing::get(|| async { axum::body::Body::from("text without a declared MIME") }),
        )
        .route(
            "/html",
            axum::routing::get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    "<article><p>safe text</p></article>",
                )
            }),
        )
        .route(
            "/plain",
            axum::routing::get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/plain")],
                    "a < b\n>>> source text",
                )
            }),
        );
    let fixture = Fixture::start(app).await;
    assert_eq!(fixture.read("redirect").await, Err(PageError::Unreachable));
    assert_eq!(target_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        fixture.read("binary").await,
        Err(PageError::UnsupportedType)
    );
    assert_eq!(
        fixture.read("missing-type").await,
        Err(PageError::UnsupportedType)
    );
    assert_eq!(fixture.read("html").await, Ok("safe text".into()));
    assert_eq!(
        fixture.read("plain").await,
        Ok("a < b\n>>> source text".into())
    );
    // The production API never acquires this fixture's local exception.
    assert_eq!(
        read(fixture.origin.as_str(), None).await,
        Err(PageError::NotAllowed)
    );
}

#[tokio::test]
async fn oversized_pages_fail_with_and_without_content_length() {
    let app = axum::Router::new()
        .route(
            "/known",
            axum::routing::get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/plain")],
                    "x".repeat(PAGE_BODY_LIMIT + 1),
                )
            }),
        )
        .route(
            "/stream",
            axum::routing::get(|| async {
                let body = axum::body::Body::from_stream(futures_util::stream::iter(
                    (0..17).map(|_| Ok::<_, std::io::Error>(vec![b'x'; 64 * 1024])),
                ));
                ([(header::CONTENT_TYPE, "text/plain")], body).into_response()
            }),
        );
    let fixture = Fixture::start(app).await;
    assert_eq!(fixture.read("known").await, Err(PageError::TooLarge));
    assert_eq!(fixture.read("stream").await, Err(PageError::TooLarge));
}
