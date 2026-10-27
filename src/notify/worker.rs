//! Notifier worker and supervisor (design §4–§8, review §0.2–§0.3).
//!
//! The supervisor owns the command receiver and restarts a panicked worker,
//! so the channel never closes under the WebUI. The worker loop waits on the
//! cluster wake-up, commands, gateway events and its own next deadline.
//! Retries are deadlines, never inline sleeps.

use super::authority::{self, Authority, DecideInput};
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
/// Keep the gateway this long after losing execution authority, so a
/// momentary sender-status flap does not reconnect the session.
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
/// The assistant's own @ budget. Same floor as 查询 and the same hourly cap:
/// a group that talks a lot must not spend more than it would on queries.
const LLM_AT_MIN_SECS: u64 = 3;
const LLM_AT_PER_HOUR: u32 = 20;
/// Admin private chat: one reply per 5 s, 60 per hour. Slower than a group `@`
/// on purpose — a person typing to the bot directly deserves the headroom, and
/// there is only one of them, so the hourly cap is the real guard.
const LLM_DIRECT_MIN_SECS: u64 = 5;
const LLM_DIRECT_PER_HOUR: u32 = 60;
/// Unasked replies (the bot's name came up, or someone quoted it): one per 45 s
/// and at most 10 an hour per group. Deliberately the tightest of the three —
/// a group that did not address the bot hears from it at most once a minute.
const LLM_AUTO_MIN_SECS: u64 = 45;
const LLM_AUTO_PER_HOUR: u32 = 10;
/// What counts as calling the bot by name. Compared after whitespace is removed
/// (so 「大 肥 鱼」 still matches) and ASCII is lowercased (for the day an alias
/// grows letters).
const BOT_ALIASES: &[&str] = &["大肥鱼", "肥鱼", "小助手"];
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

/// `查询` / `/查询` / `%查询`, whitespace and leftover `<@…>` tags ignored.
fn is_group_query(content: &str) -> bool {
    commands::parse_query(content)
}

/// Does this text call the bot by name?
///
/// Whitespace is removed before comparing so a spaced-out 「大 肥 鱼」 still
/// counts; ASCII is lowercased for aliases that contain letters. The aliases
/// are a constant, not a setting: a name an admin could edit into 「的」 would
/// answer every message in every group.
fn calls_bot(content: &str) -> bool {
    let mut squeezed = String::with_capacity(content.len());
    for ch in content.chars() {
        if !ch.is_whitespace() {
            squeezed.extend(ch.to_lowercase());
        }
    }
    BOT_ALIASES.iter().any(|alias| squeezed.contains(alias))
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

/// A rolling-hour budget for one conversation: at most one reply every
/// `min_secs`, and at most `per_hour` inside any hour. One struct for the four
/// tables (查询 / 助手 @ / 自动搭话 / 私聊) because the arithmetic is identical
/// and four copies would drift apart.
#[derive(Debug, Default)]
struct Budget {
    window_start: u64,
    count: u32,
    last_at: u64,
}

impl Budget {
    fn allow(&mut self, now: u64, min_secs: u64, per_hour: u32) -> bool {
        if now.saturating_sub(self.window_start) >= 3600 {
            self.window_start = now;
            self.count = 0;
        }
        if now.saturating_sub(self.last_at) < min_secs || self.count >= per_hour {
            return false;
        }
        self.count += 1;
        self.last_at = now;
        true
    }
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
) {
    crate::events::wait_sealed().await;
    supervise_loop(
        commands,
        events,
        SUPERVISOR_BACKOFF_MIN,
        move |commands, events| {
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
                let mut worker = Worker::new(store, node_id);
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
    authority: Authority,
    gateway_owner: bool,
    owner_hint: Option<String>,
    /// The single openid writer (`authority::openid_writer`).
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
    /// When this node stopped being the execution primary (hysteresis).
    lost_primary_at: Option<u64>,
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
    roster: super::groups::Roster,
    /// Per-group query rate limits: 3 s apart and 20 per hour.
    group_queries: HashMap<String, Budget>,
    /// The assistant's own budget, kept apart so chatter can never eat the
    /// 3 s window a 查询 needs.
    llm_queries: HashMap<String, Budget>,
    /// Every assistant reply passes here first: QQ lends at most four passive
    /// replies per message, and a throttled call pauses all of them.
    gate: Arc<std::sync::Mutex<Gate>>,
    /// Admin private chat, its own budget: talking to the bot in DMs must not
    /// spend the rate limit of a group nor be spent by one.
    llm_direct: Budget,
    /// Unasked replies, per group and on their own budget: the full-message
    /// stream can be busy, so a slow group must not be starved by a chatty one
    /// and one chatty group must not starve itself.
    llm_auto: HashMap<String, Budget>,
    /// Relay endpoints and keys, carried by the same record revision as the
    /// AppSecret. Never logged, never projected as plaintext.
    llm_providers: Vec<super::store::LlmProvider>,
    /// Short-term turns and the per-group job slots. One lock, no await inside.
    llm_memory: std::sync::Arc<std::sync::Mutex<super::llm::memory::Memory>>,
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
    /// A new gateway holder takes the next term; losing it drops the term.
    fn update_live_term(&mut self) {
        if self.gateway_owner {
            if self.live_term.is_none() {
                let term = self.ledger.live.term + 1;
                self.ledger.live.term = term;
                self.live_term = Some(term);
                self.dirty = true;
            }
        } else {
            self.live_term = None;
        }
    }

    /// The streaming runtime's source/end signal (recorded on any node; the
    /// gateway holder sends after the heartbeat carries it).
    pub fn on_live_signal(&mut self, signal: super::live_events::LiveSignal, now: u64) {
        use super::live_events::{LiveSignal, SourceOutcome};
        let changed = match signal {
            LiveSignal::Source(info) => match self.ledger.live.source(&info, now) {
                SourceOutcome::Started(generation) => {
                    tracing::info!("QQ 开播通知：第 {} 场直播开始", generation);
                    true
                }
                SourceOutcome::Switched(generation, switch_seq) => {
                    tracing::info!(
                        "QQ 换台通知：第 {} 场直播第 {} 次换台",
                        generation,
                        switch_seq
                    );
                    true
                }
                SourceOutcome::Same(_) => false,
            },
            LiveSignal::Ended(cause, detail) => {
                let ended = self.ledger.live.end_with(now, cause, detail);
                if ended {
                    // The operator reads the same 结束原因 wording the notice
                    // uses, never the wire code (`source_ended`).
                    tracing::info!(
                        "QQ 下播通知：结束原因 {}",
                        cause.notice_label(self.ledger.live.broadcast.newest_source())
                    );
                }
                ended
            }
        };
        if changed {
            self.ledger.touch(&self.node_id, now);
            self.dirty = true;
            self.save_state(now);
        }
    }

    /// Addendum E ladder for due 开播/换台/下播 notices (gateway holder only).
    async fn deliver_live(&mut self, now: u64) {
        let term = self
            .live_term
            .filter(|_| self.gateway_owner && self.capable());
        if term.is_none() || self.ledger.live.due_events().is_empty() {
            return;
        }
        let Some(sink) = self.sink() else {
            return;
        };
        // Older background saves land first so they never overwrite a record.
        if let Some(task) = self.save_task.take() {
            let _ = task.await;
        }
        let commit = StoreCommit {
            store: Arc::clone(&self.store),
            last_outcome: self.last_outcome.clone(),
            settings: self.settings_fp.clone(),
        };
        let mut passive = self.passive.take();
        let sender_name = self
            .node_names
            .get(&self.node_id)
            .map(String::as_str)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(&self.node_id);
        let report = {
            let mut driver = super::live_events::Driver {
                ledger: &mut self.ledger,
                passive: passive.as_mut(),
                term,
                node: &self.node_id,
                sender_name,
                enabled: self.cfg.live_events_enabled,
                now,
            };
            super::live_events::drive(&mut driver, &sink, &commit).await
        };
        self.passive = passive;
        self.apply_live_report(&report, now);
    }

    fn apply_live_report(&mut self, report: &super::live_events::DriveReport, now: u64) {
        if let Some((code, since, month_sent)) = report.refusal_began {
            tracing::warn!(
                "QQ 主动推送被拒绝 (code {})，自 {} 起；本月已送达主动推送 {} 条",
                code,
                super::live_events::rfc3339(since),
                month_sent
            );
        }
        for (kind, channel) in &report.delivered {
            let month_sent = self
                .ledger
                .live
                .active_push
                .get(&self.node_id)
                .map(|push| push.month_sent)
                .unwrap_or(0);
            tracing::info!(
                "QQ {}通知已送达 ({})；本月主动推送 {} 条",
                if *kind == super::live_events::LiveKind::LiveStart {
                    "开播"
                } else {
                    "下播"
                },
                channel.as_str(),
                month_sent
            );
            self.outcome(true, now, Some(channel.as_str()), None, None, None, false);
        }
        if !report.skipped.is_empty() {
            self.outcome(
                false,
                now,
                None,
                None,
                Some("额度不足，已挂起".into()),
                None,
                false,
            );
            if let Some(outcome) = self.last_outcome.as_mut() {
                outcome.status = Some("skipped_quota".into());
            }
        }
        if report.changed {
            self.ledger.touch(&self.node_id, now);
            self.dirty = true;
        }
    }

    pub fn new(store: Arc<Store>, node_id: String) -> Self {
        let mut persisted = store::load_state(&store);
        let (gateway_tx, gateway_rx) = mpsc::channel(GATEWAY_EVENTS);
        let now = now_secs();
        persisted.ledger.clamp_future(now);
        persisted.ledger.local = node_id.clone();
        super::card_font::adopt(&store);
        let mut worker = Self {
            store,
            http: reqwest::Client::new(),
            llm_http: build_llm_http(),
            tokens: Arc::new(TokenCache::default()),
            node_id,
            cfg: NotifyConfig::default(),
            cfg_rev: None,
            cred_meta: Default::default(),
            openid_rebind: false,
            cluster_generation: 0,
            secret: None,
            secret_rev: None,
            openid: OpenidState::default(),
            policy: PolicyConfig::from_config(&NotifyConfig::default()),
            tracker: Tracker::default(),
            ledger: persisted.ledger,
            last_outcome: persisted.last_outcome,
            binder: Binder::default(),
            passive: None,
            ever_healthy: HashSet::new(),
            previous_owner: None,
            last_authority_seen: now,
            started_at: now,
            next_send_at: 0,
            retry_secs: RETRY_MIN_SECS,
            bad_credentials: false,
            gateway: None,
            gateway_state: ("off", now, None),
            gateway_tx,
            gateway_rx,
            authority: Authority::None,
            gateway_owner: false,
            owner_hint: None,
            writer: None,
            sender_block_reason: None,
            gateway_holder: None,
            gateway_blocker: None,
            no_capable_node: false,
            cluster_cfg: None,
            loaded_at: 0,
            dirty: false,
            saved_at: now,
            signature: std::sync::Mutex::new(String::new()),
            pending_failover: None,
            lost_primary_at: None,
            gateway_fatal: None,
            held: Vec::new(),
            live_watch: LiveWatch::default(),
            watch_index: watch_index::WatchIndex::default(),
            live_now: Vec::new(),
            watch_channels: Vec::new(),
            group_channels: Vec::new(),
            group_live: LiveWatch::default(),
            roster: super::groups::Roster::default(),
            group_queries: HashMap::new(),
            llm_queries: HashMap::new(),
            gate: Arc::new(std::sync::Mutex::new(Gate::new())),
            llm_direct: Budget::default(),
            llm_auto: HashMap::new(),
            llm_providers: Vec::new(),
            llm_memory: std::sync::Arc::new(std::sync::Mutex::new(
                super::llm::memory::Memory::new(),
            )),
            name_attempts: HashMap::new(),
            limiter: commands::Limiter::default(),
            was_membership_blocked: false,
            pull_key: None,
            expired_no_sender: 0,
            warned_no_sender: false,
            settings_fp: persisted.settings,
            node_names: HashMap::new(),
            capable_nodes: (0, 0),
            save_task: None,
            live_term: None,
            recorder: Authority::None,
            recorder_edges: observer::Edges::default(),
            recorder_observed_at: None,
            recorder_failover: None,
            last_quorum_seen: now,
            running: false,
        };
        worker.reload_settings();
        worker
    }

    async fn run(
        &mut self,
        commands: &mut mpsc::Receiver<Command>,
        events: &mut mpsc::Receiver<Arc<crate::events::Event>>,
        wake: &'static Notify,
    ) {
        self.running = true;
        self.watch_index.start();
        loop {
            let now = now_secs();
            if now.saturating_sub(self.loaded_at) >= CONFIG_RELOAD_SECS
                || self.cluster_cfg.is_none()
            {
                self.reload_cluster_config().await;
                self.reload_settings();
            }
            self.step(now).await;
            let deadline = self.next_deadline(now);
            let sleep =
                tokio::time::sleep(Duration::from_secs(deadline.saturating_sub(now).max(1)));
            tokio::select! {
                _ = wake.notified() => {}
                _ = sleep => {}
                command = commands.recv() => match command {
                    Some(command) => self.handle_command(command).await,
                    None => return,
                },
                Some(event) = self.gateway_rx.recv() => {
                    self.handle_gateway_event(event).await;
                }
                Some(event) = events.recv() => {
                    if let Some(signal) = super::bus::map(&event) {
                        self.on_live_signal(signal, event.at);
                        self.deliver_live(now_secs()).await;
                    }
                }
            }
        }
    }

    async fn reload_cluster_config(&mut self) {
        if let Ok(cfg) = crate::config::load_config().await {
            if !cfg.cluster.node_id.is_empty() {
                self.node_id = cfg.cluster.node_id.clone();
                self.ledger.local = self.node_id.clone();
            }
            self.cluster_cfg = Some(cfg);
        }
        self.loaded_at = now_secs();
    }

    /// Load `notify-config` / `notify-secrets` / `notify-openid` when their
    /// revisions moved.
    pub fn reload_settings(&mut self) {
        // Addendum F rule 8: seed generation 1 from local credentials.
        if let Err(error) = super::credentials::seed_if_needed(
            &self.store,
            &self.node_id,
            now_secs(),
            self.gateway.is_some(),
        ) {
            tracing::warn!("QQ 通知凭据同步初始化失败 ({:?})", error.kind());
        }
        for list in [
            super::watch_sync::List::Private,
            super::watch_sync::List::Group,
        ] {
            if let Err(error) =
                super::watch_sync::seed_if_needed(list, &self.store, &self.node_id, now_secs())
            {
                tracing::warn!("QQ 通知关注列表同步初始化失败 ({:?})", error.kind());
            }
        }
        match store::load_settings(&self.store) {
            Ok(snapshot) => self.apply_settings_snapshot(snapshot),
            Err(error) => tracing::warn!("QQ 通知设置读取失败 ({:?})", error.kind()),
        }
    }

    /// Apply one fully parsed committed set. No field may be re-read from
    /// the live store while an AppID/binding save can be committing.
    fn apply_settings_snapshot(&mut self, snapshot: store::SettingsSnapshot) {
        let meta = snapshot.credentials;
        if meta != self.cred_meta {
            // Re-check the openid against the AppID it was bound under.
            self.openid.record_revision = None;
            self.cred_meta = meta;
        }
        let (cfg, revision) = snapshot.config;
        let (secret, secret_revision) = snapshot.secret;
        self.roster = snapshot.groups;
        // Same record revision as the secret, so a save cannot pair a new
        // AppSecret with a stale relay list.
        self.llm_providers = snapshot.llm_providers;
        let mut openid = snapshot.openid;
        // Any save of the settings or the secret clears `bad_credentials`
        // (contract: "clears on the next successful READY or on a save").
        let mut saved = false;
        let mut credentials_changed = false;
        if revision != self.cfg_rev {
            saved = true;
            credentials_changed |= cfg.qq != self.cfg.qq;
            self.policy = PolicyConfig::from_config(&cfg);
            self.http = build_http(&cfg);
            self.cfg = cfg;
            self.cfg_rev = revision;
        }
        if secret_revision != self.secret_rev {
            saved = true;
            credentials_changed = true;
            self.secret = secret;
            self.secret_rev = secret_revision;
        }
        let rebind = self
            .cred_meta
            .openid_rebind(openid.is_set(), &self.cfg.qq.app_id);
        if rebind {
            openid.openid = None;
            openid.bound_at = None;
            openid.via = None;
        }
        if rebind != self.openid_rebind {
            if rebind {
                // Fixed text: names the records, never the openid or AppID.
                tracing::warn!(
                    "notify-openid 的绑定未关联当前 AppID（notify-credentials 无匹配的 openid_appid），开播通知暂停，请重新绑定"
                );
            }
            self.openid.record_revision = None;
            self.openid_rebind = rebind;
        }
        if openid.record_revision != self.openid.record_revision {
            if openid.openid != self.openid.openid {
                self.next_send_at = 0;
            }
            if !openid.is_set()
                && matches!(self.binder.state(), super::bind::BindState::Bound { .. })
            {
                // Unbound after a bind: the bind view goes back to idle.
                self.binder.cancel();
            }
            self.openid = openid;
        }
        if saved {
            // Stop refusing calls and retry a gateway that stopped for good.
            self.bad_credentials = false;
            self.gateway_fatal = None;
            self.next_send_at = 0;
        }
        if credentials_changed {
            // New credentials or endpoints: forget the old token and session.
            self.tokens = Arc::new(TokenCache::default());
            self.gateway = None;
            // A cancelled task may already have queued C2C/READY/Closed
            // events. A fresh channel also rejects later sends from that
            // old task; draining alone would leave that race open.
            (self.gateway_tx, self.gateway_rx) = mpsc::channel(GATEWAY_EVENTS);
            self.gateway_state = ("off", now_secs(), None);
            self.binder.cancel();
            self.passive = None;
        }
        // Sticky mode facts belong to one bot and one admin. Reset them only
        // when those really changed, including while this process was down;
        // never just because the process started.
        let fingerprint = self.fingerprint();
        if fingerprint != self.settings_fp {
            if !self.settings_fp.is_empty() {
                self.ledger.modes.reset_at = now_secs();
                self.dirty = true;
            }
            self.settings_fp = fingerprint;
        }
        self.fetch_group_names(now_secs());
    }

    /// Ask the whitelisted info endpoint for a missing display name. One
    /// request per group per `GROUP_NAME_RETRY_SECS`, off the tick.
    fn fetch_group_names(&mut self, now: u64) {
        let missing: Vec<(u32, String)> = self
            .roster
            .groups
            .iter()
            .filter(|entry| entry.name.is_none() && !entry.openid.is_empty())
            .filter(|entry| {
                now.saturating_sub(
                    self.name_attempts
                        .get(&entry.local_id)
                        .copied()
                        .unwrap_or(0),
                ) >= GROUP_NAME_RETRY_SECS
            })
            .map(|entry| (entry.local_id, entry.openid.clone()))
            .collect();
        if missing.is_empty() {
            return;
        }
        let Some(sender) = self.group_sender() else {
            return;
        };
        let store = Arc::clone(&self.store);
        let node = self.node_id.clone();
        for (local_id, openid) in missing {
            self.name_attempts.insert(local_id, now);
            let sender = sender.clone();
            let store = Arc::clone(&store);
            let node = node.clone();
            tokio::spawn(async move {
                let Some(token) = group_send::token(&sender).await else {
                    return;
                };
                let info =
                    super::qq::api::group_info(&sender.http, &sender.api_base, &token, &openid)
                        .await;
                let Some(name) = info.name else {
                    tracing::debug!(
                        "QQ 群名未取到 (http {}, code {:?})",
                        info.result.http_status,
                        info.result.code
                    );
                    return;
                };
                match super::groups::set_auto_name(&store, local_id, &name, &node, now_secs()) {
                    Ok(true) => {
                        let _ = super::send_command(Command::Reload);
                    }
                    Ok(false) => {}
                    Err(error) => tracing::debug!("QQ 群名保存失败 ({:?})", error.kind()),
                }
            });
        }
    }

    fn fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(self.cfg.qq.app_id.trim().as_bytes());
        hasher.update([0]);
        hasher.update(
            self.openid
                .openid
                .as_ref()
                .map(|id| id.expose())
                .unwrap_or_default()
                .as_bytes(),
        );
        hasher.update([0]);
        hasher.update(self.secret_rev.unwrap_or(0).to_le_bytes());
        hasher
            .finalize()
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    fn credentials_ready(&self) -> bool {
        !self.cfg.qq.app_id.trim().is_empty() && self.secret.is_some() && !self.bad_credentials
    }

    fn capable(&self) -> bool {
        self.cfg.enabled
            && self.credentials_ready()
            && self.openid.is_set()
            && !self.credentials_behind()
    }

    /// Addendum F rule 9: a node that has not received the cluster's set
    /// generation yet is never the sender.
    fn credentials_behind(&self) -> bool {
        self.cluster_generation > self.cred_meta.generation
    }

    fn openid_value(&self) -> Option<&str> {
        self.openid.openid.as_ref().map(|id| id.expose())
    }

    /// Reason text for the status, the ledger, a log line or a response:
    /// the exact openid becomes `<set>`, then `mask_ids`.
    fn mask(&self, text: &str) -> String {
        mask_reason(text, self.openid_value())
    }

    fn sink(&self) -> Option<QqSink> {
        let secret = self.secret.clone()?;
        Some(QqSink {
            http: self.http.clone(),
            tokens: Arc::clone(&self.tokens),
            target: QqTarget {
                app_id: self.cfg.qq.app_id.trim().to_string(),
                secret,
                openid: self.openid_value().unwrap_or_default().to_string(),
                api_base: self.cfg.qq.api_base().to_string(),
                token_url: self.cfg.qq.token_url().to_string(),
            },
        })
    }

    fn next_deadline(&self, now: u64) -> u64 {
        let mut deadline = now + IDLE_TICK_SECS;
        // A node that cannot send ignores its queue for the timer (no 1 Hz
        // spin on standbys); a retry waits for next_send_at.
        let with_queue = self.authority != Authority::None && now >= self.next_send_at;
        if let Some(at) = self.tracker.next_deadline(&self.policy, with_queue) {
            deadline = deadline.min(at.max(self.next_send_at));
        }
        if self.next_send_at > now && self.tracker.queued() > 0 {
            deadline = deadline.min(self.next_send_at);
        }
        if self.binder.waiting(now) {
            deadline = deadline.min(now + 1);
        }
        if self.live_term.is_some() {
            if let Some(at) = self.ledger.live.next_retry_at() {
                deadline = deadline.min(at.max(now + 1));
            }
        }
        deadline
    }

    pub fn digest(&self, now: u64) -> ClusterDigest {
        match &self.cluster_cfg {
            Some(cfg) => authority::read_digest(cfg, now),
            None => ClusterDigest {
                now,
                local: self.node_id.clone(),
                ..Default::default()
            },
        }
    }

    async fn step(&mut self, now: u64) {
        let mut digest = self.digest(now);
        let membership_blocked =
            digest.enabled && crate::cluster::membership::membership_block_reason().is_some();
        if self.was_membership_blocked && !membership_blocked {
            // A membership change was installed: reload the member set now,
            // not up to 30 s later.
            self.reload_cluster_config().await;
            digest = self.digest(now);
        }
        self.was_membership_blocked = membership_blocked;
        let cluster = digest.enabled && !membership_blocked;
        self.step_with(now, digest, membership_blocked).await;
        if cluster {
            self.maybe_pull(now);
        }
    }

    /// 1b: pull the openid once after joining (or starting) at a membership
    /// revision, once on becoming the writer, and every 10 minutes.
    fn maybe_pull(&mut self, now: u64) {
        let Ok((revision, _)) = super::openid_sync::current_members(&self.store) else {
            return;
        };
        let store = Arc::clone(&self.store);
        let node = self.node_id.clone();
        self.maybe_pull_at(now, revision, move || {
            super::openid_sync::spawn_pull(store, node)
        });
    }

    /// The pull decision with the start injected (F1 worker-level test).
    /// Addendum F rule 9: a node that just became a full member (new
    /// revision) pulls the whole set right away.
    pub(crate) fn maybe_pull_at(&mut self, now: u64, revision: u64, start: impl FnOnce()) {
        let writer_local = self.writer.as_ref().is_some_and(|writer| writer.is_local);
        if let Some(mark) = next_pull(self.pull_key, revision, writer_local, now) {
            self.pull_key = Some(mark);
            start();
        } else if let Some(mark) = self.pull_key.as_mut() {
            // Losing the writer role updates the mark without a pull.
            mark.writer_local = writer_local;
        }
    }

    async fn step_with(&mut self, now: u64, digest: ClusterDigest, membership_blocked: bool) {
        self.apply_digest(&digest, membership_blocked, now);
        let mut seen = digest.live.clone();
        if let Some(status) = crate::webui::state::get_status_cache() {
            seen.extend(live::observations(&status));
        }
        self.channel_live(now, &seen);
        self.manage_gateway(now);
        self.deliver(now, &digest).await;
        self.deliver_live(now).await;
        self.publish(now, &digest);
        if self.dirty && now.saturating_sub(self.saved_at) >= STATE_SAVE_SECS {
            self.save_state(now);
        }
    }

    /// Everything that does not touch the network. Separate for tests.
    pub fn apply_digest(&mut self, digest: &ClusterDigest, membership_blocked: bool, now: u64) {
        let before = self.ledger.clone();
        self.cluster_generation = authority::latest_generation(digest, self.cred_meta.generation);
        for peer in &digest.peer_ledgers {
            // A peer with a fast clock must not poison the shared state.
            let mut peer = peer.clone();
            peer.clamp_future(now);
            self.ledger.join(&peer);
        }
        for node in &digest.nodes {
            if node.healthy {
                self.ever_healthy.insert(node.id.clone());
            }
        }
        self.node_names = digest
            .nodes
            .iter()
            .filter(|node| !node.name.trim().is_empty())
            .map(|node| (node.id.clone(), node.name.clone()))
            .collect();
        self.capable_nodes = if digest.enabled {
            let capable = digest
                .nodes
                .iter()
                .filter(|node| {
                    if node.id == digest.local {
                        self.capable()
                    } else {
                        node.fresh
                            && node.notify_capable
                            && authority::credentials_current(node, self.cluster_generation)
                    }
                })
                .count();
            (capable, digest.nodes.len())
        } else {
            (usize::from(self.capable()), 1)
        };
        // The QQ gateway follows the sender authority (= the openid writer):
        // the owner, or the delegate while one sends for an owner without
        // the openid. One session per bot, on the node that can bind.
        self.writer = authority::openid_writer(
            digest,
            membership_blocked,
            self.capable(),
            self.cred_meta.generation,
        )
        .map(|(node_id, is_local)| NodeRef { node_id, is_local });
        if !self.writer.as_ref().is_some_and(|writer| writer.is_local) && self.binder.waiting(now) {
            // Hysteresis may retain the old gateway, never its right to bind.
            self.binder.cancel();
        }
        self.sender_block_reason =
            authority::sender_block_reason(digest, membership_blocked, self.writer.is_some());
        let primary =
            self.writer.as_ref().is_some_and(|writer| writer.is_local) && self.credentials_ready();
        if primary {
            self.lost_primary_at = None;
        } else if self.gateway_owner && self.lost_primary_at.is_none() {
            self.lost_primary_at = Some(now);
        }
        self.gateway_owner = primary;
        self.update_live_term();
        self.owner_hint = if digest.enabled {
            digest.owner.clone()
        } else {
            Some(self.node_id.clone())
        };
        self.gateway_blocker = authority::may_identify(digest).err();
        self.gateway_holder = self.gateway_owner_ref();
        self.authority = authority::decide(&DecideInput {
            digest,
            membership_blocked,
            capable: self.capable(),
            local_generation: self.cred_meta.generation,
            strict_single_sender: self.cfg.strict_single_sender,
            no_quorum_grace_secs: self.cfg.no_quorum_grace_secs,
            last_authority_seen: self.last_authority_seen,
        });
        if matches!(self.authority, Authority::Primary | Authority::Delegate)
            || authority::peer_has_authority(digest, self.cred_meta.generation)
        {
            self.last_authority_seen = now;
        }
        self.binder.tick(now);

        // Capture the shared digest's owner transition before recording or
        // the QQ-enabled early return. The recorder needs the same fact when
        // a disabled notifier observes a failure during the handoff hold.
        if digest.enabled && digest.owner.is_some() && digest.owner != self.previous_owner {
            if let Some((old, new, reason)) =
                observer::failover(self.previous_owner.as_deref(), digest)
            {
                self.recorder_failover = Some((old.clone(), new.clone(), now));
                if self.cfg.enabled {
                    self.pending_failover = Some((old, new, reason, now));
                }
            }
            self.previous_owner = digest.owner.clone();
        } else if !digest.enabled {
            self.previous_owner = digest.owner.clone();
        }
        self.record_digest(digest, membership_blocked, now);

        if !self.cfg.enabled {
            self.tracker = Tracker::default();
            return;
        }
        let mode = if membership_blocked
            || digest.handoff_pending
            || now.saturating_sub(self.started_at) < STARTUP_GRACE_SECS
        {
            Mode::Freeze
        } else if digest.enabled && digest.peer_count > 0 && !digest.quorum {
            Mode::Minority
        } else {
            Mode::Normal
        };
        let conditions = observer::conditions(digest, &self.ever_healthy);
        self.tracker.reconcile(now, &conditions, mode, &self.policy);
        if digest.enabled && !digest.members.is_empty() && !membership_blocked {
            // Removed through membership: not recovered, just gone.
            let members: HashSet<&str> = digest.members.iter().map(String::as_str).collect();
            self.tracker.forget_nodes(|node| !members.contains(node));
        }
        // Announce a captured owner failure once the handoff hold ends.
        if mode == Mode::Normal {
            if let Some((old, new, reason, seen_at)) = self.pending_failover.take() {
                if now.saturating_sub(seen_at) <= FAILOVER_LATCH_SECS {
                    self.tracker.on_event(
                        AlertEvent::new(EventKind::Failover, Phase::Fire, &new, seen_at)
                            .with_variant(&old)
                            .with_detail(&reason)
                            .with_extra(ItemExtra {
                                old_owner: Some(old.clone()),
                                live: None,
                            }),
                        &self.policy,
                    );
                }
            }
        }
        self.tracker.tick(now, &self.policy, &self.ledger);
        if self.ledger != before {
            self.dirty = true;
        }
    }

    fn record_digest(&mut self, digest: &ClusterDigest, blocked: bool, now: u64) {
        if !digest.enabled || digest.quorum {
            self.last_quorum_seen = now;
        }
        let recorder = authority::recorder(
            digest,
            blocked,
            now,
            self.last_quorum_seen,
            self.cfg.no_quorum_grace_secs,
        );
        if recorder != self.recorder || self.recorder_edges.has_removed_members(digest) {
            if let Some(at) = self.recorder_observed_at.take() {
                // Losing authority does not prove the old state continued
                // until this tick: coverage ends at the last observation.
                crate::events::emit_at(at, crate::events::EventKind::RecorderStopped);
            }
            self.recorder_edges = observer::Edges::default();
            self.recorder = recorder;
            if recorder != Authority::None {
                if let Some((old, new, seen_at)) = self.recorder_failover.take() {
                    if digest.owner.as_ref() == Some(&new)
                        && now.saturating_sub(seen_at) <= FAILOVER_LATCH_SECS
                    {
                        self.recorder_edges.seed_previous_owner(&old);
                    }
                }
            }
        }
        if recorder != Authority::None {
            for fact in self.recorder_edges.observe(
                digest,
                &self.ever_healthy,
                recorder == Authority::Fallback,
            ) {
                crate::events::emit_at(now, fact);
            }
            crate::events::emit_at(now, crate::events::EventKind::RecorderHeartbeat);
            self.recorder_observed_at = Some(now);
        }
        if self.running {
            let role = match recorder {
                Authority::Primary => 1,
                Authority::Fallback => 2,
                _ => 0,
            };
            let lease = if role == 0 {
                0
            } else {
                (now.saturating_add(2 * IDLE_TICK_SECS) << 2) | role
            };
            super::RECORDER_LEASE.store(lease, std::sync::atomic::Ordering::Release);
        }
    }

    fn manage_gateway(&mut self, now: u64) {
        self.manage_gateway_session(now);
        // Publish at once whether this node holds a session: the next
        // heartbeat carries it, so the new holder may identify.
        self.gateway_holder = self.gateway_owner_ref();
        super::shared().gateway_held = self.gateway.is_some();
    }

    fn manage_gateway_session(&mut self, now: u64) {
        let in_hysteresis = self.gateway.is_some()
            && self.credentials_ready()
            && self
                .lost_primary_at
                .is_some_and(|at| now.saturating_sub(at) < GATEWAY_HYSTERESIS_SECS);
        // `credentials_ready` includes `!bad_credentials`: rejected
        // credentials never respawn the gateway until they are saved again.
        let wanted = (self.gateway_owner || in_hysteresis)
            && self.credentials_ready()
            && ((self.cfg.enabled && self.cfg.qq.keep_online) || self.binder.waiting(now));
        if let Some(reason) = &self.gateway_fatal {
            // Stopped for good: show why until the settings change.
            self.gateway = None;
            if self.gateway_state.0 != "failed" {
                self.gateway_state = ("failed", now, Some(reason.clone()));
            }
            return;
        }
        if !wanted {
            if self.gateway.take().is_some() || self.gateway_state.0 != "off" {
                self.gateway_state = ("off", now, None);
            }
            return;
        }
        if self
            .gateway
            .as_ref()
            .is_some_and(|task| !task.0.is_finished())
        {
            return;
        }
        if let Some(peer) = &self.gateway_blocker {
            // Contract line 70: wait until the old holder has closed (its
            // heartbeat says so) or is stale/fenced. Never two sessions.
            let reason = format!("等待节点 {peer} 关闭 QQ 网关");
            if self.gateway_state.0 != "off" || self.gateway_state.2.as_deref() != Some(&reason) {
                self.gateway = None;
                self.gateway_state = ("off", now, Some(reason));
            }
            return;
        }
        let Some(secret) = self.secret.clone() else {
            return;
        };
        let params = GatewayParams {
            http: self.http.clone(),
            tokens: Arc::clone(&self.tokens),
            api_base: self.cfg.qq.api_base().to_string(),
            token_url: self.cfg.qq.token_url().to_string(),
            app_id: self.cfg.qq.app_id.trim().to_string(),
            secret,
            handshake_timeout: GatewayParams::HANDSHAKE_TIMEOUT,
            initial_backoff: GatewayParams::INITIAL_BACKOFF,
            throttle_backoff: gateway::TOKEN_THROTTLE_BACKOFF,
        };
        self.gateway_state = ("connecting", now, None);
        self.gateway = Some(GatewayTask(tokio::spawn(gateway::run(
            params,
            self.gateway_tx.clone(),
        ))));
    }

    async fn deliver(&mut self, now: u64, digest: &ClusterDigest) {
        let expired = self.tracker.expire(now);
        if !expired.is_empty() {
            if self.authority != Authority::None {
                self.ledger
                    .record_undelivered(expired.len() as u32, "超过 1 小时未能送达", now);
                self.dirty = true;
            } else if self.capable() {
                // No node could send for an hour (H2): count it and say so once.
                self.expired_no_sender =
                    self.expired_no_sender.saturating_add(expired.len() as u32);
                if !self.warned_no_sender {
                    self.warned_no_sender = true;
                    tracing::warn!(
                        "QQ 通知：{} 条通知在 1 小时内没有节点能够发送，已丢弃",
                        expired.len()
                    );
                }
            }
        }
        if self.authority == Authority::Fallback {
            // The fallback sender only speaks for itself (review §0.8).
            self.tracker
                .discard(|item| item.kind != EventKind::QuorumLost);
        }
        if self.count_unconfigured(now, digest) {
            return;
        }
        if self.authority == Authority::None || !self.capable() || now < self.next_send_at {
            return;
        }
        let mut batch = self.tracker.take_batch(now, &self.policy);
        if batch.is_empty() {
            return;
        }
        // A linked platform can start while this notice waits for coalescing
        // or retry. Render the current sources without queuing another event.
        for item in &mut batch {
            if item.kind == EventKind::StreamLive {
                if let Some(info) = self
                    .watch_channels
                    .iter()
                    .find(|channel| channel.key() == item.key)
                    .and_then(|channel| channel.live_info(&self.live_now))
                {
                    item.extra.live = Some(info);
                }
            }
        }
        let label = match self.authority {
            Authority::Fallback => Some(format::LABEL_FALLBACK.to_string()),
            _ => None,
        };
        let mut rendered = self.render(&batch, now, digest.owner.clone(), label);
        let outcome = match tokio::time::timeout(Duration::from_secs(SEND_CAP_SECS), async {
            rendered.cover =
                group_send::fetch_image(&self.http, live_cover_url(&batch), group_send::COVER_MAX)
                    .await
                    .map(super::qq::card::prepare_live_cover);
            self.send(&rendered, now).await
        })
        .await
        {
            Ok(outcome) => outcome,
            Err(_) => SendOutcome::Retry {
                reason: "QQ 发送超时".to_string(),
                code: None,
                trace_id: None,
            },
        };
        match outcome {
            SendOutcome::Delivered { mode, trace_id } => {
                self.tracker.delivered(&batch, now);
                for item in &batch {
                    match item.item {
                        ItemKind::Alert if item.kind != EventKind::Test => {
                            self.ledger.record_notified(&item.key, now);
                            if let Some(live) = item.extra.live.as_ref() {
                                for key in &live.episode_keys {
                                    self.ledger.record_notified(key, now);
                                }
                            }
                            log_watch_live_delivered(item);
                        }
                        ItemKind::Resolved { .. } => self.ledger.record_resolved(&item.key, now),
                        _ => {}
                    }
                }
                for item in std::mem::take(&mut self.held) {
                    self.ledger.record_resolved(&item.key, now);
                }
                // Structured, not string matching: every body (full or
                // minimal) carries the 未送达 count when there is one.
                if rendered.undelivered_included {
                    self.ledger.mark_undelivered_reported();
                }
                self.retry_secs = RETRY_MIN_SECS;
                self.next_send_at = 0;
                self.no_capable_node = false;
                self.outcome(true, now, Some(mode), None, None, trace_id, false);
            }
            SendOutcome::Retry {
                reason,
                code,
                trace_id,
            } => {
                self.tracker.requeue(batch);
                self.next_send_at = (now + self.retry_secs).max(self.ledger.rate_limited_until);
                self.retry_secs = (self.retry_secs * 2).min(RETRY_MAX_SECS);
                let reason = self.mask(&reason);
                self.ledger.set_reason(&reason, now);
                self.outcome(false, now, None, code, Some(reason), trace_id, false);
            }
            SendOutcome::Undeliverable {
                reason,
                code,
                trace_id,
                bad_credentials,
            } => {
                let reason = self.mask(&reason);
                tracing::warn!(
                    "QQ 通知无法送达：{} (code {:?}, trace {:?})",
                    reason,
                    code,
                    trace_id
                );
                // Resolved items are not 「未送达」: they wait and ride along
                // with the next delivered message (spec §5).
                let (resolved, alerts): (Vec<OutItem>, Vec<OutItem>) = batch
                    .into_iter()
                    .partition(|item| matches!(item.item, ItemKind::Resolved { .. }));
                self.held.extend(resolved);
                if self.held.len() > MAX_HELD {
                    let excess = self.held.len() - MAX_HELD;
                    self.held.drain(..excess);
                }
                if !alerts.is_empty() {
                    self.ledger
                        .record_undelivered(alerts.len() as u32, &reason, now);
                }
                if bad_credentials {
                    self.bad_credentials = true;
                    self.gateway = None;
                }
                self.outcome(false, now, None, code, Some(reason), trace_id, false);
            }
        }
        self.ledger.touch(&self.node_id, now);
        self.dirty = true;
        self.save_state(now);
    }

    /// No node is fully configured (AppSecret and openid) while enabled:
    /// the writer node (execution primary, or the single node) counts the
    /// ready items as undelivered at once and raises `no_capable_node`,
    /// rather than letting them expire silently (contract line 23; Clerk's
    /// 1a gate). Resolved items are held, as for any undeliverable send.
    /// Returns true when it handled the batch.
    fn count_unconfigured(&mut self, now: u64, digest: &ClusterDigest) -> bool {
        let peer_capable = digest.nodes.iter().any(|node| {
            node.id != digest.local
                && node.fresh
                && node.notify_capable
                && authority::credentials_current(node, self.cluster_generation)
        });
        let orphaned = self.cfg.enabled
            && !self.capable()
            && !peer_capable
            && self.authority == Authority::None
            && self.writer.as_ref().is_some_and(|writer| writer.is_local);
        if !orphaned {
            if self.capable() || peer_capable {
                self.no_capable_node = false;
            }
            return false;
        }
        let batch = self.tracker.take_batch(now, &self.policy);
        if batch.is_empty() {
            return false;
        }
        let (resolved, alerts): (Vec<OutItem>, Vec<OutItem>) = batch
            .into_iter()
            .partition(|item| matches!(item.item, ItemKind::Resolved { .. }));
        self.held.extend(resolved);
        if self.held.len() > MAX_HELD {
            let excess = self.held.len() - MAX_HELD;
            self.held.drain(..excess);
        }
        let alerts = alerts
            .iter()
            .filter(|item| item.kind != EventKind::Test)
            .count();
        if alerts > 0 {
            self.ledger
                .record_undelivered(alerts as u32, REASON_NO_CAPABLE_NODE, now);
            if !self.no_capable_node {
                tracing::warn!(
                    "QQ 通知：{} 条通知未送达，{}",
                    alerts,
                    REASON_NO_CAPABLE_NODE
                );
            }
            self.no_capable_node = true;
            self.dirty = true;
        }
        true
    }

    fn render_context(
        &self,
        now: u64,
        owner: Option<String>,
        label: Option<String>,
    ) -> RenderContext {
        RenderContext {
            now,
            reporter: self.node_id.clone(),
            active_owner: owner,
            label,
            undelivered: self.ledger.undelivered_pending(),
            undelivered_reason: self.ledger.last_reason.as_ref().map(|r| r.reason.clone()),
            markdown: false,
            names: self.node_names.clone(),
            held: Vec::new(),
        }
    }

    fn render(
        &self,
        batch: &[OutItem],
        now: u64,
        owner: Option<String>,
        label: Option<String>,
    ) -> Rendered {
        let mut ctx = self.render_context(now, owner, label);
        if batch.iter().all(|item| item.kind != EventKind::Test) {
            ctx.held = self.held.clone();
        }
        let text = format::render(batch, &ctx);
        let markdown = (self.cfg.style == "markdown").then(|| {
            let mut markdown_ctx = ctx.clone();
            markdown_ctx.markdown = true;
            format::render(batch, &markdown_ctx)
        });
        Rendered {
            attempt: {
                let all: Vec<_> = batch.iter().chain(ctx.held.iter()).collect();
                let keys: std::collections::BTreeSet<_> =
                    all.iter().map(|item| item.kind.key()).collect();
                let dedup: std::collections::BTreeSet<_> =
                    all.iter().map(|item| item.key.as_str()).collect();
                let test = all.iter().any(|item| item.kind == EventKind::Test);
                let fire = all.iter().any(|item| item.item == ItemKind::Alert);
                let resolved = all
                    .iter()
                    .any(|item| matches!(item.item, ItemKind::Resolved { .. }));
                AttemptContext {
                    key: if keys.len() == 1 {
                        (*keys.first().expect("one key")).to_string()
                    } else {
                        "notify.batch".into()
                    },
                    dedup: dedup.into_iter().collect::<Vec<_>>().join("|"),
                    phase: if test {
                        "test"
                    } else if fire && resolved {
                        "mixed"
                    } else if resolved {
                        "resolve"
                    } else {
                        "fire"
                    },
                    test,
                    suppressed: all
                        .iter()
                        .fold(0u32, |count, item| count.saturating_add(item.suppressed)),
                    undelivered: ctx.undelivered,
                }
            },
            text,
            minimal: format::minimal(batch, &ctx),
            markdown,
            cover: None,
            // Only critical alerts may spend a 唤醒推送 (info/warning never).
            critical: batch.iter().any(|item| {
                item.severity() == super::event::Severity::Critical && item.item == ItemKind::Alert
            }),
            undelivered_included: ctx.undelivered > 0,
        }
    }

    async fn send(&mut self, rendered: &Rendered, now: u64) -> SendOutcome {
        let Some(sink) = self.sink() else {
            return SendOutcome::Undeliverable {
                reason: "通知设置不完整".to_string(),
                code: None,
                trace_id: None,
                bad_credentials: false,
            };
        };
        let mut passive = self.passive.take();
        let outcome = {
            let mut ctx = DeliveryContext {
                ledger: &mut self.ledger,
                passive: passive.as_mut(),
                now,
            };
            sink.send(rendered, &mut ctx).await
        };
        self.passive = passive;
        outcome
    }

    /// Watch-list go-live (the single call site; see `live.rs`).
    ///
    /// `seen` carries the status-card observations: the channel this node
    /// relays. Watched channels that are not relayed come from
    /// `watch_index.rs` (YouTube poll plus Twitch/Niconico overlay cards),
    /// appended here so both sources feed the private and group detectors.
    /// The index follows whichever of the two lists is on: they are
    /// independent, so a group-only roster must still be polled.
    fn channel_live(&mut self, now: u64, seen: &[live::LiveObservation]) {
        let catalog = match super::config::WatchCatalog::load(&self.store) {
            Ok(catalog) => catalog,
            Err(error) => {
                tracing::debug!("QQ 关注频道读取失败 ({:?})", error.kind());
                self.live_now = seen.to_vec();
                return;
            }
        };
        self.watch_channels = live::resolve_watch(&self.cfg.watch, &catalog);
        self.group_channels = live::resolve_watch(&self.cfg.group_watch, &catalog);
        let can_send =
            self.cfg.enabled && matches!(self.authority, Authority::Primary | Authority::Delegate);
        self.watch_index.follow_lists(
            (can_send && self.cfg.watch.enabled).then_some(self.watch_channels.as_slice()),
            (can_send && self.cfg.group_watch.enabled).then_some(self.group_channels.as_slice()),
        );
        let mut seen = seen.to_vec();
        for obs in self.watch_index.observations(now) {
            match seen.iter_mut().find(|row| row.ident() == obs.ident()) {
                Some(existing) if existing.start_actual.is_none() && obs.start_actual.is_some() => {
                    *existing = obs;
                }
                Some(_) => {}
                None => seen.push(obs),
            }
        }
        self.live_now = seen.clone();
        let allowed: HashSet<String> = self
            .watch_channels
            .iter()
            .flat_map(|channel| channel.episode_keys())
            .collect();
        let announced: HashSet<String> = self
            .watch_channels
            .iter()
            .filter(|channel| channel.announced(&self.ledger))
            .flat_map(|channel| channel.episode_keys())
            .collect();
        // A queue left on the previous sender must disappear once a peer's
        // shared mark says that episode was delivered, whether the pending
        // item is keyed by the channel mark or by a per-account mark.
        self.tracker.discard(|item| {
            item.kind == EventKind::StreamLive
                && (!self.cfg.watch.enabled
                    || !allowed.contains(&item.key)
                    || announced.contains(&item.key))
        });
        let before = self.ledger.incidents.clone();
        let tracker = &self.tracker;
        // Only the sender ends episodes, so a standby need not read the
        // sources at all.
        let silent = if can_send {
            self.watch_index.silent(now, &seen)
        } else {
            HashMap::new()
        };
        let events = self.live_watch.channel_live(
            now,
            self.cfg.watch.enabled,
            &self.watch_channels,
            &seen,
            &silent,
            &mut self.ledger,
            can_send,
            |key| tracker.has_queued(key),
        );
        for event in events {
            self.tracker.on_event(event, &self.policy);
        }
        if self.ledger.incidents != before {
            self.dirty = true;
        }
        if can_send {
            self.announce_groups(now, &seen);
        }
    }

    /// Fan the opening notices out to every checked group. Marks and quota
    /// are recorded here, before the task runs, so a failed send is not
    /// retried every tick. The spawn retries 40034100 / 5xx / network inside
    /// itself (and waits 2 s between groups) without blocking this tick.
    fn announce_groups(&mut self, now: u64, seen: &[live::LiveObservation]) {
        let groups: Vec<(u32, String, String)> = self
            .roster
            .live_targets()
            .into_iter()
            .map(|(local_id, openid, label)| (local_id, openid.to_string(), label))
            .collect();
        if groups.is_empty() || self.group_channels.is_empty() || self.secret.is_none() {
            return;
        }
        let refs: Vec<(u32, &str)> = groups
            .iter()
            .map(|(local_id, openid, _)| (*local_id, openid.as_str()))
            .collect();
        let tick = self.group_live.group_live(
            now,
            self.cfg.group_watch.enabled,
            &refs,
            &self.group_channels,
            seen,
            &mut self.ledger,
            true,
        );
        if tick.resolved {
            self.dirty = true;
        }
        let mut pending: Vec<(group_send::GroupTarget, group_send::LiveNotice)> = Vec::new();
        for (local_id, key, info) in tick.events {
            let Some((_, openid, label)) = groups.iter().find(|(id, _, _)| *id == local_id) else {
                continue;
            };
            if !self.ledger.active_budget_left(now) || self.ledger.modes.active_unavailable(now) {
                // Not marked: the next tick retries when the budget returns.
                // Do not WARN here — this loop runs every wake.
                tracing::debug!("QQ 群开播通知额度不足，其余群本轮不再发送");
                break;
            }
            self.ledger.record_notified(&key, now);
            self.ledger.record_active(now);
            self.dirty = true;
            pending.push((
                group_send::GroupTarget {
                    openid: openid.clone(),
                    label: label.clone(),
                },
                group_send::LiveNotice {
                    name: info.name,
                    platforms: info.platforms,
                    title: info.title,
                    thumbnail: info.thumbnail,
                    start_actual: info.start_actual,
                    is_premiere: info.is_premiere,
                },
            ));
        }
        if pending.is_empty() {
            return;
        }
        let Some(sender) = self.group_sender() else {
            return;
        };
        tokio::spawn(async move {
            let mut notices: Vec<(group_send::LiveNotice, Vec<group_send::GroupTarget>)> =
                Vec::new();
            for (target, notice) in pending {
                match notices
                    .iter_mut()
                    .find(|(queued, _)| queued.name == notice.name)
                {
                    Some((_, targets)) => targets.push(target),
                    None => notices.push((notice, vec![target])),
                }
            }
            for (index, (notice, targets)) in notices.into_iter().enumerate() {
                group_send::wait_group_gap(index).await;
                group_send::send_live(&sender, &targets, notice).await;
            }
        });
    }

    fn group_sender(&self) -> Option<group_send::Sender> {
        Some(group_send::Sender {
            http: self.http.clone(),
            tokens: Arc::clone(&self.tokens),
            app_id: self.cfg.qq.app_id.clone(),
            secret: self.secret.clone()?,
            api_base: self.cfg.qq.api_base.clone(),
            token_url: self.cfg.qq.token_url.clone(),
        })
    }

    /// A still-present group for this openid. 「查询」 is passive: the
    /// panel tick and 主动发言 only gate live notices.
    fn roster_query_target(&self, openid: &str) -> Option<(u32, String)> {
        self.roster
            .query_target(openid)
            .map(|(local_id, target)| (local_id, target.to_string()))
    }

    /// Record what the gateway just told us about a group. Roster writes are
    /// small and this path is rare; failures only log.
    fn note_group(&mut self, openid: &str, now: u64, change: GroupChange) {
        let result = match change {
            GroupChange::Discovered => {
                super::groups::discovered(&self.store, openid, now, &self.node_id)
            }
            GroupChange::Left => super::groups::left(&self.store, openid, now, &self.node_id),
            GroupChange::Rejected => {
                super::groups::rejected(&self.store, openid, now, &self.node_id)
            }
        };
        match result.and_then(|_| super::groups::load(&self.store)) {
            Ok(roster) => self.roster = roster,
            Err(error) => tracing::debug!("QQ 群名册更新失败 ({:?})", error.kind()),
        }
        if matches!(change, GroupChange::Discovered) {
            self.fetch_group_names(now);
        }
    }

    /// One @ in a group: 「查询」 gets the picture, anything else may get one
    /// assistant line. A query never reaches a relay, and an @ the assistant
    /// cannot answer stays silent exactly as before.
    ///
    /// The checks run in this order on purpose. Nothing before step four
    /// creates state, so a group with the assistant off never even grows a
    /// budget entry, and the two paths cannot spend each other's allowance.
    #[allow(clippy::too_many_arguments)]
    fn answer_group_at(
        &mut self,
        openid: &str,
        msg_id: &str,
        content: &str,
        attachment: Option<&gateway::Attachment>,
        author: Option<&str>,
        now: u64,
    ) {
        if !self.cfg.enabled || !self.gateway_owner {
            return;
        }
        if is_group_query(content) {
            self.answer_group_query(openid, msg_id, now);
            return;
        }
        self.answer_group_chat(openid, msg_id, content, attachment, author, now);
    }

    /// 「查询」 from a group the bot is in: one passive reply, rate limited
    /// per group. The first @ after a find must answer; ticking is for 开播.
    fn answer_group_query(&mut self, openid: &str, msg_id: &str, now: u64) {
        let Some((_local_id, target)) = self.roster_query_target(openid) else {
            return;
        };
        if !self
            .group_queries
            .entry(openid.to_string())
            .or_default()
            .allow(now, GROUP_QUERY_MIN_SECS, GROUP_QUERY_PER_HOUR)
        {
            tracing::debug!("QQ 群查询过于频繁，已忽略");
            return;
        }
        let Some(sender) = self.group_sender() else {
            return;
        };
        let Some(reply) = self.open_reply(Chat::Group, openid, msg_id, now) else {
            return;
        };
        let outbound::Reply::Passive(ticket) = reply else {
            // A query answers the question that was asked; it is never pushed
            // into a group that has stopped waiting.
            return;
        };
        tokio::spawn(async move {
            group_send::answer_query(&sender, &target, &ticket).await;
        });
    }

    /// A non-query @ in a group that ticked the assistant: one relay reply, or
    /// silence. Silence covers every "not our problem" case — unticked group,
    /// no relay configured, over budget, two replies already running — because
    /// a queue would answer a question the group has moved past.
    #[allow(clippy::too_many_arguments)]
    fn answer_group_chat(
        &mut self,
        openid: &str,
        msg_id: &str,
        content: &str,
        attachment: Option<&gateway::Attachment>,
        author: Option<&str>,
        now: u64,
    ) {
        let Some((local_id, _target)) = self.roster.assistant_target(openid) else {
            return;
        };
        if !super::llm::ready(&self.cfg.llm, &self.llm_providers) {
            return;
        }
        if !self
            .llm_queries
            .entry(openid.to_string())
            .or_default()
            .allow(now, LLM_AT_MIN_SECS, LLM_AT_PER_HOUR)
        {
            tracing::debug!("QQ 群助手过于频繁，已忽略");
            return;
        }
        let scope = super::llm::memory::Scope::Group(local_id);
        let Some(lease) = super::llm::memory::Memory::begin(&self.llm_memory, scope) else {
            tracing::debug!("QQ 群助手已有回复在跑，已忽略");
            return;
        };
        let Some(sender) = self.group_sender() else {
            return;
        };
        let image_url = attachment
            .filter(|attachment| attachment.is_image())
            .map(|attachment| attachment.url.clone());
        let routes =
            super::llm::plan_routes(&self.cfg.llm, &self.llm_providers, image_url.is_some());
        if routes.is_empty() {
            return;
        }
        let Some(reply) = self.open_reply(Chat::Group, openid, msg_id, now) else {
            return;
        };
        // Remember the id before the job runs: the same message also arrives
        // as a `GROUP_MESSAGE_CREATE`, and the auto path must not answer it a
        // second time.
        super::llm::memory::lock(&self.llm_memory).note_asked(scope, msg_id);
        let job = super::llm::Job {
            sender,
            http: self.llm_http.clone(),
            routes,
            store: Arc::clone(&self.store),
            memory: Arc::clone(&self.llm_memory),
            lease,
            scope,
            openid: openid.to_string(),
            reply,
            gate: Arc::clone(&self.gate),
            user_text: content.to_string(),
            trigger: super::llm::Trigger::Mention,
            speaker: author.map(str::to_string),
            members: self.cfg.llm.members,
            image_url,
            pins: self.cfg.llm.pins.clone(),
            episodic: self.cfg.llm.episodic,
            knowledge: self.cfg.llm.knowledge,
            stickers: self.sticker_names(),
            now,
        };
        tokio::spawn(super::llm::run(job));
    }

    /// The assistant answering the admin in private chat.
    ///
    /// The caller has already checked that this is the bound admin
    /// (`config.qq.admin_openid`) — QQ group owners and admins are a different
    /// thing and never reach this branch. Three gates stay here: the panel's
    /// `admin 私聊` switch, a ready relay, and a budget of its own, so a
    /// private conversation can never eat the window a group `@` needs.
    /// Remember that this inbound message can lend passive replies later.
    fn note_arrival(&mut self, chat: Chat, session: &str, msg_id: &str, now: u64) {
        self.gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .record(now, chat, session, msg_id);
    }

    /// Ask the outbound gate what this reply is allowed to be.
    ///
    /// `None` means "not now": the caller returns without spawning a job. A
    /// spent passive window is not the end for a group — an active push is
    /// allowed as long as the daily cap holds — but it is the end in private
    /// chat, where an unprompted message would be a different kind of thing.
    fn open_reply(&mut self, chat: Chat, session: &str, msg_id: &str, now: u64) -> Option<Reply> {
        let mut gate = self
            .gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match gate.admit_passive(now, chat, session, Some(msg_id)) {
            Ok(ticket) => Some(Reply::Passive(ticket)),
            Err(outbound::Denied::Cooldown { wait }) => {
                tracing::debug!("QQ 出站冷却中（还有 {wait} 秒），本条不回复");
                None
            }
            Err(denied) => {
                if matches!(chat, Chat::Group) && gate.admit_active(now, session).is_ok() {
                    tracing::info!("QQ 群被动回复已用尽（{denied:?}），改发主动消息");
                    Some(Reply::Active)
                } else {
                    tracing::debug!("QQ 出站闸门拒绝（{denied:?}），本条不回复");
                    None
                }
            }
        }
    }

    /// The sticker names the model may use this turn. Empty when the switch is
    /// off or the gallery is empty, which is also what keeps the prompt's
    /// sticker section out of the text.
    fn sticker_names(&self) -> Vec<String> {
        if self.cfg.llm.stickers {
            super::stickers::names(&self.store)
        } else {
            Vec::new()
        }
    }

    fn answer_private_chat(&mut self, openid: &str, msg_id: &str, content: &str, now: u64) {
        if !self.cfg.llm.direct {
            return;
        }
        if !super::llm::ready(&self.cfg.llm, &self.llm_providers) {
            return;
        }
        if !self
            .llm_direct
            .allow(now, LLM_DIRECT_MIN_SECS, LLM_DIRECT_PER_HOUR)
        {
            tracing::debug!("QQ 助手私聊过于频繁，已忽略");
            return;
        }
        let scope = super::llm::memory::Scope::Direct;
        let Some(lease) = super::llm::memory::Memory::begin(&self.llm_memory, scope) else {
            tracing::debug!("QQ 助手已有回复在跑，已忽略");
            return;
        };
        let Some(sender) = self.group_sender() else {
            return;
        };
        // Direct chat has no group attachments: a picture the admin sends is
        // not a group image and never becomes one.
        let routes = super::llm::plan_routes(&self.cfg.llm, &self.llm_providers, false);
        if routes.is_empty() {
            return;
        }
        // Claim the next sequence number *now*, not inside the spawned job:
        // `deliver_live` may push a pending 开播 into this same passive window
        // before the job gets to send, and two replies carrying `msg_seq: 1`
        // means QQ drops one of them.
        let msg_seq = self
            .passive
            .as_mut()
            .map(|passive| {
                passive.replies_used += 1;
                passive.replies_used
            })
            .unwrap_or(1);
        // Private chat keeps its own passive counter (`self.passive`): the
        // notification sink and `deliver_live` spend from it too, and two
        // counters over one platform budget would drift apart. The gate is
        // still told what QQ answered, so a throttle pauses group replies.
        let reply = Reply::Passive(outbound::Ticket {
            msg_id: msg_id.to_string(),
            seq: msg_seq,
        });
        let job = super::llm::Job {
            sender,
            http: self.llm_http.clone(),
            routes,
            store: Arc::clone(&self.store),
            memory: Arc::clone(&self.llm_memory),
            lease,
            scope,
            openid: openid.to_string(),
            reply,
            gate: Arc::clone(&self.gate),
            user_text: content.to_string(),
            // Private chat is someone talking to the bot directly: as
            // addressed as an `@`, so it keeps the full-length budget.
            trigger: super::llm::Trigger::Mention,
            // Member profiles are per group: the panel lists them by group, and
            // one-to-one talk never becomes a group's profile.
            speaker: None,
            members: false,
            image_url: None,
            pins: self.cfg.llm.pins.clone(),
            // Private chat builds no episodes; `run` also refuses to distil a
            // non-group scope, so this switch only saves the work.
            episodic: false,
            knowledge: self.cfg.llm.knowledge,
            stickers: self.sticker_names(),
            now,
        };
        tokio::spawn(super::llm::run(job));
    }

    /// A message in a group whose owner widened the message range.
    ///
    /// The bot was not addressed, so everything here is stricter than the `@`
    /// path: silence is the default, and only two deterministic claims get
    /// through — its name in the text, or a quote of something it said.
    ///
    /// Only text is used. A full message may carry pictures too, but nobody
    /// addressed the bot, and fetching images for those would be the most
    /// expensive way to be wrong.
    #[allow(clippy::too_many_arguments)]
    fn answer_group_message(
        &mut self,
        openid: &str,
        msg_id: &str,
        content: &str,
        author_bot: bool,
        reply_id: Option<&str>,
        author: Option<&str>,
        now: u64,
    ) {
        if author_bot {
            return;
        }
        // The switch first, before any matching: a busy group sends this event
        // dozens of times a second and none of those lines should cost a scan.
        if !self.cfg.llm.auto {
            return;
        }
        let Some((local_id, _target)) = self.roster.assistant_target(openid) else {
            return;
        };
        let scope = super::llm::memory::Scope::Group(local_id);
        let trigger = {
            let memory = super::llm::memory::lock(&self.llm_memory);
            if memory.was_asked(scope, msg_id) {
                // The same message already arrived as an `@` and was answered
                // there; answering twice is the one duplicate people notice.
                return;
            }
            if reply_id.is_some_and(|id| memory.was_said(scope, id)) {
                super::llm::Trigger::ReplyToBot
            } else if calls_bot(content) {
                super::llm::Trigger::NameHit
            } else {
                return;
            }
        };
        if !super::llm::ready(&self.cfg.llm, &self.llm_providers) {
            return;
        }
        // Its own budget: once every 45 s and ten an hour, so a group that did
        // not address the bot hears from it rarely whatever the chatter.
        if !self.llm_auto.entry(openid.to_string()).or_default().allow(
            now,
            LLM_AUTO_MIN_SECS,
            LLM_AUTO_PER_HOUR,
        ) {
            tracing::debug!("QQ 群助手自动搭话过于频繁，已忽略");
            return;
        }
        let Some(lease) = super::llm::memory::Memory::begin(&self.llm_memory, scope) else {
            tracing::debug!("QQ 群助手已有回复在跑，已忽略");
            return;
        };
        let Some(sender) = self.group_sender() else {
            return;
        };
        let routes = super::llm::plan_routes(&self.cfg.llm, &self.llm_providers, false);
        if routes.is_empty() {
            return;
        }
        let Some(reply) = self.open_reply(Chat::Group, openid, msg_id, now) else {
            return;
        };
        let job = super::llm::Job {
            sender,
            http: self.llm_http.clone(),
            routes,
            store: Arc::clone(&self.store),
            memory: Arc::clone(&self.llm_memory),
            lease,
            scope,
            openid: openid.to_string(),
            reply,
            gate: Arc::clone(&self.gate),
            user_text: content.to_string(),
            trigger,
            speaker: author.map(str::to_string),
            members: self.cfg.llm.members,
            image_url: None,
            pins: self.cfg.llm.pins.clone(),
            episodic: self.cfg.llm.episodic,
            knowledge: self.cfg.llm.knowledge,
            stickers: Vec::new(),
            now,
        };
        tokio::spawn(super::llm::run(job));
    }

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

    async fn handle_command(&mut self, command: Command) {
        let now = now_secs();
        match command {
            Command::Reload => {
                self.reload_settings();
                self.manage_gateway(now);
            }
            Command::Test { reply } => {
                let report = self.test_send(now).await;
                let _ = reply.send(report);
            }
            Command::StartBind {
                mode,
                replace,
                reply,
            } => {
                let _ = reply.send(self.start_bind(mode, replace, now));
                self.manage_gateway(now);
            }
            Command::CancelBind => {
                self.binder.cancel();
                self.manage_gateway(now);
            }
        }
        let digest = self.digest(now);
        self.publish(now, &digest);
    }

    pub fn start_bind(
        &mut self,
        mode: BindMode,
        replace: bool,
        now: u64,
    ) -> Result<serde_json::Value, Refusal> {
        // Writer first (contract check order), then the bind preconditions.
        match &self.writer {
            None => return Err(Refusal::no_writer("绑定")),
            Some(writer) if !writer.is_local => {
                return Err(Refusal::not_owner(&writer.node_id, "进行绑定"))
            }
            Some(_) => {}
        }
        if !replace && self.openid.is_set() {
            return Err(Refusal::simple(
                "already_bound",
                "已绑定管理员 openid，确认后才会替换",
            ));
        }
        if self.cfg.qq.app_id.trim().is_empty() || self.secret.is_none() {
            return Err(Refusal::simple(
                "credentials_missing",
                "请先保存 AppID 和 AppSecret",
            ));
        }
        if self.bad_credentials {
            return Err(Refusal::simple(
                "bad_credentials",
                "AppID 或 AppSecret 无效，请检查后重新保存",
            ));
        }
        // O6: another node still holds a gateway session (mid-handoff): a
        // second session would kick the first, so refuse until they agree.
        // No session at all (keep_online off) is the normal case: the bind
        // window below makes `manage_gateway` open one here, briefly.
        if self
            .gateway_holder
            .as_ref()
            .is_some_and(|holder| !holder.is_local)
            || self.gateway_blocker.is_some()
            || !self.gateway_owner
        {
            return Err(Refusal::simple(
                "no_writer",
                "发送节点正在切换，请稍后再绑定",
            ));
        }
        self.binder
            .start(now, mode, super::bind::DEFAULT_WINDOW_SECS);
        Ok(self.binder.view(now, &self.node_id))
    }

    async fn test_send(&mut self, now: u64) -> TestReport {
        let mut report = TestReport {
            ok: false,
            node_id: self.node_id.clone(),
            mode: None,
            code: None,
            reason: None,
            trace_id: None,
        };
        if !self.credentials_ready() || !self.openid.is_set() {
            report.reason = Some(if self.bad_credentials {
                "AppID 或 AppSecret 无效".to_string()
            } else {
                "请先填写 AppID、AppSecret 和管理员 openid".to_string()
            });
            return report;
        }
        let item = OutItem {
            key: format!("notify.test:{}", self.node_id),
            kind: EventKind::Test,
            item: ItemKind::Alert,
            node: self.node_id.clone(),
            detail: Some("这是一条 bilistream 测试消息，收到即说明 QQ 通知可用。".to_string()),
            incident_at: now,
            queued_at: now,
            not_before: now,
            suppressed: 0,
            flapping: None,
            extra: ItemExtra::default(),
        };
        let digest = self.digest(now);
        let rendered = self.render(&[item], now, digest.owner.clone(), None);
        let outcome = tokio::time::timeout(
            Duration::from_secs(SEND_CAP_SECS),
            self.send(&rendered, now),
        )
        .await
        .unwrap_or_else(|_| SendOutcome::Retry {
            reason: "QQ 发送超时".to_string(),
            code: None,
            trace_id: None,
        });
        match outcome {
            SendOutcome::Delivered { mode, trace_id } => {
                report.ok = true;
                report.mode = Some(mode.to_string());
                report.trace_id = trace_id;
            }
            SendOutcome::Retry {
                reason,
                code,
                trace_id,
            }
            | SendOutcome::Undeliverable {
                reason,
                code,
                trace_id,
                bad_credentials: false,
            } => {
                report.reason = Some(self.mask(&reason));
                report.code = code;
                report.trace_id = trace_id;
            }
            SendOutcome::Undeliverable {
                reason,
                code,
                trace_id,
                bad_credentials: true,
            } => {
                self.bad_credentials = true;
                self.gateway = None;
                report.reason = Some(self.mask(&reason));
                report.code = code;
                report.trace_id = trace_id;
            }
        }
        self.outcome(
            report.ok,
            now,
            report.mode.as_deref(),
            report.code,
            report.reason.clone(),
            report.trace_id.clone(),
            true,
        );
        self.ledger.touch(&self.node_id, now);
        self.save_state(now);
        report
    }

    pub async fn handle_gateway_event(&mut self, event: GatewayEvent) {
        let now = now_secs();
        let connection = self.gateway_tx.clone();
        match store::load_settings(&self.store) {
            Ok(snapshot) => self.apply_settings_snapshot(snapshot),
            Err(error) => {
                self.binder.cancel();
                tracing::warn!("QQ 网关事件暂未处理：通知设置读取失败 ({:?})", error.kind());
                return;
            }
        }
        if !connection.same_channel(&self.gateway_tx) {
            // This event was received just before a credential save/reload;
            // it belongs to the channel that the reload has now retired.
            tracing::debug!("QQ 网关旧连接事件已忽略");
            let digest = self.digest(now);
            self.publish(now, &digest);
            return;
        }
        match event {
            GatewayEvent::Ready => {
                self.gateway_state = ("online", now, None);
                self.bad_credentials = false;
            }
            GatewayEvent::Closed {
                reason,
                fatal,
                bad_credentials,
            } => {
                let reason = self.mask(&reason);
                if bad_credentials {
                    tracing::warn!("QQ 通知：{}，等待重新保存 AppID/AppSecret", reason);
                    self.bad_credentials = true;
                }
                if fatal || bad_credentials {
                    self.gateway_fatal = Some(reason.clone());
                    self.gateway = None;
                    self.gateway_state = ("failed", now, Some(reason));
                } else {
                    self.gateway_state = ("offline", now, Some(reason));
                }
            }
            GatewayEvent::ActiveMessages { openid, .. }
                if self.openid_value().is_none() || openid.as_deref() != self.openid_value() =>
            {
                tracing::debug!("QQ 网关收到非管理员的主动消息开关事件，已忽略");
            }
            GatewayEvent::ActiveMessages { accepted, at, .. } => {
                if accepted {
                    self.ledger.modes.admin_accepted_at = at.max(1);
                } else {
                    self.ledger.modes.admin_rejected_at = at.max(1);
                }
                self.dirty = true;
            }
            GatewayEvent::C2c {
                openid,
                msg_id,
                content,
                at,
            } => match self.binder.on_message(&openid, &content, at) {
                BindDecision::Bind { openid, via } => {
                    self.finish_bind(&openid, via, Some(&msg_id), None, at)
                        .await;
                }
                BindDecision::Ignore => {
                    if !openid.is_empty() && Some(openid.as_str()) == self.openid_value() {
                        self.note_arrival(Chat::C2c, &openid, &msg_id, at);
                        // The admin wrote to the bot: a passive reply window
                        // opens and the wakeup cycle restarts.
                        self.passive = Some(PassiveTarget {
                            msg_id: msg_id.clone(),
                            received_at: at,
                            replies_used: 0,
                        });
                        self.ledger.record_admin_message(at);
                        self.dirty = true;
                        // Only a read-only command gets an answer.
                        if let Some(cmd) = commands::parse(&content) {
                            self.answer_command(cmd, now).await;
                        } else if commands::parse_query(&content) {
                            self.answer_private_query(now);
                        } else {
                            self.answer_private_chat(&openid, &msg_id, &content, now);
                        }
                        // A new passive window: pending 开播/下播 go out now.
                        self.deliver_live(now).await;
                    } else {
                        tracing::debug!("QQ 网关收到绑定窗口外的消息，已忽略");
                    }
                }
            },
            GatewayEvent::GroupJoined { openid, at } => {
                self.note_group(&openid, at, GroupChange::Discovered);
            }
            GatewayEvent::GroupLeft { openid, at } => {
                self.note_group(&openid, at, GroupChange::Left);
            }
            GatewayEvent::GroupRejected { openid, at } => {
                self.note_group(&openid, at, GroupChange::Rejected);
            }
            GatewayEvent::GroupAt {
                openid,
                msg_id,
                author,
                content,
                attachment,
                at,
            } => {
                self.note_group(&openid, at, GroupChange::Discovered);
                self.note_arrival(Chat::Group, &openid, &msg_id, at);
                self.answer_group_at(
                    &openid,
                    &msg_id,
                    &content,
                    attachment.as_ref(),
                    author.as_deref(),
                    at,
                );
            }
            GatewayEvent::GroupMessage {
                openid,
                msg_id,
                author,
                content,
                author_bot,
                reply_id,
                at,
            } => {
                self.note_arrival(Chat::Group, &openid, &msg_id, at);
                self.answer_group_message(
                    &openid,
                    &msg_id,
                    &content,
                    author_bot,
                    reply_id.as_deref(),
                    author.as_deref(),
                    at,
                );
            }
            GatewayEvent::FriendAdd {
                openid,
                event_id,
                at,
            } => match self.binder.on_friend_add(&openid, at) {
                BindDecision::Bind { openid, via } => {
                    self.finish_bind(&openid, via, None, event_id.as_deref(), at)
                        .await;
                }
                BindDecision::Ignore => {
                    tracing::debug!("QQ 网关收到绑定窗口外的加好友事件，已忽略")
                }
            },
        }
        let digest = self.digest(now);
        self.publish(now, &digest);
    }

    /// Answer a read-only command with one passive reply. Rate-limited;
    /// reads state, never changes it (besides the reply slot it uses).
    async fn answer_command(&mut self, cmd: commands::Cmd, now: u64) {
        if !self.cfg.enabled || !self.cfg.commands_enabled || !self.gateway_owner {
            tracing::debug!("QQ 指令未启用或本节点不是网关节点，已忽略");
            return;
        }
        if !self.limiter.allow(now) {
            tracing::debug!("QQ 指令回复过于频繁，已忽略");
            return;
        }
        let Some(target) = self.passive.clone().filter(|target| target.usable(now)) else {
            return;
        };
        let digest = self.digest(now);
        let ctx = self.render_context(now, digest.owner.clone(), None);
        let watched: HashMap<String, String> = self
            .watch_channels
            .iter()
            .flat_map(|channel| {
                channel.accounts.iter().map(|(p, id)| {
                    (
                        super::config::watch_account_ident(p, id),
                        channel.name.clone(),
                    )
                })
            })
            .collect();
        let mut grouped: Vec<(String, commands::StatusChannel)> = Vec::new();
        for obs in &self.live_now {
            let watched_name = watched.get(&obs.ident()).cloned();
            let name = watched_name
                .clone()
                .or_else(|| obs.readable_name())
                .unwrap_or_default();
            let key = if watched_name.is_some() {
                format!("watch:{name}")
            } else if name.is_empty() {
                obs.ident()
            } else {
                format!("{}:{name}", obs.platform)
            };
            if let Some((_, channel)) = grouped.iter_mut().find(|(existing, _)| existing == &key) {
                if !channel
                    .platforms
                    .iter()
                    .any(|platform| platform == &obs.platform)
                {
                    channel.platforms.push(obs.platform.clone());
                }
            } else {
                grouped.push((
                    key,
                    commands::StatusChannel {
                        name,
                        platforms: vec![obs.platform.clone()],
                    },
                ));
            }
        }
        let live_names: Vec<_> = grouped.into_iter().map(|(_, channel)| channel).collect();
        let open = self
            .tracker
            .open_entries()
            .into_iter()
            .map(|(kind, node, since, severity)| commands::OpenEntry {
                kind,
                node,
                since,
                severity,
            })
            .collect();
        let text = commands::reply(
            cmd,
            &commands::View {
                now,
                ctx: &ctx,
                digest: &digest,
                ledger: &self.ledger,
                open,
                passive: Some(&target),
                live: live_names,
                watch: &self.watch_channels,
                gateway_online: self.gateway_state.0 == "online",
                membership_paused: self.was_membership_blocked,
            },
        );
        self.send_private_reply(&target, &text, format!("notify.command:{cmd:?}"), now)
            .await;
    }

    /// The private form of the group 「查询」: the same card, answered
    /// through the passive window the admin just opened.
    fn answer_private_query(&mut self, now: u64) {
        if !self.cfg.enabled || !self.cfg.commands_enabled || !self.gateway_owner {
            tracing::debug!("QQ 查询未启用或本节点不是网关节点，已忽略");
            return;
        }
        if !self.limiter.allow(now) {
            tracing::debug!("QQ 查询回复过于频繁，已忽略");
            return;
        }
        let Some(target) = self.passive.clone().filter(|target| target.usable(now)) else {
            return;
        };
        let Some(openid) = self
            .openid_value()
            .filter(|id| !id.is_empty())
            .map(str::to_string)
        else {
            return;
        };
        let Some(sender) = self.group_sender() else {
            return;
        };
        let seq = target.replies_used + 1;
        if let Some(passive) = self.passive.as_mut().filter(|p| p.msg_id == target.msg_id) {
            passive.replies_used = seq;
        }
        let msg_id = target.msg_id;
        let context = AttemptContext::new("notify.command", "notify.command:Query", "command");
        tokio::spawn(async move {
            group_send::answer_c2c_query(&sender, &openid, &msg_id, seq, &context, now).await;
        });
    }

    async fn send_private_reply(
        &mut self,
        target: &PassiveTarget,
        text: &str,
        key: String,
        now: u64,
    ) {
        let Some(sink) = self.sink() else {
            return;
        };
        let token =
            match tokio::time::timeout(Duration::from_secs(SEND_CAP_SECS), sink.token()).await {
                Ok(Ok(token)) => token,
                _ => return,
            };
        let seq = target.replies_used + 1;
        let result = api::send_c2c(
            &self.http,
            self.cfg.qq.api_base(),
            &token,
            &C2cMessage {
                openid: self.openid_value().unwrap_or_default(),
                content: text,
                markdown: false,
                mode: QqMode::Passive,
                msg_id: Some(&target.msg_id),
                event_id: None,
                msg_seq: seq,
            },
            &AttemptContext::new("notify.command", key, "command"),
            now,
        )
        .await;
        if result.http_status != 0 {
            if let Some(passive) = self.passive.as_mut().filter(|p| p.msg_id == target.msg_id) {
                passive.replies_used = seq;
            }
        }
        if !result.ok {
            tracing::debug!(
                "QQ 指令回复未送达：http={} code={:?}",
                result.http_status,
                result.code
            );
        }
    }

    async fn finish_bind(
        &mut self,
        openid: &str,
        via: BindVia,
        msg_id: Option<&str>,
        event_id: Option<&str>,
        at: u64,
    ) {
        if !self.binding_writer_current(now_secs()) {
            self.binder.cancel();
            tracing::debug!("QQ 绑定窗口已取消：本节点已不是可写节点");
            return;
        }
        // Save first, sealed in `notify-openid`: the binding must survive a
        // failed reply. A concurrent bind/unbind or credential change wins
        // over this connection's captured revision.
        let write = OpenidWrite {
            change: OpenidChange::Set {
                value: zeroize::Zeroizing::new(openid.to_string()),
                via: match via {
                    BindVia::Message => "message",
                    BindVia::FriendAdd => "friend_add",
                },
            },
            expected: Some(self.openid.revision),
            writer: self.node_id.clone(),
            now: at,
        };
        let expected_generation = self.cred_meta.generation;
        let expected_appid = self.cfg.qq.app_id.trim().to_string();
        let expected_secret = self.secret_rev;
        match store::write_openid_with(&self.store, write, move |tx| {
            let meta = super::credentials::load_meta_tx(tx)?;
            let config = tx.read(store::CONFIG_RECORD)?;
            let appid = config
                .as_ref()
                .and_then(|doc| doc.value.pointer("/qq/app_id"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .trim();
            let secret_revision = tx.read(store::SECRETS_RECORD)?.map(|doc| doc.revision);
            if meta.generation != expected_generation
                || appid != expected_appid
                || secret_revision != expected_secret
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "机器人凭据已更新，请重新绑定",
                ));
            }
            Ok(())
        }) {
            Ok(revision) => {
                tracing::info!(
                    "QQ 通知管理员 openid 已绑定 (openid=<set>, revision {})",
                    revision
                );
                self.reload_settings();
                // 1b: every current member gets the new value.
                super::openid_sync::spawn_push(Arc::clone(&self.store), self.node_id.clone());
            }
            Err(error) => {
                self.binder.cancel();
                tracing::warn!("QQ 通知 openid 保存失败 ({:?})", error.kind());
                return;
            }
        }
        if via == BindVia::Message {
            self.ledger.record_admin_message(at);
            self.dirty = true;
        }
        let Some(sink) = self.sink() else {
            return;
        };
        let token = match sink.token().await {
            Ok(token) => token,
            Err(error) => {
                tracing::debug!("绑定成功回复取消：{}", error.reason);
                return;
            }
        };
        let result = api::send_c2c(
            &self.http,
            self.cfg.qq.api_base(),
            &token,
            &C2cMessage {
                openid,
                content: &format::with_sender(
                    "绑定成功",
                    &self.render_context(at, None, None).node_name(&self.node_id),
                ),
                markdown: false,
                mode: QqMode::Passive,
                msg_id,
                event_id,
                msg_seq: 1,
            },
            &AttemptContext::new("notify.bind", "notify.bind", "bind"),
            at,
        )
        .await;
        if let Some(msg_id) = msg_id {
            self.passive = Some(PassiveTarget {
                msg_id: msg_id.to_string(),
                received_at: at,
                replies_used: 1,
            });
        }
        if !result.ok {
            tracing::debug!(
                "绑定成功回复未送达：http={} code={:?}",
                result.http_status,
                result.code
            );
        }
    }

    /// A queued message can arrive before the next ordinary cluster tick.
    /// Re-read that authority immediately before the binding transaction;
    /// never hold a cluster guard while the store commits.
    fn binding_writer_current(&self, now: u64) -> bool {
        if !self.writer.as_ref().is_some_and(|writer| writer.is_local)
            || !self.gateway_owner
            || !self.credentials_ready()
            || self.gateway_blocker.is_some()
            || self
                .gateway_holder
                .as_ref()
                .is_some_and(|holder| !holder.is_local)
        {
            return false;
        }
        let digest = self.digest(now);
        let blocked =
            digest.enabled && crate::cluster::membership::membership_block_reason().is_some();
        authority::openid_writer(&digest, blocked, self.capable(), self.cred_meta.generation)
            .is_some_and(|(_, is_local)| is_local)
            && authority::may_identify(&digest).is_ok()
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
                "active_day_limit": super::ledger::ACTIVE_PER_DAY,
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
        status["dropped"] = super::dropped();
        status["recorder"] = self.recorder.as_str().into();
        status
    }

    fn publish_status(&self, status: serde_json::Value) {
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
        }
        let mut last = self.signature.lock().unwrap_or_else(|e| e.into_inner());
        if *last != signature {
            *last = signature;
            #[cfg(not(test))]
            crate::webui::events::publish("status");
        }
    }
}

impl Worker {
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

/// The client the group assistant talks to relays with.
///
/// Separate from [`build_http`] on purpose: a relay that thinks for 20 s is
/// normal, a QQ API call that thinks for 20 s is a bug, and one shared client
/// cannot express both. Redirects are off because the only URL this client is
/// given that we did not build ourselves is a QQ attachment, and following a
/// hop would let a relay point us at the LAN.
fn build_llm_http() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(super::llm::complete::REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap_or_default()
}

#[cfg(test)]
#[path = "worker_tests.rs"]
mod tests;
