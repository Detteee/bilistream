//! SG-local recording queue. Relay elections do not move this service.
mod discovery;
mod media;
mod model;
mod network;
mod queue;
mod submit;

use crate::events::{EndReason, EventKind};
use crate::storage::now;
use crate::{AppState, Config};
use anyhow::Result;
use futures_util::{stream, StreamExt};
use model::backoff;
pub(crate) use model::{Job, Phase, Platform, Settings};
pub(crate) use network::{Network, Route, MAX_CHUNKS};
pub(crate) use queue::settings_error_message;
use queue::Queue;
use serde::Serialize;
use std::collections::HashMap;
use std::time::Duration;
use tokio::sync::{Mutex, Notify, OnceCell, RwLock};

#[derive(Default)]
pub(crate) struct Service {
    standalone: OnceCell<Standalone>,
    queue: OnceCell<Queue>,
    youtube: Notify,
    twitch: Notify,
    check: Notify,
    download: Notify,
    upload: Notify,
    health: Notify,
    // A manual benchmark shares the upload link with the single worker.
    pub upload_link: Mutex<()>,
    pub pending_login: Mutex<Option<(String, tokio::time::Instant)>>,
    pub status: RwLock<Status>,
}

struct Standalone {
    preview: bool,
}

#[derive(Default, Serialize)]
pub(crate) struct Status {
    last_scan: Option<u64>,
    errors: HashMap<Platform, &'static str>,
    yt_dlp: Option<bool>,
    ffmpeg: Option<bool>,
    pub login_valid: Option<bool>,
    pub speed_test: Option<network::Report>,
}

pub(crate) fn sg_config() -> Option<Config> {
    let cfg = crate::config::load_config_snapshot().ok()?;
    is_sg(&cfg).then_some(cfg)
}

fn is_sg(config: &Config) -> bool {
    config.cluster.node_id.trim().eq_ignore_ascii_case("sg")
}

pub(crate) fn start(state: AppState) -> tokio::task::JoinHandle<()> {
    let mut events = crate::events::register("uploads", 64, |event| {
        matches!(
            event,
            EventKind::SessionStarted { .. } | EventKind::SessionEnded { .. }
        )
    });
    tokio::spawn(async move {
        let service = state.uploads();
        loop {
            if sg_config().is_none() {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(10)) => {},
                    event = events.recv() => if event.is_none() { break; },
                }
                continue;
            }
            let Ok(queue) = service.queue().await else {
                tracing::warn!("无法打开 SG 录像投稿队列");
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            };
            let observe = async {
                let mut sessions = HashMap::<u64, _>::new();
                while let Some(event) = events.recv().await {
                    match &event.kind {
                        EventKind::SessionStarted {
                            seq,
                            platform,
                            channel_id,
                            source_id,
                            title,
                            ..
                        } => {
                            let platform = match *platform {
                                "YT" => Platform::YouTube,
                                "TW" => Platform::Twitch,
                                _ => continue,
                            };
                            sessions.retain(|id, _| id.saturating_add(64) >= *seq);
                            sessions.insert(
                                *seq,
                                (
                                    platform,
                                    channel_id.clone(),
                                    source_id.clone(),
                                    title.clone(),
                                ),
                            );
                        }
                        EventKind::SessionEnded { seq, reason } => {
                            let Some((platform, channel, source, title)) = sessions.remove(seq)
                            else {
                                continue;
                            };
                            if *reason != EndReason::SourceEnded {
                                continue;
                            }
                            let Ok(settings) = queue.settings().await else {
                                continue;
                            };
                            if !settings.enabled
                                || settings.channel(platform) != channel
                                || channel.is_empty()
                            {
                                continue;
                            }
                            if service
                                .ended(
                                    queue,
                                    platform,
                                    channel,
                                    source.as_deref(),
                                    title.as_deref(),
                                    event.at,
                                )
                                .await
                                .is_err()
                            {
                                tracing::warn!("录像结束事件保存失败，等待补查");
                            }
                        }
                        _ => {}
                    }
                }
            };
            tokio::select! {
                _ = observe => break,
                _ = service.reconcile(queue,Platform::YouTube,&service.youtube) => {},
                _ = service.reconcile(queue,Platform::Twitch,&service.twitch) => {},
                _ = service.worker(queue,Phase::Waiting,&service.check) => {},
                _ = service.worker(queue,Phase::Ready,&service.download) => {},
                _ = service.worker(queue,Phase::Queued,&service.upload) => {},
                _ = service.diagnostics(queue) => {},
                _ = async {
                    while sg_config().is_some() { tokio::time::sleep(Duration::from_secs(5)).await; }
                } => {},
            }
            if queue.recover().await.is_err() {
                tracing::warn!("恢复中断的投稿任务失败");
            }
        }
    })
}

impl Service {
    pub async fn test_lines(&self) -> Result<network::Report, &'static str> {
        let report = network::probe().await?;
        self.status.write().await.speed_test = Some(report.clone());
        Ok(report)
    }

    pub fn is_standalone(&self) -> bool {
        self.standalone.get().is_some()
    }

    pub fn preview(&self) -> bool {
        self.standalone.get().is_some_and(|mode| mode.preview)
    }

    pub async fn standalone(&self, preview: bool) -> Result<()> {
        tokio::task::spawn_blocking(|| -> Result<()> {
            let store = crate::storage::global()?;
            if store.revision("config.json")?.is_none() {
                let mut config = crate::webui::api::initial_config();
                config.cluster.node_id = "sg".into();
                config.cluster.node_name = "SG".into();
                store.compare_exchange("config.json", 0, serde_json::to_value(config)?)?;
            }
            anyhow::ensure!(
                sg_config().is_some_and(|cfg| !cfg.cluster.enabled),
                "需要 SG 独立数据目录"
            );
            Ok(())
        })
        .await??;
        self.standalone
            .set(Standalone { preview })
            .map_err(|_| anyhow::anyhow!("投稿服务已启动"))?;
        self.queue().await?;
        Ok(())
    }

    async fn ended(
        &self,
        queue: &Queue,
        platform: Platform,
        channel: String,
        source: Option<&str>,
        title: Option<&str>,
        at: u64,
    ) -> Result<()> {
        // A YouTube source ID also identifies its replay. A Twitch stream ID
        // identifies a live broadcast, so resolve the VOD through the list.
        if platform == Platform::YouTube {
            if let Some(mut job) = Job::new(
                platform,
                &channel,
                source.unwrap_or_default(),
                title.unwrap_or_default(),
                chrono::Local::now(),
            ) {
                job.from_event = true;
                queue.insert(vec![job]).await?;
                self.check.notify_one();
                return Ok(());
            }
            self.youtube.notify_one();
        } else {
            queue.source_ended(channel, at).await?;
            self.twitch.notify_one();
        }
        Ok(())
    }

    pub async fn queue(&self) -> Result<&Queue> {
        self.queue
            .get_or_try_init(|| async {
                let preview = self.preview();
                tokio::task::spawn_blocking(move || {
                    Queue::open(crate::storage::global()?.data_dir(), preview)
                })
                .await?
            })
            .await
    }

    pub fn wake(&self, rescan: bool) {
        if rescan {
            self.youtube.notify_one();
            self.twitch.notify_one();
            self.health.notify_one();
        }
        self.check.notify_one();
        self.download.notify_one();
        self.upload.notify_one();
    }

    async fn reconcile(&self, queue: &Queue, platform: Platform, wake: &Notify) {
        let mut attempts = 0;
        loop {
            let mut delay = 1800;
            if let Ok(settings) = queue.settings().await {
                let channel = settings.channel(platform);
                if settings.enabled && !channel.is_empty() {
                    let result = discovery::scan(queue, platform, channel, self.preview()).await;
                    let mut status = self.status.write().await;
                    status.last_scan = Some(now());
                    match result {
                        Ok(pending) => {
                            status.errors.remove(&platform);
                            self.check.notify_one();
                            if !pending {
                                attempts = 0;
                            }
                        }
                        Err(error) => {
                            status.errors.insert(platform, error);
                        }
                    }
                    if result != Ok(false) {
                        delay = backoff(attempts);
                        attempts = attempts.saturating_add(1);
                    }
                } else {
                    self.status.write().await.errors.remove(&platform);
                }
            } else {
                delay = 30;
            }
            tokio::select! {
                _ = wake.notified() => {
                    attempts = 0;
                }
                _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
            }
        }
    }

    async fn worker(&self, queue: &Queue, phase: Phase, wake: &Notify) {
        loop {
            let delay = match self.advance(queue, phase).await {
                Ok(0) => continue,
                Ok(seconds) => seconds,
                Err(_) => {
                    tracing::warn!("录像队列更新失败，请检查存储状态");
                    30
                }
            };
            let _ = tokio::time::timeout(Duration::from_secs(delay), wake.notified()).await;
        }
    }

    async fn advance(&self, queue: &Queue, phase: Phase) -> Result<u64> {
        let (settings, jobs, login) = queue.snapshot(false).await?;
        if !settings.enabled || (phase == Phase::Queued && (!login || self.preview())) {
            return Ok(1800);
        }
        let mut candidates = jobs
            .into_iter()
            .filter(|job| job.phase == phase && settings.channel(job.platform) == job.channel);
        let Some(config) = sg_config() else {
            return Ok(30);
        };
        if phase == Phase::Waiting {
            let mut due: Vec<_> = candidates.collect();
            due.sort_by_key(|job| job.next_check_at);
            let Some(first) = due.first() else {
                return Ok(1800);
            };
            let time = now();
            if first.next_check_at > time {
                return Ok(first.next_check_at - time);
            }
            let checks = due
                .into_iter()
                .take_while(|job| job.next_check_at <= time)
                .take(3);
            let results = stream::iter(checks)
                .map(|job| self.check_job(queue, job, &config))
                .buffer_unordered(3)
                .collect::<Vec<_>>()
                .await;
            for result in results {
                result?;
            }
        } else if let Some(mut job) = candidates.next() {
            if phase == Phase::Ready {
                let dir = queue.job_directory(&job.key)?;
                job.phase = Phase::Downloading;
                job.clear_download_progress();
                queue.save(&mut job).await?;
                match media::prepare(&mut job, &config, &dir, self.preview(), queue).await {
                    Ok(()) => job.prepared(!self.preview() && settings.automatic),
                    Err(reason) if media::retry_later(reason) => job.wait(now(), reason),
                    Err(reason) => {
                        job.clear_download_progress();
                        job.fail(reason);
                    }
                }
                queue.save(&mut job).await?;
                self.check.notify_one();
                self.upload.notify_one();
            } else {
                let _link = self.upload_link.lock().await;
                if sg_config().is_none() || !job.can_submit(&queue.settings().await?) {
                    return Ok(1);
                }
                submit::upload(self, queue, &mut job).await?;
            }
        } else {
            return Ok(1800);
        }
        Ok(0)
    }

    async fn check_job(&self, queue: &Queue, mut job: Job, config: &Config) -> Result<()> {
        let confirmed_by_index = job.platform == Platform::YouTube
            && discovery::confirm_youtube_job_from_peer_index(&mut job);
        let result = if confirmed_by_index {
            Ok(())
        } else {
            match job.platform {
                Platform::YouTube => match media::youtube_ready(&mut job, config).await {
                    Err(reason)
                        if media::should_try_download_after_metadata_failure(
                            job.attempts,
                            reason,
                        ) =>
                    {
                        tracing::warn!("SG YouTube 回放元数据检查连续失败，改由实际下载复核");
                        Ok(())
                    }
                    result => result,
                },
                Platform::Twitch => discovery::twitch_ready(&job).await,
            }
        };
        if let Err(reason) = result {
            job.wait(now(), reason);
        } else {
            job.phase = Phase::Ready;
            job.reason.clear();
        }
        queue.save(&mut job).await?;
        if job.phase == Phase::Ready {
            self.download.notify_one();
        }
        Ok(())
    }

    async fn diagnostics(&self, queue: &Queue) {
        loop {
            let (yt, ffmpeg, probe) = tokio::join!(
                crate::deps::check_command_installed("yt-dlp"),
                crate::deps::check_command_installed("ffmpeg"),
                crate::deps::check_command_installed("ffprobe")
            );
            let valid = match queue.login().await {
                Ok(login) => submit::valid_login(&login).await,
                Err(_) => None,
            };
            let mut status = self.status.write().await;
            status.yt_dlp = Some(yt);
            status.ffmpeg = Some(ffmpeg && probe);
            status.login_valid = valid;
            drop(status);
            if queue.cleanup().await.is_err() {
                tracing::warn!("清理已投稿录像失败");
            }
            let _ = tokio::time::timeout(Duration::from_secs(300), self.health.notified()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::uploads::model::Part;
    use chrono::Local;
    use serde_json::json;
    use std::fs;

    #[tokio::test]
    async fn source_end_targets_exact_youtube_id_and_waits_for_twitch_vod() {
        assert!(is_sg(&crate::test_support::config("SG", 1)));
        assert!(!is_sg(&crate::test_support::config("jp", 99)));
        let dir =
            std::env::temp_dir().join(format!("bilistream-upload-events-{}", std::process::id()));
        let service = Service::default();
        let queue = Queue::open(&dir, false).unwrap();
        let at = now();
        for _ in 0..2 {
            service
                .ended(
                    &queue,
                    Platform::YouTube,
                    "youtube".into(),
                    Some("abcdefghijk"),
                    Some("title"),
                    at,
                )
                .await
                .unwrap();
        }
        service
            .ended(
                &queue,
                Platform::Twitch,
                "twitch".into(),
                Some("12345"),
                None,
                at,
            )
            .await
            .unwrap();
        drop(queue);
        let queue = Queue::open(&dir, false).unwrap();
        let (_, jobs, _) = queue.snapshot(false).await.unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].video, "abcdefghijk");
        assert_eq!(jobs[0].next_check_at, 0);
        assert_eq!(queue.pending_end("twitch".into()).await.unwrap(), Some(at));
        queue
            .finish_scan("twitch".into(), at - 1, "Twitch-321".into())
            .await
            .unwrap();
        assert_eq!(queue.pending_end("twitch".into()).await.unwrap(), Some(at));
        let mut vods = Vec::new();
        for video in ["321", "456"] {
            let mut vod =
                Job::new(Platform::Twitch, "twitch", video, "title", Local::now()).unwrap();
            vod.wait(at, "processing");
            vods.push(vod);
        }
        queue.insert(vods).await.unwrap();
        queue
            .finish_scan("twitch".into(), at, "Twitch-321".into())
            .await
            .unwrap();
        assert_eq!(queue.pending_end("twitch".into()).await.unwrap(), None);
        assert_eq!(
            queue
                .get("Twitch-321".into())
                .await
                .unwrap()
                .unwrap()
                .next_check_at,
            0
        );
        assert_eq!(
            queue
                .get("Twitch-456".into())
                .await
                .unwrap()
                .unwrap()
                .next_check_at,
            at + 120
        );
        drop(queue);
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn turning_off_automatic_keeps_only_confirmed_jobs_in_submission_queue() {
        let dir =
            std::env::temp_dir().join(format!("bilistream-upload-auto-{}", std::process::id()));
        let queue = Queue::open(&dir, false).unwrap();
        let mut settings = Settings {
            enabled: true,
            automatic: true,
            youtube: "youtube".into(),
            ..Default::default()
        };
        queue.save_settings(settings.clone()).await.unwrap();
        let mut jobs = Vec::new();
        for (video, confirmed) in [("abcdefghijk", false), ("lmnopqrstuv", true)] {
            let mut item =
                Job::new(Platform::YouTube, "youtube", video, "title", Local::now()).unwrap();
            item.cover = true;
            item.prepared(true);
            item.confirmed = confirmed;
            jobs.push(item);
        }
        queue.insert(jobs).await.unwrap();
        settings.revision = 1;
        settings.automatic = false;
        assert!(queue.save_settings(settings).await.unwrap());
        let (_, jobs, _) = queue.snapshot(false).await.unwrap();
        assert_eq!(jobs[0].phase, Phase::Review);
        assert_eq!(jobs[1].phase, Phase::Queued);
        drop(queue);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn twitch_always_uses_bilibili_frame_selection_after_confirmation() {
        let mut job = Job::new(Platform::Twitch, "test", "123", "recording", Local::now()).unwrap();
        let settings = Settings {
            enabled: true,
            automatic: true,
            twitch: "test".into(),
            ..Default::default()
        };
        job.cover = true;
        job.prepared(settings.automatic);
        assert_eq!(job.phase, Phase::Review);
        assert!(!job.has_source_cover());
        assert!(!job.can_submit(&settings));
        job.confirmed = true;
        assert!(job.can_submit(&settings));
        assert_eq!(job.submission("stale.jpg", vec![])["cover"], "");
    }

    #[test]
    fn sg_templates_and_independent_retries() {
        let date = Local::now();
        for (platform, id, source) in [
            (
                Platform::YouTube,
                "abcdefghijk",
                "https://www.youtube.com/@-kamitochannel-2486",
            ),
            (Platform::Twitch, "123", "https://www.twitch.tv/kamito_jp"),
        ] {
            let mut job = Job::new(platform, "test", id, &"🎮".repeat(81), date).unwrap();
            for delay in [120, 300, 600, 900, 900] {
                job.wait(1, "waiting");
                assert_eq!(job.next_check_at, 1 + delay);
            }
            job.cover = platform == Platform::YouTube;
            job.prepared(true);
            let cover = if job.cover { "cover.jpg" } else { "" };
            assert_eq!(
                job.phase,
                if job.cover {
                    Phase::Queued
                } else {
                    Phase::Review
                }
            );
            let data = job.submission(cover, vec![json!({"title":"P1"})]);
            assert_eq!(data["cover"], cover);
            assert_eq!(data["tid"], 65);
            assert_eq!(data["copyright"], 2);
            assert_eq!(data["dynamic"], "");
            assert_eq!(data["tag"], "Kamito");
            assert_eq!(data["desc_format_id"], 0);
            assert_eq!(data["source"], source);
            assert!(job.desc.contains("直播日期"));
            assert_eq!(job.title.chars().count(), 80);
            assert!(job
                .title
                .starts_with(&format!("【{}】", date.format("%m.%d"))));
        }
    }

    #[tokio::test]
    async fn queue_survives_duplicates_conflicts_and_interrupted_submission() {
        let dir =
            std::env::temp_dir().join(format!("bilistream-upload-queue-{}", std::process::id()));
        let queue = Queue::open(&dir, false).unwrap();
        let settings = queue.settings().await.unwrap();
        assert!(!settings.enabled && !settings.automatic);
        assert!(queue.save_settings(settings.clone()).await.unwrap());
        assert!(!queue.save_settings(settings).await.unwrap());
        let mut job = Job::new(
            Platform::Twitch,
            "channel",
            "123",
            "recording",
            Local::now(),
        )
        .unwrap();
        assert_eq!(
            queue.insert(vec![job.clone(), job.clone()]).await.unwrap(),
            1
        );
        let mut stale = job.clone();
        job.phase = Phase::Uploading;
        job.parts = vec![
            Part {
                size: Some(40),
                sent: 40,
            },
            Part {
                size: Some(60),
                sent: 6,
            },
        ];
        job.current = 2;
        queue.save(&mut job).await.unwrap();
        assert!(queue.save(&mut stale).await.is_err());
        assert_eq!(queue.insert(vec![stale]).await.unwrap(), 0);
        drop(queue);
        let queue = Queue::open(&dir, false).unwrap();
        let mut saved = queue.get(job.key.clone()).await.unwrap().unwrap();
        assert_eq!(saved.phase, Phase::Failed);
        assert_eq!(saved.current, 2);
        assert_eq!(saved.parts[1].sent, 6);
        saved.phase = Phase::Submitting;
        queue.save(&mut saved).await.unwrap();
        drop(queue);
        let queue = Queue::open(&dir, false).unwrap();
        assert_eq!(
            queue.get(job.key).await.unwrap().unwrap().phase,
            Phase::Uncertain
        );
        drop(queue);
        fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    #[ignore = "local ffmpeg and ffprobe required"]
    async fn split_all_parts_and_keep_order() {
        let dir =
            std::env::temp_dir().join(format!("bilistream-upload-video-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let result = std::process::Command::new("ffmpeg")
            .current_dir(&dir)
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=blue:s=128x72:r=10:d=5",
                "-c:v",
                "mpeg4",
                "-g",
                "10",
                "-y",
                "source.mp4",
            ])
            .status()
            .unwrap();
        assert!(result.success());
        let single = media::split(&dir, "source.mp4", 10).await.unwrap();
        assert_eq!(single.len(), 1);
        let parts = media::split(&dir, "source.mp4", 2).await.unwrap();
        assert!(parts.len() >= 3);
        assert!(parts.iter().all(|p| p.size.unwrap() > 0 && p.sent == 0));
        fs::remove_dir_all(dir).unwrap();
    }
}
