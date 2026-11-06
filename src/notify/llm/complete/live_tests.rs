use super::*;
use crate::notify::llm::{live as evidence, room, ReplyPlan};
use crate::notify::test_support::TestStore;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::time::Instant;

fn jpeg() -> Arc<[u8]> {
    let mut bytes = Vec::new();
    let image = image::RgbImage::from_pixel(32, 24, image::Rgb([220, 10, 20]));
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 95)
        .encode_image(&image)
        .unwrap();
    bytes.into()
}

fn tools(plan: &ReplyPlan, read: Arc<AtomicUsize>, valid: Arc<AtomicBool>) -> TurnTools {
    let tmp = TestStore::new("live-completion");
    let observed = Instant::now();
    let bytes = jpeg();
    let handle = evidence::Handle::new(move || {
        read.fetch_add(1, Ordering::Relaxed);
        let valid = Arc::clone(&valid);
        Some(evidence::Snapshot {
            frames: vec![evidence::Frame {
                jpeg: Arc::clone(&bytes),
                sampled_at: 1234567890,
                observed_at: observed,
            }],
            source: "房间12；源频道B（来源资料，不是人物识别）".into(),
            current: Arc::new(move || valid.load(Ordering::Acquire)),
        })
    });
    let transcript = room::Transcript {
        said: vec![room::Said {
            line: room::LogLine::member(
                1234567880,
                None,
                "刚才观众说三杀，但需要看实际画面",
                false,
                false,
                "m",
            ),
            gap_before_secs: None,
            skipped_before: 0,
        }],
        quiet_for: None,
        omissions: Vec::new(),
    };
    let quote = room::Quoted {
        text: "不是主播A，问本房间颜色变化".into(),
        ours: false,
    };
    let live = evidence::Turn::new(
        handle,
        "现在红色那块是什么？",
        Some(&quote),
        &transcript,
        plan,
        Instant::now() + Duration::from_secs(60),
    )
    .unwrap();
    TurnTools::for_turn(
        None,
        &Default::default(),
        &tmp.1,
        None,
        &Default::default(),
        Some(live),
    )
    .unwrap()
}

fn ask(protocol: Protocol, id: &str, target: &str) -> Reply {
    match protocol {
        Protocol::ChatCompletions => Reply::tool(id, "live_view", json!({"query":target})),
        Protocol::Responses => Reply::ok(
            json!({"output":[{"type":"function_call","call_id":id,"name":"live_view","arguments":json!({"query":target}).to_string()}]}),
        ),
        Protocol::AnthropicMessages => Reply::ok(
            json!({"content":[{"type":"tool_use","id":id,"name":"live_view","input":{"query":target}}]}),
        ),
    }
}

fn pixels(body: &Value, protocol: Protocol) -> Vec<String> {
    let key = if protocol == Protocol::Responses {
        "input"
    } else {
        "messages"
    };
    body[key]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|message| message["content"].as_array().into_iter().flatten())
        .filter_map(|part| match part["type"].as_str()? {
            "image_url" => part["image_url"]["url"].as_str().map(str::to_owned),
            "input_image" => part["image_url"].as_str().map(str::to_owned),
            "image" => part["source"]["data"]
                .as_str()
                .map(|data| format!("data:image/jpeg;base64,{data}")),
            _ => None,
        })
        .collect()
}

/// Connects the isolated real-cache fixture to the existing model-wire mock.
#[cfg(target_os = "linux")]
pub(crate) async fn assert_live_frame_generation(
    handle: evidence::Handle,
    expected_jpeg: &[u8],
) -> evidence::Guard {
    use crate::notify::llm::{decide, generation, knowledge, memory, Trigger};
    use base64::Engine;

    let protocol = Protocol::ChatCompletions;
    let relay = Relay::start([
        ask(protocol, "cached-frame", "当前直播间"),
        Reply::text("画面中有蓝色方块"),
    ])
    .await;
    let mut route = relay.route(protocol);
    route.model.vision = true;
    let plan = ReplyPlan {
        reply: vec![route],
        vision: None,
    };
    let tmp = TestStore::new("captured-frame-generation");
    let memory = Arc::new(Mutex::new(memory::Memory::new()));
    let lease = memory::Memory::begin(&memory, memory::Scope::Bilibili(42)).unwrap();
    let http = client();
    let sources = knowledge::SourcePlan::default();
    let cfg = crate::notify::config::LlmConfig::default();
    let transcript = room::Transcript::default();
    let job = generation::Request {
        http: &http,
        plan: &plan,
        deadline: Instant::now() + Duration::from_secs(60),
        store: &tmp.1,
        memory: &memory,
        lease: &lease,
        live: Some(handle),
        user_text: "当前直播间的画面是什么颜色？",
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
        quote: None,
        rich: None,
        brief: None,
        sticker_hints: &[],
        search: None,
        tools_cfg: &cfg.tools,
        now: crate::storage::now(),
        memory_cfg: &cfg.memory,
        force_followup: false,
        output_units: Some(20),
    };
    let reply = generation::run(&job, || true).await.unwrap();
    assert_eq!(reply.text, "画面中有蓝色方块");
    let seen = relay.seen();
    assert_eq!(seen.len(), 2);
    assert!(pixels(&seen[0].body, protocol).is_empty());
    let sent = pixels(&seen[1].body, protocol);
    assert_eq!(sent.len(), 1);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(sent[0].split_once(',').unwrap().1)
        .unwrap();
    assert_eq!(bytes, expected_jpeg, "actual cache JPEG reaches model wire");
    let body = seen[1].body.to_string();
    assert!(body.contains("B站直播间弹幕") && body.contains("relay-cache"));
    let guard = reply.live_guard.expect("visual evidence was adopted");
    assert!(guard());
    guard
}

#[tokio::test]
async fn real_jpeg_reaches_each_protocol_after_paired_live_tool_results() {
    use base64::Engine;
    for protocol in [
        Protocol::ChatCompletions,
        Protocol::Responses,
        Protocol::AnthropicMessages,
    ] {
        let relay = Relay::start([
            ask(protocol, "view", "当前直播间"),
            protocol_answer(protocol, "红色方块"),
        ])
        .await;
        let mut route = relay.route(protocol);
        route.model.vision = true;
        let plan = ReplyPlan {
            reply: vec![route],
            vision: None,
        };
        let reads = Arc::new(AtomicUsize::new(0));
        let valid = Arc::new(AtomicBool::new(true));
        let tool = tools(&plan, Arc::clone(&reads), Arc::clone(&valid));
        let result = chat_evidence(&client(), &plan.reply, &turn(), Some(&tool), &|| true)
            .await
            .unwrap();
        assert_eq!(result.text, "红色方块");
        assert!(result.live_seen);
        let guard = result.live_guard.unwrap();
        assert!(guard());
        valid.store(false, Ordering::Release);
        assert!(!guard());
        let seen = relay.seen();
        assert_eq!(seen.len(), 2);
        assert!(pixels(&seen[0].body, protocol).is_empty());
        let sent = pixels(&seen[1].body, protocol);
        assert_eq!(sent.len(), 1);
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(sent[0].split_once(',').unwrap().1)
            .unwrap();
        assert_eq!(bytes.as_slice(), jpeg().as_ref());
        let decoded = image::load_from_memory(&bytes).unwrap().to_rgb8();
        assert!(decoded.get_pixel(12, 12)[0] > 200);
        let key = if protocol == Protocol::Responses {
            "input"
        } else {
            "messages"
        };
        let rows = seen[1].body[key].as_array().unwrap();
        assert!(rows
            .last()
            .unwrap()
            .to_string()
            .contains("程序取得的直播参考"));
        let previous = &rows[rows.len() - 2];
        match protocol {
            Protocol::ChatCompletions => {
                assert_eq!(previous["role"], "tool");
                assert_eq!(previous["tool_call_id"], "view");
                assert_eq!(rows[rows.len() - 3]["tool_calls"][0]["id"], "view");
            }
            Protocol::Responses => {
                assert_eq!(previous["type"], "function_call_output");
                assert_eq!(previous["call_id"], "view");
            }
            Protocol::AnthropicMessages => {
                assert_eq!(previous["content"][0]["type"], "tool_result");
                assert_eq!(previous["content"][0]["tool_use_id"], "view");
            }
        }
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        assert!(seen[1].body.to_string().contains("relay-cache"));
    }
}

#[tokio::test]
async fn mounting_live_does_not_reorder_text_primary_or_read_frames_for_ordinary_answer() {
    let first = Relay::start([Reply::text("普通聊天")]).await;
    let backup = Relay::start([Reply::text("不应到备用")]).await;
    let mut text = first.route(Protocol::ChatCompletions);
    text.model.vision = false;
    let mut vision = backup.route(Protocol::ChatCompletions);
    vision.model.vision = true;
    let plan = ReplyPlan {
        reply: vec![text, vision],
        vision: None,
    };
    let reads = Arc::new(AtomicUsize::new(0));
    let tool = tools(&plan, Arc::clone(&reads), Arc::new(AtomicBool::new(true)));
    let result = chat_evidence(&client(), &plan.reply, &turn(), Some(&tool), &|| true)
        .await
        .unwrap();
    assert_eq!(result.text, "普通聊天");
    assert!(!result.live_seen && result.live_guard.is_none());
    assert_eq!(first.seen().len(), 1);
    assert!(backup.seen().is_empty());
    assert_eq!(reads.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn dynamic_image_rejection_uses_same_frames_and_one_contextual_bridge_on_text_retry() {
    for protocol in [
        Protocol::ChatCompletions,
        Protocol::Responses,
        Protocol::AnthropicMessages,
    ] {
        let relay = Relay::start([
            ask(protocol, "v", "当前直播间"),
            Reply::status(400),
            protocol_answer(protocol, "按描述回答"),
        ])
        .await;
        let bridge = Relay::start([Reply::text("画面有红色方块，无法确认三杀")]).await;
        let mut route = relay.route(protocol);
        route.model.vision = true;
        let plan = ReplyPlan {
            reply: vec![route],
            vision: Some(bridge.route(Protocol::ChatCompletions)),
        };
        let reads = Arc::new(AtomicUsize::new(0));
        let tool = tools(&plan, Arc::clone(&reads), Arc::new(AtomicBool::new(true)));
        assert_eq!(
            chat(&client(), &plan.reply, &turn(), Some(&tool))
                .await
                .unwrap(),
            "按描述回答"
        );
        let seen = relay.seen();
        assert_eq!(seen.len(), 3);
        assert_eq!(pixels(&seen[1].body, protocol).len(), 1);
        assert!(pixels(&seen[2].body, protocol).is_empty());
        let fallback = seen[2].body.to_string();
        assert!(fallback.contains("本次请求没有直播像素") && fallback.contains("画面有红色方块"));
        let bridge_seen = bridge.seen();
        assert_eq!(bridge_seen.len(), 1);
        let body = bridge_seen[0].body.to_string();
        assert!(
            body.contains("现在红色那块是什么？")
                && body.contains("不是主播A")
                && body.contains("观众说三杀")
                && body.contains("不证明像素内容")
        );
        assert!(bridge_seen[0].body["tools"].is_null());
        assert_eq!(
            pixels(&bridge_seen[0].body, Protocol::ChatCompletions),
            pixels(&seen[1].body, protocol)
        );
        assert_eq!(reads.load(Ordering::Relaxed), 1);
    }
}

#[tokio::test]
async fn failed_bridge_is_not_rebought_across_text_provider_failover_and_text_400_is_terminal() {
    for bridge_reply in [Reply::status(503), Reply::text("")] {
        let first = Relay::start([
            ask(Protocol::ChatCompletions, "v", "当前直播间"),
            Reply::status(503),
        ])
        .await;
        let second = Relay::start([Reply::text("无法确认画面")]).await;
        let bridge = Relay::start([bridge_reply]).await;
        let mut a = first.route(Protocol::ChatCompletions);
        a.model.vision = false;
        let mut b = second.route(Protocol::ChatCompletions);
        b.model.vision = false;
        let plan = ReplyPlan {
            reply: vec![a, b],
            vision: Some(bridge.route(Protocol::ChatCompletions)),
        };
        let reads = Arc::new(AtomicUsize::new(0));
        let tool = tools(&plan, Arc::clone(&reads), Arc::new(AtomicBool::new(true)));
        let result = chat_evidence(&client(), &plan.reply, &turn(), Some(&tool), &|| true)
            .await
            .unwrap();
        assert!(!result.live_seen && result.live_guard.is_none());
        assert_eq!(bridge.seen().len(), 1);
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        assert!(second.seen()[0]
            .body
            .to_string()
            .contains("没有取得可用的Image View描述"));
    }
    let first = Relay::start([Reply::status(400)]).await;
    let next = Relay::start([Reply::text("不应重试")]).await;
    let plan = ReplyPlan {
        reply: vec![
            first.route(Protocol::ChatCompletions),
            next.route(Protocol::ChatCompletions),
        ],
        vision: None,
    };
    let reads = Arc::new(AtomicUsize::new(0));
    let tool = tools(&plan, Arc::clone(&reads), Arc::new(AtomicBool::new(true)));
    assert_eq!(
        chat(&client(), &plan.reply, &turn(), Some(&tool)).await,
        Err(Fail::BadRequest)
    );
    assert!(next.seen().is_empty());
    assert_eq!(reads.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn rejected_image_without_bridge_reports_missing_evidence_and_no_adopted_guard() {
    let relay = Relay::start([
        ask(Protocol::ChatCompletions, "v", "当前直播间"),
        Reply::status(400),
        Reply::text("没看清"),
    ])
    .await;
    let plan = ReplyPlan {
        reply: vec![relay.route(Protocol::ChatCompletions)],
        vision: None,
    };
    let tool = tools(
        &plan,
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(true)),
    );
    let result = chat_evidence(&client(), &plan.reply, &turn(), Some(&tool), &|| true)
        .await
        .unwrap();
    assert!(!result.live_seen && result.live_guard.is_none());
    assert!(relay.seen()[2]
        .body
        .to_string()
        .contains("不能声称看见场景"));
}

#[tokio::test]
async fn retired_adopted_source_stops_after_model_reply_before_another_request() {
    let relay = Relay::start([
        ask(Protocol::ChatCompletions, "v", "当前直播间"),
        Reply::text("旧画面答复"),
    ])
    .await;
    let plan = ReplyPlan {
        reply: vec![relay.route(Protocol::ChatCompletions)],
        vision: None,
    };
    let reads = Arc::new(AtomicUsize::new(0));
    let valid = Arc::new(AtomicBool::new(true));
    let tool = tools(&plan, Arc::clone(&reads), Arc::clone(&valid));
    let current = || {
        if relay.seen().len() >= 2 {
            valid.store(false, Ordering::Release);
        }
        true
    };
    assert_eq!(
        chat_guarded(&client(), &plan.reply, &turn(), Some(&tool), &current).await,
        Err(Fail::NoRoute)
    );
    assert_eq!(reads.load(Ordering::Relaxed), 1);
    assert_eq!(relay.seen().len(), 2);
}

#[tokio::test]
async fn dynamic_pixels_can_fail_over_to_another_vision_route_without_reselecting() {
    let first = Relay::start([
        ask(Protocol::ChatCompletions, "view", "当前直播间"),
        Reply::status(400),
    ])
    .await;
    let second = Relay::start([protocol_answer(Protocol::Responses, "备用看到了红块")]).await;
    let bridge = Relay::start([Reply::text("不应识别")]).await;
    let plan = ReplyPlan {
        reply: vec![
            first.route(Protocol::ChatCompletions),
            second.route(Protocol::Responses),
        ],
        vision: Some(bridge.route(Protocol::ChatCompletions)),
    };
    let reads = Arc::new(AtomicUsize::new(0));
    let tool = tools(&plan, Arc::clone(&reads), Arc::new(AtomicBool::new(true)));
    assert_eq!(
        chat(&client(), &plan.reply, &turn(), Some(&tool))
            .await
            .unwrap(),
        "备用看到了红块"
    );
    assert_eq!(reads.load(Ordering::Relaxed), 1);
    assert!(bridge.seen().is_empty());
    assert_eq!(
        pixels(&first.seen()[1].body, Protocol::ChatCompletions),
        pixels(&second.seen()[0].body, Protocol::Responses)
    );
    assert!(
        !second.seen()[0].body.to_string().contains("tool_calls"),
        "原生工具JSON不跨协议"
    );
}

#[tokio::test]
async fn entire_native_tool_batch_is_paired_before_the_live_reference() {
    let reply = Reply::ok(
        json!({"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[
            {"id":"v","type":"function","function":{"name":"live_view","arguments":"{\"query\":\"当前直播间\"}"}},
            {"id":"unknown","type":"function","function":{"name":"invented_tool","arguments":"{}"}}
        ]}}]}),
    );
    let relay = Relay::start([reply, Reply::text("有红块")]).await;
    let plan = ReplyPlan {
        reply: vec![relay.route(Protocol::ChatCompletions)],
        vision: None,
    };
    let tool = tools(
        &plan,
        Arc::new(AtomicUsize::new(0)),
        Arc::new(AtomicBool::new(true)),
    );
    assert_eq!(
        chat(&client(), &plan.reply, &turn(), Some(&tool))
            .await
            .unwrap(),
        "有红块"
    );
    let seen = relay.seen();
    let rows = seen[1].body["messages"].as_array().unwrap();
    assert_eq!(rows[rows.len() - 2]["tool_call_id"], "unknown");
    assert_eq!(rows[rows.len() - 3]["tool_call_id"], "v");
    assert_eq!(
        rows[rows.len() - 4]["tool_calls"].as_array().unwrap().len(),
        2
    );
    assert_eq!(pixels(&seen[1].body, Protocol::ChatCompletions).len(), 1);
}

#[tokio::test]
async fn qq_generation_ignores_a_live_handle_and_does_not_inject_stream_snapshot() {
    use crate::notify::llm::{decide, generation, knowledge, memory, Trigger};
    let relay = Relay::start([Reply::text("生活话题")]).await;
    let plan = ReplyPlan {
        reply: vec![relay.route(Protocol::ChatCompletions)],
        vision: None,
    };
    let tmp = TestStore::new("qq-no-live");
    let memory = Arc::new(Mutex::new(memory::Memory::new()));
    let lease = memory::Memory::begin(&memory, memory::Scope::Group(7)).unwrap();
    let reads = Arc::new(AtomicUsize::new(0));
    let read = Arc::clone(&reads);
    let handle = evidence::Handle::new(move || {
        read.fetch_add(1, Ordering::Relaxed);
        None
    });
    let http = client();
    let sources = knowledge::SourcePlan::default();
    let cfg = crate::notify::config::LlmConfig::default();
    let transcript = room::Transcript::default();
    let job = generation::Request {
        http: &http,
        plan: &plan,
        deadline: Instant::now() + Duration::from_secs(60),
        store: &tmp.1,
        memory: &memory,
        lease: &lease,
        live: Some(handle),
        user_text: "今晚晚饭吃什么？",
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
        quote: None,
        rich: None,
        brief: None,
        sticker_hints: &[],
        search: None,
        tools_cfg: &cfg.tools,
        now: 10,
        memory_cfg: &cfg.memory,
        force_followup: false,
        output_units: None,
    };
    let reply = generation::run(&job, || true).await.unwrap();
    assert_eq!(reply.text, "生活话题");
    assert!(reply.live_guard.is_none());
    let seen = relay.seen();
    assert_eq!(seen.len(), 1);
    let body = seen[0].body.to_string();
    assert!(
        !body.contains("【直播摘要】")
            && !body.contains("relay-cache")
            && !body.contains("live_view")
    );
    assert!(pixels(&seen[0].body, Protocol::ChatCompletions).is_empty());
    assert_eq!(reads.load(Ordering::Relaxed), 0);
}
