use super::*;

/// The default names, as the panel would hand them over.
fn names() -> Vec<String> {
    crate::notify::config::DEFAULT_ALIASES
        .iter()
        .map(|alias| alias.to_string())
        .collect()
}

#[test]
fn an_at_is_always_ours_and_a_query_wins() {
    assert_eq!(
        group(
            "查询",
            Heard {
                at: true,
                ..Heard::default()
            },
            &names(),
        ),
        Group::Query
    );
    assert_eq!(
        group(
            "随便说点什么",
            Heard {
                at: true,
                ..Heard::default()
            },
            &names(),
        ),
        Group::Mention
    );
}

#[test]
fn an_already_answered_message_is_skipped() {
    // The same message also arrives as GROUP_MESSAGE_CREATE; one answer is
    // enough even though the text names the bot.
    assert_eq!(
        group(
            "大肥鱼在吗",
            Heard {
                at: false,
                answered: true,
                replied_to_bot: true,
            },
            &names(),
        ),
        Group::Skip
    );
}

#[test]
fn a_reply_to_the_bot_beats_a_name_hit() {
    assert_eq!(
        group(
            "大肥鱼你说啥",
            Heard {
                at: false,
                answered: false,
                replied_to_bot: true,
            },
            &names(),
        ),
        Group::ReplyToBot
    );
}

#[test]
fn near_misses_are_skipped() {
    // Both halves of the name, but not the name.
    assert_eq!(
        group(
            "大 鱼",
            Heard {
                at: false,
                answered: false,
                replied_to_bot: false,
            },
            &names(),
        ),
        Group::Skip
    );
    assert_eq!(
        group(
            "今天吃什么",
            Heard {
                at: false,
                answered: false,
                replied_to_bot: false,
            },
            &names(),
        ),
        Group::Skip
    );
}

#[test]
fn a_name_counts_through_spaces() {
    let heard = Heard {
        at: false,
        answered: false,
        replied_to_bot: false,
    };
    assert_eq!(group("大 肥 鱼 在吗", heard, &names()), Group::NameHit);
    assert_eq!(group("小助手帮我看看", heard, &names()), Group::NameHit);
    assert_eq!(group("请问肥鱼呢", heard, &names()), Group::NameHit);
}

#[test]
fn private_commands_queries_and_chat_are_separate() {
    assert_eq!(private("/status"), Private::Command(commands::Cmd::Status));
    assert_eq!(private("查询"), Private::Query);
    // 查询 is a fixed question, not a lookup language: extra words are chat.
    assert_eq!(private("查询 星街"), Private::Chat);
    assert_eq!(private("／查询"), Private::Query);
    assert_eq!(private("你好"), Private::Chat);
    // An unknown slash word is text, not a refusal: `/tmp` must not make
    // noise, and the assistant can talk about it.
    assert_eq!(private("/model"), Private::Chat);
    assert_eq!(private("/"), Private::Chat);
}

#[test]
fn aliases_are_the_only_names() {
    // The list is a constant so this test can pin it: adding a name that
    // appears in ordinary chatter would answer every message.
    for alias in names() {
        assert!(calls_bot(&alias, &names()), "{alias} 应该能叫醒机器人");
        assert!(!alias.is_empty());
    }
    assert!(!calls_bot("肥", &names()));
    assert!(!calls_bot("鱼的记忆", &names()));
    // An empty list means no name matches at all: clearing the panel field must
    // not turn every message into a hit.
    assert!(!calls_bot("大肥鱼在吗", &[]));
}

#[test]
fn a_mention_is_matched_by_app_id_not_by_shape() {
    let app = "1234567890";
    assert!(mentions("<@!1234567890> 在吗", app));
    assert!(mentions("<@1234567890>/查询", app));
    // Somebody else's mention is not ours, and a bare `@` tag without our id
    // must not count either.
    assert!(!mentions("<@!999> 在吗", app));
    assert!(!mentions("@大肥鱼 在吗", app));
    assert!(!mentions("<@!1234567890> 在吗", " "));
}
