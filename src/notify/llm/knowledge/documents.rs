//! Complete-text document editing and indexes committed in one transaction.
use std::collections::BTreeMap;

use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};

use super::{
    extension_ok, lineage, new_id, now_secs, replication, DocMeta, Error, PackMeta, Scope, Store,
    MAX_DOC_BYTES,
};
use crate::notify::llm::meme;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocKind {
    #[default]
    Document,
    Glossary,
    Learning,
}

impl DocKind {
    pub(super) fn from_db(raw: &str) -> Self {
        match raw {
            "glossary" => Self::Glossary,
            "learning" => Self::Learning,
            _ => Self::Document,
        }
    }
    fn as_str(self) -> &'static str {
        match self {
            Self::Document => "document",
            Self::Glossary => "glossary",
            Self::Learning => "learning",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DocDraft {
    pub title: String,
    pub filename: String,
    pub body: String,
    pub scope: Scope,
    pub kind: DocKind,
}

#[derive(Debug, Clone)]
pub struct Document {
    pub meta: DocMeta,
    pub body: String,
}

pub(super) fn initialize(store: &Store, conn: &mut Connection) -> Result<(), Error> {
    let columns: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(docs)").map_err(Error::Db)?;
        let rows = stmt.query_map([], |row| row.get(1)).map_err(Error::Db)?;
        rows.collect::<Result<_, _>>().map_err(Error::Db)?
    };
    if ["kind", "revision", "updated_at", "publication_ref"]
        .iter()
        .any(|name| !columns.iter().any(|held| held == name))
    {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(Error::Db)?;
        let present: Vec<String> = {
            let mut stmt = tx.prepare("PRAGMA table_info(docs)").map_err(Error::Db)?;
            let rows = stmt.query_map([], |row| row.get(1)).map_err(Error::Db)?;
            rows.collect::<Result<_, _>>().map_err(Error::Db)?
        };
        for (name, declaration) in [
            ("kind", "TEXT NOT NULL DEFAULT 'document'"),
            ("revision", "INTEGER NOT NULL DEFAULT 1"),
            ("updated_at", "INTEGER NOT NULL DEFAULT 0"),
            ("publication_ref", "TEXT"),
        ] {
            if !present.iter().any(|held| held == name) {
                tx.execute_batch(&format!("ALTER TABLE docs ADD COLUMN {name} {declaration}"))
                    .map_err(Error::Db)?;
            }
        }
        tx.commit().map_err(Error::Db)?;
    }
    let has_block: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('chunks') WHERE name='block_id')",
            [],
            |row| row.get(0),
        )
        .map_err(Error::Db)?;
    if !has_block {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(Error::Db)?;
        let present: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('chunks') WHERE name='block_id')",
                [],
                |row| row.get(0),
            )
            .map_err(Error::Db)?;
        if !present {
            tx.execute_batch("ALTER TABLE chunks ADD COLUMN block_id TEXT")
                .map_err(Error::Db)?;
        }
        tx.commit().map_err(Error::Db)?;
    }
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS knowledge_meta (name TEXT PRIMARY KEY, value TEXT NOT NULL);
         CREATE TABLE IF NOT EXISTS glossary_entries (
           id TEXT PRIMARY KEY, doc_id TEXT NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
           source_line INTEGER NOT NULL, term TEXT NOT NULL, term_norm TEXT NOT NULL,
           meaning TEXT NOT NULL, how_to_reply TEXT NOT NULL DEFAULT '', enabled INTEGER NOT NULL DEFAULT 1,
           hit_count INTEGER NOT NULL DEFAULT 0, last_hit_at INTEGER NOT NULL DEFAULT 0
         );
         CREATE INDEX IF NOT EXISTS glossary_term_norm ON glossary_entries(term_norm);"
    ).map_err(Error::Db)?;
    replication::initialize_schema(conn)?;
    migrate_glossary(store, conn)
}

fn validate(draft: &DocDraft) -> Result<Vec<meme::ParsedEntry>, Error> {
    if draft.kind == DocKind::Learning {
        return Err(Error::BadScope);
    }
    if !extension_ok(&draft.filename) {
        return Err(Error::BadExt);
    }
    if draft.body.len() > MAX_DOC_BYTES {
        return Err(Error::TooLarge);
    }
    if draft.body.trim().is_empty() {
        return Err(Error::Empty);
    }
    if draft.kind == DocKind::Glossary {
        meme::parse_document(&draft.body).map_err(Error::Glossary)
    } else {
        Ok(Vec::new())
    }
}

pub(crate) fn read(conn: &Connection, id: &str) -> Result<Option<Document>, Error> {
    conn.query_row(
        "SELECT id,title,filename,created_at,bytes,chunk_count,scope_json,source_pack,source_path,pack_version,kind,revision,updated_at,body,publication_ref FROM docs WHERE id=?1",
        params![id], |row| {
            let scope = serde_json::from_str(&row.get::<_, String>(6)?).unwrap_or_else(|_| Scope::local_ids(Vec::new()));
            Ok(Document { meta: DocMeta {
                id: row.get(0)?, title: row.get(1)?, filename: row.get(2)?,
                created_at: row.get::<_, i64>(3)?.max(0) as u64,
                bytes: row.get::<_, i64>(4)?.max(0) as u64,
                chunk_count: row.get::<_, i64>(5)?.max(0) as u32,
                scope, source_pack: row.get(7)?, source_path: row.get(8)?, pack_version: row.get(9)?,
                kind: DocKind::from_db(&row.get::<_, String>(10)?),
                revision: row.get::<_, i64>(11)?.max(1) as u64,
                updated_at: row.get::<_, i64>(12)?.max(0) as u64,
                publication: row.get::<_, Option<String>>(14)?.filter(|value| !value.is_empty()),
            }, body: row.get(13)? })
        }
    ).optional().map_err(Error::Db)
}

pub fn get_document(store: &Store, id: &str) -> Result<Document, Error> {
    read(&super::open(store)?, id)?.ok_or(Error::NotFound)
}

#[cfg(test)]
pub fn create_document(store: &Store, draft: DocDraft) -> Result<DocMeta, Error> {
    create_document_guarded(store, draft, &|| true)
}

pub(crate) fn create_document_guarded(store: &Store, draft: DocDraft, current: &dyn Fn() -> bool) -> Result<DocMeta, Error> {
    validate(&draft)?;
    replication::edit_with_guarded(store, current, |tx| {
        write(tx, &new_id(), None, &draft, &PackMeta::default())
    })
}

#[cfg(test)]
pub fn save_document(
    store: &Store,
    id: &str,
    expected_revision: u64,
    draft: DocDraft,
) -> Result<DocMeta, Error> {
    save_document_guarded(store, id, expected_revision, draft, &|| true)
}

pub(crate) fn save_document_guarded(
    store: &Store,
    id: &str,
    expected_revision: u64,
    draft: DocDraft,
    current: &dyn Fn() -> bool,
) -> Result<DocMeta, Error> {
    validate(&draft)?;
    replication::edit_with_guarded(store, current, |tx| {
        let old = read(tx, id)?.ok_or(Error::NotFound)?;
        if old.meta.revision != expected_revision {
            return Err(Error::Conflict(old.meta.revision));
        }
        let provenance = PackMeta {
            source_pack: old.meta.source_pack.clone(),
            source_path: old.meta.source_path.clone(),
            pack_version: old.meta.pack_version.clone(),
        };
        write(tx, id, Some(&old), &draft, &provenance)
    })
}

#[cfg(test)]
pub(super) fn upload(
    store: &Store,
    filename: &str,
    title: &str,
    body: &[u8],
    scope: Scope,
    provenance: PackMeta,
) -> Result<DocMeta, Error> {
    upload_guarded(store, filename, title, body, scope, provenance, &|| true)
}

pub(super) fn upload_guarded(
    store: &Store,
    filename: &str,
    title: &str,
    body: &[u8],
    scope: Scope,
    provenance: PackMeta,
    current: &dyn Fn() -> bool,
) -> Result<DocMeta, Error> {
    if body.len() > MAX_DOC_BYTES {
        return Err(Error::TooLarge);
    }
    let body = std::str::from_utf8(body)
        .map_err(|_| Error::NotUtf8)?
        .trim()
        .to_string();
    let draft = DocDraft {
        title: title.into(),
        filename: filename.trim().into(),
        body,
        scope,
        kind: DocKind::Document,
    };
    validate(&draft)?;
    replication::edit_with_guarded(store, current, |tx| {
        let old_id: Option<String> = if provenance.source_pack.trim().is_empty()
            || provenance.source_path.trim().is_empty()
        {
            None
        } else {
            tx.query_row("SELECT id FROM docs WHERE source_pack=?1 AND source_path=?2 ORDER BY created_at DESC LIMIT 1", params![provenance.source_pack.trim(), provenance.source_path.trim().replace('\\', "/")], |row| row.get(0)).optional().map_err(Error::Db)?
        };
        let old = old_id
            .as_deref()
            .map(|id| read(tx, id))
            .transpose()?
            .flatten();
        let id = old
            .as_ref()
            .map(|doc| doc.meta.id.clone())
            .unwrap_or_else(new_id);
        write(tx, &id, old.as_ref(), &draft, &provenance)
    })
}

fn indexed(
    draft: &DocDraft,
    publication: Option<&lineage::DocumentPublication>,
) -> Result<(Vec<meme::ParsedEntry>, Vec<lineage::IndexedChunk>), Error> {
    let entries = validate(draft)?;
    if publication.is_some() && draft.kind != DocKind::Document {
        return Err(Error::Publication("publication_kind_invalid"));
    }
    let indexed_text = if draft.kind == DocKind::Glossary {
        entries
            .iter()
            .filter(|entry| entry.enabled)
            .map(|entry| format!("{}：{} {}", entry.term, entry.meaning, entry.how_to_reply))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        draft.body.clone()
    };
    Ok((entries, lineage::chunks(&indexed_text, publication)?))
}

pub(crate) fn import_published_guarded(
    store: &Store,
    draft: DocDraft,
    provenance: PackMeta,
    blocks: Vec<lineage::Block>,
    current: &dyn Fn() -> bool,
) -> Result<DocMeta, Error> {
    validate(&draft)?;
    replication::edit_with_guarded(store, current, |tx| {
        crate::notify::llm::learning::lifecycle_state_in(tx)
            .map_err(lineage::learning_error)?
            .ok_or(Error::Publication("publication_inactive"))?;
        let old_id: Option<String> = tx.query_row("SELECT id FROM docs WHERE source_pack=?1 AND source_path=?2 ORDER BY created_at DESC LIMIT 1", params![provenance.source_pack, provenance.source_path], |row| row.get(0)).optional().map_err(Error::Db)?;
        let old = old_id
            .as_deref()
            .map(|id| read(tx, id))
            .transpose()?
            .flatten();
        let id = old
            .as_ref()
            .map(|doc| doc.meta.id.clone())
            .unwrap_or_else(new_id);
        let mut publication = lineage::DocumentPublication {
            document_id: id.clone(),
            document_revision: old.as_ref().map_or(1, |doc| doc.meta.revision + 1),
            body_sha256: lineage::digest(draft.body.as_bytes()),
            metadata_revision: 1,
            blocks,
            routes: Vec::new(),
        };
        for block in &publication.blocks {
            if !lineage::block_current(store, tx, block, now_secs())? {
                return Err(Error::Publication("publication_import_source_invalid"));
            }
        }
        if let Some(previous) = old
            .as_ref()
            .map(|doc| lineage::load_for_doc(tx, &doc.meta, &doc.body))
            .transpose()?
            .flatten()
        {
            publication.metadata_revision = previous
                .metadata_revision
                .checked_add(1)
                .ok_or(Error::Publication("publication_revision_capacity"))?;
            publication.routes = previous.routes;
            for held in previous.blocks {
                let incoming = publication
                    .blocks
                    .iter_mut()
                    .find(|block| {
                        block.text_sha256 == held.text_sha256
                            && block.origin.roots() == held.origin.roots()
                    })
                    .ok_or(Error::Publication("publication_bound_edit"))?;
                if matches!(held.origin, lineage::Origin::Local { .. }) {
                    incoming.id = held.id;
                    incoming.origin = held.origin;
                }
            }
        }
        publication.validate_body(&draft.body)?;
        write_published(
            tx,
            &id,
            old.as_ref(),
            &draft,
            &provenance,
            Some(&publication),
        )
    })
}

pub(super) fn write(
    tx: &Transaction<'_>,
    id: &str,
    old: Option<&Document>,
    draft: &DocDraft,
    provenance: &PackMeta,
) -> Result<DocMeta, Error> {
    let publication = old
        .map(|document| lineage::load_for_doc(tx, &document.meta, &document.body))
        .transpose()?
        .flatten();
    let publication = publication
        .map(|publication| {
            publication.rebind(
                &old.ok_or(Error::NotFound)?.body,
                &draft.body,
                old.ok_or(Error::NotFound)?
                    .meta
                    .revision
                    .checked_add(1)
                    .ok_or(Error::Publication("publication_revision_capacity"))?,
            )
        })
        .transpose()?;
    write_published(tx, id, old, draft, provenance, publication.as_ref())
}

pub(super) fn write_published(
    tx: &Transaction<'_>,
    id: &str,
    old: Option<&Document>,
    draft: &DocDraft,
    provenance: &PackMeta,
    publication: Option<&lineage::DocumentPublication>,
) -> Result<DocMeta, Error> {
    let (entries, chunks) = indexed(draft, publication)?;
    let at = now_secs();
    let title = if draft.title.trim().is_empty() {
        draft.filename.trim().to_string()
    } else {
        draft.title.trim().chars().take(80).collect()
    };
    let meta = DocMeta {
        id: id.into(),
        title,
        filename: draft.filename.trim().into(),
        created_at: old.map_or(at, |doc| doc.meta.created_at),
        updated_at: at,
        revision: old.map_or(1, |doc| doc.meta.revision.saturating_add(1)),
        bytes: draft.body.len() as u64,
        chunk_count: chunks.len() as u32,
        scope: draft.scope.clone(),
        kind: draft.kind,
        source_pack: provenance.source_pack.trim().into(),
        source_path: provenance.source_path.trim().replace('\\', "/"),
        pack_version: provenance.pack_version.trim().into(),
        publication: publication.map(|_| lineage::record_id(id)),
    };
    if let Some(publication) = publication {
        if publication.document_id != meta.id || publication.document_revision != meta.revision {
            return Err(Error::Publication("publication_revision_mismatch"));
        }
        crate::notify::llm::learning::save_publication_in(tx, publication)
            .map_err(lineage::learning_error)?;
    } else if old.is_some_and(|document| document.meta.publication.is_some()) {
        return Err(Error::Publication("publication_binding_missing"));
    }
    write_indexed(tx, &meta, &draft.body, entries, chunks)?;
    Ok(meta)
}

/// Reuse the editor parser/index builder while retaining the source identity,
/// timestamps and revision. Derived chunk counts must agree before publication.
pub(super) fn restore(tx: &Transaction<'_>, meta: &DocMeta, body: &str) -> Result<(), Error> {
    let draft = DocDraft {
        title: meta.title.clone(),
        filename: meta.filename.clone(),
        body: body.into(),
        scope: meta.scope.clone(),
        kind: meta.kind,
    };
    let publication = lineage::load_for_doc(tx, meta, body)?;
    let (entries, chunks) = indexed(&draft, publication.as_ref())?;
    if meta.bytes != body.len() as u64 || meta.chunk_count as usize != chunks.len() {
        return Err(Error::Sync(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "knowledge_copy_index_mismatch",
        )));
    }
    write_indexed(tx, meta, body, entries, chunks)
}

fn write_indexed(
    tx: &Transaction<'_>,
    meta: &DocMeta,
    body: &str,
    entries: Vec<meme::ParsedEntry>,
    chunks: Vec<lineage::IndexedChunk>,
) -> Result<(), Error> {
    let id = &meta.id;
    let counts: BTreeMap<String, (i64, i64)> = {
        let mut stmt = tx
            .prepare("SELECT term_norm,hit_count,last_hit_at FROM glossary_entries WHERE doc_id=?1")
            .map_err(Error::Db)?;
        let rows = stmt
            .query_map(params![id], |row| {
                Ok((row.get(0)?, (row.get(1)?, row.get(2)?)))
            })
            .map_err(Error::Db)?;
        rows.collect::<Result<_, _>>().map_err(Error::Db)?
    };
    tx.execute("DELETE FROM chunks_fts WHERE doc_id=?1", params![id])
        .map_err(Error::Db)?;
    tx.execute("DELETE FROM chunks WHERE doc_id=?1", params![id])
        .map_err(Error::Db)?;
    tx.execute("DELETE FROM glossary_entries WHERE doc_id=?1", params![id])
        .map_err(Error::Db)?;
    tx.execute(
        "INSERT INTO docs (id,title,filename,created_at,bytes,chunk_count,body,scope_json,source_pack,source_path,pack_version,kind,revision,updated_at,publication_ref)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)
         ON CONFLICT(id) DO UPDATE SET title=excluded.title,filename=excluded.filename,created_at=excluded.created_at,bytes=excluded.bytes,chunk_count=excluded.chunk_count,body=excluded.body,scope_json=excluded.scope_json,source_pack=excluded.source_pack,source_path=excluded.source_path,pack_version=excluded.pack_version,kind=excluded.kind,revision=excluded.revision,updated_at=excluded.updated_at,publication_ref=excluded.publication_ref",
        params![id,meta.title,meta.filename,meta.created_at.min(i64::MAX as u64) as i64,meta.bytes as i64,meta.chunk_count as i64,body,serde_json::to_string(&meta.scope).map_err(|_| Error::BadScope)?,meta.source_pack,meta.source_path,meta.pack_version,meta.kind.as_str(),meta.revision.min(i64::MAX as u64) as i64,meta.updated_at.min(i64::MAX as u64) as i64,meta.publication]
    ).map_err(Error::Db)?;
    for (ordinal, chunk) in chunks.iter().enumerate() {
        tx.execute(
            "INSERT INTO chunks (doc_id,ordinal,text,block_id) VALUES (?1,?2,?3,?4)",
            params![id, ordinal as i64, chunk.text, chunk.block_id],
        )
        .map_err(Error::Db)?;
        let rowid = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO chunks_fts(rowid,text,doc_id) VALUES (?1,?2,?3)",
            params![rowid, chunk.text, id],
        )
        .map_err(Error::Db)?;
    }
    let mut seen = std::collections::HashSet::new();
    for entry in entries {
        let norm = meme::normalize_term(&entry.term);
        if !seen.insert(norm.clone()) {
            continue;
        }
        let (hits, last_hit) = counts.get(&norm).copied().unwrap_or_default();
        tx.execute("INSERT INTO glossary_entries (id,doc_id,source_line,term,term_norm,meaning,how_to_reply,enabled,hit_count,last_hit_at) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)", params![meme::entry_id(id,&norm),id,entry.line as i64,entry.term,norm,entry.meaning,entry.how_to_reply,i64::from(entry.enabled),hits,last_hit]).map_err(Error::Db)?;
    }
    replication::record_document(tx, meta, body)
}

fn migrate_glossary(store: &Store, conn: &mut Connection) -> Result<(), Error> {
    let path = store.data_dir().join("notify-meme-glossary.sqlite");
    if !path.is_file() {
        return Ok(());
    }
    let done: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM knowledge_meta WHERE name='legacy_glossary_v1')",
            [],
            |row| row.get(0),
        )
        .map_err(Error::Db)?;
    if done {
        return Ok(());
    }
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(Error::Db)?;
    let done: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM knowledge_meta WHERE name='legacy_glossary_v1')",
            [],
            |row| row.get(0),
        )
        .map_err(Error::Db)?;
    if done {
        return Ok(());
    }
    let source = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(Error::Db)?;
    let present: Vec<String> = {
        let mut stmt = source
            .prepare("PRAGMA table_info(memes)")
            .map_err(Error::Db)?;
        let rows = stmt.query_map([], |row| row.get(1)).map_err(Error::Db)?;
        rows.collect::<Result<_, _>>().map_err(Error::Db)?
    };
    let hits = if present.iter().any(|name| name == "hit_count") {
        "hit_count"
    } else {
        "0"
    };
    let last = if present.iter().any(|name| name == "last_hit_at") {
        "last_hit_at"
    } else {
        "0"
    };
    let mut stmt = source.prepare(&format!("SELECT term,meaning,how_to_reply,scope_json,enabled,{hits},{last} FROM memes ORDER BY updated_at DESC,id")).map_err(Error::Db)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })
        .map_err(Error::Db)?;
    let mut grouped: BTreeMap<String, Vec<_>> = BTreeMap::new();
    for row in rows {
        let (term, meaning, how, raw, enabled, hits, last) = row.map_err(Error::Db)?;
        let scope: Scope =
            serde_json::from_str(&raw).unwrap_or_else(|_| Scope::local_ids(Vec::new()));
        let canonical = match scope {
            Scope::Local { mut local_ids } => {
                local_ids.sort_unstable();
                local_ids.dedup();
                Scope::local_ids(local_ids)
            }
            all => all,
        };
        grouped
            .entry(serde_json::to_string(&canonical).map_err(|_| Error::BadScope)?)
            .or_default()
            .push((term, meaning, how, enabled != 0, hits.max(0), last.max(0)));
    }
    for (raw, entries) in grouped {
        let scope = serde_json::from_str(&raw).map_err(|_| Error::BadScope)?;
        let mut body = String::from("# 群聊梗词\n\n");
        for (term, meaning, how, enabled, _, _) in &entries {
            body.push_str(&meme::entry_line(term, meaning, how, *enabled));
            body.push('\n');
        }
        let draft = DocDraft {
            title: "群聊梗词".into(),
            filename: "群聊梗词.md".into(),
            body,
            scope,
            kind: DocKind::Glossary,
        };
        let id = new_id();
        write(&tx, &id, None, &draft, &PackMeta::default())?;
        let mut seen = std::collections::HashSet::new();
        for (term, _, _, _, hits, last) in entries {
            let norm = meme::normalize_term(&term);
            if seen.insert(norm.clone()) {
                tx.execute("UPDATE glossary_entries SET hit_count=?1,last_hit_at=?2 WHERE doc_id=?3 AND term_norm=?4",params![hits,last,id,norm]).map_err(Error::Db)?;
            }
        }
    }
    tx.execute(
        "INSERT INTO knowledge_meta(name,value) VALUES ('legacy_glossary_v1','done')",
        [],
    )
    .map_err(Error::Db)?;
    tx.commit().map_err(Error::Db)
}

pub(crate) fn edit_glossary_guarded<F>(store: &Store, scope: &Scope, current: &dyn Fn() -> bool, edit: F) -> Result<DocMeta, Error>
where
    F: FnOnce(&mut String) -> Result<(), Error>,
{
    replication::edit_with_guarded(store, current, |tx| {
        let docs =
            {
                let mut stmt = tx
            .prepare("SELECT id,scope_json FROM docs WHERE kind='glossary' ORDER BY created_at,id")
            .map_err(Error::Db)?;
                let rows = stmt
                    .query_map([], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })
                    .map_err(Error::Db)?;
                rows.collect::<Result<Vec<_>, _>>().map_err(Error::Db)?
            };
        let old = docs
            .into_iter()
            .find(|(_, raw)| {
                serde_json::from_str::<Scope>(raw)
                    .ok()
                    .as_ref()
                    .is_some_and(|held| meme::same_scope(held, scope))
            })
            .map(|(id, _)| read(tx, &id))
            .transpose()?
            .flatten();
        let mut draft = old
            .as_ref()
            .map(|doc| DocDraft {
                title: doc.meta.title.clone(),
                filename: doc.meta.filename.clone(),
                body: doc.body.clone(),
                scope: scope.clone(),
                kind: DocKind::Glossary,
            })
            .unwrap_or(DocDraft {
                title: "群聊梗词".into(),
                filename: "群聊梗词.md".into(),
                body: "# 群聊梗词\n\n".into(),
                scope: scope.clone(),
                kind: DocKind::Glossary,
            });
        edit(&mut draft.body)?;
        let id = old
            .as_ref()
            .map(|doc| doc.meta.id.clone())
            .unwrap_or_else(new_id);
        let provenance = old
            .as_ref()
            .map(|doc| PackMeta {
                source_pack: doc.meta.source_pack.clone(),
                source_path: doc.meta.source_path.clone(),
                pack_version: doc.meta.pack_version.clone(),
            })
            .unwrap_or_default();
        write(tx, &id, old.as_ref(), &draft, &provenance)
    })
}

pub(crate) fn edit_glossary_entry_guarded(
    store: &Store,
    id: &str,
    replacement: Option<&meme::MemeEntry>,
    current: &dyn Fn() -> bool,
) -> Result<Option<DocMeta>, Error> {
    replication::edit_with_guarded(store, current, |tx| {
        let row: Option<(String, usize, i64, i64)> = tx
            .query_row(
                "SELECT doc_id,source_line,hit_count,last_hit_at FROM glossary_entries WHERE id=?1",
                params![id],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get::<_, i64>(1)?.max(1) as usize,
                        row.get(2)?,
                        row.get(3)?,
                    ))
                },
            )
            .optional()
            .map_err(Error::Db)?;
        let Some((source_id, line, hits, last)) = row else {
            return Ok(None);
        };
        let source = read(tx, &source_id)?.ok_or(Error::NotFound)?;
        let mut lines: Vec<_> = source.body.lines().map(str::to_string).collect();
        if line > lines.len() {
            return Err(Error::NotFound);
        }
        let same =
            replacement.is_some_and(|entry| meme::same_scope(&entry.scope, &source.meta.scope));
        if same {
            let entry = replacement.ok_or(Error::NotFound)?;
            lines[line - 1] = meme::entry_line(
                &entry.term,
                &entry.meaning,
                &entry.how_to_reply,
                entry.enabled,
            );
        } else {
            lines.remove(line - 1);
        }
        let body = if lines.iter().all(|line| line.trim().is_empty()) {
            "# 群聊梗词\n".into()
        } else {
            lines.join("\n") + "\n"
        };
        let draft = DocDraft {
            title: source.meta.title.clone(),
            filename: source.meta.filename.clone(),
            body,
            scope: source.meta.scope.clone(),
            kind: DocKind::Glossary,
        };
        let provenance = PackMeta {
            source_pack: source.meta.source_pack.clone(),
            source_path: source.meta.source_path.clone(),
            pack_version: source.meta.pack_version.clone(),
        };
        let mut meta = write(tx, &source_id, Some(&source), &draft, &provenance)?;
        if let Some(entry) = replacement {
            if !same {
                let candidates = {
                    let mut stmt=tx.prepare("SELECT id,scope_json FROM docs WHERE kind='glossary' ORDER BY created_at,id").map_err(Error::Db)?;
                    let rows = stmt
                        .query_map([], |row| {
                            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                        })
                        .map_err(Error::Db)?;
                    rows.collect::<Result<Vec<_>, _>>().map_err(Error::Db)?
                };
                let target = candidates
                    .into_iter()
                    .find(|(_, raw)| {
                        serde_json::from_str::<Scope>(raw)
                            .ok()
                            .is_some_and(|scope| meme::same_scope(&scope, &entry.scope))
                    })
                    .map(|(id, _)| read(tx, &id))
                    .transpose()?
                    .flatten();
                let mut draft = target
                    .as_ref()
                    .map(|doc| DocDraft {
                        title: doc.meta.title.clone(),
                        filename: doc.meta.filename.clone(),
                        body: doc.body.clone(),
                        scope: entry.scope.clone(),
                        kind: DocKind::Glossary,
                    })
                    .unwrap_or(DocDraft {
                        title: "群聊梗词".into(),
                        filename: "群聊梗词.md".into(),
                        body: "# 群聊梗词\n\n".into(),
                        scope: entry.scope.clone(),
                        kind: DocKind::Glossary,
                    });
                meme::upsert(
                    &mut draft.body,
                    &entry.term,
                    &entry.meaning,
                    &entry.how_to_reply,
                    entry.enabled,
                )?;
                let target_id = target
                    .as_ref()
                    .map(|doc| doc.meta.id.clone())
                    .unwrap_or_else(new_id);
                let provenance = target
                    .as_ref()
                    .map(|doc| PackMeta {
                        source_pack: doc.meta.source_pack.clone(),
                        source_path: doc.meta.source_path.clone(),
                        pack_version: doc.meta.pack_version.clone(),
                    })
                    .unwrap_or_default();
                meta = write(tx, &target_id, target.as_ref(), &draft, &provenance)?;
            }
            tx.execute("UPDATE glossary_entries SET hit_count=MAX(hit_count,?1),last_hit_at=MAX(last_hit_at,?2) WHERE id=?3",params![hits,last,meme::entry_id(&meta.id,&meme::normalize_term(&entry.term))]).map_err(Error::Db)?;
        }
        Ok(Some(meta))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct Temp(std::path::PathBuf, Arc<Store>);
    impl Temp {
        fn new() -> Self {
            let mut id = [0u8; 8];
            getrandom::fill(&mut id).unwrap();
            let root = std::env::temp_dir()
                .join(format!("bilistream-doc-edit-{:x}", u64::from_le_bytes(id)));
            let store = Store::open(root.join("data"), root.join("keys/master.key")).unwrap();
            Self(root, store)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn draft(body: &str, kind: DocKind) -> DocDraft {
        DocDraft {
            title: "群聊说明".into(),
            filename: "群聊说明.md".into(),
            body: body.into(),
            scope: Scope::all(),
            kind,
        }
    }

    #[test]
    fn complete_text_edits_keep_identity_and_rebuild_both_indexes_atomically() {
        let temp = Temp::new();
        let old =
            create_document(&temp.1, draft("# 梗词\nOTBN = 旧释义\n", DocKind::Glossary)).unwrap();
        let text = "# 梗词\n\noreapo = 新释义 | 自然接话\n";
        let saved = save_document(
            &temp.1,
            &old.id,
            old.revision,
            draft(text, DocKind::Glossary),
        )
        .unwrap();
        assert_eq!(saved.id, old.id);
        assert_eq!(saved.revision, old.revision + 1);
        assert_eq!(get_document(&temp.1, &old.id).unwrap().body, text);
        assert!(super::super::SourcePlan::default()
            .tool_search(&temp.1, "oreapo", None)
            .unwrap()
            .iter()
            .any(|line| line.contains("新释义")));
        assert!(super::super::SourcePlan::default()
            .tool_search(&temp.1, "OTBN", None)
            .unwrap()
            .is_empty());
        assert_eq!(
            meme::terms_in_with_sources(
                &temp.1,
                "oreapo",
                None,
                &super::super::SourcePlan::default()
            ),
            vec!["oreapo"]
        );
    }

    #[test]
    fn stale_or_invalid_editor_saves_leave_the_current_file_and_index_intact() {
        let temp = Temp::new();
        let old = create_document(&temp.1, draft("OTBN = 有效释义", DocKind::Glossary)).unwrap();
        let saved = save_document(
            &temp.1,
            &old.id,
            old.revision,
            draft("OTBN = 已更新", DocKind::Glossary),
        )
        .unwrap();
        assert!(matches!(
            save_document(
                &temp.1,
                &old.id,
                old.revision,
                draft("OTBN = 旧页签", DocKind::Glossary)
            ),
            Err(Error::Conflict(_))
        ));
        assert!(matches!(
            save_document(
                &temp.1,
                &old.id,
                saved.revision,
                draft("错误行", DocKind::Glossary)
            ),
            Err(Error::Glossary(_))
        ));
        assert_eq!(
            get_document(&temp.1, &old.id).unwrap().body,
            "OTBN = 已更新"
        );
        assert!(super::super::SourcePlan::default()
            .tool_search(&temp.1, "OTBN", None)
            .unwrap()[0]
            .contains("已更新"));
    }

    #[test]
    fn source_off_and_group_scope_gate_fts_and_glossary_together() {
        let temp = Temp::new();
        let mut text = draft("OTBN = 群内释义", DocKind::Glossary);
        text.scope = Scope::local_ids(vec![7]);
        let doc = create_document(&temp.1, text).unwrap();
        let plan = super::super::SourcePlan::default();
        assert!(plan
            .tool_search(&temp.1, "OTBN", Some(8))
            .unwrap()
            .is_empty());
        assert!(meme::terms_in_with_sources(&temp.1, "OTBN", Some(8), &plan).is_empty());
        let cfg = crate::notify::config::LlmConfig {
            knowledge_sources: Some(BTreeMap::from([(
                doc.id.clone(),
                crate::notify::config::KnowledgeSource {
                    reply: crate::notify::config::KnowledgeReply::Off,
                    caption: false,
                },
            )])),
            ..Default::default()
        };
        let off = super::super::SourcePlan::of(&cfg);
        assert!(off
            .tool_search(&temp.1, "OTBN", Some(7))
            .unwrap()
            .is_empty());
        assert!(meme::terms_in_with_sources(&temp.1, "OTBN", Some(7), &off).is_empty());
    }
}
