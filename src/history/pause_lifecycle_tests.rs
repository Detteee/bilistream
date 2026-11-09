use super::*;
use crate::history::{self, Control, Shared, WriterStatus};
use std::path::PathBuf;
use std::sync::{atomic::AtomicU64, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

fn fixture() -> (Writer, Arc<Shared>) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "bilistream-pause-lifecycle-{}-{}-{}.sqlite",
        std::process::id(),
        crate::storage::now(),
        NEXT.fetch_add(1, Ordering::Relaxed),
    ));
    let connection = history::schema::open_rw(&path).unwrap();
    let mut writer = Writer::new(connection, "local", 7);
    writer
        .commit(&[event(EventKind::ProcessStarted { version: "test" })])
        .unwrap();
    let shared = Arc::new(Shared {
        path,
        recording_since: crate::storage::now(),
        dropped: AtomicU64::new(0),
        status: Mutex::new(WriterStatus::default()),
        cfg: Mutex::new(crate::config::HistoryConfig::default()),
        secrets: Mutex::new(None),
        enabled: true,
    });
    (writer, shared)
}

fn event(kind: EventKind) -> Event {
    Event {
        at: crate::storage::now(),
        kind,
    }
}

fn started(sequence: u64) -> Event {
    event(EventKind::SessionStarted {
        seq: sequence,
        platform: "YT",
        channel_id: "sample-channel".into(),
        channel_name: "示例频道".into(),
        title: None,
        live_key: None,
        source_id: None,
        area_v2: None,
        room: 1,
    })
}

fn run(sequence: u64) -> Event {
    event(EventKind::FfmpegStarted {
        seq: sequence,
        run: sequence,
    })
}

fn ended(sequence: u64, at: u64) -> Event {
    Event {
        at,
        kind: EventKind::SessionEnded {
            seq: sequence,
            reason: EndReason::SourceEnded,
        },
    }
}

fn sample(sequence: u64) -> Event {
    event(EventKind::StatsSample {
        seq: sequence,
        bitrate_kbps: (90.0, 100.0, 110.0),
        fps: None,
        speed: None,
    })
}

fn exhaust_budget(writer: &Writer, shared: &Shared) {
    writer
        .conn
        .execute(
            "WITH RECURSIVE facts(sequence) AS (
           SELECT 1 UNION ALL SELECT sequence+1 FROM facts WHERE sequence<256)
         INSERT INTO events(eid,at,node,kind,severity,title,detail)
         SELECT 'capacity-'||sequence,?1,'local','test','info','',hex(zeroblob(4096)) FROM facts",
            [crate::storage::now() as i64],
        )
        .unwrap();
    writer
        .conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    shared.cfg.lock().unwrap().retention.max_mb = 1;
    assert!(
        !history::maintain::admit_write(&writer.conn, &shared.cfg.lock().unwrap().retention,)
            .unwrap()
    );
}

async fn wait_for_pause(shared: &Shared, losses: u64) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while shared.status.lock().unwrap().state != "paused"
        || shared.dropped.load(Ordering::Relaxed) < losses
    {
        assert!(
            Instant::now() < deadline,
            "writer did not reach capacity pause"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn stop(
    sender: mpsc::Sender<Arc<Event>>,
    control: mpsc::Sender<Control>,
    worker: std::thread::JoinHandle<()>,
    path: PathBuf,
) {
    drop(sender);
    drop(control);
    tokio::task::spawn_blocking(move || worker.join())
        .await
        .unwrap()
        .unwrap();
    let _ = std::fs::remove_file(path);
}

#[tokio::test]
async fn capacity_recovery_replays_closed_and_current_sessions_before_samples() {
    let (writer, shared) = fixture();
    exhaust_budget(&writer, &shared);
    let (sender, receiver) = mpsc::channel(1024);
    let (control, controls) = mpsc::channel(1);
    let ended_at = crate::storage::now();
    for captured in [
        started(1),
        run(1),
        ended(1, ended_at),
        started(2),
        run(2),
        sample(2),
    ] {
        sender.send(Arc::new(captured)).await.unwrap();
    }
    let observed = Arc::clone(&shared);
    let worker = std::thread::spawn(move || {
        history::run_writer(writer, receiver, controls, observed, false)
    });
    wait_for_pause(&shared, 1).await;
    shared.cfg.lock().unwrap().retention.max_mb = 32;
    sender.send(Arc::new(sample(2))).await.unwrap();
    assert!(!history::request_flush(&control, Duration::from_secs(3)).await);
    let reader = history::schema::open_ro(&shared.path).unwrap();
    let recorded: (u64, String) = reader
        .query_row(
            "SELECT ended_at,end_reason FROM sessions WHERE seq=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(recorded, (ended_at, "source_ended".into()));
    assert_eq!(reader.query_row(
        "SELECT count(*) FROM sample_frames f JOIN sessions s ON s.id=f.session_id WHERE s.seq=2",
        [], |row| row.get::<_, i64>(0),
    ).unwrap(), 1);
    assert_eq!(
        reader
            .query_row(
                "SELECT count(*) FROM sessions WHERE ended_at IS NULL AND seq<>2",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        0
    );
    assert_eq!(shared.dropped.load(Ordering::Relaxed), 1);
    assert!(
        reader
            .query_row("SELECT loss_count FROM ai_usage_state", [], |row| row
                .get::<_, i64>(0),)
            .unwrap()
            >= shared.dropped.load(Ordering::Relaxed) as i64
    );
    assert_eq!(shared.status.lock().unwrap().state, "running");
    drop(reader);
    stop(sender, control, worker, shared.path.clone()).await;
}

#[tokio::test]
async fn empty_receiver_flush_replays_a_paused_end_at_its_captured_time() {
    let (mut writer, shared) = fixture();
    writer.commit(&[started(1), run(1)]).unwrap();
    exhaust_budget(&writer, &shared);
    let (sender, receiver) = mpsc::channel(16);
    let (control, controls) = mpsc::channel(1);
    let ended_at = crate::storage::now();
    sender.send(Arc::new(ended(1, ended_at))).await.unwrap();
    let observed = Arc::clone(&shared);
    let worker = std::thread::spawn(move || {
        history::run_writer(writer, receiver, controls, observed, false)
    });
    wait_for_pause(&shared, 0).await;
    assert!(!history::request_flush(&control, Duration::from_secs(3)).await);
    shared.cfg.lock().unwrap().retention.max_mb = 32;
    assert!(history::request_flush(&control, Duration::from_secs(3)).await);
    let reader = history::schema::open_ro(&shared.path).unwrap();
    let ends: (u64, u64) = reader
        .query_row(
            "SELECT s.ended_at,r.ended_at FROM sessions s JOIN runs r ON r.session_id=s.id",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(ends, (ended_at, ended_at));
    assert_eq!(shared.dropped.load(Ordering::Relaxed), 0);
    drop(reader);
    stop(sender, control, worker, shared.path.clone()).await;
}

#[test]
fn overflow_preserves_the_current_identity_and_closes_lost_ends_at_last_seen() {
    let (mut writer, shared) = fixture();
    let mut original = started(1);
    original.at -= 60;
    let mut original_run = run(1);
    original_run.at = original.at;
    writer.commit(&[original.clone(), original_run]).unwrap();
    let mut discarded = writer.defer([&ended(1, original.at + 30)]);
    for sequence in 2..100 {
        discarded += writer.defer([
            &started(sequence),
            &run(sequence),
            &ended(sequence, crate::storage::now()),
        ]);
        assert!(writer.pending_lifecycle.len() <= PENDING_LIFECYCLE_EVENTS);
        assert!(
            writer
                .pending_lifecycle
                .iter()
                .chain(&writer.lifecycle.events())
                .filter_map(|event| lifecycle_bytes(event))
                .sum::<usize>()
                <= PENDING_LIFECYCLE_BYTES
        );
    }
    discarded += writer.defer([&started(100), &run(100)]);
    assert!(discarded > 0);
    writer.commit(&[sample(100)]).unwrap();
    assert_eq!(
        writer
            .conn
            .query_row(
                "SELECT ended_at,end_reason FROM sessions WHERE seq=1",
                [],
                |row| Ok((row.get::<_, u64>(0)?, row.get::<_, String>(1)?)),
            )
            .unwrap(),
        (original.at, "aborted".into())
    );
    assert_eq!(
        writer
            .conn
            .query_row(
                "SELECT count(*) FROM sessions WHERE ended_at IS NULL",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
        1
    );
    assert_eq!(writer.conn.query_row(
        "SELECT count(*) FROM sample_frames f JOIN sessions s ON s.id=f.session_id WHERE s.seq=100", [],
        |row| row.get::<_, i64>(0),
    ).unwrap(), 1);
    assert!(!writer.has_pending_lifecycle());
    drop(writer);
    let _ = std::fs::remove_file(&shared.path);
}

#[test]
fn failed_replay_keeps_lifecycle_for_retry_and_clear_forgets_it() {
    let (mut writer, shared) = fixture();
    assert_eq!(writer.defer([&started(1), &run(1)]), 0);
    writer.conn.execute_batch(
        "CREATE TRIGGER fail_replay BEFORE INSERT ON runs BEGIN SELECT RAISE(ABORT,'test'); END;",
    ).unwrap();
    assert!(writer.commit(&[]).is_err());
    assert!(writer.has_pending_lifecycle());
    assert!(writer.sessions.is_empty());
    writer
        .conn
        .execute_batch("DROP TRIGGER fail_replay")
        .unwrap();
    writer.commit(&[sample(1)]).unwrap();
    assert_eq!(
        writer
            .conn
            .query_row("SELECT count(*) FROM sessions", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        1
    );
    writer.defer([&ended(1, crate::storage::now()), &started(2), &run(2)]);
    history::maintain::clear(&writer.conn).unwrap();
    writer.forget();
    writer.commit(&[]).unwrap();
    assert!(!writer.has_pending_lifecycle());
    assert_eq!(
        writer
            .conn
            .query_row("SELECT count(*) FROM sessions", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(writer);
    let _ = std::fs::remove_file(&shared.path);
}
