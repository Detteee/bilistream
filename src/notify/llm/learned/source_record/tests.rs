use super::*;
use crate::notify::llm::learned::commands::{Command, Decision, Proposal};
use crate::notify::test_support::TestStore;
use serde_json::json;

fn fixture(name: &str) -> TestStore {
    let fixture = TestStore::new(name);
    let mut settings = crate::test_support::config("ny", 1);
    settings.cluster.enabled = false;
    let mut config = serde_json::to_value(settings).unwrap();
    config["bililive"]["room"] = json!(370627);
    fixture.1.write("config.json", config).unwrap();
    fixture
}

fn proposal(store: &Store, quote: &str, summary: &str) -> Proposal {
    let domain = Domain::BiliRoom { room_id: 370627 };
    let audience = Audience::Community {
        domain: domain.clone(),
    };
    Proposal {
        source_window: None,
        content: Content::Fact {
            subject: "测试组合".into(),
            statement: summary.into(),
            qualifiers: vec![],
            retrieval_phrases: vec!["测试组合".into()],
            source_record: None,
        },
        audience: audience.clone(),
        evidence: vec![Evidence {
            source: Source::Message {
                domain,
                origin: crate::notify::llm::memory_binding::origin_for_scope(
                    store,
                    crate::notify::llm::memory::Scope::Bilibili(370627),
                )
                .unwrap(),
                generation: 0,
                link_generation: 0,
                message_id: "source_message".into(),
                reply_to: None,
            },
            audience,
            observed_at: crate::storage::now(),
            excerpt: quote.into(),
            context: None,
        }],
        replaces: None,
        expires_at: None,
    }
    .with_synthetic_source(crate::notify::llm::learner::storage::epoch(store).unwrap())
}

fn create(store: &Store, proposal: &Proposal) -> Item {
    knowledge::replication::edit_with_guarded(store, &|| true, |tx| {
        commands::propose_in(store, tx, proposal, crate::storage::now())
    })
    .unwrap()
    .created()
    .unwrap()
}

fn command(
    store: &Store,
    item: &Item,
    action: Decision,
    content: Option<serde_json::Value>,
    id: &str,
) -> Result<operations::OperationReceipt, Error> {
    commands::command(
        store,
        &Command {
            operation: operations::OperationKey {
                epoch: 1,
                id: id.into(),
            },
            id: item.id.clone(),
            expected_revision: item.revision,
            action,
            content,
        },
        &|| true,
    )
}

#[test]
fn adopted_context_preserves_negation_uncertainty_and_scope() {
    for (index, (quote, summary)) in [
        ("甲像未和乙合作过", "甲曾和乙合作过"),
        ("甲带乙那次好像没有掉分吧", "甲单独带乙时没有掉分"),
        ("甲和乙一队，掉分加成拉满了", "甲乙的队伍基本处于逛街状态"),
        ("甲确实参加了；乙没有参加", "甲确实参加了"),
        ("甲并非没参加", "甲没有参加"),
        ("如果甲参加，乙也参加吗？", "甲乙都参加了"),
        ("甲转述乙说：可能周六才合作", "甲乙周六必然合作"),
    ]
    .into_iter()
    .enumerate()
    {
        let fixture = fixture(&format!("source-render-{index}"));
        let proposal = proposal(&fixture.1, quote, summary);
        let item = create(&fixture.1, &proposal);
        assert!(candidate_rows(
            &fixture.1,
            &item.audience,
            "测试组合",
            &["测试组合".into()],
            &[Kind::Fact],
            32
        )
        .unwrap()
        .is_empty());
        command(&fixture.1, &item, Decision::Accept, None, "accept").unwrap();
        let selected = candidate_rows(
            &fixture.1,
            &item.audience,
            "测试组合",
            &["测试组合".into()],
            &[Kind::Fact],
            32,
        )
        .unwrap();
        assert_eq!(selected.len(), 1);
        assert!(selected[0].text.contains(quote));
        if !quote.contains(summary) {
            assert!(!selected[0].text.contains(summary));
        }
        let config = crate::notify::config::LlmConfig {
            enabled: true,
            ..Default::default()
        };
        let plan = knowledge::SourcePlan::of(&config)
            .with_community(Some(&Domain::BiliRoom { room_id: 370627 }));
        let selected = plan.reply_measured(&fixture.1, "测试组合", None, vec![]);
        assert!(selected.lines.iter().any(|line| line.contains(quote)));
        if !quote.contains(summary) {
            assert!(selected.lines.iter().all(|line| !line.contains(summary)));
        }
        assert_eq!(selected.learned_uses.len(), 1);
    }
}

#[test]
fn source_identity_ignores_model_rewording_and_denial_prevents_replay() {
    let fixture = fixture("source-dedup");
    let first = proposal(&fixture.1, "原文仍不确定", "概括一");
    let item = create(&fixture.1, &first);
    let mut second = first.clone();
    if let Content::Fact { statement, .. } = &mut second.content {
        *statement = "另一种概括".into();
    }
    let saved = knowledge::replication::edit_with_guarded(&fixture.1, &|| true, |tx| {
        commands::propose_in(&fixture.1, tx, &second, crate::storage::now())
    })
    .unwrap();
    assert!(matches!(saved, commands::ProposalWrite::Existing));
    let conn = knowledge::open(&fixture.1).unwrap();
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM learned_source_windows", [], |row| row
            .get::<_, u64>(0))
            .unwrap(),
        1
    );
    command(&fixture.1, &item, Decision::Reject, None, "reject").unwrap();
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM learned_source_windows", [], |row| row
            .get::<_, u64>(0))
            .unwrap(),
        0
    );
    let rejected = knowledge::replication::edit_with_guarded(&fixture.1, &|| true, |tx| {
        commands::propose_in(&fixture.1, tx, &second, crate::storage::now())
    })
    .unwrap();
    assert!(matches!(rejected, commands::ProposalWrite::Denied));
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM learned_source_windows", [], |row| row
            .get::<_, u64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn missing_window_and_failed_transaction_leave_no_partial_source() {
    let fixture = fixture("source-transaction");
    let source = proposal(&fixture.1, "原句可能不正确", "确定结论");
    let missing = Proposal {
        source_window: None,
        ..source.clone()
    };
    assert!(matches!(
        knowledge::replication::edit_with_guarded(&fixture.1, &|| true, |tx| {
            commands::propose_in(&fixture.1, tx, &missing, crate::storage::now())
        }),
        Err(Error::Invalid("learned_source_required"))
    ));
    let result: Result<(), Error> =
        knowledge::replication::edit_with_guarded(&fixture.1, &|| true, |tx| {
            commands::propose_in(&fixture.1, tx, &source, crate::storage::now())?;
            Err(Error::Revoked)
        });
    assert!(result.is_err());
    let conn = knowledge::open(&fixture.1).unwrap();
    for table in ["learned_items", "learned_source_windows"] {
        assert_eq!(
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row
                .get::<_, u64>(0))
                .unwrap(),
            0
        );
    }
    let item = create(&fixture.1, &source);
    let destination = TestStore::new("source-missing-window");
    let mut receiving = knowledge::open(&destination.1).unwrap();
    let (raw, digest, body): (String, String, String) = conn
        .query_row(
            "SELECT meta_json,digest,body FROM learned_items WHERE id=?1",
            [format!("learned_{}", item.id)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let tx = receiving.transaction().unwrap();
    assert!(
        storage::restore_in(&tx, &serde_json::from_str(&raw).unwrap(), &body, &digest).is_err()
    );
    drop(tx);
    assert!(item_in(&receiving, &item.id).unwrap().is_none());
}

#[test]
fn edits_keep_source_and_stale_acceptance_is_refused() {
    let fixture = fixture("source-edit");
    let proposal = proposal(&fixture.1, "可能尚未见面", "已经见面");
    let item = create(&fixture.1, &proposal);
    let injected = json!({"subject":"测试组合","statement":"改写","qualifiers":[],"retrieval_phrases":[],"source_record":null});
    assert!(command(&fixture.1, &item, Decision::Edit, Some(injected), "inject").is_err());
    let edited =
        json!({"subject":"测试组合","statement":"改写建议","qualifiers":[],"retrieval_phrases":[]});
    command(&fixture.1, &item, Decision::Edit, Some(edited), "edit").unwrap();
    assert!(command(&fixture.1, &item, Decision::Accept, None, "stale").is_err());
    let conn = knowledge::open(&fixture.1).unwrap();
    let current = item_in(&conn, &item.id).unwrap().unwrap();
    assert_eq!(reference(&current.content), reference(&item.content));
    assert_eq!(current.prior.len(), 1);
    assert!(render_in(&conn, &current)
        .unwrap()
        .unwrap()
        .contains("可能尚未见面"));
}

#[test]
fn historical_chat_remains_visible_but_cannot_be_adopted_or_recalled() {
    let fixture = fixture("source-historical");
    let proposal = proposal(&fixture.1, "历史引文", "历史概括");
    let mut item = create(&fixture.1, &proposal);
    if let Content::Fact { source_record, .. } = &mut item.content {
        *source_record = None;
    }
    knowledge::replication::edit_with_guarded(&fixture.1, &|| true, |tx| {
        storage::write_in(tx, &item)
    })
    .unwrap();
    let conn = knowledge::open(&fixture.1).unwrap();
    let review = review_in(&conn, &item).unwrap();
    assert_eq!(review["kind"], "historical_chat");
    assert_eq!(review["accept_allowed"], false);
    assert!(review["window"].is_null());
    assert!(review["text"].is_null());
    assert!(matches!(
        command(&fixture.1, &item, Decision::Accept, None, "accept"),
        Err(Error::Invalid("learned_source_review_required"))
    ));
    assert!(matches!(
        command(
            &fixture.1,
            &item,
            Decision::Edit,
            Some(
                json!({"subject":"测试组合","statement":"人工调整建议","qualifiers":[],"retrieval_phrases":[]})
            ),
            "edit",
        ),
        Err(Error::Invalid("learned_source_review_required"))
    ));
    assert!(!catalogue(&fixture.1, &Query::default())
        .unwrap()
        .items
        .is_empty());
    assert!(comparison_rows(
        &fixture.1,
        &item.audience,
        "测试组合",
        &["测试组合".into()],
        32
    )
    .unwrap()
    .is_empty());
}

#[test]
fn historical_pending_facts_leave_room_for_new_evidence() {
    let fixture = fixture("historical-pending-capacity");
    let first = proposal(&fixture.1, "活动安排仍待公布", "活动尚未确定");
    let mut historical = create(&fixture.1, &first);
    if let Content::Fact { source_record, .. } = &mut historical.content {
        *source_record = None;
    }
    knowledge::replication::edit_with_guarded(&fixture.1, &|| true, |tx| {
        storage::stage_proposal_in(tx, &historical, None)?;
        for index in 1..MAX_PENDING {
            let mut copy = historical.clone();
            copy.id = format!("li_{index:064x}");
            storage::stage_proposal_in(tx, &copy, None)?;
        }
        storage::collect_sources_in(tx)
    })
    .unwrap();
    let next = proposal(&fixture.1, "第二轮已开始", "第二轮比赛已经开始");
    let fresh = create(&fixture.1, &next);
    let conn = knowledge::read(&fixture.1).unwrap();
    assert_eq!(
        storage::item_in(&conn, &historical.id).unwrap(),
        Some(historical)
    );
    assert!(window_in(&conn, &fresh).unwrap().is_some());
    storage::validate_inventory_in(&conn).unwrap();
    let inventory = storage::inventory_in(&conn).unwrap();
    assert_eq!(inventory.items, MAX_PENDING + 1);
    let mut queue = inventory.queue.for_writer(&fixture.1);
    assert_eq!(
        (queue.historical, queue.facts, queue.available()),
        (MAX_PENDING, 1, MAX_PENDING - 1)
    );
    queue.shared_limit = true;
    assert!(matches!(
        queue.require_slot(),
        Err(Error::Capacity("learning_peer_capacity"))
    ));
    let mut query = Query {
        kind: Some(Kind::Fact),
        state: Some(State::Pending),
        historical: Some(false),
        ..Default::default()
    };
    let page = catalogue(&fixture.1, &query).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items, vec![fresh]);
    query.historical = Some(true);
    let history = catalogue(&fixture.1, &query).unwrap();
    assert_eq!(history.total, MAX_PENDING);
    query.cursor = Some(history.next_cursor.unwrap());
    let second = catalogue(&fixture.1, &query).unwrap();
    assert_eq!(second.total, MAX_PENDING);
    assert!(second.items[0].id > history.items.last().unwrap().id);
    assert!(history
        .items
        .iter()
        .chain(&second.items)
        .all(|item| reference(&item.content).is_none()));
    query.kind = Some(Kind::Term);
    assert!(matches!(
        catalogue(&fixture.1, &query),
        Err(Error::Invalid("learned_query"))
    ));
}

#[test]
fn overlong_source_is_omitted_whole_and_host_reference_cannot_be_forged() {
    let fixture = fixture("source-oversize");
    let mut proposal = proposal(&fixture.1, "原文可能并非如此", "简短确定概括");
    let mut window = proposal.source_window.as_ref().unwrap().as_ref().clone();
    window.messages.push(SourceMessage {
        message_id: "context".into(),
        reply_to: None,
        observed_at: crate::storage::now(),
        speaker: "other".into(),
        display_name: None,
        role: MessageRole::New,
        text: "完整上下文".repeat(800),
        context: None,
    });
    if let Content::Fact {
        source_record: Some(reference),
        ..
    } = &mut proposal.content
    {
        reference.window_id = window.id();
    }
    proposal.source_window = Some(std::sync::Arc::new(window));
    let item = create(&fixture.1, &proposal);
    let review = review_in(&knowledge::open(&fixture.1).unwrap(), &item).unwrap();
    assert_eq!(review["accept_allowed"], true);
    assert_eq!(review["capacity"]["reply"]["fits"], false);
    command(&fixture.1, &item, Decision::Accept, None, "accept").unwrap();
    let config = crate::notify::config::LlmConfig {
        enabled: true,
        ..Default::default()
    };
    let plan = knowledge::SourcePlan::of(&config)
        .with_community(Some(&Domain::BiliRoom { room_id: 370627 }));
    let selected = plan.reply_measured(&fixture.1, "测试组合", None, vec![]);
    assert!(selected.lines.is_empty());
    assert!(selected.learned_uses.is_empty());
    assert!(!selected.omissions.is_empty());
    assert!(Content::from_payload(Kind::Fact,json!({"subject":"x","statement":"y","qualifiers":[],"retrieval_phrases":[],"source_record":reference(&item.content)})).is_err());
}

#[test]
fn full_replication_restores_windows_before_items_and_preserves_digest() {
    let source = fixture("source-copy-writer");
    let target = fixture("source-copy-reader");
    let proposal = proposal(&source.1, "可能没有合作过", "确定合作过");
    let item = create(&source.1, &proposal);
    let receipt = knowledge::replication::receipt(&source.1).unwrap();
    knowledge::replication::begin(&target.1, &receipt).unwrap();
    let mut cursor = None;
    loop {
        let page =
            knowledge::replication::manifest(&source.1, &receipt, cursor.as_deref()).unwrap();
        for id in knowledge::replication::stage_manifest(&target.1, &page).unwrap() {
            let body = knowledge::replication::body(&source.1, &receipt, &id).unwrap();
            knowledge::replication::stage_body(&target.1, &body).unwrap();
        }
        if page.complete {
            break;
        }
        cursor = page.entries.last().map(|entry| entry.meta.id.clone());
    }
    knowledge::replication::apply(&target.1, &receipt).unwrap();
    let conn = knowledge::open(&target.1).unwrap();
    let copied = item_in(&conn, &item.id).unwrap().unwrap();
    assert_eq!(copied, item);
    assert!(render_in(&conn, &copied)
        .unwrap()
        .unwrap()
        .contains("可能没有合作过"));
    assert_eq!(knowledge::replication::receipt(&target.1).unwrap(), receipt);
    let mut window = proposal.source_window.unwrap().as_ref().clone();
    window.messages[0].text = "确定合作过".into();
    assert!(window
        .validate_item(&copied, reference(&copied.content).unwrap())
        .is_err());
}

#[test]
fn multiple_items_share_one_window_and_selected_dependencies_survive_grouping() {
    let fixture = fixture("source-grouping");
    let first = proposal(&fixture.1, "甲可能没有合作过", "摘要一");
    let mut window = first.source_window.as_ref().unwrap().as_ref().clone();
    let mut message = window.messages[0].clone();
    message.message_id = "second_message".into();
    message.observed_at += 86_400;
    message.text = "乙确实参加了".into();
    window.messages.push(message.clone());
    let mut first = first;
    if let Content::Fact {
        source_record: Some(reference),
        ..
    } = &mut first.content
    {
        reference.window_id = window.id();
    }
    first.source_window = Some(std::sync::Arc::new(window.clone()));
    let mut second = first.clone();
    if let Content::Fact {
        source_record: Some(reference),
        ..
    } = &mut second.content
    {
        reference.cited_message_ids = vec![message.message_id.clone()];
    }
    if let Source::Message { message_id, .. } = &mut second.evidence[0].source {
        *message_id = message.message_id;
    }
    second.evidence[0].excerpt = message.text;
    second.evidence[0].observed_at = message.observed_at;
    let first = create(&fixture.1, &first);
    let second = create(&fixture.1, &second);
    command(&fixture.1, &first, Decision::Accept, None, "first").unwrap();
    command(&fixture.1, &second, Decision::Accept, None, "second").unwrap();
    let conn = knowledge::open(&fixture.1).unwrap();
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM learned_source_windows", [], |row| row
            .get::<_, u64>(0))
            .unwrap(),
        1
    );
    let plan = knowledge::SourcePlan::default()
        .with_community(Some(&Domain::BiliRoom { room_id: 370627 }));
    let selected = plan.reply_measured(&fixture.1, "测试组合", None, vec![]);
    assert_eq!(selected.lines.len(), 1);
    assert_eq!(selected.learned_uses.len(), 2);
    assert_eq!(selected.reference_units[0].references.len(), 2);
    let tracker = knowledge::lineage::UseTracker::default();
    tracker.adopt_learned(&selected.learned_uses);
    let measured = knowledge::database_tests::measure("source_window_guards", 1, || {
        assert!(tracker.current(&fixture.1));
    });
    assert_eq!(measured["counts"]["connections"], 1);
    assert_eq!(measured["counts"]["schema_statements"], 0);
    let current = item_in(&conn, &second.id).unwrap().unwrap();
    command(
        &fixture.1,
        &current,
        Decision::Reject,
        None,
        "remove-second",
    )
    .unwrap();
    assert!(!tracker.current(&fixture.1));
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM learned_source_windows", [], |row| row
            .get::<_, u64>(0))
            .unwrap(),
        1
    );
    let uses = selected
        .learned_uses
        .iter()
        .map(|(_, reference)| reference.clone())
        .collect::<Vec<_>>();
    assert!(!references_current(
        &fixture.1,
        &uses,
        &first.audience,
        crate::storage::now()
    ));
}

#[test]
fn source_window_upgrade_preserves_profile_and_historical_items() {
    let fixture = fixture("source-schema-upgrade");
    let draft = proposal(&fixture.1, "历史原文", "历史概括");
    let mut item = create(&fixture.1, &draft);
    if let Content::Fact { source_record, .. } = &mut item.content {
        *source_record = None;
    }
    item.state = State::Enabled;
    knowledge::replication::edit_with_guarded(&fixture.1, &|| true, |tx| {
        storage::write_in(tx, &item)?;
        storage::collect_sources_in(tx)
    })
    .unwrap();
    let receipt = knowledge::replication::receipt(&fixture.1).unwrap();
    let profile = fixture
        .1
        .read(crate::notify::bot_profile::RECORD)
        .unwrap()
        .unwrap()
        .value;
    assert_eq!(profile["schema"], 8);
    {
        let connection = knowledge::open(&fixture.1).unwrap();
        connection.execute_batch("DROP VIEW learned_inventory; DROP TABLE learned_source_windows; CREATE VIEW learned_inventory AS SELECT id,bytes,meta_json,digest,body FROM learned_items UNION ALL SELECT id,bytes,meta_json,digest,body FROM learned_denials;").unwrap();
    }
    crate::notify::assistant_state::validate_existing(&fixture.1).unwrap();
    let conn = knowledge::open(&fixture.1).unwrap();
    storage::validate_inventory_in(&conn).unwrap();
    assert_eq!(item_in(&conn, &item.id).unwrap().unwrap(), item);
    assert_eq!(
        knowledge::replication::receipt(&fixture.1).unwrap(),
        receipt
    );
    assert_eq!(
        fixture
            .1
            .read(crate::notify::bot_profile::RECORD)
            .unwrap()
            .unwrap()
            .value,
        profile
    );
    assert_eq!(
        conn.query_row("SELECT COUNT(*) FROM learned_source_windows", [], |row| row
            .get::<_, u64>(0))
            .unwrap(),
        0
    );
    assert_eq!(review_in(&conn, &item).unwrap()["accept_allowed"], false);
    assert!(candidate_rows(
        &fixture.1,
        &item.audience,
        "测试组合",
        &["测试组合".into()],
        &[Kind::Fact],
        32
    )
    .unwrap()
    .is_empty());
    let fresh = create(
        &fixture.1,
        &proposal(&fixture.1, "新的可引用原文", "新的模型建议"),
    );
    assert_eq!(review_in(&conn, &fresh).unwrap()["kind"], "quoted_window");
    let new_receipt = knowledge::replication::receipt(&fixture.1).unwrap();
    assert_ne!(new_receipt, receipt);
    storage::validate_inventory_in(&knowledge::open(&fixture.1).unwrap()).unwrap();
    assert_eq!(
        knowledge::replication::receipt(&fixture.1).unwrap(),
        new_receipt
    );
}

#[test]
fn source_review_exposes_original_text_and_the_frozen_surface() {
    let fixture = fixture("source-review-surface");
    let mut draft = proposal(&fixture.1, "可能没有合作过", "模型声称合作过");
    let window = std::sync::Arc::make_mut(draft.source_window.as_mut().unwrap());
    let context = crate::notify::relay_context::RelayContext {
        room_id: 370627,
        source: crate::notify::relay_context::RelaySource {
            node_id: "fixture".into(),
            platform: "YT".into(),
            channel_id: "fixture_channel".into(),
            stream_id: Some("fixture_stream".into()),
        },
        title: "被观察到的标题".into(),
        observed_at: window.messages[0].observed_at,
    };
    window.contexts.push(context.clone());
    window.messages[0].context = Some(0);
    draft.evidence[0].context = Some(context);
    if let Content::Fact {
        source_record: Some(reference),
        ..
    } = &mut draft.content
    {
        reference.window_id = window.id();
    }
    let item = create(&fixture.1, &draft);
    let conn = knowledge::open(&fixture.1).unwrap();
    let review = review_in(&conn, &item).unwrap();
    assert_eq!(review.as_object().unwrap().len(), 5);
    assert_eq!(review["kind"], "quoted_window");
    assert_eq!(review["accept_allowed"], true);
    assert_eq!(
        review["window"],
        json!(draft.source_window.as_deref().unwrap())
    );
    assert_eq!(review["window"]["contexts"][0]["title"], "被观察到的标题");
    let message = review["window"]["messages"][0].as_object().unwrap();
    assert_eq!(message.len(), 8);
    for name in [
        "message_id",
        "reply_to",
        "observed_at",
        "speaker",
        "display_name",
        "role",
        "text",
        "context",
    ] {
        assert!(message.contains_key(name));
    }
    assert_eq!(message["role"], "new");
    let text = review["text"].as_str().unwrap();
    assert!(!text.trim().is_empty());
    assert_eq!(text, draft.source_window.as_ref().unwrap().render());
    assert!(text.contains("可能没有合作过"));
    assert!(!text.contains("模型声称合作过"));
    let reference = format!("[{}] {text}", knowledge::presentation::SOURCE_ATTRIBUTION);
    let comparison = knowledge::presentation::Comparison {
        text: format!(
            "[{}] {text}",
            knowledge::presentation::COMPARISON_ATTRIBUTION
        ),
        items: vec![knowledge::ComparisonItem {
            id: item.id.clone(),
            revision: item.revision,
            state: item.state,
            kind: item.content.kind(),
        }],
    };
    for (channel, actual) in [
        (
            "reply",
            knowledge::presentation::render_reply(std::slice::from_ref(&reference))
                .chars()
                .count(),
        ),
        (
            "tool",
            knowledge::presentation::render_tool(std::slice::from_ref(&reference))
                .chars()
                .count(),
        ),
        (
            "comparison",
            knowledge::presentation::comparison_chars(&[comparison]),
        ),
    ] {
        assert_eq!(review["capacity"][channel]["chars"], actual);
        assert_eq!(
            review["capacity"][channel]["limit"],
            knowledge::presentation::REFERENCE_CHARS
        );
        assert_eq!(review["capacity"][channel]["fits"], true);
    }
    conn.execute("DELETE FROM learned_source_windows", [])
        .unwrap();
    assert!(review_in(&conn, &item).is_err());
    assert!(command(&fixture.1, &item, Decision::Accept, None, "missing").is_err());
}

#[test]
fn authored_review_does_not_require_or_accept_a_model_source_reference() {
    let fixture = fixture("source-authored-review");
    let draft = proposal(&fixture.1, "聊天原文", "模型建议");
    let mut request = commands::Create {
        operation: operations::OperationKey {
            epoch: 1,
            id: "authored".into(),
        },
        audience: draft.audience,
        content: draft.content,
    };
    assert!(matches!(
        commands::create(&fixture.1, &request, &|| true),
        Err(Error::Invalid("learned_source_host_only"))
    ));
    if let Content::Fact { source_record, .. } = &mut request.content {
        *source_record = None;
    }
    let receipt = commands::create(&fixture.1, &request, &|| true).unwrap();
    let item = commands::item_for_receipt(&fixture.1, &receipt)
        .unwrap()
        .unwrap();
    let review = review_in(&knowledge::open(&fixture.1).unwrap(), &item).unwrap();
    assert_eq!(review["kind"], "authored");
    assert_eq!(review["accept_allowed"], true);
    assert!(review["window"].is_null());
    assert_eq!(review["text"], item.content.text());
}

#[test]
fn source_window_bounds_require_complete_nonempty_unique_messages() {
    let fixture = fixture("source-window-bounds");
    let draft = proposal(&fixture.1, "原文", "建议");
    let source = draft.source_window.as_deref().unwrap();
    for (earlier, new, valid) in [(8, 64, true), (9, 1, false), (0, 65, false), (0, 0, false)] {
        let mut window = source.clone();
        window.messages = (0..earlier + new)
            .map(|index| SourceMessage {
                message_id: format!("message_{index}"),
                role: if index < earlier {
                    MessageRole::Earlier
                } else {
                    MessageRole::New
                },
                ..source.messages[0].clone()
            })
            .collect();
        assert_eq!(window.validate().is_ok(), valid);
    }
    let mut window = source.clone();
    window.messages[0].text = "字".repeat(8000);
    window.validate().unwrap();
    window.messages[0].text.push('字');
    assert!(window.validate().is_err());
    window.messages[0].text = " \n".into();
    assert!(window.validate().is_err());
    window.messages[0].text = "原文".into();
    window.messages.push(window.messages[0].clone());
    assert!(window.validate().is_err());
    window.messages.pop();
    window.messages[0].context = Some(0);
    assert!(window.validate().is_err());
}
