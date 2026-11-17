use super::*;
use crate::cluster::{membership, peer_auth};
use crate::danmaku_bot::PROTOCOL_VERSION;
use crate::notify::test_support::TestStore;
use std::sync::atomic::{AtomicBool, Ordering};

// Driver intentionally consumes the process Store and role map. Exercise it in
// one child process so the ordinary parallel suites never share those mutations.
#[test]
fn owner_change_during_signed_peer_read_cannot_bless_new_round() {
    const CHILD: &str = "BILISTREAM_BILI_SYNC_RACE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cluster::danmaku_bot::review_tests::owner_change_during_signed_peer_read_cannot_bless_new_round",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id();
        let output = child.wait_with_output().unwrap();
        let _ = std::fs::remove_dir_all(
            std::env::temp_dir().join(format!("bilistream-unit-store-{pid}")),
        );
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(delayed_owner_change());
}

async fn descriptor(store: &Arc<Store>, node: &str, endpoint: String) -> membership::Descriptor {
    let mut cfg = crate::test_support::config(node, 1);
    cfg.cluster.enabled = false;
    store
        .write("config.json", serde_json::to_value(cfg).unwrap())
        .unwrap();
    let member = membership::Membership::new(Arc::clone(store));
    member
        .setup(
            membership::SetupRequest {
                operation_id: peer_auth::random_id().unwrap(),
                expected_local_revision: 0,
                node_id: node.into(),
                name: node.into(),
                api_url: endpoint,
                priority: 1,
            },
            true,
            || async { Ok(()) },
        )
        .await
        .unwrap();
    member.local().unwrap().descriptor.unwrap()
}

async fn delayed_owner_change() {
    crate::install_crypto_provider();
    let _roles = crate::cluster::tests::ClusterStateGuard::new();
    let local = crate::storage::global().unwrap();
    let remote = TestStore::new("bili-race-signed-peer");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let local_desc = descriptor(&local, "successor", "http://127.0.0.1:9".into()).await;
    let remote_desc = descriptor(&remote.1, "survivor", endpoint.clone()).await;
    let manifest = membership::Manifest::new(
        peer_auth::random_id().unwrap(),
        2,
        vec![local_desc.clone(), remote_desc.clone()],
        None,
    )
    .unwrap();
    for (store, own, other) in [
        (&local, &local_desc, &remote_desc),
        (&remote.1, &remote_desc, &local_desc),
    ] {
        let mut cfg = crate::test_support::config(&own.node_id, 1);
        cfg.cluster.enabled = true;
        cfg.cluster.peers = vec![crate::config::ClusterPeer {
            node_id: other.node_id.clone(),
            name: other.name.clone(),
            api_url: other.api_url.clone(),
            priority: 1,
        }];
        store
            .write("config.json", serde_json::to_value(cfg).unwrap())
            .unwrap();
        store
            .write(
                membership::MANIFEST_RECORD,
                serde_json::to_value(&manifest).unwrap(),
            )
            .unwrap();
    }
    remote
        .1
        .write(
            policy::RECORD,
            serde_json::json!({
                "schema":2,"memory_link_generation":0,
                "stamp":{"sequence":8,"writer":"removed-predecessor"},
                "policy":{"enabled":false,"mode":"off","memory_link":null,"talk":37}
            }),
        )
        .unwrap();
    let notice_checkpoint = serde_json::json!({
        "schema": 1,
        "stamp": {"sequence": 9, "writer": "removed-predecessor"},
        "room_id": 777,
        "marks": [{"key": "stream.live:youtube:UCwatched", "notified_at": 20}]
    });
    remote
        .1
        .write(notices::RECORD, notice_checkpoint.clone())
        .unwrap();
    let cfg = crate::config::load_config().await.unwrap();
    let at = crate::storage::now();
    {
        let mut state = crate::cluster::cluster_state_write();
        state.active_owner = Some("survivor".into());
        let mut node =
            crate::cluster::status::empty_node("survivor", "survivor", &endpoint, 1, false, at);
        node.last_seen = Some(at);
        node.health = crate::cluster::ClusterHealth::healthy();
        node.danmaku_bot_version = Some(PROTOCOL_VERSION);
        state.nodes.insert("survivor".into(), node);
        state.peer_heartbeat_acks.insert("survivor".into(), at);
        state.peer_owner_views.insert(
            "survivor".into(),
            crate::cluster::state::PeerOwnerView {
                owner: Some("survivor".into()),
                received_at: at,
                members: ["successor".into(), "survivor".into()]
                    .into_iter()
                    .collect(),
                confirmed_by_heartbeat: true,
            },
        );
    }
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let pending = Arc::new(AtomicBool::new(true));
    let first = Arc::clone(&entered);
    let resume = Arc::clone(&release);
    let auth = crate::webui::listen::AuthState::open(Arc::clone(&remote.1), None).unwrap();
    let router = crate::webui::server::build_app(crate::AppState::new(), auth).layer(
        axum::middleware::from_fn(
            move |request: axum::extract::Request, next: axum::middleware::Next| {
                let entered = Arc::clone(&first);
                let release = Arc::clone(&resume);
                let pending = Arc::clone(&pending);
                async move {
                    if request.uri().path()
                        == crate::cluster::peer_call::routes::DANMAKU_BOT_HEAD.path
                        && pending.swap(false, Ordering::AcqRel)
                    {
                        entered.notify_one();
                        release.notified().await;
                    }
                    next.run(request).await
                }
            },
        ),
    );
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });
    account_sync::mark_pending();
    let mut driver = Driver::default();
    let mut round = Box::pin(driver.round(Arc::clone(&local), &cfg));
    tokio::select! {
        result = &mut round => panic!("round completed before delayed peer: {result:?}"),
        reached = tokio::time::timeout(Duration::from_secs(3), entered.notified()) => reached.unwrap(),
    }
    {
        let mut state = crate::cluster::cluster_state_write();
        state.active_owner = Some("successor".into());
        state.peer_owner_views.get_mut("survivor").unwrap().owner = Some("successor".into());
    }
    release.notify_one();
    assert_eq!(round.await.unwrap_err().kind(), io::ErrorKind::WouldBlock);
    assert!(!account_sync::ready(&cfg));
    assert!(
        driver.cursors.is_empty(),
        "old round must not publish peer cursors"
    );
    driver.round(Arc::clone(&local), &cfg).await.unwrap();
    assert!(
        account_sync::ready(&cfg),
        "fresh coherent successor round must finish"
    );
    let copy = policy::parse(local.read(policy::RECORD).unwrap())
        .unwrap()
        .0;
    assert_eq!(copy.stamp.writer, "removed-predecessor");
    assert_eq!(copy.policy.talk.value(), 37);
    assert_eq!(
        local.read(notices::RECORD).unwrap().unwrap().value,
        notice_checkpoint
    );
    assert_eq!(driver.cursors.len(), 1);
    server.abort();
}
