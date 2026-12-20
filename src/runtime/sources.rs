use super::*;

#[derive(Clone)]
pub(super) struct StreamCandidate {
    pub(super) platform: StreamPlatform,
    pub(super) is_live: bool,
    pub(super) topic: Option<String>,
    pub(super) title: Option<String>,
    pub(super) m3u8_url: Option<String>,
    pub(super) piped_ingest: Option<PipedIngest>,
    pub(super) stream_id: Option<String>,
    pub(super) requested_video_id: Option<String>,
    pub(super) channel_name: String,
    pub(super) channel_id: String,
    pub(super) area_v2: u64,
    pub(super) is_priority: bool,
}

impl StreamCandidate {
    pub(super) fn is_playable(&self) -> bool {
        self.is_live
            && (self.m3u8_url.as_ref().is_some_and(|url| !url.is_empty())
                || self.piped_ingest.is_some())
    }

    pub(super) fn source_identity(&self) -> BroadcastSource {
        BroadcastSource::new(
            self.platform.code(),
            &self.channel_name,
            &self.channel_id,
            self.stream_id.as_deref(),
        )
    }

    pub(super) fn from_status(
        platform: StreamPlatform,
        name: &str,
        id: &str,
        area: u64,
        status: SourceStatus,
    ) -> Self {
        let SourceStatus {
            is_live,
            topic,
            title,
            m3u8_url,
            video_id: stream_id,
            ..
        } = status;
        Self {
            platform,
            is_live,
            topic,
            title,
            m3u8_url,
            stream_id,
            requested_video_id: None,
            piped_ingest: None,
            channel_name: name.to_owned(),
            channel_id: canonical_channel_id(platform.code(), id),
            area_v2: area,
            is_priority: false,
        }
    }

    pub(super) fn ffmpeg_source(&self) -> Option<FfmpegSource> {
        if let Some(ingest) = self.piped_ingest.clone() {
            Some(FfmpegSource::Piped(ingest))
        } else {
            self.m3u8_url.clone().map(FfmpegSource::HlsUrl)
        }
    }

    pub(super) fn with_video_target(mut self, video_id: Option<&str>) -> Self {
        self.requested_video_id = video_id
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        self
    }

    pub(super) fn stream_title(&self) -> Option<String> {
        bilistream::plugins::banned_keywords::streaming_haystack(
            self.topic.as_deref(),
            self.title.as_deref(),
        )
    }

    pub(super) fn cfg_title(&self) -> String {
        format!("【转播】{}", self.channel_name)
    }
}

/// The YouTube candidate was live, then a warning or banned-keyword skip
/// dropped it. Later ticks reuse the index instead of fetching the m3u8.
pub(super) fn mark_youtube_skipped_live(stream: &StreamCandidate, was_live: bool) {
    if !was_live || stream.is_live {
        return;
    }
    let Some(video_id) = stream.stream_id.as_deref().filter(|id| !id.is_empty()) else {
        return;
    };
    bilistream::plugins::youtube::mark_skipped_live(&stream.channel_id, video_id);
}

/// A skipped live stream is no longer skipped: drop the mark so the next pass
/// runs yt-dlp for the m3u8 immediately, without waiting 检测间隔.
pub(super) fn refetch_skipped_youtube(stream: &StreamCandidate) -> bool {
    stream.is_live
        && stream.m3u8_url.is_none()
        && bilistream::plugins::youtube::clear_skipped_live(&stream.channel_id)
}

pub(super) enum ProbedClient {
    Youtube(YoutubeClient),
    Twitch(TwitchClient),
}

pub(super) struct ProbedSource {
    /// Requested identity; the client may resolve a stale exact target to a
    /// different current live video during this probe.
    pub(super) key: ProbeKey,
    pub(super) channel: ChannelProbe,
    pub(super) client: Option<ProbedClient>,
    pub(super) status: Result<SourceStatus, String>,
    pub(super) needs_resolution: bool,
}

/// The plan is the sole owner of per-pass provider checks and prefetch takes.
/// Keep errors intact until warning-release evidence has been evaluated.
pub(super) async fn probe_sources(
    cfg: &Config,
    plan: &SourceProbePlan,
) -> Option<Vec<ProbedSource>> {
    let config = Arc::new(cfg.clone());
    let probes = futures_util::future::join_all(
        plan.channels
            .iter()
            .map(|channel| probe_source(&config, channel)),
    )
    .await;
    (!config_changed_since_pass(cfg)).then_some(probes)
}

pub(super) async fn probe_source(cfg: &Arc<Config>, channel: &ChannelProbe) -> ProbedSource {
    let key = channel.key();
    let mut client = match channel.platform {
        StreamPlatform::Youtube => {
            let target = match bilistream::plugins::youtube::YoutubeTarget::new(
                &channel.channel_id,
                channel.video_id.as_deref(),
            ) {
                Ok(target) => target,
                Err(error) => {
                    return ProbedSource {
                        key,
                        channel: channel.clone(),
                        client: None,
                        status: Err(error),
                        needs_resolution: false,
                    };
                }
            };
            ProbedClient::Youtube(YoutubeClient::new(target, Arc::clone(cfg)))
        }
        StreamPlatform::Twitch => ProbedClient::Twitch(TwitchClient::new(
            &channel.channel_id,
            cfg.twitch.proxy_region.clone(),
            cfg.twitch.proxy.clone(),
        )),
        StreamPlatform::Niconico => unreachable!("Niconico uses its listing/ingest path"),
    };
    let platform = match channel.platform {
        StreamPlatform::Youtube => PriorityChannelPlatform::Youtube,
        _ => PriorityChannelPlatform::Twitch,
    };
    let warning = warning_tracker().snapshot();
    let source = BroadcastSource::new(
        channel.platform.code(),
        &channel.channel_name,
        &channel.channel_id,
        None,
    );
    let held = bilistream::plugins::danmaku::source_is_held(cfg, &warning, &source);
    let observed = if held && channel.platform == StreamPlatform::Youtube {
        let ProbedClient::Youtube(client) = &mut client else {
            unreachable!()
        };
        client
            .warning_status(warning.episode_id_for(&source))
            .await
            .map(|status| {
                let deferred = status.is_live && status.m3u8_url.is_none();
                (status, deferred)
            })
            .map_err(|error| error.to_string())
    } else if !held {
        if let Some(status) = take_prefetched_source_status(
            platform,
            &channel.channel_id,
            channel.video_id.as_deref(),
        ) {
            Ok((status, false))
        } else {
            observe_client(&mut client).await
        }
    } else {
        observe_client(&mut client).await
    };
    let needs_resolution = observed.as_ref().is_ok_and(|(_, deferred)| *deferred);
    let status = observed.map(|(status, _)| status);
    if let Err(error) = &status {
        tracing::warn!(
            "[{}] {} 状态检查失败；{}",
            channel.platform.code(),
            safe_text(&channel.channel_name, 64),
            safe_diagnostic(error)
        );
    }
    ProbedSource {
        key,
        channel: channel.clone(),
        client: Some(client),
        status,
        needs_resolution,
    }
}

/// Persist a newly confirmed broadcast when this pass was pinned to a previous
/// video on the configured YouTube channel. This ends the stale-pin retry loop
/// after a stream-card / channel fallback has found and confirmed the current
/// broadcast. A compare-and-save protects concurrent operator changes.
pub(super) async fn update_stale_youtube_video_pin(
    cfg: &Config,
    channel_id: &str,
    previous_video_id: Option<&str>,
    current_video_id: Option<&str>,
) {
    let (Some(previous_video_id), Some(current_video_id)) = (previous_video_id, current_video_id)
    else {
        return;
    };
    if previous_video_id == current_video_id
        || cfg.youtube.channel_id != channel_id
        || cfg.youtube.video_id.as_deref() != Some(previous_video_id)
        || bilistream::plugins::youtube::YoutubeTarget::new(channel_id, Some(current_video_id))
            .is_err()
    {
        return;
    }

    let mut updated = cfg.clone();
    updated.youtube.video_id = Some(current_video_id.to_owned());
    crate::crop::on_target_change(
        &mut updated.youtube.crop,
        &cfg.youtube.channel_id,
        Some(previous_video_id),
        &updated.youtube.channel_id,
        Some(current_video_id),
    );
    if let Err(error) = bilistream::config::save_config_if_current(&mut updated).await {
        tracing::debug!(
            "YouTube 频道已找到新场次，但固定视频 ID 未更新：{}",
            safe_diagnostic(&error.to_string())
        );
        return;
    }
    bilistream::plugins::set_config_updated();
    let sync = cluster::sync_monitored_config_after_change().await;
    tracing::info!(
        "[YT] {} 固定视频 ID 已更新为 {}{}",
        safe_text(&updated.youtube.channel_name, 64),
        current_video_id,
        sync
    );
}

pub(super) async fn observe_client(
    client: &mut ProbedClient,
) -> Result<(SourceStatus, bool), String> {
    match client {
        ProbedClient::Youtube(client) => client.observe_status_with_fallback().await,
        ProbedClient::Twitch(client) => client.observe_status().await.map(|status| {
            let deferred = status.is_live;
            (status, deferred)
        }),
    }
    .map_err(|error| error.to_string())
}

pub(super) fn probed_status(
    probes: &[ProbedSource],
    index: Option<usize>,
) -> Result<SourceStatus, String> {
    index
        .and_then(|index| probes.get(index))
        .map(|probe| probe.status.clone())
        .unwrap_or_else(|| Ok(SourceStatus::OFFLINE))
}

fn candidate_status(answer: Result<SourceStatus, String>) -> SourceStatus {
    answer.unwrap_or(SourceStatus::OFFLINE)
}

pub(super) fn source_observation(
    platform: StreamPlatform,
    name: &str,
    id: &str,
    status: &SourceStatus,
) -> SourceObservation {
    SourceObservation::new(
        BroadcastSource::new(platform.code(), name, id, status.video_id.as_deref()),
        status.is_live,
        status.start_time.is_some()
            || (platform == StreamPlatform::Youtube
                && status.video_id.as_ref().is_some_and(|id| !id.is_empty())),
    )
}

/// Priority is an overlay on this choice only; an ineligible/unplayable
/// priority result must leave its ordinary platform's fallback in place.
pub(super) fn overlay_priority(
    mut ordinary: StreamCandidate,
    mut priority: StreamCandidate,
) -> StreamCandidate {
    if priority.is_playable() {
        priority.is_priority = true;
        priority
    } else {
        ordinary.is_priority = false;
        ordinary
    }
}

pub(super) fn priority_area(platform: StreamPlatform, cfg: &Config) -> u64 {
    let (target, priority, area) = match platform {
        StreamPlatform::Youtube => (
            &cfg.youtube.channel_id,
            &cfg.priority_channel.youtube_channel_id,
            cfg.youtube.area_v2,
        ),
        StreamPlatform::Twitch => (
            &cfg.twitch.channel_id,
            &cfg.priority_channel.twitch_channel_id,
            cfg.twitch.area_v2,
        ),
        StreamPlatform::Niconico => return cfg.niconico.area_v2,
    };
    if !target.is_empty()
        && canonical_channel_id(platform.code(), target)
            == canonical_channel_id(platform.code(), priority)
    {
        area
    } else {
        cfg.priority_channel.default_area
    }
}

/// Use the URL the priority monitor already confirmed, if it matches this
/// channel. Avoids a second yt-dlp/streamlink fetch right after a switch.
pub(super) fn take_prefetched_source_status(
    platform: PriorityChannelPlatform,
    channel_id: &str,
    video_id: Option<&str>,
) -> Option<SourceStatus> {
    take_prefetched_playable_stream(platform, channel_id, video_id).map(|stream| {
        tracing::info!(
            "复用优先频道已确认的 {} 流地址，跳过重新拉取",
            platform.label()
        );
        SourceStatus {
            is_live: true,
            topic: stream.topic,
            title: stream.title,
            m3u8_url: Some(stream.m3u8_url),
            start_time: None,
            video_id: stream.stream_id,
        }
    })
}

/// The live-status client backing the currently selected stream candidate.
pub(super) enum SourceClient<'a> {
    Youtube(&'a YoutubeClient),
    Twitch(&'a TwitchClient),
    Niconico(&'a NiconicoClient),
}

pub(super) fn selected_source_client<'a>(
    selected: &StreamCandidate,
    probes: &'a [ProbedSource],
    nico: &'a Option<NiconicoClient>,
) -> Option<SourceClient<'a>> {
    if selected.platform == StreamPlatform::Niconico {
        return nico.as_ref().map(SourceClient::Niconico);
    }
    let requested = selected.probe_key();
    let probe = probes.iter().find(|probe| probe.key == requested)?;
    match probe.client.as_ref()? {
        ProbedClient::Youtube(client) => Some(SourceClient::Youtube(client)),
        ProbedClient::Twitch(client) => Some(SourceClient::Twitch(client)),
    }
}

impl SourceClient<'_> {
    /// "not live" only on a positive statement: this stream's stored end
    /// time, or the source saying it is offline or scheduled. Every other
    /// failure is an `Err`.
    pub(super) async fn try_status(
        &self,
        video_id: Option<&str>,
    ) -> Result<SourceStatus, Box<dyn std::error::Error>> {
        match self {
            SourceClient::Youtube(client) => client.get_status_refetch(video_id).await,
            SourceClient::Twitch(client) => client.get_status_refetch().await,
            SourceClient::Niconico(client) => client.get_status_refetch().await,
        }
    }
}

pub(super) fn report_danmaku_selection(
    cfg: &Config,
    probes: &[ProbedSource],
    yt: &StreamCandidate,
    tw: &StreamCandidate,
    nico: &StreamCandidate,
    keywords: &[String],
    warning: &WarningSnapshot,
) {
    use crate::plugins::danmaku::{pending_target_request, report_target_decision};
    let Some(request) = pending_target_request(cfg) else {
        return;
    };
    let selected = select_stream(yt, tw, nico);
    let platform = request.source.platform.clone();
    let enabled = match request.source.platform.as_str() {
        "YT" => cfg.youtube.enable_monitor,
        "TW" => cfg.twitch.enable_monitor,
        _ => false,
    };
    let probe = probes.iter().find(|probe| {
        probe.channel.platform.code() == request.source.platform
            && probe.channel.channel_id == request.source.channel_id
    });
    // Reasons name the real channel (bounded like every displayed title) instead
    // of a generic 请求频道, so a tail of decisions reads without cross-referencing.
    let channel = safe_text(&request.source.channel_name, 64);
    let reason = if bilistream::plugins::danmaku::source_is_held(cfg, warning, &request.source) {
        Some(format!("{channel} 仍因警告/切断临时跳过"))
    } else if !enabled {
        Some(format!("{platform} 普通监控未启用"))
    } else if let Some(probe) = probe {
        match &probe.status {
            Err(_) => Some(format!("{channel} 状态检查失败")),
            Ok(status) if !status.is_live => Some(format!("{channel} 未开播")),
            Ok(status)
                if bilistream::plugins::banned_keywords::streaming_banned_hit(
                    status.topic.as_deref(),
                    status.title.as_deref(),
                    keywords,
                )
                .is_some() =>
            {
                Some(format!("{channel} 标题或分区命中禁用词"))
            }
            Ok(status) if status.m3u8_url.as_ref().is_none_or(|url| url.is_empty()) => {
                Some(format!("{channel} 暂无可播放流地址"))
            }
            // The picker chooses a relay target — that is the runtime's own
            // selection story (identity - 标题 records). The danmaku record
            // must not narrate relay picks, so a healthy pick reports nothing.
            Ok(_) if selected.is_some() => None,
            Ok(_) => Some("本轮没有可转播的频道".into()),
        }
    } else {
        Some(format!("本轮检查未覆盖 {channel}"))
    };
    if let Some(reason) = reason {
        report_target_decision(&request, &reason);
    }
}

/// Marks a candidate offline when its channel was previously stopped due to a
/// warning/cut-off, announcing the skip once via danmaku.
pub(super) async fn skip_stream_if_previously_warned(
    stream: &mut StreamCandidate,
    cfg: &Config,
    warnings: &bilistream::plugins::danmaku::warning::WarningTracker,
) {
    let source = stream.source_identity();
    // An exempt source keeps the candidate live and restarts it once per
    // episode; no skip log and no 换台 danmaku about skipping. Only a live
    // candidate may spend the one R4 restart.
    if stream.is_live && bilistream::plugins::danmaku::release_exempt_hold(cfg, warnings, &source) {
        return;
    }
    if !exclude_warned_stream(stream, &warnings.snapshot()) {
        return;
    }

    if warnings.take_skip_log(&source) {
        tracing::warn!(
            "跳过频道 {} - 之前因警告/切断停止",
            safe_text(&stream.channel_name, 64)
        );
        if cfg.bililive.enable_danmaku_command && !is_danmaku_commands_enabled() {
            enable_danmaku_commands(true);
            if let Err(e) = send_danmaku(
                cfg,
                &format!(
                    "{} 因警告/切断被跳过，可使用弹幕指令换台",
                    stream.channel_name
                ),
            )
            .await
            {
                tracing::error!(
                    "警告跳过提示弹幕发送失败：{}",
                    safe_diagnostic(&e.to_string())
                );
            }
        }
    }

    stream.is_live = false;
}

pub(super) fn exclude_warned_stream(
    stream: &mut StreamCandidate,
    warning: &WarningSnapshot,
) -> bool {
    let skipped = stream.is_live && warning.holds(&stream.source_identity());
    if skipped {
        stream.is_live = false;
    }
    skipped
}

pub(super) fn exclude_banned_stream(
    stream: &mut StreamCandidate,
    keywords: &[String],
) -> Option<String> {
    if !stream.is_live {
        return None;
    }
    let keyword = bilistream::plugins::banned_keywords::streaming_banned_hit(
        stream.topic.as_deref(),
        stream.title.as_deref(),
        keywords,
    )?;
    stream.is_live = false;
    Some(keyword)
}

/// Marks a candidate offline when its title/topic contains a banned streaming
/// keyword, warning once per (platform, keyword, title) combination.
pub(super) async fn skip_stream_if_banned_keyword(
    stream: &mut StreamCandidate,
    keywords: &[String],
    cfg: &Config,
) {
    let Some(keyword) = exclude_banned_stream(stream, keywords) else {
        return;
    };
    let stream_title = stream.stream_title();
    let title_str = stream_title.as_deref().unwrap_or("无标题");

    let platform = stream.platform.code();
    let should_warn = {
        let mut last_warning =
            recover_mutex_lock(&LAST_BANNED_KEYWORD_WARNING, "last banned keyword warning");
        remember_banned_notice(&mut last_warning, stream, &keyword, title_str)
    };

    if should_warn {
        tracing::error!(
            "[{}] {} 的直播标题/分区包含不支持的关键词：{}",
            platform,
            crate::logging::safe_text(&stream.channel_name, 64),
            keyword
        );
        if let Err(e) = crate::plugins::danmaku::send_banned_keyword_notice(
            cfg,
            &stream.channel_name,
            platform,
            &keyword,
        )
        .await
        {
            tracing::error!(
                "违禁词提示弹幕发送失败：{}",
                safe_diagnostic(&e.to_string())
            );
        }
        if cfg.bililive.enable_danmaku_command {
            if !is_danmaku_commands_enabled() {
                enable_danmaku_commands(true);
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
            if let Err(e) = send_danmaku(cfg, "可使用弹幕指令进行换台").await {
                tracing::error!("换台提示弹幕发送失败：{}", safe_diagnostic(&e.to_string()));
            }
        }
    }
}

/// This pass's probe answers, still unfiltered.
///
/// The WebUI status cache and the `StreamCandidate` build both read the same
/// six-field answers. Exploding them into twenty locals forced the cache
/// literal to reconstruct the structs it had just taken apart.
pub(super) struct PassSources {
    pub(super) youtube: Result<SourceStatus, String>,
    pub(super) twitch: Result<SourceStatus, String>,
    pub(super) niconico: Result<SourceStatus, String>,
    pub(super) nico_channel_id: String,
    pub(super) nico_channel_name: String,
    pub(super) priority_youtube: Result<SourceStatus, String>,
    pub(super) priority_twitch: Result<SourceStatus, String>,
}

/// The five slots the warning/keyword filter walks, before the priority overlay.
pub(super) struct RawCandidates {
    pub(super) youtube: StreamCandidate,
    pub(super) twitch: StreamCandidate,
    pub(super) niconico: StreamCandidate,
    pub(super) priority_youtube: StreamCandidate,
    pub(super) priority_twitch: StreamCandidate,
}

/// Turn this pass's probe answers into the five slots the filter loop walks.
///
/// Niconico is not `from_status`: it has no m3u8, and a live answer with an
/// id becomes a streamlink pipe. `start_time` is ignored here (the idle
/// preview already copied it off `PassSources.youtube`).
pub(super) fn stream_candidates(
    cfg: &bilistream::config::Config,
    sources: PassSources,
) -> RawCandidates {
    RawCandidates {
        youtube: StreamCandidate::from_status(
            StreamPlatform::Youtube,
            &cfg.youtube.channel_name,
            &cfg.youtube.channel_id,
            cfg.youtube.area_v2,
            candidate_status(sources.youtube),
        )
        .with_video_target(cfg.youtube.video_id.as_deref()),
        twitch: StreamCandidate::from_status(
            StreamPlatform::Twitch,
            &cfg.twitch.channel_name,
            &cfg.twitch.channel_id,
            cfg.twitch.area_v2,
            candidate_status(sources.twitch),
        ),
        niconico: StreamCandidate {
            platform: StreamPlatform::Niconico,
            is_live: sources.niconico.as_ref().is_ok_and(|status| status.is_live),
            topic: None,
            title: sources
                .niconico
                .as_ref()
                .ok()
                .and_then(|status| status.title.clone()),
            m3u8_url: None,
            piped_ingest: if sources.niconico.as_ref().is_ok_and(|status| status.is_live) {
                sources
                    .niconico
                    .as_ref()
                    .ok()
                    .and_then(|status| status.video_id.as_deref())
                    .and_then(|live_id| streamlink_ingest(&cfg.niconico, live_id).ok())
            } else {
                None
            },
            stream_id: sources
                .niconico
                .as_ref()
                .ok()
                .and_then(|status| status.video_id.clone()),
            requested_video_id: None,
            channel_name: sources.nico_channel_name,
            channel_id: if sources.nico_channel_id.is_empty() {
                cfg.niconico.live_id.clone()
            } else {
                sources.nico_channel_id
            },
            area_v2: cfg.niconico.area_v2,
            is_priority: false,
        },
        priority_youtube: StreamCandidate::from_status(
            StreamPlatform::Youtube,
            &cfg.priority_channel.channel_name,
            &cfg.priority_channel.youtube_channel_id,
            priority_area(StreamPlatform::Youtube, cfg),
            candidate_status(sources.priority_youtube),
        )
        .with_video_target(bilistream::plugins::youtube::YoutubeTarget::priority_video_id(cfg)),
        priority_twitch: StreamCandidate::from_status(
            StreamPlatform::Twitch,
            &cfg.priority_channel.channel_name,
            &cfg.priority_channel.twitch_channel_id,
            priority_area(StreamPlatform::Twitch, cfg),
            candidate_status(sources.priority_twitch),
        ),
    }
}

/// The probe results a warning decision is made from.
pub(super) struct WarningObservationInputs<'a> {
    pub(super) probe_plan: &'a SourceProbePlan,
    pub(super) probes: &'a [ProbedSource],
    pub(super) nico_status: Option<&'a Result<SourceStatus, Box<dyn std::error::Error>>>,
    pub(super) nico_channel_id: &'a str,
    pub(super) nico_channel_name: &'a str,
}

/// Feed one observation per probed source to the warning tracker, which decides
/// whether this pass's source change deserves a warning, and log the release note
/// when the tracker hands one back.
pub(super) fn observe_source_warnings(
    cfg: &bilistream::config::Config,
    warnings: &bilistream::plugins::danmaku::warning::WarningTracker,
    before_probe: &WarningSnapshot,
    inputs: WarningObservationInputs<'_>,
) {
    let mut observations = Vec::new();
    for (index, platform, name, id) in [
        (
            inputs.probe_plan.youtube,
            StreamPlatform::Youtube,
            &cfg.youtube.channel_name,
            &cfg.youtube.channel_id,
        ),
        (
            inputs.probe_plan.priority_youtube,
            StreamPlatform::Youtube,
            &cfg.priority_channel.channel_name,
            &cfg.priority_channel.youtube_channel_id,
        ),
        (
            inputs.probe_plan.twitch,
            StreamPlatform::Twitch,
            &cfg.twitch.channel_name,
            &cfg.twitch.channel_id,
        ),
        (
            inputs.probe_plan.priority_twitch,
            StreamPlatform::Twitch,
            &cfg.priority_channel.channel_name,
            &cfg.priority_channel.twitch_channel_id,
        ),
    ] {
        if let Some(status) = index.and_then(|index| inputs.probes[index].status.as_ref().ok()) {
            observations.push(source_observation(platform, name, id, status));
        }
    }
    if let Some(Ok(status)) = inputs.nico_status {
        observations.push(source_observation(
            StreamPlatform::Niconico,
            inputs.nico_channel_name,
            inputs.nico_channel_id,
            status,
        ));
    }
    if let Some(release) = bilistream::config::with_current_config(cfg, || {
        warnings.observe_sources(before_probe, &observations)
    })
    .flatten()
    {
        release.log();
    }
}

/// Everything one pass's source probing produced.
pub(super) struct ProbePass {
    /// The warning tracker plus the snapshot taken before probing: deciding
    /// whether this pass's change is warn-worthy needs both.
    pub(super) warnings: std::sync::Arc<bilistream::plugins::danmaku::warning::WarningTracker>,
    pub(super) warning_before_probe: WarningSnapshot,
    pub(super) probe_plan: SourceProbePlan,
    pub(super) probes: Vec<ProbedSource>,
    /// The per-platform answers plus the Niconico channel identity.
    pub(super) sources: PassSources,
    pub(super) nico_live: Option<NiconicoClient>,
    pub(super) nico_status: Option<Result<SourceStatus, Box<dyn std::error::Error>>>,
}

/// Probe every configured source once and collect what the rest of the pass needs.
///
/// `None` means this pass must start over, either because a probe asked for a
/// reload or because the config changed underneath it. Both callers clear the
/// reload signal before restarting the pass.
pub(super) async fn probe_pass_sources(cfg: &bilistream::config::Config) -> Option<ProbePass> {
    let warnings = warning_tracker();
    let warning_before_probe = warnings.snapshot();
    let probe_plan = SourceProbePlan::for_config(cfg);
    let probes = probe_sources(cfg, &probe_plan).await?;
    let mut youtube = probed_status(&probes, probe_plan.youtube);
    if youtube
        .as_ref()
        .ok()
        .and_then(|status| status.start_time.as_ref())
        .is_some_and(|start| start > &(Local::now() + Duration::from_secs(2 * 24 * 60 * 60)))
    {
        if let Ok(status) = &mut youtube {
            status.start_time = None;
        }
    }
    let priority_youtube = probed_status(&probes, probe_plan.priority_youtube);
    let twitch = probed_status(&probes, probe_plan.twitch);
    let priority_twitch = probed_status(&probes, probe_plan.priority_twitch);
    let nico_live = if cfg.niconico.enable_monitor && niconico_configured(&cfg.niconico) {
        Some(NiconicoClient::new(&cfg.niconico))
    } else {
        None
    };
    let nico_status = if nico_live.is_some() {
        Some(bilistream::plugins::niconico_live::monitor_status(&cfg.niconico, false).await)
    } else {
        None
    };
    let niconico = nico_status
        .as_ref()
        .map(|status| status.as_ref().map_err(|error| error.to_string()).cloned())
        .unwrap_or_else(|| Ok(SourceStatus::OFFLINE));
    if config_changed_since_pass(cfg) {
        return None;
    }
    let (nico_channel_id, nico_channel_name) = niconico_channel_identity(&cfg.niconico);
    Some(ProbePass {
        warnings,
        warning_before_probe,
        probe_plan,
        probes,
        sources: PassSources {
            youtube,
            twitch,
            niconico,
            nico_channel_id,
            nico_channel_name,
            priority_youtube,
            priority_twitch,
        },
        nico_live,
        nico_status,
    })
}

/// Filter every candidate slot before the priority overlay runs.
///
/// Observe first, then filter: a stream the warning tracker already holds, or one
/// whose title carries a banned keyword, is dropped here. A shared channel id has
/// one provider result, and the skip logger deduplicates it. A dropped YouTube
/// stream is remembered so a later pass can refetch it.
pub(super) async fn filter_stream_candidates(
    cfg: &bilistream::config::Config,
    warnings: &bilistream::plugins::danmaku::warning::WarningTracker,
    streaming_banned_keywords: &[String],
    candidates: &mut RawCandidates,
) {
    for stream in [
        &mut candidates.youtube,
        &mut candidates.twitch,
        &mut candidates.niconico,
        &mut candidates.priority_youtube,
        &mut candidates.priority_twitch,
    ] {
        let was_live = stream.is_live;
        skip_stream_if_previously_warned(stream, cfg, warnings).await;
        skip_stream_if_banned_keyword(stream, streaming_banned_keywords, cfg).await;
        if stream.platform == StreamPlatform::Youtube {
            mark_youtube_skipped_live(stream, was_live);
        }
    }
}

pub(super) async fn resolve_candidate(
    cfg: &Config,
    warnings: &bilistream::plugins::danmaku::warning::WarningTracker,
    keywords: &[String],
    probes: &[ProbedSource],
    mut candidate: StreamCandidate,
) -> Option<StreamCandidate> {
    let requested = candidate.probe_key();
    let Some(probe) = probes
        .iter()
        .find(|probe| probe.key == requested && probe.needs_resolution)
    else {
        return Some(candidate);
    };
    let status = probe.status.as_ref().ok()?.clone();
    let resolution = async {
        match probe.client.as_ref()? {
            ProbedClient::Youtube(client) => Some(client.resolve_status(status).await),
            ProbedClient::Twitch(client) => Some(client.resolve_status(status).await),
        }
    };
    let result = while_source_current(resolution, source_config_changed(cfg)).await??;
    match result {
        Ok(status) => {
            candidate.is_live = status.is_live;
            candidate.topic = status.topic;
            candidate.title = status.title;
            candidate.m3u8_url = status.m3u8_url;
            candidate.stream_id = status.video_id;
            // Confirmation may identify a newer episode. Recheck the hold and
            // title against that result before granting priority or starting.
            let was_live = candidate.is_live;
            skip_stream_if_previously_warned(&mut candidate, cfg, warnings).await;
            skip_stream_if_banned_keyword(&mut candidate, keywords, cfg).await;
            if candidate.platform == StreamPlatform::Youtube {
                mark_youtube_skipped_live(&candidate, was_live);
            }
        }
        Err(error) => tracing::warn!(
            "[{}] {} 流地址获取失败；{}",
            candidate.platform.code(),
            safe_text(&candidate.channel_name, 64),
            safe_diagnostic(&error.to_string()),
        ),
    }
    Some(candidate)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn a_confirmed_new_live_replaces_only_the_matching_stale_video_pin() {
        const CHILD: &str = "BILISTREAM_TEST_AUTO_REFRESH_YOUTUBE_PIN";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "runtime::sources::tests::a_confirmed_new_live_replaces_only_the_matching_stale_video_pin",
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

        let mut cfg = crate::test_support::config("auto-refresh-pin", 0);
        cfg.cluster.enabled = false;
        cfg.youtube.channel_id = "UCexample".into();
        cfg.youtube.channel_name = "橘ひなの".into();
        cfg.youtube.video_id = Some("SM4HBbF7kBY".into());
        cfg.youtube.crop = Some(crate::config::CropConfig {
            width: 1280,
            height: 720,
            x: 0,
            y: 0,
            channel_id: Some("UCexample".into()),
            episode_id: Some("SM4HBbF7kBY".into()),
        });
        crate::storage::write_document("config.json", &cfg).unwrap();
        let cfg = crate::config::load_config().await.unwrap();

        update_stale_youtube_video_pin(
            &cfg,
            "UCexample",
            cfg.youtube.video_id.as_deref(),
            Some("NewVid00001"),
        )
        .await;
        let updated = crate::config::load_config().await.unwrap();
        assert_eq!(updated.youtube.video_id.as_deref(), Some("NewVid00001"));
        assert!(updated.youtube.crop.is_none());

        let mut operator_edit = updated.clone();
        operator_edit.youtube.video_id = Some("OperatorPin01".into());
        crate::config::save_config_if_current(&mut operator_edit)
            .await
            .unwrap();

        update_stale_youtube_video_pin(
            &updated,
            "UCexample",
            Some("NewVid00001"),
            Some("OtherVid001"),
        )
        .await;
        let unchanged = crate::config::load_config().await.unwrap();
        assert_eq!(unchanged.youtube.video_id.as_deref(), Some("OperatorPin01"));
    }
}
