use super::{cluster_state_read, ClusterState, ClusterStreamIdentity};
use crate::config::Config;
use crate::plugins::ffmpeg::frame::FrameOrigin;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

const FRESH_SECS: u64 = 30;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Snapshot {
    pub(crate) room_id: u64,
    pub(crate) stream: ClusterStreamIdentity,
    pub(crate) observed_at: u64,
}

impl Snapshot {
    pub(crate) fn valid_at(&self, at: u64) -> bool {
        self.room_id > 0
            && self.observed_at > 0
            && at
                .checked_sub(self.observed_at)
                .is_some_and(|age| age <= FRESH_SECS)
            && self
                .stream
                .title
                .as_ref()
                .is_some_and(|title| valid_text(title, 1024))
            && valid_text(&self.stream.platform, 16)
            && valid_text(&self.stream.channel_id, 512)
            && self
                .stream
                .stream_id
                .as_ref()
                .is_none_or(|stream_id| valid_text(stream_id, 512))
    }
}

fn valid_text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

fn matches_process(stream: &ClusterStreamIdentity, origin: &FrameOrigin) -> bool {
    let channel_id = crate::plugins::danmaku::warning::canonical_channel_id(
        &stream.platform,
        &stream.channel_id,
    );
    stream.platform == origin.source.platform
        && channel_id == origin.source.channel_id
        && stream.stream_id == origin.source.episode_id
}

pub(crate) fn local(cfg: &Config, room_id: u64, now: u64) -> Option<Snapshot> {
    let stream = {
        let state = cluster_state_read();
        if cfg.cluster.enabled
            && state.active_owner.as_deref() != Some(cfg.cluster.node_id.as_str())
        {
            return None;
        }
        state.local_stream.clone()?
    };
    let (origin, observed_at) = crate::plugins::ffmpeg::frame::relay_origin(room_id, now)?;
    let node_id = if cfg.cluster.node_id.trim().is_empty() {
        "local"
    } else {
        &cfg.cluster.node_id
    };
    if origin.node_id != node_id || !matches_process(&stream, &origin) {
        return None;
    }
    {
        let state = cluster_state_read();
        if state.local_stream.as_ref() != Some(&stream)
            || (cfg.cluster.enabled && state.active_owner.as_deref() != Some(node_id))
        {
            return None;
        }
    }
    let snapshot = Snapshot {
        room_id,
        stream,
        observed_at,
    };
    snapshot.valid_at(now).then_some(snapshot)
}

pub(crate) fn observed(cfg: &Config, room_id: u64, at: u64) -> Option<(String, Snapshot)> {
    {
        let state = cluster_state_read();
        if cfg.cluster.enabled
            && state.active_owner.as_deref() != Some(cfg.cluster.node_id.as_str())
        {
            return remote(&state, cfg, room_id, at, Instant::now());
        }
    }
    let snapshot = local(cfg, room_id, at)?;
    let node_id = if cfg.cluster.node_id.trim().is_empty() {
        "local".to_owned()
    } else {
        cfg.cluster.node_id.clone()
    };
    Some((node_id, snapshot))
}

fn remote(
    state: &ClusterState,
    cfg: &Config,
    room_id: u64,
    at: u64,
    now: Instant,
) -> Option<(String, Snapshot)> {
    let owner = state.active_owner.as_ref()?;
    let configured = super::election::configured_node_ids(cfg);
    if owner == &cfg.cluster.node_id || !configured.contains(owner.as_str()) {
        return None;
    }
    let received_at = *state.peer_heartbeat_acks.get(owner)?;
    let observed = *state.peer_heartbeat_observed.get(owner)?;
    let timeout = cfg.cluster.failover_timeout_secs.clamp(1, FRESH_SECS);
    if at.checked_sub(received_at)? > timeout
        || now.checked_duration_since(observed)? > Duration::from_secs(timeout)
    {
        return None;
    }
    let view = state.peer_owner_views.get(owner)?;
    if !view.confirmed_by_heartbeat
        || view.owner.as_ref() != Some(owner)
        || view.received_at != received_at
        || view.members.len() != configured.len()
        || !configured
            .iter()
            .all(|member| view.members.contains(*member))
    {
        return None;
    }
    let snapshot = state.peer_relay.get(owner)?;
    let node = state.nodes.get(owner)?;
    if snapshot.room_id != room_id
        || !snapshot.valid_at(at)
        || !node.ffmpeg_running
        || node.active_stream.as_ref() != Some(&snapshot.stream)
        || node.relay.as_ref().is_none_or(|latest| {
            latest.room_id != snapshot.room_id || latest.stream != snapshot.stream
        })
    {
        return None;
    }
    Some((owner.clone(), snapshot.clone()))
}

#[cfg(test)]
mod tests;
