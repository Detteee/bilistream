use super::*;

fn temp_store() -> (std::path::PathBuf, std::sync::Arc<crate::storage::Store>) {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).unwrap();
    let root = std::env::temp_dir().join(format!(
        "bilistream-notify-api-{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ));
    let store =
        crate::storage::Store::open(root.join("data"), root.join("keys/master.key")).unwrap();
    (root, store)
}

const OPENID: &str = "SAMPLE0OPENID0VALUE0ABCDEF012345";

#[tokio::test]
async fn continuous_talk_and_optional_task_limit_round_trip_with_precise_errors() {
    use axum::extract::FromRequest;
    let (_root, store) = temp_store();
    let view = settings_view(&store).unwrap();
    assert_eq!(view["config"]["llm"]["talk"], 50);
    assert_eq!(view["config"]["llm"]["reply_tasks_per_hour"], Value::Null);
    for (willingness, limit) in [(0, Value::Null), (73, json!(123)), (100, Value::Null)] {
        let revision = settings_view(&store).unwrap()["revision"].as_u64().unwrap();
        update(
            &store,
            UpdateNotify {
                expected_revision: Some(revision),
                config: Some(json!({"llm":{"talk":willingness,"reply_tasks_per_hour":limit}})),
                ..Default::default()
            },
        )
        .unwrap();
        let saved = settings_view(&store).unwrap();
        assert_eq!(saved["config"]["llm"]["talk"], willingness);
        assert_eq!(saved["config"]["llm"]["reply_tasks_per_hour"], limit);
    }
    let before = store
        .read(crate::notify::store::CONFIG_RECORD)
        .unwrap()
        .unwrap();
    for (field, bad) in [
        ("talk", json!(-1)),
        ("talk", json!(101)),
        ("talk", json!(0.5)),
        ("talk", json!(true)),
        ("reply_tasks_per_hour", json!(0)),
        ("reply_tasks_per_hour", json!(601)),
        ("reply_tasks_per_hour", json!("20")),
    ] {
        let request = axum::http::Request::builder()
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(
                serde_json::to_vec(&json!({"config":{"llm":{field:bad}}})).unwrap(),
            ))
            .unwrap();
        // Exercise the same JSON extractor as the real handler: nested
        // numeric errors must reach field validation, never a serde422.
        let Json(decoded) = Json::<UpdateNotify>::from_request(request, &())
            .await
            .unwrap();
        let error = update(&store, decoded).unwrap_err();
        let (status, refusal) = body(error.into_response()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(refusal["data"]["code"], "invalid_field");
        assert_eq!(refusal["data"]["field"], format!("llm.{field}"));
        let after = store
            .read(crate::notify::store::CONFIG_RECORD)
            .unwrap()
            .unwrap();
        assert_eq!(after.value, before.value);
        assert_eq!(after.revision, before.revision);
    }
    let stale = update(
        &store,
        UpdateNotify {
            expected_revision: Some(before.revision - 1),
            config: Some(json!({"llm":{"talk":13}})),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(refusal(stale).code(), "revision_conflict");
    assert_eq!(settings_view(&store).unwrap()["config"]["llm"]["talk"], 100);
}

#[test]
fn fresh_config_always_sends_live_events_enabled_true_and_the_budget() {
    let (_root, store) = temp_store();
    let mut view = settings_view(&store).unwrap();
    assert_eq!(view["config"]["live_events_enabled"], json!(true));
    // Worker stopped: the read-only fields are still present.
    live_events_view(&mut view, &json!({"worker": "stopped"}));
    assert_eq!(view["pending_live_events"], json!([]));
    assert_eq!(view["wakeup_remaining"], json!(0));
    assert_eq!(view["wakeup_reserve"], json!(2));
    assert_eq!(view["wakeup_next_close_at"], Value::Null);
    assert_eq!(view["passive_window_open"], json!(false));
    // Copied by name from a running worker's status, nothing else.
    let status = json!({
        "pending_live_events": ["live_end"],
        "quota": {"wakeup_remaining": 3, "wakeup_reserve": 2,
                  "wakeup_next_close_at": 1_800_086_400u64, "passive_window_open": true,
                  "admin_last_message_at": 1_800_000_000u64},
    });
    let mut view = settings_view(&store).unwrap();
    live_events_view(&mut view, &status);
    assert_eq!(view["pending_live_events"], json!(["live_end"]));
    assert_eq!(view["wakeup_remaining"], json!(3));
    assert_eq!(view["passive_window_open"], json!(true));
    assert!(view.get("admin_last_message_at").is_none());
    // Saved off, it reads back off; a stored record without the key is true.
    let patch = UpdateNotify {
        config: Some(json!({"live_events_enabled": false})),
        expected_revision: Some(view["revision"].as_u64().unwrap()),
        ..Default::default()
    };
    update(&store, patch).unwrap();
    assert_eq!(
        settings_view(&store).unwrap()["config"]["live_events_enabled"],
        json!(false)
    );
    let legacy: crate::notify::NotifyConfig = serde_json::from_str("{}").unwrap();
    assert!(legacy.live_events_enabled);
}

#[test]
fn nodes_get_their_own_active_push_and_unknown_nodes_read_null() {
    let mut ledger = crate::notify::NotifyLedger::default();
    ledger.live.active_push.insert(
        "jp".into(),
        crate::notify::live_events::ActivePush {
            last_result: Some("rate_limited".into()),
            last_at: 1_800_000_000,
            refused_since: Some(1_800_000_000),
            month: crate::notify::live_events::shanghai_month(1_800_000_000),
            month_sent: 3,
        },
    );
    let nodes = with_active_push(
        vec![json!({"node_id": "jp"}), json!({"node_id": "ny"})],
        &ledger,
        1_800_000_100,
    );
    assert_eq!(nodes[0]["active_push"]["last_result"], "rate_limited");
    assert_eq!(nodes[0]["active_push"]["month_sent"], 3);
    assert_eq!(
        nodes[0]["active_push"]["refused_since"],
        "2027-01-15T16:00:00+08:00"
    );
    assert_eq!(nodes[1]["active_push"]["last_result"], Value::Null);
    assert_eq!(nodes[1]["active_push"]["month_sent"], 0);
}

fn writer_ok() -> Result<(), Refusal> {
    Ok(())
}

fn update(store: &crate::storage::Store, update: UpdateNotify) -> Result<Value, UpdateError> {
    apply_update(store, &update, "solo", &writer_ok)
}

fn refusal(error: UpdateError) -> Refusal {
    match error {
        UpdateError::Refused(refusal) => refusal,
        UpdateError::Status(status, message) => panic!("{status}: {message}"),
        other => panic!("{other:?}"),
    }
}

fn watch_catalog(store: &crate::storage::Store) {
    store
        .write(
            "channels.json",
            json!({"channels":[
                {"name":"canonical","aliases":[],"niconico_name":"nico alias",
                 "platforms":{"youtube":"UCtest","twitch":"TestLogin","niconico":"nico-test"}}
            ]}),
        )
        .unwrap();
}
#[test]
fn a_pre_migration_watch_record_is_refused_and_left_untouched() {
    let (_root, store) = temp_store();
    watch_catalog(&store);
    let legacy = json!({"watch":{"enabled":true,"channels":[
        {"platform":"youtube","channel_id":"UChistorical","name":"historical"}
    ]}});
    store.write(store::CONFIG_RECORD, legacy.clone()).unwrap();
    let error = settings_view(&store).unwrap_err();
    assert!(error.to_string().contains("旧版关注列表"), "{error}");
    assert_eq!(
        store.read(store::CONFIG_RECORD).unwrap().unwrap().value,
        legacy,
        "a refused record must not be rewritten"
    );
}

#[test]
fn a_stale_legacy_watch_body_cannot_overwrite_the_watch_list() {
    let (_root, store) = temp_store();
    watch_catalog(&store);
    let first = settings_view(&store).unwrap();
    let error = update(
        &store,
        UpdateNotify {
            config: Some(json!({"watch":{"enabled":true,"channels":[
                {"platform":"youtube","channel_id":"UCtest","name":"old"}
            ]}})),
            expected_revision: first["revision"].as_u64(),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(
        error,
        UpdateError::Watch(notify::config::WatchError {
            code: "invalid_field",
            ..
        })
    ));
    let mut after = settings_view(&store).unwrap();
    assert!(
        after["llm"]["participation"]["now"].as_u64().unwrap()
            >= first["llm"]["participation"]["now"].as_u64().unwrap()
    );
    after["llm"]["participation"]["now"] = first["llm"]["participation"]["now"].clone();
    assert_eq!(after, first);
}

#[test]
fn an_unresolved_configured_entry_can_be_saved_or_removed_but_not_newly_added() {
    let (_root, store) = temp_store();
    store
        .write(
            store::CONFIG_RECORD,
            json!({"watch":{"channels":[{"kind":"configured","name":"removed"}]}}),
        )
        .unwrap();
    let first = settings_view(&store).unwrap();
    assert_eq!(first["config"]["watch"]["channels"][0]["unresolved"], true);
    let saved = update(
        &store,
        UpdateNotify {
            config: Some(
                json!({"watch":{"enabled":true,"channels":first["config"]["watch"]["channels"]}}),
            ),
            expected_revision: first["revision"].as_u64(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(saved["config"]["watch"]["channels"][0]["name"], "removed");
    assert!(
        store.read(store::CONFIG_RECORD).unwrap().unwrap().value["watch"]["channels"][0]
            .get("unresolved")
            .is_none()
    );
    let removed = update(
        &store,
        UpdateNotify {
            config: Some(json!({"watch":{"channels":[]}})),
            expected_revision: saved["revision"].as_u64(),
            ..Default::default()
        },
    )
    .unwrap();
    let error = update(
        &store,
        UpdateNotify {
            config: Some(json!({"watch":{"channels":[{"kind":"configured","name":"removed"}]}})),
            expected_revision: removed["revision"].as_u64(),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(
        error,
        UpdateError::Watch(notify::config::WatchError {
            code: "watch_unknown_channel",
            ..
        })
    ));
}
#[tokio::test]
async fn watch_refusals_use_stable_envelopes_and_do_not_write_any_settings() {
    let (_root, store) = temp_store();
    watch_catalog(&store);
    let too_many: Vec<_> = (0..51).map(|i| json!({"kind":"manual","name":format!("name{i}"),"platforms":{"youtube":format!("UC{i}")}})).collect();
    for (code, entries) in [
        (
            "watch_duplicate",
            json!([
                {"kind":"configured","name":"canonical"},
                {"kind":"configured","name":"canonical"}
            ]),
        ),
        (
            "watch_unknown_channel",
            json!([{"kind":"configured","name":"missing"}]),
        ),
        ("watch_too_many", json!(too_many)),
        (
            "invalid_field",
            json!([{"kind":"manual","name":"","platforms":{"youtube":"UCvalid"}}]),
        ),
        ("invalid_field", json!([{"kind":"unknown","name":"x"}])),
    ] {
        let error = update(
            &store,
            UpdateNotify {
                config: Some(json!({"watch":{"enabled":true,"channels":entries}})),
                app_secret: Some("synthetic-unsaved-secret".into()),
                expected_revision: Some(0),
                ..Default::default()
            },
        )
        .unwrap_err();
        let (status, response) = body(error.into_response()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(response["success"], false);
        assert_eq!(response["data"]["code"], code);
        assert_eq!(response["data"]["field"], "watch.channels");
        assert!(store.read(store::CONFIG_RECORD).unwrap().is_none());
        assert!(store::load_secret(&store).unwrap().0.is_none());
    }
}

#[test]
fn update_merges_validates_and_never_echoes_the_secret() {
    let (root, store) = temp_store();
    let view = update(
        &store,
        UpdateNotify {
            config: Some(
                json!({"enabled": true, "qq": {"app_id": " 1234567890 "}, "confirm_secs": 90}),
            ),
            expected_revision: Some(0),
            app_secret: Some("synthetic-api-secret-marker".into()),
            expected_secret_revision: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    // F rule 16: write-only; only the flag goes out.
    assert!(view["config"]["qq"].get("app_id").is_none());
    assert_eq!(view["config"]["qq"]["appid_set"], true);
    assert_eq!(view["config"]["qq"]["app_id_hint"], "7890");
    assert!(!view.to_string().contains("1234567890"));
    assert_eq!(
        crate::notify::store::load_config(&store)
            .unwrap()
            .0
            .qq
            .app_id,
        "1234567890"
    );
    assert_eq!(view["config"]["confirm_secs"], 90);
    assert_eq!(view["config"]["cooldown_secs"], 1800);
    assert_eq!(view["appsecret_set"], true);
    assert!(
        view.get("app_secret_configured").is_none(),
        "deprecated duplicate removed"
    );
    assert_eq!(view["openid_set"], false);
    assert_eq!(view["openid_revision"], 0);
    assert!(view["openid_bound_at"].is_null());
    assert!(view["config"]["qq"].get("admin_openid").is_none());
    assert!(!view.to_string().contains("synthetic-api-secret-marker"));

    // Stale revision → 409 revision_conflict with the current revision;
    // the main config record is untouched.
    let stale = update(
        &store,
        UpdateNotify {
            config: Some(json!({"enabled": false})),
            expected_revision: Some(0),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let stale = refusal(stale);
    assert_eq!(
        stale.data,
        json!({"code": "revision_conflict", "current_revision": view["revision"]})
    );
    assert!(store.read("config.json").unwrap().is_none());

    // Out-of-range values are refused server-side.
    let revision = view["revision"].as_u64();
    let bad = update(
        &store,
        UpdateNotify {
            config: Some(json!({"cooldown_secs": 5})),
            expected_revision: revision,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(bad.status(), StatusCode::BAD_REQUEST);

    // A stale secret revision is a revision_conflict too (O3).
    let stale_secret = refusal(
        update(
            &store,
            UpdateNotify {
                app_secret: Some("another-secret".into()),
                expected_secret_revision: Some(0),
                ..Default::default()
            },
        )
        .unwrap_err(),
    );
    assert_eq!(stale_secret.code(), "revision_conflict");
    assert_eq!(
        stale_secret.data["current_revision"],
        view["secret_revision"]
    );

    // Clearing the secret.
    let cleared = update(
        &store,
        UpdateNotify {
            clear_app_secret: true,
            expected_secret_revision: view["secret_revision"].as_u64(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(cleared["appsecret_set"], false);
    assert!(cleared.get("app_secret_configured").is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn openid_is_write_only_and_validated_before_anything_is_saved() {
    let (root, store) = temp_store();
    let bad = |body: UpdateNotify| match update(&store, body).unwrap_err() {
        UpdateError::Status(status, message) => (status, message),
        other => panic!("{other:?}"),
    };
    // The old nested path is refused (and the value never echoed).
    let (status, message) = bad(UpdateNotify {
        config: Some(json!({"qq": {"admin_openid": OPENID}})),
        expected_revision: Some(0),
        ..Default::default()
    });
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(message, "请在管理员 openid 输入框中填写");
    // Even an empty nested value: the field no longer exists.
    let (status, _) = bad(UpdateNotify {
        config: Some(json!({"qq": {"admin_openid": ""}})),
        expected_revision: Some(0),
        ..Default::default()
    });
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, message) = bad(UpdateNotify {
        admin_openid: Some("not an id; DROP".into()),
        expected_openid_revision: Some(0),
        ..Default::default()
    });
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(!message.contains("DROP"));
    let (_, message) = bad(UpdateNotify {
        admin_openid: Some(OPENID.into()),
        ..Default::default()
    });
    assert_eq!(message, "缺少 expected_openid_revision");
    assert!(store.read(store::OPENID_RECORD).unwrap().is_none());
    assert!(store.read(store::CONFIG_RECORD).unwrap().is_none());

    // On the writer: saved sealed, response has booleans only.
    let view = update(
        &store,
        UpdateNotify {
            config: Some(json!({"enabled": true})),
            expected_revision: Some(0),
            admin_openid: Some(format!(" {OPENID} ")),
            expected_openid_revision: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(view["openid_set"], true);
    assert_eq!(view["openid_revision"], 1);
    assert!(view["openid_bound_at"].as_u64().is_some());
    assert_eq!(view["config"]["enabled"], true);
    assert!(!view.to_string().contains(OPENID));
    let loaded = store::load_openid(&store).unwrap();
    assert_eq!(loaded.openid.unwrap().expose(), OPENID);
    // Empty means unchanged.
    let view = update(
        &store,
        UpdateNotify {
            admin_openid: Some("  ".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(view["openid_revision"], 1);
    // Stale openid revision: revision_conflict, and the config in the
    // same body is not applied either.
    let conflict = refusal(
        update(
            &store,
            UpdateNotify {
                config: Some(json!({"enabled": false})),
                expected_revision: view["revision"].as_u64(),
                admin_openid: Some("OTHER0000000000000000000000000000".into()),
                expected_openid_revision: Some(0),
                ..Default::default()
            },
        )
        .unwrap_err(),
    );
    assert_eq!(
        conflict.data,
        json!({"code": "revision_conflict", "current_revision": 1})
    );
    assert!(store::load_config(&store).unwrap().0.enabled);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn openid_writes_on_a_non_writer_are_refused_and_save_nothing() {
    let (root, store) = temp_store();
    let not_owner = || Err(Refusal::not_owner("osaka-2", "修改管理员 openid"));
    let body = UpdateNotify {
        config: Some(json!({"enabled": true})),
        expected_revision: Some(0),
        admin_openid: Some(OPENID.into()),
        expected_openid_revision: Some(0),
        ..Default::default()
    };
    let refused = refusal(apply_update(&store, &body, "tokyo-1", &not_owner).unwrap_err());
    assert_eq!(
        refused.data,
        json!({"code": "not_owner", "owner": "osaka-2"})
    );
    assert!(refused.message.contains("osaka-2"));
    assert!(store.read(store::CONFIG_RECORD).unwrap().is_none());
    assert!(store.read(store::OPENID_RECORD).unwrap().is_none());
    let no_writer = || Err(Refusal::no_writer("修改管理员 openid"));
    let refused = refusal(apply_update(&store, &body, "tokyo-1", &no_writer).unwrap_err());
    assert_eq!(refused.data, json!({"code": "no_writer"}));
    // Config and AppSecret-only saves work on any node.
    let ok = apply_update(
        &store,
        &UpdateNotify {
            config: Some(json!({"enabled": true})),
            expected_revision: Some(0),
            app_secret: Some("synthetic-secret".into()),
            expected_secret_revision: Some(0),
            ..Default::default()
        },
        "tokyo-1",
        &no_writer,
    )
    .unwrap();
    assert_eq!(ok["appsecret_set"], true);
    // Unbind follows the same rule.
    let refused = refusal(apply_unbind(&store, 0, "tokyo-1", &not_owner).unwrap_err());
    assert_eq!(refused.code(), "not_owner");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn unbind_needs_the_revision_and_is_idempotent() {
    let (root, store) = temp_store();
    assert_eq!(parse_unbind(b""), None);
    assert_eq!(parse_unbind(b"{}"), None);
    assert_eq!(parse_unbind(b"{\"expected_openid_revision\":\"3\"}"), None);
    assert_eq!(parse_unbind(b"{\"expected_openid_revision\":3}"), Some(3));
    update(
        &store,
        UpdateNotify {
            admin_openid: Some(OPENID.into()),
            expected_openid_revision: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let stale = refusal(apply_unbind(&store, 0, "solo", &writer_ok).unwrap_err());
    assert_eq!(
        stale.data,
        json!({"code": "revision_conflict", "current_revision": 1})
    );
    let (view, was_set) = apply_unbind(&store, 1, "solo", &writer_ok).unwrap();
    assert!(was_set);
    assert_eq!(
        view,
        json!({"openid_set": false, "openid_bound_at": null, "openid_revision": 2})
    );
    let (view, was_set) = apply_unbind(&store, 2, "solo", &writer_ok).unwrap();
    assert!(!was_set);
    assert_eq!(
        view["openid_revision"], 2,
        "an unbound unbind changes nothing"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn mutating_routes_refuse_a_foreign_origin() {
    crate::install_crypto_provider();
    let (root, store) = temp_store();
    let auth = AuthState::open(store, None).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(axum::http::header::HOST, "127.0.0.1:3150".parse().unwrap());
    headers.insert(
        axum::http::header::ORIGIN,
        "https://evil.example".parse().unwrap(),
    );
    let generation = || Some(Extension(AuthGeneration(None)));
    let response = notify_bind(
        Extension(Arc::clone(&auth)),
        generation(),
        headers.clone(),
        Json(BindRequest::default()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = notify_test(Extension(Arc::clone(&auth)), generation(), headers.clone()).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response =
        notify_cancel_bind(Extension(Arc::clone(&auth)), generation(), headers.clone()).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = notify_unbind(
        Extension(Arc::clone(&auth)),
        generation(),
        headers.clone(),
        axum::body::Bytes::from_static(b"{\"expected_openid_revision\":1}"),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let response = update_notify(
        Extension(Arc::clone(&auth)),
        generation(),
        headers.clone(),
        Json(UpdateNotify::default()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    // No Origin at all (a non-browser or a form without one): refused too.
    headers.remove(axum::http::header::ORIGIN);
    let response = notify_cancel_bind(Extension(Arc::clone(&auth)), generation(), headers).await;
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let _ = std::fs::remove_dir_all(root);
}

async fn body(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

/// Every 503 from PUT /api/notify carries a stable JSON code: the
/// holder-unreachable refusal (a save, an openid save with credentials,
/// 清除) is `credentials_holder_unreachable`; any other 503 gets
/// `notify_unavailable`, never a bare 503.
#[tokio::test]
async fn every_503_is_json_with_a_stable_code() {
    use crate::notify::credentials::SaveError;
    let (status, json) = body(credentials_refused(SaveError::HolderUnreachable)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(json["success"], false);
    assert_eq!(json["data"]["code"], "credentials_holder_unreachable");
    let (status, json) = body(reply(StatusCode::SERVICE_UNAVAILABLE, None, "x")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(json["data"]["code"], UNAVAILABLE_CODE);
    let (_, json) = body(reply(
        StatusCode::SERVICE_UNAVAILABLE,
        Some(json!({"code": "own"})),
        "x",
    ))
    .await;
    assert_eq!(json["data"]["code"], "own", "an existing code is kept");
    let (status, json) =
        body(UpdateError::Credentials(SaveError::HolderUnreachable).into_response()).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(json["data"]["code"], "credentials_holder_unreachable");
    // Non-503 replies are unchanged.
    let (_, json) = body(reply(StatusCode::OK, None, "")).await;
    assert!(json["data"].is_null());
}

#[test]
fn the_settings_view_lists_the_font_catalog() {
    let (_root, store) = temp_store();
    let view = settings_view_for_tests(&store).unwrap();
    let card = &view["card_font"];
    assert_eq!(card["version"], 2);
    assert!(card["entries"].as_array().unwrap().is_empty());
    assert!(card.get("fonts").is_none());
    let templates = card["templates"].as_array().unwrap();
    assert_eq!(templates.len(), 5);
    assert!(templates.iter().any(|font| font["id"] == "marker_gothic"));
    assert!(templates.iter().all(|font| font["id"] != "openmoji"));
    assert_eq!(card["active"], json!([]));
    assert_eq!(card["emoji"]["id"], "openmoji");
    assert_eq!(card["emoji"]["active"], false);
}

#[test]
fn the_settings_view_carries_provider_cards_and_never_a_key() {
    let (_root, store) = temp_store();
    let mut cfg = notify::config::NotifyConfig::default();
    cfg.llm.providers = vec![
        notify::config::Provider {
            id: "p1".into(),
            name: "DeepSeek".into(),
            ..Default::default()
        },
        notify::config::Provider {
            id: "p2".into(),
            name: "备用".into(),
            ..Default::default()
        },
    ];
    store::save_providers(
        &store,
        &cfg,
        None,
        vec![notify::store::LlmProvider::new(
            "p1",
            "https://relay.example.com/v1",
            "sk-marker-key",
        )],
        None,
    )
    .unwrap();
    let view = settings_view_for_tests(&store).unwrap();
    let text = view.to_string();
    assert!(text.contains("\"llm\""), "面板要拿到 llm 视图");
    assert!(!text.contains("sk-marker-key"), "Key 不能出现在任何响应里");
    assert!(
        text.contains("relay.example.com"),
        "地址要回显：面板得能编辑它"
    );
    let rows = view["llm"]["providers"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "卡片来自设置，不是来自密钥记录");
    assert_eq!(rows[0]["id"], "p1");
    assert_eq!(rows[0]["name"], "DeepSeek");
    assert_eq!(rows[0]["base_url"], "https://relay.example.com/v1");
    assert_eq!(rows[0]["api_key_set"], true);
    // A card with no sealed half still shows: the operator has to be able
    // to find it and type the key.
    assert_eq!(rows[1]["id"], "p2");
    assert_eq!(rows[1]["base_url"], "");
    assert_eq!(rows[1]["api_key_set"], false);
    assert!(view["llm"]["memory"].as_array().unwrap().is_empty());
    // Fresh stores persist an explicitly selected editable built-in card.
    assert_eq!(view["llm"]["personas"]["revision"], 1);
    let cards = view["llm"]["personas"]["cards"].as_array().unwrap();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["id"], store::BUILTIN_CARD_ID);
    assert_eq!(view["llm"]["personas"]["default_id"], cards[0]["id"]);
    assert!(cards[0]["content"].as_str().unwrap().contains("聊天助手"));
}

#[tokio::test]
async fn image_collection_settings_round_trip_and_invalid_or_stale_updates_preserve_them() {
    let (_root, store) = temp_store();
    let initial = settings_view_for_tests(&store).unwrap();
    assert_eq!(initial["config"]["llm"]["collect_images"], false);
    assert_eq!(initial["config"]["llm"]["image_extra_hourly"], 6);
    let saved = update(
        &store,
        UpdateNotify {
            config: Some(json!({"llm":{"collect_images":true,"image_extra_hourly":9}})),
            expected_revision: initial["revision"].as_u64(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(saved["config"]["llm"]["collect_images"], true);
    let unrelated = update(
        &store,
        UpdateNotify {
            config: Some(json!({"llm":{"direct":false}})),
            expected_revision: saved["revision"].as_u64(),
            ..Default::default()
        },
    )
    .unwrap();
    for count in [0, 31] {
        let invalid = update(
            &store,
            UpdateNotify {
                config: Some(json!({"llm":{"image_extra_hourly":count}})),
                expected_revision: unrelated["revision"].as_u64(),
                ..Default::default()
            },
        )
        .unwrap_err();
        let (status, refused) = body(invalid.into_response()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            refused["data"],
            json!({"code":"invalid_field","field":"llm.image_extra_hourly"})
        );
    }
    let stale = update(
        &store,
        UpdateNotify {
            config: Some(json!({"llm":{"collect_images":false}})),
            expected_revision: initial["revision"].as_u64(),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(body(stale.into_response()).await.0, StatusCode::CONFLICT);
    let (stored, _) = store::load_config(&store).unwrap();
    assert!(stored.llm.collect_images);
    assert_eq!(stored.llm.image_extra_hourly, 9);
}

#[tokio::test]
async fn model_pairs_round_trip_without_rebinding_or_losing_omitted_fields() {
    let (_root, store) = temp_store();
    let initial = settings_view_for_tests(&store).unwrap();
    for field in ["vision_provider", "vision_model"] {
        assert_eq!(initial["config"]["llm"][field], "");
    }
    // A stale catalog choice is still a saved identity, not an instruction
    // to rebind to whichever provider later advertises this model id.
    let saved = update(
        &store,
        UpdateNotify {
            config: Some(json!({"llm": {
                "reply_routes": [{"provider_id":"writer","model_id":"shared"}],
                "vision_provider": " eyes ", "vision_model": " shared "
            }})),
            expected_revision: initial["revision"].as_u64(),
            ..Default::default()
        },
    )
    .unwrap();
    let view = settings_view_for_tests(&store).unwrap();
    assert_eq!(saved["config"]["llm"], view["config"]["llm"]);
    assert_eq!(
        view["config"]["llm"]["reply_routes"],
        json!([{"provider_id":"writer","model_id":"shared"}])
    );
    assert_eq!(view["config"]["llm"]["vision_provider"], "eyes");
    assert_eq!(view["config"]["llm"]["vision_model"], "shared");
    let unrelated = update(
        &store,
        UpdateNotify {
            config: Some(json!({"llm": {"direct": false}})),
            expected_revision: view["revision"].as_u64(),
            ..Default::default()
        },
    )
    .unwrap();
    let (stored, _) = store::load_config(&store).unwrap();
    assert_eq!(
        (
            stored.llm.reply_routes[0].provider_id.as_str(),
            stored.llm.reply_routes[0].model_id.as_str()
        ),
        ("writer", "shared")
    );
    assert_eq!(
        (
            stored.llm.vision_provider.as_str(),
            stored.llm.vision_model.as_str()
        ),
        ("eyes", "shared")
    );
    let before = serde_json::to_value(store.read(store::CONFIG_RECORD).unwrap()).unwrap();
    let invalid = update(
        &store,
        UpdateNotify {
            config: Some(json!({"llm": {"vision_model": ""}})),
            expected_revision: unrelated["revision"].as_u64(),
            ..Default::default()
        },
    )
    .unwrap_err();
    let (status, invalid) = body(invalid.into_response()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        invalid["data"],
        json!({"code":"invalid_field", "field":"llm.vision_model"})
    );
    let stale = update(
        &store,
        UpdateNotify {
            config: Some(
                json!({"llm": {"reply_routes": [{"provider_id":"other","model_id":"shared"}]}}),
            ),
            expected_revision: view["revision"].as_u64(),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(
        serde_json::to_value(store.read(store::CONFIG_RECORD).unwrap()).unwrap(),
        before
    );
}

#[tokio::test]
async fn model_route_groups_round_trip_order_empty_and_unavailable_pairs_with_cas() {
    let (_root, store) = temp_store();
    let initial = settings_view(&store).unwrap();
    assert_eq!(initial["config"]["llm"]["reply_routes"], json!([]));
    let reply = json!([
        {"provider_id":"missing","model_id":"second"},
        {"provider_id":"missing","model_id":"first"}
    ]);
    let saved = update(
        &store,
        UpdateNotify {
            expected_revision: initial["revision"].as_u64(),
            config: Some(json!({"llm":{"reply_routes":reply}})),
            ..Default::default()
        },
    )
    .unwrap();
    let read = shared_settings_view(&store).unwrap();
    assert_eq!(read["config"]["llm"]["reply_routes"], reply);
    let unrelated = update(
        &store,
        UpdateNotify {
            expected_revision: saved["revision"].as_u64(),
            config: Some(json!({"llm":{"direct":false}})),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(unrelated["config"]["llm"]["reply_routes"], reply);
    let before = serde_json::to_value(store.read(store::CONFIG_RECORD).unwrap()).unwrap();
    for (field, bad) in [
        ("reply_routes", Value::Null),
        ("planner_routes", Value::Null),
        (
            "reply_routes",
            json!([{"provider_id":"missing","model_id":""}]),
        ),
        (
            "planner_routes",
            json!([{"provider_id":"relay","model_id":"same"},{"provider_id":"relay","model_id":"same"}]),
        ),
        (
            "reply_routes",
            json!([{"provider_id":"relay","model_id":"same","extra":true}]),
        ),
    ] {
        let error = update(
            &store,
            UpdateNotify {
                expected_revision: unrelated["revision"].as_u64(),
                config: Some(json!({"llm":{field:bad}})),
                ..Default::default()
            },
        )
        .unwrap_err();
        let (status, error) = body(error.into_response()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error["data"]["field"], format!("llm.{field}"));
    }
    let stale = update(
        &store,
        UpdateNotify {
            expected_revision: saved["revision"].as_u64(),
            config: Some(json!({"llm":{"reply_routes":[]}})),
            ..Default::default()
        },
    )
    .unwrap_err();
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    assert_eq!(
        serde_json::to_value(store.read(store::CONFIG_RECORD).unwrap()).unwrap(),
        before
    );
    let empty = update(
        &store,
        UpdateNotify {
            expected_revision: unrelated["revision"].as_u64(),
            config: Some(json!({"llm":{"reply_routes":[]}})),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(empty["config"]["llm"]["reply_routes"], json!([]));
}

#[tokio::test]
async fn image_generation_settings_require_the_plugin_authority() {
    let (_root, store) = temp_store();
    let initial = settings_view(&store).unwrap();
    assert!(initial["config"]["llm"].get("image_generation").is_none());
    assert!(initial["config"]["llm"].get("planner_routes").is_none());
    let image = json!({"enabled":true,"provider_id":"relay","model_id":"example-image-model","per_group_hourly":4});
    let error = update(
        &store,
        UpdateNotify {
            expected_revision: initial["revision"].as_u64(),
            config: Some(json!({"llm":{"image_generation":image}})),
            ..Default::default()
        },
    )
    .unwrap_err();
    let (status, error) = body(error.into_response()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["data"]["field"], "llm.image_generation");
    for patch in [
        json!({"per_group_hourly":0}),
        json!({"per_group_hourly":31}),
        json!({"model_id":""}),
        json!({"provider_id":" relay"}),
    ] {
        let error = update(
            &store,
            UpdateNotify {
                expected_revision: initial["revision"].as_u64(),
                config: Some(json!({"llm":{"image_generation":patch}})),
                ..Default::default()
            },
        )
        .unwrap_err();
        let (status, error) = body(error.into_response()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(error["data"]["field"], "llm.image_generation");
    }
    assert_eq!(
        settings_view(&store).unwrap()["config"]["llm"],
        initial["config"]["llm"]
    );
}

#[test]
fn the_settings_view_labels_each_member_with_its_group() {
    let (_root, store) = temp_store();
    notify::groups::discovered(&store, "SAMPLE0GROUP0OPENID0VALUE0", 100, "node-a").unwrap();
    let roster = notify::groups::load(&store).unwrap();
    let local_id = roster.groups[0].local_id;
    notify::llm::memory::observe_member(
        &store,
        local_id,
        "synthetic-member-identity",
        notify::llm::memory::ObservedName::new(
            "测试成员",
            notify::llm::memory::names::NameSource::QqNickname,
            1_700_000_000,
        )
        .unwrap(),
        Arc::new(|| true),
    )
    .unwrap();
    let view = settings_view_for_tests(&store).unwrap();
    let rows = view["llm"]["members"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["local_id"], local_id);
    assert_eq!(rows[0]["group"], format!("群 {local_id}"));
    assert_eq!(rows[0]["at"], 1_700_000_000u64);
}

#[test]
fn the_settings_view_never_returns_a_group_openid() {
    let (_root, store) = temp_store();
    let openid = "SAMPLE0GROUP0OPENID0VALUE0";
    notify::groups::discovered(&store, openid, 100, "node-a").unwrap();
    let view = settings_view_for_tests(&store).unwrap();
    assert_eq!(view["groups"].as_array().unwrap().len(), 1);
    assert!(!view.to_string().contains(openid));
    assert_eq!(view["groups"][0]["name"], Value::Null);
}

#[test]
fn the_settings_view_exposes_real_memory_knobs_without_obsolete_paths() {
    let (_root, store) = temp_store();
    let openid = "SAMPLE0GROUP0OPENID0VALUE0";
    notify::groups::discovered(&store, openid, 100, "node-a").unwrap();
    let view = settings_view_for_tests(&store).unwrap();
    let knobs = &view["llm"]["memory_knobs"];
    assert_eq!(knobs["room_lines"], 16);
    assert_eq!(knobs["room_chars"], 2400);
    assert_eq!(knobs["short_turns"], 6);
    assert!(knobs.get("window_summary").is_none());
    assert!(knobs.get("extract").is_none());
    assert!(view["llm"].get("memory_summary_stats").is_none());
    let text = view.to_string();
    assert!(
        !text.contains(openid),
        "openid must not appear in settings view"
    );
    assert!(!text.contains("api_key"));
}

#[test]
fn learning_modes_round_trip_through_settings_patch_and_projection() {
    let (_root, store) = temp_store();
    let current = notify::config::NotifyConfig::default();
    let config = updated_config(
        &store,
        &current,
        &json!({"llm":{
            "enabled":true,
            "group_modes":{"7":"learn","8":"off"},
            "learning":{"search_enabled":true,"model_attempts_per_hour":18}
        }}),
    )
    .unwrap();
    store::save_config(&store, &config, None).unwrap();
    let view = settings_view_for_tests(&store).unwrap();
    assert_eq!(view["config"]["llm"]["group_modes"]["7"], "learn");
    assert_eq!(view["config"]["llm"]["group_modes"]["8"], "off");
    assert_eq!(view["config"]["llm"]["learning"]["search_enabled"], true);
    assert_eq!(
        view["config"]["llm"]["learning"]["model_attempts_per_hour"],
        18
    );
    assert_eq!(
        view["config"]["llm"]["learning"]["batches_per_scope_hour"],
        6
    );
    let loaded = store::load_config(&store).unwrap().0;
    assert!(loaded.llm.learning_enabled(7));
    assert!(!loaded.llm.chat_enabled(7));
    assert!(!loaded.llm.learning_enabled(8));
    assert!(loaded.llm.chat_enabled(9));
}

#[test]
fn old_memory_keys_are_ignored_without_losing_real_stored_knobs() {
    let (_root, store) = temp_store();
    let mut cfg = notify::config::NotifyConfig::default();
    cfg.llm.memory.room_lines = 22;
    cfg.llm.memory.short_turns = 8;
    store::save_config(&store, &cfg, None).unwrap();
    let (current, _) = store::load_config(&store).unwrap();
    let parsed = updated_config(
        &store,
        &current,
        &json!({
            "llm": {
                "memory": {
                    "window_summary": {
                        "enabled": true,
                        "summary_provider_id": "p1"
                    },
                    "extract": { "enabled": true, "every_k": 3 },
                    "fresh_half_days": 7
                }
            }
        }),
    )
    .unwrap();
    assert_eq!(parsed.llm.memory.room_lines, 22);
    assert_eq!(parsed.llm.memory.short_turns, 8);
    let saved = serde_json::to_value(parsed.llm.memory).unwrap();
    assert!(saved.get("fresh_half_days").is_none());
    assert!(saved.get("window_summary").is_none());
    assert!(saved.get("extract").is_none());
}

#[test]
fn tools_kb_search_default_off_in_settings_view() {
    let _stats = crate::notify::llm::tools::STATS_TEST_LOCK.blocking_lock();
    crate::notify::llm::tools::kb_stats::reset_for_tests();
    crate::notify::llm::tools::meme_stats::reset_for_tests();
    let (_root, store) = temp_store();
    let view = settings_view_for_tests(&store).unwrap();
    assert_eq!(view["llm"]["tools"]["kb_search_enabled"], false);
    assert_eq!(view["llm"]["tools"]["kb_max_uses"], 1);
    assert_eq!(view["llm"]["tools"]["meme_glossary_enabled"], true);
    assert_eq!(view["llm"]["tools"]["meme_lookup_enabled"], false);
    assert_eq!(view["llm"]["kb_stats"]["ok"], 0);
    assert_eq!(view["llm"]["kb_stats"]["empty"], 0);
    assert_eq!(view["llm"]["kb_stats"]["fail"], 0);
    assert_eq!(view["llm"]["meme_stats"]["ok"], 0);
    assert_eq!(view["llm"]["meme_stats"]["empty"], 0);
    assert_eq!(view["llm"]["meme_stats"]["fail"], 0);
    assert!(view["llm"]["memes"].as_array().unwrap().is_empty());
    let text = view.to_string();
    assert!(!text.contains("api_key"));
    // Keys name meme_lookup_enabled; the tool is not offered by default.
    assert!(text.contains("meme_lookup_enabled"));
    assert_eq!(view["llm"]["tools"]["meme_lookup_enabled"], false);
}

#[test]
fn saving_meme_knobs_does_not_clear_search_or_llm_keys() {
    let (_root, store) = temp_store();
    let mut cfg = notify::config::NotifyConfig::default();
    cfg.llm.search.enabled = true;
    cfg.llm.search.max_uses = 2;
    cfg.llm.search.active_id = "s1".into();
    cfg.llm.search.providers = vec![notify::config::SearchProvider {
        id: "s1".into(),
        name: "Bing".into(),
        kind: notify::config::SearchKind::Bing,
        base_url: String::new(),
        enabled: true,
    }];
    cfg.llm.reply_routes = vec![notify::config::ModelRoute {
        provider_id: "relay".into(),
        model_id: "keep-me".into(),
    }];
    cfg.llm.tools.kb_search_enabled = true;
    store::save_config(&store, &cfg, None).unwrap();
    let (current, _) = store::load_config(&store).unwrap();
    let parsed = updated_config(
        &store,
        &current,
        &json!({
            "llm": {
                "tools": {
                    "meme_glossary_enabled": true,
                    "meme_lookup_enabled": true
                }
            }
        }),
    )
    .unwrap();
    assert!(parsed.llm.tools.meme_glossary_enabled);
    assert!(parsed.llm.tools.meme_lookup_enabled);
    assert!(
        parsed.llm.tools.kb_search_enabled,
        "kb must survive meme save"
    );
    assert!(parsed.llm.search.enabled, "search must survive meme save");
    assert_eq!(parsed.llm.search.active_id, "s1");
    assert_eq!(parsed.llm.reply_routes, current.llm.reply_routes);
}

#[test]
fn knowledge_sources_default_to_on_demand_without_caption_grants() {
    let (_root, store) = temp_store();
    let view = settings_view_for_tests(&store).unwrap();
    assert!(view["llm"]["knowledge_sources"].is_null());
    assert!(view["config"]["llm"].get("knowledge_sources").is_none());
}

#[test]
fn source_maps_replace_the_prior_map_and_unrelated_edits_preserve_off_rules() {
    use notify::config::{KnowledgeReply, KnowledgeSource, LlmConfig};
    let (_root, store) = temp_store();
    let cfg = NotifyConfig {
        llm: LlmConfig {
            knowledge_sources: Some(std::collections::BTreeMap::from([
                (
                    "pack:shared".into(),
                    KnowledgeSource {
                        reply: KnowledgeReply::PriorityExcerpt,
                        caption: false,
                    },
                ),
                (
                    "doc-one".into(),
                    KnowledgeSource {
                        reply: KnowledgeReply::Off,
                        caption: false,
                    },
                ),
            ])),
            ..Default::default()
        },
        ..Default::default()
    };
    let echoed = updated_config(&store, &cfg, &json!({"llm":{"auto":true}})).unwrap();
    assert_eq!(
        echoed.llm.sources().unwrap()["doc-one"].reply,
        KnowledgeReply::Off
    );
    let replaced = updated_config(
        &store,
        &cfg,
        &json!({"llm":{"knowledge_sources":{"pack:shared":{"reply":"priority_excerpt","caption":true}}}}),
    )
    .unwrap();
    assert!(!replaced.llm.sources().unwrap().contains_key("doc-one"));
    assert!(replaced.llm.sources().unwrap()["pack:shared"].caption);
    let cleared =
        updated_config(&store, &replaced, &json!({"llm":{"knowledge_sources":{}}})).unwrap();
    assert_eq!(cleared.llm.sources(), Some(Default::default()));
}

#[test]
fn source_map_above_256_preserves_off_policy_through_api_save_and_retrieval() {
    use notify::config::{KnowledgeReply, KnowledgeSource};
    use notify::llm::knowledge;
    let (_root, store) = temp_store();
    let document = knowledge::upload(
        &store,
        "schedule.md",
        "Schedule",
        b"schedule private reference",
        knowledge::Scope::all(),
    )
    .unwrap();
    let off = KnowledgeSource {
        reply: KnowledgeReply::Off,
        caption: false,
    };
    let mut sources: std::collections::BTreeMap<_, _> = (0..300)
        .map(|index| (format!("a{index:04}"), off))
        .collect();
    sources.insert(document.id, off);
    let before = store::load_config(&store).unwrap();
    update(
        &store,
        UpdateNotify {
            config: Some(json!({"llm":{"knowledge_sources":sources}})),
            expected_revision: Some(before.1.unwrap_or(0)),
            ..Default::default()
        },
    )
    .unwrap();
    let saved = store::load_config(&store).unwrap().0;
    assert_eq!(saved.llm.sources().as_ref(), Some(&sources));
    assert!(knowledge::SourcePlan::of(&saved.llm)
        .reply(&store, "schedule", Some(1), Vec::new())
        .is_empty());
    let echoed = updated_config(&store, &saved, &json!({"llm":{"auto":true}})).unwrap();
    assert_eq!(echoed.llm.sources().as_ref(), Some(&sources));
}

#[test]
fn malformed_and_oversized_source_map_requests_leave_the_saved_policy_unchanged() {
    use notify::config::MAX_KNOWLEDGE_SOURCES;
    let (_root, store) = temp_store();
    update(
        &store,
        UpdateNotify {
            config: Some(
                json!({"llm":{"knowledge_sources":{"document":{"reply":"off","caption":false}}}}),
            ),
            expected_revision: Some(0),
            ..Default::default()
        },
    )
    .unwrap();
    let before = store::load_config(&store).unwrap();
    let oversized: serde_json::Map<String, Value> = (0..=MAX_KNOWLEDGE_SOURCES)
        .map(|index| {
            (
                format!("doc-{index}"),
                json!({"reply":"off","caption":false}),
            )
        })
        .collect();
    for sources in [
        json!({"document ":{"reply":"off"}}),
        json!({"document":{"reply":"off"}," document":{"reply":"on_demand"}}),
        json!({"document":{"replies":"off"}}),
        json!({"pack:":{"reply":"off"}}),
        Value::Object(oversized),
    ] {
        let error = update(
            &store,
            UpdateNotify {
                config: Some(json!({"llm":{"knowledge_sources":sources}})),
                expected_revision: before.1,
                ..Default::default()
            },
        )
        .unwrap_err();
        assert_eq!(error.parts().0, StatusCode::BAD_REQUEST);
        assert_eq!(store::load_config(&store).unwrap(), before);
    }
}

#[test]
fn saving_knowledge_sources_preserves_search_and_other_llm_settings() {
    let (_root, store) = temp_store();
    let mut cfg = notify::config::NotifyConfig::default();
    cfg.llm.search.enabled = true;
    cfg.llm.search.max_uses = 2;
    cfg.llm.search.active_id = "s1".into();
    cfg.llm.search.providers = vec![notify::config::SearchProvider {
        id: "s1".into(),
        name: "Bing".into(),
        kind: notify::config::SearchKind::Bing,
        base_url: String::new(),
        enabled: true,
    }];
    cfg.llm.reply_routes = vec![notify::config::ModelRoute {
        provider_id: "relay".into(),
        model_id: "keep-me".into(),
    }];
    cfg.llm.tools.kb_search_enabled = true;
    store::save_config(&store, &cfg, None).unwrap();
    let (current, _) = store::load_config(&store).unwrap();
    let parsed = updated_config(
        &store,
        &current,
        &json!({
            "llm": {
                "knowledge_sources": {
                    "pack:shared": {"reply":"priority_excerpt","caption":false},
                    "doc-caption": {"reply":"off","caption":true}
                }
            }
        }),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(parsed.llm.sources()).unwrap(),
        json!({
            "pack:shared": {"reply":"priority_excerpt","caption":false},
            "doc-caption": {"reply":"off","caption":true}
        })
    );
    assert!(
        parsed.llm.tools.kb_search_enabled,
        "kb must survive source save"
    );
    assert!(parsed.llm.search.enabled, "search must survive source save");
    assert_eq!(parsed.llm.search.active_id, "s1");
    assert_eq!(parsed.llm.reply_routes, current.llm.reply_routes);
}

#[test]
fn saving_tools_kb_knobs_does_not_clear_search_or_llm_shape() {
    let (_root, store) = temp_store();
    let mut cfg = notify::config::NotifyConfig::default();
    cfg.llm.search.enabled = true;
    cfg.llm.search.max_uses = 2;
    cfg.llm.search.active_id = "s1".into();
    cfg.llm.search.providers = vec![notify::config::SearchProvider {
        id: "s1".into(),
        name: "Bing".into(),
        kind: notify::config::SearchKind::Bing,
        base_url: String::new(),
        enabled: true,
    }];
    cfg.llm.reply_routes = vec![notify::config::ModelRoute {
        provider_id: "relay".into(),
        model_id: "keep-me".into(),
    }];
    store::save_config(&store, &cfg, None).unwrap();
    let (current, _) = store::load_config(&store).unwrap();
    let parsed = updated_config(
        &store,
        &current,
        &json!({
            "llm": {
                "tools": {
                    "kb_search_enabled": true,
                    "kb_max_uses": 2
                }
            }
        }),
    )
    .unwrap();
    assert!(parsed.llm.tools.kb_search_enabled);
    assert_eq!(parsed.llm.tools.kb_max_uses, 2);
    assert!(parsed.llm.search.enabled, "search must survive tools save");
    assert_eq!(parsed.llm.search.active_id, "s1");
    assert_eq!(parsed.llm.search.providers.len(), 1);
    assert_eq!(parsed.llm.reply_routes, current.llm.reply_routes);
}
