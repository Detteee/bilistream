use super::*;
use crate::notify::llm::{AnimationEnd, AnimationInfo, AnimationSample, Picture};
use base64::Engine;
use std::io::Cursor;

const MISSING_PIXELS: &str = "【本次视觉输入】本次请求未提供图片像素，只能使用实际列出的文字证据或Image View描述；角色候选和布局说明不能证明当前画面。";
const CURRENT: &str = "现在这张图里的角色在做什么？";
const CANDIDATES: &str =
    "【角色候选】示例角色甲；示例角色乙。布局说明：左侧为本次输入，右侧为角色参考。";
const IMAGE_VIEW: &str = "【Image View描述】仅确认一块蓝色方形，不能确定角色或动作。";

fn attachment(animated: bool) -> Image {
    let pixels = image::RgbaImage::from_pixel(2, 2, image::Rgba([24, 86, 190, 255]));
    let mut encoded = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(pixels)
        .write_to(&mut encoded, image::ImageFormat::Png)
        .unwrap();
    let picture = if animated {
        Picture::Animation(AnimationInfo {
            samples: [
                AnimationSample {
                    index: 0,
                    start_ns: 0,
                    end_ns: 100_000_000,
                },
                AnimationSample {
                    index: 3,
                    start_ns: 300_000_000,
                    end_ns: 400_000_000,
                },
                AnimationSample::default(),
                AnimationSample::default(),
            ],
            sample_count: 2,
            scanned_frames: 4,
            observed_ns: 400_000_000,
            end: AnimationEnd::Complete,
            zero_delay_normalized: false,
        })
    } else {
        Picture::Still
    };
    Image {
        media_type: "image/png",
        base64: base64::engine::general_purpose::STANDARD.encode(encoded.into_inner()),
        picture,
    }
}

fn answer(protocol: Protocol) -> Reply {
    Reply::ok(match protocol {
        Protocol::ChatCompletions => json!({
            "model":"m-1","usage":{"prompt_tokens":20,"completion_tokens":5,"total_tokens":25},
            "choices":[{"message":{"content":"只能依据已有文字，无法确认角色动作。"}}],
        }),
        Protocol::Responses => json!({
            "model":"m-1","usage":{"input_tokens":20,"output_tokens":5,"total_tokens":25},
            "output":[{"type":"message","content":[{"type":"output_text","text":"只能依据已有文字，无法确认角色动作。"}]}],
        }),
        Protocol::AnthropicMessages => json!({
            "model":"m-1","usage":{"input_tokens":20,"output_tokens":5,
                "cache_read_input_tokens":0,"cache_creation_input_tokens":0},
            "content":[{"type":"text","text":"只能依据已有文字，无法确认角色动作。"}],
        }),
    })
}

fn wire_text(body: &Value, protocol: Protocol) -> Vec<String> {
    let mut texts = Vec::new();
    if let Some(system) = body["system"].as_str() {
        texts.push(system.to_owned());
    }
    let field = if protocol == Protocol::Responses {
        "input"
    } else {
        "messages"
    };
    for message in body[field].as_array().unwrap() {
        if let Some(text) = message["content"].as_str() {
            texts.push(text.to_owned());
        } else {
            for part in message["content"].as_array().unwrap() {
                if let Some(text) = part["text"].as_str() {
                    texts.push(text.to_owned());
                }
            }
        }
    }
    texts
}

fn wire_images(body: &Value, protocol: Protocol) -> Vec<String> {
    let field = if protocol == Protocol::Responses {
        "input"
    } else {
        "messages"
    };
    body[field]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message["content"].as_array())
        .flatten()
        .filter_map(|part| match part["type"].as_str() {
            Some("image_url") => part["image_url"]["url"]
                .as_str()?
                .split_once(',')
                .map(|(_, data)| data.to_owned()),
            Some("input_image") => part["image_url"]
                .as_str()?
                .split_once(',')
                .map(|(_, data)| data.to_owned()),
            Some("image") => part["source"]["data"].as_str().map(str::to_owned),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn stripped_still_and_animation_mark_missing_pixels_on_each_protocol_and_meter_final_text() {
    for protocol in [
        Protocol::ChatCompletions,
        Protocol::Responses,
        Protocol::AnthropicMessages,
    ] {
        for animated in [false, true] {
            let relay = Relay::start([Reply::status(400), answer(protocol)]).await;
            let http = bounded_client();
            let routes = [relay.route(protocol)];
            let image = attachment(animated);
            let note = image.picture.note();
            let messages = [
                Message::system(CANDIDATES),
                Message::system(IMAGE_VIEW),
                Message::user(CURRENT).with_image(image.clone()),
            ];
            let context = UsageContext::new(
                Purpose::Reply,
                Scene::QqGroup,
                Some("synthetic-image-fallback"),
            );
            let operation = context.operation_id.clone();
            let probe = Batch::new(2).case("image_fallback", 2).unwrap();
            let (bus, mut usage) = usage_bus();
            let result = crate::events::with_test_bus(
                bus,
                probe.scope(crate::notify::llm::usage::scope(
                    context,
                    Vec::new(),
                    Vec::new(),
                    Box::pin(chat(&http, &routes, &messages, None)),
                )),
            )
            .await
            .unwrap();
            assert_eq!(result, "只能依据已有文字，无法确认角色动作。");
            let seen = relay.seen();
            assert_eq!(seen.len(), 2, "{protocol:?}, animated={animated}");
            let first_images = wire_images(&seen[0].body, protocol);
            assert_eq!(first_images, vec![image.base64.clone()]);
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&first_images[0])
                .unwrap();
            let decoded = image::load_from_memory(&bytes).unwrap().to_rgba8();
            assert_eq!(decoded.dimensions(), (2, 2));
            assert_eq!(decoded.get_pixel(0, 0).0, [24, 86, 190, 255]);
            assert!(wire_images(&seen[1].body, protocol).is_empty());
            assert!(!seen[1].body.to_string().contains(&image.base64));
            let first_text = wire_text(&seen[0].body, protocol).join("\n");
            let fallback_text = wire_text(&seen[1].body, protocol).join("\n");
            assert!(!first_text.contains("【本次视觉输入】"));
            assert_eq!(fallback_text.matches("【本次视觉输入】").count(), 1);
            assert_eq!(fallback_text.matches(MISSING_PIXELS).count(), 1);
            for text in [CURRENT, CANDIDATES, IMAGE_VIEW] {
                assert!(first_text.contains(text));
                assert!(fallback_text.contains(text));
            }
            if let Some(note) = note {
                assert!(first_text.contains(&note));
                assert!(first_text.contains("完整扫描，包含首尾帧"));
                assert!(!fallback_text.contains(&note));
            }
            assert!(!fallback_text.contains("【动画采样】"));
            let report = usage_report(&mut usage, 2);
            assert_eq!(report["state"], "complete");
            let attempts = report["attempts"].as_array().unwrap();
            assert_eq!(attempts.len(), 2);
            assert_ne!(
                attempts[0]["started"]["sequence"],
                attempts[1]["started"]["sequence"]
            );
            for (index, attempt) in attempts.iter().enumerate() {
                assert_eq!(attempt["started"]["attribution"]["operation_id"], operation);
                let chars = wire_text(&seen[index].body, protocol)
                    .iter()
                    .map(|text| text.chars().count() as u64)
                    .sum::<u64>();
                assert_eq!(
                    attempt["started"]["context"]["request"]["text_chars"],
                    chars
                );
                assert_eq!(
                    attempt["started"]["context"]["request"]["images"],
                    usize::from(index == 0)
                );
                let removed = attempt["started"]["context"]["omissions"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|item| item["kind"] == "images_removed")
                    .collect::<Vec<_>>();
                assert_eq!(removed.len(), usize::from(index == 1));
                if index == 1 {
                    assert_eq!(removed[0]["items"], 1);
                    assert_eq!(attempt["usage"]["state"], "complete");
                    assert_eq!(attempt["started"]["attribution"]["stage"], "fallback");
                }
            }
            assert_eq!(attempts[0]["http_status"], 400);
            assert_eq!(attempts[1]["http_status"], 200);
            let original_chars = messages
                .iter()
                .map(|message| message.content.chars().count() as u64)
                .sum::<u64>()
                + u64::from(protocol == Protocol::AnthropicMessages) * 2;
            assert_eq!(
                attempts[1]["started"]["context"]["request"]["text_chars"],
                original_chars + 2 + MISSING_PIXELS.chars().count() as u64
            );
            assert_eq!(probe.snapshot().requests.len(), 2);
        }
    }
}

#[tokio::test]
async fn ordinary_text_never_gets_missing_pixel_marker_or_image_omission() {
    for protocol in [
        Protocol::ChatCompletions,
        Protocol::Responses,
        Protocol::AnthropicMessages,
    ] {
        let relay = Relay::start([answer(protocol)]).await;
        let http = bounded_client();
        let routes = [relay.route(protocol)];
        let messages = [
            Message::system(CANDIDATES),
            Message::user("讨论角色资料的文字，不附图片。"),
        ];
        let probe = Batch::new(1).case("plain_text", 1).unwrap();
        let (bus, mut usage) = usage_bus();
        crate::events::with_test_bus(
            bus,
            probe.scope(Box::pin(chat(&http, &routes, &messages, None))),
        )
        .await
        .unwrap();
        let seen = relay.seen();
        assert_eq!(seen.len(), 1);
        assert!(!wire_text(&seen[0].body, protocol)
            .join("\n")
            .contains("【本次视觉输入】"));
        let report = usage_report(&mut usage, 1);
        assert_eq!(report["state"], "complete");
        assert_eq!(
            report["attempts"][0]["started"]["context"]["request"]["images"],
            0
        );
        assert!(!report["attempts"][0]["started"]["context"]["omissions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "images_removed"));
    }
}
