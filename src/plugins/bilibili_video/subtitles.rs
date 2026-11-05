use std::fmt;
use std::future::Future;
use std::io;
use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::Url;
use serde::Deserialize;
use serde_json::Value;
use tokio::time::Instant;

use super::{checked_https, host_below, invalid, transport, Video, VideoId};

const MAX_SUBTITLE_BYTES: usize = 256 * 1024;
const MAX_SUBTITLE_CHARS: usize = 6000;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum Format {
    Json,
    Srt,
    Vtt,
}

impl Format {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "json" => Some(Self::Json),
            "srt" => Some(Self::Srt),
            "vtt" => Some(Self::Vtt),
            _ => None,
        }
    }
}

enum Source {
    Inline(String),
    Url(Url),
}

pub(crate) struct SubtitleTrack {
    language: String,
    automatic: bool,
    format: Format,
    source: Source,
}

impl fmt::Debug for SubtitleTrack {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SubtitleTrack")
            .field("language", &self.language)
            .field("automatic", &self.automatic)
            .field("format", &self.format)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub(crate) struct Subtitles {
    /// Timed cues, at most 6000 Unicode characters. This is subtitle text, not ASR.
    pub(crate) text: String,
    pub(crate) language: String,
    pub(crate) automatic: bool,
    pub(crate) first_seconds: f64,
    pub(crate) last_seconds: f64,
    /// Some selected cue text was omitted due to the rendered-character budget.
    pub(crate) truncated: bool,
}

/// At most one selected track is fetched. Discovery and body share the caller's deadline.
/// Anonymous/login-only API failures remain missing evidence; no credentials are consulted.
pub(crate) async fn fetch_subtitles(
    video: &Video,
    range: Option<(f64, f64)>,
    deadline: Instant,
    cancelled: impl Future<Output = ()>,
) -> io::Result<Subtitles> {
    if range.is_some_and(|(from, to)| !valid_times(from, to)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "字幕时间区间无效",
        ));
    }
    transport::within(deadline, cancelled, async {
        let discovered;
        let track = if let Some(track) = &video.subtitles {
            track
        } else {
            discovered = discover_track(&video.source).await?;
            &discovered
        };
        let fetched;
        let body = match &track.source {
            Source::Inline(data) => data.as_bytes(),
            Source::Url(url) => {
                fetched = fetch_body(transport::get(url.clone())?).await?;
                &fetched
            }
        };
        parse_body(track, body, range)
    })
    .await
}

async fn fetch_body(request: reqwest::RequestBuilder) -> io::Result<Vec<u8>> {
    let response = request.send().await.map_err(transport::http_error)?;
    if !response.status().is_success() {
        return Err(io::Error::other(format!(
            "B站字幕请求未成功：HTTP {}",
            response.status().as_u16()
        )));
    }
    crate::plugins::http::response_bytes_limited(response, MAX_SUBTITLE_BYTES).await
}

async fn api_json(request: reqwest::RequestBuilder) -> io::Result<Value> {
    let bytes = fetch_body(request).await?;
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|_| invalid("B站字幕接口格式无效"))?;
    if value.get("code").and_then(Value::as_i64) != Some(0) {
        return Err(unavailable());
    }
    Ok(value)
}

async fn discover_track(source: &VideoId) -> io::Result<SubtitleTrack> {
    // yt-dlp does not expose cid in its metadata. This small, unsigned public
    // endpoint is also used by its Bilibili extractor to identify each part.
    let mut url = Url::parse("https://api.bilibili.com/x/player/pagelist")
        .map_err(|_| invalid("B站字幕接口地址无效"))?;
    url.query_pairs_mut().append_pair("bvid", source.bvid());
    let pages = api_json(transport::get(url)?).await?;
    let cid = part_cid(&pages, source.part()).ok_or_else(unavailable)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut url = Url::parse("https://api.bilibili.com/x/player/v2")
        .map_err(|_| invalid("B站字幕接口地址无效"))?;
    url.query_pairs_mut()
        .append_pair("bvid", source.bvid())
        .append_pair("cid", &cid.to_string())
        .append_pair("_t", &stamp.to_string());
    let info = api_json(transport::get(url)?).await?;
    api_track(&info, source, cid).ok_or_else(unavailable)
}

fn part_cid(pages: &Value, part: u32) -> Option<u64> {
    let mut matches = pages
        .get("data")?
        .as_array()?
        .iter()
        .filter(|page| page.get("page").and_then(Value::as_u64) == Some(part as u64));
    let cid = matches
        .next()?
        .get("cid")?
        .as_u64()
        .filter(|cid| *cid > 0)?;
    matches.next().is_none().then_some(cid)
}

fn api_track(info: &Value, source: &VideoId, cid: u64) -> Option<SubtitleTrack> {
    let data = info.get("data")?;
    if data
        .get("bvid")
        .is_some_and(|v| v.as_str() != Some(source.bvid()))
        || data.get("cid").is_some_and(|v| v.as_u64() != Some(cid))
        || data.get("need_login_subtitle").and_then(Value::as_bool) == Some(true)
    {
        return None;
    }
    data.get("subtitle")?
        .get("subtitles")?
        .as_array()?
        .iter()
        .filter_map(|value| {
            let language = value.get("lan")?.as_str()?;
            if !valid_language(language) {
                return None;
            }
            let source = Source::Url(subtitle_url(value.get("subtitle_url")?.as_str()?)?);
            let automatic = language.starts_with("ai-")
                || value
                    .get("ai_status")
                    .and_then(Value::as_u64)
                    .is_some_and(|v| v != 0)
                || value
                    .get("ai_type")
                    .and_then(Value::as_u64)
                    .is_some_and(|v| v != 0);
            Some(SubtitleTrack {
                language: language.to_owned(),
                automatic,
                format: Format::Json,
                source,
            })
        })
        .min_by_key(track_rank)
}

pub(super) fn select_track(metadata: &Value) -> Option<SubtitleTrack> {
    [("subtitles", false), ("automatic_captions", true)]
        .into_iter()
        .flat_map(|(field, automatic)| {
            metadata
                .get(field)
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .flat_map(move |(language, entries)| {
                    entries
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(move |value| {
                            if !valid_language(language) {
                                return None;
                            }
                            let format = Format::parse(value.get("ext")?.as_str()?)?;
                            let source =
                                if let Some(data) = value.get("data").and_then(Value::as_str) {
                                    if data.is_empty() || data.len() > MAX_SUBTITLE_BYTES {
                                        return None;
                                    }
                                    Source::Inline(data.to_owned())
                                } else {
                                    Source::Url(subtitle_url(value.get("url")?.as_str()?)?)
                                };
                            Some(SubtitleTrack {
                                language: language.to_owned(),
                                automatic: automatic || language.starts_with("ai-"),
                                format,
                                source,
                            })
                        })
                })
        })
        .min_by_key(track_rank)
}

fn valid_language(language: &str) -> bool {
    !language.is_empty()
        && language.len() <= 32
        && language
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn track_rank(track: &SubtitleTrack) -> (bool, bool, String, Format) {
    let language = track.language.to_ascii_lowercase();
    let chinese = language
        .strip_prefix("ai-")
        .unwrap_or(&language)
        .starts_with("zh");
    (track.automatic, !chinese, language, track.format)
}

fn subtitle_url(input: &str) -> Option<Url> {
    let input = if input.starts_with("//") {
        format!("https:{input}")
    } else {
        input.to_owned()
    };
    let url = checked_https(&input)?;
    let host = url.host_str()?;
    ["hdslb.com", "bilibili.com"]
        .iter()
        .any(|domain| host_below(host, domain))
        .then_some(url)
}

#[derive(Deserialize)]
struct Cue {
    from: f64,
    to: f64,
    #[serde(rename = "content")]
    text: String,
}

fn parse_body(
    track: &SubtitleTrack,
    bytes: &[u8],
    range: Option<(f64, f64)>,
) -> io::Result<Subtitles> {
    if bytes.len() > MAX_SUBTITLE_BYTES {
        return Err(invalid("B站字幕超过容量上限"));
    }
    let mut cues = match track.format {
        Format::Json => {
            #[derive(Deserialize)]
            struct Body {
                body: Vec<Cue>,
            }
            serde_json::from_slice::<Body>(bytes)
                .map_err(|_| invalid("B站字幕格式无效"))?
                .body
        }
        Format::Srt | Format::Vtt => {
            let text = std::str::from_utf8(bytes).map_err(|_| invalid("B站字幕编码无效"))?;
            parse_timed_text(text, track.format)?
        }
    };
    if cues.iter().any(|cue| !valid_times(cue.from, cue.to)) {
        return Err(invalid("B站字幕时间无效"));
    }
    cues.sort_by(|a, b| {
        a.from
            .total_cmp(&b.from)
            .then_with(|| a.to.total_cmp(&b.to))
    });
    let mut result = Subtitles {
        text: String::new(),
        language: track.language.clone(),
        automatic: track.automatic,
        first_seconds: 0.0,
        last_seconds: 0.0,
        truncated: false,
    };
    let mut chars = 0;
    for cue in cues {
        if range.is_some_and(|(from, to)| cue.to <= from || cue.from >= to) {
            continue;
        }
        let text = cue.text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            continue;
        }
        let prefix = format!("[{:.3}–{:.3}s] ", cue.from, cue.to);
        let prefix_chars = prefix.chars().count();
        let remaining = MAX_SUBTITLE_CHARS - chars;
        if remaining <= prefix_chars + 2 {
            result.truncated = true;
            break;
        }
        if result.text.is_empty() {
            result.first_seconds = cue.from;
        }
        result.last_seconds = result.last_seconds.max(cue.to);
        result.text.push_str(&prefix);
        let available = remaining - prefix_chars - 1;
        let text_chars = text.chars().count();
        if text_chars > available {
            result.text.extend(text.chars().take(available - 1));
            result.text.push('…');
            result.truncated = true;
            break;
        }
        result.text.push_str(&text);
        result.text.push('\n');
        chars += prefix_chars + text_chars + 1;
    }
    if result.text.is_empty() {
        return Err(unavailable());
    }
    Ok(result)
}

fn valid_times(from: f64, to: f64) -> bool {
    from.is_finite() && to.is_finite() && from >= 0.0 && to > from && to <= u32::MAX as f64
}

fn parse_timed_text(text: &str, format: Format) -> io::Result<Vec<Cue>> {
    let text = text
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if format == Format::Vtt && !text.starts_with("WEBVTT") {
        return Err(invalid("B站WebVTT字幕缺少文件头"));
    }
    let mut cues = Vec::new();
    for block in text
        .split("\n\n")
        .map(str::trim)
        .filter(|block| !block.is_empty())
    {
        if format == Format::Vtt
            && ["WEBVTT", "NOTE", "STYLE", "REGION"].iter().any(|prefix| {
                block
                    .strip_prefix(*prefix)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
            })
        {
            continue;
        }
        let mut lines = block.lines();
        let first = lines.next().unwrap_or_default();
        let timing = if first.contains("-->") {
            first
        } else {
            lines.next().unwrap_or_default()
        };
        let (start, end) = timing
            .split_once("-->")
            .ok_or_else(|| invalid("B站字幕缺少时间"))?;
        let from = timestamp(start.trim()).ok_or_else(|| invalid("B站字幕时间无效"))?;
        let to = timestamp(end.split_whitespace().next().unwrap_or_default())
            .ok_or_else(|| invalid("B站字幕时间无效"))?;
        let text = lines.collect::<Vec<_>>().join(" ");
        let text = if format == Format::Vtt {
            vtt_text(&text)
        } else {
            text
        };
        cues.push(Cue { from, to, text });
    }
    Ok(cues)
}

fn timestamp(text: &str) -> Option<f64> {
    let (clock, fraction) = text.split_once(['.', ','])?;
    if fraction.is_empty() || fraction.len() > 3 || !fraction.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let parts: Vec<_> = clock.split(':').collect();
    if !(2..=3).contains(&parts.len())
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let seconds: u32 = parts[parts.len() - 1].parse().ok()?;
    let minutes: u32 = parts[parts.len() - 2].parse().ok()?;
    let hours: u32 = if parts.len() == 3 {
        parts[0].parse().ok()?
    } else {
        0
    };
    if seconds >= 60 || minutes >= 60 {
        return None;
    }
    Some(
        hours as f64 * 3600.0
            + minutes as f64 * 60.0
            + seconds as f64
            + fraction.parse::<u32>().ok()? as f64 / 10u32.pow(fraction.len() as u32) as f64,
    )
}

fn vtt_text(text: &str) -> String {
    let mut output = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        output.push_str(&rest[..start]);
        let Some(end) = rest[start..].find('>') else {
            output.push_str(&rest[start..]);
            return output;
        };
        rest = &rest[start + end + 1..];
    }
    output.push_str(rest);
    output
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn unavailable() -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, "未取得该片段的匿名可读字幕")
}

#[cfg(test)]
mod tests;
