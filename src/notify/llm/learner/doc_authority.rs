use super::super::diagnostics::Rejection;
use crate::notify::llm::identities;
use crate::notify::llm::learned::{Content, Proposal};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Identity,
    Pairing,
}

#[derive(Debug)]
struct Anchor {
    kind: Kind,
    name: String,
    aliases: Vec<String>,
}

struct Mention {
    start: usize,
    end: usize,
    owners: Vec<usize>,
}

pub(super) struct Authority(Vec<Anchor>);

impl Authority {
    pub(super) fn new(document_texts: &[&str]) -> Self {
        Self(anchors_from(document_texts))
    }

    pub(super) fn check(&self, proposal: &Proposal) -> Result<(), Rejection> {
        let statements: Vec<_> = match &proposal.content {
            Content::Fact {
                subject, statement, ..
            } => {
                vec![format!("{subject} {statement}")]
            }
            Content::Term {
                term,
                aliases,
                meaning,
                ..
            } => std::iter::once(format!("{term}是{meaning}"))
                .chain(aliases.iter().map(|alias| format!("{term}也叫{alias}")))
                .collect(),
            Content::Expression { .. } => Vec::new(),
        };
        if statements.iter().any(|text| conflicts(text, &self.0)) {
            Err(Rejection::DocAuthority)
        } else {
            Ok(())
        }
    }
}

fn clean_name(value: &str) -> &str {
    value
        .trim()
        .trim_matches(['「', '」', '『', '』', '"', '\'', '`', '*'])
        .trim()
}

fn name_valid(value: &str) -> bool {
    !value.is_empty()
        && value.chars().count() <= 64
        && !value.contains([
            '（', '）', '(', ')', '。', '！', '？', '?', '!', '\n', '：', ':',
        ])
}

fn uncertain(value: &str) -> bool {
    let lower = value.to_lowercase();
    [
        "可能",
        "也许",
        "未确认",
        "待核",
        "据说",
        "不确定",
        "传闻",
        "maybe",
        "might",
        "uncertain",
        "rumor",
    ]
    .iter()
    .any(|marker| lower.contains(marker))
}

fn aliases(value: &str) -> Vec<String> {
    value
        .split(['，', ',', '、', '／', '/', ';', '；'])
        .map(clean_name)
        .filter(|name| name_valid(name) && !uncertain(name))
        .map(identities::normalized)
        .collect()
}

fn add(anchors: &mut Vec<Anchor>, kind: Kind, name: &str, aliases: Vec<String>) {
    let name = identities::normalized(clean_name(name));
    if !name_valid(&name) || uncertain(&name) {
        return;
    }
    if let Some(existing) = anchors
        .iter_mut()
        .find(|anchor| anchor.kind == kind && anchor.name == name)
    {
        existing.aliases.extend(aliases);
        existing.aliases.sort();
        existing.aliases.dedup();
    } else {
        anchors.push(Anchor {
            kind,
            name,
            aliases,
        });
    }
}

fn members(value: &str) -> Option<(&str, &str)> {
    ["与", "×", " and ", " + ", "と"]
        .iter()
        .find_map(|separator| value.split_once(separator))
}

fn definition(value: &str) -> Option<&str> {
    ["对应", "指", " is ", " means "]
        .iter()
        .find_map(|separator| value.rsplit_once(separator).map(|(_, rest)| rest))
}

fn anchors_from(documents: &[&str]) -> Vec<Anchor> {
    let mut anchors = Vec::new();
    for document in documents {
        for clause in document.split(['。', '\n', '！', '？', ';', '；']) {
            if uncertain(clause)
                || ["并非", "不是", "不叫", "not known as", "is not"]
                    .iter()
                    .any(|marker| clause.contains(marker))
            {
                continue;
            }
            let mut cursor = 0;
            while let Some(relative) = clause[cursor..].find(['（', '(']) {
                let start = cursor + relative;
                let open = clause[start..].chars().next().unwrap();
                let close = if open == '（' { '）' } else { ')' };
                let inner_start = start + open.len_utf8();
                let Some(end) = clause[inner_start..]
                    .find(close)
                    .map(|end| inner_start + end)
                else {
                    break;
                };
                let prefix = clause[..start]
                    .rsplit(['）', ')', '，', ',', ':', '：', ']'])
                    .next()
                    .unwrap_or_default()
                    .trim_start_matches(['-', '*', '#'])
                    .trim();
                let name = members(prefix).map_or(prefix, |(_, right)| right).trim();
                let tail = &clause[end + close.len_utf8()..];
                let boundary = tail.find(['（', '(']).unwrap_or(tail.len());
                let pairing = definition(&tail[..boundary]).and_then(members);
                let kind = if pairing.is_some() {
                    Kind::Pairing
                } else {
                    Kind::Identity
                };
                add(&mut anchors, kind, name, aliases(&clause[inner_start..end]));
                if let Some((left, right)) = pairing {
                    add(&mut anchors, Kind::Identity, left.trim(), vec![]);
                    add(
                        &mut anchors,
                        Kind::Identity,
                        right.trim().trim_end_matches("的组合"),
                        vec![],
                    );
                }
                cursor = end + close.len_utf8();
            }
            for separator in ["又叫", "也叫", "又称", "别名为", " also known as ", " aka "]
            {
                if let Some((name, alias)) = clause.split_once(separator) {
                    let name = clean_name(name.trim_start_matches(['-', '*', '#']));
                    if name_valid(name) && !name.contains(['与', '不', '没']) {
                        add(&mut anchors, Kind::Identity, name, aliases(alias));
                    }
                }
            }
        }
    }
    anchors
}

fn mentions(text: &str, anchors: &[Anchor]) -> Vec<Mention> {
    let mut found: Vec<Mention> = Vec::new();
    for (owner, anchor) in anchors.iter().enumerate() {
        for name in std::iter::once(&anchor.name).chain(&anchor.aliases) {
            for (start, matched) in text.match_indices(name) {
                let end = start + matched.len();
                if name.is_ascii() {
                    let word =
                        |character: char| character.is_ascii_alphanumeric() || character == '_';
                    if text[..start].chars().next_back().is_some_and(word)
                        || text[end..].chars().next().is_some_and(word)
                    {
                        continue;
                    }
                }
                if let Some(existing) = found
                    .iter_mut()
                    .find(|held| held.start == start && held.end == end)
                {
                    if !existing.owners.contains(&owner) {
                        existing.owners.push(owner);
                    }
                } else {
                    found.push(Mention {
                        start,
                        end,
                        owners: vec![owner],
                    });
                }
            }
        }
    }
    found.sort_by_key(|mention| (mention.start, std::cmp::Reverse(mention.end)));
    let mut retained: Vec<Mention> = Vec::new();
    for mention in found {
        if retained
            .last()
            .is_none_or(|previous| previous.end <= mention.start)
        {
            retained.push(mention);
        }
    }
    retained
}

fn relation(value: &str) -> Option<bool> {
    let value = value
        .trim()
        .trim_matches(['「', '」', '『', '』', '"', '\'', '`', '*'])
        .trim();
    match value {
        "是" | "就是" | "即" | "指" | "也叫" | "又叫" | "又称" | "也称" | "别名是" | "英文名是"
        | "的别名是" | "is" | "means" | "aka" | "is also known as" | "=" => Some(true),
        "不是" | "并非" | "不叫" | "is not" | "isn't" | "is not also known as" | "≠" => {
            Some(false)
        }
        _ => None,
    }
}

fn conflicts(text: &str, anchors: &[Anchor]) -> bool {
    let text = identities::normalized(text);
    let found = mentions(&text, anchors);
    found.windows(2).any(|pair| {
        let left = &pair[0];
        let right = &pair[1];
        let Some(positive) = relation(&text[left.end..right.start]) else {
            return false;
        };
        let beginning = text[..left.start]
            .rsplit(['。', '！', '？', '\n', ';', '；'])
            .next()
            .unwrap_or_default();
        let ending = text[right.end..]
            .split(['。', '！', '\n', ';', '；'])
            .next()
            .unwrap_or_default();
        let continuation = ending
            .trim_start()
            .trim_start_matches(['」', '』', '"', '\'']);
        if !continuation.is_empty() && !continuation.starts_with(['，', ',', '.', '!', '?', '？'])
        {
            return false;
        }
        if uncertain(beginning)
            || [
                "说", "转述", "引用", "said", "claims", "says", "“", "「", "\"",
            ]
            .iter()
            .any(|marker| beginning.contains(marker))
            || ending.contains(['?', '？'])
            || ending.trim_start().starts_with('吗')
        {
            return false;
        }
        let same = left.owners.iter().any(|owner| right.owners.contains(owner));
        if positive {
            !same
        } else {
            same && left.owners.len() == 1 && right.owners.len() == 1
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_come_from_documents_and_longest_names_keep_distinct_owners() {
        let anchors = anchors_from(&["灯组（LampPair）指 南星 与林青（Qing Lin，夜灯）。另一组（OtherPair）指 南星 与周白（Zhou Bai，明夜灯）。"]);
        assert!(conflicts("夜灯是Zhou Bai", &anchors));
        assert!(conflicts("明夜灯是林青", &anchors));
        assert!(!conflicts("明夜灯是周白", &anchors));
        assert!(!conflicts("夜灯不是周白", &anchors));
        assert!(conflicts("夜灯不是林青", &anchors));
        assert!(conflicts("夜灯是LampPair", &anchors));
        assert!(!conflicts("LampPair指南星与林青的组合", &anchors));
        assert!(!conflicts("夜灯和周白一起直播", &anchors));
        assert!(!conflicts("夜灯是周白的队友", &anchors));
        assert!(!conflicts("夜灯是周白邀请来的", &anchors));
        assert!(!conflicts("可能夜灯是周白", &anchors));
        assert!(!conflicts("夜灯是周白吗？", &anchors));
        assert!(!conflicts("夜灯是MyZhou BaiFan", &anchors));
        assert!(!conflicts("有人说夜灯是周白", &anchors));
        assert!(!conflicts("引用：\"夜灯是周白\"", &anchors));
    }

    #[test]
    fn english_and_japanese_aliases_need_no_application_specific_names() {
        for document in [
            "Alice (Ace, エース)\nBella (Bee, ビー)",
            "Alice also known as Ace\nBella aka Bee",
        ] {
            let anchors = anchors_from(&[document]);
            assert!(conflicts("Ace is Bella", &anchors));
            assert!(!conflicts("Ace is Alice", &anchors));
            assert!(!conflicts("Ace is not Bella", &anchors));
            assert!(!conflicts("Ace met Bella", &anchors));
            assert!(!conflicts("Ace is Bella's teammate", &anchors));
        }
        assert!(!conflicts(
            "Ace is Bella",
            &anchors_from(&["Alice (Ace)\nBella (Ace)"])
        ));
        assert!(!conflicts(
            "Ace is Bella",
            &anchors_from(&["Maybe Alice (Ace)\nBella (Bee)"])
        ));
        assert!(!conflicts(
            "Ace is Bella",
            &anchors_from(&["Alice is not (Ace)\nBella (Bee)"])
        ));
        let pair = anchors_from(&["Duo (AB) means Alice and Bella\nAlice (Ace)\nBella (Bee)"]);
        assert!(conflicts("Ace is AB", &pair));
        assert!(!conflicts("AB means Alice and Bella", &pair));
    }
}
