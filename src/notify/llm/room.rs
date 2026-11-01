//! The recent group transcript.
//!
//! Two readers share it. The participation judge gets the full room, including
//! other bots and the sentence somebody used to ask the bot to stop. The reply
//! prompt gets a smaller, member-only excerpt: what the group said while the
//! bot was quiet, capped so it cannot crowd out the actual conversation.
//!
//! Raw openids never leave this module. A member is a short stable tag derived
//! from the openid, so both readers can follow one person across lines without
//! being handed an account identifier.

use std::collections::hash_map::DefaultHasher;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};

/// How many lines the judge reads. Small on purpose: a judge prompt is paid on
/// every unaddressed message, and old chatter stops being evidence quickly.
pub(crate) const LOG_LINES: usize = 24;
/// One line of chat is clamped to this many characters before it reaches the
/// judge. A pasted essay is not more informative than its first sentence.
pub(crate) const LOG_TEXT_CHARS: usize = 120;
/// A second cap, on the whole transcript. A room of 24 long lines would
/// otherwise grow the judge prompt without bound.
pub(crate) const LOG_TOTAL_CHARS: usize = 2 * 1024;
/// How many member lines the reply prompt borrows from the room. The reply
/// already carries six of its own turns; ten more lines are enough to hear the
/// conversation the bot was not part of without turning the prompt into a log
/// dump.
pub(crate) const REPLY_LINES: usize = 10;
/// The reply excerpt's own character cap, labels included. Kept well under the
/// 4 KB history budget so it can never push the actual exchange out.
pub(crate) const REPLY_CHARS: usize = 600;
/// A quote counts as one of our lines by its words alone only from this many
/// characters up: 「哈哈哈哈」 is something anyone could have said.
const QUOTE_MATCH_CHARS: usize = 6;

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
    pub(crate) text: String,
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
    /// The QQ message id, used to merge the `@` event and the ordinary group
    /// event for the same message.
    pub(crate) msg_id: String,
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
            text: clamp_text(text.into()),
            addressed,
            stop: false,
            sticker,
            notice: false,
            msg_id: msg_id.into(),
            quote: None,
        }
    }

    /// The same line, quoting `quote`.
    pub(crate) fn quoting(mut self, quote: Option<Quoted>) -> Self {
        self.quote = quote.map(|quote| Quoted {
            text: clamp_text(quote.text),
            ..quote
        });
        self
    }

    pub(crate) fn bot(at: u64, text: impl Into<String>, msg_id: impl Into<String>) -> Self {
        Self {
            at,
            speaker: Speaker::Bot,
            text: clamp_text(text.into()),
            addressed: false,
            stop: false,
            sticker: false,
            notice: false,
            msg_id: msg_id.into(),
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
            text: clamp_text(text.into()),
            addressed: false,
            stop: false,
            sticker: false,
            notice: true,
            msg_id: msg_id.into(),
            quote: None,
        }
    }

    pub(crate) fn other_bot(at: u64, text: impl Into<String>, msg_id: impl Into<String>) -> Self {
        Self {
            at,
            speaker: Speaker::OtherBot,
            text: clamp_text(text.into()),
            addressed: false,
            stop: false,
            sticker: false,
            notice: false,
            msg_id: msg_id.into(),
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
    /// already in the recent tail updates that line instead of adding a second
    /// copy. Callers must not charge attention twice for one message.
    pub(crate) fn push(&mut self, line: LogLine) -> bool {
        if !line.msg_id.is_empty() {
            for old in self.lines.iter_mut().rev().take(8) {
                if old.msg_id == line.msg_id {
                    old.addressed |= line.addressed;
                    old.stop |= line.stop;
                    old.notice |= line.notice;
                    if old.quote.is_none() {
                        old.quote = line.quote;
                    }
                    if old.text.is_empty() {
                        old.text = line.text;
                    }
                    return false;
                }
            }
        }
        self.lines.push_back(line);
        while self.lines.len() > LOG_LINES {
            self.lines.pop_front();
        }
        while self.chars() > LOG_TOTAL_CHARS && self.lines.len() > 1 {
            self.lines.pop_front();
        }
        true
    }

    pub(crate) fn lines(&self) -> impl Iterator<Item = &LogLine> {
        self.lines.iter()
    }

    pub(crate) fn last(&self) -> Option<&LogLine> {
        self.lines.back()
    }

    /// The line before the current one. Continue is an adjacency rule: the
    /// bot's own line must be the message immediately before this one.
    pub(crate) fn penultimate(&self) -> Option<&LogLine> {
        let mut iter = self.lines.iter().rev();
        iter.next()?;
        iter.next()
    }

    pub(crate) fn len(&self) -> usize {
        self.lines.len()
    }

    /// Whether `text` is, word for word, one of our own recent lines: the
    /// fallback for a quote whose message we never got a handle on. Notices
    /// count — a quote of a go-live notice is a question about it.
    pub(crate) fn said_by_bot(&self, text: &str) -> bool {
        let text = clamp_text(text.to_string());
        text.chars().count() >= QUOTE_MATCH_CHARS
            && self
                .lines
                .iter()
                .any(|line| line.speaker == Speaker::Bot && line.text == text)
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

    /// The member-only excerpt the reply prompt may see.
    ///
    /// This is deliberately narrower than the judge's view: no bot lines (the
    /// history already replays those), no other bots, no stickers, and never
    /// the member line that opened this turn — that one is already the current
    /// user message. Newest lines win when the budget runs out.
    pub(crate) fn reply_excerpt(&self, skip_msg_id: &str) -> Vec<LogLine> {
        let mut kept = Vec::new();
        let mut used = 0usize;
        for line in self.lines.iter().rev() {
            if line.msg_id == skip_msg_id
                || !matches!(line.speaker, Speaker::Member(_))
                || line.sticker
                || line.text.trim().is_empty()
            {
                continue;
            }
            let cost = line.text.chars().count() + line.speaker.label().chars().count() + 2;
            if used + cost > REPLY_CHARS {
                break;
            }
            used += cost;
            kept.push(line.clone());
            if kept.len() == REPLY_LINES {
                break;
            }
        }
        kept.reverse();
        kept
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
                    line.speaker.label(),
                    line.text,
                    addressed
                )
            })
            .collect()
    }

    fn chars(&self) -> usize {
        self.lines
            .iter()
            .map(|line| {
                let quoted = line
                    .quote
                    .as_ref()
                    .map_or(0, |quote| quote.text.chars().count());
                line.text.chars().count() + quoted + 8
            })
            .sum()
    }
}

fn clamp_text(text: String) -> String {
    let flat = text.replace(['\r', '\n'], " ");
    let flat = flat.trim();
    if flat.chars().count() <= LOG_TEXT_CHARS {
        return flat.to_string();
    }
    let mut clipped: String = flat.chars().take(LOG_TEXT_CHARS).collect();
    clipped.push('…');
    clipped
}

#[cfg(test)]
mod tests {
    use super::*;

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
        for index in 0..(LOG_LINES + 5) {
            log.push(LogLine::member(
                index as u64,
                Some("speaker"),
                format!("line {index}"),
                false,
                false,
                format!("id-{index}"),
            ));
        }
        assert_eq!(log.len(), LOG_LINES);
        assert_eq!(log.last().map(|line| line.text.as_str()), Some("line 28"));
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

    #[test]
    fn the_penultimate_line_is_the_one_before_the_current_one() {
        let mut log = RoomLog::default();
        log.push(LogLine::member(1, Some("a"), "一", false, false, "1"));
        log.push(LogLine::bot(2, "二", "2"));
        log.push(LogLine::member(3, Some("b"), "三", false, false, "3"));
        assert_eq!(log.penultimate().map(|line| line.text.as_str()), Some("二"));
    }

    #[test]
    fn the_reply_excerpt_is_members_only_and_skips_the_current_line() {
        let mut log = RoomLog::default();
        log.push(LogLine::member(
            1,
            Some("a"),
            "刚才那波团战",
            false,
            false,
            "m1",
        ));
        log.push(LogLine::bot(2, "我觉得能打", "b1"));
        log.push(LogLine::other_bot(3, "别的 bot 在说话", "o1"));
        log.push(LogLine::member(4, Some("b"), "", false, true, "s1"));
        log.push(LogLine::member(
            5,
            Some("c"),
            "大肥鱼你觉得呢",
            true,
            false,
            "m2",
        ));
        let excerpt = log.reply_excerpt("m2");
        assert_eq!(excerpt.len(), 1);
        assert_eq!(excerpt[0].text, "刚才那波团战");
        assert!(matches!(excerpt[0].speaker, Speaker::Member(_)));
    }

    #[test]
    fn the_reply_excerpt_is_bounded_by_lines_and_characters() {
        let mut log = RoomLog::default();
        for index in 0..20 {
            log.push(LogLine::member(
                index as u64,
                Some("speaker"),
                "这是一条足够长的群聊消息，用来把字数预算撑满。",
                false,
                false,
                format!("id-{index}"),
            ));
        }
        let excerpt = log.reply_excerpt("id-19");
        assert_eq!(excerpt.len(), REPLY_LINES);
        let chars: usize = excerpt
            .iter()
            .map(|line| line.text.chars().count() + line.speaker.label().chars().count() + 2)
            .sum();
        assert!(chars <= REPLY_CHARS, "{chars}");
        assert_eq!(
            excerpt.last().map(|line| line.msg_id.as_str()),
            Some("id-18")
        );
    }
}
