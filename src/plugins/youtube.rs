mod extract;
mod target;
pub use super::holodex::{
    get_holodex_streams, holodex_jwt_is_expired, holodex_unix_now, refresh_holodex_jwt,
    sync_holodex_jwt_if_needed,
};
use super::stream_item::StreamItem;
use super::subprocess::executable_command;
use crate::config::load_config;
use crate::plugins::source_status::SourceStatus;
use chrono::{DateTime, Local};
pub(crate) use extract::{playback_command, playback_status};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
pub use target::YoutubeTarget;
use tokio::sync::Notify;

// Helper function to get yt-dlp command path
fn get_yt_dlp_command() -> String {
    executable_command("yt-dlp.exe", "yt-dlp")
}

const YT_DLP_TIMEOUT: Duration = Duration::from_secs(45);

pub(crate) fn add_youtube_extractor_args(command: &mut Command) {
    command
        .arg("--extractor-args")
        .arg("youtube:formats=duplicate;player-client=default,web_embedded");
}

/// Pass the configured Deno binary to yt-dlp's JS challenge runtime.
/// An unset or empty path leaves yt-dlp on its default runtime lookup.
pub(crate) fn apply_deno_js_runtime(command: &mut Command, deno_path: &Option<String>) {
    if let Some(deno) = deno_path {
        if !deno.is_empty() {
            command.arg("--js-runtimes");
            command.arg(format!("deno:{}", deno));
        }
    }
}

fn live_event_minutes_regex() -> Option<&'static Regex> {
    static LIVE_EVENT_MINUTES_RE: OnceLock<Option<Regex>> = OnceLock::new();
    LIVE_EVENT_MINUTES_RE
        .get_or_init(|| Regex::new(r"This live event will begin in (\d+) minutes").ok())
        .as_ref()
}

fn live_event_hours_regex() -> Option<&'static Regex> {
    static LIVE_EVENT_HOURS_RE: OnceLock<Option<Regex>> = OnceLock::new();
    LIVE_EVENT_HOURS_RE
        .get_or_init(|| Regex::new(r"This live event will begin in (\d+) hours").ok())
        .as_ref()
}

fn live_event_days_regex() -> Option<&'static Regex> {
    static LIVE_EVENT_DAYS_RE: OnceLock<Option<Regex>> = OnceLock::new();
    LIVE_EVENT_DAYS_RE
        .get_or_init(|| Regex::new(r"This live event will begin in (\d+) days").ok())
        .as_ref()
}

fn capture_first_i64(regex: Option<&Regex>, text: &str) -> Option<i64> {
    regex?.captures(text)?.get(1)?.as_str().parse::<i64>().ok()
}

pub struct Youtube {
    target: YoutubeTarget,
    config: Arc<crate::config::Config>,
}
impl Youtube {
    pub fn new(target: YoutubeTarget, config: Arc<crate::config::Config>) -> Self {
        Self { target, config }
    }

    pub async fn get_status(&self) -> Result<SourceStatus, Box<dyn Error>> {
        self.status(Probe::Throttled).await
    }

    pub(crate) async fn get_status_ytdlp(&self) -> Result<SourceStatus, Box<dyn Error>> {
        self.status(Probe::Always).await
    }

    /// Prefer the live video already shown for this channel in 直播与预告.
    /// If that row has gone stale, retry the channel's current live target.
    pub(crate) async fn get_priority_status_ytdlp(
        &self,
        listed_video_id: Option<&str>,
    ) -> Result<SourceStatus, Box<dyn Error>> {
        let Some(video_id) = listed_video_id.filter(|id| !id.is_empty()) else {
            return self.get_status_ytdlp().await;
        };
        if self.target.video_id().is_some() {
            return self.get_status_ytdlp().await;
        }

        let target = self.target.for_video(Some(video_id))?;
        with_probe_turns(|turns| turns.note(self.target.channel_id(), Instant::now()));
        if let Some(status) = get_status_with_yt_dlp(&target, &self.config)
            .await
            .ok()
            .filter(|status| status.is_live)
        {
            Ok(status)
        } else {
            get_status_with_yt_dlp(&self.target, &self.config).await
        }
    }

    /// Observe the monitor's metadata, deferring only a live index answer's
    /// playable confirmation. Rescue/safety probes keep their URL result so a
    /// later selection never repeats an extractor that already ran.
    pub(crate) async fn observe_status(&self) -> Result<(SourceStatus, bool), Box<dyn Error>> {
        observe_youtube_status(&self.config, &self.target, Probe::Throttled, true).await
    }

    pub(crate) async fn resolve_status(
        &self,
        status: SourceStatus,
    ) -> Result<SourceStatus, Box<dyn Error>> {
        let target = self.target.for_video(status.video_id.as_deref())?;
        let confirmed = get_status_with_yt_dlp(&target, &self.config).await?;
        Ok(confirmed_index_status(
            youtube_channel_status_from_probe(
                status.is_live,
                status.topic,
                status.title,
                status.start_time,
                status.video_id,
            ),
            confirmed,
        ))
    }

    /// The push loop's m3u8 refetch. A stored `actualEndTime` for `video_id`
    /// is a positive end, so yt-dlp is not run. Otherwise this is a fresh
    /// yt-dlp run: "not live" only when yt-dlp says the channel is offline or
    /// the stream is scheduled. A missing index row is not an end. Other
    /// yt-dlp errors (network, 429/5xx, bot check) are returned as errors.
    pub async fn get_status_refetch(
        &self,
        video_id: Option<&str>,
    ) -> Result<SourceStatus, Box<dyn Error>> {
        let target = self.target.for_video(video_id)?;
        if let Some(video_id) = target.video_id() {
            if let Some(video) = super::youtube_index::cached_video(video_id) {
                target.validate_video(&video.snippet.channel_id, &video.id)?;
                if super::youtube_index::stream_ended(Some(&video)) {
                    tracing::info!("YouTube 视频 {video_id} 索引已记录结束时间，按直播结束处理");
                    return Ok(SourceStatus {
                        is_live: false,
                        topic: None,
                        title: None,
                        m3u8_url: None,
                        start_time: None,
                        video_id: Some(video_id.to_string()),
                    });
                }
            }
        }
        get_status_with_yt_dlp(&target, &self.config).await
    }

    async fn status(&self, probe: Probe) -> Result<SourceStatus, Box<dyn Error>> {
        observe_youtube_status(&self.config, &self.target, probe, false)
            .await
            .map(|(status, _)| status)
    }

    pub(crate) async fn metadata(&self) -> Result<YoutubeChannelStatus, Box<dyn Error>> {
        if monitor_mode(&self.config) == MonitorMode::Rescue {
            let status = self.status(Probe::Now).await?;
            return Ok(youtube_channel_status_from_probe(
                status.is_live,
                status.topic,
                status.title,
                status.start_time,
                status.video_id,
            ));
        }
        index_status(&self.config, &self.target, None)
            .await
            .map(|(_, status)| status)
            .map_err(Into::into)
    }

    pub(crate) async fn playback_target(&self) -> Result<YoutubeTarget, String> {
        if self.target.video_id().is_some() || monitor_mode(&self.config) == MonitorMode::Rescue {
            return Ok(self.target.clone());
        }
        match index_status(&self.config, &self.target, None).await {
            Ok((IndexView::Live, status)) => self.target.for_video(status.video_id.as_deref()),
            Ok((IndexView::Upcoming | IndexView::Offline, _)) => Err("所选频道尚未直播".into()),
            Ok(_) | Err(_) => Ok(self.target.clone()),
        }
    }

    pub(crate) async fn warning_status(
        &self,
        held_episode: Option<&str>,
    ) -> Result<SourceStatus, Box<dyn Error>> {
        if monitor_mode(&self.config) == MonitorMode::Index {
            let status = self.metadata().await?;
            if !warning_metadata_needs_confirmation(&status, held_episode) {
                return Ok(SourceStatus {
                    is_live: status.is_live,
                    topic: status.topic,
                    title: status.title,
                    start_time: status.scheduled_start,
                    video_id: status.video_id,
                    m3u8_url: None,
                });
            }
        }
        self.status(Probe::Refetch).await
    }
}

/// A scheduled stream stops counting as "next up" once it is this far ahead.
const UPCOMING_HORIZON_HOURS: i64 = 30;

/// The stream a channel is currently on: the live one if there is any,
/// otherwise the soonest stream scheduled within the next 30 hours.
///
/// The monitor loop and the WebUI status refresh both resolve a channel through
/// this, so they cannot disagree about which stream a channel is on.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct YoutubeChannelStatus {
    pub is_live: bool,
    pub topic: Option<String>,
    pub title: Option<String>,
    pub scheduled_start: Option<DateTime<Local>>,
    pub video_id: Option<String>,
}

fn select_holodex_channel_status_at(
    channel_id: &str,
    streams: &[StreamItem],
    now: DateTime<chrono::Utc>,
) -> YoutubeChannelStatus {
    let channel_streams: Vec<&StreamItem> = streams
        .iter()
        .filter(|s| s.channel.id == channel_id && s.stream_type != "placeholder")
        .collect();

    if let Some(live) = channel_streams
        .iter()
        .filter(|stream| stream.status == "live")
        .min_by(|left, right| {
            let started = |stream: &StreamItem| {
                stream
                    .start_actual
                    .as_deref()
                    .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            };
            match (started(left), started(right)) {
                (Some(left), Some(right)) => left.cmp(&right),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            }
            .then_with(|| left.id.cmp(&right.id))
        })
    {
        return YoutubeChannelStatus {
            is_live: true,
            topic: live.topic_id.clone(),
            title: Some(live.title.clone()),
            scheduled_start: None,
            video_id: Some(live.id.clone()),
        };
    }

    let horizon = now + chrono::Duration::hours(UPCOMING_HORIZON_HOURS);
    let mut upcoming: Vec<&StreamItem> = channel_streams
        .iter()
        .copied()
        .filter(|s| {
            if s.status != "upcoming" {
                return false;
            }
            match s
                .start_scheduled
                .as_deref()
                .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            {
                Some(scheduled) => scheduled.with_timezone(&chrono::Utc) <= horizon,
                // Keep streams whose schedule is missing or unparseable.
                None => true,
            }
        })
        .collect();

    // RFC3339 timestamps from Holodex are UTC-normalised, so ordering the
    // strings orders the schedule.
    upcoming.sort_by(|a, b| match (&a.start_scheduled, &b.start_scheduled) {
        (Some(time_a), Some(time_b)) => time_a.cmp(time_b),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });

    let Some(next) = upcoming.first() else {
        return YoutubeChannelStatus::default();
    };

    YoutubeChannelStatus {
        is_live: false,
        topic: next.topic_id.clone(),
        title: Some(next.title.clone()),
        scheduled_start: next.start_scheduled.as_deref().and_then(|t| {
            DateTime::parse_from_rfc3339(t)
                .ok()
                .map(|dt| dt.with_timezone(&Local))
        }),
        video_id: Some(next.id.clone()),
    }
}

pub fn select_holodex_channel_status(
    channel_id: &str,
    streams: &[StreamItem],
) -> YoutubeChannelStatus {
    select_holodex_channel_status_at(channel_id, streams, chrono::Utc::now())
}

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
        super::youtube_data::youtube_configured(cfg),
    )
}

fn monitor_mode_for(gate: bool, has_holodex_key: bool, has_youtube_key: bool) -> MonitorMode {
    if gate && (has_holodex_key || has_youtube_key) {
        MonitorMode::Index
    } else {
        MonitorMode::Rescue
    }
}

/// Whether a caller may skip yt-dlp between safety probes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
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

const SAFETY_PROBE_INTERVAL: Duration = Duration::from_secs(300);
/// One-off checks trust an "upcoming" answer without yt-dlp, so they re-fetch
/// any answer older than this.
const ONE_OFF_MAX_AGE: Duration = Duration::from_secs(15);

/// How old a `videos.list` answer a caller accepts. The monitor loop takes the
/// store's tiers; 检测间隔 paces only its Holodex check and yt-dlp on live.
fn overlay_max_age(probe: Probe) -> Option<Duration> {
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
static INDEX_LIVE_PENDING: AtomicBool = AtomicBool::new(false);

/// Ends the channel's monitor wait early: YouTube answered live.
pub(crate) fn wake_monitor(channel_id: &str) {
    let mut guard = MONITOR_WAKES.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .get_or_insert_with(HashSet::new)
        .insert(channel_id.to_string());
}

/// The YouTube index recorded a go-live. Coalescing; does not wait.
pub(crate) fn note_index_live() {
    INDEX_LIVE_PENDING.store(true, Ordering::SeqCst);
    INDEX_LIVE.notify_one();
}

/// Whether a go-live is waiting; taking it clears it.
pub(crate) fn take_index_live() -> bool {
    INDEX_LIVE_PENDING.swap(false, Ordering::SeqCst)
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

fn with_skipped_live<T>(f: impl FnOnce(&mut HashMap<String, String>) -> T) -> T {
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

fn skipped_video(channel_id: &str) -> Option<String> {
    with_skipped_live(|skipped| skipped.get(channel_id).cloned())
}

/// What the index says about one channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IndexView {
    /// Rescue mode, or the index could not be read.
    Unavailable,
    Live,
    /// Not live, and Holodex itself sent an item for the channel.
    Upcoming,
    /// Nothing but discovered waiting rooms, or nothing at all.
    NoAnswer,
    Offline,
}

/// Reuse the index's live answer instead of running yt-dlp for the same video.
fn skip_reuse(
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

fn drop_skipped_live_if_stale(channel_id: &str, view: IndexView, video_id: Option<&str>) {
    let marked = skipped_video(channel_id);
    if marked.is_some() && (view != IndexView::Live || marked.as_deref() != video_id) {
        clear_skipped_live(channel_id);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MonitorAction {
    YtDlp,
    ConfirmLive,
    IndexAnswer,
}

fn decide_monitor_action(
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
type SafetyProbes = HashMap<YoutubeTarget, (Instant, Option<SourceStatus>)>;
static SAFETY_PROBES: Mutex<Option<SafetyProbes>> = Mutex::new(None);

/// Probes for different channels (the target and the priority channel) stay
/// at least this far apart, so yt-dlp never hits YouTube for both at once.
const PROBE_GAP: Duration = Duration::from_secs(120);

/// A turn nobody claimed within this long lapses, so a channel that stopped
/// probing (priority switched off) cannot hold the other back.
const TURN_EXPIRES: Duration = Duration::from_secs(300);

/// Probe spacing across channels. A channel held back by the gap gets the
/// next turn, so a channel probing every tick (rescue mode) cannot starve the
/// other.
#[derive(Default)]
struct ProbeTurns {
    last: Option<(Instant, String)>,
    waiting: Option<(Instant, String)>,
}

impl ProbeTurns {
    /// Whether `channel_id` may run yt-dlp now; records the probe when it may.
    fn claim(&mut self, channel_id: &str, now: Instant) -> bool {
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
    fn note(&mut self, channel_id: &str, now: Instant) {
        self.last = Some((now, channel_id.to_string()));
    }
}

static PROBE_TURNS: Mutex<Option<ProbeTurns>> = Mutex::new(None);

fn with_probe_turns<T>(f: impl FnOnce(&mut ProbeTurns) -> T) -> T {
    let mut guard = PROBE_TURNS.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(ProbeTurns::default))
}

fn last_safety_probe(target: &YoutubeTarget) -> Option<(Duration, Option<SourceStatus>)> {
    let guard = SAFETY_PROBES.lock().unwrap_or_else(|e| e.into_inner());
    let (at, status) = guard.as_ref()?.get(target)?;
    Some((at.elapsed(), status.clone()))
}

fn record_safety_probe(target: &YoutubeTarget, status: Option<SourceStatus>) {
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
async fn index_rows(
    cfg: &crate::config::Config,
    channel_id: &str,
    max_age: Option<Duration>,
) -> Result<(Vec<StreamItem>, HashSet<String>), String> {
    let has_holodex_key = cfg
        .holodex_api_key
        .as_deref()
        .is_some_and(|key| !key.trim().is_empty());
    let holodex = if has_holodex_key {
        get_holodex_streams(vec![channel_id.to_string()], false)
            .await
            .map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };
    let holodex_ids = holodex.iter().map(|s| s.id.clone()).collect();
    let streams = with_discovered_rows(channel_id, holodex);
    let streams = super::youtube_data::apply_youtube_overlay_within(streams, max_age).await;
    Ok((streams, holodex_ids))
}

async fn index_status(
    cfg: &crate::config::Config,
    target: &YoutubeTarget,
    max_age: Option<Duration>,
) -> Result<(IndexView, YoutubeChannelStatus), String> {
    if let Some(video_id) = target.video_id() {
        let videos = super::youtube_data::videos_within(
            &cfg.youtube_api_keys(),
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
        let status = match super::youtube_data::classify(video) {
            super::youtube_data::YtLiveState::Live { .. } => YoutubeChannelStatus {
                is_live: true,
                title: Some(video.snippet.title.clone()),
                video_id: Some(video.id.clone()),
                ..Default::default()
            },
            super::youtube_data::YtLiveState::Upcoming { scheduled, .. } => YoutubeChannelStatus {
                title: Some(video.snippet.title.clone()),
                video_id: Some(video.id.clone()),
                scheduled_start: scheduled
                    .as_deref()
                    .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
                    .map(|value| value.with_timezone(&Local)),
                ..Default::default()
            },
            super::youtube_data::YtLiveState::Ended | super::youtube_data::YtLiveState::Vod => {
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
    let status = select_holodex_channel_status(target.channel_id(), &streams);
    let answered = streams
        .iter()
        .any(|stream| stream.channel.id == target.channel_id() && holodex_ids.contains(&stream.id));
    let view = if status.is_live {
        IndexView::Live
    } else if answered {
        IndexView::Upcoming
    } else {
        IndexView::NoAnswer
    };
    Ok((view, status))
}

fn youtube_channel_status_from_probe(
    is_live: bool,
    topic: Option<String>,
    title: Option<String>,
    scheduled_start: Option<DateTime<Local>>,
    video_id: Option<String>,
) -> YoutubeChannelStatus {
    YoutubeChannelStatus {
        is_live,
        topic,
        title,
        scheduled_start,
        video_id,
    }
}

/// Channel status without a playable URL.
///
/// In index mode this is an index read, cheap enough for the WebUI poller.
/// In rescue mode it takes the same yt-dlp path as the monitor loop so the
/// dashboard cannot disagree about live/upcoming.
pub async fn get_youtube_channel_status(
    channel_id: &str,
) -> Result<YoutubeChannelStatus, Box<dyn Error>> {
    let cfg = Arc::new(load_config().await?);
    Youtube::new(YoutubeTarget::new(channel_id, None)?, cfg)
        .metadata()
        .await
}

pub(crate) async fn get_youtube_target_metadata(
    cfg: &crate::config::Config,
) -> Result<YoutubeChannelStatus, Box<dyn Error>> {
    Youtube::new(YoutubeTarget::configured(cfg)?, Arc::new(cfg.clone()))
        .metadata()
        .await
}

/// The watch poller reuses `videos.list` answers the channel list fetched less
/// than this ago, so following a whole roster stays at one call per poll
/// instead of one per channel.
const WATCH_FRESH_FOR: Duration = Duration::from_secs(90);

/// Live items for the QQ watch list: the whole watched roster in one index
/// read.
///
/// [`index_rows`] answers for the channel being relayed; this covers channels
/// that are only watched, so a go-live signal no longer waits for a relay.
/// Holodex marks a scheduled stream `live` at the planned clock; only a
/// non-empty `start_actual` (`videos.list` actualStartTime) is a go-live.
/// `Err` means no source could answer at all, which lets the caller keep its
/// last items instead of reading silence as "offline".
pub async fn watch_live_rows(channel_ids: &[String]) -> Result<Vec<StreamItem>, String> {
    let wanted = watch_roster(channel_ids);
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let cfg = load_config().await.map_err(|e| e.to_string())?;
    let has_holodex_key = cfg
        .holodex_api_key
        .as_deref()
        .is_some_and(|key| !key.trim().is_empty());
    if !has_holodex_key && !super::youtube_data::youtube_configured(&cfg) {
        return Err("没有可用的开播数据源".to_string());
    }
    let streams = if has_holodex_key {
        get_holodex_streams(wanted.clone(), false)
            .await
            .map_err(|e| e.to_string())?
    } else {
        Vec::new()
    };
    let streams = super::youtube_discovery::merge_discovered(streams);
    let streams =
        super::youtube_data::apply_youtube_overlay_within(streams, Some(WATCH_FRESH_FOR)).await;
    Ok(keep_watch_live(streams, &wanted))
}

/// Live items already confirmed in the YouTube index, with no Holodex call.
///
/// The Channels list rebuilds from this store as soon as `actualStartTime`
/// appears; the watch poller reads the same answers instead of waiting out
/// its own interval. An empty result is "the store has no live row", not a
/// failed fetch.
pub fn watch_live_from_index(channel_ids: &[String]) -> Vec<StreamItem> {
    let wanted = watch_roster(channel_ids);
    if wanted.is_empty() {
        return Vec::new();
    }
    let streams = super::youtube_index::confirmed_live()
        .iter()
        .filter_map(super::youtube_data::live_stream_item)
        .collect();
    keep_watch_live(streams, &wanted)
}

fn watch_roster(channel_ids: &[String]) -> Vec<String> {
    let mut wanted: Vec<String> = channel_ids
        .iter()
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
        .collect();
    wanted.sort();
    wanted.dedup();
    wanted
}

fn keep_watch_live(streams: Vec<StreamItem>, wanted: &[String]) -> Vec<StreamItem> {
    let roster: HashSet<&str> = wanted.iter().map(String::as_str).collect();
    streams
        .into_iter()
        .filter(|item| {
            item.status == "live"
                && roster.contains(item.channel.id.as_str())
                && item
                    .start_actual
                    .as_deref()
                    .is_some_and(|start| !start.trim().is_empty())
        })
        .collect()
}

/// Stream items plus this channel's streams found by RSS discovery.
fn with_discovered_rows(channel_id: &str, streams: Vec<StreamItem>) -> Vec<StreamItem> {
    super::youtube_discovery::merge_discovered(streams)
        .into_iter()
        .filter(|s| s.channel.id == channel_id)
        .collect()
}

fn warning_metadata_needs_confirmation(
    status: &YoutubeChannelStatus,
    held_episode: Option<&str>,
) -> bool {
    !status.is_live
        || matches!(
            (held_episode.filter(|id| !id.is_empty()), status.video_id.as_deref().filter(|id| !id.is_empty())),
            (Some(old), Some(observed)) if old != observed
        )
}

/// Keep the ID returned by the actual live confirmation. A stale index item
/// must not label a current URL as a different (possibly older) episode.
fn confirmed_index_status(status: YoutubeChannelStatus, confirmed: SourceStatus) -> SourceStatus {
    let same_video = matches!((status.video_id.as_deref(), confirmed.video_id.as_deref()), (Some(expected), Some(observed)) if expected == observed);
    SourceStatus {
        topic: confirmed
            .topic
            .or_else(|| same_video.then_some(status.topic).flatten()),
        title: confirmed
            .title
            .or_else(|| same_video.then_some(status.title).flatten()),
        ..confirmed
    }
}

/// yt-dlp does not supply Holodex's game/topic. Look it up separately for area
/// correction without making Holodex a live-status gate when that is disabled.
pub(crate) async fn get_youtube_area_topic(
    channel_id: &str,
    video_id: Option<&str>,
) -> Option<String> {
    let video_id = video_id.filter(|id| !id.is_empty())?;
    let cfg = load_config().await.ok()?;
    cfg.holodex_api_key
        .as_deref()
        .filter(|key| !key.is_empty())?;

    let streams = match tokio::time::timeout(
        Duration::from_secs(5),
        get_holodex_streams(vec![channel_id.to_string()], false),
    )
    .await
    {
        Ok(Ok(streams)) => streams,
        Ok(Err(error)) => {
            tracing::debug!("弹幕分区补充游戏信息失败：{}", error);
            return None;
        }
        Err(_) => {
            tracing::debug!("弹幕分区补充游戏信息超时，使用已获取的标题");
            return None;
        }
    };
    youtube_area_topic_for_video(channel_id, video_id, &streams)
}

fn youtube_area_topic_for_video(
    channel_id: &str,
    video_id: &str,
    streams: &[StreamItem],
) -> Option<String> {
    streams
        .iter()
        .find(|stream| {
            stream.id == video_id
                && stream.channel.id == channel_id
                && stream.stream_type != "placeholder"
                && matches!(stream.status.as_str(), "live" | "upcoming")
        })?
        .topic_id
        .clone()
        .filter(|topic| !topic.trim().is_empty())
}

pub async fn get_youtube_status(channel_id: &str) -> Result<SourceStatus, Box<dyn Error>> {
    let cfg = Arc::new(load_config().await?);
    // A dashboard-selected episode is authoritative for this channel; do not
    // resolve its metadata through the channel-level /live endpoint again.
    let target =
        if cfg.youtube.channel_id.trim() == channel_id.trim() && cfg.youtube.video_id.is_some() {
            YoutubeTarget::configured(&cfg)?
        } else {
            YoutubeTarget::new(channel_id, None)?
        };
    Youtube::new(target, cfg).status(Probe::Now).await
}

async fn observe_youtube_status(
    cfg: &crate::config::Config,
    target: &YoutubeTarget,
    probe: Probe,
    defer_confirmation: bool,
) -> Result<(SourceStatus, bool), Box<dyn Error>> {
    let channel_id = target.channel_id();

    // The error is reduced to a String inside `index_rows`: Box<dyn Error> is
    // not Send, and held across the awaits below it would make this whole
    // future unspawnable.
    let (view, status) = match monitor_mode(cfg) {
        MonitorMode::Rescue => {
            tracing::debug!("yt-dlp 兜底模式，直接查询 {}", channel_id);
            (IndexView::Unavailable, YoutubeChannelStatus::default())
        }
        MonitorMode::Index => match index_status(cfg, target, overlay_max_age(probe)).await {
            Ok(observed) => observed,
            Err(e) => {
                tracing::error!("Holodex 接口失败，改用 yt-dlp：{e}");
                (IndexView::Unavailable, YoutubeChannelStatus::default())
            }
        },
    };

    if view == IndexView::Offline {
        drop_skipped_live_if_stale(channel_id, view, None);
        return Ok((SourceStatus::OFFLINE, false));
    }

    let last_probe = match probe {
        Probe::Throttled => last_safety_probe(target),
        Probe::Now | Probe::Always | Probe::Refetch => None,
    };
    let index_answer = |status: YoutubeChannelStatus| SourceStatus {
        is_live: false,
        topic: status.topic,
        title: status.title,
        m3u8_url: None,
        start_time: status.scheduled_start,
        video_id: status.video_id,
    };

    if skip_reuse(
        view,
        probe,
        skipped_video(channel_id).as_deref(),
        status.video_id.as_deref(),
    ) {
        return Ok((
            SourceStatus {
                is_live: true,
                topic: status.topic,
                title: status.title,
                m3u8_url: None,
                start_time: None,
                video_id: status.video_id,
            },
            defer_confirmation,
        ));
    }
    drop_skipped_live_if_stale(channel_id, view, status.video_id.as_deref());

    let mut action = decide_monitor_action(view, probe, last_probe.as_ref().map(|(age, _)| *age));
    if action == MonitorAction::YtDlp {
        let now = Instant::now();
        if probe == Probe::Throttled {
            if !with_probe_turns(|turns| turns.claim(channel_id, now)) {
                // Another channel was probed within 2 min: answer from the
                // index or the last probe, and probe on a later tick.
                tracing::debug!("yt-dlp 探测 {} 延后：另一频道 2 分钟内刚探测过", channel_id);
                action = MonitorAction::IndexAnswer;
            }
        } else {
            with_probe_turns(|turns| turns.note(channel_id, now));
        }
    }
    match action {
        MonitorAction::ConfirmLive if defer_confirmation => {
            return Ok((
                SourceStatus {
                    is_live: true,
                    topic: status.topic,
                    title: status.title,
                    m3u8_url: None,
                    start_time: None,
                    video_id: status.video_id,
                },
                true,
            ));
        }
        MonitorAction::ConfirmLive => {
            // The index knows the stream; yt-dlp resolves the playable URL and
            // has the final say on whether it is actually live.
            let playback_target = target.for_video(status.video_id.as_deref())?;
            let confirmed = get_status_with_yt_dlp(&playback_target, cfg).await?;
            Ok(confirmed_index_status(status, confirmed))
        }
        MonitorAction::IndexAnswer => match view {
            IndexView::Upcoming => Ok(index_answer(status)),
            // Between safety probes with nothing listed, repeat the last
            // probe's answer.
            _ => Ok(last_probe
                .and_then(|(_, status)| status)
                .unwrap_or(SourceStatus {
                    is_live: false,
                    topic: None,
                    title: None,
                    m3u8_url: None,
                    start_time: None,
                    video_id: None,
                })),
        },
        MonitorAction::YtDlp => {
            if view != IndexView::Unavailable {
                tracing::debug!("yt-dlp 安全探测 {} ({:?})", channel_id, view);
            }
            // Recorded before running, so a failing yt-dlp is not retried
            // every tick.
            if probe == Probe::Throttled {
                record_safety_probe(target, None);
            }
            let probed = get_status_with_yt_dlp(target, cfg).await?;
            let SourceStatus {
                is_live,
                title,
                m3u8_url,
                start_time,
                video_id,
                ..
            } = probed;
            let result = if !is_live && view == IndexView::Upcoming {
                // YouTube's schedule for the listed stream beats yt-dlp's
                // rounded "begins in N hours".
                index_answer(status)
            } else {
                SourceStatus {
                    is_live,
                    topic: None,
                    title,
                    m3u8_url,
                    start_time,
                    video_id,
                }
            };
            if probe == Probe::Throttled {
                record_safety_probe(target, Some(result.clone()));
            }
            Ok(result)
        }
    }
    .map(|status| (status, false))
}

/// yt-dlp's own words for a channel that is offline or whose stream has
/// ended or not started. Scheduled starts are matched earlier by the
/// begin-in regexes.
///
/// Every offline/scheduled wording lives in `YT_DLP_NOT_LIVE_WORDING`.
/// "The channel is not currently live" is yt-dlp's own `UserNotLive` message
/// (yt_dlp/utils/_utils.py), raised by the `youtube:tab` extractor for a
/// channel's /live tab. The others are YouTube's playability reasons, which
/// yt-dlp passes through verbatim (`raise_no_formats(reason)`).
fn yt_dlp_says_offline(stderr: &str) -> bool {
    YT_DLP_NOT_LIVE_WORDING
        .iter()
        .any(|marker| stderr.contains(marker))
}

/// See `yt_dlp_says_offline`.
const YT_DLP_NOT_LIVE_WORDING: &[&str] = &[
    "is not currently live",
    "This live event will begin",
    "This live event has ended",
    "Premieres in",
    "Premiere will begin",
];

async fn get_status_with_yt_dlp(
    target: &YoutubeTarget,
    cfg: &crate::config::Config,
) -> Result<SourceStatus, Box<dyn Error>> {
    let command = playback_command(&get_yt_dlp_command(), target, &cfg.youtube);
    let output = super::youtube_cookies::run(
        command,
        cfg.youtube.cookies_from_browser.clone(),
        YT_DLP_TIMEOUT,
    )
    .await?;
    playback_status(
        &output.stdout,
        &output.stderr,
        output.status.success(),
        target,
    )
    .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn exact_video_survives_real_command_resolution_and_refetch() {
        const CHILD: &str = "BILISTREAM_EXACT_VIDEO_COMMAND_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "plugins::youtube::tests::exact_video_survives_real_command_resolution_and_refetch", "--nocapture"])
                .env(CHILD, "1").output().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let directory =
            std::env::temp_dir().join(format!("bilistream-exact-video-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let executable = directory.join("yt-dlp");
        std::fs::write(
            &executable,
            include_str!("../../tests/fixtures/youtube-target/yt-dlp.py"),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let calls = directory.join("calls.jsonl");
        std::env::set_var(
            "PATH",
            format!(
                "{}:{}",
                directory.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        );
        std::env::set_var("BILISTREAM_TEST_YOUTUBE_CALLS", &calls);
        let mut cfg = crate::test_support::config("exact-video", 0);
        cfg.cluster.enabled = false;
        cfg.youtube.channel_id = "UCexample".into();
        cfg.youtube.video_id = Some("4s6dVkahNzM".into());
        crate::storage::write_document("config.json", &cfg).unwrap();
        let cfg = load_config().await.unwrap();
        let ordinary = get_youtube_status("UCexample").await.unwrap();
        assert_eq!(
            ordinary.video_id.as_deref(),
            cfg.youtube.video_id.as_deref()
        );
        let client = Youtube::new(
            YoutubeTarget::configured(&cfg).unwrap(),
            Arc::new(cfg.clone()),
        );
        let selected = client.get_status().await.unwrap();
        assert_eq!(
            selected.video_id.as_deref(),
            cfg.youtube.video_id.as_deref()
        );
        assert_eq!(
            selected.title,
            cfg.youtube
                .video_id
                .as_ref()
                .map(|id| format!("source {id}"))
        );
        let resolved = client
            .resolve_status(SourceStatus {
                title: Some("stale title".into()),
                m3u8_url: None,
                ..selected.clone()
            })
            .await
            .unwrap();
        assert_eq!(resolved.title, selected.title);
        assert_eq!(resolved.video_id, selected.video_id);
        let refreshed = client
            .get_status_refetch(selected.video_id.as_deref())
            .await
            .unwrap();
        assert_eq!(refreshed.video_id, selected.video_id);
        let requests = || -> Vec<Vec<String>> {
            std::fs::read_to_string(&calls)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        };
        let recorded = requests();
        assert_eq!(recorded.len(), 4);
        let requested_url = |request: &[String]| {
            request
                .iter()
                .find(|argument| argument.starts_with("https://www.youtube.com/"))
                .unwrap()
                .clone()
        };
        for request in &recorded {
            assert_eq!(
                requested_url(request),
                format!(
                    "https://www.youtube.com/watch?v={}",
                    cfg.youtube.video_id.as_ref().unwrap()
                )
            );
        }
        for mode in ["wrong_video", "wrong_channel", "error"] {
            std::env::set_var("BILISTREAM_TEST_YOUTUBE_MODE", mode);
            assert!(
                client
                    .get_status_refetch(selected.video_id.as_deref())
                    .await
                    .is_err(),
                "{mode}"
            );
        }
        std::env::set_var("BILISTREAM_TEST_YOUTUBE_MODE", "archive");
        assert!(!client.get_status_refetch(None).await.unwrap().is_live);
        let ended = |id: &str| super::super::youtube_data::YtVideo {
            id: id.into(),
            snippet: super::super::youtube_data::YtSnippet {
                channel_id: "UCexample".into(),
                ..Default::default()
            },
            content_details: None,
            live_streaming_details: Some(super::super::youtube_data::YtLiveDetails {
                actual_start_time: Some("2026-11-21T01:30:06Z".into()),
                actual_end_time: Some("2026-11-21T13:01:34Z".into()),
                ..Default::default()
            }),
        };
        super::super::youtube_index::record_for_test(
            &["SM4HBbF7kBY".into()],
            vec![ended("SM4HBbF7kBY")],
        );
        assert!(client
            .get_status_refetch(Some("SM4HBbF7kBY"))
            .await
            .is_err());
        super::super::youtube_index::record_for_test(
            &["4s6dVkahNzM".into()],
            vec![ended("4s6dVkahNzM")],
        );
        let before = requests().len();
        assert!(!client.get_status_refetch(None).await.unwrap().is_live);
        assert_eq!(requests().len(), before);
        let mut wrong_channel = ended("4s6dVkahNzM");
        wrong_channel.snippet.channel_id = "UCother".into();
        super::super::youtube_index::record_for_test(&["4s6dVkahNzM".into()], vec![wrong_channel]);
        assert!(client.get_status_refetch(None).await.is_err());
        assert!(client
            .resolve_status(SourceStatus {
                video_id: Some("SM4HBbF7kBY".into()),
                ..selected
            })
            .await
            .is_err());
        assert_eq!(requests().len(), before);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn priority_probe_uses_listed_video_then_falls_back_when_stale() {
        const CHILD: &str = "BILISTREAM_PRIORITY_VIDEO_COMMAND_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "plugins::youtube::tests::priority_probe_uses_listed_video_then_falls_back_when_stale",
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }

        use std::os::unix::fs::PermissionsExt;
        let directory =
            std::env::temp_dir().join(format!("bilistream-priority-video-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let executable = directory.join("yt-dlp");
        std::fs::write(
            &executable,
            include_str!("../../tests/fixtures/youtube-target/yt-dlp.py"),
        )
        .unwrap();
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o700)).unwrap();
        let calls = directory.join("calls.jsonl");
        std::env::set_var(
            "PATH",
            format!(
                "{}:{}",
                directory.display(),
                std::env::var("PATH").unwrap_or_default()
            ),
        );
        std::env::set_var("BILISTREAM_TEST_YOUTUBE_CALLS", &calls);
        std::env::set_var("BILISTREAM_TEST_YOUTUBE_MODE", "correct");

        let mut cfg = crate::test_support::config("priority-video", 0);
        cfg.cluster.enabled = false;
        cfg.youtube.channel_id = "UCexample".into();
        cfg.youtube.video_id = None;
        crate::storage::write_document("config.json", &cfg).unwrap();
        let cfg = Arc::new(load_config().await.unwrap());
        let client = Youtube::new(YoutubeTarget::new("UCexample", None).unwrap(), cfg);
        let listed = client
            .get_priority_status_ytdlp(Some("ListedVid01"))
            .await
            .unwrap();
        assert!(listed.is_live);
        assert_eq!(listed.video_id.as_deref(), Some("ListedVid01"));

        let read_requests = || -> Vec<Vec<String>> {
            std::fs::read_to_string(&calls)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        };
        let requested_url = |request: &[String]| {
            request
                .iter()
                .find(|argument| argument.starts_with("https://www.youtube.com/"))
                .unwrap()
                .clone()
        };
        assert_eq!(read_requests().len(), 1);
        assert_eq!(
            requested_url(&read_requests()[0]),
            "https://www.youtube.com/watch?v=ListedVid01"
        );

        std::env::set_var("BILISTREAM_TEST_YOUTUBE_MODE", "selected_error");
        let fallback = client
            .get_priority_status_ytdlp(Some("ListedVid01"))
            .await
            .unwrap();
        assert!(fallback.is_live);
        let requests = read_requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(
            requested_url(&requests[1]),
            "https://www.youtube.com/watch?v=ListedVid01"
        );
        assert_eq!(
            requested_url(&requests[2]),
            "https://www.youtube.com/channel/UCexample/live"
        );

        std::env::set_var("BILISTREAM_TEST_YOUTUBE_MODE", "correct");
        let pinned = Youtube::new(
            YoutubeTarget::new("UCexample", Some("PinnedVid01")).unwrap(),
            Arc::clone(&client.config),
        )
        .get_priority_status_ytdlp(Some("ListedVid01"))
        .await
        .unwrap();
        assert_eq!(pinned.video_id.as_deref(), Some("PinnedVid01"));
        let requests = read_requests();
        assert_eq!(requests.len(), 4);
        assert_eq!(
            requested_url(&requests[3]),
            "https://www.youtube.com/watch?v=PinnedVid01"
        );
        let unlisted = client.get_priority_status_ytdlp(None).await.unwrap();
        assert!(unlisted.is_live);
        let requests = read_requests();
        assert_eq!(requests.len(), 5);
        assert_eq!(
            requested_url(&requests[4]),
            "https://www.youtube.com/channel/UCexample/live"
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn youtube_extractor_args_include_the_web_embedded_player_client() {
        let mut command = Command::new("yt-dlp");
        add_youtube_extractor_args(&mut command);
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "--extractor-args",
                "youtube:formats=duplicate;player-client=default,web_embedded"
            ]
        );
    }

    #[test]
    fn deno_runtime_is_passed_only_when_a_path_is_configured() {
        let mut command = Command::new("yt-dlp");
        apply_deno_js_runtime(&mut command, &Some("/opt/deno".into()));
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, ["--js-runtimes", "deno:/opt/deno"]);

        let mut command = Command::new("yt-dlp");
        apply_deno_js_runtime(&mut command, &None);
        assert!(command.get_args().next().is_none());

        let mut command = Command::new("yt-dlp");
        apply_deno_js_runtime(&mut command, &Some(String::new()));
        assert!(command.get_args().next().is_none());
    }

    #[test]
    fn live_confirmation_keeps_the_actual_id_instead_of_a_stale_index_id() {
        let index = YoutubeChannelStatus {
            is_live: true,
            title: Some("index title".into()),
            video_id: Some("old-index-id".into()),
            ..Default::default()
        };
        let fresh = confirmed_index_status(
            index.clone(),
            SourceStatus {
                is_live: true,
                topic: None,
                title: None,
                m3u8_url: Some("https://example.invalid/live.m3u8".into()),
                start_time: None,
                video_id: Some("fresh-id".into()),
            },
        );
        assert_eq!(fresh.video_id.as_deref(), Some("fresh-id"));
        assert!(fresh.title.is_none());
        assert!(fresh.topic.is_none());
        let missing = confirmed_index_status(
            index,
            SourceStatus {
                is_live: true,
                topic: None,
                title: None,
                m3u8_url: Some("https://example.invalid/live.m3u8".into()),
                start_time: None,
                video_id: None,
            },
        );
        assert!(
            missing.video_id.is_none(),
            "missing proof must not fall back to an unrelated index ID"
        );
    }

    #[test]
    fn a_live_index_row_cannot_erase_an_authoritative_upcoming_response() {
        let index = YoutubeChannelStatus {
            is_live: true,
            video_id: Some("old-index-id".into()),
            ..Default::default()
        };
        let schedule = Local::now() + chrono::Duration::minutes(5);
        let upcoming = confirmed_index_status(
            index,
            SourceStatus {
                is_live: false,
                topic: None,
                title: None,
                m3u8_url: None,
                start_time: Some(schedule),
                video_id: None,
            },
        );
        assert!(!upcoming.is_live);
        assert_eq!(upcoming.start_time, Some(schedule));
        assert!(upcoming.video_id.is_none());
    }

    #[test]
    fn a_changed_or_offline_warning_index_answer_needs_source_confirmation() {
        let same = YoutubeChannelStatus {
            is_live: true,
            video_id: Some("current-id".into()),
            ..Default::default()
        };
        assert!(!warning_metadata_needs_confirmation(
            &same,
            Some("current-id")
        ));
        let mut changed = same.clone();
        changed.video_id = Some("older-cached-id".into());
        assert!(warning_metadata_needs_confirmation(
            &changed,
            Some("current-id")
        ));
        changed.video_id = Some("new-id".into());
        assert!(warning_metadata_needs_confirmation(
            &changed,
            Some("current-id")
        ));
        changed.video_id = None;
        assert!(!warning_metadata_needs_confirmation(
            &changed,
            Some("current-id")
        ));
        changed.is_live = false;
        assert!(warning_metadata_needs_confirmation(
            &changed,
            Some("current-id")
        ));
    }
    use crate::plugins::stream_item::StreamChannel;

    #[test]
    fn index_mode_needs_the_switch_off_and_some_key() {
        use MonitorMode::{Index, Rescue};
        assert_eq!(monitor_mode_for(false, true, true), Rescue);
        assert_eq!(monitor_mode_for(true, false, false), Rescue);
        assert_eq!(monitor_mode_for(true, true, false), Index);
        assert_eq!(monitor_mode_for(true, false, true), Index);
    }

    #[test]
    fn probes_of_two_channels_stay_two_minutes_apart_and_take_turns() {
        let t0 = Instant::now();
        let at = |secs: u64| t0 + Duration::from_secs(secs);
        let mut turns = ProbeTurns::default();
        assert!(turns.claim("target", at(0)));
        assert!(
            !turns.claim("priority", at(60)),
            "within 2 min of the target"
        );
        assert!(
            !turns.claim("target", at(120)),
            "priority waited, so it goes next"
        );
        assert!(turns.claim("priority", at(120)));
        assert!(!turns.claim("target", at(180)));
        assert!(turns.claim("target", at(240)), "its turn after the gap");

        let mut turns = ProbeTurns::default();
        assert!(turns.claim("target", at(0)));
        assert!(!turns.claim("priority", at(30)));
        // Priority switched off and never came back for its turn.
        assert!(!turns.claim("target", at(200)));
        assert!(turns.claim("target", at(330)), "an unclaimed turn lapses");

        let mut turns = ProbeTurns::default();
        turns.note("priority", at(0));
        assert!(!turns.claim("target", at(100)), "a forced probe counts too");
        assert!(turns.claim("target", at(400)));
    }

    #[test]
    fn monitor_actions_follow_the_decision_table() {
        use IndexView::*;
        use MonitorAction::*;
        let fresh = Some(Duration::from_secs(60));
        let stale = Some(SAFETY_PROBE_INTERVAL);
        let cases = [
            (Unavailable, Probe::Throttled, fresh, YtDlp),
            (Unavailable, Probe::Now, None, YtDlp),
            (Live, Probe::Throttled, fresh, ConfirmLive),
            (Live, Probe::Now, None, ConfirmLive),
            (Upcoming, Probe::Now, None, IndexAnswer),
            (NoAnswer, Probe::Now, None, YtDlp),
            (Upcoming, Probe::Throttled, fresh, IndexAnswer),
            (NoAnswer, Probe::Throttled, fresh, IndexAnswer),
            (Upcoming, Probe::Throttled, stale, YtDlp),
            (NoAnswer, Probe::Throttled, stale, YtDlp),
            (NoAnswer, Probe::Throttled, None, YtDlp),
            (Upcoming, Probe::Always, None, YtDlp),
            (NoAnswer, Probe::Always, None, YtDlp),
            (Live, Probe::Always, None, ConfirmLive),
        ];
        for (view, probe, age, expected) in cases {
            assert_eq!(
                decide_monitor_action(view, probe, age),
                expected,
                "{view:?} {probe:?} {age:?}"
            );
        }
    }

    #[test]
    fn a_dropped_stream_only_reaches_its_own_channels_monitor() {
        let live = |id: &str, channel: &str| StreamItem {
            id: id.to_string(),
            title: String::new(),
            stream_type: "stream".to_string(),
            topic_id: None,
            published_at: None,
            available_at: None,
            status: "live".to_string(),
            start_scheduled: None,
            start_actual: Some("2026-09-25T10:00:00Z".to_string()),
            live_viewers: None,
            channel: StreamChannel {
                id: channel.to_string(),
                ..Default::default()
            },
            link: None,
            thumbnail: None,
            placeholder_type: None,
            yt_confirmed: true,
            is_premiere: false,
        };
        super::super::youtube_data::remember_live_for_test(live("drop-a", "UCdropA"));
        super::super::youtube_data::remember_live_for_test(live("drop-b", "UCdropB"));

        // Holodex sent nothing for A during the outage: A's stream is back as live.
        let items = with_discovered_rows("UCdropA", Vec::new());
        let ids: Vec<&str> = items.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids, vec!["drop-a"]);
        assert!(select_holodex_channel_status("UCdropA", &items).is_live);

        // After a switch to C, neither dropped stream touches C's view.
        assert!(with_discovered_rows("UCdropC", Vec::new()).is_empty());
    }

    #[test]
    fn one_off_checks_cap_answer_age_and_the_monitor_loop_does_not() {
        assert_eq!(overlay_max_age(Probe::Now), Some(Duration::from_secs(15)));
        assert_eq!(overlay_max_age(Probe::Throttled), None);
    }

    #[test]
    fn only_a_monitored_configured_channel_counts() {
        let mut cfg: crate::config::Config = serde_json::from_value(serde_json::json!({
            "auto_cover": false, "enable_anti_collision": false, "interval": 15,
            "bililive": { "enable_danmaku_command": false, "room": 1, "bili_rtmp_url": "", "bili_rtmp_key": "" },
            "youtube": {}, "twitch": {}, "enable_lol_monitor": false, "anti_collision_list": {}
        }))
        .unwrap();
        cfg.youtube.channel_id = "UCtarget".to_string();
        cfg.youtube.enable_monitor = true;
        assert_eq!(
            monitored_channels(&cfg),
            HashSet::from(["UCtarget".to_string()])
        );
        cfg.youtube.enable_monitor = false;
        assert!(monitored_channels(&cfg).is_empty(), "monitor off");
        cfg.youtube.enable_monitor = true;
        cfg.youtube.channel_id.clear();
        assert!(monitored_channels(&cfg).is_empty(), "no channel");
        cfg.priority_channel.youtube_channel_id = "UCpriority".to_string();
        cfg.priority_channel.enabled = true;
        cfg.priority_channel.auto_restart = true;
        assert_eq!(
            monitored_channels(&cfg),
            HashSet::from(["UCpriority".to_string()]),
            "priority switching on"
        );
        cfg.priority_channel.auto_restart = false;
        assert!(
            monitored_channels(&cfg).is_empty(),
            "priority switching off"
        );
    }

    #[test]
    fn a_wake_reaches_only_its_own_channel_once() {
        wake_monitor("UCwakeA");
        assert!(!take_monitor_wake("UCwakeB"));
        assert!(take_monitor_wake("UCwakeA"));
        assert!(!take_monitor_wake("UCwakeA"), "taking it clears it");
    }

    #[test]
    fn an_index_go_live_is_taken_once() {
        let _ = take_index_live();
        note_index_live();
        note_index_live();
        assert!(take_index_live());
        assert!(!take_index_live(), "taking it clears it");
    }

    #[test]
    fn watch_rows_from_the_index_need_an_actual_start_on_the_roster() {
        use crate::plugins::youtube_data::{YtLiveDetails, YtSnippet, YtVideo};

        let _ = take_index_live();
        let channel = "UCwatchIndexLive01";
        let id = "watchIndexLiveVid1";
        let asked = [id.to_string()];
        let upcoming = YtVideo {
            id: id.to_string(),
            snippet: YtSnippet {
                title: "歌枠".to_string(),
                channel_id: channel.to_string(),
            },
            live_streaming_details: Some(YtLiveDetails {
                scheduled_start_time: Some("2026-10-26T13:00:00Z".to_string()),
                ..YtLiveDetails::default()
            }),
            content_details: None,
        };
        crate::plugins::youtube_index::record_for_test(&asked, vec![upcoming.clone()]);
        assert!(
            watch_live_from_index(&[channel.to_string()]).is_empty(),
            "a waiting room is not a go-live"
        );
        assert!(!take_index_live());

        let mut live = upcoming;
        live.live_streaming_details
            .as_mut()
            .expect("details")
            .actual_start_time = Some("2026-10-26T13:05:00Z".to_string());
        crate::plugins::youtube_index::record_for_test(&asked, vec![live]);
        assert!(
            take_index_live(),
            "any channel going live wakes the watch poller"
        );
        let rows = watch_live_from_index(&[channel.to_string()]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, id);
        assert_eq!(
            rows[0].start_actual.as_deref(),
            Some("2026-10-26T13:05:00Z")
        );
        assert!(
            watch_live_from_index(&["UCnotOnTheRoster".to_string()]).is_empty(),
            "other channels stay off this roster"
        );
        crate::plugins::youtube_index::clear();
    }

    #[test]
    fn a_skipped_live_id_is_reused_until_it_changes() {
        use IndexView::*;
        let cases = [
            (Live, Probe::Throttled, Some("v1"), Some("v1"), true),
            (Live, Probe::Throttled, Some("v1"), Some("v2"), false),
            (Live, Probe::Throttled, None, Some("v1"), false),
            (Live, Probe::Throttled, None, None, false),
            (Live, Probe::Throttled, Some("v1"), None, false),
            (Live, Probe::Now, Some("v1"), Some("v1"), false),
            (Upcoming, Probe::Throttled, Some("v1"), Some("v1"), false),
            (NoAnswer, Probe::Throttled, Some("v1"), Some("v1"), false),
            (Unavailable, Probe::Throttled, Some("v1"), Some("v1"), false),
        ];
        for (view, probe, marked, video_id, expected) in cases {
            assert_eq!(
                skip_reuse(view, probe, marked, video_id),
                expected,
                "{view:?} {probe:?} {marked:?} {video_id:?}"
            );
        }

        mark_skipped_live("UCskip-stale", "vid-a");
        drop_skipped_live_if_stale("UCskip-stale", IndexView::Live, Some("vid-a"));
        assert_eq!(skipped_video("UCskip-stale").as_deref(), Some("vid-a"));
        drop_skipped_live_if_stale("UCskip-stale", IndexView::Live, Some("vid-b"));
        assert!(skipped_video("UCskip-stale").is_none(), "new id drops it");

        mark_skipped_live("UCskip-ended", "vid-a");
        drop_skipped_live_if_stale("UCskip-ended", IndexView::Upcoming, Some("vid-a"));
        assert!(skipped_video("UCskip-ended").is_none(), "not live drops it");
        assert!(!clear_skipped_live("UCskip-ended"));
    }

    #[test]
    fn a_probe_that_finds_live_is_not_reused() {
        let offline: SourceStatus = SourceStatus {
            is_live: false,
            topic: None,
            title: Some("t".to_string()),
            m3u8_url: None,
            start_time: None,
            video_id: None,
        };
        let offline_target = YoutubeTarget::new("UCprobe-offline", None).unwrap();
        record_safety_probe(&offline_target, Some(offline.clone()));
        let (age, cached) = last_safety_probe(&offline_target).unwrap();
        assert!(age < SAFETY_PROBE_INTERVAL);
        assert_eq!(cached, Some(offline));

        let live_target = YoutubeTarget::new("UCprobe-live", None).unwrap();
        record_safety_probe(&live_target, None);
        let live: SourceStatus = SourceStatus {
            is_live: true,
            topic: None,
            title: None,
            m3u8_url: Some("u".to_string()),
            start_time: None,
            video_id: None,
        };
        record_safety_probe(&live_target, Some(live));
        assert!(last_safety_probe(&live_target).is_none());
    }

    #[test]
    fn youtube_status_futures_stay_send() {
        // The WebUI spawns these, so a stray Box<dyn Error> held across an
        // await would break the callers rather than this module.
        fn assert_send<T: Send>(_: T) {}

        assert_send(get_youtube_status("channel-id"));
        let cfg = crate::test_support::config("send", 0);
        let client = Youtube::new(YoutubeTarget::configured(&cfg).unwrap(), Arc::new(cfg));
        assert_send(client.observe_status());
        assert_send(client.warning_status(None));
        assert_send(get_youtube_channel_status("channel-id"));
    }

    fn holodex_stream(id: &str, status: &str, scheduled: Option<&str>) -> StreamItem {
        StreamItem {
            id: id.to_string(),
            title: format!("{} title", id),
            stream_type: "stream".to_string(),
            topic_id: Some(format!("{} topic", id)),
            published_at: None,
            available_at: None,
            status: status.to_string(),
            start_scheduled: scheduled.map(str::to_string),
            start_actual: None,
            live_viewers: None,
            channel: StreamChannel {
                id: "channel-id".to_string(),
                ..Default::default()
            },
            link: None,
            thumbnail: None,
            placeholder_type: None,
            yt_confirmed: false,
            is_premiere: false,
        }
    }

    #[test]
    fn area_topic_uses_only_the_video_resolved_by_youtube() {
        let mut current = holodex_stream("gta-live", "live", None);
        current.topic_id = Some("GTA".into());
        let mut later = holodex_stream("later", "upcoming", None);
        later.topic_id = Some("minecraft".into());
        let mut streams = [later, current];
        assert_eq!(
            youtube_area_topic_for_video("channel-id", "gta-live", &streams).as_deref(),
            Some("GTA")
        );
        assert_eq!(
            youtube_area_topic_for_video("channel-id", "different-video", &streams),
            None
        );
        assert_eq!(
            youtube_area_topic_for_video("another-channel", "gta-live", &streams),
            None
        );
        streams[1].stream_type = "placeholder".into();
        assert_eq!(
            youtube_area_topic_for_video("channel-id", "gta-live", &streams),
            None
        );
        streams[1].stream_type = "stream".into();
        streams[1].status = "past".into();
        assert_eq!(
            youtube_area_topic_for_video("channel-id", "gta-live", &streams),
            None
        );
        assert_eq!(
            youtube_area_topic_for_video("channel-id", "later", &streams).as_deref(),
            Some("minecraft")
        );
    }

    fn at(rfc3339: &str) -> DateTime<chrono::Utc> {
        DateTime::parse_from_rfc3339(rfc3339)
            .unwrap()
            .with_timezone(&chrono::Utc)
    }

    #[test]
    fn channel_status_prefers_the_live_stream_over_anything_scheduled() {
        let streams = vec![
            holodex_stream("upcoming-1", "upcoming", Some("2026-08-01T10:00:00Z")),
            holodex_stream("live-1", "live", None),
        ];

        let status =
            select_holodex_channel_status_at("channel-id", &streams, at("2026-08-01T09:00:00Z"));

        assert!(status.is_live);
        assert_eq!(status.video_id.as_deref(), Some("live-1"));
        assert_eq!(status.scheduled_start, None);
    }

    #[test]
    fn channel_status_picks_the_earliest_upcoming_stream() {
        let streams = vec![
            holodex_stream("later", "upcoming", Some("2026-08-01T20:00:00Z")),
            holodex_stream("sooner", "upcoming", Some("2026-08-01T12:00:00Z")),
        ];

        let status =
            select_holodex_channel_status_at("channel-id", &streams, at("2026-08-01T09:00:00Z"));

        assert!(!status.is_live);
        assert_eq!(status.video_id.as_deref(), Some("sooner"));
        assert_eq!(status.title.as_deref(), Some("sooner title"));
        assert!(status.scheduled_start.is_some());
    }

    /// `%转播%` checks this selected title. A later clean stream on the same
    /// channel must not make the channel requestable while 雑談 is still next.
    #[test]
    fn channel_status_banned_hit_uses_the_earliest_upcoming_title() {
        let mut later = holodex_stream("later", "upcoming", Some("2026-08-01T20:00:00Z"));
        later.title = "【 Phasmophobia 】 ウンウンウンウンOK幽霊ね!!!!!".to_string();
        let mut sooner = holodex_stream("sooner", "upcoming", Some("2026-08-01T12:00:00Z"));
        sooner.title = "【朝活雑談】 もう9月!!!!!!!!!!".to_string();

        let status = select_holodex_channel_status_at(
            "channel-id",
            &[later, sooner],
            at("2026-08-01T09:00:00Z"),
        );
        let haystack = crate::plugins::banned_keywords::danmaku_haystack(
            status.topic.as_deref().unwrap_or_default(),
            status.title.as_deref().unwrap_or_default(),
        );
        let banned = vec!["雑談".to_string()];

        assert_eq!(status.video_id.as_deref(), Some("sooner"));
        assert_eq!(
            crate::plugins::banned_keywords::banned_keyword_hit(&haystack, &banned).as_deref(),
            Some("雑談")
        );
    }

    #[test]
    fn channel_status_ignores_streams_beyond_the_upcoming_horizon() {
        let streams = vec![holodex_stream(
            "far-off",
            "upcoming",
            Some("2026-08-03T09:00:00Z"),
        )];

        let status =
            select_holodex_channel_status_at("channel-id", &streams, at("2026-08-01T09:00:00Z"));

        assert_eq!(status, YoutubeChannelStatus::default());
    }

    #[test]
    fn channel_status_keeps_upcoming_streams_without_a_parseable_schedule() {
        let streams = vec![holodex_stream("no-schedule", "upcoming", None)];

        let status =
            select_holodex_channel_status_at("channel-id", &streams, at("2026-08-01T09:00:00Z"));

        assert!(!status.is_live);
        assert_eq!(status.video_id.as_deref(), Some("no-schedule"));
        assert_eq!(status.scheduled_start, None);
    }

    #[test]
    fn channel_status_ignores_other_channels() {
        let mut other = holodex_stream("other-live", "live", None);
        other.channel.id = "someone-else".to_string();

        let status =
            select_holodex_channel_status_at("channel-id", &[other], at("2026-08-01T09:00:00Z"));

        assert_eq!(status, YoutubeChannelStatus::default());
    }

    #[test]
    fn automatic_selection_is_stable_when_two_live_videos_are_reordered() {
        let mut first = holodex_stream("SM4HBbF7kBY", "live", None);
        first.start_actual = Some("2026-11-21T01:30:06Z".into());
        let mut second = holodex_stream("4s6dVkahNzM", "live", None);
        second.start_actual = Some("2026-11-21T01:30:07Z".into());
        for streams in [vec![first.clone(), second.clone()], vec![second, first]] {
            assert_eq!(
                select_holodex_channel_status("channel-id", &streams)
                    .video_id
                    .as_deref(),
                Some("SM4HBbF7kBY")
            );
        }
    }

    #[tokio::test]
    async fn pinned_metadata_uses_only_the_requested_video_and_preserves_known_end() {
        use super::super::youtube_data::{YtContentDetails, YtLiveDetails, YtSnippet, YtVideo};
        let video = |id: &str, channel: &str, ended: bool| YtVideo {
            id: id.into(),
            snippet: YtSnippet {
                title: id.into(),
                channel_id: channel.into(),
            },
            content_details: Some(YtContentDetails {
                duration: Some("P0D".into()),
            }),
            live_streaming_details: Some(YtLiveDetails {
                actual_start_time: Some("2026-11-21T01:30:06Z".into()),
                actual_end_time: ended.then(|| "2026-11-21T13:01:34Z".into()),
                ..Default::default()
            }),
        };
        let cfg = crate::test_support::config("target", 0);
        let target = YoutubeTarget::new("UCexample", Some("4s6dVkahNzM")).unwrap();
        for ended in [false, true] {
            let index = crate::cluster::YtIndexPayload {
                version: "test".into(),
                videos: [
                    (
                        "SM4HBbF7kBY".into(),
                        Some(video("SM4HBbF7kBY", "UCexample", false)),
                    ),
                    (
                        "4s6dVkahNzM".into(),
                        Some(video("4s6dVkahNzM", "UCexample", ended)),
                    ),
                ]
                .into(),
                discovered: Vec::new(),
            };
            crate::cluster::with_yt_index_role(
                crate::cluster::YtIndexRole::Peer(std::sync::Arc::new(index)),
                async {
                    let (view, status) = index_status(&cfg, &target, None).await.unwrap();
                    assert_eq!(monitor_mode(&cfg), MonitorMode::Index);
                    if ended {
                        assert_eq!(view, IndexView::Offline);
                        assert!(!status.is_live);
                        assert_eq!(
                            decide_monitor_action(view, Probe::Always, None),
                            MonitorAction::IndexAnswer
                        );
                    } else {
                        assert_eq!(view, IndexView::Live);
                        assert_eq!(status.video_id.as_deref(), target.video_id());
                        assert_eq!(status.title.as_deref(), target.video_id());
                    }
                },
            )
            .await;
        }
        let index = crate::cluster::YtIndexPayload {
            version: "wrong-channel".into(),
            videos: [(
                "4s6dVkahNzM".into(),
                Some(video("4s6dVkahNzM", "UCother", false)),
            )]
            .into(),
            discovered: Vec::new(),
        };
        crate::cluster::with_yt_index_role(
            crate::cluster::YtIndexRole::Peer(std::sync::Arc::new(index)),
            async {
                assert!(index_status(&cfg, &target, None).await.is_err());
            },
        )
        .await;
    }

    #[test]
    fn live_event_delay_parsers_ignore_invalid_values() {
        assert_eq!(
            capture_first_i64(
                live_event_hours_regex(),
                "ERROR: [youtube] This live event will begin in 12 hours"
            ),
            Some(12)
        );
        assert_eq!(
            capture_first_i64(
                live_event_days_regex(),
                "ERROR: [youtube] This live event will begin in many days"
            ),
            None
        );
    }

    /// Verbatim yt-dlp stderr for a channel whose /live tab has no stream:
    /// `UserNotLive` ("The channel is not currently live", utils/_utils.py)
    /// raised from `youtube:tab` (extractor/youtube/_tab.py), formatted by
    /// `ExtractorError` as "[ie] id: msg" and prefixed "ERROR: " by YoutubeDL.
    #[test]
    fn real_yt_dlp_not_live_line_is_offline() {
        let line =
            "ERROR: [youtube:tab] UCJFZiqLMntJufDCHc6bQixg: The channel is not currently live";
        assert!(line.contains("ERROR: [youtube"));
        assert!(yt_dlp_says_offline(line));
    }

    /// H1: on the refetch only yt-dlp's offline/scheduled wording is "not
    /// live"; network, 429/5xx and bot checks are not.
    #[test]
    fn refetch_treats_only_offline_wording_as_not_live() {
        assert!(yt_dlp_says_offline(
            "ERROR: [youtube:tab] UC123: The channel is not currently live"
        ));
        assert!(yt_dlp_says_offline(
            "ERROR: [youtube] abc: This live event will begin in a few moments."
        ));
        assert!(yt_dlp_says_offline(
            "ERROR: [youtube] abc: This live event has ended."
        ));
        for stderr in [
            "ERROR: [youtube] abc: Unable to download webpage: HTTP Error 503: Service Unavailable",
            "ERROR: [youtube] abc: Unable to download webpage: HTTP Error 429: Too Many Requests",
            "ERROR: [youtube] abc: Sign in to confirm you\u{2019}re not a bot.",
            "ERROR: [youtube] abc: Unable to download webpage: <urlopen error timed out>",
            "ERROR: [youtube] abc: something new",
        ] {
            assert!(!yt_dlp_says_offline(stderr), "{stderr}");
        }
        // A channel-level miss still runs yt-dlp. The stored end of the video
        // being pushed is decided before this choice.
        for view in [
            IndexView::Upcoming,
            IndexView::NoAnswer,
            IndexView::Unavailable,
        ] {
            assert_eq!(
                decide_monitor_action(view, Probe::Refetch, Some(Duration::ZERO)),
                MonitorAction::YtDlp
            );
        }
        assert_eq!(
            decide_monitor_action(IndexView::Live, Probe::Refetch, None),
            MonitorAction::ConfirmLive
        );
        assert_eq!(overlay_max_age(Probe::Refetch), None);
    }

    #[test]
    fn redacted_offline_stderr_still_says_offline() {
        let secret = "secret-value";
        for raw in [
            format!("ERROR: [youtube:tab] UC123: The channel is not currently live {secret}"),
            format!("ERROR: [youtube] abc: This live event has ended. {secret}"),
            format!("ERROR: [youtube] abc: This live event will begin in a few moments. {secret}"),
            format!("ERROR: [youtube] abc: Premieres in {secret}"),
            format!("ERROR: [youtube] abc: Premiere will begin {secret}"),
            format!("ERROR: [youtube] abc: This live event will begin in 12 hours {secret}"),
        ] {
            let redacted =
                String::from_utf8(super::super::youtube_cookies::safe_stderr(raw.as_bytes()))
                    .expect("canonical stderr is utf-8");
            assert!(!redacted.contains(secret), "{redacted}");
            assert!(yt_dlp_says_offline(&redacted), "{raw} -> {redacted}");
        }
        let noise = format!("ERROR: [youtube] abc: HTTP Error 503 {secret}");
        let redacted =
            String::from_utf8(super::super::youtube_cookies::safe_stderr(noise.as_bytes()))
                .expect("canonical stderr is utf-8");
        assert!(!redacted.contains(secret));
        assert!(!yt_dlp_says_offline(&redacted), "{redacted}");
    }
}
