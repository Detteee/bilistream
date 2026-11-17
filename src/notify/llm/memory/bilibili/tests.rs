use super::*;
use crate::notify::test_support::TestStore;

fn named_member(room_id: u64, key: &str, name: &str) -> RoomMember {
    let mut names = MemberNames::default();
    names.observe(ObservedName::new(name, names::NameSource::Bilibili, 100).unwrap());
    RoomMember {
        room_id,
        key: key.into(),
        label: String::new(),
        at: 100,
        names,
    }
}

#[test]
fn current_memory_copy_requires_names_generation_and_controls() {
    let complete = serde_json::to_value(Record::default()).unwrap();
    for field in [
        "schema",
        "members",
        "generation",
        "names_limited",
        "stamp",
        "control",
        "salt",
    ] {
        let mut incomplete = complete.clone();
        incomplete.as_object_mut().unwrap().remove(field);
        assert!(parse_record(incomplete.clone()).is_err(), "missing {field}");
        assert!(
            serde_json::from_value::<Record>(incomplete).is_err(),
            "wire missing {field}"
        );
    }
    assert!(parse_record(complete).is_ok());
}

#[test]
fn bilibili_name_rows_preserve_identity_and_manual_names() {
    let tmp = TestStore::new("bili-observed-names");
    let salt = "cd".repeat(32);
    let key = member_key(&salt, Scope::Bilibili(42), "12345").unwrap();
    let mut record = Record {
        salt: salt.clone(),
        ..Default::default()
    };
    record.members.push(RoomMember {
        room_id: 42,
        key: key.clone(),
        label: "保留称呼".into(),
        at: 1,
        names: MemberNames::default(),
    });
    tmp.1
        .write(RECORD, serde_json::to_value(record).unwrap())
        .unwrap();
    for (identity, name, at) in [
        ("12345", "平台名字", 2),
        ("12345", "平台新名字", 3),
        ("67890", "平台新名字", 4),
    ] {
        assert!(observe_member(
            &tmp.1,
            42,
            identity,
            ObservedName::new(name, names::NameSource::Bilibili, at).unwrap(),
            "holder",
            Arc::new(|| true)
        )
        .unwrap());
    }
    let record = load(&tmp.1).unwrap().unwrap();
    assert_eq!(record.schema, 4);
    assert_eq!(record.salt, salt);
    assert_eq!(record.members.len(), 2);
    let held = record.members.iter().find(|row| row.key == key).unwrap();
    assert_eq!(held.label, "保留称呼");
    assert_eq!(held.names.observed.as_ref().unwrap().value, "平台新名字");
    assert_eq!(held.names.aliases[0].value, "平台名字");
    let revision = set_member_name(
        &tmp.1,
        42,
        &key,
        held.names.revision,
        "人工称呼",
        "holder",
        Arc::new(|| true),
    )
    .unwrap();
    assert!(set_member_name(
        &tmp.1,
        42,
        &key,
        revision - 1,
        "旧表单",
        "holder",
        Arc::new(|| true)
    )
    .is_err());
    assert!(profile(&tmp.1, 42, "12345").unwrap().contains("人工称呼"));
    assert!(profile(&tmp.1, 42, "67890").unwrap().contains("平台新名字"));
    let projected = view(&tmp.1, 42).unwrap();
    assert!(projected.to_string().contains("平台名字"));
    assert!(!projected.to_string().contains("12345"));
    assert!(!projected.to_string().contains("67890"));
    assert!(view(&tmp.1, 99).unwrap()["members"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(
        serde_json::to_vec(&load(&tmp.1).unwrap().unwrap())
            .unwrap()
            .len()
            <= MAX_BYTES
    );
}

#[test]
fn parsed_bili_event_name_has_real_provenance_and_missing_name_stays_missing() {
    let tmp = TestStore::new("bili-event-name");
    let event = crate::danmaku_bot::events::parse(
        42,
        &serde_json::json!([[], "路过", [12345, "实际用户名"]]),
        100,
    )
    .unwrap();
    let observed = ObservedName::new(&event.name, names::NameSource::Bilibili, event.at).unwrap();
    observe_member(
        &tmp.1,
        event.room_id,
        &event.uid.unwrap().to_string(),
        observed,
        "holder",
        Arc::new(|| true),
    )
    .unwrap();
    let projected = view(&tmp.1, 42).unwrap();
    assert_eq!(projected["members"][0]["display_name"], "实际用户名");
    assert_eq!(
        projected["members"][0]["names"]["observed"]["source"],
        "bilibili"
    );
    let event =
        crate::danmaku_bot::events::parse(42, &serde_json::json!([[], "路过", [23456]]), 101)
            .unwrap();
    assert!(ObservedName::new(&event.name, names::NameSource::Bilibili, event.at).is_none());
}

#[test]
fn members_clear_cas_keeps_other_rooms_controls_salt_and_qq_bytes() {
    let tmp = TestStore::new("bili-memory-clear");
    let mut qq = empty_copy();
    qq["revision"] = 12.into();
    qq["salt"] = "ab".repeat(32).into();
    tmp.1.write(MEMORY_RECORD, qq.clone()).unwrap();
    mutate(&tmp.1, "holder", Arc::new(|| true), |record| {
        record.members = vec![
            named_member(42, "aaaaaaaaaaaaaaaa", "同房间成员"),
            named_member(99, "bbbbbbbbbbbbbbbb", "另外房间成员"),
        ];
        record.salt = new_salt()?;
        record.control = Control {
            room_id: 42,
            at: 100,
            tasks: vec![99],
            judge: vec![98],
            social: bot_control::Social {
                mute_until: 500,
                ..Default::default()
            },
            ..Default::default()
        };
        Ok(())
    })
    .unwrap();
    let before = load(&tmp.1).unwrap().unwrap();
    assert!(clear_members(&tmp.1, 42, 0, "holder", Arc::new(|| true)).is_err());
    assert_eq!(load(&tmp.1).unwrap().unwrap().members.len(), 2);
    clear_members(
        &tmp.1,
        42,
        before.stamp.revision,
        "holder",
        Arc::new(|| true),
    )
    .unwrap();
    let after = load(&tmp.1).unwrap().unwrap();
    assert_eq!(after.members.len(), 1);
    assert_eq!(after.members[0].room_id, 99);
    assert_eq!(after.salt, before.salt);
    assert_eq!(after.control.tasks, [99]);
    assert_eq!(after.control.social.mute_until, 500);
    assert_eq!(after.generation, before.generation + 1);
    assert_eq!(tmp.1.read(MEMORY_RECORD).unwrap().unwrap().value, qq);
    assert!(view(&tmp.1, 42).unwrap()["members"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        view(&tmp.1, 99).unwrap()["members"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn invalid_bounded_copy_and_revoked_writer_do_not_replace_durable_state() {
    let tmp = TestStore::new("bili-memory-revoke");
    assert!(mutate(&tmp.1, "retired", Arc::new(|| false), |record| {
        record
            .members
            .push(named_member(42, "aaaaaaaaaaaaaaaa", "未授权成员"));
        Ok(())
    })
    .is_err());
    assert!(load(&tmp.1).unwrap().is_none());
    let mut copy = Record {
        members: (0..=MAX_MEMBERS)
            .map(|index| named_member(42, &format!("{index:016x}"), "成员"))
            .collect(),
        ..Default::default()
    };
    assert!(copy.validate().is_err());
    copy.members.clear();
    copy.control = Control {
        at: 100,
        tasks: vec![101],
        ..Default::default()
    };
    assert!(copy.validate().is_err());
    tmp.1
        .write(RECORD, serde_json::json!({"schema":9}))
        .unwrap();
    assert!(load(&tmp.1).is_err());
    assert!(mutate(&tmp.1, "holder", Arc::new(|| true), |_| Ok(())).is_err());
    assert_eq!(
        tmp.1.read(RECORD).unwrap().unwrap().value,
        serde_json::json!({"schema":9})
    );
}

#[test]
fn relayed_copy_preserves_members_and_controls_without_rewriting_writer() {
    let source = TestStore::new("bili-memory-predecessor");
    let successor = TestStore::new("bili-memory-successor");
    mutate(&source.1, "removed-holder", Arc::new(|| true), |record| {
        record
            .members
            .push(named_member(42, "aaaaaaaaaaaaaaaa", "保留成员"));
        record.control = Control {
            room_id: 42,
            at: 100,
            tasks: vec![99],
            unknown_until: 200,
            ..Default::default()
        };
        Ok(())
    })
    .unwrap();
    let copy = load(&source.1).unwrap().unwrap();
    let member =
        crate::notify::openid_sync::MemberGuard::capture(&successor.1, "surviving-relay", None)
            .unwrap();
    assert!(accept(&successor.1, &copy, &member, None, Arc::new(|| true)).unwrap());
    let restored = load(&successor.1).unwrap().unwrap();
    assert_eq!(restored.stamp.writer, "removed-holder");
    assert_eq!(restored.control.tasks, [99]);
    assert_eq!(restored.control.unknown_until, 200);
    assert_eq!(restored.members[0].key, "aaaaaaaaaaaaaaaa");
    assert!(!accept(&successor.1, &copy, &member, None, Arc::new(|| true)).unwrap());
    assert!(accept(&successor.1, &copy, &member, None, Arc::new(|| false)).is_err());
}

#[test]
fn queued_memory_copy_rechecks_config_membership_and_owner_before_writing() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;
    for changed in [
        "config.json",
        crate::cluster::membership::LOCAL_RECORD,
        "owner",
    ] {
        let tmp = TestStore::new("bili-memory-queued-copy");
        let member =
            crate::notify::openid_sync::MemberGuard::capture(&tmp.1, "relay", None).unwrap();
        let copy = Record {
            stamp: bot_profile::Stamp {
                revision: 8,
                writer: "predecessor".into(),
            },
            members: vec![named_member(42, "aaaaaaaaaaaaaaaa", "成员")],
            ..Default::default()
        };
        let active = Arc::new(AtomicBool::new(true));
        let (entered, blocked) = mpsc::sync_channel(1);
        let (release, released) = mpsc::sync_channel(1);
        let first_store = Arc::clone(&tmp.1);
        let first_active = Arc::clone(&active);
        let blocker = std::thread::spawn(move || {
            first_store.transaction(move |tx| {
                entered.send(()).unwrap();
                released.recv_timeout(Duration::from_secs(5)).unwrap();
                if changed == "owner" {
                    first_active.store(false, Ordering::Release);
                } else {
                    tx.write(changed, serde_json::json!({"changed":true}))?;
                }
                Ok(())
            })
        });
        blocked.recv_timeout(Duration::from_secs(5)).unwrap();
        let store = Arc::clone(&tmp.1);
        let incoming = std::thread::spawn(move || {
            accept(
                &store,
                &copy,
                &member,
                None,
                Arc::new(move || active.load(Ordering::Acquire)),
            )
        });
        release.send(()).unwrap();
        blocker.join().unwrap().unwrap();
        assert_eq!(
            incoming.join().unwrap().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(load(&tmp.1).unwrap().is_none(), "{changed}");
    }
}
