//! OperatorDoc identity authority for learner extract.
//! Anchors are generated only from granted document comparison text.

use super::super::diagnostics::Rejection;
use crate::notify::llm::learned::{Content, Proposal};

/// Protected appellations that OperatorDoc assigns to a person.
const APPELLATIONS: &[&str] = &["善良林神", "邪恶林神", "林神／邪恶林神", "林神"];

#[derive(Debug, Clone, PartialEq, Eq)]
struct Anchor {
    person: String,
    appellations: Vec<String>,
}

pub(super) fn reject_if_conflict(
    proposal: &Proposal,
    document_texts: &[&str],
) -> Result<(), Rejection> {
    if document_texts.is_empty() {
        return Ok(());
    }
    let anchors = anchors_from(document_texts);
    if anchors.iter().all(|anchor| anchor.appellations.is_empty()) {
        return Ok(());
    }
    if conflicts(proposal, &anchors) {
        return Err(Rejection::DocAuthority);
    }
    Ok(())
}

fn anchors_from(document_texts: &[&str]) -> Vec<Anchor> {
    let mut anchors: Vec<Anchor> = Vec::new();
    for text in document_texts {
        for (person, aliases) in scan_person_aliases(text) {
            let mut appellations = Vec::new();
            for alias in &aliases {
                for name in split_aliases(alias) {
                    if is_protected(&name) && !appellations.contains(&name) {
                        appellations.push(name);
                    }
                }
            }
            if let Some(existing) = anchors.iter_mut().find(|anchor| anchor.person == person) {
                for name in appellations {
                    if !existing.appellations.contains(&name) {
                        existing.appellations.push(name);
                    }
                }
            } else {
                anchors.push(Anchor {
                    person,
                    appellations,
                });
            }
        }
    }
    anchors
}

/// Scan OperatorDoc phrasing: 「与NAME（alias，alias）」.
fn scan_person_aliases(text: &str) -> Vec<(String, Vec<String>)> {
    let mut found = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < text.len() {
        let rest = &text[i..];
        let Some(rel) = rest.find('与') else {
            break;
        };
        let start = i + rel + '与'.len_utf8();
        let after = &text[start..];
        let Some(open_rel) = after.find('（') else {
            i = start;
            continue;
        };
        let person = after[..open_rel].trim();
        let close_at = after[open_rel + '（'.len_utf8()..].find('）');
        let Some(close_rel) = close_at else {
            i = start;
            continue;
        };
        if person.is_empty() || person.chars().count() > 40 || person.contains('与') {
            i = start;
            continue;
        }
        let inner = &after[open_rel + '（'.len_utf8()..open_rel + '（'.len_utf8() + close_rel];
        let aliases = inner
            .split('，')
            .map(|part| part.trim().to_string())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        found.push((person.to_string(), aliases));
        i = start + open_rel + '（'.len_utf8() + close_rel + '）'.len_utf8();
        let _ = bytes;
    }
    found
}

fn split_aliases(alias: &str) -> Vec<String> {
    let mut parts = vec![alias.trim().to_string()];
    for sep in ['／', '/'] {
        parts = parts
            .into_iter()
            .flat_map(|part| {
                part.split(sep)
                    .map(|item| item.trim().to_string())
                    .filter(|item| !item.is_empty())
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    if alias.contains('／') || alias.contains('/') {
        parts.insert(0, alias.trim().to_string());
    }
    parts
}

fn is_protected(name: &str) -> bool {
    APPELLATIONS.iter().any(|item| *item == name)
}

fn conflicts(proposal: &Proposal, anchors: &[Anchor]) -> bool {
    let fields = proposal_fields(proposal);
    let haystack = fields.join("\n");
    let present_appellations = present_appellations(&haystack);
    if present_appellations.is_empty() {
        return false;
    }
    let present_persons: Vec<&str> = anchors
        .iter()
        .map(|anchor| anchor.person.as_str())
        .filter(|person| haystack.contains(person))
        .collect();
    for appellation in &present_appellations {
        let Some(owner) = owner_of(anchors, appellation) else {
            continue;
        };
        for person in &present_persons {
            if *person != owner {
                return true;
            }
        }
    }
    false
}

fn owner_of<'a>(anchors: &'a [Anchor], appellation: &str) -> Option<&'a str> {
    anchors.iter().find_map(|anchor| {
        anchor
            .appellations
            .iter()
            .any(|held| held == appellation)
            .then_some(anchor.person.as_str())
    })
}

fn present_appellations(haystack: &str) -> Vec<&'static str> {
    APPELLATIONS
        .iter()
        .copied()
        .filter(|name| contains_appellation(haystack, name))
        .collect()
}

fn contains_appellation(haystack: &str, name: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(name) {
        let at = start + rel;
        let before = &haystack[..at];
        let after = &haystack[at + name.len()..];
        // Bare 「林神」 must not fire inside 「善良林神」 or 「邪恶林神」.
        if name == "林神" {
            if before.ends_with("善良") || before.ends_with("邪恶") {
                start = at + name.len();
                continue;
            }
        }
        let _ = after;
        return true;
    }
    false
}

fn proposal_fields(proposal: &Proposal) -> Vec<&str> {
    match &proposal.content {
        Content::Fact {
            subject,
            statement,
            qualifiers,
            retrieval_phrases,
            ..
        } => {
            let mut fields = vec![subject.as_str(), statement.as_str()];
            fields.extend(qualifiers.iter().map(String::as_str));
            fields.extend(retrieval_phrases.iter().map(String::as_str));
            fields
        }
        Content::Term {
            term,
            aliases,
            meaning,
            context,
        } => {
            let mut fields = vec![term.as_str(), meaning.as_str(), context.as_str()];
            fields.extend(aliases.iter().map(String::as_str));
            fields
        }
        Content::Expression { .. } => Vec::new(),
    }
}

#[cfg(test)]
mod anchor_tests {
    use super::*;

    const LIN_SHEN: &str = "Kamiaka（かみあか）在二创检索中对应 Kamito 与夢野あかり（梦野阿卡林，Yumeno Akari，濃いめのあかりん，Akarin，林神／邪恶林神）。Kamiuouo 中的 Akari 则指獅子堂あかり。";
    const SHAN_LIANG: &str = "Kamiuouo（かみうぉうぉ）也叫「ギャンブル兄妹」，指 Kamito 与獅子堂あかり（Shishido Akari，uouo／うぉうぉ，善良林神）。";
    const BENI: &str = "Kamibeni（かみべに）指 Kamito 与八雲べに（八云贝妮，Yakumo Beni）。";

    #[test]
    fn anchors_quote_operator_doc_and_do_not_treat_kamibeni_as_beni_identity() {
        let anchors = anchors_from(&[LIN_SHEN, SHAN_LIANG, BENI]);
        let yumeno = anchors
            .iter()
            .find(|anchor| anchor.person == "夢野あかり")
            .unwrap();
        assert!(yumeno.appellations.iter().any(|name| name == "林神"));
        assert!(yumeno.appellations.iter().any(|name| name == "邪恶林神"));
        let shishido = anchors
            .iter()
            .find(|anchor| anchor.person == "獅子堂あかり")
            .unwrap();
        assert!(shishido.appellations.iter().any(|name| name == "善良林神"));
        let beni = anchors.iter().find(|anchor| anchor.person == "八雲べに");
        assert!(beni.is_some());
        assert!(beni.unwrap().appellations.is_empty());
        assert!(anchors.iter().all(|anchor| anchor.person != "Kamibeni"));
    }
}
