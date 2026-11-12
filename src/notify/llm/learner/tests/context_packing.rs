use super::*;

fn configured_comparison(temp: &TestStore) {
    temp.1
        .write(
            "channels.json",
            json!({"channels":[
                {"name":"星見すず","aliases":["领航员"],"platforms":{"youtube":"UC1234567890123456789012","twitch":"synthetic_suzu","niconico":null},"riot_puuid":null},
                {"name":"夜見れい","aliases":["领航员"],"platforms":{"youtube":"UC2234567890123456789012","twitch":"synthetic_rei","niconico":null},"riot_puuid":null}
            ]}),
        )
        .unwrap();
    knowledge::create_document(
        &temp.1,
        knowledge::DocDraft {
            title: "testgame 已核对说明".into(),
            filename: "testgame-packing.md".into(),
            body: "### testgame\n旧说法只适用于上一次活动；本次若有明确纠正，应保留周末限定。\n"
                .into(),
            scope: knowledge::Scope::all(),
            kind: knowledge::DocKind::Document,
        },
    )
    .unwrap();
}

fn conversation() -> memory::ConsolidationWindow {
    let mut captured = window("", "packing-conversation");
    captured.log = [
        "领航员这次在玩testgame。",
        "蓝火糖是本次testgame活动周末集合的代号。",
        "这个代号是本次活动的新约定。",
        "那平日也按这个代号集合吗？",
        "纠正：只限本次周末，平日不适用。",
        "明白，蓝火糖只指这次周末集合。",
    ]
    .into_iter()
    .enumerate()
    .map(|(index, text)| {
        crate::notify::llm::room::LogLine::member(
            captured.now,
            Some("synthetic-packing-viewer"),
            text,
            false,
            false,
            format!("packing-conversation-{index}"),
        )
    })
    .collect();
    captured.received = captured.log.len() as u64;
    captured.captured = captured.received;
    captured.cursor = captured.log.last().unwrap().msg_id.clone();
    captured
}

fn title(at: u64) -> learning::Evidence {
    learning::Evidence {
        id: "packing_title".into(),
        source: learning::Source::Stream {
            platform: "youtube".into(),
            stream_id: "synthetic-packing-live".into(),
            title_revision: "a".repeat(64),
        },
        audience: learning::Audience::Global,
        public_topic: true,
        observed_at: at,
        occurred_at: None,
        excerpt: format!("testgame 领航员：{}", "周末游戏直播标题。".repeat(10)),
    }
}

#[tokio::test]
async fn actual_wire_omits_null_evidence_fields_and_opaque_platform_locators() {
    let (temp, mut config, binding) = setup();
    config.knowledge = true;
    configured_comparison(&temp);
    let captured = conversation();
    let proposal = json!({"kind":"glossary","topic":"蓝火糖","predicate":"event_code",
        "text":"蓝火糖指本次testgame活动周末集合，平日不适用","context":"仅本次活动周末",
        "evidence_ids":["e5","e2"],"target":null,"member":null,"uncertain":false,
        "expires_days":1,"novelty":"new_qualifier","compared":["known0"]});
    let relay = Relay::start(vec![
        json!({"changes":[proposal],"public_claims":[],"search":null}),
    ])
    .await;
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let result = run(Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &complete::client(),
        routes: &relay.routes(),
        search: None,
        config: &config,
        knowledge: knowledge::SourcePlan::of(&config),
        binding: binding.clone(),
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window: &captured,
        options: &options,
        related: vec![title(captured.now)],
    })
    .await;
    let seen = relay.state.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let messages = seen[0]["messages"].as_array().unwrap();
    let wire_chars = messages
        .iter()
        .map(|message| message["content"].as_str().unwrap().chars().count())
        .sum::<usize>();
    let payload: Value = serde_json::from_str(messages[1]["content"].as_str().unwrap()).unwrap();
    eprintln!(
        "CONTEXT_PACKING wire_chars={wire_chars} human={} configured={} known={}",
        payload["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|source| source["source"] == "chat")
            .count(),
        payload["configured"].as_array().map_or(0, Vec::len),
        payload["known"].as_array().map_or(0, Vec::len)
    );
    let message_ids = payload["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|source| source["source"] == "chat")
        .map(|source| source["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    eprintln!("CONTEXT_PACKING human_ids={message_ids:?} extraction={result:?}");
    assert_eq!(message_ids, ["e6", "e5", "e4", "e3", "e2", "e1"]);
    result.unwrap();
    assert!(wire_chars <= extract::INPUT_CHARACTER_LIMIT as usize);
    for evidence in payload["evidence"].as_array().unwrap() {
        assert!(
            evidence.get("speaker").is_none(),
            "absent member labels must not occupy model input"
        );
        assert!(
            evidence.get("occurred_at").is_none(),
            "absent occurrence time must not occupy model input"
        );
    }
    let configured = payload["configured"].as_array().unwrap();
    assert_eq!(configured.len(), 2);
    assert!(configured
        .iter()
        .all(|identity| identity["ambiguous"] == true));
    for identity in configured {
        assert_eq!(identity["terms"], json!(["领航员"]));
        assert_eq!(identity["platforms"], json!(["twitch", "youtube"]));
    }
    assert!(!payload.to_string().contains("UC1234567890123456789012"));
    assert!(!payload.to_string().contains("synthetic_suzu"));
    assert!(payload["known"]
        .to_string()
        .contains("旧说法只适用于上一次活动"));
    let administrative = identities::configured_for_topic(&temp.1, "领航员").unwrap();
    assert!(administrative
        .to_string()
        .contains("UC1234567890123456789012"));
    assert!(administrative.to_string().contains("synthetic_suzu"));
    let batch = learning::batches(&temp.1, 20).unwrap().remove(0);
    assert_eq!(batch.usage.model_attempts, 1);
    assert!(batch.usage.processed > 0);
    let entries = learning::list(&temp.1, 20).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0].value.text,
        "蓝火糖指本次testgame活动周末集合，平日不适用"
    );
    assert_eq!(
        entries[0].value.audience,
        learning::Audience::Community {
            domain: binding.domain
        }
    );
}

#[tokio::test]
async fn actual_wire_keeps_present_member_and_occurrence_without_changing_evidence() {
    let (temp, config, binding) = setup();
    let mut captured = conversation();
    captured.log.truncate(1);
    captured.log[0].text = "testgame 本次周末集合".into();
    captured
        .speakers
        .insert(captured.log[0].speaker.label(), "synthetic-member".into());
    let mut related = title(captured.now);
    related.excerpt = "testgame 直播背景".into();
    related.occurred_at = Some(captured.now.saturating_sub(60));
    let relay = Relay::start(vec![json!({"changes":[],"public_claims":[],"search":null})]).await;
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: true,
        policy: config.memory.clone(),
    };
    run(Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &complete::client(),
        routes: &relay.routes(),
        search: None,
        config: &config,
        knowledge: knowledge::SourcePlan::of(&config),
        binding,
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window: &captured,
        options: &options,
        related: vec![related.clone()],
    })
    .await
    .unwrap();
    let seen = relay.state.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let payload: Value =
        serde_json::from_str(seen[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    let evidence = payload["evidence"].as_array().unwrap();
    let human = evidence
        .iter()
        .find(|source| source["source"] == "chat")
        .unwrap();
    assert_eq!(human["speaker"], captured.log[0].speaker.label());
    assert!(human.get("occurred_at").is_none());
    assert_eq!(human["at"], captured.log[0].at);
    let stream = evidence
        .iter()
        .find(|source| source["source"] == "stream")
        .unwrap();
    assert_eq!(stream["occurred_at"], related.occurred_at.unwrap());
    assert_eq!(stream["at"], related.observed_at);
    assert!(stream.get("speaker").is_none());
    let batch = learning::batches(&temp.1, 20).unwrap().remove(0);
    assert!(batch.draft.evidence.contains(&related));
    assert!(batch
        .draft
        .evidence
        .iter()
        .any(|source| matches!(&source.source,
        learning::Source::Message { speaker_key: Some(key), .. } if !key.is_empty())));
    assert!(!seen[0].to_string().contains("synthetic-member"));
}

#[tokio::test]
async fn comparison_budget_uses_compact_identity_view_without_splitting_ambiguity() {
    let (temp, mut config, binding) = setup();
    config.knowledge = true;
    configured_comparison(&temp);
    temp.1.write("channels.json", json!({"channels":[
        {"name":format!("Alpha{}", "a".repeat(100)),"aliases":["领航员","shared-alias-0123456789012345678901234567890123456789"],"platforms":{"youtube":"UC1234567890123456789012","twitch":"synthetic_suzu_long_name","niconico":"n".repeat(128)},"riot_puuid":null},
        {"name":format!("Beta{}", "b".repeat(100)),"aliases":["领航员","shared-alias-0123456789012345678901234567890123456789"],"platforms":{"youtube":"UC2234567890123456789012","twitch":"synthetic_rei_long_name","niconico":"m".repeat(128)},"riot_puuid":null}
    ]})).unwrap();
    let query = "领航员 shared-alias-0123456789012345678901234567890123456789";
    let administrative = identities::configured_for_topic(&temp.1, query).unwrap();
    eprintln!(
        "CONTEXT_PACKING configured_administrative_chars={}",
        administrative.to_string().chars().count()
    );
    assert!(administrative.to_string().chars().count() > 800);
    let captured = window(
        &format!("testgame {query} 两位候选，需要保留限定"),
        "compact-comparison",
    );
    let prepared = prepare_fixture(&temp, &config, &binding, &captured).await;
    assert_eq!(prepared.configured.len(), 2);
    assert!(prepared
        .configured
        .iter()
        .all(|identity| identity.ambiguous));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let messages = extract::messages(&prepared, &options);
    let payload: Value = serde_json::from_str(&messages[1].content).unwrap();
    assert_eq!(payload["configured"].as_array().unwrap().len(), 2);
    assert_eq!(payload["known"].as_array().unwrap().len(), 1);
    let comparison_chars = payload["configured"].to_string().chars().count()
        + payload["known"]
            .as_array()
            .unwrap()
            .iter()
            .map(|fragment| fragment["text"].as_str().unwrap().chars().count())
            .sum::<usize>();
    assert!(comparison_chars <= 800);
    eprintln!(
        "CONTEXT_PACKING configured_compact_chars={} comparison_chars={comparison_chars}",
        payload["configured"].to_string().chars().count()
    );
    assert!(extract::message_chars(&messages) <= extract::INPUT_CHARACTER_LIMIT as usize);
    assert_eq!(
        identities::configured_for_topic(&temp.1, query).unwrap(),
        administrative
    );
}

#[tokio::test]
async fn metadata_eviction_and_backfill_preserve_original_order_and_whole_humans() {
    let (temp, config, binding) = setup();
    let captured = conversation();
    let mut prepared = prepare_fixture(&temp, &config, &binding, &captured).await;
    prepared.evidence.truncate(3);
    assert_eq!(prepared.evidence.len(), 3);
    let humans = prepared.evidence.clone();
    let mut first = title(captured.now);
    first.id = "metadata_first".into();
    first.excerpt = "开场背景".repeat(100);
    let mut middle = title(captured.now);
    middle.id = "metadata_middle".into();
    middle.excerpt = "背景".into();
    middle.source = learning::Source::Runtime {
        reference: "synthetic-middle".into(),
        subject: "testgame".into(),
    };
    let mut last = first.clone();
    last.id = "metadata_last".into();
    if let learning::Source::Stream { stream_id, .. } = &mut last.source {
        *stream_id = "synthetic-packing-last".into();
    }
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let mut desired = prepared.clone();
    desired.evidence.insert(1, middle.clone());
    let budget = extract::message_chars(&extract::messages(&desired, &options));
    prepared.evidence = vec![
        first,
        humans[0].clone(),
        middle.clone(),
        humans[1].clone(),
        humans[2].clone(),
        last,
    ];
    let original = prepared.clone();
    extract::fit(&mut prepared, &options, budget);
    assert_eq!(prepared.evidence, desired.evidence);
    assert_eq!(
        extract::message_chars(&extract::messages(&prepared, &options)),
        budget
    );
    let expected = extract::messages(&prepared, &options);
    extract::fit(&mut prepared, &options, budget);
    assert_eq!(
        extract::messages(&prepared, &options)[1].content,
        expected[1].content
    );
    for small_budget in [0, 1000, budget - 1] {
        let mut fitted = original.clone();
        extract::fit(&mut fitted, &options, small_budget);
        if fitted.evidence.is_empty() {
            assert!(fitted.known.is_empty());
        } else {
            assert!(extract::message_chars(&extract::messages(&fitted, &options)) <= small_budget);
        }
        let positions = fitted
            .evidence
            .iter()
            .map(|source| {
                original
                    .evidence
                    .iter()
                    .position(|held| held.id == source.id)
                    .unwrap()
            })
            .collect::<Vec<_>>();
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        for source in &fitted.evidence {
            assert!(original.evidence.contains(source));
        }
    }
}
