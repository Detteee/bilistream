//! One candidate pool and complete-unit budget for document-backed references.
//! The index is derived on save/import or an explicit transition, never by a
//! reply read. Provider/model execution and content mutation stay elsewhere.

use std::collections::{BTreeMap, HashSet};

use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use super::presentation::{Layout, REFERENCE_CHARS, REFERENCE_SLOTS};
use super::{comparison, lineage, DocKind, Error, Selection, SourcePlan, Store};
use crate::ai_usage::{Omission, OmissionKind};
use crate::notify::config::KnowledgeReply;

const INDEX_VERSION: &str = "complete_units_v1";
const MERGED_LIMIT: usize = 64;
const ADAPTER_LIMIT: usize = 32;
// At most the retained publication-block inventory may precede a usable
// shortlist. Rows stream through a cursor; only admitted units are retained.
const ADAPTER_SCAN_LIMIT: usize = lineage::MAX_TOTAL_BLOCKS + ADAPTER_LIMIT;
const QUERY_LIMIT: usize = 24;
const QUERY_LEXICAL_BYTES: usize = 512;
const QUERY_EXACT_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    Reply,
    Tool,
    Comparison,
    Caption,
    Term,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(super) struct UnitMeta {
    pub start: usize,
    pub end: usize,
    pub names: Vec<String>,
    pub intro: bool,
    #[serde(default)]
    pub disabled: bool,
}

pub(super) struct IndexedUnit {
    pub text: String,
    pub normalized: String,
    pub metadata: UnitMeta,
    pub block_id: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct Candidate {
    pub window_id: Option<String>,
    pub text: String,
    pub attribution: String,
    pub key: String,
    pub score: (usize, usize),
    pub priority: bool,
    pub uses: Vec<lineage::DocumentUse>,
    pub learned_uses: Vec<(
        crate::notify::scope::Audience,
        super::super::learned::ItemUse,
    )>,
    pub comparison_items: Vec<super::ComparisonItem>,
    pub pending_uses: Vec<(
        crate::notify::scope::Audience,
        super::super::learned::ComparisonUse,
    )>,
    pub fragment: Option<comparison::KnownFragment>,
}

pub(super) struct Selected {
    pub units: Vec<Candidate>,
    pub omissions: Vec<Omission>,
    pub omitted: Vec<ReferenceOmission>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ReferencePreview {
    pub selected: Vec<PreviewReference>,
    pub omitted: Vec<ReferenceOmission>,
    pub query_limited: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct PreviewReference {
    pub source_key: String,
    pub revision: Option<u64>,
    pub text: String,
    pub attribution: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ReferenceOmission {
    pub source_key: String,
    pub reason: OmissionReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OmissionReason {
    Budget,
    Oversize,
    IndexPending,
    NoCompleteUnit,
}

impl Candidate {
    pub(super) fn reference_unit(&self) -> super::reference_usage::Unit {
        use super::reference_usage::{Reference, Unit};
        let mut references = self
            .uses
            .iter()
            .map(|reference| {
                Reference::document(&reference.document_id, reference.document_revision)
            })
            .collect::<Vec<_>>();
        for (_, reference) in &self.learned_uses {
            references.push(Reference::learned(&reference.id, reference.revision));
        }
        references.sort();
        references.dedup();
        Unit {
            text: self.text.clone(),
            references,
        }
    }

    fn source_key(&self) -> String {
        self.fragment
            .as_ref()
            .map(|fragment| fragment.doc_id.clone())
            .or_else(|| {
                self.learned_uses
                    .first()
                    .map(|(_, held)| format!("learned:{}", held.id))
            })
            .or_else(|| {
                self.pending_uses
                    .first()
                    .map(|(_, held)| format!("learned:{}", held.id))
            })
            .unwrap_or_else(|| self.key.clone())
    }

    fn preview(&self) -> PreviewReference {
        let revision = self
            .learned_uses
            .first()
            .map(|(_, held)| held.revision)
            .or_else(|| self.uses.first().map(|held| held.document_revision));
        PreviewReference {
            source_key: self.source_key(),
            revision,
            text: self.text.clone(),
            attribution: self.attribution.clone(),
        }
    }
}

impl Selected {
    pub fn into_selection(self) -> Selection {
        Selection {
            reference_units: self.units.iter().map(Candidate::reference_unit).collect(),
            lines: self.units.iter().map(|unit| unit.text.clone()).collect(),
            learned_uses: self
                .units
                .iter()
                .flat_map(|unit| unit.learned_uses.clone())
                .collect(),
            document_uses: self.units.into_iter().flat_map(|unit| unit.uses).collect(),
            omissions: self.omissions,
        }
    }
}

pub(crate) fn normalize(raw: &str) -> String {
    raw.nfkc()
        .flat_map(char::to_lowercase)
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn matches(text: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let ascii = needle
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || "_-".contains(ch));
    let numeric = needle.chars().all(|ch| ch.is_ascii_digit());
    text.match_indices(needle).any(|(start, _)| {
        let before = text[..start].chars().next_back();
        let after = text[start + needle.len()..].chars().next();
        (!ascii
            || (!before.is_some_and(|ch| ch.is_ascii_alphanumeric() || "_-".contains(ch))
                && !after.is_some_and(|ch| ch.is_ascii_alphanumeric() || "_-".contains(ch))))
            && (!numeric || !before.is_some_and(char::is_alphanumeric))
    })
}

pub(crate) fn match_score(
    query: &str,
    terms: &[String],
    normalized: &str,
    names: &[String],
) -> (usize, usize) {
    let exact = names
        .iter()
        .map(|name| normalize(name))
        .filter(|name| matches(query, name))
        .map(|name| name.chars().count())
        .max()
        .unwrap_or(0);
    let coverage = terms
        .iter()
        .filter(|term| matches(normalized, term))
        .count();
    (exact, coverage)
}

pub(super) fn terms(raw: &str) -> Vec<String> {
    let normalized = normalize(prefix(raw, QUERY_LEXICAL_BYTES));
    let mut base = Vec::new();
    let mut run = String::new();
    let mut cjk = false;
    let flush = |run: &mut String, out: &mut Vec<String>| {
        let mut word = run.as_str();
        while let Some(rest) = super::QUESTION_TAILS
            .iter()
            .find_map(|tail| word.strip_suffix(tail))
        {
            word = rest;
        }
        if word.chars().count() >= 2 && word.chars().any(char::is_alphanumeric) {
            out.push(word.to_string());
        }
        run.clear();
    };
    for ch in normalized.chars() {
        if !ch.is_alphanumeric() && ch != '-' && ch != '_' {
            flush(&mut run, &mut base);
            continue;
        }
        let next = if matches!(ch, '-' | '_') {
            cjk
        } else {
            super::is_cjk(ch)
        };
        if cjk != next {
            flush(&mut run, &mut base);
        }
        cjk = next;
        run.push(ch);
    }
    flush(&mut run, &mut base);
    base.retain(|term| !term.chars().all(|ch| ch.is_ascii_digit()) || matches(&normalized, term));
    let mut out = Vec::new();
    for word in &base {
        if !out.contains(word) && out.len() < QUERY_LIMIT {
            out.push(word.clone());
        }
    }
    // A bounded lexical fallback for unsegmented CJK; exact names are ranked
    // separately and do not require a trigram to be known.
    for word in base {
        let chars = word.chars().collect::<Vec<_>>();
        if chars.iter().all(|ch| super::is_cjk(*ch)) {
            for size in [3, 2] {
                for window in chars.windows(size) {
                    if out.len() == QUERY_LIMIT {
                        return out;
                    }
                    let term = window.iter().collect::<String>();
                    if !out.contains(&term) {
                        out.push(term);
                    }
                }
            }
        }
    }
    out
}

fn prefix(raw: &str, limit: usize) -> &str {
    let mut end = raw.len().min(limit);
    while !raw.is_char_boundary(end) {
        end -= 1;
    }
    &raw[..end]
}

fn query_omissions(raw: &str) -> Vec<Omission> {
    if raw.len() > QUERY_LEXICAL_BYTES {
        vec![Omission {
            kind: OmissionKind::Other,
            items: Some(1),
            chars: Some(
                raw[prefix(raw, QUERY_LEXICAL_BYTES).len()..]
                    .chars()
                    .count() as u64,
            ),
        }]
    } else {
        Vec::new()
    }
}

fn names(raw: &str) -> Vec<String> {
    raw.split([
        '（', '）', '(', ')', '/', '／', '：', ':', '；', ';', '、', ',',
    ])
    .map(normalize)
    .filter(|name| !name.is_empty() && name.chars().count() <= 80)
    .collect()
}

/// Plain, structured and glossary units share one derived index. Published
/// blocks are indivisible and retain their own source qualification.
pub(super) fn index(
    body: &str,
    kind: DocKind,
    entries: &[super::super::meme::ParsedEntry],
    publication: Option<&lineage::DocumentPublication>,
) -> Result<Vec<IndexedUnit>, Error> {
    let mut out = Vec::new();
    if kind == DocKind::Glossary {
        let mut offset = 0;
        let lines = body
            .split_inclusive('\n')
            .map(|line| {
                let span = (offset, offset + line.len());
                offset += line.len();
                span
            })
            .collect::<Vec<_>>();
        for entry in entries {
            let (start, end) = lines
                .get(entry.line.saturating_sub(1))
                .copied()
                .unwrap_or((0, body.len()));
            let text = format!(
                "{}：{}{}",
                entry.term,
                entry.meaning,
                if entry.how_to_reply.is_empty() {
                    String::new()
                } else {
                    format!("；用法：{}", entry.how_to_reply)
                }
            );
            let mut names = vec![normalize(&entry.term)];
            names.extend(entry.aliases.iter().map(|alias| normalize(alias)));
            out.push(IndexedUnit {
                normalized: normalize(&format!("{} {}", text, names.join(" "))),
                text,
                metadata: UnitMeta {
                    start,
                    end,
                    names,
                    intro: false,
                    disabled: !entry.enabled,
                },
                block_id: None,
            });
        }
        return Ok(out);
    }
    if let Some(publication) = publication {
        publication.validate_body(body)?;
    }
    let blocks = publication
        .map(|publication| publication.blocks.as_slice())
        .unwrap_or(&[]);
    let mut masked = body.as_bytes().to_vec();
    for block in blocks {
        for byte in &mut masked[block.range()] {
            if !matches!(*byte, b'\n' | b'\r') {
                *byte = b' ';
            }
        }
    }
    let authored = String::from_utf8(masked).map_err(|_| Error::NotUtf8)?;
    let sections = comparison::sections(&authored, &mut false);
    for fragment in comparison::index(&authored) {
        let section = sections.iter().find(|section| {
            section.range.start <= fragment.start && section.range.end >= fragment.end
        });
        let mut labels = section
            .map(|section| names(section.heading))
            .unwrap_or_default();
        if let Some(section) = section {
            for line in authored[section.range.clone()].lines() {
                let line = line.trim().trim_start_matches("- ");
                if let Some(value) = ["检索别名：", "别名：", "名称：", "组合名称："]
                    .iter()
                    .find_map(|prefix| line.strip_prefix(prefix))
                {
                    labels.extend(names(value.trim_end_matches('。')));
                }
            }
        }
        let intro = section.is_none() && fragment.start == 0;
        let normalized = normalize(&format!("{} {}", fragment.text, labels.join(" ")));
        out.push(IndexedUnit {
            text: fragment.text,
            normalized,
            metadata: UnitMeta {
                start: fragment.start,
                end: fragment.end,
                names: labels,
                intro,
                disabled: false,
            },
            block_id: None,
        });
    }
    for block in blocks {
        let text = body[block.range()].to_owned();
        out.push(IndexedUnit {
            normalized: normalize(&text),
            text,
            metadata: UnitMeta {
                start: block.start,
                end: block.end,
                ..Default::default()
            },
            block_id: Some(block.id.clone()),
        });
    }
    out.sort_by_key(|unit| (unit.metadata.start, unit.metadata.end));
    // Repeated authored lines share one reference. Canonical body bytes remain
    // intact; the existing body cap bounds indexing without a new upload limit.
    let mut seen = HashSet::new();
    out.retain(|unit| unit.block_id.is_some() || seen.insert(unit.text.clone()));
    Ok(out)
}

pub(super) fn initialize_schema(conn: &Connection) -> Result<(), Error> {
    let columns = conn
        .prepare("PRAGMA table_info(chunks)")
        .map_err(Error::Db)?
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(Error::Db)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(Error::Db)?;
    if !columns.iter().any(|name| name == "unit_json") {
        conn.execute_batch("ALTER TABLE chunks ADD COLUMN unit_json TEXT NOT NULL DEFAULT ''; ALTER TABLE chunks ADD COLUMN normalized TEXT NOT NULL DEFAULT '';").map_err(Error::Db)?;
    }
    Ok(())
}

pub(super) fn store_units(
    tx: &Transaction<'_>,
    id: &str,
    units: &[IndexedUnit],
) -> Result<(), Error> {
    tx.execute("DELETE FROM chunks_fts WHERE doc_id=?1", [id])
        .map_err(Error::Db)?;
    tx.execute("DELETE FROM chunks WHERE doc_id=?1", [id])
        .map_err(Error::Db)?;
    for (ordinal, unit) in units.iter().enumerate() {
        let metadata = serde_json::to_string(&unit.metadata).map_err(|_| Error::BadScope)?;
        tx.execute("INSERT INTO chunks(doc_id,ordinal,text,block_id,unit_json,normalized) VALUES (?1,?2,?3,?4,?5,?6)",
            params![id,ordinal as u64,unit.text,unit.block_id,metadata,unit.normalized]).map_err(Error::Db)?;
        tx.execute(
            "INSERT INTO chunks_fts(rowid,text,doc_id) VALUES (?1,?2,?3)",
            params![tx.last_insert_rowid(), unit.normalized, id],
        )
        .map_err(Error::Db)?;
    }
    tx.execute("INSERT INTO knowledge_meta(name,value) VALUES (?1,?2) ON CONFLICT(name) DO UPDATE SET value=excluded.value",
        params![format!("retrieval:{id}"),INDEX_VERSION]).map_err(Error::Db)?;
    Ok(())
}

/// Called by the explicit startup/transition owner, never by select/open.
/// Keeps canonical document metadata/body/revision/receipt unchanged.
pub(crate) fn rebuild_in(tx: &Transaction<'_>) -> Result<(), Error> {
    let mut after = String::new();
    loop {
        let id=tx.query_row("SELECT id FROM docs WHERE kind IN ('document','glossary') AND id>?1 ORDER BY id LIMIT 1",[&after],|row|row.get::<_,String>(0)).optional().map_err(Error::Db)?;
        let Some(id) = id else { break };
        let doc = super::documents::read(tx, &id)?.ok_or(Error::NotFound)?;
        let entries = if doc.meta.kind == DocKind::Glossary {
            super::super::meme::parse_glossary(&doc.body)
                .map_err(Error::Glossary)?
                .entries
        } else {
            Vec::new()
        };
        let publication = lineage::load_for_doc(tx, &doc.meta, &doc.body)?;
        let units = index(&doc.body, doc.meta.kind, &entries, publication.as_ref())?;
        store_units(tx, &id, &units)?;
        after = id;
    }
    Ok(())
}

pub(super) fn select(
    store: &Store,
    plan: &SourcePlan,
    raw: &str,
    local_id: Option<u32>,
    purpose: Purpose,
) -> Result<Selected, Error> {
    let candidates = documents(store, plan, raw, local_id, purpose)?;
    Ok(pack_query(candidates, purpose, raw))
}

pub(super) fn documents(
    store: &Store,
    plan: &SourcePlan,
    raw: &str,
    local_id: Option<u32>,
    purpose: Purpose,
) -> Result<Vec<Candidate>, Error> {
    if !plan.enabled && purpose != Purpose::Tool && purpose != Purpose::Caption {
        return Ok(Vec::new());
    }
    let mut docs = plan.eligible(store, local_id, purpose == Purpose::Caption, true)?;
    if purpose == Purpose::Term {
        docs.retain(|doc| doc.kind == DocKind::Glossary);
    }
    if docs.is_empty() {
        return Ok(Vec::new());
    }
    let query = normalize(prefix(raw, QUERY_EXACT_BYTES));
    let terms = terms(raw);
    let ids = serde_json::to_string(&docs.iter().map(|doc| &doc.id).collect::<Vec<_>>())
        .map_err(|_| Error::BadScope)?;
    let mut conn = super::read(store)?;
    let tx = conn.transaction().map_err(Error::Db)?;
    let pending:u64=tx.query_row("SELECT count(*) FROM docs WHERE id IN (SELECT value FROM json_each(?1)) AND NOT EXISTS (SELECT 1 FROM knowledge_meta WHERE name='retrieval:'||docs.id AND value=?2)",params![ids,INDEX_VERSION],|row|row.get(0)).map_err(Error::Db)?;
    if pending > 0 {
        return Err(Error::Publication("retrieval_index_pending"));
    }
    let mut publications = BTreeMap::<String, lineage::DocumentPublication>::new();
    let mut admit = |row: &Row| -> Result<Option<Vec<lineage::DocumentUse>>, Error> {
        let Some(doc) = docs.iter().find(|doc| doc.id == row.doc_id) else {
            return Ok(None);
        };
        if purpose == Purpose::Comparison && row.block_id.is_some() {
            return Ok(None);
        }
        let meta: UnitMeta = serde_json::from_str(&row.metadata)
            .map_err(|_| Error::Publication("retrieval_index_invalid"))?;
        let priority_intro = purpose == Purpose::Reply
            && meta.intro
            && plan.usage(&doc.id, &doc.source_pack, doc.kind).reply
                == KnowledgeReply::PriorityExcerpt;
        if meta.disabled
            || (match_score(&query, &terms, &row.normalized, &meta.names) == (0, 0)
                && !priority_intro)
        {
            return Ok(None);
        }
        if row.block_id.is_none() && doc.publication.is_none() {
            return lineage::chunk_use(store, &tx, doc, None);
        }
        if !publications.contains_key(&doc.id) {
            let document = super::documents::read(&tx, &doc.id)?.ok_or(Error::NotFound)?;
            if document.meta.revision != doc.revision {
                return Err(Error::Revoked);
            }
            let publication = lineage::load_for_doc(&tx, &document.meta, &document.body)?
                .ok_or(Error::Publication("publication_binding_missing"))?;
            // Cache validated metadata only. A document with many matching
            // blocks is read once; no corpus bodies are held in memory.
            publications.insert(doc.id.clone(), publication);
        }
        let Some(block_id) = row.block_id.as_deref() else {
            return Ok(Some(vec![lineage::DocumentUse::authored(doc)]));
        };
        let block = publications[&doc.id]
            .blocks
            .iter()
            .find(|block| block.id == block_id)
            .ok_or(Error::Publication("publication_block_missing"))?;
        if !lineage::block_current(store, &tx, block, super::now_secs())? {
            return Ok(None);
        }
        Ok(Some(vec![lineage::DocumentUse {
            document_id: doc.id.clone(),
            document_revision: doc.revision,
            block_id: Some(block.id.clone()),
            text_sha256: block.text_sha256.clone(),
        }]))
    };
    let mut rows = BTreeMap::new();
    let fts = terms
        .iter()
        .filter(|term| term.chars().count() >= 3)
        .map(|term| format!("\"{}\"", term.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ");
    if !fts.is_empty() {
        collect_rows(&tx,"SELECT c.id,c.doc_id,c.text,c.block_id,c.unit_json,c.normalized FROM chunks_fts JOIN chunks c ON c.id=chunks_fts.rowid WHERE chunks_fts MATCH ?1 AND c.doc_id IN (SELECT value FROM json_each(?2)) AND COALESCE(json_extract(c.unit_json,'$.disabled'),0)=0 ORDER BY chunks_fts.rank,c.id LIMIT ?3",params![fts,ids,ADAPTER_SCAN_LIMIT],&mut rows,&mut admit)?;
    }
    let encoded = serde_json::to_string(&terms).map_err(|_| Error::BadScope)?;
    collect_rows(&tx,"SELECT c.id,c.doc_id,c.text,c.block_id,c.unit_json,c.normalized FROM chunks c WHERE c.doc_id IN (SELECT value FROM json_each(?2)) AND COALESCE(json_extract(c.unit_json,'$.disabled'),0)=0 AND (EXISTS (SELECT 1 FROM json_each(c.unit_json,'$.names') n WHERE instr(?1,n.value)>0) OR EXISTS (SELECT 1 FROM json_each(?3) q WHERE length(q.value)<3 AND instr(c.normalized,q.value)>0)) ORDER BY c.doc_id,c.ordinal LIMIT ?4",params![query,ids,encoded,ADAPTER_SCAN_LIMIT],&mut rows,&mut admit)?;
    if purpose == Purpose::Reply {
        let priority = docs
            .iter()
            .filter(|doc| {
                plan.usage(&doc.id, &doc.source_pack, doc.kind).reply
                    == KnowledgeReply::PriorityExcerpt
            })
            .map(|doc| &doc.id)
            .collect::<Vec<_>>();
        collect_rows(&tx,"SELECT c.id,c.doc_id,c.text,c.block_id,c.unit_json,c.normalized FROM chunks c WHERE c.doc_id IN (SELECT value FROM json_each(?1)) AND json_extract(c.unit_json,'$.intro')=1 ORDER BY c.doc_id,c.ordinal LIMIT ?2",params![serde_json::to_string(&priority).map_err(|_|Error::BadScope)?,ADAPTER_SCAN_LIMIT],&mut rows,&mut admit)?;
    }
    let local_docs = docs
        .iter()
        .filter(|doc| {
            doc.kind == DocKind::Glossary && matches!(doc.scope, super::Scope::Local { .. })
        })
        .map(|doc| &doc.id)
        .collect::<Vec<_>>();
    let candidate_names = rows
        .values()
        .map(|row| serde_json::from_str::<UnitMeta>(&row.metadata))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| Error::Publication("retrieval_index_invalid"))?
        .into_iter()
        .flat_map(|meta| meta.names)
        .collect::<HashSet<_>>();
    let mut scoped_names = HashSet::new();
    if !local_docs.is_empty() && !candidate_names.is_empty() {
        let mut statement = tx.prepare("SELECT DISTINCT n.value FROM chunks c,json_each(c.unit_json,'$.names') n WHERE c.doc_id IN (SELECT value FROM json_each(?1)) AND n.value IN (SELECT value FROM json_each(?2))").map_err(Error::Db)?;
        let names = statement
            .query_map(
                params![
                    serde_json::to_string(&local_docs).map_err(|_| Error::BadScope)?,
                    serde_json::to_string(&candidate_names).map_err(|_| Error::BadScope)?
                ],
                |row| row.get::<_, String>(0),
            )
            .map_err(Error::Db)?;
        for name in names {
            scoped_names.insert(name.map_err(Error::Db)?);
        }
    }
    let mut out = Vec::new();
    for (id, row) in rows {
        let Some(doc) = docs.iter().find(|doc| doc.id == row.doc_id) else {
            continue;
        };
        if purpose == Purpose::Comparison && row.block_id.is_some() {
            continue;
        }
        let meta: UnitMeta = serde_json::from_str(&row.metadata)
            .map_err(|_| Error::Publication("retrieval_index_invalid"))?;
        if meta.disabled
            || (doc.kind == DocKind::Glossary
                && matches!(doc.scope, super::Scope::All { .. })
                && meta.names.iter().any(|name| scoped_names.contains(name)))
        {
            continue;
        }
        let (exact, coverage) = match_score(&query, &terms, &row.normalized, &meta.names);
        let priority = purpose == Purpose::Reply
            && plan.usage(&doc.id, &doc.source_pack, doc.kind).reply
                == KnowledgeReply::PriorityExcerpt;
        if exact == 0 && coverage == 0 && !(priority && meta.intro) {
            continue;
        }
        let text = if doc.title.is_empty() {
            row.text.clone()
        } else {
            format!("[{}] {}", doc.title, row.text)
        };
        let fragment = comparison::KnownFragment {
            doc_id: doc.id.clone(),
            start: meta.start,
            end: meta.end,
            text: row.text,
        };
        out.push(Candidate {
            window_id: None,
            text,
            attribution: doc.title.clone(),
            key: format!("{}:{id}", doc.id),
            score: (exact, coverage),
            priority,
            uses: row.uses,
            learned_uses: Vec::new(),
            comparison_items: Vec::new(),
            pending_uses: Vec::new(),
            fragment: Some(fragment),
        });
    }
    // The three adapters retain at most 96 units. The final merged packer owns
    // the 64-unit cap so its priority reservation still sees every admitted unit.
    Ok(out)
}

struct Row {
    doc_id: String,
    text: String,
    block_id: Option<String>,
    metadata: String,
    normalized: String,
    uses: Vec<lineage::DocumentUse>,
}
fn collect_rows<P: rusqlite::Params>(
    conn: &Connection,
    sql: &str,
    params: P,
    out: &mut BTreeMap<i64, Row>,
    admit: &mut impl FnMut(&Row) -> Result<Option<Vec<lineage::DocumentUse>>, Error>,
) -> Result<(), Error> {
    let mut statement = conn.prepare(sql).map_err(Error::Db)?;
    let mut accepted = 0;
    for row in statement
        .query_map(params, |row| {
            Ok((
                row.get(0)?,
                Row {
                    doc_id: row.get(1)?,
                    text: row.get(2)?,
                    block_id: row.get(3)?,
                    metadata: row.get(4)?,
                    normalized: row.get(5)?,
                    uses: Vec::new(),
                },
            ))
        })
        .map_err(Error::Db)?
    {
        let (id, mut row) = row.map_err(Error::Db)?;
        let Some(uses) = admit(&row)? else { continue };
        row.uses = uses;
        out.insert(id, row);
        accepted += 1;
        if accepted == ADAPTER_LIMIT {
            break;
        }
    }
    Ok(())
}

pub(super) fn learned(
    store: &Store,
    raw: &str,
    community: Option<&crate::notify::scope::Domain>,
) -> Result<Vec<Candidate>, Error> {
    use super::super::learned::Kind;
    learned_kinds(store, raw, community, &[Kind::Fact, Kind::Term])
}

pub(super) fn learned_kinds(
    store: &Store,
    raw: &str,
    community: Option<&crate::notify::scope::Domain>,
    kinds: &[super::super::learned::Kind],
) -> Result<Vec<Candidate>, Error> {
    use super::super::learned::{self, ItemUse};
    use crate::notify::scope::Audience;
    let audience = community.map_or(Audience::Global, |domain| Audience::Community {
        domain: domain.clone(),
    });
    let query = normalize(prefix(raw, QUERY_EXACT_BYTES));
    let mut terms = terms(raw);
    terms.truncate(16);
    if terms.is_empty() {
        return Ok(Vec::new());
    }
    let rows = learned::candidate_rows(store, &audience, &query, &terms, kinds, 32)
        .map_err(|error| Error::Sync(std::io::Error::other(error.to_string())))?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let reference = ItemUse {
                id: row.id.clone(),
                revision: row.revision,
                evidence_refs: row.evidence_refs,
            };
            Candidate {
                window_id: row.window_id,
                text: format!("[{}] {}", row.attribution, row.text),
                attribution: row.attribution,
                key: format!("learned:{}", row.id),
                score: row.score,
                priority: false,
                uses: Vec::new(),
                learned_uses: vec![(audience.clone(), reference)],
                comparison_items: Vec::new(),
                pending_uses: Vec::new(),
                fragment: None,
            }
        })
        .collect())
}

pub(super) fn learned_comparison(
    store: &Store,
    raw: &str,
    community: Option<&crate::notify::scope::Domain>,
) -> Result<Vec<Candidate>, Error> {
    use super::super::learned::{self, ItemUse, State};
    use crate::notify::scope::Audience;
    let audience = community.map_or(Audience::Global, |domain| Audience::Community {
        domain: domain.clone(),
    });
    let query = normalize(raw);
    let mut terms = terms(raw);
    terms.truncate(16);
    let rows = learned::comparison_rows(store, &audience, &query, &terms, ADAPTER_LIMIT)
        .map_err(|error| Error::Sync(std::io::Error::other(error.to_string())))?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let reference = row.reference;
            let learned_use = (reference.state == State::Enabled).then(|| {
                (
                    audience.clone(),
                    ItemUse {
                        id: reference.id.clone(),
                        revision: reference.revision,
                        evidence_refs: reference.evidence_refs.clone(),
                    },
                )
            });
            let item = super::ComparisonItem {
                id: reference.id.clone(),
                revision: reference.revision,
                state: reference.state,
                kind: row.kind,
            };
            Candidate {
                window_id: row.window_id,
                text: format!("[{}] {}", row.attribution, row.text),
                attribution: row.attribution,
                key: format!("learned:{}", reference.id),
                score: row.score,
                priority: false,
                uses: Vec::new(),
                learned_uses: learned_use.into_iter().collect(),
                comparison_items: vec![item],
                pending_uses: (reference.state == State::Pending)
                    .then(|| (audience.clone(), reference))
                    .into_iter()
                    .collect(),
                fragment: None,
            }
        })
        .collect())
}

pub(super) fn pack(candidates: Vec<Candidate>, purpose: Purpose) -> Selected {
    let (slots, chars, layout) = match purpose {
        Purpose::Caption => (2, 480, Layout::Plain),
        Purpose::Term => (2, 400, Layout::Plain),
        Purpose::Reply => (REFERENCE_SLOTS, REFERENCE_CHARS, Layout::Reply),
        Purpose::Tool => (REFERENCE_SLOTS, REFERENCE_CHARS, Layout::Tool),
        Purpose::Comparison => (REFERENCE_SLOTS, REFERENCE_CHARS, Layout::Comparison),
    };
    pack_layout(candidates, slots, chars, purpose == Purpose::Reply, layout)
}

pub(super) fn pack_query(candidates: Vec<Candidate>, purpose: Purpose, raw: &str) -> Selected {
    let mut selected = pack(candidates, purpose);
    selected.omissions.extend(query_omissions(raw));
    selected
}

pub(super) fn pack_budget(
    candidates: Vec<Candidate>,
    slots: usize,
    chars: usize,
    priority: bool,
) -> Selected {
    pack_layout(candidates, slots, chars, priority, Layout::Plain)
}

fn pack_layout(
    mut candidates: Vec<Candidate>,
    slots: usize,
    chars: usize,
    priority: bool,
    layout: Layout,
) -> Selected {
    let mut merged: Vec<Candidate> = Vec::with_capacity(candidates.len());
    for unit in candidates {
        if unit.window_id.is_some() {
            if let Some(existing) = merged
                .iter_mut()
                .find(|existing| existing.window_id == unit.window_id && existing.text == unit.text)
            {
                existing.score = existing.score.max(unit.score);
                extend_unique(&mut existing.learned_uses, unit.learned_uses);
                extend_unique(&mut existing.pending_uses, unit.pending_uses);
                extend_unique(&mut existing.comparison_items, unit.comparison_items);
                continue;
            }
        }
        merged.push(unit);
    }
    candidates = merged;
    candidates.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.key.cmp(&b.key)));
    let mut skipped = 0;
    let mut skipped_chars = 0;
    let mut omitted = Vec::new();
    if candidates.len() > MERGED_LIMIT {
        let mut keep = HashSet::new();
        let mut reserved = Vec::<&Candidate>::new();
        let mut reserved_chars = 0;
        if priority {
            for (index, unit) in candidates
                .iter()
                .enumerate()
                .filter(|(_, unit)| unit.priority)
            {
                let cost = unit.text.chars().count();
                if reserved.len() < 2
                    && reserved_chars + cost <= 400
                    && !reserved.iter().any(|held| duplicate_unit(held, unit))
                {
                    keep.insert(index);
                    reserved.push(unit);
                    reserved_chars += cost;
                }
            }
        }
        for index in 0..candidates.len() {
            if keep.len() == MERGED_LIMIT {
                break;
            }
            keep.insert(index);
        }
        candidates = candidates
            .into_iter()
            .enumerate()
            .filter_map(|(index, unit)| {
                if keep.contains(&index) {
                    return Some(unit);
                }
                skipped += 1;
                skipped_chars += unit.text.chars().count();
                let omission = ReferenceOmission {
                    source_key: unit.source_key(),
                    reason: OmissionReason::Budget,
                };
                if !omitted.contains(&omission) {
                    omitted.push(omission);
                }
                None
            })
            .collect();
    }
    let mut units = Vec::<Candidate>::new();
    let mut selected = HashSet::new();
    let mut used = layout.overhead();
    let mut priority_chars = 0;
    if priority {
        for (index, unit) in candidates
            .iter()
            .enumerate()
            .filter(|(_, unit)| unit.priority)
        {
            if units.iter().any(|held| duplicate_unit(held, unit)) {
                continue;
            }
            let cost = unit.text.chars().count();
            if units.len() >= 2 {
                break;
            }
            if priority_chars + cost > 400 {
                continue;
            }
            priority_chars += cost;
            used += layout.cost(&unit.text, &unit.comparison_items);
            selected.insert(index);
            units.push(unit.clone());
        }
    }
    for (index, unit) in candidates.into_iter().enumerate() {
        if selected.contains(&index) {
            continue;
        }
        if units.iter().any(|held| duplicate_unit(held, &unit)) {
            continue;
        }
        if unit.priority && unit.score == (0, 0) {
            skipped += 1;
            skipped_chars += unit.text.chars().count();
            let omission = ReferenceOmission {
                source_key: unit.source_key(),
                reason: if unit.text.chars().count() > 400 {
                    OmissionReason::Oversize
                } else {
                    OmissionReason::Budget
                },
            };
            if !omitted.contains(&omission) {
                omitted.push(omission);
            }
            continue;
        }
        let cost = layout.cost(&unit.text, &unit.comparison_items);
        if units.len() >= slots || used + cost > chars {
            skipped += 1;
            skipped_chars += cost;
            let omission = ReferenceOmission {
                source_key: unit.source_key(),
                reason: if layout.overhead() + cost > chars {
                    OmissionReason::Oversize
                } else {
                    OmissionReason::Budget
                },
            };
            if !omitted.contains(&omission) {
                omitted.push(omission);
            }
            continue;
        }
        used += cost;
        units.push(unit);
    }
    let omissions = if skipped > 0 {
        vec![Omission {
            kind: OmissionKind::KnowledgeSkipped,
            items: Some(skipped),
            chars: Some(skipped_chars as u64),
        }]
    } else {
        Vec::new()
    };
    Selected {
        units,
        omissions,
        omitted,
    }
}

fn extend_unique<Value: PartialEq>(target: &mut Vec<Value>, incoming: Vec<Value>) {
    for value in incoming {
        if !target.contains(&value) {
            target.push(value);
        }
    }
}

/// Runs the same pure candidate selection and packing as the runtime. Preview
/// never adopts references, records request usage or increments delivery counts.
pub(super) fn preview(
    store: &Store,
    plan: &SourcePlan,
    raw: &str,
    local_id: Option<u32>,
    caption: bool,
) -> Result<ReferencePreview, Error> {
    let purpose = if caption {
        Purpose::Caption
    } else {
        Purpose::Reply
    };
    let local_id = if caption { None } else { local_id };
    let eligible = plan.eligible(store, local_id, caption, true)?;
    let mut candidates = match documents(store, plan, raw, local_id, purpose) {
        Ok(candidates) => candidates,
        Err(Error::Publication("retrieval_index_pending")) => {
            let conn = super::read(store)?;
            let mut omitted = Vec::new();
            for doc in eligible {
                let ready = conn
                    .query_row(
                        "SELECT value=?2 FROM knowledge_meta WHERE name=?1",
                        params![format!("retrieval:{}", doc.id), INDEX_VERSION],
                        |row| row.get::<_, bool>(0),
                    )
                    .optional()
                    .map_err(Error::Db)?
                    .unwrap_or(false);
                if !ready {
                    omitted.push(ReferenceOmission {
                        source_key: doc.id,
                        reason: OmissionReason::IndexPending,
                    });
                }
            }
            return Ok(ReferencePreview {
                selected: Vec::new(),
                omitted,
                query_limited: !query_omissions(raw).is_empty(),
            });
        }
        Err(error) => return Err(error),
    };
    let mut missing = Vec::new();
    if !caption && plan.enabled {
        for doc in &eligible {
            if plan.usage(&doc.id, &doc.source_pack, doc.kind).reply
                == KnowledgeReply::PriorityExcerpt
                && !candidates.iter().any(|unit| {
                    unit.fragment
                        .as_ref()
                        .is_some_and(|fragment| fragment.doc_id == doc.id)
                })
            {
                missing.push(ReferenceOmission {
                    source_key: doc.id.clone(),
                    reason: OmissionReason::NoCompleteUnit,
                });
            }
        }
        candidates.extend(learned(store, raw, plan.community())?);
    }
    let selected = pack_query(candidates, purpose, raw);
    missing.extend(selected.omitted);
    Ok(ReferencePreview {
        selected: selected.units.iter().map(Candidate::preview).collect(),
        omitted: missing,
        query_limited: !query_omissions(raw).is_empty(),
    })
}

fn duplicate_unit(left: &Candidate, right: &Candidate) -> bool {
    // Identical qualified text with the same attribution needs one authorized
    // source. Keep its chosen provenance; duplicates never widen the scan.
    if left.text == right.text && left.attribution == right.attribution {
        return true;
    }
    match (&left.fragment, &right.fragment) {
        (Some(a), Some(b)) => {
            a.doc_id == b.doc_id
                && ((a.start <= b.start && a.end >= b.end)
                    || (b.start <= a.start && b.end >= a.end))
        }
        _ => left.key == right.key,
    }
}

#[cfg(test)]
mod tests;
