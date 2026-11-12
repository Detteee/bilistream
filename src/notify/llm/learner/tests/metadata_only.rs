use super::*;

fn metadata(at: u64, runtime: bool, index: usize) -> learning::Evidence {
    learning::Evidence {
        id: format!("metadata{index}"),
        source: if runtime {
            learning::Source::Runtime {
                reference: format!("synthetic-runtime-{index}"),
                subject: "testgame".into(),
            }
        } else {
            learning::Source::Stream {
                platform: "youtube".into(),
                stream_id: format!("synthetic-stream-{index}"),
                title_revision: "a".repeat(64),
            }
        },
        audience: learning::Audience::Global,
        public_topic: true,
        observed_at: at,
        occurred_at: None,
        excerpt: format!("testgame {}", "metadata ".repeat(50))
            .chars()
            .take(400)
            .collect(),
    }
}

fn fitted_window(seed: &str) -> memory::ConsolidationWindow {
    let text = format!("testgame {}", "human detail ".repeat(40))
        .chars()
        .take(400)
        .collect::<String>();
    let mut captured = window(&text, seed);
    captured.log.truncate(1);
    captured.received = 1;
    captured.captured = 1;
    captured.cursor = captured.log[0].msg_id.clone();
    captured
}

fn metadata_window(seed: &str) -> memory::ConsolidationWindow {
    let mut captured = fitted_window(seed);
    captured.log[0].msg_id = format!("local:legacy-{seed}");
    captured.cursor = captured.log[0].msg_id.clone();
    captured
}

async fn learn_related(
    temp: &TestStore,
    config: &LlmConfig,
    binding: &memory_binding::MemoryBinding,
    relay: &Relay,
    captured: &memory::ConsolidationWindow,
    related: Vec<learning::Evidence>,
) -> Result<memory::ConsolidationCounts, &'static str> {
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
        config,
        knowledge: knowledge::SourcePlan::of(config),
        binding: binding.clone(),
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window: captured,
        options: &options,
        related,
    })
    .await
}

#[tokio::test]
async fn metadata_only_fitted_window_skips_http_usage_and_attempt_budgets() {
    for kinds in [[false, false], [true, true], [false, true]] {
        let (temp, mut config, binding) = setup();
        config.learning.search_enabled = true;
        config.learning.batches_per_scope_hour = 1;
        config.learning.model_attempts_per_hour = 1;
        let captured = metadata_window("metadata-only");
        let related = kinds
            .into_iter()
            .enumerate()
            .map(|(index, runtime)| metadata(captured.now, runtime, index))
            .collect::<Vec<_>>();
        let relay =
            Relay::start(vec![json!({"changes":[],"public_claims":[],"search":null})]).await;
        let memory = Arc::new(Mutex::new(memory::Memory::default()));
        let http = complete::client();
        let routes = relay.routes();
        let options = memory::ConsolidationOptions {
            episodes: true,
            members: true,
            policy: config.memory.clone(),
        };
        let request = || Request {
            store: Arc::clone(&temp.1),
            memory: &memory,
            http: &http,
            routes: &routes,
            search: Some(relay.search()),
            config: &config,
            knowledge: knowledge::SourcePlan::of(&config),
            binding: binding.clone(),
            writer: "learning-test".into(),
            current: Arc::new(|| true),
            publication_current: Arc::new(|| true),
            accounting_current: Arc::new(|| true),
            window: &captured,
            options: &options,
            related: related.clone(),
        };
        let session = session(
            &request(),
            tokio::time::Instant::now() + Duration::from_secs(20),
        )
        .await
        .unwrap();
        let prepared = extract::prepare(&request(), &session).await.unwrap();
        assert!(captured.log[0].learnable());
        assert_eq!(related::message_generation(&captured.log[0].msg_id), None);
        assert_eq!(prepared.evidence, related);
        let messages = extract::messages(&prepared, &options);
        assert!(extract::message_chars(&messages) <= extract::INPUT_CHARACTER_LIMIT as usize);
        let bus = Arc::new(crate::events::Bus::new());
        let mut meter = bus.register("metadata-only", 8, |event| {
            matches!(
                event,
                crate::events::EventKind::AiUsageStarted(_)
                    | crate::events::EventKind::AiUsageFinished(_)
            )
        });
        bus.seal();
        let result = crate::events::with_test_bus(Arc::clone(&bus), run(request())).await;
        assert_eq!(result.unwrap(), memory::ConsolidationCounts::default());
        let calls = relay.state.seen.lock().unwrap().len();
        eprintln!(
            "METADATA_ONLY kinds={kinds:?} fitted={} chars={} model_calls={} batches={}",
            prepared.evidence.len(),
            extract::message_chars(&messages),
            calls,
            learning::batches(&temp.1, 20).unwrap().len()
        );
        assert_eq!(calls, 0, "metadata-only extraction must not buy a request");
        assert!(meter.try_recv().is_err());
        assert!(relay.state.queries.lock().unwrap().is_empty());
        assert!(learning::batches(&temp.1, 20).unwrap().is_empty());
        let connection = knowledge::open(&temp.1).unwrap();
        let charged: usize = connection
            .query_row(
                "SELECT COUNT(*) FROM learning_records WHERE kind IN ('budget','batch')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(charged, 0);
        let _flight = related::flight(
            &memory,
            &learning::Audience::Community {
                domain: binding.domain.clone(),
            },
            &prepared.topics,
        )
        .unwrap();
        assert_eq!(
            crate::events::with_test_bus(Arc::clone(&bus), run(request()))
                .await
                .unwrap(),
            memory::ConsolidationCounts::default()
        );
        assert!(relay.state.seen.lock().unwrap().is_empty());
        assert!(meter.try_recv().is_err());
        drop(_flight);
        let useful = fitted_window("useful-after-metadata");
        let mut next = request();
        next.window = &useful;
        assert_eq!(
            crate::events::with_test_bus(bus, run(next)).await.unwrap(),
            memory::ConsolidationCounts::default()
        );
        let batches = learning::batches(&temp.1, 20).unwrap();
        assert_eq!(batches.len(), 1);
        assert_eq!(batches[0].usage.model_attempts, 1);
        assert_eq!(batches[0].usage.processed, 1);
        assert!(batches[0].draft.evidence.iter().any(|source| matches!(
            &source.source,
            learning::Source::Message { message_id, .. } if message_id == &useful.log[0].msg_id
        )));
        assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
        assert!(meter.try_recv().is_ok());
        assert!(meter.try_recv().is_ok());
        assert!(meter.try_recv().is_err());
        assert!(relay.state.queries.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn metadata_only_success_advances_the_consolidation_cursor() {
    use crate::notify::conversation::participation::{ParticipationBook, Signal};
    let (temp, config, binding) = setup();
    let relay = Relay::start(Vec::new()).await;
    let at = crate::storage::now();
    let mut book = ParticipationBook::default();
    let original = metadata_window("cursor-source");
    for index in 0..20 {
        let mut line = original.log[0].clone();
        line.msg_id = format!("local:legacy-cursor-source-{index}");
        line.operational = index != 19;
        book.entry("metadata-room", at, line, Signal::Skip);
    }
    let captured = book.take_consolidation("metadata-room", at).unwrap();
    assert_eq!(captured.captured, 20);
    assert_eq!(
        captured.log.iter().filter(|line| line.learnable()).count(),
        1
    );
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let routes = relay.routes();
    let http = complete::client();
    let related = vec![metadata(at, false, 0), metadata(at, true, 1)];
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
        related: related.clone(),
    };
    let held = session(
        &request,
        tokio::time::Instant::now() + Duration::from_secs(20),
    )
    .await
    .unwrap();
    assert_eq!(
        extract::prepare(&request, &held).await.unwrap().evidence,
        related
    );
    let result = run(request).await;
    assert_eq!(result, Ok(memory::ConsolidationCounts::default()));
    book.finish_consolidation("metadata-room", &captured, result, at);
    let status = book.snapshot(at).groups.remove(0).memory_status;
    assert_eq!(status.pending, 0);
    assert_eq!(status.outcome, Some("ok"));
    assert_eq!(book.consolidating(), 0);
    assert!(book.take_consolidation("metadata-room", at + 601).is_none());
    for index in 0..6 {
        let mut line = original.log[0].clone();
        line.msg_id = format!("later-source-{index}");
        line.text = "testgame 后续明确约定".into();
        line.at = at + 601;
        book.entry("metadata-room", at + 601, line, Signal::Skip);
    }
    let next = book.take_consolidation("metadata-room", at + 1202).unwrap();
    assert_eq!(next.captured, 26);
    assert_eq!(next.received, 6);
    assert_eq!(next.log.len(), 6);
    assert!(next
        .log
        .iter()
        .all(|line| line.msg_id.starts_with("later-source-")));
    assert!(relay.state.seen.lock().unwrap().is_empty());
    assert!(learning::batches(&temp.1, 20).unwrap().is_empty());
}

#[tokio::test]
async fn related_message_survives_without_original_origin_processed_input() {
    let (temp, config, qq_binding) = setup();
    let binding = super::scene_quality::bili_binding(&temp, true);
    let captured = metadata_window("related-message-original");
    let mut related = metadata(captured.now, false, 0);
    related.source = learning::Source::Message {
        origin: memory_binding::origin_for_scope(&temp.1, qq_binding.source_scope).unwrap(),
        generation: 1,
        message_id: "synthetic-linked-human".into(),
        speaker_key: None,
    };
    related.audience = learning::Audience::Community {
        domain: binding.domain.clone(),
    };
    related.public_topic = false;
    let relay = Relay::start(vec![json!({"changes":[],"public_claims":[],"search":null})]).await;
    learn_related(
        &temp,
        &config,
        &binding,
        &relay,
        &captured,
        vec![related.clone(), metadata(captured.now, false, 1)],
    )
    .await
    .unwrap();
    let batches = learning::batches(&temp.1, 20).unwrap();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].usage.model_attempts, 1);
    assert_eq!(batches[0].usage.processed, 0);
    assert_eq!(batches[0].draft.evidence.len(), 2);
    assert!(batches[0].draft.evidence.contains(&related));
    assert!(batches[0].usage_complete);
    let seen = relay.state.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let payload: Value =
        serde_json::from_str(seen[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(payload["scene"], "bili_live");
    assert_eq!(payload["evidence"][0]["source"], "chat");
    assert_eq!(payload["evidence"][0]["id"], related.id);
    assert!(relay.state.queries.lock().unwrap().is_empty());
}

#[tokio::test]
async fn same_window_frozen_episode_keeps_recovered_counts_with_metadata_only_preparation() {
    let (temp, config, binding) = setup();
    let relay = Relay::start(Vec::new()).await;
    let captured = metadata_window("frozen-current-window");
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let http = complete::client();
    let routes = relay.routes();
    let mut paid_source = metadata(captured.now, false, 0);
    paid_source.source = learning::Source::Message {
        origin: memory_binding::origin_for_scope(&temp.1, binding.source_scope).unwrap(),
        generation: 1,
        message_id: "paid-related-source".into(),
        speaker_key: None,
    };
    paid_source.id = "e1".into();
    paid_source.audience = learning::Audience::Community {
        domain: binding.domain.clone(),
    };
    paid_source.public_topic = false;
    paid_source.excerpt = "testgame 本次活动约定下周讨论".into();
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
        related: vec![paid_source],
    };
    let held = session(
        &request,
        tokio::time::Instant::now() + Duration::from_secs(20),
    )
    .await
    .unwrap();
    let prepared = extract::prepare(&request, &held).await.unwrap();
    let id = batch_id(&request, &held.guard);
    let mut episode = change("testgame 本次活动约定下周讨论", None);
    episode["kind"] = "episode".into();
    episode["predicate"] = "meeting".into();
    episode["expires_days"] = 7.into();
    let parsed = extract::parse(
        &json!({"changes":[episode],"public_claims":[],"search":null}).to_string(),
        &prepared,
        &options,
        &id,
    )
    .unwrap();
    assert_eq!(parsed.candidates.len(), 1);
    let frozen = learning::freeze(
        &temp.1,
        learning::BatchDraft {
            id: id.clone(),
            usage_batch_id: Some(id.clone()),
            captured_at: captured.now,
            guard: held.guard.clone(),
            cursor: captured.captured,
            evidence: parsed.evidence,
            candidates: parsed.candidates,
            usage: learning::Usage {
                model_attempts: 1,
                received: 1,
                retained: 1,
                processed: 1,
                ..Default::default()
            },
        },
    )
    .unwrap();
    assert!(!frozen.complete());
    let metadata = vec![
        metadata(captured.now, false, 0),
        metadata(captured.now, true, 1),
    ];
    let request = Request {
        related: metadata.clone(),
        ..request
    };
    let fitted = extract::prepare(&request, &held).await.unwrap();
    assert_eq!(fitted.evidence, metadata);
    let bus = Arc::new(crate::events::Bus::new());
    let mut meter = bus.register("recover-metadata", 8, |event| {
        matches!(
            event,
            crate::events::EventKind::AiUsageStarted(_)
                | crate::events::EventKind::AiUsageFinished(_)
        )
    });
    bus.seal();
    let counts = crate::events::with_test_bus(bus, run(request))
        .await
        .unwrap();
    assert_eq!(
        counts,
        memory::ConsolidationCounts {
            episodes: 1,
            members: 0
        }
    );
    let completed = learning::batch(&temp.1, &id).unwrap();
    assert!(completed.complete());
    assert_eq!(
        completed.results,
        vec![learning::StepResult::Applied { revision: 1 }]
    );
    assert_eq!(completed.usage, frozen.usage);
    assert_eq!(completed.draft, frozen.draft);
    assert_eq!(learning::list(&temp.1, 20).unwrap().len(), 1);
    assert!(relay.state.seen.lock().unwrap().is_empty());
    assert!(meter.try_recv().is_err());
}
