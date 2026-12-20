use super::*;

fn priority_check_error(
    is_live: bool,
    youtube_error: Option<&str>,
    twitch_error: Option<&str>,
) -> Option<String> {
    if is_live {
        None
    } else {
        youtube_error
            .or(twitch_error)
            .map(bilistream::logging::safe_diagnostic)
    }
}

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
            let yt_answer = sources.youtube.as_ref().ok();
            Some(bilistream::YtStatus {
                is_live: yt_answer.is_some_and(|source| source.is_live),
                source_state: bilistream::webui::state::SourceState::from_check(
                    cfg.youtube.enable_monitor,
                    yt_answer.is_some_and(|source| source.is_live),
                    false,
                    sources.youtube.as_ref().is_err(),
                ),
                enable_monitor: cfg.youtube.enable_monitor,
                warning_held: bilistream::plugins::danmaku::source_warning_held(cfg, "YT"),
                title: yt_answer.and_then(|source| source.title.clone()),
                topic: yt_answer.and_then(|source| source.topic.clone()),
                check_error: sources
                    .youtube
                    .as_ref()
                    .err()
                    .map(|error| bilistream::logging::safe_diagnostic(error)),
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
            let tw_answer = sources.twitch.as_ref().ok();
            Some(bilistream::TwStatus {
                is_live: tw_answer.is_some_and(|source| source.is_live),
                source_state: bilistream::webui::state::SourceState::from_check(
                    cfg.twitch.enable_monitor,
                    tw_answer.is_some_and(|source| source.is_live),
                    false,
                    sources.twitch.as_ref().is_err(),
                ),
                enable_monitor: cfg.twitch.enable_monitor,
                warning_held: bilistream::plugins::danmaku::source_warning_held(cfg, "TW"),
                title: tw_answer.and_then(|source| source.title.clone()),
                game: tw_answer.and_then(|source| source.topic.clone()),
                check_error: sources
                    .twitch
                    .as_ref()
                    .err()
                    .map(|error| bilistream::logging::safe_diagnostic(error)),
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
            let nico_answer = sources.niconico.as_ref().ok();
            Some(bilistream::NicoStatus {
                is_live: nico_answer.is_some_and(|source| source.is_live),
                source_state: bilistream::webui::state::SourceState::from_check(
                    cfg.niconico.enable_monitor,
                    nico_answer.is_some_and(|source| source.is_live),
                    nico_answer
                        .is_some_and(|source| !source.is_live && source.start_time.is_some()),
                    sources.niconico.as_ref().is_err(),
                ),
                enable_monitor: cfg.niconico.enable_monitor,
                warning_held: bilistream::plugins::danmaku::source_warning_held(cfg, "NC"),
                title: nico_answer.and_then(|source| source.title.clone()),
                check_error: sources
                    .niconico
                    .as_ref()
                    .err()
                    .map(|error| bilistream::logging::safe_diagnostic(error)),
                channel_name: sources.nico_channel_name.clone(),
                channel_id: sources.nico_channel_id.clone(),
                live_id: nico_answer.and_then(|source| source.video_id.clone()),
                thumbnail: None,
                scheduled_start: nico_answer
                    .and_then(|source| source.start_time.as_ref())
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
            let (is_live, platform, title) = if sources
                .priority_youtube
                .as_ref()
                .is_ok_and(|source| source.is_live)
            {
                (
                    true,
                    Some("youtube".to_string()),
                    sources
                        .priority_youtube
                        .as_ref()
                        .ok()
                        .and_then(|source| source.title.clone()),
                )
            } else if sources
                .priority_twitch
                .as_ref()
                .is_ok_and(|source| source.is_live)
            {
                (
                    true,
                    Some("twitch".to_string()),
                    sources
                        .priority_twitch
                        .as_ref()
                        .ok()
                        .and_then(|source| source.title.clone()),
                )
            } else {
                (false, None, None)
            };
            let check_error = priority_check_error(
                is_live,
                sources.priority_youtube.as_ref().err().map(String::as_str),
                sources.priority_twitch.as_ref().err().map(String::as_str),
            );
            Some(bilistream::PriorityChannelStatus {
                enabled: cfg.priority_channel.enabled,
                source_state: bilistream::webui::state::SourceState::from_check(
                    cfg.priority_channel.enabled,
                    is_live,
                    false,
                    check_error.is_some(),
                ),
                auto_restart: cfg.priority_channel.auto_restart,
                warning_held: bilistream::plugins::danmaku::priority_warning_held(cfg),
                channel_name: cfg.priority_channel.channel_name.clone(),
                is_live,
                platform,
                title,
                check_error,
                default_area: cfg.priority_channel.default_area,
                default_area_name: crate::plugins::get_area_name(cfg.priority_channel.default_area),
            })
        } else {
            None
        },
    });
}

#[cfg(test)]
mod tests {
    use super::priority_check_error;

    #[test]
    fn a_positive_priority_answer_wins_over_an_other_provider_failure() {
        assert_eq!(
            priority_check_error(true, None, Some("request timed out")),
            None
        );
        assert_eq!(
            priority_check_error(false, Some("index unavailable"), None).as_deref(),
            Some("index unavailable")
        );
    }
}
