//! Request and diagnostic regressions through real Worker/HTTP boundaries.
use super::*;

#[test]
fn generation_failures_are_distinct_from_successful_qq_fallback_delivery() {
    // A thread-scoped dispatch covers spawned Worker jobs on this runtime too.
    // It is never installed as the process default.
    let (dispatch, logs) = crate::logging::test_capture::subscriber(tracing::Level::INFO);
    tracing::dispatcher::with_default(&dispatch, || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                for (status, response, reason, direct) in [
                    (
                        400,
                        json!({"error": {"message": "synthetic-private-response"}}),
                        "上游拒绝请求（HTTP 400）",
                        false,
                    ),
                    (
                        503,
                        json!({"error": {"message": "synthetic-private-response"}}),
                        "上游返回错误（HTTP 503）",
                        false,
                    ),
                    (200, answer("  "), "上游未返回可用内容", false),
                    (
                        400,
                        json!({"error": {"message": "synthetic-private-response"}}),
                        "上游拒绝请求（HTTP 400）",
                        true,
                    ),
                ] {
                    let before = logs.text().len();
                    let mock = MockQq::start().await;
                    let relay = Relay::start([(status, response)]).await;
                    let (_temp, store) = store();
                    configure(&store, &mock, OPENID);
                    configure_assistant(&store, &relay, true);
                    tick_the_assistant(&store);
                    let (mut worker, now) = worker_with(&store).await;
                    let event = if direct {
                        private("synthetic-private-request", "private-id", now)
                    } else {
                        at("synthetic-private-request", "private-id", now)
                    };
                    worker.handle_gateway_event(event).await;
                    let sent = wait_messages(&mock, 1).await;
                    assert_eq!(sent.len(), 1);
                    assert_eq!(sent[0].1["content"], crate::notify::llm::FAILED_LINE);
                    tokio::time::timeout(Duration::from_secs(2), async {
                        while !logs.text()[before..].contains("QQ 群助手发送结果") {
                            tokio::task::yield_now().await;
                        }
                    })
                    .await
                    .expect("QQ completion must be logged");
                    let text = logs.text();
                    let current = &text[before..];
                    let failures: Vec<_> = current
                        .lines()
                        .filter(|line| line.contains("助手生成失败："))
                        .collect();
                    assert_eq!(failures.len(), 1, "{current}");
                    let failure = failures[0];
                    assert!(failure.contains("WARN"), "{failure}");
                    assert!(failure.contains(reason), "{failure}");
                    assert!(failure.contains("耗时"), "{failure}");
                    assert!(failure.contains("准备发送兜底短句"), "{failure}");
                    if direct {
                        assert!(failure.contains("QQ 私聊助手"), "{failure}");
                        assert!(failure.contains("触发 私聊消息"), "{failure}");
                    } else {
                        assert!(failure.contains("QQ 群助手"), "{failure}");
                        assert!(failure.contains("触发 @ 呼叫"), "{failure}");
                    }
                    if status == 200 {
                        assert!(!failure.contains("HTTP"), "{failure}");
                    }
                    for private in [
                        "synthetic-private-request",
                        "synthetic-private-response",
                        "test-key",
                        "private-id",
                        GROUP,
                        OPENID,
                        relay.base(),
                    ] {
                        assert!(!failure.contains(private), "{failure}");
                    }
                    let delivery = current
                        .lines()
                        .find(|line| line.contains("QQ 群助手发送结果"))
                        .unwrap();
                    assert!(delivery.contains("sent=true"), "{delivery}");
                    if !direct {
                        assert!(delivery.contains("http=200"), "{delivery}");
                    }
                    assert_eq!(relay.calls(), 1, "no extra generation call");
                }
            });
    });
}

#[tokio::test]
async fn a_bare_mention_reaches_the_relay_with_context_and_no_fabricated_history() {
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("我在，刚才那句怎么了"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(chat("刚才那句总算是怎么来的", "earlier-line", now))
        .await;
    worker
        .handle_gateway_event(at(" <@!BOTID> \t", "bare-mention", now + 1))
        .await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    wait_ours(&worker, GROUP, now + 1).await;
    let requests = relay.requests();
    assert_eq!(requests.len(), 1);
    let messages = requests[0].1["messages"].as_array().unwrap();
    let turn = messages.last().unwrap()["content"].as_str().unwrap();
    assert_eq!(turn, "（本条消息没有文字；成员 @ 了你。）");
    let reference = messages[messages.len() - 2]["content"].as_str().unwrap();
    assert_eq!(reference.matches("刚才那句总算是怎么来的").count(), 1);
    assert!(reference.contains("结合当前可见的对话和引用"));
    assert!(!reference.contains("多半是个表情"));
    assert!(!reference.contains("平台没转过来的附件"));
    let history = worker
        .participation
        .lock()
        .unwrap()
        .judge_snapshot(GROUP, now + 1);
    assert!(history.log.iter().all(|line| !line.text.contains(turn)));
    let raw = history
        .log
        .iter()
        .find(|line| line.msg_id == "bare-mention")
        .unwrap();
    assert!(raw.text.is_empty(), "metadata stays out of room history");
}

#[tokio::test]
async fn blank_quotes_unknown_attachments_and_private_inputs_keep_their_semantics() {
    for kind in ["quote", "missing-quote", "attachment", "private", "text"] {
        let mock = MockQq::start().await;
        let relay = Relay::start([(200, answer("收到"))]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &relay, true);
        tick_the_assistant(&store);
        let (mut worker, now) = worker_with(&store).await;
        let mut event = if kind == "private" {
            private("", "empty-direct", now)
        } else {
            at(
                if kind == "text" {
                    "这句照原文"
                } else {
                    ""
                },
                "turn",
                now,
            )
        };
        if let GatewayEvent::GroupAt {
            attachment, quote, ..
        } = &mut event
        {
            if kind == "quote" || kind == "missing-quote" {
                *quote = Some(gateway::Quote {
                    ids: vec!["unknown-reference".into()],
                    content: if kind == "quote" {
                        "前辈的愿望".into()
                    } else {
                        String::new()
                    },
                    attachment: None,
                });
            } else if kind == "attachment" {
                *attachment = Some(gateway::Attachment {
                    content_type: "application/octet-stream".into(),
                    url: format!("{}/unknown-attachment", relay.base()),
                    asr: None,
                });
            }
        }
        worker.handle_gateway_event(event).await;
        assert_eq!(wait_messages(&mock, 1).await.len(), 1, "{kind}");
        let requests = relay.requests();
        assert_eq!(requests.len(), 1, "{kind}");
        let messages = requests[0].1["messages"].as_array().unwrap();
        let user = messages.last().unwrap()["content"].as_str().unwrap();
        match kind {
            "quote" => assert_eq!(user, "（引用了群里一条消息：「前辈的愿望」）\n"),
            "missing-quote" => assert_eq!(user, "（引用了一条消息，原文没拿到）\n"),
            "attachment" => assert_eq!(user, "（本条消息没有文字；成员 @ 了你。）"),
            "private" => assert_eq!(user, "（本条消息没有文字。）"),
            "text" => assert_eq!(user, "这句照原文"),
            _ => unreachable!(),
        }
        let reference = messages[messages.len() - 2]["content"].as_str().unwrap();
        assert!(!reference.contains("多半是个表情"), "{kind}: {reference}");
        assert!(!requests[0].1.to_string().contains("unknown-attachment"));
    }
}

#[tokio::test]
async fn a_blank_image_turn_keeps_its_pixels_or_description_beside_the_nonempty_text() {
    for pixels in [true, false] {
        let mock = MockQq::start().await;
        let writer = Relay::start([(200, answer("这只猫挺困的"))]).await;
        let eyes = Relay::start([(200, image_facts("打哈欠的小猫"))]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_image_roles(&store, &writer, &eyes, pixels);
        tick_the_assistant(&store);
        let (mut worker, now) = worker_with(&store).await;
        let mut event = at("", "blank-image", now);
        if let GatewayEvent::GroupAt { attachment, .. } = &mut event {
            *attachment = Some(image_attachment(&eyes));
        }
        worker.handle_gateway_event(event).await;
        assert_eq!(wait_messages(&mock, 1).await.len(), 1);
        let requests = writer.requests();
        assert_eq!(requests.len(), 1);
        let messages = requests[0].1["messages"].as_array().unwrap();
        let content = &messages.last().unwrap()["content"];
        let text = if pixels { &content[0]["text"] } else { content };
        assert_eq!(text, "（本条消息没有文字；成员 @ 了你。）");
        let reference = messages[messages.len() - 2]["content"].as_str().unwrap();
        if pixels {
            assert!(content[1]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,"));
            assert!(reference.contains("只发了这张图"), "{reference}");
        } else {
            assert!(reference.contains("打哈欠的小猫"), "{reference}");
            assert!(reference.contains("像素没有直接交给你"), "{reference}");
        }
        assert!(!reference.contains("指向不清时"), "{reference}");
        assert_eq!(eyes.calls(), usize::from(!pixels));
        assert_eq!(eyes.downloads.load(Ordering::Relaxed), 1);
        assert!(!requests[0].1.to_string().contains("rkey"));
    }
}
