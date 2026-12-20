use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::plugins::bilibili::{
    BiliAccountDiagnostics, BiliLiveStatus, BiliProfileIdentity, BiliRoomLock,
};

#[derive(Debug, Serialize, Deserialize, Clone, Copy, Default, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SourceState {
    Live,
    Offline,
    Scheduled,
    Disabled,
    #[default]
    Unknown,
}

impl SourceState {
    pub(crate) fn from_check(enabled: bool, is_live: bool, scheduled: bool, failed: bool) -> Self {
        if !enabled {
            Self::Disabled
        } else if failed {
            Self::Unknown
        } else if is_live {
            Self::Live
        } else if scheduled {
            Self::Scheduled
        } else {
            Self::Offline
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq)]
pub struct StatusData {
    pub bilibili: BiliStatus,
    pub youtube: Option<YtStatus>,
    pub twitch: Option<TwStatus>,
    #[serde(default)]
    pub niconico: Option<NicoStatus>,
    pub priority_channel: Option<PriorityChannelStatus>,
}

#[derive(Clone, Copy)]
pub(crate) enum StatusSource {
    YouTube,
    Twitch,
    Niconico,
    Priority,
}

impl StatusData {
    /// Keep the last known status fields while making a failed refresh visible
    /// as unknown. A later successful refresh clears the diagnostic.
    pub(crate) fn set_check_error(&mut self, source: StatusSource, error: Option<String>) {
        match source {
            StatusSource::YouTube => {
                if let Some(status) = self.youtube.as_mut() {
                    status.check_error = error;
                    status.source_state = SourceState::from_check(
                        status.enable_monitor,
                        status.is_live,
                        false,
                        status.check_error.is_some(),
                    );
                }
            }
            StatusSource::Twitch => {
                if let Some(status) = self.twitch.as_mut() {
                    status.check_error = error;
                    status.source_state = SourceState::from_check(
                        status.enable_monitor,
                        status.is_live,
                        false,
                        status.check_error.is_some(),
                    );
                }
            }
            StatusSource::Niconico => {
                if let Some(status) = self.niconico.as_mut() {
                    status.check_error = error;
                    status.source_state = SourceState::from_check(
                        status.enable_monitor,
                        status.is_live,
                        status.scheduled_start.is_some(),
                        status.check_error.is_some(),
                    );
                }
            }
            StatusSource::Priority => {
                if let Some(status) = self.priority_channel.as_mut() {
                    status.check_error = error;
                    status.source_state = SourceState::from_check(
                        status.enabled,
                        status.is_live,
                        false,
                        status.check_error.is_some(),
                    );
                }
            }
        }
    }
}

impl StatusData {
    /// Temporary source holds and provider diagnostics belong to this process's admin page only.
    pub(crate) fn for_cluster_snapshot(mut self) -> Self {
        if let Some(youtube) = self.youtube.as_mut() {
            youtube.warning_held = false;
            youtube.check_error = None;
        }
        if let Some(twitch) = self.twitch.as_mut() {
            twitch.warning_held = false;
            twitch.check_error = None;
        }
        if let Some(niconico) = self.niconico.as_mut() {
            niconico.warning_held = false;
            niconico.check_error = None;
        }
        if let Some(priority) = self.priority_channel.as_mut() {
            priority.warning_held = false;
            priority.check_error = None;
        }
        self
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct PriorityChannelStatus {
    pub enabled: bool,
    #[serde(default)]
    pub source_state: SourceState,
    #[serde(default)]
    pub auto_restart: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub warning_held: bool,
    pub channel_name: String,
    pub is_live: bool,
    pub platform: Option<String>,
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_error: Option<String>,
    pub default_area: u64,
    #[serde(default)]
    pub default_area_name: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq)]
pub struct BiliStatus {
    /// The room this node pushes to. Lets the overview card link straight to
    /// the live room instead of the UI having to ask the config endpoint.
    #[serde(default)]
    pub room: i64,
    pub is_live: bool,
    /// This node's publisher, independent of the shared Bilibili room state.
    #[serde(default)]
    pub ffmpeg_running: bool,
    pub title: String,
    pub area_id: u64,
    pub area_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live_start_ts: Option<i64>,
    /// Timed room punishment from `room_init`. Absent once the ban has ended.
    #[serde(default, skip_serializing_if = "is_false")]
    pub room_locked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock_till: Option<i64>,
    pub stream_quality: Option<String>,
    pub stream_speed: Option<f32>,
    pub stream_cache_speed: Option<f32>,
    pub stream_bitrate_kbps: Option<f32>,
    pub stream_cache_bitrate_kbps: Option<f32>,
    pub stream_fps: Option<f32>,
    pub stream_frame: Option<u64>,
    pub stream_time_secs: Option<u32>,
    pub stream_cache_time_secs: Option<u32>,
    pub hls_cache_active: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stream_bitrate_history: Vec<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stream_cache_bitrate_history: Vec<f32>,
    pub enable_danmaku_command: bool,
    /// Account identity (uname, face, follower) from the Bilibili profile.
    /// Absent when credentials are missing or the upstream call failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_identity: Option<BiliProfileIdentity>,
    /// Account-level diagnostics from `GetAccountDiagnostics`.
    /// Absent when credentials are missing or the upstream call failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_diagnostics: Option<BiliAccountDiagnostics>,
    /// Outcome of the last account read per source. Always serialized so the
    /// UI can tell "nothing to read" from "the read failed" instead of
    /// hiding the rows.
    #[serde(default)]
    pub account_identity_state: BiliAccountSourceState,
    #[serde(default)]
    pub account_diagnostics_state: BiliAccountSourceState,
}

/// Outcome of the last account read for one source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BiliAccountSourceState {
    /// No credentials configured, or nothing attempted yet.
    #[default]
    Unavailable,
    /// The upstream call succeeded; the payload may still omit single fields.
    Ok,
    /// The upstream call failed (network, expired login, malformed response).
    RequestFailed,
}

pub(crate) fn is_false(value: &bool) -> bool {
    !*value
}

impl BiliStatus {
    pub fn apply_live_status(&mut self, live: &BiliLiveStatus) {
        self.is_live = live.is_live;
        self.title = live.title.clone();
        self.area_id = live.area_id;
        self.area_name = if !live.area_name.is_empty() {
            live.area_name.clone()
        } else {
            crate::plugins::area_name_or_unknown(live.area_id)
        };
        self.online = live.is_live.then_some(live.online);
        self.live_start_ts = if live.is_live {
            live.live_start_ts
        } else {
            None
        };
    }

    /// A future `lock_till` is the ban end. An already-ended lock clears the card.
    pub fn apply_room_lock(&mut self, lock: &BiliRoomLock) {
        let timed = crate::plugins::timed_room_lock_wait(lock);
        self.room_locked = lock.is_locked && (lock.lock_till <= 0 || timed.is_some());
        self.lock_till = timed.map(|_| lock.lock_till);
    }

    pub fn apply_network(&mut self, network: NetworkStatus) {
        self.ffmpeg_running = network.ffmpeg_running;
        self.stream_speed = network.stream_speed;
        self.stream_cache_speed = network.stream_cache_speed;
        self.stream_bitrate_kbps = network.stream_bitrate_kbps;
        self.stream_cache_bitrate_kbps = network.stream_cache_bitrate_kbps;
        self.stream_fps = network.stream_fps;
        self.stream_frame = network.stream_frame;
        self.stream_time_secs = network.stream_time_secs;
        self.stream_cache_time_secs = network.stream_cache_time_secs;
        self.hls_cache_active = network.hls_cache_active;
        self.stream_bitrate_history = network.stream_bitrate_history;
        self.stream_cache_bitrate_history = network.stream_cache_bitrate_history;
    }

    pub fn apply_account_identity(&mut self, identity: BiliProfileIdentity) {
        self.account_identity = Some(identity);
    }

    pub fn apply_account_diagnostics(&mut self, diagnostics: BiliAccountDiagnostics) {
        self.account_diagnostics = Some(diagnostics);
    }
}

#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq)]
pub struct NetworkStatus {
    #[serde(default)]
    pub ffmpeg_running: bool,
    pub stream_speed: Option<f32>,
    pub stream_cache_speed: Option<f32>,
    pub stream_bitrate_kbps: Option<f32>,
    pub stream_cache_bitrate_kbps: Option<f32>,
    pub stream_fps: Option<f32>,
    pub stream_frame: Option<u64>,
    pub stream_time_secs: Option<u32>,
    pub stream_cache_time_secs: Option<u32>,
    pub hls_cache_active: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stream_bitrate_history: Vec<f32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stream_cache_bitrate_history: Vec<f32>,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct YtStatus {
    pub is_live: bool,
    #[serde(default)]
    pub source_state: SourceState,
    #[serde(default)]
    pub enable_monitor: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub warning_held: bool,
    pub title: Option<String>,
    pub topic: Option<String>,
    /// Latest source-check failure; false liveness alone does not prove offline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_error: Option<String>,
    /// Public CDN cover of the live stream, empty when not live or unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    pub channel_name: String,
    pub channel_id: String,
    pub quality: String,
    pub area_id: u64,
    pub area_name: String,
    pub crop_enabled: bool,
    pub ffmpeg_cache_enabled: bool,
    pub ffmpeg_cache_latency_secs: u64,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct TwStatus {
    pub is_live: bool,
    #[serde(default)]
    pub source_state: SourceState,
    #[serde(default)]
    pub enable_monitor: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub warning_held: bool,
    pub title: Option<String>,
    pub game: Option<String>,
    /// Latest source-check failure; false liveness alone does not prove offline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_error: Option<String>,
    /// Public CDN cover of the live stream, empty when not live or unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    pub channel_name: String,
    pub channel_id: String,
    pub quality: String,
    pub area_id: u64,
    pub area_name: String,
    pub crop_enabled: bool,
    pub ffmpeg_cache_enabled: bool,
    pub ffmpeg_cache_latency_secs: u64,
}

#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
pub struct NicoStatus {
    pub is_live: bool,
    #[serde(default)]
    pub source_state: SourceState,
    #[serde(default)]
    pub enable_monitor: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub warning_held: bool,
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_error: Option<String>,
    pub channel_name: String,
    pub channel_id: String,
    #[serde(default)]
    pub live_id: Option<String>,
    /// Public cover of the live program, empty when not live or unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<String>,
    /// RFC 3339 start time from 放送予定 when the channel is not live.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_start: Option<String>,
    pub quality: String,
    pub area_id: u64,
    pub area_name: String,
    pub crop_enabled: bool,
    pub ffmpeg_cache_enabled: bool,
    pub ffmpeg_cache_latency_secs: u64,
}

pub fn init_log_buffer() {
    crate::AppState::current().init_log_buffer();
}

pub fn add_log_line(line: String) {
    crate::AppState::current().add_log_line(line);
}

pub fn get_logs() -> Vec<String> {
    crate::AppState::current().get_logs()
}

pub fn update_status_cache(status: StatusData) {
    crate::AppState::current().update_status_cache(status);
}

pub fn update_status_cache_with(update: impl FnOnce(&mut StatusData)) {
    crate::AppState::current().update_status_cache_with(update);
}

/// Wake the status refresh worker so external live status is re-fetched now
/// instead of at the next poll interval (used right after state changes).
pub fn request_status_refresh() {
    crate::AppState::current().request_status_refresh();
}

/// Resolves when someone calls [`request_status_refresh`].
pub async fn status_refresh_requested() {
    crate::AppState::current().status_refresh_requested().await;
}

pub fn get_status_cache() -> Option<StatusData> {
    crate::AppState::current().get_status_cache()
}

pub fn refresh_status_cache_config_from(cfg: &Config) {
    crate::config::with_current_config(cfg, || {
        update_status_cache_with(|status| apply_status_cache_config(status, cfg));
    });
}

pub(crate) fn apply_status_cache_config(cached_status: &mut StatusData, cfg: &Config) {
    cached_status.bilibili.enable_danmaku_command = cfg.bililive.enable_danmaku_command;

    if platform_channel_configured(&cfg.youtube.channel_name, &cfg.youtube.channel_id) {
        let yt_area_name = crate::plugins::area_name_or_unknown(cfg.youtube.area_v2);

        if cached_status
            .youtube
            .as_ref()
            .is_some_and(|status| status.channel_id != cfg.youtube.channel_id)
        {
            cached_status.youtube = None;
        }
        if let Some(ref mut yt_status) = cached_status.youtube {
            let was_enabled = yt_status.enable_monitor;
            yt_status.enable_monitor = cfg.youtube.enable_monitor;
            yt_status.source_state = if !cfg.youtube.enable_monitor {
                yt_status.check_error = None;
                SourceState::Disabled
            } else if !was_enabled {
                SourceState::Unknown
            } else {
                SourceState::from_check(
                    true,
                    yt_status.is_live,
                    false,
                    yt_status.check_error.is_some(),
                )
            };
            yt_status.channel_name = cfg.youtube.channel_name.clone();
            yt_status.channel_id = cfg.youtube.channel_id.clone();
            yt_status.area_id = cfg.youtube.area_v2;
            yt_status.area_name = yt_area_name;
            yt_status.quality = cfg.youtube.quality.clone();
            yt_status.crop_enabled = cfg.youtube.crop.is_some();
            yt_status.ffmpeg_cache_enabled = cfg.youtube.ffmpeg_cache.enabled;
            yt_status.ffmpeg_cache_latency_secs = cfg.youtube.ffmpeg_cache.latency_secs;
            yt_status.warning_held = crate::plugins::danmaku::source_warning_held(cfg, "YT");
        } else {
            cached_status.youtube = Some(YtStatus {
                is_live: false,
                source_state: if cfg.youtube.enable_monitor {
                    SourceState::Unknown
                } else {
                    SourceState::Disabled
                },
                enable_monitor: cfg.youtube.enable_monitor,
                warning_held: crate::plugins::danmaku::source_warning_held(cfg, "YT"),
                title: Some("-".to_string()),
                channel_name: cfg.youtube.channel_name.clone(),
                channel_id: cfg.youtube.channel_id.clone(),
                area_id: cfg.youtube.area_v2,
                area_name: yt_area_name,
                topic: Some("-".to_string()),
                check_error: None,
                thumbnail: None,
                quality: cfg.youtube.quality.clone(),
                crop_enabled: cfg.youtube.crop.is_some(),
                ffmpeg_cache_enabled: cfg.youtube.ffmpeg_cache.enabled,
                ffmpeg_cache_latency_secs: cfg.youtube.ffmpeg_cache.latency_secs,
            });
        }
    } else {
        cached_status.youtube = None;
    }

    if platform_channel_configured(&cfg.twitch.channel_name, &cfg.twitch.channel_id) {
        let tw_area_name = crate::plugins::area_name_or_unknown(cfg.twitch.area_v2);

        if cached_status
            .twitch
            .as_ref()
            .is_some_and(|status| status.channel_id != cfg.twitch.channel_id)
        {
            cached_status.twitch = None;
        }
        if let Some(ref mut tw_status) = cached_status.twitch {
            let was_enabled = tw_status.enable_monitor;
            tw_status.enable_monitor = cfg.twitch.enable_monitor;
            tw_status.source_state = if !cfg.twitch.enable_monitor {
                tw_status.check_error = None;
                SourceState::Disabled
            } else if !was_enabled {
                SourceState::Unknown
            } else {
                SourceState::from_check(
                    true,
                    tw_status.is_live,
                    false,
                    tw_status.check_error.is_some(),
                )
            };
            tw_status.channel_name = cfg.twitch.channel_name.clone();
            tw_status.channel_id = cfg.twitch.channel_id.clone();
            tw_status.area_id = cfg.twitch.area_v2;
            tw_status.area_name = tw_area_name;
            tw_status.quality = cfg.twitch.quality.clone();
            tw_status.crop_enabled = cfg.twitch.crop.is_some();
            tw_status.ffmpeg_cache_enabled = cfg.twitch.ffmpeg_cache.enabled;
            tw_status.ffmpeg_cache_latency_secs = cfg.twitch.ffmpeg_cache.latency_secs;
            tw_status.warning_held = crate::plugins::danmaku::source_warning_held(cfg, "TW");
        } else {
            cached_status.twitch = Some(TwStatus {
                is_live: false,
                source_state: if cfg.twitch.enable_monitor {
                    SourceState::Unknown
                } else {
                    SourceState::Disabled
                },
                enable_monitor: cfg.twitch.enable_monitor,
                warning_held: crate::plugins::danmaku::source_warning_held(cfg, "TW"),
                title: Some("-".to_string()),
                channel_name: cfg.twitch.channel_name.clone(),
                channel_id: cfg.twitch.channel_id.clone(),
                area_id: cfg.twitch.area_v2,
                area_name: tw_area_name,
                game: Some("-".to_string()),
                check_error: None,
                thumbnail: None,
                quality: cfg.twitch.quality.clone(),
                crop_enabled: cfg.twitch.crop.is_some(),
                ffmpeg_cache_enabled: cfg.twitch.ffmpeg_cache.enabled,
                ffmpeg_cache_latency_secs: cfg.twitch.ffmpeg_cache.latency_secs,
            });
        }
    } else {
        cached_status.twitch = None;
    }
    if cached_status
        .priority_channel
        .as_ref()
        .is_some_and(|status| status.channel_name != cfg.priority_channel.channel_name)
    {
        cached_status.priority_channel = None;
    }
    if let Some(ref mut priority_status) = cached_status.priority_channel {
        let was_enabled = priority_status.enabled;
        priority_status.enabled = cfg.priority_channel.enabled;
        priority_status.auto_restart = cfg.priority_channel.auto_restart;
        priority_status.warning_held = crate::plugins::danmaku::priority_warning_held(cfg);
        if !priority_status.enabled {
            priority_status.source_state = SourceState::Disabled;
            priority_status.check_error = None;
            priority_status.is_live = false;
            priority_status.platform = None;
            priority_status.title = None;
        } else if !was_enabled {
            priority_status.source_state = SourceState::Unknown;
        } else {
            priority_status.source_state = SourceState::from_check(
                true,
                priority_status.is_live,
                false,
                priority_status.check_error.is_some(),
            );
        }
        priority_status.channel_name = cfg.priority_channel.channel_name.clone();
        priority_status.default_area = cfg.priority_channel.default_area;
        priority_status.default_area_name =
            crate::plugins::get_area_name(cfg.priority_channel.default_area);
    } else {
        cached_status.priority_channel = Some(PriorityChannelStatus {
            enabled: cfg.priority_channel.enabled,
            source_state: if cfg.priority_channel.enabled {
                SourceState::Unknown
            } else {
                SourceState::Disabled
            },
            auto_restart: cfg.priority_channel.auto_restart,
            warning_held: crate::plugins::danmaku::priority_warning_held(cfg),
            channel_name: cfg.priority_channel.channel_name.clone(),
            is_live: false,
            platform: None,
            title: None,
            check_error: None,
            default_area: cfg.priority_channel.default_area,
            default_area_name: crate::plugins::get_area_name(cfg.priority_channel.default_area),
        });
    }
    let nico_configured = crate::plugins::niconico_configured(&cfg.niconico);
    if nico_configured {
        let nico_area_name = crate::plugins::area_name_or_unknown(cfg.niconico.area_v2);
        let (nico_channel_id, nico_channel_name) =
            crate::plugins::niconico_channel_identity(&cfg.niconico);
        if cached_status
            .niconico
            .as_ref()
            .is_some_and(|status| status.channel_id != nico_channel_id)
        {
            cached_status.niconico = None;
        }
        if let Some(ref mut nico_status) = cached_status.niconico {
            let was_enabled = nico_status.enable_monitor;
            nico_status.enable_monitor = cfg.niconico.enable_monitor;
            nico_status.source_state = if !cfg.niconico.enable_monitor {
                nico_status.check_error = None;
                SourceState::Disabled
            } else if !was_enabled {
                SourceState::Unknown
            } else {
                SourceState::from_check(
                    true,
                    nico_status.is_live,
                    nico_status.scheduled_start.is_some(),
                    nico_status.check_error.is_some(),
                )
            };
            nico_status.channel_name = nico_channel_name;
            nico_status.channel_id = nico_channel_id;
            nico_status.area_id = cfg.niconico.area_v2;
            nico_status.area_name = nico_area_name;
            nico_status.quality = cfg.niconico.quality.clone();
            nico_status.crop_enabled = cfg.niconico.crop.is_some();
            nico_status.ffmpeg_cache_enabled = cfg.niconico.ffmpeg_cache.enabled;
            nico_status.ffmpeg_cache_latency_secs = cfg.niconico.ffmpeg_cache.latency_secs;
            nico_status.warning_held = crate::plugins::danmaku::source_warning_held(cfg, "NC");
        } else {
            cached_status.niconico = Some(NicoStatus {
                is_live: false,
                source_state: if cfg.niconico.enable_monitor {
                    SourceState::Unknown
                } else {
                    SourceState::Disabled
                },
                enable_monitor: cfg.niconico.enable_monitor,
                warning_held: crate::plugins::danmaku::source_warning_held(cfg, "NC"),
                title: Some("-".to_string()),
                check_error: None,
                channel_name: nico_channel_name,
                channel_id: nico_channel_id,
                live_id: None,
                thumbnail: None,
                scheduled_start: None,
                area_id: cfg.niconico.area_v2,
                area_name: nico_area_name,
                quality: cfg.niconico.quality.clone(),
                crop_enabled: cfg.niconico.crop.is_some(),
                ffmpeg_cache_enabled: cfg.niconico.ffmpeg_cache.enabled,
                ffmpeg_cache_latency_secs: cfg.niconico.ffmpeg_cache.latency_secs,
            });
        }
    } else {
        cached_status.niconico = None;
    }
}

pub(crate) fn platform_channel_configured(channel_name: &str, channel_id: &str) -> bool {
    !channel_name.trim().is_empty() || !channel_id.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ClusterConfig, Config, PriorityChannel};

    /// Monitor flags off, danmaku commands on, and a configured priority
    /// channel: the combination `apply_status_cache_config` is tested against.
    fn status_cache_test_config() -> Config {
        let mut config = crate::test_support::config("status-cache", 0);
        config.cluster = ClusterConfig::default();
        config.bililive.enable_danmaku_command = true;
        config.youtube.enable_monitor = false;
        config.twitch.enable_monitor = false;
        config.youtube.channel_name = "yt-channel".to_string();
        config.twitch.channel_name = "tw-channel".to_string();
        config.priority_channel = PriorityChannel {
            enabled: true,
            auto_restart: true,
            channel_name: "priority-channel".to_string(),
            default_area: 235,
            youtube_channel_id: "priority-yt".to_string(),
            twitch_channel_id: "priority-tw".to_string(),
        };
        config.enable_youtube_monitor = false;
        config.enable_twitch_monitor = false;
        config
    }

    #[test]
    fn failed_refresh_marks_status_unknown_without_erasing_last_answer() {
        let cfg = status_cache_test_config();
        let mut status = StatusData::default();
        apply_status_cache_config(&mut status, &cfg);
        let yt = status.youtube.as_mut().unwrap();
        yt.enable_monitor = true;
        yt.is_live = true;
        yt.title = Some("existing live title".into());

        status.set_check_error(StatusSource::YouTube, Some("request timed out".into()));
        assert_eq!(
            status.youtube.as_ref().unwrap().source_state,
            SourceState::Unknown
        );
        assert!(status.youtube.as_ref().unwrap().is_live);
        assert_eq!(
            status.youtube.as_ref().unwrap().title.as_deref(),
            Some("existing live title")
        );
        assert_eq!(
            status.youtube.as_ref().unwrap().check_error.as_deref(),
            Some("request timed out")
        );

        status.set_check_error(StatusSource::YouTube, None);
        assert_eq!(status.youtube.as_ref().unwrap().check_error, None);
        assert_eq!(
            status.youtube.as_ref().unwrap().source_state,
            SourceState::Live
        );

        status.set_check_error(StatusSource::YouTube, Some("request timed out".into()));
        let shared = status.clone().for_cluster_snapshot();
        assert_eq!(
            shared.youtube.as_ref().unwrap().source_state,
            SourceState::Unknown
        );
        assert_eq!(shared.youtube.as_ref().unwrap().check_error, None);
    }

    #[test]
    fn source_state_has_a_stable_wire_enum_and_old_status_defaults_to_unknown() {
        assert_eq!(
            serde_json::to_string(&SourceState::Unknown).unwrap(),
            "\"unknown\""
        );
        assert_eq!(
            serde_json::to_string(&SourceState::Disabled).unwrap(),
            "\"disabled\""
        );
        let legacy: YtStatus = serde_json::from_value(serde_json::json!({
            "is_live": true,
            "enable_monitor": true,
            "title": null,
            "topic": null,
            "channel_name": "channel",
            "channel_id": "channel-id",
            "quality": "best",
            "area_id": 1,
            "area_name": "area",
            "crop_enabled": false,
            "ffmpeg_cache_enabled": false,
            "ffmpeg_cache_latency_secs": 0
        }))
        .unwrap();
        assert_eq!(legacy.source_state, SourceState::Unknown);
    }

    #[test]
    fn priority_warning_is_admin_only_and_absent_from_heartbeat_serialization() {
        let priority = PriorityChannelStatus {
            enabled: true,
            source_state: SourceState::Unknown,
            auto_restart: false,
            warning_held: true,
            channel_name: "示例频道 A".into(),
            is_live: true,
            platform: Some("youtube".into()),
            title: Some("示例直播".into()),
            check_error: Some("priority provider error".into()),
            default_area: 235,
            default_area_name: Some("其他单机".into()),
        };
        let admin = StatusData {
            twitch: Some(TwStatus {
                is_live: true,
                source_state: SourceState::Unknown,
                enable_monitor: true,
                warning_held: true,
                title: None,
                game: None,
                check_error: Some("twitch provider error".into()),
                thumbnail: None,
                channel_name: "示例频道 A".into(),
                channel_id: "held_login".into(),
                quality: "best".into(),
                area_id: 86,
                area_name: "英雄联盟".into(),
                crop_enabled: false,
                ffmpeg_cache_enabled: false,
                ffmpeg_cache_latency_secs: 0,
            }),
            priority_channel: Some(priority),
            ..StatusData::default()
        };
        let admin_json = serde_json::to_value(&admin).unwrap();
        assert_eq!(admin_json["priority_channel"]["warning_held"], true);
        assert_eq!(admin_json["twitch"]["warning_held"], true);

        // Exercise the same projection used by collect_local_snapshot, then
        // encode the real heartbeat envelope, not a hand-built JSON substitute.
        let mut node = crate::cluster::empty_node("priority-test", "priority-test", "", 0, true, 1);
        node.status = Some(admin.clone().for_cluster_snapshot());
        let request = crate::cluster::ClusterHeartbeatRequest { node };
        let wire = serde_json::to_value(&request).unwrap();
        let mut expected_priority = admin_json["priority_channel"].clone();
        expected_priority
            .as_object_mut()
            .unwrap()
            .remove("warning_held");
        expected_priority
            .as_object_mut()
            .unwrap()
            .remove("check_error");
        assert_eq!(
            wire["node"]["status"]["priority_channel"],
            expected_priority
        );
        assert!(!serde_json::to_string(&request)
            .unwrap()
            .contains("warning_held"));
        assert!(!serde_json::to_string(&request)
            .unwrap()
            .contains("check_error"));
        assert_eq!(
            serde_json::to_value(&admin).unwrap(),
            admin_json,
            "projection must not change local admin state"
        );

        // Old peers and older admin snapshots omit the new field entirely.
        let decoded: PriorityChannelStatus = serde_json::from_value(expected_priority).unwrap();
        assert!(!decoded.warning_held);
        let heartbeat: crate::cluster::ClusterHeartbeatRequest =
            serde_json::from_value(wire).unwrap();
        assert!(
            !heartbeat
                .node
                .status
                .unwrap()
                .priority_channel
                .unwrap()
                .warning_held
        );
    }

    #[test]
    fn config_refresh_preserves_configured_monitor_toggles_for_webui() {
        let mut cfg = status_cache_test_config();
        let mut status = StatusData::default();
        apply_status_cache_config(&mut status, &cfg);
        assert!(status.bilibili.enable_danmaku_command);

        let youtube = status.youtube.expect("youtube status should be present");
        assert!(!youtube.enable_monitor);
        assert_eq!(youtube.channel_name, "yt-channel");
        assert_eq!(youtube.channel_id, "ytid");

        let twitch = status.twitch.expect("twitch status should be present");
        assert!(!twitch.enable_monitor);
        assert_eq!(twitch.channel_name, "tw-channel");
        assert_eq!(twitch.channel_id, "twid");

        let priority = status
            .priority_channel
            .expect("priority status should be present");
        assert!(priority.enabled);
        assert!(priority.auto_restart);
        assert_eq!(priority.channel_name, "priority-channel");
        assert_eq!(priority.default_area, 235);

        cfg.youtube.enable_monitor = true;
        cfg.twitch.enable_monitor = true;
        let mut status = StatusData::default();
        apply_status_cache_config(&mut status, &cfg);
        assert!(status.bilibili.enable_danmaku_command);
        assert!(status.youtube.expect("youtube status").enable_monitor);
        assert!(status.twitch.expect("twitch status").enable_monitor);
        let priority = status.priority_channel.expect("priority status");
        assert!(priority.enabled);
        assert!(priority.auto_restart);
    }

    #[test]
    fn a_future_lock_till_stays_on_the_card_and_a_past_one_clears_it() {
        use crate::plugins::bilibili::BiliRoomLock;

        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let mut status = BiliStatus::default();
        let locked = BiliRoomLock {
            is_locked: true,
            lock_till: now + 3600,
            hidden_till: 0,
            live_status: 0,
        };
        status.apply_room_lock(&locked);
        assert!(status.room_locked);
        assert_eq!(status.lock_till, Some(locked.lock_till));

        status.apply_room_lock(&BiliRoomLock {
            lock_till: 1_700_000_000,
            ..locked
        });
        assert!(!status.room_locked);
        assert_eq!(status.lock_till, None);
    }
}
