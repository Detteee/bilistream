//! Real gateway/admission/HTTP fixtures for group-only image understanding.
use super::*;
use crate::notify::stickers::{self, understand};

async fn wait_idle(worker: &Worker) {
    for _ in 0..400 {
        if [1, 2].into_iter().all(|group| {
            !memory::Memory::scope_busy(&worker.llm_memory, memory::Scope::Group(group))
        }) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!("reply did not release its slot");
}

fn with_image(mut event: GatewayEvent, relay: &Relay) -> GatewayEvent {
    match &mut event {
        GatewayEvent::GroupAt { attachment, .. }
        | GatewayEvent::GroupMessage { attachment, .. } => {
            *attachment = Some(image_attachment(relay));
        }
        _ => unreachable!(),
    }
    event
}

fn collection(store: &Store, enabled: bool, extra: u32) {
    let (mut cfg, revision) = store::load_config(store).unwrap();
    cfg.llm.collect_images = enabled;
    cfg.llm.image_extra_hourly = extra;
    store::save_config(store, &cfg, revision).unwrap();
}

fn add_group(store: &Store, group: &str) {
    crate::notify::groups::discovered(store, group, 10, "solo").unwrap();
    let roster = crate::notify::groups::load(store).unwrap();
    let local_id = roster
        .groups
        .iter()
        .find(|entry| entry.openid == group)
        .unwrap()
        .local_id;
    crate::notify::groups::save_changes(
        store,
        roster.revision,
        crate::notify::groups::RosterEdit {
            enabled: &[(local_id, true)],
            assistant: &[(local_id, true)],
            rename: None,
        },
        "solo",
        20,
    )
    .unwrap();
}

fn for_group(mut event: GatewayEvent, group: &str) -> GatewayEvent {
    match &mut event {
        GatewayEvent::GroupAt { openid, .. } | GatewayEvent::GroupMessage { openid, .. } => {
            *openid = group.into();
        }
        _ => unreachable!(),
    }
    event
}

#[tokio::test]
async fn passive_previous_image_is_used_once_after_admission_and_duplicates_do_not_reset_it() {
    let mock = MockQq::start().await;
    let writer = Relay::start([(200, answer("困了就睡吧")), (200, answer("已经聊别的了"))]).await;
    let eyes = Relay::start([(200, image_facts("打哈欠的小猫"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_image_roles(&store, &writer, &eyes, false);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    let picture = with_image(chat("今晚又熬夜了", "earlier-image", now), &eyes);
    worker.handle_gateway_event(picture.clone()).await;
    settle().await;
    assert_eq!(
        (
            eyes.calls(),
            writer.calls(),
            eyes.downloads.load(Ordering::Relaxed)
        ),
        (0, 0, 0)
    );
    worker.handle_gateway_event(picture.clone()).await;
    worker
        .handle_gateway_event(at("这是什么意思", "next-text", now + 1))
        .await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    wait_idle(&worker).await;
    let body = writer.requests()[0].1.to_string();
    assert!(body.contains("紧邻上一条成员消息的图片"));
    assert!(body.contains("打哈欠的小猫"));
    assert!(!body.contains("rkey") && !body.contains("earlier-image"));
    assert_eq!(eyes.calls(), 1);
    assert!(
        !store.data_dir().join("stickers.json").exists(),
        "collection OFF writes nothing"
    );
    assert!(!store.data_dir().join("stickers").exists());
    worker.handle_gateway_event(picture).await;
    worker
        .handle_gateway_event(at("继续", "third-text", now + 5))
        .await;
    assert_eq!(wait_messages(&mock, 2).await.len(), 2);
    wait_idle(&worker).await;
    let third = writer.requests()[1].1.to_string();
    assert!(!third.contains("打哈欠的小猫"));
    assert_eq!(eyes.downloads.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn expiry_intervening_human_and_unmatched_quote_cannot_borrow_the_previous_image() {
    for scenario in [
        "expired",
        "intervening",
        "wrong-quote",
        "unverified-quote",
        "other-group",
    ] {
        let mock = MockQq::start().await;
        let writer = Relay::start([(200, answer("只有文字"))]).await;
        let eyes = Relay::start([]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_image_roles(&store, &writer, &eyes, false);
        tick_the_assistant(&store);
        add_group(&store, "other-group");
        let (mut worker, now) = worker_with(&store).await;
        worker
            .handle_gateway_event(with_image(chat("图", "earlier", now), &eyes))
            .await;
        if scenario == "intervening" {
            worker
                .handle_gateway_event(chat("说点别的", "middle", now + 1))
                .await;
        }
        let time = now + if scenario == "expired" { 121 } else { 2 };
        let mut event = at("能说明吗", "asked", time);
        if scenario.ends_with("quote") {
            if let GatewayEvent::GroupAt { quote, .. } = &mut event {
                *quote = Some(gateway::Quote {
                    ids: if scenario == "wrong-quote" {
                        vec!["unrelated".into()]
                    } else {
                        vec![]
                    },
                    content: "这是引用".into(),
                    attachment: (scenario == "unverified-quote").then(|| image_attachment(&eyes)),
                });
            }
        }
        if scenario == "other-group" {
            event = for_group(event, "other-group");
        }
        worker.handle_gateway_event(event).await;
        assert_eq!(wait_messages(&mock, 1).await.len(), 1, "{scenario}");
        wait_idle(&worker).await;
        assert_eq!(eyes.downloads.load(Ordering::Relaxed), 0, "{scenario}");
        assert_eq!(eyes.calls(), 0, "{scenario}");
    }
}

#[tokio::test]
async fn quoted_image_requires_a_consistent_handle_and_its_source_stays_explicit() {
    for matched in [false, true] {
        let mock = MockQq::start().await;
        let writer = Relay::start([(200, answer("看到了"))]).await;
        let eyes = Relay::start([(200, image_facts("举牌子的猫"))]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_image_roles(&store, &writer, &eyes, false);
        tick_the_assistant(&store);
        let (mut worker, now) = worker_with(&store).await;
        let mut event = at("这图想说啥", "quote-turn", now);
        if let GatewayEvent::GroupAt { quote, .. } = &mut event {
            *quote = Some(gateway::Quote {
                ids: if matched {
                    vec!["quoted-picture".into()]
                } else {
                    vec!["one".into(), "contradiction".into()]
                },
                content: "有人先贴的图".into(),
                attachment: Some(image_attachment(&eyes)),
            });
        }
        worker.handle_gateway_event(event).await;
        assert_eq!(wait_messages(&mock, 1).await.len(), 1);
        wait_idle(&worker).await;
        assert_eq!(eyes.calls(), usize::from(matched));
        let body = writer.requests()[0].1.to_string();
        assert_eq!(body.contains("本轮明确引用的图片"), matched);
        assert_eq!(body.contains("举牌子的猫"), matched);
        assert!(!body.contains("quoted-picture") && !body.contains("rkey"));
    }
}

#[tokio::test]
async fn byte_cache_reuses_one_fact_call_across_urls_and_review_intake_is_optional() {
    for collect in [false, true] {
        let mock = MockQq::start().await;
        let writer = Relay::start([(200, answer("第一句")), (200, answer("第二句"))]).await;
        let eyes = Relay::start([(200, image_facts("同一只困猫"))]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_image_roles(&store, &writer, &eyes, false);
        collection(&store, collect, 6);
        tick_the_assistant(&store);
        let (mut worker, now) = worker_with(&store).await;
        for index in 0..2 {
            let mut event = with_image(
                at("这个表情", &format!("same-{index}"), now + index * 5),
                &eyes,
            );
            if let GatewayEvent::GroupAt {
                attachment: Some(image),
                ..
            } = &mut event
            {
                image.url.push_str(&format!("&version={index}"));
            }
            worker.handle_gateway_event(event).await;
            assert_eq!(
                wait_messages(&mock, index as usize + 1).await.len(),
                index as usize + 1
            );
            wait_idle(&worker).await;
        }
        assert_eq!(eyes.calls(), 1);
        assert_eq!(
            eyes.downloads.load(Ordering::Relaxed),
            2,
            "content identity requires current bytes"
        );
        for (_, request) in writer.requests() {
            assert!(request.to_string().contains("同一只困猫"));
        }
        assert_neutral_image_request(&eyes.requests()[0].1);
        assert!(!eyes.requests()[0].1.to_string().contains("这个表情"));
        assert_eq!(
            stickers::library(&store).unwrap().pending.len(),
            usize::from(collect)
        );
        assert_eq!(
            worker.status(now, &single_node())["image_collection"]["extra_used"],
            0
        );
    }
}

#[tokio::test]
async fn cached_animation_facts_keep_current_coverage_without_claiming_main_model_pixels() {
    let mock = MockQq::start().await;
    let writer = Relay::start([(200, answer("第一句")), (200, answer("结尾放下手"))]).await;
    let eyes = Relay::start([(200, image_facts("先举手后放下"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_image_roles(&store, &writer, &eyes, false);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    for (index, text) in ["看这个", "最后发生了什么，图上写了什么"]
        .into_iter()
        .enumerate()
    {
        let mut event = with_image(
            at(text, &format!("animation-{index}"), now + index as u64 * 5),
            &eyes,
        );
        if let GatewayEvent::GroupAt {
            attachment: Some(image),
            ..
        } = &mut event
        {
            image.content_type = "image/webp".into();
            image.url.push_str(&format!("&animation=1&version={index}"));
        }
        worker.handle_gateway_event(event).await;
        assert_eq!(wait_messages(&mock, index + 1).await.len(), index + 1);
        wait_idle(&worker).await;
    }
    assert_eq!(eyes.calls(), 1);
    assert_eq!(eyes.downloads.load(Ordering::Relaxed), 2);
    let eye_requests = eyes.requests();
    let input = &eye_requests[0].1;
    assert_eq!(input["messages"].as_array().unwrap().len(), 1);
    assert!(input["tools"].is_null());
    let note = input["messages"][0]["content"][0]["text"].as_str().unwrap();
    assert!(note.contains("【动画采样】4格"));
    assert!(note.contains("格4=帧5[0.500,0.600)秒"));
    assert!(!note.contains("最后发生了什么"));
    for (_, request) in writer.requests() {
        let body = request.to_string();
        assert!(body.contains("先举手后放下"));
        assert!(body.contains("【Image View描述所依据的帧】"));
        assert!(body.contains("格4=帧5[0.500,0.600)秒"));
        assert!(body.contains("零延迟帧按100毫秒"));
        assert!(body.contains("像素没有直接交给你"));
        assert!(!body.contains("image_url") && !body.contains("base64"));
    }
}

#[tokio::test]
async fn direct_pixels_keep_zero_extra_calls_off_and_one_bounded_call_on_across_reload() {
    for collect in [false, true] {
        let mock = MockQq::start().await;
        let writer = Relay::start([(200, answer("我看图了")), (200, answer("我又看图了"))]).await;
        let eyes = Relay::start([(200, image_facts("一张表情图"))]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_image_roles(&store, &writer, &eyes, true);
        collection(&store, collect, 1);
        tick_the_assistant(&store);
        let (mut worker, now) = worker_with(&store).await;
        worker
            .handle_gateway_event(with_image(at("图一", "pixels-one", now), &eyes))
            .await;
        assert_eq!(wait_messages(&mock, 1).await.len(), 1);
        wait_idle(&worker).await;
        assert_eq!(eyes.calls(), usize::from(collect));
        assert!(writer.requests()[0].1.to_string().contains("image_url"));
        // A reload preserves the installation's spent allowance, even after
        // a failed extra call. A cache miss is forced with a fresh fact state
        // only in the separate cancellation/budget unit test.
        worker.reload_settings();
        let status = worker.status(now, &single_node());
        assert_eq!(
            status["image_collection"]["extra_used"],
            usize::from(collect)
        );
        assert_eq!(
            status["image_collection"]["extra_remaining"],
            usize::from(!collect)
        );
        worker
            .handle_gateway_event(with_image(at("图二", "pixels-two", now + 5), &eyes))
            .await;
        assert_eq!(wait_messages(&mock, 2).await.len(), 2);
        wait_idle(&worker).await;
        assert_eq!(eyes.calls(), usize::from(collect));
        assert_eq!(eyes.downloads.load(Ordering::Relaxed), 2);
        assert!(writer.requests()[1].1.to_string().contains("image_url"));
    }
}

#[tokio::test]
async fn invalid_facts_never_cache_or_capture_but_text_still_replies() {
    for response in [answer("not JSON"), answer("{\"visual\":\"only field\"}"), answer("{\"visible_text\":\"\",\"visual\":\"\",\"suggested_usage\":\"猜的\",\"perspective\":\"unknown\"}")] {
        let mock = MockQq::start().await;
        let writer = Relay::start([(200, answer("没看清")), (200, answer("再看清了"))]).await;
        let eyes = Relay::start([(200, response), (200, image_facts("有效画面"))]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_image_roles(&store, &writer, &eyes, false);
        collection(&store, true, 6);
        tick_the_assistant(&store);
        let (mut worker, now) = worker_with(&store).await;
        worker.handle_gateway_event(with_image(at("", "invalid-one", now), &eyes)).await;
        assert_eq!(wait_messages(&mock, 1).await.len(), 1);
        wait_idle(&worker).await;
        assert!(stickers::library(&store).unwrap().pending.is_empty());
        let requests = writer.requests();
        let messages = requests[0].1["messages"].as_array().unwrap();
        assert_eq!(
            messages.last().unwrap()["content"],
            "（本条消息没有文字；成员 @ 了你。）"
        );
        assert!(messages[messages.len() - 2]["content"]
            .as_str()
            .unwrap()
            .contains("结合当前可见的对话和引用"));
        worker.handle_gateway_event(with_image(at("", "valid-two", now + 5), &eyes)).await;
        assert_eq!(wait_messages(&mock, 2).await.len(), 2);
        wait_idle(&worker).await;
        assert_eq!(eyes.calls(), 2, "invalid recognition must not poison the hash cache");
        assert_eq!(stickers::library(&store).unwrap().pending.len(), 1);
    }
}

#[tokio::test]
async fn cached_facts_and_reviewed_group_meanings_remain_separate() {
    const OTHER: &str = "different-group";
    let mock = MockQq::start().await;
    let writer = Relay::start((0..5).map(|_| (200, answer("懂了")))).await;
    let eyes = Relay::start([(200, image_facts("一只困猫"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_image_roles(&store, &writer, &eyes, false);
    collection(&store, true, 6);
    tick_the_assistant(&store);
    add_group(&store, OTHER);
    let (mut worker, now) = worker_with(&store).await;
    for (index, group) in [GROUP, OTHER].into_iter().enumerate() {
        let event = for_group(
            with_image(at("熬夜表情", &format!("capture-{index}"), now), &eyes),
            group,
        );
        worker.handle_gateway_event(event).await;
        assert_eq!(wait_messages(&mock, index + 1).await.len(), index + 1);
        wait_idle(&worker).await;
    }
    assert_eq!(eyes.calls(), 1);
    let pending = stickers::library(&store).unwrap().pending;
    assert_eq!(pending.len(), 2);
    for row in pending {
        let (usage, perspective) = if row.local_id == 1 {
            ("A群熬夜自嘲", understand::Perspective::SelfTarget)
        } else {
            ("B群熬夜指责", understand::Perspective::Other)
        };
        understand::approve(
            &store,
            &row.id,
            understand::Approval {
                expected_revision: stickers::library(&store).unwrap().revision,
                pack_id: "local".into(),
                category: "general".into(),
                name: "困猫".into(),
                tags: vec!["熬夜".into()],
                usage: usage.into(),
                perspective,
            },
        )
        .unwrap();
    }
    for (index, group) in [GROUP, OTHER].into_iter().enumerate() {
        worker
            .handle_gateway_event(for_group(
                with_image(at("熬夜表情", &format!("reviewed-{index}"), now + 5), &eyes),
                group,
            ))
            .await;
        assert_eq!(wait_messages(&mock, index + 3).await.len(), index + 3);
        wait_idle(&worker).await;
        let body = writer.requests()[index + 2].1.to_string();
        assert!(body.contains(if index == 0 {
            "A群熬夜自嘲"
        } else {
            "B群熬夜指责"
        }));
        assert!(!body.contains(if index == 0 {
            "B群熬夜指责"
        } else {
            "A群熬夜自嘲"
        }));
        assert!(body.contains("item:"));
    }
    assert_eq!(eyes.calls(), 1);
    assert!(stickers::catalog_for(&store, None, "熬夜").keys.is_empty());
    worker
        .handle_gateway_event(private("熬夜表情", "direct-private", now + 10))
        .await;
    assert_eq!(wait_messages(&mock, 5).await.len(), 5);
    wait_idle(&worker).await;
    let direct = writer.requests()[4].1.to_string();
    assert!(!direct.contains("A群熬夜自嘲") && !direct.contains("B群熬夜指责"));
}

#[tokio::test]
async fn concurrent_groups_do_not_purchase_the_same_hash_twice() {
    let mock = MockQq::start().await;
    let writer = Relay::start((0..3).map(|_| (200, answer("收到了")))).await;
    let eyes = Relay::start([(200, image_facts("共享的像素事实"))]).await;
    let recognition = eyes.hold_next();
    let reply = writer.hold_next();
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_image_roles(&store, &writer, &eyes, true);
    collection(&store, true, 6);
    tick_the_assistant(&store);
    add_group(&store, "concurrent-group");
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(with_image(at("图片", "concurrent-one", now), &eyes))
        .await;
    tokio::time::timeout(Duration::from_secs(5), recognition.entered.notified())
        .await
        .expect("first group did not reach image recognition");
    worker
        .handle_gateway_event(for_group(
            with_image(at("图片", "concurrent-two", now), &eyes),
            "concurrent-group",
        ))
        .await;
    tokio::time::timeout(Duration::from_secs(5), reply.entered.notified())
        .await
        .expect("second group did not start its reply during recognition");
    reply.release.notify_one();
    recognition.release.notify_one();
    assert_eq!(wait_messages(&mock, 2).await.len(), 2);
    wait_idle(&worker).await;
    assert_eq!(eyes.calls(), 1);
    assert_eq!(
        worker.status(now, &single_node())["image_collection"]["extra_used"],
        1
    );
    assert_eq!(eyes.downloads.load(Ordering::Relaxed), 2);
    for (_, body) in writer.requests() {
        assert!(body.to_string().contains("image_url"));
    }
    worker
        .handle_gateway_event(for_group(
            with_image(at("图片", "concurrent-three", now + 5), &eyes),
            "concurrent-group",
        ))
        .await;
    assert_eq!(wait_messages(&mock, 3).await.len(), 3);
    wait_idle(&worker).await;
    assert_eq!(eyes.calls(), 1);
    assert_eq!(stickers::library(&store).unwrap().pending.len(), 2);
}

#[tokio::test]
async fn pixel_facts_distinguish_self_and_other_and_extra_budget_preserves_direct_reply() {
    for limit in [1, 2] {
        let mock = MockQq::start().await;
        let writer = Relay::start([(200, answer("是自嘲")), (200, answer("是在说别人"))]).await;
        let facts = |text: &str, perspective: &str| {
            answer(&json!({
            "visible_text": text, "visual":"举牌", "suggested_usage":"", "perspective":perspective,
        }).to_string())
        };
        let eyes = Relay::start([
            (200, facts("我又熬夜", "self")),
            (200, facts("你又熬夜", "other")),
        ])
        .await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_image_roles(&store, &writer, &eyes, true);
        collection(&store, true, limit);
        tick_the_assistant(&store);
        let (mut worker, now) = worker_with(&store).await;
        for index in 0..2 {
            let mut event = with_image(
                at(
                    "图里在说谁",
                    &format!("perspective-{index}"),
                    now + index * 5,
                ),
                &eyes,
            );
            if index == 1 {
                if let GatewayEvent::GroupAt {
                    attachment: Some(image),
                    ..
                } = &mut event
                {
                    image.url.push_str("&color=2");
                }
            }
            worker.handle_gateway_event(event).await;
            assert_eq!(
                wait_messages(&mock, index as usize + 1).await.len(),
                index as usize + 1
            );
            wait_idle(&worker).await;
        }
        assert_eq!(eyes.calls(), limit as usize);
        assert_eq!(eyes.downloads.load(Ordering::Relaxed), 2);
        for (_, body) in writer.requests() {
            assert!(body.to_string().contains("image_url"));
        }
        let rows = stickers::library(&store).unwrap().pending;
        assert_eq!(rows.len(), limit as usize);
        assert_eq!(
            rows[0].facts.perspective,
            understand::Perspective::SelfTarget
        );
        if limit == 2 {
            assert_eq!(rows[1].facts.perspective, understand::Perspective::Other);
        }
    }
}

#[tokio::test]
async fn a_matching_local_quote_keeps_its_original_source_excerpt() {
    let mock = MockQq::start().await;
    let writer = Relay::start([(200, answer("懂这个引用"))]).await;
    let eyes = Relay::start([(200, image_facts("原图事实"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_image_roles(&store, &writer, &eyes, false);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(with_image(
            chat("原图的文字语境", "local-image", now),
            &eyes,
        ))
        .await;
    let mut quoted = at("这里是什么意思", "local-quoted", now + 1);
    if let GatewayEvent::GroupAt { quote, .. } = &mut quoted {
        *quote = Some(gateway::Quote {
            ids: vec!["local-image".into()],
            content: String::new(),
            attachment: None,
        });
    }
    worker.handle_gateway_event(quoted).await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    let body = writer.requests()[0].1.to_string();
    assert!(body.contains("本轮明确引用的图片；图片来源消息：原图的文字语境"));
    assert!(body.contains("原图事实"));
}

#[tokio::test]
async fn a_judged_turn_keeps_its_selected_source_when_new_human_text_arrives() {
    let mock = MockQq::start().await;
    let writer = Relay::start([(200, answer("原图是这个意思"))]).await;
    let eyes = Relay::start([(200, image_facts("早先图片里的猫"))]).await;
    let judge = JudgeMock::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_image_roles(&store, &writer, &eyes, false);
    // Save credentials before the connection exists. A mid-flight secret save
    // intentionally retires the gateway channel and its previous image slot.
    configure_judge(&store, &judge);
    tick_the_assistant(&store);
    // Save policy before observation too: a later send-policy change retires
    // local conversation/image state, which is separate from this test's
    // immutable in-flight source contract.
    switch_auto(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker.sample_roll = Some(0.999);
    worker
        .handle_gateway_event(with_image(chat("最初图片语境", "before-judge", now), &eyes))
        .await;
    assert!(judge.requests().is_empty());
    worker.sample_roll = Some(0.0);
    worker
        .handle_gateway_event(chat("这张是什么意思？", "judged-picture", now + 1))
        .await;
    assert_eq!(wait_judge(&judge, 1).await.len(), 1);
    let verdict = tokio::time::timeout(Duration::from_secs(2), worker.gateway_rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        &verdict,
        GatewayEvent::Judged { image: Some(_), .. }
    ));
    // The immutable candidate already belongs to the judged message. New text
    // consumes the one recent association but must not replace that candidate.
    worker
        .handle_gateway_event(chat("嗯", "later-human", now + 2))
        .await;
    assert!(worker
        .participation
        .lock()
        .unwrap()
        .image_for(GROUP, "judged-picture")
        .is_none());
    worker.handle_gateway_event(verdict).await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    let body = writer.requests()[0].1.to_string();
    assert!(body.contains("早先图片里的猫"));
    assert!(body.contains("紧邻上一条成员消息的图片"));
    assert_eq!(eyes.calls(), 1);
}

#[tokio::test]
async fn disabling_a_group_clears_its_previous_image_and_missing_role_never_collects() {
    let mock = MockQq::start().await;
    let writer = Relay::start([(200, answer("文字回答")), (200, answer("直接看图"))]).await;
    let eyes = Relay::start([]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_image_roles(&store, &writer, &eyes, true);
    collection(&store, true, 6);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(with_image(chat("先前的图", "before-off", now), &eyes))
        .await;
    let roster = crate::notify::groups::load(&store).unwrap();
    crate::notify::groups::save_changes(
        &store,
        roster.revision,
        crate::notify::groups::RosterEdit {
            enabled: &[],
            assistant: &[(1, false)],
            rename: None,
        },
        "solo",
        now,
    )
    .unwrap();
    worker.reload_settings();
    add_group(&store, GROUP);
    worker
        .handle_gateway_event(at("继续说", "after-off", now + 1))
        .await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    wait_idle(&worker).await;
    assert_eq!(eyes.downloads.load(Ordering::Relaxed), 0);
    let (mut cfg, revision) = store::load_config(&store).unwrap();
    cfg.llm.vision_provider.clear();
    cfg.llm.vision_model.clear();
    store::save_config(&store, &cfg, revision).unwrap();
    worker
        .handle_gateway_event(with_image(at("这个图", "no-image-role", now + 5), &eyes))
        .await;
    assert_eq!(wait_messages(&mock, 2).await.len(), 2);
    wait_idle(&worker).await;
    assert!(writer.requests()[1].1.to_string().contains("image_url"));
    assert_eq!(eyes.calls(), 0);
    assert_eq!(eyes.downloads.load(Ordering::Relaxed), 1);
    assert_eq!(
        worker.status(now, &single_node())["image_collection"]["extra_used"],
        0
    );
    assert!(!store.data_dir().join("stickers.json").exists());
}
