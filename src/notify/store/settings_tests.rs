use super::*;
use crate::notify::test_support::TestStore;
use serde_json::json;

fn write_generation(store: &Store, generation: u64) {
    store
        .transaction(move |tx| {
            let id = generation.to_string();
            let mut config = NotifyConfig::default();
            config.qq.app_id = id.clone();
            tx.write(CONFIG_RECORD, serde_json::to_value(config).unwrap())?;
            tx.write(SECRETS_RECORD, json!({"qq":{"app_secret":id}}))?;
            tx.write(
                super::super::credentials::CREDENTIALS_RECORD,
                json!({"generation":generation,"openid_appid":id}),
            )?;
            Ok(())
        })
        .unwrap();
}

#[test]
fn typed_settings_reuse_only_the_current_store_generation() {
    let temp = TestStore::new("typed-settings");
    let store = &temp.1;
    write_generation(store, 1);
    let reader = SettingsReader::new(Arc::clone(store));
    let first = reader.load().unwrap();
    for _ in 0..100 {
        assert!(Arc::ptr_eq(&first, &reader.load().unwrap()));
    }
    store
        .write(STATE_RECORD, json!({"changed":"ledger"}))
        .unwrap();
    assert!(Arc::ptr_eq(&first, &reader.load().unwrap()));
    write_generation(store, 2);
    let next = reader.load().unwrap();
    assert!(!Arc::ptr_eq(&first, &next));
    assert_eq!(next.config.0.qq.app_id, "2");
    assert_eq!(next.secret.0.as_ref().unwrap().expose(), "2");
    assert_eq!(next.credentials.generation, 2);
    assert_eq!(
        first.config.0.qq.app_id, "1",
        "inflight snapshots stay immutable"
    );

    // A new invalid body must not admit work with previously valid settings.
    store.write(CONFIG_RECORD, json!(false)).unwrap();
    assert!(reader.load().is_err());
    assert!(reader.load().is_err());
    write_generation(store, 3);
    assert_eq!(reader.load().unwrap().config.0.qq.app_id, "3");

    let other = TestStore::new("typed-settings-other");
    write_generation(&other.1, 1);
    let other_reader = SettingsReader::new(Arc::clone(&other.1));
    let isolated = other_reader.load().unwrap();
    assert_eq!(
        first.stamp, isolated.stamp,
        "equal revisions in different stores"
    );
    assert!(!Arc::ptr_eq(&first, &isolated));
    write_generation(store, 4);
    assert_eq!(other_reader.load().unwrap().config.0.qq.app_id, "1");
}

#[test]
fn typed_settings_remain_atomic_during_refresh_and_include_permit_revisions() {
    let temp = TestStore::new("typed-settings-generations");
    let store = &temp.1;
    write_generation(store, 1);
    let reader = Arc::new(SettingsReader::new(Arc::clone(store)));
    let first_identity = crate::notify::authority::PermitIdentity::read(&reader).unwrap();
    let writer = Arc::clone(store);
    let writes = std::thread::spawn(move || {
        for generation in 2..=100 {
            write_generation(&writer, generation);
        }
    });
    let mut readers = Vec::new();
    for _ in 0..2 {
        let reader = Arc::clone(&reader);
        readers.push(std::thread::spawn(move || {
            let mut seen = 0;
            for _ in 0..1_000 {
                let snapshot = reader.load().unwrap();
                let generation = snapshot.credentials.generation;
                assert!(
                    generation >= seen,
                    "a stale refresh replaced newer cached state"
                );
                seen = generation;
                assert_eq!(snapshot.config.0.qq.app_id, generation.to_string());
                assert_eq!(
                    snapshot.secret.0.as_ref().unwrap().expose(),
                    generation.to_string()
                );
                std::thread::yield_now();
            }
        }));
    }
    writes.join().unwrap();
    for read in readers {
        read.join().unwrap();
    }
    let latest = reader.load().unwrap();
    assert_eq!(latest.credentials.generation, 100);
    assert_ne!(
        crate::notify::authority::PermitIdentity::read(&reader),
        Some(first_identity)
    );
    let before = crate::notify::authority::PermitIdentity::read(&reader).unwrap();
    store
        .write("config.json", json!({"synthetic":"configuration change"}))
        .unwrap();
    let after = crate::notify::authority::PermitIdentity::read(&reader).unwrap();
    assert_ne!(
        before, after,
        "application configuration still revokes captured permits"
    );
    assert!(!Arc::ptr_eq(&latest, &reader.load().unwrap()));
}

#[test]
#[ignore = "opt-in comparison of unchanged settings reads; not a latency assertion"]
fn typed_settings_read_measurement() {
    let temp = TestStore::new("typed-settings-measurement");
    write_generation(&temp.1, 1);
    temp.1
        .write(
            SECRETS_RECORD,
            json!({"qq":{"app_secret":"fixture"},"llm":{"providers":
                (0..8).map(|i| json!({"id":format!("p{i}"),"base_url":"https://fixture.invalid/v1","api_key":"synthetic-provider-key"})).collect::<Vec<_>>()}}),
        )
        .unwrap();
    let reader = SettingsReader::new(Arc::clone(&temp.1));
    let expected = reader.load().unwrap();
    const READS: usize = 10_000;
    let start = std::time::Instant::now();
    for _ in 0..READS {
        std::hint::black_box(load_settings(&temp.1).unwrap());
    }
    let cold = start.elapsed();
    let start = std::time::Instant::now();
    for _ in 0..READS {
        let snapshot = reader.load().unwrap();
        assert!(Arc::ptr_eq(&expected, &snapshot));
        std::hint::black_box(snapshot);
    }
    eprintln!(
        "settings_reads={READS} fresh_parse_ms={:.3} cached_revision_ms={:.3}",
        cold.as_secs_f64() * 1000.0,
        start.elapsed().as_secs_f64() * 1000.0
    );
}

#[test]
fn selected_persona_aliases_refresh_without_a_config_write() {
    let temp = TestStore::new("typed-settings-persona");
    let reader = SettingsReader::new(Arc::clone(&temp.1));
    let before = reader.load().unwrap();
    let (mut personas, revision) = load_personas(&temp.1).unwrap();
    personas.cards[0].content = "保存的身份正文".into();
    personas.cards[0].aliases = vec!["新称呼".into()];
    save_personas(&temp.1, &personas, revision, "fixture", 2).unwrap();
    let after = reader.load().unwrap();
    assert_eq!(after.config.1, before.config.1);
    assert_eq!(after.config.0.llm.aliases, ["新称呼"]);
    assert!(!Arc::ptr_eq(&before, &after));
    assert!(serde_json::to_value(&after.config.0).unwrap()["llm"]
        .get("aliases")
        .is_none());
    assert_eq!(default_card(&temp.1).unwrap(), "保存的身份正文");
    let mut corrupt = temp.1.read(PERSONA_RECORD).unwrap().unwrap().value;
    corrupt["default_id"] = json!("missing");
    temp.1.write(PERSONA_RECORD, corrupt).unwrap();
    assert!(
        reader.load().is_err(),
        "invalid current identity never reuses cached names"
    );
}

#[test]
fn authority_revisions_do_not_shift_when_assistant_records_are_added() {
    let temp = TestStore::new("settings-authority-records");
    temp.1
        .write("config.json", json!({"test":"config"}))
        .unwrap();
    temp.1
        .write(
            crate::cluster::membership::MANIFEST_RECORD,
            json!({"test":"manifest"}),
        )
        .unwrap();
    temp.1
        .write(
            crate::cluster::membership::LOCAL_RECORD,
            json!({"test":"local"}),
        )
        .unwrap();
    let snapshot = load_settings(&temp.1).unwrap();
    assert_eq!(
        snapshot.authority_revisions(),
        [
            temp.1.revision("config.json").unwrap(),
            temp.1
                .revision(crate::cluster::membership::MANIFEST_RECORD)
                .unwrap(),
            temp.1
                .revision(crate::cluster::membership::LOCAL_RECORD)
                .unwrap(),
        ]
    );
}
