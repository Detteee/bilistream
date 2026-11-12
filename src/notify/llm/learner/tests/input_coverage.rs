use super::*;
use crate::notify::llm::room::{LogLine, Speaker};
use std::cell::RefCell;
use std::collections::BTreeSet;

tokio::task_local! {
    static STAGES: RefCell<Vec<Stage>>;
}

struct Stage {
    name: &'static str,
    prepared: extract::Prepared,
    payload: Value,
    chars: usize,
}

pub(in crate::notify::llm::learner) fn capture(
    stage: &'static str,
    prepared: &extract::Prepared,
    options: &memory::ConsolidationOptions,
) {
    let _ = STAGES.try_with(|stages| {
        let mut stages = stages.borrow_mut();
        assert!(stages.len() < 3);
        assert!(prepared.evidence.len() <= 32);
        let messages = extract::messages(prepared, options);
        stages.push(Stage {
            name: stage,
            prepared: prepared.clone(),
            payload: serde_json::from_str(&messages[1].content).unwrap(),
            chars: extract::message_chars(&messages),
        });
    });
}

fn human_window(count: usize, long: bool, seed: &str) -> memory::ConsolidationWindow {
    let mut captured = window("", seed);
    captured.log = (0..count)
        .map(|index| {
            LogLine::member(
                captured.now,
                Some("synthetic-private-viewer"),
                format!(
                    "testgame 第{index}条：{}",
                    if long {
                        "这次活动只在周末举行，平日不适用。".repeat(20)
                    } else {
                        "周末集合。".into()
                    }
                ),
                false,
                false,
                format!("{seed}-{index}"),
            )
        })
        .collect();
    captured.received = count as u64;
    captured.captured = count as u64;
    captured.cursor = format!("{seed}-{}", count - 1);
    captured
}

fn seed_comparisons(
    temp: &TestStore,
    binding: &memory_binding::MemoryBinding,
    count: usize,
    chars: usize,
) {
    let at = crate::storage::now();
    let origin = memory_binding::origin_for_scope(&temp.1, binding.source_scope).unwrap();
    let guard = learning::Guard {
        domain: binding.domain.clone(),
        deletion_generation: learning::generation(&temp.1, &binding.domain).unwrap(),
        memory_generation: memory::learning::generation(&temp.1, &binding.domain).unwrap(),
        source: origin.clone(),
        link_generation: binding.link_generation,
        permission_generation: "input_coverage_fixture".into(),
        retirement_epoch: learning::retirement_epoch(&temp.1).unwrap(),
    };
    let evidence = learning::Evidence {
        id: "seed_source".into(),
        source: learning::Source::Message {
            origin,
            generation: 1,
            message_id: "synthetic-prior-message".into(),
            speaker_key: None,
        },
        audience: learning::Audience::Community {
            domain: binding.domain.clone(),
        },
        public_topic: false,
        observed_at: at,
        occurred_at: None,
        excerpt: "testgame 历史限定与待确认说法".into(),
    };
    let candidates = (0..count)
        .map(|index| learning::Candidate {
            target_id: None,
            expected_revision: 0,
            before: None,
            value: learning::Value {
                kind: learning::Kind::Knowledge,
                topic: "testgame".into(),
                predicate: format!("historical_detail_{index}"),
                text: format!("testgame 历史资料{index}：{}", "有限条件".repeat(chars / 4)),
                context: "仅以前活动，待比较新限定".into(),
                audience: evidence.audience.clone(),
                status: if index < 4 {
                    learning::Status::Observed
                } else {
                    learning::Status::Candidate
                },
                evidence_ids: vec![evidence.id.clone()],
                valid_from: None,
                expires_at: None,
            },
        })
        .collect();
    let draft = learning::BatchDraft {
        id: "lb_input_coverage_seed".into(),
        usage_batch_id: None,
        captured_at: at,
        guard: guard.clone(),
        cursor: 1,
        evidence: vec![evidence],
        candidates,
        usage: learning::Usage::default(),
    };
    learning::freeze(&temp.1, draft.clone()).unwrap();
    learning::commit(&temp.1, &draft.id, &guard).unwrap();
    learning::finish_usage(&temp.1, &draft.id, draft.usage, &|| true).unwrap();
    assert_eq!(learning::list(&temp.1, 20).unwrap().len(), count);
}

struct Replay {
    stages: Vec<Stage>,
    wire: Value,
    payload: Value,
    batch: learning::Batch,
}

async fn replay(
    temp: &TestStore,
    config: &LlmConfig,
    binding: &memory_binding::MemoryBinding,
    captured: &memory::ConsolidationWindow,
    related: Vec<learning::Evidence>,
) -> Replay {
    let relay = Relay::start(vec![json!({"changes":[],"public_claims":[],"search":null})]).await;
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: true,
        policy: config.memory.clone(),
    };
    let http = complete::client();
    let routes = relay.routes();
    let stages = STAGES
        .scope(RefCell::new(Vec::new()), async {
            let request = || Request {
                store: Arc::clone(&temp.1),
                memory: &memory,
                http: &http,
                routes: &routes,
                search: None,
                config,
                knowledge: knowledge::SourcePlan::of(config),
                binding: binding.clone(),
                writer: "learning-test".into(),
                current: Arc::new(|| true),
                publication_current: Arc::new(|| true),
                accounting_current: Arc::new(|| true),
                window: captured,
                options: &options,
                related: related.clone(),
            };
            assert_eq!(
                run(request()).await.unwrap(),
                memory::ConsolidationCounts::default()
            );
            assert_eq!(
                run(request()).await.unwrap(),
                memory::ConsolidationCounts::default()
            );
            STAGES.with(|stages| std::mem::take(&mut *stages.borrow_mut()))
        })
        .await;
    let mut seen = relay.state.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let wire = seen.remove(0);
    let payload = serde_json::from_str(wire["messages"][1]["content"].as_str().unwrap()).unwrap();
    let batch = learning::batches(&temp.1, 20)
        .unwrap()
        .into_iter()
        .find(|batch| batch.draft.id != "lb_input_coverage_seed")
        .unwrap();
    let result = Replay {
        stages,
        wire,
        payload,
        batch,
    };
    let wire_chars = result.wire["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["content"].as_str().unwrap().chars().count())
        .sum::<usize>();
    let processed = result.payload["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|source| {
            result.stages[0].prepared.evidence.iter().any(|original| {
                original.id == source["id"].as_str().unwrap()
                    && matches!(&original.source, learning::Source::Message { origin, .. } if origin == &result.batch.draft.guard.source)
            })
        })
        .count();
    let consolidated = crate::notify::llm::prompt::consolidation_log(&captured.log);
    eprintln!(
        "INPUT_COVERAGE {} raw={} consolidated={} eligible={} prepared={} comparison={} wire={}/{}/{}/{}/{} chars={} received={} retained={} processed={} lost={}",
        captured.cursor,
        captured.log.len(),
        consolidated.len(),
        consolidated.iter().filter(|line| line.learnable()).count(),
        stage_summary(&result.stages[0]),
        stage_summary(&result.stages[1]),
        result.payload["evidence"].as_array().unwrap().len(),
        result.payload["prior"].as_array().unwrap().len(),
        result.payload["pending"].as_array().unwrap().len(),
        result.payload["known"].as_array().unwrap().len(),
        result.payload["configured"].as_array().map_or(0, Vec::len),
        wire_chars,
        result.batch.usage.received,
        result.batch.usage.retained,
        result.batch.usage.processed,
        result.batch.usage.lost,
    );
    assert!(wire_chars <= extract::INPUT_CHARACTER_LIMIT as usize);
    assert_eq!(result.stages[2].name, "fitted");
    assert_eq!(result.payload, result.stages[2].payload);
    assert_eq!(result.batch.usage.processed, processed as u32);
    assert_eq!(result.batch.usage.received, captured.received as u32);
    assert_eq!(
        result.batch.usage.retained,
        captured
            .log
            .iter()
            .filter(|line| matches!(line.speaker, Speaker::Member(_))
                && !line.notice
                && !line.sticker)
            .count() as u32
    );
    assert_eq!(result.batch.usage.model_attempts, 1);
    assert!(result.batch.usage_complete);
    assert!(result.batch.draft.candidates.is_empty());
    assert!(result.batch.results.is_empty());
    assert!(relay.state.queries.lock().unwrap().is_empty());
    assert_eq!(
        result.batch.draft.usage_batch_id.as_ref(),
        Some(&result.batch.draft.id)
    );
    assert_eq!(
        result.batch.usage.lost,
        result
            .batch
            .usage
            .received
            .saturating_sub(result.batch.usage.retained)
    );
    let wire_ids = result.payload["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| source["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    let stored_ids = result
        .batch
        .draft
        .evidence
        .iter()
        .map(|source| source.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(wire_ids, stored_ids);
    assert_eq!(
        wire_ids.iter().collect::<BTreeSet<_>>().len(),
        wire_ids.len()
    );
    let positions = stored_ids
        .iter()
        .map(|id| {
            result.stages[0]
                .prepared
                .evidence
                .iter()
                .position(|source| &source.id == id)
                .unwrap()
        })
        .collect::<Vec<_>>();
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
    for source in &result.batch.draft.evidence {
        assert_eq!(
            result.stages[0]
                .prepared
                .evidence
                .iter()
                .find(|original| original.id == source.id)
                .unwrap(),
            source
        );
    }
    result
}

fn stage_summary(stage: &Stage) -> String {
    let prepared = &stage.prepared;
    format!(
        "{}/{}/{}/{}/{}/{}",
        prepared.evidence.len(),
        prepared.prior.len(),
        prepared.pending.len(),
        prepared.known.len(),
        prepared.configured.len(),
        stage.chars
    )
}

fn assert_no_fitting_message_omitted(result: &Replay) {
    let present = result.payload["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .map(|source| source["id"].as_str().unwrap())
        .collect::<BTreeSet<_>>();
    let system_chars = result.wire["messages"][0]["content"]
        .as_str()
        .unwrap()
        .chars()
        .count();
    for source in result.stages[0].payload["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|source| {
            source["source"] == "chat" && !present.contains(source["id"].as_str().unwrap())
        })
    {
        let mut witness = result.payload.clone();
        witness["evidence"]
            .as_array_mut()
            .unwrap()
            .insert(0, source.clone());
        let witness_chars = system_chars + witness.to_string().chars().count();
        assert!(
            witness_chars > extract::INPUT_CHARACTER_LIMIT as usize,
            "omitted {} fits unchanged comparisons, sources and instructions: {witness_chars} chars; processed={}",
            source["id"],
            result.batch.usage.processed
        );
    }
}

#[tokio::test]
async fn comparison_trimming_preserves_whole_messages_that_fit_final_wire() {
    let (temp, config, binding) = setup();
    seed_comparisons(&temp, &binding, 6, 560);
    let captured = human_window(40, false, "comparison-heavy");
    let result = replay(&temp, &config, &binding, &captured, Vec::new()).await;
    assert_eq!(result.stages[0].name, "prepared");
    assert_eq!(result.stages[1].name, "comparison");
    assert_eq!(result.stages[0].prepared.prior.len(), 4);
    assert_eq!(result.stages[0].prepared.pending.len(), 2);
    assert_eq!(
        result.payload["pending"][0]["text"],
        result.stages[0].prepared.pending[0].value.text
    );
    assert_no_fitting_message_omitted(&result);
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: true,
        policy: config.memory.clone(),
    };
    let mut proposed = change("testgame 周末集合", None);
    proposed["evidence_ids"] = json!(["e4"]);
    proposed["novelty"] = "new".into();
    let parsed = extract::parse(
        &json!({"changes":[proposed],"public_claims":[],"search":null}).to_string(),
        &result.stages[2].prepared,
        &options,
        "lb_backfilled_source",
    )
    .unwrap();
    assert_eq!(parsed.candidates.len(), 1);
    assert_eq!(parsed.candidates[0].value.evidence_ids, ["e4"]);
    assert_eq!(
        parsed.candidates[0].value.audience,
        learning::Audience::Community {
            domain: binding.domain
        }
    );
}

#[tokio::test]
async fn short_and_long_human_windows_keep_budget_and_source_accounting() {
    for (count, long) in [(20, false), (20, true), (40, true)] {
        let (temp, config, binding) = setup();
        let captured = human_window(count, long, if long { "long-human" } else { "short-human" });
        let result = replay(&temp, &config, &binding, &captured, Vec::new()).await;
        assert!(result.stages[0].prepared.prior.is_empty());
        assert!(result.stages[0].prepared.pending.is_empty());
        assert!(result.stages[0].prepared.known.is_empty());
        assert!(result.stages[0].prepared.configured.is_empty());
        assert_no_fitting_message_omitted(&result);
        assert!(result.batch.usage.processed > 1);
        for source in &result.batch.draft.evidence {
            let learning::Source::Message { message_id, .. } = &source.source else {
                panic!("expected human source")
            };
            let original = captured
                .log
                .iter()
                .find(|line| &line.msg_id == message_id)
                .unwrap();
            assert_eq!(source.excerpt, original.text);
            assert_eq!(
                source.audience,
                learning::Audience::Community {
                    domain: binding.domain.clone()
                }
            );
            assert!(!source.public_topic);
        }
    }
}

fn stream_source(at: u64) -> learning::Evidence {
    learning::Evidence {
        id: "stream_input_coverage".into(),
        source: learning::Source::Stream {
            platform: "youtube".into(),
            stream_id: "synthetic-stream".into(),
            title_revision: "a".repeat(64),
        },
        audience: learning::Audience::Global,
        public_topic: true,
        observed_at: at,
        occurred_at: None,
        excerpt: "testgame 周末活动直播标题".into(),
    }
}

#[tokio::test]
async fn mixed_linked_bili_window_counts_original_humans_separately_from_metadata() {
    let (temp, config, qq_binding) = setup();
    let binding = super::scene_quality::bili_binding(&temp, true);
    assert_eq!(binding.domain, qq_binding.domain);
    seed_comparisons(&temp, &binding, 6, 560);
    let mut captured = human_window(40, false, "mixed-bili");
    captured.received = 47;
    captured.captured = 147;
    captured.log[0].operational = true;
    captured.log[1].notice = true;
    captured.log[2].sticker = true;
    captured.log[3].speaker = Speaker::Bot;
    captured.log[4].text.clear();
    captured.log[38].msg_id = "local:legacy".into();
    for line in &mut captured.log {
        line.observed_name =
            memory::ObservedName::new("合成观众昵称", memory::names::NameSource::Bilibili, line.at);
    }
    captured.speakers.insert(
        captured.log[39].speaker.label(),
        "synthetic-private-viewer".into(),
    );
    let fresh = stream_source(captured.now);
    let mut stale = fresh.clone();
    stale.id = "stale_stream".into();
    stale.observed_at -= 121;
    stale.excerpt = "过期标题不应该进入请求".into();
    let mut foreign = fresh.clone();
    foreign.id = "foreign_source".into();
    foreign.audience = learning::Audience::Community {
        domain: learning::Domain::BiliRoom { room_id: 999 },
    };
    foreign.excerpt = "其他社区不能进入请求".into();
    let result = replay(
        &temp,
        &config,
        &binding,
        &captured,
        vec![fresh.clone(), stale, foreign, fresh],
    )
    .await;
    assert_eq!(result.payload["scene"], "bili_live");
    assert_eq!(result.batch.usage.retained, 37);
    assert_eq!(result.batch.usage.lost, 10);
    assert_eq!(
        crate::notify::llm::prompt::consolidation_log(&captured.log)
            .iter()
            .filter(|line| line.learnable())
            .count(),
        35
    );
    assert_eq!(result.stages[0].prepared.evidence.len(), 25);
    assert_eq!(
        result.stages[0]
            .prepared
            .evidence
            .iter()
            .filter(|source| matches!(source.source, learning::Source::Stream { .. }))
            .count(),
        1
    );
    assert_eq!(
        result.payload["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|source| source["source"] == "stream")
            .count(),
        0
    );
    assert_eq!(
        result.batch.draft.evidence.len(),
        result.batch.usage.processed as usize
    );
    let text = result.wire.to_string();
    for private in [
        "synthetic-private-viewer",
        "合成观众昵称",
        "local:legacy",
        "过期标题不应该进入请求",
        "其他社区不能进入请求",
    ] {
        assert!(!text.contains(private));
    }
    for source in &result.batch.draft.evidence {
        if let learning::Source::Message {
            origin,
            speaker_key,
            ..
        } = &source.source
        {
            assert_eq!(origin, &result.batch.draft.guard.source);
            assert!(matches!(
                origin,
                learning::Origin::BiliRoom { room_id: 42, .. }
            ));
            assert_eq!(
                source.audience,
                learning::Audience::Community {
                    domain: qq_binding.domain.clone()
                }
            );
            let key = speaker_key.as_ref().unwrap();
            assert!(!text.contains(key));
            assert!(!source.public_topic);
        }
    }
    assert_no_fitting_message_omitted(&result);
}

#[tokio::test]
async fn useful_known_and_whole_ambiguous_identity_group_survive_backfill() {
    let (temp, mut config, binding) = setup();
    config.knowledge = true;
    temp.1.write("channels.json", json!({"channels":[
        {"name":"晨星甲","aliases":["晨星"],"platforms":{"youtube":null,"twitch":"star_one","niconico":null},"riot_puuid":null},
        {"name":"晨星乙","aliases":["晨星"],"platforms":{"youtube":null,"twitch":"star_two","niconico":null},"riot_puuid":null}
    ]})).unwrap();
    knowledge::create_document(
        &temp.1,
        knowledge::DocDraft {
            title: "testgame 既有规则".into(),
            filename: "input-coverage.md".into(),
            body: "### testgame\n周末集合仅适用于旧场次，不代表本次安排。\n".into(),
            scope: knowledge::Scope::all(),
            kind: knowledge::DocKind::Document,
        },
    )
    .unwrap();
    seed_comparisons(&temp, &binding, 6, 560);
    let mut captured = human_window(20, false, "known-configured");
    for line in &mut captured.log {
        line.text.push_str("晨星有新的安排。");
    }
    let result = replay(&temp, &config, &binding, &captured, Vec::new()).await;
    assert_eq!(result.payload["configured"].as_array().unwrap().len(), 2);
    for identity in result.payload["configured"].as_array().unwrap() {
        assert_eq!(identity["ambiguous"], true);
        assert!(identity["terms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|term| term == "晨星"));
    }
    assert_eq!(
        result.payload["configured"],
        result.stages[0].payload["configured"]
    );
    assert_eq!(result.payload["known"], result.stages[0].payload["known"]);
    assert!(result.payload["known"]
        .to_string()
        .contains("不代表本次安排"));
    let comparison_chars = result.payload["configured"].to_string().chars().count()
        + result.payload["known"]
            .as_array()
            .unwrap()
            .iter()
            .map(|fragment| fragment["text"].as_str().unwrap().chars().count())
            .sum::<usize>();
    assert!(comparison_chars <= 800);
    assert_no_fitting_message_omitted(&result);
}

#[tokio::test]
async fn older_short_sources_fit_without_displacing_prior_for_an_oversized_source() {
    let (temp, config, binding) = setup();
    seed_comparisons(&temp, &binding, 1, 560);
    let mut captured = human_window(5, false, "skip-oversized");
    captured.log[2].text = format!("testgame {}", "这次限定仅在周末生效。".repeat(30));
    let result = replay(&temp, &config, &binding, &captured, Vec::new()).await;
    assert_eq!(result.payload["prior"], result.stages[0].payload["prior"]);
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: true,
        policy: config.memory.clone(),
    };
    let mut baseline = result.stages[1].prepared.clone();
    extract::fit(&mut baseline, &options, 2400);
    let baseline_messages = extract::messages(&baseline, &options);
    let baseline_payload: Value =
        serde_json::from_str(&baseline_messages[1].content).unwrap();
    let sources = baseline_payload["evidence"].as_array().unwrap();
    assert_eq!(
        sources
            .iter()
            .map(|source| source["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["e5", "e4", "e2", "e1"]
    );
    let oversized = result.stages[0].payload["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .find(|source| source["id"] == "e3")
        .unwrap();
    let mut witness = baseline_payload;
    witness["evidence"]
        .as_array_mut()
        .unwrap()
        .insert(2, oversized.clone());
    let system_chars = baseline_messages[0].content.chars().count();
    assert!(system_chars + witness.to_string().chars().count() > 2400);
    witness["prior"] = json!([]);
    assert!(system_chars + witness.to_string().chars().count() <= 2400);
    assert_no_fitting_message_omitted(&result);
}

#[tokio::test]
async fn related_qq_message_is_evidence_without_inflating_linked_bili_processed() {
    let (temp, config, qq_binding) = setup();
    let binding = super::scene_quality::bili_binding(&temp, true);
    let captured = human_window(3, false, "linked-related");
    let related = learning::Evidence {
        id: "related_qq_input".into(),
        source: learning::Source::Message {
            origin: memory_binding::origin_for_scope(&temp.1, qq_binding.source_scope).unwrap(),
            generation: 1,
            message_id: "synthetic-related-qq".into(),
            speaker_key: None,
        },
        audience: learning::Audience::Community {
            domain: binding.domain.clone(),
        },
        public_topic: false,
        observed_at: captured.now,
        occurred_at: None,
        excerpt: "testgame 关联群补充周末活动的限定".into(),
    };
    let result = replay(
        &temp,
        &config,
        &binding,
        &captured,
        vec![related.clone(), stream_source(captured.now)],
    )
    .await;
    assert_eq!(result.batch.usage.processed, 3);
    assert_eq!(result.batch.draft.evidence.len(), 5);
    assert!(result.batch.draft.evidence.contains(&related));
    assert_eq!(result.payload["scene"], "bili_live");
    assert_no_fitting_message_omitted(&result);
}

#[tokio::test]
async fn backfilled_sources_do_not_recreate_pairs_or_jargon_and_keep_surviving_dependencies() {
    for comparison_heavy in [false, true] {
        let (temp, config, binding) = setup();
        if comparison_heavy {
            seed_comparisons(&temp, &binding, 6, 560);
        }
        let mut captured = human_window(20, false, "pairs-jargon");
        for (offset, text) in ["蓝火糖 真巧", "试试 蓝火糖", "蓝火糖 来了"]
            .into_iter()
            .enumerate()
        {
            let identity = if offset == 1 {
                "synthetic-second-viewer"
            } else {
                "synthetic-private-viewer"
            };
            captured.log[17 + offset] = LogLine::member(
                captured.now,
                Some(identity),
                text,
                false,
                false,
                format!("pairs-jargon-{}", 17 + offset),
            );
            captured
                .speakers
                .insert(captured.log[17 + offset].speaker.label(), identity.into());
        }
        let result = replay(&temp, &config, &binding, &captured, Vec::new()).await;
        let initial_pairs = result.stages[0].payload["expression_pairs"]
            .as_array()
            .unwrap();
        assert_eq!(initial_pairs.len(), 2);
        let initial_hints = result.stages[0].payload["jargon_hints"].as_array().unwrap();
        assert!(initial_hints.iter().any(|hint| hint["term"] == "蓝火糖"));
        let present = result.payload["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .map(|source| source["id"].as_str().unwrap())
            .collect::<BTreeSet<_>>();
        for pair in result.payload["expression_pairs"].as_array().unwrap() {
            assert!(initial_pairs.contains(pair));
            assert!(present.contains(pair["cue_id"].as_str().unwrap()));
            assert!(present.contains(pair["response_id"].as_str().unwrap()));
        }
        if comparison_heavy {
            assert!(result.payload.get("jargon_hints").is_none());
            assert_eq!(
                result.payload["expression_pairs"],
                json!([{"cue_id":"e2","response_id":"e1"}])
            );
        } else {
            assert_eq!(
                result.payload["jargon_hints"],
                result.stages[0].payload["jargon_hints"]
            );
            assert_eq!(
                result.payload["expression_pairs"],
                result.stages[0].payload["expression_pairs"]
            );
        }
        let options = memory::ConsolidationOptions {
            episodes: true,
            members: true,
            policy: config.memory.clone(),
        };
        let parsed = extract::parse(&json!({"changes":[],"public_claims":[],"search":null,"expression_samples":[{"cue_id":"e2","response_id":"e1"}]}).to_string(), &result.stages[2].prepared, &options, "lb_input_pair_parse").unwrap();
        assert_eq!(parsed.candidates.len(), 1);
        assert_eq!(
            parsed.candidates[0].value.status,
            learning::Status::Candidate
        );
        assert_eq!(
            parsed.candidates[0].value.audience,
            learning::Audience::Conversation {
                origin: result.batch.draft.guard.source.clone()
            }
        );
        let fabricated = json!({"changes":[],"public_claims":[],"search":null,"expression_samples":[{"cue_id":"e4","response_id":"e1"}]});
        assert!(extract::parse(
            &fabricated.to_string(),
            &result.stages[2].prepared,
            &options,
            "lb_input_pair_forged"
        )
        .is_err());
        let text = result.wire.to_string();
        assert!(!text.contains("synthetic-private-viewer"));
        assert!(!text.contains("synthetic-second-viewer"));
        assert_no_fitting_message_omitted(&result);
    }
}

#[tokio::test]
async fn extreme_fit_keeps_identity_groups_whole_and_refuses_removed_references() {
    let (temp, config, binding) = setup();
    temp.1.write("channels.json", json!({"channels":[
        {"name":"晨星甲","aliases":["晨星"],"platforms":{"youtube":null,"twitch":"star_one","niconico":null},"riot_puuid":null},
        {"name":"晨星乙","aliases":["晨星"],"platforms":{"youtube":null,"twitch":"star_two","niconico":null},"riot_puuid":null}
    ]})).unwrap();
    seed_comparisons(&temp, &binding, 6, 560);
    let captured = window("testgame 晨星周末集合", "extreme-fitting");
    let result = replay(&temp, &config, &binding, &captured, Vec::new()).await;
    let options = memory::ConsolidationOptions {
        episodes: true,
        members: true,
        policy: config.memory.clone(),
    };
    let mut boundary = result.stages[2].prepared.clone();
    assert!(!boundary.evidence.is_empty());
    let expected = extract::messages(&boundary, &options);
    let exact_budget = extract::message_chars(&expected);
    extract::fit(&mut boundary, &options, exact_budget);
    let exact = extract::messages(&boundary, &options);
    assert_eq!(exact[0].content, expected[0].content);
    assert_eq!(exact[1].content, expected[1].content);
    extract::fit(&mut boundary, &options, exact_budget - 1);
    assert!(extract::message_chars(&extract::messages(&boundary, &options)) < exact_budget);
    for source in &boundary.evidence {
        assert!(result.stages[2].prepared.evidence.contains(source));
    }
    for budget in [0, 1, 1000, 1300, 1800, 2400, extract::INPUT_CHARACTER_LIMIT as usize] {
        let mut prepared = result.stages[1].prepared.clone();
        extract::fit(&mut prepared, &options, budget);
        let messages = extract::messages(&prepared, &options);
        let payload: Value = serde_json::from_str(&messages[1].content).unwrap();
        extract::fit(&mut prepared, &options, budget);
        let repeated = extract::messages(&prepared, &options);
        assert_eq!(repeated[0].content, messages[0].content);
        assert_eq!(repeated[1].content, messages[1].content);
        let configured = payload["configured"].as_array().map_or(0, Vec::len);
        assert!(matches!(configured, 0 | 2));
        if prepared.evidence.is_empty() {
            assert!(prepared.known.is_empty());
            assert!(prepared.configured.is_empty());
            assert!(payload.get("expression_pairs").is_none());
            assert!(payload.get("jargon_hints").is_none());
        } else {
            assert!(extract::message_chars(&messages) <= budget);
        }
        if budget <= 1000 {
            assert!(prepared.evidence.is_empty());
        }
        let mut invalid = change("testgame 不应恢复被省略资料的权威", None);
        invalid["novelty"] = "new".into();
        invalid["compared"] = json!(["prior3"]);
        assert!(extract::parse(
            &json!({"changes":[invalid],"public_claims":[],"search":null}).to_string(),
            &prepared,
            &options,
            "lb_input_omitted_comparison"
        )
        .is_err());
        let ambiguous = json!({"kind":"glossary","topic":"晨星","predicate":"alias","text":"晨星确定指甲", "context":"本次活动", "evidence_ids":["e1"],"target":null,"member":null,"uncertain":false,"expires_days":null,"novelty":"new","compared":["config0"],"alias":{"term":"晨星","identity":"config0","qualifier":null}});
        assert!(extract::parse(
            &json!({"changes":[ambiguous],"public_claims":[],"search":null}).to_string(),
            &prepared,
            &options,
            "lb_input_ambiguous_identity"
        )
        .is_err());
    }
}
