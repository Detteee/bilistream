//! Cluster status snapshots: persist vs view, merge, and UI change publish.

use super::election::{
    adopt_owner_view, choose_owner_with_configured, clear_invalid_forced_owner,
    configured_node_ids, is_stale,
};
use super::fencing::{collect_local_snapshot, notify_monitoring_changed};
use super::state::{
    cluster_state_read, cluster_state_write, now_secs, ClusterState, PeerOwnerView,
};
use super::types::*;
use super::version::monitored_config_version;
use crate::config::Config;
use std::collections::{hash_map::DefaultHasher, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) static LAST_CLUSTER_UI_SIG: AtomicU64 = AtomicU64::new(0);

pub(crate) fn cache_current_owner_monitor_state(state: &mut ClusterState) {
    let Some(owner) = state.active_owner.as_deref() else {
        return;
    };
    let Some(node) = state.nodes.get(owner) else {
        return;
    };
    if !super::handoff::confirmed_monitor_owner(node) {
        return;
    }

    if node_monitor_toggles_are_known(node) {
        let owner = owner.to_owned();
        let revision = node.monitor_revision;
        let toggles = node.monitor_toggles.clone();
        let targets = node.channel_targets.clone();
        super::sync::cache_active_monitor_state(state, &owner, revision, &toggles, Some(&targets));
    }
}

pub(crate) fn current_active_owner() -> Option<String> {
    cluster_state_read().active_owner.clone()
}

/// Build the versioned UI projection from one already assembled status. This
/// function has no network or persistence side effects and never infers
/// execution permission from `active_owner` alone.
pub fn dashboard_projection(
    status: &ClusterStatus,
    local_monitoring: LocalMonitoringState,
) -> ClusterDashboardProjection {
    let execution_epoch = status
        .active_owner
        .as_ref()
        .and_then(|owner| status.nodes.iter().find(|node| &node.node_id == owner))
        .and_then(|node| node.execution.as_ref())
        .map(|execution| execution.stamp.epoch);
    let local_execution_epoch = status
        .nodes
        .iter()
        .find(|node| node.is_local)
        .and_then(|node| node.execution.as_ref())
        .map(|execution| execution.stamp.epoch);
    let confirmed_owner = status.active_owner.as_deref().and_then(|owner| {
        status
            .nodes
            .iter()
            .find(|node| node.node_id == owner)
            .filter(|node| {
                node.health.healthy
                    && !node.health.stale
                    && !node.draining
                    && !node.network_unstable
                    && super::handoff::confirmed_monitor_owner(node)
            })
            .map(|node| node.node_id.clone())
    });
    let local = status.nodes.iter().find(|node| node.is_local);
    let handoff_phase = if !status.enabled {
        ClusterHandoffPhase::Disabled
    } else if local.is_some_and(|node| {
        node.restart.as_ref().is_some_and(|restart| {
            matches!(
                restart.state.as_str(),
                "preparing" | "accepted" | "adopting"
            )
        })
    }) {
        ClusterHandoffPhase::Recovering
    } else if status
        .active_owner
        .as_ref()
        .and_then(|owner| status.nodes.iter().find(|node| &node.node_id == owner))
        .is_some_and(|node| {
            node.restart
                .as_ref()
                .is_some_and(|restart| restart.state == "failed")
        })
    {
        ClusterHandoffPhase::RecoveryRequired
    } else if status.active_owner != confirmed_owner {
        ClusterHandoffPhase::Pending
    } else {
        ClusterHandoffPhase::Stable
    };

    let nodes = status
        .nodes
        .iter()
        .map(|node| {
            let availability = if node.draining {
                ClusterAvailability::Draining
            } else if node.network_unstable {
                ClusterAvailability::NetworkUnstable
            } else if node.last_seen.is_none() {
                ClusterAvailability::Unknown
            } else if node.health.stale {
                ClusterAvailability::Offline
            } else if !node.health.healthy {
                ClusterAvailability::Unhealthy
            } else {
                ClusterAvailability::Ready
            };
            let confirmed = status.active_owner.as_deref() == Some(node.node_id.as_str())
                && super::handoff::confirmed_monitor_owner(node);
            let readiness = if node.execution_role
                == crate::config::ClusterExecutionRole::UploaderOnly
            {
                ClusterReadiness::Blocked
            } else if matches!(
                availability,
                ClusterAvailability::Unknown | ClusterAvailability::Offline
            ) {
                ClusterReadiness::Unknown
            } else if matches!(
                availability,
                ClusterAvailability::Draining
                    | ClusterAvailability::NetworkUnstable
                    | ClusterAvailability::Unhealthy
            ) {
                ClusterReadiness::Blocked
            } else if status.active_owner.as_deref() == Some(node.node_id.as_str()) && !confirmed {
                ClusterReadiness::Pending
            } else {
                ClusterReadiness::Ready
            };
            ClusterDashboardNode {
                node_id: node.node_id.clone(),
                availability,
                readiness,
                selected: status.active_owner.as_deref() == Some(node.node_id.as_str()),
                confirmed,
            }
        })
        .collect();

    ClusterDashboardProjection {
        schema_version: 1,
        execution_epoch,
        local_execution_epoch,
        selected_owner: status.active_owner.clone(),
        confirmed_owner,
        handoff_phase,
        local_monitoring,
        nodes,
    }
}

pub fn local_node_is_active_owner(cfg: &Config) -> bool {
    if !cfg.cluster.enabled {
        return true;
    }

    current_active_owner().as_deref() == Some(cfg.cluster.node_id.as_str())
}

pub async fn get_cluster_status() -> Result<ClusterStatus, String> {
    let cfg = crate::config::load_config()
        .await
        .map_err(|e| e.to_string())?;
    Ok(get_cluster_status_for_config(&cfg).await)
}

pub async fn get_cluster_status_for_config(cfg: &Config) -> ClusterStatus {
    let config_version = monitored_config_version(cfg);
    if !cfg.cluster.enabled {
        return compute_cluster_status_view(cfg, config_version);
    }
    let local = collect_local_snapshot(cfg, config_version.clone()).await;
    update_node(local, &cfg.cluster.node_id);
    compute_cluster_status_view(cfg, config_version)
}

pub(crate) fn read_cluster_dashboard_for_config(
    cfg: &Config,
) -> (ClusterStatus, LocalMonitoringState) {
    let now = now_secs();
    if !cfg.cluster.enabled {
        return (
            disabled_cluster_status(cfg, monitored_config_version(cfg)),
            super::fencing::local_monitoring_state_from_state(&cluster_state_read(), cfg, now),
        );
    }
    let mut state = cluster_state_read().clone();
    let status = build_status_from_state(&mut state, cfg, monitored_config_version(cfg), now);
    let local_monitoring = super::fencing::local_monitoring_state_from_state(&state, cfg, now);
    (status, local_monitoring)
}

pub fn force_failover(cfg: &Config, target_node_id: Option<String>) -> ClusterStatus {
    {
        let mut state = cluster_state_write();
        state.forced_owner = target_node_id;
        state.lease_until = 0;
    }
    compute_cluster_status(cfg)
}

pub(crate) fn heartbeat_response_is_valid(status: &ClusterStatus, peer_node_id: &str) -> bool {
    status.local_node_id == peer_node_id
        && status.nodes.iter().any(|node| node.node_id == peer_node_id)
}

pub(crate) fn compute_cluster_status(cfg: &Config) -> ClusterStatus {
    compute_cluster_status_with_version(cfg, monitored_config_version(cfg))
}

pub(crate) fn compute_cluster_status_with_version(
    cfg: &Config,
    config_version: String,
) -> ClusterStatus {
    let status = build_cluster_status_with_version(cfg, config_version);
    publish_cluster_status_change(&status);
    // Authoritative path only (heartbeat worker and mutations), never the
    // read-only view that WebUI polls use. One coalescing wake, no
    // allocation: the notifier reads the cluster state itself.
    crate::notify::cluster_changed();
    status
}

pub(crate) fn compute_cluster_status_view(cfg: &Config, config_version: String) -> ClusterStatus {
    let status = build_cluster_status_view(cfg, config_version);
    publish_cluster_status_change(&status);
    status
}

/// Hash of the fields the WebUI cluster panel renders. Volatile fields that
/// change every heartbeat (last_seen, lease, network metrics, embedded status
/// snapshots) are excluded so an event only fires on a meaningful change.
pub(crate) fn cluster_ui_signature(status: &ClusterStatus) -> u64 {
    let mut hasher = DefaultHasher::new();
    status.enabled.hash(&mut hasher);
    status.local_node_id.hash(&mut hasher);
    status.active_owner.hash(&mut hasher);
    status.auto_failover.hash(&mut hasher);
    status.config_version.hash(&mut hasher);
    for node in &status.nodes {
        node.node_id.hash(&mut hasher);
        node.name.hash(&mut hasher);
        node.api_url.hash(&mut hasher);
        node.priority.hash(&mut hasher);
        node.role.hash(&mut hasher);
        node.execution_role.hash(&mut hasher);
        node.health.hash(&mut hasher);
        node.draining.hash(&mut hasher);
        node.network_unstable.hash(&mut hasher);
        node.self_check
            .as_ref()
            .map(|check| {
                (
                    &check.state,
                    check.consecutive_failures,
                    check.latency_ms,
                    &check.failure,
                )
            })
            .hash(&mut hasher);
        node.ffmpeg_running.hash(&mut hasher);
        node.last_seen.is_some().hash(&mut hasher);
        node.active_stream.hash(&mut hasher);
        node.config_version.hash(&mut hasher);
        node.monitor_toggles.hash(&mut hasher);
        node.channel_targets.hash(&mut hasher);
        node.restart
            .as_ref()
            .map(|restart| {
                (
                    &restart.boot_id,
                    &restart.state,
                    restart.stream_preserved,
                    &restart.reason,
                )
            })
            .hash(&mut hasher);
    }
    hasher.finish()
}

pub(crate) fn publish_cluster_status_change(status: &ClusterStatus) {
    // Execution readiness can change without a visible UI change (for example,
    // a new quorum acknowledgement or completion of a pending handoff).
    notify_monitoring_changed();
    let signature = cluster_ui_signature(status);
    if LAST_CLUSTER_UI_SIG.swap(signature, Ordering::AcqRel) != signature {
        crate::webui::events::publish(crate::webui::events::CLUSTER);
    }
}

pub(crate) fn build_cluster_status_with_version(
    cfg: &Config,
    config_version: String,
) -> ClusterStatus {
    if !cfg.cluster.enabled {
        return disabled_cluster_status(cfg, config_version);
    }

    let now = now_secs();
    let mut state = cluster_state_write();
    build_status_from_state(&mut state, cfg, config_version, now)
}

/// Same status pipeline on a cloned state: no write lock and no persisted
/// election/lease updates. The worker, heartbeat, and mutation paths own the
/// authoritative state; read paths only need a consistent view of it.
pub(crate) fn build_cluster_status_view(cfg: &Config, config_version: String) -> ClusterStatus {
    if !cfg.cluster.enabled {
        return disabled_cluster_status(cfg, config_version);
    }

    let now = now_secs();
    let mut state = cluster_state_read().clone();
    build_status_from_state(&mut state, cfg, config_version, now)
}

pub(crate) fn disabled_cluster_status(cfg: &Config, config_version: String) -> ClusterStatus {
    ClusterStatus {
        enabled: false,
        local_node_id: cfg.cluster.node_id.clone(),
        active_owner: None,
        lease_until: None,
        config_version,
        auto_failover: cfg.cluster.auto_failover,
        public_status: cfg.cluster.public_status.clone(),
        nodes: Vec::new(),
    }
}

pub(crate) fn build_status_from_state(
    state: &mut ClusterState,
    cfg: &Config,
    config_version: String,
    now: u64,
) -> ClusterStatus {
    let configured = configured_node_ids(cfg);
    ensure_configured_nodes(state, cfg, now, &configured);
    prune_peer_observations(state, cfg, now, &configured);
    normalize_node_health(state, cfg, now);
    clear_invalid_forced_owner(state, cfg, now, &configured);

    cache_current_owner_monitor_state(state);
    let chosen = choose_owner_with_configured(state, cfg, now, &configured);
    retain_handoff_obligations(state, &chosen, cfg);
    state.set_active_owner(chosen.clone());
    cache_current_owner_monitor_state(state);
    state.lease_until = if chosen.is_some() {
        now + cfg.cluster.lease_ttl_secs.max(1)
    } else {
        0
    };
    let active_owner = state.active_owner.clone();
    let lease_until = (state.lease_until > 0).then_some(state.lease_until);
    let mut nodes: Vec<_> = state.nodes.values().cloned().collect();
    for node in &mut nodes {
        node.is_local = node.node_id == cfg.cluster.node_id;
        node.execution_role = cfg.cluster.execution_role_for(&node.node_id);
        node.role = if node.draining {
            ClusterNodeRole::Draining
        } else if node.network_unstable || !node.health.healthy {
            ClusterNodeRole::Unhealthy
        } else if Some(node.node_id.as_str()) == chosen.as_deref() {
            ClusterNodeRole::Active
        } else {
            ClusterNodeRole::Standby
        };
    }
    nodes.sort_by(|a, b| a.node_id.cmp(&b.node_id));

    ClusterStatus {
        enabled: true,
        local_node_id: cfg.cluster.node_id.clone(),
        active_owner,
        lease_until,
        config_version,
        auto_failover: cfg.cluster.auto_failover,
        public_status: cfg.cluster.public_status.clone(),
        nodes,
    }
}

pub(crate) fn normalize_node_health(state: &mut ClusterState, cfg: &Config, now: u64) {
    for node in state.nodes.values_mut() {
        if node.last_seen.is_none() {
            node.health = ClusterHealth::unhealthy("waiting_for_heartbeat", true, false);
            continue;
        }

        let stale = is_stale(node, cfg, now);
        if stale {
            node.health = ClusterHealth::unhealthy("heartbeat_timeout", true, false);
        } else if node.network_unstable {
            let reason = if node.health.stream_degraded {
                node.health.reason.clone()
            } else {
                NETWORK_UNSTABLE_REASON.to_string()
            };
            node.health = ClusterHealth::unhealthy(reason, false, node.health.stream_degraded);
        } else if node.health.stream_degraded {
            node.health.healthy = false;
            node.health.reason = "stream_metrics_degraded".to_string();
        } else if node.draining {
            node.health = ClusterHealth::unhealthy("draining", false, false);
        } else {
            // Operator-controlled drain/fault flags can be cleared immediately
            // before a manual handoff. Recover the cached snapshot here so the
            // takeover eligibility check does not keep rejecting the freshly
            // enabled node until its next heartbeat.
            node.health = ClusterHealth::healthy();
        }
    }
}

pub(crate) fn ensure_configured_nodes(
    state: &mut ClusterState,
    cfg: &Config,
    now: u64,
    configured: &HashSet<&str>,
) {
    state
        .nodes
        .retain(|node_id, _| configured.contains(node_id.as_str()));
    state
        .heartbeat_failures
        .retain(|node_id, _| configured.contains(node_id.as_str()));
    state
        .peer_heartbeat_acks
        .retain(|node_id, _| configured.contains(node_id.as_str()));
    state
        .peer_heartbeat_observed
        .retain(|node_id, _| configured.contains(node_id.as_str()));
    state
        .peer_relay
        .retain(|node_id, _| configured.contains(node_id.as_str()));
    state
        .peer_qq
        .retain(|node_id, _| configured.contains(node_id.as_str()));
    state
        .peer_owner_views
        .retain(|node_id, _| configured.contains(node_id.as_str()));

    state
        .nodes
        .entry(cfg.cluster.node_id.clone())
        .or_insert_with(|| {
            empty_node(
                &cfg.cluster.node_id,
                &cfg.cluster.node_name,
                &cfg.cluster.public_api_url,
                cfg.cluster.priority,
                true,
                now,
            )
        });

    for peer in &cfg.cluster.peers {
        state.nodes.entry(peer.node_id.clone()).or_insert_with(|| {
            empty_node(
                &peer.node_id,
                &peer.name,
                &peer.api_url,
                peer.priority,
                false,
                now,
            )
        });
    }
}

pub(crate) fn empty_node(
    node_id: &str,
    name: &str,
    api_url: &str,
    priority: i32,
    is_local: bool,
    now: u64,
) -> ClusterNodeSnapshot {
    ClusterNodeSnapshot {
        execution: None,
        monitor_revision: None,
        restart: None,
        self_check: None,
        node_id: node_id.to_string(),
        name: if name.is_empty() {
            node_id.to_string()
        } else {
            name.to_string()
        },
        api_url: api_url.to_string(),
        priority,
        last_seen: if is_local { Some(now) } else { None },
        is_local,
        role: ClusterNodeRole::Unhealthy,
        execution_role: Default::default(),
        health: ClusterHealth::unhealthy("waiting_for_heartbeat", !is_local, false),
        draining: false,
        network_unstable: false,
        ffmpeg_running: false,
        active_stream: None,
        relay: None,
        status: None,
        network: None,
        config_version: String::new(),
        failed_restarts: 0,
        monitor_toggles: all_monitor_toggles_off(),
        channel_targets: ChannelTargetState::default(),
        yt_index_version: None,
        websub: None,
        yt_index: None,
        notify: None,
        notify_capable: false,
        notify_authority: false,
        notify_gateway_held: None,
        notify_appsecret_set: None,
        notify_appid_set: None,
        notify_openid_set: None,
        notify_credentials_generation: None,
        notify_openid_rebind: None,
        notify_bot_profile_sync_version: None,
        separate_historical_reviews: false,
        danmaku_bot_version: None,
        notify_bot_profile: None,
        notify_bot_owner: None,
        bili_live: None,
        warning_exempt_cooldown: None,
    }
}

pub(crate) fn canonicalize_node_membership(node: &mut ClusterNodeSnapshot, cfg: &Config) -> bool {
    if node.node_id == cfg.cluster.node_id {
        node.name = cfg.cluster.node_name.clone();
        node.api_url = cfg.cluster.public_api_url.clone();
        node.priority = cfg.cluster.priority;
        return true;
    }
    let Some(peer) = cfg
        .cluster
        .peers
        .iter()
        .find(|peer| peer.node_id == node.node_id)
    else {
        return false;
    };
    node.name = peer.name.clone();
    node.api_url = peer.api_url.clone();
    node.priority = peer.priority;
    true
}

pub(crate) fn update_node(mut node: ClusterNodeSnapshot, local_node_id: &str) {
    node.last_seen = node.last_seen.or_else(|| Some(now_secs()));
    let mut state = cluster_state_write();
    node.is_local = node.node_id == local_node_id;
    if node.is_local {
        node.draining = state.local_draining;
        node.network_unstable = state.local_fault_latched;
        node.active_stream = state.local_stream.clone();
        node.failed_restarts = state.local_failed_restarts;
    }
    let prev_gate = state
        .nodes
        .get(&node.node_id)
        .and_then(|existing| existing.status.as_ref())
        .map(|status| status.bilibili.enable_danmaku_command);
    let next_gate = node
        .status
        .as_ref()
        .map(|status| status.bilibili.enable_danmaku_command);
    let owner_changed =
        state.active_owner.as_deref() == Some(node.node_id.as_str()) && prev_gate != next_gate;
    state.nodes.insert(node.node_id.clone(), node);
    drop(state);
    if owner_changed {
        crate::webui::public::snapshot::invalidate_public_status_snapshot();
    }
}

pub(crate) fn merge_cluster_status_from_direct_peer(
    status: ClusterStatus,
    peer_node_id: &str,
    cfg: &Config,
) -> Result<(), String> {
    if !heartbeat_response_is_valid(&status, peer_node_id) {
        return Err(format!(
            "节点 {} 返回的集群状态身份或时间戳无效",
            peer_node_id
        ));
    }

    merge_direct_peer_status(status, peer_node_id, cfg, false);
    Ok(())
}

#[cfg(test)]
pub(crate) fn merge_cluster_status_inner(
    status: ClusterStatus,
    direct_peer_id: Option<&str>,
    cfg: Option<&Config>,
) {
    let mut state = cluster_state_write();
    let received_at = now_secs();
    merge_cluster_status_into(&mut state, status, direct_peer_id, cfg, received_at);
}

pub(crate) fn merge_direct_peer_status(
    status: ClusterStatus,
    peer_node_id: &str,
    cfg: &Config,
    heartbeat_ack: bool,
) -> bool {
    let mut state = cluster_state_write();
    let received_at = now_secs();
    state.heartbeat_failures.remove(peer_node_id);
    if heartbeat_ack {
        state.unconfirmed_waits.remove(peer_node_id);
        if status
            .nodes
            .iter()
            .any(|node| node.node_id == peer_node_id && super::handoff::confirmed_stopped(node))
        {
            state.stopped_peers.insert(peer_node_id.to_owned());
        } else {
            state.stopped_peers.remove(peer_node_id);
        }
        state.peer_relay.remove(peer_node_id);
        if let Some(own) = status
            .nodes
            .iter()
            .find(|node| node.node_id == peer_node_id)
        {
            if status.enabled && status.active_owner.as_deref() == Some(peer_node_id) {
                if let Some(relay) = own.relay.as_ref().filter(|relay| {
                    own.ffmpeg_running
                        && own.active_stream.as_ref() == Some(&relay.stream)
                        && relay.valid_at(received_at)
                }) {
                    state
                        .peer_relay
                        .insert(peer_node_id.to_owned(), relay.clone());
                }
            }
            state.peer_qq.insert(
                peer_node_id.to_string(),
                super::state::PeerQq {
                    authority: own.notify_authority,
                    gateway_held: own.notify_gateway_held,
                    observed_at: std::time::Instant::now(),
                },
            );
        }
        state
            .peer_heartbeat_acks
            .insert(peer_node_id.to_string(), received_at);
        state
            .peer_heartbeat_observed
            .insert(peer_node_id.to_string(), std::time::Instant::now());
        state.peer_owner_views.insert(
            peer_node_id.to_string(),
            PeerOwnerView {
                owner: status.active_owner.clone().filter(|_| status.enabled),
                received_at,
                members: status
                    .nodes
                    .iter()
                    .map(|node| node.node_id.clone())
                    .collect(),
                confirmed_by_heartbeat: true,
            },
        );
    } else if let Some(view) = state.peer_owner_views.get_mut(peer_node_id) {
        // A control reply can revoke a previous confirmation, but cannot
        // refresh it: only the heartbeat exchange supplies fresh evidence.
        let owner = status.active_owner.clone().filter(|_| status.enabled);
        if view.owner != owner {
            view.confirmed_by_heartbeat = false;
        }
        view.owner = owner;
    }
    let prev_gate = owner_danmaku_gate(&state);
    merge_cluster_status_into(
        &mut state,
        status,
        Some(peer_node_id),
        Some(cfg),
        received_at,
    );
    if !super::fencing::state_has_owner_agreement(&state, cfg, received_at) {
        state.unconfirmed_waits.clear();
    }
    let next_gate = owner_danmaku_gate(&state);
    let peer_is_owner = state.active_owner.as_deref() == Some(peer_node_id);
    drop(state);
    // A sufficient quorum may be ready while the heartbeat worker is still
    // awaiting a slow peer. Let the monitor recheck its gate immediately.
    notify_monitoring_changed();
    if prev_gate != next_gate {
        crate::webui::public::snapshot::invalidate_public_status_snapshot();
    }
    peer_is_owner
}

fn owner_danmaku_gate(state: &ClusterState) -> Option<bool> {
    let owner = state.active_owner.as_deref()?;
    state
        .nodes
        .get(owner)?
        .status
        .as_ref()
        .map(|status| status.bilibili.enable_danmaku_command)
}

pub(crate) fn merge_cluster_status_into(
    state: &mut ClusterState,
    status: ClusterStatus,
    direct_peer_id: Option<&str>,
    cfg: Option<&Config>,
    received_at: u64,
) {
    if let (Some(peer_node_id), Some(cfg)) = (direct_peer_id, cfg) {
        record_peer_observations(state, peer_node_id, &status.nodes, cfg, received_at);
    }
    for mut node in status.nodes {
        if let Some(cfg) = cfg {
            if !canonicalize_node_membership(&mut node, cfg) {
                continue;
            }
        }
        if let Some(local) = state.nodes.get(&node.node_id) {
            if local.is_local {
                continue;
            }
            if direct_peer_id != Some(node.node_id.as_str()) && snapshot_is_older(&node, local) {
                continue;
            }
        }
        node.last_seen = merged_status_last_seen(
            &node.node_id,
            direct_peer_id,
            state.nodes.get(&node.node_id),
            received_at,
        );
        node.is_local = false;
        state.nodes.insert(node.node_id.clone(), node);
    }
    let previous_owner = state.active_owner.clone();
    cache_current_owner_monitor_state(state);
    adopt_owner_view(
        state,
        status.active_owner,
        status.lease_until.unwrap_or(0),
        cfg.map(|cfg| cfg.cluster.auto_failover).unwrap_or(true),
        direct_peer_id,
    );
    let chosen = state.active_owner.clone();
    state.active_owner = previous_owner;
    if let Some(cfg) = cfg {
        retain_handoff_obligations(state, &chosen, cfg);
    }
    state.set_active_owner(chosen);
    cache_current_owner_monitor_state(state);
}

fn retain_handoff_obligations(state: &mut ClusterState, chosen: &Option<String>, cfg: &Config) {
    if chosen
        .as_deref()
        .is_some_and(|owner| owner != cfg.cluster.node_id)
        && chosen
            .as_ref()
            .and_then(|owner| state.nodes.get(owner))
            .is_some_and(super::handoff::confirmed_monitor_owner)
        && state.prepared_handoff.as_ref().is_some_and(|prepared| {
            prepared.target == cfg.cluster.node_id
                && chosen.as_deref() != Some(prepared.source.as_str())
        })
    {
        state.prepared_handoff = None;
    }
    if state.active_owner != *chosen {
        if let Some(source) = state.active_owner.as_ref() {
            if source != &cfg.cluster.node_id && !state.pending_handoffs.contains(source) {
                state.pending_handoffs.push(source.clone());
            }
        }
    }
}

pub(crate) fn merged_status_last_seen(
    node_id: &str,
    direct_peer_id: Option<&str>,
    existing: Option<&ClusterNodeSnapshot>,
    received_at: u64,
) -> Option<u64> {
    if direct_peer_id == Some(node_id) {
        Some(received_at)
    } else {
        existing.and_then(|node| node.last_seen)
    }
}

pub(crate) fn record_peer_observations(
    state: &mut ClusterState,
    observer_node_id: &str,
    nodes: &[ClusterNodeSnapshot],
    cfg: &Config,
    now: u64,
) {
    let configured = configured_node_ids(cfg);
    for observations in state.peer_observations.values_mut() {
        observations.remove(observer_node_id);
    }

    for node in nodes {
        if node.node_id == cfg.cluster.node_id || node.node_id == observer_node_id {
            continue;
        }
        if !configured.contains(node.node_id.as_str()) {
            continue;
        }
        if node.health.healthy && !node.health.stale && node.last_seen.is_some() {
            state
                .peer_observations
                .entry(node.node_id.clone())
                .or_default()
                .insert(observer_node_id.to_string(), now);
        }
    }
    state.peer_observations.retain(|node_id, observations| {
        configured.contains(node_id.as_str()) && !observations.is_empty()
    });
}

pub(crate) fn prune_peer_observations(
    state: &mut ClusterState,
    cfg: &Config,
    now: u64,
    configured: &HashSet<&str>,
) {
    let timeout = cfg.cluster.failover_timeout_secs.max(1);
    state.peer_observations.retain(|node_id, observations| {
        configured.contains(node_id.as_str()) && {
            observations.retain(|observer, observed_at| {
                configured.contains(observer.as_str())
                    && now.saturating_sub(*observed_at) <= timeout
            });
            !observations.is_empty()
        }
    });
}

pub(crate) fn snapshot_is_older(
    incoming: &ClusterNodeSnapshot,
    existing: &ClusterNodeSnapshot,
) -> bool {
    match (incoming.last_seen, existing.last_seen) {
        (Some(incoming), Some(existing)) => incoming < existing,
        (None, Some(_)) => true,
        _ => false,
    }
}

pub fn set_drain_state(cfg: &Config, node_id: Option<String>, draining: bool) -> ClusterStatus {
    super::fencing::set_drain_state_inner(cfg, node_id, draining, true);
    compute_cluster_status(cfg)
}

pub fn set_local_drain_state_preserving_fault(cfg: &Config, draining: bool) -> ClusterStatus {
    super::fencing::set_drain_state_inner(cfg, None, draining, false);
    compute_cluster_status(cfg)
}
