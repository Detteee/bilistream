use super::*;
use crate::notify::test_support::TestStore;

fn initialized(tag: &str) -> TestStore {
    let temp = TestStore::new(tag);
    temp.1
        .transaction(|tx| persona::initialize_tx(tx, 1))
        .unwrap();
    temp
}

fn update(view: Value) -> PersonasUpdate {
    serde_json::from_value(json!({
        "expected_revision":view["revision"],
        "default_id":view["default_id"],
        "cards":view["cards"].as_array().unwrap().iter().map(|card| json!({
            "id":card["id"],"name":card["name"],"content":card["content"],
            "aliases":card["aliases"],"depiction":card["depiction"]
        })).collect::<Vec<_>>()
    }))
    .unwrap()
}

fn save(store: &crate::storage::Store, body: PersonasUpdate) -> Result<Value, RelayError> {
    apply_personas_checked(store, body, Arc::new(|| true))
}

#[test]
fn identity_api_has_one_complete_card_shape_and_one_save() {
    let temp = initialized("identity-api-fields");
    let view = personas_view(&temp.1);
    assert!(view.get("builtin").is_none());
    assert_eq!(view["default_id"], persona::BUILTIN_CARD_ID);
    let mut body = update(view);
    body.cards[0].content = "现在的说明".into();
    body.cards[0].aliases = vec!["新称呼".into()];
    body.cards[0].depiction = Some(PersonaDepiction {
        character_id: "missing.role".into(),
        enabled: false,
    });
    let after = save(&temp.1, body).unwrap();
    assert_eq!(after["cards"][0]["content"], "现在的说明");
    assert_eq!(after["cards"][0]["aliases"], json!(["新称呼"]));
    assert_eq!(after["cards"][0]["depiction"]["enabled"], false);
    assert_eq!(persona::default_card(&temp.1).unwrap(), "现在的说明");
}

#[test]
fn new_card_gets_an_opaque_id_and_selected_delete_needs_a_replacement() {
    let temp = initialized("identity-api-selection");
    let mut body = update(personas_view(&temp.1));
    body.cards.push(CardUpdate {
        id: String::new(),
        name: "甲".into(),
        content: "正文".into(),
        aliases: vec![],
        depiction: None,
    });
    let after = save(&temp.1, body).unwrap();
    let id = after["cards"][1]["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("p_"));
    let mut body = update(after);
    body.default_id = id.clone();
    let selected = save(&temp.1, body).unwrap();
    let mut deleted = update(selected.clone());
    deleted.cards.retain(|card| card.id != id);
    assert!(matches!(
        save(&temp.1, deleted),
        Err(RelayError::Invalid("llm.personas.default_id", _))
    ));
    assert_eq!(persona::default_card(&temp.1).unwrap(), "正文");
    let mut replaced = update(selected);
    replaced.cards.retain(|card| card.id != id);
    replaced.default_id = persona::BUILTIN_CARD_ID.into();
    save(&temp.1, replaced).unwrap();
}

#[test]
fn stale_and_invalid_identity_updates_preserve_the_actual_saved_revision() {
    let temp = initialized("identity-api-conflict");
    let view = personas_view(&temp.1);
    let stale = update(view.clone());
    let saved = save(&temp.1, update(view)).unwrap();
    assert!(matches!(save(&temp.1, stale), Err(RelayError::Refused(_))));
    for bad_name in [
        "".to_string(),
        "字".repeat(crate::notify::config::LLM_CARD_NAME_MAX + 1),
    ] {
        let mut invalid = update(saved.clone());
        invalid.cards[0].name = bad_name;
        assert!(matches!(
            save(&temp.1, invalid),
            Err(RelayError::Invalid("llm.personas.cards", _))
        ));
        assert_eq!(personas_view(&temp.1), saved);
    }
    let mut missing = update(saved.clone());
    missing.cards[0].depiction = Some(PersonaDepiction {
        character_id: "missing.role".into(),
        enabled: true,
    });
    assert!(matches!(
        save(&temp.1, missing),
        Err(RelayError::Invalid("llm.personas.cards", _))
    ));
    assert_eq!(personas_view(&temp.1), saved);
}

#[test]
fn successor_readback_is_committed_and_never_an_empty_success() {
    let temp = initialized("identity-api-readback");
    let original = save(&temp.1, update(personas_view(&temp.1))).unwrap();
    save(&temp.1, update(original.clone())).unwrap();
    let (status, data, _) = saved_personas(&temp.1, original["revision"].as_u64().unwrap())
        .unwrap_err()
        .parts();
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(data.unwrap()["outcome"], "committed");
}

#[test]
fn invalid_identity_is_reported_unavailable_without_implicit_seed_or_text() {
    let temp = TestStore::new("identity-api-missing");
    temp.1.write(persona::PERSONA_RECORD, Value::Null).unwrap();
    let view = personas_view(&temp.1);
    assert_eq!(view["available"], false);
    assert_eq!(
        temp.1.read(persona::PERSONA_RECORD).unwrap().unwrap().value,
        Value::Null
    );
    assert!(view.get("builtin").is_none());
}
