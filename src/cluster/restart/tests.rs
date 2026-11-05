use super::super::state::PeerOwnerView;
use super::*;
use crate::config::ClusterPeer;
use crate::test_support::config;
use std::collections::HashSet;

fn stream() -> ClusterStreamIdentity {
    ClusterStreamIdentity {
        platform: "YT".into(),
        channel_name: "fixture".into(),
        channel_id: "source".into(),
        stream_id: Some("episode".into()),
        title: None,
    }
}

fn fixture(peers: &[&str], timeout: u64) -> (Config, ClusterState, Instant) {
    let mut cfg = config("local", 0);
    cfg.cluster.failover_timeout_secs = timeout;
    cfg.cluster.peers = peers
        .iter()
        .map(|id| ClusterPeer {
            node_id: (*id).into(),
            name: (*id).into(),
            api_url: format!("http://{id}"),
            priority: 0,
        })
        .collect();
    let now = Instant::now();
    let mut state = ClusterState {
        active_owner: Some("local".into()),
        local_stream: Some(stream()),
        execution_fencing_active: true,
        ..Default::default()
    };
    for peer in peers {
        observe(&mut state, &cfg, peer, now, 100);
    }
    (cfg, state, now)
}

fn observe(state: &mut ClusterState, cfg: &Config, peer: &str, at: Instant, wall: u64) {
    state.peer_heartbeat_acks.insert(peer.into(), wall);
    state.peer_heartbeat_observed.insert(peer.into(), at);
    state.peer_owner_views.insert(
        peer.into(),
        PeerOwnerView {
            owner: Some("local".into()),
            received_at: wall,
            members: members(cfg).into_iter().collect::<HashSet<_>>(),
            confirmed_by_heartbeat: true,
        },
    );
}

fn grant(cfg: &Config) -> Grant {
    Grant {
        version: VERSION,
        session: 7,
        deadline_monotonic_ns: 20_000_000_000,
        captured_monotonic_ns: 10_000_000_000,
        boot_id: "fixture".into(),
        node_id: cfg.cluster.node_id.clone(),
        clustered: cfg.cluster.enabled,
        members: members(cfg),
        membership: MembershipStamp {
            revisions: [None; 3],
            cluster: None,
            member_id: None,
        },
        stream: stream(),
        failures: FailureWindows::capture(
            &ClusterState::default(),
            now_secs(),
            cfg.cluster.thresholds.external_api_failure_window_secs,
        )
        .unwrap(),
    }
}

#[test]
fn deadline_spends_old_monotonic_evidence_without_wall_clock_extension() {
    let (cfg, mut state, now) = fixture(&["peer"], 15);
    observe(&mut state, &cfg, "peer", now - Duration::from_secs(12), 100);
    assert_eq!(
        residual_validity(&state, &cfg, now, 100),
        Some(Duration::from_secs(3))
    );
    assert_eq!(
        residual_validity(&state, &cfg, now + Duration::from_secs(3), 100),
        None
    );
    // Fresh wall timestamps alone cannot replace a cleared monotonic observation.
    state.peer_heartbeat_observed.clear();
    assert_eq!(residual_validity(&state, &cfg, now, 100), None);
}

#[test]
fn quorum_deadline_uses_required_votes_and_owner_expiry() {
    let (cfg, mut state, now) = fixture(&["b", "c", "d", "e"], 15);
    observe(&mut state, &cfg, "b", now - Duration::from_secs(1), 99);
    observe(&mut state, &cfg, "c", now - Duration::from_secs(5), 95);
    observe(&mut state, &cfg, "d", now - Duration::from_secs(13), 87);
    observe(&mut state, &cfg, "e", now - Duration::from_secs(14), 86);
    assert_eq!(
        residual_validity(&state, &cfg, now, 100),
        Some(Duration::from_secs(10))
    );
    state
        .peer_owner_views
        .get_mut("c")
        .unwrap()
        .confirmed_by_heartbeat = false;
    assert_eq!(
        residual_validity(&state, &cfg, now, 100),
        Some(Duration::from_secs(2))
    );
    state.peer_owner_views.get_mut("d").unwrap().owner = Some("d".into());
    assert_eq!(residual_validity(&state, &cfg, now, 100), None);
}

#[test]
fn small_and_excessive_timeouts_never_gain_restart_time() {
    let (cfg, state, now) = fixture(&["peer"], 1);
    assert_eq!(
        residual_validity(&state, &cfg, now, 100),
        Some(Duration::from_secs(1))
    );
    assert_eq!(
        residual_validity(&state, &cfg, now + Duration::from_secs(1), 100),
        None
    );
    let (cfg, state, now) = fixture(&["peer"], u64::MAX);
    assert_eq!(residual_validity(&state, &cfg, now, 100), Some(MAX_RESTART));
    assert_eq!(
        residual_validity(&state, &cfg, now + Duration::from_secs(121), 100),
        None
    );
}

#[test]
fn future_owner_or_heartbeat_and_changed_membership_do_not_grant_time() {
    let (cfg, mut state, now) = fixture(&["peer"], 15);
    state.peer_owner_views.get_mut("peer").unwrap().received_at = 101;
    assert_eq!(residual_validity(&state, &cfg, now, 100), None);
    observe(&mut state, &cfg, "peer", now + Duration::from_secs(1), 100);
    assert_eq!(residual_validity(&state, &cfg, now, 100), None);
    observe(&mut state, &cfg, "peer", now, 100);
    state
        .peer_owner_views
        .get_mut("peer")
        .unwrap()
        .members
        .insert("other".into());
    assert_eq!(residual_validity(&state, &cfg, now, 100), None);
}

#[test]
fn standalone_and_single_member_are_finite_and_respect_holds() {
    let (mut cfg, mut state, now) = fixture(&[], 15);
    assert_eq!(residual_validity(&state, &cfg, now, 100), Some(MAX_RESTART));
    cfg.cluster.enabled = false;
    assert_eq!(residual_validity(&state, &cfg, now, 100), Some(MAX_RESTART));
    state.local_execution_held = true;
    assert_eq!(residual_validity(&state, &cfg, now, 100), None);
}

#[test]
fn continuation_is_one_session_not_permission_to_start_or_extend() {
    let (cfg, _, _) = fixture(&["peer"], 15);
    let grant = grant(&cfg);
    let mut state = ClusterState {
        local_stream: Some(stream()),
        ..Default::default()
    };
    assert!(continuation_state_safe(
        &state,
        &cfg,
        &grant,
        11_000_000_000
    ));
    assert!(state_monitoring_block_reason(&state, &cfg, 100).is_some());
    assert!(!continuation_state_safe(
        &state,
        &cfg,
        &grant,
        20_000_000_000
    ));
    assert!(!valid_shape(&grant, &cfg, 8, 11_000_000_000));
    state.local_execution_held = true;
    assert!(!continuation_state_safe(
        &state,
        &cfg,
        &grant,
        11_000_000_000
    ));
    state.local_execution_held = false;
    state.active_owner = Some("peer".into());
    assert!(!continuation_state_safe(
        &state,
        &cfg,
        &grant,
        11_000_000_000
    ));
    state.active_owner = None;
    state.local_stream.as_mut().unwrap().stream_id = Some("new-episode".into());
    assert!(!continuation_state_safe(
        &state,
        &cfg,
        &grant,
        11_000_000_000
    ));
}

#[test]
fn control_reply_disagreement_revokes_before_fresh_heartbeat() {
    let (cfg, _, now) = fixture(&["peer"], 15);
    let grant = grant(&cfg);
    let mut state = ClusterState {
        local_stream: Some(stream()),
        ..Default::default()
    };
    observe(&mut state, &cfg, "peer", now, 100);
    let view = state.peer_owner_views.get_mut("peer").unwrap();
    view.owner = Some("peer".into());
    view.confirmed_by_heartbeat = false;
    assert!(!continuation_state_safe(
        &state,
        &cfg,
        &grant,
        11_000_000_000
    ));
}

#[test]
fn explicit_source_stop_clears_continuation_without_reopening_capsule() {
    let _guard = super::super::tests::ClusterStateGuard::new();
    let cfg = config("local", 0);
    *cluster_state_write() = ClusterState {
        local_stream: Some(stream()),
        restart_imported: true,
        restart_continuation: Some(Continuation {
            grant: grant(&cfg),
            stop_generation: 0,
            revoked: false,
        }),
        ..Default::default()
    };
    assert!(super::super::fencing::local_monitoring_block_reason(&cfg).is_some());
    super::super::fencing::clear_local_stream();
    let state = cluster_state_read();
    assert!(state.restart_continuation.is_none());
    assert!(state.local_stream.is_none());
    assert!(state.restart_imported);
}

struct Directory(std::path::PathBuf);
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn isolated_store() -> (Directory, std::sync::Arc<Store>) {
    let path = std::env::temp_dir().join(format!(
        "bilistream-restart-cluster-{}-{}",
        std::process::id(),
        super::super::peer_auth::random_id().unwrap()
    ));
    let store = Store::open(path.join("data"), path.join("key")).unwrap();
    (Directory(path), store)
}

fn current_grant(store: &Store, cfg: &Config) -> Grant {
    let mut result = grant(cfg);
    result.boot_id = boot_id().unwrap();
    result.captured_monotonic_ns = monotonic_ns().unwrap();
    result.deadline_monotonic_ns = result.captured_monotonic_ns + 10_000_000_000;
    result.membership = membership_stamp(store, cfg).unwrap();
    result
}

#[test]
fn install_registers_truthful_stream_without_restoring_owner_or_votes_and_refuses_replay() {
    let _state = super::super::tests::ClusterStateGuard::new();
    *cluster_state_write() = ClusterState::default();
    let (_dir, store) = isolated_store();
    let mut cfg = config("local", 0);
    cfg.cluster.enabled = false;
    let grant = current_grant(&store, &cfg);
    install_with(&store, &cfg, &grant, grant.session).unwrap();
    {
        let state = cluster_state_read();
        assert_eq!(state.local_stream.as_ref(), Some(&stream()));
        assert!(state.active_owner.is_none());
        assert!(state.peer_heartbeat_acks.is_empty());
        assert!(state.peer_heartbeat_observed.is_empty());
        assert!(state.peer_owner_views.is_empty());
    }
    assert!(super::super::fencing::local_monitoring_block_reason(&cfg).is_some());
    assert!(!super::super::fencing::local_may_push(&cfg, None));
    let mut clustered = cfg.clone();
    clustered.cluster.enabled = true;
    assert!(!super::super::fencing::local_may_push(&clustered, None));
    assert_eq!(cluster_state_read().local_stream.as_ref(), Some(&stream()));
    assert!(install_with(&store, &cfg, &grant, grant.session).is_err());
    cancel(grant.session);
    assert!(install_with(&store, &cfg, &grant, grant.session).is_err());
}

#[test]
fn committed_membership_hold_invalidates_import_even_when_cluster_disabled() {
    let _state = super::super::tests::ClusterStateGuard::new();
    *cluster_state_write() = ClusterState::default();
    let (_dir, store) = isolated_store();
    let mut cfg = config("local", 0);
    cfg.cluster.enabled = false;
    let grant = current_grant(&store, &cfg);
    let held = LocalState {
        hold: Some("maintenance".into()),
        ..Default::default()
    };
    store
        .transaction(move |tx| tx.write(LOCAL_RECORD, serde_json::to_value(held).unwrap()))
        .unwrap();
    assert!(!membership_unchanged(&store, &grant));
    assert!(install_with(&store, &cfg, &grant, grant.session).is_err());
    assert!(cluster_state_read().restart_continuation.is_none());
    // Removing the hold does not make the old committed-revision snapshot valid.
    store
        .transaction(|tx| {
            tx.write(
                LOCAL_RECORD,
                serde_json::to_value(LocalState::default()).unwrap(),
            )
        })
        .unwrap();
    assert!(install_with(&store, &cfg, &grant, grant.session).is_err());
}

#[test]
fn imported_deadline_and_boot_are_exact_not_relative_ttls() {
    let _state = super::super::tests::ClusterStateGuard::new();
    *cluster_state_write() = ClusterState::default();
    let (_dir, store) = isolated_store();
    let mut cfg = config("local", 0);
    cfg.cluster.enabled = false;
    let mut grant = current_grant(&store, &cfg);
    grant.deadline_monotonic_ns = grant.captured_monotonic_ns;
    assert!(install_with(&store, &cfg, &grant, grant.session).is_err());
    grant.deadline_monotonic_ns = grant.captured_monotonic_ns + 31_000_000_000;
    assert!(install_with(&store, &cfg, &grant, grant.session).is_err());
    grant.deadline_monotonic_ns = grant.captured_monotonic_ns + 10_000_000_000;
    grant.boot_id = "another boot".into();
    assert!(install_with(&store, &cfg, &grant, grant.session).is_err());
    assert!(!cluster_state_read().restart_imported);
}

#[test]
fn final_exec_check_keeps_original_deadline_and_rejects_changed_membership_or_control() {
    let _state = super::super::tests::ClusterStateGuard::new();
    *cluster_state_write() = ClusterState::default();
    let (_dir, store) = isolated_store();
    let mut cfg = config("local", 0);
    cfg.cluster.enabled = false;
    let grant = current_grant(&store, &cfg);
    let original_deadline = grant.deadline_monotonic_ns;
    revalidate_with(&store, &cfg, &grant, grant.session).unwrap();
    assert_eq!(grant.deadline_monotonic_ns, original_deadline);
    assert!(revalidate_with(&store, &cfg, &grant, grant.session + 1).is_err());
    cluster_state_write().local_draining = true;
    assert!(revalidate_with(&store, &cfg, &grant, grant.session).is_err());
    cluster_state_write().local_draining = false;
    store
        .transaction(|tx| {
            tx.write(
                LOCAL_RECORD,
                serde_json::to_value(LocalState::default()).unwrap(),
            )
        })
        .unwrap();
    assert!(revalidate_with(&store, &cfg, &grant, grant.session).is_err());
    assert_eq!(grant.deadline_monotonic_ns, original_deadline);
}

#[test]
fn clock_changes_do_not_erase_contrary_owner_observations() {
    let (cfg, mut state, now) = fixture(&["peer"], 15);
    let grant = grant(&cfg);
    for received_at in [0, u64::MAX] {
        observe(&mut state, &cfg, "peer", now, received_at);
        state.peer_owner_views.get_mut("peer").unwrap().owner = Some("peer".into());
        assert!(!continuation_state_safe(
            &state,
            &cfg,
            &grant,
            11_000_000_000
        ));
    }
}

#[test]
fn continuation_restores_near_threshold_failure_windows_without_renewing_them() {
    let _state = super::super::tests::ClusterStateGuard::new();
    *cluster_state_write() = ClusterState::default();
    let (_dir, store) = isolated_store();
    let mut cfg = config("local", 0);
    cfg.cluster.enabled = false;
    let mut grant = current_grant(&store, &cfg);
    let now = now_secs();
    let restarts =
        vec![now - 1; cfg.cluster.thresholds.max_failed_restarts.saturating_sub(1) as usize];
    let external = vec![
        now - 1;
        cfg.cluster
            .thresholds
            .max_external_api_failures
            .saturating_sub(1) as usize
    ];
    grant.failures = FailureWindows::capture(
        &ClusterState {
            local_failed_restart_times: restarts.clone(),
            local_external_api_failure_times: external.clone(),
            ..Default::default()
        },
        now,
        cfg.cluster.thresholds.external_api_failure_window_secs,
    )
    .unwrap();
    install_with(&store, &cfg, &grant, grant.session).unwrap();
    {
        let state = cluster_state_read();
        assert_eq!(state.local_failed_restart_times, restarts);
        assert_eq!(state.local_external_api_failure_times, external);
        assert_eq!(
            state.local_failed_restarts + 1,
            cfg.cluster.thresholds.max_failed_restarts
        );
        assert_eq!(
            state.local_external_api_failures + 1,
            cfg.cluster.thresholds.max_external_api_failures
        );
        assert!(state.peer_heartbeat_observed.is_empty());
    }
    crate::cluster::record_stream_exit(false);
    crate::cluster::record_external_api_result(false);
    let state = cluster_state_read();
    assert_eq!(
        state.local_failed_restarts,
        cfg.cluster.thresholds.max_failed_restarts
    );
    assert_eq!(
        state.local_external_api_failures,
        cfg.cluster.thresholds.max_external_api_failures
    );
}
