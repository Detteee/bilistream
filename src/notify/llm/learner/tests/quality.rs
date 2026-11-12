use super::*;

fn document(temp: &TestStore, body: String) -> knowledge::DocMeta {
    knowledge::create_document(
        &temp.1,
        knowledge::DocDraft {
            title: "关系资料".into(),
            filename: "relationships.md".into(),
            body,
            scope: knowledge::Scope::all(),
            kind: knowledge::DocKind::Document,
        },
    )
    .unwrap()
}

fn budget_count(temp: &TestStore, kind: &str) -> usize {
    let conn = knowledge::open(&temp.1).unwrap();
    let body: String = conn
        .query_row(
            "SELECT body FROM learning_records WHERE kind='budget'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let value: Value = serde_json::from_str(&body).unwrap();
    value["value"]["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|attempt| attempt["kind"] == kind)
        .count()
}

#[tokio::test]
async fn long_curated_document_reaches_wire_and_covered_has_no_entry_or_search() {
    let (temp, mut config, binding) = setup();
    config.learning.public_topics = vec!["紫宮るな".into()];
    config.learning.search_enabled = true;
    let body = format!("# 关系资料\n\n### 其他人物\n{}\n\n### Shinomiya Runa（紫宮るな）\n所属：VSPO!。\n昵称：Runa-chan。\n\n## 来源说明\n基础资料：第三方资料；未保存逐条原页链接。\n", "其他人物的历史记载。".repeat(1500));
    let meta = document(&temp, body.clone());
    let mut covered = change("紫宮るな所属VSPO!", None);
    covered["topic"] = "紫宮るな".into();
    covered["novelty"] = "covered".into();
    covered["compared"] = json!(["known0"]);
    let relay = Relay::start(vec![
        json!({"changes":[covered],"public_claims":[],"search":null}),
    ])
    .await;
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("紫宮るな属于VSPO!", "curated-covered"),
        Some(relay.search()),
    )
    .await
    .unwrap();
    assert!(learning::list(&temp.1, 100).unwrap().is_empty());
    assert!(relay.state.queries.lock().unwrap().is_empty());
    let seen = relay.state.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let input: Value =
        serde_json::from_str(seen[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert!(input["known"].to_string().contains("VSPO!"));
    assert!(
        input["known"].to_string().contains("未保存逐条原页链接"),
        "{}",
        input["known"]
    );
    assert!(!input["evidence"].to_string().contains("VSPO!。"));
    assert!(
        seen[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["content"].as_str().unwrap().chars().count())
            .sum::<usize>()
            <= extract::INPUT_CHARACTER_LIMIT as usize
    );
    assert_eq!(
        knowledge::get_document(&temp.1, &meta.id).unwrap().body,
        body
    );
    let batch = learning::batches(&temp.1, 20).unwrap().remove(0);
    assert!(batch.results.is_empty());
    assert!(batch.usage.processed > 0);
    assert_eq!(batch.usage.model_attempts, 1);
    let diagnostics = serde_json::to_value(diagnostics::status(&temp.1)).unwrap();
    assert!(diagnostics
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["reason"] == "covered" && row["count"] == 1));
    assert!(!serde_json::to_string(&batch)
        .unwrap()
        .contains("未保存逐条原页链接"));
}

#[tokio::test]
async fn new_qualifier_survives_comparison_and_conflict_remains_candidate() {
    for (novelty, expected) in [
        ("new_qualifier", learning::Status::Observed),
        ("conflict", learning::Status::Candidate),
    ] {
        let (temp, config, binding) = setup();
        document(&temp, "### testgame\n历史版本：2025年武器伤害45。\n".into());
        let mut proposal = change("testgame 2026年武器伤害50", None);
        proposal["context"] = "2026年版本".into();
        proposal["novelty"] = novelty.into();
        proposal["compared"] = json!(["known0"]);
        let relay = Relay::start(vec![
            json!({"changes":[proposal],"public_claims":[],"search":null}),
        ])
        .await;
        learn_fixture(
            &temp,
            &config,
            &binding,
            &relay,
            &window("testgame 2026年伤害50", novelty),
            None,
        )
        .await
        .unwrap();
        let entries = learning::list(&temp.1, 100).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].value.text, "testgame 2026年武器伤害50");
        assert_eq!(entries[0].value.context, "2026年版本");
        assert_eq!(entries[0].value.status, expected);
        assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn commands_have_no_learning_attempt_but_adjacent_real_chat_still_learns() {
    let (temp, config, binding) = setup();
    let mut commands = window("%转播%YT%紫宮るな%其他单机", "commands");
    for line in &mut commands.log {
        line.operational = true;
    }
    let relay = Relay::start(vec![
        json!({"changes":[change("testgame 新版本伤害50",None)],"public_claims":[],"search":null}),
    ])
    .await;
    assert_eq!(
        learn_fixture(&temp, &config, &binding, &relay, &commands, None)
            .await
            .unwrap()
            .episodes,
        0
    );
    assert!(relay.state.seen.lock().unwrap().is_empty());
    assert!(learning::batches(&temp.1, 20).unwrap().is_empty());
    assert!(learning::list(&temp.1, 20).unwrap().is_empty());
    let mut mixed = commands;
    mixed.log[19].operational = false;
    mixed.log[19].text = "testgame 新版本伤害50".into();
    mixed.cursor = "mixed-real-chat".into();
    learn_fixture(&temp, &config, &binding, &relay, &mixed, None)
        .await
        .unwrap();
    assert_eq!(learning::list(&temp.1, 20).unwrap().len(), 1);
    let seen = relay.state.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert!(!seen[0].to_string().contains("%转播%"));
    let input: Value =
        serde_json::from_str(seen[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(input["evidence"].as_array().unwrap().len(), 1);
    assert!(input.get("expression_pairs").is_none());
    assert!(input.get("jargon_hints").is_none());
}

#[tokio::test]
async fn local_pending_reuses_real_sources_and_new_evidence_can_confirm_same_target() {
    let (temp, config, binding) = setup();
    let mut pending = change("testgame 伤害50", None);
    pending["uncertain"] = true.into();
    let mut confirmed = change("testgame 伤害50", Some("pending0"));
    confirmed["novelty"] = "new".into();
    confirmed["compared"] = json!(["pending0"]);
    let relay = Relay::start(vec![
        json!({"changes":[pending],"public_claims":[],"search":null}),
        json!({"changes":[confirmed],"public_claims":[],"search":null}),
    ])
    .await;
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("testgame 伤害50吗", "pending-first"),
        None,
    )
    .await
    .unwrap();
    let first = learning::list(&temp.1, 20).unwrap().remove(0);
    let audience = learning::Audience::Community {
        domain: binding.domain.clone(),
    };
    assert!(
        learning::recall(&temp.1, "testgame", &audience, crate::storage::now(), 8)
            .unwrap()
            .is_empty()
    );
    assert!(learning::export_public(&temp.1).unwrap().is_empty());
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("testgame 我实测伤害50", "pending-confirm"),
        None,
    )
    .await
    .unwrap();
    let entries = learning::list(&temp.1, 20).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].id, first.id);
    assert_eq!(entries[0].revision, first.revision + 1);
    assert_eq!(entries[0].value.status, learning::Status::Observed);
    assert!(entries[0].value.evidence_ids.len() > first.value.evidence_ids.len());
    for id in &entries[0].value.evidence_ids {
        assert!(matches!(
            learning::evidence(&temp.1, id).unwrap().source,
            learning::Source::Message { .. }
        ));
    }
    let seen = relay.state.seen.lock().unwrap();
    let input: Value =
        serde_json::from_str(seen[1]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(input["pending"][0]["id"], "pending0");
    assert!(input["prior"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn local_pending_cannot_gain_support_from_a_knowledge_wrapper_of_its_own_message() {
    let (temp, config, binding) = setup();
    let mut pending = change("testgame 伤害50", None);
    pending["uncertain"] = true.into();
    let mut prior = change("testgame 有伤害数值", None);
    prior["predicate"] = "damage_exists".into();
    let mut repeated = change("testgame 伤害50", Some("pending0"));
    repeated["evidence_ids"] = json!(["prior0"]);
    repeated["novelty"] = "new".into();
    repeated["compared"] = json!(["pending0"]);
    let relay = Relay::start(vec![
        json!({"changes":[pending,prior],"public_claims":[],"search":null}),
        json!({"changes":[repeated],"public_claims":[],"search":null}),
    ])
    .await;
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("testgame 有伤害数值，50吗", "same-source-pending"),
        None,
    )
    .await
    .unwrap();
    let first = learning::list(&temp.1, 20)
        .unwrap()
        .into_iter()
        .find(|entry| entry.value.status == learning::Status::Candidate)
        .unwrap();
    let old_sources = first
        .value
        .evidence_ids
        .iter()
        .map(|id| learning::evidence(&temp.1, id).unwrap())
        .collect::<Vec<_>>();
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("testgame 还有什么资料", "same-source-wrapper"),
        None,
    )
    .await
    .unwrap();
    let after = learning::entry(&temp.1, &first.id).unwrap();
    assert_eq!(after.value.status, learning::Status::Candidate);
    let new_sources = after
        .value
        .evidence_ids
        .iter()
        .map(|id| learning::evidence(&temp.1, id).unwrap())
        .collect::<Vec<_>>();
    assert!(new_sources
        .iter()
        .any(|source| matches!(source.source, learning::Source::Knowledge { .. })));
    assert_eq!(
        learning::source_leaves(&temp.1, &old_sources).unwrap(),
        learning::source_leaves(&temp.1, &new_sources).unwrap(),
    );
    let seen = relay.state.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    let input: Value =
        serde_json::from_str(seen[1]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(input["prior"][0]["id"], "prior0");
    assert_eq!(input["pending"][0]["id"], "pending0");
    assert!(serde_json::to_value(diagnostics::status(&temp.1))
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["reason"] == "pending_repeated"));
}

#[tokio::test]
async fn pending_is_never_covered_authority_for_local_or_public_proposals() {
    for public in [false, true] {
        let (temp, config, binding) = setup();
        let mut pending = change("testgame 伤害50", None);
        pending["uncertain"] = true.into();
        let mut covered = change("testgame 伤害50", Some("pending0"));
        covered["novelty"] = "covered".into();
        covered["compared"] = json!(["pending0"]);
        let mut replies = if public {
            vec![
                response("testgame 伤害50", None, "testgame 伤害50"),
                reviewed("uncertain"),
            ]
        } else {
            vec![json!({"changes":[pending],"public_claims":[],"search":null})]
        };
        let invalid = if public {
            let mut result = response("testgame 伤害50", None, "testgame 伤害50");
            result["public_claims"][0]["change"] = covered;
            result
        } else {
            json!({"changes":[covered],"public_claims":[],"search":null})
        };
        replies.push(invalid);
        let relay = Relay::start(replies).await;
        learn_fixture(
            &temp,
            &config,
            &binding,
            &relay,
            &window("testgame 伤害50", "covered-pending"),
            None,
        )
        .await
        .unwrap();
        let candidate = learning::list(&temp.1, 20)
            .unwrap()
            .into_iter()
            .find(|entry| {
                entry.value.status == learning::Status::Candidate
                    && (entry.value.audience == learning::Audience::Global) == public
            })
            .unwrap();
        assert_eq!(
            learn_fixture(
                &temp,
                &config,
                &binding,
                &relay,
                &window("testgame 伤害50", "covered-pending-fresh"),
                None,
            )
            .await,
            Err("comparison_missing")
        );
        assert_eq!(learning::entry(&temp.1, &candidate.id).unwrap(), candidate);
        let seen = relay.state.seen.lock().unwrap();
        assert_eq!(seen.len(), if public { 3 } else { 2 });
        assert_eq!(budget_count(&temp, "model"), seen.len());
        assert!(learning::batches(&temp.1, 20).unwrap().iter().any(|batch| {
            batch.usage_complete
                && batch.usage.model_attempts == 1
                && batch.usage.processed == 0
                && batch.results.is_empty()
        }));
        assert!(!serde_json::to_value(diagnostics::status(&temp.1))
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["reason"] == "covered"));
    }
}

#[tokio::test]
async fn global_pending_is_reviewed_again_without_candidate_as_knowledge_evidence() {
    let (temp, config, binding) = setup();
    let relay = Relay::start(vec![
        response("testgame 伤害50", None, "testgame 伤害50"),
        reviewed("uncertain"),
        response("testgame 伤害50", Some("pending0"), "testgame 伤害50"),
        reviewed("accept"),
        response("testgame 伤害50", Some("pending0"), "testgame 伤害50"),
        reviewed("accept"),
    ])
    .await;
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("testgame 伤害50", "global-pending"),
        None,
    )
    .await
    .unwrap();
    let first = learning::list(&temp.1, 20)
        .unwrap()
        .into_iter()
        .find(|entry| entry.value.audience == learning::Audience::Global)
        .unwrap();
    assert_eq!(first.value.status, learning::Status::Candidate);
    assert!(learning::export_public(&temp.1).unwrap().is_empty());
    let mut repeated = window("testgame 伤害50", "global-pending");
    repeated.cursor.push_str("-changed-window-same-evidence");
    learn_fixture(&temp, &config, &binding, &relay, &repeated, None)
        .await
        .unwrap();
    assert_eq!(learning::entry(&temp.1, &first.id).unwrap(), first);
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("testgame 伤害50", "global-confirm"),
        None,
    )
    .await
    .unwrap();
    let confirmed = learning::entry(&temp.1, &first.id).unwrap();
    assert_eq!(confirmed.revision, first.revision + 1);
    assert_eq!(confirmed.value.status, learning::Status::Observed);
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
        1
    );
    let source = learning::evidence(&temp.1, &confirmed.value.evidence_ids[0]).unwrap();
    let learning::Source::Projection { sources, .. } = source.source else {
        panic!("projection");
    };
    assert!(sources.iter().all(|id| !matches!(
        learning::evidence(&temp.1, id).unwrap().source,
        learning::Source::Knowledge { .. }
    )));
    let seen = relay.state.seen.lock().unwrap();
    assert_eq!(seen.len(), 6);
    let input: Value =
        serde_json::from_str(seen[5]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(input["claims"][0]["pending_target"]["status"], "candidate");
    assert!(input["claims"][0]["prior"].as_array().unwrap().is_empty());
    let sources = input["claims"][0]["sources"].as_array().unwrap();
    assert_eq!(sources.len(), 2);
    assert!(sources
        .iter()
        .all(|source| source["kind"] == "chat" && source.get("occurred_at").is_some()));
    assert_ne!(sources[0]["id"], sources[1]["id"]);
    assert!(!input.to_string().contains("private-platform"));
}

#[tokio::test]
async fn title_metadata_alone_cannot_create_identity_or_community_episode() {
    let (temp, config, binding) = setup();
    let captured = window("testgame 标题提到了谁", "title-only-proof");
    let mut prepared = prepare_fixture(&temp, &config, &binding, &captured).await;
    prepared.evidence.push(learning::Evidence {
        id: "title_metadata".into(),
        source: learning::Source::Stream {
            platform: "YT".into(),
            stream_id: "real-episode".into(),
            title_revision: "a".repeat(64),
        },
        audience: learning::Audience::Global,
        public_topic: true,
        observed_at: captured.now,
        occurred_at: None,
        excerpt: "testgame 的直播标题提及了一位主播".into(),
    });
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: false,
        policy: config.memory.clone(),
    };
    for kind in ["knowledge", "episode"] {
        let mut proposal = change("testgame 社区已经完成这次联动", None);
        proposal["kind"] = kind.into();
        proposal["evidence_ids"] = json!(["title_metadata"]);
        let parsed = extract::parse(
            &json!({"changes":[proposal],"public_claims":[],"search":null}).to_string(),
            &prepared,
            &options,
            "lb_title_metadata",
        )
        .unwrap();
        assert!(parsed.candidates.is_empty());
        assert_eq!(
            parsed.diagnostics,
            vec![(diagnostics::Reason::MetadataInsufficient, 1)]
        );
    }
}

#[tokio::test]
async fn stored_knowledge_wrapper_does_not_turn_title_metadata_into_chat_evidence() {
    let (temp, config, binding) = setup();
    let captured = window("testgame 标题资料", "legacy-title-proof");
    let prepared = prepare_fixture(&temp, &config, &binding, &captured).await;
    let guard = learning::Guard {
        domain: binding.domain.clone(),
        deletion_generation: learning::generation(&temp.1, &binding.domain).unwrap(),
        memory_generation: memory::learning::generation(&temp.1, &binding.domain).unwrap(),
        source: prepared.origin.clone(),
        link_generation: binding.link_generation,
        permission_generation: "deployed-title-context".into(),
        retirement_epoch: learning::retirement_epoch(&temp.1).unwrap(),
    };
    let draft = learning::BatchDraft {
        id: "lb_deployed_title_context".into(),
        usage_batch_id: None,
        captured_at: captured.now,
        guard: guard.clone(),
        cursor: captured.captured,
        evidence: vec![learning::Evidence {
            id: "title_only".into(),
            source: learning::Source::Stream {
                platform: "YT".into(),
                stream_id: "legacy-real-episode".into(),
                title_revision: "a".repeat(64),
            },
            audience: learning::Audience::Global,
            public_topic: true,
            observed_at: captured.now,
            occurred_at: None,
            excerpt: "testgame 直播标题提及两位主播".into(),
        }],
        candidates: vec![learning::Candidate {
            target_id: None,
            expected_revision: 0,
            before: None,
            value: learning::Value {
                kind: learning::Kind::Knowledge,
                topic: "testgame".into(),
                predicate: "title_mentions".into(),
                text: "testgame 标题提及两位主播".into(),
                context: "直播标题元数据".into(),
                audience: learning::Audience::Community {
                    domain: binding.domain.clone(),
                },
                status: learning::Status::Observed,
                evidence_ids: vec!["title_only".into()],
                valid_from: None,
                expires_at: None,
            },
        }],
        usage: learning::Usage::default(),
    };
    learning::freeze(&temp.1, draft.clone()).unwrap();
    learning::commit(&temp.1, &draft.id, &guard).unwrap();
    learning::finish_usage(&temp.1, &draft.id, draft.usage, &|| true).unwrap();
    let before = learning::list(&temp.1, 20).unwrap();
    let mut unsupported = change("testgame 两位主播现实中是同事", None);
    unsupported["evidence_ids"] = json!(["prior0"]);
    let relay = Relay::start(vec![
        json!({"changes":[unsupported],"public_claims":[],"search":null}),
    ])
    .await;
    learn_fixture(
        &temp,
        &config,
        &binding,
        &relay,
        &window("testgame 还有什么资料", "title-wrapper"),
        None,
    )
    .await
    .unwrap();
    assert_eq!(learning::list(&temp.1, 20).unwrap(), before);
    let seen = relay.state.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let input: Value =
        serde_json::from_str(seen[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(input["prior"][0]["id"], "prior0");
    assert!(serde_json::to_value(diagnostics::status(&temp.1))
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .any(|item| item["reason"] == "metadata_insufficient"));
}

#[tokio::test]
async fn delayed_result_preserves_actual_usage_after_document_or_policy_revocation() {
    for revoke in ["edit", "delete", "grant", "source"] {
        let (temp, config, binding) = setup();
        let doc = document(&temp, "### testgame\n旧版本伤害45。\n".into());
        let mut proposed = change("testgame 新版本伤害50", None);
        proposed["novelty"] = "new_qualifier".into();
        proposed["compared"] = json!(["known0"]);
        let relay = Relay::start(vec![
            json!({"changes":[proposed],"public_claims":[],"search":null}),
        ])
        .await;
        let (release, wait) = tokio::sync::oneshot::channel();
        *relay.state.paused.lock().unwrap() = Some(wait);
        let active = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let guarded = Arc::clone(&active);
        let captured = window("testgame 新版本伤害50", revoke);
        let memory = Arc::new(Mutex::new(memory::Memory::default()));
        let options = memory::ConsolidationOptions {
            episodes: true,
            members: false,
            policy: config.memory.clone(),
        };
        let http = complete::client();
        let routes = relay.routes();
        let check: Current = Arc::new(move || guarded.load(Ordering::Acquire));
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
            current: Arc::clone(&check),
            publication_current: check,
            accounting_current: Arc::new(|| true),
            window: &captured,
            options: &options,
            related: Vec::new(),
        };
        let bus = Arc::new(crate::events::Bus::new());
        let mut events = bus.register("learning-revocation", 8, |event| {
            matches!(
                event,
                crate::events::EventKind::AiUsageStarted(_)
                    | crate::events::EventKind::AiUsageFinished(_)
            )
        });
        bus.seal();
        let future = crate::events::with_test_bus(bus, run(request));
        tokio::pin!(future);
        loop {
            tokio::select! {
                result = &mut future => panic!("completed before held HTTP: {result:?}"),
                _ = tokio::time::sleep(Duration::from_millis(5)) => {
                    if !relay.state.seen.lock().unwrap().is_empty() { break; }
                }
            }
        }
        match revoke {
            "edit" => {
                knowledge::save_document(
                    &temp.1,
                    &doc.id,
                    doc.revision,
                    knowledge::DocDraft {
                        title: doc.title,
                        filename: doc.filename,
                        body: "### testgame\n人工更正版本。\n".into(),
                        scope: knowledge::Scope::all(),
                        kind: knowledge::DocKind::Document,
                    },
                )
                .unwrap();
            }
            "delete" => {
                knowledge::delete(&temp.1, &doc.id).unwrap();
            }
            "grant" => active.store(false, Ordering::Release),
            _ => {
                learning::revoke_domain(&temp.1, &binding.domain, 0).unwrap();
            }
        }
        release.send(()).unwrap();
        assert!(future.await.is_err());
        assert!(learning::list(&temp.1, 20).unwrap().is_empty());
        assert_eq!(budget_count(&temp, "model"), 1);
        let batches = learning::batches(&temp.1, 20).unwrap();
        if revoke == "source" {
            assert!(batches.is_empty());
        } else {
            assert_eq!(batches.len(), 1);
            assert_eq!(batches[0].usage.model_attempts, 1);
            assert!(batches[0].usage_complete);
            assert!(batches[0].results.is_empty());
        }
        let mut received = Vec::new();
        while let Ok(event) = events.try_recv() {
            received.push(event);
        }
        let database = usage_database(&received);
        let (attempts, tokens): (u64, u64) = database
            .query_row(
                "SELECT COUNT(*),SUM(total_tokens) FROM ai_attempts",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!((attempts, tokens), (1, 120));
    }
}

#[tokio::test]
async fn deployed_same_window_survives_reopen_and_completed_history_beyond_twenty() {
    for state in ["completed", "pending_review", "empty"] {
        let (mut temp, config, binding) = setup();
        let captured = window("testgame 一起讨论版本", state);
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
            binding: binding.clone(),
            writer: "learning-test".into(),
            current: Arc::new(|| true),
            publication_current: Arc::new(|| true),
            accounting_current: Arc::new(|| true),
            window: &captured,
            options: &options,
            related: Vec::new(),
        };
        let mut held = session(
            &request,
            tokio::time::Instant::now() + Duration::from_secs(20),
        )
        .await
        .unwrap();
        let prepared = extract::prepare(&request, &held).await.unwrap();
        let permissions = learning::hash_json(&(
            &config.learning,
            options.episodes,
            options.members,
            binding.source_binding,
            &held.guard.source,
            request.knowledge.fingerprint(),
        ));
        held.guard.permission_generation = format!(
            "comparison1:{permissions}:{}",
            knowledge::replication::documents_stamp(&temp.1).unwrap()
        );
        let id = batch_id(&request, &held.guard);
        let raw = match state {
            "pending_review" => response("testgame 一起讨论版本", None, "testgame 一起讨论版本"),
            "completed" => {
                let mut proposal = change("testgame 一起讨论版本", None);
                proposal["kind"] = "episode".into();
                json!({"changes":[proposal],"public_claims":[],"search":null})
            }
            _ => json!({"changes":[],"public_claims":[],"search":null}),
        };
        let parsed = extract::parse(&raw.to_string(), &prepared, &options, &id).unwrap();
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
                    received: 20,
                    retained: 20,
                    processed: 2,
                    ..Default::default()
                },
            },
        )
        .unwrap();
        learning::commit(&temp.1, &id, &held.guard).unwrap();
        if state != "pending_review" {
            learning::finish_usage(&temp.1, &id, frozen.usage.clone(), &|| true).unwrap();
        }
        learning::reserve_attempt(
            &temp.1,
            &held.guard,
            &config.learning,
            learning::AttemptKind::Model,
            crate::storage::now(),
        )
        .unwrap();
        for index in 0..24 {
            let mut recent = frozen.draft.clone();
            recent.id = format!("lb_zzzz_recent_{index:02}");
            recent.usage_batch_id = Some(recent.id.clone());
            recent.cursor += index + 1;
            recent.candidates.clear();
            learning::finish_unapplied(&temp.1, recent, &|| true).unwrap();
        }
        assert!(learning::batches(&temp.1, 20)
            .unwrap()
            .iter()
            .all(|batch| batch.draft.id != id));
        let entries = learning::list(&temp.1, 100).unwrap();
        drop(request);
        drop(held);
        let placeholder = TestStore::new("learning-compat-reopen");
        drop(std::mem::replace(&mut temp.1, Arc::clone(&placeholder.1)));
        temp.1 = Store::open(temp.0.join("data"), temp.0.join("keys/master.key")).unwrap();
        assert_eq!(
            learn_fixture(&temp, &config, &binding, &relay, &captured, None)
                .await
                .unwrap(),
            memory::ConsolidationCounts::default()
        );
        assert!(relay.state.seen.lock().unwrap().is_empty());
        assert_eq!(learning::list(&temp.1, 100).unwrap(), entries);
        let current = learning::batch(&temp.1, &id).unwrap();
        assert!(current.usage_complete);
        assert_eq!(current.usage, frozen.usage);
        assert!(learning::pending(&temp.1).unwrap().is_empty());
        assert_eq!(budget_count(&temp, "model"), 1);
        let mut next = memory::ConsolidationWindow {
            now: captured.now,
            log: captured.log.clone(),
            speakers: captured.speakers.clone(),
            captured: captured.captured,
            received: captured.received,
            cursor: captured.cursor.clone(),
        };
        for line in &mut next.log {
            line.msg_id.push_str("-different");
        }
        next.cursor.push_str("-different");
        relay
            .state
            .replies
            .lock()
            .unwrap()
            .push_back(json!({"changes":[],"public_claims":[],"search":null}).to_string());
        learn_fixture(&temp, &config, &binding, &relay, &next, None)
            .await
            .unwrap();
        assert_eq!(relay.state.seen.lock().unwrap().len(), 1);
        assert_eq!(budget_count(&temp, "model"), 2);
    }
}
