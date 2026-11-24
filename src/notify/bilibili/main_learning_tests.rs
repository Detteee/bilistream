use super::*;
use crate::notify::{
    config::{AssistantMode, LlmModel, NotifyConfig, Provider},
    test_support::TestStore,
};
use axum::{extract::State, routing::post, Json, Router};
use serde_json::{json, Value};
use std::time::Duration;

#[path = "recovery_tests.rs"]
mod recovery;

#[derive(Clone, Default)]
struct ModelState {
    requests: Arc<Mutex<Vec<Value>>>,
    paused: Arc<Mutex<Option<tokio::sync::oneshot::Receiver<()>>>>,
    result: Arc<Mutex<Option<Value>>>,
    sends: Arc<AtomicU64>,
}

struct Model {
    base: String,
    state: ModelState,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Model {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Model {
    async fn start() -> Self {
        crate::install_crypto_provider();
        let state = ModelState::default();
        let app = Router::new()
            .route("/chat/completions", post(|State(state): State<ModelState>, Json(body): Json<Value>| async move {
                state.requests.lock().unwrap().push(body);
                let paused = state.paused.lock().unwrap().take();
                if let Some(paused) = paused {
                    let _ = paused.await;
                }
                let result = state.result.lock().unwrap().clone().unwrap_or_else(|| json!({"proposals":[{"kind":"fact","content":{"subject":"测试活动","statement":"周六开展","qualifiers":["观众讨论"],"retrieval_phrases":[]},"sources":[{"id":"m0","quote":"测试活动：周六开展"}],"replaces":null}],"lookup":null}));
                Json(json!({"choices":[{"message":{"role":"assistant","content":result.to_string()},"finish_reason":"stop"}],
                    "usage":{"prompt_tokens":100,"completion_tokens":20,"total_tokens":120}}))
            }))
            .route("/send", post(|State(state): State<ModelState>| async move {
                state.sends.fetch_add(1, Ordering::Relaxed);
                Json(json!({"code":0,"message":""}))
            }))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { base, state, task }
    }

    async fn wait_for_request(&self) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while self.state.requests.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("actual learning HTTP request");
    }
}

fn fixture(model: &Model, mode: AssistantMode) -> (TestStore, Context) {
    let temporary = TestStore::new("bili-main-learning");
    let mut cfg = crate::test_support::config("main-learning", 1);
    cfg.cluster.enabled = false;
    cfg.bililive.room = 42;
    cfg.bililive.credentials = crate::config::Credentials {
        sessdata: "main-session".into(),
        bili_jct: "main-csrf".into(),
        dede_user_id: "111".into(),
        ..Default::default()
    };
    temporary
        .1
        .write("config.json", serde_json::to_value(&cfg).unwrap())
        .unwrap();
    let mut config = NotifyConfig {
        enabled: true,
        ..Default::default()
    };
    config.qq.app_id = "123456789".into();
    config.llm.enabled = true;
    config.llm.aliases = vec!["小助手".into()];
    config.llm.reply_routes = vec![crate::notify::config::ModelRoute {
        provider_id: "p1".into(),
        model_id: "learning-test".into(),
    }];
    config.llm.providers = vec![Provider {
        id: "p1".into(),
        models: vec![LlmModel {
            id: "learning-test".into(),
            max_tokens: 2048,
            ..Default::default()
        }],
        ..Default::default()
    }];
    store::save_providers(
        &temporary.1,
        &config,
        None,
        vec![store::LlmProvider::new(
            "p1",
            &model.base,
            "synthetic-model-key",
        )],
        None,
    )
    .unwrap();
    set_mode(&temporary.1, &cfg, mode);
    let settings = Arc::new(store::SettingsReader::new(Arc::clone(&temporary.1)));
    let permit = authority::Permit::new(
        Arc::clone(&temporary.1),
        Arc::clone(&settings),
        authority::PermitIdentity::read(&settings).unwrap(),
        Some(Arc::new(cfg.clone())),
        permit_evidence(),
    )
    .assistant();
    assert!(permit.is_current());
    let context = Context {
        permit,
        store: Arc::clone(&temporary.1),
        settings,
        memory: Arc::new(Mutex::new(llm::memory::Memory::new())),
        images: Default::default(),
        http: llm::complete::client(),
        cfg: Arc::new(cfg),
    };
    (temporary, context)
}

fn permit_evidence() -> authority::PermitEvidence {
    authority::PermitEvidence {
        profile: crate::notify::bot_profile::Status {
            text_data_current: true,
            ..Default::default()
        },
        recovery: Default::default(),
        capable: true,
        credentials_ready: true,
        gateway: true,
        recovery_secs: 0,
        fallback_since: None,
        now: now(),
        observed_at: std::time::Instant::now(),
    }
}

fn set_mode(store: &Store, cfg: &crate::config::Config, mode: AssistantMode) {
    let (mut policy, revision) = policy::load(store).unwrap();
    policy.mode = Some(mode);
    policy::save(
        store,
        revision,
        policy,
        account::WriterGuard::capture(store, cfg).unwrap(),
    )
    .unwrap();
}

async fn observe(room: &Arc<Mutex<Room>>, alive: &Arc<AtomicBool>) {
    for index in 0..65 {
        let info = json!([
            [],
            format!("测试活动：周六开展，消息{index}"),
            [222, "直播间观众"]
        ]);
        let mut event = crate::danmaku_bot::events::parse(42, &info, now()).unwrap();
        event.message_id = Some(format!("main-learning-{index}"));
        if index == 64 {
            event.uid = Some(111);
            event.name = "主播".into();
            event.ambiguous_self = true;
        }
        session::handle(room, event.into(), alive).await;
    }
}

async fn settled(room: &Arc<Mutex<Room>>) {
    let task = room
        .lock()
        .unwrap()
        .consolidation
        .clone()
        .expect("consolidation task admitted");
    tokio::time::timeout(Duration::from_secs(10), async {
        while !task.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("learning task settles");
}

#[tokio::test]
async fn main_learn_observes_human_messages_and_runs_learning_http_without_chat() {
    let model = Model::start().await;
    let (temporary, context) = fixture(&model, AssistantMode::Learn);
    let room = Arc::new(Mutex::new(Room::default()));
    let alive = Arc::new(AtomicBool::new(true));
    TEST_CONTEXT
        .scope(context.clone(), async {
            observe(&room, &alive).await;
            let (observed, memory) = progress(&room.lock().unwrap(), now());
            assert_eq!(observed, json!({"messages":65,"replies":0,"judged":0}));
            assert_eq!(memory["pending"], 64);
            assert!(model.state.requests.lock().unwrap().is_empty());
            assert!(room.lock().unwrap().flight.is_none());
            assert!(room.lock().unwrap().pending.is_none());
            let transcript = room.lock().unwrap().book.transcript(
                &group(42),
                "",
                now(),
                llm::room::TranscriptBudget::default(),
            );
            assert!(transcript
                .said
                .iter()
                .any(|row| row.line.msg_id == "main-learning-64"
                    && matches!(row.line.speaker, llm::room::Speaker::Member(_))));
            let members = llm::memory::bilibili::view(&temporary.1, 42).unwrap();
            assert_eq!(members["members"][0]["display_name"], "直播间观众");
            maintenance(&room, &alive).await;
            settled(&room).await;
            let runs = llm::learner::storage::catalogue(&temporary.1, &Default::default()).unwrap();
            assert_eq!(runs.items.len(), 1);
            assert_eq!(runs.items[0].model_attempts, 1);
            assert_eq!(runs.items[0].received, 64);
            assert_eq!(runs.items[0].admitted, 64);
            let items = llm::learned::catalogue(&temporary.1, &Default::default())
                .unwrap()
                .items;
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].state, llm::learned::State::Pending);
            let (observed, memory) = progress(&room.lock().unwrap(), now());
            assert_eq!(observed["replies"], 0);
            assert_eq!(observed["judged"], 0);
            assert_eq!(memory["pending"], 0);
            assert_eq!(memory["outcome"], "ok");
            assert_eq!(model.state.requests.lock().unwrap().len(), 1);
            let mut correction = crate::danmaku_bot::events::parse(
                42,
                &json!([[], "不要说固定附句", [111, "主播"]]),
                now(),
            )
            .unwrap();
            correction.message_id = Some("main-owner-correction".into());
            transport::TEST_REQUEST
                .scope(
                    transport::TestRequest {
                        store: Arc::clone(&temporary.1),
                        cfg: (*context.cfg).clone(),
                        url: format!("{}/send", model.base),
                    },
                    session::handle(&room, correction.into(), &alive),
                )
                .await;
            assert!(
                !llm::behavior::snapshot(&temporary.1, llm::memory::Scope::Bilibili(42))
                    .unwrap()
                    .allows("固定附句")
            );
            assert_eq!(model.state.sends.load(Ordering::Relaxed), 0);
            assert_eq!(model.state.requests.lock().unwrap().len(), 1);
        })
        .await;
}

#[tokio::test]
async fn learning_publication_does_not_cancel_its_own_consolidation() {
    for empty in [true, false] {
        let model = Model::start().await;
        if empty {
            *model.state.result.lock().unwrap() = Some(json!({"proposals":[],"lookup":null}));
        }
        let (temporary, context) = fixture(&model, AssistantMode::Learn);
        let (release, paused) = tokio::sync::oneshot::channel();
        *model.state.paused.lock().unwrap() = Some(paused);
        TEST_CONTEXT
            .scope(context.clone(), async {
                let room = Arc::new(Mutex::new(Room::default()));
                let alive = Arc::new(AtomicBool::new(true));
                observe(&room, &alive).await;
                maintenance(&room, &alive).await;
                model.wait_for_request().await;
                let task = room.lock().unwrap().consolidation.clone().unwrap();

                // Freeze publishes text_pending before acquiring its SQL writer.
                // Hold that admission so maintenance deterministically observes
                // the learner's own publication gap rather than relying on a tick.
                let mut writer = llm::knowledge::open(&temporary.1).unwrap();
                let transaction = writer
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                    .unwrap();
                release.send(()).unwrap();
                tokio::time::timeout(Duration::from_secs(5), async {
                    while !context
                        .settings
                        .load()
                        .unwrap()
                        .bot_profile
                        .as_ref()
                        .is_some_and(|meta| meta.text_pending)
                    {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                })
                .await
                .expect("freeze reached its pending publication");
                assert!(resolve(&alive).is_none(), "ordinary execution stays closed");
                maintenance(&room, &alive).await;
                drop(transaction);
                drop(writer);
                tokio::time::timeout(Duration::from_secs(10), async {
                    while !task.is_finished() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("original learning flight settles");
                // A cancelled async owner can leave its blocking freeze finishing.
                // Join the publication boundary before inspecting durable results.
                let store = Arc::clone(&temporary.1);
                tokio::task::spawn_blocking(move || {
                    drop(llm::knowledge::replication::publication(&store).unwrap());
                })
                .await
                .unwrap();

                let runs =
                    llm::learner::storage::catalogue(&temporary.1, &Default::default()).unwrap();
                assert_eq!(runs.items.len(), 1);
                assert!(
                    runs.items[0].finished_at.is_some(),
                    "{empty}: final accounting completed"
                );
                assert_eq!(runs.items[0].model_attempts, 1);
                assert_eq!(runs.items[0].pending_ids.len(), usize::from(!empty));
                assert_eq!(
                    runs.items[0].outcome,
                    if empty {
                        llm::learner::storage::Outcome::Empty
                    } else {
                        llm::learner::storage::Outcome::Proposed
                    }
                );
                let (observed, memory) = progress(&room.lock().unwrap(), now());
                assert_eq!(observed["messages"], 65);
                assert_eq!(memory["pending"], 0);
                assert_eq!(memory["outcome"], "ok");
                assert_eq!(model.state.requests.lock().unwrap().len(), 1);
                assert_eq!(model.state.sends.load(Ordering::Relaxed), 0);
            })
            .await;
    }
}

#[tokio::test]
async fn completed_publication_between_resolution_and_suspend_preserves_learning() {
    let model = Model::start().await;
    let (temporary, context) = fixture(&model, AssistantMode::Learn);
    let (release_model, paused) = tokio::sync::oneshot::channel();
    *model.state.paused.lock().unwrap() = Some(paused);
    TEST_CONTEXT
        .scope(context.clone(), async {
            let room = Arc::new(Mutex::new(Room::default()));
            let alive = Arc::new(AtomicBool::new(true));
            observe(&room, &alive).await;
            maintenance(&room, &alive).await;
            model.wait_for_request().await;

            let (pending, pending_rx) = tokio::sync::oneshot::channel();
            let (release_publication, publication_rx) = std::sync::mpsc::channel();
            let store = Arc::clone(&temporary.1);
            let publication = tokio::task::spawn_blocking(move || {
                llm::knowledge::replication::edit_with(&store, |_| {
                    pending.send(()).unwrap();
                    publication_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                    Ok::<_, llm::knowledge::Error>(())
                })
            });
            pending_rx.await.unwrap();
            assert!(resolve(&alive).is_none());
            release_publication.send(()).unwrap();
            publication.await.unwrap().unwrap();
            assert!(resolve(&alive).is_some());
            // Exercise the stale unavailable branch after publication completed.
            room.lock().unwrap().suspend_unavailable();
            assert!(room.lock().unwrap().consolidation.is_some());
            release_model.send(()).unwrap();
            settled(&room).await;
            let runs = llm::learner::storage::catalogue(&temporary.1, &Default::default()).unwrap();
            assert_eq!(runs.items.len(), 1);
            assert!(runs.items[0].finished_at.is_some());
            assert_eq!(model.state.requests.lock().unwrap().len(), 1);
            assert_eq!(progress(&room.lock().unwrap(), now()).1["pending"], 0);
        })
        .await;
}

#[tokio::test]
async fn pending_learning_publication_does_not_hide_revocation() {
    for change in ["holder", "account", "policy", "identity"] {
        let model = Model::start().await;
        let (temporary, context) = fixture(&model, AssistantMode::Learn);
        let (release, paused) = tokio::sync::oneshot::channel();
        *model.state.paused.lock().unwrap() = Some(paused);
        TEST_CONTEXT
            .scope(context.clone(), async {
                let room = Arc::new(Mutex::new(Room::default()));
                let alive = Arc::new(AtomicBool::new(true));
                observe(&room, &alive).await;
                maintenance(&room, &alive).await;
                model.wait_for_request().await;
                let task = room.lock().unwrap().consolidation.clone().unwrap();
                let mut writer = llm::knowledge::open(&temporary.1).unwrap();
                let transaction = writer
                    .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
                    .unwrap();
                release.send(()).unwrap();
                tokio::time::timeout(Duration::from_secs(5), async {
                    while !context
                        .settings
                        .load()
                        .unwrap()
                        .bot_profile
                        .as_ref()
                        .is_some_and(|meta| meta.text_pending)
                    {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                })
                .await
                .expect("freeze reached its pending publication");
                match change {
                    "holder" => context.permit.revoke(),
                    "account" => {
                        temporary
                            .1
                            .write("cookies.json", json!({"changed":true}))
                            .unwrap();
                    }
                    "policy" => {
                        // Model a committed policy revision arriving while the
                        // knowledge database's writer is still held.
                        let policy = temporary.1.read(policy::RECORD).unwrap().unwrap();
                        temporary.1.write(policy::RECORD, policy.value).unwrap();
                    }
                    "identity" => {
                        let mut meta = temporary
                            .1
                            .read(crate::notify::bot_profile::RECORD)
                            .unwrap()
                            .unwrap()
                            .value;
                        meta["send_revision"] =
                            (meta["send_revision"].as_u64().unwrap() + 1).into();
                        temporary
                            .1
                            .write(crate::notify::bot_profile::RECORD, meta)
                            .unwrap();
                    }
                    _ => unreachable!(),
                }
                maintenance(&room, &alive).await;
                assert!(room.lock().unwrap().consolidation.is_none(), "{change}");
                assert!(
                    room.lock().unwrap().consolidation_current.is_none(),
                    "{change}"
                );
                drop(transaction);
                drop(writer);
                tokio::time::timeout(Duration::from_secs(10), async {
                    while !task.is_finished() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("revoked learning flight settles");
                let store = Arc::clone(&temporary.1);
                tokio::task::spawn_blocking(move || {
                    drop(llm::knowledge::replication::publication(&store).unwrap());
                })
                .await
                .unwrap();
                assert!(
                    llm::learned::catalogue(&temporary.1, &Default::default())
                        .unwrap()
                        .items
                        .is_empty(),
                    "{change}"
                );
                assert_eq!(room.lock().unwrap().book.consolidating(), 0, "{change}");
                assert_eq!(model.state.requests.lock().unwrap().len(), 1, "{change}");
                assert_eq!(model.state.sends.load(Ordering::Relaxed), 0, "{change}");
            })
            .await;
    }
}

#[tokio::test]
async fn main_off_and_participate_never_observe_or_admit_model_work() {
    let model = Model::start().await;
    for mode in [AssistantMode::Off, AssistantMode::Participate] {
        let (temporary, context) = fixture(&model, mode);
        TEST_CONTEXT
            .scope(context, async {
                let room = Arc::new(Mutex::new(Room::default()));
                let alive = Arc::new(AtomicBool::new(true));
                assert!(resolve(&alive).is_none());
                observe(&room, &alive).await;
                maintenance(&room, &alive).await;
                let (observed, memory) = progress(&room.lock().unwrap(), now());
                assert_eq!(observed["messages"], 0);
                assert_eq!(memory["pending"], 0);
                assert!(room.lock().unwrap().consolidation.is_none());
                assert!(
                    llm::memory::bilibili::view(&temporary.1, 42).unwrap()["members"]
                        .as_array()
                        .unwrap()
                        .is_empty()
                );
                assert!(model.state.requests.lock().unwrap().is_empty());
            })
            .await;
    }
}

#[tokio::test]
async fn main_learning_mode_account_and_holder_changes_discard_late_model_results() {
    for change in ["off", "participate", "account", "holder"] {
        let model = Model::start().await;
        let (temporary, context) = fixture(&model, AssistantMode::Learn);
        let (release, paused) = tokio::sync::oneshot::channel();
        *model.state.paused.lock().unwrap() = Some(paused);
        TEST_CONTEXT
            .scope(context.clone(), async {
                let room = Arc::new(Mutex::new(Room::default()));
                let alive = Arc::new(AtomicBool::new(true));
                observe(&room, &alive).await;
                let (_, _, _, current) = resolve(&alive).unwrap();
                maintenance(&room, &alive).await;
                model.wait_for_request().await;
                match change {
                    "off" => set_mode(&temporary.1, &context.cfg, AssistantMode::Off),
                    "participate" => {
                        set_mode(&temporary.1, &context.cfg, AssistantMode::Participate)
                    }
                    "account" => {
                        temporary
                            .1
                            .write("cookies.json", json!({"changed":true}))
                            .unwrap();
                    }
                    "holder" => context.permit.revoke(),
                    _ => unreachable!(),
                }
                assert!(!current());
                release.send(()).unwrap();
                settled(&room).await;
                assert!(
                    llm::learned::catalogue(&temporary.1, &Default::default())
                        .unwrap()
                        .items
                        .is_empty(),
                    "{change}"
                );
                assert_eq!(room.lock().unwrap().book.consolidating(), 0);
                assert_eq!(model.state.requests.lock().unwrap().len(), 1);
                assert_eq!(model.state.sends.load(Ordering::Relaxed), 0);
            })
            .await;
    }
}
