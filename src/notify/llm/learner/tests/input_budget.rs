use super::*;

fn wire_chars(request: &Value) -> usize {
    request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["content"].as_str().unwrap().chars().count())
        .sum()
}

fn review_response() -> Value {
    json!({"reviews":[
        {"id":"claim0","decision":"accept","web_ids":[]},
        {"id":"claim1","decision":"accept","web_ids":[]}
    ],"external_claims":[]})
}

fn public_response(span: &str) -> Value {
    let mut proposal = response(
        "testgame 当前公开版本仅限周末活动，平日不适用。",
        None,
        span,
    );
    let mut second = proposal["public_claims"][0].clone();
    second["change"]["predicate"] = "event_schedule".into();
    second["change"]["text"] = "testgame 周末活动依照当前版本运行，平日规则保持原样。".into();
    proposal["public_claims"]
        .as_array_mut()
        .unwrap()
        .push(second);
    proposal
}

fn conversation(seed: &str) -> memory::ConsolidationWindow {
    let mut captured = window("", seed);
    for (index, line) in captured.log.iter_mut().enumerate() {
        line.text = format!("testgame 第{index}条公开版本规则：周末活动采用当前版本，平日不适用。");
    }
    captured
}

#[tokio::test]
async fn larger_extraction_reaches_http_with_more_whole_source_rows() {
    let (temp, config, binding) = setup();
    let captured = conversation("larger-input");
    let relay = Relay::start(vec![json!({"changes":[],"public_claims":[],"search":null})]).await;
    learn_fixture(&temp, &config, &binding, &relay, &captured, None)
        .await
        .unwrap();
    let wire = {
        let seen = relay.state.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        seen[0].clone()
    };
    let chars = wire_chars(&wire);
    assert!(
        chars > 2400,
        "larger extraction used only {chars} characters"
    );
    assert!(chars <= 4000);
    let payload: Value =
        serde_json::from_str(wire["messages"][1]["content"].as_str().unwrap()).unwrap();
    let mut baseline = prepare_fixture(&temp, &config, &binding, &captured).await;
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    extract::fit(&mut baseline, &options, 2400);
    assert!(payload["evidence"].as_array().unwrap().len() > baseline.evidence.len());
    for evidence in payload["evidence"].as_array().unwrap() {
        assert!(captured
            .log
            .iter()
            .any(|line| line.text == evidence["text"].as_str().unwrap()));
    }
    eprintln!(
        "INPUT_BUDGET extraction={chars} rows={} baseline2400_rows={}",
        payload["evidence"].as_array().unwrap().len(),
        baseline.evidence.len()
    );
}

#[tokio::test]
async fn full_extraction_fallback_preserves_exact_claims_for_public_review() {
    let (temp, config, binding) = setup();
    let captured = conversation("fallback-input");
    let span = captured.log.last().unwrap().text.as_str();
    let relay = Relay::start_with_failures(vec![public_response(span), review_response()], 1).await;
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let http = complete::client();
    let routes = relay.routes_with_fallbacks(2);
    let request = || Request {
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
    run(request()).await.unwrap();
    run(request()).await.unwrap();
    let seen = relay.state.seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0]["messages"], seen[1]["messages"]);
    assert!(wire_chars(&seen[0]) > 2400);
    assert!(wire_chars(&seen[0]) <= 4000);
    let reviewed: Value =
        serde_json::from_str(seen[2]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(reviewed["claims"].as_array().unwrap().len(), 2);
    assert!(reviewed["claims"]
        .as_array()
        .unwrap()
        .iter()
        .all(|claim| claim["support"] == span));
    assert!(wire_chars(&seen[2]) <= 4000);
    assert!(seen.iter().map(wire_chars).sum::<usize>() <= 12000);
    assert_eq!(
        learning::recall(
            &temp.1,
            "testgame",
            &learning::Audience::Global,
            crate::storage::now(),
            8
        )
        .unwrap()
        .len(),
        2
    );
    assert_eq!(
        learning::batches(&temp.1, 20)
            .unwrap()
            .iter()
            .map(|batch| batch.usage.model_attempts)
            .sum::<u32>(),
        3
    );
    eprintln!(
        "INPUT_BUDGET fallback_wire={:?} total={}",
        seen.iter().map(wire_chars).collect::<Vec<_>>(),
        seen.iter().map(wire_chars).sum::<usize>()
    );
}

#[tokio::test]
async fn frozen_local_fallback_recovery_reserves_spend_and_runs_one_review() {
    let (temp, config, binding) = setup();
    let captured = conversation("recovered-fallback");
    let proposal = public_response(captured.log.last().unwrap().text.as_str());
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    let relay = Relay::start(vec![review_response()]).await;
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
    let id = batch_id(&request, &held.guard);
    let parsed = extract::parse(&proposal.to_string(), &prepared, &options, &id).unwrap();
    let draft = learning::BatchDraft {
        id: id.clone(),
        usage_batch_id: Some(id.clone()),
        captured_at: captured.now,
        guard: held.guard.clone(),
        cursor: captured.captured,
        evidence: parsed.evidence,
        candidates: parsed.candidates,
        usage: learning::Usage {
            model_attempts: 2,
            received: captured.received as u32,
            retained: captured.log.len() as u32,
            processed: prepared.evidence.len() as u32,
            ..Default::default()
        },
    };
    learning::reserve_attempt(
        &temp.1,
        &held.guard,
        &config.learning,
        learning::AttemptKind::Batch,
        crate::storage::now(),
    )
    .unwrap();
    for _attempt in 0..2 {
        learning::reserve_attempt(
            &temp.1,
            &held.guard,
            &config.learning,
            learning::AttemptKind::Model,
            crate::storage::now(),
        )
        .unwrap();
    }
    learning::freeze(&temp.1, draft).unwrap();
    let outcome = run(request).await;
    outcome.unwrap();
    let seen = relay.state.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(seen[0]["messages"][1]["content"]
        .as_str()
        .unwrap()
        .contains("testgame 当前公开版本"));
    assert!(wire_chars(&seen[0]) <= REVIEW_INPUT_CHARACTER_LIMIT as usize);
    let batch = learning::batch(&temp.1, &id).unwrap();
    assert_eq!(batch.usage.model_attempts, 3);
    assert!(batch.usage_complete);
    assert_eq!(
        learning::recall(
            &temp.1,
            "testgame",
            &learning::Audience::Global,
            crate::storage::now(),
            8
        )
        .unwrap()
        .len(),
        2
    );
}

#[tokio::test]
async fn input_and_attempt_limits_refuse_before_http_without_debiting_quota() {
    let (temp, config, binding) = setup();
    let captured = conversation("admission-boundaries");
    let relay = Relay::start(vec![json!({}), json!({})]).await;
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
        binding,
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
    let boundary = vec![Message::user(
        "文".repeat(MODEL_INPUT_CHARACTER_LIMIT as usize),
    )];
    let too_large = vec![Message::user(
        "文".repeat(MODEL_INPUT_CHARACTER_LIMIT as usize + 1),
    )];
    assert!(model(
        &held,
        &http,
        &routes,
        &too_large,
        false,
        crate::ai_usage::Stage::LocalExtract
    )
    .await
    .is_err());
    assert_eq!(held.attempts.load(Ordering::Relaxed), 0);
    assert_eq!(held.input_chars.load(Ordering::Relaxed), 0);
    held.input_chars.store(
        WINDOW_INPUT_CHARACTER_LIMIT - MODEL_INPUT_CHARACTER_LIMIT,
        Ordering::Relaxed,
    );
    assert!(model(
        &held,
        &http,
        &routes,
        &boundary,
        false,
        crate::ai_usage::Stage::LocalExtract
    )
    .await
    .is_ok());
    assert_eq!(
        held.input_chars.load(Ordering::Relaxed),
        WINDOW_INPUT_CHARACTER_LIMIT
    );
    let tiny = vec![Message::user("文")];
    assert!(model(
        &held,
        &http,
        &routes,
        &tiny,
        true,
        crate::ai_usage::Stage::ExternalReconcile
    )
    .await
    .is_err());
    assert_eq!(held.attempts.load(Ordering::Relaxed), 1);
    held.input_chars.store(0, Ordering::Relaxed);
    held.attempts.store(MAX_MODEL_ATTEMPTS, Ordering::Relaxed);
    assert!(model(
        &held,
        &http,
        &routes,
        &tiny,
        true,
        crate::ai_usage::Stage::ExternalReconcile
    )
    .await
    .is_err());
    assert_eq!(held.input_chars.load(Ordering::Relaxed), 0);
    assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
    assert_eq!(recovered_input_characters(1), MODEL_INPUT_CHARACTER_LIMIT);
    assert_eq!(
        recovered_input_characters(2),
        2 * MODEL_INPUT_CHARACTER_LIMIT
    );
    assert_eq!(
        recovered_input_characters(u32::MAX),
        WINDOW_INPUT_CHARACTER_LIMIT
    );
}

#[tokio::test]
async fn review_reserve_keeps_complete_claim_support_and_web_payload() {
    let (temp, config, binding) = setup();
    let captured = conversation("review-payload-sizing");
    let relay = Relay::start(vec![
        public_response(captured.log.last().unwrap().text.as_str()),
        json!("invalid review"),
    ])
    .await;
    learn_fixture(&temp, &config, &binding, &relay, &captured, None)
        .await
        .unwrap();
    let batch = learning::batches(&temp.1, 20)
        .unwrap()
        .into_iter()
        .find(|batch| !batch.draft.candidates.is_empty())
        .unwrap();
    let claims = review::claims(&temp.1, &batch).unwrap();
    assert_eq!(claims.len(), 2);
    let gap = extract::Query {
        topic: "testgame".into(),
        purpose: "version".into(),
        page: false,
        predicate: "published_version".into(),
        context: "当前公开版本与周末活动规则".into(),
        novelty: extract::Novelty::New,
        compared: Vec::new(),
    };
    let web = vec![learning::Evidence {
        id: "web0".into(),
        source: learning::Source::Web {
            url: "https://example.org/testgame/version".into(),
            query: "testgame 版本 机制".into(),
            provider: "synthetic".into(),
            page: false,
        },
        audience: learning::Audience::Global,
        public_topic: true,
        observed_at: captured.now,
        occurred_at: None,
        excerpt: format!(
            "testgame 当前版本规则：{}",
            "周末活动依照当前发布版本，平日采用基础规则；更新后需要复核适用日期。".repeat(12)
        ),
    }];
    let original = review::messages(&claims, &web, Some(&gap));
    let chars = extract::message_chars(&original);
    assert!(chars > 1600, "review sizing used only {chars} characters");
    assert!(chars <= REVIEW_INPUT_CHARACTER_LIMIT as usize);
    let mut fitted_claims = claims;
    let mut fitted_web = web;
    review::fit(
        &mut fitted_claims,
        &mut fitted_web,
        REVIEW_INPUT_CHARACTER_LIMIT as usize,
        Some(&gap),
    );
    let fitted = review::messages(&fitted_claims, &fitted_web, Some(&gap));
    assert_eq!(fitted[0].content, original[0].content);
    assert_eq!(fitted[1].content, original[1].content);
    let reduced_budget = chars - 1;
    review::fit(
        &mut fitted_claims,
        &mut fitted_web,
        reduced_budget,
        Some(&gap),
    );
    assert!(fitted_web.is_empty());
    assert_eq!(fitted_claims.len(), 2);
    eprintln!("INPUT_BUDGET review_claims2_web1={chars} reserve={REVIEW_INPUT_CHARACTER_LIMIT}");
}
