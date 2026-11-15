use super::*;
use crate::notify::llm::{memory, memory_binding};

const MAX_CAPTURES: usize = 64;
const MAX_CAPTURE_BYTES: usize = 64 * 1024;
const MAX_TOTAL_BYTES: usize = 2 * 1024 * 1024;
const AUTHORITY_RECORDS: [&str; 5] = [
    crate::danmaku_bot::account::RECORD,
    "cookies.json",
    "config.json",
    crate::danmaku_bot::policy::RECORD,
    crate::notify::store::CONFIG_RECORD,
];

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Counts {
    pub received: usize,
    pub retained: usize,
    pub suffix: usize,
    pub eligible: usize,
    pub prepared: usize,
    pub selected: usize,
    pub request_chars: usize,
    pub raw_proposals: Option<u32>,
    pub accepted_proposals: Option<u32>,
    pub filtered_proposals: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Row {
    pub label: String,
    pub speaker: String,
    pub at: u64,
    pub text: String,
    #[serde(default)]
    pub model_text: Option<String>,
    pub stage: String,
    pub selected: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct View {
    pub availability: String,
    pub id: String,
    pub execution_node: Option<String>,
    pub revision: Option<u64>,
    pub expires_at: Option<u64>,
    pub outcome: Option<String>,
    pub counts: Option<Counts>,
    pub rows: Vec<Row>,
    pub capture_limited: bool,
    pub omitted_rows: usize,
}

impl View {
    fn unavailable(id: &str, availability: &str) -> Self {
        Self {
            availability: availability.into(),
            id: id.into(),
            execution_node: None,
            revision: None,
            expires_at: None,
            outcome: None,
            counts: None,
            rows: Vec::new(),
            capture_limited: false,
            omitted_rows: 0,
        }
    }
}

pub(crate) type Authority = [Option<u64>; AUTHORITY_RECORDS.len()];

pub(crate) fn authority(store: &Store) -> Result<Authority, Error> {
    let records = store
        .read_many(&AUTHORITY_RECORDS)
        .map_err(|_| Error::Revoked)?;
    Ok(AUTHORITY_RECORDS.map(|name| records.get(name).map(|document| document.revision)))
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct CapturedRow {
    pub row: Row,
    pub source: Evidence,
    pub notice: bool,
    pub sticker: bool,
    pub operational: bool,
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Capture {
    pub guard: Guard,
    pub source_binding: (u64, u64, u64, u64),
    pub authority: Authority,
    pub counts: Counts,
    pub rows: Vec<CapturedRow>,
    pub supporting: Vec<Evidence>,
    pub omitted_rows: usize,
}

#[derive(Clone)]
pub(crate) struct Token {
    pub id: String,
    pub execution_node: String,
    pub revision: u64,
}

#[derive(Clone)]
pub(crate) struct Completion {
    pub outcome: &'static str,
    pub raw_proposals: Option<u32>,
    pub accepted_proposals: Option<u32>,
}

struct Stored {
    token: Token,
    expires_at: u64,
    outcome: String,
    capture: Capture,
}

pub(super) fn initialize(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS learning_debug (
           id TEXT PRIMARY KEY, execution_node TEXT NOT NULL, revision INTEGER NOT NULL,
           created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL,
           outcome TEXT NOT NULL, bytes INTEGER NOT NULL, body TEXT NOT NULL
         );
         CREATE INDEX IF NOT EXISTS learning_debug_expiry ON learning_debug(expires_at);
         CREATE INDEX IF NOT EXISTS learning_debug_age ON learning_debug(created_at,id);",
    )?;
    Ok(())
}

fn current(store: &Store, conn: &Connection, capture: &Capture, at: u64) -> Result<(), Error> {
    check_guard(conn, &capture.guard)?;
    if authority(store)? != capture.authority
        || memory::learning::sealed_generation(store, &capture.guard.domain)
            .map_err(|_| Error::Revoked)?
            != capture.guard.memory_generation
    {
        return Err(Error::Revoked);
    }
    let Origin::BiliRoom { room_id, .. } = &capture.guard.source else {
        return Err(Error::Revoked);
    };
    let scope = memory::Scope::Bilibili(*room_id);
    let binding = memory_binding::snapshot_for_publication(store, scope, capture.source_binding)
        .map_err(|_| Error::Revoked)?;
    if binding.domain != capture.guard.domain
        || binding.link_generation != capture.guard.link_generation
        || memory_binding::origin_for_scope(store, scope).map_err(|_| Error::Revoked)?
            != capture.guard.source
    {
        return Err(Error::Revoked);
    }
    let pending = memory::cleanup::pending(store).map_err(|_| Error::Revoked)?;
    let mut heads = ReadHeads::new(store, conn);
    if !heads.current(&capture.guard.domain)
        || pending
            .iter()
            .any(|deletion| deletion.domain == capture.guard.domain)
    {
        return Err(Error::Revoked);
    }
    for source in capture
        .rows
        .iter()
        .map(|row| &row.source)
        .chain(capture.supporting.iter())
    {
        check_source(conn, source, at)?;
        if source_pending(conn, source, &pending, &mut BTreeSet::new(), &mut heads) {
            return Err(Error::Revoked);
        }
    }
    if !heads.unchanged()
        || authority(store)? != capture.authority
        || memory::learning::sealed_generation(store, &capture.guard.domain)
            .map_err(|_| Error::Revoked)?
            != capture.guard.memory_generation
    {
        return Err(Error::Revoked);
    }
    check_guard(conn, &capture.guard)
}

fn reap(conn: &Connection, at: u64) -> Result<(), Error> {
    conn.execute(
        "DELETE FROM learning_debug WHERE expires_at<=?1 OR bytes>?2",
        params![at, MAX_CAPTURE_BYTES as i64],
    )?;
    loop {
        let (count, bytes): (usize, usize) = conn.query_row(
            "SELECT COUNT(*),COALESCE(SUM(bytes),0) FROM learning_debug",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if count <= MAX_CAPTURES && bytes <= MAX_TOTAL_BYTES {
            return Ok(());
        }
        conn.execute(
            "DELETE FROM learning_debug WHERE id=(
               SELECT id FROM learning_debug ORDER BY created_at,id LIMIT 1)",
            [],
        )?;
    }
}

fn load_capture(conn: &Connection, id: &str) -> Result<Option<Stored>, Error> {
    let stored: Option<(String, u64, u64, String, String)> = conn
        .query_row(
            "SELECT execution_node,revision,expires_at,outcome,body
             FROM learning_debug WHERE id=?1 AND bytes<=?2",
            params![id, MAX_CAPTURE_BYTES as i64],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    stored
        .map(|(execution_node, revision, expires_at, outcome, body)| {
            let capture =
                serde_json::from_str(&body).map_err(|_| Error::Invalid("debug_capture"))?;
            Ok(Stored {
                token: Token {
                    id: id.into(),
                    execution_node,
                    revision,
                },
                expires_at,
                outcome,
                capture,
            })
        })
        .transpose()
}

fn view(stored: Stored) -> View {
    View {
        availability: "available".into(),
        id: stored.token.id,
        execution_node: Some(stored.token.execution_node),
        revision: Some(stored.token.revision),
        expires_at: Some(stored.expires_at),
        outcome: Some(stored.outcome),
        counts: Some(stored.capture.counts),
        rows: stored.capture.rows.into_iter().map(|row| row.row).collect(),
        capture_limited: stored.capture.omitted_rows != 0,
        omitted_rows: stored.capture.omitted_rows,
    }
}

pub(crate) fn insert(
    store: &Store,
    id: &str,
    execution_node: &str,
    mut capture: Capture,
    valid: &dyn Fn() -> bool,
) -> Result<Option<Token>, Error> {
    if !valid() {
        return Err(Error::Revoked);
    }
    let mut random = [0_u8; 8];
    getrandom::fill(&mut random).map_err(|_| Error::Invalid("debug_revision"))?;
    let token = Token {
        id: id.into(),
        execution_node: if execution_node.is_empty() {
            "local"
        } else {
            execution_node
        }
        .into(),
        revision: (u64::from_le_bytes(random) & ((1_u64 << 53) - 1)).max(1),
    };
    let at = now();
    let mut conn = knowledge::open_uncontended(store)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    reap(&tx, at)?;
    current(store, &tx, &capture, at)?;
    let body = loop {
        let body = json(&capture)?;
        if body.len() <= MAX_CAPTURE_BYTES {
            break body;
        }
        if capture.rows.is_empty() {
            return Ok(None);
        }
        capture.rows.remove(0);
        capture.omitted_rows += 1;
    };
    let inserted = tx.execute(
        "INSERT OR IGNORE INTO learning_debug(
           id,execution_node,revision,created_at,expires_at,outcome,bytes,body)
         VALUES(?1,?2,?3,?4,?5,'extracting',?6,?7)",
        params![
            id,
            token.execution_node,
            token.revision,
            at,
            at.saturating_add(BATCH_LIFETIME),
            body.len() as i64,
            body
        ],
    )?;
    reap(&tx, at)?;
    current(store, &tx, &capture, at)?;
    if !valid() {
        return Err(Error::Revoked);
    }
    tx.commit()?;
    Ok((inserted != 0).then_some(token))
}

fn complete_capture(
    store: &Store,
    conn: &Connection,
    token: &Token,
    completion: &Completion,
) -> Result<(), Error> {
    if !matches!(completion.outcome, "succeeded" | "zero" | "error") {
        return Err(Error::Invalid("debug_outcome"));
    }
    let at = now();
    reap(conn, at)?;
    if let Some(mut stored) = load_capture(conn, &token.id)? {
        if stored.token.execution_node == token.execution_node
            && stored.token.revision == token.revision
        {
            if current(store, conn, &stored.capture, at).is_err() {
                conn.execute("DELETE FROM learning_debug WHERE id=?1", [&token.id])?;
            } else {
                stored.capture.counts.raw_proposals = completion.raw_proposals;
                stored.capture.counts.accepted_proposals = completion.accepted_proposals;
                stored.capture.counts.filtered_proposals = completion
                    .raw_proposals
                    .zip(completion.accepted_proposals)
                    .map(|(raw, accepted)| raw.saturating_sub(accepted));
                let body = json(&stored.capture)?;
                conn.execute(
                    "UPDATE learning_debug SET outcome=?1,body=?2,bytes=?3
                     WHERE id=?4 AND execution_node=?5 AND revision=?6 AND expires_at>?7",
                    params![
                        completion.outcome,
                        body,
                        body.len() as i64,
                        token.id,
                        token.execution_node,
                        token.revision,
                        at
                    ],
                )?;
            }
        }
    }
    reap(conn, at)?;
    Ok(())
}

pub(super) fn complete_in(
    store: &Store,
    tx: &Transaction<'_>,
    token: &Token,
    completion: &Completion,
) -> Result<(), Error> {
    // Diagnostic UPDATE/reaping must never roll back the canonical usage edit.
    tx.execute_batch("SAVEPOINT learning_debug_completion")?;
    match complete_capture(store, tx, token, completion) {
        Ok(()) => tx.execute_batch("RELEASE learning_debug_completion")?,
        Err(error) => {
            // If SQLite aborted the whole transaction (e.g. RAISE(ROLLBACK)),
            // this rollback/release fails too. Propagate that failure so usage
            // cannot be acknowledged as committed.
            tx.execute_batch(
                "ROLLBACK TO learning_debug_completion; RELEASE learning_debug_completion",
            )?;
            report_completion(Err(error));
        }
    }
    Ok(())
}

// Sole standalone path: the blocking insertion returned after the run's
// accounting snapshot. No retry, new row, expiry renewal or model work.
pub(crate) fn complete_late(store: &Store, token: &Token, completion: &Completion) {
    report_completion(complete(store, token, completion));
}

fn report_completion(result: Result<(), Error>) {
    if let Err(error) = result {
        tracing::debug!(code = error.code(), "学习输入诊断终态未写入");
    }
}

fn complete(store: &Store, token: &Token, completion: &Completion) -> Result<(), Error> {
    let mut conn = knowledge::open_uncontended(store)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    complete_capture(store, &tx, token, completion)?;
    tx.commit()?;
    Ok(())
}

pub(crate) fn read(store: &Store, id: &str) -> Result<View, Error> {
    let mut conn = knowledge::open(store)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let at = now();
    let stored = load_capture(&tx, id)?;
    reap(&tx, at)?;
    let mut accepted = None;
    let result = match stored {
        None => View::unavailable(id, "not_recorded"),
        Some(stored) if stored.expires_at <= at => View::unavailable(id, "expired"),
        Some(stored) => {
            if current(store, &tx, &stored.capture, at).is_err() {
                tx.execute("DELETE FROM learning_debug WHERE id=?1", [id])?;
                View::unavailable(id, "source_revoked")
            } else {
                accepted = Some(stored.capture.clone());
                view(stored)
            }
        }
    };
    tx.commit()?;
    #[cfg(test)]
    tests::after_snapshot();
    if let Some(capture) = accepted {
        let fresh = knowledge::open(store)?;
        if current(store, &fresh, &capture, now()).is_err() {
            fresh.execute("DELETE FROM learning_debug WHERE id=?1", [id])?;
            return Ok(View::unavailable(id, "source_revoked"));
        }
        let available: bool = fresh.query_row(
            "SELECT EXISTS(SELECT 1 FROM learning_debug
             WHERE id=?1 AND execution_node=?2 AND revision=?3 AND expires_at>?4)",
            params![id, result.execution_node, result.revision, now()],
            |row| row.get(0),
        )?;
        if !available {
            return Ok(View::unavailable(id, "not_recorded"));
        }
    }
    Ok(result)
}

pub(crate) fn discard(
    store: &Store,
    id: &str,
    execution_node: &str,
    revision: u64,
    valid: &dyn Fn() -> bool,
) -> Result<View, Error> {
    if !valid() {
        return Err(Error::Revoked);
    }
    let mut conn = knowledge::open(store)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    reap(&tx, now())?;
    if let Some(stored) = load_capture(&tx, id)? {
        if stored.token.execution_node != execution_node {
            return Err(Error::Revoked);
        }
        if stored.token.revision != revision {
            return Err(Error::Conflict(stored.token.revision));
        }
        tx.execute(
            "DELETE FROM learning_debug WHERE id=?1 AND execution_node=?2 AND revision=?3",
            params![id, execution_node, revision],
        )?;
    }
    if !valid() {
        return Err(Error::Revoked);
    }
    tx.commit()?;
    Ok(View::unavailable(id, "discarded"))
}

pub(crate) fn cleanup(store: &Store) -> Result<(), Error> {
    let mut conn = knowledge::open_uncontended(store)?;
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let at = now();
    reap(&tx, at)?;
    let ids = {
        let mut statement = tx.prepare("SELECT id FROM learning_debug LIMIT ?1")?;
        let rows = statement.query_map([MAX_CAPTURES as i64], |row| row.get::<_, String>(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    for id in ids {
        if load_capture(&tx, &id)?
            .is_some_and(|stored| current(store, &tx, &stored.capture, at).is_err())
        {
            tx.execute("DELETE FROM learning_debug WHERE id=?1", [id])?;
        }
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
#[path = "debug/tests.rs"]
mod tests;
