use super::*;
use crate::notify::test_support::TestStore;
use crate::plugins::bilibili::TokenInfo;

pub(super) fn login(uid: u64, session: &str) -> LoginInfo {
    LoginInfo {
        cookie_info: json!({"cookies":[
            {"name":"SESSDATA","value":session},
            {"name":"bili_jct","value":"fixture-csrf"},
            {"name":"DedeUserID","value":uid.to_string()},
            {"name":"DedeUserID__ckMd5","value":"fixture-md5"},
            {"name":"buvid3","value":"fixture-device"}
        ]}),
        sso: Vec::new(),
        token_info: TokenInfo {
            access_token: "fixture-access".into(),
            refresh_token: "fixture-refresh".into(),
            expires_in: 3600,
            mid: uid,
        },
        platform: Some("BiliTV".into()),
    }
}

fn allowed() -> AdmissionCheck {
    Arc::new(|| true)
}

fn save(store: &Store, uid: u64, session: &str) -> u64 {
    save_account(
        store,
        store.revision(RECORD).unwrap().unwrap_or(0),
        NewAccount {
            uid,
            name: format!("Fixture {uid}"),
            login: login(uid, session),
        },
        None,
        allowed(),
    )
    .unwrap()
}

fn main_login(store: &Store, uid: u64) {
    store
        .write(
            "cookies.json",
            serde_json::to_value(login(uid, "main-fixture")).unwrap(),
        )
        .unwrap();
}

fn bot_record(uid: u64, session: &str) -> bot_account::Record {
    bot_account::Record {
        stamp: crate::danmaku_bot::sync::Stamp {
            sequence: 1,
            writer: "accounts-test".into(),
        },
        generation: 1,
        credential_revision: 1,
        identity: Some(bot_account::Identity {
            uid,
            name: "Fixture bot".into(),
        }),
        login: Some(login(uid, session)),
        health: bot_account::Health::Valid,
        checked_at: 2,
        refreshed_at: 1,
    }
}

#[test]
fn migration_preserves_distinct_sessions_for_the_same_uid() {
    let temp = TestStore::new("accounts-migration");
    main_login(&temp.1, 111);
    let upload =
        crate::plugins::bilibili::login_credentials(&login(111, "upload-fixture")).unwrap();
    initialize(&temp.1, Some(upload)).unwrap();
    assert_eq!(
        credentials_for_role(&temp.1, Role::Upload)
            .unwrap()
            .unwrap()
            .sessdata,
        "upload-fixture"
    );
    let document = temp.1.read(RECORD).unwrap().unwrap();
    assert_eq!(
        restream_credentials_from_value(&document.value)
            .unwrap()
            .unwrap()
            .sessdata,
        "main-fixture"
    );
    let revision = document.revision;
    initialize(&temp.1, None).unwrap();
    assert_eq!(temp.1.revision(RECORD).unwrap(), Some(revision));
}

#[test]
fn migration_keeps_same_uid_legacy_restream_and_bot_roles_recoverable() {
    let temp = TestStore::new("accounts-migration-role-conflict");
    main_login(&temp.1, 111);
    temp.1
        .write(
            bot_account::RECORD,
            serde_json::to_value(bot_record(111, "legacy-bot-fixture")).unwrap(),
        )
        .unwrap();

    initialize(&temp.1, None).unwrap();
    let snapshot = public_snapshot(&temp.1).unwrap();

    assert_eq!(snapshot["roles"]["restream"], "111");
    assert_eq!(snapshot["roles"]["bot"], "111");
    assert_eq!(snapshot["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(
        credentials_for_role(&temp.1, Role::Restream)
            .unwrap()
            .unwrap()
            .sessdata,
        "main-fixture"
    );

    let revision = save(&temp.1, 222, "replacement-main");
    assign_role(
        &temp.1,
        revision,
        Role::Restream,
        Some("222".into()),
        None,
        allowed(),
    )
    .unwrap();
    let resolved = public_snapshot(&temp.1).unwrap();
    assert_eq!(resolved["roles"]["restream"], "222");
    assert_eq!(resolved["roles"]["bot"], "111");
}

#[test]
fn assigning_unverified_saved_account_keeps_bot_waiting_for_validation() {
    let temp = TestStore::new("accounts-unverified-bot");
    main_login(&temp.1, 111);
    initialize(&temp.1, None).unwrap();
    save(&temp.1, 222, "unverified-bot");
    let (mut registry, _) = load(&temp.1).unwrap();
    registry.accounts.get_mut("222").unwrap().health = Health::Unknown;
    let revision = temp
        .1
        .write(RECORD, serde_json::to_value(registry).unwrap())
        .unwrap();
    let mut cfg = crate::test_support::config("accounts-unverified-bot", 1);
    cfg.cluster.enabled = false;
    cfg.bililive.room = 777;
    cfg.bililive.credentials =
        crate::plugins::bilibili::login_credentials(&login(111, "main-fixture")).unwrap();

    assign_role(
        &temp.1,
        revision,
        Role::Bot,
        Some("222".into()),
        Some(cfg),
        allowed(),
    )
    .unwrap();

    let (bot, _) = bot_account::load(&temp.1).unwrap();
    assert_eq!(bot.health, bot_account::Health::Unknown);
    assert_eq!(bot.checked_at, 0);
}

#[test]
fn restream_login_renewal_preserves_distinct_upload_session() {
    let temp = TestStore::new("accounts-renewal-upload-session");
    main_login(&temp.1, 111);
    let upload =
        crate::plugins::bilibili::login_credentials(&login(111, "upload-fixture")).unwrap();
    initialize(&temp.1, Some(upload)).unwrap();
    let revision = temp.1.revision(RECORD).unwrap().unwrap();

    update_login(
        &temp.1,
        revision,
        "111".into(),
        login(111, "renewed-restream-fixture"),
    )
    .unwrap();

    assert_eq!(
        credentials_for_role(&temp.1, Role::Restream)
            .unwrap()
            .unwrap()
            .sessdata,
        "renewed-restream-fixture"
    );
    assert_eq!(
        credentials_for_role(&temp.1, Role::Upload)
            .unwrap()
            .unwrap()
            .sessdata,
        "upload-fixture"
    );
}

#[test]
fn saved_account_can_be_shared_by_restream_and_upload() {
    let temp = TestStore::new("accounts-reuse");
    main_login(&temp.1, 111);
    initialize(&temp.1, None).unwrap();
    let revision = save(&temp.1, 333, "shared-fixture");
    let revision = assign_role(
        &temp.1,
        revision,
        Role::Restream,
        Some("333".into()),
        None,
        allowed(),
    )
    .unwrap();
    assign_role(
        &temp.1,
        revision,
        Role::Upload,
        Some("333".into()),
        None,
        allowed(),
    )
    .unwrap();
    assert_eq!(
        credentials_for_role(&temp.1, Role::Upload)
            .unwrap()
            .unwrap()
            .dede_user_id,
        "333"
    );
    let view = public_snapshot(&temp.1).unwrap();
    assert_eq!(view["roles"]["restream"], "333");
    assert_eq!(view["roles"]["upload"], "333");
    assert_eq!(
        temp.1.read("cookies.json").unwrap().unwrap().value["token_info"]["mid"],
        111
    );
    assert!(temp.1.read(RECORD).unwrap().is_some());
}

#[test]
fn returning_to_legacy_restream_cannot_match_a_selected_bot() {
    let temp = TestStore::new("accounts-fallback-conflict");
    main_login(&temp.1, 111);
    initialize(&temp.1, None).unwrap();
    save(&temp.1, 222, "other-main");
    let (mut registry, _) = load(&temp.1).unwrap();
    registry.roles.restream = Some("222".into());
    registry.roles.bot = Some("111".into());
    temp.1
        .write(RECORD, serde_json::to_value(registry).unwrap())
        .unwrap();
    let revision = temp.1.revision(RECORD).unwrap().unwrap();
    assert_eq!(
        assign_role(&temp.1, revision, Role::Restream, None, None, allowed())
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
    assert_eq!(
        public_snapshot(&temp.1).unwrap()["roles"]["restream"],
        "222"
    );
}

#[test]
fn revisions_and_browser_admission_guard_mutations() {
    let temp = TestStore::new("accounts-admission");
    initialize(&temp.1, None).unwrap();
    let previous = save(&temp.1, 222, "second-fixture");
    let current = save(&temp.1, 333, "third-fixture");
    assert_eq!(
        remove_account(&temp.1, previous, "222".into(), allowed())
            .unwrap_err()
            .kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(
        remove_account(&temp.1, current, "222".into(), Arc::new(|| false))
            .unwrap_err()
            .kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(
        assign_role(
            &temp.1,
            current,
            Role::Upload,
            Some("222".into()),
            None,
            Arc::new(|| false)
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::WouldBlock
    );
    let assigned = assign_role(
        &temp.1,
        current,
        Role::Upload,
        Some("222".into()),
        None,
        allowed(),
    )
    .unwrap();
    assert_eq!(
        remove_account(&temp.1, assigned, "222".into(), allowed())
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidInput
    );
    let cleared = assign_role(&temp.1, assigned, Role::Upload, None, None, allowed()).unwrap();
    remove_account(&temp.1, cleared, "222".into(), allowed()).unwrap();
    assert_eq!(
        public_snapshot(&temp.1).unwrap()["accounts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn bot_refresh_and_health_updates_follow_the_shared_identity() {
    let temp = TestStore::new("accounts-bot-refresh");
    main_login(&temp.1, 111);
    let record = bot_record(222, "bot-before-refresh");
    temp.1
        .write(bot_account::RECORD, serde_json::to_value(&record).unwrap())
        .unwrap();
    initialize(&temp.1, None).unwrap();
    let revision = temp.1.revision(RECORD).unwrap().unwrap();
    assign_role(
        &temp.1,
        revision,
        Role::Upload,
        Some("222".into()),
        None,
        allowed(),
    )
    .unwrap();
    let mut refreshed = record;
    refreshed.login = Some(login(222, "bot-after-refresh"));
    refreshed.refreshed_at = 3;
    temp.1
        .transaction(move |tx| {
            sync_bot_record_tx(tx, &refreshed)?;
            tx.write(
                bot_account::RECORD,
                serde_json::to_value(refreshed).unwrap(),
            )
        })
        .unwrap();
    assert_eq!(
        credentials_for_role(&temp.1, Role::Upload)
            .unwrap()
            .unwrap()
            .sessdata,
        "bot-after-refresh"
    );
    let mut invalid = bot_record(222, "bot-after-refresh");
    invalid.health = bot_account::Health::Invalid;
    temp.1
        .transaction(move |tx| sync_bot_record_tx(tx, &invalid))
        .unwrap();
    assert!(credentials_for_role(&temp.1, Role::Upload).is_err());
    let view = public_snapshot(&temp.1).unwrap();
    assert_eq!(view["accounts"][1]["health"], "invalid");
}

#[test]
fn replicated_bot_login_can_share_peer_restream_uid_without_replacing_its_session() {
    let temp = TestStore::new("accounts-peer-bot-same-uid");
    main_login(&temp.1, 111);
    initialize(&temp.1, None).unwrap();
    let mut cfg = crate::test_support::config("accounts-peer-bot-same-uid", 1);
    cfg.cluster.enabled = false;
    cfg.bililive.room = 777;
    cfg.bililive.credentials =
        crate::plugins::bilibili::login_credentials(&login(111, "main-fixture")).unwrap();
    temp.1
        .write("config.json", serde_json::to_value(&cfg).unwrap())
        .unwrap();

    let incoming = crate::danmaku_bot::sync::Copy {
        version: crate::danmaku_bot::PROTOCOL_VERSION,
        account: Some(bot_record(111, "replicated-bot-fixture")),
        policy: None,
        notices: None,
    };
    assert!(crate::danmaku_bot::sync::accept(&temp.1, incoming, "accounts-peer", None,).unwrap());

    let view = public_snapshot(&temp.1).unwrap();
    assert_eq!(view["roles"]["restream"], "111");
    assert_eq!(view["roles"]["bot"], "111");
    assert_eq!(view["accounts"][0]["capabilities"]["bot"], false);
    assert_eq!(
        credentials_for_role(&temp.1, Role::Restream)
            .unwrap()
            .unwrap()
            .sessdata,
        "main-fixture"
    );
    let bot = bot_account::snapshot_from(&temp.1, &cfg).unwrap().unwrap();
    assert!(bot.dedicated);
    assert_eq!(bot.uid, 111);
    assert_eq!(bot.credentials.sessdata, "replicated-bot-fixture");

    let revision = temp.1.revision(RECORD).unwrap().unwrap();
    assert_eq!(
        assign_role(
            &temp.1,
            revision,
            Role::Bot,
            Some("111".into()),
            Some(cfg),
            allowed(),
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::InvalidInput
    );
}

#[test]
fn migration_health_and_public_projection_do_not_expose_credentials() {
    let temp = TestStore::new("accounts-projection");
    main_login(&temp.1, 111);
    let mut record = bot_record(222, "bot-fixture-secret");
    record.health = bot_account::Health::Invalid;
    temp.1
        .write(bot_account::RECORD, serde_json::to_value(record).unwrap())
        .unwrap();
    initialize(&temp.1, None).unwrap();
    let view = public_snapshot(&temp.1).unwrap();
    assert_eq!(view["accounts"][0]["health"], "unknown");
    assert_eq!(view["accounts"][0]["capabilities"]["bot"], false);
    assert_eq!(view["accounts"][1]["health"], "invalid");
    let output = serde_json::to_string(&view).unwrap();
    for private_field in [
        "cookie_info",
        "token_info",
        "SESSDATA",
        "fixture-access",
        "fixture-refresh",
        "bot-fixture-secret",
    ] {
        assert!(!output.contains(private_field));
    }
}

#[test]
fn unrelated_account_edits_do_not_delay_restream_renewal() {
    let temp = TestStore::new("accounts-renewal-age");
    main_login(&temp.1, 111);
    initialize(&temp.1, None).unwrap();
    let (mut registry, _) = load(&temp.1).unwrap();
    registry.accounts.get_mut("111").unwrap().saved_at = 7;
    temp.1
        .write(RECORD, serde_json::to_value(registry).unwrap())
        .unwrap();
    save(&temp.1, 222, "unrelated-fixture");
    assert_eq!(restream_updated_at(&temp.1).unwrap(), Some(7));
}

#[test]
fn existing_role_login_updates_the_manager_without_losing_saved_accounts() {
    let temp = TestStore::new("accounts-legacy-switch");
    main_login(&temp.1, 111);
    initialize(&temp.1, None).unwrap();
    temp.1
        .transaction(move |tx| {
            sync_role_login_tx(
                tx,
                Role::Restream,
                login(333, "new-main-fixture"),
                None,
                None,
            )
        })
        .unwrap();
    let view = public_snapshot(&temp.1).unwrap();
    assert_eq!(view["roles"]["restream"], "333");
    assert_eq!(view["accounts"].as_array().unwrap().len(), 2);
    assert_eq!(
        restream_login(&temp.1).unwrap().unwrap().2.token_info.mid,
        333
    );
}
