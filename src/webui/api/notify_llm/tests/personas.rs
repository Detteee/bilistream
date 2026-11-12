fn card(id: &str, name: &str, content: &str) -> CardUpdate {
    CardUpdate {
        id: id.to_string(),
        name: name.to_string(),
        content: content.to_string(),
    }
}

fn save(
    store: &crate::storage::Store,
    expected: Option<u64>,
    default_id: &str,
    cards: Vec<CardUpdate>,
) -> Result<Value, RelayError> {
    apply_personas(
        store,
        PersonasUpdate {
            builtin: None,
            clear_builtin: false,
            expected_revision: expected,
            default_id: default_id.to_string(),
            cards,
        },
    )
}

fn field(error: RelayError) -> (&'static str, String) {
    match error {
        RelayError::Invalid(field, message) => (field, message),
        other => panic!("要的是 400，拿到 {other:?}"),
    }
}

#[test]
fn a_new_card_is_given_an_id_and_the_view_reads_back_what_the_store_holds() {
    let store = TestStore::new("llm-api-personas-new");
    let view =
        save(&store.1, None, "", vec![card("", "小鲸鱼", "你是小鲸鱼")]).expect("第一次保存");
    assert_eq!(view["revision"], 1);
    assert_eq!(view["cards"][0]["id"], "c1");
    assert_eq!(view["cards"][0]["name"], "小鲸鱼");
    assert_eq!(view["cards"][0]["content"], "你是小鲸鱼");
    assert_eq!(view["default_id"], "");
    // The shipped card travels with the payload so 复制 works offline of
    // any other request, and it is never one of the operator's cards.
    assert_eq!(view["builtin"]["name"], BUILTIN_NAME);
    assert!(view["builtin"]["content"]
        .as_str()
        .unwrap()
        .contains("大肥鱼"));
    assert_eq!(store::default_card(&store.1).unwrap(), "");
}

#[test]
fn the_chosen_card_is_what_the_reply_path_reads() {
    let store = TestStore::new("llm-api-personas-default");
    let view = save(&store.1, None, "", vec![card("", "甲", "第一张")]).unwrap();
    let id = view["cards"][0]["id"].as_str().unwrap().to_string();
    save(&store.1, None, &id, vec![card(&id, "甲", "第一张")]).unwrap();
    assert_eq!(store::default_card(&store.1).unwrap(), "第一张");
}

#[test]
fn a_stale_revision_is_a_conflict_rather_than_a_silent_overwrite() {
    let store = TestStore::new("llm-api-personas-conflict");
    let view = save(&store.1, None, "", vec![card("", "甲", "第一张")]).unwrap();
    let current = view["revision"].as_u64();
    let error = save(
        &store.1,
        current.map(|_| 0),
        "",
        vec![card("", "乙", "第二张")],
    )
    .expect_err("旧版本号要拒绝");
    match error {
        RelayError::Refused(refusal) => {
            assert_eq!(refusal.code(), "revision_conflict");
            assert_eq!(refusal.data["current_revision"], 1);
        }
        other => panic!("要的是 409，拿到 {other:?}"),
    }
    // Nothing changed.
    let (personas, _) = store::load_personas(&store.1).unwrap();
    assert_eq!(personas.cards.len(), 1);
    assert_eq!(personas.cards[0].name, "甲");
}

#[test]
fn a_nameless_card_is_refused_at_the_list_field() {
    let store = TestStore::new("llm-api-personas-nameless");
    let (path, message) = field(
        save(&store.1, None, "", vec![card("", "   ", "内容")]).expect_err("空名字要拒绝"),
    );
    assert_eq!(path, "llm.personas.cards");
    assert!(message.contains("名字"), "{message}");
    // A refused save writes nothing at all.
    assert_eq!(store::load_personas(&store.1).unwrap().0.cards.len(), 0);
}

#[test]
fn a_default_that_is_not_in_the_list_is_refused_at_its_own_field() {
    let store = TestStore::new("llm-api-personas-default-field");
    let (path, _) = field(
        save(&store.1, None, "c9", vec![card("", "甲", "内容")])
            .expect_err("不在列表里的默认卡"),
    );
    assert_eq!(path, "llm.personas.default_id");
}

fn save_builtin(
    store: &crate::storage::Store,
    expected: Option<u64>,
    default_id: &str,
    cards: Vec<CardUpdate>,
    builtin: Option<(&str, &str)>,
    clear: bool,
) -> Result<Value, RelayError> {
    apply_personas(
        store,
        PersonasUpdate {
            builtin: builtin.map(|(name, content)| card(BUILTIN_ID, name, content)),
            clear_builtin: clear,
            expected_revision: expected,
            default_id: default_id.to_string(),
            cards,
        },
    )
}

#[test]
fn the_shipped_card_can_be_overwritten_and_cleared_again() {
    let store = TestStore::new("llm-api-personas-override");
    let view = save_builtin(
        &store.1,
        None,
        "",
        Vec::new(),
        Some(("大肥鱼", "你是这个群的直播助手")),
        false,
    )
    .expect("保存覆盖");
    // The override travels in `builtin` and never shows up as a card: the
    // panel's list is the operator's own cards, not the shipped one.
    assert_eq!(view["builtin"]["overridden"], true);
    assert_eq!(view["builtin"]["content"], "你是这个群的直播助手");
    assert_eq!(view["cards"].as_array().map(Vec::len), Some(0));
    // An empty default means the shipped card, so the override is what the
    // reply path reads without the operator introducing it.
    assert_eq!(
        store::default_card(&store.1).unwrap(),
        "你是这个群的直播助手"
    );

    let view = save_builtin(&store.1, None, "", Vec::new(), None, true).expect("恢复默认");
    assert_eq!(view["builtin"]["overridden"], false);
    assert_eq!(view["builtin"]["content"], crate::notify::llm::prompt::DEFAULT_PERSONA);
    assert_eq!(store::default_card(&store.1).unwrap(), "");
}

#[test]
fn saving_the_cards_alone_keeps_the_override() {
    let store = TestStore::new("llm-api-personas-override-kept");
    save_builtin(
        &store.1,
        None,
        "",
        Vec::new(),
        Some(("甲", "覆盖版")),
        false,
    )
    .unwrap();
    let view = save(&store.1, None, "", vec![card("", "乙", "自己的卡")]).expect("只存卡");
    assert_eq!(view["builtin"]["overridden"], true);
    assert_eq!(view["builtin"]["content"], "覆盖版");
    assert_eq!(view["cards"][0]["name"], "乙");
}

#[test]
fn the_shipped_card_can_be_the_chosen_default() {
    let store = TestStore::new("llm-api-personas-builtin-default");
    save_builtin(
        &store.1,
        None,
        "",
        Vec::new(),
        Some(("甲", "覆盖版")),
        false,
    )
    .unwrap();
    let view = save(&store.1, None, "builtin", Vec::new()).expect("默认用内置卡");
    assert_eq!(view["default_id"], "builtin");
    assert_eq!(store::default_card(&store.1).unwrap(), "覆盖版");
    // And with no override at all it still reads as "ship it".
    let empty = TestStore::new("llm-api-personas-builtin-default-empty");
    save(&empty.1, None, "builtin", Vec::new()).expect("没有覆盖也能选内置卡");
    assert_eq!(store::default_card(&empty.1).unwrap(), "");
}

#[test]
fn a_panel_that_sends_the_shipped_card_among_the_cards_still_overrides_it() {
    let store = TestStore::new("llm-api-personas-override-in-cards");
    let view = save(&store.1, None, "", vec![card(BUILTIN_ID, "甲", "覆盖版")])
        .expect("旧面板把内置卡塞进 cards");
    assert_eq!(view["builtin"]["overridden"], true);
    assert_eq!(view["builtin"]["content"], "覆盖版");
    assert_eq!(view["cards"].as_array().map(Vec::len), Some(0));
}

#[test]
fn a_repeated_id_is_refused_instead_of_making_the_handle_ambiguous() {
    let store = TestStore::new("llm-api-personas-dup");
    let view = save(&store.1, None, "", vec![card("", "甲", "一")]).unwrap();
    let id = view["cards"][0]["id"].as_str().unwrap().to_string();
    let (path, _) = field(
        save(
            &store.1,
            None,
            "",
            vec![card(&id, "甲", "一"), card(&id, "乙", "二")],
        )
        .expect_err("重复 id"),
    );
    assert_eq!(path, "llm.personas.cards");
}

#[test]
fn deleting_the_default_card_leaves_no_dangling_default() {
    let store = TestStore::new("llm-api-personas-delete-default");
    let view = save(&store.1, None, "", vec![card("", "甲", "第一张")]).unwrap();
    let id = view["cards"][0]["id"].as_str().unwrap().to_string();
    let view = save(&store.1, None, &id, vec![card(&id, "甲", "第一张")]).unwrap();
    assert_eq!(view["default_id"], id);

    // The panel deletes the card by simply not sending it again.
    let view = save(&store.1, None, "", vec![]).unwrap();
    assert_eq!(view["cards"].as_array().unwrap().len(), 0);
    assert_eq!(view["default_id"], "");
    assert_eq!(store::default_card(&store.1).unwrap(), "");
}

#[test]
fn a_card_too_long_or_too_numerous_is_refused_before_anything_is_written() {
    let store = TestStore::new("llm-api-personas-limits");
    let long = "字".repeat(crate::notify::config::LLM_CARD_CONTENT_MAX + 1);
    let (path, _) =
        field(save(&store.1, None, "", vec![card("", "甲", &long)]).expect_err("太长"));
    assert_eq!(path, "llm.personas.cards");

    let many: Vec<CardUpdate> = (0..=crate::notify::config::LLM_MAX_CARDS)
        .map(|index| card("", &format!("卡{index}"), "内容"))
        .collect();
    let (path, _) = field(save(&store.1, None, "", many).expect_err("太多"));
    assert_eq!(path, "llm.personas.cards");
    assert_eq!(store::load_personas(&store.1).unwrap().0.cards.len(), 0);
}
