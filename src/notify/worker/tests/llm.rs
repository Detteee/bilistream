//! The group assistant's seams in the worker: which @ reaches the relay, how
//! often, and what the group sees when the relay does not answer.
//!
//! Every case here goes through the real `handle_gateway_event` path and the
//! real loopback QQ mock, so a reply that lands in `mock.messages()` has passed
//! through `reply_passive` and the passive-send contract.

use super::*;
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
use std::sync::{Arc, Mutex};
use std::time::Duration;

const GROUP: &str = "G1A2B3C4D5E6F708192A3B4C5D6E7F80";

/// One scripted relay answer, consumed in order by the mock.
type Step = (u16, Value);

type RelayState = (
    Arc<Mutex<Vec<(String, Value)>>>,
    Arc<Mutex<VecDeque<Step>>>,
    Duration,
    Arc<Mutex<Vec<String>>>,
);

/// A loopback stand-in for an OpenAI-compatible relay. Records every request
/// so a test can prove a case never reached it, and answers from a script.
struct Relay {
    base: String,
    seen: Arc<Mutex<Vec<(String, Value)>>>,
    moved: Arc<Mutex<Vec<String>>>,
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
        let state: RelayState = (
            Arc::clone(&seen),
            Arc::new(Mutex::new(steps.into_iter().collect())),
            delay,
            Arc::clone(&moved),
        );
        let app = Router::new()
            .route("/chat/completions", post(any))
            .route("/moved/chat/completions", post(record_moved))
            .route("/redirect", axum::routing::get(redirect))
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
}

async fn any(
    State((seen, queue, delay, _moved)): State<RelayState>,
    uri: Uri,
    body: Bytes,
) -> Response {
    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    seen.lock().unwrap().push((uri.path().to_string(), value));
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

async fn record_moved(State((_, _, _, moved)): State<RelayState>, uri: Uri) -> Response {
    moved.lock().unwrap().push(uri.path().to_string());
    axum::Json(answer("转过去了")).into_response()
}

fn answer(text: &str) -> Value {
    json!({"choices": [{"message": {"content": text}}]})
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
    let (mut cfg, revision) = store::load_config(store).unwrap();
    cfg.llm.enabled = enabled;
    // Distillation would add a background relay call and blur the counts.
    cfg.llm.episodic = false;
    cfg.llm.model = "m-1".into();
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

/// Give a spawned job time to finish before asserting it stayed silent.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(150)).await;
}

/// A C2C message from the bound admin — the private-chat door into the worker.
fn private(content: &str, msg_id: &str, now: u64) -> GatewayEvent {
    GatewayEvent::C2c {
        openid: OPENID.into(),
        msg_id: msg_id.into(),
        content: content.into(),
        attachment: None,
        at: now,
    }
}

fn at(content: &str, msg_id: &str, now: u64) -> GatewayEvent {
    GatewayEvent::GroupAt {
        openid: GROUP.into(),
        msg_id: msg_id.into(),
        author: None,
        content: content.into(),
        attachment: None,
        at: now,
    }
}

async fn worker_with(store: &Arc<Store>) -> (Worker, u64) {
    let mut worker = ready_worker(store, "solo").await;
    let now = now_secs();
    worker.apply_digest(&single_node(), false, now);
    (worker, now)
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
    // A successful reply is the only thing that writes the short-term ring.
    assert_eq!(
        worker
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Group(1), now),
        vec![("在吗".to_string(), "在的".to_string())]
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
    assert!(worker.llm_queries.is_empty(), "and none of the assistant's");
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
        worker.llm_queries.is_empty(),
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
    assert!(worker.llm_queries.is_empty());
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
    let routes = crate::notify::llm::plan_routes(&worker.cfg.llm, &worker.llm_providers, true);
    assert_eq!(routes.len(), 1);
    assert!(
        !routes[0].model.vision,
        "the plan says this route cannot see"
    );

    worker
        .handle_gateway_event(GatewayEvent::GroupAt {
            openid: GROUP.into(),
            msg_id: "g-img-1".into(),
            author: None,
            content: "这图啥意思".into(),
            attachment: Some(gateway::Attachment {
                content_type: "image/png".into(),
                url: "https://multimedia.nt.qq.com.cn/a.png?rkey=x".into(),
                asr: None,
            }),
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
            openid: GROUP.into(),
            msg_id: "g-voice-1".into(),
            author: None,
            content: "".into(),
            attachment: Some(gateway::Attachment {
                content_type: "voice".into(),
                url: "https://multimedia.nt.qq.com.cn/v.silk?rkey=x".into(),
                asr: Some("今晚播什么".into()),
            }),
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
            openid: GROUP.into(),
            msg_id: "g-voice-2".into(),
            author: None,
            content: "".into(),
            attachment: Some(gateway::Attachment {
                content_type: "voice".into(),
                url: "https://multimedia.nt.qq.com.cn/v2.silk?rkey=y".into(),
                asr: None,
            }),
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
async fn two_groups_never_see_each_others_memory() {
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

    // The same keyword, distilled separately in each group.
    memory::save_episodes(
        &store,
        &[
            memory::Episode {
                local_id: 1,
                text: "落日飞车\n一号群聊过的事".to_string(),
                at: 100,
            },
            memory::Episode {
                local_id: 2,
                text: "落日飞车\n二号群聊过的事".to_string(),
                at: 200,
            },
        ],
    )
    .unwrap();

    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(GatewayEvent::GroupAt {
            openid: OTHER.into(),
            msg_id: "g-two-1".into(),
            author: None,
            content: "<@!BOTID> 落日飞车怎么样".into(),
            attachment: None,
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

    // The short-term ring follows the same boundary.
    let memory = worker.llm_memory.lock().unwrap();
    assert_eq!(memory.turns(memory::Scope::Group(2), now).len(), 1);
    assert!(
        memory.turns(memory::Scope::Group(1), now).is_empty(),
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
    assert_eq!(
        worker
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Direct, now),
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

/// Private chat builds no episodes: what the admin says one-to-one is not
/// material for a group's memory.
#[tokio::test]
async fn private_chat_never_distils_an_episode() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在的"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    // Distillation on: a group turn would make a second relay call from it.
    let (mut cfg, revision) = store::load_config(&store).unwrap();
    cfg.llm.episodic = true;
    store::save_config(&store, &cfg, revision).unwrap();
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(private("在吗", "c-e-1", now))
        .await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    settle().await;
    assert_eq!(relay.calls(), 1, "私聊不触发蒸馏");
    assert!(
        memory::load_episodes(&store).unwrap().is_empty(),
        "私聊不写情景记忆"
    );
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
    worker.answer_private_chat(OPENID, "c-seq-1", "在吗", None, now);
    let messages = wait_messages(&mock, 1).await;
    assert_eq!(messages.len(), 1, "{messages:?}");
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
        openid: GROUP.into(),
        msg_id: msg_id.into(),
        author: None,
        content: content.into(),
        author_bot: false,
        reply_id: None,
        attachment: None,
        mentions_bot,
        at,
    }
}

/// A routine message from the widened range: no `@` anywhere near it.
fn chat(content: &str, msg_id: &str, at: u64) -> GatewayEvent {
    GatewayEvent::GroupMessage {
        openid: GROUP.into(),
        msg_id: msg_id.into(),
        author: None,
        content: content.into(),
        author_bot: false,
        reply_id: None,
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
        .handle_gateway_event(chat("大肥鱼 今天播到几点", "g-auto-2", now))
        .await;
    settle().await;
    assert!(mock.messages().is_empty(), "开关没开，群里不该出现任何字");
    assert_eq!(relay.calls(), 0);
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
            openid: GROUP.into(),
            msg_id: "g-auto-3".into(),
            author: None,
            content: "大肥鱼 今天播到几点".into(),
            author_bot: true,
            reply_id: None,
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

#[tokio::test]
async fn a_quote_of_our_own_reply_is_a_second_way_in() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在的")), (200, answer("这个是片头曲"))]).await;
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
    // The mock stamps every accepted send with id `msg-1`; a message quoting it
    // is a reply to us without an `@`.
    worker
        .handle_gateway_event(GatewayEvent::GroupMessage {
            openid: GROUP.into(),
            msg_id: "g-quote-2".into(),
            author: None,
            content: "这句是啥意思".into(),
            author_bot: false,
            reply_id: Some("msg-1".into()),
            attachment: None,
            mentions_bot: false,
            at: now + 1,
        })
        .await;
    let messages = wait_messages(&mock, 2).await;
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(messages[1].1["msg_id"], "g-quote-2");
    assert_eq!(relay.calls(), 2);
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
        .handle_gateway_event(GatewayEvent::GroupMessage {
            openid: GROUP.into(),
            msg_id: "g-quote-3".into(),
            author: None,
            content: "同意楼上".into(),
            author_bot: false,
            reply_id: Some("someone-else".into()),
            attachment: None,
            mentions_bot: false,
            at: now,
        })
        .await;
    settle().await;
    assert!(mock.messages().is_empty());
    assert_eq!(relay.calls(), 0);
}

#[tokio::test]
async fn unasked_replies_cool_down() {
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
    settle().await;
    assert_eq!(mock.messages().len(), 1, "四十五秒内的第二句被限流");
    assert_eq!(relay.calls(), 1);
}

/// Member profiles ride the same boundary as episodes: the row distilled in a
/// group is the only one that group is offered, even for the same person.
#[tokio::test]
async fn a_member_profile_only_reaches_the_group_it_was_distilled_in() {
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

    // The same listener left a profile in both groups, at different times.
    memory::save_member(&store, 1, SPEAKER, "阿草", "一号群的他", 100).unwrap();
    memory::save_member(&store, 2, SPEAKER, "阿草", "二号群的他", 200).unwrap();

    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(GatewayEvent::GroupAt {
            openid: OTHER.into(),
            msg_id: "g-profile-1".into(),
            author: Some(SPEAKER.into()),
            content: "<@!BOTID> 在吗".into(),
            attachment: None,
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
    worker
        .handle_gateway_event(GatewayEvent::GroupAt {
            openid: OTHER.into(),
            msg_id: "g-profile-2".into(),
            author: Some("0A1B2C3D4E5F60718293A4B5C6D7E8F9".into()),
            content: "<@!BOTID> 在吗".into(),
            attachment: None,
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

/// 最小可用的 PNG 头：图库只嗅探格式，不解码像素。
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n-synthetic";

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
    assert_eq!(
        worker
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Group(1), now),
        vec![(
            "说点什么".to_string(),
            "今天也辛苦啦\n[[sticker:开心]]".to_string()
        )]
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
async fn a_line_right_after_our_own_is_answered_as_the_same_exchange() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("到十一点")), (200, answer("给了"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("<@!BOTID> 今天播到几点", "g-cont-1", now))
        .await;
    let messages = wait_messages(&mock, 1).await;
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert_eq!(relay.calls(), 1);

    // 十秒后一句「再发」：没有 @、没有名字、也没有话题词。它是接着我们那句
    // 说的，自动搭话开关关着也要接住——这正是群里「可爱」「再发」被无视的那次。
    worker
        .handle_gateway_event(chat("再发", "g-cont-2", now + 10))
        .await;
    let messages = wait_messages(&mock, 2).await;
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(messages[1].0, GROUP);
    assert_eq!(messages[1].1["msg_id"], "g-cont-2");
    assert_eq!(relay.calls(), 2, "接续的话要真的走一次模型");
}

#[tokio::test]
async fn a_judged_line_is_answered_through_the_same_door_as_an_at() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在聊今晚的台"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    // The judge said yes; from here the line is an ordinary answer, so it must
    // ride the same reply slot, budget and memory write as an `@`.
    worker.answer_group_judged(GROUP, "g-judged-1", "你们在聊啥呢", None, None, now);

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
    assert_eq!(
        worker
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Group(1), now),
        vec![("你们在聊啥呢".to_string(), "在聊今晚的台".to_string())]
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
    // rule only the dice have to follow.
    let mut heard = super::super::budget::Density::default();
    for at in [
        now.saturating_sub(10),
        now.saturating_sub(20),
        now.saturating_sub(30),
    ] {
        heard.note(at);
    }
    worker.density.insert(GROUP.to_string(), heard);

    worker.answer_group_judged(GROUP, "g-judged-3", "你们在聊啥呢", None, None, now);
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

    worker.answer_group_judged(GROUP, "g-judged-2", "你们在聊啥呢", None, None, now);
    settle().await;
    assert!(mock.messages().is_empty(), "no key, no relay, no reply");
}

/// A sticker: the platform sends gif/webp so it needs no caption.
fn sticker(msg_id: &str, at: u64) -> GatewayEvent {
    GatewayEvent::GroupMessage {
        openid: GROUP.into(),
        msg_id: msg_id.into(),
        author: None,
        content: "[表情]".into(),
        author_bot: false,
        reply_id: None,
        attachment: Some(crate::notify::qq::gateway::Attachment {
            content_type: "image/gif".into(),
            url: "https://example.invalid/sticker.gif".into(),
            asr: None,
        }),
        mentions_bot: false,
        at,
    }
}

#[tokio::test]
async fn a_run_of_stickers_gets_one_answer_not_three() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在")), (200, answer("这猫有点离谱"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    // The `@` opens the window; the stickers that follow are continuations, so
    // they would each be answered without the streak guard.
    worker
        .handle_gateway_event(at("<@!BOTID> 在吗", "s-0", now))
        .await;
    settle().await;
    worker.handle_gateway_event(sticker("s-1", now + 10)).await;
    settle().await;
    worker.handle_gateway_event(sticker("s-2", now + 20)).await;
    settle().await;

    assert_eq!(
        relay.calls(),
        2,
        "the @ and the first sticker answer; the second sticker is the same joke"
    );
}

#[tokio::test]
async fn a_spoken_line_ends_the_sticker_streak() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("在")), (200, answer("这猫有点离谱"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(at("<@!BOTID> 在吗", "w-0", now))
        .await;
    settle().await;
    worker.handle_gateway_event(sticker("w-1", now + 10)).await;
    settle().await;
    // Somebody typed a word: the streak is over, so the next sticker is a new
    // joke and deserves its own turn.
    worker
        .handle_gateway_event(chat("哈哈", "w-2", now + 20))
        .await;
    worker.handle_gateway_event(sticker("w-3", now + 30)).await;
    settle().await;

    // The `@`, the first sticker, and the sticker that follows the spoken line:
    // the word in between is what makes the third one a new joke.
    assert_eq!(relay.calls(), 3, "the word between them resets the count");
}

#[tokio::test]
async fn a_judged_line_stops_being_answered_after_two_in_a_row() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    let (mut worker, now) = worker_with(&store).await;

    // Two yeses in a row are a conversation; the third line with nobody
    // calling it by name is the loop this ceiling exists to stop.
    assert!(worker.judged_burst_allows(OPENID, now));
    worker.note_judged(OPENID, now);
    assert!(worker.judged_burst_allows(OPENID, now + 10));
    worker.note_judged(OPENID, now + 10);
    assert!(
        !worker.judged_burst_allows(OPENID, now + 20),
        "第三次不能再接，否则一次判定成功就会一直接下去"
    );

    // A direct call clears it: someone is talking to it again.
    worker.judged_burst.remove(OPENID);
    assert!(worker.judged_burst_allows(OPENID, now + 30));

    // And the window itself expires the burst even without a call.
    worker.note_judged(OPENID, now + 10);
    worker.note_judged(OPENID, now + 20);
    assert!(worker.judged_burst_allows(OPENID, now + 400));
}
