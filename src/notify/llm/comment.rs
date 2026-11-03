//! One assistant-written line for a go-live notice.
//!
//! This is the only place the assistant speaks without being asked, so the
//! budget is one call, no history, no search, and a hard length cap: the notice
//! still has to arrive inside QQ's five-minute passive window, next to the
//! cover fetch and the send itself.
//!
//! No search on purpose. A search turn spends a second relay call and most of
//! the clock, and the caption only needs a sentence about a streamer the
//! notice already names. The prompt says what the notice knows; asking the
//! model to look the streamer up made a slow relay into no caption at all.
//!
//! The line is produced once per notice and then travels unchanged to the
//! admin's private chat and to every group. One notice that said different
//! things in different chats would be several notices.
//!
//! When there is no line the caller gets a [`Miss`] rather than a bare `None`:
//! from the outside, "the switch is off", "the relay was too slow" and "the
//! reply was unusable" all look the same unless the attempt says so.

use super::complete::{self, Fail, Route};
use super::search::Search;
use super::{prompt, Message};

/// Long enough for a joke or a fact, short enough to stay a caption.
pub(crate) const MAX_CHARS: usize = 120;

/// Why a notice went out without its line.
///
/// Safe to log as-is: no URL, no key, no reply text. The caller turns it into
/// one Chinese sentence; a missing caption should be diagnosable from the log
/// alone.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Miss {
    /// Several notices were merged into one send; one line cannot speak for all.
    Several,
    /// The go-live carries no title, cover or start time to write about.
    NoDetail,
    /// No relay can carry a caption (address, key or model missing).
    NoRoute,
    /// The relay chain answered with a failure.
    Relay(Fail),
    /// The model answered, but nothing in it can be a caption.
    Unusable,
    /// The clock ran out before the relay answered.
    Late,
}

impl Miss {
    /// Operator prose for the system log: what happened, in the panel's words.
    pub(crate) fn what(self) -> String {
        match self {
            Miss::Several => "这批一次到了多条开播，一句话说不清".to_string(),
            Miss::NoDetail => "这条通知没有标题、封面或开播时间，没得可写".to_string(),
            Miss::NoRoute => "没有可用的转发线路（地址、密钥、模型三样都要有）".to_string(),
            Miss::Relay(fail) => match fail {
                Fail::Timeout => format!("中转 {} 秒内没答完", complete::REQUEST_TIMEOUT.as_secs()),
                Fail::Connect => "连不上中转线路".to_string(),
                Fail::Http(400) => "中转没有接受这个请求（HTTP 400）".to_string(),
                Fail::Http(code) => format!("中转回了 HTTP {code}"),
                Fail::BadRequest => "请求本身不被中转接受".to_string(),
                Fail::Body => "中转回来的内容不是能用的回复".to_string(),
                Fail::NoRoute => "没有可用的转发线路".to_string(),
            },
            Miss::Unusable => "模型回的那句当不了评论（太短或只剩格式）".to_string(),
            Miss::Late => "模型一直没答完".to_string(),
        }
    }
}

/// What the notice already says. Passed as data, never as instructions.
pub(crate) struct Brief<'a> {
    pub name: &'a str,
    /// Configured group nicknames from channels.json (may be empty).
    /// Caption must NOT sole-source display nick from aliases[0]; present the
    /// candidates and let the model pick a natural one, with full name for
    /// intro/disambiguation.
    pub aliases: &'a [String],
    pub title: Option<&'a str>,
    /// Platforms live right now, in the order the watch list saw them.
    pub platforms: &'a [String],
    /// Titles this channel went live with before, newest first. Empty for a
    /// channel this node has never announced.
    pub recent: &'a [String],
    /// Who the streamer is live with right now, as Holodex sees it. One of the
    /// best things to build a line on ("又是这两个人"), so it is its own line
    /// rather than buried in `recent`.
    pub collabs: Option<&'a str>,
    /// When the stream actually started, as the platform reported it. `None`
    /// when the platform only flipped a schedule to live.
    pub start: Option<&'a str>,
    /// The cover the platform published. Shown to a vision model when one is
    /// configured; the caption must still make sense without it.
    pub cover: Option<&'a str>,
}

/// The line to append, or why there is none. Never fatal: a notice without a
/// comment is still a notice, and the caller logs the reason and sends it.
///
/// There is no inner deadline here. One budget wraps the whole attempt at the
/// call site, and the relay call inside carries its own transport timeout
/// ([`complete::REQUEST_TIMEOUT`]); a second, smaller cap only ever cut off a
/// relay that was about to answer.
pub(crate) async fn live(
    http: &reqwest::Client,
    card: &str,
    routes: &[Route],
    search: Option<&Search>,
    brief: &Brief<'_>,
    knowledge: &[String],
) -> Result<String, Miss> {
    if routes.is_empty() || brief.name.trim().is_empty() {
        return Err(Miss::NoRoute);
    }
    let picture = match brief.cover {
        Some(url) => complete::fetch_image(http, url).await,
        None => None,
    };
    let question = Message::user(ask(brief, picture.is_some()));
    let messages = vec![
        Message::system(prompt::caption(card, search.is_some(), knowledge)),
        match picture {
            Some(image) => question.with_image(image),
            None => question,
        },
    ];
    // Search is off the table unless the panel turned it on: the model may ask
    // for one lookup when it does not know the channel, and the relay answers
    // inside the same deadline. Caption path never mounts kb_search.
    let turn_tools =
        search.map(|s| super::tools::TurnTools::web_only(std::sync::Arc::new(s.clone())));
    let reply = complete::chat(http, routes, &messages, turn_tools.as_ref())
        .await
        .map_err(Miss::Relay)?;
    clean(&reply).ok_or(Miss::Unusable)
}

/// Build an FTS query from the caption brief (name + alias + title tokens).
/// Empty name yields empty (caller already Miss::NoRoute).
pub(crate) fn caption_query(brief: &Brief<'_>) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let name = brief.name.trim();
    if !name.is_empty() {
        parts.push(name);
    }
    for alias in brief.aliases {
        let alias = alias.trim();
        if !alias.is_empty() {
            parts.push(alias);
        }
    }
    let title_owned: Option<String> = brief
        .title
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| {
            t.chars()
                .map(|c| match c {
                    '【' | '】' | '[' | ']' | '「' | '」' | '『' | '』' => ' ',
                    other => other,
                })
                .collect::<String>()
        });
    if let Some(ref cleaned) = title_owned {
        for tok in cleaned.split_whitespace() {
            if tok.chars().count() >= 2 {
                parts.push(tok);
            }
        }
    }
    parts.join(" ")
}

/// The request, phrased as background rather than as a sentence to continue.
///
/// The first version read like the notice itself ("X 开播了，标题《Y》…"), and the
/// model finished that template: every caption came back as a second copy of
/// the notice with the same words in the same order. Facts stay labelled, and
/// the last paragraph asks for the one thing the notice does not already say.
fn ask(brief: &Brief<'_>, has_cover: bool) -> String {
    let mut out = String::from("这条开播通知已经发出去了。下面只是通知的内容，不要照抄：\n");
    out.push_str(&format!("主播：{}", brief.name.trim()));
    let nicks: Vec<&str> = brief
        .aliases
        .iter()
        .map(|a| a.trim())
        .filter(|a| !a.is_empty())
        .collect();
    if !nicks.is_empty() {
        // C-D4: do not treat aliases[0] as the only natural nick. Candidates
        // only; full name stays for intro/disambiguation. No invented nicks.
        out.push_str(&format!(
            "\n群里常叫（已配置候选）：{}。从这些候选里选自然叫法，不要只默认第一个；正式介绍或消歧用全称「{}」；不要发明名册外的外号。",
            nicks.join("、"),
            brief.name.trim()
        ));
    }
    if let Some(title) = brief.title.map(str::trim).filter(|t| !t.is_empty()) {
        // The bracket is there to show where the title ends; the remark is
        // there because a bare 「标题：《…》」 invites quoting it back.
        out.push_str(&format!(
            "\n标题（只用来判断，不要引用里面的字）：《{title}》"
        ));
    }
    if !brief.platforms.is_empty() {
        out.push_str(&format!("\n平台：{}", brief.platforms.join("、")));
    }
    if let Some(start) = brief.start.map(str::trim).filter(|s| !s.is_empty()) {
        out.push_str(&format!("\n开播时间：{start}"));
    }
    if let Some(collabs) = brief.collabs.map(str::trim).filter(|c| !c.is_empty()) {
        out.push_str(&format!("\n现在一起播的：{collabs}"));
    }
    if has_cover {
        out.push_str(
            "\n封面：也发给你了，用来看这场直播在玩什么、是什么气氛；不要在句子里描述画面。",
        );
    }
    if !brief.recent.is_empty() {
        out.push_str("\n他最近播过（新的在前）：");
        for line in brief.recent {
            out.push_str("\n- ");
            out.push_str(line);
        }
    }
    out.push_str(
        "\n\n写附在通知后面的那一句。不要重复上面任何一项：名字可以提，标题连提都不要提，平台和时间不要念出来。",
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
    fn caption_query_uses_name_alias_and_title_tokens() {
        let platforms: Vec<String> = vec![];
        let recent: Vec<String> = vec![];
        let aliases = vec!["すみれ".to_string()];
        let brief = Brief {
            name: "花芽すみれ",
            aliases: &aliases,
            title: Some("【スト６】なにか"),
            platforms: &platforms,
            recent: &recent,
            collabs: None,
            start: None,
            cover: None,
        };
        let q = caption_query(&brief);
        assert!(q.contains("花芽すみれ"), "{q}");
        assert!(q.contains("すみれ"), "{q}");
        assert!(q.contains("スト６") || q.contains("なにか"), "{q}");
        assert!(!q.contains('【'), "{q}");
        let bare = Brief {
            name: "  ",
            aliases: &[],
            title: None,
            platforms: &[],
            recent: &[],
            collabs: None,
            start: None,
            cover: None,
        };
        assert!(caption_query(&bare).is_empty());
    }

    #[test]
    fn the_ask_carries_the_streamers_recent_titles_when_there_are_any() {
        let platforms = vec!["youtube".to_string()];
        let recent = vec![
            "昨天 《第一次歌回》".to_string(),
            "3 天前 《杂谈》".to_string(),
        ];
        let aliases = vec!["小A子".to_string()];
        let brief = Brief {
            name: "小A",
            aliases: &aliases,
            title: Some("周末歌回"),
            platforms: &platforms,
            recent: &recent,
            collabs: Some("花芽すみれ、小雀都都"),
            start: Some("22:23"),
            cover: Some("https://example.com/cover.jpg"),
        };
        let text = ask(&brief, true);
        assert!(text.contains("主播：小A"), "{text}");
        assert!(text.contains("群里常叫（已配置候选）：小A子"), "{text}");
        assert!(text.contains("不要只默认第一个"), "{text}");
        assert!(!text.contains("你那句话里就这么叫"), "{text}");
        assert!(text.contains("《周末歌回》"), "{text}");
        assert!(
            text.contains("标题（只用来判断，不要引用里面的字）"),
            "{text}"
        );
        // One line each, newest first, since when and who with are the material.
        assert!(text.contains("他最近播过（新的在前）："), "{text}");
        assert!(text.contains("\n- 昨天 《第一次歌回》"), "{text}");
        assert!(text.contains("\n- 3 天前 《杂谈》"), "{text}");
        // Who they are live with right now is its own fact, not a title.
        assert!(
            text.contains("现在一起播的：花芽すみれ、小雀都都"),
            "{text}"
        );
        assert!(text.contains("开播时间：22:23"), "{text}");
        assert!(text.contains("描述画面"), "{text}");
        // The bug this guards: the ask used to read like the notice
        // ("X 开播了，标题《Y》"), so the model finished that sentence instead of
        // writing its own. The facts stay, the template sentence does not.
        assert!(!text.contains("开播了，标题"), "{text}");
        // Nothing to say about an unknown channel: no empty heading either.
        let bare = Brief {
            name: "小B",
            aliases: &[],
            title: None,
            platforms: &[],
            recent: &[],
            collabs: None,
            start: None,
            cover: None,
        };
        let bare_text = ask(&bare, false);
        assert!(!bare_text.contains("最近播过"));
        assert!(!bare_text.contains("一起播的"));
        assert!(!bare_text.contains("封面"));
        // The caption does not search, so the prompt must not send it looking.
        assert!(!bare_text.contains("查一次"), "{bare_text}");
    }

    #[test]
    fn caption_ask_lists_alias_candidates_not_sole_first() {
        // C-D4: aliases[0] must not be the only natural nick forced on the line.
        let aliases = vec![
            "译名优先".to_string(),
            "口语昵称".to_string(),
            "かみと".to_string(),
        ];
        let brief = Brief {
            name: "紡木こかげ",
            aliases: &aliases,
            title: Some("雑談"),
            platforms: &[],
            recent: &[],
            collabs: None,
            start: None,
            cover: None,
        };
        let text = ask(&brief, false);
        assert!(text.contains("群里常叫（已配置候选）：译名优先、口语昵称、かみと"), "{text}");
        assert!(text.contains("不要只默认第一个"), "{text}");
        assert!(text.contains("正式介绍或消歧用全称「紡木こかげ」"), "{text}");
        assert!(!text.contains("你那句话里就这么叫"), "{text}");
        assert!(!text.contains("群里叫他「译名优先」"), "{text}");
    }

    #[test]
    fn every_way_to_lose_the_line_says_something_different() {
        // The point of the reason type: an operator reading the log can tell a
        // slow relay from a refused key from a reply that was not a caption.
        let misses = [
            Miss::Several,
            Miss::NoDetail,
            Miss::NoRoute,
            Miss::Relay(Fail::Timeout),
            Miss::Relay(Fail::Connect),
            Miss::Relay(Fail::Http(429)),
            Miss::Relay(Fail::BadRequest),
            Miss::Relay(Fail::Body),
            Miss::Unusable,
            Miss::Late,
        ];
        let mut said = Vec::new();
        for miss in misses {
            let what = miss.what();
            assert!(!what.trim().is_empty(), "{miss:?}");
            assert!(!what.contains("http://"), "{what}");
            assert!(!what.contains('='), "{what}");
            said.push(what);
        }
        let mut unique = said.clone();
        unique.sort();
        unique.dedup();
        assert_eq!(unique.len(), said.len(), "{said:?}");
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
