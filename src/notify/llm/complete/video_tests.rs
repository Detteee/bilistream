use super::*;

fn video_image() -> Image {
    Image {
        media_type: "image/jpeg",
        base64: "AAAA".into(),
        picture: Picture::Video(crate::notify::llm::VideoCoverage {
            duration_ms: 6000,
            interval_ms: (0, 6000),
            samples_ms: [0, 1150, 2300, 3450, 4600, 5750],
            sample_count: 6,
            partial: false,
        }),
    }
}

#[tokio::test]
async fn all_protocols_remove_video_pixels_and_preserve_text_evidence_on_retry() {
    for protocol in [
        Protocol::ChatCompletions,
        Protocol::Responses,
        Protocol::AnthropicMessages,
    ] {
        let relay = Relay::start([
            Reply::status(400),
            protocol_answer(protocol, "依据文字材料回答"),
        ])
        .await;
        let messages = [Message::user("总结这个视频\n【视频材料】字幕[1.0–2.0秒] 欢迎大家\nImage View描述：蓝色方块变成红色。")
            .with_image(video_image())];
        assert_eq!(
            chat(&client(), &[relay.route(protocol)], &messages, None)
                .await
                .unwrap(),
            "依据文字材料回答"
        );
        let seen = relay.seen();
        assert_eq!(seen.len(), 2);
        let image = seen[0].body.to_string();
        assert!(image.contains("【视频采样】") && image.contains("格6=5.750秒"));
        assert!(image.contains("AAAA"));
        let text = seen[1].body.to_string();
        assert!(text.contains("本次请求没有视频画面"));
        assert!(text.contains("字幕[1.0–2.0秒] 欢迎大家") && text.contains("蓝色方块变成红色"));
        assert!(!text.contains("【视频采样】") && !text.contains("AAAA"));
    }
}

#[tokio::test]
async fn video_frame_note_and_dynamic_question_reach_one_image_view_call() {
    let relay = Relay::start([Reply::text("先红后蓝")]).await;
    let instruction = format!("描述视频采样中的{}", "颜色变化");
    let result = describe_with(
        &client(),
        &relay.route(Protocol::ChatCompletions),
        video_image(),
        &instruction,
    )
    .await
    .unwrap();
    assert_eq!(result, "先红后蓝");
    let seen = relay.seen();
    assert_eq!(seen.len(), 1);
    let body = seen[0].body.to_string();
    assert!(body.contains("描述视频采样中的颜色变化"));
    assert!(body.contains("【视频采样】") && body.contains("非精确PTS"));
    assert!(seen[0].body["tools"].is_null());
}
