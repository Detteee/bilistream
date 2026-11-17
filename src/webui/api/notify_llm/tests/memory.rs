fn observe_test_member(store: &crate::storage::Store, local_id: u32, identity: &str, name: &str) {
    memory::observe_member(
        store,
        local_id,
        identity,
        memory::ObservedName::new(name, memory::names::NameSource::QqNickname, 100).unwrap(),
        Arc::new(|| true),
    )
    .unwrap();
}

#[test]
fn clearing_one_groups_members_preserves_other_groups_and_salt() {
    let store = TestStore::new("llm-api-member-clear");
    observe_test_member(&store.1, 7, "person-a", "成员甲");
    observe_test_member(&store.1, 9, "person-b", "成员乙");
    let before = store.1.read(memory::MEMORY_RECORD).unwrap().unwrap();
    memory::clear_members(
        &store.1,
        Some(7),
        None,
        None,
        Some(before.revision),
        Arc::new(|| true),
    )
    .unwrap();
    let remaining = memory::load_members(&store.1).unwrap();
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].local_id, 9);
    let after = store.1.read(memory::MEMORY_RECORD).unwrap().unwrap();
    assert_eq!(before.value["salt"], after.value["salt"]);
    assert!(memory::clear_members(
        &store.1,
        None,
        None,
        None,
        Some(before.revision),
        Arc::new(|| true)
    )
    .is_err());
    memory::clear_members(
        &store.1,
        None,
        None,
        None,
        Some(after.revision),
        Arc::new(|| true),
    )
    .unwrap();
    assert!(memory::load_members(&store.1).unwrap().is_empty());
}

#[test]
fn member_view_keeps_group_labels_and_hides_platform_identity() {
    let store = TestStore::new("llm-api-member-view");
    observe_test_member(&store.1, 7, "opaque-platform-identity", "成员甲");
    let names = std::collections::HashMap::from([(7u32, "测试群".into())]);
    let view = member_view(&store.1, &names);
    assert_eq!(view[0]["group"], "测试群");
    assert_eq!(view[0]["display_name"], "成员甲");
    assert_eq!(view[0]["local_id"], 7);
    assert!(!view.to_string().contains("opaque-platform-identity"));
    assert!(view[0].get("facts").is_none());
    let orphan = member_view(&store.1, &Default::default());
    assert_eq!(orphan[0]["group"], "");
    assert_eq!(orphan[0]["key"], view[0]["key"]);
}

#[tokio::test]
async fn member_name_api_uses_name_revision_and_keeps_duplicate_people_separate() {
    use axum::{body::Body, http::Request, routing::post, Router};
    use tower::ServiceExt;
    let temporary = TestStore::new("member-name-api-cas");
    for identity in ["first-person", "second-person"] {
        memory::observe_member(
            &temporary.1,
            1,
            identity,
            memory::ObservedName::new("同名成员", memory::names::NameSource::QqNickname, 10)
                .unwrap(),
            Arc::new(|| true),
        )
        .unwrap();
    }
    let rows = memory::load_members(&temporary.1).unwrap();
    let target = &rows[0];
    let auth = AuthState::open(Arc::clone(&temporary.1), None).unwrap();
    let app = Router::new()
        .route("/", post(update_llm_member_name))
        .layer(Extension(auth))
        .layer(Extension(AuthGeneration(None)));
    let request = |revision| {
        Request::post("/")
        .header("content-type", "application/json").header("host", "127.0.0.1").header("origin", "http://127.0.0.1")
        .body(Body::from(serde_json::to_vec(&json!({"local_id":1,"key":target.key,"name":"人工偏好称呼","expected_revision":revision})).unwrap())).unwrap()
    };
    let response = app
        .clone()
        .oneshot(request(target.names.revision))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let response = app.oneshot(request(target.names.revision)).await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let view = member_view(&temporary.1, &std::collections::HashMap::new());
    let rows = view.as_array().unwrap();
    assert_eq!(
        rows.iter()
            .filter(|row| row["display_name"] == "人工偏好称呼")
            .count(),
        1
    );
    assert_eq!(
        rows.iter()
            .filter(|row| row["display_name"] == "同名成员")
            .count(),
        1
    );
    assert_eq!(
        rows.iter().find(|row| row["key"] == target.key).unwrap()["names"]["revision"],
        target.names.revision + 1
    );
}

#[tokio::test]
async fn explicit_notes_keep_exact_origin_and_member_delete_rechecks_revision() {
    use crate::notify::scope::{Audience, Domain, Origin};
    use axum::{body::Body, http::Request, routing::delete, Router};
    use tower::ServiceExt;
    let store = TestStore::new("member-notes-origin-delete");
    observe_test_member(&store.1, 1, "person-a", "同名成员");
    observe_test_member(&store.1, 1, "person-b", "同名成员");
    let members = memory::load_members(&store.1).unwrap();
    let key = members[0].key.clone();
    let origin = Origin::QqGroup {
        local_id: 1,
        binding: "a".repeat(64),
    };
    let other_origin = Origin::QqGroup {
        local_id: 1,
        binding: "b".repeat(64),
    };
    let note = |id: &str, binding: &str, text: &str| memory::curated::Note {
        id: id.into(),
        revision: 1,
        audience: Audience::Member {
            domain: Domain::QqGroup {
                local_id: 1,
                binding: binding.into(),
            },
            origin: Origin::QqGroup {
                local_id: 1,
                binding: binding.into(),
            },
            key: key.clone(),
        },
        text: text.into(),
        principal: "operator".into(),
        operation_id: format!("operation_{id}"),
        at: 100,
        enabled: true,
        valid_from: None,
        expires_at: None,
    };
    let mut record = store.1.read(memory::MEMORY_RECORD).unwrap().unwrap().value;
    record["members"][0]["origin"] = json!(origin);
    record["notes"] = json!([
        note("note_current", &"a".repeat(64), "人工备注"),
        note("note_other", &"b".repeat(64), "另一绑定备注")
    ]);
    store.1.write(memory::MEMORY_RECORD, record).unwrap();
    let view = member_view(&store.1, &Default::default());
    let rows = view.as_array().unwrap();
    assert_eq!(rows.len(), 3);
    let bound = rows
        .iter()
        .find(|row| row["key"] == key && row["origin"] == json!(origin))
        .unwrap();
    assert_eq!(bound["notes"][0]["text"], "人工备注");
    let orphan = rows
        .iter()
        .find(|row| row["origin"] == json!(other_origin))
        .unwrap();
    assert_eq!(orphan["name_editable"], false);
    assert_ne!(orphan["display_name"], "同名成员");
    assert_eq!(
        orphan["selection"],
        json!({"domain":Domain::QqGroup{local_id:1,binding:"b".repeat(64)},"origin":other_origin})
    );
    let mut url = reqwest::Url::parse("http://127.0.0.1/").unwrap();
    url.query_pairs_mut()
        .append_pair("local_id", "1")
        .append_pair("key", &key)
        .append_pair("expected_revision", &orphan["memory_revision"].to_string())
        .append_pair(
            "expected_generation",
            &orphan["memory_generation"].to_string(),
        )
        .append_pair("selection", &orphan["selection"].to_string());
    let path = format!("/?{}", url.query().unwrap());
    let auth = AuthState::open(Arc::clone(&store.1), None).unwrap();
    let app = Router::new()
        .route("/", delete(delete_llm_member))
        .layer(Extension(auth))
        .layer(Extension(AuthGeneration(None)));
    let request = || {
        Request::delete(&path)
            .header("host", "127.0.0.1")
            .header("origin", "http://127.0.0.1")
            .body(Body::empty())
            .unwrap()
    };
    assert_eq!(
        app.clone().oneshot(request()).await.unwrap().status(),
        StatusCode::OK
    );
    assert_eq!(
        app.oneshot(request()).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let after = member_view(&store.1, &Default::default());
    assert_eq!(after.as_array().unwrap().len(), 2);
    assert!(after
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["notes"][0]["text"] == "人工备注"));
    assert_eq!(memory::load_members(&store.1).unwrap().len(), 2);
}
