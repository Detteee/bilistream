use super::*;
use serde_json::json;
use std::time::Duration;

fn id(part: u32) -> VideoId {
    VideoId {
        bvid: "BV1bK411W797".to_owned(),
        part,
    }
}

fn metadata(formats: Value) -> Value {
    json!({"id":"BV1bK411W797_p2", "title":"分P示例", "duration":90.314, "formats": formats})
}

fn format(height: u32, url: &str) -> Value {
    json!({"url":url, "ext":"mp4", "vcodec":"avc1.64001E", "acodec":"none", "height":height, "protocol":"https"})
}

#[test]
fn normalizes_complete_bv_url_and_part_identity() {
    let first = parse_target("BV1bK411W797").unwrap();
    for input in [
        "https://www.bilibili.com/video/BV1bK411W797/",
        "https://bilibili.com/video/BV1bK411W797?p=1&share_source=copy#reply",
        "https://m.bilibili.com/video/BV1bK411W797?p=01",
        "www.bilibili.com/video/BV1bK411W797",
    ] {
        assert_eq!(parse_target(input), Some(first.clone()), "{input}");
    }
    let second = parse_target("https://www.bilibili.com/video/BV1bK411W797?p=2").unwrap();
    assert_ne!(first.canonical_key(), second.canonical_key());
    assert_eq!(second.canonical_key(), id(2).canonical_url());
    assert_eq!(
        parse_target("b23.tv/aBC123?share=copy")
            .unwrap()
            .canonical_key(),
        "https://b23.tv/aBC123"
    );
}

#[test]
fn rejects_unrelated_urls_credentials_ports_and_invalid_parts() {
    for input in [
        "BV1bK411W797extra",
        "总结 BV1bK411W797",
        "https://example.com/video/BV1bK411W797",
        "https://bilibili.com.example.com/video/BV1bK411W797",
        "https://www.bilibili.com:444/video/BV1bK411W797",
        "https://user@www.bilibili.com/video/BV1bK411W797",
        "https://www.bilibili.com/video/BV1bK411W797?p=0",
        "https://www.bilibili.com/video/BV1bK411W797?p=-1",
        "https://www.bilibili.com/video/BV1bK411W797?p=1&p=2",
        "https://www.bilibili.com/video/BV1bK411W797?p=4294967296",
        "https://www.bilibili.com/video/BV1bK411W797?p=abc",
        "https://b23.tv/",
        "https://b23.tv/a/b",
        "https://b23.tv/a%2fb",
        "https://b23.tv/a\\b",
        "http://www.bilibili.com/video/BV1bK411W797",
        "https://www.bilibili.com/bangumi/play/ep1234",
        "https://www.bilibili.com/video/BV1bK411W797\n?x=1",
    ] {
        assert!(parse_target(input).is_none(), "{input}");
    }
}

#[test]
fn shortlinks_preserve_part_and_reject_unvalidated_hops() {
    let current = Url::parse("https://b23.tv/first?p=2").unwrap();
    let target =
        redirect_target(&current, "https://www.bilibili.com/video/BV1bK411W797", 3).unwrap();
    assert_eq!(target, Target::Video(id(2)));
    let next = redirect_target(&current, "/second", 1).unwrap();
    assert_eq!(next.canonical_key(), "https://b23.tv/second?p=2");
    assert!(redirect_target(
        &current,
        "https://www.bilibili.com/video/BV1bK411W797?p=1",
        1
    )
    .is_err());
    for location in [
        "https://evil.invalid/a",
        "http://b23.tv/other",
        "https://127.0.0.1/a",
        "https://user@b23.tv/other",
        "https://www.bilibili.com/read/cv1",
    ] {
        assert!(
            redirect_target(&current, location, 1).is_err(),
            "{location}"
        );
    }
    assert!(redirect_target(&current, "/second", 4).is_err());
    assert!(!format!("{next:?}").contains("second"));
}

#[test]
fn extractor_command_is_anonymous_metadata_only() {
    let command = metadata_command(&id(2));
    let args: Vec<_> = command
        .get_args()
        .map(|arg| arg.to_str().unwrap())
        .collect();
    for flag in [
        "--dump-single-json",
        "--skip-download",
        "--simulate",
        "--ignore-config",
        "--no-cookies",
        "--no-cookies-from-browser",
        "--no-playlist",
        "--no-cache-dir",
    ] {
        assert!(args.contains(&flag), "{flag}");
    }
    for flag in [
        "--write-subs",
        "--write-auto-subs",
        "--list-subs",
        "--cookies",
        "--cookies-from-browser",
        "--netrc",
        "--write-info-json",
        "--exec",
        "-o",
        "--output",
    ] {
        assert!(!args.contains(&flag), "{flag}");
    }
    assert!(args
        .windows(2)
        .any(|args| args == ["--socket-timeout", "5"]));
    assert!(args.windows(2).any(|args| args == ["--retries", "0"]));
    assert!(args
        .windows(2)
        .any(|args| args == ["--extractor-retries", "0"]));
    assert_eq!(
        &args[args.len() - 2..],
        ["--", id(2).canonical_url().as_str()]
    );
}

#[test]
fn selects_direct_360_track_and_retains_metadata_without_media() {
    let values = json!([
        format(720, "https://cdn.bilivideo.com/high.m4s"),
        format(480, "https://cdn.bilivideo.com/medium.mp4"),
        format(360, "https://cdn.bilivideo.com/low.m4s?token=SIGNED_SECRET"),
    ]);
    let parsed = parse_metadata(&serde_json::to_vec(&metadata(values)).unwrap(), id(2)).unwrap();
    assert_eq!(parsed.source, id(2));
    assert_eq!(parsed.title, "分P示例");
    assert_eq!(parsed.duration, Some(90.314));
    assert_eq!(parsed.media.as_ref().unwrap().height, 360);
    assert!(!format!("{parsed:?}").contains("SIGNED_SECRET"));
    let parsed = parse_metadata(&serde_json::to_vec(&metadata(json!([]))).unwrap(), id(2)).unwrap();
    assert!(parsed.media.is_none());
    assert_eq!(parsed.duration, Some(90.314));
}

#[test]
fn rejects_wrong_video_part_playlists_and_malformed_metadata() {
    let mut value = metadata(json!([]));
    for rejected in [
        "BV1bK411W797_p1",
        "BV1bK411W797",
        "BV1xK411W798_p2",
        "12345",
    ] {
        value["id"] = json!(rejected);
        assert!(parse_metadata(&serde_json::to_vec(&value).unwrap(), id(2)).is_err());
    }
    value["id"] = json!("BV1bK411W797_p2");
    value["entries"] = json!([]);
    assert!(parse_metadata(&serde_json::to_vec(&value).unwrap(), id(2)).is_err());
    assert!(parse_metadata(b"not json", id(2)).is_err());
    assert!(parse_metadata(&vec![b' '; MAX_METADATA_BYTES + 1], id(2)).is_err());
}

#[test]
fn rejects_manifests_fragments_audio_drm_and_non_cdn_urls() {
    for url in [
        "https://cdn.bilivideo.com/master.m3u8",
        "https://cdn.bilivideo.com/video.mpd",
        "http://cdn.bilivideo.com/video.mp4",
        "https://cdn.bilivideo.com:8443/video.mp4",
        "https://user@cdn.bilivideo.com/video.mp4",
        "https://cdn.bilivideo.com.evil.invalid/video.mp4",
        "https://127.0.0.1/video.mp4",
        "https://[::1]/video.mp4",
        "file:///tmp/video.mp4",
        "https://localhost/video.mp4",
    ] {
        assert!(media_source(&format(360, url)).is_none(), "{url}");
    }
    for (key, value) in [
        ("height", json!(481)),
        ("height", json!(0)),
        ("height", json!("360")),
        ("protocol", json!("m3u8_native")),
        ("protocol", json!("http_dash_segments")),
        ("fragments", json!([])),
        ("manifest_url", json!("https://cdn.bilivideo.com/video.mpd")),
        ("vcodec", json!("none")),
        ("has_drm", json!(true)),
        ("ext", json!("webm")),
    ] {
        let mut candidate = format(360, "https://cdn.bilivideo.com/video.m4s");
        candidate[key] = value;
        assert!(media_source(&candidate).is_none(), "{key}");
    }
}

#[test]
fn media_request_uses_fixed_headers_and_does_not_forward_extractor_credentials() {
    crate::install_crypto_provider();
    let mut candidate = format(360, "https://cdn.bilivideo.com/video.m4s");
    candidate["http_headers"] =
        json!({"Authorization":"SECRET", "Cookie":"SECRET", "Referer":"https://evil.invalid/"});
    let request = media_source(&candidate)
        .unwrap()
        .request()
        .unwrap()
        .build()
        .unwrap();
    assert!(request.headers().get("authorization").is_none());
    assert!(request.headers().get("cookie").is_none());
    // Default client headers are added at execution, not RequestBuilder::build.
    assert_ne!(
        request
            .headers()
            .get("referer")
            .and_then(|header| header.to_str().ok()),
        Some("https://evil.invalid/")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn cancelled_extractor_is_reaped_before_return_and_error_hides_stderr() {
    let mut nonce = [0; 8];
    getrandom::fill(&mut nonce).unwrap();
    let marker =
        std::env::temp_dir().join(format!("bili-video-{:x}.pid", u64::from_le_bytes(nonce)));
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--exact",
            "plugins::bilibili_video::tests::extractor_fixture",
            "--ignored",
            "--nocapture",
        ])
        .env("BILISTREAM_BILI_FIXTURE", &marker);
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let owner = tokio::spawn(extract(
        command,
        id(2),
        Instant::now() + Duration::from_secs(5),
        async {
            let _ = receiver.await;
        },
    ));
    let pid: i32 = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(pid) = std::fs::read_to_string(&marker) {
                if let Ok(pid) = pid.parse() {
                    break pid;
                }
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    sender.send(()).unwrap();
    assert_eq!(
        owner.await.unwrap().unwrap_err().kind(),
        io::ErrorKind::Interrupted
    );
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    std::fs::remove_file(marker).unwrap();

    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args([
        "--exact",
        "plugins::bilibili_video::tests::extractor_fixture",
        "--ignored",
        "--nocapture",
    ]);
    let error = extract(
        command,
        id(2),
        Instant::now() + Duration::from_secs(5),
        std::future::pending(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.to_string(), "B站匿名视频信息不可用");
    assert!(!error.to_string().contains("SIGNED_SECRET"));
}

#[test]
#[ignore = "subprocess fixture"]
fn extractor_fixture() {
    if let Ok(path) = std::env::var("BILISTREAM_BILI_FIXTURE") {
        std::fs::write(path, std::process::id().to_string()).unwrap();
        std::thread::sleep(Duration::from_secs(30));
    }
    eprintln!("failed https://cdn.bilivideo.com/video.mp4?token=SIGNED_SECRET");
    std::process::exit(1);
}
