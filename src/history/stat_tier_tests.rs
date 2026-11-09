use super::*;
use crate::history::tiers::{self, Tier, COARSE_WATERMARKS, RAW_WATERMARK, TIERS};

fn database() -> Connection {
    crate::history::schema::open_rw(std::path::Path::new(":memory:")).unwrap()
}

fn request(from: i64, to: i64, tier: &str, max_points: usize) -> Query {
    Query {
        from,
        to,
        tier: Some(tier.into()),
        metrics: vec!["bitrate".into()],
        max_points,
        ..Default::default()
    }
}

fn mark(conn: &Connection, key: &str, value: i64) {
    conn.execute(
        "INSERT INTO meta(key,value) VALUES(?1,?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, value.to_string()],
    )
    .unwrap();
}

fn boundaries(conn: &Connection) {
    for (key, value) in [
        (RAW_WATERMARK, 7200),
        (COARSE_WATERMARKS[0], 6300),
        (COARSE_WATERMARKS[1], 5400),
        (COARSE_WATERMARKS[2], 3600),
    ] {
        mark(conn, key, value);
    }
}

fn aggregate(conn: &Connection, tier: Tier, bucket: i64, identity: (i64, &str, i64), cell: Cell) {
    conn.execute(
        &format!(
            "INSERT INTO {}(bucket,metric,node,session_id,min,max,sum,count)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8)",
            tier.table,
        ),
        params![bucket, identity.0, identity.1, identity.2, cell.0, cell.1, cell.2, cell.3],
    )
    .unwrap();
}

fn raw_sample(conn: &Connection, timestamp: i64, identity: (i64, &str, i64), value: f64) {
    conn.execute(
        "INSERT INTO samples_raw(ts,metric,node,session_id,min,max,sum,count)
         VALUES(?1,?2,?3,?4,?5,?5,?5,1)",
        params![timestamp, identity.0, identity.1, identity.2, value],
    )
    .unwrap();
}

fn totals(parts: &StatsParts) -> (f64, i64) {
    parts.series["bitrate"]
        .iter()
        .flatten()
        .fold((0.0, 0), |(sum, count), cell| {
            (sum + cell.2, count + cell.3)
        })
}

#[test]
fn four_committed_tiers_and_raw_tail_count_each_identity_once() {
    let conn = database();
    boundaries(&conn);
    conn.execute_batch(
        "INSERT INTO sessions(id,eid,node,boot_id,seq,platform,channel_id,channel_name,
          started_at,last_seen_at) VALUES
          (1,'session1','a',1,1,'YT','c','name',1200,7400),
          (2,'session2','a',1,2,'YT','c','name',1200,7400);",
    )
    .unwrap();
    let identity = (1, "a", 1);
    aggregate(&conn, TIERS[3], 0, identity, (2.0, 8.0, 10.0, 2));
    aggregate(&conn, TIERS[2], 3600, identity, (20.0, 20.0, 60.0, 3));
    aggregate(&conn, TIERS[1], 5400, identity, (4.0, 4.0, 4.0, 1));
    aggregate(&conn, TIERS[0], 6300, identity, (9.0, 9.0, 9.0, 1));
    raw_sample(&conn, 7200, identity, 30.0);
    for (tier, bucket) in [
        (TIERS[0], 0),
        (TIERS[1], 0),
        (TIERS[2], 0),
        (TIERS[3], 3600),
        (TIERS[0], 7200),
    ] {
        aggregate(&conn, tier, bucket, identity, (999.0, 999.0, 999.0, 1));
    }
    for timestamp in [1200, 3600, 6300] {
        raw_sample(&conn, timestamp, identity, 999.0);
    }
    for (metric, node, session, value) in [
        (1, "b", 1, 100.0),
        (1, "a", 2, 200.0),
        (10, "a", 1, 300.0),
        (1, "a", 0, 400.0),
    ] {
        aggregate(
            &conn,
            TIERS[3],
            0,
            (metric, node, session),
            (value, value, value, 1),
        );
    }
    let mut query = request(1200, 7400, "1h", 4);
    query.session = Some("session1".into());
    let parts = stats(&conn, &query, "1h", Some("a")).unwrap();
    assert_eq!(parts.resolution, "1h");
    assert_eq!((parts.start, parts.step, parts.n), (0, 3600, 3));
    assert_eq!((parts.requested_from, parts.requested_to), (1200, 7400));
    assert_eq!((parts.effective_from, parts.effective_to), (0, 7400));
    assert_eq!(
        parts.series["bitrate"],
        vec![
            Some((2.0, 8.0, 10.0, 2)),
            Some((4.0, 20.0, 73.0, 5)),
            Some((30.0, 30.0, 30.0, 1)),
        ]
    );
    assert_eq!(totals(&parts), (113.0, 8));
    assert!(stats_matches_query(&parts, &query));
    assert!(conn.is_autocommit());
}

#[test]
fn coarse_edges_expand_only_to_actual_intersecting_parent_buckets() {
    for (tier, bucket, from, to) in [
        (TIERS[0], 6300, 6305, 6310),
        (TIERS[1], 5400, 5405, 5410),
        (TIERS[2], 3600, 3605, 3610),
        (TIERS[3], 0, 1205, 1210),
    ] {
        let conn = database();
        boundaries(&conn);
        aggregate(&conn, tier, bucket, (1, "local", 0), (2.0, 8.0, 10.0, 2));
        aggregate(
            &conn,
            tier,
            bucket + tier.seconds,
            (1, "local", 0),
            (99.0, 99.0, 99.0, 1),
        );
        let query = request(from, to, tier.resolution, 1000);
        let parts = stats(&conn, &query, tier.resolution, None).unwrap();
        assert_eq!(parts.resolution, tier.resolution);
        assert_eq!(
            (parts.effective_from, parts.effective_to),
            (bucket, bucket + tier.seconds)
        );
        assert_eq!(totals(&parts), (10.0, 2));
        assert!(stats_matches_query(&parts, &query));
        let rendered = render_stats(&parts);
        assert_eq!(
            rendered["requested_range"],
            serde_json::json!({"from": from, "to": to})
        );
        assert_eq!(
            rendered["effective_range"],
            serde_json::json!({"from": bucket, "to": bucket + tier.seconds})
        );
        assert_eq!(rendered["step"], tier.seconds);
        assert_eq!(rendered["ts"], serde_json::json!([bucket]));
        let absent = stats(&conn, &query, tier.resolution, Some("absent")).unwrap();
        assert_eq!(absent.resolution, "raw");
        assert_eq!((absent.effective_from, absent.effective_to), (from, to));
        assert!(absent.series["bitrate"].iter().all(Option::is_none));
    }
    let conn = database();
    for key in [
        RAW_WATERMARK,
        COARSE_WATERMARKS[0],
        COARSE_WATERMARKS[1],
        COARSE_WATERMARKS[2],
    ] {
        mark(&conn, key, 0);
    }
    aggregate(&conn, TIERS[3], -3600, (1, "local", 0), (7.0, 7.0, 7.0, 1));
    let query = request(-45, -15, "1h", 1000);
    let parts = stats(&conn, &query, "1h", None).unwrap();
    assert_eq!(
        (parts.start, parts.effective_from, parts.effective_to),
        (-3600, -3600, 0)
    );
    assert!(stats_matches_query(&parts, &query));
}

#[test]
fn backlog_precision_is_actual_and_independent_of_the_display_grid() {
    let conn = database();
    mark(&conn, RAW_WATERMARK, 7200);
    aggregate(&conn, TIERS[0], 0, (1, "local", 0), (2.0, 8.0, 10.0, 2));
    aggregate(&conn, TIERS[0], 60, (1, "local", 0), (20.0, 20.0, 60.0, 3));
    aggregate(
        &conn,
        TIERS[3],
        0,
        (1, "local", 0),
        (999.0, 999.0, 999.0, 1),
    );
    raw_sample(&conn, 10, (1, "local", 0), 999.0);
    let query = request(5, 65, "1h", 1000);
    let parts = stats(&conn, &query, "1h", None).unwrap();
    assert_eq!(parts.resolution, "1m");
    assert_eq!(parts.step, 3600);
    assert_eq!((parts.effective_from, parts.effective_to), (0, 120));
    assert_eq!(totals(&parts), (70.0, 5));
    assert!(stats_matches_query(&parts, &query));
    let pending = database();
    aggregate(
        &pending,
        TIERS[0],
        0,
        (1, "local", 0),
        (999.0, 999.0, 999.0, 1),
    );
    raw_sample(&pending, 10, (1, "local", 0), 7.0);
    let parts = stats(&pending, &query, "1h", None).unwrap();
    assert_eq!(parts.resolution, "raw");
    assert_eq!((parts.effective_from, parts.effective_to), (5, 65));
    assert_eq!(totals(&parts), (7.0, 1));
}

#[test]
fn coarser_input_fails_an_incompatible_grid_only_when_it_contributes_data() {
    let conn = database();
    boundaries(&conn);
    aggregate(&conn, TIERS[3], 0, (1, "local", 0), (2.0, 8.0, 10.0, 2));
    let mut query = request(1205, 1210, "1m", 1000);
    let error = stats(&conn, &query, "1m", None).unwrap_err();
    assert_eq!(
        error.sqlite_error_code(),
        Some(rusqlite::ErrorCode::TypeMismatch)
    );
    assert!(error.to_string().contains("1h"));
    assert!(conn.is_autocommit());
    query.metrics = vec!["fps".into()];
    let empty = stats(&conn, &query, "1m", None).unwrap();
    assert_eq!(empty.resolution, "raw");
    assert!(stats_matches_query(&empty, &query));
}

#[test]
fn raw_preference_and_retention_boundaries_preserve_an_unrolled_tail_once() {
    let conn = database();
    mark(&conn, RAW_WATERMARK, 180);
    for (bucket, value) in [(0, 10.0), (60, 20.0), (120, 30.0)] {
        aggregate(
            &conn,
            TIERS[0],
            bucket,
            (1, "local", 0),
            (value, value, value, 1),
        );
        raw_sample(&conn, bucket + 10, (1, "local", 0), value);
    }
    raw_sample(&conn, 190, (1, "local", 0), 40.0);
    let mut query = request(0, 240, "raw", 5);
    let raw = stats(&conn, &query, "raw", None).unwrap();
    assert_eq!(raw.resolution, "raw");
    assert_eq!(totals(&raw), (100.0, 4));
    mark(&conn, "raw_pruned_before", 61);
    let mixed = stats(&conn, &query, "raw", None).unwrap();
    assert_eq!(mixed.resolution, "1m");
    assert_eq!(totals(&mixed), (100.0, 4));
    assert!(stats_matches_query(&mixed, &query));
    query.raw_from = Some(300);
    let backlog = stats(&conn, &query, "raw", None).unwrap();
    assert_eq!(backlog.resolution, "1m");
    assert_eq!(totals(&backlog), (100.0, 4));
}

#[test]
fn grid_is_aligned_and_bounded_for_two_years_and_local_clamps() {
    let now = 800 * DAY + 37;
    for days in [7, 30, 90, 365, 730] {
        for tier in ["raw", "1m", "5m", "15m", "1h"] {
            for points in [2, 3, 7, 1000, 2000] {
                let query = request(now - days * DAY, now, tier, points);
                let part = empty_stats(&query, tier);
                let seconds = stats_resolution_seconds(tier).unwrap();
                assert!(part.n <= points);
                assert_eq!(part.step % seconds, 0);
                assert_eq!(part.start.rem_euclid(part.step), 0);
                assert!(part.start <= query.from);
                assert!(part.start + part.n as i64 * part.step >= query.to);
                assert!(stats_matches_query(&part, &query));
            }
        }
    }
    let conn = database();
    raw_sample(&conn, now - 100, (1, "local", 0), 17.0);
    let original = request(now - 2 * DAY, now, "1m", 1000);
    let mut local = original.clone();
    local.query_from = Some(original.from);
    local.from = now - DAY;
    let part = stats(&conn, &local, "1m", None).unwrap();
    assert!(stats_matches_query(&part, &original));
    assert_eq!(part.requested_from, original.from);
    assert_eq!(totals(&part), (17.0, 1));
}

#[test]
fn peer_parts_require_version_identity_metrics_and_valid_cells() {
    let conn = database();
    boundaries(&conn);
    aggregate(&conn, TIERS[3], 0, (1, "local", 0), (1.0, 7.0, 8.0, 2));
    let query = request(1205, 1210, "1h", 1000);
    let coarse = stats(&conn, &query, "1h", None).unwrap();
    let fine_conn = database();
    mark(&fine_conn, RAW_WATERMARK, 7200);
    aggregate(
        &fine_conn,
        TIERS[0],
        1200,
        (1, "local", 0),
        (10.0, 10.0, 30.0, 3),
    );
    let fine = stats(&fine_conn, &query, "1h", None).unwrap();
    let empty = empty_stats(&query, "1h");
    for parts in [
        vec![empty.clone(), coarse.clone(), fine.clone()],
        vec![fine, coarse.clone(), empty],
    ] {
        let merged = merge_stats(parts).unwrap();
        assert_eq!(merged.resolution, "1h");
        assert_eq!(totals(&merged), (38.0, 5));
        assert_eq!(render_stats(&merged)["series"]["bitrate"]["mean"][0], 7.6);
        assert!(stats_matches_query(&merged, &query));
    }
    let mut old = serde_json::to_value(&coarse).unwrap();
    old.as_object_mut().unwrap().remove("version");
    let old: StatsParts = serde_json::from_value(old).unwrap();
    assert_eq!(old.version, 0);
    assert!(!stats_matches_query(&old, &query));
    assert!(merge_stats(vec![old, coarse.clone()]).is_none());
    for invalid_cell in [
        (1.0, 7.0, 8.0, 0),
        (1.0, 7.0, 8.0, -1),
        (8.0, 7.0, 8.0, 1),
        (1.0, 7.0, f64::INFINITY, 1),
        (f64::NAN, 7.0, 8.0, 1),
    ] {
        let mut invalid = coarse.clone();
        invalid.series.get_mut("bitrate").unwrap()[0] = Some(invalid_cell);
        assert!(!stats_matches_query(&invalid, &query));
        assert!(merge_stats(vec![invalid, coarse.clone()]).is_none());
    }
    let mut wrong_metric = coarse.clone();
    wrong_metric
        .series
        .insert("fps".into(), vec![None; coarse.n]);
    assert!(!stats_matches_query(&wrong_metric, &query));
    assert!(merge_stats(vec![wrong_metric, coarse.clone()]).is_none());
    let mut wrong_identity = coarse.clone();
    wrong_identity.requested_from += 1;
    assert!(!stats_matches_query(&wrong_identity, &query));
    let mut wrong_bounds = coarse.clone();
    wrong_bounds.effective_to = 3601;
    assert!(!stats_matches_query(&wrong_bounds, &query));
    let mut large = coarse.clone();
    large.series.get_mut("bitrate").unwrap()[0] = Some((f64::MAX, f64::MAX, f64::MAX, 1));
    assert!(render_stats(&large)["series"]["bitrate"]["mean"][0]
        .as_f64()
        .unwrap()
        .is_finite());
    assert!(merge_stats(vec![large.clone(), large]).is_none());
    let mut count_overflow = coarse.clone();
    count_overflow.series.get_mut("bitrate").unwrap()[0] = Some((1.0, 7.0, 8.0, i64::MAX));
    assert!(merge_stats(vec![count_overflow, coarse]).is_none());
}

#[test]
fn compaction_and_late_writer_samples_change_precision_without_double_counting() {
    use crate::history::event::{Event, EventKind};
    use crate::history::writer::Writer;

    let now = crate::storage::now() as i64;
    let start = (now - 40 * DAY).div_euclid(300) * 300;
    let mut writer = Writer::new(database(), "local", 7);
    writer
        .apply(&Event {
            at: start as u64,
            kind: EventKind::ProcessStarted { version: "test" },
        })
        .unwrap();
    writer
        .apply(&Event {
            at: start as u64,
            kind: EventKind::SessionStarted {
                seq: 1,
                platform: "YT",
                channel_id: "channel".into(),
                channel_name: "Channel".into(),
                title: None,
                live_key: None,
                area_v2: None,
                room: 1,
                source_id: None,
            },
        })
        .unwrap();
    let sample = |timestamp, value| Event {
        at: timestamp as u64,
        kind: EventKind::StatsSample {
            seq: 1,
            bitrate_kbps: (value, value, value),
            fps: None,
            speed: None,
        },
    };
    writer.apply(&sample(start + 10, 10.0)).unwrap();
    crate::history::maintain::rollup_1m(&writer.conn, start + 420).unwrap();
    let query = request(start, start + 300, "5m", 1000);
    let fine = stats(&writer.conn, &query, "5m", None).unwrap();
    assert_eq!(fine.resolution, "1m");
    assert_eq!(totals(&fine), (10.0, 1));
    tiers::compact(&writer.conn, TIERS[0], now).unwrap();
    let coarse = stats(&writer.conn, &query, "5m", None).unwrap();
    assert_eq!(coarse.resolution, "5m");
    assert_eq!(totals(&coarse), (10.0, 1));
    writer.apply(&sample(start + 20, 30.0)).unwrap();
    let corrected = stats(&writer.conn, &query, "5m", None).unwrap();
    assert_eq!(corrected.resolution, "5m");
    assert_eq!(corrected.series["bitrate"][0], Some((10.0, 30.0, 40.0, 2)));
    assert_eq!(
        writer
            .conn
            .query_row("SELECT count(*) FROM samples_1m", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert!(stats_matches_query(&corrected, &query));
}

#[test]
fn a_reader_snapshot_keeps_one_authoritative_tier_across_compaction() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "bilistream-stats-tiers-{}-{unique}.sqlite",
        std::process::id()
    ));
    let writer = crate::history::schema::open_rw(&path).unwrap();
    mark(&writer, RAW_WATERMARK, 600);
    aggregate(&writer, TIERS[0], 0, (1, "local", 0), (2.0, 8.0, 10.0, 2));
    aggregate(
        &writer,
        TIERS[0],
        60,
        (1, "local", 0),
        (20.0, 20.0, 60.0, 3),
    );
    let reader = crate::history::schema::open_ro(&path).unwrap();
    let query = request(0, 300, "5m", 1000);
    let snapshot = reader.unchecked_transaction().unwrap();
    let before = stats(&snapshot, &query, "5m", None).unwrap();
    assert_eq!(before.resolution, "1m");
    assert!(!reader.is_autocommit());
    tiers::compact(&writer, TIERS[0], 31 * DAY).unwrap();
    assert_eq!(stats(&snapshot, &query, "5m", None).unwrap(), before);
    snapshot.commit().unwrap();
    let after = stats(&reader, &query, "5m", None).unwrap();
    assert_eq!(after.resolution, "5m");
    assert_eq!(totals(&after), totals(&before));
    assert_eq!(after.series, before.series);
    drop(reader);
    drop(writer);
    std::fs::remove_file(path).unwrap();
}
