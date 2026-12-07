//! A restart may continue one captured publisher only until its old evidence
//! expires. This is not a new execution lease and never admits another spawn.

use super::election::configured_node_ids;
use super::fencing::{
    fencing_policy_ready, state_has_owner_agreement, state_monitoring_block_reason,
    EXECUTION_QUORUM_MAX_SECS,
};
use super::membership::{Lifecycle, LocalState, Manifest, LOCAL_RECORD, MANIFEST_RECORD};
use super::peer_auth::IDENTITY_RECORD;
use super::state::{cluster_state_read, cluster_state_write, now_secs, ClusterState};
use super::types::ClusterStreamIdentity;
use crate::config::Config;
use crate::plugins::ffmpeg::handoff::linux::monotonic_ns;
use crate::storage::Store;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io;
use std::time::{Duration, Instant};

mod failure_windows;
use failure_windows::FailureWindows;

const VERSION: u8 = 1;
const MAX_RESTART: Duration = Duration::from_secs(30);
const MEMBERSHIP_RECORDS: [&str; 3] = [LOCAL_RECORD, MANIFEST_RECORD, IDENTITY_RECORD];

/// Private, immutable input to the same-process handoff. The descriptor's
/// origin and process/FD identity are proved by the media guardian protocol.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Grant {
    version: u8,
    session: u64,
    deadline_monotonic_ns: u64,
    captured_monotonic_ns: u64,
    boot_id: String,
    node_id: String,
    clustered: bool,
    members: BTreeSet<String>,
    membership: MembershipStamp,
    stream: ClusterStreamIdentity,
    failures: FailureWindows,
}

impl Grant {
    pub(crate) fn deadline_monotonic_ns(&self) -> u64 {
        self.deadline_monotonic_ns
    }

    pub(crate) fn session(&self) -> u64 {
        self.session
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MembershipStamp {
    revisions: [Option<u64>; 3],
    cluster: Option<(String, u64, String)>,
    member_id: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct Continuation {
    grant: Grant,
    stop_generation: u64,
    revoked: bool,
}

fn refused() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, "当前执行依据不足，无法保流重启")
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "保流重启的执行依据已失效")
}

fn boot_id() -> io::Result<String> {
    let value = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")?;
    let value = value.trim();
    if value.len() != 36 || !value.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
        return Err(invalid());
    }
    Ok(value.to_owned())
}

fn members(cfg: &Config) -> BTreeSet<String> {
    configured_node_ids(cfg)
        .into_iter()
        .map(str::to_owned)
        .collect()
}

/// Membership is small and captured only at prepare/install. The ongoing
/// continuation check compares cached document revisions, not full manifests.
fn membership_stamp(store: &Store, cfg: &Config) -> io::Result<MembershipStamp> {
    let snapshot = store
        .read_many_if_changed(&MEMBERSHIP_RECORDS, None)?
        .ok_or_else(invalid)?;
    let local: LocalState = snapshot
        .documents
        .get(LOCAL_RECORD)
        .map(|d| serde_json::from_value(d.value.clone()).map_err(|_| invalid()))
        .transpose()?
        .unwrap_or_default();
    let manifest: Option<Manifest> = snapshot
        .documents
        .get(MANIFEST_RECORD)
        .map(|d| serde_json::from_value(d.value.clone()).map_err(|_| invalid()))
        .transpose()?;
    if local.hold.is_some()
        || !matches!(local.lifecycle, Lifecycle::Standalone | Lifecycle::Managed)
    {
        return Err(refused());
    }
    let (cluster, member_id) = if cfg.cluster.enabled {
        let manifest = manifest.ok_or_else(refused)?;
        manifest.validate()?;
        let descriptor = local.descriptor.as_ref().ok_or_else(refused)?;
        if local.lifecycle != Lifecycle::Managed
            || descriptor.node_id != cfg.cluster.node_id
            || manifest.member(&descriptor.member_id) != Some(descriptor)
            || manifest
                .members
                .iter()
                .map(|m| m.node_id.clone())
                .collect::<BTreeSet<_>>()
                != members(cfg)
            || !snapshot.documents.contains_key(IDENTITY_RECORD)
        {
            return Err(refused());
        }
        (
            Some((manifest.cluster_id, manifest.revision, manifest.digest)),
            Some(descriptor.member_id.clone()),
        )
    } else {
        if local.lifecycle != Lifecycle::Standalone || manifest.is_some() {
            return Err(refused());
        }
        (None, None)
    };
    Ok(MembershipStamp {
        revisions: snapshot.revisions,
        cluster,
        member_id,
    })
}

fn membership_unchanged(store: &Store, grant: &Grant) -> bool {
    matches!(
        store.read_many_if_changed(&MEMBERSHIP_RECORDS, Some(&grant.membership.revisions)),
        Ok(None)
    )
}

/// Return the remaining validity of the q-th most recent independent peer.
/// Self is already one vote; q == 0 is bounded by the local restart cap.
fn quorum_remaining(mut remaining: Vec<Duration>, needed: usize) -> Option<Duration> {
    if needed == 0 {
        return Some(MAX_RESTART);
    }
    if remaining.len() < needed {
        return None;
    }
    remaining.sort_unstable_by(|a, b| b.cmp(a));
    remaining.get(needed - 1).copied().filter(|d| !d.is_zero())
}

fn residual_validity(
    state: &ClusterState,
    cfg: &Config,
    now: Instant,
    wall: u64,
) -> Option<Duration> {
    if state.restart_continuation.is_some()
        || state.local_draining
        || state.local_fault_latched
        || state.local_execution_held
        || !state.pending_handoffs.is_empty()
    {
        return None;
    }
    if !cfg.cluster.enabled {
        return Some(MAX_RESTART);
    }
    // Require the normal gate as well as monotonic evidence even if a caller
    // reaches prepare before the normal watchdog has activated its bounded mode.
    if state_monitoring_block_reason(state, cfg, wall).is_some()
        || !state_has_owner_agreement(state, cfg, wall)
    {
        return None;
    }
    let configured = configured_node_ids(cfg);
    let needed = configured.len() / 2;
    let timeout = Duration::from_secs(
        cfg.cluster
            .failover_timeout_secs
            .clamp(1, EXECUTION_QUORUM_MAX_SECS),
    );
    let mut acks = Vec::with_capacity(configured.len());
    let mut owners = Vec::with_capacity(configured.len());
    for peer in configured
        .iter()
        .filter(|peer| **peer != cfg.cluster.node_id)
    {
        let Some(observed) = state.peer_heartbeat_observed.get(*peer) else {
            continue;
        };
        if !state.peer_heartbeat_acks.contains_key(*peer) {
            continue;
        }
        let Some(age) = now.checked_duration_since(*observed) else {
            continue;
        };
        let Some(left) = timeout.checked_sub(age).filter(|d| !d.is_zero()) else {
            continue;
        };
        acks.push(left);
        let Some(view) = state.peer_owner_views.get(*peer) else {
            continue;
        };
        if view.owner.as_deref() != Some(cfg.cluster.node_id.as_str())
            || !view.confirmed_by_heartbeat
            || view.members.len() != configured.len()
            || !configured.iter().all(|id| view.members.contains(*id))
        {
            continue;
        }
        // The ordinary wall-clock gate includes the whole last second.
        // Spending only timeout - integer age is conservative; matching
        // monotonic heartbeat age also prevents backwards jumps extending it.
        let Some(wall_age) = wall.checked_sub(view.received_at) else {
            continue;
        };
        let owner_left = Duration::from_secs(cfg.cluster.failover_timeout_secs.max(1))
            .checked_sub(Duration::from_secs(wall_age))
            .unwrap_or_default();
        if !owner_left.is_zero() {
            owners.push(left.min(owner_left));
        }
    }
    Some(
        quorum_remaining(acks, needed)?
            .min(quorum_remaining(owners, needed)?)
            .min(MAX_RESTART),
    )
}

/// Capture at the last safe point while the old controller still owns its
/// registered session. Re-read membership after the cluster snapshot to reject
/// a concurrent committed topology change.
pub(crate) fn prepare(
    cfg: &Config,
    session: u64,
    stream: ClusterStreamIdentity,
) -> io::Result<Grant> {
    let store = crate::storage::global()?;
    prepare_with(&store, cfg, session, stream)
}

fn prepare_with(
    store: &Store,
    cfg: &Config,
    session: u64,
    stream: ClusterStreamIdentity,
) -> io::Result<Grant> {
    if session == 0 || !fencing_policy_ready() {
        return Err(refused());
    }
    let membership = membership_stamp(store, cfg)?;
    // Read CLOCK_MONOTONIC before Instant so measurement overhead shortens,
    // rather than extends, the serialized residual authorization.
    let captured_monotonic_ns = monotonic_ns()?;
    let now = Instant::now();
    let state = cluster_state_read();
    if cfg.cluster.enabled && state.local_stream.as_ref() != Some(&stream) {
        return Err(refused());
    }
    let remaining = residual_validity(&state, cfg, now, now_secs()).ok_or_else(refused)?;
    let deadline_monotonic_ns = captured_monotonic_ns
        .checked_add(u64::try_from(remaining.as_nanos()).map_err(|_| invalid())?)
        .ok_or_else(invalid)?;
    let grant = Grant {
        version: VERSION,
        session,
        deadline_monotonic_ns,
        captured_monotonic_ns,
        boot_id: boot_id()?,
        node_id: cfg.cluster.node_id.clone(),
        clustered: cfg.cluster.enabled,
        members: members(cfg),
        membership,
        stream,
        failures: FailureWindows::capture(
            &state,
            now_secs(),
            cfg.cluster.thresholds.external_api_failure_window_secs,
        )?,
    };
    drop(state);
    if !membership_unchanged(store, &grant) || monotonic_ns()? >= deadline_monotonic_ns {
        return Err(refused());
    }
    Ok(grant)
}

/// Final old-image check immediately before the media exec guard. Newer
/// heartbeats may authorize the old controller, but never extend this grant.
pub(crate) fn revalidate(cfg: &Config, grant: &Grant, session: u64) -> io::Result<()> {
    if !fencing_policy_ready() {
        return Err(refused());
    }
    let store = crate::storage::global()?;
    revalidate_with(&store, cfg, grant, session)
}

fn revalidate_with(store: &Store, cfg: &Config, grant: &Grant, session: u64) -> io::Result<()> {
    if grant.boot_id != boot_id()? {
        return Err(invalid());
    }
    validate_at_exec(store, &cluster_state_read(), cfg, grant, session)
}

fn validate_at_exec(
    store: &Store,
    state: &ClusterState,
    cfg: &Config,
    grant: &Grant,
    session: u64,
) -> io::Result<()> {
    let now = monotonic_ns()?;
    if !valid_shape(grant, cfg, session, now)
        || !continuation_state_safe(state, cfg, grant, now)
        || (cfg.cluster.enabled && state.local_stream.as_ref() != Some(&grant.stream))
        || residual_validity(state, cfg, Instant::now(), now_secs()).is_none()
        || !membership_unchanged(store, grant)
        || !grant.failures.unchanged(state, now_secs())
    {
        return Err(invalid());
    }
    Ok(())
}

/// Final synchronous boundary, entered under the media ownership/fence guard.
/// Store mutations are already paused. Keep the current owner/drain evidence
/// read-locked until exec returns so no admitted control change can be discarded
/// by the old image. The closure performs only final descriptor setup and exec.
pub(crate) fn at_exec<T>(
    cfg: &Config,
    grant: &Grant,
    session: u64,
    execute: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    let store = crate::storage::global()?;
    let state = cluster_state_read();
    if !fencing_policy_ready()
        || !crate::config::config_is_current(cfg)
        || !super::handoff::checkpoint_current(&state, cfg)
    {
        return Err(refused());
    }
    validate_at_exec(&store, &state, cfg, grant, session)?;
    let result = execute();
    drop(state);
    result
}

fn valid_shape(grant: &Grant, cfg: &Config, session: u64, now: u64) -> bool {
    grant.version == VERSION
        && session != 0
        && grant.session == session
        && grant.node_id == cfg.cluster.node_id
        && grant.clustered == cfg.cluster.enabled
        && grant.members == members(cfg)
        && grant.captured_monotonic_ns <= now
        && now < grant.deadline_monotonic_ns
        && grant
            .deadline_monotonic_ns
            .checked_sub(grant.captured_monotonic_ns)
            .is_some_and(|d| d > 0 && d <= MAX_RESTART.as_nanos() as u64)
}

/// Called after OS child adoption and durable membership initialization, before
/// any control route or watchdog is exposed. It imports no owner/ack evidence.
pub(crate) fn install(cfg: &Config, grant: &Grant, session: u64) -> io::Result<()> {
    let store = crate::storage::global()?;
    install_with(&store, cfg, grant, session)
}

fn install_with(store: &Store, cfg: &Config, grant: &Grant, session: u64) -> io::Result<()> {
    let now = monotonic_ns()?;
    if !valid_shape(grant, cfg, session, now)
        || grant.boot_id != boot_id()?
        || membership_stamp(store, cfg)? != grant.membership
        || !grant.failures.valid(now_secs())
    {
        return Err(invalid());
    }
    let mut state = cluster_state_write();
    if state.restart_imported
        || state.restart_continuation.is_some()
        || state
            .local_stream
            .as_ref()
            .is_some_and(|stream| stream != &grant.stream)
        || !continuation_state_safe(&state, cfg, grant, now)
        || !membership_unchanged(store, grant)
        || !state.local_failed_restart_times.is_empty()
        || !state.local_external_api_failure_times.is_empty()
    {
        return Err(invalid());
    }
    grant.failures.restore(&mut state, now_secs());
    state.restart_imported = true;
    state.local_stream = Some(grant.stream.clone());
    state.restart_continuation = Some(Continuation {
        grant: grant.clone(),
        stop_generation: crate::plugins::ffmpeg::stop_restart_generation(),
        revoked: false,
    });
    Ok(())
}

fn continuation_state_safe(state: &ClusterState, cfg: &Config, grant: &Grant, now: u64) -> bool {
    if !valid_shape(grant, cfg, grant.session, now)
        || state.local_draining
        || state.local_fault_latched
        || state.local_execution_held
        || !state.pending_handoffs.is_empty()
        || state
            .active_owner
            .as_ref()
            .is_some_and(|owner| owner != &cfg.cluster.node_id)
        || state
            .local_stream
            .as_ref()
            .is_some_and(|stream| stream != &grant.stream)
    {
        return false;
    }
    // The new image imports no owner views. Any contrary post-exec observation
    // revokes, including control replies, regardless of wall-clock movement.
    // Unknown owner is not contrary evidence and cannot grant normal execution.
    for (peer, view) in &state.peer_owner_views {
        if peer == &cfg.cluster.node_id || !grant.members.contains(peer) {
            continue;
        }
        if view.members.iter().cloned().collect::<BTreeSet<_>>() != grant.members
            || view
                .owner
                .as_ref()
                .is_some_and(|owner| owner != &cfg.cluster.node_id)
        {
            return false;
        }
    }
    true
}

/// Outer None means there is no pending handoff. Inner None permits only the
/// captured stream; Some(reason) irreversibly revokes that continuation.
pub(crate) fn continuation_block_reason(cfg: &Config) -> Option<Option<String>> {
    let mut state = cluster_state_write();
    let pending = state.restart_continuation.as_ref()?;
    let allowed = !pending.revoked
        && monotonic_ns().ok().is_some_and(|now| {
            continuation_state_safe(&state, cfg, &pending.grant, now)
                && state.local_stream.as_ref() == Some(&pending.grant.stream)
                && pending.stop_generation == crate::plugins::ffmpeg::stop_restart_generation()
                && crate::storage::global()
                    .is_ok_and(|store| membership_unchanged(&store, &pending.grant))
        });
    if allowed {
        Some(None)
    } else {
        // Revocation cannot be repaired by a later heartbeat or clock change.
        // Keep the hold until the actual stop path removes the session.
        if let Some(pending) = state.restart_continuation.as_mut() {
            pending.revoked = true;
        }
        Some(Some("原推流接管的执行依据已失效，停止推流".into()))
    }
}

/// The coordinator calls this before asking the guardian to disarm. It must
/// additionally prove fresh media progress and complete reader/supervisor setup.
pub(crate) fn ready_for_completion(cfg: &Config, session: u64) -> io::Result<()> {
    let store = crate::storage::global()?;
    let state = cluster_state_read();
    let pending = state.restart_continuation.as_ref().ok_or_else(invalid)?;
    if pending.revoked
        || pending.grant.session != session
        || pending.stop_generation != crate::plugins::ffmpeg::stop_restart_generation()
        || !continuation_state_safe(&state, cfg, &pending.grant, monotonic_ns()?)
        || !membership_unchanged(&store, &pending.grant)
        || !fencing_policy_ready()
    {
        return Err(invalid());
    }
    if cfg.cluster.enabled && state_monitoring_block_reason(&state, cfg, now_secs()).is_some() {
        return Err(refused());
    }
    Ok(())
}

/// Complete only after the guardian acknowledged disarm. Failure still means
/// the coordinator must fence the adopted children; it cannot claim success.
pub(crate) fn complete(cfg: &Config, session: u64) -> io::Result<()> {
    ready_for_completion(cfg, session)?;
    let mut state = cluster_state_write();
    let pending = state.restart_continuation.as_ref().ok_or_else(invalid)?;
    if pending.revoked
        || pending.grant.session != session
        || !continuation_state_safe(&state, cfg, &pending.grant, monotonic_ns()?)
        || pending.stop_generation != crate::plugins::ffmpeg::stop_restart_generation()
        || !crate::storage::global().is_ok_and(|store| membership_unchanged(&store, &pending.grant))
        || (cfg.cluster.enabled && state_monitoring_block_reason(&state, cfg, now_secs()).is_some())
    {
        return Err(invalid());
    }
    state.restart_continuation = None;
    drop(state);
    super::fencing::notify_monitoring_changed();
    Ok(())
}

/// Real stop/fence/session replacement revokes this exact imported session.
/// The one-use latch remains set, so its capsule cannot be installed again.
pub(crate) fn cancel(session: u64) {
    let mut state = cluster_state_write();
    if state
        .restart_continuation
        .as_ref()
        .is_some_and(|pending| pending.grant.session == session)
    {
        state.restart_continuation = None;
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) mod router_tests;
