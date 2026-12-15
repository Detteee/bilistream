use super::model::{Job, Part, Platform};
use crate::plugins::{subprocess, youtube, youtube_cookies};
use crate::Config;
use serde_json::Value;
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use tokio::fs;

const MAX_SECONDS: u64 = 35998;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(24 * 3600);
const YT_WAIT: &str = "YouTube 回放尚未就绪";
const TW_WAIT: &str = "Twitch 仅提供低质量录像，等待重下";

fn tool(name: &str) -> Command {
    let mut cmd = Command::new(subprocess::executable_command(&format!("{name}.exe"), name));
    subprocess::configure_no_window(&mut cmd);
    cmd
}

fn extractor(job: &Job, config: &Config) -> Command {
    let mut cmd = tool("yt-dlp");
    cmd.args([
        "--ignore-config",
        "--no-playlist",
        "--quiet",
        "--no-progress",
        "--no-live-from-start",
    ]);
    match job.platform {
        Platform::YouTube => {
            youtube::add_youtube_extractor_args(&mut cmd);
            youtube::apply_deno_js_runtime(&mut cmd, &config.youtube.deno_path);
            if let Some(proxy) = &config.youtube.proxy {
                cmd.arg("--proxy").arg(proxy);
            }
            cmd.arg(format!("https://www.youtube.com/watch?v={}", job.video));
        }
        Platform::Twitch => {
            if let Some(proxy) = &config.twitch.proxy {
                cmd.arg("--proxy").arg(proxy);
            }
            cmd.arg(format!("https://www.twitch.tv/videos/{}", job.video));
        }
    }
    cmd
}

pub(super) async fn youtube_ready(job: &mut Job, config: &Config) -> Result<(), &'static str> {
    let mut cmd = extractor(job, config);
    cmd.args([
        "--skip-download",
        "--print",
        "%(.{id,title,channel_id,live_status,release_timestamp,timestamp})j",
    ]);
    let output = youtube_cookies::run(
        cmd,
        config.youtube.cookies_from_browser.clone(),
        Duration::from_secs(45),
    )
    .await
    .map_err(|_| "yt-dlp 回放检查失败")?;
    if !output.status.success() {
        return Err(YT_WAIT);
    }
    let info: Value =
        serde_json::from_slice(&output.stdout).map_err(|_| "无法解析 YouTube 回放信息")?;
    if info["id"] != job.video || info["channel_id"] != job.channel {
        return Err("YouTube 频道或录像 ID 不匹配");
    }
    if !matches!(info["live_status"].as_str(), Some("was_live" | "not_live")) {
        return Err(YT_WAIT);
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
    matches!(reason, YT_WAIT | TW_WAIT)
}

pub(super) async fn prepare(
    job: &mut Job,
    config: &Config,
    dir: &Path,
    preview: bool,
) -> Result<(), &'static str> {
    crate::storage::paths::private_dir(dir).map_err(|_| "无法创建录像目录")?;
    let mut cmd = extractor(job, config);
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
    let timeout = if preview {
        Duration::from_secs(180)
    } else {
        DOWNLOAD_TIMEOUT
    };
    let output = match job.platform {
        Platform::YouTube => {
            cmd.args([
                "-f",
                "bestvideo*+bestaudio/best",
                "--write-thumbnail",
                "--convert-thumbnails",
                "jpg",
            ]);
            youtube_cookies::download(cmd, config.youtube.cookies_from_browser.clone(), timeout)
                .await
        }
        Platform::Twitch => {
            cmd.arg("--no-write-thumbnail");
            subprocess::command_output_with_timeout(cmd, timeout, "yt-dlp").await
        }
    }
    .map_err(|_| "yt-dlp 下载超时或启动失败")?;
    if !output.status.success() {
        if job.platform == Platform::YouTube
            && String::from_utf8_lossy(&output.stderr).contains("This live event has ended")
        {
            return Err(YT_WAIT);
        }
        return Err("yt-dlp 下载失败，请检查来源和下载权限");
    }
    let ext = std::str::from_utf8(&output.stdout)
        .unwrap_or_default()
        .trim();
    if job.platform == Platform::Twitch && ext == "ts" {
        fs::rename(dir.join("source.ts"), dir.join("low-quality.ts"))
            .await
            .map_err(|_| "无法隔离低质量录像")?;
        return Err(TW_WAIT);
    }
    if !matches!(ext, "mp4" | "webm" | "mkv" | "flv" | "mov") {
        return Err("录像格式不支持");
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
    if job.platform == Platform::Twitch {
        job.desc = Job::description(chrono::Local::now().date_naive());
    }
    Ok(())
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
