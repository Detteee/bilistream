use super::*;
use crate::notify::llm::streams::LIVE_FIXTURE;

fn stream_tools(base: &str, key: bool) -> TurnTools {
    let tmp = crate::notify::test_support::TestStore::new("completion-streams");
    tmp.1.write("channels.json", json!({"channels":[{
        "name":"龍巻ちせ","aliases":["小龙"],"platforms":{"youtube":"UCchise","twitch":null},"riot_puuid":null
    }]})).unwrap();
    tmp.1
        .write(
            "config.json",
            json!({"holodex_api_key":if key {"fixture-stream-key"} else {""}}),
        )
        .unwrap();
    let mut tools = TurnTools::for_turn(
        None,
        &Default::default(),
        &tmp.1,
        None,
        &super::super::super::knowledge::SourcePlan::default(),
        None,
    )
    .unwrap();
    tools.streams.as_mut().unwrap().history_base = base.into();
    tools
}

fn result(body: &Value, protocol: Protocol, id: &str) -> String {
    match protocol {
        Protocol::ChatCompletions => tool_text(body, id),
        Protocol::Responses => body["input"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["type"] == "function_call_output" && item["call_id"] == id)
            .unwrap()["output"]
            .as_str()
            .unwrap()
            .into(),
        Protocol::AnthropicMessages => body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|message| message["content"].as_array().into_iter().flatten())
            .find(|item| item["type"] == "tool_result" && item["tool_use_id"] == id)
            .unwrap()["content"]
            .as_str()
            .unwrap()
            .into(),
    }
}

#[tokio::test]
async fn history_tool_round_trip_is_native_on_all_three_completion_protocols() {
    for protocol in [
        Protocol::ChatCompletions,
        Protocol::Responses,
        Protocol::AnthropicMessages,
    ] {
        let ask = match protocol {
            Protocol::ChatCompletions => {
                Reply::tool("history", "stream_history", json!({"query":"小龙"}))
            }
            Protocol::Responses => Reply::ok(
                json!({"output":[{"type":"function_call","call_id":"history","name":"stream_history","arguments":"{\"query\":\"小龙\"}"}]}),
            ),
            Protocol::AnthropicMessages => Reply::ok(
                json!({"content":[{"type":"tool_use","id":"history","name":"stream_history","input":{"query":"小龙"}}]}),
            ),
        };
        let answer = Reply::ok(json!({
            "choices":[{"message":{"content":"记录里有 LTK 大会"}}],
            "output":[{"content":[{"type":"output_text","text":"记录里有 LTK 大会"}]}],
            "content":[{"type":"text","text":"记录里有 LTK 大会"}]
        }));
        let relay = Relay::start([ask, answer]).await;
        let tools = stream_tools(relay.base(), true);
        assert_eq!(
            chat(&client(), &[relay.route(protocol)], &turn(), Some(&tools)).await,
            Ok("记录里有 LTK 大会".into())
        );
        let seen = relay.seen();
        assert_eq!(seen.len(), 2);
        let schemas = seen[0].body["tools"].as_array().unwrap();
        let cores: Vec<_> = schemas
            .iter()
            .map(|schema| {
                if protocol == Protocol::ChatCompletions {
                    &schema["function"]
                } else {
                    schema
                }
            })
            .collect();
        assert_eq!(
            cores
                .iter()
                .map(|core| core["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["live_status", "stream_history"]
        );
        for core in cores {
            let schema = &core[if protocol == Protocol::AnthropicMessages {
                "input_schema"
            } else {
                "parameters"
            }];
            assert_eq!(schema["properties"]["query"]["type"], "string");
            assert_eq!(schema["required"], json!(["query"]));
        }
        let evidence = result(&seen[1].body, protocol, "history");
        assert!(
            evidence.contains("LTK 大会记录")
                && evidence.contains("Holodex")
                && evidence.contains("不覆盖完整活动史")
        );
        assert!(!seen[1].body.to_string().contains("fixture-stream-key"));
        assert_eq!(
            relay.lookups(),
            ["/channels/UCchise/videos?include=mentions&limit=10"]
        );
    }
}

#[tokio::test]
async fn live_and_history_share_two_uses_even_across_relay_failover() {
    let first = Relay::start([
        Reply::tool("live", "live_status", json!({"query":""})),
        Reply::tool("history", "stream_history", json!({"query":"小龙"})),
        Reply::status(503),
    ])
    .await;
    let second = Relay::start([
        Reply::tool("third", "stream_history", json!({"query":"UCchise"})),
        Reply::text("只按已取得的记录回答"),
    ])
    .await;
    let mut tools = stream_tools(first.base(), true);
    tools.search = Some(Arc::new(search_at(first.base())));
    tools.web_uses = 1;
    tools.schemas.push(search::Search::tool());
    let items = vec![serde_json::from_value(json!({
        "id":"video","channel_name":"龍巻ちせ","title":"APEX 新赛季","status":"live",
        "is_placeholder":false,"is_premiere":false,"switchable":false,"reason_keywords":[]
    }))
    .unwrap()];
    let outcome = LIVE_FIXTURE
        .scope(items, first.chat_with_fallback(&second, &tools))
        .await;
    assert_eq!(outcome, Ok("只按已取得的记录回答".into()));
    assert_eq!(first.lookups().len(), 1);
    let seen = second.seen();
    assert_eq!(seen.len(), 2);
    assert!(tool_reference(&seen[0].body).contains("APEX 新赛季"));
    assert!(tool_reference(&seen[0].body).contains("LTK 大会记录"));
    assert!(tool_text(&seen[1].body, "third").contains("查询次数用完"));
}

#[tokio::test]
async fn unoffered_history_and_caption_stream_calls_never_reach_holodex() {
    for caption in [false, true] {
        let relay = Relay::start([
            Reply::tool("history", "stream_history", json!({"query":"小龙"})),
            Reply::text("这轮没有近期记录"),
        ])
        .await;
        let tools = if caption {
            tools_at(relay.base())
        } else {
            stream_tools(relay.base(), false)
        };
        assert!(tools
            .schemas
            .iter()
            .all(|schema| schema["name"] != "stream_history"));
        assert_eq!(
            chat(
                &client(),
                &[relay.route(Protocol::ChatCompletions)],
                &turn(),
                Some(&tools)
            )
            .await,
            Ok("这轮没有近期记录".into())
        );
        assert!(relay.lookups().is_empty());
        assert!(tool_text(&relay.seen()[1].body, "history").contains("未知工具"));
    }
}

#[tokio::test]
async fn retirement_after_model_or_history_response_stops_further_admissions() {
    use std::sync::atomic::{AtomicBool, Ordering};
    for after_history in [false, true] {
        let relay = Relay::start([
            Reply::tool("history", "stream_history", json!({"query":"小龙"})),
            Reply::text("过期的回答不能继续"),
        ])
        .await;
        let live = Arc::new(AtomicBool::new(true));
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let changed = live.clone();
        let count = calls.clone();
        let app = Router::new().route(
            "/channels/{id}/videos",
            get(move || {
                let changed = changed.clone();
                let count = count.clone();
                async move {
                    count.fetch_add(1, Ordering::Relaxed);
                    changed.store(false, Ordering::Release);
                    axum::Json(json!([{"title":"已失效结果","status":"past"}]))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let tools = stream_tools(&base, true);
        let current = || live.load(Ordering::Acquire) && (after_history || relay.seen().is_empty());
        let outcome = chat_guarded(
            &client(),
            &[relay.route(Protocol::ChatCompletions)],
            &turn(),
            Some(&tools),
            &current,
        )
        .await;
        assert_eq!(outcome, Err(Fail::NoRoute));
        assert_eq!(relay.seen().len(), 1);
        assert_eq!(calls.load(Ordering::Relaxed), usize::from(after_history));
        server.abort();
    }
}
