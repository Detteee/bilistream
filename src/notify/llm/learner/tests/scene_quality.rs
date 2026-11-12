use super::*;

fn configured_actor(temp: &TestStore, name: &str) {
    temp.1.write("channels.json",json!({"channels":[{"name":name,"aliases":["TestActor"],
        "platforms":{"youtube":"UC1234567890123456789012","twitch":null,"niconico":null},"riot_puuid":null}]})).unwrap();
}

fn alias_proposal(text: &str, evidence: &str) -> Value {
    json!({"kind":"glossary","topic":"星見すず","predicate":"alias","text":text,
        "context":"本次游戏直播语境","evidence_ids":[evidence],"target":null,"member":null,
        "uncertain":false,"expires_days":null,"novelty":"new","compared":[]})
}

fn public_alias(proposal: Value, evidence: &str, span: &str) -> Value {
    json!({"subject":{"label":"星見すず","category":"public_person"},"change":proposal,
        "support":[{"evidence_id":evidence,"span":span}]})
}

#[tokio::test]
async fn new_typed_alias_uses_term_topic_and_reaches_real_chinese_question_context() {
    let (temp, mut config, _) = setup();
    config.knowledge = true;
    configured_actor(&temp, "青峰あおい");
    let binding = bili_binding(&temp, false);
    let captured = window(
        "青峰あおい本次夜间活动明确约定称作夜航员",
        "alias-topic-key",
    );
    let proposal = json!({"kind":"glossary","topic":"青峰あおい","predicate":"alias",
        "text":"本直播间夜航员指青峰あおい，仅限本次夜间活动","context":"仅本次夜间活动",
        "evidence_ids":["e1"],"target":null,"member":null,"uncertain":false,"expires_days":1,
        "novelty":"new_qualifier","compared":["config0"],
        "alias":{"term":" 夜航员 ","identity":"config0","qualifier":"仅本次夜间活动"}});
    let relay = Relay::start(vec![
        json!({"changes":[proposal],"public_claims":[],"search":null}),
    ])
    .await;
    learn_fixture(&temp, &config, &binding, &relay, &captured, None)
        .await
        .unwrap();
    let entries = learning::list(&temp.1, 100).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].value.topic, "夜航员");
    assert!(entries[0].value.expires_at.is_some());
    assert_eq!(
        entries[0].value.audience,
        learning::Audience::Community {
            domain: binding.domain
        }
    );
    let context = super::replay::captured_scene_probe(
        &temp,
        &config,
        "夜航员这个称呼这次指谁",
        memory::Scope::Bilibili(42),
    )
    .await
    .unwrap();
    assert!(context.contains("夜航员指青峰あおい"), "{context}");
    assert!(context.contains("仅限本次夜间活动"), "{context}");
    assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn known_typed_alias_is_covered_and_explicit_target_topic_is_unchanged() {
    let (temp, config, binding) = setup();
    configured_actor(&temp, "青峰あおい");
    let captured = window(
        "青峰あおい又称TestActor，这次活动是夜航员",
        "alias-topic-guards",
    );
    let prepared = prepare_fixture(&temp, &config, &binding, &captured).await;
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let proposal = |term: &str| {
        json!({"kind":"glossary","topic":"青峰あおい","predicate":"alias",
        "text":"新活动中的称呼","context":"活动限定","evidence_ids":["e1"],"target":null,"member":null,
        "uncertain":false,"expires_days":null,"novelty":"new","compared":["config0"],
        "alias":{"term":term,"identity":"config0","qualifier":null}})
    };
    let parsed = extract::parse(
        &json!({"changes":[proposal("TestActor")],"public_claims":[],"search":null}).to_string(),
        &prepared,
        &options,
        "lb_known_alias_topic",
    )
    .unwrap();
    assert!(parsed.candidates.is_empty());
    let (temp, config, binding) = setup();
    let mut original = proposal("夜航员");
    original.as_object_mut().unwrap().remove("alias");
    original["compared"] = json!([]);
    let mut updated = proposal("夜航员");
    updated["target"] = "prior0".into();
    updated["text"] = "夜航员只用于新活动".into();
    updated["alias"]["qualifier"] = "新活动限定".into();
    let relay = Relay::start(vec![
        json!({"changes":[original],"public_claims":[],"search":null}),
        json!({"changes":[updated],"public_claims":[],"search":null}),
    ])
    .await;
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("青峰あおい此前活动称作夜航员", "old-alias-topic"),
        None,
    )
    .await
    .unwrap();
    let before = learning::list(&temp.1, 100).unwrap().remove(0);
    assert_eq!(before.value.topic, "青峰あおい");
    configured_actor(&temp, "青峰あおい");
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("青峰あおい的夜航员称呼只用于新活动", "target-alias-topic"),
        None,
    )
    .await
    .unwrap();
    let entries = learning::list(&temp.1, 100).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, before.id);
    assert_eq!(entries[0].revision, before.revision + 1);
    assert_eq!(entries[0].value.topic, "青峰あおい");
    assert_eq!(entries[0].value.text, "夜航员只用于新活动");
}

#[tokio::test]
async fn same_response_alias_keeps_local_claim_without_public_projection_or_second_call() {
    let (temp, config, binding) = setup();
    configured_actor(&temp, "星見すず");
    let captured = window("星見すず本次被观众简称星見", "alias-scoped-overlap");
    let mut local = alias_proposal("本直播间此刻用星見指星見すず", "e1");
    let mut public = alias_proposal("中文观众常将星見すず简称为星見", "e1");
    public["context"] = "中文社区称呼".into();
    for proposal in [&mut local, &mut public] {
        proposal["compared"] = json!(["config0"]);
        proposal["alias"] = json!({"term":"星見","identity":"config0","qualifier":null});
    }
    let relay = Relay::start(vec![
        json!({"changes":[local],"public_claims":[public_alias(public,
        "e1","星見すず本次被观众简称星見")],"search":null}),
    ])
    .await;
    learn_fixture(&temp, &config, &binding, &relay, &captured, None)
        .await
        .unwrap();
    let entries = learning::list(&temp.1, 100).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].value.text, "本直播间此刻用星見指星見すず");
    assert_eq!(entries[0].value.status, learning::Status::Observed);
    assert_eq!(
        entries[0].value.audience,
        learning::Audience::Community {
            domain: binding.domain
        }
    );
    assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
    let batches = learning::batches(&temp.1, 20).unwrap();
    assert_eq!(batches.len(), 1);
    assert!(batches[0]
        .draft
        .evidence
        .iter()
        .all(|source| !matches!(source.source, learning::Source::Projection { .. })));
    let reasons = serde_json::to_value(diagnostics::status(&temp.1)).unwrap();
    assert!(reasons
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["reason"] == "scoped_overlap"));
}

#[tokio::test]
async fn distinct_alias_sources_qualifiers_and_uncertainty_are_not_suppressed() {
    let (temp, config, binding) = setup();
    let captured = window("星見すず的特定义项仍需保留", "alias-distinct");
    let prepared = prepare_fixture(&temp, &config, &binding, &captured).await;
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    for variation in [
        "untyped_different_alias",
        "source",
        "new_qualifier",
        "expires",
        "uncertain",
        "conflict",
        "pending",
        "predicate",
    ] {
        let local = alias_proposal("本轮星見指星見すず", "e1");
        let mut public = alias_proposal("特殊活动星見指另一套角色设定", "e1");
        let mut source = "e1";
        match variation {
            "untyped_different_alias" => {}
            "source" => {
                source = "e2";
                public["evidence_ids"] = json!([source]);
            }
            "new_qualifier" => {
                public["novelty"] = "new_qualifier".into();
                public["context"] = "仅特殊活动角色设定".into();
            }
            "expires" => public["expires_days"] = 1.into(),
            "uncertain" => public["uncertain"] = true.into(),
            "conflict" => public["novelty"] = "conflict".into(),
            "pending" => public["novelty"] = "pending".into(),
            "predicate" => public["predicate"] = "event_alias".into(),
            _ => unreachable!(),
        }
        let parsed = extract::parse(
            &json!({"changes":[local],"public_claims":[public_alias(public,
            source,"星見すず的特定义项仍需保留")],"search":null})
            .to_string(),
            &prepared,
            &options,
            &format!("lb_alias_{variation}"),
        )
        .unwrap();
        assert_eq!(parsed.candidates.len(), 2, "{variation}");
        assert!(
            parsed
                .diagnostics
                .iter()
                .all(|(reason, _)| *reason != diagnostics::Reason::ScopedOverlap),
            "{variation}"
        );
    }
}

#[tokio::test]
async fn same_evidence_different_knowledge_qualifier_is_retained() {
    let (temp, config, binding) = setup();
    let captured = window("testgame 旧期45，新期50", "knowledge-overlap");
    let prepared = prepare_fixture(&temp, &config, &binding, &captured).await;
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    for separate in [false, true] {
        let mut local = change("testgame 旧期45", None);
        local["context"] = "旧期".into();
        let mut public = local.clone();
        if separate {
            public["text"] = "testgame 新期50".into();
            public["context"] = "新期".into();
        }
        let raw = json!({"changes":[local],"public_claims":[{"subject":{"label":"testgame","category":"game"},
            "change":public,"support":[{"evidence_id":"e1","span":"testgame 旧期45，新期50"}]}],"search":null});
        let parsed = extract::parse(
            &raw.to_string(),
            &prepared,
            &options,
            "lb_knowledge_overlap",
        )
        .unwrap();
        assert_eq!(parsed.candidates.len(), if separate { 2 } else { 1 });
    }
}

#[tokio::test]
async fn typed_new_alias_qualifier_is_not_folded_into_same_source_slot() {
    let (temp, config, binding) = setup();
    configured_actor(&temp, "青峰あおい");
    let captured = window(
        "青峰あおい这次夜间解谜活动叫夜航员，另一队称她星河领航",
        "new-alias-qualifier",
    );
    let prepared = prepare_fixture(&temp, &config, &binding, &captured).await;
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    assert_eq!(prepared.configured.len(), 1);
    let alias = |qualifier: Option<&str>| {
        json!({"kind":"glossary","topic":"青峰あおい","predicate":"alias",
        "text":"夜航员用于指青峰あおい","context":"本次夜间活动","evidence_ids":["e1"],
        "target":null,"member":null,"uncertain":false,"expires_days":null,"novelty":"new",
        "compared":["config0"],"alias":{"term":"夜航员","identity":"config0","qualifier":qualifier}})
    };
    let parsed = extract::parse(&json!({"changes":[alias(None)],"public_claims":[{
        "subject":{"label":"青峰あおい","category":"public_person"},"change":alias(Some("仅夜间解谜活动")),
        "support":[{"evidence_id":"e1","span":"青峰あおい这次夜间解谜活动叫夜航员"}]}],"search":null}).to_string(),
        &prepared,&options,"lb_typed_alias_qualifier").unwrap();
    assert_eq!(parsed.candidates.len(), 2);
    assert!(parsed
        .diagnostics
        .iter()
        .all(|(reason, _)| *reason != diagnostics::Reason::ScopedOverlap));
    for second_term in [Some("星河领航"), None] {
        let mut local = alias(None);
        let mut public = alias(None);
        if let Some(term) = second_term {
            public["alias"]["term"] = term.into();
            public["text"] = "星河领航也用于指青峰あおい".into();
        } else {
            public.as_object_mut().unwrap().remove("alias");
            local["topic"] = "夜航员".into();
            public["topic"] = "夜航员".into();
        }
        let subject = public["topic"].clone();
        let parsed = extract::parse(&json!({"changes":[local],"public_claims":[{
            "subject":{"label":subject,"category":"public_person"},"change":public,
            "support":[{"evidence_id":"e1","span":"青峰あおい这次夜间解谜活动叫夜航员，另一队称她星河领航"}]}],"search":null}).to_string(),
            &prepared,&options,"lb_typed_alias_term").unwrap();
        assert_eq!(parsed.candidates.len(), 2);
        assert!(parsed
            .diagnostics
            .iter()
            .all(|(reason, _)| *reason != diagnostics::Reason::ScopedOverlap));
    }
}

pub(super) fn bili_binding(temp: &TestStore, linked: bool) -> memory_binding::MemoryBinding {
    let mut stored: crate::config::Config =
        serde_json::from_value(temp.1.read("config.json").unwrap().unwrap().value).unwrap();
    stored.bililive.room = 42;
    temp.1
        .write("config.json", serde_json::to_value(&stored).unwrap())
        .unwrap();
    if linked {
        let qq_binding =
            memory_binding::snapshot(&temp.1, memory::Scope::Group(1), (0, 0, 0, 0)).unwrap();
        let (mut policy, revision) = crate::danmaku_bot::policy::load(&temp.1).unwrap();
        let learning::Domain::QqGroup {
            binding: group_binding,
            ..
        } = &qq_binding.domain
        else {
            panic!("QQ domain")
        };
        policy.memory_link = Some(crate::danmaku_bot::policy::MemoryLink {
            room_id: 42,
            group_local_id: 1,
            group_binding: group_binding.clone(),
        });
        crate::danmaku_bot::policy::save(
            &temp.1,
            revision,
            policy,
            crate::danmaku_bot::account::WriterGuard::capture(&temp.1, &stored).unwrap(),
        )
        .unwrap();
    }
    memory_binding::snapshot(&temp.1, memory::Scope::Bilibili(42), (0, 0, 0, 0)).unwrap()
}

#[tokio::test]
async fn typed_alias_identity_difference_keeps_public_proposal() {
    let (temp, config, binding) = setup();
    temp.1.write("channels.json",json!({"channels":[
        {"name":"青峰あおい","aliases":[],"platforms":{"youtube":"UC1234567890123456789012","twitch":null,"niconico":null},"riot_puuid":null},
        {"name":"赤峰べに","aliases":[],"platforms":{"youtube":"UC2234567890123456789012","twitch":null,"niconico":null},"riot_puuid":null}
    ]})).unwrap();
    let captured = window(
        "青峰あおい与赤峰べに在不同队都有人叫领航员",
        "alias-identity-difference",
    );
    let prepared = prepare_fixture(&temp, &config, &binding, &captured).await;
    assert_eq!(prepared.configured.len(), 2);
    assert!(prepared
        .configured
        .iter()
        .all(|identity| !identity.ambiguous));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let proposal = |identity: &str, text: &str| {
        json!({"kind":"glossary","topic":"领航员","predicate":"alias",
        "text":text,"context":"不同队的角色叫法","evidence_ids":["e1"],"target":null,"member":null,
        "uncertain":false,"expires_days":null,"novelty":"new","compared":[identity],
        "alias":{"term":"领航员","identity":identity,"qualifier":null}})
    };
    let parsed = extract::parse(&json!({"changes":[proposal("config0","领航员用于第一位角色")],
        "public_claims":[{"subject":{"label":"领航员","category":"term"},
            "change":proposal("config1","领航员用于第二位角色"),
            "support":[{"evidence_id":"e1","span":"青峰あおい与赤峰べに在不同队都有人叫领航员"}]}],"search":null}).to_string(),
        &prepared,&options,"lb_alias_identity_difference").unwrap();
    assert_eq!(parsed.candidates.len(), 2);
    assert!(parsed
        .diagnostics
        .iter()
        .all(|(reason, _)| *reason != diagnostics::Reason::ScopedOverlap));
}

#[tokio::test]
async fn trusted_current_title_selects_known_identity_only_for_comparison() {
    for permitted in [true, false] {
        let (temp, mut config, _) = setup();
        config.learning.public_topics.clear();
        configured_actor(&temp, "青峰あおい");
        let binding = bili_binding(&temp, false);
        let captured = window("青峰这段操作挺稳", "short-name-title");
        let title = learning::Evidence {
            id: "stream_fixture".into(),
            source: learning::Source::Stream {
                platform: "youtube".into(),
                stream_id: "fixture_live".into(),
                title_revision: "a".repeat(64),
            },
            audience: learning::Audience::Community {
                domain: binding.domain.clone(),
            },
            public_topic: false,
            observed_at: if permitted {
                captured.now
            } else {
                captured.now.saturating_sub(121)
            },
            occurred_at: None,
            excerpt: "青峰あおい：本次游戏直播".into(),
        };
        let relay =
            Relay::start(vec![json!({"changes":[],"public_claims":[],"search":null})]).await;
        let memory = Arc::new(Mutex::new(memory::Memory::default()));
        let options = memory::ConsolidationOptions {
            episodes: true,
            members: false,
            policy: config.memory.clone(),
        };
        run(Request {
            store: Arc::clone(&temp.1),
            memory: &memory,
            http: &complete::client(),
            routes: &relay.routes(),
            search: None,
            config: &config,
            knowledge: knowledge::SourcePlan::for_bilibili(&config, BTreeMap::new()),
            binding: binding.clone(),
            writer: "learning-test".into(),
            current: Arc::new(|| true),
            publication_current: Arc::new(|| true),
            accounting_current: Arc::new(|| true),
            window: &captured,
            options: &options,
            related: vec![title.clone()],
        })
        .await
        .unwrap();
        let requests = relay.state.seen.lock().unwrap();
        assert_eq!(requests.len(), 1);
        let input: Value =
            serde_json::from_str(requests[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(input["scene"], "bili_live");
        assert!(input["search_topics"].as_array().unwrap().is_empty());
        if permitted {
            assert_eq!(input["configured"][0]["canonical"], "青峰あおい");
            assert!(input["configured"][0]["terms"]
                .as_array()
                .unwrap()
                .iter()
                .all(|term| term != "青峰"));
            let metadata = input["evidence"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|source| source["source"] == "stream")
                .collect::<Vec<_>>();
            assert_eq!(metadata.len(), 1);
            assert_eq!(metadata[0]["id"], title.id);
            assert_eq!(metadata[0]["text"], title.excerpt);
            assert_eq!(metadata[0]["at"], title.observed_at);
            assert!(input["evidence"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|source| source["source"] == "chat")
                .count() > 1);
            assert!(requests[0]["messages"]
                .as_array()
                .unwrap()
                .iter()
                .map(|message| message["content"].as_str().unwrap().chars().count())
                .sum::<usize>() <= extract::INPUT_CHARACTER_LIMIT as usize);
        } else {
            assert!(input.get("configured").is_none());
            assert!(input["evidence"]
                .as_array()
                .unwrap()
                .iter()
                .all(|source| source["source"] != "stream"));
        }
        assert!(learning::list(&temp.1, 100).unwrap().is_empty());
        let batches = learning::batches(&temp.1, 20).unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].usage.model_attempts, 1);
        assert!(batches[0].draft.candidates.is_empty());
        if permitted {
            assert!(batches[0].draft.evidence.contains(&title));
            assert_eq!(
                title.audience,
                learning::Audience::Community {
                    domain: binding.domain
                }
            );
            assert!(!title.public_topic);
        } else {
            assert!(!batches[0].draft.evidence.iter().any(|source| {
                matches!(source.source, learning::Source::Stream { .. })
            }));
        }
    }
}

#[tokio::test]
async fn linked_bili_learning_wire_keeps_source_scene_and_anonymous_speaker_contract() {
    let (temp, config, qq_binding) = setup();
    let binding = bili_binding(&temp, true);
    assert_eq!(binding.domain, qq_binding.domain);
    let mut captured = window("请只记录我明确说的稳定偏好", "bili-scene-quality");
    for line in &mut captured.log {
        line.observed_name =
            memory::ObservedName::new("测试真实昵称", memory::names::NameSource::Bilibili, line.at);
    }
    captured.speakers.insert(
        captured.log[0].speaker.label(),
        "private-platform-person".into(),
    );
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
        knowledge: knowledge::SourcePlan::for_bilibili(&config, BTreeMap::new()),
        binding,
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window: &captured,
        options: &options,
        related: Vec::new(),
    })
    .await
    .unwrap();
    let requests = relay.state.seen.lock().unwrap();
    let system = requests[0]["messages"][0]["content"].as_str().unwrap();
    let payload: Value =
        serde_json::from_str(requests[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(payload["scene"], "bili_live");
    assert!(system.starts_with("B站弹幕：用直播间/观众"));
    assert!(system.contains("匿名speaker/member不入正文"));
    assert!(system.contains("单窗繁简体/调侃/评论不作习惯"));
    assert!(system.contains("真正新外号/特定义项可学"));
    assert!(system.contains("常规姓氏省称仅消歧"));
    assert!(system.contains("本社区/本次活动约定别名只进changes，禁止public_claims"));
    assert!(!requests[0].to_string().contains("测试真实昵称"));
    assert!(!requests[0].to_string().contains("private-platform-person"));
    assert!(
        requests[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|message| message["content"].as_str().unwrap().chars().count())
            .sum::<usize>()
            <= extract::INPUT_CHARACTER_LIMIT as usize
    );
}

#[tokio::test]
async fn extraction_policy_change_closes_frozen_old_window_without_rebuying_or_applying() {
    let (temp, config, binding) = setup();
    let captured = window("testgame 等待复核的旧解释", "old-extraction-policy");
    let relay = Relay::start(Vec::new()).await;
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let routes = relay.routes();
    let http = complete::client();
    let request = Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &http,
        routes: &routes,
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
        related: Vec::new(),
    };
    let held = session(
        &request,
        tokio::time::Instant::now() + Duration::from_secs(20),
    )
    .await
    .unwrap();
    let prepared = extract::prepare(&request, &held).await.unwrap();
    let previous_permissions = learning::hash_json(&(
        3u8,
        &config.learning,
        options.episodes,
        options.members,
        binding.source_binding,
        &held.guard.source,
        request.knowledge.fingerprint(),
        &held.identities.digest,
    ));
    let mut old_guard = held.guard.clone();
    old_guard.permission_generation = format!(
        "comparison1:{previous_permissions}:{}",
        knowledge::replication::documents_stamp(&temp.1).unwrap()
    );
    assert_ne!(
        old_guard.permission_generation,
        held.guard.permission_generation
    );
    let id = batch_id(&request, &old_guard);
    let proposal = json!({"changes":[change("testgame 等待复核的旧解释",None)],"public_claims":[],"search":null});
    let parsed = extract::parse(&proposal.to_string(), &prepared, &options, &id).unwrap();
    let usage = learning::Usage {
        model_attempts: 1,
        received: 20,
        retained: 20,
        processed: prepared.evidence.len() as u32,
        ..Default::default()
    };
    learning::reserve_attempt(
        &temp.1,
        &old_guard,
        &config.learning,
        learning::AttemptKind::Model,
        crate::storage::now(),
    )
    .unwrap();
    learning::freeze(
        &temp.1,
        learning::BatchDraft {
            id: id.clone(),
            usage_batch_id: Some(id.clone()),
            captured_at: captured.now,
            guard: old_guard,
            cursor: captured.captured,
            evidence: parsed.evidence,
            candidates: parsed.candidates,
            usage: usage.clone(),
        },
    )
    .unwrap();
    let outcome = run(request).await.unwrap();
    assert_eq!(outcome, memory::ConsolidationCounts::default());
    assert!(relay.state.seen.lock().unwrap().is_empty());
    assert!(learning::list(&temp.1, 100).unwrap().is_empty());
    let batch = learning::batch(&temp.1, &id).unwrap();
    assert_eq!(batch.usage, usage);
    assert!(batch.complete() && batch.usage_complete);
    assert!(batch.results.iter().all(|result|matches!(result,learning::StepResult::Rejected {reason} if reason=="comparison_context_changed")));
}
