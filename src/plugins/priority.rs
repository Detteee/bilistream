use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::config::Config;

use super::banned_keywords::streaming_banned_hit;
use super::danmaku::warning::{
    canonical_channel_id, BroadcastSource, SourceObservation, WarningSnapshot,
};
use super::twitch::{get_twitch_status, Twitch};
use super::youtube::{Youtube, YoutubeTarget};
use crate::plugins::source_status::SourceStatus;

/// How long the URL confirmed at switch time may be reused by the main loop.
///
/// yt-dlp is expensive and YouTube HLS URLs stay valid for minutes, so the
/// restream starts with the URL we just proved playable instead of fetching
/// again. After this window the main loop asks yt-dlp/streamlink itself.
const PREFETCH_TTL: Duration = Duration::from_secs(120);

struct PrefetchedSlot {
    config: Config,
    value: Option<(Instant, PrefetchedPlayableStream)>,
}

static PREFETCHED_PLAYABLE_STREAM: Mutex<Option<PrefetchedSlot>> = Mutex::new(None);

/// The platform the priority channel turned out to be live on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PriorityChannelPlatform {
    Youtube,
    Twitch,
}

impl PriorityChannelPlatform {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Youtube => "YT",
            Self::Twitch => "TW",
        }
    }
    /// Display name used in logs and danmaku.
    pub fn label(self) -> &'static str {
        match self {
            PriorityChannelPlatform::Youtube => "YouTube",
            PriorityChannelPlatform::Twitch => "Twitch",
        }
    }

    /// Identifier the WebUI expects in status payloads.
    pub fn api_name(self) -> &'static str {
        match self {
            PriorityChannelPlatform::Youtube => "youtube",
            PriorityChannelPlatform::Twitch => "twitch",
        }
    }
}

/// Where the priority channel is live, if anywhere.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PriorityChannelLiveness {
    pub platform: Option<PriorityChannelPlatform>,
    pub title: Option<String>,
    pub topic: Option<String>,
    pub m3u8_url: Option<String>,
    pub stream_id: Option<String>,
}

/// A playable URL already confirmed by yt-dlp/streamlink for a priority switch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefetchedPlayableStream {
    pub platform: PriorityChannelPlatform,
    pub channel_id: String,
    pub topic: Option<String>,
    pub title: Option<String>,
    pub m3u8_url: String,
    pub stream_id: Option<String>,
}

impl PriorityChannelLiveness {
    pub fn is_live(&self) -> bool {
        self.platform.is_some()
    }

    /// Keyword from `streaming_banned_keywords` that would make the monitor skip
    /// this stream. Auto-switch must not force a restream onto a title the main
    /// loop would discard.
    pub fn banned_streaming_keyword(&self, keywords: &[String]) -> Option<String> {
        streaming_banned_hit(self.topic.as_deref(), self.title.as_deref(), keywords)
    }

    /// The URL yt-dlp/streamlink already confirmed, ready for the main loop to
    /// start ffmpeg without fetching again.
    pub fn prefetched_stream(
        &self,
        youtube_channel_id: &str,
        twitch_channel_id: &str,
    ) -> Option<PrefetchedPlayableStream> {
        let platform = self.platform?;
        let m3u8_url = self
            .m3u8_url
            .as_deref()
            .filter(|url| !url.is_empty())?
            .to_string();
        let channel_id = match platform {
            PriorityChannelPlatform::Youtube => youtube_channel_id,
            PriorityChannelPlatform::Twitch => twitch_channel_id,
        };
        if channel_id.is_empty() {
            return None;
        }
        Some(PrefetchedPlayableStream {
            platform,
            channel_id: canonical_channel_id(platform.code(), channel_id),
            topic: self.topic.clone(),
            title: self.title.clone(),
            m3u8_url,
            stream_id: self.stream_id.clone(),
        })
    }
}

fn prefetched_slot() -> MutexGuard<'static, Option<PrefetchedSlot>> {
    PREFETCHED_PLAYABLE_STREAM
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn clear_prefetched_playable_stream() {
    *prefetched_slot() = None;
}

/// Park a confirmed URL for the restream that is about to restart.
pub fn store_prefetched_playable_stream(stream: PrefetchedPlayableStream, config: &Config) {
    *prefetched_slot() = Some(PrefetchedSlot {
        config: config.clone(),
        value: Some((Instant::now(), stream)),
    });
}

/// Take the parked URL if it is for this platform and channel and still fresh.
pub fn take_prefetched_playable_stream(
    platform: PriorityChannelPlatform,
    channel_id: &str,
    video_id: Option<&str>,
) -> Option<PrefetchedPlayableStream> {
    let mut slot = prefetched_slot();
    if slot
        .as_ref()
        .is_some_and(|slot| !crate::config::config_is_current(&slot.config))
    {
        *slot = None;
    }
    let slot = slot.as_mut()?;
    take_matching_prefetch(
        &mut slot.value,
        platform,
        channel_id,
        video_id,
        Instant::now(),
        PREFETCH_TTL,
    )
}

fn take_matching_prefetch(
    slot: &mut Option<(Instant, PrefetchedPlayableStream)>,
    platform: PriorityChannelPlatform,
    channel_id: &str,
    video_id: Option<&str>,
    now: Instant,
    ttl: Duration,
) -> Option<PrefetchedPlayableStream> {
    let (stored_at, stream) = slot.as_ref()?;
    if now.saturating_duration_since(*stored_at) > ttl {
        *slot = None;
        return None;
    }
    if stream.platform != platform
        || canonical_channel_id(platform.code(), &stream.channel_id)
            != canonical_channel_id(platform.code(), channel_id)
    {
        return None;
    }
    if video_id.is_some_and(|expected| stream.stream_id.as_deref() != Some(expected)) {
        return None;
    }
    slot.take().map(|(_, stream)| stream)
}

/// Resolve whether the configured priority channel is live, preferring YouTube.
///
/// Only metadata is fetched: neither yt-dlp nor streamlink is asked for a
/// playable URL. That keeps the WebUI's frequent status polling cheap, but it
/// also means the answer is only as fresh as the upstream APIs — see
/// [`resolve_playable_priority_channel`], which the auto-switch decision uses
/// instead.
///
/// A positive live answer wins immediately. If every usable answer is offline
/// but one or more providers failed, return the errors instead of claiming
/// that the priority channel is offline.
pub async fn resolve_priority_channel_liveness(
    cfg: &Config,
) -> Result<PriorityChannelLiveness, String> {
    let mut failures = Vec::new();
    if !cfg.priority_channel.youtube_channel_id.is_empty() {
        match async {
            Youtube::new(YoutubeTarget::priority(cfg)?, Arc::new(cfg.clone()))
                .metadata()
                .await
        }
        .await
        {
            Ok(status) if status.is_live => {
                return Ok(PriorityChannelLiveness {
                    platform: Some(PriorityChannelPlatform::Youtube),
                    title: status.title,
                    topic: status.topic.filter(|topic| !topic.is_empty()),
                    ..Default::default()
                });
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("[YT] 优先频道监控：状态检查失败：{}", e);
                failures.push(format!("YouTube：{e}"));
            }
        }
    }

    if !cfg.priority_channel.twitch_channel_id.is_empty() {
        match get_twitch_status(&cfg.priority_channel.twitch_channel_id).await {
            Ok((true, topic, title, _)) => {
                return Ok(PriorityChannelLiveness {
                    platform: Some(PriorityChannelPlatform::Twitch),
                    title,
                    topic: topic.filter(|topic| !topic.is_empty()),
                    ..Default::default()
                });
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("[TW] 优先频道监控：状态检查失败：{}", e);
                failures.push(format!("Twitch：{e}"));
            }
        }
    }

    no_live_priority_result(failures)
}

fn no_live_priority_result(failures: Vec<String>) -> Result<PriorityChannelLiveness, String> {
    if failures.is_empty() {
        Ok(PriorityChannelLiveness::default())
    } else {
        Err(failures.join("；"))
    }
}

/// A platform is worth switching to only when it reports live *and* hands over a
/// playable URL.
fn playable_liveness(
    platform: PriorityChannelPlatform,
    is_live: bool,
    topic: Option<String>,
    title: Option<String>,
    m3u8_url: Option<String>,
    stream_id: Option<String>,
) -> Option<PriorityChannelLiveness> {
    if !is_live {
        return None;
    }

    let Some(m3u8_url) = m3u8_url.filter(|url| !url.is_empty()) else {
        tracing::info!(
            "[{}] 优先频道监控：显示开播但拿不到可播放的流地址，暂不切换",
            platform.code()
        );
        return None;
    };

    Some(PriorityChannelLiveness {
        platform: Some(platform),
        title: title.filter(|title| !title.is_empty()),
        topic: topic.filter(|topic| !topic.is_empty()),
        m3u8_url: Some(m3u8_url),
        stream_id: stream_id.filter(|id| !id.is_empty()),
    })
}

async fn priority_youtube_status(cfg: &Config) -> Result<SourceStatus, Box<dyn std::error::Error>> {
    let target = YoutubeTarget::priority(cfg)?;
    let listed_video_id = if target.video_id().is_none() {
        crate::webui::stream_list::cached_live_youtube_video_id(target.channel_id())
    } else {
        None
    };
    Youtube::new(target, Arc::new(cfg.clone()))
        .get_priority_status_ytdlp(listed_video_id.as_deref())
        .await
}

/// Resolve the priority channel to a stream ffmpeg can actually play right now.
///
/// [`resolve_priority_channel_liveness`] answers from metadata alone, and that
/// lags reality in both directions: Holodex flips a scheduled stream to live at
/// its scheduled time even while the streamer is still holding off, and keeps a
/// finished stream marked live for a while after it ends. Switching on metadata
/// alone therefore tears down a working restream for a channel with nothing to
/// play, and bounces back to a priority channel that just went off air.
///
/// yt-dlp/streamlink do not lag, so the auto-switch decision goes through this
/// instead. Metadata is still the first gate — the extra yt-dlp/streamlink call
/// only happens once a switch is actually on the table. The confirmed URL is
/// handed to the main loop via [`store_prefetched_playable_stream`] so the
/// restream can start without a second fetch.
///
/// A platform that errors, or that reports live without a URL, is treated as not
/// switchable, and the next platform still gets its turn.
pub async fn resolve_playable_priority_channel(cfg: &Config) -> PriorityChannelLiveness {
    let keywords = super::banned_keywords::streaming_banned_keywords();
    if !cfg.priority_channel.youtube_channel_id.is_empty() {
        match priority_youtube_status(cfg).await {
            Ok(SourceStatus {
                is_live,
                topic,
                title,
                m3u8_url,
                video_id: stream_id,
                ..
            }) => {
                if let Some(liveness) = playable_liveness(
                    PriorityChannelPlatform::Youtube,
                    is_live,
                    topic,
                    title,
                    m3u8_url,
                    stream_id,
                ) {
                    if liveness.banned_streaming_keyword(&keywords).is_none() {
                        return liveness;
                    }
                }
            }
            Err(e) => tracing::warn!("[YT] 优先频道监控：流地址获取失败：{}", e),
        }
    }

    if !cfg.priority_channel.twitch_channel_id.is_empty() {
        let client = Twitch::new(
            &cfg.priority_channel.twitch_channel_id,
            cfg.twitch.proxy_region.clone(),
            cfg.twitch.proxy.clone(),
        );
        match client.get_status().await {
            Ok(SourceStatus {
                is_live,
                topic,
                title,
                m3u8_url,
                video_id: stream_id,
                ..
            }) => {
                if let Some(liveness) = playable_liveness(
                    PriorityChannelPlatform::Twitch,
                    is_live,
                    topic,
                    title,
                    m3u8_url,
                    stream_id,
                ) {
                    if liveness.banned_streaming_keyword(&keywords).is_none() {
                        return liveness;
                    }
                }
            }
            Err(e) => tracing::warn!("[TW] 优先频道监控：流地址获取失败：{}", e),
        }
    }

    PriorityChannelLiveness::default()
}

/// Observe both source namespaces while priority is held. No playable URL is
/// parked and no switch is attempted until this evidence releases the hold.
pub(crate) async fn observe_priority_sources(
    cfg: &Config,
    warning: &WarningSnapshot,
) -> Vec<SourceObservation> {
    let mut observations = Vec::with_capacity(2);
    if !cfg.priority_channel.youtube_channel_id.is_empty() {
        let source = BroadcastSource::new(
            "YT",
            &cfg.priority_channel.channel_name,
            &cfg.priority_channel.youtube_channel_id,
            None,
        );
        match async {
            Youtube::new(YoutubeTarget::priority(cfg)?, Arc::new(cfg.clone()))
                .warning_status(warning.episode_id_for(&source))
                .await
        }
        .await
        {
            Ok(status) => observations.push(SourceObservation::new(
                BroadcastSource::new(
                    "YT",
                    &cfg.priority_channel.channel_name,
                    &cfg.priority_channel.youtube_channel_id,
                    status.video_id.as_deref(),
                ),
                status.is_live,
                status.start_time.is_some()
                    || status.video_id.as_ref().is_some_and(|id| !id.is_empty()),
            )),
            Err(error) => tracing::warn!(
                "[YT] 优先频道警告复核：状态检查失败；{}",
                crate::logging::safe_diagnostic(&error.to_string())
            ),
        }
    }
    if !cfg.priority_channel.twitch_channel_id.is_empty() {
        match super::twitch::get_twitch_warning_status(&cfg.priority_channel.twitch_channel_id)
            .await
        {
            Ok((is_live, _, _, id)) => observations.push(SourceObservation::new(
                BroadcastSource::new(
                    "TW",
                    &cfg.priority_channel.channel_name,
                    &cfg.priority_channel.twitch_channel_id,
                    id.as_deref(),
                ),
                is_live,
                false,
            )),
            Err(error) => tracing::warn!(
                "[TW] 优先频道警告复核：状态检查失败；{}",
                crate::logging::safe_diagnostic(&error.to_string())
            ),
        }
    }
    observations
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_failure_does_not_become_a_confirmed_offline_result() {
        let offline = no_live_priority_result(Vec::new()).unwrap();
        assert_eq!(offline, PriorityChannelLiveness::default());
        assert_eq!(
            no_live_priority_result(vec!["YouTube：request timed out".into()]).unwrap_err(),
            "YouTube：request timed out"
        );
    }

    #[test]
    fn a_video_pin_never_consumes_a_different_prefetched_episode() {
        let now = Instant::now();
        let mut slot = Some((
            now,
            PrefetchedPlayableStream {
                platform: PriorityChannelPlatform::Youtube,
                channel_id: "UCexample".into(),
                topic: None,
                title: None,
                m3u8_url: "https://example.invalid/a.m3u8".into(),
                stream_id: Some("SM4HBbF7kBY".into()),
            },
        ));
        assert!(take_matching_prefetch(
            &mut slot,
            PriorityChannelPlatform::Youtube,
            "UCexample",
            Some("4s6dVkahNzM"),
            now,
            PREFETCH_TTL
        )
        .is_none());
        assert!(slot.is_some());
        assert!(take_matching_prefetch(
            &mut slot,
            PriorityChannelPlatform::Youtube,
            "UCexample",
            Some("SM4HBbF7kBY"),
            now,
            PREFETCH_TTL
        )
        .is_some());
        assert!(slot.is_none());
    }

    #[test]
    fn twitch_prefetch_uses_canonical_id_and_is_consumed_only_once() {
        let liveness = playable_liveness(
            PriorityChannelPlatform::Twitch,
            true,
            None,
            Some("title".into()),
            Some("https://example.invalid/live.m3u8".into()),
            Some("episode".into()),
        )
        .unwrap();
        let prefetched = liveness.prefetched_stream("", "SomeLogin").unwrap();
        assert_eq!(prefetched.channel_id, "somelogin");
        let now = Instant::now();
        let mut slot = Some((now, prefetched));
        assert!(take_matching_prefetch(
            &mut slot,
            PriorityChannelPlatform::Youtube,
            "somelogin",
            None,
            now,
            PREFETCH_TTL
        )
        .is_none());
        assert!(take_matching_prefetch(
            &mut slot,
            PriorityChannelPlatform::Twitch,
            "SOMELOGIN",
            None,
            now,
            PREFETCH_TTL
        )
        .is_some());
        assert!(take_matching_prefetch(
            &mut slot,
            PriorityChannelPlatform::Twitch,
            "somelogin",
            None,
            now,
            PREFETCH_TTL
        )
        .is_none());
    }

    #[test]
    fn youtube_prefetch_keeps_case_sensitive_ids_and_expires() {
        let liveness = playable_liveness(
            PriorityChannelPlatform::Youtube,
            true,
            None,
            None,
            Some("https://example.invalid/live.m3u8".into()),
            None,
        )
        .unwrap();
        let now = Instant::now();
        let mut slot = Some((now, liveness.prefetched_stream("UCAb", "").unwrap()));
        assert!(take_matching_prefetch(
            &mut slot,
            PriorityChannelPlatform::Youtube,
            "UCab",
            None,
            now,
            PREFETCH_TTL
        )
        .is_none());
        assert!(take_matching_prefetch(
            &mut slot,
            PriorityChannelPlatform::Youtube,
            "UCAb",
            None,
            now + PREFETCH_TTL + Duration::from_secs(1),
            PREFETCH_TTL
        )
        .is_none());
        assert!(slot.is_none());
    }

    #[test]
    fn a_platform_reporting_offline_is_not_switchable() {
        assert_eq!(
            playable_liveness(
                PriorityChannelPlatform::Youtube,
                false,
                None,
                Some("stream".to_string()),
                Some("https://example.com/live.m3u8".to_string()),
                None,
            ),
            None
        );
    }

    #[test]
    fn live_metadata_without_a_stream_url_is_not_switchable() {
        // Holodex marks a scheduled stream live at its scheduled time, and keeps
        // an ended one live for a while: without a URL there is nothing to play.
        assert_eq!(
            playable_liveness(
                PriorityChannelPlatform::Youtube,
                true,
                None,
                Some("stream".to_string()),
                None,
                None,
            ),
            None
        );
        assert_eq!(
            playable_liveness(
                PriorityChannelPlatform::Twitch,
                true,
                None,
                Some("stream".to_string()),
                Some(String::new()),
                None,
            ),
            None
        );
    }

    #[test]
    fn live_metadata_with_a_stream_url_switches() {
        let liveness = playable_liveness(
            PriorityChannelPlatform::Twitch,
            true,
            Some("Just Chatting".to_string()),
            Some("stream".to_string()),
            Some("https://example.com/live.m3u8".to_string()),
            Some("stream-id".to_string()),
        )
        .expect("a live platform with a stream URL is switchable");

        assert!(liveness.is_live());
        assert_eq!(liveness.platform, Some(PriorityChannelPlatform::Twitch));
        assert_eq!(liveness.title.as_deref(), Some("stream"));
        assert_eq!(liveness.topic.as_deref(), Some("Just Chatting"));
        assert_eq!(
            liveness.m3u8_url.as_deref(),
            Some("https://example.com/live.m3u8")
        );
        assert_eq!(liveness.stream_id.as_deref(), Some("stream-id"));
    }

    #[test]
    fn an_empty_title_is_reported_as_missing() {
        // Twitch fills a missing title in with an empty string; callers log it
        // as "无标题" only when it is None.
        let liveness = playable_liveness(
            PriorityChannelPlatform::Twitch,
            true,
            Some(String::new()),
            Some(String::new()),
            Some("https://example.com/live.m3u8".to_string()),
            None,
        )
        .expect("a live platform with a stream URL is switchable");

        assert_eq!(liveness.title, None);
        assert_eq!(liveness.topic, None);
    }

    #[test]
    fn a_banned_streaming_keyword_blocks_auto_switch() {
        let liveness = playable_liveness(
            PriorityChannelPlatform::Youtube,
            true,
            None,
            Some("【ASMR】睡眠導入".to_string()),
            Some("https://example.com/live.m3u8".to_string()),
            None,
        )
        .expect("a live platform with a stream URL is switchable");

        let keywords = vec!["asmr".to_string(), "gta".to_string()];
        assert_eq!(
            liveness.banned_streaming_keyword(&keywords).as_deref(),
            Some("asmr")
        );
    }

    #[test]
    fn a_banned_keyword_in_the_topic_blocks_auto_switch() {
        let liveness = playable_liveness(
            PriorityChannelPlatform::Twitch,
            true,
            Some("Just Chatting".to_string()),
            Some("雑談".to_string()),
            Some("https://example.com/live.m3u8".to_string()),
            None,
        )
        .expect("a live platform with a stream URL is switchable");

        let keywords = vec!["just chatting".to_string()];
        assert_eq!(
            liveness.banned_streaming_keyword(&keywords).as_deref(),
            Some("just chatting")
        );
    }

    #[test]
    fn a_clean_title_does_not_block_auto_switch() {
        let liveness = playable_liveness(
            PriorityChannelPlatform::Youtube,
            true,
            Some("League of Legends".to_string()),
            Some("ランク".to_string()),
            Some("https://example.com/live.m3u8".to_string()),
            None,
        )
        .expect("a live platform with a stream URL is switchable");

        let keywords = vec!["asmr".to_string(), "just chatting".to_string()];
        assert!(liveness.banned_streaming_keyword(&keywords).is_none());
    }
}
