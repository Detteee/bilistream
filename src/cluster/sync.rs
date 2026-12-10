//! Monitored-config push/apply, node-mode handoff, and toggle cache.

use super::election::{configured_node_ids, node_is_eligible};
use super::fencing::local_monitoring_allowed;
use super::node_mode::{apply_cluster_node_mode_locally, validate_mode_ack};
use super::state::{
    cluster_control_timeout, cluster_state_read, cluster_state_write, cluster_switch_lock,
    now_secs, ClusterState,
};
use super::status::{current_active_owner, force_failover, merge_cluster_status_from_direct_peer};
use super::types::*;
use super::version::{
    monitored_config_from_config, monitored_config_integrity_version_from_payload,
};
use crate::config::{load_config, save_config, Config};
use crate::logging::{safe_diagnostic, safe_text};
use crate::plugins::set_config_updated;
use crate::webui::state::refresh_status_cache_config_from;
use futures_util::future::join_all;
use std::sync::Arc;
#[cfg(test)]
use std::sync::Mutex;
use std::time::Duration;

pub(crate) static SETTINGS_PEER_SYNC: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(test)]
static HANDOFF_MEMBERSHIP_STORE: Mutex<Option<Arc<crate::storage::Store>>> = Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_handoff_membership_store(store: Option<Arc<crate::storage::Store>>) {
    *HANDOFF_MEMBERSHIP_STORE.lock().unwrap_or_else(|poisoned| {
        tracing::warn!("检测到 Poisoned 锁，已强制恢复交接成员表");
        poisoned.into_inner()
    }) = store;
}

fn handoff_membership_store() -> Result<Arc<crate::storage::Store>, String> {
    #[cfg(test)]
    if let Some(store) = HANDOFF_MEMBERSHIP_STORE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
    {
        return Ok(store);
    }
    crate::storage::global().map_err(|e| format!("无法读取成员停机证明：{e}"))
}

pub fn cluster_sync_config_from_config(cfg: &Config) -> ClusterSyncConfigRequest {
    let monitored_config = monitored_config_from_config(cfg);
    let config_version = monitored_config_integrity_version_from_payload(&monitored_config);
    let state = cluster_state_read();
    ClusterSyncConfigRequest {
        execution: super::handoff::execution_stamp(&state, &cfg.cluster.node_id),
        mode_receipt: state.node_mode_receipt.clone(),
        pending_handoffs: state.pending_handoffs.clone(),
        monitored_config,
        config_version,
    }
}

pub async fn apply_monitor_toggle_state(payload: MonitorToggleState) -> Result<(), String> {
    let mut cfg = crate::config::load_config()
        .await
        .map_err(|e| e.to_string())?;
    apply_monitor_toggle_state_to_config(&mut cfg, &payload);
    save_config(&mut cfg).await.map_err(|e| e.to_string())?;
    refresh_status_cache_config_from(&cfg);
    apply_danmaku_command_runtime_state(payload.enable_danmaku_command).await;
    if monitor_toggles_any_enabled(&payload)
        || current_active_owner().as_deref() == Some(cfg.cluster.node_id.as_str())
    {
        cache_active_monitor_state_from_owner(
            &cfg.cluster.node_id,
            Some(crate::config::config_data_revision(&cfg)),
            &payload,
            Some(&channel_target_state_from_config(&cfg)),
        );
    }
    set_config_updated();
    Ok(())
}

pub fn cache_active_monitor_state_from_owner(
    node_id: &str,
    revision: Option<u64>,
    toggles: &MonitorToggleState,
    channel_targets: Option<&ChannelTargetState>,
) {
    let mut state = cluster_state_write();
    if state.active_owner.as_deref() == Some(node_id) {
        cache_active_monitor_state(&mut state, node_id, revision, toggles, channel_targets);
    }
}

pub fn cache_active_monitor_state_from_peer(
    node_id: &str,
    revision: Option<u64>,
    toggles: MonitorToggleState,
    channel_targets: Option<ChannelTargetState>,
) -> bool {
    let mut state = cluster_state_write();
    if state.active_owner.as_deref() != Some(node_id) {
        return false;
    }
    cache_active_monitor_state(
        &mut state,
        node_id,
        revision,
        &toggles,
        channel_targets.as_ref(),
    )
}

pub(crate) fn cache_active_monitor_state(
    state: &mut ClusterState,
    node_id: &str,
    revision: Option<u64>,
    toggles: &MonitorToggleState,
    channel_targets: Option<&ChannelTargetState>,
) -> bool {
    if state.last_known_active_node.as_deref() == Some(node_id)
        && state.last_known_active_revision.is_some()
        && revision < state.last_known_active_revision
    {
        return false;
    }
    if state.last_known_active_node.as_deref() != Some(node_id) {
        state.last_known_active_channel_targets = None;
    }
    state.last_known_active_node = Some(node_id.to_owned());
    state.last_known_active_revision = revision;
    state.last_known_active_toggles = Some(toggles.clone());
    if let Some(targets) = channel_targets {
        state.last_known_active_channel_targets = Some(targets.clone());
    }
    true
}

pub async fn push_active_monitor_state_to_peers(cfg: &Config) -> Result<usize, String> {
    if !cfg.cluster.enabled {
        return Ok(0);
    }

    if !local_monitoring_allowed(cfg) {
        return Ok(0);
    }

    let toggles = monitor_toggle_state_from_config(cfg);
    let channel_targets = channel_target_state_from_config(cfg);
    cache_active_monitor_state_from_owner(
        &cfg.cluster.node_id,
        Some(crate::config::config_data_revision(cfg)),
        &toggles,
        Some(&channel_targets),
    );
    super::handoff::persist(cfg).await?;

    let request = ClusterActiveMonitorStateRequest {
        sender_node_id: cfg.cluster.node_id.clone(),
        monitor_toggles: toggles,
        monitor_revision: Some(crate::config::config_data_revision(cfg)),
        channel_targets: Some(channel_targets),
    };
    let timeout = cluster_control_timeout(cfg);

    let tasks = cfg
        .cluster
        .peers
        .iter()
        .filter(|peer| peer.node_id != cfg.cluster.node_id)
        .map(|peer| push_active_monitor_state_to_peer(cfg, peer, &request, timeout));
    summarize_peer_push_results(join_all(tasks).await, "部分节点监控开关缓存失败")
}

pub(crate) async fn push_active_monitor_state_to_peer(
    cfg: &Config,
    peer: &crate::config::ClusterPeer,
    request: &ClusterActiveMonitorStateRequest,
    timeout: Duration,
) -> Result<(), String> {
    let envelope: PeerApiResponse<ClusterStatus> = super::peer_call::call(
        cfg,
        &peer.node_id,
        super::peer_call::routes::CACHE_MONITOR_STATE,
        Some(request),
        timeout,
    )
    .await
    .map_err(|e| format!("节点 {} 缓存监控开关失败：{}", peer.node_id, e))?;
    if !envelope.success {
        return Err(format!(
            "节点 {} 缓存监控开关失败：{}",
            peer.node_id,
            envelope.message.unwrap_or_else(|| "缓存被拒绝".to_string())
        ));
    }
    if let Some(status) = envelope.data {
        merge_cluster_status_from_direct_peer(status, &peer.node_id, cfg)
            .map_err(|e| format!("{} {}", peer.node_id, e))?;
    }
    Ok(())
}

pub(crate) fn summarize_peer_push_results(
    results: Vec<Result<(), String>>,
    partial_failure_prefix: &str,
) -> Result<usize, String> {
    let mut synced = 0usize;
    let mut errors = Vec::new();
    for result in results {
        match result {
            Ok(()) => synced += 1,
            Err(e) => errors.push(e),
        }
    }

    if errors.is_empty() {
        Ok(synced)
    } else if synced > 0 {
        Err(format!(
            "{}（{} 成功）：{}",
            partial_failure_prefix,
            synced,
            errors.join("; ")
        ))
    } else {
        Err(errors.join("; "))
    }
}

pub(crate) fn apply_node_mode_config_state(
    cfg: &mut Config,
    channel_targets: Option<&ChannelTargetState>,
    monitor_toggles: Option<&MonitorToggleState>,
) {
    if let Some(channel_targets) = channel_targets {
        apply_channel_target_state_to_config(cfg, channel_targets);
    }
    if let Some(monitor_toggles) = monitor_toggles {
        apply_monitor_toggle_state_to_config(cfg, monitor_toggles);
    }
}

pub(crate) async fn apply_danmaku_command_runtime_state(enabled: bool) {
    crate::plugins::enable_danmaku_commands(enabled);
    if enabled {
        if !crate::plugins::is_danmaku_running() {
            crate::plugins::run_danmaku();
        }
    } else if crate::plugins::is_danmaku_running() {
        crate::plugins::stop_danmaku().await;
    }
}

pub async fn sync_monitored_config_after_change() -> String {
    sync_current_monitored_config(Arc::new(|| true)).await
}

pub(crate) async fn sync_current_monitored_config(
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> String {
    let _serial = SETTINGS_PEER_SYNC.lock().await;
    if !current() {
        return "；后续同步已取消".into();
    }
    let cfg = match load_config().await {
        Ok(cfg) => cfg,
        Err(_) => return "；同步未完成：配置不可用".into(),
    };
    if !cfg.cluster.enabled || !cfg.cluster.sync_monitored_channels {
        return String::new();
    }
    match push_monitored_config_guarded(&cfg, current.as_ref()).await {
        Ok(count) => format!("；已同步到 {count} 个节点"),
        Err(error) => format!("；集群同步未完成：{}", safe_diagnostic(&error)),
    }
}

pub async fn apply_monitored_config(payload: MonitoredConfig) -> Result<(), String> {
    let mut cfg = crate::config::load_config()
        .await
        .map_err(|e| e.to_string())?;

    let channels = payload.channels_json.clone();
    let areas = payload.areas_json.clone();
    apply_monitored_config_to_config(&mut cfg, payload);
    crate::config::save_config_with_channels(&mut cfg, channels.is_some(), move |tx| {
        for (name, value) in [("channels.json", channels), ("areas.json", areas)] {
            if let Some(value) = value {
                crate::storage::validate_document(name, &value)?;
                tx.write(name, value)?;
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?;
    refresh_status_cache_config_from(&cfg);
    crate::webui::state::request_status_refresh();

    set_config_updated();
    Ok(())
}

pub(crate) fn apply_monitored_config_to_config(cfg: &mut Config, payload: MonitoredConfig) {
    let channels = payload.channels_json.clone();
    // Monitor toggles are per-node runtime state, not shared configuration:
    // only the active node runs monitors, so a pushed config must never flip
    // them on a standby. Channel targets below are shared, so a standby can
    // take over the same channel on failover.
    let local_enable_danmaku_command = cfg.bililive.enable_danmaku_command;
    let local_enable_youtube_monitor = cfg.enable_youtube_monitor;
    let local_enable_twitch_monitor = cfg.enable_twitch_monitor;
    let local_youtube_enable_monitor = cfg.youtube.enable_monitor;
    let local_twitch_enable_monitor = cfg.twitch.enable_monitor;
    let local_priority_channel_enabled = cfg.priority_channel.enabled;
    let local_priority_channel_auto_restart = cfg.priority_channel.auto_restart;
    cfg.interval = payload.interval;
    cfg.auto_stop_after_source_end = payload.auto_stop_after_source_end;
    cfg.auto_stop_threshold_hours = payload.auto_stop_threshold_hours;
    cfg.auto_cover = payload.auto_cover;
    cfg.enable_anti_collision = payload.enable_anti_collision;
    cfg.anti_collision_list = payload.anti_collision_list;
    let youtube_cookies_file = cfg.youtube.cookies_file.clone();
    let youtube_cookies_browser = cfg.youtube.cookies_from_browser.clone();
    let youtube_proxy = cfg.youtube.proxy.clone();
    let deno_path = cfg.youtube.deno_path.clone();
    let twitch_proxy = cfg.twitch.proxy.clone();
    cfg.youtube = payload.youtube;
    cfg.twitch = payload.twitch;
    cfg.youtube.cookies_file = youtube_cookies_file;
    cfg.youtube.cookies_from_browser = youtube_cookies_browser;
    cfg.youtube.proxy = youtube_proxy;
    cfg.youtube.deno_path = deno_path;
    cfg.twitch.proxy = twitch_proxy;
    cfg.priority_channel = payload.priority_channel;
    cfg.niconico.channel_name = payload.niconico_channel_name;
    cfg.niconico.channel_id = payload.niconico_channel_id;
    cfg.niconico.live_id = payload.niconico_live_id;
    cfg.niconico.area_v2 = payload.niconico_area_v2;
    cfg.warning_hold_exempt = payload.warning_hold_exempt;
    // A pushed list never keeps an identity the pushed roster no longer has,
    // and a peer's unknown reason ids are ignored (only the API rejects them).
    crate::plugins::warning_exempt::retain_known_channels(
        &mut cfg.warning_hold_exempt,
        channels.as_ref(),
    );
    cfg.warning_hold_exempt_reasons =
        crate::plugins::warning_exempt::split_reason_ids(payload.warning_hold_exempt_reasons).0;
    cfg.warning_hold_exempt_all_low_risk = payload.warning_hold_exempt_all_low_risk;

    cfg.bililive.enable_danmaku_command = local_enable_danmaku_command;
    cfg.enable_youtube_monitor = local_enable_youtube_monitor;
    cfg.enable_twitch_monitor = local_enable_twitch_monitor;
    cfg.youtube.enable_monitor = local_youtube_enable_monitor;
    cfg.twitch.enable_monitor = local_twitch_enable_monitor;
    cfg.priority_channel.enabled = local_priority_channel_enabled;
    cfg.priority_channel.auto_restart = local_priority_channel_auto_restart;
    if let Some(channels) = channels {
        crate::config::update_priority_channel_from_value(cfg, &channels);
    } else {
        crate::config::update_priority_channel_from_channels(cfg);
    }
}

pub async fn push_monitored_config_to_peers(cfg: &Config) -> Result<usize, String> {
    push_monitored_config_guarded(cfg, &|| true).await
}

async fn push_monitored_config_guarded(
    cfg: &Config,
    current: &(dyn Fn() -> bool + Send + Sync),
) -> Result<usize, String> {
    if !cfg.cluster.enabled || !cfg.cluster.sync_monitored_channels {
        return Err("集群配置同步未启用".to_string());
    }

    let request = cluster_sync_config_from_config(cfg);
    let timeout = cluster_control_timeout(cfg);

    let tasks = cfg
        .cluster
        .peers
        .iter()
        .filter(|peer| peer.node_id != cfg.cluster.node_id)
        .map(|peer| push_monitored_config_to_peer_guarded(cfg, peer, &request, timeout, current));
    summarize_peer_push_results(join_all(tasks).await, "部分节点监控频道配置同步失败")
}

async fn push_monitored_config_to_peer_guarded(
    cfg: &Config,
    peer: &crate::config::ClusterPeer,
    request: &ClusterSyncConfigRequest,
    timeout: Duration,
    current: &(dyn Fn() -> bool + Send + Sync),
) -> Result<(), String> {
    if !current() {
        return Err(format!("{} 同步权限已变化", peer.node_id));
    }
    require_storage_sync_capability(cfg, peer, timeout).await?;
    if !current() {
        return Err(format!("{} 同步权限已变化", peer.node_id));
    }
    let mut request = request.clone();
    super::version::sanitize_local_source_settings(&mut request.monitored_config);
    request.config_version =
        monitored_config_integrity_version_from_payload(&request.monitored_config);
    let envelope: PeerApiResponse<ClusterStatus> = super::peer_call::call(
        cfg,
        &peer.node_id,
        super::peer_call::routes::SYNC_CONFIG,
        Some(&request),
        timeout,
    )
    .await
    .map_err(|e| format!("{} {}", peer.node_id, e))?;
    if !envelope.success {
        return Err(format!(
            "{} {}",
            peer.node_id,
            envelope.message.unwrap_or_else(|| "同步被拒绝".to_string())
        ));
    }
    if let Some(status) = envelope.data {
        merge_cluster_status_from_direct_peer(status, &peer.node_id, cfg)
            .map_err(|e| format!("{} {}", peer.node_id, e))?;
    }
    Ok(())
}

async fn require_storage_sync_capability(
    cfg: &Config,
    peer: &crate::config::ClusterPeer,
    timeout: Duration,
) -> Result<(), String> {
    let response = super::peer_call::send_ordinary(
        cfg,
        &peer.node_id,
        super::peer_call::routes::CAPABILITIES,
        Vec::new(),
        timeout,
    )
    .await
    .map_err(|_| format!("{} 暂不可达", peer.node_id))?;
    if !(200..300).contains(&response.status) {
        return Err(format!(
            "{} 需要升级后才能同步配置（本机凭据保护）",
            peer.node_id
        ));
    }
    let body: serde_json::Value = serde_json::from_slice(&response.body)
        .map_err(|_| format!("{} 同步能力响应无效", peer.node_id))?;
    if body
        .get("config_sync")
        .and_then(|v| v.as_u64())
        .unwrap_or(0)
        < 2
    {
        return Err(format!("{} 需要升级后才能同步配置", peer.node_id));
    }
    if body
        .get("node_mode_version")
        .and_then(|value| value.as_u64())
        != Some(u64::from(super::handoff::MODE_PROTOCOL))
    {
        return Err(format!(
            "{} 不支持当前交接协议，停止交接前请先升级该节点",
            peer.node_id
        ));
    }
    let store = handoff_membership_store().map_err(|_| "弹幕账号状态暂不可用".to_string())?;
    let (bot, _) = crate::danmaku_bot::account::load(&store)
        .map_err(|_| "弹幕账号状态暂不可用".to_string())?;
    let (policy, _) =
        crate::danmaku_bot::policy::load(&store).map_err(|_| "弹幕助手设置暂不可用".to_string())?;
    if (bot.login.is_some() || policy.enabled || policy.live_view)
        && body.get("danmaku_bot_version").and_then(|v| v.as_u64())
            != Some(u64::from(crate::danmaku_bot::PROTOCOL_VERSION))
    {
        return Err(format!("{} 需要升级后才能接管弹幕机器人账号", peer.node_id));
    }
    Ok(())
}

pub(crate) struct SourceConfigSnapshot {
    payload: ClusterSyncConfigRequest,
    toggle_state_authoritative: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum HandoffStage {
    #[default]
    Prepare,
    StopSource,
    EnableTarget,
    ConfirmOwner,
}

impl HandoffStage {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Prepare => "准备交接",
            Self::StopSource => "确认源停播",
            Self::EnableTarget => "启用目标",
            Self::ConfirmOwner => "确认所选节点",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SourceStopEvidence {
    #[default]
    Pending,
    Confirmed,
    MembershipProof,
    Unconfirmed,
}

impl SourceStopEvidence {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Pending => "本轮尚未确认",
            Self::Confirmed => "已确认",
            Self::MembershipProof => "已验证成员停机证明",
            Self::Unconfirmed => "本次未确认，已超过自隔离时限",
        }
    }
}

/// Observations only: never consulted by the handoff's decisions or retries.
/// The heartbeat owns the callback and its bounded, process-local episode.
#[derive(Clone, Debug)]
pub(crate) enum HandoffProgress {
    Source(String),
    Stage(HandoffStage),
    ConfigFallback(String),
    SourceStopped(SourceStopEvidence),
    FailedRequest(NodeModeError),
    FailedStage(NodeModeError),
}

pub(crate) type HandoffObserver = Arc<dyn Fn(HandoffProgress) + Send + Sync>;

struct HandoffControl<'a> {
    automatic: bool,
    observer: Option<&'a HandoffObserver>,
    request: Option<&'a ClusterHandoffRequest>,
}

struct PendingHandoffSelection {
    target: String,
    epoch: u64,
}

impl Drop for PendingHandoffSelection {
    fn drop(&mut self) {
        let mut state = cluster_state_write();
        if state.execution_epoch == self.epoch
            && state.forced_owner.as_deref() == Some(self.target.as_str())
            && state.local_execution_held
        {
            state.forced_owner = None;
        }
    }
}

fn observe_handoff(observer: Option<&HandoffObserver>, progress: HandoffProgress) {
    if let Some(observer) = observer {
        observer(progress);
    }
}

pub async fn finalize_cluster_node_switch(
    cfg: &Config,
    before: &ClusterStatus,
    source_node_id: &str,
    target_node_id: &str,
    preserve_source_drain: bool,
) -> Result<(), String> {
    finalize_cluster_node_switch_with(
        cfg,
        before,
        source_node_id,
        target_node_id,
        preserve_source_drain,
        false,
    )
    .await
}

/// `automatic`: the heartbeat's failover, which may take over from a source
/// that cannot be reached (`may_take_over_unconfirmed`). Panel switches pass
/// false and always need the source's confirmation.
pub(crate) async fn finalize_cluster_node_switch_with(
    cfg: &Config,
    before: &ClusterStatus,
    source_node_id: &str,
    target_node_id: &str,
    preserve_source_drain: bool,
    automatic: bool,
) -> Result<(), String> {
    finalize_cluster_node_switch_observed(
        cfg,
        before,
        source_node_id,
        target_node_id,
        preserve_source_drain,
        automatic,
        None,
    )
    .await
}

pub(crate) async fn finalize_cluster_node_switch_observed(
    cfg: &Config,
    before: &ClusterStatus,
    source_node_id: &str,
    target_node_id: &str,
    preserve_source_drain: bool,
    automatic: bool,
    observer: Option<HandoffObserver>,
) -> Result<(), String> {
    // Complete the ordered handoff even if the requesting HTTP client disconnects.
    let cfg = cfg.clone();
    let before = before.clone();
    let source = source_node_id.to_string();
    let target = target_node_id.to_string();
    tokio::spawn(async move {
        finalize_cluster_node_switch_inner_observed(
            &cfg,
            &before,
            &source,
            &target,
            preserve_source_drain,
            HandoffControl {
                automatic,
                observer: observer.as_ref(),
                request: None,
            },
        )
        .await
    })
    .await
    .map_err(|e| format!("集群交接任务失败：{e}"))?
}

#[cfg(test)]
pub(crate) async fn finalize_cluster_node_switch_inner(
    cfg: &Config,
    before: &ClusterStatus,
    source_node_id: &str,
    target_node_id: &str,
    preserve_source_drain: bool,
    automatic: bool,
) -> Result<(), String> {
    finalize_cluster_node_switch_inner_observed(
        cfg,
        before,
        source_node_id,
        target_node_id,
        preserve_source_drain,
        HandoffControl {
            automatic,
            observer: None,
            request: None,
        },
    )
    .await
}

pub(crate) async fn coordinate_cluster_handoff(
    payload: ClusterHandoffRequest,
) -> Result<ClusterStatus, String> {
    tokio::spawn(async move {
        let cfg = load_config().await.map_err(|error| error.to_string())?;
        let before = super::status::get_cluster_status_for_config(&cfg).await;
        finalize_cluster_node_switch_inner_observed(
            &cfg,
            &before,
            &payload.source_node_id,
            &cfg.cluster.node_id,
            payload.preserve_source_drain,
            HandoffControl {
                automatic: payload.automatic,
                observer: None,
                request: Some(&payload),
            },
        )
        .await?;
        super::status::get_cluster_status().await
    })
    .await
    .map_err(|error| format!("集群交接任务失败：{error}"))?
}

async fn finalize_cluster_node_switch_inner_observed(
    cfg: &Config,
    before: &ClusterStatus,
    source_node_id: &str,
    target_node_id: &str,
    preserve_source_drain: bool,
    control: HandoffControl<'_>,
) -> Result<(), String> {
    let HandoffControl {
        automatic,
        observer,
        request,
    } = control;
    if target_node_id != cfg.cluster.node_id {
        return delegate_handoff(
            cfg,
            source_node_id,
            target_node_id,
            preserve_source_drain,
            automatic,
        )
        .await;
    }
    let _switch_guard = cluster_switch_lock().lock().await;
    let (mut pending_sources, mut transition_epoch, running_target) = {
        let mut state = cluster_state_write();
        let running_target = state.active_owner.as_deref() == Some(target_node_id)
            && !state.local_execution_held
            && super::handoff::execution_committed(&state, cfg)
            && state.node_mode_receipt.as_ref().is_some_and(|receipt| {
                receipt.active
                    && receipt.completed
                    && receipt.completed_epoch == state.execution_epoch
            });
        if let Some(request) = request {
            if request.execution != super::handoff::execution_stamp(&state, &cfg.cluster.node_id) {
                return Err("拒绝过期交接协调请求：执行代际已变化".into());
            }
            for source in &request.pending_sources {
                if source != target_node_id && !state.pending_handoffs.contains(source) {
                    state.pending_handoffs.push(source.clone());
                }
            }
        }
        if automatic && (state.forced_owner.is_some() || state.pending_handoffs.is_empty()) {
            return Err("取消过期自动交接：已有手动选择或交接已完成".into());
        }
        if running_target && state.pending_handoffs.is_empty() {
            return Ok(());
        }
        (
            state.pending_handoffs.clone(),
            state.execution_epoch,
            running_target,
        )
    };
    let pending_source = if running_target {
        Some(target_node_id.to_owned())
    } else {
        (automatic || source_node_id == target_node_id)
            .then(|| {
                super::handoff::monitor_source(&cluster_state_read(), target_node_id)
                    .map(str::to_owned)
            })
            .flatten()
    };
    let source_node_id = pending_source.as_deref().unwrap_or(source_node_id);
    super::handoff::persist(cfg).await?;
    observe_handoff(
        observer,
        HandoffProgress::Source(source_node_id.to_string()),
    );
    let source_stopped_by_membership =
        if !super::election::configured_node_ids(cfg).contains(source_node_id) {
            let membership = super::membership::Membership::new(handoff_membership_store()?);
            membership
                .removed_source_stopped(source_node_id)
                .map_err(|e| format!("无法验证成员停机证明：{e}"))?
        } else {
            false
        };
    let mut current_owner = current_active_owner();
    if current_owner.as_deref() != Some(source_node_id)
        && current_owner.as_deref() != Some(target_node_id)
    {
        return Err(format!(
            "取消过期集群切换：当前活跃节点为 {}，请求源/目标为 {}/{}",
            current_owner.as_deref().unwrap_or("none"),
            source_node_id,
            target_node_id
        ));
    }
    ensure_handoff_target_is_eligible(cfg, target_node_id)?;
    let mut obligations = pending_sources.clone();
    if source_node_id != target_node_id
        && !obligations.iter().any(|source| source == source_node_id)
    {
        obligations.push(source_node_id.to_owned());
    }
    if let Some(prepared) = cluster_state_read()
        .prepared_handoff
        .as_ref()
        .filter(|prepared| prepared.source == source_node_id && prepared.target == target_node_id)
    {
        for source in &prepared.confirmed_sources {
            if !obligations.contains(source) {
                obligations.push(source.clone());
            }
        }
    }
    obligations.retain(|source| source != target_node_id);
    obligations.sort();
    let (source_config, source_execution) = match export_cluster_config_classified(
        cfg,
        source_node_id,
    )
    .await
    {
        Ok(payload) => {
            let execution = Ok((payload.execution.clone(), payload.mode_receipt.clone()));
            let toggle_state_authoritative = payload
                .mode_receipt
                .as_ref()
                .map(|receipt| receipt.active && receipt.completed)
                .unwrap_or_else(|| payload.pending_handoffs.is_empty());
            (
                SourceConfigSnapshot {
                    payload,
                    toggle_state_authoritative,
                },
                execution,
            )
        }
        Err(e) => {
            let error = safe_diagnostic(&e.to_string());
            if observer.is_some() {
                observe_handoff(observer, HandoffProgress::ConfigFallback(error.clone()));
                tracing::debug!(
                    "Source config export failed for {}; using local synced config and cached active state: {}",
                    safe_text(source_node_id, 64),
                    error
                );
            } else {
                tracing::warn!(
                    "无法导出活跃节点 {} 的配置，改用本地同步配置与缓存状态：{}",
                    safe_text(source_node_id, 64),
                    error
                );
            }
            (
                SourceConfigSnapshot {
                    payload: cluster_sync_config_from_config(cfg),
                    toggle_state_authoritative: false,
                },
                Err(e),
            )
        }
    };
    let source_plan = resolve_source_monitor_plan(
        cfg,
        before,
        source_node_id,
        &source_config.payload.monitored_config,
        source_config.toggle_state_authoritative,
    );
    let mut monitored_config = source_config.payload.monitored_config;
    let mut preserve_source_drain = preserve_source_drain;
    let (source_toggles, source_channel_targets) = {
        let mut state = cluster_state_write();
        if let Some(prepared) = state
            .prepared_handoff
            .as_mut()
            .filter(|prepared| prepared.source == source_node_id)
        {
            if prepared.target != target_node_id {
                prepared.target = target_node_id.to_owned();
                prepared.source_mode = None;
                prepared.target_mode = None;
            }
            if prepared.confirmed_sources != obligations {
                prepared.target_mode = None;
                prepared.confirmed_sources = obligations.clone();
            }
            preserve_source_drain = prepared.source_preserve_drain;
            monitored_config = serde_json::from_value(prepared.monitored_config.clone())
                .map_err(|error| format!("交接配置恢复失败：{error}"))?;
            (prepared.toggles.clone(), prepared.targets.clone())
        } else {
            let (toggles, targets) =
                source_plan.ok_or("无法确认交接监控配置，保留交接等待源节点或已确认的监控状态")?;
            state.prepared_handoff = Some(super::handoff::Prepared {
                source: source_node_id.to_owned(),
                target: target_node_id.to_owned(),
                monitored_config: serde_json::to_value(&monitored_config)
                    .map_err(|error| error.to_string())?,
                toggles: toggles.clone(),
                targets: targets.clone(),
                source_mode: None,
                source_preserve_drain: preserve_source_drain,
                target_mode: None,
                confirmed_sources: obligations.clone(),
            });
            (toggles, targets)
        }
    };
    super::handoff::persist(cfg).await?;

    let _selection = {
        let mut state = cluster_state_write();
        if state.execution_epoch != transition_epoch || state.active_owner != current_owner {
            return Err("取消过期集群切换：准备期间所选节点已变化".into());
        }
        if !automatic {
            state.local_execution_held = true;
            state.forced_owner = Some(target_node_id.to_owned());
            state.set_active_owner(Some(target_node_id.to_owned()));
            for source in &obligations {
                if !state.pending_handoffs.contains(source) {
                    state.pending_handoffs.push(source.clone());
                }
            }
            transition_epoch = state.execution_epoch;
            current_owner = state.active_owner.clone();
            pending_sources = state.pending_handoffs.clone();
            Some(PendingHandoffSelection {
                target: target_node_id.to_owned(),
                epoch: transition_epoch,
            })
        } else {
            None
        }
    };
    super::handoff::persist(cfg).await?;
    stop_handoff_source(
        cfg,
        source_node_id,
        target_node_id,
        preserve_source_drain,
        automatic,
        source_stopped_by_membership,
        source_execution,
        observer,
    )
    .await?;
    for dependency in obligations
        .iter()
        .filter(|source| source.as_str() != source_node_id && source.as_str() != target_node_id)
    {
        let stopped_by_membership = if !configured_node_ids(cfg).contains(dependency.as_str()) {
            super::membership::Membership::new(handoff_membership_store()?)
                .removed_source_stopped(dependency)
                .map_err(|error| error.to_string())?
        } else {
            false
        };
        let execution = export_cluster_config_classified(cfg, dependency)
            .await
            .map(|exported| (exported.execution, exported.mode_receipt));
        stop_handoff_source(
            cfg,
            dependency,
            target_node_id,
            true,
            automatic,
            stopped_by_membership,
            execution,
            observer,
        )
        .await?;
    }

    observe_handoff(observer, HandoffProgress::Stage(HandoffStage::EnableTarget));
    {
        let state = cluster_state_read();
        if state.execution_epoch != transition_epoch
            || state.active_owner.as_deref() != current_owner.as_deref()
            || state.pending_handoffs != pending_sources
        {
            return Err("取消过期集群切换：交接期间执行代际或所选节点已变化".into());
        }
    }
    ensure_handoff_target_is_eligible(cfg, target_node_id)?;
    let (target_execution, target_receipt) = {
        let state = cluster_state_read();
        (
            super::handoff::execution_stamp(&state, target_node_id),
            state.node_mode_receipt.clone(),
        )
    };
    {
        let state = cluster_state_read();
        if state.execution_epoch != transition_epoch || state.active_owner != current_owner {
            return Err("取消过期集群切换：启用目标前所选节点已变化".into());
        }
    }
    let target_mode = {
        let mut state = cluster_state_write();
        let prepared = state
            .prepared_handoff
            .as_mut()
            .ok_or("交接准备记录已变化")?;
        let mode = super::handoff::select_precondition(
            prepared.target_mode.as_ref(),
            target_execution,
            target_receipt.as_ref(),
        )?;
        prepared.target_mode = Some(mode.clone());
        mode
    };
    super::handoff::persist(cfg).await?;
    apply_node_mode_with_retry_classified(
        cfg,
        target_node_id,
        ClusterApplyNodeModeRequest {
            precondition: target_mode,
            confirmed_sources: obligations,
            monitored_config: Some(monitored_config),
            active: true,
            restart: false,
            preserve_drain: false,
            monitor_toggles: Some(source_toggles),
            channel_targets: Some(source_channel_targets),
            expected_active_owner: Some(source_node_id.to_string()),
            handoff_target_node_id: None,
        },
        "enable_new_active",
        observer,
    )
    .await
    .map_err(|e| e.to_string())?;

    observe_handoff(observer, HandoffProgress::Stage(HandoffStage::ConfirmOwner));
    if current_active_owner().as_deref() != Some(target_node_id) {
        if cluster_state_read().execution_epoch != transition_epoch {
            return Err("取消过期集群切换：目标确认前所选节点已变化".into());
        }
        let status = force_failover(cfg, Some(target_node_id.to_string()));
        if status.active_owner.as_deref() != Some(target_node_id) {
            return Err(format!("目标节点 {} 当前不可接管", target_node_id));
        }
    }

    cluster_state_write().prepared_handoff = None;
    super::handoff::persist(cfg).await?;
    Ok(())
}

async fn delegate_handoff(
    cfg: &Config,
    source: &str,
    target: &str,
    preserve_source_drain: bool,
    automatic: bool,
) -> Result<(), String> {
    ensure_handoff_target_is_eligible(cfg, target)?;
    let target_peer = cfg
        .cluster
        .peers
        .iter()
        .find(|peer| peer.node_id == target)
        .ok_or("未找到目标节点")?;
    let (mut epoch, mut owner, mut pending) = {
        let state = cluster_state_read();
        (
            state.execution_epoch,
            state.active_owner.clone(),
            state.pending_handoffs.clone(),
        )
    };
    require_storage_sync_capability(cfg, target_peer, cluster_control_timeout(cfg)).await?;
    let exported = export_cluster_config_classified(cfg, target)
        .await
        .map_err(|error| error.to_string())?;
    let request = {
        let state = cluster_state_read();
        if state.execution_epoch != epoch {
            return Err("取消过期集群切换：委托前执行代际已变化".into());
        }
        ClusterHandoffRequest {
            execution: exported.execution,
            source_node_id: source.to_owned(),
            pending_sources: state.pending_handoffs.clone(),
            preserve_source_drain,
            automatic,
        }
    };
    let response: PeerApiResponse<ClusterStatus> = super::peer_call::call(
        cfg,
        target,
        super::peer_call::routes::HANDOFF,
        Some(&request),
        cluster_control_timeout(cfg),
    )
    .await
    .map_err(|error| error.to_string())?;
    if !response.success {
        return Err(response
            .message
            .unwrap_or_else(|| "目标节点拒绝协调交接".into()));
    }
    let status = response.data.ok_or("目标节点未返回交接状态")?;
    if status.active_owner.as_deref() != Some(target)
        || !status.nodes.iter().any(|node| {
            node.node_id == target
                && node.execution.as_ref().is_some_and(|execution| {
                    execution.stamp.node_id == target
                        && !execution.held
                        && execution.receipt.as_ref().is_some_and(|receipt| {
                            receipt.active
                                && receipt.completed
                                && receipt.completed_epoch == execution.stamp.epoch
                        })
                })
        })
    {
        return Err("目标节点未确认完成本次启用".into());
    }
    merge_cluster_status_from_direct_peer(status, target, cfg)?;
    if current_active_owner().as_deref() != Some(target) {
        if cluster_state_read().execution_epoch != epoch {
            accept_local_demotion(target, &mut epoch, &mut owner, &mut pending)?;
        }
        {
            let mut state = cluster_state_write();
            if state.execution_epoch != epoch
                || state.active_owner != owner
                || state.pending_handoffs != pending
            {
                return Err("取消过期集群切换：委托期间所选节点或交接义务已变化".into());
            }
            state.forced_owner = Some(target.to_owned());
        }
        super::status::compute_cluster_status(cfg);
    }
    super::handoff::persist(cfg).await
}

#[allow(clippy::too_many_arguments)]
async fn stop_handoff_source(
    cfg: &Config,
    source: &str,
    target: &str,
    preserve_drain: bool,
    automatic: bool,
    stopped_by_membership: bool,
    execution: Result<
        (
            super::handoff::ExecutionStamp,
            Option<super::handoff::ModeReceipt>,
        ),
        NodeModeError,
    >,
    observer: Option<&HandoffObserver>,
) -> Result<(), String> {
    if source == target {
        return Ok(());
    }
    if stopped_by_membership {
        observe_handoff(
            observer,
            HandoffProgress::SourceStopped(SourceStopEvidence::MembershipProof),
        );
        return Ok(());
    }
    observe_handoff(observer, HandoffProgress::Stage(HandoffStage::StopSource));
    let mode = {
        let mut state = cluster_state_write();
        let prepared = state
            .prepared_handoff
            .as_mut()
            .filter(|prepared| prepared.source == source && prepared.target == target);
        let previous = prepared
            .as_ref()
            .and_then(|prepared| prepared.source_mode.as_ref());
        let mode = match execution {
            Ok((execution, receipt)) => Ok(super::handoff::select_precondition(
                previous,
                execution,
                receipt.as_ref(),
            )?),
            Err(error) => previous.cloned().ok_or(error),
        };
        if let (Some(prepared), Ok(mode)) = (prepared, &mode) {
            prepared.source_mode = Some(mode.clone());
        }
        mode
    };
    super::handoff::persist(cfg).await?;
    let result = match mode {
        Ok(precondition) => {
            apply_node_mode_with_retry_classified(
                cfg,
                source,
                ClusterApplyNodeModeRequest {
                    precondition,
                    confirmed_sources: Vec::new(),
                    monitored_config: None,
                    active: false,
                    restart: false,
                    preserve_drain,
                    monitor_toggles: Some(all_monitor_toggles_off()),
                    channel_targets: None,
                    expected_active_owner: Some(source.to_owned()),
                    handoff_target_node_id: Some(target.to_owned()),
                },
                "disable_previous_active",
                observer,
            )
            .await
        }
        Err(error) => {
            observe_handoff(observer, HandoffProgress::FailedStage(error.clone()));
            Err(error)
        }
    };
    if let Err(error) = result {
        let observed = {
            let mut state = cluster_state_write();
            if !super::fencing::state_has_owner_agreement(&state, cfg, now_secs()) {
                state.unconfirmed_waits.remove(source);
                return Err(format!(
                    "源节点尚未确认停止，且目标未获多数节点确认：{error}"
                ));
            }
            let epoch = state.execution_epoch;
            let now = std::time::Instant::now();
            let wait = state
                .unconfirmed_waits
                .entry(source.to_owned())
                .or_insert((epoch, now));
            if wait.0 != epoch {
                *wait = (epoch, now);
            }
            Some(wait.1)
        };
        if !may_take_over_unconfirmed(
            automatic,
            &error,
            observed,
            std::time::Instant::now(),
            cached_stop_bound(source),
        ) || !super::fencing::local_has_fresh_quorum(cfg)
        {
            return Err(format!("源节点尚未确认停止，取消接管：{error}"));
        }
        {
            let mut state = cluster_state_write();
            if !state
                .unconfirmed_demotions
                .iter()
                .any(|owed| owed == source)
            {
                state.unconfirmed_demotions.push(source.to_owned());
            }
        }
        observe_handoff(
            observer,
            HandoffProgress::SourceStopped(SourceStopEvidence::Unconfirmed),
        );
    } else {
        observe_handoff(
            observer,
            HandoffProgress::SourceStopped(SourceStopEvidence::Confirmed),
        );
    }
    Ok(())
}

fn accept_local_demotion(
    target: &str,
    epoch: &mut u64,
    owner: &mut Option<String>,
    pending: &mut Vec<String>,
) -> Result<(), String> {
    let state = cluster_state_read();
    let receipt = state
        .node_mode_receipt
        .as_ref()
        .filter(|receipt| {
            receipt.completed
                && !receipt.active
                && state.local_execution_held
                && receipt.completed_epoch == state.execution_epoch
                && (receipt.precondition.execution.epoch == *epoch
                    || receipt.completed_epoch == *epoch)
                && (state.active_owner == *owner || state.active_owner.as_deref() == Some(target))
        })
        .ok_or("取消过期集群切换：本机停播确认已被替代")?;
    if !pending.iter().any(|source| source == target) {
        pending.push(target.to_owned());
    }
    if state.pending_handoffs != *pending {
        return Err("取消过期集群切换：本机交接义务已变化".into());
    }
    *epoch = receipt.completed_epoch;
    *owner = state.active_owner.clone();
    Ok(())
}

pub(crate) fn ensure_handoff_target_is_eligible(
    cfg: &Config,
    target_node_id: &str,
) -> Result<(), String> {
    let state = cluster_state_read();
    let configured = configured_node_ids(cfg);
    let eligible = state
        .nodes
        .get(target_node_id)
        .is_some_and(|node| node_is_eligible(node, &state, cfg, now_secs(), &configured));
    if eligible {
        Ok(())
    } else {
        Err(format!("目标节点 {} 当前不可接管", target_node_id))
    }
}

pub(crate) fn resolve_source_monitor_plan(
    cfg: &Config,
    before: &ClusterStatus,
    source_node_id: &str,
    monitored_config: &MonitoredConfig,
    monitored_config_toggles_known: bool,
) -> Option<(MonitorToggleState, ChannelTargetState)> {
    resolve_source_monitor_plan_with_cache(
        cfg,
        before,
        source_node_id,
        monitored_config,
        monitored_config_toggles_known,
        {
            let state = cluster_state_read();
            (state.last_known_active_node.as_deref() == Some(source_node_id))
                .then(|| {
                    state
                        .last_known_active_toggles
                        .clone()
                        .zip(state.last_known_active_channel_targets.clone())
                })
                .flatten()
        },
    )
}

pub(crate) fn resolve_source_monitor_plan_with_cache(
    cfg: &Config,
    before: &ClusterStatus,
    source_node_id: &str,
    monitored_config: &MonitoredConfig,
    monitored_config_toggles_known: bool,
    cached_plan: Option<(MonitorToggleState, ChannelTargetState)>,
) -> Option<(MonitorToggleState, ChannelTargetState)> {
    if source_node_id == cfg.cluster.node_id && monitored_config_toggles_known {
        return Some((
            monitor_toggle_state_from_config(cfg),
            channel_target_state_from_config(cfg),
        ));
    }

    if monitored_config_toggles_known {
        // A successful source export is the freshest view available. Heartbeat
        // snapshots and the local cache can lag behind a just-saved toggle
        // change when an operator immediately switches the active node.
        return Some((
            monitor_toggle_state_from_monitored_config(monitored_config),
            channel_target_state_from_monitored_config(monitored_config),
        ));
    }

    if cached_plan.is_some() {
        return cached_plan;
    }

    if let Some(node) = before
        .nodes
        .iter()
        .find(|node| node.node_id == source_node_id)
    {
        if super::handoff::confirmed_monitor_owner(node) && node_monitor_toggles_are_known(node) {
            return Some((node.monitor_toggles.clone(), node.channel_targets.clone()));
        }
    }

    None
}

async fn export_cluster_config_classified(
    cfg: &Config,
    node_id: &str,
) -> Result<ClusterSyncConfigRequest, NodeModeError> {
    if node_id == cfg.cluster.node_id {
        return Ok(cluster_sync_config_from_config(cfg));
    }

    let envelope: PeerApiResponse<ClusterSyncConfigRequest> = super::peer_call::call::<(), _>(
        cfg,
        node_id,
        super::peer_call::routes::EXPORT_CONFIG,
        None,
        cluster_control_timeout(cfg),
    )
    .await
    .map_err(|error| match error {
        super::peer_call::PeerCallError::Unreachable(message) => {
            NodeModeError::Unreachable(message)
        }
        super::peer_call::PeerCallError::Refused(message) => NodeModeError::Refused(message),
    })?;

    if envelope.success {
        let payload = envelope
            .data
            .ok_or_else(|| NodeModeError::Refused("源节点未返回配置".to_string()))?;
        if payload.execution.node_id != node_id {
            return Err(NodeModeError::Refused("源节点执行身份不符".into()));
        }
        cluster_state_write().unconfirmed_waits.remove(node_id);
        Ok(payload)
    } else {
        Err(NodeModeError::Refused(
            envelope
                .message
                .unwrap_or_else(|| "源节点拒绝导出配置".to_string()),
        ))
    }
}

pub(crate) fn source_fence_deadline_secs(
    cluster: &crate::config::ClusterConfig,
    stop_bound: Option<u64>,
) -> u64 {
    stop_bound.unwrap_or_else(|| {
        cluster
            .failover_timeout_secs
            .max(1)
            .saturating_add(cluster.heartbeat_interval_secs.max(1).saturating_mul(2))
            .saturating_add(5)
    })
}

pub(crate) fn cached_stop_bound(node_id: &str) -> Option<u64> {
    let store = handoff_membership_store().ok()?;
    let membership = super::membership::Membership::new(store);
    let manifest = membership.manifest().ok().flatten()?;
    let member = manifest
        .members
        .iter()
        .find(|member| member.node_id == node_id)?;
    membership
        .fencing_policy(member)
        .ok()
        .flatten()
        .map(|policy| policy.max_stop_secs)
}

pub(crate) fn may_take_over_unconfirmed(
    automatic: bool,
    error: &NodeModeError,
    observed: Option<std::time::Instant>,
    now: std::time::Instant,
    stop_bound: Option<u64>,
) -> bool {
    if !automatic || !matches!(error, NodeModeError::Unreachable(_)) {
        return false;
    }
    let Some(bound) = stop_bound else {
        return false;
    };
    observed
        .and_then(|observed| now.checked_duration_since(observed))
        .is_some_and(|elapsed| elapsed > Duration::from_secs(bound.max(1)))
}

/// Delivers the all-off demotion owed to a source taken over without its
/// confirmation, once it answers. One attempt per heartbeat.
pub(crate) async fn retry_unconfirmed_demotion(cfg: &Config) {
    let sources = cluster_state_read().unconfirmed_demotions.clone();
    for source in sources {
        let still_owed = {
            let state = cluster_state_read();
            state.active_owner.as_deref() == Some(cfg.cluster.node_id.as_str())
                && configured_node_ids(cfg).contains(source.as_str())
        };
        if !still_owed {
            cluster_state_write()
                .unconfirmed_demotions
                .retain(|owed| owed != &source);
            tracing::info!(
                "{} 源节点 {} 停播补确认已取消；本机已非所选节点或源节点已退出成员清单",
                crate::logging::node_tag(&cfg.cluster.node_id),
                safe_text(&source, 64)
            );
            continue;
        }
        let exported = match export_cluster_config_classified(cfg, &source).await {
            Ok(exported) => exported,
            Err(_) => continue,
        };
        if exported.execution.owner.as_deref() != Some(cfg.cluster.node_id.as_str()) {
            continue;
        }
        if current_active_owner().as_deref() != Some(cfg.cluster.node_id.as_str()) {
            continue;
        }
        let Ok(precondition) = super::handoff::precondition(exported.execution) else {
            continue;
        };
        let payload = ClusterApplyNodeModeRequest {
            precondition,
            confirmed_sources: Vec::new(),
            monitored_config: None,
            active: false,
            restart: false,
            preserve_drain: true,
            monitor_toggles: Some(all_monitor_toggles_off()),
            channel_targets: None,
            expected_active_owner: Some(cfg.cluster.node_id.clone()),
            handoff_target_node_id: Some(cfg.cluster.node_id.clone()),
        };
        match apply_node_mode_classified(cfg, &source, &payload).await {
            Ok(()) => {
                cluster_state_write()
                    .unconfirmed_demotions
                    .retain(|owed| owed != &source);
                tracing::info!(
                    "{} 已确认源节点 {} 停止并关闭监控",
                    crate::logging::node_tag(&cfg.cluster.node_id),
                    safe_text(&source, 64)
                );
            }
            Err(error) => tracing::debug!(
                "源节点 {} 仍未确认停止：{}",
                safe_text(&source, 64),
                safe_diagnostic(&error.to_string())
            ),
        }
    }
    if let Err(error) = super::handoff::persist(cfg).await {
        tracing::warn!("停播补确认保存失败：{}", safe_diagnostic(&error));
    }
}

/// Three attempts; a refusal on any attempt wins over later timeouts, since
/// the node was alive to answer.
async fn apply_node_mode_with_retry_classified(
    cfg: &Config,
    node_id: &str,
    payload: ClusterApplyNodeModeRequest,
    phase: &str,
    observer: Option<&HandoffObserver>,
) -> Result<(), NodeModeError> {
    let max_attempts = 3;
    let mut refused: Option<NodeModeError> = None;
    let mut last_error = NodeModeError::Unreachable(String::new());
    for attempt in 1..=max_attempts {
        match apply_node_mode_classified(cfg, node_id, &payload).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                if observer.is_some() {
                    observe_handoff(observer, HandoffProgress::FailedRequest(e.clone()));
                    tracing::debug!(
                        "集群节点模式交接失败（{} 第 {}/{} 次）：{}，{}",
                        phase,
                        attempt,
                        max_attempts,
                        safe_text(node_id, 64),
                        safe_diagnostic(&e.to_string())
                    );
                } else {
                    tracing::warn!(
                        "集群节点模式交接失败（{} 第 {}/{} 次）：{}，{}",
                        phase,
                        attempt,
                        max_attempts,
                        safe_text(node_id, 64),
                        safe_diagnostic(&e.to_string())
                    );
                }
                if matches!(e, NodeModeError::Refused(_)) {
                    refused = Some(e.clone());
                }
                last_error = e;
                if attempt < max_attempts {
                    tokio::time::sleep(Duration::from_millis(300 * attempt as u64)).await;
                }
            }
        }
    }
    let error = refused.unwrap_or(last_error);
    observe_handoff(observer, HandoffProgress::FailedStage(error.clone()));
    Err(error)
}

/// Why a node-mode request failed: the node did not answer (down, or its
/// tunnel has no origin), or it answered and refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NodeModeError {
    Unreachable(String),
    Refused(String),
}

impl std::fmt::Display for NodeModeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NodeModeError::Unreachable(message) | NodeModeError::Refused(message) => {
                f.write_str(message)
            }
        }
    }
}

async fn apply_node_mode_classified(
    cfg: &Config,
    node_id: &str,
    payload: &ClusterApplyNodeModeRequest,
) -> Result<(), NodeModeError> {
    use NodeModeError::{Refused, Unreachable};
    if node_id == cfg.cluster.node_id {
        let status = apply_cluster_node_mode_locally(payload.clone())
            .await
            .map_err(Refused)?;
        return validate_mode_ack(&status, node_id, payload).map_err(Refused);
    }

    let peer = cfg
        .cluster
        .peers
        .iter()
        .find(|peer| peer.node_id == node_id)
        .ok_or_else(|| Refused(format!("未找到目标节点 {}", node_id)))?;
    let mut payload = payload.clone();
    if let Some(monitored) = payload.monitored_config.as_mut() {
        require_storage_sync_capability(cfg, peer, cluster_control_timeout(cfg))
            .await
            .map_err(Refused)?;
        super::version::sanitize_local_source_settings(monitored);
    }
    let envelope: PeerApiResponse<ClusterStatus> = super::peer_call::call(
        cfg,
        node_id,
        super::peer_call::routes::APPLY_NODE_MODE,
        Some(&payload),
        cluster_control_timeout(cfg),
    )
    .await
    .map_err(|e| match e {
        super::peer_call::PeerCallError::Unreachable(m) => {
            Unreachable(format!("更新节点 {} 模式失败：{}", node_id, m))
        }
        super::peer_call::PeerCallError::Refused(m) => {
            Refused(format!("更新节点 {} 模式失败：{}", node_id, m))
        }
    })?;

    if envelope.success {
        let status = envelope
            .data
            .ok_or_else(|| Refused(format!("节点 {node_id} 未返回模式确认状态")))?;
        validate_mode_ack(&status, node_id, &payload).map_err(Refused)?;
        if payload.active {
            merge_cluster_status_from_direct_peer(status, node_id, cfg).map_err(Refused)?;
        } else {
            let mut node = status
                .nodes
                .into_iter()
                .find(|node| node.node_id == node_id)
                .ok_or_else(|| Refused("停源确认缺少节点状态".into()))?;
            node.is_local = false;
            node.last_seen = Some(now_secs());
            let mut state = cluster_state_write();
            state.nodes.insert(node_id.to_owned(), node);
            state.stopped_peers.insert(node_id.to_owned());
            if let Some(view) = state.peer_owner_views.get_mut(node_id) {
                if view.owner != status.active_owner {
                    view.confirmed_by_heartbeat = false;
                }
                view.owner = status.active_owner;
            }
        }
        Ok(())
    } else {
        Err(Refused(envelope.message.unwrap_or_else(|| {
            format!("节点 {} 拒绝模式更新", node_id)
        })))
    }
}

/// Adopt the active owner's auto-failover setting when a peer heartbeat shows we
/// missed a membership sync (e.g. node was offline during a toggle).
pub(crate) async fn adopt_auto_failover_from_peer_view(
    peer_auto_failover: bool,
    peer_is_active_owner: bool,
    peer_node_id: &str,
    cfg: &Config,
) {
    if !should_adopt_auto_failover_from_peer(peer_auto_failover, peer_is_active_owner, cfg) {
        return;
    }

    let Ok(mut updated) = load_config().await else {
        return;
    };
    if !updated.cluster.enabled || updated.cluster.auto_failover == peer_auto_failover {
        return;
    }

    updated.cluster.auto_failover = peer_auto_failover;
    if let Err(e) = save_config(&mut updated).await {
        tracing::warn!("无法采纳节点 {} 的自动交接设置：{}", peer_node_id, e);
    } else {
        tracing::info!(
            "已采纳活跃节点 {} 的自动交接设置：自动交接{}",
            peer_node_id,
            if peer_auto_failover {
                "开启"
            } else {
                "关闭"
            }
        );
    }
}

pub(crate) fn should_adopt_auto_failover_from_peer(
    peer_auto_failover: bool,
    peer_is_active_owner: bool,
    cfg: &Config,
) -> bool {
    cfg.cluster.enabled && peer_is_active_owner && peer_auto_failover != cfg.cluster.auto_failover
}

#[cfg(test)]
mod observation_tests {
    use super::*;
    use axum::{http::StatusCode, routing::post, Json, Router};

    #[tokio::test]
    async fn observed_retries_keep_request_order_and_refusal_precedence() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let mode_calls = Arc::clone(&calls);
        let app = Router::new().route(
            "/api/cluster/apply-node-mode",
            post(move |Json(payload): Json<ClusterApplyNodeModeRequest>| {
                let status = {
                    let mut calls = mode_calls.lock().unwrap();
                    calls.push(payload);
                    [409, 530, 502][calls.len() - 1]
                };
                async move { StatusCode::from_u16(status).unwrap() }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut cfg = crate::test_support::config("ca", 100);
        cfg.cluster.peers = vec![crate::config::ClusterPeer {
            node_id: "jp".into(),
            name: "JP".into(),
            api_url: format!("http://{address}"),
            priority: 50,
        }];
        let payload = ClusterApplyNodeModeRequest {
            precondition: super::super::handoff::precondition(
                super::super::handoff::execution_stamp(&ClusterState::default(), "jp"),
            )
            .unwrap(),
            confirmed_sources: Vec::new(),
            monitored_config: None,
            active: false,
            restart: false,
            preserve_drain: true,
            monitor_toggles: Some(all_monitor_toggles_off()),
            channel_targets: None,
            expected_active_owner: Some("jp".into()),
            handoff_target_node_id: Some("ca".into()),
        };
        let expected_payload = serde_json::to_value(&payload).unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let observed_events = Arc::clone(&events);
        let observer: HandoffObserver =
            Arc::new(move |event| observed_events.lock().unwrap().push(event));
        let result = apply_node_mode_with_retry_classified(
            &cfg,
            "jp",
            payload,
            "disable_previous_active",
            Some(&observer),
        )
        .await;
        server.abort();

        let error = result.unwrap_err();
        assert!(matches!(error, NodeModeError::Refused(_)));
        assert!(error.to_string().contains("HTTP 409"));
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 3);
        assert!(calls
            .iter()
            .all(|payload| serde_json::to_value(payload).unwrap() == expected_payload));
        let events = events.lock().unwrap();
        assert_eq!(events.len(), 4);
        assert!(matches!(
            &events[0],
            HandoffProgress::FailedRequest(NodeModeError::Refused(_))
        ));
        assert!(matches!(
            &events[1],
            HandoffProgress::FailedRequest(NodeModeError::Unreachable(_))
        ));
        assert!(matches!(
            &events[2],
            HandoffProgress::FailedRequest(NodeModeError::Unreachable(_))
        ));
        assert!(
            matches!(&events[3], HandoffProgress::FailedStage(NodeModeError::Refused(reason)) if reason.contains("HTTP 409"))
        );
    }
}
