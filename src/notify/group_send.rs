//! Group opening notices and 「查询」 replies, sent off the worker tick.
//!
//! Everything here is best effort: a group send never blocks the worker, the
//! relay, or the heartbeat, and a failure is only logged. Fields match the
//! public page projection, so the cards say the same thing the page shows.

use super::format::{self, delink};
use super::qq::api::{self, C2cMessage, GroupMessage, QqMode};
use super::qq::card::{self, CardData, CardEntry};
use super::qq::token::TokenCache;
use super::sink::AttemptContext;
use crate::config::Channel;
use crate::webui::public::streams::{OnAirStream, PublicStream};
use std::time::Duration;

/// The QQ credentials one send needs, cloned so the task outlives the tick.
#[derive(Clone)]
pub struct Sender {
    pub http: reqwest::Client,
    pub tokens: std::sync::Arc<TokenCache>,
    pub app_id: String,
    pub secret: super::store::AppSecret,
    pub api_base: String,
    pub token_url: String,
}

/// JPEG/PNG cover cap shared with the query-card thumbnail fetch.
pub(crate) const COVER_MAX: usize = 2 * 1024 * 1024;

/// One channel that just started, as the group sees it.
pub struct LiveNotice {
    pub name: String,
    pub platforms: Vec<String>,
    pub title: Option<String>,
    pub thumbnail: Option<String>,
}

impl LiveNotice {
    fn platform_label(&self) -> Option<&'static str> {
        self.platform().map(|(_, label)| label)
    }

    /// The command token and the label: the danmaku parser only accepts
    /// `YT`/`TW`, while the notice reads better with the full name.
    fn platform(&self) -> Option<(&'static str, &'static str)> {
        self.platforms
            .iter()
            .find_map(|platform| match platform.as_str() {
                "youtube" => Some(("YT", "YouTube")),
                "twitch" => Some(("TW", "Twitch")),
                _ => None,
            })
    }
}

/// A group opening notice. The switch command is only there when a viewer
/// could press 「切换」 on the public page. No `发送节点` footer: this is
/// audience-facing, not cluster ops.
pub fn live_text(notice: &LiveNotice, command: Option<&str>) -> String {
    let mut text = format!("🟢 {} 开播了", delink(&notice.name));
    if let Some(platform) = notice.platform_label() {
        text.push('\n');
        text.push_str(platform);
        if let Some(title) = notice.title.as_deref().map(delink) {
            if !title.trim().is_empty() {
                text.push_str(" · ");
                text.push_str(title.trim());
            }
        }
    }
    if let Some(command) = command {
        text.push('\n');
        text.push_str(command);
    }
    text
}

/// `%转播%` for the stream this notice is about, when the public page's
/// 「切换」 would be clickable for it.
pub fn switch_command(
    notice: &LiveNotice,
    streams: &[PublicStream],
    owner_is_restreaming: bool,
) -> Option<String> {
    if owner_is_restreaming {
        return None;
    }
    let (token, _) = notice.platform()?;
    let stream = streams.iter().find(|stream| {
        stream.switchable
            && stream.command_channel.is_some()
            && stream.command_platform.as_deref() == Some(token)
            && (stream.channel_name == notice.name
                || stream.command_channel.as_deref() == Some(notice.name.as_str()))
    })?;
    let channel = stream.command_channel.as_deref()?;
    let area = stream
        .suggested_area_name
        .as_deref()
        .filter(|area: &&str| !area.trim().is_empty())
        .unwrap_or("其他单机");
    Some(format!(
        "%转播%{token}%{}%{}",
        delink(channel),
        delink(area)
    ))
}

/// Send one notice to each target, serially (the QQ docs' pacing and the
/// design's "多群发送串行"). A failed group does not stop the rest.
///
/// Cover bytes are fetched once, then uploaded per group (`file_info` is
/// scoped to that openid). Media (`msg_type=7` + caption) is preferred;
/// text is the fallback so a cover miss still delivers the notice.
pub async fn send_live(sender: &Sender, targets: &[String], notice: LiveNotice) {
    let Some(token) = token(sender).await else {
        return;
    };
    let (streams, restreaming) = match crate::webui::public::streams::query_streams().await {
        Ok(query) => (query.streams, query.owner_is_restreaming),
        Err(()) => (Vec::new(), false),
    };
    let command = switch_command(&notice, &streams, restreaming);
    let text = live_text(&notice, command.as_deref());
    let cover = fetch_image(
        &sender.http,
        notice
            .thumbnail
            .as_deref()
            .filter(|url| format::is_public_image_url(url)),
        COVER_MAX,
    )
    .await;
    for openid in targets {
        let result = deliver_group(sender, &token, openid, &text, cover.as_deref()).await;
        if !result.ok {
            tracing::warn!("QQ 群开播通知未送达：{}", result.reason());
        }
    }
}

async fn deliver_group(
    sender: &Sender,
    token: &super::qq::token::AccessToken,
    openid: &str,
    text: &str,
    cover: Option<&[u8]>,
) -> api::ApiResult {
    let message = GroupMessage {
        content: text,
        msg_id: None,
        msg_seq: 1,
    };
    if let Some(bytes) = cover {
        let upload =
            api::upload_group_image(&sender.http, &sender.api_base, token, openid, bytes).await;
        if let Some(file_info) = upload.file_info.as_deref() {
            let result = api::send_group_image(
                &sender.http,
                &sender.api_base,
                token,
                openid,
                file_info,
                &message,
            )
            .await;
            if result.ok {
                return result;
            }
        }
    }
    api::send_group_text(&sender.http, &sender.api_base, token, openid, &message).await
}

enum QueryAnswer {
    Empty,
    Unavailable,
    Text(String),
    /// Card bytes plus the text list used when the group image path fails.
    Image {
        png: Vec<u8>,
        fallback: String,
    },
}

/// Answer one group 「查询」 with a passive image (or the text fallback).
pub async fn answer_query(sender: &Sender, group_openid: &str, msg_id: &str) {
    let Some(token) = token(sender).await else {
        return;
    };
    match query_answer(sender).await {
        QueryAnswer::Empty => {
            reply_group_text(sender, &token, group_openid, msg_id, "当前没有直播或预告").await;
        }
        QueryAnswer::Unavailable => {
            reply_group_text(sender, &token, group_openid, msg_id, "直播列表暂时不可用").await;
        }
        QueryAnswer::Text(text) => {
            reply_group_text(sender, &token, group_openid, msg_id, &text).await;
        }
        QueryAnswer::Image { png, fallback } => {
            if !reply_group_card(sender, &token, group_openid, msg_id, &png).await {
                reply_group_text(sender, &token, group_openid, msg_id, &fallback).await;
            }
        }
    }
}

/// Answer the admin's private 「查询」 with the same card the group gets.
#[allow(clippy::too_many_arguments)]
pub async fn answer_c2c_query(
    sender: &Sender,
    openid: &str,
    msg_id: &str,
    msg_seq: u32,
    context: &AttemptContext,
    now: u64,
) {
    let Some(token) = token(sender).await else {
        return;
    };
    match query_answer(sender).await {
        QueryAnswer::Empty => {
            reply_c2c_text(
                sender,
                &token,
                openid,
                msg_id,
                msg_seq,
                "当前没有直播或预告",
                context,
                now,
            )
            .await;
        }
        QueryAnswer::Unavailable => {
            reply_c2c_text(
                sender,
                &token,
                openid,
                msg_id,
                msg_seq,
                "直播列表暂时不可用",
                context,
                now,
            )
            .await;
        }
        QueryAnswer::Text(text) => {
            reply_c2c_text(sender, &token, openid, msg_id, msg_seq, &text, context, now).await;
        }
        QueryAnswer::Image { png, fallback } => {
            if !reply_c2c_card(sender, &token, openid, msg_id, msg_seq, &png, context, now).await {
                reply_c2c_text(
                    sender, &token, openid, msg_id, msg_seq, &fallback, context, now,
                )
                .await;
            }
        }
    }
}

async fn query_answer(sender: &Sender) -> QueryAnswer {
    let query = match crate::webui::public::streams::query_streams().await {
        Ok(query) => query,
        Err(()) => return QueryAnswer::Unavailable,
    };
    let restream = query.restream;
    let channels = sql_channels();
    let (live, upcoming): (Vec<&PublicStream>, Vec<&PublicStream>) = query
        .streams
        .iter()
        .filter(|stream| !stream.is_placeholder)
        .partition(|stream| stream.status == "live");
    if live.is_empty() && upcoming.is_empty() {
        return QueryAnswer::Empty;
    }
    let fallback = text_list(&live, &upcoming, &channels);
    if !card::available() {
        return QueryAnswer::Text(fallback);
    }
    let entries = futures_util::future::join_all(
        live.iter()
            .copied()
            .chain(upcoming.iter().copied())
            .map(|stream| card_entry(sender, stream, restream.as_ref(), &channels)),
    )
    .await;
    let (live_entries, upcoming_entries) = entries.split_at(live.len());
    let data = CardData {
        live: live_entries.to_vec(),
        upcoming: upcoming_entries.to_vec(),
    };
    let png = tokio::task::spawn_blocking(move || card::render(&data))
        .await
        .ok()
        .flatten();
    match png {
        Some(png) if png.len() <= 5 * 1024 * 1024 => QueryAnswer::Image { png, fallback },
        _ => QueryAnswer::Text(fallback),
    }
}

async fn card_entry(
    sender: &Sender,
    stream: &PublicStream,
    restream: Option<&OnAirStream>,
    channels: &[Channel],
) -> CardEntry {
    let live = stream.status == "live";
    let now = chrono::Utc::now();
    let (on_air, elapsed) = card_live_marks(stream, restream, now);
    let (avatar, thumbnail) = tokio::join!(
        fetch_image(&sender.http, stream.channel_photo.as_deref(), 512 * 1024),
        fetch_image(&sender.http, stream.thumbnail.as_deref(), COVER_MAX),
    );
    CardEntry {
        title: stream.title.clone(),
        channel_name: card_channel_name(stream, channels),
        viewers: live.then(|| stream.live_viewers.unwrap_or(0)),
        avatar,
        thumbnail,
        on_air,
        elapsed,
        scheduled: card_schedule(stream, now),
    }
}

fn sql_channels() -> Vec<Channel> {
    crate::config::load_channels()
        .map(|data| data.channels)
        .unwrap_or_default()
}

/// `name` from the SQL `channels.json` document. Holodex bilingual names are
/// only a fallback when the stream is not in that roster.
fn card_channel_name(stream: &PublicStream, channels: &[Channel]) -> String {
    sql_channel_for(stream, channels)
        .map(|channel| channel.name.trim())
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| display_channel_name(&stream.channel_name))
}

fn sql_channel_for<'a>(stream: &PublicStream, channels: &'a [Channel]) -> Option<&'a Channel> {
    let by_token = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .and_then(|value| {
                channels
                    .iter()
                    .find(|channel| channel_has_name(channel, value))
            })
    };
    if let Some(channel) = by_token(stream.command_channel.as_deref()) {
        return Some(channel);
    }
    if let Some(channel) = by_token(stream.command_channel_short.as_deref()) {
        return Some(channel);
    }
    let holodex = stream.channel_name.trim();
    if holodex.is_empty() {
        return None;
    }
    channels.iter().find(|channel| {
        channel_has_name(channel, holodex)
            || holodex.split_once('/').is_some_and(|(left, right)| {
                channel_has_name(channel, left) || channel_has_name(channel, right)
            })
    })
}

fn channel_has_name(channel: &Channel, value: &str) -> bool {
    let value = value.trim();
    !value.is_empty()
        && std::iter::once(channel.name.as_str())
            .chain(channel.aliases.iter().map(String::as_str))
            .any(|name| name == value)
}

fn display_channel_name(name: &str) -> String {
    match name.split_once('/') {
        Some((left, _)) => {
            let left = left.trim();
            if left.is_empty() {
                name.trim().to_string()
            } else {
                left.to_string()
            }
        }
        None => name.trim().to_string(),
    }
}

fn card_schedule(stream: &PublicStream, now: chrono::DateTime<chrono::Utc>) -> Option<String> {
    if stream.status == "live" {
        return None;
    }
    stream
        .start_scheduled
        .as_deref()
        .and_then(|start| card::format_scheduled_start(start, now))
}

fn card_live_marks(
    stream: &PublicStream,
    restream: Option<&OnAirStream>,
    now: chrono::DateTime<chrono::Utc>,
) -> (bool, Option<String>) {
    let live = stream.status == "live";
    (
        stream.is_on_air(restream),
        stream
            .start_actual
            .as_deref()
            .filter(|_| live)
            .and_then(|start| card::elapsed_since(start, now)),
    )
}

async fn reply_group_card(
    sender: &Sender,
    token: &super::qq::token::AccessToken,
    group_openid: &str,
    msg_id: &str,
    png: &[u8],
) -> bool {
    let upload =
        api::upload_group_image(&sender.http, &sender.api_base, token, group_openid, png).await;
    let Some(file_info) = upload.file_info else {
        tracing::warn!(
            "QQ 群查询图上传失败：已改发文本（http {}, code {:?}）",
            upload.result.http_status,
            upload.result.code
        );
        return false;
    };
    let result = api::send_group_image(
        &sender.http,
        &sender.api_base,
        token,
        group_openid,
        &file_info,
        &GroupMessage {
            content: " ",
            msg_id: Some(msg_id),
            msg_seq: 1,
        },
    )
    .await;
    if result.ok {
        return true;
    }
    tracing::warn!(
        "QQ 群查询图未送达：已改发文本（http {}, code {:?}）",
        result.http_status,
        result.code
    );
    false
}

async fn reply_group_text(
    sender: &Sender,
    token: &super::qq::token::AccessToken,
    group_openid: &str,
    msg_id: &str,
    content: &str,
) {
    let result = api::send_group_text(
        &sender.http,
        &sender.api_base,
        token,
        group_openid,
        &GroupMessage {
            content,
            msg_id: Some(msg_id),
            msg_seq: 1,
        },
    )
    .await;
    if !result.ok {
        tracing::warn!(
            "QQ 群查询回复未送达：（http {}, code {:?}）",
            result.http_status,
            result.code
        );
    }
}

#[allow(clippy::too_many_arguments)]
async fn reply_c2c_card(
    sender: &Sender,
    token: &super::qq::token::AccessToken,
    openid: &str,
    msg_id: &str,
    msg_seq: u32,
    png: &[u8],
    context: &AttemptContext,
    now: u64,
) -> bool {
    let upload = api::upload_c2c_image(&sender.http, &sender.api_base, token, openid, png).await;
    let Some(file_info) = upload.file_info else {
        tracing::warn!(
            "QQ 查询图上传失败：已改发文本（http {}, code {:?}）",
            upload.result.http_status,
            upload.result.code
        );
        return false;
    };
    let result = api::send_c2c_image(
        &sender.http,
        &sender.api_base,
        token,
        &file_info,
        &C2cMessage {
            openid,
            content: " ",
            markdown: false,
            mode: QqMode::Passive,
            msg_id: Some(msg_id),
            event_id: None,
            msg_seq,
        },
        context,
        now,
    )
    .await;
    if result.ok {
        return true;
    }
    tracing::warn!(
        "QQ 查询图未送达：已改发文本（http {}, code {:?}）",
        result.http_status,
        result.code
    );
    false
}

#[allow(clippy::too_many_arguments)]
async fn reply_c2c_text(
    sender: &Sender,
    token: &super::qq::token::AccessToken,
    openid: &str,
    msg_id: &str,
    msg_seq: u32,
    content: &str,
    context: &AttemptContext,
    now: u64,
) {
    let result = api::send_c2c(
        &sender.http,
        sender.api_base.as_str(),
        token,
        &C2cMessage {
            openid,
            content,
            markdown: false,
            mode: QqMode::Passive,
            msg_id: Some(msg_id),
            event_id: None,
            msg_seq,
        },
        context,
        now,
    )
    .await;
    if !result.ok {
        tracing::warn!(
            "QQ 查询回复未送达：（http {}, code {:?}）",
            result.http_status,
            result.code
        );
    }
}

fn text_list(live: &[&PublicStream], upcoming: &[&PublicStream], channels: &[Channel]) -> String {
    let mut text = format!("直播中 {}", live.len());
    for stream in live {
        text.push('\n');
        text.push_str(&delink(&stream.title));
        text.push('（');
        text.push_str(&delink(&card_channel_name(stream, channels)));
        text.push('）');
        if let Some(viewers) = stream.live_viewers {
            text.push_str(&format!(" · {viewers} 观看"));
        }
    }
    text.push_str(&format!("\n预告 {}", upcoming.len()));
    for stream in upcoming {
        text.push('\n');
        text.push_str(&delink(&stream.title));
        text.push('（');
        text.push_str(&delink(&card_channel_name(stream, channels)));
        text.push('）');
    }
    text
}

pub(crate) async fn token(sender: &Sender) -> Option<super::qq::token::AccessToken> {
    match sender
        .tokens
        .get(
            &sender.http,
            &sender.token_url,
            &sender.app_id,
            sender.secret.expose(),
        )
        .await
    {
        Ok(token) => Some(token),
        Err(_) => {
            tracing::debug!("QQ 群消息取 token 失败");
            None
        }
    }
}

/// Avatars stay tiny and optional: a slow or broken host gets a solid circle.
/// Prefer the public thumbnail cache (already fetched, YouTube CDN fallback
/// applied). A live GET is only the miss path, and asks for JPEG/PNG so a
/// WebP response cannot blank the disc.
pub(crate) async fn fetch_image(
    http: &reqwest::Client,
    url: Option<&str>,
    limit: usize,
) -> Option<Vec<u8>> {
    let url = url?;
    if let Some(bytes) = crate::webui::public::thumbnails::bytes_for(url).await {
        if jpeg_or_png(&bytes) && bytes.len() <= limit {
            return Some(bytes);
        }
    }
    if url.starts_with("/t/") || !crate::webui::public::thumbnails::host_is_allowed(url) {
        return None;
    }
    let response = http
        .get(url)
        .header(
            "User-Agent",
            concat!("bilistream/", env!("CARGO_PKG_VERSION")),
        )
        .header("Accept", "image/jpeg,image/png")
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    if !content_type.starts_with("image/") {
        return None;
    }
    let bytes = crate::plugins::http::response_bytes_limited(response, limit)
        .await
        .ok()?;
    jpeg_or_png(&bytes).then_some(bytes.to_vec())
}

fn jpeg_or_png(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xD8, 0xFF]) || bytes.starts_with(b"\x89PNG")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(
        channel: &str,
        command_channel: Option<&str>,
        platform: &str,
        switchable: bool,
        area: Option<&str>,
    ) -> PublicStream {
        PublicStream {
            id: "id".into(),
            title: "标题".into(),
            topic: None,
            status: "live".into(),
            is_placeholder: false,
            placeholder_type: None,
            start_scheduled: None,
            start_actual: None,
            available_at: None,
            published_at: None,
            live_viewers: Some(12),
            channel_name: channel.into(),
            channel_photo: None,
            thumbnail: None,
            link: None,
            suggested_area_id: None,
            suggested_area_name: area.map(str::to_string),
            command_platform: Some(platform.into()),
            command_channel: command_channel.map(str::to_string),
            command_channel_short: None,
            switchable,
            reason: None,
            reason_keywords: Vec::new(),
        }
    }

    fn notice(platforms: &[&str]) -> LiveNotice {
        LiveNotice {
            name: "主频道".into(),
            platforms: platforms.iter().map(|p| (*p).to_string()).collect(),
            title: Some("今晚直播".into()),
            thumbnail: None,
        }
    }

    #[test]
    fn live_text_never_embeds_the_cover_url() {
        let mut notice = notice(&["youtube"]);
        notice.thumbnail = Some("https://i.ytimg.com/vi/fixture0001/sddefault.jpg".into());
        let text = live_text(&notice, None);
        assert!(!text.contains("http"), "{text}");
        assert!(!text.contains("ytimg"), "{text}");
        assert_eq!(text, "🟢 主频道 开播了\nYouTube · 今晚直播");
    }

    #[test]
    fn text_has_the_platform_title_and_optional_command_only() {
        assert_eq!(
            live_text(&notice(&["youtube"]), None),
            "🟢 主频道 开播了\nYouTube · 今晚直播"
        );
        assert_eq!(
            live_text(&notice(&["twitch"]), Some("%转播%TW%主频道%其他单机")),
            "🟢 主频道 开播了\nTwitch · 今晚直播\n%转播%TW%主频道%其他单机"
        );
        let nico = LiveNotice {
            name: "主频道".into(),
            platforms: vec!["niconico".into()],
            title: None,
            thumbnail: None,
        };
        assert_eq!(live_text(&nico, None), "🟢 主频道 开播了");
        for text in [
            live_text(&notice(&["youtube"]), None),
            live_text(&notice(&["twitch"]), Some("%转播%TW%主频道%其他单机")),
            live_text(&nico, None),
        ] {
            assert!(!text.contains("发送节点"), "{text}");
        }
    }

    #[test]
    fn the_text_fallback_lists_every_row() {
        let rows: Vec<PublicStream> = (0..9)
            .map(|i| {
                let mut row = stream(&format!("频道{i}"), None, "YT", false, None);
                row.title = format!("标题{i}");
                row
            })
            .collect();
        let live: Vec<&PublicStream> = rows.iter().take(9).collect();
        let upcoming: Vec<&PublicStream> = rows.iter().take(3).collect();
        let text = text_list(&live, &upcoming, &[]);
        assert!(text.starts_with("直播中 9"), "{text}");
        assert!(text.contains("标题8（频道8）"), "{text}");
        assert!(!text.contains("另有"), "{text}");
        assert!(text.contains("预告 3"), "{text}");
    }

    #[test]
    fn switch_command_requires_a_clickable_public_stream() {
        let streams = vec![stream(
            "主频道",
            Some("主频道"),
            "YT",
            true,
            Some("虚拟主播"),
        )];
        assert_eq!(
            switch_command(&notice(&["youtube"]), &streams, false).as_deref(),
            Some("%转播%YT%主频道%虚拟主播")
        );
        // Twitch command matches a Twitch notice only.
        assert_eq!(switch_command(&notice(&["twitch"]), &streams, false), None);
        // Niconico never gets a command.
        assert_eq!(
            switch_command(&notice(&["niconico"]), &streams, false),
            None
        );
        // The owner restreaming removes it even when otherwise clickable.
        assert_eq!(switch_command(&notice(&["youtube"]), &streams, true), None);
        // Unswitchable, or no command channel, removes it.
        let off = vec![stream("主频道", Some("主频道"), "YT", false, None)];
        assert_eq!(switch_command(&notice(&["youtube"]), &off, false), None);
        let bare = vec![stream("主频道", None, "YT", true, None)];
        assert_eq!(switch_command(&notice(&["youtube"]), &bare, false), None);
    }

    #[test]
    fn a_missing_area_falls_back_to_the_default() {
        let streams = vec![stream("主频道", Some("主频道"), "TW", true, Some("  "))];
        assert_eq!(
            switch_command(&notice(&["twitch"]), &streams, false).as_deref(),
            Some("%转播%TW%主频道%其他单机")
        );
    }

    #[test]
    fn query_card_marks_the_restreaming_row_and_elapsed_clock() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-26T06:08:24Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let mut live = stream("主频道", Some("主频道"), "YT", true, None);
        live.start_actual = Some("2026-10-26T00:00:00Z".into());
        let restream = OnAirStream {
            platform: "YT".into(),
            channel_name: "主频道".into(),
            title: Some("标题".into()),
        };
        assert_eq!(
            card_live_marks(&live, Some(&restream), now),
            (true, Some("6:08:24".into()))
        );
        let mut other = stream("其他频道", Some("其他频道"), "YT", true, None);
        other.title = "另一场".into();
        assert_eq!(card_live_marks(&other, Some(&restream), now), (false, None));
        live.status = "upcoming".into();
        assert_eq!(card_live_marks(&live, Some(&restream), now), (false, None));
    }

    fn sql_channel(name: &str, aliases: &[&str]) -> Channel {
        Channel {
            name: name.into(),
            niconico_name: None,
            aliases: aliases.iter().map(|alias| (*alias).to_string()).collect(),
            platforms: crate::config::ChannelPlatforms {
                youtube: None,
                twitch: None,
                niconico: None,
            },
            riot_puuid: None,
        }
    }

    #[test]
    fn query_card_uses_the_sql_channel_name() {
        let channels = vec![sql_channel("猫汰つな", &["tsuna", "红猫"])];
        let mut stream = stream("猫汰つな / Nekota Tsuna", Some("tsuna"), "YT", true, None);
        assert_eq!(card_channel_name(&stream, &channels), "猫汰つな");
        stream.command_channel = None;
        stream.command_channel_short = Some("红猫".into());
        assert_eq!(card_channel_name(&stream, &channels), "猫汰つな");
        stream.command_channel_short = None;
        assert_eq!(card_channel_name(&stream, &channels), "猫汰つな");
        stream.channel_name = "未知频道 / Unknown".into();
        assert_eq!(card_channel_name(&stream, &channels), "未知频道");
    }

    #[test]
    fn query_card_upcoming_uses_the_webui_schedule_copy() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-10-26T00:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        let mut upcoming = stream("夜祢ニウ / yozunā niu", Some("夜祢ニウ"), "YT", false, None);
        upcoming.status = "upcoming".into();
        upcoming.start_scheduled = Some("2026-10-26T12:30:00Z".into());
        assert_eq!(
            card_schedule(&upcoming, now).as_deref(),
            Some("将在 13 小时内开播 (20:30)")
        );
        upcoming.status = "live".into();
        assert_eq!(card_schedule(&upcoming, now), None);
    }

    #[test]
    fn the_card_only_paints_jpeg_and_png_avatars() {
        assert!(jpeg_or_png(&[0xFF, 0xD8, 0xFF, 0xE0]));
        assert!(jpeg_or_png(b"\x89PNG\r\n\x1a\n"));
        assert!(!jpeg_or_png(b"RIFF....WEBP"));
        assert!(!jpeg_or_png(&[]));
    }
}
