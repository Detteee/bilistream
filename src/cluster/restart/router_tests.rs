//! The runtime exec fixture uses a second installation and production signed
//! routers here. No in-memory heartbeat is substituted for execution evidence.
use super::*;
use crate::cluster::membership::{
    Change, DecisionKind, Descriptor, InstalledReceipt, Membership, PreparedReceipt, Runtime,
    SetupRequest,
};
use crate::cluster::peer_auth::{random_id, PeerResponse, PeerScope};
use crate::cluster::peer_call::{peer_client, routes, send_to_member};
use crate::plugins::ffmpeg::{self, handoff::linux as os, FfmpegSession};
use serde_json::{json, Value};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;

const ROOT: &str = "BILISTREAM_RESTART_CLUSTER_ROOT";
const PEER: &str = "cluster::restart::router_tests::peer_router_process";

async fn serve(cfg: &Config) -> tokio::task::JoinHandle<()> {
    let address = reqwest::Url::parse(&cfg.cluster.public_api_url).unwrap();
    let listener =
        tokio::net::TcpListener::bind((address.host_str().unwrap(), address.port().unwrap()))
            .await
            .unwrap();
    let auth = crate::webui::listen::prepare_auth("127.0.0.1".parse().unwrap())
        .await
        .unwrap();
    let app = crate::webui::server::build_app(crate::AppState::current(), auth);
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    })
}

fn unused_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

fn write_json(path: &Path, value: &impl Serialize) {
    let temporary = path.with_extension("writing");
    std::fs::write(&temporary, serde_json::to_vec(value).unwrap()).unwrap();
    std::fs::rename(temporary, path).unwrap();
}

async fn wait_json(path: &Path) -> Value {
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if let Ok(bytes) = std::fs::read(path) {
            return serde_json::from_slice(&bytes).unwrap();
        }
        assert!(Instant::now() < deadline, "peer fixture did not answer");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn signed<T: Serialize>(
    membership: &Membership,
    member: &Descriptor,
    route: crate::cluster::peer_auth::RoutePolicy,
    scope: PeerScope,
    payload: &T,
) -> PeerResponse {
    let manifest = membership.manifest().unwrap().unwrap();
    send_to_member(
        membership,
        &peer_client().unwrap(),
        member,
        &manifest.cluster_id,
        manifest.revision,
        scope,
        route,
        serde_json::to_vec(payload).unwrap(),
        Duration::from_secs(5),
    )
    .await
    .unwrap()
}

/// Called before the old runtime starts its fence watchdog or media. Enrollment
/// itself crosses the signed production PREPARE/COMMIT/FINISH routes.
pub(crate) async fn prepare_cluster(cfg: &mut Config, directory: &Path) {
    let root = directory.join("cluster");
    std::fs::create_dir_all(&root).unwrap();
    let parent = os::process_identity(std::process::id()).unwrap();
    write_json(&root.join("parent.json"), &parent);
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", PEER, "--ignored", "--nocapture"])
        .env(ROOT, &root)
        .env("BILISTREAM_PASSWORD", "synthetic-restart-peer")
        .env_remove("BILISTREAM_STREAM_RESTART_FD")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    // The same-PID exec retains this child. Its bounded loop also exits if this
    // fixture dies; the new image requests shutdown and reaps it below.
    let peer_pid = child.id();
    drop(child);
    let ready = wait_json(&root.join("ready.json")).await;
    assert_eq!(ready["pid"].as_u64(), Some(u64::from(peer_pid)));
    let store = crate::storage::global().unwrap();
    let membership = Membership::new(store.clone());
    membership
        .setup(
            SetupRequest {
                operation_id: random_id().unwrap(),
                expected_local_revision: store.revision(LOCAL_RECORD).unwrap().unwrap_or(0),
                node_id: cfg.cluster.node_id.clone(),
                name: cfg.cluster.node_id.clone(),
                api_url: unused_url(),
                priority: 100,
            },
            true,
            || async { Ok(()) },
        )
        .await
        .unwrap();
    let identity = membership.identity().unwrap();
    let operation = membership
        .begin(
            random_id().unwrap(),
            1,
            identity.public().member_id.clone(),
            Change::Add {
                target_url: ready["url"].as_str().unwrap().into(),
            },
        )
        .unwrap();
    let runtime = Runtime::new(
        membership.clone(),
        peer_client().unwrap(),
        Arc::new(|| Box::pin(async { Ok(()) })),
    );
    let (_, reservation) = runtime
        .reserve_remote(&operation, "synthetic-restart-peer".into())
        .await
        .unwrap();
    let crate::cluster::membership::Reservation::Reserved(receipt) = reservation else {
        panic!("peer fixture enrollment was refused");
    };
    let proposal = membership
        .propose(operation.intent.operation_id.clone(), Some(receipt))
        .unwrap();
    let peer = proposal
        .desired
        .members
        .iter()
        .find(|member| member.node_id == "restart-peer")
        .unwrap()
        .clone();
    let prepared = membership
        .prepare(proposal.clone(), || async { Ok(()) })
        .await
        .unwrap();
    let id = proposal.intent.operation_id.clone();
    membership.record_prepare(id.clone(), prepared).unwrap();
    let response = signed(
        &membership,
        &peer,
        routes::PREPARE,
        PeerScope::Operation(id.clone()),
        &proposal,
    )
    .await;
    assert_eq!(response.status, 200);
    let prepared: PreparedReceipt = serde_json::from_slice(&response.body).unwrap();
    membership.record_prepare(id.clone(), prepared).unwrap();
    let decision = membership.decide(id.clone(), DecisionKind::Commit).unwrap();
    // Operation messages remain signed at their base revision through commit.
    let response = signed(
        &membership,
        &peer,
        routes::DECISION,
        PeerScope::Operation(id.clone()),
        &decision,
    )
    .await;
    assert_eq!(response.status, 200);
    let installed: InstalledReceipt = serde_json::from_slice(&response.body).unwrap();
    membership.record_installed(id.clone(), installed).unwrap();
    let installed = membership.apply_decision(decision).unwrap().unwrap();
    membership.record_installed(id.clone(), installed).unwrap();
    let finish = membership.decide_finish(id).unwrap();
    let response = send_to_member(
        &membership,
        &peer_client().unwrap(),
        &peer,
        &operation.intent.base.cluster_id,
        operation.intent.base.revision,
        PeerScope::Operation(operation.intent.operation_id),
        routes::FINISH,
        serde_json::to_vec(&finish).unwrap(),
        Duration::from_secs(5),
    )
    .await
    .unwrap();
    assert_eq!(response.status, 200);
    membership.apply_finish(finish).unwrap();
    *cfg = crate::config::load_config().await.unwrap();
    fresh_exchange(cfg).await;
    assert!(crate::cluster::local_monitoring_allowed(cfg));
}

async fn fresh_exchange(cfg: &Config) {
    let local = crate::cluster::collect_local_snapshot(cfg, String::new()).await;
    crate::cluster::update_node(local.clone(), &cfg.cluster.node_id);
    crate::cluster::send_heartbeats(cfg, local).await;
    crate::cluster::handoff::persist(cfg).await.unwrap();
}

/// A real peer keeps refreshing quorum while the fixture's encoder warms up.
/// Stop this task at request admission; the capsule must spend that last proof.
pub(crate) fn keep_peer_fresh(cfg: &Config) -> tokio::task::JoinHandle<()> {
    let cfg = cfg.clone();
    tokio::spawn(async move {
        loop {
            fresh_exchange(&cfg).await;
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    })
}

fn media_children() -> Vec<std::os::fd::OwnedFd> {
    let mut result = Vec::new();
    for entry in std::fs::read_dir("/proc/self/task").unwrap() {
        let entry = entry.unwrap();
        let Ok(children) = std::fs::read_to_string(entry.path().join("children")) else {
            continue;
        };
        for pid in children
            .split_whitespace()
            .filter_map(|s| s.parse::<u32>().ok())
        {
            if std::fs::read_to_string(format!("/proc/{pid}/comm"))
                .is_ok_and(|name| name.trim() == "ffmpeg")
            {
                result.push(os::open_pidfd(pid).unwrap());
            }
        }
    }
    assert!(!result.is_empty(), "fixture must own real inherited media");
    result
}

/// Runs before completion in the new image. True means production adoption may
/// finish; false means a signed control operation truthfully stopped the stream.
pub(crate) async fn exercise_pending(
    cfg: &Config,
    session: FfmpegSession,
    directory: &Path,
) -> bool {
    let root = directory.join("cluster");
    let scenario = std::env::var("BILISTREAM_RESTART_FIXTURE_SCENARIO").unwrap();
    assert!(cluster_state_read().peer_heartbeat_observed.is_empty());
    assert_eq!(
        cluster_state_read()
            .restart_continuation
            .as_ref()
            .unwrap()
            .grant
            .session,
        session.id()
    );
    assert!(!crate::cluster::local_monitoring_allowed(cfg));
    assert!(crate::cluster::existing_stream_block_reason(cfg).is_none());
    assert!(ready_for_completion(cfg, session.id()).is_err());
    let children = media_children();
    let server = serve(cfg).await;
    if matches!(
        scenario.as_str(),
        "cluster-resume" | "cluster-resume-checkpoint"
    ) {
        fresh_exchange(cfg).await;
        ready_for_completion(cfg, session.id()).unwrap();
        assert!(!crate::cluster::local_monitoring_allowed(cfg));
        assert!(children.iter().all(|fd| os::pidfd_alive(fd).unwrap()));
        stop_peer(&root).await;
        server.abort();
        return true;
    }
    write_json(&root.join("command.json"), &json!({"action": scenario}));
    let result = wait_json(&root.join("reply.json")).await;
    assert_eq!(result["status"], 200, "signed control must succeed");
    if scenario == "cluster-demote" {
        assert_eq!(result["body"]["success"], true, "demotion was refused");
    }
    if scenario == "cluster-owner-change" {
        fresh_exchange(cfg).await;
        assert!(crate::cluster::existing_stream_block_reason(cfg).is_some());
        assert!(ready_for_completion(cfg, session.id()).is_err());
        let deadline = Instant::now() + Duration::from_secs(3);
        while children.iter().any(|fd| os::pidfd_alive(fd).unwrap()) {
            assert!(Instant::now() < deadline, "old publisher was not fenced");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    } else {
        // A successful signed receipt itself is the stop boundary, without a
        // sleep after it that could conceal an early false stopped response.
        assert!(children.iter().all(|fd| !os::pidfd_alive(fd).unwrap()));
        if scenario == "cluster-demote" {
            let body = &result["body"];
            assert_eq!(body["success"], true);
            let local = body["data"]["nodes"]
                .as_array()
                .unwrap()
                .iter()
                .find(|node| node["node_id"] == cfg.cluster.node_id)
                .unwrap();
            assert_eq!(local["ffmpeg_running"], false);
        }
    }
    assert!(!ffmpeg::is_ffmpeg_running().await);
    assert!(cluster_state_read().restart_continuation.is_none());
    stop_peer(&root).await;
    server.abort();
    false
}

async fn stop_peer(root: &Path) {
    std::fs::write(root.join("stop"), b"stop").unwrap();
    let ready = wait_json(&root.join("ready.json")).await;
    let pid = ready["pid"].as_i64().unwrap() as libc::pid_t;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        // SAFETY: this is our still-unreaped fixture child across same-PID exec.
        let result = unsafe { libc::waitpid(pid, std::ptr::null_mut(), libc::WNOHANG) };
        if result == pid {
            break;
        }
        assert!(
            result >= 0 && Instant::now() < deadline,
            "peer failed to exit"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[test]
#[ignore = "isolated production peer router for runtime exec acceptance"]
fn peer_router_process() {
    let Ok(root) = std::env::var(ROOT) else {
        return;
    };
    let root = PathBuf::from(root);
    crate::install_crypto_provider();
    crate::AppState::new().install();
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let store = crate::storage::global().unwrap();
            let mut cfg = crate::test_support::config("restart-peer", 0);
            cfg.cluster.enabled = false;
            cfg.history.enabled = false;
            store
                .write("config.json", serde_json::to_value(&cfg).unwrap())
                .unwrap();
            let membership = Membership::new(store);
            let url = unused_url();
            membership
                .setup(
                    SetupRequest {
                        operation_id: random_id().unwrap(),
                        expected_local_revision: 0,
                        node_id: "restart-peer".into(),
                        name: "restart-peer".into(),
                        api_url: url.clone(),
                        priority: 0,
                    },
                    false,
                    || async { Ok(()) },
                )
                .await
                .unwrap();
            cfg = crate::config::load_config().await.unwrap();
            // A join-ready descriptor is not yet a committed topology and
            // intentionally does not replace the standalone config address.
            cfg.cluster.public_api_url = url.clone();
            let server = serve(&cfg).await;
            write_json(
                &root.join("ready.json"),
                &json!({"pid": std::process::id(), "url": url}),
            );
            let parent: os::ProcessIdentity =
                serde_json::from_slice(&std::fs::read(root.join("parent.json")).unwrap()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(60);
            let mut handled = false;
            while Instant::now() < deadline && !root.join("stop").exists() {
                if !os::process_identity(parent.pid)
                    .is_ok_and(|current| current.start_ticks == parent.start_ticks)
                {
                    break;
                }
                if !handled && root.join("command.json").exists() {
                    handled = true;
                    let command = wait_json(&root.join("command.json")).await;
                    peer_action(&root, &membership, command["action"].as_str().unwrap()).await;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            server.abort();
        });
}

async fn peer_action(root: &Path, membership: &Membership, action: &str) {
    let cfg = crate::config::load_config().await.unwrap();
    let manifest = membership.manifest().unwrap().unwrap();
    let local = manifest
        .members
        .iter()
        .find(|member| member.node_id != "restart-peer")
        .unwrap();
    if action == "cluster-owner-change" {
        crate::cluster::force_failover(&cfg, Some("restart-peer".into()));
        write_json(&root.join("reply.json"), &json!({"status": 200}));
        return;
    }
    let response = if action == "cluster-prepare" {
        let operation = membership
            .begin(
                random_id().unwrap(),
                manifest.revision,
                membership.identity().unwrap().public().member_id.clone(),
                Change::UpdateNode {
                    target_member_id: local.member_id.clone(),
                    name: "updated".into(),
                    api_url: local.api_url.clone(),
                    priority: local.priority,
                    execution_role: None,
                },
            )
            .unwrap();
        let proposal = membership
            .propose(operation.intent.operation_id.clone(), None)
            .unwrap();
        let response = signed(
            membership,
            local,
            routes::PREPARE,
            PeerScope::Operation(operation.intent.operation_id.clone()),
            &proposal,
        )
        .await;
        if response.status == 200 {
            let receipt: PreparedReceipt = serde_json::from_slice(&response.body).unwrap();
            membership
                .record_prepare(operation.intent.operation_id, receipt)
                .unwrap();
        }
        response
    } else {
        assert_eq!(action, "cluster-demote");
        let exported = crate::cluster::peer_call::send_ordinary_with(
            membership,
            &peer_client().unwrap(),
            &local.node_id,
            routes::EXPORT_CONFIG,
            Vec::new(),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        let exported: crate::cluster::PeerApiResponse<crate::cluster::ClusterSyncConfigRequest> =
            serde_json::from_slice(&exported.body).unwrap();
        let execution = exported.data.unwrap().execution;
        signed(
            membership,
            local,
            routes::APPLY_NODE_MODE,
            PeerScope::Ordinary,
            &crate::cluster::ClusterApplyNodeModeRequest {
                precondition: crate::cluster::handoff::precondition(execution).unwrap(),
                confirmed_sources: Vec::new(),
                monitored_config: None,
                active: false,
                restart: false,
                preserve_drain: true,
                monitor_toggles: Some(crate::cluster::all_monitor_toggles_off()),
                channel_targets: None,
                expected_active_owner: Some(local.node_id.clone()),
                handoff_target_node_id: Some("restart-peer".into()),
            },
        )
        .await
    };
    write_json(
        &root.join("reply.json"),
        &json!({"status": response.status,
        "body": serde_json::from_slice::<Value>(&response.body).unwrap()}),
    );
}
