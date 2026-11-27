//! The single writer (design §5.3): maps events to rows, one transaction per
//! batch. Runs on its own OS thread; tests drive it directly.

use super::event::{BiliLiveRecord, BiliSummaryPhase, EndReason, Event, EventKind, Severity};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

static EXPIRED_SAMPLES: AtomicU64 = AtomicU64::new(0);
const PENDING_LIFECYCLE_EVENTS: usize = 64;
const PENDING_LIFECYCLE_BYTES: usize = 128 * 1024;

pub(crate) fn expired_samples() -> u64 {
    EXPIRED_SAMPLES.load(Ordering::Relaxed)
}

#[path = "writer_continuation.rs"]
mod continuation;
#[cfg(test)]
#[path = "pause_lifecycle_tests.rs"]
mod pause_lifecycle_tests;

#[derive(Clone, Default)]
struct LifecycleSnapshot {
    process: Option<Arc<Event>>,
    session: Option<Arc<Event>>,
    live_key: Option<Arc<Event>>,
    run: Option<Arc<Event>>,
    bili: Option<Arc<Event>>,
    incomplete: bool,
}

impl LifecycleSnapshot {
    fn session_seq(&self) -> Option<u64> {
        match &self.session.as_ref()?.kind {
            EventKind::SessionStarted { seq, .. } => Some(*seq),
            _ => None,
        }
    }

    fn run_identity(&self) -> Option<(u64, u64)> {
        match &self.run.as_ref()?.kind {
            EventKind::FfmpegStarted { seq, run } => Some((*seq, *run)),
            _ => None,
        }
    }

    fn events(&self) -> Vec<Arc<Event>> {
        [
            &self.process,
            &self.session,
            &self.live_key,
            &self.run,
            &self.bili,
        ]
        .into_iter()
        .filter_map(|event| event.as_ref().cloned())
        .collect()
    }

    fn observe(&mut self, event: Arc<Event>) {
        match &event.kind {
            EventKind::ProcessStarted { .. } => self.process = Some(event),
            EventKind::SessionStarted { .. } => {
                self.session = Some(event);
                self.live_key = None;
                self.run = None;
                self.incomplete = false;
            }
            EventKind::SessionLiveKey { seq, .. } if Some(*seq) == self.session_seq() => {
                self.live_key = Some(event);
            }
            EventKind::SessionEnded { seq, .. } if Some(*seq) == self.session_seq() => {
                self.session = None;
                self.live_key = None;
                self.run = None;
            }
            EventKind::FfmpegStarted { seq, .. } if Some(*seq) == self.session_seq() => {
                self.run = Some(event);
            }
            EventKind::FfmpegExited { seq, run, .. }
                if Some((*seq, *run)) == self.run_identity() =>
            {
                self.run = None;
            }
            EventKind::BiliLiveState { .. } => self.bili = Some(event),
            _ => {}
        }
    }
}

fn lifecycle_bytes(event: &Event) -> Option<usize> {
    let optional = |value: &Option<String>| value.as_ref().map_or(0, String::capacity);
    let strings = match &event.kind {
        EventKind::ProcessStarted { .. }
        | EventKind::SessionEnded { .. }
        | EventKind::FfmpegStarted { .. }
        | EventKind::FfmpegStuck { .. } => 0,
        EventKind::SessionStarted {
            channel_id,
            channel_name,
            title,
            live_key,
            source_id,
            ..
        } => {
            channel_id.capacity()
                + channel_name.capacity()
                + optional(title)
                + optional(live_key)
                + optional(source_id)
        }
        EventKind::SessionLiveKey { live_key, .. }
        | EventKind::BiliLiveStarted { live_key, .. }
        | EventKind::BiliLiveStopped { live_key, .. }
        | EventKind::BiliLiveSummary { live_key, .. }
        | EventKind::BiliLiveSkipped { live_key } => live_key.capacity(),
        EventKind::FfmpegExited { diagnostic, .. } => optional(diagnostic),
        EventKind::BiliLiveState { record } => {
            record.live_key.capacity()
                + record.started_by.capacity()
                + optional(&record.summary_node)
        }
        _ => return None,
    };
    Some(std::mem::size_of::<Event>() + strings)
}

#[derive(Clone, Copy)]
struct LifecycleIdentity {
    sequence: Option<u64>,
    run: Option<(u64, u64)>,
}

pub(crate) struct Writer {
    pub(crate) conn: Connection,
    pub(crate) node: String,
    pub(crate) boot_id: i64,
    counter: u64,
    /// seq → sessions.id for this boot.
    sessions: HashMap<u64, i64>,
    /// (seq, run) → runs.id
    runs: HashMap<(u64, u64), i64>,
    /// The most recently started session that is still open. The writer
    /// heartbeat advances its `last_seen_at` (and its runs') between samples.
    open_session: Option<i64>,
    /// Verbatim secrets (`bili_rtmp_key`, rtmp query) scrubbed from text.
    secrets: Vec<String>,
    /// (cut, room) → the row recorded for the current Bilibili 警告/切断.
    violations: HashMap<(bool, u64), ViolationRow>,
    /// (cut, room) → the mask/dialog leader still open for a partner refine.
    pairs: HashMap<(bool, u64), ViolationRow>,
    lifecycle: LifecycleSnapshot,
    pending_lifecycle: Vec<Arc<Event>>,
    reconcile_lifecycle: Option<LifecycleIdentity>,
}

/// Bilibili may send CUT_OFF, CUT_OFF_V2 or both for one cut, and repeat a
/// WARNING. Frames of the same kind for the same room within this many
/// seconds of the first recorded one are the same event: one row, upgraded
/// in place to the most detailed reason (`rank`), never downgraded.
pub(crate) const VIOLATION_WINDOW_SECS: i64 = 60;

#[derive(Clone)]
struct ViolationRow {
    id: i64,
    at: i64,
    rank: u8,
    detail: String,
}

/// One row for the `events` table.
///
/// Grouped instead of seven positional parameters: `kind`, `title` and `detail`
/// are adjacent `&str`s, so a caller could transpose them without the compiler
/// noticing. `record_event` destructures it on entry, so the SQL stays readable.
struct EventRecord<'a> {
    at: i64,
    kind: &'a str,
    subject: Option<&'a str>,
    severity: Severity,
    title: &'a str,
    detail: &'a str,
    sid: Option<i64>,
}

impl Writer {
    pub(crate) fn new(conn: Connection, node: &str, boot_id: i64) -> Self {
        Self {
            conn,
            node: node.to_string(),
            boot_id,
            counter: 0,
            sessions: HashMap::new(),
            runs: HashMap::new(),
            open_session: None,
            secrets: Vec::new(),
            violations: HashMap::new(),
            pairs: HashMap::new(),
            lifecycle: LifecycleSnapshot::default(),
            pending_lifecycle: Vec::new(),
            reconcile_lifecycle: None,
        }
    }

    pub(crate) fn set_secrets(&mut self, secrets: Vec<String>) {
        self.secrets = secrets.into_iter().filter(|s| s.len() >= 4).collect();
    }

    /// Every row these maps point at was deleted. A later event must open a
    /// fresh session instead of referencing a row that no longer exists.
    pub(crate) fn forget(&mut self) {
        self.sessions.clear();
        self.runs.clear();
        self.open_session = None;
        self.violations.clear();
        self.pairs.clear();
        self.lifecycle = LifecycleSnapshot::default();
        self.pending_lifecycle.clear();
        self.reconcile_lifecycle = None;
    }

    pub(crate) fn has_pending_lifecycle(&self) -> bool {
        !self.pending_lifecycle.is_empty() || self.reconcile_lifecycle.is_some()
    }

    pub(crate) fn defer<'a>(&mut self, events: impl IntoIterator<Item = &'a Event>) -> usize {
        let mut dropped = 0;
        for event in events {
            let Some(bytes) = lifecycle_bytes(event) else {
                dropped += 1;
                continue;
            };
            if bytes > PENDING_LIFECYCLE_BYTES / 8 {
                dropped += 1;
                self.lifecycle.incomplete = true;
                self.lifecycle.session = None;
                self.lifecycle.run = None;
                self.lifecycle.live_key = None;
            } else {
                let event = Arc::new(event.clone());
                self.lifecycle.observe(Arc::clone(&event));
                self.pending_lifecycle.push(event);
            }
            let snapshot = self.lifecycle.events();
            let retained_bytes: usize = self
                .pending_lifecycle
                .iter()
                .chain(&snapshot)
                .filter_map(|event| lifecycle_bytes(event))
                .sum();
            if self.pending_lifecycle.len() > PENDING_LIFECYCLE_EVENTS
                || retained_bytes > PENDING_LIFECYCLE_BYTES
                || self.lifecycle.incomplete
            {
                dropped += self
                    .pending_lifecycle
                    .iter()
                    .filter(|event| !snapshot.iter().any(|kept| Arc::ptr_eq(event, kept)))
                    .count();
                self.pending_lifecycle = snapshot;
                self.reconcile_lifecycle = Some(LifecycleIdentity {
                    sequence: self.lifecycle.session_seq(),
                    run: self.lifecycle.run_identity(),
                });
            }
        }
        dropped
    }

    pub(crate) fn seed_lifecycle(&mut self) -> rusqlite::Result<()> {
        let Some(session) = self.open_session else {
            return Ok(());
        };
        let event = self.conn.query_row(
            "SELECT seq,platform,channel_id,channel_name,title,live_key,source_id,area_v2,room,started_at
             FROM sessions WHERE id=?1 AND ended_at IS NULL",
            [session],
            |row| Ok(Event {
                at: row.get(9)?,
                kind: EventKind::SessionStarted {
                    seq: row.get(0)?,
                    platform: match row.get::<_, String>(1)?.as_str() {
                        "TW" => "TW", "NC" => "NC", _ => "YT",
                    },
                    channel_id: row.get(2)?, channel_name: row.get(3)?, title: row.get(4)?,
                    live_key: row.get(5)?, source_id: row.get(6)?, area_v2: row.get(7)?,
                    room: row.get::<_, Option<u64>>(8)?.unwrap_or(0),
                },
            }),
        )?;
        let sequence = match &event.kind {
            EventKind::SessionStarted { seq, .. } => *seq,
            _ => 0,
        };
        self.lifecycle.observe(Arc::new(event));
        let run = self
            .conn
            .query_row(
                "SELECT run,started_at FROM runs WHERE session_id=?1 AND ended_at IS NULL
             ORDER BY started_at DESC,id DESC LIMIT 1",
                [session],
                |row| {
                    Ok(Event {
                        at: row.get(1)?,
                        kind: EventKind::FfmpegStarted {
                            seq: sequence,
                            run: row.get(0)?,
                        },
                    })
                },
            )
            .optional()?;
        if let Some(run) = run {
            self.lifecycle.observe(Arc::new(run));
        }
        Ok(())
    }

    fn reconcile(
        &mut self,
        sequence: Option<u64>,
        run: Option<(u64, u64)>,
    ) -> rusqlite::Result<()> {
        let session_id = sequence.and_then(|seq| self.sessions.get(&seq).copied());
        let run_id = run.and_then(|identity| self.runs.get(&identity).copied());
        self.conn.execute(
            "UPDATE runs SET ended_at=last_seen_at WHERE ended_at IS NULL
             AND session_id IN (SELECT id FROM sessions WHERE node=?1 AND boot_id=?2)
             AND (?3 IS NULL OR id<>?3)",
            params![self.node, self.boot_id, run_id],
        )?;
        self.conn.execute(
            "UPDATE sessions SET ended_at=last_seen_at,end_reason='aborted'
             WHERE node=?1 AND boot_id=?2 AND ended_at IS NULL AND (?3 IS NULL OR id<>?3)",
            params![self.node, self.boot_id, session_id],
        )?;
        self.sessions.retain(|seq, _| Some(*seq) == sequence);
        self.runs.retain(|identity, _| Some(*identity) == run);
        self.open_session = session_id;
        Ok(())
    }

    /// Replaces verbatim secrets before any TEXT is bound (design §5.7).
    pub(crate) fn scrub(&self, text: &str) -> String {
        let mut out = text.to_string();
        for secret in &self.secrets {
            if out.contains(secret.as_str()) {
                out = out.replace(secret.as_str(), "[已隐藏]");
            }
        }
        crate::logging::safe_text(&out, 240)
    }

    fn eid(&mut self) -> String {
        self.counter += 1;
        format!("{}:{:x}:{}", self.node, self.boot_id, self.counter)
    }

    /// One transaction for the whole batch, including writer-side identity
    /// maps. A failed write must not leave a run counter or a cached row id
    /// referring to a row that SQLite rolled back.
    #[cfg(test)]
    pub(crate) fn commit(&mut self, batch: &[Event]) -> rusqlite::Result<usize> {
        self.commit_refs(batch.iter())
    }

    pub(crate) fn commit_refs<'a>(
        &mut self,
        batch: impl IntoIterator<Item = &'a Event>,
    ) -> rusqlite::Result<usize> {
        let batch: Vec<_> = batch.into_iter().collect();
        if self.lifecycle.incomplete
            && !batch.iter().any(|event| {
                matches!(event.kind, EventKind::SessionStarted { .. })
                    && lifecycle_bytes(event)
                        .is_some_and(|bytes| bytes <= PENDING_LIFECYCLE_BYTES / 8)
            })
        {
            return Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_ABORT),
                Some("统计缺少当前转播记录，等待下一次开播".into()),
            ));
        }
        self.conn.execute_batch("BEGIN IMMEDIATE")?;
        let saved_sessions = self.sessions.clone();
        let saved_runs = self.runs.clone();
        let saved_open = self.open_session;
        let saved_counter = self.counter;
        let saved_violations = self.violations.clone();
        let saved_pairs = self.pairs.clone();
        let saved_lifecycle = self.lifecycle.clone();
        let pending = self.pending_lifecycle.clone();
        let result = (|| {
            if let Some(identity) = self.reconcile_lifecycle {
                self.reconcile(identity.sequence, identity.run)?;
            }
            for event in &pending {
                let recorded = match &event.kind {
                    EventKind::SessionStarted { seq, .. } => self.sessions.contains_key(seq),
                    EventKind::FfmpegStarted { seq, run } => self.runs.contains_key(&(*seq, *run)),
                    EventKind::ProcessStarted { .. } => self.conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM boots WHERE boot_id=?1)",
                        [self.boot_id],
                        |row| row.get(0),
                    )?,
                    _ => false,
                };
                if !recorded {
                    self.apply(event)?;
                }
            }
            for event in &batch {
                self.apply(event)?;
            }
            self.conn.execute_batch("COMMIT")
        })();
        match result {
            Ok(()) => {
                self.pending_lifecycle.clear();
                self.reconcile_lifecycle = None;
                Ok(pending.len() + batch.len())
            }
            Err(error) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                self.sessions = saved_sessions;
                self.runs = saved_runs;
                self.open_session = saved_open;
                self.counter = saved_counter;
                self.violations = saved_violations;
                self.pairs = saved_pairs;
                self.lifecycle = saved_lifecycle;
                Err(error)
            }
        }
    }

    fn session_row(&self, seq: u64) -> Option<i64> {
        self.sessions.get(&seq).copied()
    }

    /// One mask/dialog incident. A more detailed partner rewrites the leader's
    /// row; a title or a repeat does not open another. A cut partner turns the
    /// warning row into a cut. With no leader still in the window, the reason
    /// is kept as its own row.
    fn refine_pair(
        &mut self,
        at: i64,
        cut: bool,
        room: u64,
        msg: &str,
        rank: u8,
        kind: &str,
        seq: Option<u64>,
    ) -> rusqlite::Result<()> {
        let detail = self.scrub(msg);
        let open = |prev: &ViolationRow| (prev.at..=prev.at + VIOLATION_WINDOW_SECS).contains(&at);
        let mut keys = vec![(cut, room)];
        if cut {
            keys.push((false, room));
        }
        for key in keys {
            let Some(prev) = self.pairs.get(&key).cloned().filter(open) else {
                continue;
            };
            let prev_cut = key.0;
            let improves = (rank, cut) > (prev.rank, prev_cut)
                || (rank == prev.rank
                    && cut == prev_cut
                    && super::is_stock_detail(&prev.detail)
                    && !super::is_stock_detail(&detail));
            if !improves {
                return Ok(());
            }
            let changed = if cut && !prev_cut {
                self.conn.execute(
                    "UPDATE events SET detail=?2, kind=?3, title=?4, severity=?5 WHERE id=?1",
                    params![
                        prev.id,
                        detail,
                        "bili.cut_off",
                        "B站 切断直播",
                        Severity::Error.as_str()
                    ],
                )?
            } else {
                self.conn.execute(
                    "UPDATE events SET detail=?2 WHERE id=?1 AND kind=?3",
                    params![prev.id, detail, kind],
                )?
            };
            if changed == 0 {
                break;
            }
            self.pairs.remove(&key);
            self.pairs.insert(
                (cut, room),
                ViolationRow {
                    id: prev.id,
                    at: prev.at,
                    rank,
                    detail,
                },
            );
            return Ok(());
        }
        if !cut && self.pairs.get(&(true, room)).is_some_and(|prev| open(prev)) {
            return Ok(());
        }
        self.record_event(EventRecord {
            at,
            kind,
            subject: Some(&room.to_string()),
            severity: if cut { Severity::Error } else { Severity::Warn },
            title: if cut {
                "B站 切断直播"
            } else {
                "B站 房间警告"
            },
            detail: msg,
            sid: seq.and_then(|s| self.session_row(s)),
        })?;
        self.pairs.insert(
            (cut, room),
            ViolationRow {
                id: self.conn.last_insert_rowid(),
                at,
                rank,
                detail: self.scrub(msg),
            },
        );
        Ok(())
    }

    fn captured_session(&self, seq: u64, room: u64, at: i64) -> rusqlite::Result<Option<i64>> {
        self.conn
            .query_row(
                "SELECT id FROM sessions WHERE node=?1 AND boot_id=?2 AND seq=?3 AND room=?4
             AND started_at<=?5 AND (ended_at IS NULL OR ended_at>=?5)",
                params![
                    self.node,
                    self.boot_id,
                    seq as i64,
                    room.min(i64::MAX as u64) as i64,
                    at
                ],
                |r| r.get(0),
            )
            .optional()
    }

    fn record_event(&mut self, record: EventRecord<'_>) -> rusqlite::Result<()> {
        let EventRecord {
            at,
            kind,
            subject,
            severity,
            title,
            detail,
            sid,
        } = record;
        let eid = self.eid();
        self.conn.execute(
            "INSERT INTO events(eid,at,node,kind,subject,severity,title,detail,session_id)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
            params![
                eid,
                at,
                self.node,
                kind,
                subject.map(|s| self.scrub(s)),
                severity.as_str(),
                self.scrub(title),
                self.scrub(detail),
                sid
            ],
        )?;
        Ok(())
    }

    pub(crate) fn apply(&mut self, event: &Event) -> rusqlite::Result<()> {
        let at = event.at as i64;
        match &event.kind {
            EventKind::BroadcastStarted { .. } | EventKind::BroadcastEnded { .. } => {}
            EventKind::ProcessStarted { version } => {
                self.conn.execute(
                    "INSERT OR REPLACE INTO boots (boot_id, node, started_at, last_seen_at, version) VALUES (?1,?2,?3,?3,?4)",
                    params![self.boot_id, self.node, at, version],
                )?;
                crash_sweep(&self.conn, &self.node, self.boot_id)?;
                super::ai_usage::process_started(
                    &self.conn,
                    &self.node,
                    at,
                    crate::ai_usage::meter_boot(),
                )?;
            }
            EventKind::AiUsageStarted(started) => {
                super::ai_usage::record_started(&self.conn, &self.node, started, |text| {
                    self.scrub(text)
                })?;
            }
            EventKind::AiUsageFinished(finished) => {
                super::ai_usage::record_finished(&self.conn, &self.node, finished, |text| {
                    self.scrub(text)
                })?;
            }
            EventKind::BiliDanmakuFailed {
                origin,
                state,
                diagnostic,
                http_attempts,
                accepted,
                observed,
                cancelled,
            } => {
                let detail = format!(
                    "{origin} / {state}；{}；依据 {}；请求 {http_attempts} 次；已接受 {accepted} 条；已观察 {observed} 条{}{}{}",
                    diagnostic, diagnostic.basis.label(),
                    diagnostic.api_code.map(|code| format!("；接口码 {code}")).unwrap_or_default(),
                    diagnostic.http_status.map(|status| format!("；HTTP {status}")).unwrap_or_default(),
                    if *cancelled { "；后续发送已取消" } else { "" },
                );
                self.record_event(EventRecord {
                    at,
                    kind: "bili.danmaku_failed",
                    subject: None,
                    severity: Severity::Warn,
                    title: "弹幕发送未完成",
                    detail: &detail,
                    sid: None,
                })?;
            }
            EventKind::SessionStarted {
                seq,
                platform,
                channel_id,
                channel_name,
                title,
                live_key,
                source_id,
                area_v2,
                room,
            } => {
                let eid = self.eid();
                let platform = match *platform {
                    "YT" | "TW" | "NC" => *platform,
                    _ => "YT",
                };
                let previous: i64 = self.conn.query_row(
                    "SELECT max(coalesce((SELECT cast(value AS INTEGER) FROM meta WHERE key='session_id_highwater'),0),coalesce((SELECT max(id) FROM sessions),0))",
                    [], |r| r.get(0),
                )?;
                let id = previous
                    .checked_add(1)
                    .ok_or(rusqlite::Error::InvalidQuery)?;
                self.conn.execute(
                    "INSERT INTO sessions (eid,node,boot_id,seq,platform,channel_id,channel_name,title,started_at,last_seen_at,live_key,area_v2,room,source_id,id)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?9,?10,?11,?12,?13,?14)",
                    params![
                        eid,
                        self.node,
                        self.boot_id,
                        *seq as i64,
                        platform,
                        self.scrub(channel_id),
                        self.scrub(channel_name),
                        title.as_deref().map(|t| self.scrub(t)),
                        at,
                        live_key,
                        area_v2.map(|v| v.min(i64::MAX as u64) as i64),
                        (*room).min(i64::MAX as u64) as i64,
                        source_id.as_deref().and_then(|id| {
                            let clean = self.scrub(id);
                            super::source_stream_id(&clean)
                        }),
                        id,
                    ],
                )?;
                self.conn.execute(
                    "INSERT INTO meta(key,value) VALUES ('session_id_highwater',?1) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                    [id.to_string()],
                )?;
                self.sessions.insert(*seq, id);
                self.open_session = Some(id);
            }
            EventKind::SessionLiveKey { seq, live_key } => {
                // GetInfo may finish after this session closes or another
                // session starts. The captured boot/sequence is authoritative.
                self.conn.execute(
                    "UPDATE sessions SET live_key=?4 WHERE node=?1 AND boot_id=?2 AND seq=?3 AND live_key IS NULL AND pruned=0",
                    params![self.node, self.boot_id, *seq as i64, live_key],
                )?;
            }
            EventKind::SessionEnded { seq, reason } => {
                if let Some(id) = self.sessions.remove(seq) {
                    close_session(&self.conn, id, at, *reason)?;
                    self.runs.retain(|(run_seq, _), _| run_seq != seq);
                    if self.open_session == Some(id) {
                        self.open_session = None;
                    }
                }
            }
            EventKind::FfmpegStarted { seq, run } => {
                if let Some(sid) = self.session_row(*seq) {
                    let eid = self.eid();
                    self.conn.execute(
                        "INSERT INTO runs (eid,session_id,run,started_at,last_seen_at) VALUES (?1,?2,?3,?4,?4)",
                        params![eid, sid, *run as i64, at],
                    )?;
                    let rid = self.conn.last_insert_rowid();
                    self.runs.insert((*seq, *run), rid);
                    self.conn.execute(
                        "UPDATE sessions SET runs=runs+1, last_seen_at=max(last_seen_at,?2) WHERE id=?1",
                        params![sid, at],
                    )?;
                }
            }
            EventKind::FfmpegExited {
                seq,
                run,
                code,
                success,
                counted_failure,
                diagnostic,
            } => {
                if let Some(rid) = self.runs.remove(&(*seq, *run)) {
                    self.conn.execute(
                        "UPDATE runs SET ended_at=?2, last_seen_at=?2, exit_code=?3, success=?4, counted_failure=?5, diagnostic=?6 WHERE id=?1",
                        params![rid, at, code, *success, *counted_failure, diagnostic.as_deref().map(|d| self.scrub(d))],
                    )?;
                    if let Some(sid) = self.session_row(*seq) {
                        self.conn.execute(
                            "UPDATE sessions SET failures=failures+?2, last_seen_at=max(last_seen_at,?3) WHERE id=?1",
                            params![sid, *counted_failure as i64, at],
                        )?;
                    }
                }
            }
            EventKind::StatsSample {
                seq,
                bitrate_kbps,
                fps,
                speed,
            } => {
                let Some(id) = self.session_row(*seq) else {
                    return Ok(());
                };
                let sid = Some(id);
                let (min, mean, max) = *bitrate_kbps;
                self.sample(1, at, sid, min as f64, max as f64, mean as f64)?;
                if let Some(fps) = fps {
                    self.sample(2, at, sid, *fps as f64, *fps as f64, *fps as f64)?;
                }
                if let Some(speed) = speed {
                    self.sample(3, at, sid, *speed as f64, *speed as f64, *speed as f64)?;
                }
                if let Some(sid) = sid {
                    self.conn.execute(
                        "UPDATE sessions SET last_seen_at=max(last_seen_at,?2) WHERE id=?1",
                        params![sid, at],
                    )?;
                    self.conn.execute(
                        "UPDATE runs SET last_seen_at=max(last_seen_at,?2) WHERE session_id=?1 AND ended_at IS NULL",
                        params![sid, at],
                    )?;
                }
                self.bump_boot(at)?;
            }
            EventKind::BiliCounts {
                seq,
                room,
                online,
                watched,
            } => {
                let Some(id) = self.captured_session(*seq, *room, at)? else {
                    return Ok(());
                };
                let sid = Some(id);
                if let Some(v) = online {
                    let v = *v as f64;
                    self.sample(10, at, sid, v, v, v)?;
                }
                if let Some(v) = watched {
                    let value = *v as f64;
                    self.sample(11, at, sid, value, value, value)?;
                    self.conn.execute(
                        "UPDATE sessions SET watched_count=?2,watched_at=?3 WHERE id=?1 AND (watched_at IS NULL OR watched_at<=?3)",
                        params![id,(*v).min(i64::MAX as u64) as i64,at],
                    )?;
                }
            }
            EventKind::BiliLiveState { record } => {
                self.persist_live_record(record)?;
            }
            EventKind::BiliLiveStarted { live_key, room } => {
                self.conn.execute(
                    "INSERT INTO bili_lives (live_key,node,room,started_at) VALUES (?1,?2,?3,?4)
                     ON CONFLICT(live_key) DO UPDATE SET started_at=min(started_at, excluded.started_at)",
                    params![live_key, self.node, *room as i64, at],
                )?;
            }
            EventKind::BiliLiveStopped { live_key, room } => {
                self.conn.execute(
                    "INSERT INTO bili_lives (live_key,node,room,started_at,ended_at) VALUES (?1,?2,?3,?4,?4)
                     ON CONFLICT(live_key) DO UPDATE SET ended_at=coalesce(ended_at, excluded.ended_at)",
                    params![live_key, self.node, *room as i64, at],
                )?;
            }
            EventKind::BiliLiveSummary { live_key, totals } => {
                self.conn.execute(
                    "INSERT OR IGNORE INTO bili_lives (live_key,node,room,started_at) VALUES (?1,?2,0,?3)",
                    params![live_key, self.node, at],
                )?;
                match totals {
                    Some(t) => self.conn.execute(
                        "UPDATE bili_lives SET summary_phase='done', live_time_secs=?2, add_fans=?3, danmu_num=?4,
                         watched_count=?5, new_fans_club=?6, max_online=?7 WHERE live_key=?1",
                        params![live_key, t.live_time_secs, t.add_fans, t.danmu_num, t.watched_count, t.new_fans_club, t.max_online],
                    )?,
                    None => self.conn.execute(
                        "UPDATE bili_lives SET summary_phase='failed', live_time_secs=NULL, add_fans=NULL, danmu_num=NULL,
                         watched_count=NULL, new_fans_club=NULL, max_online=NULL WHERE live_key=?1 AND summary_phase<>'done'",
                        params![live_key],
                    )?,
                };
            }
            EventKind::BiliLiveSkipped { live_key } => {
                self.conn.execute(
                    "UPDATE bili_lives SET summary_phase='skipped' WHERE live_key=?1 AND summary_phase='pending'",
                    params![live_key],
                )?;
            }
            EventKind::NotifySent {
                key,
                dedup,
                phase,
                mode,
                ok,
                code,
                trace_id,
                test,
                suppressed,
                undelivered,
            } => {
                let eid = self.eid();
                self.conn.execute(
                    "INSERT INTO notify_sends (eid,at,node,event_key,phase,ok,code,suppressed,undelivered,dedup_key,mode,trace_id,test) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
                    params![eid, at, self.node, self.scrub(key), phase, *ok, code, suppressed, undelivered, self.scrub(dedup), mode, trace_id.as_deref().map(|t| self.scrub(t)), *test],
                )?;
            }
            EventKind::FfmpegStuck { seq, run, reason } => {
                let found: Option<(i64, i64)> = self
                    .conn
                    .query_row(
                        "SELECT r.id,s.id FROM runs r JOIN sessions s ON s.id=r.session_id
                     WHERE s.node=?1 AND s.boot_id=?2 AND s.seq=?3 AND r.run=?4",
                        params![self.node, self.boot_id, *seq as i64, *run as i64],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .optional()?;
                if let Some((rid, sid)) = found {
                    let changed = self.conn.execute(
                        "UPDATE runs SET stuck_reason=?2 WHERE id=?1 AND (stuck_reason IS NULL OR (stuck_reason='idle_drain' AND ?2<>'idle_drain'))",
                        params![rid, self.scrub(reason)],
                    )?;
                    // idle_drain is the normal end-of-source buffer drain.
                    if changed > 0 && *reason != "idle_drain" {
                        self.conn
                            .execute("UPDATE sessions SET stuck=stuck+1 WHERE id=?1", [sid])?;
                        self.record_event(EventRecord {
                            at,
                            kind: "ffmpeg.stuck",
                            subject: None,
                            severity: Severity::Warn,
                            title: "推流进度停滞",
                            detail: reason,
                            sid: Some(sid),
                        })?;
                    }
                }
            }
            EventKind::BiliStartRestricted { detail } => {
                self.record_event(EventRecord {
                    at,
                    kind: "bili.start_restricted",
                    subject: None,
                    severity: Severity::Warn,
                    title: "B站 限制开播，已关闭监控",
                    detail,
                    sid: None,
                })?;
            }
            EventKind::BiliStartFailed { seq, error } => {
                self.record_event(EventRecord {
                    at,
                    kind: "bili.start_failed",
                    subject: None,
                    severity: Severity::Error,
                    title: "B站开播失败",
                    detail: error,
                    sid: seq.and_then(|s| self.session_row(s)),
                })?;
            }
            EventKind::BiliWarning {
                seq,
                room,
                msg,
                rank,
                merge,
                stop: _,
                pair,
            }
            | EventKind::BiliCutOff {
                seq,
                room,
                msg,
                rank,
                merge,
                pair,
            } => {
                let cut = matches!(&event.kind, EventKind::BiliCutOff { .. });
                // A stopping warning is a sub-kind: the session derives
                // `end_warning_stop` from it; a plain warning never does.
                let kind = if cut {
                    "bili.cut_off"
                } else if matches!(&event.kind, EventKind::BiliWarning { stop: true, .. }) {
                    "bili.warning.stop"
                } else {
                    "bili.warning"
                };
                let key = (cut, *room);
                if *pair == crate::events::VIOLATION_PAIR_REFINE {
                    return self.refine_pair(at, cut, *room, msg, *rank, kind, *seq);
                }
                // Only CUT_OFF/CUT_OFF_V2 merge, and a WARNING repeated
                // verbatim is dropped; every other frame keeps its own row.
                // A mask/dialog partner does not use this window: it refines
                // the leader above, and an unrelated frame still keeps its row.
                let window = self
                    .violations
                    .get(&key)
                    .filter(|_| *merge)
                    .filter(|prev| (prev.at..=prev.at + VIOLATION_WINDOW_SECS).contains(&at))
                    .cloned();
                if let Some(prev) = window {
                    let detail = self.scrub(msg);
                    if !cut {
                        if detail == prev.detail {
                            return Ok(());
                        }
                    } else if *rank > prev.rank {
                        // A more detailed frame for the same event.
                        let changed = self.conn.execute(
                            "UPDATE events SET detail=?2 WHERE id=?1 AND kind=?3",
                            params![prev.id, detail, kind],
                        )?;
                        if changed > 0 {
                            self.violations.insert(
                                key,
                                ViolationRow {
                                    rank: *rank,
                                    detail,
                                    ..prev
                                },
                            );
                            return Ok(());
                        }
                    } else if *rank < prev.rank || detail == prev.detail {
                        // Less detailed or a repeat: never a second row.
                        return Ok(());
                    }
                }
                self.record_event(EventRecord {
                    at,
                    kind,
                    subject: Some(&room.to_string()),
                    severity: if cut { Severity::Error } else { Severity::Warn },
                    title: if cut {
                        "B站 切断直播"
                    } else {
                        "B站 房间警告"
                    },
                    detail: msg,
                    sid: seq.and_then(|s| self.session_row(s)),
                })?;
                let id = self.conn.last_insert_rowid();
                let detail = self.scrub(msg);
                if *pair == crate::events::VIOLATION_PAIR_LEADER {
                    self.pairs.insert(
                        key,
                        ViolationRow {
                            id,
                            at,
                            rank: *rank,
                            detail: detail.clone(),
                        },
                    );
                }
                if !*merge {
                    return Ok(());
                }
                self.violations.insert(
                    key,
                    ViolationRow {
                        id,
                        at,
                        rank: *rank,
                        detail,
                    },
                );
            }
            EventKind::RoomLocked { room, until } => {
                self.record_event(EventRecord {
                    at,
                    kind: "bili.room_locked",
                    subject: Some(&room.to_string()),
                    severity: Severity::Error,
                    title: "B站直播间锁定",
                    detail: &format!("until={until}"),
                    sid: None,
                })?;
            }
            EventKind::NodeState {
                node_id,
                state,
                reason,
                initial,
                minority,
            } => {
                let previous: Option<(i64,String,String,bool)> = self.conn.query_row(
                    "SELECT id,state,reason,minority FROM node_segments WHERE observer=?1 AND subject=?2 AND ended_at IS NULL ORDER BY id DESC LIMIT 1",
                    params![self.node, node_id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)),
                ).optional()?;
                // A down node keeps the reason it went down for: two probes
                // (`heartbeat_timeout`, `api_unreachable`) describe one outage,
                // and alternating between them would open a segment per tick.
                let same = previous.as_ref().is_some_and(|(_, s, r, m)| {
                    s == state.as_str()
                        && (matches!(state, crate::events::NodeState::Down) || r == reason)
                        && *m == *minority
                }) && !*initial;
                if same {
                    self.conn.execute(
                        "UPDATE node_segments SET last_seen_at=max(last_seen_at,?2) WHERE id=?1",
                        params![previous.unwrap().0, at],
                    )?;
                } else {
                    self.conn.execute(
                        "UPDATE node_segments SET ended_at=CASE WHEN ?3 THEN last_seen_at ELSE max(started_at,?4) END WHERE observer=?1 AND subject=?2 AND ended_at IS NULL",
                        params![self.node,node_id,*initial,at],
                    )?;
                    let eid = self.eid();
                    self.conn.execute(
                        "INSERT INTO node_segments(eid,observer,subject,state,reason,started_at,last_seen_at,initial,minority) VALUES (?1,?2,?3,?4,?5,?6,?6,?7,?8)",
                        params![eid,self.node,self.scrub(node_id),state.as_str(),self.scrub(reason),at,*initial,*minority],
                    )?;
                    self.record_event(EventRecord {
                        at,
                        kind: "cluster.node_state",
                        subject: Some(node_id),
                        severity: if *initial
                            || *minority
                            || !matches!(
                                state,
                                crate::events::NodeState::Down | crate::events::NodeState::Degraded
                            ) {
                            Severity::Info
                        } else {
                            Severity::Warn
                        },
                        title: &format!("{node_id} · {}", state.as_str()),
                        detail: reason,
                        sid: None,
                    })?;
                }
            }
            EventKind::RecorderHeartbeat => {
                self.conn.execute("UPDATE node_segments SET last_seen_at=max(last_seen_at,?2) WHERE observer=?1 AND ended_at IS NULL",params![self.node,at])?;
            }
            EventKind::RecorderStopped => {
                self.conn.execute("UPDATE node_segments SET ended_at=last_seen_at WHERE observer=?1 AND ended_at IS NULL",[&self.node])?;
            }
            EventKind::OwnerChanged { from, to, failover } => {
                self.record_event(EventRecord {
                    at,
                    kind: "cluster.owner_changed",
                    subject: to.as_deref(),
                    severity: if *failover {
                        Severity::Warn
                    } else {
                        Severity::Info
                    },
                    title: if *failover {
                        "集群故障转移"
                    } else {
                        "集群活跃节点变更"
                    },
                    detail: &format!(
                        "{} → {}",
                        from.as_deref().unwrap_or("—"),
                        to.as_deref().unwrap_or("—")
                    ),
                    sid: None,
                })?;
                let payload = serde_json::json!({
                    "version": 1,
                    "from": from.as_deref().map(|text| self.scrub(text)),
                    "to": to.as_deref().map(|text| self.scrub(text)),
                    "failover": failover,
                });
                self.conn.execute(
                    "UPDATE events SET payload=?2 WHERE eid=?1",
                    params![
                        format!("{}:{:x}:{}", self.node, self.boot_id, self.counter),
                        payload.to_string()
                    ],
                )?;
            }
            EventKind::QuorumChanged { has_quorum } => {
                self.record_event(EventRecord {
                    at,
                    kind: "cluster.quorum",
                    subject: None,
                    severity: if *has_quorum {
                        Severity::Info
                    } else {
                        Severity::Warn
                    },
                    title: if *has_quorum {
                        "集群多数派恢复"
                    } else {
                        "集群暂无多数派"
                    },
                    detail: "",
                    sid: None,
                })?;
            }
            EventKind::LocalFault { reason, latched } => {
                self.record_event(EventRecord {
                    at,
                    kind: "cluster.local_fault",
                    subject: None,
                    severity: if *latched {
                        Severity::Warn
                    } else {
                        Severity::Info
                    },
                    title: if *latched {
                        "本节点异常"
                    } else {
                        "本节点恢复"
                    },
                    detail: reason,
                    sid: None,
                })?;
            }
        }
        if let Some(bytes) = lifecycle_bytes(event) {
            if bytes <= PENDING_LIFECYCLE_BYTES / 8 {
                self.lifecycle.observe(Arc::new(event.clone()));
            } else if matches!(event.kind, EventKind::SessionStarted { .. }) {
                self.lifecycle = LifecycleSnapshot {
                    incomplete: true,
                    ..Default::default()
                };
            }
        }
        Ok(())
    }

    fn sample(
        &self,
        metric: i64,
        ts: i64,
        sid: Option<i64>,
        min: f64,
        max: f64,
        mean: f64,
    ) -> rusqlite::Result<()> {
        if !(min.is_finite() && max.is_finite() && mean.is_finite()) {
            return Ok(());
        }
        use super::tiers::SampleOwner;
        let owner = super::tiers::owner(&self.conn, ts, crate::storage::now() as i64)?;
        if matches!(owner, SampleOwner::Expired) {
            EXPIRED_SAMPLES.fetch_add(1, Ordering::Relaxed);
            return Ok(());
        }
        if matches!(owner, SampleOwner::Cleared) {
            return Ok(());
        }
        if matches!(
            owner,
            SampleOwner::Raw | SampleOwner::Aggregate { keep_raw: true, .. }
        ) {
            self.conn.execute(
                "INSERT INTO samples_raw (metric,node,ts,session_id,min,max,sum,count) VALUES (?1,?2,?3,?4,?5,?6,?7,1)",
                params![metric, self.node, ts, sid.unwrap_or(0), min, max, mean],
            )?;
        }
        if let SampleOwner::Aggregate { tier, .. } = owner {
            self.conn.execute(
                &format!(
                    "INSERT INTO {}(metric,node,bucket,session_id,min,max,sum,count)
                     VALUES (?1,?2,?3,?4,?5,?6,?7,1)
                     ON CONFLICT(bucket,metric,node,session_id) DO UPDATE SET
                     min=min(min,excluded.min),max=max(max,excluded.max),sum=sum+excluded.sum,count=count+1",
                    tier.table,
                ),
                params![metric,self.node,ts.div_euclid(tier.seconds)*tier.seconds,sid.unwrap_or(0),min,max,mean],
            )?;
        }
        Ok(())
    }

    fn persist_live_record(&self, record: &BiliLiveRecord) -> rusqlite::Result<()> {
        use super::live_book::{BiliLiveBook, BiliLiveMark};
        let mut merged = BiliLiveBook::default();
        let previous = self
            .conn
            .query_row(
                &format!("SELECT {LIVE_RECORD_COLS} FROM bili_lives WHERE live_key=?1"),
                [&record.live_key],
                live_record_row,
            )
            .optional()?;
        if let Some(previous) = previous.as_ref().filter(|p| p.room == record.room) {
            merged
                .entries
                .push(BiliLiveMark::from_record(previous.clone()));
        }
        merged.join(&BiliLiveBook {
            entries: vec![BiliLiveMark::from_record(record.clone())],
        });
        let record = merged
            .entries
            .first()
            .ok_or(rusqlite::Error::InvalidQuery)?
            .record();
        if previous.as_ref() == Some(&record) {
            return Ok(());
        }
        let phase = match record.summary_phase {
            BiliSummaryPhase::Pending => "pending",
            BiliSummaryPhase::Claimed => "claimed",
            BiliSummaryPhase::Failed => "failed",
            BiliSummaryPhase::Done => "done",
            BiliSummaryPhase::Skipped => "skipped",
        };
        let totals = record.totals.as_ref().filter(|_| phase == "done");
        self.conn.execute(
            "INSERT INTO bili_lives(live_key,node,room,started_at,ended_at,started_by,summary_phase,summary_node,summary_at,summary_generation,live_time_secs,add_fans,danmu_num,watched_count,new_fans_club,max_online)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)
             ON CONFLICT(live_key) DO UPDATE SET room=excluded.room,started_at=excluded.started_at,ended_at=excluded.ended_at,started_by=excluded.started_by,summary_phase=excluded.summary_phase,summary_node=excluded.summary_node,summary_at=excluded.summary_at,summary_generation=excluded.summary_generation,live_time_secs=excluded.live_time_secs,add_fans=excluded.add_fans,danmu_num=excluded.danmu_num,watched_count=excluded.watched_count,new_fans_club=excluded.new_fans_club,max_online=excluded.max_online",
            params![record.live_key,self.node,record.room as i64,record.started_at as i64,record.stopped_at.map(|t|t as i64),self.scrub(&record.started_by),phase,record.summary_node.as_deref().map(|n|self.scrub(n)),record.summary_at as i64,record.summary_generation as i64,totals.and_then(|t|t.live_time_secs),totals.and_then(|t|t.add_fans),totals.and_then(|t|t.danmu_num),totals.and_then(|t|t.watched_count),totals.and_then(|t|t.new_fans_club),totals.and_then(|t|t.max_online)],
        )?;
        Ok(())
    }

    fn bump_boot(&self, at: i64) -> rusqlite::Result<()> {
        self.conn.execute(
            "UPDATE boots SET last_seen_at=max(last_seen_at,?2) WHERE boot_id=?1",
            params![self.boot_id, at],
        )?;
        Ok(())
    }

    /// Periodic writer heartbeat: advances open sessions/runs even without samples.
    pub(crate) fn heartbeat(&self, at: u64) -> rusqlite::Result<()> {
        let at = at as i64;
        self.bump_boot(at)?;
        if let Some(sid) = self.open_session {
            self.conn.execute(
                "UPDATE sessions SET last_seen_at=max(last_seen_at,?2) WHERE id=?1 AND ended_at IS NULL",
                params![sid, at],
            )?;
            self.conn.execute(
                "UPDATE runs SET last_seen_at=max(last_seen_at,?2) WHERE session_id=?1 AND ended_at IS NULL",
                params![sid, at],
            )?;
        }
        Ok(())
    }
}

const LIVE_RECORD_COLS: &str = "room,live_key,started_at,started_by,ended_at,summary_phase,summary_node,summary_at,summary_generation,live_time_secs,add_fans,danmu_num,watched_count,new_fans_club,max_online";

fn live_record_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<BiliLiveRecord> {
    let phase: String = row.get(5)?;
    let summary_phase = match phase.as_str() {
        "claimed" => BiliSummaryPhase::Claimed,
        "failed" => BiliSummaryPhase::Failed,
        "done" => BiliSummaryPhase::Done,
        "skipped" => BiliSummaryPhase::Skipped,
        _ => BiliSummaryPhase::Pending,
    };
    let totals = if summary_phase == BiliSummaryPhase::Done {
        Some(super::event::BiliTotals {
            live_time_secs: row.get(9)?,
            add_fans: row.get(10)?,
            danmu_num: row.get(11)?,
            watched_count: row.get(12)?,
            new_fans_club: row.get(13)?,
            max_online: row.get(14)?,
        })
    } else {
        None
    };
    Ok(BiliLiveRecord {
        room: row.get::<_, i64>(0)?.max(0) as u64,
        live_key: row.get(1)?,
        started_at: row.get::<_, i64>(2)?.max(0) as u64,
        started_by: row.get(3)?,
        stopped_at: row.get::<_, Option<i64>>(4)?.map(|v| v.max(0) as u64),
        summary_phase,
        summary_node: row.get(6)?,
        summary_at: row.get::<_, i64>(7)?.max(0) as u64,
        summary_generation: row.get::<_, i64>(8)?.max(0) as u64,
        totals,
    })
}

/// Restore a bounded durable book on the writer thread. It never travels
/// through admin read APIs and never returns credential material in errors.
pub(crate) fn load_live_book(
    conn: &Connection,
) -> rusqlite::Result<super::live_book::BiliLiveBook> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {LIVE_RECORD_COLS} FROM bili_lives WHERE room>0 ORDER BY started_at DESC,live_key LIMIT ?1"
    ))?;
    let entries = stmt
        .query_map([super::live_book::MAX_ENTRIES as i64], live_record_row)?
        .map(|r| r.map(super::live_book::BiliLiveMark::from_record))
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(super::live_book::BiliLiveBook { entries })
}

fn close_session(conn: &Connection, id: i64, at: i64, reason: EndReason) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE runs SET ended_at=?2 WHERE session_id=?1 AND ended_at IS NULL",
        params![id, at],
    )?;
    conn.execute(
        "UPDATE sessions SET ended_at=?2, last_seen_at=max(last_seen_at,?2), end_reason=?3 WHERE id=?1 AND ended_at IS NULL",
        params![id, at, reason.as_str()],
    )?;
    Ok(())
}

/// Design §5.5: close this node's rows from older boots. `bili_lives` stay
/// open (the room can outlive us). The restored book and claim lease recover
/// pending summary work; restarting must not turn an unfinished fetch into
/// a permanent failure.
pub(crate) fn crash_sweep(conn: &Connection, node: &str, boot_id: i64) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE runs SET ended_at=last_seen_at WHERE ended_at IS NULL AND session_id IN (SELECT id FROM sessions WHERE node=?1 AND boot_id<>?2)",
        params![node, boot_id],
    )?;
    conn.execute(
        "UPDATE sessions SET ended_at=last_seen_at, end_reason='process_restart' WHERE node=?1 AND boot_id<>?2 AND ended_at IS NULL",
        params![node, boot_id],
    )?;
    conn.execute(
        "UPDATE node_segments SET ended_at=last_seen_at WHERE observer=?1 AND ended_at IS NULL",
        params![node],
    )?;
    Ok(())
}
