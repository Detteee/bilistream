use chrono::{DateTime, Local, NaiveDate};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::Path;

const YOUTUBE: &str = "https://www.youtube.com/@-kamitochannel-2486";
const TWITCH: &str = "https://www.twitch.tv/kamito_jp";
pub(super) const WEEK: u64 = 7 * 86400;

#[derive(Clone, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    pub revision: u64,
    pub enabled: bool,
    pub automatic: bool,
    pub youtube: String,
    pub twitch: String,
    #[serde(default)]
    pub storage_path: String,
}

impl Settings {
    pub fn validate(&mut self) -> Result<(), &'static str> {
        self.youtube = self.youtube.trim().to_owned();
        self.twitch = self.twitch.trim().to_ascii_lowercase();
        self.storage_path = self.storage_path.trim().to_owned();
        let storage_path = Path::new(&self.storage_path);
        if self.storage_path.len() > 4096
            || self.storage_path.chars().any(char::is_control)
            || (!self.storage_path.is_empty()
                && (!storage_path.is_absolute() || storage_path.parent().is_none()))
        {
            return Err("录像存储路径须为空或有效的绝对目录路径");
        }
        if !self.youtube.is_empty()
            && !(self.youtube.starts_with("UC")
                && self.youtube.len() == 24
                && valid_id(&self.youtube))
        {
            return Err("请填写以 UC 开头的 YouTube 频道 ID");
        }
        if self.twitch.len() > 25
            || !self
                .twitch
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err("请填写 Twitch 频道登录名");
        }
        if self.enabled && self.youtube.is_empty() && self.twitch.is_empty() {
            return Err("请至少配置一个录像来源");
        }
        Ok(())
    }

    pub fn channel(&self, platform: Platform) -> &str {
        match platform {
            Platform::YouTube => &self.youtube,
            Platform::Twitch => &self.twitch,
        }
    }
}

fn valid_id(id: &str) -> bool {
    id.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
pub(crate) enum Platform {
    YouTube,
    Twitch,
}

impl Platform {
    pub fn valid_video(self, id: &str) -> bool {
        match self {
            Self::YouTube => id.len() == 11 && valid_id(id),
            Self::Twitch => {
                !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit())
            }
        }
    }

    pub fn source(self) -> &'static str {
        match self {
            Self::YouTube => YOUTUBE,
            Self::Twitch => TWITCH,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Waiting,
    Ready,
    Downloading,
    Review,
    Queued,
    Uploading,
    Submitting,
    Submitted,
    Failed,
    Uncertain,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Part {
    pub size: Option<u64>,
    pub sent: u64,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Job {
    pub key: String,
    pub platform: Platform,
    pub channel: String,
    pub video: String,
    #[serde(default)]
    pub from_event: bool,
    #[serde(default)]
    pub confirmed: bool,
    pub title: String,
    pub desc: String,
    pub cover: bool,
    pub phase: Phase,
    pub reason: String,
    pub attempts: u8,
    pub next_check_at: u64,
    pub parts: Vec<Part>,
    pub current: usize,
    /// yt-dlp's current single-file transfer. These fields remain empty
    /// outside the Downloading phase so a retry never shows stale progress.
    #[serde(default)]
    pub downloaded_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_total_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_line: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chunk_limit: Option<u8>,
    pub submitted_at: Option<u64>,
    pub revision: u64,
}

impl Job {
    pub fn dated_title(title: &str, day: NaiveDate) -> String {
        let title = format!("【{}】{}", day.format("%m.%d"), title.trim());
        title
            .chars()
            .take(80)
            .collect::<String>()
            .trim_end()
            .to_owned()
    }

    pub fn description(day: NaiveDate) -> String {
        format!(" 直播日期：{} Kamito YouTube ➡ {YOUTUBE} Twitter ➡ https://twitter.com/kamito_otaku Twitch ➡ {TWITCH} ", day.format("%Y年%m月%d日"))
    }

    pub fn new(
        platform: Platform,
        channel: &str,
        video: &str,
        title: &str,
        date: DateTime<Local>,
    ) -> Option<Self> {
        if !platform.valid_video(video) {
            return None;
        }
        let title = Self::dated_title(title, date.date_naive());
        let desc = Self::description(date.date_naive());
        Some(Self {
            key: format!("{platform:?}-{video}"),
            platform,
            channel: channel.into(),
            video: video.into(),
            from_event: false,
            confirmed: false,
            title,
            desc,
            cover: false,
            phase: Phase::Waiting,
            reason: String::new(),
            attempts: 0,
            next_check_at: 0,
            parts: Vec::new(),
            current: 0,
            downloaded_bytes: 0,
            download_total_bytes: None,
            upload_line: None,
            chunk_limit: None,
            submitted_at: None,
            revision: 0,
        })
    }

    pub fn has_source_cover(&self) -> bool {
        self.platform == Platform::YouTube && self.cover
    }

    pub fn submission(&self, cover: &str, videos: Vec<Value>) -> Value {
        // Twitch leaves frame selection to Bilibili, including on retried jobs.
        let cover = if self.platform == Platform::Twitch {
            ""
        } else {
            cover
        };
        json!({"copyright":2, "source":self.platform.source(), "tid":65, "tag":"Kamito",
            "dynamic":"", "desc_format_id":0, "desc":self.desc, "title":self.title,
            "cover":cover, "videos":videos})
    }

    pub fn wait(&mut self, now: u64, reason: &str) {
        self.phase = Phase::Waiting;
        self.reason = reason.to_owned();
        self.next_check_at = now + backoff(self.attempts);
        self.attempts = self.attempts.saturating_add(1);
        self.clear_download_progress();
    }

    pub fn clear_download_progress(&mut self) {
        self.downloaded_bytes = 0;
        self.download_total_bytes = None;
    }

    pub fn fail(&mut self, reason: impl Into<String>) {
        self.phase = Phase::Failed;
        self.reason = reason.into();
    }

    pub fn prepared(&mut self, automatic: bool) {
        self.phase = if automatic && self.has_source_cover() {
            Phase::Queued
        } else {
            Phase::Review
        };
        self.reason.clear();
    }

    pub fn can_submit(&self, settings: &Settings) -> bool {
        settings.enabled
            && settings.channel(self.platform) == self.channel
            && (self.confirmed || (self.has_source_cover() && settings.automatic))
    }

    pub fn recover(&mut self) {
        match self.phase {
            Phase::Downloading => {
                self.phase = Phase::Ready;
                self.clear_download_progress();
            }
            Phase::Uploading => self.fail("上传中断，可重试"),
            Phase::Submitting => self.uncertain(),
            _ => {}
        }
    }

    pub fn uncertain(&mut self) {
        self.phase = Phase::Uncertain;
        self.reason = "提交结果未知，请先到 B 站稿件管理核对，避免重复投稿".into();
    }

    pub fn accepted(&mut self) {
        self.phase = Phase::Submitted;
        self.submitted_at = Some(crate::storage::now());
        self.reason.clear();
    }
}

pub(super) fn backoff(attempt: u8) -> u64 {
    [120, 300, 600, 900][usize::from(attempt.min(3))]
}

#[cfg(test)]
mod tests {
    use super::{Job, Phase, Platform, Settings};

    #[test]
    fn storage_path_is_empty_or_an_absolute_non_root_directory() {
        assert!(Settings::default().validate().is_ok());

        let mut relative = Settings {
            storage_path: "downloads".into(),
            ..Default::default()
        };
        assert!(relative.validate().is_err());

        let mut filesystem_root = Settings {
            storage_path: std::path::MAIN_SEPARATOR.to_string(),
            ..Default::default()
        };
        assert!(filesystem_root.validate().is_err());

        let mut absolute = Settings {
            storage_path: std::env::temp_dir().to_string_lossy().into_owned(),
            ..Default::default()
        };
        assert!(absolute.validate().is_ok());
    }

    #[test]
    fn recovered_downloads_restart_from_zero_without_stale_progress() {
        let mut job = Job::new(
            Platform::YouTube,
            "UCexample",
            "SM4HBbF7kBY",
            "replay",
            chrono::Local::now(),
        )
        .unwrap();
        job.phase = Phase::Downloading;
        job.downloaded_bytes = 512;
        job.download_total_bytes = Some(1024);

        job.recover();

        assert_eq!(job.phase, Phase::Ready);
        assert_eq!(job.downloaded_bytes, 0);
        assert_eq!(job.download_total_bytes, None);
    }
}
