//! Process-wide cluster state and timing helpers.

use super::types::*;
use crate::config::Config;
use std::collections::HashMap;
use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(crate) fn cluster_control_timeout(cfg: &Config) -> Duration {
    Duration::from_secs(cfg.cluster.heartbeat_interval_secs.clamp(5, 15))
}

pub(crate) fn cluster_heartbeat_timeout(cfg: &Config) -> Duration {
    Duration::from_secs(cfg.cluster.heartbeat_interval_secs.clamp(3, 10))
}

pub(crate) fn recover_read_lock<'a, T>(lock: &'a RwLock<T>, name: &str) -> RwLockReadGuard<'a, T> {
    lock.read().unwrap_or_else(|poisoned| {
        tracing::warn!("检测到 Poisoned 读锁，已强制恢复 ({name})");
        poisoned.into_inner()
    })
}

pub(crate) fn recover_write_lock<'a, T>(
    lock: &'a RwLock<T>,
    name: &str,
) -> RwLockWriteGuard<'a, T> {
    lock.write().unwrap_or_else(|poisoned| {
        tracing::warn!("检测到 Poisoned 写锁，已强制恢复 ({name})");
        poisoned.into_inner()
    })
}

pub(crate) fn cluster_state_read() -> RwLockReadGuard<'static, ClusterState> {
    recover_read_lock(crate::AppState::process_cluster(), "cluster state")
}

pub(crate) fn cluster_state_write() -> RwLockWriteGuard<'static, ClusterState> {
    recover_write_lock(crate::AppState::process_cluster(), "cluster state")
}

pub(crate) fn cluster_switch_lock() -> &'static tokio::sync::Mutex<()> {
    crate::AppState::process_cluster_switch_lock()
}

pub(crate) fn node_mode_apply_lock() -> &'static tokio::sync::Mutex<()> {
    crate::AppState::process_node_mode_apply_lock()
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ClusterState {
    #[cfg(target_os = "linux")]
    pub(crate) restart_continuation: Option<super::restart::Continuation>,
    /// One imported handoff per process image; clearing a completed or revoked
    /// continuation must not make its sealed capsule reusable.
    #[cfg(target_os = "linux")]
    pub(crate) restart_imported: bool,
    pub(crate) local_self_check: Option<super::self_check::SelfCheckRecord>,
    pub(crate) nodes: HashMap<String, ClusterNodeSnapshot>,
    pub(crate) local_draining: bool,
    pub(crate) local_fault_latched: bool,
    pub(crate) local_fault_reason: Option<String>,
    pub(crate) forced_owner: Option<String>,
    pub(crate) active_owner: Option<String>,
    pub(crate) execution_epoch: u64,
    pub(crate) publisher_generation: u64,
    pub(crate) lease_until: u64,
    pub(crate) local_stream: Option<ClusterStreamIdentity>,
    pub(crate) local_failed_restarts: u32,
    pub(crate) local_failed_restart_times: Vec<u64>,
    pub(crate) local_external_api_failures: u32,
    pub(crate) local_external_api_failure_times: Vec<u64>,
    pub(crate) heartbeat_failures: HashMap<String, u32>,
    pub(crate) peer_heartbeat_acks: HashMap<String, u64>,
    /// Monotonic observations back the bounded execution lease advertised by
    /// upgraded nodes. Wall-clock adjustments must never extend that lease.
    pub(crate) peer_heartbeat_observed: HashMap<String, Instant>,
    pub(crate) peer_relay: HashMap<String, super::relay::Snapshot>,
    /// Only a direct signed heartbeat can prove the peer closed its QQ
    /// gateway. Relayed snapshots must not overwrite this evidence.
    pub(crate) peer_qq: HashMap<String, PeerQq>,
    pub(crate) execution_fencing_active: bool,
    pub(crate) peer_owner_views: HashMap<String, PeerOwnerView>,
    /// A newly elected local owner cannot execute until handoff completes.
    pub(crate) pending_handoffs: Vec<String>,
    pub(crate) handoff_checkpoint: Option<super::handoff::Recovery>,
    pub(crate) handoff_persistence_required: bool,
    pub(crate) node_mode_receipt: Option<super::handoff::ModeReceipt>,
    pub(crate) prepared_handoff: Option<super::handoff::Prepared>,
    pub(crate) stopped_peers: std::collections::HashSet<String>,
    pub(crate) unconfirmed_waits: HashMap<String, (u64, Instant)>,
    /// Demotion fences execution before any await, even if persistence fails.
    pub(crate) local_execution_held: bool,
    pub(crate) peer_observations: HashMap<String, HashMap<String, u64>>,
    pub(crate) last_known_active_node: Option<String>,
    pub(crate) last_known_active_revision: Option<u64>,
    pub(crate) last_known_active_toggles: Option<MonitorToggleState>,
    pub(crate) last_known_active_channel_targets: Option<ChannelTargetState>,
    /// A source taken over without its confirmation (it was unreachable):
    /// the all-off demotion is still owed to it.
    pub(crate) unconfirmed_demotions: Vec<String>,
}

impl ClusterState {
    pub(crate) fn set_active_owner(&mut self, owner: Option<String>) {
        if self.active_owner != owner {
            self.execution_epoch = self.execution_epoch.wrapping_add(1);
            self.active_owner = owner;
        }
    }
}

pub(crate) fn execution_epoch() -> u64 {
    cluster_state_read().execution_epoch
}

#[derive(Clone, Debug)]
pub(crate) struct PeerOwnerView {
    pub(crate) owner: Option<String>,
    pub(crate) received_at: u64,
    pub(crate) members: std::collections::HashSet<String>,
    pub(crate) confirmed_by_heartbeat: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct PeerQq {
    pub(crate) authority: bool,
    pub(crate) gateway_held: Option<bool>,
    pub(crate) observed_at: Instant,
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(crate) fn read_json_file(name: &str) -> Option<serde_json::Value> {
    crate::storage::read_document(name).ok()
}

/// Whether a peer heartbeat claims a recent exempt warning-hold restart of
/// this channel+episode (the local cooldown is checked by the caller).
pub(crate) fn peer_exempt_cooldowns_hit(
    platform: &str,
    channel_id: &str,
    episode_id: Option<&str>,
    now: u64,
) -> bool {
    cluster_state_read()
        .nodes
        .values()
        .filter_map(|node| node.warning_exempt_cooldown.as_ref())
        .any(|cooldown| cooldown.is_active(platform, channel_id, episode_id, now))
}

/// Peers' heartbeat B站 live books (analytics §17). The read guard is
/// dropped before this returns.
pub(crate) fn peer_live_books(local_node_id: &str) -> Vec<crate::history::live_book::BiliLiveBook> {
    cluster_state_read()
        .nodes
        .values()
        .filter(|node| node.node_id != local_node_id)
        .filter_map(|node| node.bili_live.clone())
        .collect()
}
