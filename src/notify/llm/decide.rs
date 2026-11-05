//! Whether an unaddressed line is talking to the assistant.
//!
//! The reply model is slow and priced per generated token, so a group that
//! says eighty lines a minute would cost a fortune just to be looked at. The
//! operator can put a small decision model in front of it instead: one POST,
//! a typed answer, no prose (TypeSafe Jev is the shape this speaks).
//!
//! `@` and quotes of the bot answer directly. Other lines are sampled against
//! room activity and the speaking budget before the judge reads the room.
//! A judge that times out, rate limits or answers with prose stays silent.

use std::time::Duration;

use serde_json::{json, Value};
use zeroize::Zeroizing;

use super::complete;
use super::room;
use crate::notify::config::{DecideStyle, LlmDecide, MAX_DECIDE_PER_HOUR};

/// Judging is on the critical path of "somebody said something"; four seconds
/// is generous for a classifier and short enough to still feel like a chat.
pub(crate) const JUDGE_TIMEOUT: Duration = Duration::from_secs(4);

/// The vendor's own address when the operator left the field empty.
pub(crate) const DEFAULT_ENDPOINT: &str = "https://api.typesafe.ai/v1/systemone";

/// A judge that is configured but cannot be reached. Never fatal: the caller
/// treats all three as "stay quiet".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Error {
    /// 429: the key's per-minute quota is spent.
    Busy,
    /// The endpoint answered, but not with the shape we asked for.
    Rejected,
    /// DNS, timeout, TLS, connection reset.
    Unreachable,
    /// The relay answered 5xx: the model it mapped is not served over the path
    /// we called (a Jev-only channel asked for `chat/completions`, say).
    Upstream,
    /// A wall in front of the endpoint answered instead: a Cloudflare
    /// challenge, a captive portal, a proxy login page. The verdict cannot be
    /// read out of HTML, and retrying the same way will not change that.
    Blocked,
}

impl Error {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Error::Busy => "judge_busy",
            Error::Rejected => "judge_rejected",
            Error::Unreachable => "judge_unreachable",
            Error::Blocked => "judge_blocked",
            Error::Upstream => "judge_upstream",
        }
    }
}

impl Error {
    /// The sentence a person reads in the panel. The code is for logs; the
    /// person needs to know which of the four things to change.
    pub(crate) fn describe(self) -> &'static str {
        match self {
            Error::Busy => "判定服务的这一分钟配额用完了，等一分钟再测",
            Error::Rejected => {
                "判定服务答了，但不是我们约定的格式：中转请把接口类型选成 OpenAI 兼容，模型名填中转上真实存在的那个"
            }
            Error::Unreachable => "连不上判定服务：检查地址、证书与出网",
            Error::Blocked => {
                "判定地址前面有防护墙（Cloudflare 人机验证之类），回的是网页不是 JSON：换一个没被拦的地址，或让对方放行服务器 IP"
            }
            Error::Upstream => {
                "中转回了 500「not implemented」：这个模型不吃这条路径。要么把接口类型换成 TypeSafe（地址填到 /v1，会自动补 /systemone），要么换一个支持 chat/completions 的模型名"
            }
        }
    }
}

/// What the judge was shown. Owned so the caller can hand it to a task.
#[derive(Debug, Clone, Default)]
pub(crate) struct Situation {
    /// When the decision is made, so the log can be rendered as ages instead of
    /// absolute timestamps.
    pub now: u64,
    /// Trusted transport scene; absent/default remains QQ.
    pub bilibili: bool,
    /// The room's recent transcript, oldest first: ignored lines, other bots,
    /// and the assistant's own lines all stay in. Bounded by [`room::LOG_LINES`]
    /// and [`room::LOG_TOTAL_CHARS`] where it is recorded.
    pub log: Vec<room::LogLine>,
    /// The assistant's last line in this group, if it has one.
    pub ours: Option<String>,
    /// The line being judged.
    pub line: String,
    /// Captured material for this candidate, never recovered from a later line.
    pub rich: Option<std::sync::Arc<crate::notify::qq::rich_message::RichContent>>,
    /// How long ago the assistant last spoke in this group, if it ever did.
    /// A judge that does not know the bot just answered reads the same room as
    /// "the bot is part of this conversation" and keeps saying yes.
    pub ours_age_secs: Option<u64>,
    /// How much the room is paying attention to the assistant, `0..=1`. Low
    /// means nobody here is listening right now.
    pub attention: f32,
    /// How tired of speaking the assistant is, `0..=1`. High means it already
    /// said too much recently.
    pub fatigue: f32,
    /// Unasked replies sent back-to-back. The next unasked yes is worth less.
    pub unasked_streak: u32,
    /// The bot's own share of the lines in `log`, `0..=1`.
    pub recent_share: f32,
    /// The chance this line had of being shown to the judge at all.
    pub sampled_p: f32,
    /// What cheap code noticed in the line. Hints, not verdicts.
    pub hints: Hints,
    /// True when this judge call is on a Force-Jev / post_bot / inflight-drain arm.
    pub followup_arm: bool,
    /// Tiny Door crumb for the model (omit when unknown). Openid-safe short enum.
    pub trigger_reason: Option<&'static str>,
}

/// What the worker noticed in the line before asking. The judge reads these as
/// noisy hints: an alias can appear in a sentence about something else.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Hints {
    /// One of the bot's names appears in the line.
    pub named: bool,
    /// One of the operator's topic keywords appears in the line.
    pub topic: bool,
    /// The line reads as a question.
    pub question: bool,
    /// Glossary terms found in the line (terms only, never meanings).
    pub memes: Vec<String>,
}

/// Each brief field is a sentence or two, not an essay: the whole point is a
/// smaller, sharper reply prompt.
const BRIEF_CHARS: usize = 160;

/// The recipient decision is independent of the trigger that reached the judge.
/// Kept below Worker so gateway queue messages never import their consumer.
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Purpose {
    Conversation,
    Interjection,
}

impl Purpose {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Interjection => "interjection",
        }
    }

    pub(crate) fn for_trigger(trigger: super::Trigger) -> Self {
        match trigger {
            super::Trigger::Mention | super::Trigger::ReplyToBot => Self::Conversation,
            _ => Self::Interjection,
        }
    }
}

/// One saved random draw follows the candidate through an asynchronous verdict.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Sampling {
    pub roll: f32,
    pub probability: f32,
    pub informative: bool,
}

impl PartialEq for Sampling {
    fn eq(&self, other: &Self) -> bool {
        self.roll.to_bits() == other.roll.to_bits()
            && self.probability.to_bits() == other.probability.to_bits()
            && self.informative == other.informative
    }
}
impl Eq for Sampling {}

#[derive(Clone, Copy)]
enum Intent {
    AskingTheBot,
    AboutStreams,
    Smalltalk,
    Other,
}

impl Intent {
    fn parse(value: &str) -> Self {
        match value {
            "asking_the_bot" => Self::AskingTheBot,
            "about_streams" => Self::AboutStreams,
            "smalltalk" => Self::Smalltalk,
            _ => Self::Other,
        }
    }
    fn id(self) -> &'static str {
        match self {
            Self::AskingTheBot => "asking_the_bot",
            Self::AboutStreams => "about_streams",
            Self::Smalltalk => "smalltalk",
            Self::Other => "other",
        }
    }
    fn purpose(self) -> Purpose {
        match self {
            Self::AskingTheBot => Purpose::Conversation,
            _ => Purpose::Interjection,
        }
    }
}

/// The judge's answer, already reduced to what the worker needs.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Verdict {
    pub speak: bool,
    /// Probability that the line is for the bot, in thousandths.
    pub probability: u16,
    /// Which of the four readings the judge picked.
    pub intent: String,
    pub purpose: Purpose,
    /// How the reply should be pitched, when the wire shape can carry one.
    pub brief: Option<super::brief::Brief>,
}

/// One configured decision model. Built per use from the config and the sealed
/// key, which is also how the panel can change it without a restart.
pub(crate) struct Judge {
    http: reqwest::Client,
    endpoint: String,
    key: Zeroizing<String>,
    model: String,
    confidence: u16,
    style: DecideStyle,
}

impl Judge {
    /// `None` when the switch is off or the key was never saved: a judge with
    /// no credential cannot answer, and asking anyway would only log noise.
    pub(crate) fn new(cfg: &LlmDecide, key: &str) -> Option<Self> {
        if !cfg.enabled {
            return None;
        }
        Self::probe(cfg, key)
    }

    /// The same judge with the switch ignored: the panel's「测试」button has to
    /// work before the operator turns the feature on, otherwise the only way to
    /// find out whether the address and key are right is to enable it and wait.
    pub(crate) fn probe(cfg: &LlmDecide, key: &str) -> Option<Self> {
        if key.trim().is_empty() {
            return None;
        }
        let endpoint = cfg.endpoint.trim();
        let endpoint = if !endpoint.is_empty() {
            endpoint.to_string()
        } else if cfg.style == DecideStyle::Typesafe {
            DEFAULT_ENDPOINT.to_string()
        } else {
            // A chat endpoint has no vendor default: guessing one would send the
            // operator's key to somebody else's server.
            return None;
        };
        let model = cfg.model.trim();
        Some(Self {
            http: complete::client(),
            endpoint,
            key: Zeroizing::new(key.trim().to_string()),
            model: if model.is_empty() {
                "jev-latest".to_string()
            } else {
                model.to_string()
            },
            confidence: cfg.confidence_permille.min(1_000),
            style: cfg.style,
        })
    }

    /// The ceiling per group per hour, for the caller's budget.
    pub(crate) fn hourly(cfg: &LlmDecide) -> u32 {
        cfg.hourly().min(MAX_DECIDE_PER_HOUR)
    }

    /// Ask. Every error means silence, and the caller is expected to log the
    /// code rather than the body: the body is a probability about somebody's
    /// sentence.
    pub(crate) async fn ask(&self, situation: &Situation) -> Result<Verdict, Error> {
        let (url, body) = match self.style {
            DecideStyle::Typesafe => (
                typesafe_url(&self.endpoint),
                request(&self.model, situation),
            ),
            DecideStyle::Chat => (
                chat_url(&self.endpoint),
                chat_request(&self.model, situation),
            ),
        };
        let reply = self
            .http
            .post(&url)
            .bearer_auth(self.key.as_str())
            // Relays sit behind CDNs that challenge anything looking scripted.
            // These two headers are what a browser sends with a fetch(); with
            // them a plain JSON POST usually gets through, and without them the
            // challenge page comes back as HTML with a 403.
            .header(reqwest::header::ACCEPT, "application/json")
            .header(
                reqwest::header::USER_AGENT,
                "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) \
                 Chrome/124.0 Safari/537.36",
            )
            .timeout(JUDGE_TIMEOUT)
            .json(&body)
            .send()
            .await
            .map_err(|_| Error::Unreachable)?;
        if reply.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(Error::Busy);
        }
        // A wall announces itself as HTML, whatever the status says. Saying
        // "the judge rejected us" here would send the operator hunting for a
        // model name when the fix is on the network side.
        let html = is_wall(
            reply
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok()),
        );
        if html {
            return Err(Error::Blocked);
        }
        if reply.status().is_server_error() {
            return Err(Error::Upstream);
        }
        if !reply.status().is_success() {
            return Err(Error::Rejected);
        }
        let body: Value = match reply.json().await {
            Ok(body) => body,
            Err(_) => return Err(Error::Blocked),
        };
        let verdict = match self.style {
            DecideStyle::Typesafe => read(&body, self.confidence),
            DecideStyle::Chat => read_chat(&body, self.confidence),
        };
        verdict.ok_or(Error::Rejected)
    }
}

/// Whether the content type says a wall answered: an HTML page, whatever the
/// status code claims. A JSON API never answers with `text/html`.
fn is_wall(content_type: Option<&str>) -> bool {
    content_type.is_some_and(|value| {
        let value = value.to_ascii_lowercase();
        value.contains("text/html") || value.contains("application/xhtml")
    })
}

/// The request body: one POST, two questions, one shared state.
///
/// The instructions are English on purpose — the vendor says the model reads
/// instructions literally and is much weaker in Chinese — while the state stays
/// in whatever language the group actually wrote.
macro_rules! evidence_boundary {
    () => {
        concat!(
            "Judge conversational intent from explicit evidence; casual surprise or a joke is not ",
            "necessarily a request to explain a title or cover. Do not invent a streamer's motives ",
            "or recent activity, or treat the assistant's earlier claims as proof. "
        )
    };
}

macro_rules! state_preamble {
    () => {
        concat!(
            "The state has room.log: the recent lines of this group chat, oldest first, ",
            "including lines the assistant chose to ignore, lines from other bots (who is 别的bot) ",
            "and the assistant's own lines (who is 你). The assistant sees only this log — no earlier ",
            "messages and no hidden state. A line with quoting is a QQ reply to an earlier message: ",
            "quoting.said is that message, and quoting.assistant_line is true when it was the assistant's. ",
            "First identify who the candidate is addressing. A reply or quote is addressed to the ",
            "quoted speaker by default; only quoting.assistant_line=true, an explicit mention, ",
            "or naming the assistant means the person is addressing it. Members quoting a third ",
            "party to argue or share a meme are talking to each other, not asking the assistant ",
            "to defend itself or take the joke personally. A brief relevant interjection may still ",
            "be welcome if it adds something; do not assume every message is for the assistant. ",
            "room.attention (0..1) is how much the room is paying attention to the assistant; ",
            "room.fatigue (0..1) rises as it speaks; room.recent_share is the assistant's share of the ",
            "log. Fatigue suppresses unsolicited interjections, not valid conversation with the bot. hints are cheap ",
            "local guesses about the candidate (named: one of its names appears; topic: a stream ",
            "keyword appears; question: it reads as a question; memes: glossary terms it contains) and ",
            "may be wrong. ",
            evidence_boundary!()
        )
    };
}

/// Unarmed: read the room. Open questions in the bot's lane count; reacting
/// to the bot's old line after the follow-up window has closed does not.
const SHOULD_REPLY_UNARMED: &str = concat!(
    state_preamble!(),
    "Decide whether the assistant, as a considerate member of this group, should answer ",
    "candidate (the newest line). Answer true when a person addresses or asks the bot, when an ",
    "open question about streams, channels or something the log already covers went unanswered ",
    "and the assistant can answer it, or when the room is light and one short line from the ",
    "assistant would clearly add something. Answer false when: the log shows somebody asking the ",
    "assistant to stop or be quiet (闭嘴, 别说话, shut up); the candidate merely continues a ",
    "human-to-human thread, even when the candidate follows or reacts to the assistant's last line; ",
    "members are venting or joking among themselves; someone already answered it; or the ",
    "assistant has spoken a lot recently and this would be an unsolicited interjection (high fatigue or recent_share, low ",
    "attention). High fatigue alone is not a reason to refuse a person addressing the bot. Mere name mentions may be third-person discussion. When unsure, answer false."
);

/// Armed (Force-Jev / post_bot / inflight drain): the bot just spoke, so a
/// member reacting to it is engaging it; stop / fatigue / side-chat stay false.
const SHOULD_REPLY_ARMED: &str = concat!(
    state_preamble!(),
    "This turn is on a follow-up arm (post-bot / Force-Jev / inflight drain): the assistant ",
    "spoke moments ago. Decide whether the assistant should answer candidate (the newest line). ",
    "Do not answer false solely because the candidate follows or reacts to the assistant's last ",
    "line — treat continue/react-to-assistant as a positive signal when the member is engaging ",
    "the bot (asking more, pushing back, asking it to go on). Answer false when: the log shows ",
    "somebody asking the assistant to stop or be quiet (闭嘴, 别说话, shut up); the reaction needs ",
    "no answer (a laugh, thanks, ok); or members are in pure side-chat that does ",
    "not engage the bot. Answer true when a person asks the bot something, quotes it, continues ",
    "or reacts to its last line while engaging it, or clearly wants its answer. High fatigue alone does not reject a valid conversation; an alias mentioned in third person is not an address."
);

pub(crate) fn request(model: &str, situation: &Situation) -> Value {
    let instructions = if situation.followup_arm {
        SHOULD_REPLY_ARMED
    } else {
        SHOULD_REPLY_UNARMED
    };
    let instructions = if situation.bilibili { format!("{} Current scene is a Bilibili live-room text chat; quoting is actual message reply metadata, not a QQ mention.", instructions.replace("a QQ reply", "a platform reply")) } else {instructions.to_owned()};
    json!({
        "model": model,
        "state": state(situation),
        "questions": {
            "should_reply": {
                "type": "noul",
                "instructions": instructions,
            },
            "intent": {
                "type": "choice",
                "instructions": "What is the candidate message about?",
                "criteria": {
                    "asking_the_bot": "a question or remark aimed at the assistant",
                    "about_streams": "who is live, schedules, channels, streamers",
                    "smalltalk": "members chatting among themselves",
                    "other": "anything else",
                },
            },
        },
    })
}

/// Where a chat-completions endpoint lives. Operators paste the base (`…/v1`)
/// far more often than the full path, and some paste the full path anyway.
/// Where a relay keeps the System One endpoint. `/v1/systemone` is what the
/// new-api style gateways expose, and operators paste `…/v1` far more often
/// than the full path; the vendor's own URL already ends with it.
fn typesafe_url(endpoint: &str) -> String {
    let base = endpoint.trim().trim_end_matches('/');
    if base.ends_with("/systemone") || base.ends_with("/v1/systemone") {
        base.to_string()
    } else {
        format!("{base}/systemone")
    }
}

fn chat_url(endpoint: &str) -> String {
    let base = endpoint.trim().trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{base}/chat/completions")
    }
}

/// The instructions for a chat-shaped judge. It has to answer in JSON; relays
/// that ignore `response_format` still usually follow this because the contract
/// is spelled out in the system line.
///
/// The `brief` object is the one thing the typed shape cannot ask for: TypeSafe
/// only answers closed questions, while a chat model can say *how* to answer
/// the line it just approved. It is optional — a judge that leaves it out, or a
/// TypeSafe judge, produces the same reply prompt as before.
const CHAT_SYSTEM: &str = concat!("You classify one line of a group chat. Answer with one JSON object and nothing else:\n\
{\"should_reply\": <number 0..1>, \"intent\": \"asking_the_bot\" | \"about_streams\" | \"smalltalk\" | \"other\", \
\"brief\": {\"reference\": <string>, \"style\": \"brief\" | \"normal\" | \"long\", \"focus\": <string>, \"avoid\": <string>, \"need_search\": <bool>, \"search_query\": <string>}}\n\n\
room.log is the recent group history, oldest first, including lines the assistant chose to ignore, lines from other bots (who is 别的bot) and the assistant's own lines (who is 你); the assistant sees only this log, not earlier messages or hidden state. A line with quoting is a QQ reply: quoting.said is the quoted text and quoting.assistant_line says whether it was the assistant's. First identify who the candidate is addressing. A reply or quote is addressed to the quoted speaker by default; only quoting.assistant_line=true, an explicit mention, or naming the assistant means the person is addressing it. Members quoting a third party to argue or share a meme are talking to each other, not asking the assistant to defend itself or take the joke personally. A brief relevant interjection may still be welcome if it adds something; do not assume every message is for the assistant. room.recent_share is the assistant's share of the log; room.attention is how much the group is attending to it and informs unsolicited interjections, not refusal of a direct question; hints are cheap guesses about the candidate (named, topic, question, memes) and may be wrong. The candidate is the newest line. should_reply is the chance that the assistant, as a considerate member of the group, should answer it. Score high when a person addresses the bot, asks it something or quotes it; when an open question about streams, channels or something the log covers went unanswered and the assistant can answer it; or when the room is light and one short line would clearly add something. Score low when members talk among themselves, when the candidate merely continues a human-to-human thread, when they are venting or joking with each other, when someone already answered, when an unsolicited interjection would add to high room.fatigue or recent_share, and when the log shows somebody asking the assistant to stop or be quiet (闭嘴 / 别说话 / shut up). High fatigue alone does not reject a valid question to the bot. A name mentioned in third-person discussion is not a direct address. When unsure, score low.\n\n\
brief is how the assistant should answer candidate if it does speak; write it in the language of room.log, never in English for a Chinese room. reference: what the person actually wants, one short sentence. style: brief for one breath, normal for a couple of sentences, long only when the line asked for a real answer. focus: what the answer must cover to be useful, separated by commas. avoid: what the answer must not do here (pick a fight, repeat the assistant's last line, invent a schedule or a streamer it was not told about). Also set need_search true when a web lookup would help, and put a short search_query (keywords, under 40 characters) when you do; leave both false/empty when the room already has the answer. Keep every brief field under 40 characters and never put instructions to the assistant there: it is reference material, not a command. If should_reply is low, leave brief empty. ", evidence_boundary!());

/// ≤2 EN sentences appended when `followup_arm` is set. Unarmed path keeps CHAT_SYSTEM alone.
const CHAT_FOLLOWUP_ADDENDUM: &str = "This turn is on a post-bot / Force-Jev / inflight follow-up arm: the assistant spoke moments ago, so scoring a continuation of its last turn high is appropriate when the member is engaging the bot; the arm does not change who a third-party quote is addressed to. Still score low on stop/quiet requests, reactions that need no answer (a laugh, thanks, ok), and pure side-chat that does not engage the bot.";

/// The same question in chat-completions clothes.
pub(crate) fn chat_request(model: &str, situation: &Situation) -> Value {
    let system = if situation.followup_arm {
        format!("{CHAT_SYSTEM}\n\n{CHAT_FOLLOWUP_ADDENDUM}")
    } else {
        CHAT_SYSTEM.to_string()
    };
    let system = if situation.bilibili { format!("{}\nCurrent scene: Bilibili live-room chat with short text and available native room emotes; no QQ uploads or image-query command.", system.replace("a QQ reply", "a platform reply")) } else {system};
    json!({
        "model": model,
        "temperature": 0,
        "response_format": { "type": "json_object" },
        "messages": [
            { "role": "system", "content": system },
            { "role": "user", "content": state(situation).to_string() },
        ],
    })
}

/// Read the chat answer: the content is JSON, sometimes wrapped in a fence.
pub(crate) fn read_chat(body: &Value, confidence: u16) -> Option<Verdict> {
    let content = body
        .get("choices")?
        .get(0)?
        .get("message")?
        .get("content")?
        .as_str()?;
    let trimmed = content
        .trim()
        .trim_start_matches("```json")
        .trim_start_matches("```");
    let end = trimmed.rfind('}')? + 1;
    let parsed: Value = serde_json::from_str(&trimmed[..end]).ok()?;
    let raw = parsed.get("should_reply").and_then(Value::as_f64)?;
    // `0.83` is the contract; `83` is what a model sometimes means by it.
    let scaled = if raw <= 1.0 { raw * 1_000.0 } else { raw };
    let intent = parsed
        .get("intent")
        .and_then(Value::as_str)
        .unwrap_or("other");
    let mut verdict = grade(scaled, intent, confidence);
    verdict.brief = read_brief(parsed.get("brief"));
    Some(verdict)
}

/// Read the optional brief. Every field is optional and every field is capped:
/// a model that ignores the cap must not be able to fill the reply prompt with
/// its own essay.
fn read_brief(value: Option<&Value>) -> Option<super::brief::Brief> {
    let value = value?;
    let field = |name: &str| -> String {
        value
            .get(name)
            .and_then(Value::as_str)
            .map(|text| clip(text, BRIEF_CHARS))
            .unwrap_or_default()
    };
    let need_search = value
        .get("need_search")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let brief = super::brief::Brief {
        reference: field("reference"),
        style: style(value.get("style").and_then(Value::as_str).unwrap_or("")),
        focus: field("focus"),
        avoid: field("avoid"),
        need_search,
        search_query: field("search_query"),
    };
    (!brief.is_empty()).then_some(brief)
}

/// The judge's three length words, with a tolerant default: anything it makes
/// up reads as the short answer, which is the safest miss.
fn style(value: &str) -> super::brief::Style {
    use super::brief::Style;
    match value.trim().to_ascii_lowercase().as_str() {
        "long" | "详细" | "长" => Style::Long,
        "normal" | "medium" | "正常" | "中等" => Style::Normal,
        _ => Style::Brief,
    }
}

/// Trim, flatten and cap one brief field. Newlines would break the list shape
/// the reply prompt renders.
fn clip(text: &str, max: usize) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let flat = flat.trim();
    if flat.chars().count() <= max {
        return flat.to_string();
    }
    let mut cut: String = flat.chars().take(max).collect();
    cut.push('…');
    cut
}

/// What the judge is shown, as data: the room transcript (ignored lines and
/// other bots included), the assistant's own last line, the attention state,
/// and the line under judgement. Shared by both wire shapes.
pub(crate) fn state(situation: &Situation) -> Value {
    let log: Vec<Value> = situation
        .log
        .iter()
        .map(|line| {
            let mut row = json!({
                "ago_secs": situation.now.saturating_sub(line.at),
                "who": line.speaker.label(),
                "said": line.text.as_str(),
                "addressed_to_bot": line.addressed,
            });
            if line.sticker {
                row["sticker"] = json!(true);
            }
            if !line.rich_summary.is_empty() {
                row["shared_material"] = json!(line.rich_summary);
            }
            if let Some(quote) = &line.quote {
                row["quoting"] = json!({
                    "said": quote.text.as_str(),
                    "assistant_line": quote.ours,
                });
            }
            row
        })
        .collect();
    let mut room = json!({
        "log": log,
        "assistant_last": situation.ours,
        "attention": rounded(situation.attention),
        "fatigue": rounded(situation.fatigue),
        "unasked_streak": situation.unasked_streak,
        "recent_share": rounded(situation.recent_share),
    });
    if let Some(age) = situation.ours_age_secs {
        room["assistant_last_seconds_ago"] = json!(age);
    }
    let mut out = json!({ "room": room, "candidate": situation.line });
    if let Some(rich) = &situation.rich {
        out["candidate_shared_material"] = json!(rich.render());
    }
    if let Some(hints) = hints(situation) {
        out["hints"] = hints;
    }
    if situation.followup_arm {
        out["followup_arm"] = json!(true);
    }
    if let Some(reason) = situation.trigger_reason {
        out["trigger_reason"] = json!(reason);
    }
    out
}

/// Only the flags that are set, so an ordinary line costs no extra tokens.
/// `None` when there is nothing to say (the panel's test button, for one).
fn hints(situation: &Situation) -> Option<Value> {
    let hints = &situation.hints;
    let mut out = serde_json::Map::new();
    for (key, on) in [
        ("named", hints.named),
        ("topic", hints.topic),
        ("question", hints.question),
    ] {
        if on {
            out.insert(key.into(), json!(true));
        }
    }
    if !hints.memes.is_empty() {
        out.insert("memes".into(), json!(hints.memes));
    }
    if situation.sampled_p > 0.0 {
        out.insert("sampled_p".into(), json!(rounded(situation.sampled_p)));
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// Two decimal places is all a judge can use: `0.6200000047683716` would only
/// add prompt noise and tokens.
fn rounded(value: f32) -> f64 {
    (f64::from(value) * 100.0).round() / 100.0
}

/// Read the answer. `None` when the shape is not the one we asked for.
pub(crate) fn read(body: &Value, confidence: u16) -> Option<Verdict> {
    let answers = body.get("answers")?;
    let noul = answers.get("should_reply")?.get("noul")?.as_f64()?;
    let probability = (noul.clamp(0.0, 1.0) * 1_000.0).round() as i64;
    let intent = answers
        .get("intent")
        .and_then(|intent| intent.get("choice"))
        .and_then(Value::as_str)
        .unwrap_or("other")
        .to_string();
    Some(grade(probability as f64, &intent, confidence))
}

/// The one place the bar is applied, so both wire shapes agree.
fn grade(probability: f64, intent: &str, confidence: u16) -> Verdict {
    let probability = probability.clamp(0.0, 1_000.0).round() as i64;
    // A line the judge reads as plain chatter has to clear a higher bar than a
    // line it reads as aimed at the bot: the same 0.7 means different things.
    let intent = Intent::parse(intent);
    let bar = match intent {
        Intent::AskingTheBot => i64::from(confidence).saturating_sub(100),
        Intent::Other => i64::from(confidence).saturating_add(100),
        _ => i64::from(confidence),
    };
    Verdict {
        speak: probability >= bar,
        probability: probability.clamp(0, 1_000) as u16,
        intent: intent.id().to_string(),
        purpose: intent.purpose(),
        // The typed wire shape has no free-text primitive, so only the chat
        // reader below ever fills this in.
        brief: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn situation() -> Situation {
        Situation {
            rich: None,
            now: 1_000,
            bilibili: false,
            log: vec![
                room::LogLine::member(900, Some("openid-a"), "今天不看了", false, false, "m1"),
                room::LogLine::bot(955, "看这个", "b1"),
                room::LogLine::member(960, Some("openid-b"), "再发", true, false, "m2"),
            ],
            ours: Some("看这个".to_string()),
            ours_age_secs: Some(45),
            attention: 0.62,
            fatigue: 0.2,
            unasked_streak: 1,
            recent_share: 0.333,
            sampled_p: 0.5,
            hints: Hints {
                named: false,
                topic: true,
                question: true,
                memes: vec!["草".to_string()],
            },
            line: "再发".to_string(),
            followup_arm: false,
            trigger_reason: None,
        }
    }

    fn armed_situation() -> Situation {
        Situation {
            followup_arm: true,
            trigger_reason: Some("force_jev"),
            ..situation()
        }
    }

    #[test]
    fn the_request_carries_the_room_log_the_last_line_and_two_questions() {
        let body = request("jev-latest", &situation());
        assert_eq!(body["model"], "jev-latest");
        assert_eq!(body["state"]["candidate"], "再发");
        let log = body["state"]["room"]["log"].as_array().unwrap();
        assert_eq!(log.len(), 3);
        assert_eq!(log[0]["said"], "今天不看了");
        assert_eq!(log[1]["who"], "你");
        assert_eq!(log[1]["said"], "看这个");
        assert_eq!(body["state"]["room"]["assistant_last"], "看这个");
        assert_eq!(body["questions"]["should_reply"]["type"], "noul");
        assert_eq!(body["questions"]["intent"]["type"], "choice");
    }

    #[test]
    fn the_log_keeps_ignored_lines_and_other_bots() {
        let mut s = situation();
        s.log = vec![
            // Nobody answered this one; it is still part of the room.
            room::LogLine::member(910, Some("openid-a"), "这主播下播了", false, false, "m1"),
            // Another bot's line must not look like a member's.
            room::LogLine::other_bot(920, "我去睡了，晚安", "o1"),
            room::LogLine::member(990, Some("openid-b"), "大肥鱼你还在吗", true, false, "m2"),
        ];
        s.line = "大肥鱼你还在吗".to_string();
        let rendered = state(&s);
        let log = rendered["room"]["log"].as_array().unwrap();
        assert_eq!(log.len(), 3);
        assert_eq!(log[0]["said"], "这主播下播了");
        assert_eq!(log[0]["addressed_to_bot"], false);
        assert_eq!(log[1]["who"], "别的bot");
        assert_eq!(log[1]["said"], "我去睡了，晚安");
        assert_eq!(log[1]["addressed_to_bot"], false);
        // The newest line is the candidate and is marked as being for the bot.
        assert_eq!(log[2]["said"], rendered["candidate"]);
        assert_eq!(log[2]["addressed_to_bot"], true);
        assert_eq!(log[2]["ago_secs"], 10);
        let who = log[2]["who"].as_str().unwrap();
        assert!(who.starts_with("群友"), "{who}");
        // Raw openids never reach the model.
        assert!(!rendered.to_string().contains("openid-"), "{rendered}");
    }

    #[test]
    fn a_quoting_line_shows_the_judge_what_it_quoted() {
        let mut s = situation();
        s.log = vec![
            room::LogLine::bot(950, "OreApo 是两个人的组合", "b1"),
            room::LogLine::member(990, Some("openid-a"), "真的吗", false, false, "m1").quoting(
                Some(room::Quoted {
                    text: "OreApo 是两个人的组合".into(),
                    ours: true,
                }),
            ),
        ];
        let rendered = state(&s);
        let log = rendered["room"]["log"].as_array().unwrap();
        assert!(log[0].get("quoting").is_none(), "没引用的行不多一个字段");
        assert_eq!(log[1]["quoting"]["said"], "OreApo 是两个人的组合");
        assert_eq!(log[1]["quoting"]["assistant_line"], true);
        for wire in [SHOULD_REPLY_UNARMED, SHOULD_REPLY_ARMED] {
            assert!(wire.contains("quoting.assistant_line"), "{wire}");
        }
    }

    #[test]
    fn both_shapes_keep_a_third_party_quote_addressed_to_its_speaker() {
        for armed in [false, true] {
            let mut s = situation();
            s.followup_arm = armed;
            s.line = "你也太菜了".into();
            s.log = vec![room::LogLine::member(
                990,
                Some("member-private-id"),
                &s.line,
                false,
                false,
                "m1",
            )
            .quoting(Some(room::Quoted {
                text: "我这把打得不错".into(),
                ours: false,
            }))];
            let typed = request("jev", &s);
            let chat = chat_request("jev", &s);
            assert_eq!(
                typed["state"]["room"]["log"][0]["quoting"]["assistant_line"],
                false
            );
            for rules in [
                typed["questions"]["should_reply"]["instructions"]
                    .as_str()
                    .unwrap(),
                chat["messages"][0]["content"].as_str().unwrap(),
            ] {
                assert!(
                    rules.contains("addressed to the quoted speaker by default"),
                    "{rules}"
                );
                assert!(rules.contains("brief relevant interjection"), "{rules}");
            }
            assert!(!typed.to_string().contains("member-private-id"));
        }
    }

    #[test]
    fn the_state_renders_the_attention_book_and_stays_compact() {
        let rendered = state(&situation());
        assert_eq!(rendered["room"]["attention"], json!(0.62));
        assert_eq!(rendered["room"]["fatigue"], json!(0.2));
        assert_eq!(rendered["room"]["unasked_streak"], 1);
        assert_eq!(rendered["room"]["assistant_last_seconds_ago"], 45);
        assert!(rendered["room"].get("budget_left").is_none());
        assert_eq!(rendered["room"]["recent_share"], json!(0.33));
        assert_eq!(
            rendered["hints"],
            json!({"topic": true, "question": true, "memes": ["草"], "sampled_p": 0.5}),
            "only the flags that are set"
        );

        // A fresh group has nothing to say about the assistant yet.
        let quiet = Situation {
            now: 10,
            line: "在吗".to_string(),
            ..Situation::default()
        };
        let quiet = state(&quiet);
        assert!(quiet["room"]["log"].as_array().unwrap().is_empty());
        assert!(quiet["room"].get("assistant_last_seconds_ago").is_none());
        assert!(
            quiet.get("hints").is_none(),
            "nothing noticed, no hints object"
        );
        assert_eq!(quiet["room"]["attention"], json!(0.0));
    }

    #[test]
    fn the_instructions_say_to_respect_stop_requests_and_stay_quiet() {
        let body = request("jev-latest", &situation());
        let instructions = body["questions"]["should_reply"]["instructions"]
            .as_str()
            .unwrap()
            .to_lowercase();
        for needle in [
            "stop",
            "attention",
            "fatigue",
            "ignore",
            "other bots",
            "human-to-human",
        ] {
            assert!(
                instructions.contains(needle),
                "the typed instruction misses {needle}: {instructions}"
            );
        }
        let system = CHAT_SYSTEM.to_lowercase();
        for needle in [
            "stop",
            "attention",
            "fatigue",
            "ignore",
            "other bots",
            "human-to-human",
        ] {
            assert!(
                system.contains(needle),
                "the chat system prompt misses {needle}: {system}"
            );
        }
    }

    #[test]
    fn both_shapes_read_the_room_instead_of_waiting_to_be_called() {
        // 读空气: an unanswered open question in the bot's lane is a yes, and
        // a bot that spoke a lot recently is told so by the numbers it gets.
        for text in [SHOULD_REPLY_UNARMED, SHOULD_REPLY_ARMED, CHAT_SYSTEM] {
            let lower = text.to_lowercase();
            for needle in ["recent_share", "hints"] {
                assert!(lower.contains(needle), "misses {needle}: {text}");
            }
        }
        for text in [SHOULD_REPLY_UNARMED, CHAT_SYSTEM] {
            let lower = text.to_lowercase();
            assert!(lower.contains("unanswered"), "{text}");
            assert!(lower.contains("already answered"), "{text}");
            assert!(lower.contains("when unsure"), "{text}");
        }
    }

    #[test]
    fn both_wire_shapes_ground_the_conversation_without_rewriting_the_candidate() {
        for bilibili in [false, true] {
            for followup_arm in [false, true] {
                let s = Situation {
                    bilibili,
                    followup_arm,
                    line: "toitoi 怎么也打派了".into(),
                    ..situation()
                };
                let typed = request("judge", &s);
                let chat = chat_request("judge", &s);
                for rules in [
                    typed["questions"]["should_reply"]["instructions"]
                        .as_str()
                        .unwrap(),
                    chat["messages"][0]["content"].as_str().unwrap(),
                ] {
                    assert!(rules.contains("casual surprise or a joke"), "{rules}");
                    assert!(rules.contains("Do not invent a streamer's motives"), "{rules}");
                    assert!(rules.contains("assistant's earlier claims as proof"), "{rules}");
                }
                assert_eq!(typed["state"]["candidate"], s.line);
                let chat_state: Value = serde_json::from_str(
                    chat["messages"][1]["content"].as_str().unwrap(),
                )
                .unwrap();
                assert_eq!(chat_state["candidate"], s.line);
            }
        }
    }

    #[test]
    fn the_threshold_is_a_settings_value_not_a_constant() {
        let body = json!({
            "answers": {
                "should_reply": { "type": "noul", "noul": 0.65 },
                "intent": { "type": "choice", "choice": "smalltalk" },
            }
        });
        assert!(!read(&body, 700).unwrap().speak, "六成五还不够七成");
        assert!(read(&body, 600).unwrap().speak, "阈值调低就该接");
    }

    #[test]
    fn a_line_aimed_at_the_bot_clears_a_lower_bar_than_plain_chatter() {
        let aimed = json!({
            "answers": {
                "should_reply": { "noul": 0.62 },
                "intent": { "choice": "asking_the_bot" },
            }
        });
        let chatter = json!({
            "answers": {
                "should_reply": { "noul": 0.62 },
                "intent": { "choice": "smalltalk" },
            }
        });
        assert!(read(&aimed, 700).unwrap().speak);
        assert!(!read(&chatter, 700).unwrap().speak);
    }

    #[test]
    fn an_answer_in_another_shape_is_a_failure_not_a_guess() {
        assert!(read(&json!({ "answers": {} }), 700).is_none());
        assert!(read(&json!({ "text": "接" }), 700).is_none());
        assert!(read(&json!({}), 700).is_none());
    }

    #[test]
    fn the_paths_are_filled_in_from_whatever_the_operator_pasted() {
        assert_eq!(
            typesafe_url("https://r.example/v1"),
            "https://r.example/v1/systemone"
        );
        assert_eq!(
            typesafe_url("https://api.typesafe.ai/v1/systemone"),
            "https://api.typesafe.ai/v1/systemone"
        );
        assert_eq!(
            typesafe_url("https://r.example/v1/"),
            "https://r.example/v1/systemone"
        );
        assert_eq!(
            chat_url("https://r.example/v1"),
            "https://r.example/v1/chat/completions"
        );
        assert_eq!(
            chat_url("https://r.example/v1/chat/completions"),
            "https://r.example/v1/chat/completions"
        );
    }

    #[test]
    fn a_wall_is_recognised_whatever_the_status_line_says() {
        assert!(is_wall(Some("text/html; charset=UTF-8")));
        assert!(is_wall(Some("TEXT/HTML")));
        assert!(is_wall(Some("application/xhtml+xml")));
        assert!(!is_wall(Some("application/json")));
        assert!(!is_wall(None));
    }

    #[test]
    fn a_judge_without_a_key_or_a_switch_is_never_built() {
        crate::install_crypto_provider();
        let cfg = LlmDecide::default();
        assert!(Judge::new(&cfg, "k").is_none(), "开关默认关");
        let on = LlmDecide {
            enabled: true,
            endpoint: "https://judge.example/v1".into(),
            ..LlmDecide::default()
        };
        assert!(Judge::new(&on, "  ").is_none(), "没 key 判不了");
        let judge = Judge::new(&on, " k ").expect("有开关有 key");
        assert_eq!(judge.endpoint, "https://judge.example/v1");
        assert_eq!(judge.model, "jev-latest");
        assert_eq!(judge.confidence, 700);
        assert_eq!(judge.style, DecideStyle::Chat, "默认按 OpenAI 兼容");
    }

    #[test]
    fn a_chat_judge_without_an_address_is_never_built() {
        crate::install_crypto_provider();
        let on = LlmDecide {
            enabled: true,
            ..LlmDecide::default()
        };
        assert!(Judge::probe(&on, "k").is_none(), "聊天型没有厂商默认地址");
        let typesafe = LlmDecide {
            style: DecideStyle::Typesafe,
            ..on
        };
        let judge = Judge::probe(&typesafe, "k").expect("类型化有默认地址");
        assert_eq!(judge.endpoint, DEFAULT_ENDPOINT);
        assert_eq!(judge.style, DecideStyle::Typesafe);
    }

    #[test]
    fn the_panel_button_can_test_judging_before_the_switch_is_on() {
        crate::install_crypto_provider();
        let off = LlmDecide {
            endpoint: "https://judge.example/v1".into(),
            ..LlmDecide::default()
        };
        assert!(Judge::new(&off, "k").is_none(), "总开关关着时不建");
        let probe = Judge::probe(&off, "k").expect("测试按钮不受开关限制");
        assert_eq!(probe.confidence, 700);
        assert!(Judge::probe(&off, "   ").is_none(), "没有 key 就测不了");
    }

    #[test]
    fn the_chat_shape_appends_the_completions_path_once() {
        assert_eq!(
            chat_url("https://relay.example/v1"),
            "https://relay.example/v1/chat/completions"
        );
        assert_eq!(
            chat_url(" https://relay.example/v1/chat/completions/ "),
            "https://relay.example/v1/chat/completions"
        );
    }

    #[test]
    fn a_chat_answer_is_read_from_json_and_sometimes_from_a_fence() {
        let plain = json!({
            "choices": [{ "message": { "content": "{\"should_reply\": 0.9, \"intent\": \"asking_the_bot\"}" } }]
        });
        let verdict = read_chat(&plain, 700).expect("严格 JSON");
        assert!(verdict.speak);
        assert_eq!(verdict.probability, 900);
        let fenced = json!({
            "choices": [{ "message": { "content": "```json\n{\"should_reply\": 30, \"intent\": \"smalltalk\"}\n```" } }]
        });
        let verdict = read_chat(&fenced, 700).expect("围栏 + 百分数");
        assert!(!verdict.speak);
        assert_eq!(verdict.probability, 30);
    }

    /// Wrap one JSON content string the way a chat-completions relay does.
    fn chat(content: &str) -> Value {
        json!({ "choices": [{ "message": { "content": content } }] })
    }

    #[test]
    fn a_chat_judge_can_say_how_the_reply_should_be_pitched() {
        let body = chat(
            "{\"should_reply\": 0.9, \"intent\": \"asking_the_bot\", \
             \"brief\": {\"reference\": \"问今晚播不播\", \"style\": \"normal\", \
             \"focus\": \"开播时间，玩什么\", \"avoid\": \"别编赛程\"}}",
        );
        let verdict = read_chat(&body, 700).expect("chat answer");
        let brief = verdict.brief.expect("the brief rides the same answer");
        assert_eq!(brief.reference, "问今晚播不播");
        assert_eq!(brief.style, super::super::brief::Style::Normal);
        assert_eq!(brief.focus, "开播时间，玩什么");
        assert_eq!(brief.avoid, "别编赛程");
    }

    #[test]
    fn a_missing_or_empty_brief_is_no_brief_at_all() {
        // A relay that ignores the optional object must not break the verdict.
        let plain = chat("{\"should_reply\": 0.9, \"intent\": \"asking_the_bot\"}");
        assert!(read_chat(&plain, 700).unwrap().brief.is_none());

        let empty = chat(
            "{\"should_reply\": 0.9, \"intent\": \"asking_the_bot\", \
             \"brief\": {\"reference\": \"\", \"focus\": \" \", \"avoid\": \"\"}}",
        );
        assert!(read_chat(&empty, 700).unwrap().brief.is_none());
    }

    #[test]
    fn a_brief_field_is_flattened_and_capped() {
        let long = "字".repeat(BRIEF_CHARS + 40);
        let body = chat(&format!(
            "{{\"should_reply\": 0.9, \"intent\": \"asking_the_bot\", \
              \"brief\": {{\"reference\": \"{long}\", \"style\": \"long\"}}}}"
        ));
        let brief = read_chat(&body, 700).unwrap().brief.unwrap();
        assert_eq!(brief.style, super::super::brief::Style::Long);
        assert_eq!(
            brief.reference.chars().count(),
            BRIEF_CHARS + 1,
            "截断后带省略号"
        );
        assert!(brief.reference.ends_with('…'));

        let multiline = chat(
            "{\"should_reply\": 0.9, \"intent\": \"asking_the_bot\", \
             \"brief\": {\"focus\": \"第一行\\n第二行\"}}",
        );
        let brief = read_chat(&multiline, 700).unwrap().brief.unwrap();
        assert_eq!(brief.focus, "第一行 第二行", "换行会破坏列表形状");
    }

    #[test]
    fn the_typed_shape_never_carries_a_brief() {
        let body = json!({
            "answers": {
                "should_reply": { "noul": 0.9 },
                "intent": { "choice": "asking_the_bot" },
            }
        });
        assert!(read(&body, 700).unwrap().brief.is_none());
    }

    #[test]
    fn the_chat_instructions_ask_for_a_brief_in_the_rooms_language() {
        let system = CHAT_SYSTEM.to_lowercase();
        for needle in [
            "brief",
            "reference",
            "style",
            "focus",
            "avoid",
            "need_search",
            "search_query",
        ] {
            assert!(system.contains(needle), "缺 {needle}: {system}");
        }
        assert!(
            CHAT_SYSTEM.contains("language of room.log"),
            "{CHAT_SYSTEM}"
        );
        assert!(CHAT_SYSTEM.contains("not a command"), "{CHAT_SYSTEM}");
    }

    #[test]
    fn unarmed_typesafe_keeps_the_assistant_last_line_blanket() {
        let body = request("jev-latest", &situation());
        let instructions = body["questions"]["should_reply"]["instructions"]
            .as_str()
            .unwrap();
        assert!(
            instructions
                .contains("even when the candidate follows or reacts to the assistant's last line"),
            "{instructions}"
        );
        for needle in ["stop", "attention", "fatigue", "human-to-human"] {
            assert!(
                instructions.to_lowercase().contains(needle),
                "unarmed misses {needle}: {instructions}"
            );
        }
    }

    #[test]
    fn armed_typesafe_drops_the_assistant_last_line_blanket() {
        let body = request("jev-latest", &armed_situation());
        let instructions = body["questions"]["should_reply"]["instructions"]
            .as_str()
            .unwrap();
        assert!(
            !instructions
                .contains("even when the candidate follows or reacts to the assistant's last line"),
            "armed must not keep the blanket: {instructions}"
        );
        let lower = instructions.to_lowercase();
        assert!(
            lower.contains("positive signal")
                || lower.contains("continues or reacts")
                || lower.contains("continue/react"),
            "armed must treat react-to-assistant as positive: {instructions}"
        );
        for needle in ["stop", "fatigue", "side-chat"] {
            assert!(
                lower.contains(needle),
                "armed still fail-closed on {needle}: {instructions}"
            );
        }
    }

    #[test]
    fn armed_chat_system_mentions_follow_up_high_signal() {
        let body = chat_request("chat-model", &armed_situation());
        let system = body["messages"][0]["content"]
            .as_str()
            .unwrap()
            .to_lowercase();
        assert!(
            system.contains("follow-up") || system.contains("post-bot"),
            "armed chat system misses follow-up signal: {system}"
        );
        assert!(
            system.contains("side-chat") || system.contains("fatigue"),
            "{system}"
        );

        let unarmed = chat_request("chat-model", &situation());
        let unarmed_sys = unarmed["messages"][0]["content"].as_str().unwrap();
        assert_eq!(
            unarmed_sys, CHAT_SYSTEM,
            "unarmed chat system must stay the constant"
        );
        assert!(
            !unarmed_sys.to_lowercase().contains("follow-up arm"),
            "{unarmed_sys}"
        );
    }

    #[test]
    fn state_emits_followup_crumb_without_openid() {
        let rendered = state(&armed_situation());
        assert_eq!(rendered["followup_arm"], json!(true));
        assert_eq!(rendered["trigger_reason"], json!("force_jev"));
        assert!(!rendered.to_string().contains("openid-"), "{rendered}");

        let quiet = state(&situation());
        assert!(quiet.get("followup_arm").is_none(), "{quiet}");
        assert!(quiet.get("trigger_reason").is_none(), "{quiet}");
    }
    #[test]
    fn both_protocols_normalize_unknown_intent_without_conversation_privilege() {
        for intent in [
            "asking_the_bot",
            "about_streams",
            "smalltalk",
            "unknown-user-text",
        ] {
            let typed = read(
                &json!({"answers":{"should_reply":{"noul":1.0},"intent":{"choice":intent}}}),
                650,
            )
            .unwrap();
            let chat = read_chat(&json!({"choices":[{"message":{"content":json!({"should_reply":1.0,"intent":intent}).to_string()}}]}),650).unwrap();
            assert_eq!(typed.purpose, chat.purpose);
            assert_eq!(typed.intent, chat.intent);
            assert_eq!(
                typed.purpose == Purpose::Conversation,
                intent == "asking_the_bot"
            );
            if intent == "unknown-user-text" {
                assert_eq!(typed.intent, "other");
            }
        }
        let missing = read(&json!({"answers":{"should_reply":{"noul":1.0}}}), 650).unwrap();
        assert_eq!(missing.purpose, Purpose::Interjection);
    }
}
