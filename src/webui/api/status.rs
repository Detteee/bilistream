use super::*;
use crate::plugins::source_status::SourceStatus;
use crate::webui::state::{BiliAccountSourceState, StatusSource};
use std::sync::Mutex;
use std::time::Instant;

pub(crate) static STATUS_REFRESH_WORKER_STARTED: AtomicBool = AtomicBool::new(false);

/// Account facts (profile, follower, permissions) change on the scale of
/// minutes, so the status worker leans on a small TTL instead of calling
/// Bilibili three times on every 15 s cycle.
const ACCOUNT_OK_TTL: Duration = Duration::from_secs(10 * 60);
const ACCOUNT_ERROR_TTL: Duration = Duration::from_secs(60);

/// Last account refresh: `(dede_user_id, attempted_at, succeeded)`.
static ACCOUNT_REFRESH: Mutex<Option<(String, Instant, bool)>> = Mutex::new(None);

fn record_source_check_error(cfg: &Config, source: StatusSource, error: &str) {
    let diagnostic = crate::logging::safe_diagnostic(error);
    crate::webui::state::refresh_status_cache_config_from(cfg);
    crate::config::with_current_config(cfg, || {
        update_status_cache_with(|status| {
            status.set_check_error(source, Some(diagnostic));
        });
    });
}

/// True when cached account facts should be replaced; records the attempt.
/// A different `dede_user_id` is always due, so a credential edit lands at once.
fn account_refresh_due(uid: &str) -> bool {
    let mut refresh = ACCOUNT_REFRESH.lock().unwrap_or_else(|e| e.into_inner());
    account_refresh_due_at(&mut refresh, uid, Instant::now())
}

/// TTL decision for one attempt, split out so it can be tested without
/// sleeping. `refresh` is the last attempt `(dede_user_id, attempted_at,
/// succeeded)` and is replaced by the current one.
fn account_refresh_due_at(
    refresh: &mut Option<(String, Instant, bool)>,
    uid: &str,
    now: Instant,
) -> bool {
    if let Some((cached_uid, at, ok)) = refresh.as_ref() {
        let ttl = if *ok {
            ACCOUNT_OK_TTL
        } else {
            ACCOUNT_ERROR_TTL
        };
        if cached_uid == uid && now.duration_since(*at) < ttl {
            return false;
        }
    }
    *refresh = Some((uid.to_string(), now, false));
    true
}

/// Marks the attempt admitted by [`account_refresh_due`] as successful.
fn account_refresh_finished(ok: bool) {
    let mut refresh = ACCOUNT_REFRESH.lock().unwrap_or_else(|e| e.into_inner());
    account_refresh_finished_at(&mut refresh, ok);
}

/// Records the outcome of the admitted attempt; the TTL then follows it.
fn account_refresh_finished_at(refresh: &mut Option<(String, Instant, bool)>, ok: bool) {
    if let Some((_, _, state)) = refresh.as_mut() {
        *state = ok;
    }
}

pub async fn refresh_status_cache_config() {
    if let Ok(cfg) = load_config().await {
        refresh_status_cache_config_from(&cfg);
    }
}

// Refresh live status in background (like refresh buttons)
pub async fn refresh_live_status_background() {
    // Spawn background tasks to refresh live status without blocking
    tokio::spawn(async {
        let _ = refresh_youtube_status().await;
    });

    tokio::spawn(async {
        let _ = refresh_twitch_status().await;
    });

    tokio::spawn(async {
        let _ = refresh_niconico_status().await;
    });
}

pub struct StatusRefreshWorker(tokio::task::JoinHandle<()>);

impl Drop for StatusRefreshWorker {
    fn drop(&mut self) {
        self.0.abort();
        STATUS_REFRESH_WORKER_STARTED.store(false, Ordering::SeqCst);
    }
}

pub fn start_status_refresh_worker() -> Option<StatusRefreshWorker> {
    if STATUS_REFRESH_WORKER_STARTED.swap(true, Ordering::SeqCst) {
        return None;
    }

    Some(StatusRefreshWorker(tokio::spawn(async {
        loop {
            let interval_secs = match refresh_status_snapshot().await {
                Ok(interval_secs) => interval_secs.max(5),
                Err(e) => {
                    tracing::debug!("WebUI status refresh skipped: {}", e);
                    15
                }
            };

            // Sleep until the poll interval elapses or a state change asks for
            // an immediate refresh.
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(interval_secs)) => {}
                _ = crate::webui::state::status_refresh_requested() => {}
            }
        }
    })))
}

pub(crate) async fn refresh_status_snapshot() -> Result<u64, String> {
    let cfg = load_config().await.map_err(|e| e.to_string())?;
    refresh_status_cache_config_from(&cfg);

    if let Err(e) = refresh_bilibili_status_cache_with_config(&cfg).await {
        tracing::warn!(
            "[B站] 状态刷新失败：{}",
            crate::logging::safe_diagnostic(&e.to_string())
        );
    }

    if cfg.youtube.enable_monitor && !cfg.youtube.channel_id.is_empty() {
        if let Err(e) = refresh_youtube_status_cache_with_config(&cfg).await {
            tracing::warn!(
                "[YT] 状态刷新失败：{}",
                crate::logging::safe_diagnostic(&e.to_string())
            );
        }
    } else if !platform_channel_configured(&cfg.youtube.channel_name, &cfg.youtube.channel_id) {
        crate::config::with_current_config(&cfg, || {
            update_status_cache_with(|status| status.youtube = None)
        });
    }

    if cfg.twitch.enable_monitor && !cfg.twitch.channel_id.is_empty() {
        if let Err(e) = refresh_twitch_status_cache_with_config(&cfg).await {
            tracing::warn!(
                "[TW] 状态刷新失败：{}",
                crate::logging::safe_diagnostic(&e.to_string())
            );
        }
    } else if !platform_channel_configured(&cfg.twitch.channel_name, &cfg.twitch.channel_id) {
        crate::config::with_current_config(&cfg, || {
            update_status_cache_with(|status| status.twitch = None)
        });
    }

    if cfg.niconico.enable_monitor && crate::plugins::niconico_configured(&cfg.niconico) {
        if let Err(e) = refresh_niconico_status_cache_with_config(&cfg).await {
            tracing::warn!(
                "[NC] 状态刷新失败：{}",
                crate::logging::safe_diagnostic(&e.to_string())
            );
        }
    } else if !crate::plugins::niconico_configured(&cfg.niconico) {
        crate::config::with_current_config(&cfg, || {
            update_status_cache_with(|status| status.niconico = None)
        });
    }

    if cfg.priority_channel.enabled && !cfg.priority_channel.channel_name.is_empty() {
        if let Err(e) = refresh_priority_channel_status_cache_with_config(&cfg).await {
            tracing::warn!(
                "优先频道状态刷新失败：{}",
                crate::logging::safe_diagnostic(&e.to_string())
            );
        }
    }

    Ok(cfg.interval)
}

pub(crate) async fn refresh_bilibili_status_cache_with_config(cfg: &Config) -> Result<(), String> {
    // The room number is configuration, not a live fact. Publishing it before
    // the fetch below keeps the overview card linkable while Bilibili is
    // unreachable — the refresh then fails early and never reaches the cache.
    crate::config::with_current_config(cfg, || {
        update_status_cache_with(|status| {
            status.bilibili.room = cfg.bililive.room.into();
        })
    });

    let live = get_bili_live_status(cfg.bililive.room)
        .await
        .map_err(|e| e.to_string())?;
    // get_info has no ban clock. A failed room_init leaves the last lock in place.
    let room_lock = if cfg.bililive.room > 0 {
        get_bili_room_lock(cfg.bililive.room).await.ok()
    } else {
        None
    };

    crate::config::with_current_config(cfg, || {
        update_status_cache_with(|status| {
            status.bilibili.apply_live_status(&live);
            status.bilibili.enable_danmaku_command = cfg.bililive.enable_danmaku_command;
            if let Some(lock) = &room_lock {
                status.bilibili.apply_room_lock(lock);
            }
        })
    });

    // Account identity and diagnostics: best-effort, TTL-gated, never block
    // the live status. A failure keeps the last good values for the next try
    // but is reported as `request-failed`, so the UI can say so instead of
    // showing nothing.
    let credentials = &cfg.bililive.credentials;
    if credentials.sessdata.trim().is_empty() {
        crate::config::with_current_config(cfg, || {
            update_status_cache_with(|status| {
                status.bilibili.account_identity_state = BiliAccountSourceState::Unavailable;
                status.bilibili.account_diagnostics_state = BiliAccountSourceState::Unavailable;
            })
        });
    } else if account_refresh_due(&credentials.dede_user_id) {
        let (profile, diagnostics) = tokio::join!(
            get_bili_profile(credentials),
            get_bili_account_diagnostics(credentials),
        );
        account_refresh_finished(diagnostics.is_ok());
        let identity_state = if profile.uname.is_some() {
            BiliAccountSourceState::Ok
        } else {
            BiliAccountSourceState::RequestFailed
        };
        let diagnostics_state = if diagnostics.is_ok() {
            BiliAccountSourceState::Ok
        } else {
            BiliAccountSourceState::RequestFailed
        };
        if let Err(error) = &diagnostics {
            tracing::debug!(
                "[B站] 账号资料刷新失败：{}",
                crate::logging::safe_diagnostic(error)
            );
        }
        crate::config::with_current_config(cfg, || {
            update_status_cache_with(|status| {
                status.bilibili.account_identity_state = identity_state;
                status.bilibili.account_diagnostics_state = diagnostics_state;
                if profile.uname.is_some() {
                    status.bilibili.apply_account_identity(profile);
                }
                if let Ok(diag) = diagnostics {
                    status.bilibili.apply_account_diagnostics(diag);
                }
            })
        });
    }

    Ok(())
}

pub(crate) async fn refresh_youtube_status_cache_with_config(cfg: &Config) -> Result<(), String> {
    if cfg.youtube.channel_id.is_empty() {
        return Err("尚未配置 YouTube 频道".to_string());
    }

    // Same selection the monitor loop runs on, minus the yt-dlp URL lookup.
    let source = match crate::plugins::youtube::get_youtube_target_metadata(cfg).await {
        Ok(source) => source,
        Err(error) => {
            record_source_check_error(cfg, StatusSource::YouTube, &error.to_string());
            return Err(error.to_string());
        }
    };

    let area_name = crate::plugins::area_name_or_unknown(cfg.youtube.area_v2);

    crate::config::with_current_config(cfg, || {
        update_status_cache_with(|status| {
            status.youtube = Some(YtStatus {
                is_live: source.is_live,
                source_state: crate::webui::state::SourceState::from_check(
                    cfg.youtube.enable_monitor,
                    source.is_live,
                    false,
                    false,
                ),
                enable_monitor: cfg.youtube.enable_monitor,
                warning_held: crate::plugins::danmaku::source_warning_held(cfg, "YT"),
                title: source.title,
                topic: source.topic,
                check_error: None,
                // Only a live broadcast has a cover: the platform CDN path is
                // built from the video id, never fetched here.
                thumbnail: if source.is_live {
                    crate::plugins::stream_thumbnail_url(
                        "YT",
                        &cfg.youtube.channel_id,
                        source.video_id.as_deref(),
                        None,
                    )
                } else {
                    None
                },
                channel_name: cfg.youtube.channel_name.clone(),
                channel_id: cfg.youtube.channel_id.clone(),
                quality: cfg.youtube.quality.clone(),
                area_id: cfg.youtube.area_v2,
                area_name,
                crop_enabled: cfg.youtube.crop.is_some(),
                ffmpeg_cache_enabled: cfg.youtube.ffmpeg_cache.enabled,
                ffmpeg_cache_latency_secs: cfg.youtube.ffmpeg_cache.latency_secs,
            });
        })
    });

    Ok(())
}

pub(crate) async fn refresh_twitch_status_cache_with_config(cfg: &Config) -> Result<(), String> {
    if cfg.twitch.channel_id.is_empty() {
        return Err("尚未配置 Twitch 频道".to_string());
    }

    let (is_live, game, title, _) =
        match crate::plugins::get_twitch_status(&cfg.twitch.channel_id).await {
            Ok(status) => status,
            Err(error) => {
                record_source_check_error(cfg, StatusSource::Twitch, &error.to_string());
                return Err(error.to_string());
            }
        };
    let area_name = crate::plugins::area_name_or_unknown(cfg.twitch.area_v2);

    crate::config::with_current_config(cfg, || {
        update_status_cache_with(|status| {
            status.twitch = Some(TwStatus {
                is_live,
                source_state: crate::webui::state::SourceState::from_check(
                    cfg.twitch.enable_monitor,
                    is_live,
                    false,
                    false,
                ),
                enable_monitor: cfg.twitch.enable_monitor,
                warning_held: crate::plugins::danmaku::source_warning_held(cfg, "TW"),
                title,
                game,
                check_error: None,
                // Twitch's preview CDN needs only the channel login.
                thumbnail: if is_live {
                    crate::plugins::stream_thumbnail_url("TW", &cfg.twitch.channel_id, None, None)
                } else {
                    None
                },
                channel_name: cfg.twitch.channel_name.clone(),
                channel_id: cfg.twitch.channel_id.clone(),
                quality: cfg.twitch.quality.clone(),
                area_id: cfg.twitch.area_v2,
                area_name,
                crop_enabled: cfg.twitch.crop.is_some(),
                ffmpeg_cache_enabled: cfg.twitch.ffmpeg_cache.enabled,
                ffmpeg_cache_latency_secs: cfg.twitch.ffmpeg_cache.latency_secs,
            });
        })
    });

    Ok(())
}

pub(crate) async fn refresh_niconico_status_cache_with_config(cfg: &Config) -> Result<(), String> {
    if !crate::plugins::niconico_configured(&cfg.niconico) {
        return Err("尚未配置 Niconico 频道".to_string());
    }

    let SourceStatus {
        is_live,
        title,
        start_time: scheduled_start,
        video_id: live_id,
        ..
    } = match crate::plugins::get_niconico_status(&cfg.niconico).await {
        Ok(status) => status,
        Err(error) => {
            record_source_check_error(cfg, StatusSource::Niconico, &error.to_string());
            return Err(error.to_string());
        }
    };
    let area_name = crate::plugins::area_name_or_unknown(cfg.niconico.area_v2);
    let (channel_id, channel_name) = crate::plugins::niconico_channel_identity(&cfg.niconico);

    let snapshot = NicoStatus {
        is_live,
        source_state: crate::webui::state::SourceState::from_check(
            cfg.niconico.enable_monitor,
            is_live,
            scheduled_start.is_some(),
            false,
        ),
        enable_monitor: cfg.niconico.enable_monitor,
        warning_held: crate::plugins::danmaku::source_warning_held(cfg, "NC"),
        title,
        check_error: None,
        channel_name,
        channel_id,
        live_id,
        // Niconico covers need a per-program API call; out of scope for now.
        thumbnail: None,
        scheduled_start: scheduled_start.map(|start| start.to_rfc3339()),
        quality: cfg.niconico.quality.clone(),
        area_id: cfg.niconico.area_v2,
        area_name,
        crop_enabled: cfg.niconico.crop.is_some(),
        ffmpeg_cache_enabled: cfg.niconico.ffmpeg_cache.enabled,
        ffmpeg_cache_latency_secs: cfg.niconico.ffmpeg_cache.latency_secs,
    };
    crate::config::with_current_config(cfg, || {
        update_status_cache_with(|status| status.niconico = Some(snapshot));
    });

    Ok(())
}

pub(crate) async fn refresh_priority_channel_status_cache_with_config(
    cfg: &Config,
) -> Result<(), String> {
    if !cfg.priority_channel.enabled {
        return Err("优先频道未启用".to_string());
    }

    if cfg.priority_channel.channel_name.is_empty() {
        return Err("尚未配置优先频道".to_string());
    }

    // Metadata only: the panel shows what the platforms report, while the
    // background monitor additionally confirms a playable stream URL before it
    // switches, so the panel can read live slightly before a switch happens.
    let liveness = match crate::plugins::resolve_priority_channel_liveness(cfg).await {
        Ok(liveness) => liveness,
        Err(error) => {
            record_source_check_error(cfg, StatusSource::Priority, &error.to_string());
            return Err(error.to_string());
        }
    };
    let platform = liveness
        .platform
        .map(|platform| platform.api_name().to_string());
    let title = liveness.title;

    crate::config::with_current_config(cfg, || {
        update_status_cache_with(|status| {
            status.priority_channel = Some(PriorityChannelStatus {
                enabled: cfg.priority_channel.enabled,
                source_state: crate::webui::state::SourceState::from_check(
                    cfg.priority_channel.enabled,
                    platform.is_some(),
                    false,
                    false,
                ),
                auto_restart: cfg.priority_channel.auto_restart,
                warning_held: crate::plugins::danmaku::priority_warning_held(cfg),
                channel_name: cfg.priority_channel.channel_name.clone(),
                is_live: platform.is_some(),
                platform,
                title,
                check_error: None,
                default_area: cfg.priority_channel.default_area,
                default_area_name: crate::plugins::get_area_name(cfg.priority_channel.default_area),
            });
        })
    });

    Ok(())
}

pub(crate) async fn current_network_status() -> NetworkStatus {
    // A live room may be fed by another node. Zero progress is also valid for
    // a stalled local publisher, so metrics alone cannot indicate ownership.
    if !crate::plugins::is_ffmpeg_running().await {
        return NetworkStatus::default();
    }
    let hls_cache_active = is_ffmpeg_hls_cache_active();
    let network_stats = get_ffmpeg_network_stats();
    NetworkStatus {
        ffmpeg_running: true,
        stream_speed: get_ffmpeg_speed(),
        stream_cache_speed: if hls_cache_active {
            get_ffmpeg_cache_speed()
        } else {
            None
        },
        stream_bitrate_kbps: network_stats.push_bitrate_kbps,
        stream_cache_bitrate_kbps: if hls_cache_active {
            network_stats.cache_bitrate_kbps
        } else {
            None
        },
        stream_fps: network_stats.push_fps,
        stream_frame: network_stats.push_frame,
        stream_time_secs: network_stats.push_time_secs,
        stream_cache_time_secs: if hls_cache_active {
            network_stats.cache_time_secs
        } else {
            None
        },
        hls_cache_active,
        stream_bitrate_history: network_stats.push_bitrate_history,
        stream_cache_bitrate_history: if hls_cache_active {
            network_stats.cache_bitrate_history
        } else {
            Vec::new()
        },
    }
}

pub(crate) async fn apply_realtime_stream_metrics(bili: &mut BiliStatus) {
    let network = current_network_status().await;
    bili.stream_quality = if network.ffmpeg_running {
        network.stream_speed.map(|speed| {
            if speed > 0.97 {
                "流畅".to_string()
            } else if speed > 0.94 {
                "波动".to_string()
            } else {
                "卡顿".to_string()
            }
        })
    } else {
        None
    };
    bili.apply_network(network);
}

pub async fn get_status() -> impl IntoResponse {
    let local_node_is_active_owner = match load_config().await {
        Ok(cfg) => {
            refresh_status_cache_config_from(&cfg);
            crate::cluster::local_node_is_active_owner(&cfg)
        }
        Err(e) => {
            if get_status_cache().is_some() {
                tracing::debug!("Skipped status config refresh: {}", e);
            } else {
                // Only log error if it's not a "file not found" error (expected on first run)
                let is_not_found = e.to_string().contains("No such file");
                if !is_not_found {
                    tracing::error!(
                        "配置加载失败：{}",
                        crate::logging::safe_diagnostic(&e.to_string())
                    );
                }

                let error_msg = if e.to_string().contains("Permission denied") {
                    format!("配置文件权限错误：{}。请确保 config.json 文件存在且有读取权限，或在可执行文件所在目录运行程序。", e)
                } else if is_not_found {
                    "配置文件不存在，请完成首次设置".to_string()
                } else {
                    format!("配置加载失败：{}", e)
                };
                return (
                    StatusCode::OK,
                    Json(ApiResponse::<()> {
                        success: false,
                        data: None,
                        message: Some(error_msg),
                    }),
                )
                    .into_response();
            }

            // Preserve the cached view if config cannot be loaded, since the
            // local cluster identity cannot be resolved reliably.
            true
        }
    };

    let mut status = get_status_cache().unwrap_or_default();
    apply_effective_local_monitor_state(&mut status, local_node_is_active_owner);
    apply_realtime_stream_metrics(&mut status.bilibili).await;

    (
        StatusCode::OK,
        Json(ApiResponse {
            success: true,
            data: Some(status),
            message: None,
        }),
    )
        .into_response()
}

pub(crate) fn apply_effective_local_monitor_state(status: &mut StatusData, is_active_owner: bool) {
    if is_active_owner {
        return;
    }

    status.bilibili.enable_danmaku_command = false;
    if let Some(youtube) = status.youtube.as_mut() {
        youtube.enable_monitor = false;
    }
    if let Some(twitch) = status.twitch.as_mut() {
        twitch.enable_monitor = false;
    }
    if let Some(niconico) = status.niconico.as_mut() {
        niconico.enable_monitor = false;
    }
    // A standby runs no monitor at all, priority channel included. Demotion
    // persists all-off into config; this mask covers the window before that
    // save and any stale status cache.
    if let Some(priority) = status.priority_channel.as_mut() {
        priority.enabled = false;
        priority.auto_restart = false;
    }
}

pub async fn get_network_status() -> Json<ApiResponse<NetworkStatus>> {
    Json(ApiResponse {
        success: true,
        data: Some(current_network_status().await),
        message: None,
    })
}

// Refresh YouTube status (fetch fresh data and update cache)
pub async fn refresh_youtube_status() -> Json<ApiResponse<()>> {
    let cfg = match load_config().await {
        Ok(c) => c,
        Err(e) => {
            return Json(ApiResponse {
                success: false,
                data: None,
                message: Some(format!("配置读取失败：{}", e)),
            });
        }
    };

    if cfg.youtube.channel_id.is_empty() {
        return Json(ApiResponse {
            success: false,
            data: None,
            message: Some("尚未配置 YouTube 频道".to_string()),
        });
    }

    match refresh_youtube_status_cache_with_config(&cfg).await {
        Ok(()) => Json(ApiResponse {
            success: true,
            data: Some(()),
            message: Some("YouTube 状态已刷新".to_string()),
        }),
        Err(e) => Json(ApiResponse {
            success: false,
            data: None,
            message: Some(format!("获取 YouTube 状态失败：{}", e)),
        }),
    }
}

// Refresh Twitch status (fetch fresh data and update cache)
pub async fn refresh_twitch_status() -> Json<ApiResponse<()>> {
    let cfg = match load_config().await {
        Ok(c) => c,
        Err(e) => {
            return Json(ApiResponse {
                success: false,
                data: None,
                message: Some(format!("配置读取失败：{}", e)),
            });
        }
    };

    if cfg.twitch.channel_id.is_empty() {
        return Json(ApiResponse {
            success: false,
            data: None,
            message: Some("尚未配置 Twitch 频道".to_string()),
        });
    }

    match refresh_twitch_status_cache_with_config(&cfg).await {
        Ok(()) => Json(ApiResponse {
            success: true,
            data: Some(()),
            message: Some("Twitch 状态已刷新".to_string()),
        }),
        Err(e) => Json(ApiResponse {
            success: false,
            data: None,
            message: Some(format!("获取 Twitch 状态失败：{}", e)),
        }),
    }
}

pub async fn refresh_niconico_status() -> Json<ApiResponse<()>> {
    let cfg = match load_config().await {
        Ok(c) => c,
        Err(e) => {
            return Json(ApiResponse {
                success: false,
                data: None,
                message: Some(format!("配置读取失败：{}", e)),
            });
        }
    };

    if !crate::plugins::niconico_configured(&cfg.niconico) {
        return Json(ApiResponse {
            success: false,
            data: None,
            message: Some("尚未配置 Niconico 频道".to_string()),
        });
    }

    match refresh_niconico_status_cache_with_config(&cfg).await {
        Ok(()) => Json(ApiResponse {
            success: true,
            data: Some(()),
            message: Some("Niconico 状态已刷新".to_string()),
        }),
        Err(e) => Json(ApiResponse {
            success: false,
            data: None,
            message: Some(format!("获取 Niconico 状态失败：{}", e)),
        }),
    }
}

// Refresh Priority Channel status (fetch fresh data and update cache)
pub async fn refresh_priority_channel_status() -> Json<ApiResponse<()>> {
    let cfg = match load_config().await {
        Ok(c) => c,
        Err(e) => {
            return Json(ApiResponse {
                success: false,
                data: None,
                message: Some(format!("配置读取失败：{}", e)),
            });
        }
    };

    if !cfg.priority_channel.enabled {
        return Json(ApiResponse {
            success: false,
            data: None,
            message: Some("优先频道未启用".to_string()),
        });
    }

    if cfg.priority_channel.channel_name.is_empty() {
        return Json(ApiResponse {
            success: false,
            data: None,
            message: Some("尚未配置优先频道".to_string()),
        });
    }

    match refresh_priority_channel_status_cache_with_config(&cfg).await {
        Ok(()) => Json(ApiResponse {
            success: true,
            data: Some(()),
            message: Some("优先频道状态已刷新".to_string()),
        }),
        Err(e) => Json(ApiResponse {
            success: false,
            data: None,
            message: Some(format!("获取优先频道状态失败：{}", e)),
        }),
    }
}

pub(crate) async fn niconico_session_status(
) -> Result<Json<ApiResponse<crate::plugins::niconico_session::SessionStatus>>, StatusCode> {
    let cfg = load_config()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(ApiResponse {
        success: true,
        data: Some(crate::plugins::niconico_session::status(&cfg)),
        message: None,
    }))
}
pub(crate) async fn check_niconico_session(
) -> Result<Json<ApiResponse<crate::plugins::niconico_session::SessionStatus>>, StatusCode> {
    let cfg = load_config()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Ok(Json(ApiResponse {
        success: true,
        data: Some(crate::plugins::niconico_session::check(&cfg, true).await),
        message: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_refresh_is_due_when_nothing_was_attempted() {
        let now = Instant::now();
        let mut refresh = None;
        assert!(account_refresh_due_at(&mut refresh, "42", now));
        assert_eq!(
            refresh
                .as_ref()
                .map(|(uid, at, ok)| (uid.as_str(), *at == now, *ok)),
            Some(("42", true, false))
        );
    }

    #[test]
    fn account_refresh_respects_the_ok_and_error_ttls() {
        let start = Instant::now();
        let mut ok = Some(("42".to_string(), start, true));
        assert!(!account_refresh_due_at(
            &mut ok,
            "42",
            start + Duration::from_secs(9 * 60)
        ));
        assert!(account_refresh_due_at(
            &mut ok,
            "42",
            start + Duration::from_secs(11 * 60)
        ));

        let mut failed = Some(("42".to_string(), start, false));
        assert!(!account_refresh_due_at(
            &mut failed,
            "42",
            start + Duration::from_secs(30)
        ));
        assert!(account_refresh_due_at(
            &mut failed,
            "42",
            start + Duration::from_secs(61)
        ));
    }

    #[test]
    fn account_refresh_is_always_due_after_a_credential_change() {
        let start = Instant::now();
        let mut refresh = Some(("42".to_string(), start, true));
        assert!(account_refresh_due_at(
            &mut refresh,
            "43",
            start + Duration::from_secs(5)
        ));
        assert_eq!(
            refresh.as_ref().map(|(uid, _, ok)| (uid.as_str(), *ok)),
            Some(("43", false))
        );
    }

    #[test]
    fn a_successful_attempt_switches_the_ttl_to_ten_minutes() {
        let start = Instant::now();
        let mut refresh = None;
        assert!(account_refresh_due_at(&mut refresh, "42", start));
        account_refresh_finished_at(&mut refresh, true);
        assert!(!account_refresh_due_at(
            &mut refresh,
            "42",
            start + Duration::from_secs(9 * 60)
        ));
        assert!(account_refresh_due_at(
            &mut refresh,
            "42",
            start + Duration::from_secs(11 * 60)
        ));
    }
}
