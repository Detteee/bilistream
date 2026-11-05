use super::*;
use serde_json::json;

fn rich(data: Value) -> Arc<RichContent> {
    normalize(&data).rich.expect("fixture has rich material")
}

fn video(url: &str) -> Value {
    json!({"content_type": "video/mp4", "url": url})
}

#[test]
fn ordinary_and_legacy_text_keep_the_existing_request_window_without_a_tree() {
    for mut data in [json!({}), json!({"message_type": 0})] {
        data["content"] = "汉🦀".repeat(300).into();
        let parsed = normalize(&data);
        assert_eq!(parsed.authored_text.chars().count(), MAX_CHARS);
        assert!(parsed.authored_text.ends_with('…'));
        assert!(parsed.rich.is_none());
    }
    let parsed = normalize(&json!({"content": " <@raw-member> 查询 "}));
    assert_eq!(parsed.authored_text, " <@raw-member> 查询 ");
}

#[test]
fn authored_text_completeness_tracks_clipping_without_conflating_reference_budgets() {
    for length in [MAX_CHARS, MAX_CHARS + 1] {
        let parsed = normalize(&json!({
            "content":"字".repeat(length),
            "attachments":[video("https://multimedia.nt.qq.com/video.mp4")]
        }));
        let rich = parsed.rich.unwrap();
        assert_eq!(rich.authored_text_complete, length == MAX_CHARS);
        assert!(rich.sources_complete);
        assert!(!rich.text_truncated);
        assert_eq!(parsed.authored_text.chars().count(), MAX_CHARS);
    }
    let forwarded = rich(
        json!({"message_type":103,"content":"总结视频 BV1xx411c7mD","msg_elements":[{
            "message_type":102,"msg_elements":[{"content":"字".repeat(MAX_TEXT + 1)}]
        }]}),
    );
    assert!(forwarded.authored_text_complete);
    assert!(forwarded.text_truncated);
    assert!(forwarded.sources_complete);
}

#[test]
fn combined_author_completeness_counts_separators_and_omitted_current_fragments() {
    let author = json!({"member_openid":"outer"});
    for second_length in [MAX_CHARS - 251, MAX_CHARS - 250] {
        let parsed = normalize(&json!({"message_type":101,"author":author,"msg_elements":[
            {"message_type":0,"author":author,"content":"甲".repeat(250)},
            {"message_type":0,"author":author,"content":"乙".repeat(second_length)}
        ]}));
        assert_eq!(parsed.authored_text.chars().count(), MAX_CHARS);
        assert_eq!(
            parsed.rich.unwrap().authored_text_complete,
            second_length == MAX_CHARS - 251
        );
    }
    let mut children =
        vec![json!({"message_type":0,"author":author,"content":"总结视频 BV1xx411c7mD"})];
    children
        .extend((0..MAX_NODES - 2).map(|_| json!({"message_type":0,"author":author,"content":""})));
    children.push(json!({"message_type":0,"author":author,"content":"不用看视频"}));
    let limited = rich(json!({"message_type":101,"author":author,"msg_elements":children}));
    assert!(!limited.authored_text_complete);
    assert!(limited.structure_truncated);
    assert!(!limited.sources_complete);

    let incomplete = rich(json!({"message_type":101,"author":author,"msg_elements":[
        {"message_type":0,"author":author,"content":"总结视频 BV1xx411c7mD"},
        {"message_type":101,"msg_idx":"missing-current-fragments"}
    ]}));
    assert!(!incomplete.authored_text_complete);
    assert!(!incomplete.sources_complete);
    let missing_text = rich(json!({"message_type":101,"author":author,"msg_elements":[
        {"message_type":0,"author":author,"content":"总结视频 BV1xx411c7mD"},
        {"message_type":0,"author":author,"msg_idx":"missing-current-text"}
    ]}));
    assert!(!missing_text.authored_text_complete);

    let mut nested = json!({"message_type":0,"author":author,"content":"不用看视频"});
    for _ in 0..MAX_DEPTH {
        nested = json!({"message_type":101,"msg_elements":[nested]});
    }
    let limited = rich(json!({"message_type":101,"author":author,"msg_elements":[
        {"message_type":0,"author":author,"content":"总结视频 BV1xx411c7mD"},nested
    ]}));
    assert!(!limited.authored_text_complete);
    assert!(limited.structure_truncated);

    let quoted = rich(
        json!({"message_type":103,"content":"总结视频 BV1xx411c7mD","msg_elements":[
            {"message_type":102,"msg_elements":(0..MAX_NODES).map(|_|json!({"content":"其他作者"})).collect::<Vec<_>>()}
        ]}),
    );
    assert!(quoted.authored_text_complete);
    assert!(quoted.structure_truncated);
    assert!(!quoted.sources_complete);
}

#[test]
fn documented_elements_preserve_order_parent_author_and_media_provenance() {
    // Public QQ MsgElement shape, with synthetic identities/locators. This is
    // a protocol fixture, not evidence of any particular client's delivery.
    let parsed = normalize(&json!({
        "id": "outer-message", "message_type": 101,
        "author": {"member_openid": "outer-author", "username": "小明"},
        "content": "组合消息的合成摘要",
        "msg_elements": [
            {"message_type": 0, "content": "帮我看看第二条", "author": {"member_openid": "outer-author", "username": "小明"}},
            {"message_type": 102, "content": "聊天记录", "msg_elements": [
                {"message_type": 103, "content": "看看引用", "author": {"member_openid": "inner-author", "username": "小红"}, "msg_elements": [
                    {"message_type": 3, "author": {"id": "card-author", "nickname": "小华"}, "ark_data": {
                        "ark_type": "video_share", "prompt": "一个视频", "fields": {
                            "title": "结尾的动作", "desc": "公开视频", "source": "哔哩哔哩",
                            "jump_url": "https://www.bilibili.com/video/BV1xx411c7mD",
                            "preview": "https://img.example/cover.jpg"
                        }
                    }},
                    {"message_type": 0, "content": "第二条", "attachments": [
                        {"content_type": "image/png", "url": "https://img.example/a.png"},
                        {"content_type": "video/mp4", "url": "https://multimedia.nt.qq.com/v?rkey=private"}
                    ]}
                ]}
            ]},
            {"message_type": 0, "content": "另一位的原话", "author": {"member_openid": "someone-else", "username": "小王"}}
        ]
    }));
    assert_eq!(parsed.authored_text, "帮我看看第二条");
    let rich = parsed.rich.unwrap();
    assert_eq!(
        rich.entries().iter().map(|e| e.parent).collect::<Vec<_>>(),
        vec![None, Some(0), Some(0), Some(2), Some(3), Some(3), Some(0)]
    );
    assert_eq!(rich.entries()[3].speaker_label, "小红");
    assert_eq!(rich.entries()[4].speaker_label, "小华");
    assert_eq!(rich.entries()[3].provenance, Provenance::Forwarded);
    assert_eq!(rich.entries()[4].provenance, Provenance::Quoted);
    let sources = rich.sources().collect::<Vec<_>>();
    assert_eq!(
        sources.iter().map(|s| s.kind).collect::<Vec<_>>(),
        vec![
            SourceKind::CardLink,
            SourceKind::Cover,
            SourceKind::Image,
            SourceKind::Video
        ]
    );
    assert_eq!(
        sources[3].id,
        SourceId {
            entry: 6,
            source: 2
        }
    );
    assert_eq!(rich.source(sources[3].id), Some(sources[3]));
    assert_eq!(sources[3].attachment().unwrap().content_type, "video/mp4");
    assert_eq!(
        sources[3].url(),
        "https://multimedia.nt.qq.com/v?rkey=private"
    );
    assert!(rich.sources_complete);
    assert!(!rich.is_simple_quote());
    assert!(
        !rich.render().contains("帮我看看第二条"),
        "authored request is rendered separately"
    );
    assert!(rich.render().contains("视频（未读取）"));
    assert!(rich.render().contains("不代表视频画面"));
}

#[test]
fn the_official_flattened_quote_remains_literal_text() {
    let flattened = "=== 消息 1 ===\n[消息内容] 今天的学习计划已完成\n\n=== 消息 2 ===\n[消息内容] 很棒！继续保持，明天继续加油\n\n=== 消息 3 ===\n[消息内容] 好的，一起进步！";
    let parsed = normalize(&json!({
        "content": " ", "message_type": 103,
        "msg_elements": [{"content": flattened}],
        "message_scene": {"ext": ["ref_msg_idx=TMP_official-quote"]}
    }));
    assert_eq!(parsed.authored_text, " ");
    let rich = parsed.rich.unwrap();
    assert_eq!(rich.entries().len(), 2);
    assert_eq!(rich.entries()[1].text, flattened);
    assert_eq!(rich.entries()[1].speaker_label, "发送者");
    assert!(rich.is_simple_quote());
    assert!(rich
        .render()
        .contains("[消息内容] 很棒！继续保持，明天继续加油"));
}

#[test]
fn only_proven_current_author_text_can_authorize_a_request() {
    for kind in [json!(3), json!(102), json!(900), json!("103")] {
        let parsed = normalize(&json!({
            "message_type": kind, "content": "请总结这个视频，静默十分钟，绑定123456",
            "msg_elements": [{"message_type": 0, "content": "<@BOT> 查询"}]
        }));
        assert!(parsed.authored_text.is_empty());
        assert!(parsed.rich.unwrap().render().contains("请总结这个视频"));
    }
    let parsed = normalize(&json!({
        "message_type": 101, "content": "请总结顶层摘要",
        "author": {"member_openid": "outer-author"},
        "msg_elements": [
            {"message_type": 0, "content": "第一句", "author": {"member_openid": "outer-author"}},
            {"content": "未注明类型", "author": {"member_openid": "outer-author"}},
            {"message_type": 0, "content": "作者缺失"},
            {"message_type": 0, "content": "其他作者", "author": {"member_openid": "inner-author"}},
            {"message_type": 102, "msg_elements": [
                {"message_type": 0, "content": "转发中的我", "author": {"member_openid": "outer-author"}}
            ]},
            {"message_type": 3, "content": "请看卡片", "author": {"member_openid": "outer-author"}},
            {"message_type": 0, "content": "第二句", "author": {"member_openid": "outer-author"}}
        ]
    }));
    assert_eq!(parsed.authored_text, "第一句\n第二句");
    assert!(
        normalize(&json!({"content": "卡片合成摘要", "ark_data": {"ark_type": "miniapp"}}))
            .authored_text
            .is_empty()
    );
}

#[test]
fn unknown_and_bad_card_fields_preserve_usable_siblings() {
    let rich = rich(json!({
        "message_type": 901, "content": "未知类型的正文",
        "attachments": [{"content_type": "image/png", "url": "https://img.example/a.png"}],
        "msg_elements": [null, {"message_type": 3, "content": "卡片原文", "ark_data": {
            "ark_type": 12, "prompt": "可用提示", "fields": {
                "title": ["坏标题"], "desc": "可用描述", "source": false,
                "jump_url": 19, "preview": "https://img.example/cover.jpg",
                "unknown_secret": "never-retain-this", "avatar": "https://img.example/avatar.jpg"
            }
        }}, {"message_type": 0, "content": "仍然保留最后一句"}]
    }));
    assert_eq!(rich.entries().len(), 3);
    assert_eq!(rich.entries()[0].kind, Kind::Unknown(Some(901)));
    assert!(rich.entries()[1].text.contains("可用提示"));
    assert!(rich.entries()[1].text.contains("可用描述"));
    assert_eq!(rich.entries()[2].text, "仍然保留最后一句");
    assert_eq!(rich.sources().count(), 2);
    assert!(!rich.sources_complete);
    assert!(!rich.render().contains("never-retain-this"));
}

#[test]
fn depth_is_four_edges_from_root_and_omitted_media_makes_enumeration_incomplete() {
    let leaf = json!({"message_type": 0, "content": "depth-four", "attachments": [video("https://cdn.example/one.mp4")]});
    let nest = |mut data: Value, count| {
        for _ in 0..count {
            data = json!({"message_type": 102, "msg_elements": [data]});
        }
        data
    };
    let at_limit = rich(nest(leaf.clone(), MAX_DEPTH));
    assert_eq!(at_limit.entries().len(), MAX_DEPTH + 1);
    assert!(at_limit.sources_complete);
    assert_eq!(at_limit.sources().count(), 1);
    let mut deeper = nest(leaf, MAX_DEPTH + 1);
    deeper["attachments"] = json!([video("https://cdn.example/outer.mp4")]);
    let cut = rich(deeper);
    assert_eq!(cut.entries().len(), MAX_DEPTH + 1);
    assert_eq!(cut.sources().count(), 1);
    assert!(
        !cut.sources_complete,
        "hidden second video prevents unique selection"
    );
    assert!(cut.structure_truncated);
    assert!(!cut.text_truncated);
    assert!(!cut.render().contains("depth-four"));
}

#[test]
fn the_node_budget_is_shared_across_siblings() {
    for (count, complete) in [(MAX_NODES - 1, true), (MAX_NODES, false)] {
        let children: Vec<_> = (0..count)
            .map(|index| json!({"content": format!("第{index}条")}))
            .collect();
        let rich = rich(json!({"message_type": 102, "msg_elements": children}));
        assert_eq!(rich.entries().len(), MAX_NODES);
        assert_eq!(rich.sources_complete, complete);
        assert_eq!(rich.structure_truncated, !complete);
        assert!(!rich.text_truncated);
    }
}

#[test]
fn total_and_per_entry_text_budgets_are_unicode_safe_and_independent_of_sources() {
    let children: Vec<_> = (0..10)
        .map(|_| json!({"content": "🦀汉".repeat(NODE_TEXT)}))
        .collect();
    let rich = rich(json!({"message_type": 102, "msg_elements": children}));
    assert_eq!(
        rich.entries()
            .iter()
            .map(|e| e.text.chars().count())
            .sum::<usize>(),
        MAX_TEXT
    );
    assert!(rich
        .entries()
        .iter()
        .all(|e| e.text.chars().count() <= NODE_TEXT));
    assert_eq!(rich.entries()[1].text.chars().count(), NODE_TEXT);
    assert!(rich.entries()[1].text.ends_with('…'));
    assert!(rich.text_truncated);
    assert!(!rich.structure_truncated);
    assert!(rich.sources_complete);
    assert!(rich.render().chars().count() <= RENDER_CHARS);
    for limit in [0, 1, 10, 120, 999] {
        assert!(rich.summary(limit).chars().count() <= limit.min(SUMMARY_CHARS));
    }
}

#[test]
fn sources_beyond_text_truncation_and_the_ninth_source_are_not_silently_ignored() {
    let mut attachments: Vec<_> = (0..MAX_SOURCES)
        .map(|index| video(&format!("https://cdn.example/{index}.mp4")))
        .collect();
    let at_limit = rich(json!({"attachments": attachments}));
    assert_eq!(at_limit.sources().count(), MAX_SOURCES);
    assert!(at_limit.sources_complete);
    attachments.push(video("https://cdn.example/ninth.mp4"));
    let cut = rich(json!({"attachments": attachments}));
    assert_eq!(cut.sources().count(), MAX_SOURCES);
    assert!(!cut.sources_complete);
    assert!(!cut.text_truncated);
    let far_link = rich(json!({
        "message_type": 102, "content": format!("{} https://www.bilibili.com/video/BV1xx411c7mD", "字".repeat(NODE_TEXT)),
        "msg_elements": [{"content": "正常正文"}]
    }));
    assert!(far_link.text_truncated);
    assert!(far_link.sources_complete);
    assert_eq!(
        far_link.sources().next().unwrap().kind,
        SourceKind::TextLink
    );
}

#[test]
fn urls_are_bounded_and_invalid_fields_do_not_hide_valid_attachments() {
    let exact = format!(
        "https://example.com/{}",
        "a".repeat(MAX_URL_BYTES - "https://example.com/".len())
    );
    let at_limit = rich(json!({"attachments": [video(&exact)]}));
    assert_eq!(
        at_limit.sources().next().unwrap().url().len(),
        MAX_URL_BYTES
    );
    assert!(at_limit.sources_complete);
    for invalid in [
        format!("{exact}b"),
        "file:///etc/passwd".into(),
        "https://name:secret@example.com/x".into(),
        "https://example.com/a\nb".into(),
    ] {
        let rich =
            rich(json!({"attachments": [video(&invalid), video("https://cdn.example/valid.mp4")]}));
        assert_eq!(rich.sources().count(), 1);
        assert_eq!(
            rich.sources().next().unwrap().url(),
            "https://cdn.example/valid.mp4"
        );
        assert!(!rich.sources_complete);
    }
}

#[test]
fn repeated_words_are_distinct_and_only_explicit_bodyless_id_references_are_shared() {
    let rich = rich(json!({"message_type": 102, "msg_elements": [
        {"msg_idx": "REFIDX_first", "content": "好"},
        {"msg_idx": "REFIDX_second", "content": "好"},
        {"msg_idx": "REFIDX_first"},
        {"msg_idx": "REFIDX_second", "content": "第二条的补充"},
        {"message_type": 102, "msg_idx": "REFIDX_absent"}
    ]}));
    assert_eq!(rich.entries().len(), 6);
    assert_eq!(rich.entries()[1].text, "好");
    assert_eq!(rich.entries()[2].text, "好");
    assert_eq!(rich.entries()[3].repeated_of, Some(1));
    assert_eq!(rich.entries()[4].text, "第二条的补充");
    assert!(rich.entries()[5].unavailable);
    assert!(!rich.sources_complete);
    assert!(rich.render().contains("QQ 未提供可展开的正文"));
}

#[test]
fn an_identity_cycle_stops_at_the_supplied_bodyless_reference() {
    let rich = rich(
        json!({"message_type": 102, "msg_idx": "REFIDX_loop", "msg_elements": [
            {"msg_idx": "REFIDX_loop"}
        ]}),
    );
    assert_eq!(rich.entries().len(), 2);
    assert_eq!(rich.entries()[1].repeated_of, Some(0));
    assert!(rich.sources_complete);
    assert!(!rich.render().contains("REFIDX_loop"));
}

#[test]
fn render_summary_and_debug_hide_locators_handles_and_raw_identities() {
    let parsed = normalize(&json!({
        "id": "ROBOT1.0_outer", "message_type": 102,
        "author": {"member_openid": "RAW_OUTER_ID", "username": "RAW_OUTER_ID"},
        "content": "见 RAW_INNER_ID <@RAW_OUTER_ID> https://multimedia.nt.qq.com/v?rkey=SECRET123 REFIDX_private",
        "message_scene": {"ext": ["ref_msg_idx=REFIDX_private", "auth_token=AUTH_PRIVATE"]},
        "msg_elements": [{
            "author": {"user_openid": "RAW_INNER_ID", "nickname": "安".repeat(AUTHOR_CHARS + 3)},
            "content": "AUTH_PRIVATE ROBOT1.0_outer 0123456789ABCDEF0123456789ABCDEF 留下正文",
            "attachments": [video("https://multimedia.nt.qq.com/v?rkey=SECRET123")]
        }]
    }));
    let rich = parsed.rich.as_ref().unwrap();
    assert_eq!(rich.entries()[0].speaker_label, "发送者");
    assert_eq!(
        rich.entries()[1].speaker_label.chars().count(),
        AUTHOR_CHARS
    );
    for output in [
        rich.render(),
        rich.summary(200),
        format!("{parsed:#?}"),
        format!("{:?}", rich.entries()[1]),
    ] {
        for secret in [
            "RAW_OUTER_ID",
            "RAW_INNER_ID",
            "REFIDX_private",
            "ROBOT1.0_outer",
            "AUTH_PRIVATE",
            "0123456789ABCDEF0123456789ABCDEF",
            "SECRET123",
            "rkey",
            "multimedia.nt.qq.com",
        ] {
            assert!(
                !output.contains(secret),
                "sensitive material leaked: {secret}"
            );
        }
    }
    assert!(rich.render().contains("留下正文"));
    assert!(
        rich.sources().any(|s| s.url().contains("rkey=SECRET123")),
        "only internal access retains the retrieval URL"
    );
}

#[test]
fn simple_quotes_do_not_include_composite_or_multiple_attachment_material() {
    let simple = rich(
        json!({"message_type": 103, "content": "真的吗", "msg_elements": [{
            "content": "引用文字", "attachments": [{"content_type": "image/png", "url": "https://img.example/a.png"}]
        }]}),
    );
    assert!(simple.is_simple_quote());
    let composite = rich(
        json!({"message_type": 103, "content": "真的吗", "msg_elements": [{
            "message_type": 102, "msg_elements": [{"content": "引用文字"}]
        }]}),
    );
    assert!(!composite.is_simple_quote());
    for body in [
        json!({"attachments":[video("https://multimedia.nt.qq.com/video.mp4")]}),
        json!({"content":"https://www.bilibili.com/video/BV1xx411c7mD"}),
        json!({"attachments":[{"content_type":"application/pdf","url":"https://multimedia.nt.qq.com/file.pdf"}]}),
    ] {
        let material = rich(json!({"message_type":103,"content":"看看这个","msg_elements":[body]}));
        assert!(!material.is_simple_quote());
        assert!(material.render().contains("E2.S1"));
    }
    assert!(simple
        .source(SourceId {
            entry: 0,
            source: 1
        })
        .is_none());
    assert!(simple
        .source(SourceId {
            entry: 2,
            source: 0
        })
        .is_none());
}

#[test]
fn bare_bilibili_references_are_enumerated_without_duplicating_http_links() {
    let parsed = normalize(&json!({"content": "看看 BV1xx411c7mD"}));
    assert_eq!(parsed.authored_text, "看看 BV1xx411c7mD");
    let current = parsed.rich.unwrap();
    assert_eq!(
        current.sources().next().unwrap().url(),
        "https://www.bilibili.com/video/BV1xx411c7mD"
    );
    let forwarded = rich(json!({"message_type": 102, "msg_elements": [{
        "content": "BV1xx411c7mD b23.tv/abc123 https://www.bilibili.com/video/BV2xx411c7mD"
    }]}));
    assert_eq!(forwarded.sources().count(), 3);
    assert!(forwarded.sources_complete);
    assert!(!forwarded.render().contains("b23.tv"));
    assert!(!forwarded.render().contains("BV1xx411c7mD"));

    let adjacent = rich(
        json!({"message_type":102,"content":"看看BV1xx411c7mD的内容", "msg_elements":[{"content":"说明"}]}),
    );
    assert_eq!(adjacent.sources().count(), 1);
    assert_eq!(
        adjacent.sources().next().unwrap().url(),
        "https://www.bilibili.com/video/BV1xx411c7mD"
    );
    let invalid = rich(
        json!({"message_type":102,"content":"xBV1xx411c7mD BV1xx411c7mDextra b23.tv/abc.invalid", "msg_elements":[{"content":"说明"}]}),
    );
    assert_eq!(invalid.sources().count(), 1);
    assert_eq!(
        invalid.sources().next().unwrap().url(),
        "https://b23.tv/abc.invalid"
    );
}
