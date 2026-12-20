mod end_policy;
use end_policy::*;
mod sources;
use sources::*;
mod relay;
use relay::*;
mod priority;
use priority::*;
mod presentation;
use presentation::*;
mod game;
use game::*;
mod collision;
use collision::*;
mod status;
use status::*;

mod launch;
pub mod restart;
mod selection;
use selection::{resolve_in_order, select_stream, ChannelProbe, ProbeKey, SourceProbePlan};

use launch::init_logger;
pub use launch::{cli_main, request_shutdown, BackendRuntime};

use crate as bilistream;

use crate::plugins::source_status::SourceStatus;
use bilistream::cluster::{self, ClusterStreamIdentity};
use bilistream::config::{load_config, save_config, Config};
use bilistream::events::BroadcastEndCause;
use bilistream::logging::{safe_diagnostic, safe_text};
use bilistream::notify::live_events::LiveSource;
use bilistream::plugins::bilibili::get_thumbnail;
use bilistream::plugins::danmaku::warning::{
    canonical_channel_id, log_warning_mark, warning_tracker, BroadcastSource, SourceObservation,
    WarningSnapshot,
};
use bilistream::plugins::Niconico as NiconicoClient;
use bilistream::plugins::Twitch as TwitchClient;
use bilistream::plugins::Youtube as YoutubeClient;
use bilistream::plugins::{
    announce_room_lock, area_name_or_unknown, bili_change_live_title, bili_start_live,
    bili_stop_live, bili_update_area, bilibili, check_area_id_with_title, clear_config_updated,
    clear_manual_restart, clear_manual_stop, current_game_riot_ids, enable_danmaku_commands,
    ffmpeg, get_bili_live_status, get_bili_room_lock, get_puuid, is_config_updated,
    is_danmaku_commands_enabled, is_danmaku_running, is_ffmpeg_running, niconico_channel_identity,
    niconico_configured, resolve_playable_priority_channel, run_danmaku, send_danmaku,
    set_manual_restart, should_skip_due_to_warning, stop_danmaku, stop_ffmpeg,
    stop_restart_generation, store_prefetched_playable_stream, streamlink_ingest,
    take_prefetched_playable_stream, timed_room_lock_wait, wait_config_update_or_timeout,
    was_manual_restart, was_manual_stop, FfmpegCacheOptions, FfmpegSource, FfmpegStreamIdentity,
    PipedIngest, PriorityChannelPlatform, BILI_START_TEMP_BAN_PREFIX,
};
use chrono::{DateTime, Local, NaiveDateTime};
use regex::Regex;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::{error::Error, time::Duration};
use textwrap;
use unicode_width::UnicodeWidthStr;

// Graceful shutdown function
async fn graceful_shutdown() {
    // Stop ffmpeg process
    stop_ffmpeg().await;
}

static NO_LIVE: AtomicBool = AtomicBool::new(false);
// Use compact representation to reduce memory footprint
static LAST_MESSAGE: Mutex<Option<Box<str>>> = Mutex::new(None);
const MESSAGE_TIME_PATTERN: &str = r"\d{4}-\d{2}-\d{2} \d{2}:\d{2}:\d{2}";
const MESSAGE_TIME_FORMAT: &str = "%Y-%m-%d %H:%M:%S";
const MESSAGE_TIME_PLACEHOLDER: &str = "TIME";
const MESSAGE_UPDATE_TIME_THRESHOLD_MINUTES: i64 = 5;
// Track last video/stream ID for cover change detection (works across platforms)
static LAST_VIDEO_ID: Mutex<Option<String>> = Mutex::new(None);
// Track last banned keyword warning to prevent spam
static LAST_BANNED_KEYWORD_WARNING: Mutex<VecDeque<BannedNotice>> = Mutex::new(VecDeque::new());

struct BannedNotice {
    platform: StreamPlatform,
    channel_id: String,
    content: String,
}

fn remember_banned_notice(
    notices: &mut VecDeque<BannedNotice>,
    stream: &StreamCandidate,
    keyword: &str,
    title: &str,
) -> bool {
    let content = format!("{keyword}:{title}");
    if let Some(previous) = notices
        .iter_mut()
        .find(|notice| notice.platform == stream.platform && notice.channel_id == stream.channel_id)
    {
        if previous.content == content {
            return false;
        }
        previous.content = content;
        return true;
    }
    // Two YouTube IDs, two Twitch IDs and one Niconico source per pass.
    if notices.len() == 5 {
        notices.pop_front();
    }
    notices.push_back(BannedNotice {
        platform: stream.platform,
        channel_id: stream.channel_id.clone(),
        content,
    });
    true
}

fn recover_mutex_lock<'a, T>(lock: &'a Mutex<T>, name: &str) -> MutexGuard<'a, T> {
    lock.lock().unwrap_or_else(|poisoned| {
        tracing::warn!("检测到 Poisoned 锁，已强制恢复 ({name})");
        poisoned.into_inner()
    })
}

fn normalized_api_key(key: Option<&str>) -> Option<String> {
    key.map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn area_label(area_id: u64) -> String {
    crate::plugins::danmaku::area_label(area_id)
}

fn disable_monitors_after_bili_start_temp_ban(cfg: &mut Config) -> bool {
    let mut config_changed = false;

    if cfg.youtube.enable_monitor || cfg.enable_youtube_monitor {
        cfg.youtube.enable_monitor = false;
        cfg.enable_youtube_monitor = false;
        config_changed = true;
    }

    if cfg.twitch.enable_monitor || cfg.enable_twitch_monitor {
        cfg.twitch.enable_monitor = false;
        cfg.enable_twitch_monitor = false;
        config_changed = true;
    }

    if cfg.niconico.enable_monitor {
        cfg.niconico.enable_monitor = false;
        config_changed = true;
    }

    if cfg.priority_channel.enabled {
        cfg.priority_channel.enabled = false;
        config_changed = true;
    }

    config_changed
}

/// Waits out a timed room lock. Returns true when the caller should restart the
/// monitor pass instead of starting the room or shutting monitors off.
///
/// A lock with no `lock_till` is not a timed ban; the caller keeps the untimed
/// start-failure path.
async fn wait_out_bili_room_lock(room: i32) -> bool {
    if room <= 0 {
        return false;
    }
    let warnings = warning_tracker();
    let mut warning = warnings.snapshot_event();
    let lock = match get_bili_room_lock(room).await {
        Ok(lock) => lock,
        Err(error) => {
            tracing::warn!("获取B站房间锁定状态失败：{}", error);
            return false;
        }
    };
    let Some(wait) = timed_room_lock_wait(&lock) else {
        return false;
    };
    let title = if warning.has_source() {
        None
    } else {
        get_bili_live_status(room)
            .await
            .ok()
            .map(|status| status.title)
    };
    if let Some(name) = warnings.mark_timed_event(&mut warning, title.as_deref()) {
        log_warning_mark(&name);
    }
    announce_room_lock(room, &lock);
    crate::webui::state::update_status_cache_with(|status| {
        status.bilibili.apply_room_lock(&lock);
    });
    wait_config_update_or_timeout(wait).await;
    true
}

#[derive(PartialEq)]
enum CollisionResult {
    Continue,
    Proceed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
enum StreamPlatform {
    Youtube,
    Twitch,
    Niconico,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FfmpegLoopExitReason {
    SourceEnded,
    BiliStopped,
    IntentionalRestart {
        target_m3u8_available: bool,
    },
    ClusterHandoff,
    /// A manual stop or restart arrived while confirming the source had ended.
    EndCheckCancelled {
        restart: bool,
    },
    /// The source came back with a different broadcast (stream/video id or
    /// Niconico program id); the outer loop sets it up from scratch.
    NewBroadcast,
}

/// 结束原因 for the 统计 history (design §5.4): only the seven codes.
fn history_end_reason(
    reason: FfmpegLoopExitReason,
    manual_stop: bool,
) -> crate::history::EndReason {
    use crate::history::EndReason;
    match reason {
        FfmpegLoopExitReason::SourceEnded | FfmpegLoopExitReason::NewBroadcast => {
            EndReason::SourceEnded
        }
        FfmpegLoopExitReason::BiliStopped if manual_stop => EndReason::UserStop,
        FfmpegLoopExitReason::BiliStopped => EndReason::BiliStopped,
        FfmpegLoopExitReason::IntentionalRestart { .. }
        | FfmpegLoopExitReason::EndCheckCancelled { restart: true } => {
            EndReason::IntentionalRestart
        }
        FfmpegLoopExitReason::EndCheckCancelled { restart: false } => EndReason::UserStop,
        FfmpegLoopExitReason::ClusterHandoff => EndReason::ClusterHandoff,
    }
}

fn restart_exit_should_skip_end_danmaku(reason: FfmpegLoopExitReason) -> bool {
    matches!(
        reason,
        FfmpegLoopExitReason::IntentionalRestart {
            target_m3u8_available: true
        } | FfmpegLoopExitReason::ClusterHandoff
            | FfmpegLoopExitReason::EndCheckCancelled { .. }
            | FfmpegLoopExitReason::NewBroadcast
    )
}

async fn persist_crop_config(cfg: &mut bilistream::config::Config) {
    if let Err(e) = save_config(cfg).await {
        tracing::error!("保存配置失败：{}", e);
    }
}

/// The pick's story: which live was chosen, and why it beat the others when
/// the reason is not the standing platform order. A record fires once per start
/// with an up-to-80-column title, so the constant ordering rule is not repeated
/// here — the platform column already carries it.
fn log_selected_stream(identity: &FfmpegStreamIdentity, title: Option<&str>, priority: bool) {
    let title = safe_text(title.unwrap_or("无标题"), 80);
    if priority {
        tracing::info!("{identity} · {title}（优先频道）");
    } else {
        tracing::info!("{identity} · {title}");
    }
}

fn log_ffmpeg_loop_exit(
    context: &str,
    reason: FfmpegLoopExitReason,
    execution_block: Option<&str>,
) {
    let execution = execution_block
        .map(|reason| format!("；当前执行受阻：{}", safe_diagnostic(reason)))
        .unwrap_or_default();
    match reason {
        FfmpegLoopExitReason::SourceEnded => {
            tracing::info!("{context} 直播已结束：退出推流循环{execution}");
        }
        FfmpegLoopExitReason::BiliStopped => {
            tracing::info!("{context} B站直播已停止：退出推流循环{execution}");
        }
        FfmpegLoopExitReason::IntentionalRestart { .. } => {
            tracing::info!("{context} 收到重启或切换信号：退出本次推流循环{execution}");
        }
        FfmpegLoopExitReason::ClusterHandoff => {
            tracing::info!("{context} 集群执行权限已撤销，退出本节点推流循环{execution}");
        }
        FfmpegLoopExitReason::NewBroadcast => {
            tracing::info!("{context} 源频道已开始新的直播，回到监听重新开播{execution}");
        }
        FfmpegLoopExitReason::EndCheckCancelled { .. } => {
            tracing::info!("{context} 确认源直播结束期间收到停止或重启，退出推流循环{execution}");
        }
    }
}

/// Display name for the 开播 notice's 来源.
/// Addendum E rev 5 item 23: an unknown code shows as itself, never as a
/// known platform name.
fn live_platform_name(code: &str) -> String {
    match code {
        "YT" => "YouTube".to_string(),
        "TW" => "Twitch".to_string(),
        "NC" => "Niconico".to_string(),
        other => other.to_string(),
    }
}

#[cfg(test)]
#[test]
fn an_unknown_platform_code_is_shown_raw() {
    assert_eq!(live_platform_name("YT"), "YouTube");
    assert_eq!(live_platform_name("NC"), "Niconico");
    assert_eq!(live_platform_name("BL"), "BL");
    assert_eq!(live_platform_name(""), "");
}

impl StreamPlatform {
    fn code(self) -> &'static str {
        match self {
            StreamPlatform::Youtube => "YT",
            StreamPlatform::Twitch => "TW",
            StreamPlatform::Niconico => "NC",
        }
    }
}

/// Errors are logged; callers decide the fallback. Cluster health is sampled
/// independently so this request's retry budget cannot delay fault detection.
async fn fetch_bili_live_status_logged(
    room: i32,
) -> Result<bilibili::BiliLiveStatus, Box<dyn std::error::Error>> {
    match get_bili_live_status(room).await {
        Ok(status) => Ok(status),
        Err(e) => {
            tracing::error!("获取B站直播状态失败：{}", e);
            Err(e)
        }
    }
}

/// Keep the danmaku client in step with `enable_danmaku_command`: start it when
/// the setting is on and it is not running, stop it (with the operator-visible
/// line) when the setting is off. Extracted from `run_bilistream`, which is long
/// enough that a reader could not tell this was a self-contained step.
async fn sync_danmaku_client(cfg: &bilistream::config::Config) {
    if cfg.bililive.enable_danmaku_command {
        if !is_danmaku_running() {
            run_danmaku();
        }
    } else if is_danmaku_running() {
        tracing::info!("弹幕命令已禁用，停止弹幕客户端");
        stop_danmaku().await;
    }
}

/// Load this pass's config and consume the go-live wakes the pass is about to
/// check anyway. The reload signal is cleared *before* loading so an update that
/// arrives during `load_config()` stays set for the checks further down.
async fn load_pass_config() -> Result<bilistream::config::Config, Box<dyn std::error::Error>> {
    clear_config_updated();
    let cfg = match load_config().await {
        Ok(cfg) => cfg,
        Err(e) => {
            tracing::warn!("加载配置失败，短暂重试：{}", e);
            tokio::time::sleep(Duration::from_millis(100)).await;
            load_config().await?
        }
    };
    for channel in idle_wake_channels(&cfg) {
        bilistream::plugins::youtube::take_monitor_wake(channel);
    }
    bilistream::plugins::twitch_live::take_monitor_wake(&cfg.twitch.channel_id);
    bilistream::plugins::niconico_live::take_monitor_wake(&cfg.niconico.channel_id);
    Ok(cfg)
}

/// While the cluster refuses to let this node monitor: say why once, stop the
/// danmaku client, then wait for the condition or for a config update. Returns
/// true when the caller should start the pass over.
async fn wait_out_cluster_block(
    cfg: &bilistream::config::Config,
    cluster_wait: &mut Option<(std::time::Instant, String)>,
) -> bool {
    let Some(reason) = cluster::local_monitoring_block_reason(cfg) else {
        return false;
    };
    let (_, last_reason) =
        cluster_wait.get_or_insert_with(|| (std::time::Instant::now(), String::new()));
    if *last_reason != reason {
        tracing::info!("等待集群允许监控：{}", reason);
        last_reason.clone_from(&reason);
    }
    if is_danmaku_running() {
        tracing::info!("{}，停止弹幕客户端", reason);
        stop_danmaku().await;
    }
    let retry_secs = cfg
        .cluster
        .heartbeat_interval_secs
        .max(1)
        .min(cfg.interval.max(1));
    tokio::select! {
        _ = cluster::wait_for_local_monitoring(cfg) => {}
        _ = wait_config_update_or_timeout(Duration::from_secs(retry_secs)) => {}
    }
    true
}

/// A pass with nothing configured cannot probe anything: tell the operator how to
/// configure, then wait for a config update so the WebUI has a chance to be used.
/// Returns true when the caller should start the pass over.
async fn require_a_configured_source(cfg: &bilistream::config::Config) -> bool {
    let nothing_configured = cfg.youtube.channel_id.is_empty()
        && cfg.twitch.channel_id.is_empty()
        && !niconico_configured(&cfg.niconico)
        && (!cfg.priority_channel.enabled
            || (cfg.priority_channel.youtube_channel_id.is_empty()
                && cfg.priority_channel.twitch_channel_id.is_empty()));
    if !nothing_configured {
        return false;
    }
    tracing::info!("尚未配置转播源，请在 Web UI 的设置向导中选择频道");
    wait_config_update_or_timeout(Duration::from_secs(cfg.interval)).await;
    true
}

/// State that outlives one pass of [`run_bilistream`]'s outer loop.
#[derive(Default)]
struct PassState {
    collisions: Vec<Collision>,
    /// Set while the cluster refuses to let this node monitor. The reason is kept
    /// so the operator sees the wait start once, not on every pass.
    cluster_wait: Option<(std::time::Instant, String)>,
    /// Survives passes so the same broadcast coming back after a miss does not
    /// announce 直播结束 twice.
    stream_end: StreamEndState,
    /// The room's liveness as the previous pass observed it. The session 下播
    /// notice is keyed to this edge: only an observed online-to-offline change
    /// closes the broadcast, so a source gap never ends the room's session.
    bili_room_was_live: bool,
    /// The last source ended and nothing has been relayed since. The room may
    /// still be live for the 换台 window; a room that closes now closes because
    /// its source ended — 天帝フォルテ下播 — not on its own (Addendum E rev 8).
    source_ended: bool,
}

/// Fetch the room's live status and emit the session 下播 edge when the room has
/// just gone offline.
///
/// `None` means the fetch failed; the caller waits for the next pass. The edge is
/// emitted before the pass selects a source, so a room that comes back opens a new
/// session. `LiveLedger::end` only closes an open session and the first cause
/// wins, so a stop this process already announced (manual/warning/auto) keeps its
/// own cause.
async fn observe_bili_room(
    state: &mut PassState,
    cfg: &bilistream::config::Config,
) -> Option<bilibili::BiliLiveStatus> {
    let bili_live = match fetch_bili_live_status_logged(cfg.bililive.room).await {
        Ok(status) => status,
        Err(_) => {
            tracing::warn!("将在下次循环重试");
            return None;
        }
    };
    if state.bili_room_was_live && !bili_live.is_live {
        bilistream::notify::live_ended(room_offline_cause(state.source_ended));
        state.source_ended = false;
    }
    state.bili_room_was_live = bili_live.is_live;
    Some(bili_live)
}

/// True when the config changed under this pass: a reload was requested, or the
/// in-memory snapshot is no longer current. Callers decide whether to clear the
/// signal and what to log — the three call sites that only `continue` rely on
/// `load_pass_config` clearing it at the top of the next pass.
fn config_changed_since_pass(cfg: &bilistream::config::Config) -> bool {
    is_config_updated() || !bilistream::config::config_is_current(cfg)
}

/// Dropping a stale source future also drops its managed extractor handle.
/// Preserve each provider's existing retry budget; a target change cancels the
/// whole pass instead of silently shortening a region's allowed attempt.
async fn while_source_current<T>(
    work: impl std::future::Future<Output = T>,
    changed: impl std::future::Future<Output = ()>,
) -> Option<T> {
    tokio::select! {
        biased;
        _ = changed => None,
        value = work => Some(value),
    }
}

async fn source_config_changed(cfg: &Config) {
    while !config_changed_since_pass(cfg) {
        wait_config_update_or_timeout(Duration::from_secs(1)).await;
    }
}

/// Resolve candidates in policy order: priority first, collision checks only
/// when no priority source is playable, then ordinary platform fallbacks.
/// A missing result means the caller should discard this pass and reload config.
async fn resolve_candidate_phase(
    cfg: &Config,
    warnings: &bilistream::plugins::danmaku::warning::WarningTracker,
    keywords: &[String],
    probes: &[ProbedSource],
    collisions: &mut Vec<Collision>,
    mut candidates: RawCandidates,
) -> Result<Option<RawCandidates>, Box<dyn std::error::Error>> {
    refetch_skipped_youtube(&candidates.youtube);
    refetch_skipped_youtube(&candidates.priority_youtube);
    let mut resolved = Vec::new();
    if resolve_in_order(
        &mut [
            &mut candidates.priority_youtube,
            &mut candidates.priority_twitch,
        ],
        &mut resolved,
        |candidate| resolve_candidate(cfg, warnings, keywords, probes, candidate),
    )
    .await
    .is_none()
    {
        return Ok(None);
    }

    let priority_selected =
        candidates.priority_youtube.is_playable() || candidates.priority_twitch.is_playable();
    if cfg.enable_anti_collision && !priority_selected {
        match handle_collisions(cfg, collisions, &mut candidates).await? {
            CollisionResult::Continue => return Ok(None),
            CollisionResult::Proceed => {}
        }
    } else {
        collisions.clear();
    }

    if !priority_selected
        && resolve_in_order(
            &mut [
                &mut candidates.niconico,
                &mut candidates.youtube,
                &mut candidates.twitch,
            ],
            &mut resolved,
            |candidate| resolve_candidate(cfg, warnings, keywords, probes, candidate),
        )
        .await
        .is_none()
    {
        return Ok(None);
    }
    Ok((!config_changed_since_pass(cfg)).then_some(candidates))
}

async fn run_bilistream(ffmpeg_log_level: &str) -> Result<(), Box<dyn std::error::Error>> {
    // Initialize the logger with timestamp format : 2024-11-21 12:00:00
    // Only init if not already initialized (webui mode initializes it earlier)
    if !tracing::dispatcher::has_been_set() {
        init_logger();
    }

    let mut state = PassState::default();
    #[cfg(target_os = "linux")]
    if let Some(resumed) = restart::take_pending() {
        if let Err(error) = resumed.run(&mut state, ffmpeg_log_level).await {
            tracing::warn!(
                "保流接管失败，原推流已隔离：{}",
                safe_diagnostic(&error.to_string())
            );
        }
    } else if is_ffmpeg_running().await {
        stop_ffmpeg().await;
    }
    #[cfg(not(target_os = "linux"))]
    if is_ffmpeg_running().await {
        stop_ffmpeg().await;
    }
    // Credential renewal is explicit and runs after the interface is available.
    bilistream::config::refresh_credentials().await?;

    'outer: loop {
        // Log outer loop restart for debugging channel switch issues
        tracing::debug!("外层循环开始 - 重新加载配置并检查频道状态");

        let mut cfg = load_pass_config().await?;

        if wait_out_cluster_block(&cfg, &mut state.cluster_wait).await {
            continue 'outer;
        }
        if let Some((started, _)) = state.cluster_wait.take() {
            tracing::info!(
                "集群监控条件已就绪，等待耗时 {:.2} 秒",
                started.elapsed().as_secs_f64()
            );
        }

        sync_danmaku_client(&cfg).await;

        // room_init.lock_till is the ban end. Wait it out before probing sources
        // or calling startLive; get_info does not carry the lock.
        if wait_out_bili_room_lock(cfg.bililive.room).await {
            continue 'outer;
        }

        if require_a_configured_source(&cfg).await {
            continue 'outer;
        }

        if config_changed_since_pass(&cfg) {
            clear_config_updated();
            tracing::info!("检测到配置更新，重新加载配置并检查频道状态");
            continue 'outer;
        }

        let Some(ProbePass {
            warnings,
            warning_before_probe,
            probe_plan,
            probes,
            sources,
            nico_live,
            nico_status,
        }) = while_source_current(probe_pass_sources(&cfg), source_config_changed(&cfg))
            .await
            .flatten()
        else {
            clear_config_updated();
            continue 'outer;
        };
        observe_source_warnings(
            &cfg,
            &warnings,
            &warning_before_probe,
            WarningObservationInputs {
                probe_plan: &probe_plan,
                probes: &probes,
                nico_status: nico_status.as_ref(),
                nico_channel_id: &sources.nico_channel_id,
                nico_channel_name: &sources.nico_channel_name,
            },
        );

        let Some(bili_live) = observe_bili_room(&mut state, &cfg).await else {
            wait_config_update_or_timeout(Duration::from_secs(cfg.interval)).await;
            continue 'outer;
        };
        let bili_is_live = bili_live.is_live;
        let bili_title = bili_live.title.clone();
        let bili_area_id = bili_live.area_id;
        let mut bili_status = bilistream::BiliStatus {
            enable_danmaku_command: cfg.bililive.enable_danmaku_command,
            ..Default::default()
        };
        bili_status.apply_live_status(&bili_live);

        publish_webui_status(&cfg, bili_status, &sources);
        let scheduled_start = sources
            .youtube
            .as_ref()
            .ok()
            .and_then(|status| status.start_time);

        let streaming_banned_keywords =
            bilistream::plugins::banned_keywords::streaming_banned_keywords();
        let mut candidates = stream_candidates(&cfg, sources);

        filter_stream_candidates(&cfg, &warnings, &streaming_banned_keywords, &mut candidates)
            .await;
        if config_changed_since_pass(&cfg) {
            clear_config_updated();
            continue 'outer;
        }
        let Some(candidates) = resolve_candidate_phase(
            &cfg,
            &warnings,
            &streaming_banned_keywords,
            &probes,
            &mut state.collisions,
            candidates,
        )
        .await?
        else {
            clear_config_updated();
            continue 'outer;
        };
        let yt_stream = overlay_priority(candidates.youtube, candidates.priority_youtube);
        let tw_stream = overlay_priority(candidates.twitch, candidates.priority_twitch);
        let nico_stream = candidates.niconico;
        report_danmaku_selection(
            &cfg,
            &probes,
            &yt_stream,
            &tw_stream,
            &nico_stream,
            &streaming_banned_keywords,
            &warnings.snapshot(),
        );
        if yt_stream.is_live || tw_stream.is_live || nico_stream.is_live {
            NO_LIVE.store(false, Ordering::SeqCst);
            let Some(mut selected_stream) = select_stream(&yt_stream, &tw_stream, &nico_stream)
            else {
                if yt_stream.is_live && yt_stream.m3u8_url.is_none() {
                    tracing::warn!(
                        "[YT] {} 缺少可播放的流URL，跳过本轮转播",
                        safe_text(&yt_stream.channel_name, 64)
                    );
                }
                if tw_stream.is_live && tw_stream.m3u8_url.is_none() {
                    tracing::warn!(
                        "[TW] {} 缺少可播放的流URL，跳过本轮转播",
                        safe_text(&tw_stream.channel_name, 64)
                    );
                }
                if nico_stream.is_live && nico_stream.piped_ingest.is_none() {
                    tracing::warn!(
                        "[NC] {} 缺少可播放的摄取源，跳过本轮转播",
                        safe_text(&nico_stream.channel_name, 64)
                    );
                }
                tracing::warn!("未找到可转播的直播候选，等待下一轮检查");
                wait_config_update_or_timeout(Duration::from_secs(cfg.interval)).await;
                continue 'outer;
            };
            let Some(ffmpeg_source) = selected_stream.ffmpeg_source() else {
                tracing::warn!(
                    "[{}] {} 缺少可播放的流，等待下一轮检查",
                    selected_stream.platform.code(),
                    safe_text(&selected_stream.channel_name, 64)
                );
                wait_config_update_or_timeout(Duration::from_secs(cfg.interval)).await;
                continue 'outer;
            };
            if selected_stream.platform == StreamPlatform::Youtube {
                update_stale_youtube_video_pin(
                    &cfg,
                    &selected_stream.channel_id,
                    selected_stream.requested_video_id.as_deref(),
                    selected_stream.stream_id.as_deref(),
                )
                .await;
                if config_changed_since_pass(&cfg) {
                    clear_config_updated();
                    continue 'outer;
                }
            }

            if selected_stream.platform == StreamPlatform::Youtube {
                bilistream::plugins::youtube::clear_skipped_live(&selected_stream.channel_id);
            }

            let platform = selected_stream.platform.code();
            let channel_name = selected_stream.channel_name.clone();
            let channel_id = selected_stream.channel_id.clone();
            let mut area_v2 = selected_stream.area_v2;
            let cfg_title = selected_stream.cfg_title();
            let current_video_id = selected_stream.stream_id.clone();
            let mut title = selected_stream.title.clone();
            let stream_log = FfmpegStreamIdentity::new(
                &cfg.cluster.node_id,
                platform,
                &channel_name,
                &channel_id,
            )
            .with_episode_id(current_video_id.as_deref());
            let cluster_stream = ClusterStreamIdentity {
                platform: platform.to_string(),
                channel_name: channel_name.clone(),
                channel_id: channel_id.clone(),
                stream_id: current_video_id.clone(),
                title: title.clone(),
            };

            // Check if video/stream ID has changed
            let video_id_changed = {
                let mut last_id = recover_mutex_lock(&LAST_VIDEO_ID, "last video id");
                let changed = last_id.as_ref() != current_video_id.as_ref();
                if changed {
                    *last_id = current_video_id.clone();
                }
                changed
            };
            log_selected_stream(&stream_log, title.as_deref(), selected_stream.is_priority);

            if selected_stream.topic.is_some() && title.is_some() {
                title = selected_stream.stream_title();
                selected_stream.title = title.clone();
            }
            if !cluster::local_may_push(&cfg, Some(cluster_stream.clone())) {
                tracing::info!("{stream_log} 源直播可用，本节点等待集群执行许可");
                tokio::time::sleep(Duration::from_secs(cfg.interval)).await;
                continue 'outer;
            }
            let default_title = "无标题".to_string();
            let title_str = title.as_ref().unwrap_or(&default_title);
            area_v2 = check_area_id_with_title(title_str, area_v2);
            // Complete the initial ID check before starting either output.
            let lol_monitor = if area_v2 == 86 && cfg.enable_lol_monitor {
                let puuid = get_puuid(&channel_name)?;
                LolMonitor::new(&cfg, puuid)
            } else {
                None
            };
            if let Some(monitor) = &lol_monitor {
                if rejected_by_keyword(&cfg, monitor, bili_is_live).await {
                    wait_config_update_or_timeout(Duration::from_secs(cfg.interval.max(1))).await;
                    continue;
                }
            }

            // Disable danmaku commands only once we are committed to this stream (past skip paths).
            if is_danmaku_commands_enabled() {
                enable_danmaku_commands(false);
            }
            // Reuse bili_is_live, bili_title, bili_area_id from earlier check (line 200)
            let AlignBiliRoom::Ready { history_area_v2 } = align_bili_room(
                &mut cfg,
                &stream_log,
                BiliAlign {
                    is_live: bili_is_live,
                    title: &bili_title,
                    area_id: bili_area_id,
                    area_v2,
                    cfg_title: &cfg_title,
                    platform,
                    channel_id: &channel_id,
                    channel_name: &channel_name,
                    video_id_changed,
                    current_video_id: current_video_id.as_deref(),
                },
            )
            .await
            else {
                continue 'outer;
            };

            if config_changed_since_pass(&cfg) {
                continue 'outer;
            }
            // The room is live and this pass has committed to a source: opens
            // the session's 开播, or records a 换台 inside it (Addendum E rev 5
            // item 20). Emitted here so the notice names the source the push
            // actually uses, and re-emitted per pass so a source change is seen.
            bilistream::notify::live_source(LiveSource {
                stream_key: format!("{platform}:{channel_id}"),
                platform: live_platform_name(platform).to_string(),
                channel: channel_name,
                title: title_str.to_string(),
            });
            // Something is relayed again, so a room that closes from here on no
            // longer closes because the previous source ended.
            state.source_ended = false;
            let source_client = selected_source_client(&selected_stream, &probes, &nico_live);

            state.stream_end.start_session(
                format!("{platform}:{channel_id}"),
                current_video_id.as_deref(),
            );
            if let Some(slot) = bilistream::crop::slot(&mut cfg, platform) {
                if bilistream::crop::prepare_for_push(
                    slot,
                    &channel_id,
                    current_video_id.as_deref(),
                ) {
                    persist_crop_config(&mut cfg).await;
                }
            }
            run_selected_relay(
                SelectedRelay {
                    cfg: &mut cfg,
                    selected_stream: &selected_stream,
                    source_client: &source_client,
                    stream_log: &stream_log,
                    cluster_stream: &cluster_stream,
                    title: &cfg_title,
                    area: history_area_v2,
                    source: ffmpeg_source,
                    log_level: ffmpeg_log_level,
                    lol_monitor,
                },
                &mut state,
                None,
            )
            .await;
        } else {
            // 计划直播(预告窗)
            if let Some(scheduled_start) = scheduled_start {
                let current_message = box_message(
                    &yt_stream.channel_name,
                    cfg.youtube.enable_monitor,
                    Some(scheduled_start),
                    yt_stream.title.as_deref(),
                    &tw_stream.channel_name,
                    cfg.twitch.enable_monitor,
                );
                update_last_status_message(current_message);
            } else if !NO_LIVE.load(Ordering::SeqCst) {
                let current_message = box_message(
                    &yt_stream.channel_name,
                    cfg.youtube.enable_monitor,
                    None,
                    None, // No title when not streaming
                    &tw_stream.channel_name,
                    cfg.twitch.enable_monitor,
                );
                print!("{}", current_message);
                let mut last = recover_mutex_lock(&LAST_MESSAGE, "last message");
                *last = Some(current_message.into_boxed_str());
                NO_LIVE.store(true, Ordering::SeqCst);
            }
            if cfg.bililive.enable_danmaku_command && !is_danmaku_commands_enabled() {
                enable_danmaku_commands(true);
            }

            // Check if config was updated (skip waiting if so)
            if config_changed_since_pass(&cfg) {
                clear_config_updated();
                tracing::info!("检测到配置更新，重新加载配置并检查频道状态");
                continue 'outer;
            }

            // Sleep with periodic checks for config updates
            let sleep_duration = cfg.interval;
            let check_interval = 2; // Check every 2 seconds
            let mut elapsed = 0;

            while elapsed < sleep_duration {
                let sleep_time = std::cmp::min(check_interval, sleep_duration - elapsed);
                if wait_config_update_or_timeout(Duration::from_secs(sleep_time)).await {
                    clear_config_updated();
                    tracing::info!("等待期间检测到配置更新，重新加载配置并检查频道状态");
                    continue 'outer;
                }
                elapsed += sleep_time;

                if let Some(channel) = idle_wake_channels(&cfg)
                    .into_iter()
                    .find(|channel| bilistream::plugins::youtube::take_monitor_wake(channel))
                {
                    if channel == cfg.youtube.channel_id {
                        tracing::info!("YouTube 显示目标频道已开播，立即检查");
                    } else {
                        tracing::info!("YouTube 显示优先频道已开播，立即检查");
                    }
                    continue 'outer;
                }
                if bilistream::plugins::twitch_live::take_monitor_wake(&cfg.twitch.channel_id) {
                    tracing::info!("Twitch 显示目标频道已开播，立即检查");
                    continue 'outer;
                }
                if bilistream::plugins::niconico_live::take_monitor_wake(&cfg.niconico.channel_id) {
                    tracing::info!("Niconico 显示目标频道已开播，立即检查");
                    continue 'outer;
                }

                // Check if config was updated during sleep
                if config_changed_since_pass(&cfg) {
                    clear_config_updated();
                    tracing::info!("等待期间检测到配置更新，重新加载配置并检查频道状态");
                    continue 'outer;
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
