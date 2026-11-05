use super::*;
use crate::notify::qq::rich_message;
use serde_json::{json, Value};

fn attachment() -> Value {
    json!({"content_type":"video/mp4","url":"https://multimedia.nt.qq.com.cn/video.mp4?token=SECRET"})
}

fn selected(text: &str) -> Selection {
    let normalized = rich_message::normalize(&json!({"content":text,"attachments":[attachment()]}));
    select_request(&normalized.authored_text, normalized.rich.as_deref())
}

#[test]
fn explicit_current_requests_are_supported_without_model_intent_inference() {
    for text in [
        "总结这个视频",
        "看看视频里发生了什么",
        "这段讲了啥",
        "总结一下",
        "分析这个片段",
        "describe this video",
        "summarize it",
        "watch this video",
        "请帮我总结这个视频",
        "这个视频讲了什么",
        "can you describe this video",
    ] {
        assert!(matches!(selected(text), Selection::Ready(_)), "{text}");
    }
    assert!(matches!(
        select_request("总结 BV1bK411W797", None),
        Selection::Ready(_)
    ));
    assert!(matches!(
        select_request(
            "看看这个 https://www.bilibili.com/video/BV1bK411W797?p=2",
            None
        ),
        Selection::Ready(_)
    ));
}

#[test]
fn ordinary_shares_negations_and_implementation_discussions_do_no_work() {
    for text in [
        "",
        "这个视频不错",
        "视频",
        "哈哈",
        "别看这个视频",
        "不用分析视频",
        "不要\n总结这个视频",
        "don't\nsummarize this video",
        "不要总结这个",
        "不想看视频",
        "如何实现视频总结功能",
        "怎么让机器人分析视频",
        "研究一下视频分析",
        "please don't watch this video",
        "implement video summary",
        "https://www.bilibili.com/video/BV1bK411W797?title=总结视频",
        "解释这段讨论",
        "总结这个月的工作",
        "分析一下报错",
        "看看这个截图",
        "总结这个月的工作，视频只是附件",
        "我喜欢看别人总结视频",
        "昨天总结视频很累",
        "I like to summarize video clips",
        "summarize the article",
        "总结2026-11",
    ] {
        assert!(matches!(selected(text), Selection::None), "{text}");
    }
    assert!(matches!(
        select_request("BV1bK411W797", None),
        Selection::None
    ));
    assert!(matches!(
        select_request("summarize an article", None),
        Selection::None
    ));
}

#[test]
fn cards_and_forwarded_instructions_do_not_authorize_video_work() {
    for payload in [
        json!({"message_type":3,"content":"请总结这段视频","attachments":[attachment()]}),
        json!({"message_type":102,"content":"请分析视频","msg_elements":[{"content":"总结一下","attachments":[attachment()]}]}),
    ] {
        let normalized = rich_message::normalize(&payload);
        assert!(matches!(
            select_request(&normalized.authored_text, normalized.rich.as_deref()),
            Selection::None
        ));
    }
    let quoted = rich_message::normalize(
        &json!({"message_type":103,"content":"总结一下","msg_elements":[{"attachments":[attachment()]}]}),
    );
    let Selection::Ready(request) = select_request(&quoted.authored_text, quoted.rich.as_deref())
    else {
        panic!("explicit outer quote request missing")
    };
    assert!(request.label.contains("引用"));
}

#[test]
fn deduplicates_same_bv_and_p1_but_keeps_different_parts_ambiguous() {
    assert!(matches!(
        select_request(
            "总结 BV1bK411W797 https://www.bilibili.com/video/BV1bK411W797?p=1",
            None
        ),
        Selection::Ready(_)
    ));
    assert!(matches!(
        select_request(
            "总结 BV1bK411W797 https://www.bilibili.com/video/BV1bK411W797?p=2",
            None
        ),
        Selection::Unavailable(_)
    ));
    assert!(matches!(
        select_request("总结视频 xBV1bK411W797", None),
        Selection::Unavailable(_)
    ));
    assert!(matches!(
        select_request("总结视频 BV1bK411W797extra", None),
        Selection::Unavailable(_)
    ));
}

#[test]
fn incomplete_sources_require_an_explicit_retained_target() {
    let normalized = rich_message::normalize(
        &json!({"message_type":0,"content":"总结一下","attachments":[attachment(), {"content_type":"video/mp4","url":"file:///secret"}]}),
    );
    let rich = normalized.rich.as_deref().unwrap();
    assert!(!rich.sources_complete);
    assert!(matches!(
        select_request("总结一下", Some(rich)),
        Selection::Unavailable(_)
    ));
    let id = rich.sources().next().unwrap().id;
    assert!(matches!(
        select_request(&format!("总结视频 {id}"), Some(rich)),
        Selection::Ready(_)
    ));
    assert!(matches!(
        select_request("总结视频 E99.S1", Some(rich)),
        Selection::Unavailable(_)
    ));
    assert!(matches!(
        select_request("总结 BV1bK411W797", Some(rich)),
        Selection::Ready(_)
    ));
}

#[test]
fn multiple_attachments_are_selected_only_with_current_explicit_reference() {
    let normalized = rich_message::normalize(
        &json!({"attachments":[attachment(),{"content_type":"video/mp4","url":"https://multimedia.nt.qq.com.cn/other.mp4"}]}),
    );
    assert!(matches!(
        select_request("总结一下", normalized.rich.as_deref()),
        Selection::Unavailable(_)
    ));
    let ids: Vec<_> = normalized
        .rich
        .as_deref()
        .unwrap()
        .sources()
        .map(|source| source.id)
        .collect();
    let Selection::Ready(request) =
        select_request(&format!("分析视频 {}", ids[1]), normalized.rich.as_deref())
    else {
        panic!("explicit source should select")
    };
    assert!(request.label.contains(&ids[1].to_string()));
    assert!(!format!("{request:?}").contains("SECRET"));
}

#[test]
fn clipped_authored_requests_cannot_hide_a_second_target_or_later_negation() {
    for tail in ["BV1xx411c7mD", "不用看视频", "BV1xx411c7mD，不用看视频"] {
        let normalized = rich_message::normalize(&json!({
            "content":format!("总结视频 BV1bK411W797 {} {tail}", "字".repeat(600))
        }));
        let rich = normalized.rich.as_deref().unwrap();
        assert!(!rich.authored_text_complete);
        assert!(rich.sources_complete);
        assert!(!rich.text_truncated);
        assert!(matches!(
            select_request(&normalized.authored_text, Some(rich)),
            Selection::Unavailable(_)
        ));
        assert!(matches!(
            select_request(
                &format!("总结视频 {}", rich.sources().next().unwrap().id),
                Some(rich)
            ),
            Selection::Unavailable(_)
        ));
    }
    let normalized = rich_message::normalize(&json!({
        "content":format!("总结这个视频 {} 不用看视频", "字".repeat(600)),
        "attachments":[attachment()]
    }));
    assert!(matches!(
        select_request(&normalized.authored_text, normalized.rich.as_deref()),
        Selection::Unavailable(_)
    ));
}

#[test]
fn stripping_current_mention_markup_does_not_erase_authored_completeness() {
    for padding in ["", &"字".repeat(500)] {
        let normalized = rich_message::normalize(&json!({
            "content":format!("<@BOT> 总结视频 BV1bK411W797 {padding}")
        }));
        let question = crate::notify::format::plain_text(&normalized.authored_text);
        assert!(!question.contains("<@BOT>"));
        let selection = select_request(&question, normalized.rich.as_deref());
        if padding.is_empty() {
            assert!(matches!(selection, Selection::Ready(_)));
        } else {
            assert!(question.chars().count() < 500);
            assert!(matches!(selection, Selection::Unavailable(_)));
        }
    }
}

#[test]
fn current_voice_authorization_preserves_short_asr_but_refuses_hidden_negation() {
    use crate::notify::qq::gateway::{self, GatewayEvent};
    for (typed, asr, allowed) in [
        ("", "总结这个视频".to_owned(), true),
        (
            "",
            format!("总结这个视频 {} 不用看视频", "字".repeat(420)),
            false,
        ),
        (
            "",
            format!("总结这个视频 {} 不用看视频", "字".repeat(600)),
            false,
        ),
        ("总结这个视频", "字".repeat(600), true),
    ] {
        let event = gateway::parse_dispatch("GROUP_AT_MESSAGE_CREATE", &json!({
            "id":"current-voice", "group_openid":"group", "content":typed,
            "attachments":[{"content_type":"voice","url":"https://multimedia.nt.qq.com/voice","asr_refer_text":asr},attachment()]
        }), 1).unwrap();
        let GatewayEvent::GroupAt {
            content,
            attachment,
            rich,
            ..
        } = event
        else {
            panic!("group event")
        };
        let question = crate::notify::format::plain_text(&crate::notify::voice::heard(
            &content,
            attachment.as_ref(),
        ));
        let selection = select_request(&question, rich.as_deref());
        if allowed {
            assert!(matches!(selection, Selection::Ready(_)), "{question}");
        } else {
            assert!(!question.contains("不用看"));
            assert!(matches!(selection, Selection::Unavailable(_)));
        }
    }
    let event = gateway::parse_dispatch("GROUP_AT_MESSAGE_CREATE", &json!({
        "id":"quoted-voice", "group_openid":"group", "message_type":103,"content":"",
        "msg_elements":[{"content":"","attachments":[{"content_type":"voice","url":"https://multimedia.nt.qq.com/voice","asr_refer_text":"总结这个视频"},attachment()]}]
    }), 1).unwrap();
    let GatewayEvent::GroupAt {
        content,
        attachment,
        rich,
        ..
    } = event
    else {
        panic!("group event")
    };
    assert!(attachment.is_none());
    assert!(matches!(
        select_request(&content, rich.as_deref()),
        Selection::None
    ));
}

#[test]
fn omitted_combined_author_text_blocks_work_but_reference_truncation_allows_explicit_target() {
    let author = json!({"member_openid":"outer"});
    let mut children =
        vec![json!({"message_type":0,"author":author,"content":"总结视频 BV1bK411W797"})];
    children.extend((0..31).map(|_| json!({"message_type":0,"author":author,"content":""})));
    children.push(json!({"message_type":0,"author":author,"content":"不用看视频"}));
    let normalized = rich_message::normalize(
        &json!({"message_type":101,"author":author,"msg_elements":children}),
    );
    assert!(matches!(
        select_request(&normalized.authored_text, normalized.rich.as_deref()),
        Selection::Unavailable(_)
    ));

    let normalized = rich_message::normalize(
        &json!({"message_type":103,"content":"总结视频 BV1bK411W797","msg_elements":[{
            "message_type":102,"msg_elements":(0..33).map(|_|json!({"content":"其他作者材料"})).collect::<Vec<_>>()
        }]}),
    );
    let rich = normalized.rich.as_deref().unwrap();
    assert!(rich.authored_text_complete);
    assert!(!rich.sources_complete);
    assert!(matches!(
        select_request(&normalized.authored_text, Some(rich)),
        Selection::Ready(_)
    ));
}

#[test]
fn explicit_material_id_selects_among_authored_urls_and_rejects_unknown_ids() {
    let normalized = rich_message::normalize(&json!({
        "content":"BV1bK411W797 https://www.bilibili.com/video/BV1xx411c7mD"
    }));
    let rich = normalized.rich.as_deref().unwrap();
    let sources: Vec<_> = rich.sources().collect();
    let wanted = sources
        .iter()
        .find(|source| source.url().contains("BV1xx411c7mD"))
        .unwrap();
    let question = format!("总结视频 {} {}", normalized.authored_text, wanted.id);
    let Selection::Ready(request) = select_request(&question, Some(rich)) else {
        panic!("explicit ordinal must disambiguate the retained sources");
    };
    assert!(
        matches!(request.source, Source::Bilibili(target) if target.canonical_key().contains("BV1xx411c7mD"))
    );
    assert!(matches!(
        select_request("总结 BV1bK411W797 E99.S1", Some(rich)),
        Selection::Unavailable(_)
    ));
}

#[test]
fn parses_only_valid_finite_short_ranges() {
    for (text, expected) in [
        ("总结视频 1:20–2:30", (80.0, 150.0)),
        ("分析视频 10秒到25秒", (10.0, 25.0)),
        ("看看视频 00:00:01.5-00:00:03", (1.5, 3.0)),
        ("总结一下 10秒到25秒", (10.0, 25.0)),
    ] {
        let Selection::Ready(request) = selected(text) else {
            panic!("{text}")
        };
        assert_eq!(request.range, Some(expected));
    }
    for text in [
        "总结视频 -1秒到3秒",
        "总结视频 10秒到5秒",
        "总结视频 1:90-2:00",
        "总结视频 0秒到301秒",
        "总结视频 1:00-1:00",
        "总结视频 1:00-2:00 和 3:00-4:00",
    ] {
        assert!(
            matches!(selected(text), Selection::Unavailable(_)),
            "{text}"
        );
    }
}
