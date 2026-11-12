fn provider_card(
    id: &str,
    name: &str,
    base_url: &str,
    api_key: Option<&str>,
) -> ProviderUpdate {
    ProviderUpdate {
        id: id.to_string(),
        name: name.to_string(),
        base_url: base_url.to_string(),
        api_key: api_key.map(str::to_string),
        protocol: crate::notify::config::Protocol::ChatCompletions,
        auth: crate::notify::config::Auth::Auto,
        thinking_format: crate::notify::config::ThinkingFormat::Auto,
        models: Vec::new(),
    }
}

fn update(providers: Vec<ProviderUpdate>) -> ProvidersUpdate {
    ProvidersUpdate {
        expected_revision: None,
        expected_secret_revision: None,
        providers,
    }
}

fn model(id: &str) -> ModelUpdate {
    ModelUpdate {
        id: id.to_string(),
        name: String::new(),
        vision: false,
        context_window: 0,
        max_tokens: 512,
        reasoning: String::new(),
        efforts: Vec::new(),
    }
}

#[test]
fn a_saved_provider_round_trips_and_the_reply_never_carries_the_key() {
    let store = TestStore::new("llm-api-providers");
    let mut body = update(vec![provider_card(
        "",
        "DeepSeek",
        "https://api.deepseek.com",
        Some("sk-marker-value"),
    )]);
    let view = apply_providers(&store.1, &mut body).expect("第一次保存");

    let text = serde_json::to_string(&view).unwrap();
    assert!(
        !text.contains("sk-marker-value"),
        "响应里不能有 Key：{text}"
    );
    assert_eq!(view["providers"][0]["id"], "p1", "新行由服务端发号");
    assert_eq!(view["providers"][0]["name"], "DeepSeek");
    assert_eq!(
        view["providers"][0]["base_url"], "https://api.deepseek.com",
        "地址要回显，面板得能编辑它"
    );
    assert_eq!(view["providers"][0]["api_key_set"], true);
    // The store's revision counter is global, so the exact number is not
    // the point — that it moved, and that the record agrees, is.
    assert!(view["secret_revision"].as_u64().unwrap() > 0);
    let (_, revision) = store::load_llm_providers(&store.1).unwrap();
    assert_eq!(view["secret_revision"].as_u64(), revision);

    let (stored, _) = store::load_llm_providers(&store.1).unwrap();
    assert_eq!(stored[0].id, "p1");
    assert_eq!(stored[0].api_key.to_string(), "sk-marker-value");
}

#[test]
fn an_omitted_key_keeps_the_stored_one_while_the_url_changes() {
    let store = TestStore::new("llm-api-providers-keep");
    apply_providers(
        &store.1,
        &mut update(vec![provider_card(
            "",
            "A",
            "https://a.example.com",
            Some("sk-keep"),
        )]),
    )
    .expect("第一次保存");
    // The panel edits the address only; the key field is absent.
    apply_providers(
        &store.1,
        &mut update(vec![provider_card(
            "p1",
            "A",
            "https://b.example.com",
            None,
        )]),
    )
    .expect("第二次保存");
    let (stored, _) = store::load_llm_providers(&store.1).unwrap();
    assert_eq!(stored[0].base_url, "https://b.example.com");
    assert_eq!(stored[0].api_key.to_string(), "sk-keep");
}

#[test]
fn an_empty_key_clears_the_stored_one() {
    let store = TestStore::new("llm-api-providers-clear");
    apply_providers(
        &store.1,
        &mut update(vec![provider_card(
            "",
            "A",
            "https://a.example.com",
            Some("sk-a"),
        )]),
    )
    .expect("第一次保存");
    let view = apply_providers(
        &store.1,
        &mut update(vec![provider_card(
            "p1",
            "A",
            "https://a.example.com",
            Some(""),
        )]),
    )
    .expect("清空 Key");
    assert_eq!(view["providers"][0]["api_key_set"], false);
    let (stored, _) = store::load_llm_providers(&store.1).unwrap();
    assert!(stored[0].api_key.is_empty());
    assert_eq!(stored[0].base_url, "https://a.example.com", "地址留着");
}

#[test]
fn a_deleted_row_takes_its_key_with_it_and_does_not_hand_it_to_the_next() {
    let store = TestStore::new("llm-api-providers-delete");
    apply_providers(
        &store.1,
        &mut update(vec![
            provider_card("", "A", "https://a.example.com", Some("sk-a")),
            provider_card("", "B", "https://b.example.com", Some("sk-b")),
        ]),
    )
    .expect("两次保存");
    // Deleting the first card: the panel now sends only B.
    let view = apply_providers(
        &store.1,
        &mut update(vec![provider_card(
            "p2",
            "B",
            "https://b.example.com",
            None,
        )]),
    )
    .expect("删掉第一张");
    assert_eq!(view["providers"][0]["id"], "p2");
    assert_eq!(view["providers"][0]["api_key_set"], true);
    let (stored, _) = store::load_llm_providers(&store.1).unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].id, "p2");
    assert_eq!(stored[0].api_key.to_string(), "sk-b");
    let (cfg, _) = store::load_config(&store.1).unwrap();
    assert_eq!(cfg.llm.providers.len(), 1);
    assert_eq!(cfg.llm.providers[0].id, "p2");
}

#[test]
fn a_new_card_never_reuses_a_deleted_id() {
    // Reuse would pair the new card with the deleted card's stored address
    // and key, which is a credential transplant by another name.
    let store = TestStore::new("llm-api-providers-id");
    apply_providers(
        &store.1,
        &mut update(vec![provider_card(
            "",
            "A",
            "https://a.example.com",
            Some("sk-a"),
        )]),
    )
    .expect("第一次保存");
    let view = apply_providers(
        &store.1,
        &mut update(vec![provider_card("", "B", "https://b.example.com", None)]),
    )
    .expect("换一张");
    assert_eq!(view["providers"][0]["id"], "p2");
    assert_eq!(view["providers"][0]["api_key_set"], false);
}

#[test]
fn the_same_id_twice_is_refused_rather_than_duplicated() {
    let store = TestStore::new("llm-api-providers-dupe");
    apply_providers(
        &store.1,
        &mut update(vec![provider_card(
            "",
            "A",
            "https://a.example.com",
            Some("sk-a"),
        )]),
    )
    .expect("第一次保存");
    match apply_providers(
        &store.1,
        &mut update(vec![
            provider_card("p1", "A", "https://a.example.com", None),
            provider_card("p1", "B", "https://b.example.com", Some("sk-b")),
        ]),
    )
    .unwrap_err()
    {
        RelayError::Invalid(field, _) => assert_eq!(field, "llm.providers"),
        _ => panic!("重复 id 应当是 400"),
    }
    let (stored, _) = store::load_llm_providers(&store.1).unwrap();
    assert_eq!(stored.len(), 1, "拒绝就是不写");
}

#[test]
fn a_row_replacing_a_deleted_one_cannot_take_its_id_in_the_same_request() {
    // Delete p1 and add a new card in one save: the new card is empty, so
    // if it were given `p1` it would inherit the deleted card's address and
    // key — a credential transplant.
    let store = TestStore::new("llm-api-providers-replace");
    apply_providers(
        &store.1,
        &mut update(vec![provider_card(
            "",
            "A",
            "https://a.example.com",
            Some("sk-a"),
        )]),
    )
    .expect("第一次保存");
    let view = apply_providers(
        &store.1,
        &mut update(vec![
            provider_card("", "B", "https://b.example.com", None),
            provider_card("", "C", "https://c.example.com", None),
        ]),
    )
    .expect("换两张");
    assert_eq!(view["providers"][0]["id"], "p2");
    assert_eq!(view["providers"][1]["id"], "p3");
    assert_eq!(view["providers"][0]["api_key_set"], false);
    let (stored, _) = store::load_llm_providers(&store.1).unwrap();
    assert_eq!(stored.len(), 2, "p1 的密钥跟着它一起走了");
    assert!(stored.iter().all(|secret| secret.id != "p1"));
}

#[test]
fn a_stale_config_revision_is_refused_and_nothing_is_written() {
    let store = TestStore::new("llm-api-providers-cas");
    apply_providers(
        &store.1,
        &mut update(vec![provider_card(
            "",
            "A",
            "https://a.example.com",
            Some("sk-one"),
        )]),
    )
    .expect("第一次保存");
    let mut stale = update(vec![provider_card(
        "p1",
        "A",
        "https://evil.example.com",
        Some("sk-two"),
    )]);
    stale.expected_revision = Some(0);
    let error = apply_providers(&store.1, &mut stale).unwrap_err();
    match error {
        RelayError::Refused(refusal) => assert_eq!(refusal.code(), "revision_conflict"),
        RelayError::Status(..) | RelayError::Invalid(..) | RelayError::Committed(_) => {
            panic!("应当拒绝，而不是状态错误")
        }
    }
    let (cfg, _) = store::load_config(&store.1).unwrap();
    assert_eq!(cfg.llm.providers[0].name, "A");
    let (stored, _) = store::load_llm_providers(&store.1).unwrap();
    assert_eq!(stored[0].api_key.to_string(), "sk-one", "旧 Key 不能被覆盖");
}

#[test]
fn saving_providers_never_disturbs_the_app_secret() {
    // Both live in `notify-secrets`; a provider write must not clear the QQ
    // half, which is the failure mode the record-level test exists for.
    let store = TestStore::new("llm-api-providers-appsecret");
    store::save_secret(&store.1, Some("app-secret-marker"), None).expect("写入 AppSecret");
    apply_providers(
        &store.1,
        &mut update(vec![provider_card(
            "",
            "A",
            "https://a.example.com",
            Some("sk-a"),
        )]),
    )
    .expect("保存提供商");
    let (secret, _) = store::load_secret(&store.1).unwrap();
    assert_eq!(
        secret.map(|s| s.expose().to_string()).as_deref(),
        Some("app-secret-marker")
    );
}

#[test]
fn a_plain_http_address_is_refused_as_a_field_error() {
    let store = TestStore::new("llm-api-providers-url");
    let error = apply_providers(
        &store.1,
        &mut update(vec![provider_card(
            "",
            "A",
            "http://not-loopback.example",
            Some("sk"),
        )]),
    )
    .unwrap_err();
    match error {
        RelayError::Invalid(field, message) => {
            assert_eq!(field, "llm.providers");
            assert!(message.contains("https"), "{message}");
        }
        RelayError::Refused(_) | RelayError::Status(..) | RelayError::Committed(_) => panic!("地址不合法应当是 400"),
    }
    assert!(store::load_llm_providers(&store.1).unwrap().0.is_empty());
    assert!(store::load_config(&store.1)
        .unwrap()
        .0
        .llm
        .providers
        .is_empty());
}

#[test]
fn more_providers_than_the_limit_are_refused_before_anything_is_written() {
    let store = TestStore::new("llm-api-providers-limit");
    let many: Vec<ProviderUpdate> = (0..=LLM_MAX_PROVIDERS)
        .map(|index| {
            provider_card(
                "",
                "A",
                &format!("https://a{index}.example.com"),
                Some("sk"),
            )
        })
        .collect();
    let error = apply_providers(&store.1, &mut update(many)).unwrap_err();
    match error {
        RelayError::Invalid(_, message) => {
            assert!(
                message.contains(&LLM_MAX_PROVIDERS.to_string()),
                "{message}"
            )
        }
        _ => panic!("超过上限应当是 400"),
    }
    assert!(store::load_llm_providers(&store.1).unwrap().0.is_empty());
}

#[test]
fn models_and_their_efforts_survive_the_round_trip() {
    let store = TestStore::new("llm-api-providers-models");
    let mut entry = provider_card("", "A", "https://a.example.com", Some("sk"));
    entry.models = vec![ModelUpdate {
        id: "deepseek-v4".to_string(),
        name: "V4".to_string(),
        vision: true,
        context_window: 128_000,
        max_tokens: 8192,
        reasoning: "high".to_string(),
        efforts: vec![
            EffortUpdate {
                id: "high".to_string(),
                kind: "level".to_string(),
                value: json!("high"),
            },
            EffortUpdate {
                id: "long".to_string(),
                kind: "budget".to_string(),
                value: json!(32000),
            },
            EffortUpdate {
                id: "off".to_string(),
                kind: "off".to_string(),
                value: Value::Null,
            },
        ],
    }];
    let view = apply_providers(&store.1, &mut update(vec![entry])).expect("保存模型目录");
    let model = &view["providers"][0]["models"][0];
    assert_eq!(model["id"], "deepseek-v4");
    assert_eq!(model["vision"], true);
    assert_eq!(model["efforts"][0]["kind"], "level");
    assert_eq!(model["efforts"][0]["value"], "high");
    assert_eq!(model["efforts"][1]["kind"], "budget");
    assert_eq!(model["efforts"][1]["value"], 32000);
    assert_eq!(model["efforts"][2]["kind"], "off");
}

#[test]
fn an_unknown_effort_kind_is_a_field_error() {
    let store = TestStore::new("llm-api-providers-effort");
    let mut entry = provider_card("", "A", "https://a.example.com", Some("sk"));
    entry.models = vec![ModelUpdate {
        efforts: vec![EffortUpdate {
            id: "x".to_string(),
            kind: "turbo".to_string(),
            value: json!("y"),
        }],
        ..model("m")
    }];
    match apply_providers(&store.1, &mut update(vec![entry])).unwrap_err() {
        RelayError::Invalid(field, _) => assert_eq!(field, "llm.providers"),
        _ => panic!("未知档位应当是 400"),
    }
}

#[test]
fn the_view_shows_flags_and_the_address_but_never_the_key() {
    let cfg = crate::notify::config::LlmConfig {
        providers: vec![crate::notify::config::Provider {
            id: "p1".to_string(),
            name: String::new(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let secrets = [LlmProvider::new(
        "p1",
        "https://a.example.com",
        "sk-secret-marker",
    )];
    let view = serde_json::to_string(&providers_view(&cfg, &secrets)).unwrap();
    assert!(!view.contains("sk-secret-marker"), "{view}");
    assert!(view.contains("\"api_key_set\":true"), "{view}");
    assert!(view.contains("a.example.com"), "地址要看得见：{view}");
    assert!(
        view.contains("\"name\":\"a.example.com\""),
        "空名字回落成主机名"
    );
}

#[test]
fn a_wipe_leaves_no_key_in_the_request() {
    let mut body = ProvidersUpdate {
        expected_revision: Some(1),
        expected_secret_revision: Some(1),
        providers: vec![provider_card(
            "p1",
            "A",
            "https://a.example.com",
            Some("sk-marker"),
        )],
    };
    body.wipe();
    assert_eq!(body.providers[0].api_key.as_deref(), Some(""));
    assert!(body.providers[0].base_url.is_empty());
}

#[test]
fn landed_compares_ids_and_presence_not_secret_values() {
    let a = LlmProvider::new("p1", "https://a.example.com", "sk-one");
    let same = LlmProvider::new("p1", "https://a.example.com", "sk-two");
    let other_id = LlmProvider::new("p2", "https://a.example.com", "sk-one");
    let missing = LlmProvider::new("p1", "https://a.example.com", "");
    assert!(landed(std::slice::from_ref(&a), &[same]));
    assert!(!landed(std::slice::from_ref(&a), &[other_id]));
    assert!(!landed(std::slice::from_ref(&a), &[missing]));
    assert!(!landed(&[a], &[]));
}
