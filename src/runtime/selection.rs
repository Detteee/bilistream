use super::{canonical_channel_id, Config, StreamCandidate, StreamPlatform};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChannelProbe {
    pub(super) platform: StreamPlatform,
    pub(super) channel_name: String,
    pub(super) channel_id: String,
    pub(super) video_id: Option<String>,
}

#[derive(Default)]
pub(super) struct SourceProbePlan {
    pub(super) channels: Vec<ChannelProbe>,
    pub(super) youtube: Option<usize>,
    pub(super) twitch: Option<usize>,
    pub(super) priority_youtube: Option<usize>,
    pub(super) priority_twitch: Option<usize>,
}

impl SourceProbePlan {
    fn add(
        &mut self,
        enabled: bool,
        platform: StreamPlatform,
        name: &str,
        id: &str,
        video_id: Option<&str>,
    ) -> Option<usize> {
        let id = canonical_channel_id(platform.code(), id);
        if !enabled || id.is_empty() {
            return None;
        }
        let video_id = video_id.map(str::trim).filter(|value| !value.is_empty());
        if let Some(index) = self.channels.iter().position(|probe| {
            probe.platform == platform
                && probe.channel_id == id
                && probe.video_id.as_deref() == video_id
        }) {
            return Some(index);
        }
        self.channels.push(ChannelProbe {
            platform,
            channel_name: name.to_owned(),
            channel_id: id,
            video_id: video_id.map(str::to_string),
        });
        Some(self.channels.len() - 1)
    }

    pub(super) fn for_config(cfg: &Config) -> Self {
        let mut plan = Self::default();
        plan.youtube = plan.add(
            cfg.youtube.enable_monitor,
            StreamPlatform::Youtube,
            &cfg.youtube.channel_name,
            &cfg.youtube.channel_id,
            cfg.youtube.video_id.as_deref(),
        );
        plan.priority_youtube = plan.add(
            cfg.priority_channel.enabled,
            StreamPlatform::Youtube,
            &cfg.priority_channel.channel_name,
            &cfg.priority_channel.youtube_channel_id,
            crate::plugins::youtube::YoutubeTarget::priority_video_id(cfg),
        );
        plan.twitch = plan.add(
            cfg.twitch.enable_monitor,
            StreamPlatform::Twitch,
            &cfg.twitch.channel_name,
            &cfg.twitch.channel_id,
            None,
        );
        plan.priority_twitch = plan.add(
            cfg.priority_channel.enabled,
            StreamPlatform::Twitch,
            &cfg.priority_channel.channel_name,
            &cfg.priority_channel.twitch_channel_id,
            None,
        );
        plan
    }
}

pub(super) fn select_stream(
    youtube: &StreamCandidate,
    twitch: &StreamCandidate,
    niconico: &StreamCandidate,
) -> Option<StreamCandidate> {
    [youtube, twitch]
        .into_iter()
        .filter(|candidate| candidate.is_priority)
        .chain([niconico, youtube, twitch])
        .find(|candidate| candidate.is_playable())
        .cloned()
}

#[derive(PartialEq, Eq)]
struct PlaybackKey {
    platform: StreamPlatform,
    channel_id: String,
    episode_id: Option<String>,
}

impl PlaybackKey {
    fn for_candidate(candidate: &StreamCandidate) -> Self {
        Self {
            platform: candidate.platform,
            channel_id: candidate.channel_id.clone(),
            episode_id: candidate.stream_id.clone(),
        }
    }
}

pub(super) struct ResolvedPlayback {
    key: PlaybackKey,
    result: StreamCandidate,
}

pub(super) async fn resolve_in_order<Resolve, Work>(
    slots: &mut [&mut StreamCandidate],
    resolved: &mut Vec<ResolvedPlayback>,
    mut resolve: Resolve,
) -> Option<()>
where
    Resolve: FnMut(StreamCandidate) -> Work,
    Work: std::future::Future<Output = Option<StreamCandidate>>,
{
    for slot in slots {
        if !slot.is_live {
            continue;
        }
        if !slot.is_playable() && slot.platform != StreamPlatform::Niconico {
            let key = PlaybackKey::for_candidate(slot);
            let result = match resolved.iter().find(|previous| previous.key == key) {
                Some(previous) => previous.result.clone(),
                None => {
                    let result = resolve((**slot).clone()).await?;
                    resolved.push(ResolvedPlayback {
                        key,
                        result: result.clone(),
                    });
                    result
                }
            };
            slot.is_live = result.is_live;
            slot.topic = result.topic;
            slot.title = result.title;
            slot.m3u8_url = result.m3u8_url;
            slot.stream_id = result.stream_id;
        }
        if slot.is_playable() {
            break;
        }
    }
    Some(())
}
