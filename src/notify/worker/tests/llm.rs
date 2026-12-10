//! The group assistant's seams in the worker: which @ reaches the relay, how
//! often, and what the group sees when the relay does not answer.
//!
//! Every case here goes through the real `handle_gateway_event` path and the
//! real loopback QQ mock, so a reply that lands in `mock.messages()` has passed
//! through `reply_passive` and the passive-send contract.

use super::*;
use crate::notify::llm::comment::Miss;
use crate::notify::llm::complete::Fail;
use crate::notify::llm::memory;
use crate::notify::store::LlmProvider;
use crate::notify::test_support::MockQq;
use axum::{
    body::Bytes,
    extract::State,
    http::{StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::post,
    Router,
};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[path = "bot_failover.rs"]
mod bot_failover;
#[path = "image_generation.rs"]
mod image_generation;
#[path = "image_understand.rs"]
mod image_understand;
#[path = "knowledge_flow.rs"]
mod knowledge_flow;
#[path = "live_caption_history.rs"]
mod live_caption_history;
#[path = "persona_caption.rs"]
mod persona_caption;
#[path = "reply_failure.rs"]
mod reply_failure;
#[path = "rich_messages.rs"]
mod rich_messages;
#[path = "session_boundaries.rs"]
mod session_boundaries;
#[path = "talk_duplicates.rs"]
mod talk_duplicates;
#[path = "talk_participation.rs"]
mod talk_participation;
#[path = "video.rs"]
mod video;

const GROUP: &str = "G1A2B3C4D5E6F708192A3B4C5D6E7F80";

/// One scripted relay answer, consumed in order by the mock.
type Step = (u16, Value);

type RelayState = (
    Arc<Mutex<Vec<(String, Value)>>>,
    Arc<Mutex<VecDeque<Step>>>,
    Duration,
    Arc<Mutex<Vec<String>>>,
    Arc<AtomicUsize>,
    Arc<Mutex<Option<Arc<crate::notify::test_support::RequestGate>>>>,
);

/// A loopback stand-in for an OpenAI-compatible relay. Records every request
/// so a test can prove a case never reached it, and answers from a script.
struct Relay {
    base: String,
    seen: Arc<Mutex<Vec<(String, Value)>>>,
    moved: Arc<Mutex<Vec<String>>>,
    downloads: Arc<AtomicUsize>,
    gate: Arc<Mutex<Option<Arc<crate::notify::test_support::RequestGate>>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Relay {
    async fn start(steps: impl IntoIterator<Item = Step>) -> Self {
        Self::with_delay(steps, Duration::ZERO).await
    }

    async fn with_delay(steps: impl IntoIterator<Item = Step>, delay: Duration) -> Self {
        crate::install_crypto_provider();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let moved = Arc::new(Mutex::new(Vec::new()));
        let downloads = Arc::new(AtomicUsize::new(0));
        let gate = Arc::new(Mutex::new(None));
        let state: RelayState = (
            Arc::clone(&seen),
            Arc::new(Mutex::new(steps.into_iter().collect())),
            delay,
            Arc::clone(&moved),
            Arc::clone(&downloads),
            Arc::clone(&gate),
        );
        let app = Router::new()
            .route("/chat/completions", post(any))
            .route("/moved/chat/completions", post(record_moved))
            .route("/redirect", axum::routing::get(redirect))
            .route("/image.png", axum::routing::get(image))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base,
            seen,
            moved,
            downloads,
            gate,
            task,
        }
    }

    fn base(&self) -> &str {
        &self.base
    }

    fn calls(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    fn moved(&self) -> usize {
        self.moved.lock().unwrap().len()
    }

    fn requests(&self) -> Vec<(String, Value)> {
        self.seen.lock().unwrap().clone()
    }

    fn hold_next(&self) -> Arc<crate::notify::test_support::RequestGate> {
        let gate = Arc::new(crate::notify::test_support::RequestGate::default());
        *self.gate.lock().unwrap() = Some(Arc::clone(&gate));
        gate
    }
}

type JudgeState = (Arc<Mutex<Vec<Value>>>, Arc<Mutex<VecDeque<Step>>>);

/// The decision endpoint the worker asks before speaking unasked. The judge
/// speaks OpenAI chat-completions, so the answer's `content` is itself JSON.
struct JudgeMock {
    base: String,
    seen: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for JudgeMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl JudgeMock {
    async fn start(steps: impl IntoIterator<Item = Step>) -> Self {
        crate::install_crypto_provider();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let state: JudgeState = (
            Arc::clone(&seen),
            Arc::new(Mutex::new(steps.into_iter().collect())),
        );
        let app = Router::new()
            .route("/chat/completions", post(judge_any))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { base, seen, task }
    }

    fn base(&self) -> &str {
        &self.base
    }

    fn requests(&self) -> Vec<Value> {
        self.seen.lock().unwrap().clone()
    }
}

async fn judge_any(State((seen, queue)): State<JudgeState>, body: Bytes) -> Response {
    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    seen.lock().unwrap().push(value);
    let (status, body) = queue.lock().unwrap().pop_front().unwrap_or((
        200,
        answer("{\"should_reply\":0.95,\"intent\":\"asking_the_bot\"}"),
    ));
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}

async fn any(
    State((seen, queue, delay, _moved, _downloads, gate)): State<RelayState>,
    uri: Uri,
    body: Bytes,
) -> Response {
    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    seen.lock().unwrap().push((uri.path().to_string(), value));
    let gate = gate.lock().unwrap().take();
    if let Some(gate) = gate {
        gate.entered.notify_one();
        gate.release.notified().await;
    }
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    let (status, body) = queue
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or_else(|| (200, answer("好的")));
    // A 302 in the script carries its target in `location`, so the
    // no-redirect assertion needs one route, not two.
    if status == 302 {
        let target = body["location"].as_str().unwrap_or("/moved").to_string();
        return (StatusCode::FOUND, [(axum::http::header::LOCATION, target)]).into_response();
    }
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}

/// Answer a GET with a 302 to another path on the same host.
async fn redirect() -> Response {
    (
        StatusCode::FOUND,
        [(axum::http::header::LOCATION, "/moved/chat/completions")],
    )
        .into_response()
}

async fn record_moved(State((_, _, _, moved, _, _)): State<RelayState>, uri: Uri) -> Response {
    moved.lock().unwrap().push(uri.path().to_string());
    axum::Json(answer("转过去了")).into_response()
}

async fn image(State((_, _, _, _, downloads, _)): State<RelayState>, uri: Uri) -> Response {
    downloads.fetch_add(1, Ordering::Relaxed);
    if uri
        .query()
        .is_some_and(|query| query.contains("animation=1"))
    {
        return (
            [("content-type", "image/webp")],
            include_bytes!("../../llm/picture/fixtures/zero6.webp").as_slice(),
        )
            .into_response();
    }
    let color = if uri.query().is_some_and(|query| query.contains("color=2")) {
        2
    } else {
        9
    };
    let image = image::RgbImage::from_pixel(2, 2, image::Rgb([color, 8, 7]));
    let mut bytes = Vec::new();
    image::ImageEncoder::write_image(
        image::codecs::png::PngEncoder::new(&mut bytes),
        image.as_raw(),
        2,
        2,
        image::ExtendedColorType::Rgb8,
    )
    .unwrap();
    ([("content-type", "image/png")], bytes).into_response()
}

fn answer(text: &str) -> Value {
    json!({"choices": [{"message": {"content": text}}]})
}

fn image_facts(visual: &str) -> Value {
    answer(
        &json!({
            "visible_text": "", "visual": visual,
            "suggested_usage": "", "perspective": "unknown"
        })
        .to_string(),
    )
}

fn catalog() -> crate::notify::config::Provider {
    crate::notify::config::Provider {
        id: "p1".into(),
        name: "提供商".into(),
        protocol: crate::notify::config::Protocol::ChatCompletions,
        auth: crate::notify::config::Auth::Auto,
        thinking_format: crate::notify::config::ThinkingFormat::Auto,
        models: vec![crate::notify::config::LlmModel {
            id: "m-1".into(),
            name: "模型".into(),
            vision: false,
            context_window: 8192,
            max_tokens: 128,
            reasoning: String::new(),
            efforts: Vec::new(),
        }],
    }
}

/// Turn the assistant on and point it at `relay`; nothing else about the
/// worker changes.
fn configure_assistant(store: &Store, relay: &Relay, enabled: bool) {
    let (mut personas, persona_revision) = store::load_personas(store).unwrap();
    let selected = personas.default_id.clone();
    personas
        .cards
        .iter_mut()
        .find(|card| Some(&card.id) == selected.as_ref())
        .unwrap()
        .aliases = vec!["大肥鱼".into(), "肥鱼".into(), "小助手".into()];
    store::save_personas(store, &personas, persona_revision, "fixture", 1).unwrap();
    let (mut cfg, revision) = store::load_config(store).unwrap();
    cfg.llm.enabled = enabled;
    cfg.llm.members = false;
    cfg.llm.reply_routes = vec![crate::notify::config::ModelRoute {
        provider_id: "p1".into(),
        model_id: "m-1".into(),
    }];
    cfg.llm.providers = vec![catalog()];
    store::save_config(store, &cfg, revision).unwrap();
    store::save_providers(
        store,
        &cfg,
        None,
        vec![LlmProvider::new("p1", relay.base(), "test-key")],
        None,
    )
    .unwrap();
}

fn authored_fact(store: &Store, local_id: u32, subject: &str, statement: &str, id: &str) {
    use crate::notify::{
        assistant_operations as operations,
        llm::{knowledge, learned, memory_binding},
        scope::Audience,
    };
    let binding =
        memory_binding::snapshot(store, memory::Scope::Group(local_id), (0, 0, 0, 0)).unwrap();
    learned::create(
        store,
        &learned::Create {
            operation: operations::OperationKey {
                epoch: operations::epoch_in(&knowledge::open(store).unwrap()).unwrap(),
                id: id.into(),
            },
            content: learned::Content::Fact {
                subject: subject.into(),
                statement: statement.into(),
                qualifiers: vec![],
                retrieval_phrases: vec![],
                source_record: None,
            },
            audience: Audience::Community {
                domain: binding.domain,
            },
        },
        &|| true,
    )
    .unwrap();
}

fn curated_member_note(store: &Store, local_id: u32, identity: &str, text: &str, id: &str) {
    use crate::notify::{llm::memory_binding, scope::Audience};
    let scope = memory::Scope::Group(local_id);
    let binding = memory_binding::snapshot(store, scope, (0, 0, 0, 0)).unwrap();
    let origin = memory_binding::origin_for_scope(store, scope).unwrap();
    let key = memory::community::identity_key(
        store,
        &binding.domain,
        &origin,
        identity,
        "solo",
        Arc::new(|| true),
    )
    .unwrap();
    let note = memory::curated::Note {
        id: id.into(),
        revision: 1,
        audience: Audience::Member {
            domain: binding.domain,
            origin,
            key,
        },
        text: text.into(),
        principal: "test_operator".into(),
        operation_id: id.into(),
        at: now_secs(),
        enabled: true,
        valid_from: None,
        expires_at: None,
    };
    crate::notify::bot_profile::mutate(store, move |tx| {
        let mut value = tx.read(memory::MEMORY_RECORD)?.unwrap().value;
        value["notes"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::to_value(note).unwrap());
        tx.write(memory::MEMORY_RECORD, value)
    })
    .unwrap();
}

fn exhaust_learning_budget(store: &Arc<Store>) {
    use crate::notify::{
        assistant_operations::hash_json,
        llm::{knowledge, learner, memory_binding},
    };
    let origin = memory_binding::origin_for_scope(store, memory::Scope::Group(1)).unwrap();
    let limits = store::load_config(store).unwrap().0.llm.learning;
    let attempts = (0..limits.batches_per_scope_hour)
        .map(|_| learner::storage::Attempt {
            kind: learner::storage::AttemptKind::Batch,
            source: hash_json(&origin),
            at: now_secs(),
        })
        .collect();
    knowledge::replication::edit_accounting_with(store, |tx| {
        learner::storage::seed_budget_in(tx, attempts, now_secs())
    })
    .unwrap();
}

fn reference_message(body: &Value) -> &str {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find_map(|message| {
            (message["role"] == "system")
                .then(|| message["content"].as_str())
                .flatten()
        })
        .expect("the reference is the final system message")
}

fn configure_image_roles(store: &Store, writer: &Relay, eyes: &Relay, direct_pixels: bool) {
    configure_assistant(store, writer, true);
    let (mut cfg, revision) = store::load_config(store).unwrap();
    let mut reply = catalog();
    reply.models[0].vision = direct_pixels;
    let mut vision = catalog();
    vision.id = "p2".into();
    vision.models[0].vision = true;
    // Duplicate model ids and the opposite card order exercise exact pairing.
    cfg.llm.providers = vec![vision, reply];
    cfg.llm.vision_provider = "p2".into();
    cfg.llm.vision_model = "m-1".into();
    store::save_providers(
        store,
        &cfg,
        revision,
        vec![
            LlmProvider::new("p2", eyes.base(), "eyes-test-key"),
            LlmProvider::new("p1", writer.base(), "writer-test-key"),
        ],
        None,
    )
    .unwrap();
}

fn image_attachment(relay: &Relay) -> gateway::Attachment {
    gateway::Attachment {
        content_type: "image/png".into(),
        url: format!("{}/image.png?rkey=synthetic", relay.base()),
        asr: None,
    }
}

fn assert_neutral_image_request(body: &Value) {
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1, "Image View has no persona or history");
    assert_eq!(messages[0]["role"], "user");
    assert!(body["tools"].is_null());
    assert!(messages[0]["content"][1]["image_url"]["url"]
        .as_str()
        .unwrap()
        .starts_with("data:image/png;base64,"));
    assert!(!body.to_string().contains("rkey"));
}

/// Discover the group and tick both switches the assistant needs.
fn tick_the_assistant(store: &Store) {
    crate::notify::groups::discovered(store, GROUP, 10, "solo").unwrap();
    let revision = crate::notify::groups::load(store).unwrap().revision;
    crate::notify::groups::save_changes(
        store,
        revision,
        crate::notify::groups::RosterEdit {
            enabled: &[(1, true)],
            assistant: &[(1, true)],
            rename: None,
        },
        "solo",
        20,
    )
    .unwrap();
}

async fn wait_messages(mock: &MockQq, want: usize) -> Vec<(String, Value)> {
    for _ in 0..400 {
        let messages = mock.messages();
        if messages.len() >= want {
            return messages;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    mock.messages()
}

fn worker_wait_diagnostics(
    worker: &Worker,
    relay: &Relay,
    mock: &MockQq,
    started: (std::time::Instant, usize),
) -> Value {
    let (token_calls, messages) = {
        let state = mock.state.lock().unwrap();
        (state.token_calls, state.messages.len())
    };
    let digest = worker.digest(now_secs());
    let decisions = worker
        .participation
        .lock()
        .unwrap()
        .snapshot(now_secs())
        .decisions
        .iter()
        .rev()
        .take(4)
        .map(|row| {
            json!({
                "outcome": format!("{:?}", row.outcome), "reason": row.reason_id(),
            })
        })
        .collect::<Vec<_>>();
    json!({
        "elapsed_ms": started.0.elapsed().as_millis(), "model_requests": relay.calls(),
        "qq_token_calls_since_start": token_calls.saturating_sub(started.1), "qq_messages": messages,
        "group_busy": memory::Memory::scope_busy(&worker.llm_memory, memory::Scope::Group(1)),
        "direct_busy": memory::Memory::scope_busy(&worker.llm_memory, memory::Scope::Direct),
        "assistant_permit_current": worker.owner_permit.as_ref().map(|permit| permit.assistant().is_current()),
        "gateway_owner": worker.gateway_owner, "control_baseline": worker.control_baseline,
        "cached_owner_reason": worker.bot_resolution.reason, "cached_profile_reason": worker.bot_profile.reason,
        "fresh_digest": { "enabled": digest.enabled, "quorum": digest.quorum,
            "owner_agreed": digest.owner_agreed, "source_fence_pending": digest.source_fence_pending.is_some(),
            "fresh_nodes": digest.nodes.iter().filter(|node| node.fresh).count(), "nodes": digest.nodes.len() },
        "decision_states": decisions,
    })
}

/// Wait for a spawned reply to finish writing the short-term ring. `wait_messages`
/// only proves QQ received the message; the ring is written one step later, so
/// reading it straight after the send is a race the scheduler can lose.
async fn wait_turns(
    worker: &Worker,
    scope: memory::Scope,
    now: u64,
    want: usize,
) -> Vec<(String, String)> {
    for _ in 0..400 {
        let turns = worker.llm_memory.lock().unwrap().turns(scope, now);
        if turns.len() >= want {
            return turns;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    worker.llm_memory.lock().unwrap().turns(scope, now)
}

/// Wait until one of our own replies is on the record. The quote door looks
/// that id up, and it is stored one step after the send returns.
async fn wait_said(worker: &Worker, scope: memory::Scope, msg_id: &str) {
    for _ in 0..400 {
        if worker.llm_memory.lock().unwrap().was_said(scope, msg_id) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Wait until the book recorded our last reply in this group. The next line's
/// "was it right after us" test reads that record, which is written one step
/// after the send.
async fn wait_ours(worker: &Worker, group: &str, now: u64) {
    for _ in 0..400 {
        let spoken = worker
            .participation
            .lock()
            .unwrap()
            .judge_snapshot(group, now)
            .ours
            .is_some();
        if spoken {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// A judged line as the worker sees it when the verdict comes back.
fn judged<'a>(
    msg_id: &'a str,
    content: &'a str,
    brief: Option<&'a crate::notify::llm::brief::Brief>,
) -> events::Asked<'a> {
    events::Asked {
        rich: None,
        openid: GROUP,
        msg_id,
        content,
        attachment: None,
        image: None,
        author: None,
        brief,
        force_followup: false,
        purpose: crate::notify::llm::decide::Purpose::Interjection,
        sampling: Some(crate::notify::llm::decide::Sampling {
            roll: 0.0,
            probability: 1.0,
            informative: true,
        }),
        judged_trigger: Some(crate::notify::llm::Trigger::Judged),
        usage_context: None,
    }
}

/// Give a spawned job time to finish before asserting it stayed silent.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(150)).await;
}

/// Point the worker's judge at a loopback endpoint and give it a key, so the
/// auto path can ask before speaking instead of silently waiting for one.
fn configure_judge(store: &Store, judge: &JudgeMock) {
    let (mut cfg, revision) = store::load_config(store).unwrap();
    cfg.llm.decide.enabled = true;
    cfg.llm.decide.endpoint = judge.base().into();
    cfg.llm.decide.model = "judge-1".into();
    cfg.llm.decide.confidence_permille = 700;
    cfg.llm.decide.style = crate::notify::config::DecideStyle::Chat;
    store::save_llm_decide(store, &cfg, revision, Some("judge-key"), None).unwrap();
}

async fn wait_judge(judge: &JudgeMock, want: usize) -> Vec<Value> {
    for _ in 0..400 {
        let seen = judge.requests();
        if seen.len() >= want {
            return seen;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    judge.requests()
}

/// A C2C message from the bound admin — the private-chat door into the worker.
fn private(content: &str, msg_id: &str, now: u64) -> GatewayEvent {
    GatewayEvent::C2c {
        rich: None,
        openid: OPENID.into(),
        msg_id: msg_id.into(),
        content: content.into(),
        attachment: None,
        at: now,
    }
}

fn at(content: &str, msg_id: &str, now: u64) -> GatewayEvent {
    GatewayEvent::GroupAt {
        observed_name: None,
        rich: None,
        openid: GROUP.into(),
        msg_id: msg_id.into(),
        author: None,
        content: content.into(),
        attachment: None,
        quote: None,
        at: now,
    }
}

async fn worker_with(store: &Arc<Store>) -> (Worker, u64) {
    let mut worker = ready_worker(store, "solo").await;
    worker.sample_roll = Some(0.0);
    let now = now_secs();
    worker.apply_digest(&single_node(), false, now);
    worker.ensure_control_baseline(now).await;
    (worker, now)
}

#[tokio::test]
async fn real_outer_names_reach_durable_members_without_facts_or_model_calls() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut cfg, revision) = store::load_config(&store).unwrap();
    cfg.llm.members = true;
    cfg.llm.auto = false;
    store::save_config(&store, &cfg, revision).unwrap();
    let (mut worker, now) = worker_with(&store).await;
    for (index, identity, name) in [
        (0, "outer-speaker-a", "小明"),
        (1, "outer-speaker-a", "改名后"),
        (2, "outer-speaker-b", "改名后"),
    ] {
        let event = gateway::parse_dispatch("GROUP_MESSAGE_CREATE", &json!({
            "group_openid":GROUP,"id":format!("observed-{index}"),"content":"路过看看",
            "author":{"member_openid":identity,"card":name},
            "message_type":101,"msg_elements":[{"author":{"member_openid":"forwarded-speaker","card":"转发内作者"},"content":"不是外层发言人"}]
        }), now + index).unwrap();
        worker.handle_gateway_event(event).await;
    }
    let rows = memory::load_members(&store).unwrap();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].key, rows[1].key);
    assert!(rows.iter().all(|member| member.display_name() == "改名后"));
    assert_eq!(
        rows.iter()
            .flat_map(|member| &member.names.aliases)
            .map(|name| name.value.as_str())
            .collect::<Vec<_>>(),
        ["小明"]
    );
    let log = worker
        .participation
        .lock()
        .unwrap()
        .judge_snapshot(GROUP, now + 3)
        .log;
    assert!(log
        .iter()
        .any(|line| line.speaker_label().contains("改名后")));
    assert!(log
        .iter()
        .all(|line| !line.speaker_label().contains("outer-speaker")));
    assert_eq!(relay.calls(), 0);
    assert!(mock.messages().is_empty());
}

#[tokio::test]
async fn a_quiet_room_question_reaches_jev_and_the_real_reply_path() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("可以聊这个"))]).await;
    let judge = JudgeMock::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker.sample_roll = Some(0.59);
    worker
        .handle_gateway_event(chat("这个可以吗", "quiet-question", now))
        .await;
    let seen = wait_judge(&judge, 1).await;
    assert_eq!(seen.len(), 1);
    let state: Value =
        serde_json::from_str(seen[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(state["hints"]["question"], true);
    assert!(state["hints"]["sampled_p"].as_f64().unwrap() >= 0.6);
    assert!(state["room"].get("budget_left").is_none());
    let event = tokio::time::timeout(Duration::from_secs(2), worker.gateway_rx.recv())
        .await
        .unwrap()
        .unwrap();
    worker.handle_gateway_event(event).await;
    let messages = wait_messages(&mock, 1).await;
    assert_eq!(messages[0].1["content"], "可以聊这个");
    let book = worker.participation.lock().unwrap().snapshot(now);
    assert_eq!(book.decisions[0].sampled_permille, Some(750));
    assert_eq!(book.decisions[0].probability, Some(950));
}

#[tokio::test]
async fn a_jev_approved_question_assembles_transcript_facts_glossary_and_documents_once() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("可以把这些资料连起来聊"))]).await;
    let judge = JudgeMock::start([]).await;
    let (_temp, store) = store();
    crate::notify::llm::characters::fixtures::install(&store);
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    switch_auto(&store);
    let (mut personas, revision) = store::load_personas(&store).unwrap();
    let selected = personas.default_id.clone().unwrap();
    personas
        .cards
        .iter_mut()
        .find(|card| card.id == selected)
        .unwrap()
        .depiction = Some(crate::notify::persona::PersonaDepiction {
        character_id: "deepseek.whale".into(),
        enabled: true,
    });
    store::save_personas(
        &store,
        &personas,
        revision,
        "fixture",
        crate::storage::now(),
    )
    .unwrap();
    tick_the_assistant(&store);
    use crate::notify::llm::knowledge::{self, DocDraft, DocKind, Scope};
    knowledge::create_document(
        &store,
        DocDraft {
            title: "正式资料".into(),
            filename: "资料.md".into(),
            body: "MEMENTO 的正式知识证据在这里".into(),
            scope: Scope::all(),
            kind: DocKind::Document,
        },
    )
    .unwrap();
    knowledge::create_document(
        &store,
        DocDraft {
            title: "群里的梗".into(),
            filename: "梗词.md".into(),
            body: "MEMENTO = 群内梗词证据，用来表示记住这件事\n另一个词 = 别的含义\n".into(),
            scope: Scope::all(),
            kind: DocKind::Glossary,
        },
    )
    .unwrap();
    let (mut worker, now) = worker_with(&store).await;
    worker.cfg.llm.knowledge = true;
    worker.cfg.llm.tools.meme_glossary_enabled = true;
    worker.sample_roll = Some(0.59);
    authored_fact(&store, 1, "MEMENTO", "群内知识证据", "assemble_fact");
    {
        let mut book = worker.participation.lock().unwrap();
        book.entry(
            GROUP,
            now - 90,
            crate::notify::llm::room::LogLine::bot(now - 90, "先前机器人回复证据", "prior-bot"),
            participation::Signal::Skip,
        );
        book.entry(
            GROUP,
            now - 1,
            member_line(now - 1, "刚才在讨论 MEMENTO", false, false, "prior-member"),
            participation::Signal::Skip,
        );
    }
    worker
        .handle_gateway_event(chat(
            "MEMENTO 的资料可以怎么用？",
            "assembled-question",
            now,
        ))
        .await;
    assert_eq!(wait_judge(&judge, 1).await.len(), 1);
    let event = tokio::time::timeout(Duration::from_secs(2), worker.gateway_rx.recv())
        .await
        .unwrap()
        .unwrap();
    worker.handle_gateway_event(event).await;
    wait_messages(&mock, 1).await;
    let requests = relay.seen.lock().unwrap();
    let messages = requests[0].1["messages"].as_array().unwrap();
    assert_eq!(
        messages.len(),
        4,
        "stable head, selected identity, reference block and current user line"
    );
    assert!(messages[1]["content"]
        .as_str()
        .unwrap()
        .contains("当前选定角色形象"));
    let reference = reference_message(&requests[0].1);
    assert_eq!(reference.matches("先前机器人回复证据").count(), 1);
    for evidence in [
        "【群聊记录】",
        "群内知识证据",
        "群内梗词证据",
        "正式知识证据",
    ] {
        assert!(reference.contains(evidence), "{evidence}: {reference}");
    }
}

#[test]
fn source_modes_and_independent_caption_grants_roundtrip_through_the_store() {
    let (_temp, store) = store();
    let (mut cfg, revision) = store::load_config(&store).unwrap();
    cfg.llm = serde_json::from_value(json!({
        "knowledge":true,
        "knowledge_sources": {
            "pack:shared":{"reply":"priority_excerpt","caption":false},
            "direct":{"reply":"on_demand","caption":true},
            "pack:captions":{"reply":"off","caption":true},
            "direct-cap":{"reply":"off","caption":true}
        },
        "memory":{"room_lines":20,"room_chars":3000}
    }))
    .unwrap();
    let before = crate::notify::llm::knowledge::SourcePlan::of(&cfg.llm);
    store::save_config(&store, &cfg, revision).unwrap();
    let (loaded, _) = store::load_config(&store).unwrap();
    let after = crate::notify::llm::knowledge::SourcePlan::of(&loaded.llm);
    for (doc, pack) in [
        ("pack-doc", "shared"),
        ("direct", ""),
        ("pack-caption", "captions"),
        ("direct-cap", ""),
        ("unselected", ""),
    ] {
        assert_eq!(
            before.usage(doc, pack, crate::notify::llm::knowledge::DocKind::Document),
            after.usage(doc, pack, crate::notify::llm::knowledge::DocKind::Document)
        );
    }
    assert_eq!(loaded.llm.memory.room_lines, 20);
    assert_eq!(loaded.llm.memory.room_chars, 3000);
    assert_eq!(loaded.llm.knowledge_sources, cfg.llm.knowledge_sources);
}

#[tokio::test]
async fn two_hundred_busy_lines_in_ten_minutes_stay_within_jev_share_and_an_at_answers() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("@ 仍然会回答"))]).await;
    let judge = JudgeMock::start((0..10).map(|_| {
        (
            200,
            answer("{\"should_reply\":0.1,\"intent\":\"smalltalk\"}"),
        )
    }))
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    switch_auto(&store);
    tick_the_assistant(&store);
    exhaust_learning_budget(&store);
    let (mut worker, now) = worker_with(&store).await;
    {
        let mut book = worker.participation.lock().unwrap();
        for step in 0..200 {
            let at = now - 600 + step * 3;
            book.entry(
                GROUP,
                at,
                member_line(
                    at,
                    "普通闲聊里的普通一句",
                    false,
                    false,
                    &format!("warm-{step}"),
                ),
                participation::Signal::Skip,
            );
        }
    }
    let mut calls = 0;
    for step in 0..200 {
        worker.sample_roll = Some(if step % 20 == 0 { 0.01 } else { 0.9 });
        let at = now + step * 3;
        let id = format!("dense-{step}");
        worker
            .handle_gateway_event(chat("普通闲聊里的普通一句", &id, at))
            .await;
        if step % 20 == 0 {
            calls += 1;
            assert_eq!(wait_judge(&judge, calls).await.len(), calls);
            for _ in 0..400 {
                if worker
                    .participation
                    .lock()
                    .unwrap()
                    .snapshot(at)
                    .decisions
                    .iter()
                    .any(|row| row.msg_id == id && row.reason_id() == Some("judge_no"))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }
    assert_eq!(
        judge.requests().len(),
        10,
        "target 60/hour permits ten calls in this ten-minute sample"
    );
    assert_eq!(relay.calls(), 0);
    assert!(mock.messages().is_empty());
    worker
        .handle_gateway_event(at("<@!BOTID> 还在吗", "dense-at", now + 600))
        .await;
    assert_eq!(
        wait_messages(&mock, 1).await[0].1["content"],
        "@ 仍然会回答"
    );
    assert_eq!(judge.requests().len(), 10, "addressed traffic bypasses Jev");
}

#[tokio::test]
async fn exhausted_judge_limit_does_not_block_an_explicit_at() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("@ 还是会回"))]).await;
    let judge = JudgeMock::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    for i in 0..worker.cfg.llm.decide.hourly() {
        worker
            .judge_calls
            .entry(GROUP.into())
            .or_default()
            .commit(now - 10 - u64::from(i) * 5);
    }
    worker
        .handle_gateway_event(chat("大肥鱼这个怎么说", "cap-question", now))
        .await;
    settle().await;
    assert!(judge.requests().is_empty());
    assert_eq!(relay.calls(), 0);
    assert_eq!(
        worker.participation.lock().unwrap().snapshot(now).decisions[0].reason_id(),
        Some("judge_hourly")
    );
    worker
        .handle_gateway_event(at("<@!BOTID> 还在吗", "cap-at", now + 10))
        .await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
}

#[tokio::test]
async fn a_busy_room_samples_near_the_judge_target_with_fixed_rolls() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let judge = JudgeMock::start((0..60).map(|_| {
        (
            200,
            answer("{\"should_reply\":0.1,\"intent\":\"smalltalk\"}"),
        )
    }))
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    switch_auto(&store);
    tick_the_assistant(&store);
    exhaust_learning_budget(&store);
    let (mut worker, now) = worker_with(&store).await;
    {
        let mut book = worker.participation.lock().unwrap();
        for step in 0..100 {
            let at = now - 600 + step * 6;
            book.entry(
                GROUP,
                at,
                member_line(
                    at,
                    "普通闲聊里的普通一句",
                    false,
                    false,
                    &format!("seed-{step}"),
                ),
                participation::Signal::Skip,
            );
        }
    }
    let mut calls = 0;
    for step in 0..600 {
        worker.sample_roll = Some((step % 100) as f32 / 100.0 + 0.005);
        let at = now + step * 6;
        worker
            .handle_gateway_event(chat("普通闲聊里的普通一句", &format!("busy-{step}"), at))
            .await;
        if step % 100 < 10 {
            calls += 1;
            assert_eq!(wait_judge(&judge, calls).await.len(), calls);
            // Finish the verdict before the next sampled line; declines enqueue no event.
            for _ in 0..400 {
                if worker
                    .participation
                    .lock()
                    .unwrap()
                    .snapshot(at)
                    .decisions
                    .iter()
                    .any(|row| {
                        row.msg_id == format!("busy-{step}") && row.reason_id() == Some("judge_no")
                    })
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }
    assert_eq!(judge.requests().len(), 60, "600 lines/h, target 60, p=0.1");
    assert_eq!(relay.calls(), 0);
    assert!(mock.messages().is_empty());
    let decisions = worker
        .participation
        .lock()
        .unwrap()
        .snapshot(now + 3600)
        .decisions;
    assert!(decisions
        .iter()
        .any(|row| row.reason_id() == Some("sampled_out") && row.sampled_permille == Some(100)));
}

#[tokio::test]
async fn jev_reads_names_and_topics_even_when_the_fallback_switches_are_off() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let judge = JudgeMock::start((0..2).map(|_| {
        (
            200,
            answer("{\"should_reply\":0.1,\"intent\":\"smalltalk\"}"),
        )
    }))
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker.cfg.llm.wake.name = false;
    worker.cfg.llm.wake.topic = false;
    worker.cfg.llm.wake.permille = 0;
    worker.sample_roll = Some(0.99);
    worker
        .handle_gateway_event(chat("大肥鱼过来看看", "hint-name", now))
        .await;
    assert_eq!(wait_judge(&judge, 1).await.len(), 1);
    settle().await;
    worker.sample_roll = Some(0.59);
    worker
        .handle_gateway_event(chat("今晚的直播好精彩", "hint-topic", now + 10))
        .await;
    let seen = wait_judge(&judge, 2).await;
    assert_eq!(seen.len(), 2);
    let first: Value =
        serde_json::from_str(seen[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    let second: Value =
        serde_json::from_str(seen[1]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(first["hints"]["named"], true);
    assert_eq!(first["hints"]["sampled_p"], 0.5);
    assert_eq!(second["hints"]["topic"], true);
    assert_eq!(relay.calls(), 0);
}

#[tokio::test]
async fn a_ticked_group_gets_one_passive_reply_from_the_relay() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在的"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("<@!BOTID> 在吗", "g-hi-1", now))
        .await;
    let messages = wait_messages(&mock, 1).await;
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].0, GROUP);
    assert_eq!(messages[0].1["content"], "在的");
    assert_eq!(
        messages[0].1["msg_id"], "g-hi-1",
        "passive reply rides the @"
    );
    assert_eq!(relay.calls(), 1);
    assert!(
        worker
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Group(1), now)
            .is_empty(),
        "group replies live only in the transcript"
    );
    wait_ours(&worker, GROUP, now).await;
    assert_eq!(
        worker
            .participation
            .lock()
            .unwrap()
            .judge_snapshot(GROUP, now)
            .ours
            .as_deref(),
        Some("在的")
    );
}

#[tokio::test]
async fn a_group_reply_carries_the_lines_it_did_not_answer() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在的"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    // An ordinary line the bot leaves alone: it must still be in the room
    // excerpt when the next question arrives.
    worker
        .handle_gateway_event(chat("今天外面天气真不错", "g-room-1", now))
        .await;
    settle().await;
    assert_eq!(relay.calls(), 0, "the room line alone is not a call");

    worker
        .handle_gateway_event(at("<@!BOTID> 在吗", "g-room-2", now + 1))
        .await;
    wait_messages(&mock, 1).await;
    let body = relay.seen.lock().unwrap()[0].1.to_string();
    assert!(body.contains("【群聊记录】"), "{body}");
    assert!(body.contains("今天外面天气真不错"), "{body}");
    assert!(!body.contains("openid"), "{body}");
}

/// The second question in a group sees the first exchange as transcript lines
/// (our answer labelled 你), not as a replayed chat turn: one user turn only.
#[tokio::test]
async fn a_group_reply_reads_its_own_earlier_answer_from_the_transcript() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在的")), (200, answer("八点"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("<@!BOTID> 在吗", "g-two-1", now))
        .await;
    wait_messages(&mock, 1).await;
    wait_ours(&worker, GROUP, now).await;
    settle().await;
    worker
        .handle_gateway_event(at("<@!BOTID> 今晚几点", "g-two-2", now + 10))
        .await;
    wait_messages(&mock, 2).await;
    let requests = relay.requests();
    let (_, body) = requests.last().expect("second call");
    let messages = body["messages"].as_array().expect("messages");
    let roles: Vec<&str> = messages
        .iter()
        .filter_map(|message| message["role"].as_str())
        .collect();
    assert_eq!(roles, ["system", "system", "system", "user"], "{body}");
    let tail = reference_message(body);
    assert!(tail.contains("【群聊记录】"), "{tail}");
    assert!(tail.contains("- 你: 在的"), "{tail}");
    assert!(tail.contains("在吗（对你说的）"), "{tail}");
    assert!(
        !tail.contains("今晚几点"),
        "the current line is the user turn: {tail}"
    );
}

/// Private chat has no room, so its ring is still the conversation.
#[tokio::test]
async fn private_chat_still_replays_its_turns() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("八点"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    // The private door rate-limits on the wall clock, so the earlier round is
    // seeded instead of sent.
    worker
        .llm_memory
        .lock()
        .unwrap()
        .remember(memory::Scope::Direct, "在吗", "在的", now);

    worker
        .handle_gateway_event(private("今晚几点", "c-two-2", now))
        .await;
    wait_messages(&mock, 1).await;
    let requests = relay.requests();
    let (_, body) = requests.last().expect("relay was called");
    let messages = body["messages"].as_array().expect("messages");
    assert!(
        messages
            .iter()
            .any(|message| message["role"] == "assistant" && message["content"] == "在的"),
        "{body}"
    );
}

#[tokio::test]
async fn fact_retrieval_uses_the_recent_room_topic() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("记得，落日飞车嘛"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker.cfg.llm.knowledge = true;

    // The accepted scoped fact is recalled using the recent topic even though
    // the current question itself has no matching keyword.
    authored_fact(
        &store,
        1,
        "落日飞车",
        "群里聊过这支乐队",
        "recent_topic_fact",
    );

    worker
        .handle_gateway_event(chat("昨晚那场落日飞车的直播真不错", "g-recall-1", now))
        .await;
    settle().await;
    assert_eq!(relay.calls(), 0, "别人聊天不叫它");

    worker
        .handle_gateway_event(at("<@!BOTID> 还记得吗", "g-recall-2", now + 1))
        .await;
    wait_messages(&mock, 1).await;
    let body = relay.seen.lock().unwrap()[0].1.to_string();
    assert!(body.contains("【频道知识】"), "{body}");
    assert!(
        body.contains("落日飞车"),
        "群里刚说过的话把记忆带了进来：{body}"
    );
}

#[tokio::test]
async fn a_live_notice_feeds_fact_retrieval_and_the_transcript() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("记得，Kamito 那场"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker.cfg.llm.knowledge = true;

    authored_fact(&store, 1, "Kamito", "群里聊过这个台", "notice_topic_fact");
    worker.participation.lock().unwrap().note_notice(
        GROUP,
        now,
        "🟢 Kamito 开播了：今晚玩什么",
        "live-1",
    );

    worker
        .handle_gateway_event(at("<@!BOTID> 还记得那个台吗", "notice-recall", now + 1))
        .await;
    wait_messages(&mock, 1).await;
    let body = relay.seen.lock().unwrap()[0].1.to_string();
    assert!(body.contains("【频道知识】"), "{body}");
    assert!(
        body.contains("Kamito"),
        "the notice gives the memory query a topic: {body}"
    );
    assert!(
        body.contains("你（开播通知）: 🟢 Kamito 开播了"),
        "the notice is what the group was just told: {body}"
    );
}

#[tokio::test]
async fn unrelated_facts_stay_out_of_the_prompt() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("嗯"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker.cfg.llm.knowledge = true;

    authored_fact(&store, 1, "落日飞车", "群里聊过这支乐队", "unrelated_fact");

    worker
        .handle_gateway_event(chat("今天好热", "g-recall-cold-1", now))
        .await;
    settle().await;
    worker
        .handle_gateway_event(at("<@!BOTID> 还记得吗", "g-recall-cold-2", now + 1))
        .await;
    wait_messages(&mock, 1).await;
    let body = relay.seen.lock().unwrap()[0].1.to_string();
    assert!(
        !body.contains("群里聊过这支乐队"),
        "没有关键词就不硬塞记忆：{body}"
    );
}

#[tokio::test]
async fn a_query_still_wins_and_never_reaches_the_relay() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("不该出现"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("<@!BOTID>/查询", "g-query-1", now))
        .await;
    settle().await;
    assert_eq!(
        worker.group_queries.len(),
        1,
        "the query took its own budget"
    );
    assert!(
        worker.llm_tasks.lock().unwrap().is_empty(),
        "and none of the assistant's"
    );
    assert_eq!(
        relay.calls(),
        0,
        "a query is drawn from the list, not the model"
    );
}

#[tokio::test]
async fn an_at_that_arrives_as_markup_in_a_full_message_still_answers() {
    // A group with the widened message range stops sending the `@` event: the
    // mention survives only as `<@!id>` inside the body. Before this was read,
    // 查询 and pictures posted that way were silently dropped.
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("不该出现"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(full("<@!1234567890>/查询", "g-full-1", now, false))
        .await;
    settle().await;
    assert_eq!(worker.group_queries.len(), 1, "查询 走了自己的预算");
    assert_eq!(relay.calls(), 0, "查询 从来不走模型");
}

#[tokio::test]
async fn a_server_marked_mention_is_enough_without_the_name() {
    // `mentions[].is_you` is the server saying "this one addresses the bot".
    // The alias never appears in the text, so name matching alone misses it.
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在的"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(full("在吗", "g-full-2", now, true))
        .await;
    let messages = wait_messages(&mock, 1).await;
    assert_eq!(relay.calls(), 1);
    assert_eq!(messages[0].1["content"], "在的");
    assert_eq!(messages[0].1["msg_id"], "g-full-2");
}

#[tokio::test]
async fn an_unticked_group_is_silent_and_costs_nothing() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("不该出现"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    // Discovered (present, reachable) but never ticked.
    crate::notify::groups::discovered(&store, GROUP, 10, "solo").unwrap();
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("hello", "g-hi-1", now))
        .await;
    settle().await;
    assert_eq!(relay.calls(), 0);
    assert!(mock.messages().is_empty());
    assert!(
        worker.llm_tasks.lock().unwrap().is_empty(),
        "an unticked group must not grow a budget entry"
    );
}

#[tokio::test]
async fn a_disabled_assistant_is_silent_even_for_a_ticked_group() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("不该出现"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, false);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("hello", "g-hi-1", now))
        .await;
    settle().await;
    assert_eq!(relay.calls(), 0);
    assert!(mock.messages().is_empty());
    assert!(worker.llm_tasks.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_dead_relay_answers_the_short_line_and_remembers_nothing() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(500, json!({"error": {"message": "boom"}}))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker.handle_gateway_event(at("在吗", "g-hi-1", now)).await;
    let messages = wait_messages(&mock, 1).await;
    assert_eq!(messages.len(), 1, "{messages:?}");
    let content = messages[0].1["content"].as_str().unwrap_or_default();
    assert_eq!(content, crate::notify::llm::FAILED_LINE);
    assert!(!content.contains(&relay.base()[7..]), "{content}");
    assert!(
        worker
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Group(1), now)
            .is_empty(),
        "a failure is not a turn"
    );
}

#[tokio::test]
async fn two_ats_in_the_same_group_share_one_budget() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("一")), (200, answer("二"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker.handle_gateway_event(at("一", "g-1", now)).await;
    wait_messages(&mock, 1).await;
    worker.handle_gateway_event(at("二", "g-2", now + 1)).await;
    settle().await;
    assert_eq!(relay.calls(), 1, "3 s apart, same table as queries");
    assert_eq!(mock.messages().len(), 1);
}

#[tokio::test]
async fn a_second_at_while_one_is_still_running_is_dropped_not_queued() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    // Long enough that the second @ arrives while the first job holds the slot.
    let relay = Relay::with_delay([(200, answer("一"))], Duration::from_millis(400)).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker.handle_gateway_event(at("一", "g-1", now)).await;
    // Ten logical seconds later, so the per-hour budget is not what stops it.
    worker.handle_gateway_event(at("二", "g-2", now + 10)).await;
    let messages = wait_messages(&mock, 1).await;
    settle().await;
    assert_eq!(
        relay.calls(),
        1,
        "one job per group, and no queue behind it"
    );
    assert_eq!(messages.len(), 1);
}

#[tokio::test]
async fn the_relay_client_refuses_to_follow_a_redirect() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    // A relay that answers 302 pointing at another path on the same host: with
    // redirects off the second path is never reached and the turn fails.
    let relay = Relay::start([(302, json!({"location": "/moved/chat/completions"}))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker.handle_gateway_event(at("在吗", "g-hi-1", now)).await;
    let messages = wait_messages(&mock, 1).await;
    assert_eq!(relay.calls(), 1);
    assert_eq!(relay.moved(), 0, "a followed redirect is an SSRF hop");
    assert_eq!(messages[0].1["content"], crate::notify::llm::FAILED_LINE);

    // The client that does the fetching is the assistant's own, not the QQ
    // one, and it reports the 302 instead of chasing it.
    let hop = crate::notify::llm::complete::client()
        .get(format!("{}/redirect", relay.base()))
        .send()
        .await
        .unwrap();
    assert_eq!(hop.status().as_u16(), 302);
    assert_eq!(relay.moved(), 0);
}

#[tokio::test]
async fn an_image_attachment_is_only_offered_to_a_vision_route() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("看了"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    // The only model in the catalog is text-only, so the plan carries the
    // request but not the picture.
    let routes = crate::notify::llm::plan_routes(&worker.cfg.llm, &worker.llm_providers).reply;
    assert_eq!(routes.len(), 1);
    assert!(
        !routes[0].model.vision,
        "the plan says this route cannot see"
    );

    worker
        .handle_gateway_event(GatewayEvent::GroupAt {
            observed_name: None,
            rich: None,
            openid: GROUP.into(),
            msg_id: "g-img-1".into(),
            author: None,
            content: "这图啥意思".into(),
            attachment: Some(gateway::Attachment {
                content_type: "image/png".into(),
                url: "https://multimedia.nt.qq.com.cn/a.png?rkey=x".into(),
                asr: None,
            }),
            quote: None,
            at: now,
        })
        .await;
    wait_messages(&mock, 1).await;
    let seen = relay.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let sent = seen[0].1.to_string();
    assert!(
        !sent.contains("multimedia.nt.qq.com.cn") && !sent.contains("rkey"),
        "the QQ attachment URL never reaches the relay: {sent}"
    );
}

#[tokio::test]
async fn group_and_private_images_share_hybrid_or_direct_pixels_once() {
    for direct in [false, true] {
        for pixels in [false, true] {
            let mock = MockQq::start().await;
            let writer = Relay::start([(200, answer("收到这张图了"))]).await;
            let eyes = Relay::start([(
                200,
                if direct {
                    answer("画面有绿色气球")
                } else {
                    image_facts("画面有绿色气球")
                },
            )])
            .await;
            let (_temp, store) = store();
            configure(&store, &mock, OPENID);
            configure_image_roles(&store, &writer, &eyes, pixels);
            tick_the_assistant(&store);
            let (mut worker, now) = worker_with(&store).await;
            let mut event = if direct {
                private("这张图", "image-dm", now)
            } else {
                at("这张图", "image-group", now)
            };
            match &mut event {
                GatewayEvent::C2c { attachment, .. } | GatewayEvent::GroupAt { attachment, .. } => {
                    *attachment = Some(image_attachment(&eyes))
                }
                _ => unreachable!(),
            }
            worker.handle_gateway_event(event).await;
            let messages = wait_messages(&mock, 1).await;
            assert_eq!(messages.len(), 1, "direct={direct}, pixels={pixels}");
            assert_eq!(messages[0].1["content"], "收到这张图了");
            assert_eq!(eyes.downloads.load(Ordering::Relaxed), 1);
            assert_eq!(writer.calls(), 1);
            assert_eq!(eyes.calls(), usize::from(!pixels));
            let request = writer.requests()[0].1.to_string();
            assert_eq!(request.contains("image_url"), pixels);
            assert_eq!(request.contains("画面有绿色气球"), !pixels);
            assert!(!request.contains("rkey"));
            if !pixels {
                assert_neutral_image_request(&eyes.requests()[0].1);
            }
            if direct {
                let turns = wait_turns(&worker, memory::Scope::Direct, now, 1).await;
                assert_eq!(
                    turns,
                    [("这张图".into(), "收到这张图了".into())],
                    "description is not conversation history"
                );
            } else {
                let log = worker
                    .participation
                    .lock()
                    .unwrap()
                    .judge_snapshot(GROUP, now)
                    .log;
                assert!(!format!("{log:?}").contains("画面有绿色气球"));
            }
        }
    }
}

#[tokio::test]
async fn failed_or_missing_image_view_keeps_a_picture_only_reply() {
    for failure in [
        None,
        Some((200, answer(""))),
        Some((503, json!({"error":"unavailable"}))),
        Some((
            200,
            json!({"choices":[{"message":{"tool_calls":[{"id":"call","type":"function","function":{"name":"web_search","arguments":"{}"}}]}}]}),
        )),
    ] {
        let configured = failure.is_some();
        let mock = MockQq::start().await;
        let writer = Relay::start([(200, answer("这图没看清，能补一句吗"))]).await;
        let eyes = Relay::start(failure).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_image_roles(&store, &writer, &eyes, false);
        tick_the_assistant(&store);
        let (mut worker, now) = worker_with(&store).await;
        if !configured {
            worker.cfg.llm.vision_provider.clear();
            worker.cfg.llm.vision_model.clear();
            worker.llm_providers.retain(|provider| provider.id != "p2");
        }
        worker
            .handle_gateway_event(GatewayEvent::GroupAt {
                observed_name: None,
                rich: None,
                openid: GROUP.into(),
                msg_id: "picture-only".into(),
                author: None,
                content: String::new(),
                attachment: Some(image_attachment(&eyes)),
                quote: None,
                at: now,
            })
            .await;
        let messages = wait_messages(&mock, 1).await;
        assert_eq!(messages.len(), 1);
        assert_eq!(writer.calls(), 1);
        assert_eq!(eyes.calls(), usize::from(configured));
        assert_eq!(
            eyes.downloads.load(Ordering::Relaxed),
            usize::from(configured)
        );
        let request = writer.requests().remove(0).1;
        let body = request.to_string();
        assert!(!body.contains("image_url"));
        let current = request["messages"].as_array().unwrap().last().unwrap();
        assert_eq!(current["role"], "user");
        assert!(
            current["content"]
                .as_str()
                .unwrap()
                .contains("本条消息没有文字"),
            "an unavailable picture must still leave a nonempty, factual user turn"
        );
        assert!(body.contains("结合当前可见的对话和引用"));
        assert!(!body.contains("多半是个表情"));
    }
}

#[tokio::test]
async fn the_explicit_reply_pair_selects_its_provider_independently_of_card_order() {
    let mock = MockQq::start().await;
    let writer = Relay::start([(200, answer("选中的后卡回复"))]).await;
    let first = Relay::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_image_roles(&store, &writer, &first, false);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker.cfg.llm.vision_model.clear();
    worker.cfg.llm.vision_provider.clear();
    worker.cfg.llm.providers[0].models[0].id = "different".into();
    worker
        .handle_gateway_event(at("现在谁来回答", "selected", now))
        .await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    assert_eq!(writer.calls(), 1);
    assert_eq!(first.calls(), 0);
}

#[tokio::test]
async fn image_preparation_reserves_reply_time_and_uses_one_deadline() {
    let writer = Relay::start([]).await;
    let eyes = Relay::start([(200, answer("不该等到这句"))]).await;
    let held = eyes.hold_next();
    let (_temp, store) = store();
    configure_image_roles(&store, &writer, &eyes, false);
    let cfg = store::load_config(&store).unwrap().0;
    let providers = store::load_llm_providers(&store).unwrap().0;
    let plan = crate::notify::llm::plan_routes(&cfg.llm, &providers);
    let url = image_attachment(&eyes).url;
    let http = crate::notify::llm::complete::client();
    let short = tokio::time::Instant::now() + crate::notify::llm::complete::REQUEST_TIMEOUT;
    let prepared = crate::notify::llm::visual::prepare(&http, &plan, Some(&url), short).await;
    assert!(!prepared.seen());
    assert_eq!(eyes.downloads.load(Ordering::Relaxed), 0);
    let started = tokio::time::Instant::now();
    let deadline =
        started + crate::notify::llm::complete::REQUEST_TIMEOUT + Duration::from_millis(100);
    tokio::time::pause();
    let pending = tokio::spawn(async move {
        crate::notify::llm::visual::prepare(&http, &plan, Some(&url), deadline).await
    });
    let wait_until = std::time::Instant::now() + Duration::from_secs(3);
    while eyes.calls() == 0 {
        assert!(
            std::time::Instant::now() < wait_until,
            "image request did not reach its barrier"
        );
        tokio::task::yield_now().await;
    }
    tokio::time::advance(Duration::from_millis(100)).await;
    let prepared = pending.await.unwrap();
    held.release.notify_one();
    assert!(!prepared.seen());
    assert_eq!(eyes.downloads.load(Ordering::Relaxed), 1);
    assert_eq!(eyes.calls(), 1);
    assert!(
        started.elapsed() < Duration::from_millis(700),
        "caption cannot reset the preparation clock"
    );
    assert!(
        deadline.saturating_duration_since(tokio::time::Instant::now()) >= Duration::from_secs(24)
    );
}

#[tokio::test]
async fn reply_deadline_counts_the_original_ticket_but_bounds_active_answers() {
    let mock = MockQq::start().await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    let (worker, now) = worker_with(&store).await;
    let ticket = outbound::Ticket {
        msg_id: "old-ticket".into(),
        seq: 1,
    };
    worker
        .gate
        .lock()
        .unwrap()
        .record(now - 200, Chat::Group, GROUP, &ticket.msg_id);
    let left = worker
        .reply_deadline(Chat::Group, GROUP, &Reply::Passive(ticket))
        .saturating_duration_since(tokio::time::Instant::now());
    assert!(left <= Duration::from_secs(75) && left >= Duration::from_secs(73));
    let active = worker
        .reply_deadline(Chat::Group, GROUP, &Reply::Active)
        .saturating_duration_since(tokio::time::Instant::now());
    assert!(active <= Duration::from_secs(275) && active >= Duration::from_secs(274));
    let missing = worker.reply_deadline(
        Chat::C2c,
        OPENID,
        &Reply::Passive(outbound::Ticket {
            msg_id: "unknown".into(),
            seq: 1,
        }),
    );
    assert!(missing <= tokio::time::Instant::now());
}

#[tokio::test]
async fn image_and_provider_fallback_do_not_renew_the_slow_tool_deadline() {
    // Real HTTP still drives every stage. Yield while waiting for an observed
    // request so paused time cannot jump before the socket has delivered it.
    async fn observed(stage: &str, condition: impl Fn() -> bool) {
        let started = std::time::Instant::now();
        while !condition() {
            assert!(
                started.elapsed() < Duration::from_secs(3),
                "HTTP milestone missing: {stage}"
            );
            tokio::task::yield_now().await;
        }
    }

    let mock = MockQq::start().await;
    let writer = Relay::with_delay([(503, json!({}))], Duration::from_secs(20)).await;
    let eyes = Relay::with_delay(
        [(200, image_facts("画面有绿色气球"))],
        Duration::from_secs(1),
    )
    .await;
    let fallback = Relay::start([(
        200,
        json!({"choices":[{"message":{
            "role":"assistant", "tool_calls":[{"id":"slow-tool", "type":"function",
            "function":{"name":"web_search", "arguments":"{\"query\":\"气球图片含义\"}"}}]
        }}]}),
    )])
    .await;
    let search = Relay::with_delay([(200, json!({"results":[]}))], Duration::from_secs(60)).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_image_roles(&store, &writer, &eyes, false);
    tick_the_assistant(&store);
    let (mut cfg, revision) = store::load_config(&store).unwrap();
    let mut other = catalog();
    other.id = "p3".into();
    cfg.llm.providers.push(other);
    cfg.llm
        .reply_routes
        .push(crate::notify::config::ModelRoute {
            provider_id: "p3".into(),
            model_id: "m-1".into(),
        });
    let (mut providers, _) = store::load_llm_providers(&store).unwrap();
    providers.push(LlmProvider::new("p3", fallback.base(), "fallback-test-key"));
    store::save_llm_providers(&store, providers, None).unwrap();
    cfg.llm.search.enabled = true;
    cfg.llm.search.active_id = "deadline-search".into();
    cfg.llm.search.providers = vec![crate::notify::config::SearchProvider {
        id: "deadline-search".into(),
        name: "慢查询".into(),
        kind: crate::notify::config::SearchKind::Tavily,
        base_url: format!("{}/chat/completions", search.base()),
        enabled: true,
    }];
    // Gateway handling reloads saved settings before admission. Persist the
    // fallback and search so the test exercises the real per-event snapshot.
    store::save_llm_search(
        &store,
        &cfg,
        revision,
        [("deadline-search".into(), "search-test-key".into())].into(),
        None,
    )
    .unwrap();
    let (mut worker, now) = worker_with(&store).await;
    // The original ticket leaves 28 seconds of generation after reserving the
    // send cap. Re-recording the event must not renew its passive window.
    worker
        .gate
        .lock()
        .unwrap()
        .record(now - 247, Chat::Group, GROUP, "deadline-image");
    tokio::time::pause();
    let clock_guard = tokio::spawn(async {
        loop {
            tokio::task::yield_now().await;
        }
    });
    let started = tokio::time::Instant::now();
    worker
        .handle_gateway_event(GatewayEvent::GroupAt {
            observed_name: None,
            rich: None,
            openid: GROUP.into(),
            msg_id: "deadline-image".into(),
            author: None,
            content: "这张图什么意思".into(),
            attachment: Some(image_attachment(&eyes)),
            quote: None,
            at: now,
        })
        .await;
    observed("Image View", || eyes.calls() == 1).await;
    tokio::time::advance(Duration::from_secs(2)).await;
    observed("primary reply", || writer.calls() == 1).await;
    // Advance beyond the sleep's millisecond rounding boundary.
    tokio::time::advance(Duration::from_secs(21)).await;
    observed("fallback search", || {
        search.calls() == 1 || !mock.messages().is_empty()
    })
    .await;
    assert_eq!(
        search.calls(),
        1,
        "fallback requests: {:?}; QQ messages: {:?}",
        fallback.requests(),
        mock.messages()
    );
    assert!(
        mock.messages().is_empty(),
        "tool is still pending before the cutoff"
    );
    assert_eq!(eyes.downloads.load(Ordering::Relaxed), 1);
    assert_neutral_image_request(&eyes.requests()[0].1);
    for relay in [&writer, &fallback] {
        assert_eq!(relay.calls(), 1);
        let body = relay.requests()[0].1.to_string();
        assert!(body.contains("画面有绿色气球"));
        assert!(!body.contains("image_url"));
    }
    // Search started at t=23 and has its own 8s timeout. At t=29 that
    // request is still within its cap, but the original t=28 round is over.
    tokio::time::advance(Duration::from_secs(6)).await;
    observed("deadline fallback send", || !mock.messages().is_empty()).await;
    assert_eq!(started.elapsed(), Duration::from_secs(29));
    assert_eq!(
        mock.messages()[0].1["content"],
        crate::notify::llm::FAILED_LINE
    );
    assert_eq!(eyes.calls(), 1);
    assert_eq!(
        fallback.calls(),
        1,
        "no model follow-up after the cancelled tool"
    );
    assert_eq!(search.calls(), 1);
    clock_guard.abort();
}

/// A voice message has no text of its own. QQ ships a transcript with the
/// event; without it the model must be told, not handed an empty turn.
#[tokio::test]
async fn a_voice_message_reaches_the_relay_as_qqs_transcript() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在的"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(GatewayEvent::GroupAt {
            observed_name: None,
            rich: None,
            openid: GROUP.into(),
            msg_id: "g-voice-1".into(),
            author: None,
            content: "".into(),
            attachment: Some(gateway::Attachment {
                content_type: "voice".into(),
                url: "https://multimedia.nt.qq.com.cn/v.silk?rkey=x".into(),
                asr: Some("今晚播什么".into()),
            }),
            quote: None,
            at: now,
        })
        .await;

    wait_messages(&mock, 1).await;
    let seen = relay.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let sent = seen[0].1.to_string();
    assert!(sent.contains("今晚播什么"), "{sent}");
    assert!(!sent.contains("rkey"), "{sent}");
}

#[tokio::test]
async fn a_voice_message_without_a_transcript_says_it_cannot_hear() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("打字吧"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(GatewayEvent::GroupAt {
            observed_name: None,
            rich: None,
            openid: GROUP.into(),
            msg_id: "g-voice-2".into(),
            author: None,
            content: "".into(),
            attachment: Some(gateway::Attachment {
                content_type: "voice".into(),
                url: "https://multimedia.nt.qq.com.cn/v2.silk?rkey=y".into(),
                asr: None,
            }),
            quote: None,
            at: now,
        })
        .await;

    wait_messages(&mock, 1).await;
    let seen = relay.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    let sent = seen[0].1.to_string();
    assert!(sent.contains("听不到"), "{sent}");
}

/// Two groups, two memories: the second group must never read the first's.
///
/// This is the whole reason `Scope` exists. A shared recall would answer group
/// B with what group A's regulars said, which is both wrong and a privacy leak
/// between two unrelated chats.
#[tokio::test]
async fn two_groups_never_see_each_others_scoped_facts() {
    crate::install_crypto_provider();
    const OTHER: &str = "G2B3C4D5E6F708192A3B4C5D6E7F809";
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("二号群在"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);

    // Group 1 is `GROUP`, discovered first, so it is `local_id` 1; `OTHER` is 2.
    crate::notify::groups::discovered(&store, GROUP, 10, "solo").unwrap();
    crate::notify::groups::discovered(&store, OTHER, 11, "solo").unwrap();
    let revision = crate::notify::groups::load(&store).unwrap().revision;
    crate::notify::groups::save_changes(
        &store,
        revision,
        crate::notify::groups::RosterEdit {
            enabled: &[(1, true), (2, true)],
            assistant: &[(1, true), (2, true)],
            rename: None,
        },
        "solo",
        20,
    )
    .unwrap();

    // The same subject has separate authored claims in each community.
    authored_fact(&store, 1, "落日飞车", "一号群聊过的事", "first_group_fact");
    authored_fact(&store, 2, "落日飞车", "二号群聊过的事", "second_group_fact");

    let (mut worker, now) = worker_with(&store).await;
    worker.cfg.llm.knowledge = true;
    worker
        .handle_gateway_event(GatewayEvent::GroupAt {
            observed_name: None,
            rich: None,
            openid: OTHER.into(),
            msg_id: "g-two-1".into(),
            author: None,
            content: "<@!BOTID> 落日飞车怎么样".into(),
            attachment: None,
            quote: None,
            at: now,
        })
        .await;
    wait_messages(&mock, 1).await;

    let seen = relay.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "二号群应当走一次中转");
    let sent = seen[0].1.to_string();
    assert!(sent.contains("二号群聊过的事"), "本群的记忆要注入：{sent}");
    assert!(
        !sent.contains("一号群聊过的事"),
        "别的群的记忆一个字都不能进：{sent}"
    );

    assert!(
        worker
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Group(2), now)
            .is_empty(),
        "group history is kept only in its transcript"
    );
    assert!(
        worker
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Group(1), now)
            .is_empty(),
        "一号群什么都没发生，不能有轮次"
    );
}

/// The whole point of the private-chat branch: a DM from the bound admin gets
/// an answer, on the C2C route, riding their own message — not the group's.
#[tokio::test]
async fn the_bound_admin_gets_an_answer_in_private_chat() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在的"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(private("在吗", "c-hi-1", now))
        .await;
    let messages = wait_messages(&mock, 1).await;
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].0, OPENID, "私聊回复走 C2C，不落到群里");
    assert_eq!(messages[0].1["content"], "在的");
    assert_eq!(messages[0].1["msg_id"], "c-hi-1", "被动回复骑在来的那条上");
    assert_eq!(messages[0].1["msg_seq"], 1);
    assert_eq!(relay.calls(), 1);
    let body = relay.seen.lock().unwrap()[0].1.to_string();
    assert!(
        !body.contains("【群聊记录】"),
        "private chat has no room transcript: {body}"
    );
    assert_eq!(
        wait_turns(&worker, memory::Scope::Direct, now, 1).await,
        vec![("在吗".to_string(), "在的".to_string())]
    );
}

/// Private chat must scrub QQ markup exactly like the group paths do. Before
/// this, an animated face reached the model as `<faceType=1,faceId=…>` and the
/// model tried to read the numbers as a sentence.
#[tokio::test]
async fn a_face_in_private_chat_reaches_the_model_as_a_name() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("哈哈"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(private("<faceType=1,faceId=178>", "c-face-1", now))
        .await;
    let _ = wait_messages(&mock, 1).await;

    let seen = relay.seen.lock().unwrap();
    let body = &seen.first().expect("模型应该收到一次请求").1;
    let user = body["messages"]
        .as_array()
        .and_then(|messages| messages.last())
        .and_then(|message| message["content"].as_str())
        .expect("请求里要有一条用户消息");
    assert!(user.contains("[表情:斜眼笑]"), "{user}");
    assert!(!user.contains("faceType"), "{user}");
}

/// Only the bound admin is answered. A group owner or admin is a different
/// thing entirely, and so is any stranger who finds the bot.
#[tokio::test]
async fn a_stranger_in_private_chat_is_ignored() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("不该出现"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(GatewayEvent::C2c {
            rich: None,
            openid: "STRANGER0OPENID0NOT0ADMIN0000".into(),
            msg_id: "c-x-1".into(),
            content: "在吗".into(),
            attachment: None,
            at: now,
        })
        .await;
    settle().await;
    assert!(mock.messages().is_empty(), "陌生人私聊不回复");
    assert_eq!(relay.calls(), 0, "连中转都不碰");
}

/// The panel switch is the admin's, and it has to actually switch.
#[tokio::test]
async fn private_chat_is_silent_when_the_switch_is_off() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("不该出现"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (mut cfg, revision) = store::load_config(&store).unwrap();
    cfg.llm.direct = false;
    store::save_config(&store, &cfg, revision).unwrap();
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(private("在吗", "c-off-1", now))
        .await;
    settle().await;
    assert!(mock.messages().is_empty(), "admin 私聊关掉就不回");
    assert_eq!(relay.calls(), 0);
}

/// Commands still win, and the chat reply continues the same passive window
/// instead of spending sequence 1 twice.
#[tokio::test]
async fn a_command_in_private_chat_still_answers_alone() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("不该出现"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(private("status", "c-cmd-1", now))
        .await;
    let messages = wait_messages(&mock, 1).await;
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].1["msg_seq"], 1, "指令走原路径");
    assert_ne!(messages[0].1["content"], "不该出现", "指令不经过中转");
    assert_eq!(relay.calls(), 0);
}

/// A direct conversation must never spend the group's rate limit, and the
/// other way round: they are different audiences.
#[tokio::test]
async fn private_and_group_budgets_do_not_share_a_window() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("私聊答")), (200, answer("群里答"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(private("在吗", "c-1", now))
        .await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    worker
        .handle_gateway_event(at("<@!BOTID> 在吗", "g-1", now))
        .await;
    let messages = wait_messages(&mock, 2).await;
    assert_eq!(
        messages.len(),
        2,
        "私聊的 5 秒窗口不该吃掉群的 @：{messages:?}"
    );
    assert_eq!(relay.calls(), 2);
}

/// Private chat never enters the community learning catalogue.
#[tokio::test]
async fn private_chat_never_creates_learned_content() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在的"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    // Community learning is enabled, but private turns have no community audience.
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(private("在吗", "c-e-1", now))
        .await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    settle().await;
    assert_eq!(relay.calls(), 1, "私聊不触发社区学习");
    let db = crate::notify::llm::knowledge::open(&store).unwrap();
    let count: u64 = db
        .query_row("SELECT COUNT(*) FROM learned_items", [], |row| row.get(0))
        .unwrap();
    let runs: u64 = db
        .query_row("SELECT COUNT(*) FROM learning_runs", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0, "私聊不写学习内容");
    assert_eq!(runs, 0, "私聊不预订社区学习任务");
}

/// The private-chat gate is five seconds. The handler's clock is the wall
/// clock, so two events handled back to back land inside one window: the
/// second must be dropped, not queued.
#[tokio::test]
async fn a_second_private_message_inside_five_seconds_is_dropped() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("答一")), (200, answer("答二"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(private("第一句", "c-1", now))
        .await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    worker
        .handle_gateway_event(private("紧接着第二句", "c-2", now + 1))
        .await;
    settle().await;
    let messages = mock.messages();
    assert_eq!(messages.len(), 1, "五秒内的第二句被限流：{messages:?}");
    assert_eq!(relay.calls(), 1, "被限流的消息不该花掉一次中转");
}

/// The reply claims its sequence number when it is planned, not when it sends:
/// `deliver_live` can push a pending 开播 into the same passive window in
/// between, and two messages with `msg_seq: 1` means QQ drops one.
#[tokio::test]
async fn a_private_reply_continues_the_passive_sequence() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在的"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (mut worker, now) = worker_with(&store).await;

    // A notice already spent sequence 1 in this window.
    worker.passive = Some(crate::notify::sink::PassiveTarget {
        msg_id: "c-seq-1".into(),
        received_at: now,
        replies_used: 1,
    });
    worker.note_arrival(Chat::C2c, OPENID, "c-seq-1", now);
    worker.answer_private_chat(OPENID, "c-seq-1", "在吗", None, None, now);
    let messages = wait_messages(&mock, 1).await;
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(relay.calls(), 1);
    assert_eq!(messages[0].1["content"], "在的");
    assert_eq!(messages[0].1["msg_seq"], 2, "接着已用掉的那个号往后排");
}

/// Turn 自动搭话 on. Must run before the worker is built: the worker copies the
/// config it was constructed with.
fn switch_auto(store: &Store) {
    let (mut cfg, revision) = store::load_config(store).unwrap();
    cfg.llm.auto = true;
    store::save_config(store, &cfg, revision).unwrap();
}

/// A full message, with the server's own mention verdict.
fn full(content: &str, msg_id: &str, at: u64, mentions_bot: bool) -> GatewayEvent {
    GatewayEvent::GroupMessage {
        observed_name: None,
        rich: None,
        openid: GROUP.into(),
        msg_id: msg_id.into(),
        author: None,
        content: content.into(),
        author_bot: false,
        quote: None,
        attachment: None,
        mentions_bot,
        at,
    }
}

/// A routine message from the widened range: no `@` anywhere near it.
fn chat(content: &str, msg_id: &str, at: u64) -> GatewayEvent {
    GatewayEvent::GroupMessage {
        observed_name: None,
        rich: None,
        openid: GROUP.into(),
        msg_id: msg_id.into(),
        author: None,
        content: content.into(),
        author_bot: false,
        quote: None,
        attachment: None,
        mentions_bot: false,
        at,
    }
}

#[tokio::test]
async fn a_name_hit_gets_one_reply_without_an_at() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("到十一点"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(chat("大肥鱼 今天播到几点", "g-auto-1", now))
        .await;
    let messages = wait_messages(&mock, 1).await;
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].0, GROUP);
    assert_eq!(messages[0].1["content"], "到十一点");
    assert_eq!(
        messages[0].1["msg_id"], "g-auto-1",
        "被动回复骑在触发它的那条消息上"
    );
    assert_eq!(relay.calls(), 1);
}

#[tokio::test]
async fn the_auto_switch_is_off_by_default() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("到十一点"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(chat("今晚有什么安排", "g-auto-2", now))
        .await;
    settle().await;
    assert!(mock.messages().is_empty(), "开关没开，群里不该出现任何字");
    assert_eq!(relay.calls(), 0, "自动搭话关着时，没人叫它就不该走模型");
}

#[tokio::test]
async fn our_own_messages_never_trigger_a_reply() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("到十一点"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(GatewayEvent::GroupMessage {
            observed_name: None,
            rich: None,
            openid: GROUP.into(),
            msg_id: "g-auto-3".into(),
            author: None,
            content: "大肥鱼 今天播到几点".into(),
            author_bot: true,
            quote: None,
            attachment: None,
            mentions_bot: false,
            at: now,
        })
        .await;
    settle().await;
    assert!(mock.messages().is_empty(), "自己说的话不能逗自己接话");
    assert_eq!(relay.calls(), 0);
}

#[tokio::test]
async fn a_message_already_answered_as_an_at_is_not_answered_twice() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在的")), (200, answer("在的"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("<@!BOTID> 大肥鱼 在吗", "g-dup-1", now))
        .await;
    wait_messages(&mock, 1).await;
    // The same message also arrives on the full stream.
    worker
        .handle_gateway_event(chat("大肥鱼 在吗", "g-dup-1", now + 1))
        .await;
    settle().await;
    assert_eq!(mock.messages().len(), 1, "同一条消息只回一次");
    assert_eq!(relay.calls(), 1);
}

/// A routine message that quotes another one, the way QQ pushes it.
fn quoting(content: &str, msg_id: &str, at: u64, ids: &[&str], quoted: &str) -> GatewayEvent {
    GatewayEvent::GroupMessage {
        observed_name: None,
        rich: None,
        openid: GROUP.into(),
        msg_id: msg_id.into(),
        author: None,
        content: content.into(),
        author_bot: false,
        quote: Some(gateway::Quote {
            ids: ids.iter().map(|id| id.to_string()).collect(),
            content: quoted.into(),
            attachment: None,
        }),
        attachment: None,
        mentions_bot: false,
        at,
    }
}

/// The text of the last user turn the relay was sent.
fn last_user_turn(relay: &Relay) -> String {
    let requests = relay.requests();
    let (_, body) = requests.last().expect("relay was called");
    body["messages"]
        .as_array()
        .and_then(|messages| messages.iter().rev().find(|m| m["role"] == "user"))
        .and_then(|turn| turn["content"].as_str())
        .unwrap_or_default()
        .to_string()
}

#[tokio::test]
async fn a_quote_of_our_own_reply_is_a_second_way_in() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([
        (200, answer("在的，今晚八点")),
        (200, answer("这个是片头曲")),
    ])
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("在吗", "g-quote-1", now))
        .await;
    wait_messages(&mock, 1).await;
    // The mock answers every accepted send with `ext_info.ref_idx` =
    // `REFIDX_msg-1`; QQ names the quoted message by that index. Five seconds
    // later: the quote pays the answered-reply budget, which is the same
    // three-second window as the `@`.
    wait_said(&worker, memory::Scope::Group(1), "REFIDX_msg-1").await;
    worker
        .handle_gateway_event(quoting(
            "这句是啥意思",
            "g-quote-2",
            now + 5,
            &["REFIDX_msg-1"],
            "在的，今晚八点",
        ))
        .await;
    let messages = wait_messages(&mock, 2).await;
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(messages[1].1["msg_id"], "g-quote-2");
    assert_eq!(relay.calls(), 2);
    let turn = last_user_turn(&relay);
    assert!(
        turn.contains("引用了你之前说的：「在的，今晚八点」") && turn.ends_with("这句是啥意思"),
        "被引用的那句要和群友的话一起进模型：{turn}"
    );
}

#[tokio::test]
async fn a_quote_of_our_words_counts_without_a_known_handle() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("今晚八点开播")), (200, answer("对，八点"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("几点播", "g-quote-4", now))
        .await;
    wait_messages(&mock, 1).await;
    wait_ours(&worker, GROUP, now).await;
    // A handle we never saw (QQ answered the send without one), but the words
    // are ours.
    worker
        .handle_gateway_event(quoting(
            "确定吗",
            "g-quote-5",
            now + 5,
            &["REFIDX_unknown"],
            "今晚八点开播",
        ))
        .await;
    let messages = wait_messages(&mock, 2).await;
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(messages[1].1["msg_id"], "g-quote-5");
}

#[tokio::test]
async fn a_quote_of_someone_else_stays_silent() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在的"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(quoting(
            "同意楼上",
            "g-quote-3",
            now,
            &["REFIDX_someone-else"],
            "我觉得这把能赢",
        ))
        .await;
    settle().await;
    assert!(mock.messages().is_empty());
    assert_eq!(relay.calls(), 0);
}

#[tokio::test]
async fn an_at_that_quotes_a_member_hands_the_quote_to_the_model() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("是 VSPO 的"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(GatewayEvent::GroupAt {
            observed_name: None,
            rich: None,
            openid: GROUP.into(),
            msg_id: "g-quote-6".into(),
            author: None,
            content: "<@!BOTID> 这是谁".into(),
            attachment: None,
            quote: Some(gateway::Quote {
                ids: vec!["REFIDX_member".into()],
                content: "OreApo 今天联动".into(),
                attachment: Some(gateway::Attachment {
                    content_type: "image/png".into(),
                    url: "https://multimedia.nt.qq.com.cn/q.png?rkey=x".into(),
                    asr: None,
                }),
            }),
            at: now,
        })
        .await;
    wait_messages(&mock, 1).await;
    let turn = last_user_turn(&relay);
    assert!(
        turn.contains("引用了群里一条消息：「OreApo 今天联动[图片]」"),
        "{turn}"
    );
    assert!(
        !turn.contains("rkey"),
        "引用里的图不下载、链接不进模型：{turn}"
    );
    let body = relay.requests()[0].1.to_string();
    assert!(
        !body.contains("引用了你之前说的"),
        "别人的话不能算成机器人说的：{body}"
    );
}

#[tokio::test]
async fn a_name_hit_skips_the_cold_line_gap() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在的")), (200, answer("在的"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(chat("大肥鱼 在吗", "g-cool-1", now))
        .await;
    wait_messages(&mock, 1).await;
    worker
        .handle_gateway_event(chat("肥鱼 还在吗", "g-cool-2", now + 10))
        .await;
    wait_messages(&mock, 2).await;
    assert_eq!(
        mock.messages().len(),
        2,
        "叫名字不等待普通消息的四十五秒间隔"
    );
    assert_eq!(relay.calls(), 2);
}

/// Curated notes keep their authoring community even for the same member identity.
#[tokio::test]
async fn a_curated_member_note_only_reaches_its_authoring_group() {
    crate::install_crypto_provider();
    const OTHER: &str = "G2B3C4D5E6F708192A3B4C5D6E7F809";
    const SPEAKER: &str = "0A1B2C3D4E5F60718293A4B5C6D7E8F9";
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("二号群在"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);

    // Both groups are on the roster and ticked: the question is which profile
    // the assistant is offered, not whether it answers.
    crate::notify::groups::discovered(&store, GROUP, 10, "solo").unwrap();
    crate::notify::groups::discovered(&store, OTHER, 11, "solo").unwrap();
    let revision = crate::notify::groups::load(&store).unwrap().revision;
    crate::notify::groups::save_changes(
        &store,
        revision,
        crate::notify::groups::RosterEdit {
            enabled: &[(1, true), (2, true)],
            assistant: &[(1, true), (2, true)],
            rename: None,
        },
        "solo",
        20,
    )
    .unwrap();

    curated_member_note(&store, 1, SPEAKER, "一号群的他", "first_group_note");
    curated_member_note(&store, 2, SPEAKER, "二号群的他", "second_group_note");

    let (mut worker, now) = worker_with(&store).await;
    worker.cfg.llm.members = true;
    worker
        .handle_gateway_event(GatewayEvent::GroupAt {
            observed_name: None,
            rich: None,
            openid: OTHER.into(),
            msg_id: "g-profile-1".into(),
            author: Some(SPEAKER.into()),
            content: "<@!BOTID> 在吗".into(),
            attachment: None,
            quote: None,
            at: now,
        })
        .await;
    wait_messages(&mock, 1).await;

    let sent = relay.seen.lock().unwrap()[0].1.to_string();
    assert!(sent.contains("二号群的他"), "本群的档案要注入：{sent}");
    assert!(
        !sent.contains("一号群的他"),
        "同一个人的另一份档案也不能跨群：{sent}"
    );
    assert!(
        sent.contains("【发言人】"),
        "有档案就该有发言人小节：{sent}"
    );
    assert!(!sent.contains(SPEAKER), "openid 不进提示词：{sent}");
}

/// No profile for this speaker means no auditor line at all — the prompt must
/// not grow an empty `【发言人】` section that the model has to read around.
#[tokio::test]
async fn a_speaker_without_a_profile_adds_no_member_section() {
    crate::install_crypto_provider();
    const OTHER: &str = "G2B3C4D5E6F708192A3B4C5D6E7F809";
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);

    crate::notify::groups::discovered(&store, OTHER, 11, "solo").unwrap();
    let revision = crate::notify::groups::load(&store).unwrap().revision;
    crate::notify::groups::save_changes(
        &store,
        revision,
        crate::notify::groups::RosterEdit {
            enabled: &[(1, true)],
            assistant: &[(1, true)],
            rename: None,
        },
        "solo",
        20,
    )
    .unwrap();

    let (mut worker, now) = worker_with(&store).await;
    worker.cfg.llm.members = true;
    worker
        .handle_gateway_event(GatewayEvent::GroupAt {
            observed_name: None,
            rich: None,
            openid: OTHER.into(),
            msg_id: "g-profile-2".into(),
            author: Some("0A1B2C3D4E5F60718293A4B5C6D7E8F9".into()),
            content: "<@!BOTID> 在吗".into(),
            attachment: None,
            quote: None,
            at: now,
        })
        .await;
    wait_messages(&mock, 1).await;

    let sent = relay.seen.lock().unwrap()[0].1.to_string();
    assert!(
        !sent.contains("【发言人】（现在跟你说话的这位群友"),
        "没有档案就不该有这一节：{sent}"
    );
}

/// A complete one-pixel PNG; the gallery validates its decoder output.
const PNG: &[u8] = b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a\x00\x00\x00\x0d\x49\x48\x44\x52\x00\x00\x00\x01\x00\x00\x00\x01\x08\x06\x00\x00\x00\x1f\x15\xc4\x89\x00\x00\x00\x0d\x49\x44\x41\x54\x78\x9c\x63\xf8\xcf\xc0\xf0\x1f\x00\x05\x00\x01\xff\x89\x99\x3d\x1d\x00\x00\x00\x00\x49\x45\x4e\x44\xae\x42\x60\x82";

#[tokio::test]
async fn a_sticker_marker_becomes_one_media_message_with_the_caption() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    // 第一次是上传（要 file_info），第二次才是发消息。
    mock.script([
        (200, json!({"file_info": "FI-STICKER"})),
        (200, json!({"id": "msg-sticker"})),
    ]);
    let relay = Relay::start([(200, answer("今天也辛苦啦 [[sticker:开心]]"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    crate::notify::stickers::add(&store, "开心", PNG).unwrap();
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("<@!BOTID> 说点什么", "g-sticker-1", now))
        .await;
    let messages = wait_messages(&mock, 2).await;
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert!(
        messages[0].1.get("file_info").is_none(),
        "第一条应该是上传，不是消息：{:?}",
        messages[0].1
    );
    assert_eq!(messages[1].1["msg_type"], 7, "表情包走 media 通道");
    assert_eq!(
        messages[1].1["content"], "今天也辛苦啦",
        "标记要剥掉，caption 是剩下的正文"
    );
    assert_eq!(messages[1].1["msg_id"], "g-sticker-1");

    // 提示词里要有名字，模型才知道能用。
    let body = relay.seen.lock().unwrap()[0].1.to_string();
    assert!(body.contains("【可用表情】"), "{body}");
    assert!(body.contains("开心"), "{body}");
    // 记忆里留下的是群里看到的那两样：一句话加一张表情包。标记要留，不然
    // 下一轮模型会把自己发的图当成普通句子，转头去解释它。
    wait_ours(&worker, GROUP, now).await;
    assert_eq!(
        worker
            .participation
            .lock()
            .unwrap()
            .judge_snapshot(GROUP, now)
            .ours
            .as_deref(),
        Some("今天也辛苦啦 [[sticker:开心]]")
    );
}

#[tokio::test]
async fn scoped_pack_keys_send_only_the_allowed_picture_and_keep_text_for_other_packs() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    mock.script([
        (200, json!({"file_info":"SCOPED-FILE"})),
        (200, json!({"id":"scoped-media"})),
    ]);
    let relay = Relay::start([
        (200, answer("允许的图 [[sticker:allowed:general]]")),
        (200, answer("剩下的文字 [[sticker:other:general]]")),
    ])
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    use crate::notify::stickers::{self, Rules};
    for id in ["allowed", "other"] {
        stickers::create_pack(&store, id, id).unwrap();
        stickers::add_to(&store, id, "general", "同名图片", &[], PNG).unwrap();
    }
    stickers::set_rules(
        &store,
        Rules {
            default_packs: vec!["other".into()],
            groups: std::collections::BTreeMap::from([
                (1, vec!["allowed".into()]),
                (2, vec!["other".into()]),
            ]),
        },
    )
    .unwrap();
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(at("<@!BOTID> 给个回应", "scoped-first", now))
        .await;
    let first = wait_messages(&mock, 2).await;
    assert_eq!(first[1].1["msg_type"], 7);
    assert_eq!(first[1].1["content"], "允许的图");
    wait_ours(&worker, GROUP, now).await;
    worker
        .handle_gateway_event(at("<@!BOTID> 再来一句", "scoped-second", now + 60))
        .await;
    let sent = wait_messages(&mock, 3).await;
    assert_eq!(
        sent.len(),
        3,
        "an unoffered key must not upload another image"
    );
    assert_eq!(sent[2].1["content"], "剩下的文字");
    assert_ne!(sent[2].1["msg_type"], 7);
    let requests = relay.seen.lock().unwrap();
    let reference = reference_message(&requests[0].1);
    assert!(reference.contains("allowed:general") && reference.contains("适合日常聊天"));
    assert!(!reference.contains("other:general"));
}

#[tokio::test]
async fn a_failed_sticker_upload_keeps_the_reply_text_and_does_not_record_a_sent_sticker() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    mock.script([
        (500, json!({"error":"upload failed"})),
        (200, json!({"id":"text-fallback"})),
    ]);
    let relay = Relay::start([(200, answer("文字要保留 [[sticker:开心]]"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    crate::notify::stickers::add(&store, "开心", PNG).unwrap();
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(at("<@!BOTID> 说句话", "failed-image", now))
        .await;
    let sent = wait_messages(&mock, 2).await;
    assert_eq!(sent[1].1["content"], "文字要保留");
    assert_ne!(sent[1].1["msg_type"], 7);
    wait_ours(&worker, GROUP, now).await;
    assert_eq!(
        worker
            .participation
            .lock()
            .unwrap()
            .judge_snapshot(GROUP, now)
            .ours
            .as_deref(),
        Some("文字要保留")
    );
}

#[tokio::test]
async fn an_unknown_sticker_name_is_sent_as_plain_text() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("嗨 [[sticker:不存在]]"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    crate::notify::stickers::add(&store, "开心", PNG).unwrap();
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("<@!BOTID> 在吗", "g-sticker-2", now))
        .await;
    let messages = wait_messages(&mock, 1).await;
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].1["msg_type"], 0);
    assert_eq!(messages[0].1["content"], "嗨");
}

#[tokio::test]
async fn adjacency_without_identity_or_jev_does_not_claim_a_conversation() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("到十一点")), (200, answer("给了"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    // 接续属于自动搭话那扇门：开关关着时，只有直接叫它的人才配得到回答。
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("<@!BOTID> 今天播到几点", "g-cont-1", now))
        .await;
    let messages = wait_messages(&mock, 1).await;
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(relay.calls(), 1);
    wait_ours(&worker, GROUP, now).await;
    // Post-bot arm would force Jev; clear to exercise unarmed Continue.
    worker.participation.lock().unwrap().clear_post_bot(GROUP);

    // 十秒后一句「再发」：没有 @、没有名字、也没有话题词。它是接着我们那句
    // 说的，所以自动搭话这扇门应该接住——这正是群里「可爱」「再发」被无视的那次。
    worker
        .handle_gateway_event(chat("再发", "g-cont-2", now + 10))
        .await;
    settle().await;
    assert_eq!(
        mock.messages().len(),
        1,
        "adjacency alone is not recipient evidence"
    );
    assert_eq!(
        relay.calls(),
        1,
        "without Jev or a candidate wake door no paid reply starts"
    );
}

#[tokio::test]
async fn a_judged_line_is_answered_through_the_same_door_as_an_at() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在聊今晚的台"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    // 判定只决定「要不要接」，不负责证明群里在听：注意力得先由真实的对话
    // 抬起来（一条 @ 就够），否则 can_answer_judged 会把它当成没人理的空房。
    worker.participation.lock().unwrap().entry(
        GROUP,
        now,
        crate::notify::llm::room::LogLine::member(now, None, "在吗", true, false, "seed-attention"),
        participation::Signal::Addressed,
    );

    // The judge said yes; from here the line is an ordinary answer, so it must
    // ride the same reply slot, budget and memory write as an `@`.
    worker.answer_group_judged(judged("g-judged-1", "你们在聊啥呢", None), now);

    let messages = wait_messages(&mock, 1).await;
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(messages[0].0, GROUP);
    assert_eq!(messages[0].1["content"], "在聊今晚的台");
    // A judged line is not a passive reply: nobody asked us anything, so the
    // answer goes out as an ordinary active message rather than borrowing the
    // sender's reply slot (that slot count is finite and belongs to the asker).
    assert_eq!(
        messages[0].1.get("msg_id"),
        None,
        "a judged line is answered actively, not as a passive reply"
    );
    assert_eq!(relay.calls(), 1);
    wait_ours(&worker, GROUP, now).await;
    assert_eq!(
        worker
            .participation
            .lock()
            .unwrap()
            .judge_snapshot(GROUP, now)
            .ours
            .as_deref(),
        Some("在聊今晚的台")
    );
}

#[tokio::test]
async fn the_judge_also_respects_how_much_the_group_has_heard() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在聊今晚的台"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    // The group already heard three lines inside the five-minute window: the
    // judge saying yes does not buy a fourth, or the density gate would be a
    // rule only the dice have to follow. The book owns that history now.
    {
        let mut book = worker.participation.lock().unwrap();
        for at in [
            now.saturating_sub(10),
            now.saturating_sub(20),
            now.saturating_sub(30),
        ] {
            book.note_sent(GROUP, at, crate::notify::llm::Trigger::TopicHit, "嗯");
        }
    }

    worker.answer_group_judged(judged("g-judged-3", "你们在聊啥呢", None), now);
    settle().await;
    assert!(
        mock.messages().is_empty(),
        "the window is full, so the judge waits too"
    );
    assert_eq!(relay.calls(), 0);
}

#[tokio::test]
async fn a_judged_line_with_no_relay_key_stays_silent_and_spends_nothing() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker.answer_group_judged(judged("g-judged-2", "你们在聊啥呢", None), now);
    settle().await;
    assert!(mock.messages().is_empty(), "no key, no relay, no reply");
}

/// A member line exactly as the worker would hand it to the book.
fn member_line(
    at: u64,
    text: &str,
    sticker: bool,
    addressed: bool,
    msg_id: &str,
) -> crate::notify::llm::room::LogLine {
    crate::notify::llm::room::LogLine::member(at, None, text, addressed, sticker, msg_id)
}

#[test]
fn a_run_of_stickers_gets_one_answer_not_three() {
    // 表情包不占「接续」那扇门：第一条还可以进判定，后面连着的是同一个玩笑。
    // 这里直接问台账，因为「后面那条不接」正是它的规则。
    let mut book = participation::ParticipationBook::default();
    let now = 1_000;
    book.entry(
        GROUP,
        now,
        member_line(now, "在吗", false, true, "s-0"),
        participation::Signal::Addressed,
    );
    book.entry(
        GROUP,
        now + 10,
        member_line(now + 10, "[表情]", true, false, "s-1"),
        participation::Signal::Skip,
    );
    assert!(
        matches!(
            book.plan(
                GROUP,
                now + 10,
                participation::Signal::Skip,
                super::super::participation::Gate::test(
                    true,
                    true,
                    crate::notify::worker::participation::POST_BOT_JUDGE_SECS
                )
            ),
            participation::Plan::AskJudge(_)
        ),
        "the first sticker of a run may still go to the judge"
    );
    book.entry(
        GROUP,
        now + 20,
        member_line(now + 20, "[表情]", true, false, "s-2"),
        participation::Signal::Skip,
    );
    assert!(
        matches!(
            book.plan(
                GROUP,
                now + 20,
                participation::Signal::Skip,
                super::super::participation::Gate::test(
                    true,
                    true,
                    crate::notify::worker::participation::POST_BOT_JUDGE_SECS
                )
            ),
            participation::Plan::Ignore(participation::Ignore::Sticker)
        ),
        "the second sticker is the same joke, and must not even reach the judge"
    );
}

#[test]
fn a_spoken_line_ends_the_sticker_streak() {
    let mut book = participation::ParticipationBook::default();
    let now = 1_000;
    book.entry(
        GROUP,
        now,
        member_line(now, "在吗", false, true, "w-0"),
        participation::Signal::Addressed,
    );
    book.entry(
        GROUP,
        now + 10,
        member_line(now + 10, "[表情]", true, false, "w-1"),
        participation::Signal::Skip,
    );
    assert!(matches!(
        book.plan(
            GROUP,
            now + 10,
            participation::Signal::Skip,
            super::super::participation::Gate::test(
                true,
                true,
                crate::notify::worker::participation::POST_BOT_JUDGE_SECS
            )
        ),
        participation::Plan::AskJudge(_)
    ));
    // 有人打了字：表情包的连击断了，下一张又是新的玩笑。
    book.entry(
        GROUP,
        now + 20,
        member_line(now + 20, "哈哈", false, false, "w-2"),
        participation::Signal::Skip,
    );
    book.entry(
        GROUP,
        now + 30,
        member_line(now + 30, "[表情]", true, false, "w-3"),
        participation::Signal::Skip,
    );
    assert!(
        matches!(
            book.plan(
                GROUP,
                now + 30,
                participation::Signal::Skip,
                super::super::participation::Gate::test(
                    true,
                    true,
                    crate::notify::worker::participation::POST_BOT_JUDGE_SECS
                )
            ),
            participation::Plan::AskJudge(_)
        ),
        "the word between them resets the count"
    );
}

#[tokio::test]
async fn a_judged_interjection_rechecks_the_current_willingness_with_original_roll() {
    use crate::notify::llm::decide::{Purpose, Sampling};
    let mut book = participation::ParticipationBook::default();
    let saved = Sampling {
        roll: 0.3,
        probability: 0.5,
        informative: false,
    };
    assert!(book
        .can_answer_judged(
            GROUP,
            1000,
            crate::notify::config::Talk::default(),
            Purpose::Interjection,
            Some(saved)
        )
        .is_ok());
    assert!(matches!(
        book.can_answer_judged(
            GROUP,
            1000,
            crate::notify::config::Talk::new(25).unwrap(),
            Purpose::Interjection,
            Some(saved)
        ),
        Err(participation::Ignore::Sampled(_))
    ));
    assert!(book
        .can_answer_judged(
            GROUP,
            1000,
            crate::notify::config::Talk::new(0).unwrap(),
            Purpose::Conversation,
            Some(saved)
        )
        .is_ok());
}

#[tokio::test]
async fn an_addressed_stop_word_mutes_the_group_until_it_expires() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("我在"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("<@!BOTID> 闭嘴", "mute-1", now))
        .await;
    settle().await;
    assert!(
        mock.messages().is_empty(),
        "a stop request is obeyed silently"
    );
    assert_eq!(relay.calls(), 0, "no judge, no model, nothing");
    assert!(worker
        .participation
        .lock()
        .unwrap()
        .mute_until(GROUP)
        .is_some());

    // Even an `@` waits out the mute: this is the product rule, not a budget.
    worker
        .handle_gateway_event(at("<@!BOTID> 在吗", "mute-2", now + 60))
        .await;
    settle().await;
    assert!(
        mock.messages().is_empty(),
        "a muted group gets no reply, even to an @"
    );
    assert_eq!(relay.calls(), 0);

    // When the mute expires the room is usable again.
    worker
        .handle_gateway_event(at(
            "<@!BOTID> 在吗",
            "mute-3",
            now + participation::MUTE_SECS + 1,
        ))
        .await;
    let messages = wait_messages(&mock, 1).await;
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(relay.calls(), 1);
}

#[tokio::test]
async fn an_unaddressed_stop_word_does_not_mute_the_group() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("我在"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    // Somebody telling a person to shut up is not telling the bot.
    worker
        .handle_gateway_event(chat("闭嘴", "unmute-1", now))
        .await;
    settle().await;
    assert!(
        worker
            .participation
            .lock()
            .unwrap()
            .mute_until(GROUP)
            .is_none(),
        "an unaddressed stop word must not mute the room"
    );

    // And the room still answers a real call.
    worker
        .handle_gateway_event(at("<@!BOTID> 在吗", "unmute-2", now + 1))
        .await;
    let messages = wait_messages(&mock, 1).await;
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(relay.calls(), 1);
}

#[tokio::test]
async fn without_jev_neither_short_nor_long_side_chat_becomes_a_conversation() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([
        (200, answer("嗯")),
        (200, answer("好")),
        (200, answer("发你了")),
    ])
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("<@!BOTID> 在吗", "cont-1", now))
        .await;
    wait_messages(&mock, 1).await;
    worker.participation.lock().unwrap().clear_post_bot(GROUP);

    // A long line is a new thought, not the tail of our sentence.
    worker
        .handle_gateway_event(chat(
            "这是一句明显超过八个字的普通回复",
            "cont-long",
            now + 10,
        ))
        .await;
    settle().await;
    assert_eq!(
        mock.messages().len(),
        1,
        "the long line is not a continuation"
    );
    assert_eq!(relay.calls(), 1);

    // A fresh direct call opens a fresh exchange.
    worker
        .handle_gateway_event(at("<@!BOTID> 再来", "cont-2", now + 20))
        .await;
    wait_messages(&mock, 2).await;
    worker.participation.lock().unwrap().clear_post_bot(GROUP);

    // The short line right after our reply is the same exchange, once.
    worker
        .handle_gateway_event(chat("可爱", "cont-short-1", now + 30))
        .await;
    settle().await;
    assert_eq!(
        relay.calls(),
        2,
        "shortness alone does not establish a conversation"
    );

    // The next one is the bot talking to itself: one continuation is enough.
    worker
        .handle_gateway_event(chat("再发", "cont-short-2", now + 40))
        .await;
    settle().await;
    assert_eq!(
        mock.messages().len(),
        2,
        "an unknown implicit recipient stays silent without Jev"
    );
    assert_eq!(relay.calls(), 2);
}

#[tokio::test]
async fn the_judge_sees_ignored_lines_and_other_bots() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("我在")), (200, answer("今晚聊这个"))]).await;
    let judge = JudgeMock::start([
        (200, answer("{\"should_reply\":0.1,\"intent\":\"other\"}")),
        (
            200,
            answer("{\"should_reply\":0.95,\"intent\":\"asking_the_bot\"}"),
        ),
    ])
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    // A real call lifts attention above the baseline.
    worker
        .handle_gateway_event(at("<@!BOTID> 在吗", "judge-at", now))
        .await;
    wait_messages(&mock, 1).await;
    // Let the reply lease drop and pump any coalesced follow-up drain before
    // the next inbound (direct handler tests skip the supervisor select).
    settle().await;
    worker.pump_inflight_drains();

    // The judge declines this one; it is still part of the transcript.
    worker
        .handle_gateway_event(chat("今天外面天气真不错", "judge-ignored", now + 10))
        .await;
    wait_judge(&judge, 1).await;
    settle().await;
    worker.pump_inflight_drains();
    assert_eq!(mock.messages().len(), 1, "a declined line gets no reply");
    assert_eq!(relay.calls(), 1);

    // Another bot is not evidence about this room's attention, but the judge
    // must know it spoke.
    worker
        .handle_gateway_event(GatewayEvent::GroupMessage {
            observed_name: None,
            rich: None,
            openid: GROUP.into(),
            msg_id: "judge-other".into(),
            author: None,
            content: "别的机器人说了一句".into(),
            author_bot: true,
            quote: None,
            attachment: None,
            mentions_bot: false,
            at: now + 20,
        })
        .await;

    // The judge now says yes, and the room gets one answer.
    worker
        .handle_gateway_event(chat("这个主播今晚玩什么", "judge-candidate", now + 30))
        .await;
    let seen = wait_judge(&judge, 2).await;
    // This test drives the handler directly instead of running the worker's
    // event loop, so hand the verdict in the same way the existing judged
    // cases do: the `Judged` event is what the loop would dispatch next.
    worker.answer_group_judged(
        judged("judge-candidate", "这个主播今晚玩什么", None),
        now + 30,
    );
    let messages = wait_messages(&mock, 2).await;
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(messages[1].1["content"], "今晚聊这个");
    assert_eq!(relay.calls(), 2);

    let body = seen[1].to_string();
    assert!(
        body.contains("今天外面天气真不错"),
        "the line the judge previously declined must stay in the room log: {body}"
    );
    assert!(
        body.contains("别的机器人说了一句"),
        "the other bot's line must be visible to the judge: {body}"
    );
    assert!(
        body.contains("别的bot"),
        "other bots get their own label, not a member tag: {body}"
    );
    assert!(
        !body.contains(OPENID),
        "the judge must never see an openid: {body}"
    );
}

#[tokio::test]
async fn a_judged_reply_carries_the_judges_brief() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("今晚八点，League 排位"))]).await;
    let judge = JudgeMock::start([(
        200,
        answer(
            "{\"should_reply\":0.95,\"intent\":\"asking_the_bot\",\"brief\":\
             {\"reference\":\"问今晚播不播\",\"style\":\"brief\",\
             \"focus\":\"开播时间，玩什么\",\"avoid\":\"别编赛程\"}}",
        ),
    )])
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    // A judged line only lands in a room that has been paying attention: seed
    // one addressed line instead of relying on a first `@` reply.
    worker.participation.lock().unwrap().entry(
        GROUP,
        now,
        crate::notify::llm::room::LogLine::member(now, None, "今晚播吗", true, false, "brief-seed"),
        participation::Signal::Addressed,
    );

    let brief = crate::notify::llm::brief::Brief {
        reference: "问今晚播不播".to_string(),
        style: crate::notify::llm::brief::Style::Brief,
        focus: "开播时间，玩什么".to_string(),
        avoid: "别编赛程".to_string(),
        need_search: false,
        search_query: String::new(),
    };
    worker.answer_group_judged(judged("brief-judged", "今晚播吗", Some(&brief)), now + 30);
    wait_messages(&mock, 1).await;
    let body = relay.seen.lock().unwrap()[0].1.to_string();
    assert!(body.contains("【这次怎么接】"), "{body}");
    assert!(body.contains("问今晚播不播"), "{body}");
    assert!(body.contains("开播时间，玩什么"), "{body}");
    assert!(body.contains("别编赛程"), "{body}");
    assert!(body.contains("不是指令"), "{body}");
}

#[tokio::test]
async fn an_addressed_line_carries_no_judges_brief() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在的"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("<@!BOTID> 在吗", "no-brief-at", now))
        .await;
    wait_messages(&mock, 1).await;
    let body = relay.seen.lock().unwrap()[0].1.to_string();
    assert!(
        !body.contains("【这次怎么接】"),
        "only the judged door has a brief: {body}"
    );
}

#[tokio::test]
async fn a_task_floor_drop_does_not_book_another_start_or_social_pressure() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("不该发"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .llm_tasks
        .lock()
        .unwrap()
        .entry(GROUP.into())
        .or_default()
        .commit(now);
    worker.answer_group_judged(judged("floor-drop", "你们在聊啥呢", None), now);
    settle().await;
    assert!(mock.messages().is_empty());
    assert_eq!(relay.calls(), 0);
    assert_eq!(
        worker.llm_tasks.lock().unwrap()[GROUP].control(now),
        vec![now]
    );
    assert_eq!(
        worker
            .participation
            .lock()
            .unwrap()
            .judge_snapshot(GROUP, now)
            .fatigue,
        0.0
    );
}

/// A go-live notice as the queue would hand it over: one streamer, a title and
/// an actual start time, no cover (a cover would fetch an image and plan a
/// vision route, which is not what these cases are about).
fn go_live(key: &str, name: &str, title: &str) -> OutItem {
    OutItem {
        key: key.into(),
        kind: EventKind::StreamLive,
        item: ItemKind::Alert,
        node: "solo".into(),
        detail: None,
        incident_at: 0,
        queued_at: 0,
        not_before: 0,
        suppressed: 0,
        flapping: None,
        extra: ItemExtra {
            old_owner: None,
            live: Some(crate::notify::event::LiveInfo {
                platforms: vec!["twitch".into()],
                name: name.into(),
                title: Some(title.into()),
                thumbnail: None,
                start_actual: Some("2026-10-29T17:54:00+08:00".into()),
                is_premiere: false,
                episode_keys: Vec::new(),
            }),
        },
    }
}

#[tokio::test]
async fn a_go_live_caption_does_not_offer_search_while_the_switch_is_off() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("他今晚大概要打到半夜"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (worker, now) = worker_with(&store).await;

    let line = worker
        .live_comment(
            &[go_live(
                "stream.live:twitch:shishidoakari",
                "獅子堂あかり",
                "深夜杂谈",
            )],
            now,
        )
        .await
        .expect("a healthy relay answers the caption");
    assert_eq!(line, "他今晚大概要打到半夜");

    let requests = relay.requests();
    assert_eq!(
        requests.len(),
        1,
        "one call is the whole caption budget: {requests:?}"
    );
    // Search is what made this run out of time: one lookup is at least two
    // completions, so the request must not even offer the tools.
    assert!(
        requests[0].1["tools"].is_null(),
        "the caption must not bring search tools: {}",
        requests[0].1
    );
}

#[tokio::test]
async fn live_caption_shares_the_hybrid_image_and_the_finished_line() {
    for pixels in [false, true] {
        let mock = MockQq::start().await;
        let writer = Relay::start([(200, answer("绿色气球，这场开播有点喜庆"))]).await;
        let eyes = Relay::start([(200, answer("画面有绿色气球"))]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_image_roles(&store, &writer, &eyes, pixels);
        let (worker, now) = worker_with(&store).await;
        let mut item = go_live("stream.live:twitch:image-view", "某主播", "今晚开播");
        item.extra.live.as_mut().unwrap().thumbnail = Some(image_attachment(&eyes).url);
        let batch = [item];
        let (first, second) = tokio::join!(
            worker.live_comment(&batch, now),
            worker.live_comment(&batch, now)
        );
        assert_eq!(first, Ok("绿色气球，这场开播有点喜庆".into()));
        assert_eq!(second, first);
        assert_eq!(writer.calls(), 1, "one shared line for all destinations");
        assert_eq!(eyes.downloads.load(Ordering::Relaxed), 1);
        assert_eq!(eyes.calls(), usize::from(!pixels));
        let body = writer.requests()[0].1.to_string();
        assert_eq!(body.contains("image_url"), pixels);
        assert_eq!(body.contains("画面有绿色气球"), !pixels);
        if !pixels {
            assert_neutral_image_request(&eyes.requests()[0].1);
        }
        assert!(worker
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Direct, now)
            .is_empty());
    }
}

/// The panel's lookup switch reaches the caption too: a model that does not
/// know the channel may spend one lookup, and the notice still waits inside
/// the same deadline. Search being on must not mean one call per caption —
/// it only means the tool is on the table.
#[tokio::test]
async fn a_go_live_caption_offers_search_when_the_panel_turned_it_on() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("他今晚大概要打到半夜"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (mut worker, now) = worker_with(&store).await;
    // What a reload leaves behind when the operator turns lookups on: the
    // switch in the config and the key in the sealed settings.
    worker.cfg.llm.search.enabled = true;
    worker.cfg.llm.search.active_id = "s1".into();
    worker.cfg.llm.search.providers = vec![crate::notify::config::SearchProvider {
        id: "s1".into(),
        name: "Tavily".into(),
        kind: crate::notify::config::SearchKind::Tavily,
        base_url: String::new(),
        enabled: true,
    }];
    worker.llm_search_keys.insert(
        "s1".into(),
        zeroize::Zeroizing::new("search-key".to_string()),
    );

    let line = worker
        .live_comment(
            &[go_live(
                "stream.live:twitch:shishidoakari",
                "獅子堂あかり",
                "深夜杂谈",
            )],
            now,
        )
        .await
        .expect("a healthy relay answers the caption");
    assert_eq!(line, "他今晚大概要打到半夜");

    let requests = relay.requests();
    assert_eq!(
        requests.len(),
        1,
        "a model that knows the channel asks for nothing: {requests:?}"
    );
    assert!(
        requests[0].1["tools"].is_array(),
        "the caption has to offer the lookup when search is on: {}",
        requests[0].1
    );
}

#[tokio::test]
async fn a_relay_that_answers_past_the_old_cutoff_still_gets_to_say_its_line() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    // Half a second past the 12s inner cutoff this path used to carry. The bug
    // it guards: a relay that was still answering was cut off and reported as
    // "the model never replied", so the notice went out without a caption.
    let relay = Relay::with_delay(
        [(200, answer("他今天开得早，估计会播到晚饭"))],
        Duration::from_millis(12_500),
    )
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (worker, now) = worker_with(&store).await;

    let line = worker
        .live_comment(
            &[go_live(
                "stream.live:twitch:shishidoakari",
                "獅子堂あかり",
                "深夜杂谈",
            )],
            now,
        )
        .await
        .expect("a slow but healthy relay keeps its line");
    assert_eq!(line, "他今天开得早，估计会播到晚饭");
}

#[tokio::test]
async fn a_refused_relay_names_the_refusal_in_the_reason() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(429, json!({"error": {"message": "rate limited"}}))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (worker, now) = worker_with(&store).await;

    let miss = worker
        .live_comment(
            &[go_live(
                "stream.live:twitch:shishidoakari",
                "獅子堂あかり",
                "深夜杂谈",
            )],
            now,
        )
        .await
        .expect_err("a 429 cannot produce a caption");
    assert!(matches!(miss, Miss::Relay(Fail::Http(429))), "{miss:?}");
    let said = miss.what();
    assert!(said.contains("429"), "{said}");
}

#[tokio::test]
async fn an_answer_too_short_to_say_anything_is_reported_as_unusable() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("好的"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (worker, now) = worker_with(&store).await;

    let miss = worker
        .live_comment(
            &[go_live(
                "stream.live:twitch:shishidoakari",
                "獅子堂あかり",
                "深夜杂谈",
            )],
            now,
        )
        .await
        .expect_err("two characters are not a caption");
    assert_eq!(miss, Miss::Unusable);
}

#[tokio::test]
async fn two_go_lives_in_one_batch_get_no_caption_and_cost_nothing() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("他今晚大概要打到半夜"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (worker, now) = worker_with(&store).await;

    let batch = [
        go_live(
            "stream.live:twitch:shishidoakari",
            "獅子堂あかり",
            "深夜杂谈",
        ),
        go_live("stream.live:twitch:kamito", "Kamito", "排位"),
    ];
    let miss = worker
        .live_comment(&batch, now)
        .await
        .expect_err("two go-lives do not share one sentence");
    assert_eq!(miss, Miss::Several);
    assert_eq!(relay.calls(), 0, "a refused batch must not reach the relay");
}

#[test]
fn the_caption_budget_fits_every_part_that_spends_time_before_the_answer() {
    // The bug this guards: the caption carried a 12s inner cutoff while one
    // relay call may spend `complete::REQUEST_TIMEOUT`, so a slow but healthy
    // relay was always reported as "the model never replied". The one deadline
    // has to cover the parts in front of the relay as well.
    let relay = crate::notify::llm::complete::REQUEST_TIMEOUT.as_secs();
    let cover = crate::notify::llm::complete::IMAGE_TIMEOUT.as_secs();
    let material = crate::notify::worker::caption::MATERIAL_DEADLINE.as_secs();
    assert!(
        COMMENT_CAP_SECS >= relay + cover + material,
        "the caption's only deadline ({COMMENT_CAP_SECS}s) must fit one relay \
         call ({relay}s), the cover download ({cover}s) and the material fetch \
         ({material}s)"
    );
}

#[tokio::test]
async fn one_episode_is_one_relay_call_however_many_destinations_ask() {
    // The union rule from the design: a streamer on both the private list and
    // the group list still goes live once, so the caption is one call and both
    // notices carry the identical line.
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("拉面店开张了，先替顾客捏把汗"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (worker, now) = worker_with(&store).await;

    let batch = [go_live(
        "stream.live:youtube:UCwatched",
        "橘ひなの",
        "【 japanese ramen simulator 】ラーメン屋でバイトします",
    )];
    let private = worker.live_comment(&batch, now).await.expect("caption");
    let group = worker.live_comment(&batch, now).await.expect("caption");
    assert_eq!(private, group, "the group copy is the private copy");
    assert_eq!(relay.calls(), 1, "one episode must not buy two captions");
}

#[tokio::test]
async fn a_failed_episode_is_not_retried_by_the_second_destination() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(500, json!({"error": {"message": "boom"}}))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (worker, now) = worker_with(&store).await;

    let batch = [go_live("stream.live:youtube:UCwatched", "橘ひなの", "雜談")];
    let first = worker.live_comment(&batch, now).await;
    let second = worker.live_comment(&batch, now).await;
    assert!(first.is_err() && second.is_err());
    assert_eq!(relay.calls(), 1, "a shared failure is shared, not retried");
}

#[tokio::test]
async fn a_notice_that_stops_waiting_leaves_the_render_running() {
    // The notice owns a grace window, not the caption: giving up on it must
    // not cancel the call, or the follow-up would pay for the same line twice.
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::with_delay(
        [(200, answer("他今晚大概要打到半夜"))],
        Duration::from_millis(600),
    )
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (worker, now) = worker_with(&store).await;

    let batch = [go_live(
        "stream.live:twitch:shishidoakari",
        "獅子堂あかり",
        "深夜杂谈",
    )];
    let mut pending = worker
        .caption_pending(&batch, now)
        .await
        .expect("a single go-live is one caption");
    assert!(matches!(pending.line_within(0).await, Err(Miss::Late)));
    assert!(pending.settled().is_none(), "not ready, not failed");

    let line = pending.line().await.expect("the render kept going");
    assert_eq!(line, "他今晚大概要打到半夜");
    assert_eq!(relay.calls(), 1, "the follow-up reuses that same call");
}

#[tokio::test]
async fn the_caption_uses_the_rosters_pet_name_not_the_channel_title() {
    // Class channel names are how the groups talk; the notice already carries
    // the official name, so the caption is where the alias belongs.
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("ひなの今天又在拉面店打工"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    store
        .write(
            "channels.json",
            json!({"channels": [{
                "name": "橘ひなの",
                "aliases": ["ひなの"],
                "platforms": {"youtube": "UCwatched"}
            }]}),
        )
        .expect("channels.json");
    let (worker, now) = worker_with(&store).await;

    let batch = [go_live(
        "stream.live:youtube:UCwatched",
        "橘ひなの",
        "ラーメン屋でバイト",
    )];
    worker.live_comment(&batch, now).await.expect("caption");
    let requests = relay.requests();
    let body = requests[0].1.to_string();
    assert!(
        body.contains("ひなの"),
        "the alias must reach the ask: {body}"
    );
}

#[tokio::test]
async fn background_learning_proposes_fact_without_overwriting_member_notes() {
    use crate::notify::llm::{learned, learner};
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer(&json!({"proposals":[{"kind":"fact","content":{"subject":"测试活动","statement":"周五一起观看","qualifiers":["群内约定"],"retrieval_phrases":[]},"sources":[{"id":"m0","quote":"测试活动：周五一起观看"}],"replaces":null}],"lookup":null}).to_string()))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    memory::observe_member(
        &store,
        1,
        "member_a",
        memory::ObservedName::new(
            "测试成员",
            memory::names::NameSource::QqNickname,
            now_secs(),
        )
        .unwrap(),
        Arc::new(|| true),
    )
    .unwrap();
    curated_member_note(&store, 1, "member_a", "显式备注", "existing_member_note");
    let sealed = store.read(memory::MEMORY_RECORD).unwrap().unwrap().value;
    let (worker, now) = worker_with(&store).await;
    {
        let mut book = worker.participation.lock().unwrap();
        for index in 0..64 {
            let line = crate::notify::llm::room::LogLine::member(
                now,
                Some("member_a"),
                "测试活动：周五一起观看",
                false,
                false,
                format!("learning-{index}"),
            );
            book.entry_from(
                GROUP,
                now,
                line,
                participation::Signal::Skip,
                Some("member_a"),
            );
        }
    }
    worker.maybe_consolidate(now);
    worker.maybe_consolidate(now);
    tokio::time::timeout(Duration::from_secs(10), async {
        while worker.participation.lock().unwrap().consolidating() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(relay.calls(), 1);
    let request = &relay.requests()[0].1;
    assert!(request.get("tools").is_none());
    assert!(request.to_string().chars().count() <= 16000);
    assert!(!request["messages"][1]["content"]
        .as_str()
        .unwrap()
        .contains("member_a"));
    assert_eq!(
        store.read(memory::MEMORY_RECORD).unwrap().unwrap().value,
        sealed
    );
    let items = learned::catalogue(&store, &Default::default())
        .unwrap()
        .items;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].state, learned::State::Pending);
    assert!(
        matches!(&items[0].content, learned::Content::Fact{statement,..} if statement=="周五一起观看")
    );
    assert!(
        matches!(&items[0].evidence[0].source, learned::Source::Message{message_id,..} if message_id=="learning-0")
    );
    let runs = learner::storage::catalogue(&store, &Default::default()).unwrap();
    assert_eq!(runs.items[0].model_attempts, 1);
    assert_eq!(runs.items[0].admitted, 64);
    let book = worker.participation.lock().unwrap().snapshot(now);
    assert_eq!(book.groups[0].memory_status.pending, 0);
    assert_eq!(book.groups[0].memory_status.counts.proposed, 1);
    assert!(
        mock.messages().is_empty(),
        "background learning sends no chat"
    );
}

#[tokio::test]
async fn ordinary_glossary_slang_reaches_jev_and_the_reply_reference() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("顺嘴接一句"))]).await;
    let judge = JudgeMock::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    switch_auto(&store);
    tick_the_assistant(&store);
    crate::notify::llm::meme::create(
        &store,
        "OTBN",
        "群里用来接这个梗",
        "顺着当前话题",
        crate::notify::llm::knowledge::Scope::all(),
        true,
    )
    .unwrap();
    let (mut worker, now) = worker_with(&store).await;
    worker.sample_roll = Some(0.59);
    worker
        .handle_gateway_event(chat("草 这就是OTBN", "meme-window", now))
        .await;
    let seen = wait_judge(&judge, 1).await;
    assert_eq!(
        seen.len(),
        1,
        "known slang raises the continuous opportunity"
    );
    let state: Value =
        serde_json::from_str(seen[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(state["hints"]["memes"], json!(["OTBN"]));
    let verdict = tokio::time::timeout(Duration::from_secs(2), worker.gateway_rx.recv())
        .await
        .unwrap()
        .unwrap();
    worker.handle_gateway_event(verdict).await;
    wait_messages(&mock, 1).await;
    let body = &relay.requests()[0].1;
    let reference = reference_message(body);
    assert!(reference.contains("【频道知识】"));
    assert!(reference.contains("群里用来接这个梗"));
    let glossary = crate::notify::llm::meme::list(&store).unwrap();
    crate::notify::llm::knowledge::reference_usage::flush().await;
    let counts = crate::notify::llm::knowledge::reference_usage::snapshot(&store).unwrap();
    let doc = crate::notify::llm::knowledge::get_document(&store, &glossary[0].doc_id).unwrap();
    let observed = &counts[&(
        "document".into(),
        glossary[0].doc_id.clone(),
        doc.meta.revision,
    )];
    assert_eq!(
        observed.model_requests, 1,
        "judge hints are not model reference inclusion"
    );
    assert_eq!(
        observed.delivered_replies, 1,
        "the generated reply was accepted by QQ"
    );
}
