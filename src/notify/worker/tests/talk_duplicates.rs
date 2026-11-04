//! Real intake regressions: one QQ message cannot buy a second judgement.
use super::*;

fn tune(store: &Store) {
    let (mut cfg, revision) = store::load_config(store).unwrap();
    cfg.llm.auto = true;
    cfg.llm.talk = crate::notify::config::Talk::new(0).unwrap();
    cfg.llm.decide.hourly_limit_enabled = false;
    store::save_config(store, &cfg, revision).unwrap();
}

async fn wait_outcome(worker: &Worker, id: &str, expected: participation::DecisionOutcome) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let finished = worker
                .participation
                .lock()
                .unwrap()
                .snapshot(now_secs())
                .decisions
                .iter()
                .any(|row| row.msg_id == id && row.outcome == expected);
            if finished {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("the real judge/reply must finish with the expected outcome");
}

#[tokio::test]
async fn declined_and_failed_judgements_do_not_charge_again_after_a_busy_room_replay() {
    for (step, reason) in [
        (
            (200, answer("{\"should_reply\":0.01,\"intent\":\"other\"}")),
            "judge_no",
        ),
        ((500, json!({"error": "synthetic refusal"})), "judge_fail"),
    ] {
        let mock = MockQq::start().await;
        let relay = Relay::start([]).await;
        let judge = JudgeMock::start([step]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        configure_judge(&store, &judge);
        tick_the_assistant(&store);
        tune(&store);
        let (mut worker, now) = worker_with(&store).await;

        worker
            .handle_gateway_event(chat("大肥鱼，看看刚才的话题", "original", now))
            .await;
        wait_outcome(
            &worker,
            "original",
            participation::DecisionOutcome::Dropped(reason),
        )
        .await;
        assert_eq!(judge.requests().len(), 1);
        // Older than the previous eight-line merge window, still inside the
        // bounded transcript. These unrelated lines cannot initiate at zero.
        for index in 1..=9 {
            worker
                .handle_gateway_event(chat("路过", &format!("other-{index}"), now + index))
                .await;
        }
        worker
            .handle_gateway_event(chat("大肥鱼，看看刚才的话题", "original", now + 20))
            .await;
        assert_eq!(worker.judge_calls[GROUP].control(now + 20), vec![now]);
        assert!(!worker.participation.lock().unwrap().judge_inflight(GROUP));
        let view = worker.participation.lock().unwrap().snapshot(now + 20);
        assert_eq!(view.groups[0].metrics.messages, 10);
        assert_eq!(
            view.decisions
                .iter()
                .find(|row| row.msg_id == "original")
                .unwrap()
                .outcome,
            participation::DecisionOutcome::Dropped(reason)
        );
        assert_eq!(relay.calls(), 0);
        assert!(mock.messages().is_empty());
    }
}

#[tokio::test]
async fn a_later_official_mention_or_recognized_quote_can_upgrade_one_ordinary_sighting() {
    for quote_upgrade in [false, true] {
        let mock = MockQq::start().await;
        let relay = Relay::start([(200, answer("在的，今晚八点"))]).await;
        let judge =
            JudgeMock::start([(200, answer("{\"should_reply\":0.01,\"intent\":\"other\"}"))]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        configure_judge(&store, &judge);
        tick_the_assistant(&store);
        tune(&store);
        let (mut worker, now) = worker_with(&store).await;
        worker
            .handle_gateway_event(at("在吗", "opening", now))
            .await;
        wait_outcome(&worker, "opening", participation::DecisionOutcome::Sent).await;
        wait_said(&worker, memory::Scope::Group(1), "REFIDX_msg-1").await;

        worker
            .handle_gateway_event(chat("大肥鱼，这句是什么意思", "upgrade", now + 10))
            .await;
        wait_outcome(
            &worker,
            "upgrade",
            participation::DecisionOutcome::Dropped("judge_no"),
        )
        .await;
        for at in [now + 20, now + 30] {
            let event = if quote_upgrade {
                quoting(
                    "大肥鱼，这句是什么意思",
                    "upgrade",
                    at,
                    &["REFIDX_msg-1"],
                    "在的，今晚八点",
                )
            } else {
                super::at("<@!BOTID> 大肥鱼，这句是什么意思", "upgrade", at)
            };
            worker.handle_gateway_event(event).await;
            wait_outcome(&worker, "upgrade", participation::DecisionOutcome::Sent).await;
        }
        assert_eq!(worker.judge_calls[GROUP].control(now + 30), vec![now + 10]);
        assert_eq!(
            worker.llm_tasks.lock().unwrap()[GROUP].control(now + 30),
            vec![now, now + 20]
        );
        assert_eq!(judge.requests().len(), 1);
        assert_eq!(relay.calls(), 2);
        assert_eq!(mock.messages().len(), 2);
        assert_eq!(
            worker
                .participation
                .lock()
                .unwrap()
                .snapshot(now + 30)
                .groups[0]
                .metrics
                .messages,
            2
        );
    }
}

#[tokio::test]
async fn an_inflight_duplicate_cannot_capture_or_supersede_the_real_followup() {
    type Barrier = (
        Arc<AtomicUsize>,
        Arc<tokio::sync::Notify>,
        Arc<tokio::sync::Notify>,
    );
    async fn classify(State((calls, entered, release)): State<Barrier>) -> axum::Json<Value> {
        let first = calls.fetch_add(1, Ordering::SeqCst) == 0;
        if first {
            entered.notify_one();
            release.notified().await;
        }
        axum::Json(answer(if first {
            "{\"should_reply\":0.01,\"intent\":\"other\"}"
        } else {
            "{\"should_reply\":0.99,\"intent\":\"asking_the_bot\"}"
        }))
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/chat/completions", post(classify))
        .with_state((calls.clone(), entered.clone(), release.clone()));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let judge = JudgeMock::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    tick_the_assistant(&store);
    tune(&store);
    let (mut cfg, revision) = store::load_config(&store).unwrap();
    cfg.llm.decide.endpoint = endpoint;
    store::save_config(&store, &cfg, revision).unwrap();
    let (mut worker, current) = worker_with(&store).await;
    // Drain uses wall time; keep both original arrivals recent but old enough
    // that the genuine followup clears the judge's five-second admission floor.
    let now = current - 10;
    worker
        .handle_gateway_event(chat("大肥鱼，先看看这一句", "first", now))
        .await;
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .unwrap();
    worker
        .handle_gateway_event(chat("大肥鱼，先看看这一句", "first", now + 6))
        .await;
    assert!(!worker.participation.lock().unwrap().has_followup(GROUP));
    worker
        .handle_gateway_event(chat("大肥鱼，请回答真正的下一句", "followup", now + 7))
        .await;
    assert!(worker.participation.lock().unwrap().has_followup(GROUP));
    worker
        .handle_gateway_event(chat("大肥鱼，先看看这一句", "first", now + 8))
        .await;
    release.notify_one();
    let drain = tokio::time::timeout(Duration::from_secs(3), worker.inflight_drain_rx.recv())
        .await
        .unwrap()
        .unwrap();
    worker.apply_inflight_drain(drain);
    let event = tokio::time::timeout(Duration::from_secs(3), worker.gateway_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(&event, GatewayEvent::Judged { msg_id, .. } if msg_id == "followup"));
    worker.handle_gateway_event(event).await;
    wait_outcome(&worker, "followup", participation::DecisionOutcome::Sent).await;
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert_eq!(worker.judge_calls[GROUP].control(now_secs()).len(), 2);
    assert_eq!(relay.calls(), 1);
    assert_eq!(mock.messages().len(), 1);
    assert!(last_user_turn(&relay).ends_with("大肥鱼，请回答真正的下一句"));
    assert!(!worker.participation.lock().unwrap().has_followup(GROUP));
    server.abort();
}
