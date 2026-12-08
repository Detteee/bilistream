//! 出站闸门的测试：只喂参数与时钟，不碰网络。

use super::*;

const GROUP: &str = "group-openid";

#[test]
fn takeover_preserves_day_and_cooldown_but_never_replays_passive_tickets() {
    let roster: crate::notify::groups::Roster =
        serde_json::from_value(serde_json::json!({"groups":[
            {"local_id":1,"openid":GROUP}
        ]}))
        .unwrap();
    let mut source = Gate::new();
    source.record(1000, Chat::Group, GROUP, "old-passive-ticket");
    for _ in 0..200 {
        source.admit_active(1000, GROUP).unwrap();
    }
    source.observe(1001, None, 429, Some(120));
    let control = source.control(&roster, 1010);
    assert!(!serde_json::to_string(&control).unwrap().contains(GROUP));
    assert!(!serde_json::to_string(&control)
        .unwrap()
        .contains("old-passive-ticket"));
    let mut target = Gate::new();
    target.restore_control(&control, &roster, 1020);
    target.restore_control(&control, &roster, 1030);
    assert_eq!(target.cooldown(1030), Some(91));
    assert!(target.admit_active(1121, GROUP).is_ok());
    assert_eq!(
        target.admit_passive(1121, Chat::Group, GROUP, None),
        Err(Denied::Window)
    );
    target.record(1122, Chat::Group, GROUP, "fresh-passive-ticket");
    assert!(
        target.admit_passive(1122, Chat::Group, GROUP, None).is_ok(),
        "known active spend does not consume new passive input"
    );
    target.retire_targets();
    assert_eq!(
        target.admit_passive(1123, Chat::Group, GROUP, None),
        Err(Denied::Window)
    );
    assert!(target.admit_active(DAY, GROUP).is_ok());
    target.restore_control(&control, &roster, DAY);
    assert_eq!(
        target.active.get(GROUP),
        Some(&1),
        "yesterday's spent count cannot reset the new day"
    );
}

fn ticket(msg_id: &str, seq: u32) -> Ticket {
    Ticket {
        msg_id: msg_id.to_string(),
        seq,
    }
}

#[test]
fn a_fresh_message_lends_four_replies() {
    let mut gate = Gate::new();
    gate.record(0, Chat::Group, GROUP, "m1");
    for seq in 1..=PASSIVE_MAX {
        assert_eq!(
            gate.admit_passive(0, Chat::Group, GROUP, Some("m1")),
            Ok(ticket("m1", seq))
        );
    }
    assert_eq!(
        gate.admit_passive(0, Chat::Group, GROUP, Some("m1")),
        Err(Denied::Quota)
    );
}

#[test]
fn the_group_window_closes_after_five_minutes() {
    let mut gate = Gate::new();
    gate.record(0, Chat::Group, GROUP, "m1");
    assert!(gate
        .admit_passive(299, Chat::Group, GROUP, Some("m1"))
        .is_ok());
    assert_eq!(
        gate.admit_passive(PASSIVE_WINDOW_GROUP, Chat::Group, GROUP, Some("m1")),
        Err(Denied::Window)
    );
}

#[test]
fn private_chat_keeps_its_window_open_for_half_an_hour() {
    let mut gate = Gate::new();
    gate.record(0, Chat::C2c, "admin", "m1");
    assert!(gate
        .admit_passive(1799, Chat::C2c, "admin", Some("m1"))
        .is_ok());
    assert_eq!(
        gate.admit_passive(PASSIVE_WINDOW_C2C, Chat::C2c, "admin", Some("m1")),
        Err(Denied::Window)
    );
}

#[test]
fn an_exhausted_message_falls_back_to_an_older_one() {
    let mut gate = Gate::new();
    gate.record(0, Chat::Group, GROUP, "old");
    gate.record(10, Chat::Group, GROUP, "new");
    for _ in 0..PASSIVE_MAX {
        assert!(gate
            .admit_passive(20, Chat::Group, GROUP, Some("new"))
            .is_ok());
    }
    assert_eq!(
        gate.admit_passive(20, Chat::Group, GROUP, Some("new")),
        Ok(ticket("old", 1))
    );
}

#[test]
fn remaining_time_follows_the_borrowed_message_and_includes_judge_delay() {
    let mut gate = Gate::new();
    gate.record(100, Chat::Group, GROUP, "old");
    gate.record(200, Chat::Group, GROUP, "new");
    for _ in 0..PASSIVE_MAX {
        gate.admit_passive(210, Chat::Group, GROUP, Some("new"))
            .unwrap();
    }
    let picked = gate
        .admit_passive(210, Chat::Group, GROUP, Some("new"))
        .unwrap();
    assert_eq!(picked.msg_id, "old");
    assert_eq!(gate.remaining_window(230, Chat::Group, GROUP, &picked), 170);
    assert_eq!(gate.remaining_window(400, Chat::Group, GROUP, &picked), 0);
    assert_eq!(gate.remaining_window(230, Chat::C2c, GROUP, &picked), 0);
    // Reading time cannot consume any of the remaining replies.
    assert_eq!(
        gate.admit_passive(230, Chat::Group, GROUP, Some("old")),
        Ok(ticket("old", 2))
    );
    gate.record(100, Chat::C2c, "admin", "dm");
    assert_eq!(
        gate.remaining_window(230, Chat::C2c, "admin", &ticket("dm", 1)),
        PASSIVE_WINDOW_C2C - 130
    );
    assert_eq!(
        gate.remaining_window(230, Chat::C2c, "admin", &ticket("missing", 1)),
        0
    );
}

#[test]
fn the_pool_keeps_only_the_newest_ten() {
    let mut gate = Gate::new();
    for index in 0..12 {
        gate.record(index, Chat::Group, GROUP, &format!("m{index}"));
    }
    let picked = gate
        .admit_passive(20, Chat::Group, GROUP, Some("m0"))
        .expect("the newest message is still available");
    assert_ne!(picked.msg_id, "m0", "the two oldest fell out of the pool");
}

#[test]
fn duplicate_frames_do_not_restart_the_window() {
    let mut gate = Gate::new();
    gate.record(0, Chat::Group, GROUP, "m1");
    gate.record(400, Chat::Group, GROUP, "m1");
    assert_eq!(
        gate.admit_passive(PASSIVE_WINDOW_GROUP, Chat::Group, GROUP, Some("m1")),
        Err(Denied::Window)
    );
}

#[test]
fn a_throttled_answer_pauses_every_mode() {
    let mut gate = Gate::new();
    gate.record(100, Chat::Group, GROUP, "m1");
    gate.observe(100, None, 429, None);
    assert_eq!(
        gate.admit_passive(100, Chat::Group, GROUP, Some("m1")),
        Err(Denied::Cooldown {
            wait: COOLDOWN_DEFAULT
        })
    );
    assert_eq!(
        gate.admit_active(100, GROUP),
        Err(Denied::Cooldown {
            wait: COOLDOWN_DEFAULT
        })
    );
    assert!(gate.cooldown(100 + COOLDOWN_DEFAULT).is_none());
    assert!(gate
        .admit_passive(160, Chat::Group, GROUP, Some("m1"))
        .is_ok());
}

#[test]
fn a_busy_code_pauses_like_a_429() {
    let mut gate = Gate::new();
    gate.observe(0, Some(100001), 200, None);
    assert_eq!(
        gate.admit_active(0, GROUP),
        Err(Denied::Cooldown {
            wait: COOLDOWN_DEFAULT
        })
    );
}

#[test]
fn a_header_wait_wins_over_the_default_and_is_capped() {
    let mut gate = Gate::new();
    gate.observe(0, None, 429, Some(7));
    assert_eq!(
        gate.admit_active(0, GROUP),
        Err(Denied::Cooldown { wait: 7 })
    );

    let mut gate = Gate::new();
    gate.observe(0, None, 429, Some(9_999));
    assert_eq!(
        gate.admit_active(0, GROUP),
        Err(Denied::Cooldown { wait: COOLDOWN_MAX })
    );
}

#[test]
fn an_ordinary_refusal_leaves_the_gate_open() {
    let mut gate = Gate::new();
    gate.observe(0, Some(40034), 400, None);
    assert!(gate.cooldown(0).is_none());
    assert!(gate.admit_active(0, GROUP).is_ok());
}

#[test]
fn active_pushes_have_no_artificial_daily_cap_and_keep_daily_counts() {
    let mut gate = Gate::new();
    for _ in 0..500 {
        assert!(gate.admit_active(0, GROUP).is_ok());
    }
    assert_eq!(gate.active.get(GROUP), Some(&500));
    assert!(gate.admit_active(0, GROUP).is_ok());
    assert!(gate.admit_active(DAY, GROUP).is_ok());
    assert_eq!(
        gate.admit_active(DAY, "another-group"),
        Ok(()),
        "the cap is per chat"
    );
}
