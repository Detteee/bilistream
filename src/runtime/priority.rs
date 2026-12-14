use super::*;

pub(super) fn priority_monitor_enabled(cfg: &Config, current_source: &BroadcastSource) -> bool {
    cfg.priority_channel.enabled
        && cfg.priority_channel.auto_restart
        && !cfg.priority_channel.channel_name.is_empty()
        && !((current_source.platform == "YT"
            && !cfg.priority_channel.youtube_channel_id.is_empty()
            && current_source.channel_id
                == canonical_channel_id("YT", &cfg.priority_channel.youtube_channel_id))
            || (current_source.platform == "TW"
                && !cfg.priority_channel.twitch_channel_id.is_empty()
                && current_source.channel_id
                    == canonical_channel_id("TW", &cfg.priority_channel.twitch_channel_id)))
        && (!cfg.priority_channel.youtube_channel_id.is_empty()
            || !cfg.priority_channel.twitch_channel_id.is_empty())
}

pub(super) fn priority_is_held(cfg: &Config, warning: &WarningSnapshot) -> bool {
    bilistream::plugins::danmaku::priority_warning_matches(warning, cfg)
}

pub(super) fn should_probe_priority(
    cfg: &Config,
    current_source: &BroadcastSource,
    warning: &WarningSnapshot,
) -> bool {
    priority_monitor_enabled(cfg, current_source) && !priority_is_held(cfg, warning)
}

/// Channels whose go-live ends the main loop's not-live wait: the target, and
/// the priority channel while priority switching is on (the pass checks it too).
pub(super) fn idle_wake_channels(cfg: &Config) -> Vec<&str> {
    let mut channels = vec![cfg.youtube.channel_id.as_str()];
    let priority = &cfg.priority_channel;
    let id = priority.youtube_channel_id.as_str();
    if priority.enabled && priority.auto_restart && !id.is_empty() && id != channels[0] {
        channels.push(id);
    }
    channels.retain(|id| !id.is_empty());
    channels
}

/// Waits `delay` in 2s steps, ending early when YouTube answers the priority
/// channel live. Wakes are per channel, so the restream target's never land here.
pub(super) async fn wait_priority(delay: Duration, priority_channel_id: &str) {
    let step = Duration::from_secs(2);
    let mut waited = Duration::ZERO;
    while waited < delay {
        if !priority_channel_id.is_empty()
            && bilistream::plugins::youtube::take_monitor_wake(priority_channel_id)
        {
            tracing::info!("YouTube 显示优先频道已开播，立即检查");
            return;
        }
        let next = step.min(delay - waited);
        tokio::time::sleep(next).await;
        waited += next;
    }
}

/// Each monitor belongs to one FFmpeg session, including its initial delay and
/// in-flight probes. Shutdown/restart aborts it even when the channel is unchanged.
pub(super) async fn monitor_priority_channel_background(
    current_source: BroadcastSource,
    session: ffmpeg::FfmpegSession,
    context: String,
) {
    tokio::time::sleep(Duration::from_secs(30)).await;
    loop {
        let cfg = match load_config().await.map_err(|error| error.to_string()) {
            Ok(cfg) => cfg,
            Err(error) => {
                tracing::warn!(
                    "{context} 优先频道监控配置加载失败：{}",
                    safe_diagnostic(&error)
                );
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            }
        };
        let delay = Duration::from_secs(cfg.interval.max(1).saturating_mul(2));
        if !priority_monitor_enabled(&cfg, &current_source) {
            wait_priority(delay, &cfg.priority_channel.youtube_channel_id).await;
            continue;
        }
        let warnings = warning_tracker();
        let before_probe = warnings.snapshot();
        if priority_is_held(&cfg, &before_probe) {
            let observations =
                bilistream::plugins::priority::observe_priority_sources(&cfg, &before_probe).await;
            let release = ffmpeg::with_ffmpeg_session(session, || {
                bilistream::config::with_current_config(&cfg, || {
                    warnings.observe_sources(&before_probe, &observations)
                })
            })
            .await
            .flatten()
            .flatten();
            if let Some(release) = release {
                release.log();
            }
        }
        if !should_probe_priority(&cfg, &current_source, &warnings.snapshot()) {
            wait_priority(delay, &cfg.priority_channel.youtube_channel_id).await;
            continue;
        }
        // This probe asks yt-dlp anyway, so a wake from before it adds nothing.
        bilistream::plugins::youtube::take_monitor_wake(&cfg.priority_channel.youtube_channel_id);
        let liveness = resolve_playable_priority_channel(&cfg).await;
        let keywords = bilistream::plugins::banned_keywords::streaming_banned_keywords();
        if let Some(keyword) = liveness.banned_streaming_keyword(&keywords) {
            tracing::warn!(
                "{context} 优先频道包含禁用关键词 {}，跳过自动切换",
                safe_text(&keyword, 32)
            );
            wait_priority(delay, &cfg.priority_channel.youtube_channel_id).await;
            continue;
        }
        let Some(prefetched) = liveness.prefetched_stream(
            &cfg.priority_channel.youtube_channel_id,
            &cfg.priority_channel.twitch_channel_id,
        ) else {
            wait_priority(delay, &cfg.priority_channel.youtube_channel_id).await;
            continue;
        };
        if cfg.enable_anti_collision {
            let platform = match prefetched.platform {
                PriorityChannelPlatform::Youtube => StreamPlatform::Youtube,
                PriorityChannelPlatform::Twitch => StreamPlatform::Twitch,
            };
            if !collisions(&cfg, &[(platform, &cfg.priority_channel.channel_name)])
                .await
                .is_ok_and(|hits| hits.is_empty())
            {
                wait_priority(delay, &cfg.priority_channel.youtube_channel_id).await;
                continue;
            }
        }
        let transition_cfg = cfg.clone();
        let transition_context = context.clone();
        // Ownership and current-config checks cover the park + restart signal.
        // This overlay never writes ordinary channel targets or syncs config.
        if ffmpeg::transition_ffmpeg_session(session, async move {
            bilistream::config::with_current_config(&transition_cfg, || {
                let source = BroadcastSource::new(
                    match prefetched.platform {
                        PriorityChannelPlatform::Youtube => "YT",
                        PriorityChannelPlatform::Twitch => "TW",
                    },
                    &transition_cfg.priority_channel.channel_name,
                    &prefetched.channel_id,
                    prefetched.stream_id.as_deref(),
                );
                // An exempt source releases its hold right before the
                // transition, so the next `holds` check sees the restart.
                let warnings = warning_tracker();
                if warnings.snapshot().holds(&source)
                    && !bilistream::plugins::danmaku::release_exempt_hold(
                        &transition_cfg,
                        &warnings,
                        &source,
                    )
                {
                    return false;
                }
                store_prefetched_playable_stream(prefetched, &transition_cfg);
                set_manual_restart();
                bilistream::plugins::set_config_updated();
                tracing::info!(
                    "{transition_context} 优先频道 {} 已确认可播放，准备重新选台",
                    safe_text(&transition_cfg.priority_channel.channel_name, 64)
                );
                true
            })
            .unwrap_or(false)
        })
        .await
        {
            break;
        }
        wait_priority(delay, &cfg.priority_channel.youtube_channel_id).await;
    }
}
