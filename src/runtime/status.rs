use super::*;

/// Publish this pass's probe answers to the admin status cache.
///
/// The field mapping and the "configured?" gates are the original literal,
/// moved out of `run_bilistream` so the loop can keep reading top-down.
pub(super) fn publish_webui_status(
    cfg: &bilistream::config::Config,
    bili_status: bilistream::BiliStatus,
    sources: &PassSources,
) {
    bilistream::update_status_cache(bilistream::StatusData {
        bilibili: bili_status,
        youtube: if cfg.youtube.enable_monitor && !cfg.youtube.channel_id.is_empty() {
            let yt_area_name = area_name_or_unknown(cfg.youtube.area_v2);
            Some(bilistream::YtStatus {
                is_live: sources.youtube.is_live,
                enable_monitor: cfg.youtube.enable_monitor,
                warning_held: bilistream::plugins::danmaku::source_warning_held(cfg, "YT"),
                title: sources.youtube.title.clone(),
                topic: sources.youtube.topic.clone(),
                thumbnail: None,
                channel_name: cfg.youtube.channel_name.clone(),
                channel_id: cfg.youtube.channel_id.clone(),
                quality: cfg.youtube.quality.clone(),
                area_id: cfg.youtube.area_v2,
                area_name: yt_area_name,
                crop_enabled: cfg.youtube.crop.is_some(),
                ffmpeg_cache_enabled: cfg.youtube.ffmpeg_cache.enabled,
                ffmpeg_cache_latency_secs: cfg.youtube.ffmpeg_cache.latency_secs,
            })
        } else {
            None
        },
        twitch: if cfg.twitch.enable_monitor && !cfg.twitch.channel_id.is_empty() {
            let tw_area_name = area_name_or_unknown(cfg.twitch.area_v2);
            Some(bilistream::TwStatus {
                is_live: sources.twitch.is_live,
                enable_monitor: cfg.twitch.enable_monitor,
                warning_held: bilistream::plugins::danmaku::source_warning_held(cfg, "TW"),
                title: sources.twitch.title.clone(),
                game: sources.twitch.topic.clone(),
                thumbnail: None,
                channel_name: cfg.twitch.channel_name.clone(),
                channel_id: cfg.twitch.channel_id.clone(),
                quality: cfg.twitch.quality.clone(),
                area_id: cfg.twitch.area_v2,
                area_name: tw_area_name,
                crop_enabled: cfg.twitch.crop.is_some(),
                ffmpeg_cache_enabled: cfg.twitch.ffmpeg_cache.enabled,
                ffmpeg_cache_latency_secs: cfg.twitch.ffmpeg_cache.latency_secs,
            })
        } else {
            None
        },
        niconico: if cfg.niconico.enable_monitor && niconico_configured(&cfg.niconico) {
            let nico_area_name = area_name_or_unknown(cfg.niconico.area_v2);
            Some(bilistream::NicoStatus {
                is_live: sources.niconico.is_live,
                enable_monitor: cfg.niconico.enable_monitor,
                warning_held: bilistream::plugins::danmaku::source_warning_held(cfg, "NC"),
                title: sources.niconico.title.clone(),
                channel_name: sources.nico_channel_name.clone(),
                channel_id: sources.nico_channel_id.clone(),
                live_id: sources.niconico.video_id.clone(),
                thumbnail: None,
                scheduled_start: sources
                    .niconico
                    .start_time
                    .as_ref()
                    .map(|start| start.to_rfc3339()),
                quality: cfg.niconico.quality.clone(),
                area_id: cfg.niconico.area_v2,
                area_name: nico_area_name,
                crop_enabled: cfg.niconico.crop.is_some(),
                ffmpeg_cache_enabled: cfg.niconico.ffmpeg_cache.enabled,
                ffmpeg_cache_latency_secs: cfg.niconico.ffmpeg_cache.latency_secs,
            })
        } else {
            None
        },
        priority_channel: if cfg.priority_channel.enabled {
            let (is_live, platform, title) = if sources.priority_youtube.is_live {
                (
                    true,
                    Some("youtube".to_string()),
                    sources.priority_youtube.title.clone(),
                )
            } else if sources.priority_twitch.is_live {
                (
                    true,
                    Some("twitch".to_string()),
                    sources.priority_twitch.title.clone(),
                )
            } else {
                (false, None, None)
            };
            Some(bilistream::PriorityChannelStatus {
                enabled: cfg.priority_channel.enabled,
                auto_restart: cfg.priority_channel.auto_restart,
                warning_held: bilistream::plugins::danmaku::priority_warning_held(cfg),
                channel_name: cfg.priority_channel.channel_name.clone(),
                is_live,
                platform,
                title,
                default_area: cfg.priority_channel.default_area,
                default_area_name: crate::plugins::get_area_name(cfg.priority_channel.default_area),
            })
        } else {
            None
        },
    });
}
