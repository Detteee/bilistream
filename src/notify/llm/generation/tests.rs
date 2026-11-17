use super::*;
use crate::notify::config::{LlmConfig, LlmModel, Provider};
use crate::notify::test_support::TestStore;
use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct Relay {
    plan: ReplyPlan,
    requests: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Relay {
    async fn start(status: StatusCode) -> Self {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let state = (Arc::clone(&requests), status);
        let app = Router::new()
            .route(
                "/chat/completions",
                post(
                    |State((requests, status)): State<(Arc<Mutex<Vec<Value>>>, StatusCode)>,
                     Json(request): Json<Value>| async move {
                        requests.lock().unwrap().push(request);
                        (
                            status,
                            Json(json!({"choices":[{"message":{"content":"合成回答"}}]})),
                        )
                    },
                ),
            )
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let model = LlmModel {
            id: "guard-fixture".into(),
            max_tokens: 512,
            context_window: 8192,
            ..Default::default()
        };
        let plan = ReplyPlan {
            reply: vec![Route::new(
                &Provider::default(),
                crate::notify::store::LlmProvider::new("guard-fixture", &endpoint, "fixture-key"),
                model,
            )],
            vision: None,
        };
        Self {
            plan,
            requests,
            task,
        }
    }
}

async fn generate(
    store: &Arc<Store>,
    plan: &ReplyPlan,
    calls: Arc<AtomicUsize>,
    admitted: Arc<AtomicBool>,
) -> Result<Output, Error> {
    crate::install_crypto_provider();
    let http = reqwest::Client::builder()
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let memory = Arc::new(Mutex::new(memory::Memory::new()));
    let lease = memory::Memory::begin(&memory, memory::Scope::Direct).unwrap();
    let config = LlmConfig::default();
    let sources = knowledge::SourcePlan::of(&config);
    let transcript = room::Transcript::default();
    let request = Request {
        http: &http,
        plan,
        deadline: tokio::time::Instant::now() + complete::REQUEST_TIMEOUT,
        store,
        memory: &memory,
        lease: &lease,
        live: None,
        user_text: "请给出合成回答",
        trigger: Trigger::NameHit,
        purpose: decide::Purpose::Conversation,
        usage_context: None,
        speaker: None,
        members: false,
        image_url: None,
        group_image: None,
        pins: &[],
        sources: &sources,
        transcript: &transcript,
        quote: None,
        rich: None,
        brief: None,
        sticker_hints: &[],
        search: None,
        tools_cfg: &config.tools,
        now: crate::storage::now(),
        memory_cfg: &config.memory,
        force_followup: false,
        output_units: None,
    };
    Box::pin(run(&request, move || {
        calls.fetch_add(1, Ordering::SeqCst);
        admitted.load(Ordering::Acquire)
    }))
    .await
}

fn adopted_document(store: &Store) -> knowledge::DocMeta {
    knowledge::create_document(
        store,
        knowledge::DocDraft {
            title: "回答规则".into(),
            filename: "guard-fixture.md".into(),
            body: "合成回答需要使用已经确认的资料。".into(),
            scope: knowledge::Scope::all(),
            kind: knowledge::DocKind::Document,
        },
    )
    .unwrap()
}

fn change_unrelated_document(store: &Store) {
    knowledge::upload(
        store,
        "schedule.md",
        "活动日程",
        "本周活动安排在周末。".as_bytes(),
        knowledge::Scope::all(),
    )
    .unwrap();
}

fn change_adopted_document(store: &Store, document: knowledge::DocMeta) {
    knowledge::save_document(
        store,
        &document.id,
        document.revision,
        knowledge::DocDraft {
            title: document.title,
            filename: document.filename,
            body: "合成回答需要再次确认已经更新的资料。".into(),
            scope: document.scope,
            kind: document.kind,
        },
    )
    .unwrap();
}

#[tokio::test]
async fn successful_context_guard_excludes_admission_and_keeps_semantic_revocation() {
    let fixture = TestStore::new("generation-success-guard");
    let document = adopted_document(&fixture.1);
    let relay = Relay::start(StatusCode::OK).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let admitted = Arc::new(AtomicBool::new(true));
    let Ok(output) = generate(
        &fixture.1,
        &relay.plan,
        Arc::clone(&calls),
        Arc::clone(&admitted),
    )
    .await
    else {
        panic!("the real model HTTP response must produce an answer");
    };
    assert_eq!(output.text, "合成回答");
    assert!(!output.picture_seen);
    assert_eq!(relay.requests.lock().unwrap().len(), 1);
    assert!(relay.requests.lock().unwrap()[0]["messages"]
        .to_string()
        .contains("合成回答需要使用已经确认的资料。"));
    let before = calls.load(Ordering::SeqCst);
    assert!((output.context_guard)());
    assert_eq!(calls.load(Ordering::SeqCst), before);
    admitted.store(false, Ordering::Release);
    assert!((output.context_guard)());
    assert_eq!(calls.load(Ordering::SeqCst), before);
    change_unrelated_document(&fixture.1);
    assert!((output.context_guard)());
    assert_eq!(calls.load(Ordering::SeqCst), before);
    change_adopted_document(&fixture.1, document);
    assert!(!(output.context_guard)());
}

#[tokio::test]
async fn failed_generation_guard_checks_admission_once_and_keeps_semantic_revocation() {
    let fixture = TestStore::new("generation-failure-guard");
    let document = adopted_document(&fixture.1);
    let relay = Relay::start(StatusCode::BAD_GATEWAY).await;
    let calls = Arc::new(AtomicUsize::new(0));
    let admitted = Arc::new(AtomicBool::new(true));
    let Err(Error::Model { fail, current }) = generate(
        &fixture.1,
        &relay.plan,
        Arc::clone(&calls),
        Arc::clone(&admitted),
    )
    .await
    else {
        panic!("the real model HTTP failure must retain its fallback guard");
    };
    assert_eq!(fail, complete::Fail::Http(502));
    assert_eq!(relay.requests.lock().unwrap().len(), 1);
    assert!(relay.requests.lock().unwrap()[0]["messages"]
        .to_string()
        .contains("合成回答需要使用已经确认的资料。"));
    let before = calls.load(Ordering::SeqCst);
    assert!(current());
    assert_eq!(calls.load(Ordering::SeqCst), before + 1);
    admitted.store(false, Ordering::Release);
    assert!(!current());
    assert_eq!(calls.load(Ordering::SeqCst), before + 2);
    admitted.store(true, Ordering::Release);
    change_unrelated_document(&fixture.1);
    assert!(current());
    assert_eq!(calls.load(Ordering::SeqCst), before + 3);
    change_adopted_document(&fixture.1, document);
    assert!(!current());
    assert_eq!(calls.load(Ordering::SeqCst), before + 4);
}
