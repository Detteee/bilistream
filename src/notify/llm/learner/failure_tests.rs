use super::*;
use crate::notify::assistant_error::Error;
use storage::{FailureReason, Outcome};

fn record(store: &Store, id: &str) -> (String, String, String) {
    knowledge::open(store)
        .unwrap()
        .query_row(
            "SELECT meta_json,digest,body FROM learning_runs WHERE id=?1",
            [format!("learning_run_{id}")],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap()
}

fn admit(
    store: &Store,
    config: &crate::notify::config::LlmConfig,
    binding: &memory_binding::MemoryBinding,
    seed: &str,
) -> storage::Run {
    let origin = memory_binding::origin_for_scope(store, binding.source_scope).unwrap();
    storage::begin(
        store,
        run_draft(binding, origin, seed),
        &config.learning,
        &|| true,
    )
    .unwrap()
}

#[test]
fn fixed_failure_reasons_persist_without_free_text_or_replayed_spend() {
    for code in [
        "cancelled",
        "binding_changed",
        "already_consumed",
        "timeout",
        "revoked",
        "input_budget",
        "response_size",
        "response_json",
        "store",
        "capacity",
        "commit",
        "model",
        "source_capacity",
        "unrecognized https://example.invalid/?key=fixture-secret",
    ] {
        let (temp, config, binding) = setup("learning-failure-code");
        let run = admit(&temp.1, &config, &binding, "reason");
        storage::attempt(
            &temp.1,
            &run.id,
            storage::AttemptKind::Model,
            &config.learning,
            &|| true,
        )
        .unwrap();
        let reason = FailureReason::from_code(code);
        storage::abandon(&temp.1, &run.id, Outcome::Failed, Some(reason), &|| true).unwrap();
        let saved = storage::get_in(&knowledge::open(&temp.1).unwrap(), &run.id)
            .unwrap()
            .unwrap();
        assert_eq!(saved.failure_reason, Some(reason));
        assert_eq!(saved.outcome, Outcome::Failed);
        assert_eq!(saved.model_attempts, 1);
        assert_eq!(
            (
                saved.reserved_slots,
                saved.reserved_bytes,
                saved.reserved_source_bytes
            ),
            (0, 0, 0)
        );
        assert!(saved.diagnostics.is_none());
        let expected = if code.starts_with("unrecognized") {
            "other"
        } else {
            code
        };
        let serialized = serde_json::to_value(&saved).unwrap();
        assert_eq!(serialized["failure_reason"], expected);
        assert!(!serialized.to_string().contains("fixture-secret"));
        assert!(!serialized.to_string().contains("https://"));
        let original = record(&temp.1, &run.id);
        storage::abandon(
            &temp.1,
            &run.id,
            Outcome::Failed,
            Some(FailureReason::Commit),
            &|| true,
        )
        .unwrap();
        assert_eq!(
            admit(&temp.1, &config, &binding, "reason").failure_reason,
            Some(reason)
        );
        assert_eq!(record(&temp.1, &run.id), original);
    }
    for forbidden in ["parse", "shape", "doc_authority", "fixture-secret"] {
        assert!(serde_json::from_value::<FailureReason>(json!(forbidden)).is_err());
    }
}

#[test]
fn failure_reasons_replicate_exactly_and_terminal_records_cannot_be_rewritten() {
    for reason in [None, Some(FailureReason::Timeout)] {
        let (source, config, binding) = setup("learning-failure-source");
        let run = admit(&source.1, &config, &binding, "copy");
        storage::attempt(
            &source.1,
            &run.id,
            storage::AttemptKind::Model,
            &config.learning,
            &|| true,
        )
        .unwrap();
        storage::abandon(&source.1, &run.id, Outcome::Failed, reason, &|| true).unwrap();
        let original = record(&source.1, &run.id);
        assert_eq!(original.2.contains("failure_reason"), reason.is_some());
        let (replica, _, _) = setup("learning-failure-replica");
        let mut conn = knowledge::open(&replica.1).unwrap();
        let meta: knowledge::DocMeta = serde_json::from_str(&original.0).unwrap();
        let tx = conn.transaction().unwrap();
        storage::restore_in(&tx, &meta, &original.2, &original.1).unwrap();
        storage::restore_in(&tx, &meta, &original.2, &original.1).unwrap();
        storage::validate_inventory_in(&tx).unwrap();
        tx.commit().unwrap();
        assert_eq!(record(&replica.1, &run.id), original);
        assert_eq!(
            storage::catalogue(&replica.1, &Default::default())
                .unwrap()
                .items[0]
                .failure_reason,
            reason
        );
        for replacement in [
            json!("model"),
            json!(null),
            json!("timeout"),
            json!("provider-secret"),
        ] {
            if replacement == json!(reason) {
                continue;
            }
            let mut changed: Value = serde_json::from_str(&original.2).unwrap();
            changed["value"]["failure_reason"] = replacement;
            changed["value"]["revision"] = json!(meta.revision + 1);
            let body = changed.to_string();
            let mut altered = meta.clone();
            altered.revision += 1;
            altered.bytes = body.len() as u64;
            let digest = knowledge::replication::document_digest(
                &serde_json::to_string(&altered).unwrap(),
                &body,
            );
            let tx = conn.transaction().unwrap();
            assert!(storage::restore_in(&tx, &altered, &body, &digest).is_err());
        }
        assert_eq!(record(&replica.1, &run.id), original);
    }
}

#[test]
fn failed_accounting_writes_leave_unknown_and_zero_attempt_readmission_clears_the_reason() {
    let (temp, config, binding) = setup("learning-failure-write-guard");
    let run = admit(&temp.1, &config, &binding, "guard");
    let before = record(&temp.1, &run.id);
    assert!(matches!(
        storage::abandon(
            &temp.1,
            &run.id,
            Outcome::Failed,
            Some(FailureReason::Cancelled),
            &|| false
        ),
        Err(Error::Revoked)
    ));
    assert_eq!(record(&temp.1, &run.id), before);
    storage::abandon(
        &temp.1,
        &run.id,
        Outcome::Failed,
        Some(FailureReason::InputBudget),
        &|| true,
    )
    .unwrap();
    let fresh = admit(&temp.1, &config, &binding, "guard");
    assert_eq!(fresh.outcome, Outcome::Running);
    assert_eq!(fresh.failure_reason, None);
    assert_eq!(fresh.model_attempts, 0);
    assert!(fresh.revision > run.revision);
    assert!(storage::abandon(
        &temp.1,
        &run.id,
        Outcome::Empty,
        Some(FailureReason::Model),
        &|| true
    )
    .is_err());
    assert_eq!(
        storage::get_in(&knowledge::open(&temp.1).unwrap(), &run.id)
            .unwrap()
            .unwrap()
            .outcome,
        Outcome::Running
    );
}

#[test]
fn expired_running_reservations_record_timeout_without_new_model_attempts() {
    let (temp, config, binding) = setup("learning-failure-expired");
    let origin = memory_binding::origin_for_scope(&temp.1, binding.source_scope).unwrap();
    let mut draft = run_draft(&binding, origin, "expired");
    draft.started_at = crate::storage::now() - storage::RUN_SECONDS - 1;
    let old = storage::begin(&temp.1, draft, &config.learning, &|| true).unwrap();
    admit(&temp.1, &config, &binding, "next");
    let expired = storage::get_in(&knowledge::open(&temp.1).unwrap(), &old.id)
        .unwrap()
        .unwrap();
    assert_eq!(expired.outcome, Outcome::Failed);
    assert_eq!(expired.failure_reason, Some(FailureReason::Timeout));
    assert_eq!(expired.model_attempts, 0);
    assert_eq!(expired.reserved_bytes, 0);
}

#[tokio::test]
async fn execution_errors_timeout_and_cancellation_record_only_typed_causes() {
    crate::install_crypto_provider();
    for code in [
        "model",
        "response_json",
        "response_size",
        "input_budget",
        "timeout",
        "cancelled",
        "revoked",
        "cancelled_unwritable",
        "shape",
    ] {
        let (temp, config, binding) = setup(&format!("learning-failure-runtime-{code}"));
        let admitted = admit(&temp.1, &config, &binding, "runtime");
        let publication = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let accounting = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let abandoned = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let seen = Arc::new(AtomicUsize::new(0));
        let entered = Arc::new(tokio::sync::Notify::new());
        let (observed, signal, authorized, blocked) = (
            Arc::clone(&seen),
            Arc::clone(&entered),
            Arc::clone(&publication),
            Arc::clone(&release),
        );
        let app = axum::Router::new().route("/chat/completions", axum::routing::post(move || {
            let (observed, signal, authorized, blocked) = (Arc::clone(&observed), Arc::clone(&signal), Arc::clone(&authorized), Arc::clone(&blocked));
            async move {
                observed.fetch_add(1, Ordering::SeqCst);
                signal.notify_one();
                if matches!(code, "timeout" | "cancelled" | "cancelled_unwritable") {
                    blocked.notified().await;
                }
                if code == "revoked" {
                    authorized.store(false, Ordering::SeqCst);
                }
                let content = match code {
                    "response_json" => "invalid_json fixture-model-body".to_string(),
                    "response_size" => "x".repeat(128 * 1024),
                    "shape" => json!({"proposals":[{}],"lookup":null}).to_string(),
                    _ => json!({"proposals":[],"lookup":null}).to_string(),
                };
                let status = if code == "model" { axum::http::StatusCode::BAD_REQUEST } else { axum::http::StatusCode::OK };
                (status, axum::Json(json!({"choices":[{"message":{"role":"assistant","content":content},"finish_reason":"stop"}]})))
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let routes = vec![Route::new(
            &Provider::default(),
            super::super::super::LlmProvider::new("test", &base, "fixture-secret"),
            LlmModel {
                id: "test_model".into(),
                ..Default::default()
            },
        )];
        let source = window(
            &temp.1,
            &binding,
            vec![line(0, "测试活动周六举办，雨天延期")],
        );
        let request = Request {
            store: Arc::clone(&temp.1),
            http: &complete::client(),
            routes: &routes,
            search: None,
            config: &config,
            knowledge: knowledge::SourcePlan::of(&config),
            binding: binding.clone(),
            current: Arc::new(|| true),
            publication_current: {
                let current = Arc::clone(&publication);
                Arc::new(move || current.load(Ordering::SeqCst))
            },
            accounting_current: {
                let current = Arc::clone(&accounting);
                let entered = Arc::clone(&abandoned);
                Arc::new(move || {
                    entered.notify_one();
                    current.load(Ordering::SeqCst)
                })
            },
            window: &source,
        };
        let session = Session {
            store: Arc::clone(&temp.1),
            binding,
            origin: admitted.origin.clone(),
            generation: admitted.generation,
            epoch: admitted.epoch,
            current: Arc::clone(&request.current),
            publication_current: Arc::clone(&request.publication_current),
            accounting_current: Arc::clone(&request.accounting_current),
            identities: Arc::new(identities::Snapshot::read(&temp.1).unwrap()),
            knowledge: request.knowledge.clone(),
            limits: config.learning.clone(),
            run_id: admitted.id.clone(),
            consumed: Arc::clone(&source.consumed),
            deadline: tokio::time::Instant::now() + Duration::from_secs(5),
        };
        let mut material = extract::prepare(&request, &session, 8).unwrap();
        if code == "input_budget" {
            material.lines[0].text = "x".repeat(extract::REQUEST_CHARS * 2);
        }
        let mut session = session;
        if code == "timeout" {
            session.deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        }
        if matches!(code, "cancelled" | "cancelled_unwritable") {
            let mut future = Box::pin(run_flight(&request, &session, material));
            tokio::select! {
                result = &mut future => panic!("cancel fixture ended early: {result:?}"),
                _ = entered.notified() => {},
                _ = tokio::time::sleep(Duration::from_secs(3)) => panic!("request not dispatched"),
            }
            if code == "cancelled_unwritable" {
                accounting.store(false, Ordering::SeqCst);
            }
            drop(future);
            tokio::time::timeout(Duration::from_secs(2), abandoned.notified())
                .await
                .unwrap();
            let store = Arc::clone(&temp.1);
            tokio::task::spawn_blocking(move || {
                knowledge::replication::edit_accounting_with(&store, |_| Ok::<_, Error>(()))
            })
            .await
            .unwrap()
            .unwrap();
        } else {
            let result = run_flight(&request, &session, material).await;
            if code == "shape" {
                assert!(result.is_ok());
            } else {
                assert!(result.is_err(), "{code}");
            }
        }
        let saved = storage::catalogue(&temp.1, &Default::default())
            .unwrap()
            .items
            .remove(0);
        let expected_outcome = match code {
            "shape" => Outcome::Empty,
            "revoked" => Outcome::Revoked,
            "cancelled_unwritable" => Outcome::Running,
            _ => Outcome::Failed,
        };
        assert_eq!(saved.outcome, expected_outcome, "{code}");
        if matches!(code, "shape" | "cancelled_unwritable") {
            assert_eq!(saved.failure_reason, None);
        } else {
            assert_eq!(
                saved.failure_reason,
                Some(FailureReason::from_code(code)),
                "{code}"
            );
        }
        if code == "shape" {
            assert_eq!(
                saved.diagnostics.unwrap().rejected,
                [(diagnostics::Rejection::Shape, 1)].into()
            );
        } else {
            assert!(saved.diagnostics.is_none());
        }
        assert_eq!(saved.model_attempts, u32::from(code != "input_budget"));
        assert_eq!(
            seen.load(Ordering::SeqCst),
            usize::from(code != "input_budget")
        );
        assert!(!record(&temp.1, &admitted.id).2.contains("fixture-secret"));
        assert!(!record(&temp.1, &admitted.id)
            .2
            .contains("fixture-model-body"));
        assert!(learned::catalogue(&temp.1, &Default::default())
            .unwrap()
            .items
            .is_empty());
        release.notify_waiters();
        server.abort();
        let _ = server.await;
    }
}
