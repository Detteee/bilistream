use super::*;
use crate::notify::test_support::TestStore;
use crate::plugins::bilibili::TokenInfo;

pub(super) fn config() -> Config {
    let mut cfg = crate::test_support::config("bili-account-test", 1);
    cfg.cluster.enabled = false;
    cfg.bililive.room = 777;
    cfg.bililive.credentials = Credentials {
        sessdata: "main-session".into(),
        bili_jct: "main-csrf".into(),
        dede_user_id: "111".into(),
        ..Credentials::default()
    };
    cfg
}
pub(super) fn record() -> Record {
    Record {
        stamp: super::super::sync::Stamp {
            sequence: 1,
            writer: "bili-account-test".into(),
        },
        generation: 1,
        credential_revision: 1,
        identity: Some(Identity {
            uid: 222,
            name: "bot".into(),
        }),
        health: Health::Valid,
        login: Some(LoginInfo {
            cookie_info: serde_json::json!({"cookies":[{"name":"SESSDATA","value":"bot-session"},{"name":"bili_jct","value":"bot-csrf"},{"name":"DedeUserID","value":"222"},{"name":"DedeUserID__ckMd5","value":"md5"},{"name":"buvid3","value":"test-device"}]}),
            sso: Vec::new(),
            token_info: TokenInfo {
                access_token: "access".into(),
                expires_in: 3600,
                mid: 222,
                refresh_token: "refresh".into(),
            },
            platform: Some("BiliTV".into()),
        }),
        checked_at: 1,
        refreshed_at: 1,
    }
}

#[test]
fn selected_identity_and_room_do_not_replace_broadcaster_and_clearing_is_cas() {
    let temp = TestStore::new("bili-account-slot");
    let store = &temp.1;
    let cfg = config();
    let main = serde_json::json!({"main":"sentinel","room":777});
    store.write("cookies.json", main.clone()).unwrap();
    let revision = store
        .write(RECORD, serde_json::to_value(record()).unwrap())
        .unwrap();
    let before = store.read("cookies.json").unwrap().unwrap();
    let selected = snapshot_from(store, &cfg).unwrap().unwrap();
    assert_eq!(selected.room_id, 777);
    assert_eq!(selected.broadcaster_uid, Some(111));
    assert_eq!(selected.uid, 222);
    assert!(selected.dedicated);
    assert_eq!(selected.credentials.sessdata, "bot-session");
    assert_eq!(
        clear(
            store,
            revision - 1,
            WriterGuard::capture(store, &cfg).unwrap()
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(selected.is_current_in(store, &cfg));
    clear(store, revision, WriterGuard::capture(store, &cfg).unwrap()).unwrap();
    assert!(!selected.is_current_in(store, &cfg));
    let fallback = snapshot_from(store, &cfg).unwrap().unwrap();
    assert_eq!(fallback.uid, 111);
    assert!(!fallback.dedicated);
    let after = store.read("cookies.json").unwrap().unwrap();
    assert_eq!(after.value, main);
    assert_eq!(after.revision, before.revision);
}

#[test]
fn validation_does_not_turn_network_business_or_identity_mismatch_into_invalid() {
    use login::{parse_validation, Validation};
    assert!(matches!(
        parse_validation(&serde_json::json!({"code":-101}), 222),
        Validation::Invalid
    ));
    assert!(matches!(
        parse_validation(&serde_json::json!({"code":0,"data":{"isLogin":false}}), 222),
        Validation::Invalid
    ));
    for value in [
        serde_json::json!({"code":-412}),
        serde_json::json!({"code":0}),
        serde_json::json!({"code":0,"data":{"isLogin":true,"mid":333}}),
    ] {
        assert!(matches!(
            parse_validation(&value, 222),
            Validation::Unavailable
        ));
    }
    assert!(matches!(
        parse_validation(
            &serde_json::json!({"code":0,"data":{"isLogin":true,"mid":222,"uname":"Bot"}}),
            222
        ),
        Validation::Valid(Identity { uid: 222, .. })
    ));
}

#[test]
fn corrupt_or_unvalidated_bot_slot_is_not_a_main_fallback() {
    let temp = TestStore::new("bili-account-bad");
    let mut bot = record();
    bot.health = Health::Unknown;
    temp.1
        .write(RECORD, serde_json::to_value(&bot).unwrap())
        .unwrap();
    assert_eq!(
        snapshot_from(&temp.1, &config()).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    bot.identity.as_mut().unwrap().uid = 333;
    temp.1
        .write(RECORD, serde_json::to_value(bot).unwrap())
        .unwrap();
    assert_eq!(
        snapshot_from(&temp.1, &config()).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn main_learning_readiness_requires_learn_without_granting_ai_sending() {
    use crate::notify::config::AssistantMode;
    let temporary = TestStore::new("main-learning-status");
    let cfg = config();
    for mode in [
        AssistantMode::Off,
        AssistantMode::Learn,
        AssistantMode::Participate,
    ] {
        let (_, revision) = super::super::policy::load(&temporary.1).unwrap();
        super::super::policy::save(
            &temporary.1,
            revision,
            super::super::policy::Policy {
                mode: Some(mode),
                ..Default::default()
            },
            WriterGuard::capture(&temporary.1, &cfg).unwrap(),
        )
        .unwrap();
        let view = status(&temporary.1, &cfg).unwrap();
        assert_eq!(view["effective_sender"], "main");
        assert_eq!(view["ai_account_ready"], false);
        assert_eq!(view["learning_account_ready"], mode == AssistantMode::Learn);
        let mut pending = cfg.clone();
        pending.cluster.enabled = true;
        let pending = status(&temporary.1, &pending).unwrap();
        assert_eq!(pending["effective_sender"], "main");
        assert_eq!(pending["sync_ready"], false);
        assert_eq!(pending["learning_account_ready"], false);
    }
}

#[test]
fn credential_refresh_retires_snapshot_but_preserves_binding_generation() {
    let temp = TestStore::new("bili-account-refresh");
    let mut bot = record();
    temp.1
        .write(RECORD, serde_json::to_value(&bot).unwrap())
        .unwrap();
    let captured = snapshot_from(&temp.1, &config()).unwrap().unwrap();
    bot.credential_revision += 1;
    bot.login.as_mut().unwrap().cookie_info["cookies"][0]["value"] = serde_json::json!("renewed");
    temp.1
        .write(RECORD, serde_json::to_value(bot).unwrap())
        .unwrap();
    assert!(!captured.is_current_in(&temp.1, &config()));
    let current = snapshot_from(&temp.1, &config()).unwrap().unwrap();
    assert_eq!(current.generation, captured.generation);
    assert_eq!(current.credentials.sessdata, "renewed");
    let view = status(&temp.1, &config()).unwrap().to_string();
    for secret in [
        "renewed",
        "bot-csrf",
        "access",
        "refresh_token",
        "cookie_info",
    ] {
        assert!(!view.contains(secret), "{view}");
    }
    assert!(!crate::storage::NAMES.contains(&RECORD));
}

#[test]
fn departing_member_clears_bot_without_touching_main_or_retaining_policy() {
    use crate::danmaku_bot::notices::state as notices;

    let temp = TestStore::new("bili-account-departure");
    temp.1
        .write(RECORD, serde_json::to_value(record()).unwrap())
        .unwrap();
    temp.1
        .write("cookies.json", serde_json::json!({"sentinel":true}))
        .unwrap();
    let cfg = config();
    super::super::policy::save(
        &temp.1,
        0,
        super::super::policy::Policy {
            enabled: true,
            ..Default::default()
        },
        WriterGuard::capture(&temp.1, &cfg).unwrap(),
    )
    .unwrap();
    let checkpoint = serde_json::json!({
        "schema": 1,
        "stamp": {"sequence": 8, "writer": "former-active"},
        "room_id": 777,
        "marks": [{"key": "stream.live:youtube:UCwatched", "notified_at": 20}]
    });
    temp.1.write(notices::RECORD, checkpoint.clone()).unwrap();
    let surviving = super::super::sync::export(&temp.1).unwrap();
    temp.1.transaction(super::super::sync::forget_tx).unwrap();
    assert!(load(&temp.1).unwrap().0.login.is_none());
    assert!(!super::super::policy::load(&temp.1).unwrap().0.enabled);
    let forgotten = super::super::sync::export(&temp.1).unwrap();
    assert!(forgotten.account.is_none());
    assert!(forgotten.policy.is_none());
    assert!(forgotten.notices.is_none());
    // Simulate reconciliation after rejoining. The original authoritative
    // stamp must still win; local forgetting did not issue a new tombstone.
    temp.1
        .write("config.json", serde_json::to_value(cfg).unwrap())
        .unwrap();
    assert!(super::super::sync::accept(&temp.1, surviving, "bili-account-test", None).unwrap());
    assert_eq!(load(&temp.1).unwrap().0.identity.unwrap().uid, 222);
    assert!(super::super::policy::load(&temp.1).unwrap().0.enabled);
    assert_eq!(
        temp.1.read(notices::RECORD).unwrap().unwrap().value,
        checkpoint
    );
    assert_eq!(
        temp.1.read("cookies.json").unwrap().unwrap().value,
        serde_json::json!({"sentinel":true})
    );
}

fn isolated_snapshot(
    store: &Store,
    cfg: &Config,
    local: &std::sync::Arc<Mutex<LocalHealth>>,
) -> AccountSnapshot {
    let docs = store
        .read_many(&[RECORD, "cookies.json", "config.json"])
        .unwrap();
    selected_from(cfg, &docs, local).unwrap().unwrap()
}

fn checked_health(store: &Store, cfg: &Config, health: Health) {
    let (record, revision) = load(store).unwrap();
    commit_check(
        store,
        revision,
        WriterGuard::capture(store, cfg).unwrap(),
        health,
        record.identity,
    )
    .unwrap();
}

#[test]
fn health_recovery_cannot_revive_jobs_that_missed_the_invalid_interval() {
    let tmp = TestStore::new("bili-health-lifetime");
    let cfg = config();
    tmp.1
        .write(RECORD, serde_json::to_value(record()).unwrap())
        .unwrap();
    let local = std::sync::Arc::new(Mutex::new(LocalHealth::default()));
    let old_bot = isolated_snapshot(&tmp.1, &cfg, &local);
    let old_clone = old_bot.clone();

    commit_invalid(
        &tmp.1,
        old_bot.key(),
        WriterGuard::capture(&tmp.1, &cfg).unwrap(),
    )
    .unwrap();
    let fallback = isolated_snapshot(&tmp.1, &cfg, &local);
    assert!(!fallback.dedicated);
    checked_health(&tmp.1, &cfg, Health::Valid);
    let recovered = isolated_snapshot(&tmp.1, &cfg, &local);
    assert!(recovered.dedicated && recovered.is_current_in(&tmp.1, &cfg));
    // No old guard was checked until *after* both transitions completed.
    assert!(!old_bot.is_current_in(&tmp.1, &cfg));
    assert!(!old_clone.is_current_in(&tmp.1, &cfg));
    assert!(!fallback.is_current_in(&tmp.1, &cfg));

    checked_health(&tmp.1, &cfg, Health::Invalid);
    assert!(!fallback.is_current_in(&tmp.1, &cfg));
    assert!(!recovered.is_current_in(&tmp.1, &cfg));
    let next_fallback = isolated_snapshot(&tmp.1, &cfg, &local);
    assert!(!next_fallback.dedicated && next_fallback.is_current_in(&tmp.1, &cfg));
}

#[test]
fn local_rejection_permanently_retires_cached_jobs_before_writer_recovery() {
    let tmp = TestStore::new("bili-local-health-lifetime");
    let cfg = config();
    let revision = tmp
        .1
        .write(RECORD, serde_json::to_value(record()).unwrap())
        .unwrap();
    let local = std::sync::Arc::new(Mutex::new(LocalHealth::default()));
    let old_bot = isolated_snapshot(&tmp.1, &cfg, &local);
    assert!(old_bot.is_current_in(&tmp.1, &cfg));
    assert!(invalidate_local(&tmp.1, &old_bot).unwrap());
    assert_eq!(tmp.1.revision(RECORD).unwrap(), Some(revision));
    assert!(
        !old_bot.is_current_in(&tmp.1, &cfg),
        "unchanged-cache fast path must retire"
    );
    let fallback = isolated_snapshot(&tmp.1, &cfg, &local);
    assert!(!fallback.dedicated && fallback.is_current_in(&tmp.1, &cfg));

    // The QQ holder's rejection was local. Active still held Valid and now
    // confirms it again; its health check legitimately preserves generation.
    checked_health(&tmp.1, &cfg, Health::Valid);
    let recovered = isolated_snapshot(&tmp.1, &cfg, &local);
    assert_eq!(recovered.generation, old_bot.generation);
    assert!(recovered.dedicated && recovered.is_current_in(&tmp.1, &cfg));
    assert!(!old_bot.is_current_in(&tmp.1, &cfg));
    assert!(!fallback.is_current_in(&tmp.1, &cfg));
    assert!(!invalidate_local(&tmp.1, &old_bot).unwrap());
    assert!(recovered.is_current_in(&tmp.1, &cfg));
    assert!(invalidate_local(&tmp.1, &recovered).unwrap());
    assert!(!fallback.is_current_in(&tmp.1, &cfg));
}

#[test]
fn routine_validation_preserves_work_but_rejects_delayed_auth_failure() {
    let tmp = TestStore::new("bili-health-stale-rejection");
    let cfg = config();
    tmp.1
        .write(RECORD, serde_json::to_value(record()).unwrap())
        .unwrap();
    let local = std::sync::Arc::new(Mutex::new(LocalHealth::default()));
    let old_bot = isolated_snapshot(&tmp.1, &cfg, &local);
    let delayed_key = old_bot.key();
    let delayed_guard = WriterGuard::capture(&tmp.1, &cfg).unwrap();
    checked_health(&tmp.1, &cfg, Health::Valid);
    assert!(old_bot.is_current_in(&tmp.1, &cfg));
    assert!(!invalidate_local(&tmp.1, &old_bot).unwrap());
    assert_eq!(
        commit_invalid(&tmp.1, delayed_key, delayed_guard)
            .unwrap_err()
            .kind(),
        io::ErrorKind::WouldBlock,
    );
    assert_eq!(load(&tmp.1).unwrap().0.health, Health::Valid);
    assert!(old_bot.is_current_in(&tmp.1, &cfg));
}
