use super::*;
use crate::notify::config::{LlmModel, Provider};
use crate::notify::llm::{complete, image_state, visual, ReplyPlan, Route};
use crate::notify::stickers::understand::{ImageFacts, Perspective, SourceKind};
use crate::notify::test_support::TestStore;
use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use serde_json::{json, Value};
use std::sync::Mutex;
use tokio::time::{Duration, Instant};

fn png() -> Vec<u8> {
    let mut bytes = std::io::Cursor::new(Vec::new());
    ::image::DynamicImage::ImageRgba8(::image::RgbaImage::from_pixel(
        12,
        12,
        ::image::Rgba([25, 120, 220, 255]),
    ))
    .write_to(&mut bytes, ::image::ImageFormat::Png)
    .unwrap();
    bytes.into_inner()
}

fn association(hash: &str, character: &str) -> Association {
    Association::Asset {
        sha256: hash.into(),
        depicted: vec![Depiction {
            character_id: character.into(),
            region: "画面中央".into(),
            role: "表情主体".into(),
        }],
        variant: "测试审核版".into(),
        source: "管理员审核素材".into(),
        reference: false,
    }
}

#[test]
fn character_aliases_keep_pet_model_and_selected_persona_separate() {
    let tmp = TestStore::new("character-context");
    assert!(self_context(&tmp.1).contains("DeepSeek大肥鱼"));
    assert!(context(&tmp.1, "AI拟人表情里的哈基米和はちみ").contains("Gemini"));
    assert!(context(&tmp.1, "肥鱼跟哈基米贴贴").contains("Gemini"));
    assert!(context(&tmp.1, "这张是基米娘").contains("Gemini"));
    assert!(context(&tmp.1, "我家哈基米今天不吃猫粮").is_empty());
    assert!(context(&tmp.1, "我家猫吃了蜂蜜").is_empty());
    assert!(context(&tmp.1, "Kimi月之暗面").is_empty());
    let personas = store::Personas {
        default_id: Some("custom".into()),
        cards: vec![store::PersonaCard {
            id: "custom".into(),
            name: "别的人格".into(),
            content: "你是另一个角色".into(),
            updated_at: 0,
        }],
    };
    store::save_personas(&tmp.1, &personas, None, "test", 1).unwrap();
    assert!(!self_context(&tmp.1).contains("当前选定角色形象：DeepSeek"));
    save(
        &tmp.1,
        Association::Persona {
            persona_id: "custom".into(),
            character_id: "gemini.cat".into(),
        },
        learning::Audience::Global,
        0,
        "persona_binding",
        true,
    )
    .unwrap();
    assert!(self_context(&tmp.1).contains("当前选定角色形象：Gemini"));
    assert!(self_context(&tmp.1).contains("更换后端模型"));
}

#[test]
fn reviewed_exact_mapping_correction_and_disable_change_evidence_version() {
    let tmp = TestStore::new("character-exact");
    let asset = stickers::add(&tmp.1, "角色测试", &png()).unwrap();
    let first = save(
        &tmp.1,
        association(&asset.sha256, "deepseek.whale"),
        learning::Audience::Global,
        0,
        "review_one",
        true,
    )
    .unwrap();
    let before = plan(&tmp.1, memory::Scope::Group(7), "这是谁", &asset.sha256);
    assert!(before.exact.as_deref().unwrap().contains("DeepSeek"));
    let current = guard(
        Arc::clone(&tmp.1),
        memory::Scope::Group(7),
        "这是谁".into(),
        asset.sha256.clone(),
        before.version.clone(),
    );
    assert!(current());
    let second = save(
        &tmp.1,
        association(&asset.sha256, "gpt.dragon"),
        learning::Audience::Global,
        first.revision,
        "review_two",
        true,
    )
    .unwrap();
    assert!(!current());
    let corrected = plan(&tmp.1, memory::Scope::Group(7), "这是谁", &asset.sha256);
    assert!(corrected.exact.as_deref().unwrap().contains("GPT娘"));
    assert_ne!(before.version, corrected.version);
    assert!(save(
        &tmp.1,
        association(&asset.sha256, "glm.fox"),
        learning::Audience::Global,
        first.revision,
        "stale_edit",
        true
    )
    .is_err());
    save(
        &tmp.1,
        association(&asset.sha256, "gpt.dragon"),
        learning::Audience::Global,
        second.revision,
        "disable",
        false,
    )
    .unwrap();
    assert!(
        plan(&tmp.1, memory::Scope::Group(7), "这是谁", &asset.sha256)
            .exact
            .is_none()
    );
    assert!(save(
        &tmp.1,
        association(&"a".repeat(64), "deepseek.whale"),
        learning::Audience::Global,
        0,
        "nonexistent",
        true
    )
    .is_err());
}

#[test]
fn image_context_cache_tracks_selected_candidates_and_attached_reference_pixels() {
    let tmp = TestStore::new("character-context-cache");
    let generic = plan(&tmp.1, memory::Scope::Direct, "这是谁", "test-image");
    let named = plan(
        &tmp.1,
        memory::Scope::Direct,
        "这是胡桃のあ吗",
        "test-image",
    );
    let key = generic.cache_key("test-image", "model", Picture::Still, &[]);
    let named_without_pixels = named.cache_key("test-image", "model", Picture::Still, &[]);
    let named_with_pixels = named.cache_key(
        "test-image",
        "model",
        Picture::Still,
        &["vspo:kurumi_noah".into()],
    );
    assert_ne!(key, named_without_pixels);
    assert_ne!(named_without_pixels, named_with_pixels);
    let state = image_state::Shared::default();
    image_state::lock(&state).remember_characters(
        key,
        Observations(vec![Observation {
            character_id: None,
            region: "画面中央".into(),
            basis: Basis::Unknown,
            evidence: "当前没有可比对参考".into(),
        }]),
    );
    assert!(image_state::lock(&state)
        .characters(&named_without_pixels)
        .is_none());
    assert!(image_state::lock(&state)
        .characters(&named_with_pixels)
        .is_none());
}

#[test]
fn identity_guard_ignores_unrelated_asset_edits_and_retires_selected_persona_changes() {
    let tmp = TestStore::new("character-identity-guard");
    let current = identity_guard(Arc::clone(&tmp.1));
    let asset = stickers::add(&tmp.1, "参考素材", &png()).unwrap();
    save(
        &tmp.1,
        association(&asset.sha256, "gpt.dragon"),
        learning::Audience::Global,
        0,
        "unrelated_reference",
        true,
    )
    .unwrap();
    assert!(current());
    save(
        &tmp.1,
        Association::Persona {
            persona_id: store::BUILTIN_CARD_ID.into(),
            character_id: "gpt.dragon".into(),
        },
        learning::Audience::Global,
        0,
        "identity_change",
        true,
    )
    .unwrap();
    assert!(!current());
}

#[test]
fn community_character_evidence_stays_local_and_pack_deselection_retires_it() {
    let tmp = TestStore::new("character-community-access");
    let mut config = crate::notify::config::NotifyConfig {
        enabled: true,
        ..Default::default()
    };
    config.llm.enabled = true;
    config.qq.app_id = "123456789".into();
    store::save_config(&tmp.1, &config, None).unwrap();
    for group in ["character-group-one", "character-group-two"] {
        crate::notify::groups::discovered(&tmp.1, group, 1, "test").unwrap();
    }
    let roster = crate::notify::groups::load(&tmp.1).unwrap();
    crate::notify::groups::save_changes(
        &tmp.1,
        roster.revision,
        crate::notify::groups::RosterEdit {
            enabled: &[(1, true), (2, true)],
            assistant: &[(1, true), (2, true)],
            rename: None,
        },
        "test",
        2,
    )
    .unwrap();
    let asset = stickers::add(&tmp.1, "本群审核", &png()).unwrap();
    let domain =
        crate::notify::llm::memory_binding::snapshot(&tmp.1, memory::Scope::Group(1), (0, 0, 0, 0))
            .unwrap()
            .domain;
    save(
        &tmp.1,
        association(&asset.sha256, "gpt.dragon"),
        learning::Audience::Community { domain },
        0,
        "community_character",
        true,
    )
    .unwrap();
    let local = plan(&tmp.1, memory::Scope::Group(1), "这是谁", &asset.sha256);
    assert!(local.exact.as_deref().unwrap().contains("GPT娘"));
    assert!(
        plan(&tmp.1, memory::Scope::Group(2), "这是谁", &asset.sha256)
            .exact
            .is_none()
    );
    assert!(plan(&tmp.1, memory::Scope::Direct, "这是谁", &asset.sha256)
        .exact
        .is_none());
    let current = guard(
        Arc::clone(&tmp.1),
        memory::Scope::Group(1),
        "这是谁".into(),
        asset.sha256.clone(),
        local.version,
    );
    let mut rules = stickers::library(&tmp.1).unwrap().rules;
    rules.groups.insert(1, Vec::new());
    stickers::set_rules(&tmp.1, rules).unwrap();
    assert!(!current());
    assert!(
        plan(&tmp.1, memory::Scope::Group(1), "这是谁", &asset.sha256)
            .exact
            .is_none()
    );
}

#[test]
fn model_observations_need_actual_references_and_keep_unknown_multiple_regions() {
    let tmp = TestStore::new("character-observations");
    let plan = plan(
        &tmp.1,
        memory::Scope::Direct,
        "胡桃のあ 橘ひなの 花芽すみれ Gemini娘",
        "different",
    );
    assert_eq!(plan.candidates.len(), 3);
    let observation = Observations(vec![Observation {
        character_id: Some(plan.candidates[0].clone()),
        region: "左侧人物".into(),
        basis: Basis::ReferenceComparison,
        evidence: "发饰与脸部线索".into(),
    }]);
    assert!(!observation.validate(&plan, &[]));
    assert!(observation.validate(&plan, &[plan.candidates[0].clone()]));
    let unknown = Observations(vec![
        Observation {
            character_id: None,
            region: "左侧人物".into(),
            basis: Basis::Unknown,
            evidence: "仅背影".into(),
        },
        Observation {
            character_id: Some("其他作品候选".into()),
            region: "右侧人物".into(),
            basis: Basis::ModelPriorCandidate,
            evidence: "模型内建知识，未提供这个角色的参考".into(),
        },
    ]);
    assert!(unknown.validate(&plan, &[]));
    assert!(unknown.render().contains("无法确认"));
    assert!(unknown.render().contains("未经审核"));
    for character in catalog() {
        assert!(!character.source.is_empty());
        assert!(!character.version.is_empty());
    }
}

type Captured = Arc<Mutex<Vec<Value>>>;
async fn image() -> ([(&'static str, &'static str); 1], Vec<u8>) {
    ([("content-type", "image/png")], png())
}

async fn identify(State(calls): State<Captured>, Json(body): Json<Value>) -> Json<Value> {
    calls.lock().unwrap().push(body);
    Json(json!({"choices":[{"message":{"content":json!({
        "facts":{"visible_text":"","visual":"蓝色方块","suggested_usage":"","perspective":"unknown"},
        "characters":[{"character_id":null,"region":"整个输入区","basis":"unknown","evidence":"看不清人物"}]
    }).to_string()}}]}))
}

#[tokio::test]
async fn static_image_view_combines_objective_facts_and_character_result_in_one_request() {
    crate::install_crypto_provider();
    let tmp = TestStore::new("character-single-model");
    let calls: Captured = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/image", get(image))
        .route("/chat/completions", post(identify))
        .with_state(Arc::clone(&calls));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let route = Route::new(
        &Provider::default(),
        store::LlmProvider::new("eyes", &base, "test"),
        LlmModel {
            id: "model".into(),
            vision: true,
            ..Default::default()
        },
    );
    let mut text = route.clone();
    text.model.vision = false;
    let plan = ReplyPlan {
        reply: vec![text],
        vision: Some(route),
    };
    let source = visual::Source::new(
        &crate::notify::qq::gateway::Attachment {
            content_type: "image/png".into(),
            url: format!("{base}/image"),
            asr: None,
        },
        SourceKind::Current,
        "这是谁",
    );
    let state = image_state::Shared::default();
    let group = visual::Group {
        source,
        local_id: 7,
        state: Arc::clone(&state),
        collect: false,
        extra_limit: 1,
    };
    let http = complete::client();
    for _ in 0..2 {
        let result = visual::prepare_context(
            &http,
            &plan,
            Some(&group.source.attachment.url),
            Some(&group),
            (&tmp.1, memory::Scope::Group(7), "这是谁"),
            Instant::now() + Duration::from_secs(90),
            Arc::new(|| true),
        )
        .await;
        assert!(result.description().unwrap().contains("蓝色方块"));
        assert!(result.characters.as_deref().unwrap().contains("无法确认"));
    }
    assert_eq!(calls.lock().unwrap().len(), 1);
    let body = calls.lock().unwrap()[0].clone();
    assert!(body["tools"].is_null());
    assert!(body["messages"][0]["content"]
        .to_string()
        .contains("image_url"));
    let facts = image_state::lock(&state).get(&fingerprint(&png())).unwrap();
    assert_eq!(facts.visual, "蓝色方块");
    assert!(!serde_json::to_string(&facts)
        .unwrap()
        .contains("character_id"));
    server.abort();
}

#[tokio::test]
async fn exact_reviewed_asset_needs_no_identity_model_call_or_fact_rewrite() {
    crate::install_crypto_provider();
    let tmp = TestStore::new("character-exact-zero-call");
    let asset = stickers::add(&tmp.1, "已审核角色", &png()).unwrap();
    save(
        &tmp.1,
        association(&asset.sha256, "deepseek.whale"),
        learning::Audience::Global,
        0,
        "review_asset",
        true,
    )
    .unwrap();
    let calls: Captured = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/image", get(image))
        .route("/chat/completions", post(identify))
        .with_state(Arc::clone(&calls));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let route = Route::new(
        &Provider::default(),
        store::LlmProvider::new("eyes", &base, "test"),
        LlmModel {
            id: "model".into(),
            vision: true,
            ..Default::default()
        },
    );
    let mut text = route.clone();
    text.model.vision = false;
    let plan = ReplyPlan {
        reply: vec![text],
        vision: Some(route),
    };
    let state = image_state::Shared::default();
    let facts = ImageFacts {
        visible_text: "我先睡了".into(),
        visual: "困倦表情".into(),
        suggested_usage: "困".into(),
        perspective: Perspective::SelfTarget,
    };
    let lease = image_state::Recognition::begin(&state, &asset.sha256, None).unwrap();
    lease.finish(facts.clone());
    drop(lease);
    let group = visual::Group {
        source: visual::Source::new(
            &crate::notify::qq::gateway::Attachment {
                content_type: "image/png".into(),
                url: format!("{base}/image"),
                asr: None,
            },
            SourceKind::Current,
            "这是谁",
        ),
        local_id: 7,
        state: Arc::clone(&state),
        collect: false,
        extra_limit: 1,
    };
    let prepared = visual::prepare_context(
        &complete::client(),
        &plan,
        Some(&group.source.attachment.url),
        Some(&group),
        (&tmp.1, memory::Scope::Group(7), "这是谁"),
        Instant::now() + Duration::from_secs(90),
        Arc::new(|| true),
    )
    .await;
    assert!(prepared
        .characters
        .as_deref()
        .unwrap()
        .contains("已审核素材精确匹配"));
    assert!(calls.lock().unwrap().is_empty());
    assert_eq!(image_state::lock(&state).get(&asset.sha256).unwrap(), facts);
    assert!(prepared.characters_current.unwrap()());
    server.abort();
}
