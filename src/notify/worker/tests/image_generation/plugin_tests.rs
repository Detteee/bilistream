use super::*;
use crate::notify::assistant_plugins::{
    self as plugins, CharacterAdoption, CharacterDesign, Command, DesignReference,
    DesignReferenceSource, Disposition, Query, ReferencePurpose, WriteRequest,
};
use crate::notify::bot_profile;
use crate::notify::llm::{characters, learning};
use crate::notify::store::LlmProvider;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use tokio::sync::Notify;

fn operation(store: &Store, id: &str) -> learning::OperationKey {
    learning::OperationKey {
        epoch: learning::lifecycle_state(store)
            .unwrap()
            .unwrap()
            .operation_epoch,
        id: id.into(),
    }
}

fn execute(store: &Arc<Store>, id: &str, revision: u64, command: Command) {
    plugins::execute_guarded(
        store,
        &WriteRequest {
            operation: operation(store, id),
            expected_revision: revision,
            command,
        },
        &|| true,
    )
    .unwrap();
}

fn activate(store: &Arc<Store>, characters: bool) {
    bot_profile::activate_lifecycle(store, &|| true).unwrap();
    if characters {
        bot_profile::initialize_characters(
            store,
            &operation(store, "initialize_characters"),
            &|| true,
        )
        .unwrap();
    }
    execute(
        store,
        "initialize_plugins",
        0,
        Command::Initialize {
            expected_config_revision: store::load_config(store).unwrap().1.unwrap_or(0),
        },
    );
}

fn design(store: &Arc<Store>, description: &str, reference_bindings: Vec<DesignReference>) {
    execute(
        store,
        "save_design",
        0,
        Command::SaveDesign {
            design: Box::new(CharacterDesign {
                id: "gemini-user".into(),
                character_id: "gemini.cat".into(),
                name: "用户星河版本".into(),
                description: description.into(),
                provenance: "user_supplied".into(),
                revision: 0,
                generation: 0,
                updated_at: 0,
                plugin_id: None,
                enabled: true,
                deleted: false,
                reference_bindings,
            }),
        },
    );
    execute(
        store,
        "default_design",
        0,
        Command::DefaultDesign {
            character_id: "gemini.cat".into(),
            design_id: Some("gemini-user".into()),
        },
    );
}

fn set_enabled(store: &Arc<Store>, enabled: bool, id: &str) {
    let registry = plugins::registry(store).unwrap().unwrap();
    let impact = plugins::impact(store, plugins::IMAGE_PLUGIN).unwrap();
    execute(
        store,
        id,
        registry.plugins[plugins::IMAGE_PLUGIN].revision,
        Command::Toggle {
            plugin_id: plugins::IMAGE_PLUGIN.into(),
            enabled,
            impact_hash: Some(impact["impact_hash"].as_str().unwrap().into()),
        },
    );
}

fn reference(
    store: &Store,
    color: u8,
    id: &str,
    purpose: ReferencePurpose,
) -> (DesignReference, Vec<u8>) {
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(2, 2, image::Rgba([color, 27, 39, 255]))
        .write_to(&mut bytes, image::ImageFormat::Png)
        .unwrap();
    let bytes = bytes.into_inner();
    let hash = format!("{:x}", Sha256::digest(&bytes));
    stickers::references::add(store, &format!("r{hash}"), "测试参考", &bytes, &|| true).unwrap();
    let receipt = characters::save_managed_guarded(
        store,
        characters::Association::Asset {
            sha256: hash.clone(),
            depicted: vec![characters::Depiction {
                character_id: "gemini.cat".into(),
                region: "中央".into(),
                role: "测试参考".into(),
            }],
            variant: id.into(),
            source: "管理员提供的测试图".into(),
            reference: true,
        },
        learning::Audience::Global,
        0,
        &operation(store, id),
        true,
        &|| true,
    )
    .unwrap();
    let learning::OperationResult::Entries { entries } = receipt.result else {
        panic!("association receipt");
    };
    (
        DesignReference {
            id: id.into(),
            source: DesignReferenceSource::Association {
                handle: characters::assets::Handle {
                    entry_id: entries[0].id.clone(),
                    revision: entries[0].revision,
                    sha256: hash,
                    audience: learning::Audience::Global,
                    characters: vec!["gemini.cat".into()],
                },
            },
            purpose,
            enabled: true,
        },
        bytes,
    )
}

fn upload_replies(mock: &MockQq) {
    mock.script([
        (200, json!({"file_info":"plugin-upload"})),
        (
            200,
            json!({"id":"plugin-image","ext_info":{"ref_idx":"plugin-reference"}}),
        ),
    ]);
}

async fn planner_started(planner: &Relay) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while planner.calls() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn disabled_image_plugin_has_zero_planner_and_image_requests() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let planner = Relay::start([]).await;
    let images = Images::start().await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &planner, true);
    tick_the_assistant(&store);
    enable_images(&store, &planner, &images);
    activate(&store, false);
    set_enabled(&store, false, "disable_before_request");
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "disabled-image",
            "ordinary-member",
            "生成一张普通橘猫图片",
            None,
            now,
        ))
        .await;
    settled(&worker).await;
    assert_eq!(planner.calls(), 0);
    assert_eq!(images.calls.load(Ordering::SeqCst), 0);
    assert!(mock.messages().is_empty());
    assert!(stickers::library(&store)
        .unwrap()
        .generated_artifacts
        .is_empty());
}

#[tokio::test]
async fn off_on_during_planning_never_resumes_the_captured_operation() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let planner = Relay::with_delay(
        [(
            200,
            answer(&json!({"mode":"generate","prompt":"橘猫。","references":[]}).to_string()),
        )],
        Duration::from_millis(500),
    )
    .await;
    let images = Images::start().await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &planner, true);
    tick_the_assistant(&store);
    enable_images(&store, &planner, &images);
    activate(&store, false);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "off-on-flight",
            "ordinary-member",
            "生成一张普通橘猫图片",
            None,
            now,
        ))
        .await;
    planner_started(&planner).await;
    set_enabled(&store, false, "flight_off");
    set_enabled(&store, true, "flight_on");
    settled(&worker).await;
    assert_eq!(planner.calls(), 1);
    assert_eq!(images.calls.load(Ordering::SeqCst), 0);
    assert!(mock.messages().is_empty());
    assert_eq!(
        serde_json::to_value(bot_control::export(&store).unwrap().unwrap()).unwrap()["images"]
            ["groups"]["1"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn image_wire_preserves_full_design_current_request_and_reference_order() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let planner = Relay::start([(200, answer(&json!({"mode":"edit","prompt":"猫娘喝咖啡。","references":[{"id":"role_1","role":"identity"},{"id":"role_2","role":"style"}]}).to_string()))]).await;
    let images = Images::start().await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &planner, true);
    tick_the_assistant(&store);
    enable_images(&store, &planner, &images);
    activate(&store, true);
    let (identity, first_bytes) =
        reference(&store, 17, "identity_reference", ReferencePurpose::Identity);
    let (style, second_bytes) = reference(&store, 34, "style_reference", ReferencePurpose::Style);
    let raw = include_str!("gemini-design.txt");
    design(&store, raw, vec![identity, style]);
    upload_replies(&mock);
    let user_request = "生成一张Gemini在咖啡厅喝咖啡的单人图，眼神聪慧";
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "design-wire",
            "ordinary-member",
            user_request,
            None,
            now,
        ))
        .await;
    settled(&worker).await;
    assert_eq!(planner.calls(), 1);
    let requests = images.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, "/v1/images/edits");
    let body = &requests[0].1;
    let text = String::from_utf8_lossy(body);
    assert!(text.contains(raw));
    assert!(text.contains(user_request));
    assert!(text.contains("角色右眼为玫红／粉红色，角色左眼为灿金／琥珀黄色"));
    assert!(text.contains("不复制参考图的多人物排列"));
    assert!(text.contains("输入图片1：role_1，用途identity。"));
    assert!(text.contains("输入图片2：role_2，用途style。"));
    let first_at = body
        .windows(first_bytes.len())
        .position(|window| window == first_bytes)
        .unwrap();
    let second_at = body
        .windows(second_bytes.len())
        .position(|window| window == second_bytes)
        .unwrap();
    assert!(first_at < second_at);
    let artifacts = stickers::library(&store).unwrap().generated_artifacts;
    assert_eq!(artifacts.len(), 1);
    assert_eq!(artifacts[0].designs[0].id, "gemini-user");
    assert_eq!(artifacts[0].designs[0].character_id, "gemini.cat");
    assert_eq!(artifacts[0].designs[0].revision, 1);
    assert_eq!(artifacts[0].designs[0].generation, 1);
    assert_eq!(artifacts[0].references.len(), 2);
    let recorded = artifacts[0].references[0]
        .character
        .as_ref()
        .unwrap()
        .design
        .as_ref()
        .unwrap();
    assert_eq!(recorded.id, "gemini-user");
    assert_eq!(recorded.binding_id, "identity_reference");
    assert_eq!(mock.messages().len(), 2);
}

#[tokio::test]
async fn final_prompt_overflow_never_posts_an_image() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let planner = Relay::start([(
        200,
        answer(&json!({"mode":"generate","prompt":"小猫。","references":[]}).to_string()),
    )])
    .await;
    let images = Images::start().await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &planner, true);
    tick_the_assistant(&store);
    enable_images(&store, &planner, &images);
    activate(&store, true);
    design(&store, &"a".repeat(8192), Vec::new());
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "too-large-design",
            "ordinary-member",
            "生成一张Gemini单人头像",
            None,
            now,
        ))
        .await;
    settled(&worker).await;
    assert_eq!(planner.calls(), 1);
    assert_eq!(images.calls.load(Ordering::SeqCst), 0);
    assert!(images.requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn text_only_design_records_version_and_honors_explicit_turnaround_request() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let planner = Relay::start([(
        200,
        answer(&json!({"mode":"generate","prompt":"正侧背三视图。","references":[]}).to_string()),
    )])
    .await;
    let images = Images::start().await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &planner, true);
    tick_the_assistant(&store);
    enable_images(&store, &planner, &images);
    activate(&store, true);
    let raw = include_str!("gemini-design.txt");
    design(&store, raw, Vec::new());
    upload_replies(&mock);
    let user_request = "生图 Gemini的正侧背三视图，三个视角排列在同一张图里";
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "explicit-turnaround",
            "ordinary-member",
            user_request,
            None,
            now,
        ))
        .await;
    settled(&worker).await;
    let requests = images.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].0, "/v1/images/generations");
    let request: Value = serde_json::from_slice(&requests[0].1).unwrap();
    let prompt = request["prompt"].as_str().unwrap();
    assert!(prompt.contains(raw));
    assert!(prompt.contains(user_request));
    assert!(prompt.contains("需要三视图或多人时遵循本次明确要求"));
    let artifacts = stickers::library(&store).unwrap().generated_artifacts;
    assert_eq!(artifacts[0].designs.len(), 1);
    assert_eq!(artifacts[0].designs[0].id, "gemini-user");
    assert!(artifacts[0].references.is_empty());
}

#[tokio::test]
async fn editing_selected_design_during_planning_discards_old_result() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let planner = Relay::with_delay(
        [(
            200,
            answer(&json!({"mode":"generate","prompt":"小猫。","references":[]}).to_string()),
        )],
        Duration::from_millis(500),
    )
    .await;
    let images = Images::start().await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &planner, true);
    tick_the_assistant(&store);
    enable_images(&store, &planner, &images);
    activate(&store, true);
    design(&store, "角色自身右眼粉红，左眼金色。", Vec::new());
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "edit-design-flight",
            "ordinary-member",
            "生成一张Gemini单人头像",
            None,
            now,
        ))
        .await;
    planner_started(&planner).await;
    let mut updated: CharacterDesign = serde_json::from_value(
        plugins::read(
            &store,
            &Query::Design {
                id: "gemini-user".into(),
            },
        )
        .unwrap()["design"]
            .clone(),
    )
    .unwrap();
    updated.description = "修改后的完整外观。".into();
    execute(
        &store,
        "edit_design_during_flight",
        updated.revision,
        Command::SaveDesign {
            design: Box::new(updated),
        },
    );
    settled(&worker).await;
    assert_eq!(images.calls.load(Ordering::SeqCst), 0);
    assert!(mock.messages().is_empty());
}

#[tokio::test]
async fn ninth_saved_reference_remains_selectable_for_the_current_request() {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let planner = Relay::start([(200, answer(&json!({
        "mode":"edit", "prompt":"采用用户指定的第九张角色参考。", "references":[{"id":"role_1","role":"identity"}]
    }).to_string()))]).await;
    let images = Images::start().await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &planner, true);
    tick_the_assistant(&store);
    enable_images(&store, &planner, &images);
    activate(&store, true);
    let mut bindings = Vec::new();
    let mut ninth_bytes = Vec::new();
    for number in 1..=9 {
        let (binding, bytes) = reference(
            &store,
            number,
            &format!("reference_{number}"),
            ReferencePurpose::Identity,
        );
        bindings.push(binding);
        if number == 9 {
            ninth_bytes = bytes;
        }
    }
    design(&store, "遵循这次指定的角色参考。", bindings);
    upload_replies(&mock);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "ninth-reference",
            "ordinary-member",
            "生成一张Gemini单人头像，使用参考图9",
            None,
            now,
        ))
        .await;
    settled(&worker).await;
    assert_eq!(planner.calls(), 1);
    assert_eq!(images.calls.load(Ordering::SeqCst), 1);
    let requests = images.requests.lock().unwrap();
    assert!(requests[0]
        .1
        .windows(ninth_bytes.len())
        .any(|window| window == ninth_bytes));
    let saved = plugins::read(
        &store,
        &Query::Design {
            id: "gemini-user".into(),
        },
    )
    .unwrap();
    assert_eq!(
        saved["design"]["reference_bindings"]
            .as_array()
            .unwrap()
            .len(),
        9
    );
    let artifacts = stickers::library(&store).unwrap().generated_artifacts;
    assert_eq!(
        artifacts[0].references[0]
            .character
            .as_ref()
            .unwrap()
            .design
            .as_ref()
            .unwrap()
            .binding_id,
        "reference_9"
    );
}

fn character_package() -> plugins::package::InstallPackage {
    let profile = characters::profiles::Profile {
        id: "test.cat".into(),
        name: "测试猫娘".into(),
        aliases: vec!["测试喵".into()],
        context_aliases: vec![],
        description: "明确的测试角色".into(),
        sources: vec![characters::profiles::Source {
            id: "site".into(),
            url: "https://example.com/cat".into(),
            version: "1".into(),
        }],
        variants: vec![],
    };
    plugins::package::InstallPackage {
        manifest: plugins::package::PackageInfo {
            id: "test-characters".into(),
            name: "测试角色资料".into(),
            version: "1.0".into(),
            description: "可选择的测试角色".into(),
            author: "test".into(),
            homepage: "https://example.com/plugin".into(),
            minimum_reader: 7,
        },
        source: plugins::source::SourceDescriptor {
            id: "test-source".into(),
            kind: "bluedafeiyu_archive_v1".into(),
            base_url: "https://xn--pssy23gqgbz2d718b.com/".into(),
            catalogue_url: "https://xn--pssy23gqgbz2d718b.com/archive-data.json".into(),
            allowed_media_origins: vec!["https://xn--pssy23gqgbz2d718b.com/".into()],
            character_mappings: vec![plugins::source::CharacterMapping {
                source_character_id: "gemini".into(),
                character_id: profile.id.clone(),
                work_slugs: vec![],
            }],
        },
        profiles: vec![profile],
        digest: "a".repeat(64),
    }
}

fn install_and_enable_character(store: &Arc<Store>) {
    execute(
        store,
        "source_install",
        plugins::registry(store).unwrap().unwrap().revision,
        Command::Install {
            package: Box::new(character_package()),
        },
    );
    let plugin = plugins::registry(store).unwrap().unwrap().plugins["test-characters"].clone();
    execute(
        store,
        "character_adopt",
        plugin.revision,
        Command::AdoptCharacters {
            plugin_id: "test-characters".into(),
            characters: vec![CharacterAdoption {
                character_id: "test.cat".into(),
                expected_revision: 0,
                adopt_existing: false,
                enabled: true,
                profile: None,
            }],
        },
    );
    let plugin = plugins::registry(store).unwrap().unwrap().plugins["test-characters"].clone();
    execute(
        store,
        "character_enable",
        plugin.revision,
        Command::Toggle {
            plugin_id: plugin.id,
            enabled: true,
            impact_hash: None,
        },
    );
}

fn save_plugin_design(store: &Arc<Store>) {
    execute(
        store,
        "save_plugin_design",
        0,
        Command::SaveDesign {
            design: Box::new(CharacterDesign {
                id: "plugin-cat-design".into(),
                character_id: "test.cat".into(),
                name: "插件造型".into(),
                description: "测试猫娘的完整外观。".into(),
                provenance: "user_supplied".into(),
                revision: 0,
                generation: 0,
                updated_at: 0,
                plugin_id: Some("test-characters".into()),
                enabled: true,
                deleted: false,
                reference_bindings: Vec::new(),
            }),
        },
    );
    execute(
        store,
        "default_plugin_design",
        0,
        Command::DefaultDesign {
            character_id: "test.cat".into(),
            design_id: Some("plugin-cat-design".into()),
        },
    );
}

fn disable_character(store: &Arc<Store>, id: &str) {
    let plugin = plugins::registry(store).unwrap().unwrap().plugins["test-characters"].clone();
    let impact = plugins::impact(store, "test-characters").unwrap();
    execute(
        store,
        id,
        plugin.revision,
        Command::Toggle {
            plugin_id: plugin.id,
            enabled: false,
            impact_hash: Some(impact["impact_hash"].as_str().unwrap().into()),
        },
    );
}

fn keep_uninstall_character(store: &Arc<Store>, id: &str) {
    let plugin = plugins::registry(store).unwrap().unwrap().plugins["test-characters"].clone();
    let impact = plugins::impact(store, "test-characters").unwrap();
    execute(
        store,
        id,
        plugin.revision,
        Command::Uninstall {
            plugin_id: plugin.id,
            impact_hash: impact["impact_hash"].as_str().unwrap().into(),
            mode: Disposition::Keep,
            dispositions: BTreeMap::new(),
        },
    );
}

fn retarget_planner(store: &Store, planner: &str, images: &Images) {
    let (cfg, _) = store::load_config(store).unwrap();
    store::save_providers(
        store,
        &cfg,
        None,
        vec![
            LlmProvider::new("p1", planner, "planner-key"),
            LlmProvider::new("image-relay", &images.base, "image-key"),
        ],
        None,
    )
    .unwrap();
}

#[derive(Clone)]
struct PlannerBarrierState {
    calls: Arc<AtomicUsize>,
    entered: Arc<AtomicBool>,
    notify: Arc<Notify>,
    release: Arc<Notify>,
    body: Value,
}

struct PlannerBarrier {
    base: String,
    state: PlannerBarrierState,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for PlannerBarrier {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl PlannerBarrier {
    async fn start(body: Value) -> Self {
        let state = PlannerBarrierState {
            calls: Arc::new(AtomicUsize::new(0)),
            entered: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
            body,
        };
        let app = Router::new()
            .route("/chat/completions", post(hold_plan))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self { base, state, task }
    }

    fn base(&self) -> &str {
        &self.base
    }

    fn calls(&self) -> usize {
        self.state.calls.load(Ordering::SeqCst)
    }

    async fn wait_entered(&self) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if self.state.entered.load(Ordering::SeqCst) {
                    break;
                }
                self.state.notify.notified().await;
            }
        })
        .await
        .expect("planner request entered the in-flight barrier");
    }

    fn release(&self) {
        self.state.release.notify_waiters();
    }
}

async fn hold_plan(State(state): State<PlannerBarrierState>, _body: Bytes) -> axum::Json<Value> {
    state.calls.fetch_add(1, Ordering::SeqCst);
    state.entered.store(true, Ordering::SeqCst);
    state.notify.notify_waiters();
    state.release.notified().await;
    axum::Json(state.body)
}

async fn character_plugin_scene() -> (MockQq, Relay, PlannerBarrier, Images, Temp, Arc<Store>) {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let planner = Relay::start([]).await;
    let barrier = PlannerBarrier::start(answer(
        &json!({"mode":"generate","prompt":"橘猫。","references":[]}).to_string(),
    ))
    .await;
    let images = Images::start().await;
    let (temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &planner, true);
    tick_the_assistant(&store);
    enable_images(&store, &planner, &images);
    retarget_planner(&store, barrier.base(), &images);
    activate(&store, true);
    install_and_enable_character(&store);
    save_plugin_design(&store);
    (mock, planner, barrier, images, temp, store)
}


async fn image_barrier_scene() -> (MockQq, Relay, PlannerBarrier, Images, Temp, Arc<Store>) {
    crate::install_crypto_provider();
    let mock = MockQq::start().await;
    let planner = Relay::start([]).await;
    let barrier = PlannerBarrier::start(answer(
        &json!({"mode":"generate","prompt":"橘猫。","references":[]}).to_string(),
    ))
    .await;
    let images = Images::start().await;
    let (temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &planner, true);
    tick_the_assistant(&store);
    enable_images(&store, &planner, &images);
    retarget_planner(&store, barrier.base(), &images);
    activate(&store, true);
    (mock, planner, barrier, images, temp, store)
}

fn assert_no_subsequent_image_or_delivery(images: &Images, mock: &MockQq) {
    assert_eq!(
        images.calls.load(Ordering::SeqCst),
        0,
        "already-dispatched planner must not start a subsequent image provider call"
    );
    assert!(
        mock.messages().is_empty(),
        "stale captured generation must not start outgoing delivery"
    );
}

#[tokio::test]
async fn character_plugin_disable_during_planning_blocks_subsequent_image_and_delivery() {
    let (mock, _planner, barrier, images, _temp, store) = character_plugin_scene().await;
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "character-disable-flight",
            "ordinary-member",
            "生成一张测试猫娘的单人头像",
            None,
            now,
        ))
        .await;
    barrier.wait_entered().await;
    assert_eq!(
        barrier.calls(),
        1,
        "planner request is already dispatched at the barrier and is not recalled"
    );
    disable_character(&store, "flight_character_disable");
    barrier.release();
    settled(&worker).await;
    assert_eq!(barrier.calls(), 1);
    assert_no_subsequent_image_or_delivery(&images, &mock);
}

#[tokio::test]
async fn character_plugin_keep_uninstall_during_planning_blocks_subsequent_image_and_delivery() {
    let (mock, _planner, barrier, images, _temp, store) = character_plugin_scene().await;
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "character-keep-uninstall-flight",
            "ordinary-member",
            "生成一张测试猫娘的单人头像",
            None,
            now,
        ))
        .await;
    barrier.wait_entered().await;
    assert_eq!(
        barrier.calls(),
        1,
        "planner request is already dispatched at the barrier and is not recalled"
    );
    keep_uninstall_character(&store, "flight_character_keep_uninstall");
    barrier.release();
    settled(&worker).await;
    assert_eq!(barrier.calls(), 1);
    assert_no_subsequent_image_or_delivery(&images, &mock);
    let retained = characters::profiles::lookup(&store, "test.cat")
        .unwrap()
        .unwrap();
    assert!(retained.usable, "Keep must preserve the character for recovery");
    assert!(!plugins::registry(&store).unwrap().unwrap().plugins["test-characters"].installed);
    let design = plugins::read(
        &store,
        &Query::Design {
            id: "plugin-cat-design".into(),
        },
    )
    .unwrap();
    assert_eq!(design["design"]["deleted"], false);
}

#[tokio::test]
async fn ordinary_image_continues_after_unrelated_character_plugin_disable_and_keep_uninstall() {
    let (mock, _planner, barrier, images, _temp, store) = character_plugin_scene().await;
    upload_replies(&mock);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "ordinary-unrelated-character",
            "ordinary-member",
            "生成一张普通橘猫图片",
            None,
            now,
        ))
        .await;
    barrier.wait_entered().await;
    assert_eq!(barrier.calls(), 1);
    let stamp_before = characters::profiles::stamp(&store).unwrap();
    disable_character(&store, "ordinary_character_disable");
    keep_uninstall_character(&store, "ordinary_character_keep_uninstall");
    let stamp_after = characters::profiles::stamp(&store).unwrap();
    assert!(
        plugins::plugin_current(
            &store,
            plugins::IMAGE_PLUGIN,
            plugins::registry(&store).unwrap().unwrap().plugins[plugins::IMAGE_PLUGIN].generation,
        ),
        "image plugin must remain current and enabled"
    );
    barrier.release();
    settled(&worker).await;
    assert_eq!(barrier.calls(), 1);
    assert_eq!(
        images.calls.load(Ordering::SeqCst),
        1,
        "ordinary image with no character dependency must still reach the image provider; profile_stamp_changed={stamp_changed}, messages={messages}",
        stamp_changed = stamp_before != stamp_after,
        messages = mock.messages().len()
    );
    assert_eq!(mock.messages().len(), 2);
}


#[tokio::test]
async fn selected_persona_identity_change_during_planning_blocks_subsequent_image_and_delivery() {
    let (mock, _planner, barrier, images, _temp, store) = image_barrier_scene().await;
    let expected_revision = characters::view(&store).unwrap()["associations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["association"]["persona_id"] == crate::notify::store::BUILTIN_CARD_ID)
        .and_then(|item| item["entry"]["revision"].as_u64())
        .unwrap_or(0);
    let bound = characters::save_managed_guarded(
        &store,
        characters::Association::Persona {
            persona_id: crate::notify::store::BUILTIN_CARD_ID.into(),
            character_id: "gemini.cat".into(),
        },
        learning::Audience::Global,
        expected_revision,
        &operation(&store, "bind_selected_persona"),
        true,
        &|| true,
    )
    .unwrap();
    let learning::OperationResult::Entries { entries } = bound.result else {
        panic!("persona binding receipt");
    };
    let bound_revision = entries[0].revision;
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "persona-identity-flight",
            "ordinary-member",
            "生成一张你自己的单人头像",
            None,
            now,
        ))
        .await;
    barrier.wait_entered().await;
    assert_eq!(
        barrier.calls(),
        1,
        "planner request is already dispatched at the barrier and is not recalled"
    );
    characters::save_managed_guarded(
        &store,
        characters::Association::Persona {
            persona_id: crate::notify::store::BUILTIN_CARD_ID.into(),
            character_id: "gpt.dragon".into(),
        },
        learning::Audience::Global,
        bound_revision,
        &operation(&store, "revoke_selected_persona"),
        true,
        &|| true,
    )
    .unwrap();
    barrier.release();
    settled(&worker).await;
    assert_eq!(barrier.calls(), 1);
    assert_no_subsequent_image_or_delivery(&images, &mock);
}

#[tokio::test]
async fn used_reference_revocation_during_planning_blocks_subsequent_image_and_delivery() {
    let (mock, _planner, barrier, images, _temp, store) = image_barrier_scene().await;
    let (identity, _) = reference(&store, 17, "identity_reference", ReferencePurpose::Identity);
    design(&store, "角色自身右眼粉红，左眼金色。", vec![identity.clone()]);
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "used-reference-flight",
            "ordinary-member",
            "生成一张Gemini单人头像",
            None,
            now,
        ))
        .await;
    barrier.wait_entered().await;
    assert_eq!(
        barrier.calls(),
        1,
        "planner request is already dispatched at the barrier and is not recalled"
    );
    let DesignReferenceSource::Association { handle } = &identity.source else {
        panic!("used reference must be an association binding");
    };
    characters::save_managed_guarded(
        &store,
        characters::Association::Asset {
            sha256: handle.sha256.clone(),
            depicted: vec![characters::Depiction {
                character_id: "gemini.cat".into(),
                region: "中央".into(),
                role: "测试参考".into(),
            }],
            variant: "identity_reference".into(),
            source: "管理员提供的测试图".into(),
            reference: true,
        },
        learning::Audience::Global,
        handle.revision,
        &operation(&store, "revoke_used_reference"),
        false,
        &|| true,
    )
    .unwrap();
    barrier.release();
    settled(&worker).await;
    assert_eq!(barrier.calls(), 1);
    assert_no_subsequent_image_or_delivery(&images, &mock);
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

fn group_binding(store: &Store) -> crate::notify::llm::memory_binding::MemoryBinding {
    crate::notify::llm::memory_binding::snapshot(store, memory::Scope::Group(1), (0, 0, 0, 0))
        .expect("image group scene must have a real memory binding")
}

fn commit_global_knowledge(store: &Store, seed: &str) {
    let binding = group_binding(store);
    let origin = crate::notify::llm::memory_binding::origin_for_scope(store, memory::Scope::Group(1))
        .unwrap();
    let captured_at = now_secs();
    let proposal = learning::Value {
        kind: learning::Kind::Knowledge,
        topic: "testgame".into(),
        predicate: seed.into(),
        text: format!("公开知识 {seed}"),
        context: "赛季尚未定位，不作为当前参数".into(),
        audience: learning::Audience::Global,
        status: learning::Status::Observed,
        evidence_ids: vec!["e1".into()],
        valid_from: None,
        expires_at: None,
    };
    let raw = learning::Evidence {
        id: format!("raw_{seed}"),
        source: learning::Source::Message {
            origin: origin.clone(),
            generation: 1,
            message_id: seed.into(),
            speaker_key: Some("ordinary-member".into()),
        },
        audience: learning::Audience::Community {
            domain: binding.domain.clone(),
        },
        public_topic: false,
        observed_at: captured_at,
        occurred_at: None,
        excerpt: "观众讨论公开游戏术语，原句仅限来源审阅".into(),
    };
    let projection = learning::Evidence {
        id: "e1".into(),
        source: learning::Source::Projection {
            reviewed: true,
            sources: vec![raw.source_id()],
            subject: proposal.topic.clone(),
            category: "game".into(),
            claim: learning::hash_json(&(
                proposal.kind,
                &proposal.topic,
                &proposal.predicate,
                &proposal.text,
                &proposal.context,
            )),
        },
        audience: learning::Audience::Global,
        public_topic: true,
        observed_at: captured_at,
        occurred_at: None,
        excerpt: proposal.text.clone(),
    };
    let frozen = learning::freeze(
        store,
        learning::BatchDraft {
            id: format!("lb_{seed}"),
            usage_batch_id: None,
            captured_at,
            guard: learning::Guard {
                domain: binding.domain.clone(),
                deletion_generation: learning::generation(store, &binding.domain).unwrap(),
                memory_generation: memory::learning::generation(store, &binding.domain).unwrap(),
                source: origin,
                link_generation: binding.link_generation,
                permission_generation: "image-knowledge-fixture".into(),
                retirement_epoch: learning::retirement_epoch(store).unwrap(),
            },
            cursor: 20,
            evidence: vec![projection, raw],
            candidates: vec![learning::Candidate {
                target_id: None,
                expected_revision: 0,
                before: None,
                value: proposal,
            }],
            usage: learning::Usage {
                received: 20,
                retained: 20,
                processed: 20,
                model_attempts: 1,
                ..learning::Usage::default()
            },
        },
    )
    .unwrap();
    let committed = learning::commit(store, &frozen.draft.id, &frozen.draft.guard).unwrap();
    assert!(committed.complete());
}

#[tokio::test]
async fn ordinary_image_blocks_after_knowledge_entry_during_planning() {
    let (mock, _planner, barrier, images, _temp, store) = image_barrier_scene().await;
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "knowledge-entry-flight",
            "ordinary-member",
            "生成一张普通橘猫图片",
            None,
            now,
        ))
        .await;
    barrier.wait_entered().await;
    assert_eq!(
        barrier.calls(),
        1,
        "planner request is already dispatched at the barrier and is not recalled"
    );
    commit_global_knowledge(&store, "stamp_image_flight_knowledge");
    barrier.release();
    settled(&worker).await;
    assert_eq!(barrier.calls(), 1);
    assert_no_subsequent_image_or_delivery(&images, &mock);
}

#[tokio::test]
async fn ordinary_image_blocks_after_document_create_during_planning() {
    let (mock, _planner, barrier, images, _temp, store) = image_barrier_scene().await;
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "document-create-flight",
            "ordinary-member",
            "生成一张普通橘猫图片",
            None,
            now,
        ))
        .await;
    barrier.wait_entered().await;
    assert_eq!(
        barrier.calls(),
        1,
        "planner request is already dispatched at the barrier and is not recalled"
    );
    crate::notify::llm::knowledge::create_document(
        &store,
        crate::notify::llm::knowledge::DocDraft {
            title: "新的合成资料".into(),
            filename: "image-stamp-fixture.md".into(),
            body: "本次资料更新使先前捕获的语义快照失效。".into(),
            scope: crate::notify::llm::knowledge::Scope::all(),
            kind: crate::notify::llm::knowledge::DocKind::Document,
        },
    )
    .unwrap();
    barrier.release();
    settled(&worker).await;
    assert_eq!(barrier.calls(), 1);
    assert_no_subsequent_image_or_delivery(&images, &mock);
}

#[tokio::test]
async fn ordinary_image_blocks_after_memory_clear_during_planning() {
    let (mock, _planner, barrier, images, _temp, store) = image_barrier_scene().await;
    let binding = group_binding(&store);
    assert!(
        memory::learning::ready(&store, &binding.domain),
        "memory protection coverage requires a real binding, not a missing one"
    );
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "memory-clear-flight",
            "ordinary-member",
            "生成一张普通橘猫图片",
            None,
            now,
        ))
        .await;
    barrier.wait_entered().await;
    assert_eq!(
        barrier.calls(),
        1,
        "planner request is already dispatched at the barrier and is not recalled"
    );
    memory::clear_long_memory(&store, Some(1)).unwrap();
    barrier.release();
    settled(&worker).await;
    assert_eq!(barrier.calls(), 1);
    assert_no_subsequent_image_or_delivery(&images, &mock);
}

#[tokio::test]
async fn ordinary_image_blocks_after_settings_disable_during_planning() {
    let (mock, _planner, barrier, images, _temp, store) = image_barrier_scene().await;
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "settings-disable-flight",
            "ordinary-member",
            "生成一张普通橘猫图片",
            None,
            now,
        ))
        .await;
    barrier.wait_entered().await;
    assert_eq!(
        barrier.calls(),
        1,
        "planner request is already dispatched at the barrier and is not recalled"
    );
    let (mut cfg, revision) = store::load_config(&store).unwrap();
    cfg.enabled = false;
    store::save_config(&store, &cfg, revision).unwrap();
    barrier.release();
    settled(&worker).await;
    assert_eq!(barrier.calls(), 1);
    assert_no_subsequent_image_or_delivery(&images, &mock);
}

fn queue_pending_deletion_without_reconcile(store: &Store, local_id: Option<u32>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let result = memory::clear_long_memory_checked(
        store,
        local_id,
        None,
        Arc::new({
            let calls = Arc::clone(&calls);
            move || calls.fetch_add(1, Ordering::SeqCst) < 2
        }),
    );
    assert!(
        result.is_err(),
        "production clear must stop after queue and leave pending; calls={} result={result:?}",
        calls.load(Ordering::SeqCst)
    );
}

#[tokio::test]
async fn ordinary_image_blocks_after_pending_deletion_during_planning() {
    let (mock, _planner, barrier, images, _temp, store) = image_barrier_scene().await;
    let binding = group_binding(&store);
    assert!(
        memory::learning::ready(&store, &binding.domain),
        "pending-deletion coverage requires a real group binding"
    );
    let (mut worker, now) = worker_with(&store).await;
    worker
        .handle_gateway_event(event(
            "pending-deletion-flight",
            "ordinary-member",
            "生成一张普通橘猫图片",
            None,
            now,
        ))
        .await;
    barrier.wait_entered().await;
    assert_eq!(
        barrier.calls(),
        1,
        "planner request is already dispatched at the barrier and is not recalled"
    );
    queue_pending_deletion_without_reconcile(&store, Some(1));
    let pending = memory::cleanup::pending(&store).unwrap();
    assert!(
        pending.iter().any(|deletion| deletion.domain == binding.domain),
        "in-flight mutation must be a production pending-deletion row, not a completed clear: {pending:?}"
    );
    let community = learning::Audience::Community {
        domain: binding.domain.clone(),
    };
    assert!(
        matches!(
            learning::context_stamp(&store, &community),
            Err(learning::Error::Revoked)
        ),
        "default context_stamp must be Revoked on the pending domain"
    );
    assert!(
        matches!(
            learning::context_stamp_without_character_inventory(&store, &community),
            Err(learning::Error::Revoked)
        ),
        "image context_stamp must be Revoked on the pending domain"
    );
    barrier.release();
    settled(&worker).await;
    assert_eq!(barrier.calls(), 1);
    assert_no_subsequent_image_or_delivery(&images, &mock);
}
