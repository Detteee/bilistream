use super::*;
use crate::notify::test_support::TestStore;

fn episode(room_id: u64, text: &str) -> RoomEpisode {
    RoomEpisode {
        room_id,
        text: text.into(),
        at: 100,
        importance: 3,
        expires_at: 0,
    }
}

#[test]
fn current_memory_copy_requires_all_learning_and_deletion_fields() {
    let complete = serde_json::to_value(Record::default()).unwrap();
    for field in [
        "episodes",
        "members",
        "facts_generation",
        "names_limited",
        "clear_heads",
        "cleanup",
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
fn bilibili_name_only_rows_survive_rename_and_keep_legacy_facts() {
    let tmp = TestStore::new("bili-observed-names");
    let salt = "cd".repeat(32);
    let key = member_key(&salt, Scope::Bilibili(42), "12345").unwrap();
    let mut legacy = serde_json::to_value(Record::default()).unwrap();
    legacy["schema"] = serde_json::json!(1);
    legacy.as_object_mut().unwrap().remove("names_limited");
    legacy.as_object_mut().unwrap().remove("clear_heads");
    legacy.as_object_mut().unwrap().remove("cleanup");
    legacy["salt"] = serde_json::json!(salt);
    legacy["members"] =
        serde_json::json!([{"room_id":42,"key":key,"label":"旧别名","facts":"旧事实","at":1}]);
    tmp.1.write(RECORD, legacy).unwrap();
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
    assert_eq!(record.schema, 3);
    assert_eq!(record.salt, salt);
    assert_eq!(record.members.len(), 2);
    let held = record.members.iter().find(|row| row.key == key).unwrap();
    assert_eq!(held.facts, "旧事实");
    assert_eq!(held.label, "旧别名");
    assert_eq!(held.names.observed.as_ref().unwrap().value, "平台新名字");
    assert_eq!(held.names.aliases[0].value, "平台名字");
    assert!(record.members.iter().any(|row| row.facts.is_empty()));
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
    assert!(profile(&tmp.1, 42, "12345")
        .unwrap()
        .contains("人工称呼：旧事实"));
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
fn facts_clear_cas_keeps_controls_salt_and_qq_bytes() {
    let tmp = TestStore::new("bili-memory-clear");
    let mut qq = empty_copy();
    qq["revision"] = 12.into();
    qq["salt"] = "ab".repeat(32).into();
    tmp.1.write(MEMORY_RECORD, qq.clone()).unwrap();
    mutate(&tmp.1, "holder", Arc::new(|| true), |record| {
        record.episodes = vec![episode(42, "同房间事实"), episode(99, "另外房间事实")];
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
    assert!(clear(&tmp.1, 42, 0, "holder", Arc::new(|| true)).is_err());
    assert_eq!(load(&tmp.1).unwrap().unwrap().episodes.len(), 2);
    clear(
        &tmp.1,
        42,
        before.stamp.revision,
        "holder",
        Arc::new(|| true),
    )
    .unwrap();
    let after = load(&tmp.1).unwrap().unwrap();
    assert_eq!(after.episodes.len(), 1);
    assert_eq!(after.episodes[0].room_id, 99);
    assert_eq!(after.salt, before.salt);
    assert_eq!(after.control.tasks, [99]);
    assert_eq!(after.control.social.mute_until, 500);
    assert_eq!(after.facts_generation, before.facts_generation + 1);
    assert_eq!(tmp.1.read(MEMORY_RECORD).unwrap().unwrap().value, qq);
    assert!(recall(&tmp.1, 42, "事实", "", 101, &Default::default()).is_empty());
    assert!(!recall(&tmp.1, 99, "另外房间事实", "", 101, &Default::default()).is_empty());
}

#[test]
fn invalid_bounded_copy_and_revoked_writer_do_not_replace_durable_state() {
    let tmp = TestStore::new("bili-memory-revoke");
    assert!(mutate(&tmp.1, "retired", Arc::new(|| false), |record| {
        record.episodes.push(episode(42, "不该保存"));
        Ok(())
    })
    .is_err());
    assert!(load(&tmp.1).unwrap().is_none());
    let mut copy = Record {
        episodes: vec![episode(42, "事实"); 41],
        ..Default::default()
    };
    assert!(copy.validate().is_err());
    copy.episodes.clear();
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

#[tokio::test]
async fn delayed_consolidation_cannot_restore_facts_after_clear() {
    use crate::notify::{
        config::{LlmModel, Provider},
        llm::{complete, room::LogLine, Route},
        store::LlmProvider,
    };
    use axum::{extract::State, routing::post, Json, Router};
    use serde_json::{json, Value};
    type Gates = (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>);
    async fn reply(State((entered, release)): State<Gates>) -> Json<Value> {
        entered.notify_one();
        release.notified().await;
        Json(
            json!({"choices":[{"message":{"content":"{\"episodes\":[{\"text\":\"被清理的旧事实\",\"importance\":3,\"days\":0}],\"members\":{}}"}}]}),
        )
    }
    crate::install_crypto_provider();
    let tmp = TestStore::new("bili-memory-delayed-clear");
    mutate(&tmp.1, "holder", Arc::new(|| true), |record| {
        record.episodes.push(episode(42, "旧事实"));
        Ok(())
    })
    .unwrap();
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let app = Router::new()
        .route("/chat/completions", post(reply))
        .with_state((Arc::clone(&entered), Arc::clone(&release)));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let saved = Arc::clone(&tmp.1);
    let task = tokio::spawn(async move {
        let http = complete::client();
        let routes = vec![Route::new(
            &Provider::default(),
            LlmProvider::new("test", &base, "key"),
            LlmModel {
                id: "model".into(),
                ..Default::default()
            },
        )];
        let window = ConsolidationWindow {
            now: 102,
            log: vec![LogLine::member(
                101,
                Some("speaker"),
                "旧事实",
                false,
                false,
                "m1",
            )],
            speakers: BTreeMap::new(),
            captured: 1,
            received: 1,
            cursor: "m1".into(),
        };
        consolidate(
            Consolidation {
                store: saved,
                http: &http,
                routes: &routes,
                room: 42,
                writer: "holder".into(),
                current: Arc::new(|| true),
            },
            &window,
            &ConsolidationOptions {
                episodes: true,
                members: false,
                policy: Default::default(),
            },
        )
        .await
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), entered.notified())
        .await
        .unwrap();
    let stamp = load(&tmp.1).unwrap().unwrap().stamp.revision;
    clear(&tmp.1, 42, stamp, "holder", Arc::new(|| true)).unwrap();
    release.notify_one();
    assert!(task.await.unwrap().is_err());
    assert!(load(&tmp.1).unwrap().unwrap().episodes.is_empty());
    server.abort();
}

#[test]
fn relayed_predecessor_copy_preserves_facts_and_controls_without_rewriting_writer() {
    let source = TestStore::new("bili-memory-predecessor");
    let successor = TestStore::new("bili-memory-successor");
    mutate(&source.1, "removed-holder", Arc::new(|| true), |record| {
        record.episodes.push(episode(42, "接管保留的事实"));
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
    assert_eq!(restored.episodes[0].text, "接管保留的事实");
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
            episodes: vec![episode(42, "不能迟到写入")],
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
