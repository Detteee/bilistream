use super::*;
use axum::{
    body::{to_bytes, Body},
    http::Request,
    routing::{get, post},
    Router,
};
use tower::ServiceExt;

#[tokio::test]
async fn authenticated_get_and_manual_send_use_own_safe_report_without_replay() {
    Box::pin(transport::with_test_status(async {
        crate::install_crypto_provider();
        let temporary = crate::notify::test_support::TestStore::new("delivery-api");
        let mut cfg = crate::test_support::config("delivery-api", 1);
        cfg.cluster.enabled = false;
        cfg.bililive.room = 779;
        cfg.bililive.credentials = crate::config::Credentials {
            sessdata: "synthetic-session".into(),
            bili_jct: "synthetic-csrf".into(),
            dede_user_id: "900102".into(),
            ..Default::default()
        };
        temporary
            .1
            .write("config.json", serde_json::to_value(&cfg).unwrap())
            .unwrap();
        let replies = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from([
            json!({"code":0,"msg":"filtered"}),
            json!({"code":0,"message":null,"msg":""}),
            json!({"code":10031}),
            json!({"code":10031}),
        ])));
        let sent = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let response_queue = Arc::clone(&replies);
        let counted = Arc::clone(&sent);
        let wire = Router::new().route(
            "/send",
            post(move || {
                let replies = Arc::clone(&response_queue);
                let sent = Arc::clone(&counted);
                async move {
                    sent.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                    Json(replies.lock().unwrap().pop_front().unwrap())
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/send", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, wire).await.unwrap();
        });
        let auth =
            AuthState::open(Arc::clone(&temporary.1), Some("synthetic-panel".into())).unwrap();
        let revision = auth.sessions.snapshot().unwrap().revision;
        let token = auth
            .sessions
            .issue(revision, None, crate::storage::now())
            .unwrap();
        let app = Router::new()
            .route("/api/danmaku-bot", get(super::get))
            .route(
                "/api/send-danmaku",
                post(super::super::stream_control::send_danmaku),
            )
            .layer(axum::middleware::from_fn(
                crate::webui::listen::require_webui_auth,
            ))
            .layer(Extension(auth));
        let request = |method: &str, path: &str, authenticated: bool| {
            let mut request = Request::builder()
                .method(method)
                .uri(path)
                .header("Content-Type", "application/json");
            if authenticated {
                request = request.header("Cookie", format!("bilistream_session={token}"));
            }
            request
                .body(Body::from(
                    json!({"message":"private-api-payload"}).to_string(),
                ))
                .unwrap()
        };
        let (bus, mut receiver) = {
            let bus = Arc::new(crate::events::Bus::new());
            let receiver = bus.register("delivery-api", 8, |_| true);
            bus.seal();
            (bus, receiver)
        };
        crate::events::with_test_bus(
            bus,
            transport::TEST_REQUEST.scope(
                transport::TestRequest {
                    store: Arc::clone(&temporary.1),
                    cfg,
                    url,
                },
                async {
                    let denied = app
                        .clone()
                        .oneshot(request("GET", "/api/danmaku-bot", false))
                        .await
                        .unwrap();
                    assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
                    let refused = app
                        .clone()
                        .oneshot(request("POST", "/api/send-danmaku", true))
                        .await
                        .unwrap();
                    assert_eq!(refused.status(), StatusCode::INTERNAL_SERVER_ERROR);
                    let text = String::from_utf8(
                        to_bytes(refused.into_body(), 8192).await.unwrap().to_vec(),
                    )
                    .unwrap();
                    assert!(text.contains("平台提示内容被过滤"));
                    assert!(receiver.try_recv().is_ok());
                    for _ in 0..2 {
                        let response = app
                            .clone()
                            .oneshot(request("GET", "/api/danmaku-bot", true))
                            .await
                            .unwrap();
                        assert_eq!(response.status(), StatusCode::OK);
                        let body: Value = serde_json::from_slice(
                            &to_bytes(response.into_body(), 128 * 1024).await.unwrap(),
                        )
                        .unwrap();
                        let status = &body["data"]["transport"];
                        assert_eq!(status["node_id"], "delivery-api");
                        assert_eq!(status["last_send"]["current_binding"], "current");
                        assert_eq!(
                            status["last_send"]["diagnostic"]["cause"],
                            "content_filtered"
                        );
                        assert_eq!(status["last_send"]["http_attempts"], 1);
                        assert!(status.get("length").is_some());
                        assert!(!status.to_string().contains("private-api-payload"));
                        assert!(!status.to_string().contains("synthetic-session"));
                    }
                    assert!(receiver.try_recv().is_err());
                    assert_eq!(sent.load(std::sync::atomic::Ordering::Acquire), 1);
                    let accepted = app
                        .clone()
                        .oneshot(request("POST", "/api/send-danmaku", true))
                        .await
                        .unwrap();
                    assert_eq!(accepted.status(), StatusCode::OK);
                    let body: Value = serde_json::from_slice(
                        &to_bytes(accepted.into_body(), 8192).await.unwrap(),
                    )
                    .unwrap();
                    assert_eq!(body["data"]["accepted"], 1);
                    assert_eq!(body["data"]["http_attempts"], 1);
                    assert!(body["message"].as_str().unwrap().contains("接口已接受"));
                    let limited = app
                        .oneshot(request("POST", "/api/send-danmaku", true))
                        .await
                        .unwrap();
                    assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
                    assert_eq!(sent.load(std::sync::atomic::Ordering::Acquire), 4);
                },
            ),
        )
        .await;
        server.abort();
    }))
    .await;
}
