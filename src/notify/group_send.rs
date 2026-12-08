//! Group opening notices and 「查询」 replies, sent off the worker tick.
//!
//! Everything here is best effort: a group send never blocks the worker, the
//! relay, or the heartbeat, and a failure is only logged. Fields match the
//! public page projection, so the cards say the same thing the page shows.

use super::format::{self, delink};
use super::outbound;
use super::qq::api::{self, C2cMessage, GroupMessage, QqMode};
use super::qq::card::{self, CardData, CardEntry};
use super::qq::errors::ErrorClass;
use super::qq::token::TokenCache;
use super::sink::AttemptContext;
use crate::config::Channel;
use crate::webui::public::streams::{OnAirStream, PublicStream};
use futures_util::StreamExt;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

static QUERY_ASSEMBLY: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(1)));
// Each row fetches avatar + thumbnail concurrently: two rows mean four GETs.
const QUERY_FETCH_ROWS: usize = 2;

/// Serial fan-out pause between groups (QQ 主动消息 pacing).
pub(crate) const GROUP_SEND_GAP_SECS: u64 = 2;
/// Official 40034100 is a per-minute cap; wait one window then try once more.
const GROUP_RATE_LIMIT_WAIT_SECS: u64 = 60;

/// The QQ credentials one send needs, cloned so the task outlives the tick.
#[derive(Clone)]
pub struct Sender {
    pub http: reqwest::Client,
    pub tokens: std::sync::Arc<TokenCache>,
    pub app_id: String,
    pub secret: super::store::AppSecret,
    pub api_base: String,
    pub token_url: String,
    pub(crate) permit: Option<super::authority::Permit>,
    pub(crate) current: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    pub(crate) active: Option<super::active::ActiveMessages>,
}

impl Sender {
    pub(crate) fn is_current(&self) -> bool {
        self.permit
            .as_ref()
            .is_none_or(super::authority::Permit::is_current)
            && self.current.as_ref().is_none_or(|current| current())
    }

    pub(crate) fn with_current(mut self, current: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.current = Some(current);
        self
    }

    pub(crate) fn assistant(mut self) -> Self {
        self.permit = self.permit.map(|permit| permit.assistant());
        self
    }

    fn resources_allowed(&self) -> bool {
        self.permit
            .as_ref()
            .is_none_or(super::authority::Permit::resources_allowed)
    }
}

/// JPEG/PNG cover cap shared with the query-card thumbnail fetch.
pub(crate) const COVER_MAX: usize = 2 * 1024 * 1024;

/// One channel that just started, as the group sees it.
#[derive(Clone)]
pub struct LiveNotice {
    pub name: String,
    pub platforms: Vec<String>,
    pub title: Option<String>,
    pub thumbnail: Option<String>,
    pub start_actual: Option<String>,
    pub is_premiere: bool,
    /// The assistant's one line about this stream, shared by every group that
    /// gets the notice and the copy in the admin's private chat.
    pub(crate) comment: Option<super::sink::GuardedCaption>,
}

/// One rostered group for an opening notice. `label` is the panel name
/// (`群 1` or a display name); `openid` is only for the OpenAPI path.
#[derive(Clone)]
pub struct GroupTarget {
    pub openid: String,
    pub label: String,
}

#[derive(Default)]
pub(crate) struct LiveMaterial(tokio::sync::OnceCell<(Option<String>, Option<Vec<u8>>)>);

impl LiveMaterial {
    async fn get(
        &self,
        sender: &Sender,
        notice: &LiveNotice,
    ) -> &(Option<String>, Option<Vec<u8>>) {
        self.0
            .get_or_init(|| async {
                let command = crate::webui::public::streams::query_stream_facts()
                    .await
                    .ok()
                    .and_then(|query| {
                        switch_command(notice, &query.streams, query.owner_is_restreaming)
                    });
                let cover = fetch_image(
                    &sender.http,
                    notice
                        .thumbnail
                        .as_deref()
                        .filter(|url| format::is_public_image_url(url)),
                    COVER_MAX,
                )
                .await;
                let cover = match cover {
                    Some(bytes) => card::prepare_live_cover(bytes).await,
                    None => None,
                };
                (command, cover)
            })
            .await
    }
}

pub(crate) async fn send_live_to(
    sender: &Sender,
    target: &GroupTarget,
    notice: &LiveNotice,
    material: &LiveMaterial,
) -> Option<String> {
    if !sender.is_current() {
        return None;
    }
    let Some(token) = token(sender).await else {
        log_group_live_unsent(&notice.name, &target.label, "未能取得访问令牌");
        return None;
    };
    let (command, cover) = material.get(sender, notice).await;
    let (result, text) = deliver_group_with_retry(
        sender,
        &token,
        &target.openid,
        &GroupBody::Live(notice, command.as_deref()),
        cover.as_deref(),
    )
    .await;
    log_group_live(&notice.name, &target.label, &result);
    result.ok.then_some(text)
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
#[cfg(test)]
pub fn live_text(notice: &LiveNotice, command: Option<&str>) -> String {
    live_text_capture(notice, command).0
}

fn live_text_capture(
    notice: &LiveNotice,
    command: Option<&str>,
) -> (
    String,
    Option<super::llm::knowledge::reference_usage::Capture>,
) {
    let mut text = format!(
        "🟢 {} {}",
        delink(&notice.name),
        format::stream_opened_verb(notice.is_premiere)
    );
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
    if let Some(line) = super::format::live_started_line(notice.start_actual.as_deref(), now_secs())
    {
        text.push('\n');
        text.push_str(&line);
    }
    if let Some(command) = command {
        text.push('\n');
        text.push_str(command);
    }
    let mut references = None;
    if let Some(comment) = notice
        .comment
        .as_ref()
        .filter(|comment| (comment.current)())
    {
        let line = delink(&comment.text);
        if !line.trim().is_empty() {
            text.push_str("\n\n");
            text.push_str(line.trim());
            references = comment.references.clone();
        }
    }
    (text, references)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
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
/// Cover bytes are fetched once, fill-cropped to 16:9, then uploaded per
/// group (`file_info` is scoped to that openid). Media (`msg_type=7` +
/// caption) is preferred; text is the fallback so a cover miss still
/// delivers the notice.
///
/// Rate-limit / transient failures retry inside this task so the second
/// group is not dropped when the first burst trips 40034100. The worker
/// tick is not blocked. Each group writes one 系统日志 record after the
/// final HTTP attempt, using the same channel name the QQ copy uses
/// (`X 开播了`). Openids stay out. Successful destinations are reported
/// immediately, before another group's pacing or retries can delay history.
#[cfg(test)]
async fn send_live(
    sender: &Sender,
    targets: &[GroupTarget],
    notice: LiveNotice,
    mut on_sent: impl FnMut(&GroupTarget, &str),
) -> Vec<(String, bool)> {
    let material = LiveMaterial::default();
    let mut sent = Vec::with_capacity(targets.len());
    for (index, target) in targets.iter().enumerate() {
        wait_group_gap(index).await;
        let text = send_live_to(sender, target, &notice, &material).await;
        if let Some(text) = &text {
            on_sent(target, text);
        }
        sent.push((target.openid.clone(), text.is_some()));
    }
    sent
}

/// The line that missed its card: one short text per group, sent right after.
///
/// No cover, no command and no second card — the notice above it already had
/// the name, the title and the start time, so this is only the sentence that
/// was still being written when the card left.
pub async fn send_comment(
    sender: &Sender,
    targets: &[GroupTarget],
    name: &str,
    comment: &str,
    mut on_sent: impl FnMut(&GroupTarget, &str),
) {
    let text = delink(comment.trim());
    if text.trim().is_empty() {
        return;
    }
    let Some(token) = token(sender).await else {
        for target in targets {
            log_group_comment_unsent(name, &target.label, "未能取得访问令牌");
        }
        return;
    };
    for (index, target) in targets.iter().enumerate() {
        wait_group_gap(index).await;
        let (result, delivered) = deliver_group_with_retry(
            sender,
            &token,
            &target.openid,
            &GroupBody::Text(&text),
            None,
        )
        .await;
        if result.ok {
            on_sent(target, &delivered);
        }
        log_group_comment(name, &target.label, &result);
    }
}

pub(crate) fn log_group_comment(name: &str, group: &str, result: &api::ApiResult) {
    if result.ok {
        tracing::info!(
            "QQ 群开播评论已送达：{}（{}）",
            live_name(name),
            live_group(group)
        );
        return;
    }
    tracing::warn!(
        "QQ 群开播评论未送达：{}（{}）；{}",
        live_name(name),
        live_group(group),
        live_log_reason(result)
    );
}

fn log_group_comment_unsent(name: &str, group: &str, reason: &str) {
    tracing::warn!(
        "QQ 群开播评论未发送：{}（{}）；{}",
        live_name(name),
        live_group(group),
        reason
    );
}

pub(crate) async fn wait_group_gap(index: usize) {
    if index == 0 {
        return;
    }
    sleep_group_pace(Duration::from_secs(GROUP_SEND_GAP_SECS)).await;
}

fn group_retry_wait(class: ErrorClass, attempt: u32) -> Option<Duration> {
    match class {
        ErrorClass::RateLimited if attempt == 0 => {
            Some(Duration::from_secs(GROUP_RATE_LIMIT_WAIT_SECS))
        }
        ErrorClass::Transient if attempt < 2 => Some(Duration::from_secs(2 << attempt)),
        _ => None,
    }
}

async fn sleep_group_pace(wait: Duration) {
    #[cfg(test)]
    {
        let _ = wait;
        tokio::task::yield_now().await;
    }
    #[cfg(not(test))]
    tokio::time::sleep(wait).await;
}

enum GroupBody<'a> {
    Text(&'a str),
    Live(&'a LiveNotice, Option<&'a str>),
}

impl GroupBody<'_> {
    fn render(
        &self,
    ) -> (
        String,
        Option<super::llm::knowledge::reference_usage::Capture>,
    ) {
        match self {
            Self::Text(text) => ((*text).to_owned(), None),
            Self::Live(notice, command) => live_text_capture(notice, *command),
        }
    }
}

async fn deliver_group_with_retry(
    sender: &Sender,
    access_token: &super::qq::token::AccessToken,
    openid: &str,
    body: &GroupBody<'_>,
    cover: Option<&[u8]>,
) -> (api::ApiResult, String) {
    let mut access = access_token.clone();
    let mut reauthed = false;
    let mut attempt = 0u32;
    loop {
        let (result, text) = deliver_group(sender, &access, openid, body, cover).await;
        if result.ok || !sender.is_current() {
            return (result, text);
        }
        if result.class() == ErrorClass::NeedsReauth && !reauthed {
            reauthed = true;
            sender.tokens.invalidate(&access).await;
            match token(sender).await {
                Some(next) => {
                    access = next;
                    continue;
                }
                None => return (result, text),
            }
        }
        let Some(wait) = group_retry_wait(result.class(), attempt) else {
            return (result, text);
        };
        sleep_group_pace(wait).await;
        attempt = attempt.saturating_add(1);
    }
}

const LIVE_NAME_COLS: usize = 40;

/// 系统日志 copy that pairs with the QQ opening notice. INFO on delivery,
/// WARN on a definite miss. The group field is the roster display name.
pub(crate) fn log_group_live(name: &str, group: &str, result: &api::ApiResult) {
    if result.ok {
        tracing::info!("{}", group_live_delivered_line(name, group));
        return;
    }
    tracing::warn!(
        "{}",
        group_live_failed_line(name, group, &live_log_reason(result))
    );
}

pub(crate) fn log_group_live_unsent(name: &str, group: &str, reason: &str) {
    tracing::warn!("{}", group_live_unsent_line(name, group, reason));
}

fn live_name(name: &str) -> String {
    crate::logging::safe_text(name, LIVE_NAME_COLS)
}

fn live_group(group: &str) -> String {
    crate::logging::safe_text(group, LIVE_NAME_COLS)
}

pub(crate) fn group_live_delivered_line(name: &str, group: &str) -> String {
    format!(
        "QQ 群开播通知已送达：{}（{}）",
        live_name(name),
        live_group(group)
    )
}

pub(crate) fn group_live_failed_line(name: &str, group: &str, reason: &str) -> String {
    format!(
        "QQ 群开播通知未送达：{}（{}）；{}",
        live_name(name),
        live_group(group),
        reason
    )
}

pub(crate) fn group_live_unsent_line(name: &str, group: &str, reason: &str) -> String {
    format!(
        "QQ 群开播通知未发送：{}（{}）；{}",
        live_name(name),
        live_group(group),
        reason
    )
}

fn live_log_reason(result: &api::ApiResult) -> String {
    let label = super::qq::errors::describe_label(result.code, result.http_status);
    match result.code {
        Some(code) => format!("{label}（{code}）"),
        None if result.http_status > 0 => format!("{label}（HTTP {}）", result.http_status),
        None => label.to_string(),
    }
}

async fn deliver_group(
    sender: &Sender,
    token: &super::qq::token::AccessToken,
    openid: &str,
    body: &GroupBody<'_>,
    cover: Option<&[u8]>,
) -> (api::ApiResult, String) {
    if !sender.is_current() {
        return (api::ApiResult::not_sent(), String::new());
    }
    if let Some(bytes) = cover.filter(|_| sender.resources_allowed()) {
        let upload =
            api::upload_group_image(&sender.http, &sender.api_base, token, openid, bytes).await;
        if let Some(file_info) = upload.file_info.as_deref() {
            if !sender.is_current() {
                return (api::ApiResult::not_sent(), String::new());
            }
            let _active = match &sender.active {
                Some(active) => match active.enter(|| sender.is_current()).await {
                    Some(guard) => Some(guard),
                    None => return (api::ApiResult::not_sent(), String::new()),
                },
                None => None,
            };
            let (text, references) = body.render();
            let message = GroupMessage {
                content: &text,
                msg_id: None,
                msg_seq: 1,
            };
            let result = api::send_group_image(
                &sender.http,
                &sender.api_base,
                token,
                openid,
                file_info,
                &message,
            )
            .await;
            if let Some(active) = &sender.active {
                active.observe(now_secs(), &result);
            }
            if result.ok {
                if let Some(references) = references {
                    references.delivered(&format!("qq:{openid}"));
                }
                return (result, text);
            }
        }
    }
    if !sender.is_current() {
        return (api::ApiResult::not_sent(), String::new());
    }
    let _active = match &sender.active {
        Some(active) => match active.enter(|| sender.is_current()).await {
            Some(guard) => Some(guard),
            None => return (api::ApiResult::not_sent(), String::new()),
        },
        None => None,
    };
    let (text, references) = body.render();
    let message = GroupMessage {
        content: &text,
        msg_id: None,
        msg_seq: 1,
    };
    let result =
        api::send_group_text(&sender.http, &sender.api_base, token, openid, &message).await;
    if let Some(active) = &sender.active {
        active.observe(now_secs(), &result);
    }
    if result.ok {
        if let Some(references) = references {
            references.delivered(&format!("qq:{openid}"));
        }
    }
    (result, text)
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

enum QueryScope {
    /// Private 「查询」: the public live/upcoming list, unfiltered.
    All,
    /// Group 「查询」: only channels on 群开播通知关注列表.
    GroupWatch,
}

/// Answer one group 「查询」 with a passive image (or the text fallback).
pub(crate) async fn answer_query(sender: &Sender, group_openid: &str, ticket: &outbound::Ticket) {
    let (msg_id, seq) = (ticket.msg_id.as_str(), ticket.seq);
    match query_answer(sender, QueryScope::GroupWatch).await {
        QueryAnswer::Empty => {
            reply_passive(sender, group_openid, msg_id, seq, "当前没有直播或预告").await;
        }
        QueryAnswer::Unavailable => {
            reply_passive(sender, group_openid, msg_id, seq, "直播列表暂时不可用").await;
        }
        QueryAnswer::Text(text) => {
            reply_passive(sender, group_openid, msg_id, seq, &text).await;
        }
        QueryAnswer::Image { png, fallback } => {
            let sent = match token(sender).await {
                Some(token) => {
                    reply_group_card(sender, &token, group_openid, msg_id, seq, &png).await
                }
                None => false,
            };
            if !sent {
                reply_passive(sender, group_openid, msg_id, seq, &fallback).await;
            }
        }
    }
}

/// Answer the admin's private 「查询」 with the unfiltered public card.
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
    match query_answer(sender, QueryScope::All).await {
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

async fn query_answer(sender: &Sender, scope: QueryScope) -> QueryAnswer {
    let query = match crate::webui::public::streams::query_streams().await {
        Ok(query) => query,
        Err(()) => return QueryAnswer::Unavailable,
    };
    let restream = query.restream;
    let channels = sql_channels();
    let watched = matches!(scope, QueryScope::GroupWatch).then(group_watch_names);
    let (live, upcoming) = select_query_rows(&query.streams, &channels, watched.as_deref());
    if live.is_empty() && upcoming.is_empty() {
        return QueryAnswer::Empty;
    }
    let fallback = text_list(&live, &upcoming, &channels);
    if !card::available() || card::canvas_dimensions(live.len(), upcoming.len()).is_none() {
        return QueryAnswer::Text(fallback);
    }
    let Ok(assembly) = Arc::clone(&QUERY_ASSEMBLY).try_acquire_owned() else {
        return QueryAnswer::Text(fallback);
    };
    let assembly = Arc::new(assembly);
    let jobs = live
        .iter()
        .copied()
        .chain(upcoming.iter().copied())
        .map(|stream| {
            card_entry(
                sender,
                stream,
                restream.as_ref(),
                &channels,
                Arc::clone(&assembly),
            )
        })
        .collect::<Vec<_>>();
    let Some(mut entries) = collect_entries(jobs).await else {
        return QueryAnswer::Text(fallback);
    };
    let upcoming_entries = entries.split_off(live.len());
    let data = CardData {
        live: entries,
        upcoming: upcoming_entries,
    };
    let png = super::media::run(move || {
        let _assembly = assembly;
        card::render(&data)
    })
    .await
    .flatten();
    match png {
        Some(png) if png.len() <= 5 * 1024 * 1024 => QueryAnswer::Image { png, fallback },
        _ => QueryAnswer::Text(fallback),
    }
}

async fn collect_entries(
    jobs: Vec<impl std::future::Future<Output = Option<CardEntry>>>,
) -> Option<Vec<CardEntry>> {
    futures_util::stream::iter(jobs)
        .buffered(QUERY_FETCH_ROWS)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect()
}

async fn card_entry(
    sender: &Sender,
    stream: &PublicStream,
    restream: Option<&OnAirStream>,
    channels: &[Channel],
    assembly: Arc<tokio::sync::OwnedSemaphorePermit>,
) -> Option<CardEntry> {
    let live = stream.status == "live";
    let now = chrono::Utc::now();
    let (on_air, elapsed) = card_live_marks(stream, restream, now);
    let (avatar, thumbnail) = tokio::join!(
        fetch_image(&sender.http, stream.channel_photo.as_deref(), 512 * 1024),
        fetch_image(&sender.http, stream.thumbnail.as_deref(), COVER_MAX),
    );
    let entry = CardEntry {
        title: stream.title.clone(),
        channel_name: card_channel_name(stream, channels),
        viewers: live.then(|| stream.live_viewers.unwrap_or(0)),
        avatar,
        thumbnail,
        on_air,
        elapsed,
        scheduled: card_schedule(stream, now),
        is_premiere: stream.is_premiere,
    };
    super::media::run_admitted(move || {
        let _assembly = assembly;
        card::prepare_entry_images(entry)
    })
    .await
}

fn sql_channels() -> Vec<Channel> {
    crate::config::load_channels()
        .map(|data| data.channels)
        .unwrap_or_default()
}

fn group_watch_names() -> Vec<String> {
    crate::storage::global()
        .ok()
        .and_then(|store| super::store::load_config(&store).ok())
        .map(|(cfg, _)| {
            cfg.group_watch
                .channels
                .iter()
                .map(|channel| channel.name().trim().to_string())
                .filter(|name| !name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn select_query_rows<'a>(
    streams: &'a [PublicStream],
    channels: &[Channel],
    watched: Option<&[String]>,
) -> (Vec<&'a PublicStream>, Vec<&'a PublicStream>) {
    let mut live = Vec::new();
    let mut upcoming = Vec::new();
    for stream in streams {
        if stream.is_placeholder {
            continue;
        }
        if watched.is_some_and(|names| !stream_on_group_watch(stream, channels, names)) {
            continue;
        }
        if stream.status == "live" {
            live.push(stream);
        } else {
            upcoming.push(stream);
        }
    }
    sort_upcoming(&mut upcoming);
    (live, upcoming)
}

fn stream_on_group_watch(stream: &PublicStream, channels: &[Channel], names: &[String]) -> bool {
    names
        .iter()
        .any(|name| stream_matches_watch_name(stream, channels, name))
}

fn stream_matches_watch_name(stream: &PublicStream, channels: &[Channel], name: &str) -> bool {
    let name = name.trim();
    if name.is_empty() {
        return false;
    }
    if sql_channel_for(stream, channels).is_some_and(|channel| channel_has_name(channel, name)) {
        return true;
    }
    [
        stream.command_channel.as_deref(),
        stream.command_channel_short.as_deref(),
    ]
    .into_iter()
    .flatten()
    .any(|token| token.trim() == name)
        || holodex_has_name(&stream.channel_name, name)
}

fn holodex_has_name(holodex: &str, name: &str) -> bool {
    let holodex = holodex.trim();
    holodex == name
        || holodex
            .split_once('/')
            .is_some_and(|(left, right)| left.trim() == name || right.trim() == name)
}

fn scheduled_at(stream: &PublicStream) -> Option<chrono::DateTime<chrono::Utc>> {
    stream
        .start_scheduled
        .as_deref()
        .and_then(|start| chrono::DateTime::parse_from_rfc3339(start).ok())
        .map(|start| start.with_timezone(&chrono::Utc))
}

fn sort_upcoming(upcoming: &mut [&PublicStream]) {
    upcoming.sort_by(|a, b| match (scheduled_at(a), scheduled_at(b)) {
        (Some(left), Some(right)) => left.cmp(&right),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });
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
        .and_then(|start| card::format_scheduled_start(start, now, stream.is_premiere))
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
    seq: u32,
    png: &[u8],
) -> bool {
    if !sender.is_current() || !sender.resources_allowed() {
        return false;
    }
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
    if !sender.is_current() || !sender.resources_allowed() {
        return false;
    }
    let result = api::send_group_image(
        &sender.http,
        &sender.api_base,
        token,
        group_openid,
        &file_info,
        &GroupMessage {
            content: " ",
            msg_id: Some(msg_id),
            msg_seq: seq,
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

/// The one way this crate sends passive group text.
///
/// Everything that answers an event goes through here so the contract holds
/// everywhere: fresh token, links removed, at most `format::MAX_CHARS`
/// characters, an empty body never sent. Returns whether QQ accepted it.
pub(crate) async fn reply_passive(
    sender: &Sender,
    group_openid: &str,
    msg_id: &str,
    seq: u32,
    raw: &str,
) -> bool {
    reply_passive_tracked(sender, group_openid, msg_id, seq, format::MAX_CHARS, raw)
        .await
        .sent
}

/// What one passive reply produced.
pub(crate) struct Outcome {
    /// QQ accepted the message.
    pub sent: bool,
    /// The id QQ gave it, when the response carried one.
    pub id: Option<String>,
    /// `ext_info.ref_idx`: what a later message quoting this one carries as
    /// `ref_msg_idx`. With [`Self::id`], the only handle that lets a quote be
    /// recognised as a quote of us.
    pub ref_idx: Option<String>,
    /// The platform's code, when it refused. Fed to the outbound gate so a
    /// throttle becomes a pause instead of a faster retry.
    pub code: Option<i64>,
    /// HTTP status, 0 for a network error.
    pub http: u16,
}

impl Outcome {
    /// A mode that answered without a platform result (a C2C reply).
    pub(crate) fn bare(sent: bool) -> Self {
        Self {
            sent,
            id: None,
            ref_idx: None,
            code: None,
            http: 0,
        }
    }

    pub(crate) fn refused(code: Option<i64>, http: u16) -> Self {
        Self {
            sent: false,
            id: None,
            ref_idx: None,
            code,
            http,
        }
    }
}

/// [`reply_passive`], plus the id QQ gave the message it accepted.
pub(crate) async fn reply_passive_tracked(
    sender: &Sender,
    group_openid: &str,
    msg_id: &str,
    seq: u32,
    limit: usize,
    raw: &str,
) -> Outcome {
    let Some(token) = token(sender).await else {
        return Outcome::refused(None, 0);
    };
    let Some(text) = passive_text(raw, limit) else {
        return Outcome::refused(None, 0);
    };
    reply_group_text(sender, &token, group_openid, Some(msg_id), seq, &text).await
}

/// One active push: no inbound message to answer, so no passive window is
/// spent. The outbound gate decides when this is the only way left.
pub(crate) async fn reply_active(
    sender: &Sender,
    group_openid: &str,
    limit: usize,
    raw: &str,
) -> Outcome {
    let Some(token) = token(sender).await else {
        return Outcome::refused(None, 0);
    };
    let Some(text) = passive_text(raw, limit) else {
        return Outcome::refused(None, 0);
    };
    reply_group_text(sender, &token, group_openid, None, 0, &text).await
}

/// One passive message that carries a sticker instead of plain text.
///
/// The caption is the same sanitised body as any other reply (QQ refuses an
/// empty `content` on a media message), and the sticker is already on disk:
/// the name was resolved against the gallery manifest, so `file` here is a
/// hash name this crate wrote itself. A refused upload or send reports
/// `sent: false` and the caller falls back to plain text.
pub(crate) async fn reply_sticker(
    sender: &Sender,
    group_openid: &str,
    msg_id: &str,
    seq: u32,
    raw: &str,
    file: &str,
    bytes: &[u8],
) -> Outcome {
    let Some(token) = token(sender).await else {
        return Outcome::refused(None, 0);
    };
    let Some(text) = passive_text(raw, format::MAX_CHARS) else {
        return Outcome::refused(None, 0);
    };
    if !sender.is_current() || !sender.resources_allowed() {
        return Outcome::refused(None, 0);
    }
    let upload =
        api::upload_group_image(&sender.http, &sender.api_base, &token, group_openid, bytes).await;
    let Some(file_info) = upload.file_info.as_deref() else {
        tracing::warn!(
            "QQ 群表情包上传失败，改发文本：（http {}, code {:?}）",
            upload.result.http_status,
            upload.result.code
        );
        return Outcome::refused(upload.result.code, upload.result.http_status);
    };
    if !sender.is_current() || !sender.resources_allowed() {
        return Outcome::refused(None, 0);
    }
    let (result, ids) = api::send_group_image_tracked(
        &sender.http,
        &sender.api_base,
        &token,
        group_openid,
        file_info,
        &GroupMessage {
            content: &text,
            msg_id: Some(msg_id),
            msg_seq: seq,
        },
    )
    .await;
    if !result.ok {
        tracing::warn!(
            "QQ 群表情包未送达（{}）：（http {}, code {:?}）",
            file,
            result.http_status,
            result.code
        );
    }
    Outcome {
        sent: result.ok,
        id: ids.id,
        ref_idx: ids.ref_idx,
        code: result.code,
        http: result.http_status,
    }
}

/// The sanitised body of a passive reply, or `None` when nothing is left to
/// send. Split out so the contract is testable without a QQ round trip.
pub(crate) fn passive_text(raw: &str, limit: usize) -> Option<String> {
    let text = format::clip(&delink(raw), limit);
    (!text.trim().is_empty()).then_some(text)
}

async fn reply_group_text(
    sender: &Sender,
    token: &super::qq::token::AccessToken,
    group_openid: &str,
    msg_id: Option<&str>,
    seq: u32,
    content: &str,
) -> Outcome {
    if !sender.is_current() {
        return Outcome::refused(None, 0);
    }
    let _active = match sender.active.as_ref().filter(|_| msg_id.is_none()) {
        Some(active) => match active.enter(|| sender.is_current()).await {
            Some(guard) => Some(guard),
            None => return Outcome::refused(None, 0),
        },
        None => None,
    };
    let (result, ids) = api::send_group_text_tracked(
        &sender.http,
        &sender.api_base,
        token,
        group_openid,
        &GroupMessage {
            content,
            msg_id,
            msg_seq: seq,
        },
    )
    .await;
    if msg_id.is_none() {
        if let Some(active) = &sender.active {
            active.observe(now_secs(), &result);
        }
    }
    let ok = result.ok;
    if !ok {
        tracing::warn!(
            "QQ 群消息未送达：（http {}, code {:?}）",
            result.http_status,
            result.code
        );
    }
    Outcome {
        sent: ok,
        id: ids.id,
        ref_idx: ids.ref_idx,
        code: result.code,
        http: result.http_status,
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
    if !sender.is_current() || !sender.resources_allowed() {
        return false;
    }
    let upload = api::upload_c2c_image(&sender.http, &sender.api_base, token, openid, png).await;
    let Some(file_info) = upload.file_info else {
        tracing::warn!(
            "QQ 查询图上传失败：已改发文本（http {}, code {:?}）",
            upload.result.http_status,
            upload.result.code
        );
        return false;
    };
    if !sender.is_current() || !sender.resources_allowed() {
        return false;
    }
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
) -> bool {
    if !sender.is_current() {
        return false;
    }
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
    result.ok
}

/// One passive private reply, for the admin-chat branch of the assistant.
///
/// The same contract as [`reply_passive`] — fresh token, links removed, clipped,
/// an empty body never sent — because it is the same promise, just to one
/// person instead of a group. Returns whether QQ accepted it, which is what
/// lets the caller decide if this turn is worth remembering.
pub(crate) async fn reply_c2c_passive(
    sender: &Sender,
    openid: &str,
    msg_id: &str,
    msg_seq: u32,
    limit: usize,
    raw: &str,
    is_current: impl Fn() -> bool,
) -> bool {
    let Some(token) = token(sender).await else {
        return false;
    };
    let Some(text) = passive_text(raw, limit) else {
        return false;
    };
    if !is_current() {
        return false;
    }
    let context = AttemptContext::new("notify.llm", format!("notify.llm:{msg_id}"), "llm");
    reply_c2c_text(
        sender,
        &token,
        openid,
        msg_id,
        msg_seq,
        &text,
        &context,
        now_secs(),
    )
    .await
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
    jpeg_or_png(&bytes).then_some(bytes)
}

fn jpeg_or_png(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xD8, 0xFF]) || bytes.starts_with(b"\x89PNG")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn card_rows_keep_order_with_at_most_four_image_requests_in_progress() {
        use axum::{extract::Path, routing::get, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};

        crate::install_crypto_provider();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let batch = Arc::new(tokio::sync::Barrier::new(4));
        let app = Router::new().route(
            "/{id}",
            get({
                let active = Arc::clone(&active);
                let peak = Arc::clone(&peak);
                move |Path(id): Path<usize>| {
                    let active = Arc::clone(&active);
                    let peak = Arc::clone(&peak);
                    let batch = Arc::clone(&batch);
                    async move {
                        let count = active.fetch_add(1, Ordering::SeqCst) + 1;
                        peak.fetch_max(count, Ordering::SeqCst);
                        batch.wait().await;
                        // Later rows finish first, so unordered collection is visible.
                        tokio::time::sleep(Duration::from_millis(if id % 2 == 0 { 20 } else { 1 }))
                            .await;
                        active.fetch_sub(1, Ordering::SeqCst);
                        id.to_string()
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let http = reqwest::Client::new();
        let jobs = (0..6)
            .map(|id| {
                let http = http.clone();
                async move {
                    let url = format!("http://{address}/{id}");
                    let (avatar, thumbnail) =
                        tokio::join!(http.get(&url).send(), http.get(&url).send());
                    let avatar = avatar.unwrap().text().await.unwrap();
                    let thumbnail = thumbnail.unwrap().text().await.unwrap();
                    assert_eq!(avatar, thumbnail);
                    Some(CardEntry {
                        title: avatar,
                        ..CardEntry::default()
                    })
                }
            })
            .collect();
        let result = tokio::time::timeout(Duration::from_secs(3), collect_entries(jobs)).await;
        server.abort();
        let entries = result.unwrap().unwrap();
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.title.as_str())
                .collect::<Vec<_>>(),
            ["0", "1", "2", "3", "4", "5"]
        );
        assert_eq!(peak.load(Ordering::SeqCst), 4);
        assert_eq!(active.load(Ordering::SeqCst), 0);
    }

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
            is_premiere: false,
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
            start_actual: None,
            is_premiere: false,
            comment: None,
        }
    }

    #[test]
    fn passive_text_delinks_clips_and_refuses_empty() {
        assert_eq!(
            passive_text("普通一句话", format::MAX_CHARS).as_deref(),
            Some("普通一句话")
        );
        let linked = passive_text("看 https://example.com/abc 这个", format::MAX_CHARS).unwrap();
        assert!(!linked.contains("://"), "{linked}");
        assert!(!linked.contains("example.com"), "{linked}");
        assert_eq!(passive_text("", format::MAX_CHARS).as_deref(), None);
        assert_eq!(passive_text("   ", format::MAX_CHARS).as_deref(), None);
        let long = passive_text(&"鱼".repeat(900), format::MAX_CHARS).unwrap();
        assert_eq!(long.chars().count(), format::MAX_CHARS);
        assert!(long.ends_with('…'));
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
    fn group_live_logs_pair_the_qq_notice_without_openid() {
        let delivered = group_live_delivered_line("主频道", "群 1");
        let failed = group_live_failed_line("主频道", "测试群", "主动消息频率超限（40034100）");
        let unsent = group_live_unsent_line("主频道", "群 2", "未能取得访问令牌");
        assert_eq!(delivered, "QQ 群开播通知已送达：主频道（群 1）");
        assert_eq!(
            failed,
            "QQ 群开播通知未送达：主频道（测试群）；主动消息频率超限（40034100）"
        );
        assert_eq!(
            unsent,
            "QQ 群开播通知未发送：主频道（群 2）；未能取得访问令牌"
        );
        for line in [&delivered, &failed, &unsent] {
            assert!(!line.contains('('), "{line}");
            assert!(!line.contains(')'), "{line}");
            assert!(!line.contains('，'), "{line}");
            assert!(!line.contains('='), "{line}");
            assert!(!line.contains("group-openid"), "{line}");
        }
        let result = api::ApiResult {
            ok: false,
            http_status: 400,
            code: Some(40034100),
            trace_id: None,
        };
        assert_eq!(live_log_reason(&result), "主动消息频率超限（40034100）");
    }

    #[test]
    fn a_group_live_delivery_log_is_info_and_names_the_channel() {
        let (dispatch, logs) = crate::logging::test_capture::subscriber(tracing::Level::INFO);
        tracing::dispatcher::with_default(&dispatch, || {
            log_group_live(
                "主频道",
                "群 1",
                &api::ApiResult {
                    ok: true,
                    http_status: 200,
                    code: None,
                    trace_id: None,
                },
            );
            log_group_live(
                "主频道",
                "测试群",
                &api::ApiResult {
                    ok: false,
                    http_status: 429,
                    code: Some(40034100),
                    trace_id: None,
                },
            );
        });
        let text = logs.text();
        assert!(
            text.contains("INFO [notify]") && text.contains("QQ 群开播通知已送达：主频道（群 1）"),
            "{text}"
        );
        assert!(
            text.contains("WARN")
                && text.contains(
                    "QQ 群开播通知未送达：主频道（测试群）；主动消息频率超限（40034100）"
                ),
            "{text}"
        );
        assert!(!text.contains("openid"), "{text}");
    }

    #[test]
    fn the_assistants_line_rides_after_the_notice_and_markup_never_survives() {
        let mut with_comment = notice(&["youtube"]);
        with_comment.comment = Some(crate::notify::sink::GuardedCaption {
            references: None,
            text: "这标题一看就是要做黑暗料理".into(),
            current: Arc::new(|| true),
        });
        assert_eq!(
            live_text(&with_comment, None),
            "🟢 主频道 开播了\nYouTube · 今晚直播\n\n这标题一看就是要做黑暗料理"
        );
        // The same renderer feeds every group, so a URL a model slipped in is
        // defused here rather than left for QQ to unfurl.
        with_comment.comment = Some(crate::notify::sink::GuardedCaption {
            references: None,
            text: "看这个 https://example.test 收工".into(),
            current: Arc::new(|| true),
        });
        let text = live_text(&with_comment, None);
        assert!(!text.contains("https://example.test"), "{text}");
        assert!(text.contains("example[.]test"), "{text}");
        assert!(text.ends_with("收工"), "{text}");
        // A failed caption leaves the notice exactly as it was.
        let mut blank = notice(&["youtube"]);
        blank.comment = Some(crate::notify::sink::GuardedCaption {
            references: None,
            text: "   ".into(),
            current: Arc::new(|| true),
        });
        assert_eq!(
            live_text(&blank, None),
            "🟢 主频道 开播了\nYouTube · 今晚直播"
        );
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
            start_actual: None,
            is_premiere: false,
            comment: None,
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
    fn live_text_adds_the_actual_start_clock() {
        let mut notice = notice(&["youtube"]);
        notice.start_actual = Some("2020-01-02T04:05:00Z".into());
        assert_eq!(
            live_text(&notice, None),
            "🟢 主频道 开播了\nYouTube · 今晚直播\n开播时间：2020-01-02 12:05"
        );
    }

    #[test]
    fn live_text_uses_the_premiere_verb() {
        let mut notice = notice(&["youtube"]);
        notice.is_premiere = true;
        assert_eq!(
            live_text(&notice, None),
            "🟢 主频道 首映开始了\nYouTube · 今晚直播"
        );
        notice.is_premiere = false;
        assert_eq!(
            live_text(&notice, None),
            "🟢 主频道 开播了\nYouTube · 今晚直播"
        );
    }

    #[test]
    fn group_retry_waits_a_minute_once_on_rate_limit() {
        assert_eq!(
            group_retry_wait(ErrorClass::RateLimited, 0),
            Some(Duration::from_secs(60))
        );
        assert_eq!(group_retry_wait(ErrorClass::RateLimited, 1), None);
        assert_eq!(
            group_retry_wait(ErrorClass::Transient, 0),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            group_retry_wait(ErrorClass::Transient, 1),
            Some(Duration::from_secs(4))
        );
        assert_eq!(group_retry_wait(ErrorClass::Transient, 2), None);
        assert_eq!(group_retry_wait(ErrorClass::Undeliverable, 0), None);
        assert_eq!(group_retry_wait(ErrorClass::NeedsReauth, 0), None);
    }

    fn test_sender(mock: &crate::notify::test_support::MockQq) -> Sender {
        crate::install_crypto_provider();
        Sender {
            http: reqwest::Client::new(),
            tokens: std::sync::Arc::new(TokenCache::default()),
            app_id: "1234567890".into(),
            secret: crate::notify::store::AppSecret::new("synthetic-secret"),
            api_base: mock.base.clone(),
            token_url: mock.token_url(),
            permit: None,
            current: None,
            active: None,
        }
    }

    #[tokio::test]
    async fn a_rate_limited_group_is_retried_then_the_next_group_sends() {
        use serde_json::json;
        crate::install_crypto_provider();
        let mock = crate::notify::test_support::MockQq::start().await;
        mock.script([
            (429, json!({"code": 40034100})),
            (200, json!({"id": "g1"})),
            (200, json!({"id": "g2"})),
        ]);
        let mut delivered = Vec::new();
        send_live(
            &test_sender(&mock),
            &[
                GroupTarget {
                    openid: "g-a".into(),
                    label: "群 1".into(),
                },
                GroupTarget {
                    openid: "g-b".into(),
                    label: "群 2".into(),
                },
            ],
            notice(&["youtube"]),
            |target, text| delivered.push((target.openid.clone(), text.to_string())),
        )
        .await;
        let messages = mock.messages();
        let ids: Vec<_> = messages.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, ["g-a", "g-a", "g-b"]);
        assert_eq!(
            delivered.len(),
            2,
            "one callback per successful destination"
        );
        assert_eq!(delivered[0].0, "g-a");
        assert_eq!(delivered[0].1, messages[1].1["content"]);
        assert_eq!(delivered[1].0, "g-b");
        assert_eq!(delivered[1].1, messages[2].1["content"]);
    }

    #[tokio::test]
    async fn revoked_caption_is_removed_after_upload_and_before_next_retry() {
        use serde_json::json;
        use std::sync::atomic::{AtomicBool, Ordering};

        let mock = crate::notify::test_support::MockQq::start().await;
        mock.script([
            (200, json!({"file_info":"synthetic-cover"})),
            (500, json!({})),
            (429, json!({"code":40034100})),
            (200, json!({"file_info":"synthetic-cover"})),
            (200, json!({"id":"sent"})),
        ]);
        let gate = mock.hold_next_message();
        let current = Arc::new(AtomicBool::new(true));
        let capture = Arc::clone(&current);
        let mut opening = notice(&["youtube"]);
        opening.comment = Some(crate::notify::sink::GuardedCaption {
            references: None,
            text: "已撤回的附句".into(),
            current: Arc::new(move || capture.load(Ordering::Acquire)),
        });
        assert!(live_text(&opening, None).contains("已撤回的附句"));
        let sender = test_sender(&mock);
        let send = tokio::spawn(async move {
            let token = token(&sender).await.unwrap();
            let mut cover = std::io::Cursor::new(Vec::new());
            image::DynamicImage::new_rgb8(2, 2)
                .write_to(&mut cover, image::ImageFormat::Png)
                .unwrap();
            deliver_group_with_retry(
                &sender,
                &token,
                "g-a",
                &GroupBody::Live(&opening, None),
                Some(cover.get_ref()),
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(5), gate.entered.notified())
            .await
            .unwrap();
        current.store(false, Ordering::Release);
        gate.release.notify_one();
        let (result, text) = send.await.unwrap();
        assert!(result.ok);
        assert_eq!(text, "🟢 主频道 开播了\nYouTube · 今晚直播");
        let messages = mock.messages();
        for (_, body) in &messages {
            if let Some(content) = body.get("content") {
                assert_eq!(content, &text);
            }
        }
        assert_eq!(messages.len(), 5);
    }

    #[tokio::test]
    async fn an_undeliverable_group_is_not_retried() {
        use serde_json::json;
        crate::install_crypto_provider();
        let mock = crate::notify::test_support::MockQq::start().await;
        mock.script([(400, json!({"code": 40034101}))]);
        send_live(
            &test_sender(&mock),
            &[GroupTarget {
                openid: "g-a".into(),
                label: "群 1".into(),
            }],
            notice(&["youtube"]),
            |_, _| panic!("a refused notice must not enter history"),
        )
        .await;
        assert_eq!(mock.messages().len(), 1);
    }

    #[tokio::test]
    async fn comment_success_is_reported_before_the_next_group_retries() {
        use serde_json::json;
        let mock = crate::notify::test_support::MockQq::start().await;
        mock.script([
            (200, json!({"id": "g1"})),
            (429, json!({"code": 40034100})),
            (200, json!({"id": "g2"})),
        ]);
        let mut delivered = Vec::new();
        send_comment(
            &test_sender(&mock),
            &[
                GroupTarget {
                    openid: "g-a".into(),
                    label: "群 1".into(),
                },
                GroupTarget {
                    openid: "g-b".into(),
                    label: "群 2".into(),
                },
            ],
            "主频道",
            "  看这个 https://example.test 收工  ",
            |target, text| {
                let messages = mock.messages();
                assert_eq!(messages.len(), if target.openid == "g-a" { 1 } else { 3 });
                assert_eq!(text, messages.last().unwrap().1["content"]);
                assert!(!text.contains("https://"));
                delivered.push(target.openid.clone());
            },
        )
        .await;
        assert_eq!(delivered, ["g-a", "g-b"]);
    }

    #[tokio::test]
    async fn empty_failed_and_unsent_comments_do_not_report_success() {
        use serde_json::json;
        let mock = crate::notify::test_support::MockQq::start().await;
        let sender = test_sender(&mock);
        let targets = [GroupTarget {
            openid: "g-a".into(),
            label: "群 1".into(),
        }];
        send_comment(&sender, &targets, "主频道", " \n ", |_, _| {
            panic!("empty content must not enter history")
        })
        .await;
        assert!(mock.messages().is_empty());
        assert_eq!(mock.state.lock().unwrap().token_calls, 0);

        mock.script([(400, json!({"code": 40034101}))]);
        send_comment(&sender, &targets, "主频道", "没发出去", |_, _| {
            panic!("a refused comment must not enter history")
        })
        .await;
        assert_eq!(mock.messages().len(), 1);

        mock.state.lock().unwrap().token_reply = Some((400, json!({"code": 40013})));
        send_comment(
            &test_sender(&mock),
            &targets,
            "主频道",
            "未发送",
            |_, _| panic!("a token failure must not enter history"),
        )
        .await;
        assert_eq!(mock.messages().len(), 1);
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
    fn group_query_keeps_only_watched_channels() {
        let channels = vec![
            sql_channel("猫汰つな", &["tsuna", "红猫"]),
            sql_channel("夜祢ニウ", &["niu"]),
        ];
        let mut watched_live = stream("猫汰つな / Nekota Tsuna", Some("tsuna"), "YT", true, None);
        watched_live.title = "红猫直播".into();
        let mut watched_upcoming = stream("夜祢ニウ / yozunā niu", Some("niu"), "YT", false, None);
        watched_upcoming.status = "upcoming".into();
        watched_upcoming.title = "ニウ预告".into();
        let mut other = stream("其他频道", Some("其他频道"), "YT", true, None);
        other.title = "不在名单".into();
        let mut placeholder = stream("猫汰つな / Nekota Tsuna", Some("tsuna"), "YT", false, None);
        placeholder.is_placeholder = true;
        placeholder.title = "占位".into();
        let rows = [other, watched_upcoming, placeholder, watched_live];
        let names = vec!["猫汰つな".into(), "夜祢ニウ".into()];
        let (live, upcoming) = select_query_rows(&rows, &channels, Some(&names));
        assert_eq!(
            live.iter()
                .map(|stream| stream.title.as_str())
                .collect::<Vec<_>>(),
            ["红猫直播"]
        );
        assert_eq!(
            upcoming
                .iter()
                .map(|stream| stream.title.as_str())
                .collect::<Vec<_>>(),
            ["ニウ预告"]
        );
        let (all_live, _) = select_query_rows(&rows, &channels, None);
        assert_eq!(all_live.len(), 2);
        let (empty_live, empty_upcoming) = select_query_rows(&rows, &channels, Some(&[]));
        assert!(empty_live.is_empty());
        assert!(empty_upcoming.is_empty());
    }

    #[test]
    fn upcoming_query_rows_are_soonest_first() {
        let mut later_utc = stream("晚场", Some("晚场"), "YT", false, None);
        later_utc.status = "upcoming".into();
        later_utc.title = "晚".into();
        later_utc.start_scheduled = Some("2026-10-26T06:00:00Z".into());
        let mut sooner_offset = stream("早场", Some("早场"), "YT", false, None);
        sooner_offset.status = "upcoming".into();
        sooner_offset.title = "早".into();
        sooner_offset.start_scheduled = Some("2026-10-26T13:00:00+08:00".into());
        let mut missing = stream("未定", Some("未定"), "YT", false, None);
        missing.status = "upcoming".into();
        missing.title = "未定".into();
        let mut live = stream("直播", Some("直播"), "YT", true, None);
        live.title = "直播".into();
        live.start_scheduled = Some("2026-10-26T01:00:00Z".into());
        let rows = [later_utc, missing, live, sooner_offset];
        let (live_rows, upcoming) = select_query_rows(&rows, &[], None);
        assert_eq!(
            live_rows
                .iter()
                .map(|stream| stream.title.as_str())
                .collect::<Vec<_>>(),
            ["直播"]
        );
        assert_eq!(
            upcoming
                .iter()
                .map(|stream| stream.title.as_str())
                .collect::<Vec<_>>(),
            ["早", "晚", "未定"]
        );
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
