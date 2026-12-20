//! YouTube channel monitoring policy, state, and observation coordinator.

use super::{
    confirmed_index_status, get_holodex_streams, get_status_with_yt_dlp,
    select_holodex_channel_status, with_discovered_rows, YoutubeChannelStatus, YoutubeTarget,
};
use crate::plugins::source_status::SourceStatus;
use crate::plugins::stream_item::StreamItem;
use chrono::{DateTime, Local};
use std::collections::{HashMap, HashSet};
use std::error::Error;
#[cfg(not(test))]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

/// How the monitor decides whether a YouTube channel is live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorMode {
    /// yt-dlp 兜底: yt-dlp every tick, whatever the other sources say.
    Rescue,
    /// Stream items plus discovered items, corrected by `videos.list`. yt-dlp
    /// confirms live streams and runs as a throttled safety probe.
    Index,
}

/// The 基础设置 switch is stored as `holodex_monitor_gate`, where `false`
/// means rescue. Without any Holodex or YouTube key there is no index to
/// consult, so that also means rescue.
pub fn monitor_mode(cfg: &crate::config::Config) -> MonitorMode {
    let has_key = |key: &Option<String>| key.as_deref().is_some_and(|key| !key.trim().is_empty());
    monitor_mode_for(
        cfg.holodex_monitor_gate,
        has_key(&cfg.holodex_api_key),
        crate::plugins::youtube_data::youtube_configured(cfg),
    )
}

pub(super) fn monitor_mode_for(
    gate: bool,
    has_holodex_key: bool,
    has_youtube_key: bool,
) -> MonitorMode {
    if gate && (has_holodex_key || has_youtube_key) {
        MonitorMode::Index
    } else {
        MonitorMode::Rescue
    }
}

/// Whether a caller may skip yt-dlp between safety probes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Probe {
    /// One-off checks (danmaku 转播, switch preflight): with no index answer,
    /// ask yt-dlp now.
    Now,
    /// The monitor loop: when the index says not live, run yt-dlp at most
    /// once per `SAFETY_PROBE_INTERVAL`.
    Throttled,
    /// The priority-channel probe during another restream: yt-dlp every
    /// time, whatever the index says. An unscheduled go-live has no video ID
    /// until it starts, so the index cannot be trusted to know it.
    Always,
    /// The push loop's m3u8 refetch: like `Always`, and yt-dlp errors that
    /// are not a positive offline/scheduled statement become errors.
    Refetch,
}

pub(super) const SAFETY_PROBE_INTERVAL: Duration = Duration::from_secs(300);
/// One-off checks trust an "upcoming" answer without yt-dlp, so they re-fetch
/// any answer older than this.
const ONE_OFF_MAX_AGE: Duration = Duration::from_secs(15);

/// How old a `videos.list` answer a caller accepts. The monitor loop takes the
/// store's tiers; 检测间隔 paces only its Holodex check and yt-dlp on live.
pub(super) fn overlay_max_age(probe: Probe) -> Option<Duration> {
    match probe {
        Probe::Now => Some(ONE_OFF_MAX_AGE),
        Probe::Throttled | Probe::Always | Probe::Refetch => None,
    }
}

/// Channels whose monitor acts on a go-live: late steps in the store's
/// re-checks, and a wake when YouTube answers live.
pub(crate) fn monitored_channels(cfg: &crate::config::Config) -> HashSet<String> {
    let mut channels = HashSet::new();
    if cfg.youtube.enable_monitor && !cfg.youtube.channel_id.is_empty() {
        channels.insert(cfg.youtube.channel_id.clone());
    }
    // The priority probe waits on its own wake while another channel restreams.
    let priority = &cfg.priority_channel;
    if priority.enabled && priority.auto_restart && !priority.youtube_channel_id.is_empty() {
        channels.insert(priority.youtube_channel_id.clone());
    }
    channels
}

/// Channels whose go-live YouTube answered and no monitor pass picked up yet.
static MONITOR_WAKES: Mutex<Option<HashSet<String>>> = Mutex::new(None);
/// A `videos.list` answer just turned some video live (any channel).
static INDEX_LIVE: Notify = Notify::const_new();
#[cfg(not(test))]
static INDEX_LIVE_PENDING: AtomicBool = AtomicBool::new(false);
#[cfg(test)]
thread_local! {
    static TEST_INDEX_LIVE_PENDING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Ends the channel's monitor wait early: YouTube answered live.
pub(crate) fn wake_monitor(channel_id: &str) {
    let mut guard = MONITOR_WAKES.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .get_or_insert_with(HashSet::new)
        .insert(channel_id.to_string());
}

/// The YouTube index recorded a go-live. Coalescing; does not wait.
pub(crate) fn note_index_live() {
    #[cfg(test)]
    TEST_INDEX_LIVE_PENDING.set(true);
    #[cfg(not(test))]
    INDEX_LIVE_PENDING.store(true, Ordering::SeqCst);
    INDEX_LIVE.notify_one();
}

/// Whether a go-live is waiting; taking it clears it.
pub(crate) fn take_index_live() -> bool {
    #[cfg(test)]
    {
        TEST_INDEX_LIVE_PENDING.replace(false)
    }
    #[cfg(not(test))]
    {
        INDEX_LIVE_PENDING.swap(false, Ordering::SeqCst)
    }
}

/// Sleeps until [`note_index_live`]. A permit stored while nobody waited is
/// delivered on the next call.
pub(crate) async fn wait_index_live() {
    INDEX_LIVE.notified().await;
}

/// Whether the channel has a wake waiting; taking it clears it.
pub fn take_monitor_wake(channel_id: &str) -> bool {
    let mut guard = MONITOR_WAKES.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_mut().is_some_and(|wakes| wakes.remove(channel_id))
}

/// Live video IDs the monitor is skipping (warning/cut-off or banned keyword).
/// Later ticks reuse the index answer instead of running yt-dlp for the m3u8.
static SKIPPED_LIVE: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

pub(super) fn with_skipped_live<T>(f: impl FnOnce(&mut HashMap<String, String>) -> T) -> T {
    let mut guard = SKIPPED_LIVE.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(HashMap::new))
}

/// Remember that this channel's live video is being skipped.
pub fn mark_skipped_live(channel_id: &str, video_id: &str) {
    if channel_id.is_empty() || video_id.is_empty() {
        return;
    }
    with_skipped_live(|skipped| {
        skipped.insert(channel_id.to_string(), video_id.to_string());
    });
}

/// Drop the skip mark for this channel. `true` if it had one.
pub fn clear_skipped_live(channel_id: &str) -> bool {
    with_skipped_live(|skipped| skipped.remove(channel_id).is_some())
}

pub(super) fn skipped_video(channel_id: &str) -> Option<String> {
    with_skipped_live(|skipped| skipped.get(channel_id).cloned())
}

/// What the index says about one channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum IndexView {
    /// Rescue mode, or the index could not be read.
    Unavailable,
    Live,
    /// Not live, with an upcoming row from Holodex or a YouTube-confirmed source.
    Upcoming,
    /// Nothing but discovered waiting rooms, or nothing at all.
    NoAnswer,
    Offline,
}

/// Reuse the index's live answer instead of running yt-dlp for the same video.
pub(super) fn skip_reuse(
    view: IndexView,
    probe: Probe,
    marked_video_id: Option<&str>,
    video_id: Option<&str>,
) -> bool {
    probe == Probe::Throttled
        && view == IndexView::Live
        && marked_video_id.is_some()
        && marked_video_id == video_id
}

pub(super) fn drop_skipped_live_if_stale(
    channel_id: &str,
    view: IndexView,
    video_id: Option<&str>,
) {
    let marked = skipped_video(channel_id);
    if marked.is_some() && (view != IndexView::Live || marked.as_deref() != video_id) {
        clear_skipped_live(channel_id);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MonitorAction {
    YtDlp,
    ConfirmLive,
    IndexAnswer,
}

pub(super) fn decide_monitor_action(
    view: IndexView,
    probe: Probe,
    since_last_probe: Option<Duration>,
) -> MonitorAction {
    match view {
        IndexView::Offline => MonitorAction::IndexAnswer,
        IndexView::Unavailable => MonitorAction::YtDlp,
        IndexView::Live => MonitorAction::ConfirmLive,
        _ if matches!(probe, Probe::Always | Probe::Refetch) => MonitorAction::YtDlp,
        IndexView::Upcoming | IndexView::NoAnswer if probe == Probe::Throttled => {
            match since_last_probe {
                Some(age) if age < SAFETY_PROBE_INTERVAL => MonitorAction::IndexAnswer,
                _ => MonitorAction::YtDlp,
            }
        }
        IndexView::Upcoming => MonitorAction::IndexAnswer,
        IndexView::NoAnswer => MonitorAction::YtDlp,
    }
}

/// Last safety probe per channel, with its not-live answer so ticks between
/// probes keep yt-dlp's title and schedule. A probe that finds live removes
/// the entry, so the next tick probes again instead of reusing a stale URL.
pub(super) type SafetyProbes = HashMap<YoutubeTarget, (Instant, Option<SourceStatus>)>;
pub(super) static SAFETY_PROBES: Mutex<Option<SafetyProbes>> = Mutex::new(None);

/// Probes for different channels (the target and the priority channel) stay
/// at least this far apart, so yt-dlp never hits YouTube for both at once.
pub(super) const PROBE_GAP: Duration = Duration::from_secs(120);

/// A turn nobody claimed within this long lapses, so a channel that stopped
/// probing (priority switched off) cannot hold the other back.
pub(super) const TURN_EXPIRES: Duration = Duration::from_secs(300);

/// Probe spacing across channels. A channel held back by the gap gets the
/// next turn, so a channel probing every tick (rescue mode) cannot starve the
/// other.
#[derive(Default)]
pub(super) struct ProbeTurns {
    last: Option<(Instant, String)>,
    waiting: Option<(Instant, String)>,
}

impl ProbeTurns {
    /// Whether `channel_id` may run yt-dlp now; records the probe when it may.
    pub(super) fn claim(&mut self, channel_id: &str, now: Instant) -> bool {
        if self
            .waiting
            .as_ref()
            .is_some_and(|(since, _)| now.saturating_duration_since(*since) >= TURN_EXPIRES)
        {
            self.waiting = None;
        }
        let recent_other = self.last.as_ref().is_some_and(|(at, id)| {
            id != channel_id && now.saturating_duration_since(*at) < PROBE_GAP
        });
        let other_waiting = self
            .waiting
            .as_ref()
            .is_some_and(|(_, id)| id != channel_id);
        if recent_other || other_waiting {
            if self.waiting.is_none() {
                self.waiting = Some((now, channel_id.to_string()));
            }
            return false;
        }
        if self
            .waiting
            .as_ref()
            .is_some_and(|(_, id)| id == channel_id)
        {
            self.waiting = None;
        }
        self.last = Some((now, channel_id.to_string()));
        true
    }

    /// A probe that runs regardless (the priority probe during a restream)
    /// still counts against the other channel's gap.
    pub(super) fn note(&mut self, channel_id: &str, now: Instant) {
        self.last = Some((now, channel_id.to_string()));
    }
}

pub(super) static PROBE_TURNS: Mutex<Option<ProbeTurns>> = Mutex::new(None);

pub(super) fn with_probe_turns<T>(f: impl FnOnce(&mut ProbeTurns) -> T) -> T {
    let mut guard = PROBE_TURNS.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(ProbeTurns::default))
}

pub(super) fn last_safety_probe(
    target: &YoutubeTarget,
) -> Option<(Duration, Option<SourceStatus>)> {
    let guard = SAFETY_PROBES.lock().unwrap_or_else(|e| e.into_inner());
    let (at, status) = guard.as_ref()?.get(target)?;
    Some((at.elapsed(), status.clone()))
}

pub(super) fn record_safety_probe(target: &YoutubeTarget, status: Option<SourceStatus>) {
    let mut guard = SAFETY_PROBES.lock().unwrap_or_else(|e| e.into_inner());
    let probes = guard.get_or_insert_with(HashMap::new);
    if status.as_ref().is_some_and(|status| status.is_live) {
        probes.remove(target);
    } else {
        probes.retain(|previous, (at, _)| {
            at.elapsed() < SAFETY_PROBE_INTERVAL
                && (previous.channel_id() != target.channel_id() || previous == target)
        });
        probes.insert(target.clone(), (Instant::now(), status));
    }
}

/// Backstop items (when a Holodex key is set) plus this channel's discovered
/// items, corrected by YouTube, and the IDs Holodex itself sent.
pub(super) async fn index_rows(
    cfg: &crate::config::Config,
    channel_id: &str,
    max_age: Option<Duration>,
) -> Result<(Vec<StreamItem>, HashSet<String>), String> {
    let has_holodex_key = cfg
        .holodex_api_key
        .as_deref()
        .is_some_and(|key| !key.trim().is_empty());
    let holodex = match holodex_rows(&[channel_id.to_string()], has_holodex_key).await {
        Ok(streams) => streams,
        Err(error) => {
            tracing::warn!(
                "Holodex 频道查询失败，继续使用 YouTube 索引和发现结果：{}",
                crate::logging::safe_diagnostic(&error)
            );
            Vec::new()
        }
    };
    Ok(index_rows_from(channel_id, holodex, max_age).await)
}

pub(super) async fn holodex_rows(
    channel_ids: &[String],
    enabled: bool,
) -> Result<Vec<StreamItem>, String> {
    if !enabled {
        return Ok(Vec::new());
    }
    get_holodex_streams(channel_ids.to_vec(), false)
        .await
        .map_err(|error| error.to_string())
}

pub(super) async fn index_rows_from(
    channel_id: &str,
    holodex: Vec<StreamItem>,
    max_age: Option<Duration>,
) -> (Vec<StreamItem>, HashSet<String>) {
    let holodex_ids = holodex.iter().map(|s| s.id.clone()).collect();
    let streams = with_discovered_rows(channel_id, holodex);
    let streams =
        crate::plugins::youtube_data::apply_youtube_overlay_within(streams, max_age).await;
    (streams, holodex_ids)
}

pub(super) fn index_status_from_rows(
    channel_id: &str,
    streams: &[StreamItem],
    holodex_ids: &HashSet<String>,
) -> (IndexView, YoutubeChannelStatus) {
    let status = select_holodex_channel_status(channel_id, streams);
    let answered = streams.iter().any(|stream| {
        stream.channel.id == channel_id && (holodex_ids.contains(&stream.id) || stream.yt_confirmed)
    });
    let view = if status.is_live {
        IndexView::Live
    } else if answered {
        IndexView::Upcoming
    } else {
        IndexView::NoAnswer
    };
    (view, status)
}

pub(super) async fn index_status(
    cfg: &crate::config::Config,
    target: &YoutubeTarget,
    max_age: Option<Duration>,
) -> Result<(IndexView, YoutubeChannelStatus), String> {
    if let Some(video_id) = target.video_id() {
        let keys = cfg.youtube_api_keys();
        if keys.is_empty() && !crate::cluster::yt_index_role().is_peer() {
            // An exact target normally goes through videos.list rather than
            // Holodex. When this node has no local key and has lost its peer
            // index, treat that source as unavailable and let yt-dlp confirm
            // the pinned video. Do not report an empty key list as exhausted
            // quota or let it block the channel fallback.
            return Ok((IndexView::Unavailable, YoutubeChannelStatus::default()));
        }
        let videos = crate::plugins::youtube_data::videos_within(
            &keys,
            cfg.youtube.proxy.as_deref(),
            vec![video_id.into()],
            max_age,
        )
        .await
        .map_err(|error| error.to_string())?;
        let Some(video) = videos.get(video_id) else {
            return Ok((IndexView::NoAnswer, YoutubeChannelStatus::default()));
        };
        target.validate_video(&video.snippet.channel_id, &video.id)?;
        let status = match crate::plugins::youtube_data::classify(video) {
            crate::plugins::youtube_data::YtLiveState::Live { .. } => YoutubeChannelStatus {
                is_live: true,
                title: Some(video.snippet.title.clone()),
                video_id: Some(video.id.clone()),
                ..Default::default()
            },
            crate::plugins::youtube_data::YtLiveState::Upcoming { scheduled, .. } => {
                YoutubeChannelStatus {
                    title: Some(video.snippet.title.clone()),
                    video_id: Some(video.id.clone()),
                    scheduled_start: scheduled
                        .as_deref()
                        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
                        .map(|value| value.with_timezone(&Local)),
                    ..Default::default()
                }
            }
            crate::plugins::youtube_data::YtLiveState::Ended
            | crate::plugins::youtube_data::YtLiveState::Vod => {
                return Ok((IndexView::Offline, YoutubeChannelStatus::default()));
            }
        };
        return Ok((
            if status.is_live {
                IndexView::Live
            } else {
                IndexView::Upcoming
            },
            status,
        ));
    }
    let (streams, holodex_ids) = index_rows(cfg, target.channel_id(), max_age).await?;
    Ok(index_status_from_rows(
        target.channel_id(),
        &streams,
        &holodex_ids,
    ))
}

pub(super) async fn observe_youtube_status(
    cfg: &crate::config::Config,
    target: &YoutubeTarget,
    probe: Probe,
    defer_confirmation: bool,
) -> Result<(SourceStatus, bool), Box<dyn Error>> {
    let channel_id = target.channel_id();
    let (view, status) = read_index(cfg, target, probe).await;

    if view == IndexView::Offline {
        drop_skipped_live_if_stale(channel_id, view, None);
        return Ok((SourceStatus::OFFLINE, false));
    }

    let last_probe = (probe == Probe::Throttled)
        .then(|| last_safety_probe(target))
        .flatten();
    if let Some(answer) = reuse_skipped_live(channel_id, probe, view, &status, defer_confirmation) {
        return Ok(answer);
    }
    drop_skipped_live_if_stale(channel_id, view, status.video_id.as_deref());

    let action = schedule_action(
        channel_id,
        view,
        probe,
        last_probe.as_ref().map(|(age, _)| *age),
    );
    execute_action(
        action,
        ActionContext {
            cfg,
            target,
            view,
            status,
            probe,
            last_probe,
            defer_confirmation,
        },
    )
    .await
}

async fn read_index(
    cfg: &crate::config::Config,
    target: &YoutubeTarget,
    probe: Probe,
) -> (IndexView, YoutubeChannelStatus) {
    match monitor_mode(cfg) {
        MonitorMode::Rescue => {
            tracing::debug!("yt-dlp 兜底模式，直接查询 {}", target.channel_id());
            (IndexView::Unavailable, YoutubeChannelStatus::default())
        }
        MonitorMode::Index => match index_status(cfg, target, overlay_max_age(probe)).await {
            Ok(observed) => observed,
            Err(error) => {
                tracing::error!("YouTube 索引查询失败，改用 yt-dlp：{error}");
                (IndexView::Unavailable, YoutubeChannelStatus::default())
            }
        },
    }
}

fn reuse_skipped_live(
    channel_id: &str,
    probe: Probe,
    view: IndexView,
    status: &YoutubeChannelStatus,
    defer_confirmation: bool,
) -> Option<(SourceStatus, bool)> {
    if !skip_reuse(
        view,
        probe,
        skipped_video(channel_id).as_deref(),
        status.video_id.as_deref(),
    ) {
        return None;
    }
    Some((
        SourceStatus {
            is_live: true,
            topic: status.topic.clone(),
            title: status.title.clone(),
            m3u8_url: None,
            start_time: None,
            video_id: status.video_id.clone(),
        },
        defer_confirmation,
    ))
}

fn schedule_action(
    channel_id: &str,
    view: IndexView,
    probe: Probe,
    last_probe_age: Option<Duration>,
) -> MonitorAction {
    let action = decide_monitor_action(view, probe, last_probe_age);
    if action != MonitorAction::YtDlp {
        return action;
    }

    let now = Instant::now();
    if probe == Probe::Throttled {
        if !with_probe_turns(|turns| turns.claim(channel_id, now)) {
            tracing::debug!("yt-dlp 探测 {} 延后：另一频道 2 分钟内刚探测过", channel_id);
            MonitorAction::IndexAnswer
        } else {
            MonitorAction::YtDlp
        }
    } else {
        with_probe_turns(|turns| turns.note(channel_id, now));
        MonitorAction::YtDlp
    }
}

struct ActionContext<'a> {
    cfg: &'a crate::config::Config,
    target: &'a YoutubeTarget,
    view: IndexView,
    status: YoutubeChannelStatus,
    probe: Probe,
    last_probe: Option<(Duration, Option<SourceStatus>)>,
    defer_confirmation: bool,
}

async fn execute_action(
    action: MonitorAction,
    context: ActionContext<'_>,
) -> Result<(SourceStatus, bool), Box<dyn Error>> {
    let ActionContext {
        cfg,
        target,
        view,
        status,
        probe,
        last_probe,
        defer_confirmation,
    } = context;
    match action {
        MonitorAction::ConfirmLive if defer_confirmation => Ok((
            SourceStatus {
                is_live: true,
                topic: status.topic,
                title: status.title,
                m3u8_url: None,
                start_time: None,
                video_id: status.video_id,
            },
            true,
        )),
        MonitorAction::ConfirmLive => {
            // The index supplies identity and status; yt-dlp resolves the
            // playable URL and verifies that the selected video is on air.
            let playback_target = target.for_video(status.video_id.as_deref())?;
            let confirmed = get_status_with_yt_dlp(&playback_target, cfg).await?;
            Ok((confirmed_index_status(status, confirmed), false))
        }
        MonitorAction::IndexAnswer => {
            let answer = if view == IndexView::Upcoming {
                index_answer(status)
            } else {
                last_probe
                    .and_then(|(_, status)| status)
                    .unwrap_or(SourceStatus::OFFLINE)
            };
            Ok((answer, false))
        }
        MonitorAction::YtDlp => {
            if view != IndexView::Unavailable {
                tracing::debug!("yt-dlp 安全探测 {} ({:?})", target.channel_id(), view);
            }
            if probe == Probe::Throttled {
                record_safety_probe(target, None);
            }
            let probed = get_status_with_yt_dlp(target, cfg).await?;
            let result = if !probed.is_live && view == IndexView::Upcoming {
                index_answer(status)
            } else {
                probed
            };
            if probe == Probe::Throttled {
                record_safety_probe(target, Some(result.clone()));
            }
            Ok((result, false))
        }
    }
}

fn index_answer(status: YoutubeChannelStatus) -> SourceStatus {
    SourceStatus {
        is_live: false,
        topic: status.topic,
        title: status.title,
        m3u8_url: None,
        start_time: status.scheduled_start,
        video_id: status.video_id,
    }
}
