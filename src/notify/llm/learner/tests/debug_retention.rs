use super::*;

fn setup_bili() -> (TestStore, LlmConfig, memory_binding::MemoryBinding) {
    let (temp, config, _) = setup();
    let mut saved: crate::config::Config =
        serde_json::from_value(temp.1.read("config.json").unwrap().unwrap().value).unwrap();
    saved.bililive.room = 77;
    temp.1
        .write("config.json", serde_json::to_value(saved).unwrap())
        .unwrap();
    let binding =
        memory_binding::snapshot(&temp.1, memory::Scope::Bilibili(77), (23, 1, 1, 0)).unwrap();
    (temp, config, binding)
}

async fn learn(
    temp: &TestStore,
    config: &LlmConfig,
    binding: &memory_binding::MemoryBinding,
    relay: &Relay,
    captured: &memory::ConsolidationWindow,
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
        related: Vec::new(),
    })
    .await
}

async fn extracted(
    temp: &TestStore,
    config: &LlmConfig,
    binding: &memory_binding::MemoryBinding,
    relay: &Relay,
    captured: &memory::ConsolidationWindow,
) -> (Session, Result<memory::ConsolidationCounts, &'static str>) {
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let http = complete::client();
    let routes = relay.routes_with_fallbacks(2);
    let request = Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &http,
        routes: &routes,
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
        related: Vec::new(),
    };
    let session = session(
        &request,
        tokio::time::Instant::now() + Duration::from_secs(20),
    )
    .await
    .unwrap();
    let result = execute(request, session.clone()).await;
    (session, result)
}

#[tokio::test]
async fn terminal_capture_survives_writer_between_extraction_and_accounting() {
    let (temp, config, binding) = setup_bili();
    let captured = window("testgame 周末有效，平日不适用。", "terminal-writer");
    let relay = Relay::start(vec![json!({"changes":[],"public_claims":[],"search":null})]).await;
    let (session, result) = extracted(&temp, &config, &binding, &relay, &captured).await;
    result.unwrap();
    let batch = learning::batches(&temp.1, 20).unwrap().remove(0);
    assert!(batch.complete());
    assert!(!batch.usage_complete);
    let before = learning::debug::read(&temp.1, &batch.draft.id).unwrap();
    assert_eq!(before.outcome.as_deref(), Some("extracting"));

    let mut writer = knowledge::open(&temp.1).unwrap();
    let transaction = writer
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let started = std::time::Instant::now();
    debug::finish(&session, true);
    assert!(started.elapsed() < Duration::from_millis(500));
    drop(transaction);
    finish_usage(&session).await.unwrap();

    let batch = learning::batch(&temp.1, &batch.draft.id).unwrap();
    assert!(batch.complete() && batch.usage_complete);
    assert_eq!(batch.usage.model_attempts, 1);
    assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
    let after = learning::debug::read(&temp.1, &batch.draft.id).unwrap();
    assert_eq!(after.outcome.as_deref(), Some("zero"));
    assert_eq!(after.counts.as_ref().unwrap().raw_proposals, Some(0));
    assert_eq!(after.counts.as_ref().unwrap().accepted_proposals, Some(0));
    assert_eq!(after.revision, before.revision);
    assert_eq!(after.expires_at, before.expires_at);
    assert_eq!(after.rows, before.rows);
}

#[tokio::test]
async fn failed_terminal_update_rolls_back_only_diagnostics_and_never_rebuys_http() {
    for fail_completion in [false, true] {
        let (temp, config, binding) = setup_bili();
        let captured = window("testgame 周末才有效。", "terminal-savepoint");
        if fail_completion {
            knowledge::open(&temp.1)
                .unwrap()
                .execute_batch(
                    "CREATE TRIGGER reject_debug_completion AFTER UPDATE ON learning_debug
                 BEGIN SELECT RAISE(FAIL,'synthetic diagnostic failure'); END;",
                )
                .unwrap();
        }
        let relay =
            Relay::start(vec![json!({"changes":[],"public_claims":[],"search":null})]).await;
        learn(&temp, &config, &binding, &relay, &captured)
            .await
            .unwrap();
        let batch = learning::batches(&temp.1, 20).unwrap().remove(0);
        assert!(batch.complete() && batch.usage_complete);
        assert_eq!(batch.usage.model_attempts, 1);
        assert!(batch.usage.processed > 0);
        let view = learning::debug::read(&temp.1, &batch.draft.id).unwrap();
        assert_eq!(
            view.outcome.as_deref(),
            Some(if fail_completion {
                "extracting"
            } else {
                "zero"
            })
        );
        assert_eq!(
            view.counts.unwrap().raw_proposals,
            if fail_completion { None } else { Some(0) }
        );
        let receipt = knowledge::replication::receipt(&temp.1).unwrap();
        let metadata = temp
            .1
            .read(crate::notify::bot_profile::RECORD)
            .unwrap()
            .unwrap()
            .value;
        assert_eq!(metadata["text_pending"], false);
        assert_eq!(metadata["knowledge_receipt"], receipt);
        learn(&temp, &config, &binding, &relay, &captured)
            .await
            .unwrap();
        assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn fallback_and_deadline_expiry_keep_exact_terminal_capture() {
    let (temp, config, binding) = setup_bili();
    let captured = window("testgame 周末有效，平日不适用。", "terminal-fallback");
    let relay = Relay::start_with_failures(
        vec![json!({"changes":[],"public_claims":[],"search":null})],
        1,
    )
    .await;
    let (mut session, result) = extracted(&temp, &config, &binding, &relay, &captured).await;
    result.unwrap();
    session.deadline = tokio::time::Instant::now();
    assert!(!session.current());
    debug::finish(&session, true);
    finish_usage(&session).await.unwrap();
    let batch = learning::batches(&temp.1, 20).unwrap().remove(0);
    assert!(batch.complete() && batch.usage_complete);
    assert_eq!(batch.usage.model_attempts, 2);
    assert_eq!(relay.state.seen.lock().unwrap().len(), 2);
    let view = learning::debug::read(&temp.1, &batch.draft.id).unwrap();
    assert_eq!(view.outcome.as_deref(), Some("zero"));
    assert_eq!(view.counts.unwrap().raw_proposals, Some(0));
}

#[tokio::test]
async fn late_admission_after_timeout_finishes_error_without_model_or_proposals() {
    let (temp, config, binding) = setup_bili();
    let captured = window("testgame 只限周末。", "terminal-cancelled");
    let relay = Relay::start(Vec::new()).await;
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let http = complete::client();
    let routes = relay.routes();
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
        tokio::time::Instant::now() + Duration::from_secs(20),
    )
    .await
    .unwrap();
    let (entered, entered_rx) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    session.debug.lock().unwrap().after_insert = Some(Box::new(move || {
        entered.send(()).unwrap();
        release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }));
    let mut execute = Box::pin(execute(request, session.clone()));
    tokio::select! {
        result = &mut execute => panic!("admission must remain held: {result:?}"),
        result = entered_rx => result.unwrap(),
    }
    assert!(tokio::time::timeout(Duration::from_millis(10), execute)
        .await
        .is_err());
    debug::finish(&session, false);
    finish_usage(&session).await.unwrap();
    let batch = learning::batches(&temp.1, 20).unwrap().remove(0);
    assert!(batch.complete() && batch.usage_complete);
    assert_eq!(
        learning::debug::read(&temp.1, &batch.draft.id)
            .unwrap()
            .outcome
            .as_deref(),
        Some("extracting")
    );
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if learning::debug::read(&temp.1, &batch.draft.id)
                .unwrap()
                .outcome
                .as_deref()
                == Some("error")
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let view = learning::debug::read(&temp.1, &batch.draft.id).unwrap();
    assert_eq!(view.outcome.as_deref(), Some("error"));
    assert_eq!(view.counts.unwrap().raw_proposals, None);
    assert!(relay.state.seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn actual_bili_wire_keeps_prefit_rows_and_exact_final_source_mapping() {
    let (temp, config, binding) = setup_bili();
    let mut captured = window("testgame 周末有效，平日不适用。", "private-platform");
    captured.log[1].notice = true;
    captured.log[2].sticker = true;
    captured.log[3].operational = true;
    captured.log[4].msg_id = "local:legacy-unknown".into();
    let relay = Relay::start(vec![json!({"changes":[],"public_claims":[],"search":null})]).await;
    learn(&temp, &config, &binding, &relay, &captured)
        .await
        .unwrap();
    let batch = learning::batches(&temp.1, 20).unwrap().remove(0);
    let view = learning::debug::read(&temp.1, &batch.draft.id).unwrap();
    assert_eq!(view.availability, "available");
    assert_eq!(view.outcome.as_deref(), Some("zero"));
    assert_eq!(view.rows.len(), captured.log.len());
    for (row, line) in view.rows.iter().zip(&captured.log) {
        assert_eq!(row.text, line.text);
        assert_eq!(row.at, line.at);
        let selected = batch.draft.evidence.iter().any(|source| matches!(&source.source, learning::Source::Message { message_id, .. } if message_id == &line.msg_id));
        assert_eq!(row.selected, selected);
    }
    assert_eq!(view.rows[1].stage, "ineligible");
    assert_eq!(view.rows[2].stage, "ineligible");
    assert_eq!(view.rows[3].stage, "ineligible");
    assert_eq!(view.rows[4].stage, "generation_revoked");
    let counts = view.counts.as_ref().unwrap();
    assert_eq!(counts.retained, 20);
    assert_eq!(counts.eligible, 17);
    assert_eq!(counts.prepared, 16);
    assert_eq!(counts.selected, batch.usage.processed as usize);
    assert_eq!(counts.raw_proposals, Some(0));
    assert_eq!(counts.filtered_proposals, Some(0));
    let wire = relay.state.seen.lock().unwrap()[0].clone();
    let chars: usize = wire["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["content"].as_str().unwrap().chars().count())
        .sum();
    assert_eq!(counts.request_chars, chars);
    let safe = serde_json::to_string(&view).unwrap();
    assert!(!safe.contains("private-platform"));
    assert!(!safe.contains("local:legacy"));
    learning::debug::discard(
        &temp.1,
        &batch.draft.id,
        view.execution_node.as_deref().unwrap(),
        view.revision.unwrap(),
        &|| true,
    )
    .unwrap();
    learn(&temp, &config, &binding, &relay, &captured)
        .await
        .unwrap();
    assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
    assert_eq!(
        learning::debug::read(&temp.1, &batch.draft.id)
            .unwrap()
            .availability,
        "not_recorded"
    );
}

#[tokio::test]
async fn invalid_output_is_debuggable_and_no_call_windows_create_no_capture() {
    let (temp, config, binding) = setup_bili();
    let captured = window("testgame 今天的说法只适用于周末。", "invalid-output");
    let relay = Relay::start(vec![json!({"invalid":true})]).await;
    assert!(learn(&temp, &config, &binding, &relay, &captured)
        .await
        .is_err());
    let batch = learning::batches(&temp.1, 20).unwrap().remove(0);
    let view = learning::debug::read(&temp.1, &batch.draft.id).unwrap();
    assert_eq!(view.outcome.as_deref(), Some("error"));
    assert_eq!(view.counts.unwrap().raw_proposals, None);
    assert!(!view.rows.is_empty());
    let (empty, config, binding) = setup_bili();
    let mut captured = window("testgame ignored", "ignored");
    for line in &mut captured.log {
        line.operational = true;
    }
    let unused = Relay::start(Vec::new()).await;
    learn(&empty, &config, &binding, &unused, &captured)
        .await
        .unwrap();
    assert!(unused.state.seen.lock().unwrap().is_empty());
    assert!(learning::batches(&empty.1, 20).unwrap().is_empty());
    let count: usize = knowledge::open(&empty.1)
        .unwrap()
        .query_row("SELECT COUNT(*) FROM learning_debug", [], |row| row.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn explicit_discard_while_actual_http_waits_cannot_be_undone_by_completion() {
    let (temp, config, binding) = setup_bili();
    let captured = window("testgame 今天只限周末，平日不适用。", "held-discard");
    let relay = Relay::start(vec![json!({"changes":[],"public_claims":[],"search":null})]).await;
    let (release, paused) = tokio::sync::oneshot::channel();
    *relay.state.paused.lock().unwrap() = Some(paused);
    let observe = async {
        tokio::time::timeout(Duration::from_secs(5), async {
            while relay.state.seen.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let id: String = knowledge::open(&temp.1)
            .unwrap()
            .query_row("SELECT id FROM learning_debug", [], |row| row.get(0))
            .unwrap();
        let view = learning::debug::read(&temp.1, &id).unwrap();
        assert_eq!(view.outcome.as_deref(), Some("extracting"));
        assert!(!view.rows.is_empty());
        learning::debug::discard(
            &temp.1,
            &id,
            view.execution_node.as_deref().unwrap(),
            view.revision.unwrap(),
            &|| true,
        )
        .unwrap();
        release.send(()).unwrap();
        id
    };
    let (result, id) = tokio::join!(learn(&temp, &config, &binding, &relay, &captured), observe);
    result.unwrap();
    assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
    assert_eq!(
        learning::debug::read(&temp.1, &id).unwrap().availability,
        "not_recorded"
    );
    let batch = learning::batch(&temp.1, &id).unwrap();
    assert!(batch.complete());
    assert_eq!(batch.usage.model_attempts, 1);
    assert!(batch.usage.processed > 0);
}

#[tokio::test]
async fn diagnostic_insert_failure_does_not_abort_or_rebuy_learning() {
    let (temp, config, binding) = setup_bili();
    knowledge::open(&temp.1)
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER reject_debug BEFORE INSERT ON learning_debug
         BEGIN SELECT RAISE(FAIL,'synthetic diagnostic failure'); END;",
        )
        .unwrap();
    let captured = window("testgame 原始限定仍然保留。", "debug-write-failure");
    let relay = Relay::start(vec![json!({"changes":[],"public_claims":[],"search":null})]).await;
    learn(&temp, &config, &binding, &relay, &captured)
        .await
        .unwrap();
    let batch = learning::batches(&temp.1, 20).unwrap().remove(0);
    assert!(batch.complete());
    assert_eq!(batch.usage.model_attempts, 1);
    assert!(batch.usage.processed > 0);
    assert_eq!(
        learning::debug::read(&temp.1, &batch.draft.id)
            .unwrap()
            .availability,
        "not_recorded"
    );
    learn(&temp, &config, &binding, &relay, &captured)
        .await
        .unwrap();
    assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn successful_filtered_proposals_report_observed_raw_and_accepted_counts() {
    let (temp, config, binding) = setup_bili();
    let captured = window("testgame 武器曾经45", "proposal-counts");
    let mut output = response("testgame 过去45", None, "testgame 武器曾经45");
    output["changes"] = json!([change("testgame 过去45", None)]);
    let relay = Relay::start(vec![output]).await;
    learn(&temp, &config, &binding, &relay, &captured)
        .await
        .unwrap();
    assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
    let batch = learning::batches(&temp.1, 20).unwrap().remove(0);
    assert_eq!(batch.draft.candidates.len(), 1);
    let view = learning::debug::read(&temp.1, &batch.draft.id).unwrap();
    assert_eq!(view.outcome.as_deref(), Some("succeeded"));
    let counts = view.counts.unwrap();
    assert_eq!(counts.raw_proposals, Some(2));
    assert_eq!(counts.accepted_proposals, Some(1));
    assert_eq!(counts.filtered_proposals, Some(1));
}

#[tokio::test]
async fn selected_model_text_matches_real_wire_when_retained_text_was_normalized() {
    for text in [
        format!("testgame {}", "原".repeat(410)),
        "testgame 完整限定\u{0001}只在周末\t平日不适用".into(),
    ] {
        let (temp, config, binding) = setup_bili();
        let mut captured = window(&text, "normalized-excerpt");
        captured.log.truncate(1);
        captured.received = 1;
        captured.captured = 1;
        captured.cursor = captured.log[0].msg_id.clone();
        if text.chars().count() > 400 {
            assert_eq!(captured.log[0].text.chars().count(), 401);
            assert!(captured.log[0].text.ends_with('…'));
        }
        let relay =
            Relay::start(vec![json!({"changes":[],"public_claims":[],"search":null})]).await;
        learn(&temp, &config, &binding, &relay, &captured)
            .await
            .unwrap();
        let batch = learning::batches(&temp.1, 20).unwrap().remove(0);
        let view = learning::debug::read(&temp.1, &batch.draft.id).unwrap();
        assert_eq!(view.availability, "available");
        assert_eq!(view.rows.len(), 1);
        let row = &view.rows[0];
        assert!(row.selected);
        assert_eq!(row.text, captured.log[0].text);
        let wire = relay.state.seen.lock().unwrap()[0].clone();
        let payload: Value =
            serde_json::from_str(wire["messages"][1]["content"].as_str().unwrap()).unwrap();
        let actual = payload["evidence"][0]["text"].as_str().unwrap();
        assert_eq!(row.model_text.as_deref(), Some(actual));
        assert_ne!(row.text, actual);
        assert!(!actual.chars().any(char::is_control));
        assert!(actual.chars().count() <= 400);
    }
}
