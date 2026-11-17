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
        maximum: 8,
        comparison: vec![],
        targets: vec![],
        lines: lines
            .iter()
            .enumerate()
            .map(|(index, line)| extract::InputLine {
                id: format!("m{index}"),
                text: line.text.clone(),
                speaker: line.speaker.label(),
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
    assert_eq!(parsed.rejected, 2);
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
        pending_ids: vec![],
        accepted_ids: vec![],
        received: 1,
        admitted: 1,
        dropped: 0,
        model_attempts: 0,
        search_requests: 0,
        page_requests: 0,
        revision: 1,
        epoch: 1,
        generation: 0,
        link_generation: 0,
        event_keys: vec![hash_json(seed)],
        permission_digest: hash_json(seed),
        reserved_slots: 0,
        reserved_bytes: 0,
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
    assert_eq!(runs.items[0].reserved_slots, 0);
    server.abort();
}

#[test]
fn near_capacity_operator_writes_and_second_run_respect_reserved_slots() {
    let (temp, config, binding) = setup("learner-near-capacity");
    for index in 0..127 {
        let proposal = learned::Proposal {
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
            }],
            replaces: None,
            expires_at: None,
        };
        knowledge::replication::edit_with_guarded(&temp.1, &|| true, |tx| {
            learned::propose_in(tx, &proposal, crate::storage::now())
        })
        .unwrap();
    }
    let origin = memory_binding::origin_for_scope(&temp.1, binding.source_scope).unwrap();
    let held = storage::begin(
        &temp.1,
        run_draft(&binding, origin, "reserved_last"),
        &config.learning,
        &|| true,
    )
    .unwrap();
    assert_eq!(held.reserved_slots, 1);
    let conn = knowledge::open(&temp.1).unwrap();
    let held_before: usize = conn
        .query_row("SELECT SUM(reserved_slots) FROM learning_runs", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(held_before, 1);
    let other = Origin::BiliRoom {
        room_id: 2,
        binding: hash_json(&("bilistream-bili-origin-v1", 2u64)),
    };
    assert!(storage::begin(
        &temp.1,
        run_draft(&binding, other, "competing"),
        &config.learning,
        &|| true
    )
    .is_err());
    assert_eq!(
        storage::get_in(&conn, &held.id)
            .unwrap()
            .unwrap()
            .model_attempts,
        0
    );
    storage::abandon(&temp.1, &held.id, storage::Outcome::Failed, &|| true).unwrap();
    let held_after: usize = conn
        .query_row("SELECT SUM(reserved_slots) FROM learning_runs", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(held_after, 0);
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
    let before = knowledge::replication::receipt(&temp.1).unwrap();
    assert!(
        knowledge::replication::edit_accounting_with(&temp.1, |tx| storage::import_budget_in(
            tx,
            vec![],
            crate::storage::now()
        ))
        .is_err()
    );
    assert_eq!(knowledge::replication::receipt(&temp.1).unwrap(), before);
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
    let (temp, _, _) = setup("learner-comparison-occurrences");
    let text = "同一段完整的比较资料。".repeat(90);
    let first = knowledge::create_document(
        &temp.1,
        knowledge::DocDraft {
            title: "比较资料一".into(),
            filename: "one.md".into(),
            body: text.clone(),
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
            body: text.clone(),
            scope: knowledge::Scope::all(),
            kind: knowledge::DocKind::Document,
        },
    )
    .unwrap();
    let targets: Vec<_> = (0..2)
        .map(|index| learned::Target {
            id: format!("li_{}", hash_json(&index)),
            revision: 1,
        })
        .collect();
    let units = [&first, &second]
        .into_iter()
        .enumerate()
        .map(|(ordinal, meta)| extract::ComparisonUnit {
            ordinal,
            selection: knowledge::Selection {
                lines: vec![text.clone()],
                document_uses: vec![knowledge::lineage::DocumentUse::authored(meta)],
                ..Default::default()
            },
            targets: vec![targets[ordinal].clone()],
        })
        .collect();
    let mut prepared = prepared(vec![line(0, "测试术语：有具体解释")]);
    prepared.comparison = vec![text.clone(), text.clone()];
    extract::fit(&mut prepared, &[]).unwrap();
    assert_eq!(prepared.comparison, vec![text]);
    let plan = knowledge::SourcePlan::default();
    extract::adopt_comparison(&mut prepared, &plan, units);
    assert_eq!(prepared.targets, vec![targets[0].clone()]);
    assert!(plan.tracker().current(&temp.1));
    knowledge::delete(&temp.1, &second.id).unwrap();
    assert!(plan.tracker().current(&temp.1));
    knowledge::delete(&temp.1, &first.id).unwrap();
    assert!(!plan.tracker().current(&temp.1));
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
    prepared
        .comparison
        .push(format!("{} revision=4", target.id));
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
