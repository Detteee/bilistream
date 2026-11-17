use super::*;
use crate::ai_usage::{
    AttemptFinished, Omission, OmissionKind, Outcome, Purpose, Scene, SourceCount, SourceKind,
    Stage, UsageContext, UsageState,
};
use crate::events::{Bus, Event, EventKind};
use crate::notify::config::{
    Auth, Effort, EffortKind, LlmModel, Protocol, Provider, ThinkingFormat,
};
use crate::notify::llm::{search, usage};
use crate::notify::store::LlmProvider;
use axum::{
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

#[derive(Clone)]
struct Reply {
    status: StatusCode,
    body: Value,
    delay: Duration,
}

impl Reply {
    fn ok(body: Value) -> Self {
        Self {
            status: StatusCode::OK,
            body,
            delay: Duration::ZERO,
        }
    }

    fn status(status: StatusCode, body: Value) -> Self {
        Self {
            status,
            body,
            delay: Duration::ZERO,
        }
    }

    fn delayed(body: Value, delay: Duration) -> Self {
        Self {
            status: StatusCode::OK,
            body,
            delay,
        }
    }
}

#[derive(Default)]
struct RelayState {
    script: VecDeque<Reply>,
    requests: Vec<Value>,
    arrived: Arc<tokio::sync::Notify>,
}

struct Relay {
    base: String,
    state: Arc<Mutex<RelayState>>,
    arrived: Arc<tokio::sync::Notify>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Relay {
    async fn start(script: impl IntoIterator<Item = Reply>) -> Self {
        crate::install_crypto_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let arrived = Arc::new(tokio::sync::Notify::new());
        let state = Arc::new(Mutex::new(RelayState {
            script: script.into_iter().collect(),
            requests: Vec::new(),
            arrived: Arc::clone(&arrived),
        }));
        let app = Router::new()
            .route("/chat/completions", post(relay))
            .route("/responses", post(relay))
            .route("/messages", post(relay))
            .with_state(Arc::clone(&state));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base,
            state,
            arrived,
            task,
        }
    }

    fn requests(&self) -> Vec<Value> {
        self.state.lock().unwrap().requests.clone()
    }
}

async fn relay(State(state): State<Arc<Mutex<RelayState>>>, body: Bytes) -> Response {
    let request = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let reply = {
        let mut state = state.lock().unwrap();
        state.requests.push(request);
        state.arrived.notify_one();
        state
            .script
            .pop_front()
            .unwrap_or_else(|| Reply::ok(json!({})))
    };
    if !reply.delay.is_zero() {
        tokio::time::sleep(reply.delay).await;
    }
    (reply.status, Json(reply.body)).into_response()
}

fn model() -> LlmModel {
    LlmModel {
        id: "model-test".into(),
        name: "测试模型".into(),
        vision: false,
        context_window: 4096,
        max_tokens: 384,
        reasoning: String::new(),
        efforts: vec![Effort {
            id: "off".into(),
            kind: EffortKind::Off,
        }],
    }
}

fn route(base: &str, protocol: Protocol, provider: &str, key: &str) -> Route {
    let model = model();
    let catalog = Provider {
        id: provider.to_string(),
        name: "测试提供商".into(),
        protocol,
        auth: Auth::Auto,
        thinking_format: ThinkingFormat::Openai,
        models: vec![model.clone()],
    };
    Route::new(&catalog, LlmProvider::new(provider, base, key), model)
}

fn messages() -> Vec<Message> {
    vec![
        Message::system("人格规则"),
        Message::user("第一条历史"),
        Message::assistant("上一条回答"),
        Message::user("现在请回答"),
    ]
}

fn context(purpose: Purpose, scene: Scene) -> UsageContext {
    let scope = if scene == Scene::BiliRoom {
        "bilibili:8"
    } else {
        "qq:group-test"
    };
    let mut context = UsageContext::new(purpose, scene, Some(scope));
    context.operation_id = "operation:complete-test".into();
    context.origin_purpose = purpose;
    context.batch_id = Some("batch:complete-test".into());
    context.memory_domain_ref = Some("memory:domain-test".into());
    context.binding_generation = Some(3);
    context
}

fn sources() -> Vec<SourceCount> {
    let messages = messages();
    vec![
        SourceCount {
            kind: SourceKind::PersonaRules,
            chars: messages[0].content.chars().count() as u64,
            items: 1,
        },
        SourceCount {
            kind: SourceKind::History,
            chars: messages[1..3]
                .iter()
                .map(|message| message.content.chars().count() as u64)
                .sum(),
            items: 2,
        },
        SourceCount {
            kind: SourceKind::CurrentInput,
            chars: messages[3].content.chars().count() as u64,
            items: 1,
        },
    ]
}

fn receipt(protocol: Protocol, text: Option<&str>, total: u64) -> Value {
    match protocol {
        Protocol::ChatCompletions => {
            let mut body = json!({
                "model":"model-test",
                "usage":{"prompt_tokens":total.saturating_sub(4),"completion_tokens":4,"total_tokens":total}
            });
            body["choices"] = json!([{"message":{"content":text}}]);
            body
        }
        Protocol::Responses => json!({
            "model":"model-test",
            "usage":{"input_tokens":total.saturating_sub(4),"output_tokens":4,"total_tokens":total},
            "output":[{"type":"message","content":[{"type":"output_text","text":text.unwrap_or("")}]}]
        }),
        Protocol::AnthropicMessages => json!({
            "model":"model-test",
            "usage":{"input_tokens":total.saturating_sub(4),"output_tokens":4,
                "cache_read_input_tokens":0,"cache_creation_input_tokens":0},
            "content":[{"type":"text","text":text.unwrap_or("")}]
        }),
    }
}

fn tool_call() -> Value {
    json!({
        "model":"model-test",
        "usage":{"prompt_tokens":20,"completion_tokens":3,"total_tokens":23},
        "choices":[{"message":{"content":null,"tool_calls":[{
            "id":"unknown-1","type":"function",
            "function":{"name":"unlisted_tool","arguments":"{}"}
        }]}}]
    })
}

fn bus() -> (Arc<Bus>, mpsc::Receiver<Arc<Event>>) {
    let bus = Arc::new(Bus::new());
    let receiver = bus.register("complete-usage", 32, |kind| {
        matches!(
            kind,
            EventKind::AiUsageStarted(_) | EventKind::AiUsageFinished(_)
        )
    });
    bus.seal();
    (bus, receiver)
}

fn finished(receiver: &mut mpsc::Receiver<Arc<Event>>) -> Vec<AttemptFinished> {
    let mut attempts = Vec::new();
    let mut starts = BTreeMap::new();
    while let Ok(event) = receiver.try_recv() {
        match &event.kind {
            EventKind::AiUsageStarted(started) => {
                assert!(starts
                    .insert((started.meter_boot, started.sequence), (**started).clone())
                    .is_none());
            }
            EventKind::AiUsageFinished(finished) => {
                assert_eq!(
                    starts.remove(&(finished.started.meter_boot, finished.started.sequence)),
                    Some(finished.started.clone())
                );
                attempts.push((**finished).clone());
            }
            _ => panic!("unexpected event"),
        }
    }
    assert!(
        starts.is_empty(),
        "every admitted attempt needs one terminal event"
    );
    attempts
}

fn source(snapshot: &crate::ai_usage::ContextSnapshot, kind: SourceKind) -> Option<SourceCount> {
    snapshot
        .sources
        .iter()
        .find(|source| source.kind == kind)
        .cloned()
}

async fn run_scoped<T>(context: UsageContext, future: impl std::future::Future<Output = T>) -> T {
    usage::scope(context, sources(), Vec::new(), future).await
}

#[tokio::test]
async fn fallback_records_both_real_requests_and_preserves_context() {
    let failed = Relay::start([Reply::status(
        StatusCode::BAD_GATEWAY,
        receipt(Protocol::ChatCompletions, None, 13),
    )])
    .await;
    let successful = Relay::start([Reply::ok(receipt(
        Protocol::ChatCompletions,
        Some("fallback answer"),
        18,
    ))])
    .await;
    let unused = Relay::start([Reply::ok(receipt(
        Protocol::ChatCompletions,
        Some("unused answer"),
        12,
    ))])
    .await;
    let routes = vec![
        route(
            &failed.base,
            Protocol::ChatCompletions,
            "provider-a",
            "key-a",
        ),
        route(
            &successful.base,
            Protocol::ChatCompletions,
            "provider-b",
            "key-b",
        ),
        route(
            &unused.base,
            Protocol::ChatCompletions,
            "provider-c",
            "key-c",
        ),
    ];
    let (bus, mut receiver) = bus();
    let answer = crate::events::with_test_bus(
        bus,
        run_scoped(
            context(Purpose::Learning, Scene::BiliRoom),
            chat_evidence(&client(), &routes, &messages(), None, &|| true),
        ),
    )
    .await
    .unwrap();
    assert_eq!(answer.text, "fallback answer");
    assert_eq!(failed.requests().len(), 1);
    assert_eq!(successful.requests().len(), 1);
    assert!(unused.requests().is_empty());
    assert_eq!(successful.requests()[0]["max_tokens"], 384);
    let attempts = finished(&mut receiver);
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].outcome, Outcome::HttpError);
    assert_eq!(attempts[0].http_status, Some(502));
    assert_eq!(attempts[0].usage.total_tokens, Some(13));
    assert_eq!(attempts[1].outcome, Outcome::Success);
    assert_eq!(attempts[1].usage.total_tokens, Some(18));
    assert_eq!(
        attempts[0].started.attribution.operation_id,
        "operation:complete-test"
    );
    assert_eq!(
        attempts[1].started.attribution.operation_id,
        "operation:complete-test"
    );
    assert_eq!(
        attempts[1].started.attribution.batch_id.as_deref(),
        Some("batch:complete-test")
    );
    assert_eq!(
        attempts[1].started.attribution.memory_domain_ref.as_deref(),
        Some("memory:domain-test")
    );
    assert_eq!(attempts[0].started.attribution.purpose, Purpose::Learning);
    assert_eq!(attempts[0].started.attribution.scene, Scene::BiliRoom);
    assert_eq!(attempts[1].started.attribution.purpose, Purpose::Learning);
    assert_eq!(attempts[1].started.attribution.scene, Scene::BiliRoom);
    assert_eq!(attempts[1].started.attribution.stage, Stage::Fallback);
    assert_eq!(attempts[1].started.model.provider_id, "provider-b");
    assert_eq!(attempts[1].started.model.context_window_tokens, Some(4096));
    assert_eq!(
        attempts[1].started.context.requested_output_tokens,
        Some(384)
    );
    assert_eq!(attempts[1].started.context.request.messages, 4);
    let wire_chars = successful.requests()[0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["content"].as_str().unwrap().chars().count() as u64)
        .sum::<u64>();
    assert_eq!(attempts[1].started.context.request.text_chars, wire_chars);
    assert!(source(&attempts[1].started.context, SourceKind::PersonaRules).is_some());
    assert!(source(&attempts[1].started.context, SourceKind::History).is_some());
    assert!(!serde_json::to_string(&attempts[1])
        .unwrap()
        .contains("key-b"));
}

#[tokio::test]
async fn tool_continuation_records_new_attempt_with_tool_stage_and_cap() {
    let relay = Relay::start([
        Reply::ok(tool_call()),
        Reply::ok(receipt(Protocol::ChatCompletions, Some("tool answer"), 27)),
    ])
    .await;
    let route = route(
        &relay.base,
        Protocol::ChatCompletions,
        "provider-tools",
        "key-tools",
    );
    let search = search::Search::from_candidates(
        vec![search::ReadyProvider {
            id: "search".into(),
            kind: crate::notify::config::SearchKind::Bing,
            endpoint: format!("{}/unused", relay.base),
            key: zeroize::Zeroizing::new(String::new()),
        }],
        1,
    )
    .unwrap();
    let tools = super::super::tools::TurnTools::web_only(Arc::new(search));
    let (bus, mut receiver) = bus();
    let answer = crate::events::with_test_bus(
        bus,
        run_scoped(
            context(Purpose::Reply, Scene::QqGroup),
            chat_evidence(&client(), &[route], &messages(), Some(&tools), &|| true),
        ),
    )
    .await
    .unwrap();
    assert_eq!(answer.text, "tool answer");
    let requests = relay.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[0]["tools"].is_array());
    assert_eq!(requests[0]["max_tokens"], 384);
    assert!(requests[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["role"] == "tool"));
    assert_eq!(requests[1]["max_tokens"], 384);
    let attempts = finished(&mut receiver);
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].outcome, Outcome::Success);
    assert_eq!(attempts[1].outcome, Outcome::Success);
    assert_eq!(attempts[0].started.attribution.stage, Stage::Initial);
    assert_eq!(
        attempts[1].started.attribution.stage,
        Stage::ToolContinuation
    );
    assert_eq!(
        attempts[0].started.attribution.operation_id,
        attempts[1].started.attribution.operation_id
    );
    assert!(source(&attempts[0].started.context, SourceKind::ToolDefinitions).is_some());
    assert!(attempts[1].started.context.request.tool_results >= 1);
    assert_eq!(
        attempts[1].started.context.requested_output_tokens,
        Some(384)
    );
    assert_eq!(attempts[1].usage.total_tokens, Some(27));
}

#[tokio::test]
async fn absent_and_invalid_usage_are_retained_without_fake_zero_tokens() {
    for body in [
        json!({"choices":[{"message":{"content":"missing"}}]}),
        json!({"usage":"invalid","choices":[{"message":{"content":"invalid"}}]}),
    ] {
        let relay = Relay::start([Reply::ok(body)]).await;
        let route = route(
            &relay.base,
            Protocol::ChatCompletions,
            "provider-usage",
            "key-usage",
        );
        let (protocol_bus, mut receiver) = bus();
        let result = crate::events::with_test_bus(
            protocol_bus,
            run_scoped(
                context(Purpose::Reply, Scene::QqGroup),
                chat_evidence(&client(), &[route], &messages(), None, &|| true),
            ),
        )
        .await
        .unwrap();
        assert!(!result.text.is_empty());
        let attempts = finished(&mut receiver);
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].usage.total_tokens, None);
        assert!(matches!(
            attempts[0].usage.state,
            UsageState::Missing | UsageState::Invalid
        ));
    }
}

#[tokio::test]
async fn late_revocation_keeps_paid_receipt_but_stops_delivery_without_retry() {
    let relay = Relay::start([Reply::ok(receipt(
        Protocol::ChatCompletions,
        Some("retired"),
        22,
    ))])
    .await;
    let route = route(
        &relay.base,
        Protocol::ChatCompletions,
        "provider-retired",
        "key-retired",
    );
    let current = || relay.requests().is_empty();
    let (bus, mut receiver) = bus();
    let result = crate::events::with_test_bus(
        bus,
        run_scoped(
            context(Purpose::Reply, Scene::QqGroup),
            chat_guarded(&client(), &[route], &messages(), None, &current),
        ),
    )
    .await;
    assert_eq!(result, Err(Fail::NoRoute));
    assert_eq!(relay.requests().len(), 1);
    let attempts = finished(&mut receiver);
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].outcome, Outcome::Success);
    assert_eq!(attempts[0].usage.total_tokens, Some(22));
}

#[tokio::test]
async fn caller_cancellation_emits_one_cancelled_attempt_without_receipt() {
    let relay = Relay::start([Reply::delayed(
        receipt(Protocol::ChatCompletions, Some("late"), 31),
        Duration::from_secs(5),
    )])
    .await;
    let route = route(
        &relay.base,
        Protocol::ChatCompletions,
        "provider-cancel",
        "key-cancel",
    );
    let (bus, mut receiver) = bus();
    let http = client();
    let routes = [route];
    let messages = messages();
    crate::events::with_test_bus(
        bus,
        run_scoped(context(Purpose::Reply, Scene::QqGroup), async {
            let mut call = Box::pin(chat_guarded(&http, &routes, &messages, None, &|| true));
            tokio::select! {
                _ = relay.arrived.notified() => {},
                _ = &mut call => panic!("delayed response completed before cancellation"),
            }
            drop(call);
        }),
    )
    .await;
    assert_eq!(relay.requests().len(), 1);
    let attempts = finished(&mut receiver);
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].outcome, Outcome::Cancelled);
    assert_eq!(attempts[0].usage.total_tokens, None);
}

#[tokio::test]
async fn no_route_is_a_preflight_skip_and_each_protocol_keeps_its_receipt() {
    let invalid = route(
        "http://127.0.0.1:1",
        Protocol::ChatCompletions,
        "provider-empty",
        "",
    );
    let (preflight_bus, mut receiver) = bus();
    let result = crate::events::with_test_bus(
        preflight_bus,
        run_scoped(
            context(Purpose::Reply, Scene::QqGroup),
            chat_guarded(&client(), &[invalid], &messages(), None, &|| true),
        ),
    )
    .await;
    assert_eq!(result, Err(Fail::NoRoute));
    assert!(finished(&mut receiver).is_empty());

    for protocol in [
        Protocol::ChatCompletions,
        Protocol::Responses,
        Protocol::AnthropicMessages,
    ] {
        let body = receipt(protocol, Some("protocol"), 19);
        let relay = Relay::start([Reply::ok(body)]).await;
        let route = route(&relay.base, protocol, "provider-protocol", "key-protocol");
        let (bus, mut receiver) = bus();
        let result = crate::events::with_test_bus(
            bus,
            run_scoped(
                context(Purpose::Reply, Scene::QqGroup),
                chat_guarded(&client(), &[route], &messages(), None, &|| true),
            ),
        )
        .await
        .unwrap();
        assert_eq!(result, "protocol");
        let attempts = finished(&mut receiver);
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].usage.total_tokens, Some(19));
        assert_eq!(
            attempts[0].started.context.requested_output_tokens,
            Some(384)
        );
    }
}

#[tokio::test]
async fn text_retry_records_only_the_removed_images() {
    let relay = Relay::start([
        Reply::status(
            StatusCode::BAD_REQUEST,
            json!({"error":{"message":"image unsupported"}}),
        ),
        Reply::ok(receipt(Protocol::ChatCompletions, Some("text retry"), 20)),
    ])
    .await;
    let mut route = route(
        &relay.base,
        Protocol::ChatCompletions,
        "vision",
        "synthetic-key",
    );
    route.model.vision = true;
    let messages = [
        Message::user("what is visible").with_image(super::super::Image {
            media_type: "image/png",
            base64: "c3ludGhldGljLWltYWdl".into(),
            picture: super::super::Picture::Still,
        }),
    ];
    let (bus, mut receiver) = bus();
    crate::events::with_test_bus(
        bus,
        run_scoped(
            context(Purpose::Reply, Scene::QqGroup),
            chat_guarded(&client(), &[route], &messages, None, &|| true),
        ),
    )
    .await
    .unwrap();
    let attempts = finished(&mut receiver);
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].started.context.request.images, 1);
    assert!(!attempts[0]
        .started
        .context
        .omissions
        .iter()
        .any(|omission| omission.kind == crate::ai_usage::OmissionKind::ImagesRemoved));
    assert_eq!(attempts[1].started.context.request.images, 0);
    assert!(attempts[1]
        .started
        .context
        .omissions
        .iter()
        .any(
            |omission| omission.kind == crate::ai_usage::OmissionKind::ImagesRemoved
                && omission.items == Some(1)
        ));
}

#[tokio::test]
async fn tool_round_on_fallback_is_still_a_tool_continuation() {
    let relay = Relay::start([
        Reply::ok(tool_call()),
        Reply::ok(receipt(Protocol::ChatCompletions, Some("done"), 25)),
    ])
    .await;
    let route = route(
        &relay.base,
        Protocol::ChatCompletions,
        "fallback",
        "synthetic-key",
    );
    let search = search::Search::from_candidates(
        vec![search::ReadyProvider {
            id: "unused".into(),
            kind: crate::notify::config::SearchKind::Bing,
            endpoint: format!("{}/unused", relay.base),
            key: zeroize::Zeroizing::new(String::new()),
        }],
        1,
    )
    .unwrap();
    let tools = super::super::tools::TurnTools::web_only(Arc::new(search));
    let (bus, mut receiver) = bus();
    crate::events::with_test_bus(
        bus,
        run_scoped(
            context(Purpose::Reply, Scene::QqGroup),
            usage::fallback(Box::pin(chat_guarded(
                &client(),
                &[route],
                &messages(),
                Some(&tools),
                &|| true,
            ))),
        ),
    )
    .await
    .unwrap();
    let attempts = finished(&mut receiver);
    assert_eq!(attempts.len(), 2);
    assert_eq!(attempts[0].started.attribution.stage, Stage::Fallback);
    assert_eq!(
        attempts[1].started.attribution.stage,
        Stage::ToolContinuation
    );
}

#[tokio::test]
async fn judge_vision_and_two_reply_attempts_share_one_operation_and_canonical_binding() {
    use crate::notify::llm::{decide, knowledge, memory, memory_binding, prompt, room};
    let relay = Relay::start([
        Reply::ok(json!({"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12},
            "choices":[{"message":{"content":"{\"should_reply\":0.95,\"intent\":\"asking_the_bot\"}"}}]})),
        Reply::ok(receipt(Protocol::ChatCompletions, Some("visible image fact"), 17)),
        Reply::status(StatusCode::BAD_GATEWAY, receipt(Protocol::ChatCompletions, None, 13)),
        Reply::ok(receipt(Protocol::ChatCompletions, Some("reply after judge"), 19)),
    ]).await;
    let scope = memory::Scope::Bilibili(8);
    let binding = memory_binding::MemoryBinding {
        domain: crate::notify::scope::Domain::QqGroup {
            local_id: 3,
            binding: "stable-group-binding".into(),
        },
        source_scope: scope,
        source_binding: (1, 2, 3, 4),
        link_generation: 7,
    };
    let mut context = usage::context(Purpose::Reply, scope);
    usage::bind(&mut context, Some(&binding));
    let judge = decide::Judge::new(
        &crate::notify::config::LlmDecide {
            enabled: true,
            endpoint: relay.base.clone(),
            model: "model-test".into(),
            ..Default::default()
        },
        "synthetic-key",
    )
    .unwrap();
    let situation = decide::Situation {
        bilibili: true,
        line: "reply please".into(),
        ..Default::default()
    };
    let mut vision = route(
        &relay.base,
        Protocol::ChatCompletions,
        "vision-provider",
        "synthetic-key",
    );
    vision.model.vision = true;
    vision.model.max_tokens = 8192;
    let mut fallback = route(
        &relay.base,
        Protocol::ChatCompletions,
        "fallback-provider",
        "synthetic-key",
    );
    fallback.model.max_tokens = 256;
    fallback.model.context_window = 8192;
    let mut routes = [
        route(
            &relay.base,
            Protocol::ChatCompletions,
            "reply-provider",
            "synthetic-key",
        ),
        fallback,
    ];
    let mut log = room::RoomLog::default();
    log.push(room::LogLine::member(
        1,
        None,
        "先前一行",
        false,
        false,
        "old",
    ));
    log.push(room::LogLine::member(
        2,
        None,
        "字".repeat(250),
        false,
        false,
        "retained",
    ));
    let transcript = log.transcript(
        "current",
        3,
        room::TranscriptBudget {
            lines: 1,
            chars: 2000,
            idle_secs: 100,
        },
    );
    let (aliases, alias_omission) = prompt::build_roster_block_from_map(
        &std::collections::HashMap::from([("频道".into(), vec!["别名".repeat(900)])]),
    );
    let knowledge =
        knowledge::fit_hits_measured(vec!["噪".repeat(600), "相关材料".into()], "相关", 2, 480);
    let mut omissions = transcript.omissions.clone();
    omissions.extend(alias_omission);
    omissions.extend(knowledge.omissions.clone());
    assert_eq!(omissions.len(), 4);
    assert!(omissions.contains(&Omission {
        kind: OmissionKind::TranscriptLines,
        items: Some(1),
        chars: None,
    }));
    assert!(omissions.contains(&Omission {
        kind: OmissionKind::TranscriptCharacters,
        items: Some(1),
        chars: Some(50),
    }));
    assert!(omissions.contains(&Omission {
        kind: OmissionKind::KnowledgeSkipped,
        items: Some(1),
        chars: Some(600),
    }));
    let (bus, mut receiver) = bus();
    crate::events::with_test_bus(bus, async {
        assert!(judge.ask_metered(&situation, &context).await.unwrap().speak);
        let carried_context = context.clone();
        let reply_context = usage::reply_context(Some(&carried_context), scope);
        let description = usage::scope(
            reply_context.clone(),
            Vec::new(),
            omissions.clone(),
            usage::stage(
                Purpose::Vision,
                Stage::ImageFacts,
                describe_with(
                    &client(),
                    &vision,
                    super::super::Image {
                        media_type: "image/png",
                        base64: "c3ludGhldGljLWltYWdl".into(),
                        picture: super::super::Picture::Still,
                    },
                    "only visible facts",
                ),
            ),
        )
        .await
        .unwrap();
        let prompt_context = prompt::Context {
            scene: prompt::Scene::Bilibili,
            snapshot: None,
            aliases: aliases.as_deref(),
            pins: &[],
            recalled: &[],
            member: None,
            knowledge: &knowledge.lines,
            memes: &[],
            room: prompt::RoomView::of(&transcript, None),
            brief: None,
            stickers: &[],
            picture: None,
            image_description: Some(&description),
            image_source: None,
            image_meaning: None,
            search: false,
            unasked: false,
            continuing: false,
            force_followup: false,
        };
        let (messages, sections, history_omissions) =
            prompt::assemble_with_omissions("人格规则", &[], "现在请回答", &prompt_context);
        assert!(history_omissions.is_empty());
        let mut sources = vec![
            SourceCount {
                kind: SourceKind::PersonaRules,
                chars: messages[0].content.chars().count() as u64,
                items: 1,
            },
            SourceCount {
                kind: SourceKind::CurrentInput,
                chars: messages.last().unwrap().content.chars().count() as u64,
                items: 1,
            },
        ];
        sources.extend(sections.iter().map(|section| SourceCount {
            kind: match section.key {
                "transcript" => SourceKind::History,
                "aliases" => SourceKind::Aliases,
                "knowledge" => SourceKind::Knowledge,
                "image_description" => SourceKind::VisualDescription,
                _ => SourceKind::Other,
            },
            chars: section.chars as u64,
            items: section.items as u32,
        }));
        let answer = usage::scope(
            reply_context,
            sources,
            omissions.clone(),
            chat_guarded(&client(), &routes, &messages, None, &|| true),
        )
        .await
        .unwrap();
        assert_eq!(answer, "reply after judge");
    })
    .await;
    let attempts = finished(&mut receiver);
    let requests = relay.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(attempts.len(), 4);
    assert_eq!(attempts[0].started.attribution.purpose, Purpose::Judge);
    assert_eq!(attempts[1].started.attribution.purpose, Purpose::Vision);
    assert_eq!(attempts[2].started.attribution.purpose, Purpose::Reply);
    assert_eq!(attempts[3].started.attribution.purpose, Purpose::Reply);
    assert_eq!(attempts[1].started.attribution.stage, Stage::ImageFacts);
    assert_eq!(attempts[2].started.attribution.stage, Stage::Initial);
    assert_eq!(attempts[3].started.attribution.stage, Stage::Fallback);
    assert_eq!(attempts[2].outcome, Outcome::HttpError);
    assert_eq!(attempts[3].outcome, Outcome::Success);
    assert_eq!(attempts[1].started.context.request.images, 1);
    assert_eq!(
        attempts[1].started.context.requested_output_tokens,
        Some(1024)
    );
    assert_eq!(
        attempts[2].started.context.requested_output_tokens,
        Some(384)
    );
    assert_eq!(
        attempts[3].started.context.requested_output_tokens,
        Some(256)
    );
    assert_eq!(requests[1]["max_tokens"], 1024);
    assert_eq!(requests[2]["max_tokens"], 384);
    assert_eq!(requests[3]["max_tokens"], 256);
    assert!(attempts[0].started.context.omissions.is_empty());
    assert!(attempts[1].started.context.omissions.is_empty());
    assert_eq!(attempts[2].started.context.omissions, omissions);
    assert_eq!(attempts[3].started.context.omissions, omissions);
    routes[1].model.context_window = 64000;
    assert_eq!(attempts[2].started.model.context_window_tokens, Some(4096));
    assert_eq!(attempts[3].started.model.context_window_tokens, Some(8192));
    for (attempt, request) in attempts.iter().zip(&requests).skip(2) {
        let chars = request["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|message| message["content"].as_str().unwrap().chars().count() as u64)
            .sum::<u64>();
        assert_eq!(attempt.started.context.request.text_chars, chars);
        assert_eq!(attempt.started.context.request.images, 0);
        for kind in [
            SourceKind::PersonaRules,
            SourceKind::CurrentInput,
            SourceKind::History,
            SourceKind::Aliases,
            SourceKind::Knowledge,
            SourceKind::VisualDescription,
        ] {
            assert!(attempt
                .started
                .context
                .sources
                .iter()
                .any(|source| source.kind == kind && source.chars > 0 && source.items > 0));
        }
    }
    assert_eq!(
        attempts
            .iter()
            .map(|attempt| (attempt.started.meter_boot, attempt.started.sequence))
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        4
    );
    for attempt in &attempts {
        assert_eq!(
            attempt.started.attribution.operation_id,
            context.operation_id
        );
        assert_eq!(attempt.started.attribution.origin_purpose, Purpose::Reply);
        assert_eq!(attempt.started.attribution.scene, Scene::BiliRoom);
        assert_eq!(
            attempt.started.attribution.scope_ref.as_deref(),
            Some("bilibili:8")
        );
        assert_eq!(
            attempt.started.attribution.memory_domain_ref.as_deref(),
            Some(crate::notify::assistant_operations::hash_json(&binding.domain).as_str())
        );
        assert_eq!(attempt.started.attribution.binding_generation, Some(7));
    }
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch(crate::history::ai_usage::SCHEMA)
        .unwrap();
    for attempt in &attempts {
        crate::history::ai_usage::record_started(
            &connection,
            "node",
            &attempt.started,
            str::to_string,
        )
        .unwrap();
        crate::history::ai_usage::record_finished(&connection, "node", attempt, str::to_string)
            .unwrap();
        crate::history::ai_usage::record_finished(&connection, "node", attempt, str::to_string)
            .unwrap();
    }
    let query = crate::history::ai_usage::UsageQuery {
        from: attempts[0].started.started_at.saturating_sub(1) as i64,
        to: (attempts[3].finished_at + 1) as i64,
        operation_id: Some(context.operation_id.clone()),
        ..Default::default()
    };
    let summary = crate::history::ai_usage::summary(&connection, "node", &query).unwrap();
    assert_eq!(summary.operation_count, 1);
    assert_eq!(summary.totals.attempts, 4);
    assert_eq!(summary.totals.total_tokens, 61);
    assert_eq!(
        summary
            .purposes
            .iter()
            .map(|group| group.totals.total_tokens)
            .sum::<u64>(),
        61
    );
    assert_eq!(
        summary
            .purposes
            .iter()
            .map(|group| group.totals.attempts)
            .sum::<u64>(),
        4
    );
    let id = format!(
        "node:{:x}:{}",
        attempts[3].started.meter_boot, attempts[3].started.sequence
    );
    let detail = crate::history::ai_usage::context(&connection, "node", &query, &id).unwrap();
    assert_eq!(detail.operation.len(), 4);
    assert_eq!(
        detail.request.unwrap().started.context,
        attempts[3].started.context
    );
}

#[tokio::test]
async fn caption_records_omissions_from_its_complete_knowledge_selection() {
    use crate::notify::config::{KnowledgeReply, KnowledgeSource, LlmConfig};
    use crate::notify::llm::{comment, knowledge, ReplyPlan};
    let temp = crate::notify::test_support::TestStore::new("caption-usage-omissions");
    let complete = "OreApo 是 Hinano 与 Kamito 的组合；此资料仅说明组合关系。";
    let oversized = format!("OreApo 的活动记录：{}", "完整活动说明。".repeat(100));
    let body = format!("{oversized}\n\n{complete}");
    let document = knowledge::upload(
        &temp.1,
        "caption.md",
        "关系资料",
        body.as_bytes(),
        knowledge::Scope::all(),
    )
    .unwrap();
    let sources = knowledge::SourcePlan::of(&LlmConfig {
        knowledge_sources: Some(std::collections::BTreeMap::from([(
            document.id,
            KnowledgeSource {
                reply: KnowledgeReply::Off,
                caption: true,
            },
        )])),
        ..Default::default()
    });
    let brief = comment::Brief {
        name: "OreApo",
        is_premiere: false,
        aliases: &[],
        title: None,
        platforms: &[],
        recent: &[],
        collabs: None,
        start: None,
        cover: None,
    };
    let knowledge = sources.caption_measured(&temp.1, &comment::caption_query(&brief));
    assert_eq!(knowledge.lines.len(), 1);
    assert!(knowledge.lines[0].ends_with(complete));
    assert!(!knowledge.lines[0].contains(&oversized));
    assert!(knowledge.omissions.iter().any(|omission| omission.kind
        == OmissionKind::KnowledgeSkipped
        && omission.items == Some(1)
        && omission
            .chars
            .is_some_and(|chars| chars >= oversized.chars().count() as u64)));
    let relay = Relay::start([Reply::ok(receipt(
        Protocol::ChatCompletions,
        Some("今晚配合看起来不错"),
        18,
    ))])
    .await;
    let plan = ReplyPlan {
        reply: vec![route(
            &relay.base,
            Protocol::ChatCompletions,
            "caption-provider",
            "synthetic-key",
        )],
        vision: None,
    };
    let (bus, mut receiver) = bus();
    let answer = crate::events::with_test_bus(
        bus,
        comment::live(
            &client(),
            "人格规则",
            &plan,
            None,
            &brief,
            &knowledge,
            tokio::time::Instant::now() + Duration::from_secs(10),
        ),
    )
    .await
    .unwrap();
    assert_eq!(answer, "今晚配合看起来不错");
    assert_eq!(relay.requests().len(), 1);
    let wire = relay.requests()[0]["messages"][0]["content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(wire.contains(&knowledge.lines[0]));
    assert!(!wire.contains(&body));
    let attempts = finished(&mut receiver);
    assert_eq!(attempts.len(), 1);
    assert_eq!(attempts[0].started.attribution.purpose, Purpose::Caption);
    assert_eq!(attempts[0].started.attribution.scene, Scene::Background);
    assert_eq!(attempts[0].started.context.omissions, knowledge.omissions);
    assert_eq!(attempts[0].usage.total_tokens, Some(18));
}

#[tokio::test]
async fn probe_and_media_stages_survive_nested_image_description() {
    for (purpose, scene, stage, expected_stage) in [
        (
            Purpose::Probe,
            Scene::Admin,
            Stage::ImageFacts,
            Stage::Probe,
        ),
        (
            Purpose::Reply,
            Scene::BiliRoom,
            Stage::LiveView,
            Stage::LiveView,
        ),
        (
            Purpose::Reply,
            Scene::QqGroup,
            Stage::VideoView,
            Stage::VideoView,
        ),
    ] {
        let relay = Relay::start([Reply::ok(receipt(
            Protocol::ChatCompletions,
            Some("image fact"),
            19,
        ))])
        .await;
        let mut route = route(
            &relay.base,
            Protocol::ChatCompletions,
            "vision-provider",
            "synthetic-key",
        );
        route.model.vision = true;
        route.model.max_tokens = 8192;
        let image = super::super::Image {
            media_type: "image/png",
            base64: "c3ludGhldGljLWltYWdl".into(),
            picture: super::super::Picture::Still,
        };
        let (bus, mut receiver) = bus();
        let expected = context(purpose, scene);
        crate::events::with_test_bus(
            bus,
            usage::scope(
                expected.clone(),
                Vec::new(),
                Vec::new(),
                usage::stage(
                    Purpose::Vision,
                    stage,
                    describe_with(&client(), &route, image, "only visible facts"),
                ),
            ),
        )
        .await
        .unwrap();
        let attempts = finished(&mut receiver);
        assert_eq!(attempts.len(), 1);
        let attempt = &attempts[0];
        assert_eq!(
            attempt.started.attribution.purpose,
            if purpose == Purpose::Probe {
                Purpose::Probe
            } else {
                Purpose::Vision
            }
        );
        assert_eq!(attempt.started.attribution.scene, scene);
        assert_eq!(attempt.started.attribution.stage, expected_stage);
        assert_eq!(
            attempt.started.attribution.operation_id,
            expected.operation_id
        );
        assert_eq!(attempt.started.context.request.images, 1);
        assert_eq!(attempt.started.context.requested_output_tokens, Some(1024));
        assert_eq!(relay.requests()[0]["max_tokens"], 1024);
    }
}

#[tokio::test]
async fn source_observations_count_physical_fallbacks_and_complete_units_only() {
    use crate::notify::llm::knowledge::{
        self,
        lineage::UseTracker,
        reference_usage::{self, Capture, Reference, Unit},
    };
    let fixture = crate::notify::test_support::TestStore::new("reference-request-boundary");
    let tracker = UseTracker::default();
    tracker.adopt_reference_units(&[
        Unit {
            text: "资料甲：活动在周六，雨天延期".into(),
            references: vec![Reference::document("doc_a", 2)],
        },
        Unit {
            text: "资料乙：完整条件不能被截断".into(),
            references: vec![Reference::document("doc_b", 1)],
        },
    ]);
    let capture = Capture::new(Arc::clone(&fixture.1), tracker);
    let before = knowledge::replication::receipt(&fixture.1).unwrap();
    assert!(reference_usage::snapshot(&fixture.1).unwrap().is_empty());
    let relay = Relay::start([
        Reply::status(StatusCode::BAD_GATEWAY, json!({})),
        Reply::ok(receipt(Protocol::ChatCompletions, Some("收到"), 12)),
    ])
    .await;
    let routes = [
        route(&relay.base, Protocol::ChatCompletions, "first", "key"),
        route(&relay.base, Protocol::ChatCompletions, "second", "key"),
    ];
    let messages = [
        Message::system("资料甲：活动在周六，雨天延期\n资料乙：完整条件…"),
        Message::user("活动安排是什么"),
    ];
    reference_usage::scope(
        capture.clone(),
        chat_guarded(&client(), &routes, &messages, None, &|| true),
    )
    .await
    .unwrap();
    assert_eq!(relay.requests().len(), 2);
    let key = ("document".into(), "doc_a".into(), 2);
    reference_usage::flush().await;
    let counts = reference_usage::snapshot(&fixture.1).unwrap();
    assert_eq!(counts.len(), 1, "the truncated unit was never included");
    assert_eq!(counts[&key].model_requests, 2);
    assert_eq!(
        counts[&key].delivered_replies, 0,
        "model success is not platform delivery"
    );
    capture.delivered("first-destination");
    capture.clone().delivered("first-destination");
    capture.delivered("second-destination");
    reference_usage::flush().await;
    let counts = reference_usage::snapshot(&fixture.1).unwrap();
    assert_eq!(counts[&key].delivered_replies, 2);
    assert_eq!(
        knowledge::replication::receipt(&fixture.1).unwrap(),
        before,
        "observations never invalidate content"
    );
}

#[tokio::test]
async fn cancelled_model_attempt_keeps_request_inclusion_without_delivery() {
    use crate::notify::llm::knowledge::{
        lineage::UseTracker,
        reference_usage::{self, Capture, Reference, Unit},
    };
    let fixture = crate::notify::test_support::TestStore::new("reference-cancelled-attempt");
    let tracker = UseTracker::default();
    tracker.adopt_reference_units(&[Unit {
        text: "完整资料".into(),
        references: vec![Reference::learned("li_fixture", 1)],
    }]);
    let capture = Capture::new(Arc::clone(&fixture.1), tracker);
    let relay = Relay::start([Reply::delayed(
        receipt(Protocol::ChatCompletions, Some("不会返回"), 10),
        Duration::from_secs(30),
    )])
    .await;
    let routes = [route(
        &relay.base,
        Protocol::ChatCompletions,
        "fixture",
        "key",
    )];
    let messages = [Message::system("完整资料"), Message::user("请回答")];
    let http = client();
    let attempt = reference_usage::scope(
        capture.clone(),
        chat_guarded(&http, &routes, &messages, None, &|| true),
    );
    tokio::pin!(attempt);
    tokio::select! {
        _=relay.arrived.notified()=>{},
        _=&mut attempt=>panic!("the fixture should still be awaiting the provider"),
    }
    capture.delivered("unconfirmed-destination");
    reference_usage::flush().await;
    let counts = reference_usage::snapshot(&fixture.1).unwrap();
    let row = &counts[&("learned".into(), "li_fixture".into(), 1)];
    assert_eq!(row.model_requests, 1);
    assert_eq!(row.delivered_replies, 0);
}
