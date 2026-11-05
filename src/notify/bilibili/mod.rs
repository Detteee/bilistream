//! One bounded live-room adapter over the shared assistant. No QQ transport state.
use crate::danmaku_bot::{account, events::ChatEvent, policy, transport};
use crate::notify::conversation::{
    budget::{Allowed, Budget},
    participation::{self, ParticipationBook, Signal},
};
use crate::notify::{authority, llm, store};
use crate::storage::Store;
use std::{
    collections::VecDeque,
    io,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, LazyLock, Mutex,
    },
};
use tokio::sync::mpsc;

mod runtime;
mod emotes;
pub(crate) use emotes::{edit_emote, emote_view, recognize_emotes, refresh_emotes};
mod session;
pub(crate) mod sync;
#[cfg(test)]
mod tests;
mod turn;
pub(crate) mod view;

const QUEUE: usize = 64;
const INPUT_BYTES: usize = 2048;
const JOB_SECS: u64 = 60;
const CHECKPOINT_SECS: u64 = 15;
type Guard = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Clone)]
pub(crate) struct Context {
    permit: authority::Permit,
    store: Arc<Store>,
    settings: Arc<store::SettingsReader>,
    memory: Arc<Mutex<llm::memory::Memory>>,
    images: llm::image_state::Shared,
    http: reqwest::Client,
    cfg: Arc<crate::config::Config>,
}

static CONTEXT: Mutex<Option<Context>> = Mutex::new(None);
static INPUT: Mutex<Option<mpsc::Sender<ChatEvent>>> = Mutex::new(None);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static VIEW: LazyLock<Mutex<serde_json::Value>> = LazyLock::new(|| {
    Mutex::new(serde_json::json!({"ready":false,"reason":"qq_holder_unavailable"}))
});

pub(crate) fn publish_context(
    permit: Option<authority::Permit>,
    store: Arc<Store>,
    settings: Arc<store::SettingsReader>,
    memory: Arc<Mutex<llm::memory::Memory>>,
    images: llm::image_state::Shared,
    http: reqwest::Client,
    cfg: Option<crate::config::Config>,
) {
    let value = permit.zip(cfg).map(|(permit, cfg)| Context {
        permit: permit.assistant(),
        store,
        settings,
        memory,
        images,
        http,
        cfg: Arc::new(cfg),
    });
    *CONTEXT.lock().unwrap_or_else(|p| p.into_inner()) = value;
}

fn current_context() -> Option<Context> {
    CONTEXT
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone()
        .filter(|ctx| ctx.permit.is_current())
}

pub(crate) fn holder_ready() -> bool {
    current_context().is_some()
}
pub(crate) fn holder_guard() -> Option<Guard> {
    let permit = current_context()?.permit;
    Some(Arc::new(move || permit.is_current()))
}

/// WebSocket input never waits for a model, disk write, or cross-node metadata.
pub(crate) fn ingest(event: ChatEvent) -> bool {
    if event.text.len() > INPUT_BYTES || event.room_id == 0 || !holder_ready() {
        return false;
    }
    let sent = INPUT
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .is_some_and(|tx| tx.try_send(event).is_ok());
    if !sent {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
    sent
}

pub(crate) struct BiliWorker {
    alive: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
    room: Arc<Mutex<Room>>,
}
impl BiliWorker {
    pub(crate) fn stop(&self) {
        self.alive.store(false, Ordering::Release);
        INPUT.lock().unwrap_or_else(|p| p.into_inner()).take();
        self.task.abort();
        self.room.lock().unwrap_or_else(|p| p.into_inner()).abort();
    }
}

impl Drop for BiliWorker {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(crate) fn start() -> BiliWorker {
    let (tx, rx) = mpsc::channel(QUEUE);
    *INPUT.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
    let alive = Arc::new(AtomicBool::new(true));
    let room = Arc::new(Mutex::new(Room::default()));
    let task = tokio::spawn(runtime::run(rx, Arc::clone(&alive), Arc::clone(&room)));
    BiliWorker { alive, task, room }
}

#[derive(Default)]
struct Room {
    id: u64,
    binding: (u64, u64, u64, u64),
    owner: Option<authority::Permit>,
    book: ParticipationBook,
    tasks: Budget,
    judge: Budget,
    unknown_until: u64,
    baseline: bool,
    saved_at: u64,
    pending: Option<Candidate>,
    input_seq: u64,
    flight: Option<tokio::task::AbortHandle>,
    consolidation: Option<tokio::task::AbortHandle>,
    emote_job: Option<tokio::task::AbortHandle>,
    emote_next: u64,
    view: view::State,
    last_input: u64,
    restored_revision: Option<u64>,
    /// Original replied-to member remains available until observed AI echo.
    replies: VecDeque<ReplyOrigin>,
}
struct Candidate {
    event: ChatEvent,
    id: String,
}

impl Room {
    fn abort(&mut self) {
        self.view.stop("holder_unavailable");
        if let Some(task) = self.flight.take() {
            task.abort();
        }
        if let Some(task) = self.consolidation.take() {
            task.abort();
        }
        if let Some(task) = self.emote_job.take() {
            task.abort();
        }
        self.pending = None;
    }
}

struct ReplyOrigin {
    ids: Vec<String>,
    inflight: bool,
    source: String,
    trigger: llm::Trigger,
    purpose: llm::decide::Purpose,
    at: u64,
    charged: bool,
}

fn group(room: u64) -> String {
    format!("bili:{room}")
}
fn now() -> u64 {
    crate::storage::now()
}

fn replies_to_bot(
    event: &ChatEvent,
    account: &account::AccountSnapshot,
    memory: &llm::memory::Memory,
) -> bool {
    event.reply_message_id.as_deref().is_some_and(|id| {
        memory.was_said(llm::memory::Scope::Bilibili(event.room_id), id)
    })
        // A separate dedicated UID is an unambiguous server reply target even
        // when the platform omits the quoted message ID. Main remains human.
        || (account.dedicated
            && account.broadcaster_uid != Some(account.uid)
            && event.reply_uid == Some(account.uid))
}

fn resolve(
    alive: &Arc<AtomicBool>,
) -> Option<(Context, account::AccountSnapshot, policy::Policy, Guard)> {
    if !alive.load(Ordering::Acquire) {
        return None;
    }
    let ctx = current_context()?;
    let account = account::snapshot_from(&ctx.store, &ctx.cfg)
        .ok()
        .flatten()?;
    if !account.dedicated {
        return None;
    }
    let (policy, revision) = policy::load(&ctx.store).ok()?;
    let saved = ctx.clone();
    let expected = account.clone();
    let alive = Arc::clone(alive);
    let guard: Guard = Arc::new(move || {
        alive.load(Ordering::Acquire)
            && saved.permit.is_current()
            && expected.is_current_in(&saved.store, &saved.cfg)
            && saved
                .store
                .revision(policy::RECORD)
                .ok()
                .flatten()
                .unwrap_or(0)
                == revision
    });
    Some((ctx, account, policy, guard))
}

pub(crate) fn status() -> serde_json::Value {
    let mut view = VIEW.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let ready = holder_ready();
    view["holder_ready"] = ready.into();
    if !ready {
        view["view"] = serde_json::json!({"enabled":false,"ready":false,"state":"unavailable",
            "reason":"holder_unavailable","frames":0,"last_sample_age_secs":null});
    }
    if let Some(room) = view["room_id"].as_u64() {
        view["context"] = llm::context::bili_recent(room);
    }
    view["dropped"] = DROPPED.load(Ordering::Relaxed).into();
    view
}

pub(crate) fn preview(store: &Store, room_id: u64, text: &str) -> io::Result<serde_json::Value> {
    let settings = store::load_settings(store)?;
    let (policy, _) = policy::load(store)?;
    let cfg = &settings.config.0.llm;
    let sources = llm::knowledge::SourcePlan::for_bilibili(cfg, policy.knowledge_docs);
    let hits = sources.reply(store, text, None, Vec::new());
    Ok(
        serde_json::json!({"room_id":room_id,"hits":hits,"sources":sources.rows(store),"memory":llm::memory::bilibili::recall(store,room_id,text,"",now(),&cfg.memory)}),
    )
}

pub(crate) fn memory_view(store: &Store, room_id: u64) -> io::Result<serde_json::Value> {
    llm::memory::bilibili::view(store, room_id)
}

/// The operator clears facts on the effective holder. Existing admission and
/// membership checks run again in the same transaction as the revision CAS.
pub(crate) async fn clear_memory(
    store: Arc<Store>,
    room_id: u64,
    expected_revision: u64,
    admission: Guard,
) -> io::Result<serde_json::Value> {
    let ctx = current_context()
        .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "请在当前助手节点清理记忆"))?;
    if !Arc::ptr_eq(&store, &ctx.store)
        || u64::try_from(ctx.cfg.bililive.room).ok() != Some(room_id)
    {
        return Err(io::Error::new(io::ErrorKind::WouldBlock, "直播间已变化"));
    }
    let writer = ctx.cfg.cluster.node_id.clone();
    let current: Guard = Arc::new(move || admission() && ctx.permit.is_current());
    let saved = Arc::clone(&store);
    tokio::task::spawn_blocking(move || {
        llm::memory::bilibili::clear(&saved, room_id, expected_revision, &writer, current)
    })
    .await
    .map_err(io::Error::other)??;
    memory_view(&store, room_id)
}
