use super::*;
use crate::notify::config::{WatchChannel, WatchConfig};
use crate::notify::credentials::{self, CredentialsCopy, ForwardRefusal, SaveError};
use crate::notify::openid_sync::{pull_all, push_all, RetryPolicy};
use crate::notify::store;
use crate::notify::test_support::{fast_policy, MemCluster, TestStore};

const SECRET: &str = "SYNTHETICwatchSECRETmarker0001";
const APPID: &str = "102030405";
const APPID2: &str = "908070605";

fn temp() -> TestStore {
    TestStore::new("watch-sync")
}

const FAST: RetryPolicy = fast_policy(4);

fn names(channels: &[WatchChannel]) -> Vec<String> {
    channels
        .iter()
        .map(|channel| channel.name().to_string())
        .collect()
}

fn saved(store: &Store) -> (bool, Vec<String>, u64) {
    let watch = store::load_config(store).unwrap().0.watch;
    let revision = load_meta(List::Private, store).unwrap().revision;
    (watch.enabled, names(&watch.channels), revision)
}

fn put_watch(store: &Store, enabled: bool, list: &[&str]) {
    let save = WatchSave {
        base_revision: Some(load_meta(List::Private, store).unwrap().revision),
        enabled,
        channels: list
            .iter()
            .map(|name| WatchChannel::Configured {
                name: (*name).into(),
            })
            .collect(),
    };
    apply_save(List::Private, store, &save, "test", 100).unwrap();
}

fn configure(store: &Store) {
    credentials::apply_save(
        store,
        &credentials::CredentialSave {
            base_generation: Some(0),
            appid: Some(APPID.into()),
            appsecret: Some(SECRET.into()),
            watch: None,
            group_watch: None,
            clear_appsecret: false,
        },
        "test",
        100,
    )
    .unwrap();
}

fn document(value: serde_json::Value) -> crate::storage::Document {
    crate::storage::Document {
        value,
        revision: 1,
        updated_at: 10,
        predecessor: None,
    }
}

/// A record this build cannot read must stop the export, not become a
/// legitimate "cleared" list that peers accept as a real change.
#[test]
fn an_unparseable_watch_record_never_exports_a_clear() {
    let record = serde_json::json!({
        "watch": {
            "enabled": true,
            "channels": [{"kind": "future-kind", "name": "x"}]
        }
    });
    assert!(
        watch_of(&record).is_err(),
        "an unreadable member must not fall back to a default list"
    );

    let mut snapshot = std::collections::HashMap::new();
    snapshot.insert(
        WATCH_RECORD.to_string(),
        document(serde_json::json!({
            "revision": 3,
            "updated_by": "jp",
            "updated_at": 10
        })),
    );
    snapshot.insert(store::CONFIG_RECORD.to_string(), document(record));

    assert!(
        export_snapshot(List::Private, &snapshot).is_err(),
        "a record that cannot be parsed must not export a cleared follow list"
    );
}

/// Missing data stays distinguishable from an explicitly saved empty list.
#[test]
fn an_absent_watch_member_never_exports_a_clear() {
    assert_eq!(watch_of(&serde_json::json!({})).unwrap(), None);
    assert_eq!(
        watch_of(&serde_json::json!({"qq": {}})).unwrap(),
        None,
        "an unrelated member is not a watch record"
    );
    for list in [List::Private, List::Group] {
        let mut snapshot = std::collections::HashMap::from([(
            list.record().into(),
            document(serde_json::json!({"revision":3,"updated_by":"test","updated_at":100})),
        )]);
        assert!(export_snapshot(list, &snapshot).is_err());
        snapshot.insert(store::CONFIG_RECORD.into(), document(serde_json::json!({})));
        assert!(export_snapshot(list, &snapshot).is_err());
    }
}

#[tokio::test]
async fn an_existing_list_beats_empty_disabled_peers_without_another_save() {
    let (jp, ca, ny, blank) = (temp(), temp(), temp(), temp());
    put_watch(&jp.1, true, &["Kamito", "橘ひなの"]);
    let cluster = MemCluster::new(&[
        ("jp", jp.1.clone()),
        ("ca", ca.1.clone()),
        ("ny", ny.1.clone()),
        ("blank", blank.1.clone()),
    ]);
    push_all(&blank.1, &cluster.link("blank"), FAST)
        .await
        .unwrap();
    assert_eq!(
        saved(&jp.1),
        (true, vec!["Kamito".into(), "橘ひなの".into()], 1),
        "revision 0 empty must not overwrite"
    );
    assert!(pull_all(&ca.1, &cluster.link("ca")).await.unwrap());
    assert!(pull_all(&ny.1, &cluster.link("ny")).await.unwrap());
    assert_eq!(saved(&ca.1), saved(&jp.1));
    assert_eq!(saved(&ny.1), saved(&jp.1));
    assert!(!crate::storage::NAMES.contains(&WATCH_RECORD));
}

#[tokio::test]
async fn an_explicit_clear_replicates_after_normal_revision_ordering() {
    let (jp, ca) = (temp(), temp());
    put_watch(&jp.1, true, &["Kamito", "橘ひなの"]);
    put_watch(&ca.1, true, &["other"]);
    apply_save(
        List::Private,
        &jp.1,
        &WatchSave {
            base_revision: Some(1),
            enabled: true,
            channels: vec![WatchChannel::Configured {
                name: "Kamito".into(),
            }],
        },
        "jp",
        200,
    )
    .unwrap();
    let incoming = store::export_copy(&ca.1).unwrap();
    store::accept_copy(&jp.1, &incoming).unwrap();
    assert_eq!(
        saved(&jp.1),
        (true, vec!["Kamito".into()], 2),
        "a lower revision cannot replace the current list"
    );
    let cleared = apply_save(
        List::Private,
        &jp.1,
        &WatchSave {
            base_revision: Some(2),
            enabled: false,
            channels: Vec::new(),
        },
        "jp",
        700,
    )
    .unwrap();
    assert!(cleared.changed);
    assert_eq!(cleared.revision, 3);
    assert_eq!(credentials::load_meta(&jp.1).unwrap().generation, 0);
    assert!(!store::load_openid(&jp.1).unwrap().is_set());
    let cluster = MemCluster::new(&[("jp", jp.1.clone()), ("ca", ca.1.clone())]);
    push_all(&jp.1, &cluster.link("jp"), FAST).await.unwrap();
    assert_eq!(saved(&ca.1), (false, Vec::new(), 3));
}

#[test]
fn a_stale_or_missing_base_changes_nothing() {
    let jp = temp();
    put_watch(&jp.1, true, &["Kamito"]);
    let before = saved(&jp.1);
    let stale = apply_save(
        List::Private,
        &jp.1,
        &WatchSave {
            base_revision: Some(0),
            enabled: false,
            channels: Vec::new(),
        },
        "jp",
        200,
    );
    assert_eq!(
        stale,
        Err(SaveError::WatchConflict {
            list: List::Private,
            current: 1
        })
    );
    assert_eq!(stale.unwrap_err().code(), "watch_conflict");
    let missing = apply_save(
        List::Private,
        &jp.1,
        &WatchSave {
            base_revision: None,
            enabled: false,
            channels: Vec::new(),
        },
        "jp",
        200,
    );
    assert_eq!(missing, Err(SaveError::WatchBaseRequired));
    assert_eq!(saved(&jp.1), before);
}

#[tokio::test]
async fn unsupported_peer_cannot_receive_credentials_or_watch_as_a_partial_copy() {
    let (jp, ca) = (temp(), temp());
    configure(&jp.1);
    put_watch(&jp.1, true, &["Kamito", "橘ひなの"]);
    put_watch(&ca.1, true, &["local-only"]);
    let cluster = MemCluster::new(&[("jp", jp.1.clone()), ("ca", ca.1.clone())]);
    cluster.unsupported.lock().unwrap().insert("ca".into());
    let report = push_all(&jp.1, &cluster.link("jp"), FAST).await.unwrap();
    assert_eq!(report.failed, ["ca"]);
    assert!(report.acked.is_empty());
    assert_eq!(saved(&ca.1).1, vec!["local-only".to_string()]);
    assert_eq!(
        saved(&ca.1).2,
        1,
        "a refused copy must not change a revision"
    );
    let secret = store::load_secret(&ca.1).unwrap().0;
    assert_eq!(
        secret.as_ref().map(|s| s.expose().to_string()).as_deref(),
        None
    );
    let pulled =
        crate::notify::openid_sync::serve_pull(&jp.1, "ca", &["jp".into(), "ca".into()], false);
    assert!(matches!(
        pulled,
        Err(crate::notify::openid_sync::ServeRefusal::Protocol)
    ));
}

#[test]
fn credential_and_watch_writes_do_not_clobber_each_other() {
    fn watch_copy(revision: u64, name: &str, by: &str) -> WatchCopy {
        WatchCopy {
            revision,
            enabled: true,
            channels: vec![WatchChannel::Configured { name: name.into() }],
            updated_by: by.into(),
            updated_at: 50,
        }
    }
    fn credential_copy(appid: &str) -> CredentialsCopy {
        CredentialsCopy {
            generation: 2,
            appid: appid.into(),
            appsecret: SECRET.into(),
            appsecret_cleared: false,
            openid_appid: String::new(),
            updated_by: "jp".into(),
            updated_at: 50,
        }
    }
    let store = temp();
    configure(&store.1);
    put_watch(&store.1, true, &["Kamito"]);
    let watch_bytes = store::load_config(&store.1).unwrap().0.watch.clone();
    store
        .1
        .transaction({
            let copy = credential_copy(APPID2);
            move |tx| {
                credentials::accept_tx(tx, &copy)?;
                let watch = watch_tx(List::Private, tx)?;
                assert_eq!(watch, watch_bytes);
                Ok(())
            }
        })
        .unwrap();
    assert_eq!(store::load_config(&store.1).unwrap().0.qq.app_id, APPID2);

    let other = temp();
    configure(&other.1);
    put_watch(&other.1, true, &["Kamito"]);
    let generation = credentials::load_meta(&other.1).unwrap().generation;
    other
        .1
        .transaction({
            let watch = watch_copy(2, "橘ひなの", "jp");
            let credentials = credential_copy(APPID2);
            move |tx| {
                accept_tx(List::Private, tx, &watch)?;
                credentials::accept_tx(tx, &credentials)?;
                Ok(())
            }
        })
        .unwrap();
    let cfg = store::load_config(&other.1).unwrap().0;
    assert_eq!(cfg.qq.app_id, APPID2);
    assert_eq!(names(&cfg.watch.channels), vec!["橘ひなの".to_string()]);
    assert_eq!(
        credentials::load_meta(&other.1).unwrap().generation,
        generation + 1
    );
    assert_eq!(load_meta(List::Private, &other.1).unwrap().revision, 2);

    let watch_only = temp();
    configure(&watch_only.1);
    let appid_before = store::load_config(&watch_only.1).unwrap().0.qq.app_id;
    watch_only
        .1
        .transaction({
            let watch = watch_copy(1, "Kamito", "jp");
            move |tx| accept_tx(List::Private, tx, &watch).map(|_| ())
        })
        .unwrap();
    assert_eq!(
        store::load_config(&watch_only.1).unwrap().0.qq.app_id,
        appid_before
    );
}

#[test]
fn an_unseeded_list_rejects_a_stale_base_and_an_empty_one_still_saves() {
    let jp = temp();
    put_watch(&jp.1, true, &["Kamito", "橘ひなの"]);
    let replace = WatchSave {
        base_revision: Some(0),
        enabled: false,
        channels: Vec::new(),
    };
    assert_eq!(
        apply_save(List::Private, &jp.1, &replace, "jp", 200),
        Err(SaveError::WatchConflict {
            list: List::Private,
            current: 1
        })
    );
    assert_eq!(
        saved(&jp.1),
        (true, vec!["Kamito".into(), "橘ひなの".into()], 1)
    );
    assert_eq!(credentials::load_meta(&jp.1).unwrap().generation, 0);
    assert!(!store::load_openid(&jp.1).unwrap().is_set());

    let panel = temp();
    put_watch(&panel.1, true, &["Kamito", "橘ひなの"]);
    let error = store::save_all_with(
        &panel.1,
        None,
        store::SecretChange::Keep,
        0,
        None,
        None,
        Some((List::Private, replace.clone(), "jp".into(), 200)),
        None,
        |_| Ok(()),
        |_| Ok(()),
    )
    .unwrap_err();
    assert_eq!(
        credentials::save_failed(&error),
        Some(SaveError::WatchConflict {
            list: List::Private,
            current: 1
        })
    );
    assert_eq!(
        saved(&panel.1).1,
        vec!["Kamito".to_string(), "橘ひなの".to_string()]
    );

    let holder = temp();
    put_watch(&holder.1, true, &["Kamito", "橘ひなの"]);
    let body = serde_json::to_vec(&serde_json::json!({ "watch": replace })).unwrap();
    let members = vec!["jp".to_string(), "ca".to_string()];
    assert_eq!(
        credentials::serve_forward(&holder.1, "ca", &members, &body, true, "jp", 300),
        Err(ForwardRefusal::Save(SaveError::WatchConflict {
            list: List::Private,
            current: 1
        }))
    );
    assert_eq!(
        saved(&holder.1).1,
        vec!["Kamito".to_string(), "橘ひなの".to_string()]
    );
    assert_eq!(credentials::load_meta(&holder.1).unwrap().generation, 0);

    let fresh = temp();
    let saved_first = apply_save(
        List::Private,
        &fresh.1,
        &WatchSave {
            base_revision: Some(0),
            enabled: true,
            channels: vec![WatchChannel::Configured {
                name: "Kamito".into(),
            }],
        },
        "ca",
        400,
    )
    .unwrap();
    assert!(saved_first.changed);
    assert_eq!(saved_first.revision, 1);
    assert_eq!(saved(&fresh.1).1, vec!["Kamito".to_string()]);
}

#[test]
fn complete_copy_capability_rejects_old_watch_only_versions() {
    use crate::notify::openid_sync::pull_sends_bot_profile;
    let current = crate::notify::bot_profile::SUPPORTED_SCHEMA;
    assert!(pull_sends_bot_profile(
        false,
        Some(&current.to_string()),
        current
    ));
    assert!(pull_sends_bot_profile(true, None, current));
    assert!(!pull_sends_bot_profile(false, None, current));
    assert!(!pull_sends_bot_profile(false, Some("1"), current));
    assert!(!pull_sends_bot_profile(false, Some("true"), current));
}

/// `notify-config.watch` and the `notify-watch` meta exactly as 28a20792's
/// serializer writes them (its `WatchChannel` is `tag = "kind"`, snake_case,
/// `WatchPlatforms` skips `None`): two manual entries (the operator's count)
/// beside a configured one. Names and ids are synthetic.
const WATCH_28A2: &str = r#"{"enabled":true,"channels":[{"kind":"configured","name":"SyntheticConfigured"},{"kind":"manual","name":"SyntheticManualOne","platforms":{"youtube":"UCsyntheticManualOne000001"}},{"kind":"manual","name":"SyntheticManualTwo","platforms":{"twitch":"synthetic_manual_two","niconico":"user-synthetic-2"}}]}"#;
const WATCH_META_28A2: &str = r#"{"revision":3,"updated_by":"jp","updated_at":1760000000}"#;

#[test]
fn a_notify_watch_with_manual_entries_written_by_28a20792_still_loads() {
    let store = temp();
    let mut config = serde_json::to_value(crate::notify::NotifyConfig::default()).unwrap();
    config["watch"] = serde_json::from_str(WATCH_28A2).unwrap();
    store.1.write(store::CONFIG_RECORD, config).unwrap();
    store
        .1
        .write(WATCH_RECORD, serde_json::from_str(WATCH_META_28A2).unwrap())
        .unwrap();

    let expected = vec![
        WatchChannel::Configured {
            name: "SyntheticConfigured".into(),
        },
        WatchChannel::Manual {
            name: "SyntheticManualOne".into(),
            platforms: crate::notify::config::WatchPlatforms {
                youtube: Some("UCsyntheticManualOne000001".into()),
                ..Default::default()
            },
        },
        WatchChannel::Manual {
            name: "SyntheticManualTwo".into(),
            platforms: crate::notify::config::WatchPlatforms {
                twitch: Some("synthetic_manual_two".into()),
                niconico: Some("user-synthetic-2".into()),
                ..Default::default()
            },
        },
    ];
    let watch = store::load_config(&store.1).unwrap().0.watch;
    assert!(watch.enabled);
    assert_eq!(watch.channels, expected);
    assert_eq!(
        watch
            .channels
            .iter()
            .filter(|c| matches!(c, WatchChannel::Manual { .. }))
            .count(),
        2
    );
    // Same bytes back: this build's serializer is the 28a20792 shape.
    assert_eq!(
        serde_json::to_string(&watch).unwrap(),
        WATCH_28A2,
        "manual entries round-trip unchanged"
    );
    let meta = load_meta(List::Private, &store.1).unwrap();
    assert_eq!((meta.revision, meta.updated_by.as_str()), (3, "jp"));
    // Still exported to peers unchanged, at the stored revision.
    let copy = export_snapshot(List::Private, &store::settings_records(&store.1).unwrap())
        .unwrap()
        .expect("the list is exported");
    assert_eq!(copy.revision, 3);
    assert_eq!(copy.channels, expected);
    // A 28a20792 peer's copy carrying the same manual entries is accepted.
    let wire = format!(
        r#"{{"revision":4,"enabled":true,"channels":{},"updated_by":"ny","updated_at":1760000100}}"#,
        serde_json::to_string(
            &serde_json::from_str::<serde_json::Value>(WATCH_28A2).unwrap()["channels"]
        )
        .unwrap()
    );
    let incoming: WatchCopy = serde_json::from_str(&wire).unwrap();
    assert_eq!(incoming.channels, expected);
    let outcome = store
        .1
        .transaction(move |tx| accept_tx(List::Private, tx, &incoming))
        .unwrap();
    assert!(outcome);
    assert_eq!(load_meta(List::Private, &store.1).unwrap().revision, 4);
    assert_eq!(
        store::load_config(&store.1).unwrap().0.watch.channels,
        expected
    );
}

fn put_28a2(store: &Store) {
    let mut config = serde_json::to_value(crate::notify::NotifyConfig::default()).unwrap();
    config["watch"] = serde_json::from_str(WATCH_28A2).unwrap();
    store.write(store::CONFIG_RECORD, config).unwrap();
    store
        .write(WATCH_RECORD, serde_json::from_str(WATCH_META_28A2).unwrap())
        .unwrap();
}

/// ny/ca bug diagnosis: a watch edit made on a non-holder, built exactly as
/// the panel sends it (`saveBody`: `config.watch`, `expected_revision`,
/// `base_generation`, `base_watch_revision`), removes the configured entry and
/// keeps both manual ones. The forwarded wire body goes into the holder's
/// `serve_forward`, and the holder's answer is rendered as its HTTP reply and
/// read back by `forward_reply`. The handler path accepts it: 200 with the
/// new revision. So the holder's handler is not what refuses ny/ca.
#[tokio::test]
async fn a_panel_watch_edit_forwarded_from_a_non_holder_commits_on_the_holder() {
    use crate::notify::openid_sync::forward_reply;
    use crate::webui::api::notify::{
        credential_part, credentials_status, forwarded, strip_watch, watch_part, UpdateNotify,
    };
    let (jp, ny) = (temp(), temp());
    put_28a2(&jp.1);
    put_28a2(&ny.1);
    let channels = serde_json::from_str::<serde_json::Value>(WATCH_28A2).unwrap()["channels"]
        .as_array()
        .unwrap()[1..]
        .to_vec();
    let update: UpdateNotify = serde_json::from_value(serde_json::json!({
        "config": {"watch": {"enabled": true, "channels": channels}},
        "expected_revision": store::load_config(&ny.1).unwrap().1,
        "base_generation": credentials::load_meta(&ny.1).unwrap().generation,
        "base_watch_revision": load_meta(List::Private, &ny.1).unwrap().revision,
    }))
    .unwrap();
    assert!(credential_part(&ny.1, &update).unwrap().is_none());
    let watch = watch_part(&ny.1, &update, List::Private)
        .unwrap()
        .expect("watch part");
    let mut rest = update;
    strip_watch(&mut rest, "watch");
    assert!(forwarded::prepare(&ny.1, &rest, "ny", "jp")
        .unwrap()
        .is_none());
    let mut save = credentials::CredentialSave::default();
    save.watch = Some(watch);
    let body = serde_json::to_vec(&save).unwrap();
    let wire: serde_json::Value = serde_json::from_slice(&body).unwrap();
    // Watch-only: no base_generation, no credential field, the list's base.
    assert!(wire["base_generation"].is_null());
    assert_eq!(wire["watch"]["base_revision"], 3);
    assert_eq!(wire["watch"]["channels"].as_array().unwrap().len(), 2);

    let members = vec!["jp".to_string(), "ny".to_string()];
    let (status, reply) =
        match credentials::serve_forward(&jp.1, "ny", &members, &body, true, "jp", 1_760_000_300) {
            Ok(outcome) => (200, serde_json::json!({"success": true, "data": outcome})),
            Err(ForwardRefusal::Save(error)) => (
                credentials_status(error).as_u16(),
                serde_json::json!({"success": false, "data": {"code": error.code()}}),
            ),
            Err(ForwardRefusal::NotMember) => (403, serde_json::json!({"success": false})),
        };
    assert_eq!(status, 200, "holder answered {reply}");
    let outcome = forward_reply(status, &serde_json::to_vec(&reply).unwrap()).unwrap();
    assert!(outcome.watch_changed && !outcome.changed);
    assert_eq!(outcome.watch_revision, Some(4));
    assert_eq!(
        saved(&jp.1),
        (
            true,
            vec!["SyntheticManualOne".into(), "SyntheticManualTwo".into()],
            4
        )
    );
}

/// The forward route caps request and response at 64 KiB. The largest list a
/// panel can send (50 entries, every manual field at its limit) and the
/// holder's answer both stay far below it, so the cap is not what refuses.
#[test]
fn the_largest_forwarded_watch_save_and_its_answer_fit_the_route_caps() {
    use crate::cluster::peer_call::routes::NOTIFY_CREDENTIALS_SAVE;
    use crate::notify::config::{WatchPlatforms, WATCH_MAX_CHANNELS};
    let channels: Vec<WatchChannel> = (0..WATCH_MAX_CHANNELS)
        .map(|i| WatchChannel::Manual {
            name: format!("{i:02}{}", "名".repeat(38)),
            platforms: WatchPlatforms {
                youtube: Some(format!("{i:02}{}", "y".repeat(62))),
                twitch: Some(format!("{i:02}{}", "t".repeat(62))),
                niconico: Some(format!("{i:02}{}", "n".repeat(62))),
            },
        })
        .collect();
    let watch = WatchConfig {
        enabled: true,
        channels: channels.clone(),
    };
    assert!(crate::notify::config::validate_watch_fields(&watch).is_ok());
    let mut save = credentials::CredentialSave::default();
    save.base_generation = Some(u64::MAX);
    save.watch = Some(WatchSave {
        base_revision: Some(u64::MAX),
        enabled: true,
        channels,
    });
    let body = serde_json::to_vec(&save).unwrap();
    assert!(
        body.len() < NOTIFY_CREDENTIALS_SAVE.max_request_bytes / 2,
        "{} bytes",
        body.len()
    );
    let answer = serde_json::to_vec(&serde_json::json!({
        "success": true,
        "data": credentials::SaveOutcome {
            generation: u64::MAX,
            changed: true,
            openid_cleared: true,
            watch_revision: Some(u64::MAX),
            watch_changed: true,
            group_watch_revision: Some(u64::MAX),
            group_watch_changed: true,
        },
        "message": SaveError::HolderBadReply.message(),
    }))
    .unwrap();
    assert!(answer.len() < 1024, "{} bytes", answer.len());
}

/// An unreadable watch member logs the record name and a fixed kind only:
/// serde's error text quotes the offending value, which can be a channel
/// name or account id.
#[test]
fn an_unreadable_watch_record_logs_no_field_content() {
    const MARKER: &str = "SyntheticLeakMarker7f3";
    let record = serde_json::json!({
        "watch": {
            "enabled": true,
            "channels": [{"kind": MARKER, "name": MARKER}]
        }
    });
    let (dispatch, logs) = crate::logging::test_capture::subscriber(tracing::Level::DEBUG);
    let result = tracing::dispatcher::with_default(&dispatch, || watch_of(&record));
    let error = result.unwrap_err();
    assert!(!error.to_string().contains(MARKER));
    let text = logs.text();
    assert!(text.contains("record=notify-config"), "{text}");
    assert!(text.contains("kind=invalid_watch"), "{text}");
    assert!(!text.contains(MARKER), "{text}");
    // Control: serde's own text would have carried it.
    let serde_text = serde_json::from_value::<WatchConfig>(record["watch"].clone())
        .unwrap_err()
        .to_string();
    assert!(serde_text.contains(MARKER));
}

fn put_group_watch(store: &Store, enabled: bool, list: &[&str]) {
    let save = WatchSave {
        base_revision: Some(load_meta(List::Group, store).unwrap().revision),
        enabled,
        channels: list
            .iter()
            .map(|name| WatchChannel::Configured {
                name: (*name).into(),
            })
            .collect(),
    };
    apply_save(List::Group, store, &save, "test", 100).unwrap();
}

fn saved_group(store: &Store) -> (bool, Vec<String>, u64) {
    let watch = store::load_config(store).unwrap().0.group_watch;
    let revision = load_meta(List::Group, store).unwrap().revision;
    (watch.enabled, names(&watch.channels), revision)
}

#[test]
fn group_watch_is_a_separate_record_and_revision() {
    let jp = temp();
    put_watch(&jp.1, false, &[]);
    put_group_watch(&jp.1, false, &[]);
    assert_eq!(load_meta(List::Private, &jp.1).unwrap().revision, 0);
    assert_eq!(load_meta(List::Group, &jp.1).unwrap().revision, 0);

    let saved = apply_save(
        List::Group,
        &jp.1,
        &WatchSave {
            base_revision: Some(0),
            enabled: true,
            channels: vec![WatchChannel::Configured {
                name: "Kamito".into(),
            }],
        },
        "jp",
        200,
    )
    .unwrap();
    assert!(saved.changed);
    assert_eq!(saved.revision, 1);
    // The private list and its revision stayed put.
    assert_eq!(
        store::load_config(&jp.1).unwrap().0.watch,
        WatchConfig::default()
    );
    assert_eq!(load_meta(List::Private, &jp.1).unwrap().revision, 0);
    assert_eq!(saved_group(&jp.1), (true, vec!["Kamito".into()], 1));

    let stale = apply_save(
        List::Group,
        &jp.1,
        &WatchSave {
            base_revision: Some(0),
            enabled: false,
            channels: Vec::new(),
        },
        "jp",
        300,
    );
    assert_eq!(
        stale,
        Err(SaveError::WatchConflict {
            list: List::Group,
            current: 1
        })
    );
    assert_eq!(stale.unwrap_err().code(), "group_watch_conflict");
    assert_eq!(saved_group(&jp.1), (true, vec!["Kamito".into()], 1));
}

#[test]
fn group_list_only_accepts_configured_names() {
    let jp = temp();
    put_group_watch(&jp.1, false, &[]);
    let error = apply_save(
        List::Group,
        &jp.1,
        &WatchSave {
            base_revision: Some(0),
            enabled: true,
            channels: vec![WatchChannel::Manual {
                name: "旧关注项".into(),
                platforms: Default::default(),
            }],
        },
        "jp",
        100,
    )
    .unwrap_err();
    assert_eq!(error, SaveError::Invalid);
    assert_eq!(saved_group(&jp.1).1, Vec::<String>::new());
}
