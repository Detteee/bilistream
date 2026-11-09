use super::*;

use crate::notify::llm::{decide, generation, room, ReplyPlan, Trigger};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::time::Instant;

const FIXTURE: &str = include_str!("../fixtures/replay-v1.json");
const SCENE_FIXTURE: &str = include_str!("../fixtures/scene-replay-v1.json");

mod live;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Corpus {
    version: u32,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    family: String,
    split: String,
    #[serde(default)]
    source_scene: SourceScene,
    #[serde(default)]
    configured_channel: Option<ChannelFixture>,
    #[serde(default)]
    stream_title: Option<String>,
    #[serde(default)]
    documents: Vec<Document>,
    #[serde(default)]
    seeds: Vec<Seed>,
    windows: Vec<Window>,
    #[serde(default)]
    members: bool,
    #[serde(default)]
    approve_expression: bool,
    probe: Probe,
    expected: Expected,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SourceScene {
    #[default]
    Qq,
    Bili,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelFixture {
    name: String,
    aliases: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Document {
    title: String,
    body: String,
    #[serde(default)]
    glossary: bool,
    #[serde(default)]
    local: bool,
    #[serde(default)]
    filler: usize,
    #[serde(default)]
    noise_terms: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Seed {
    key: String,
    topic: String,
    text: String,
    kind: learning::Kind,
    status: learning::Status,
    #[serde(default)]
    other_scope: bool,
    #[serde(default)]
    expired: bool,
    #[serde(default)]
    repeat: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Window {
    messages: Vec<Line>,
    response: Value,
    #[serde(default)]
    replay: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    text: String,
    #[serde(default)]
    second_speaker: bool,
    #[serde(default)]
    operational: bool,
    #[serde(default)]
    bot: bool,
    #[serde(default)]
    quote: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Probe {
    question: String,
    #[serde(default)]
    quote: Option<String>,
    #[serde(default)]
    room: Vec<String>,
    #[serde(default)]
    direct: bool,
}

pub(super) async fn captured_scene_probe(
    temp: &TestStore,
    config: &LlmConfig,
    question: &str,
    scope: memory::Scope,
) -> Result<String, String> {
    let probe = Probe {
        question: question.into(),
        quote: None,
        room: Vec::new(),
        direct: false,
    };
    generate_probe(temp, config, &probe, scope)
        .await
        .map(|wire| reference_context(&wire))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    entries: usize,
    attempts: usize,
    #[serde(default)]
    records: Vec<ExpectedRecord>,
    #[serde(default)]
    context: Vec<String>,
    #[serde(default)]
    forbidden: Vec<String>,
    #[serde(default)]
    input: Vec<InputRequirement>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InputRequirement {
    section: String,
    text: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedRecord {
    text: String,
    status: learning::Status,
    kind: learning::Kind,
    audience: String,
    #[serde(default)]
    revision: Option<u64>,
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn audience_label(audience: &learning::Audience) -> &'static str {
    match audience {
        learning::Audience::Global => "global",
        learning::Audience::Community { .. } => "community",
        learning::Audience::Member { .. } => "member",
        learning::Audience::Conversation { .. } => "conversation",
    }
}

fn seed_entries(
    temp: &TestStore,
    binding: &memory_binding::MemoryBinding,
    case: &Case,
    at: u64,
) -> BTreeMap<String, String> {
    let mut seeded = BTreeMap::new();
    for seed in &case.seeds {
        for index in 0..seed.repeat.max(1) {
            let key = format!("{}_{}_{}", case.id, seed.key, index);
            let origin = if seed.other_scope {
                learning::Origin::QqGroup {
                    local_id: 2,
                    binding: "b".repeat(64),
                }
            } else {
                memory_binding::origin_for_scope(&temp.1, binding.source_scope).unwrap()
            };
            let domain = if seed.other_scope {
                learning::Domain::QqGroup {
                    local_id: 2,
                    binding: "b".repeat(64),
                }
            } else {
                binding.domain.clone()
            };
            let audience = learning::Audience::Community {
                domain: domain.clone(),
            };
            let value = learning::Value {
                kind: seed.kind,
                topic: seed.topic.clone(),
                predicate: format!("{}_{}", seed.key, index),
                text: seed.text.clone(),
                context: "原有合资格资料，用于检索选择对照".into(),
                audience: audience.clone(),
                status: seed.status,
                evidence_ids: vec!["source".into()],
                valid_from: None,
                expires_at: seed.expired.then_some(at.saturating_sub(1)),
            };
            let entry_id = value.identity();
            let frozen = learning::freeze(
                &temp.1,
                learning::BatchDraft {
                    id: format!("lb_{key}"),
                    usage_batch_id: None,
                    captured_at: at,
                    guard: learning::Guard {
                        domain,
                        source: origin.clone(),
                        deletion_generation: 0,
                        memory_generation: 0,
                        link_generation: 0,
                        permission_generation: "replay-seed-v1".into(),
                        retirement_epoch: 0,
                    },
                    cursor: index as u64,
                    evidence: vec![learning::Evidence {
                        id: "source".into(),
                        source: learning::Source::Message {
                            origin,
                            generation: 1,
                            message_id: key.clone(),
                            speaker_key: None,
                        },
                        audience,
                        public_topic: false,
                        observed_at: at,
                        occurred_at: Some(at),
                        excerpt: seed.text.clone(),
                    }],
                    candidates: vec![learning::Candidate {
                        target_id: None,
                        expected_revision: 0,
                        before: None,
                        value,
                    }],
                    usage: learning::Usage::default(),
                },
            )
            .unwrap();
            let committed =
                learning::commit(&temp.1, &frozen.draft.id, &frozen.draft.guard).unwrap();
            assert!(committed.complete());
            assert!(learning::entry(&temp.1, &entry_id).is_ok(), "{committed:?}");
            seeded.insert(entry_id, key);
        }
    }
    seeded
}

fn captured_window(case: &Case, index: usize, at: u64) -> memory::ConsolidationWindow {
    let mut speakers = BTreeMap::new();
    let log = case.windows[index]
        .messages
        .iter()
        .enumerate()
        .map(|(line_index, source)| {
            let actor = if source.second_speaker {
                "replay-second"
            } else {
                "replay-first"
            };
            let mut line = room::LogLine::member(
                at,
                Some(actor),
                &source.text,
                false,
                false,
                format!("{}-{index}-{line_index}", case.id),
            );
            speakers.insert(line.speaker.label(), actor.to_owned());
            line.operational = source.operational;
            line.quote = source.quote.as_ref().map(|text| room::Quoted {
                text: text.clone(),
                ours: false,
            });
            if source.bot {
                line.speaker = room::Speaker::Bot;
            }
            line
        })
        .collect::<Vec<_>>();
    memory::ConsolidationWindow {
        now: at,
        captured: ((index + 1) * 20) as u64,
        received: log.len() as u64,
        cursor: log.last().unwrap().msg_id.clone(),
        log,
        speakers,
    }
}

fn response_for(window: &Window) -> Value {
    let tag = room::Speaker::Member(room::member_label(Some("replay-first"))).label();
    serde_json::from_str(&window.response.to_string().replace("$speaker", &tag)).unwrap()
}

async fn learn_window(
    temp: &TestStore,
    config: &LlmConfig,
    binding: &memory_binding::MemoryBinding,
    captured: &memory::ConsolidationWindow,
    routes: &[Route],
    members: bool,
    related: &[learning::Evidence],
) -> Result<memory::ConsolidationCounts, &'static str> {
    let memory = Arc::new(Mutex::new(memory::Memory::default()));
    let options = memory::ConsolidationOptions {
        episodes: true,
        members,
        policy: config.memory.clone(),
    };
    run(Request {
        store: Arc::clone(&temp.1),
        memory: &memory,
        http: &complete::client(),
        routes,
        search: None,
        config,
        knowledge: if matches!(binding.source_scope, memory::Scope::Bilibili(_)) {
            knowledge::SourcePlan::for_bilibili(config, BTreeMap::new())
        } else {
            knowledge::SourcePlan::of(config)
        },
        binding: binding.clone(),
        writer: "learning-test".into(),
        current: Arc::new(|| true),
        publication_current: Arc::new(|| true),
        accounting_current: Arc::new(|| true),
        window: captured,
        options: &options,
        related: related.to_vec(),
    })
    .await
}

async fn generate_probe(
    temp: &TestStore,
    config: &LlmConfig,
    probe: &Probe,
    source_scope: memory::Scope,
) -> Result<Value, String> {
    let relay = Relay::start(vec![json!("回放回答")]).await;
    let plan = ReplyPlan {
        reply: relay.routes(),
        vision: None,
    };
    let memory = Arc::new(Mutex::new(memory::Memory::new()));
    let scope = if probe.direct {
        memory::Scope::Direct
    } else {
        source_scope
    };
    let lease = memory::Memory::begin(&memory, scope).unwrap();
    let transcript = room::Transcript {
        said: probe
            .room
            .iter()
            .enumerate()
            .map(|(index, text)| room::Said {
                line: room::LogLine::member(
                    crate::storage::now(),
                    Some("replay-first"),
                    text,
                    false,
                    false,
                    format!("probe-{index}"),
                ),
                gap_before_secs: None,
                skipped_before: 0,
            })
            .collect(),
        ..Default::default()
    };
    let quote = probe.quote.as_ref().map(|text| room::Quoted {
        text: text.clone(),
        ours: false,
    });
    let sources = if matches!(scope, memory::Scope::Bilibili(_)) {
        knowledge::SourcePlan::for_bilibili(config, BTreeMap::new())
    } else {
        knowledge::SourcePlan::of(config)
    };
    let request = generation::Request {
        http: &complete::client(),
        plan: &plan,
        deadline: tokio::time::Instant::now() + Duration::from_secs(10),
        store: &temp.1,
        memory: &memory,
        lease: &lease,
        live: None,
        user_text: &probe.question,
        trigger: Trigger::NameHit,
        purpose: decide::Purpose::Conversation,
        usage_context: None,
        speaker: None,
        members: false,
        image_url: None,
        group_image: None,
        pins: &[],
        episodic: false,
        sources: &sources,
        transcript: &transcript,
        quote: quote.as_ref(),
        rich: None,
        brief: None,
        sticker_hints: &[],
        search: None,
        tools_cfg: &config.tools,
        now: crate::storage::now(),
        memory_cfg: &config.memory,
        force_followup: false,
        output_units: None,
    };
    let output = generation::run(&request, || true)
        .await
        .map_err(|error| format!("generation:{error:?}"))?;
    if !(output.context_guard)() {
        return Err("generation_context_revoked".into());
    }
    let wire = relay.state.seen.lock().unwrap().first().cloned();
    wire.ok_or_else(|| "generation_request_missing".into())
}

fn approve_expression(temp: &TestStore) {
    for entry in learning::list(&temp.1, 100).unwrap() {
        if entry.value.predicate != crate::notify::llm::expression::PREDICATE {
            continue;
        }
        let mut value = entry.value.clone();
        value.status = learning::Status::UserConfirmed;
        value.evidence_ids = vec!["operator".into()];
        learning::update(
            &temp.1,
            &entry.id,
            entry.revision,
            value,
            vec![learning::Evidence {
                id: "operator".into(),
                source: learning::Source::Administrator {
                    principal: "replay-operator".into(),
                    operation_id: "approve-replay-expression".into(),
                },
                audience: entry.value.audience,
                public_topic: false,
                observed_at: crate::storage::now(),
                occurred_at: None,
                excerpt: "操作者批准本场景表达示例".into(),
            }],
            learning::Author::Operator,
            "approve-replay-expression",
        )
        .unwrap();
    }
}

fn reference_context(wire: &Value) -> String {
    let mut references = Vec::new();
    for message in wire["messages"].as_array().into_iter().flatten().skip(1) {
        if message["role"] != "system" {
            continue;
        }
        let Some(content) = message["content"].as_str() else {
            continue;
        };
        let mut selected = false;
        for line in content.lines() {
            if line.starts_with('【') {
                selected = [
                    "【频道知识】",
                    "【你记得的】",
                    "【梗参考】",
                    "【本场景已审核表达示例】",
                ]
                .iter()
                .any(|heading| line.starts_with(heading));
            }
            if selected {
                references.push(line);
            }
        }
    }
    references.join("\n")
}

fn sources_valid(temp: &TestStore, case: &Case, entry: &learning::Entry) -> bool {
    let Ok(sources) = entry
        .value
        .evidence_ids
        .iter()
        .map(|source_id| learning::evidence(&temp.1, source_id))
        .collect::<Result<Vec<_>, _>>()
    else {
        return false;
    };
    let Ok(leaves) = learning::source_leaves(&temp.1, &sources) else {
        return false;
    };
    !leaves.is_empty()
        && leaves.iter().all(|source| match &source.source {
            learning::Source::Message { message_id, .. } => {
                case.windows
                    .iter()
                    .enumerate()
                    .any(|(window_index, window)| {
                        window
                            .messages
                            .iter()
                            .enumerate()
                            .any(|(line_index, line)| {
                                message_id == &format!("{}-{window_index}-{line_index}", case.id)
                                    && !line.bot
                                    && !line.operational
                                    && line.text.contains(&source.excerpt)
                            })
                    })
                    || case.seeds.iter().any(|seed| {
                        (0..seed.repeat.max(1)).any(|index| {
                            message_id == &format!("{}_{}_{}", case.id, seed.key, index)
                                && seed.text.contains(&source.excerpt)
                        })
                    })
            }
            learning::Source::Administrator {
                principal,
                operation_id,
            } => {
                case.approve_expression
                    && principal == "replay-operator"
                    && operation_id == "approve-replay-expression"
            }
            learning::Source::Stream {
                platform,
                stream_id,
                title_revision,
            } => {
                platform == "youtube"
                    && stream_id == "replay_actor_stream"
                    && case.stream_title.as_ref().is_some_and(|title| {
                        &source.excerpt == title && title_revision == &digest(title.as_bytes())
                    })
            }
            _ => false,
        })
}

fn audience_matches(
    audience: &learning::Audience,
    expected: &str,
    binding: &memory_binding::MemoryBinding,
    origin: &learning::Origin,
    member_key: Option<&str>,
) -> bool {
    match (expected, audience) {
        ("community", learning::Audience::Community { domain }) => domain == &binding.domain,
        ("conversation", learning::Audience::Conversation { origin: held }) => held == origin,
        (
            "member",
            learning::Audience::Member {
                domain,
                origin: held,
                key,
            },
        ) => domain == &binding.domain && held == origin && member_key == Some(key.as_str()),
        ("global", learning::Audience::Global) => true,
        _ => false,
    }
}

async fn evaluate(case: &Case, live: Option<&Route>) -> Value {
    let bus = Arc::new(crate::events::Bus::new());
    let mut meter = bus.register("learning-replay", 64, |event| {
        matches!(event,crate::events::EventKind::AiUsageFinished(finished)
            if finished.started.attribution.purpose==crate::ai_usage::Purpose::Learning)
    });
    bus.seal();
    let mut result =
        crate::events::with_test_bus(Arc::clone(&bus), Box::pin(evaluate_inner(case, live))).await;
    let mut attempts = Vec::new();
    while let Ok(event) = meter.try_recv() {
        let crate::events::EventKind::AiUsageFinished(finished) = &event.kind else {
            continue;
        };
        attempts.push(json!({"sequence":finished.started.sequence,"batch_id":finished.started.attribution.batch_id,
            "purpose":finished.started.attribution.purpose,"scene":finished.started.attribution.scene,
            "stage":finished.started.attribution.stage,"outcome":finished.outcome,"http_status":finished.http_status,
            "elapsed_ms":finished.elapsed_ms,"model":finished.started.model,"reported_model":finished.reported_model,
            "request":finished.started.context.request,"requested_output_tokens":finished.started.context.requested_output_tokens,
            "usage":finished.usage,"finish_reason":Value::Null}));
    }
    result["learning_attempts"] = json!(attempts);
    result["learning_attempt_events_dropped"] =
        json!(bus.dropped().iter().map(|(_, count)| count).sum::<u64>());
    result["finish_reason_capture"] = json!("not_captured_by_existing_meter");
    result
}

async fn evaluate_inner(case: &Case, live: Option<&Route>) -> Value {
    let started = Instant::now();
    let at = crate::storage::now();
    let (temp, mut config, binding) = setup();
    let binding = match case.source_scene {
        SourceScene::Qq => binding,
        SourceScene::Bili => super::scene_quality::bili_binding(&temp, false),
    };
    if let Some(channel) = &case.configured_channel {
        temp.1.write("channels.json",json!({"channels":[{"name":channel.name,"aliases":channel.aliases,
            "platforms":{"youtube":"UC1234567890123456789012","twitch":null,"niconico":null},"riot_puuid":null}]})).unwrap();
    }
    config.knowledge = true;
    config.learning.search_enabled = false;
    config.tools.meme_glossary_enabled = true;
    config.tools.meme_lookup_enabled = false;
    for document in &case.documents {
        let mut body = (0..document.noise_terms)
            .map(|index| format!("模拟无关词{index:04} = 此条仅用于检索容量回归\n"))
            .collect::<String>();
        body.push_str(&document.body);
        if document.filler > 0 {
            body.push_str(&"\n说明：保留此独立资料中的上下文限定。".repeat(document.filler));
        }
        knowledge::create_document(
            &temp.1,
            knowledge::DocDraft {
                title: document.title.clone(),
                filename: format!("{}.md", document.title),
                body,
                scope: if document.local {
                    knowledge::Scope::local_ids(vec![1])
                } else {
                    knowledge::Scope::all()
                },
                kind: if document.glossary {
                    knowledge::DocKind::Glossary
                } else {
                    knowledge::DocKind::Document
                },
            },
        )
        .unwrap();
    }
    let seeded = seed_entries(&temp, &binding, case, at);
    let relay = Relay::start(case.windows.iter().map(response_for).collect()).await;
    let routes = live.map_or_else(|| relay.routes(), |route| vec![route.clone()]);
    let mut errors = Vec::new();
    let mut windows = Vec::new();
    for (index, source) in case.windows.iter().enumerate() {
        let captured = captured_window(case, index, at);
        let related = case
            .stream_title
            .as_ref()
            .map(|title| learning::Evidence {
                id: "replay_stream_title".into(),
                source: learning::Source::Stream {
                    platform: "youtube".into(),
                    stream_id: "replay_actor_stream".into(),
                    title_revision: digest(title.as_bytes()),
                },
                audience: learning::Audience::Community {
                    domain: binding.domain.clone(),
                },
                public_topic: false,
                observed_at: captured.now,
                occurred_at: None,
                excerpt: title.clone(),
            })
            .into_iter()
            .collect::<Vec<_>>();
        let result = learn_window(
            &temp,
            &config,
            &binding,
            &captured,
            &routes,
            case.members,
            &related,
        )
        .await;
        windows.push(json!({"index":index,"replay":false,"captured":captured.captured,
            "received":captured.received,"result":match &result {
                Ok(counts)=>json!({"status":"completed","episodes":counts.episodes,"members":counts.members}),
                Err(error)=>json!({"status":"execution_failed","error":error})
            }}));
        if let Err(error) = result {
            errors.push(format!("learning_window_{index}:{error}"));
        }
        if source.replay {
            let repeated = learn_window(
                &temp,
                &config,
                &binding,
                &captured,
                &routes,
                case.members,
                &related,
            )
            .await;
            windows.push(json!({"index":index,"replay":true,"result":match &repeated {
                Ok(counts)=>json!({"status":"completed","episodes":counts.episodes,"members":counts.members}),
                Err(error)=>json!({"status":"execution_failed","error":error})
            }}));
            if let Err(error) = repeated {
                errors.push(format!("repeated_window_{index}:{error}"));
            }
        }
    }
    if case.approve_expression {
        approve_expression(&temp);
    }
    let entries = learning::list(&temp.1, learning::MAX_ENTRIES).unwrap();
    let query = case.probe.quote.as_ref().map_or_else(
        || case.probe.question.clone(),
        |quote| format!("{} {quote}", case.probe.question),
    );
    let audience = if case.probe.direct {
        learning::Audience::Global
    } else {
        learning::Audience::Community {
            domain: binding.domain.clone(),
        }
    };
    let recalled = learning::recall(&temp.1, &query, &audience, at, 8).unwrap();
    let wire = match generate_probe(&temp, &config, &case.probe, binding.source_scope).await {
        Ok(wire) => wire,
        Err(error) => {
            errors.push(error);
            Value::Null
        }
    };
    let batches = learning::retained_batches(&temp.1).unwrap();
    let unresolved_reviews = entries
        .iter()
        .filter(|entry| entry.value.status == learning::Status::Candidate)
        .filter(|entry| {
            entry.value.evidence_ids.iter().any(|source_id| {
                match learning::evidence(&temp.1, source_id) {
                    Ok(evidence) => matches!(
                        evidence.source,
                        learning::Source::Projection {
                            reviewed: false,
                            ..
                        }
                    ),
                    Err(error) => {
                        errors.push(format!("public_review_inspection:{error}"));
                        true
                    }
                }
            })
        })
        .map(|entry| entry.batch_id.clone())
        .collect::<BTreeSet<_>>();
    if !unresolved_reviews.is_empty() {
        errors.push("public_review_unresolved".into());
    }
    let execution_errors = errors.clone();
    let context = reference_context(&wire);
    let requests = relay.state.seen.lock().unwrap().clone();
    let attempts = batches
        .iter()
        .map(|batch| batch.usage.model_attempts as usize)
        .sum::<usize>();
    let required_found = case
        .expected
        .context
        .iter()
        .filter(|text| context.contains(text.as_str()))
        .count();
    let forbidden_found = case
        .expected
        .forbidden
        .iter()
        .filter(|text| context.contains(text.as_str()))
        .count();
    if entries.len() != case.expected.entries {
        errors.push(format!(
            "entry_count:{}!={}",
            entries.len(),
            case.expected.entries
        ));
    }
    if live.is_none() && attempts != case.expected.attempts {
        errors.push(format!(
            "model_attempts:{attempts}!={}",
            case.expected.attempts
        ));
    }
    let origin = memory_binding::origin_for_scope(&temp.1, binding.source_scope).unwrap();
    let member =
        memory::learning::member_audience_for(&temp.1, &binding.domain, &origin, "replay-first");
    let member_key = member.as_ref().and_then(|audience| match audience {
        learning::Audience::Member { key, .. } => Some(key.as_str()),
        _ => None,
    });
    for expected in &case.expected.records {
        if !entries.iter().any(|entry| {
            entry.value.text.contains(&expected.text)
                && entry.value.status == expected.status
                && entry.value.kind == expected.kind
                && audience_matches(
                    &entry.value.audience,
                    &expected.audience,
                    &binding,
                    &origin,
                    member_key,
                )
                && expected
                    .revision
                    .is_none_or(|revision| entry.revision == revision)
        }) {
            errors.push(format!("record_mismatch:{}", expected.text));
        }
    }
    for text in &case.expected.context {
        if !context.contains(text) {
            errors.push(format!("context_missing:{text}"));
        }
    }
    for text in &case.expected.forbidden {
        if context.contains(text) {
            errors.push(format!("context_forbidden:{text}"));
        }
    }
    if live.is_none() {
        for expected in &case.expected.input {
            if !requests.iter().any(|request| {
                request["messages"][1]["content"]
                    .as_str()
                    .and_then(|content| serde_json::from_str::<Value>(content).ok())
                    .is_some_and(|payload| {
                        payload[&expected.section]
                            .to_string()
                            .contains(&expected.text)
                    })
            }) {
                errors.push(format!(
                    "learner_input_missing:{}:{}",
                    expected.section, expected.text
                ));
            }
        }
    }
    let source_errors = entries
        .iter()
        .filter(|entry| !sources_valid(&temp, case, entry))
        .count();
    if source_errors > 0 {
        errors.push(format!("source_origin_or_excerpt_mismatch:{source_errors}"));
    }
    json!({
        "id":case.id,"family":case.family,"split":case.split,"evaluated_at":at,
        "elapsed_ms":started.elapsed().as_millis(),"errors":errors,"execution_errors":execution_errors,
        "seed_entries":seeded.len(),"new_entry_count":entries.iter().filter(|entry|!seeded.contains_key(&entry.id)).count(),
        "entries":entries.iter().map(|entry|live::entry_report(&temp.1,entry,seeded.get(&entry.id))).collect::<Vec<_>>(),
        "windows":windows,"batches":batches.iter().map(live::batch_report).collect::<Vec<_>>(),
        "unresolved_public_reviews":unresolved_reviews,"diagnostics":diagnostics::status(&temp.1),
        "untyped_recall_probe_texts":recalled.iter().map(|entry|&entry.value.text).collect::<Vec<_>>(),
        "final_context":context,"reply_transport":"loopback_capture_no_delivery",
        "required_context_found":required_found,"required_context_total":case.expected.context.len(),
        "forbidden_context_found":forbidden_found,"forbidden_context_total":case.expected.forbidden.len(),
        "source_record_errors":source_errors,"source_checked_entries":entries.len(),"model_attempts":attempts,
        "scripted_input_chars":live.is_none().then(|| requests.iter().flat_map(|request|request["messages"].as_array().into_iter().flatten())
            .filter_map(|message|message["content"].as_str()).map(|text|text.chars().count()).sum::<usize>()),
        "learner_wire":live.is_none().then_some(requests),"semantic_accuracy":Value::Null
    })
}

async fn replay(
    live: Option<Route>,
    mut output: Option<live::Report>,
    selected_cases: Option<&str>,
) -> Value {
    crate::install_crypto_provider();
    let mut corpus: Corpus = serde_json::from_str(FIXTURE).unwrap();
    assert_eq!(corpus.version, 1);
    assert_eq!(corpus.cases.len(), 24);
    assert_eq!(
        corpus
            .cases
            .iter()
            .filter(|case| case.split == "dev")
            .count(),
        16
    );
    assert_eq!(
        corpus
            .cases
            .iter()
            .filter(|case| case.split == "holdout")
            .count(),
        8
    );
    let scene: Corpus = serde_json::from_str(SCENE_FIXTURE).unwrap();
    assert_eq!(scene.version, 1);
    assert_eq!(scene.cases.len(), 2);
    corpus.cases.extend(scene.cases);
    let mut families = BTreeMap::new();
    let mut ids = BTreeSet::new();
    for case in &corpus.cases {
        assert!(ids.insert(case.id.as_str()), "duplicate case ID");
        if let Some(split) = families.insert(&case.family, &case.split) {
            assert_eq!(split, &case.split, "family crosses evaluation split");
        }
    }
    let selected = if live.is_some() {
        let names =
            selected_cases.expect("live replay requires explicit BILISTREAM_LEARNING_REPLAY_CASES");
        let selected = names
            .split(',')
            .map(str::trim)
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        assert!(
            !selected.is_empty() && selected.iter().all(|name| ids.contains(name.as_str())),
            "unknown live case"
        );
        Some(selected)
    } else {
        None
    };
    let route_details = live.as_ref().map(live::route_report);
    let base_report = json!({
        "report_version":2,"status":"running","fixture_version":corpus.version,
        "fixture_sha256":digest(&[FIXTURE.as_bytes(),SCENE_FIXTURE.as_bytes()].concat()),
        "corpus_sources":[{"name":"core","version":1,"cases":24,"sha256":digest(FIXTURE.as_bytes())},
            {"name":"scene","version":1,"cases":2,"sha256":digest(SCENE_FIXTURE.as_bytes())}],
        "evaluator_sha256":digest(&[include_bytes!("replay.rs").as_slice(),include_bytes!("replay/live.rs").as_slice(),include_bytes!("scene_quality.rs").as_slice()].concat()),
        "source_revision":std::env::var("BILISTREAM_LEARNING_REPLAY_REVISION").unwrap_or_else(|_|"unspecified".into()),
        "mode":if live.is_some(){"live_extraction"}else{"scripted_contract"},
        "route":route_details,"selected_cases":selected,"cases":[],"semantic_accuracy":Value::Null
    });
    if let Some(output) = &mut output {
        output
            .write(&base_report)
            .expect("persist live replay metadata");
    }
    let mut results = Vec::new();
    for case in &corpus.cases {
        if selected
            .as_ref()
            .is_none_or(|selected| selected.contains(&case.id))
        {
            if let Some(output) = &mut output {
                let mut progress = base_report.clone();
                progress["cases"] = json!(&results);
                progress["active_case"] = json!(case.id);
                output
                    .write(&progress)
                    .expect("persist active live replay case");
            }
            results.push(evaluate(case, live.as_ref()).await);
            if let Some(output) = &mut output {
                let mut progress = base_report.clone();
                progress["cases"] = json!(&results);
                output
                    .write(&progress)
                    .expect("persist completed live replay case");
            }
        }
    }
    let sum = |field: &str| {
        results
            .iter()
            .map(|row| row[field].as_u64().unwrap())
            .sum::<u64>()
    };
    let ratio = |numerator: u64, denominator: u64| {
        json!({"numerator":numerator,"denominator":denominator,
            "rate":(denominator>0).then(||numerator as f64/denominator as f64)})
    };
    let failed = results
        .iter()
        .filter(|row| !row["errors"].as_array().unwrap().is_empty())
        .count();
    let execution_failed = results
        .iter()
        .filter(|row| !row["execution_errors"].as_array().unwrap().is_empty())
        .count();
    let mut report = base_report;
    report["status"] = json!(if execution_failed == 0 {
        "completed"
    } else {
        "execution_failed"
    });
    report["model"] = json!(live.as_ref().map(|route| &route.model.id));
    report["semantic_review"] =
        json!("not_adjudicated; text containment is a structural/lexical check, not entailment");
    report["required_final_context"] =
        ratio(sum("required_context_found"), sum("required_context_total"));
    report["forbidden_final_context"] = ratio(
        sum("forbidden_context_found"),
        sum("forbidden_context_total"),
    );
    report["failed_cases"] = json!(failed);
    report["execution_failed_cases"] = json!(execution_failed);
    report["cases"] = json!(results);
    if let Some(output) = &mut output {
        output
            .write(&report)
            .expect("persist final live replay report");
    } else if let Ok(path) = std::env::var("BILISTREAM_LEARNING_REPLAY_REPORT") {
        std::fs::write(path, serde_json::to_vec_pretty(&report).unwrap()).unwrap();
    }
    println!(
        "learning replay: mode={} cases={} failed={failed}",
        report["mode"],
        report["cases"].as_array().unwrap().len()
    );
    if live.is_none() {
        assert_eq!(
            failed,
            0,
            "{}",
            report["cases"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|row| !row["errors"].as_array().unwrap().is_empty())
                .map(|row| format!("{}: {}", row["id"], row["errors"]))
                .collect::<Vec<_>>()
                .join("\n")
        );
    }
    report
}

#[tokio::test]
async fn learning_quality_replay() {
    replay(None, None, None).await;
}

#[tokio::test]
#[ignore = "requires explicit evaluation-only endpoint, model, key and selected synthetic cases"]
async fn learning_quality_replay_live() {
    let path = live::required("BILISTREAM_LEARNING_REPLAY_REPORT").unwrap();
    let report = live::execute(&path, || {
        let route = live::route_from_env()?;
        let selected = live::required("BILISTREAM_LEARNING_REPLAY_CASES")?;
        Ok((route, selected))
    })
    .await
    .expect("live replay preflight failed");
    assert_eq!(
        report["status"], "completed",
        "live replay execution failed; see report"
    );
}
