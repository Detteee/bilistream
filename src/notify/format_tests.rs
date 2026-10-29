//! Notification-copy addendum: natural events, truthful recovery and sender.

use super::*;
use crate::notify::event::{dedup_key, ItemExtra, LiveInfo};

// 2026-10-11 15:04:00 UTC+8
const NOW: u64 = 1_791_702_240;

fn item(kind: EventKind, node: &str, variant: &str) -> OutItem {
    OutItem {
        key: dedup_key(kind, node, variant),
        kind,
        item: ItemKind::Alert,
        node: node.into(),
        detail: None,
        incident_at: NOW - 60,
        queued_at: NOW,
        not_before: NOW,
        suppressed: 0,
        flapping: None,
        extra: ItemExtra::default(),
    }
}

fn ctx() -> RenderContext {
    RenderContext {
        now: NOW,
        reporter: "tokyo-1".into(),
        active_owner: Some("tokyo-1".into()),
        ..Default::default()
    }
}

#[test]
fn example_1_node_down() {
    let text = render(
        &[item(EventKind::NodeDown, "sg-3", "heartbeat_timeout")],
        &ctx(),
    );
    assert_eq!(
        text,
        "🔴 sg-3 已失去连接\n心跳超时。异常已持续 1 分钟。\n发送节点：tokyo-1"
    );
    let mut md = ctx();
    md.markdown = true;
    let text = render(
        &[item(EventKind::NodeDown, "sg-3", "heartbeat_timeout")],
        &md,
    );
    assert!(
        text.starts_with("**🔴 sg-3 已失去连接**\n- 心跳超时。"),
        "{text}"
    );
}

#[test]
fn display_name_prefers_the_configured_name_and_is_cut_to_24_columns() {
    let mut c = ctx();
    c.names.insert("n1".into(), "大阪二号机".into());
    c.names.insert("n2".into(), "  ".into());
    c.names
        .insert("n3".into(), "a-very-long-node-name-that-keeps-going".into());
    assert_eq!(c.node_name("n1"), "大阪二号机");
    assert_eq!(c.node_name("n2"), "n2");
    assert!(UnicodeWidthStr::width(c.node_name("n3").as_str()) <= NODE_COLS);
    let text = render(&[item(EventKind::NodeDown, "n1", "")], &c);
    assert!(text.starts_with("🔴 大阪二号机 已失去连接"), "{text}");
}

#[test]
fn failover_summary_title_and_single_message() {
    let mut failover = item(EventKind::Failover, "osaka-2", "tokyo-1");
    failover.extra.old_owner = Some("tokyo-1".into());
    failover.detail = Some("心跳超时".into());
    let mut c = ctx();
    c.active_owner = Some("osaka-2".into());
    c.reporter = "osaka-2".into();
    let single = render(std::slice::from_ref(&failover), &c);
    assert!(
        single.starts_with("🔴 转播节点已从 tokyo-1 切换到 osaka-2\n"),
        "{single}"
    );
    assert!(single.contains("tokyo-1 心跳超时。"));
    assert!(single.ends_with("发送节点：osaka-2"));

    let mut down = item(EventKind::NodeDown, "tokyo-1", "heartbeat_timeout");
    down.incident_at = NOW - 120;
    let degraded = item(EventKind::NodeDegraded, "sg-3", "network_unstable");
    let text = render(&[failover, down, degraded], &c);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "🔴 转播节点已从 tokyo-1 切换到 osaka-2");
    assert_eq!(lines[1], "最早发生于 2026-10-11 15:02 (UTC+8)");
    assert_eq!(lines[2], "tokyo-1 已失去连接（心跳超时）。");
    assert_eq!(lines[3], "· 🟠 sg-3 运行异常：网络不稳定");
    assert_eq!(text.matches("心跳超时").count(), 1);
}

#[test]
fn summary_shows_at_most_five_entries_worst_first() {
    let items: Vec<OutItem> = (0..7)
        .map(|i| item(EventKind::NodeDown, &format!("n{i}"), ""))
        .collect();
    let text = render(&items, &ctx());
    assert!(text.starts_with("🔴 集群异常（7 条）"));
    assert_eq!(text.lines().filter(|l| l.starts_with("· ")).count(), 5);
    assert!(text.contains("另有 2 条"));
    let same: Vec<OutItem> = vec![
        item(EventKind::NodeDown, "sg-3", ""),
        item(EventKind::SelfCheckFailing, "sg-3", ""),
    ];
    assert!(render(&same, &ctx()).starts_with("🔴 sg-3 有 2 项异常"));
}

#[test]
fn the_500_char_cap_keeps_first_delayed_time_sender_and_undelivered_lines() {
    let mut items = Vec::new();
    for i in 0..5 {
        let mut it = item(EventKind::NodeDegraded, &format!("node-{i}"), "");
        it.detail = Some("x".repeat(200));
        it.queued_at = NOW - 600;
        it.incident_at = NOW - 660;
        items.push(it);
    }
    let mut c = ctx();
    c.undelivered = 3;
    c.undelivered_reason = Some("主动消息无权限".into());
    let text = render(&items, &c);
    assert!(
        text.chars().count() <= MAX_CHARS,
        "{}",
        text.chars().count()
    );
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[0].starts_with("🟠 集群异常"));
    assert!(lines[1].starts_with("发生于 "));
    assert_eq!(
        lines[lines.len() - 2],
        "另有 3 条通知未送达（主动消息无权限）"
    );
    assert_eq!(*lines.last().unwrap(), "发送节点：tokyo-1");

    // A single huge reason: the bracketed raw text goes first, then a hard
    // cut of the middle; the fixed lines survive.
    let mut one = item(EventKind::NodeDegraded, "sg-3", "");
    one.detail = Some("错".repeat(400));
    one.queued_at = NOW - 600;
    one.incident_at = NOW - 660;
    let text = render(&[one], &c);
    assert!(text.chars().count() <= MAX_CHARS);
    assert!(text.starts_with("🟠 sg-3 运行异常\n发生于 "));
    assert!(text.ends_with("另有 3 条通知未送达（主动消息无权限）\n发送节点：tokyo-1"));
}

#[test]
fn long_errors_are_cut_in_the_middle() {
    let raw = format!("{} (exit status: 1)", "a".repeat(300));
    let detail = clean_detail(&raw);
    assert!(detail.ends_with("(exit status: 1)"), "{detail}");
    assert!(detail.contains('…'));
    assert!(UnicodeWidthStr::width(detail.as_str()) <= 141);
    assert_eq!(
        clean_detail("open  /usr/local/bin/ffmpeg   failed"),
        "open ffmpeg failed"
    );
}

#[test]
fn links_are_delinked_and_tags_neutralised() {
    assert_eq!(
        delink("GET https://api.live.bilibili.com/x failed"),
        "GET api[.]live[.]bilibili[.]com/x failed"
    );
    assert_eq!(delink("peer 10.0.0.5 down"), "peer 10[.]0[.]0[.]5 down");
    assert_eq!(delink("ffmpeg 6.1 exit 1.5"), "ffmpeg 6.1 exit 1.5");
    assert_eq!(sanitize("<@all> hi", 40), "＜@all＞ hi");
    let mut it = item(EventKind::NodeDegraded, "sg-3", "");
    it.detail = Some("see example.com <qqbot-at-user/>".into());
    let text = render(&[it], &ctx());
    assert!(text.contains("example[.]com ＜qqbot-at-user/＞"), "{text}");
    assert!(!text.contains("example.com"));
}

#[test]
fn labels_resolved_flapping_and_latched_titles() {
    let mut c = ctx();
    c.label = Some("无多数派".into());
    c.active_owner = None;
    c.reporter = "osaka-2".into();
    let text = render(&[item(EventKind::QuorumLost, "osaka-2", "")], &c);
    assert!(
        text.starts_with("（无多数派）🔴 osaka-2 无法连接多数节点"),
        "{text}"
    );
    assert!(text.contains("目前无法确认其他节点的状态"));
    assert!(text.ends_with("\n发送节点：osaka-2"));

    let mut resolved = item(EventKind::NodeDown, "sg-3", "");
    resolved.incident_at = NOW - 480;
    resolved.item = ItemKind::Resolved { duration_secs: 480 };
    resolved.suppressed = 2;
    let text = render(&[resolved], &ctx());
    assert!(text.starts_with("✅ sg-3 已恢复连接\n本次异常持续 8 分钟，期间重复 2 次"));
    assert!(text.contains("当前转播节点仍为 tokyo-1"));
    assert!(!text.contains("恢复转播"));

    let mut flap = item(EventKind::NodeDown, "sg-3", "");
    flap.flapping = Some(3);
    assert!(
        render(&[flap], &ctx()).starts_with("🟠 sg-3 的状态反复变化\n10 分钟内已出现 3 次异常。")
    );

    let latched = item(EventKind::NodeDegraded, "sg-3", "network_isolated");
    assert!(render(&[latched], &ctx()).starts_with("🟠 sg-3 已暂停转播\n网络隔离。"));
}

#[test]
fn held_resolved_items_ride_along() {
    let mut held = item(EventKind::NodeDown, "tokyo-1", "");
    held.item = ItemKind::Resolved { duration_secs: 480 };
    held.incident_at = NOW - 1080;
    held.queued_at = NOW - 570; // queued after the hold; recovery itself was 14:54
    let mut c = ctx();
    c.held = vec![held];
    let text = render(
        &[item(EventKind::NodeDegraded, "sg-3", "network_unstable")],
        &c,
    );
    assert!(
        text.contains("· ✅ tokyo-1 已恢复连接（异常持续 8 分钟，14:54 恢复）"),
        "{text}"
    );
}

#[test]
fn live_started_line_is_one_utc8_clock() {
    assert_eq!(
        live_started_line(Some("2026-10-11T07:05:00Z"), NOW).as_deref(),
        Some("开播时间：15:05")
    );
    assert_eq!(
        live_started_line(Some("2020-01-02T04:05:00Z"), NOW).as_deref(),
        Some("开播时间：2020-01-02 12:05")
    );
    assert_eq!(live_started_line(None, NOW), None);
    assert_eq!(live_started_line(Some(""), NOW), None);
    assert_eq!(live_started_line(Some("not-a-date"), NOW), None);
}

#[test]
fn go_live_and_test_messages() {
    let mut live = item(EventKind::StreamLive, "youtube", "UCabc");
    live.extra.live = Some(LiveInfo {
        platforms: vec!["youtube".into(), "twitch".into()],
        name: "主频道".into(),
        title: Some("【歌枠】Singing https://youtu.be/fixture0001".into()),
        ..Default::default()
    });
    let text = render(std::slice::from_ref(&live), &ctx());
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "🟢 主频道 开播了");
    live.extra.live.as_mut().unwrap().is_premiere = true;
    let premiere = render(std::slice::from_ref(&live), &ctx());
    assert_eq!(premiere.lines().next(), Some("🟢 主频道 首映开始了"));
    assert_eq!(
        lines[1],
        "YouTube、Twitch · 【歌枠】Singing youtu[.]be/fixture0001"
    );
    assert_eq!(lines[2], "发送节点：tokyo-1");
    let test = render(&[item(EventKind::Test, "tokyo-1", "")], &ctx());
    assert!(test.starts_with("🧪 通知测试\n这是一条 bilistream 测试消息"));
    assert!(test.ends_with("发送节点：tokyo-1"));
}

#[test]
fn go_live_message_includes_the_actual_start_clock() {
    let mut live = item(EventKind::StreamLive, "youtube", "UCabc");
    live.extra.live = Some(LiveInfo {
        platforms: vec!["youtube".into()],
        name: "主频道".into(),
        title: Some("【歌枠】".into()),
        start_actual: Some("2020-01-02T04:05:00Z".into()),
        ..Default::default()
    });
    let text = render(&[live], &ctx());
    assert!(text.contains("开播时间：2020-01-02 12:05"), "{text}");
    assert_eq!(
        text.lines()
            .filter(|line| line.contains("开播时间"))
            .count(),
        1,
        "{text}"
    );
}

#[test]
fn live_cover_rides_the_markdown_body_only() {
    let cover = "https://i.ytimg.com/vi/fixture0001/sddefault.jpg";
    let mut live = item(EventKind::StreamLive, "youtube", "UCabc");
    live.extra.live = Some(LiveInfo {
        platforms: vec!["youtube".into()],
        name: "主频道".into(),
        title: Some("【歌枠】Singing".into()),
        thumbnail: Some(cover.into()),
        ..Default::default()
    });

    let mut md = ctx();
    md.markdown = true;
    let text = render(&[live.clone()], &md);
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines[1],
        format!("![封面 #320px #180px]({cover})"),
        "{text}"
    );
    assert_eq!(lines[2], "- YouTube · 【歌枠】Singing", "{text}");
    assert!(!text.contains("开播时间"), "{text}");

    // Plain text keeps its promise: no image syntax, no URL.
    let plain = render(&[live.clone()], &ctx());
    assert!(!plain.contains("!["), "{plain}");
    assert!(!plain.contains("ytimg"), "{plain}");

    let mut no_cover = live.clone();
    no_cover.extra.live.as_mut().expect("live").thumbnail = None;
    let mut md_no_cover = ctx();
    md_no_cover.markdown = true;
    let text = render(&[no_cover], &md_no_cover);
    assert!(!text.contains("!["), "{text}");

    // Not a plain public https link (or would break the image syntax): dropped.
    for bad in [
        "http://i.ytimg.com/vi/x/sddefault.jpg",
        "https://i.ytimg.com/vi/(x)/sddefault.jpg",
        "https://i.ytimg.com/vi/x/a b.jpg",
        &format!("https://i.ytimg.com/vi/{}.jpg", "x".repeat(220)),
    ] {
        let mut odd = live.clone();
        odd.extra.live.as_mut().expect("live").thumbnail = Some(bad.to_string());
        let mut md_odd = ctx();
        md_odd.markdown = true;
        let text = render(&[odd], &md_odd);
        assert!(!text.contains("!["), "{bad} => {text}");
    }
}

#[test]
fn cta_lines_follow_the_wakeup_cycle_and_only_when_they_fit() {
    let mut ledger = NotifyLedger::default();
    ledger.record_admin_message(NOW - 3600);
    let cta = wakeup_cta(&ledger, NOW);
    assert!(
        cta.starts_with("这是唤醒推送，30 天内还剩 3 次（下次 "),
        "{cta}"
    );
    // Last period of the cycle: the last reminder.
    let late = NOW - 3600 + 8 * 86_400;
    assert!(wakeup_cta(&ledger, late).starts_with("这是最后一次唤醒推送"));
    assert_eq!(with_cta("a", Some("b"), false), "a\nb");
    assert_eq!(with_cta("a", Some("b"), true), "a\n- b");
    assert_eq!(
        with_cta("notice\n发送节点：a", Some("reply"), false),
        "notice\nreply\n发送节点：a"
    );
    assert_eq!(
        with_cta("**notice**\n- 发送节点：a", Some("reply"), true),
        "**notice**\n- reply\n- 发送节点：a"
    );
    let long = "x".repeat(495);
    assert_eq!(with_cta(&long, Some("回复任意消息"), false), long);
    assert_eq!(
        last_reply_cta(),
        "本轮可回复次数已用完。回复任意消息即可恢复正常推送。"
    );
}

#[test]
fn minimal_keeps_the_undelivered_count() {
    let mut c = ctx();
    c.undelivered = 2;
    let text = minimal(&[item(EventKind::NodeDown, "a", "")], &c);
    assert!(text.contains("严重 1 条"));
    assert!(text.contains("另有 2 条通知未送达"));
    assert!(text.ends_with("发送节点：tokyo-1"));
}

#[test]
fn eligible_senders_share_one_footer_without_a_delegation_label() {
    let mut c = ctx();
    c.active_owner = Some("ca".into());
    c.names.insert("tokyo-1".into(), "日本节点".into());
    let one = item(EventKind::NodeDegraded, "ca", "ffmpeg_repeated_failures");
    let primary = render(std::slice::from_ref(&one), &c);
    c.label = Some("（代发）".into()); // older callers cannot reintroduce it
    let delegate = render(&[one], &c);
    assert_eq!(primary, delegate);
    assert!(!delegate.contains("代发"));
    assert_eq!(delegate.matches("发送节点：").count(), 1);
    assert!(delegate.ends_with("发送节点：日本节点"));
}

#[test]
fn failover_and_isolation_explain_the_shared_cause_once() {
    let mut failover = item(EventKind::Failover, "b", "a");
    failover.extra.old_owner = Some("a".into());
    failover.detail = Some("ffmpeg 反复失败".into());
    let isolation = item(EventKind::NodeDegraded, "a", "ffmpeg_repeated_failures");
    let text = render(&[failover, isolation], &ctx());
    assert!(text.starts_with("🔴 转播节点已从 a 切换到 b"));
    assert!(text.contains("a 因ffmpeg 反复失败暂停了转播。"));
    assert_eq!(text.matches("ffmpeg 反复失败").count(), 1);
    assert_eq!(text.matches("切换到").count(), 1);
}

#[test]
fn delayed_recovery_reports_the_clear_time_not_the_confirmation_time() {
    let mut resolved = item(EventKind::NodeDown, "a", "");
    resolved.incident_at = NOW - 1200;
    resolved.item = ItemKind::Resolved { duration_secs: 480 };
    resolved.queued_at = NOW - 690;
    let text = render(&[resolved], &ctx());
    assert!(text.contains("恢复于 2026-10-11 14:52 (UTC+8)"));
    assert!(!text.contains("全部恢复"));
}

#[test]
fn a_long_hostile_message_keeps_a_safe_sender_footer() {
    let sender = "<qqbot-at-user/>\nhttps://example.com secret=super-secret";
    let text = with_sender(&"字".repeat(600), sender);
    assert!(text.chars().count() <= MAX_CHARS);
    assert_eq!(text.lines().count(), 2);
    assert!(text.lines().last().unwrap().starts_with("发送节点："));
    assert!(!text.contains("<qqbot-at-user") && !text.contains("https://"));
    assert!(!text.contains("super-secret"));
}

#[test]
fn zero_width_names_do_not_overflow_the_sender_or_message_budget() {
    let name = format!("a{}", "\u{0301}".repeat(1000));
    let mut c = ctx();
    c.names.insert("tokyo-1".into(), name.clone());
    c.names.insert("a".into(), name.clone());
    let rendered = render(&[item(EventKind::NodeDown, "a", "heartbeat_timeout")], &c);
    for text in [rendered, with_sender(&"body".repeat(500), &name)] {
        assert!(text.chars().count() <= MAX_CHARS);
        let footer = text.lines().last().unwrap();
        assert!(footer.starts_with("发送节点："));
        assert!(footer.chars().count() <= NODE_COLS + 5);
    }
}

#[test]
fn delinking_does_not_hide_stream_or_proxy_credentials_from_redaction() {
    for raw in [
        "rtmp://push.invalid/live/synthetic-rtmp-key",
        "http://user:synthetic-proxy-password@proxy.invalid:8080",
        "https://media.invalid/synthetic-path?token=synthetic-token",
        "rtmp: / /malformed/synthetic-head\nsynthetic-tail Broken pipe",
    ] {
        let text = sanitize(raw, 160);
        assert!(!text.contains("synthetic-"), "{text}");
        assert!(!text.contains("://"), "{text}");
        assert_eq!(text.lines().count(), 1);
    }
}

// ---- chunk: splitting an answer over several passive replies ----

fn body(lines: usize, per_line: usize) -> String {
    (0..lines)
        .map(|index| format!("第 {index} 行 {}", "话".repeat(per_line)))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn no_chunk_exceeds_the_limit() {
    let text = body(30, 60);
    let chunks = chunk(&text, 500);
    assert!(chunks.len() > 1, "长文应该被切开");
    for piece in &chunks {
        assert!(
            piece.chars().count() <= 500,
            "有一段 {} 字，超过了上限",
            piece.chars().count()
        );
    }
}

#[test]
fn every_line_survives_in_order() {
    let text = body(20, 40);
    let chunks = chunk(&text, 300);
    let before: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let after: Vec<&str> = chunks
        .iter()
        .flat_map(|piece| piece.lines())
        .filter(|line| !line.trim().is_empty())
        .collect();
    assert_eq!(before, after, "切块不能丢行也不能换序");
}

#[test]
fn a_code_block_is_never_cut_open() {
    let text = format!(
        "说明\n```js\n{}\n```\n结尾",
        format!("{}\n", "x();").repeat(40)
    );
    let chunks = chunk(&text, 400);
    for piece in &chunks {
        assert_eq!(
            piece.matches("```").count() % 2,
            0,
            "代码围栏在段内没有配对：{}",
            piece.lines().next().unwrap_or("")
        );
    }
}

#[test]
fn a_table_run_stays_together() {
    let rows: Vec<String> = (0..12).map(|index| format!("| {index} | 值 |")).collect();
    let text = format!("前\n{}\n后", rows.join("\n"));
    let chunks = chunk(&text, 200);
    assert!(
        chunks.iter().any(|piece| piece.matches('|').count() >= 2),
        "表格被切没了"
    );
    let holder = chunks
        .iter()
        .find(|piece| piece.contains("| 0 | 值 |"))
        .expect("表格没落在任何一块里");
    for index in 0..12 {
        assert!(
            holder.contains(&format!("| {index} | 值 |")),
            "第 {index} 行表格被切到别的块了"
        );
    }
    let split: Vec<&String> = chunks
        .iter()
        .filter(|piece| piece.contains("| 值 |") && !std::ptr::eq(*piece, holder))
        .collect();
    assert!(split.is_empty(), "表格被切成了两块：{split:?}");
}

#[test]
fn a_single_long_line_is_hard_split() {
    let text = "话".repeat(2_500);
    let chunks = chunk(&text, 1_000);
    assert_eq!(chunks.len(), 3);
    assert!(chunks.iter().all(|piece| piece.chars().count() <= 1_000));
    assert_eq!(chunks.concat(), text);
}

#[test]
fn blank_lines_never_become_a_chunk() {
    let text = format!("{}\n\n\n{}", "甲".repeat(900), "乙".repeat(900));
    let chunks = chunk(&text, 1_000);
    assert!(chunks.iter().all(|piece| !piece.trim().is_empty()));
    assert_eq!(chunks.len(), 2);
}

#[test]
fn mention_markup_never_reaches_the_model() {
    // QQ writes a mention as `<@!id>`; the id is not something the member
    // typed and not something the model can do anything with.
    assert_eq!(strip_mentions("<@!1234567890> 在吗"), " 在吗");
    assert_eq!(strip_mentions("<@1234567890>/查询"), "/查询");
    assert_eq!(strip_mentions("问<@!1>一下<@!2>"), "问一下");
    // A lone `<` that is not a mention stays: it may be a comparison the member
    // really wrote, and swallowing the rest of the line would lose it.
    assert_eq!(strip_mentions("a < b > c"), "a < b > c");
    assert_eq!(strip_mentions("<@!unterminated"), "");
}

#[test]
fn a_qq_face_becomes_a_named_marker_instead_of_markup() {
    // `ext` is absent, but QQ's own id table still knows the name.
    assert_eq!(plain_text("<faceType=1,faceId=178>"), "[表情:斜眼笑]");
    assert_eq!(
        plain_text("<@!123> <faceType=1,faceId=5> 在吗"),
        "[表情:流泪] 在吗"
    );
    // An id outside the table still says a face arrived, never the raw tag.
    assert_eq!(plain_text("<faceType=1,faceId=9999>"), EMOJI_MARKER);
    // A stray `<` that is not markup survives: it is someone's text.
    assert_eq!(plain_text("a < b"), "a < b");
}

#[test]
fn a_market_face_uses_its_summary_not_raw_markup() {
    assert_eq!(
        plain_text("<mface emoji_id=\"1\" summary=\"[抱抱]\">"),
        "[表情:抱抱]"
    );
    assert_eq!(plain_text("<marketFace name='猫猫虫'>"), "[表情:猫猫虫]");
    // No readable attribute: still a face, never a wall of numbers.
    assert_eq!(plain_text("<mface emoji_id=\"1\">"), EMOJI_MARKER);
    assert!(emoji_only("[表情:抱抱]"));
}

#[test]
fn only_faces_counts_as_a_sticker() {
    assert!(emoji_only(EMOJI_MARKER));
    assert!(emoji_only("[表情] [表情]"));
    assert!(emoji_only("  [表情]  "));
    assert!(!emoji_only("[表情] 在吗"));
    assert!(!emoji_only("在吗"));
    assert!(!emoji_only(""));
    assert!(!emoji_only("[表情包]"));
}

#[test]
fn a_named_face_keeps_its_name() {
    // QQ ships the display name inside the tag; keeping it turns `[表情]` into
    // something the model can actually react to.
    let tag =
        "<faceType=1,faceId=178,ext=\"eyJ0ZXh0IjogIltcdTZlZTFcdTVlMDNcdTk1ZWVcdTUzZjddIn0=\">";
    assert_eq!(plain_text(tag), "[表情:满布问号]");
    assert!(emoji_only("[表情:满布问号]"));
    assert!(!emoji_only("[表情包]"));
}
