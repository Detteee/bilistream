use super::*;
use crate::history::{event::Event, schema, writer::Writer, EndReason, EventKind};
use rusqlite::params;
use std::sync::{Arc, Mutex};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let mut nonce = [0; 8];
        getrandom::fill(&mut nonce).unwrap();
        let dir = std::env::temp_dir().join(format!(
            "bilistream-history-restart-{:x}",
            u64::from_ne_bytes(nonce)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir.join("history.sqlite"))
    }

    fn writer(&self, boot: i64) -> Writer {
        Writer::new(schema::open_rw(&self.0).unwrap(), "local", boot)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

fn event(at: u64, kind: EventKind) -> Event {
    Event {
        at: timestamp(at),
        kind,
    }
}

fn timestamp(offset: u64) -> u64 {
    static BASE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    BASE.get_or_init(|| crate::storage::now().saturating_sub(3600)) + offset
}

fn begin(writer: &mut Writer, seq: u64, run: u64) {
    writer
        .commit(&[
            event(100, EventKind::ProcessStarted { version: "test" }),
            event(
                110,
                EventKind::SessionStarted {
                    seq,
                    platform: "YT",
                    channel_id: "local-source".into(),
                    channel_name: "fixture".into(),
                    title: None,
                    live_key: None,
                    source_id: Some("episode".into()),
                    area_v2: None,
                    room: 42,
                },
            ),
            event(111, EventKind::FfmpegStarted { seq, run }),
        ])
        .unwrap();
}

#[test]
fn adopted_run_keeps_rows_and_all_new_writer_paths_target_it() {
    let fixture = Fixture::new();
    let mut old = fixture.writer(10);
    begin(&mut old, 7, 90);
    let token = old.prepare_continuation(&fixture.0, 7, 90).unwrap();
    old.conn.execute(
        "INSERT INTO sessions(eid,node,boot_id,seq,platform,channel_id,channel_name,started_at,last_seen_at)
         VALUES('abandoned','local',9,1,'YT','older','older',1,2)", [],
    ).unwrap();
    drop(old);
    let mut replacement = fixture.writer(11);
    replacement.adopt_continuation(&fixture.0, &token).unwrap();
    replacement
        .commit(&[
            event(
                120,
                EventKind::ProcessStarted {
                    version: "replacement",
                },
            ),
            event(
                121,
                EventKind::StatsSample {
                    seq: 7,
                    bitrate_kbps: (100.0, 100.0, 100.0),
                    fps: Some(25.0),
                    speed: Some(1.0),
                },
            ),
            event(
                122,
                EventKind::BiliCounts {
                    seq: 7,
                    room: 42,
                    online: Some(123),
                    watched: Some(456),
                },
            ),
            event(
                123,
                EventKind::SessionLiveKey {
                    seq: 7,
                    live_key: "same-live".into(),
                },
            ),
            event(
                124,
                EventKind::FfmpegStuck {
                    seq: 7,
                    run: 90,
                    reason: "no_stats",
                },
            ),
        ])
        .unwrap();
    let row: (i64, String, i64, i64, i64, String, i64, i64) = replacement.conn.query_row(
        "SELECT id,eid,boot_id,started_at,runs,live_key,stuck,watched_count FROM sessions WHERE id=?1",
        [token.session.id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?)),
    ).unwrap();
    assert_eq!(
        row,
        (
            token.session.id,
            token.session.eid.clone(),
            11,
            timestamp(110) as i64,
            1,
            "same-live".into(),
            1,
            456
        )
    );
    let samples: i64 = replacement
        .conn
        .query_row(
            "SELECT count(*) FROM sample_frames WHERE session_id=?1",
            [token.session.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(samples, 2);
    let abandoned: String = replacement
        .conn
        .query_row(
            "SELECT end_reason FROM sessions WHERE eid='abandoned'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(abandoned, "process_restart");
    replacement
        .commit(&[
            event(
                130,
                EventKind::FfmpegExited {
                    seq: 7,
                    run: 90,
                    code: Some(0),
                    success: Some(true),
                    counted_failure: false,
                    diagnostic: None,
                },
            ),
            event(
                131,
                EventKind::SessionEnded {
                    seq: 7,
                    reason: EndReason::UserStop,
                },
            ),
        ])
        .unwrap();
    let end: (String, i64, i64) = replacement
        .conn
        .query_row(
            "SELECT r.eid,r.started_at,r.ended_at FROM runs r WHERE r.id=?1",
            [token.run.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        end,
        (token.run.eid, timestamp(111) as i64, timestamp(130) as i64)
    );
    let counts: (i64, i64) = replacement
        .conn
        .query_row(
            "SELECT (SELECT count(*) FROM sessions),(SELECT count(*) FROM runs)",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(counts, (2, 1));
}

#[test]
fn invalid_or_failed_adoption_does_not_rebind_or_poison_writer_maps() {
    let fixture = Fixture::new();
    let mut old = fixture.writer(20);
    begin(&mut old, 3, 40);
    let token = old.prepare_continuation(&fixture.0, 3, 40).unwrap();
    drop(old);
    let mut new = fixture.writer(21);
    for field in [
        "boot", "source", "room", "run", "started", "version", "database",
    ] {
        let mut wrong = token.clone();
        match field {
            "boot" => wrong.boot += 1,
            "source" => wrong.session.source_id = Some("different".into()),
            "room" => wrong.session.room = Some(99),
            "run" => wrong.run.number += 1,
            "started" => wrong.run.started_at += 1,
            "version" => wrong.version += 1,
            "database" => wrong.database = fixture.0.with_file_name("other.sqlite"),
            _ => unreachable!(),
        }
        assert!(
            new.adopt_continuation(&fixture.0, &wrong).is_err(),
            "{field}"
        );
    }
    new.conn.execute_batch("CREATE TRIGGER reject_restart BEFORE UPDATE OF boot_id ON sessions BEGIN SELECT RAISE(ABORT,'fixture'); END;").unwrap();
    assert!(new.adopt_continuation(&fixture.0, &token).is_err());
    let boot: i64 = new
        .conn
        .query_row(
            "SELECT boot_id FROM sessions WHERE id=?1",
            [token.session.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(boot, 20);
    new.conn
        .execute_batch("DROP TRIGGER reject_restart")
        .unwrap();
    new.adopt_continuation(&fixture.0, &token).unwrap();
    assert!(
        new.adopt_continuation(&fixture.0, &token).is_err(),
        "one use"
    );
    new.commit(&[event(
        130,
        EventKind::FfmpegExited {
            seq: 3,
            run: 40,
            code: Some(0),
            success: Some(true),
            counted_failure: false,
            diagnostic: None,
        },
    )])
    .unwrap();
    let ended: Option<i64> = new
        .conn
        .query_row(
            "SELECT ended_at FROM runs WHERE id=?1",
            [token.run.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ended, Some(timestamp(130) as i64));
}

#[test]
fn continuation_refuses_ended_pruned_and_ambiguous_runs() {
    let fixture = Fixture::new();
    let mut old = fixture.writer(30);
    begin(&mut old, 1, 2);
    old.conn
        .execute("UPDATE sessions SET pruned=1", [])
        .unwrap();
    assert!(old.prepare_continuation(&fixture.0, 1, 2).is_err());
    old.conn
        .execute("UPDATE sessions SET pruned=0", [])
        .unwrap();
    old.conn.execute("INSERT INTO runs(eid,session_id,run,started_at,last_seen_at) SELECT 'extra',id,3,112,112 FROM sessions", []).unwrap();
    assert!(old.prepare_continuation(&fixture.0, 1, 2).is_err());
    old.conn
        .execute("DELETE FROM runs WHERE eid='extra'", [])
        .unwrap();
    let token = old.prepare_continuation(&fixture.0, 1, 2).unwrap();
    old.commit(&[event(
        120,
        EventKind::SessionEnded {
            seq: 1,
            reason: EndReason::UserStop,
        },
    )])
    .unwrap();
    let mut new = fixture.writer(31);
    assert!(new.adopt_continuation(&fixture.0, &token).is_err());
}

#[tokio::test]
async fn prepare_barrier_commits_prefix_despite_an_unrelated_historic_drop() {
    let fixture = Fixture::new();
    let mut writer = fixture.writer(40);
    begin(&mut writer, 5, 6);
    let cfg = crate::test_support::config("local", 1);
    let shared = Arc::new(crate::history::Shared {
        path: fixture.0.clone(),
        recording_since: timestamp(100),
        dropped: std::sync::atomic::AtomicU64::new(1),
        status: Mutex::new(Default::default()),
        cfg: Mutex::new(cfg.history.clone()),
        secrets: Mutex::new(None),
        enabled: true,
    });
    let (events, rx) = tokio::sync::mpsc::channel(8);
    events
        .send(Arc::new(event(
            119,
            EventKind::SessionLiveKey {
                seq: 5,
                live_key: "queued".into(),
            },
        )))
        .await
        .unwrap();
    let (control, controls) = tokio::sync::mpsc::channel(1);
    let thread_shared = shared.clone();
    let worker = std::thread::spawn(move || {
        crate::history::run_writer(writer, rx, controls, thread_shared, false)
    });
    let (ack, reply) = oneshot::channel();
    control
        .send(Control::PrepareContinuation {
            seq: 5,
            run: 6,
            ack,
        })
        .await
        .unwrap();
    let token = tokio::time::timeout(Duration::from_secs(5), reply)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!((token.seq(), token.run(), token.room()), (5, 6, 42));
    let conn = schema::open_ro(&fixture.0).unwrap();
    let live: String = conn
        .query_row(
            "SELECT live_key FROM sessions WHERE id=?1",
            params![token.session.id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(live, "queued");
    assert!(
        !crate::history::request_flush(&control, Duration::from_secs(1)).await,
        "ordinary flush retains lifetime-loss semantics"
    );
    drop(events);
    drop(control);
    worker.join().unwrap();
}
