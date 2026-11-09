use rusqlite::{params, Connection, OptionalExtension};

const DAY: i64 = 86_400;
pub(crate) const RAW_DAYS: i64 = 7;
pub(crate) const RETAIN_DAYS: i64 = 730;
pub(crate) const RAW_WATERMARK: &str = "rollup_1m_watermark";
pub(crate) const COARSE_WATERMARKS: [&str; 3] = [
    "samples_5m_before",
    "samples_15m_before",
    "samples_1h_before",
];
pub(crate) const CLEAR_FLOOR: &str = "samples_cleared_before";
const TRANSITION_DAYS: [i64; 3] = [30, 90, 365];

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE samples_5m (
  metric INTEGER NOT NULL, node TEXT NOT NULL, bucket INTEGER NOT NULL,
  session_id INTEGER NOT NULL DEFAULT 0,
  min REAL NOT NULL, max REAL NOT NULL, sum REAL NOT NULL, count INTEGER NOT NULL,
  PRIMARY KEY(bucket,metric,node,session_id)) WITHOUT ROWID;
CREATE TABLE samples_15m (
  metric INTEGER NOT NULL, node TEXT NOT NULL, bucket INTEGER NOT NULL,
  session_id INTEGER NOT NULL DEFAULT 0,
  min REAL NOT NULL, max REAL NOT NULL, sum REAL NOT NULL, count INTEGER NOT NULL,
  PRIMARY KEY(bucket,metric,node,session_id)) WITHOUT ROWID;
CREATE TABLE samples_1h (
  metric INTEGER NOT NULL, node TEXT NOT NULL, bucket INTEGER NOT NULL,
  session_id INTEGER NOT NULL DEFAULT 0,
  min REAL NOT NULL, max REAL NOT NULL, sum REAL NOT NULL, count INTEGER NOT NULL,
  PRIMARY KEY(bucket,metric,node,session_id)) WITHOUT ROWID;
"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Tier {
    pub table: &'static str,
    pub resolution: &'static str,
    pub seconds: i64,
}

pub(crate) const TIERS: [Tier; 4] = [
    Tier {
        table: "samples_1m",
        resolution: "1m",
        seconds: 60,
    },
    Tier {
        table: "samples_5m",
        resolution: "5m",
        seconds: 300,
    },
    Tier {
        table: "samples_15m",
        resolution: "15m",
        seconds: 900,
    },
    Tier {
        table: "samples_1h",
        resolution: "1h",
        seconds: 3600,
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TierRange {
    pub tier: Tier,
    pub from: i64,
    pub to: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SampleOwner {
    Raw,
    Aggregate { tier: Tier, keep_raw: bool },
    Expired,
    Cleared,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Compaction {
    pub advanced: Option<(i64, i64)>,
    pub source_rows: usize,
    pub target_rows: usize,
    pub deferred: bool,
}

struct State {
    boundaries: [i64; 4],
    raw_floor: i64,
    expired_floor: i64,
    clear_floor: i64,
}

impl State {
    fn load(conn: &Connection) -> rusqlite::Result<Self> {
        let values: [Option<String>; 7] = conn.query_row(
            "SELECT (SELECT value FROM meta WHERE key=?1),
                    (SELECT value FROM meta WHERE key=?2),
                    (SELECT value FROM meta WHERE key=?3),
                    (SELECT value FROM meta WHERE key=?4),
                    (SELECT value FROM meta WHERE key='raw_pruned_before'),
                    (SELECT value FROM meta WHERE key='samples_pruned_before'),
                    (SELECT value FROM meta WHERE key=?5)",
            params![
                RAW_WATERMARK,
                COARSE_WATERMARKS[0],
                COARSE_WATERMARKS[1],
                COARSE_WATERMARKS[2],
                CLEAR_FLOOR,
            ],
            |row| {
                Ok([
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ])
            },
        )?;
        let mut parsed = [i64::MIN; 7];
        for (index, value) in values.into_iter().enumerate() {
            if let Some(value) = value {
                parsed[index] = value.parse().map_err(|_| invalid_state())?;
            }
        }
        let boundaries = [parsed[0], parsed[1], parsed[2], parsed[3]];
        if boundaries
            .iter()
            .zip(TIERS)
            .any(|(&boundary, tier)| boundary != i64::MIN && boundary % tier.seconds != 0)
            || boundaries.windows(2).any(|pair| pair[0] < pair[1])
        {
            return Err(invalid_state());
        }
        Ok(Self {
            boundaries,
            raw_floor: parsed[4],
            expired_floor: parsed[5],
            clear_floor: parsed[6],
        })
    }

    fn ranges(&self) -> [TierRange; 4] {
        std::array::from_fn(|index| TierRange {
            tier: TIERS[index],
            from: self.boundaries.get(index + 1).copied().unwrap_or(i64::MIN),
            to: self.boundaries[index],
        })
    }
}

fn invalid_state() -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_SCHEMA),
        Some("统计指标分层水位无效".into()),
    )
}

fn aligned(timestamp: i64, seconds: i64) -> i64 {
    timestamp.saturating_sub(timestamp.rem_euclid(seconds))
}

pub(crate) fn ranges(conn: &Connection) -> rusqlite::Result<[TierRange; 4]> {
    Ok(State::load(conn)?.ranges())
}

pub(crate) fn owner(conn: &Connection, timestamp: i64, now: i64) -> rusqlite::Result<SampleOwner> {
    let state = State::load(conn)?;
    if timestamp < state.clear_floor {
        return Ok(SampleOwner::Cleared);
    }
    let expired =
        aligned(now.saturating_sub(RETAIN_DAYS * DAY), TIERS[3].seconds).max(state.expired_floor);
    if timestamp < expired {
        return Ok(SampleOwner::Expired);
    }
    for range in state.ranges() {
        if timestamp >= range.from && timestamp < range.to {
            return Ok(SampleOwner::Aggregate {
                tier: range.tier,
                keep_raw: range.tier == TIERS[0]
                    && timestamp >= now.saturating_sub(RAW_DAYS * DAY).max(state.raw_floor),
            });
        }
    }
    Ok(SampleOwner::Raw)
}

pub(crate) fn compact(conn: &Connection, source: Tier, now: i64) -> rusqlite::Result<Compaction> {
    let index = TIERS[..3]
        .iter()
        .position(|tier| *tier == source)
        .ok_or(rusqlite::Error::InvalidQuery)?;
    let destination = TIERS[index + 1];
    let transaction = conn.unchecked_transaction()?;
    let state = State::load(&transaction)?;
    let previous = state.boundaries[index + 1];
    let complete = state.boundaries[index];
    if complete == i64::MIN {
        return Ok(Compaction::default());
    }
    let target = aligned(
        now.saturating_sub(TRANSITION_DAYS[index] * DAY)
            .min(complete),
        destination.seconds,
    );
    if target <= previous {
        return Ok(Compaction::default());
    }
    let boundary: Option<i64> = transaction
        .query_row(
            &format!(
                "SELECT bucket FROM {} WHERE bucket>=?1 AND bucket<?2
                 ORDER BY bucket,metric,node,session_id LIMIT 1 OFFSET ?3",
                source.table,
            ),
            params![previous, target, super::maintain::BATCH],
            |row| row.get(0),
        )
        .optional()?;
    let end = boundary.map_or(target, |bucket| aligned(bucket, destination.seconds));
    if boundary.is_some() {
        let first: i64 = transaction.query_row(
            &format!(
                "SELECT bucket FROM {} WHERE bucket>=?1 AND bucket<?2
                 ORDER BY bucket,metric,node,session_id LIMIT 1",
                source.table,
            ),
            params![previous, target],
            |row| row.get(0),
        )?;
        if end <= aligned(first, destination.seconds) {
            return Ok(Compaction {
                deferred: true,
                ..Default::default()
            });
        }
    }
    let target_rows = transaction.execute(
        &format!(
            "INSERT INTO {}(metric,node,bucket,session_id,min,max,sum,count)
             SELECT metric,node,bucket-(bucket%?3+?3)%?3,session_id,
                    min(min),max(max),sum(sum),sum(count)
             FROM {} WHERE bucket>=?1 AND bucket<?2
             GROUP BY bucket-(bucket%?3+?3)%?3,metric,node,session_id
             ON CONFLICT(bucket,metric,node,session_id) DO UPDATE SET
               min=excluded.min,max=excluded.max,sum=excluded.sum,count=excluded.count",
            destination.table, source.table,
        ),
        params![previous, end, destination.seconds],
    )?;
    let source_rows = transaction.execute(
        &format!(
            "DELETE FROM {} WHERE bucket>=?1 AND bucket<?2",
            source.table,
        ),
        params![previous, end],
    )?;
    transaction.execute(
        "INSERT INTO meta(key,value) VALUES (?1,?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![COARSE_WATERMARKS[index], end.to_string()],
    )?;
    transaction.commit()?;
    Ok(Compaction {
        advanced: Some((previous, end)),
        source_rows,
        target_rows,
        deferred: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASELINE: &str =
        "CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT NOT NULL) WITHOUT ROWID;
        CREATE TABLE samples_1m (
          metric INTEGER NOT NULL,node TEXT NOT NULL,bucket INTEGER NOT NULL,
          session_id INTEGER NOT NULL DEFAULT 0,
          min REAL NOT NULL,max REAL NOT NULL,sum REAL NOT NULL,count INTEGER NOT NULL,
          PRIMARY KEY(bucket,metric,node,session_id)) WITHOUT ROWID;";

    fn fixture() -> Connection {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(BASELINE).unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        connection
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

    fn seed(connection: &Connection, tier: Tier, bucket: i64, session: i64) {
        connection
            .execute(
                &format!(
                    "INSERT INTO {} VALUES (1,'local',?1,?2,10.0,20.0,30.0,2)",
                    tier.table,
                ),
                params![bucket, session],
            )
            .unwrap();
    }

    fn totals(connection: &Connection, table: &str) -> (usize, Option<f64>, Option<i64>) {
        connection
            .query_row(
                &format!("SELECT count(*),sum(sum),sum(count) FROM {table}"),
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap()
    }

    #[test]
    fn committed_coverage_partitions_aggregates_and_leaves_the_raw_tail() {
        let connection = fixture();
        assert!(ranges(&connection)
            .unwrap()
            .iter()
            .all(|range| range.from == range.to));
        assert_eq!(owner(&connection, 1, 1).unwrap(), SampleOwner::Raw);
        mark(&connection, RAW_WATERMARK, 7200);
        mark(&connection, COARSE_WATERMARKS[0], 6300);
        mark(&connection, COARSE_WATERMARKS[1], 5400);
        mark(&connection, COARSE_WATERMARKS[2], 3600);
        let committed = ranges(&connection).unwrap();
        assert_eq!(
            committed.map(|range| (range.from, range.to)),
            [(6300, 7200), (5400, 6300), (3600, 5400), (i64::MIN, 3600)],
        );
        for timestamp in [0, 3599, 3600, 5399, 5400, 6299, 6300, 7199] {
            assert_eq!(
                committed
                    .iter()
                    .filter(|range| timestamp >= range.from && timestamp < range.to)
                    .count(),
                1,
            );
        }
        assert_eq!(owner(&connection, 7200, 7200).unwrap(), SampleOwner::Raw);
        mark(&connection, COARSE_WATERMARKS[1], 7200);
        assert!(ranges(&connection).is_err());
        mark(&connection, COARSE_WATERMARKS[1], 5401);
        assert!(ranges(&connection).is_err());
        connection
            .execute(
                "UPDATE meta SET value='broken' WHERE key=?1",
                [RAW_WATERMARK],
            )
            .unwrap();
        assert!(owner(&connection, 7000, 7200).is_err());
    }

    #[test]
    fn complete_parent_preserves_weighted_statistics_and_identities() {
        let connection = fixture();
        mark(&connection, RAW_WATERMARK, 3600);
        connection
            .execute_batch(
                "INSERT INTO samples_1m VALUES
                 (1,'a',0,0,2.0,8.0,10.0,2),
                 (1,'a',60,0,20.0,20.0,60.0,3),
                 (1,'a',240,0,4.0,4.0,4.0,1),
                 (1,'a',60,1,100.0,100.0,100.0,1),
                 (1,'b',60,0,200.0,200.0,200.0,1),
                 (10,'a',60,0,300.0,300.0,300.0,1),
                 (1,'a',300,0,9.0,9.0,9.0,1);",
            )
            .unwrap();
        let now = 30 * DAY + 599;
        let report = compact(&connection, TIERS[0], now).unwrap();
        assert_eq!(report.advanced, Some((i64::MIN, 300)));
        assert_eq!((report.source_rows, report.target_rows), (6, 4));
        let merged: (f64, f64, f64, i64) = connection
            .query_row(
                "SELECT min,max,sum,count FROM samples_5m
                 WHERE bucket=0 AND metric=1 AND node='a' AND session_id=0",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(merged, (2.0, 20.0, 74.0, 6));
        assert!((merged.2 / merged.3 as f64 - 74.0 / 6.0).abs() < 1e-12);
        assert_eq!(totals(&connection, "samples_1m"), (1, Some(9.0), Some(1)));
        assert_eq!(
            compact(&connection, TIERS[0], now).unwrap(),
            Compaction::default()
        );
        assert_eq!(totals(&connection, "samples_5m"), (4, Some(674.0), Some(9)));
    }

    #[test]
    fn cascade_waits_for_complete_upstream_and_preserves_negative_alignment() {
        let connection = fixture();
        seed(&connection, TIERS[0], -60, 0);
        seed(&connection, TIERS[0], 0, 0);
        seed(&connection, TIERS[0], 900, 0);
        assert_eq!(
            compact(&connection, TIERS[0], 400 * DAY).unwrap(),
            Compaction::default()
        );
        mark(&connection, RAW_WATERMARK, 1200);
        compact(&connection, TIERS[0], 400 * DAY).unwrap();
        assert_eq!(ranges(&connection).unwrap()[1].to, 1200);
        compact(&connection, TIERS[1], 400 * DAY).unwrap();
        assert_eq!(ranges(&connection).unwrap()[2].to, 900);
        assert_eq!(totals(&connection, "samples_5m"), (1, Some(30.0), Some(2)));
        compact(&connection, TIERS[2], 400 * DAY).unwrap();
        let negative: i64 = connection
            .query_row("SELECT bucket FROM samples_1h", [], |row| row.get(0))
            .unwrap();
        assert_eq!(negative, -3600);
        assert_eq!(ranges(&connection).unwrap()[3].to, 0);
        assert_eq!(totals(&connection, "samples_1h"), (1, Some(30.0), Some(2)));
        assert_eq!(totals(&connection, "samples_15m"), (1, Some(30.0), Some(2)));
    }

    #[test]
    fn every_age_boundary_keeps_the_partial_parent_fine() {
        for index in 0..3 {
            let connection = fixture();
            let source = TIERS[index];
            let destination = TIERS[index + 1];
            let parent = 7200;
            mark(&connection, RAW_WATERMARK, 14_400);
            for key in &COARSE_WATERMARKS[..index] {
                mark(&connection, key, 14_400);
            }
            seed(&connection, source, parent, 0);
            seed(&connection, source, parent + destination.seconds, 0);
            let age = TRANSITION_DAYS[index] * DAY;
            compact(&connection, source, age + parent + destination.seconds - 1).unwrap();
            assert_eq!(totals(&connection, destination.table).0, 0);
            assert_eq!(totals(&connection, source.table).0, 2);
            compact(&connection, source, age + parent + destination.seconds).unwrap();
            assert_eq!(totals(&connection, destination.table).0, 1);
            assert_eq!(totals(&connection, source.table).0, 1);
            assert_eq!(
                ranges(&connection).unwrap()[index + 1].to,
                parent + destination.seconds
            );
        }
    }

    #[test]
    fn empty_completed_intervals_advance_without_fabricating_samples() {
        let connection = fixture();
        mark(&connection, RAW_WATERMARK, 10_800);
        for tier in &TIERS[..3] {
            let report = compact(&connection, *tier, 500 * DAY).unwrap();
            assert_eq!(report.advanced, Some((i64::MIN, 10_800)));
            assert_eq!((report.source_rows, report.target_rows), (0, 0));
        }
        assert_eq!(
            owner(&connection, 10_799, 500 * DAY).unwrap(),
            SampleOwner::Aggregate {
                tier: TIERS[3],
                keep_raw: false
            },
        );
        assert_eq!(
            owner(&connection, 10_800, 500 * DAY).unwrap(),
            SampleOwner::Raw
        );
    }

    #[test]
    fn row_budget_never_splits_a_dense_parent() {
        let connection = fixture();
        mark(&connection, RAW_WATERMARK, 900);
        for session in 0..=super::super::maintain::BATCH {
            seed(&connection, TIERS[0], 0, session);
        }
        let report = compact(&connection, TIERS[0], 31 * DAY).unwrap();
        assert!(report.deferred);
        assert_eq!(report.advanced, None);
        assert_eq!(totals(&connection, "samples_5m").0, 0);
        assert_eq!(ranges(&connection).unwrap()[1].to, i64::MIN);
        connection
            .execute(
                "DELETE FROM samples_1m WHERE session_id=?1",
                [super::super::maintain::BATCH],
            )
            .unwrap();
        seed(&connection, TIERS[0], 300, 0);
        let report = compact(&connection, TIERS[0], 31 * DAY).unwrap();
        assert_eq!(report.advanced, Some((i64::MIN, 300)));
        assert_eq!(report.source_rows, super::super::maintain::BATCH as usize);
        assert_eq!(totals(&connection, "samples_1m").0, 1);
        compact(&connection, TIERS[0], 31 * DAY).unwrap();
        assert_eq!(totals(&connection, "samples_1m").0, 0);
    }

    #[test]
    fn failures_at_each_compaction_mutation_leave_original_authority() {
        for failure in [
            "CREATE TRIGGER fail BEFORE INSERT ON samples_5m BEGIN SELECT RAISE(ABORT,'target'); END;",
            "CREATE TRIGGER fail BEFORE DELETE ON samples_1m BEGIN SELECT RAISE(ABORT,'source'); END;",
            "CREATE TRIGGER fail BEFORE INSERT ON meta WHEN NEW.key='samples_5m_before' BEGIN SELECT RAISE(ABORT,'watermark'); END;",
            "PRAGMA foreign_keys=ON;
             CREATE TABLE parent(id INTEGER PRIMARY KEY);
             CREATE TABLE pending(parent INTEGER REFERENCES parent(id) DEFERRABLE INITIALLY DEFERRED);
             CREATE TRIGGER fail AFTER INSERT ON samples_5m BEGIN INSERT INTO pending VALUES (1); END;",
        ] {
            let connection = fixture();
            seed(&connection, TIERS[0], 0, 1);
            mark(&connection, RAW_WATERMARK, 600);
            connection.execute_batch(failure).unwrap();
            assert!(compact(&connection, TIERS[0], 31 * DAY).is_err());
            assert_eq!(totals(&connection, "samples_1m"), (1, Some(30.0), Some(2)));
            assert_eq!(totals(&connection, "samples_5m").0, 0);
            assert_eq!(ranges(&connection).unwrap()[1].to, i64::MIN);
            connection.execute_batch("DROP TRIGGER fail").unwrap();
            compact(&connection, TIERS[0], 31 * DAY).unwrap();
            assert_eq!(totals(&connection, "samples_1m").0, 0);
            assert_eq!(totals(&connection, "samples_5m"), (1, Some(30.0), Some(2)));
            assert_eq!(compact(&connection, TIERS[0], 31 * DAY).unwrap(), Compaction::default());
        }
    }

    #[test]
    fn committed_compaction_survives_reopen_and_readers_keep_one_owner() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "bilistream-history-tiers-{}-{unique}.sqlite",
            std::process::id(),
        ));
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        connection.execute_batch(BASELINE).unwrap();
        connection.execute_batch(SCHEMA).unwrap();
        mark(&connection, RAW_WATERMARK, 600);
        seed(&connection, TIERS[0], 0, 0);
        seed(&connection, TIERS[0], 60, 0);
        let reader =
            Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        reader.execute_batch("BEGIN").unwrap();
        let before = ranges(&reader).unwrap();
        assert_eq!(totals(&reader, "samples_1m"), (2, Some(60.0), Some(4)));
        compact(&connection, TIERS[0], 31 * DAY).unwrap();
        assert_eq!(ranges(&reader).unwrap(), before);
        assert_eq!(totals(&reader, "samples_1m"), (2, Some(60.0), Some(4)));
        assert_eq!(totals(&reader, "samples_5m").0, 0);
        reader.execute_batch("COMMIT").unwrap();
        let after = ranges(&reader).unwrap();
        assert_eq!(after[1].to, 600);
        assert_eq!(totals(&reader, "samples_1m").0, 0);
        assert_eq!(totals(&reader, "samples_5m"), (1, Some(60.0), Some(4)));
        drop(reader);
        drop(connection);
        let reopened = Connection::open(&path).unwrap();
        assert_eq!(ranges(&reopened).unwrap(), after);
        assert_eq!(totals(&reopened, "samples_5m"), (1, Some(60.0), Some(4)));
        assert_eq!(
            compact(&reopened, TIERS[0], 31 * DAY).unwrap(),
            Compaction::default()
        );
        drop(reopened);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn late_samples_follow_committed_tiers_and_clear_or_expiry_fences() {
        let connection = fixture();
        let now = 800 * DAY;
        let recent = now - 2 * DAY;
        mark(&connection, RAW_WATERMARK, recent);
        mark(&connection, COARSE_WATERMARKS[0], now - 40 * DAY);
        mark(&connection, COARSE_WATERMARKS[1], now - 100 * DAY);
        mark(&connection, COARSE_WATERMARKS[2], now - 400 * DAY);
        for (timestamp, tier, keep_raw) in [
            (now - 3 * DAY, TIERS[0], true),
            (now - 10 * DAY, TIERS[0], false),
            (now - 31 * DAY, TIERS[0], false),
            (now - 50 * DAY, TIERS[1], false),
            (now - 200 * DAY, TIERS[2], false),
            (now - 500 * DAY, TIERS[3], false),
            (now - 730 * DAY, TIERS[3], false),
        ] {
            assert_eq!(
                owner(&connection, timestamp, now).unwrap(),
                SampleOwner::Aggregate { tier, keep_raw },
            );
        }
        assert_eq!(owner(&connection, recent, now).unwrap(), SampleOwner::Raw);
        assert_eq!(
            owner(&connection, now - 731 * DAY, now).unwrap(),
            SampleOwner::Expired
        );
        mark(&connection, "raw_pruned_before", now - 3 * DAY + 1);
        assert_eq!(
            owner(&connection, now - 3 * DAY, now).unwrap(),
            SampleOwner::Aggregate {
                tier: TIERS[0],
                keep_raw: false
            },
        );
        mark(&connection, "samples_pruned_before", now - 500 * DAY + 1);
        assert_eq!(
            owner(&connection, now - 500 * DAY, now).unwrap(),
            SampleOwner::Expired
        );
        connection.execute("DELETE FROM meta", []).unwrap();
        mark(&connection, CLEAR_FLOOR, now);
        assert_eq!(
            owner(&connection, now - 1, now).unwrap(),
            SampleOwner::Cleared
        );
        assert_eq!(owner(&connection, now, now).unwrap(), SampleOwner::Raw);
        assert!(ranges(&connection)
            .unwrap()
            .iter()
            .all(|range| range.from == range.to));
    }

    #[test]
    fn raw_age_is_exact_while_final_expiry_preserves_the_straddling_hour() {
        let connection = fixture();
        let now = 800 * DAY + 37;
        mark(&connection, RAW_WATERMARK, 800 * DAY);
        let raw_boundary = now - RAW_DAYS * DAY;
        for (timestamp, keep_raw) in [(raw_boundary - 1, false), (raw_boundary, true)] {
            assert_eq!(
                owner(&connection, timestamp, now).unwrap(),
                SampleOwner::Aggregate {
                    tier: TIERS[0],
                    keep_raw
                },
            );
        }
        let oldest_parent = 70 * DAY;
        assert_eq!(
            owner(&connection, oldest_parent - 1, now).unwrap(),
            SampleOwner::Expired,
        );
        assert_eq!(
            owner(&connection, oldest_parent, now).unwrap(),
            SampleOwner::Aggregate {
                tier: TIERS[0],
                keep_raw: false
            },
        );
        assert_eq!(
            owner(&connection, oldest_parent, now + 3600).unwrap(),
            SampleOwner::Expired,
        );
    }
}
