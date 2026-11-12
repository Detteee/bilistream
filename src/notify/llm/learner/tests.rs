use super::*;

use crate::notify::{
    config::{LlmModel, NotifyConfig, Provider},
    groups, store,
    test_support::TestStore,
};
use axum::{extract::State, response::IntoResponse, routing::post, Json, Router};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{
    atomic::{AtomicU32, Ordering},
    Mutex,
};

mod quality;
mod identity;
mod replay;
mod scene_quality;
mod json_response;
mod metadata_only;
mod context_packing;
mod debug_retention;
mod input_budget;
pub(super) mod input_coverage;

#[derive(Clone)]
struct RelayState {
    replies: Arc<Mutex<VecDeque<String>>>,
    seen: Arc<Mutex<Vec<Value>>>,
    queries: Arc<Mutex<Vec<Value>>>,
    paused: Arc<Mutex<Option<tokio::sync::oneshot::Receiver<()>>>>,
    failures: Arc<AtomicU32>,
}

struct Relay {
    base: String,
    state: RelayState,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Relay {
    async fn start(replies: Vec<Value>) -> Self {
        Self::start_with_failures(replies, 0).await
    }

    async fn start_with_failures(replies: Vec<Value>, failures: u32) -> Self {
        crate::install_crypto_provider();
        let state = RelayState {
            replies: Arc::new(Mutex::new(
                replies.into_iter().map(|reply| reply.to_string()).collect(),
            )),
            seen: Arc::new(Mutex::new(Vec::new())),
            queries: Arc::new(Mutex::new(Vec::new())),
            paused: Arc::new(Mutex::new(None)),
            failures: Arc::new(AtomicU32::new(failures)),
        };
        let app = Router::new().route("/chat/completions",post(|State(state):State<RelayState>,Json(body):Json<Value>|async move{
            state.seen.lock().unwrap().push(body);
            if state.failures.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                remaining.checked_sub(1)
            }).is_ok() {
                return (axum::http::StatusCode::SERVICE_UNAVAILABLE, Json(json!({"error":"synthetic relay failure"}))).into_response();
            }
            let text = state.replies.lock().unwrap().pop_front().expect("one actual authorized request");
            let paused = state.paused.lock().unwrap().take();
            if let Some(paused) = paused { let _ = paused.await; }
            Json(json!({"choices":[{"message":{"role":"assistant","content":text},"finish_reason":"stop"}],"usage":{"prompt_tokens":100,"completion_tokens":20,"total_tokens":120}})).into_response()
        }))
        .route("/search-first",post(|State(state):State<RelayState>,Json(body):Json<Value>|async move{
            state.queries.lock().unwrap().push(body);
            (axum::http::StatusCode::SERVICE_UNAVAILABLE,Json(json!({"error":"unavailable"})))
        }))
        .route("/search-second",post(|State(state):State<RelayState>,Json(body):Json<Value>|async move{
            state.queries.lock().unwrap().push(body);
            Json(json!({"results":[{"title":"testgame published version","content":"Published testgame weapon values are version-dependent.","url":"https://example.org/testgame-learning"}]}))
        })).with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { base, state, task }
    }

    fn routes(&self) -> Vec<Route> {
        self.routes_with_fallbacks(1)
    }

    fn routes_with_fallbacks(&self, count: usize) -> Vec<Route> {
        let model = LlmModel {
            id: "learner-test".into(),
            max_tokens: 2048,
            ..Default::default()
        };
        (0..count)
            .map(|index| {
                Route::new(
                    &Provider::default(),
                    store::LlmProvider::new(
                        &format!("p{}", index + 1),
                        &self.base,
                        "test-key",
                    ),
                    model.clone(),
                )
            })
            .collect()
    }

    fn search(&self) -> search::Search {
        search::Search::from_candidates(
            ["search-first", "search-second"]
                .into_iter()
                .map(|id| search::ReadyProvider {
                    id: id.into(),
                    kind: crate::notify::config::SearchKind::Tavily,
                    endpoint: format!("{}/{id}", self.base),
                    key: "test-key".to_string().into(),
                })
                .collect(),
            2,
        )
        .unwrap()
    }
}

fn setup() -> (TestStore, LlmConfig, memory_binding::MemoryBinding) {
    let temp = TestStore::new("learning-executor");
    let mut config = crate::test_support::config("learning-test", 1);
    config.cluster.enabled = false;
    temp.1
        .write("config.json", serde_json::to_value(config).unwrap())
        .unwrap();
    let mut notify = NotifyConfig {
        enabled: true,
        ..Default::default()
    };
    notify.qq.app_id = "123456789".into();
    notify.llm.enabled = true;
    notify.llm.learning.public_topics = vec!["testgame".into()];
    store::save_config(&temp.1, &notify, None).unwrap();
    groups::discovered(&temp.1, "private-platform-group", 1, "learning-test").unwrap();
    let roster = groups::load(&temp.1).unwrap();
    groups::save_changes(
        &temp.1,
        roster.revision,
        groups::RosterEdit {
            enabled: &[(1, true)],
            assistant: &[(1, true)],
            rename: None,
        },
        "learning-test",
        2,
    )
    .unwrap();
    let binding = memory_binding::snapshot(&temp.1, memory::Scope::Group(1), (0, 0, 0, 0)).unwrap();
    (temp, notify.llm, binding)
}

fn window(message: &str, seed: &str) -> memory::ConsolidationWindow {
    let at = crate::storage::now();
    let log = (0..20)
        .map(|index| {
            crate::notify::llm::room::LogLine::member(
                at,
                Some("private-platform-person"),
                message,
                false,
                false,
                format!("{seed}-{index}"),
            )
        })
        .collect();
    memory::ConsolidationWindow {
        now: at,
        log,
        speakers: BTreeMap::new(),
        captured: 20,
        received: 20,
        cursor: format!("{seed}-19"),
    }
}

fn change(text: &str, target: Option<&str>) -> Value {
    json!({"kind":"knowledge","topic":"testgame","predicate":"weapon_damage","text":text,
        "context":"赛季未定位","evidence_ids":["e1"],"target":target,"member":null,"uncertain":false,"expires_days":null})
}

fn response(text: &str, target: Option<&str>, span: &str) -> Value {
    json!({"changes":[],"public_claims":[{"subject":{"label":"testgame","category":"game"},"change":change(text,target),"support":[{"evidence_id":"e1","span":span}]}],"search":null})
}

fn reviewed(decision: &str) -> Value {
    json!({"reviews":[{"id":"claim0","decision":decision,"web_ids":[]}]})
}

fn usage_database(events: &[Arc<crate::events::Event>]) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    connection
        .execute_batch(crate::history::ai_usage::SCHEMA)
        .unwrap();
    for event in events {
        match &event.kind {
            crate::events::EventKind::AiUsageStarted(started) => {
                crate::history::ai_usage::record_started(
                    &connection,
                    "learning-test",
                    started,
                    str::to_string,
                )
                .unwrap()
            }
            crate::events::EventKind::AiUsageFinished(finished) => {
                crate::history::ai_usage::record_finished(
                    &connection,
                    "learning-test",
                    finished,
                    str::to_string,
                )
                .unwrap()
            }
            _ => panic!("unexpected metering event"),
        }
    }
    connection
}

#[tokio::test]
async fn original_messages_become_durable_revisable_global_knowledge_and_replay_makes_no_request() {
    let (temp, config, binding) = setup();
    let relay = Relay::start(vec![
        response("testgame 过去45", None, "testgame 武器曾经45"),
        reviewed("accept"),
        response(
            "testgame 后续50，具体赛季未知",
            Some("prior0"),
            "testgame 武器后来50，不知道是哪个赛季",
        ),
        reviewed("accept"),
    ])
    .await;
    let routes = relay.routes();
    let http = complete::client();
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: true,
        policy: config.memory.clone(),
    };
    let first = window("testgame 武器曾经45", "first");
    let run_once = |window| Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &http,
        routes: &routes,
        search: None,
        config: &config,
        knowledge: knowledge::SourcePlan::of(&config),
        binding: binding.clone(),
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window,
        options: &options,
        related: Vec::new(),
    };
    let bus = Arc::new(crate::events::Bus::new());
    let mut meter = bus.register("learner", 16, |event| {
        matches!(
            event,
            crate::events::EventKind::AiUsageStarted(_)
                | crate::events::EventKind::AiUsageFinished(_)
        )
    });
    bus.seal();
    crate::events::with_test_bus(bus, run(run_once(&first)))
        .await
        .unwrap();
    let first_started = meter.try_recv().unwrap();
    let crate::events::EventKind::AiUsageStarted(started) = &first_started.kind else {
        panic!("model start");
    };
    assert_eq!(
        started.attribution.purpose,
        crate::ai_usage::Purpose::Learning
    );
    assert_eq!(
        started.attribution.origin_purpose,
        crate::ai_usage::Purpose::Learning
    );
    assert_eq!(started.attribution.scene, crate::ai_usage::Scene::QqGroup);
    assert_eq!(
        started.attribution.stage,
        crate::ai_usage::Stage::LocalExtract
    );
    assert_eq!(
        started.attribution.knowledge_scope,
        Some(crate::ai_usage::KnowledgeScope::Community)
    );
    assert!(started.attribution.memory_domain_ref.is_some());
    assert!(started.attribution.batch_id.is_some());
    let finished = meter.try_recv().unwrap();
    assert!(matches!(
        finished.kind,
        crate::events::EventKind::AiUsageFinished(_)
    ));
    let second_started = meter.try_recv().unwrap();
    let second_finished = meter.try_recv().unwrap();
    assert!(matches!(
        second_started.kind,
        crate::events::EventKind::AiUsageStarted(_)
    ));
    assert!(matches!(
        second_finished.kind,
        crate::events::EventKind::AiUsageFinished(_)
    ));
    assert!(meter.try_recv().is_err());
    assert_eq!(relay.state.seen.lock().unwrap().len(), 2);
    let usage_id = started.attribution.batch_id.clone().unwrap();
    let batches = learning::batches(&temp.1, 20).unwrap();
    assert_eq!(batches.len(), 2);
    assert!(batches
        .iter()
        .all(|batch| batch.draft.usage_batch_id.as_ref() == Some(&usage_id)));
    assert!(batches.iter().any(|batch| batch.draft.id == usage_id));
    assert!(batches
        .iter()
        .any(|batch| batch.draft.id == learning::public_review_batch_id(&usage_id)));
    let usage = usage_database(&[first_started, finished, second_started, second_finished]);
    let query = crate::history::ai_usage::UsageQuery {
        from: first.now.saturating_sub(1) as i64,
        to: crate::storage::now().saturating_add(1) as i64,
        batch_id: Some(usage_id),
        ..Default::default()
    };
    let summary = crate::history::ai_usage::summary(&usage, "learning-test", &query).unwrap();
    assert_eq!(summary.totals.attempts, 2);
    assert_eq!(summary.totals.total_tokens, 240);
    assert_eq!(summary.batch_count, 1);
    let requests = crate::history::ai_usage::requests(&usage, "learning-test", &query).unwrap();
    assert_eq!(requests.items.len(), 2);
    assert!(requests
        .items
        .iter()
        .any(|request| request.started.attribution.stage == crate::ai_usage::Stage::LocalExtract));
    assert!(requests
        .items
        .iter()
        .any(|request| request.started.attribution.stage
            == crate::ai_usage::Stage::ExternalReconcile));
    let entries = learning::recall(
        &temp.1,
        "testgame",
        &learning::Audience::Global,
        crate::storage::now(),
        4,
    )
    .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].revision, 1);
    assert_eq!(entries[0].value.status, learning::Status::Observed);
    run(run_once(&first)).await.unwrap();
    assert_eq!(relay.state.seen.lock().unwrap().len(), 2);
    let second = window("testgame 武器后来50，不知道是哪个赛季", "second");
    run(run_once(&second)).await.unwrap();
    let revised = learning::entry(&temp.1, &entries[0].id).unwrap();
    assert_eq!(revised.revision, 2);
    assert!(revised.value.text.contains("后续50"));
    let revision_source = learning::evidence(&temp.1, &revised.value.evidence_ids[0]).unwrap();
    let learning::Source::Projection { sources, .. } = revision_source.source else {
        panic!("reviewed projection")
    };
    assert!(sources.contains(&entries[0].value.evidence_ids[0]));
    assert_eq!(
        learning::changes(&temp.1, 10)
            .unwrap()
            .iter()
            .filter(|change| change.after.value.audience == learning::Audience::Global)
            .count(),
        2
    );
    let wire = serde_json::to_string(&*relay.state.seen.lock().unwrap()).unwrap();
    assert!(!wire.contains("private-platform-group"));
    assert!(!wire.contains("private-platform-person"));
    assert!(!wire.contains("tools"));
    let restored = learning::revert(&temp.1, &revised.change_id, 2, "operator_revert").unwrap();
    assert_eq!(restored.value.text, "testgame 过去45");
    assert_eq!(relay.state.seen.lock().unwrap().len(), 4);
}

#[tokio::test]
async fn clearing_memory_during_model_request_rejects_late_episode_and_global_knowledge() {
    let (temp, config, binding) = setup();
    let mut late = response("testgame 已删除来源", None, "testgame 公开讨论");
    late["changes"] = json!([{"kind":"episode","topic":"testgame","predicate":"discussion","text":"testgame 本群讨论","context":"本次聊天","evidence_ids":["e1"],"target":null,"member":null,"uncertain":false,"expires_days":7}]);
    let relay = Relay::start(vec![late]).await;
    let (release, paused) = tokio::sync::oneshot::channel();
    *relay.state.paused.lock().unwrap() = Some(paused);
    let routes = relay.routes();
    let http = complete::client();
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: true,
        policy: config.memory.clone(),
    };
    let window = window("testgame 公开讨论", "clear-inflight");
    let future = run(Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &http,
        routes: &routes,
        search: None,
        config: &config,
        knowledge: knowledge::SourcePlan::of(&config),
        binding,
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window: &window,
        options: &options,
        related: Vec::new(),
    });
    let clear = async {
        tokio::time::timeout(Duration::from_secs(5), async {
            while relay.state.seen.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        memory::clear_long_memory(&temp.1, Some(1)).unwrap();
        release.send(()).unwrap();
    };
    let (result, ()) = tokio::join!(future, clear);
    assert!(result.is_err());
    assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
    assert!(learning::list(&temp.1, 100).unwrap().is_empty());
    assert!(learning::pending(&temp.1).unwrap().is_empty());
}

#[tokio::test]
async fn member_or_private_text_is_never_promoted_or_submitted_as_search_query() {
    let (temp, mut config, binding) = setup();
    config.learning.search_enabled = true;
    let relay = Relay::start(vec![
        json!({"changes":[change("testgame 我有私人偏好",None)],"public_claims":[],"search":null}),
    ])
    .await;
    let routes = relay.routes();
    let http = complete::client();
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let window = window("我在testgame里用这个武器", "private");
    run(Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &http,
        routes: &routes,
        search: None,
        config: &config,
        knowledge: knowledge::SourcePlan::of(&config),
        binding: binding.clone(),
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window: &window,
        options: &options,
        related: Vec::new(),
    })
    .await
    .unwrap();
    assert!(learning::recall(
        &temp.1,
        "testgame",
        &learning::Audience::Global,
        crate::storage::now(),
        4
    )
    .unwrap()
    .is_empty());
    let private = learning::recall(
        &temp.1,
        "testgame",
        &learning::Audience::Community {
            domain: binding.domain,
        },
        crate::storage::now(),
        4,
    )
    .unwrap();
    assert_eq!(private.len(), 1);
    assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn two_stage_search_counts_provider_fallback_and_failed_second_stage_keeps_local_change() {
    let (temp, mut config, binding) = setup();
    config.learning.search_enabled = true;
    let mut local = response("testgame 本地可靠陈述", None, "testgame 武器数值因版本而异");
    local["changes"] = json!([change("testgame 本地可靠陈述", None)]);
    local["search"] = json!({"topic":"testgame","purpose":"version","page":true,"predicate":"weapon_damage","context":"赛季未定位","novelty":"new","compared":[]});
    let relay = Relay::start(vec![local, json!({"invalid":"second stage"})]).await;
    let routes = relay.routes();
    let http = complete::client();
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let window = window("testgame 武器数值因版本而异", "search");
    run(Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &http,
        routes: &routes,
        search: Some(relay.search()),
        config: &config,
        knowledge: knowledge::SourcePlan::of(&config),
        binding,
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window: &window,
        options: &options,
        related: Vec::new(),
    })
    .await
    .unwrap();
    assert_eq!(relay.state.seen.lock().unwrap().len(), 2);
    let queries = relay.state.queries.lock().unwrap();
    assert_eq!(queries.len(), 2);
    assert!(queries
        .iter()
        .all(|query| query["query"] == "testgame 版本 机制"));
    drop(queries);
    let stored = learning::recall(
        &temp.1,
        "testgame",
        &learning::Audience::Community {
            domain: memory_binding::snapshot(&temp.1, memory::Scope::Group(1), (0, 0, 0, 0))
                .unwrap()
                .domain,
        },
        crate::storage::now(),
        4,
    )
    .unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].value.text, "testgame 本地可靠陈述");
    let batches = learning::batches(&temp.1, 20).unwrap();
    assert_eq!(batches.len(), 1);
    assert!(batches[0].usage_complete);
    assert_eq!(batches[0].usage.model_attempts, 2);
    assert_eq!(batches[0].usage.search_requests, 2);
    assert_eq!(batches[0].usage.page_requests, 0);
    assert_eq!(batches[0].draft.usage.model_attempts, 1);
    let conn = super::super::knowledge::open(&temp.1).unwrap();
    let raw: String = conn
        .query_row(
            "SELECT body FROM learning_records WHERE kind='budget'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let budget: Value = serde_json::from_str(&raw).unwrap();
    let attempts = budget["value"]["data"].as_array().unwrap();
    assert_eq!(
        attempts
            .iter()
            .filter(|attempt| attempt["kind"] == "model")
            .count(),
        2
    );
    assert_eq!(
        attempts
            .iter()
            .filter(|attempt| attempt["kind"] == "search")
            .count(),
        2
    );
    assert_eq!(
        attempts
            .iter()
            .filter(|attempt| attempt["kind"] == "page")
            .count(),
        0
    );
}

#[tokio::test]
async fn configured_single_web_use_prevents_page_after_successful_search() {
    let (temp, mut config, binding) = setup();
    config.learning.search_enabled = true;
    let mut local = response("testgame 本地陈述", None, "testgame 武器按版本变化");
    local["search"] = json!({"topic":"testgame","purpose":"version","page":true,"predicate":"weapon_damage","context":"赛季未定位","novelty":"new","compared":[]});
    let relay = Relay::start(vec![local, reviewed("accept")]).await;
    let routes = relay.routes();
    let http = complete::client();
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let window = window("testgame 武器按版本变化", "one-web-use");
    let mut search = relay.search();
    search.candidates.remove(0);
    search.uses = 1;
    run(Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &http,
        routes: &routes,
        search: Some(search),
        config: &config,
        knowledge: knowledge::SourcePlan::of(&config),
        binding,
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window: &window,
        options: &options,
        related: Vec::new(),
    })
    .await
    .unwrap();
    assert_eq!(relay.state.queries.lock().unwrap().len(), 1);
    assert_eq!(relay.state.seen.lock().unwrap().len(), 2);
    let batches = learning::batches(&temp.1, 20).unwrap();
    assert_eq!(
        batches
            .iter()
            .map(|batch| batch.usage.page_requests)
            .sum::<u32>(),
        0
    );
    assert_eq!(
        batches
            .iter()
            .map(|batch| batch.usage.search_requests)
            .sum::<u32>(),
        1
    );
}

#[tokio::test]
async fn sql_episode_is_canonical_with_audited_reversal() {
    let (temp, config, binding) = setup();
    let sealed = temp
        .1
        .read(memory::MEMORY_RECORD)
        .unwrap()
        .map(|document| document.value);
    let reply = json!({"changes":[{"kind":"episode","topic":"next-meeting","predicate":"plan","text":"群友约好下周一起讨论比赛",
        "context":"具体日期未指定","evidence_ids":["e1"],"target":null,"member":null,"uncertain":false,"expires_days":7}],"public_claims":[],"search":null});
    let relay = Relay::start(vec![reply]).await;
    let routes = relay.routes();
    let http = complete::client();
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let window = window("群友约好下周一起讨论比赛", "episode");
    let counts = run(Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &http,
        routes: &routes,
        search: None,
        config: &config,
        knowledge: knowledge::SourcePlan::of(&config),
        binding: binding.clone(),
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window: &window,
        options: &options,
        related: Vec::new(),
    })
    .await
    .unwrap();
    assert_eq!(counts.episodes, 1);
    let stored = learning::list(&temp.1, 100).unwrap();
    assert_eq!(stored.len(), 1);
    let entries = memory::learning::entries(&temp.1, &binding.domain).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0], stored[0]);
    assert_eq!(
        temp.1
            .read(memory::MEMORY_RECORD)
            .unwrap()
            .map(|document| document.value),
        sealed
    );
    let audit = learning::revert_preview(&temp.1, &entries[0].change_id).unwrap();
    assert!(audit.can_revert);
    assert_eq!(audit.evidence.len(), 1);
    learning::revert_guarded(&temp.1, &audit.change.id, 1, "undo_episode", &|| true).unwrap();
    assert_eq!(
        memory::learning::entries(&temp.1, &binding.domain).unwrap()[0]
            .value
            .status,
        learning::Status::Retracted
    );
    assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn sql_episode_prior_is_unique_and_retains_exact_derivation_dependency() {
    let (temp, config, binding) = setup();
    let episode = json!({"changes":[{"kind":"episode","topic":"testgame","predicate":"meeting","text":"testgame 群友约好下周讨论比赛", "context":"具体日期未知","evidence_ids":["e1"],"target":null,"member":null,"uncertain":false,"expires_days":7}],"public_claims":[],"search":null});
    let mut derived = change("testgame 社区约定讨论比赛", None);
    derived["predicate"] = "community_plan".into();
    derived["evidence_ids"] = json!(["e1", "prior0"]);
    let relay = Relay::start(vec![
        episode,
        json!({"changes":[derived],"public_claims":[],"search":null}),
    ])
    .await;
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("testgame 群友约好下周讨论比赛", "episode-prior"),
        None,
    )
    .await
    .unwrap();
    let original = memory::learning::entries(&temp.1, &binding.domain)
        .unwrap()
        .remove(0);
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("testgame 那就按上次约定讨论", "episode-derived"),
        None,
    )
    .await
    .unwrap();
    let derived = learning::list(&temp.1, 100)
        .unwrap()
        .into_iter()
        .find(|entry| entry.value.predicate == "community_plan")
        .unwrap();
    assert!(derived.value.evidence_ids.iter().any(|source| matches!(learning::evidence(&temp.1, source).unwrap().source, learning::Source::Knowledge { entry_id, revision } if entry_id == original.id && revision == original.revision)));
    let seen = relay.state.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let input: Value =
        serde_json::from_str(seen[1]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(input["prior"].as_array().unwrap().len(), 1);
    assert_eq!(input["prior"][0]["id"], "prior0");
    assert_eq!(input["prior"][0]["kind"], "episode");
    learning::reject_source(&temp.1, &original.value.evidence_ids[0]).unwrap();
    assert!(learning::recall(
        &temp.1,
        "testgame",
        &learning::Audience::Community {
            domain: binding.domain
        },
        crate::storage::now(),
        8
    )
    .unwrap()
    .is_empty());
}

#[tokio::test]
async fn sql_episodes_keep_other_community_priors_and_clear_isolated() {
    let (temp, config, first) = setup();
    groups::discovered(&temp.1, "second-private-group", 3, "learning-test").unwrap();
    let roster = groups::load(&temp.1).unwrap();
    groups::save_changes(
        &temp.1,
        roster.revision,
        groups::RosterEdit {
            enabled: &[(2, true)],
            assistant: &[(2, true)],
            rename: None,
        },
        "learning-test",
        4,
    )
    .unwrap();
    let second = memory_binding::snapshot(&temp.1, memory::Scope::Group(2), (0, 0, 0, 0)).unwrap();
    let proposal = |text| json!({"changes":[{"kind":"episode","topic":"testgame","predicate":"meeting","text":text,"context":"本群安排","evidence_ids":["e1"],"target":null,"member":null,"uncertain":false,"expires_days":7}],"public_claims":[],"search":null});
    let relay = Relay::start(vec![
        proposal("testgame 第一群周六讨论"),
        proposal("testgame 第二群周日讨论"),
    ])
    .await;
    learn_fixture(
        &temp,
        &config,
        &first,
        &relay,
        &window("testgame 第一群周六讨论", "first-community"),
        None,
    )
    .await
    .unwrap();
    learn_fixture(
        &temp,
        &config,
        &second,
        &relay,
        &window("testgame 第二群周日讨论", "second-community"),
        None,
    )
    .await
    .unwrap();
    let own = memory::learning::entries(&temp.1, &first.domain).unwrap();
    let other = memory::learning::entries(&temp.1, &second.domain).unwrap();
    assert_eq!(own.len(), 1);
    assert_eq!(other.len(), 1);
    assert_ne!(own[0].id, other[0].id);
    let requests = relay.state.seen.lock().unwrap();
    let input: Value =
        serde_json::from_str(requests[1]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert!(input["prior"].as_array().unwrap().is_empty());
    memory::clear_long_memory(&temp.1, Some(1)).unwrap();
    assert!(memory::learning::ready(&temp.1, &second.domain));
    assert_eq!(
        memory::learning::entries(&temp.1, &second.domain).unwrap(),
        other
    );
    let visible = learning::recall(
        &temp.1,
        "testgame",
        &learning::Audience::Community {
            domain: second.domain,
        },
        crate::storage::now(),
        8,
    )
    .unwrap();
    assert_eq!(visible, other);
    assert!(learning::recall(
        &temp.1,
        "testgame",
        &learning::Audience::Community {
            domain: first.domain
        },
        crate::storage::now(),
        8
    )
    .unwrap()
    .is_empty());
    assert_eq!(requests.len(), 2);
}

#[tokio::test]
async fn mixed_window_learns_novel_public_term_and_private_nickname_with_minimal_review() {
    let (temp, mut config, binding) = setup();
    config.learning.public_topics.clear();
    let local = json!({"changes":[{"kind":"episode","topic":"群内称呼","predicate":"nickname","text":"本群有成员自称新锚词","context":"仅本群",
        "evidence_ids":["e2"],"target":null,"member":null,"uncertain":false,"expires_days":null}],"public_claims":[{"subject":{"label":"新锚词","category":"term"},"change":{"kind":"glossary","topic":"新锚词","predicate":"meaning","text":"新锚词指一次配合","context":"讨论语境",
        "evidence_ids":["e1"],"target":null,"member":null,"uncertain":false,"expires_days":null},"support":[{"evidence_id":"e1","span":"新锚词是一种配合"}]}],"search":null});
    let relay = Relay::start(vec![local, reviewed("accept")]).await;
    let routes = relay.routes();
    let http = complete::client();
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: true,
        policy: config.memory.clone(),
    };
    let mut window = window("新锚词是一种配合", "mixed");
    window.log[18].text = "我在群里昵称是新锚词，私人绰号".into();
    let counts = run(Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &http,
        routes: &routes,
        search: None,
        config: &config,
        knowledge: knowledge::SourcePlan::of(&config),
        binding: binding.clone(),
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window: &window,
        options: &options,
        related: Vec::new(),
    })
    .await
    .unwrap();
    assert_eq!(counts.episodes, 1);
    let global = learning::recall(
        &temp.1,
        "新锚词",
        &learning::Audience::Global,
        crate::storage::now(),
        8,
    )
    .unwrap();
    assert_eq!(global.len(), 1);
    assert!(!global[0].value.text.contains("昵称"));
    let requests = relay.state.seen.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].to_string().contains("私人绰号"));
    assert!(!requests[1].to_string().contains("私人绰号"));
    let total = requests
        .iter()
        .map(|request| {
            request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|message| message["content"].as_str().unwrap().chars().count())
                .sum::<usize>()
        })
        .sum::<usize>();
    assert!(total <= WINDOW_INPUT_CHARACTER_LIMIT as usize, "{total}");
}

async fn learn_fixture(
    temp: &TestStore,
    config: &LlmConfig,
    binding: &memory_binding::MemoryBinding,
    relay: &Relay,
    window: &memory::ConsolidationWindow,
    search: Option<search::Search>,
) -> Result<memory::ConsolidationCounts, &'static str> {
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    run(Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &complete::client(),
        routes: &relay.routes(),
        search,
        config,
        knowledge: knowledge::SourcePlan::of(config),
        binding: binding.clone(),
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window,
        options: &options,
        related: Vec::new(),
    })
    .await
}

#[tokio::test]
async fn semantic_review_rejects_third_person_private_claim_with_public_word() {
    let (temp, config, binding) = setup();
    let line = "小王得了抑郁症，晚上仍玩APEX";
    let mut local = response(line, None, line);
    local["public_claims"][0]["subject"] = json!({"label":"小王","category":"public_person"});
    local["public_claims"][0]["change"]["topic"] = "小王".into();
    let relay = Relay::start(vec![local, reviewed("reject")]).await;
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window(line, "private-third-person"),
        None,
    )
    .await
    .unwrap();
    assert!(learning::recall(
        &temp.1,
        "小王 APEX",
        &learning::Audience::Global,
        crate::storage::now(),
        8
    )
    .unwrap()
    .is_empty());
    let records = learning::list(&temp.1, 20).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].value.status, learning::Status::Retracted);
    assert_eq!(
        records[0].value.audience,
        learning::Audience::Community {
            domain: binding.domain
        }
    );
    for batch in learning::batches(&temp.1, 20).unwrap() {
        for source in batch.draft.evidence {
            if matches!(source.source, learning::Source::Message { .. }) {
                assert!(!source.public_topic);
                assert!(matches!(
                    source.audience,
                    learning::Audience::Community { .. }
                ));
            }
        }
    }
    assert_eq!(relay.state.seen.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn uncertain_review_does_not_make_a_claim_recallable() {
    let (temp, config, binding) = setup();
    let relay = Relay::start(vec![
        response("testgame 未定位的版本数值", None, "testgame 数值可能50"),
        reviewed("uncertain"),
    ])
    .await;
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("testgame 数值可能50", "uncertain"),
        None,
    )
    .await
    .unwrap();
    assert!(learning::recall(
        &temp.1,
        "testgame",
        &learning::Audience::Global,
        crate::storage::now(),
        8
    )
    .unwrap()
    .is_empty());
    let records = learning::list(&temp.1, 20).unwrap();
    assert!(records
        .iter()
        .any(|entry| entry.value.audience == learning::Audience::Global
            && entry.value.status == learning::Status::Candidate));
}

#[tokio::test]
async fn invalid_exact_span_records_failed_usage_and_cannot_promote() {
    let (temp, config, binding) = setup();
    let relay = Relay::start(vec![response(
        "testgame 假造",
        None,
        "testgame 这不是原始消息",
    )])
    .await;
    let captured = window("testgame 真实原文", "wrong-span");
    assert_eq!(
        learn_fixture(&temp, &config, &binding, &relay, &captured, None).await,
        Err("invalid")
    );
    assert!(learning::list(&temp.1, 20).unwrap().is_empty());
    let batches = learning::batches(&temp.1, 20).unwrap();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].usage.model_attempts, 1);
    assert_eq!(batches[0].usage.processed, 0);
    assert!(batches[0].usage_complete);
    assert!(
        learn_fixture(&temp, &config, &binding, &relay, &captured, None)
            .await
            .is_err()
    );
    assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn received_counts_use_window_delta_and_cached_search_records_zero_http() {
    let (temp, mut config, binding) = setup();
    config.learning.search_enabled = true;
    let mut local = response("testgame 版本相关", None, "testgame 版本讨论");
    local["search"] = json!({"topic":"testgame","purpose":"version","page":false,"predicate":"weapon_damage","context":"赛季未定位","novelty":"new","compared":[]});
    let relay = Relay::start(vec![
        local.clone(),
        reviewed("accept"),
        local,
        reviewed("accept"),
    ])
    .await;
    let mut search = relay.search();
    search.candidates.remove(0);
    search.uses = 1;
    let first = window("testgame 版本讨论", "cache-first");
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &first,
        Some(search.clone()),
    )
    .await
    .unwrap();
    let mut second = window("testgame 版本讨论", "cache-second");
    second.captured = 80;
    second.received = 27;
    learn_fixture(&temp, &config, &binding, &relay, &second, Some(search))
        .await
        .unwrap();
    let batches = learning::batches(&temp.1, 20).unwrap();
    assert_eq!(
        batches
            .iter()
            .map(|batch| batch.usage.received)
            .sum::<u32>(),
        47
    );
    assert_eq!(batches.iter().map(|batch| batch.usage.lost).sum::<u32>(), 7);
    assert_eq!(
        batches
            .iter()
            .map(|batch| batch.usage.cache_hits)
            .sum::<u32>(),
        1
    );
    assert_eq!(
        batches
            .iter()
            .map(|batch| batch.usage.search_requests)
            .sum::<u32>(),
        1
    );
    assert_eq!(relay.state.queries.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn prior_references_are_explicit_and_private_dependencies_cannot_be_projected() {
    let (temp, config, binding) = setup();
    let source =
        json!({"changes":[change("testgame 成员私人偏好",None)],"public_claims":[],"search":null});
    let mut derived = response("testgame 不该公开的成员偏好", None, "testgame 公开话题");
    derived["public_claims"][0]["change"]["evidence_ids"] = json!(["e1", "prior0"]);
    let relay = Relay::start(vec![source, derived]).await;
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("testgame 成员私人偏好", "private-prior"),
        None,
    )
    .await
    .unwrap();
    assert_eq!(
        learn_fixture(
            &temp,
            &config,
            &binding,
            &relay,
            &window("testgame 公开话题", "derive-private"),
            None
        )
        .await,
        Err("private_dependency")
    );
    assert!(learning::recall(
        &temp.1,
        "testgame",
        &learning::Audience::Global,
        crate::storage::now(),
        8
    )
    .unwrap()
    .is_empty());
    let seen = relay.state.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    assert!(seen[1].to_string().contains("prior0"));
    assert!(seen[1].to_string().contains("成员私人偏好"));
}

#[tokio::test]
async fn new_public_derivation_retains_explicit_knowledge_dependency() {
    let (temp, config, binding) = setup();
    let mut derived = response("testgame 版本解释", None, "testgame 解释该版本");
    derived["public_claims"][0]["change"]["predicate"] = "version_explanation".into();
    derived["public_claims"][0]["change"]["evidence_ids"] = json!(["e1", "prior0"]);
    let relay = Relay::start(vec![
        response("testgame 过去45", None, "testgame 武器曾经45"),
        reviewed("accept"),
        derived,
        reviewed("accept"),
    ])
    .await;
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("testgame 武器曾经45", "knowledge-original"),
        None,
    )
    .await
    .unwrap();
    let original = learning::recall(
        &temp.1,
        "testgame",
        &learning::Audience::Global,
        crate::storage::now(),
        8,
    )
    .unwrap()
    .remove(0);
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("testgame 解释该版本", "knowledge-derived"),
        None,
    )
    .await
    .unwrap();
    let derived = learning::recall(
        &temp.1,
        "testgame",
        &learning::Audience::Global,
        crate::storage::now(),
        8,
    )
    .unwrap()
    .into_iter()
    .find(|entry| entry.value.predicate == "version_explanation")
    .unwrap();
    let source = learning::evidence(&temp.1, &derived.value.evidence_ids[0]).unwrap();
    let learning::Source::Projection { sources, .. } = source.source else {
        panic!("projection")
    };
    assert!(sources.iter().any(|source| matches!(learning::evidence(&temp.1,source).unwrap().source, learning::Source::Knowledge { entry_id,revision } if entry_id==original.id && revision==original.revision)));
    learning::reject_source(&temp.1, &original.value.evidence_ids[0]).unwrap();
    assert!(learning::recall(
        &temp.1,
        "testgame",
        &learning::Audience::Global,
        crate::storage::now(),
        8
    )
    .unwrap()
    .is_empty());
}

#[tokio::test]
async fn frozen_public_proposal_recovers_review_without_extracting_again() {
    let (temp, config, binding) = setup();
    let relay = Relay::start(vec![reviewed("accept")]).await;
    let captured = window("testgame 武器曾经45", "recover-projection");
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let http = complete::client();
    let routes = relay.routes();
    let request = Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &http,
        routes: &routes,
        search: None,
        config: &config,
        knowledge: knowledge::SourcePlan::of(&config),
        binding: binding.clone(),
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window: &captured,
        options: &options,
        related: Vec::new(),
    };
    let session = session(
        &request,
        tokio::time::Instant::now() + Duration::from_secs(20),
    )
    .await
    .unwrap();
    let prepared = extract::prepare(&request, &session).await.unwrap();
    let mut ids = captured
        .log
        .iter()
        .map(|line| learning::hash_json(&(&line.msg_id, line.at)))
        .collect::<Vec<_>>();
    ids.push(captured.cursor.clone());
    let id = learning::batch_id(&session.guard, captured.captured, &ids);
    let parsed = extract::parse(
        &response("testgame 过去45", None, "testgame 武器曾经45").to_string(),
        &prepared,
        &options,
        &id,
    )
    .unwrap();
    learning::freeze(
        &temp.1,
        learning::BatchDraft {
            id,
            usage_batch_id: None,
            captured_at: captured.now,
            guard: session.guard,
            cursor: captured.captured,
            evidence: parsed.evidence,
            candidates: parsed.candidates,
            usage: learning::Usage {
                model_attempts: 1,
                received: 20,
                retained: 20,
                processed: prepared.evidence.len() as u32,
                ..Default::default()
            },
        },
    )
    .unwrap();
    let mut next_window = window("testgame 飞行中新收到的消息", "new-after-crash");
    next_window.captured = captured.captured + 20;
    assert_eq!(
        run(Request {
            window: &next_window,
            ..request
        })
        .await,
        Err("recovered_previous")
    );
    assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
    let seen = relay.state.seen.lock().unwrap();
    let model_input = seen[0]["messages"][1]["content"].as_str().unwrap();
    assert!(serde_json::from_str::<Value>(model_input)
        .unwrap()
        .get("claims")
        .is_some());
    assert_eq!(
        learning::recall(
            &temp.1,
            "testgame",
            &learning::Audience::Global,
            crate::storage::now(),
            8
        )
        .unwrap()
        .len(),
        1
    );
}

#[tokio::test]
async fn frozen_sql_episode_recovers_after_reopen_without_model_or_usage_charge() {
    let (mut temp, config, binding) = setup();
    let relay = Relay::start(Vec::new()).await;
    let captured = window("testgame 下周一起讨论比赛", "recover-sql-episode");
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let http = complete::client();
    let routes = relay.routes();
    let request = Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &http,
        routes: &routes,
        search: None,
        config: &config,
        knowledge: knowledge::SourcePlan::of(&config),
        binding: binding.clone(),
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window: &captured,
        options: &options,
        related: Vec::new(),
    };
    let session = session(
        &request,
        tokio::time::Instant::now() + Duration::from_secs(20),
    )
    .await
    .unwrap();
    let prepared = extract::prepare(&request, &session).await.unwrap();
    let id = batch_id(&request, &session.guard);
    let raw = json!({"changes":[{"kind":"episode","topic":"testgame","predicate":"meeting","text":"testgame 下周一起讨论比赛","context":"日期未知","evidence_ids":["e1"],"target":null,"member":null,"uncertain":false,"expires_days":7}],"public_claims":[],"search":null});
    let parsed = extract::parse(&raw.to_string(), &prepared, &options, &id).unwrap();
    let frozen = learning::freeze(
        &temp.1,
        learning::BatchDraft {
            id: id.clone(),
            usage_batch_id: Some(id.clone()),
            captured_at: captured.now,
            guard: session.guard.clone(),
            cursor: captured.captured,
            evidence: parsed.evidence,
            candidates: parsed.candidates,
            usage: learning::Usage {
                model_attempts: 1,
                received: 20,
                retained: 20,
                processed: prepared.evidence.len() as u32,
                ..Default::default()
            },
        },
    )
    .unwrap();
    assert!(!frozen.complete());
    drop(session);
    drop(request);
    let placeholder = TestStore::new("learner-reopen-placeholder");
    drop(std::mem::replace(&mut temp.1, Arc::clone(&placeholder.1)));
    temp.1 = Store::open(temp.0.join("data"), temp.0.join("keys/master.key")).unwrap();
    let reopened = Arc::clone(&temp.1);
    let mut next_window = window("testgame 后来收到的新消息", "after-sql-crash");
    next_window.captured = captured.captured + 20;
    let request = |window| Request {
        store: Arc::clone(&reopened),
        memory: &memory,
        http: &http,
        routes: &routes,
        search: None,
        config: &config,
        knowledge: knowledge::SourcePlan::of(&config),
        binding: binding.clone(),
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window,
        options: &options,
        related: Vec::new(),
    };
    assert_eq!(run(request(&next_window)).await, Err("recovered_previous"));
    let completed = learning::batch(&reopened, &id).unwrap();
    assert!(completed.complete());
    assert_eq!(
        completed.results,
        vec![learning::StepResult::Applied { revision: 1 }]
    );
    assert_eq!(completed.usage, frozen.usage);
    assert_eq!(completed.draft.cursor, captured.captured);
    assert_eq!(completed.draft.usage_batch_id.as_ref(), Some(&id));
    let stored = learning::list(&reopened, 100).unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].value.kind, learning::Kind::Episode);
    assert_eq!(run(request(&captured)).await.unwrap().episodes, 0);
    assert_eq!(learning::list(&reopened, 100).unwrap(), stored);
    assert!(learning::pending(&reopened).unwrap().is_empty());
    assert_eq!(
        learning::batches(&reopened, 20)
            .unwrap()
            .iter()
            .map(|batch| batch.usage.model_attempts)
            .sum::<u32>(),
        1
    );
    assert!(relay.state.seen.lock().unwrap().is_empty());
    assert!(relay.state.queries.lock().unwrap().is_empty());
}

#[tokio::test]
async fn actual_search_evidence_adds_external_definition_without_rewriting_local_claim() {
    let (temp, mut config, binding) = setup();
    config.learning.search_enabled = true;
    let first = json!({"changes":[],"public_claims":[],"search":{"topic":"testgame","purpose":"version","page":false,"predicate":"published_version","context":"公开版本资料","novelty":"new","compared":[]}});
    let second = json!({"reviews":[],"external_claims":[{"topic":"testgame","kind":"knowledge","predicate":"published_version","text":"testgame公开武器数值依赖版本。","context":"公开版本资料","support":[{"evidence_id":"web0","span":"Published testgame weapon values are version-dependent."}],"uncertain":false}]});
    let relay = Relay::start(vec![first, second]).await;
    let mut search = relay.search();
    search.candidates.remove(0);
    search.uses = 1;
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("testgame 版本未知", "web-definition"),
        Some(search),
    )
    .await
    .unwrap();
    let entries = learning::recall(
        &temp.1,
        "testgame",
        &learning::Audience::Global,
        crate::storage::now(),
        8,
    )
    .unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].value.status, learning::Status::PublicSource);
    assert_eq!(entries[0].value.text, "testgame公开武器数值依赖版本。");
    assert!(
        matches!(learning::evidence(&temp.1,&entries[0].value.evidence_ids[0]).unwrap().source,learning::Source::Web { url, .. } if url=="https://example.org/testgame-learning")
    );
    assert_eq!(relay.state.seen.lock().unwrap().len(), 2);
    assert_eq!(relay.state.queries.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn member_style_proposal_is_rejected_before_widening_to_conversation() {
    let (temp, config, binding) = setup();
    let origin = memory_binding::origin_for_scope(&temp.1, memory::Scope::Group(1)).unwrap();
    let mut captured = window("对我回复简短", "member-style");
    let tag = captured.log[0].speaker.label();
    captured
        .speakers
        .insert(tag.clone(), "private-platform-person".into());
    let relay = Relay::start(vec![json!({
        "changes": [{
            "kind": "style", "topic": "reply", "predicate": "length",
            "text": "对我回复简短", "context": "成员自己的互动偏好",
            "evidence_ids": ["e1"], "member": tag, "target": null,
            "uncertain": false, "expires_days": null
        }],
        "public_claims": [], "search": null
    })])
    .await;
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let http = complete::client();
    let routes = relay.routes();
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: true,
        policy: config.memory.clone(),
    };
    let result = run(Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &http,
        routes: &routes,
        search: None,
        config: &config,
        knowledge: knowledge::SourcePlan::of(&config),
        binding: binding.clone(),
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window: &captured,
        options: &options,
        related: Vec::new(),
    })
    .await;
    assert!(matches!(result, Err("invalid")));
    assert!(memory::learning::entries(&temp.1, &binding.domain)
        .unwrap()
        .is_empty());
    assert!(learning::recall(
        &temp.1,
        "reply",
        &learning::Audience::Conversation { origin },
        crate::storage::now(),
        8,
    )
    .unwrap()
    .is_empty());
    assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn member_note_revision_preserves_name_identity_and_old_evidence() {
    let (temp, config, binding) = setup();
    let identity = "private-platform-person";
    let name = memory::ObservedName::new(
        "观察昵称",
        memory::names::NameSource::QqNickname,
        crate::storage::now(),
    )
    .unwrap();
    memory::observe_member(&temp.1, 1, identity, name, Arc::new(|| true)).unwrap();
    let sealed = temp.1.read(memory::MEMORY_RECORD).unwrap().unwrap().value;
    let before = memory::load_members(&temp.1).unwrap().remove(0);
    let mut first = window("我希望回复简短", "member-first");
    let tag = first.log[0].speaker.label();
    first.speakers.insert(tag.clone(), identity.into());
    let note = |text: &str, target: Option<&str>| json!({"changes":[{"kind":"member_note","topic":"表达偏好","predicate":"reply_length","text":text,"context":"本人请求","evidence_ids":["e1"],"target":target,"member":tag,"uncertain":false,"expires_days":null}],"public_claims":[],"search":null});
    let relay = Relay::start(vec![
        note("希望回复简短", None),
        note("希望详细解释并保留例子", Some("prior0")),
        json!({"changes":[],"public_claims":[],"search":null}),
    ])
    .await;
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let http = complete::client();
    let routes = relay.routes();
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: true,
        policy: config.memory.clone(),
    };
    let request = |window| Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &http,
        routes: &routes,
        search: None,
        config: &config,
        knowledge: knowledge::SourcePlan::of(&config),
        binding: binding.clone(),
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window,
        options: &options,
        related: Vec::new(),
    };
    assert_eq!(run(request(&first)).await.unwrap().members, 1);
    let old = memory::learning::entries(&temp.1, &binding.domain)
        .unwrap()
        .remove(0);
    let old_audit = learning::revert_preview(&temp.1, &old.change_id).unwrap();
    let mut second = window("我现在希望详细解释并保留例子", "member-second");
    second.speakers.insert(tag, identity.into());
    assert_eq!(run(request(&second)).await.unwrap().members, 1);
    let entries = memory::learning::entries(&temp.1, &binding.domain).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, old.id);
    assert_eq!(entries[0].revision, 2);
    assert_eq!(learning::entry(&temp.1, &old.id).unwrap(), entries[0]);
    assert_eq!(
        temp.1.read(memory::MEMORY_RECORD).unwrap().unwrap().value,
        sealed
    );
    let audit = learning::revert_preview(&temp.1, &entries[0].change_id).unwrap();
    assert!(audit
        .evidence
        .iter()
        .any(|source| source.source_id() == old_audit.evidence[0].source_id()));
    let after = memory::load_members(&temp.1).unwrap().remove(0);
    assert_eq!(before.key, after.key);
    assert_eq!(before.names, after.names);
    assert_eq!(before.facts, after.facts);
    let origin = memory_binding::origin_for_scope(&temp.1, memory::Scope::Group(1)).unwrap();
    assert!(
        memory::learning::profile_for(&temp.1, &binding.domain, &origin, identity)
            .unwrap()
            .contains("详细解释")
    );
    assert!(
        memory::learning::profile_for(&temp.1, &binding.domain, &origin, "another-person")
            .is_none()
    );
    let mut other = window("我想讨论一下回复方式", "different-member");
    for line in &mut other.log {
        line.speaker = super::super::room::Speaker::Member(super::super::room::member_label(Some(
            "another-person",
        )));
        line.observed_name =
            memory::ObservedName::new("观察昵称", memory::names::NameSource::QqNickname, line.at);
    }
    other
        .speakers
        .insert(other.log[0].speaker.label(), "another-person".into());
    assert_eq!(run(request(&other)).await.unwrap().members, 0);
    assert_eq!(learning::entry(&temp.1, &old.id).unwrap(), entries[0]);
    let requests = relay.state.seen.lock().unwrap();
    assert_eq!(requests.len(), 3);
    let input: Value =
        serde_json::from_str(requests[2]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert!(input["prior"].as_array().unwrap().is_empty());
    assert!(!requests[2].to_string().contains("希望详细解释并保留例子"));
}

fn expression_window() -> memory::ConsolidationWindow {
    let mut captured = window("今天聊聊比赛", "expression-pair");
    captured.log[18].text = "这局先休息一下".into();
    captured.log[19] = super::super::room::LogLine::member(
        captured.now,
        Some("another-person"),
        "好，攒点电再继续",
        false,
        false,
        "expression-pair-19",
    );
    captured.speakers.insert(
        captured.log[18].speaker.label(),
        "private-platform-person".into(),
    );
    captured
        .speakers
        .insert(captured.log[19].speaker.label(), "another-person".into());
    captured
}

async fn prepare_fixture(
    temp: &TestStore,
    config: &LlmConfig,
    binding: &memory_binding::MemoryBinding,
    window: &memory::ConsolidationWindow,
) -> extract::Prepared {
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let http = complete::client();
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let request = Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &http,
        routes: &[],
        search: None,
        config,
        knowledge: knowledge::SourcePlan::of(config),
        binding: binding.clone(),
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window,
        options: &options,
        related: Vec::new(),
    };
    let session = session(
        &request,
        tokio::time::Instant::now() + Duration::from_secs(20),
    )
    .await
    .unwrap();
    extract::prepare(&request, &session).await.unwrap()
}

#[tokio::test]
async fn adjacent_human_expression_is_exact_scoped_candidate_with_one_model_call() {
    let (temp, config, binding) = setup();
    let captured = expression_window();
    let relay = Relay::start(vec![json!({"changes":[],"public_claims":[],"search":null,"expression_samples":[{"cue_id":"e2","response_id":"e1"}]})]).await;
    learn_fixture(&temp, &config, &binding, &relay, &captured, None)
        .await
        .unwrap();
    let entries = learning::list(&temp.1, 100).unwrap();
    assert_eq!(entries.len(), 1);
    let entry = &entries[0];
    assert_eq!(entry.value.kind, learning::Kind::Style);
    assert_eq!(entry.value.predicate, super::super::expression::PREDICATE);
    assert_eq!(entry.value.status, learning::Status::Candidate);
    let origin = memory_binding::origin_for_scope(&temp.1, memory::Scope::Group(1)).unwrap();
    assert_eq!(
        entry.value.audience,
        learning::Audience::Conversation {
            origin: origin.clone()
        }
    );
    let sample = super::super::expression::parse(&entry.value.text).unwrap();
    assert_eq!(sample.cue, captured.log[18].text);
    assert_eq!(sample.response, captured.log[19].text);
    let sources = entry
        .value
        .evidence_ids
        .iter()
        .map(|id| learning::evidence(&temp.1, id).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(sources.len(), 2);
    assert!(
        matches!(&sources[0].source, learning::Source::Message { message_id, .. } if message_id == &captured.log[18].msg_id)
    );
    assert!(
        matches!(&sources[1].source, learning::Source::Message { message_id, .. } if message_id == &captured.log[19].msg_id)
    );
    assert!(learning::recall(
        &temp.1,
        "对话表达样例",
        &learning::Audience::Conversation { origin },
        captured.now,
        8
    )
    .unwrap()
    .is_empty());
    assert!(learning::recall(
        &temp.1,
        "对话表达样例",
        &learning::Audience::Global,
        captured.now,
        8
    )
    .unwrap()
    .is_empty());
    let seen = relay.state.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let input: Value =
        serde_json::from_str(seen[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert!(input["expression_pairs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|pair| pair["cue_id"] == "e2" && pair["response_id"] == "e1"));
    assert!(
        seen[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|message| message["content"].as_str().unwrap().chars().count())
            .sum::<usize>()
            <= extract::INPUT_CHARACTER_LIMIT as usize
    );
    assert!(!seen[0].to_string().contains("another-person"));
}

#[tokio::test]
async fn expression_pairs_exclude_rejected_rows_and_cannot_be_forged_or_promoted() {
    let (temp, config, binding) = setup();
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let valid = expression_window();
    for rejected in 0..18 {
        let mut captured = expression_window();
        match rejected {
            0 => captured.log[19].speaker = super::super::room::Speaker::Bot,
            1 => captured.log[19].speaker = super::super::room::Speaker::OtherBot,
            2 => captured.log[19].speaker = super::super::room::Speaker::Member(0),
            3 => captured.log[19].addressed = true,
            4 => captured.log[19].stop = true,
            5 => captured.log[19].notice = true,
            6 => captured.log[19].sticker = true,
            7 => captured.log[19].quote = Some(super::super::room::Quoted::default()),
            8 => captured.log[18].at = captured.log[19].at.saturating_sub(301),
            9 => captured.speakers.clear(),
            10 => captured.log[19].text = "another-person 好".into(),
            11 => captured.log[19].speaker = captured.log[18].speaker,
            12 => {
                captured.log[18].observed_name = memory::ObservedName::new(
                    "观察昵称",
                    memory::names::NameSource::QqNickname,
                    captured.now,
                );
                captured.log[19].text = "观察昵称 好".into();
            }
            13 => captured.log[19].text = "长".repeat(121),
            14 => captured.log[19].at = captured.log[18].at.saturating_sub(1),
            15 => captured.log[19].text = "参考 https://example.org".into(),
            16 => captured.log[19].operational = true,
            _ => captured.log[19].text = "先等一下\n再来".into(),
        }
        let prepared = prepare_fixture(&temp, &config, &binding, &captured).await;
        let input: Value =
            serde_json::from_str(&extract::messages(&prepared, &options)[1].content).unwrap();
        assert!(
            input.get("expression_pairs").is_none(),
            "rejected {rejected}"
        );
        let attempt = json!({"changes":[],"public_claims":[],"search":null,"expression_samples":[{"cue_id":"e2","response_id":"e1"}]});
        assert!(extract::parse(&attempt.to_string(), &prepared, &options, "test_batch").is_err());
    }
    let mut separated = expression_window();
    separated.log.insert(
        19,
        super::super::room::LogLine::member(
            separated.now,
            Some("third-person"),
            "中间插话",
            true,
            false,
            "intervening",
        ),
    );
    let prepared = prepare_fixture(&temp, &config, &binding, &separated).await;
    let input: Value =
        serde_json::from_str(&extract::messages(&prepared, &options)[1].content).unwrap();
    assert!(input.get("expression_pairs").is_none());
    let prepared = prepare_fixture(&temp, &config, &binding, &valid).await;
    let mut forged = change(r#"{"cue":"改写","response":"伪造"}"#, None);
    forged["kind"] = "style".into();
    forged["predicate"] = super::super::expression::PREDICATE.into();
    assert!(extract::parse(
        &json!({"changes":[forged],"public_claims":[],"search":null}).to_string(),
        &prepared,
        &options,
        "test_batch"
    )
    .is_err());
    let mut fit = prepared.clone();
    fit.evidence.retain(|source| source.id != "e2");
    extract::fit(&mut fit, &options, 2400);
    let input: Value = serde_json::from_str(&extract::messages(&fit, &options)[1].content).unwrap();
    assert!(input.get("expression_pairs").is_none());
}

#[tokio::test]
async fn repeated_jargon_hints_need_distinct_sources_and_never_grant_public_or_search_scope() {
    let (temp, mut config, binding) = setup();
    config.learning.public_topics.clear();
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let mut captured = expression_window();
    for (offset, text) in ["蓝火糖 真巧", "试试 蓝火糖", "蓝火糖 来了"]
        .into_iter()
        .enumerate()
    {
        captured.log[17 + offset].text = text.into();
    }
    let prepared = prepare_fixture(&temp, &config, &binding, &captured).await;
    let messages = extract::messages(&prepared, &options);
    let input: Value = serde_json::from_str(&messages[1].content).unwrap();
    assert!(input["jargon_hints"]
        .as_array()
        .unwrap()
        .iter()
        .any(|hint| hint["term"] == "蓝火糖"));
    assert!(input["search_topics"].as_array().unwrap().is_empty());
    assert!(prepared
        .evidence
        .iter()
        .all(|source| !source.public_topic && source.audience != learning::Audience::Global));
    assert!(extract::message_chars(&messages) <= extract::INPUT_CHARACTER_LIMIT as usize);
    let mut proposal = change("蓝火糖在这里是未确认用法", None);
    proposal["kind"] = "glossary".into();
    proposal["topic"] = "蓝火糖".into();
    proposal["uncertain"] = true.into();
    let parsed = extract::parse(
        &json!({"changes":[proposal],"public_claims":[],"search":null}).to_string(),
        &prepared,
        &options,
        "jargon_local",
    )
    .unwrap();
    assert_eq!(
        parsed.candidates[0].value.audience,
        learning::Audience::Community {
            domain: binding.domain.clone()
        }
    );
    assert_eq!(
        parsed.candidates[0].value.status,
        learning::Status::Candidate
    );
    for duplicate in [true, false] {
        let mut rejected = expression_window();
        rejected.log = captured.log.clone();
        if duplicate {
            rejected.log[18].msg_id = rejected.log[17].msg_id.clone();
        } else {
            rejected.log[19].speaker = rejected.log[17].speaker;
        }
        let prepared = prepare_fixture(&temp, &config, &binding, &rejected).await;
        let input: Value =
            serde_json::from_str(&extract::messages(&prepared, &options)[1].content).unwrap();
        assert!(input.get("jargon_hints").is_none());
    }
    let mut pruned = prepared;
    pruned.evidence.retain(|source| source.id != "e3");
    extract::fit(&mut pruned, &options, 2400);
    let input: Value =
        serde_json::from_str(&extract::messages(&pruned, &options)[1].content).unwrap();
    assert!(input.get("jargon_hints").is_none());
}

#[test]
fn related_reads_only_current_linked_source_and_does_not_advance_its_window() {
    use crate::danmaku_bot::{account::WriterGuard, policy};
    let (temp, _, qq) = setup();
    let mut config: crate::config::Config =
        serde_json::from_value(temp.1.read("config.json").unwrap().unwrap().value).unwrap();
    config.bililive.room = 77;
    temp.1
        .write("config.json", serde_json::to_value(&config).unwrap())
        .unwrap();
    let source_binding = (23, 1, 1, 0);
    let independent =
        memory_binding::snapshot(&temp.1, memory::Scope::Bilibili(77), source_binding).unwrap();
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let source = Arc::new(Mutex::new(
        crate::notify::conversation::participation::ParticipationBook::default(),
    ));
    let at = crate::storage::now();
    for index in 0..6 {
        source.lock().unwrap().entry_from(
            "private-platform-group",
            at,
            crate::notify::llm::room::LogLine::member(
                at,
                Some("person"),
                "APEX 故事补充",
                false,
                false,
                format!("source{index}"),
            ),
            crate::notify::conversation::participation::Signal::Skip,
            Some("person"),
        );
    }
    let weak = Arc::downgrade(&source);
    let reader: related::Reader = Arc::new(move |ids| {
        weak.upgrade()
            .map(|book| {
                book.lock()
                    .unwrap()
                    .learning_lines("private-platform-group", ids)
            })
            .unwrap_or_default()
    });
    let qq_origin = memory_binding::origin_for_scope(&temp.1, memory::Scope::Group(1)).unwrap();
    related::register(
        &memory,
        related::Registration {
            binding: qq.clone(),
            origin: qq_origin.clone(),
            message_id: "source5".into(),
            at,
            topics: related::topics("APEX 故事补充"),
        },
        reader,
    );
    let bili_origin =
        memory_binding::origin_for_scope(&temp.1, memory::Scope::Bilibili(77)).unwrap();
    assert!(related::select(
        &temp.1,
        &memory,
        &independent,
        &bili_origin,
        &related::topics("APEX"),
        at
    )
    .is_empty());
    let (mut desired, revision) = policy::load(&temp.1).unwrap();
    let learning::Domain::QqGroup { local_id, binding } = qq.domain.clone() else {
        panic!("group");
    };
    desired.memory_link = Some(policy::MemoryLink {
        room_id: 77,
        group_local_id: local_id,
        group_binding: binding,
    });
    policy::save(
        &temp.1,
        revision,
        desired,
        WriterGuard::capture(&temp.1, &config).unwrap(),
    )
    .unwrap();
    let linked =
        memory_binding::snapshot(&temp.1, memory::Scope::Bilibili(77), source_binding).unwrap();
    let selected = related::select(
        &temp.1,
        &memory,
        &linked,
        &bili_origin,
        &related::topics("APEX"),
        at,
    );
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].excerpt, "APEX 故事补充");
    let bili_lines = Arc::new(Mutex::new(vec![crate::notify::llm::room::LogLine::member(
        at,
        Some("bili-person"),
        "APEX 来自弹幕的补充",
        false,
        false,
        "local:0000000000000011:1",
    )]));
    let weak_bili = Arc::downgrade(&bili_lines);
    let bili_reader: related::Reader = Arc::new(move |ids| {
        weak_bili
            .upgrade()
            .map(|lines| {
                lines
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|line| ids.contains(&line.msg_id))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    });
    for epoch in [17, 18] {
        let message_id = format!("local:{epoch:016x}:1");
        bili_lines.lock().unwrap()[0].msg_id = message_id.clone();
        related::register(
            &memory,
            related::Registration {
                binding: linked.clone(),
                origin: bili_origin.clone(),
                message_id,
                at,
                topics: related::topics("APEX"),
            },
            Arc::clone(&bili_reader),
        );
        let selected = related::select(
            &temp.1,
            &memory,
            &qq,
            &qq_origin,
            &related::topics("APEX"),
            at,
        );
        assert_eq!(selected.len(), 1);
        assert!(
            matches!(selected[0].source,learning::Source::Message { generation, .. } if generation == epoch)
        );
    }
    let window = source
        .lock()
        .unwrap()
        .take_consolidation("private-platform-group", at + 601)
        .unwrap();
    assert_eq!(window.captured, 6);
    drop(source);
    assert!(related::select(
        &temp.1,
        &memory,
        &linked,
        &bili_origin,
        &related::topics("APEX"),
        at
    )
    .is_empty());
}
