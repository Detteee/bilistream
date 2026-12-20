use super::{
    model::{Job, Part, Platform},
    queue::Queue,
};
use crate::plugins::{subprocess, youtube};
use crate::Config;
use serde_json::Value;
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use tokio::fs;

const MAX_SECONDS: u64 = 35998;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(24 * 3600);
const YT_WAIT: &str = "YouTube 回放尚未就绪";
const YT_PROCESSING: &str = "YouTube 正在处理直播回放";
const YT_HTTP_403: &str = "YouTube 请求被拒绝（HTTP 403），将自动重试";
const YT_BOT_CHECK: &str = "YouTube 要求登录或验证访问，将自动重试";
const YT_NETWORK: &str = "YouTube 网络请求失败，将自动重试";
const YT_NO_FORMATS: &str = "YouTube 暂无可下载格式，将自动重试";
const YT_RETRY: &str = "YouTube 回放检查失败，将自动重试";
const UNKNOWN_METADATA_DOWNLOAD_AFTER: u8 = 3;
const TW_WAIT: &str = "Twitch 仅提供低质量录像，等待重下";
const MEDIA_EXTENSIONS: &[&str] = &["mp4", "webm", "mkv", "flv", "mov", "ts"];

fn tool(name: &str) -> Command {
    let mut cmd = Command::new(subprocess::executable_command(&format!("{name}.exe"), name));
    subprocess::configure_no_window(&mut cmd);
    cmd
}

fn extractor(job: &Job, config: &Config, family: crate::config::YoutubeIpFamily) -> Command {
    let mut cmd = tool("yt-dlp");
    cmd.args([
        "--ignore-config",
        "--no-playlist",
        "--quiet",
        "--progress",
        "--newline",
        "--progress-delta",
        "5",
        "--progress-template",
        "download:BILISTREAM_PROGRESS %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s",
    ]);
    match job.platform {
        Platform::YouTube => {
            youtube::add_youtube_uploader_extractor_args(&mut cmd);
            youtube::add_ip_family_arg(&mut cmd, family);
            youtube::apply_deno_js_runtime(&mut cmd, &config.youtube.deno_path);
            cmd.args(["-f", "bv*+ba/b"]);
            if let Some(proxy) = &config.youtube.proxy {
                cmd.arg("--proxy").arg(proxy);
            }
            cmd.arg(format!("https://www.youtube.com/watch?v={}", job.video));
        }
        Platform::Twitch => {
            cmd.arg("--no-live-from-start");
            if let Some(proxy) = &config.twitch.proxy {
                cmd.arg("--proxy").arg(proxy);
            }
            cmd.arg(format!("https://www.twitch.tv/videos/{}", job.video));
        }
    }
    cmd
}

pub(super) async fn youtube_ready(job: &mut Job, config: &Config) -> Result<(), &'static str> {
    let output = youtube::run_with_ip_fallback_read_only(
        config.youtube.ip_family,
        config.youtube.cookies_from_browser.clone(),
        Duration::from_secs(45),
        |family| {
            let mut cmd = extractor(job, config, family);
            cmd.args([
                "--skip-download",
                "--print",
                "%(.{id,title,channel_id,live_status,release_timestamp,timestamp})j",
            ]);
            cmd
        },
    )
    .await
    .map_err(|_| "yt-dlp 回放检查失败")?;
    if !output.status.success() {
        tracing::warn!(
            diagnostic = %String::from_utf8_lossy(&output.stderr),
            "SG YouTube 回放元数据检查失败"
        );
        return Err(youtube_failure_reason(&output.stderr));
    }
    let info: Value =
        serde_json::from_slice(&output.stdout).map_err(|_| "无法解析 YouTube 回放信息")?;
    if info["id"] != job.video || info["channel_id"] != job.channel {
        return Err("YouTube 频道或录像 ID 不匹配");
    }
    match info["live_status"].as_str() {
        Some("was_live" | "not_live") => {}
        Some("post_live") => return Err(YT_PROCESSING),
        Some("is_live" | "is_upcoming") => return Err(YT_WAIT),
        _ => return Err(YT_RETRY),
    }
    if job.from_event {
        let date = super::discovery::event_date(job)
            .await
            .or_else(|| {
                ["release_timestamp", "timestamp"].iter().find_map(|field| {
                    chrono::DateTime::from_timestamp(info[*field].as_i64()?, 0)
                        .map(|d| d.with_timezone(&chrono::Local))
                })
            })
            .unwrap_or_else(chrono::Local::now);
        let title = info["title"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .ok_or("缺少 YouTube 录像标题")?;
        let metadata =
            Job::new(job.platform, &job.channel, &job.video, title, date).ok_or("录像 ID 无效")?;
        job.title = metadata.title;
        job.desc = metadata.desc;
        job.from_event = false;
    }
    Ok(())
}

pub(super) fn retry_later(reason: &str) -> bool {
    matches!(
        reason,
        YT_WAIT
            | YT_PROCESSING
            | YT_HTTP_403
            | YT_BOT_CHECK
            | YT_NETWORK
            | YT_NO_FORMATS
            | YT_RETRY
            | TW_WAIT
    )
}

/// Unclassified metadata failures can hide a playable replay. After several
/// identical preflight failures, let the actual download test the source.
pub(super) fn should_try_download_after_metadata_failure(attempts: u8, reason: &str) -> bool {
    attempts >= UNKNOWN_METADATA_DOWNLOAD_AFTER && reason == YT_RETRY
}

fn youtube_failure_reason(stderr: &[u8]) -> &'static str {
    let diagnostic = String::from_utf8_lossy(stderr);
    if diagnostic.contains("This live event has ended")
        || diagnostic.contains("This live event will begin")
    {
        return YT_WAIT;
    }
    if diagnostic.contains("http_403") {
        return YT_HTTP_403;
    }
    if diagnostic.contains("signin_or_bot_check") {
        return YT_BOT_CHECK;
    }
    if diagnostic.contains("network_error")
        || diagnostic.contains("http_429")
        || diagnostic.contains("http_5xx")
    {
        return YT_NETWORK;
    }
    if diagnostic.contains("no_playable_formats") {
        return YT_NO_FORMATS;
    }
    YT_RETRY
}

fn media_extension(stdout: &[u8]) -> Option<&str> {
    std::str::from_utf8(stdout)
        .ok()?
        .lines()
        .map(str::trim)
        .rfind(|extension| MEDIA_EXTENSIONS.contains(extension))
}

pub(super) async fn prepare(
    job: &mut Job,
    config: &Config,
    dir: &Path,
    preview: bool,
    queue: &Queue,
) -> Result<(), &'static str> {
    crate::storage::paths::private_dir(dir).map_err(|_| "无法创建录像目录")?;
    let timeout = if preview {
        Duration::from_secs(180)
    } else {
        DOWNLOAD_TIMEOUT
    };
    let output = match job.platform {
        Platform::YouTube => {
            let (progress_tx, mut progress_rx) = tokio::sync::mpsc::channel(1);
            let command_job = job.clone();
            let mut operation = Box::pin(youtube::run_with_ip_fallback_and_progress(
                config.youtube.ip_family,
                config.youtube.cookies_from_browser.clone(),
                timeout,
                |family| download_command(&command_job, config, dir, preview, family),
                progress_tx,
            ));
            drive_download_progress(&mut operation, &mut progress_rx, job, queue).await
        }
        Platform::Twitch => {
            let mut cmd = download_command(
                job,
                config,
                dir,
                preview,
                crate::config::YoutubeIpFamily::Default,
            );
            cmd.arg("--no-write-thumbnail");
            let (progress_tx, mut progress_rx) = tokio::sync::mpsc::channel(1);
            let mut operation = Box::pin(subprocess::command_output_with_timeout_and_progress(
                cmd,
                timeout,
                "yt-dlp",
                progress_tx,
            ));
            drive_download_progress(&mut operation, &mut progress_rx, job, queue).await
        }
    }
    .map_err(|_| "yt-dlp 下载超时或启动失败")?;
    if !output.status.success() {
        if job.platform == Platform::YouTube {
            tracing::warn!(
                diagnostic = %String::from_utf8_lossy(&output.stderr),
                "SG YouTube 回放下载失败"
            );
            return Err(youtube_failure_reason(&output.stderr));
        }
        return Err("yt-dlp 下载失败，请检查来源和下载权限");
    }
    let ext = media_extension(&output.stdout).ok_or("录像格式不支持")?;
    if job.platform == Platform::Twitch && ext == "ts" {
        fs::rename(dir.join("source.ts"), dir.join("low-quality.ts"))
            .await
            .map_err(|_| "无法隔离低质量录像")?;
        return Err(TW_WAIT);
    }
    if job.platform == Platform::YouTube {
        let size = fs::metadata(dir.join("source.jpg"))
            .await
            .map_err(|_| "YouTube 缩略图下载失败")?
            .len();
        if !(1..=8 * 1024 * 1024).contains(&size) {
            return Err("YouTube 封面大小异常");
        }
    }
    job.cover = job.platform == Platform::YouTube;
    job.parts = split(dir, &format!("source.{ext}"), MAX_SECONDS).await?;
    job.clear_download_progress();
    if job.platform == Platform::Twitch {
        job.desc = Job::description(chrono::Local::now().date_naive());
    }
    Ok(())
}

async fn drive_download_progress<F>(
    operation: &mut std::pin::Pin<Box<F>>,
    progress: &mut tokio::sync::mpsc::Receiver<subprocess::ProcessProgress>,
    job: &mut Job,
    queue: &Queue,
) -> std::io::Result<std::process::Output>
where
    F: std::future::Future<Output = std::io::Result<std::process::Output>>,
{
    let mut last_saved = None;
    let mut progress_open = true;
    loop {
        tokio::select! {
            output = operation.as_mut() => return output,
            update = progress.recv(), if progress_open => {
                let Some(update) = update else {
                    progress_open = false;
                    continue;
                };
                let total = update.total_bytes.filter(|bytes| *bytes > 0);
                let changed_total = total != job.download_total_bytes;
                let due = last_saved.is_none_or(|at: tokio::time::Instant| at.elapsed() >= Duration::from_secs(5));
                if changed_total || due {
                    job.downloaded_bytes = update.downloaded_bytes;
                    job.download_total_bytes = total;
                    if queue.save(job).await.is_ok() {
                        last_saved = Some(tokio::time::Instant::now());
                    }
                } else {
                    // Keep the latest sample in memory even when durable writes
                    // are throttled; the final job save records the terminal state.
                    job.downloaded_bytes = update.downloaded_bytes;
                    job.download_total_bytes = total;
                }
            }
        }
    }
}

fn download_command(
    job: &Job,
    config: &Config,
    dir: &Path,
    preview: bool,
    family: crate::config::YoutubeIpFamily,
) -> Command {
    let mut cmd = extractor(job, config, family);
    if preview {
        cmd.args(["--download-sections", "*0-30", "--socket-timeout", "20"]);
    }
    cmd.current_dir(dir).args([
        "-o",
        "source.%(ext)s",
        "--print",
        "after_move:%(ext)s",
        "--no-simulate",
    ]);
    if job.platform == Platform::YouTube {
        cmd.args(["--write-thumbnail", "--convert-thumbnails", "jpg"]);
    }
    cmd
}

async fn duration(path: &Path) -> Result<f64, &'static str> {
    let mut probe = tool("ffprobe");
    probe
        .args([
            "-v",
            "error",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
        ])
        .arg(path);
    let error = "ffprobe 无法读取录像时长";
    let result = subprocess::command_output_with_timeout(probe, Duration::from_secs(45), "ffprobe")
        .await
        .map_err(|_| error)?;
    if !result.status.success() {
        return Err(error);
    }
    String::from_utf8_lossy(&result.stdout)
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|s| s.is_finite() && *s > 0.)
        .ok_or(error)
}

pub(super) async fn split(dir: &Path, input: &str, limit: u64) -> Result<Vec<Part>, &'static str> {
    let seconds = duration(&dir.join(input)).await?;
    let mut cmd = tool("ffmpeg");
    cmd.current_dir(dir).args([
        "-nostdin", "-v", "error", "-y", "-i", input, "-map", "0:v:0", "-map", "0:a:0?", "-c",
        "copy",
    ]);
    if seconds > limit as f64 {
        // Leave one GOP of headroom: the segment muxer cuts on the next keyframe.
        let target =
            (seconds / (seconds / limit as f64).ceil()).min(limit.saturating_sub(15).max(1) as f64);
        cmd.args([
            "-f",
            "segment",
            "-segment_time",
            &target.to_string(),
            "-reset_timestamps",
            "1",
            "-segment_start_number",
            "1",
            "-segment_list",
            "parts.txt",
            "-segment_list_type",
            "flat",
            "part-%d.mp4",
        ]);
    } else {
        cmd.arg("part-1.mp4");
    }
    let result = subprocess::command_output_with_timeout(cmd, DOWNLOAD_TIMEOUT, "ffmpeg")
        .await
        .map_err(|_| "ffmpeg 切段超时或启动失败")?;
    if !result.status.success() {
        return Err("ffmpeg 切段失败，请检查录像或剩余空间");
    }
    let count = if seconds > limit as f64 {
        fs::read_to_string(dir.join("parts.txt"))
            .await
            .map_err(|_| "分 P 列表不可用")?
            .lines()
            .count()
    } else {
        1
    };
    if count == 0 {
        return Err("分 P 列表为空");
    }
    let mut parts = Vec::with_capacity(count);
    for number in 1..=count {
        let path = dir.join(format!("part-{number}.mp4"));
        if duration(&path).await? > limit as f64 {
            return Err("分 P 时长超过上限");
        }
        let size = fs::metadata(path)
            .await
            .map_err(|_| "分 P 文件不可用")?
            .len();
        parts.push(Part {
            size: Some(size),
            sent: 0,
        });
    }
    Ok(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn final_media_extension_ignores_thumbnail_extensions_and_extra_lines() {
        assert_eq!(media_extension(b"jpg\nwebm\n"), Some("webm"));
        assert_eq!(media_extension(b"mp4\r\n"), Some("mp4"));
        assert_eq!(media_extension(b"jpg\n"), None);
        assert_eq!(media_extension(b"unknown\nmp4\n"), Some("mp4"));
        assert_eq!(media_extension(b"ts\n"), Some("ts"));
    }
    use crate::config::YoutubeIpFamily;

    fn youtube_job() -> Job {
        Job::new(
            Platform::YouTube,
            "UCexample",
            "SM4HBbF7kBY",
            "test replay",
            chrono::Local::now(),
        )
        .unwrap()
    }

    #[test]
    fn uploader_youtube_commands_honor_the_selected_ip_family() {
        let mut config = crate::test_support::config("sg", 0);
        let job = youtube_job();
        for (family, expected) in [
            (YoutubeIpFamily::Default, None),
            (YoutubeIpFamily::Ipv4, Some("--force-ipv4")),
            (YoutubeIpFamily::Ipv6, Some("--force-ipv6")),
        ] {
            let command = extractor(&job, &config, family);
            let args: Vec<_> = command
                .get_args()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect();
            assert_eq!(
                args.iter()
                    .find(|arg| arg.starts_with("--force-ip"))
                    .map(String::as_str),
                expected
            );
        }
        config.youtube.ip_family = YoutubeIpFamily::Ipv4;
        let command = extractor(&job, &config, config.youtube.ip_family);
        assert!(command.get_args().any(|arg| arg == "--force-ipv4"));
    }

    #[test]
    fn yt_dlp_downloads_emit_bounded_machine_readable_progress() {
        let config = crate::test_support::config("sg", 0);
        let command = download_command(
            &youtube_job(),
            &config,
            Path::new("/tmp/upload-job"),
            false,
            YoutubeIpFamily::Default,
        );
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|arg| arg == "--progress"));
        assert!(args.iter().any(|arg| arg == "--newline"));
        assert!(!args.iter().any(|arg| arg == "--no-progress"));
        assert_eq!(
            args.windows(2)
                .find(|pair| pair[0] == "--progress-delta")
                .map(|pair| pair[1].as_str()),
            Some("5")
        );
        assert!(args.iter().any(|arg| arg.contains("BILISTREAM_PROGRESS")));
        assert!(args
            .windows(2)
            .any(|pair| { pair[0] == "-f" && pair[1] == "bv*+ba/b" }));
        assert!(args.windows(2).any(|pair| {
            pair[0] == "--extractor-args" && pair[1] == "youtube:player_client=default,web_embedded"
        }));
        assert!(!args.iter().any(|arg| arg == "--no-live-from-start"));
    }

    #[test]
    fn twitch_download_keeps_no_live_from_start() {
        let config = crate::test_support::config("sg", 0);
        let job = Job::new(
            Platform::Twitch,
            "channel",
            "123",
            "recording",
            chrono::Local::now(),
        )
        .unwrap();
        let args: Vec<_> = extractor(&job, &config, crate::config::YoutubeIpFamily::Default)
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(args.iter().any(|arg| arg == "--no-live-from-start"));
    }

    #[test]
    fn yt_dlp_failures_keep_actionable_categories_and_retry_transient_states() {
        for (diagnostic, expected) in [
            ("错误类别:http_403", YT_HTTP_403),
            ("错误类别:signin_or_bot_check", YT_BOT_CHECK),
            ("错误类别:network_error", YT_NETWORK),
            ("错误类别:no_playable_formats", YT_NO_FORMATS),
            ("stream unavailable", YT_RETRY),
            ("This live event has ended", YT_WAIT),
        ] {
            assert_eq!(youtube_failure_reason(diagnostic.as_bytes()), expected);
            assert!(retry_later(expected));
        }
        assert_eq!(
            youtube_failure_reason(b"ERROR: private URL?token=secret"),
            YT_RETRY
        );
    }

    #[test]
    fn repeated_unclassified_metadata_failure_yields_to_real_download() {
        assert!(!should_try_download_after_metadata_failure(2, YT_RETRY));
        assert!(should_try_download_after_metadata_failure(3, YT_RETRY));
        assert!(!should_try_download_after_metadata_failure(
            99,
            YT_BOT_CHECK
        ));
        assert!(!should_try_download_after_metadata_failure(
            99,
            YT_NO_FORMATS
        ));
        assert!(!should_try_download_after_metadata_failure(99, YT_NETWORK));
    }

    #[test]
    fn post_live_is_reported_as_processing_instead_of_generic_not_ready() {
        assert!(retry_later(YT_PROCESSING));
        assert_eq!(YT_PROCESSING, "YouTube 正在处理直播回放");
    }
}
