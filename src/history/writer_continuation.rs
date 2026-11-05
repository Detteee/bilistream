use super::Writer;
use crate::history::continuation::{Continuation, RunIdentity, SessionIdentity};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;

fn read_identity(
    conn: &Connection,
    database: &Path,
    node: &str,
    boot: i64,
    seq: u64,
    run: u64,
) -> rusqlite::Result<Continuation> {
    if seq == 0 || seq > i64::MAX as u64 || run == 0 || run > i64::MAX as u64 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let session = conn
        .query_row(
            "SELECT id,eid,started_at,room,platform,channel_id,source_id FROM sessions
             WHERE node=?1 AND boot_id=?2 AND seq=?3 AND ended_at IS NULL AND pruned=0",
            params![node, boot, seq as i64],
            |row| {
                Ok(SessionIdentity {
                    id: row.get(0)?,
                    eid: row.get(1)?,
                    started_at: row.get(2)?,
                    room: row.get(3)?,
                    platform: row.get(4)?,
                    channel_id: row.get(5)?,
                    source_id: row.get(6)?,
                })
            },
        )
        .optional()?
        .ok_or(rusqlite::Error::InvalidQuery)?;
    let count: i64 = conn.query_row(
        "SELECT count(*) FROM runs WHERE session_id=?1 AND ended_at IS NULL",
        [session.id],
        |row| row.get(0),
    )?;
    if count != 1 {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let run = conn
        .query_row(
            "SELECT id,eid,run,started_at FROM runs WHERE session_id=?1 AND run=?2 AND ended_at IS NULL",
            params![session.id, run as i64],
            |row| {
                Ok(RunIdentity {
                    id: row.get(0)?,
                    eid: row.get(1)?,
                    number: row.get(2)?,
                    started_at: row.get(3)?,
                })
            },
        )
        .optional()?
        .ok_or(rusqlite::Error::InvalidQuery)?;
    Ok(Continuation {
        version: 1,
        database: database.to_path_buf(),
        node: node.to_string(),
        boot,
        seq,
        session,
        run,
    })
}

impl Writer {
    #[cfg(any(target_os = "linux", test))]
    pub(crate) fn prepare_continuation(
        &self,
        database: &Path,
        seq: u64,
        run: u64,
    ) -> rusqlite::Result<Continuation> {
        let identity = read_identity(&self.conn, database, &self.node, self.boot_id, seq, run)?;
        if self.sessions.get(&seq) != Some(&identity.session.id)
            || self.runs.get(&(seq, run)) != Some(&identity.run.id)
            || self.open_session != Some(identity.session.id)
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok(identity)
    }

    /// Only the replacement invokes this, after native media adoption proves
    /// the process identity. Preserve opaque row/eid identities and rebind just
    /// its current writer boot; every other old row keeps ordinary crash cleanup.
    pub(crate) fn adopt_continuation(
        &mut self,
        database: &Path,
        expected: &Continuation,
    ) -> rusqlite::Result<()> {
        if expected.version != 1
            || expected.database != database
            || expected.node != self.node
            || expected.boot == self.boot_id
            || self.open_session.is_some()
            || !self.sessions.is_empty()
            || !self.runs.is_empty()
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let current = read_identity(
            &tx,
            database,
            &self.node,
            expected.boot,
            expected.seq,
            expected.run.number,
        )?;
        if &current != expected {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let changed = tx.execute(
            "UPDATE sessions SET boot_id=?1 WHERE id=?2 AND node=?3 AND boot_id=?4
             AND seq=?5 AND ended_at IS NULL AND pruned=0",
            params![
                self.boot_id,
                expected.session.id,
                self.node,
                expected.boot,
                expected.seq as i64,
            ],
        )?;
        if changed != 1 {
            return Err(rusqlite::Error::InvalidQuery);
        }
        tx.commit()?;
        self.sessions.insert(expected.seq, expected.session.id);
        self.runs
            .insert((expected.seq, expected.run.number), expected.run.id);
        self.open_session = Some(expected.session.id);
        Ok(())
    }
}
