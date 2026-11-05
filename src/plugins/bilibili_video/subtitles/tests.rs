use super::*;
use serde_json::json;
use std::time::Duration;

fn track(format: Format) -> SubtitleTrack {
    SubtitleTrack {
        language: "zh-Hans".to_owned(),
        automatic: false,
        format,
        source: Source::Inline(String::new()),
    }
}

#[test]
fn subtitle_preference_and_ai_provenance_match_actual_bilibili_keys() {
    let entry = json!([{"ext":"srt", "data":"1\n00:00:01,000 --> 00:00:02,000\n台词"}]);
    let mut metadata =
        json!({"subtitles":{"ai-zh": entry, "en": entry}, "automatic_captions":{"zh-Hans": entry}});
    let selected = select_track(&metadata).unwrap();
    assert_eq!(selected.language, "en");
    assert!(!selected.automatic);
    metadata["subtitles"]["zh-CN"] = entry.clone();
    let selected = select_track(&metadata).unwrap();
    assert_eq!(selected.language, "zh-CN");
    assert!(!selected.automatic);
    let selected = select_track(&json!({"subtitles":{"ai-zh":entry}})).unwrap();
    assert!(selected.automatic);
}

#[test]
fn refuses_unknown_danmaku_oversize_or_untrusted_tracks() {
    for entry in [
        json!({"ext":"xml", "url":"https://comment.bilibili.com/123.xml"}),
        json!({"ext":"json", "url":"https://hdslb.com.evil.invalid/s.json"}),
        json!({"ext":"json", "url":"https://127.0.0.1/s.json"}),
        json!({"ext":"json", "url":"http://aisubtitle.hdslb.com/s.json"}),
        json!({"ext":"srt", "data":"a".repeat(MAX_SUBTITLE_BYTES+1)}),
    ] {
        assert!(select_track(&json!({"subtitles":{"zh-Hans":[entry]}})).is_none());
    }
    let selected = select_track(&json!({"subtitles":{"zh-Hans":[{"ext":"json", "url":"//aisubtitle.hdslb.com/s.json?token=SECRET"}]}})).unwrap();
    assert!(!format!("{selected:?}").contains("SECRET"));
}

#[test]
fn reads_json_srt_vtt_timing_and_range_without_inventing_dialogue() {
    let json_body = br#"{"body":[{"from":1.25,"to":2.5,"content":"first line"},{"from":4,"to":6,"content":"last line"}]}"#;
    let srt_body = b"1\r\n00:00:01,250 --> 00:00:02,500\r\nfirst line\r\n\r\n2\r\n00:00:04,000 --> 00:00:06,000\r\nlast line\r\n";
    let vtt_body = b"WEBVTT\n\nNOTE metadata\nnot speech\n\nfirst\n00:01.250 --> 00:02.500 align:start\n<v Alice>first <b>line</b></v>\n\n00:04.000 --> 00:06.000\nlast line\n";
    for (format, body) in [
        (Format::Json, json_body.as_slice()),
        (Format::Srt, srt_body.as_slice()),
        (Format::Vtt, vtt_body.as_slice()),
    ] {
        let result = parse_body(&track(format), body, None).unwrap();
        assert_eq!(
            result.text,
            "[1.250–2.500s] first line\n[4.000–6.000s] last line\n"
        );
        assert_eq!(result.first_seconds, 1.25);
        assert_eq!(result.last_seconds, 6.0);
        assert_eq!(result.language, "zh-Hans");
        assert!(!result.automatic);
        assert!(!result.truncated);
        let result = parse_body(&track(format), body, Some((4.0, 5.0))).unwrap();
        assert!(!result.text.contains("first"));
        assert_eq!(result.first_seconds, 4.0);
        assert_eq!(result.last_seconds, 6.0);
        assert!(!result.truncated);
        assert!(parse_body(&track(format), body, Some((7.0, 8.0))).is_err());
    }
}

#[test]
fn subtitle_rendering_enforces_unicode_character_and_actual_body_caps() {
    let body = serde_json::to_vec(&json!({"body":[{"from":1,"to":2,"content":"文".repeat(7000)},{"from":3,"to":4,"content":"omitted"}]})).unwrap();
    let result = parse_body(&track(Format::Json), &body, None).unwrap();
    assert!(result.text.chars().count() <= MAX_SUBTITLE_CHARS);
    assert!(result.text.ends_with('…'));
    assert!(result.truncated);
    assert_eq!(result.last_seconds, 2.0);
    assert!(!result.text.contains("omitted"));
    assert!(parse_body(
        &track(Format::Json),
        &vec![b' '; MAX_SUBTITLE_BYTES + 1],
        None
    )
    .is_err());
}

#[test]
fn malformed_unknown_and_login_only_bodies_have_no_subtitle_evidence() {
    for (format, body) in [
        (
            Format::Json,
            "{\"code\":-101,\"message\":\"login required\"}",
        ),
        (
            Format::Json,
            "{\"body\":[{\"from\":-1,\"to\":2,\"content\":\"bad\"}]}",
        ),
        (Format::Srt, "1\n00:00:03,000 --> 00:00:02,000\nbackwards"),
        (Format::Srt, "1\n00:61:01,000 --> 00:62:02,000\ninvalid"),
        (Format::Srt, "1\nmissing timing\ntext"),
        (Format::Vtt, "no header\n00:00.000 --> 00:01.000\ntext"),
    ] {
        assert!(
            parse_body(&track(format), body.as_bytes(), None).is_err(),
            "{body}"
        );
    }
}

#[test]
fn pagelist_selects_actual_requested_part_and_rejects_malformed_or_duplicate_parts() {
    let pages = json!({"data":[{"page":1,"cid":111},{"page":2,"cid":222}]});
    assert_eq!(part_cid(&pages, 2), Some(222));
    assert_eq!(part_cid(&pages, 3), None);
    for value in [
        json!({"page":2,"cid":"222"}),
        json!({"page":"2","cid":222}),
        json!({"page":2,"cid":0}),
        json!({"page":2,"cid":-1}),
    ] {
        assert_eq!(part_cid(&json!({"data":[value]}), 2), None);
    }
    assert_eq!(
        part_cid(
            &json!({"data":[{"page":2,"cid":111},{"page":2,"cid":222}]}),
            2
        ),
        None
    );
}

#[test]
fn player_info_checks_identity_login_status_and_selects_one_manual_chinese_track() {
    let id = VideoId {
        bvid: "BV1bK411W797".to_owned(),
        part: 2,
    };
    let mut response = json!({"data":{"bvid":id.bvid(),"cid":222,"subtitle":{"subtitles":[
        {"lan":"ai-zh", "subtitle_url":"https://aisubtitle.hdslb.com/auto.json", "ai_status":1},
        {"lan":"en", "subtitle_url":"https://subtitle.bilibili.com/en.json"},
        {"lan":"zh-Hans", "subtitle_url":"//subtitle.bilibili.com/zh.json"}
    ]}}});
    let selected = api_track(&response, &id, 222).unwrap();
    assert_eq!(selected.language, "zh-Hans");
    assert!(!selected.automatic);
    response["data"]["cid"] = json!(111);
    assert!(api_track(&response, &id, 222).is_none());
    response["data"]["cid"] = json!(222);
    response["data"]["bvid"] = json!("BV1xK411W798");
    assert!(api_track(&response, &id, 222).is_none());
    response["data"]["bvid"] = json!(id.bvid());
    response["data"]["need_login_subtitle"] = json!(true);
    assert!(api_track(&response, &id, 222).is_none());
}

#[tokio::test]
async fn chunked_subtitle_response_has_actual_byte_cap_and_cancellation() {
    crate::install_crypto_provider();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new()
        .route(
            "/oversize",
            axum::routing::get(|| async {
                axum::body::Body::from_stream(futures_util::stream::iter(
                    (0..257).map(|_| Ok::<_, io::Error>(vec![b'x'; 1024])),
                ))
            }),
        )
        .route(
            "/slow",
            axum::routing::get(|| async {
                tokio::time::sleep(Duration::from_secs(10)).await;
                "{}"
            }),
        );
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let error = fetch_body(client.get(format!("http://{address}/oversize")))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    let cancelled = transport::within(
        Instant::now() + Duration::from_secs(5),
        tokio::time::sleep(Duration::from_millis(10)),
        fetch_body(client.get(format!("http://{address}/slow"))),
    )
    .await
    .unwrap_err();
    assert_eq!(cancelled.kind(), io::ErrorKind::Interrupted);
    let timed_out = transport::within(
        Instant::now() + Duration::from_millis(10),
        std::future::pending(),
        fetch_body(client.get(format!("http://{address}/slow"))),
    )
    .await
    .unwrap_err();
    assert_eq!(timed_out.kind(), io::ErrorKind::TimedOut);
    server.abort();
    let _ = server.await;
}
