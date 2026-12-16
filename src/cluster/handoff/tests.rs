use super::*;
use crate::cluster::tests::ClusterStateGuard;
use crate::test_support::config;

fn request(state: &ClusterState, cfg: &Config, active: bool) -> ClusterApplyNodeModeRequest {
    ClusterApplyNodeModeRequest {
        precondition: precondition(execution_stamp(state, &cfg.cluster.node_id)).unwrap(),
        confirmed_sources: if active {
            vec!["jp".into()]
        } else {
            Vec::new()
        },
        monitored_config: None,
        active,
        restart: false,
        preserve_drain: true,
        monitor_toggles: Some(all_monitor_toggles_off()),
        channel_targets: None,
        expected_active_owner: Some("jp".into()),
        handoff_target_node_id: Some("ca".into()),
    }
}

#[test]
fn stopped_source_can_confirm_its_execution_while_voting_for_a_third_node() {
    let cfg = config("jp", 100);
    let state = ClusterState {
        active_owner: Some("ny".into()),
        local_fault_latched: true,
        execution_epoch: 7,
        ..Default::default()
    };
    let payload = request(&state, &cfg, false);
    assert_eq!(validate_request(&state, &cfg, &payload), Ok(false));
}

#[test]
fn uploader_only_member_rejects_direct_promotion_requests() {
    let mut cfg = config("sg", 0);
    cfg.cluster.execution_role = crate::config::ClusterExecutionRole::UploaderOnly;
    let state = ClusterState::default();
    let payload = request(&state, &cfg, true);

    assert_eq!(
        validate_request(&state, &cfg, &payload).unwrap_err(),
        "本节点仅用于录像投稿，不能启用转播"
    );
}

#[test]
fn previous_execution_or_boot_cannot_demote_a_new_execution() {
    let cfg = config("jp", 100);
    let mut state = ClusterState::default();
    let mut payload = request(&state, &cfg, false);
    state.execution_epoch += 1;
    assert!(validate_request(&state, &cfg, &payload).is_err());
    payload.precondition.execution.epoch = state.execution_epoch;
    payload.precondition.execution.boot_id = "previous-process".into();
    assert!(validate_request(&state, &cfg, &payload).is_err());
    payload.precondition.execution = execution_stamp(&state, "ny");
    assert!(validate_request(&state, &cfg, &payload).is_err());
    payload.precondition.execution = execution_stamp(&state, "jp");
    state.publisher_generation += 1;
    assert!(validate_request(&state, &cfg, &payload).is_err());
}

#[test]
fn lost_response_reuses_the_same_operation_until_a_new_execution_replaces_it() {
    let cfg = config("jp", 100);
    let mut state = ClusterState::default();
    let payload = request(&state, &cfg, false);
    state.local_execution_held = true;
    state.execution_epoch += 1;
    let receipt = ModeReceipt {
        precondition: payload.precondition.clone(),
        active: false,
        fingerprint: fingerprint(&payload).unwrap(),
        completed_epoch: state.execution_epoch,
        completed: false,
    };
    state.node_mode_receipt = Some(receipt.clone());
    assert_eq!(validate_request(&state, &cfg, &payload), Ok(false));
    assert_eq!(
        select_precondition(
            Some(&payload.precondition),
            execution_stamp(&state, "jp"),
            Some(&receipt)
        )
        .unwrap(),
        payload.precondition
    );
    state.execution_epoch += 1;
    state.node_mode_receipt = None;
    let replacement = select_precondition(
        Some(&payload.precondition),
        execution_stamp(&state, "jp"),
        None,
    )
    .unwrap();
    assert_ne!(replacement, payload.precondition);
}

#[test]
fn uncertain_stop_retry_is_idempotent_but_not_after_reactivation() {
    let cfg = config("jp", 100);
    let mut state = ClusterState::default();
    let payload = request(&state, &cfg, false);
    state.execution_epoch += 1;
    state.local_execution_held = true;
    state.node_mode_receipt = Some(ModeReceipt {
        precondition: payload.precondition.clone(),
        active: false,
        fingerprint: fingerprint(&payload).unwrap(),
        completed_epoch: state.execution_epoch,
        completed: true,
    });
    state.set_active_owner(Some("ny".into()));
    assert_eq!(validate_request(&state, &cfg, &payload), Ok(true));
    let mut changed = payload.clone();
    changed.restart = true;
    assert!(validate_request(&state, &cfg, &changed).is_err());
    state.local_execution_held = false;
    state.set_active_owner(Some("jp".into()));
    assert!(validate_request(&state, &cfg, &payload).is_err());
}

#[tokio::test]
async fn idle_restart_restores_all_obligations_without_restoring_peer_votes() {
    let directory = std::env::temp_dir().join(format!(
        "bilistream-handoff-{}",
        crate::cluster::peer_auth::random_id().unwrap()
    ));
    let store = Store::open(directory.join("data"), directory.join("key")).unwrap();
    let cfg = config("ca", 50);
    let state = ClusterState {
        active_owner: Some("ca".into()),
        pending_handoffs: vec!["jp".into(), "ny".into()],
        local_execution_held: true,
        unconfirmed_demotions: vec!["jp".into()],
        last_known_active_node: Some("jp".into()),
        last_known_active_revision: Some(42),
        last_known_active_toggles: Some(monitor_toggle_state_from_config(&cfg)),
        ..Default::default()
    };
    save(Arc::clone(&store), Recovery::capture(&state, "ca"))
        .await
        .unwrap();
    drop(store);
    let reopened = Store::open(directory.join("data"), directory.join("key")).unwrap();
    let mut restarted = ClusterState::default();
    restore(&reopened, &mut restarted, &cfg).unwrap();
    assert_eq!(restarted.pending_handoffs, ["jp", "ny"]);
    assert!(restarted.local_execution_held);
    assert_eq!(
        restarted.unconfirmed_demotions.first().map(String::as_str),
        Some("jp")
    );
    assert_eq!(restarted.active_owner.as_deref(), Some("ca"));
    assert_eq!(restarted.last_known_active_node.as_deref(), Some("jp"));
    assert_eq!(restarted.last_known_active_revision, Some(42));
    assert_eq!(monitor_source(&restarted, "ca"), Some("jp"));
    assert_eq!(
        restarted.last_known_active_toggles,
        state.last_known_active_toggles
    );
    assert!(restarted.peer_heartbeat_acks.is_empty());
    assert!(restarted.peer_owner_views.is_empty());
    assert!(crate::cluster::state_monitoring_block_reason(&restarted, &cfg, 100).is_some());
    drop(reopened);
    std::fs::remove_dir_all(directory).unwrap();
}

#[test]
fn unsaved_release_does_not_open_the_execution_gate() {
    let cfg = config("ca", 50);
    let mut state = ClusterState {
        active_owner: Some("ca".into()),
        local_execution_held: true,
        ..Default::default()
    };
    state.handoff_checkpoint = Some(Recovery::capture(&state, "ca"));
    state.local_execution_held = false;
    assert!(!checkpoint_current(&state, &cfg));
    assert!(crate::cluster::state_monitoring_block_reason(&state, &cfg, 100).is_some());
}

#[test]
fn newly_selected_standby_cannot_replace_the_last_confirmed_monitor_plan() {
    let mut cfg = config("ny", 0);
    peers(&mut cfg, &["jp", "ca"]);
    let toggles = MonitorToggleState {
        enable_danmaku_command: true,
        enable_youtube_monitor: true,
        enable_twitch_monitor: true,
        youtube_enable_monitor: true,
        twitch_enable_monitor: true,
        priority_channel_enabled: true,
        priority_channel_auto_restart: true,
        niconico_enable_monitor: true,
    };
    let targets = channel_target_state_from_config(&cfg);
    let mut state = ClusterState {
        active_owner: Some("ca".into()),
        forced_owner: Some("ny".into()),
        pending_handoffs: vec!["jp".into()],
        last_known_active_node: Some("ca".into()),
        last_known_active_toggles: Some(toggles.clone()),
        last_known_active_channel_targets: Some(targets.clone()),
        ..Default::default()
    };
    let now = crate::cluster::now_secs();
    let mut local = crate::cluster::empty_node("ny", "ny", "", 0, true, now);
    local.last_seen = Some(now);
    local.health = ClusterHealth::healthy();
    let execution = ExecutionStamp {
        node_id: "ny".into(),
        boot_id: "synthetic-boot".into(),
        epoch: 3,
        publisher_generation: 0,
        owner: Some("ny".into()),
    };
    local.execution = Some(ExecutionSnapshot {
        stamp: execution.clone(),
        held: true,
        receipt: Some(ModeReceipt {
            precondition: precondition(execution).unwrap(),
            active: false,
            fingerprint: "synthetic-demotion".into(),
            completed_epoch: 3,
            completed: true,
        }),
    });
    state.nodes.insert("ny".into(), local);
    crate::cluster::build_status_from_state(&mut state, &cfg, String::new(), now);
    assert_eq!(state.active_owner.as_deref(), Some("ny"));
    assert_eq!(state.pending_handoffs, ["jp", "ca"]);
    assert_eq!(monitor_source(&state, "ny"), Some("ca"));
    assert_eq!(state.last_known_active_toggles, Some(toggles.clone()));
    assert_eq!(state.last_known_active_channel_targets, Some(targets));
    let candidate = state
        .nodes
        .get_mut("ny")
        .unwrap()
        .execution
        .as_mut()
        .unwrap();
    candidate.receipt.as_mut().unwrap().active = true;
    candidate.receipt.as_mut().unwrap().completed = false;
    crate::cluster::cache_current_owner_monitor_state(&mut state);
    assert_eq!(state.last_known_active_toggles, Some(toggles));
    assert_eq!(monitor_source(&state, "ny"), Some("ca"));
}

#[test]
fn retired_owner_cannot_overwrite_cached_monitor_plan() {
    let _guard = crate::cluster::tests::ClusterStateGuard::new();
    let cfg = config("ca", 50);
    let toggles = monitor_toggle_state_from_config(&cfg);
    *cluster_state_write() = ClusterState {
        active_owner: Some("ca".into()),
        last_known_active_node: Some("ca".into()),
        last_known_active_toggles: Some(toggles.clone()),
        ..Default::default()
    };
    assert!(!crate::cluster::cache_active_monitor_state_from_peer(
        "jp",
        None,
        all_monitor_toggles_off(),
        None,
    ));
    assert_eq!(
        cluster_state_read().last_known_active_toggles,
        Some(toggles)
    );
    assert_eq!(
        cluster_state_read().last_known_active_node.as_deref(),
        Some("ca")
    );
}

#[test]
fn reordered_monitor_updates_cannot_undo_an_operator_change() {
    let _guard = ClusterStateGuard::new();
    let cfg = config("source", 100);
    cluster_state_write().active_owner = Some("source".into());
    assert!(crate::cluster::cache_active_monitor_state_from_peer(
        "source",
        Some(40),
        all_monitor_toggles_off(),
        None,
    ));
    let toggles = MonitorToggleState {
        enable_danmaku_command: true,
        enable_youtube_monitor: true,
        enable_twitch_monitor: true,
        youtube_enable_monitor: true,
        twitch_enable_monitor: true,
        priority_channel_enabled: true,
        priority_channel_auto_restart: true,
        niconico_enable_monitor: true,
    };
    assert!(crate::cluster::cache_active_monitor_state_from_peer(
        "source",
        Some(41),
        toggles.clone(),
        Some(channel_target_state_from_config(&cfg)),
    ));
    for revision in [Some(40), None] {
        assert!(!crate::cluster::cache_active_monitor_state_from_peer(
            "source",
            revision,
            all_monitor_toggles_off(),
            None,
        ));
        assert_eq!(
            cluster_state_read().last_known_active_toggles,
            Some(toggles.clone())
        );
    }
    assert!(crate::cluster::cache_active_monitor_state_from_peer(
        "source",
        Some(42),
        all_monitor_toggles_off(),
        Some(ChannelTargetState::default()),
    ));
    let before = crate::cluster::disabled_cluster_status(&cfg, String::new());
    let synced = crate::cluster::monitored_config_from_config(&cfg);
    let target_cfg = config("target", 50);
    assert_eq!(
        crate::cluster::resolve_source_monitor_plan(&target_cfg, &before, "source", &synced, false),
        Some((all_monitor_toggles_off(), ChannelTargetState::default()))
    );
}

#[test]
fn current_deployment_checkpoint_without_provenance_remains_readable() {
    let cfg = config("target", 50);
    let state = ClusterState {
        active_owner: Some("source".into()),
        pending_handoffs: vec!["source".into()],
        last_known_active_toggles: Some(monitor_toggle_state_from_config(&cfg)),
        ..Default::default()
    };
    let mut saved = serde_json::to_value(Recovery::capture(&state, "target")).unwrap();
    saved.as_object_mut().unwrap().remove("monitor_source");
    saved.as_object_mut().unwrap().remove("monitor_revision");
    let restored: Recovery = serde_json::from_value(saved).unwrap();
    assert_eq!(restored.toggles, state.last_known_active_toggles);
    assert_eq!(restored.pending, ["source"]);
    assert_eq!(restored.monitor_source, None);
    assert_eq!(restored.monitor_revision, None);
}

#[test]
fn cold_start_distinguishes_demotion_from_an_intentionally_idle_owner() {
    let mut cfg = config("target", 50);
    let enabled = monitor_toggle_state_from_config(&cfg);
    let targets = channel_target_state_from_config(&cfg);
    apply_monitor_toggle_state_to_config(&mut cfg, &all_monitor_toggles_off());
    let mut state = ClusterState::default();
    assert!(startup_monitor_plan(&state, &cfg).is_none());
    state.active_owner = Some("target".into());
    state.last_known_active_node = Some("target".into());
    state.last_known_active_toggles = Some(enabled.clone());
    state.last_known_active_channel_targets = Some(targets.clone());
    state.node_mode_receipt = Some(ModeReceipt {
        precondition: precondition(execution_stamp(&state, "target")).unwrap(),
        active: false,
        fingerprint: "synthetic-demotion".into(),
        completed_epoch: 0,
        completed: true,
    });
    assert_eq!(
        startup_monitor_plan(&state, &cfg),
        Some((enabled, targets.clone()))
    );
    state.node_mode_receipt.as_mut().unwrap().active = true;
    assert_eq!(
        startup_monitor_plan(&state, &cfg),
        Some((all_monitor_toggles_off(), targets))
    );
    state.last_known_active_node = Some("other".into());
    assert!(startup_monitor_plan(&state, &cfg).is_none());
}

#[test]
fn candidate_changes_preserve_the_original_unconfirmed_source() {
    let _guard = ClusterStateGuard::new();
    let cfg = config("ca", 50);
    let mut state = ClusterState {
        active_owner: Some("ny".into()),
        pending_handoffs: vec!["jp".into()],
        ..Default::default()
    };
    let mut local = crate::cluster::empty_node("ca", "CA", "", 50, true, 100);
    local.health = ClusterHealth::healthy();
    state.nodes.insert("ca".into(), local);
    crate::cluster::build_status_from_state(&mut state, &cfg, String::new(), 100);
    assert_eq!(state.pending_handoffs, ["jp", "ny"]);
}

#[test]
fn a_faulted_source_cannot_redirect_healthy_nodes_to_its_third_party_vote() {
    let mut cfg = config("ca", 50);
    peers(&mut cfg, &["jp", "ny"]);
    let now = crate::cluster::now_secs();
    let mut state = ClusterState {
        active_owner: Some("jp".into()),
        ..Default::default()
    };
    for (name, priority) in [("jp", 100), ("ca", 50), ("ny", 0)] {
        let mut node = crate::cluster::empty_node(name, name, "", priority, name == "ca", now);
        node.last_seen = Some(now);
        node.health = ClusterHealth::healthy();
        if name == "jp" {
            node.network_unstable = true;
        }
        state.nodes.insert(name.into(), node);
    }
    state
        .peer_owner_views
        .insert("jp".into(), owner_view("ny", now));
    state
        .peer_owner_views
        .insert("ny".into(), owner_view("ny", now));
    assert_eq!(
        crate::cluster::choose_owner(&state, &cfg, now).as_deref(),
        Some("ca")
    );
}

#[test]
fn unconfirmed_startup_candidate_does_not_discard_the_enabled_recovery_configuration() {
    let mut cfg = config("jp", 100);
    peers(&mut cfg, &["ca", "ny"]);
    let now = crate::cluster::now_secs();
    let mut state = ClusterState {
        forced_owner: Some("ca".into()),
        prepared_handoff: Some(Prepared {
            source: "ca".into(),
            target: "jp".into(),
            monitored_config: serde_json::to_value(crate::cluster::monitored_config_from_config(
                &cfg,
            ))
            .unwrap(),
            toggles: monitor_toggle_state_from_config(&cfg),
            targets: channel_target_state_from_config(&cfg),
            source_mode: None,
            source_preserve_drain: true,
            target_mode: None,
            confirmed_sources: vec!["ca".into(), "ny".into()],
        }),
        ..Default::default()
    };
    for name in ["jp", "ca", "ny"] {
        let mut node = crate::cluster::empty_node(name, name, "", 0, name == "jp", now);
        node.last_seen = Some(now);
        node.health = ClusterHealth::healthy();
        state.nodes.insert(name.into(), node);
    }
    crate::cluster::build_status_from_state(&mut state, &cfg, String::new(), now);
    assert_eq!(state.active_owner.as_deref(), Some("ca"));
    assert!(
        state
            .prepared_handoff
            .as_ref()
            .unwrap()
            .toggles
            .youtube_enable_monitor
    );
    let active = state.nodes.get_mut("ca").unwrap();
    active.ffmpeg_running = true;
    active.execution = Some(ExecutionSnapshot {
        stamp: ExecutionStamp {
            node_id: "ca".into(),
            boot_id: "synthetic-boot".into(),
            epoch: 1,
            publisher_generation: 1,
            owner: Some("ca".into()),
        },
        held: false,
        receipt: None,
    });
    let prepared = state.prepared_handoff.as_mut().unwrap();
    prepared.source_mode =
        Some(precondition(execution_stamp(&ClusterState::default(), "ca")).unwrap());
    crate::cluster::build_status_from_state(&mut state, &cfg, String::new(), now);
    assert!(state.prepared_handoff.is_some());
    let prepared = state.prepared_handoff.as_mut().unwrap();
    prepared.source = "previous".into();
    prepared.source_mode =
        Some(precondition(execution_stamp(&ClusterState::default(), "previous")).unwrap());
    crate::cluster::build_status_from_state(&mut state, &cfg, String::new(), now);
    assert!(state.prepared_handoff.is_none());
}

fn peers(cfg: &mut Config, names: &[&str]) {
    cfg.cluster.peers = names
        .iter()
        .map(|name| crate::config::ClusterPeer {
            node_id: (*name).into(),
            name: (*name).into(),
            api_url: format!("http://{name}"),
            priority: 0,
        })
        .collect();
}

fn owner_view(owner: &str, now: u64) -> crate::cluster::PeerOwnerView {
    crate::cluster::PeerOwnerView {
        owner: Some(owner.into()),
        received_at: now,
        members: ["jp", "ca", "ny"].into_iter().map(str::to_owned).collect(),
        confirmed_by_heartbeat: true,
    }
}

#[test]
fn only_confirmed_stop_removes_a_dissenting_vote_and_it_never_supplies_a_quorum() {
    let _guard = ClusterStateGuard::new();
    let mut cfg = config("ca", 50);
    peers(&mut cfg, &["jp", "ny"]);
    let now = crate::cluster::now_secs();
    let mut state = ClusterState {
        active_owner: Some("ca".into()),
        ..Default::default()
    };
    state.peer_heartbeat_acks.insert("ny".into(), now);
    state
        .peer_owner_views
        .insert("ny".into(), owner_view("ca", now));
    state
        .peer_owner_views
        .insert("jp".into(), owner_view("ny", now));
    *cluster_state_write() = state;
    assert!(!crate::cluster::local_monitoring_allowed(&cfg));
    let mut node = crate::cluster::empty_node("jp", "JP", "", 0, false, now);
    node.execution = Some(ExecutionSnapshot {
        stamp: execution_stamp(&ClusterState::default(), "jp"),
        held: true,
        receipt: None,
    });
    assert!(crate::cluster::record_heartbeat(&cfg, node.clone()));
    assert!(!crate::cluster::local_monitoring_allowed(&cfg));
    let payload = request(&ClusterState::default(), &config("jp", 100), false);
    node.execution.as_mut().unwrap().receipt = Some(ModeReceipt {
        precondition: payload.precondition.clone(),
        active: false,
        fingerprint: fingerprint(&payload).unwrap(),
        completed_epoch: 1,
        completed: true,
    });
    assert!(crate::cluster::record_heartbeat(&cfg, node.clone()));
    assert!(crate::cluster::local_monitoring_allowed(&cfg));
    cluster_state_write().peer_heartbeat_acks.clear();
    assert!(!crate::cluster::local_monitoring_allowed(&cfg));
    cluster_state_write()
        .peer_heartbeat_acks
        .insert("ny".into(), now);
    node.execution.as_mut().unwrap().held = false;
    node.execution.as_mut().unwrap().receipt = None;
    assert!(crate::cluster::record_heartbeat(&cfg, node));
    assert!(!crate::cluster::local_monitoring_allowed(&cfg));
}

#[test]
fn real_node_mode_paths_recover_without_program_restart() {
    for scenario in ["source", "target"] {
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "cluster::handoff::tests::node_mode_process",
                "--ignored",
                "--nocapture",
            ])
            .env("BILISTREAM_HANDOFF_TEST_SCENARIO", scenario)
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
            "{scenario}: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[tokio::test]
#[ignore]
async fn node_mode_process() {
    tokio::time::timeout(std::time::Duration::from_secs(30), async {
        crate::install_crypto_provider();
        let scenario = std::env::var("BILISTREAM_HANDOFF_TEST_SCENARIO").unwrap();
        let source = scenario == "source";
        let mut cfg = config(if source { "jp" } else { "ca" }, 50);
        peers(&mut cfg, if source { &["ca", "ny"] } else { &["jp", "ny"] });
        let store = crate::storage::global().unwrap();
        store
            .write("config.json", serde_json::to_value(&cfg).unwrap())
            .unwrap();
        initialize().await.unwrap();
        {
            let mut state = cluster_state_write();
            state.set_active_owner(Some(if source { "ny" } else { "ca" }.into()));
            state.local_fault_latched = source;
            state.pending_handoffs = if source {
                Vec::new()
            } else {
                vec!["jp".into()]
            };
        }
        persist(&cfg).await.unwrap();
        let mut payload = request(&cluster_state_read(), &cfg, !source);
        payload.monitor_toggles = Some(if source {
            all_monitor_toggles_off()
        } else {
            monitor_toggle_state_from_config(&cfg)
        });
        let initial_epoch = cluster_state_read().execution_epoch;
        if !source {
            cluster_state_write().pending_handoffs.push("ny".into());
            let rejected = crate::cluster::apply_cluster_node_mode_locally(payload.clone())
                .await
                .unwrap_err();
            assert!(rejected.contains("未经确认"), "{rejected}");
            assert_eq!(cluster_state_read().execution_epoch, initial_epoch);
            payload.confirmed_sources.push("ny".into());
        }
        if source {
            crate::plugins::set_manual_restart();
            crate::plugins::set_manual_restart();
        }
        let status = crate::cluster::apply_cluster_node_mode_locally(payload.clone())
            .await
            .unwrap();
        assert!(cluster_state_read().execution_epoch > initial_epoch);
        let node = status
            .nodes
            .iter()
            .find(|node| node.node_id == cfg.cluster.node_id)
            .unwrap();
        assert_eq!(node.execution.as_ref().unwrap().held, source);
        assert_eq!(
            node.execution
                .as_ref()
                .unwrap()
                .receipt
                .as_ref()
                .unwrap()
                .precondition,
            payload.precondition
        );
        let after = crate::config::load_config().await.unwrap();
        assert_eq!(
            monitor_toggles_any_enabled(&monitor_toggle_state_from_config(&after)),
            !source
        );
        let epoch = cluster_state_read().execution_epoch;
        crate::cluster::apply_cluster_node_mode_locally(payload.clone())
            .await
            .unwrap();
        assert_eq!(cluster_state_read().execution_epoch, epoch);
        if source {
            let mut restarted = ClusterState::default();
            restore(&store, &mut restarted, &after).unwrap();
            assert!(restarted.local_execution_held);
            assert!(restarted.peer_owner_views.is_empty());
            assert!(restarted.peer_heartbeat_acks.is_empty());
            assert!(restarted.node_mode_receipt.as_ref().unwrap().completed);
            cluster_state_write().set_active_owner(Some("jp".into()));
            cluster_state_write().local_execution_held = false;
            cluster_state_write().node_mode_receipt = None;
            assert!(crate::cluster::apply_cluster_node_mode_locally(payload)
                .await
                .is_err());
        } else {
            assert!(!crate::cluster::local_monitoring_allowed(&after));
            let now = crate::cluster::now_secs();
            cluster_state_write()
                .peer_heartbeat_acks
                .insert("ny".into(), now);
            cluster_state_write()
                .peer_owner_views
                .insert("ny".into(), owner_view("ca", now));
            assert!(crate::cluster::local_monitoring_allowed(&after));
            *cluster_state_write() = ClusterState::default();
            initialize().await.unwrap();
            reconcile_startup().await.unwrap();
            let state = cluster_state_read();
            assert!(state.pending_handoffs.iter().any(|source| source == "jp"));
            assert!(state.pending_handoffs.iter().any(|source| source == "ny"));
            assert!(state.peer_owner_views.is_empty());
            assert!(state.node_mode_receipt.is_none());
            let prepared = state.prepared_handoff.as_ref().unwrap();
            assert_eq!(prepared.toggles, monitor_toggle_state_from_config(&after));
            assert_eq!(prepared.targets, channel_target_state_from_config(&after));
            drop(state);
            assert!(!crate::cluster::local_monitoring_allowed(&after));
            #[cfg(target_os = "linux")]
            {
                cluster_state_write()
                    .pending_handoffs
                    .push("changed-after-save".into());
                let called = std::sync::atomic::AtomicBool::new(false);
                assert!(at_idle_exec(Some(&after), || {
                    called.store(true, std::sync::atomic::Ordering::Relaxed);
                    Ok(())
                })
                .is_err());
                assert!(!called.load(std::sync::atomic::Ordering::Relaxed));
            }
        }
    })
    .await
    .expect("bounded node-mode fixture");
}
