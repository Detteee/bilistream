use super::*;
use crate::cluster::handoff;
use crate::cluster::state::PeerOwnerView;
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Stage {
    #[default]
    ConfigCommitted,
    BeforeCompletion,
}

#[derive(Default)]
struct Checkpoint {
    stage: Stage,
    entered: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

tokio::task_local! {
    static CHECKPOINT: Arc<Checkpoint>;
}

pub(super) fn carry_checkpoint<Output>(
    work: impl std::future::Future<Output = Output>,
) -> impl std::future::Future<Output = Output> {
    let checkpoint = CHECKPOINT.try_with(Arc::clone).ok();
    async move {
        match checkpoint {
            Some(checkpoint) => CHECKPOINT.scope(checkpoint, work).await,
            None => work.await,
        }
    }
}

pub(super) async fn checkpoint(stage: Stage) {
    if let Ok(checkpoint) = CHECKPOINT.try_with(Arc::clone) {
        if checkpoint.stage == stage {
            checkpoint.entered.notify_one();
            checkpoint.resume.notified().await;
        }
    }
}

#[test]
fn promotion_keeps_its_plan_through_owner_convergence_and_rejects_revocation() {
    for stage in ["saved", "completion"] {
        for scenario in [
            "redirect",
            "owner_changed",
            "fault",
            "drain",
            "new_source",
            "config_changed",
        ] {
            let child = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "cluster::node_mode::tests::promotion_interleaving_process",
                    "--ignored",
                    "--nocapture",
                ])
                .env("BILISTREAM_PROMOTION_SCENARIO", scenario)
                .env("BILISTREAM_PROMOTION_STAGE", stage)
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            let pid = child.id();
            let result = child.wait_with_output().unwrap();
            let _ = std::fs::remove_dir_all(
                std::env::temp_dir().join(format!("bilistream-unit-store-{pid}")),
            );
            assert!(
                result.status.success(),
                "{stage}/{scenario}: {}\n{}",
                String::from_utf8_lossy(&result.stdout),
                String::from_utf8_lossy(&result.stderr)
            );
        }
    }
}

#[tokio::test]
#[ignore = "isolated process for promotion and heartbeat interleavings"]
async fn promotion_interleaving_process() {
    tokio::time::timeout(Duration::from_secs(20), exercise_promotion())
        .await
        .unwrap();
}

async fn exercise_promotion() {
    crate::install_crypto_provider();
    let scenario = std::env::var("BILISTREAM_PROMOTION_SCENARIO").unwrap();
    let mut config = crate::test_support::config("target", 100);
    config.cluster.peers = ["source", "observer"]
        .into_iter()
        .map(|node| crate::config::ClusterPeer {
            node_id: node.into(),
            name: node.into(),
            api_url: "http://127.0.0.1:9".into(),
            priority: 0,
        })
        .collect();
    let toggles = monitor_toggle_state_from_config(&config);
    apply_monitor_toggle_state_to_config(&mut config, &all_monitor_toggles_off());
    let store = crate::storage::global().unwrap();
    store
        .write("config.json", serde_json::to_value(&config).unwrap())
        .unwrap();
    handoff::initialize().await.unwrap();
    let now = super::super::now_secs();
    {
        let mut state = cluster_state_write();
        state.set_active_owner(Some("source".into()));
        state.pending_handoffs = vec!["source".into()];
        for node_id in ["source", "target", "observer"] {
            let mut node = super::super::empty_node(
                node_id,
                node_id,
                "",
                if node_id == "target" { 100 } else { 0 },
                node_id == "target",
                now,
            );
            node.health = ClusterHealth::healthy();
            node.last_seen = Some(now);
            state.nodes.insert(node_id.into(), node);
        }
    }
    handoff::persist(&config).await.unwrap();
    let request = ClusterApplyNodeModeRequest {
        precondition: handoff::precondition(handoff::execution_stamp(
            &cluster_state_read(),
            "target",
        ))
        .unwrap(),
        confirmed_sources: vec!["source".into()],
        monitored_config: None,
        active: true,
        restart: false,
        preserve_drain: false,
        monitor_toggles: Some(toggles.clone()),
        channel_targets: None,
        expected_active_owner: Some("source".into()),
        handoff_target_node_id: None,
    };
    let checkpoint = Arc::new(Checkpoint {
        stage: if std::env::var("BILISTREAM_PROMOTION_STAGE").unwrap() == "saved" {
            Stage::ConfigCommitted
        } else {
            Stage::BeforeCompletion
        },
        ..Default::default()
    });
    let pending = tokio::spawn(CHECKPOINT.scope(
        checkpoint.clone(),
        apply_cluster_node_mode_locally(request.clone()),
    ));
    checkpoint.entered.notified().await;
    let accepted_epoch = cluster_state_read().execution_epoch;
    let saved = crate::config::load_config().await.unwrap();
    assert_eq!(monitor_toggle_state_from_config(&saved), toggles);
    assert!(!super::super::local_monitoring_allowed(&saved));
    {
        let mut state = cluster_state_write();
        state.peer_owner_views.insert(
            "source".into(),
            PeerOwnerView {
                owner: Some("target".into()),
                received_at: now,
                members: ["source", "target", "observer"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                confirmed_by_heartbeat: true,
            },
        );
        let status = super::super::build_status_from_state(&mut state, &saved, String::new(), now);
        assert_eq!(status.active_owner.as_deref(), Some("target"));
    }
    match scenario.as_str() {
        "redirect" => {}
        "owner_changed" => {
            super::super::force_failover(&saved, Some("observer".into()));
        }
        "fault" => {
            super::super::latch_local_fault("synthetic_late_fault");
        }
        "drain" => {
            super::super::fencing::set_drain_state_inner(&saved, None, true, false);
        }
        "new_source" => {
            cluster_state_write()
                .pending_handoffs
                .push("observer".into());
        }
        "config_changed" => {
            let mut changed = crate::config::load_config().await.unwrap();
            changed.youtube.channel_id = "later-operator-selection".into();
            crate::config::save_config(&mut changed).await.unwrap();
        }
        _ => panic!("unknown scenario"),
    }
    checkpoint.resume.notify_one();
    let result = pending.await.unwrap();
    if scenario == "redirect" {
        let status =
            result.expect("the accepted promotion must survive the source confirming its target");
        validate_mode_ack(&status, "target", &request).unwrap();
        {
            let state = cluster_state_read();
            assert_eq!(state.execution_epoch, accepted_epoch);
            assert!(state.pending_handoffs.is_empty());
            assert!(!state.local_execution_held);
            assert!(handoff::checkpoint_current(&state, &saved));
        }
        assert!(!super::super::local_monitoring_allowed(&saved));
        let epoch = cluster_state_read().execution_epoch;
        apply_cluster_node_mode_locally(request).await.unwrap();
        assert_eq!(cluster_state_read().execution_epoch, epoch);
        assert_eq!(
            monitor_toggle_state_from_config(&crate::config::load_config().await.unwrap()),
            toggles
        );
    } else {
        assert!(
            result.is_err(),
            "superseded promotion completed: {scenario}"
        );
        assert!(cluster_state_read().local_execution_held);
        assert!(
            !cluster_state_read()
                .node_mode_receipt
                .as_ref()
                .unwrap()
                .completed
        );
        assert!(apply_cluster_node_mode_locally(request.clone())
            .await
            .is_err());
        match scenario.as_str() {
            "owner_changed" => assert_eq!(
                cluster_state_read().active_owner.as_deref(),
                Some("observer")
            ),
            "fault" => assert!(cluster_state_read().local_fault_latched),
            "drain" => assert!(cluster_state_read().local_draining),
            "new_source" => assert!(cluster_state_read()
                .pending_handoffs
                .contains(&"observer".into())),
            "config_changed" => assert_eq!(
                crate::config::load_config()
                    .await
                    .unwrap()
                    .youtube
                    .channel_id,
                "later-operator-selection"
            ),
            _ => unreachable!(),
        }
        let mut fresh = request;
        fresh.precondition =
            handoff::precondition(handoff::execution_stamp(&cluster_state_read(), "target"))
                .unwrap();
        fresh.expected_active_owner = cluster_state_read().active_owner.clone();
        fresh.confirmed_sources = cluster_state_read().pending_handoffs.clone();
        let current_config = crate::config::load_config().await.unwrap();
        fresh.channel_targets = Some(channel_target_state_from_config(&current_config));
        let status = apply_cluster_node_mode_locally(fresh.clone())
            .await
            .unwrap();
        validate_mode_ack(&status, "target", &fresh).unwrap();
        assert!(!cluster_state_read().local_execution_held);
        assert!(!super::super::local_monitoring_allowed(&current_config));
        if scenario == "config_changed" {
            assert_eq!(
                crate::config::load_config()
                    .await
                    .unwrap()
                    .youtube
                    .channel_id,
                "later-operator-selection"
            );
        }
    }
}
