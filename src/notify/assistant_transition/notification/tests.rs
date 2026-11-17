use super::*;
use crate::notify::{assistant_transition as transition, test_support::TestStore};
use serde_json::json;

const APPID: &str = "102030405";
const SECRET: &str = "SYNTHETICconversionSECRET0001";
const OPENID: &str = "E4F0A1B2C3D4E5F60718293A4B5C6D7E";

fn retained(store: &Store, metadata: Option<Value>) {
    store
        .transaction(move |tx| {
            let mut config = tx.read(store::CONFIG_RECORD)?.map_or_else(
                || serde_json::to_value(crate::notify::config::NotifyConfig::default()).unwrap(),
                |doc| doc.value,
            );
            config["qq"]["app_id"] = json!(APPID);
            for list in [watch_sync::List::Private, watch_sync::List::Group] {
                config[list.member()] = json!({
                    "enabled":true,
                    "channels":[{"kind":"configured","name":"configured-stream"}]
                });
            }
            tx.write(store::CONFIG_RECORD, config)?;
            tx.write(store::SECRETS_RECORD, json!({"qq":{"app_secret":SECRET}}))?;
            tx.write(store::OPENID_RECORD, json!({
                "admin_openid":OPENID,"revision":3,"writer":"source","bound_at":40,"via":"manual"
            }))?;
            if let Some(metadata) = metadata {
                tx.write(credentials::CREDENTIALS_RECORD, metadata)?;
            }
            Ok(())
        })
        .unwrap();
}

fn snapshot(store: &Store) -> Value {
    serde_json::to_value(
        store
            .read_many(&[
                store::CONFIG_RECORD,
                store::SECRETS_RECORD,
                store::OPENID_RECORD,
                credentials::CREDENTIALS_RECORD,
                watch_sync::WATCH_RECORD,
                watch_sync::GROUP_WATCH_RECORD,
                bot_profile::RECORD,
                transition::RECORD,
            ])
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn conversion_retains_current_and_predecessor_credentials_and_unversioned_watch_lists() {
    for predecessor_fields in [None, Some(false), Some(true)] {
        let fixture = transition::tests::predecessor();
        let metadata = predecessor_fields.map(|old| {
            let mut value = json!({
                "generation":4,"openid_appid":APPID,"updated_by":"source","updated_at":50
            });
            if old {
                value["holder_seed"] = json!(true);
                value["migration_notice"] = json!({"generation":1});
            }
            value
        });
        retained(&fixture.1, metadata);
        let before = snapshot(&fixture.1);
        let plan = transition::prepare(&fixture.1).unwrap();
        assert_eq!(snapshot(&fixture.1), before, "preview is read-only");
        for list in [watch_sync::List::Private, watch_sync::List::Group] {
            assert_eq!(plan.notification_metadata[list.record()]["revision"], 1);
        }
        transition::begin(&fixture.1, &plan, Arc::new(|| true)).unwrap();
        transition::resume(&fixture.1, Arc::new(|| true), &|| true).unwrap();
        assert!(!transition::pending(&fixture.1).unwrap());
        let saved = snapshot(&fixture.1);
        for name in [store::OPENID_RECORD, store::SECRETS_RECORD] {
            assert_eq!(
                saved[name], before[name],
                "retained document bytes and revision"
            );
        }
        assert_eq!(
            saved[store::CONFIG_RECORD]["value"]["qq"],
            before[store::CONFIG_RECORD]["value"]["qq"]
        );
        for list in [watch_sync::List::Private, watch_sync::List::Group] {
            assert_eq!(
                saved[store::CONFIG_RECORD]["value"][list.member()],
                before[store::CONFIG_RECORD]["value"][list.member()]
            );
            let meta = watch_sync::load_meta(list, &fixture.1).unwrap();
            assert_eq!(meta.revision, 1);
            assert_eq!(meta.updated_by, plan.writer);
            assert_eq!(meta.updated_at, plan.created_at);
        }
        let expected_generation = if predecessor_fields.is_some() { 4 } else { 1 };
        let meta = credentials::load_meta(&fixture.1).unwrap();
        assert_eq!(meta.generation, expected_generation);
        assert_eq!(
            meta.openid_appid,
            if predecessor_fields.is_some() {
                APPID
            } else {
                ""
            }
        );
        if predecessor_fields.is_some() {
            assert_eq!(meta.updated_by, "source");
            assert_eq!(meta.updated_at, 50);
        }
        let value = &saved[credentials::CREDENTIALS_RECORD]["value"];
        assert!(value.get("holder_seed").is_none());
        assert!(value.get("migration_notice").is_none());
        let profile = bot_profile::load(&fixture.1).unwrap().unwrap();
        assert_eq!(profile.credentials_generation, expected_generation);
        assert_eq!(profile.binding.revision, 3);
        assert_eq!(profile.binding.writer, "source");
        let copy = store::export_copy(&fixture.1).unwrap();
        assert_eq!(
            copy.credentials.as_ref().unwrap().generation,
            expected_generation
        );
        assert_eq!(copy.watch.as_ref().unwrap().revision, 1);
        assert_eq!(copy.group_watch.as_ref().unwrap().revision, 1);
    }
}

#[test]
fn pending_conversion_keeps_unversioned_notification_data_unchanged_on_export_reload_and_save() {
    let fixture = transition::tests::predecessor();
    retained(&fixture.1, None);
    let plan = transition::prepare(&fixture.1).unwrap();
    transition::begin(&fixture.1, &plan, Arc::new(|| true)).unwrap();
    let before = snapshot(&fixture.1);
    assert!(store::export_copy(&fixture.1).is_err());
    let mut worker = crate::notify::worker::Worker::new(fixture.1.clone(), "local".into());
    worker.reload_settings();
    let watch = watch_sync::WatchSave {
        base_revision: Some(0),
        enabled: false,
        channels: Vec::new(),
    };
    let request = credentials::CredentialSave {
        base_generation: Some(0),
        appid: Some(APPID.into()),
        appsecret: Some(SECRET.into()),
        watch: Some(watch.clone()),
        group_watch: Some(watch.clone()),
        clear_appsecret: false,
    };
    assert!(credentials::apply_save(&fixture.1, &request, "local", 100).is_err());
    assert!(store::save_all_with(
        &fixture.1,
        None,
        store::SecretChange::Keep,
        0,
        None,
        Some((request.clone(), "local".into(), 100)),
        Some((
            watch_sync::List::Private,
            watch.clone(),
            "local".into(),
            100
        )),
        Some((watch_sync::List::Group, watch.clone(), "local".into(), 100)),
        |_| Ok(()),
        |_| Ok(())
    )
    .is_err());
    for list in [watch_sync::List::Private, watch_sync::List::Group] {
        assert!(watch_sync::apply_save(list, &fixture.1, &watch, "local", 100).is_err());
    }
    let watch_only = credentials::CredentialSave {
        watch: Some(watch),
        group_watch: None,
        base_generation: None,
        appid: None,
        appsecret: None,
        clear_appsecret: false,
    };
    for save in [request, watch_only] {
        let body = serde_json::to_vec(&save).unwrap();
        assert!(credentials::serve_forward(
            &fixture.1,
            "source",
            &["source".into()],
            &body,
            true,
            "local",
            100
        )
        .is_err());
    }
    assert_eq!(snapshot(&fixture.1), before);
}

#[test]
fn first_notification_save_is_atomic_and_versions_retained_equal_values() {
    let fixture = TestStore::new("notification-first-save");
    retained(&fixture.1, None);
    let before = snapshot(&fixture.1);
    let watch = watch_sync::WatchSave {
        base_revision: Some(0),
        enabled: true,
        channels: vec![crate::notify::config::WatchChannel::Configured {
            name: "configured-stream".into(),
        }],
    };
    let request = credentials::CredentialSave {
        base_generation: Some(0),
        appid: Some(APPID.into()),
        appsecret: Some(SECRET.into()),
        watch: None,
        group_watch: None,
        clear_appsecret: false,
    };
    let save = |fail| {
        store::save_all_with(
            &fixture.1,
            None,
            store::SecretChange::Keep,
            0,
            None,
            Some((request.clone(), "local".into(), 100)),
            Some((
                watch_sync::List::Private,
                watch.clone(),
                "local".into(),
                100,
            )),
            Some((watch_sync::List::Group, watch.clone(), "local".into(), 100)),
            |_| Ok(()),
            move |_| {
                if fail {
                    Err(io::Error::other("injected_save_failure"))
                } else {
                    Ok(())
                }
            },
        )
    };
    assert!(save(true).is_err());
    assert_eq!(snapshot(&fixture.1), before);
    assert!(save(false).unwrap().1.unwrap().changed);
    assert_eq!(credentials::load_meta(&fixture.1).unwrap().generation, 1);
    assert!(credentials::load_meta(&fixture.1)
        .unwrap()
        .openid_appid
        .is_empty());
    for list in [watch_sync::List::Private, watch_sync::List::Group] {
        assert_eq!(watch_sync::load_meta(list, &fixture.1).unwrap().revision, 1);
    }
    let committed = snapshot(&fixture.1);
    assert!(
        save(false).is_err(),
        "the first generation cannot be saved twice with base zero"
    );
    assert_eq!(snapshot(&fixture.1), committed);
}

#[test]
fn notification_conversion_checks_captured_metadata_and_binding_revisions() {
    for name in [
        credentials::CREDENTIALS_RECORD,
        watch_sync::WATCH_RECORD,
        watch_sync::GROUP_WATCH_RECORD,
        store::OPENID_RECORD,
    ] {
        let fixture = transition::tests::predecessor();
        retained(&fixture.1, None);
        let plan = transition::prepare(&fixture.1).unwrap();
        transition::begin(&fixture.1, &plan, Arc::new(|| true)).unwrap();
        let changed = fixture
            .1
            .read(name)
            .unwrap()
            .map_or_else(|| json!({}), |doc| doc.value);
        fixture.1.write(name, changed).unwrap();
        let before = snapshot(&fixture.1);
        assert!(transition::resume(&fixture.1, Arc::new(|| true), &|| true).is_err());
        assert!(transition::pending(&fixture.1).unwrap());
        assert_eq!(snapshot(&fixture.1), before);
    }
}
