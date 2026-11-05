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
fn facts_clear_cas_keeps_controls_salt_and_qq_bytes() {
    let tmp = TestStore::new("bili-memory-clear");
    let qq =
        serde_json::json!({"revision":12,"salt":"qq-salt-sentinel","episodes":[],"members":[]});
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
