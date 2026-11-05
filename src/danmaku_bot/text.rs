//! Final Bilibili wire text. Knowledge and conversation source text stay intact.
use regex::Regex;
use std::sync::LazyLock;
use unicode_segmentation::UnicodeSegmentation;

pub(crate) const UNKNOWN_LENGTH: usize = 20;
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
}
