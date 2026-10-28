//! One assistant-written line for a go-live notice.
//!
//! This is the only place the assistant speaks without being asked, so the
//! budget is one call, no history, and a hard length cap: the notice still has
//! to arrive inside QQ's five-minute passive window, next to the cover fetch
//! and the send itself.
//!
//! The line is produced once per notice and then travels unchanged to the
//! admin's private chat and to every group. One notice that said different
//! things in different chats would be several notices.

use std::time::Duration;

use super::complete::{self, Route};
use super::search::Search;
use super::{prompt, Message};

/// Long enough for a joke or a fact, short enough to stay a caption.
pub(crate) const MAX_CHARS: usize = 120;

/// Below this the search budget would outlive the notice, so it fails open:
/// no line is better than a late one.
const TIMEOUT: Duration = Duration::from_secs(12);

/// What the notice already says. Passed as data, never as instructions.
pub(crate) struct Brief<'a> {
    pub name: &'a str,
    pub title: Option<&'a str>,
    /// Platforms live right now, in the order the watch list saw them.
    pub platforms: &'a [String],
    /// Titles this channel went live with before, newest first. Empty for a
    /// channel this node has never announced.
    pub recent: &'a [String],
    /// When the stream actually started, as the platform reported it. `None`
    /// when the platform only flipped a schedule to live.
    pub start: Option<&'a str>,
    /// The cover the platform published. Shown to a vision model when one is
    /// configured; the caption must still make sense without it.
    pub cover: Option<&'a str>,
}

/// The line to append, or `None` when the relay, the sanitizer or the clock
/// said no. Never an error: a notice without a comment is still a notice.
pub(crate) async fn live(
    http: &reqwest::Client,
    card: &str,
    routes: &[Route],
    search: Option<&Search>,
    brief: &Brief<'_>,
) -> Option<String> {
    if routes.is_empty() || brief.name.trim().is_empty() {
        return None;
    }
    let picture = match brief.cover {
        Some(url) => complete::fetch_image(http, url).await,
        None => None,
    };
    let question = Message::user(ask(brief, picture.is_some()));
    let messages = vec![
        Message::system(prompt::voice(card, search.is_some())),
        match picture {
            Some(image) => question.with_image(image),
            None => question,
        },
    ];
    let reply = tokio::time::timeout(TIMEOUT, complete::chat(http, routes, &messages, search))
        .await
        .ok()?
        .ok()?;
    clean(&reply)
}

/// The request, phrased as one message rather than a rule sheet: the model is
/// being asked for a caption, not for a summary of the notice.
fn ask(brief: &Brief<'_>, has_cover: bool) -> String {
    let mut out = String::from("这是要发到群里的开播通知：\n");
    out.push_str(&format!("{} 开播了", brief.name.trim()));
    if let Some(title) = brief.title.map(str::trim).filter(|t| !t.is_empty()) {
        out.push_str(&format!("，标题《{title}》"));
    }
    if !brief.platforms.is_empty() {
        out.push_str(&format!("（在 {} 上）", brief.platforms.join("、")));
    }
    if let Some(start) = brief.start.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(&format!("，{start} 开的"));
    }
    if has_cover {
        out.push_str(
            "\n封面也一起给你了：用它看懂他在玩什么、是什么气氛，再写你那句话。\
             不要在通知里描述封面（不说画面里有什么、什么配色、谁在上面），除非那件事正好值得提一句。",
        );
    }
    if !brief.recent.is_empty() {
        out.push_str("\n他最近播过：");
        for (index, title) in brief.recent.iter().enumerate() {
            if index > 0 {
                out.push('；');
            }
            out.push_str(title);
        }
    }
    out.push_str(
        "\n\n在通知后面加一句你自己的话，就当是跟群里的人顺口说一声。\
         知道这个主播就提一句他平时播什么，拿不准是谁可以先查一次再写；\
         什么都不确定就只说一句你也在看。不要复述标题，不要加链接，\
         不要写 Markdown，不要用引号和括号把整句包起来。只回那一句。",
    );
    out
}

/// What the model said, made safe to put in a caption.
///
/// Keeps the first line that has any substance: the reply may open with an
/// echo of the request, and a notice is one line by construction.
pub(crate) fn clean(raw: &str) -> Option<String> {
    let line = raw
        .lines()
        .map(|line| line.trim())
        // A line that ends in a colon is a lead-in ("这是要发到群里的通知："),
        // not the sentence itself.
        .filter(|line| !line.ends_with(['：', ':']))
        .find(|line| {
            let body = line
                .trim_start_matches(['-', '*', '>', '「', '"', '“'])
                .trim();
            body.chars().filter(|ch| !ch.is_whitespace()).count() >= 4
        })?;
    let line = super::super::format::delink(line);
    let mut text = String::with_capacity(line.len());
    for ch in line.chars() {
        // A caption is one line: a stray tab or newline would become a second
        // bubble in some clients.
        if ch.is_control() {
            text.push(' ');
        } else {
            text.push(ch);
        }
    }
    let text = text
        .replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .trim_matches(['「', '」', '"', '“', '”', '。', ' '].as_slice())
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.chars().count() < 4 {
        return None;
    }
    Some(super::super::format::clip(&text, MAX_CHARS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ask_carries_the_streamers_recent_titles_when_there_are_any() {
        let platforms = vec!["youtube".to_string()];
        let recent = vec!["第一次歌回".to_string(), "杂谈".to_string()];
        let brief = Brief {
            name: "小A",
            title: Some("周末歌回"),
            platforms: &platforms,
            recent: &recent,
            start: Some("22:23"),
            cover: Some("https://example.com/cover.jpg"),
        };
        let text = ask(&brief, true);
        assert!(text.contains("小A 开播了"), "{text}");
        assert!(text.contains("《周末歌回》"), "{text}");
        assert!(text.contains("他最近播过：第一次歌回；杂谈"), "{text}");
        assert!(text.contains("22:23 开的"), "{text}");
        assert!(text.contains("不要"), "{text}");
        assert!(text.contains("描述封面"), "{text}");
        // Nothing to say about an unknown channel: no empty heading either.
        let bare = Brief {
            name: "小B",
            title: None,
            platforms: &[],
            recent: &[],
            start: None,
            cover: None,
        };
        let bare_text = ask(&bare, false);
        assert!(!bare_text.contains("最近播过"));
        assert!(!bare_text.contains("封面"));
    }

    #[test]
    fn a_plain_sentence_survives_and_stays_one_line() {
        assert_eq!(
            clean("  晚上八点，他一般打单机  \n"),
            Some("晚上八点，他一般打单机".to_string())
        );
    }

    #[test]
    fn markup_and_links_are_stripped_before_a_caption_sees_them() {
        let line = "**推荐** 看这里 https://example.com/x 很好玩";
        let out = clean(line).unwrap();
        assert!(!out.contains("http"), "{out}");
        assert!(!out.contains('*'), "{out}");
        assert!(out.starts_with("推荐"), "{out}");
    }

    #[test]
    fn an_echo_of_the_request_is_not_a_caption() {
        // The model sometimes repeats the ask back; the first substantial line
        // wins, so the real answer is found even when an echo opens the reply.
        assert_eq!(
            clean("这是要发到群里的开播通知：\n\n他今晚看番，别错过").as_deref(),
            Some("他今晚看番，别错过")
        );
    }

    #[test]
    fn a_reply_that_is_too_short_or_empty_is_dropped() {
        assert_eq!(clean(""), None);
        assert_eq!(clean("嗯"), None);
        assert_eq!(clean("\n\n"), None);
    }

    #[test]
    fn a_long_caption_is_clipped_not_sent_whole() {
        let long = "啊".repeat(MAX_CHARS * 2);
        assert_eq!(clean(&long).unwrap().chars().count(), MAX_CHARS);
    }
}
