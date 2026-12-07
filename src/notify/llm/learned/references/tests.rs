use super::*;
use crate::notify::test_support::TestStore;

fn item(id: &str, subject: &str, statement: &str, qualifiers: Vec<String>) -> Item {
    let at = crate::storage::now();
    Item {
        id: id.into(),
        revision: 1,
        content: Content::Fact {
            subject: subject.into(),
            statement: statement.into(),
            qualifiers,
            retrieval_phrases: Vec::new(),
            source_record: None,
        },
        audience: Audience::Global,
        state: State::Enabled,
        seen_at: Some(at),
        created_at: at,
        updated_at: at,
        expires_at: None,
        evidence: vec![Evidence {
            source: Source::Operator {
                principal: "operator".into(),
                operation_id: id.into(),
            },
            audience: Audience::Global,
            observed_at: at,
            excerpt: statement.into(),
            context: None,
        }],
        replaces: None,
        prior: Vec::new(),
    }
}

#[test]
fn ranking_precedes_the_candidate_limit_and_preserves_event_qualifiers() {
    let fixture = TestStore::new("learned-ranked-shortlist");
    let current = item(
        "li_z_current",
        "LTK正赛",
        "在周末举办",
        vec!["仅本届，雨天延期，具体日期未确认".into()],
    );
    knowledge::replication::edit_with_guarded(&fixture.1, &|| true, |tx| {
        for index in 0..32 {
            let other = item(
                &format!("li_a_other_{index:02}"),
                "其他赛事",
                "周末有其他赛事安排",
                Vec::new(),
            );
            storage::write_in(tx, &other)?;
        }
        storage::write_in(tx, &current)
    })
    .unwrap();

    for limit in [1, 32] {
        let rows = candidate_rows(
            &fixture.1,
            &Audience::Global,
            "LTK正赛 周末",
            &["ltk".into(), "正赛".into(), "周末".into()],
            &[Kind::Fact],
            limit,
        )
        .unwrap();
        assert_eq!(rows.len(), limit);
        assert_eq!(rows[0].id, current.id);
        assert_eq!(rows[0].text, current.content.text());
    }

    let units = knowledge::SourcePlan::default()
        .comparison_units(&fixture.1, "LTK正赛 周末", None)
        .unwrap();
    assert_eq!(units[0].items.first().unwrap().id, current.id);
    assert!(units[0].text.contains("仅本届，雨天延期，具体日期未确认"));
}

fn save(store: &Store, item: &Item) {
    knowledge::replication::edit_with_guarded(store, &|| true, |tx| storage::write_in(tx, item))
        .unwrap();
}

fn command_for(
    item: &Item,
    action: commands::Decision,
    content: Option<serde_json::Value>,
) -> Command {
    Command {
        operation: operations::OperationKey {
            epoch: 1,
            id: "comparison_change".into(),
        },
        id: item.id.clone(),
        expected_revision: item.revision,
        action,
        content,
    }
}

#[test]
fn pending_comparison_is_labeled_and_never_enters_reply_or_tool_references() {
    let fixture = TestStore::new("learned-pending-comparison");
    let mut pending = item(
        "li_pending",
        "LTK正赛",
        "周末举办",
        vec!["仅本届，日期尚待确认".into()],
    );
    pending.state = State::Pending;
    save(&fixture.1, &pending);

    let plan = knowledge::SourcePlan::default();
    let units = plan.comparison_units(&fixture.1, "LTK正赛", None).unwrap();
    assert_eq!(units.len(), 1);
    assert!(units[0].text.contains("待审提案，尚未采用"));
    assert!(units[0].text.contains("仅本届，日期尚待确认"));
    let held = units[0].items.first().unwrap();
    assert_eq!(held.id, pending.id);
    assert_eq!(held.revision, pending.revision);
    assert_eq!(held.state, State::Pending);
    assert_eq!(held.kind, pending.content.kind());
    plan.adopt_comparison(&units[0]);
    assert!(plan.tracker().current(&fixture.1));
    assert!(plan.tracker().reference_units().is_empty());

    let ordinary = knowledge::SourcePlan::default();
    let reply = ordinary.reply_measured(&fixture.1, "LTK正赛", None, Vec::new());
    assert!(reply.lines.is_empty());
    assert!(reply.learned_uses.is_empty());
    assert!(ordinary
        .tool_search(&fixture.1, "LTK正赛", None)
        .unwrap()
        .is_empty());
    assert!(ordinary
        .reference_preview(&fixture.1, "LTK正赛", None, false)
        .unwrap()
        .selected
        .is_empty());
    assert!(!references_current(
        &fixture.1,
        &[ItemUse {
            id: pending.id.clone(),
            revision: pending.revision,
            evidence_refs: pending.evidence.clone(),
        }],
        &Audience::Global,
        crate::storage::now(),
    ));
    command(
        &fixture.1,
        &command_for(&pending, commands::Decision::MarkSeen, None),
        &|| true,
    )
    .unwrap();
    assert!(plan.tracker().current(&fixture.1));
}

#[test]
fn adopted_pending_edits_reviews_and_rejection_invalidate_only_its_comparison() {
    for action in [
        commands::Decision::Accept,
        commands::Decision::Disable,
        commands::Decision::Reject,
        commands::Decision::Edit,
    ] {
        let fixture = TestStore::new("learned-comparison-current");
        let mut pending = item("li_pending", "LTK正赛", "周末举办", Vec::new());
        pending.state = State::Pending;
        save(&fixture.1, &pending);
        let plan = knowledge::SourcePlan::default();
        let units = plan.comparison_units(&fixture.1, "LTK正赛", None).unwrap();
        plan.adopt_comparison(&units[0]);
        let other = item("li_other", "其他赛事", "周二举办", Vec::new());
        save(&fixture.1, &other);
        assert!(plan.tracker().current(&fixture.1));
        let content = matches!(action, commands::Decision::Edit).then(|| {
            serde_json::json!({
                "subject": "LTK正赛",
                "statement": "改为周六举办",
                "qualifiers": ["仅本届"],
                "retrieval_phrases": []
            })
        });
        command(&fixture.1, &command_for(&pending, action, content), &|| {
            true
        })
        .unwrap();
        assert!(!plan.tracker().current(&fixture.1));
    }
}

#[test]
fn pending_comparison_respects_scope_expiry_and_source_binding() {
    let fixture = TestStore::new("learned-comparison-scope");
    let mut config = crate::test_support::config("local", 1);
    config.cluster.enabled = false;
    let mut config = serde_json::to_value(config).unwrap();
    config["bililive"]["room"] = serde_json::json!(7);
    fixture.1.write("config.json", config.clone()).unwrap();
    let domain = Domain::BiliRoom { room_id: 7 };
    let audience = Audience::Community {
        domain: domain.clone(),
    };
    let at = crate::storage::now();
    let mut current = item("li_current", "LTK正赛", "周末举办", Vec::new());
    current.state = State::Pending;
    current.created_at = at - 60;
    current.updated_at = at - 60;
    current.expires_at = Some(at + 60);
    current.audience = audience.clone();
    current.evidence[0].audience = audience.clone();
    let mut expired = current.clone();
    expired.id = "li_expired".into();
    expired.expires_at = Some(at - 1);
    let mut revoked = current.clone();
    revoked.id = "li_revoked".into();
    revoked.evidence[0].source = Source::Message {
        domain: domain.clone(),
        origin: Origin::BiliRoom {
            room_id: 7,
            binding: "retired_source".into(),
        },
        generation: 0,
        link_generation: 0,
        message_id: "message".into(),
        reply_to: None,
    };
    let mut disabled = current.clone();
    disabled.id = "li_disabled".into();
    disabled.state = State::Disabled;
    for value in [&current, &expired, &revoked, &disabled] {
        save(&fixture.1, value);
    }
    let rows = comparison_rows(&fixture.1, &audience, "LTK正赛", &["正赛".into()], 32).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].reference.id, current.id);
    assert!(comparison_rows(
        &fixture.1,
        &Audience::Global,
        "LTK正赛",
        &["正赛".into()],
        32,
    )
    .unwrap()
    .is_empty());
    assert!(!comparison_references_current(
        &fixture.1,
        &[rows[0].reference.clone()],
        &audience,
        at + 60,
    ));

    let plan = knowledge::SourcePlan::default().with_community(Some(&domain));
    let units = plan.comparison_units(&fixture.1, "LTK正赛", None).unwrap();
    assert_eq!(units.len(), 1);
    plan.adopt_comparison(&units[0]);
    assert!(plan.tracker().current(&fixture.1));
    config["bililive"]["room"] = serde_json::json!(8);
    fixture.1.write("config.json", config).unwrap();
    assert!(!plan.tracker().current(&fixture.1));
}

#[test]
fn comparison_retains_pending_accepted_and_different_qualifiers_without_collapsing_them() {
    let fixture = TestStore::new("learned-comparison-qualifiers");
    let accepted = item("li_accepted", "LTK正赛", "周末举办", vec!["仅本届".into()]);
    let mut pending = accepted.clone();
    pending.id = "li_pending".into();
    pending.state = State::Pending;
    let mut qualified = pending.clone();
    qualified.id = "li_qualified".into();
    qualified.content = Content::Fact {
        subject: "LTK正赛".into(),
        statement: "周末举办".into(),
        qualifiers: vec!["仅本届".into(), "下雨延期".into()],
        retrieval_phrases: Vec::new(),
        source_record: None,
    };
    for value in [&accepted, &pending, &qualified] {
        save(&fixture.1, value);
    }
    let units = knowledge::SourcePlan::default()
        .comparison_units(&fixture.1, "LTK正赛", None)
        .unwrap();
    assert_eq!(units.len(), 3);
    for expected in [&accepted, &pending, &qualified] {
        let found = units
            .iter()
            .filter_map(|unit| unit.items.first())
            .find(|item| item.id == expected.id)
            .unwrap();
        assert_eq!(found.kind, expected.content.kind());
        assert_eq!(found.state, expected.state);
    }
}

#[test]
fn comparison_uses_exact_fact_and_term_names_after_the_lexical_and_byte_prefixes() {
    let fixture = TestStore::new("learned-comparison-full-query");
    let accepted = item(
        "li_accepted",
        "LTK正赛",
        "周末举办",
        vec!["仅本届，下雨延期，具体日期未确认".into()],
    );
    let mut pending = accepted.clone();
    pending.id = "li_pending".into();
    pending.state = State::Pending;
    let mut accepted_term = item(
        "li_term_accepted",
        "星落阶段",
        "本届赛事中队伍最后争取积分的阶段",
        Vec::new(),
    );
    accepted_term.content = Content::Term {
        term: "星落阶段".into(),
        aliases: vec!["星落".into()],
        meaning: "本届赛事中队伍最后争取积分的阶段".into(),
        context: "仅本届LTK赛事，其他赛制不适用".into(),
    };
    let mut pending_term = accepted_term.clone();
    pending_term.id = "li_term_pending".into();
    pending_term.state = State::Pending;
    let unrelated = item("li_unrelated", "其他安排", "下周再议", Vec::new());
    let expected = [&accepted, &pending, &accepted_term, &pending_term];
    for value in expected.into_iter().chain([&unrelated]) {
        save(&fixture.1, value);
    }
    let lexical_prefix = (0..32)
        .map(|index| format!("filler_{index:02}_unrelated"))
        .collect::<Vec<_>>()
        .join(" ");
    let cases = [
        ("lexical prefix", lexical_prefix),
        ("multibyte prefix", "背景无关".repeat(1800)),
        ("empty lexical prefix", " ".repeat(600)),
    ];
    for (case, prefix) in cases {
        let query = format!("{prefix} LTK正赛 星落阶段");
        assert!(query.chars().count() <= 16000);
        let plan = knowledge::SourcePlan::default();
        let units = plan.comparison_units(&fixture.1, &query, None).unwrap();
        assert_eq!(units.len(), expected.len(), "{case}");
        for expected_item in expected {
            let found = units
                .iter()
                .find(|unit| {
                    unit.items
                        .first()
                        .is_some_and(|item| item.id == expected_item.id)
                })
                .unwrap_or_else(|| panic!("{case}: missing {}", expected_item.id));
            let found_item = found.items.first().unwrap();
            assert_eq!(found_item.kind, expected_item.content.kind(), "{case}");
            assert_eq!(found_item.state, expected_item.state, "{case}");
            assert_eq!(found_item.revision, expected_item.revision, "{case}");
            assert!(found.text.contains(&expected_item.content.text()), "{case}");
            plan.adopt_comparison(found);
        }
        assert!(plan.tracker().current(&fixture.1), "{case}");
    }
}

#[test]
fn comparison_without_lexical_terms_requires_an_exact_name_with_identifier_boundaries() {
    let fixture = TestStore::new("learned-comparison-exact-only");
    let mut term = item("li_term", "LTK", "赛事名", Vec::new());
    term.content = Content::Term {
        term: "LTK".into(),
        aliases: vec!["LTK-final".into()],
        meaning: "赛事名".into(),
        context: "仅当前赛季".into(),
    };
    save(&fixture.1, &term);
    for query in ["", "unrelated", "xLTKy", "LTK-finalized"] {
        assert!(
            comparison_rows(&fixture.1, &Audience::Global, query, &[], 32)
                .unwrap()
                .is_empty()
        );
    }
    let rows = comparison_rows(&fixture.1, &Audience::Global, "赛程 LTK-final", &[], 32).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].reference.id, term.id);
    assert_eq!(rows[0].text, term.content.text());
}
