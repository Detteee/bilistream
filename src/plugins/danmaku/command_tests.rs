use super::*;
use axum::response::IntoResponse;
use axum::{extract::Request, middleware::Next, routing::post, Router};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicUsize;
use tokio::time::Instant;

const PROCESS: &str = "plugins::danmaku::command_tests::command_node_process";
const MODE: &str = "BILISTREAM_COMMAND_TEST_MODE";
const DIRECTORY: &str = "BILISTREAM_COMMAND_TEST_DIRECTORY";

#[test]
fn command_owner_future_has_bounded_stack_state() {
    let active =
        crate::plugins::danmaku_client::run_active_danmaku_client(Arc::new(AtomicBool::new(true)));
    let (_, queue) = commands::channel();
    let owner = commands::run(queue);
    let sizes = [
        std::mem::size_of_val(&active),
        std::mem::size_of_val(&owner),
    ];
    assert!(
        sizes.iter().all(|size| *size <= 16 * 1024),
        "receiver/owner future bytes: {sizes:?}"
    );
}

#[test]
fn command_commit_survives_receiver_reload_and_slow_peers() {
    subprocess("socket");
}

#[test]
fn committed_save_result_is_not_lost_before_future_resumes() {
    subprocess("commit");
}

#[test]
fn committed_save_is_collected_after_hard_revocation() {
    subprocess("commit-revoke");
}

#[test]
fn target_area_and_same_target_repair_peer_state() {
    for mode in ["area", "same", "twitch"] {
        subprocess(mode);
    }
}

#[test]
fn disabled_sync_and_warning_hold_do_not_write_peers() {
    for mode in ["disabled", "held"] {
        subprocess(mode);
    }
}

#[test]
fn concurrent_manual_push_finishes_with_latest_saved_target() {
    subprocess("serial");
}

#[test]
fn a_failed_peer_does_not_hide_the_saved_target_or_confirmation() {
    subprocess("partial");
}

#[test]
fn command_revocation_and_source_notice_keep_original_identity() {
    subprocess("revocation");
}

#[test]
fn bounded_command_load_keeps_receiver_observation_and_safety_progressing() {
    subprocess("receiver-progress");
}

#[test]
fn query_preserves_the_configured_status_address_on_the_wire() {
    subprocess("query");
}

#[test]
fn offline_command_reply_keeps_the_short_error_in_one_danmaku() {
    subprocess("offline-error");
}

pub(crate) fn subprocess(mode: &str) {
    let root = std::env::temp_dir().join(format!(
        "bilistream-command-{}",
        crate::cluster::peer_auth::random_id().unwrap()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let result = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", PROCESS, "--ignored", "--nocapture"])
        .env(MODE, mode)
        .env(DIRECTORY, &root)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(root);
    assert!(
        result.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

struct PeerProcess {
    child: Child,
    directory: PathBuf,
    url: String,
}

impl PeerProcess {
    async fn start(root: &Path, name: &str) -> Self {
        let directory = root.join(name);
        std::fs::create_dir_all(&directory).unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", PROCESS, "--ignored", "--nocapture"])
            .env(MODE, name)
            .env(DIRECTORY, &directory)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !directory.join("ready").exists() {
            assert!(Instant::now() < deadline, "peer startup deadline");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let url = std::fs::read_to_string(directory.join("ready")).unwrap();
        Self {
            child,
            directory,
            url,
        }
    }
}

impl Drop for PeerProcess {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.directory);
    }
}

fn seed(name: &str) -> Arc<crate::storage::Store> {
    let store = crate::storage::global().unwrap();
    let mut cfg = crate::test_support::config(name, if name == "jp" { 100 } else { 0 });
    cfg.cluster.enabled = false;
    cfg.cluster.failover_timeout_secs = 120;
    cfg.bililive.room = 77;
    cfg.bililive.enable_danmaku_command = true;
    cfg.youtube.proxy = Some(format!("http://{name}.invalid:1234"));
    cfg.youtube.enable_monitor = name == "jp";
    cfg.enable_youtube_monitor = name == "jp";
    cfg.twitch.enable_monitor = false;
    cfg.enable_twitch_monitor = false;
    store
        .write("config.json", serde_json::to_value(cfg).unwrap())
        .unwrap();
    store
        .write(
            "cookies.json",
            json!({"cookie_info":{"cookies":[
                {"name":"SESSDATA","value":"synthetic-session"},
                {"name":"bili_jct","value":"synthetic-csrf"},
                {"name":"DedeUserID","value":"1"},
                {"name":"DedeUserID__ckMd5","value":"synthetic-md5"},
                {"name":"buvid3","value":"synthetic-buvid"}
            ]}}),
        )
        .unwrap();
    store
        .write(
            "channels.json",
            json!({"channels":[
        {"name":"紫宮るな","platforms":{"youtube":"UC-runa","twitch":"runa"},"aliases":[]},
                {"name":"次の配信者","platforms":{"youtube":"UC-next","twitch":null},"aliases":[]}
            ]}),
        )
        .unwrap();
    store
        .write(
            "areas.json",
            json!({"areas":[
                {"id":235,"name":"其他单机","aliases":[],"keywords":[]},
                {"id":329,"name":"虚拟主播","aliases":[],"keywords":[]}
            ]}),
        )
        .unwrap();
    set_danmaku_stop_signal(false);
    store
}

fn cluster_observations(cfg: &Config) {
    let now = crate::storage::now();
    let members: HashSet<String> = cfg
        .cluster
        .peers
        .iter()
        .map(|peer| peer.node_id.clone())
        .chain(std::iter::once(cfg.cluster.node_id.clone()))
        .collect();
    let mut state = crate::cluster::cluster_state_write();
    state.set_active_owner(Some("jp".into()));
    state.forced_owner = Some("jp".into());
    state.pending_handoff_source = None;
    state.local_execution_held = false;
    for node_id in &members {
        let peer = cfg
            .cluster
            .peers
            .iter()
            .find(|peer| &peer.node_id == node_id);
        let url = peer.map_or(cfg.cluster.public_api_url.as_str(), |peer| {
            peer.api_url.as_str()
        });
        let priority = if node_id == "jp" { 100 } else { 0 };
        let mut node = crate::cluster::empty_node(
            node_id,
            node_id,
            url,
            priority,
            node_id == &cfg.cluster.node_id,
            now,
        );
        node.health = crate::cluster::ClusterHealth::healthy();
        node.last_seen = Some(now);
        state.nodes.insert(node_id.clone(), node);
        if node_id != &cfg.cluster.node_id {
            state.peer_heartbeat_acks.insert(node_id.clone(), now);
            state.peer_owner_views.insert(
                node_id.clone(),
                crate::cluster::PeerOwnerView {
                    owner: Some("jp".into()),
                    received_at: now,
                    members: members.clone(),
                    confirmed_by_heartbeat: true,
                },
            );
        }
    }
}

async fn server(name: &str, directory: &Path) -> (String, tokio::task::JoinHandle<()>) {
    let store = seed(name);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let membership = crate::cluster::membership::Membership::new(Arc::clone(&store));
    membership
        .setup(
            crate::cluster::membership::SetupRequest {
                operation_id: crate::cluster::peer_auth::random_id().unwrap(),
                expected_local_revision: 0,
                node_id: name.into(),
                name: name.into(),
                api_url: url.clone(),
                priority: if name == "jp" { 100 } else { 0 },
            },
            name == "jp",
            || async { Ok(()) },
        )
        .await
        .unwrap();
    membership.initialize().unwrap();
    let auth =
        crate::webui::listen::AuthState::open(store, Some("command-test-password".into())).unwrap();
    let delay = directory.join("delay");
    let delayed = directory.join("delayed");
    let refuse = directory.join("refuse-sync");
    let held = directory.join("hold-capability");
    let release = directory.join("release-capability");
    let synced = directory.join("sync-received");
    let app = crate::webui::server::build_app(crate::AppState::new(), auth).layer(
        axum::middleware::from_fn(move |request: Request, next: Next| {
            let delay = delay.clone();
            let delayed = delayed.clone();
            let refuse = refuse.clone();
            let held = held.clone();
            let release = release.clone();
            let synced = synced.clone();
            async move {
                if request.uri().path() == "/api/cluster/capabilities" && delay.exists() {
                    std::fs::write(&delayed, b"started").unwrap();
                    tokio::time::sleep(Duration::from_millis(1300)).await;
                }
                if request.uri().path() == "/api/cluster/capabilities" && held.exists() {
                    std::fs::write(&delayed, b"started").unwrap();
                    tokio::time::timeout(Duration::from_secs(15), async {
                        while !release.exists() {
                            tokio::time::sleep(Duration::from_millis(10)).await;
                        }
                    })
                    .await
                    .expect("bounded held capability");
                }
                if request.uri().path() == "/api/cluster/sync-config" {
                    std::fs::write(synced, b"received").unwrap();
                }
                if request.uri().path() == "/api/cluster/sync-config" && refuse.exists() {
                    return axum::http::StatusCode::SERVICE_UNAVAILABLE.into_response();
                }
                next.run(request).await
            }
        }),
    );
    let task = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });
    (url, task)
}

async fn browser(url: &str, path: &str, body: Option<Value>) -> Value {
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let login = http
        .post(format!("{url}/api/login"))
        .json(&json!({"password":"command-test-password"}))
        .send()
        .await
        .unwrap();
    assert_eq!(login.status(), 200);
    let cookie = login.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let request = match body {
        Some(body) => http.post(format!("{url}{path}")).json(&body),
        None => http.get(format!("{url}{path}")),
    };
    let response = request
        .header("origin", url)
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "{path}");
    response.json().await.unwrap()
}

async fn enroll(root_url: &str, peer: &PeerProcess) {
    let membership = crate::cluster::membership::Membership::new(crate::storage::global().unwrap());
    let operation = crate::cluster::peer_auth::random_id().unwrap();
    let reply = browser(root_url, "/api/cluster/membership/operations", Some(json!({
        "operation_id": operation, "expected_revision":membership.manifest().unwrap().unwrap().revision,
        "kind":"add", "target_url":peer.url, "target_password":"command-test-password"
    }))).await;
    assert_eq!(reply["success"], true, "{reply}");
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let status = browser(
            root_url,
            &format!("/api/cluster/membership/operations/{operation}"),
            None,
        )
        .await;
        if status["data"]["phase"] == "completed" && status["data"]["retryable"] == false {
            break;
        }
        assert!(Instant::now() < deadline, "{status}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn socket(command: String) -> (String, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", listener.local_addr().unwrap());
    let connections = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&connections);
    let task = tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let first = observed.fetch_add(1, Ordering::SeqCst) == 0;
            let command = command.clone();
            tokio::spawn(async move {
                let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
                let _ = ws.next().await;
                if first {
                    ws.send(socket_message(
                        json!({"cmd":"DANMU_MSG","info":[[],command,[1,"owner"]]}),
                    ))
                    .await
                    .unwrap();
                }
                while let Some(Ok(_)) = ws.next().await {}
            });
        }
    });
    (url, connections, task)
}

fn socket_message(value: Value) -> tokio_tungstenite::tungstenite::Message {
    let body = serde_json::to_vec(&value).unwrap();
    let mut packet = Vec::with_capacity(16 + body.len());
    packet.extend_from_slice(&((16 + body.len()) as u32).to_be_bytes());
    packet.extend_from_slice(&16u16.to_be_bytes());
    packet.extend_from_slice(&0u16.to_be_bytes());
    packet.extend_from_slice(&5u32.to_be_bytes());
    packet.extend_from_slice(&1u32.to_be_bytes());
    packet.extend_from_slice(&body);
    tokio_tungstenite::tungstenite::Message::Binary(packet.into())
}

struct ControlledSocket {
    url: String,
    outgoing: tokio::sync::mpsc::Sender<tokio_tungstenite::tungstenite::Message>,
    heartbeats: Arc<AtomicUsize>,
    pongs: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl ControlledSocket {
    async fn start() -> Self {
        use tokio_tungstenite::tungstenite::Message;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}", listener.local_addr().unwrap());
        let (outgoing, mut incoming) = tokio::sync::mpsc::channel::<Message>(16);
        let heartbeats = Arc::new(AtomicUsize::new(0));
        let pongs = Arc::new(AtomicUsize::new(0));
        let counted_heartbeats = Arc::clone(&heartbeats);
        let counted_pongs = Arc::clone(&pongs);
        let task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let _ = socket.next().await;
            loop {
                tokio::select! {
                    message = incoming.recv() => match message {
                        Some(message) => socket.send(message).await.unwrap(),
                        None => break,
                    },
                    message = socket.next() => match message {
                        Some(Ok(Message::Binary(bytes))) if bytes.get(8..12) == Some(&2u32.to_be_bytes()) => {
                            counted_heartbeats.fetch_add(1, Ordering::SeqCst);
                        }
                        Some(Ok(Message::Pong(bytes))) if bytes.as_ref() == b"bounded-command-progress" => {
                            counted_pongs.fetch_add(1, Ordering::SeqCst);
                        }
                        Some(Ok(_)) => {},
                        _ => break,
                    },
                }
            }
        });
        Self {
            url,
            outgoing,
            heartbeats,
            pongs,
            task,
        }
    }
}

impl Drop for ControlledSocket {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn sender() -> (String, Arc<Mutex<Vec<String>>>, tokio::task::JoinHandle<()>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let captured = Arc::clone(&seen);
    let app = Router::new().route(
        "/send",
        post(move |body: String| {
            captured.lock().unwrap().push(body);
            async { axum::Json(json!({"code":0,"message":""})) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/send", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (url, seen, task)
}

#[tokio::test]
#[ignore = "isolated real Store, receiver and signed peer fixture"]
async fn command_node_process() {
    let Ok(mode) = std::env::var(MODE) else {
        return;
    };
    crate::install_crypto_provider();
    let _ = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::INFO)
        .with_ansi(false)
        .try_init();
    let directory = PathBuf::from(std::env::var_os(DIRECTORY).unwrap());
    if mode == "ca" || mode == "ny" {
        let (url, _server) = server(&mode, &directory).await;
        std::fs::write(directory.join("ready"), url).unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            if let Ok(cfg) = load_config().await {
                cluster_observations(&cfg);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        return;
    }
    tokio::time::timeout(Duration::from_secs(50), async {
        if mode.starts_with("end-") {
            let store = seed("jp");
            let cfg = load_config().await.unwrap();
            let (url, seen, server) = sender().await;
            let mut fixture_cfg = cfg.clone();
            fixture_cfg.snapshot = None;
            let request = crate::danmaku_bot::transport::TestRequest {
                store,
                cfg: fixture_cfg,
                url,
            };
            crate::danmaku_bot::transport::TEST_REQUEST
                .scope(
                    request,
                    Box::pin(crate::runtime::tests::end_notice_fixture(&mode, &cfg, seen)),
                )
                .await;
            server.abort();
        } else if mode == "query" {
            Box::pin(query_status()).await;
        } else if mode == "offline-error" {
            Box::pin(offline_error()).await;
        } else if mode == "revocation" {
            Box::pin(revocation()).await;
        } else if mode == "receiver-progress" {
            Box::pin(receiver_progress(&directory)).await;
        } else {
            Box::pin(lifecycle(&directory, &mode)).await;
        }
    })
    .await
    .expect("bounded command fixture");
}

async fn receiver_progress(directory: &Path) {
    use tracing::instrument::WithSubscriber;
    let (root_url, root_server) = server("jp", directory).await;
    let ca = PeerProcess::start(directory, "ca").await;
    let ny = PeerProcess::start(directory, "ny").await;
    enroll(&root_url, &ca).await;
    enroll(&root_url, &ny).await;
    for peer in [&ca, &ny] {
        let synced = peer.directory.join("sync-received");
        if synced.exists() {
            std::fs::remove_file(synced).unwrap();
        }
    }
    let store = crate::storage::global().unwrap();
    let mut cfg = load_config().await.unwrap();
    cfg.youtube.channel_name = "紫宮るな".into();
    cfg.youtube.channel_id = "UC-runa".into();
    cfg.youtube.area_v2 = 235;
    cfg.history.enabled = true;
    cfg.history.capture = false;
    crate::config::save_config(&mut cfg).await.unwrap();
    cluster_observations(&cfg);
    let revision = store.revision("config.json").unwrap();
    crate::history::start().await;
    crate::events::seal();
    tokio::time::timeout(Duration::from_secs(3), async {
        while crate::history::shared()
            .unwrap()
            .status
            .lock()
            .unwrap()
            .state
            != "running"
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("history writer ready");
    crate::history::on_bili_started(&cfg, "bounded-command-live");
    let session = crate::history::SessionGuard::start(&cfg, "YT", "UC-runa", "紫宮るな", None);
    for peer in [&ca, &ny] {
        std::fs::write(peer.directory.join("hold-capability"), b"hold").unwrap();
    }
    let socket = ControlledSocket::start().await;
    let (url, seen, send_server) = sender().await;
    let mut request_cfg = cfg.clone();
    request_cfg.snapshot = None;
    let request = crate::danmaku_bot::transport::TestRequest {
        store: Arc::clone(&store),
        cfg: request_cfg,
        url,
    };
    let (dispatch, logs) = crate::logging::test_capture::subscriber(tracing::Level::INFO);
    let run = crate::plugins::danmaku_client::TEST_SOCKET_URL
        .scope(
            socket.url.clone(),
            TEST_SOURCE_STATUS.scope(
                SourceStatus {
                    is_live: true,
                    topic: Some("game".into()),
                    title: Some("a game".into()),
                    ..Default::default()
                },
                crate::danmaku_bot::transport::TEST_REQUEST.scope(
                    request,
                    Box::pin(crate::plugins::danmaku_client::run_active_danmaku_client(
                        Arc::new(AtomicBool::new(true)),
                    )),
                ),
            ),
        )
        .with_subscriber(dispatch);
    tokio::pin!(run);
    let check = async {
        let command = || {
            socket_message(
                json!({"cmd":"DANMU_MSG","info":[[],"%转播%YT%紫宮るな%其他单机",[1,"owner"]]}),
            )
        };
        socket.outgoing.send(command()).await.unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while [&ca, &ny]
                .iter()
                .any(|peer| !peer.directory.join("delayed").exists())
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("command held in both signed peer capabilities");
        for _ in 0..11 {
            socket.outgoing.send(command()).await.unwrap();
        }
        socket
            .outgoing
            .send(socket_message(
                json!({"cmd":"WATCHED_CHANGE","data":{"room_id":77,"num":123}}),
            ))
            .await
            .unwrap();
        socket.outgoing.send(socket_message(json!({"cmd":"ROOM_CONTENT_AUDIT_REPORT","data":{"audit_title":"bounded receiver safety dispatch"}}))).await.unwrap();
        socket
            .outgoing
            .send(tokio_tungstenite::tungstenite::Message::Ping(
                b"bounded-command-progress".to_vec().into(),
            ))
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let output = logs.text();
                if output.matches("命令未接收：处理队列已满或已停止").count() == 3
                    && output.contains("B站房间标题修改已生效：bounded receiver safety dispatch")
                    && socket.pongs.load(Ordering::SeqCst) == 1
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("bounded queue cannot block receiver safety or ping-pong");
        assert!(socket.heartbeats.load(Ordering::SeqCst) > 0);
        assert!(crate::history::flush(Duration::from_secs(2)).await);
        let connection =
            rusqlite::Connection::open(store.data_dir().join("history.sqlite")).unwrap();
        let watched: i64 = connection
            .query_row(
                "SELECT watched_count FROM sessions WHERE seq=?1 AND room=77",
                [session.seq()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(watched, 123);
        assert!(seen.lock().unwrap().is_empty());
        assert_eq!(store.revision("config.json").unwrap(), revision);
        for peer in [&ca, &ny] {
            assert!(!peer.directory.join("release-capability").exists());
            assert!(!peer.directory.join("sync-received").exists());
        }
        set_danmaku_stop_signal(true);
    };
    tokio::select! {
        result = &mut run => panic!("receiver owner exited before controlled stop: {result:?}"),
        () = check => {},
    }
    tokio::time::timeout(Duration::from_secs(2), &mut run)
        .await
        .expect("receiver and queued command owner stop promptly")
        .unwrap();
    for peer in [&ca, &ny] {
        std::fs::write(peer.directory.join("release-capability"), b"release").unwrap();
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(store.revision("config.json").unwrap(), revision);
    for peer in [&ca, &ny] {
        assert!(!peer.directory.join("sync-received").exists());
        let view = browser(&peer.url, "/api/config", None).await;
        assert_ne!(view["youtube"]["channel_id"], "UC-runa");
    }
    assert_eq!(
        logs.text()
            .matches("命令未接收：处理队列已满或已停止")
            .count(),
        3
    );
    drop(session);
    assert!(crate::history::flush(Duration::from_secs(2)).await);
    root_server.abort();
    send_server.abort();
}

async fn lifecycle(directory: &Path, mode: &str) {
    let (root_url, root_server) = server("jp", directory).await;
    let ca = PeerProcess::start(directory, "ca").await;
    let ny = PeerProcess::start(directory, "ny").await;
    enroll(&root_url, &ca).await;
    enroll(&root_url, &ny).await;
    let mut cfg = load_config().await.unwrap();
    if matches!(mode, "area" | "same" | "held") {
        cfg.youtube.channel_name = "紫宮るな".into();
        cfg.youtube.channel_id = "UC-runa".into();
        cfg.youtube.area_v2 = if mode == "area" { 329 } else { 235 };
        crate::config::save_config(&mut cfg).await.unwrap();
    } else if mode == "disabled" {
        cfg.cluster.sync_monitored_channels = false;
        crate::config::save_config(&mut cfg).await.unwrap();
    }
    let revision = crate::storage::global()
        .unwrap()
        .revision("config.json")
        .unwrap();
    cluster_observations(&cfg);
    assert!(crate::cluster::local_monitoring_allowed(&cfg));
    let warnings = warning_tracker();
    let held = BroadcastSource::new("YT", "紫宮るな", "UC-runa", Some("episode-1"));
    let _owner = (mode == "held").then(|| warnings.own_source(1, held.clone()));
    if mode == "held" {
        warnings
            .mark_event(&mut warnings.capture_event(), None)
            .unwrap();
    }
    std::fs::write(ca.directory.join("delay"), b"delay").unwrap();
    std::fs::write(ny.directory.join("delay"), b"delay").unwrap();
    if mode == "partial" {
        std::fs::write(ny.directory.join("refuse-sync"), b"refuse").unwrap();
    }
    let platform = if mode == "twitch" { "TW" } else { "YT" };
    let (ws, connections, socket_server) =
        socket(format!("%转播%{platform}%紫宮るな%其他单机")).await;
    let (url, seen, send_server) = sender().await;
    let published = Arc::new(tokio::sync::Notify::new());
    let notification = Arc::clone(&published);
    let (release, wait) = std::sync::mpsc::channel();
    let wait = Mutex::new(wait);
    let once = AtomicBool::new(false);
    let barrier = matches!(mode, "commit" | "commit-revoke");
    let hook: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        if barrier && !once.swap(true, Ordering::SeqCst) {
            notification.notify_one();
            wait.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(8))
                .unwrap();
        }
    });
    let mut request_cfg = cfg.clone();
    request_cfg.snapshot = None;
    let request = crate::danmaku_bot::transport::TestRequest {
        store: crate::storage::global().unwrap(),
        cfg: request_cfg,
        url,
    };
    let active =
        crate::plugins::danmaku_client::run_active_danmaku_client(Arc::new(AtomicBool::new(true)));
    eprintln!(
        "active receiver future bytes={}",
        std::mem::size_of_val(&active)
    );
    let run = crate::plugins::danmaku_client::TEST_SOCKET_URL.scope(
        ws,
        TEST_SOURCE_STATUS.scope(
            SourceStatus {
                is_live: true,
                topic: Some("game".into()),
                title: Some("a game".into()),
                ..Default::default()
            },
            crate::config::TEST_SAVE_PUBLISHED.scope(
                hook,
                crate::danmaku_bot::transport::TEST_REQUEST.scope(request, Box::pin(active)),
            ),
        ),
    );
    let check = async {
        if mode == "serial" {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !ca.directory.join("delayed").exists() {
                assert!(
                    Instant::now() < deadline,
                    "first signed capability was not dispatched"
                );
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let mut latest = load_config().await.unwrap();
            assert_eq!(latest.youtube.channel_id, "UC-runa");
            latest.youtube.channel_id = "UC-next".into();
            latest.youtube.channel_name = "次の配信者".into();
            latest.youtube.area_v2 = 329;
            crate::config::save_config(&mut latest).await.unwrap();
            let result = browser(&root_url, "/api/cluster/push-config", Some(json!({}))).await;
            assert_eq!(result["success"], true, "{result}");
        }
        if barrier {
            published.notified().await;
            assert_eq!(load_config().await.unwrap().youtube.channel_id, "UC-runa");
            tokio::time::sleep(Duration::from_millis(1200)).await;
            if mode == "commit-revoke" {
                set_danmaku_stop_signal(true);
            }
            release.send(()).unwrap();
        }
        if mode == "commit-revoke" {
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        let changed = !matches!(mode, "same" | "held");
        while seen.lock().unwrap().is_empty() || (changed && connections.load(Ordering::SeqCst) < 2)
        {
            assert!(
                Instant::now() < deadline,
                "saved={} sends={} connections={}",
                load_config().await.unwrap().youtube.channel_id,
                seen.lock().unwrap().len(),
                connections.load(Ordering::SeqCst)
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert_eq!(seen.lock().unwrap().len(), 1);
        let body = seen.lock().unwrap()[0].clone();
        let form: std::collections::BTreeMap<String, String> =
            serde_urlencoded::from_str(&body).unwrap();
        let expected = match mode {
            "same" => "YT 监听对象已是：紫宮るな - 其他单机",
            "held" => "⚠️ 紫宮るな 因警告/切断，请切换其他频道",
            "twitch" => "更新：TW - 紫宮るな - 其他单机",
            _ => "更新：YT - 紫宮るな - 其他单机",
        };
        assert_eq!(form["msg"], expected);
        if !changed {
            assert_eq!(
                crate::storage::global()
                    .unwrap()
                    .revision("config.json")
                    .unwrap(),
                revision
            );
        }
        for peer in [&ca, &ny] {
            let view = browser(&peer.url, "/api/config", None).await;
            if matches!(mode, "disabled" | "held") || (mode == "partial" && peer.url == ny.url) {
                assert_ne!(view["youtube"]["channel_id"], "UC-runa", "{view}");
            } else {
                let platform = if mode == "twitch" {
                    "twitch"
                } else {
                    "youtube"
                };
                let id = match mode {
                    "twitch" => "runa",
                    "serial" => "UC-next",
                    _ => "UC-runa",
                };
                assert_eq!(view[platform]["channel_id"], id, "{view}");
                assert_eq!(
                    view[platform]["area_v2"],
                    if mode == "serial" { 329 } else { 235 }
                );
            }
            assert_eq!(view["youtube"]["enable_monitor"], false);
            assert_eq!(view["twitch"]["enable_monitor"], false);
            let node = if peer.url == ca.url { "ca" } else { "ny" };
            assert_eq!(
                view["youtube"]["proxy"],
                format!("http://{node}.invalid:1234")
            );
        }
        if mode == "held" {
            assert!(warnings.snapshot().holds(&held));
        }
        set_danmaku_stop_signal(true);
    };
    let (result, ()) = tokio::join!(run, check);
    result.unwrap();
    if mode == "commit-revoke" {
        assert_eq!(load_config().await.unwrap().youtube.channel_id, "UC-runa");
        assert!(seen.lock().unwrap().is_empty());
        for peer in [&ca, &ny] {
            let view = browser(&peer.url, "/api/config", None).await;
            assert_ne!(view["youtube"]["channel_id"], "UC-runa");
        }
    }
    root_server.abort();
    socket_server.abort();
    send_server.abort();
}

async fn revocation() {
    let store = seed("jp");
    let cfg = load_config().await.unwrap();
    let (url, seen, server) = sender().await;
    let mut fixture_cfg = cfg.clone();
    fixture_cfg.snapshot = None;
    let request = crate::danmaku_bot::transport::TestRequest {
        store: Arc::clone(&store),
        cfg: fixture_cfg,
        url,
    };
    crate::danmaku_bot::transport::TEST_REQUEST
        .scope(request, async {
            let mut current = load_config().await.unwrap();
            current.interval += 1;
            crate::config::save_config(&mut current).await.unwrap();
            assert!(!crate::config::config_is_current(&cfg));
            crate::danmaku_bot::transport::send_mechanical(&cfg, "source ended")
                .await
                .unwrap();
            assert_eq!(seen.lock().unwrap().len(), 1);
            let account = crate::danmaku_bot::account::snapshot(&current)
                .unwrap()
                .unwrap();
            let (queue, receiver) = commands::channel();
            commands::enqueue(
                &queue,
                &current,
                account,
                " :%查询".into(),
                true,
                "owner".into(),
            );
            let epoch = crate::cluster::execution_epoch();
            {
                let mut state = crate::cluster::cluster_state_write();
                state.set_active_owner(Some("elsewhere".into()));
                state.set_active_owner(Some("jp".into()));
            }
            assert_ne!(epoch, crate::cluster::execution_epoch());
            drop(queue);
            commands::run(receiver).await;
            assert_eq!(seen.lock().unwrap().len(), 1);
            let (queue, mut receiver) = commands::channel();
            for _ in 0..12 {
                commands::enqueue(
                    &queue,
                    &current,
                    crate::danmaku_bot::account::snapshot(&current)
                        .unwrap()
                        .unwrap(),
                    " :%查询".into(),
                    true,
                    "owner".into(),
                );
            }
            assert_eq!(queue.capacity(), 0);
            let mut admitted = 0;
            while receiver.try_recv().is_ok() {
                admitted += 1;
            }
            assert_eq!(admitted, 8);
            drop(queue);
            current.bililive.room = 78;
            crate::config::save_config(&mut current).await.unwrap();
            assert!(
                crate::danmaku_bot::transport::send_mechanical(&cfg, "old room ended")
                    .await
                    .is_err()
            );
            assert_eq!(seen.lock().unwrap().len(), 1);
        })
        .await;
    server.abort();
}

async fn offline_error() {
    let store = seed("jp");
    store
        .write(
            "channels.json",
            json!({"channels":[
                {"name":"白波らむね","platforms":{"twitch":"ramune"},"aliases":[]}
            ]}),
        )
        .unwrap();
    store
        .write(
            "areas.json",
            json!({"areas":[
                {"id":240,"name":"APEX英雄","aliases":["APEX"],"keywords":[]}
            ]}),
        )
        .unwrap();
    let cfg = load_config().await.unwrap();
    let account = crate::danmaku_bot::account::snapshot(&cfg)
        .unwrap()
        .unwrap();
    let (url, seen, server) = sender().await;
    let mut request_cfg = cfg.clone();
    request_cfg.snapshot = None;
    let request = crate::danmaku_bot::transport::TestRequest {
        store,
        cfg: request_cfg,
        url,
    };
    let (queue, receiver) = commands::channel();
    commands::enqueue(
        &queue,
        &cfg,
        account,
        " :%转播%TW%白波らむね%APEX".into(),
        true,
        "owner".into(),
    );
    drop(queue);
    TEST_SOURCE_STATUS
        .scope(
            SourceStatus::default(),
            crate::danmaku_bot::transport::TEST_REQUEST
                .scope(request, Box::pin(commands::run(receiver))),
        )
        .await;
    let messages: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .map(|body| {
            let form: std::collections::BTreeMap<String, String> =
                serde_urlencoded::from_str(body).unwrap();
            form["msg"].clone()
        })
        .collect();
    assert_eq!(messages, ["错误：白波らむね 未在直播"]);
    server.abort();
}

async fn query_status() {
    let store = seed("jp");
    store
        .write(
            crate::danmaku_bot::account::RECORD,
            serde_json::to_value(crate::danmaku_bot::account::Record {
                generation: 1,
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
    let (url, seen, server) = sender().await;
    for address in [
        "status.detteee.xyz",
        "this-address-is-too-long-even-for-the-eighty-unit-limit-so-it-cannot-be-sent.example.org",
    ] {
        seen.lock().unwrap().clear();
        let mut cfg = load_config().await.unwrap();
        cfg.cluster.public_status.public_url = address.into();
        crate::config::save_config(&mut cfg).await.unwrap();
        let account = crate::danmaku_bot::account::snapshot(&cfg)
            .unwrap()
            .unwrap();
        assert!(!account.dedicated && account.generation > 0);
        let mut request_cfg = cfg.clone();
        request_cfg.snapshot = None;
        let request = crate::danmaku_bot::transport::TestRequest {
            store: Arc::clone(&store),
            cfg: request_cfg,
            url: url.clone(),
        };
        let (queue, receiver) = commands::channel();
        commands::enqueue(
            &queue,
            &cfg,
            account,
            " :%查询".into(),
            true,
            "owner".into(),
        );
        drop(queue);
        crate::danmaku_bot::transport::TEST_REQUEST
            .scope(request, Box::pin(commands::run(receiver)))
            .await;
        let messages: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|body| {
                let form: std::collections::BTreeMap<String, String> =
                    serde_urlencoded::from_str(body).unwrap();
                form["msg"].clone()
            })
            .collect();
        assert!(messages.iter().any(|message| message.starts_with("YT:")));
        assert!(messages.iter().any(|message| message.starts_with("TW:")));
        assert!(!messages.iter().any(|message| message == "网页详情："));
        if address == "status.detteee.xyz" {
            assert_eq!(
                messages
                    .iter()
                    .filter(|message| message.contains(address))
                    .count(),
                1,
                "{messages:?}"
            );
        } else {
            assert!(
                messages
                    .iter()
                    .all(|message| !message.contains("example.org")
                        && !message.contains("this-address")),
                "{messages:?}"
            );
        }
    }
    server.abort();
}
