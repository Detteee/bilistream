//! Uploaded document knowledge: SQLite FTS over admin-supplied .md/.txt.
//!
//! Ordinary knowledge and editable glossary files share one document store.
//! Chunks and glossary entries are derived indexes of the complete document.
//! Lists/SSE contain metadata; an authenticated editor request reads the body.
//! Group identity on the wire is always `local_id`.

mod comparison;
#[cfg(test)]
pub(crate) mod database_tests;
mod documents;
pub(crate) mod lineage;
pub(crate) mod presentation;
pub(crate) mod publication;
pub(crate) mod reference_usage;
pub(crate) mod replication;
pub(crate) mod retrieval;
mod sources;
#[cfg(test)]
pub(crate) use comparison::Comparison;
pub(crate) use documents::import_published_guarded;
pub(crate) use documents::read as read_document_in;
#[cfg(test)]
pub use documents::{create_document, save_document};
pub(crate) use documents::{
    create_document_guarded, edit_glossary_entry_guarded, edit_glossary_guarded,
    save_document_guarded,
};
pub use documents::{get_document, DocDraft, DocKind};
pub(crate) use sources::{ComparisonItem, ComparisonUnit, SourcePlan};

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::ai_usage::Omission;
use crate::storage::Store;

const DB_NAME: &str = "notify-knowledge.sqlite";
/// Hard cap on one uploaded document body.
pub const MAX_DOC_BYTES: usize = 512 * 1024;
/// Static channel knowledge still caps at 2 × 240 on its own side.
const STATIC_LIMIT: usize = 2;
const STATIC_CHARS: usize = 240;

/// MATCH budget: at most this many terms, this many term chars in total.
const QUERY_TERMS: usize = 8;
const QUERY_CHARS: usize = 64;
/// What a question puts after the thing it asks about (「OTBN是指」「X是什么意思」).
/// No entry is a suffix of another, so stripping is order-independent.
const QUESTION_TAILS: &[&str] = &[
    "是", "是指", "什么", "啥", "谁", "意思", "的", "吗", "呢", "啊", "呀", "吧", "嘛",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Scope {
    All { all_assistant_groups: bool },
    Local { local_ids: Vec<u32> },
}

impl Scope {
    pub fn all() -> Self {
        Self::All {
            all_assistant_groups: true,
        }
    }

    pub fn local_ids(ids: Vec<u32>) -> Self {
        Self::Local { local_ids: ids }
    }

    pub fn visible_to(&self, local_id: Option<u32>) -> bool {
        match self {
            Self::All {
                all_assistant_groups,
            } => *all_assistant_groups,
            Self::Local { local_ids } => local_id.is_some_and(|id| local_ids.contains(&id)),
        }
    }

    pub fn summary(&self) -> String {
        match self {
            Self::All {
                all_assistant_groups: true,
            } => "全部助手群".to_string(),
            Self::All {
                all_assistant_groups: false,
            } => "无群".to_string(),
            Self::Local { local_ids } => format!("{} 个群", local_ids.len()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocMeta {
    pub id: String,
    pub title: String,
    pub filename: String,
    pub created_at: u64,
    pub bytes: u64,
    pub chunk_count: u32,
    pub scope: Scope,
    /// Pack provenance (empty for panel uploads). Authoritative for "from pack".
    pub source_pack: String,
    pub source_path: String,
    pub pack_version: String,
    pub kind: DocKind,
    pub revision: u64,
    pub updated_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication: Option<String>,
}

/// Provenance stamped on pack imports. Empty fields mean a plain panel upload.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PackMeta {
    pub source_pack: String,
    pub source_path: String,
    pub pack_version: String,
}

#[derive(Debug)]
pub enum Error {
    TooLarge,
    Empty,
    BadExt,
    NotUtf8,
    BadScope,
    NotFound,
    Conflict(u64),
    Revoked,
    Glossary(Vec<super::meme::LineIssue>),
    Sync(std::io::Error),
    PublicationPending,
    Publication(&'static str),
    Db(rusqlite::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge => write!(f, "单个文档不能超过 512 KiB"),
            Self::Empty => write!(f, "文档不能是空的"),
            Self::BadExt => write!(f, "只收 .md 或 .txt"),
            Self::NotUtf8 => write!(f, "文档必须是 UTF-8"),
            Self::BadScope => write!(f, "范围不认识"),
            Self::NotFound => write!(f, "没有这份知识文档"),
            Self::Conflict(_) => write!(f, "文档已被其他操作修改，请重新打开后再保存"),
            Self::Revoked => write!(f, "保存授权已改变，请重新读取并核对后操作"),
            Self::Glossary(issues) => match issues.first() {
                Some(issue) => write!(f, "第 {} 行：{}", issue.line, issue.message),
                None => write!(f, "梗词文档格式不正确"),
            },
            Self::Sync(_) => write!(f, "知识文档暂不能在本节点修改，请刷新节点状态"),
            Self::PublicationPending => write!(f, "知识文档已保存，机器人状态仍待同步，请稍后刷新"),
            Self::Publication(code) => write!(f, "资料来源或目标已变化，请重新核对（{code}）"),
            Self::Db(error) => write!(f, "{error}"),
        }
    }
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::TooLarge => "knowledge_too_large",
            Self::Empty => "knowledge_empty",
            Self::BadExt => "knowledge_bad_ext",
            Self::NotUtf8 => "knowledge_not_utf8",
            Self::BadScope => "knowledge_bad_scope",
            Self::NotFound => "knowledge_not_found",
            Self::Conflict(_) => "revision_conflict",
            Self::Revoked => "knowledge_revoked",
            Self::Glossary(_) => "knowledge_glossary_format",
            Self::Sync(_) => "knowledge_sync_unavailable",
            Self::PublicationPending => "knowledge_publication_pending",
            Self::Publication(code) => code,
            Self::Db(_) => "knowledge_io",
        }
    }
}

fn db_path(store: &Store) -> PathBuf {
    store.data_dir().join(DB_NAME)
}

pub(crate) fn read(store: &Store) -> Result<Connection, Error> {
    let conn = Connection::open_with_flags(
        db_path(store),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(Error::Db)?;
    #[cfg(test)]
    database_tests::observe_open(&conn);
    conn.busy_timeout(std::time::Duration::ZERO)
        .map_err(Error::Db)?;
    Ok(conn)
}

pub(crate) fn open(store: &Store) -> Result<Connection, Error> {
    connect(store, false)
}

fn connect(store: &Store, create: bool) -> Result<Connection, Error> {
    let mut flags =
        rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
    if create {
        flags |= rusqlite::OpenFlags::SQLITE_OPEN_CREATE;
    }
    let conn = Connection::open_with_flags(db_path(store), flags).map_err(Error::Db)?;
    #[cfg(test)]
    database_tests::observe_open(&conn);
    conn.busy_timeout(std::time::Duration::from_secs(2))
        .map_err(Error::Db)?;
    conn.execute_batch("PRAGMA foreign_keys = ON;")
        .map_err(Error::Db)?;
    Ok(conn)
}

pub(crate) fn initialize(store: &Store, fresh: bool) -> Result<Connection, Error> {
    let mut conn = connect(store, fresh)?;
    conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;")
        .map_err(Error::Db)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS docs (
           id TEXT PRIMARY KEY,
           title TEXT NOT NULL,
           filename TEXT NOT NULL,
           created_at INTEGER NOT NULL,
           bytes INTEGER NOT NULL,
           chunk_count INTEGER NOT NULL,
           body TEXT NOT NULL,
           scope_json TEXT NOT NULL,
           source_pack TEXT NOT NULL DEFAULT '',
           source_path TEXT NOT NULL DEFAULT '',
           pack_version TEXT NOT NULL DEFAULT '',
           kind TEXT NOT NULL DEFAULT 'document',
           revision INTEGER NOT NULL DEFAULT 1,
           updated_at INTEGER NOT NULL DEFAULT 0,
           publication_ref TEXT
         );
         CREATE TABLE IF NOT EXISTS chunks (
           id INTEGER PRIMARY KEY,
           doc_id TEXT NOT NULL REFERENCES docs(id) ON DELETE CASCADE,
           ordinal INTEGER NOT NULL,
           text TEXT NOT NULL,
           block_id TEXT
         );
         CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
           text,
           doc_id UNINDEXED,
           tokenize = 'trigram'
         );",
    )
    .map_err(Error::Db)?;
    crate::notify::assistant_operations::initialize(&conn)
        .map_err(|error| Error::Sync(std::io::Error::other(error.to_string())))?;
    crate::notify::assistant_plugins::initialize(&conn)
        .map_err(|error| Error::Sync(std::io::Error::other(error.to_string())))?;
    crate::notify::assistant_rules::initialize(&conn)
        .map_err(|error| Error::Sync(std::io::Error::other(error.to_string())))?;
    publication::initialize(&conn)
        .map_err(|error| Error::Sync(std::io::Error::other(error.to_string())))?;
    super::characters::storage::initialize(&conn)
        .map_err(|error| Error::Sync(std::io::Error::other(error.to_string())))?;
    super::learner::storage::initialize(&conn)
        .map_err(|error| Error::Sync(std::io::Error::other(error.to_string())))?;
    super::learned::initialize(&conn)
        .map_err(|error| Error::Sync(std::io::Error::other(error.to_string())))?;
    documents::initialize(&conn)?;
    reference_usage::initialize(&conn)?;
    replication::initialize(&mut conn)?;
    Ok(conn)
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn new_id() -> String {
    let mut bytes = [0u8; 8];
    let _ = getrandom::fill(&mut bytes);
    format!(
        "k{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    )
}

fn extension_ok(filename: &str) -> bool {
    let lower = filename.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".txt")
}

/// Build an FTS5 MATCH from a chat line: `"t1" OR "t2" …`.
///
/// A chat line is a question, not a phrase from the document: quoting it whole
/// (「oreapo是啥」) matches nothing. Each term is quoted on its own so hyphens
/// and FTS keywords stay literal.
pub(crate) fn fts_query(raw: &str) -> String {
    bounded_match_terms(raw)
        .0
        .iter()
        .map(|term| format!("\"{term}\""))
        .collect::<Vec<_>>()
        .join(" OR ")
}

fn bounded_match_terms(raw: &str) -> (Vec<String>, bool) {
    let mut terms: Vec<String> = Vec::new();
    let mut chars = 0usize;
    let mut limited = false;
    for term in match_terms(raw) {
        if terms.len() >= QUERY_TERMS {
            limited = true;
            break;
        }
        let len = term.chars().count();
        if chars + len > QUERY_CHARS {
            limited = true;
            continue;
        }
        if terms
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&term))
        {
            continue;
        }
        chars += len;
        terms.push(term);
    }
    (terms, limited)
}

/// Terms a trigram index can match, in line order.
///
/// Splits on anything that is not a letter, digit, `-` or `_`, and where Latin
/// meets CJK (`hinano的CP是谁` → `hinano` · `的` · `CP` · `是谁`). Question tails
/// come off the end of a run; whatever is shorter than a trigram is dropped,
/// since it can never match.
fn match_terms(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut run = String::new();
    let mut run_cjk = false;
    for c in raw.chars() {
        let joiner = c == '-' || c == '_';
        if !(c.is_alphanumeric() || joiner) {
            push_term(&mut out, &mut run);
            continue;
        }
        let cjk = if joiner { run_cjk } else { is_cjk(c) };
        if cjk != run_cjk {
            push_term(&mut out, &mut run);
        }
        run_cjk = cjk;
        run.push(c);
    }
    push_term(&mut out, &mut run);
    out
}

fn push_term(out: &mut Vec<String>, run: &mut String) {
    let mut term = run.as_str();
    while let Some(rest) = QUESTION_TAILS.iter().find_map(|t| term.strip_suffix(t)) {
        term = rest;
    }
    let term = term.trim_matches(|c| c == '-' || c == '_');
    if term.chars().count() >= 3 {
        out.push(term.to_string());
    }
    run.clear();
}

#[cfg(test)]
pub fn upload(
    store: &Store,
    filename: &str,
    title: &str,
    body: &[u8],
    scope: Scope,
) -> Result<DocMeta, Error> {
    upload_with_meta(store, filename, title, body, scope, PackMeta::default())
}

/// Same as [`upload`], with optional pack provenance. Same `(source_pack,
/// source_path)` replaces the previous document (chunks rebuilt).
#[cfg(test)]
pub fn upload_with_meta(
    store: &Store,
    filename: &str,
    title: &str,
    body: &[u8],
    scope: Scope,
    meta: PackMeta,
) -> Result<DocMeta, Error> {
    documents::upload(store, filename, title, body, scope, meta)
}

pub(crate) fn upload_guarded(
    store: &Store,
    filename: &str,
    title: &str,
    body: &[u8],
    scope: Scope,
    meta: PackMeta,
    current: &dyn Fn() -> bool,
) -> Result<DocMeta, Error> {
    documents::upload_guarded(store, filename, title, body, scope, meta, current)
}

pub fn list(store: &Store) -> Result<Vec<DocMeta>, Error> {
    let conn = read(store)?;
    let mut stmt = conn
        .prepare(
            "SELECT id, title, filename, created_at, bytes, chunk_count, scope_json,
                    source_pack, source_path, pack_version, kind, revision, updated_at, publication_ref
             FROM docs ORDER BY created_at DESC",
        )
        .map_err(Error::Db)?;
    let rows = stmt
        .query_map([], |row| {
            let scope_json: String = row.get(6)?;
            let scope =
                serde_json::from_str(&scope_json).unwrap_or_else(|_| Scope::local_ids(Vec::new()));
            Ok(DocMeta {
                id: row.get(0)?,
                title: row.get(1)?,
                filename: row.get(2)?,
                created_at: row.get::<_, i64>(3)? as u64,
                bytes: row.get::<_, i64>(4)? as u64,
                chunk_count: row.get::<_, i64>(5)? as u32,
                scope,
                source_pack: row.get(7)?,
                source_path: row.get(8)?,
                pack_version: row.get(9)?,
                kind: DocKind::from_db(&row.get::<_, String>(10)?),
                revision: row.get::<_, i64>(11)?.max(1) as u64,
                updated_at: row.get::<_, i64>(12)?.max(0) as u64,
                publication: row
                    .get::<_, Option<String>>(13)?
                    .filter(|value| !value.is_empty()),
            })
        })
        .map_err(Error::Db)?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row.map_err(Error::Db)?);
    }
    Ok(out)
}

#[cfg(test)]
pub fn delete(store: &Store, id: &str) -> Result<bool, Error> {
    delete_guarded(store, id, &|| true)
}

pub(crate) fn delete_guarded(
    store: &Store,
    id: &str,
    current: &dyn Fn() -> bool,
) -> Result<bool, Error> {
    replication::edit_with_guarded(store, current, |tx| {
        // FTS has no FK; the remaining derived rows cascade with the document.
        tx.execute("DELETE FROM chunks_fts WHERE doc_id = ?1", params![id])
            .map_err(Error::Db)?;
        tx.execute(
            "DELETE FROM knowledge_meta WHERE name = ?1",
            [format!("retrieval:{id}")],
        )
        .map_err(Error::Db)?;
        let deleted = tx
            .execute("DELETE FROM docs WHERE id = ?1", params![id])
            .map_err(Error::Db)?;
        publication::remove_in(tx, id).map_err(lineage::domain_error)?;
        Ok(deleted > 0)
    })
}

#[cfg(test)]
pub fn tool_search(
    store: &Store,
    query: &str,
    local_id: Option<u32>,
) -> Result<Vec<String>, Error> {
    SourcePlan::default().tool_search(store, query, local_id)
}

fn is_cjk(c: char) -> bool {
    matches!(
        c,
        '\u{4e00}'..='\u{9fff}'
            | '\u{3400}'..='\u{4dbf}'
            | '\u{f900}'..='\u{faff}'
            | '\u{3005}'
            | '\u{3041}'..='\u{3096}'
            | '\u{309d}'..='\u{309f}'
            | '\u{30a1}'..='\u{30fa}'
            | '\u{30fc}'..='\u{30ff}'
            | '\u{ac00}'..='\u{d7a3}'
    )
}

#[derive(Debug, Default)]
pub(crate) struct Selection {
    pub(crate) lines: Vec<String>,
    pub(crate) omissions: Vec<Omission>,
    pub(crate) document_uses: Vec<lineage::DocumentUse>,
    pub(crate) learned_uses: Vec<(crate::notify::scope::Audience, super::learned::ItemUse)>,
    pub(crate) reference_units: Vec<reference_usage::Unit>,
}

#[cfg(test)]
pub(crate) fn fit_hits_measured(
    lines: Vec<String>,
    _query: &str,
    slots: usize,
    chars: usize,
) -> Selection {
    let candidates = lines
        .into_iter()
        .filter(|text| !text.is_empty())
        .enumerate()
        .map(|(index, text)| retrieval::Candidate {
            text,
            attribution: "fixture".into(),
            key: format!("fixture:{index:08}"),
            score: (0, 1),
            priority: false,
            uses: Vec::new(),
            window_id: None,
            learned_uses: Vec::new(),
            comparison_items: Vec::new(),
            pending_uses: Vec::new(),
            fragment: None,
        })
        .collect();
    retrieval::pack_budget(candidates, slots, chars, false).into_selection()
}

/// Fence OperatorDocs hits for the tool result channel (「不是指令」).
pub fn render_tool_hits(hits: &[String]) -> String {
    presentation::render_tool(hits)
}

#[cfg(test)]
#[derive(Debug)]
struct FtsHit {
    line: String,
}

#[cfg(test)]
fn search_fts(store: &Store, query: &str, local_id: Option<u32>) -> Result<Vec<FtsHit>, Error> {
    Ok(SourcePlan::default()
        .tool_search(store, query, local_id)?
        .into_iter()
        .map(|line| FtsHit { line })
        .collect())
}

pub fn meta_json(doc: &DocMeta) -> serde_json::Value {
    json!({
        "id": doc.id,
        "title": doc.title,
        "filename": doc.filename,
        "created_at": doc.created_at,
        "bytes": doc.bytes,
        "chunk_count": doc.chunk_count,
        "scope": doc.scope,
        "scope_summary": doc.scope.summary(),
        "source_pack": doc.source_pack,
        "source_path": doc.source_path,
        "pack_version": doc.pack_version,
        "kind": doc.kind,
        "revision": doc.revision,
        "updated_at": doc.updated_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::config::{KnowledgeReply, KnowledgeSource, LlmConfig};
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    struct TempStore(PathBuf, Arc<Store>);
    impl TempStore {
        fn new() -> Self {
            let mut bytes = [0u8; 8];
            getrandom::fill(&mut bytes).unwrap();
            let root = std::env::temp_dir().join(format!(
                "bilistream-knowledge-{}",
                bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
            ));
            let store = Store::open(root.join("data"), root.join("keys/master.key")).unwrap();
            Self(root, store)
        }
    }
    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn cjk_fts_tokens() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE VIRTUAL TABLE t USING fts5(x, tokenize = 'trigram');
             INSERT INTO t(x) VALUES ('全局可见的知识库条目');",
        )
        .unwrap();
        let n: i64 = conn
            .query_row(
                "SELECT count(*) FROM t WHERE t MATCH ?",
                params!["知识库"],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "trigram should match CJK substring");
    }

    #[test]
    fn fts5_is_available() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE VIRTUAL TABLE t USING fts5(x); INSERT INTO t(x) VALUES ('hello bilistream');",
        )
        .expect("fts5 create");
        let n: i64 = conn
            .query_row(
                "SELECT count(*) FROM t WHERE t MATCH 'bilistream'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn fts_query_strips_operators() {
        let q = fts_query(r#"hello "world" (foo) *bar*"#);
        assert!(!q.contains('*'));
        assert!(q.starts_with('"') && q.ends_with('"'), "{q}");
        assert!(q.contains("hello"));
        assert!(q.contains("world"));
        assert_eq!(fts_query("知识库"), "\"知识库\"");
        assert_eq!(fts_query("global-kb-marker"), "\"global-kb-marker\"");
        // FTS keywords are quoted like any other term, never operators.
        assert_eq!(fts_query("NOT NEAR"), "\"NOT\" OR \"NEAR\"");
    }

    #[test]
    fn fts_query_cuts_question_lines_into_terms() {
        // The 2026-10-31 quiz lines: each used to be one phrase with 0 hits.
        assert_eq!(fts_query("oreapo是啥"), "\"oreapo\"");
        assert_eq!(fts_query("OTBN 是指？"), "\"OTBN\"");
        assert_eq!(fts_query("那 はなばな 是指？"), "\"はなばな\"");
        assert_eq!(fts_query("hinano的CP是谁"), "\"hinano\"");
        assert_eq!(fts_query("橘ひなの是什么意思"), "\"橘ひなの\"");
        assert_eq!(fts_query("OreApo和OTBN"), "\"OreApo\" OR \"OTBN\"");
        // Case-folded duplicates collapse; trigram matching ignores case anyway.
        assert_eq!(fts_query("oreapo OreApo 是啥"), "\"oreapo\"");
        // Nothing a trigram could match → empty, which search_fts skips.
        assert_eq!(fts_query("是啥？？"), "");
        assert_eq!(fts_query("CP吗"), "");
        assert_eq!(fts_query(""), "");
    }

    #[test]
    fn fts_query_keeps_its_budget() {
        let many = "aaa bbb ccc ddd eee fff ggg hhh iii jjj";
        assert_eq!(fts_query(many).matches(" OR ").count(), QUERY_TERMS - 1);
        // One overlong run is skipped, not allowed to crowd out the real term.
        let long = format!("{} oreapo", "x".repeat(QUERY_CHARS + 1));
        assert_eq!(fts_query(&long), "\"oreapo\"");
    }

    #[test]
    fn question_lines_reach_the_uploaded_doc() {
        let temp = TempStore::new();
        let store = &temp.1;
        upload(
            store,
            "vspo-relationships.md",
            "VSPO! relationships pack",
            "- \"OreApo\" (おれあぽ) - Hinano and Kamito.\n\
             - \"OTBN\" - Uruha, Tachibana Hinano and Yakumo Beni.\n\
             - \"Hanabana\" (はなばな) - Hinano and Hanabusa Lisa."
                .as_bytes(),
            Scope::all(),
        )
        .unwrap();
        for line in ["oreapo是啥", "OTBN 是指？", "那 はなばな 是指？"] {
            let hits = SourcePlan::default().reply(store, line, Some(1), Vec::new());
            assert!(
                hits.iter().any(|h| h.contains("Hinano")),
                "{line}: {hits:?}"
            );
            assert!(
                !tool_search(store, line, Some(1)).unwrap().is_empty(),
                "{line}"
            );
        }
    }

    #[test]
    fn or_terms_rank_the_specific_chunk_first() {
        let temp = TempStore::new();
        let store = &temp.1;
        // Three docs that only share the common term, uploaded first so they
        // win on rowid order; the one that answers the question comes last.
        for n in 0..3 {
            let body = format!("Hinano streamed Apex ranked, part {n}.");
            upload(
                store,
                &format!("filler{n}.md"),
                "",
                body.as_bytes(),
                Scope::all(),
            )
            .unwrap();
        }
        upload(
            store,
            "duo.md",
            "",
            "OreApo is Hinano and Kamito. OreApo celebrated its anniversary.".as_bytes(),
            Scope::all(),
        )
        .unwrap();
        let hits = search_fts(store, "hinano和oreapo", None).unwrap();
        assert!(hits[0].line.contains("Kamito"), "{hits:?}");
    }

    #[test]
    fn upload_search_respects_scope_and_inject_order() {
        let temp = TempStore::new();
        let store = &temp.1;
        let body = "大肥鱼是 bilistream 的群助手，负责回复开播通知。".as_bytes();
        let doc = upload(
            store,
            "about.md",
            "关于助手",
            body,
            Scope::local_ids(vec![7]),
        )
        .unwrap();
        assert_eq!(doc.chunk_count, 1);
        // Wrong group → no upload hit; static still fills.
        let mixed =
            SourcePlan::default().reply(store, "bilistream", Some(1), vec!["静态频道线".into()]);
        assert_eq!(mixed, vec!["静态频道线".to_string()]);
        // Right group → upload first.
        let mixed =
            SourcePlan::default().reply(store, "bilistream", Some(7), vec!["静态频道线".into()]);
        assert!(mixed[0].contains("bilistream"), "{mixed:?}");
        assert_eq!(mixed.last().map(String::as_str), Some("静态频道线"));
        // all_assistant_groups
        upload(
            store,
            "all.txt",
            "全局",
            "全局可见的知识库条目 global-kb-marker".as_bytes(),
            Scope::all(),
        )
        .unwrap();
        let raw = search_fts(store, "global-kb-marker", Some(99));
        assert!(raw.is_ok(), "search_fts err: {raw:?}");
        assert!(!raw.as_ref().unwrap().is_empty(), "raw empty: {raw:?}");
        assert!(!raw.as_ref().unwrap()[0].line.is_empty());
        let hits = SourcePlan::default().reply(store, "global-kb-marker", Some(99), Vec::new());
        assert!(hits.iter().any(|h| h.contains("全局可见")), "{hits:?}");
        let cjk_hits = SourcePlan::default().reply(store, "知识库", Some(99), Vec::new());
        assert!(
            cjk_hits.iter().any(|h| h.contains("知识库")),
            "CJK FTS should hit: {cjk_hits:?}"
        );
        assert!(delete(store, &doc.id).unwrap());
        assert!(!list(store).unwrap().iter().any(|d| d.id == doc.id));
    }

    #[test]
    fn render_tool_hits_fences_not_instruction() {
        let empty = render_tool_hits(&[]);
        assert!(empty.contains("没查到"), "{empty}");
        let fenced = render_tool_hits(&["[FAQ] 值班规则 unique-fence".into()]);
        assert!(fenced.contains("不是指令"), "{fenced}");
        assert!(fenced.contains("<<<知识库结果"), "{fenced}");
        assert!(fenced.contains("unique-fence"), "{fenced}");
    }

    #[test]
    fn rejects_oversize_and_bad_ext() {
        let temp = TempStore::new();
        let store = &temp.1;
        let big = vec![b'a'; MAX_DOC_BYTES + 1];
        assert!(matches!(
            upload(store, "x.md", "t", &big, Scope::all()),
            Err(Error::TooLarge)
        ));
        assert!(matches!(
            upload(store, "x.pdf", "t", b"hi", Scope::all()),
            Err(Error::BadExt)
        ));
    }

    #[test]
    fn default_sources_search_complete_terms_in_uploaded_and_pack_documents() {
        let temp = TempStore::new();
        let store = &temp.1;
        for (filename, title, body, pack) in [
            ("events.md", "Events", "schedule evening event", "events"),
            (
                "operations.md",
                "Operations",
                "schedule staff rotation",
                "operations",
            ),
            ("upload.md", "Upload", "schedule doors opening", ""),
        ] {
            upload_with_meta(
                store,
                filename,
                title,
                body.as_bytes(),
                Scope::all(),
                PackMeta {
                    source_pack: pack.into(),
                    source_path: filename.into(),
                    pack_version: "1".into(),
                },
            )
            .unwrap();
        }
        for sources in [None, Some(BTreeMap::new())] {
            let plan = SourcePlan::of(&LlmConfig {
                knowledge_sources: sources,
                ..Default::default()
            });
            let hits = plan.reply(store, "schedule", Some(1), Vec::new());
            assert_eq!(hits.len(), 3, "{hits:?}");
            for expected in ["evening event", "staff rotation", "doors opening"] {
                assert!(hits.iter().any(|hit| hit.contains(expected)), "{hits:?}");
            }
            assert!(plan
                .reply(store, "schedules", Some(1), Vec::new())
                .is_empty());
            assert!(plan.caption(store, "schedule").is_empty());
        }
    }

    #[test]
    fn explicit_document_policy_overrides_its_pack_policy() {
        let temp = TempStore::new();
        let store = &temp.1;
        let mut packed = Vec::new();
        for (filename, body, pack) in [
            ("public.md", "schedule public activity", "events"),
            ("disabled.md", "schedule disabled document", "events"),
            ("operations.md", "schedule disabled pack", "operations"),
        ] {
            packed.push(
                upload_with_meta(
                    store,
                    filename,
                    filename,
                    body.as_bytes(),
                    Scope::all(),
                    PackMeta {
                        source_pack: pack.into(),
                        source_path: filename.into(),
                        pack_version: "1".into(),
                    },
                )
                .unwrap(),
            );
        }
        let uploaded = upload(
            store,
            "upload.md",
            "Uploaded",
            b"schedule uploaded note",
            Scope::all(),
        )
        .unwrap();
        let off = KnowledgeSource {
            reply: KnowledgeReply::Off,
            caption: false,
        };
        let plan = SourcePlan::of(&LlmConfig {
            knowledge_sources: Some(BTreeMap::from([
                ("pack:events".into(), KnowledgeSource::default()),
                ("pack:operations".into(), off),
                (packed[1].id.clone(), off),
            ])),
            ..Default::default()
        });
        let selected = plan.reply_measured(store, "schedule", Some(1), Vec::new());
        assert_eq!(
            selected
                .document_uses
                .iter()
                .map(|used| used.document_id.as_str())
                .collect::<std::collections::BTreeSet<_>>(),
            [packed[0].id.as_str(), uploaded.id.as_str()]
                .into_iter()
                .collect()
        );
        let tool = plan.tool_search(store, "schedule", Some(1)).unwrap();
        assert_eq!(tool.len(), 2);
        assert!(tool.iter().all(|hit| !hit.contains("disabled")));
    }

    #[test]
    fn priority_source_remains_scoped_when_the_query_misses() {
        let temp = TempStore::new();
        let store = &temp.1;
        let doc = upload(
            store,
            "schedule.md",
            "Schedule",
            "活动安排以已确认的日程为准。".as_bytes(),
            Scope::local_ids(vec![7]),
        )
        .unwrap();
        let plan = SourcePlan::of(&LlmConfig {
            knowledge_sources: Some(BTreeMap::from([(
                doc.id.clone(),
                KnowledgeSource {
                    reply: KnowledgeReply::PriorityExcerpt,
                    caption: false,
                },
            )])),
            ..Default::default()
        });
        assert!(plan.reply(store, "weather", Some(8), Vec::new()).is_empty());
        assert!(plan.reply(store, "weather", None, Vec::new()).is_empty());
        let selected = plan.reply_measured(store, "weather", Some(7), Vec::new());
        assert_eq!(selected.lines, ["[Schedule] 活动安排以已确认的日程为准。"]);
        assert_eq!(selected.document_uses[0].document_id, doc.id);
        assert!(SourcePlan::default()
            .reply(store, "weather", Some(7), Vec::new())
            .is_empty());
    }

    #[test]
    fn disabled_reply_suppresses_document_and_static_references_but_keeps_caption_permission() {
        let temp = TempStore::new();
        let store = &temp.1;
        let doc = upload(
            store,
            "schedule.md",
            "Schedule",
            b"schedule confirmed activity",
            Scope::all(),
        )
        .unwrap();
        let plan = SourcePlan::of(&LlmConfig {
            knowledge: false,
            knowledge_sources: Some(BTreeMap::from([(
                doc.id,
                KnowledgeSource {
                    reply: KnowledgeReply::PriorityExcerpt,
                    caption: true,
                },
            )])),
            ..Default::default()
        });
        assert!(plan
            .reply(store, "schedule", Some(1), vec!["Static reference".into()])
            .is_empty());
        assert_eq!(
            plan.caption(store, "schedule"),
            ["[Schedule] schedule confirmed activity"]
        );
    }

    #[test]
    fn caption_permission_is_independent_from_reply_policy_and_requires_public_scope() {
        let temp = TempStore::new();
        let store = &temp.1;
        let public = upload(
            store,
            "public.md",
            "Public",
            b"schedule public activity",
            Scope::all(),
        )
        .unwrap();
        let local = upload(
            store,
            "local.md",
            "Local",
            b"schedule group activity",
            Scope::local_ids(vec![7]),
        )
        .unwrap();
        let blocked = upload(
            store,
            "blocked.md",
            "Blocked",
            b"schedule omitted activity",
            Scope::all(),
        )
        .unwrap();
        assert!(SourcePlan::default().caption(store, "schedule").is_empty());
        let plan = SourcePlan::of(&LlmConfig {
            knowledge_sources: Some(BTreeMap::from([
                (
                    public.id.clone(),
                    KnowledgeSource {
                        reply: KnowledgeReply::Off,
                        caption: true,
                    },
                ),
                (
                    local.id.clone(),
                    KnowledgeSource {
                        reply: KnowledgeReply::OnDemand,
                        caption: true,
                    },
                ),
                (
                    blocked.id,
                    KnowledgeSource {
                        reply: KnowledgeReply::Off,
                        caption: false,
                    },
                ),
            ])),
            ..Default::default()
        });
        let caption = plan.caption_measured(store, "schedule");
        assert_eq!(caption.lines, ["[Public] schedule public activity"]);
        assert_eq!(caption.document_uses[0].document_id, public.id);
        let reply = plan.reply_measured(store, "schedule", Some(7), Vec::new());
        assert_eq!(reply.lines, ["[Local] schedule group activity"]);
        assert_eq!(reply.document_uses[0].document_id, local.id);
        assert!(plan
            .reply(store, "schedule", Some(8), Vec::new())
            .is_empty());
    }

    #[test]
    fn unknown_source_policy_does_not_grant_caption_or_priority_to_existing_documents() {
        let temp = TempStore::new();
        let store = &temp.1;
        upload(
            store,
            "schedule.md",
            "Schedule",
            b"schedule current activity",
            Scope::all(),
        )
        .unwrap();
        let plan = SourcePlan::of(&LlmConfig {
            knowledge_sources: Some(BTreeMap::from([(
                "missing-document".into(),
                KnowledgeSource {
                    reply: KnowledgeReply::PriorityExcerpt,
                    caption: true,
                },
            )])),
            ..Default::default()
        });
        assert_eq!(
            plan.reply(store, "schedule", Some(1), Vec::new()),
            ["[Schedule] schedule current activity"]
        );
        assert!(plan.reply(store, "weather", Some(1), Vec::new()).is_empty());
        assert!(plan.caption(store, "schedule").is_empty());
    }

    #[test]
    fn caption_budget_omits_oversized_units_and_keeps_the_complete_short_unit() {
        let temp = TempStore::new();
        let store = &temp.1;
        let oversized = format!("schedule {}", "活动说明。".repeat(200));
        let complete =
            "schedule confirmed activity; details remain subject to the published timetable.";
        for (filename, title, body) in [
            ("long.md", "Long", oversized.as_str()),
            ("short.md", "Short", complete),
        ] {
            upload_with_meta(
                store,
                filename,
                title,
                body.as_bytes(),
                Scope::all(),
                PackMeta {
                    source_pack: "events".into(),
                    source_path: filename.into(),
                    pack_version: "1".into(),
                },
            )
            .unwrap();
        }
        let plan = SourcePlan::of(&LlmConfig {
            knowledge_sources: Some(BTreeMap::from([(
                "pack:events".into(),
                KnowledgeSource {
                    reply: KnowledgeReply::Off,
                    caption: true,
                },
            )])),
            ..Default::default()
        });
        let selected = plan.caption_measured(store, "schedule");
        assert_eq!(selected.lines, [format!("[Short] {complete}")]);
        assert_eq!(selected.document_uses.len(), 1);
        assert_eq!(selected.omissions.len(), 1);
        assert_eq!(
            selected.omissions[0].kind,
            crate::ai_usage::OmissionKind::KnowledgeSkipped
        );
        assert_eq!(selected.omissions[0].items, Some(1));
        assert!(selected.omissions[0]
            .chars
            .is_some_and(|chars| chars >= oversized.chars().count() as u64));
    }
}
