//! Anonymous, bounded Bilibili VOD metadata. Media ownership stays with the caller.

use std::fmt;
use std::future::Future;
use std::io;
use std::process::Command;

use reqwest::Url;
use serde_json::Value;
use tokio::time::Instant;

use super::subprocess;

mod subtitles;
mod transport;
pub(crate) use subtitles::{fetch_subtitles, SubtitleTrack, Subtitles};

const MAX_METADATA_BYTES: usize = 8 * 1024 * 1024;
const MAX_REDIRECTS: usize = 3;
const MAX_URL_BYTES: usize = 8192;
const REFERER: &str = "https://www.bilibili.com/";
const USER_AGENT: &str = "Mozilla/5.0 bilistream-video/1";

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VideoId {
    bvid: String,
    part: u32,
}

impl VideoId {
    pub(crate) fn bvid(&self) -> &str {
        &self.bvid
    }

    pub(crate) fn part(&self) -> u32 {
        self.part
    }

    pub(crate) fn canonical_url(&self) -> String {
        // Explicit p=1 prevents an anthology from becoming a playlist.
        format!(
            "https://www.bilibili.com/video/{}?p={}",
            self.bvid, self.part
        )
    }
}

#[derive(Clone, Eq, PartialEq)]
pub(crate) enum Target {
    Video(VideoId),
    Short(Url),
}

impl Target {
    pub(crate) fn canonical_key(&self) -> String {
        match self {
            Self::Video(id) => id.canonical_url(),
            Self::Short(url) => url.to_string(),
        }
    }
}

impl fmt::Debug for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Video(id) => f.debug_tuple("Video").field(id).finish(),
            Self::Short(_) => f.write_str("Short([redacted])"),
        }
    }
}

/// Parse a complete candidate, not a sentence. Unrelated query fields are removed.
pub(crate) fn parse_target(input: &str) -> Option<Target> {
    let input = input.trim();
    if valid_bvid(input) {
        return Some(Target::Video(VideoId {
            bvid: input.to_owned(),
            part: 1,
        }));
    }
    let input = if input.starts_with("b23.tv/") || input.starts_with("www.bilibili.com/") {
        format!("https://{input}")
    } else {
        input.to_owned()
    };
    let mut url = checked_https(&input)?;
    let part = part_parameter(&url)?;
    match url.host_str()? {
        "www.bilibili.com" | "bilibili.com" | "m.bilibili.com" => {
            let bvid = url.path().strip_prefix("/video/")?.trim_end_matches('/');
            valid_bvid(bvid).then(|| {
                Target::Video(VideoId {
                    bvid: bvid.to_owned(),
                    part: part.unwrap_or(1),
                })
            })
        }
        "b23.tv" => {
            let key = url.path().strip_prefix('/')?.trim_end_matches('/');
            if key.is_empty() || key.len() > 32 || !key.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return None;
            }
            let path = format!("/{key}");
            url.set_path(&path);
            url.set_query(None);
            if let Some(part) = part {
                url.query_pairs_mut().append_pair("p", &part.to_string());
            }
            Some(Target::Short(url))
        }
        _ => None,
    }
}

fn valid_bvid(value: &str) -> bool {
    value.len() == 12 && value.starts_with("BV") && value.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn part_parameter(url: &Url) -> Option<Option<u32>> {
    let mut part = None;
    for (_, value) in url.query_pairs().filter(|(key, _)| key == "p") {
        if part.is_some() || value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let parsed = value.parse::<u32>().ok().filter(|part| *part > 0)?;
        part = Some(parsed);
    }
    Some(part)
}

fn checked_https(input: &str) -> Option<Url> {
    if input.len() > MAX_URL_BYTES || input.chars().any(char::is_control) || input.contains('\\') {
        return None;
    }
    let mut url = Url::parse(input).ok()?;
    if url.scheme() != "https"
        || url.authority().contains('@')
        || url.port().is_some_and(|port| port != 443)
    {
        return None;
    }
    url.set_fragment(None);
    Some(url)
}

fn host_below(host: &str, domain: &str) -> bool {
    host == domain
        || host
            .strip_suffix(domain)
            .is_some_and(|prefix| prefix.ends_with('.'))
}

/// A direct HTTPS MP4 track, never a manifest. Its URL may contain signed credentials.
pub(crate) struct MediaSource {
    url: Url,
    pub(crate) height: u32,
}

impl MediaSource {
    /// Redirects are disabled; a CDN redirect is an unavailable source, not another GET.
    /// DNS answers are checked at connection time and no extractor headers are forwarded.
    pub(crate) fn request(&self) -> io::Result<reqwest::RequestBuilder> {
        transport::get(self.url.clone())
    }
}

impl fmt::Debug for MediaSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MediaSource")
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub(crate) struct Video {
    pub(crate) source: VideoId,
    pub(crate) title: String,
    pub(crate) duration: Option<f64>,
    pub(crate) media: Option<MediaSource>,
    pub(crate) subtitles: Option<SubtitleTrack>,
}

/// The caller must signal cancellation and await this future through process reap.
/// Its deadline includes shortlink requests and extractor admission/execution.
pub(crate) async fn resolve(
    target: &Target,
    deadline: Instant,
    cancelled: impl Future<Output = ()>,
) -> io::Result<Video> {
    tokio::pin!(cancelled);
    let source = resolve_target(target, deadline, &mut cancelled).await?;
    let command = metadata_command(&source);
    extract(command, source, deadline, &mut cancelled).await
}

async fn resolve_target(
    target: &Target,
    deadline: Instant,
    cancelled: impl Future<Output = ()>,
) -> io::Result<VideoId> {
    let mut target = target.clone();
    tokio::pin!(cancelled);
    for redirects in 0..=MAX_REDIRECTS {
        let url = match &target {
            Target::Video(id) => return Ok(id.clone()),
            Target::Short(url) if redirects < MAX_REDIRECTS => url,
            Target::Short(_) => break,
        };
        let response = transport::within(deadline, &mut cancelled, async {
            transport::get(url.clone())?
                .send()
                .await
                .map_err(transport::http_error)
        })
        .await?;
        if !response.status().is_redirection() {
            return Err(invalid("B站短链未指向视频"));
        }
        let location = response
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| invalid("B站短链缺少跳转地址"))?;
        target = redirect_target(url, location, redirects + 1)?;
    }
    Err(invalid("B站短链跳转次数过多"))
}

fn redirect_target(current: &Url, location: &str, redirects: usize) -> io::Result<Target> {
    if redirects > MAX_REDIRECTS || location.len() > MAX_URL_BYTES || location.contains('\\') {
        return Err(invalid("B站短链跳转次数过多或地址无效"));
    }
    let next = current
        .join(location)
        .map_err(|_| invalid("B站短链跳转地址无效"))?;
    let mut target =
        parse_target(next.as_str()).ok_or_else(|| invalid("B站短链跳转目标不受支持"))?;
    // A part explicitly carried by a short URL must not silently become P1.
    if let Some(part) = part_parameter(current).flatten() {
        let next_part = part_parameter(&next).ok_or_else(|| invalid("B站分P无效"))?;
        if next_part.is_some_and(|next| next != part) {
            return Err(invalid("B站短链分P不一致"));
        }
        match &mut target {
            Target::Video(id) => id.part = part,
            Target::Short(url) => {
                url.set_query(None);
                url.query_pairs_mut().append_pair("p", &part.to_string());
            }
        }
    }
    Ok(target)
}

fn metadata_command(source: &VideoId) -> Command {
    let mut command = Command::new(subprocess::executable_command("yt-dlp.exe", "yt-dlp"));
    subprocess::configure_no_window(&mut command);
    command.args([
        "--dump-single-json",
        "--skip-download",
        "--simulate",
        "--ignore-config",
        "--no-cookies",
        "--no-cookies-from-browser",
        "--no-playlist",
        "--no-cache-dir",
        "--socket-timeout",
        "5",
        "--retries",
        "0",
        "--extractor-retries",
        "0",
        "--ignore-no-formats-error",
        "--no-progress",
        "--no-warnings",
        "--user-agent",
        USER_AGENT,
        "--referer",
        REFERER,
        "--",
        &source.canonical_url(),
    ]);
    command
}

async fn extract(
    command: Command,
    source: VideoId,
    deadline: Instant,
    cancelled: impl Future<Output = ()>,
) -> io::Result<Video> {
    let output =
        subprocess::command_output_cancellable(command, deadline, "B站元数据提取", cancelled, None)
            .await?;
    if !output.status.success() {
        // Raw stderr may include signed media URLs or extractor response bodies.
        return Err(io::Error::other("B站匿名视频信息不可用"));
    }
    parse_metadata(&output.stdout, source)
}

fn parse_metadata(bytes: &[u8], source: VideoId) -> io::Result<Video> {
    if bytes.len() > MAX_METADATA_BYTES {
        return Err(invalid("B站元数据超过容量上限"));
    }
    let metadata: Value =
        serde_json::from_slice(bytes).map_err(|_| invalid("B站元数据格式无效"))?;
    if metadata
        .get("_type")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind != "video")
        || metadata
            .get("entries")
            .is_some_and(|entries| !entries.is_null())
    {
        return Err(invalid("B站视频信息不是单个视频"));
    }
    let id = metadata
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let expected = format!("{}_p{}", source.bvid, source.part);
    if id != expected && !(source.part == 1 && id == source.bvid) {
        return Err(invalid("B站视频或分P与请求不一致"));
    }
    let title = metadata
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or(&source.bvid)
        .chars()
        .filter(|c| !c.is_control())
        .take(256)
        .collect();
    let duration = metadata
        .get("duration")
        .and_then(Value::as_f64)
        .filter(|value| value.is_finite() && *value > 0.0 && *value <= u32::MAX as f64);
    let media = metadata
        .get("formats")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(media_source)
        .min_by_key(|source| (source.height.abs_diff(360), source.height));
    let subtitles = subtitles::select_track(&metadata);
    Ok(Video {
        source,
        title,
        duration,
        media,
        subtitles,
    })
}

fn media_source(format: &Value) -> Option<MediaSource> {
    let height = format.get("height")?.as_u64()?;
    if !(1..=480).contains(&height)
        || format.get("ext")?.as_str()? != "mp4"
        || format.get("vcodec").and_then(Value::as_str) == Some("none")
        || format.get("has_drm").and_then(Value::as_bool) == Some(true)
        || format
            .get("protocol")
            .and_then(Value::as_str)
            .is_some_and(|p| p != "https")
        || format.get("fragments").is_some_and(|v| !v.is_null())
        || format.get("manifest_url").is_some_and(|v| !v.is_null())
    {
        return None;
    }
    let url = checked_https(format.get("url")?.as_str()?)?;
    let host = url.host_str()?;
    if !["bilivideo.com", "bilivideo.cn", "bilivideo.net"]
        .iter()
        .any(|domain| host_below(host, domain))
    {
        return None;
    }
    let path = url.path().to_ascii_lowercase();
    if !(path.ends_with(".mp4") || path.ends_with(".m4s")) {
        return None;
    }
    Some(MediaSource {
        url,
        height: height as u32,
    })
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

#[cfg(test)]
mod tests;
