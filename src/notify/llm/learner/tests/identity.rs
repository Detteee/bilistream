use super::*;
use crate::notify::llm::{decide, generation, room, ReplyPlan, Trigger};

fn channel(name: &str, aliases: Vec<String>, id: &str) -> Value {
    json!({"name":name,"aliases":aliases,"platforms":{"youtube":id,"twitch":null,"niconico":null},"riot_puuid":null})
}

fn roster(temp: &TestStore) {
    let mut aliases = (0..8)
        .map(|index| format!("old-alias-{index}"))
        .collect::<Vec<_>>();
    aliases.push("小猪".into());
    temp.1
        .write(
            "channels.json",
            json!({"channels":[channel("紡木こかげ", aliases,"UCW5uhrG1eCBYditmhL0Ykjw")]}),
        )
        .unwrap();
}

fn alias(term: &str, qualifier: Option<&str>) -> Value {
    json!({"kind":"glossary","topic":term,"predicate":"alias","text":format!("{term}用于指代紡木こかげ"),
        "context":"本站称呼","evidence_ids":["e1"],"target":null,"member":null,"uncertain":false,"expires_days":null,
        "novelty":"new","compared":["config0"],"alias":{"term":term,"identity":"config0","qualifier":qualifier}})
}

#[tokio::test]
async fn configured_ninth_alias_is_compared_on_wire_without_new_fact_or_extra_attempt() {
    let (temp, mut config, binding) = setup();
    config.knowledge = true;
    config.learning.search_enabled = true;
    roster(&temp);
    knowledge::create_document(
        &temp.1,
        knowledge::DocDraft {
            title: "主播资料".into(),
            filename: "streamer-relationships.md".into(),
            body: "### 紡木こかげ\n所属：ぶいすぽっ！。\n".into(),
            scope: knowledge::Scope::all(),
            kind: knowledge::DocKind::Document,
        },
    )
    .unwrap();
    let relay = Relay::start(vec![
        json!({"changes":[alias("小猪",None)],"public_claims":[],"search":null}),
    ])
    .await;
    let captured = window("小猪今天在削土豆", "configured-ninth");
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &captured,
        Some(relay.search()),
    )
    .await
    .unwrap();
    assert!(learning::list(&temp.1, 100).unwrap().is_empty());
    assert!(relay.state.queries.lock().unwrap().is_empty());
    let seen = relay.state.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let payload: Value =
        serde_json::from_str(seen[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(payload["configured"][0]["canonical"], "紡木こかげ");
    assert_eq!(payload["configured"][0]["terms"], json!(["小猪"]));
    assert_eq!(payload["configured"][0]["ambiguous"], false);
    assert!(payload["known"].to_string().contains("ぶいすぽ"));
    let known_chars = payload["known"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["text"].as_str().unwrap().chars().count())
        .sum::<usize>();
    assert!(known_chars + payload["configured"].to_string().chars().count() <= 800);
    assert!(!payload["evidence"].to_string().contains("UCW5uhr"));
    assert!(
        seen[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|message| message["content"].as_str().unwrap().chars().count())
            .sum::<usize>()
            <= extract::INPUT_CHARACTER_LIMIT as usize
    );
    let batch = learning::batches(&temp.1, 20).unwrap().remove(0);
    assert_eq!(batch.usage.model_attempts, 1);
    assert_eq!(batch.draft.usage_batch_id.as_ref(), Some(&batch.draft.id));
}

#[tokio::test]
async fn alias_qualifier_and_ambiguity_do_not_become_configured_fact_evidence() {
    crate::install_crypto_provider();
    let (temp, config, binding) = setup();
    roster(&temp);
    let captured = window(
        "小猪这个长称呼叫癫狂小猪，只用于这次削土豆玩笑",
        "alias-qualified",
    );
    let prepared = prepare_fixture(&temp, &config, &binding, &captured).await;
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let proposal = alias("癫狂小猪", Some("只用于这次玩笑"));
    let parsed = extract::parse(
        &json!({"changes":[proposal],"public_claims":[],"search":null}).to_string(),
        &prepared,
        &options,
        "lb_alias_qualified",
    )
    .unwrap();
    assert_eq!(parsed.candidates.len(), 1);
    let mut fact = alias("小猪", None);
    fact["predicate"] = "event_date".into();
    fact["text"] = "小猪这次在周五参加活动".into();
    let parsed = extract::parse(
        &json!({"changes":[fact],"public_claims":[],"search":null}).to_string(),
        &prepared,
        &options,
        "lb_alias_other_fact",
    )
    .unwrap();
    assert_eq!(parsed.candidates.len(), 1);
    let mut limited = alias("小猪", None);
    limited["expires_days"] = 1.into();
    let parsed = extract::parse(
        &json!({"changes":[limited],"public_claims":[],"search":null}).to_string(),
        &prepared,
        &options,
        "lb_alias_time_bound",
    )
    .unwrap();
    assert_eq!(parsed.candidates.len(), 1);
    let mut forged = alias("癫狂小猪", Some("新限定"));
    forged["evidence_ids"] = json!(["config0"]);
    assert!(extract::parse(
        &json!({"changes":[forged],"public_claims":[],"search":null}).to_string(),
        &prepared,
        &options,
        "lb_forged_config"
    )
    .is_err());
    temp.1.write("channels.json",json!({"channels":[channel("紡木こかげ",vec!["小猪".into()],"UCW5uhrG1eCBYditmhL0Ykjw"),channel("另一位主播",vec!["小猪".into()],"UC5UucY0DrWo5xD5K58w1slg")]})).unwrap();
    let prepared = prepare_fixture(&temp, &config, &binding, &captured).await;
    assert_eq!(prepared.configured.len(), 2);
    assert!(prepared
        .configured
        .iter()
        .all(|identity| identity.ambiguous));
    assert!(extract::parse(
        &json!({"changes":[alias("小猪",None)],"public_claims":[],"search":null}).to_string(),
        &prepared,
        &options,
        "lb_ambiguous"
    )
    .is_err());
    let mut uncertain = alias("小猪", None);
    uncertain["uncertain"] = true.into();
    let parsed = extract::parse(
        &json!({"changes":[uncertain],"public_claims":[],"search":null}).to_string(),
        &prepared,
        &options,
        "lb_ambiguous_candidate",
    )
    .unwrap();
    assert_eq!(
        parsed.candidates[0].value.status,
        learning::Status::Candidate
    );
}

#[test]
fn snapshot_never_makes_partial_or_missing_identity_unique() {
    let (temp, _, _) = setup();
    temp.1
        .write(
            "channels.json",
            json!({"channels":[channel("Somebody",vec!["runa".into()],"")]}),
        )
        .unwrap();
    let snapshot = identities::Snapshot::read(&temp.1).unwrap();
    assert!(snapshot.select("bruna").is_empty());
    assert!(snapshot.select("runa")[0].ambiguous);
    let mut rows = (0..512)
        .map(|index| {
            channel(
                &format!("person{index}"),
                vec!["known".into()],
                "UCW5uhrG1eCBYditmhL0Ykjw",
            )
        })
        .collect::<Vec<_>>();
    rows.push(channel(
        "extra",
        vec!["known".into()],
        "UC5UucY0DrWo5xD5K58w1slg",
    ));
    temp.1
        .write("channels.json", json!({"channels":rows}))
        .unwrap();
    let snapshot = identities::Snapshot::read(&temp.1).unwrap();
    assert!(!snapshot.complete);
    assert!(snapshot.select("known").is_empty());
    assert!(snapshot.select("person0")[0].ambiguous);
    assert!(snapshot.canonical_key("person0").is_none());
    for names in [vec!["name".into(); 8192], vec!["长".repeat(42); 2500]] {
        temp.1
            .write(
                "channels.json",
                json!({"channels":[channel("limited", names, "UCW5uhrG1eCBYditmhL0Ykjw")]}),
            )
            .unwrap();
        let snapshot = identities::Snapshot::read(&temp.1).unwrap();
        assert!(!snapshot.complete);
        assert!(snapshot.canonical_key("limited").is_none());
    }
}

#[test]
fn semantic_identity_digest_ignores_order_and_credentials_but_tracks_platform() {
    let (temp, _, _) = setup();
    let mut first = channel(
        "紡木こかげ",
        vec!["小猪".into(), "Kokage".into()],
        "UCW5uhrG1eCBYditmhL0Ykjw",
    );
    let second = channel(
        "另一位主播",
        vec!["other".into()],
        "UC5UucY0DrWo5xD5K58w1slg",
    );
    temp.1
        .write(
            "channels.json",
            json!({"channels":[first.clone(), second.clone()]}),
        )
        .unwrap();
    let before = identities::Snapshot::read(&temp.1).unwrap();
    assert_eq!(
        before.canonical_key("小猪"),
        Some("canonical:youtube:UCW5uhrG1eCBYditmhL0Ykjw".into())
    );
    assert_eq!(
        before.canonical_key("KOKAGE"),
        before.canonical_key("紡木こかげ")
    );
    assert!(before.canonical_key("癫狂小猪").is_none());
    first["aliases"] = json!(["Kokage", "小猪"]);
    first["riot_puuid"] = "unrelated-game-credential".into();
    temp.1
        .write(
            "channels.json",
            json!({"channels":[second.clone(), first.clone()]}),
        )
        .unwrap();
    let reordered = identities::Snapshot::read(&temp.1).unwrap();
    assert!(!before.is_current(&temp.1));
    assert_eq!(before.digest, reordered.digest);
    assert!(!serde_json::to_string(&reordered.select("小猪"))
        .unwrap()
        .contains("unrelated-game-credential"));
    first["platforms"]["youtube"] = "UC5UucY0DrWo5xD5K58w1slg".into();
    temp.1
        .write("channels.json", json!({"channels":[second, first]}))
        .unwrap();
    assert_ne!(
        identities::Snapshot::read(&temp.1).unwrap().digest,
        before.digest
    );
}

#[tokio::test]
async fn channel_change_before_model_admission_makes_no_http_or_budget_charge() {
    let (temp, config, binding) = setup();
    roster(&temp);
    let relay = Relay::start(Vec::new()).await;
    let routes = relay.routes();
    let http = complete::client();
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let captured = window("小猪今天在削土豆", "before-admission");
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let request = Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &http,
        routes: &routes,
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
        related: Vec::new(),
    };
    let session = session(
        &request,
        tokio::time::Instant::now() + Duration::from_secs(10),
    )
    .await
    .unwrap();
    let prepared = extract::prepare(&request, &session).await.unwrap();
    crate::config::replace_channels_for_test(
        Arc::clone(&temp.1),
        crate::config::ChannelsData {
            channels: Vec::new(),
        },
    )
    .await
    .unwrap();
    assert!(model(
        &session,
        &http,
        &routes,
        &extract::messages(&prepared, &options),
        false,
        crate::ai_usage::Stage::LocalExtract
    )
    .await
    .is_err());
    assert!(relay.state.seen.lock().unwrap().is_empty());
    assert_eq!(session.attempts.load(Ordering::Relaxed), 0);
    assert!(learning::batches(&temp.1, 20).unwrap().is_empty());
}

#[tokio::test]
async fn completed_channel_change_retires_held_http_without_rebuying_same_window() {
    let (temp, config, binding) = setup();
    roster(&temp);
    let mut proposed = change("testgame 本次真实新观察", None);
    proposed["novelty"] = "new".into();
    let relay = Relay::start(vec![
        json!({"changes":[proposed],"public_claims":[],"search":null}),
    ])
    .await;
    let (release, paused) = tokio::sync::oneshot::channel();
    *relay.state.paused.lock().unwrap() = Some(paused);
    let captured = window("testgame 小猪本次真实新观察", "channel-change-flight");
    let execution = learn_fixture(&temp, &config, &binding, &relay, &captured, None);
    let mutation = async {
        tokio::time::timeout(Duration::from_secs(10), async {
            while relay.state.seen.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        crate::config::replace_channels_for_test(Arc::clone(&temp.1), serde_json::from_value(json!({"channels":[channel("紡木こかげ",vec!["新称呼".into()],"UCW5uhrG1eCBYditmhL0Ykjw")]})).unwrap()).await.unwrap();
        release.send(()).unwrap();
    };
    let (result, ()) = tokio::join!(execution, mutation);
    assert!(result.is_err());
    assert!(learning::list(&temp.1, 100).unwrap().is_empty());
    let batch = learning::batches(&temp.1, 20).unwrap().remove(0);
    assert_eq!(batch.usage.model_attempts, 1);
    assert!(batch.usage_complete);
    let _ = learn_fixture(&temp, &config, &binding, &relay, &captured, None).await;
    assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
    assert_eq!(learning::batches(&temp.1, 20).unwrap().len(), 1);
}

async fn generate(temp: &TestStore, config: &LlmConfig, scope: memory::Scope, base: &str) -> Value {
    let (wire, output) = generate_after(temp, config, scope, base, |_| {}).await;
    let output = output.unwrap();
    assert_eq!(output.text, "已读取");
    assert!((output.context_guard)());
    wire
}

async fn generate_after(
    temp: &TestStore,
    config: &LlmConfig,
    scope: memory::Scope,
    base: &str,
    on_request: impl FnOnce(Value) + Send + 'static,
) -> (Value, Result<generation::Output, generation::Error>) {
    crate::install_crypto_provider();
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured = Arc::clone(&seen);
    let callback = Arc::new(Mutex::new(Some(on_request)));
    let app = Router::new().route("/chat/completions", post(move |Json(body): Json<Value>| {
        captured.lock().unwrap().push(body.clone());
        let callback = callback.lock().unwrap().take().unwrap();
        async move {
            tokio::task::spawn_blocking(move || callback(body)).await.unwrap();
            Json(json!({"choices":[{"message":{"role":"assistant","content":"已读取"},"finish_reason":"stop"}]}))
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let plan = ReplyPlan {
        reply: vec![Route::new(
            &Provider::default(),
            store::LlmProvider::new("p1", &endpoint, "test-key"),
            LlmModel {
                id: "reply".into(),
                max_tokens: 128,
                ..Default::default()
            },
        )],
        vision: None,
    };
    let memory = Arc::new(Mutex::new(memory::Memory::new()));
    let lease = memory::Memory::begin(&memory, scope).unwrap();
    let transcript = room::Transcript::default();
    let sources = knowledge::SourcePlan::of(config);
    let request = generation::Request {
        http: &complete::client(),
        plan: &plan,
        deadline: tokio::time::Instant::now() + Duration::from_secs(10),
        store: &temp.1,
        memory: &memory,
        lease: &lease,
        live: None,
        user_text: base,
        trigger: Trigger::NameHit,
        purpose: decide::Purpose::Conversation,
        usage_context: None,
        speaker: None,
        members: false,
        image_url: None,
        group_image: None,
        pins: &[],
        episodic: false,
        sources: &sources,
        transcript: &transcript,
        quote: None,
        rich: None,
        brief: None,
        sticker_hints: &[],
        search: None,
        tools_cfg: &config.tools,
        now: crate::storage::now(),
        memory_cfg: &config.memory,
        force_followup: false,
        output_units: None,
    };
    let output = generation::run(&request, || true).await;
    server.abort();
    let result = seen.lock().unwrap().remove(0);
    (result, output)
}

#[tokio::test]
async fn community_fact_reaches_real_reply_and_same_domain_tool_only() {
    let (temp, mut config, binding) = setup();
    config.knowledge = true;
    let text = "testgame 暗号蓝焰表示本群周五集合";
    let relay = Relay::start(vec![
        json!({"changes":[change(text,None)],"public_claims":[],"search":null}),
    ])
    .await;
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window(text, "community-wire"),
        None,
    )
    .await
    .unwrap();
    let request = generate(
        &temp,
        &config,
        memory::Scope::Group(1),
        "testgame 蓝焰是什么意思",
    )
    .await;
    assert!(request["messages"].to_string().contains(text));
    let scoped = knowledge::SourcePlan::of(&config).with_community(Some(&binding.domain));
    assert!(scoped
        .tool_search(&temp.1, "testgame", Some(1))
        .unwrap()
        .iter()
        .any(|line| line.contains(text)));
    let other = learning::Domain::BiliRoom { room_id: 900 };
    assert!(knowledge::SourcePlan::of(&config)
        .with_community(Some(&other))
        .tool_search(&temp.1, "testgame", None)
        .unwrap()
        .is_empty());
    assert!(knowledge::SourcePlan::of(&config)
        .tool_search(&temp.1, "testgame", None)
        .unwrap()
        .is_empty());
    let direct = generate(
        &temp,
        &config,
        memory::Scope::Direct,
        "testgame 蓝焰是什么意思",
    )
    .await;
    assert!(!direct["messages"].to_string().contains(text));
    let mut stored: crate::config::Config =
        serde_json::from_value(temp.1.read("config.json").unwrap().unwrap().value).unwrap();
    stored.bililive.room = 42;
    temp.1
        .write("config.json", serde_json::to_value(&stored).unwrap())
        .unwrap();
    let (mut policy, revision) = crate::danmaku_bot::policy::load(&temp.1).unwrap();
    let learning::Domain::QqGroup {
        binding: group_binding,
        ..
    } = &binding.domain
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
    let linked = generate(
        &temp,
        &config,
        memory::Scope::Bilibili(42),
        "testgame 蓝焰是什么意思",
    )
    .await;
    assert!(linked["messages"].to_string().contains(text));
}

#[tokio::test]
async fn independent_bili_community_uses_its_fact_without_qq_or_document_grants() {
    let (temp, mut config, _) = setup();
    config.knowledge = true;
    let mut stored = temp.1.read("config.json").unwrap().unwrap().value;
    stored["bililive"]["room"] = 42.into();
    temp.1.write("config.json", stored).unwrap();
    let binding =
        memory_binding::snapshot(&temp.1, memory::Scope::Bilibili(42), (0, 0, 0, 0)).unwrap();
    let text = "testgame 红灯表示本直播间暂停猜题";
    let relay = Relay::start(vec![
        json!({"changes":[change(text,None)],"public_claims":[],"search":null}),
    ])
    .await;
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window(text, "bili-community-wire"),
        None,
    )
    .await
    .unwrap();
    let request = generate(
        &temp,
        &config,
        memory::Scope::Bilibili(42),
        "testgame 红灯是什么意思",
    )
    .await;
    assert!(request["messages"].to_string().contains(text));
    let unrelated = generate(
        &temp,
        &config,
        memory::Scope::Group(1),
        "testgame 红灯是什么意思",
    )
    .await;
    assert!(!unrelated["messages"].to_string().contains(text));
    let sources = knowledge::SourcePlan::for_bilibili(&config, BTreeMap::new())
        .with_community(Some(&binding.domain));
    assert!(sources
        .tool_search(&temp.1, "testgame", None)
        .unwrap()
        .iter()
        .any(|line| line.contains(text)));
}

#[tokio::test]
async fn history_clear_preserves_inflight_knowledge_reply_but_exact_delete_revokes_it() {
    for remove_entry in [false, true] {
        let (temp, mut config, binding) = setup();
        config.knowledge = true;
        let text = "testgame 薄荷灯表示本群今晚暂停活动";
        let relay = Relay::start(vec![
            json!({"changes":[change(text,None)],"public_claims":[],"search":null}),
        ])
        .await;
        learn_fixture(
            &temp,
            &config,
            &binding,
            &relay,
            &window(text, "held-reply-retirement"),
            None,
        )
        .await
        .unwrap();
        let entry = learning::list(&temp.1, 20).unwrap().remove(0);
        crate::notify::bot_profile::activate_lifecycle(&temp.1, &|| true).unwrap();
        let writing = Arc::clone(&temp.1);
        let target = entry.clone();
        let (_, output) = generate_after(&temp, &config, memory::Scope::Group(1), "testgame 薄荷灯是什么意思", move |body| {
            assert!(body["messages"].to_string().contains(text));
            if remove_entry {
                let preview = learning::delete_preview(&writing, &[learning::Target { id: target.id, expected_revision: target.revision }]).unwrap();
                learning::delete_entries(&writing, &learning::DeleteRequest {
                    operation: learning::OperationKey { epoch: preview.operation_epoch, id: "delete_held_reply".into() },
                    targets: preview.targets,
                    impact_digest: preview.impact_digest,
                }, &|| true).unwrap();
            } else {
                let preview = learning::clear_preview(&writing, "held_reply").unwrap();
                let request = serde_json::from_value(json!({
                    "operation":{"epoch":preview.operation_epoch,"id":"clear_held_reply"},
                    "selection":{"mode":"all","cutoff":preview.cutoff,"clear_token":preview.clear_token},
                })).unwrap();
                learning::clear_history(&writing, "held_reply", &request, &|| true).unwrap();
            }
            assert!(!crate::notify::bot_profile::load(&writing).unwrap().unwrap().text_pending);
        }).await;
        if remove_entry {
            assert!(matches!(output, Err(generation::Error::Revoked)));
            assert!(knowledge::SourcePlan::of(&config)
                .with_community(Some(&binding.domain))
                .tool_search(&temp.1, "testgame", Some(1))
                .unwrap()
                .is_empty());
        } else {
            let output = output.unwrap();
            assert_eq!(output.text, "已读取");
            assert!((output.context_guard)());
            assert_eq!(learning::entry(&temp.1, &entry.id).unwrap(), entry);
            assert!(learning::changes(&temp.1, 20).unwrap().is_empty());
        }
        assert_eq!(
            learning::batches(&temp.1, 20).unwrap()[0]
                .usage
                .model_attempts,
            1
        );
    }
}

#[tokio::test]
async fn unusable_facts_stay_out_and_community_shares_existing_document_budget() {
    let (temp, mut config, binding) = setup();
    config.knowledge = true;
    let usable = "testgame 星灯表示可以进入房间";
    let pending = "testgame 雾灯可能表示本群明天放假";
    let expired = "testgame 旧灯在过去表示集合结束";
    let mut proposals = [
        change(usable, None),
        change(pending, None),
        change(expired, None),
    ];
    for (index, proposal) in proposals.iter_mut().enumerate() {
        proposal["predicate"] = format!("signal{index}").into();
    }
    proposals[1]["uncertain"] = true.into();
    let relay = Relay::start(vec![
        json!({"changes":proposals,"public_claims":[],"search":null}),
    ])
    .await;
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window(
            &format!("{usable}；{pending}；{expired}"),
            "visibility-budget",
        ),
        None,
    )
    .await
    .unwrap();
    let held = learning::list(&temp.1, 20)
        .unwrap()
        .into_iter()
        .find(|entry| entry.value.text == expired)
        .unwrap();
    let mut value = held.value.clone();
    value.expires_at = Some(crate::storage::now() - 1);
    let evidence = learning::entry_detail(&temp.1, &held.id).unwrap().evidence;
    learning::update_guarded(
        &temp.1,
        &held.id,
        held.revision,
        value,
        evidence,
        (learning::Author::Operator, "expire_signal"),
        &|| true,
    )
    .unwrap();
    let wire = generate(
        &temp,
        &config,
        memory::Scope::Group(1),
        "testgame 星灯雾灯旧灯的意思",
    )
    .await;
    let text = wire["messages"].to_string();
    assert!(text.contains(usable));
    assert!(!text.contains(pending));
    assert!(!text.contains(expired));
    let sources = knowledge::SourcePlan::of(&config).with_community(Some(&binding.domain));
    let tool = sources
        .tool_search(&temp.1, "testgame", Some(1))
        .unwrap()
        .join("\n");
    assert!(tool.contains(usable));
    assert!(!tool.contains(pending));
    assert!(!tool.contains(expired));
    for index in 0..4 {
        knowledge::create_document(
            &temp.1,
            knowledge::DocDraft {
                title: format!("testgame资料{index}"),
                filename: format!("testgame-{index}.md"),
                body: format!("testgame 独立资料{index}：{}", "限定语".repeat(160)),
                scope: knowledge::Scope::all(),
                kind: knowledge::DocKind::Document,
            },
        )
        .unwrap();
    }
    let selected = sources.reply_measured(&temp.1, "testgame", Some(1), Vec::new());
    assert!(selected.lines.len() <= 3);
    assert!(
        selected
            .lines
            .iter()
            .map(|line| line.chars().count())
            .sum::<usize>()
            <= 1024
    );
    assert!(selected.omissions.iter().any(|omission| omission.kind
        == crate::ai_usage::OmissionKind::KnowledgeSkipped
        && omission.items.is_some_and(|count| count > 0)));
    let tool = sources.tool_search(&temp.1, "testgame", Some(1)).unwrap();
    assert!(tool.len() <= 3);
    assert!(tool.iter().map(|line| line.chars().count()).sum::<usize>() <= 1024);
}
