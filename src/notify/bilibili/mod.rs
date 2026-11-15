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
#[cfg(test)]
mod frontend_tests;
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

#[cfg(test)]
tokio::task_local! {
    static TEST_CONTEXT: Context;
}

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
    #[cfg(test)]
    if let Ok(context) = TEST_CONTEXT.try_with(Clone::clone) {
        return context.permit.is_current().then_some(context);
    }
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

pub(crate) fn holder_publication_guard() -> Option<Guard> {
    let context = current_context()?;
    Some(Arc::new(move || {
        context.permit.publication_current()
            && authority::PermitIdentity::read(&context.settings).as_ref()
                == Some(context.permit.identity())
    }))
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
    memory_binding: Option<llm::memory_binding::MemoryBinding>,
    owner: Option<authority::Permit>,
    book: ParticipationBook,
    tasks: Budget,
    judge: Budget,
    unknown_until: u64,
    baseline: bool,
    saved_at: u64,
    pending: Option<Candidate>,
    input_epoch: Option<u64>,
    input_seq: u64,
    flight: Option<tokio::task::AbortHandle>,
    consolidation: Option<tokio::task::AbortHandle>,
    consolidation_current: Option<Guard>,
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
    memory_binding: llm::memory_binding::MemoryBinding,
}

impl Room {
    fn replace_memory_binding(
        &mut self,
        binding: Option<llm::memory_binding::MemoryBinding>,
        memory: &Arc<Mutex<llm::memory::Memory>>,
        at: u64,
    ) {
        if self.memory_binding == binding {
            return;
        }
        if let Some(task) = self.flight.take() {
            task.abort();
        }
        if let Some(task) = self.consolidation.take() {
            task.abort();
        }
        self.consolidation_current = None;
        let key = group(self.id);
        let control = self.book.control(&key, at);
        self.book = ParticipationBook::default();
        self.book.restore_control(&key, &control, at);
        self.pending = None;
        self.replies.clear();
        self.input_epoch = None;
        self.input_seq = 0;
        self.memory_binding = binding;
        llm::memory::lock(memory).rotate_bilibili();
    }

    fn local_message_id(&mut self) -> Option<String> {
        let epoch = match self.input_epoch {
            Some(epoch) => epoch,
            None => {
                let mut bytes = [0u8; 8];
                getrandom::fill(&mut bytes).ok()?;
                let epoch = u64::from_be_bytes(bytes).max(1);
                self.input_epoch = Some(epoch);
                epoch
            }
        };
        self.input_seq = self.input_seq.checked_add(1)?;
        Some(format!("local:{epoch:016x}:{}", self.input_seq))
    }

    fn abort(&mut self) {
        self.abort_participation();
        if let Some(task) = self.consolidation.take() {
            task.abort();
        }
        self.consolidation_current = None;
    }

    fn abort_participation(&mut self) {
        self.view.stop("holder_unavailable");
        if let Some(task) = self.flight.take() {
            task.abort();
        }
        if let Some(task) = self.emote_job.take() {
            task.abort();
        }
        self.pending = None;
    }

    fn suspend_unavailable(&mut self) {
        if self
            .consolidation
            .as_ref()
            .is_some_and(|task| !task.is_finished())
            && self
                .consolidation_current
                .as_ref()
                .is_some_and(|current| current())
        {
            self.abort_participation();
        } else {
            self.abort();
        }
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
    let (policy, revision) = policy::load(&ctx.store).ok()?;
    if !account.dedicated && !account.learning_allowed(&policy, &ctx.cfg) {
        return None;
    }
    let saved = ctx.clone();
    let expected = account.clone();
    let alive = Arc::clone(alive);
    let guard: Guard = Arc::new(move || {
        alive.load(Ordering::Acquire)
            && saved.permit.is_current()
            && crate::danmaku_bot::sync::ready(&saved.cfg)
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
    let binding =
        llm::memory_binding::snapshot(store, llm::memory::Scope::Bilibili(room_id), (0, 0, 0, 0))?;
    let mut recalled = if policy.episodic {
        match binding.domain {
            llm::learning::Domain::BiliRoom { room_id } => {
                llm::memory::bilibili::recall(store, room_id, text, "", now(), &cfg.memory)
            }
            llm::learning::Domain::QqGroup { local_id, .. } => llm::memory::Memory::recall_with(
                &llm::memory::load_episodes(store)?,
                llm::memory::Scope::Group(local_id),
                text,
                "",
                now(),
                &cfg.memory,
            ),
        }
    } else {
        Vec::new()
    };
    if policy.episodic {
        for line in
            llm::memory::learning::recall(store, &binding.domain, text, "", now(), &cfg.memory)
        {
            if !recalled.contains(&line) {
                recalled.insert(0, line);
            }
        }
        recalled.truncate(4);
    }
    if !binding.is_current(store, binding.source_binding) {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "共享记忆关联已改变，请重新读取",
        ));
    }
    Ok(
        serde_json::json!({"room_id":room_id,"hits":hits,"sources":sources.rows(store),"memory":recalled}),
    )
}

pub(crate) fn memory_view(store: &Store, room_id: u64) -> io::Result<serde_json::Value> {
    use llm::learning::Domain;
    let _publication = llm::knowledge::replication::publication(store)?;
    let knowledge_receipt = llm::knowledge::replication::receipt(store)?;
    let binding =
        llm::memory_binding::snapshot(store, llm::memory::Scope::Bilibili(room_id), (0, 0, 0, 0))?;
    let mut view = match &binding.domain {
        Domain::BiliRoom { .. } => llm::memory::bilibili::view(store, room_id)?,
        Domain::QqGroup { local_id, .. } => serde_json::json!({
            "episodes":llm::memory::load_episodes(store)?.into_iter().filter(|entry|entry.local_id == *local_id).collect::<Vec<_>>(),
            "members":llm::memory::load_members(store)?.into_iter().filter(|entry|entry.local_id == *local_id).map(|entry|serde_json::json!({
                "local_id":entry.local_id,"key":entry.key,"label":entry.label,"display_name":entry.display_name(),"names":entry.names,"origin":entry.origin,"facts":entry.facts,"at":entry.at,
            })).collect::<Vec<_>>(),
            "revision":store.revision(llm::memory::MEMORY_RECORD)?.unwrap_or(0),
            "names_limited":llm::memory::names_limited(store),
        }),
    };
    view["learned"] = serde_json::to_value(llm::memory::learning::entries(store, &binding.domain)?)
        .map_err(io::Error::other)?;
    view["shared_with_qq"] = serde_json::json!(matches!(binding.domain, Domain::QqGroup { .. }));
    view["domain"] = serde_json::to_value(&binding.domain).map_err(io::Error::other)?;
    view["link_generation"] = binding.link_generation.into();
    view["room_id"] = room_id.into();
    view["knowledge_receipt"] = knowledge_receipt.into();
    view["cleanup_pending"] = (!llm::memory::cleanup::ready(store, &binding.domain)).into();
    view["memory_ready"] = llm::memory::learning::ready(store, &binding.domain).into();
    view["origin"] = serde_json::to_value(llm::memory_binding::origin_for_scope(
        store,
        llm::memory::Scope::Bilibili(room_id),
    )?)
    .map_err(io::Error::other)?;
    if !binding.is_current(store, binding.source_binding) {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "共享记忆关联已改变，请重新读取",
        ));
    }
    Ok(view)
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberNameEdit {
    pub key: String,
    pub name: String,
    pub expected_revision: u64,
    pub expected_domain: llm::learning::Domain,
    pub expected_link_generation: u64,
}

pub(crate) async fn set_member_name(
    store: Arc<Store>,
    room_id: u64,
    edit: MemberNameEdit,
    admission: Guard,
) -> io::Result<serde_json::Value> {
    let ctx = current_context()
        .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "请在当前助手节点修改称呼"))?;
    if !Arc::ptr_eq(&store, &ctx.store)
        || u64::try_from(ctx.cfg.bililive.room).ok() != Some(room_id)
    {
        return Err(io::Error::new(io::ErrorKind::WouldBlock, "直播间已变化"));
    }
    let writer = ctx.cfg.cluster.node_id.clone();
    let binding =
        llm::memory_binding::snapshot(&store, llm::memory::Scope::Bilibili(room_id), (0, 0, 0, 0))?;
    if binding.domain != edit.expected_domain
        || binding.link_generation != edit.expected_link_generation
    {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "共享记忆关联已改变，请重新读取后确认",
        ));
    }
    let saved = Arc::clone(&store);
    let held_binding = binding.clone();
    let current: Guard = Arc::new(move || {
        admission()
            && ctx.permit.is_current()
            && held_binding.is_current(&saved, held_binding.source_binding)
    });
    let saved = Arc::clone(&store);
    let revision = tokio::task::spawn_blocking(move || match binding.domain {
        llm::learning::Domain::BiliRoom { .. } => llm::memory::bilibili::set_member_name(
            &saved,
            room_id,
            &edit.key,
            edit.expected_revision,
            &edit.name,
            &writer,
            current,
        ),
        llm::learning::Domain::QqGroup { local_id, .. } => llm::memory::set_member_name_guarded(
            &saved,
            local_id,
            &edit.key,
            edit.expected_revision,
            &edit.name,
            current,
        ),
    })
    .await
    .map_err(io::Error::other)??;
    Ok(serde_json::json!({"revision":revision}))
}

/// The operator clears facts on the effective holder. Existing admission and
/// membership checks run again in the same transaction as the revision CAS.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemoryClear {
    pub expected_revision: u64,
    pub expected_knowledge_receipt: String,
    pub expected_domain: llm::learning::Domain,
    pub expected_link_generation: u64,
    pub origin: Option<llm::learning::Origin>,
}

pub(crate) async fn clear_memory(
    store: Arc<Store>,
    room_id: u64,
    clear: MemoryClear,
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
    let binding =
        llm::memory_binding::snapshot(&store, llm::memory::Scope::Bilibili(room_id), (0, 0, 0, 0))?;
    if binding.domain != clear.expected_domain
        || binding.link_generation != clear.expected_link_generation
    {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "共享记忆关联已改变，请重新读取后确认",
        ));
    }
    if clear.origin.as_ref().is_some_and(|origin| {
        llm::memory_binding::origin_for_scope(&store, llm::memory::Scope::Bilibili(room_id))
            .as_ref()
            .ok()
            != Some(origin)
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "仅能清除当前直播间的来源贡献",
        ));
    }
    let held_binding = binding.clone();
    let held_store = Arc::clone(&store);
    let current: Guard = Arc::new(move || {
        admission()
            && ctx.permit.publication_current()
            && authority::PermitIdentity::read(&ctx.settings).as_ref()
                == Some(ctx.permit.identity())
            && llm::memory_binding::snapshot_for_publication(
                &held_store,
                held_binding.source_scope,
                held_binding.source_binding,
            )
            .is_ok_and(|current| current == held_binding)
    });
    let saved = Arc::clone(&store);
    tokio::task::spawn_blocking(move || {
        if let Some(origin) = clear.origin {
            return llm::memory::cleanup::clear_origin(
                &saved,
                &binding.domain,
                &origin,
                clear.expected_revision,
                Some(&clear.expected_knowledge_receipt),
                &writer,
                current,
            );
        }
        match binding.domain {
            llm::learning::Domain::BiliRoom { .. } => {
                llm::memory::bilibili::clear_with_knowledge_receipt(
                    &saved,
                    room_id,
                    clear.expected_revision,
                    Some(&clear.expected_knowledge_receipt),
                    &writer,
                    current,
                )
            }
            llm::learning::Domain::QqGroup { local_id, .. } => {
                llm::memory::clear_long_memory_with_knowledge_receipt(
                    &saved,
                    Some(local_id),
                    Some(clear.expected_revision),
                    Some(&clear.expected_knowledge_receipt),
                    current,
                )
                .map(|_| ())
            }
        }
    })
    .await
    .map_err(io::Error::other)??;
    memory_view(&store, room_id)
}
