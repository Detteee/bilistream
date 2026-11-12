#[test]
fn deleting_one_groups_memory_leaves_the_others() {
    let store = TestStore::new("llm-api-memory");
    let episodes = vec![
        memory::Episode {
            local_id: 7,
            text: "七号群\n聊过这个".to_string(),
            at: 1,
            ..memory::Episode::default()
        },
        memory::Episode {
            local_id: 9,
            text: "九号群\n也聊过".to_string(),
            at: 2,
            ..memory::Episode::default()
        },
    ];
    memory::save_episodes(&store.1, &episodes).expect("写入情景");
    let revision = apply_memory_delete(&store.1, Some(7)).expect("删七号群");
    assert!(revision > 0);
    let left = memory::load_episodes(&store.1).unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].local_id, 9, "别的群不能被牵连");

    let revision = apply_memory_delete(&store.1, None).expect("清空全部");
    assert!(revision > 0);
    assert!(memory::load_episodes(&store.1).unwrap().is_empty());
}

#[test]
fn clearing_an_already_empty_record_is_not_a_write() {
    let store = TestStore::new("llm-api-empty");
    assert_eq!(
        apply_memory_delete(&store.1, None).expect("空记录"),
        0,
        "没有可删的就不写记录"
    );
    assert_eq!(apply_memory_delete(&store.1, Some(7)).expect("空记录"), 0);
}

#[test]
fn the_memory_view_labels_each_row_with_its_group_name() {
    let store = TestStore::new("llm-api-memory-view");
    memory::save_episodes(
        &store.1,
        &[
            memory::Episode {
                local_id: 7,
                text: "七号群\n聊过这个".to_string(),
                at: 1,
                ..memory::Episode::default()
            },
            memory::Episode {
                local_id: 11,
                text: "被踢的群\n还在记录里".to_string(),
                at: 2,
                ..memory::Episode::default()
            },
        ],
    )
    .expect("写入情景");
    let names = std::collections::HashMap::from([(7u32, "某某群".to_string())]);
    let view = memory_view(&store.1, &names);
    let rows = view.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["group"], "某某群");
    assert_eq!(rows[1]["group"], "", "名册里没有的群留空，但行还在");
    assert_eq!(rows[1]["local_id"], 11);
    assert!(rows
        .iter()
        .all(|row| row.get("entry_id").is_none() && row.get("entry_revision").is_none()));
}

#[test]
fn the_member_view_names_the_group_and_never_the_openid() {
    let store = TestStore::new("llm-api-members");
    memory::save_member(
        &store.1,
        7,
        "openid-of-someone",
        "阿草",
        "常来，爱吐槽",
        100,
    )
    .expect("写入档案");
    let names = std::collections::HashMap::from([(7u32, "落日飞车".to_string())]);

    let view = member_view(&store.1, &names);
    let rows = view.as_array().expect("数组");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["group"], "落日飞车");
    assert_eq!(rows[0]["label"], "阿草");
    assert_eq!(rows[0]["facts"], "常来，爱吐槽");
    assert_eq!(rows[0]["local_id"], 7);
    assert!(
        !view.to_string().contains("openid-of-someone"),
        "面板只认加盐后的键，openid 不出现在任何响应里"
    );

    // 群名丢了也要有一行，否则面板会把档案整片吞掉。
    let orphan = member_view(&store.1, &std::collections::HashMap::new());
    assert_eq!(orphan[0]["group"], "");
    assert_eq!(orphan[0]["key"], rows[0]["key"]);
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
async fn learned_memory_projection_merges_identity_and_deletes_only_the_cas_target() {
    use crate::notify::llm::learning::{self, Audience, Domain, Kind, Origin};
    use axum::{body::Body, http::Request, routing::delete, Router};
    use tower::ServiceExt;
    let temporary = TestStore::new("learned-memory-panel-api");
    for identity in ["qq-person", "bili-person"] {
        memory::observe_member(
            &temporary.1,
            1,
            identity,
            memory::ObservedName::new("同名", memory::names::NameSource::QqNickname, 10)
                .unwrap(),
            Arc::new(|| true),
        )
        .unwrap();
    }
    let members = memory::load_members(&temporary.1).unwrap();
    let domain = Domain::QqGroup {
        local_id: 1,
        binding: "a".repeat(64),
    };
    let origin = Origin::QqGroup {
        local_id: 1,
        binding: "a".repeat(64),
    };
    let saved_origin = origin.clone();
    temporary
        .1
        .transaction(move |transaction| {
            let mut record = transaction.read("notify-llm-memory")?.unwrap().value;
            for member in record["members"].as_array_mut().unwrap() {
                member["origin"] = json!(saved_origin);
            }
            transaction.write("notify-llm-memory", record)
        })
        .unwrap();
    let evidence = learning::Evidence {
        id: "e1".into(),
        source: learning::Source::Runtime {
            reference: "fixture_event".into(),
            subject: "fixture_subject".into(),
        },
        audience: Audience::Global,
        public_topic: true,
        observed_at: crate::storage::now(),
        occurred_at: None,
        excerpt: "测试依据".into(),
    };
    let mut member_evidence = evidence.clone();
    member_evidence.id = "e2".into();
    member_evidence.source = learning::Source::Runtime {
        reference: "fixture_member_event".into(),
        subject: "fixture_subject".into(),
    };
    let values = [
        learning::Value {
            kind: Kind::Episode,
            topic: "APEX".into(),
            predicate: "活动".into(),
            text: "本群新学到的事件".into(),
            context: String::new(),
            audience: Audience::Community {
                domain: domain.clone(),
            },
            status: learning::Status::Observed,
            evidence_ids: vec!["e1".into()],
            valid_from: None,
            expires_at: None,
        },
        learning::Value {
            kind: Kind::MemberNote,
            topic: "成员偏好".into(),
            predicate: "备注".into(),
            text: "只属于第一位成员的学习备注".into(),
            context: String::new(),
            audience: Audience::Member {
                domain: domain.clone(),
                origin: origin.clone(),
                key: members[0].key.clone(),
            },
            status: learning::Status::Observed,
            evidence_ids: vec!["e2".into()],
            valid_from: None,
            expires_at: None,
        },
    ];
    let batch = learning::freeze(
        &temporary.1,
        learning::BatchDraft {
            id: "lb_panel_projection".into(),
            usage_batch_id: None,
            captured_at: crate::storage::now(),
            guard: learning::Guard {
                domain: domain.clone(),
                source: origin,
                deletion_generation: 0,
                memory_generation: 0,
                link_generation: 0,
                permission_generation: "test_permissions".into(),
                retirement_epoch: 0,
            },
            cursor: 1,
            evidence: vec![evidence, member_evidence],
            candidates: values
                .iter()
                .cloned()
                .map(|value| learning::Candidate {
                    target_id: None,
                    expected_revision: 0,
                    before: None,
                    value,
                })
                .collect(),
            usage: Default::default(),
        },
    )
    .unwrap();
    learning::commit(&temporary.1, &batch.draft.id, &batch.draft.guard).unwrap();
    let names = std::collections::HashMap::from([(1, "示例群".into())]);
    let (episodes, profiles, _) = long_memory_view(&temporary.1, &names);
    assert_eq!(episodes.as_array().unwrap().len(), 1);
    assert_eq!(profiles.as_array().unwrap().len(), 2);
    assert_eq!(
        profiles
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["facts"].as_str().unwrap().contains("学习备注"))
            .count(),
        1
    );
    assert_eq!(
        profiles
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["key"] == members[0].key)
            .unwrap()["display_name"],
        "同名"
    );
    let row = &episodes[0];
    let projected_entry = learning::entry(&temporary.1, &values[0].identity()).unwrap();
    assert_eq!(row["entry_id"], projected_entry.id);
    assert_eq!(row["entry_revision"], projected_entry.revision);
    assert_eq!(row["topic"], projected_entry.value.topic);
    assert_eq!(row["audience"], json!(projected_entry.value.audience));
    let path=format!("/?local_id=1&id={}&expected_revision={}&expected_generation={}&expected_knowledge_receipt={}",row["id"].as_str().unwrap(),row["memory_revision"],row["memory_generation"],row["knowledge_receipt"].as_str().unwrap());
    let auth = AuthState::open(Arc::clone(&temporary.1), None).unwrap();
    let app = Router::new()
        .route("/", delete(delete_llm_memory))
        .layer(Extension(auth))
        .layer(Extension(AuthGeneration(None)));
    let request = || {
        Request::delete(&path)
            .header("host", "127.0.0.1")
            .header("origin", "http://127.0.0.1")
            .body(Body::empty())
            .unwrap()
    };
    learning::mark_reviewed_guarded(&temporary.1, &batch.change_id(0), &|| true).unwrap();
    assert_eq!(
        app.clone().oneshot(request()).await.unwrap().status(),
        StatusCode::CONFLICT
    );
    let (refreshed, _, _) = long_memory_view(&temporary.1, &names);
    assert_eq!(refreshed[0]["memory_revision"], row["memory_revision"]);
    let path=format!("/?local_id=1&id={}&expected_revision={}&expected_generation={}&expected_knowledge_receipt={}",refreshed[0]["id"].as_str().unwrap(),refreshed[0]["memory_revision"],refreshed[0]["memory_generation"],refreshed[0]["knowledge_receipt"].as_str().unwrap());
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
    let (episodes, profiles, _) = long_memory_view(&temporary.1, &names);
    assert!(episodes.as_array().unwrap().is_empty());
    assert_eq!(profiles.as_array().unwrap().len(), 2);
    assert!(profiles
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["facts"].as_str().unwrap().contains("学习备注")));

    let other_domain = Domain::QqGroup {
        local_id: 1,
        binding: "b".repeat(64),
    };
    let other_origin = Origin::QqGroup {
        local_id: 1,
        binding: "b".repeat(64),
    };
    let mut other_value = values[1].clone();
    other_value.audience = Audience::Member {
        domain: other_domain.clone(),
        origin: other_origin.clone(),
        key: members[0].key.clone(),
    };
    other_value.text = "另一绑定的独立备注".into();
    let mut draft = batch.draft.clone();
    draft.id = "lb_panel_other_binding".into();
    draft.guard.domain = other_domain;
    draft.guard.source = other_origin;
    draft.guard.memory_generation = memory::panel_snapshot(&temporary.1).unwrap().generation;
    draft.evidence.retain(|evidence| evidence.id == "e2");
    draft.evidence[0].source = learning::Source::Runtime {
        reference: "other_binding_event".into(),
        subject: "fixture_subject".into(),
    };
    draft.candidates = vec![learning::Candidate {
        target_id: None,
        expected_revision: 0,
        before: None,
        value: other_value,
    }];
    let other_batch = learning::freeze(&temporary.1, draft).unwrap();
    learning::commit(
        &temporary.1,
        &other_batch.draft.id,
        &other_batch.draft.guard,
    )
    .unwrap();
    let (_, profiles, _) = long_memory_view(&temporary.1, &names);
    assert_eq!(profiles.as_array().unwrap().len(), 3);
    let orphan = profiles
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["facts"] == "另一绑定的独立备注")
        .unwrap();
    assert_eq!(orphan["name_editable"], false);
    assert_ne!(orphan["display_name"], "同名");
    assert_eq!(orphan["selection"]["legacy"], false);
    let mut url = reqwest::Url::parse("http://127.0.0.1/").unwrap();
    url.query_pairs_mut()
        .append_pair("local_id", "1")
        .append_pair("key", orphan["key"].as_str().unwrap())
        .append_pair("expected_revision", &orphan["memory_revision"].to_string())
        .append_pair(
            "expected_generation",
            &orphan["memory_generation"].to_string(),
        )
        .append_pair(
            "expected_knowledge_receipt",
            orphan["knowledge_receipt"].as_str().unwrap(),
        )
        .append_pair("selection", &orphan["selection"].to_string());
    let path = format!("/?{}", url.query().unwrap());
    let auth = AuthState::open(Arc::clone(&temporary.1), None).unwrap();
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
    let (_, profiles, _) = long_memory_view(&temporary.1, &names);
    assert_eq!(profiles.as_array().unwrap().len(), 2);
    assert!(profiles
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["facts"].as_str().unwrap().contains("学习备注")));
}
