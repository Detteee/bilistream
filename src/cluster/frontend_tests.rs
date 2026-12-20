//! Regressions for the node-state contract consumed by both frontends.
use super::handoff::{ExecutionSnapshot, ExecutionStamp, ModePrecondition, ModeReceipt};
use super::*;
use crate::config::ClusterPeer;
use crate::test_support::config as test_config;
use crate::webui::api::cluster_drain_for_config;
use tests::ClusterStateGuard;

fn two_nodes() -> crate::config::Config {
    let mut cfg = test_config("local", 0);
    cfg.cluster.peers = vec![ClusterPeer {
        node_id: "peer".into(),
        name: "peer".into(),
        api_url: String::new(),
        priority: 10,
    }];
    let now = now_secs();
    let mut state = ClusterState::default();
    for (id, priority) in [("local", 0), ("peer", 10)] {
        let mut node = empty_node(id, id, "", priority, id == "local", now);
        node.last_seen = Some(now);
        node.health = ClusterHealth::healthy();
        state.nodes.insert(id.into(), node);
    }
    state.active_owner = Some("peer".into());
    *cluster_state_write() = state;
    cfg
}

#[test]
fn node_badge_follows_committed_membership_even_with_a_cached_heartbeat() {
    use crate::config::ClusterExecutionRole;

    let _guard = ClusterStateGuard::new();
    let mut cfg = two_nodes();
    let mut state = cluster_state_read().clone();
    let now = now_secs();
    let relay = build_status_from_state(&mut state, &cfg, String::new(), now);
    cfg.cluster.execution_role = ClusterExecutionRole::UploaderOnly;
    let recording = build_status_from_state(&mut state, &cfg, String::new(), now);
    assert_eq!(recording.nodes[0].role, ClusterNodeRole::Standby);
    assert_eq!(
        recording.nodes[0].execution_role,
        ClusterExecutionRole::UploaderOnly
    );
    assert_ne!(
        cluster_ui_signature(&relay),
        cluster_ui_signature(&recording)
    );

    cfg.cluster.execution_role = ClusterExecutionRole::Relay;
    cfg.cluster.uploader_only_nodes = vec!["peer".into()];
    let changed = build_status_from_state(&mut state, &cfg, String::new(), now);
    assert_eq!(changed.nodes[0].execution_role, ClusterExecutionRole::Relay);
    assert_eq!(
        changed.nodes[1].execution_role,
        ClusterExecutionRole::UploaderOnly
    );
    assert_eq!(changed.nodes[1].role, ClusterNodeRole::Standby);
}

#[test]
fn maintenance_fault_waiting_and_owner_have_distinct_roles() {
    let cfg = test_config("local", 0);
    for (draining, latched, seen, health, expected, reason) in [
        (
            false,
            false,
            Some(100),
            ClusterHealth::healthy(),
            ClusterNodeRole::Active,
            "healthy",
        ),
        (
            true,
            false,
            Some(100),
            ClusterHealth::healthy(),
            ClusterNodeRole::Draining,
            "draining",
        ),
        (
            false,
            true,
            Some(100),
            ClusterHealth::unhealthy("ffmpeg_repeated_failures", false, true),
            ClusterNodeRole::Unhealthy,
            "ffmpeg_repeated_failures",
        ),
        (
            true,
            true,
            Some(100),
            ClusterHealth::unhealthy("ffmpeg_repeated_failures", false, true),
            ClusterNodeRole::Draining,
            "ffmpeg_repeated_failures",
        ),
        (
            false,
            false,
            None,
            ClusterHealth::healthy(),
            ClusterNodeRole::Unhealthy,
            "waiting_for_heartbeat",
        ),
        (
            false,
            false,
            Some(1),
            ClusterHealth::healthy(),
            ClusterNodeRole::Unhealthy,
            "heartbeat_timeout",
        ),
        (
            true,
            false,
            Some(1),
            ClusterHealth::healthy(),
            ClusterNodeRole::Draining,
            "heartbeat_timeout",
        ),
    ] {
        let mut state = ClusterState::default();
        let mut node = empty_node("local", "local", "", 0, true, 100);
        node.last_seen = seen;
        node.draining = draining;
        node.network_unstable = latched;
        node.health = health;
        state.nodes.insert("local".into(), node);
        let status = build_status_from_state(&mut state, &cfg, String::new(), 100);
        assert_eq!(status.nodes[0].role, expected);
        assert_eq!(status.nodes[0].health.reason, reason);
    }
}

#[test]
fn dashboard_projection_separates_selected_owner_from_confirmed_readiness() {
    let now = now_secs();
    let mut selected = empty_node("ca", "CA", "", 7, false, now);
    selected.last_seen = Some(now);
    selected.health = ClusterHealth::healthy();
    selected.role = ClusterNodeRole::Active;
    selected.execution = Some(ExecutionSnapshot {
        stamp: ExecutionStamp {
            node_id: "ca".into(),
            boot_id: "boot".into(),
            epoch: 11,
            publisher_generation: 2,
            owner: Some("ca".into()),
        },
        held: false,
        receipt: None,
    });
    let mut local = empty_node("ny", "NY", "", 5, true, now);
    local.last_seen = Some(now);
    local.health = ClusterHealth::healthy();
    let status = ClusterStatus {
        enabled: true,
        local_node_id: "ny".into(),
        active_owner: Some("ca".into()),
        lease_until: Some(now + 30),
        config_version: "cfg-1".into(),
        auto_failover: true,
        public_status: Default::default(),
        nodes: vec![local, selected],
    };
    let projection = dashboard_projection(&status, LocalMonitoringState::Pending);
    assert_eq!(projection.schema_version, 1);
    assert_eq!(projection.execution_epoch, Some(11));
    assert_eq!(projection.local_execution_epoch, None);
    assert_eq!(projection.selected_owner.as_deref(), Some("ca"));
    assert_eq!(projection.confirmed_owner, None);
    assert_eq!(projection.handoff_phase, ClusterHandoffPhase::Pending);
    assert_eq!(projection.local_monitoring, LocalMonitoringState::Pending);
    let ca = projection
        .nodes
        .iter()
        .find(|node| node.node_id == "ca")
        .unwrap();
    assert!(ca.selected);
    assert!(!ca.confirmed);
    assert_eq!(ca.readiness, ClusterReadiness::Pending);
}

#[test]
fn dashboard_projection_keeps_uploader_only_and_network_states_distinct() {
    let now = now_secs();
    let mut sg = empty_node("sg", "SG", "", 0, true, now);
    sg.last_seen = Some(now);
    sg.health = ClusterHealth::healthy();
    sg.execution_role = crate::config::ClusterExecutionRole::UploaderOnly;
    let mut jp = empty_node("jp", "JP", "", 10, false, now);
    jp.last_seen = Some(now);
    jp.network_unstable = true;
    jp.health = ClusterHealth::unhealthy("network_unstable", false, true);
    let status = ClusterStatus {
        enabled: true,
        local_node_id: "sg".into(),
        active_owner: None,
        lease_until: None,
        config_version: String::new(),
        auto_failover: true,
        public_status: Default::default(),
        nodes: vec![sg, jp],
    };
    let projection = dashboard_projection(&status, LocalMonitoringState::UploaderOnly);
    assert_eq!(
        projection.local_monitoring,
        LocalMonitoringState::UploaderOnly
    );
    let sg = projection
        .nodes
        .iter()
        .find(|node| node.node_id == "sg")
        .unwrap();
    assert_eq!(sg.readiness, ClusterReadiness::Blocked);
    let jp = projection
        .nodes
        .iter()
        .find(|node| node.node_id == "jp")
        .unwrap();
    assert_eq!(jp.availability, ClusterAvailability::NetworkUnstable);
    assert_eq!(jp.readiness, ClusterReadiness::Blocked);
}

#[test]
fn disabled_cluster_projection_is_explicit_and_has_no_selected_owner() {
    let _guard = ClusterStateGuard::new();
    let mut cfg = test_config("local", 0);
    cfg.cluster.enabled = false;

    let (status, local_monitoring) = read_cluster_dashboard_for_config(&cfg);
    assert!(!status.enabled);
    assert_eq!(local_monitoring, LocalMonitoringState::Disabled);

    let projection = dashboard_projection(&status, local_monitoring);
    assert_eq!(projection.handoff_phase, ClusterHandoffPhase::Disabled);
    assert_eq!(projection.local_monitoring, LocalMonitoringState::Disabled);
    assert_eq!(projection.selected_owner, None);
    assert_eq!(projection.confirmed_owner, None);
    assert!(projection.nodes.is_empty());
}

#[test]
fn dashboard_projection_exposes_failed_restart_recovery_separately() {
    let now = now_secs();
    let mut local = empty_node("local", "Local", "", 0, true, now);
    local.last_seen = Some(now);
    local.health = ClusterHealth::healthy();
    local.execution = Some(ExecutionSnapshot {
        stamp: ExecutionStamp {
            node_id: "local".into(),
            boot_id: "boot".into(),
            epoch: 4,
            publisher_generation: 2,
            owner: Some("local".into()),
        },
        held: false,
        receipt: Some(ModeReceipt {
            precondition: ModePrecondition {
                execution: ExecutionStamp {
                    node_id: "local".into(),
                    boot_id: "boot".into(),
                    epoch: 4,
                    publisher_generation: 2,
                    owner: Some("local".into()),
                },
                request_id: "request".into(),
            },
            active: true,
            fingerprint: "request-fingerprint".into(),
            completed_epoch: 4,
            completed: true,
        }),
    });
    local.restart = Some(crate::runtime::restart::RestartStatus {
        boot_id: "boot".into(),
        state: "failed".into(),
        stream_preserved: false,
        reason: Some("exec_failed".into()),
    });
    let status = ClusterStatus {
        enabled: true,
        local_node_id: "local".into(),
        active_owner: Some("local".into()),
        lease_until: Some(now + 30),
        config_version: String::new(),
        auto_failover: true,
        public_status: Default::default(),
        nodes: vec![local],
    };
    let projection = dashboard_projection(&status, LocalMonitoringState::Allowed);
    assert_eq!(
        projection.handoff_phase,
        ClusterHandoffPhase::RecoveryRequired
    );
    assert_eq!(projection.confirmed_owner.as_deref(), Some("local"));
}

#[test]
fn stale_owner_receipt_does_not_advertise_current_readiness() {
    let mut local = empty_node("local", "Local", "", 0, true, 100);
    local.last_seen = Some(1);
    local.health = ClusterHealth::unhealthy("heartbeat_timeout", true, false);
    local.execution = Some(ExecutionSnapshot {
        stamp: ExecutionStamp {
            node_id: "local".into(),
            boot_id: "old-boot".into(),
            epoch: 12,
            publisher_generation: 6,
            owner: Some("local".into()),
        },
        held: false,
        receipt: Some(ModeReceipt {
            precondition: ModePrecondition {
                execution: ExecutionStamp {
                    node_id: "local".into(),
                    boot_id: "old-boot".into(),
                    epoch: 12,
                    publisher_generation: 6,
                    owner: Some("local".into()),
                },
                request_id: "old-request".into(),
            },
            active: true,
            fingerprint: "old-fingerprint".into(),
            completed_epoch: 12,
            completed: true,
        }),
    });
    let status = ClusterStatus {
        enabled: true,
        local_node_id: "local".into(),
        active_owner: Some("local".into()),
        lease_until: Some(130),
        config_version: String::new(),
        auto_failover: true,
        public_status: Default::default(),
        nodes: vec![local],
    };
    let projection = dashboard_projection(&status, LocalMonitoringState::NoQuorum);
    assert_eq!(projection.confirmed_owner, None);
    assert_eq!(
        projection.nodes[0].availability,
        ClusterAvailability::Offline
    );
    assert_eq!(projection.nodes[0].readiness, ClusterReadiness::Unknown);
}

#[test]
fn typed_local_gate_distinguishes_persistence_quorum_and_owner_disagreement() {
    let now = now_secs();
    let mut cfg = test_config("local", 0);
    cfg.cluster.enabled = true;
    cfg.cluster.peers = vec![
        ClusterPeer {
            node_id: "peer-a".into(),
            name: "A".into(),
            api_url: String::new(),
            priority: 1,
        },
        ClusterPeer {
            node_id: "peer-b".into(),
            name: "B".into(),
            api_url: String::new(),
            priority: 2,
        },
    ];
    let mut state = ClusterState {
        active_owner: Some("local".into()),
        ..ClusterState::default()
    };
    let mut local = empty_node("local", "Local", "", 0, true, now);
    local.last_seen = Some(now);
    local.health = ClusterHealth::healthy();
    state.nodes.insert("local".into(), local);

    assert_eq!(
        super::fencing::local_monitoring_state_from_state(&state, &cfg, now),
        LocalMonitoringState::NoQuorum,
    );

    state.handoff_persistence_required = true;
    assert_eq!(
        super::fencing::local_monitoring_state_from_state(&state, &cfg, now),
        LocalMonitoringState::Uncommitted,
    );
    state.handoff_persistence_required = false;
    state.peer_heartbeat_acks.insert("peer-a".into(), now);
    let members = [
        "local".to_string(),
        "peer-a".to_string(),
        "peer-b".to_string(),
    ]
    .into_iter()
    .collect();
    state.peer_owner_views.insert(
        "peer-a".into(),
        super::state::PeerOwnerView {
            owner: Some("peer-b".into()),
            received_at: now,
            members,
            confirmed_by_heartbeat: true,
        },
    );
    assert_eq!(
        super::fencing::local_monitoring_state_from_state(&state, &cfg, now),
        LocalMonitoringState::OwnerDisagreement,
    );
}

#[tokio::test]
async fn recovery_reply_has_fresh_health_without_waiting_for_a_heartbeat() {
    let _guard = ClusterStateGuard::new();
    let cfg = two_nodes();
    {
        let mut state = cluster_state_write();
        state.local_fault_latched = true;
        state.local_fault_reason = Some("ffmpeg_repeated_failures".into());
        state.local_failed_restarts = 3;
        state.local_failed_restart_times = vec![now_secs(); 3];
        let local = state.nodes.get_mut("local").unwrap();
        local.network_unstable = true;
        local.health = ClusterHealth::unhealthy("ffmpeg_repeated_failures", false, true);
    }
    let reply = cluster_drain_for_config(
        &cfg,
        ClusterDrainRequest {
            node_id: None,
            draining: false,
            propagate: Some(false),
        },
    )
    .await
    .unwrap();
    let reply = serde_json::to_value(reply).unwrap();
    assert_eq!(reply["success"], true);
    let local = reply["data"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|node| node["node_id"] == "local")
        .unwrap();
    assert_eq!(local["role"], "standby");
    assert_eq!(local["health"]["healthy"], true);
    assert_eq!(local["health"]["stream_degraded"], false);
    assert_eq!(local["network_unstable"], false);
    assert_eq!(cluster_state_read().local_failed_restarts, 0);
}

async fn control_server(
    reply: serde_json::Value,
) -> (
    String,
    tokio::task::JoinHandle<()>,
    std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
) {
    use axum::{routing::post, Json, Router};
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let captured = calls.clone();
    let app = Router::new().route(
        "/api/cluster/drain",
        post(move |Json(payload): Json<serde_json::Value>| {
            let reply = reply.clone();
            captured.lock().unwrap().push(payload);
            async move { Json(reply) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{address}"), task, calls)
}

#[tokio::test]
async fn remote_recovery_requires_acknowledgement_and_returns_the_merged_state() {
    let _guard = ClusterStateGuard::new();
    crate::install_crypto_provider();
    for mode in ["rejected", "missing", "wrong_identity", "accepted"] {
        let mut cfg = two_nodes();
        {
            let mut state = cluster_state_write();
            let peer = state.nodes.get_mut("peer").unwrap();
            peer.network_unstable = true;
            peer.health = ClusterHealth::unhealthy("ffmpeg_repeated_failures", false, true);
        }
        let mut accepted = compute_cluster_status(&cfg);
        accepted.local_node_id = if mode == "wrong_identity" {
            "other"
        } else {
            "peer"
        }
        .into();
        let peer = accepted
            .nodes
            .iter_mut()
            .find(|node| node.node_id == "peer")
            .unwrap();
        peer.network_unstable = false;
        peer.health = ClusterHealth::healthy();
        let envelope = serde_json::json!({
            "success": mode != "rejected",
            "message": "fixture reply",
            "data": if mode == "missing" { None } else { Some(accepted) },
        });
        let (url, server, calls) = control_server(envelope).await;
        cfg.cluster.peers[0].api_url = url;
        let reply = cluster_drain_for_config(
            &cfg,
            ClusterDrainRequest {
                node_id: Some("peer".into()),
                draining: false,
                propagate: None,
            },
        )
        .await
        .unwrap();
        server.abort();
        let reply = serde_json::to_value(reply).unwrap();
        assert_eq!(reply["success"], mode == "accepted", "{mode}");
        let peer = reply["data"]["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|node| node["node_id"] == "peer")
            .unwrap();
        assert_eq!(peer["health"]["healthy"], mode == "accepted", "{mode}");
        assert_eq!(peer["network_unstable"], mode != "accepted", "{mode}");
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0]["node_id"], "peer");
        assert_eq!(calls[0]["propagate"], false);
    }
}

#[tokio::test]
async fn implicit_local_drain_propagates_an_explicit_target_and_unknown_targets_fail() {
    let _guard = ClusterStateGuard::new();
    crate::install_crypto_provider();
    let mut cfg = two_nodes();
    let mut accepted = compute_cluster_status(&cfg);
    accepted.local_node_id = "peer".into();
    let (url, server, calls) =
        control_server(serde_json::json!({"success": true, "data": accepted})).await;
    cfg.cluster.peers[0].api_url = url;
    let reply = cluster_drain_for_config(
        &cfg,
        ClusterDrainRequest {
            node_id: None,
            draining: true,
            propagate: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(serde_json::to_value(reply).unwrap()["success"], true);
    assert_eq!(calls.lock().unwrap()[0]["node_id"], "local");
    assert!(cluster_state_read().nodes["local"].draining);
    assert!(!cluster_state_read().nodes["peer"].draining);
    let reply = cluster_drain_for_config(
        &cfg,
        ClusterDrainRequest {
            node_id: Some("unconfigured".into()),
            draining: false,
            propagate: None,
        },
    )
    .await;
    assert!(matches!(reply, Err(axum::http::StatusCode::BAD_REQUEST)));
    assert_eq!(calls.lock().unwrap().len(), 1);
    server.abort();
}
