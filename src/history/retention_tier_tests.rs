use super::*;
use crate::history::tiers::{self, SampleOwner, TIERS};
use rusqlite::{params, Connection};
use std::path::Path;

const CHILD_MODE: &str = "BILISTREAM_RETENTION_DISABLED_CHILD";

pub(super) const FLOOR_NINE_USAGE: &str = r#"
CREATE TABLE ai_attempts (
  attempt_id TEXT PRIMARY KEY, node TEXT NOT NULL, meter_boot INTEGER NOT NULL,
  sequence INTEGER NOT NULL, started_at INTEGER NOT NULL, finished_at INTEGER,
  elapsed_ms INTEGER, purpose TEXT NOT NULL, scene TEXT NOT NULL, scope_ref TEXT,
  memory_domain_ref TEXT, operation_id TEXT NOT NULL, batch_id TEXT,
  provider_id TEXT NOT NULL, model_id TEXT NOT NULL, outcome TEXT,
  http_status INTEGER, reported_model TEXT, input_tokens INTEGER, output_tokens INTEGER,
  total_tokens INTEGER, cache_read_tokens INTEGER, cache_write_tokens INTEGER,
  reasoning_tokens INTEGER, started_json TEXT NOT NULL, usage_json TEXT NOT NULL,
  UNIQUE(node,meter_boot,sequence)) WITHOUT ROWID;
CREATE INDEX ai_attempts_time ON ai_attempts(started_at,attempt_id);
CREATE INDEX ai_attempts_purpose_time ON ai_attempts(purpose,started_at);
CREATE INDEX ai_attempts_scene_time ON ai_attempts(scene,scope_ref,started_at);
CREATE INDEX ai_attempts_domain_time ON ai_attempts(memory_domain_ref,started_at);
CREATE INDEX ai_attempts_model_time ON ai_attempts(provider_id,model_id,started_at);
CREATE INDEX ai_attempts_operation ON ai_attempts(operation_id,started_at,attempt_id);
CREATE INDEX ai_attempts_batch ON ai_attempts(batch_id,started_at,attempt_id);
CREATE INDEX ai_attempts_open ON ai_attempts(node,meter_boot) WHERE finished_at IS NULL;
CREATE TABLE ai_usage_state (
  id INTEGER PRIMARY KEY CHECK(id=1), recording_since INTEGER,
  prune_at INTEGER, prune_id TEXT, clear_meter_boot INTEGER,
  clear_sequence INTEGER NOT NULL DEFAULT 0, observed_meter_boot INTEGER,
  observed_drops INTEGER NOT NULL DEFAULT 0, observed_at INTEGER,
  loss_count INTEGER NOT NULL DEFAULT 0, loss_from INTEGER, loss_to INTEGER,
  interrupted_at INTEGER);
INSERT INTO ai_usage_state(id) VALUES(1);
"#;

pub(super) fn retained_current(path: &Path) {
    std::fs::write(path, V6_FIXTURE).unwrap();
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch("CREATE INDEX bili_lives_room_started ON bili_lives(room, started_at);")
        .unwrap();
    connection.execute_batch(FLOOR_NINE_USAGE).unwrap();
    connection
        .execute_batch(
            "ALTER TABLE events ADD COLUMN payload TEXT;
             CREATE INDEX events_kind_time ON events(kind,at);
             CREATE INDEX sessions_live_key ON sessions(live_key) WHERE live_key IS NOT NULL;
             PRAGMA user_version=10;",
        )
        .unwrap();
    connection.execute_batch(tiers::SCHEMA).unwrap();
}

fn scalar(connection: &Connection, sql: &str) -> i64 {
    connection.query_row(sql, [], |row| row.get(0)).unwrap()
}

fn mark(connection: &Connection, key: &str, value: i64) {
    connection
        .execute(
            "INSERT INTO meta(key,value) VALUES (?1,?2)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            params![key, value.to_string()],
        )
        .unwrap();
}

fn sample(writer: &mut Writer, timestamp: i64, mean: f32) {
    writer
        .commit(&[ev(
            timestamp,
            EventKind::StatsSample {
                seq: 1,
                bitrate_kbps: (mean - 10.0, mean, mean + 10.0),
                fps: None,
                speed: None,
            },
        )])
        .unwrap();
}

#[test]
fn deployed_history_reopens_without_changing_recorded_rows_or_structure() {
    let path = tmp("tiers-retained-current").join("history.sqlite");
    retained_current(&path);
    let old = Connection::open(&path).unwrap();
    let before = contents(&old);
    assert_eq!(scalar(&old, "PRAGMA user_version"), 10);
    assert!(before.len() > 30);
    drop(old);
    assert_eq!(contents(&schema::open_ro(&path).unwrap()), before);
    let reopened = schema::open_rw(&path).unwrap();
    assert_eq!(contents(&reopened), before);
    assert_eq!(
        scalar(&reopened, "PRAGMA user_version"),
        schema::SCHEMA_VERSION
    );
    let fresh = schema::open_rw(&tmp("tiers-fresh").join("history.sqlite")).unwrap();
    assert_eq!(schema_shape(&reopened), schema_shape(&fresh));
    assert!(tiers::ranges(&reopened).unwrap()[1..]
        .iter()
        .all(|range| range.from == range.to));
    drop(reopened);
    assert_eq!(contents(&schema::open_ro(&path).unwrap()), before);
}

#[test]
fn old_schema_with_partial_tiers_is_refused_without_modification() {
    let path = tmp("tiers-partial-old").join("history.sqlite");
    retained_current(&path);
    let before = {
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch("DROP TABLE samples_5m; PRAGMA user_version=9;")
            .unwrap();
        (schema_shape(&connection), contents(&connection))
    };
    assert!(schema::open_rw(&path).is_err());
    assert!(!path.with_extension("sqlite.corrupt").exists());
    let connection = Connection::open(&path).unwrap();
    assert_eq!(schema_shape(&connection), before.0);
    assert_eq!(contents(&connection), before.1);
    assert_eq!(scalar(&connection, "PRAGMA user_version"), 9);
    assert_eq!(
        scalar(
            &connection,
            "SELECT count(*) FROM sqlite_master WHERE name='samples_5m'"
        ),
        0,
    );
}

#[test]
fn checkpointed_nine_with_committed_ten_wal_requires_safe_checkpoint_recovery() {
    let setup = format!(
        "CREATE INDEX bili_lives_room_started ON bili_lives(room,started_at);
         {} ALTER TABLE events ADD COLUMN payload TEXT;
         CREATE INDEX events_kind_time ON events(kind,at);
         PRAGMA user_version=9;",
        FLOOR_NINE_USAGE,
    );
    let tail = format!(
        "{} CREATE INDEX sessions_live_key ON sessions(live_key) WHERE live_key IS NOT NULL;
         INSERT INTO meta(key,value) VALUES ('floor_wal_fact','10');
         PRAGMA user_version=10;",
        tiers::SCHEMA,
    );
    for keep_shm in [false, true] {
        let path = crash_left_wal(
            &format!("tiers-floor-wal-{keep_shm}"),
            true,
            &setup,
            &tail,
            keep_shm,
        );
        let header = std::fs::read(&path).unwrap();
        assert_eq!(u32::from_be_bytes(header[60..64].try_into().unwrap()), 9);
        assert_refused_with_wal(&path, "WAL checkpoint", keep_shm);
        let before_read = dir_bytes(&path);
        assert!(schema::open_ro(&path)
            .unwrap_err()
            .to_string()
            .contains("WAL checkpoint"));
        assert_eq!(dir_bytes(&path), before_read);
        {
            let recovery = Connection::open(&path).unwrap();
            assert_eq!(scalar(&recovery, "PRAGMA user_version"), 10);
            recovery
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
                .unwrap();
        }
        let connection = schema::open_rw(&path).unwrap();
        assert_eq!(
            scalar(&connection, "PRAGMA user_version"),
            schema::SCHEMA_VERSION
        );
        assert_eq!(
            scalar(
                &connection,
                "SELECT cast(value AS INTEGER) FROM meta WHERE key='floor_wal_fact'"
            ),
            10,
        );
        assert!(scalar(&connection, "SELECT count(*) FROM sessions") > 0);
        for tier in TIERS {
            connection
                .prepare(&format!("SELECT min,max,sum,count FROM {}", tier.table))
                .unwrap();
        }
    }
}

#[tokio::test]
#[ignore = "self-reexec fixture for disabled recorder startup"]
async fn disabled_recorder_process() {
    let Ok(mode) = std::env::var(CHILD_MODE) else {
        return;
    };
    let store = crate::storage::global().unwrap();
    let mut config = crate::test_support::config("disabled-tier", 0);
    config.cluster.enabled = false;
    config.history.enabled = false;
    config.history.bili_stop_summary = false;
    store
        .write("config.json", serde_json::to_value(config).unwrap())
        .unwrap();
    let path = store.data_dir().join("history.sqlite");
    let before = if mode == "missing" {
        None
    } else {
        retained_current(&path);
        let connection = Connection::open(&path).unwrap();
        if mode == "future" {
            connection
                .pragma_update(None, "user_version", schema::SCHEMA_VERSION + 1)
                .unwrap();
        }
        let recorded = contents(&connection);
        drop(connection);
        Some((recorded, std::fs::read(&path).unwrap()))
    };
    crate::history::start().await;
    assert!(!crate::history::recording_enabled());
    let shared = crate::history::shared().unwrap();
    let status = shared.status.lock().unwrap();
    if mode == "future" {
        assert_eq!(status.state, "error");
        assert!(status.last_error.as_deref().unwrap().contains("较新"));
        assert!(schema::open_ro(&shared.path).is_err());
    } else {
        assert_eq!(status.state, "disabled");
        assert!(status.last_error.is_none());
        if mode == "missing" {
            assert!(!shared.path.exists());
        } else {
            let connection = schema::open_ro(&shared.path).unwrap();
            assert_eq!(
                scalar(&connection, "PRAGMA user_version"),
                schema::SCHEMA_VERSION
            );
            assert!(scalar(&connection, "SELECT count(*) FROM sessions") > 0);
            assert_eq!(scalar(&connection, "SELECT count(*) FROM samples_1h"), 0);
        }
    }
    if let Some((recorded, bytes)) = before {
        if mode == "future" {
            assert_eq!(std::fs::read(&path).unwrap(), bytes);
        } else {
            let connection = schema::open_ro(&path).unwrap();
            assert_eq!(contents(&connection), recorded);
        }
    }
}

#[test]
fn disabled_recording_reopens_existing_history_without_creating_a_recorder() {
    for mode in ["missing", "current", "future"] {
        let directory = tmp(&format!("disabled-tier-{mode}"));
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args([
                "--exact",
                "history::tests::retention_tiers::disabled_recorder_process",
                "--ignored",
                "--nocapture",
            ])
            .env(CHILD_MODE, mode)
            .current_dir(&directory);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let mut child = command.spawn().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("disabled recorder startup did not finish for {mode}");
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(status.success(), "disabled startup failed for {mode}");
    }
}

#[test]
fn more_than_two_hundred_thousand_recent_facts_survive_old_config_and_pressure() {
    let (writer, _) = writer("tiers-protected-count");
    writer
        .conn
        .execute(
            "WITH RECURSIVE facts(sequence) AS (
               SELECT 1 UNION ALL SELECT sequence+1 FROM facts WHERE sequence<200005)
             INSERT INTO events(eid,at,node,kind,severity,title,detail)
             SELECT 'retained-'||sequence,?1,'local','test','info','','' FROM facts",
            [T0 - 400 * DAY],
        )
        .unwrap();
    let legacy = HistoryRetention {
        raw_days: 1,
        rollup_days: 90,
        event_days: 180,
        event_rows: 200_000,
        max_mb: 1,
    };
    let before = count(&writer, "events");
    assert_eq!(before, 200005);
    for _ in 0..2 {
        let report = maintain::tick(&writer.conn, T0, &legacy).unwrap();
        assert!(report.pressure);
        assert_eq!(count(&writer, "events"), before);
        assert_eq!(report.other_deleted, 0);
        assert!(!maintain::admit_write(&writer.conn, &legacy).unwrap());
    }
    assert_eq!(
        maintain::watermark(&writer.conn, "events_pruned_before").unwrap(),
        None,
    );
}

#[test]
fn exact_fact_expiry_preserves_boundary_sessions_and_their_live_totals() {
    let (writer, _) = writer("tiers-fact-edges");
    let boundary = T0 - 730 * DAY;
    raw_session(&writer, "crossing", 1, T0 - 800 * DAY, Some(boundary));
    raw_session(&writer, "expired", 2, T0 - 800 * DAY, Some(boundary - 1));
    raw_session(&writer, "active", 3, T0 - 800 * DAY, None);
    writer
        .conn
        .execute_batch(
            "UPDATE sessions SET live_key='protected-live' WHERE eid='crossing';
             INSERT INTO runs(eid,session_id,run,started_at,last_seen_at,ended_at)
             SELECT 'run-'||eid,id,1,started_at,coalesce(ended_at,started_at),ended_at
             FROM sessions;",
        )
        .unwrap();
    for (suffix, timestamp) in [("retained", boundary), ("expired", boundary - 1)] {
        writer
            .conn
            .execute(
                "INSERT INTO events(eid,at,node,kind,severity,title,detail)
                 VALUES (?1,?2,'local','test','info','','')",
                params![suffix, timestamp],
            )
            .unwrap();
        writer
            .conn
            .execute(
                "INSERT INTO notify_sends(eid,at,node,event_key,phase,ok,suppressed,undelivered)
                 VALUES (?1,?2,'local','test','fire',1,0,0)",
                params![suffix, timestamp],
            )
            .unwrap();
        writer
            .conn
            .execute(
                "INSERT INTO node_segments(eid,observer,subject,state,reason,started_at,last_seen_at,ended_at)
                 VALUES (?1,'local','peer','up','heartbeat',?2-1,?2,?2)",
                params![suffix, timestamp],
            )
            .unwrap();
    }
    writer
        .conn
        .execute(
            "INSERT INTO bili_lives(live_key,node,room,started_at,ended_at,watched_count)
             VALUES ('protected-live','local',1,?1-100,?1,42),
                    ('expired-live','local',2,?1-100,?1,99)",
            [boundary - 10],
        )
        .unwrap();
    maintain::tick(&writer.conn, T0, &HistoryRetention::default()).unwrap();
    for table in ["events", "notify_sends", "node_segments", "bili_lives"] {
        assert_eq!(
            count(&writer, table),
            1,
            "{table} respects the exact age boundary"
        );
    }
    assert_eq!(count(&writer, "sessions"), 2);
    assert_eq!(count(&writer, "runs"), 2);
    assert_eq!(
        scalar(
            &writer.conn,
            "SELECT count(*) FROM sessions WHERE eid IN ('crossing','active')"
        ),
        2,
    );
    assert_eq!(
        scalar(
            &writer.conn,
            "SELECT watched_count FROM bili_lives WHERE live_key='protected-live'"
        ),
        42,
    );
}

#[test]
fn retained_session_end_evidence_survives_the_fact_age_boundary() {
    for linked in [true, false] {
        let (writer, _) = writer("tiers-end-evidence");
        let boundary = T0 - 730 * DAY;
        raw_session(&writer, "retained", 1, boundary - 3600, Some(boundary + 30));
        writer
            .conn
            .execute("UPDATE sessions SET end_reason='bili_stopped'", [])
            .unwrap();
        let session_id: i64 = writer
            .conn
            .query_row("SELECT id FROM sessions WHERE eid='retained'", [], |row| {
                row.get(0)
            })
            .unwrap();
        writer.conn.execute(
            "INSERT INTO events(eid,at,node,kind,severity,title,detail,session_id)
             VALUES('evidence',?1,'local','bili.warning.stop','error','warning','retained reason',?2)",
            params![boundary-30,linked.then_some(session_id)],
        ).unwrap();
        let request = q(boundary, boundary + 60);
        let before = query::sessions(&writer.conn, &request, T0).unwrap();
        assert!(before.items[0].end_warning_stop);
        maintain::tick(&writer.conn, T0, &HistoryRetention::default()).unwrap();
        let after = query::sessions(&writer.conn, &request, T0).unwrap();
        assert!(after.items[0].end_warning_stop);
        assert_eq!(
            after.items[0].end_detail.as_deref(),
            Some("retained reason")
        );
        maintain::tick(&writer.conn, T0 + 61, &HistoryRetention::default()).unwrap();
        assert_eq!(count(&writer, "events"), 0);
        assert_eq!(count(&writer, "sessions"), 0);
    }
}

#[test]
fn oversized_parent_reports_deferred_and_keeps_every_fine_sample() {
    let (writer, _) = writer("tiers-deferred");
    let bucket = (T0 - 40 * DAY).div_euclid(300) * 300;
    mark(&writer.conn, tiers::RAW_WATERMARK, T0.div_euclid(60) * 60);
    writer.conn.execute(
        "WITH RECURSIVE identities(value) AS (SELECT 1 UNION ALL SELECT value+1 FROM identities WHERE value<2001)
         INSERT INTO samples_1m(metric,node,bucket,session_id,min,max,sum,count)
         SELECT 1,'local',?1,value,1,1,1,1 FROM identities",
        [bucket],
    ).unwrap();
    let report = maintain::tick(&writer.conn, T0, &HistoryRetention::default()).unwrap();
    assert!(report.compaction_deferred);
    assert_eq!(count(&writer, "samples_1m"), 2001);
    assert_eq!(count(&writer, "samples_5m"), 0);
    assert_eq!(
        maintain::watermark(&writer.conn, "compaction_deferred").unwrap(),
        Some(1)
    );
}

#[test]
fn late_writer_samples_update_only_the_committed_owner() {
    for (age, expected) in [
        (10, TIERS[0]),
        (50, TIERS[1]),
        (150, TIERS[2]),
        (500, TIERS[3]),
    ] {
        let (mut writer, path) = writer(&format!("tiers-late-{age}"));
        let now = crate::storage::now() as i64;
        let timestamp = (now - age * DAY).div_euclid(3600) * 3600 + 37;
        session(&mut writer, 1, timestamp - 1, None);
        sample(&mut writer, timestamp, 100.0);
        maintain::tick(&writer.conn, now, &HistoryRetention::default()).unwrap();
        assert_eq!(count(&writer, "sample_frames"), 0);
        assert_eq!(count(&writer, expected.table), 1);
        sample(&mut writer, timestamp + 1, 200.0);
        assert_eq!(count(&writer, "sample_frames"), 0);
        for tier in TIERS {
            assert_eq!(count(&writer, tier.table), i64::from(tier == expected));
        }
        let totals: (f64, f64, f64, i64) = writer
            .conn
            .query_row(
                &format!("SELECT min,max,sum,count FROM {}", expected.table),
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(totals, (90.0, 210.0, 300.0, 2));
        maintain::tick(&writer.conn, now, &HistoryRetention::default()).unwrap();
        drop(writer);
        let reopened = schema::open_ro(&path).unwrap();
        assert_eq!(
            scalar(
                &reopened,
                &format!("SELECT sum(count) FROM {}", expected.table)
            ),
            2
        );
    }
}

#[test]
fn one_expiry_fence_preserves_a_retained_hour_for_late_samples() {
    let (writer, _) = writer("tiers-expiry-fence");
    let now = T0.div_euclid(3600) * 3600 + 1801;
    let oldest_hour = (now - 730 * DAY).div_euclid(3600) * 3600;
    mark(&writer.conn, tiers::RAW_WATERMARK, now.div_euclid(60) * 60);
    for watermark in tiers::COARSE_WATERMARKS {
        mark(&writer.conn, watermark, oldest_hour);
    }
    writer
        .conn
        .execute(
            "INSERT INTO samples_1m VALUES (1,'local',?1,0,1.0,1.0,1.0,1)",
            [oldest_hour + 60],
        )
        .unwrap();
    writer
        .conn
        .execute(
            "INSERT INTO samples_1h VALUES (1,'local',?1,0,9.0,9.0,9.0,1)",
            [oldest_hour - 3600],
        )
        .unwrap();
    maintain::tick(&writer.conn, now, &HistoryRetention::default()).unwrap();
    assert_eq!(count(&writer, "samples_1h"), 1);
    assert_eq!(
        maintain::watermark(&writer.conn, "samples_pruned_before").unwrap(),
        Some(oldest_hour),
    );
    assert_eq!(
        tiers::owner(&writer.conn, oldest_hour + 61, now).unwrap(),
        SampleOwner::Aggregate {
            tier: TIERS[3],
            keep_raw: false
        },
    );
    maintain::tick(&writer.conn, now + 3600, &HistoryRetention::default()).unwrap();
    assert_eq!(count(&writer, "samples_1h"), 0);
}

#[test]
fn safe_expiry_reclaims_an_over_budget_store_and_readmits_writes() {
    let (mut writer, _) = writer("tiers-capacity-resume");
    writer
        .conn
        .execute(
            "WITH RECURSIVE facts(sequence) AS (
               SELECT 1 UNION ALL SELECT sequence+1 FROM facts WHERE sequence<1200)
             INSERT INTO events(eid,at,node,kind,severity,title,detail)
             SELECT 'expired-'||sequence,?1,'local','test','info','',hex(zeroblob(2048)) FROM facts",
            [T0 - 731 * DAY],
        )
        .unwrap();
    writer
        .conn
        .execute(
            "INSERT INTO events(eid,at,node,kind,severity,title,detail)
             VALUES ('retained',?1,'local','test','info','keep','')",
            [T0 - 729 * DAY],
        )
        .unwrap();
    raw(&writer, T0 - 60, 10.0);
    writer
        .conn
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    let retention = HistoryRetention {
        max_mb: 4,
        ..Default::default()
    };
    maintain::configure_limits(&writer.conn, &retention).unwrap();
    assert!(!maintain::admit_write(&writer.conn, &retention).unwrap());
    let mut resumed = false;
    for _ in 0..20 {
        maintain::tick(&writer.conn, T0 + 300, &retention).unwrap();
        if maintain::admit_write(&writer.conn, &retention).unwrap() {
            resumed = true;
            break;
        }
    }
    assert!(resumed, "legal expiry must recover an over-budget recorder");
    assert_eq!(count(&writer, "events"), 1);
    assert_eq!(
        scalar(
            &writer.conn,
            "SELECT count(*) FROM events WHERE eid='retained'"
        ),
        1
    );
    assert_eq!(count(&writer, "samples_1m"), 1);
    writer
        .commit(&[ev(
            T0 + 300,
            EventKind::LocalFault {
                reason: "resumed".into(),
                latched: true,
            },
        )])
        .unwrap();
    assert_eq!(count(&writer, "events"), 2);
}

#[test]
fn clear_erases_every_tier_and_fences_stale_samples() {
    let (mut writer, _) = writer("tiers-clear");
    let now = crate::storage::now() as i64;
    for tier in TIERS {
        writer
            .conn
            .execute(
                &format!(
                    "INSERT INTO {} VALUES (1,'local',0,0,1.0,1.0,1.0,1)",
                    tier.table
                ),
                [],
            )
            .unwrap();
    }
    maintain::clear(&writer.conn).unwrap();
    writer.forget();
    let floor = maintain::watermark(&writer.conn, tiers::CLEAR_FLOOR)
        .unwrap()
        .unwrap();
    assert!(floor >= now);
    session(&mut writer, 1, floor, None);
    sample(&mut writer, floor - 1, 100.0);
    assert_eq!(count(&writer, "sample_frames"), 0);
    for tier in TIERS {
        assert_eq!(count(&writer, tier.table), 0);
    }
    sample(&mut writer, floor, 100.0);
    assert_eq!(count(&writer, "sample_frames"), 1);
    sample(&mut writer, floor - 731 * DAY, 100.0);
    assert_eq!(count(&writer, "sample_frames"), 1);
}
