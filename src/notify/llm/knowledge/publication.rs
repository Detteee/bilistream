use std::collections::{BTreeMap, BTreeSet};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use super::documents::{self, Document};
use super::lineage::{self, Block, DocumentPublication, EntryRef, Origin, RootOrigin, Route};
use super::{DocDraft, DocKind, Error, PackMeta, Scope, Store};
use crate::notify::llm::learning::{
    self, Audience, Entry, Kind, OperationKey, OperationReceipt, OperationResult, Source,
};

const MAX_SELECTION: usize = 16;
const MAX_DRAFT_CHARS: usize = 4000;
const MAX_DRAFT_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PrepareRequest {
    pub entries: Vec<EntryRef>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Material {
    pub entry: EntryRef,
    pub topic: String,
    pub predicate: String,
    pub kind: Kind,
    pub text: String,
    pub context: String,
    pub valid_from: Option<u64>,
    pub valid_until: Option<u64>,
    pub draft: String,
    pub subject_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SectionRef {
    pub start: usize,
    pub end: usize,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Suggestion {
    pub document_id: String,
    pub document_revision: u64,
    pub body_sha256: String,
    pub title: String,
    pub heading: String,
    pub occurrence: usize,
    pub section: SectionRef,
    pub reason: &'static str,
}

#[derive(Debug, Serialize)]
pub(crate) struct Prepared {
    pub operation_epoch: u64,
    pub retirement_epoch: u64,
    pub materials: Vec<Material>,
    pub suggestions: Vec<Suggestion>,
    pub limited: bool,
    pub model_called: bool,
    pub identity_digest: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Target {
    New {
        title: String,
        filename: String,
        scope: Scope,
    },
    Existing {
        id: String,
        revision: u64,
        body_sha256: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BlockEdit {
    pub section: Option<SectionRef>,
    pub replace_block: Option<String>,
    pub entries: Vec<EntryRef>,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviewRequest {
    pub operation: OperationKey,
    pub retirement_epoch: u64,
    pub identity_digest: String,
    pub target: Target,
    pub edits: Vec<BlockEdit>,
    #[serde(default)]
    pub remove_blocks: Vec<String>,
    #[serde(default)]
    pub routes: Vec<Route>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CommitRequest {
    pub preview: PreviewRequest,
    pub preview_digest: String,
}

#[derive(Debug, Serialize)]
pub(crate) struct Preview {
    pub preview_digest: String,
    pub document_id: String,
    pub before_revision: Option<u64>,
    pub before: String,
    pub after: String,
    pub sources: Vec<Material>,
    pub covered: usize,
    pub model_called: bool,
}

struct Plan {
    old: Option<Document>,
    draft: DocDraft,
    publication: DocumentPublication,
    sources: Vec<Material>,
    covered: usize,
    changed: bool,
}

fn invalid(code: &'static str) -> learning::Error {
    learning::Error::Knowledge(Error::Publication(code))
}

fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn canonical_fact(text: &str) -> String {
    text.lines()
        .map(|line| line.trim().trim_start_matches("- "))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_owned()
}

fn contains_fact(section: &str, text: &str) -> bool {
    let expected = canonical_fact(text);
    let mut held = String::new();
    for line in section.lines().chain(std::iter::once("- ")) {
        if line.trim_start().starts_with("- ") || line.starts_with('#') {
            if !held.is_empty() && canonical_fact(&held) == expected {
                return true;
            }
            held.clear();
        }
        held.push_str(line);
        held.push('\n');
    }
    false
}

fn material(entry: &Entry, identities: &super::super::identities::Snapshot) -> Material {
    let text = normalize(&entry.value.text);
    let context = normalize(&entry.value.context);
    let mut draft = if entry.value.kind == Kind::Glossary {
        format!("- {}：{}", entry.value.topic, text)
    } else {
        format!("- {text}")
    };
    if !context.is_empty() {
        draft.push_str(&format!("\n  语境：{context}"));
    }
    if entry.value.valid_from.is_some() || entry.value.expires_at.is_some() {
        let timestamp = |value: Option<u64>| {
            value
                .and_then(|value| i64::try_from(value).ok())
                .and_then(|value| chrono::DateTime::from_timestamp(value, 0))
                .map(|value| value.format("%Y-%m-%d %H:%M UTC").to_string())
                .unwrap_or_else(|| "未指定".into())
        };
        draft.push_str(&format!(
            "\n  适用时间：{} → {}",
            timestamp(entry.value.valid_from),
            timestamp(entry.value.expires_at)
        ));
    }
    draft.push('\n');
    Material {
        entry: EntryRef {
            id: entry.id.clone(),
            revision: entry.revision,
        },
        topic: entry.value.topic.clone(),
        predicate: entry.value.predicate.clone(),
        kind: entry.value.kind,
        text,
        context,
        valid_from: entry.value.valid_from,
        valid_until: entry.value.expires_at,
        draft,
        subject_key: subject(entry, identities),
    }
}

fn inputs(
    store: &Store,
    conn: &Connection,
    selected: &[EntryRef],
) -> Result<Vec<Entry>, learning::Error> {
    if selected.is_empty() || selected.len() > MAX_SELECTION {
        return Err(invalid("publication_selection_invalid"));
    }
    let mut ids = BTreeSet::new();
    let mut graph = BTreeSet::new();
    let mut leaves = BTreeSet::new();
    let mut result = Vec::new();
    let at = super::now_secs();
    for reference in selected {
        if !lineage::valid_id(&reference.id)
            || !ids.insert(&reference.id)
            || reference.revision == 0
        {
            return Err(invalid("publication_selection_invalid"));
        }
        let entry = learning::entry_in(conn, &reference.id)?.ok_or(learning::Error::NotFound)?;
        if entry.revision != reference.revision {
            return Err(learning::Error::Conflict(entry.revision));
        }
        if entry.value.audience != Audience::Global
            || !matches!(entry.value.kind, Kind::Knowledge | Kind::Glossary)
            || !lineage::entry_current(store, conn, reference, at)?
        {
            return Err(invalid("publication_source_ineligible"));
        }
        for source in learning::entry_sources_in(store, conn, &entry, at)? {
            if matches!(
                source.audience,
                Audience::Member { .. } | Audience::Conversation { .. }
            ) {
                return Err(invalid("publication_private_source"));
            }
            if matches!(
                source.source,
                Source::Projection {
                    reviewed: false,
                    ..
                }
            ) {
                return Err(invalid("publication_unreviewed_source"));
            }
            graph.insert(source.id.clone());
            if !matches!(
                source.source,
                Source::Projection { .. } | Source::Knowledge { .. }
            ) {
                leaves.insert(source.source_id());
            }
        }
        if graph.len() > 256 || leaves.len() > 128 {
            return Err(invalid("publication_source_capacity"));
        }
        result.push(entry);
    }
    Ok(result)
}

pub(crate) fn prepare(
    store: &Store,
    request: &PrepareRequest,
) -> Result<Prepared, learning::Error> {
    let identities = super::super::identities::Snapshot::read(store).map_err(invalid)?;
    let mut conn = super::open(store)?;
    let tx = conn.transaction()?;
    let state = learning::lifecycle_state_in(&tx)?.ok_or(learning::Error::LifecycleInactive)?;
    let entries = inputs(store, &tx, &request.entries)?;
    let (suggestions, limited) = suggestions(&tx, &entries, &identities)?;
    if !identities.is_current(store) {
        return Err(learning::Error::Revoked);
    }
    Ok(Prepared {
        operation_epoch: state.operation_epoch,
        retirement_epoch: state.retirement_epoch,
        materials: entries
            .iter()
            .map(|entry| material(entry, &identities))
            .collect(),
        suggestions,
        limited,
        model_called: false,
        identity_digest: identities.digest,
    })
}

fn subject(entry: &Entry, identities: &super::super::identities::Snapshot) -> String {
    identities
        .canonical_key(&entry.value.topic)
        .unwrap_or_else(|| format!("topic:{}", normalize(&entry.value.topic).to_lowercase()))
}

fn suggestions(
    conn: &Connection,
    entries: &[Entry],
    identities: &super::super::identities::Snapshot,
) -> Result<(Vec<Suggestion>, bool), learning::Error> {
    let topics = entries
        .iter()
        .flat_map(|entry| {
            std::iter::once(entry.value.topic.as_str())
                .chain(identities.canonical_name(&entry.value.topic))
        })
        .map(|topic| normalize(topic).to_lowercase())
        .collect::<BTreeSet<_>>();
    let mut ranked = Vec::new();
    let mut rules = BTreeMap::<String, Vec<lineage::HeadingLocator>>::new();
    let subjects = entries
        .iter()
        .map(|entry| subject(entry, identities))
        .collect::<BTreeSet<_>>();
    let subjects =
        serde_json::to_string(&subjects).map_err(|_| invalid("publication_route_invalid"))?;
    let mut statement = conn.prepare("SELECT json_extract(body,'$.value.data.document_id'),route.value FROM learning_records,json_each(body,'$.value.data.routes') AS route WHERE kind='document_publication' AND json_extract(route.value,'$.subject_key') IN (SELECT value FROM json_each(?1)) ORDER BY learning_records.id LIMIT 32")?;
    for row in statement.query_map([subjects], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })? {
        let (id, raw) = row?;
        let route: Route =
            serde_json::from_str(&raw).map_err(|_| invalid("publication_route_invalid"))?;
        if entries.iter().any(|entry| {
            route.claim_kind == entry.value.kind
                && route.predicate == entry.value.predicate
                && route.subject_key == subject(entry, identities)
        }) {
            ranked.push(id.clone());
            rules.entry(id).or_default().push(route.heading);
        }
    }
    let fts = super::fts_query(
        &topics
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(" "),
    );
    if !fts.is_empty() {
        let mut statement = conn.prepare(
            "SELECT doc_id FROM chunks_fts WHERE chunks_fts MATCH ?1 ORDER BY rank LIMIT 32",
        )?;
        for id in statement.query_map([fts], |row| row.get::<_, String>(0))? {
            ranked.push(id?);
        }
    }
    let mut statement = conn.prepare(
        "SELECT id,title FROM docs WHERE kind='document' ORDER BY updated_at DESC,id LIMIT 32",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut remaining = Vec::new();
    for row in rows {
        let (id, title) = row?;
        let matching = topics
            .iter()
            .any(|topic| title.to_lowercase().contains(topic));
        remaining.push((!matching, id));
    }
    remaining.sort();
    ranked.extend(remaining.into_iter().map(|(_, id)| id));
    let mut seen = BTreeSet::new();
    ranked.retain(|id| seen.insert(id.clone()));
    let mut limited = ranked.len() > 4;
    let mut result = Vec::new();
    for id in ranked.into_iter().take(4) {
        let Some(document) = documents::read(conn, &id)? else {
            continue;
        };
        let mut section_limited = false;
        let sections = super::comparison::sections(&document.body, &mut section_limited);
        limited |= section_limited;
        let mut occurrences = BTreeMap::<String, usize>::new();
        for section in sections {
            let heading = normalize(section.heading).to_lowercase();
            let occurrence = occurrences.entry(section.heading.to_owned()).or_default();
            let by_rule = rules.get(&id).is_some_and(|routes| {
                routes.iter().any(|route| {
                    normalize(&route.heading).to_lowercase() == heading
                        && route.occurrence == *occurrence
                        && route.section_sha256
                            == lineage::digest(document.body[section.range.clone()].as_bytes())
                })
            });
            let heading_occurrence = *occurrence;
            *occurrence += 1;
            if !by_rule
                && !topics.iter().any(|topic| {
                    heading == *topic
                        || heading
                            .split(['/', '／', '（', '('])
                            .any(|part| part.trim() == topic)
                })
            {
                continue;
            }
            if result.len() == 8 {
                limited = true;
                break;
            }
            result.push(Suggestion {
                document_id: id.clone(),
                document_revision: document.meta.revision,
                body_sha256: lineage::digest(document.body.as_bytes()),
                title: document.meta.title.clone(),
                heading: section.heading.into(),
                occurrence: heading_occurrence,
                section: SectionRef {
                    start: section.range.start,
                    end: section.range.end,
                    sha256: lineage::digest(document.body[section.range].as_bytes()),
                },
                reason: if by_rule {
                    "saved_target"
                } else {
                    "heading_match"
                },
            });
        }
    }
    Ok((result, limited))
}

fn build_plan(
    store: &Store,
    conn: &Connection,
    request: &PreviewRequest,
) -> Result<Plan, learning::Error> {
    let identities = super::super::identities::Snapshot::read(store).map_err(invalid)?;
    if identities.digest != request.identity_digest {
        return Err(learning::Error::Revoked);
    }
    let state = learning::lifecycle_state_in(conn)?.ok_or(learning::Error::LifecycleInactive)?;
    if request.retirement_epoch != state.retirement_epoch
        || request.operation.epoch != state.operation_epoch
    {
        return Err(learning::Error::Revoked);
    }
    if request.edits.len() + request.remove_blocks.len() == 0
        || request.edits.len() + request.remove_blocks.len() > MAX_SELECTION
        || request.routes.len() > 16
    {
        return Err(invalid("publication_edits_invalid"));
    }
    let selected = request
        .edits
        .iter()
        .flat_map(|edit| edit.entries.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let entries = if selected.is_empty() && request.edits.is_empty() {
        Vec::new()
    } else {
        inputs(store, conn, &selected)?
    };
    let entry_map = entries
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect::<BTreeMap<_, _>>();
    let (old, mut draft, id) = match &request.target {
        Target::New {
            title,
            filename,
            scope,
        } => {
            if title.trim().is_empty()
                || title.chars().count() > 80
                || !super::extension_ok(filename)
                || filename.len() > 256
                || filename.contains(['/', '\\'])
                || matches!(scope, Scope::Local { local_ids } if local_ids.is_empty() || local_ids.contains(&0) || local_ids.len() > 256)
                || matches!(
                    scope,
                    Scope::All {
                        all_assistant_groups: false
                    }
                )
            {
                return Err(invalid("publication_target_invalid"));
            }
            let hash = learning::hash_json(&(&state.publication_origin_id, &request.operation));
            let id = format!("k{}", &hash[..16]);
            if documents::read(conn, &id)?.is_some() {
                return Err(invalid("publication_target_exists"));
            }
            (
                None,
                DocDraft {
                    title: title.clone(),
                    filename: filename.clone(),
                    body: String::new(),
                    scope: scope.clone(),
                    kind: DocKind::Document,
                },
                id,
            )
        }
        Target::Existing {
            id,
            revision,
            body_sha256,
        } => {
            let old = documents::read(conn, id)?.ok_or(learning::Error::NotFound)?;
            if old.meta.revision != *revision {
                return Err(learning::Error::Conflict(old.meta.revision));
            }
            if old.meta.kind != DocKind::Document
                || lineage::digest(old.body.as_bytes()) != *body_sha256
            {
                return Err(invalid("publication_target_changed"));
            }
            let draft = DocDraft {
                title: old.meta.title.clone(),
                filename: old.meta.filename.clone(),
                body: old.body.clone(),
                scope: old.meta.scope.clone(),
                kind: DocKind::Document,
            };
            (Some(old), draft, id.clone())
        }
    };
    let previous = old
        .as_ref()
        .map(|doc| lineage::load_for_doc(conn, &doc.meta, &doc.body))
        .transpose()?
        .flatten();
    let coverage = old
        .as_ref()
        .map(|document| {
            lineage::mask(store, conn, &document.meta, &document.body, false).map(|(body, _)| body)
        })
        .transpose()?
        .unwrap_or_default();
    let revision = old.as_ref().map_or(Ok(1), |doc| {
        doc.meta
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("publication_revision_capacity"))
    })?;
    let mut publication = previous.clone().unwrap_or(DocumentPublication {
        document_id: id.clone(),
        document_revision: revision,
        body_sha256: String::new(),
        metadata_revision: 0,
        blocks: Vec::new(),
        routes: Vec::new(),
    });
    publication.document_revision = revision;
    publication.metadata_revision = publication
        .metadata_revision
        .checked_add(1)
        .ok_or_else(|| invalid("publication_revision_capacity"))?;
    let mut edits = Vec::new();
    let mut chars = 0usize;
    let mut bytes = 0usize;
    let mut covered = 0;
    let mut edited_ids = BTreeSet::new();
    let mut subject_groups = BTreeMap::new();
    for (index, edit) in request.edits.iter().enumerate() {
        let text = edit.text.trim();
        chars += text.chars().count();
        bytes += text.len();
        if text.trim().is_empty()
            || chars > MAX_DRAFT_CHARS
            || bytes > MAX_DRAFT_BYTES
            || edit.entries.is_empty()
            || edit.entries.len() > lineage::MAX_ROOTS
            || text
                .lines()
                .next()
                .is_none_or(|line| !line.starts_with("- ") || line.chars().count() > 240)
            || text
                .lines()
                .skip(1)
                .any(|line| line.chars().count() > 160 || line.trim_start().starts_with('#'))
        {
            return Err(invalid("publication_draft_capacity"));
        }
        let mut references = edit.entries.clone();
        references.sort();
        references.dedup();
        if references.len() != edit.entries.len() {
            return Err(invalid("publication_entries_invalid"));
        }
        if old.is_none() {
            let entry = entry_map
                .get(references[0].id.as_str())
                .ok_or_else(|| invalid("publication_entries_invalid"))?;
            let key = subject(entry, &identities);
            if references.iter().any(|reference| {
                entry_map
                    .get(reference.id.as_str())
                    .is_none_or(|entry| subject(entry, &identities) != key)
            }) {
                return Err(invalid("publication_subject_mismatch"));
            }
            let heading = normalize(
                identities
                    .canonical_name(&entry.value.topic)
                    .unwrap_or(&entry.value.topic),
            );
            subject_groups.insert(index, (key, heading));
        }
        let mut valid_from = None;
        let mut valid_until = None;
        for reference in &references {
            let entry = entry_map
                .get(reference.id.as_str())
                .ok_or_else(|| invalid("publication_entries_invalid"))?;
            let source_material = material(entry, &identities);
            for qualifier in source_material.draft.lines().skip(1) {
                if !normalize(text).contains(&normalize(qualifier)) {
                    return Err(invalid("publication_qualifier_required"));
                }
            }
            if let Some(start) = entry.value.valid_from {
                valid_from = Some(valid_from.unwrap_or(0).max(start));
            }
            if let Some(end) = entry.value.expires_at {
                valid_until = Some(valid_until.unwrap_or(u64::MAX).min(end));
            }
        }
        let (start, end, old_block) = if let Some(block_id) = &edit.replace_block {
            let held = publication
                .blocks
                .iter()
                .find(|block| &block.id == block_id)
                .ok_or_else(|| invalid("publication_block_missing"))?;
            if !matches!(held.origin, Origin::Local { .. }) || !edited_ids.insert(block_id.clone())
            {
                return Err(invalid("publication_snapshot_immutable"));
            }
            (held.start, held.end, Some(block_id.clone()))
        } else if let Some(section) = &edit.section {
            let mut limited = false;
            if !super::comparison::sections(&draft.body, &mut limited)
                .iter()
                .any(|held| held.range == (section.start..section.end))
                || draft
                    .body
                    .get(section.start..section.end)
                    .map(|body| lineage::digest(body.as_bytes()))
                    .as_ref()
                    != Some(&section.sha256)
                || publication
                    .blocks
                    .iter()
                    .any(|block| block.start < section.end && section.end < block.end)
            {
                return Err(invalid("publication_section_changed"));
            }
            if contains_fact(&coverage[section.start..section.end], text) {
                covered += 1;
                continue;
            }
            (section.end, section.end, None)
        } else if old.is_none() {
            (0, 0, None)
        } else {
            return Err(invalid("publication_section_required"));
        };
        let prefix = if start > 0 && !draft.body[..start].ends_with('\n') {
            "\n"
        } else {
            ""
        };
        let text = format!("{prefix}{text}\n");
        let block_id = format!(
            "b{}",
            &learning::hash_json(&(&request.operation, index, &references, &text))[..32]
        );
        let text_sha256 = lineage::digest(text.as_bytes());
        let block = Block {
            id: block_id.clone(),
            start,
            end: start + text.len(),
            text_sha256: text_sha256.clone(),
            origin: Origin::Local {
                entries: references,
                root: RootOrigin {
                    publisher: state.publication_origin_id.clone(),
                    publication_reference: format!("{id}__{block_id}"),
                    source_text_sha256: text_sha256,
                },
            },
            public_reviewed: true,
            valid_from,
            valid_until,
        };
        edits.push((start, end, index, text, old_block, Some(block)));
    }
    for (index, block_id) in request.remove_blocks.iter().enumerate() {
        let held = publication
            .blocks
            .iter()
            .find(|block| &block.id == block_id)
            .ok_or_else(|| invalid("publication_block_missing"))?;
        if !edited_ids.insert(block_id.clone()) {
            return Err(invalid("publication_overlapping_edits"));
        }
        edits.push((
            held.start,
            held.end,
            request.edits.len() + index,
            String::new(),
            Some(block_id.clone()),
            None,
        ));
    }
    if old.is_none() {
        edits.sort_by(|left, right| {
            subject_groups[&left.2]
                .0
                .cmp(&subject_groups[&right.2].0)
                .then_with(|| left.2.cmp(&right.2))
        });
    } else {
        edits.sort_by_key(|(start, end, index, ..)| (*start, *end, *index));
    }
    let changed = !edits.is_empty() || !request.routes.is_empty();
    if edits.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return Err(invalid("publication_overlapping_edits"));
    }
    let original = draft.body.clone();
    let mut body = String::with_capacity(original.len() + bytes);
    let mut offset = 0;
    let mut current_subject = None;
    for (start, end, index, text, _, block) in &mut edits {
        body.push_str(
            original
                .get(offset..*start)
                .ok_or_else(|| invalid("publication_span_invalid"))?,
        );
        if let Some((key, heading)) = subject_groups.get(index) {
            if current_subject != Some(key) {
                let heading = format!("### {heading}\n");
                chars += heading.chars().count();
                bytes += heading.len();
                if chars > MAX_DRAFT_CHARS || bytes > MAX_DRAFT_BYTES {
                    return Err(invalid("publication_draft_capacity"));
                }
                body.push_str(&heading);
                current_subject = Some(key);
            }
        }
        if let Some(block) = block {
            block.start = body.len();
        }
        body.push_str(text);
        if let Some(block) = block {
            block.end = body.len();
        }
        offset = *end;
    }
    body.push_str(
        original
            .get(offset..)
            .ok_or_else(|| invalid("publication_span_invalid"))?,
    );
    if body.len() > super::MAX_DOC_BYTES || body.trim().is_empty() {
        return Err(invalid("publication_document_capacity"));
    }
    publication
        .blocks
        .retain(|block| !edited_ids.contains(&block.id));
    for block in &mut publication.blocks {
        let mut displacement = 0isize;
        for (start, end, _, text, _, _) in &edits {
            if *start < block.end && *end > block.start {
                return Err(invalid("publication_bound_edit"));
            }
            if *end <= block.start {
                displacement += text.len() as isize - (*end - *start) as isize;
            }
        }
        block.start = block
            .start
            .checked_add_signed(displacement)
            .ok_or_else(|| invalid("publication_span_invalid"))?;
        block.end = block
            .end
            .checked_add_signed(displacement)
            .ok_or_else(|| invalid("publication_span_invalid"))?;
    }
    publication
        .blocks
        .extend(edits.into_iter().filter_map(|(_, _, _, _, _, block)| block));
    publication.blocks.sort_by_key(|block| block.start);
    for route in &request.routes {
        if !entries.iter().any(|entry| {
            route.subject_key == subject(entry, &identities)
                && route.claim_kind == entry.value.kind
                && route.predicate == entry.value.predicate
        }) {
            return Err(invalid("publication_route_subject"));
        }
        let mut limited = false;
        let original_section = super::comparison::sections(&original, &mut limited)
            .into_iter()
            .filter(|section| section.heading == route.heading.heading)
            .nth(route.heading.occurrence)
            .ok_or_else(|| invalid("publication_route_heading"))?;
        if lineage::digest(original[original_section.range].as_bytes())
            != route.heading.section_sha256
        {
            return Err(invalid("publication_route_heading"));
        }
        publication.routes.retain(|held| {
            !(held.subject_key == route.subject_key
                && held.claim_kind == route.claim_kind
                && held.predicate == route.predicate)
        });
        publication.routes.push(route.clone());
    }
    let mut limited = false;
    let final_sections = super::comparison::sections(&body, &mut limited);
    publication.routes.retain_mut(|route| {
        let Some(section) = final_sections
            .iter()
            .filter(|section| section.heading == route.heading.heading)
            .nth(route.heading.occurrence)
        else {
            return false;
        };
        route.heading.section_sha256 = lineage::digest(body[section.range.clone()].as_bytes());
        true
    });
    draft.body = body;
    publication.body_sha256 = lineage::digest(draft.body.as_bytes());
    publication.validate_body(&draft.body)?;
    if !identities.is_current(store) {
        return Err(learning::Error::Revoked);
    }
    Ok(Plan {
        old,
        draft,
        publication,
        sources: entries
            .iter()
            .map(|entry| material(entry, &identities))
            .collect(),
        covered,
        changed,
    })
}

fn preview_digest(request: &PreviewRequest, plan: &Plan) -> String {
    learning::hash_json(&(request, &plan.publication.body_sha256, &plan.publication))
}

pub(crate) fn preview(store: &Store, request: &PreviewRequest) -> Result<Preview, learning::Error> {
    let mut conn = super::open(store)?;
    let tx = conn.transaction()?;
    let plan = build_plan(store, &tx, request)?;
    Ok(Preview {
        preview_digest: preview_digest(request, &plan),
        document_id: plan.publication.document_id,
        before_revision: plan.old.as_ref().map(|doc| doc.meta.revision),
        before: plan.old.map_or_else(String::new, |doc| doc.body),
        after: plan.draft.body,
        sources: plan.sources,
        covered: plan.covered,
        model_called: false,
    })
}

pub(crate) fn commit(
    store: &Store,
    request: &CommitRequest,
    current: &dyn Fn() -> bool,
) -> Result<OperationReceipt, learning::Error> {
    learning::ensure_operation_capacity(store, &request.preview.operation, current)?;
    super::replication::edit_with_guarded(store, current, |tx| {
        if let Some(receipt) = learning::operation_begin_in(
            tx,
            &request.preview.operation,
            "knowledge_publication",
            request,
        )? {
            return Ok(receipt);
        }
        let plan = build_plan(store, tx, &request.preview)?;
        if preview_digest(&request.preview, &plan) != request.preview_digest {
            return Err(invalid("publication_preview_changed"));
        }
        let provenance = plan
            .old
            .as_ref()
            .map(|doc| PackMeta {
                source_pack: doc.meta.source_pack.clone(),
                source_path: doc.meta.source_path.clone(),
                pack_version: doc.meta.pack_version.clone(),
            })
            .unwrap_or_default();
        let meta = if !plan.changed {
            plan.old
                .as_ref()
                .ok_or(learning::Error::NotFound)?
                .meta
                .clone()
        } else {
            documents::write_published(
                tx,
                &plan.publication.document_id,
                plan.old.as_ref(),
                &plan.draft,
                &provenance,
                Some(&plan.publication),
            )?
        };
        learning::operation_finish_in(
            tx,
            &request.preview.operation,
            "knowledge_publication",
            request,
            OperationResult::Publication {
                document_id: meta.id,
                revision: meta.revision,
                body_sha256: plan.publication.body_sha256,
                block_ids: plan
                    .publication
                    .blocks
                    .into_iter()
                    .map(|block| block.id)
                    .collect(),
            },
        )
    })
}

#[cfg(test)]
pub(crate) mod tests;
