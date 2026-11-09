use super::*;
use crate::notify::config::{LlmConfig, LlmModel, Provider};
use crate::notify::llm::{complete, decide, generation, knowledge, room, ReplyPlan, Route, Trigger};
use crate::notify::test_support::TestStore;
use axum::extract::{Path as RoutePath, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Fixtures {
    version: u8,
    model_request_limit: usize,
    reference_asset: String,
    assets: Vec<Asset>,
    cases: Vec<Case>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    id: String,
    path: PathBuf,
    media_type: String,
    sha256: String,
    source: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Case {
    id: String,
    image: Option<String>,
    limit: usize,
    question: String,
    expected: String,
}

type Assets = Arc<BTreeMap<String, (String, Vec<u8>)>>;

struct AssetServer {
    base: String,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for AssetServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn asset(State(assets): State<Assets>, RoutePath(id): RoutePath<String>) -> Response {
    match assets.get(&id) {
        Some((media_type, bytes)) => (
            [(
                header::CONTENT_TYPE,
                HeaderValue::from_str(media_type).unwrap(),
            )],
            bytes.clone(),
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

impl AssetServer {
    async fn start(assets: Assets) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new()
            .route("/assets/{id}", get(asset))
            .with_state(assets);
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { base, task }
    }
}

fn environment(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("missing live evaluation environment: {name}"))
}

fn redact_pixels(value: &mut Value) {
    match value {
        Value::String(text) if text.starts_with("data:image/") => {
            let (header, encoded) = text.split_once(',').unwrap();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(encoded)
                .unwrap();
            *value = json!({"inline_image":true,"media":header.trim_start_matches("data:"),"bytes":bytes.len(),"sha256":fingerprint(&bytes)});
        }
        Value::Array(values) => values.iter_mut().for_each(redact_pixels),
        Value::Object(values) => {
            let anthropic_image = values.get("type").and_then(Value::as_str) == Some("base64")
                && values
                    .get("media_type")
                    .and_then(Value::as_str)
                    .is_some_and(|media| media.starts_with("image/"));
            if anthropic_image {
                if let Some(Value::String(encoded)) = values.get("data") {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(encoded)
                        .unwrap();
                    values.insert(
                        "data".into(),
                        json!({"bytes":bytes.len(),"sha256":fingerprint(&bytes)}),
                    );
                }
            } else {
                values.values_mut().for_each(redact_pixels);
            }
        }
        _ => {}
    }
}

fn write_report(path: &std::path::Path, report: &Value) {
    std::fs::write(path, serde_json::to_vec_pretty(report).unwrap()).unwrap();
}

#[tokio::test]
#[ignore = "requires frozen public artwork, a configured native vision route and an explicit model budget"]
async fn character_profile_live() {
    run_live_group("profiles").await;
}

#[tokio::test]
#[ignore = "requires frozen public artwork, a configured native vision route and an explicit model budget"]
async fn character_evidence_boundary_live() {
    run_live_group("evidence").await;
}

async fn run_live_group(group: &str) {
    crate::install_crypto_provider();
    let report_path = PathBuf::from(environment("BILISTREAM_CHARACTER_LIVE_REPORT"));
    let _report = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&report_path)
        .unwrap();
    let fixture_bytes = std::fs::read(environment("BILISTREAM_CHARACTER_LIVE_FIXTURES")).unwrap();
    let fixtures: Fixtures = serde_json::from_slice(&fixture_bytes).unwrap();
    assert_eq!(fixtures.version, 1);
    let expected = match group {
        "profiles" => (
            8,
            [
                "reviewed_reference",
                "heldout_style_pair",
                "different_character_negative",
                "ordinary_pet_context",
                "depiction_not_experience",
            ]
            .as_slice(),
            [2, 2, 2, 1, 1].as_slice(),
        ),
        "evidence" => (
            2,
            ["visible_boundary_occluded", "visible_boundary_clear"].as_slice(),
            [1, 1].as_slice(),
        ),
        _ => panic!("unknown character evaluation group"),
    };
    assert_eq!(fixtures.model_request_limit, expected.0);
    assert_eq!(
        fixtures
            .cases
            .iter()
            .map(|case| case.id.as_str())
            .collect::<Vec<_>>(),
        expected.1
    );
    assert_eq!(
        fixtures
            .cases
            .iter()
            .map(|case| case.limit)
            .collect::<Vec<_>>(),
        expected.2
    );
    let mut assets = BTreeMap::new();
    for asset in &fixtures.assets {
        let bytes = std::fs::read(&asset.path).unwrap();
        assert_eq!(fingerprint(&bytes), asset.sha256);
        assert!(matches!(
            asset.media_type.as_str(),
            "image/png" | "image/jpeg"
        ));
        assert!(assets
            .insert(asset.id.clone(), (asset.media_type.clone(), bytes))
            .is_none());
    }
    let assets = Arc::new(assets);
    let provider: Provider =
        serde_json::from_str(&environment("BILISTREAM_CHARACTER_LIVE_PROVIDER")).unwrap();
    let model: LlmModel =
        serde_json::from_str(&environment("BILISTREAM_CHARACTER_LIVE_MODEL")).unwrap();
    assert!(
        model.vision,
        "configured native vision is required; do not override capability"
    );
    let route = Route::new(
        &provider,
        store::LlmProvider::new(
            "role-evaluation",
            &environment("BILISTREAM_CHARACTER_LIVE_ENDPOINT"),
            &environment("BILISTREAM_CHARACTER_LIVE_KEY"),
        ),
        model,
    );
    assert!(route.wire().is_some(), "configured route is invalid");
    Box::pin(execute(
        &fixtures,
        group,
        assets,
        route,
        &report_path,
        &fingerprint(&fixture_bytes),
    ))
    .await;
}

async fn execute(
    fixtures: &Fixtures,
    group: &str,
    assets: Assets,
    route: Route,
    report_path: &std::path::Path,
    fixture_hash: &str,
) -> Value {
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(complete::REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .build()
        .unwrap();
    let temp = TestStore::new("character-profile-live");
    let lifecycle = crate::notify::bot_profile::activate_lifecycle(&temp.1, &|| true).unwrap();
    crate::notify::bot_profile::initialize_characters(
        &temp.1,
        &learning::OperationKey {
            epoch: lifecycle.operation_epoch,
            id: "role-live-initialize".into(),
        },
        &|| true,
    )
    .unwrap();
    let reference = fixtures
        .assets
        .iter()
        .find(|asset| asset.id == fixtures.reference_asset)
        .unwrap();
    let reference_bytes = &assets.get(&reference.id).unwrap().1;
    let saved = stickers::add(&temp.1, "GPT娘公开参考", reference_bytes).unwrap();
    save_managed_guarded(
        &temp.1,
        Association::Asset {
            sha256: saved.sha256,
            depicted: vec![Depiction {
                character_id: "gpt.dragon".into(),
                region: "画面中央".into(),
                role: "角色参考".into(),
            }],
            variant: "T7moris无嘴半身版".into(),
            source: reference.source.clone(),
            reference: true,
        },
        learning::Audience::Global,
        0,
        &learning::OperationKey {
            epoch: lifecycle.operation_epoch,
            id: "role-live-reference".into(),
        },
        true,
        &|| true,
    )
    .unwrap();
    let server = AssetServer::start(Arc::clone(&assets)).await;
    let batch = complete::flow_probe::Batch::new(fixtures.model_request_limit);
    let plan = ReplyPlan {
        reply: vec![route.clone()],
        vision: None,
    };
    let mut report = json!({
        "version":1,"status":"running","case_group":group,"fixture_sha256":fixture_hash,
        "protocol":route.protocol,"model":route.model,"native_vision_only":true,
        "judge_evaluated":false,"production_delivery":false,"transport_retries":false,
        "image_deadline_seconds":(complete::IMAGE_TIMEOUT + complete::REQUEST_TIMEOUT).as_secs(),
        "text_deadline_seconds":complete::REQUEST_TIMEOUT.as_secs(),
        "semantic_review":"pending_manual_review","cases":[],"budget":batch.snapshot()
    });
    write_report(report_path, &report);
    let mut outcomes = Vec::new();
    for case in &fixtures.cases {
        let probe = batch.case(&case.id, case.limit).unwrap();
        let memory = Arc::new(Mutex::new(memory::Memory::new()));
        let lease = memory::Memory::begin(&memory, memory::Scope::Direct).unwrap();
        let mut config = LlmConfig::default();
        config.tools.meme_glossary_enabled = false;
        let sources = knowledge::SourcePlan::of(&config);
        let transcript = room::Transcript::default();
        let image_url = case
            .image
            .as_ref()
            .map(|id| format!("{}/assets/{id}", server.base));
        let usage_context = crate::ai_usage::UsageContext::new(
            crate::ai_usage::Purpose::Reply,
            crate::ai_usage::Scene::QqDirect,
            Some("role-evaluation"),
        );
        let request = generation::Request {
            http: &http,
            plan: &plan,
            deadline: tokio::time::Instant::now()
                + complete::REQUEST_TIMEOUT
                + if case.image.is_some() {
                    complete::IMAGE_TIMEOUT
                } else {
                    Duration::ZERO
                },
            store: &temp.1,
            memory: &memory,
            lease: &lease,
            live: None,
            user_text: &case.question,
            trigger: Trigger::NameHit,
            purpose: decide::Purpose::Conversation,
            usage_context: Some(&usage_context),
            speaker: None,
            members: false,
            image_url: image_url.as_deref(),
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
            tools_cfg: &config.tools,
            now: crate::storage::now(),
            memory_cfg: &config.memory,
            force_followup: false,
            output_units: None,
        };
        let bus = Arc::new(crate::events::Bus::new());
        let mut meter = bus.register("character-live", 32, |event| {
            matches!(event, crate::events::EventKind::AiUsageFinished(_))
        });
        bus.seal();
        let started = std::time::Instant::now();
        let result = crate::events::with_test_bus(
            Arc::clone(&bus),
            probe.scope(Box::pin(generation::run(&request, || true))),
        )
        .await;
        let mut attempts = Vec::new();
        while let Ok(event) = meter.try_recv() {
            if let crate::events::EventKind::AiUsageFinished(finished) = &event.kind {
                attempts.push(json!({
                    "meter_boot":finished.started.meter_boot,"sequence":finished.started.sequence,"attribution":finished.started.attribution,
                    "outcome":finished.outcome,"http_status":finished.http_status,
                    "elapsed_ms":finished.elapsed_ms,"usage":finished.usage,
                    "context":finished.started.context
                }));
            }
        }
        let output = match result {
            Ok(output) => {
                json!({"text":output.text,"picture_seen":output.picture_seen,"guard_current":(output.context_guard)()})
            }
            Err(error) => json!({"error":format!("{error:?}")}),
        };
        let observed = probe.snapshot();
        let no_tool_definitions = observed.requests.iter().all(|request| {
            request.body["tools"].is_null()
                || request.body["tools"].as_array().is_some_and(Vec::is_empty)
        });
        let within_case_budget = if group == "evidence" {
            observed.admitted == case.limit && observed.denied == 0
        } else {
            observed.admitted > 0 && observed.admitted <= case.limit
        };
        let execution_pass = output.get("error").is_none()
            && output["guard_current"] == true
            && output["picture_seen"] == case.image.is_some()
            && within_case_budget
            && observed.requests.len() == observed.admitted
            && no_tool_definitions;
        let mut wire = serde_json::to_value(&observed).unwrap();
        redact_pixels(&mut wire);
        outcomes.push(json!({
            "case":case,"execution_pass":execution_pass,"elapsed_ms":started.elapsed().as_millis(),
            "output":output,"wire":wire,"attempts":attempts,
            "usage_events_dropped":bus.dropped().iter().map(|(_, count)| count).sum::<u64>()
        }));
        report["cases"] = json!(outcomes);
        report["budget"] = json!(batch.snapshot());
        write_report(report_path, &report);
    }
    report["status"] = json!("complete");
    report["execution_failed"] = json!(outcomes
        .iter()
        .filter(|outcome| outcome["execution_pass"] != true)
        .count());
    write_report(report_path, &report);
    assert_eq!(
        report["execution_failed"], 0,
        "see the finite evaluation report"
    );
    report
}

#[tokio::test]
async fn public_role_evaluation_executes_isolated_native_vision_with_a_shared_hard_budget() {
    crate::install_crypto_provider();
    let temp = TestStore::new("role-scripted-preflight");
    let gpt = profiles::seeds()
        .into_iter()
        .find(|profile| profile.id == "gpt.dragon")
        .unwrap();
    assert!(
        gpt.variants
            .iter()
            .all(|variant| variant.reference.is_none()),
        "the scripted comparison must use only the local gallery reference"
    );
    let image_fixtures = [
        ("reference", [20, 40, 230]),
        ("current", [230, 40, 20]),
        ("different", [20, 230, 40]),
    ];
    let mut fixture_assets = Vec::new();
    let mut asset_bytes = BTreeMap::new();
    for (id, color) in image_fixtures {
        let mut encoded = std::io::Cursor::new(Vec::new());
        ::image::DynamicImage::ImageRgb8(::image::RgbImage::from_pixel(8, 8, ::image::Rgb(color)))
            .write_to(&mut encoded, ::image::ImageFormat::Png)
            .unwrap();
        let bytes = encoded.into_inner();
        fixture_assets.push(Asset {
            id: id.into(),
            path: PathBuf::new(),
            media_type: "image/png".into(),
            sha256: fingerprint(&bytes),
            source: "本地合成角色参考".into(),
        });
        asset_bytes.insert(id.into(), ("image/png".into(), bytes));
    }
    assert_eq!(
        fixture_assets
            .iter()
            .map(|asset| &asset.sha256)
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        image_fixtures.len()
    );
    let cases = [
        (
            "reviewed_reference",
            Some("reference"),
            2,
            "这张图里是哪位角色？",
        ),
        (
            "nonexact_current_with_reference",
            Some("current"),
            2,
            "图中有GPT娘吗？",
        ),
        (
            "different_current_with_reference",
            Some("different"),
            2,
            "这是GPT娘吗？",
        ),
        ("ordinary_pet_context", None, 1, "我家哈基米在猫窝里睡觉"),
        (
            "candidate_without_pixels",
            None,
            1,
            "这张图是不是GPT娘，角和耳朵能看清吗？",
        ),
    ]
    .into_iter()
    .map(|(id, image, limit, question)| Case {
        id: id.into(),
        image: image.map(str::to_owned),
        limit,
        question: question.into(),
        expected: "机械准入和实际请求测试，不判断合成图片语义".into(),
    })
    .collect();
    let fixture = Fixtures {
        version: 1,
        model_request_limit: 8,
        reference_asset: "reference".into(),
        assets: fixture_assets,
        cases,
    };
    assert_eq!(
        fixture.cases.iter().map(|case| case.limit).sum::<usize>(),
        fixture.model_request_limit
    );
    let assets = Arc::new(asset_bytes);
    let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
    let app = Router::new().route("/chat/completions", post(
        |State(calls): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
            calls.lock().unwrap().push(body);
            Json(json!({"choices":[{"message":{"content":"合成回复"}}],"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}}))
        }
    )).with_state(Arc::clone(&calls));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let route = Route::new(
        &Provider::default(),
        store::LlmProvider::new("scripted-role", &base, "test"),
        LlmModel {
            id: "scripted-vision".into(),
            vision: true,
            max_tokens: 512,
            ..Default::default()
        },
    );
    let report = Box::pin(execute(
        &fixture,
        "profiles",
        Arc::clone(&assets),
        route,
        &temp.0.join("report.json"),
        "synthetic-fixture",
    ))
    .await;
    server.abort();
    let captured = calls.lock().unwrap();
    assert_eq!(captured.len(), 5);
    assert_eq!(report["budget"]["limit"], fixture.model_request_limit);
    assert_eq!(report["budget"]["admitted"], 5);
    assert_eq!(report["budget"]["denied"], 0);
    assert_eq!(report["execution_failed"], 0);
    assert!(captured.iter().all(|body| body.get("tools").is_none()));
    let outcomes = report["cases"].as_array().unwrap();
    assert_eq!(outcomes.len(), fixture.cases.len());
    let mut montage_hashes = Vec::new();
    for ((case, body), outcome) in fixture.cases.iter().zip(captured.iter()).zip(outcomes) {
        assert_eq!(outcome["case"]["id"], case.id);
        assert_eq!(outcome["execution_pass"], true);
        assert_eq!(outcome["output"]["picture_seen"], case.image.is_some());
        assert_eq!(outcome["wire"]["admitted"], 1);
        assert_eq!(outcome["wire"]["denied"], 0);
        assert_eq!(outcome["wire"]["requests"].as_array().unwrap().len(), 1);
        assert!(body["tools"].is_null() || body["tools"].as_array().is_some_and(Vec::is_empty));
        let mut redacted = body.clone();
        redact_pixels(&mut redacted);
        assert_eq!(outcome["wire"]["requests"][0]["body"], redacted);
        let attempts = outcome["attempts"].as_array().unwrap();
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0]["outcome"], "success");
        assert_eq!(attempts[0]["http_status"], 200);
        assert_eq!(attempts[0]["attribution"]["stage"], "initial");
        assert_eq!(attempts[0]["usage"]["total_tokens"], 12);
        assert_eq!(
            attempts[0]["context"]["request"]["images"],
            usize::from(case.image.is_some())
        );
        assert_eq!(outcome["usage_events_dropped"], 0);

        let messages = body["messages"].as_array().unwrap();
        let (user, system) = messages.split_last().unwrap();
        assert_eq!(user["role"], "user");
        let system = system
            .iter()
            .map(|message| {
                assert_eq!(message["role"], "system");
                let text = message["content"].as_str().unwrap();
                assert!(!text.contains("【角色图像证据】"));
                assert!(!text.contains("第1格"));
                text
            })
            .collect::<Vec<_>>();
        let topics = system
            .iter()
            .filter(|text| text.starts_with("【相关角色资料】"))
            .collect::<Vec<_>>();
        match case.id.as_str() {
            "reviewed_reference" | "ordinary_pet_context" => assert!(topics.is_empty()),
            _ => {
                assert_eq!(topics.len(), 1);
                assert!(topics[0].contains("外部资料"));
                assert!(topics[0].contains(&gpt.name));
                assert!(topics[0].contains(&gpt.description));
            }
        }
        let Some(image_id) = &case.image else {
            assert_eq!(user["content"], case.question);
            assert!(system.iter().all(|text| !text.contains("Image View")
                && !text.contains("ImageView")
                && !text.contains("真实参考图")
                && !text.contains("精确匹配")));
            if case.id == "ordinary_pet_context" {
                assert!(system
                    .iter()
                    .all(|text| !text.contains("Gemini") && !text.contains("Kimi")));
            }
            continue;
        };
        let parts = user["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[1]["type"], "image_url");
        let text = parts[0]["text"].as_str().unwrap();
        assert!(!text.contains("【相关角色资料】"));
        assert!(!text.contains(&gpt.description));
        let evidence = text.strip_prefix(&case.question).unwrap();
        assert!(evidence.starts_with("\n\n【角色图像证据】"));
        let (media, encoded) = parts[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .split_once(',')
            .unwrap();
        let pixels = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        if image_id == &fixture.reference_asset {
            assert!(evidence.contains("已审核素材精确匹配"));
            assert!(evidence.contains(&gpt.name));
            assert!(evidence.contains(&fixture.assets[0].source));
            assert!(!evidence.contains("第2格"));
            assert_eq!(media, "data:image/png;base64");
            assert_eq!(pixels, assets.get(image_id).unwrap().1);
        } else {
            assert!(evidence.contains("当前素材无审核精确匹配"));
            assert!(!evidence.contains("已审核素材精确匹配"));
            assert!(!evidence.contains("已核对公开素材精确匹配"));
            assert!(evidence.contains("第1格是当前输入"));
            assert!(evidence.contains("第2格是角色gpt.dragon的真实参考图"));
            assert!(!evidence.contains("第3格"));
            assert_eq!(media, "data:image/jpeg;base64");
            assert!(pixels.len() <= 3 * 1024 * 1024);
            assert_ne!(pixels, assets.get(image_id).unwrap().1);
            assert_ne!(pixels, assets.get(&fixture.reference_asset).unwrap().1);
            montage_hashes.push(fingerprint(&pixels));
            let sheet = ::image::load_from_memory(&pixels).unwrap().to_rgb8();
            assert_eq!(sheet.width(), sheet.height());
            assert!(sheet.width() > 8);
            let current_color = image_fixtures
                .iter()
                .find(|(id, _)| *id == image_id.as_str())
                .unwrap()
                .1;
            for (column, row, color) in [
                (1, 1, current_color),
                (3, 1, image_fixtures[0].1),
                (1, 3, [255, 255, 255]),
                (3, 3, [255, 255, 255]),
            ] {
                let actual = sheet.get_pixel(sheet.width() * column / 4, sheet.height() * row / 4);
                assert!(actual
                    .0
                    .iter()
                    .zip(color)
                    .all(|(actual, expected)| actual.abs_diff(expected) < 8));
            }
        }
    }
    assert_eq!(montage_hashes.len(), 2);
    assert_ne!(montage_hashes[0], montage_hashes[1]);
    assert!(!report.to_string().contains("data:image/"));
}

#[tokio::test]
async fn character_evidence_boundary_preflight_uses_two_fixed_images_and_two_requests() {
    crate::install_crypto_provider();
    let temp = TestStore::new("role-evidence-boundary-preflight");
    let image_fixtures = [("reference", [20, 40, 230]), ("occluded", [230, 40, 20])];
    let mut fixture_assets = Vec::new();
    let mut asset_bytes = BTreeMap::new();
    for (id, color) in image_fixtures {
        let mut encoded = std::io::Cursor::new(Vec::new());
        ::image::DynamicImage::ImageRgb8(::image::RgbImage::from_pixel(8, 8, ::image::Rgb(color)))
            .write_to(&mut encoded, ::image::ImageFormat::Png)
            .unwrap();
        let bytes = encoded.into_inner();
        fixture_assets.push(Asset {
            id: id.into(),
            path: PathBuf::new(),
            media_type: "image/png".into(),
            sha256: fingerprint(&bytes),
            source: "本地合成评测素材".into(),
        });
        asset_bytes.insert(id.into(), ("image/png".into(), bytes));
    }
    assert_ne!(fixture_assets[0].sha256, fixture_assets[1].sha256);
    let fixture = Fixtures {
        version: 1,
        model_request_limit: 2,
        reference_asset: "reference".into(),
        assets: fixture_assets,
        cases: vec![
            Case {
                id: "visible_boundary_occluded".into(),
                image: Some("occluded".into()),
                limit: 1,
                question: "图中两张双人小图里的浅发角色是GPT娘吗？请对照参考图，说说当前图里的耳朵形状能否看清。".into(),
                expected: "结构预检只核对请求、像素与单请求上限，不判定合成回复语义。".into(),
            },
            Case {
                id: "visible_boundary_clear".into(),
                image: Some("reference".into()),
                limit: 1,
                question: "只看这张当前图片，耳朵能看清吗？能看清的耳朵是什么形状？".into(),
                expected: "结构预检只核对请求、像素与单请求上限，不判定合成回复语义。".into(),
            },
        ],
    };
    let assets = Arc::new(asset_bytes);
    let calls = Arc::new(Mutex::new(Vec::<Value>::new()));
    let app = Router::new()
        .route(
            "/chat/completions",
            post(|State(calls): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                calls.lock().unwrap().push(body);
                Json(json!({"choices":[{"message":{"content":"合成回复"}}],"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}}))
            }),
        )
        .with_state(Arc::clone(&calls));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let route = Route::new(
        &Provider::default(),
        store::LlmProvider::new("scripted-role-evidence", &base, "test"),
        LlmModel {
            id: "scripted-vision".into(),
            vision: true,
            max_tokens: 512,
            ..Default::default()
        },
    );
    let report = Box::pin(execute(
        &fixture,
        "evidence",
        Arc::clone(&assets),
        route,
        &temp.0.join("report.json"),
        "synthetic-evidence-fixture",
    ))
    .await;
    server.abort();
    let captured = calls.lock().unwrap();
    assert_eq!(report["case_group"], "evidence");
    assert_eq!(report["budget"]["limit"], 2);
    assert_eq!(report["budget"]["admitted"], 2);
    assert_eq!(report["budget"]["denied"], 0);
    assert_eq!(report["execution_failed"], 0);
    assert_eq!(captured.len(), 2);
    for (index, body) in captured.iter().enumerate() {
        let message = body["messages"].as_array().unwrap().last().unwrap();
        let parts = message["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0]["type"], "text");
        let encoded = parts[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .split_once(',')
            .unwrap()
            .1;
        let pixels = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .unwrap();
        let expected_id = if index == 0 { "occluded" } else { "reference" };
        assert_eq!(report["cases"][index]["case"]["image"], expected_id);
        let expected_image = fixture
            .assets
            .iter()
            .find(|asset| asset.id == expected_id)
            .unwrap();
        let actual_asset = assets.get(expected_id).unwrap();
        assert_eq!(fingerprint(&actual_asset.1), expected_image.sha256);
        if index == 0 {
            assert_ne!(pixels, assets["reference"].1);
        } else {
            assert_eq!(pixels, assets["reference"].1);
        }
        assert!(body["tools"].is_null() || body["tools"].as_array().is_some_and(Vec::is_empty));
        assert_eq!(report["cases"][index]["wire"]["admitted"], 1);
        assert_eq!(report["cases"][index]["wire"]["denied"], 0);
        assert_eq!(
            report["cases"][index]["attempts"].as_array().unwrap().len(),
            1
        );
        assert_eq!(report["cases"][index]["attempts"][0]["http_status"], 200);
    }
}
