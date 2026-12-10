//! Notifier worker and supervisor (design §4–§8, review §0.2–§0.3).
//!
//! The supervisor owns the command receiver and restarts a panicked worker,
//! so the channel never closes under the WebUI. The worker loop waits on the
//! cluster wake-up, commands, gateway events and its own next deadline.
//! Retries are deadlines, never inline sleeps.

use super::authority::{self, Authority, FallbackInput};
use super::bind::{BindDecision, BindMode, BindVia, Binder};
use super::commands;
use super::config::NotifyConfig;
use super::event::{AlertEvent, EventKind, ItemExtra, Phase};
use super::format::{self, RenderContext};
use super::group_send;
use super::ledger::{mask_reason, NotifyLedger};
use super::live::{self, LiveWatch};
use super::observer::{self, ClusterDigest};
use super::outbound::{self, Chat, Gate, Reply};
use super::policy::{ItemKind, Mode, OutItem, PolicyConfig, Tracker};
use super::qq::api::{self, C2cMessage, QqMode};
use super::qq::gateway::{self, GatewayEvent, GatewayParams};
use super::qq::token::TokenCache;
use super::qq::{QqSink, QqTarget};
use super::sink::{AttemptContext, DeliveryContext, PassiveTarget, Rendered, SendOutcome, Sink};
use super::store::{
    self, AppSecret, LastOutcome, OpenidChange, OpenidState, OpenidWrite, PersistedState,
};
use super::watch_index;
use super::{Command, NodeRef, Refusal};
use crate::storage::Store;
use futures_util::FutureExt;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Notify};

pub(crate) use super::conversation::{budget, participation, pipeline};
mod admission;
mod caption;
mod commands_io;
mod consolidation;
mod control;
mod deliver;
mod events;
mod followup;
mod inbound;
mod reply;

mod group_notices;
mod image_generation;

mod supervisor;

use budget::Budget;
use participation::ParticipationBook;

/// Wake at least this often even when nothing happens (fallback tick).
const IDLE_TICK_SECS: u64 = 15;
/// After startup, give heartbeats time to arrive before judging nodes.
const STARTUP_GRACE_SECS: u64 = 45;
const CONFIG_RELOAD_SECS: u64 = 30;
const STATE_SAVE_SECS: u64 = 30;
const RETRY_MIN_SECS: u64 = 15;
const RETRY_MAX_SECS: u64 = 600;
const GATEWAY_EVENTS: usize = 32;
/// The whole send ladder (token, passive, active, wakeup) must finish in
/// this long, so commands and gateway events never wait behind it.
const SEND_CAP_SECS: u64 = 25;
/// How long a live notice may wait for its caption. This is the only deadline
/// the attempt has, so it has to fit everything that can spend time before the
/// line arrives: the material fetch (4s), the cover download (10s), the call
/// that may decide to search, and the call that writes the line after the
/// lookup (`complete::REQUEST_TIMEOUT`, 25s each). 60s fits one slow relay call
/// plus a normal one; two calls that both burn their timeout are cut on
/// purpose — a relay that cannot answer should cost the caption, not the
/// notice.
const COMMENT_CAP_SECS: u64 = 60;

/// The current QQ holder observes the preferred node for this long before
/// retiring its permit and closing its session for an orderly return.
const GATEWAY_HYSTERESIS_SECS: u64 = 30;
/// A failover seen during a handoff hold is announced once the hold
/// clears, but not if it takes longer than this.
const FAILOVER_LATCH_SECS: u64 = 3600;
/// Resolved items that could not be delivered wait for the next message.
const MAX_HELD: usize = 10;
const SUPERVISOR_BACKOFF_MIN: Duration = Duration::from_secs(5);
const SUPERVISOR_BACKOFF_MAX: Duration = Duration::from_secs(300);

/// A group's 「查询」 budget: at most one reply every 3 s and 20 an hour.
const GROUP_QUERY_MIN_SECS: u64 = 3;
const GROUP_QUERY_PER_HOUR: u32 = 20;
/// A group task start has one short infrastructure floor, independent of intent.
const LLM_TASK_MIN_SECS: u64 = 3;
/// Two judgements of the same group within five seconds share one conversation.
const JUDGE_MIN_SECS: u64 = 5;
/// Admin private chat: one reply per 5 s, 60 per hour. Slower than a group `@`
/// on purpose — a person typing to the bot directly deserves the headroom, and
/// there is only one of them, so the hourly cap is the real guard.
const LLM_DIRECT_MIN_SECS: u64 = 5;
const LLM_DIRECT_PER_HOUR: u32 = 60;
/// The whitelisted group-info call is attempted at most this often per group.
const GROUP_NAME_RETRY_SECS: u64 = 3600;

#[derive(Clone, Copy)]
enum GroupChange {
    Discovered,
    Left,
    Rejected,
}

fn live_cover_url(batch: &[OutItem]) -> Option<&str> {
    let [item] = batch else {
        return None;
    };
    (item.kind == EventKind::StreamLive)
        .then(|| item.extra.live.as_ref()?.thumbnail.as_deref())
        .flatten()
        .filter(|url| format::is_public_image_url(url))
}

/// 系统日志 pair for the private `X 开播了` notice. Group fan-out logs in
/// `group_send` after its own HTTP attempt.
fn log_watch_live_delivered(item: &OutItem) {
    if item.kind != EventKind::StreamLive {
        return;
    }
    let Some(name) = item
        .extra
        .live
        .as_ref()
        .map(|live| live.name.as_str())
        .filter(|name| !name.is_empty())
    else {
        return;
    };
    tracing::info!("QQ 开播通知已送达：{}", crate::logging::safe_text(name, 40));
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct TestReport {
    pub ok: bool,
    pub node_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
}

/// Warning in `/status.warning` when queued notifications are counted as
/// undelivered because no node is fully configured (contract: never a
/// silent drop).
pub const WARNING_NO_CAPABLE_NODE: &str = "no_capable_node";
const REASON_NO_CAPABLE_NODE: &str = "未配置完整：没有节点同时具备 AppSecret 和管理员 openid";

/// Aborts the gateway task when the handle is dropped (including when a
/// panicking worker unwinds).
struct GatewayTask(tokio::task::JoinHandle<()>);

impl Drop for GatewayTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub async fn supervise(
    commands: mpsc::Receiver<Command>,
    events: mpsc::Receiver<Arc<crate::events::Event>>,
    wake: &'static Notify,
    watch: watch_index::WatchIndex,
) {
    crate::events::wait_sealed().await;
    supervise_loop(
        commands,
        events,
        SUPERVISOR_BACKOFF_MIN,
        move |commands, events| {
            let watch = watch.clone();
            Box::pin(async move {
                let store = match crate::storage::global() {
                    Ok(store) => store,
                    Err(error) => {
                        tracing::warn!("QQ 通知无法打开数据库：{}", error);
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        return false;
                    }
                };
                // Load the node id first, so the status never says "local".
                let node_id = crate::config::load_config()
                    .await
                    .ok()
                    .map(|cfg| cfg.cluster.node_id)
                    .filter(|id| !id.is_empty())
                    .unwrap_or_else(|| "local".to_string());
                let mut worker = Worker::with_watch_index(store, node_id, watch);
                worker.run(commands, events, wake).await;
                true
            })
        },
    )
    .await
}

type RunOnce<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>>;

/// Owns the command receiver and restarts a panicked worker with backoff
/// (5 s doubling to 5 min; reset after 10 quiet minutes). `run_once`
/// returns `true` when the worker ended normally (channel closed).
pub(crate) async fn supervise_loop<F>(
    mut commands: mpsc::Receiver<Command>,
    mut events: mpsc::Receiver<Arc<crate::events::Event>>,
    min_backoff: Duration,
    mut run_once: F,
) where
    F: for<'a> FnMut(
        &'a mut mpsc::Receiver<Command>,
        &'a mut mpsc::Receiver<Arc<crate::events::Event>>,
    ) -> RunOnce<'a>,
{
    let mut backoff = min_backoff;
    loop {
        let started = std::time::Instant::now();
        let run = AssertUnwindSafe(run_once(&mut commands, &mut events)).catch_unwind();
        match run.await {
            Ok(true) => return,
            Ok(false) => {}
            Err(_) => {
                if started.elapsed() > Duration::from_secs(600) {
                    backoff = min_backoff;
                }
                tracing::error!("QQ 通知任务异常退出，{} 秒后重启", backoff.as_secs().max(1));
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(SUPERVISOR_BACKOFF_MAX.max(min_backoff));
            }
        }
    }
}

/// Periodic catch-up pull (1b revision): a member that missed every push
/// retry converges without a restart.
pub(crate) const PULL_EVERY_SECS: u64 = 600;

/// 1b pull trigger mark: membership revision, writer-is-local, and when the
/// last pull started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PullMark {
    pub revision: u64,
    pub writer_local: bool,
    pub at: u64,
}

/// A pull is due on a new membership revision (joined, or first step after
/// a start), on becoming the writer, or `PULL_EVERY_SECS` after the last
/// one. Returns the new mark when a pull is due; `now` is the worker clock.
pub(crate) fn next_pull(
    last: Option<PullMark>,
    revision: u64,
    writer_local: bool,
    now: u64,
) -> Option<PullMark> {
    let due = match last {
        None => true,
        Some(mark) => {
            mark.revision != revision
                || (writer_local && !mark.writer_local)
                || now.saturating_sub(mark.at) >= PULL_EVERY_SECS
        }
    };
    due.then_some(PullMark {
        revision,
        writer_local,
        at: now,
    })
}

pub struct Worker {
    store: Arc<Store>,
    settings: Arc<store::SettingsReader>,
    settings_stamp: Option<store::SettingsStamp>,
    http: reqwest::Client,
    /// 25 s, no redirects: the group assistant's own client. Built once and
    /// kept, because its settings (timeouts, policy) are not operator-tunable.
    llm_http: reqwest::Client,
    tokens: Arc<TokenCache>,
    node_id: String,
    cfg: NotifyConfig,
    cfg_rev: Option<u64>,
    secret: Option<AppSecret>,
    secret_rev: Option<u64>,
    /// Sealed `notify-openid` (never printed).
    openid: OpenidState,
    /// Addendum F set metadata, the openid's AppID check, and the greatest
    /// generation fresh peers report (behind = never the sender).
    cred_meta: super::credentials::CredentialsMeta,
    openid_rebind: bool,
    cluster_generation: u64,
    policy: PolicyConfig,
    tracker: Tracker,
    ledger: NotifyLedger,
    active_messages: super::active::ActiveMessages,
    last_outcome: Option<LastOutcome>,
    binder: Binder,
    passive: Option<PassiveTarget>,
    ever_healthy: HashSet<String>,
    previous_owner: Option<String>,
    last_authority_seen: u64,
    started_at: u64,
    next_send_at: u64,
    retry_secs: u64,
    bad_credentials: bool,
    gateway: Option<GatewayTask>,
    gateway_state: (&'static str, u64, Option<String>),
    gateway_tx: mpsc::Sender<GatewayEvent>,
    gateway_rx: mpsc::Receiver<GatewayEvent>,
    /// Coalesced follow-ups ready to re-enter the ladder after J/R-flight.
    inflight_drain_tx: mpsc::Sender<events::InflightDrain>,
    inflight_drain_rx: mpsc::Receiver<events::InflightDrain>,
    authority: Authority,
    gateway_owner: bool,
    bot_profile: super::bot_profile::Status,
    bot_profile_checked: (Option<u64>, Option<u64>, u64),
    bot_resolution: authority::Resolution,
    owner_recovery: authority::Recovery,
    owner_permit: Option<authority::Permit>,
    control_initialized: bool,
    control_baseline: bool,
    control_unknown: super::bot_control::Unknown,
    control_sequence: u64,
    control_saved_at: u64,
    control_save: Option<tokio::task::JoinHandle<std::io::Result<bool>>>,
    control_snapshot: Option<Arc<super::bot_control::Snapshot>>,
    control_loaded: (Option<u64>, Option<u64>, Option<u64>),
    control_sync_failed: bool,
    owner_hint: Option<String>,
    writer: Option<NodeRef>,
    /// Fixed diagnostic code, only while no openid writer exists.
    sender_block_reason: Option<&'static str>,
    /// The node holding (or entitled to hold) the QQ gateway session, as
    /// `/status.gateway_owner` shows it. Informational, except that bind
    /// refuses while it is another node than the writer (O6).
    gateway_holder: Option<NodeRef>,
    /// A peer whose heartbeat says it may still hold a gateway session
    /// (`authority::may_identify`); this node does not identify until it
    /// has closed, gone stale or been fenced.
    gateway_blocker: Option<String>,
    /// Queued items were counted undelivered: no node is fully configured.
    no_capable_node: bool,
    cluster_cfg: Option<crate::config::Config>,
    loaded_at: u64,
    dirty: bool,
    saved_at: u64,
    /// Last published gateway/bind/sender summary; a change pushes the SSE
    /// `status` event so the panel refreshes at once.
    signature: std::sync::Mutex<String>,
    /// `(old, new, reason, seen_at)`: an owner change seen in any mode,
    /// announced once the mode is Normal.
    pending_failover: Option<(String, String, String, u64)>,
    /// The gateway stopped for good (4013/4014/4914/4915) until settings change.
    gateway_fatal: Option<String>,
    /// Resolved items that could not be delivered; attached to the next one.
    held: Vec<OutItem>,
    live_watch: LiveWatch,
    /// Index rows for watched channels that are not relayed here.
    watch_index: watch_index::WatchIndex,
    live_now: Vec<live::LiveObservation>,
    watch_channels: Vec<live::ResolvedWatchChannel>,
    /// Resolved 群开播通知关注列表; the index follows this together with
    /// [`Self::watch_channels`] so a group-only channel is still polled.
    group_channels: Vec<live::ResolvedWatchChannel>,
    /// Group fan-out detection (its own absence clock, keyed per group).
    group_live: LiveWatch,
    group_notices: group_notices::Pending,
    roster: super::groups::Roster,
    /// Per-group query rate limits: 3 s apart and 20 per hour.
    group_queries: HashMap<String, Budget>,
    /// All group reply task starts, separate from query and private budgets.
    llm_tasks: std::sync::Arc<std::sync::Mutex<HashMap<String, Budget>>>,
    /// Every assistant reply passes here first: QQ lends at most four passive
    /// replies per message, and a throttled call pauses all of them.
    gate: Arc<std::sync::Mutex<Gate>>,
    /// Admin private chat, its own budget: talking to the bot in DMs must not
    /// spend the rate limit of a group nor be spent by one.
    llm_direct: Budget,
    direct_binding: Option<super::llm::DirectBindingStamp>,
    direct_task: Option<tokio::task::AbortHandle>,
    /// Relay endpoints and keys, carried by the same record revision as the
    /// AppSecret. Never logged, never projected as plaintext.
    llm_providers: Vec<super::store::LlmProvider>,
    /// The search key, kept next to the provider keys and refreshed with them.
    llm_search_keys: std::collections::BTreeMap<String, zeroize::Zeroizing<String>>,
    llm_decide_key: zeroize::Zeroizing<String>,
    /// How many lines this group has asked the judge about, per hour.
    judge_calls: HashMap<String, budget::Budget>,
    #[cfg(test)]
    sample_roll: Option<f32>,
    /// Go-live captions already rendered or in flight, keyed by episode: the
    /// private notice and the group fan-out share one line, not two calls.
    captions: Arc<caption::Captions>,
    /// Notices that went out before their line was ready: the render kept
    /// running, and each one owes the admin a short follow-up message.
    follow_ups: Vec<caption::FollowUp>,
    /// Short-term turns and the per-group job slots. One lock, no await inside.
    llm_memory: std::sync::Arc<std::sync::Mutex<super::llm::memory::Memory>>,
    /// Pixel-only facts and extra recognition budget. Settings reloads retain
    /// both; no image bytes or per-group interpretation are cached here.
    llm_images: super::llm::image_state::Shared,
    image_generation_slots: Arc<tokio::sync::Semaphore>,
    /// Every social fact about a group: transcript, attention, fatigue, mute,
    /// sticker streak, unasked streak, heard rate and continuation anchor. Held only for
    /// short synchronous blocks, never across an await.
    pub(super) participation: std::sync::Arc<std::sync::Mutex<participation::ParticipationBook>>,
    /// Local attempt clock for `GET /v2/groups/{id}/info`, so a group without
    /// a name is not probed on every gateway event.
    name_attempts: HashMap<u32, u64>,
    limiter: commands::Limiter,
    was_membership_blocked: bool,
    /// 1b: `(membership revision, writer is local)` at the last openid pull.
    pull_key: Option<PullMark>,
    /// Items that expired while no node could send (H2 accounting).
    expired_no_sender: u32,
    warned_no_sender: bool,
    /// Bot/target fingerprint the sticky mode facts belong to.
    settings_fp: String,
    node_names: HashMap<String, String>,
    capable_nodes: (usize, usize),
    save_task: Option<tokio::task::JoinHandle<()>>,
    /// Gateway-holder term while this node holds the gateway (Addendum E
    /// rule 8); `None` stops every live-event retry at once.
    live_term: Option<u64>,
    recorder: Authority,
    recorder_edges: observer::Edges,
    recorder_observed_at: Option<u64>,
    recorder_failover: Option<(String, String, u64)>,
    last_quorum_seen: u64,
    /// Only the supervised instance publishes the recovery eligibility lease.
    running: bool,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.watch_index.follow(false, &[]);
        if let Some(permit) = &self.owner_permit {
            permit.revoke();
        }
        super::llm::memory::lock(&self.llm_memory).rotate_direct();
        if let Some(task) = self.direct_task.take() {
            task.abort();
        }
        if let Some(at) = self.recorder_observed_at.take() {
            crate::events::emit_at(at, crate::events::EventKind::RecorderStopped);
        }
        if self.running {
            super::RECORDER_LEASE.store(0, std::sync::atomic::Ordering::Release);
        }
    }
}

/// Rule 11's "wait for the local commit": the state record is written
/// synchronously (off the async thread) before a live-event send.
struct StoreCommit {
    store: Arc<Store>,
    last_outcome: Option<LastOutcome>,
    settings: String,
}

#[async_trait::async_trait]
impl super::live_events::LiveCommit for StoreCommit {
    async fn commit(&self, ledger: &NotifyLedger) -> std::io::Result<()> {
        let state = PersistedState {
            ledger: ledger.clone(),
            last_outcome: self.last_outcome.clone(),
            settings: self.settings.clone(),
        };
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || store::save_state(&store, &state).map(|_| ()))
            .await
            .map_err(|_| std::io::Error::other("state write task failed"))?
    }
}

impl Worker {
    #[allow(clippy::too_many_arguments)]
    fn outcome(
        &mut self,
        ok: bool,
        at: u64,
        mode: Option<&str>,
        code: Option<i64>,
        reason: Option<String>,
        trace_id: Option<String>,
        test: bool,
    ) {
        if !test {
            // Real sends go into the heartbeat for standbys: no reason, no ids.
            self.ledger.record_last_send(at, ok, code, mode);
        }
        self.last_outcome = Some(LastOutcome {
            ok,
            at,
            mode: mode.map(str::to_string),
            code,
            reason: reason.map(|reason| self.mask(&reason)),
            trace_id,
            node_id: self.node_id.clone(),
            test,
            status: None,
        });
    }

    /// Off the async thread (the store fsyncs). Writes stay in order: a new
    /// save waits for the previous one; until then the state stays dirty.
    fn save_state(&mut self, now: u64) {
        self.active_messages.reconcile(&mut self.ledger);
        if self
            .save_task
            .as_ref()
            .is_some_and(|task| !task.is_finished())
        {
            self.dirty = true;
            return;
        }
        let state = PersistedState {
            ledger: self.ledger.clone(),
            last_outcome: self.last_outcome.clone(),
            settings: self.settings_fp.clone(),
        };
        let store = Arc::clone(&self.store);
        let write = move || {
            if let Err(error) = store::save_state(&store, &state) {
                tracing::debug!("QQ 通知状态保存失败：{}", error);
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => self.save_task = Some(handle.spawn_blocking(write)),
            Err(_) => write(),
        }
        self.dirty = false;
        self.saved_at = now;
    }

    fn publish(&self, now: u64, digest: &ClusterDigest) {
        let status = self.status(now, digest);
        self.publish_status(status);
    }

    /// The `/api/notify/status` body this worker owns (no openid, ever).
    pub fn status(&self, now: u64, digest: &ClusterDigest) -> serde_json::Value {
        let ledger = &self.ledger;
        let watched_accounts: HashSet<_> = self
            .watch_channels
            .iter()
            .chain(self.group_channels.iter())
            .flat_map(|channel| {
                channel
                    .accounts
                    .iter()
                    .map(|(p, id)| super::config::watch_account_ident(p, id))
            })
            .collect();
        let live_accounts: Vec<_> = self
            .live_now
            .iter()
            .map(|obs| obs.ident())
            .filter(|ident| watched_accounts.contains(ident))
            .collect();
        let live_entries: Vec<_> = {
            let mut names = HashSet::new();
            self.watch_channels
                .iter()
                .chain(self.group_channels.iter())
                .filter(|channel| channel.live_info(&self.live_now).is_some())
                .filter(|channel| names.insert((channel.kind, channel.name.as_str())))
                .map(|channel| serde_json::json!({"kind":channel.kind,"name":channel.name}))
                .collect()
        };
        let mut status = serde_json::json!({
            "worker": "running",
            "node_id": self.node_id,
            "enabled": self.cfg.enabled,
            "capable": self.capable(),
            "credentials_ready": self.credentials_ready(),
            "bad_credentials": self.bad_credentials,
            "openid_set": self.openid.is_set(),
            "openid_bound_at": self.openid.bound_at,
            "openid_revision": self.openid.revision,
            "authority": self.authority.as_str(),
            "openid_writer": self.writer,
            "gateway_owner": self.gateway_holder,
            "owner_node": self.owner_hint,
            "cluster_enabled": digest.enabled,
            "cluster_quorum": !digest.enabled || digest.quorum,
            "sender_block_reason": self.sender_block_reason,
            "gateway": {
                "state": self.gateway_state.0,
                "since": self.gateway_state.1,
                "reason": self.gateway_state.2,
            },
            "bind": self.binder.view(now, &self.node_id),
            "open_incidents": self.tracker.open_incidents(),
            "queued": self.tracker.queued(),
            "next_retry_at": (self.next_send_at > now).then_some(self.next_send_at),
            "local_last_send": self.last_outcome,
            "quota": {
                "active_day": ledger.active_today(now),
                "active_day_limit": null,
                "rate_limited_until": (ledger.rate_limited_until > now).then_some(ledger.rate_limited_until),
                "wakeups_left": ledger.wakeups_left(now),
                "admin_last_message_at": ledger.wakeup.admin_last_c2c_at,
                "passive_window": self.passive.as_ref().is_some_and(|p| p.usable(now)),
                "wakeup_remaining": ledger.wakeups_left(now).unwrap_or(0),
                "wakeup_reserve": super::live_events::WAKEUP_RESERVE_FOR_ALERTS,
                "wakeup_next_close_at": super::live_events::wakeup_next_close_at(ledger, now),
                "passive_window_open": self.passive.as_ref().is_some_and(|p| p.usable(now)),
            },
            "modes": {
                "active_unavailable": ledger.modes.active_unavailable(now),
                "admin_rejected": ledger.modes.admin_rejected(),
                "markdown_unsupported": ledger.modes.markdown_unsupported(),
            },
            "undelivered": ledger.undelivered_pending(),
            "last_reason": ledger.last_reason,
            "held_resolved": self.held.len(),
            "expired_no_sender": self.expired_no_sender,
            "warning": self.no_capable_node.then_some(WARNING_NO_CAPABLE_NODE),
            "capable_nodes": self.capable_nodes.0,
            "cluster_nodes": self.capable_nodes.1,
            "commands_enabled": self.cfg.commands_enabled,
            "image_collection": super::llm::image_state::lock(&self.llm_images)
                .view(self.cfg.llm.image_extra_hourly),
            "live_events_enabled": self.cfg.live_events_enabled,
            "pending_live_events": ledger.live.pending(),
            "active_push": ledger
                .live
                .active_push
                .get(&self.node_id)
                .map(|push| push.view(now))
                .unwrap_or_else(super::live_events::ActivePush::empty_view),
            "watch": {
                "enabled": self.cfg.watch.enabled,
                "channels": self.cfg.watch.channels.len(),
                "live": live_accounts,
                "live_entries": live_entries,
            },
        });
        status["bot_profile"] = serde_json::to_value(&self.bot_profile).unwrap_or_default();
        status["dropped"] = super::dropped();
        status["recorder"] = self.recorder.as_str().into();
        status
    }

    fn publish_bilibili_context(&self) {
        if self.running {
            super::bilibili::publish_context(
                self.owner_permit.clone(),
                Arc::clone(&self.store),
                Arc::clone(&self.settings),
                Arc::clone(&self.llm_memory),
                Arc::clone(&self.llm_images),
                self.llm_http.clone(),
                self.cluster_cfg.clone(),
            );
        }
    }

    fn publish_status(&self, status: serde_json::Value) {
        self.publish_bilibili_context();
        let signature = format!(
            "{}|{:?}|{}|{}|{}|{:?}|{:?}|{}|{}|{}|{:?}|{}",
            self.gateway_state.0,
            self.binder.state(),
            self.authority.as_str(),
            self.capable(),
            self.ledger.undelivered_pending(),
            self.last_outcome.as_ref().map(|o| (o.ok, o.at)),
            self.writer,
            self.openid.revision,
            self.bad_credentials,
            status["cluster_quorum"],
            self.sender_block_reason,
            status["watch"]["live_entries"],
        );
        {
            let mut shared = super::shared();
            shared.ledger = self.ledger.clone();
            shared.capable = self.capable();
            shared.authority = matches!(self.authority, Authority::Primary | Authority::Delegate);
            shared.status = status;
            shared.writer = self.writer.clone();
            shared.gateway_held = self.gateway.is_some();
            shared.appsecret_set = self.secret.is_some();
            shared.appid_set = !self.cfg.qq.app_id.trim().is_empty();
            shared.openid_set = self.openid.is_set();
            shared.credentials_generation = self.cred_meta.generation;
            shared.openid_rebind = self.openid_rebind;
            shared.bot_profile = Some(self.bot_profile.clone());
            shared.bot_owner = Some(self.bot_resolution.view.clone());
            shared.writer_permit = self.owner_permit.clone();
        }
        let mut last = self.signature.lock().unwrap_or_else(|e| e.into_inner());
        if *last != signature {
            *last = signature;
            #[cfg(not(test))]
            crate::webui::events::publish("status");
        }
    }

    /// `{node_id, is_local}` of the node that really holds the QQ gateway
    /// session (`/status.gateway_owner`, informational): this node while its
    /// session task runs, else the peer whose heartbeat says it holds one
    /// (`authority::may_identify`), else null (e.g. the handoff gap, or
    /// `keep_online` off between bind windows).
    fn gateway_owner_ref(&self) -> Option<NodeRef> {
        if self.gateway.is_some() {
            return Some(NodeRef {
                node_id: self.node_id.clone(),
                is_local: true,
            });
        }
        self.gateway_blocker.clone().map(|node_id| NodeRef {
            node_id,
            is_local: false,
        })
    }
}

fn build_http(cfg: &NotifyConfig) -> reqwest::Client {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(15));
    if let Some(proxy) = cfg
        .qq
        .proxy
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        match reqwest::Proxy::all(proxy) {
            Ok(proxy) => builder = builder.proxy(proxy),
            Err(_) => tracing::warn!("QQ 通知代理地址无效，已直连"),
        }
    }
    builder.build().unwrap_or_default()
}

#[cfg(test)]
#[path = "tests/supervisor.rs"]
mod tests;
