//! QQ gateway session (design §7, research §6).
//!
//! Runs only on the gateway-owning node (the execution primary) while
//! `keep_online` is on or a bind window is open. It reports what it sees to
//! the worker over a channel; it never sends a message itself. Reconnect
//! backoff lives in this task, not in the worker loop.

use super::rich_message::{self, RichContent};
use super::token::{AccessToken, TokenCache};
use crate::notify::format::MAX_CHARS;
use futures_util::{SinkExt, StreamExt};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;

/// GROUP_AND_C2C_EVENT: C2C_MESSAGE_CREATE, FRIEND_ADD, C2C_MSG_REJECT/RECEIVE.
pub const INTENTS: u64 = 1 << 25;
const MAX_BACKOFF: Duration = Duration::from_secs(300);
const MAX_FRAME_BYTES: usize = 64 * 1024;

/// One `attachments[]` entry of a group message. `url` carries a short-lived
/// `rkey`; it is fetched by us and handed to no third party, and it never
/// reaches a log (see the manual `Debug`).
#[derive(Clone, PartialEq, Eq)]
pub struct Attachment {
    pub content_type: String,
    pub url: String,
    /// QQ's own transcription of a voice message (`asr_refer_text`). It is user
    /// speech, so it never reaches a log: the manual `Debug` below leaves it out.
    pub asr: Option<String>,
}

impl std::fmt::Debug for Attachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Attachment")
            .field("content_type", &self.content_type)
            .field("url", &"<set>")
            .finish()
    }
}

impl Attachment {
    /// Compatibility projection for a simple quote. RichContent retains all
    /// bounded sources; only one image is actually processed per turn.
    fn first(data: &serde_json::Value) -> Option<Self> {
        let all = data.get("attachments")?.as_array()?;
        // One attachment is all a turn can carry, so say so when the platform
        // sent more: a silently dropped second image looks like the bot being
        // blind to it.
        if all.len() > 1 {
            tracing::info!("[notify] 一条消息带了 {} 个附件，只处理第一个", all.len());
        }
        let entry = all.first()?;
        Some(Self {
            content_type: text(entry, "content_type")?,
            url: text(entry, "url")?,
            asr: text(entry, "asr_refer_text")
                .map(|spoken| spoken.trim().to_string())
                .filter(|spoken| !spoken.is_empty()),
        })
    }

    /// Whether this is one of the two formats people save stickers in.
    ///
    /// The platform carries no "this is a sticker" flag, so the format is the
    /// only signal there is: a phone camera never produces gif or webp.
    pub fn is_sticker(&self) -> bool {
        let kind = self.content_type.to_ascii_lowercase();
        kind == "image/gif" || kind == "image/webp"
    }

    /// Whether this looks like an image we could hand to a vision model.
    pub fn is_image(&self) -> bool {
        self.content_type.starts_with("image/")
    }

    /// A voice message. QQ reports it as `voice`; some clients send `audio/*`.
    pub fn is_voice(&self) -> bool {
        self.content_type == "voice" || self.content_type.starts_with("audio/")
    }
}

/// QQ's `message_type` for a message that quotes another one.
const MSG_TYPE_QUOTE: i64 = 103;

/// The message a group line quotes, as QQ pushed it.
///
/// QQ has no `reply` object: a quote is `message_type` 103, with the quoted
/// message itself in `msg_elements[0]` and its index in `msg_elements[0].msg_idx`
/// or as `ref_msg_idx=…` in `message_scene.ext`. That index is the
/// `ext_info.ref_idx` the send response gave the quoted message, which is how
/// a quote of the bot is recognised. Text is user speech: the manual `Debug`
/// leaves it out.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Quote {
    /// Every handle the frame gave for the quoted message, deduplicated.
    pub ids: Vec<String>,
    /// The quoted message's raw text, capped like [`content_of`].
    pub content: String,
    /// Its first attachment, usable only with the matching quoted handle.
    pub attachment: Option<Attachment>,
}

impl std::fmt::Debug for Quote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Quote")
            .field("ids", &"[redacted]")
            .field("content", &"[redacted]")
            .field("attachment", &self.attachment)
            .finish()
    }
}

impl Quote {
    /// `None` when the frame quotes nothing, or quotes something QQ gave us no
    /// handle on at all.
    fn of(data: &serde_json::Value, rich: Option<&RichContent>) -> Option<Self> {
        let element = data
            .get("msg_elements")
            .and_then(|elements| elements.as_array())
            .and_then(|elements| elements.first());
        let quoted =
            data.get("message_type").and_then(|kind| kind.as_i64()) == Some(MSG_TYPE_QUOTE);
        let mut ids = Vec::new();
        let mut keep = |id: Option<String>| {
            if let Some(id) = id.filter(|id| !ids.contains(id)) {
                ids.push(id);
            }
        };
        if quoted {
            keep(element.and_then(|element| text(element, "msg_idx")));
        }
        keep(scene_ext(data, "ref_msg_idx"));
        keep(
            data.get("message_reference")
                .and_then(|reference| text(reference, "message_id")),
        );
        let simple = rich.is_none_or(RichContent::is_simple_quote);
        let (content, attachment) = match element.filter(|_| quoted && simple) {
            Some(element) => (
                rich.and_then(|rich| rich.entries().get(1)).map_or_else(
                    || content_of(element),
                    |entry| crate::notify::format::clip(&entry.text, MAX_CHARS),
                ),
                Attachment::first(element),
            ),
            None => (String::new(), None),
        };
        if ids.is_empty() && content.trim().is_empty() && attachment.is_none() {
            return None;
        }
        Some(Self {
            ids,
            content,
            attachment,
        })
    }
}

/// One `key=value` entry of `message_scene.ext`.
fn scene_ext(data: &serde_json::Value, key: &str) -> Option<String> {
    data.get("message_scene")?
        .get("ext")?
        .as_array()?
        .iter()
        .filter_map(|entry| entry.as_str())
        .filter_map(|entry| entry.split_once('='))
        .find(|(name, _)| name.trim() == key)
        .map(|(_, value)| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Opaque local-only routing proof carried through the gateway queue.
/// Public event consumers cannot manufacture or inspect a worker admission.
#[derive(Clone, PartialEq, Eq)]
pub struct JudgedRoute {
    pub(crate) purpose: crate::notify::llm::decide::Purpose,
    pub(crate) sampling: crate::notify::llm::decide::Sampling,
    pub(crate) permit: crate::notify::authority::Permit,
    pub(crate) trigger: crate::notify::llm::Trigger,
    pub(crate) usage_context: crate::ai_usage::UsageContext,
}

/// `Debug` is manual: openids and message text (which may be the pairing
/// code) never reach a log or panic message.
#[derive(Clone, PartialEq, Eq)]
pub enum GatewayEvent {
    Ready,
    Closed {
        reason: String,
        /// Reconnecting cannot help (4013/4014/4914/4915, bad credentials);
        /// the task ended.
        fatal: bool,
        /// The AppID/AppSecret were rejected (token business code 100016,
        /// 100007 or 10004, or two 4004 closes in a row before READY). The
        /// worker sets `bad_credentials` and keeps the gateway down until the
        /// credentials are saved again.
        bad_credentials: bool,
    },
    /// C2C_MESSAGE_CREATE. `content` is the raw text (only matched against a
    /// pairing code, never logged above debug).
    C2c {
        openid: String,
        msg_id: String,
        content: String,
        rich: Option<Arc<RichContent>>,
        /// `attachments[0]`, if any. The admin may answer by voice.
        attachment: Option<Attachment>,
        at: u64,
    },
    FriendAdd {
        openid: String,
        event_id: Option<String>,
        at: u64,
    },
    /// C2C_MSG_RECEIVE (true) / C2C_MSG_REJECT (false): the admin toggled
    /// active messages.
    ActiveMessages {
        /// Whose toggle it is; only the admin's counts.
        openid: Option<String>,
        accepted: bool,
        at: u64,
    },
    /// GROUP_ADD_ROBOT / GROUP_MSG_RECEIVE: the bot is in the group and may
    /// post there (discovery only, never a send trigger by itself).
    GroupJoined {
        openid: String,
        at: u64,
    },
    /// The decision model read an unaddressed line and said it is worth an
    /// answer. Not a wire event: the worker writes it to its own queue so the
    /// judgement runs off the event loop and a slow judge cannot stall a group.
    Judged {
        openid: String,
        msg_id: String,
        author: Option<String>,
        content: String,
        rich: Option<Arc<RichContent>>,
        attachment: Option<Attachment>,
        image: Option<crate::notify::llm::visual::Source>,
        /// The judge's suggestion for how to answer, when its wire shape could
        /// produce one. Carried with the verdict rather than re-asked, so the
        /// decision and the reply see the same room.
        brief: Option<crate::notify::llm::brief::Brief>,
        /// Judge call was on a Force-Jev / post_bot / inflight arm: reply prompt
        /// gets the force 【怎么聊】 line.
        force_followup: bool,
        route: JudgedRoute,
        at: u64,
    },
    /// GROUP_DEL_ROBOT: the bot was removed or the group stopped accepting.
    GroupLeft {
        openid: String,
        at: u64,
    },
    /// GROUP_MSG_REJECT: the group switched active messages off.
    GroupRejected {
        openid: String,
        at: u64,
    },
    /// GROUP_AT_MESSAGE_CREATE: someone @-ed the bot in a group.
    GroupAt {
        openid: String,
        msg_id: String,
        /// `author.member_openid`: who spoke. Hashed into a member key before
        /// it is stored or logged; `None` when the frame omits it, and then no
        /// profile is read or written for this turn.
        author: Option<String>,
        observed_name: Option<crate::notify::llm::memory::ObservedName>,
        /// Proven current-author text; shared/card text is kept in `rich`.
        content: String,
        rich: Option<Arc<RichContent>>,
        /// First current-author attachment; all retained sources are in `rich`.
        /// URLs are fetched locally and never forwarded to a relay.
        attachment: Option<Attachment>,
        /// The message this one quotes. QQ adds the `@` of the quoted author by
        /// default, so a quote of the bot usually arrives here.
        quote: Option<Quote>,
        at: u64,
    },
    /// GROUP_MESSAGE_CREATE: any message in a group whose owner widened the
    /// range (see the panel's 自动搭话 switch). Parsed, never answered here:
    /// whether it is worth a reply is the orchestrator's decision.
    GroupMessage {
        openid: String,
        msg_id: String,
        /// `author.member_openid`, same rule as [`GatewayEvent::GroupAt`].
        author: Option<String>,
        observed_name: Option<crate::notify::llm::memory::ObservedName>,
        /// Raw text, same rule as [`GatewayEvent::GroupAt`].
        content: String,
        rich: Option<Arc<RichContent>>,
        /// `author.bot`: our own messages and other bots'. Dropped at the
        /// worker's door, before any matching.
        author_bot: bool,
        /// The message this one quotes. A quote of our own message is the
        /// second way to get a reply without an `@`.
        quote: Option<Quote>,
        /// `attachments[0]`: a picture or a voice note in a full message. Only
        /// used once the message is known to address the bot.
        attachment: Option<Attachment>,
        /// `mentions[].is_you`: the server itself says this message mentions
        /// the bot. Checked here because `content` may carry no alias text at
        /// all — the member typed `@` and the name never left their client.
        mentions_bot: bool,
        at: u64,
    },
}

impl std::fmt::Debug for GatewayEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const REDACTED: &str = "[redacted]";
        match self {
            Self::Ready => f.write_str("Ready"),
            Self::Closed {
                reason,
                fatal,
                bad_credentials,
            } => f
                .debug_struct("Closed")
                .field("reason", reason)
                .field("fatal", fatal)
                .field("bad_credentials", bad_credentials)
                .finish(),
            Self::C2c {
                openid: _,
                msg_id,
                content: _,
                rich: _,
                attachment: _,
                at,
            } => f
                .debug_struct("C2c")
                .field("openid", &REDACTED)
                .field("msg_id", msg_id)
                .field("content", &REDACTED)
                .field("at", at)
                .finish(),
            Self::FriendAdd {
                openid: _,
                event_id,
                at,
            } => f
                .debug_struct("FriendAdd")
                .field("openid", &REDACTED)
                .field("event_id", event_id)
                .field("at", at)
                .finish(),
            Self::ActiveMessages {
                openid,
                accepted,
                at,
            } => f
                .debug_struct("ActiveMessages")
                .field("openid", &openid.as_ref().map(|_| REDACTED))
                .field("accepted", accepted)
                .field("at", at)
                .finish(),
            Self::GroupJoined { openid: _, at } => f
                .debug_struct("GroupJoined")
                .field("group", &REDACTED)
                .field("at", at)
                .finish(),
            Self::GroupLeft { openid: _, at } => f
                .debug_struct("GroupLeft")
                .field("group", &REDACTED)
                .field("at", at)
                .finish(),
            Self::GroupRejected { openid: _, at } => f
                .debug_struct("GroupRejected")
                .field("group", &REDACTED)
                .field("at", at)
                .finish(),
            Self::GroupAt {
                openid: _,
                msg_id,
                author,
                observed_name: _,
                content: _,
                rich: _,
                attachment,
                quote,
                at,
            } => f
                .debug_struct("GroupAt")
                .field("group", &REDACTED)
                .field("msg_id", msg_id)
                .field("author", &author.as_ref().map(|_| REDACTED))
                .field("content", &REDACTED)
                .field("attachment", &attachment)
                .field("quote", quote)
                .field("at", at)
                .finish(),
            Self::GroupMessage {
                openid: _,
                msg_id,
                author,
                observed_name: _,
                content: _,
                rich: _,
                author_bot,
                quote,
                attachment,
                mentions_bot,
                at,
            } => f
                .debug_struct("GroupMessage")
                .field("group", &REDACTED)
                .field("msg_id", msg_id)
                .field("author", &author.as_ref().map(|_| REDACTED))
                .field("content", &REDACTED)
                .field("author_bot", author_bot)
                // A quoted id is an id, not a secret: it is already logged
                // beside the message that answered it. The quoted text is not.
                .field("quote", quote)
                .field("attachment", &attachment)
                .field("mentions_bot", mentions_bot)
                .field("at", at)
                .finish(),
            Self::Judged {
                openid: _,
                msg_id,
                author,
                content: _,
                rich: _,
                attachment,
                brief,
                image: _,
                force_followup,
                route,
                at,
            } => f
                .debug_struct("Judged")
                .field("group", &REDACTED)
                .field("msg_id", msg_id)
                .field("author", &author.as_ref().map(|_| REDACTED))
                .field("content", &REDACTED)
                .field("attachment", &attachment)
                // The brief is model text: log whether it exists, not what it says.
                .field("brief", &brief.is_some())
                .field("force_followup", force_followup)
                .field("purpose", &route.purpose)
                .field("trigger", &route.trigger)
                .field("at", at)
                .finish(),
        }
    }
}

/// Message text, capped at the same window a rendered alert may use. A
/// longer message is cut rather than refused: the head is what the model
/// actually answers about.
fn content_of(data: &serde_json::Value) -> String {
    let raw = data
        .get("content")
        .and_then(|c| c.as_str())
        .unwrap_or_default();
    let mut out: String = raw.chars().take(MAX_CHARS).collect();
    if raw.chars().count() > MAX_CHARS {
        out.pop();
        out.push('…');
    }
    out
}

fn text(value: &serde_json::Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

/// `author.member_openid`: who spoke in a group.
///
/// Kept as `Option` rather than defaulted to an empty string: an openid is the
/// only thing a member profile is keyed by, and hashing a placeholder would
/// give every anonymous message the same profile.
fn member_of(data: &serde_json::Value) -> Option<String> {
    data.get("author")
        .and_then(|author| author.get("member_openid"))
        .and_then(|id| id.as_str())
        .filter(|id| !id.is_empty())
        .map(str::to_string)
}

fn observed_name(
    data: &serde_json::Value,
    at: u64,
) -> Option<crate::notify::llm::memory::ObservedName> {
    use crate::notify::llm::memory::{names::NameSource, ObservedName};
    let author = data.get("author")?;
    let identity = member_of(data)?;
    [
        ("card", NameSource::QqCard),
        ("nickname", NameSource::QqNickname),
        ("username", NameSource::QqUsername),
        ("name", NameSource::QqName),
    ]
    .into_iter()
    .filter_map(|(field, source)| {
        let value = author.get(field)?.as_str()?;
        if value.contains(&identity) {
            return None;
        }
        ObservedName::new(value, source, at)
    })
    .next()
}

/// Whether the server-marked mention list says one of the mentions is the bot.
///
/// QQ fills `mentions[].is_you` only on some payloads; when it does, it is the
/// most reliable signal there is, and it costs no app id.
fn mentions_bot(data: &serde_json::Value) -> bool {
    data.get("mentions")
        .and_then(|mentions| mentions.as_array())
        .is_some_and(|mentions| {
            mentions.iter().any(|mention| {
                mention
                    .get("is_you")
                    .and_then(|you| you.as_bool())
                    .unwrap_or(false)
            })
        })
}

/// Only a proven current-author attachment participates in command ASR and
/// automatic image selection. Forwarded/card media remain explicit sources.
fn current_attachment(normalized: &rich_message::Normalized) -> Option<Attachment> {
    normalized
        .rich
        .as_ref()?
        .entries()
        .iter()
        .filter(|entry| entry.authored)
        .flat_map(|entry| &entry.sources)
        .find_map(|source| source.attachment().cloned())
}

/// Parse one dispatch (`op` 0) payload. Pure, for tests.
pub fn parse_dispatch(kind: &str, data: &serde_json::Value, now: u64) -> Option<GatewayEvent> {
    match kind {
        "READY" | "RESUMED" => Some(GatewayEvent::Ready),
        "C2C_MESSAGE_CREATE" => {
            let openid = data
                .get("author")
                .and_then(|author| text(author, "user_openid"))?;
            let normalized = rich_message::normalize(data);
            Some(GatewayEvent::C2c {
                openid,
                msg_id: text(data, "id")?,
                attachment: current_attachment(&normalized),
                content: normalized.authored_text,
                rich: normalized.rich,
                at: now,
            })
        }
        "FRIEND_ADD" => Some(GatewayEvent::FriendAdd {
            openid: text(data, "openid")?,
            event_id: None,
            at: now,
        }),
        "C2C_MSG_RECEIVE" => Some(GatewayEvent::ActiveMessages {
            openid: text(data, "openid"),
            accepted: true,
            at: now,
        }),
        "C2C_MSG_REJECT" => Some(GatewayEvent::ActiveMessages {
            openid: text(data, "openid"),
            accepted: false,
            at: now,
        }),
        // Group events share the C2C intent. `group_openid` is the only id
        // the OpenAPI accepts for group calls; it can be learned here only.
        "GROUP_ADD_ROBOT" | "GROUP_MSG_RECEIVE" => Some(GatewayEvent::GroupJoined {
            openid: text(data, "group_openid")?,
            at: now,
        }),
        "GROUP_DEL_ROBOT" => Some(GatewayEvent::GroupLeft {
            openid: text(data, "group_openid")?,
            at: now,
        }),
        "GROUP_MSG_REJECT" => Some(GatewayEvent::GroupRejected {
            openid: text(data, "group_openid")?,
            at: now,
        }),
        "GROUP_AT_MESSAGE_CREATE" => {
            let normalized = rich_message::normalize(data);
            let author_bot = data
                .get("author")
                .and_then(|author| author.get("bot"))
                .and_then(|bot| bot.as_bool())
                .unwrap_or(false);
            Some(GatewayEvent::GroupAt {
                openid: text(data, "group_openid")?,
                msg_id: text(data, "id")?,
                author: (!author_bot).then(|| member_of(data)).flatten(),
                observed_name: (!author_bot).then(|| observed_name(data, now)).flatten(),
                attachment: current_attachment(&normalized),
                quote: Quote::of(data, normalized.rich.as_deref()),
                content: normalized.authored_text,
                rich: normalized.rich,
                at: now,
            })
        }
        // Delivered once the group's owner widens the message range. Routing
        // still depends on outer sender/mention facts and authored text only.
        "GROUP_MESSAGE_CREATE" => {
            let normalized = rich_message::normalize(data);
            Some(GatewayEvent::GroupMessage {
                openid: text(data, "group_openid")?,
                msg_id: text(data, "id")?,
                author: member_of(data),
                observed_name: observed_name(data, now),
                attachment: current_attachment(&normalized),
                mentions_bot: mentions_bot(data),
                quote: Quote::of(data, normalized.rich.as_deref()),
                content: normalized.authored_text,
                rich: normalized.rich,
                author_bot: data
                    .get("author")
                    .and_then(|author| author.get("bot"))
                    .and_then(|bot| bot.as_bool())
                    .unwrap_or(false),
                at: now,
            })
        }
        _ => None,
    }
}

/// Parse a raw gateway frame into `(op, seq, event)` plus the hello interval.
pub struct Frame {
    pub op: i64,
    pub seq: Option<u64>,
    pub event: Option<GatewayEvent>,
    pub heartbeat_ms: Option<u64>,
    pub session_id: Option<String>,
    /// Top-level dispatch `id`, for de-duplicating replayed events.
    pub dispatch_id: Option<String>,
}

pub fn parse_frame(raw: &str, now: u64) -> Option<Frame> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let op = value.get("op")?.as_i64()?;
    let seq = value.get("s").and_then(|s| s.as_u64());
    let data = value.get("d").cloned().unwrap_or_default();
    let kind = value.get("t").and_then(|t| t.as_str()).unwrap_or_default();
    let mut event = (op == 0)
        .then(|| parse_dispatch(kind, &data, now))
        .flatten();
    // FRIEND_ADD replies need the dispatch id.
    if let Some(GatewayEvent::FriendAdd { event_id, .. }) = event.as_mut() {
        *event_id = text(&value, "id");
    }
    Some(Frame {
        op,
        seq,
        event,
        heartbeat_ms: (op == 10)
            .then(|| data.get("heartbeat_interval").and_then(|h| h.as_u64()))
            .flatten(),
        session_id: (kind == "READY")
            .then(|| text(&data, "session_id"))
            .flatten(),
        dispatch_id: (op == 0).then(|| text(&value, "id")).flatten(),
    })
}

pub struct GatewayParams {
    pub http: reqwest::Client,
    pub tokens: Arc<TokenCache>,
    pub api_base: String,
    pub token_url: String,
    pub app_id: String,
    pub secret: crate::notify::store::AppSecret,
    /// Hello after connect, and READY/RESUMED after identify, must arrive
    /// within this long.
    pub handshake_timeout: Duration,
    /// First reconnect delay; doubles up to 5 minutes.
    pub initial_backoff: Duration,
    /// Cap on the extra wait after a throttled token fetch (100001);
    /// `TOKEN_THROTTLE_BACKOFF` in production, short in tests.
    pub throttle_backoff: Duration,
}

impl GatewayParams {
    pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
    pub const INITIAL_BACKOFF: Duration = Duration::from_secs(2);
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// What to do after a session ends (QQ gateway close codes, research §6).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// Network error, 4009, op 7: resume the session if we have one.
    Resume,
    /// 4006/4007/4008/4900–4913, op 9: the session is dead, identify anew.
    Reidentify,
    /// 4004 or an OpenAPI authentication refusal: fetch a new token and identify.
    ReauthReidentify,
    /// 4013/4014 (no C2C intent), 4914 (bot offline), 4915 (banned):
    /// reconnecting cannot help. Stop and show the reason.
    Fatal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ended {
    pub next: Next,
    pub reason: String,
    pub bad_credentials: bool,
    /// READY/RESUMED was seen in this session.
    pub ready: bool,
    /// Only a WebSocket 4004 counts toward the bad-credentials latch. An
    /// HTTP token refusal during discovery is retried with backoff.
    gateway_auth_rejected: bool,
    /// Wait at least this long before the next attempt (token 100001).
    pub min_backoff: Option<Duration>,
}

impl Ended {
    fn new(next: Next, reason: impl Into<String>) -> Self {
        Self {
            next,
            reason: reason.into(),
            bad_credentials: false,
            ready: false,
            gateway_auth_rejected: false,
            min_backoff: None,
        }
    }

    fn bad_credentials(reason: impl Into<String>) -> Self {
        Self {
            bad_credentials: true,
            ..Self::new(Next::Fatal, reason)
        }
    }

    fn after_ready(mut self, ready: bool) -> Self {
        self.ready = ready;
        self
    }
}

/// Token fetches answered 100001 (too frequent) wait at least this long.
pub const TOKEN_THROTTLE_BACKOFF: Duration = Duration::from_secs(60);

fn is_bad_credential(code: Option<i64>) -> bool {
    code.is_some_and(|code| super::BAD_CREDENTIAL_CODES.contains(&code))
}

/// What a failed token (or gateway-URL) request means for the session.
fn token_failure(http_status: u16, code: Option<i64>, reason: String) -> Ended {
    if is_bad_credential(code) {
        Ended::bad_credentials(reason)
    } else if code == Some(100001) {
        Ended {
            min_backoff: Some(TOKEN_THROTTLE_BACKOFF),
            ..Ended::new(Next::Resume, reason)
        }
    } else if super::errors::classify(http_status, code) == super::errors::ErrorClass::NeedsReauth {
        Ended::new(Next::ReauthReidentify, reason)
    } else {
        Ended::new(Next::Resume, reason)
    }
}

/// Two 4004 closes in a row before READY, the second on a freshly fetched
/// token: the credentials do not work for the gateway.
pub const AUTH_REJECTIONS_FATAL: u8 = 2;

/// Map a close code to the next step.
pub fn classify_close(code: u16) -> Ended {
    match code {
        4004 => Ended {
            gateway_auth_rejected: true,
            ..Ended::new(Next::ReauthReidentify, "网关鉴权失败 (4004)")
        },
        4006..=4008 | 4900..=4913 => Ended::new(Next::Reidentify, format!("网关会话失效 ({code})")),
        4013 | 4014 => Ended::new(
            Next::Fatal,
            format!("机器人没有单聊消息事件权限 ({code})，无法自动获取 openid"),
        ),
        4914 => Ended::new(Next::Fatal, "机器人已下架，只能在沙箱使用 (4914)"),
        4915 => Ended::new(Next::Fatal, "机器人已被封禁 (4915)"),
        _ => Ended::new(Next::Resume, format!("网关关闭连接 ({code})")),
    }
}

/// Dispatch ids seen recently; a resume replays events.
const SEEN_IDS: usize = 64;

/// Runs until the task is aborted or a fatal close. Reconnects with backoff.
pub async fn run(params: GatewayParams, events: mpsc::Sender<GatewayEvent>) {
    let mut backoff = params.initial_backoff;
    let mut resume: Option<(String, u64)> = None;
    let mut seen: VecDeque<String> = VecDeque::with_capacity(SEEN_IDS);
    let mut auth_rejections = 0u8;
    loop {
        let started = std::time::Instant::now();
        let mut ended = session(&params, &events, &mut resume, &mut seen).await;
        if ended.gateway_auth_rejected && !ended.ready {
            // The token cache is cleared below, so the next session fetches a
            // fresh token: a second rejection is not a stale token.
            auth_rejections += 1;
            if auth_rejections >= AUTH_REJECTIONS_FATAL {
                ended =
                    Ended::bad_credentials("网关鉴权连续失败 (4004)，AppID 或 AppSecret 可能无效");
            }
        } else {
            auth_rejections = 0;
        }
        match ended.next {
            Next::Resume => {}
            Next::Reidentify => resume = None,
            Next::ReauthReidentify => {
                resume = None;
                params.tokens.clear().await;
            }
            Next::Fatal => resume = None,
        }
        let fatal = ended.next == Next::Fatal;
        let _ = events
            .send(GatewayEvent::Closed {
                reason: ended.reason.clone(),
                fatal,
                bad_credentials: ended.bad_credentials,
            })
            .await;
        tracing::debug!("QQ 网关会话结束：{}", ended.reason);
        if fatal {
            tracing::warn!("QQ 网关已停止：{}", ended.reason);
            return;
        }
        if started.elapsed() > Duration::from_secs(120) {
            backoff = params.initial_backoff;
        }
        if let Some(min) = ended.min_backoff {
            backoff = backoff.max(min.min(params.throttle_backoff));
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

async fn token(params: &GatewayParams) -> Result<AccessToken, super::token::TokenError> {
    params
        .tokens
        .get(
            &params.http,
            &params.token_url,
            &params.app_id,
            params.secret.expose(),
        )
        .await
}

/// wss only; plain ws is allowed for loopback (tests).
fn allowed_url(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    match parsed.scheme() {
        "wss" => true,
        "ws" => matches!(
            parsed.host_str(),
            Some("127.0.0.1") | Some("localhost") | Some("[::1]")
        ),
        _ => false,
    }
}

async fn session(
    params: &GatewayParams,
    events: &mpsc::Sender<GatewayEvent>,
    resume: &mut Option<(String, u64)>,
    seen: &mut VecDeque<String>,
) -> Ended {
    // The token's business code is the primary bad-credentials signal.
    let token = match token(params).await {
        Ok(token) => token,
        Err(error) => return token_failure(error.http_status, error.code, error.reason),
    };
    let url = match super::api::gateway_url(&params.http, &params.api_base, &token).await {
        Ok(url) => url,
        Err(result) => return token_failure(result.http_status, result.code, result.reason()),
    };
    if !allowed_url(&url) {
        return Ended::new(Next::Resume, "网关地址不是 wss");
    }
    let config = WebSocketConfig::default()
        .max_message_size(Some(MAX_FRAME_BYTES))
        .max_frame_size(Some(MAX_FRAME_BYTES));
    let socket = match tokio::time::timeout(
        params.handshake_timeout,
        tokio_tungstenite::connect_async_with_config(url.as_str(), Some(config), false),
    )
    .await
    {
        Ok(Ok((socket, _))) => socket,
        Ok(Err(_)) => return Ended::new(Next::Resume, "网关连接失败"),
        Err(_) => return Ended::new(Next::Resume, "网关连接超时"),
    };
    let (mut sink, mut stream) = socket.split();
    let mut heartbeat = tokio::time::interval(Duration::from_secs(3600));
    heartbeat.tick().await;
    let mut seq: Option<u64> = resume.as_ref().map(|(_, s)| *s);
    let mut awaiting_ack = false;
    let mut ready = false;
    // Hello, then READY/RESUMED, each within the handshake timeout.
    let mut handshake = Some(tokio::time::Instant::now() + params.handshake_timeout);
    loop {
        let deadline =
            handshake.unwrap_or_else(|| tokio::time::Instant::now() + Duration::from_secs(86_400));
        tokio::select! {
            frame = stream.next() => {
                let message = match frame {
                    Some(Ok(message)) => message,
                    Some(Err(_)) => return Ended::new(Next::Resume, "网关连接中断").after_ready(ready),
                    None => return Ended::new(Next::Resume, "网关连接关闭").after_ready(ready),
                };
                let raw = match message {
                    Message::Text(text) if text.len() <= MAX_FRAME_BYTES => text.to_string(),
                    Message::Close(frame) => {
                        let code = frame.map(|f| u16::from(f.code)).unwrap_or(0);
                        return classify_close(code).after_ready(ready);
                    }
                    _ => continue,
                };
                let Some(frame) = parse_frame(&raw, now_secs()) else { continue };
                if frame.seq.is_some() {
                    seq = frame.seq;
                    if let Some((_, s)) = resume.as_mut() {
                        *s = frame.seq.unwrap_or(*s);
                    }
                }
                match frame.op {
                    10 => {
                        let interval = frame.heartbeat_ms.unwrap_or(41_250).clamp(5_000, 120_000);
                        heartbeat = tokio::time::interval(Duration::from_millis(interval));
                        heartbeat.tick().await;
                        let auth = format!("QQBot {}", token.expose());
                        let payload = match resume.as_ref() {
                            Some((session_id, last)) => serde_json::json!({
                                "op": 6,
                                "d": {"token": auth, "session_id": session_id, "seq": last}
                            }),
                            None => serde_json::json!({
                                "op": 2,
                                "d": {"token": auth, "intents": INTENTS, "shard": [0, 1], "properties": {}}
                            }),
                        };
                        if sink.send(Message::Text(payload.to_string().into())).await.is_err() {
                            return Ended::new(Next::Resume, "网关鉴权发送失败");
                        }
                        handshake = Some(tokio::time::Instant::now() + params.handshake_timeout);
                    }
                    11 => awaiting_ack = false,
                    7 => return Ended::new(Next::Resume, "网关要求重连").after_ready(ready),
                    9 => return Ended::new(Next::Reidentify, "网关会话无效").after_ready(ready),
                    0 => {
                        if let Some(session_id) = frame.session_id {
                            *resume = Some((session_id, seq.unwrap_or(0)));
                        }
                        if frame.event == Some(GatewayEvent::Ready) {
                            handshake = None;
                            ready = true;
                        }
                        if let Some(id) = frame.dispatch_id {
                            if seen.contains(&id) {
                                tracing::debug!("QQ 网关重复事件已忽略");
                                continue;
                            }
                            if seen.len() >= SEEN_IDS {
                                seen.pop_front();
                            }
                            seen.push_back(id);
                        }
                        if let Some(event) = frame.event {
                            // A full channel means the worker is busy: the event
                            // is lost, so it must not be lost silently. The
                            // event may be a pairing code or an admin command.
                            if events.try_send(event).is_err() {
                                let dropped = super::super::note_gateway_drop();
                                tracing::warn!(
                                    "QQ 网关事件处理不及，已丢弃一个事件（累计 {dropped}）"
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ = heartbeat.tick() => {
                if awaiting_ack {
                    return Ended::new(Next::Resume, "网关心跳无响应").after_ready(ready);
                }
                awaiting_ack = true;
                let payload = serde_json::json!({"op": 1, "d": seq});
                if sink.send(Message::Text(payload.to_string().into())).await.is_err() {
                    return Ended::new(Next::Resume, "网关心跳发送失败").after_ready(ready);
                }
            }
            _ = tokio::time::sleep_until(deadline), if handshake.is_some() => {
                // No Hello / READY: start clean next time.
                return Ended::new(Next::Reidentify, "网关握手超时");
            }
        }
    }
}

#[cfg(test)]
#[path = "gateway_tests.rs"]
mod session_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gateway_event_debug_never_shows_openid_or_content() {
        const OPENID: &str = "SYNTHETICOPENID0000000000000000AA";
        for event in [
            GatewayEvent::C2c {
                rich: None,
                openid: OPENID.into(),
                msg_id: "synthetic-msg".into(),
                content: "synthetic-pairing-731942".into(),
                attachment: None,
                at: 1,
            },
            GatewayEvent::FriendAdd {
                openid: OPENID.into(),
                event_id: None,
                at: 1,
            },
            GatewayEvent::ActiveMessages {
                openid: Some(OPENID.into()),
                accepted: true,
                at: 1,
            },
        ] {
            for text in [format!("{event:?}"), format!("{event:#?}")] {
                assert!(!text.contains(OPENID), "{text}");
                assert!(!text.contains("synthetic-pairing-731942"), "{text}");
                assert!(text.contains("[redacted]"), "{text}");
            }
        }
    }

    #[test]
    fn parses_c2c_message_with_openid_and_msg_id() {
        let raw = r#"{"op":0,"s":7,"t":"C2C_MESSAGE_CREATE","id":"C2C_MESSAGE_CREATE:abc","d":{"id":"ROBOT1.0_msg","content":" 482913 ","timestamp":"2026-10-11T15:00:00+08:00","author":{"user_openid":"E4F0A1B2C3D4E5F60718293A4B5C6D7E"}}}"#;
        let frame = parse_frame(raw, 100).unwrap();
        assert_eq!(frame.op, 0);
        assert_eq!(frame.seq, Some(7));
        assert_eq!(
            frame.event,
            Some(GatewayEvent::C2c {
                rich: None,
                openid: "E4F0A1B2C3D4E5F60718293A4B5C6D7E".into(),
                msg_id: "ROBOT1.0_msg".into(),
                content: " 482913 ".into(),
                attachment: None,
                at: 100,
            })
        );
    }

    #[test]
    fn parses_friend_add_hello_ready_and_toggles() {
        let raw = r#"{"op":0,"s":2,"t":"FRIEND_ADD","id":"FRIEND_ADD:xyz","d":{"timestamp":1760000000,"openid":"ABCDEF0123456789"}}"#;
        assert_eq!(
            parse_frame(raw, 5).unwrap().event,
            Some(GatewayEvent::FriendAdd {
                openid: "ABCDEF0123456789".into(),
                event_id: Some("FRIEND_ADD:xyz".into()),
                at: 5,
            })
        );
        let hello = parse_frame(r#"{"op":10,"d":{"heartbeat_interval":41250}}"#, 0).unwrap();
        assert_eq!(hello.heartbeat_ms, Some(41250));
        let ready = parse_frame(
            r#"{"op":0,"s":1,"t":"READY","d":{"session_id":"s-1","version":1}}"#,
            0,
        )
        .unwrap();
        assert_eq!(ready.session_id.as_deref(), Some("s-1"));
        assert_eq!(ready.event, Some(GatewayEvent::Ready));
        let reject = parse_frame(r#"{"op":0,"t":"C2C_MSG_REJECT","d":{"openid":"A"}}"#, 9).unwrap();
        assert_eq!(
            reject.event,
            Some(GatewayEvent::ActiveMessages {
                openid: Some("A".into()),
                accepted: false,
                at: 9
            })
        );
    }

    #[test]
    fn close_codes_pick_the_next_step() {
        assert_eq!(classify_close(4009).next, Next::Resume);
        assert_eq!(classify_close(1006).next, Next::Resume);
        for code in [4006, 4007, 4008, 4900, 4913] {
            assert_eq!(classify_close(code).next, Next::Reidentify, "{code}");
        }
        assert_eq!(classify_close(4004).next, Next::ReauthReidentify);
        for code in [4013, 4014, 4914, 4915] {
            assert_eq!(classify_close(code).next, Next::Fatal, "{code}");
        }
        assert!(allowed_url("wss://api.sgroup.qq.com/websocket"));
        assert!(allowed_url("ws://127.0.0.1:9/ws"));
        assert!(!allowed_url("ws://evil.example/ws"));
        assert!(!allowed_url("http://127.0.0.1/ws"));
    }

    #[test]
    fn author_id_is_not_an_openid() {
        let raw = r#"{"op":0,"t":"C2C_MESSAGE_CREATE","d":{"id":"m","content":"x","author":{"id":"U1"}}}"#;
        assert!(parse_frame(raw, 0).unwrap().event.is_none());
    }

    #[test]
    fn observed_names_use_only_identified_outer_author_fields() {
        let data = serde_json::json!({
            "group_openid":"group","id":"message","content":"路过",
            "author":{"member_openid":"outer-identity","card":"群名片","nickname":"昵称"},
            "msg_elements":[{"author":{"member_openid":"quoted-identity","card":"内层作者"},"content":"引用正文"}]
        });
        for kind in ["GROUP_MESSAGE_CREATE", "GROUP_AT_MESSAGE_CREATE"] {
            let event = parse_dispatch(kind, &data, 42).unwrap();
            let (author, name) = match event {
                GatewayEvent::GroupAt {
                    author,
                    observed_name,
                    ..
                }
                | GatewayEvent::GroupMessage {
                    author,
                    observed_name,
                    ..
                } => (author, observed_name.unwrap()),
                _ => unreachable!(),
            };
            assert_eq!(author.as_deref(), Some("outer-identity"));
            assert_eq!(name.value, "群名片");
            assert_eq!(name.at, 42);
            assert_eq!(
                name.source,
                crate::notify::llm::memory::names::NameSource::QqCard
            );
        }
        let mut bot = data.clone();
        bot["author"]["bot"] = serde_json::json!(true);
        let Some(GatewayEvent::GroupAt {
            author,
            observed_name: bot_name,
            ..
        }) = parse_dispatch("GROUP_AT_MESSAGE_CREATE", &bot, 42)
        else {
            panic!("expected one bot-authored GroupAt");
        };
        assert!(author.is_none());
        assert!(bot_name.is_none());
        let mut missing = data.clone();
        missing["author"] = serde_json::json!({"member_openid":"outer-identity"});
        assert!(observed_name(&missing, 42).is_none());
        missing["author"] = serde_json::json!({"card":"没有身份"});
        assert!(observed_name(&missing, 42).is_none());
        missing["author"] =
            serde_json::json!({"member_openid":"outer-identity","card":"outer-identity"});
        assert!(observed_name(&missing, 42).is_none());
    }

    #[test]
    fn group_message_mention_eligibility_uses_the_server_marked_is_you_flag() {
        let mut data = serde_json::json!({
            "group_openid":"group",
            "id":"message",
            "content":"hello",
            "author":{"member_openid":"outer-identity","bot":false}
        });
        let parse_mention = |data: &serde_json::Value| {
            let Some(GatewayEvent::GroupMessage { mentions_bot, .. }) =
                parse_dispatch("GROUP_MESSAGE_CREATE", data, 42)
            else {
                panic!("expected one GroupMessage");
            };
            mentions_bot
        };
        assert!(!parse_mention(&data));
        data["mentions"] = serde_json::json!([{"is_you":false}]);
        assert!(!parse_mention(&data));
        data["mentions"] = serde_json::json!([{"is_you":true}]);
        assert!(parse_mention(&data));
    }

    #[test]
    fn a_group_at_keeps_one_attachment_and_a_five_hundred_char_head() {
        let long = "肥".repeat(900);
        let data = serde_json::json!({
            "id": "g-msg-1",
            "group_openid": "G1A2B3C4D5E6F708192A3B4C5D6E7F80",
            "content": long,
            "attachments": [
                {"content_type": "image/png", "url": "https://multimedia.nt.qq.com/x?rkey=SECRET"},
                {"content_type": "image/jpeg", "url": "https://multimedia.nt.qq.com/y"}
            ],
        });
        let Some(GatewayEvent::GroupAt {
            content,
            attachment,
            ..
        }) = parse_dispatch("GROUP_AT_MESSAGE_CREATE", &data, 7)
        else {
            panic!("expected one GroupAt");
        };
        assert_eq!(content.chars().count(), MAX_CHARS);
        assert!(content.ends_with('…'));
        let attachment = attachment.expect("first attachment is kept");
        assert_eq!(attachment.content_type, "image/png");
        assert!(attachment.is_image());
        let debug = format!("{attachment:?}");
        assert!(
            !debug.contains("rkey"),
            "attachment Debug leaks the url: {debug}"
        );
        assert!(debug.contains("<set>"), "{debug}");
    }

    #[test]
    fn a_voice_attachment_carries_qqs_own_transcript() {
        let data = serde_json::json!({
            "id": "g-msg-voice",
            "group_openid": "G1A2B3C4D5E6F708192A3B4C5D6E7F80",
            "content": "",
            "attachments": [{
                "content_type": "voice",
                "url": "https://multimedia.nt.qq.com/v?rkey=SECRET",
                "asr_refer_text": " 今晚播什么 ",
                "voice_wav_url": "https://multimedia.nt.qq.com/v.wav",
            }],
        });
        let Some(GatewayEvent::GroupAt { attachment, .. }) =
            parse_dispatch("GROUP_AT_MESSAGE_CREATE", &data, 7)
        else {
            panic!("expected one GroupAt");
        };
        let attachment = attachment.expect("the voice attachment is kept");
        assert!(attachment.is_voice());
        assert!(!attachment.is_image());
        assert_eq!(attachment.asr.as_deref(), Some("今晚播什么"));
        let debug = format!("{attachment:?}");
        assert!(!debug.contains("今晚播什么"), "{debug}");
        assert!(!debug.contains("rkey"), "{debug}");
    }

    #[test]
    fn a_voice_attachment_without_a_transcript_keeps_none() {
        let data = serde_json::json!({
            "id": "g-msg-voice-2",
            "group_openid": "G1A2B3C4D5E6F708192A3B4C5D6E7F80",
            "content": "",
            "attachments": [{"content_type": "voice", "url": "https://x/y", "asr_refer_text": "  "}],
        });
        let Some(GatewayEvent::GroupAt { attachment, .. }) =
            parse_dispatch("GROUP_AT_MESSAGE_CREATE", &data, 7)
        else {
            panic!("expected one GroupAt");
        };
        assert!(attachment.expect("kept").asr.is_none());
    }

    #[test]
    fn a_group_at_without_attachments_has_none() {
        let data = serde_json::json!({
            "id": "g-msg-2",
            "group_openid": "G1A2B3C4D5E6F708192A3B4C5D6E7F80",
            "content": "hello",
            "attachments": [],
        });
        let Some(GatewayEvent::GroupAt { attachment, .. }) =
            parse_dispatch("GROUP_AT_MESSAGE_CREATE", &data, 7)
        else {
            panic!("expected one GroupAt");
        };
        assert!(attachment.is_none());
    }

    #[test]
    fn a_full_group_message_carries_its_flags_and_quote() {
        let data = serde_json::json!({
            "id": "g-msg-3",
            "group_openid": "G1A2B3C4D5E6F708192A3B4C5D6E7F80",
            "content": " 大肥鱼 在吗 ",
            "author": {"id": "a1", "member_openid": "M1", "bot": false},
            "message_type": 103,
            "message_scene": {"source": "default", "ext": ["msg_idx=REFIDX_self", "ref_msg_idx=REFIDX_bot7"]},
            "msg_elements": [{
                "msg_idx": "REFIDX_bot7",
                "message_type": 0,
                "content": "今晚八点开播",
                "attachments": [{"content_type": "image/png", "url": "https://img.example/q.png"}],
            }],
        });
        let Some(GatewayEvent::GroupMessage {
            openid,
            msg_id,
            content,
            author_bot,
            quote,
            ..
        }) = parse_dispatch("GROUP_MESSAGE_CREATE", &data, 7)
        else {
            panic!("expected one GroupMessage");
        };
        assert_eq!(openid, "G1A2B3C4D5E6F708192A3B4C5D6E7F80");
        assert_eq!(msg_id, "g-msg-3");
        assert_eq!(content, " 大肥鱼 在吗 ");
        assert!(!author_bot);
        let quote = quote.expect("103 是引用消息");
        assert_eq!(
            quote.ids,
            vec!["REFIDX_bot7".to_string()],
            "两处给的是同一个索引，只留一份"
        );
        assert_eq!(quote.content, "今晚八点开播");
        assert!(quote.attachment.as_ref().is_some_and(Attachment::is_image));
        let logged = format!("{quote:?}");
        assert!(
            !logged.contains("今晚八点"),
            "引用原文是群友说的话，不进日志：{logged}"
        );
        assert!(
            !logged.contains("REFIDX_bot7") && !logged.contains("img.example"),
            "引用句柄和图片链接不进日志：{logged}"
        );
    }

    #[test]
    fn an_at_that_quotes_carries_the_quoted_text() {
        let data = serde_json::json!({
            "id": "at-quote-1",
            "group_openid": "G1",
            "content": " 真的吗",
            "author": {"member_openid": "M1"},
            "message_type": 103,
            "message_reference": {"message_id": "ROBOT1.0_quoted"},
            "msg_elements": [{"content": "OreApo 是 Hololive 的组合"}],
        });
        let Some(GatewayEvent::GroupAt { content, quote, .. }) =
            parse_dispatch("GROUP_AT_MESSAGE_CREATE", &data, 7)
        else {
            panic!("expected one GroupAt");
        };
        assert_eq!(content, " 真的吗", "群友自己打的字不掺引用");
        let quote = quote.expect("103 是引用消息");
        assert_eq!(quote.ids, vec!["ROBOT1.0_quoted".to_string()]);
        assert_eq!(quote.content, "OreApo 是 Hololive 的组合");
    }

    #[test]
    fn a_quote_index_in_the_scene_alone_still_counts() {
        // No 103 and no element: the index is still a handle on our message.
        let data = serde_json::json!({
            "id": "g-msg-5",
            "group_openid": "G1",
            "content": "嗯",
            "message_scene": {"ext": ["msg_idx=REFIDX_self", " ref_msg_idx = REFIDX_bot8 "]},
            "msg_elements": [{"content": "不是 103 就不是被引用的原文"}],
        });
        let Some(GatewayEvent::GroupMessage { quote, .. }) =
            parse_dispatch("GROUP_MESSAGE_CREATE", &data, 7)
        else {
            panic!("expected one GroupMessage");
        };
        let quote = quote.expect("ref_msg_idx 也是引用");
        assert_eq!(quote.ids, vec!["REFIDX_bot8".to_string()]);
        assert!(quote.content.is_empty());
    }

    #[test]
    fn a_full_group_message_without_author_or_reply_is_still_one() {
        let data = serde_json::json!({
            "id": "g-msg-4",
            "group_openid": "G1A2B3C4D5E6F708192A3B4C5D6E7F80",
            "content": "hello",
        });
        let Some(GatewayEvent::GroupMessage {
            author_bot, quote, ..
        }) = parse_dispatch("GROUP_MESSAGE_CREATE", &data, 7)
        else {
            panic!("expected one GroupMessage");
        };
        assert!(
            !author_bot,
            "没有 author.bot 字段时按真人处理：缺一个标志不该连带把消息丢掉"
        );
        assert!(quote.is_none());
    }

    #[test]
    fn ignores_group_events_and_garbage() {
        assert!(parse_frame("not json", 0).is_none());
        let group = parse_frame(r#"{"op":0,"t":"GROUP_AT_MESSAGE_CREATE","d":{}}"#, 0).unwrap();
        assert!(group.event.is_none());
        let missing =
            parse_frame(r#"{"op":0,"t":"C2C_MESSAGE_CREATE","d":{"id":"m"}}"#, 0).unwrap();
        assert!(missing.event.is_none());
    }
}
