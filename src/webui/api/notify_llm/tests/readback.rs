#[test]
fn persona_successor_readback_is_committed_and_never_an_empty_success() {
    let temp = TestStore::new("llm-api-persona-readback");
    let first = store::Personas {
        default_id: None,
        cards: vec![store::PersonaCard {
            id: "c1".into(), name: "first".into(), content: "first content".into(), updated_at: 0,
        }],
    };
    let saved = store::save_personas(&temp.1, &first, None, "panel", 1).unwrap();
    assert_eq!(saved_personas(&temp.1, saved).unwrap()["cards"][0]["name"], "first");
    store::save_personas(&temp.1, &store::Personas::default(), Some(saved), "panel", 2).unwrap();
    let (status, data, _) = saved_personas(&temp.1, saved).unwrap_err().parts();
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(data.unwrap()["outcome"], "committed");
}

#[tokio::test]
async fn content_readback_failures_keep_original_status_and_committed_outcome() {
    for (response, expected) in [
        (persona_preset_error_reply(crate::notify::llm::persona_presets::Error::Committed("saved".into())), StatusCode::BAD_REQUEST),
        (meme_error_reply(crate::notify::llm::meme::Error::Committed(Box::new(crate::notify::llm::meme::Error::NotFound))), StatusCode::NOT_FOUND),
    ] {
        assert_eq!(response.status(), expected);
        let bytes = axum::body::to_bytes(response.into_body(), 4096).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["success"], false);
        assert_eq!(body["data"]["outcome"], "committed");
    }
}

#[test]
fn successful_settings_save_followed_by_successor_is_a_committed_readback_conflict() {
    for kind in ["providers", "search", "decide"] {
        let temp = TestStore::new(&format!("llm-api-readback-{kind}"));
        let config = crate::notify::NotifyConfig::default();
        let saved = match kind {
            "providers" => store::save_providers(&temp.1, &config, None, Vec::new(), None),
            "search" => store::save_llm_search(&temp.1, &config, None, Default::default(), None),
            "decide" => store::save_llm_decide(&temp.1, &config, None, Some("first-key"), None),
            _ => unreachable!(),
        }
        .unwrap();
        assert!(saved_settings(&temp.1, &saved).is_ok());
        let mut successor = config;
        successor.llm.enabled = true;
        let revision = store::save_config(&temp.1, &successor, saved.config).unwrap();
        let error = match saved_settings(&temp.1, &saved) {
            Ok(_) => panic!("successor must not be acknowledged as the original save"),
            Err(error) => error,
        };
        let (status, data, _) = error.parts();
        assert_eq!(status, StatusCode::CONFLICT);
        let data = data.unwrap();
        assert_eq!(data["code"], "revision_conflict");
        assert_eq!(data["outcome"], "committed");
        assert_eq!(store::load_config(&temp.1).unwrap().1, Some(revision));
        assert!(store::load_config(&temp.1).unwrap().0.llm.enabled);
    }
}

#[test]
fn secret_only_successor_cannot_pass_readback_using_equal_public_flags() {
    let temp = TestStore::new("llm-api-secret-readback");
    let config = crate::notify::NotifyConfig::default();
    let saved = store::save_providers(
        &temp.1,
        &config,
        None,
        vec![LlmProvider::new("p1", "https://fixture.example", "first-key")],
        None,
    )
    .unwrap();
    store::save_llm_providers(
        &temp.1,
        vec![LlmProvider::new("p1", "https://fixture.example", "later-key")],
        saved.secret,
    )
    .unwrap();
    let error = match saved_settings(&temp.1, &saved) {
        Ok(_) => panic!("later sealed revision must not be mixed with old acknowledgement"),
        Err(error) => error,
    };
    let (status, data, _) = error.parts();
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(data.unwrap()["outcome"], "committed");
    assert_eq!(store::load_config(&temp.1).unwrap().1, saved.config);
    assert_eq!(store::load_llm_providers(&temp.1).unwrap().0[0].api_key.as_str(), "later-key");
}

#[test]
fn settings_rejected_before_commit_has_no_committed_outcome() {
    let temp = TestStore::new("llm-api-precommit-conflict");
    store::save_config(&temp.1, &crate::notify::NotifyConfig::default(), None).unwrap();
    let mut update: DecideUpdate = serde_json::from_value(json!({
        "expected_revision":0,"expected_secret_revision":0,"model":"fixture"
    }))
    .unwrap();
    let (status, data, _) = apply_decide(&temp.1, &mut update).unwrap_err().parts();
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(data.as_ref().unwrap()["code"], "revision_conflict");
    assert!(data.unwrap().get("outcome").is_none());
    assert!(store::load_llm_decide_key(&temp.1).unwrap().0.is_empty());
}
