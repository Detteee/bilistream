//! End-to-end policy regressions: actual Worker intake, judge/reply HTTP and
//! QQ admission. Synthetic event times exercise rolling limits without sleeps.
use super::*;

const MEMBER: &str = "synthetic-continuing-member";
const BYSTANDER: &str = "synthetic-other-member";

fn tune(store: &Store, willingness: u8, task_limit: Option<u32>) {
    let (mut cfg, revision) = store::load_config(store).unwrap();
    cfg.llm.auto = true;
    cfg.llm.talk = crate::notify::config::Talk::new(willingness).unwrap();
    cfg.llm.reply_tasks_per_hour = task_limit;
    cfg.llm.decide.hourly_limit_enabled = false;
    store::save_config(store, &cfg, revision).unwrap();
}

fn from_member(author: &str, content: &str, id: &str, at: u64) -> GatewayEvent {
    GatewayEvent::GroupMessage {
        observed_name: None,
        rich: None,
        openid: GROUP.into(),
        msg_id: id.into(),
        author: Some(author.into()),
        content: content.into(),
        author_bot: false,
        quote: None,
        attachment: None,
        mentions_bot: false,
        at,
    }
}

async fn accept_judgement(worker: &mut Worker) {
    let event = tokio::time::timeout(Duration::from_secs(3), worker.gateway_rx.recv())
        .await
        .expect("approved judgement must enter the real gateway queue")
        .expect("gateway remains open");
    assert!(matches!(event, GatewayEvent::Judged { .. }));
    worker.handle_gateway_event(event).await;
}

async fn terminal(worker: &Worker, id: &str) -> participation::DecisionOutcome {
    terminal_with_diagnostics(worker, id, || Value::Null).await
}

async fn terminal_with_diagnostics(
    worker: &Worker,
    id: &str,
    diagnose: impl FnOnce() -> Value,
) -> participation::DecisionOutcome {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let result = worker
                .participation
                .lock()
                .unwrap()
                .snapshot(now_secs())
                .decisions
                .iter()
                .find(|row| row.msg_id == id)
                .map(|row| row.outcome);
            if let Some(outcome) = result {
                if outcome != participation::DecisionOutcome::Pending
                    && !memory::Memory::scope_busy(&worker.llm_memory, memory::Scope::Group(1))
                {
                    return outcome;
                }
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|error| {
        panic!(
            "reply/decline must finish and release its slot: {error}; {}",
            diagnose()
        )
    })
}

#[tokio::test]
async fn eleven_confirmed_turns_continue_at_zero_willingness_without_old_social_caps() {
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let judge = JudgeMock::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    tick_the_assistant(&store);
    tune(&store, 0, None);
    let (mut worker, now) = worker_with(&store).await;
    worker.sample_roll = Some(0.999);

    for index in 0..11 {
        let id = format!("continuous-{index}");
        let text = if index == 0 {
            "大肥鱼，能跟我解释一下刚才讨论的事情吗？"
        } else {
            "沿着刚才的解释继续，我还有一个比较长的追问想和你讨论。"
        };
        worker
            .handle_gateway_event(from_member(MEMBER, text, &id, now + index * 10))
            .await;
        accept_judgement(&mut worker).await;
        assert_eq!(
            terminal(&worker, &id).await,
            participation::DecisionOutcome::Sent
        );
        assert_eq!(mock.messages().len(), index as usize + 1);
    }
    assert_eq!(judge.requests().len(), 11);
    assert_eq!(relay.calls(), 11);
    for (_, request) in relay.requests() {
        assert!(!request.to_string().contains(MEMBER));
        assert!(!request.to_string().contains(GROUP));
    }
}

#[tokio::test]
async fn twenty_one_explicit_mentions_do_not_hit_an_implicit_hourly_ceiling() {
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    tune(&store, 0, None);
    exhaust_learning_budget(&store);
    let (mut worker, now) = worker_with(&store).await;

    for index in 0..21 {
        let id = format!("explicit-{index}");
        worker
            .handle_gateway_event(at("<@!BOTID> 请继续解释", &id, now + index * 5))
            .await;
        assert_eq!(
            terminal(&worker, &id).await,
            participation::DecisionOutcome::Sent
        );
    }
    assert_eq!(relay.calls(), 21);
    assert_eq!(mock.messages().len(), 21);
}

#[tokio::test]
async fn a_name_only_pays_for_judgement_and_cannot_bypass_zero_willingness() {
    for intent in ["smalltalk", "not_a_supported_intent"] {
        let mock = MockQq::start().await;
        let relay = Relay::start([]).await;
        let judge = JudgeMock::start([(
            200,
            answer(
                &json!({
                    "should_reply": 0.99,
                    "intent": intent,
                })
                .to_string(),
            ),
        )])
        .await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        configure_judge(&store, &judge);
        tick_the_assistant(&store);
        tune(&store, 0, None);
        let (mut worker, now) = worker_with(&store).await;
        worker.sample_roll = Some(0.0);
        worker
            .handle_gateway_event(from_member(
                MEMBER,
                "我们刚才说到大肥鱼的那个梗",
                "name-as-topic",
                now,
            ))
            .await;
        // A positive semantic verdict may be dropped before or after enqueue;
        // drive the real queued event when there is one.
        assert_eq!(wait_judge(&judge, 1).await.len(), 1);
        if let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_millis(150), worker.gateway_rx.recv()).await
        {
            worker.handle_gateway_event(event).await;
        }
        assert!(matches!(
            terminal(&worker, "name-as-topic").await,
            participation::DecisionOutcome::Dropped(_)
        ));
        assert_eq!(relay.calls(), 0, "{intent} is not a conversation");
        assert!(mock.messages().is_empty());
    }
}

#[tokio::test]
async fn a_long_same_person_followup_survives_intervening_side_chat() {
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let judge = JudgeMock::start([
        (
            200,
            answer("{\"should_reply\":0.99,\"intent\":\"asking_the_bot\"}"),
        ),
        (
            200,
            answer("{\"should_reply\":0.01,\"intent\":\"smalltalk\"}"),
        ),
        (
            200,
            answer("{\"should_reply\":0.99,\"intent\":\"asking_the_bot\"}"),
        ),
    ])
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    tick_the_assistant(&store);
    tune(&store, 0, None);
    let (mut worker, now) = worker_with(&store).await;
    worker.sample_roll = Some(0.999);

    worker
        .handle_gateway_event(from_member(
            MEMBER,
            "大肥鱼，能先介绍一下这个话题吗",
            "anchor",
            now,
        ))
        .await;
    accept_judgement(&mut worker).await;
    assert_eq!(
        terminal(&worker, "anchor").await,
        participation::DecisionOutcome::Sent
    );
    worker
        .handle_gateway_event(from_member(
            BYSTANDER,
            "小王，晚饭还是去上次那家店吧",
            "side-chat",
            now + 10,
        ))
        .await;
    assert_eq!(wait_judge(&judge, 2).await.len(), 2);
    assert!(matches!(
        terminal(&worker, "side-chat").await,
        participation::DecisionOutcome::Dropped(_)
    ));
    worker
        .handle_gateway_event(from_member(
            MEMBER,
            "刚才你解释的第二点我还没理解，能用一个具体的例子继续说明吗",
            "long-followup",
            now + 20,
        ))
        .await;
    accept_judgement(&mut worker).await;
    assert_eq!(
        terminal(&worker, "long-followup").await,
        participation::DecisionOutcome::Sent
    );
    assert_eq!(judge.requests().len(), 3);
    assert_eq!(relay.calls(), 2);
    assert_eq!(mock.messages().len(), 2);
}

#[tokio::test]
async fn enabling_a_task_limit_counts_an_earlier_failed_start() {
    let mock = MockQq::start().await;
    mock.state.lock().unwrap().token_reply =
        Some((400, json!({"code": 400, "message": "fixture refusal"})));
    let relay = Relay::start([(500, json!({"error": {"message": "fixture failure"}}))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    tune(&store, 0, None);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(at("<@!BOTID> 先回答这个问题", "failed-start", now))
        .await;
    assert!(matches!(
        terminal(&worker, "failed-start").await,
        participation::DecisionOutcome::Dropped(_)
    ));
    assert_eq!(relay.calls(), 1);
    assert!(mock.messages().is_empty());

    tune(&store, 0, Some(1));
    worker
        .handle_gateway_event(at(
            "<@!BOTID> 然后回答下一条",
            "after-enabling-limit",
            now + 10,
        ))
        .await;
    assert!(matches!(
        terminal(&worker, "after-enabling-limit").await,
        participation::DecisionOutcome::Dropped(_)
    ));
    assert_eq!(
        relay.calls(),
        1,
        "a started failure counts even while the optional limit was off"
    );
    assert!(mock.messages().is_empty());
}

#[tokio::test]
async fn exhausted_judge_limit_leaves_the_explicit_mention_path_available() {
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let judge = JudgeMock::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    tick_the_assistant(&store);
    tune(&store, 0, None);
    let (mut cfg, revision) = store::load_config(&store).unwrap();
    cfg.llm.decide.hourly_limit_enabled = true;
    cfg.llm.decide.per_hour = 1;
    store::save_config(&store, &cfg, revision).unwrap();
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(from_member(
            MEMBER,
            "大肥鱼，先说说这个话题",
            "judge-last",
            now,
        ))
        .await;
    accept_judgement(&mut worker).await;
    assert_eq!(
        terminal(&worker, "judge-last").await,
        participation::DecisionOutcome::Sent
    );
    worker
        .handle_gateway_event(from_member(
            MEMBER,
            "刚才那个解释还想再追问一点",
            "judge-full",
            now + 10,
        ))
        .await;
    assert_eq!(
        terminal(&worker, "judge-full").await,
        participation::DecisionOutcome::Dropped("judge_hourly")
    );
    assert_eq!(judge.requests().len(), 1);
    assert_eq!(
        relay.calls(),
        1,
        "an exhausted judge must not fall through to paid generation"
    );

    worker
        .handle_gateway_event(at(
            "<@!BOTID> 那再回答这个问题",
            "explicit-after-judge",
            now + 20,
        ))
        .await;
    assert_eq!(
        terminal(&worker, "explicit-after-judge").await,
        participation::DecisionOutcome::Sent
    );
    assert_eq!(judge.requests().len(), 1);
    assert_eq!(relay.calls(), 2);
    assert_eq!(mock.messages().len(), 2);
}

#[tokio::test]
async fn a_semantic_goodbye_ends_the_original_persons_continuation() {
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let judge = JudgeMock::start([
        (
            200,
            answer("{\"should_reply\":0.99,\"intent\":\"asking_the_bot\"}"),
        ),
        (200, answer("{\"should_reply\":0.01,\"intent\":\"other\"}")),
    ])
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    tick_the_assistant(&store);
    tune(&store, 0, None);
    let (mut worker, now) = worker_with(&store).await;

    worker
        .handle_gateway_event(from_member(
            MEMBER,
            "大肥鱼，先解释一下刚才的问题",
            "opened",
            now,
        ))
        .await;
    accept_judgement(&mut worker).await;
    assert_eq!(
        terminal(&worker, "opened").await,
        participation::DecisionOutcome::Sent
    );
    worker
        .handle_gateway_event(from_member(
            MEMBER,
            "谢谢，我明白了，先聊到这里吧",
            "goodbye",
            now + 10,
        ))
        .await;
    assert_eq!(wait_judge(&judge, 2).await.len(), 2);
    assert_eq!(
        terminal(&worker, "goodbye").await,
        participation::DecisionOutcome::Dropped("judge_no")
    );
    worker
        .handle_gateway_event(from_member(
            MEMBER,
            "我去吃饭了，小王你也一起走吧",
            "moved-on",
            now + 20,
        ))
        .await;
    assert!(matches!(
        terminal(&worker, "moved-on").await,
        participation::DecisionOutcome::Dropped(_)
    ));
    assert_eq!(
        judge.requests().len(),
        2,
        "an ended exchange must not keep granting same-person judgement"
    );
    assert_eq!(relay.calls(), 1);
    assert_eq!(mock.messages().len(), 1);
}

#[tokio::test]
async fn a_queued_old_judgement_cannot_acquire_the_new_settings_permission() {
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let judge = JudgeMock::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    tick_the_assistant(&store);
    tune(&store, 50, None);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(from_member(
            MEMBER,
            "大肥鱼，解释一下这个话题",
            "old-policy",
            now,
        ))
        .await;
    let queued = tokio::time::timeout(Duration::from_secs(3), worker.gateway_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(queued, GatewayEvent::Judged { .. }));
    tune(&store, 75, None);
    worker.handle_gateway_event(queued).await;
    settle().await;
    assert_eq!(judge.requests().len(), 1);
    assert_eq!(
        relay.calls(),
        0,
        "an already-queued verdict keeps its original permission"
    );
    assert!(mock.messages().is_empty());
    assert!(!memory::Memory::scope_busy(
        &worker.llm_memory,
        memory::Scope::Group(1)
    ));
}

#[tokio::test]
async fn a_partially_delivered_reply_adds_pressure_once_and_records_only_its_sent_prefix() {
    for later_fails in [false, true] {
        let mock = MockQq::start().await;
        let first = "已经送达的第一段";
        let full_text = format!("{first}\n\n{}", "后续正文".repeat(300));
        if later_fails {
            mock.script([
                (
                    200,
                    json!({"id": "first-delivered", "ext_info": {"ref_idx": "first-ref"}}),
                ),
                (
                    400,
                    json!({"code": 400001, "message": "synthetic second-chunk refusal"}),
                ),
            ]);
        }
        let relay = Relay::start([(200, answer(&full_text))]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        tick_the_assistant(&store);
        tune(&store, 0, None);
        let (mut worker, now) = worker_with(&store).await;
        let started = (
            std::time::Instant::now(),
            mock.state.lock().unwrap().token_calls,
        );
        worker
            .handle_gateway_event(at("<@!BOTID> 请详细回答", "chunked", now))
            .await;
        assert_eq!(
            terminal_with_diagnostics(&worker, "chunked", || {
                worker_wait_diagnostics(&worker, &relay, &mock, started)
            })
            .await,
            participation::DecisionOutcome::Sent
        );
        eprintln!(
            "worker_wait partial_reply later_fails={later_fails} {}",
            worker_wait_diagnostics(&worker, &relay, &mock, started)
        );
        assert_eq!(relay.calls(), 1);
        assert_eq!(mock.messages().len(), 2);
        let state = worker
            .participation
            .lock()
            .unwrap()
            .judge_snapshot(GROUP, now);
        assert!(
            (state.fatigue - 0.20).abs() < 0.001,
            "one logical reply adds pressure once"
        );
        if later_fails {
            assert_eq!(state.ours.as_deref(), Some(first));
        } else {
            assert!(state.ours.as_deref().unwrap().contains("后续正文"));
        }
    }
}

#[tokio::test]
async fn settings_revoke_a_slow_judge_without_leaving_the_group_stuck_inflight() {
    type Barrier = (
        Arc<AtomicUsize>,
        Arc<tokio::sync::Notify>,
        Arc<tokio::sync::Notify>,
    );
    async fn classify(State((calls, entered, release)): State<Barrier>) -> axum::Json<Value> {
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            entered.notify_one();
            release.notified().await;
        }
        axum::Json(answer(
            "{\"should_reply\":0.99,\"intent\":\"asking_the_bot\"}",
        ))
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/chat/completions", post(classify))
        .with_state((calls.clone(), entered.clone(), release.clone()));
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut cfg, revision) = store::load_config(&store).unwrap();
    cfg.llm.decide.enabled = true;
    cfg.llm.decide.endpoint = endpoint;
    cfg.llm.decide.style = crate::notify::config::DecideStyle::Chat;
    store::save_llm_decide(&store, &cfg, revision, Some("synthetic-judge-key"), None).unwrap();
    tune(&store, 50, None);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(from_member(
            MEMBER,
            "大肥鱼，这个问题先想一想",
            "slow-old-judge",
            now,
        ))
        .await;
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    assert!(worker.participation.lock().unwrap().judge_inflight(GROUP));

    tune(&store, 75, None);
    worker
        .handle_gateway_event(from_member(
            MEMBER,
            "大肥鱼，现在回答这个新问题",
            "new-judge",
            now + 10,
        ))
        .await;
    accept_judgement(&mut worker).await;
    assert_eq!(
        terminal(&worker, "new-judge").await,
        participation::DecisionOutcome::Sent
    );
    release.notify_one();
    settle().await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(relay.calls(), 1);
    assert_eq!(mock.messages().len(), 1);
    assert!(!worker.participation.lock().unwrap().judge_inflight(GROUP));
    server.abort();
}

#[tokio::test]
async fn first_worker_refresh_after_lifecycle_upgrade_keeps_private_and_platform_controls_current()
{
    use crate::notify::{bot_control as control, bot_profile};
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    tune(&store, 25, None);
    let now = now_secs();
    let observed = now - 1;
    let identity = control::Identity::of(&bot_profile::load(&store).unwrap().unwrap());
    let mut checkpoint = control::Snapshot::new("solo", observed, 4, identity);
    checkpoint.direct = vec![now - 100];
    checkpoint.outbound.active.insert(1, 4);
    checkpoint.groups.insert(
        1,
        control::Group {
            judge: vec![now - 10],
            tasks: vec![now - 10],
            social: control::Social {
                fatigue: 0.4,
                fatigue_at: observed,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    store
        .write(control::RECORD, serde_json::to_value(&checkpoint).unwrap())
        .unwrap();
    bot_profile::activate_lifecycle(&store, &|| true).unwrap();

    let (mut worker, current) = worker_with(&store).await;
    assert_eq!(worker.cfg.llm.talk.value(), 25);
    assert!(worker.control_allows(control::Path::Direct, current));
    assert!(worker.control_allows(control::Path::Active, current));
    assert_eq!(worker.control_unknown.passive, 0);
    assert_eq!(worker.control_unknown.talk, 0);
    assert_eq!(worker.llm_direct.control(current), vec![now - 100]);
    assert_eq!(
        worker
            .gate
            .lock()
            .unwrap()
            .control(&worker.roster, current)
            .active[&1],
        4
    );
    worker
        .handle_gateway_event(private(
            "升级后私聊仍然可以继续",
            "private-after-upgrade",
            current,
        ))
        .await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    assert_eq!(
        relay.calls(),
        1,
        "group-policy upgrade must not invent a private hour-long restriction"
    );
}
