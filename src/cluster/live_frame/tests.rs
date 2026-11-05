use super::*;
use crate::plugins::{danmaku::warning::BroadcastSource, ffmpeg::FfmpegSession};

fn cursor() -> FrameCursor {
    FrameCursor {
        boot_id: "boot".into(),
        session: FfmpegSession { run: 1, ordinal: 1 },
        room_id: 42,
        crop: None,
        sequence: 3,
        discontinuity: 0,
    }
}

fn jpeg() -> Vec<u8> {
    let mut bytes = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut bytes)
        .encode_image(&image::RgbImage::from_pixel(
            8,
            4,
            image::Rgb([220, 15, 20]),
        ))
        .unwrap();
    bytes
}

fn ready() -> Reply {
    Reply::Ready {
        cursor: cursor(),
        origin: FrameOrigin {
            node_id: "active".into(),
            source: BroadcastSource::new("YT", "source", "channel", Some("episode")),
        },
        jpeg_base64: STANDARD.encode(jpeg()),
        sampled_at_ms: 123_000,
        width: 8,
        height: 4,
    }
}

#[test]
fn actual_jpeg_and_signed_metadata_must_fit_one_validated_envelope() {
    let encoded = serde_json::to_vec(&ready()).unwrap();
    assert!(encoded.len() < RESPONSE_BYTES);
    let capture = serde_json::from_slice::<Reply>(&encoded)
        .unwrap()
        .into_capture(42, "active")
        .unwrap();
    let Capture::Ready(frame) = capture else {
        panic!("ready pixels missing");
    };
    assert_eq!(frame.jpeg, jpeg());
    assert_eq!(frame.sampled_at_ms, 123_000);
    assert!(ready().into_capture(43, "active").is_err());
    assert!(ready().into_capture(42, "previous-active").is_err());
    let mut tampered = serde_json::to_value(ready()).unwrap();
    tampered["width"] = 9.into();
    assert!(serde_json::from_value::<Reply>(tampered)
        .unwrap()
        .into_capture(42, "active")
        .is_err());
    let mut oversized = serde_json::to_value(ready()).unwrap();
    oversized["jpeg_base64"] = "a".repeat(400 * 1024).into();
    assert!(serde_json::from_value::<Reply>(oversized)
        .unwrap()
        .into_capture(42, "active")
        .is_err());
}

#[test]
fn request_is_current_room_and_watermark_only_not_a_media_locator() {
    assert!(Request {
        room_id: 42,
        known: Some(cursor())
    }
    .validate()
    .is_ok());
    assert!(Request {
        room_id: 43,
        known: Some(cursor())
    }
    .validate()
    .is_err());
    assert!(serde_json::from_value::<Request>(serde_json::json!({
        "room_id":42,"known":null,"url":"file:///tmp/anything"
    }))
    .is_err());
    assert!(matches!(
        crate::cluster::peer_call::peer_route(
            "POST",
            crate::cluster::peer_call::routes::LIVE_FRAME.path
        ),
        Some((_, crate::cluster::peer_call::RouteClass::PeerOnly))
    ));
    assert!(crate::cluster::peer_call::peer_route(
        "GET",
        crate::cluster::peer_call::routes::LIVE_FRAME.path
    )
    .is_none());
}
