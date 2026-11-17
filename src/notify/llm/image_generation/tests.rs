use super::*;
use crate::ai_usage::{Purpose, Scene, UsageContext, UsageState};
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode, Uri},
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use base64::Engine;
use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::Duration;

fn png() -> Vec<u8> {
    let mut buffer = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(2, 2, image::Rgba([53, 29, 91, 255]))
        .write_to(&mut buffer, image::ImageFormat::Png)
        .unwrap();
    buffer.into_inner()
}

#[test]
fn only_explicit_commands_and_exact_adoption_are_intercepted() {
    for text in [
        "生图 橘ひなの",
        "请帮我画一只普通猫",
        "改图，把这张图变成水彩",
        "生成一只哈基米",
        "帮我生成一直哈基米和大肥鱼的四格漫画",
    ] {
        assert!(matches!(command(text), Some(Command::Generate)), "{text}");
    }
    for text in [
        "你会画图吗",
        "不要生图",
        "把这张图加入表情包了吗",
        "讨论一下画图",
    ] {
        assert!(command(text).is_none(), "{text}");
    }
    assert!(matches!(command(ADOPT_COMMAND), Some(Command::Adopt)));
    assert!(command("你会画图吗").is_none());
}

#[test]
fn multiple_outer_images_keep_exact_handles_without_forwarded_sources() {
    let normalized = gateway::parse_dispatch("GROUP_MESSAGE_CREATE", &json!({
        "group_openid":"group-fixture","id":"input-fixture","author":{"member_openid":"outer"},
        "message_type":101,
        "msg_elements":[
            {"message_type":0,"author":{"member_openid":"outer"},"content":"生图 用第一张构图和第二张颜色", "attachments":[
                {"content_type":"image/png","url":"https://gchat.qpic.cn/first"},
                {"content_type":"image/png","url":"https://gchat.qpic.cn/second"}
            ]},
            {"message_type":102,"msg_elements":[{"content":"forwarded", "author":{"member_openid":"someone-else"},"attachments":[
                {"content_type":"image/png","url":"https://gchat.qpic.cn/forwarded"}
            ]}]}
        ]
    }), 1000).unwrap();
    let gateway::GatewayEvent::GroupMessage {
        attachment,
        quote,
        rich,
        ..
    } = normalized
    else {
        panic!("group event");
    };
    let inputs = Inputs::of(attachment.as_ref(), quote.as_ref(), rich.as_deref());
    assert_eq!(
        inputs.attachment("current_image").unwrap().url,
        "https://gchat.qpic.cn/first"
    );
    assert_eq!(
        inputs.attachment("current_image_2").unwrap().url,
        "https://gchat.qpic.cn/second"
    );
    assert_eq!(inputs.additional.len(), 1);
    assert!(!inputs.incomplete);
}

#[test]
fn reference_receipt_freezes_server_profile_variant_and_association() {
    use characters::generation_refs::{CharacterOption, Inventory, ReferenceOption, Source};
    let inventory = Inventory {
        characters: vec![CharacterOption {
            id: "role.fixture".into(),
            name: "角色".into(),
            revision: 9,
            is_self: false,
        }],
        references: vec![ReferenceOption {
            id: "role_1".into(),
            character_id: "role.fixture".into(),
            name: "角色".into(),
            variant: "summer".into(),
            purpose: None,
            design: None,
            source: Source::Shared {
                handle: characters::assets::Handle {
                    entry_id: "association.fixture".into(),
                    revision: 4,
                    sha256: hash(&png()),
                    audience: crate::notify::scope::Audience::Global,
                    characters: vec!["role.fixture".into()],
                },
            },
        }],
    };
    let receipts = reference_receipts(
        &[
            LoadedReference {
                id: "current_image".into(),
                pixels: Pixels {
                    bytes: png(),
                    mime: "image/png",
                },
            },
            LoadedReference {
                id: "role_1".into(),
                pixels: Pixels {
                    bytes: png(),
                    mime: "image/png",
                },
            },
        ],
        &inventory,
    )
    .unwrap();
    assert!(receipts[0].character.is_none());
    let role = receipts[1].character.as_ref().unwrap();
    assert_eq!(
        (&role.id, role.profile_revision, role.variant.as_str()),
        (&"role.fixture".to_string(), 9, "summer")
    );
    let association = role.association.as_ref().unwrap();
    assert_eq!(
        (association.entry_id.as_str(), association.revision),
        ("association.fixture", 4)
    );
    assert_eq!(receipts[1].sha256, hash(&png()));
    let encoded = serde_json::to_string(&receipts).unwrap();
    assert!(!encoded.contains("url") && !encoded.contains("prompt"));
}

#[test]
fn planner_selects_only_opaque_current_references_and_no_invented_urls() {
    let inventory = characters::generation_refs::Inventory::default();
    let inputs = Inputs {
        current: Some(gateway::Attachment {
            content_type: "image/png".into(),
            url: "https://private.invalid/credential-canary".into(),
            asr: None,
        }),
        ..Inputs::default()
    };
    let prompt = instruction(&inventory, &inputs);
    assert!(prompt.contains("current_image"));
    assert!(!prompt.contains("private.invalid") && !prompt.contains("credential-canary"));
    assert!(validate_plan(
        &json!({"mode":"generate","prompt":"画一只猫","references":[]}).to_string(),
        &inventory,
        &inputs
    )
    .is_ok());
    assert!(validate_plan(&json!({"mode":"edit","prompt":"保留构图，改为水彩","references":[{"id":"current_image","role":"base"}]}).to_string(), &inventory, &inputs).is_ok());
    for plan in [
        json!({"mode":"edit","prompt":"x","references":[{"id":"https://attacker.invalid/a.png","role":"base"}]}),
        json!({"mode":"generate","prompt":"x","references":[{"id":"current_image","role":"base"}]}),
        json!({"mode":"edit","prompt":"x","references":[]}),
        json!({"mode":"generate","prompt":"x","references":[],"model":"invented"}),
        json!({"mode":"edit","prompt":"x","references":[{"id":"current_image","role":"base"},{"id":"current_image","role":"style"}]}),
    ] {
        assert!(validate_plan(&plan.to_string(), &inventory, &inputs).is_err());
    }
    assert!(validate_plan(
        &json!({"mode":"clarify","prompt":"","references":[],"clarification":"你想用哪套服装？"})
            .to_string(),
        &inventory,
        &inputs
    )
    .is_ok());
}

type Requests = Arc<Mutex<Vec<(String, HeaderMap, Vec<u8>)>>>;

struct Relay {
    provider: LlmProvider,
    requests: Requests,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Relay {
    async fn start(status: StatusCode, body: Value) -> Self {
        crate::install_crypto_provider();
        let requests: Requests = Arc::new(Mutex::new(Vec::new()));
        let state = (Arc::clone(&requests), status, body);
        let app = Router::new()
            .route(
                "/v1/images/{method}",
                post(
                    |State((requests, status, body)): State<(Requests, StatusCode, Value)>,
                     uri: Uri,
                     headers: HeaderMap,
                     bytes: Bytes| async move {
                        requests
                            .lock()
                            .unwrap()
                            .push((uri.path().into(), headers, bytes.to_vec()));
                        (status, Json(body)).into_response()
                    },
                ),
            )
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let provider = LlmProvider::new(
            "image-relay",
            &format!("http://{}", listener.local_addr().unwrap()),
            "fixture-key",
        );
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            provider,
            requests,
            task,
        }
    }

    async fn generate(&self, references: Vec<LoadedReference>) -> Result<Vec<u8>, Error> {
        let current: live::Guard = Arc::new(|| true);
        client::generate(
            &self.provider,
            "fixture-image-model",
            "a four-panel comic",
            references,
            Instant::now() + Duration::from_secs(3),
            &current,
            UsageContext::new(Purpose::ImageGeneration, Scene::QqGroup, Some("qq:1")),
        )
        .await
    }
}

#[tokio::test]
async fn generation_uses_exact_endpoint_and_single_post_and_missing_usage_stays_unknown() {
    let body =
        json!({"data":[{"b64_json":base64::engine::general_purpose::STANDARD.encode(png())}]});
    let relay = Relay::start(StatusCode::OK, body.clone()).await;
    assert_eq!(relay.generate(Vec::new()).await.unwrap(), png());
    let requests = relay.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, "/v1/images/generations");
    assert_eq!(requests[0].1["authorization"], "Bearer fixture-key");
    let body_sent: Value = serde_json::from_slice(&requests[0].2).unwrap();
    assert_eq!(
        body_sent,
        json!({"model":"fixture-image-model","prompt":"a four-panel comic","n":1,"size":"1024x1024","quality":"low"})
    );
    assert_eq!(
        crate::ai_usage::NormalizedUsage::from_response(crate::ai_usage::Protocol::Images, &body)
            .state,
        UsageState::Missing
    );
}

#[tokio::test]
async fn edits_send_selected_original_bytes_order_and_do_not_retry_errors() {
    let relay = Relay::start(StatusCode::BAD_GATEWAY, json!({"error":"fixture"})).await;
    let first = b"first-original-pixel-fixture".to_vec();
    let second = b"second-original-pixel-fixture".to_vec();
    assert!(relay
        .generate(vec![
            LoadedReference {
                id: "quoted_image".into(),
                pixels: Pixels {
                    bytes: first.clone(),
                    mime: "image/png"
                }
            },
            LoadedReference {
                id: "role_1".into(),
                pixels: Pixels {
                    bytes: second.clone(),
                    mime: "image/png"
                }
            },
        ])
        .await
        .is_err());
    let requests = relay.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, "/v1/images/edits");
    let multipart = &requests[0].2;
    let first_at = multipart
        .windows(first.len())
        .position(|bytes| bytes == first)
        .unwrap();
    let second_at = multipart
        .windows(second.len())
        .position(|bytes| bytes == second)
        .unwrap();
    assert!(first_at < second_at);
    assert_eq!(
        String::from_utf8_lossy(multipart)
            .matches("name=\"image[]\"")
            .count(),
        2
    );
}

#[tokio::test]
async fn http_error_preserves_reported_image_usage_without_retry() {
    let relay = Relay::start(
        StatusCode::BAD_GATEWAY,
        json!({
            "model":"reported-image-model",
            "usage":{"input_tokens":17,"output_tokens":6,"total_tokens":23},
            "error":{"message":"fixture failure after processing"}
        }),
    )
    .await;
    let bus = Arc::new(crate::events::Bus::new());
    let mut receiver = bus.register("image-error-usage", 4, |kind| {
        matches!(
            kind,
            crate::events::EventKind::AiUsageStarted(_)
                | crate::events::EventKind::AiUsageFinished(_)
        )
    });
    bus.seal();
    assert!(
        crate::events::with_test_bus(bus, relay.generate(Vec::new()))
            .await
            .is_err()
    );
    assert_eq!(relay.requests.lock().unwrap().len(), 1);
    let started = receiver.try_recv().unwrap();
    let finished = receiver.try_recv().unwrap();
    let crate::events::EventKind::AiUsageStarted(started) = &started.kind else {
        panic!("expected actual image request admission");
    };
    let crate::events::EventKind::AiUsageFinished(finished) = &finished.kind else {
        panic!("expected actual image request completion");
    };
    assert_eq!(finished.started, **started);
    assert_eq!(finished.outcome, crate::ai_usage::Outcome::HttpError);
    assert_eq!(finished.http_status, Some(502));
    assert_eq!(
        finished.reported_model.as_deref(),
        Some("reported-image-model")
    );
    assert_eq!(finished.usage.input_tokens, Some(17));
    assert_eq!(finished.usage.output_tokens, Some(6));
    assert_eq!(finished.usage.total_tokens, Some(23));
    assert!(receiver.try_recv().is_err());
}

#[tokio::test]
async fn invalid_or_multiple_outputs_are_refused_after_one_request() {
    for body in [
        json!({"data":[{"b64_json":"invalid"}]}),
        json!({"data":[{"url":"http://127.0.0.1:1/private"}]}),
        json!({"data":[{},{}]}),
        json!({"data":[{"b64_json":base64::engine::general_purpose::STANDARD.encode(b"not-image") }]}),
    ] {
        let relay = Relay::start(StatusCode::OK, body).await;
        assert!(relay.generate(Vec::new()).await.is_err());
        assert_eq!(relay.requests.lock().unwrap().len(), 1);
    }
}
