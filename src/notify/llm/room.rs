//! The recent group transcript.
//!
//! Two readers share it. The participation judge gets a short, tightly clamped
//! view of the whole room ([`RoomLog::judge_view`]), including other bots and
//! the sentence somebody used to ask the bot to stop. The reply prompt gets the
//! room as one chronological transcript ([`RoomLog::transcript`]): members, the
//! bot's own lines and its notices in the order the group saw them, so the
//! model never has to stitch two histories back together.
//!
//! Lines are stored at nearly full length and clamped when they are rendered:
//! the judge's caps describe what a judge prompt can afford, not what the room
//! said.
//!
//! Raw openids never leave this module. A member is a short stable tag derived
//! from the openid, so both readers can follow one person across lines without
//! being handed an account identifier.

use std::collections::hash_map::DefaultHasher;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};

use crate::ai_usage::{Omission, OmissionKind};

/// How many lines the judge reads. Small on purpose: a judge prompt is paid on
/// every unaddressed message, and old chatter stops being evidence quickly.
pub(crate) const LOG_LINES: usize = 24;
/// One line of chat is clamped to this many characters before it reaches the
/// judge. A pasted essay is not more informative than its first sentence.
pub(crate) const LOG_TEXT_CHARS: usize = 120;
/// A second cap, on the judge's whole view. A room of 24 long lines would
/// otherwise grow the judge prompt without bound.
pub(crate) const LOG_TOTAL_CHARS: usize = 2 * 1024;
/// What one stored line may hold. A reply the group saw is up to 500
/// characters; keeping most of it is what lets the next reply know what it
/// said.
const STORE_TEXT_CHARS: usize = 400;
/// Storage bounds. Wider than any reader's budget so a reader can always
/// choose, and still small: the log lives in RAM per group.
const STORE_LINES: usize = 40;
const STORE_CHARS: usize = 8 * 1024;
/// Rendered caps for the reply transcript: a member line, one of ours, and the
/// quote a line carries. Our own lines get more room because a follow-up is
/// usually about what we just said.
const TRANSCRIPT_MEMBER_CHARS: usize = 200;
const TRANSCRIPT_BOT_CHARS: usize = 400;
const TRANSCRIPT_QUOTE_CHARS: usize = 40;
/// A silence this long between two lines is worth telling the model about:
/// the conversation before it is probably a different one.
pub(crate) const GAP_SECS: u64 = 600;
/// A quote counts as one of our lines by its words alone only from this many
/// characters up: 「哈哈哈哈」 is something anyone could have said.
const QUOTE_MATCH_CHARS: usize = 6;

/// How much of the room one reply may read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TranscriptBudget {
    pub(crate) lines: usize,
    pub(crate) chars: usize,
    /// Lines older than this are a past conversation, not context.
    pub(crate) idle_secs: u64,
}

impl Default for TranscriptBudget {
    fn default() -> Self {
        Self::from_config(&crate::notify::config::LlmMemory::default())
    }
}

impl TranscriptBudget {
    pub(crate) fn from_config(mem: &crate::notify::config::LlmMemory) -> Self {
        let mem = mem.sanitized();
        Self {
            lines: mem.room_lines as usize,
            chars: mem.room_chars as usize,
            idle_secs: mem.idle_secs,
        }
    }
}

/// Who said a line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Speaker {
    /// A human, identified by a short stable tag, never by their openid.
    Member(u16),
    /// This bot.
    Bot,
    /// A different bot in the same group.
    OtherBot,
}

impl Speaker {
    /// How the speaker is named inside the judge prompt.
    pub(crate) fn label(self) -> String {
        match self {
            Self::Member(0) => "群友".to_string(),
            Self::Member(tag) => format!("群友#{tag:03x}"),
            Self::Bot => "你".to_string(),
            Self::OtherBot => "别的bot".to_string(),
        }
    }
}

/// A stable, non-reversible short tag for a group member.
///
/// `None` (the gateway did not tell us who spoke) gets the anonymous label.
/// The tag is deliberately small: collisions only merge two quiet speakers in
/// the judge's view, and a collision is much cheaper than a leaked openid.
pub(crate) fn member_label(author: Option<&str>) -> u16 {
    let Some(author) = author else {
        return 0;
    };
    let mut hasher = DefaultHasher::new();
    author.hash(&mut hasher);
    (hasher.finish() & 0x0fff) as u16
}

/// The message a line quotes, reduced to what a prompt may show.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Quoted {
    /// The quoted text, scrubbed and clamped like a line, with a mark for a
    /// picture or a voice note. Empty when QQ sent the handle but not the text.
    pub(crate) text: String,
    /// The quoted message was one of ours.
    pub(crate) ours: bool,
}

/// One line of the transcript.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LogLine {
    pub(crate) at: u64,
    pub(crate) speaker: Speaker,
    pub(crate) observed_name: Option<super::memory::ObservedName>,
    pub(crate) relay_context: Option<crate::notify::relay_context::RelayContext>,
    pub(crate) text: String,
    /// Bounded display material, separate from the member's own words.
    pub(crate) rich_summary: String,
    /// The line named or quoted this bot.
    pub(crate) addressed: bool,
    /// The line asked this bot to stop. Filled in by the participation book,
    /// because only it knows whether the line was addressed to the bot.
    pub(crate) stop: bool,
    /// The line carried a sticker or an emoji-only body.
    pub(crate) sticker: bool,
    /// The line was an automated go-live notice, not something the bot said
    /// in conversation. It belongs in the transcript (memory recall reads it),
    /// but it must not count as the bot's previous turn for Continue.
    pub(crate) notice: bool,
    pub(crate) operational: bool,
    /// The QQ message id, used to merge the `@` event and the ordinary group
    /// event for the same message.
    pub(crate) msg_id: String,
    /// Exact platform reply handle, never inferred from neighboring speakers.
    pub(crate) reply_to: Option<String>,
    /// The message this line quotes. Without it a reply such as 「真的吗」 is
    /// half a sentence to every reader of the log.
    pub(crate) quote: Option<Quoted>,
}

impl LogLine {
    pub(crate) fn member(
        at: u64,
        author: Option<&str>,
        text: impl Into<String>,
        addressed: bool,
        sticker: bool,
        msg_id: impl Into<String>,
    ) -> Self {
        Self {
            at,
            speaker: Speaker::Member(member_label(author)),
            observed_name: None,
            relay_context: None,
            text: text.into().trim().to_owned(),
            rich_summary: String::new(),
            addressed,
            stop: false,
            sticker,
            notice: false,
            operational: false,
            msg_id: msg_id.into(),
            reply_to: None,
            quote: None,
        }
    }

    pub(crate) fn with_reply_to(mut self, id: Option<String>) -> Self {
        self.reply_to =
            id.filter(|id| !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control));
        self
    }

    pub(crate) fn with_name(mut self, name: Option<super::memory::ObservedName>) -> Self {
        if matches!(self.speaker, Speaker::Member(_)) {
            self.observed_name = name;
        }
        self
    }

    pub(crate) fn with_relay_context(
        mut self,
        context: Option<crate::notify::relay_context::RelayContext>,
    ) -> Self {
        if matches!(self.speaker, Speaker::Member(_)) {
            self.relay_context =
                context.filter(|context| context.valid_for(context.room_id, self.at));
        }
        self
    }

    pub(crate) fn with_operation(mut self, operational: bool) -> Self {
        self.operational = operational;
        self
    }

    pub(crate) fn learnable(&self) -> bool {
        matches!(self.speaker, Speaker::Member(_))
            && !self.notice
            && !self.operational
            && !self.sticker
            && !self.text.trim().is_empty()
    }

    pub(crate) fn speaker_label(&self) -> String {
        let tag = self.speaker.label();
        match &self.observed_name {
            Some(name) if matches!(self.speaker, Speaker::Member(_)) => {
                format!("{tag}（{}）", name.value)
            }
            _ => tag,
        }
    }

    /// The same line, quoting `quote`.
    pub(crate) fn quoting(mut self, quote: Option<Quoted>) -> Self {
        self.quote = quote.map(|quote| Quoted {
            text: store_text(quote.text),
            ..quote
        });
        self
    }

    pub(crate) fn with_rich(mut self, summary: Option<String>) -> Self {
        self.rich_summary = summary
            .map(|summary| {
                crate::notify::format::clip(
                    &store_text(summary),
                    STORE_TEXT_CHARS.saturating_sub(self.text.chars().count()),
                )
            })
            .unwrap_or_default();
        self
    }

    pub(crate) fn bot(at: u64, text: impl Into<String>, msg_id: impl Into<String>) -> Self {
        Self {
            at,
            speaker: Speaker::Bot,
            observed_name: None,
            relay_context: None,
            text: store_text(text.into()),
            rich_summary: String::new(),
            addressed: false,
            stop: false,
            sticker: false,
            notice: false,
            operational: false,
            msg_id: msg_id.into(),
            reply_to: None,
            quote: None,
        }
    }

    /// A go-live notice this bot posted to the group. It is a bot line for the
    /// transcript, but not a turn: nobody is expected to answer it, and it
    /// must not become the "our last line" Continue looks for.
    pub(crate) fn notice(at: u64, text: impl Into<String>, msg_id: impl Into<String>) -> Self {
        Self {
            at,
            speaker: Speaker::Bot,
            observed_name: None,
            relay_context: None,
            text: store_text(text.into()),
            rich_summary: String::new(),
            addressed: false,
            stop: false,
            sticker: false,
            notice: true,
            operational: false,
            msg_id: msg_id.into(),
            reply_to: None,
            quote: None,
        }
    }

    pub(crate) fn other_bot(at: u64, text: impl Into<String>, msg_id: impl Into<String>) -> Self {
        Self {
            at,
            speaker: Speaker::OtherBot,
            observed_name: None,
            relay_context: None,
            text: store_text(text.into()),
            rich_summary: String::new(),
            addressed: false,
            stop: false,
            sticker: false,
            notice: false,
            operational: false,
            msg_id: msg_id.into(),
            reply_to: None,
            quote: None,
        }
    }
}

/// The transcript itself: bounded, de-duplicated, oldest lines fall off first.
#[derive(Clone, Debug, Default)]
pub(crate) struct RoomLog {
    lines: VecDeque<LogLine>,
}

impl RoomLog {
    /// Append a line and say whether it was new. A message can arrive twice —
    /// once as `GROUP_AT_MESSAGE` and once as `GROUP_MESSAGE_CREATE` — so an id
    /// already in the bounded transcript updates that line instead of adding a second
    /// copy. Callers must not charge attention twice for one message.
    pub(crate) fn push(&mut self, mut line: LogLine) -> bool {
        line.text = store_text(line.text);
        if !line.msg_id.is_empty() {
            for old in self.lines.iter_mut().rev() {
                if old.msg_id == line.msg_id {
                    old.addressed |= line.addressed;
                    old.stop |= line.stop;
                    old.notice |= line.notice;
                    old.operational |= line.operational;
                    // A positively associated Bili echo may arrive after the
                    // initial unconfirmed sighting with the same platform ID.
                    if line.speaker == Speaker::Bot {
                        old.speaker = Speaker::Bot;
                    }
                    if old.observed_name.is_none() && old.speaker == line.speaker {
                        old.observed_name = line.observed_name;
                    }
                    if old.reply_to.is_none() {
                        old.reply_to = line.reply_to;
                    }
                    if old.quote.is_none() {
                        old.quote = line.quote;
                    }
                    if old.text.is_empty() {
                        old.text = line.text;
                    }
                    if old.rich_summary.is_empty() {
                        old.rich_summary = line.rich_summary;
                    }
                    old.rich_summary = crate::notify::format::clip(
                        &old.rich_summary,
                        STORE_TEXT_CHARS.saturating_sub(old.text.chars().count()),
                    );
                    self.trim();
                    return false;
                }
            }
        }
        self.lines.push_back(line);
        self.trim();
        true
    }

    fn trim(&mut self) {
        while self.lines.len() > STORE_LINES {
            self.lines.pop_front();
        }
        while self.chars() > STORE_CHARS && self.lines.len() > 1 {
            self.lines.pop_front();
        }
    }

    /// Our newest reply (not a notice), clamped for the judge, and when it was
    /// said.
    pub(crate) fn last_ours(&self) -> Option<(String, u64)> {
        self.lines
            .iter()
            .rev()
            .find(|line| line.speaker == Speaker::Bot && !line.notice)
            .map(|line| (clip(&line.text, LOG_TEXT_CHARS), line.at))
    }

    /// What the judge reads: the newest lines under the judge's own caps, each
    /// line and quote clamped again, oldest first. The judge prompt is paid on
    /// every unaddressed message, so it gets the room's gist, not its essays.
    pub(crate) fn judge_view(&self) -> Vec<LogLine> {
        let mut kept = Vec::new();
        let mut used = 0usize;
        for line in self.lines.iter().rev() {
            if kept.len() == LOG_LINES {
                break;
            }
            let mut line = line.clone();
            line.text = clip(&line.text, LOG_TEXT_CHARS);
            line.rich_summary = crate::notify::format::clip(
                &line.rich_summary,
                LOG_TEXT_CHARS.saturating_sub(line.text.chars().count()),
            );
            if let Some(quote) = line.quote.as_mut() {
                quote.text = clip(&quote.text, LOG_TEXT_CHARS);
            }
            let cost = line_cost(&line);
            // The newest line is the candidate itself: it always goes in.
            if !kept.is_empty() && used + cost > LOG_TOTAL_CHARS {
                break;
            }
            used += cost;
            kept.push(line);
        }
        kept.reverse();
        kept
    }

    /// The room as the reply prompt reads it: one transcript, oldest first.
    ///
    /// Members, our own lines, our notices and other bots keep the order the
    /// group saw them in. Left out: the line that opened this turn (it is the
    /// user turn), stickers and empty lines (noise to a text model), and
    /// anything older than the idle window (a past conversation). Newest lines
    /// win the budget; our own newest line is kept even when it falls outside
    /// it, because a follow-up is usually about it, and the lines dropped
    /// between it and the rest are counted so the prompt can say so.
    pub(crate) fn transcript(
        &self,
        skip_msg_id: &str,
        now: u64,
        budget: TranscriptBudget,
    ) -> Transcript {
        let eligible: Vec<&LogLine> = self
            .lines
            .iter()
            .rev()
            .filter(|line| {
                line.msg_id != skip_msg_id
                    && !line.sticker
                    && (!line.text.trim().is_empty() || !line.rich_summary.is_empty())
                    && now.saturating_sub(line.at) <= budget.idle_secs
            })
            .collect();
        let (rendered, clipped_chars): (Vec<LogLine>, Vec<usize>) =
            eligible.iter().map(|line| for_transcript(line)).unzip();
        let mut take = 0usize;
        let mut used = 0usize;
        for line in &rendered {
            let cost = line_cost(line);
            if take == budget.lines || used + cost > budget.chars {
                break;
            }
            used += cost;
            take += 1;
        }
        let ours = rendered
            .iter()
            .position(|line| line.speaker == Speaker::Bot && !line.notice);
        let mut kept: Vec<Said> = rendered[..take]
            .iter()
            .cloned()
            .map(|line| Said {
                line,
                gap_before_secs: None,
                skipped_before: 0,
            })
            .collect();
        let mut kept_indices: Vec<usize> = (0..take).collect();
        if let Some(index) = ours.filter(|index| *index >= take) {
            let line = rendered[index].clone();
            let cost = line_cost(&line);
            let mut dropped = 0usize;
            while !kept.is_empty() && (used + cost > budget.chars || kept.len() >= budget.lines) {
                if let Some(oldest) = kept.pop() {
                    kept_indices.pop();
                    used = used.saturating_sub(line_cost(&oldest.line));
                    dropped += 1;
                }
            }
            if let Some(oldest_kept) = kept.last_mut() {
                oldest_kept.skipped_before = (index - take + dropped) as u32;
            }
            kept.push(Said {
                line,
                gap_before_secs: None,
                skipped_before: 0,
            });
            kept_indices.push(index);
        }
        let mut omissions = Vec::new();
        let skipped = eligible.len().saturating_sub(kept.len());
        if skipped > 0 {
            omissions.push(Omission {
                kind: OmissionKind::TranscriptLines,
                items: Some(skipped as u32),
                chars: None,
            });
        }
        let clipped: Vec<usize> = kept_indices
            .iter()
            .map(|index| clipped_chars[*index])
            .filter(|chars| *chars > 0)
            .collect();
        if !clipped.is_empty() {
            omissions.push(Omission {
                kind: OmissionKind::TranscriptCharacters,
                items: Some(clipped.len() as u32),
                chars: Some(clipped.iter().sum::<usize>() as u64),
            });
        }
        kept.reverse();
        for index in 1..kept.len() {
            let gap = kept[index].line.at.saturating_sub(kept[index - 1].line.at);
            if gap >= GAP_SECS && kept[index].skipped_before == 0 {
                kept[index].gap_before_secs = Some(gap);
            }
        }
        let quiet_for = kept
            .last()
            .map(|said| now.saturating_sub(said.line.at))
            .filter(|quiet| *quiet >= GAP_SECS);
        Transcript {
            said: kept,
            quiet_for,
            omissions,
        }
    }

    pub(crate) fn lines(&self) -> impl Iterator<Item = &LogLine> {
        self.lines.iter()
    }

    pub(crate) fn last(&self) -> Option<&LogLine> {
        self.lines.back()
    }

    pub(crate) fn len(&self) -> usize {
        self.lines.len()
    }

    /// Whether `text` is, word for word, one of our own recent lines: the
    /// fallback for a quote whose message we never got a handle on. Notices
    /// count — a quote of a go-live notice is a question about it.
    ///
    /// Compared on the first [`LOG_TEXT_CHARS`] characters: what QQ hands back
    /// as the quoted text and what we stored may be clipped at different
    /// lengths, and agreeing on that much is already word for word.
    pub(crate) fn said_by_bot(&self, text: &str) -> bool {
        let text = clip(&store_text(text.to_string()), LOG_TEXT_CHARS);
        text.chars().count() >= QUOTE_MATCH_CHARS
            && self.lines.iter().any(|line| {
                line.speaker == Speaker::Bot && clip(&line.text, LOG_TEXT_CHARS) == text
            })
    }

    /// What the line `msg_id` quoted, while that line is still in the log.
    pub(crate) fn quote_of(&self, msg_id: &str) -> Option<Quoted> {
        self.lines
            .iter()
            .rev()
            .find(|line| line.msg_id == msg_id)?
            .quote
            .clone()
    }

    /// For tests and debug logs; the judge reads the structured lines.
    #[cfg(test)]
    pub(crate) fn render(&self, now: u64) -> Vec<String> {
        self.lines
            .iter()
            .map(|line| {
                let addressed = if line.addressed {
                    "（对你说的）"
                } else {
                    ""
                };
                format!(
                    "-{}s {}: {}{}",
                    now.saturating_sub(line.at),
                    line.speaker_label(),
                    line.text,
                    addressed
                )
            })
            .collect()
    }

    fn chars(&self) -> usize {
        self.lines.iter().map(line_cost).sum()
    }
}

/// One reply-transcript line: the line as rendered, plus what the prompt needs
/// to say about the silence or the cut before it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Said {
    pub(crate) line: LogLine,
    /// Seconds of silence since the previous kept line, when worth saying.
    pub(crate) gap_before_secs: Option<u64>,
    /// Lines left out between the previous kept line and this one.
    pub(crate) skipped_before: u32,
}

/// The reply prompt's view of the room.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Transcript {
    pub(crate) said: Vec<Said>,
    /// Seconds since the newest kept line, when the room has been quiet long
    /// enough that the current message probably starts something new.
    pub(crate) quiet_for: Option<u64>,
    pub(crate) omissions: Vec<Omission>,
}

#[cfg(test)]
impl Transcript {
    pub(crate) fn is_empty(&self) -> bool {
        self.said.is_empty()
    }
}

/// A line clamped for the reply transcript.
fn for_transcript(line: &LogLine) -> (LogLine, usize) {
    let cap = if line.speaker == Speaker::Bot {
        TRANSCRIPT_BOT_CHARS
    } else {
        TRANSCRIPT_MEMBER_CHARS
    };
    let mut line = line.clone();
    let mut omitted_chars = line.text.chars().count().saturating_sub(cap);
    line.text = clip(&line.text, cap);
    let rich_cap = cap.saturating_sub(line.text.chars().count());
    let rich_chars = line.rich_summary.chars().count();
    if rich_chars > rich_cap {
        omitted_chars += rich_chars.saturating_sub(rich_cap.saturating_sub(1));
    }
    line.rich_summary = crate::notify::format::clip(&line.rich_summary, rich_cap);
    if let Some(quote) = line.quote.as_mut() {
        omitted_chars += quote
            .text
            .chars()
            .count()
            .saturating_sub(TRANSCRIPT_QUOTE_CHARS);
        quote.text = clip(&quote.text, TRANSCRIPT_QUOTE_CHARS);
    }
    (line, omitted_chars)
}

/// What a line costs once rendered: label, words, quote, and the punctuation
/// around them. Shared by every budget so they agree on what "full" means.
fn line_cost(line: &LogLine) -> usize {
    let quoted = line
        .quote
        .as_ref()
        .map_or(0, |quote| quote.text.chars().count());
    line.speaker_label().chars().count()
        + line.text.chars().count()
        + line.rich_summary.chars().count()
        + quoted
        + 8
}

/// Flatten to one line and keep at most [`STORE_TEXT_CHARS`] characters.
fn store_text(text: String) -> String {
    let flat = text.replace(['\r', '\n'], " ");
    clip(flat.trim(), STORE_TEXT_CHARS)
}

/// The first `cap` characters, with an ellipsis when something was cut.
fn clip(text: &str, cap: usize) -> String {
    if text.chars().count() <= cap {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(cap).collect();
    clipped.push('…');
    clipped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rich_only_lines_keep_one_summary_and_share_the_existing_budgets() {
        let mut log = RoomLog::default();
        let line = LogLine::member(10, None, "", false, false, "rich")
            .with_rich(Some("分享材料：今晚练习".into()));
        assert!(log.push(LogLine::member(10, None, "", false, false, "rich")));
        assert!(!log.push(line.clone()));
        assert!(!log.push(line));
        assert_eq!(log.len(), 1);
        assert_eq!(log.last().unwrap().rich_summary, "分享材料：今晚练习");
        let transcript = log.transcript("next", 11, TranscriptBudget::default());
        assert_eq!(transcript.said.len(), 1);
        assert_eq!(transcript.said[0].line.rich_summary, "分享材料：今晚练习");
        log.push(
            LogLine::member(12, None, "字".repeat(110), false, false, "long")
                .with_rich(Some("材".repeat(300))),
        );
        for line in log.judge_view() {
            assert!(
                line.text.chars().count() + line.rich_summary.chars().count() <= LOG_TEXT_CHARS + 1
            );
        }
        assert!(log.chars() <= STORE_CHARS);
    }

    #[test]
    fn members_are_labelled_without_the_openid() {
        let a = member_label(Some("openid-a"));
        assert_eq!(a, member_label(Some("openid-a")));
        assert_ne!(a, member_label(Some("openid-b")));
        let label = Speaker::Member(a).label();
        assert!(!label.contains("openid-a"), "{label}");
        assert_eq!(Speaker::Member(0).label(), "群友");
    }

    #[test]
    fn a_quote_matches_our_words_only_when_they_are_long_enough_to_be_ours() {
        let mut log = RoomLog::default();
        log.push(LogLine::bot(1, "在的", "b1"));
        log.push(LogLine::bot(2, "今晚八点开播，记得来", "b2"));
        log.push(LogLine::member(
            3,
            Some("openid-a"),
            "我觉得这把能赢",
            false,
            false,
            "m1",
        ));
        assert!(log.said_by_bot("今晚八点开播，记得来"));
        assert!(
            log.said_by_bot("  今晚八点开播，记得来\n"),
            "比较前和行一样压空白"
        );
        assert!(!log.said_by_bot("在的"), "两个字谁都说过，不算引用我们");
        assert!(!log.said_by_bot("我觉得这把能赢"), "群友说的话不是我们的");
        assert!(!log.said_by_bot(""));
    }

    #[test]
    fn a_quote_survives_the_second_delivery_of_its_line() {
        let mut log = RoomLog::default();
        let quoted = Quoted {
            text: "原话".into(),
            ours: false,
        };
        // The `@` event came first without the quote, the full event carries it.
        log.push(LogLine::member(
            1,
            Some("openid-a"),
            "这是谁",
            true,
            false,
            "m1",
        ));
        log.push(
            LogLine::member(1, Some("openid-a"), "这是谁", false, false, "m1")
                .quoting(Some(quoted.clone())),
        );
        assert_eq!(log.len(), 1);
        assert_eq!(log.quote_of("m1"), Some(quoted));
        assert_eq!(log.quote_of("m2"), None);
    }

    #[test]
    fn the_log_keeps_only_the_newest_lines() {
        let mut log = RoomLog::default();
        for index in 0..(STORE_LINES + 5) {
            log.push(LogLine::member(
                index as u64,
                Some("speaker"),
                format!("line {index}"),
                false,
                false,
                format!("id-{index}"),
            ));
        }
        assert_eq!(log.len(), STORE_LINES);
        assert_eq!(log.last().map(|line| line.text.as_str()), Some("line 44"));
    }

    #[test]
    fn a_duplicate_message_updates_flags_instead_of_appending() {
        let mut log = RoomLog::default();
        log.push(LogLine::member(
            10,
            Some("speaker"),
            "",
            false,
            true,
            "same-id",
        ));
        log.push(LogLine::member(
            10,
            Some("speaker"),
            "嗯？",
            true,
            false,
            "same-id",
        ));
        assert_eq!(log.len(), 1);
        let line = log.last().expect("one line");
        assert!(line.addressed);
        assert_eq!(line.text, "嗯？");
    }

    #[test]
    fn rendering_marks_lines_addressed_to_the_bot() {
        let mut log = RoomLog::default();
        log.push(LogLine::member(
            100,
            Some("speaker"),
            "大肥鱼？",
            true,
            false,
            "1",
        ));
        log.push(LogLine::bot(105, "在。", "2"));
        let rendered = log.render(112);
        assert_eq!(rendered.len(), 2);
        assert!(rendered[0].contains("（对你说的）"), "{}", rendered[0]);
        assert!(rendered[1].starts_with("-7s 你:"), "{}", rendered[1]);
    }

    fn member(at: u64, who: &str, text: &str, id: &str) -> LogLine {
        LogLine::member(at, Some(who), text, false, false, id)
    }

    #[test]
    fn duplicate_delivery_preserves_operational_eligibility_without_hiding_transcript() {
        let mut log = RoomLog::default();
        assert!(log.push(member(10, "viewer", "%查询", "command").with_operation(true)));
        assert!(!log.push(member(10, "viewer", "%查询", "command")));
        assert!(!log.lines[0].learnable());
        assert_eq!(log.lines.len(), 1);
        assert!(log.push(member(11, "viewer", "这场比赛很好看", "chat")));
        assert!(log.lines[1].learnable());
        assert_eq!(
            log.transcript("new", 12, TranscriptBudget::default())
                .said
                .len(),
            2
        );
    }

    #[test]
    fn duplicate_delivery_keeps_the_first_frozen_relay_context() {
        use crate::notify::relay_context::{RelayContext, RelaySource};
        let mut context = RelayContext {
            room_id: 370627,
            source: RelaySource {
                node_id: "producer".into(),
                platform: "TW".into(),
                channel_id: "source".into(),
                stream_id: Some("episode-one".into()),
            },
            title: "LTK 正赛前讨论".into(),
            observed_at: 100,
        };
        let mut log = RoomLog::default();
        assert!(log.push(
            member(100, "viewer", "正赛在周末", "chat").with_relay_context(Some(context.clone()))
        ));
        context.title = "后来的节目".into();
        assert!(!log.push(
            member(100, "viewer", "正赛在周末", "chat").with_relay_context(Some(context.clone()))
        ));
        assert_eq!(
            log.lines[0].relay_context.as_ref().unwrap().title,
            "LTK 正赛前讨论"
        );
        assert!(log.push(member(100, "viewer", "周末", "missing")));
        assert!(
            !log.push(member(100, "viewer", "周末", "missing").with_relay_context(Some(context)))
        );
        assert!(log.lines[1].relay_context.is_none());
    }

    fn texts(transcript: &Transcript) -> Vec<String> {
        transcript
            .said
            .iter()
            .map(|said| said.line.text.clone())
            .collect()
    }

    #[test]
    fn the_transcript_keeps_everyone_in_order_and_skips_the_current_line() {
        let mut log = RoomLog::default();
        log.push(member(1, "a", "刚才那波团战", "m1"));
        log.push(LogLine::bot(2, "我觉得能打", "b1"));
        log.push(LogLine::other_bot(3, "别的 bot 在说话", "o1"));
        log.push(LogLine::member(4, Some("b"), "", false, true, "s1"));
        log.push(LogLine::notice(5, "某某开播了", "n1"));
        log.push(LogLine::member(
            6,
            Some("c"),
            "大肥鱼你觉得呢",
            true,
            false,
            "m2",
        ));
        let transcript = log.transcript("m2", 10, TranscriptBudget::default());
        assert_eq!(
            texts(&transcript),
            [
                "刚才那波团战",
                "我觉得能打",
                "别的 bot 在说话",
                "某某开播了"
            ]
        );
        assert_eq!(transcript.said[1].line.speaker, Speaker::Bot);
        assert!(transcript.said[3].line.notice);
        assert_eq!(transcript.quiet_for, None);
        assert!(transcript.omissions.is_empty());
    }

    #[test]
    fn the_transcript_drops_a_past_conversation() {
        let mut log = RoomLog::default();
        log.push(member(100, "a", "昨天的话题", "m1"));
        log.push(member(5_000, "b", "现在的话题", "m2"));
        log.push(member(5_010, "c", "当前这句", "m3"));
        let budget = TranscriptBudget::default();
        let transcript = log.transcript("m3", 5_010, budget);
        assert_eq!(texts(&transcript), ["现在的话题"]);
        assert!(transcript.omissions.is_empty());
        let empty = log.transcript("m3", 5_010 + budget.idle_secs + 1, budget);
        assert!(empty.is_empty());
    }

    #[test]
    fn the_transcript_marks_a_long_silence() {
        let mut log = RoomLog::default();
        log.push(member(100, "a", "早上好", "m1"));
        log.push(member(100 + GAP_SECS + 60, "b", "下午好", "m2"));
        log.push(member(100 + GAP_SECS + 70, "c", "当前", "m3"));
        let transcript = log.transcript("m3", 100 + GAP_SECS + 70, TranscriptBudget::default());
        assert_eq!(transcript.said[0].gap_before_secs, None);
        assert_eq!(transcript.said[1].gap_before_secs, Some(GAP_SECS + 60));
        let quiet = log.transcript("m3", 100 + 3 * GAP_SECS, TranscriptBudget::default());
        assert!(quiet.quiet_for.is_some());
    }

    #[test]
    fn the_transcript_keeps_our_last_line_when_the_room_was_busy() {
        let mut log = RoomLog::default();
        log.push(LogLine::bot(1, "OreApo 是两个人的组合", "b1"));
        for index in 0..30 {
            log.push(member(
                2 + index,
                "a",
                &format!("闲聊 {index}"),
                &format!("m{index}"),
            ));
        }
        log.push(member(40, "b", "你刚才说的组合是谁", "cur"));
        let budget = TranscriptBudget {
            lines: 6,
            chars: 2400,
            idle_secs: 1800,
        };
        let transcript = log.transcript("cur", 40, budget);
        assert_eq!(transcript.said.len(), 6);
        assert_eq!(transcript.said[0].line.text, "OreApo 是两个人的组合");
        assert_eq!(transcript.said[1].skipped_before, 25);
        assert_eq!(transcript.said[5].line.text, "闲聊 29");
        assert_eq!(
            transcript.omissions,
            vec![Omission {
                kind: OmissionKind::TranscriptLines,
                items: Some(25),
                chars: None,
            }]
        );
    }

    #[test]
    fn transcript_omissions_count_only_locally_eligible_budget_losses() {
        let mut log = RoomLog::default();
        log.push(member(1, "a", "过期", "old"));
        log.push(member(90, "a", "甲", "one"));
        log.push(member(91, "b", "乙", "two"));
        log.push(LogLine::member(92, None, "贴纸", false, true, "sticker"));
        log.push(member(93, "c", "", "empty"));
        log.push(member(94, "d", "丙", "three"));
        log.push(member(95, "e", "当前", "current"));
        let transcript = log.transcript(
            "current",
            100,
            TranscriptBudget {
                lines: 2,
                chars: 1000,
                idle_secs: 30,
            },
        );
        assert_eq!(texts(&transcript), ["乙", "丙"]);
        assert!(transcript.said.iter().all(|said| said.skipped_before == 0));
        assert_eq!(
            transcript.omissions,
            vec![Omission {
                kind: OmissionKind::TranscriptLines,
                items: Some(1),
                chars: None,
            }]
        );
        let transcript = log.transcript(
            "current",
            100,
            TranscriptBudget {
                lines: 10,
                chars: 20,
                idle_secs: 30,
            },
        );
        assert_eq!(texts(&transcript), ["丙"]);
        assert_eq!(
            transcript.omissions,
            vec![Omission {
                kind: OmissionKind::TranscriptLines,
                items: Some(2),
                chars: None,
            }]
        );
    }

    #[test]
    fn transcript_character_omissions_measure_retained_rows_and_quote_clips() {
        let mut log = RoomLog::default();
        log.push(
            member(1, "a", &"字".repeat(300), "long").quoting(Some(Quoted {
                text: "引".repeat(70),
                ours: false,
            })),
        );
        log.push(member(2, "b", &"文".repeat(150), "rich").with_rich(Some("料".repeat(100))));
        let transcript = log.transcript(
            "next",
            3,
            TranscriptBudget {
                lines: 10,
                chars: 2000,
                idle_secs: 30,
            },
        );
        assert_eq!(
            transcript.said[0].line.text,
            format!("{}…", "字".repeat(200))
        );
        assert_eq!(
            transcript.said[0].line.quote.as_ref().unwrap().text,
            format!("{}…", "引".repeat(40))
        );
        assert_eq!(
            transcript.said[1].line.rich_summary,
            format!("{}…", "料".repeat(49))
        );
        assert_eq!(
            transcript.omissions,
            vec![Omission {
                kind: OmissionKind::TranscriptCharacters,
                items: Some(2),
                chars: Some(181),
            }]
        );
        let only_rich = log.transcript(
            "next",
            3,
            TranscriptBudget {
                lines: 1,
                chars: 2000,
                idle_secs: 30,
            },
        );
        assert_eq!(
            only_rich.omissions,
            vec![
                Omission {
                    kind: OmissionKind::TranscriptLines,
                    items: Some(1),
                    chars: None
                },
                Omission {
                    kind: OmissionKind::TranscriptCharacters,
                    items: Some(1),
                    chars: Some(51)
                },
            ]
        );
    }

    #[test]
    fn transcript_omissions_do_not_invent_evicted_history() {
        let mut log = RoomLog::default();
        for index in 0..45 {
            log.push(member(index, "a", "短句", &format!("id-{index}")));
        }
        assert_eq!(log.len(), 40);
        let transcript = log.transcript(
            "next",
            50,
            TranscriptBudget {
                lines: 40,
                chars: 8000,
                idle_secs: 100,
            },
        );
        assert_eq!(transcript.said.len(), 40);
        assert!(transcript.omissions.is_empty());
    }

    #[test]
    fn the_transcript_is_bounded_and_clamps_lines_for_the_prompt() {
        let mut log = RoomLog::default();
        let long = "长".repeat(STORE_TEXT_CHARS + 50);
        for index in 0..20 {
            log.push(member(index, "a", &long, &format!("id-{index}")));
        }
        let budget = TranscriptBudget::default();
        let transcript = log.transcript("id-19", 20, budget);
        let used: usize = transcript
            .said
            .iter()
            .map(|said| line_cost(&said.line))
            .sum();
        assert!(used <= budget.chars, "{used}");
        assert!(transcript
            .said
            .iter()
            .all(|said| said.line.text.chars().count() == TRANSCRIPT_MEMBER_CHARS + 1));
        assert_eq!(
            transcript.said.last().map(|said| said.line.msg_id.as_str()),
            Some("id-18")
        );
    }

    #[test]
    fn stored_lines_are_long_but_the_judge_still_sees_short_ones() {
        let mut log = RoomLog::default();
        let long = "字".repeat(300);
        log.push(LogLine::bot(1, long.clone(), "b1"));
        assert_eq!(log.last().map(|line| line.text.chars().count()), Some(300));
        for index in 0..30 {
            log.push(member(2 + index, "a", &long, &format!("m{index}")));
        }
        let view = log.judge_view();
        assert!(view.len() <= LOG_LINES);
        assert!(view
            .iter()
            .all(|line| line.text.chars().count() <= LOG_TEXT_CHARS + 1));
        let total: usize = view.iter().map(line_cost).sum();
        assert!(total <= LOG_TOTAL_CHARS, "{total}");
        assert_eq!(view.last().map(|line| line.msg_id.as_str()), Some("m29"));
    }

    #[test]
    fn a_quote_of_a_long_reply_is_still_ours() {
        let mut log = RoomLog::default();
        let reply = "这是一段很长的回答，".repeat(30);
        log.push(LogLine::bot(1, reply.clone(), "b1"));
        assert!(log.said_by_bot(&reply));
        let head: String = reply.chars().take(LOG_TEXT_CHARS + 30).collect();
        assert!(log.said_by_bot(&head));
    }
}
