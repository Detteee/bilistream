use super::*;
use crate::notify::llm::room::LogLine;

fn relay(at: u64) -> context::RelayContext {
    context::RelayContext {
        room_id: 1,
        source: context::RelaySource {
            node_id: "test-node".into(),
            platform: "twitch".into(),
            channel_id: "test-channel".into(),
            stream_id: Some("test-session".into()),
        },
        title: "LTK 本届正赛".into(),
        observed_at: at,
    }
}

fn at(id: usize, text: &str, timestamp: u64) -> LogLine {
    let mut observed = line(id, text);
    observed.at = timestamp;
    observed
}

#[test]
fn prior_context_is_bounded_read_only_and_cannot_admit_new_noise() {
    let mut buffer = input::Buffer::default();
    for index in 0..20 {
        buffer.push(at(index, "术语=明确解释", 100 + index as u64), 120);
    }
    let sealed = buffer.seal(300).unwrap();
    buffer.consume(&sealed);
    assert_eq!(buffer.pending(), 0);
    let next = at(20, "short conversation", 301);
    buffer.push(next.clone(), 301);
    let context = buffer.context(std::slice::from_ref(&next));
    assert_eq!(context.len(), input::CONTEXT_EVENTS);
    assert_eq!(context[0].msg_id, "message_12");
    assert!(
        context
            .iter()
            .map(|line| line.text.chars().count())
            .sum::<usize>()
            <= input::CONTEXT_CHARS
    );
    assert!(buffer.seal(400).is_none());
    buffer.push(at(19, "术语=明确解释", 119).with_operation(true), 400);
    assert!(!buffer
        .context(std::slice::from_ref(&next))
        .iter()
        .any(|line| line.msg_id == "message_19"));
    buffer.push(at(19, "术语=明确解释", 119), 401);
    assert_eq!(buffer.pending(), 1);
    for index in 30..560 {
        buffer.push(at(index, "ignored", 402).with_operation(true), 402);
    }
    buffer.push(at(18, "术语=明确解释", 118).with_operation(true), 403);
    buffer.push(at(18, "术语=明确解释", 118), 403);
    assert_eq!(buffer.pending(), 1);
    assert!(buffer.seal(1002).is_none());
    assert!(buffer.context(&[at(22, "test", 1002)]).is_empty());
}

#[test]
fn short_facts_and_question_answers_enter_without_inventing_reply_handles() {
    for lines in [
        vec![at(0, "LTK正赛周末举办，仅本届", 100)],
        vec![at(0, "LTK正赛什么时候", 100), at(1, "周末", 101)],
    ] {
        let mut buffer = input::Buffer::default();
        for line in &lines {
            buffer.push(line.clone(), line.at);
        }
        let selected = buffer.seal(300).unwrap();
        assert_eq!(selected.len(), lines.len());
        assert!(selected.iter().all(|line| line.reply_to.is_none()));
    }
    for text in ["周末", "哈哈哈哈", "正赛什么时候？"] {
        let mut buffer = input::Buffer::default();
        buffer.push(at(0, text, 100), 100);
        assert!(buffer.seal(300).is_none());
    }
    let mut buffer = input::Buffer::default();
    let question = at(0, "LTK正赛什么时候", 100);
    buffer.push(question.clone(), 100);
    buffer.consume(&[question]);
    buffer.push(at(1, "周末", 120), 120);
    let selected = buffer.seal(300).unwrap();
    assert_eq!(selected.len(), 1);
    assert_eq!(buffer.context(&selected)[0].text, "LTK正赛什么时候");
    let mut buffer = input::Buffer::default();
    let question = at(0, "LTK正赛什么时候", 100);
    buffer.push(question.clone(), 100);
    buffer.consume(&[question]);
    buffer.push(at(1, "周末", 100), 100);
    let selected = buffer.seal(300).unwrap();
    assert_eq!(buffer.context(&selected)[0].msg_id, "message_0");
    let question = at(2, "LTK正赛什么时候", 101).with_relay_context(Some(relay(101)));
    let answer = at(3, "如果不延期就在周末，否则另行通知", 102);
    let required = input::required(&[question, answer], &[]).unwrap();
    assert_eq!(
        required,
        std::collections::HashSet::from(["message_2".into(), "message_3".into()])
    );
}

#[test]
fn frozen_names_and_relay_context_survive_consumption_and_weaker_duplicates() {
    let name = memory::ObservedName::new("小明", memory::names::NameSource::Bilibili, 100).unwrap();
    let original = at(0, "LTK正赛周末举办，仅本届", 100)
        .with_name(Some(name.clone()))
        .with_relay_context(Some(relay(100)));
    let mut buffer = input::Buffer::default();
    buffer.push(original.clone(), 100);
    let mut changed = relay(101);
    changed.title = "另一场比赛".into();
    buffer.push(original.with_relay_context(Some(changed)), 101);
    let sealed = buffer.seal(300).unwrap();
    assert_eq!(sealed[0].relay_context, Some(relay(100)));
    assert_eq!(sealed[0].observed_name, Some(name));
    buffer.consume(&sealed);
    let next = at(1, "新消息", 301);
    buffer.push(next.clone(), 301);
    let background = buffer.context(&[next]);
    assert_eq!(background[0].relay_context, Some(relay(100)));
}

#[test]
fn background_can_support_new_information_but_cannot_be_learned_alone() {
    let mut material = prepared(vec![at(0, "周末，仅本届", 120)]);
    let mut prior = prepared(vec![at(1, "LTK正赛什么时候", 100)])
        .lines
        .remove(0);
    prior.id = "b0".into();
    material.background.push(prior);
    let audience = Audience::Community {
        domain: crate::notify::scope::Domain::BiliRoom { room_id: 1 },
    };
    let proposal = |sources: Value| json!({"kind":"fact","content":{"subject":"LTK正赛","statement":"周末举办","qualifiers":["仅本届"],"retrieval_phrases":[]},"sources":sources,"replaces":null});
    let raw = json!({"proposals":[
        proposal(json!([{"id":"b0","quote":"LTK正赛什么时候"},{"id":"m0","quote":"周末"}])),
        proposal(json!([{"id":"b0","quote":"LTK正赛什么时候"}])),
        proposal(json!([{"id":"m0","quote":"周末"},{"id":"m0","quote":"周末"}])),
        proposal(json!([{"id":"c0","quote":"LTK"}]))
    ],"lookup":null})
    .to_string();
    let parsed = extract::parse(&raw, &material, &audience, 130).unwrap();
    assert_eq!(parsed.proposals.len(), 1);
    assert_eq!(parsed.diagnostics.rejected_count(), 3);
    assert_eq!(parsed.proposals[0].evidence[1].excerpt, "周末，仅本届");
}

#[test]
fn known_question_reply_requires_both_sources_and_a_new_non_question() {
    let question = "LTK正赛什么时候？";
    let answer = "周末，仅本届";
    let mut material = prepared(vec![
        at(0, question, 100),
        at(1, answer, 105).with_reply_to(Some("message_0".into())),
        at(2, "现在还没有公布下一届什么时候开打", 106),
    ]);
    let audience = Audience::Community {
        domain: crate::notify::scope::Domain::BiliRoom { room_id: 1 },
    };
    let with_sources = |sources: Value| {
        let mut draft = proposal(answer);
        draft["sources"] = sources;
        draft
    };
    let question_source = json!({"id":"m0","quote":question});
    let answer_source = json!({"id":"m1","quote":"周末"});
    let raw = json!({"proposals":[
        with_sources(json!([question_source])),
        with_sources(json!([answer_source])),
        with_sources(json!([question_source,answer_source])),
        {"kind":"fact", "content":{"subject":"下一届比赛","statement":"截至记录时未公布开赛时间",
            "qualifiers":[],"retrieval_phrases":[]},
            "sources":[{"id":"m2","quote":"没有公布"}]}
    ]})
    .to_string();
    let parsed = extract::parse(&raw, &material, &audience, 110).unwrap();
    assert_eq!(parsed.diagnostics.rejected_count(), 2);
    assert_eq!(parsed.proposals.len(), 2);
    let evidence = &parsed.proposals[0].evidence;
    assert_eq!(evidence[0].excerpt, question);
    assert_eq!(evidence[0].observed_at, 100);
    assert_eq!(evidence[1].excerpt, answer);
    assert_eq!(evidence[1].observed_at, 105);
    assert!(
        matches!(&evidence[1].source, learned::Source::Message { reply_to: Some(parent), .. } if parent == "message_0")
    );

    let prior = material.lines.remove(0);
    material.background.push(prior);
    let parsed = extract::parse(&raw, &material, &audience, 110).unwrap();
    assert_eq!(parsed.diagnostics.rejected_count(), 2);
    assert_eq!(parsed.proposals.len(), 2);

    let prior = material.lines.remove(0);
    material.background.push(prior);
    let parsed = extract::parse(&raw, &material, &audience, 110).unwrap();
    assert_eq!(parsed.diagnostics.rejected_count(), 3);
    assert_eq!(parsed.proposals.len(), 1);
}

#[test]
fn automatic_deadline_requires_a_future_timestamp_in_the_cited_excerpt() {
    let future = "2030-07-21T21:30:00+08:00";
    let past = "2030-07-20T21:30:00+08:00";
    let fractional = "2030-07-21T21:30:00.500+08:00";
    let expiry = chrono::DateTime::parse_from_rfc3339(future)
        .unwrap()
        .timestamp() as u64;
    let now = expiry - 60;
    let material = prepared(vec![
        at(0, &format!("活动安排有效至 {future}"), now - 1),
        at(1, &format!("旧活动安排有效至 {past}"), now - 1),
        at(2, &format!("活动安排有效至 {fractional}"), now - 1),
        at(3, "活动安排今晚到期", now - 1),
    ]);
    let audience = Audience::Community {
        domain: crate::notify::scope::Domain::BiliRoom { room_id: 1 },
    };
    let draft = |source: &str, deadline: Option<&str>| {
        let mut draft = proposal("活动安排");
        draft["sources"][0]["id"] = json!(source);
        draft["expires_at"] = json!(deadline);
        draft
    };
    let raw = json!({"proposals":[
        draft("m0", Some(future)),
        draft("m3", Some(future)),
        draft("m1", Some(past)),
        draft("m2", Some(fractional)),
        draft("m3", None)
    ]})
    .to_string();
    let parsed = extract::parse(&raw, &material, &audience, now).unwrap();
    assert_eq!(parsed.diagnostics.rejected_count(), 3);
    let deadlines: Vec<_> = parsed
        .proposals
        .iter()
        .map(|item| item.expires_at)
        .collect();
    assert_eq!(deadlines, [Some(expiry), None]);
    assert!(parsed.proposals[0].evidence[0].excerpt.contains(future));
}

#[test]
fn fact_evidence_keeps_denial_and_conditions_while_expression_uses_exact_subclauses() {
    let audience = Audience::Community {
        domain: crate::notify::scope::Domain::BiliRoom { room_id: 1 },
    };
    for text in [
        "不是周末，是周一",
        "如果不延期就在周末",
        "据说周末，尚未确认",
        "有人说周末，但这个说法已撤回",
    ] {
        let material = prepared(vec![line(0, text)]);
        let raw = json!({"proposals":[proposal("周末")],"lookup":null}).to_string();
        let parsed = extract::parse(&raw, &material, &audience, crate::storage::now()).unwrap();
        assert_eq!(parsed.proposals[0].evidence[0].excerpt, text);
    }
    let material = prepared(vec![
        line(0, "今天好冷。外面还下雨"),
        line(1, "多穿点。别着凉").with_reply_to(Some("message_0".into())),
    ]);
    let raw = json!({"proposals":[{"kind":"expression","content":{"cue":"今天好冷","reply":"多穿点","scene":"关心朋友"},"sources":[{"id":"m0","quote":"今天好冷"},{"id":"m1","quote":"多穿点"}],"replaces":null}],"lookup":null}).to_string();
    let parsed = extract::parse(&raw, &material, &audience, crate::storage::now()).unwrap();
    assert_eq!(parsed.proposals.len(), 1);
    assert_eq!(parsed.proposals[0].evidence[0].excerpt, "今天好冷");
}

#[test]
fn fitting_keeps_the_required_complete_component_before_noisy_prefixes() {
    let routes = vec![Route::new(
        &Provider::default(),
        crate::notify::llm::LlmProvider::new("test", "http://localhost", "test-key"),
        LlmModel {
            id: "test-model".into(),
            ..Default::default()
        },
    )];
    let mut material = prepared(
        (0..64)
            .map(|index| at(index, "short conversation", 100))
            .collect(),
    );
    for (index, line) in material.lines.iter_mut().enumerate() {
        let mut context = relay(100);
        context.title = format!("source-{index} {}", "title ".repeat(120));
        line.context = Some(context);
    }
    material.lines[63].text = "LTK正赛周末举办，仅本届".into();
    material.required.insert("m63".into());
    extract::fit(&mut material, &routes).unwrap();
    assert!(material.lines.len() < 64);
    assert!(material.lines.iter().any(|line| line.id == "m63"));
    assert!(
        complete::learning_request_chars(&routes, &extract::messages(&material))
            <= extract::REQUEST_CHARS
    );
    let mut prior = prepared(vec![at(90, &"context ".repeat(3000), 90)])
        .lines
        .remove(0);
    prior.id = "b0".into();
    material.background = vec![prior];
    material.lines.last_mut().unwrap().reply_to = Some("b0".into());
    material.required.insert("b0".into());
    assert_eq!(extract::fit(&mut material, &routes), Err("input_budget"));
}

#[tokio::test]
async fn actual_request_keeps_observed_context_separate_and_consumes_only_new_input() {
    use crate::notify::conversation::participation::{ParticipationBook, Signal};
    crate::install_crypto_provider();
    let (temp, config, _) = setup("learner-frozen-context-wire");
    temp.1
        .write("config.json", json!({"bililive":{"room":1}}))
        .unwrap();
    let binding =
        memory_binding::snapshot(&temp.1, memory::Scope::Bilibili(1), (0, 0, 0, 0)).unwrap();
    let timestamp = crate::storage::now();
    let name =
        memory::ObservedName::new("观众小明", memory::names::NameSource::Bilibili, timestamp)
            .unwrap();
    let mut book = ParticipationBook::default();
    book.bind_learning("room", input::binding_key(&temp.1, &binding), timestamp);
    for observed in [
        at(0, "LTK正赛什么时候", timestamp).with_relay_context(Some(relay(timestamp))),
        at(1, "周末，仅本届", timestamp + 1)
            .with_name(Some(name))
            .with_relay_context(Some(relay(timestamp))),
    ] {
        book.entry_from("room", observed.at, observed, Signal::Skip, None);
    }
    let window = book.take_consolidation("room", timestamp + 100).unwrap();
    let requests = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let received = Arc::clone(&requests);
    let app = axum::Router::new().route("/chat/completions", axum::routing::post(move |axum::Json(body):axum::Json<Value>| {
        received.lock().unwrap().push(body);
        async move {axum::Json(json!({"choices":[{"message":{"role":"assistant","content":json!({"proposals":[{"kind":"fact","content":{"subject":"LTK正赛","statement":"周末举办","qualifiers":["仅本届"],"retrieval_phrases":[]},"sources":[{"id":"m0","quote":"LTK正赛什么时候"},{"id":"m1","quote":"周末"}],"replaces":null}],"lookup":null}).to_string()},"finish_reason":"stop"}]}))}
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let routes = vec![Route::new(
        &Provider::default(),
        super::super::super::LlmProvider::new("test", &base, "test_key"),
        LlmModel {
            id: "test_model".into(),
            ..Default::default()
        },
    )];
    let result = run(Request {
        store: Arc::clone(&temp.1),
        http: &complete::client(),
        routes: &routes,
        search: None,
        config: &config,
        knowledge: knowledge::SourcePlan::for_bilibili(&config, Default::default()),
        binding,
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window: &window,
    })
    .await;
    assert_eq!(result.as_ref().unwrap().proposed, 1);
    book.finish_consolidation("room", &window, result, timestamp + 101);
    assert!(book.take_consolidation("room", timestamp + 300).is_none());
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let user = requests[0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "user")
        .unwrap();
    let wire: Value = serde_json::from_str(user["content"].as_str().unwrap()).unwrap();
    assert_eq!(wire["messages"][1]["display_name"], "观众小明");
    assert_eq!(
        wire["messages"][1]["observed_at"],
        crate::notify::live_events::rfc3339(timestamp + 1)
    );
    assert_eq!(wire["messages"][1]["relay_context"], "c0");
    assert_eq!(
        wire["context"]["relay_sources"][0]["snapshot"]["title"],
        "LTK 本届正赛"
    );
    assert!(wire["messages"][1]["reply_to"].is_null());
    let page = learned::catalogue(&temp.1, &learned::Query::default()).unwrap();
    assert_eq!(page.items[0].state, learned::State::Pending);
    assert_eq!(page.items[0].evidence[1].excerpt, "周末，仅本届");
    assert_eq!(page.items[0].evidence[1].context, Some(relay(timestamp)));
    let runs = storage::catalogue(&temp.1, &storage::Query::default()).unwrap();
    assert_eq!(runs.items[0].admitted, 2);
    assert_eq!(runs.items[0].model_attempts, 1);
    server.abort();
}

#[test]
fn uncertain_negative_fact_must_not_be_strengthened() {
    // Reconstructed from a persisted pending proposal and its preserved evidence.
    // This is not a recording of the original provider request or response.
    let source = "葛叶sf6有上到传说,但像未和moka打过";
    let other_source = "葛叶碰瓷不了moka，彩虹有男虎，正经街霸6职业，赢过小孩的";
    let observed_statement = "群友#75f称葛叶在《街头霸王6》中上到过传说段位，但曾与moka打过；群友#bc2则认为葛叶碰瓷不了moka";
    let material = prepared(vec![at(0, source, 100), at(1, other_source, 110)]);
    let audience = Audience::Community {
        domain: crate::notify::scope::Domain::BiliRoom { room_id: 1 },
    };
    let raw = json!({
        "proposals": [{
            "kind": "fact",
            "content": {
                "subject": "葛叶与moka（街头霸王6）",
                "statement": observed_statement,
                "qualifiers": ["群聊发言", "街头霸王6（SF6）"],
                "retrieval_phrases": ["葛叶 sf6 传说 moka", "葛叶 碰瓷不了 moka"]
            },
            "sources": [{"id":"m0", "quote":source}, {"id":"m1", "quote":other_source}],
            "replaces": null,
            "expires_at": null
        }],
        "lookup": null
    })
    .to_string();
    let parsed = extract::parse(&raw, &material, &audience, 130).unwrap();
    assert_eq!(parsed.proposals.len(), 1);
    assert!(
        parsed.proposals.iter().all(|proposal| proposal.source_window.as_ref().is_some_and(|window| {
            let rendered = window.render();
            rendered.contains(source) && rendered.contains(other_source) && !rendered.contains(observed_statement)
        })),
        "unsupported affirmative strengthening of uncertain negative evidence must not become an adoptable proposal"
    );
}

#[test]
fn invalid_source_windows_reject_candidates_with_diagnostics() {
    let text = "测试活动周六举办，雨天延期";
    let audience = Audience::Community {
        domain: crate::notify::scope::Domain::BiliRoom { room_id: 1 },
    };
    let raw = json!({"proposals":[proposal(text)],"lookup":null}).to_string();
    for expected in [
        "source_window_empty",
        "source_window_kind",
        "source_window_binding",
        "source_window_invalid",
    ] {
        let mut material = prepared(vec![at(0, text, 100), at(1, text, 110)]);
        match expected {
            "source_window_empty" => material.lines.clear(),
            "source_window_kind" => {
                material.lines[0].source = learned::Source::Operator {
                    principal: "fixture".into(),
                    operation_id: "fixture".into(),
                };
            }
            "source_window_binding" => {
                if let learned::Source::Message { generation, .. } = &mut material.lines[1].source {
                    *generation += 1;
                }
            }
            _ => material.lines[0].text.clear(),
        }
        let parsed = extract::parse(&raw, &material, &audience, 130)
            .unwrap_or_else(|error| panic!("{expected} lost diagnostics: {error}"));
        assert!(parsed.proposals.is_empty());
        assert!(parsed.diagnostics.valid_extraction());
        assert_eq!(parsed.diagnostics.candidates, 1);
        assert_eq!(
            serde_json::to_value(&parsed.diagnostics.rejected).unwrap(),
            json!({expected:1})
        );
    }
}
