use super::*;

const GROUP: &str = "group-1";

fn member(at: u64, text: &str, id: &str) -> LogLine {
    LogLine::member(at, Some("speaker"), text, false, false, id)
}

fn sticker(at: u64, id: &str) -> LogLine {
    LogLine::member(at, Some("speaker"), "[表情]", false, true, id)
}

fn close(actual: f32, expected: f32) -> bool {
    (actual - expected).abs() < 1e-4
}

fn attention_of(book: &ParticipationBook, now: u64) -> f32 {
    book.judge_snapshot(GROUP, now).attention
}

fn fatigue_of(book: &ParticipationBook, now: u64) -> f32 {
    book.judge_snapshot(GROUP, now).fatigue
}

/// A group where the bot answered an `@` at `now`; the next line is a
/// candidate continuation. Leaves `post_bot_next` armed (note_sent).
fn after_our_reply(now: u64) -> ParticipationBook {
    let mut book = ParticipationBook::default();
    book.entry(GROUP, now, member(now, "在吗", "m0"), Signal::Addressed);
    book.note_sent(GROUP, now, Trigger::Mention, "在");
    book
}

/// Same as [`after_our_reply`] but clears the post-bot arm so Continue /
/// density tests exercise the unarmed ladder.
fn after_our_reply_clear_arm(now: u64) -> ParticipationBook {
    let mut book = after_our_reply(now);
    book.clear_post_bot(GROUP);
    book
}

#[test]
fn takeover_retains_mute_spoken_and_fatigue_without_replaying_room_or_arms() {
    let mut source = ParticipationBook::default();
    source.entry(
        GROUP,
        1000,
        member(1000, "你好", "old-input"),
        Signal::Addressed,
    );
    source.note_sent(GROUP, 1001, Trigger::Judged, "旧回复不能回放");
    source.entry(
        GROUP,
        1002,
        member(1002, "闭嘴", "stop-input"),
        Signal::Addressed,
    );
    let control = source.control(GROUP, 1010);
    let mut target = ParticipationBook::default();
    target.restore_control(GROUP, &control, 1020);
    target.restore_control(GROUP, &control, 1030);
    let state = &target.groups[GROUP];
    assert_eq!(state.mute_until, 1002 + MUTE_SECS);
    assert_eq!(state.heard, VecDeque::from([1000, 1002]));
    assert!(state.continuation.is_none());
    assert!(state.log.lines().next().is_none());
    assert!(!state.post_bot_next);
    assert!(state.inflight_followup.is_none());
    assert!(!state.judge_inflight);
    assert!(close(
        target.control(GROUP, 1100).fatigue,
        source.control(GROUP, 1100).fatigue
    ));
    assert!(matches!(
        target.entry(
            GROUP,
            1601,
            member(1601, "在吗", "fresh-input"),
            Signal::Addressed
        ),
        Entry::Muted { .. }
    ));
    assert!(!matches!(
        target.entry(
            GROUP,
            1602,
            member(1602, "在吗", "after-expiry"),
            Signal::Addressed
        ),
        Entry::Muted { .. }
    ));
}

fn is_continue(plan: &Plan) -> bool {
    matches!(
        plan,
        Plan::Answer(Answer {
            trigger: Trigger::Continue,
            ..
        })
    )
}

#[test]
fn stop_phrases_only_count_when_addressed() {
    for phrase in STOP_PHRASES {
        assert!(stop_request(phrase, true), "{phrase}");
        assert!(!stop_request(phrase, false), "{phrase}");
    }
    assert!(stop_request("  闭嘴  ", true));
    assert!(stop_request("SHUT UP", true));
    assert!(stop_request("please Stop Talking.", true));
    assert!(!stop_request("今晚吃啥", true));
    // A member complaining about someone else must not mute the bot.
    assert!(!stop_request("闭嘴", false));
}

#[test]
fn an_addressed_stop_mutes_the_group_and_zeroes_attention() {
    let mut book = ParticipationBook::default();
    let entry = book.entry(GROUP, 1_000, member(1_000, "闭嘴", "m1"), Signal::Addressed);
    assert_eq!(
        entry,
        Entry::Muted {
            until: 1_000 + MUTE_SECS,
            requested: true
        }
    );
    assert_eq!(book.mute_until(GROUP), Some(1_600));
    // The stop word is a hard reset, not a small penalty.
    let snapshot = book.judge_snapshot(GROUP, 1_000);
    assert!(close(snapshot.attention, 0.0), "{}", snapshot.attention);
    assert!(close(snapshot.fatigue, 1.0), "{}", snapshot.fatigue);
}

#[test]
fn an_unaddressed_stop_does_not_mute() {
    let mut book = ParticipationBook::default();
    let entry = book.entry(GROUP, 1_000, member(1_000, "闭嘴", "m1"), Signal::Skip);
    assert_eq!(entry, Entry::Proceed);
    assert_eq!(book.mute_until(GROUP), None);
}

#[test]
fn a_mute_blocks_everything_including_an_at() {
    let mut book = ParticipationBook::default();
    book.entry(
        GROUP,
        1_000,
        member(1_000, "别说了", "m1"),
        Signal::Addressed,
    );

    let entry = book.entry(
        GROUP,
        1_100,
        member(1_100, "@bot 在吗", "m2"),
        Signal::Addressed,
    );
    assert_eq!(
        entry,
        Entry::Muted {
            until: 1_600,
            requested: false
        }
    );
    assert!(matches!(
        book.plan(
            GROUP,
            1_100,
            Signal::Addressed,
            Gate::test(true, true, POST_BOT_JUDGE_SECS)
        ),
        Plan::Ignore(Ignore::Muted(1_600))
    ));
    assert!(matches!(
        book.can_answer_judged(GROUP, 1_100, Talk::default(), Purpose::Conversation, None),
        Err(Ignore::Muted(1_600))
    ));
}

#[test]
fn a_second_stop_extends_the_mute() {
    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "闭嘴", "m1"), Signal::Addressed);
    let entry = book.entry(
        GROUP,
        1_200,
        member(1_200, "安静点", "m2"),
        Signal::Addressed,
    );
    assert_eq!(
        entry,
        Entry::Muted {
            until: 1_800,
            requested: true
        }
    );
    assert_eq!(book.mute_until(GROUP), Some(1_800));
}

#[test]
fn the_mute_expires_and_a_new_at_answers() {
    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "闭嘴", "m1"), Signal::Addressed);
    // Still muted one second before the deadline.
    assert_eq!(
        book.entry(GROUP, 1_599, member(1_599, "@bot", "m2"), Signal::Addressed),
        Entry::Muted {
            until: 1_600,
            requested: false
        }
    );
    // The deadline itself ends it, and the expired value is cleared.
    assert_eq!(
        book.entry(GROUP, 1_600, member(1_600, "@bot", "m3"), Signal::Addressed),
        Entry::Proceed
    );
    assert_eq!(book.mute_until(GROUP), None);
    assert!(matches!(
        book.plan(
            GROUP,
            1_600,
            Signal::Addressed,
            Gate::test(true, true, POST_BOT_JUDGE_SECS)
        ),
        Plan::Answer(_)
    ));
}

#[test]
fn the_panel_snapshot_counts_only_real_sends_and_keeps_the_last_decisions() {
    let mut book = ParticipationBook::default();
    book.entry(
        GROUP,
        1_000,
        member(1_000, "在吗", "m-1"),
        Signal::Addressed,
    );
    book.note_decision(
        GROUP,
        1_001,
        "m-1",
        Some(Trigger::Mention),
        false,
        None,
        None,
        DecisionOutcome::Pending,
        false,
        false,
    );
    book.note_sent(GROUP, 1_001, Trigger::Mention, "在的");
    book.note_decision(
        GROUP,
        1_001,
        "m-1",
        Some(Trigger::Mention),
        false,
        None,
        None,
        DecisionOutcome::Sent,
        false,
        false,
    );
    book.note_decision(
        GROUP,
        1_002,
        "m-2",
        None,
        true,
        Some(900),
        Some("smalltalk"),
        DecisionOutcome::Dropped("judge_no"),
        false,
        false,
    );

    book.note_judge_started(GROUP);
    let view = book.snapshot(1_002);
    assert_eq!(view.groups.len(), 1);
    assert_eq!(view.groups[0].metrics.messages, 1);
    assert_eq!(view.groups[0].metrics.replies, 1);
    assert_eq!(view.groups[0].metrics.judged, 1);
    assert_eq!(view.groups[0].metrics.judged_passed, 0);
    assert_eq!(view.decisions.len(), 2);
    assert_eq!(
        view.decisions[0].outcome,
        DecisionOutcome::Dropped("judge_no")
    );
    assert_eq!(view.decisions[1].outcome, DecisionOutcome::Sent);
}

#[test]
fn unmute_clears_a_mute() {
    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "闭嘴", "m1"), Signal::Addressed);
    book.unmute(GROUP);
    assert_eq!(book.mute_until(GROUP), None);
    assert_eq!(
        book.entry(GROUP, 1_001, member(1_001, "@bot", "m2"), Signal::Addressed),
        Entry::Proceed
    );
    // Unknown groups are simply nothing to do.
    book.unmute("never-seen");
}

#[test]
fn attention_starts_at_the_baseline_and_decays_with_a_four_minute_half_life() {
    let book = ParticipationBook::default();
    assert!(close(attention_of(&book, 1_000), ATTENTION_BASELINE));

    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "@bot", "m1"), Signal::Addressed);
    assert!(close(attention_of(&book, 1_000), 0.50));
    // Exactly one half-life: half the added attention is gone.
    assert!(close(attention_of(&book, 1_240), 0.325));
    assert!(close(attention_of(&book, 1_480), 0.2375));
}

#[test]
fn direct_calls_lift_attention_and_skip_nothing_else_does() {
    for (signal, expected) in [
        (Signal::Addressed, 0.50),
        (Signal::ReplyToBot, 0.40),
        (Signal::NameHit, 0.40),
        (Signal::TopicHit, 0.30),
        (Signal::Chance, 0.15),
        (Signal::Skip, 0.15),
    ] {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "文字", "m1"), signal);
        assert!(
            close(attention_of(&book, 1_000), expected),
            "{signal:?}: {}",
            attention_of(&book, 1_000)
        );
    }
}

#[test]
fn a_sent_reply_drains_attention_and_adds_fatigue() {
    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "@bot", "m1"), Signal::Addressed);
    book.note_sent(GROUP, 1_000, Trigger::Mention, "在");
    assert!(close(attention_of(&book, 1_000), 0.35));
    assert!(close(fatigue_of(&book, 1_000), 0.20));
    // Fatigue halves every five minutes.
    assert!(close(fatigue_of(&book, 1_300), 0.10));
}

#[test]
fn a_quiet_room_samples_without_an_attention_wall() {
    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "随便说说", "m1"), Signal::Skip);
    let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
    gate.roll = 0.49;
    let Plan::AskJudge(view) = book.plan(GROUP, 1_000, Signal::Skip, gate) else {
        panic!("a quiet room should be considered with low attention");
    };
    assert!(close(view.sampled_p, 0.5));
    assert!(close(view.attention, ATTENTION_BASELINE));
    let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
    gate.roll = 0.5;
    assert!(
        matches!(book.plan(GROUP, 1_000, Signal::Skip, gate), Plan::Ignore(Ignore::Sampled(p)) if close(p, 0.5))
    );
}

#[test]
fn continuous_sampling_is_monotonic_without_positive_floors() {
    assert!(close(sample(false, 30, 0.6, Talk::default()), 0.08));
    assert!(close(sample(true, 600, 0.6, Talk::default()), 0.024));
    for informative in [false, true] {
        for rate in [1, 30, 120, 600, 6000] {
            for fatigue in [0.0, 0.2, 0.6, 1.0] {
                let mut prior = 0.0;
                for value in 0..=100 {
                    let p = sample(informative, rate, fatigue, Talk::new(value).unwrap());
                    assert!(p >= prior && (0.0..=1.0).contains(&p));
                    if value == 0 {
                        assert_eq!(p, 0.0);
                    }
                    prior = p;
                }
            }
        }
    }
    assert!(sample(false, 600, 0.6, Talk::new(100).unwrap()) < 0.04);
}

#[test]
fn a_direct_call_answers_even_with_the_automatic_door_off() {
    // Open #1 = B: only `@` / ReplyToBot are exempt from 自动接话.
    for (signal, trigger) in [
        (Signal::Addressed, Trigger::Mention),
        (Signal::ReplyToBot, Trigger::ReplyToBot),
    ] {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "文字", "m1"), signal);
        match book.plan(
            GROUP,
            1_000,
            signal,
            Gate::test(false, false, POST_BOT_JUDGE_SECS),
        ) {
            Plan::Answer(answer) => assert_eq!(answer.trigger, trigger),
            other => panic!("{signal:?} should answer, got {other:?}"),
        }
    }
}

#[test]
fn name_hit_needs_automatic_door() {
    let mut book = ParticipationBook::default();
    book.entry(
        GROUP,
        1_000,
        member(1_000, "肥鱼在吗", "m1"),
        Signal::NameHit,
    );
    assert!(matches!(
        book.plan(
            GROUP,
            1_000,
            Signal::NameHit,
            Gate::test(false, false, POST_BOT_JUDGE_SECS)
        ),
        Plan::Ignore(Ignore::Disabled)
    ));
    match book.plan(
        GROUP,
        1_000,
        Signal::NameHit,
        Gate::test(true, false, POST_BOT_JUDGE_SECS),
    ) {
        Plan::Answer(answer) => assert_eq!(answer.trigger, Trigger::NameHit),
        other => panic!("NameHit with auto on should answer, got {other:?}"),
    }
}

#[test]
fn same_person_long_followup_is_considered_at_zero_willingness() {
    let mut book = ParticipationBook::default();
    book.entry_from(
        GROUP,
        1000,
        member(1000, "在吗", "root"),
        Signal::Addressed,
        Some("actual-a"),
    );
    book.record_reply(
        GROUP,
        1001,
        Trigger::Mention,
        Purpose::Conversation,
        "root",
        "在",
    );
    book.clear_post_bot(GROUP);
    book.entry_from(
        GROUP,
        1010,
        member(1010, "我还想继续请教刚才的很长一个问题", "long"),
        Signal::Skip,
        Some("actual-a"),
    );
    let mut gate = Gate::test(true, true, 120);
    gate.talk = Talk::new(0).unwrap();
    gate.roll = 0.99;
    let Plan::AskJudge(view) = book.plan(GROUP, 1010, Signal::Skip, gate) else {
        panic!("valid continuation must reach recipient judgement")
    };
    assert_eq!(view.trigger, Trigger::Continue);
    assert_eq!(view.sampled_p, 0.0);
    assert!(view.followup);
}

#[test]
fn a_live_notice_joins_the_transcript_but_is_not_a_turn() {
    let mut book = after_our_reply(1_000);
    book.note_notice(
        GROUP,
        1_010,
        "🟢 Kamito 开播了：今晚玩什么",
        "live:kamito:2026-10-29T12:00:00Z",
    );
    // The notice is in the transcript the judge reads…
    let snapshot = book.judge_snapshot(GROUP, 1_011);
    assert!(
        snapshot
            .log
            .iter()
            .any(|line| line.notice && line.text.contains("Kamito")),
        "{:?}",
        snapshot.log
    );
    // …but it is not the bot's conversational turn, so a short line after
    // it is not a Continue.
    book.entry(
        GROUP,
        1_011,
        member(1_011, "可爱", "m-notice"),
        Signal::Skip,
    );
    assert!(!is_continue(&book.plan(
        GROUP,
        1_011,
        Signal::Skip,
        Gate::test(true, false, POST_BOT_JUDGE_SECS)
    )));
}

#[test]
fn other_people_do_not_extend_or_steal_the_continuation() {
    let mut book = ParticipationBook::default();
    book.entry_from(
        GROUP,
        1000,
        member(1000, "在吗", "root"),
        Signal::Addressed,
        Some("actual-a"),
    );
    book.record_reply(
        GROUP,
        1001,
        Trigger::Mention,
        Purpose::Conversation,
        "root",
        "在",
    );
    book.clear_post_bot(GROUP);
    book.entry_from(
        GROUP,
        1010,
        member(1010, "别的话题", "other"),
        Signal::Skip,
        Some("actual-b"),
    );
    let mut gate = Gate::test(true, true, 120);
    gate.talk = Talk::new(0).unwrap();
    assert!(matches!(
        book.plan(GROUP, 1010, Signal::Skip, gate),
        Plan::Ignore(Ignore::Sampled(0.0))
    ));
    assert_eq!(
        book.groups[GROUP].continuation.as_ref().unwrap().replied_at,
        1001
    );
    book.entry_from(
        GROUP,
        1020,
        member(1020, "我继续问之前那件事情", "follow"),
        Signal::Skip,
        Some("actual-a"),
    );
    let mut gate = Gate::test(true, true, 120);
    gate.talk = Talk::new(0).unwrap();
    assert!(matches!(
        book.plan(GROUP, 1020, Signal::Skip, gate),
        Plan::AskJudge(_)
    ));
}

#[test]
fn continuation_expires_at_original_ttl_or_missing_identity() {
    for (at, keep_identity, expected) in [
        (1121, true, true),
        (1122, true, false),
        (1010, false, false),
    ] {
        let mut book = ParticipationBook::default();
        book.entry_from(
            GROUP,
            1000,
            member(1000, "在吗", "root"),
            Signal::Addressed,
            Some("actual-a"),
        );
        book.record_reply(
            GROUP,
            1001,
            Trigger::Mention,
            Purpose::Conversation,
            "root",
            "在",
        );
        book.clear_post_bot(GROUP);
        if !keep_identity {
            book.groups.get_mut(GROUP).unwrap().identities.0.clear();
        }
        book.entry_from(
            GROUP,
            at,
            member(at, "接着解释这个问题", "follow"),
            Signal::Skip,
            Some("actual-a"),
        );
        let mut gate = Gate::test(true, true, 120);
        gate.talk = Talk::new(0).unwrap();
        assert_eq!(
            matches!(book.plan(GROUP, at, Signal::Skip, gate), Plan::AskJudge(_)),
            expected
        );
    }
}

#[test]
fn continuation_renews_only_after_a_real_answer_and_semantic_no_ends_it() {
    let mut book = ParticipationBook::default();
    book.entry_from(
        GROUP,
        1000,
        member(1000, "在吗", "root"),
        Signal::Addressed,
        Some("actual-a"),
    );
    book.record_reply(
        GROUP,
        1001,
        Trigger::Mention,
        Purpose::Conversation,
        "root",
        "在",
    );
    for step in 1..=4 {
        let at = 1001 + step * 20;
        let id = format!("follow-{step}");
        book.entry_from(
            GROUP,
            at,
            member(at, "继续解释后面的内容", &id),
            Signal::Skip,
            Some("actual-a"),
        );
        book.clear_post_bot(GROUP);
        let mut gate = Gate::test(true, true, 120);
        gate.talk = Talk::new(0).unwrap();
        assert!(matches!(
            book.plan(GROUP, at, Signal::Skip, gate),
            Plan::AskJudge(_)
        ));
        book.record_reply(
            GROUP,
            at,
            Trigger::Continue,
            Purpose::Conversation,
            &id,
            "继续答",
        );
        assert_eq!(
            book.groups[GROUP].continuation.as_ref().unwrap().replied_at,
            at
        );
    }
    book.entry_from(
        GROUP,
        1100,
        member(1100, "谢谢哈哈", "end"),
        Signal::Skip,
        Some("actual-a"),
    );
    book.judged_recipient(GROUP, "end", 1100, false, Purpose::Conversation);
    assert!(book.groups[GROUP].continuation.is_none());
}

#[test]
fn continue_needs_a_bot_line_and_not_a_sticker() {
    // No bot line yet: a short line after a short line is not a follow-up.
    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "嗯", "m1"), Signal::Skip);
    book.entry(GROUP, 1_001, member(1_001, "可爱", "m2"), Signal::Skip);
    assert!(!is_continue(&book.plan(
        GROUP,
        1_001,
        Signal::Skip,
        Gate::test(true, false, POST_BOT_JUDGE_SECS)
    )));

    // A sticker is never a continuation even after our own line.
    let mut book = after_our_reply_clear_arm(1_000);
    book.entry(GROUP, 1_010, sticker(1_010, "s1"), Signal::Skip);
    assert!(!is_continue(&book.plan(
        GROUP,
        1_010,
        Signal::Skip,
        Gate::test(true, false, POST_BOT_JUDGE_SECS)
    )));
}

#[test]
fn a_short_reply_to_a_third_party_is_not_a_continuation_of_the_bot() {
    let mut book = after_our_reply_clear_arm(1_000);
    let line = member(1_010, "你也太菜", "m1").quoting(Some(Quoted {
        text: "我打得不错".into(),
        ours: false,
    }));
    book.entry(GROUP, 1_010, line, Signal::Skip);
    assert!(matches!(
        book.plan(
            GROUP,
            1_010,
            Signal::Skip,
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
        ),
        Plan::Ignore(Ignore::JudgeOff)
    ));
    let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
    gate.roll = 0.9;
    assert!(
        matches!(book.plan(GROUP, 1_010, Signal::Skip, gate), Plan::Ignore(Ignore::Sampled(p)) if p < 1.0)
    );
}

#[test]
fn no_cold_gap_or_named_probability_bypass_remains() {
    let mut book = ParticipationBook::default();
    book.note_sent(GROUP, 1000, Trigger::Mention, "前一句");
    book.clear_post_bot(GROUP);
    book.entry(
        GROUP,
        1001,
        member(1001, "普通长消息", "candidate"),
        Signal::Skip,
    );
    assert!(matches!(
        book.plan(GROUP, 1001, Signal::Skip, Gate::test(true, true, 120)),
        Plan::AskJudge(_)
    ));
    let mut gate = Gate::test(true, true, 120);
    gate.talk = Talk::new(0).unwrap();
    gate.roll = 0.8;
    let Plan::AskJudge(view) = book.plan(GROUP, 1001, Signal::NameHit, gate) else {
        panic!("name is worth judging")
    };
    assert!(matches!(
        book.can_answer_judged(
            GROUP,
            1001,
            Talk::new(0).unwrap(),
            Purpose::Interjection,
            Some(view.sampling)
        ),
        Err(Ignore::Sampled(0.0))
    ));
    assert!(book
        .can_answer_judged(
            GROUP,
            1001,
            Talk::new(0).unwrap(),
            Purpose::Conversation,
            Some(view.sampling)
        )
        .is_ok());
}

#[test]
fn one_sticker_may_answer_and_the_rest_of_the_run_may_not() {
    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "@bot", "m0"), Signal::Addressed);
    book.entry(GROUP, 1_001, sticker(1_001, "s1"), Signal::Skip);
    // The first sticker is not suppressed by the streak itself.
    assert!(!matches!(
        book.plan(
            GROUP,
            1_001,
            Signal::Skip,
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
        ),
        Plan::Ignore(Ignore::Sticker)
    ));
    book.entry(GROUP, 1_002, sticker(1_002, "s2"), Signal::Skip);
    assert!(matches!(
        book.plan(
            GROUP,
            1_002,
            Signal::Skip,
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
        ),
        Plan::Ignore(Ignore::Sticker)
    ));
    // An addressed sticker is a new joke and resets the run.
    book.entry(GROUP, 1_003, sticker(1_003, "s3"), Signal::Addressed);
    book.entry(GROUP, 1_004, sticker(1_004, "s4"), Signal::Skip);
    assert!(!matches!(
        book.plan(
            GROUP,
            1_004,
            Signal::Skip,
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
        ),
        Plan::Ignore(Ignore::Sticker)
    ));
}

#[test]
fn disabling_automatic_messages_clears_the_continuation_anchor() {
    let mut book = ParticipationBook::default();
    book.entry_from(
        GROUP,
        1000,
        member(1000, "在吗", "root"),
        Signal::Addressed,
        Some("actual-a"),
    );
    book.record_reply(
        GROUP,
        1001,
        Trigger::Mention,
        Purpose::Conversation,
        "root",
        "在",
    );
    book.clear_post_bot(GROUP);
    book.entry_from(
        GROUP,
        1010,
        member(1010, "继续解释这个问题", "follow"),
        Signal::Skip,
        Some("actual-a"),
    );
    assert!(matches!(
        book.plan(GROUP, 1010, Signal::Skip, Gate::test(false, true, 120)),
        Plan::Ignore(Ignore::Disabled)
    ));
    assert!(book.groups[GROUP].continuation.is_none());
    let mut gate = Gate::test(true, true, 120);
    gate.talk = Talk::new(0).unwrap();
    assert!(matches!(
        book.plan(GROUP, 1010, Signal::Skip, gate),
        Plan::Ignore(Ignore::Sampled(0.0))
    ));
}

#[test]
fn the_automatic_door_off_ignores_a_line_no_one_addressed() {
    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "@bot", "m0"), Signal::Addressed);
    book.entry(
        GROUP,
        1_001,
        member(1_001, "今晚直播吗", "m1"),
        Signal::TopicHit,
    );
    assert!(matches!(
        book.plan(
            GROUP,
            1_001,
            Signal::TopicHit,
            Gate::test(false, true, POST_BOT_JUDGE_SECS)
        ),
        Plan::Ignore(Ignore::Disabled)
    ));
}

#[test]
fn with_the_judge_off_a_topic_or_the_dice_still_answers() {
    let mut book = ParticipationBook::default();
    book.entry(
        GROUP,
        1_000,
        member(1_000, "今晚直播", "m1"),
        Signal::TopicHit,
    );
    assert!(matches!(
        book.plan(
            GROUP,
            1_000,
            Signal::TopicHit,
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
        ),
        Plan::Answer(Answer {
            trigger: Trigger::TopicHit,
            ..
        })
    ));

    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "@bot", "m0"), Signal::Addressed);
    book.entry(GROUP, 1_001, member(1_001, "哈哈", "m1"), Signal::Chance);
    assert!(matches!(
        book.plan(
            GROUP,
            1_001,
            Signal::Chance,
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
        ),
        Plan::Answer(Answer {
            trigger: Trigger::Chance,
            ..
        })
    ));

    // A bare Skip has nothing left to open it.
    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "@bot", "m0"), Signal::Addressed);
    book.entry(GROUP, 1_001, member(1_001, "随便说说", "m1"), Signal::Skip);
    assert!(matches!(
        book.plan(
            GROUP,
            1_001,
            Signal::Skip,
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
        ),
        Plan::Ignore(Ignore::JudgeOff)
    ));
}

#[test]
fn the_judge_sees_the_transcript_and_our_last_line() {
    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "第一句", "m1"), Signal::Skip);
    book.observe_other_bot(GROUP, 1_001, LogLine::other_bot(1_001, "别的bot说话", "b1"));
    book.entry(GROUP, 1_002, member(1_002, "@bot", "m2"), Signal::Addressed);
    book.note_sent(GROUP, 1_002, Trigger::Mention, "在");

    let snapshot = book.judge_snapshot(GROUP, 1_010);
    assert_eq!(snapshot.now, 1_010);
    assert_eq!(snapshot.log.len(), 4);
    assert_eq!(snapshot.log[0].text, "第一句");
    assert_eq!(snapshot.log[1].speaker, Speaker::OtherBot);
    assert_eq!(snapshot.ours.as_deref(), Some("在"));
    assert_eq!(snapshot.ours_age_secs, Some(8));
    assert_eq!(snapshot.unasked_streak, 0);
}

#[test]
fn other_bots_do_not_move_attention_the_streak_or_the_mute() {
    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "第一句", "m1"), Signal::Skip);
    book.observe_other_bot(GROUP, 1_001, LogLine::other_bot(1_001, "闭嘴", "b1"));
    assert_eq!(book.mute_until(GROUP), None);
    assert!(close(attention_of(&book, 1_001), ATTENTION_BASELINE));
    // And the other bot's line is what sits between us and a candidate.
    book.entry(GROUP, 1_002, member(1_002, "嗯", "m2"), Signal::Skip);
    assert!(!is_continue(&book.plan(
        GROUP,
        1_002,
        Signal::Skip,
        Gate::test(true, false, POST_BOT_JUDGE_SECS)
    )));
}

#[test]
fn one_line_seen_twice_is_recorded_once_and_keeps_its_stop_flag() {
    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "闭嘴", "same-id"), Signal::Skip);
    // The ordinary group event follows the `@` event for the same message.
    let entry = book.entry(
        GROUP,
        1_000,
        member(1_000, "闭嘴", "same-id"),
        Signal::Addressed,
    );
    assert_eq!(
        entry,
        Entry::Muted {
            until: 1_600,
            requested: true
        }
    );
    assert_eq!(book.judge_snapshot(GROUP, 1_000).log.len(), 1);
}

#[test]
fn lines_during_a_mute_do_not_lift_attention() {
    let mut book = ParticipationBook::default();
    book.entry(
        GROUP,
        1_000,
        member(1_000, "@bot 闭嘴", "m0"),
        Signal::Addressed,
    );
    // The group keeps calling during the ten minutes; every call is muted.
    for step in 0..5 {
        let at = 1_010 + step * 100;
        let id = format!("m{}", step + 1);
        let entry = book.entry(GROUP, at, member(at, "@bot 在吗", &id), Signal::Addressed);
        assert!(
            matches!(
                entry,
                Entry::Muted {
                    requested: false,
                    ..
                }
            ),
            "{entry:?}"
        );
    }
    assert!(attention_of(&book, 1_599) < ATTENTION_BASELINE);
    let plan = book.plan(
        GROUP,
        1_600,
        Signal::Skip,
        Gate::test(true, true, POST_BOT_JUDGE_SECS),
    );
    assert!(
        matches!(plan, Plan::AskJudge(_)),
        "mute expiry allows sampling: {plan:?}"
    );
}

#[test]
fn a_duplicate_delivery_charges_attention_once() {
    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "@bot", "m1"), Signal::Addressed);
    book.entry(GROUP, 1_000, member(1_000, "@bot", "m1"), Signal::Addressed);
    assert!(close(attention_of(&book, 1_000), 0.50));
    assert_eq!(book.judge_snapshot(GROUP, 1_000).log.len(), 1);
    assert_eq!(book.groups.get(GROUP).unwrap().unasked_streak, 0);
}

#[test]
fn a_duplicate_sticker_does_not_advance_the_streak() {
    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, sticker(1_000, "s1"), Signal::Skip);
    book.entry(GROUP, 1_000, sticker(1_000, "s1"), Signal::Skip);
    assert_eq!(book.groups.get(GROUP).unwrap().sticker_streak, 1);
    // A genuinely new sticker still advances it.
    book.entry(GROUP, 1_001, sticker(1_001, "s2"), Signal::Skip);
    assert_eq!(book.groups.get(GROUP).unwrap().sticker_streak, 2);
}

#[test]
fn a_duplicate_stop_does_not_keep_extending_the_mute() {
    let mut book = ParticipationBook::default();
    book.entry(GROUP, 1_000, member(1_000, "闭嘴", "m1"), Signal::Addressed);
    let entry = book.entry(GROUP, 1_100, member(1_100, "闭嘴", "m1"), Signal::Addressed);
    assert_eq!(
        entry,
        Entry::Muted {
            until: 1_600,
            requested: false
        }
    );
    assert_eq!(book.mute_until(GROUP), Some(1_600));
}

#[test]
fn a_reply_appends_the_bot_line_and_moves_nothing_that_was_not_sent() {
    let mut book = ParticipationBook::default();
    // The lift opens the judge without sending anything.
    book.entry(
        GROUP,
        1_000,
        member(1_000, "今晚直播", "m0"),
        Signal::TopicHit,
    );
    let before = book.judge_snapshot(GROUP, 1_000);
    assert_eq!(before.log.len(), 1);
    assert_eq!(before.ours, None);
    assert!(book
        .can_answer_judged(GROUP, 1_000, Talk::default(), Purpose::Conversation, None)
        .is_ok());
    // Deciding still has not written a line of ours.
    assert_eq!(book.judge_snapshot(GROUP, 1_000).log.len(), 1);

    book.note_sent(GROUP, 1_000, Trigger::Mention, "在");
    let snapshot = book.judge_snapshot(GROUP, 1_000);
    assert_eq!(snapshot.log.len(), 2);
    assert_eq!(snapshot.log[1].speaker, Speaker::Bot);
    assert_eq!(snapshot.log[1].text, "在");
    assert_eq!(snapshot.ours.as_deref(), Some("在"));
    assert_eq!(snapshot.ours_age_secs, Some(0));
    assert_eq!(snapshot.unasked_streak, 0);
}

#[test]
fn every_actual_reply_suppresses_later_interjections_once() {
    for purpose in [Purpose::Conversation, Purpose::Interjection] {
        let mut book = ParticipationBook::default();
        book.record_reply(
            GROUP,
            1000,
            Trigger::Judged,
            purpose,
            "source",
            "一条逻辑回复",
        );
        assert!(close(book.judge_snapshot(GROUP, 1000).fatigue, 0.2));
        assert_eq!(book.snapshot(1000).groups[0].metrics.replies, 1);
        assert!(
            sample(
                false,
                120,
                book.judge_snapshot(GROUP, 1000).fatigue,
                Talk::default()
            ) < 0.5
        );
    }
}

#[test]
fn confirmed_conversations_are_not_cut_by_old_social_caps() {
    let mut book = ParticipationBook::default();
    for step in 0..21 {
        let now = 1000 + step * 10;
        assert!(book
            .can_answer_judged(
                GROUP,
                now,
                Talk::new(0).unwrap(),
                Purpose::Conversation,
                None
            )
            .is_ok());
        book.record_reply(
            GROUP,
            now,
            Trigger::Judged,
            Purpose::Conversation,
            "source",
            "回复",
        );
    }
    assert_eq!(book.snapshot(1210).groups[0].metrics.replies, 21);
    assert!(book.judge_snapshot(GROUP, 1210).fatigue > 0.9);
}

#[test]
fn high_density_still_considers_names_but_does_not_approve_interjections() {
    let mut book = ParticipationBook::default();
    for step in 0..5 {
        book.note_sent(GROUP, 1000 + step, Trigger::Mention, "回复");
    }
    book.entry(
        GROUP,
        1005,
        member(1005, "叫机器人名字", "name"),
        Signal::NameHit,
    );
    let mut gate = Gate::test(true, true, 120);
    gate.roll = 0.8;
    let Plan::AskJudge(view) = book.plan(GROUP, 1005, Signal::NameHit, gate) else {
        panic!("must ask recipient")
    };
    assert!(book
        .can_answer_judged(
            GROUP,
            1005,
            Talk::default(),
            Purpose::Conversation,
            Some(view.sampling)
        )
        .is_ok());
    assert!(matches!(
        book.can_answer_judged(
            GROUP,
            1005,
            Talk::default(),
            Purpose::Interjection,
            Some(view.sampling)
        ),
        Err(Ignore::Sampled(_))
    ));
}

#[test]
fn sampling_and_judgements_do_not_create_social_pressure() {
    let mut book = ParticipationBook::default();
    book.entry(
        GROUP,
        1000,
        member(1000, "随便说说", "candidate"),
        Signal::Skip,
    );
    let mut gate = Gate::test(true, true, 120);
    gate.roll = 1.0;
    assert!(matches!(
        book.plan(GROUP, 1000, Signal::Skip, gate),
        Plan::Ignore(Ignore::Sampled(_))
    ));
    assert!(book
        .can_answer_judged(GROUP, 1000, Talk::default(), Purpose::Conversation, None)
        .is_ok());
    assert_eq!(book.judge_snapshot(GROUP, 1000).fatigue, 0.0);
    assert_eq!(book.snapshot(1000).groups[0].metrics.replies, 0);
}

#[test]
fn late_interjection_reuses_its_roll_under_stricter_density_and_mute() {
    let mut book = ParticipationBook::default();
    book.entry(
        GROUP,
        1000,
        member(1000, "普通消息", "candidate"),
        Signal::Skip,
    );
    let saved = Sampling {
        roll: 0.4,
        probability: 0.5,
        informative: false,
    };
    assert!(book
        .can_answer_judged(
            GROUP,
            1000,
            Talk::default(),
            Purpose::Interjection,
            Some(saved)
        )
        .is_ok());
    book.note_sent(GROUP, 1000, Trigger::Mention, "其他回复");
    assert!(matches!(
        book.can_answer_judged(
            GROUP,
            1001,
            Talk::default(),
            Purpose::Interjection,
            Some(saved)
        ),
        Err(Ignore::Sampled(_))
    ));
    assert!(book
        .can_answer_judged(
            GROUP,
            1001,
            Talk::default(),
            Purpose::Conversation,
            Some(saved)
        )
        .is_ok());
    book.entry(GROUP, 1002, member(1002, "闭嘴", "stop"), Signal::Addressed);
    assert!(matches!(
        book.can_answer_judged(GROUP, 1002, Talk::default(), Purpose::Conversation, None),
        Err(Ignore::Muted(_))
    ));
}

#[test]
fn the_unasked_streak_rises_on_proactive_sends_and_resets_on_a_call() {
    let mut book = ParticipationBook::default();
    book.note_sent(GROUP, 1_000, Trigger::Continue, "嗯");
    assert_eq!(book.judge_snapshot(GROUP, 1_000).unasked_streak, 1);
    book.note_sent(GROUP, 1_001, Trigger::Judged, "哦");
    assert_eq!(book.judge_snapshot(GROUP, 1_001).unasked_streak, 2);
    book.note_sent(GROUP, 1_002, Trigger::Mention, "在");
    assert_eq!(book.judge_snapshot(GROUP, 1_002).unasked_streak, 0);
    // An addressed line also ends the burst.
    book.note_sent(GROUP, 1_003, Trigger::Chance, "嗯？");
    book.entry(GROUP, 1_004, member(1_004, "@bot", "m1"), Signal::Addressed);
    assert_eq!(book.judge_snapshot(GROUP, 1_004).unasked_streak, 0);
}

#[test]
fn a_known_group_snapshot_is_empty_and_at_baseline() {
    let book = ParticipationBook::default();
    let snapshot = book.judge_snapshot("never-seen", 1_000);
    assert_eq!(snapshot.now, 1_000);
    assert!(snapshot.log.is_empty());
    assert_eq!(snapshot.ours, None);
    assert_eq!(snapshot.ours_age_secs, None);
    assert!(close(snapshot.attention, ATTENTION_BASELINE));
    assert_eq!(snapshot.fatigue, 0.0);
    assert_eq!(snapshot.unasked_streak, 0);
}

#[test]
fn gate_process_trace_tracks_stage_and_revision() {
    let mut book = ParticipationBook::default();
    book.note_decision(
        GROUP,
        1_000,
        "m1",
        Some(Trigger::Mention),
        false,
        None,
        None,
        DecisionOutcome::Pending,
        false,
        false,
    );
    let view = book.snapshot(1_000);
    let process = view.decisions[0].process.as_ref().expect("process");
    assert_eq!(process.stage, ProcessStage::Reply);
    assert_eq!(process.activity, ProcessActivity::Generating);
    assert_eq!(process.revision, 1);
    assert!(process
        .path
        .iter()
        .any(|step| step.stage == ProcessStage::Jev && step.status == PathStatus::Skipped));
    let trace = process.trace_id.clone();
    book.note_activity(
        GROUP,
        1_001,
        "m1",
        ProcessStage::Reply,
        ProcessActivity::Sending,
    );
    book.note_decision(
        GROUP,
        1_002,
        "m1",
        Some(Trigger::Mention),
        false,
        None,
        None,
        DecisionOutcome::Sent,
        false,
        false,
    );
    let view = book.snapshot(1_002);
    let process = view.decisions[0].process.as_ref().expect("process");
    assert_eq!(process.trace_id, trace);
    assert!(process.revision >= 2);
    assert_eq!(process.activity, ProcessActivity::Terminal);
    assert_eq!(process.stage, ProcessStage::Reply);
    assert!(process.finished_at.is_some());
}

#[test]
fn note_sent_arms_post_bot_and_skip_forces_ask_judge() {
    let mut book = after_our_reply(1_000);
    assert!(book.is_post_bot_armed(GROUP, 1_000, POST_BOT_JUDGE_SECS));
    book.entry(
        GROUP,
        1_010,
        member(1_010, "随便说说吧", "m1"),
        Signal::Skip,
    );
    assert!(matches!(
        book.plan(
            GROUP,
            1_010,
            Signal::Skip,
            Gate::test(true, true, POST_BOT_JUDGE_SECS)
        ),
        Plan::AskJudge(_)
    ));
    // Arm still set until Jev completes (caller consumes).
    assert!(book.is_post_bot_armed(GROUP, 1_010, POST_BOT_JUDGE_SECS));
    book.consume_post_bot_at(GROUP, 1_000);
    assert!(!book.is_post_bot_armed(GROUP, 1_010, POST_BOT_JUDGE_SECS));
}

#[test]
fn note_notice_arms_post_bot_like_note_sent() {
    let mut book = ParticipationBook::default();
    book.note_notice(GROUP, 1_000, "🟢 开播了", "notice-1");
    assert!(book.is_post_bot_armed(GROUP, 1_000, POST_BOT_JUDGE_SECS));
    book.entry(GROUP, 1_010, member(1_010, "今晚看吗", "m1"), Signal::Skip);
    assert!(matches!(
        book.plan(
            GROUP,
            1_010,
            Signal::Skip,
            Gate::test(true, true, POST_BOT_JUDGE_SECS)
        ),
        Plan::AskJudge(_)
    ));
}

#[test]
fn continue_when_armed_does_not_direct_answer() {
    let mut book = after_our_reply(1_000);
    book.entry(GROUP, 1_010, member(1_010, "可爱", "m1"), Signal::Skip);
    let plan = book.plan(
        GROUP,
        1_010,
        Signal::Skip,
        Gate::test(true, true, POST_BOT_JUDGE_SECS),
    );
    assert!(
        matches!(plan, Plan::AskJudge(_)),
        "armed Continue must AskJudge, got {plan:?}"
    );
    assert!(!is_continue(&plan));
}

#[test]
fn a_post_bot_arm_never_bypasses_zero_for_a_judged_interjection() {
    let mut book = after_our_reply(1000);
    book.entry(GROUP, 1010, member(1010, "随便说说", "next"), Signal::Skip);
    let mut gate = Gate::test(true, true, 120);
    gate.talk = Talk::new(0).unwrap();
    gate.roll = 0.7;
    let Plan::AskJudge(view) = book.plan(GROUP, 1010, Signal::Skip, gate) else {
        panic!("post-bot candidate")
    };
    assert!(matches!(
        book.can_answer_judged(
            GROUP,
            1010,
            Talk::new(0).unwrap(),
            Purpose::Interjection,
            Some(view.sampling)
        ),
        Err(Ignore::Sampled(0.0))
    ));
}

#[test]
fn mention_when_armed_answers_and_clears_arm() {
    let mut book = after_our_reply(1_000);
    book.entry(
        GROUP,
        1_010,
        member(1_010, "@bot 在吗", "m1"),
        Signal::Addressed,
    );
    assert!(matches!(
        book.plan(
            GROUP,
            1_010,
            Signal::Addressed,
            Gate::test(true, true, POST_BOT_JUDGE_SECS)
        ),
        Plan::Answer(Answer {
            trigger: Trigger::Mention,
            ..
        })
    ));
    assert!(!book.is_post_bot_armed(GROUP, 1_010, POST_BOT_JUDGE_SECS));
}

#[test]
fn post_bot_ttl_expiry_clears_arm_without_force() {
    let mut book = after_our_reply(1_000);
    assert!(book.is_post_bot_armed(GROUP, 1_000, POST_BOT_JUDGE_SECS));
    // 121s later: expired (> 120).
    assert!(book.expire_post_bot(GROUP, 1_121, POST_BOT_JUDGE_SECS));
    assert!(!book.is_post_bot_armed(GROUP, 1_121, POST_BOT_JUDGE_SECS));
    // Far enough that attention has decayed below the gate (half-life 240s).
    book.entry(
        GROUP,
        1_500,
        member(1_500, "随便说说吧", "m1"),
        Signal::Skip,
    );
    let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
    gate.roll = 0.99;
    assert!(
        matches!(book.plan(GROUP, 1_500, Signal::Skip, gate), Plan::Ignore(Ignore::Sampled(p)) if p < 1.0)
    );
}

#[test]
fn second_outbound_refreshes_armed_at() {
    let mut book = after_our_reply(1_000);
    assert_eq!(book.post_bot_armed_at(GROUP), Some(1_000));
    book.note_sent(GROUP, 1_050, Trigger::Mention, "又来");
    assert_eq!(book.post_bot_armed_at(GROUP), Some(1_050));
    // Stale consume from the first arm must not clear the refreshed one.
    book.consume_post_bot_at(GROUP, 1_000);
    assert!(book.is_post_bot_armed(GROUP, 1_050, POST_BOT_JUDGE_SECS));
    book.consume_post_bot_at(GROUP, 1_050);
    assert!(!book.is_post_bot_armed(GROUP, 1_050, POST_BOT_JUDGE_SECS));
}

#[test]
fn a_stop_clears_conversation_arms_before_any_later_input() {
    let mut book = after_our_reply(1_000);
    // Stop request mutes; entry returns Muted (worker would stop — R10).
    let entry = book.entry(GROUP, 1_010, member(1_010, "闭嘴", "m1"), Signal::Addressed);
    assert!(matches!(
        entry,
        Entry::Muted {
            requested: true,
            ..
        }
    ));
    assert!(!book.is_post_bot_armed(GROUP, 1_010, POST_BOT_JUDGE_SECS));
    // plan while muted still does not clear (and returns Muted).
    assert!(matches!(
        book.plan(
            GROUP,
            1_010,
            Signal::Skip,
            Gate::test(true, true, POST_BOT_JUDGE_SECS)
        ),
        Plan::Ignore(Ignore::Muted(_))
    ));
    assert!(!book.is_post_bot_armed(GROUP, 1_010, POST_BOT_JUDGE_SECS));
}

#[test]
fn capture_followup_latest_one_supersedes_without_touching_post_bot() {
    let mut book = after_our_reply(1_000);
    assert!(book.is_post_bot_armed(GROUP, 1_000, POST_BOT_JUDGE_SECS));
    assert!(!book.capture_followup(
        GROUP,
        1_010,
        "b1",
        "第一句",
        Signal::Skip,
        None,
        None,
        None,
        None,
        None,
    ));
    assert!(book.has_followup(GROUP));
    assert!(book.capture_followup(
        GROUP,
        1_020,
        "b2",
        "最新一句",
        Signal::NameHit,
        Some("alice"),
        None,
        None,
        None,
        None,
    ));
    // D2: coalesce/supersede never consumes the arm.
    assert!(book.is_post_bot_armed(GROUP, 1_020, POST_BOT_JUDGE_SECS));
    let slot = book
        .take_followup(GROUP, 1_020, POST_BOT_JUDGE_SECS)
        .expect("not expired")
        .expect("slot");
    assert_eq!(slot.msg_id, "b2");
    assert_eq!(slot.text, "最新一句");
    assert_eq!(slot.signal, Signal::NameHit);
    assert!(!book.has_followup(GROUP));
    assert!(book.is_post_bot_armed(GROUP, 1_020, POST_BOT_JUDGE_SECS));
}

#[test]
fn followup_ttl_expires_without_returning_slot() {
    let mut book = ParticipationBook::default();
    book.capture_followup(
        GROUP,
        1_000,
        "b1",
        "过期句",
        Signal::Skip,
        None,
        None,
        None,
        None,
        None,
    );
    assert!(book
        .take_followup(GROUP, 1_121, POST_BOT_JUDGE_SECS)
        .is_err());
    assert!(!book.has_followup(GROUP));
}

#[test]
fn force_jev_once_asks_judge_and_then_returns_to_sampling() {
    let mut book = after_our_reply_clear_arm(1_000);
    book.entry(
        GROUP,
        1_010,
        member(1_010, "这是一条超过八字的普通消息", "m1"),
        Signal::Skip,
    );
    book.arm_force_jev_once(GROUP, 1_010);
    let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
    gate.roll = 0.9;
    assert!(
        matches!(book.plan(GROUP, 1_010, Signal::Skip, gate), Plan::AskJudge(view) if view.sampled_p < 1.0)
    );
    let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
    gate.roll = 0.9;
    assert!(
        matches!(book.plan(GROUP, 1_011, Signal::Skip, gate), Plan::Ignore(Ignore::Sampled(p)) if p < 1.0)
    );
}

#[test]
fn drain_force_jev_still_runs_after_flight_consumed_arm() {
    let mut book = after_our_reply(1_000);
    book.consume_post_bot_at(GROUP, 1_000);
    assert!(!book.is_post_bot_armed(GROUP, 1_010, POST_BOT_JUDGE_SECS));
    book.entry(
        GROUP,
        1_010,
        member(1_010, "落地后再说", "m1"),
        Signal::TopicHit,
    );
    book.arm_force_jev_once(GROUP, 1_010);
    assert!(matches!(
        book.plan(
            GROUP,
            1_010,
            Signal::TopicHit,
            Gate::test(true, true, POST_BOT_JUDGE_SECS)
        ),
        Plan::AskJudge(_)
    ));
}

#[test]
fn learning_seals_sixty_four_events_or_substantive_idle_input() {
    let mut book = ParticipationBook::default();
    for i in 0..63 {
        book.entry(
            GROUP,
            1000,
            member(1000, "测试术语：明确的定义", &format!("m{i}")),
            Signal::Skip,
        );
    }
    assert!(book.take_consolidation(GROUP, 1089).is_none());
    book.entry(
        GROUP,
        1000,
        member(1000, "测试术语：明确的定义", "m62"),
        Signal::Addressed,
    );
    assert!(book.take_consolidation(GROUP, 1089).is_none());
    book.entry(
        GROUP,
        1000,
        member(1000, "另一个术语：明确的定义", "m63"),
        Signal::Skip,
    );
    let sealed = book.take_consolidation(GROUP, 1000).unwrap();
    assert_eq!(sealed.log.len(), 64);
    assert_eq!(sealed.received, 64);
    assert!(book.take_consolidation(GROUP, 1090).is_none());
    let mut idle = ParticipationBook::default();
    idle.entry(
        GROUP,
        1000,
        member(1000, "短词=解释", "short"),
        Signal::Skip,
    );
    assert!(idle.take_consolidation(GROUP, 1089).is_none());
    assert_eq!(idle.take_consolidation(GROUP, 1090).unwrap().log.len(), 1);

    let mut busy = ParticipationBook::default();
    for i in 0..64 {
        busy.entry(
            GROUP,
            1000,
            member(1000, "short conversation", &format!("noise{i}")),
            Signal::Skip,
        );
    }
    assert!(busy.take_consolidation(GROUP, 1000).is_none());
    busy.entry(
        GROUP,
        1000,
        member(1000, "status=ready", "definition"),
        Signal::Skip,
    );
    let sealed = busy.take_consolidation(GROUP, 1000).unwrap();
    assert_eq!(sealed.log.len(), 64);
    assert_eq!(sealed.received, 65);
    assert_eq!(sealed.log.last().unwrap().msg_id, "definition");
    assert!(busy.take_consolidation(GROUP, 1001).is_none());
    *sealed.admitted.lock().unwrap() = sealed.log.iter().map(|line| line.msg_id.clone()).collect();
    sealed
        .consumed
        .store(true, std::sync::atomic::Ordering::Release);
    busy.finish_consolidation(GROUP, &sealed, Err("unknown_dispatch"), 1001);
    assert_eq!(busy.snapshot(1001).groups[0].memory_status.pending, 1);
    assert!(busy.take_consolidation(GROUP, 1091).is_none());
}

#[test]
fn only_exact_admitted_input_is_consumed_including_failed_dispatch() {
    let mut book = ParticipationBook::default();
    for i in 0..171 {
        book.entry(
            GROUP,
            1000,
            member(1000, "测试活动：周六开展", &format!("m{i}")),
            Signal::Skip,
        );
    }
    let first = book.take_consolidation(GROUP, 1000).unwrap();
    assert_eq!(first.log.len(), 64);
    book.finish_consolidation(GROUP, &first, Err("before_dispatch"), 1001);
    assert_eq!(book.snapshot(1001).groups[0].memory_status.pending, 171);
    assert!(book.take_consolidation(GROUP, 1090).is_none());
    let next = book.take_consolidation(GROUP, 1091).unwrap();
    *next.admitted.lock().unwrap() = next
        .log
        .iter()
        .take(31)
        .map(|line| line.msg_id.clone())
        .collect();
    next.consumed
        .store(true, std::sync::atomic::Ordering::Release);
    book.entry(
        GROUP,
        1092,
        member(1092, "新到达消息：保留", "new"),
        Signal::Skip,
    );
    book.finish_consolidation(GROUP, &next, Err("unknown_dispatch"), 1093);
    assert_eq!(book.snapshot(1093).groups[0].memory_status.pending, 141);
    let remaining = book.take_consolidation(GROUP, 1183).unwrap();
    assert_eq!(remaining.log.first().unwrap().msg_id, "m31");
    assert!(!remaining.log.iter().any(|line| line.msg_id == "m0"));
}

#[test]
fn social_silence_preserves_learning_without_allowing_participation() {
    let mut book = ParticipationBook::default();
    book.entry(
        GROUP,
        1_000,
        member(1_000, "别说话了", "stop"),
        Signal::Addressed,
    );
    for index in 0..20 {
        book.entry(
            GROUP,
            1_001,
            member(
                1_001,
                "新赛季：周六开始，维护时延期",
                &format!("silent-{index}"),
            ),
            Signal::Skip,
        );
    }
    assert!(book.mute_until(GROUP).is_some_and(|until| until > 1_002));
    assert!(matches!(
        book.plan(
            GROUP,
            1_002,
            Signal::Addressed,
            Gate::test(true, true, POST_BOT_JUDGE_SECS)
        ),
        Plan::Ignore(_)
    ));
    assert!(book.take_consolidation(GROUP, 1_002).is_none());
    let window = book.take_consolidation(GROUP, 1_092).unwrap();
    assert!(window.log.iter().any(|line| line.msg_id == "silent-19"));
}

#[test]
fn operational_observations_stay_ineligible_when_a_member_duplicate_arrives() {
    let mut book = ParticipationBook::default();
    book.note_notice(GROUP, 1_000, "活动通知：这是自动消息", "notice-first");
    book.observe_other_bot(
        GROUP,
        1_000,
        LogLine::other_bot(1_000, "机器人术语：自动生成", "other-first"),
    );
    book.observe_reply(
        GROUP,
        1_000,
        Trigger::Mention,
        Purpose::Conversation,
        "source",
        "助手输出：自动生成",
        "reply-first",
        false,
    );
    for id in ["notice-first", "other-first", "reply-first"] {
        book.entry(
            GROUP,
            1_001,
            member(1_001, "活动定义：不应由较弱的重复分类变成学习证据", id),
            Signal::Skip,
        );
    }
    book.entry(
        GROUP,
        1_001,
        member(1_001, "活动安排：周六举办，雨天延期", "human-only"),
        Signal::Skip,
    );
    let window = book.take_consolidation(GROUP, 1_092).unwrap();
    assert_eq!(window.log.len(), 1);
    assert_eq!(window.log[0].msg_id, "human-only");
}

#[test]
fn consolidation_resolves_observed_unambiguous_member_labels() {
    let mut book = ParticipationBook::default();
    let entries = [
        (1, Some("private-a"), Signal::Addressed),
        (2, Some("private-b"), Signal::NameHit),
        (3, Some("private-c"), Signal::Skip),
        (4, Some("collision-a"), Signal::Addressed),
        (4, Some("collision-b"), Signal::Skip),
        (0, None, Signal::Addressed),
    ];
    for (i, (tag, author, signal)) in entries.into_iter().enumerate() {
        let mut line = member(1_000, "测试活动：周六举办，雨天延期", &format!("m{i}"));
        line.speaker = Speaker::Member(tag);
        book.entry_from(GROUP, 1_000, line, signal, author);
    }
    let window = book.take_consolidation(GROUP, 1_600).unwrap();
    assert_eq!(window.speakers.len(), 3);
    assert_eq!(window.speakers["群友#001"], "private-a");
    assert_eq!(window.speakers["群友#002"], "private-b");
    assert_eq!(window.speakers["群友#003"], "private-c");
    assert!(!window.speakers.contains_key("群友#004"));
    let debug = format!("{window:?} {book:?}");
    for author in [
        "private-a",
        "private-b",
        "private-c",
        "collision-a",
        "collision-b",
    ] {
        assert!(
            !debug.contains(author),
            "RAM identities must have opaque Debug"
        );
    }
}
#[test]
fn continuation_uses_actual_identity_and_ends_on_quote_pruning_disable_or_owner_loss() {
    for cause in [
        "collision",
        "anonymous",
        "third_party",
        "pruned",
        "disabled",
        "owner",
    ] {
        let mut book = ParticipationBook::default();
        book.entry_from(
            GROUP,
            1000,
            member(1000, "在吗", "root"),
            Signal::Addressed,
            Some("actual-a"),
        );
        book.record_reply(
            GROUP,
            1001,
            Trigger::Mention,
            Purpose::Conversation,
            "root",
            "在",
        );
        book.clear_post_bot(GROUP);
        let mut line = member(1010, "继续刚刚的那个长问题", "follow");
        if cause == "third_party" {
            line = line.quoting(Some(Quoted {
                text: "第三方说的内容".into(),
                ours: false,
            }));
        }
        let author = match cause {
            "collision" => Some("actual-b"),
            "anonymous" => None,
            _ => Some("actual-a"),
        };
        // All lines deliberately use the same model-visible tag. Raw-map
        // identity remains decisive; the tag never authorizes continuation.
        book.entry_from(GROUP, 1010, line, Signal::Skip, author);
        if cause == "pruned" {
            book.groups
                .get_mut(GROUP)
                .unwrap()
                .identities
                .0
                .remove("root");
        }
        if cause == "owner" {
            book.retire_owner();
        }
        let mut gate = Gate::test(cause != "disabled", true, 120);
        gate.talk = Talk::new(0).unwrap();
        assert!(
            matches!(book.plan(GROUP, 1010, Signal::Skip, gate), Plan::Ignore(_)),
            "{cause}"
        );
        if matches!(cause, "third_party" | "pruned" | "disabled" | "owner") {
            assert!(book.groups[GROUP].continuation.is_none(), "{cause}");
        }
    }
}

#[test]
fn seeded_quiet_and_busy_replays_record_candidates_judgements_starts_and_sends() {
    fn replay(willingness: u8, hours: u64, gap: u64, seed: u64) -> (usize, usize, usize, usize) {
        let mut state = seed;
        let mut attention = Attention::new(1000);
        let mut heard = VecDeque::new();
        let mut candidates = 0;
        let mut judgements = 0;
        let mut starts = 0;
        let mut sends = 0;
        let mut last_judge = None;
        let mut last_task = None;
        for step in 0..hours * 3600 / gap {
            let now = 1000 + step * gap;
            attention.decay(now);
            prune(&mut heard, now, HEARD_WINDOW_SECS);
            heard.push_back(now);
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let roll = (state >> 40) as f32 / 16_777_216.0;
            let p = sample(
                false,
                heard.len() * 6,
                attention.fatigue,
                Talk::new(willingness).unwrap(),
            );
            if roll >= p {
                continue;
            }
            candidates += 1;
            if last_judge.is_some_and(|at| now - at < 5) {
                continue;
            }
            last_judge = Some(now);
            judgements += 1;
            // A fixed independent semantic fixture admits every third
            // considered input, not a tuned function of willingness.
            if step % 3 != 0 {
                continue;
            }
            if last_task.is_some_and(|at| now - at < 3) {
                continue;
            }
            last_task = Some(now);
            starts += 1;
            sends += 1;
            attention.pay();
        }
        (candidates, judgements, starts, sends)
    }
    for hours in [1, 6] {
        for gap in [3, 60] {
            let mut totals = Vec::new();
            for value in [0, 25, 50, 75, 100] {
                let mut all = (0, 0, 0, 0);
                for seed in 1..=16 {
                    let n = replay(value, hours, gap, seed);
                    all.0 += n.0;
                    all.1 += n.1;
                    all.2 += n.2;
                    all.3 += n.3;
                }
                assert!(all.0 >= all.1 && all.1 >= all.2 && all.2 == all.3);
                if value == 0 {
                    assert_eq!(all, (0, 0, 0, 0));
                }
                totals.push(all);
            }
            assert!(
                totals.windows(2).all(|pair| pair[1].3 >= pair[0].3),
                "{hours}h gap={gap}: {totals:?}"
            );
            eprintln!("synthetic {hours}h gap={gap} (candidate,judge,start,send): {totals:?}");
        }
    }
}

#[test]
fn retiring_a_send_policy_clears_pending_judges_without_resetting_restrictions() {
    let mut book = ParticipationBook::default();
    book.entry_from(
        GROUP,
        1000,
        member(1000, "在吗", "root"),
        Signal::Addressed,
        Some("actual-a"),
    );
    book.record_reply(
        GROUP,
        1001,
        Trigger::Mention,
        Purpose::Conversation,
        "root",
        "在",
    );
    book.set_judge_inflight(GROUP, 1002, true);
    let before = book.control(GROUP, 1002);
    book.retire_owner();
    assert!(!book.groups[GROUP].judge_inflight);
    assert!(book.groups[GROUP].continuation.is_none());
    assert!(!book.groups[GROUP].post_bot_next);
    assert_eq!(book.control(GROUP, 1002), before);
}

#[test]
fn changed_learning_binding_discards_old_input_and_old_completion() {
    let mut book = ParticipationBook::default();
    book.bind_learning(GROUP, Some("binding_a".into()), 1000);
    for i in 0..64 {
        book.entry(
            GROUP,
            1000,
            member(1000, "测试活动：旧绑定", &format!("old_{i}")),
            Signal::Skip,
        );
    }
    let old = book.take_consolidation(GROUP, 1000).unwrap();
    book.bind_learning(GROUP, Some("binding_b".into()), 1000);
    for i in 0..64 {
        book.entry(
            GROUP,
            1000,
            member(1000, "测试活动：新绑定", &format!("new_{i}")),
            Signal::Skip,
        );
    }
    let next = book.take_consolidation(GROUP, 1000).unwrap();
    old.consumed
        .store(true, std::sync::atomic::Ordering::Release);
    book.finish_consolidation(GROUP, &old, Err("revoked"), 1001);
    assert_eq!(book.consolidating(), 1);
    assert!(next.log.iter().all(|line| line.msg_id.starts_with("new_")));
    book.retain_learning(|_| false);
    assert_eq!(book.snapshot(1001).groups[0].memory_status.pending, 0);
}
