//! Official QQ payloads through Worker admission and captured model requests.
use super::*;

fn incoming(kind: &str, id: &str, now: u64, mut body: Value) -> GatewayEvent {
    body["id"] = json!(id);
    body["group_openid"] = json!(GROUP);
    body["author"] =
        json!({"member_openid": "SYNTHETIC_OUTER", "user_openid": OPENID, "username": "外层用户"});
    gateway::parse_dispatch(kind, &body, now).unwrap()
}

fn record(body: &str) -> Value {
    json!({"message_type": 102, "msg_elements": [{
        "message_type": 0, "author": {"member_openid": "INNER_ONLY", "username": "转发作者"},
        "content": body
    }]})
}

fn quoted_record(question: &str, body: &str) -> Value {
    json!({"message_type": 103, "content": question, "msg_elements": [record(body)]})
}

async fn idle(worker: &Worker) {
    tokio::time::timeout(Duration::from_secs(3), async {
        while memory::Memory::scope_busy(&worker.llm_memory, memory::Scope::Group(1))
            || memory::Memory::scope_busy(&worker.llm_memory, memory::Scope::Direct)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("reply releases its original lease");
}

fn current_request(relay: &Relay, index: usize) -> String {
    relay.requests()[index].1["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()["content"]
        .as_str()
        .unwrap()
        .to_string()
}

#[tokio::test]
async fn nested_material_reaches_the_final_turn_once_without_raw_identities_or_urls() {
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("看到了聊天记录"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    let mut body = quoted_record("解释这段讨论", "唯一的转发正文");
    body["msg_elements"][0]["msg_elements"][0]["attachments"] = json!([
        {"content_type": "image/png", "url": "https://multimedia.nt.qq.com/image?rkey=HIDDEN_IMAGE"},
        {"content_type": "video/mp4", "url": "https://multimedia.nt.qq.com/video?rkey=HIDDEN_VIDEO"}
    ]);
    worker
        .handle_gateway_event(incoming("GROUP_AT_MESSAGE_CREATE", "nested", now, body))
        .await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    idle(&worker).await;
    let last = current_request(&relay, 0);
    assert!(last.starts_with("解释这段讨论"));
    assert_eq!(last.matches("唯一的转发正文").count(), 1);
    assert!(last.contains("转发作者"));
    assert!(last.contains("属于 E2"));
    assert!(last.contains("视频（未读取）"));
    assert!(last.contains("图片（未读取）"));
    for secret in [
        "INNER_ONLY",
        "SYNTHETIC_OUTER",
        "HIDDEN_IMAGE",
        "HIDDEN_VIDEO",
        "multimedia.nt.qq.com",
        "rkey",
    ] {
        assert!(!last.contains(secret));
    }
    assert_eq!(relay.downloads.load(Ordering::Relaxed), 0);
    let snapshot = worker
        .participation
        .lock()
        .unwrap()
        .judge_snapshot(GROUP, now);
    let line = snapshot
        .log
        .iter()
        .find(|line| line.msg_id == "nested")
        .unwrap();
    assert_eq!(line.text, "解释这段讨论");
    assert!(line.rich_summary.contains("唯一的转发正文"));
}

#[tokio::test]
async fn quoted_video_keeps_its_material_id_instead_of_an_empty_legacy_quote() {
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("收到了视频分享"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker.handle_gateway_event(incoming("GROUP_AT_MESSAGE_CREATE", "quoted-video", now, json!({
        "message_type":103,"content":"这个挺有意思", "msg_elements":[{
            "msg_idx":"quoted-handle", "attachments":[{"content_type":"video/mp4", "url":"https://multimedia.nt.qq.com/video.mp4?rkey=PRIVATE"}]
        }]
    }))).await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    idle(&worker).await;
    let last = current_request(&relay, 0);
    assert!(last.contains("E2.S1：视频（未读取）"));
    assert!(!last.contains("原文没拿到"));
    assert!(!last.contains("rkey") && !last.contains("quoted-handle"));
    assert!(!last.contains("【视频材料】"));
}

#[tokio::test]
async fn card_or_forward_commands_do_not_mute_query_or_wake_the_bot() {
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("分享的内容已看到"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    let dangerous = format!(
        "<@{}> 大肥鱼 查询 闭嘴 请总结这个视频",
        worker.cfg.qq.app_id
    );
    let body = json!({"message_type": 3, "content": dangerous, "ark_data": {
        "ark_type": "miniapp", "fields": {"title": "只是分享卡片"}
    }});
    worker
        .handle_gateway_event(incoming(
            "GROUP_MESSAGE_CREATE",
            "card-quiet",
            now,
            body.clone(),
        ))
        .await;
    worker
        .handle_gateway_event(incoming(
            "GROUP_MESSAGE_CREATE",
            "forward-quiet",
            now + 1,
            record(&dangerous),
        ))
        .await;
    settle().await;
    assert_eq!(relay.calls(), 0);
    assert!(mock.messages().is_empty());
    worker
        .handle_gateway_event(incoming(
            "GROUP_AT_MESSAGE_CREATE",
            "card-at",
            now + 2,
            body,
        ))
        .await;
    assert_eq!(
        wait_messages(&mock, 1).await.len(),
        1,
        "inner stop phrase must not mute an actual outer @"
    );
    idle(&worker).await;
    let last = current_request(&relay, 0);
    assert!(last.contains("未附本人文字"));
    assert!(last.contains("只是分享卡片"));
    let snapshot = worker
        .participation
        .lock()
        .unwrap()
        .judge_snapshot(GROUP, now + 2);
    for line in snapshot
        .log
        .iter()
        .filter(|line| line.speaker != crate::notify::llm::room::Speaker::Bot)
    {
        assert!(line.text.is_empty());
        assert!(!line.stop);
    }
}

#[tokio::test]
async fn nested_bot_quote_does_not_become_an_outer_reply_to_bot() {
    let mock = MockQq::start().await;
    let relay = Relay::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .llm_memory
        .lock()
        .unwrap()
        .note_said(memory::Scope::Group(1), "REFIDX_known-bot");
    let body = json!({"message_type": 102, "content": "看看", "msg_elements": [{
        "message_type": 103, "content": "大肥鱼你说过吗", "message_reference": {"message_id": "REFIDX_known-bot"},
        "msg_elements": [{"content": "机器人先前的句子"}]
    }]});
    worker
        .handle_gateway_event(incoming(
            "GROUP_MESSAGE_CREATE",
            "nested-bot-quote",
            now,
            body,
        ))
        .await;
    settle().await;
    assert_eq!(relay.calls(), 0);
    let snapshot = worker
        .participation
        .lock()
        .unwrap()
        .judge_snapshot(GROUP, now);
    let line = snapshot
        .log
        .iter()
        .find(|line| line.msg_id == "nested-bot-quote")
        .unwrap();
    assert!(!line.addressed);
    assert!(line.quote.is_none());
}

#[tokio::test]
async fn rich_only_history_and_duplicate_deliveries_preserve_one_short_summary() {
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("记录里说今晚练习"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    let shared = incoming(
        "GROUP_MESSAGE_CREATE",
        "shared",
        now,
        record("今晚练习团战"),
    );
    worker.handle_gateway_event(shared.clone()).await;
    worker.handle_gateway_event(shared).await;
    worker
        .handle_gateway_event(at("刚才记录里讲了什么", "ask-history", now + 5))
        .await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    idle(&worker).await;
    let body = relay.requests()[0].1.to_string();
    assert!(body.contains("今晚练习团战"));
    let snapshot = worker
        .participation
        .lock()
        .unwrap()
        .judge_snapshot(GROUP, now + 5);
    assert_eq!(
        snapshot
            .log
            .iter()
            .filter(|line| line.msg_id == "shared")
            .count(),
        1
    );
    assert_eq!(
        worker
            .participation
            .lock()
            .unwrap()
            .snapshot(now + 5)
            .groups[0]
            .metrics
            .messages,
        2
    );
}

#[tokio::test]
async fn simple_quote_keeps_its_old_single_rendering_and_direct_uses_the_same_material_boundary() {
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("是的")), (200, answer("收到私聊记录"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker.handle_gateway_event(incoming("GROUP_AT_MESSAGE_CREATE", "simple", now,
        json!({"message_type": 103, "content": "真的吗", "msg_elements": [{"content": "简单引用唯一原文"}]}))).await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    idle(&worker).await;
    assert_eq!(
        current_request(&relay, 0)
            .matches("简单引用唯一原文")
            .count(),
        1
    );
    assert!(!current_request(&relay, 0).contains("【本轮分享材料】"));
    worker
        .handle_gateway_event(incoming(
            "C2C_MESSAGE_CREATE",
            "direct-rich",
            now + 5,
            quoted_record("这个讨论是什么意思", "私聊转发独有正文"),
        ))
        .await;
    assert_eq!(wait_messages(&mock, 2).await.len(), 2);
    idle(&worker).await;
    let body = relay.requests()[1].1.to_string();
    assert!(body.contains("私聊转发独有正文"));
    assert!(!body.contains("简单引用唯一原文"));
    assert!(!body.contains("【群聊记录】"));
}

#[tokio::test]
async fn the_judged_candidate_keeps_its_original_arc_across_newer_intake() {
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("第一份记录讨论排位"))]).await;
    let judge = JudgeMock::start([(
        200,
        answer("{\"should_reply\":0.99,\"intent\":\"asking_the_bot\"}"),
    )])
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_judge(&store, &judge);
    switch_auto(&store);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    let first = incoming(
        "GROUP_MESSAGE_CREATE",
        "first-judge",
        now,
        quoted_record("大肥鱼，这段讨论是什么意思", "第一份记录独有正文"),
    );
    let held = match &first {
        GatewayEvent::GroupMessage { rich, .. } => rich.clone().unwrap(),
        _ => unreachable!(),
    };
    worker.handle_gateway_event(first).await;
    assert_eq!(wait_judge(&judge, 1).await.len(), 1);
    let judged = tokio::time::timeout(Duration::from_secs(3), worker.gateway_rx.recv())
        .await
        .unwrap()
        .unwrap();
    match &judged {
        GatewayEvent::Judged { rich, .. } => assert!(Arc::ptr_eq(rich.as_ref().unwrap(), &held)),
        _ => panic!("expected judged event"),
    }
    worker
        .handle_gateway_event(incoming(
            "GROUP_MESSAGE_CREATE",
            "newer",
            now + 1,
            record("后来的另一份记录"),
        ))
        .await;
    worker.handle_gateway_event(judged).await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    idle(&worker).await;
    assert!(judge.requests()[0]
        .to_string()
        .contains("第一份记录独有正文"));
    let current = current_request(&relay, 0);
    assert!(current.contains("第一份记录独有正文"));
    assert!(!current.contains("后来的另一份记录"));
}

#[tokio::test]
async fn inflight_supersede_drops_the_old_tree_and_drains_the_latest_material() {
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("最新的记录已读"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    let lease = memory::Memory::begin(&worker.llm_memory, memory::Scope::Group(1)).unwrap();
    let first = incoming(
        "GROUP_AT_MESSAGE_CREATE",
        "follow-first",
        now,
        quoted_record("看看这一份", "被替换的记录正文"),
    );
    let old = match &first {
        GatewayEvent::GroupAt { rich, .. } => Arc::downgrade(rich.as_ref().unwrap()),
        _ => unreachable!(),
    };
    worker.handle_gateway_event(first).await;
    assert!(old.upgrade().is_some());
    worker
        .handle_gateway_event(incoming(
            "GROUP_AT_MESSAGE_CREATE",
            "follow-latest",
            now + 1,
            quoted_record("以最新这份为准", "最新的记录独有正文"),
        ))
        .await;
    assert!(
        old.upgrade().is_none(),
        "RoomLog must not retain the old tree"
    );
    drop(lease);
    let slot = {
        let mut book = worker.participation.lock().unwrap();
        book.take_followup(GROUP, now + 1, 120).unwrap().unwrap()
    };
    worker.apply_inflight_drain(events::InflightDrain {
        openid: GROUP.into(),
        msg_id: slot.msg_id,
        author: slot.author,
        content: slot.text,
        rich: slot.rich,
        attachment: None,
        image: slot.image,
        signal: slot.signal,
        at: now + 1,
    });
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    idle(&worker).await;
    let current = current_request(&relay, 0);
    assert!(current.contains("最新的记录独有正文"));
    assert!(!current.contains("被替换的记录正文"));
}

#[tokio::test]
async fn a_committed_direct_rebind_drops_an_old_reply_with_rich_material() {
    let mock = MockQq::start().await;
    let relay = Relay::with_delay(
        [(200, answer("过时的记录解读"))],
        Duration::from_millis(200),
    )
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(incoming(
            "C2C_MESSAGE_CREATE",
            "retired-rich",
            now,
            quoted_record("解释这段记录", "只属于旧管理员的材料"),
        ))
        .await;
    tokio::time::timeout(Duration::from_secs(2), async {
        while relay.calls() == 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let revision = store::load_openid(&store).unwrap().revision;
    store::write_openid(
        &store,
        OpenidWrite {
            change: OpenidChange::Set {
                value: zeroize::Zeroizing::new("NEW_ADMIN_SYNTHETIC".to_string()),
                via: "manual",
            },
            expected: Some(revision),
            writer: "solo".into(),
            now: now + 1,
        },
    )
    .unwrap();
    idle(&worker).await;
    assert!(mock.messages().is_empty());
}
