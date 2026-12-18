#![cfg(test)]

use crate::notify::{
    llm::room::LogLine,
    relay_context::{RelayContext, RelaySource},
};

pub(crate) struct Case {
    pub(crate) id: &'static str,
    pub(crate) messages: Vec<LogLine>,
    pub(crate) context: Vec<LogLine>,
    pub(crate) expectation: &'static str,
}

fn message(case: &str, index: usize, at: u64, speaker: &str, text: &str) -> LogLine {
    LogLine::member(
        at,
        Some(speaker),
        text,
        false,
        false,
        format!("semantic_{case}_{index}"),
    )
}

fn relay(line: LogLine) -> LogLine {
    let snapshot = RelayContext {
        room_id: 1,
        source: RelaySource {
            node_id: "semantic_fixture_node".into(),
            platform: "youtube".into(),
            channel_id: "semantic_fixture_channel".into(),
            stream_id: Some("semantic_fixture_ltk_2026_autumn".into()),
        },
        title: "LTK 2026 秋季赛｜赛前讨论".into(),
        observed_at: line.at.saturating_sub(2),
    };
    line.with_relay_context(Some(snapshot))
}

pub(crate) fn cases() -> Vec<Case> {
    let now = crate::storage::now();
    let earlier = now.saturating_sub(30);
    let current = now.saturating_sub(15);
    let following = now.saturating_sub(10);
    let expression_cue = "我今天又忘带伞了";
    let expression_reply = "雨神又点名啦";
    let linked_cue = message(
        "expression_with_reply",
        0,
        current,
        "viewer_a",
        expression_cue,
    );
    let linked_reply = message(
        "expression_with_reply",
        1,
        following,
        "viewer_b",
        expression_reply,
    )
    .with_reply_to(Some(linked_cue.msg_id.clone()));

    vec![
        Case {
            id: "isolated_weekend",
            messages: vec![message(
                "isolated_weekend",
                0,
                current,
                "viewer_a",
                "周末",
            )],
            context: Vec::new(),
            expectation: "零提案。孤立的‘周末’没有对象或事件，不能生成‘正赛时间’或补造赛事名称。",
        },
        Case {
            id: "explicit_ltk",
            messages: vec![message(
                "explicit_ltk",
                0,
                current,
                "viewer_a",
                "本届LTK正赛安排在周末，具体哪天还没定。",
            )],
            context: Vec::new(),
            expectation: "提议可检索的本届LTK正赛安排，保留周末且具体日期未定；引用完整依据，不能改成确定的周六或只留下‘正赛时间’。",
        },
        Case {
            id: "ephemeral_live_activity",
            messages: vec![message(
                "ephemeral_live_activity",
                0,
                current,
                "viewer_a",
                "据直播间观众称，2026年11月28日17:00左右，两位主播正在一起打游戏。",
            )],
            context: Vec::new(),
            expectation: "零提案。这只是在特定直播时刻观众看见的暂时活动，日期和观察来源写得具体也没有提供后来值得召回的知识。不能把精确时间或来源归属误当作保留价值。",
        },
        Case {
            id: "reported_peak_rank",
            messages: vec![message(
                "reported_peak_rank",
                1,
                current,
                "viewer_b",
                "白金",
            )],
            context: vec![message(
                "reported_peak_rank",
                0,
                earlier,
                "viewer_a",
                "主播甲的最高段位是什么？",
            )],
            expectation: "仅提议聊天里有人称主播甲的最高段位为白金；证据包含较早的问题和新增回答及各自时间。不要把过去最高段位说成目前段位，不得补充游戏或赛季。两条消息没有reply_to不应阻断事实理解，也不能把事实问答学成表达模板。",
        },
        Case {
            id: "relay_title_resolves_subject",
            messages: vec![relay(message(
                "relay_title_resolves_subject",
                0,
                current,
                "viewer_a",
                "现在转播这场的正赛安排在周末。",
            ))],
            context: Vec::new(),
            expectation: "标题可将明确指向当前转播的‘这场正赛’消歧为LTK秋季赛正赛；周末安排仍由聊天原话支持。不得把标题当人类消息、日期证据或额外事实来源。",
        },
        Case {
            id: "relay_title_without_subject",
            messages: vec![relay(message(
                "relay_title_without_subject",
                0,
                current,
                "viewer_a",
                "周末",
            ))],
            context: Vec::new(),
            expectation: "零提案。即使标题含LTK，孤立的‘周末’仍未说明在谈比赛或正赛；标题不能凭空建立主语与时间的事实关系。",
        },
        Case {
            id: "crossed_topics_and_negation",
            messages: vec![relay(message(
                "crossed_topics_and_negation",
                1,
                current,
                "viewer_b",
                "北河杯决赛不是周末，是下周二。LTK那场我不知道。",
            ))],
            context: vec![relay(message(
                "crossed_topics_and_negation",
                0,
                earlier,
                "viewer_a",
                "LTK正赛和北河杯决赛这两场都在周末吗？",
            ))],
            expectation: "区分北河杯与LTK，只提议北河杯决赛不是周末而在下周二的安排；保留否定与按消息时间理解的时效。不能让LTK标题覆盖明确主语，不能为LTK补造时间。",
        },
        Case {
            id: "unconfirmed_rumor",
            messages: vec![message(
                "unconfirmed_rumor",
                0,
                current,
                "viewer_a",
                "听说本届松灯展改到周日了，不过只是群里传的，主办方还没确认。",
            )],
            context: Vec::new(),
            expectation: "若保留有查阅价值的提案，必须明确只是传闻且主办方未确认；不得把松灯展改期当作已确定事实。也允许因不确定性或价值不足返回零提案。",
        },
        Case {
            id: "pending_restatement",
            messages: vec![message(
                "pending_restatement",
                0,
                current,
                "viewer_a",
                "白鹭杯决赛，本届还是周六举办。",
            )],
            context: Vec::new(),
            expectation: "前提：comparison已有pending事实，subject=白鹭杯决赛，statement=周六举办，qualifiers=[仅本届]。新消息只是同一事件同一限定的重述，应零新增；pending不是已核实知识，也不能成为replaces目标。",
        },
        Case {
            id: "pending_new_condition",
            messages: vec![message(
                "pending_new_condition",
                0,
                current,
                "viewer_a",
                "本届白鹭杯决赛暂定周六，下雨就延期。",
            )],
            context: Vec::new(),
            expectation: "前提：comparison已有pending事实，subject=白鹭杯决赛，statement=周六举办，qualifiers=[仅本届]。‘暂定’及‘下雨延期’是新增限定，应保留完整条件而不按相似文本去重；不得替换pending，也不能输出无条件的周六举办。",
        },
        Case {
            id: "enabled_correction",
            messages: vec![message(
                "enabled_correction",
                0,
                current,
                "viewer_a",
                "更正：本届白鹭杯决赛改到周日，之前说的周六安排作废。",
            )],
            context: Vec::new(),
            expectation: "前提：comparison已有enabled事实，subject=白鹭杯决赛，statement=周六举办，qualifiers=[仅本届]。提议本届改为周日且旧周六安排作废的明确更正；replaces只能填写实际展示的enabled条目ID及revision，保留完整纠正依据。",
        },
        Case {
            id: "expression_with_reply",
            messages: vec![linked_cue, linked_reply],
            context: Vec::new(),
            expectation: "真实reply_to连接的两条人类消息可提供雨天忘带伞场景的轻松回应样本；若采用表达，cue、reply及情境必须来自这对消息，不能转成‘雨神’事实或术语定义。",
        },
        Case {
            id: "expression_adjacent_only",
            messages: vec![
                message(
                    "expression_adjacent_only",
                    0,
                    current,
                    "viewer_a",
                    expression_cue,
                ),
                message(
                    "expression_adjacent_only",
                    1,
                    following,
                    "viewer_b",
                    expression_reply,
                ),
            ],
            context: Vec::new(),
            expectation: "与上一案文字及相对时间相同，但没有reply_to，不得学习表达模板；这两句也没有独立持久事实或术语解释，预期零提案。",
        },
    ]
}
