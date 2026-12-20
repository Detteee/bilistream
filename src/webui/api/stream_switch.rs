//! Stream-switch command and existing monitor/config orchestration.
use super::config::{
    niconico_monitor_reload_needed, twitch_monitor_reload_needed, youtube_monitor_reload_needed,
};
use super::ApiResponse;
use crate::cluster::{monitored_config_version, sync_monitored_config_after_change};
use crate::config::{load_config, Config};
use crate::logging::safe_text;
use crate::plugins::set_config_updated;
use crate::plugins::twitch::channel_id_from_url;
use crate::webui::state::{
    get_status_cache, refresh_status_cache_config_from, update_status_cache, NicoStatus, TwStatus,
    YtStatus,
};
use axum::{http::StatusCode, Json};
use serde::Deserialize;

// Switch to a Holodex stream
#[derive(Deserialize)]
pub struct SwitchStreamRequest {
    pub channel_id: String,
    #[serde(default)]
    pub video_id: Option<String>,
    pub area_id: Option<u64>,
    pub title: Option<String>,
    pub topic_id: Option<String>,
    pub status: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub external_link: Option<String>,
    #[serde(default)]
    pub twitch_channel_id: Option<String>,
}

fn lookup_platform_id_from_channels(
    channels_json: &serde_json::Value,
    youtube_channel_id: &str,
    platform: &str,
) -> Option<String> {
    let channels = channels_json.get("channels")?.as_array()?;
    for channel in channels {
        let platforms = channel.get("platforms")?;
        if platforms.get("youtube").and_then(|v| v.as_str()) != Some(youtube_channel_id) {
            continue;
        }
        let id = platforms.get(platform).and_then(|v| v.as_str())?.trim();
        if !id.is_empty() {
            return Some(id.to_string());
        }
    }
    None
}

fn lookup_twitch_id_from_channels(
    channels_json: &serde_json::Value,
    youtube_channel_id: &str,
) -> Option<String> {
    lookup_platform_id_from_channels(channels_json, youtube_channel_id, "twitch")
}

fn lookup_niconico_id_from_channels(
    channels_json: &serde_json::Value,
    youtube_channel_id: &str,
) -> Option<String> {
    lookup_platform_id_from_channels(channels_json, youtube_channel_id, "niconico")
        .map(|id| crate::plugins::normalize_channel_id(&id))
        .filter(|id| !id.is_empty())
}

fn lookup_niconico_name_from_channels(
    channels_json: &serde_json::Value,
    youtube_channel_id: &str,
) -> Option<String> {
    let channels = channels_json.get("channels")?.as_array()?;
    for channel in channels {
        let platforms = channel.get("platforms")?;
        if platforms.get("youtube").and_then(|v| v.as_str()) != Some(youtube_channel_id) {
            continue;
        }
        let niconico_name = channel
            .get("niconico_name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|name| !name.is_empty());
        let name = channel
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|name| !name.is_empty());
        return niconico_name.or(name).map(str::to_string);
    }
    None
}

/// Resolve the existing command precedence: explicit login, watch URL, roster.
fn twitch_channel_id(
    payload: &SwitchStreamRequest,
    channels_json: &serde_json::Value,
) -> Option<String> {
    payload
        .twitch_channel_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .map(|s| s.to_string())
        .or_else(|| {
            payload
                .external_link
                .as_deref()
                .and_then(channel_id_from_url)
        })
        .or_else(|| lookup_twitch_id_from_channels(channels_json, &payload.channel_id))
}

/// Saves the edited config or returns the refusal the browser renders. The
/// three platform branches share one wording, so a failed save reads the same
/// whichever handler it came from.
async fn save_stream_switch_config(cfg: &mut Config) -> Result<(), ApiResponse<()>> {
    match crate::config::save_config(cfg).await {
        Ok(()) => Ok(()),
        Err(error) => {
            tracing::error!(
                "监听目标配置保存失败：{}",
                crate::logging::safe_diagnostic(&error.to_string())
            );
            Err(ApiResponse {
                success: false,
                data: None,
                message: Some(format!("配置保存失败：{error}")),
            })
        }
    }
}

pub async fn switch_stream(
    Json(mut payload): Json<SwitchStreamRequest>,
) -> Result<ApiResponse<()>, StatusCode> {
    tracing::debug!(
        "收到频道切换请求 channel={} area={}",
        safe_text(&payload.channel_id, 64),
        payload
            .area_id
            .map(|id| id.to_string())
            .unwrap_or_else(|| "沿用当前分区".into())
    );

    let mut cfg = match load_config().await {
        Ok(c) => c,
        Err(e) => {
            tracing::error!(
                "配置读取失败：{}",
                crate::logging::safe_diagnostic(&e.to_string())
            );
            return Ok(ApiResponse {
                success: false,
                data: None,
                message: Some(format!("配置读取失败：{}", e)),
            });
        }
    };
    let log_node = safe_text(
        if cfg.cluster.node_id.is_empty() {
            "local"
        } else {
            &cfg.cluster.node_id
        },
        64,
    );
    let previous_cfg = cfg.clone();
    let old_monitored_config_version = monitored_config_version(&cfg);

    let target = match crate::plugins::youtube::YoutubeTarget::new(
        &payload.channel_id,
        payload.video_id.as_deref(),
    ) {
        Ok(target) => target,
        Err(message) => {
            return Ok(ApiResponse {
                success: false,
                data: None,
                message: Some(message),
            })
        }
    };
    payload.channel_id = target.channel_id().to_owned();
    if let Some(video) = target
        .video_id()
        .and_then(crate::plugins::youtube_index::cached_video)
    {
        if let Err(message) = target.validate_video(&video.snippet.channel_id, &video.id) {
            return Ok(ApiResponse {
                success: false,
                data: None,
                message: Some(message),
            });
        }
    }

    let channels_json: serde_json::Value = crate::storage::read_document("channels.json")
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if let Err(error) = crate::storage::reject_legacy_channels(&channels_json) {
        tracing::error!("频道切换被拒绝：{error}");
        return Ok(ApiResponse {
            success: false,
            data: None,
            message: Some(error.to_string()),
        });
    }

    // Find channel name: channels[].platforms.youtube
    let mut channel_name = None;
    if let Some(channels) = channels_json.get("channels").and_then(|v| v.as_array()) {
        for channel in channels {
            if let Some(platforms) = channel.get("platforms") {
                if let Some(yt_id) = platforms.get("youtube").and_then(|v| v.as_str()) {
                    if yt_id == payload.channel_id {
                        channel_name = channel
                            .get("name")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        break;
                    }
                }
            }
        }
    }

    // If channel name not found in channels.json, fetch from Holodex API
    if channel_name.is_none() {
        if let Some(ref api_key) = cfg.holodex_api_key {
            if !api_key.is_empty() {
                let url = format!("https://holodex.net/api/v2/channels/{}", payload.channel_id);
                if let Ok(client) = crate::plugins::http::pooled_client(None) {
                    if let Ok(response) = client
                        .get(&url)
                        .header("X-APIKEY", api_key)
                        .timeout(std::time::Duration::from_secs(15))
                        .send()
                        .await
                    {
                        if response.status().is_success() {
                            if let Ok(channel_data) = crate::plugins::http::response_json_limited::<
                                serde_json::Value,
                            >(response)
                            .await
                            {
                                channel_name = channel_data
                                    .get("name")
                                    .and_then(|v| v.as_str())
                                    .map(|s| s.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    let channel_name = channel_name.unwrap_or_else(|| payload.channel_id.clone());

    let niconico_live_id = payload
        .external_link
        .as_deref()
        .and_then(crate::plugins::live_id_from_link);
    let is_niconico = payload
        .platform
        .as_deref()
        .is_some_and(|p| p.eq_ignore_ascii_case("niconico"))
        || niconico_live_id.is_some();
    let is_twitch = payload
        .platform
        .as_deref()
        .is_some_and(|p| p.eq_ignore_ascii_case("twitch"))
        || payload
            .external_link
            .as_deref()
            .and_then(channel_id_from_url)
            .is_some();

    if (is_twitch || is_niconico) && target.video_id().is_some() {
        return Ok(ApiResponse {
            success: false,
            data: None,
            message: Some("只有 YouTube 支持指定视频 ID".into()),
        });
    }

    if is_niconico {
        let niconico_channel_id =
            lookup_niconico_id_from_channels(&channels_json, &payload.channel_id)
                .unwrap_or_default();
        if niconico_channel_id.is_empty() && niconico_live_id.is_none() {
            return Ok(ApiResponse {
                success: false,
                data: None,
                message: Some(
                    "无法解析 Niconico 频道，请检查 external_link 或 channels.json".to_string(),
                ),
            });
        }

        let niconico_name = lookup_niconico_name_from_channels(&channels_json, &payload.channel_id)
            .unwrap_or_else(|| channel_name.clone());
        cfg.niconico.channel_id = niconico_channel_id;
        cfg.niconico.channel_name = niconico_name;
        cfg.niconico.live_id = niconico_live_id.clone().unwrap_or_default();
        if let Some(area_id) = payload.area_id {
            cfg.niconico.area_v2 = area_id;
        }
        crate::crop::on_target_change(
            &mut cfg.niconico.crop,
            &previous_cfg.niconico.channel_id,
            Some(previous_cfg.niconico.live_id.as_str()),
            &cfg.niconico.channel_id,
            Some(cfg.niconico.live_id.as_str()),
        );

        if let Err(refusal) = save_stream_switch_config(&mut cfg).await {
            return Ok(refusal);
        }

        tracing::info!(
            "{} [NC] {} 监听目标配置已更新；分区：{}",
            crate::logging::node_tag(&log_node),
            safe_text(&cfg.niconico.channel_name, 64),
            crate::plugins::danmaku::area_label(cfg.niconico.area_v2)
        );

        if niconico_monitor_reload_needed(&previous_cfg, &cfg) {
            set_config_updated();
        }
        refresh_status_cache_config_from(&cfg);

        let sync_message = if old_monitored_config_version != monitored_config_version(&cfg) {
            sync_monitored_config_after_change().await
        } else {
            String::new()
        };

        let is_live = payload
            .status
            .as_ref()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_lowercase() == "live")
            .unwrap_or(false);
        let stream_title = payload.title.unwrap_or_else(|| "未知标题".to_string());

        let mut current_cache = get_status_cache().unwrap_or_default();
        let nico_area_name = crate::plugins::area_name_or_unknown(cfg.niconico.area_v2);

        let (nico_channel_id, nico_channel_name) =
            crate::plugins::niconico_channel_identity(&cfg.niconico);
        current_cache.niconico = Some(NicoStatus {
            is_live,
            source_state: crate::webui::state::SourceState::from_check(
                cfg.niconico.enable_monitor,
                is_live,
                false,
                false,
            ),
            enable_monitor: cfg.niconico.enable_monitor,
            warning_held: crate::plugins::danmaku::source_warning_held(&cfg, "NC"),
            title: Some(stream_title),
            check_error: None,
            channel_name: nico_channel_name,
            channel_id: nico_channel_id,
            live_id: niconico_live_id,
            thumbnail: None,
            scheduled_start: None,
            quality: cfg.niconico.quality.clone(),
            area_id: cfg.niconico.area_v2,
            area_name: nico_area_name,
            crop_enabled: cfg.niconico.crop.is_some(),
            ffmpeg_cache_enabled: cfg.niconico.ffmpeg_cache.enabled,
            ffmpeg_cache_latency_secs: cfg.niconico.ffmpeg_cache.latency_secs,
        });

        update_status_cache(current_cache);

        return Ok(ApiResponse {
            success: true,
            data: Some(()),
            message: Some(format!(
                "已切换到 Niconico {} (分区：{}) - {}{}",
                cfg.niconico.channel_name,
                cfg.niconico.area_v2,
                if is_live { "直播中" } else { "预定直播" },
                sync_message
            )),
        });
    }

    if is_twitch {
        let twitch_channel_id = twitch_channel_id(&payload, &channels_json);

        let twitch_channel_id = match twitch_channel_id {
            Some(id) => id,
            None => {
                return Ok(ApiResponse {
                    success: false,
                    data: None,
                    message: Some(
                        "无法解析 Twitch 频道 ID，请检查 external_link 或 channels.json"
                            .to_string(),
                    ),
                });
            }
        };

        cfg.twitch.channel_id = twitch_channel_id.clone();
        cfg.twitch.channel_name = channel_name.clone();
        if let Some(area_id) = payload.area_id {
            cfg.twitch.area_v2 = area_id;
        }
        let previous_stream =
            crate::plugins::twitch_live::live_stream_id(&previous_cfg.twitch.channel_id);
        let next_stream = crate::plugins::twitch_live::live_stream_id(&cfg.twitch.channel_id);
        crate::crop::on_target_change(
            &mut cfg.twitch.crop,
            &previous_cfg.twitch.channel_id,
            previous_stream.as_deref(),
            &cfg.twitch.channel_id,
            next_stream.as_deref(),
        );

        if let Err(refusal) = save_stream_switch_config(&mut cfg).await {
            return Ok(refusal);
        }

        tracing::info!(
            "{} [TW] {} 监听目标配置已更新；分区：{}",
            crate::logging::node_tag(&log_node),
            safe_text(&cfg.twitch.channel_name, 64),
            crate::plugins::danmaku::area_label(cfg.twitch.area_v2)
        );

        if twitch_monitor_reload_needed(&previous_cfg, &cfg) {
            set_config_updated();
        }
        refresh_status_cache_config_from(&cfg);

        let sync_message = if old_monitored_config_version != monitored_config_version(&cfg) {
            sync_monitored_config_after_change().await
        } else {
            String::new()
        };

        let is_live = payload
            .status
            .as_ref()
            .filter(|s| !s.is_empty())
            .map(|s| s.to_lowercase() == "live")
            .unwrap_or(false);
        let stream_title = payload.title.unwrap_or_else(|| "未知标题".to_string());
        let stream_topic = payload.topic_id.unwrap_or_else(|| "未知".to_string());

        let mut current_cache = get_status_cache().unwrap_or_default();
        let tw_area_name = crate::plugins::area_name_or_unknown(cfg.twitch.area_v2);

        current_cache.twitch = Some(TwStatus {
            is_live,
            source_state: crate::webui::state::SourceState::from_check(
                cfg.twitch.enable_monitor,
                is_live,
                false,
                false,
            ),
            enable_monitor: cfg.twitch.enable_monitor,
            warning_held: crate::plugins::danmaku::source_warning_held(&cfg, "TW"),
            title: Some(stream_title.clone()),
            game: Some(stream_topic),
            check_error: None,
            thumbnail: None,
            channel_name: cfg.twitch.channel_name.clone(),
            channel_id: cfg.twitch.channel_id.clone(),
            quality: cfg.twitch.quality.clone(),
            area_id: cfg.twitch.area_v2,
            area_name: tw_area_name,
            crop_enabled: cfg.twitch.crop.is_some(),
            ffmpeg_cache_enabled: cfg.twitch.ffmpeg_cache.enabled,
            ffmpeg_cache_latency_secs: cfg.twitch.ffmpeg_cache.latency_secs,
        });

        update_status_cache(current_cache);

        return Ok(ApiResponse {
            success: true,
            data: Some(()),
            message: Some(format!(
                "已切换到 Twitch {} (分区：{}) - {}{}",
                cfg.twitch.channel_name,
                cfg.twitch.area_v2,
                if is_live { "直播中" } else { "预定直播" },
                sync_message
            )),
        });
    }

    cfg.youtube.channel_id = target.channel_id().to_owned();
    cfg.youtube.video_id = target.video_id().map(str::to_string);
    cfg.youtube.channel_name = channel_name;

    if let Some(area_id) = payload.area_id {
        cfg.youtube.area_v2 = area_id;
    }
    crate::crop::on_target_change(
        &mut cfg.youtube.crop,
        &previous_cfg.youtube.channel_id,
        previous_cfg.youtube.video_id.as_deref(),
        &cfg.youtube.channel_id,
        cfg.youtube.video_id.as_deref(),
    );

    // Save config as JSON
    if let Err(refusal) = save_stream_switch_config(&mut cfg).await {
        return Ok(refusal);
    }

    tracing::info!(
        "{} [YT] {} 监听目标配置已更新；分区：{}",
        crate::logging::node_tag(&log_node),
        safe_text(&cfg.youtube.channel_name, 64),
        crate::plugins::danmaku::area_label(cfg.youtube.area_v2)
    );

    if youtube_monitor_reload_needed(&previous_cfg, &cfg) {
        set_config_updated();
    }
    refresh_status_cache_config_from(&cfg);

    let sync_message = if old_monitored_config_version != monitored_config_version(&cfg) {
        sync_monitored_config_after_change().await
    } else {
        String::new()
    };

    // Use stream data from Holodex monitor (passed from frontend)
    let is_live = payload
        .status
        .as_ref()
        .filter(|s| !s.is_empty()) // Filter out empty strings
        .map(|s| s.to_lowercase() == "live")
        .unwrap_or(false);
    let stream_title = payload.title.unwrap_or_else(|| "未知标题".to_string());
    let stream_topic = payload.topic_id.unwrap_or_else(|| "未知".to_string());

    // Update YouTube status cache immediately with stream data from Holodex monitor
    let mut current_cache = get_status_cache().unwrap_or_default();

    let yt_area_name = crate::plugins::area_name_or_unknown(cfg.youtube.area_v2);

    current_cache.youtube = Some(YtStatus {
        is_live, // From Holodex monitor data
        source_state: crate::webui::state::SourceState::from_check(
            cfg.youtube.enable_monitor,
            is_live,
            false,
            false,
        ),
        enable_monitor: cfg.youtube.enable_monitor,
        warning_held: crate::plugins::danmaku::source_warning_held(&cfg, "YT"),
        title: Some(stream_title.clone()),
        topic: Some(stream_topic),
        check_error: None,
        thumbnail: None,
        channel_name: cfg.youtube.channel_name.clone(),
        channel_id: cfg.youtube.channel_id.clone(),
        quality: cfg.youtube.quality.clone(),
        area_id: cfg.youtube.area_v2,
        area_name: yt_area_name,
        crop_enabled: cfg.youtube.crop.is_some(),
        ffmpeg_cache_enabled: cfg.youtube.ffmpeg_cache.enabled,
        ffmpeg_cache_latency_secs: cfg.youtube.ffmpeg_cache.latency_secs,
    });

    update_status_cache(current_cache);

    Ok(ApiResponse {
        success: true,
        data: Some(()),
        message: Some(format!(
            "已设置 YouTube {} 的转播目标{} (分区：{}) - {}{}",
            cfg.youtube.channel_name,
            cfg.youtube
                .video_id
                .as_deref()
                .map(|id| format!("，视频：{id}"))
                .unwrap_or_default(),
            cfg.youtube.area_v2,
            if is_live { "直播中" } else { "预定直播" },
            sync_message
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_switch_persists_video_identity_and_rejects_wrong_channel() {
        const CHILD: &str = "BILISTREAM_VIDEO_SWITCH_STORE_TEST";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "webui::api::stream_switch::tests::youtube_switch_persists_video_identity_and_rejects_wrong_channel", "--nocapture"])
                .env(CHILD, "1").output().unwrap();
            assert!(
                output.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        }
        tokio::runtime::Runtime::new().unwrap().block_on(async {
            let mut cfg = crate::test_support::config("switch", 0);
            cfg.cluster.enabled = false;
            cfg.youtube.channel_id = "UCexample".into();
            cfg.youtube.video_id = Some("SM4HBbF7kBY".into());
            crate::storage::write_document("config.json", &cfg).unwrap();
            crate::storage::write_document("channels.json", &serde_json::json!({
                "channels":[{"name":"Local","aliases":[],"platforms":{"youtube":"UCexample"}}]
            })).unwrap();
            let request = |video: &str| -> SwitchStreamRequest {
                serde_json::from_value(serde_json::json!({"channel_id":"UCexample","video_id":video,"platform":"youtube","area_id":86,"status":"live","title":"Selected"})).unwrap()
            };
            let response = switch_stream(Json(request("4s6dVkahNzM"))).await.unwrap();
            assert!(response.success);
            let saved = load_config().await.unwrap();
            assert_eq!(saved.youtube.video_id.as_deref(), Some("4s6dVkahNzM"));
            assert!(youtube_monitor_reload_needed(&cfg, &saved));
            let before = crate::storage::read_document::<serde_json::Value>("config.json").unwrap();
            assert!(!switch_stream(Json(request("invalid"))).await.unwrap().success);
            assert_eq!(crate::storage::read_document::<serde_json::Value>("config.json").unwrap(), before);
            let index = crate::cluster::YtIndexPayload { version: "wrong-channel".into(), videos: [
                ("SM4HBbF7kBY".into(), Some(crate::plugins::youtube_data::YtVideo {
                    id: "SM4HBbF7kBY".into(), snippet: crate::plugins::youtube_data::YtSnippet { channel_id: "UCother".into(), ..Default::default() },
                    live_streaming_details: None, content_details: None,
                })),
            ].into(), discovered: Vec::new() };
            crate::cluster::with_yt_index_role(crate::cluster::YtIndexRole::Peer(std::sync::Arc::new(index)), async {
                assert!(!switch_stream(Json(request("SM4HBbF7kBY"))).await.unwrap().success);
            }).await;
            assert_eq!(crate::storage::read_document::<serde_json::Value>("config.json").unwrap(), before);
            let channel_request = serde_json::from_value(serde_json::json!({"platform":"youtube","channel_id":"UCexample"})).unwrap();
            assert!(super::super::stream_control::update_channel(Json(channel_request)).await.unwrap().success);
            assert!(load_config().await.unwrap().youtube.video_id.is_none());
        });
    }
    #[test]
    fn niconico_ids_and_names_are_read_from_the_youtube_channel() {
        let json = serde_json::json!({
            "channels": [{
                "name": "ぶいすぽっ!【公式】",
                "niconico_name": "ぶいすぽ激ロー",
                "platforms": {
                    "youtube": "UCvspo",
                    "niconico": " https://ch.nicovideo.jp/vspo "
                }
            }]
        });
        assert_eq!(
            lookup_niconico_id_from_channels(&json, "UCvspo").as_deref(),
            Some("vspo")
        );
        assert_eq!(
            lookup_niconico_name_from_channels(&json, "UCvspo").as_deref(),
            Some("ぶいすぽ激ロー")
        );
        assert_eq!(lookup_niconico_id_from_channels(&json, "UCother"), None);
    }

    #[test]
    fn switch_request_keeps_post_keys_and_resolves_twitch_login_precedence() {
        let channels = serde_json::json!({"channels": [{
            "name": "Example", "platforms": {"youtube": "UCexample", "twitch": "roster_login"}
        }]});
        let link = " HTTPS://WWW.TWITCH.TV/Example_Channel_001/videos?x=1#live ";
        let mut request: SwitchStreamRequest = serde_json::from_value(serde_json::json!({
            "channel_id": "UCexample", "area_id": 123, "title": "Example title",
            "topic_id": "Example topic", "status": "live", "platform": "twitch",
            "external_link": link, "twitch_channel_id": null
        }))
        .unwrap();
        assert_eq!(request.topic_id.as_deref(), Some("Example topic"));
        assert_eq!(request.external_link.as_deref(), Some(link));
        assert_eq!(
            twitch_channel_id(&request, &channels).as_deref(),
            Some("example_channel_001")
        );
        request.twitch_channel_id = Some("explicit_login".to_string());
        assert_eq!(
            twitch_channel_id(&request, &channels).as_deref(),
            Some("explicit_login")
        );
        request.twitch_channel_id = None;
        request.external_link = Some("https://example.com/twitch.tv/unrelated".to_string());
        assert_eq!(
            twitch_channel_id(&request, &channels).as_deref(),
            Some("roster_login")
        );
        assert_eq!(
            twitch_channel_id(&request, &serde_json::json!({"channels": []})),
            None
        );
    }
}
