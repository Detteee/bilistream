//! 群名册单测：发现、离开、开关、勾选保存与对端采用。

use super::*;
use crate::notify::test_support::TestStore;
use std::collections::HashMap;

fn at(entry: &GroupEntry) -> u64 {
    entry.discovered_at
}

#[test]
fn a_found_group_gets_the_next_local_id_and_keeps_its_tick() {
    let temp = TestStore::new("groups");
    let store = &temp.1;
    let first = discovered(store, "openid-a", 10, "node-a").unwrap();
    assert_eq!(first.local_id, Some(1));
    let second = discovered(store, "openid-b", 20, "node-a").unwrap();
    assert_eq!(second.local_id, Some(2));

    // The panel ticks group 1, then a later event re-finds it.
    let roster = save_enabled(store, 2, &[(1, true)], "node-a", 30).unwrap();
    assert_eq!(roster.revision, 3);
    assert!(roster.groups[0].enabled);
    let again = discovered(store, "openid-a", 40, "node-a").unwrap();
    assert_eq!(again.local_id, Some(1));
    let roster = load(store).unwrap();
    assert!(roster.groups[0].enabled, "发现事件不能清掉勾选");
    assert_eq!(roster.groups[0].last_seen_at, 40);
    assert_eq!(roster.targets(), vec![(1, "openid-a")]);
    assert_eq!(
        roster.live_targets(),
        vec![(1, "openid-a", "群 1".into())],
        "系统日志用显示名，不用 openid"
    );
}

#[test]
fn an_event_with_no_change_does_not_bump_the_revision() {
    let temp = TestStore::new("groups");
    let store = &temp.1;
    discovered(store, "openid-a", 10, "node-a").unwrap();
    let before = load(store).unwrap().revision;
    let unchanged = discovered(store, "openid-a", 10, "node-a").unwrap();
    assert!(!unchanged.changed);
    assert_eq!(load(store).unwrap().revision, before);
}

#[test]
fn leaving_keeps_the_row_and_the_tick_but_stops_delivery() {
    let temp = TestStore::new("groups");
    let store = &temp.1;
    discovered(store, "openid-a", 10, "node-a").unwrap();
    save_enabled(store, 1, &[(1, true)], "node-a", 20).unwrap();
    let gone = left(store, "openid-a", 30, "node-a").unwrap();
    assert_eq!(gone.local_id, Some(1));
    let roster = load(store).unwrap();
    assert!(!roster.groups[0].present);
    assert!(roster.groups[0].enabled);
    assert!(roster.targets().is_empty());
    // A second departure is a no-op.
    assert!(!left(store, "openid-a", 40, "node-a").unwrap().changed);
}

#[test]
fn the_receive_switch_turns_active_messages_off_and_on() {
    let temp = TestStore::new("groups");
    let store = &temp.1;
    discovered(store, "openid-a", 10, "node-a").unwrap();
    save_enabled(store, 1, &[(1, true)], "node-a", 20).unwrap();
    rejected(store, "openid-a", 30, "node-a").unwrap();
    let roster = load(store).unwrap();
    assert!(!roster.groups[0].active);
    assert!(roster.targets().is_empty(), "关掉接收通知就不花主动额度");
    // GROUP_MSG_RECEIVE turns it back on.
    discovered(store, "openid-a", 40, "node-a").unwrap();
    let roster = load(store).unwrap();
    assert!(roster.groups[0].active);
    assert_eq!(roster.targets(), vec![(1, "openid-a")]);
}

#[test]
fn query_reaches_an_unticked_or_rejected_group_but_not_a_left_one() {
    let temp = TestStore::new("groups");
    let store = &temp.1;
    discovered(store, "openid-a", 10, "node-a").unwrap();
    let roster = load(store).unwrap();
    assert!(roster.targets().is_empty(), "新群默认不勾，开播不推");
    assert_eq!(roster.query_target("openid-a"), Some((1, "openid-a")));
    assert!(roster.query_target("openid-other").is_none());

    save_enabled(store, 1, &[(1, true)], "node-a", 20).unwrap();
    rejected(store, "openid-a", 30, "node-a").unwrap();
    let roster = load(store).unwrap();
    assert!(roster.targets().is_empty(), "关掉主动发言就不推开播");
    assert_eq!(
        roster.query_target("openid-a"),
        Some((1, "openid-a")),
        "查询是被动回复"
    );

    left(store, "openid-a", 40, "node-a").unwrap();
    let roster = load(store).unwrap();
    assert!(roster.query_target("openid-a").is_none());
}

#[test]
fn saving_an_older_revision_is_a_conflict_and_never_writes() {
    let temp = TestStore::new("groups");
    let store = &temp.1;
    discovered(store, "openid-a", 10, "node-a").unwrap();
    discovered(store, "openid-b", 20, "node-a").unwrap();
    let current = load(store).unwrap().revision;
    let error = save_enabled(store, current - 1, &[(1, true)], "node-b", 30).unwrap_err();
    assert_eq!(error, SaveError::Conflict { current });
    assert!(load(store)
        .unwrap()
        .groups
        .iter()
        .all(|entry| !entry.enabled));
}

#[test]
fn unknown_ids_and_more_than_fifty_ticks_are_rejected() {
    let temp = TestStore::new("groups");
    let store = &temp.1;
    discovered(store, "openid-a", 10, "node-a").unwrap();
    let revision = load(store).unwrap().revision;
    assert_eq!(
        save_enabled(store, revision, &[(99, true)], "node-a", 20).unwrap_err(),
        SaveError::Invalid
    );
    for id in 0..51u32 {
        let openid = format!("openid-{id}");
        discovered(store, &openid, 30 + u64::from(id), "node-a").unwrap();
    }
    let revision = load(store).unwrap().revision;
    let ticks: Vec<(u32, bool)> = (1..=51).map(|id| (id, true)).collect();
    assert_eq!(
        save_enabled(store, revision, &ticks, "node-a", 90).unwrap_err(),
        SaveError::Invalid
    );
}

#[test]
fn the_panel_view_never_carries_an_openid() {
    let temp = TestStore::new("groups");
    let store = &temp.1;
    discovered(store, "openid-secret-marker", 10, "node-a").unwrap();
    let view = serde_json::to_string(&load(store).unwrap().view()).unwrap();
    assert!(!view.contains("openid-secret-marker"));
    assert!(view.contains("\"群 1\""));
    let debug = format!("{:?}", load(store).unwrap());
    assert!(!debug.contains("openid-secret-marker"));
}

#[test]
fn a_newer_peer_copy_is_adopted_but_keeps_the_local_tick() {
    let temp = TestStore::new("groups");
    let store = &temp.1;
    discovered(store, "openid-a", 10, "node-a").unwrap();
    save_enabled(store, 1, &[(1, false)], "node-a", 20).unwrap();
    set_auto_name(store, 1, "本地名", "node-a", 21).unwrap();
    let copy = GroupCopy {
        revision: 7,
        updated_by: "node-b".to_string(),
        updated_at: 30,
        groups: vec![
            GroupEntry {
                name: None,
                local_id: 1,
                openid: "openid-a".to_string(),
                discovered_at: 10,
                last_seen_at: 25,
                present: true,
                enabled: true,
                active: true,
                assistant: true,
            },
            GroupEntry {
                name: Some("远端群".to_string()),
                local_id: 2,
                openid: "openid-b".to_string(),
                discovered_at: 25,
                last_seen_at: 25,
                present: true,
                enabled: true,
                active: true,
                assistant: true,
            },
        ],
    };
    let applied = store.transaction(move |tx| accept_tx(tx, &copy)).unwrap();
    assert!(applied);
    let roster = load(store).unwrap();
    assert_eq!(roster.revision, 7);
    assert!(!roster.groups[0].enabled, "本节点的勾选不被对端覆盖");
    assert!(!roster.groups[1].enabled, "新群默认不勾");
    assert_eq!(
        roster.groups[0].name.as_deref(),
        Some("本地名"),
        "对端没有名字时不抹掉本地的"
    );
    assert_eq!(roster.groups[1].openid, "openid-b");
    assert_eq!(roster.groups[1].name.as_deref(), Some("远端群"));
}

#[test]
fn an_older_peer_copy_or_a_clear_is_not_applied() {
    let temp = TestStore::new("groups");
    let store = &temp.1;
    discovered(store, "openid-a", 10, "node-a").unwrap();
    let local = load(store).unwrap();
    let older = GroupCopy {
        revision: 1,
        updated_by: "node-b".to_string(),
        updated_at: 5,
        groups: vec![],
    };
    assert!(!store.transaction(move |tx| accept_tx(tx, &older)).unwrap());
    let clear = GroupCopy {
        revision: 0,
        updated_by: "node-b".to_string(),
        updated_at: 0,
        groups: vec![],
    };
    assert!(!store.transaction(move |tx| accept_tx(tx, &clear)).unwrap());
    assert_eq!(load(store).unwrap(), local);
}

#[test]
fn the_snapshot_export_skips_an_empty_store_and_keeps_openids_in_the_copy() {
    let temp = TestStore::new("groups");
    let store = &temp.1;
    let empty = HashMap::new();
    assert!(export_snapshot(&empty).unwrap().is_none());
    discovered(store, "openid-a", 10, "node-a").unwrap();
    let snapshot = store.read_many(&[GROUPS_RECORD]).unwrap();
    let copy = export_snapshot(&snapshot).unwrap().unwrap();
    assert_eq!(copy.revision, 1);
    assert_eq!(copy.groups[0].openid, "openid-a");
    assert!(!copy.groups[0].enabled, "a find arrives unticked on peers");
    save_enabled(store, 1, &[(1, true)], "node-a", 20).unwrap();
    let snapshot = store.read_many(&[GROUPS_RECORD]).unwrap();
    let copy = export_snapshot(&snapshot).unwrap().unwrap();
    assert!(copy.groups[0].enabled);
}

#[test]
fn discovery_time_is_recorded() {
    let temp = TestStore::new("groups");
    let store = &temp.1;
    discovered(store, "openid-a", 1234, "node-a").unwrap();
    let entry = load(store).unwrap().groups.remove(0);
    assert_eq!(at(&entry), 1234);
}

#[test]
fn a_name_is_cleaned_trimmed_and_clipped() {
    assert_eq!(
        clean_group_name("  读书 \n 分享会  ").as_deref(),
        Some("读书 分享会")
    );
    assert_eq!(clean_group_name("\u{7}"), None);
    assert_eq!(clean_group_name("   "), None);
    let long = "群".repeat(MAX_GROUP_NAME_CHARS + 10);
    assert_eq!(
        clean_group_name(&long).unwrap().chars().count(),
        MAX_GROUP_NAME_CHARS
    );
}

#[test]
fn an_auto_name_fills_once_and_a_manual_rename_always_wins() {
    let temp = TestStore::new("groups");
    let store = &temp.1;
    discovered(store, "openid-a", 10, "node-a").unwrap();
    assert!(set_auto_name(store, 1, " 读书 分享会 ", "node-a", 20).unwrap());
    let roster = load(store).unwrap();
    assert_eq!(roster.groups[0].name.as_deref(), Some("读书 分享会"));
    assert_eq!(roster.view()[0]["name"], "读书 分享会");

    // A later discovery never overwrites the known (or renamed) value.
    assert!(!set_auto_name(store, 1, "另一个群", "node-a", 30).unwrap());
    let renamed = save_changes(
        store,
        roster.revision,
        RosterEdit {
            rename: Some((1, Some("小屋".to_string()))),
            ..RosterEdit::default()
        },
        "node-a",
        40,
    )
    .unwrap();
    assert_eq!(renamed.groups[0].name.as_deref(), Some("小屋"));
    assert!(!set_auto_name(store, 1, "第三个", "node-a", 50).unwrap());
    assert_eq!(load(store).unwrap().groups[0].name.as_deref(), Some("小屋"));

    // Clearing the name only changes the display; the tick is untouched.
    let ticked = save_enabled(store, renamed.revision, &[(1, true)], "node-a", 60).unwrap();
    assert!(ticked.groups[0].enabled);
    let cleared = save_changes(
        store,
        ticked.revision,
        RosterEdit {
            rename: Some((1, Some(String::new()))),
            ..RosterEdit::default()
        },
        "node-a",
        70,
    )
    .unwrap();
    assert!(cleared.groups[0].enabled, "只改名不能动勾选");
    assert!(cleared.groups[0].name.is_none());
    assert_eq!(cleared.groups[0].display(), "群 1");
}

#[test]
fn a_rename_uses_the_same_revision_check_as_the_ticks() {
    let temp = TestStore::new("groups");
    let store = &temp.1;
    discovered(store, "openid-a", 10, "node-a").unwrap();
    let roster = load(store).unwrap();
    save_changes(
        store,
        roster.revision,
        RosterEdit {
            rename: Some((1, Some("小屋".to_string()))),
            ..RosterEdit::default()
        },
        "node-a",
        20,
    )
    .unwrap();
    let stale = save_changes(
        store,
        roster.revision,
        RosterEdit {
            rename: Some((1, Some("旧页".to_string()))),
            ..RosterEdit::default()
        },
        "node-a",
        30,
    );
    assert!(matches!(stale, Err(SaveError::Conflict { current: 2 })));
    assert_eq!(load(store).unwrap().groups[0].name.as_deref(), Some("小屋"));
}
