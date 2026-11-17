use super::*;
use crate::notify::test_support::TestStore;
use serde_json::json;

fn initialized(tag: &str) -> TestStore {
    let store = TestStore::new(tag);
    store.1.transaction(|tx| initialize_tx(tx, 1)).unwrap();
    store
}

fn add_card(store: &Store, name: &str) -> PersonaCard {
    let (mut personas, revision) = load_personas(store).unwrap();
    personas.cards.push(PersonaCard {
        name: name.into(),
        content: format!("你是{name}"),
        ..Default::default()
    });
    save_personas(store, &personas, revision, "test", 10).unwrap();
    load_personas(store)
        .unwrap()
        .0
        .cards
        .into_iter()
        .find(|card| card.name == name)
        .unwrap()
}

#[test]
fn reads_do_not_initialize_or_repair_identity() {
    let temp = TestStore::new("persona-explicit-initialization");
    assert!(
        persona_copy(None).is_err(),
        "missing documents are never reconstructed by reads"
    );
    let revision = temp.1.revision(PERSONA_RECORD).unwrap().unwrap();
    assert_eq!(
        temp.1.transaction(|tx| initialize_tx(tx, 2)).unwrap(),
        revision
    );
    let (personas, _) = load_personas(&temp.1).unwrap();
    assert_eq!(personas.default_id.as_deref(), Some(BUILTIN_CARD_ID));
    assert_eq!(
        personas.selected().unwrap().content,
        crate::notify::llm::prompt::DEFAULT_PERSONA
    );
    let mut corrupt = temp.1.read(PERSONA_RECORD).unwrap().unwrap().value;
    corrupt["default_id"] = json!("missing");
    temp.1.write(PERSONA_RECORD, corrupt.clone()).unwrap();
    assert!(default_card(&temp.1).is_err());
    assert!(temp.1.transaction(|tx| initialize_tx(tx, 3)).is_err());
    assert_eq!(temp.1.read(PERSONA_RECORD).unwrap().unwrap().value, corrupt);
}

#[test]
fn delete_then_create_never_reuses_a_saved_identity_or_depiction() {
    let temp = initialized("persona-permanent-id");
    let first = add_card(&temp.1, "甲");
    let (mut personas, revision) = load_personas(&temp.1).unwrap();
    let card = personas
        .cards
        .iter_mut()
        .find(|card| card.id == first.id)
        .unwrap();
    card.depiction = Some(PersonaDepiction {
        character_id: "deepseek.whale".into(),
        enabled: false,
    });
    save_personas(&temp.1, &personas, revision, "test", 11).unwrap();
    let (mut personas, revision) = load_personas(&temp.1).unwrap();
    personas.cards.retain(|card| card.id != first.id);
    save_personas(&temp.1, &personas, revision, "test", 12).unwrap();
    let second = add_card(&temp.1, "乙");
    assert!(first.id.starts_with("p_"));
    assert_ne!(first.id, second.id);
    assert_eq!(second.depiction, None);

    let (mut personas, revision) = load_personas(&temp.1).unwrap();
    personas.cards.push(first);
    assert!(
        save_personas(&temp.1, &personas, revision, "test", 13).is_err(),
        "deleted IDs cannot be resubmitted"
    );
}

#[test]
fn selected_deletion_requires_an_explicit_existing_replacement() {
    let temp = initialized("persona-explicit-replacement");
    let added = add_card(&temp.1, "甲");
    let (mut personas, revision) = load_personas(&temp.1).unwrap();
    personas.default_id = Some(added.id.clone());
    save_personas(&temp.1, &personas, revision, "test", 11).unwrap();
    let (mut personas, revision) = load_personas(&temp.1).unwrap();
    personas.cards.retain(|card| card.id != added.id);
    assert!(save_personas(&temp.1, &personas, revision, "test", 12).is_err());
    assert_eq!(default_card(&temp.1).unwrap(), "你是甲");
    personas.default_id = Some(BUILTIN_CARD_ID.into());
    save_personas(&temp.1, &personas, revision, "test", 13).unwrap();
    assert_eq!(
        default_card(&temp.1).unwrap(),
        crate::notify::llm::prompt::DEFAULT_PERSONA
    );
}

#[test]
fn identity_fields_commit_together_and_stale_or_revoked_saves_do_not_change_them() {
    let temp = initialized("persona-atomic-fields");
    let (mut personas, revision) = load_personas(&temp.1).unwrap();
    personas.cards[0].content = "新的说明".into();
    personas.cards[0].aliases = vec!["新称呼".into()];
    personas.cards[0].depiction = Some(PersonaDepiction {
        character_id: "missing.character".into(),
        enabled: false,
    });
    assert!(save_personas_checked(
        &temp.1,
        &personas,
        revision,
        "test",
        2,
        std::sync::Arc::new(|| false)
    )
    .is_err());
    assert_ne!(load_personas(&temp.1).unwrap().0, personas);
    let saved = save_personas(&temp.1, &personas, revision, "test", 3).unwrap();
    let (after, observed) = load_personas(&temp.1).unwrap();
    assert_eq!(observed, Some(saved));
    assert_eq!(after.cards[0].content, "新的说明");
    assert_eq!(after.cards[0].aliases, ["新称呼"]);
    assert_eq!(after.cards[0].depiction, personas.cards[0].depiction);
    assert_eq!(after.cards[0].updated_at, 3);
    assert!(save_personas(&temp.1, &personas, revision, "test", 4).is_err());
    assert!(save_personas(&temp.1, &personas, None, "test", 4).is_err());
    assert_eq!(load_personas(&temp.1).unwrap().0, after);
    let saved = save_personas(&temp.1, &after, Some(saved), "test", 5).unwrap();
    assert_eq!(load_personas(&temp.1).unwrap().0.cards[0].updated_at, 3);
    let mut blank = after;
    blank.cards[0].content.clear();
    save_personas(&temp.1, &blank, Some(saved), "test", 6).unwrap();
    assert_eq!(
        default_card(&temp.1).unwrap(),
        "",
        "blank saved text never selects another persona"
    );
}

#[test]
fn conversion_preserves_selected_text_ids_and_binding_intent() {
    use transition::{prepare, LegacyBinding};
    let previous = Document {
        revision: 8,
        updated_at: 10,
        value: json!({"revision":4,"updated_by":"old","updated_at":10,"default_id":"c1","cards":[
            {"id":"c1","name":"甲","content":"原来的正文","updated_at":7},
            {"id":"c2","name":"乙","content":"","updated_at":8},
            {"id":"builtin","name":"保留内置覆盖","content":"覆盖正文","updated_at":9}
        ]}),
    };
    let binding = |id: &str, enabled| LegacyBinding {
        persona_id: id.into(),
        depiction: Some(PersonaDepiction {
            character_id: "missing.character".into(),
            enabled,
        }),
    };
    let prepared = prepare(
        Some(previous),
        &["别名".into()],
        &[
            binding("c1", false),
            LegacyBinding {
                persona_id: "builtin".into(),
                depiction: None,
            },
            binding("c99", true),
        ],
        Some(PersonaDepiction {
            character_id: "deepseek.whale".into(),
            enabled: true,
        }),
        "transition",
        20,
    )
    .unwrap();
    let personas = prepared.document.into_personas();
    assert_eq!(personas.default_id.as_deref(), Some("c1"));
    assert_eq!(personas.selected().unwrap().aliases, ["别名"]);
    assert_eq!(personas.selected().unwrap().content, "原来的正文");
    assert_eq!(personas.selected().unwrap().updated_at, 7);
    assert!(
        !personas
            .selected()
            .unwrap()
            .depiction
            .as_ref()
            .unwrap()
            .enabled
    );
    assert!(personas.card("c2").unwrap().aliases.is_empty());
    assert_eq!(
        personas.card("c2").unwrap().content,
        crate::notify::llm::prompt::DEFAULT_PERSONA
    );
    assert_eq!(personas.card("builtin").unwrap().depiction, None);
    assert_eq!(personas.card("builtin").unwrap().content, "覆盖正文");
    assert_eq!(prepared.orphan_bindings, [binding("c99", true)]);
}

#[test]
fn legacy_missing_selection_materializes_effective_builtin_only_during_conversion() {
    for selection in ["", "missing"] {
        let doc = Document {
            revision: 1,
            updated_at: 1,
            value: json!({"default_id":selection,"cards":[]}),
        };
        assert!(
            persona_copy(Some(doc.clone())).is_err(),
            "old state is not a runtime format"
        );
        let prepared = transition::prepare(Some(doc), &[], &[], None, "transition", 2).unwrap();
        assert_eq!(prepared.document.default_id, BUILTIN_CARD_ID);
        assert_eq!(prepared.document.cards.len(), 1);
        assert_eq!(
            prepared.document.cards[0].content,
            crate::notify::llm::prompt::DEFAULT_PERSONA
        );
    }
}
