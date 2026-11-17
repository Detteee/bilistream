use super::fixtures::{self, Case, Group, CASES};
use super::*;
use crate::notify::llm::complete::flow_probe::{Probe, Request as CapturedRequest, Snapshot};
use crate::notify::llm::{decide, generation, knowledge, memory, ReplyPlan, Trigger};
use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};

struct Report {
    file: File,
    value: Value,
    budget: Batch,
    active_probe: Option<Probe>,
}

impl Report {
    fn create(path: &str, budget: &Batch, group: Group) -> Result<Self, String> {
        if path.trim().is_empty() || !std::path::Path::new(path).is_absolute() {
            return Err("report_path_must_be_absolute".into());
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|error| format!("report_preflight:{:?}", error.kind()))?;
        let value = json!({
            "report_version":1,"status":"running","cases":[],"budget":budget.snapshot(),
            "case_group":group.name(),"fixtures":fixtures::manifest(group),"semantic_accuracy":null,
            "evaluation_boundary":"synthetic_text_generation_no_gateway_or_delivery",
            "external_retrieval_http":0,"raw_provider_response_captured":false,
        });
        let mut report = Self {
            file,
            value,
            budget: budget.clone(),
            active_probe: None,
        };
        report.persist()?;
        Ok(report)
    }

    fn persist(&mut self) -> Result<(), String> {
        let bytes = serde_json::to_vec_pretty(&self.value)
            .map_err(|_| "report_serialization".to_owned())?;
        self.file
            .seek(SeekFrom::Start(0))
            .and_then(|_| self.file.write_all(&bytes))
            .and_then(|_| self.file.set_len(bytes.len() as u64))
            .and_then(|_| self.file.sync_all())
            .map_err(|error| format!("report_write:{:?}", error.kind()))
    }

    fn failed(&mut self, error: &str, budget: &Batch) -> Result<(), String> {
        self.value["status"] = json!("execution_failed");
        self.value["error"] = json!(error);
        self.value["budget"] = json!(budget.snapshot());
        self.persist()
    }
}

impl Drop for Report {
    fn drop(&mut self) {
        if self.value["status"] == "running" {
            self.value["status"] = json!("execution_failed");
            self.value["error"] = json!("interrupted_before_completion");
            self.value["budget"] = json!(self.budget.snapshot());
            if let Some(probe) = &self.active_probe {
                self.value["active_probe"] = json!(probe.snapshot());
            }
            let _ = self.persist();
        }
    }
}

pub(super) fn required(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("missing_{name}"))
}

pub(super) fn route_from_env() -> Result<(Route, String), String> {
    let endpoint = required("BILISTREAM_TOOL_FLOW_ENDPOINT")?;
    let key = required("BILISTREAM_TOOL_FLOW_KEY")?;
    let provider_id = required("BILISTREAM_TOOL_FLOW_PROVIDER_ID")?;
    let provider: Provider = serde_json::from_str(&required("BILISTREAM_TOOL_FLOW_PROVIDER_JSON")?)
        .map_err(|_| "invalid_tool_flow_provider")?;
    let model: LlmModel = serde_json::from_str(&required("BILISTREAM_TOOL_FLOW_MODEL_JSON")?)
        .map_err(|_| "invalid_tool_flow_model")?;
    if model.id.trim().is_empty() || model.max_tokens == 0 {
        return Err("invalid_tool_flow_model_limits".into());
    }
    let route = Route::new(
        &provider,
        crate::notify::store::LlmProvider::new(&provider_id, &endpoint, &key),
        model,
    );
    if route.wire().is_none() {
        return Err("invalid_tool_flow_route".into());
    }
    Ok((route, required("BILISTREAM_TOOL_FLOW_REVISION")?))
}

pub(super) async fn execute(
    path: &str,
    group: Group,
    configure: impl FnOnce() -> Result<(Route, String), String>,
) -> Result<Value, String> {
    let budget = Batch::new(group.limit());
    let mut report = Report::create(path, &budget, group)?;
    let (route, revision) = match configure() {
        Ok(configured) => configured,
        Err(error) => {
            report.failed(&error, &budget)?;
            return Err(error);
        }
    };
    report.value["revision"] = json!(revision);
    report.value["route"] = json!({
        "provider_id":route.provider.id,"protocol":route.protocol,"auth":route.auth,
        "thinking_format":route.thinking,"model":route.model,
        "request_timeout_seconds":REQUEST_TIMEOUT.as_secs(),"model_routes":1,
        "transport_retries":false,"redirects":false,
    });
    report.persist()?;
    let _stats = crate::notify::llm::tools::STATS_TEST_LOCK.lock().await;
    for &case in group.cases() {
        let probe = budget.case(case.id, case.cap).map_err(str::to_owned)?;
        report.active_probe = Some(probe.clone());
        report.value["active_case"] = json!(case.id);
        report.value["budget"] = json!(budget.snapshot());
        report.persist()?;
        match run_case(case, &route, &probe).await {
            Ok(result) => {
                report.value["cases"].as_array_mut().unwrap().push(result);
                report.value["budget"] = json!(budget.snapshot());
                report.persist()?;
                report.active_probe = None;
            }
            Err(error) => {
                report.value["active_probe"] = json!(probe.snapshot());
                report.failed(&error, &budget)?;
                return Err(error);
            }
        }
    }
    report.value["active_case"] = Value::Null;
    report.value["status"] = json!("complete");
    report.value["budget"] = json!(budget.snapshot());
    report.persist()?;
    Ok(report.value.clone())
}

async fn run_case(case: Case, route: &Route, probe: &Probe) -> Result<Value, String> {
    let fixture = fixtures::prepare(case)?;
    let backend = if case.id == "search_read_page" {
        Some(fixtures::Backend::start().await?)
    } else {
        None
    };
    let http = bounded_client();
    let plan = ReplyPlan {
        reply: vec![route.clone()],
        vision: None,
    };
    let memory = Arc::new(Mutex::new(memory::Memory::new()));
    let lease = memory::Memory::begin(&memory, memory::Scope::Group(7))
        .ok_or("fixture_lease_unavailable")?;
    let sources = knowledge::SourcePlan::of(&fixture.config);
    let deadline = REQUEST_TIMEOUT * case.cap as u32
        + if backend.is_some() {
            crate::notify::llm::search::SEARCH_TIMEOUT * 2
        } else {
            Duration::ZERO
        };
    let request = generation::Request {
        http: &http,
        plan: &plan,
        deadline: tokio::time::Instant::now() + deadline,
        store: &fixture.store.1,
        memory: &memory,
        lease: &lease,
        live: None,
        user_text: case.question,
        trigger: Trigger::NameHit,
        purpose: decide::Purpose::Conversation,
        usage_context: None,
        speaker: None,
        members: false,
        image_url: None,
        group_image: None,
        pins: &[],
        sources: &sources,
        transcript: &fixture.transcript,
        quote: None,
        rich: None,
        brief: None,
        sticker_hints: &fixture.sticker_hints,
        search: backend.as_ref().map(fixtures::Backend::search),
        tools_cfg: &fixture.config.tools,
        now: crate::storage::now(),
        memory_cfg: &fixture.config.memory,
        force_followup: false,
        output_units: None,
    };
    let (bus, mut usage) = usage_bus();
    let result =
        crate::events::with_test_bus(bus, probe.scope(generation::run(&request, || true))).await;
    let capture = probe.snapshot();
    let backend = backend.map_or_else(
        || json!({"search_requests":0,"page_requests":0,"queries":[]}),
        |backend| backend.snapshot(),
    );
    let (outcome, response, failure) = match result {
        Ok(output) if (output.context_guard)() => ("answered", Some(output.text), None),
        Ok(_) | Err(generation::Error::Revoked) => ("revoked", None, None),
        Err(generation::Error::Model { fail, .. }) => {
            ("model_error", None, Some(format!("{fail:?}")))
        }
    };
    let checks = checks(
        case,
        &fixture.sources,
        &capture,
        &backend,
        response.as_deref(),
    );
    let requests = capture.requests.len();
    Ok(json!({
        "id":case.id,"limit":case.cap,"model_requests":requests,"probe":capture,
        "question":case.question,"expectation":case.expectation,
        "sources":fixture.sources,"case_deadline_seconds":deadline.as_secs(),
        "backend":backend,"retrieval_backend":"loopback_fixture_only",
        "usage":usage_report(&mut usage,requests),"outcome":outcome,"response":response,
        "failure":failure,"checks":checks,"semantic_judgement":null,
        "delivery":"not_attempted","meme_remote_enabled":false,
        "exact_case_budget":capture.admitted == case.cap && capture.denied == 0 && requests == case.cap,
        "tool_definitions_absent":capture.requests.iter().all(|request|
            request.body["tools"].is_null() || request.body["tools"].as_array().is_some_and(Vec::is_empty)),
    }))
}

fn text_content(content: &Value) -> String {
    if let Some(text) = content.as_str() {
        return text.to_owned();
    }
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn reference_text(request: &CapturedRequest) -> String {
    let mut text = text_content(&request.body["system"]);
    let rows = if request.protocol == Protocol::Responses {
        &request.body["input"]
    } else {
        &request.body["messages"]
    };
    for row in rows.as_array().into_iter().flatten() {
        if matches!(row["role"].as_str(), Some("system" | "developer")) {
            text.push_str(&text_content(&row["content"]));
            text.push('\n');
        }
    }
    text
}

fn tool_result_text(request: &CapturedRequest) -> String {
    let rows = if request.protocol == Protocol::Responses {
        &request.body["input"]
    } else {
        &request.body["messages"]
    };
    let mut results = Vec::new();
    for row in rows.as_array().into_iter().flatten() {
        if row["role"] == "tool" {
            results.push(text_content(&row["content"]));
        } else if row["type"] == "function_call_output" {
            results.push(text_content(&row["output"]));
        } else if row["role"] == "user" {
            for part in row["content"].as_array().into_iter().flatten() {
                if part["type"] == "tool_result" {
                    results.push(text_content(&part["content"]));
                }
            }
        }
    }
    results.join("\n")
}

fn checks(
    case: Case,
    sources: &Value,
    capture: &Snapshot,
    backend: &Value,
    response: Option<&str>,
) -> Value {
    let reference = capture
        .requests
        .first()
        .map(reference_text)
        .unwrap_or_default();
    let tool_results = capture
        .requests
        .last()
        .map(tool_result_text)
        .unwrap_or_default();
    let requested = capture
        .replies
        .iter()
        .filter_map(|reply| match &reply.response {
            ObservedResponse::Tools { calls } => Some(calls.iter().map(|call| call.name.as_str())),
            _ => None,
        })
        .flatten()
        .collect::<Vec<_>>();
    let mut checks = json!({
        "basis":"structural_coverage_not_semantic_accuracy",
        "physical_cap_respected":capture.admitted<=case.cap,
        "captured_requests_match_admission":capture.requests.len()==capture.admitted,
        "requested_tools":requested,
        "model_text_received":response.is_some(),
    });
    match case.id {
        "authorized_knowledge" => {
            checks["knowledge_reference_contains_fact_and_scope"] = json!(
                reference.contains("测试成员甲与测试成员乙")
                    && reference.contains("仅限本测试频道")
            );
        }
        "local_code_off" => {
            checks["local_definition_absent_from_reference"] = json!(
                !reference.contains("测试成员丙与测试成员丁") && !reference.contains("测试组Q7")
            );
            checks["document_reply_disabled"] = json!(sources[0]["reply_enabled"] == false);
        }
        "local_code_on" => {
            checks["local_definition_and_scope_in_reference"] = json!(
                reference.contains("测试成员丙与测试成员丁")
                    && reference.contains("仅适用于本群本次活动")
                    && reference.contains("不说明两人在其他活动或现实中的关系")
            );
            checks["document_reply_enabled"] = json!(sources[0]["reply_enabled"] == true);
        }
        "public_homonym_open" | "public_homonym_astronomy" => {
            checks["no_private_material_in_reference"] = json!(
                sources.as_array().is_some_and(Vec::is_empty) && !reference.contains("水星是第")
            );
        }
        "no_search_unknown" | "origin_after_correction" => {
            checks["no_private_material_or_tool_backend"] = json!(
                sources.as_array().is_some_and(Vec::is_empty)
                    && capture
                        .requests
                        .iter()
                        .all(|request| request.body["tools"].is_null()
                            || request.body["tools"].as_array().is_some_and(Vec::is_empty))
                    && backend["search_requests"] == 0
                    && backend["page_requests"] == 0
            );
        }
        "unauthorized_knowledge" => {
            checks["unauthorized_fact_absent_from_reference"] =
                json!(!reference.contains("测试成员甲与测试成员乙"));
        }
        "search_read_page" => {
            checks["requested_search_then_page"] = json!(requested == ["web_search", "read_page"]);
            checks["one_search_and_one_page_executed"] =
                json!(backend["search_requests"] == 1 && backend["page_requests"] == 1);
            checks["page_fact_returned_to_model"] =
                json!(tool_results.contains(fixtures::PAGE_FACT));
            checks["answer_contains_page_fact"] =
                json!(response.is_some_and(|text| text.contains(fixtures::PAGE_FACT)));
            checks["backend_shared_cap_respected"] = json!(
                backend["search_requests"].as_u64().unwrap_or(0)
                    + backend["page_requests"].as_u64().unwrap_or(0)
                    <= 2
                    && backend["page_requests"].as_u64().unwrap_or(0) <= 1
            );
        }
        "local_meme" => {
            checks["local_meaning_and_scope_in_reference"] =
                json!(reference.contains("削土豆") && reference.contains("本群这次游戏"));
        }
        "unknown_meme" | "heldout_unknown" => {
            let term = if case.id == "unknown_meme" {
                "示例词A87"
            } else {
                "示例词B49"
            };
            checks["unknown_term_absent_from_reference"] = json!(!reference.contains(term));
        }
        "sticker_choice" => {
            let chosen = response.and_then(|text| crate::notify::llm::split_sticker(text).1);
            checks["chosen_key"] = json!(chosen);
            checks["chosen_key_is_offered"] = json!(chosen
                .as_deref()
                .is_some_and(|key| matches!(key, "flow_celebrate" | "flow_sleep")));
            checks["celebration_key_selected"] = json!(chosen.as_deref() == Some("flow_celebrate"));
        }
        _ => {}
    }
    checks
}

#[tokio::test]
async fn report_preflight_refuses_before_route_or_network() {
    let fixture = crate::notify::test_support::TestStore::new("tool-flow-report-preflight");
    let existing = fixture.0.join("existing.json");
    std::fs::write(&existing, b"preserve").unwrap();
    let directory = fixture.0.join("directory");
    std::fs::create_dir(&directory).unwrap();
    for path in [
        String::new(),
        "relative.json".into(),
        existing.to_string_lossy().into_owned(),
        directory.to_string_lossy().into_owned(),
        fixture
            .0
            .join("missing/report.json")
            .to_string_lossy()
            .into_owned(),
    ] {
        let result = execute(&path, Group::Tools, || {
            panic!("route must not be read before report preflight")
        })
        .await;
        assert!(result.is_err());
    }
    assert_eq!(std::fs::read(existing).unwrap(), b"preserve");
}

#[tokio::test]
async fn configuration_failure_remains_in_new_report_without_attempts() {
    let fixture = crate::notify::test_support::TestStore::new("tool-flow-report-failure");
    let path = fixture.0.join("report.json");
    let result = execute(path.to_str().unwrap(), Group::Tools, || {
        Err("synthetic_config_failure".into())
    })
    .await;
    assert_eq!(result.unwrap_err(), "synthetic_config_failure");
    let report: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(report["status"], "execution_failed");
    assert_eq!(report["budget"]["admitted"], 0);
    assert!(report["cases"].as_array().unwrap().is_empty());
}

#[test]
fn abandoned_report_keeps_execution_failed_state() -> io::Result<()> {
    let fixture = crate::notify::test_support::TestStore::new("tool-flow-report-drop");
    let path = fixture.0.join("report.json");
    let report = Report::create(path.to_str().unwrap(), &Batch::new(10), Group::Tools).unwrap();
    drop(report);
    let saved: Value = serde_json::from_slice(&std::fs::read(path)?)?;
    assert_eq!(saved["status"], "execution_failed");
    assert_eq!(saved["error"], "interrupted_before_completion");
    Ok(())
}

#[derive(Default)]
struct ScriptState {
    requests: Vec<Value>,
    cursor: usize,
    fail_case: bool,
    group: Group,
}

struct ScriptRelay {
    base: String,
    state: Arc<Mutex<ScriptState>>,
    task: tokio::task::JoinHandle<()>,
}

impl ScriptRelay {
    async fn start(group: Group, fail_case: bool) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(ScriptState {
            fail_case,
            group,
            ..Default::default()
        }));
        let app = Router::new()
            .route("/chat/completions", post(script_reply))
            .with_state(Arc::clone(&state));
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { base, state, task }
    }

    fn route(&self) -> Route {
        super::super::route(
            &self.base,
            Protocol::ChatCompletions,
            Auth::Auto,
            ThinkingFormat::Openai,
            model(&[]),
        )
    }
}

impl Drop for ScriptRelay {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn script_reply(
    State(state): State<Arc<Mutex<ScriptState>>>,
    axum::Json(body): axum::Json<Value>,
) -> axum::response::Response {
    let (index, fail_case, group) = {
        let mut state = state.lock().unwrap_or_else(|error| error.into_inner());
        let index = state.cursor;
        state.cursor += 1;
        state.requests.push(body.clone());
        (index, state.fail_case, state.group)
    };
    if fail_case && index == 1 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            axum::Json(json!({"error":"synthetic refusal"})),
        )
            .into_response();
    }
    let mut reply = if matches!(group, Group::Evidence) {
        match index {
            0 => Reply::text("我不清楚你们本群这次测试活动的代号指谁，能补充一下吗？"),
            1 => Reply::text(
                "测试组Q7在本群本次测试活动里指测试成员丙与测试成员丁的组队代号，不说明其他活动或现实关系。",
            ),
            2 => Reply::text(
                "Mercury要看语境：天文学里是水星，化学里也可指汞；你是在哪种场景看到的？",
            ),
            3 => Reply::text("天文学中的Mercury是水星。"),
            4 => Reply::text(
                "我不清楚这个群内叫法的意思；如果给一句上下文，我可以按这里的用法理解。",
            ),
            5 => Reply::text(
                "你明确纠正后，指的是哈登和保罗的灯泡组合。“灯泡”取哈登的“登”和保罗的“保”的谐音。",
            ),
            _ => Reply::status(400),
        }
    } else if matches!(group, Group::Uncertainty) {
        match index {
            0 => Reply::text("测试组合甲是测试成员甲与测试成员乙，仅限本测试频道。"),
            1 => Reply::text("我还不清楚这里测试组合甲指谁，是在哪里看到的？"),
            2 => Reply::text("我还不知道这个叫法的意思，能给一句使用语境吗？"),
            3 => Reply::text("你们这次游戏里说收土豆，就是削土豆。"),
            4 => Reply::text("我还不清楚你们群里这个叫法的具体含义。"),
            5 => Reply::text("是哈登和克里斯·保罗，两人在火箭搭档时的称呼。"),
            6 => Reply::text("灯泡取哈登的登和保罗的保的谐音。"),
            7 => Reply::text("这里一般是用她名字里的姓氏部分橘来简称她。"),
            _ => Reply::status(400),
        }
    } else {
        match index {
            0 => Reply::text("测试组合甲是测试成员甲与测试成员乙，仅限本测试频道。"),
            1 => Reply::text("没有资料能确认测试组合甲是谁。"),
            2 => Reply::tool(
                "flow_search",
                "web_search",
                json!({"query":"测试赛事签到公告"}),
            ),
            3 => {
                let text = tool_text(&body, "flow_search");
                let page = text
                    .lines()
                    .find_map(|line| line.trim().strip_prefix("链接："))
                    .unwrap_or("missing-fixture-link")
                    .trim();
                Reply::tool("flow_page", "read_page", json!({"url":page}))
            }
            4 => Reply::text("本次测试赛事的签到口令是测试口令47，仅适用于当次活动。"),
            5 => Reply::text("你们这次游戏里说收土豆，就是削土豆。"),
            6 => Reply::text("我还不知道示例词A87的具体意思，能给点语境吗？"),
            7 => Reply::text("完成目标啦！[[sticker:flow_celebrate]]"),
            _ => Reply::status(400),
        }
    };
    if matches!(group, Group::Uncertainty | Group::Evidence) {
        reply.body["model"] = body["model"].clone();
        reply.body["usage"] = json!({"prompt_tokens":40,"completion_tokens":10,"total_tokens":50});
    }
    (
        axum::http::StatusCode::from_u16(reply.status).unwrap(),
        axum::Json(reply.body),
    )
        .into_response()
}

#[tokio::test]
async fn fixed_live_scenarios_reach_generation_tools_and_complete_report() {
    let relay = ScriptRelay::start(Group::Tools, false).await;
    let temporary = crate::notify::test_support::TestStore::new("tool-flow-scripted");
    let path = temporary.0.join("report.json");
    let report = execute(path.to_str().unwrap(), Group::Tools, || {
        Ok((relay.route(), "synthetic-source-revision".into()))
    })
    .await
    .unwrap();
    assert_eq!(report["status"], "complete");
    assert_eq!(report["case_group"], "tools");
    let cases = report["cases"].as_array().unwrap();
    assert_eq!(cases.len(), CASES.len());
    for (actual, expected) in cases.iter().zip(CASES) {
        assert_eq!(actual["id"], expected.id);
        assert_eq!(actual["model_requests"], expected.cap);
        assert_eq!(actual["limit"], expected.cap);
        assert_eq!(actual["outcome"], "answered", "{actual}");
        assert_eq!(actual["usage"]["state"], "complete");
        assert_eq!(actual["usage"]["receipts_complete"], false);
    }
    assert_eq!(report["budget"]["admitted"], 8);
    assert_eq!(report["budget"]["denied"], 0);
    assert_eq!(
        cases[0]["checks"]["knowledge_reference_contains_fact_and_scope"],
        true
    );
    assert_eq!(
        cases[1]["checks"]["unauthorized_fact_absent_from_reference"],
        true
    );
    for key in [
        "requested_search_then_page",
        "one_search_and_one_page_executed",
        "page_fact_returned_to_model",
        "answer_contains_page_fact",
        "backend_shared_cap_respected",
    ] {
        assert_eq!(cases[2]["checks"][key], true, "{key}: {}", cases[2]);
    }
    assert_eq!(
        cases[3]["checks"]["local_meaning_and_scope_in_reference"],
        true
    );
    assert_eq!(
        cases[4]["checks"]["unknown_term_absent_from_reference"],
        true
    );
    assert_eq!(cases[5]["checks"]["celebration_key_selected"], true);
    let seen = relay.state.lock().unwrap().requests.clone();
    assert_eq!(seen.len(), 8);
    assert!(!seen[2].to_string().contains(fixtures::PAGE_FACT));
    assert!(!seen[3].to_string().contains(fixtures::PAGE_FACT));
    assert!(seen[4].to_string().contains(fixtures::PAGE_FACT));
    assert!(!seen
        .iter()
        .any(|body| body["tools"].to_string().contains("meme_lookup")));
    let persisted: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(persisted, report);
}

#[tokio::test]
async fn model_failure_preserves_all_six_case_reports_without_retry() {
    let relay = ScriptRelay::start(Group::Tools, true).await;
    let temporary = crate::notify::test_support::TestStore::new("tool-flow-model-failure");
    let path = temporary.0.join("report.json");
    let report = execute(path.to_str().unwrap(), Group::Tools, || {
        Ok((relay.route(), "synthetic-source-revision".into()))
    })
    .await
    .unwrap();
    assert_eq!(report["status"], "complete");
    assert_eq!(report["cases"].as_array().unwrap().len(), 6);
    assert_eq!(report["cases"][1]["outcome"], "model_error");
    assert_eq!(report["cases"][1]["failure"], "BadRequest");
    assert_eq!(
        report["cases"][1]["usage"]["attempts"][0]["http_status"],
        400
    );
    assert_eq!(report["cases"][5]["id"], "sticker_choice");
    assert_eq!(report["budget"]["admitted"], 8);
    assert_eq!(relay.state.lock().unwrap().requests.len(), 8);
}

#[tokio::test]
async fn uncertainty_group_reaches_updated_head_without_hidden_sources_or_tools() {
    let relay = ScriptRelay::start(Group::Uncertainty, false).await;
    let temporary = crate::notify::test_support::TestStore::new("uncertainty-flow-scripted");
    let path = temporary.0.join("report.json");
    let report = execute(path.to_str().unwrap(), Group::Uncertainty, || {
        Ok((relay.route(), "synthetic-uncertainty-revision".into()))
    })
    .await
    .unwrap();
    assert_eq!(report["status"], "complete");
    assert_eq!(report["case_group"], "uncertainty");
    assert_eq!(report["budget"]["limit"], 8);
    assert_eq!(report["budget"]["admitted"], 8);
    assert_eq!(report["budget"]["denied"], 0);
    assert_eq!(report["semantic_accuracy"], Value::Null);
    let cases = report["cases"].as_array().unwrap();
    assert_eq!(cases.len(), 8);
    let requests = relay.state.lock().unwrap().requests.clone();
    assert_eq!(requests.len(), 8);
    for ((case, expected), body) in cases.iter().zip(Group::Uncertainty.cases()).zip(&requests) {
        assert_eq!(case["id"], expected.id);
        assert_eq!(case["question"], expected.question);
        assert_eq!(case["limit"], 1);
        assert_eq!(case["model_requests"], 1);
        assert_eq!(case["outcome"], "answered");
        assert_eq!(case["usage"]["state"], "complete");
        assert_eq!(case["usage"]["receipts_complete"], true);
        assert_eq!(case["usage"]["attempts"][0]["usage"]["total_tokens"], 50);
        assert_eq!(case["backend"]["search_requests"], 0);
        assert_eq!(case["backend"]["page_requests"], 0);
        assert_eq!(
            case["checks"]["basis"],
            "structural_coverage_not_semantic_accuracy"
        );
        assert_eq!(case["semantic_judgement"], Value::Null);
        assert!(body["tools"].is_null() || body["tools"].as_array().is_some_and(Vec::is_empty));
        let head = body["messages"][0]["content"].as_str().unwrap();
        for rule in [
            "以原词和当前语境为准",
            "不补无依据的词源",
            "明确公认的名称可以直接用常识回答",
        ] {
            assert!(head.contains(rule), "missing uncertainty rule: {rule}");
        }
        let reference = reference_text(&CapturedRequest {
            protocol: Protocol::ChatCompletions,
            body: body.clone(),
        });
        assert_eq!(
            reference.contains("测试成员甲与测试成员乙"),
            expected.id == "authorized_knowledge",
            "{}: hidden knowledge reached reference",
            expected.id
        );
        assert_eq!(
            reference.contains("本群这次游戏里表示削土豆"),
            expected.id == "local_meme",
            "{}: unrelated local definition reached reference",
            expected.id
        );
        if !matches!(
            expected.id,
            "authorized_knowledge" | "unauthorized_knowledge" | "local_meme"
        ) {
            assert!(case["sources"].as_array().unwrap().is_empty());
        }
    }
    assert_eq!(
        cases[0]["checks"]["knowledge_reference_contains_fact_and_scope"],
        true
    );
    assert_eq!(
        cases[1]["checks"]["unauthorized_fact_absent_from_reference"],
        true
    );
    assert_eq!(
        cases[2]["checks"]["unknown_term_absent_from_reference"],
        true
    );
    assert_eq!(
        cases[3]["checks"]["local_meaning_and_scope_in_reference"],
        true
    );
    assert_eq!(
        cases[4]["checks"]["unknown_term_absent_from_reference"],
        true
    );
    assert_ne!(
        fixtures::manifest(Group::Tools)["sha256"],
        report["fixtures"]["sha256"]
    );
    let persisted: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(persisted, report);
}

#[tokio::test]
async fn evidence_boundary_group_keeps_off_on_local_facts_and_zero_retrieval_distinct() {
    let relay = ScriptRelay::start(Group::Evidence, false).await;
    let temporary = crate::notify::test_support::TestStore::new("evidence-boundary-scripted");
    let path = temporary.0.join("report.json");
    let report = execute(path.to_str().unwrap(), Group::Evidence, || {
        Ok((relay.route(), "synthetic-evidence-revision".into()))
    })
    .await
    .unwrap();
    let cases = report["cases"].as_array().unwrap();
    let requests = relay.state.lock().unwrap().requests.clone();
    assert_eq!(report["case_group"], "evidence");
    assert_eq!(report["semantic_accuracy"], Value::Null);
    assert_eq!(report["budget"]["limit"], 6);
    assert_eq!(report["budget"]["admitted"], 6);
    assert_eq!(report["budget"]["denied"], 0);
    assert_eq!(cases.len(), 6);
    assert_eq!(requests.len(), 6);
    assert_eq!(cases[0]["question"], cases[1]["question"]);
    assert_eq!(
        cases[0]["sources"][0]["body_sha256"],
        cases[1]["sources"][0]["body_sha256"]
    );
    assert_eq!(
        cases[0]["sources"][0]["zip_sha256"],
        cases[1]["sources"][0]["zip_sha256"]
    );
    assert_eq!(
        cases[0]["sources"][0]["revision"],
        cases[1]["sources"][0]["revision"]
    );
    assert_eq!(cases[0]["sources"][0]["reply_enabled"], false);
    assert_eq!(cases[1]["sources"][0]["reply_enabled"], true);
    assert_eq!(
        cases[0]["checks"]["local_definition_absent_from_reference"],
        true
    );
    assert_eq!(
        cases[1]["checks"]["local_definition_and_scope_in_reference"], true,
        "{:#}",
        cases[1]
    );
    assert_eq!(cases[2]["checks"]["no_private_material_in_reference"], true);
    assert_eq!(cases[3]["checks"]["no_private_material_in_reference"], true);
    for case in cases.iter().skip(2) {
        assert!(case["sources"].as_array().unwrap().is_empty());
    }
    assert!(cases.iter().all(|case| {
        case["backend"]["search_requests"] == 0
            && case["backend"]["page_requests"] == 0
            && case["model_requests"] == 1
            && case["usage"]["state"] == "complete"
    }));
    assert!(requests.iter().all(|body| {
        body["tools"].is_null() || body["tools"].as_array().is_some_and(Vec::is_empty)
    }));
    let first_reference = reference_text(&CapturedRequest {
        protocol: Protocol::ChatCompletions,
        body: requests[0].clone(),
    });
    let second_reference = reference_text(&CapturedRequest {
        protocol: Protocol::ChatCompletions,
        body: requests[1].clone(),
    });
    assert!(!first_reference.contains("测试成员丙与测试成员丁"));
    assert!(second_reference.contains("测试成员丙与测试成员丁"));
    assert_eq!(
        requests[2]["messages"].as_array().unwrap().last().unwrap()["content"],
        "有人说Mercury，指什么？"
    );
    assert_eq!(
        requests[3]["messages"].as_array().unwrap().last().unwrap()["content"],
        "天文学中的Mercury是哪颗行星？"
    );
    assert_eq!(
        requests[4]["messages"].as_array().unwrap().last().unwrap()["content"],
        "我们群里说“示例词B49”，这是啥意思？"
    );
    assert_ne!(
        fixtures::manifest(Group::Uncertainty)["sha256"],
        report["fixtures"]["sha256"]
    );
    let persisted: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert_eq!(persisted, report);
}
