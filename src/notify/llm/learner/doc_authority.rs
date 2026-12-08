//! OperatorDoc identity authority for learner extract.
//! Anchors are generated only from granted document comparison text.

use super::super::diagnostics::Rejection;
use crate::notify::llm::identities;
use crate::notify::llm::learned::{Content, Proposal};

/// Protected appellations that OperatorDoc assigns to a person.
const APPELLATIONS: &[&str] = &["善良林神", "邪恶林神", "林神／邪恶林神", "林神"];

#[derive(Debug, Clone, PartialEq, Eq)]
enum AnchorKind {
    Person,
    Pairing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Anchor {
    kind: AnchorKind,
    name: String,
    aliases: Vec<String>,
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
        for anchor in scan_subjects(text) {
            if let Some(existing) = anchors
                .iter_mut()
                .find(|held| held.kind == anchor.kind && held.name == anchor.name)
            {
                for (held, names) in [
                    (&mut existing.aliases, anchor.aliases),
                    (&mut existing.appellations, anchor.appellations),
                ] {
                    for name in names {
                        if !held.contains(&name) {
                            held.push(name);
                        }
                    }
                }
            } else {
                anchors.push(anchor);
            }
        }
    }
    anchors
}

fn scan_subjects(text: &str) -> Vec<Anchor> {
    let mut found = Vec::new();
    let mut cursor = 0;
    while cursor < text.len() {
        let rest = &text[cursor..];
        let Some(rel) = rest.find('与') else {
            break;
        };
        let conjunction = cursor + rel;
        let start = conjunction + '与'.len_utf8();
        let after = &text[start..];
        let Some(open_rel) = after.find('（') else {
            cursor = start;
            continue;
        };
        let person = after[..open_rel].trim();
        let close_at = after[open_rel + '（'.len_utf8()..].find('）');
        let Some(close_rel) = close_at else {
            cursor = start;
            continue;
        };
        if person.is_empty() || person.chars().count() > 40 || person.contains('与') {
            cursor = start;
            continue;
        }
        let inner = &after[open_rel + '（'.len_utf8()..open_rel + '（'.len_utf8() + close_rel];
        let (appellations, aliases) = inner
            .split('，')
            .flat_map(split_aliases)
            .filter(|part| !part.is_empty())
            .partition(|name| is_protected(name));
        found.push(Anchor {
            kind: AnchorKind::Person,
            name: person.to_owned(),
            aliases,
            appellations,
        });
        if let Some(pairing) = pairing_before(&text[..conjunction]) {
            found.push(pairing);
        }
        cursor = start + open_rel + '（'.len_utf8() + close_rel + '）'.len_utf8();
    }
    found
}

fn pairing_before(prefix: &str) -> Option<Anchor> {
    let clause = prefix.rsplit(['。', '！', '？', '\n']).next()?;
    let (label, parenthetical) = clause.split_once('（')?;
    let (aliases, definition) = parenthetical.split_once('）')?;
    let member = definition
        .rsplit_once("对应")
        .or_else(|| definition.rsplit_once('指'))?
        .1;
    if member.trim().is_empty() {
        return None;
    }
    let name = label
        .rsplit_once(']')
        .map_or(label, |(_, rest)| rest)
        .trim()
        .trim_start_matches(['-', '*'])
        .trim();
    if name.is_empty() || name.chars().count() > 40 || name.contains(['与', '：', ':']) {
        return None;
    }
    Some(Anchor {
        kind: AnchorKind::Pairing,
        name: name.to_owned(),
        aliases: aliases
            .split('，')
            .flat_map(split_aliases)
            .filter(|name| !name.is_empty() && !is_protected(name))
            .collect(),
        appellations: Vec::new(),
    })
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
    APPELLATIONS.contains(&name)
}

fn conflicts(proposal: &Proposal, anchors: &[Anchor]) -> bool {
    let fields = proposal_fields(proposal);
    let haystack = identities::normalized(&fields.join("\n"));
    let present_appellations = present_appellations(&haystack);
    if present_appellations.is_empty() {
        return false;
    }
    let present_subjects: Vec<&Anchor> = anchors
        .iter()
        .filter(|anchor| {
            std::iter::once(&anchor.name)
                .chain(&anchor.aliases)
                .any(|name| identities::contains_name(&haystack, &identities::normalized(name)))
        })
        .collect();
    for appellation in &present_appellations {
        let Some(owner) = owner_of(anchors, appellation) else {
            continue;
        };
        for subject in &present_subjects {
            if subject.kind == AnchorKind::Pairing || subject.name != owner {
                return true;
            }
        }
    }
    false
}

fn owner_of<'a>(anchors: &'a [Anchor], appellation: &str) -> Option<&'a str> {
    anchors
        .iter()
        .filter(|anchor| anchor.kind == AnchorKind::Person)
        .find_map(|anchor| {
            anchor
                .appellations
                .iter()
                .any(|held| held == appellation)
                .then_some(anchor.name.as_str())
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
        // Bare 「林神」 must not fire inside 「善良林神」 or 「邪恶林神」.
        if name == "林神" && (before.ends_with("善良") || before.ends_with("邪恶")) {
            start = at + name.len();
            continue;
        }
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
            .find(|anchor| anchor.kind == AnchorKind::Person && anchor.name == "夢野あかり")
            .unwrap();
        assert!(yumeno.appellations.iter().any(|name| name == "林神"));
        assert!(yumeno.appellations.iter().any(|name| name == "邪恶林神"));
        let shishido = anchors
            .iter()
            .find(|anchor| anchor.kind == AnchorKind::Person && anchor.name == "獅子堂あかり")
            .unwrap();
        assert!(shishido.appellations.iter().any(|name| name == "善良林神"));
        let beni = anchors
            .iter()
            .find(|anchor| anchor.kind == AnchorKind::Person && anchor.name == "八雲べに")
            .unwrap();
        assert!(beni.appellations.is_empty());
        assert_eq!(beni.aliases, ["八云贝妮", "Yakumo Beni"]);
        assert!(anchors
            .iter()
            .filter(|anchor| anchor.kind == AnchorKind::Person)
            .all(|anchor| anchor.name != "Kamibeni"
                && !anchor.aliases.iter().any(|name| name == "Kamibeni")));
        let pairing = anchors
            .iter()
            .find(|anchor| anchor.kind == AnchorKind::Pairing && anchor.name == "Kamibeni")
            .unwrap();
        assert_eq!(pairing.aliases, ["かみべに"]);
        assert!(pairing.appellations.is_empty());
    }
}
