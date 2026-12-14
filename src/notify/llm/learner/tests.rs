use super::*;
use crate::notify::{
    config::{LlmModel, NotifyConfig, Provider},
    groups, store,
    test_support::TestStore,
};
use serde_json::{json, Value};
use std::sync::atomic::AtomicUsize;

#[path = "live.rs"]
mod live;

#[path = "refinement.rs"]
mod refinement;

#[path = "diagnostic_tests.rs"]
mod diagnostic_tests;

#[path = "failure_tests.rs"]
mod failure_tests;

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

fn setup(
    label: &str,
) -> (
    TestStore,
    crate::notify::config::LlmConfig,
    memory_binding::MemoryBinding,
) {
    let temp = TestStore::new(label);
    knowledge::replication::edit_accounting_with(&temp.1, storage::initialize_fresh_in).unwrap();
    let mut notify = NotifyConfig {
        enabled: true,
        ..Default::default()
    };
    notify.qq.app_id = "123456789".into();
    notify.llm.enabled = true;
    store::save_config(&temp.1, &notify, None).unwrap();
    groups::discovered(&temp.1, "group_a", 1, "test_node").unwrap();
    let roster = groups::load(&temp.1).unwrap();
    groups::save_changes(
        &temp.1,
        roster.revision,
        groups::RosterEdit {
            enabled: &[(1, true)],
            assistant: &[(1, true)],
            rename: None,
        },
        "test_node",
        2,
    )
    .unwrap();
    let binding = memory_binding::snapshot(&temp.1, memory::Scope::Group(1), (0, 0, 0, 0)).unwrap();
    (temp, notify.llm, binding)
}
fn line(id: usize, text: &str) -> super::super::room::LogLine {
    super::super::room::LogLine::member(
        crate::storage::now(),
        Some("member_a"),
        text,
        false,
        false,
        format!("message_{id}"),
    )
}
fn window(
    store: &Store,
    binding: &memory_binding::MemoryBinding,
    lines: Vec<super::super::room::LogLine>,
) -> memory::ConsolidationWindow {
    memory::ConsolidationWindow {
        now: crate::storage::now(),
        received: lines.len() as u64,
        captured: lines.len() as u64,
        log: lines,
        context: vec![],
        speakers: Default::default(),
        dropped: 0,
        input_binding: Some(input::binding_key(store, binding).unwrap()),
        consumed: Default::default(),
        admitted: Default::default(),
    }
}
fn proposal(quote: &str) -> Value {
    json!({"kind":"fact","content":{"subject":"测试活动","statement":"周六举办","qualifiers":["雨天延期"],"retrieval_phrases":[]},"sources":[{"id":"m0","quote":quote}],"replaces":null})
}
fn prepared(lines: Vec<super::super::room::LogLine>) -> extract::Prepared {
    let domain = crate::notify::scope::Domain::BiliRoom { room_id: 1 };
    extract::Prepared {
        epoch: 1,
        maximum: 8,
        comparison: vec![],
        targets: vec![],
        required: Default::default(),
        background: vec![],
        lines: lines
            .iter()
            .enumerate()
            .map(|(index, line)| extract::InputLine {
                id: format!("m{index}"),
                text: line.text.clone(),
                speaker: line.speaker.label(),
                display_name: line.observed_name.as_ref().map(|name| name.value.clone()),
                reply_to: line.reply_to.as_ref().and_then(|id| {
                    lines
                        .iter()
                        .position(|line| &line.msg_id == id)
                        .map(|index| format!("m{index}"))
                }),
                source: learned::Source::Message {
                    domain: domain.clone(),
                    origin: Origin::BiliRoom {
                        room_id: 1,
                        binding: hash_json(&("bilistream-bili-origin-v1", 1u64)),
                    },
                    generation: 0,
                    link_generation: 0,
                    message_id: line.msg_id.clone(),
                    reply_to: line.reply_to.clone(),
                },
                at: line.at,
                context: line.relay_context.clone(),
            })
            .collect(),
    }
}
#[test]
fn invalid_neighbor_does_not_discard_supported_claim_and_quote_is_exact() {
    let text = "测试活动周六举办，雨天延期";
    let prepared = prepared(vec![line(0, text)]);
    let audience = Audience::Community {
        domain: crate::notify::scope::Domain::BiliRoom { room_id: 1 },
    };
    let parsed = extract::parse(
        &json!({"proposals":[proposal(text),proposal("捏造证据"),{"invalid":true}],"lookup":null})
            .to_string(),
        &prepared,
        &audience,
        crate::storage::now(),
    )
    .unwrap();
    assert_eq!(parsed.proposals.len(), 1);
    assert_eq!(parsed.diagnostics.rejected_count(), 2);
    assert_eq!(parsed.diagnostics.candidates, 3);
    assert_eq!(parsed.diagnostics.validated, 1);
    assert_eq!(
        parsed.diagnostics.rejected[&diagnostics::Rejection::Shape],
        1
    );
    assert_eq!(
        parsed.diagnostics.rejected[&diagnostics::Rejection::Quote],
        1
    );
    assert!(extract::parse("[]", &prepared, &audience, crate::storage::now()).is_err());
}
#[test]
fn expression_requires_platform_reply_relationship() {
    let audience = Audience::Community {
        domain: crate::notify::scope::Domain::BiliRoom { room_id: 1 },
    };
    let value = json!({"proposals":[{"kind":"expression","content":{"cue":"在哪里","reply":"在入口等你","scene":"约定见面"},"sources":[{"id":"m0","quote":"在哪里"},{"id":"m1","quote":"在入口等你"}],"replaces":null}],"lookup":null});
    let lines = vec![line(0, "在哪里"), line(1, "在入口等你")];
    assert!(extract::parse(
        &value.to_string(),
        &prepared(lines.clone()),
        &audience,
        crate::storage::now()
    )
    .unwrap()
    .proposals
    .is_empty());
    let paired = vec![
        lines[0].clone(),
        lines[1].clone().with_reply_to(Some("message_0".into())),
    ];
    assert_eq!(
        extract::parse(
            &value.to_string(),
            &prepared(paired),
            &audience,
            crate::storage::now()
        )
        .unwrap()
        .proposals
        .len(),
        1
    );
}
#[test]
fn nearby_public_subject_does_not_authorize_private_term_export() {
    let temp = TestStore::new("learner-private-term");
    let identities = identities::Snapshot::read(&temp.1).unwrap();
    let lookup = extract::LookupNeed {
        term: "群内称呼".into(),
        source_refs: vec!["m0".into()],
    };
    assert!(extract::lookup_subject(&lookup, &["公开游戏".into()], &identities).is_none());
    let authorized = extract::LookupNeed {
        term: "公开游戏".into(),
        source_refs: vec!["m0".into()],
    };
    assert_eq!(
        extract::lookup_subject(&authorized, &["公开游戏".into()], &identities),
        Some("公开游戏".into())
    );
}
fn run_draft(binding: &memory_binding::MemoryBinding, origin: Origin, seed: &str) -> storage::Run {
    storage::Run {
        id: format!("lr_{}", hash_json(seed)),
        origin,
        domain: binding.domain.clone(),
        audience: Audience::Community {
            domain: binding.domain.clone(),
        },
        started_at: crate::storage::now(),
        finished_at: None,
        outcome: storage::Outcome::Running,
        failure_reason: None,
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
        epoch: 1,
        generation: 0,
        link_generation: 0,
        event_keys: vec![hash_json(seed)],
        permission_digest: hash_json(seed),
        reserved_slots: 0,
        reserved_bytes: 0,
        reserved_source_bytes: 0,
    }
}
#[test]
fn reservations_precede_spend_and_reset_preserves_attempt_budget() {
    let (temp, mut config, binding) = setup("learner-reserved-capacity");
    config.learning.model_attempts_per_hour = 1;
    let origin = memory_binding::origin_for_scope(&temp.1, binding.source_scope).unwrap();
    let draft = run_draft(&binding, origin.clone(), "first");
    let held = storage::begin(&temp.1, draft, &config.learning, &|| true).unwrap();
    assert_eq!(held.reserved_slots, 8);
    assert!(storage::begin(
        &temp.1,
        run_draft(&binding, origin.clone(), "second"),
        &config.learning,
        &|| true
    )
    .is_err());
    storage::attempt(
        &temp.1,
        &held.id,
        storage::AttemptKind::Model,
        &config.learning,
        &|| true,
    )
    .unwrap();
    knowledge::replication::edit_accounting_with(&temp.1, storage::reset_in).unwrap();
    let old = storage::get_in(&knowledge::open(&temp.1).unwrap(), &held.id)
        .unwrap()
        .unwrap();
    assert_eq!(old.model_attempts, 1);
    assert_eq!(old.reserved_slots, 0);
    assert_eq!(old.outcome, storage::Outcome::Revoked);
    let mut draft = run_draft(&binding, origin, "after_reset");
    draft.epoch = 2;
    let next = storage::begin(&temp.1, draft, &config.learning, &|| true).unwrap();
    assert!(storage::attempt(
        &temp.1,
        &next.id,
        storage::AttemptKind::Model,
        &config.learning,
        &|| true
    )
    .is_err());
}

#[test]
fn deadline_elapsed_before_writeback_does_not_discard_a_current_proposal() {
    let (temp, config, binding) = setup("learner-expiry-during-writeback");
    let origin = memory_binding::origin_for_scope(&temp.1, binding.source_scope).unwrap();
    let mut draft = run_draft(&binding, origin.clone(), "expires_before_commit");
    draft.reserved_source_bytes = learned::source_record::MAX_WINDOW_BYTES;
    let run = storage::begin(&temp.1, draft, &config.learning, &|| true).unwrap();
    storage::attempt(
        &temp.1,
        &run.id,
        storage::AttemptKind::Model,
        &config.learning,
        &|| true,
    )
    .unwrap();
    let observed_at = run.started_at - 1;
    let current = learned::Proposal {
        source_window: None,
        content: learned::Content::Fact {
            subject: "测试活动".into(),
            statement: "本周比赛安排在周六".into(),
            qualifiers: vec![],
            retrieval_phrases: vec![],
            source_record: None,
        },
        audience: run.audience.clone(),
        evidence: vec![learned::Evidence {
            source: learned::Source::Message {
                origin,
                domain: run.domain.clone(),
                generation: run.generation,
                link_generation: run.link_generation,
                message_id: "fixture_message".into(),
                reply_to: None,
            },
            audience: run.audience.clone(),
            observed_at,
            excerpt: "本周比赛安排在周六".into(),
            context: None,
        }],
        expires_at: None,
        replaces: None,
    }
    .with_synthetic_source(run.epoch);
    let expired = learned::Proposal {
        expires_at: Some(run.started_at),
        ..current.clone()
    };
    learned::validate_proposal(&expired, observed_at).unwrap();
    let finished = storage::finish(
        &temp.1,
        &run.id,
        &[expired, current],
        diagnostics::Diagnostics {
            candidates: 2,
            validated: 2,
            ..Default::default()
        },
        &|| true,
    )
    .unwrap();
    assert_eq!(finished.outcome, storage::Outcome::Proposed);
    assert_eq!(finished.pending_ids.len(), 1);
    assert_eq!(finished.reserved_slots, 0);
    let diagnostics = finished.diagnostics.as_ref().unwrap();
    assert_eq!(diagnostics.skipped[&diagnostics::StorageSkip::Expired], 1);
    assert_eq!(diagnostics.proposed, 1);
    let page = learned::catalogue(&temp.1, &learned::Query::default()).unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].id, finished.pending_ids[0]);
    assert_eq!(page.items[0].expires_at, None);
}

#[tokio::test]
async fn real_model_boundary_creates_pending_fact_and_replay_spends_nothing() {
    crate::install_crypto_provider();
    let (temp, config, binding) = setup("learner-pending-runtime");
    let seen = Arc::new(AtomicUsize::new(0));
    let copy = Arc::clone(&seen);
    let text = "测试活动周六举办，雨天延期";
    let body = json!({"proposals":[proposal(text)],"lookup":null}).to_string();
    let app=axum::Router::new().route("/chat/completions",axum::routing::post(move ||{let copy=Arc::clone(&copy);let body=body.clone();async move{copy.fetch_add(1,Ordering::SeqCst);axum::Json(json!({"choices":[{"message":{"role":"assistant","content":body},"finish_reason":"stop"}]}))}}));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let routes = vec![Route::new(
        &Provider::default(),
        super::super::LlmProvider::new("test", &base, "test_key"),
        LlmModel {
            id: "test_model".into(),
            ..Default::default()
        },
    )];
    let window = window(&temp.1, &binding, vec![line(0, text)]);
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
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    let page = learned::catalogue(&temp.1, &learned::Query::default()).unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].state, learned::State::Pending);
    let runs = storage::catalogue(&temp.1, &storage::Query::default()).unwrap();
    assert_eq!(runs.items.len(), 1);
    assert_eq!(runs.items[0].model_attempts, 1);
    assert_eq!(runs.items[0].outcome, storage::Outcome::Proposed);
    let diagnostics = runs.items[0].diagnostics.as_ref().unwrap();
    assert_eq!(
        (
            diagnostics.candidates,
            diagnostics.validated,
            diagnostics.proposed
        ),
        (1, 1, 1)
    );
    server.abort();
}
#[tokio::test]
async fn failed_dispatched_admission_is_not_replayed() {
    crate::install_crypto_provider();
    let (temp, config, binding) = setup("learner-failed-replay");
    let seen = Arc::new(AtomicUsize::new(0));
    let copy = Arc::clone(&seen);
    let app=axum::Router::new().route("/chat/completions",axum::routing::post(move ||{let copy=Arc::clone(&copy);async move{copy.fetch_add(1,Ordering::SeqCst);(axum::http::StatusCode::OK,axum::Json(json!({"choices":[{"message":{"role":"assistant","content":"invalid_json"},"finish_reason":"stop"}]})))}}));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let routes = vec![Route::new(
        &Provider::default(),
        super::super::LlmProvider::new("test", &base, "test_key"),
        LlmModel {
            id: "test_model".into(),
            ..Default::default()
        },
    )];
    let window = window(&temp.1, &binding, vec![line(0, "测试术语：有具体解释")]);
    let http = complete::client();
    let request = || Request {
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
    };
    assert!(run(request()).await.is_err());
    assert!(window.consumed.load(Ordering::Acquire));
    run(request()).await.unwrap();
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    let runs = storage::catalogue(&temp.1, &storage::Query::default()).unwrap();
    assert_eq!(runs.items[0].outcome, storage::Outcome::Failed);
    assert_eq!(
        serde_json::to_value(&runs.items[0]).unwrap()["failure_reason"],
        "response_json"
    );
    assert_eq!(runs.items[0].reserved_slots, 0);
    assert!(runs.items[0].diagnostics.is_none());
    server.abort();
}

fn term(index: usize) -> learned::Proposal {
    learned::Proposal {
        source_window: None,
        content: learned::Content::Term {
            term: format!("测试术语{index}"),
            aliases: vec![],
            meaning: "明确的示例定义".into(),
            context: "测试".into(),
        },
        audience: Audience::Global,
        evidence: vec![learned::Evidence {
            source: learned::Source::Web {
                url: "https://example.org/source".into(),
                provider: "test_provider".into(),
            },
            audience: Audience::Global,
            observed_at: crate::storage::now(),
            excerpt: "明确的示例定义".into(),
            context: None,
        }],
        replaces: None,
        expires_at: None,
    }
}

fn stage_terms(store: &Store, count: usize) {
    knowledge::replication::edit_with(store, |tx| {
        for index in 0..count {
            learned::propose_in(store, tx, &term(index), crate::storage::now())?;
        }
        Ok::<_, crate::notify::assistant_error::Error>(())
    })
    .unwrap();
}

#[test]
fn the_last_review_slot_is_reserved_until_the_run_finishes() {
    let (temp, config, binding) = setup("learner-near-capacity");
    stage_terms(&temp.1, learned::MAX_PENDING - 1);
    let origin = memory_binding::origin_for_scope(&temp.1, binding.source_scope).unwrap();
    let held = storage::begin(
        &temp.1,
        run_draft(&binding, origin, "reserved_last"),
        &config.learning,
        &|| true,
    )
    .unwrap();
    assert_eq!(held.reserved_slots, 1);
    let activity = || storage::catalogue(&temp.1, &Default::default()).unwrap();
    let page = activity();
    assert_eq!(page.latest_at, Some(held.started_at));
    assert_eq!(
        (
            page.queue.terms,
            page.queue.reserved,
            page.queue.available()
        ),
        (learned::MAX_PENDING - 1, 1, 0)
    );
    let other = Origin::BiliRoom {
        room_id: 2,
        binding: hash_json(&("bilistream-bili-origin-v1", 2u64)),
    };
    assert!(matches!(
        storage::begin(
            &temp.1,
            run_draft(&binding, other, "competing"),
            &config.learning,
            &|| true
        ),
        Err(crate::notify::assistant_error::Error::Capacity(
            "learning_review_queue"
        ))
    ));
    storage::attempt(
        &temp.1,
        &held.id,
        storage::AttemptKind::Model,
        &config.learning,
        &|| true,
    )
    .unwrap();
    storage::finish(
        &temp.1,
        &held.id,
        &[term(learned::MAX_PENDING)],
        diagnostics::Diagnostics {
            candidates: 1,
            validated: 1,
            ..Default::default()
        },
        &|| true,
    )
    .unwrap();
    let queue = activity().queue;
    assert_eq!(
        (queue.terms, queue.reserved, queue.available()),
        (learned::MAX_PENDING, 0, 0)
    );
}

#[test]
fn physical_fallbacks_share_two_attempt_limit_and_budget_conversion_is_exact() {
    let (temp, config, binding) = setup("learner-physical-attempts");
    let origin = memory_binding::origin_for_scope(&temp.1, binding.source_scope).unwrap();
    let held = storage::begin(
        &temp.1,
        run_draft(&binding, origin, "attempts"),
        &config.learning,
        &|| true,
    )
    .unwrap();
    for _ in 0..2 {
        storage::attempt(
            &temp.1,
            &held.id,
            storage::AttemptKind::Model,
            &config.learning,
            &|| true,
        )
        .unwrap();
    }
    assert!(storage::attempt(
        &temp.1,
        &held.id,
        storage::AttemptKind::Model,
        &config.learning,
        &|| true
    )
    .is_err());
    let current = storage::get_in(&knowledge::open(&temp.1).unwrap(), &held.id)
        .unwrap()
        .unwrap();
    assert_eq!(current.model_attempts, 2);
}

#[test]
fn explicit_reply_units_are_never_split_at_window_capacity() {
    let mut buffer = input::Buffer::default();
    for id in 0..63 {
        buffer.push(
            line(id, "测试术语：各条均有明确解释"),
            crate::storage::now(),
        );
    }
    buffer.push(line(63, "在哪见面"), crate::storage::now());
    buffer.push(
        line(64, "入口见").with_reply_to(Some("message_63".into())),
        crate::storage::now(),
    );
    let first = buffer.seal(crate::storage::now()).unwrap();
    assert_eq!(first.len(), 63);
    assert!(!first.iter().any(|line| line.msg_id == "message_63"));
    buffer.consume(&first);
    let pair = buffer.seal(crate::storage::now() + 91).unwrap();
    assert_eq!(pair.len(), 2);
    assert_eq!(pair[1].reply_to.as_deref(), Some("message_63"));
}

#[test]
fn late_operational_classification_revokes_buffered_evidence() {
    let mut buffer = input::Buffer::default();
    buffer.push(line(0, "测试命令：检查状态"), crate::storage::now());
    assert_eq!(buffer.pending(), 1);
    buffer.push(
        line(0, "测试命令：检查状态").with_operation(true),
        crate::storage::now(),
    );
    assert_eq!(buffer.pending(), 0);
    assert_eq!(buffer.dropped, 1);
}

#[test]
fn operational_first_observation_cannot_be_promoted_by_a_weaker_duplicate() {
    let mut buffer = input::Buffer::default();
    let at = crate::storage::now();
    for first in [
        line(0, "测试命令：检查状态").with_operation(true),
        super::super::room::LogLine::other_bot(at, "测试命令：检查状态", "message_1"),
    ] {
        buffer.push(first.clone(), at);
        let mut weaker = line(0, "测试命令：检查状态");
        weaker.msg_id = first.msg_id;
        buffer.push(weaker, at + 1);
    }
    assert_eq!(buffer.pending(), 0);
    assert_eq!(buffer.received, 0);
    assert!(buffer.seal(at + 91).is_none());
    // A deny identity has the same bounded lifetime as raw observation input.
    buffer.push(line(0, "测试术语：过期后新观察"), at + 601);
    assert_eq!(buffer.pending(), 1);
}

#[test]
fn equal_comparison_text_retains_only_the_occurrence_actually_shown() {
    use crate::notify::config::{KnowledgeReply, KnowledgeSource};

    let (temp, _, _) = setup("learner-comparison-occurrences");
    let text = "同一段完整的比较资料。".repeat(180);
    let first = knowledge::create_document(
        &temp.1,
        knowledge::DocDraft {
            title: "比较资料一".into(),
            filename: "one.md".into(),
            body: "第一份比较资料：一个完整的结论。".into(),
            scope: knowledge::Scope::all(),
            kind: knowledge::DocKind::Document,
        },
    )
    .unwrap();
    let second = knowledge::create_document(
        &temp.1,
        knowledge::DocDraft {
            title: "比较资料二".into(),
            filename: "two.md".into(),
            body: "第二份比较资料：另一个完整的结论。".into(),
            scope: knowledge::Scope::all(),
            kind: knowledge::DocKind::Document,
        },
    )
    .unwrap();
    let units: Vec<_> = [&first, &second]
        .into_iter()
        .enumerate()
        .map(|(ordinal, meta)| {
            let mut source_plan = knowledge::SourcePlan::default();
            source_plan.sources = Some(
                [&first, &second]
                    .into_iter()
                    .map(|source| {
                        (
                            source.id.clone(),
                            KnowledgeSource {
                                reply: if source.id == meta.id {
                                    KnowledgeReply::OnDemand
                                } else {
                                    KnowledgeReply::Off
                                },
                                caption: false,
                            },
                        )
                    })
                    .collect(),
            );
            let mut selected = source_plan
                .comparison_units(&temp.1, "比较资料", None)
                .unwrap();
            assert_eq!(selected.len(), 1);
            let mut selection = selected.pop().unwrap();
            selection.text = text.clone();
            extract::ComparisonUnit { ordinal, selection }
        })
        .collect();
    let mut prepared = prepared(vec![line(0, "测试术语：有具体解释")]);
    prepared.comparison = units
        .iter()
        .map(|unit| extract::Comparison {
            text: unit.selection.text.clone(),
            items: unit.selection.items.clone(),
        })
        .collect();
    extract::fit(&mut prepared, &[]).unwrap();
    assert_eq!(prepared.comparison.len(), 1);
    assert_eq!(prepared.comparison[0].text, text);
    let plan = knowledge::SourcePlan::default();
    extract::adopt_comparison(&mut prepared, &plan, units);
    assert!(prepared.targets.is_empty());
    assert!(plan.tracker().current(&temp.1));
    knowledge::delete(&temp.1, &second.id).unwrap();
    assert!(plan.tracker().current(&temp.1));
    knowledge::delete(&temp.1, &first.id).unwrap();
    assert!(!plan.tracker().current(&temp.1));
}

#[test]
fn comparison_targets_require_an_adopted_enabled_item_at_its_shown_revision() {
    use crate::notify::assistant_operations::OperationKey;

    let (temp, _, _) = setup("learner-comparison-targets");
    let receipt = learned::create(
        &temp.1,
        &learned::Create {
            operation: OperationKey {
                epoch: 1,
                id: "enabled_comparison".into(),
            },
            content: learned::Content::Fact {
                subject: "测试活动".into(),
                statement: "原定周六举办".into(),
                qualifiers: vec!["仅本届".into()],
                retrieval_phrases: Vec::new(),
                source_record: None,
            },
            audience: Audience::Global,
        },
        &|| true,
    )
    .unwrap();
    let accepted = learned::item_for_receipt(&temp.1, &receipt)
        .unwrap()
        .unwrap();
    let at = crate::storage::now();
    let pending = knowledge::replication::edit_with_guarded(&temp.1, &|| true, |tx| {
        learned::propose_in(
            &temp.1,
            tx,
            &learned::Proposal {
                source_window: None,
                content: learned::Content::Fact {
                    subject: "测试活动".into(),
                    statement: "据说周一举办".into(),
                    qualifiers: vec!["日期待确认".into()],
                    retrieval_phrases: Vec::new(),
                    source_record: None,
                },
                audience: Audience::Global,
                evidence: vec![learned::Evidence {
                    source: learned::Source::Operator {
                        principal: "operator".into(),
                        operation_id: "pending_comparison".into(),
                    },
                    audience: Audience::Global,
                    observed_at: at,
                    excerpt: "测试活动据说周一举办，日期待确认".into(),
                    context: None,
                }],
                replaces: None,
                expires_at: None,
            },
            at,
        )
    })
    .unwrap()
    .created()
    .unwrap();
    let plan = knowledge::SourcePlan::default();
    let units: Vec<_> = plan
        .comparison_units(&temp.1, "测试活动", None)
        .unwrap()
        .into_iter()
        .enumerate()
        .map(|(ordinal, selection)| extract::ComparisonUnit { ordinal, selection })
        .collect();
    assert_eq!(units.len(), 2);
    let quote = "测试活动：本届现改为周日举办";
    let mut prepared = prepared(vec![line(0, quote)]);
    prepared.comparison = units
        .iter()
        .map(|unit| extract::Comparison {
            text: unit.selection.text.clone(),
            items: unit.selection.items.clone(),
        })
        .collect();
    extract::fit(&mut prepared, &[]).unwrap();
    assert_eq!(prepared.comparison.len(), 2);
    extract::adopt_comparison(&mut prepared, &plan, units);
    let target = learned::Target {
        id: accepted.id,
        revision: accepted.revision,
    };
    assert_eq!(prepared.targets, vec![target.clone()]);
    assert!(plan.tracker().current(&temp.1));
    let audience = Audience::Community {
        domain: crate::notify::scope::Domain::BiliRoom { room_id: 1 },
    };
    for (selected_target, allowed) in [
        (target.clone(), true),
        (
            learned::Target {
                revision: target.revision + 1,
                ..target.clone()
            },
            false,
        ),
        (
            learned::Target {
                id: pending.id,
                revision: pending.revision,
            },
            false,
        ),
    ] {
        let mut value = proposal(quote);
        value["content"]["statement"] = json!("本届现改为周日举办");
        value["content"]["qualifiers"] = json!([]);
        value["replaces"] = serde_json::to_value(&selected_target).unwrap();
        let raw = json!({"proposals": [value], "lookup": null}).to_string();
        let parsed = extract::parse(&raw, &prepared, &audience, at).unwrap();
        assert_eq!(parsed.proposals.len(), usize::from(allowed));
        if allowed {
            assert_eq!(parsed.proposals[0].replaces, Some(selected_target));
        }
    }
}

#[tokio::test]
async fn captured_or_missing_binding_cannot_relabel_input_after_reset() {
    use crate::notify::conversation::participation::{ParticipationBook, Signal};

    crate::install_crypto_provider();
    let seen = Arc::new(AtomicUsize::new(0));
    let copy = Arc::clone(&seen);
    let app = axum::Router::new().route(
        "/chat/completions",
        axum::routing::post(move || {
            let copy = Arc::clone(&copy);
            async move {
                copy.fetch_add(1, Ordering::SeqCst);
                axum::Json(json!({"choices":[{"message":{"role":"assistant","content":"{\"proposals\":[],\"lookup\":null}"},"finish_reason":"stop"}]}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let routes = vec![Route::new(
        &Provider::default(),
        super::super::LlmProvider::new("test", &base, "test_key"),
        LlmModel {
            id: "test_model".into(),
            ..Default::default()
        },
    )];
    for cause in ["reset", "missing", "source_binding", "source_scope", "link"] {
        let (temp, config, mut binding) = setup("learner-captured-binding");
        let at = crate::storage::now();
        let mut book = ParticipationBook::default();
        book.bind_learning("group_a", input::binding_key(&temp.1, &binding), at);
        book.entry_from(
            "group_a",
            at,
            line(0, "测试术语：有具体解释"),
            Signal::Skip,
            None,
        );
        let mut window = book.take_consolidation("group_a", at + 91).unwrap();
        match cause {
            "reset" => {
                knowledge::replication::edit_accounting_with(&temp.1, storage::reset_in).unwrap()
            }
            "missing" => window.input_binding = None,
            "source_binding" => binding.source_binding.1 += 1,
            "source_scope" => binding.source_scope = memory::Scope::Bilibili(1),
            "link" => binding.link_generation += 1,
            _ => unreachable!(),
        }
        let http = complete::client();
        let result = run(Request {
            store: Arc::clone(&temp.1),
            http: &http,
            routes: &routes,
            search: None,
            config: &config,
            knowledge: knowledge::SourcePlan::of(&config),
            binding,
            current: Arc::new(|| true),
            publication_current: Arc::new(|| true),
            accounting_current: Arc::new(|| true),
            window: &window,
        })
        .await;
        assert!(result.is_err(), "{cause}");
        assert_eq!(seen.load(Ordering::SeqCst), 0, "{cause}");
        assert!(!window.consumed.load(Ordering::Acquire), "{cause}");
        assert!(window.admitted.lock().unwrap().is_empty(), "{cause}");
        assert!(
            storage::catalogue(&temp.1, &Default::default())
                .unwrap()
                .items
                .is_empty(),
            "{cause}"
        );
        let conn = knowledge::open(&temp.1).unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM learning_accounting WHERE id='learning_run_budget'",
                [],
                |row| row.get::<_, usize>(0)
            )
            .unwrap(),
            0,
            "{cause}"
        );
        book.finish_consolidation("group_a", &window, result, at + 92);
        assert_eq!(
            book.snapshot(at + 92).groups[0].memory_status.pending,
            1,
            "{cause}"
        );
    }
    server.abort();
}

#[test]
fn correction_target_must_be_an_exact_shown_revision() {
    let mut prepared = prepared(vec![line(0, "测试活动：改到周日")]);
    let target = learned::Target {
        id: format!("li_{}", hash_json("existing")),
        revision: 4,
    };
    let mut value = proposal("测试活动：改到周日");
    value["replaces"] = serde_json::to_value(&target).unwrap();
    let audience = Audience::Community {
        domain: crate::notify::scope::Domain::BiliRoom { room_id: 1 },
    };
    // A mention of an ID in arbitrary text cannot claim adoption.
    prepared.comparison.push(extract::Comparison {
        text: format!("{} revision=4", target.id),
        items: Vec::new(),
    });
    let raw = json!({"proposals":[value],"lookup":null}).to_string();
    assert!(
        extract::parse(&raw, &prepared, &audience, crate::storage::now())
            .unwrap()
            .proposals
            .is_empty()
    );
    prepared.targets.push(target.clone());
    assert_eq!(
        extract::parse(&raw, &prepared, &audience, crate::storage::now())
            .unwrap()
            .proposals[0]
            .replaces,
        Some(target)
    );
}
