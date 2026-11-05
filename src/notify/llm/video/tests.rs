use super::*;

fn request() -> Request {
    Request {
        source: request::Source::Qq(
            "https://multimedia.nt.qq.com.cn/video.mp4?token=SECRET".to_owned(),
        ),
        label: "本轮视频 E1.S1".to_owned(),
        range: None,
        question: "总结视频".to_owned(),
    }
}

#[tokio::test]
async fn no_visual_route_does_not_download_video_and_busy_or_short_budget_does_not_start_work() {
    let _serial = VIDEO_TEST_LOCK.lock().await;
    crate::install_crypto_provider();
    let http = reqwest::Client::new();
    let plan = ReplyPlan::default();
    let result = prepare(
        &http,
        &plan,
        request(),
        Instant::now() + Duration::from_secs(120),
        || true,
        std::future::pending(),
    )
    .await;
    assert!(result.image.is_none());
    assert!(result.evidence.contains("没有视觉路线"));
    assert!(!result.evidence.contains("SECRET"));
    assert_eq!(VIDEO_SLOT.available_permits(), 1);
    let permit = VIDEO_SLOT.try_acquire().unwrap();
    let result = prepare(
        &http,
        &plan,
        request(),
        Instant::now() + Duration::from_secs(120),
        || true,
        std::future::pending(),
    )
    .await;
    assert!(result.evidence.contains("未排队"));
    drop(permit);
    let result = prepare(
        &http,
        &plan,
        request(),
        Instant::now() + Duration::from_secs(49),
        || true,
        std::future::pending(),
    )
    .await;
    assert!(result.evidence.contains("剩余时间不足"));
}

#[tokio::test]
async fn cancellation_observed_before_return_releases_video_admission() {
    let _serial = VIDEO_TEST_LOCK.lock().await;
    crate::install_crypto_provider();
    let http = reqwest::Client::new();
    let result = prepare(
        &http,
        &ReplyPlan::default(),
        request(),
        Instant::now() + Duration::from_secs(120),
        || true,
        std::future::ready(()),
    )
    .await;
    assert!(result.evidence.contains("已取消"));
    assert_eq!(VIDEO_SLOT.available_permits(), 1);
}

#[tokio::test]
async fn revoked_owner_refuses_video_admission_before_the_cancellation_watcher() {
    let _serial = VIDEO_TEST_LOCK.lock().await;
    crate::install_crypto_provider();
    let http = reqwest::Client::new();
    let held = VIDEO_SLOT.try_acquire().unwrap();
    let result = prepare(
        &http,
        &ReplyPlan::default(),
        request(),
        Instant::now() + Duration::from_secs(120),
        || false,
        std::future::pending(),
    )
    .await;
    assert!(result.evidence.contains("已取消"));
    assert!(!result.evidence.contains("未排队"));
    assert!(result.image.is_none());
    drop(held);
    assert_eq!(VIDEO_SLOT.available_permits(), 1);
}

#[test]
fn time_budget_preserves_reply_and_description_reserves() {
    let now = Instant::now();
    assert!(media_deadline(now + Duration::from_secs(49), REPLY_RESERVE).is_none());
    assert!(media_deadline(
        now + Duration::from_secs(74),
        REPLY_RESERVE + DESCRIPTION_RESERVE
    )
    .is_none());
    let deadline = media_deadline(now + Duration::from_secs(300), REPLY_RESERVE).unwrap();
    assert!(deadline <= Instant::now() + MEDIA_TIMEOUT);
    let deadline = media_deadline(now + Duration::from_secs(80), REPLY_RESERVE).unwrap();
    assert_eq!(deadline, now + Duration::from_secs(30));
}

#[test]
fn qq_media_boundary_rejects_other_hosts_redirect_credentials_and_ports() {
    crate::install_crypto_provider();
    assert!(qq_request("https://multimedia.nt.qq.com.cn/download?token=SECRET").is_ok());
    for url in [
        "http://multimedia.nt.qq.com.cn/video.mp4",
        "https://multimedia.nt.qq.com.cn:8443/video.mp4",
        "https://user@multimedia.nt.qq.com.cn/video.mp4",
        "https://multimedia.nt.qq.com.cn.evil.invalid/video.mp4",
        "https://127.0.0.1/video.mp4",
        "https://localhost/video.mp4",
        "file:///tmp/video.mp4",
    ] {
        assert!(qq_request(url).is_err(), "{url}");
    }
}

#[test]
fn frame_evidence_is_temporal_and_does_not_claim_current_pixels_or_audio() {
    let coverage = VideoCoverage {
        duration_ms: 20_000,
        interval_ms: (1_000, 10_000),
        samples_ms: [1000, 5000, 9900, 0, 0, 0],
        sample_count: 3,
        partial: true,
    };
    let note = frame_note(Some(&coverage));
    assert!(note.contains("1.000–10.000"));
    assert!(note.contains("1.000、5.000、9.900"));
    assert!(note.contains("部分取帧失败"));
    assert!(note.contains("非精确PTS"));
    assert!(!note.contains("已经看过"));
    assert!(!note.contains("听到"));
}

#[tokio::test]
async fn operation_private_directory_is_owned_until_drop() {
    let directory = TemporaryDirectory::create().await.unwrap();
    let path = directory.0.clone();
    assert!(path.is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    drop(directory);
    assert!(!path.exists());
}

#[test]
fn subtitle_reference_preserves_timed_evidence_beyond_image_description_limit() {
    let text = format!(
        "[1.000–2.000s] {}\n[3.000–4.000s] 最后一句 https://example.invalid/?token=SECRET",
        "字幕".repeat(600)
    );
    let rendered = subtitle_reference(&text);
    assert!(rendered.chars().count() > 1200);
    assert!(rendered.contains("\n[3.000–4.000s] 最后一句"));
    assert!(!rendered.contains("SECRET"));
    assert!(!rendered.contains("example.invalid"));
}

#[tokio::test]
async fn actual_video_pixels_reach_model_as_jpeg_and_timestamped_evidence() {
    use crate::notify::config::{Auth, LlmModel, Protocol, Provider, ThinkingFormat};
    use crate::notify::llm::{Message, Route};
    use crate::notify::store::LlmProvider;
    use serde_json::json;

    let _serial = VIDEO_TEST_LOCK.lock().await;
    crate::install_crypto_provider();
    for name in ["ffprobe", "ffmpeg"] {
        let mut command = std::process::Command::new(
            crate::plugins::subprocess::executable_command(&format!("{name}.exe"), name),
        );
        command.arg("-version");
        crate::plugins::subprocess::configure_no_window(&mut command);
        match crate::plugins::subprocess::command_output_with_timeout(
            command,
            Duration::from_secs(3),
            "video fixture dependency",
        )
        .await
        {
            Ok(output) => assert!(output.status.success()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                eprintln!("{name} unavailable; real video wire fixture skipped");
                return;
            }
            Err(error) => panic!("video dependency check: {error}"),
        }
    }
    let directory = TemporaryDirectory::create().await.unwrap();
    let path = directory.0.join("input.mp4");
    std::fs::write(&path, include_bytes!("fixtures/colors.mp4")).unwrap();
    let mut prepared = Prepared::default();
    finish_visual(
        &mut prepared,
        &path,
        None,
        Instant::now() + Duration::from_secs(15),
        &|| true,
        std::future::pending(),
    )
    .await;
    std::fs::remove_file(path).unwrap();
    let image = prepared
        .image
        .take()
        .expect("real MP4 should yield visual evidence");
    let expected = image.base64.clone();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&expected)
        .unwrap();
    let pixels = image::load_from_memory(&bytes).unwrap();
    assert!(pixels.width() > 1000 && pixels.height() > 500);
    assert!(matches!(
        image.picture,
        Picture::Video(VideoCoverage {
            sample_count: 6,
            ..
        })
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let capture = std::sync::Arc::clone(&seen);
    let app = axum::Router::new().route(
        "/chat/completions",
        axum::routing::post(move |axum::Json(body): axum::Json<serde_json::Value>| {
            capture.lock().unwrap().push(body);
            async { axum::Json(json!({"choices":[{"message":{"content":"颜色依次变化"}}]})) }
        }),
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let model = LlmModel {
        id: "test-model".to_owned(),
        vision: true,
        ..LlmModel::default()
    };
    let provider = Provider {
        id: "video-test".to_owned(),
        name: "video-test".to_owned(),
        protocol: Protocol::ChatCompletions,
        auth: Auth::Auto,
        thinking_format: ThinkingFormat::Openai,
        models: vec![model.clone()],
    };
    let route = Route::new(
        &provider,
        LlmProvider::new(
            "video-test",
            format!("http://{address}").as_str(),
            "test-key",
        ),
        model,
    );
    let messages = [
        Message::user(format!("总结视频颜色\n【视频材料】{}", prepared.evidence)).with_image(image),
    ];
    let answer = complete::chat(&complete::client(), &[route], &messages, None)
        .await
        .unwrap();
    assert_eq!(answer, "颜色依次变化");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let content = seen[0]["messages"][0]["content"].as_array().unwrap();
    let sent = content
        .iter()
        .find_map(|part| part["image_url"]["url"].as_str())
        .unwrap();
    assert_eq!(sent, format!("data:image/jpeg;base64,{expected}"));
    assert!(content
        .iter()
        .filter_map(|part| part["text"].as_str())
        .any(|text| text.contains("格6=5.750秒")));
    server.abort();
}
