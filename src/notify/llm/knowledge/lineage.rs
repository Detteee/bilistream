use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::{Arc, Mutex};

use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::publication;
use super::{DocKind, DocMeta, Error, Store};
use crate::notify::assistant_error::Error as DomainError;
use crate::notify::assistant_operations as operations;
use crate::notify::llm::learned::{self, Kind, State};
use crate::notify::scope::Audience;

pub(crate) const MAX_BLOCKS: usize = 128;
pub(crate) const MAX_ROOTS: usize = 8;
pub(crate) const MAX_METADATA_BYTES: usize = 64 * 1024;
pub(crate) const MAX_PUBLICATIONS: usize = 1024;
pub(crate) const MAX_TOTAL_BLOCKS: usize = 8192;
pub(crate) const MAX_TOTAL_METADATA_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EntryRef {
    pub id: String,
    pub revision: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RootOrigin {
    pub publisher: String,
    pub publication_reference: String,
    pub source_text_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Origin {
    Local {
        entries: Vec<EntryRef>,
        root: RootOrigin,
    },
    PublishedSnapshot {
        roots: Vec<RootOrigin>,
    },
}

impl Origin {
    pub(crate) fn roots(&self) -> &[RootOrigin] {
        match self {
            Self::Local { root, .. } => std::slice::from_ref(root),
            Self::PublishedSnapshot { roots } => roots,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Block {
    pub id: String,
    pub start: usize,
    pub end: usize,
    pub text_sha256: String,
    pub origin: Origin,
    pub public_reviewed: bool,
    pub valid_from: Option<u64>,
    pub valid_until: Option<u64>,
}

impl Block {
    pub(crate) fn range(&self) -> Range<usize> {
        self.start..self.end
    }

    fn in_time(&self, at: u64) -> bool {
        self.public_reviewed
            && self.valid_from.is_none_or(|start| start <= at)
            && self.valid_until.is_none_or(|end| end > at)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HeadingLocator {
    pub heading: String,
    pub occurrence: usize,
    pub section_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Route {
    pub subject_key: String,
    pub claim_kind: Kind,
    pub predicate: String,
    pub heading: HeadingLocator,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentPublication {
    pub document_id: String,
    pub document_revision: u64,
    pub body_sha256: String,
    pub metadata_revision: u64,
    pub blocks: Vec<Block>,
    pub routes: Vec<Route>,
}

pub(crate) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn record_id(document_id: &str) -> String {
    format!("lp_{}", operations::hash_json(document_id))
}

pub(crate) fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn hex(value: &str, length: usize) -> bool {
    value.len() == length
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl RootOrigin {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if !hex(&self.publisher, 32)
            || !valid_id(&self.publication_reference)
            || !hex(&self.source_text_sha256, 64)
        {
            return Err(Error::Publication("publication_origin_invalid"));
        }
        Ok(())
    }
}

impl DocumentPublication {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if !valid_id(&self.document_id)
            || self.document_revision == 0
            || self.document_revision > i64::MAX as u64
            || self.metadata_revision == 0
            || self.metadata_revision > i64::MAX as u64
            || !hex(&self.body_sha256, 64)
            || self.blocks.len() > MAX_BLOCKS
            || self.routes.len() > 16
        {
            return Err(Error::Publication("publication_metadata_invalid"));
        }
        let mut previous_end = 0;
        let mut block_ids = BTreeSet::new();
        for block in &self.blocks {
            if !valid_id(&block.id)
                || !block_ids.insert(&block.id)
                || block.start < previous_end
                || block.start >= block.end
                || block.end > super::MAX_DOC_BYTES
                || !hex(&block.text_sha256, 64)
                || !block.public_reviewed
                || matches!((block.valid_from, block.valid_until), (Some(start), Some(end)) if start >= end)
            {
                return Err(Error::Publication("publication_block_invalid"));
            }
            if let Origin::Local { entries, root } = &block.origin {
                if entries.is_empty()
                    || entries.len() > MAX_ROOTS
                    || entries
                        .iter()
                        .any(|entry| !valid_id(&entry.id) || entry.revision == 0)
                    || entries.windows(2).any(|pair| pair[0] >= pair[1])
                    || root.source_text_sha256 != block.text_sha256
                    || root.publication_reference != format!("{}__{}", self.document_id, block.id)
                {
                    return Err(Error::Publication("publication_entries_invalid"));
                }
            }
            let roots = block.origin.roots();
            if roots.is_empty()
                || roots.len() > MAX_ROOTS
                || roots.windows(2).any(|pair| pair[0] >= pair[1])
                || roots
                    .iter()
                    .any(|root| root.source_text_sha256 != block.text_sha256)
            {
                return Err(Error::Publication("publication_origins_invalid"));
            }
            for root in roots {
                root.validate()?;
            }
            previous_end = block.end;
        }
        for route in &self.routes {
            if route.subject_key.is_empty()
                || route.subject_key.len() > 256
                || route.predicate.is_empty()
                || route.predicate.chars().count() > 80
                || !matches!(route.claim_kind, Kind::Fact | Kind::Term)
                || route.heading.heading.is_empty()
                || route.heading.heading.chars().count() > 160
                || route.heading.occurrence > 1024
                || !hex(&route.heading.section_sha256, 64)
            {
                return Err(Error::Publication("publication_route_invalid"));
            }
        }
        if serde_json::to_vec(self)
            .map_err(|_| Error::Publication("publication_metadata_invalid"))?
            .len()
            > MAX_METADATA_BYTES
        {
            return Err(Error::Publication("publication_metadata_capacity"));
        }
        Ok(())
    }

    pub(crate) fn validate_body(&self, body: &str) -> Result<(), Error> {
        self.validate()?;
        if body.len() > super::MAX_DOC_BYTES || digest(body.as_bytes()) != self.body_sha256 {
            return Err(Error::Publication("publication_body_mismatch"));
        }
        for block in &self.blocks {
            let text = body
                .get(block.range())
                .ok_or(Error::Publication("publication_span_invalid"))?;
            if digest(text.as_bytes()) != block.text_sha256 {
                return Err(Error::Publication("publication_block_mismatch"));
            }
        }
        Ok(())
    }

    pub(crate) fn rebind(&self, previous: &str, body: &str, revision: u64) -> Result<Self, Error> {
        self.validate_body(previous)?;
        let prefix = previous
            .bytes()
            .zip(body.bytes())
            .take_while(|(left, right)| left == right)
            .count();
        let mut start = prefix;
        while !previous.is_char_boundary(start) || !body.is_char_boundary(start) {
            start -= 1;
        }
        let suffix = previous[start..]
            .bytes()
            .rev()
            .zip(body[start..].bytes().rev())
            .take_while(|(left, right)| left == right)
            .count();
        let mut old_end = previous.len() - suffix;
        let mut new_end = body.len() - suffix;
        while !previous.is_char_boundary(old_end) || !body.is_char_boundary(new_end) {
            old_end += 1;
            new_end += 1;
        }
        let mut updated = self.clone();
        if previous != body {
            for block in &mut updated.blocks {
                let touches = if start == old_end {
                    block.start < start && start < block.end
                } else {
                    start < block.end && old_end > block.start
                };
                if touches {
                    return Err(Error::Publication("publication_bound_edit"));
                }
                if block.start >= old_end {
                    block.start = block
                        .start
                        .checked_sub(old_end)
                        .and_then(|offset| offset.checked_add(new_end))
                        .ok_or(Error::Publication("publication_span_invalid"))?;
                    block.end = block
                        .end
                        .checked_sub(old_end)
                        .and_then(|offset| offset.checked_add(new_end))
                        .ok_or(Error::Publication("publication_span_invalid"))?;
                }
            }
        }
        updated.document_revision = revision;
        updated.metadata_revision = updated
            .metadata_revision
            .checked_add(1)
            .ok_or(Error::Publication("publication_revision_capacity"))?;
        updated.body_sha256 = digest(body.as_bytes());
        updated.validate_body(body)?;
        Ok(updated)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DocumentUse {
    pub document_id: String,
    pub document_revision: u64,
    pub block_id: Option<String>,
    pub text_sha256: String,
}

impl DocumentUse {
    pub(crate) fn authored(meta: &DocMeta) -> Self {
        Self {
            document_id: meta.id.clone(),
            document_revision: meta.revision,
            block_id: None,
            text_sha256: String::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct UseTracker {
    reference_units: Arc<Mutex<Vec<super::reference_usage::Unit>>>,
    documents: Arc<Mutex<Vec<DocumentUse>>>,
    learned: Arc<
        Mutex<
            Vec<(
                crate::notify::scope::Audience,
                super::super::learned::ItemUse,
            )>,
        >,
    >,
    comparison: Arc<
        Mutex<
            Vec<(
                crate::notify::scope::Audience,
                super::super::learned::ComparisonUse,
            )>,
        >,
    >,
}

impl UseTracker {
    pub(crate) fn adopt_reference_units(&self, units: &[super::reference_usage::Unit]) {
        let mut held = self
            .reference_units
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for unit in units {
            if !held.contains(unit) {
                held.push(unit.clone());
            }
        }
    }

    pub(crate) fn reference_units(&self) -> Vec<super::reference_usage::Unit> {
        self.reference_units
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    pub(crate) fn adopt(&self, uses: &[DocumentUse]) {
        let mut held = self
            .documents
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for selected in uses {
            if !held.contains(selected) {
                held.push(selected.clone());
            }
        }
    }

    pub(crate) fn current(&self, store: &Store) -> bool {
        let held = self
            .documents
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let learned = self
            .learned
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let comparison = self
            .comparison
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        if held.is_empty() && learned.is_empty() && comparison.is_empty() {
            return true;
        }
        let Ok(database) = super::read(store) else {
            return false;
        };
        let Ok(conn) = database.unchecked_transaction() else {
            return false;
        };
        let at = super::now_secs();
        uses_current_in(store, &conn, &held, at)
            && learned.iter().all(|(audience, reference)| {
                super::super::learned::references_current_in(
                    store,
                    &conn,
                    std::slice::from_ref(reference),
                    audience,
                    at,
                )
            })
            && comparison.iter().all(|(audience, reference)| {
                super::super::learned::comparison_references_current_in(
                    store,
                    &conn,
                    std::slice::from_ref(reference),
                    audience,
                    at,
                )
            })
    }

    pub(crate) fn adopt_learned(
        &self,
        uses: &[(
            crate::notify::scope::Audience,
            super::super::learned::ItemUse,
        )],
    ) {
        let mut held = self
            .learned
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        for selected in uses {
            if !held.contains(selected) {
                held.push(selected.clone());
            }
        }
    }

    pub(crate) fn adopt_comparison(
        &self,
        audience: &crate::notify::scope::Audience,
        reference: &super::super::learned::ComparisonUse,
    ) {
        let mut held = self
            .comparison
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let selected = (audience.clone(), reference.clone());
        if !held.contains(&selected) {
            held.push(selected);
        }
    }
}

pub(super) fn chunk_use(
    store: &Store,
    conn: &Connection,
    meta: &DocMeta,
    block_id: Option<&str>,
) -> Result<Option<Vec<DocumentUse>>, Error> {
    if block_id.is_none() && meta.publication.is_none() {
        return if publication::get_in(conn, &meta.id)
            .map_err(domain_error)?
            .is_none()
        {
            Ok(Some(vec![DocumentUse::authored(meta)]))
        } else {
            Err(Error::Publication("publication_binding_missing"))
        };
    }
    let document = super::documents::read(conn, &meta.id)?.ok_or(Error::NotFound)?;
    let publication = load_for_doc(conn, &document.meta, &document.body)?
        .ok_or(Error::Publication("publication_binding_missing"))?;
    let Some(block_id) = block_id else {
        return Ok(Some(vec![DocumentUse::authored(&document.meta)]));
    };
    let block = publication
        .blocks
        .iter()
        .find(|block| block.id == block_id)
        .ok_or(Error::Publication("publication_block_missing"))?;
    if !block_current(store, conn, block, super::now_secs())? {
        return Ok(None);
    }
    Ok(Some(vec![DocumentUse {
        document_id: meta.id.clone(),
        document_revision: document.meta.revision,
        block_id: Some(block.id.clone()),
        text_sha256: block.text_sha256.clone(),
    }]))
}

pub(super) fn has_body_text(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .any(|line| !line.is_empty() && !line.starts_with('#'))
}

pub(crate) fn load_for_doc(
    conn: &Connection,
    meta: &DocMeta,
    body: &str,
) -> Result<Option<DocumentPublication>, Error> {
    let publication = publication::get_in(conn, &meta.id).map_err(domain_error)?;
    match (&meta.publication, publication) {
        (None, None) => Ok(None),
        (Some(reference), Some(publication))
            if reference == &record_id(&meta.id)
                && publication.document_id == meta.id
                && publication.document_revision == meta.revision =>
        {
            publication.validate_body(body)?;
            Ok(Some(publication))
        }
        _ => Err(Error::Publication("publication_binding_missing")),
    }
}

#[cfg(test)]
pub(crate) fn validate_corpus(conn: &Connection) -> Result<(), Error> {
    let publications = publication::list_in(conn).map_err(domain_error)?;
    if publications.len() > MAX_PUBLICATIONS
        || publications
            .iter()
            .map(|publication| publication.blocks.len())
            .sum::<usize>()
            > MAX_TOTAL_BLOCKS
        || publications
            .iter()
            .map(|publication| {
                serde_json::to_vec(publication).map_or(usize::MAX, |bytes| bytes.len())
            })
            .try_fold(0usize, |total, bytes| total.checked_add(bytes))
            .is_none_or(|total| total > MAX_TOTAL_METADATA_BYTES)
    {
        return Err(Error::Publication("publication_corpus_capacity"));
    }
    let publisher = if publications.is_empty() {
        None
    } else {
        Some(publication::origin_in(conn).map_err(domain_error)?)
    };
    for publication in &publications {
        let doc = super::documents::read(conn, &publication.document_id)?
            .ok_or(Error::Publication("publication_document_missing"))?;
        if doc.meta.kind != DocKind::Document || load_for_doc(conn, &doc.meta, &doc.body)?.as_ref() != Some(publication)
            || publication.blocks.iter().any(|block| matches!(&block.origin, Origin::Local { root, .. } if Some(&root.publisher) != publisher.as_ref())) {
            return Err(Error::Publication("publication_binding_invalid"));
        }
    }
    let referenced: usize = conn
        .query_row(
            "SELECT count(*) FROM docs WHERE publication_ref IS NOT NULL AND publication_ref != ''",
            [],
            |row| row.get(0),
        )
        .map_err(Error::Db)?;
    if referenced != publications.len() {
        return Err(Error::Publication("publication_binding_missing"));
    }
    Ok(())
}

pub(crate) fn document_view(store: &Store, id: &str) -> Result<Option<serde_json::Value>, Error> {
    let identities = super::super::identities::Snapshot::read(store).map_err(Error::Publication)?;
    let mut conn = super::read(store)?;
    let tx = conn.transaction().map_err(Error::Db)?;
    let document = super::documents::read(&tx, id)?.ok_or(Error::NotFound)?;
    let Some(publication) = load_for_doc(&tx, &document.meta, &document.body)? else {
        return Ok(None);
    };
    let at = super::now_secs();
    operations::state_in(&tx)
        .map_err(domain_error)?
        .ok_or(Error::Publication("publication_inactive"))?;
    let blocks = publication
        .blocks
        .iter()
        .map(|block| {
            let mut view = serde_json::to_value(block)
                .map_err(|_| Error::Publication("publication_metadata_invalid"))?;
            view["usable"] = serde_json::json!(block_current(store, &tx, block, at)?);
            if roots_denied(&tx, block.origin.roots())? {
                view["unavailable_reason"] = serde_json::json!("learning_reset");
            }
            Ok(view)
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Some(
        serde_json::json!({"metadata_revision":publication.metadata_revision,"body_sha256":publication.body_sha256,"blocks":blocks,"routes":publication.routes,"operation_epoch":crate::notify::assistant_operations::epoch_in(&tx).map_err(domain_error)?,"identity_digest":identities.digest}),
    ))
}

pub(crate) fn domain_error(error: DomainError) -> Error {
    match error {
        DomainError::Knowledge(error) => error,
        DomainError::Conflict(revision) => Error::Conflict(revision),
        DomainError::NotFound => Error::NotFound,
        DomainError::Revoked => Error::Revoked,
        _ => Error::Publication("publication_source_unavailable"),
    }
}

pub(crate) fn entry_current(
    store: &Store,
    conn: &Connection,
    reference: &EntryRef,
    at: u64,
) -> Result<bool, Error> {
    let Some(entry) = learned::item_in(conn, &reference.id).map_err(domain_error)? else {
        return Ok(false);
    };
    Ok(entry.revision == reference.revision
        && !entry.is_chat_fact()
        && learned::source_record::reference(&entry.content).is_none()
        && entry.audience == Audience::Global
        && matches!(entry.content.kind(), Kind::Fact | Kind::Term)
        && entry.state == State::Enabled
        && entry.expires_at.is_none_or(|end| end > at)
        && learned::sources_current_in(store, conn, &entry, false))
}

pub(crate) fn block_current(
    store: &Store,
    conn: &Connection,
    block: &Block,
    at: u64,
) -> Result<bool, Error> {
    if !block.in_time(at) || roots_denied(conn, block.origin.roots())? {
        return Ok(false);
    }
    match &block.origin {
        Origin::Local { entries, .. } => {
            for reference in entries {
                if !entry_current(store, conn, reference, at)? {
                    return Ok(false);
                }
            }
        }
        Origin::PublishedSnapshot { roots } => {
            let publisher = publication::origin_in(conn).map_err(domain_error)?;
            for root in roots.iter().filter(|root| root.publisher == publisher) {
                let Some((document_id, block_id)) = root.publication_reference.split_once("__")
                else {
                    return Ok(false);
                };
                let Some(publication) =
                    publication::get_in(conn, document_id).map_err(domain_error)?
                else {
                    return Ok(false);
                };
                let Some(document) = super::documents::read(conn, document_id)? else {
                    return Ok(false);
                };
                if load_for_doc(conn, &document.meta, &document.body)?.as_ref()
                    != Some(&publication)
                {
                    return Ok(false);
                }
                let source = publication.blocks.iter().find(|held| {
                    held.id == block_id
                        && matches!(&held.origin, Origin::Local { root: original, .. } if original == root)
                        && held.text_sha256 == root.source_text_sha256
                });
                let Some(source) = source else {
                    return Ok(false);
                };
                if !block_current(store, conn, source, at)? {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}

fn roots_denied(conn: &Connection, roots: &[RootOrigin]) -> Result<bool, Error> {
    for root in roots {
        if publication::root_denied_in(conn, root).map_err(domain_error)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn uses_current(store: &Store, uses: &[DocumentUse]) -> bool {
    if uses.is_empty() {
        return true;
    }
    let Ok(conn) = super::read(store) else {
        return false;
    };
    let Ok(tx) = conn.unchecked_transaction() else {
        return false;
    };
    uses_current_in(store, &tx, uses, super::now_secs())
}

fn uses_current_in(store: &Store, conn: &Connection, uses: &[DocumentUse], at: u64) -> bool {
    for selected in uses {
        if selected.block_id.is_none() {
            if !conn
                .query_row(
                    "SELECT revision FROM docs WHERE id=?1",
                    [&selected.document_id],
                    |row| row.get::<_, u64>(0),
                )
                .is_ok_and(|revision| revision == selected.document_revision)
            {
                return false;
            }
            continue;
        }
        let Ok(Some(doc)) = super::documents::read(conn, &selected.document_id) else {
            return false;
        };
        if doc.meta.revision != selected.document_revision {
            return false;
        }
        let Ok(Some(publication)) = load_for_doc(conn, &doc.meta, &doc.body) else {
            return false;
        };
        let Some(block) = publication.blocks.iter().find(|block| {
            Some(&block.id) == selected.block_id.as_ref()
                && block.text_sha256 == selected.text_sha256
        }) else {
            return false;
        };
        if !block_current(store, conn, block, at).unwrap_or(false) {
            return false;
        }
    }
    true
}

pub(crate) fn mask(
    store: &Store,
    conn: &Connection,
    meta: &DocMeta,
    body: &str,
    comparison: bool,
) -> Result<(String, Vec<DocumentUse>), Error> {
    let Some(publication) = load_for_doc(conn, meta, body)? else {
        return Ok((body.to_owned(), Vec::new()));
    };
    if meta.kind != DocKind::Document {
        return Err(Error::Publication("publication_kind_invalid"));
    }
    let mut bytes = body.as_bytes().to_vec();
    let mut uses = Vec::new();
    for block in &publication.blocks {
        if !comparison && block_current(store, conn, block, super::now_secs())? {
            uses.push(DocumentUse {
                document_id: meta.id.clone(),
                document_revision: meta.revision,
                block_id: Some(block.id.clone()),
                text_sha256: block.text_sha256.clone(),
            });
        } else {
            for byte in &mut bytes[block.range()] {
                if !matches!(*byte, b'\n' | b'\r') {
                    *byte = b' ';
                }
            }
        }
    }
    Ok((
        String::from_utf8(bytes).map_err(|_| Error::Publication("publication_span_invalid"))?,
        uses,
    ))
}

#[cfg(test)]
mod tests;
