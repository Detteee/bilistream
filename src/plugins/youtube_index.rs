//! `videos.list` answers kept per video ID.
//!
//! The 15s per-request cache gives way to a store of every video ID asked
//! about in the last hour. Each is re-checked on its own cadence: live streams
//! every minute (end detection), waiting rooms from 5 min before their schedule
//! until 30 min after it every 30s, the monitored channels' waiting rooms up to
//! 1.5h late in steps, other streams due within 6h or long overdue every 5 min,
//! the rest every 30 min. Due IDs share calls, 50 per unit. The intervals
//! stretch only when the key pool can no longer cover the protected lane's
//! need (`LaneBook::protected_stretch`); the roster's playlist polling never
//! slows them. Every answer also feeds the go-live hours (`youtube_hours`).
//!
//! On the cluster's public-status node the store is also published as the
//! index peers answer from (see `cluster::yt_index`).

use super::stream_item::StreamItem;
use super::youtube_data::{
    classify, fetch_videos, lane_book, YtLiveState, YtVideo, MAX_IDS_PER_CALL,
};
use crate::cluster::YtIndexPayload;
use crate::config::{load_config, Config};
use crate::logging::{human_elapsed, safe_diagnostic, safe_text, FailureReport};
use chrono::{DateTime, Utc};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::error::Error;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// End detection for live streams.
const LIVE: Duration = Duration::from_secs(60);
/// Waiting rooms about to open, or open late.
const GOING_LIVE: Duration = Duration::from_secs(30);
const WARM: Duration = Duration::from_secs(5 * 60);
const COLD: Duration = Duration::from_secs(30 * 60);
/// An upcoming stream polls at `GOING_LIVE` from this long before its
/// schedule...
const GOING_LIVE_BEFORE_SECS: i64 = 5 * 60;
/// ...until this long after it. Free-chat frames scheduled weeks ago would
/// otherwise hold the fastest tier forever.
const GOING_LIVE_AFTER_SECS: i64 = 30 * 60;
/// A monitored channel's waiting room past `GOING_LIVE_AFTER_SECS`: re-checked
/// at the step's interval while at most this late, then `WARM`.
const LATE_STEPS: [(i64, Duration); 2] = [
    (60 * 60, Duration::from_secs(2 * 60)),
    (90 * 60, Duration::from_secs(3 * 60)),
];
const WARM_BEFORE_SECS: i64 = 6 * 60 * 60;
/// IDs nobody asked about for this long are dropped.
const UNWANTED_AFTER: Duration = Duration::from_secs(60 * 60);
/// Caps the store.
const MAX_ENTRIES: usize = 2_000;
const RETRY_AFTER: Duration = Duration::from_secs(60);
const STATS_EVERY: Duration = Duration::from_secs(60 * 60);
const REFRESH_TICK: Duration = Duration::from_secs(10);

struct Entry {
    /// `None`: YouTube omitted the ID.
    video: Option<YtVideo>,
    checked: Instant,
    wanted: Instant,
}

impl Entry {
    /// Age as a share of the entry's interval: 1 means due.
    fn urgency(
        &self,
        now: Instant,
        utc: DateTime<Utc>,
        stretch: u32,
        monitored: &HashSet<String>,
    ) -> f64 {
        let watched = self
            .video
            .as_ref()
            .is_some_and(|video| monitored.contains(&video.snippet.channel_id));
        let period = interval(self.video.as_ref(), utc, watched) * stretch;
        now.duration_since(self.checked).as_secs_f64() / period.as_secs_f64()
    }

    /// Two intervals without a refresh means refreshes are failing. A stale
    /// answer is not served, just as a failed call serves none.
    fn fresh(
        &self,
        now: Instant,
        utc: DateTime<Utc>,
        stretch: u32,
        monitored: &HashSet<String>,
    ) -> bool {
        self.urgency(now, utc, stretch, monitored) < 2.0
    }
}

#[derive(Default)]
struct Store {
    entries: HashMap<String, Entry>,
    /// Interval multiplier from the last refresh; 0 before the first.
    stretch: u32,
    retry_at: Option<Instant>,
    // Reporting follows this store's source; it does not control retry_at.
    failures: FailureReport,
    report_source: Option<(String, bool)>,
    /// `youtube::monitored_channels`, from the last refresher pass.
    monitored: HashSet<String>,
    /// Content of the published index, to tell whether it changed.
    shipped: Vec<u8>,
    published: Option<Arc<YtIndexPayload>>,
    units: u32,
    stats_since: Option<Instant>,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);
/// Invalidates responses whose network request outlived a store reset.
static STORE_EPOCH: AtomicU64 = AtomicU64::new(0);

fn request_epoch_is_current(
    request_role: u64,
    current_role: u64,
    request_store: u64,
    current_store: u64,
) -> bool {
    request_role == current_role && request_store == current_store
}
/// Outlives `clear`, so a version is never reused within one process.
static SEQ: AtomicU64 = AtomicU64::new(0);

fn with_store<T>(f: impl FnOnce(&mut Store) -> T) -> T {
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(Store::default))
}

/// Seed answers (and omissions, for asked IDs missing from `videos`) as if
/// `videos.list` had just returned them.
#[cfg(test)]
pub(crate) fn record_for_test(asked: &[String], videos: Vec<YtVideo>) {
    with_store(|store| {
        store.record(asked, videos, Instant::now());
    });
}

/// How often an answer is re-checked, before stretching. `monitored`: the
/// video is a monitored channel's.
fn interval(video: Option<&YtVideo>, now: DateTime<Utc>, monitored: bool) -> Duration {
    let Some(video) = video else {
        return COLD;
    };
    match classify(video) {
        YtLiveState::Live { .. } => LIVE,
        YtLiveState::Upcoming { scheduled, .. } => {
            let until = scheduled
                .as_deref()
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .map(|at| (at.with_timezone(&Utc) - now).num_seconds());
            match until {
                Some(secs) if secs > WARM_BEFORE_SECS => COLD,
                Some(secs) if (-GOING_LIVE_AFTER_SECS..=GOING_LIVE_BEFORE_SECS).contains(&secs) => {
                    GOING_LIVE
                }
                Some(secs) if monitored && secs < 0 => LATE_STEPS
                    .iter()
                    .find(|(late, _)| -secs <= *late)
                    .map_or(WARM, |(_, step)| *step),
                // Within 6h, long overdue, or without a schedule.
                _ => WARM,
            }
        }
        YtLiveState::Ended | YtLiveState::Vod => COLD,
    }
}

/// Whether `next` turns the video live: its previous answer was missing or
/// not live.
pub(crate) fn went_live(previous: Option<&YtVideo>, next: &YtVideo) -> bool {
    let is_live = |video: &YtVideo| matches!(classify(video), YtLiveState::Live { .. });
    is_live(next) && !previous.is_some_and(is_live)
}

/// IDs to re-check now: every due one, with the calls they need filled up by
/// those past half their interval. Riding along costs nothing and keeps
/// entries checked together, so a tier stays one call per interval instead of
/// drifting apart into many.
fn plan<'a>(urgencies: impl IntoIterator<Item = (&'a str, f64)>) -> Vec<String> {
    let mut ranked: Vec<(&str, f64)> = urgencies
        .into_iter()
        .filter(|(_, urgency)| *urgency >= 0.5)
        .collect();
    let due = ranked.iter().filter(|(_, urgency)| *urgency >= 1.0).count();
    if due == 0 {
        return Vec::new();
    }
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
    ranked.truncate(due.div_ceil(MAX_IDS_PER_CALL) * MAX_IDS_PER_CALL);
    ranked.into_iter().map(|(id, _)| id.to_string()).collect()
}

/// Tells this process's versions apart from those of a restarted owner.
fn boot_tag() -> &'static str {
    static TAG: OnceLock<String> = OnceLock::new();
    TAG.get_or_init(|| {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        format!("{nanos:x}")
    })
}

impl Store {
    fn stretch(&self) -> u32 {
        self.stretch.max(1)
    }

    fn has_fresh_answer(&self, now: Instant, utc: DateTime<Utc>) -> bool {
        let stretch = self.stretch();
        self.entries
            .values()
            .any(|entry| entry.fresh(now, utc, stretch, &self.monitored))
    }

    /// Fresh answers for `ids`, which now count as wanted, and the IDs that
    /// have to be fetched. An answer checked more than `max_age` ago counts as
    /// missing.
    fn lookup(
        &mut self,
        ids: Vec<String>,
        now: Instant,
        utc: DateTime<Utc>,
        max_age: Option<Duration>,
    ) -> (HashMap<String, YtVideo>, Vec<String>) {
        let stretch = self.stretch();
        let mut answered = HashMap::new();
        let mut missing = Vec::new();
        for id in ids {
            let Some(entry) = self.entries.get_mut(&id) else {
                missing.push(id);
                continue;
            };
            entry.wanted = now;
            let too_old = max_age.is_some_and(|max| now.duration_since(entry.checked) > max);
            if too_old || !entry.fresh(now, utc, stretch, &self.monitored) {
                missing.push(id);
            } else if let Some(video) = &entry.video {
                answered.insert(id, video.clone());
            }
        }
        (answered, missing)
    }

    /// YouTube's answer for every asked ID; one it did not return is omitted.
    /// Returns the monitored channels whose video it turned live.
    fn record(&mut self, asked: &[String], videos: Vec<YtVideo>, now: Instant) -> Vec<String> {
        let mut returned: HashMap<String, YtVideo> = videos
            .into_iter()
            .map(|video| (video.id.clone(), video))
            .collect();
        let mut woken = Vec::new();
        let mut went_live_any = false;
        for id in asked {
            let video = returned.remove(id);
            let previous = self.entries.get(id).and_then(|entry| entry.video.as_ref());
            if let Some(next) = &video {
                if went_live(previous, next) {
                    went_live_any = true;
                    if self.monitored.contains(&next.snippet.channel_id) {
                        woken.push(next.snippet.channel_id.clone());
                    }
                }
            }
            match self.entries.get_mut(id) {
                Some(entry) => {
                    entry.video = video;
                    entry.checked = now;
                }
                None => {
                    let entry = Entry {
                        video,
                        checked: now,
                        wanted: now,
                    };
                    self.entries.insert(id.clone(), entry);
                }
            }
        }
        self.cap();
        if went_live_any {
            super::youtube::note_index_live();
        }
        woken
    }

    fn prune(&mut self, now: Instant) {
        self.entries
            .retain(|_, entry| now.duration_since(entry.wanted) < UNWANTED_AFTER);
        self.cap();
    }

    /// Past `MAX_ENTRIES`, the IDs unwanted the longest go first.
    fn cap(&mut self) {
        let excess = self.entries.len().saturating_sub(MAX_ENTRIES);
        if excess == 0 {
            return;
        }
        let mut by_wanted: Vec<(Instant, String)> = self
            .entries
            .iter()
            .map(|(id, entry)| (entry.wanted, id.clone()))
            .collect();
        by_wanted.sort();
        for (_, id) in by_wanted.into_iter().take(excess) {
            self.entries.remove(&id);
        }
    }

    /// Rebuilds the index peers download, under a new version only when it
    /// changed. Nothing is published until there is something to serve, so
    /// peers keep answering for themselves meanwhile.
    fn publish(&mut self, discovered: Vec<StreamItem>, now: Instant, utc: DateTime<Utc>) {
        let stretch = self.stretch();
        let monitored = &self.monitored;
        let videos: BTreeMap<String, Option<YtVideo>> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.fresh(now, utc, stretch, monitored))
            .map(|(id, entry)| (id.clone(), entry.video.clone()))
            .collect();
        if self.published.is_none() && videos.is_empty() && discovered.is_empty() {
            return;
        }
        let content = serde_json::to_vec(&(&videos, &discovered)).unwrap_or_default();
        if self.published.is_some() && content == self.shipped {
            return;
        }
        let seq = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        self.shipped = content;
        self.published = Some(Arc::new(YtIndexPayload {
            version: format!("{}-{seq}", boot_tag()),
            videos,
            discovered,
        }));
    }

    fn log_stats(&mut self, now: Instant) {
        let since = *self.stats_since.get_or_insert(now);
        if now.duration_since(since) < STATS_EVERY {
            return;
        }
        tracing::info!(
            "YouTube 索引：本机记录过去一小时成功的 videos.list 批次 {} 个，跟踪 {} 个视频，刷新间隔 {} 倍",
            self.units,
            self.entries.len(),
            self.stretch()
        );
        self.units = 0;
        self.stats_since = Some(now);
    }

    fn set_report_source(&mut self, node: &str, owner: bool) {
        let source = (node.to_string(), owner);
        if self.report_source.as_ref() != Some(&source) {
            self.failures = FailureReport::default();
            self.report_source = Some(source);
        }
    }

    fn node_tag(&self) -> String {
        crate::logging::node_tag(&self.report_node())
    }

    fn report_node(&self) -> String {
        match self.report_source.as_ref().map(|(node, _)| node.trim()) {
            Some("") => "local".to_string(),
            Some(node) => safe_text(node, 64),
            None => "unknown".to_string(),
        }
    }

    fn note_refresh_failure(&mut self, error: &str, count: usize, now: Instant) {
        if let Some(summary) = self.failures.failure(now, 1) {
            tracing::warn!(
                "{} YouTube 索引刷新失败，等待现有重试；视频数={} {} 原因={}",
                self.node_tag(),
                count,
                summary,
                safe_diagnostic(error)
            );
        } else {
            tracing::debug!(
                "{} YouTube 索引刷新仍失败：{}",
                self.node_tag(),
                safe_diagnostic(error)
            );
        }
    }

    fn note_refresh_success(&mut self, now: Instant) {
        if let Some(summary) = self.failures.success(now) {
            tracing::info!(
                "{} YouTube 索引刷新已恢复；此前失败={}次 持续={}",
                self.node_tag(),
                summary.failures,
                human_elapsed(summary.elapsed)
            );
        }
    }
}

/// Wakes the monitor of each channel an answer turned live.
fn wake_monitors(channels: Vec<String>) {
    for channel_id in channels {
        super::youtube::wake_monitor(&channel_id);
    }
}

/// `videos_for`: fresh answers from the store. Unknown, stale and, with
/// `max_age`, older IDs are fetched now and kept.
pub(crate) async fn store_videos(
    keys: &[String],
    proxy: Option<&str>,
    ids: Vec<String>,
    max_age: Option<Duration>,
) -> Result<HashMap<String, YtVideo>, Box<dyn Error>> {
    let role_epoch = crate::cluster::yt_index_epoch();
    let store_epoch = STORE_EPOCH.load(Ordering::Acquire);
    let role = crate::cluster::yt_index_role();
    if role_epoch != crate::cluster::yt_index_epoch() {
        return Err("YouTube index ownership changed before lookup".into());
    }
    if role.is_peer() {
        return Err("YouTube index ownership changed; retry from the current snapshot".into());
    }
    let now = Instant::now();
    let (mut answered, missing) = with_store(|store| store.lookup(ids, now, Utc::now(), max_age));
    if missing.is_empty() {
        return request_epoch_is_current(
            role_epoch,
            crate::cluster::yt_index_epoch(),
            store_epoch,
            STORE_EPOCH.load(Ordering::Acquire),
        )
        .then_some(answered)
        .ok_or_else(|| "YouTube index ownership changed during lookup".into());
    }
    let fetched = fetch_videos(keys, proxy, &missing).await?;
    if !request_epoch_is_current(
        role_epoch,
        crate::cluster::yt_index_epoch(),
        store_epoch,
        STORE_EPOCH.load(Ordering::Acquire),
    ) {
        return Err("YouTube index ownership changed during lookup".into());
    }
    super::youtube_hours::record(&fetched);
    let committed = with_store(|store| {
        if !request_epoch_is_current(
            role_epoch,
            crate::cluster::yt_index_epoch(),
            store_epoch,
            STORE_EPOCH.load(Ordering::Acquire),
        ) {
            return None;
        }
        store.units += missing.len().div_ceil(MAX_IDS_PER_CALL) as u32;
        let woken = store.record(&missing, fetched, now);
        for id in missing {
            if let Some(video) = store.entries.get(&id).and_then(|entry| entry.video.clone()) {
                answered.insert(id, video);
            }
        }
        Some(woken)
    });
    let Some(woken) = committed else {
        return Err("YouTube index ownership changed before lookup commit".into());
    };
    wake_monitors(woken);
    Ok(answered)
}

/// One refresher pass: re-check what is due. `true` when it recorded answers.
async fn refresh_at(
    keys: &[String],
    proxy: Option<&str>,
    role_epoch: u64,
    store_epoch: u64,
) -> bool {
    if crate::cluster::yt_index_role().is_peer() || role_epoch != crate::cluster::yt_index_epoch() {
        return false;
    }
    let now = Instant::now();
    let utc = Utc::now();
    // Paced by its own lane: the roster's playlist polling never slows it.
    let stretch = lane_book(keys).protected_stretch();
    let due = with_store(|store| {
        if stretch != store.stretch() {
            if stretch == 1 {
                tracing::info!("YouTube 索引：配额足够索引预留，刷新间隔恢复正常");
            } else {
                tracing::info!(
                    "YouTube 索引：配额不足以覆盖索引预留，刷新间隔放大 {} 倍",
                    stretch
                );
            }
        }
        store.stretch = stretch;
        store.prune(now);
        if store.retry_at.is_some_and(|at| now < at) {
            return Vec::new();
        }
        let monitored = &store.monitored;
        plan(
            store
                .entries
                .iter()
                .map(|(id, entry)| (id.as_str(), entry.urgency(now, utc, stretch, monitored))),
        )
    });
    let mut recorded = false;
    if !due.is_empty() {
        match fetch_videos(keys, proxy, &due)
            .await
            .map_err(|e| e.to_string())
        {
            Ok(videos) => {
                if !request_epoch_is_current(
                    role_epoch,
                    crate::cluster::yt_index_epoch(),
                    store_epoch,
                    STORE_EPOCH.load(Ordering::Acquire),
                ) {
                    return false;
                }
                super::youtube_hours::record(&videos);
                let woken = with_store(|store| {
                    if !request_epoch_is_current(
                        role_epoch,
                        crate::cluster::yt_index_epoch(),
                        store_epoch,
                        STORE_EPOCH.load(Ordering::Acquire),
                    ) {
                        return None;
                    }
                    store.note_refresh_success(now);
                    store.retry_at = None;
                    store.units += due.len().div_ceil(MAX_IDS_PER_CALL) as u32;
                    Some(store.record(&due, videos, now))
                });
                let Some(woken) = woken else {
                    return false;
                };
                wake_monitors(woken);
                recorded = true;
            }
            Err(e) => {
                if !request_epoch_is_current(
                    role_epoch,
                    crate::cluster::yt_index_epoch(),
                    store_epoch,
                    STORE_EPOCH.load(Ordering::Acquire),
                ) {
                    return false;
                }
                with_store(|store| {
                    if request_epoch_is_current(
                        role_epoch,
                        crate::cluster::yt_index_epoch(),
                        store_epoch,
                        STORE_EPOCH.load(Ordering::Acquire),
                    ) {
                        store.note_refresh_failure(&e, due.len(), now);
                        store.retry_at = Some(now + RETRY_AFTER);
                    }
                });
            }
        }
    }

    publish_discovery();
    with_store(|store| store.log_stats(now));
    recorded
}

/// Drops everything once this node answers from another node's index.
pub(crate) fn clear() {
    STORE_EPOCH.fetch_add(1, Ordering::AcqRel);
    *STORE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Fresh `videos.list` answers that YouTube already classified live.
///
/// The Channels list and the QQ watch poller share this: a go-live is the
/// store's `actualStartTime`, not a second Holodex round.
pub(crate) fn confirmed_live() -> Vec<YtVideo> {
    match crate::cluster::yt_index_role() {
        crate::cluster::YtIndexRole::Peer(index) => index
            .videos
            .values()
            .filter_map(|video| live_video(video.as_ref()))
            .collect(),
        _ => with_store(|store| {
            let now = Instant::now();
            let utc = Utc::now();
            let stretch = store.stretch();
            let monitored = &store.monitored;
            store
                .entries
                .values()
                .filter(|entry| entry.fresh(now, utc, stretch, monitored))
                .filter_map(|entry| live_video(entry.video.as_ref()))
                .collect()
        }),
    }
}

pub(crate) fn cached_video(video_id: &str) -> Option<YtVideo> {
    match crate::cluster::yt_index_role() {
        crate::cluster::YtIndexRole::Peer(index) => index.videos.get(video_id)?.clone(),
        _ => STORE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()?
            .entries
            .get(video_id)?
            .video
            .clone(),
    }
}

fn live_video(video: Option<&YtVideo>) -> Option<YtVideo> {
    let video = video?;
    matches!(classify(video), YtLiveState::Live { .. }).then(|| video.clone())
}

pub(crate) fn stream_ended(video: Option<&YtVideo>) -> bool {
    matches!(video.map(classify), Some(YtLiveState::Ended))
}

/// The index peers download, once there is one.
pub(crate) fn published() -> Option<Arc<YtIndexPayload>> {
    STORE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()?
        .published
        .clone()
}

pub(crate) fn publish_discovery() {
    let epoch = crate::cluster::yt_index_epoch();
    if !matches!(
        crate::cluster::yt_index_role(),
        crate::cluster::YtIndexRole::Owner
    ) || epoch != crate::cluster::yt_index_epoch()
    {
        return;
    }
    let mut discovered = super::youtube_discovery::merge_discovered(Vec::new());
    let photos = super::youtube_avatars::cached_photos();
    super::youtube_avatars::fill_missing_photos(&mut discovered, &photos);
    discovered.sort_by(|left, right| left.id.cmp(&right.id));
    with_store(|store| {
        if epoch == crate::cluster::yt_index_epoch() {
            store.publish(discovered, Instant::now(), Utc::now());
        }
    });
}

/// Whether the store can answer now: a usable key, and no failed refresh
/// still backing off.
pub(crate) fn answering(cfg: &Config) -> bool {
    let now = Instant::now();
    let has_usable_key = super::youtube_data::usable_key_count(&cfg.youtube_api_keys()) > 0;
    with_store(|store| {
        (has_usable_key && store_answering(store, now)) || store.has_fresh_answer(now, Utc::now())
    })
}

fn store_answering(store: &Store, now: Instant) -> bool {
    store.retry_at.is_none_or(|at| now >= at)
}

/// One refresher pass for `cfg`. Without a key the store is dropped: nothing
/// is tracked and no call is made.
pub(crate) async fn refresh_tick(cfg: &Config) {
    // A peer answers from the public-status node's index and calls nothing.
    let role_epoch = crate::cluster::yt_index_epoch();
    let role = crate::cluster::yt_index_role();
    let store_epoch = STORE_EPOCH.load(Ordering::Acquire);
    if role_epoch != crate::cluster::yt_index_epoch() || role.is_peer() {
        return;
    }
    let keys = cfg.youtube_api_keys();
    if keys.is_empty() {
        clear();
        return;
    }
    // The public-status node is usually idle with its monitors off; the late
    // steps belong to whatever the active node monitors.
    let owner = matches!(role, crate::cluster::YtIndexRole::Owner);
    let monitored = if owner {
        crate::cluster::cluster_monitored_channels(cfg)
    } else {
        super::youtube::monitored_channels(cfg)
    };
    if !request_epoch_is_current(
        role_epoch,
        crate::cluster::yt_index_epoch(),
        store_epoch,
        STORE_EPOCH.load(Ordering::Acquire),
    ) {
        return;
    }
    let configured = with_store(|store| {
        if !request_epoch_is_current(
            role_epoch,
            crate::cluster::yt_index_epoch(),
            store_epoch,
            STORE_EPOCH.load(Ordering::Acquire),
        ) {
            return false;
        }
        store.monitored = monitored;
        store.set_report_source(&cfg.cluster.node_id, owner);
        true
    });
    if !configured {
        return;
    }
    if refresh_at(&keys, cfg.youtube.proxy.as_deref(), role_epoch, store_epoch).await {
        crate::webui::stream_list::wake();
    }
}

static REFRESH_WORKER_STARTED: AtomicBool = AtomicBool::new(false);

pub struct StoreRefreshWorker(tokio::task::JoinHandle<()>);

impl Drop for StoreRefreshWorker {
    fn drop(&mut self) {
        self.0.abort();
        REFRESH_WORKER_STARTED.store(false, Ordering::SeqCst);
    }
}

/// Re-checks the store's due IDs every `REFRESH_TICK`.
pub fn start_store_refresh_worker() -> Option<StoreRefreshWorker> {
    if REFRESH_WORKER_STARTED.swap(true, Ordering::SeqCst) {
        return None;
    }
    Some(StoreRefreshWorker(tokio::spawn(async {
        loop {
            // Box<dyn Error> is not Send: reduce it before the next await.
            match load_config().await.map_err(|e| e.to_string()) {
                Ok(cfg) => refresh_tick(&cfg).await,
                Err(e) => tracing::debug!("YouTube 索引刷新读取配置失败：{}", e),
            }
            tokio::time::sleep(REFRESH_TICK).await;
        }
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_inflight_answer_cannot_commit_after_owner_or_store_epoch_changes() {
        assert!(request_epoch_is_current(4, 4, 9, 9));
        assert!(!request_epoch_is_current(4, 5, 9, 9), "ownership changed");
        assert!(!request_epoch_is_current(4, 4, 9, 10), "store reset");
    }

    #[test]
    fn refresh_reporting_is_bounded_and_cannot_change_retry_state() {
        let now = Instant::now();
        let (dispatch, logs) = crate::logging::test_capture::subscriber(tracing::Level::INFO);
        tracing::dispatcher::with_default(&dispatch, || {
            let mut store = Store::default();
            store.set_report_source("ca", true);
            store.retry_at = Some(now + RETRY_AFTER);
            for attempt in 0..12 {
                store.note_refresh_failure(
                    "HTTP 503 https://api.invalid/?key=synthetic-key",
                    4,
                    now + Duration::from_secs(attempt * 30),
                );
            }
            assert_eq!(store.retry_at, Some(now + RETRY_AFTER));
            store.note_refresh_success(now + Duration::from_secs(360));
            store.note_refresh_success(now + Duration::from_secs(361));
            assert_eq!(store.retry_at, Some(now + RETRY_AFTER));
            store.note_refresh_failure("HTTP 403", 4, now + Duration::from_secs(362));
            store.set_report_source("jp", false);
            store.note_refresh_failure("HTTP 403", 4, now + Duration::from_secs(363));
        });
        let text = logs.text();
        assert_eq!(text.matches("WARN [yt-index]").count(), 4, "{text}");
        assert_eq!(text.matches("YouTube 索引刷新已恢复").count(), 1);
        assert!(text.contains("此前失败=12次 持续=6分"));
        assert!(text.contains("[jp] YouTube 索引刷新失败"));
        assert!(!text.contains("synthetic-key"));
    }

    #[test]
    fn hourly_summary_labels_successful_batches_and_keeps_hourly_cadence() {
        let now = Instant::now();
        let (dispatch, logs) = crate::logging::test_capture::subscriber(tracing::Level::INFO);
        tracing::dispatcher::with_default(&dispatch, || {
            let mut store = Store {
                units: 7,
                ..Store::default()
            };
            store.log_stats(now);
            store.log_stats(now + STATS_EVERY - Duration::from_secs(1));
            assert!(logs.text().is_empty());
            store.log_stats(now + STATS_EVERY);
            store.log_stats(now + STATS_EVERY + Duration::from_secs(1));
        });
        let text = logs.text();
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.contains("本机记录过去一小时成功的 videos.list 批次 7 个"));
    }
    use crate::plugins::youtube_data::{YtLiveDetails, YtSnippet};

    fn at(rfc3339: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .unwrap()
            .with_timezone(&Utc)
    }

    fn video(id: &str, start: Option<&str>, end: Option<&str>, scheduled: Option<&str>) -> YtVideo {
        YtVideo {
            id: id.to_string(),
            snippet: YtSnippet {
                title: format!("{id} title"),
                channel_id: "UCchannel".to_string(),
            },
            live_streaming_details: Some(YtLiveDetails {
                actual_start_time: start.map(str::to_string),
                actual_end_time: end.map(str::to_string),
                scheduled_start_time: scheduled.map(str::to_string),
                concurrent_viewers: Some("100".to_string()),
            }),
            content_details: None,
        }
    }

    fn live(id: &str) -> YtVideo {
        video(id, Some("2026-09-25T11:00:00Z"), None, None)
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|id| id.to_string()).collect()
    }

    #[test]
    fn each_answer_is_rechecked_at_its_tier() {
        let now = at("2026-09-25T12:00:00Z");
        let tier = |video: YtVideo| interval(Some(&video), now, false);
        let upcoming = |scheduled: &str| tier(video("u", None, None, Some(scheduled)));

        assert_eq!(tier(live("l")), LIVE);
        assert_eq!(upcoming("2026-09-25T12:05:00Z"), GOING_LIVE);
        assert_eq!(upcoming("2026-09-25T12:05:01Z"), WARM);
        assert_eq!(
            upcoming("2026-09-25T11:30:00Z"),
            GOING_LIVE,
            "half an hour late"
        );
        assert_eq!(upcoming("2026-09-25T11:29:59Z"), WARM, "longer overdue");
        assert_eq!(upcoming("2026-09-25T18:00:00Z"), WARM);
        assert_eq!(upcoming("2026-09-25T18:00:01Z"), COLD);
        assert_eq!(tier(video("u", None, None, None)), WARM, "no schedule");
        let ended = video(
            "e",
            Some("2026-09-25T10:00:00Z"),
            Some("2026-09-25T11:00:00Z"),
            None,
        );
        assert_eq!(tier(ended), COLD);
        let upload = YtVideo {
            live_streaming_details: None,
            ..live("v")
        };
        assert_eq!(tier(upload), COLD);
        assert_eq!(interval(None, now, false), COLD, "omitted by YouTube");
    }

    #[test]
    fn a_monitored_waiting_room_running_late_steps_down_to_warm() {
        let now = at("2026-09-25T12:00:00Z");
        let late = |scheduled: &str, monitored: bool| {
            interval(
                Some(&video("u", None, None, Some(scheduled))),
                now,
                monitored,
            )
        };
        let two = Duration::from_secs(2 * 60);
        let three = Duration::from_secs(3 * 60);
        assert_eq!(late("2026-09-25T11:29:59Z", true), two);
        assert_eq!(late("2026-09-25T11:00:00Z", true), two);
        assert_eq!(late("2026-09-25T10:59:59Z", true), three);
        assert_eq!(late("2026-09-25T10:30:00Z", true), three);
        assert_eq!(late("2026-09-25T10:29:59Z", true), WARM);
        assert_eq!(late("2026-09-25T11:29:59Z", false), WARM, "other channel");
        assert_eq!(late("2026-09-25T11:30:00Z", true), GOING_LIVE);
    }

    #[test]
    fn only_an_answer_that_turns_a_video_live_counts_as_going_live() {
        let upcoming = video("v", None, None, Some("2026-09-25T12:00:00Z"));
        let ended = video(
            "v",
            Some("2026-09-25T11:00:00Z"),
            Some("2026-09-25T12:00:00Z"),
            None,
        );
        assert!(went_live(None, &live("v")));
        assert!(went_live(Some(&upcoming), &live("v")));
        assert!(!went_live(Some(&live("v")), &live("v")));
        assert!(!went_live(Some(&live("v")), &ended));
        assert!(!went_live(None, &upcoming));
    }

    #[test]
    fn recording_a_go_live_names_only_monitored_channels() {
        let _ = super::super::youtube::take_index_live();
        let t0 = Instant::now();
        let mut store = Store {
            monitored: HashSet::from(["UCchannel".to_string()]),
            ..Store::default()
        };
        let upcoming = video("v", None, None, Some("2026-09-25T12:00:00Z"));
        assert!(store.record(&ids(&["v"]), vec![upcoming], t0).is_empty());
        assert!(
            !super::super::youtube::take_index_live(),
            "a waiting room is not a go-live"
        );
        assert_eq!(
            store.record(&ids(&["v"]), vec![live("v")], t0),
            ids(&["UCchannel"])
        );
        assert!(super::super::youtube::take_index_live());
        assert!(store.record(&ids(&["v"]), vec![live("v")], t0).is_empty());
        assert!(!super::super::youtube::take_index_live());

        let mut other = live("w");
        other.snippet.channel_id = "UCother".to_string();
        assert!(store.record(&ids(&["w"]), vec![other], t0).is_empty());
        assert!(
            super::super::youtube::take_index_live(),
            "a watched channel is not only the relay target"
        );
    }

    #[test]
    fn the_channel_id_parses_from_a_videos_list_answer() {
        let body = serde_json::json!({
            "id": "v",
            "snippet": {"title": "t", "channelId": "UCgYCMluaLpERsyNXlPOvBtA"},
            "liveStreamingDetails": {"scheduledStartTime": "2026-09-25T12:00:00Z"}
        });
        let video: YtVideo = serde_json::from_value(body).unwrap();
        assert_eq!(video.snippet.channel_id, "UCgYCMluaLpERsyNXlPOvBtA");
    }

    #[test]
    fn due_ids_share_their_calls_with_ids_past_half_their_interval() {
        assert!(plan([("a", 0.9), ("b", 0.6)]).is_empty(), "nothing due");
        assert_eq!(
            plan([
                ("fresh", 0.2),
                ("rider", 0.7),
                ("due", 1.4),
                ("closer", 0.9)
            ]),
            ids(&["due", "closer", "rider"])
        );

        let many: Vec<(String, f64)> = (0..60)
            .map(|i| (format!("due{i}"), 1.0))
            .chain((0..60).map(|i| (format!("ride{i}"), 0.6)))
            .collect();
        let batch = plan(many.iter().map(|(id, urgency)| (id.as_str(), *urgency)));
        assert_eq!(batch.len(), 2 * MAX_IDS_PER_CALL, "60 due need two calls");
        assert_eq!(batch.iter().filter(|id| id.starts_with("due")).count(), 60);
    }

    #[test]
    fn ids_unwanted_for_an_hour_are_dropped() {
        let t0 = Instant::now();
        let utc = at("2026-09-25T12:00:00Z");
        let mut store = Store::default();
        store.record(&ids(&["old", "asked"]), Vec::new(), t0);
        let later = t0 + UNWANTED_AFTER;
        store.lookup(ids(&["asked"]), later - Duration::from_secs(1), utc, None);
        store.prune(later);
        assert!(store.entries.contains_key("asked"));
        assert!(!store.entries.contains_key("old"));
    }

    #[test]
    fn past_the_cap_the_ids_unwanted_longest_go_first() {
        let t0 = Instant::now();
        let mut store = Store::default();
        for i in 0..MAX_ENTRIES + 2 {
            let id = format!("v{i}");
            store.record(&[id], Vec::new(), t0 + Duration::from_millis(i as u64));
        }
        assert_eq!(store.entries.len(), MAX_ENTRIES);
        assert!(!store.entries.contains_key("v0"));
        assert!(!store.entries.contains_key("v1"));
        assert!(store.entries.contains_key("v2"));
    }

    #[test]
    fn fresh_answers_are_served_and_stale_or_unknown_ids_fetched() {
        let t0 = Instant::now();
        let utc = at("2026-09-25T12:00:00Z");
        let mut store = Store::default();
        store.record(&ids(&["live", "omitted"]), vec![live("live")], t0);

        let (answered, missing) = store.lookup(
            ids(&["live", "omitted", "new"]),
            t0 + Duration::from_secs(30),
            utc,
            None,
        );
        assert_eq!(answered.keys().collect::<Vec<_>>(), vec!["live"]);
        assert_eq!(missing, ids(&["new"]));

        // Two live intervals without a refresh: refreshes are failing.
        let (answered, missing) = store.lookup(ids(&["live"]), t0 + 2 * LIVE, utc, None);
        assert!(answered.is_empty());
        assert_eq!(missing, ids(&["live"]));
    }

    #[test]
    fn a_max_age_refetches_older_answers() {
        let t0 = Instant::now();
        let utc = at("2026-09-25T12:00:00Z");
        let cap = Some(Duration::from_secs(15));
        let mut store = Store::default();
        store.record(&ids(&["live"]), vec![live("live")], t0);

        let (answered, missing) =
            store.lookup(ids(&["live"]), t0 + Duration::from_secs(15), utc, cap);
        assert_eq!(answered.len(), 1);
        assert!(missing.is_empty());

        let (answered, missing) =
            store.lookup(ids(&["live"]), t0 + Duration::from_secs(16), utc, cap);
        assert!(answered.is_empty());
        assert_eq!(missing, ids(&["live"]));
    }

    #[test]
    fn the_index_gets_a_new_version_only_when_it_changes() {
        let t0 = Instant::now();
        let utc = at("2026-09-25T12:00:00Z");
        let mut store = Store::default();
        store.publish(Vec::new(), t0, utc);
        assert!(store.published.is_none(), "nothing to serve yet");

        store.record(&ids(&["live", "omitted"]), vec![live("live")], t0);
        store.publish(Vec::new(), t0, utc);
        let first = store.published.clone().unwrap();
        assert_eq!(first.videos.get("live"), Some(&Some(live("live"))));
        assert_eq!(first.videos.get("omitted"), Some(&None));

        store.record(&ids(&["live", "omitted"]), vec![live("live")], t0 + LIVE);
        store.publish(Vec::new(), t0 + LIVE, utc);
        assert_eq!(store.published.as_ref().unwrap().version, first.version);

        let mut more_viewers = live("live");
        more_viewers
            .live_streaming_details
            .as_mut()
            .unwrap()
            .concurrent_viewers = Some("250".to_string());
        store.record(&ids(&["live"]), vec![more_viewers], t0 + 2 * LIVE);
        store.publish(Vec::new(), t0 + 2 * LIVE, utc);
        assert_ne!(store.published.as_ref().unwrap().version, first.version);
    }

    #[test]
    fn answers_refreshes_failed_to_renew_leave_the_index() {
        let t0 = Instant::now();
        let utc = at("2026-09-25T12:00:00Z");
        let mut store = Store::default();
        store.record(&ids(&["live"]), vec![live("live")], t0);
        store.publish(Vec::new(), t0, utc);
        let first = store.published.clone().unwrap();

        store.publish(Vec::new(), t0 + 2 * LIVE, utc);
        let now = store.published.clone().unwrap();
        assert!(now.videos.is_empty());
        assert_ne!(now.version, first.version);
    }

    #[test]
    fn avatar_metadata_changes_the_export_without_refreshing_video_answers() {
        let now = Instant::now();
        let utc = at("2026-09-25T12:00:00Z");
        let mut store = Store::default();
        store.record(&ids(&["live"]), vec![live("live")], now);
        let mut discovered: StreamItem = serde_json::from_value(serde_json::json!({
            "id": "live", "title": "Example", "type": "stream", "status": "live",
            "channel": { "id": "UC4w01_HiIMtZeFZocgqB8rw", "name": "Example" }
        }))
        .unwrap();
        store.publish(vec![discovered.clone()], now, utc);
        let before = store.published.clone().unwrap();
        let photos = [(
            discovered.channel.id.clone(),
            "https://yt3.ggpht.com/shared-avatar".to_string(),
        )]
        .into_iter()
        .collect();
        super::super::youtube_avatars::fill_missing_photos(
            std::slice::from_mut(&mut discovered),
            &photos,
        );
        store.publish(vec![discovered.clone()], now, utc);
        let after = store.published.clone().unwrap();
        assert_ne!(after.version, before.version);
        assert_eq!(after.videos, before.videos);
        assert_eq!(after.discovered[0].id, before.discovered[0].id);
        assert_eq!(
            after.discovered[0].channel.photo.as_deref(),
            Some("https://yt3.ggpht.com/shared-avatar")
        );
        store.publish(vec![discovered], now + 2 * LIVE, utc);
        assert!(store.published.as_ref().unwrap().videos.is_empty());
    }

    #[test]
    fn a_failed_refresh_stops_answering_until_its_back_off_ends() {
        let now = Instant::now();
        let mut store = Store::default();
        assert!(store_answering(&store, now));
        store.retry_at = Some(now + RETRY_AFTER);
        assert!(!store_answering(&store, now));
        assert!(store_answering(&store, now + RETRY_AFTER));
    }

    #[test]
    fn only_an_end_time_is_a_stored_end() {
        let ended = video(
            "ended",
            Some("2026-09-25T10:00:00Z"),
            Some("2026-09-25T11:00:00Z"),
            None,
        );
        assert!(stream_ended(Some(&ended)));
        assert!(!stream_ended(Some(&live("live"))));
        assert!(!stream_ended(None));
        let upload = YtVideo {
            live_streaming_details: None,
            ..live("upload")
        };
        assert!(!stream_ended(Some(&upload)));
    }

    #[tokio::test]
    async fn a_peer_uses_the_owners_end_time_and_ignores_a_missing_row() {
        let ended = video(
            "ended",
            Some("2026-09-25T10:00:00Z"),
            Some("2026-09-25T11:00:00Z"),
            None,
        );
        let mut videos = std::collections::BTreeMap::new();
        videos.insert(ended.id.clone(), Some(ended));
        videos.insert("live".to_string(), Some(live("live")));
        videos.insert("omitted".to_string(), None);
        let index = std::sync::Arc::new(crate::cluster::YtIndexPayload {
            version: "1".to_string(),
            videos,
            discovered: Vec::new(),
        });
        crate::cluster::with_yt_index_role(crate::cluster::YtIndexRole::Peer(index), async {
            assert!(stream_ended(cached_video("ended").as_ref()));
            assert!(!stream_ended(cached_video("live").as_ref()));
            assert!(cached_video("omitted").is_none());
            assert!(cached_video("missing").is_none());
            assert!(cached_video("  ").is_none());
        })
        .await;
    }
}
