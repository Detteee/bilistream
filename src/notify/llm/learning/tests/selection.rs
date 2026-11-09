use super::*;

fn scoped(seed: &str, kind: Kind, topic: &str, predicate: &str, text: &str) -> BatchDraft {
    let mut batch = draft(seed, text);
    let value = &mut batch.candidates[0].value;
    value.kind = kind;
    value.topic = topic.into();
    value.predicate = predicate.into();
    value.context.clear();
    value.audience = Audience::Community {
        domain: batch.guard.domain.clone(),
    };
    batch.evidence = vec![evidence("e1", seed)];
    batch.evidence[0].public_topic = false;
    batch.evidence[0].excerpt = text.into();
    batch
}

fn oldest_target(seed: &str, topic: &str, status: Status) -> BatchDraft {
    let mut target = (0..64)
        .map(|index| {
            scoped(
                seed,
                Kind::Knowledge,
                topic,
                &format!("target_{index}"),
                &format!("{topic} 应保留的知识，具体条件需要原语境。"),
            )
        })
        .min_by_key(|batch| batch.candidates[0].value.identity())
        .unwrap();
    target.candidates[0].value.status = status;
    target
}

#[test]
fn cjk_topic_fallback_reaches_reply_and_tool_after_full_question_misses_fts() {
    let temporary = Temp::new();
    let store = temporary.open();
    let wanted = learn(
        &store,
        scoped(
            "cjk_glossary",
            Kind::Glossary,
            "夜航员",
            "alias",
            "夜航员指青峰あおい，仅限本次夜间解谜活动",
        ),
    );
    for index in 0..40 {
        learn(
            &store,
            scoped(
                &format!("cjk_noise_{index}"),
                Kind::Glossary,
                &format!("无关词条{index}"),
                "meaning",
                "其他场景的独立含义",
            ),
        );
    }
    let query = "夜航员这个称呼这次指谁";
    let direct_hits: usize = knowledge::open(&store)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM learning_fts WHERE learning_fts MATCH ?1",
            [knowledge::fts_query(query)],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(direct_hits, 0);
    let selected = recall_kinds(
        &store,
        query,
        &wanted.value.audience,
        now(),
        &[Kind::Knowledge, Kind::Glossary],
        3,
    )
    .unwrap();
    assert_eq!(selected, std::slice::from_ref(&wanted));
    let plan = knowledge::SourcePlan::default().with_community(Some(&guard().domain));
    for hits in [
        plan.reply(&store, query, Some(7), Vec::new()),
        plan.tool_search(&store, query, Some(7)).unwrap(),
    ] {
        assert!(
            hits.iter().any(|line| line.contains(&wanted.value.text)),
            "{hits:?}"
        );
        assert!(hits.iter().map(|line| line.chars().count()).sum::<usize>() <= 1024);
    }
    assert!(recall(&store, query, &Audience::Global, now(), 8)
        .unwrap()
        .is_empty());
    assert!(recall_kinds(
        &store,
        query,
        &wanted.value.audience,
        now(),
        &[Kind::Episode],
        8
    )
    .unwrap()
    .is_empty());
    assert!(
        recall(&store, "今天天气如何", &wanted.value.audience, now(), 8)
            .unwrap()
            .is_empty()
    );
    assert!(recall(&store, "夜航员", &wanted.value.audience, now(), 8)
        .unwrap()
        .iter()
        .any(|entry| entry.id == wanted.id));
    reject_source(&store, &wanted.value.evidence_ids[0]).unwrap();
    assert!(recall(&store, query, &wanted.value.audience, now(), 8)
        .unwrap()
        .is_empty());
}

#[test]
fn topic_fallback_rejects_partial_ascii_short_topics_and_ineligible_records() {
    let temporary = Temp::new();
    let store = temporary.open();
    let at = now();
    let allowed = Audience::Community {
        domain: guard().domain,
    };
    for (index, kind, topic, status, expires) in [
        (0, Kind::Glossary, "AI", Status::Observed, None),
        (1, Kind::Glossary, "猫", Status::Observed, None),
        (2, Kind::Episode, "旧活动", Status::Observed, None),
        (3, Kind::Glossary, "待核词", Status::Candidate, None),
        (4, Kind::Glossary, "失效词", Status::Observed, Some(at + 1)),
        (5, Kind::Knowledge, "停用词", Status::Disabled, None),
        (6, Kind::Glossary, "Élan", Status::Observed, None),
    ] {
        let mut entry = scoped(
            &format!("topic_constraint_{index}"),
            kind,
            topic,
            "meaning",
            "有限场景说明",
        );
        entry.candidates[0].value.status = status;
        entry.candidates[0].value.expires_at = expires;
        learn(&store, entry);
    }
    for query in [
        "RAIL这个缩写如何解释",
        "小猫这个词为何出现",
        "旧活动这个话题怎么讲",
        "待核词这个词怎么解释",
        "失效词这个词怎么解释",
        "停用词这个词怎么解释",
    ] {
        assert!(
            recall(&store, query, &allowed, at + 2, 8)
                .unwrap()
                .is_empty(),
            "{query}"
        );
    }
    let selected = recall(&store, "élan这个称呼的由来", &allowed, at + 2, 8).unwrap();
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].value.topic, "Élan");
    let selected = recall(&store, "AI这个词怎么解释", &allowed, at + 2, 8).unwrap();
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].value.topic, "AI");
}

#[test]
fn topic_fallback_shares_the_primary_source_validation_candidate_budget() {
    let temporary = Temp::new();
    let store = temporary.open();
    let cutoff = now() + 60;
    let mut root = scoped(
        "fallback_source",
        Kind::Knowledge,
        "基础材料",
        "source",
        "有期限的来源材料",
    );
    root.candidates[0].value.expires_at = Some(cutoff);
    let source = learn(&store, root);
    let wanted = learn(
        &store,
        scoped(
            "fallback_allowed",
            Kind::Glossary,
            "夜航员",
            "alias",
            "夜航员仅指本次活动的角色",
        ),
    );
    let query = "夜航员这个称呼这次指谁";
    for index in 0..32 {
        let mut derivative = scoped(
            &format!("fallback_derived_{index}"),
            Kind::Knowledge,
            &format!("旧说法{index}"),
            "derived",
            query,
        );
        derivative.evidence = vec![Evidence {
            id: "e1".into(),
            source: Source::Knowledge {
                entry_id: source.id.clone(),
                revision: source.revision,
            },
            audience: source.value.audience.clone(),
            public_topic: false,
            observed_at: now(),
            occurred_at: None,
            excerpt: source.value.text.clone(),
        }];
        learn(&store, derivative);
        if index == 30 {
            let selected = recall_kinds(
                &store,
                query,
                &wanted.value.audience,
                cutoff,
                &[Kind::Knowledge, Kind::Glossary],
                3,
            )
            .unwrap();
            assert_eq!(selected, std::slice::from_ref(&wanted));
        }
    }
    assert!(recall_kinds(
        &store,
        query,
        &wanted.value.audience,
        cutoff,
        &[Kind::Knowledge, Kind::Glossary],
        3
    )
    .unwrap()
    .is_empty());
}

#[test]
fn typed_recall_filters_before_both_candidate_limits() {
    for topic in ["selectionneedle", "甲"] {
        let temporary = Temp::new();
        let store = temporary.open();
        let wanted = learn(
            &store,
            oldest_target("typed_target", topic, Status::Observed),
        );
        let mut inserted = 0;
        for index in 0..256 {
            let distractor = scoped(
                &format!("typed_noise_{index}"),
                Kind::Episode,
                topic,
                &format!("noise_{index}"),
                &format!("{topic} {topic} {topic} {topic}"),
            );
            if distractor.candidates[0].value.identity() <= wanted.id {
                continue;
            }
            learn(&store, distractor);
            inserted += 1;
            if inserted == 36 {
                break;
            }
        }
        assert_eq!(inserted, 36);
        let untyped = recall(&store, topic, &wanted.value.audience, now(), 8).unwrap();
        assert_eq!(untyped.len(), 8);
        assert!(untyped
            .iter()
            .all(|entry| entry.value.kind == Kind::Episode));
        let selected = recall_kinds(
            &store,
            topic,
            &wanted.value.audience,
            now(),
            &[Kind::Knowledge, Kind::Glossary],
            3,
        )
        .unwrap();
        assert_eq!(selected, [wanted]);
    }
}

#[test]
fn typed_recall_keeps_scope_status_expiry_and_source_constraints() {
    let temporary = Temp::new();
    let store = temporary.open();
    let cutoff = now() + 60;
    let wanted = learn(
        &store,
        scoped(
            "typed_allowed",
            Kind::Glossary,
            "selectionneedle",
            "meaning",
            "selectionneedle 正确含义",
        ),
    );
    for (index, status) in [Status::Candidate, Status::Disabled, Status::Retracted]
        .into_iter()
        .enumerate()
    {
        let mut excluded = scoped(
            &format!("typed_status_{index}"),
            Kind::Knowledge,
            "selectionneedle",
            &format!("status_{index}"),
            "selectionneedle 不可用内容",
        );
        excluded.candidates[0].value.status = status;
        learn(&store, excluded);
    }
    for future in [false, true] {
        let mut excluded = scoped(
            &format!("typed_time_{future}"),
            Kind::Knowledge,
            "selectionneedle",
            &format!("time_{future}"),
            "selectionneedle 时间范围不适用",
        );
        if future {
            excluded.candidates[0].value.valid_from = Some(cutoff + 1);
        } else {
            excluded.candidates[0].value.expires_at = Some(cutoff);
        }
        learn(&store, excluded);
    }
    let denied = scoped(
        "typed_denied",
        Kind::Knowledge,
        "selectionneedle",
        "denied_source",
        "selectionneedle 来源已拒绝",
    );
    let denied_source = denied.evidence[0].source_id();
    learn(&store, denied);
    reject_source(&store, &denied_source).unwrap();
    let mut other = scoped(
        "typed_other",
        Kind::Knowledge,
        "selectionneedle",
        "other_community",
        "selectionneedle 另一个社区的内容",
    );
    other.guard.domain = Domain::QqGroup {
        local_id: 8,
        binding: "b".repeat(64),
    };
    other.guard.source = Origin::QqGroup {
        local_id: 8,
        binding: "b".repeat(64),
    };
    other.candidates[0].value.audience = Audience::Community {
        domain: other.guard.domain.clone(),
    };
    other.evidence[0].audience = other.candidates[0].value.audience.clone();
    let Source::Message { origin, .. } = &mut other.evidence[0].source else {
        panic!("message evidence");
    };
    *origin = other.guard.source.clone();
    learn(&store, other);
    assert_eq!(
        recall_kinds(
            &store,
            "selectionneedle",
            &wanted.value.audience,
            cutoff,
            &[Kind::Knowledge, Kind::Glossary],
            8,
        )
        .unwrap(),
        [wanted]
    );
    assert!(recall_kinds(
        &store,
        "selectionneedle",
        &Audience::Global,
        cutoff,
        &[Kind::Knowledge, Kind::Glossary],
        8,
    )
    .unwrap()
    .is_empty());
}

#[test]
fn pending_topic_selection_precedes_recent_window_and_preserves_unicode() {
    let temporary = Temp::new();
    let store = temporary.open();
    let wanted = learn(
        &store,
        oldest_target("pending_target", "Äther", Status::Candidate),
    );
    let mut inserted = 0;
    for index in 0..256 {
        let mut distractor = scoped(
            &format!("pending_noise_{index}"),
            Kind::Knowledge,
            &format!("unrelated_{index}"),
            "pending",
            "另一个话题尚待核对",
        );
        distractor.candidates[0].value.status = Status::Candidate;
        if distractor.candidates[0].value.identity() <= wanted.id {
            continue;
        }
        learn(&store, distractor);
        inserted += 1;
        if inserted == 40 {
            break;
        }
    }
    assert_eq!(inserted, 40);
    let selected = comparison_candidates(
        &store,
        "现在继续讨论 äther 的说法",
        std::slice::from_ref(&wanted.value.audience),
        now(),
    )
    .unwrap();
    assert_eq!(selected, std::slice::from_ref(&wanted));
    assert!(recall(&store, "Äther", &wanted.value.audience, now(), 8)
        .unwrap()
        .is_empty());
    assert!(
        comparison_candidates(&store, "äther", &[Audience::Global], now())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn pending_matching_keeps_two_valid_results_and_target_revisions() {
    let temporary = Temp::new();
    let store = temporary.open();
    let cutoff = now() + 60;
    let mut allowed = Vec::new();
    for index in 0..3 {
        let mut candidate = scoped(
            &format!("pending_match_{index}"),
            Kind::Knowledge,
            "Äther",
            &format!("claim_{index}"),
            "Äther 尚待核实的说法",
        );
        candidate.candidates[0].value.status = Status::Candidate;
        allowed.push(learn(&store, candidate));
    }
    for invalid in ["expired", "future", "denied"] {
        let mut candidate = scoped(
            &format!("pending_{invalid}"),
            Kind::Knowledge,
            "Äther",
            invalid,
            "Äther 不适用的候选",
        );
        candidate.candidates[0].value.status = Status::Candidate;
        match invalid {
            "expired" => candidate.candidates[0].value.expires_at = Some(cutoff),
            "future" => candidate.candidates[0].value.valid_from = Some(cutoff + 1),
            _ => {}
        }
        let source = candidate.evidence[0].source_id();
        learn(&store, candidate);
        if invalid == "denied" {
            reject_source(&store, &source).unwrap();
        }
    }
    allowed.sort_by(|left, right| {
        right
            .updated_at
            .cmp(&left.updated_at)
            .then_with(|| right.id.cmp(&left.id))
    });
    let selected = comparison_candidates(
        &store,
        "äther 的资料",
        &[allowed[0].value.audience.clone()],
        cutoff,
    )
    .unwrap();
    assert_eq!(selected, allowed[..2]);
    assert!(selected.iter().all(|entry| entry.revision == 1));
}

#[test]
fn reply_and_tool_keep_curated_and_learned_hits_within_shared_budget() {
    let temporary = Temp::new();
    let store = temporary.open();
    let mut documents = Vec::new();
    for index in 0..3 {
        documents.push(
            knowledge::create_document(
                &store,
                knowledge::DocDraft {
                    title: format!("资料{index}"),
                    filename: format!("source{index}.md"),
                    body: format!(
                        "selectionneedle 人工资料{index}，{}。",
                        "保留资料限定".repeat(12)
                    ),
                    scope: knowledge::Scope::local_ids(vec![7]),
                    kind: knowledge::DocKind::Document,
                },
            )
            .unwrap(),
        );
    }
    let wanted = learn(
        &store,
        scoped(
            "mixed_knowledge",
            Kind::Knowledge,
            "selectionneedle",
            "current_detail",
            "selectionneedle 最新学习补充",
        ),
    );
    let plan = knowledge::SourcePlan::default().with_community(Some(&guard().domain));
    for selected in [
        plan.reply(&store, "selectionneedle", Some(7), Vec::new()),
        plan.tool_search(&store, "selectionneedle", Some(7))
            .unwrap(),
    ] {
        assert_eq!(selected.len(), 3);
        assert!(
            selected.iter().any(|line| line.contains("人工资料")),
            "{selected:?}"
        );
        assert!(
            selected
                .iter()
                .any(|line| line.contains(&wanted.value.text)),
            "{selected:?}"
        );
        assert!(
            selected
                .iter()
                .map(|line| line.chars().count())
                .sum::<usize>()
                <= 1024
        );
    }
    let other = knowledge::SourcePlan::default();
    assert!(other
        .reply(&store, "selectionneedle", Some(8), Vec::new())
        .is_empty());
    let plan = knowledge::SourcePlan::default().with_community(Some(&guard().domain));
    let selected = plan.reply_measured(&store, "selectionneedle", Some(7), Vec::new());
    let chosen = &selected.document_uses[0].document_id;
    let untouched = documents
        .iter()
        .find(|document| {
            !selected
                .document_uses
                .iter()
                .any(|used| used.document_id == document.id)
        })
        .unwrap();
    let edit = |document: &knowledge::DocMeta| {
        knowledge::save_document(
            &store,
            &document.id,
            document.revision,
            knowledge::DocDraft {
                title: document.title.clone(),
                filename: document.filename.clone(),
                body: "selectionneedle 资料已修改".into(),
                scope: document.scope.clone(),
                kind: document.kind,
            },
        )
        .unwrap();
    };
    assert!(plan.tracker().current(&store));
    edit(untouched);
    assert!(plan.tracker().current(&store));
    edit(
        documents
            .iter()
            .find(|document| &document.id == chosen)
            .unwrap(),
    );
    assert!(!plan.tracker().current(&store));
}
