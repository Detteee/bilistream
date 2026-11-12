use super::*;
mod plugin_tests;
use super::super::notify_resources::{ReadSlots, SharedSlots};
use crate::cluster::membership::{Change, DecisionKind, Membership, SetupRequest};
use crate::cluster::peer_auth::{random_id, set_response_fault, PeerClient, ResponseFault};
use crate::notify::store as notify_store;
use axum::extract::Request as HttpRequest;
use axum::middleware::{self, Next};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::net::TcpListener;

struct Installation {
    directory: PathBuf,
    membership: Membership,
    address: String,
    calls: Arc<AtomicUsize>,
    hide_response: Arc<AtomicBool>,
    operations: Arc<tokio::sync::Semaphore>,
    auth: Arc<AuthState>,
    server: tokio::task::JoinHandle<()>,
}

impl Installation {
    async fn new(name: &str, create: bool) -> Self {
        let directory = std::env::temp_dir().join(format!(
            "bilistream-shared-editor-http-{}",
            random_id().unwrap()
        ));
        let store = Store::open(directory.join("data"), directory.join("key")).unwrap();
        let mut config = crate::test_support::config(name, 0);
        config.cluster.enabled = false;
        store
            .write("config.json", serde_json::to_value(config).unwrap())
            .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let membership = Membership::new(Arc::clone(&store));
        membership
            .setup(
                SetupRequest {
                    operation_id: random_id().unwrap(),
                    expected_local_revision: 0,
                    node_id: name.into(),
                    name: name.into(),
                    api_url: address.clone(),
                    priority: 1,
                },
                create,
                || async { Ok(()) },
            )
            .await
            .unwrap();
        let auth = AuthState::open(store, None).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&calls);
        let hide_response = Arc::new(AtomicBool::new(false));
        let fault = Arc::clone(&hide_response);
        let operations = Arc::new(tokio::sync::Semaphore::new(1));
        let reads = Arc::new(tokio::sync::Semaphore::new(4));
        let fixture = axum::Router::new()
            .route(
                "/api/shared-forward-fixture",
                axum::routing::post(forward_fixture),
            )
            .layer(middleware::from_fn(
                crate::webui::listen::require_webui_auth,
            ))
            .layer(Extension(Arc::clone(&auth)));
        let app = crate::webui::server::build_app(crate::AppState::new(), Arc::clone(&auth))
            .merge(fixture)
            .layer(Extension(Arc::clone(&operations)))
            .layer(Extension(SharedSlots(
                Arc::clone(&operations),
                Arc::clone(&reads),
            )))
            .layer(Extension(ReadSlots(reads)))
            .layer(Extension(PeerSlots(Arc::new(tokio::sync::Semaphore::new(
                4,
            )))))
            .layer(middleware::from_fn(
                move |request: HttpRequest, next: Next| {
                    let counter = Arc::clone(&counter);
                    let fault = Arc::clone(&fault);
                    async move {
                        let shared = request.uri().path() == peer_call::routes::NOTIFY_SHARED.path;
                        if shared {
                            counter.fetch_add(1, Ordering::SeqCst);
                        }
                        let response = next.run(request).await;
                        if shared && fault.load(Ordering::SeqCst) {
                            StatusCode::UNAUTHORIZED.into_response()
                        } else {
                            response
                        }
                    }
                },
            ));
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        Self {
            directory,
            membership,
            address,
            calls,
            hide_response,
            operations,
            auth,
            server,
        }
    }

    fn store(&self) -> &Arc<Store> {
        self.membership.store()
    }

    fn isolated_writer(&self) {
        let mut value = self.store().read("config.json").unwrap().unwrap().value;
        value["cluster"]["enabled"] = json!(false);
        self.store().write("config.json", value).unwrap();
    }

    async fn call(&self, target: &str, body: Value) -> io::Result<(u16, Value)> {
        let client = PeerClient::new(Duration::from_secs(5)).unwrap();
        let response = peer_call::send_ordinary_with(
            &self.membership,
            &client,
            target,
            peer_call::routes::NOTIFY_SHARED,
            serde_json::to_vec(&body).unwrap(),
            Duration::from_secs(5),
        )
        .await?;
        Ok((
            response.status,
            serde_json::from_slice(&response.body).unwrap(),
        ))
    }
}

async fn forward_fixture(
    permit: ResourcePermit,
    authority: Mutation,
    Json(request): Json<Request>,
) -> Response {
    forward_with(
        authority,
        "ny".into(),
        request,
        operations::Permit::Write(permit),
        |_| Ok("ny".into()),
    )
    .await
}

impl Drop for Installation {
    fn drop(&mut self) {
        set_response_fault(&self.address, None);
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

async fn paired() -> (Installation, Installation) {
    crate::install_crypto_provider();
    let writer = Installation::new("ny", true).await;
    let source = Installation::new("ca", false).await;
    let identity = writer.membership.identity().unwrap();
    let operation = writer
        .membership
        .begin(
            random_id().unwrap(),
            writer.membership.manifest().unwrap().unwrap().revision,
            identity.public().member_id.clone(),
            Change::Add {
                target_url: source.address.clone(),
            },
        )
        .unwrap();
    let receipt = source
        .membership
        .reserve_pairing(operation.intent.clone(), |_| Ok(()))
        .unwrap();
    let proposal = writer
        .membership
        .propose(operation.intent.operation_id, Some(receipt))
        .unwrap();
    for node in [&writer, &source] {
        let prepared = node
            .membership
            .prepare(proposal.clone(), || async { Ok(()) })
            .await
            .unwrap();
        writer
            .membership
            .record_prepare(proposal.intent.operation_id.clone(), prepared)
            .unwrap();
    }
    let decision = writer
        .membership
        .decide(proposal.intent.operation_id.clone(), DecisionKind::Commit)
        .unwrap();
    for node in [&writer, &source] {
        let installed = node
            .membership
            .apply_decision(decision.clone())
            .unwrap()
            .unwrap();
        writer
            .membership
            .record_installed(proposal.intent.operation_id.clone(), installed)
            .unwrap();
    }
    let finished = writer
        .membership
        .decide_finish(proposal.intent.operation_id)
        .unwrap();
    for node in [&writer, &source] {
        node.membership.apply_finish(finished.clone()).unwrap();
        node.isolated_writer();
    }
    (writer, source)
}

#[tokio::test]
async fn signed_editor_uses_writer_revision_and_existing_replication_preserves_local_transport() {
    let (writer, source) = paired().await;
    let saved = crate::notify::NotifyConfig::default();
    notify_store::save_config(writer.store(), &saved, None).unwrap();
    let mut local = saved.clone();
    local.qq.api_base = "http://127.0.0.1:19993".into();
    notify_store::save_config(source.store(), &local, None).unwrap();
    for index in 0..4 {
        source
            .store()
            .write("shared-test-padding", json!(index))
            .unwrap();
    }
    let local_revision = notify_store::save_config(source.store(), &local, None).unwrap();
    let (status, read) = source
        .call("ny", json!({"operation":"settings","payload":{}}))
        .await
        .unwrap();
    assert_eq!(status, 200, "{read}");
    assert_eq!(read["success"], true);
    let writer_revision = read["data"]["revision"].as_u64().unwrap();
    assert_ne!(local_revision, writer_revision);
    assert_eq!(read["shared_edit"]["writer"], "ny");
    assert!(read["data"]["llm"].get("participation").is_none());
    assert!(read["data"]["llm"].get("stickers").is_none());
    let binding = read["shared_edit"]["binding"].clone();
    let reply_routes = json!([
        {"provider_id":"relay","model_id":"second"},
        {"provider_id":"relay","model_id":"first"}
    ]);
    let planner_routes = json!([{"provider_id":"planner","model_id":"reasoner"}]);
    let command = |revision, enabled| {
        json!({
            "binding":binding,"operation":"config",
            "payload":{"expected_revision":revision,"config":{"llm":{"enabled":enabled,"reply_routes":reply_routes,"planner_routes":planner_routes}}}
        })
    };
    let held = Arc::clone(&writer.operations).try_acquire_owned().unwrap();
    let (status, busy) = source
        .call("ny", command(writer_revision, true))
        .await
        .unwrap();
    assert_eq!(status, 503, "{busy}");
    assert_eq!(busy["data"]["code"], "resource_busy");
    assert!(
        !notify_store::load_config(writer.store())
            .unwrap()
            .0
            .llm
            .enabled
    );
    drop(held);
    let (status, failed) = source
        .call("ny", command(local_revision, true))
        .await
        .unwrap();
    assert_eq!(status, 409, "{failed}");
    assert!(
        !notify_store::load_config(writer.store())
            .unwrap()
            .0
            .llm
            .enabled
    );
    let (status, accepted) = source
        .call("ny", command(writer_revision, true))
        .await
        .unwrap();
    assert_eq!(status, 200, "{accepted}");
    assert_eq!(accepted["shared_edit"]["binding"], binding);
    assert_eq!(
        accepted["data"]["config"]["llm"]["reply_routes"],
        reply_routes
    );
    assert_eq!(
        accepted["data"]["config"]["llm"]["planner_routes"],
        planner_routes
    );
    assert_eq!(accepted["data"]["llm"]["route_groups"]["active_profile"], 6);
    assert!(
        notify_store::load_config(writer.store())
            .unwrap()
            .0
            .llm
            .enabled
    );
    let (status, stale) = source
        .call("ny", command(writer_revision, false))
        .await
        .unwrap();
    assert_eq!(status, 409, "{stale}");
    assert!(
        notify_store::load_config(writer.store())
            .unwrap()
            .0
            .llm
            .enabled
    );
    let copy = notify_store::export_copy(writer.store()).unwrap();
    notify_store::accept_copy_as(source.store(), &copy, None, crate::storage::now()).unwrap();
    let replicated = notify_store::load_config(source.store()).unwrap().0;
    assert!(replicated.llm.enabled);
    assert_eq!(replicated.qq.api_base, local.qq.api_base);
    assert_eq!(
        serde_json::to_value(replicated.llm.reply_routes).unwrap(),
        reply_routes
    );
    assert_eq!(
        serde_json::to_value(replicated.llm.planner_routes).unwrap(),
        planner_routes
    );
    assert_eq!(
        crate::notify::bot_profile::published_schema(source.store()).unwrap(),
        6
    );
}

#[tokio::test]
async fn signed_reference_upload_recovers_by_content_and_reads_only_current_associations() {
    use base64::Engine;
    use crate::notify::llm::characters;
    let (writer, source) = paired().await;
    notify_store::save_config(
        writer.store(),
        &crate::notify::NotifyConfig::default(),
        None,
    )
    .unwrap();
    let (_, initial) = source
        .call("ny", json!({"operation":"characters","payload":{}}))
        .await
        .unwrap();
    let binding = initial["shared_edit"]["binding"].clone();
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
        8,
        8,
        image::Rgba([30, 50, 240, 255]),
    ))
    .write_to(&mut bytes, image::ImageFormat::Png)
    .unwrap();
    let bytes = bytes.into_inner();
    let hash = characters::fingerprint(&bytes);
    let operation = format!("r{hash}");
    let upload = json!({"binding":binding,"operation":"character_reference_upload","payload":{
        "operation_id":operation,"sha256":hash,"name":"管理员角色图","base64":base64::engine::general_purpose::STANDARD.encode(&bytes)
    }});
    let before_rules = crate::notify::stickers::library(writer.store())
        .unwrap()
        .rules;
    set_response_fault(&writer.address, Some(ResponseFault::TamperBody));
    assert!(source.call("ny", upload.clone()).await.is_err());
    set_response_fault(&writer.address, None);
    let (status, recovered) = source.call("ny", json!({"binding":binding,"operation":"character_reference_upload_status","payload":{"operation_id":operation}})).await.unwrap();
    assert_eq!(status, 200, "{recovered}");
    assert_eq!(recovered["data"]["operation_id"], operation);
    assert_eq!(recovered["data"]["asset"]["sha256"], hash);
    assert_eq!(recovered["data"]["asset"]["reference_only"], true);
    assert_eq!(
        crate::notify::stickers::library(writer.store())
            .unwrap()
            .rules,
        before_rules
    );
    assert!(crate::notify::stickers::catalog(writer.store(), None)
        .keys
        .is_empty());
    assert!(crate::notify::stickers::library(source.store())
        .unwrap()
        .items
        .is_empty());
    let revision = crate::notify::stickers::library(writer.store())
        .unwrap()
        .revision;
    assert_eq!(source.call("ny", upload).await.unwrap().0, 200);
    assert_eq!(
        crate::notify::stickers::library(writer.store())
            .unwrap()
            .revision,
        revision
    );
    let file = recovered["data"]["asset"]["file"].clone();
    let save = |expected, enabled, id: &str| json!({"binding":binding,"operation":"character_save","payload":{
        "type":"asset","file":file,"depicted":[{"character_id":"gemini.cat","region":"中央","role":"参考角色"}],
        "variant":"三视图","source":"操作者提供；作者待补充","reference":true,
        "expected_revision":expected,"operation_epoch":0,"operation_id":id,"enabled":enabled
    }});
    let (status, saved) = source.call("ny", save(0, true, "signed_reference_save")).await.unwrap();
    assert_eq!(status, 200, "{saved}");
    let (_, view) = source
        .call(
            "ny",
            json!({"binding":binding,"operation":"characters","payload":{}}),
        )
        .await
        .unwrap();
    let row = &view["data"]["associations"][0];
    let handle = json!({"entry_id":row["entry"]["id"],"revision":row["entry"]["revision"],"sha256":hash,
        "audience":row["entry"]["value"]["audience"],"characters":["gemini.cat"]});
    let (status, read) = source
        .call(
            "ny",
            json!({"binding":binding,"operation":"character_reference_read","payload":handle}),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{read}");
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(read["data"]["base64"].as_str().unwrap())
            .unwrap(),
        bytes
    );
    let mut wrong = handle.clone();
    wrong["characters"] = json!(["deepseek.whale"]);
    let (status, _) = source
        .call(
            "ny",
            json!({"binding":binding,"operation":"character_reference_read","payload":wrong}),
        )
        .await
        .unwrap();
    assert_ne!(status, 200);
    assert!(crate::notify::stickers::delete_pack(
        writer.store(),
        crate::notify::stickers::LOCAL_PACK
    )
    .is_err());
    assert_eq!(
        source
            .call(
                "ny",
                save(
                    row["entry"]["revision"].as_u64().unwrap(),
                    false,
                    "signed_reference_disable"
                )
            )
            .await
            .unwrap()
            .0,
        200
    );
    assert_ne!(
        source
            .call(
                "ny",
                json!({"binding":binding,"operation":"character_reference_read","payload":handle})
            )
            .await
            .unwrap()
            .0,
        200
    );
    assert!(crate::notify::stickers::read(writer.store(), file.as_str().unwrap()).is_some());
}

#[tokio::test]
async fn signed_editor_bad_response_after_commit_never_replays_and_readback_proves_saved_value() {
    let (writer, source) = paired().await;
    notify_store::save_config(
        writer.store(),
        &crate::notify::NotifyConfig::default(),
        None,
    )
    .unwrap();
    let (_, read) = source
        .call("ny", json!({"operation":"settings","payload":{}}))
        .await
        .unwrap();
    let previous = writer.calls.load(Ordering::SeqCst);
    set_response_fault(&writer.address, Some(ResponseFault::TamperBody));
    let response = source
        .call("ny", json!({
            "binding":read["shared_edit"]["binding"],"operation":"config",
            "payload":{"expected_revision":read["data"]["revision"],"config":{"llm":{"enabled":true}}}
        }))
        .await;
    set_response_fault(&writer.address, None);
    assert!(response.is_err());
    assert_eq!(writer.calls.load(Ordering::SeqCst), previous + 1);
    assert!(
        notify_store::load_config(writer.store())
            .unwrap()
            .0
            .llm
            .enabled
    );
    let (status, reread) = source
        .call(
            "ny",
            json!({
                "binding":read["shared_edit"]["binding"],"operation":"settings","payload":{}
            }),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{reread}");
    assert_eq!(reread["data"]["config"]["llm"]["enabled"], true);
    assert_eq!(writer.calls.load(Ordering::SeqCst), previous + 2);
}

#[tokio::test]
async fn unsigned_401_after_shared_commit_does_not_replay_the_command() {
    let (writer, source) = paired().await;
    notify_store::save_config(
        writer.store(),
        &crate::notify::NotifyConfig::default(),
        None,
    )
    .unwrap();
    let (_, read) = source
        .call("ny", json!({"operation":"settings","payload":{}}))
        .await
        .unwrap();
    let previous = writer.calls.load(Ordering::SeqCst);
    writer.hide_response.store(true, Ordering::SeqCst);
    let response = source
        .call("ny", json!({
            "binding":read["shared_edit"]["binding"],"operation":"config",
            "payload":{"expected_revision":read["data"]["revision"],"config":{"llm":{"enabled":true}}}
        }))
        .await;
    writer.hide_response.store(false, Ordering::SeqCst);
    assert!(response.is_err());
    assert_eq!(writer.calls.load(Ordering::SeqCst), previous + 1);
    assert!(
        notify_store::load_config(writer.store())
            .unwrap()
            .0
            .llm
            .enabled
    );
}

#[tokio::test]
async fn signed_editor_rejects_old_namespace_and_browser_access_to_peer_only_route() {
    let (writer, source) = paired().await;
    notify_store::save_config(
        writer.store(),
        &crate::notify::NotifyConfig::default(),
        None,
    )
    .unwrap();
    let (_, read) = source
        .call("ny", json!({"operation":"settings","payload":{}}))
        .await
        .unwrap();
    let local = writer
        .store()
        .read(membership::LOCAL_RECORD)
        .unwrap()
        .unwrap();
    writer
        .store()
        .write(membership::LOCAL_RECORD, local.value)
        .unwrap();
    let (status, refused) = source
        .call("ny", json!({
            "binding":read["shared_edit"]["binding"],"operation":"config",
            "payload":{"expected_revision":read["data"]["revision"],"config":{"llm":{"enabled":true}}}
        }))
        .await
        .unwrap();
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["data"]["code"], "shared_binding_changed");
    assert_eq!(refused["data"]["outcome"], "not_sent");
    assert!(
        !notify_store::load_config(writer.store())
            .unwrap()
            .0
            .llm
            .enabled
    );
    let response = reqwest::Client::new()
        .post(format!(
            "{}{}",
            writer.address,
            peer_call::routes::NOTIFY_SHARED.path
        ))
        .header("origin", &writer.address)
        .json(&json!({"operation":"settings","payload":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn browser_source_checks_origin_and_auth_then_reports_one_forward_with_unknown_outcome() {
    let (writer, source) = paired().await;
    notify_store::save_config(
        writer.store(),
        &crate::notify::NotifyConfig::default(),
        None,
    )
    .unwrap();
    let client = reqwest::Client::new();
    let endpoint = format!("{}/api/shared-forward-fixture", source.address);
    let response = client
        .post(&endpoint)
        .header("origin", &source.address)
        .json(&json!({"operation":"settings","payload":{}}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let read = response.json::<Value>().await.unwrap();
    assert_eq!(read["shared_edit"]["writer"], "ny");
    let command = json!({
        "binding":read["shared_edit"]["binding"],"operation":"config",
        "payload":{"expected_revision":read["data"]["revision"],"config":{"llm":{"enabled":true}}}
    });
    let previous = writer.calls.load(Ordering::SeqCst);
    let rejected = client
        .post(&endpoint)
        .header("origin", "https://unrelated.example")
        .json(&command)
        .send()
        .await
        .unwrap();
    assert_eq!(rejected.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(writer.calls.load(Ordering::SeqCst), previous);
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("origin", source.address.parse().unwrap());
    headers.insert(
        "host",
        source
            .address
            .trim_start_matches("http://")
            .parse()
            .unwrap(),
    );
    let stale = Mutation::browser(
        Arc::clone(&source.auth),
        Some(crate::webui::listen::AuthGeneration(Some(u64::MAX))),
        headers,
    );
    let refused = forward_with(
        stale,
        "ny".into(),
        serde_json::from_value(command.clone()).unwrap(),
        operations::Permit::admit(false).unwrap_or_else(|_| panic!("test write slot")),
        |_| Ok("ny".into()),
    )
    .await;
    assert_eq!(refused.status(), StatusCode::CONFLICT);
    assert_eq!(writer.calls.load(Ordering::SeqCst), previous);
    assert!(
        !notify_store::load_config(writer.store())
            .unwrap()
            .0
            .llm
            .enabled
    );
    writer.hide_response.store(true, Ordering::SeqCst);
    let response = client
        .post(&endpoint)
        .header("origin", &source.address)
        .json(&command)
        .send()
        .await
        .unwrap();
    writer.hide_response.store(false, Ordering::SeqCst);
    assert_eq!(response.status(), reqwest::StatusCode::SERVICE_UNAVAILABLE);
    let unknown = response.json::<Value>().await.unwrap();
    assert_eq!(unknown["data"]["outcome"], "unknown");
    assert_eq!(unknown["data"]["code"], "shared_outcome_unknown");
    assert_eq!(writer.calls.load(Ordering::SeqCst), previous + 1);
    assert!(
        notify_store::load_config(writer.store())
            .unwrap()
            .0
            .llm
            .enabled
    );
    assert!(
        !notify_store::load_config(source.store())
            .unwrap()
            .0
            .llm
            .enabled
    );
    let response = client
        .post(&endpoint)
        .header("origin", &source.address)
        .json(&json!({
            "binding":read["shared_edit"]["binding"],"operation":"settings","payload":{}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    let reread = response.json::<Value>().await.unwrap();
    assert_eq!(reread["data"]["config"]["llm"]["enabled"], true);
    assert_eq!(writer.calls.load(Ordering::SeqCst), previous + 2);
}

#[tokio::test]
async fn signed_learning_clear_unknown_readback_and_current_edit_survive_history_removal() {
    use crate::notify::llm::learning;
    let (writer, source) = paired().await;
    notify_store::save_config(
        writer.store(),
        &crate::notify::NotifyConfig::default(),
        None,
    )
    .unwrap();
    let value = learning::Value {
        kind: learning::Kind::Knowledge,
        topic: "signed_learning_fact".into(),
        predicate: "meaning".into(),
        text: "Retained current fact".into(),
        context: "An explicit operator fact".into(),
        audience: learning::Audience::Global,
        status: learning::Status::UserConfirmed,
        evidence_ids: vec!["operator".into()],
        valid_from: None,
        expires_at: None,
    };
    let current = learning::update(
        writer.store(),
        &value.identity(),
        0,
        value,
        vec![learning::Evidence {
            id: "operator".into(),
            source: learning::Source::Administrator {
                principal: "signed_test".into(),
                operation_id: "create_fact".into(),
            },
            audience: learning::Audience::Global,
            public_topic: true,
            observed_at: crate::storage::now(),
            occurred_at: None,
            excerpt: "Explicit management test".into(),
        }],
        learning::Author::Operator,
        "create_fact",
    )
    .unwrap();
    let (_, state) = source
        .call("ny", json!({"operation":"learning_lifecycle","payload":{}}))
        .await
        .unwrap();
    assert_eq!(state["data"]["active"], false);
    let binding = state["shared_edit"]["binding"].clone();
    let (status, activated) = source
        .call(
            "ny",
            json!({"binding":binding,"operation":"learning_activate","payload":{}}),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{activated}");
    assert_eq!(activated["data"]["operation_epoch"], 1);
    let (status, catalogue) = source.call("ny", json!({"binding":binding,"operation":"learning_catalogue","payload":{"q":"signed_learning_fact"}})).await.unwrap();
    assert_eq!(status, 200, "{catalogue}");
    assert_eq!(catalogue["data"]["total"], 1);
    assert_eq!(catalogue["data"]["items"][0]["id"], current.id);
    let (_, preview) = source
        .call(
            "ny",
            json!({"binding":binding,"operation":"learning_history_preview","payload":{}}),
        )
        .await
        .unwrap();
    let operation = json!({"epoch":preview["data"]["operation_epoch"],"id":"clear_signed_history"});
    let command = json!({"binding":binding,"operation":"learning_history_clear","payload":{
        "operation":operation,"selection":{"mode":"all","cutoff":preview["data"]["cutoff"],"clear_token":preview["data"]["clear_token"]}
    }});
    let client = reqwest::Client::new();
    let calls = writer.calls.load(Ordering::SeqCst);
    writer.hide_response.store(true, Ordering::SeqCst);
    let response = client
        .post(format!("{}/api/shared-forward-fixture", source.address))
        .header("origin", &source.address)
        .json(&command)
        .send()
        .await
        .unwrap();
    writer.hide_response.store(false, Ordering::SeqCst);
    let unknown = response.json::<Value>().await.unwrap();
    assert_eq!(unknown["data"]["outcome"], "unknown", "{unknown}");
    assert_eq!(writer.calls.load(Ordering::SeqCst), calls + 1);
    let (status, proof) = source
        .call(
            "ny",
            json!({"binding":binding,"operation":"learning_operation","payload":operation}),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{proof}");
    assert_eq!(proof["data"]["result"]["removed_count"], 1);
    assert_eq!(
        learning::entry(writer.store(), &current.id).unwrap(),
        current
    );
    let (status, detail) = source
        .call(
            "ny",
            json!({"binding":binding,"operation":"learning_entry","payload":{"id":current.id}}),
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["data"]["change_available"], false);
    assert_eq!(detail["data"]["management_binding"]["kind"], "global");
    assert!(detail["data"]["evidence"][0].get("source").is_none());
    let edit = json!({"binding":binding,"operation":"learning_entry_edit","payload":{
        "id":current.id,"binding":detail["data"]["management_binding"],"operation":{"epoch":1,"id":"edit_after_clear"},
        "expected_revision":current.revision,"text":"Corrected without the old Change","context":current.value.context,
        "status":"user_confirmed","valid_from":null,"expires_at":null
    }});
    let (status, edited) = source.call("ny", edit.clone()).await.unwrap();
    assert_eq!(status, 200, "{edited}");
    assert_eq!(
        learning::entry(writer.store(), &current.id)
            .unwrap()
            .revision,
        2
    );
    let (status, replay) = source.call("ny", edit).await.unwrap();
    assert_eq!(status, 200, "{replay}");
    assert_eq!(replay["data"]["receipt"], edited["data"]["receipt"]);
    assert_eq!(
        learning::entry(writer.store(), &current.id)
            .unwrap()
            .revision,
        2
    );
    let (status, pruned) = source.call("ny", json!({"binding":binding,"operation":"learning_change_revert","payload":{
        "binding":{"kind":"global"},"request":{"operation":{"epoch":1,"id":"revert_pruned_history"},"change_id":current.change_id,"expected_revision":2,"fields":[]}
    }})).await.unwrap();
    assert_eq!(status, 410, "{pruned}");
    assert_eq!(pruned["data"]["code"], "history_pruned");
}

#[tokio::test]
async fn signed_learning_debug_is_writer_local_and_discard_does_not_publish_learning() {
    let (writer, source) = paired().await;
    writer.isolated_writer();
    notify_store::save_config(writer.store(), &crate::notify::NotifyConfig::default(), None).unwrap();
    let id = format!("lb_{}", "c".repeat(64));
    let (status, readback) = source
        .call("ny", json!({"operation":"learning_debug","payload":{"id":id}}))
        .await
        .unwrap();
    assert_eq!(status, 200, "{readback}");
    assert_eq!(readback["data"]["availability"], "not_recorded");
    assert_eq!(readback["data"]["server_node"], "ny");
    assert_eq!(readback["data"]["rows"], json!([]));
    let binding = readback["shared_edit"]["binding"].clone();
    let receipt = crate::notify::llm::knowledge::replication::receipt(writer.store()).unwrap();
    for _ in 0..2 {
        let (status, discarded) = source
            .call("ny", json!({"binding":binding,"operation":"learning_debug_discard","payload":{"id":id,"execution_node":"ny","revision":1}}))
            .await
            .unwrap();
        assert_eq!(status, 200, "{discarded}");
        assert!(discarded["data"]["rows"].as_array().unwrap().is_empty());
    }
    let (status, refused) = source
        .call("ny", json!({"binding":binding,"operation":"learning_debug_discard","payload":{"id":id,"execution_node":"jp","revision":1}}))
        .await
        .unwrap();
    assert_eq!(status, 409, "{refused}");
    assert_eq!(crate::notify::llm::knowledge::replication::receipt(writer.store()).unwrap(), receipt);
    assert!(crate::notify::llm::learning::batches(writer.store(), 10).unwrap().is_empty());
    assert!(crate::notify::llm::learning::changes(writer.store(), 10).unwrap().is_empty());
}

#[tokio::test]
async fn lifecycle_readiness_requires_every_actual_committed_member_fresh_and_caught_up() {
    let (writer, source) = paired().await;
    notify_store::save_config(
        writer.store(),
        &crate::notify::NotifyConfig::default(),
        None,
    )
    .unwrap();
    crate::notify::bot_profile::seed(writer.store()).unwrap();
    crate::notify::bot_profile::activate_lifecycle(writer.store(), &|| true).unwrap();
    let profile = crate::notify::bot_profile::status(writer.store()).unwrap();
    assert!(
        profile.profile_current && profile.text_data_current,
        "{profile:?}"
    );
    let (_, members) = crate::notify::openid_sync::current_members(writer.store()).unwrap();
    assert_eq!(members.len(), 2);
    assert!(members.contains(&"ny".into()) && members.contains(&"ca".into()));
    let mut config = writer.store().read("config.json").unwrap().unwrap().value;
    config["cluster"]["enabled"] = json!(true);
    writer.store().write("config.json", config).unwrap();
    let _guard = crate::cluster::tests::ClusterStateGuard::new();
    let now = crate::storage::now();
    let mut peer = crate::cluster::empty_node("ca", "ca", &source.address, 1, false, now);
    peer.health = crate::cluster::ClusterHealth::healthy();
    peer.last_seen = Some(now);
    peer.notify_bot_profile_sync_version = Some(3);
    peer.danmaku_bot_version = Some(4);
    peer.notify_bot_profile = Some(profile.clone());
    crate::cluster::cluster_state_write().nodes.clear();
    let ready = || {
        serde_json::to_value(
            crate::notify::bot_profile::lifecycle_upgrade_status(writer.store()).unwrap(),
        )
        .unwrap()
    };
    let character_ready = || serde_json::to_value(crate::notify::bot_profile::character_upgrade_status(writer.store()).unwrap()).unwrap();
    let routes_ready = || serde_json::to_value(crate::notify::bot_profile::route_groups_upgrade_status(writer.store()).unwrap()).unwrap();
    assert_eq!(ready()["all_members_ready"], false);
    crate::cluster::cluster_state_write()
        .nodes
        .insert("ca".into(), peer.clone());
    assert_eq!(ready()["all_members_ready"], false);
    peer.notify_bot_profile_sync_version = Some(4);
    crate::cluster::cluster_state_write()
        .nodes
        .insert("ca".into(), peer.clone());
    assert_eq!(ready()["all_members_ready"], true);
    assert_eq!(character_ready()["all_members_ready"], false);
    peer.notify_bot_profile_sync_version = Some(5);
    crate::cluster::cluster_state_write().nodes.insert("ca".into(),peer.clone());
    assert_eq!(character_ready()["all_members_ready"], true);
    assert_eq!(routes_ready()["all_members_ready"], false);
    peer.notify_bot_profile_sync_version = Some(6);
    crate::cluster::cluster_state_write()
        .nodes
        .insert("ca".into(), peer.clone());
    assert_eq!(routes_ready()["all_members_ready"], true);
    peer.last_seen = Some(now.saturating_sub(10_000));
    crate::cluster::cluster_state_write()
        .nodes
        .insert("ca".into(), peer.clone());
    assert_eq!(ready()["all_members_ready"], false);
    assert_eq!(character_ready()["all_members_ready"], false);
    assert_eq!(routes_ready()["all_members_ready"], false);
    peer.last_seen = Some(now);
    peer.notify_bot_profile.as_mut().unwrap().pending_revision = Some(profile.revision + 1);
    crate::cluster::cluster_state_write()
        .nodes
        .insert("ca".into(), peer.clone());
    assert_eq!(ready()["all_members_ready"], false);
    assert_eq!(routes_ready()["all_members_ready"], false);
    peer.notify_bot_profile = Some(profile.clone());
    peer.notify_bot_profile.as_mut().unwrap().revision = profile.revision.saturating_sub(1);
    crate::cluster::cluster_state_write()
        .nodes
        .insert("ca".into(), peer.clone());
    assert_eq!(ready()["all_members_ready"], false);
    assert_eq!(routes_ready()["all_members_ready"], false);
    peer.notify_bot_profile = Some(profile);
    crate::cluster::cluster_state_write()
        .nodes
        .insert("ca".into(), peer);
    let view = ready();
    assert_eq!(view["all_members_ready"], true);
    assert_eq!(view["members"].as_array().unwrap().len(), 2);
    assert_eq!(routes_ready()["all_members_ready"], true);
    assert!(
        crate::notify::llm::learning::lifecycle_state(writer.store())
            .unwrap()
            .is_some_and(|state| !state.characters_initialized)
    );
}

#[tokio::test]
async fn signed_character_profile_crud_keeps_receipts_cas_and_reference_summaries() {
    use crate::notify::llm::{characters::profiles,learning};
    let (writer,source) = paired().await;
    notify_store::save_config(writer.store(),&crate::notify::NotifyConfig::default(),None).unwrap();
    crate::notify::bot_profile::activate_lifecycle(writer.store(),&|| true).unwrap();
    let (_,read) = source.call("ny",json!({"operation":"character_initialize_preview","payload":{}})).await.unwrap();
    assert_eq!(read["data"]["initialized"],false);
    assert_eq!(read["data"]["profiles"].as_array().unwrap().len(),9);
    let binding = read["shared_edit"]["binding"].clone();
    let epoch = read["data"]["operation_epoch"].as_u64().unwrap();
    let command = |operation:&str,payload:Value| json!({"binding":binding,"operation":operation,"payload":payload});
    let (status,initialized) = source.call("ny",command("character_initialize",json!({"operation":{"epoch":epoch,"id":"signed_character_init"}}))).await.unwrap();
    assert_eq!(status,200,"{initialized}");
    assert_eq!(initialized["data"]["receipt"]["result"]["entries"].as_array().unwrap().len(),10);
    let (status,listing) = source.call("ny",command("character_catalogue",json!({"limit":2,"query":"hnn"}))).await.unwrap();
    assert_eq!(status,200,"{listing}");
    assert_eq!(listing["data"]["total"],1);
    assert_eq!(listing["data"]["items"][0]["id"],"vspo:tachibana_hinano");
    let (_,detail) = source.call("ny",command("character_detail",json!({"id":"deepseek.whale"}))).await.unwrap();
    let mut profile: profiles::Profile = serde_json::from_value(detail["data"]["profile"].clone()).unwrap();
    profile.name = "可维护的角色名称".into();
    {
        let _publication = crate::notify::llm::knowledge::replication::publication(writer.store()).unwrap();
        let receipt = crate::notify::llm::knowledge::replication::receipt(writer.store()).unwrap();
        crate::notify::bot_profile::begin_text_edit(writer.store(),&receipt).unwrap();
    }
    let (status,blocked) = source.call("ny",command("character_profile_save",json!({"profile":profile,"expected_revision":1,"operation":{"epoch":epoch,"id":"signed_pending_blocked"},"enabled":true}))).await.unwrap();
    assert_eq!(status,409,"{blocked}");
    assert_eq!(blocked["data"]["code"],"text_publication_pending");
    assert_eq!(blocked["data"]["outcome"],"not_sent");
    assert_eq!(profiles::lookup(writer.store(),"deepseek.whale").unwrap().unwrap().revision,1);
    crate::notify::bot_profile::repair_publication(writer.store()).unwrap();
    let key = learning::OperationKey {epoch,id:"signed_profile_edit".into()};
    let edit = command("character_profile_save",json!({"profile":profile,"expected_revision":1,"operation":key,"enabled":true}));
    let calls = writer.calls.load(Ordering::SeqCst);
    set_response_fault(&writer.address,Some(ResponseFault::TamperBody));
    assert!(source.call("ny",edit).await.is_err());
    set_response_fault(&writer.address,None);
    assert_eq!(writer.calls.load(Ordering::SeqCst),calls+1);
    let (_,receipt) = source.call("ny",command("learning_operation",json!(key))).await.unwrap();
    assert_eq!(receipt["data"]["operation_id"],"signed_profile_edit");
    let (status,stale) = source.call("ny",command("character_profile_save",json!({"profile":profile,"expected_revision":1,"operation":{"epoch":epoch,"id":"signed_stale"},"enabled":true}))).await.unwrap();
    assert_eq!(status,409,"{stale}");
    let (_,impact) = source.call("ny",command("character_profile_delete_preview",json!({"id":"deepseek.whale","expected_revision":2}))).await.unwrap();
    assert_eq!(impact["data"]["references"].as_array().unwrap().len(),1);
    let (status,deleted) = source.call("ny",command("character_profile_delete",json!({"id":"deepseek.whale","expected_revision":2,"impact_hash":impact["data"]["impact_hash"],"operation":{"epoch":epoch,"id":"signed_profile_delete"}}))).await.unwrap();
    assert_eq!(status,200,"{deleted}");
    let (_,associations) = source.call("ny",command("characters",json!({}))).await.unwrap();
    assert!(associations["data"]["cards"].as_array().unwrap().is_empty());
    assert_eq!(associations["data"]["identity"],"deepseek.whale");
    assert_eq!(associations["data"]["references"][0]["status"],"retracted");
    let (_,final_detail) = source.call("ny",command("character_detail",json!({"id":"deepseek.whale"}))).await.unwrap();
    assert_eq!(final_detail["data"]["profile"]["name"],"可维护的角色名称");
    assert_eq!(final_detail["data"]["revision"],3);
    assert_eq!(final_detail["data"]["usable"],false);
}
