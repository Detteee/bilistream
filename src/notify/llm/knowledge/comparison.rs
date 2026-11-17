use std::ops::Range;

#[cfg(test)]
use super::DocKind;
#[cfg(test)]
use super::DocMeta;
#[cfg(test)]
use super::{Error, SourcePlan, Store};

#[cfg(test)]
const FRAGMENT_LIMIT: usize = 6;
const FRAGMENT_CHARS: usize = 300;
#[cfg(test)]
const TOTAL_CHARS: usize = 1600;
const SECTION_LIMIT: usize = 1024;

#[derive(Debug, Clone)]
pub(crate) struct KnownFragment {
    pub doc_id: String,
    pub start: usize,
    pub end: usize,
    pub text: String,
}

#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct Comparison {
    pub fragments: Vec<KnownFragment>,
    pub limited: bool,
}

pub(super) struct Section<'body> {
    pub(super) heading: &'body str,
    pub(super) range: Range<usize>,
}

#[cfg(test)]
pub(super) fn select(
    store: &Store,
    plan: &SourcePlan,
    query: &str,
    local_id: Option<u32>,
) -> Result<Comparison, Error> {
    let selected = super::retrieval::select(
        store,
        plan,
        query,
        local_id,
        super::retrieval::Purpose::Comparison,
    )?;
    Ok(Comparison {
        limited: !selected.omissions.is_empty(),
        fragments: selected
            .units
            .into_iter()
            .filter_map(|unit| unit.fragment)
            .collect(),
    })
}

/// Complete qualified units are derived when document content changes. Reads
/// rank these stored units; they never parse full document bodies again.
pub(super) fn index(body: &str) -> Vec<KnownFragment> {
    let mut limited = false;
    let mut rows = fragments(body, &mut limited);
    rows.sort_by_key(|row| (row.start, row.end));
    rows.dedup_by(|right, left| {
        right.start == left.start && right.end == left.end && right.text == left.text
    });
    rows
}

pub(super) fn sections<'body>(body: &'body str, limited: &mut bool) -> Vec<Section<'body>> {
    let mut sections = Vec::new();
    let mut offset = 0;
    let mut current: Option<Section<'_>> = None;
    for line in body.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with("## ") || trimmed.starts_with("### ") {
            if let Some(mut section) = current.take() {
                section.range.end = offset;
                sections.push(section);
            }
            if sections.len() == SECTION_LIMIT {
                *limited = true;
                return sections;
            }
            current = Some(Section {
                heading: trimmed.trim_start_matches('#').trim(),
                range: offset..body.len(),
            });
        }
        offset += line.len();
    }
    if let Some(section) = current {
        sections.push(section);
    }
    sections
}

fn named_context(text: &str) -> Option<(&str, &str)> {
    let text = text.trim().trim_start_matches("- ");
    text.strip_prefix("语境：")
        .or_else(|| text.strip_prefix("待核："))?
        .split_once('｜')
}

fn row_label(text: &str) -> Option<&str> {
    let text = text.trim().trim_start_matches("- ");
    named_context(text)
        .map(|(subject, _)| subject)
        .or_else(|| text.split_once(['：', ':', '｜']).map(|(label, _)| label))
        .filter(|label| label.chars().count() <= 100 && !label.contains('。'))
}

fn context_applies(context: &str, heading: &str, fact: &str) -> bool {
    named_context(context)
        .is_none_or(|(subject, _)| subject == heading || row_label(fact) == Some(subject))
}

fn fragments(body: &str, limited: &mut bool) -> Vec<KnownFragment> {
    let sections = sections(body, limited);
    let source_note = sections
        .iter()
        .find(|section| section.heading == "来源说明")
        .and_then(|section| {
            body[section.range.clone()]
                .lines()
                .find(|line| line.starts_with("基础资料："))
        })
        .and_then(|line| line.split_once('。').map(|(first, _)| first))
        .filter(|line| line.chars().count() <= 160);
    let mut out = Vec::new();
    for section in &sections {
        if section.heading.chars().count() > 160 || section.heading == "来源说明" {
            *limited = true;
            continue;
        }
        let raw = &body[section.range.clone()];
        if !super::lineage::has_body_text(raw) {
            continue;
        }
        if raw
            .lines()
            .all(|line| context_applies(line, section.heading, ""))
        {
            let full = with_source(source_labels(raw.trim()), source_note);
            if full.chars().count() <= FRAGMENT_CHARS {
                out.push(fragment(section.range.clone(), full));
                continue;
            }
        }
        let qualifiers = raw
            .lines()
            .filter(|line| {
                let line = line.trim().trim_start_matches("- ");
                line.starts_with("来源：")
                    || line.starts_with("语境：")
                    || line.starts_with("待核：")
            })
            .map(source_labels)
            .collect::<Vec<_>>();
        let mut offset = section.range.start;
        for line in raw.split_inclusive('\n') {
            let raw_text = line.trim();
            let text = source_labels(raw_text);
            let metadata = [
                "检索别名：",
                "别名：",
                "来源：",
                "语境：",
                "待核：",
                "基础资料：",
            ]
            .iter()
            .any(|prefix| text.trim_start_matches("- ").starts_with(prefix));
            if text.starts_with('#') || text.is_empty() || metadata {
                offset += line.len();
                continue;
            }
            let qualifier = qualifiers
                .iter()
                .filter(|qualifier| context_applies(qualifier, section.heading, &text))
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            if qualifier.chars().count() > 160 {
                *limited = true;
                offset += line.len();
                continue;
            }
            let qualifier = (!qualifier.is_empty()).then_some(qualifier.as_str());
            let excerpt = fact_excerpt(
                section.heading,
                &text,
                qualifier,
                None,
                source_note.filter(|_| !raw_text.contains("](http")),
            );
            if excerpt.chars().count() <= FRAGMENT_CHARS {
                out.push(fragment(offset..offset + line.len(), excerpt));
            } else {
                let sentences = sentences(raw_text);
                let mut limitations = Vec::new();
                for range in &sentences {
                    let sentence = &raw_text[range.clone()];
                    if [
                        "待核",
                        "未核",
                        "未确认",
                        "没有确认",
                        "不证明",
                        "不能",
                        "不表示",
                        "未区分",
                        "未标明",
                        "未注明",
                        "不把",
                        "未据此",
                        "不是",
                    ]
                    .iter()
                    .any(|word| sentence.contains(word))
                        && !limitations.contains(&sentence)
                    {
                        limitations.push(sentence);
                    }
                }
                let limitations = source_labels(&limitations.join(""));
                let citations = if raw_text.contains("](http") {
                    let labels = text
                        .split('[')
                        .skip(1)
                        .filter_map(|tail| tail.split_once(']').map(|(label, _)| label))
                        .map(|label| format!("[{label}]"))
                        .collect::<Vec<_>>()
                        .join("、");
                    (!labels.is_empty()).then(|| format!("来源：{labels}"))
                } else {
                    None
                };
                if limitations.chars().count() <= 160
                    && citations
                        .as_ref()
                        .is_none_or(|value| value.chars().count() <= 160)
                {
                    let raw_offset = offset + line.len() - line.trim_start().len();
                    for range in sentences {
                        let sentence = source_labels(&raw_text[range.clone()]);
                        let heading = row_label(&text)
                            .filter(|label| {
                                *label != section.heading
                                    && !sentence.trim_start_matches("- ").starts_with(label)
                            })
                            .map(|label| format!("{}\n{label}", section.heading));
                        let mut excerpt = fact_excerpt(
                            heading.as_deref().unwrap_or(section.heading),
                            &sentence,
                            qualifier,
                            (!limitations.is_empty()).then_some(limitations.as_str()),
                            source_note.filter(|_| !raw_text.contains("](http")),
                        );
                        if let Some(citations) = &citations {
                            excerpt.push('\n');
                            excerpt.push_str(citations);
                        }
                        if excerpt.chars().count() <= FRAGMENT_CHARS {
                            out.push(fragment(
                                raw_offset + range.start..raw_offset + range.end,
                                excerpt,
                            ));
                        } else {
                            *limited = true;
                        }
                    }
                } else {
                    *limited = true;
                }
            }
            offset += line.len();
        }
    }
    // Structured regions must only pass through the qualified parser above.
    // Falling back to their raw paragraph would silently lose source/context.
    let ordinary_end = sections
        .first()
        .map_or(body.len(), |section| section.range.start);
    let mut offset = 0;
    for paragraph in body[..ordinary_end].split_inclusive("\n\n") {
        if super::lineage::has_body_text(paragraph) {
            out.push(fragment(
                offset..offset + paragraph.len(),
                paragraph.trim().to_owned(),
            ));
        }
        offset += paragraph.len();
    }
    out
}

fn fact_excerpt(
    heading: &str,
    fact: &str,
    qualifier: Option<&str>,
    limitation: Option<&str>,
    source: Option<&str>,
) -> String {
    let mut excerpt = if fact.trim_start_matches("- ").starts_with(heading) {
        fact.to_owned()
    } else {
        format!("{heading}\n{fact}")
    };
    for context in [qualifier, limitation].into_iter().flatten() {
        let context = context.trim();
        let compact = named_context(context)
            .filter(|(subject, _)| excerpt.contains(*subject))
            .map(|(_, detail)| detail.trim());
        let detail = compact.unwrap_or(context);
        if !excerpt.contains(detail) {
            excerpt.push('\n');
            if compact.is_some() {
                excerpt.push_str(if context.trim_start_matches("- ").starts_with("待核：") {
                    "待核："
                } else {
                    "语境："
                });
            }
            excerpt.push_str(detail);
        }
    }
    with_source(excerpt, source)
}

fn sentences(text: &str) -> Vec<Range<usize>> {
    let mut result = Vec::new();
    let mut expected = Vec::new();
    let mut start = 0;
    for (index, character) in text.char_indices() {
        let close = match character {
            '（' => Some('）'),
            '(' => Some(')'),
            '「' => Some('」'),
            '『' => Some('』'),
            '“' => Some('”'),
            '[' => Some(']'),
            _ => None,
        };
        if let Some(close) = close {
            expected.push(close);
        } else if expected.last() == Some(&character) {
            expected.pop();
        }
        if character == '。' && expected.is_empty() {
            let end = index + character.len_utf8();
            let raw = &text[start..end];
            let trimmed_start = start + raw.len() - raw.trim_start().len();
            let trimmed_end = start + raw.trim_end().len();
            if trimmed_start < trimmed_end {
                result.push(trimmed_start..trimmed_end);
            }
            start = end;
        }
    }
    let raw = &text[start..];
    let trimmed_start = start + raw.len() - raw.trim_start().len();
    let trimmed_end = start + raw.trim_end().len();
    if trimmed_start < trimmed_end {
        result.push(trimmed_start..trimmed_end);
    }
    result
}

fn with_source(mut text: String, source_note: Option<&str>) -> String {
    if let Some(note) = source_note.filter(|_| !text.contains("来源：") && !text.contains("](http"))
    {
        text.push('\n');
        text.push_str(note);
        text.push('。');
    }
    text
}

fn source_labels(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("](") {
        let url = &rest[start + 2..];
        let Some(end) = url.find(')') else { break };
        out.push_str(&rest[..start + 1]);
        if !url.starts_with("https://") && !url.starts_with("http://") {
            out.push('(');
            out.push_str(&url[..end + 1]);
        }
        rest = &url[end + 1..];
    }
    out.push_str(rest);
    out
}

fn fragment(range: Range<usize>, text: String) -> KnownFragment {
    KnownFragment {
        doc_id: String::new(),
        start: range.start,
        end: range.end,
        text,
    }
}

#[cfg(test)]
mod tests;
