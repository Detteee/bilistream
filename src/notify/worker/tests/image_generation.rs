use super::*;
#[path = "image_generation/plugin_tests.rs"]
mod plugin_tests;
use crate::notify::{bot_control, config::ModelRoute, stickers};
use base64::Engine;

type ImageRequests = Arc<Mutex<Vec<(String, Vec<u8>)>>>;
type ImageState = (Arc<AtomicUsize>, ImageRequests);

struct Images {
    base: String,
    calls: Arc<AtomicUsize>,
    requests: ImageRequests,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Images {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Images {
    async fn start() -> Self {
        let calls = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new().route("/v1/images/{method}", post(
            |State((calls, requests)): State<ImageState>, uri: Uri, body: Bytes| async move {
                calls.fetch_add(1, Ordering::SeqCst);
                if uri.path().ends_with("/generations") {
                    let request: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(request["model"], "image-fixture");
                    assert_eq!(request["n"], 1);
                }
                requests.lock().unwrap().push((uri.path().into(), body.to_vec()));
                let mut bytes = std::io::Cursor::new(Vec::new());
                image::RgbaImage::from_pixel(2, 2, image::Rgba([3, 7, 9, 255]))
                    .write_to(&mut bytes, image::ImageFormat::Png).unwrap();
                axum::Json(json!({"data":[{"b64_json":base64::engine::general_purpose::STANDARD.encode(bytes.into_inner())}]}))
            },
        )).with_state((Arc::clone(&calls), Arc::clone(&requests)));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base,
            calls,
            requests,
            task,
        }
    }
}

fn enable_images(store: &Arc<Store>, planner: &Relay, images: &Images) {
    use crate::notify::{assistant_operations as operations, assistant_plugins as plugins};
    let (mut cfg, revision) = store::load_config(store).unwrap();
    cfg.llm.auto = false;
    let mut image_catalogue = catalog();
    image_catalogue.id = "image-relay".into();
    cfg.llm.providers.push(image_catalogue);
    store::save_config(store, &cfg, revision).unwrap();
    store::save_providers(
        store,
        &cfg,
        None,
        vec![
            LlmProvider::new("p1", planner.base(), "planner-key"),
            LlmProvider::new("image-relay", &images.base, "image-key"),
        ],
        None,
    )
    .unwrap();
    let epoch = operations::epoch_in(&crate::notify::llm::knowledge::open(store).unwrap()).unwrap();
    for (id, revision, command) in [
        (
            "image_fixture_settings",
            1,
            plugins::Command::ImageSettings {
                settings: plugins::ImageSettings {
                    planner_routes: vec![ModelRoute {
                        provider_id: "p1".into(),
                        model_id: "m-1".into(),
                    }],
                    provider_id: "image-relay".into(),
                    model_id: "image-fixture".into(),
                    per_group_hourly: 2,
                },
            },
        ),
        (
            "image_fixture_enable",
            2,
            plugins::Command::Toggle {
                plugin_id: plugins::IMAGE_PLUGIN.into(),
                enabled: true,
                impact_hash: None,
            },
        ),
    ] {
        plugins::execute_guarded(
            store,
            &plugins::WriteRequest {
                operation: operations::OperationKey {
                    epoch,
                    id: id.into(),
                },
                expected_revision: revision,
                command,
            },
            &|| true,
        )
        .unwrap();
    }
    stickers::set_rules(
        store,
        stickers::Rules {
            default_packs: Vec::new(),
            groups: std::collections::BTreeMap::from([(1, vec![stickers::LOCAL_PACK.into()])]),
        },
    )
    .unwrap();
}

fn event(
    message_id: &str,
    actor: &str,
    text: &str,
    quote: Option<gateway::Quote>,
    at: u64,
) -> GatewayEvent {
    GatewayEvent::GroupAt {
        openid: GROUP.into(),
        msg_id: message_id.into(),
        author: Some(actor.into()),
        observed_name: None,
        content: text.into(),
        rich: None,
        attachment: None,
        quote,
        at,
    }
}

async fn settled(worker: &Worker) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while worker.image_generation_slots.available_permits() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("image operation settles");
}

#[tokio::test]
async fn ordinary_member_generates_once_and_only_exact_bot_admin_quote_adopts() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let plan = json!({"mode":"generate","prompt":"以当前角色资料中的Gemini哈基米与DeepSeek大肥鱼形象创作四格漫画，保持各自的角色设计。","references":[]});
    let planner = Relay::start([(200, answer(&plan.to_string()))]).await;
    let images = Images::start().await;
    let (_temp, store) = store();
    crate::notify::llm::characters::fixtures::install(&store);
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &planner, true);
    tick_the_assistant(&store);
    enable_images(&store, &planner, &images);
    mock.script([
        (200, json!({"file_info":"fixture-upload"})),
        (
            200,
            json!({"id":"generated-message","ext_info":{"ref_idx":"generated-reference"}}),
        ),
        (200, json!({"id":"adoption-message"})),
    ]);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "generation-request",
            "ordinary-member",
            "帮我生成一直哈基米和大肥鱼的四格漫画",
            None,
            now,
        ))
        .await;
    worker
        .handle_gateway_event(event(
            "generation-request",
            "ordinary-member",
            "帮我生成一直哈基米和大肥鱼的四格漫画",
            None,
            now,
        ))
        .await;
    settled(&worker).await;
    assert_eq!(planner.calls(), 1, "planner request must be admitted");
    let planner_request = serde_json::to_string(&planner.requests()[0].1).unwrap();
    assert!(planner_request.contains("gemini.cat"));
    assert!(planner_request.contains("deepseek.whale"));
    assert!(planner_request.contains("相关角色资料"));
    assert_eq!(images.calls.load(Ordering::SeqCst), 1);
    assert_eq!(mock.messages().len(), 2, "one upload and one image send");
    assert_eq!(mock.messages()[1].1["msg_type"], 7);
    assert!(stickers::library(&store).unwrap().items.is_empty());
    let controls = bot_control::export(&store).unwrap().unwrap();
    assert!(
        serde_json::to_value(controls).unwrap()["images"]["groups"]["1"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1)
    );
    let quoted = || {
        Some(gateway::Quote {
            ids: vec!["generated-reference".into()],
            content: "quoted words do not authorize".into(),
            attachment: None,
        })
    };
    worker
        .handle_gateway_event(event(
            "unauthorized-adoption",
            "qq-group-admin",
            "把这张图加入表情包",
            quoted(),
            now,
        ))
        .await;
    settled(&worker).await;
    assert!(stickers::library(&store).unwrap().items.is_empty());
    worker
        .handle_gateway_event(event(
            "authorized-adoption",
            OPENID,
            "把这张图加入表情包",
            quoted(),
            now,
        ))
        .await;
    settled(&worker).await;
    let library = stickers::library(&store).unwrap();
    assert_eq!(library.items.len(), 1);
    assert!(library.pending.is_empty());
    assert!(library.items[0]
        .generated
        .as_ref()
        .is_some_and(|membership| membership.local_id == 1));
    assert_eq!(mock.messages().len(), 3);
    assert!(mock.messages()[2].1["content"]
        .as_str()
        .unwrap()
        .contains("已加入本群"));
    assert!(stickers::catalog(&store, None).keys.is_empty());
    assert!(stickers::catalog(&store, Some(2)).keys.is_empty());
    assert_eq!(planner.calls(), 1);
    assert_eq!(images.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn planner_and_image_requests_share_operation_and_captured_memory_binding() {
    use crate::ai_usage::{Outcome, Purpose, Scene};
    use crate::events::EventKind;
    crate::install_crypto_provider();
    let bus = Arc::new(crate::events::Bus::new());
    let mut receiver = bus.register("worker-image-usage", 8, |kind| {
        matches!(kind, EventKind::AiUsageFinished(_))
    });
    bus.seal();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let binding = crate::events::with_sync_test_bus(bus, || {
        runtime.block_on(async {
            let mock = MockQq::start().await;
            let plan = json!({"mode":"generate","prompt":"画一只普通橘猫。","references":[]});
            let planner = Relay::start([(200, answer(&plan.to_string()))]).await;
            let images = Images::start().await;
            let (_temp, store) = store();
            crate::notify::llm::characters::fixtures::install(&store);
            configure(&store, &mock, OPENID);
            configure_assistant(&store, &planner, true);
            tick_the_assistant(&store);
            enable_images(&store, &planner, &images);
            let (mut worker, now) = worker_with(&store).await;
            let binding = crate::notify::llm::memory_binding::snapshot(
                &store,
                memory::Scope::Group(1),
                (0, 0, 0, 0),
            )
            .unwrap();
            worker
                .handle_gateway_event(event(
                    "image-usage-operation",
                    "ordinary-member",
                    "生成一张普通橘猫图片",
                    None,
                    now,
                ))
                .await;
            settled(&worker).await;
            assert_eq!(planner.calls(), 1);
            assert_eq!(images.calls.load(Ordering::SeqCst), 1);
            binding
        })
    });
    let attempts = std::iter::from_fn(|| receiver.try_recv().ok())
        .map(|event| match &event.kind {
            EventKind::AiUsageFinished(attempt) => (**attempt).clone(),
            _ => unreachable!(),
        })
        .collect::<Vec<_>>();
    assert_eq!(attempts.len(), 2);
    let planner = &attempts[0].started.attribution;
    let image = &attempts[1].started.attribution;
    assert_eq!(planner.purpose, Purpose::ImagePlan);
    assert_eq!(image.purpose, Purpose::ImageGeneration);
    assert_eq!(planner.operation_id, image.operation_id);
    assert_eq!(planner.origin_purpose, image.origin_purpose);
    assert_eq!(image.origin_purpose, Purpose::ImagePlan);
    assert_eq!(planner.batch_id, image.batch_id);
    assert_eq!(planner.scene, Scene::QqGroup);
    assert_eq!(image.scene, planner.scene);
    assert_eq!(image.scope_ref, planner.scope_ref);
    let domain = Some(crate::notify::assistant_operations::hash_json(
        &binding.domain,
    ));
    assert_eq!(planner.memory_domain_ref, domain);
    assert_eq!(image.memory_domain_ref, domain);
    assert_eq!(planner.binding_generation, Some(binding.link_generation));
    assert_eq!(image.binding_generation, planner.binding_generation);
    assert!(attempts
        .iter()
        .all(|attempt| attempt.outcome == Outcome::Success));
}

#[tokio::test]
async fn planner_clarification_and_stale_event_never_dispatch_image() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let planner = Relay::start([(200, answer(&json!({
        "mode":"clarify","prompt":"","references":[],"clarification":"你想使用哪套角色服装？"
    }).to_string()))]).await;
    let images = Images::start().await;
    let (_temp, store) = store();
    crate::notify::llm::characters::fixtures::install(&store);
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &planner, true);
    tick_the_assistant(&store);
    enable_images(&store, &planner, &images);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "stale",
            "ordinary-member",
            "生图 两种服装",
            None,
            now - 301,
        ))
        .await;
    assert_eq!(planner.calls(), 0);
    let user_request = "生成一张Gemini单人头像";
    let snapshot = crate::notify::llm::characters::Snapshot::capture(
        &store,
        memory::Scope::Group(1),
        &format!("角色绘图 {user_request}"),
    )
    .unwrap();
    let roles = snapshot.generation_references(&store).unwrap();
    assert!(roles
        .characters
        .iter()
        .any(|character| character.id == "gemini.cat"));
    let role_context = snapshot.context_measured().0;
    assert!(!role_context.is_empty());
    worker
        .handle_gateway_event(event(
            "clarification",
            "ordinary-member",
            user_request,
            None,
            now,
        ))
        .await;
    settled(&worker).await;
    assert_eq!(planner.calls(), 1);
    assert_eq!(images.calls.load(Ordering::SeqCst), 0);
    assert_eq!(mock.messages().len(), 1);
    assert!(mock.messages()[0].1["content"]
        .as_str()
        .unwrap()
        .contains("哪套角色服装"));
    assert!(stickers::library(&store).unwrap().items.is_empty());
    let requests = planner.requests();
    let messages = requests[0].1["messages"].as_array().unwrap();
    assert!(messages.iter().any(|message| message["role"] == "system"
        && message["content"]
            .as_str()
            .is_some_and(|content| content == role_context)));
    assert!(messages.iter().any(|message| message["role"] == "user"
        && message["content"]
            .as_str()
            .is_some_and(|content| content.contains(user_request))));
}

#[tokio::test]
async fn full_artifact_storage_reports_failure_without_paid_dispatch() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let planner = Relay::start([]).await;
    let images = Images::start().await;
    let (_temp, store) = store();
    crate::notify::llm::characters::fixtures::install(&store);
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &planner, true);
    tick_the_assistant(&store);
    enable_images(&store, &planner, &images);
    let group_binding = stickers::generated::binding(&store, 1).unwrap();
    for index in 0..8 {
        assert!(stickers::generated::reserve(
            &store,
            stickers::generated::Reservation {
                operation_id: stickers::generated::operation_id(
                    1,
                    &group_binding,
                    &format!("filled-{index}")
                ),
                local_id: 1,
                group_binding: group_binding.clone(),
                request_digest: "a".repeat(64),
                model: "fixture".into(),
                provider_id: "image-relay".into(),
            },
            30,
            now_secs().saturating_sub(3601),
            &|| true
        )
        .unwrap());
    }
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "full-storage",
            "ordinary-member",
            "生成一张小猫图片",
            None,
            now,
        ))
        .await;
    settled(&worker).await;
    assert_eq!(planner.calls(), 0);
    assert_eq!(images.calls.load(Ordering::SeqCst), 0);
    let messages = mock.messages();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].1["content"]
        .as_str()
        .unwrap()
        .contains("无法保存生图记录"));
    let controls = bot_control::export(&store).unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(controls).unwrap()["images"]["groups"]["1"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}
