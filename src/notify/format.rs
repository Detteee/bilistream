//! Message rendering (design §10, alert format spec
//! `/workspace/qq-notify-alert-formats.md`).
//!
//! - First line states what happened; the footer identifies the sender.
//! - Plain text by default, at most 500 characters. When too long, lines
//!   are dropped in a fixed order; the first line, delayed-event time,
//!   sender and 未送达 count are retained.
//! - Every interpolated value is cleaned: no URLs (`a[.]b`), `<` `>` made
//!   full-width, Markdown specials made full-width in Markdown bodies, and
//!   cut by display width (node names to 24 columns).

use super::event::{reason_text, EventKind, Severity};
use super::ledger::NotifyLedger;
use super::policy::{ItemKind, OutItem, LATCHED_REASONS};
use super::qq::faces;
use chrono::{FixedOffset, TimeZone};
use std::collections::HashMap;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub const MAX_CHARS: usize = 500;
/// Summary entries shown before 「另有 N 条」.
const MAX_LINES: usize = 5;
/// Summary entries kept when the message is too long (drop stage 3).
const MIN_LINES: usize = 3;
pub const NODE_COLS: usize = 24;
const DETAIL_COLS: usize = 160;
const SUMMARY_REASON_COLS: usize = 60;
const ERROR_HEAD_COLS: usize = 100;
const ERROR_TAIL_COLS: usize = 40;
pub const LABEL_FALLBACK: &str = "（无多数派）";
/// Beyond ordinary confirmation/coalescing, show when the queued fact happened.
const DELAYED_NOTICE_SECS: u64 = 300;

#[derive(Clone, Debug, Default)]
pub struct RenderContext {
    pub now: u64,
    /// Node id of the sending node.
    pub reporter: String,
    pub active_owner: Option<String>,
    /// `（无多数派）`, when this sender only observes its partition.
    pub label: Option<String>,
    pub undelivered: u32,
    pub undelivered_reason: Option<String>,
    pub markdown: bool,
    /// Configured node names by node id (`ClusterNodeSnapshot.name`).
    pub names: HashMap<String, String>,
    /// Resolved items that could not be delivered earlier; attached as
    /// `· ✅ … 已恢复（…，HH:mm 恢复）` lines.
    pub held: Vec<OutItem>,
}

impl RenderContext {
    /// Configured name, or the id when the name is empty or equal to it.
    pub fn node_name(&self, id: &str) -> String {
        let name = self
            .names
            .get(id)
            .map(|name| name.trim())
            .filter(|name| !name.is_empty())
            .unwrap_or(id);
        self.value(name, NODE_COLS)
    }

    /// Clean one interpolated value for this body.
    pub fn value(&self, raw: &str, cols: usize) -> String {
        let text = sanitize(raw, cols);
        if self.markdown {
            markdown_safe(&text)
        } else {
            text
        }
    }
}

pub fn utc8_time(at: u64) -> String {
    utc8(at, "%Y-%m-%d %H:%M")
}

/// `首映开始了` / `开播了`. Shared by C2C `headline`/`summary_line` and group
/// `live_text`.
pub(crate) fn stream_opened_verb(premiere: bool) -> &'static str {
    if premiere {
        "首映开始了"
    } else {
        "开播了"
    }
}

fn stream_opened(item: &OutItem) -> &'static str {
    stream_opened_verb(
        item.extra
            .live
            .as_ref()
            .is_some_and(|live| live.is_premiere),
    )
}

/// One line for a go-live notice: `开播时间：HH:mm` in UTC+8. Missing or
/// unparseable `actualStartTime` omits the line so Holodex's on-schedule
/// "live" cannot invent a clock.
pub fn live_started_line(start_actual: Option<&str>, now: u64) -> Option<String> {
    let at = unix_secs_from_rfc3339(start_actual?)?;
    let clock = short_time(at, now);
    (!clock.is_empty()).then(|| format!("开播时间：{clock}"))
}

pub fn unix_secs_from_rfc3339(value: &str) -> Option<u64> {
    let secs = chrono::DateTime::parse_from_rfc3339(value.trim())
        .ok()?
        .timestamp();
    (secs >= 0).then_some(secs as u64)
}

fn utc8(at: u64, pattern: &str) -> String {
    let offset = FixedOffset::east_opt(8 * 3600).expect("UTC+8 offset");
    offset
        .timestamp_opt(at as i64, 0)
        .single()
        .map(|time| time.format(pattern).to_string())
        .unwrap_or_default()
}

/// Other times in a message: `HH:mm` on the same day, `MM-DD HH:mm`
/// otherwise (spec §10.1).
pub fn short_time(at: u64, now: u64) -> String {
    if utc8(at, "%Y-%m-%d") == utc8(now, "%Y-%m-%d") {
        utc8(at, "%H:%M")
    } else if utc8(at, "%Y") == utc8(now, "%Y") {
        utc8(at, "%m-%d %H:%M")
    } else {
        utc8(at, "%Y-%m-%d %H:%M")
    }
}

pub fn month_day(at: u64) -> String {
    utc8(at, "%m-%d")
}

pub fn duration_text(secs: u64) -> String {
    if secs < 60 {
        format!("{secs} 秒")
    } else if secs < 3600 {
        format!("{} 分钟", secs / 60)
    } else if secs < 86_400 {
        format!("{} 小时 {} 分钟", secs / 3600, (secs % 3600) / 60)
    } else {
        format!("{} 天 {} 小时", secs / 86_400, (secs % 86_400) / 3600)
    }
}

// ---------------------------------------------------------------------------
// Cleaning

/// Strip `scheme://` and turn every domain-like token or IPv4 address into
/// `a[.]b`, so QQ never sees a link (304003).
pub fn delink(raw: &str) -> String {
    let mut text = raw.to_string();
    while let Some(pos) = text.find("://") {
        let start = text[..pos]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
            .map(|i| i + 1)
            .unwrap_or(0);
        text.replace_range(start..pos + 3, "");
    }
    let mut out = String::with_capacity(text.len() + 8);
    let mut token = String::new();
    let flush = |token: &mut String, out: &mut String| {
        if looks_like_host(token) {
            out.push_str(&token.replace('.', "[.]"));
        } else {
            out.push_str(token);
        }
        token.clear();
    };
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
            token.push(ch);
        } else {
            flush(&mut token, &mut out);
            out.push(ch);
        }
    }
    flush(&mut token, &mut out);
    out
}

/// Remove `@` markup from a message body.
///
/// QQ writes a mention as `<@!123>` (or `<@123>`) inside `content`, and a group
/// message that only mentions the bot is nothing but that tag. Leaving it in
/// would feed the model an identifier it cannot interpret, and it would make
/// 查询 and the name match read text the member never typed.
pub(crate) fn strip_mentions(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '<' && chars.peek() == Some(&'@') {
            for next in chars.by_ref() {
                if next == '>' {
                    break;
                }
            }
            continue;
        }
        out.push(character);
    }
    out
}

/// What a human wrote, with the platform's markup turned into words.
///
/// Mentions are dropped and a QQ inline emoji becomes `[表情]`: the model should
/// know a face was sent, but a raw `<faceType=1,faceId=178>` is noise it reads
/// as text and then tries to answer.
pub(crate) fn plain_text(raw: &str) -> String {
    let mentions = strip_mentions(raw);
    let mut out = String::with_capacity(mentions.len());
    let mut chars = mentions.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '<' {
            if starts_with(&chars, "faceType") {
                let mut tag = String::from("faceType");
                for next in chars.by_ref() {
                    if next == '>' {
                        break;
                    }
                    tag.push(next);
                }
                out.push_str(&face_label(&tag));
                continue;
            }
            // Market-face stickers (saved sticker packs) travel as `<mface ...>`
            // on some clients. Left alone, the whole tag reaches the model as
            // gibberish; its `summary` attribute is the only readable name.
            if starts_with(&chars, "mface")
                || starts_with(&chars, "marketFace")
                || starts_with(&chars, "market_face")
            {
                let mut tag = String::new();
                for next in chars.by_ref() {
                    if next == '>' {
                        break;
                    }
                    tag.push(next);
                }
                out.push_str(&market_label(&tag));
                continue;
            }
        }
        out.push(character);
    }
    out.trim().to_string()
}

/// What a face is called, when the platform bothered to say.
pub(crate) const EMOJI_PREFIX: &str = "[表情";

/// The marker `plain_text` writes when a face carries no name.
pub(crate) const EMOJI_MARKER: &str = "[表情]";

/// One face, named when possible.
///
/// QQ ships the display name inside the tag, base64 of `{"text":"[满布问号]"}`.
/// Keeping it is free and tells the model *which* face arrived instead of only
/// that one did: `[表情:满布问号]` is a joke, `[表情]` is noise.
fn face_label(tag: &str) -> String {
    let name = attribute(tag, "ext")
        .and_then(|encoded| {
            let bytes =
                base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded).ok()?;
            let text = serde_json::from_slice::<serde_json::Value>(&bytes).ok()?;
            let text = text.get("text")?.as_str()?.trim().to_string();
            Some(text)
        })
        .map(|text| clean_name(&text))
        .filter(|name| !name.is_empty())
        // `ext` is not on every client. The numeric id is, and QQ's own face
        // table turns it into a name the model can react to.
        .or_else(|| {
            face_id(tag)
                .and_then(faces::name)
                .map(clean_name)
                .filter(|name| !name.is_empty())
        });
    match name {
        Some(name) => format!("{EMOJI_PREFIX}:{name}]"),
        None => EMOJI_MARKER.to_string(),
    }
}

/// The numeric id inside a `<faceType=1,faceId=178>` tag.
fn face_id(tag: &str) -> Option<u16> {
    let rest = tag.split_once("faceId=")?.1.trim_start_matches(['\'', '"']);
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// A sticker name travels in one of several attributes depending on the client.
fn market_label(tag: &str) -> String {
    let name = ["summary", "name", "text"]
        .into_iter()
        .filter_map(|key| attribute(tag, key))
        .map(clean_name)
        .find(|name| !name.is_empty());
    match name {
        Some(name) => format!("{EMOJI_PREFIX}:{name}]"),
        None => EMOJI_MARKER.to_string(),
    }
}

fn attribute<'a>(tag: &'a str, key: &str) -> Option<&'a str> {
    let (_, rest) = tag.split_once(&format!("{key}="))?;
    let quote = rest.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &rest[quote.len_utf8()..];
    let end = rest.find(quote)?;
    Some(&rest[..end])
}

/// Keep a label short and clean: no wrapping brackets, no entities, one line.
fn clean_name(text: &str) -> String {
    let text = text
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    let text = text
        .trim_matches(|c| c == '[' || c == ']')
        .trim()
        .replace(['\n', '\r', '\t'], " ");
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(FACE_NAME_MAX_CHARS)
        .collect()
}

/// A label is a cue, not a caption: long ones are cut rather than dropped.
const FACE_NAME_MAX_CHARS: usize = 12;

/// Whether a line is nothing but faces and whitespace.
///
/// Such a line is a sticker, not a sentence: it gets the same treatment as a
/// picture with no caption, and never a "say that again".
pub(crate) fn emoji_only(text: &str) -> bool {
    let mut rest = text.trim();
    if rest.is_empty() {
        return false;
    }
    while let Some(tail) = rest.strip_prefix(EMOJI_PREFIX) {
        // The prefix is also the head of `[表情包]`, which is a different thing:
        // a face is either bare (`[表情]`) or named (`[表情:名]`).
        match tail.chars().next() {
            Some(']') => rest = tail[1..].trim_start(),
            Some(':') => match tail.find(']') {
                Some(end) => rest = tail[end + 1..].trim_start(),
                None => return false,
            },
            _ => return false,
        }
    }
    rest.is_empty()
}

fn starts_with<'a>(chars: &std::iter::Peekable<std::str::Chars<'a>>, word: &str) -> bool {
    let mut probe = chars.clone();
    word.chars().all(|want| probe.next() == Some(want))
}

fn looks_like_host(token: &str) -> bool {
    let token = token.trim_end_matches('.');
    let labels: Vec<&str> = token.split('.').collect();
    if labels.len() < 2 || labels.iter().any(|label| label.is_empty()) {
        return false;
    }
    let ipv4 = labels.len() == 4
        && labels
            .iter()
            .all(|label| label.len() <= 3 && label.bytes().all(|b| b.is_ascii_digit()));
    let last = labels.last().copied().unwrap_or_default();
    let domain = (2..=24).contains(&last.len()) && last.bytes().all(|b| b.is_ascii_alphabetic());
    ipv4 || domain
}

/// Keep QQ rich-text tags out of interpolated values.
fn fullwidth_angles(text: &str) -> String {
    text.replace('<', "＜").replace('>', "＞")
}

fn markdown_safe(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '*' => '＊',
            '_' => '＿',
            '~' => '～',
            '`' => '｀',
            '[' => '［',
            ']' => '］',
            '(' => '（',
            ')' => '）',
            '#' => '＃',
            '|' => '｜',
            '\\' => '＼',
            '!' => '！',
            other => other,
        })
        .collect()
}

/// Redact before delinking, so removing a URL scheme cannot hide a secret
/// from the shared sanitizer. Then neutralise tags and fit the text budget.
pub fn sanitize(raw: &str, cols: usize) -> String {
    let redacted = crate::logging::safe_text(raw, usize::MAX);
    let cleaned = fullwidth_angles(&delink(&redacted));
    // Combining/zero-width characters must not evade QQ's character limit
    // even when their display width fits in a node-name column budget.
    truncate_chars(&crate::logging::safe_text(&cleaned, cols), cols)
}

/// Cut a long error in the middle: the first `head` and last `tail` columns
/// survive, because exit codes and error codes sit at the end.
pub fn shorten_middle(text: &str, head: usize, tail: usize) -> String {
    if UnicodeWidthStr::width(text) <= head + tail + 1 {
        return text.to_string();
    }
    let mut start = String::new();
    let mut width = 0;
    for ch in text.chars() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + w > head {
            break;
        }
        width += w;
        start.push(ch);
    }
    let mut end: Vec<char> = Vec::new();
    width = 0;
    for ch in text.chars().rev() {
        let w = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + w > tail {
            break;
        }
        width += w;
        end.push(ch);
    }
    end.reverse();
    format!("{start}…{}", end.into_iter().collect::<String>())
}

/// A raw one-line error for `detail`: whitespace collapsed, absolute paths
/// reduced to the file name, then cut in the middle (100 + 40 columns).
pub fn clean_detail(raw: &str) -> String {
    let collapsed: Vec<String> = raw
        .split_whitespace()
        .map(|word| {
            if word.starts_with('/') && word.matches('/').count() > 1 {
                word.rsplit('/').next().unwrap_or(word).to_string()
            } else {
                word.to_string()
            }
        })
        .collect();
    let one_line = crate::logging::safe_text(&collapsed.join(" "), 2000);
    shorten_middle(&one_line, ERROR_HEAD_COLS, ERROR_TAIL_COLS)
}

// ---------------------------------------------------------------------------
// Pieces

fn variant(item: &OutItem) -> &str {
    item.key.splitn(3, ':').nth(2).unwrap_or_default()
}

fn marker(item: &OutItem) -> &'static str {
    match (&item.item, item.kind) {
        (ItemKind::Resolved { .. }, _) => "✅",
        (_, EventKind::StreamLive) => "🟢",
        (_, EventKind::Test) => "🧪",
        _ => match item.severity() {
            Severity::Critical => "🔴",
            Severity::Warning => "🟠",
            Severity::Info => "🔵",
        },
    }
}

fn platform_name(platform: &str) -> &str {
    match platform {
        "youtube" => "YouTube",
        "twitch" => "Twitch",
        "niconico" => "Niconico",
        other => other,
    }
}

fn reason(item: &OutItem, ctx: &RenderContext, cols: usize) -> Option<String> {
    let raw = item.detail.clone().or_else(|| {
        let variant = variant(item);
        (!variant.is_empty()).then(|| reason_text(variant))
    })?;
    Some(ctx.value(&raw, cols))
}

/// `A → B` for a failover, or the node / channel name.
fn subject(item: &OutItem, ctx: &RenderContext) -> String {
    if let Some(live) = &item.extra.live {
        return ctx.value(&live.name, NODE_COLS);
    }
    if item.kind == EventKind::Failover {
        if let Some(old) = &item.extra.old_owner {
            return format!("{} → {}", ctx.node_name(old), ctx.node_name(&item.node));
        }
    }
    ctx.node_name(&item.node)
}

fn headline(item: &OutItem, ctx: &RenderContext) -> String {
    let node = subject(item, ctx);
    if matches!(item.item, ItemKind::Resolved { .. }) {
        return match item.kind {
            EventKind::QuorumLost => format!("{node} 已恢复多数派连接"),
            EventKind::SelfCheckFailing => format!("{node} 的自检已恢复正常"),
            EventKind::NodeDown => format!("{node} 已恢复连接"),
            _ => format!("{node} 的状态已恢复正常"),
        };
    }
    if item.flapping.is_some() {
        return format!("{node} 的状态反复变化");
    }
    match item.kind {
        EventKind::NodeDown => format!("{node} 已失去连接"),
        EventKind::NodeDegraded if LATCHED_REASONS.contains(&variant(item)) => {
            format!("{node} 已暂停转播")
        }
        EventKind::NodeDegraded => format!("{node} 运行异常"),
        EventKind::SelfCheckFailing => format!("{node} 自检未通过"),
        EventKind::QuorumLost => format!("{node} 无法连接多数节点"),
        EventKind::Failover => match item.extra.old_owner.as_deref() {
            Some(old) => format!(
                "转播节点已从 {} 切换到 {}",
                ctx.node_name(old),
                ctx.node_name(&item.node)
            ),
            None => format!("{} 已成为转播节点", ctx.node_name(&item.node)),
        },
        EventKind::StreamLive => format!("{node} {}", stream_opened(item)),
        EventKind::Test => "通知测试".into(),
    }
}

fn reason_sentence(
    item: &OutItem,
    ctx: &RenderContext,
    cols: usize,
    include_state: bool,
) -> Option<String> {
    if item.kind == EventKind::QuorumLost {
        let detail = reason(item, ctx, cols)
            .filter(|detail| detail != "本节点失去多数派")
            .map(|detail| format!("{}。", detail.trim_end_matches('。')))
            .unwrap_or_default();
        return Some(format!("{detail}目前无法确认其他节点的状态。"));
    }
    let Some(detail) = reason(item, ctx, cols) else {
        return include_state.then(|| format!("{}。", headline(item, ctx)));
    };
    let detail = detail.trim_end_matches(['。', '.', '；']);
    let node = ctx.node_name(&item.node);
    let pause = item.kind == EventKind::NodeDegraded && LATCHED_REASONS.contains(&variant(item));
    Some(if include_state && pause {
        format!("{node} 因{detail}暂停了转播。")
    } else if include_state {
        format!("{}（{detail}）。", headline(item, ctx))
    } else if item.kind == EventKind::Failover {
        let old = item.extra.old_owner.as_deref().map(|id| ctx.node_name(id));
        match old {
            Some(old) => format!("{old} {detail}。"),
            None => format!("{detail}。"),
        }
    } else {
        format!("{detail}。")
    })
}

fn occurred_at(item: &OutItem) -> u64 {
    match item.item {
        ItemKind::Resolved { duration_secs } => item.incident_at.saturating_add(duration_secs),
        ItemKind::Alert => item.incident_at,
    }
}

fn held_line(item: &OutItem, ctx: &RenderContext) -> String {
    let duration = match item.item {
        ItemKind::Resolved { duration_secs } => duration_text(duration_secs),
        ItemKind::Alert => String::new(),
    };
    format!(
        "· ✅ {}（异常持续 {}，{} 恢复）",
        headline(item, ctx),
        duration,
        short_time(occurred_at(item), ctx.now)
    )
}

fn summary_line(item: &OutItem, ctx: &RenderContext) -> String {
    match &item.item {
        ItemKind::Resolved { duration_secs } => format!(
            "· ✅ {}，异常持续 {}。",
            headline(item, ctx),
            duration_text(*duration_secs)
        ),
        ItemKind::Alert if item.kind == EventKind::StreamLive => {
            let platform = item
                .extra
                .live
                .as_ref()
                .map(|live| {
                    live.platforms
                        .iter()
                        .map(|p| platform_name(p))
                        .collect::<Vec<_>>()
                        .join("、")
                })
                .unwrap_or_default();
            format!(
                "· 🟢 {} {}（{}）",
                subject(item, ctx),
                stream_opened(item),
                platform
            )
        }
        ItemKind::Alert => {
            let mut line = format!("· {} {}", marker(item), headline(item, ctx));
            if item.flapping.is_some() {
                line.push_str(&format!(
                    "（{} 分钟内出现 {} 次）",
                    super::policy::FLAP_WINDOW_SECS / 60,
                    item.flapping.unwrap_or_default()
                ));
            } else if let Some(reason) = reason(item, ctx, SUMMARY_REASON_COLS) {
                line.push_str(&format!("：{reason}"));
            }
            line
        }
    }
}

/// The parts of one message, assembled under the length budget.
struct Parts {
    first: String,
    time: String,
    body: Vec<String>,
    /// Summary entries (may be cut from 5 to 3).
    items: Vec<String>,
    sender: String,
    undelivered: Option<String>,
    markdown: bool,
}

impl Parts {
    fn assemble(&self, body: &[String], max_items: usize) -> String {
        let mut lines = vec![self.first.clone()];
        if !self.time.is_empty() {
            lines.push(self.time.clone());
        }
        lines.extend(body.iter().cloned());
        lines.extend(self.items.iter().take(max_items).cloned());
        if self.items.len() > max_items {
            lines.push(format!("另有 {} 条", self.items.len() - max_items));
        }
        if let Some(line) = &self.undelivered {
            lines.push(line.clone());
        }
        lines.push(self.sender.clone());
        decorate(lines, self.markdown)
    }

    /// Drop order (spec §10.2): CTA (appended later, only if it fits),
    /// the raw text in brackets, summary entries 5 → 3, then a hard cut of
    /// the middle lines. The sender and undelivered count always survive.
    fn fit(&self) -> String {
        let full = self.assemble(&self.body, MAX_LINES);
        if full.chars().count() <= MAX_CHARS {
            return full;
        }
        let stripped: Vec<String> = self.body.iter().map(|line| strip_brackets(line)).collect();
        let text = self.assemble(&stripped, MAX_LINES);
        if text.chars().count() <= MAX_CHARS {
            return text;
        }
        let text = self.assemble(&stripped, MIN_LINES);
        if text.chars().count() <= MAX_CHARS {
            return text;
        }
        // Hard cut, but only of the middle: the first line, the time and the
        // 未送达 line always survive.
        let fixed = self.assemble(&[], 0);
        let fixed_len = fixed.chars().count();
        let mut middle: Vec<String> = stripped.clone();
        middle.extend(self.items.iter().take(MIN_LINES).cloned());
        let middle = decorate_tail(middle, self.markdown).join("\n");
        let budget = MAX_CHARS.saturating_sub(fixed_len + 2);
        let cut: String = middle.chars().take(budget.saturating_sub(1)).collect();
        let mut lines: Vec<&str> = fixed.lines().collect();
        let cut_line = format!("{cut}…");
        if budget > 1 {
            lines.insert(if self.time.is_empty() { 1 } else { 2 }, &cut_line);
        }
        let text = lines.join("\n");
        truncate_chars(&text, MAX_CHARS)
    }
}

fn strip_brackets(line: &str) -> String {
    match (line.rfind('（'), line.ends_with('）')) {
        (Some(start), true) if start > 0 => line[..start].to_string(),
        _ => line.to_string(),
    }
}

fn decorate(mut lines: Vec<String>, markdown: bool) -> String {
    if markdown {
        if let Some(first) = lines.first_mut() {
            *first = format!("**{first}**");
        }
        for line in lines.iter_mut().skip(1) {
            // An image line stands on its own paragraph: a list-item prefix
            // would land it inside the bullet text.
            if !line.starts_with("![") {
                *line = format!("- {line}");
            }
        }
    }
    lines.join("\n")
}

fn decorate_tail(lines: Vec<String>, markdown: bool) -> Vec<String> {
    if markdown {
        lines.into_iter().map(|line| format!("- {line}")).collect()
    } else {
        lines
    }
}

/** Cut `text` to at most `max` characters, ending in `…` when it was longer. */
/// How much of one answer a single passive reply carries.
///
/// A message lends at most four replies (`outbound::PASSIVE_MAX`), so this is
/// a quarter of the longest answer worth sending. It also stays under what QQ
/// accepts in one group message with room for its own escaping.
pub const CHUNK_CHARS: usize = 1200;

/// Split an answer into pieces that each fit `limit` characters.
///
/// Boundaries are line boundaries, and two things are never cut: a fenced code
/// block and a run of table rows. Only a single line longer than `limit` is
/// split mid-line, because that is the one case with no boundary to use.
pub fn chunk(text: &str, limit: usize) -> Vec<String> {
    let limit = limit.max(1);
    let mut chunks = Vec::new();
    let mut current = String::new();
    for block in blocks(text) {
        if block.trim().is_empty() {
            // A blank line is the preferred break: remember it, and let the
            // next block decide whether it still fits.
            if !current.is_empty() && !current.ends_with('\n') {
                current.push('\n');
            }
            continue;
        }
        let block = block.trim_end_matches(['\n', ' ']);
        let width = block.chars().count();
        let joined = if current.trim().is_empty() {
            width
        } else {
            current.chars().count() + 1 + width
        };
        if joined > limit && !current.trim().is_empty() {
            flush(&mut current, &mut chunks);
        }
        if width > limit {
            for piece in split_line(block, limit) {
                flush(&mut current, &mut chunks);
                chunks.push(piece);
            }
            continue;
        }
        if !current.trim().is_empty() {
            current.push('\n');
        }
        current.push_str(block);
    }
    flush(&mut current, &mut chunks);
    chunks
}

fn flush(current: &mut String, chunks: &mut Vec<String>) {
    let text = current.trim_end_matches(['\n', ' ', '\t']);
    if !text.trim().is_empty() {
        chunks.push(text.to_string());
    }
    current.clear();
}

fn split_line(line: &str, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut piece = String::new();
    for ch in line.chars() {
        if piece.chars().count() == limit {
            out.push(piece);
            piece = String::new();
        }
        piece.push(ch);
    }
    if !piece.is_empty() {
        out.push(piece);
    }
    out
}

/// Groups of lines that must not be separated: a fenced code block, a run of
/// table rows, or a single line.
fn blocks(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut open_fence: Option<&str> = None;
    let mut block = String::new();
    let mut table = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        let marker = if trimmed.starts_with("```") {
            Some("```")
        } else if trimmed.starts_with("~~~") {
            Some("~~~")
        } else {
            None
        };
        let in_table = trimmed.starts_with('|') || trimmed.starts_with("| ");
        match open_fence {
            Some(fence) => {
                push_line(&mut block, line);
                if marker == Some(fence) {
                    open_fence = None;
                    out.push(std::mem::take(&mut block));
                }
                continue;
            }
            None => {
                if let Some(fence) = marker {
                    out.push(std::mem::take(&mut block));
                    table = false;
                    push_line(&mut block, line);
                    open_fence = Some(fence);
                    continue;
                }
            }
        }
        if in_table {
            push_line(&mut block, line);
            table = true;
            continue;
        }
        if table && !block.is_empty() {
            out.push(std::mem::take(&mut block));
            table = false;
        }
        out.push(std::mem::take(&mut block));
        out.push(line.to_string());
    }
    if !block.is_empty() {
        out.push(block);
    }
    out
}

fn push_line(block: &mut String, line: &str) {
    if !block.is_empty() {
        block.push('\n');
    }
    block.push_str(line);
}

pub(crate) fn clip(text: &str, max: usize) -> String {
    truncate_chars(text, max)
}

fn truncate_chars(text: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max - 1).collect();
    out.push('…');
    out
}

// ---------------------------------------------------------------------------
// Render

/// One message for a coalesced batch (already sorted worst first).
pub fn render(batch: &[OutItem], ctx: &RenderContext) -> String {
    let label = if ctx
        .label
        .as_deref()
        .is_some_and(|label| label.contains("无多数派"))
    {
        LABEL_FALLBACK
    } else {
        ""
    };
    let reporter = ctx.node_name(&ctx.reporter);
    let owner = ctx
        .active_owner
        .as_deref()
        .map(|owner| ctx.node_name(owner));
    let undelivered = (ctx.undelivered > 0).then(|| {
        let reason = ctx
            .undelivered_reason
            .as_deref()
            .map(|reason| format!("（{}）", ctx.value(reason, 60)))
            .unwrap_or_default();
        format!("另有 {} 条通知未送达{}", ctx.undelivered, reason)
    });
    // QQ already timestamps delivery. Preserve the event time only when a
    // queued message waited long enough for delivery time to be misleading.
    let earliest = batch.iter().map(occurred_at).min();
    let combined =
        earliest.is_some() && batch.iter().any(|item| Some(occurred_at(item)) != earliest);
    let delayed = batch
        .iter()
        .any(|item| ctx.now.saturating_sub(item.queued_at) >= DELAYED_NOTICE_SECS);
    let time = earliest
        .filter(|_| combined || delayed)
        .map(|at| {
            let what = if batch
                .iter()
                .all(|item| matches!(item.item, ItemKind::Resolved { .. }))
            {
                if combined {
                    "最早恢复于"
                } else {
                    "恢复于"
                }
            } else if combined {
                "最早发生于"
            } else {
                "发生于"
            };
            format!("{what} {} (UTC+8)", utc8_time(at))
        })
        .unwrap_or_default();
    let held: Vec<String> = ctx.held.iter().map(|item| held_line(item, ctx)).collect();
    let mut parts = Parts {
        first: String::new(),
        time,
        body: Vec::new(),
        items: Vec::new(),
        sender: format!("发送节点：{reporter}"),
        undelivered,
        markdown: ctx.markdown,
    };
    match batch {
        [] if held.is_empty() => return String::new(),
        [] => {
            parts.first = format!("{label}✅ {} 项异常已恢复", held.len());
            parts.items = held;
        }
        [item] => {
            single(item, ctx, label, owner.as_deref(), &mut parts);
            parts.items = held;
        }
        items => {
            summary(items, ctx, label, &mut parts);
            parts.items.extend(held);
        }
    }
    parts.fit()
}

/// Cover images are the only URLs allowed into a message: the QQ side fetches
/// them itself, so anything that is not a plain public https link (or would
/// break the markdown image syntax) is dropped instead of sent.
pub(crate) fn is_public_image_url(url: &str) -> bool {
    const IMAGE_URL_MAX: usize = 200;
    let url = url.trim();
    url.len() <= IMAGE_URL_MAX
        && url.starts_with("https://")
        && !url
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control() || "()[]<>\"'".contains(ch))
}

fn single(
    item: &OutItem,
    ctx: &RenderContext,
    label: &str,
    owner: Option<&str>,
    parts: &mut Parts,
) {
    parts.first = format!("{label}{} {}", marker(item), headline(item, ctx));
    match (&item.item, item.kind) {
        (ItemKind::Resolved { duration_secs }, _) => {
            let mut extra = format!("本次异常持续 {}", duration_text(*duration_secs));
            if item.suppressed > 0 {
                extra.push_str(&format!("，期间重复 {} 次", item.suppressed));
            }
            if let Some(owner) =
                owner.filter(|_| ctx.active_owner.as_deref() != Some(item.node.as_str()))
            {
                extra.push_str(&format!("，当前转播节点仍为 {owner}"));
            }
            parts.body.push(format!("{extra}。"));
        }
        (_, EventKind::Test) => {
            parts.body = vec!["这是一条 bilistream 测试消息，收到即说明 QQ 通知可用。".to_string()];
        }
        (_, EventKind::StreamLive) => {
            if let Some(live) = &item.extra.live {
                let platform = live
                    .platforms
                    .iter()
                    .map(|p| platform_name(p))
                    .collect::<Vec<_>>()
                    .join("、");
                // The cover leads the body; plain text never shows the URL.
                if ctx.markdown {
                    if let Some(url) = live
                        .thumbnail
                        .as_deref()
                        .filter(|url| is_public_image_url(url))
                    {
                        parts.body.push(format!("![封面 #320px #180px]({url})"));
                    }
                }
                if let Some(stream_title) = live.title.as_deref().filter(|t| !t.trim().is_empty()) {
                    parts.body.push(format!(
                        "{platform} · {}",
                        ctx.value(stream_title, DETAIL_COLS)
                    ));
                } else if !platform.is_empty() {
                    parts.body.push(platform);
                }
                if let Some(line) = live_started_line(live.start_actual.as_deref(), ctx.now) {
                    parts.body.push(line);
                }
            }
        }
        (_, EventKind::Failover) => {
            if let Some(reason) = reason_sentence(item, ctx, DETAIL_COLS, false) {
                parts.body.push(reason);
            }
        }
        _ if item.flapping.is_some() => {
            parts.body.push(format!(
                "{} 分钟内已出现 {} 次异常。",
                super::policy::FLAP_WINDOW_SECS / 60,
                item.flapping.unwrap_or_default()
            ));
        }
        _ => {
            if let Some(reason) = reason_sentence(item, ctx, DETAIL_COLS, false) {
                let lasted = ctx.now.saturating_sub(item.incident_at);
                if lasted >= 30 {
                    parts
                        .body
                        .push(format!("{reason}异常已持续 {}。", duration_text(lasted)));
                } else {
                    parts.body.push(reason);
                }
            }
            if item.suppressed > 0 {
                parts
                    .body
                    .push(format!("期间重复 {} 次。", item.suppressed));
            }
        }
    }
}

fn summary(items: &[OutItem], ctx: &RenderContext, label: &str, parts: &mut Parts) {
    let alerts: Vec<&OutItem> = items
        .iter()
        .filter(|item| item.item == ItemKind::Alert)
        .collect();
    let all_resolved = alerts.is_empty();
    let all_live =
        !alerts.is_empty() && alerts.iter().all(|item| item.kind == EventKind::StreamLive);
    let top = alerts.iter().map(|item| item.severity()).max();
    let head_marker = if all_resolved {
        "✅"
    } else if all_live {
        "🟢"
    } else {
        match top {
            Some(Severity::Critical) => "🔴",
            Some(Severity::Warning) => "🟠",
            _ => "🔵",
        }
    };
    let failover = alerts
        .iter()
        .find(|item| item.kind == EventKind::Failover && item.extra.old_owner.is_some());
    let first_node = alerts.first().map(|item| item.node.as_str());
    let same_node = !all_live
        && first_node.is_some()
        && alerts
            .iter()
            .all(|item| Some(item.node.as_str()) == first_node)
        && alerts.len() >= 2;
    let incident_title = if let Some(item) = failover {
        headline(item, ctx)
    } else if all_resolved {
        format!("{} 项异常已恢复", items.len())
    } else if all_live {
        format!("{} 个关注频道开播了", alerts.len())
    } else if same_node {
        format!(
            "{} 有 {} 项异常",
            ctx.node_name(&alerts[0].node),
            alerts.len()
        )
    } else {
        format!("集群异常（{} 条）", items.len())
    };
    parts.first = format!("{label}{head_marker} {incident_title}");
    let related = failover.and_then(|failover| {
        items.iter().find(|item| {
            item.item == ItemKind::Alert
                && matches!(item.kind, EventKind::NodeDown | EventKind::NodeDegraded)
                && failover.extra.old_owner.as_deref() == Some(item.node.as_str())
                && reason(item, ctx, DETAIL_COLS) == reason(failover, ctx, DETAIL_COLS)
        })
    });
    if let Some(item) = related.or(failover.copied()) {
        if let Some(reason) = reason_sentence(item, ctx, DETAIL_COLS, related.is_some()) {
            parts.body.push(reason);
        }
    }
    parts.items = items
        .iter()
        .filter(|item| {
            !failover.is_some_and(|head| std::ptr::eq(*item, *head))
                && !related.is_some_and(|detail| std::ptr::eq(*item, detail))
        })
        .map(|item| summary_line(item, ctx))
        .collect();
}

/// Last-resort body when QQ rejects the content (design §7 ContentRejected).
/// It still carries the 未送达 count, so a delivery always reports it.
pub fn minimal(batch: &[OutItem], ctx: &RenderContext) -> String {
    let critical = batch
        .iter()
        .filter(|item| item.severity() == Severity::Critical && item.item == ItemKind::Alert)
        .count();
    let mut text = format!(
        "bilistream 通知 {} 条（严重 {} 条），请查看面板",
        batch.len().max(1),
        critical
    );
    if batch
        .iter()
        .any(|item| item.kind == EventKind::QuorumLost && item.item == ItemKind::Alert)
    {
        text.push_str("（无法连接多数节点）");
    }
    if ctx.undelivered > 0 {
        text.push_str(&format!("；另有 {} 条通知未送达", ctx.undelivered));
    }
    with_sender(&text, &ctx.node_name(&ctx.reporter))
}

/// Plain notices and command replies reserve space for the current sender.
/// Called at rendering time, so a pending notice never keeps a former sender.
pub fn with_sender(body: &str, sender: &str) -> String {
    let footer = format!("发送节点：{}", sanitize(sender, NODE_COLS));
    let body = truncate_chars(body, MAX_CHARS.saturating_sub(footer.chars().count() + 1));
    format!("{body}\n{footer}")
}

// ---------------------------------------------------------------------------
// Call-to-action lines (spec §6). Appended by the sink once it knows the
// mode, and only when they fit (they are the first thing dropped).

pub fn wakeup_cta(ledger: &NotifyLedger, now: u64) -> String {
    match ledger.wakeup_after_use(now) {
        Some((left, next)) if left > 0 => {
            let next = next
                .map(|at| format!("（下次 {} 起可用）", month_day(at)))
                .unwrap_or_default();
            format!("这是唤醒推送，30 天内还剩 {left} 次{next}。回复任意消息即可恢复正常推送。")
        }
        Some(_) => "这是最后一次唤醒推送。回复任意消息即可恢复正常推送。".to_string(),
        None => "这是唤醒推送（QQ 互动召回）。回复任意消息即可恢复正常推送。".to_string(),
    }
}

pub fn last_reply_cta() -> String {
    "本轮可回复次数已用完。回复任意消息即可恢复正常推送。".to_string()
}

pub fn with_cta(body: &str, cta: Option<&str>, markdown: bool) -> String {
    let Some(cta) = cta else {
        return body.to_string();
    };
    let line = if markdown {
        format!("- {cta}")
    } else {
        cta.to_string()
    };
    if body.chars().count() + 1 + line.chars().count() <= MAX_CHARS {
        match body.rsplit_once('\n') {
            Some((text, footer))
                if footer.starts_with("发送节点：") || footer.starts_with("- 发送节点：") =>
            {
                format!("{text}\n{line}\n{footer}")
            }
            _ => format!("{body}\n{line}"),
        }
    } else {
        body.to_string()
    }
}

#[cfg(test)]
#[path = "format_tests.rs"]
mod tests;
