//! Small local sender: bounded admission, account-specific pacing and one retry.
//! Nodes do not reserve slots remotely; definite rate rejections reuse Bili retry.
use super::{
    account::{self, AccountSnapshot},
    events::{self, Accepted, Origin},
    text,
};
use crate::config::Config;
use crate::plugins::bilibili::{self, DanmakuError};
use bilibili::delivery::{DeliveryBasis, DeliveryCause, DeliveryDiagnostic};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::Duration,
};
use tokio::{
    sync::{Mutex as AsyncMutex, Semaphore},
    time::Instant,
};

mod receipt;
use receipt::SendReceipt;

#[cfg(test)]
mod delivery_tests;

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
struct CapabilityCache {
    entry: Mutex<Option<Capability>>,
    fetch: Semaphore,
}
impl Default for CapabilityCache {
    fn default() -> Self {
        Self {
            entry: Mutex::new(None),
            fetch: Semaphore::new(1),
        }
    }
}
static CAPABILITY: LazyLock<Arc<CapabilityCache>> =
    LazyLock::new(|| Arc::new(CapabilityCache::default()));

fn capability_cache() -> Arc<CapabilityCache> {
    #[cfg(test)]
    if let Ok(cache) = TEST_CAPABILITY.try_with(|fixture| Arc::clone(&fixture.cache)) {
        return cache;
    }
    Arc::clone(&CAPABILITY)
}

pub(crate) fn length(snapshot: &AccountSnapshot) -> LengthCapability {
    #[cfg(test)]
    if let Ok(length) = TEST_LENGTH.try_with(|length| *length) {
        return length;
    }
    capability_cache()
        .entry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|entry| entry.key == Key::of(snapshot))
        .map(|entry| entry.value)
        .unwrap_or_default()
}

fn parsed_length(value: &Value) -> Option<usize> {
    if value["code"].as_i64() != Some(0) {
        return None;
    }
    let n = value.pointer("/data/property/danmu/length")?.as_u64()?;
    (40..=1000).contains(&n).then_some(n as usize)
}

/// Read-only discovery, fenced against delayed responses from a previous binding.
pub(crate) async fn refresh_length(snapshot: &AccountSnapshot) -> LengthCapability {
    #[cfg(test)]
    if let Ok(value) = TEST_LENGTH.try_with(|value| *value) {
        return value;
    }
    #[cfg(test)]
    if TEST_REQUEST.try_with(|_| ()).is_ok() && TEST_CAPABILITY.try_with(|_| ()).is_err() {
        return length(snapshot);
    }
    let cache = capability_cache();
    let cached = || {
        let entry = cache.entry.lock().unwrap_or_else(|e| e.into_inner());
        entry
            .as_ref()
            .filter(|entry| entry.key == Key::of(snapshot))
            .filter(|entry| {
                let ttl = if entry.value.confirmed {
                    CAPABILITY_TTL
                } else {
                    Duration::from_secs(30)
                };
                entry.at.elapsed() < ttl
            })
            .map(|entry| entry.value)
    };
    if let Some(value) = cached() {
        return value;
    }
    let Ok(_permit) = cache.fetch.acquire().await else {
        return length(snapshot);
    };
    if let Some(value) = cached() {
        return value;
    }
    let result: Result<Value, DanmakuError> = async {
        let endpoint = "https://api.live.bilibili.com/xlive/web-room/v1/index/getInfoByUser";
        #[cfg(test)]
        let endpoint = TEST_CAPABILITY
            .try_with(|fixture| fixture.url.clone())
            .unwrap_or_else(|_| endpoint.to_owned());
        #[cfg(test)]
        let endpoint = endpoint.as_str();
        let mut url = reqwest::Url::parse(endpoint)?;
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
    let current = attempt_account_current(snapshot).await;
    if current {
        let mut entry = cache.entry.lock().unwrap_or_else(|e| e.into_inner());
        if value.confirmed
            || entry
                .as_ref()
                .is_none_or(|entry| entry.key != Key::of(snapshot))
        {
            *entry = Some(Capability {
                key: Key::of(snapshot),
                value,
                at: Instant::now(),
            });
        } else if let Some(entry) = entry.as_mut() {
            entry.at = if entry.value.confirmed {
                Instant::now() - CAPABILITY_TTL + Duration::from_secs(30)
            } else {
                Instant::now()
            };
        }
    }
    length(snapshot)
}

async fn prepare_length(snapshot: &AccountSnapshot, deadline: Instant, guard: &Guard) {
    if guard() && Instant::now() < deadline {
        let _ = tokio::time::timeout_at(deadline, refresh_length(snapshot)).await;
    }
}

fn remember_lower_length(snapshot: &AccountSnapshot, rejected: usize, text: &str) -> Option<usize> {
    let cache = capability_cache();
    let mut entry = cache
        .entry
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if entry
        .as_ref()
        .is_some_and(|entry| entry.key != Key::of(snapshot))
    {
        return None;
    }
    let lower = [80, 60, 40]
        .into_iter()
        .find(|limit| *limit < rejected && text::units(text) > *limit)?;
    let lower = entry
        .as_ref()
        .map_or(lower, |entry| lower.min(entry.value.units));
    *entry = Some(Capability {
        key: Key::of(snapshot),
        value: LengthCapability {
            units: lower,
            confirmed: false,
        },
        at: Instant::now(),
    });
    Some(lower)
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

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DeliveryState {
    ApiAccepted,
    RoomObserved,
    Rejected,
    Unconfirmed,
    Retired,
    Busy,
}

impl DeliveryState {
    fn as_str(self) -> &'static str {
        match self {
            Self::ApiAccepted => "api_accepted",
            Self::RoomObserved => "room_observed",
            Self::Rejected => "rejected",
            Self::Unconfirmed => "unconfirmed",
            Self::Retired => "retired",
            Self::Busy => "busy",
        }
    }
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
    pub diagnostic: Option<DeliveryDiagnostic>,
    pub http_attempts: u8,
    pub observed: u8,
    pub cancelled: bool,
}
#[derive(Clone, Serialize)]
struct LastSend {
    at: u64,
    origin: Origin,
    state: DeliveryState,
    accepted: usize,
    accepted_units: usize,
    http_attempts: u8,
    observed: u8,
    diagnostic: Option<DeliveryDiagnostic>,
    cancelled: bool,
    room_id: u64,
    #[serde(skip)]
    binding: Key,
    #[serde(skip)]
    sequence: u64,
    #[serde(skip)]
    ids: Vec<String>,
}
type SendStatus = Arc<Mutex<Option<LastSend>>>;
static LAST_SEND: LazyLock<SendStatus> = LazyLock::new(|| Arc::new(Mutex::new(None)));

#[cfg(test)]
tokio::task_local! {
    static TEST_STATUS: SendStatus;
    static TEST_LENGTH: LengthCapability;
    static TEST_ADMISSION: Arc<Semaphore>;
    static TEST_CAPABILITY: TestCapability;
}

#[cfg(test)]
struct TestCapability {
    cache: Arc<CapabilityCache>,
    url: String,
}

fn last_send() -> SendStatus {
    #[cfg(test)]
    if let Ok(status) = TEST_STATUS.try_with(Arc::clone) {
        return status;
    }
    Arc::clone(&LAST_SEND)
}

#[cfg(test)]
pub(crate) async fn with_test_status<F: std::future::Future>(future: F) -> F::Output {
    TEST_ADMISSION
        .scope(
            Arc::new(Semaphore::new(8)),
            TEST_STATUS.scope(Arc::default(), future),
        )
        .await
}

pub(crate) fn status(snapshot: Option<&AccountSnapshot>, room: u64, node: &str) -> Value {
    let mut last = last_send()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    if let Some(value) = last.as_mut() {
        if value.state == DeliveryState::ApiAccepted
            && crate::storage::now().saturating_sub(value.at) > 90
        {
            value.state = DeliveryState::Unconfirmed;
            value.diagnostic = Some(DeliveryDiagnostic::new(
                DeliveryCause::EchoUnconfirmed,
                DeliveryBasis::EchoObservation,
            ));
        }
    }
    let binding = last.as_ref().map(|last| {
        if last.room_id != room {
            "previous_room"
        } else if let Some(snapshot) = snapshot {
            if last.binding == Key::of(snapshot) {
                "current"
            } else {
                "previous_account"
            }
        } else {
            "unavailable"
        }
    });
    let mut value = serde_json::json!({"node_id":node,"last_send":last,"cadence_seconds":2,"max_fragments":text::MAX_FRAGMENTS});
    if let Some(binding) = binding {
        value["last_send"]["current_binding"] = binding.into();
    }
    value
}

pub(crate) fn note_observed(room: u64, uid: u64, id: &str) {
    let status = last_send();
    let mut last = status.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(last) = last.as_mut() {
        if last.binding.room == room
            && last.binding.uid == uid
            && last.ids.iter().any(|key| key == id)
        {
            last.observed = last
                .ids
                .iter()
                .filter(|key| events::was_observed(room, uid, key))
                .count() as u8;
            if usize::from(last.observed) == last.accepted
                && last.state == DeliveryState::ApiAccepted
            {
                last.state = DeliveryState::RoomObserved;
            }
        }
    }
}

fn note(status: &SendStatus, key: &Key, origin: Origin, sequence: u64, report: &mut SendReport) {
    let mut last = status.lock().unwrap_or_else(|error| error.into_inner());
    let mut ids = report
        .accepted
        .iter()
        .filter_map(|fragment| fragment.message_id.clone())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    ids.dedup();
    report.observed = ids
        .iter()
        .filter(|id| events::was_observed(key.room, key.uid, id))
        .count() as u8;
    let value = LastSend {
        at: crate::storage::now(),
        origin,
        state: report.failure.unwrap_or_else(|| {
            if !report.accepted.is_empty() && usize::from(report.observed) == report.accepted.len()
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
        http_attempts: report.http_attempts,
        observed: report.observed,
        diagnostic: report.diagnostic,
        cancelled: report.cancelled,
        room_id: key.room,
        binding: key.clone(),
        sequence,
        ids,
    };
    if last
        .as_ref()
        .is_none_or(|previous| previous.sequence < sequence)
    {
        *last = Some(value);
    }
}

fn retired() -> DanmakuError {
    Box::new(DeliveryDiagnostic::new(
        DeliveryCause::ContextChanged,
        DeliveryBasis::LocalGuard,
    ))
}

fn expired() -> DanmakuError {
    Box::new(DeliveryDiagnostic::new(
        DeliveryCause::DeadlineExpired,
        DeliveryBasis::LocalGuard,
    ))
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
        .map_err(|_| expired())?;
    if *next > Instant::now() {
        tokio::time::timeout_at(deadline, tokio::time::sleep_until(*next))
            .await
            .map_err(|_| expired())?;
    }
    if Instant::now() >= deadline {
        return Err(expired());
    }
    if !guard() {
        return Err(retired());
    }
    *next = Instant::now() + CADENCE;
    drop(next);
    tokio::time::timeout_at(deadline, operation())
        .await
        .map_err(|_| -> DanmakuError {
            Box::new(DeliveryDiagnostic::new(
                DeliveryCause::Timeout,
                DeliveryBasis::Transport,
            ))
        })?
}

async fn attempt(
    snapshot: &AccountSnapshot,
    fragment: &WireFragment,
    deadline: Instant,
    pace: &Pace,
    attempted: &AtomicBool,
    receipt: &SendReceipt,
) -> Result<Value, DanmakuError> {
    let WireFragment {
        text,
        native,
        guard,
        ..
    } = fragment;
    paced_attempt(pace, deadline, guard, || async {
        if !attempt_account_current(snapshot).await || !guard() {
            return Err(retired());
        }
        let room = i32::try_from(snapshot.room_id).map_err(|_| retired())?;
        let client = bilibili::danmaku_http_client()
            .map_err(|error| DeliveryDiagnostic::transport(&error))?;
        if *native && (text.is_empty() || text.len() > 256 || text.chars().any(char::is_control)) {
            return Err(Box::new(DeliveryDiagnostic::new(
                DeliveryCause::LocalPayload,
                DeliveryBasis::LocalValidation,
            )) as DanmakuError);
        }
        receipt.dispatch(attempted);
        #[cfg(test)]
        if let Ok(request) = TEST_REQUEST.try_with(Clone::clone) {
            return if *native {
                bilibili::send_emoticon_at(&client, &request.url, &snapshot.credentials, room, text)
                    .await
            } else {
                bilibili::send_danmaku_at(&client, &request.url, &snapshot.credentials, room, text)
                    .await
            };
        }
        if *native {
            bilibili::send_emoticon_at(
                &client,
                "https://api.live.bilibili.com/msg/send",
                &snapshot.credentials,
                room,
                text,
            )
            .await
        } else {
            bilibili::send_danmaku_at(
                &client,
                "https://api.live.bilibili.com/msg/send",
                &snapshot.credentials,
                room,
                text,
            )
            .await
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
    length_limit: Option<usize>,
}

fn fragments(
    snapshot: &AccountSnapshot,
    text: &str,
    options: &AiOptions,
    guard: &Guard,
) -> Vec<WireFragment> {
    let limit = length(snapshot).units;
    let mut parts = text::render(text, limit);
    if options.native.is_some() {
        parts.truncate(text::MAX_FRAGMENTS - 1);
    }
    let mut result: Vec<_> = parts
        .into_iter()
        .map(|text| WireFragment {
            text,
            native: false,
            guard: Arc::clone(guard),
            length_limit: Some(limit),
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
            length_limit: None,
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
    if text.len() > 16 * 1024 {
        let receipt = SendReceipt::new(&snapshot, origin);
        let error = receipt.reject_local(DeliveryCause::LocalPayload);
        return (receipt.finish(), None, Some(error));
    }
    prepare_length(&snapshot, deadline, &guard).await;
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
    let receipt = SendReceipt::new(&snapshot, origin);
    #[cfg(test)]
    let scoped_admission = TEST_ADMISSION.try_with(Arc::clone).ok();
    #[cfg(test)]
    let admission = scoped_admission.as_deref().unwrap_or(&ADMISSION);
    #[cfg(not(test))]
    let admission = &ADMISSION;
    let Ok(_admission) = admission.try_acquire() else {
        let error = receipt.reject_local(DeliveryCause::Busy);
        return (receipt.finish(), None, Some(error));
    };
    if fragments.is_empty() {
        let error = receipt.reject_local(DeliveryCause::LocalPayload);
        return (receipt.finish(), None, Some(error));
    }
    let pace = pace(snapshot.uid);
    let mut last = None;
    let mut pending = VecDeque::from(fragments);
    let mut accepted_count = 0;
    while let Some(fragment) = pending.pop_front() {
        if !(fragment.guard)() || Instant::now() >= deadline {
            let cause = if Instant::now() >= deadline {
                DeliveryCause::DeadlineExpired
            } else {
                DeliveryCause::ContextChanged
            };
            let error = receipt.reject_local(cause);
            return (receipt.finish(), last, Some(error));
        }
        receipt.begin(&fragment.text);
        let result = bilibili::send_with_one_retry(
            || async {
                let result =
                    attempt(&snapshot, &fragment, deadline, &pace, attempted, &receipt).await;
                receipt.settle(&result);
                result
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
                receipt.accepted(Fragment {
                    text: fragment.text.clone(),
                    message_id: id.clone(),
                });
                receipt.finish_fragment(id.as_ref().map(|id| Accepted {
                    room_id: snapshot.room_id,
                    uid: snapshot.uid,
                    generation: snapshot.generation,
                    credential_revision: snapshot.credential_revision,
                    message_id: id.clone(),
                    text: fragment.text.clone(),
                    at: crate::storage::now(),
                    origin,
                }));
                last = Some(value);
                accepted_count += 1;
            }
            Err(error) => {
                receipt.finish_fragment(None);
                let code = bilibili::danmaku_rejection_code(error.as_ref());
                if code == Some(1003212)
                    && !fragment.native
                    && guard()
                    && attempt_account_current(&snapshot).await
                {
                    if let Some(lower) = fragment
                        .length_limit
                        .and_then(|limit| remember_lower_length(&snapshot, limit, &fragment.text))
                    {
                        let mut unsent = fragment.text.clone();
                        while pending
                            .front()
                            .is_some_and(|part| part.length_limit.is_some() && !part.native)
                        {
                            if let Some(part) = pending.pop_front() {
                                unsent.push_str(&part.text);
                            }
                        }
                        let remaining =
                            text::MAX_FRAGMENTS.saturating_sub(accepted_count + pending.len());
                        let replacements = text::render(&unsent, lower)
                            .into_iter()
                            .take(remaining)
                            .map(|text| WireFragment {
                                text,
                                native: false,
                                guard: Arc::clone(&fragment.guard),
                                length_limit: Some(lower),
                            })
                            .collect::<Vec<_>>();
                        if !replacements.is_empty() {
                            for replacement in replacements.into_iter().rev() {
                                pending.push_front(replacement);
                            }
                            continue;
                        }
                    }
                }
                let report = receipt.finish();
                if code == Some(-101) {
                    let _ = account::mark_invalid(&snapshot).await;
                }
                return (report, last, Some(error));
            }
        }
    }
    (receipt.finish(), last, None)
}

pub(crate) async fn send_ai(
    snapshot: AccountSnapshot,
    text: &str,
    deadline: Instant,
    guard: Guard,
    options: AiOptions,
) -> SendReport {
    if !snapshot.dedicated {
        let receipt = SendReceipt::new(&snapshot, Origin::Ai);
        let _ = receipt.reject_local(DeliveryCause::ContextChanged);
        return receipt.finish();
    }
    send(snapshot, text, deadline, guard, Origin::Ai, options)
        .await
        .0
}

pub(crate) async fn send_mechanical(cfg: &Config, text: &str) -> Result<Value, DanmakuError> {
    send_mechanical_guarded(cfg, text, Arc::new(|| true)).await
}

fn mechanical_config() -> Result<Config, DanmakuError> {
    #[cfg(test)]
    if let Ok(request) = TEST_REQUEST.try_with(Clone::clone) {
        let mut cfg: Config = serde_json::from_value(
            request
                .store
                .read("config.json")?
                .ok_or("弹幕配置不可用")?
                .value,
        )?;
        cfg.bililive.credentials = request.cfg.bililive.credentials;
        return Ok(cfg);
    }
    crate::config::load_config_snapshot().map_err(|error| error.to_string().into())
}

fn mechanical_identity_matches(captured: &Config, current: &Config) -> bool {
    captured.bililive.room == current.bililive.room
        && captured.bililive.credentials.dede_user_id == current.bililive.credentials.dede_user_id
        && captured.cluster.node_id == current.cluster.node_id
        && captured.cluster.enabled == current.cluster.enabled
}

pub(crate) async fn send_mechanical_guarded(
    cfg: &Config,
    text: &str,
    current: Guard,
) -> Result<Value, DanmakuError> {
    let (_, value, error) = mechanical_send(cfg, MechanicalMessage::Text(text), current).await?;
    if let Some(error) = error {
        return Err(error);
    }
    value.ok_or_else(|| "弹幕没有可发送的文字".into())
}

pub(crate) async fn send_mechanical_report(
    cfg: &Config,
    text: &str,
) -> Result<SendReport, DanmakuError> {
    mechanical_send(cfg, MechanicalMessage::Text(text), Arc::new(|| true))
        .await
        .map(|(report, _, _)| report)
}

pub(crate) async fn send_public_status_guarded(
    cfg: &Config,
    current: Guard,
) -> Result<Value, DanmakuError> {
    let (_, value, error) = mechanical_send(cfg, MechanicalMessage::PublicStatus, current).await?;
    if let Some(error) = error {
        return Err(error);
    }
    value.ok_or_else(|| "状态页地址无法在弹幕长度内完整发送".into())
}

enum MechanicalMessage<'text> {
    Text(&'text str),
    PublicStatus,
}

async fn mechanical_send(
    cfg: &Config,
    message: MechanicalMessage<'_>,
    current: Guard,
) -> Result<(SendReport, Option<Value>, Option<DanmakuError>), DanmakuError> {
    let captured = mechanical_config()?;
    let public_status = matches!(message, MechanicalMessage::PublicStatus);
    if !current()
        || !mechanical_identity_matches(cfg, &captured)
        || public_status
            && cfg.cluster.public_status.danmaku_advert()
                != captured.cluster.public_status.danmaku_advert()
    {
        let error = retired();
        tracing::warn!("通知与指令弹幕未发送：{error}");
        return Err(error);
    }
    #[cfg(test)]
    let store = TEST_REQUEST
        .try_with(|request| Arc::clone(&request.store))
        .or_else(|_| crate::storage::global())?;
    #[cfg(not(test))]
    let store = crate::storage::global()?;
    let snapshot = account::snapshot_from(&store, &captured)?.ok_or("弹幕账号尚未就绪")?;
    let epoch = crate::cluster::execution_epoch();
    let deadline = Instant::now() + SEND_DEADLINE;
    prepare_length(&snapshot, deadline, &current).await;
    let selected = snapshot.clone();
    let advert = public_status
        .then(|| text::status_advert(&captured.cluster.public_status, length(&snapshot).units))
        .flatten();
    let captured_advert = advert.clone();
    let guard: Guard = Arc::new(move || {
        current()
            && crate::cluster::execution_epoch() == epoch
            && mechanical_config().is_ok_and(|cfg| {
                mechanical_identity_matches(&captured, &cfg)
                    && selected.is_current_in(&store, &cfg)
                    && crate::cluster::local_monitoring_allowed(&cfg)
                    && (!public_status
                        || text::status_advert(&cfg.cluster.public_status, length(&selected).units)
                            == captured_advert)
            })
    });
    Ok(match message {
        MechanicalMessage::Text(text) => {
            send(
                snapshot,
                text,
                deadline,
                guard,
                Origin::Mechanical,
                AiOptions::default(),
            )
            .await
        }
        MechanicalMessage::PublicStatus => {
            let fragments = advert
                .into_iter()
                .map(|text| WireFragment {
                    text,
                    native: false,
                    guard: Arc::clone(&guard),
                    length_limit: None,
                })
                .collect();
            send_prepared(
                snapshot,
                fragments,
                deadline,
                guard,
                Origin::Mechanical,
                None,
                &AtomicBool::new(false),
            )
            .await
        }
    })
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
        length_limit: None,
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
    let deadline = Instant::now() + SEND_DEADLINE;
    prepare_length(&snapshot, deadline, &guard).await;
    let fragments = watch_fragment(&snapshot, info, &guard)
        .into_iter()
        .collect();
    let attempted = AtomicBool::new(false);
    let (report, _, _) = send_prepared(
        snapshot,
        fragments,
        deadline,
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
    if !snapshot.learning_allowed(&policy, &cfg)
        || !holder()
        || !snapshot.is_current_in(&store, &cfg)
    {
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
                    if let Some(current) =
                        conversation_guard(store, Arc::clone(&cfg), snapshot.clone(), holder)
                    {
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
                super::super::policy::Policy {
                    mode: Some(mode),
                    ..Default::default()
                },
                account::WriterGuard::capture(&temporary.1, &cfg).unwrap(),
            )
            .unwrap();
        };
        save(AssistantMode::Learn);
        let current = capture().unwrap();
        assert!(current());
        let mut pending = cfg.clone();
        pending.cluster.enabled = true;
        assert!(conversation_guard(
            Arc::clone(&temporary.1),
            Arc::new(pending),
            snapshot.clone(),
            Arc::clone(&permit),
        )
        .is_none());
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
        temporary
            .1
            .write("cookies.json", serde_json::json!({"changed":true}))
            .unwrap();
        assert!(!current());
        assert!(capture().is_none());
        let (url, sends, server) = mock_sender(vec![0]).await;
        let snapshot = account::snapshot_from(&temporary.1, &cfg).unwrap().unwrap();
        let result = TEST_REQUEST
            .scope(
                TestRequest {
                    store: Arc::clone(&temporary.1),
                    cfg,
                    url,
                },
                send_ai(
                    snapshot,
                    "never send from main",
                    Instant::now() + Duration::from_secs(1),
                    Arc::new(|| true),
                    AiOptions::default(),
                ),
            )
            .await;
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
        for value in [0, 20, 39, 1001] {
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
        assert_eq!(LengthCapability::default().units, 80);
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
        let plain = fragments(&selected, &"中".repeat(120), &AiOptions::default(), &guard);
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
        let mixed = fragments(&selected, &"中".repeat(120), &options, &guard);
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

    pub(super) async fn mock_sender_bodies(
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

    pub(super) fn watch_fixture() -> (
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
        assert_eq!(report.accepted[0].text, "A(YT)开播：YT TW APEX 新赛季");
        assert_eq!(report.accepted[0].message_id.as_deref(), Some("wire-id"));
        let rows = seen.lock().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].1.contains("SESSDATA=watch-session"));
        let form: std::collections::BTreeMap<String, String> =
            serde_urlencoded::from_str(&rows[0].2).unwrap();
        assert_eq!(form["roomid"], "77");
        assert_eq!(form["csrf"], "watch-csrf");
        assert_eq!(form["msg"], "A(YT)开播：YT TW APEX 新赛季");
        assert!(!form.contains_key("dm_type"));
        assert!(text::units(&form["msg"]) <= text::UNKNOWN_LENGTH);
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
            let cache = Arc::new(CapabilityCache::default());
            if change == "allowance" {
                info.title = Some("标题".repeat(20));
                *cache.entry.lock().unwrap() = Some(Capability {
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
            let fixture = TestCapability {
                cache: Arc::clone(&cache),
                url: "http://127.0.0.1:1/unused".into(),
            };
            let retire = async {
                tokio::time::sleep(Duration::from_millis(10)).await;
                match change {
                    "account" => {
                        tmp.1.write("cookies.json", serde_json::json!({})).unwrap();
                    }
                    "allowance" => {
                        cache.entry.lock().unwrap().as_mut().unwrap().value = LengthCapability {
                            units: 40,
                            confirmed: true,
                        };
                    }
                    _ => current.store(false, Ordering::Release),
                }
            };
            let ((report, attempted), ()) = TEST_CAPABILITY
                .scope(fixture, async { tokio::join!(sending, retire) })
                .await;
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
                        diagnostic: bilibili::delivery::DeliveryDiagnostic {
                            cause: bilibili::delivery::DeliveryCause::RateLimited,
                            basis: bilibili::delivery::DeliveryBasis::ApiCode,
                            api_code: Some(10030),
                            http_status: Some(200),
                        },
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
