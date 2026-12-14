use super::super::diagnostics::{Diagnostics, LookupOutcome, Rejection, StorageSkip};
use super::*;

fn admitted_run(
    store: &Store,
    config: &crate::notify::config::LlmConfig,
    binding: &memory_binding::MemoryBinding,
    seed: &str,
) -> storage::Run {
    let origin = memory_binding::origin_for_scope(store, binding.source_scope).unwrap();
    let mut draft = run_draft(binding, origin, seed);
    draft.reserved_source_bytes = learned::source_record::MAX_WINDOW_BYTES;
    let run = storage::begin(store, draft, &config.learning, &|| true).unwrap();
    storage::attempt(
        store,
        &run.id,
        storage::AttemptKind::Model,
        &config.learning,
        &|| true,
    )
    .unwrap();
    run
}

fn fact(run: &storage::Run, statement: &str, message: &str) -> learned::Proposal {
    learned::Proposal {
        source_window: None,
        content: learned::Content::Fact {
            subject: "测试活动".into(),
            statement: statement.into(),
            qualifiers: vec![],
            retrieval_phrases: vec![],
            source_record: None,
        },
        audience: run.audience.clone(),
        evidence: vec![learned::Evidence {
            source: learned::Source::Message {
                origin: run.origin.clone(),
                domain: run.domain.clone(),
                generation: run.generation,
                link_generation: run.link_generation,
                message_id: message.into(),
                reply_to: None,
            },
            audience: run.audience.clone(),
            observed_at: run.started_at - 1,
            excerpt: statement.into(),
            context: None,
        }],
        replaces: None,
        expires_at: None,
    }
    .with_synthetic_source(run.epoch)
}

fn all_valid(count: u8) -> Diagnostics {
    Diagnostics {
        candidates: count,
        validated: count,
        ..Default::default()
    }
}

fn term(run: &storage::Run, index: usize) -> learned::Proposal {
    learned::Proposal {
        source_window: None,
        content: learned::Content::Term {
            term: format!("容量术语{index}"),
            aliases: vec![],
            meaning: "明确的容量竞态测试定义".into(),
            context: "测试".into(),
        },
        audience: Audience::Global,
        evidence: vec![learned::Evidence {
            source: learned::Source::Web {
                url: "https://example.org/capacity".into(),
                provider: "test_provider".into(),
            },
            audience: Audience::Global,
            observed_at: run.started_at,
            excerpt: "明确的容量竞态测试定义".into(),
            context: None,
        }],
        replaces: None,
        expires_at: None,
    }
}

fn stored_record(store: &Store, id: &str) -> (String, String, String) {
    knowledge::open(store)
        .unwrap()
        .query_row(
            "SELECT meta_json,digest,body FROM learning_runs WHERE id=?1",
            [format!("learning_run_{id}")],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

#[test]
fn writeback_requires_both_source_window_and_doc_authority() {
    let documents = [
        "StarPair（ほしぐみ）在二创检索中对应 南星 与星野れい（星野玲，Hoshino Rei，ほしのれい，Rei，星灯／夜星灯）。",
        "MoonPair（つきぐみ）指 南星 与青葉みな（青叶美奈，Aoba Mina）。",
    ];
    for (index, (quote, invalid_window, rejection)) in [
        ("星灯是星野れい", false, None),
        ("星灯是青葉みな", false, Some(Rejection::DocAuthority)),
        ("星灯是青叶美奈", false, Some(Rejection::DocAuthority)),
        ("星灯是Aoba Mina", false, Some(Rejection::DocAuthority)),
        ("星灯是MoonPair", false, Some(Rejection::DocAuthority)),
        ("星灯是星野れい", true, Some(Rejection::SourceWindowInvalid)),
    ]
    .into_iter()
    .enumerate()
    {
        let (temp, config, binding) = setup(&format!("window-authority-{index}"));
        let run = admitted_run(&temp.1, &config, &binding, "gates");
        let (mut material, _) = extract::authority_fixture(&[(quote, "m0")], &documents, &[]);
        let evidence = fact(&run, quote, "message_0").evidence.remove(0);
        material.lines[0].source = evidence.source;
        material.lines[0].at = evidence.observed_at;
        material.epoch = run.epoch;
        if invalid_window {
            material.lines[0].speaker.clear();
        } else {
            extract::source_window(&material, &run.audience)
                .unwrap()
                .validate()
                .unwrap();
        }
        let mut candidate = proposal(quote);
        candidate["content"]["statement"] = json!(quote);
        let raw = json!({"proposals":[candidate],"lookup":null}).to_string();
        let parsed = extract::parse(&raw, &material, &run.audience, run.started_at).unwrap();
        if let Some(reason) = rejection {
            assert_eq!(parsed.diagnostics.rejected, [(reason, 1)].into());
        }
        let finished = storage::finish(
            &temp.1,
            &run.id,
            &parsed.proposals,
            parsed.diagnostics,
            &|| true,
        )
        .unwrap();
        let expected = usize::from(rejection.is_none());
        assert_eq!(finished.pending_ids.len(), expected);
        let conn = knowledge::open(&temp.1).unwrap();
        assert_eq!(
            storage::get_in(&conn, &run.id)
                .unwrap()
                .unwrap()
                .diagnostics,
            finished.diagnostics
        );
        let page = learned::catalogue(&temp.1, &learned::Query::default()).unwrap();
        assert_eq!(page.items.len(), expected);
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM learned_source_windows", [], |row| row
                .get::<_, usize>(0))
                .unwrap(),
            expected
        );
        if let Some(item) = page.items.first() {
            let review = learned::source_record::review_in(&conn, item).unwrap();
            assert_eq!(review["accept_allowed"], true);
            assert!(review["text"].as_str().unwrap().contains(quote));
        }
    }
}

#[test]
fn writeback_preserves_distinct_sources_and_counts_existing_denied_and_expired() {
    let (temp, config, binding) = setup("learner-diagnostic-skips");
    let run = admitted_run(&temp.1, &config, &binding, "skips");
    let existing = fact(&run, "周六举行", "existing");
    let duplicate = fact(&run, "周六举行", "another_message");
    let denied = fact(&run, "周五举行", "denied");
    let seed = |proposal: &learned::Proposal| {
        knowledge::replication::edit_with_guarded(&temp.1, &|| true, |tx| {
            learned::propose_in(&temp.1, tx, proposal, run.started_at)
        })
        .unwrap()
        .created()
        .unwrap()
    };
    seed(&existing);
    let denied_item = seed(&denied);
    let decision = |item: &learned::Item, action: &str, operation: &str| {
        learned::command(&temp.1, &serde_json::from_value(json!({
            "operation":{"epoch":1,"id":operation},"id":item.id,"expected_revision":item.revision,
            "action":action,"content":null
        })).unwrap(), &|| true).unwrap()
    };
    decision(&denied_item, "reject", "diagnostic_reject");
    let expired = learned::Proposal {
        expires_at: Some(run.started_at),
        ..fact(&run, "周日举行", "expired")
    };
    let fresh = fact(&run, "下周一举行", "fresh");
    let finished = storage::finish(
        &temp.1,
        &run.id,
        &[existing.clone(), duplicate, denied, expired, fresh],
        all_valid(5),
        &|| true,
    )
    .unwrap();
    let diagnostics = finished.diagnostics.as_ref().unwrap();
    assert_eq!(diagnostics.proposed, 2);
    assert_eq!(
        diagnostics.skipped,
        [
            (StorageSkip::Existing, 1),
            (StorageSkip::Denied, 1),
            (StorageSkip::Expired, 1)
        ]
        .into()
    );
    assert_eq!(finished.outcome, storage::Outcome::Proposed);
    let conn = knowledge::open(&temp.1).unwrap();
    let item = learned::item_in(&conn, &finished.pending_ids[0])
        .unwrap()
        .unwrap();
    decision(&item, "accept", "diagnostic_accept");
    let reviewed = storage::get_in(&conn, &run.id).unwrap().unwrap();
    assert_eq!(reviewed.diagnostics, finished.diagnostics);
    assert_eq!(reviewed.accepted_ids, vec![item.id]);
    let second = admitted_run(&temp.1, &config, &binding, "only_duplicate");
    let empty = storage::finish(&temp.1, &second.id, &[existing], all_valid(1), &|| true).unwrap();
    assert_eq!(empty.outcome, storage::Outcome::Empty);
    assert_eq!(
        empty.diagnostics.unwrap().skipped,
        [(StorageSkip::Existing, 1)].into()
    );
}

#[test]
fn cancelled_or_inconsistent_writeback_rolls_back_diagnostics_and_content() {
    let (temp, config, binding) = setup("learner-diagnostic-rollback");
    let run = admitted_run(&temp.1, &config, &binding, "rollback");
    let before = stored_record(&temp.1, &run.id);
    let proposals = [fact(&run, "周六举行", "new")];
    assert!(storage::finish(&temp.1, &run.id, &proposals, all_valid(0), &|| true).is_err());
    assert_eq!(stored_record(&temp.1, &run.id), before);
    let checks = AtomicUsize::new(0);
    let current = || checks.fetch_add(1, Ordering::SeqCst) == 0;
    assert!(storage::finish(&temp.1, &run.id, &proposals, all_valid(1), &current).is_err());
    assert!(checks.load(Ordering::SeqCst) >= 2);
    assert_eq!(stored_record(&temp.1, &run.id), before);
    assert!(learned::catalogue(&temp.1, &Default::default())
        .unwrap()
        .items
        .is_empty());
    storage::abandon(&temp.1, &run.id, storage::Outcome::Revoked, None, &|| true).unwrap();
    let cancelled = storage::get_in(&knowledge::open(&temp.1).unwrap(), &run.id)
        .unwrap()
        .unwrap();
    assert_eq!(cancelled.model_attempts, 1);
    assert_eq!(cancelled.reserved_slots, 0);
    assert!(cancelled.diagnostics.is_none());
    let repeated = storage::begin(
        &temp.1,
        run_draft(&binding, run.origin, "rollback"),
        &config.learning,
        &|| true,
    )
    .unwrap();
    assert_eq!(repeated.outcome, storage::Outcome::Revoked);
    assert_eq!(repeated.model_attempts, 1);
}

#[test]
fn capacity_consumed_during_batch_rolls_back_the_entire_learning_batch() {
    let (temp, config, binding) = setup("learner-capacity-race");
    let seed_run = admitted_run(&temp.1, &config, &binding, "capacity_seed");
    storage::abandon(
        &temp.1,
        &seed_run.id,
        storage::Outcome::Revoked,
        None,
        &|| true,
    )
    .unwrap();
    knowledge::replication::edit_with_guarded(&temp.1, &|| true, |tx| {
        for index in 0..learned::MAX_ITEMS.saturating_sub(1) {
            let proposal = term(&seed_run, index);
            let mut item = learned::propose_in(&temp.1, tx, &proposal, seed_run.started_at)?
                .created()
                .ok_or(crate::notify::assistant_error::Error::Invalid(
                    "historical_fixture",
                ))?;
            item.state = learned::State::Enabled;
            learned::write_historical_fixture_in(tx, &item)?;
        }
        Ok::<(), crate::notify::assistant_error::Error>(())
    })
    .unwrap();

    let run = admitted_run(&temp.1, &config, &binding, "capacity_race");
    knowledge::replication::edit_with_guarded(&temp.1, &|| true, |tx| {
        let proposal = term(&run, learned::MAX_ITEMS);
        let mut item = learned::propose_in(&temp.1, tx, &proposal, run.started_at)?
            .created()
            .ok_or(crate::notify::assistant_error::Error::Invalid(
                "capacity_fixture",
            ))?;
        item.state = learned::State::Enabled;
        learned::write_historical_fixture_in(tx, &item)
    })
    .unwrap();

    let before = stored_record(&temp.1, &run.id);
    let error = storage::finish(
        &temp.1,
        &run.id,
        &[fact(&run, "本轮新事实", "new_evidence")],
        all_valid(1),
        &|| true,
    )
    .unwrap_err();
    assert!(
        matches!(
            error,
            crate::notify::assistant_error::Error::Capacity("learned_items")
        ),
        "{error:?}"
    );
    assert_eq!(stored_record(&temp.1, &run.id), before);
    let conn = knowledge::open(&temp.1).unwrap();
    let queue = learned::review_queue_in(&conn).unwrap();
    assert_eq!(queue.facts + queue.terms + queue.expressions, 0);
    assert_eq!(queue.reserved, 1);
    let run = storage::get_in(&conn, &run.id).unwrap().unwrap();
    assert_eq!(run.outcome, storage::Outcome::Running);
    assert_eq!(run.reserved_slots, 1);
    assert!(run.diagnostics.is_none());
    assert_eq!(
        learned::catalogue(&temp.1, &Default::default())
            .unwrap()
            .total,
        learned::MAX_ITEMS
    );
}

#[test]
fn historical_unknown_and_new_diagnostics_replicate_without_digest_changes() {
    for historical in [true, false] {
        let (temp, config, binding) = setup("learner-diagnostic-original");
        let run = admitted_run(&temp.1, &config, &binding, "replica");
        if historical {
            storage::abandon(&temp.1, &run.id, storage::Outcome::Failed, None, &|| true).unwrap();
        } else {
            storage::finish(&temp.1, &run.id, &[], Diagnostics::default(), &|| true).unwrap();
        }
        let original = stored_record(&temp.1, &run.id);
        assert_eq!(original.2.contains("diagnostics"), !historical);
        let meta: knowledge::DocMeta = serde_json::from_str(&original.0).unwrap();
        let (replica, _, _) = setup("learner-diagnostic-replica");
        let mut conn = knowledge::open(&replica.1).unwrap();
        let tx = conn.transaction().unwrap();
        storage::restore_in(&tx, &meta, &original.2, &original.1).unwrap();
        storage::restore_in(&tx, &meta, &original.2, &original.1).unwrap();
        storage::validate_inventory_in(&tx).unwrap();
        tx.commit().unwrap();
        assert_eq!(stored_record(&replica.1, &run.id), original);
        for revision_delta in [0, 1] {
            let mut changed: Value = serde_json::from_str(&original.2).unwrap();
            changed["value"]["revision"] = json!(meta.revision + revision_delta);
            changed["value"]["diagnostics"] = json!({"candidates":1,"validated":0,"rejected":{"shape":1},"lookup":"not_requested","skipped":{},"proposed":0});
            changed["value"]["outcome"] = json!("empty");
            let body = changed.to_string();
            let mut altered = meta.clone();
            altered.bytes = body.len() as u64;
            altered.revision += revision_delta;
            let digest = knowledge::replication::document_digest(
                &serde_json::to_string(&altered).unwrap(),
                &body,
            );
            let tx = conn.transaction().unwrap();
            assert!(storage::restore_in(&tx, &altered, &body, &digest).is_err());
        }
        assert_eq!(stored_record(&replica.1, &run.id), original);
    }
}

#[test]
fn diagnostic_counts_are_bounded_and_balance_each_stage() {
    let base = json!({"candidates":0,"validated":0,"rejected":{},"lookup":"not_requested","skipped":{},"proposed":0});
    for patch in [
        json!({"candidates":9}),
        json!({"validated":1}),
        json!({"rejected":{"shape":255}}),
        json!({"rejected":{"shape":0}}),
        json!({"skipped":{"duplicate":255}}),
        json!({"proposed":1}),
        json!({"lookup":"proposed"}),
    ] {
        let mut value = base.clone();
        value
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(!serde_json::from_value::<Diagnostics>(value)
            .unwrap()
            .valid());
    }
    for patch in [
        json!({"rejected":{"other":1}}),
        json!({"skipped":{"other":1}}),
        json!({"lookup":"other"}),
        json!({"extra":0}),
    ] {
        let mut value = base.clone();
        value
            .as_object_mut()
            .unwrap()
            .extend(patch.as_object().unwrap().clone());
        assert!(serde_json::from_value::<Diagnostics>(value).is_err());
    }
}

#[test]
#[ignore = "requires private copied current data in an isolated network namespace"]
fn current_data_diagnostics_replicate_and_recover() {
    assert_eq!(
        std::fs::read_to_string("/proc/net/route")
            .unwrap()
            .lines()
            .count(),
        1
    );
    let root =
        std::path::PathBuf::from(std::env::var_os("BILISTREAM_CURRENT_DATA_REHEARSAL").unwrap());
    assert!(root.join("rehearsal-only").is_file());
    let original = root.join("source");
    let store = Store::open(original.join("data"), original.join("key")).unwrap();
    let conn = knowledge::open(&store).unwrap();
    let old = storage::catalogue(
        &store,
        &storage::Query {
            limit: Some(50),
            cursor: None,
        },
    )
    .unwrap();
    assert!(old
        .items
        .iter()
        .all(|run| run.outcome != storage::Outcome::Running));
    let template = old.items.first().unwrap();
    let prior = {
        let mut statement = conn
            .prepare("SELECT id,meta_json,digest,body FROM learning_runs ORDER BY id")
            .unwrap();
        statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    let limits = crate::notify::config::LlmLearning::default();
    let configuration = store.read("config.json").unwrap().unwrap();
    let mut isolated = configuration.value.clone();
    isolated["cluster"]["enabled"] = json!(false);
    store.write("config.json", isolated).unwrap();
    let mut ids = vec![];
    for rejected in [false, true] {
        let seed = format!("isolated_diagnostic_rehearsal_{rejected}");
        let draft = storage::Run {
            id: format!("lr_{}", hash_json(&seed)),
            started_at: crate::storage::now(),
            finished_at: None,
            outcome: storage::Outcome::Running,
            pending_ids: vec![],
            accepted_ids: vec![],
            received: 1,
            admitted: 1,
            dropped: 0,
            model_attempts: 0,
            search_requests: 0,
            page_requests: 0,
            diagnostics: None,
            revision: 1,
            epoch: storage::epoch(&store).unwrap(),
            event_keys: vec![hash_json(&seed)],
            permission_digest: hash_json(&seed),
            reserved_slots: 0,
            reserved_bytes: 0,
            reserved_source_bytes: 0,
            ..template.clone()
        };
        let run = storage::begin(&store, draft, &limits, &|| true).unwrap();
        storage::attempt(
            &store,
            &run.id,
            storage::AttemptKind::Model,
            &limits,
            &|| true,
        )
        .unwrap();
        let diagnostics = if rejected {
            Diagnostics {
                candidates: 1,
                rejected: [(Rejection::Shape, 1)].into(),
                ..Default::default()
            }
        } else {
            Diagnostics::default()
        };
        let finished =
            storage::finish(&store, &run.id, &[], diagnostics.clone(), &|| true).unwrap();
        assert_eq!(finished.diagnostics, Some(diagnostics));
        assert_eq!(finished.outcome, storage::Outcome::Empty);
        ids.push(finished.id);
    }
    store
        .write("config.json", configuration.value.clone())
        .unwrap();
    assert_eq!(
        store.read("config.json").unwrap().unwrap().value,
        configuration.value
    );
    for (id, meta, digest, body) in &prior {
        let current: (String, String, String) = conn
            .query_row(
                "SELECT meta_json,digest,body FROM learning_runs WHERE id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(current, (meta.clone(), digest.clone(), body.clone()));
    }
    drop(conn);
    drop(store);
    crate::notify::current_data_tests::verify_current_data(&root);
    let mut report = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(root.join("diagnostics.json"))
        .unwrap();
    serde_json::to_writer_pretty(&mut report, &json!({
        "synthetic_runs": ids.len(), "ids": ids, "prior_run_count": prior.len(), "prior_runs_unchanged": true,
        "physical_model_calls": 0, "synthetic_accounting_only": true,
        "isolated_standalone_write": true, "original_config_value_restored": true,
    })).unwrap();
}

#[tokio::test]
async fn lookup_diagnostics_distinguish_null_invalid_and_valid_definitions_with_cached_evidence() {
    search::with_isolated_cache(lookup_diagnostics_with_cached_evidence()).await;
}

async fn lookup_diagnostics_with_cached_evidence() {
    crate::install_crypto_provider();
    for (definition, expected) in [
        (Value::Null, LookupOutcome::NoDefinition),
        (
            json!({"meaning":"未引用资料","context":"测试","sources":[8]}),
            LookupOutcome::InvalidDefinition,
        ),
        (
            json!({"meaning":"用于公开测试的术语","context":"测试资料","sources":[0]}),
            LookupOutcome::Proposed,
        ),
    ] {
        let seen = Arc::new(AtomicUsize::new(0));
        let model_seen = Arc::clone(&seen);
        let searches = Arc::new(AtomicUsize::new(0));
        let search_seen = Arc::clone(&searches);
        let app = axum::Router::new()
            .route("/chat/completions", axum::routing::post(move || {
                let seen = Arc::clone(&model_seen);
                let definition = definition.clone();
                async move {
                    let body = if seen.fetch_add(1, Ordering::SeqCst).is_multiple_of(2) {
                        json!({"proposals":[],"lookup":{"term":"公开术语","source_refs":["m0"]}})
                    } else { definition };
                    axum::Json(json!({"choices":[{"message":{"role":"assistant","content":body.to_string()},"finish_reason":"stop"}]}))
                }
            }))
            .route("/search", axum::routing::get(move || {
                let seen = Arc::clone(&search_seen);
                async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    "<rss><channel><item><title>公开术语</title><link>https://example.test/definition</link><description>用于公开测试的术语</description></item></channel></rss>"
                }
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let routes = vec![Route::new(
            &Provider::default(),
            super::super::super::LlmProvider::new("test", &base, "test_key"),
            LlmModel {
                id: "test_model".into(),
                ..Default::default()
            },
        )];
        let search = search::Search::from_candidates(
            vec![search::ReadyProvider {
                id: "fixture_search".into(),
                kind: crate::notify::config::SearchKind::Bing,
                endpoint: format!("{base}/search"),
                key: zeroize::Zeroizing::new(String::new()),
            }],
            2,
        )
        .unwrap();
        for cached in [false, true] {
            let (temp, mut config, binding) = setup("learner-lookup-diagnostic");
            config.learning.search_enabled = true;
            config.learning.public_topics = vec!["公开术语".into()];
            let window = window(
                &temp.1,
                &binding,
                vec![line(0, "公开术语：本次测试活动安排在周六举行。")],
            );
            let http = complete::client();
            run(Request {
                store: Arc::clone(&temp.1),
                http: &http,
                routes: &routes,
                search: Some(search.clone()),
                config: &config,
                knowledge: knowledge::SourcePlan::of(&config),
                binding,
                current: Arc::new(|| true),
                publication_current: Arc::new(|| true),
                accounting_current: Arc::new(|| true),
                window: &window,
            })
            .await
            .unwrap();
            let runs = storage::catalogue(&temp.1, &Default::default()).unwrap();
            let run = &runs.items[0];
            let diagnostics = run.diagnostics.as_ref().unwrap();
            assert_eq!(diagnostics.lookup, expected);
            assert_eq!(
                diagnostics.proposed,
                u8::from(expected == LookupOutcome::Proposed)
            );
            assert_eq!(run.model_attempts, 2);
            assert_eq!(run.search_requests, u32::from(!cached));
            assert_eq!(searches.load(Ordering::SeqCst), 1);
        }
        assert_eq!(seen.load(Ordering::SeqCst), 4);
        server.abort();
        let _ = server.await;
    }
}

#[tokio::test]
async fn empty_runs_preserve_model_rejections_and_lookup_outcomes_without_replay() {
    crate::install_crypto_provider();
    for (label, proposals, lookup, enabled, public, expected, rejected) in [
        (
            "zero",
            json!([]),
            Value::Null,
            false,
            false,
            LookupOutcome::NotRequested,
            0,
        ),
        (
            "rejected",
            json!([{"invalid":true}]),
            Value::Null,
            false,
            false,
            LookupOutcome::NotRequested,
            1,
        ),
        (
            "invalid_lookup",
            json!([]),
            json!({"term":"公开术语","source_refs":["invented"]}),
            true,
            true,
            LookupOutcome::InvalidRequest,
            0,
        ),
        (
            "disabled",
            json!([]),
            json!({"term":"公开术语","source_refs":["m0"]}),
            false,
            true,
            LookupOutcome::Disabled,
            0,
        ),
        (
            "unauthorized",
            json!([]),
            json!({"term":"公开术语","source_refs":["m0"]}),
            true,
            false,
            LookupOutcome::Unauthorized,
            0,
        ),
        (
            "unavailable",
            json!([]),
            json!({"term":"公开术语","source_refs":["m0"]}),
            true,
            true,
            LookupOutcome::Unavailable,
            0,
        ),
    ] {
        let (temp, mut config, binding) = setup("learner-empty-diagnostic");
        config.learning.search_enabled = enabled;
        config.learning.public_topics = if public {
            vec!["公开术语".into()]
        } else {
            vec![]
        };
        let body = json!({"proposals":proposals,"lookup":lookup}).to_string();
        let seen = Arc::new(AtomicUsize::new(0));
        let copy = Arc::clone(&seen);
        let app = axum::Router::new().route("/chat/completions", axum::routing::post(move || {
            let body = body.clone(); let copy = Arc::clone(&copy);
            async move {
                copy.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!({"choices":[{"message":{"role":"assistant","content":body},"finish_reason":"stop"}]}))
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let routes = vec![Route::new(
            &Provider::default(),
            super::super::super::LlmProvider::new("test", &base, "test_key"),
            LlmModel {
                id: "test_model".into(),
                ..Default::default()
            },
        )];
        let window = window(
            &temp.1,
            &binding,
            vec![line(0, "公开术语：本次测试活动安排在周六举行。")],
        );
        let http = complete::client();
        for _ in 0..2 {
            run(Request {
                store: Arc::clone(&temp.1),
                http: &http,
                routes: &routes,
                search: None,
                config: &config,
                knowledge: knowledge::SourcePlan::of(&config),
                binding: binding.clone(),
                current: Arc::new(|| true),
                publication_current: Arc::new(|| true),
                accounting_current: Arc::new(|| true),
                window: &window,
            })
            .await
            .unwrap();
        }
        assert_eq!(seen.load(Ordering::SeqCst), 1, "{label}");
        let runs = storage::catalogue(&temp.1, &Default::default()).unwrap();
        assert_eq!(runs.items.len(), 1);
        let run = &runs.items[0];
        assert_eq!(run.outcome, storage::Outcome::Empty, "{label}");
        let diagnostics = run.diagnostics.as_ref().unwrap();
        assert_eq!(diagnostics.lookup, expected, "{label}");
        assert_eq!(diagnostics.candidates, rejected);
        assert_eq!(
            diagnostics
                .rejected
                .get(&Rejection::Shape)
                .copied()
                .unwrap_or(0),
            rejected
        );
        assert_eq!(run.search_requests, 0);
        assert_eq!(run.reserved_slots, 0);
        server.abort();
        let _ = server.await;
    }
}
