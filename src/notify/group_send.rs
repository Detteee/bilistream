//! Group opening notices and 「查询」 replies, sent off the worker tick.
//!
//! Everything here is best effort: a group send never blocks the worker, the
//! relay, or the heartbeat, and a failure is only logged. Fields match the
//! public page projection, so the cards say the same thing the page shows.

use super::format::delink;
use super::qq::api::{self, GroupMessage};
use super::qq::card::{self, CardData, CardEntry};
use super::qq::token::TokenCache;
use crate::webui::public::streams::PublicStream;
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

/// One channel that just started, as the group sees it.
pub struct LiveNotice {
    pub name: String,
    pub platforms: Vec<String>,
    pub title: Option<String>,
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
/// could press 「切换」 on the public page.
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
    for openid in targets {
        let result = api::send_group_text(
            &sender.http,
            &sender.api_base,
            &token,
            openid,
            &GroupMessage {
                content: &text,
                msg_id: None,
                msg_seq: 1,
            },
        )
        .await;
        if !result.ok {
            tracing::debug!(
                "QQ 群开播通知未送达 (http {}, code {:?})",
                result.http_status,
                result.code
            );
        }
    }
}

/// Answer one 「查询」 with a passive image (or the text fallback).
pub async fn answer_query(sender: &Sender, group_openid: &str, msg_id: &str) {
    let Some(token) = token(sender).await else {
        return;
    };
    let streams = match crate::webui::public::streams::query_streams().await {
        Ok(query) => query.streams,
        Err(()) => {
            reply_text(sender, &token, group_openid, msg_id, "直播列表暂时不可用").await;
            return;
        }
    };
    let (live, upcoming): (Vec<&PublicStream>, Vec<&PublicStream>) = streams
        .iter()
        .filter(|stream| !stream.is_placeholder)
        .partition(|stream| stream.status == "live");
    if live.is_empty() && upcoming.is_empty() {
        reply_text(sender, &token, group_openid, msg_id, "当前没有直播或预告").await;
        return;
    }
    let (total_live, total_upcoming) = (live.len(), upcoming.len());
    let (live, upcoming) = (
        live.into_iter().take(8).collect::<Vec<_>>(),
        upcoming.into_iter().take(8).collect::<Vec<_>>(),
    );
    if !card::available() {
        reply_text(
            sender,
            &token,
            group_openid,
            msg_id,
            &text_list(&live, &upcoming, total_live, total_upcoming),
        )
        .await;
        return;
    }
    let entries = futures_util::future::join_all(
        live.iter()
            .copied()
            .chain(upcoming.iter().copied())
            .map(|stream| card_entry(sender, stream)),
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
    let Some(png) = png else {
        reply_text(
            sender,
            &token,
            group_openid,
            msg_id,
            &text_list(&live, &upcoming, total_live, total_upcoming),
        )
        .await;
        return;
    };
    if png.len() > 5 * 1024 * 1024 {
        reply_text(
            sender,
            &token,
            group_openid,
            msg_id,
            &text_list(&live, &upcoming, total_live, total_upcoming),
        )
        .await;
        return;
    }
    let upload =
        api::upload_group_image(&sender.http, &sender.api_base, &token, group_openid, &png).await;
    let Some(file_info) = upload.file_info else {
        tracing::debug!(
            "QQ 群查询图上传失败 (http {}, code {:?})",
            upload.result.http_status,
            upload.result.code
        );
        return;
    };
    let result = api::send_group_image(
        &sender.http,
        &sender.api_base,
        &token,
        group_openid,
        &file_info,
        msg_id,
    )
    .await;
    if !result.ok {
        tracing::debug!(
            "QQ 群查询图未送达 (http {}, code {:?})",
            result.http_status,
            result.code
        );
    }
}

async fn card_entry(sender: &Sender, stream: &PublicStream) -> CardEntry {
    let (avatar, thumbnail) = tokio::join!(
        fetch_image(sender, stream.channel_photo.as_deref(), 512 * 1024),
        fetch_image(sender, stream.thumbnail.as_deref(), 2 * 1024 * 1024),
    );
    CardEntry {
        title: stream.title.clone(),
        channel_name: stream.channel_name.clone(),
        viewers: (stream.status == "live").then(|| stream.live_viewers.unwrap_or(0)),
        avatar,
        thumbnail,
    }
}

async fn reply_text(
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
        tracing::debug!(
            "QQ 群查询回复未送达 (http {}, code {:?})",
            result.http_status,
            result.code
        );
    }
}

/// The compact list both the private 「查询」 reply and the image fallback use.
pub(crate) fn text_reply(streams: &[PublicStream]) -> String {
    let (live, upcoming): (Vec<&PublicStream>, Vec<&PublicStream>) = streams
        .iter()
        .filter(|stream| !stream.is_placeholder)
        .partition(|stream| stream.status == "live");
    let (total_live, total_upcoming) = (live.len(), upcoming.len());
    let live = live.into_iter().take(8).collect::<Vec<_>>();
    let upcoming = upcoming.into_iter().take(8).collect::<Vec<_>>();
    text_list(&live, &upcoming, total_live, total_upcoming)
}

fn text_list(
    live: &[&PublicStream],
    upcoming: &[&PublicStream],
    total_live: usize,
    total_upcoming: usize,
) -> String {
    let mut text = format!("直播中 {total_live}");
    for stream in live {
        text.push('\n');
        text.push_str(&delink(&stream.title));
        text.push('（');
        text.push_str(&delink(&stream.channel_name));
        text.push('）');
        if let Some(viewers) = stream.live_viewers {
            text.push_str(&format!(" · {viewers} 观看"));
        }
    }
    if total_live > live.len() {
        text.push_str(&format!("\n另有 {} 个直播", total_live - live.len()));
    }
    text.push_str(&format!("\n预告 {total_upcoming}"));
    for stream in upcoming {
        text.push('\n');
        text.push_str(&delink(&stream.title));
        text.push('（');
        text.push_str(&delink(&stream.channel_name));
        text.push('）');
    }
    if total_upcoming > upcoming.len() {
        text.push_str(&format!(
            "\n另有 {} 个预告",
            total_upcoming - upcoming.len()
        ));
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
async fn fetch_image(sender: &Sender, url: Option<&str>, limit: usize) -> Option<Vec<u8>> {
    let url = url?;
    let response = sender
        .http
        .get(url)
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let bytes = crate::plugins::http::response_bytes_limited(response, limit)
        .await
        .ok()?;
    Some(bytes.to_vec())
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
        }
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
        };
        assert_eq!(live_text(&nico, None), "🟢 主频道 开播了");
    }

    #[test]
    fn the_text_fallback_names_the_overflow() {
        let a = stream("甲", None, "YT", false, None);
        let b = stream("乙", None, "YT", false, None);
        let text = text_list(&[&a], &[&b], 9, 12);
        assert!(text.starts_with("直播中 9"), "{text}");
        assert!(text.contains("另有 8 个直播"), "{text}");
        assert!(text.contains("预告 12"), "{text}");
        assert!(text.contains("另有 11 个预告"), "{text}");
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
}
