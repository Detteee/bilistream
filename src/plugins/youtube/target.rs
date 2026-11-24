use crate::config::Config;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct YoutubeTarget {
    channel_id: String,
    video_id: Option<String>,
}

impl YoutubeTarget {
    pub fn new(channel_id: &str, video_id: Option<&str>) -> Result<Self, String> {
        let channel_id = channel_id.trim();
        if channel_id.is_empty() {
            return Err("尚未配置 YouTube 频道".into());
        }
        if !channel_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err("YouTube 频道 ID 格式无效".into());
        }
        let video_id = video_id.map(str::trim).filter(|id| !id.is_empty());
        if video_id.is_some_and(|id| {
            id.len() != 11
                || !id
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        }) {
            return Err("YouTube 视频 ID 格式无效".into());
        }
        Ok(Self {
            channel_id: channel_id.into(),
            video_id: video_id.map(str::to_string),
        })
    }

    pub fn configured(cfg: &Config) -> Result<Self, String> {
        Self::new(&cfg.youtube.channel_id, cfg.youtube.video_id.as_deref())
    }

    pub(crate) fn priority(cfg: &Config) -> Result<Self, String> {
        let channel = cfg.priority_channel.youtube_channel_id.trim();
        Self::new(channel, Self::priority_video_id(cfg))
    }

    pub(crate) fn priority_video_id(cfg: &Config) -> Option<&str> {
        (cfg.priority_channel.youtube_channel_id.trim() == cfg.youtube.channel_id.trim())
            .then_some(cfg.youtube.video_id.as_deref())
            .flatten()
    }

    pub fn channel_id(&self) -> &str {
        &self.channel_id
    }

    pub fn video_id(&self) -> Option<&str> {
        self.video_id.as_deref()
    }

    pub fn url(&self) -> String {
        match self.video_id() {
            Some(id) => format!("https://www.youtube.com/watch?v={id}"),
            None => format!("https://www.youtube.com/channel/{}/live", self.channel_id),
        }
    }

    pub(crate) fn for_video(&self, video_id: Option<&str>) -> Result<Self, String> {
        if let (Some(expected), Some(observed)) = (self.video_id(), video_id) {
            if expected != observed {
                return Err("所选 YouTube 视频已变化，请重新选择".into());
            }
        }
        Self::new(self.channel_id(), self.video_id().or(video_id))
    }

    pub(crate) fn validate_video(&self, channel_id: &str, video_id: &str) -> Result<(), String> {
        if channel_id != self.channel_id() {
            return Err("YouTube 视频不属于所选频道".into());
        }
        if self.video_id().is_some_and(|expected| expected != video_id) {
            return Err("YouTube 返回了不同视频，拒绝替换所选场次".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_and_video_targets_have_distinct_identity_and_urls() {
        let channel = YoutubeTarget::new(" UCexample ", None).unwrap();
        let first = YoutubeTarget::new("UCexample", Some("SM4HBbF7kBY")).unwrap();
        let second = YoutubeTarget::new("UCexample", Some("4s6dVkahNzM")).unwrap();
        assert_ne!(channel, first);
        assert_ne!(first, second);
        assert_eq!(
            channel.url(),
            "https://www.youtube.com/channel/UCexample/live"
        );
        assert_eq!(first.url(), "https://www.youtube.com/watch?v=SM4HBbF7kBY");
        assert_eq!(second.url(), "https://www.youtube.com/watch?v=4s6dVkahNzM");
        assert!(first.validate_video("UCexample", "4s6dVkahNzM").is_err());
        assert!(first.validate_video("UCother", "SM4HBbF7kBY").is_err());
        assert!(first.validate_video("UCexample", "SM4HBbF7kBY").is_ok());
    }

    #[test]
    fn target_validation_and_refetch_never_turn_a_pin_into_another_video() {
        for invalid in [
            "short",
            "https://x/y",
            "abcdefghij/",
            "abcdefghij?",
            "abcdefghij中",
        ] {
            assert!(YoutubeTarget::new("UCexample", Some(invalid)).is_err());
        }
        assert!(YoutubeTarget::new("", Some("SM4HBbF7kBY")).is_err());
        let channel = YoutubeTarget::new("UCexample", None).unwrap();
        let first = channel.for_video(Some("SM4HBbF7kBY")).unwrap();
        assert_eq!(first.video_id(), Some("SM4HBbF7kBY"));
        assert_eq!(first.for_video(None).unwrap(), first);
        assert!(first.for_video(Some("4s6dVkahNzM")).is_err());
    }
}
