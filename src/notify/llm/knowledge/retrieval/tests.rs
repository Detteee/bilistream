use super::super::{DocDraft, DocMeta, Scope};
use super::*;
use crate::notify::config::{KnowledgeSource, LlmConfig};
use crate::notify::test_support::TestStore;

fn document(store: &Store, title: &str, body: &str, kind: DocKind, scope: Scope) -> DocMeta {
    super::super::create_document(
        store,
        DocDraft {
            title: title.into(),
            filename: format!("{title}.md"),
            body: body.into(),
            kind,
            scope,
        },
    )
    .unwrap()
}

fn stale_publication_prefix(expired: bool) {
    use super::super::{documents, publication, replication};
    use crate::notify::assistant_operations::OperationKey;
    use crate::notify::llm::learned::{self, Content, Create};
    use crate::notify::scope::Audience;

    let temp = TestStore::new(if expired {
        "retrieval-expired-prefix"
    } else {
        "retrieval-revoked-prefix"
    });
    let receipt = learned::create(
        &temp.1,
        &Create {
            operation: OperationKey {
                epoch: 1,
                id: "source".into(),
            },
            content: Content::Fact {
                subject: "Beacon o7".into(),
                statement: "An archived event claim.".into(),
                qualifiers: Vec::new(),
                retrieval_phrases: Vec::new(),
                source_record: None,
            },
            audience: Audience::Global,
        },
        &|| true,
    )
    .unwrap();
    let source = learned::item_for_receipt(&temp.1, &receipt)
        .unwrap()
        .unwrap();
    let mut body = String::new();
    let mut spans = Vec::new();
    for index in 0..ADAPTER_LIMIT {
        let start = body.len();
        body.push_str(&format!("- Beacon o7 archived claim {index}.\n\n"));
        spans.push((start, body.len()));
    }
    let current = "Beacon o7 current statement requires a confirmed reservation for this event only; the archived material does not establish the current admission conditions.";
    body.push_str(current);
    let mut doc = document(&temp.1, "Schedule", &body, DocKind::Document, Scope::all());
    doc.publication = Some(lineage::record_id(&doc.id));
    replication::edit_with(&temp.1, |tx| -> Result<(), Error> {
        let publisher = publication::origin_in(tx).map_err(lineage::domain_error)?;
        let blocks = spans
            .iter()
            .enumerate()
            .map(|(index, &(start, end))| {
                let id = format!("block_{index}");
                let text_sha256 = lineage::digest(&body.as_bytes()[start..end]);
                lineage::Block {
                    start,
                    end,
                    text_sha256: text_sha256.clone(),
                    origin: lineage::Origin::Local {
                        entries: vec![lineage::EntryRef {
                            id: source.id.clone(),
                            revision: source.revision,
                        }],
                        root: lineage::RootOrigin {
                            publisher: publisher.clone(),
                            publication_reference: format!("{}__{id}", doc.id),
                            source_text_sha256: text_sha256,
                        },
                    },
                    id,
                    public_reviewed: true,
                    valid_from: None,
                    valid_until: expired.then(|| super::super::now_secs() - 1),
                }
            })
            .collect();
        publication::save_in(
            tx,
            &lineage::DocumentPublication {
                document_id: doc.id.clone(),
                document_revision: doc.revision,
                body_sha256: lineage::digest(body.as_bytes()),
                metadata_revision: 1,
                blocks,
                routes: Vec::new(),
            },
        )
        .map_err(lineage::domain_error)?;
        documents::restore(tx, &doc, &body)
    })
    .unwrap();
    if !expired {
        publication::tests::disable(&temp.1, &source);
    }

    // Prove both old adapters exhaust their shortlist before the authored tail.
    // There are no heading aliases or priority sources to rescue either query.
    let conn = super::super::open(&temp.1).unwrap();
    for (query, sql) in [
        (
            "Beacon",
            "SELECT c.block_id FROM chunks_fts JOIN chunks c ON c.id=chunks_fts.rowid WHERE chunks_fts MATCH ?1 AND c.doc_id=?2 ORDER BY chunks_fts.rank,c.id LIMIT 32",
        ),
        (
            "o7",
            "SELECT c.block_id FROM chunks c WHERE instr(c.normalized,?1)>0 AND c.doc_id=?2 ORDER BY c.doc_id,c.ordinal LIMIT 32",
        ),
    ] {
        let old = conn
            .prepare(sql)
            .unwrap()
            .query_map(params![query, doc.id], |row| row.get::<_, Option<String>>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(old.len(), ADAPTER_LIMIT, "{query}");
        assert!(old.iter().all(Option::is_some), "{query}: {old:?}");
        for purpose in [Purpose::Tool, Purpose::Reply] {
            let selected = select(&temp.1, &SourcePlan::default(), query, None, purpose)
                .unwrap()
                .into_selection();
            assert_eq!(selected.lines, [format!("[Schedule] {current}")]);
            assert_eq!(selected.document_uses.len(), 1);
            assert_eq!(selected.document_uses[0], lineage::DocumentUse::authored(&doc));
            assert!(lineage::uses_current(&temp.1, &selected.document_uses));
        }
    }
}

#[test]
fn expired_publication_prefix_cannot_hide_a_later_authored_unit() {
    stale_publication_prefix(true);
}

#[test]
fn revoked_publication_prefix_cannot_hide_a_later_authored_unit() {
    stale_publication_prefix(false);
}

#[test]
fn structured_ordinary_and_glossary_units_compete_in_the_same_selection() {
    let temp = TestStore::new("retrieval-union");
    let structured = document(
        &temp.1,
        "FAQ",
        "### Beacon\nBeacon needs a confirmed booking.",
        DocKind::Document,
        Scope::all(),
    );
    let ordinary = document(
        &temp.1,
        "Hours",
        "Beacon opens after eight.",
        DocKind::Document,
        Scope::all(),
    );
    let glossary = document(
        &temp.1,
        "Terms",
        "Beacon = the public evening event",
        DocKind::Glossary,
        Scope::all(),
    );
    let plan = SourcePlan::default();
    let selected = select(&temp.1, &plan, "Beacon", None, Purpose::Reply)
        .unwrap()
        .into_selection();
    for doc in [&structured, &ordinary, &glossary] {
        assert!(
            selected
                .document_uses
                .iter()
                .any(|used| used.document_id == doc.id),
            "{}: {:?}",
            doc.title,
            selected.lines
        );
    }
    assert!(selected.lines.join("\n").contains("confirmed booking"));
    assert!(selected.lines.join("\n").contains("opens after eight"));
}

#[test]
fn unicode_short_terms_and_cjk_are_searchable_without_word_substrings() {
    let temp = TestStore::new("retrieval-short");
    document(
        &temp.1,
        "Terms",
        "o7 = a salute\n露娜 = a local stage name\nOTBN = a named event",
        DocKind::Glossary,
        Scope::all(),
    );
    let plan = SourcePlan::default();
    for query in ["o7是什么意思", "露娜是谁", "ＯＴＢＮ"] {
        assert!(
            !select(&temp.1, &plan, query, None, Purpose::Tool)
                .unwrap()
                .units
                .is_empty(),
            "{query}"
        );
    }
    for query in ["book", "fo7suffix", "OTBNsuffix"] {
        assert!(
            select(&temp.1, &plan, query, None, Purpose::Tool)
                .unwrap()
                .units
                .is_empty(),
            "{query}"
        );
    }
}

#[test]
fn false_substrings_do_not_consume_the_document_candidate_limit() {
    let temp = TestStore::new("retrieval-substring-prefix");
    let mut body = (0..ADAPTER_LIMIT)
        .map(|index| format!("fo7suffix item {index}.\n\n"))
        .collect::<String>();
    body.push_str("o7 is a salute.");
    let doc = document(&temp.1, "Salute", &body, DocKind::Document, Scope::all());
    for purpose in [Purpose::Reply, Purpose::Tool] {
        let selected = select(&temp.1, &SourcePlan::default(), "o7", None, purpose)
            .unwrap()
            .into_selection();
        assert_eq!(selected.lines, ["[Salute] o7 is a salute."]);
        assert_eq!(
            selected.document_uses,
            [lineage::DocumentUse::authored(&doc)]
        );
        assert!(lineage::uses_current(&temp.1, &selected.document_uses));
    }
    assert!(select(
        &temp.1,
        &SourcePlan::default(),
        "o7suffix",
        None,
        Purpose::Tool
    )
    .unwrap()
    .units
    .is_empty());
}

#[test]
fn priority_intro_survives_the_merged_cap_in_runtime_and_preview() {
    let temp = TestStore::new("retrieval-priority-merged-cap");
    let body = ["o7", "needle"]
        .into_iter()
        .flat_map(|term| (0..ADAPTER_LIMIT).map(move |index| format!("{term} item {index}.\n\n")))
        .collect::<String>();
    document(&temp.1, "Matches", &body, DocKind::Document, Scope::all());
    let priority = document(
        &temp.1,
        "Priority",
        "Standing guidance.",
        DocKind::Document,
        Scope::all(),
    );
    let config = LlmConfig {
        knowledge_sources: Some(BTreeMap::from([(
            priority.id.clone(),
            KnowledgeSource {
                reply: KnowledgeReply::PriorityExcerpt,
                caption: false,
            },
        )])),
        ..Default::default()
    };
    let plan = SourcePlan::of(&config);
    let candidates = documents(&temp.1, &plan, "needle o7", None, Purpose::Reply).unwrap();
    assert_eq!(candidates.len(), 65);
    let selected = plan.reply_measured(&temp.1, "needle o7", None, Vec::new());
    let shown = preview(&temp.1, &plan, "needle o7", None, false).unwrap();
    assert!(selected
        .document_uses
        .iter()
        .any(|used| used.document_id == priority.id));
    assert!(shown
        .selected
        .iter()
        .any(|unit| unit.source_key == priority.id && unit.text.contains("Standing guidance.")));
    assert!(!shown
        .omitted
        .iter()
        .any(|unit| unit.source_key == priority.id));
    assert_eq!(
        selected.lines,
        shown
            .selected
            .iter()
            .map(|unit| unit.text.clone())
            .collect::<Vec<_>>()
    );
    assert!(selected.lines.len() <= 6);
    assert!(
        selected
            .lines
            .iter()
            .map(|line| line.chars().count())
            .sum::<usize>()
            <= REFERENCE_CHARS
    );
    assert!(lineage::uses_current(&temp.1, &selected.document_uses));
}

#[test]
fn priority_excerpt_is_reserved_alongside_other_relevant_sources() {
    let temp = TestStore::new("retrieval-priority");
    let priority = document(
        &temp.1,
        "Priority",
        "Important standing source introduction.",
        DocKind::Document,
        Scope::all(),
    );
    let normal = document(
        &temp.1,
        "Schedule",
        "Beacon starts at eight.",
        DocKind::Document,
        Scope::all(),
    );
    let config = LlmConfig {
        knowledge_sources: Some(BTreeMap::from([(
            priority.id.clone(),
            KnowledgeSource {
                reply: KnowledgeReply::PriorityExcerpt,
                caption: false,
            },
        )])),
        ..Default::default()
    };
    let plan = SourcePlan::of(&config);
    let selected = select(&temp.1, &plan, "Beacon", None, Purpose::Reply)
        .unwrap()
        .into_selection();
    assert!(selected
        .document_uses
        .iter()
        .any(|used| used.document_id == priority.id));
    assert!(selected
        .document_uses
        .iter()
        .any(|used| used.document_id == normal.id));
    assert!(selected.lines.len() <= 6);
    assert!(
        selected
            .lines
            .iter()
            .map(|line| line.chars().count())
            .sum::<usize>()
            <= REFERENCE_CHARS
    );
}

#[test]
fn fitting_skips_oversized_qualified_units_and_tracks_only_retained_sources() {
    let unit = |key: &str, text: String, score| Candidate {
        window_id: None,
        text,
        attribution: "fixture".into(),
        key: key.into(),
        score,
        priority: false,
        uses: vec![lineage::DocumentUse {
            document_id: key.into(),
            document_revision: 1,
            block_id: None,
            text_sha256: String::new(),
        }],
        learned_uses: Vec::new(),
        comparison_items: Vec::new(),
        pending_uses: Vec::new(),
        fragment: None,
    };
    let selected = pack(
        vec![
            unit("large", "long qualified claim".repeat(200), (50, 8)),
            unit(
                "short",
                "Complete short claim with qualifier.".into(),
                (4, 1),
            ),
        ],
        Purpose::Reply,
    )
    .into_selection();
    assert_eq!(selected.lines, ["Complete short claim with qualifier."]);
    assert_eq!(selected.document_uses.len(), 1);
    assert_eq!(selected.document_uses[0].document_id, "short");
    assert_eq!(selected.omissions[0].items, Some(1));
}

#[test]
fn packing_merges_citations_for_the_same_window_candidate_without_dropping_or_double_counting() {
    use crate::notify::llm::learned::{ComparisonUse, ItemUse, Kind, State};
    use crate::notify::scope::Audience;
    let cite = |id: &str| {
        (
            Audience::Global,
            ItemUse {
                id: id.into(),
                revision: 1,
                evidence_refs: Vec::new(),
            },
        )
    };
    let text = "Quoted original from the same window.";
    let candidate = |id: &str, score| Candidate {
        window_id: Some("win-shared".into()),
        text: text.into(),
        attribution: "fixture".into(),
        key: id.into(),
        score,
        priority: false,
        uses: Vec::new(),
        learned_uses: vec![cite(id)],
        comparison_items: vec![super::super::ComparisonItem {
            id: id.into(),
            revision: 1,
            state: State::Enabled,
            kind: Kind::Fact,
        }],
        pending_uses: vec![(
            Audience::Global,
            ComparisonUse {
                id: format!("pending_{id}"),
                revision: 1,
                state: State::Pending,
                evidence_refs: Vec::new(),
            },
        )],
        fragment: None,
    };
    let first = candidate("li_one", (10, 2));
    let second = candidate("li_two", (8, 1));
    let cost_once = Layout::Reply.cost(text, &[]);
    let candidates = vec![first.clone(), second, first];
    let selected = pack_layout(
        candidates.clone(),
        1,
        Layout::Reply.overhead() + cost_once,
        false,
        Layout::Reply,
    );
    assert_eq!(
        selected.units.len(),
        1,
        "the same window and text must merge into one candidate"
    );
    let unit = &selected.units[0];
    let ids = unit
        .learned_uses
        .iter()
        .map(|(_, used)| used.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["li_one", "li_two"]);
    assert_eq!(unit.reference_unit().references.len(), 2);
    assert_eq!(unit.pending_uses.len(), 2);
    assert_eq!(unit.comparison_items.len(), 2);
    assert_eq!(
        Layout::Reply.cost(&unit.text, &unit.comparison_items),
        cost_once
    );
    assert_eq!(selected.omitted.len(), 0);
    assert_eq!(selected.into_selection().learned_uses.len(), 2);
    let comparison = pack(candidates, Purpose::Comparison);
    assert_eq!(comparison.units.len(), 1);
    assert_eq!(comparison.units[0].comparison_items.len(), 2);
    assert_eq!(comparison.units[0].pending_uses.len(), 2);
}

#[test]
fn reference_budgets_measure_final_wrappers_and_comparison_escapes() {
    let candidate = |text: String| Candidate {
        window_id: None,
        text,
        attribution: "test".into(),
        key: "boundary".into(),
        score: (1, 1),
        priority: false,
        uses: Vec::new(),
        learned_uses: Vec::new(),
        comparison_items: Vec::new(),
        pending_uses: Vec::new(),
        fragment: None,
    };
    for (purpose, layout) in [
        (Purpose::Reply, Layout::Reply),
        (Purpose::Tool, Layout::Tool),
        (Purpose::Comparison, Layout::Comparison),
    ] {
        let fixed = layout.overhead() + layout.cost("", &[]);
        for size in [3599, 3600, 3601] {
            let text = "界".repeat(size - fixed);
            let selected = pack(vec![candidate(text)], purpose);
            if size > REFERENCE_CHARS {
                assert!(selected.units.is_empty());
                assert_eq!(selected.omitted[0].reason, OmissionReason::Oversize);
                continue;
            }
            assert_eq!(selected.units.len(), 1);
            let text = &selected.units[0].text;
            let actual = match purpose {
                Purpose::Reply => {
                    super::super::presentation::render_reply(std::slice::from_ref(text))
                        .chars()
                        .count()
                }
                Purpose::Tool => {
                    super::super::presentation::render_tool(std::slice::from_ref(text))
                        .chars()
                        .count()
                }
                _ => serde_json::to_string(&[super::super::presentation::Comparison {
                    text: text.clone(),
                    items: vec![],
                }])
                .unwrap()
                .chars()
                .count(),
            };
            assert_eq!(actual, size);
        }
    }
    let mut first = candidate("\"\\\n".repeat(580));
    first.window_id = Some("same-window".into());
    first.comparison_items.push(super::super::ComparisonItem {
        id: "li_first".into(),
        revision: 1,
        kind: super::super::super::learned::Kind::Fact,
        state: super::super::super::learned::State::Pending,
    });
    let mut second = first.clone();
    second.comparison_items[0].id = "li_second".into();
    let selected = pack(vec![first, second], Purpose::Comparison);
    assert!(
        selected.units.is_empty(),
        "escaped text and both revisions exceed the budget"
    );
    assert_eq!(selected.omitted[0].reason, OmissionReason::Oversize);
}

#[test]
fn scoped_sources_and_explicit_bili_grants_bound_every_adapter() {
    let temp = TestStore::new("retrieval-scope");
    let private = document(
        &temp.1,
        "Private",
        "### Needle\nOnly this group may read this.",
        DocKind::Document,
        Scope::local_ids(vec![7]),
    );
    let public = document(
        &temp.1,
        "Public",
        "Needle public statement.",
        DocKind::Document,
        Scope::all(),
    );
    let plan = SourcePlan::default();
    let selected = select(&temp.1, &plan, "Needle", Some(8), Purpose::Tool)
        .unwrap()
        .into_selection();
    assert!(selected
        .document_uses
        .iter()
        .all(|used| used.document_id != private.id));
    let bili = SourcePlan::for_bilibili(
        &LlmConfig::default(),
        BTreeMap::from([
            (public.id.clone(), KnowledgeSource::default()),
            (private.id, KnowledgeSource::default()),
        ]),
    );
    let selected = select(&temp.1, &bili, "Needle", Some(7), Purpose::Tool)
        .unwrap()
        .into_selection();
    assert!(selected
        .document_uses
        .iter()
        .all(|used| used.document_id == public.id));
}

#[test]
fn index_reads_do_not_rebuild_and_exact_adopted_document_changes_revoke() {
    let temp = TestStore::new("retrieval-refs");
    let chosen = document(
        &temp.1,
        "Chosen",
        "Beacon uses a reservation.",
        DocKind::Document,
        Scope::all(),
    );
    let unrelated = document(
        &temp.1,
        "Other",
        "Different topic.",
        DocKind::Document,
        Scope::all(),
    );
    let plan = SourcePlan::default();
    assert!(!plan.reply(&temp.1, "Beacon", None, Vec::new()).is_empty());
    let tracker = plan.tracker();
    super::super::save_document(
        &temp.1,
        &unrelated.id,
        unrelated.revision,
        DocDraft {
            title: unrelated.title,
            filename: unrelated.filename,
            body: "Unrelated edit.".into(),
            scope: Scope::all(),
            kind: DocKind::Document,
        },
    )
    .unwrap();
    assert!(tracker.current(&temp.1));
    super::super::save_document(
        &temp.1,
        &chosen.id,
        chosen.revision,
        DocDraft {
            title: chosen.title,
            filename: chosen.filename,
            body: "Beacon changed.".into(),
            scope: Scope::all(),
            kind: DocKind::Document,
        },
    )
    .unwrap();
    assert!(!tracker.current(&temp.1));
    let conn = super::super::open(&temp.1).unwrap();
    conn.execute(
        "DELETE FROM knowledge_meta WHERE name LIKE 'retrieval:%'",
        [],
    )
    .unwrap();
    assert!(select(&temp.1, &plan, "Beacon", None, Purpose::Tool).is_err());
    let count: u64 = conn
        .query_row(
            "SELECT count(*) FROM knowledge_meta WHERE name LIKE 'retrieval:%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 0, "selection must not migrate an old index");
}

#[test]
fn identical_qualified_units_keep_one_source_but_distinct_attributions_and_qualifiers_remain() {
    let temp = TestStore::new("retrieval-duplicates");
    let original = document(
        &temp.1,
        "Schedule",
        "The schedule is confirmed for this event only.",
        DocKind::Document,
        Scope::all(),
    );
    let duplicate = document(
        &temp.1,
        "Schedule",
        "The schedule is confirmed for this event only.",
        DocKind::Document,
        Scope::all(),
    );
    let attributed = document(
        &temp.1,
        "Operations",
        "The schedule is confirmed for this event only.",
        DocKind::Document,
        Scope::all(),
    );
    let qualified = document(
        &temp.1,
        "Schedule",
        "The schedule is tentative until the venue confirms.",
        DocKind::Document,
        Scope::all(),
    );
    let priority = SourcePlan::of(&LlmConfig {
        knowledge_sources: Some(BTreeMap::from([
            (
                original.id.clone(),
                KnowledgeSource {
                    reply: KnowledgeReply::PriorityExcerpt,
                    caption: false,
                },
            ),
            (
                duplicate.id.clone(),
                KnowledgeSource {
                    reply: KnowledgeReply::PriorityExcerpt,
                    caption: false,
                },
            ),
        ])),
        ..Default::default()
    });
    let preview = priority
        .reference_preview(&temp.1, "weather", None, false)
        .unwrap();
    assert_eq!(preview.selected.len(), 1);
    assert!(
        preview.omitted.is_empty(),
        "an identical unit consumes no additional budget"
    );
    let selected_priority = priority.reply_measured(&temp.1, "weather", None, Vec::new());
    assert_eq!(selected_priority.lines.len(), 1);
    assert!(selected_priority.omissions.is_empty());
    let plan = SourcePlan::default();
    let selected = plan.reply_measured(&temp.1, "schedule", None, Vec::new());
    assert_eq!(selected.lines.len(), 3);
    let used = selected
        .document_uses
        .iter()
        .map(|reference| reference.document_id.as_str())
        .collect::<std::collections::BTreeSet<_>>();
    assert!(used.contains(attributed.id.as_str()));
    assert!(used.contains(qualified.id.as_str()));
    assert_ne!(
        used.contains(original.id.as_str()),
        used.contains(duplicate.id.as_str())
    );
    let (chosen, omitted) = if used.contains(original.id.as_str()) {
        (original, duplicate)
    } else {
        (duplicate, original)
    };
    let edit = |doc: DocMeta| {
        super::super::save_document(
            &temp.1,
            &doc.id,
            doc.revision,
            DocDraft {
                title: doc.title,
                filename: doc.filename,
                body: "The schedule has changed.".into(),
                scope: doc.scope,
                kind: doc.kind,
            },
        )
        .unwrap();
    };
    edit(omitted);
    assert!(plan.tracker().current(&temp.1));
    edit(chosen);
    assert!(!plan.tracker().current(&temp.1));
}

#[test]
fn caption_selects_complete_qualified_tail_unit_with_independent_source_policy() {
    let temp = TestStore::new("retrieval-caption-tail");
    let complete = "OTBN 的本届成员是甲与乙；丙是替补，不表示三人同时上场。";
    let body = format!(
        "{}### OTBN\n{complete}\n\n## 来源说明\n基础资料：活动记录；未确认当前队伍。",
        "无关的历史活动记录。\n\n".repeat(1200)
    );
    let doc = document(&temp.1, "Roster", &body, DocKind::Document, Scope::all());
    let plan = SourcePlan::of(&LlmConfig {
        knowledge_sources: Some(BTreeMap::from([(
            doc.id.clone(),
            KnowledgeSource {
                reply: KnowledgeReply::Off,
                caption: true,
            },
        )])),
        ..Default::default()
    });
    assert!(plan.reply(&temp.1, "OTBN", None, Vec::new()).is_empty());
    let selected = plan.caption_measured(&temp.1, "ＯＴＢＮ");
    assert_eq!(selected.lines.len(), 1);
    assert!(selected.lines[0].contains(complete));
    assert!(selected.lines[0].contains("未确认当前队伍"));
    assert!(!selected.lines[0].contains('…'));
    assert!(selected.lines[0].chars().count() <= 480);
    assert_eq!(selected.document_uses[0].document_id, doc.id);
    assert_eq!(selected.document_uses[0].document_revision, doc.revision);
}

#[test]
fn learned_facts_share_document_pool_but_expression_examples_remain_separate_and_revocable() {
    use crate::notify::llm::learned::{self, Content, Create};
    use crate::notify::{assistant_operations::OperationKey, scope::Audience};
    let temp = TestStore::new("retrieval-learned-types");
    let create = |id: &str, content| {
        let receipt = learned::create(
            &temp.1,
            &Create {
                operation: OperationKey {
                    epoch: 1,
                    id: id.into(),
                },
                content,
                audience: Audience::Global,
            },
            &|| true,
        )
        .unwrap();
        learned::item_for_receipt(&temp.1, &receipt)
            .unwrap()
            .unwrap()
    };
    let fact = create(
        "fact",
        Content::Fact {
            subject: "Beacon".into(),
            statement: "A reservation is required.".into(),
            qualifiers: vec!["For this event only".into()],
            retrieval_phrases: vec![],
            source_record: None,
        },
    );
    let expression = create(
        "expression",
        Content::Expression {
            cue: "Beacon is starting".into(),
            reply: "Have a good evening!".into(),
            scene: "Greeting an arriving viewer".into(),
        },
    );
    document(
        &temp.1,
        "Hours",
        "Beacon opens after eight.",
        DocKind::Document,
        Scope::all(),
    );
    let plan = SourcePlan::default();
    let knowledge = plan.reply_measured(&temp.1, "Beacon", None, Vec::new());
    assert!(knowledge
        .lines
        .iter()
        .any(|line| line.contains("opens after eight")));
    assert!(knowledge
        .lines
        .iter()
        .any(|line| line.contains("For this event only")));
    assert!(knowledge
        .learned_uses
        .iter()
        .any(|(_, held)| held.id == fact.id));
    assert!(knowledge
        .lines
        .iter()
        .all(|line| !line.contains("Have a good evening")));
    let examples = plan.expression_measured(&temp.1, "Beacon");
    assert_eq!(examples.lines.len(), 1);
    assert!(examples.lines[0].contains("回复示例：Have a good evening!"));
    assert!(examples.lines[0].chars().count() <= 400);
    assert_eq!(examples.learned_uses[0].1.id, expression.id);
    let tracker = plan.tracker();
    assert!(tracker.current(&temp.1));
    let disable = serde_json::from_value(serde_json::json!({
        "operation": {"epoch":1,"id":"disable"},
        "id":expression.id,
        "expected_revision":expression.revision,
        "action":"disable",
        "content":null
    }))
    .unwrap();
    learned::command(&temp.1, &disable, &|| true).unwrap();
    assert!(!tracker.current(&temp.1));
}

#[test]
fn term_tool_uses_shared_selector_with_local_override_and_exact_document_revocation() {
    let temp = TestStore::new("retrieval-term-tool");
    document(
        &temp.1,
        "Global",
        "月桥 = 公共活动名称",
        DocKind::Glossary,
        Scope::all(),
    );
    let local = document(
        &temp.1,
        "Local",
        "月桥 = 本群称呼",
        DocKind::Glossary,
        Scope::local_ids(vec![7]),
    );
    let plan = SourcePlan::default();
    let selected = plan.term_lookup(&temp.1, "月桥", Some(7)).unwrap();
    assert_eq!(selected.len(), 1);
    assert!(selected[0].contains("本群称呼"));
    let tracker = plan.tracker();
    super::super::save_document(
        &temp.1,
        &local.id,
        local.revision,
        DocDraft {
            title: local.title,
            filename: local.filename,
            body: "# 停用：月桥 = 本群称呼".into(),
            kind: DocKind::Glossary,
            scope: Scope::local_ids(vec![7]),
        },
    )
    .unwrap();
    assert!(!tracker.current(&temp.1));
    assert!(SourcePlan::default()
        .term_lookup(&temp.1, "月桥", Some(7))
        .unwrap()
        .is_empty());
    assert!(SourcePlan::default()
        .term_lookup(&temp.1, "月桥", Some(8))
        .unwrap()[0]
        .contains("公共活动名称"));
}

#[test]
fn preview_reports_complete_selection_and_omissions_without_adopting_references() {
    let temp = TestStore::new("retrieval-preview");
    let large = document(
        &temp.1,
        "Large",
        &"Needle complete but oversized paragraph. ".repeat(100),
        DocKind::Document,
        Scope::all(),
    );
    let mut docs = Vec::new();
    for index in 0..7 {
        docs.push(document(
            &temp.1,
            &format!("Source{index}"),
            "Needle has a complete source.",
            DocKind::Document,
            Scope::all(),
        ));
    }
    let plan = SourcePlan::default();
    let tracker = plan.tracker();
    let before = super::super::replication::documents_stamp(&temp.1).unwrap();
    let preview = plan
        .reference_preview(&temp.1, "Needle", None, false)
        .unwrap();
    assert_eq!(preview.selected.len(), 6);
    assert!(preview
        .selected
        .iter()
        .all(|selected| selected.revision == Some(1) && selected.text.contains("complete source")));
    assert!(preview
        .omitted
        .iter()
        .any(|omission| omission.source_key == large.id
            && omission.reason == OmissionReason::Oversize));
    assert!(preview
        .omitted
        .iter()
        .any(|omission| omission.reason == OmissionReason::Budget));
    assert_eq!(
        before,
        super::super::replication::documents_stamp(&temp.1).unwrap()
    );
    let doc = docs
        .iter()
        .find(|doc| {
            preview
                .selected
                .iter()
                .any(|selected| selected.source_key == doc.id)
        })
        .unwrap();
    super::super::save_document(
        &temp.1,
        &doc.id,
        doc.revision,
        DocDraft {
            title: doc.title.clone(),
            filename: doc.filename.clone(),
            body: "Needle source changed.".into(),
            kind: DocKind::Document,
            scope: Scope::all(),
        },
    )
    .unwrap();
    assert!(
        tracker.current(&temp.1),
        "preview must not adopt selected references"
    );
    let conn = super::super::open(&temp.1).unwrap();
    conn.execute(
        "DELETE FROM knowledge_meta WHERE name=?1",
        [format!("retrieval:{}", large.id)],
    )
    .unwrap();
    let pending = plan
        .reference_preview(&temp.1, "Needle", None, false)
        .unwrap();
    assert!(pending.selected.is_empty());
    assert!(pending
        .omitted
        .iter()
        .any(|omission| omission.source_key == large.id
            && omission.reason == OmissionReason::IndexPending));
}
