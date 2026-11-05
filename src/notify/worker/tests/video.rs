use super::*;

#[tokio::test]
async fn explicit_video_requests_never_prepare_a_different_image() {
    let _serial = crate::notify::llm::video::VIDEO_TEST_LOCK.lock().await;
    for (content, videos, reason) in [
        ("总结这个视频", vec![], "未提供"),
        (
            "总结这个视频",
            vec![
                "https://multimedia.nt.qq.com/a.mp4",
                "https://multimedia.nt.qq.com/b.mp4",
            ],
            "不唯一",
        ),
        ("总结这个视频", vec!["http://127.0.0.1/private.mp4"], "视频"),
    ] {
        let mock = MockQq::start().await;
        let writer = Relay::start([(200, answer("这次没有取得视频画面"))]).await;
        let eyes = Relay::start([]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_image_roles(&store, &writer, &eyes, false);
        tick_the_assistant(&store);
        let (mut worker, now) = worker_with(&store).await;
        let mut attachments =
            vec![json!({"content_type":"image/png", "url":format!("{}/image.png", eyes.base())})];
        attachments.extend(
            videos
                .into_iter()
                .map(|url| json!({"content_type":"video/mp4", "url":url})),
        );
        let event = gateway::parse_dispatch(
            "GROUP_AT_MESSAGE_CREATE",
            &json!({
                "id":"video-target", "group_openid":GROUP, "author":{"member_openid":"author"},
                "message_type":0, "content":content, "attachments":attachments
            }),
            now,
        )
        .unwrap();
        worker.handle_gateway_event(event).await;
        assert_eq!(wait_messages(&mock, 1).await.len(), 1);
        let body = writer.requests()[0].1.to_string();
        assert!(
            body.contains("【视频材料】") && body.contains(reason),
            "{body}"
        );
        assert!(!body.contains("image_url"));
        assert_eq!(eyes.calls(), 0);
        assert_eq!(eyes.downloads.load(Ordering::Relaxed), 0);
        assert!(!body.contains("private.mp4"));
    }
}

#[tokio::test]
async fn shared_or_inner_requests_do_not_start_video_preparation() {
    for (content, nested) in [
        ("这个视频不错", "总结这个视频"),
        ("不用看视频", "请分析视频"),
        ("", "总结一下"),
    ] {
        let mock = MockQq::start().await;
        let writer = Relay::start([(200, answer("收到分享"))]).await;
        let (_temp, store) = store();
        configure(&store, &mock, OPENID);
        configure_assistant(&store, &writer, true);
        tick_the_assistant(&store);
        let (mut worker, now) = worker_with(&store).await;
        let event = gateway::parse_dispatch("GROUP_AT_MESSAGE_CREATE", &json!({
            "id":"video-share", "group_openid":GROUP, "author":{"member_openid":"author"},
            "message_type":103, "content":content,
            "msg_elements":[{"message_type":102,"content":nested,"msg_elements":[{
                "message_type":0,"content":nested,"attachments":[{"content_type":"video/mp4","url":"https://multimedia.nt.qq.com/video.mp4?rkey=private"}]
            }]}]
        }), now).unwrap();
        worker.handle_gateway_event(event).await;
        assert_eq!(wait_messages(&mock, 1).await.len(), 1);
        let body = writer.requests()[0].1.to_string();
        assert!(!body.contains("【视频材料】"));
        assert!(body.contains("视频（未读取）"));
        assert!(!body.contains("rkey=private"));
    }
}
