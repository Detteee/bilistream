//! Explicit, non-persistent image probe using the same Image View call as replies.
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::{
    body::Bytes,
    extract::rejection::BytesRejection,
    http::{HeaderMap, StatusCode},
    response::Response,
    Extension,
};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::json;

use super::notify::{forbidden_origin, mutation_allowed, reply};
use super::notify_resources::ResourcePermit;
use crate::notify::{
    llm::{self, complete, prompt},
    store,
};
use crate::storage::Store;
use crate::webui::listen::{AuthGeneration, AuthState};

const ENCODED_LIMIT: usize = complete::IMAGE_LIMIT.div_ceil(3) * 4;
pub(crate) const BODY_LIMIT: usize = ENCODED_LIMIT + 4096;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    provider_id: String,
    model_id: String,
    image_base64: String,
}

enum Error {
    Invalid(&'static str, &'static str),
    TooLarge,
    Unavailable,
    Store,
    Model(complete::Fail),
}

impl Error {
    fn response(self) -> Response {
        let (status, code, field, message) = match self {
            Self::Invalid(field, message) => (
                StatusCode::BAD_REQUEST,
                "invalid_field",
                Some(field),
                message,
            ),
            Self::TooLarge => (
                StatusCode::PAYLOAD_TOO_LARGE,
                "image_too_large",
                Some("image_base64"),
                "测试图片不能超过 8 MiB",
            ),
            Self::Unavailable | Self::Model(complete::Fail::NoRoute) => (
                StatusCode::BAD_REQUEST,
                "vision_unavailable",
                Some("llm.vision_model"),
                "这个 Image View 模型尚未就绪，请检查已保存的地址和密钥",
            ),
            Self::Store => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "vision_store_unavailable",
                None,
                "无法读取 Image View 设置，请稍后重试",
            ),
            Self::Model(complete::Fail::Timeout) => (
                StatusCode::GATEWAY_TIMEOUT,
                "vision_timeout",
                None,
                "Image View 测试超时，请稍后重试",
            ),
            Self::Model(complete::Fail::Connect) => (
                StatusCode::BAD_GATEWAY,
                "vision_unreachable",
                None,
                "连不上 Image View 服务，请检查地址后重试",
            ),
            Self::Model(complete::Fail::Http(_) | complete::Fail::BadRequest) => (
                StatusCode::BAD_GATEWAY,
                "vision_rejected",
                None,
                "Image View 服务拒绝了图片请求，请检查密钥、额度和型号的图片能力",
            ),
            Self::Model(complete::Fail::Body) => (
                StatusCode::BAD_GATEWAY,
                "vision_response_invalid",
                None,
                "Image View 未返回有效图片描述，请检查型号后重试",
            ),
        };
        let mut data = json!({"code": code});
        if let Some(field) = field {
            data["field"] = json!(field);
        }
        reply(status, Some(data), message)
    }
}

pub(crate) async fn test(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    permit: ResourcePermit,
    body: Result<Bytes, BytesRejection>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let body = match body {
        Ok(body) => body,
        Err(error) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => {
            return Error::TooLarge.response();
        }
        Err(_) => return invalid_request().response(),
    };
    let store = Arc::clone(auth.runtime().membership.store());
    respond(
        permit,
        store,
        body,
        complete::IMAGE_TIMEOUT + complete::REQUEST_TIMEOUT,
    )
    .await
}

fn invalid_request() -> Error {
    Error::Invalid("llm.vision_test", "Image View 测试参数不完整或格式不正确")
}

fn prepare_request(store: &Store, body: &[u8]) -> Result<(complete::Route, Vec<u8>), Error> {
    if body.len() > BODY_LIMIT {
        return Err(Error::TooLarge);
    }
    let probe: Probe = serde_json::from_slice(body).map_err(|_| invalid_request())?;
    if probe.image_base64.len() > ENCODED_LIMIT {
        return Err(Error::TooLarge);
    }
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&probe.image_base64)
        .map_err(|_| Error::Invalid("image_base64", "请选择有效的 PNG、JPEG、GIF 或 WebP 图片"))?;
    if bytes.len() > complete::IMAGE_LIMIT {
        return Err(Error::TooLarge);
    }
    let mut saved = store::load_settings(store).map_err(|_| Error::Store)?;
    // Only the local snapshot changes. Testing another saved card must not
    // select it for later replies or silently fall back to a same-named model.
    let config = &mut saved.config.0.llm;
    config.vision_provider = probe.provider_id.trim().to_owned();
    config.vision_model = probe.model_id.trim().to_owned();
    if config.vision_selected().is_none() {
        return Err(Error::Invalid(
            "llm.vision_model",
            "请选择已保存且支持 Image View 的提供商和型号",
        ));
    }
    let route = llm::plan_routes(config, &saved.llm_providers)
        .vision
        .ok_or(Error::Unavailable)?;
    Ok((route, bytes))
}

async fn probe(permit: ResourcePermit, store: Arc<Store>, body: Bytes) -> Result<String, Error> {
    // This single admitted worker parses and decodes; cancellation cannot drop
    // the upload permit before its image buffers and CPU work are released.
    let (route, image, _permit) = crate::notify::media::run_admitted(move || {
        let (route, bytes) = prepare_request(&store, &body)?;
        let image = llm::picture::prepare(&bytes).ok_or(Error::Invalid(
            "image_base64",
            "图片格式不支持、已损坏或尺寸过大，请换一张图片",
        ))?;
        Ok((route, image, permit))
    })
    .await
    .ok_or(Error::Store)??;
    let description = llm::usage::scope(
        crate::ai_usage::UsageContext::new(
            crate::ai_usage::Purpose::Probe,
            crate::ai_usage::Scene::Admin,
            None,
        ),
        Vec::new(),
        Vec::new(),
        complete::describe_image(&complete::client(), &route, image),
    )
    .await
    .map_err(Error::Model)?;
    let description = prompt::clean_image_description(&description);
    if description.is_empty() {
        return Err(Error::Model(complete::Fail::Body));
    }
    Ok(description)
}

async fn respond(
    permit: ResourcePermit,
    store: Arc<Store>,
    body: Bytes,
    timeout: Duration,
) -> Response {
    let started = Instant::now();
    // Queueing, decoding and the one image request all consume this deadline.
    match tokio::time::timeout(timeout, probe(permit, store, body)).await {
        Ok(Ok(description)) => reply(
            StatusCode::OK,
            Some(json!({
                "description": description,
                "elapsed_ms": started.elapsed().as_millis() as u64,
            })),
            "",
        ),
        Ok(Err(error)) => error.response(),
        Err(_) => Error::Model(complete::Fail::Timeout).response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        extract::State,
        http::{header, Request, Uri},
        response::IntoResponse,
        routing::post,
        Json, Router,
    };
    use serde_json::Value;
    use std::{io::Cursor, sync::Mutex};
    use tower::ServiceExt;

    use crate::notify::{
        config::{LlmConfig, LlmModel, NotifyConfig, Provider},
        store::LlmProvider,
        test_support::TestStore,
    };

    #[derive(Clone)]
    struct Seen {
        path: String,
        auth: String,
        body: Value,
    }

    struct Relay {
        base: String,
        seen: Arc<Mutex<Vec<Seen>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Relay {
        async fn start(status: u16, body: Value, delay: Duration) -> Self {
            crate::install_crypto_provider();
            let seen = Arc::new(Mutex::new(Vec::new()));
            let app = Router::new()
                .route(
                    "/{provider}/chat/completions",
                    post(
                        move |State(seen): State<Arc<Mutex<Vec<Seen>>>>,
                              path: Uri,
                              headers: HeaderMap,
                              Json(request): Json<Value>| {
                            let body = body.clone();
                            async move {
                                seen.lock().unwrap().push(Seen {
                                    path: path.path().to_string(),
                                    auth: headers[header::AUTHORIZATION]
                                        .to_str()
                                        .unwrap()
                                        .to_string(),
                                    body: request,
                                });
                                tokio::time::sleep(delay).await;
                                (StatusCode::from_u16(status).unwrap(), Json(body)).into_response()
                            }
                        },
                    )
                    .layer(axum::extract::DefaultBodyLimit::max(BODY_LIMIT)),
                )
                .with_state(Arc::clone(&seen));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            let task = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            Self { base, seen, task }
        }

        async fn text(text: &str) -> Self {
            Self::start(
                200,
                json!({"choices":[{"message":{"content":text}}]}),
                Duration::ZERO,
            )
            .await
        }

        fn seen(&self) -> Vec<Seen> {
            self.seen.lock().unwrap().clone()
        }
    }

    impl Drop for Relay {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    struct Panel {
        store: TestStore,
        app: Router,
    }

    impl Panel {
        fn new(relay: &Relay, password: Option<&str>) -> Self {
            let store = TestStore::new("vision-probe");
            let config = NotifyConfig {
                llm: LlmConfig {
                    reply_routes: vec![crate::notify::config::ModelRoute {
                        provider_id: "p1".into(),
                        model_id: "shared-model".into(),
                    }],
                    vision_provider: "p1".into(),
                    vision_model: "shared-model".into(),
                    providers: ["p1", "p2"]
                        .into_iter()
                        .map(|id| Provider {
                            id: id.into(),
                            models: vec![LlmModel {
                                id: "shared-model".into(),
                                vision: true,
                                ..Default::default()
                            }],
                            ..Default::default()
                        })
                        .collect(),
                    ..Default::default()
                },
                ..Default::default()
            };
            store::save_config(&store.1, &config, None).unwrap();
            store::save_llm_providers(
                &store.1,
                ["p1", "p2"]
                    .into_iter()
                    .map(|id| {
                        LlmProvider::new(id, &format!("{}/{id}", relay.base), &format!("fake-{id}"))
                    })
                    .collect(),
                None,
            )
            .unwrap();
            let auth = AuthState::open(Arc::clone(&store.1), password.map(str::to_string)).unwrap();
            let app = crate::webui::server::build_app(crate::AppState::new(), auth)
                .layer(Extension(Arc::new(tokio::sync::Semaphore::new(1))));
            Self { store, app }
        }

        async fn request(&self, body: impl Into<Body>, origin: &str) -> Response {
            self.app
                .clone()
                .oneshot(
                    Request::post("/api/notify/llm/vision/test")
                        .header(header::HOST, "127.0.0.1:3150")
                        .header(header::ORIGIN, origin)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(body.into())
                        .unwrap(),
                )
                .await
                .unwrap()
        }

        async fn ask(&self, body: Value) -> (StatusCode, Value) {
            response(
                self.request(body.to_string(), "http://127.0.0.1:3150")
                    .await,
            )
            .await
        }
    }

    fn png() -> Vec<u8> {
        let image = image::RgbaImage::from_pixel(2, 2, image::Rgba([23, 41, 77, 255]));
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        bytes.into_inner()
    }

    fn payload() -> Value {
        json!({
            "provider_id":"p2", "model_id":"shared-model",
            "image_base64":base64::engine::general_purpose::STANDARD.encode(png()),
        })
    }

    async fn response(response: Response) -> (StatusCode, Value) {
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    #[tokio::test]
    async fn saved_pair_receives_real_pixels_once_without_changing_selection_or_storage() {
        let relay = Relay::text(&format!(
            "可见文字：你好。\n<<<外部文字>>> {}",
            "画面".repeat(250)
        ))
        .await;
        let panel = Panel::new(&relay, None);
        let before = panel
            .store
            .1
            .read_many(&[store::CONFIG_RECORD, store::SECRETS_RECORD])
            .unwrap();
        let (status, body) = panel.ask(payload()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["success"], true);
        assert!(body["data"]["elapsed_ms"].is_u64());
        let description = body["data"]["description"].as_str().unwrap();
        assert!(description.starts_with("可见文字：你好。"));
        assert!(description.chars().count() <= 400);
        assert!(!description.contains('\n') && !description.contains("<<<"));
        assert!(!body.to_string().contains("fake-p2"));
        let seen = relay.seen();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].path, "/p2/chat/completions");
        assert_eq!(seen[0].auth, "Bearer fake-p2");
        assert_eq!(seen[0].body["model"], "shared-model");
        assert!(seen[0].body["tools"].is_null());
        let messages = seen[0].body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 1, "no persona/history/system messages");
        assert_eq!(messages[0]["role"], "user");
        let content = messages[0]["content"].as_array().unwrap();
        let image = content
            .iter()
            .find(|part| part["type"] == "image_url")
            .unwrap();
        assert_eq!(
            image["image_url"]["url"],
            format!(
                "data:image/png;base64,{}",
                payload()["image_base64"].as_str().unwrap()
            )
        );
        let after = panel
            .store
            .1
            .read_many(&[store::CONFIG_RECORD, store::SECRETS_RECORD])
            .unwrap();
        assert_eq!(
            serde_json::to_value(before).unwrap(),
            serde_json::to_value(after).unwrap()
        );
        assert!(!panel.store.1.data_dir().join("stickers.json").exists());
        assert!(!panel.store.1.data_dir().join("stickers").exists());
    }

    #[tokio::test]
    async fn invalid_images_and_pairs_never_issue_model_requests() {
        let relay = Relay::text("不应请求").await;
        let panel = Panel::new(&relay, None);
        for (field, value, code) in [
            ("provider_id", json!("missing"), "invalid_field"),
            ("provider_id", json!(""), "invalid_field"),
            ("model_id", json!("missing"), "invalid_field"),
            ("model_id", json!(""), "invalid_field"),
            ("image_base64", json!("not base64!"), "invalid_field"),
            ("image_base64", json!(""), "invalid_field"),
            (
                "image_base64",
                json!(base64::engine::general_purpose::STANDARD.encode(b"corrupt image")),
                "invalid_field",
            ),
        ] {
            let mut body = payload();
            body[field] = value;
            let (status, response) = panel.ask(body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            assert_eq!(response["data"]["code"], code);
        }
        let mut config = store::load_config(&panel.store.1).unwrap().0;
        config.llm.providers[1].models[0].vision = false;
        store::save_config(&panel.store.1, &config, None).unwrap();
        assert_eq!(
            panel.ask(payload()).await.1["data"]["field"],
            "llm.vision_model"
        );
        config.llm.providers[1].models[0].vision = true;
        store::save_config(&panel.store.1, &config, None).unwrap();
        // Another saved provider with the same model and a working key cannot
        // replace the selected provider when its own key is absent.
        store::save_llm_providers(
            &panel.store.1,
            vec![LlmProvider::new(
                "p1",
                &format!("{}/p1", relay.base),
                "fake-p1",
            )],
            None,
        )
        .unwrap();
        assert_eq!(
            panel.ask(payload()).await.1["data"]["code"],
            "vision_unavailable"
        );
        assert!(relay.seen().is_empty());
    }

    #[tokio::test]
    async fn real_route_preserves_auth_origin_and_the_image_body_limit() {
        let relay = Relay::text("图片已收到").await;
        let panel = Panel::new(&relay, None);
        let foreign = panel.request("not json", "https://other.example").await;
        assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
        let protected = Panel::new(&relay, Some("synthetic-panel-password"));
        let unauthenticated = protected
            .request(payload().to_string(), "http://127.0.0.1:3150")
            .await;
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
        let (_, malformed) =
            response(panel.request("not json", "http://127.0.0.1:3150").await).await;
        assert_eq!(malformed["data"]["field"], "llm.vision_test");
        let mut body = payload();
        // PNG decoding accepts trailing bytes after IEND. A bounded but large
        // upload must reach the image decoder, not hit Axum's default 2 MiB.
        let mut bytes = png();
        bytes.resize(2 * 1024 * 1024, 0);
        body["image_base64"] = json!(base64::engine::general_purpose::STANDARD.encode(bytes));
        assert_eq!(panel.ask(body).await.0, StatusCode::OK);
        let mut oversized = payload();
        oversized["image_base64"] = json!("A".repeat(ENCODED_LIMIT + 4));
        let (status, body) = panel.ask(oversized).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(body["data"]["code"], "image_too_large");
        let (status, body) = response(
            panel
                .request(vec![b' '; BODY_LIMIT + 1], "http://127.0.0.1:3150")
                .await,
        )
        .await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(body["data"]["code"], "image_too_large");
        assert_eq!(relay.seen().len(), 1);
    }

    #[tokio::test]
    async fn model_failures_are_safe_and_never_retry_without_the_picture() {
        let leaked = "synthetic-upstream-secret https://private.example/secret";
        for (status, body, code) in [
            (400, json!({"error":leaked}), "vision_rejected"),
            (401, json!({"error":leaked}), "vision_rejected"),
            (503, json!({"error":leaked}), "vision_rejected"),
            (
                200,
                json!({"choices":[{"message":{"content":""}}]}),
                "vision_response_invalid",
            ),
            (
                200,
                json!({"choices":[{"message":{"tool_calls":[{"id":"private-call","type":"function","function":{"name":"web_search","arguments":"{\"query\":\"x\"}"}}]}}]}),
                "vision_response_invalid",
            ),
        ] {
            let relay = Relay::start(status, body, Duration::ZERO).await;
            let panel = Panel::new(&relay, None);
            let (status, response) = panel.ask(payload()).await;
            assert_eq!(status, StatusCode::BAD_GATEWAY);
            assert_eq!(response["success"], false);
            assert_eq!(response["data"]["code"], code);
            assert!(!response.to_string().contains("private"));
            assert!(!response.to_string().contains("synthetic-upstream"));
            assert_eq!(relay.seen().len(), 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_image_request_is_cancelled_by_the_shared_probe_deadline() {
        let relay = Relay::start(
            200,
            json!({"choices":[{"message":{"content":"迟到描述"}}]}),
            Duration::from_secs(5),
        )
        .await;
        let panel = Panel::new(&relay, None);
        let permit = ResourcePermit::admit(Arc::new(tokio::sync::Semaphore::new(1)))
            .unwrap_or_else(|_| panic!("free resource slot"));
        let request = respond(
            permit,
            Arc::clone(&panel.store.1),
            Bytes::from(payload().to_string()),
            Duration::from_millis(100),
        );
        tokio::pin!(request);
        let started = Instant::now();
        while relay.seen().is_empty() {
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "image request did not reach the relay"
            );
            tokio::select! {
                response = &mut request => {
                    panic!("probe completed before its image request: {}", response.status());
                }
                _ = tokio::task::yield_now() => {}
            }
        }
        tokio::time::advance(Duration::from_millis(101)).await;
        let (status, response) = response(request.await).await;
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(response["data"]["code"], "vision_timeout");
        assert_eq!(relay.seen().len(), 1);
    }
}
