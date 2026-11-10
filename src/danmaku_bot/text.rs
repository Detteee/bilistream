//! Final Bilibili wire text. Knowledge and conversation source text stay intact.
use regex::Regex;
use std::sync::LazyLock;
use unicode_segmentation::UnicodeSegmentation;

pub(crate) const UNKNOWN_LENGTH: usize = 80;
pub(crate) const MAX_FRAGMENTS: usize = 3;
const MAX_INPUT_BYTES: usize = 16 * 1024;
static URL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:[a-z][a-z0-9+.-]*://|www\.)[^\s<>\[\]（）【】，。！？]+|\b(?:https?|ftp)\b|\b(?:[a-z0-9](?:[a-z0-9-]*[a-z0-9])?\.)+[a-z]{2,63}(?:/[^\s<>\[\]（）【】，。！？]+)?")
        .expect("constant danmaku URL pattern")
});
static PLATFORM: LazyLock<Regex> =
    LazyLock::new(|| Regex::new("(?i)youtube|twitch").expect("constant platform pattern"));

/// Conservative web-client units: printable ASCII=1, BMP=2, astral=4.
pub(crate) fn units(text: &str) -> usize {
    text.chars()
        .map(|c| match c as u32 {
            0x20..=0x7e => 1,
            0..=0xffff => 2,
            _ => 4,
        })
        .sum()
}

pub(crate) fn normalize(text: &str) -> String {
    let end = text.floor_char_boundary(text.len().min(MAX_INPUT_BYTES));
    let without_urls = URL.replace_all(&text[..end], "");
    let aliases = PLATFORM.replace_all(&without_urls, |caps: &regex::Captures<'_>| {
        if caps[0].eq_ignore_ascii_case("youtube") {
            "YT"
        } else {
            "TW"
        }
    });
    aliases
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

pub(crate) fn status_advert(
    public: &crate::config::PublicStatusConfig,
    limit: usize,
) -> Option<String> {
    let url = public.public_url.trim();
    if url.is_empty()
        || url
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return None;
    }
    let parsed = reqwest::Url::parse(&if url.contains("://") {
        url.to_owned()
    } else {
        format!("https://{url}")
    })
    .ok()?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    let advert = public.danmaku_advert()?;
    let limit = limit.min(1000);
    if units(&advert) <= limit {
        Some(advert)
    } else if units(url) <= limit {
        Some(url.to_owned())
    } else {
        None
    }
}

/// A watched opening is one mechanical message. Reserve the identity and
/// event before spending any remaining allowance on a title.
pub(crate) fn watch_notice(info: &crate::notify::event::LiveInfo, limit: usize) -> Option<String> {
    let limit = limit.min(1000);
    let platforms = [("youtube", "YT"), ("twitch", "TW"), ("niconico", "NC")]
        .into_iter()
        .filter_map(|(name, short)| {
            info.platforms
                .iter()
                .any(|value| value.eq_ignore_ascii_case(name) || value.eq_ignore_ascii_case(short))
                .then_some(short)
        })
        .collect::<Vec<_>>()
        .join("/");
    if platforms.is_empty() {
        return None;
    }
    let event = if info.is_premiere { "首映" } else { "开播" };
    let reserved = units(&platforms) + units(event) + 2;
    let name = truncate(&normalize(&info.name), limit.checked_sub(reserved)?)?;
    let mut message = format!("{platforms} {name} {event}");
    let title = info.title.as_deref().map(normalize).unwrap_or_default();
    if let Some(remaining) = limit.checked_sub(units(&message) + units("：")) {
        if let Some(title) = truncate(&title, remaining) {
            message.push('：');
            message.push_str(&title);
        }
    }
    Some(message)
}

/// A true prefix, including the ellipsis in its allowance. Never skip an
/// oversized grapheme and then claim a later part is the original prefix.
fn truncate(value: &str, limit: usize) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    if units(value) <= limit {
        return Some(value.to_owned());
    }
    let remaining = limit.checked_sub(units("…"))?;
    let mut prefix = String::new();
    let mut used = 0;
    for grapheme in value.graphemes(true) {
        let width = units(grapheme);
        if used + width > remaining {
            break;
        }
        prefix.push_str(grapheme);
        used += width;
    }
    let prefix = prefix.trim_end();
    (!prefix.is_empty()).then(|| format!("{prefix}…"))
}

/// Splits complete graphemes only. A grapheme larger than the entire allowance
/// cannot be sent; omit it instead of emitting malformed emoji/combining text.
pub(crate) fn render(text: &str, limit: usize) -> Vec<String> {
    let text = normalize(text);
    let limit = limit.clamp(1, 1000);
    let mut fragments = Vec::new();
    let mut current = String::new();
    let mut width = 0;
    for grapheme in text.graphemes(true) {
        let n = units(grapheme);
        if n > limit {
            continue;
        }
        if width + n > limit {
            let value = current.trim();
            if !value.is_empty() {
                fragments.push(value.to_owned());
            }
            if fragments.len() == MAX_FRAGMENTS {
                return fragments;
            }
            current.clear();
            width = 0;
        }
        if current.is_empty() && grapheme.trim().is_empty() {
            continue;
        }
        current.push_str(grapheme);
        width += n;
    }
    if !current.trim().is_empty() && fragments.len() < MAX_FRAGMENTS {
        fragments.push(current.trim().to_owned());
    }
    fragments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_and_links_are_normalized_before_counting() {
        assert_eq!(
            render("YouTube 和 tWitCh https://example.invalid/a?x=1 开播", 16),
            ["YT 和 TW  开播".replace("  ", " ")]
        );
        assert_eq!(
            normalize("https youtube TWITCH\nwww.example.invalid"),
            "YT TW"
        );
    }

    #[test]
    fn configured_status_address_stays_whole_with_optional_prefix() {
        let mut public = crate::config::PublicStatusConfig {
            public_url: "status.detteee.xyz".into(),
            ..Default::default()
        };
        assert_eq!(
            status_advert(&public, 60).as_deref(),
            Some("网页详情：status.detteee.xyz")
        );
        assert_eq!(
            status_advert(&public, UNKNOWN_LENGTH).as_deref(),
            Some("网页详情：status.detteee.xyz")
        );
        assert_eq!(status_advert(&public, 16), None);
        assert_eq!(
            normalize("网页详情：status.detteee.xyz other.example.org"),
            "网页详情："
        );
        for invalid in [
            "",
            "javascript:alert(1)",
            "https://user:pass@example.org",
            "status.example.org\nother.example.org",
            "ftp://example.org",
        ] {
            public.public_url = invalid.into();
            assert_eq!(status_advert(&public, 1000), None, "{invalid}");
        }
    }

    #[test]
    fn graphemes_remain_whole_with_conservative_units_and_bounded_output() {
        assert_eq!(units("A中😀"), 7);
        assert_eq!(render("a🇨🇳e\u{301}中👨‍👩‍👧‍👦Z", 10), ["a🇨🇳", "e\u{301}中Z"]);
        let fragments = render(&"中".repeat(10000), 20);
        assert_eq!(fragments.len(), 3);
        assert!(fragments.iter().all(|fragment| units(fragment) <= 20));
        assert!(render("https://example.invalid", 20).is_empty());
        assert_eq!(
            normalize("看 youtube.com/a 和 twitch.tv/b，已经开播"),
            "看 和 ，已经开播"
        );
    }

    fn live(name: &str, title: &str) -> crate::notify::event::LiveInfo {
        crate::notify::event::LiveInfo {
            platforms: vec!["youtube".into()],
            name: name.into(),
            title: Some(title.into()),
            ..Default::default()
        }
    }

    #[test]
    fn watch_title_uses_only_space_left_after_normalized_identity_and_event() {
        let info = live("小龙", "YouTube TWITCH https://example.invalid/a 新赛季");
        assert_eq!(
            watch_notice(&info, 40).as_deref(),
            Some("YT 小龙 开播：YT TW 新赛季")
        );
        assert_eq!(
            watch_notice(&info, 21).as_deref(),
            Some("YT 小龙 开播：YT TW…")
        );
        assert_eq!(watch_notice(&info, 15).as_deref(), Some("YT 小龙 开播"));
        let exact = live("小龙", "APEX");
        assert_eq!(
            watch_notice(&exact, 18).as_deref(),
            Some("YT 小龙 开播：APEX")
        );
        assert_eq!(
            watch_notice(&exact, 17).as_deref(),
            Some("YT 小龙 开播：A…")
        );
        assert_eq!(
            watch_notice(&live("小龙", "https://example.invalid"), 80).as_deref(),
            Some("YT 小龙 开播")
        );
    }

    #[test]
    fn watch_name_and_title_truncation_preserves_complete_grapheme_prefixes() {
        let info = live("A🇨🇳e\u{301}👨‍👩‍👧‍👦Z", "新赛季");
        for limit in 0..100 {
            if let Some(message) = watch_notice(&info, limit) {
                assert!(units(&message) <= limit, "{limit}: {message}");
                let name = message
                    .strip_prefix("YT ")
                    .unwrap()
                    .split(" 开播")
                    .next()
                    .unwrap();
                let prefix = name.strip_suffix('…').unwrap_or(name);
                assert!(info.name.starts_with(prefix));
                assert!(
                    info.name
                        .grapheme_indices(true)
                        .any(|(at, _)| at == prefix.len())
                        || prefix == info.name
                );
            }
        }
        assert!(watch_notice(&live("👨‍👩‍👧‍👦Z", "title"), 20).is_none());
        assert!(watch_notice(&live("https://example.invalid", "title"), 80).is_none());
        assert!(watch_notice(&live("小龙", "title"), 9).is_none());
        assert_eq!(
            watch_notice(&live("名字特别长的主播", "title"), 20).as_deref(),
            Some("YT 名字特别长… 开播")
        );
        let title = live("A", "🇨🇳e\u{301}👨‍👩‍👧‍👦Z");
        assert_eq!(watch_notice(&title, 23).as_deref(), Some("YT A 开播：🇨🇳…"));
    }

    #[test]
    fn watch_premiere_and_multiple_platforms_are_bounded_without_unknown_labels() {
        let mut info = live("A", "B");
        info.platforms = vec![
            "Twitch".into(),
            "YouTube".into(),
            "YT".into(),
            "NICONICO".into(),
            "https".into(),
        ];
        info.is_premiere = true;
        assert_eq!(
            watch_notice(&info, 40).as_deref(),
            Some("YT/TW/NC A 首映：B")
        );
        info.platforms = vec!["unknown".into()];
        assert!(watch_notice(&info, 40).is_none());
    }
}
