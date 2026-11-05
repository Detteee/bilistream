//! Real worker/HTTP regressions for scene truth and private binding lifetimes.
use super::*;
use tokio::sync::{mpsc, Notify};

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
}

struct BarrierServer {
    base: String,
    observed: mpsc::UnboundedReceiver<String>,
    release: Arc<Notify>,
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
        let state = BarrierState {
            hold,
            response,
            observed,
            release: Arc::clone(&release),
        };
        let app = Router::new()
            .route("/chat/completions", post(barrier_request))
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
            task,
        }
    }
    async fn request(&mut self) -> String {
        tokio::time::timeout(Duration::from_secs(3), self.observed.recv())
            .await
            .unwrap()
            .unwrap()
    }
}

async fn barrier_request(State(state): State<BarrierState>, uri: Uri, _body: Bytes) -> Response {
    let path = uri.path().to_string();
    state.observed.send(path.clone()).unwrap();
    if path.contains(state.hold) {
        state.release.notified().await;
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
    let body = json!({"episodes":["已经失效的整理结果"],"members":{}}).to_string();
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
    worker.cfg.llm.episodic = true;
    {
        let mut book = worker.participation.lock().unwrap();
        for i in 0..20 {
            book.entry_from(
                GROUP,
                now,
                crate::notify::llm::room::LogLine::member(
                    now,
                    Some("synthetic-member"),
                    "群聊约定",
                    true,
                    false,
                    format!("consolidate-{i}"),
                ),
                participation::Signal::Addressed,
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
    assert!(memory::load_episodes(&store).unwrap().is_empty());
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
