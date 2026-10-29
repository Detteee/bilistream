//! The recent group transcript, kept only for the participation judge.
//!
//! The reply prompt deliberately never sees this: it is a judge input, not
//! conversational context. What makes it worth keeping is exactly what the
//! normal memory drops — the lines the bot chose not to answer, other bots,
//! and the sentence somebody used to ask it to stop.
//!
//! Raw openids never leave this module. A member is a short stable tag derived
//! from the openid, so the judge can follow one person across lines without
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
    /// The QQ message id, used to merge the `@` event and the ordinary group
    /// event for the same message.
    pub(crate) msg_id: String,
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
            msg_id: msg_id.into(),
        }
    }

    pub(crate) fn bot(at: u64, text: impl Into<String>, msg_id: impl Into<String>) -> Self {
        Self {
            at,
            speaker: Speaker::Bot,
            text: clamp_text(text.into()),
            addressed: false,
            stop: false,
            sticker: false,
            msg_id: msg_id.into(),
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
            msg_id: msg_id.into(),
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
            .map(|line| line.text.chars().count() + 8)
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
}
