use super::state::{cluster_state_read, cluster_state_write, ClusterState};
use super::types::*;
use crate::config::Config;
use crate::storage::Store;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io;
use std::sync::Arc;

const RECORD: &str = "cluster-handoff";
pub(crate) const MODE_PROTOCOL: u8 = 1;
static SAVE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionStamp {
    pub node_id: String,
    pub boot_id: String,
    pub epoch: u64,
    pub publisher_generation: u64,
    pub owner: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModePrecondition {
    pub execution: ExecutionStamp,
    pub request_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeReceipt {
    pub precondition: ModePrecondition,
    pub active: bool,
    pub fingerprint: String,
    pub completed_epoch: u64,
    pub completed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExecutionSnapshot {
    pub stamp: ExecutionStamp,
    pub held: bool,
    pub receipt: Option<ModeReceipt>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Recovery {
    node_id: String,
    owner: Option<String>,
    pending: Vec<String>,
    held: bool,
    owed: Vec<String>,
    #[serde(default)]
    monitor_source: Option<String>,
    #[serde(default)]
    monitor_revision: Option<u64>,
    toggles: Option<MonitorToggleState>,
    targets: Option<ChannelTargetState>,
    prepared: Option<Prepared>,
    epoch: u64,
    operation: Option<ModeReceipt>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Prepared {
    pub source: String,
    pub target: String,
    pub monitored_config: serde_json::Value,
    pub toggles: MonitorToggleState,
    pub targets: ChannelTargetState,
    pub source_mode: Option<ModePrecondition>,
    pub source_preserve_drain: bool,
    pub target_mode: Option<ModePrecondition>,
    pub confirmed_sources: Vec<String>,
}

impl Recovery {
    fn capture(state: &ClusterState, node_id: &str) -> Self {
        Self {
            node_id: node_id.to_owned(),
            owner: state.active_owner.clone(),
            pending: state.pending_handoffs.clone(),
            held: state.local_execution_held,
            owed: state.unconfirmed_demotions.clone(),
            monitor_source: state.last_known_active_node.clone(),
            monitor_revision: state.last_known_active_revision,
            toggles: state.last_known_active_toggles.clone(),
            targets: state.last_known_active_channel_targets.clone(),
            prepared: state.prepared_handoff.clone(),
            epoch: state.execution_epoch,
            operation: state.node_mode_receipt.clone(),
        }
    }
}

pub(crate) fn checkpoint_current(state: &ClusterState, cfg: &Config) -> bool {
    state.handoff_checkpoint.as_ref().is_none_or(|saved| {
        saved.node_id == cfg.cluster.node_id
            && saved.owner == state.active_owner
            && saved.pending == state.pending_handoffs
            && saved.held == state.local_execution_held
            && saved.owed == state.unconfirmed_demotions
            && saved.monitor_source == state.last_known_active_node
            && saved.monitor_revision == state.last_known_active_revision
            && saved.toggles == state.last_known_active_toggles
            && saved.targets == state.last_known_active_channel_targets
            && saved.prepared == state.prepared_handoff
            && saved.epoch == state.execution_epoch
            && saved.operation == state.node_mode_receipt
    })
}

pub(crate) fn execution_committed(state: &ClusterState, cfg: &Config) -> bool {
    match &state.handoff_checkpoint {
        Some(saved) => {
            saved.node_id == cfg.cluster.node_id
                && saved.owner == state.active_owner
                && saved.pending == state.pending_handoffs
                && saved.held == state.local_execution_held
        }
        None => !state.handoff_persistence_required,
    }
}

pub(crate) fn execution_stamp(state: &ClusterState, node_id: &str) -> ExecutionStamp {
    ExecutionStamp {
        node_id: node_id.to_owned(),
        boot_id: crate::runtime::restart::status().boot_id,
        epoch: state.execution_epoch,
        publisher_generation: state.publisher_generation,
        owner: state.active_owner.clone(),
    }
}

pub(crate) fn snapshot(cfg: &Config) -> ExecutionSnapshot {
    let state = cluster_state_read();
    ExecutionSnapshot {
        stamp: execution_stamp(&state, &cfg.cluster.node_id),
        held: state.local_execution_held && execution_committed(&state, cfg),
        receipt: state.node_mode_receipt.clone(),
    }
}

pub(crate) fn precondition(execution: ExecutionStamp) -> Result<ModePrecondition, String> {
    Ok(ModePrecondition {
        execution,
        request_id: super::peer_auth::random_id().map_err(|error| error.to_string())?,
    })
}

pub(crate) fn select_precondition(
    previous: Option<&ModePrecondition>,
    execution: ExecutionStamp,
    receipt: Option<&ModeReceipt>,
) -> Result<ModePrecondition, String> {
    if let Some(previous) = previous.filter(|previous| {
        previous.execution == execution
            || receipt.is_some_and(|receipt| {
                receipt.precondition == **previous
                    && (!receipt.active || receipt.completed_epoch == execution.epoch)
            })
    }) {
        return Ok(previous.clone());
    }
    precondition(execution)
}

pub(crate) fn fingerprint(payload: &ClusterApplyNodeModeRequest) -> Result<String, String> {
    let value = serde_json::to_value(payload).map_err(|error| error.to_string())?;
    Ok(format!(
        "{:x}",
        Sha256::digest(super::version::canonical_json(&value))
    ))
}

pub(crate) fn confirmed_stopped(node: &ClusterNodeSnapshot) -> bool {
    !node.ffmpeg_running
        && node.execution.as_ref().is_some_and(|execution| {
            execution.held
                && execution.stamp.node_id == node.node_id
                && execution
                    .receipt
                    .as_ref()
                    .is_some_and(|receipt| receipt.completed && !receipt.active)
        })
}

pub(crate) fn confirmed_monitor_owner(node: &ClusterNodeSnapshot) -> bool {
    node.execution.as_ref().is_some_and(|execution| {
        !execution.held
            && execution.stamp.node_id == node.node_id
            && execution.stamp.owner.as_deref() == Some(node.node_id.as_str())
            && (node.ffmpeg_running
                || execution.receipt.as_ref().is_some_and(|receipt| {
                    receipt.active
                        && receipt.completed
                        && receipt.completed_epoch == execution.stamp.epoch
                }))
    })
}

pub(crate) fn monitor_source<'a>(state: &'a ClusterState, target: &str) -> Option<&'a str> {
    state
        .prepared_handoff
        .as_ref()
        .filter(|prepared| prepared.target == target)
        .map(|prepared| prepared.source.as_str())
        .or(state.last_known_active_node.as_deref())
}

pub(crate) fn validate_request(
    state: &ClusterState,
    cfg: &Config,
    payload: &ClusterApplyNodeModeRequest,
) -> Result<bool, String> {
    if payload.active && !cfg.cluster.can_restream(&cfg.cluster.node_id) {
        return Err("本节点仅用于录像投稿，不能启用转播".into());
    }
    let fingerprint = fingerprint(payload)?;
    if let Some(receipt) = state.node_mode_receipt.as_ref().filter(|receipt| {
        receipt.precondition == payload.precondition
            && receipt.active == payload.active
            && receipt.fingerprint == fingerprint
    }) {
        if !receipt.completed
            && state.local_execution_held
            && (!payload.active || state.execution_epoch == receipt.completed_epoch)
        {
            return Ok(false);
        }
        let still_applied = if payload.active {
            !state.local_execution_held
                && state.pending_handoffs.is_empty()
                && state.active_owner.as_deref() == Some(cfg.cluster.node_id.as_str())
                && state.execution_epoch == receipt.completed_epoch
        } else {
            state.local_execution_held
        };
        if receipt.completed && still_applied {
            return Ok(true);
        }
    }
    if payload.precondition.execution != execution_stamp(state, &cfg.cluster.node_id)
        || payload.precondition.request_id.is_empty()
    {
        return Err("拒绝过期节点模式更新：执行代际已变化".into());
    }
    Ok(false)
}

pub(crate) async fn initialize() -> Result<(), String> {
    cluster_state_write().handoff_persistence_required = true;
    tokio::task::spawn_blocking(|| {
        let store = crate::storage::global().map_err(|error| error.to_string())?;
        let cfg = store
            .read("config.json")
            .map_err(|error| error.to_string())?;
        let Some(cfg) = cfg else {
            return Ok(());
        };
        let cfg: Config = serde_json::from_value(cfg.value).map_err(|error| error.to_string())?;
        if !cfg.cluster.enabled {
            return Ok(());
        }
        let mut state = cluster_state_write();
        restore(&store, &mut state, &cfg).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(crate) async fn reconcile_startup() -> Result<(), String> {
    let cfg = match crate::config::load_config().await {
        Ok(cfg) => cfg,
        Err(_) => return Ok(()),
    };
    if !cfg.cluster.enabled {
        return Ok(());
    }
    {
        let mut state = cluster_state_write();
        #[cfg(target_os = "linux")]
        if state.restart_continuation.is_some() {
            return Ok(());
        }
        let local_plan = startup_monitor_plan(&state, &cfg);
        for peer in &cfg.cluster.peers {
            if !state.pending_handoffs.contains(&peer.node_id) {
                state.pending_handoffs.push(peer.node_id.clone());
            }
        }
        if state
            .node_mode_receipt
            .as_ref()
            .is_some_and(|receipt| receipt.active)
        {
            state.node_mode_receipt = None;
            state.execution_epoch = state.execution_epoch.wrapping_add(1);
        }
        if let Some((toggles, targets)) = local_plan.filter(|_| state.prepared_handoff.is_none()) {
            state.prepared_handoff = Some(Prepared {
                source: cfg.cluster.node_id.clone(),
                target: cfg.cluster.node_id.clone(),
                monitored_config: serde_json::to_value(
                    super::version::monitored_config_from_config(&cfg),
                )
                .map_err(|error| error.to_string())?,
                toggles,
                targets,
                source_mode: None,
                source_preserve_drain: true,
                target_mode: None,
                confirmed_sources: state.pending_handoffs.clone(),
            });
        }
    }
    persist(&cfg).await
}

fn startup_monitor_plan(
    state: &ClusterState,
    cfg: &Config,
) -> Option<(MonitorToggleState, ChannelTargetState)> {
    if state
        .active_owner
        .as_deref()
        .is_some_and(|owner| owner != cfg.cluster.node_id)
        || state
            .last_known_active_node
            .as_deref()
            .is_some_and(|owner| owner != cfg.cluster.node_id)
    {
        return None;
    }
    let known_local = state.last_known_active_node.as_deref() == Some(cfg.cluster.node_id.as_str());
    if state
        .node_mode_receipt
        .as_ref()
        .is_some_and(|receipt| !receipt.active)
    {
        return known_local
            .then(|| {
                Some((
                    state.last_known_active_toggles.clone()?,
                    state.last_known_active_channel_targets.clone()?,
                ))
            })
            .flatten();
    }
    let toggles = monitor_toggle_state_from_config(cfg);
    (known_local
        || monitor_toggles_any_enabled(&toggles)
        || state
            .node_mode_receipt
            .as_ref()
            .is_some_and(|receipt| receipt.active && receipt.completed))
    .then(|| (toggles, channel_target_state_from_config(cfg)))
}

#[cfg(all(target_os = "linux", any(test, not(feature = "tauri-build"))))]
pub(crate) fn at_idle_exec<T>(
    cfg: Option<&Config>,
    execute: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let state = cluster_state_read();
    if cfg.is_some_and(|cfg| {
        !checkpoint_current(&state, cfg) || !crate::config::config_is_current(cfg)
    }) {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "交接状态已变化，程序重启已取消",
        ));
    }
    let result = execute();
    drop(state);
    result
}

fn restore(store: &Store, state: &mut ClusterState, cfg: &Config) -> io::Result<()> {
    if state.handoff_checkpoint.is_some() {
        return Ok(());
    }
    let saved: Option<Recovery> = store
        .read(RECORD)?
        .map(|document| serde_json::from_value(document.value))
        .transpose()
        .map_err(io::Error::other)?;
    if let Some(saved) = saved {
        if saved.node_id != cfg.cluster.node_id {
            return Err(io::Error::other("交接恢复记录的节点身份不符"));
        }
        state.set_active_owner(saved.owner.clone());
        state.pending_handoffs = saved.pending.clone();
        state.local_execution_held = saved.held;
        state.unconfirmed_demotions = saved.owed.clone();
        state.prepared_handoff = saved.prepared.clone();
        state.execution_epoch = saved.epoch;
        state.node_mode_receipt = saved.operation.clone();
        state.last_known_active_node = saved.monitor_source.clone();
        state.last_known_active_revision = saved.monitor_revision;
        state.last_known_active_toggles = saved.toggles.clone();
        state.last_known_active_channel_targets = saved.targets.clone();
        state.handoff_checkpoint = Some(saved);
    } else {
        let saved = Recovery::capture(state, &cfg.cluster.node_id);
        store.write(
            RECORD,
            serde_json::to_value(&saved).map_err(io::Error::other)?,
        )?;
        state.handoff_checkpoint = Some(saved);
    }
    Ok(())
}

pub(crate) async fn persist(cfg: &Config) -> Result<(), String> {
    let _guard = SAVE_LOCK.lock().await;
    let saved = {
        let state = cluster_state_read();
        if checkpoint_current(&state, cfg) {
            return Ok(());
        }
        Recovery::capture(&state, &cfg.cluster.node_id)
    };
    let store = crate::storage::global().map_err(|error| error.to_string())?;
    save(store, saved.clone()).await?;
    cluster_state_write().handoff_checkpoint = Some(saved);
    super::fencing::notify_monitoring_changed();
    Ok(())
}

async fn save(store: Arc<Store>, saved: Recovery) -> Result<(), String> {
    tokio::task::spawn_blocking(move || {
        store.write(
            RECORD,
            serde_json::to_value(saved).map_err(io::Error::other)?,
        )
    })
    .await
    .map_err(|error| error.to_string())?
    .map(|_| ())
    .map_err(|error| error.to_string())
}

#[cfg(all(test, target_os = "linux"))]
mod process_tests;
#[cfg(test)]
mod tests;
