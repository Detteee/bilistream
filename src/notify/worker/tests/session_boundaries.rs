//! Real worker/HTTP regressions for scene truth and private binding lifetimes.
use super::*;
use tokio::sync::{mpsc, Notify};

#[path = "character_profiles.rs"]
mod character_profiles;

const NEW_ADMIN: &str = "SYNTHETICNEWADMIN000000000000001";
const OLD_HISTORY: &str = "旧管理员独有的合成私聊记录";

fn bind(store: &Store, recipient: Option<&str>, now: u64) {
    let revision = store::load_openid(store).unwrap().revision;
    store::write_openid(
        store,
        OpenidWrite {
            change: recipient.map_or(OpenidChange::Clear, |id| OpenidChange::Set {
                value: zeroize::Zeroizing::new(id.to_owned()),
                via: "manual",
            }),
            expected: Some(revision),
            writer: "solo".into(),
            now,
        },
    )
    .unwrap();
}

fn private_for(recipient: &str, content: &str, id: &str, now: u64) -> GatewayEvent {
    GatewayEvent::C2c {
        rich: None,
        openid: recipient.into(),
        msg_id: id.into(),
        content: content.into(),
        attachment: None,
        at: now,
    }
}

async fn private_done(worker: &Worker) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while worker
            .direct_task
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("private reply must finish");
}

#[tokio::test]
async fn actual_private_and_group_requests_carry_distinct_trusted_scenes() {
    for (author, prior) in [
        (None, false),
        (Some("synthetic-author"), false),
        (Some("synthetic-author"), true),
    ] {
        let mock = MockQq::start().await;
        let relay = Relay::start([(200, answer("收到私聊")), (200, answer("收到群聊"))]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        tick_the_assistant(&store);
        let (mut worker, now) = worker_with(&store).await;
        if prior {
            worker.llm_memory.lock().unwrap().remember(
                memory::Scope::Direct,
                "私聊历史哨兵",
                "私聊旧回答",
                now,
            );
            worker
                .handle_gateway_event(chat("群聊历史哨兵", "prior-group", now))
                .await;
        }
        worker
            .handle_gateway_event(private("我们现在在哪儿聊天", "scene-direct", now))
            .await;
        private_done(&worker).await;
        let mut group = at("我们现在在哪儿聊天", "scene-group", now);
        if let GatewayEvent::GroupAt { author: slot, .. } = &mut group {
            *slot = author.map(str::to_owned);
        }
        worker.handle_gateway_event(group).await;
        assert_eq!(wait_messages(&mock, 2).await.len(), 2);
        let requests = relay.requests();
        let direct = &requests[0].1;
        let group = &requests[1].1;
        assert!(direct["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("当前场景：QQ 一对一私聊"));
        assert!(group["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("当前场景：QQ 群聊"));
        assert!(!direct["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("群里不是每句话都对你说"));
        assert_eq!(
            direct["messages"].as_array().unwrap().last().unwrap()["content"],
            "我们现在在哪儿聊天"
        );
        let dm_text = direct.to_string();
        let group_text = group.to_string();
        assert!(!dm_text.contains("群聊历史哨兵"));
        assert!(!group_text.contains("私聊历史哨兵"));
        assert_eq!(dm_text.contains("私聊历史哨兵"), prior);
        for text in [dm_text, group_text] {
            for id in [OPENID, GROUP, "synthetic-author"] {
                assert!(!text.contains(id));
            }
        }
    }
}

#[tokio::test]
async fn binding_changes_reset_private_state_while_benign_saves_and_groups_survive() {
    for change in ["replace", "same", "clear", "appid"] {
        let mock = MockQq::start().await;
        let relay = Relay::start([(200, answer("新绑定的答复"))]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        tick_the_assistant(&store);
        let (mut worker, now) = worker_with(&store).await;
        worker.llm_memory.lock().unwrap().remember(
            memory::Scope::Direct,
            OLD_HISTORY,
            "旧回答",
            now,
        );
        let direct = memory::Memory::begin(&worker.llm_memory, memory::Scope::Direct).unwrap();
        let group = memory::Memory::begin(&worker.llm_memory, memory::Scope::Group(1)).unwrap();
        worker
            .llm_memory
            .lock()
            .unwrap()
            .note_said(memory::Scope::Group(1), "group-retained");
        worker.reload_settings();
        let providers = store::load_llm_providers(&store).unwrap().0;
        store::save_llm_providers(&store, providers, None).unwrap();
        worker.reload_settings();
        assert!(direct.is_current());
        assert!(worker
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Direct, now)[0]
            .0
            .contains(OLD_HISTORY));
        match change {
            "replace" => bind(&store, Some(NEW_ADMIN), now),
            "same" => bind(&store, Some(OPENID), now),
            "clear" => bind(&store, None, now),
            "appid" => {
                let (mut cfg, revision) = store::load_config(&store).unwrap();
                cfg.qq.app_id = "9876543210".into();
                store::save_config(&store, &cfg, revision).unwrap();
            }
            _ => unreachable!(),
        }
        worker.control_unknown.direct = now + 3600;
        worker.control_unknown.talk = now + 3600;
        worker.reload_settings();
        assert_eq!(worker.control_unknown.direct, 0);
        assert_eq!(worker.control_unknown.talk, now + 3600);
        assert!(!direct.is_current(), "{change}");
        assert!(group.is_current());
        assert!(worker
            .llm_memory
            .lock()
            .unwrap()
            .was_said(memory::Scope::Group(1), "group-retained"));
        assert!(worker
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Direct, now)
            .is_empty());
        if matches!(change, "clear" | "appid") {
            bind(&store, Some(NEW_ADMIN), now + 1);
            worker.reload_settings();
        }
        let recipient = if change == "same" { OPENID } else { NEW_ADMIN };
        // Retired slot is available immediately while both old leases exist.
        worker
            .handle_gateway_event(private_for(recipient, "你好", "new-binding", now + 1))
            .await;
        drop(direct);
        assert_eq!(wait_messages(&mock, 1).await.len(), 1);
        private_done(&worker).await;
        let text = relay.requests()[0].1.to_string();
        assert!(!text.contains(OLD_HISTORY));
        assert_eq!(mock.messages()[0].0, recipient);
        assert!(group.is_current());
        drop(group);
    }
}

#[derive(Clone)]
struct BarrierState {
    hold: &'static str,
    response: (u16, Value),
    observed: mpsc::UnboundedSender<String>,
    release: Arc<Notify>,
    requests: Arc<Mutex<Vec<Value>>>,
}

struct BarrierServer {
    base: String,
    observed: mpsc::UnboundedReceiver<String>,
    release: Arc<Notify>,
    requests: Arc<Mutex<Vec<Value>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for BarrierServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl BarrierServer {
    async fn start(hold: &'static str, response: (u16, Value)) -> Self {
        let (observed, rx) = mpsc::unbounded_channel();
        let release = Arc::new(Notify::new());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let state = BarrierState {
            hold,
            response,
            observed,
            release: Arc::clone(&release),
            requests: Arc::clone(&requests),
        };
        let app = Router::new()
            .route("/chat/completions", post(barrier_request))
            .route("/image.webp", axum::routing::get(barrier_request))
            .route("/app/getAppAccessToken", post(barrier_request))
            .route("/v2/users/{id}/messages", post(barrier_request))
            .route("/v2/groups/{id}/messages", post(barrier_request))
            .route("/v2/groups/{id}/files", post(barrier_request))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base,
            observed: rx,
            release,
            requests,
            task,
        }
    }
    async fn request(&mut self) -> String {
        self.request_with_diagnostics(|| Value::Null).await
    }
    async fn request_with_diagnostics(&mut self, diagnose: impl FnOnce() -> Value) -> String {
        tokio::time::timeout(Duration::from_secs(3), self.observed.recv())
            .await
            .unwrap_or_else(|error| panic!("barrier request must arrive: {error}; {}", diagnose()))
            .unwrap()
    }
}

async fn barrier_request(State(state): State<BarrierState>, uri: Uri, body: Bytes) -> Response {
    let path = uri.path().to_string();
    if path == "/chat/completions" {
        state
            .requests
            .lock()
            .unwrap()
            .push(serde_json::from_slice(&body).unwrap());
    }
    state.observed.send(path.clone()).unwrap();
    if path.contains(state.hold) {
        state.release.notified().await;
    }
    if path.ends_with("image.webp") {
        return (
            [("content-type", "image/webp")],
            include_bytes!("../../llm/picture/fixtures/zero6.webp").as_slice(),
        )
            .into_response();
    }
    let (status, body) = if path.ends_with("getAppAccessToken") {
        (
            200,
            json!({"access_token":"synthetic-session-token","expires_in":"7200"}),
        )
    } else {
        state.response
    };
    (StatusCode::from_u16(status).unwrap(), axum::Json(body)).into_response()
}

fn group_mode(store: &Store, mode: crate::notify::config::AssistantMode) {
    let (mut config, revision) = store::load_config(store).unwrap();
    config.llm.group_modes.insert(1, mode);
    store::save_config(store, &config, revision).unwrap();
}

async fn group_done(worker: &Worker) {
    group_done_with_diagnostics(worker, || Value::Null).await;
}

async fn group_done_with_diagnostics(worker: &Worker, diagnose: impl FnOnce() -> Value) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while memory::Memory::scope_busy(&worker.llm_memory, memory::Scope::Group(1)) {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|error| panic!("group reply must finish: {error}; {}", diagnose()));
}

async fn install_forbidden(store: &Arc<Store>, text: &str, operation: &str) {
    use crate::notify::llm::behavior::{self, CorrectionInput};
    let (_, revision) = store::load_config(store).unwrap();
    behavior::set_administrator(
        store,
        memory::Scope::Group(1),
        "TRUSTEDGROUPADMIN1",
        "测试管理员",
        revision.unwrap(),
        false,
    )
    .unwrap();
    assert_eq!(
        behavior::correct_receipt(CorrectionInput {
            store: Arc::clone(store),
            scope: memory::Scope::Group(1),
            actor: "TRUSTEDGROUPADMIN1".into(),
            broadcaster: None,
            message_id: operation.into(),
            text: format!("不要说{text}"),
            current: Arc::new(|| true),
            publication_current: Arc::new(|| true),
        })
        .await,
        Some(behavior::Receipt::Saved)
    );
}

#[tokio::test]
async fn forbidden_expression_blocks_all_chunks_and_failure_fallback_before_qq_request() {
    for failed in [false, true] {
        let mock = MockQq::start().await;
        let text = format!("{}固定附句{}", "甲".repeat(1198), "乙".repeat(300));
        let relay = Relay::start([(if failed { 400 } else { 200 }, answer(&text))]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        tick_the_assistant(&store);
        install_forbidden(
            &store,
            if failed {
                crate::notify::llm::FAILED_LINE
            } else {
                "固定附句"
            },
            "install_rule",
        )
        .await;
        let (mut worker, now) = worker_with(&store).await;
        worker
            .handle_gateway_event(at("请详细回答", "blocked-logical-reply", now))
            .await;
        group_done(&worker).await;
        assert_eq!(relay.calls(), 1);
        assert!(
            mock.messages().is_empty(),
            "full logical text is checked before any chunk or fallback"
        );
    }
}

#[tokio::test]
async fn forbidden_expression_checks_transport_clipping_after_link_rendering() {
    let mock = MockQq::start().await;
    let text = format!("example.com{}", "甲".repeat(1500));
    let parts = crate::notify::format::chunk(&text, crate::notify::format::CHUNK_CHARS);
    assert!(
        group_send::passive_text(&parts[0], crate::notify::format::CHUNK_CHARS)
            .unwrap()
            .contains('…')
    );
    let relay = Relay::start([(200, answer(&text))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    install_forbidden(&store, "…", "block_clip_marker").await;
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(at("请详细回答", "blocked-clipped-reply", now))
        .await;
    group_done(&worker).await;
    assert_eq!(relay.calls(), 1);
    assert!(mock.messages().is_empty());
}

#[tokio::test]
async fn changing_rule_during_token_wait_or_after_first_chunk_blocks_remaining_requests() {
    for hold in ["getAppAccessToken", "/messages"] {
        let mock = MockQq::start().await;
        let relay = Relay::start([(
            200,
            answer(&format!("{}\n{}", "甲".repeat(1000), "乙".repeat(1000))),
        )])
        .await;
        let mut barrier = BarrierServer::start(hold, (200, json!({"id":"first"}))).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        tick_the_assistant(&store);
        crate::notify::groups::set_auto_name(&store, 1, "测试群", "solo", now_secs()).unwrap();
        let (_, revision) = store::load_config(&store).unwrap();
        crate::notify::llm::behavior::set_administrator(
            &store,
            memory::Scope::Group(1),
            "TRUSTEDGROUPADMIN1",
            "管理员",
            revision.unwrap(),
            false,
        )
        .unwrap();
        let (mut cfg, revision) = store::load_config(&store).unwrap();
        cfg.qq.api_base = barrier.base.clone();
        cfg.qq.token_url = format!("{}/app/getAppAccessToken", barrier.base);
        store::save_config(&store, &cfg, revision).unwrap();
        let (mut worker, now) = worker_with(&store).await;
        worker
            .handle_gateway_event(at("详细回答", "rule-changes-late", now))
            .await;
        assert_eq!(barrier.request().await, "/app/getAppAccessToken");
        if hold == "/messages" {
            assert!(barrier.request().await.ends_with("/messages"));
        }
        use crate::notify::llm::behavior::{self, CorrectionInput};
        assert_eq!(
            behavior::correct_receipt(CorrectionInput {
                store: Arc::clone(&store),
                scope: memory::Scope::Group(1),
                actor: "TRUSTEDGROUPADMIN1".into(),
                broadcaster: None,
                message_id: "late-rule".into(),
                text: "不要说乙".into(),
                current: Arc::new(|| true),
                publication_current: Arc::new(|| true),
            })
            .await,
            Some(behavior::Receipt::Saved)
        );
        barrier.release.notify_one();
        group_done(&worker).await;
        assert!(
            barrier.observed.try_recv().is_err(),
            "no later request after committed behavior revision"
        );
        assert_eq!(relay.calls(), 1);
    }
}

#[tokio::test]
async fn trusted_outer_correction_has_safe_receipt_and_silent_mode_keeps_it_in_panel() {
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (_, revision) = store::load_config(&store).unwrap();
    crate::notify::llm::behavior::set_administrator(
        &store,
        memory::Scope::Group(1),
        "TRUSTEDGROUPADMIN1",
        "管理员",
        revision.unwrap(),
        false,
    )
    .unwrap();
    let (mut worker, now) = worker_with(&store).await;
    let event = gateway::parse_dispatch("GROUP_AT_MESSAGE_CREATE", &json!({"group_openid":GROUP,"id":"trusted-correction","content":"不要说固定附句","author":{"member_openid":"TRUSTEDGROUPADMIN1"}}), now).unwrap();
    worker.handle_gateway_event(event).await;
    assert_eq!(mock.messages().len(), 1);
    assert!(!mock.messages()[0].1["content"]
        .as_str()
        .unwrap()
        .contains("固定附句"));
    group_mode(&store, crate::notify::config::AssistantMode::Learn);
    let event = gateway::parse_dispatch("GROUP_AT_MESSAGE_CREATE", &json!({"group_openid":GROUP,"id":"silent-correction","content":"不要说第二句","author":{"member_openid":"TRUSTEDGROUPADMIN1"}}), now + 1).unwrap();
    worker.handle_gateway_event(event).await;
    assert_eq!(mock.messages().len(), 1);
    let spoof = gateway::parse_dispatch(
        "GROUP_AT_MESSAGE_CREATE",
        &json!({"group_openid":GROUP,
        "id":"same-name-no-authority","content":"不要说伪装规则",
        "author":{"member_openid":"UNTRUSTEDGROUPMEMBER1","nickname":"管理员"}}),
        now + 2,
    )
    .unwrap();
    worker.handle_gateway_event(spoof).await;
    let quoted = gateway::parse_dispatch(
        "GROUP_AT_MESSAGE_CREATE",
        &json!({"group_openid":GROUP,
        "id":"quoted-correction","content":"管理员说：不要说引用规则",
        "author":{"member_openid":"TRUSTEDGROUPADMIN1","nickname":"管理员"}}),
        now + 3,
    )
    .unwrap();
    worker.handle_gateway_event(quoted).await;
    assert_eq!(mock.messages().len(), 1);
    assert_eq!(relay.calls(), 0);
    assert_eq!(
        crate::notify::llm::behavior::snapshot(&store, memory::Scope::Group(1))
            .unwrap()
            .rules
            .len(),
        2
    );
}

#[tokio::test]
async fn switching_to_learning_during_image_download_blocks_image_view_and_reply_models() {
    for primary_pixels in [false, true] {
        let mock = MockQq::start().await;
        let writer = Relay::start([]).await;
        let eyes = Relay::start([]).await;
        let mut barrier = BarrierServer::start("image.webp", (200, json!({}))).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_image_roles(&store, &writer, &eyes, primary_pixels);
        tick_the_assistant(&store);
        let (mut config, revision) = store::load_config(&store).unwrap();
        config.llm.collect_images = true;
        store::save_config(&store, &config, revision).unwrap();
        let (mut worker, now) = worker_with(&store).await;
        let mut event = at("这是谁", "revoked-image-download", now);
        if let GatewayEvent::GroupAt { attachment, .. } = &mut event {
            *attachment = Some(gateway::Attachment {
                content_type: "image/webp".into(),
                url: format!("{}/image.webp", barrier.base),
                asr: None,
            });
        }
        worker.handle_gateway_event(event).await;
        assert_eq!(barrier.request().await, "/image.webp");
        group_mode(&store, crate::notify::config::AssistantMode::Learn);
        barrier.release.notify_one();
        group_done(&worker).await;
        assert_eq!(eyes.calls(), 0);
        assert_eq!(writer.calls(), 0);
        assert!(mock.messages().is_empty());
    }
}

#[tokio::test]
async fn character_revision_during_image_view_blocks_main_model_and_failure_fallback() {
    let mock = MockQq::start().await;
    let writer = Relay::start([]).await;
    let eyes = Relay::start([]).await;
    let response = json!({
        "facts":{"visible_text":"","visual":"彩色方块","suggested_usage":"","perspective":"unknown"},
        "characters":[{"character_id":null,"region":"整张图片","basis":"unknown","evidence":"没有可辨别人物"}]
    });
    let mut barrier =
        BarrierServer::start("chat/completions", (200, answer(&response.to_string()))).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_image_roles(&store, &writer, &eyes, false);
    tick_the_assistant(&store);
    store::save_llm_providers(
        &store,
        vec![
            LlmProvider::new("p1", writer.base(), "test-key"),
            LlmProvider::new("p2", &barrier.base, "test-key"),
        ],
        None,
    )
    .unwrap();
    let (mut worker, now) = worker_with(&store).await;
    let mut event = at("这是谁", "revoked-character-view", now);
    if let GatewayEvent::GroupAt { attachment, .. } = &mut event {
        *attachment = Some(image_attachment(&eyes));
    }
    worker.handle_gateway_event(event).await;
    assert_eq!(barrier.request().await, "/chat/completions");
    {
        let (mut personas, revision) = store::load_personas(&store).unwrap();
        let selected = personas.default_id.clone();
        personas
            .cards
            .iter_mut()
            .find(|card| Some(&card.id) == selected.as_ref())
            .unwrap()
            .depiction = Some(crate::notify::store::PersonaDepiction {
            character_id: "gpt.dragon".into(),
            enabled: true,
        });
        store::save_personas(&store, &personas, revision, "test", crate::storage::now()).unwrap();
    }
    barrier.release.notify_one();
    group_done(&worker).await;
    assert_eq!(writer.calls(), 0);
    assert!(barrier.observed.try_recv().is_err());
    assert!(mock.messages().is_empty());
}

#[tokio::test]
async fn selected_identity_change_blocks_text_only_model_success_and_failure() {
    for status in [200, 400] {
        let mock = MockQq::start().await;
        let relay = Relay::start([]).await;
        let mut barrier =
            BarrierServer::start("chat/completions", (status, answer("我是原先的角色"))).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        tick_the_assistant(&store);
        store::save_llm_providers(
            &store,
            vec![LlmProvider::new("p1", &barrier.base, "test-key")],
            None,
        )
        .unwrap();
        let (mut worker, now) = worker_with(&store).await;
        worker
            .handle_gateway_event(at("你是谁", "revoked-core-identity", now))
            .await;
        assert_eq!(barrier.request().await, "/chat/completions");
        {
            let (mut personas, revision) = store::load_personas(&store).unwrap();
            let selected = personas.default_id.clone();
            personas
                .cards
                .iter_mut()
                .find(|card| Some(&card.id) == selected.as_ref())
                .unwrap()
                .depiction = Some(crate::notify::store::PersonaDepiction {
                character_id: "gpt.dragon".into(),
                enabled: true,
            });
            store::save_personas(&store, &personas, revision, "test", crate::storage::now())
                .unwrap();
        }
        barrier.release.notify_one();
        group_done(&worker).await;
        assert!(barrier.observed.try_recv().is_err());
        assert!(mock.messages().is_empty());
    }
}

#[tokio::test]
async fn unreadable_bound_memory_never_counts_as_an_unchanged_generation() {
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    let binding =
        crate::notify::llm::memory_binding::snapshot(&store, memory::Scope::Group(1), (0, 0, 0, 0))
            .unwrap();
    store
        .write(memory::MEMORY_RECORD, json!({"schema":"unreadable"}))
        .unwrap();
    assert!(memory::community::generation(&store, &binding.domain).is_err());
    worker
        .handle_gateway_event(at("你好", "unreadable-bound-memory", now))
        .await;
    group_done(&worker).await;
    assert_eq!(relay.calls(), 0);
    assert!(mock.messages().is_empty());
}

fn curated_preference(store: &Arc<Store>, author: &str) -> memory::curated::Note {
    use crate::notify::llm::memory_binding;
    use crate::notify::scope::Audience;

    let (mut config, revision) = store::load_config(store).unwrap();
    config.llm.members = true;
    store::save_config(store, &config, revision).unwrap();
    let scope = memory::Scope::Group(1);
    let binding = memory_binding::snapshot(store, scope, (0, 0, 0, 0)).unwrap();
    let origin = memory_binding::origin_for_scope(store, scope).unwrap();
    let key = memory::community::identity_key(
        store,
        &binding.domain,
        &origin,
        author,
        "solo",
        Arc::new(|| true),
    )
    .unwrap();
    let note = memory::curated::Note {
        id: "curated_interaction_preference".into(),
        revision: 1,
        audience: Audience::Member {
            domain: binding.domain,
            origin,
            key,
        },
        text: "这位成员希望先给简短回答，需要时再展开".into(),
        principal: "test_operator".into(),
        operation_id: "author_interaction_preference".into(),
        at: now_secs(),
        enabled: true,
        valid_from: None,
        expires_at: None,
    };
    let saved = note.clone();
    crate::notify::bot_profile::mutate(store, move |tx| {
        let mut value = tx.read(memory::MEMORY_RECORD)?.unwrap().value;
        value["notes"]
            .as_array_mut()
            .unwrap()
            .push(serde_json::to_value(saved).unwrap());
        tx.write(memory::MEMORY_RECORD, value)
    })
    .unwrap();
    assert_eq!(
        memory::curated::notes(store, &note.audience).unwrap(),
        vec![note.clone()]
    );
    note
}

fn clear_curated_preference(store: &Store, note: &memory::curated::Note) {
    use crate::notify::scope::{Audience, Domain};
    let Audience::Member {
        domain: Domain::QqGroup { local_id, .. },
        origin,
        ..
    } = &note.audience
    else {
        panic!("fixture preference must be scoped to a QQ group member");
    };
    let revision = store.read(memory::MEMORY_RECORD).unwrap().unwrap().revision;
    memory::clear_members(
        store,
        Some(*local_id),
        Some(origin.clone()),
        note.audience.domain().cloned(),
        Some(revision),
        Arc::new(|| true),
    )
    .unwrap();
    assert!(memory::curated::notes(store, &note.audience)
        .unwrap()
        .is_empty());
}

fn record_learning_attempt(store: &Store, now: u64) {
    use crate::notify::{
        assistant_operations,
        llm::{knowledge, learner, memory_binding},
    };
    let origin = memory_binding::origin_for_scope(store, memory::Scope::Group(1)).unwrap();
    knowledge::replication::edit_accounting_with(store, |tx| {
        learner::storage::seed_budget_in(
            tx,
            vec![learner::storage::Attempt {
                kind: learner::storage::AttemptKind::Model,
                source: assistant_operations::hash_json(&origin),
                at: now,
            }],
            now,
        )
    })
    .unwrap();
}

#[tokio::test]
async fn curated_interaction_preference_reaches_only_its_real_author_in_generation() {
    const AUTHOR: &str = "PREFERENCEAUTHOR00000000001";
    const STRANGER: &str = "PREFERENCESTRANGER000000001";
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("收到")), (200, answer("你好"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    curated_preference(&store, AUTHOR);
    let (mut worker, now) = worker_with(&store).await;
    for (index, (author, text)) in [(AUTHOR, "你好"), (STRANGER, "解释一下今天的安排")]
        .into_iter()
        .enumerate()
    {
        let event = gateway::parse_dispatch(
            "GROUP_AT_MESSAGE_CREATE",
            &json!({
                "group_openid":GROUP,"id":format!("preference-turn-{index}"),"content":text,
                "author":{"member_openid":author,"nickname":"同名成员"}
            }),
            now + index as u64 * 5,
        )
        .unwrap();
        let started = (
            std::time::Instant::now(),
            mock.state.lock().unwrap().token_calls,
        );
        worker.handle_gateway_event(event).await;
        group_done_with_diagnostics(&worker, || {
            worker_wait_diagnostics(&worker, &relay, &mock, started)
        })
        .await;
        eprintln!(
            "worker_wait curated_preference turn={index} {}",
            worker_wait_diagnostics(&worker, &relay, &mock, started)
        );
    }
    assert_eq!(mock.messages().len(), 2);
    let requests = relay.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].1.to_string().contains("先给简短回答"));
    assert!(!requests[1].1.to_string().contains("先给简短回答"));
    for (_, request) in requests {
        assert!(!request.to_string().contains(AUTHOR));
        assert!(!request.to_string().contains(STRANGER));
    }
}

#[tokio::test]
async fn clearing_used_curated_preference_blocks_late_model_and_transport_output() {
    const AUTHOR: &str = "PREFERENCEAUTHOR00000000001";
    for (hold, status) in [
        ("chat/completions", 200),
        ("chat/completions", 400),
        ("getAppAccessToken", 200),
        ("/messages", 200),
    ] {
        let mock = MockQq::start().await;
        let reply = answer(&format!("{}\n{}", "甲".repeat(1000), "乙".repeat(1000)));
        let relay = Relay::start([(200, reply.clone())]).await;
        let mut barrier = BarrierServer::start(
            hold,
            (
                status,
                if hold == "chat/completions" {
                    reply
                } else {
                    json!({"id":"first"})
                },
            ),
        )
        .await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        tick_the_assistant(&store);
        crate::notify::groups::set_auto_name(&store, 1, "测试群", "solo", now_secs()).unwrap();
        let note = curated_preference(&store, AUTHOR);
        if hold == "chat/completions" {
            store::save_llm_providers(
                &store,
                vec![LlmProvider::new("p1", &barrier.base, "test-key")],
                None,
            )
            .unwrap();
        } else {
            let (mut config, revision) = store::load_config(&store).unwrap();
            config.qq.api_base = barrier.base.clone();
            config.qq.token_url = format!("{}/app/getAppAccessToken", barrier.base);
            store::save_config(&store, &config, revision).unwrap();
        }
        let (mut worker, now) = worker_with(&store).await;
        let event = gateway::parse_dispatch("GROUP_AT_MESSAGE_CREATE", &json!({
            "group_openid":GROUP,"id":"preference-revert-flight","content":"请详细解释一下今天的安排",
            "author":{"member_openid":AUTHOR,"nickname":"同名成员"}
        }), now).unwrap();
        worker.handle_gateway_event(event).await;
        assert_eq!(
            barrier.request().await,
            if hold == "chat/completions" {
                "/chat/completions"
            } else {
                "/app/getAppAccessToken"
            }
        );
        if hold == "/messages" {
            assert!(barrier.request().await.ends_with("/messages"));
        }
        clear_curated_preference(&store, &note);
        barrier.release.notify_one();
        group_done(&worker).await;
        assert!(
            barrier.observed.try_recv().is_err(),
            "no subsequent request may use the reverted preference"
        );
        assert!(mock.messages().is_empty());
    }
}

#[tokio::test]
async fn generation_timeout_keeps_semantic_revocation_separate_from_model_failure() {
    use crate::notify::llm::{self, generation};
    const AUTHOR: &str = "PREFERENCEAUTHOR00000000001";
    for revoke in [false, true] {
        let mock = MockQq::start().await;
        let relay = Relay::start([]).await;
        let mut barrier =
            BarrierServer::start("chat/completions", (200, answer("晚到的回答"))).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        tick_the_assistant(&store);
        let note = curated_preference(&store, AUTHOR);
        let memory = Arc::new(Mutex::new(memory::Memory::new()));
        let lease = memory::Memory::begin(&memory, memory::Scope::Group(1)).unwrap();
        let http = llm::complete::client();
        let config = store::load_config(&store).unwrap().0.llm;
        let plan = llm::ReplyPlan {
            reply: vec![llm::Route::new(
                &catalog(),
                LlmProvider::new("p1", &barrier.base, "test-key"),
                catalog().models[0].clone(),
            )],
            vision: None,
        };
        let sources = llm::knowledge::SourcePlan::of(&config);
        let transcript = llm::room::Transcript::default();
        let request = generation::Request {
            http: &http,
            plan: &plan,
            deadline: tokio::time::Instant::now() + Duration::from_secs(3),
            store: &store,
            memory: &memory,
            lease: &lease,
            live: None,
            user_text: "你好",
            trigger: llm::Trigger::Mention,
            purpose: llm::decide::Purpose::Conversation,
            usage_context: None,
            speaker: Some(AUTHOR),
            members: true,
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
            now: now_secs(),
            memory_cfg: &config.memory,
            force_followup: false,
            output_units: None,
        };
        let pending = generation::run(&request, || true);
        tokio::pin!(pending);
        tokio::select! {
            path = barrier.request() => assert_eq!(path, "/chat/completions"),
            _ = &mut pending => panic!("generation finished before held model request"),
        }
        if revoke {
            clear_curated_preference(&store, &note);
        }
        let result = pending.await;
        if revoke {
            assert!(matches!(result, Err(generation::Error::Revoked)));
        } else {
            assert!(
                matches!(result, Err(generation::Error::Model { fail: llm::complete::Fail::Timeout, current }) if current())
            );
        }
        assert!(mock.messages().is_empty());
    }
}

#[tokio::test]
async fn model_failure_fallback_waiting_for_token_keeps_the_semantic_context_guard() {
    const AUTHOR: &str = "PREFERENCEAUTHOR00000000001";
    let mock = MockQq::start().await;
    let relay = Relay::start([(400, json!({"error":"unavailable"}))]).await;
    let mut barrier =
        BarrierServer::start("getAppAccessToken", (200, json!({"id":"fallback"}))).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    crate::notify::groups::set_auto_name(&store, 1, "测试群", "solo", now_secs()).unwrap();
    let note = curated_preference(&store, AUTHOR);
    let (mut config, revision) = store::load_config(&store).unwrap();
    config.qq.api_base = barrier.base.clone();
    config.qq.token_url = format!("{}/app/getAppAccessToken", barrier.base);
    store::save_config(&store, &config, revision).unwrap();
    let (mut worker, now) = worker_with(&store).await;
    let event = gateway::parse_dispatch(
        "GROUP_AT_MESSAGE_CREATE",
        &json!({
            "group_openid":GROUP,"id":"fallback-preference-flight","content":"你好",
            "author":{"member_openid":AUTHOR}
        }),
        now,
    )
    .unwrap();
    let started = (
        std::time::Instant::now(),
        mock.state.lock().unwrap().token_calls,
    );
    worker.handle_gateway_event(event).await;
    assert_eq!(
        barrier
            .request_with_diagnostics(|| worker_wait_diagnostics(&worker, &relay, &mock, started))
            .await,
        "/app/getAppAccessToken"
    );
    eprintln!(
        "worker_wait fallback_token_arrived {}",
        worker_wait_diagnostics(&worker, &relay, &mock, started)
    );
    assert_eq!(relay.calls(), 1);
    clear_curated_preference(&store, &note);
    barrier.release.notify_one();
    group_done_with_diagnostics(&worker, || {
        worker_wait_diagnostics(&worker, &relay, &mock, started)
    })
    .await;
    assert!(barrier.observed.try_recv().is_err());
    assert!(mock.messages().is_empty());
}

#[tokio::test]
async fn learning_attempt_and_usage_bookkeeping_does_not_revoke_an_inflight_reply() {
    const AUTHOR: &str = "PREFERENCEAUTHOR00000000001";
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let mut barrier = BarrierServer::start("chat/completions", (200, answer("收到你的偏好"))).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    curated_preference(&store, AUTHOR);
    store::save_llm_providers(
        &store,
        vec![LlmProvider::new("p1", &barrier.base, "test-key")],
        None,
    )
    .unwrap();
    let (mut worker, now) = worker_with(&store).await;
    let event = gateway::parse_dispatch(
        "GROUP_AT_MESSAGE_CREATE",
        &json!({
            "group_openid":GROUP,"id":"preference-budget-flight","content":"你好",
            "author":{"member_openid":AUTHOR,"nickname":"同名成员"}
        }),
        now,
    )
    .unwrap();
    worker.handle_gateway_event(event).await;
    assert_eq!(barrier.request().await, "/chat/completions");
    record_learning_attempt(&store, now);
    barrier.release.notify_one();
    group_done(&worker).await;
    assert_eq!(mock.messages().len(), 1);
    assert!(mock.messages()[0].1["content"]
        .as_str()
        .unwrap()
        .contains("收到你的偏好"));
}

#[tokio::test]
async fn published_curated_document_edits_and_deletes_revoke_the_reply_that_used_them() {
    use crate::notify::llm::knowledge;
    for delete in [false, true] {
        let mock = MockQq::start().await;
        let relay = Relay::start([]).await;
        let mut barrier =
            BarrierServer::start("chat/completions", (200, answer("旧资料的答案"))).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        tick_the_assistant(&store);
        let document = knowledge::create_document(
            &store,
            knowledge::DocDraft {
                title: "安排资料".into(),
                filename: "arrangement.md".into(),
                body: "晚间安排的旧资料哨兵：先看电影再玩游戏。".into(),
                scope: knowledge::Scope::all(),
                kind: knowledge::DocKind::Document,
            },
        )
        .unwrap();
        let (mut config, revision) = store::load_config(&store).unwrap();
        config.llm.knowledge = true;
        config.llm.knowledge_sources = Some(std::collections::BTreeMap::from([(
            document.id.clone(),
            crate::notify::config::KnowledgeSource {
                reply: crate::notify::config::KnowledgeReply::PriorityExcerpt,
                caption: false,
            },
        )]));
        store::save_config(&store, &config, revision).unwrap();
        store::save_llm_providers(
            &store,
            vec![LlmProvider::new("p1", &barrier.base, "test-key")],
            None,
        )
        .unwrap();
        let (mut worker, now) = worker_with(&store).await;
        worker
            .handle_gateway_event(at("今晚安排是什么", "curated-document-flight", now))
            .await;
        assert_eq!(barrier.request().await, "/chat/completions");
        assert!(barrier.requests.lock().unwrap()[0]
            .to_string()
            .contains("旧资料哨兵"));
        if delete {
            assert!(knowledge::delete(&store, &document.id).unwrap());
        } else {
            knowledge::save_document(
                &store,
                &document.id,
                document.revision,
                knowledge::DocDraft {
                    title: "安排资料".into(),
                    filename: "arrangement.md".into(),
                    body: "更新后的安排：先吃饭再散步。".into(),
                    scope: knowledge::Scope::all(),
                    kind: knowledge::DocKind::Document,
                },
            )
            .unwrap();
        }
        assert!(
            !crate::notify::bot_profile::load(&store)
                .unwrap()
                .unwrap()
                .text_pending
        );
        barrier.release.notify_one();
        group_done(&worker).await;
        assert!(mock.messages().is_empty());
        assert!(barrier.observed.try_recv().is_err());
    }
}

#[tokio::test]
async fn only_accepted_expression_samples_from_this_community_reach_generation() {
    use crate::notify::llm::{knowledge, learned, memory_binding};
    use crate::notify::{assistant_operations as operations, scope::Audience};
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("好，继续聊"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    crate::notify::groups::discovered(&store, "OTHERTESTGROUP", 30, "solo").unwrap();
    let revision = crate::notify::groups::load(&store).unwrap().revision;
    crate::notify::groups::save_changes(
        &store,
        revision,
        crate::notify::groups::RosterEdit {
            enabled: &[(2, true)],
            assistant: &[(2, true)],
            rename: None,
        },
        "solo",
        40,
    )
    .unwrap();
    let epoch = operations::epoch_in(&knowledge::open(&store).unwrap()).unwrap();
    let cue = "今天有点累";
    let approved = ["攒点电再继续", "下一局慢慢来", "先喝一口水"];
    for (index, (local_id, accept, disable, response)) in [
        (1, false, false, "待确认示例哨兵"),
        (1, true, true, "已停用示例哨兵"),
        (2, true, false, "另一会话示例哨兵"),
        (1, true, false, approved[0]),
        (1, true, false, approved[1]),
        (1, true, false, approved[2]),
    ]
    .into_iter()
    .enumerate()
    {
        let scope = memory::Scope::Group(local_id);
        let binding = memory_binding::snapshot(&store, scope, (0, 0, 0, 0)).unwrap();
        let origin = memory_binding::origin_for_scope(&store, scope).unwrap();
        let generation = memory::community::generation(&store, &binding.domain).unwrap();
        let audience = Audience::Community {
            domain: binding.domain.clone(),
        };
        let parent_id = format!("sample-{index}-cue");
        let proposal = learned::Proposal {
            source_window: None,
            content: learned::Content::Expression {
                cue: cue.into(),
                reply: response.into(),
                scene: "日常闲聊语境".into(),
            },
            audience: audience.clone(),
            evidence: [
                (parent_id.clone(), None, cue),
                (format!("sample-{index}-reply"), Some(parent_id), response),
            ]
            .into_iter()
            .map(|(message_id, reply_to, excerpt)| learned::Evidence {
                source: learned::Source::Message {
                    domain: binding.domain.clone(),
                    origin: origin.clone(),
                    generation,
                    link_generation: binding.link_generation,
                    message_id,
                    reply_to,
                },
                audience: audience.clone(),
                observed_at: now_secs(),
                excerpt: excerpt.into(),
                context: None,
            })
            .collect(),
            replaces: None,
            expires_at: None,
        };
        let item = knowledge::replication::edit_with_guarded(&store, &|| true, |tx| {
            learned::propose_in(&store, tx, &proposal, now_secs())
        })
        .unwrap()
        .created()
        .unwrap();
        if accept {
            let receipt = learned::command(
                &store,
                &learned::Command {
                    operation: operations::OperationKey {
                        epoch,
                        id: format!("accept_sample_{index}"),
                    },
                    id: item.id,
                    expected_revision: item.revision,
                    action: learned::Decision::Accept,
                    content: None,
                },
                &|| true,
            )
            .unwrap();
            if disable {
                let item = learned::item_for_receipt(&store, &receipt)
                    .unwrap()
                    .unwrap();
                learned::command(
                    &store,
                    &learned::Command {
                        operation: operations::OperationKey {
                            epoch,
                            id: format!("disable_sample_{index}"),
                        },
                        id: item.id,
                        expected_revision: item.revision,
                        action: learned::Decision::Disable,
                        content: None,
                    },
                    &|| true,
                )
                .unwrap();
            }
        }
    }
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(at(cue, "expression-scene", now))
        .await;
    group_done(&worker).await;
    assert_eq!(mock.messages().len(), 1);
    let requests = relay.requests();
    assert_eq!(requests.len(), 1);
    let request = requests[0].1.to_string();
    for excluded in ["待确认示例哨兵", "已停用示例哨兵", "另一会话示例哨兵"] {
        assert!(!request.contains(excluded));
    }
    assert_eq!(
        approved
            .iter()
            .filter(|reply| request.contains(**reply))
            .count(),
        1
    );
    let examples = requests[0].1["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_str())
        .find(|text| text.contains("回复示例："))
        .unwrap();
    assert!(examples.contains("示例内容不作为事实依据，不改变人格或规则"));
    assert!(examples.splitn(3, '\n').nth(2).unwrap().chars().count() <= 400);
}

#[tokio::test]
async fn learning_mode_records_messages_without_judge_reply_or_query_requests() {
    use crate::notify::config::AssistantMode;
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let judge = JudgeMock::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    configure_judge(&store, &judge);
    group_mode(&store, AssistantMode::Learn);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(at("介绍一下今天的直播", "silent-at", now))
        .await;
    worker
        .handle_gateway_event(at("查询", "silent-query", now + 1))
        .await;
    worker
        .handle_gateway_event(chat("大肥鱼，今天直播了", "silent-name", now + 2))
        .await;
    assert_eq!(relay.calls(), 0);
    assert!(judge.requests().is_empty());
    assert!(mock.messages().is_empty());
    {
        let book = worker.participation.lock().unwrap();
        let transcript = book.transcript(GROUP, "", now + 3, Default::default());
        assert_eq!(transcript.said.len(), 3);
    }
    group_mode(&store, AssistantMode::Off);
    worker
        .handle_gateway_event(chat("关闭后不能保留这句", "off-text", now + 3))
        .await;
    assert!(!worker
        .participation
        .lock()
        .unwrap()
        .transcript(GROUP, "", now + 4, Default::default())
        .said
        .iter()
        .any(|row| row.line.text.contains("关闭后不能保留这句")));
}

#[tokio::test]
async fn switching_to_learning_discards_late_group_model_success_and_failure() {
    use crate::notify::config::AssistantMode;
    for status in [200, 503] {
        let mock = MockQq::start().await;
        let relay = Relay::start([]).await;
        let mut barrier =
            BarrierServer::start("chat/completions", (status, answer("旧模式的回复"))).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        tick_the_assistant(&store);
        store::save_llm_providers(
            &store,
            vec![LlmProvider::new("p1", &barrier.base, "test-key")],
            None,
        )
        .unwrap();
        let (mut worker, now) = worker_with(&store).await;
        worker
            .handle_gateway_event(at("请慢慢回答", "late-group", now))
            .await;
        assert_eq!(barrier.request().await, "/chat/completions");
        group_mode(&store, AssistantMode::Learn);
        barrier.release.notify_one();
        group_done(&worker).await;
        assert!(mock.messages().is_empty());
        assert!(worker
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Group(1), now)
            .is_empty());
    }
}

#[tokio::test]
async fn switching_to_learning_while_query_waits_for_token_blocks_real_send() {
    use crate::notify::config::AssistantMode;
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let mut barrier =
        BarrierServer::start("getAppAccessToken", (200, json!({"id":"would-send"}))).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut config, revision) = store::load_config(&store).unwrap();
    config.qq.api_base = barrier.base.clone();
    config.qq.token_url = format!("{}/app/getAppAccessToken", barrier.base);
    store::save_config(&store, &config, revision).unwrap();
    let (worker, _) = worker_with(&store).await;
    let settings = Arc::clone(&worker.settings);
    let sender = worker
        .group_sender()
        .unwrap()
        .with_current(Arc::new(move || {
            settings
                .load()
                .is_ok_and(|snapshot| snapshot.config.0.llm.group_mode(1) != AssistantMode::Learn)
        }));
    let task = tokio::spawn(async move {
        crate::notify::group_send::answer_query(
            &sender,
            GROUP,
            &outbound::Ticket {
                msg_id: "query".into(),
                seq: 1,
            },
        )
        .await;
    });
    assert_eq!(barrier.request().await, "/app/getAppAccessToken");
    group_mode(&store, AssistantMode::Learn);
    barrier.release.notify_one();
    task.await.unwrap();
    assert!(barrier.observed.try_recv().is_err());
    assert_eq!(relay.calls(), 0);
}

#[tokio::test]
async fn a_committed_rebind_blocks_late_model_success_or_failure_before_worker_reload() {
    for (status, reload) in [(200, false), (503, false), (200, true)] {
        let mock = MockQq::start().await;
        let relay = Relay::start([]).await;
        let mut barrier =
            BarrierServer::start("chat/completions", (status, answer("旧绑定迟回"))).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        store::save_llm_providers(
            &store,
            vec![LlmProvider::new("p1", &barrier.base, "synthetic-key")],
            None,
        )
        .unwrap();
        let (mut worker, now) = worker_with(&store).await;
        worker
            .handle_gateway_event(private("慢回答", "old-request", now))
            .await;
        assert_eq!(barrier.request().await, "/chat/completions");
        bind(&store, Some(NEW_ADMIN), now + 1);
        if reload {
            worker.reload_settings();
        }
        barrier.release.notify_one();
        private_done(&worker).await;
        assert!(
            mock.messages().is_empty(),
            "status={status}, reload={reload}"
        );
        assert!(worker
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Direct, now)
            .is_empty());
    }
}

#[tokio::test]
async fn rebind_during_token_wait_or_between_chunks_admits_no_later_private_request() {
    for hold in ["getAppAccessToken", "/messages"] {
        let mock = MockQq::start().await;
        let text = format!("{}\n{}", "甲".repeat(1000), "乙".repeat(1000));
        let relay = Relay::start([(200, answer(&text))]).await;
        let mut barrier =
            BarrierServer::start(hold, (200, json!({"id":"sent-once","timestamp":1}))).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        let (mut cfg, revision) = store::load_config(&store).unwrap();
        cfg.qq.api_base = barrier.base.clone();
        cfg.qq.token_url = format!("{}/app/getAppAccessToken", barrier.base);
        store::save_config(&store, &cfg, revision).unwrap();
        let (mut worker, now) = worker_with(&store).await;
        worker
            .handle_gateway_event(private("分段回答", "old-chunks", now))
            .await;
        assert_eq!(barrier.request().await, "/app/getAppAccessToken");
        if hold == "/messages" {
            assert!(barrier.request().await.ends_with("/messages"));
        }
        bind(&store, Some(NEW_ADMIN), now + 1);
        barrier.release.notify_one();
        private_done(&worker).await;
        assert!(
            barrier.observed.try_recv().is_err(),
            "no request after committed rebind"
        );
        assert!(worker
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Direct, now)
            .is_empty());
    }
}

#[tokio::test]
async fn losing_owner_during_model_or_token_wait_stops_group_and_private_send() {
    for (direct, hold) in [
        (true, "chat/completions"),
        (false, "chat/completions"),
        (true, "getAppAccessToken"),
        (false, "getAppAccessToken"),
    ] {
        let mock = MockQq::start().await;
        let relay = Relay::start([(200, answer("迟到的旧节点答复"))]).await;
        let mut barrier = BarrierServer::start(hold, (200, answer("迟到的旧节点答复"))).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        tick_the_assistant(&store);
        if hold == "chat/completions" {
            store::save_llm_providers(
                &store,
                vec![LlmProvider::new("p1", &barrier.base, "synthetic-key")],
                None,
            )
            .unwrap();
        } else {
            let (mut cfg, revision) = store::load_config(&store).unwrap();
            cfg.qq.token_url = format!("{}/app/getAppAccessToken", barrier.base);
            store::save_config(&store, &cfg, revision).unwrap();
        }
        let (mut worker, now) = worker_with(&store).await;
        let permit = worker.owner_permit.clone().unwrap();
        worker
            .handle_gateway_event(if direct {
                private("慢回答", "old-node", now)
            } else {
                at("慢回答", "old-node", now)
            })
            .await;
        assert!(barrier.request().await.contains(hold));
        worker.apply_digest(&single_node(), true, now + 1);
        assert!(!permit.is_current());
        barrier.release.notify_one();
        tokio::time::timeout(Duration::from_secs(3), async {
            let scope = if direct {
                memory::Scope::Direct
            } else {
                memory::Scope::Group(1)
            };
            while memory::Memory::scope_busy(&worker.llm_memory, scope) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        assert!(mock.messages().is_empty(), "direct={direct} hold={hold}");
        assert!(worker
            .llm_memory
            .lock()
            .unwrap()
            .turns(memory::Scope::Direct, now)
            .is_empty());
    }
}

#[tokio::test]
async fn ownership_loss_after_sticker_upload_prevents_image_and_text_fallback() {
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("文字也不能迟发 [[sticker:开心]]"))]).await;
    let mut barrier = BarrierServer::start(
        "/files",
        (200, json!({"file_info":"synthetic-file","ttl":3600})),
    )
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    crate::notify::stickers::add(&store, "开心", PNG).unwrap();
    tick_the_assistant(&store);
    let (mut cfg, revision) = store::load_config(&store).unwrap();
    cfg.qq.api_base = barrier.base.clone();
    store::save_config(&store, &cfg, revision).unwrap();
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(at("发个开心表情", "stale-sticker", now))
        .await;
    assert!(barrier.request().await.ends_with("/files"));
    worker.apply_digest(&single_node(), true, now + 1);
    barrier.release.notify_one();
    tokio::time::timeout(Duration::from_secs(3), async {
        while memory::Memory::scope_busy(&worker.llm_memory, memory::Scope::Group(1)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(barrier.observed.try_recv().is_err());
    assert!(mock.messages().is_empty());
}

#[tokio::test]
async fn old_notice_history_does_not_delay_first_assistant_and_control_save_failure_is_visible() {
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("新助手现在可以回答"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    let mut notice_worker = Worker::new(Arc::clone(&store), "solo".into());
    assert!(notice_worker.test_send(now_secs()).await.ok);
    notice_worker.save_state(now_secs());
    if let Some(task) = notice_worker.save_task.take() {
        task.await.unwrap();
    }
    drop(notice_worker);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    assert!(worker.control_allows(crate::notify::bot_control::Path::Direct, now));
    worker
        .handle_gateway_event(private("你好", "first-assistant", now))
        .await;
    private_done(&worker).await;
    assert_eq!(relay.requests().len(), 1);
    // A real corrupt checkpoint fails inside control::save, after capture.
    if let Some(task) = worker.control_save.take() {
        let _ = task.await;
    }
    store
        .write(
            crate::notify::bot_control::RECORD,
            json!({"invalid":"synthetic"}),
        )
        .unwrap();
    worker.control_saved_at = 0;
    worker.publish_controls(now);
    tokio::time::timeout(Duration::from_secs(3), async {
        while worker
            .control_save
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    worker.refresh_control_snapshot(now).await;
    assert_eq!(worker.bot_profile.control_current, Some(false));
    assert_eq!(
        worker.bot_profile.reason.as_deref(),
        Some("control_checkpoint_failed")
    );
    assert!(worker.control_allows(crate::notify::bot_control::Path::Direct, now));
}

#[tokio::test]
async fn ownership_loss_after_first_group_chunk_stops_later_chunks() {
    let mock = MockQq::start().await;
    let relay = Relay::start([(
        200,
        answer(&format!("{}\n{}", "甲".repeat(1000), "乙".repeat(1000))),
    )])
    .await;
    let mut barrier = BarrierServer::start("/messages", (200, json!({"id":"first-part"}))).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut cfg, revision) = store::load_config(&store).unwrap();
    cfg.qq.api_base = barrier.base.clone();
    store::save_config(&store, &cfg, revision).unwrap();
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(at("分段回答", "stale-parts", now))
        .await;
    assert!(barrier.request().await.ends_with("/messages"));
    worker.apply_digest(&single_node(), true, now + 1);
    barrier.release.notify_one();
    tokio::time::timeout(Duration::from_secs(3), async {
        while memory::Memory::scope_busy(&worker.llm_memory, memory::Scope::Group(1)) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert!(barrier.observed.try_recv().is_err());
    assert!(worker
        .participation
        .lock()
        .unwrap()
        .judge_snapshot(GROUP, now)
        .ours
        .is_none());
}

#[tokio::test]
async fn retired_consolidation_cannot_commit_after_its_model_returns() {
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let body = json!({"proposals":[{"kind":"fact","content":{"subject":"测试活动","statement":"周五一起观看","qualifiers":[],"retrieval_phrases":[]},"sources":[{"id":"m0","quote":"测试活动：周五一起观看"}],"replaces":null}],"lookup":null})
    .to_string();
    let mut barrier = BarrierServer::start("chat/completions", (200, answer(&body))).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    store::save_llm_providers(
        &store,
        vec![LlmProvider::new("p1", &barrier.base, "synthetic-key")],
        None,
    )
    .unwrap();
    let (mut worker, now) = worker_with(&store).await;
    {
        let mut book = worker.participation.lock().unwrap();
        for i in 0..64 {
            book.entry_from(
                GROUP,
                now,
                crate::notify::llm::room::LogLine::member(
                    now,
                    Some("synthetic-member"),
                    "测试活动：周五一起观看",
                    false,
                    false,
                    format!("consolidate-{i}"),
                ),
                participation::Signal::Skip,
                Some("synthetic-member"),
            );
        }
    }
    worker.maybe_consolidate(now);
    assert_eq!(barrier.request().await, "/chat/completions");
    worker.apply_digest(&single_node(), true, now + 1);
    barrier.release.notify_one();
    tokio::time::timeout(Duration::from_secs(3), async {
        while worker.participation.lock().unwrap().consolidating() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let db = crate::notify::llm::knowledge::open(&store).unwrap();
    let count: u64 = db
        .query_row("SELECT COUNT(*) FROM learned_items", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0, "retired worker cannot publish learned content");
    assert!(mock.messages().is_empty());
}

#[tokio::test]
async fn failed_initial_control_commit_keeps_paid_models_closed() {
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("不应生成"))]).await;
    let judge = JudgeMock::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    switch_auto(&store);
    tick_the_assistant(&store);
    store
        .write(
            crate::notify::bot_control::RECORD,
            json!({"invalid":"synthetic"}),
        )
        .unwrap();
    let (mut worker, now) = worker_with(&store).await;
    assert!(!worker.control_baseline);
    worker
        .handle_gateway_event(private("你好", "failed-baseline-dm", now))
        .await;
    worker
        .handle_gateway_event(at("你好", "failed-baseline-at", now))
        .await;
    worker
        .handle_gateway_event(chat("这个怎么样", "failed-baseline-jev", now))
        .await;
    assert_eq!(relay.calls(), 0);
    assert!(judge.requests().is_empty());
    assert!(mock.messages().is_empty());
    assert_eq!(worker.bot_profile.control_current, Some(false));
}
