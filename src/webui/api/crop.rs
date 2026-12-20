use super::*;

// Capture frame from stream for crop selection
#[derive(Deserialize)]
pub struct CaptureFrameRequest {
    pub platform: String, // "youtube" or "twitch"
}

/// yt-dlp command that resolves a YouTube live URL for the crop still.
/// Cookies stay out of this command: `youtube_cookies::run` attaches the
/// managed jar or the configured browser after this returns.
const CAPTURE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(55);
const EXTRACTOR_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);
static CAPTURE_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

pub async fn capture_frame(
    axum::extract::Path(platform): axum::extract::Path<String>,
    axum::extract::Query(params): axum::extract::Query<std::collections::HashMap<String, String>>,
) -> Json<ApiResponse<()>> {
    let Ok(permit) = CAPTURE_SLOT.try_acquire() else {
        return capture_error("正在截取画面，请稍后重试".into());
    };
    let deadline = tokio::time::Instant::now() + CAPTURE_TIMEOUT;
    let (mut sender, receiver) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        // The operation owns admission through child reap, including when the
        // HTTP caller disappears. Nothing waits while retaining another capture.
        let _permit = permit;
        let result = capture_frame_owned(&platform, &params, deadline, &mut sender).await;
        let _ = sender.send(result);
    });
    match receiver.await {
        Ok(Ok(image_data)) => Json(ApiResponse {
            success: true,
            data: Some(()),
            message: Some(format!(
                "data:image/jpeg;base64,{}",
                base64::Engine::encode(&base64::engine::general_purpose::STANDARD, image_data)
            )),
        }),
        Ok(Err(error)) => capture_error(error),
        Err(_) => capture_error("截取画面任务已停止".into()),
    }
}

fn capture_error(message: String) -> Json<ApiResponse<()>> {
    Json(ApiResponse {
        success: false,
        data: None,
        message: Some(message),
    })
}

async fn capture_frame_owned(
    platform: &str,
    params: &std::collections::HashMap<String, String>,
    deadline: tokio::time::Instant,
    sender: &mut tokio::sync::oneshot::Sender<Result<Vec<u8>, String>>,
) -> Result<Vec<u8>, String> {
    use crate::plugins::subprocess::{
        command_output_cancellable, configure_no_window, executable_command,
    };
    let cfg = std::sync::Arc::new(
        load_config()
            .await
            .map_err(|e| format!("配置读取失败：{e}"))?,
    );
    let extractor_deadline = deadline.min(tokio::time::Instant::now() + EXTRACTOR_TIMEOUT);
    let (m3u8_url, proxy) = match platform {
        "youtube" => {
            let channel_id = params
                .get("channel_id")
                .map(String::as_str)
                .unwrap_or(&cfg.youtube.channel_id);
            let video_id = params.get("video_id").map(String::as_str).or_else(|| {
                (channel_id == cfg.youtube.channel_id)
                    .then_some(cfg.youtube.video_id.as_deref())
                    .flatten()
            });
            let target = crate::plugins::youtube::YoutubeTarget::new(channel_id, video_id)?;
            let client = crate::plugins::Youtube::new(target, std::sync::Arc::clone(&cfg));
            let target = tokio::select! {
                _ = sender.closed() => return Err("画面请求已取消".into()),
                result = tokio::time::timeout_at(extractor_deadline, client.playback_target()) => result.map_err(|_| "视频选择超时")??,
            };
            let cmd = crate::plugins::youtube::playback_command(
                &executable_command("yt-dlp.exe", "yt-dlp"),
                &target,
                &cfg.youtube,
            );
            let output = crate::plugins::youtube_cookies::run_cancellable(
                cmd,
                cfg.youtube.cookies_from_browser.clone(),
                extractor_deadline,
                sender.closed(),
            )
            .await
            .map_err(|e| {
                format!(
                    "yt-dlp 取流失败：{}",
                    crate::logging::safe_diagnostic(&e.to_string())
                )
            })?;
            let status = crate::plugins::youtube::playback_status(
                &output.stdout,
                &output.stderr,
                output.status.success(),
                &target,
            )?;
            let url = status
                .m3u8_url
                .filter(|_| status.is_live)
                .ok_or("所选视频未在直播")?;
            (url, cfg.youtube.proxy.clone())
        }
        "twitch" => {
            let proxy_region = &cfg.twitch.proxy_region;
            let proxy_url = match proxy_region.as_str() {
                "na" => "--twitch-proxy-playlist=https://lb-na.cdn-perfprod.com",
                "eu" => "--twitch-proxy-playlist=https://lb-eu.cdn-perfprod.com",
                "eu2" => "--twitch-proxy-playlist=https://lb-eu2.cdn-perfprod.com",
                "eu3" => "--twitch-proxy-playlist=https://lb-eu3.cdn-perfprod.com",
                "eu4" => "--twitch-proxy-playlist=https://lb-eu4.cdn-perfprod.com",
                "eu5" => "--twitch-proxy-playlist=https://lb-eu5.cdn-perfprod.com",
                "as" => "--twitch-proxy-playlist=https://lb-as.cdn-perfprod.com",
                "sa" => "--twitch-proxy-playlist=https://lb-sa.cdn-perfprod.com",
                "eul" => "--twitch-proxy-playlist=https://eu.luminous.dev",
                "eu2l" => "--twitch-proxy-playlist=https://eu2.luminous.dev",
                "asl" => "--twitch-proxy-playlist=https://as.luminous.dev",
                "" => "",
                _ => "asl", // Default to asl if invalid
            };
            let channel_id = params
                .get("channel_id")
                .filter(|id| !id.is_empty())
                .map(String::as_str)
                .unwrap_or(&cfg.twitch.channel_id);
            let mut cmd =
                std::process::Command::new(executable_command("streamlink.exe", "streamlink"));
            configure_no_window(&mut cmd);
            if !proxy_url.is_empty() {
                cmd.arg(proxy_url);
            }
            cmd.arg("--stream-url")
                .arg(format!("https://twitch.tv/{channel_id}"))
                .arg(&cfg.twitch.quality);
            if let Some(proxy) = &cfg.twitch.proxy {
                cmd.arg("--http-proxy").arg(proxy);
            }
            let output = command_output_cancellable(
                cmd,
                extractor_deadline,
                "streamlink",
                sender.closed(),
                None,
            )
            .await
            .map_err(|e| {
                format!(
                    "Twitch 取流失败：{}",
                    crate::logging::safe_diagnostic(&e.to_string())
                )
            })?;
            if !output.status.success() {
                return Err(
                    "未取到 Twitch 直播流地址，请确认已安装 streamlink 与 streamlink-ttvlol 插件"
                        .into(),
                );
            }
            let url = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if url.is_empty() {
                return Err("未取到 Twitch 直播流地址，请确认正在直播".into());
            }
            (url, cfg.twitch.proxy.clone())
        }
        "niconico" => return Err("Niconico 无法从 HLS 抓帧，请手动上传一张静帧图片进行裁剪".into()),
        _ => return Err("不支持的平台".into()),
    };
    let command = crop_ffmpeg_command(
        &executable_command("ffmpeg.exe", "ffmpeg"),
        &m3u8_url,
        proxy.as_deref(),
    );
    capture_image(command, deadline, sender.closed()).await
}

fn crop_ffmpeg_command(executable: &str, url: &str, proxy: Option<&str>) -> std::process::Command {
    let mut cmd = std::process::Command::new(executable);
    crate::plugins::subprocess::configure_no_window(&mut cmd);
    cmd.args(["-nostdin", "-live_start_index", "-1"]);
    if let Some(proxy) = proxy {
        cmd.arg("-http_proxy").arg(proxy);
    }
    // Preserve source dimensions. The existing supervisor bounds this JPEG
    // stdout at 8 MiB; no shared filename or unbounded image read is involved.
    cmd.arg("-i").arg(url).args([
        "-vframes",
        "1",
        "-f",
        "image2pipe",
        "-vcodec",
        "mjpeg",
        "pipe:1",
    ]);
    cmd
}

async fn capture_image(
    command: std::process::Command,
    deadline: tokio::time::Instant,
    cancelled: impl std::future::Future<Output = ()>,
) -> Result<Vec<u8>, String> {
    let output = crate::plugins::subprocess::command_output_cancellable(
        command, deadline, "ffmpeg", cancelled, None,
    )
    .await
    .map_err(|e| {
        format!(
            "ffmpeg 执行失败：{}",
            crate::logging::safe_diagnostic(&e.to_string())
        )
    })?;
    if !output.status.success() {
        return Err(format!(
            "ffmpeg 取帧失败：{}",
            crate::logging::safe_diagnostic(&String::from_utf8_lossy(&output.stderr))
        ));
    }
    if output.stdout.is_empty() {
        return Err("未截取到画面，请稍后重试".into());
    }
    Ok(output.stdout)
}

// Update crop configuration
#[derive(Deserialize)]
pub struct UpdateCropRequest {
    pub platform: String, // "youtube" or "twitch"
    pub enabled: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub x: Option<u32>,
    pub y: Option<u32>,
    #[serde(default)]
    pub channel_id: Option<String>,
    #[serde(default)]
    pub episode_id: Option<String>,
}

pub async fn update_crop(
    Json(payload): Json<UpdateCropRequest>,
) -> Result<ApiResponse<()>, StatusCode> {
    let mut cfg = load_config()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let crop_config = match crop_config_from_update(&payload) {
        Ok(crop_config) => crop_config,
        Err(message) => {
            return Ok(ApiResponse {
                success: false,
                data: None,
                message: Some(message),
            });
        }
    };

    match payload.platform.as_str() {
        "youtube" => {
            cfg.youtube.crop = crop_config;
        }
        "twitch" => {
            cfg.twitch.crop = crop_config;
        }
        "niconico" => {
            cfg.niconico.crop = crop_config;
        }
        _ => {
            return Ok(ApiResponse {
                success: false,
                data: None,
                message: Some("不支持的平台".to_string()),
            });
        }
    }

    crate::config::save_config(&mut cfg)
        .await
        .map_err(config_save_status)?;

    set_config_updated();

    Ok(ApiResponse {
        success: true,
        data: None,
        message: Some("裁剪配置已更新".to_string()),
    })
}

pub(crate) fn crop_config_from_update(
    payload: &UpdateCropRequest,
) -> Result<Option<crate::config::CropConfig>, String> {
    if !payload.enabled {
        return Ok(None);
    }

    let (Some(width), Some(height), Some(x), Some(y)) =
        (payload.width, payload.height, payload.x, payload.y)
    else {
        return Err("启用裁剪时需要填写宽高与坐标".to_string());
    };

    if width == 0 || height == 0 {
        return Err("裁剪宽高需大于 0".to_string());
    }

    Ok(Some(crate::config::CropConfig {
        width,
        height,
        x,
        y,
        channel_id: optional_id(payload.channel_id.as_deref()),
        episode_id: optional_id(payload.episode_id.as_deref()),
    }))
}

fn optional_id(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

// Get current crop configuration
pub async fn get_crop(
    platform: String,
) -> Result<Json<ApiResponse<Option<crate::config::CropConfig>>>, StatusCode> {
    let cfg = load_config()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let crop = match platform.as_str() {
        "youtube" => cfg.youtube.crop,
        "twitch" => cfg.twitch.crop,
        "niconico" => cfg.niconico.crop,
        _ => {
            return Ok(Json(ApiResponse {
                success: false,
                data: None,
                message: Some("不支持的平台".to_string()),
            }));
        }
    };

    Ok(Json(ApiResponse {
        success: true,
        data: Some(crop),
        message: None,
    }))
}

#[derive(Deserialize)]
pub struct UpdateFfmpegCacheRequest {
    pub platform: String,
    pub enabled: bool,
    pub latency_secs: Option<u64>,
}

pub async fn update_ffmpeg_cache(
    Json(payload): Json<UpdateFfmpegCacheRequest>,
) -> Result<ApiResponse<()>, StatusCode> {
    let mut cfg = load_config()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let cache = match payload.platform.as_str() {
        "youtube" => &mut cfg.youtube.ffmpeg_cache,
        "twitch" => &mut cfg.twitch.ffmpeg_cache,
        "niconico" => &mut cfg.niconico.ffmpeg_cache,
        _ => {
            return Ok(ApiResponse {
                success: false,
                data: None,
                message: Some("不支持的平台".to_string()),
            });
        }
    };

    cache.enabled = payload.enabled;
    if let Some(latency_secs) = payload.latency_secs {
        cache.latency_secs = latency_secs.clamp(1, 60);
    }

    crate::config::save_config(&mut cfg)
        .await
        .map_err(config_save_status)?;

    set_config_updated();
    refresh_status_cache_config_from(&cfg);

    Ok(ApiResponse {
        success: true,
        data: None,
        message: Some("HLS 缓存配置已更新".to_string()),
    })
}

pub async fn get_ffmpeg_cache(
    platform: String,
) -> Result<Json<ApiResponse<crate::config::FfmpegCache>>, StatusCode> {
    let cfg = load_config()
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let cache = match platform.as_str() {
        "youtube" => cfg.youtube.ffmpeg_cache,
        "twitch" => cfg.twitch.ffmpeg_cache,
        "niconico" => cfg.niconico.ffmpeg_cache,
        _ => {
            return Ok(Json(ApiResponse {
                success: false,
                data: None,
                message: Some("不支持的平台".to_string()),
            }));
        }
    };

    Ok(Json(ApiResponse {
        success: true,
        data: Some(cache),
        message: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(command: &std::process::Command) -> Vec<String> {
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn crop_ytdlp_passes_the_configured_deno_runtime() {
        let mut cfg = crate::test_support::config("crop", 0);
        cfg.youtube.proxy = Some("http://127.0.0.1:9".into());
        cfg.youtube.deno_path = Some("/usr/bin/deno".into());
        let target =
            crate::plugins::youtube::YoutubeTarget::new("UCtest", Some("SM4HBbF7kBY")).unwrap();
        let command = crate::plugins::youtube::playback_command("yt-dlp", &target, &cfg.youtube);
        let args = args(&command);
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--js-runtimes", "deno:/usr/bin/deno"]));
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--proxy", "http://127.0.0.1:9"]));
        assert!(args.windows(2).any(|pair| {
            pair == [
                "--extractor-args",
                "youtube:formats=duplicate;player-client=default,web_embedded",
            ]
        }));
        assert!(args.ends_with(&[
            "-g".into(),
            "https://www.youtube.com/watch?v=SM4HBbF7kBY".into()
        ]));
        assert!(!args.iter().any(|arg| arg.starts_with("--cookies")));
    }

    #[test]
    fn crop_ytdlp_uses_discovered_deno_and_never_an_unconfigured_proxy() {
        let mut cfg = crate::test_support::config("crop", 0);
        cfg.youtube.quality = "720p".into();
        let target = crate::plugins::youtube::YoutubeTarget::new("UCtest", None).unwrap();
        let command = crate::plugins::youtube::playback_command("yt-dlp", &target, &cfg.youtube);
        let mut args = args(&command);
        assert!(!args.iter().any(|arg| arg == "--proxy"));
        if let Some(index) = args.iter().position(|arg| arg == "--js-runtimes") {
            let runtime = args.get(index + 1).expect("Deno runtime value");
            let path = runtime.strip_prefix("deno:").expect("Deno runtime prefix");
            assert!(std::path::Path::new(path).is_file(), "{path}");
            args.drain(index..=index + 1);
        }
        assert_eq!(
            args,
            [
                "--extractor-args",
                "youtube:formats=duplicate;player-client=default,web_embedded",
                "--quiet",
                "--verbose",
                "--no-colors",
                "--no-playlist",
                "-f",
                "720p",
                "--print",
                "%(.{id,title,channel_id,live_status})j",
                "-g",
                "https://www.youtube.com/channel/UCtest/live"
            ]
        );
    }

    #[test]
    fn capture_uses_a_bounded_pipe_without_resizing_or_shared_output() {
        let command = crop_ffmpeg_command(
            "ffmpeg",
            "https://example.invalid/live.m3u8",
            Some("http://127.0.0.1:9"),
        );
        assert_eq!(
            args(&command),
            [
                "-nostdin",
                "-live_start_index",
                "-1",
                "-http_proxy",
                "http://127.0.0.1:9",
                "-i",
                "https://example.invalid/live.m3u8",
                "-vframes",
                "1",
                "-f",
                "image2pipe",
                "-vcodec",
                "mjpeg",
                "pipe:1"
            ]
        );
    }

    #[tokio::test]
    async fn concurrent_capture_is_refused_before_configuration_or_process_work() {
        let _permit = CAPTURE_SLOT.acquire().await.unwrap();
        let response = capture_frame(
            axum::extract::Path("youtube".into()),
            axum::extract::Query(std::collections::HashMap::new()),
        )
        .await;
        assert!(!response.0.success);
        assert_eq!(
            response.0.message.as_deref(),
            Some("正在截取画面，请稍后重试")
        );
    }

    #[tokio::test]
    async fn capture_execution_enforces_deadline_and_output_cap() {
        for (mode, limit) in [
            ("sleep", std::time::Duration::from_millis(100)),
            ("oversize", std::time::Duration::from_secs(5)),
        ] {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command.args([
                "--exact",
                "plugins::subprocess::process_tests::subprocess_fixture",
                "--ignored",
                "--nocapture",
            ]);
            command.env("BILISTREAM_PROCESS_TEST", mode);
            let result = capture_image(
                command,
                tokio::time::Instant::now() + limit,
                std::future::pending(),
            )
            .await;
            assert!(result.is_err(), "{mode} capture must not return an image");
        }
    }
}
