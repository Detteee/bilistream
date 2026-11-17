use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct Source {
    base: String,
    calls: Arc<AtomicUsize>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Source {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Source {
    async fn start(body: &'static str) -> Self {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let handler = move || {
            let seen = Arc::clone(&seen);
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    body,
                )
            }
        };
        let app =
            axum::Router::new().route("/search", axum::routing::get(handler.clone()).post(handler));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            base,
            calls,
            server,
        }
    }

    fn provider(&self, id: &str, kind: SearchKind) -> ReadyProvider {
        ReadyProvider {
            id: id.into(),
            kind,
            endpoint: if matches!(kind, SearchKind::Exa | SearchKind::Serper) {
                self.base.clone()
            } else {
                format!("{}/search", self.base)
            },
            key: Zeroizing::new("test-key".into()),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

const FALLBACK: &str = r#"<rss><channel><item><title>Public result</title><link>https://example.test/result</link><description>A public reference.</description></item></channel></rss>"#;

#[tokio::test]
async fn malformed_json_http_200_uses_bounded_fallback_and_never_caches_empty_success() {
    crate::install_crypto_provider();
    let http = crate::notify::llm::complete::client();
    for kind in [
        SearchKind::Tavily,
        SearchKind::Brave,
        SearchKind::Bocha,
        SearchKind::Exa,
        SearchKind::Serper,
    ] {
        for body in [
            "not-json",
            r#"{"error":"test upstream body"}"#,
            r#"{"unexpected":[]}"#,
        ] {
            let first = Source::start(body).await;
            let second = Source::start(FALLBACK).await;
            let provider = first.provider("primary", kind);
            let mut search = Search::from_candidates(
                vec![
                    provider.clone(),
                    second.provider("fallback", SearchKind::Bing),
                ],
                2,
            )
            .unwrap();
            let (outcome, attempts, cache_hits) = search
                .run_admitted_measured(&http, "protocol query", 2, None)
                .await;
            let hits = outcome.unwrap();
            assert_eq!((hits.len(), attempts, cache_hits), (1, 2, 0));
            assert_eq!(hits[0].sources[0].provider_id, "fallback");
            assert!(cached(&cache_key(&provider, "protocol query"), Instant::now()).is_none());
            assert_eq!(
                search.run_with_budget(&http, "protocol query", 1).await,
                (Err(Error::Protocol), 1)
            );
            assert_eq!((first.calls(), second.calls()), (2, 1));
            search.mode = SearchMode::Aggregate;
            let (outcome, attempts, cache_hits) = search
                .run_admitted_measured(&http, "aggregate protocol", 2, None)
                .await;
            assert_eq!((outcome.unwrap().len(), attempts, cache_hits), (1, 2, 0));
            search.candidates.truncate(1);
            assert_eq!(
                search
                    .run_admitted_measured(&http, "aggregate failure", 2, None)
                    .await,
                (Err(Error::Protocol), 1, 0)
            );
            assert_eq!((first.calls(), second.calls()), (4, 2));
        }
    }
}

#[tokio::test]
async fn valid_empty_json_http_200_stays_cacheable_without_fallback() {
    crate::install_crypto_provider();
    let http = crate::notify::llm::complete::client();
    for (kind, body) in [
        (SearchKind::Tavily, r#"{"results":[]}"#),
        (SearchKind::Brave, r#"{"web":{"results":[]}}"#),
        (
            SearchKind::Bocha,
            r#"{"code":200,"data":{"webPages":{"value":[]}}}"#,
        ),
        (SearchKind::Exa, r#"{"results":[]}"#),
        (SearchKind::Serper, r#"{"organic":[]}"#),
        (
            SearchKind::Brave,
            r#"{"type":"search","query":{"original":"query"}}"#,
        ),
        (
            SearchKind::Serper,
            r#"{"searchParameters":{"q":"query"},"answerBox":{"answer":"Public answer"}}"#,
        ),
    ] {
        let first = Source::start(body).await;
        let second = Source::start(FALLBACK).await;
        let search = Search::from_candidates(
            vec![
                first.provider("empty", kind),
                second.provider("unused", SearchKind::Bing),
            ],
            2,
        )
        .unwrap();
        assert_eq!(
            search
                .run_admitted_measured(&http, "empty query", 2, None)
                .await,
            (Ok(Vec::new()), 1, 0)
        );
        assert_eq!(
            search
                .run_admitted_measured(&http, "empty query", 2, None)
                .await,
            (Ok(Vec::new()), 0, 1)
        );
        assert!(search.probe("empty query").await.unwrap().is_empty());
        assert_eq!((first.calls(), second.calls()), (2, 0));
    }
}
