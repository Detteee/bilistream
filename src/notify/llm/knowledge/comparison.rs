use std::ops::Range;

use rusqlite::params;
use sha2::{Digest, Sha256};

use super::{DocKind, DocMeta, Error, SourcePlan, Store, MAX_DOC_BYTES};

const DOCUMENT_LIMIT: usize = 4;
const HIT_LIMIT: usize = 12;
const FRAGMENT_LIMIT: usize = 4;
const FRAGMENT_CHARS: usize = 300;
const TOTAL_CHARS: usize = 800;
const SECTION_LIMIT: usize = 1024;
const QUERY_BYTES: usize = 16 * 1024;
const FACT_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct KnownFragment {
    pub doc_id: String,
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub digest: String,
    pub document_uses: Vec<super::lineage::DocumentUse>,
}

#[derive(Debug, Default)]
pub(crate) struct Comparison {
    pub fragments: Vec<KnownFragment>,
    pub limited: bool,
    #[cfg(test)]
    pub documents_read: usize,
    #[cfg(test)]
    pub bytes_read: usize,
}

struct RankedFragment {
    fragment: KnownFragment,
    score: usize,
}

pub(super) struct Section<'body> {
    pub(super) heading: &'body str,
    pub(super) range: Range<usize>,
}

pub(super) fn select(
    store: &Store,
    plan: &SourcePlan,
    query: &str,
    local_id: Option<u32>,
) -> Result<Comparison, Error> {
    select_inner(store, plan, query, local_id, false)
}

pub(super) fn structured_reply(
    store: &Store,
    plan: &SourcePlan,
    query: &str,
    local_id: Option<u32>,
) -> Result<Comparison, Error> {
    select_inner(store, plan, query, local_id, true)
}

fn select_inner(
    store: &Store,
    plan: &SourcePlan,
    query: &str,
    local_id: Option<u32>,
    structured_only: bool,
) -> Result<Comparison, Error> {
    if !plan.enabled || query.trim().is_empty() {
        return Ok(Comparison::default());
    }
    let query_limited = query.len() > QUERY_BYTES;
    let mut query_end = query.len().min(QUERY_BYTES);
    while !query.is_char_boundary(query_end) {
        query_end -= 1;
    }
    let query = &query[..query_end];
    let normalized = query.to_lowercase();
    let (terms, terms_limited) = super::bounded_match_terms(&normalized);
    let conn = super::open(store)?;
    let before = super::replication::documents_stamp_in(&conn).map_err(Error::Sync)?;
    let (mut docs, metadata_limited) = plan.comparison_documents(&conn, local_id)?;
    let mut result = Comparison {
        limited: metadata_limited || query_limited || terms_limited,
        ..Default::default()
    };
    let ids = serde_json::to_string(&docs.iter().map(|doc| &doc.id).collect::<Vec<_>>())
        .map_err(|_| Error::BadScope)?;
    let mut hit_ids = Vec::<String>::new();
    let fts = super::fts_query(query);
    if !fts.is_empty() && !docs.is_empty() {
        let mut statement = conn
            .prepare(
                "SELECT chunks_fts.doc_id FROM chunks_fts
             WHERE chunks_fts MATCH ?1 AND doc_id IN (SELECT value FROM json_each(?2))
             ORDER BY rank LIMIT ?3",
            )
            .map_err(Error::Db)?;
        let rows = statement
            .query_map(params![fts, ids, HIT_LIMIT], |row| row.get::<_, String>(0))
            .map_err(Error::Db)?;
        for id in rows {
            let id = id.map_err(Error::Db)?;
            if !hit_ids.contains(&id) {
                hit_ids.push(id);
            }
        }
    }
    docs.sort_by_key(|doc| {
        hit_ids
            .iter()
            .position(|id| id == &doc.id)
            .unwrap_or(HIT_LIMIT)
    });
    result.limited |= docs.len() > DOCUMENT_LIMIT;
    let mut candidates = Vec::new();
    for doc in docs.iter().take(DOCUMENT_LIMIT) {
        if structured_only && doc.kind != DocKind::Document {
            continue;
        }
        if doc.bytes > MAX_DOC_BYTES as u64 {
            result.limited = true;
            continue;
        }
        let body: String = if doc.kind == DocKind::Glossary {
            conn.query_row(
                "SELECT COALESCE(group_concat(text,char(10)),'') FROM
                 (SELECT text FROM chunks WHERE doc_id=?1 ORDER BY ordinal LIMIT ?2)",
                params![doc.id, HIT_LIMIT],
                |row| row.get(0),
            )
            .map_err(Error::Db)?
        } else {
            conn.query_row("SELECT body FROM docs WHERE id=?1", [&doc.id], |row| {
                row.get(0)
            })
            .map_err(Error::Db)?
        };
        if body.len() > MAX_DOC_BYTES {
            result.limited = true;
            continue;
        }
        #[cfg(test)]
        {
            result.documents_read += 1;
            result.bytes_read += body.len();
        }
        let Ok((authored, _)) = super::lineage::mask(store, &conn, doc, &body, true) else {
            continue;
        };
        let mut selected = fragments(
            doc,
            &authored,
            &normalized,
            &terms,
            structured_only,
            &mut result.limited,
        );
        if structured_only {
            for candidate in &mut selected {
                candidate
                    .fragment
                    .document_uses
                    .push(super::lineage::DocumentUse::authored(doc));
            }
        }
        if structured_only {
            if let Some(publication) = super::lineage::load_for_doc(&conn, doc, &body)? {
                let sections = sections(&body, &mut result.limited);
                for block in &publication.blocks {
                    if !super::lineage::block_current(store, &conn, block, super::now_secs())? {
                        continue;
                    }
                    let heading = sections
                        .iter()
                        .find(|section| {
                            section.range.start <= block.start && section.range.end >= block.end
                        })
                        .map_or(doc.title.as_str(), |section| section.heading);
                    let text = format!("{heading}\n{}", body[block.range()].trim());
                    let lower = text.to_lowercase();
                    if text.chars().count() > FRAGMENT_CHARS
                        || !terms.iter().any(|term| contains_term(&lower, term))
                    {
                        continue;
                    }
                    let mut candidate = ranked(doc, block.range(), text, 200);
                    candidate
                        .fragment
                        .document_uses
                        .push(super::lineage::DocumentUse {
                            document_id: doc.id.clone(),
                            document_revision: doc.revision,
                            block_id: Some(block.id.clone()),
                            text_sha256: block.text_sha256.clone(),
                        });
                    selected.push(candidate);
                }
            }
        }
        candidates.append(&mut selected);
    }
    candidates.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then_with(|| left.fragment.doc_id.cmp(&right.fragment.doc_id))
            .then_with(|| left.fragment.start.cmp(&right.fragment.start))
    });
    let mut used = 0;
    for candidate in candidates {
        let fragment = candidate.fragment;
        if result.fragments.iter().any(|held| {
            held.doc_id == fragment.doc_id
                && (held.digest == fragment.digest
                    || (held.start <= fragment.start && held.end >= fragment.end))
        }) {
            continue;
        }
        let cost = fragment.text.chars().count();
        if result.fragments.len() == FRAGMENT_LIMIT || used + cost > TOTAL_CHARS {
            result.limited = true;
            continue;
        }
        used += cost;
        result.fragments.push(fragment);
    }
    if super::replication::documents_stamp_in(&conn).map_err(Error::Sync)? != before {
        return Err(Error::Revoked);
    }
    Ok(result)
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

fn label_score(label: &str, query: &str, allow_short: bool) -> usize {
    label
        .split([
            '（', '）', '(', ')', '/', '／', '：', ':', '；', ';', '、', ',',
        ])
        .map(str::trim)
        .filter(|label| !label.is_empty() && label.chars().count() <= 80)
        .filter_map(|label| {
            let label = label.to_lowercase();
            let chars = label.chars().count();
            if chars < 3 && !allow_short {
                return None;
            }
            contains_term(query, &label).then_some(chars.min(32))
        })
        .max()
        .unwrap_or(0)
}

fn contains_term(text: &str, term: &str) -> bool {
    let ascii_word =
        |character: char| character.is_ascii_alphanumeric() || "_-".contains(character);
    let ascii = term.chars().all(ascii_word);
    text.match_indices(term).any(|(start, _)| {
        let end = start + term.len();
        !ascii
            || (!text[..start].chars().next_back().is_some_and(ascii_word)
                && !text[end..].chars().next().is_some_and(ascii_word))
    })
}

fn aliases_score(section: &str, query: &str, allow_short: bool) -> usize {
    section
        .lines()
        .filter_map(|line| {
            let line = line.trim().trim_start_matches("- ");
            ["检索别名：", "别名：", "名称：", "组合名称："]
                .iter()
                .find_map(|prefix| line.strip_prefix(prefix))
        })
        .map(|value| {
            let value = value
                .split(['。', '\n'])
                .next()
                .unwrap_or(value)
                .trim_end_matches('.');
            label_score(value, query, allow_short)
        })
        .max()
        .unwrap_or(0)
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

fn fragments(
    doc: &DocMeta,
    body: &str,
    query: &str,
    terms: &[String],
    structured_only: bool,
    limited: &mut bool,
) -> Vec<RankedFragment> {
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
    let explicit_person = ["是谁", "主播", "别名", "昵称", "名字", "称呼"]
        .iter()
        .any(|word| query.contains(word));
    let mut out = Vec::new();
    for section in &sections {
        if section.heading.chars().count() > 160 {
            *limited = true;
            continue;
        }
        let raw = &body[section.range.clone()];
        if !super::lineage::has_body_text(raw) {
            continue;
        }
        let heading_score = label_score(section.heading, query, false);
        let alias_score = aliases_score(raw, query, explicit_person || heading_score > 0);
        let score = heading_score.max(alias_score);
        let text = raw.trim();
        if score > 0
            && text.len() <= FACT_BYTES
            && raw
                .lines()
                .all(|line| context_applies(line, section.heading, ""))
        {
            let full = with_source(source_labels(text), source_note);
            if full.chars().count() <= FRAGMENT_CHARS {
                let priority = if raw.contains("检索别名：") {
                    200
                } else {
                    100
                };
                out.push(ranked(doc, section.range.clone(), full, priority + score));
                bound_candidates(&mut out, limited);
                continue;
            }
        }
        let qualifiers = raw
            .lines()
            .filter(|line| {
                let line = line.trim().trim_start_matches("- ");
                line.len() <= FACT_BYTES
                    && (line.starts_with("来源：")
                        || line.starts_with("语境：")
                        || line.starts_with("待核："))
            })
            .take(16)
            .map(source_labels)
            .collect::<Vec<_>>();
        let mut offset = section.range.start;
        for line in raw.split_inclusive('\n') {
            let raw_text = line.trim();
            if raw_text.len() > FACT_BYTES {
                *limited |= score > 0;
                offset += line.len();
                continue;
            }
            let rendered = source_labels(raw_text);
            let text = rendered.as_str();
            let lower = text.to_lowercase();
            let row_label = row_label(text);
            let row_score = row_label.map_or(0, |label| label_score(label, query, explicit_person));
            let section_score = if context_applies(text, section.heading, "") {
                score
            } else {
                0
            };
            let direct_match = terms.iter().any(|term| contains_term(&lower, term))
                || aliases_score(text, query, explicit_person || score > 0) > 0;
            let fact_heading = row_label
                .filter(|_| row_score > 0)
                .unwrap_or(section.heading);
            let qualifier = qualifiers
                .iter()
                .find(|qualifier| context_applies(qualifier, section.heading, text));
            let relevant = !text.starts_with('#')
                && !text.is_empty()
                && (section_score > 0 || row_score > 0 || direct_match);
            if relevant {
                if qualifier
                    .as_ref()
                    .is_some_and(|qualifier| qualifier.chars().count() > 160)
                {
                    *limited = true;
                    offset += line.len();
                    continue;
                }
                let excerpt = fact_excerpt(
                    fact_heading,
                    text,
                    qualifier.map(String::as_str),
                    None,
                    source_note.filter(|_| !raw_text.contains("](http")),
                );
                let relevance = section_score.max(row_score);
                let relevance = relevance + usize::from(relevance > 0 && direct_match) * 16;
                if excerpt.chars().count() <= FRAGMENT_CHARS {
                    out.push(ranked(
                        doc,
                        offset..offset + line.len(),
                        excerpt,
                        if relevance > 0 { 100 + relevance } else { 50 },
                    ));
                } else {
                    *limited = true;
                    let sentences = sentences(raw_text);
                    let limitations = sentences
                        .iter()
                        .map(|range| &raw_text[range.clone()])
                        .filter(|sentence| {
                            [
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
                        })
                        .collect::<Vec<_>>()
                        .join("");
                    let limitations = source_labels(&limitations);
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
                            .is_none_or(|citations| citations.chars().count() <= 160)
                    {
                        let raw_offset = offset + line.len() - line.trim_start().len();
                        for range in sentences.into_iter().take(32) {
                            let sentence = source_labels(&raw_text[range.clone()]);
                            let lower = sentence.to_lowercase();
                            let direct_match = terms.iter().any(|term| contains_term(&lower, term))
                                || aliases_score(&sentence, query, explicit_person || score > 0)
                                    > 0;
                            let relevance = section_score.max(row_score);
                            if relevance == 0 && !direct_match {
                                continue;
                            }
                            let relevance =
                                relevance + usize::from(relevance > 0 && direct_match) * 16;
                            let heading = row_label
                                .filter(|label| {
                                    *label != fact_heading && !sentence.starts_with(label)
                                })
                                .map(|label| format!("{fact_heading}\n{label}"));
                            let mut excerpt = fact_excerpt(
                                heading.as_deref().unwrap_or(fact_heading),
                                &sentence,
                                qualifier.map(String::as_str),
                                (!limitations.is_empty()).then_some(limitations.as_str()),
                                source_note.filter(|_| !raw_text.contains("](http")),
                            );
                            if let Some(citations) = &citations {
                                excerpt.push('\n');
                                excerpt.push_str(citations);
                            }
                            if excerpt.chars().count() <= FRAGMENT_CHARS {
                                out.push(ranked(
                                    doc,
                                    raw_offset + range.start..raw_offset + range.end,
                                    excerpt,
                                    if relevance > 0 { 100 + relevance } else { 50 },
                                ));
                                bound_candidates(&mut out, limited);
                            }
                        }
                    }
                }
            }
            offset += line.len();
            bound_candidates(&mut out, limited);
        }
    }
    if out.is_empty() && !structured_only {
        let mut offset = 0;
        for paragraph in body.split_inclusive("\n\n") {
            if !super::lineage::has_body_text(paragraph) {
                offset += paragraph.len();
                continue;
            }
            if paragraph.chars().count() > FRAGMENT_CHARS {
                *limited = true;
                offset += paragraph.len();
                continue;
            }
            let lower = paragraph.to_lowercase();
            let score = terms
                .iter()
                .filter(|term| contains_term(&lower, term))
                .count();
            if score > 0 {
                let text = paragraph.trim();
                if text.chars().count() <= FRAGMENT_CHARS {
                    out.push(ranked(
                        doc,
                        offset..offset + paragraph.len(),
                        text.to_owned(),
                        score,
                    ));
                } else {
                    *limited = true;
                }
            }
            offset += paragraph.len();
            if out.len() == HIT_LIMIT {
                *limited = true;
                break;
            }
        }
    }
    out.sort_by(|left, right| {
        right
            .score
            .cmp(&left.score)
            .then_with(|| left.fragment.start.cmp(&right.fragment.start))
    });
    if out.len() > HIT_LIMIT {
        *limited = true;
        out.truncate(HIT_LIMIT);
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

fn bound_candidates(out: &mut Vec<RankedFragment>, limited: &mut bool) {
    if out.len() > HIT_LIMIT * 2 {
        out.sort_by(|left, right| {
            right
                .score
                .cmp(&left.score)
                .then_with(|| left.fragment.start.cmp(&right.fragment.start))
        });
        out.truncate(HIT_LIMIT);
        *limited = true;
    }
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

fn ranked(doc: &DocMeta, range: Range<usize>, text: String, score: usize) -> RankedFragment {
    RankedFragment {
        fragment: KnownFragment {
            doc_id: doc.id.clone(),
            start: range.start,
            end: range.end,
            digest: format!("{:x}", Sha256::digest(text.as_bytes())),
            text,
            document_uses: Vec::new(),
        },
        score,
    }
}

#[cfg(test)]
mod tests;
