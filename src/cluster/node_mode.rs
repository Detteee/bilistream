use super::election::configured_node_ids;
use super::fencing::clear_local_stream;
use super::state::{cluster_state_read, cluster_state_write, node_mode_apply_lock};
use super::status::{get_cluster_status, set_local_drain_state_preserving_fault};
use super::sync::{
    apply_danmaku_command_runtime_state, apply_monitored_config_to_config,
    apply_node_mode_config_state, cache_active_monitor_state_from_owner,
};
use super::types::*;
use crate::config::load_config;
use crate::plugins::{set_config_updated, set_manual_restart, stop_ffmpeg};
use crate::webui::state::refresh_status_cache_config_from;

pub async fn apply_cluster_node_mode_locally(
    payload: ClusterApplyNodeModeRequest,
) -> Result<ClusterStatus, String> {
    // The hold, commit, runtime changes and acknowledgement form one owned task.
    tokio::spawn(apply_cluster_node_mode_inner(payload))
        .await
        .map_err(|e| format!("节点模式更新任务失败：{e}"))?
}

pub(crate) fn validate_node_mode_response(
    status: &ClusterStatus,
    node_id: &str,
    active: bool,
) -> Result<(), String> {
    if status.local_node_id != node_id {
        return Err(format!("节点 {node_id} 模式确认身份不符"));
    }
    let node = status
        .nodes
        .iter()
        .find(|node| node.node_id == node_id)
        .ok_or_else(|| format!("节点 {node_id} 模式确认缺少本机状态"))?;
    if !active && (node.ffmpeg_running || !monitor_toggles_all_off(&node.monitor_toggles)) {
        return Err(format!("节点 {node_id} 未确认停止推流和监控"));
    }
    Ok(())
}

pub(crate) fn validate_mode_ack(
    status: &ClusterStatus,
    node_id: &str,
    payload: &ClusterApplyNodeModeRequest,
) -> Result<(), String> {
    validate_node_mode_response(status, node_id, payload.active)?;
    let execution = status
        .nodes
        .iter()
        .find(|node| node.node_id == node_id)
        .and_then(|node| node.execution.as_ref())
        .ok_or("节点未返回执行确认")?;
    let fingerprint = super::handoff::fingerprint(payload)?;
    if execution.stamp.node_id != node_id
        || (payload.active && status.active_owner.as_deref() != Some(node_id))
        || execution.held == payload.active
        || !execution.receipt.as_ref().is_some_and(|receipt| {
            receipt.completed
                && receipt.precondition == payload.precondition
                && (!payload.active || execution.stamp.epoch == receipt.completed_epoch)
                && receipt.active == payload.active
                && receipt.fingerprint == fingerprint
        })
    {
        return Err("节点执行确认与本次交接不符".into());
    }
    Ok(())
}

async fn apply_cluster_node_mode_inner(
    payload: ClusterApplyNodeModeRequest,
) -> Result<ClusterStatus, String> {
    let _apply_guard = node_mode_apply_lock().lock().await;
    let active = payload.active;
    let fingerprint = super::handoff::fingerprint(&payload)?;
    let restart = payload.restart;
    let preserve_drain = payload.preserve_drain;
    let monitor_toggles =
        resolved_node_mode_monitor_toggles(active, payload.monitor_toggles.clone());
    let channel_targets = payload.channel_targets.clone();
    let mut config_changed = monitor_toggles.is_some() || channel_targets.is_some();
    let mut cfg = load_config().await.map_err(|e| e.to_string())?;
    let already_applied = {
        let state = cluster_state_read();
        super::handoff::validate_request(&state, &cfg, &payload)?
    };
    if already_applied {
        super::handoff::persist(&cfg).await?;
        return get_cluster_status().await;
    }
    let operation_epoch = {
        let mut state = cluster_state_write();
        super::handoff::validate_request(&state, &cfg, &payload)?;
        if active {
            validate_promotion_owner(
                state.active_owner.as_deref(),
                payload.expected_active_owner.as_deref(),
                &cfg.cluster.node_id,
            )?;
            if state
                .pending_handoffs
                .iter()
                .any(|source| !payload.confirmed_sources.contains(source))
            {
                return Err("节点仍有未经确认的交接源".to_string());
            }
        } else if payload
            .handoff_target_node_id
            .as_deref()
            .is_none_or(|target| {
                target == cfg.cluster.node_id || !configured_node_ids(&cfg).contains(target)
            })
        {
            return Err("停源请求缺少有效交接目标".into());
        }
        state.execution_epoch = state.execution_epoch.wrapping_add(1);
        state.local_execution_held = true;
        if !active {
            if let Some(target) = payload.handoff_target_node_id.as_ref() {
                if state.active_owner.as_deref() == Some(cfg.cluster.node_id.as_str()) {
                    state.forced_owner = Some(target.clone());
                    state.set_active_owner(Some(target.clone()));
                }
                if !state.pending_handoffs.contains(target) {
                    state.pending_handoffs.push(target.clone());
                }
            }
        }
        state.node_mode_receipt = Some(super::handoff::ModeReceipt {
            precondition: payload.precondition.clone(),
            active,
            fingerprint: fingerprint.clone(),
            completed_epoch: state.execution_epoch,
            completed: false,
        });
        state.execution_epoch
    };
    super::handoff::persist(&cfg).await?;
    if !active {
        // Hold execution before the first write/await so a monitor cannot restart
        // between demotion's config commit and process shutdown.
        set_manual_restart();
        clear_local_stream();
        stop_ffmpeg().await;
    }
    let mut documents = Vec::new();
    if let Some(monitored_config) = payload.monitored_config {
        for (name, value) in [
            ("channels.json", monitored_config.channels_json.clone()),
            ("areas.json", monitored_config.areas_json.clone()),
        ] {
            if let Some(value) = value {
                documents.push((name, value));
            }
        }
        apply_monitored_config_to_config(&mut cfg, monitored_config);
        config_changed = true;
    }

    apply_node_mode_config_state(&mut cfg, channel_targets.as_ref(), monitor_toggles.as_ref());

    if config_changed {
        let channels_changed = documents.iter().any(|(name, _)| *name == "channels.json");
        crate::config::save_config_with_channels_if_current(
            &mut cfg,
            channels_changed,
            move |tx| {
                for (name, value) in documents {
                    crate::storage::validate_document(name, &value)?;
                    tx.write(name, value)?;
                }
                Ok(())
            },
        )
        .await
        .map_err(|e| e.to_string())?;
        refresh_status_cache_config_from(&cfg);
        set_config_updated();
        crate::webui::state::request_status_refresh();
    }

    // Promoting to active clears drain and latched faults. Demoting to standby
    // only clears draining so the node stays eligible; disabled state is /drain only.
    if active {
        if cluster_state_read().execution_epoch != operation_epoch {
            return Err("取消过期节点启用：配置写入期间执行代际已变化".into());
        }
        super::fencing::set_drain_state_inner(&cfg, None, false, true);
    } else if !preserve_drain {
        set_local_drain_state_preserving_fault(&cfg, false);
    }

    apply_danmaku_command_runtime_state(active && cfg.bililive.enable_danmaku_command).await;

    if active {
        if let Some(monitor_toggles) = monitor_toggles.as_ref() {
            let cache_targets =
                channel_targets.unwrap_or_else(|| channel_target_state_from_config(&cfg));
            cache_active_monitor_state_from_owner(monitor_toggles, Some(&cache_targets));
        }
    }

    if !active || restart {
        set_manual_restart();
        clear_local_stream();
        stop_ffmpeg().await;
    }

    if active {
        let mut state = cluster_state_write();
        if state.execution_epoch != operation_epoch {
            return Err("取消过期节点启用：执行代际已变化".into());
        }
        state.forced_owner = Some(cfg.cluster.node_id.clone());
        state.set_active_owner(Some(cfg.cluster.node_id.clone()));
        state.pending_handoffs.clear();
        state.local_execution_held = false;
    }
    {
        let mut state = cluster_state_write();
        state.node_mode_receipt = Some(super::handoff::ModeReceipt {
            precondition: payload.precondition,
            active,
            fingerprint,
            completed_epoch: state.execution_epoch,
            completed: true,
        });
    }
    super::handoff::persist(&cfg).await?;
    get_cluster_status().await
}

pub(crate) fn validate_promotion_owner(
    current_owner: Option<&str>,
    expected_owner: Option<&str>,
    local_node_id: &str,
) -> Result<(), String> {
    let Some(expected_owner) = expected_owner else {
        return Ok(());
    };
    if current_owner == Some(expected_owner) || current_owner == Some(local_node_id) {
        return Ok(());
    }
    Err(format!(
        "拒绝过期节点模式更新：当前活跃节点为 {}，请求期望 {}",
        current_owner.unwrap_or("none"),
        expected_owner
    ))
}
