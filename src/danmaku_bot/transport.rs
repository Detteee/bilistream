//! Small local sender: bounded admission, account-specific pacing and one retry.
//! Nodes do not reserve slots remotely; definite rate rejections reuse Bili retry.
use super::{
    account::{self, AccountSnapshot},
    events::{self, Accepted, Origin},
    text,
};
use crate::config::Config;
use crate::plugins::bilibili::{self, DanmakuError};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::Duration,
};
use tokio::{
    sync::{Mutex as AsyncMutex, Semaphore},
    time::Instant,
};

pub(crate) type Guard = Arc<dyn Fn() -> bool + Send + Sync>;
const CADENCE: Duration = Duration::from_secs(2);
const SEND_DEADLINE: Duration = Duration::from_secs(30);
const CAPABILITY_TTL: Duration = Duration::from_secs(300);
static ADMISSION: Semaphore = Semaphore::const_new(8);
type Pace = Arc<AsyncMutex<Instant>>;
static PACES: Mutex<VecDeque<(u64, Pace)>> = Mutex::new(VecDeque::new());

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
pub(crate) struct LengthCapability {
    pub units: usize,
    pub confirmed: bool,
}
impl Default for LengthCapability {
    fn default() -> Self {
        Self {
            units: text::UNKNOWN_LENGTH,
            confirmed: false,
        }
    }
}
#[derive(Clone, PartialEq, Eq)]
struct Key {
    room: u64,
    uid: u64,
    generation: u64,
    revision: u64,
    dedicated: bool,
    local_epoch: u64,
}
impl Key {
    fn of(s: &AccountSnapshot) -> Self {
        Self {
            room: s.room_id,
            uid: s.uid,
            generation: s.generation,
            revision: s.credential_revision,
            dedicated: s.dedicated,
            local_epoch: s.local_epoch,
        }
    }
}
struct Capability {
    key: Key,
    value: LengthCapability,
    at: Instant,
}
static CAPABILITY: Mutex<Option<Capability>> = Mutex::new(None);
static CAPABILITY_FETCH: Semaphore = Semaphore::const_new(1);

pub(crate) fn length(snapshot: &AccountSnapshot) -> LengthCapability {
    CAPABILITY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|entry| entry.key == Key::of(snapshot) && entry.at.elapsed() < CAPABILITY_TTL)
        .map(|entry| entry.value)
        .unwrap_or_default()
}

fn parsed_length(value: &Value) -> Option<usize> {
    if value["code"].as_i64() != Some(0) {
        return None;
    }
    let n = value.pointer("/data/property/danmu/length")?.as_u64()?;
    (1..=1000).contains(&n).then_some(n as usize)
}

/// Read-only discovery, fenced against delayed responses from a previous binding.
pub(crate) async fn refresh_length(snapshot: &AccountSnapshot) -> LengthCapability {
    {
        let cache = CAPABILITY.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = cache
            .as_ref()
            .filter(|entry| entry.key == Key::of(snapshot))
        {
            let ttl = if entry.value.confirmed {
                CAPABILITY_TTL
            } else {
                Duration::from_secs(30)
            };
            if entry.at.elapsed() < ttl {
                return entry.value;
            }
        }
    }
    let Ok(_permit) = CAPABILITY_FETCH.try_acquire() else {
        return length(snapshot);
    };
    let result: Result<Value, DanmakuError> = async {
        let mut url = reqwest::Url::parse(
            "https://api.live.bilibili.com/xlive/web-room/v1/index/getInfoByUser",
        )?;
        url.query_pairs_mut()
            .append_pair("room_id", &snapshot.room_id.to_string())
            .append_pair("from", "0");
        let response = bilibili::danmaku_http_client()?
            .get(url)
            .header(
                "Cookie",
                bilibili::bili_credential_cookie(&snapshot.credentials),
            )
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|e| e.without_url())?
            .error_for_status()
            .map_err(|e| e.without_url())?;
        let bytes = crate::plugins::http::response_bytes_limited(response, 256 * 1024).await?;
        Ok(serde_json::from_slice(&bytes)?)
    }
    .await;
    let value = result
        .as_ref()
        .ok()
        .and_then(parsed_length)
        .map(|units| LengthCapability {
            units,
            confirmed: true,
        })
        .unwrap_or_default();
    let current = crate::config::load_config()
        .await
        .ok()
        .is_some_and(|cfg| snapshot.is_current(&cfg));
    if current {
        let mut cache = CAPABILITY.lock().unwrap_or_else(|e| e.into_inner());
        // A failed refresh never erases a still-fresh confirmed allowance.
        if value.confirmed
            || cache.as_ref().is_none_or(|entry| {
                entry.key != Key::of(snapshot) || entry.at.elapsed() >= CAPABILITY_TTL
            })
        {
            *cache = Some(Capability {
                key: Key::of(snapshot),
                value,
                at: Instant::now(),
            });
        }
    }
    length(snapshot)
}

/// The backend's existing maintenance tick renews the allowance even while a
/// healthy socket stays connected for hours. It never joins the input/send path.
pub(crate) async fn maintain_length(cfg: &Config) {
    if !crate::cluster::local_monitoring_allowed(cfg) && !crate::notify::bilibili::holder_ready() {
        return;
    }
    if let Ok(Some(snapshot)) = account::snapshot(cfg) {
        refresh_length(&snapshot).await;
    }
}

fn pace(uid: u64) -> Pace {
    let mut paces = PACES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, pace)) = paces.iter().find(|(id, _)| *id == uid) {
        return pace.clone();
    }
    while paces.len() >= 4 {
        paces.pop_front();
    }
    let pace = Arc::new(AsyncMutex::new(Instant::now()));
    paces.push_back((uid, pace.clone()));
    pace
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DeliveryState {
    ApiAccepted,
    RoomObserved,
    Rejected,
    Unconfirmed,
    Retired,
    Busy,
}

#[derive(Clone)]
pub(crate) struct Fragment {
    pub text: String,
    pub message_id: Option<String>,
}
#[derive(Default)]
pub(crate) struct SendReport {
    pub accepted: Vec<Fragment>,
    pub failure: Option<DeliveryState>,
}
#[derive(Clone, Serialize)]
struct LastSend {
    at: u64,
    origin: Origin,
    state: DeliveryState,
    accepted: usize,
    accepted_units: usize,
    #[serde(skip)]
    room: u64,
    #[serde(skip)]
    uid: u64,
    #[serde(skip)]
    ids: Vec<String>,
}
static LAST_SEND: Mutex<Option<LastSend>> = Mutex::new(None);

pub(crate) fn status() -> Value {
    let mut last = LAST_SEND.lock().unwrap_or_else(|e| e.into_inner()).clone();
    if let Some(value) = last.as_mut() {
        if value.state == DeliveryState::ApiAccepted
            && crate::storage::now().saturating_sub(value.at) > 90
        {
            value.state = DeliveryState::Unconfirmed;
        }
    }
    serde_json::json!({"last_send":last,"cadence_seconds":2,"max_fragments":text::MAX_FRAGMENTS})
}

pub(crate) fn note_observed(room: u64, uid: u64, id: &str) {
    let mut last = LAST_SEND.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(last) = last.as_mut() {
        if last.room == room
            && last.uid == uid
            && last.ids.iter().any(|key| key == id)
            && last.ids.len() == last.accepted
            && last
                .ids
                .iter()
                .all(|key| events::was_observed(room, uid, key))
            && last.state == DeliveryState::ApiAccepted
        {
            last.state = DeliveryState::RoomObserved;
        }
    }
}

fn note(snapshot: &AccountSnapshot, origin: Origin, report: &SendReport) {
    *LAST_SEND.lock().unwrap_or_else(|e| e.into_inner()) = Some(LastSend {
        at: crate::storage::now(),
        origin,
        state: report.failure.clone().unwrap_or_else(|| {
            if !report.accepted.is_empty()
                && report.accepted.iter().all(|fragment| {
                    fragment
                        .message_id
                        .as_deref()
                        .is_some_and(|id| events::was_observed(snapshot.room_id, snapshot.uid, id))
                })
            {
                DeliveryState::RoomObserved
            } else {
                DeliveryState::ApiAccepted
            }
        }),
        accepted: report.accepted.len(),
        accepted_units: report
            .accepted
            .iter()
            .map(|fragment| text::units(&fragment.text))
            .sum(),
        room: snapshot.room_id,
        uid: snapshot.uid,
        ids: report
            .accepted
            .iter()
            .filter_map(|fragment| fragment.message_id.clone())
            .collect(),
    });
}

#[derive(Debug)]
struct Retired;
impl std::fmt::Display for Retired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("弹幕发送已取消：账号、节点或时限已变化")
    }
}
impl std::error::Error for Retired {}
fn retired() -> DanmakuError {
    Box::new(Retired)
}

async fn paced_attempt<F, Fut>(
    pace: &Pace,
    deadline: Instant,
    guard: &Guard,
    operation: F,
) -> Result<Value, DanmakuError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Value, DanmakuError>>,
{
    let mut next = tokio::time::timeout_at(deadline, pace.lock())
        .await
        .map_err(|_| retired())?;
    if *next > Instant::now() {
        tokio::time::timeout_at(deadline, tokio::time::sleep_until(*next))
            .await
            .map_err(|_| retired())?;
    }
    if !guard() || Instant::now() >= deadline {
        return Err(retired());
    }
    *next = Instant::now() + CADENCE;
    drop(next);
    tokio::time::timeout_at(deadline, operation())
        .await
        .map_err(|_| -> DanmakuError { "弹幕发送结果未确认：请求超时".into() })?
}

async fn attempt(
    snapshot: &AccountSnapshot,
    text: &str,
    deadline: Instant,
    guard: &Guard,
    pace: &Pace,
    native: bool,
    attempted: &AtomicBool,
) -> Result<Value, DanmakuError> {
    paced_attempt(pace, deadline, guard, || async {
        if !attempt_account_current(snapshot).await || !guard() {
            return Err(retired());
        }
        let room = i32::try_from(snapshot.room_id).map_err(|_| retired())?;
        attempted.store(true, Ordering::Release);
        #[cfg(test)]
        if let Ok(request) = TEST_REQUEST.try_with(Clone::clone) {
            let client = bilibili::danmaku_http_client()?;
            return if native {
                bilibili::send_emoticon_at(&client, &request.url, &snapshot.credentials, room, text)
                    .await
            } else {
                bilibili::send_danmaku_at(&client, &request.url, &snapshot.credentials, room, text)
                    .await
            };
        }
        if native {
            bilibili::send_emoticon_once(&snapshot.credentials, room, text).await
        } else {
            bilibili::send_danmaku_once(&snapshot.credentials, room, text).await
        }
    })
    .await
}

async fn attempt_account_current(snapshot: &AccountSnapshot) -> bool {
    #[cfg(test)]
    if let Ok(request) = TEST_REQUEST.try_with(Clone::clone) {
        return snapshot.is_current_in(&request.store, &request.cfg);
    }
    crate::config::load_config()
        .await
        .is_ok_and(|cfg| snapshot.is_current(&cfg))
}

// Request-local fixtures exercise the real dispatch/retry path without global
// Store or endpoint mutations leaking into parallel tests.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct TestRequest {
    pub(crate) store: Arc<crate::storage::Store>,
    pub(crate) cfg: Config,
    pub(crate) url: String,
}
#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEST_REQUEST: TestRequest;
}

fn mechanical_config_current(cfg: &Config) -> bool {
    #[cfg(test)]
    if let Ok(request) = TEST_REQUEST.try_with(Clone::clone) {
        let expected = serde_json::to_value(cfg).ok();
        return expected.is_some()
            && expected == serde_json::to_value(&request.cfg).ok()
            && request
                .store
                .read("config.json")
                .ok()
                .flatten()
                .map(|doc| doc.value)
                == expected;
    }
    crate::config::config_is_current(cfg)
}

type AcceptedCallback = Arc<dyn Fn(&str) + Send + Sync>;
#[derive(Default)]
pub(crate) struct AiOptions {
    pub native: Option<(
        crate::notify::stickers::bilibili::Native,
        Arc<crate::storage::Store>,
    )>,
    pub accepted: Option<AcceptedCallback>,
}

struct WireFragment {
    text: String,
    native: bool,
    guard: Guard,
}

fn fragments(
    snapshot: &AccountSnapshot,
    text: &str,
    options: &AiOptions,
    guard: &Guard,
) -> Vec<WireFragment> {
    let mut parts = if snapshot.dedicated || snapshot.generation > 0 {
        text::render(text, length(snapshot).units)
    } else {
        vec![text.to_owned()]
    };
    if options.native.is_some() {
        parts.truncate(text::MAX_FRAGMENTS - 1);
    }
    let mut result: Vec<_> = parts
        .into_iter()
        .map(|text| WireFragment {
            text,
            native: false,
            guard: Arc::clone(guard),
        })
        .collect();
    if let Some((native, store)) = &options.native {
        let native = native.clone();
        let store = Arc::clone(store);
        let account = snapshot.clone();
        let current = Arc::clone(guard);
        let text = native.unique.clone();
        let guard: Guard = Arc::new(move || current() && native.is_current(&store, &account));
        result.push(WireFragment {
            text,
            native: true,
            guard,
        });
    }
    result
}

async fn send(
    snapshot: AccountSnapshot,
    text: &str,
    deadline: Instant,
    guard: Guard,
    origin: Origin,
    options: AiOptions,
) -> (SendReport, Option<Value>, Option<DanmakuError>) {
    let mut report = SendReport::default();
    if text.len() > 16 * 1024 {
        report.failure = Some(DeliveryState::Rejected);
        note(&snapshot, origin, &report);
        return (report, None, Some("弹幕内容过长".into()));
    }
    let fragments = fragments(&snapshot, text, &options, &guard);
    send_prepared(
        snapshot,
        fragments,
        deadline,
        guard,
        origin,
        options.accepted,
        &AtomicBool::new(false),
    )
    .await
}

async fn send_prepared(
    snapshot: AccountSnapshot,
    fragments: Vec<WireFragment>,
    deadline: Instant,
    guard: Guard,
    origin: Origin,
    accepted: Option<AcceptedCallback>,
    attempted: &AtomicBool,
) -> (SendReport, Option<Value>, Option<DanmakuError>) {
    let mut report = SendReport::default();
    let Ok(_admission) = ADMISSION.try_acquire() else {
        report.failure = Some(DeliveryState::Busy);
        note(&snapshot, origin, &report);
        return (report, None, Some("弹幕发送忙，请稍后再试".into()));
    };
    if fragments.is_empty() {
        report.failure = Some(DeliveryState::Rejected);
        note(&snapshot, origin, &report);
        return (report, None, Some("弹幕没有可发送的文字".into()));
    }
    let pace = pace(snapshot.uid);
    let mut last = None;
    for fragment in fragments {
        if !(fragment.guard)() || Instant::now() >= deadline {
            report.failure = Some(DeliveryState::Retired);
            note(&snapshot, origin, &report);
            return (report, last, Some(retired()));
        }
        let key = events::begin(snapshot.room_id, snapshot.uid, &fragment.text);
        let result = bilibili::send_with_one_retry(
            || {
                attempt(
                    &snapshot,
                    &fragment.text,
                    deadline,
                    &fragment.guard,
                    &pace,
                    fragment.native,
                    attempted,
                )
            },
            bilibili::DANMAKU_RATE_LIMIT_BACKOFF,
        )
        .await;
        match result {
            Ok(value) => {
                let id = events::response_id(&value);
                // Register the exact source before an already received room
                // echo can be released by finish(). No newest-flight guessing.
                if guard() {
                    if let (Some(id), Some(callback)) = (&id, &accepted) {
                        callback(id);
                    }
                }
                events::finish(
                    key,
                    id.as_ref().map(|id| Accepted {
                        room_id: snapshot.room_id,
                        uid: snapshot.uid,
                        generation: snapshot.generation,
                        credential_revision: snapshot.credential_revision,
                        message_id: id.clone(),
                        text: fragment.text.clone(),
                        at: crate::storage::now(),
                        origin,
                    }),
                );
                report.accepted.push(Fragment {
                    text: fragment.text,
                    message_id: id,
                });
                last = Some(value);
            }
            Err(error) => {
                events::finish(key, None);
                let code = bilibili::danmaku_rejection_code(error.as_ref());
                report.failure = Some(if code.is_some() {
                    DeliveryState::Rejected
                } else if error.downcast_ref::<Retired>().is_some() || !guard() {
                    DeliveryState::Retired
                } else {
                    DeliveryState::Unconfirmed
                });
                if code == Some(-101) {
                    let _ = account::mark_invalid(&snapshot).await;
                }
                note(&snapshot, origin, &report);
                return (report, last, Some(error));
            }
        }
    }
    note(&snapshot, origin, &report);
    (report, last, None)
}

pub(crate) async fn send_ai(
    snapshot: AccountSnapshot,
    text: &str,
    deadline: Instant,
    guard: Guard,
    options: AiOptions,
) -> SendReport {
    if !snapshot.dedicated {
        return SendReport {
            accepted: Vec::new(),
            failure: Some(DeliveryState::Retired),
        };
    }
    send(snapshot, text, deadline, guard, Origin::Ai, options)
        .await
        .0
}

pub(crate) async fn send_mechanical(cfg: &Config, text: &str) -> Result<Value, DanmakuError> {
    let snapshot = account::snapshot(cfg)?.ok_or("弹幕账号尚未就绪")?;
    let captured = cfg.clone();
    let guard: Guard = Arc::new(move || {
        crate::config::config_is_current(&captured)
            && crate::cluster::local_monitoring_allowed(&captured)
    });
    let (_, value, error) = send(
        snapshot,
        text,
        Instant::now() + SEND_DEADLINE,
        guard,
        Origin::Mechanical,
        AiOptions::default(),
    )
    .await;
    if let Some(error) = error {
        return Err(error);
    }
    value.ok_or_else(|| "弹幕没有可发送的文字".into())
}

fn watch_fragment(
    snapshot: &AccountSnapshot,
    info: &crate::notify::event::LiveInfo,
    guard: &Guard,
) -> Option<WireFragment> {
    let text = text::watch_notice(info, length(snapshot).units)?;
    let width = text::units(&text);
    let selected = snapshot.clone();
    let current = Arc::clone(guard);
    Some(WireFragment {
        text,
        native: false,
        // A confirmed allowance may expire while pacing. Refuse an obsolete
        // larger payload rather than splitting this single-notice contract.
        guard: Arc::new(move || current() && width <= length(&selected).units),
    })
}

/// Exactly one watched-channel notification. `attempted` distinguishes a
/// refused/stale admission from a request whose outcome must not be replayed.
pub(crate) async fn send_watch_notice(
    cfg: &Config,
    snapshot: AccountSnapshot,
    info: &crate::notify::event::LiveInfo,
    current: Guard,
) -> (SendReport, bool) {
    let captured = cfg.clone();
    let guard: Guard = Arc::new(move || {
        current()
            && mechanical_config_current(&captured)
            && crate::cluster::local_monitoring_allowed(&captured)
    });
    send_watch(snapshot, info, guard).await
}

async fn send_watch(
    snapshot: AccountSnapshot,
    info: &crate::notify::event::LiveInfo,
    guard: Guard,
) -> (SendReport, bool) {
    let fragments = watch_fragment(&snapshot, info, &guard)
        .into_iter()
        .collect();
    let attempted = AtomicBool::new(false);
    let (report, _, _) = send_prepared(
        snapshot,
        fragments,
        Instant::now() + SEND_DEADLINE,
        guard,
        Origin::Mechanical,
        None,
        &attempted,
    )
    .await;
    (report, attempted.load(Ordering::Acquire))
}

pub(crate) fn conversation_wanted() -> bool {
    crate::storage::global()
        .is_ok_and(|store| conversation_wanted_in(&store, crate::notify::bilibili::holder_ready()))
}

fn conversation_wanted_in(store: &crate::storage::Store, holder_ready: bool) -> bool {
    holder_ready && super::policy::load(store).is_ok_and(|(policy, _)| policy.learning_enabled())
}

fn conversation_guard(
    store: Arc<crate::storage::Store>,
    cfg: Arc<Config>,
    snapshot: AccountSnapshot,
    holder: Guard,
) -> Option<Guard> {
    let (policy, revision) = super::policy::load(&store).ok()?;
    if !snapshot.learning_allowed(&policy, &cfg) || !holder() || !snapshot.is_current_in(&store, &cfg) {
        return None;
    }
    Some(Arc::new(move || {
        holder()
            && super::sync::ready(&cfg)
            && snapshot.is_current_in(&store, &cfg)
            && store
                .revision(super::policy::RECORD)
                .ok()
                .flatten()
                .unwrap_or(0)
                == revision
    }))
}

/// One owned task on the application runtime. The active native receiver owns
/// chat when colocated; a QQ-only holder connects directly without the active
/// node's stop flag. No model work runs on the socket reader.
pub(crate) async fn run_conversation_receiver() {
    loop {
        events::tick();
        if conversation_wanted() && !crate::plugins::danmaku::is_danmaku_running() {
            if let (Some(store), Some(cfg), Some(holder)) = (
                crate::storage::global().ok(),
                crate::config::load_config().await.ok(),
                crate::notify::bilibili::holder_guard(),
            ) {
                let cfg = Arc::new(cfg);
                if let Some(snapshot) = account::snapshot_from(&store, &cfg).ok().flatten() {
                    if let Some(current) = conversation_guard(
                        store,
                        Arc::clone(&cfg),
                        snapshot.clone(),
                        holder,
                    ) {
                        let selected = snapshot.clone();
                        let _ = tokio::join!(
                            refresh_length(&selected),
                            crate::plugins::danmaku_client::run_conversation_client(
                                snapshot, cfg, current
                            )
                        );
                    }
                }
            }
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn main_learning_receiver_retires_policy_account_and_holder_without_sending() {
        use crate::notify::config::AssistantMode;
        crate::install_crypto_provider();
        let (temporary, cfg, snapshot, _) = watch_fixture();
        let holder = Arc::new(AtomicBool::new(true));
        let selected = Arc::clone(&holder);
        let permit: Guard = Arc::new(move || selected.load(Ordering::Acquire));
        let capture = || {
            conversation_guard(
                Arc::clone(&temporary.1),
                Arc::new(cfg.clone()),
                snapshot.clone(),
                Arc::clone(&permit),
            )
        };
        assert!(capture().is_none());
        let save = |mode| {
            let (_, revision) = super::super::policy::load(&temporary.1).unwrap();
            super::super::policy::save(
                &temporary.1,
                revision,
                super::super::policy::Policy { mode: Some(mode), ..Default::default() },
                account::WriterGuard::capture(&temporary.1, &cfg).unwrap(),
            ).unwrap();
        };
        save(AssistantMode::Learn);
        let current = capture().unwrap();
        assert!(current());
        let mut pending = cfg.clone();
        pending.cluster.enabled = true;
        assert!(conversation_guard(
            Arc::clone(&temporary.1), Arc::new(pending), snapshot.clone(), Arc::clone(&permit),
        ).is_none());
        save(AssistantMode::Participate);
        assert!(!current());
        assert!(capture().is_none());
        save(AssistantMode::Learn);
        let current = capture().unwrap();
        holder.store(false, Ordering::Release);
        assert!(!current());
        assert!(capture().is_none());
        holder.store(true, Ordering::Release);
        let current = capture().unwrap();
        temporary.1.write("cookies.json", serde_json::json!({"changed":true})).unwrap();
        assert!(!current());
        assert!(capture().is_none());
        let (url, sends, server) = mock_sender(vec![0]).await;
        let snapshot = account::snapshot_from(&temporary.1, &cfg).unwrap().unwrap();
        let result = TEST_REQUEST.scope(
            TestRequest { store: Arc::clone(&temporary.1), cfg, url },
            send_ai(snapshot, "never send from main", Instant::now() + Duration::from_secs(1), Arc::new(|| true), AiOptions::default()),
        ).await;
        assert_eq!(result.failure, Some(DeliveryState::Retired));
        assert!(sends.lock().unwrap().is_empty());
        server.abort();
    }

    #[test]
    fn dedicated_receiver_is_wanted_for_silent_learning_without_chat_permission() {
        let temporary = crate::notify::test_support::TestStore::new("bili-silent-receiver");
        let mut config = crate::test_support::config("silent-receiver", 1);
        config.cluster.enabled = false;
        assert!(!conversation_wanted_in(&temporary.1, true));
        super::super::policy::save(
            &temporary.1,
            0,
            super::super::policy::Policy {
                mode: Some(crate::notify::config::AssistantMode::Learn),
                ..Default::default()
            },
            account::WriterGuard::capture(&temporary.1, &config).unwrap(),
        )
        .unwrap();
        assert!(conversation_wanted_in(&temporary.1, true));
        assert!(!conversation_wanted_in(&temporary.1, false));
        assert!(!super::super::policy::load(&temporary.1)
            .unwrap()
            .0
            .chat_enabled());
    }
    #[test]
    fn allowance_requires_positive_bounded_real_field() {
        for value in [0, 1001] {
            assert_eq!(
                parsed_length(
                    &serde_json::json!({"code":0,"data":{"property":{"danmu":{"length":value}}}})
                ),
                None
            );
        }
        assert_eq!(
            parsed_length(
                &serde_json::json!({"code":0,"data":{"property":{"danmu":{"length":80}}}})
            ),
            Some(80)
        );
        assert_eq!(parsed_length(&serde_json::json!({"code":-101})), None);
        assert_eq!(LengthCapability::default().units, 20);
    }
    #[test]
    fn native_plus_text_reserves_one_of_three_fragments_and_standalone_is_valid() {
        let tmp = crate::notify::test_support::TestStore::new("bili-native-fragments");
        let mut cfg = crate::test_support::config("native-fragments", 1);
        cfg.cluster.enabled = false;
        cfg.bililive.room = 77;
        cfg.bililive.credentials = crate::config::Credentials {
            sessdata: "s".into(),
            bili_jct: "c".into(),
            dede_user_id: "22".into(),
            ..Default::default()
        };
        let mut selected = account::snapshot_from(&tmp.1, &cfg).unwrap().unwrap();
        selected.dedicated = true;
        let guard: Guard = Arc::new(|| true);
        let plain = fragments(&selected, &"中".repeat(60), &AiOptions::default(), &guard);
        assert_eq!(plain.len(), 3);
        assert!(plain.iter().all(|part| !part.native));
        // The real candidate constructor is covered with catalog HTTP tests;
        // this fixture exercises only immutable accepted native wire identity.
        let native =
            crate::notify::stickers::bilibili::Native::test_value("room_youtube_https_abcdef");
        let options = AiOptions {
            native: Some((native, tmp.1.clone())),
            accepted: None,
        };
        let mixed = fragments(&selected, &"中".repeat(60), &options, &guard);
        assert_eq!(mixed.len(), 3);
        assert_eq!(mixed[2].text, "room_youtube_https_abcdef");
        assert!(mixed[2].native);
        assert!(mixed[..2].iter().all(|part| !part.native));
        assert!(!(mixed[2].guard)(), "unvalidated membership cannot send");
        let standalone = fragments(&selected, "", &options, &guard);
        assert_eq!(standalone.len(), 1);
        assert!(standalone[0].native);
    }
    async fn mock_sender(
        codes: Vec<i64>,
    ) -> (
        String,
        Arc<Mutex<Vec<(Instant, String, String)>>>,
        tokio::task::JoinHandle<()>,
    ) {
        mock_sender_bodies(codes.into_iter().map(|code| {
            serde_json::json!({"code":code,"message":"","msg":"","data":{"mode_info":{"extra":"{\"id_str\":\"wire-id\"}"}}}).to_string()
        }).collect()).await
    }

    async fn mock_sender_bodies(
        bodies: Vec<String>,
    ) -> (
        String,
        Arc<Mutex<Vec<(Instant, String, String)>>>,
        tokio::task::JoinHandle<()>,
    ) {
        use axum::{extract::State, http::HeaderMap, routing::post, Router};
        type StateType = (
            Arc<Mutex<VecDeque<String>>>,
            Arc<Mutex<Vec<(Instant, String, String)>>>,
        );
        async fn handle(
            State((bodies, seen)): State<StateType>,
            headers: HeaderMap,
            body: String,
        ) -> String {
            seen.lock().unwrap().push((
                Instant::now(),
                headers["cookie"].to_str().unwrap().to_owned(),
                body,
            ));
            bodies
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| "{\"code\":0}".into())
        }
        let seen = Arc::new(Mutex::new(Vec::new()));
        let state = (Arc::new(Mutex::new(VecDeque::from(bodies))), seen.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/send", listener.local_addr().unwrap());
        let app = Router::new().route("/send", post(handle)).with_state(state);
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (url, seen, task)
    }

    fn watch_fixture() -> (
        crate::notify::test_support::TestStore,
        Config,
        AccountSnapshot,
        crate::notify::event::LiveInfo,
    ) {
        use std::sync::atomic::AtomicU64;
        static NEXT_UID: AtomicU64 = AtomicU64::new(90_000);
        let tmp = crate::notify::test_support::TestStore::new("bili-watch-send");
        let mut cfg = crate::test_support::config("watch-send", 1);
        cfg.cluster.enabled = false;
        cfg.bililive.room = 77;
        cfg.bililive.credentials = crate::config::Credentials {
            sessdata: "watch-session".into(),
            bili_jct: "watch-csrf".into(),
            dede_user_id: NEXT_UID.fetch_add(1, Ordering::Relaxed).to_string(),
            ..Default::default()
        };
        let snapshot = account::snapshot_from(&tmp.1, &cfg).unwrap().unwrap();
        let info = crate::notify::event::LiveInfo {
            platforms: vec!["YouTube".into()],
            name: "A".into(),
            title: Some("YouTube Twitch https://example.invalid/a APEX 新赛季".into()),
            ..Default::default()
        };
        (tmp, cfg, snapshot, info)
    }

    #[tokio::test]
    async fn watch_dispatch_posts_one_normalized_truncated_text_with_captured_credentials() {
        crate::install_crypto_provider();
        let (url, seen, server) = mock_sender(vec![0]).await;
        let (tmp, cfg, snapshot, info) = watch_fixture();
        let request = TestRequest {
            store: tmp.1.clone(),
            cfg,
            url,
        };
        let (report, attempted) = TEST_REQUEST
            .scope(request, send_watch(snapshot, &info, Arc::new(|| true)))
            .await;
        assert!(attempted);
        assert_eq!(report.failure, None);
        assert_eq!(report.accepted.len(), 1);
        assert_eq!(report.accepted[0].text, "YT A 开播：YT TW A…");
        assert_eq!(report.accepted[0].message_id.as_deref(), Some("wire-id"));
        let rows = seen.lock().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].1.contains("SESSDATA=watch-session"));
        let form: std::collections::BTreeMap<String, String> =
            serde_urlencoded::from_str(&rows[0].2).unwrap();
        assert_eq!(form["roomid"], "77");
        assert_eq!(form["csrf"], "watch-csrf");
        assert_eq!(form["msg"], "YT A 开播：YT TW A…");
        assert!(!form.contains_key("dm_type"));
        assert_eq!(text::units(&form["msg"]), 20);
        server.abort();
    }

    #[tokio::test]
    async fn watch_rate_retries_once_and_retired_retry_still_records_first_admission() {
        crate::install_crypto_provider();
        for (codes, retire, failure, count) in [
            (vec![10031, 0], false, None, 2),
            (vec![10030, 10031], false, Some(DeliveryState::Rejected), 2),
            (vec![10031, 0], true, Some(DeliveryState::Retired), 1),
        ] {
            let (url, seen, server) = mock_sender(codes).await;
            let (tmp, cfg, snapshot, info) = watch_fixture();
            let admitted = seen.clone();
            let guard: Guard = Arc::new(move || !retire || admitted.lock().unwrap().is_empty());
            let request = TestRequest {
                store: tmp.1.clone(),
                cfg,
                url,
            };
            let (report, attempted) = TEST_REQUEST
                .scope(request, send_watch(snapshot, &info, guard))
                .await;
            assert!(attempted);
            assert_eq!(report.failure, failure);
            assert_eq!(report.accepted.len(), usize::from(failure.is_none()));
            let rows = seen.lock().unwrap();
            assert_eq!(rows.len(), count);
            if count == 2 {
                assert!(rows[1].0.duration_since(rows[0].0) >= Duration::from_millis(1900));
                assert_eq!(
                    rows[0].2.split("&rnd=").next(),
                    rows[1].2.split("&rnd=").next()
                );
            }
            server.abort();
        }
    }

    #[tokio::test]
    async fn watch_changes_during_pacing_retire_before_any_http_admission() {
        crate::install_crypto_provider();
        for change in ["list_or_role", "account", "allowance"] {
            let (url, seen, server) = mock_sender(vec![0]).await;
            let (tmp, cfg, snapshot, mut info) = watch_fixture();
            let current = Arc::new(AtomicBool::new(true));
            let capture = current.clone();
            let guard: Guard = Arc::new(move || capture.load(Ordering::Acquire));
            if change == "allowance" {
                info.title = Some("标题".repeat(20));
                *CAPABILITY.lock().unwrap() = Some(Capability {
                    key: Key::of(&snapshot),
                    value: LengthCapability {
                        units: 80,
                        confirmed: true,
                    },
                    at: Instant::now(),
                });
            }
            *pace(snapshot.uid).lock().await = Instant::now() + Duration::from_millis(80);
            let request = TestRequest {
                store: tmp.1.clone(),
                cfg,
                url,
            };
            let sending = TEST_REQUEST.scope(request, send_watch(snapshot, &info, guard));
            let retire = async {
                tokio::time::sleep(Duration::from_millis(10)).await;
                match change {
                    "account" => {
                        tmp.1.write("cookies.json", serde_json::json!({})).unwrap();
                    }
                    "allowance" => {
                        *CAPABILITY.lock().unwrap() = None;
                    }
                    _ => current.store(false, Ordering::Release),
                }
            };
            let ((report, attempted), ()) = tokio::join!(sending, retire);
            assert!(!attempted, "{change}");
            assert_eq!(report.failure, Some(DeliveryState::Retired), "{change}");
            assert!(report.accepted.is_empty());
            assert!(seen.lock().unwrap().is_empty(), "{change}");
            server.abort();
        }
    }

    #[tokio::test]
    async fn watch_unknown_http_outcome_is_attempted_and_never_replayed() {
        crate::install_crypto_provider();
        let (url, seen, server) = mock_sender_bodies(vec!["{incomplete".into()]).await;
        let (tmp, cfg, snapshot, info) = watch_fixture();
        let request = TestRequest {
            store: tmp.1.clone(),
            cfg,
            url,
        };
        let (report, attempted) = TEST_REQUEST
            .scope(request, send_watch(snapshot, &info, Arc::new(|| true)))
            .await;
        assert!(attempted);
        assert_eq!(report.failure, Some(DeliveryState::Unconfirmed));
        assert!(report.accepted.is_empty());
        assert_eq!(seen.lock().unwrap().len(), 1);
        server.abort();
    }

    #[tokio::test]
    async fn mock_http_rate_collision_retries_once_and_preserves_explicit_identity() {
        crate::install_crypto_provider();
        let (url, seen, server) = mock_sender(vec![10031, 0]).await;
        let credentials = crate::config::Credentials {
            sessdata: "bot-session".into(),
            bili_jct: "bot-csrf".into(),
            dede_user_id: "22".into(),
            ..Default::default()
        };
        let client = bilibili::danmaku_http_client().unwrap();
        let pace = Arc::new(AsyncMutex::new(Instant::now()));
        let guard: Guard = Arc::new(|| true);
        let deadline = Instant::now() + Duration::from_secs(10);
        let response = bilibili::send_with_one_retry(
            || {
                paced_attempt(&pace, deadline, &guard, || {
                    bilibili::send_danmaku_at(&client, &url, &credentials, 77, "YT 开播")
                })
            },
            CADENCE,
        )
        .await
        .unwrap();
        assert_eq!(events::response_id(&response).as_deref(), Some("wire-id"));
        let rows = seen.lock().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows[1].0.duration_since(rows[0].0) >= Duration::from_millis(1900));
        assert!(rows
            .iter()
            .all(|row| row.1.contains("SESSDATA=bot-session")));
        let fields: std::collections::BTreeMap<String, String> =
            serde_urlencoded::from_str(&rows[0].2).unwrap();
        assert_eq!(fields["roomid"], "77");
        assert_eq!(fields["csrf"], "bot-csrf");
        assert_eq!(fields["msg"], "YT 开播");
        server.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn revoked_guard_after_wait_admits_no_second_attempt() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let live = Arc::new(AtomicBool::new(true));
        let copies = live.clone();
        let guard: Guard = Arc::new(move || copies.load(Ordering::Acquire));
        let calls = Arc::new(AtomicUsize::new(0));
        let pace = Arc::new(AsyncMutex::new(Instant::now()));
        let deadline = Instant::now() + Duration::from_secs(10);
        let result = bilibili::send_with_one_retry(
            || {
                paced_attempt(&pace, deadline, &guard, || async {
                    calls.fetch_add(1, Ordering::Relaxed);
                    live.store(false, Ordering::Release);
                    Err(Box::new(bilibili::DanmakuRejected {
                        code: 10030,
                        message: String::new(),
                    }) as DanmakuError)
                })
            },
            CADENCE,
        )
        .await;
        assert!(result.is_err());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn local_senders_share_cadence_and_deadline_never_grows() {
        let pace = Arc::new(AsyncMutex::new(Instant::now()));
        let guard: Guard = Arc::new(|| true);
        let deadline = Instant::now() + Duration::from_secs(3);
        let start = Instant::now();
        let first = paced_attempt(&pace, deadline, &guard, || async {
            Ok(serde_json::json!({"code":0}))
        });
        let second = paced_attempt(&pace, deadline, &guard, || async {
            Ok(serde_json::json!({"code":0}))
        });
        let (one, two) = tokio::join!(first, second);
        assert!(one.is_ok() && two.is_ok());
        assert_eq!(start.elapsed(), CADENCE);
        let late = paced_attempt(&pace, deadline, &guard, || async {
            panic!("expired send admitted")
        })
        .await;
        assert!(late.is_err());
        assert_eq!(start.elapsed(), Duration::from_secs(3));
    }
    #[tokio::test]
    async fn two_independent_node_paces_collide_and_second_rejection_is_final() {
        use axum::{extract::State, routing::post, Json, Router};
        type Seen = Arc<Mutex<std::collections::BTreeMap<String, Vec<Instant>>>>;
        async fn handle(State(seen): State<Seen>, body: String) -> Json<Value> {
            let form: std::collections::BTreeMap<String, String> =
                serde_urlencoded::from_str(&body).unwrap();
            let mut seen = seen.lock().unwrap();
            seen.entry(form["msg"].clone())
                .or_default()
                .push(Instant::now());
            Json(
                serde_json::json!({"code":if form["msg"]=="mechanical" {0}else{10031},"message":""}),
            )
        }
        crate::install_crypto_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/send", listener.local_addr().unwrap());
        let seen: Seen = Arc::new(Mutex::new(Default::default()));
        let app = Router::new()
            .route("/send", post(handle))
            .with_state(seen.clone());
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let client = bilibili::danmaku_http_client().unwrap();
        let credentials = crate::config::Credentials::default();
        let active_pace = Arc::new(AsyncMutex::new(Instant::now()));
        let qq_pace = Arc::new(AsyncMutex::new(Instant::now()));
        let guard: Guard = Arc::new(|| true);
        let deadline = Instant::now() + Duration::from_secs(10);
        let mechanical = bilibili::send_with_one_retry(
            || {
                paced_attempt(&active_pace, deadline, &guard, || {
                    bilibili::send_danmaku_at(&client, &url, &credentials, 1, "mechanical")
                })
            },
            CADENCE,
        );
        let ai = bilibili::send_with_one_retry(
            || {
                paced_attempt(&qq_pace, deadline, &guard, || {
                    bilibili::send_danmaku_at(&client, &url, &credentials, 1, "ai")
                })
            },
            CADENCE,
        );
        let (mechanical, ai) = tokio::join!(mechanical, ai);
        assert!(mechanical.is_ok());
        assert_eq!(
            bilibili::danmaku_rejection_code(ai.unwrap_err().as_ref()),
            Some(10031)
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen["mechanical"].len(), 1);
        assert_eq!(seen["ai"].len(), 2);
        assert!(seen["ai"][1].duration_since(seen["ai"][0]) >= Duration::from_millis(1900));
        server.abort();
    }
}
