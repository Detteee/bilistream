//! Actual Worker/model-wire coverage for personality, facts and optional captions.
use super::*;

#[tokio::test]
async fn ordinary_reply_keeps_the_question_and_applies_evidence_rules_above_custom_persona() {
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer("toitoi也来打新赛季了"))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let custom = "保留的自定义人格，喜欢轻松聊天。";
    store::save_personas(
        &store,
        &store::Personas {
            default_id: Some("custom".into()),
            cards: vec![store::PersonaCard {
                id: "custom".into(), name: "自定义".into(), content: custom.into(), updated_at: 0,
            }],
        },
        None,
        "solo",
        1,
    ).unwrap();
    let (mut worker, now) = worker_with(&store).await;
    worker.handle_gateway_event(at("toitoi 怎么也打派了", "persona-question", now)).await;
    assert_eq!(wait_messages(&mock, 1).await.len(), 1);
    let requests = relay.requests();
    assert_eq!(requests.len(), 1);
    let messages = requests[0].1["messages"].as_array().unwrap();
    let head = messages[0]["content"].as_str().unwrap();
    assert!(head.starts_with(custom), "custom card is preserved verbatim");
    assert!(head.contains("当前场景：QQ 群聊"));
    assert!(head.contains("随口感叹或玩笑则接住它"));
    assert!(head.contains("没有本人说法或明确记录，就不知道为什么这样安排"));
    assert!(head.contains("自己的旧回复可能说错"));
    assert!(!head.contains("哪个台"));
    assert_eq!(messages.last().unwrap()["content"], "toitoi 怎么也打派了");
    assert_eq!(store::default_card(&store).unwrap(), custom);
}

#[tokio::test]
async fn premiere_caption_carries_event_type_and_can_skip_without_second_model_call() {
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer(crate::notify::llm::prompt::CAPTION_SKIP))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    let (worker, now) = worker_with(&store).await;
    let mut event = go_live("stream.live:premiere:hinano", "橘ひなの", "Progress / 橘ひなの");
    event.extra.live.as_mut().unwrap().is_premiere = true;
    let result = worker.live_comment(&[event], now).await;
    assert_eq!(result, Err(Miss::NoComment));
    let requests = relay.requests();
    assert_eq!(requests.len(), 1, "skipping never buys a rewrite or fallback call");
    let messages = requests[0].1["messages"].as_array().unwrap();
    let head = messages[0]["content"].as_str().unwrap();
    assert!(head.starts_with(crate::notify::llm::prompt::DEFAULT_PERSONA));
    assert!(head.contains("不要复述通知"));
    assert!(head.contains("没有合适的话可以不补"));
    assert!(head.contains("零散旧标题不等于完整近况"));
    let data = messages.last().unwrap()["content"].as_str().unwrap();
    assert!(data.contains("类型：视频首映"));
    assert!(data.contains("不代表主播此刻在直播或现场演出"));
    assert!(data.contains("Progress / 橘ひなの"));
    assert!(!data.contains("本次联动信息"));
    assert!(mock.messages().is_empty(), "caption generation itself sends no public message");
}

#[tokio::test]
async fn title_narration_is_rejected_once_for_captions_but_allowed_in_ordinary_replies() {
    let caption = "LTK 这几位又凑一起了，标题那句“把皇帝宿在心里”还挺中二的";
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer(caption)), (200, answer(caption))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    let events = [go_live(
        "stream.live:youtube:sena",
        "空澄セナ",
        "【LoL】心に皇帝を宿す #LTK 【空澄セナ/ぶいすぽっ！】",
    )];
    assert_eq!(
        worker.live_comment(&events, now).await,
        Err(Miss::TitleEcho)
    );
    assert_eq!(
        worker.live_comment(&events, now).await,
        Err(Miss::TitleEcho)
    );
    assert_eq!(
        relay.calls(),
        1,
        "rejected captions are shared without a rewrite"
    );
    assert!(mock.messages().is_empty());
    let request = &relay.requests()[0].1;
    let head = request["messages"][0]["content"].as_str().unwrap();
    assert!(head.contains("不要翻译、引用或改写标题"));
    assert!(head.contains("不要点评标题的措辞"));

    worker
        .handle_gateway_event(at("帮我翻译这个标题", "title-question", now))
        .await;
    let sent = wait_messages(&mock, 1).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].1["content"], caption);
    assert_eq!(relay.calls(), 2);
    let requests = relay.requests();
    let ordinary_head = requests[1].1["messages"][0]["content"].as_str().unwrap();
    assert!(!ordinary_head.contains("不要翻译、引用或改写标题"));
}

#[tokio::test]
async fn cover_pixels_and_description_keep_their_promotional_provenance() {
    for pixels in [false, true] {
        let mock = MockQq::start().await;
        let writer = Relay::start([(200, answer(crate::notify::llm::prompt::CAPTION_SKIP))]).await;
        let eyes = Relay::start([(200, answer("水蓝底色，粉红色字体"))]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_image_roles(&store, &writer, &eyes, pixels);
        let (worker, now) = worker_with(&store).await;
        let mut event = go_live("stream.live:cover:hinano", "橘ひなの", "Progress / 橘ひなの");
        let live = event.extra.live.as_mut().unwrap();
        live.is_premiere = true;
        live.thumbnail = Some(image_attachment(&eyes).url);
        assert_eq!(worker.live_comment(&[event], now).await, Err(Miss::NoComment));
        assert_eq!(writer.calls(), 1);
        assert_eq!(eyes.calls(), usize::from(!pixels));
        let request = writer.requests()[0].1.to_string();
        assert!(request.contains("类型：视频首映"));
        assert!(request.contains("封面不是直播实况"));
        assert!(request.contains("风格和配色不说明主播的心情或计划"));
        assert!(request.contains("不代表正在发生的画面"));
        assert_eq!(request.contains("image_url"), pixels);
        if !pixels {
            assert!(request.contains("本次通知的封面参考"));
            assert!(request.contains("水蓝底色，粉红色字体"));
            assert!(!request.contains("本轮图片描述"));
            assert_neutral_image_request(&eyes.requests()[0].1);
        }
        assert!(!request.contains("能推的就推"));
    }
}
