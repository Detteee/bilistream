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
    let mut squeezed = String::with_capacity(content.len());
    for ch in content.chars() {
        if !ch.is_whitespace() {
            squeezed.extend(ch.to_lowercase());
        }
    }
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
