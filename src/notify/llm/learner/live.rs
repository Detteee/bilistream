use super::*;
use crate::notify::llm::complete::flow_probe::{usage_bus, usage_report};
use std::io::Write;

#[path = "semantic_cases.rs"]
mod semantic_cases;

#[tokio::test]
#[ignore = "requires an explicit synthetic learner route and new report path; one request maximum"]
async fn learning_extract_bounded_live() {
    crate::install_crypto_provider();
    let required = |name| std::env::var(name).expect("missing evaluation environment");
    let mut report = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(required("BILISTREAM_TOOL_FLOW_REPORT"))
        .unwrap();
    report.write_all(b"{\"status\":\"running\"}").unwrap();
    report.sync_all().unwrap();
    let selected_config = serde_json::from_str(&required("BILISTREAM_EVALUATION_CONFIG")).unwrap();
    let selected = crate::notify::llm::plan_routes(
        &selected_config,
        &[crate::notify::store::LlmProvider::new(
            &required("BILISTREAM_TOOL_FLOW_PROVIDER_ID"),
            &required("BILISTREAM_TOOL_FLOW_ENDPOINT"),
            &required("BILISTREAM_TOOL_FLOW_KEY"),
        )],
    );
    let routes = vec![selected
        .reply
        .into_iter()
        .next()
        .expect("current reply route required")];
    let (temp, config, binding) = setup("learner-live-isolated");
    let text = "本群本次测试活动在周六举办；如果下雨就延期。这个安排仅限本次活动。";
    let window = window(&temp.1, &binding, vec![line(0, text)]);
    let http = reqwest::Client::builder()
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(120))
        .build()
        .unwrap();
    let budget = complete::flow_probe::Batch::new(1);
    let probe = budget.case("learning_extract", 1).unwrap();
    let mut outcomes = Vec::new();
    for _ in 0..2 {
        let outcome = probe
            .scope(run(Request {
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
            }))
            .await;
        outcomes.push(outcome.is_ok());
    }
    let proposals = learned::catalogue(&temp.1, &learned::Query::default()).unwrap();
    let runs = storage::catalogue(&temp.1, &storage::Query::default()).unwrap();
    let result = json!({
        "status":"complete", "case_group":"learning", "semantic_accuracy":null,
        "revision":required("BILISTREAM_TOOL_FLOW_REVISION"),
        "fixture":text, "probe":probe.snapshot(), "budget":budget.snapshot(),
        "outcomes":outcomes, "proposals":proposals, "runs":runs,
        "evaluation_boundary":"synthetic_store_no_gateway_or_delivery"
    });
    use std::io::Seek;
    report.rewind().unwrap();
    report
        .write_all(&serde_json::to_vec_pretty(&result).unwrap())
        .unwrap();
    let length = report.stream_position().unwrap();
    report.set_len(length).unwrap();
    report.sync_all().unwrap();
    assert_eq!(probe.snapshot().admitted, 1);
    assert_eq!(probe.snapshot().denied, 0);
}

fn semantic_input(lines: &[crate::notify::llm::room::LogLine]) -> Vec<Value> {
    lines
        .iter()
        .map(|line| {
            json!({
                "message_id": line.msg_id,
                "observed_at": line.at,
                "speaker": line.speaker.label(),
                "display_name": line.observed_name,
                "text": line.text,
                "reply_to": line.reply_to,
                "relay_context": line.relay_context
            })
        })
        .collect()
}

fn seed_semantic_comparison(
    store: &Store,
    case: &str,
    domain: &crate::notify::scope::Domain,
) -> Option<learned::Item> {
    use crate::notify::assistant_operations::OperationKey;

    if !matches!(
        case,
        "pending_restatement" | "pending_new_condition" | "enabled_correction"
    ) {
        return None;
    }
    let content = learned::Content::Fact {
        subject: "白鹭杯决赛".into(),
        statement: "周六举办".into(),
        qualifiers: vec!["仅本届".into()],
        retrieval_phrases: Vec::new(),
        source_record: None,
    };
    let audience = Audience::Community {
        domain: domain.clone(),
    };
    if case == "enabled_correction" {
        let receipt = learned::create(
            store,
            &learned::Create {
                operation: OperationKey {
                    epoch: 1,
                    id: "semantic_enabled_comparison".into(),
                },
                content,
                audience,
            },
            &|| true,
        )
        .unwrap();
        return Some(learned::item_for_receipt(store, &receipt).unwrap().unwrap());
    }
    let at = crate::storage::now();
    knowledge::replication::edit_with_guarded(store, &|| true, |tx| {
        learned::propose_in(
            store,
            tx,
            &learned::Proposal {
                source_window: None,
                content,
                audience: audience.clone(),
                evidence: vec![learned::Evidence {
                    source: learned::Source::Operator {
                        principal: "semantic_fixture".into(),
                        operation_id: case.into(),
                    },
                    audience,
                    observed_at: at,
                    excerpt: "本届白鹭杯决赛周六举办。".into(),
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
}

fn semantic_setup() -> (
    TestStore,
    crate::notify::config::LlmConfig,
    memory_binding::MemoryBinding,
) {
    let temp = TestStore::new("learner-refinement-live");
    knowledge::replication::edit_accounting_with(&temp.1, storage::initialize_fresh_in).unwrap();
    let mut config = NotifyConfig {
        enabled: true,
        ..Default::default()
    };
    config.llm.enabled = true;
    store::save_config(&temp.1, &config, None).unwrap();
    let mut root_config = crate::test_support::config("semantic_fixture", 1);
    root_config.cluster.enabled = false;
    root_config.bililive.room = 1;
    temp.1
        .write("config.json", serde_json::to_value(root_config).unwrap())
        .unwrap();
    let binding =
        memory_binding::snapshot(&temp.1, memory::Scope::Bilibili(1), (0, 0, 0, 0)).unwrap();
    (temp, config.llm, binding)
}

fn semantic_window(
    store: &Store,
    binding: &memory_binding::MemoryBinding,
    case: &semantic_cases::Case,
) -> (input::Buffer, Option<memory::ConsolidationWindow>, u64) {
    let mut buffer = input::Buffer::default();
    for line in &case.context {
        buffer.push(line.clone(), line.at);
    }
    buffer.consume(&case.context);
    for line in &case.messages {
        buffer.push(line.clone(), line.at);
    }
    let at = case
        .messages
        .last()
        .map_or_else(crate::storage::now, |line| line.at.saturating_add(91));
    let window = buffer.seal(at).map(|log| {
        let context = buffer.context(&log);
        memory::ConsolidationWindow {
            now: at,
            captured: case.messages.len() as u64,
            received: buffer.pending() as u64 + buffer.dropped,
            dropped: buffer.dropped,
            log,
            context,
            speakers: Default::default(),
            input_binding: input::binding_key(store, binding),
            consumed: Default::default(),
            admitted: Default::default(),
        }
    });
    (buffer, window, at)
}

#[test]
fn semantic_fixtures_have_expected_admission() {
    let cases = semantic_cases::cases();
    assert_eq!(cases.len(), 13);
    let mut admitted = 0;
    for case in cases {
        let (temp, config, binding) = semantic_setup();
        let comparison = seed_semantic_comparison(&temp.1, case.id, &binding.domain);
        let (buffer, window, _) = semantic_window(&temp.1, &binding, &case);
        let no_call = matches!(
            case.id,
            "isolated_weekend" | "relay_title_without_subject" | "expression_adjacent_only"
        );
        assert_eq!(window.is_none(), no_call, "{}", case.id);
        assert_eq!(buffer.dropped, 0, "{}", case.id);
        if let Some(window) = window {
            admitted += 1;
            assert_eq!(window.log, case.messages, "{}", case.id);
            assert_eq!(window.context, case.context, "{}", case.id);
            assert_eq!(
                window.input_binding,
                input::binding_key(&temp.1, &binding),
                "{}",
                case.id
            );
            assert!(!window.consumed.load(Ordering::Acquire));
            assert!(input::required(&window.log, &window.context).is_some());
        }
        for line in case.context.iter().chain(&case.messages) {
            assert!(line
                .relay_context
                .as_ref()
                .is_none_or(|context| context.valid_for(1, line.at)));
        }
        let plan = knowledge::SourcePlan::for_bilibili(&config, Default::default())
            .with_community(Some(&binding.domain));
        let query = case
            .messages
            .iter()
            .map(|line| line.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        let units = plan.comparison_units(&temp.1, &query, None).unwrap();
        let expected_state = match case.id {
            "pending_restatement" | "pending_new_condition" => Some(learned::State::Pending),
            "enabled_correction" => Some(learned::State::Enabled),
            _ => None,
        };
        assert_eq!(comparison.as_ref().map(|item| item.state), expected_state);
        if let Some(seed) = comparison {
            assert_eq!(units.len(), 1, "{}", case.id);
            let shown = units[0].items.first().unwrap();
            assert_eq!(shown.id, seed.id);
            assert_eq!(shown.revision, seed.revision);
            assert_eq!(shown.state, seed.state);
            assert_eq!(shown.kind, seed.content.kind());
            plan.adopt_comparison(&units[0]);
            assert!(plan.tracker().current(&temp.1));
        } else {
            assert!(units.is_empty(), "{}", case.id);
        }
        assert!(storage::catalogue(&temp.1, &storage::Query::default())
            .unwrap()
            .items
            .is_empty());
    }
    assert_eq!(admitted, 10);
}

fn write_semantic_report(report: &mut std::fs::File, result: &Value) {
    use std::io::Seek;

    report.rewind().unwrap();
    report
        .write_all(&serde_json::to_vec_pretty(result).unwrap())
        .unwrap();
    let length = report.stream_position().unwrap();
    report.set_len(length).unwrap();
    report.sync_all().unwrap();
}

#[tokio::test]
#[ignore = "requires an explicit synthetic learner route and new report path; thirteen requests maximum"]
async fn learning_refinement_bounded_live() {
    crate::install_crypto_provider();
    let required = |name| std::env::var(name).expect("missing evaluation environment");
    let revision = required("BILISTREAM_TOOL_FLOW_REVISION");
    let mut report = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(required("BILISTREAM_TOOL_FLOW_REPORT"))
        .unwrap();
    report.write_all(b"{\"status\":\"running\"}").unwrap();
    report.sync_all().unwrap();
    let selected_config = serde_json::from_str(&required("BILISTREAM_EVALUATION_CONFIG")).unwrap();
    let selected = crate::notify::llm::plan_routes(
        &selected_config,
        &[crate::notify::store::LlmProvider::new(
            &required("BILISTREAM_TOOL_FLOW_PROVIDER_ID"),
            &required("BILISTREAM_TOOL_FLOW_ENDPOINT"),
            &required("BILISTREAM_TOOL_FLOW_KEY"),
        )],
    );
    let routes = vec![selected
        .reply
        .into_iter()
        .next()
        .expect("current reply route required")];
    let route_metadata = json!({
        "provider_id": routes[0].provider.id,
        "model_id": routes[0].model.id,
        "protocol": format!("{:?}", routes[0].protocol),
        "reasoning": routes[0].model.reasoning
    });
    let http = reqwest::Client::builder()
        .retry(reqwest::retry::never())
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(20))
        .timeout(Duration::from_secs(120))
        .build()
        .unwrap();
    let cases = semantic_cases::cases();
    assert_eq!(cases.len(), 13);
    let case_ids: Vec<_> = cases.iter().map(|case| case.id).collect();
    let budget = complete::flow_probe::Batch::new(13);
    let mut result = json!({
        "status": "running",
        "case_group": "learning_refinement",
        "semantic_accuracy": null,
        "revision": revision,
        "route": route_metadata,
        "case_order": case_ids,
        "cases": [],
        "budget": budget.snapshot(),
        "evaluation_boundary": "synthetic_bili_room_1_no_search_gateway_or_delivery"
    });
    write_semantic_report(&mut report, &result);
    for case in cases {
        let probe = budget.case(case.id, 1).unwrap();
        let (temp, config, binding) = semantic_setup();
        let comparison = seed_semantic_comparison(&temp.1, case.id, &binding.domain);
        let (buffer, window, at) = semantic_window(&temp.1, &binding, &case);
        let (bus, mut usage) = usage_bus();
        let outcome = match window.as_ref() {
            Some(window) => Some(
                crate::events::with_test_bus(
                    bus,
                    probe.scope(run(Request {
                        store: Arc::clone(&temp.1),
                        http: &http,
                        routes: &routes,
                        search: None,
                        config: &config,
                        knowledge: knowledge::SourcePlan::for_bilibili(&config, Default::default()),
                        binding,
                        current: Arc::new(|| true),
                        publication_current: Arc::new(|| true),
                        accounting_current: Arc::new(|| true),
                        window,
                    })),
                )
                .await,
            ),
            None => None,
        };
        let status = match &outcome {
            None => "no_call",
            Some(Ok(_)) => "completed",
            Some(Err(_)) => "error",
        };
        let counts = outcome.as_ref().and_then(|outcome| {
            outcome.as_ref().ok().map(|counts| {
                json!({
                    "proposed": counts.proposed,
                    "episodes": counts.episodes,
                    "members": counts.members
                })
            })
        });
        let error = outcome
            .as_ref()
            .and_then(|outcome| outcome.as_ref().err().copied());
        let catalogue = learned::catalogue(&temp.1, &learned::Query::default()).unwrap();
        let proposals: Vec<_> = catalogue
            .items
            .iter()
            .filter(|item| comparison.as_ref().is_none_or(|seed| seed.id != item.id))
            .collect();
        let runs = storage::catalogue(&temp.1, &storage::Query::default()).unwrap();
        let snapshot = probe.snapshot();
        let usage = usage_report(&mut usage, snapshot.admitted);
        let observation = json!({
            "id": case.id,
            "status": status,
            "error": error,
            "expectation": case.expectation,
            "semantic_accuracy": null,
            "input": {
                "messages": semantic_input(&case.messages),
                "context": semantic_input(&case.context)
            },
            "comparison_fixture": comparison,
            "sealed_window": window.as_ref().map(|window| json!({
                "now": window.now,
                "messages": semantic_input(&window.log),
                "context": semantic_input(&window.context),
                "consumed": window.consumed.load(Ordering::Acquire),
                "admitted": window.admitted.lock().unwrap().clone()
            })),
            "buffer": {
                "received": buffer.received,
                "pending": buffer.pending(),
                "dropped": buffer.dropped,
                "seal_time": at
            },
            "counts": counts,
            "probe": snapshot,
            "usage": usage,
            "runs": runs,
            "proposals": proposals
        });
        result["cases"].as_array_mut().unwrap().push(observation);
        result["budget"] = serde_json::to_value(budget.snapshot()).unwrap();
        write_semantic_report(&mut report, &result);
        assert!(snapshot.admitted <= 1);
        assert_eq!(snapshot.admitted, snapshot.requests.len());
        assert_eq!(usage["started"].as_u64(), Some(snapshot.admitted as u64));
        assert_eq!(
            usage["attempts"].as_array().map(Vec::len),
            Some(snapshot.admitted)
        );
        assert!(runs.items.iter().all(|run| {
            run.search_requests == 0 && run.page_requests == 0 && run.finished_at.is_some()
        }));
        if matches!(
            case.id,
            "isolated_weekend" | "relay_title_without_subject" | "expression_adjacent_only"
        ) {
            assert!(
                window.is_none(),
                "{} must stay below input admission",
                case.id
            );
        }
        if window.is_none() {
            assert_eq!(snapshot.admitted, 0);
            assert!(runs.items.is_empty());
            assert!(proposals.is_empty());
        }
    }
    result["status"] = json!("complete");
    write_semantic_report(&mut report, &result);
    assert!(budget.snapshot().admitted <= 12);
}
