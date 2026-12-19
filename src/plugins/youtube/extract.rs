use super::{add_youtube_extractor_args, apply_deno_js_runtime};
use super::{
    capture_first_i64, live_event_days_regex, live_event_hours_regex, live_event_minutes_regex,
};
use super::{yt_dlp_says_offline, YoutubeTarget};
use crate::plugins::source_status::SourceStatus;
use serde::Deserialize;
use std::process::Command;

const IDENTITY_TEMPLATE: &str = "%(.{id,title,channel_id,live_status})j";

pub(crate) fn playback_command(
    executable: &str,
    target: &YoutubeTarget,
    settings: &crate::config::Youtube,
) -> Command {
    playback_command_for_family(executable, target, settings, settings.ip_family)
}

pub(crate) fn playback_command_for_family(
    executable: &str,
    target: &YoutubeTarget,
    settings: &crate::config::Youtube,
    family: crate::config::YoutubeIpFamily,
) -> Command {
    let mut command = Command::new(executable);
    crate::plugins::subprocess::configure_no_window(&mut command);
    apply_deno_js_runtime(&mut command, &settings.deno_path);
    if let Some(proxy) = &settings.proxy {
        command.arg("--proxy").arg(proxy);
    }
    add_youtube_extractor_args(&mut command);
    super::add_ip_family_arg(&mut command, family);
    command
        .arg("--quiet")
        .arg("--verbose")
        .arg("--no-colors")
        .arg("--no-playlist")
        .arg("-f")
        .arg(&settings.quality)
        .arg("--print")
        .arg(IDENTITY_TEMPLATE)
        .arg("-g")
        .arg(target.url());
    command
}

#[derive(Deserialize)]
struct VideoIdentity {
    id: String,
    title: String,
    channel_id: String,
    live_status: String,
}

pub(crate) fn playback_status(
    stdout: &[u8],
    stderr: &[u8],
    success: bool,
    target: &YoutubeTarget,
) -> Result<SourceStatus, String> {
    if !success {
        let stderr = String::from_utf8_lossy(stderr);
        if !yt_dlp_says_offline(&stderr) {
            let target_kind = if target.video_id().is_some() {
                "精确视频"
            } else {
                "频道直播页"
            };
            return Err(format!(
                "yt-dlp 取流失败（目标：{target_kind}）：{}",
                crate::logging::safe_diagnostic(&stderr)
            ));
        }
        let upcoming = stderr.contains("will begin")
            || stderr.contains("Premieres in")
            || stderr.contains("Premiere will");
        let delay = capture_first_i64(live_event_minutes_regex(), &stderr)
            .and_then(chrono::Duration::try_minutes)
            .or_else(|| {
                capture_first_i64(live_event_hours_regex(), &stderr)
                    .and_then(chrono::Duration::try_hours)
            })
            .or_else(|| {
                capture_first_i64(live_event_days_regex(), &stderr)
                    .and_then(chrono::Duration::try_days)
            });
        let start_time = delay.and_then(|delay| chrono::Local::now().checked_add_signed(delay));
        if upcoming && start_time.is_none() && target.video_id().is_none() {
            return Err("YouTube 尚未开播，预定场次暂不可确认".into());
        }
        return Ok(SourceStatus {
            start_time,
            video_id: upcoming
                .then(|| target.video_id().map(str::to_string))
                .flatten(),
            ..SourceStatus::OFFLINE
        });
    }
    let stdout = std::str::from_utf8(stdout).map_err(|_| "yt-dlp 返回了无效文本")?;
    let mut identities = stdout
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('{'));
    let identity: VideoIdentity =
        serde_json::from_str(identities.next().ok_or("yt-dlp 未返回视频身份")?)
            .map_err(|_| "yt-dlp 返回的视频身份无效")?;
    if identities.next().is_some() {
        return Err("yt-dlp 返回了多个视频，无法确认唯一场次".into());
    }
    YoutubeTarget::new(target.channel_id(), Some(&identity.id))?;
    target.validate_video(&identity.channel_id, &identity.id)?;
    match identity.live_status.as_str() {
        "is_live" => {}
        "is_upcoming" => {
            return Ok(SourceStatus {
                title: Some(identity.title),
                video_id: Some(identity.id),
                ..SourceStatus::OFFLINE
            })
        }
        "not_live" | "was_live" | "post_live" => return Ok(SourceStatus::OFFLINE),
        _ => return Err("yt-dlp 未能确认视频正在直播".into()),
    }
    let mut locations = stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('{'));
    let locator = locations.next().ok_or("yt-dlp 未返回可播放的直播地址")?;
    if locations.next().is_some() {
        return Err("所选直播返回分离的播放地址，请选择合并音视频的质量".into());
    }
    let parsed = reqwest::Url::parse(locator).map_err(|_| "yt-dlp 返回了无效播放地址")?;
    if parsed.scheme() != "https" || !parsed.path().ends_with(".m3u8") {
        return Err("yt-dlp 未返回合并音视频的 HLS 播放地址".into());
    }
    Ok(SourceStatus {
        is_live: true,
        title: (!identity.title.is_empty()).then_some(identity.title),
        m3u8_url: Some(locator.to_owned()),
        video_id: Some(identity.id),
        ..SourceStatus::OFFLINE
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_urls_come_from_address_lines_not_video_titles() {
        let target = YoutubeTarget::new("UCexample", Some("SM4HBbF7kBY")).unwrap();
        let identity = serde_json::json!({"id":"SM4HBbF7kBY","title":"https://title.invalid/not-a-source.m3u8","channel_id":"UCexample","live_status":"is_live"}).to_string();
        assert!(playback_status(identity.as_bytes(), &[], true, &target).is_err());
        let stdout = format!("{identity}\nhttps://media.invalid/live.m3u8?token=1\n");
        assert_eq!(
            playback_status(stdout.as_bytes(), &[], true, &target)
                .unwrap()
                .m3u8_url
                .as_deref(),
            Some("https://media.invalid/live.m3u8?token=1")
        );
        for locator in [
            "not-a-url",
            "https://media.invalid/recording.mp4",
            "https://media.invalid/live.m3u8\nhttps://media.invalid/audio.mp4",
        ] {
            assert!(playback_status(
                format!("{identity}\n{locator}\n").as_bytes(),
                &[],
                true,
                &target
            )
            .is_err());
        }
    }

    fn output(channel: &str, id: &str, state: &str) -> String {
        format!(
            "{}\nhttps://example.invalid/live.m3u8\n",
            serde_json::json!({
                "id": id, "title": "Selected stream", "channel_id": channel, "live_status": state
            })
        )
    }

    #[test]
    fn playback_command_and_result_are_bound_to_the_selected_video() {
        let target = YoutubeTarget::new("UCexample", Some("SM4HBbF7kBY")).unwrap();
        let cfg = crate::test_support::config("test", 0);
        let command = playback_command("yt-dlp", &target, &cfg.youtube);
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy())
            .collect();
        assert!(args.iter().any(|argument| argument == "--verbose"));
        assert!(args.iter().any(|argument| argument == "--quiet"));
        assert!(args.iter().any(|argument| argument == "--no-colors"));
        assert_eq!(
            args.last().unwrap(),
            "https://www.youtube.com/watch?v=SM4HBbF7kBY"
        );
        assert!(args.iter().any(|arg| arg == IDENTITY_TEMPLATE));
        let source = playback_status(
            output("UCexample", "SM4HBbF7kBY", "is_live").as_bytes(),
            &[],
            true,
            &target,
        )
        .unwrap();
        assert!(source.is_live);
        assert_eq!(source.video_id.as_deref(), Some("SM4HBbF7kBY"));
        assert_eq!(source.title.as_deref(), Some("Selected stream"));
        assert!(playback_status(
            output("UCexample", "4s6dVkahNzM", "is_live").as_bytes(),
            &[],
            true,
            &target
        )
        .is_err());
        assert!(playback_status(
            output("UCother", "SM4HBbF7kBY", "is_live").as_bytes(),
            &[],
            true,
            &target
        )
        .is_err());
    }

    #[test]
    fn playback_command_honors_ip_family_without_forcing_default() {
        let target = YoutubeTarget::new("UCexample", Some("SM4HBbF7kBY")).unwrap();
        let mut settings = crate::test_support::config("test", 0).youtube;
        for (family, expected) in [
            (crate::config::YoutubeIpFamily::Default, None),
            (crate::config::YoutubeIpFamily::Ipv4, Some("--force-ipv4")),
            (crate::config::YoutubeIpFamily::Ipv6, Some("--force-ipv6")),
        ] {
            settings.ip_family = family;
            let command = playback_command("yt-dlp", &target, &settings);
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
    }

    #[test]
    fn archives_errors_and_ambiguous_output_are_not_live_replacements() {
        let target = YoutubeTarget::new("UCexample", Some("SM4HBbF7kBY")).unwrap();
        for state in ["was_live", "post_live", "not_live"] {
            assert!(
                !playback_status(
                    output("UCexample", "SM4HBbF7kBY", state).as_bytes(),
                    &[],
                    true,
                    &target
                )
                .unwrap()
                .is_live
            );
        }
        for state in ["", "unknown"] {
            assert!(playback_status(
                output("UCexample", "SM4HBbF7kBY", state).as_bytes(),
                &[],
                true,
                &target
            )
            .is_err());
        }
        let multiple = output("UCexample", "SM4HBbF7kBY", "is_live")
            + &output("UCexample", "4s6dVkahNzM", "is_live");
        assert!(playback_status(multiple.as_bytes(), &[], true, &target).is_err());
        assert!(playback_status(b"https://example.invalid/live.m3u8", &[], true, &target).is_err());
        assert!(playback_status(&[], b"ERROR: HTTP 503", false, &target).is_err());
        assert!(
            !playback_status(
                &[],
                b"ERROR: [youtube] This live event has ended.",
                false,
                &target
            )
            .unwrap()
            .is_live
        );
    }
}
