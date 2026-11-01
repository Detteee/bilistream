//! What an inbound message means.
//!
//! Three call sites used to decide this themselves — the group `@` path, the
//! full-message path, and the admin's private chat — each with its own string
//! matching. The decisions live here now, so the priority order is one place
//! to read: 「查询」 beats the assistant, an `@` beats everything else, and an
//! unknown `/word` is just text.
//!
//! Nothing here reads state: the caller passes what it already knows.

use super::commands::{self, Cmd};

/// What a group message asks of us.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Group {
    /// 「查询」: the public watch list, answered on its own budget.
    Query,
    /// The message `@`s the bot.
    Mention,
    /// A reply to something the bot said.
    ReplyToBot,
    /// The text calls the bot by name.
    NameHit,
    /// The text is about a stream but does not name the bot.
    TopicHit,
    /// Nothing asked for the bot; it decided to join anyway.
    Chance,
    /// Not addressed to us.
    Skip,
}

/// What the worker already knows before asking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Heard {
    /// QQ says this message `@`s the bot.
    pub(crate) at: bool,
    /// This message id was already answered through the `@` path.
    pub(crate) answered: bool,
    /// QQ says this message replies to one of ours.
    pub(crate) replied_to_bot: bool,
}

/// The priority order for a group message.
///
/// `aliases` is what the panel calls the bot; empty means nothing counts as a
/// name — an empty list must never regress into "every message".
pub(crate) fn group(content: &str, heard: Heard, aliases: &[String]) -> Group {
    if heard.at {
        return if is_query(content) {
            Group::Query
        } else {
            Group::Mention
        };
    }
    // The same message also arrives as a full `GROUP_MESSAGE_CREATE`; answering
    // it twice is the one duplicate people notice.
    if heard.answered {
        return Group::Skip;
    }
    if heard.replied_to_bot {
        return Group::ReplyToBot;
    }
    if calls_bot(content, aliases) {
        return Group::NameHit;
    }
    Group::Skip
}

/// What the operator allowed when nobody addressed the bot.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Unprompted<'a> {
    /// Talk about streams counts as being called over.
    pub(crate) topic: bool,
    /// What counts as talking about a stream.
    pub(crate) keywords: &'a [String],
    /// Chance per thousand to join any message.
    pub(crate) permille: u16,
}

/// The second door: reached only when `group` said `Skip`.
///
/// `roll` is 0..1000 and comes from the caller, so this stays a pure decision
/// and a test can hold the dice still.
pub(crate) fn unprompted(content: &str, rules: Unprompted<'_>, roll: u16) -> Group {
    if rules.topic && asks_about_stream(content, rules.keywords) {
        return Group::TopicHit;
    }
    if rules.permille > 0 && roll < rules.permille.min(1000) {
        return Group::Chance;
    }
    Group::Skip
}

/// What the probability door costs this message.
///
/// A picture with no words is how people drop a sticker: it punctuates the
/// conversation instead of starting one, and a bot that answers every one of
/// them reads as a parrot. So the door charges double for those, and only when
/// the operator turned the door on at all.
pub(crate) fn priced(permille: u16, bare_picture: bool) -> u16 {
    if bare_picture {
        permille / 2
    } else {
        permille
    }
}

/// Whether the message is about streams without naming the bot. Only the words
/// the operator listed count: guessing by topic would fire on every sentence
/// that happens to contain 「播」.
pub(crate) fn asks_about_stream(content: &str, keywords: &[String]) -> bool {
    let squeezed = squeeze(content);
    keywords.iter().any(|keyword| {
        let keyword = squeeze(keyword);
        !keyword.is_empty() && squeezed.contains(&keyword)
    })
}

/// Cheap evidence for sampling, rather than a verdict that the bot should answer.
pub(crate) fn reads_as_question(text: &str) -> bool {
    let text = text.trim();
    text.ends_with(['?', '？', '吗', '么'])
        || [
            "怎么",
            "为什么",
            "几点",
            "谁",
            "什么时候",
            "是不是",
            "有没有",
            "哪里",
            "哪个",
            "哪儿",
            "哪天",
            "多少",
            "啥",
        ]
        .iter()
        .any(|word| text.contains(word))
}

/// Lower-case, whitespace-free text: the same shape [`calls_bot`] compares in,
/// so a name and a topic word read the same way.
fn squeeze(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if !ch.is_whitespace() {
            out.extend(ch.to_lowercase());
        }
    }
    out
}

/// What the admin's private message asks of us.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Private {
    /// One of the read-only commands.
    Command(Cmd),
    /// 「查询」 with the unfiltered public card.
    Query,
    /// Everything else belongs to the assistant.
    Chat,
}

pub(crate) fn private(content: &str) -> Private {
    if let Some(cmd) = commands::parse(content) {
        return Private::Command(cmd);
    }
    if is_query(content) {
        return Private::Query;
    }
    Private::Chat
}

/// `查询` / `/查询` / `%查询`, spaces and leftover `<@…>` tags ignored.
pub(crate) fn is_query(content: &str) -> bool {
    commands::parse_query(content)
}

/// Does this text call the bot by name?
///
/// Whitespace is removed before comparing so a spaced-out 「大 肥 鱼」 still
/// counts; ASCII is lowercased for aliases that contain letters.
pub(crate) fn calls_bot(content: &str, aliases: &[String]) -> bool {
    let squeezed = squeeze(content);
    aliases
        .iter()
        .map(|alias| alias.trim())
        .filter(|alias| !alias.is_empty())
        .any(|alias| squeezed.contains(&alias.to_lowercase()))
}

/// Does the raw body carry a mention of the bot itself?
///
/// `@` events are only delivered while the bot subscribes to them; a group whose
/// owner widened the message range delivers every line through
/// `GROUP_MESSAGE_CREATE` alone, and there the `@` survives only as markup in
/// `content`. Matching the app id is what tells "someone mentioned us" from
/// "someone mentioned somebody else".
pub(crate) fn mentions(content: &str, app_id: &str) -> bool {
    let app_id = app_id.trim();
    if app_id.is_empty() {
        return false;
    }
    let bang = format!("<@!{app_id}>");
    let plain = format!("<@{app_id}>");
    content.contains(&bang) || content.contains(&plain)
}

#[cfg(test)]
#[path = "routing_tests.rs"]
mod tests;
