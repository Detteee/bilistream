use super::*;
use crate::history::{
    event::{Event, EventKind},
    maintain, schema, tiers,
    writer::Writer,
};

fn database() -> Connection {
    schema::open_rw(std::path::Path::new(":memory:")).unwrap()
}

fn mark(conn: &Connection, key: &str, value: i64) {
    conn.execute(
        "INSERT INTO meta(key,value) VALUES(?1,?2)
         ON CONFLICT(key) DO UPDATE SET value=excluded.value",
        params![key, value.to_string()],
    )
    .unwrap();
}

fn session(conn: &Connection, id: i64, from: i64, to: i64) {
    conn.execute(
        "INSERT INTO sessions(id,eid,node,boot_id,seq,platform,channel_id,channel_name,
          started_at,last_seen_at,ended_at,end_reason)
         VALUES(?1,'session:'||?1,'local',1,?1,'YT','channel','Channel',?2,?3,?3,'source_ended')",
        params![id, from, to],
    )
    .unwrap();
}

fn raw(conn: &Connection, metric: i64, session: i64, at: i64, value: f64) {
    conn.execute(
        "INSERT INTO samples_raw(metric,node,ts,session_id,min,max,sum,count)
         VALUES(?1,'local',?2,?3,?4,?4,?4,1)",
        params![metric, at, session, value],
    )
    .unwrap();
}

fn range_kpis(conn: &Connection, from: i64, to: i64, now: i64) -> KpiParts {
    kpis(
        conn,
        &load_sessions(conn, from, to, now).unwrap(),
        from,
        to,
        now,
    )
    .unwrap()
}

#[test]
fn retained_raw_peak_is_exact_when_a_minute_bucket_crosses_the_slice() {
    let conn = database();
    session(&conn, 1, 0, 100);
    raw(&conn, 10, 1, 10, 900.0);
    raw(&conn, 10, 1, 30, 200.0);
    maintain::rollup_1m(&conn, 240).unwrap();
    let result = range_kpis(&conn, 20, 50, 240);
    assert_eq!(result.online_peak, Some(200.0));
    assert_eq!(result.online_peak_unavailable, None);
    assert_eq!(online_peak(&conn, 1, 0, 101).unwrap(), Some(900.0));
    let rendered = render_kpis(&result);
    assert_eq!(rendered["online_peak"], 200.0);
    assert!(rendered["online_peak_unavailable"].is_null());
}

#[test]
fn retained_raw_peak_is_exact_inside_the_retention_boundary_minute() {
    let conn = database();
    session(&conn, 1, 0, 100);
    raw(&conn, 10, 1, 10, 900.0);
    raw(&conn, 10, 1, 30, 200.0);
    maintain::rollup_1m(&conn, 240).unwrap();
    let now = 7 * DAY + 17;
    let result = range_kpis(&conn, 20, 50, now);
    assert_eq!(result.online_peak, Some(200.0));
    assert_eq!(result.online_peak_unavailable, None);
    mark(&conn, "raw_pruned_before", 25);
    let result = range_kpis(&conn, 25, 50, now);
    assert_eq!(result.online_peak, Some(200.0));
    assert_eq!(result.online_peak_unavailable, None);
}

#[test]
fn clipped_coarse_peak_is_unavailable_and_whole_session_keeps_its_first_hour() {
    let conn = database();
    session(&conn, 1, 1200, 4200);
    session(&conn, 2, 0, 1000);
    mark(&conn, tiers::RAW_WATERMARK, 7200);
    for key in tiers::COARSE_WATERMARKS {
        mark(&conn, key, 7200);
    }
    conn.execute_batch(
        "INSERT INTO samples_1h(metric,node,bucket,session_id,min,max,sum,count) VALUES
         (10,'local',0,1,200,900,1100,2),
         (10,'local',3600,1,300,300,300,1),
         (10,'local',0,2,9999,9999,9999,1);",
    )
    .unwrap();
    raw(&conn, 10, 1, 1500, 8888.0);
    let whole = range_kpis(&conn, 1200, 4200, 500 * DAY);
    assert_eq!(whole.online_peak, Some(900.0));
    assert_eq!(whole.online_peak_unavailable, None);
    assert_eq!(online_peak(&conn, 1, 1200, 4201).unwrap(), Some(900.0));
    for (from, to) in [(1500, 4200), (1200, 3700), (1500, 3700)] {
        let clipped = range_kpis(&conn, from, to, 500 * DAY);
        assert_eq!(clipped.online_peak, None);
        assert_eq!(
            clipped.online_peak_unavailable.as_deref(),
            Some("聚合桶跨越所选时间边界")
        );
        let mut merged = KpiParts {
            online_peak: Some(2000.0),
            ..Default::default()
        };
        merge_kpis(&mut merged, clipped);
        assert_eq!(merged.online_peak, None);
        assert!(merged.online_peak_unavailable.is_some());
        merge_kpis(
            &mut merged,
            KpiParts {
                online_peak: Some(3000.0),
                ..Default::default()
            },
        );
        assert_eq!(merged.online_peak, None);
    }
    let aligned = range_kpis(&conn, 3600, 4200, 500 * DAY);
    assert_eq!(aligned.online_peak, Some(300.0));
    assert_eq!(aligned.online_peak_unavailable, None);
    let query = Query {
        from: 1200,
        to: 4200,
        id: Some("session:1".into()),
        limit: 50,
        ..Default::default()
    };
    let page = sessions(&conn, &query, 500 * DAY).unwrap();
    assert_eq!(
        page.items[0].bili.as_ref().unwrap().online_peak,
        Some(900.0)
    );
    assert_eq!(page.items[0].median_bitrate_kbps, None);
    assert_eq!(page.items[0].median_bitrate_basis, None);
}

#[test]
fn median_basis_tracks_raw_frames_and_complete_minute_means() {
    let conn = database();
    session(&conn, 1, 0, 120);
    raw(&conn, 1, 1, 10, 10.0);
    raw(&conn, 1, 1, 20, 20.0);
    raw(&conn, 1, 1, 70, 100.0);
    maintain::rollup_1m(&conn, 300).unwrap();
    assert_eq!(
        median_bitrate(&conn, 1, 0, 120, 300).unwrap(),
        (Some(20.0), Some("raw_frames"))
    );
    assert_eq!(
        median_bitrate(&conn, 1, 0, 120, 10 * DAY).unwrap(),
        (Some(58.0), Some("minute_means"))
    );
    let query = Query {
        from: 0,
        to: 121,
        id: Some("session:1".into()),
        limit: 50,
        ..Default::default()
    };
    let raw_page = sessions(&conn, &query, 300).unwrap();
    assert_eq!(
        raw_page.items[0].median_bitrate_basis.as_deref(),
        Some("raw_frames")
    );
    let minute_page = sessions(&conn, &query, 10 * DAY).unwrap();
    assert_eq!(
        minute_page.items[0].median_bitrate_basis.as_deref(),
        Some("minute_means")
    );
}

#[test]
fn old_late_samples_choose_complete_minute_means_over_incomplete_surviving_raw() {
    let now = crate::storage::now() as i64;
    let start = (now - 10 * DAY).div_euclid(60) * 60;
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
    maintain::rollup_1m(&writer.conn, start + 240).unwrap();
    writer.apply(&sample(start + 20, 30.0)).unwrap();
    let id: i64 = writer
        .conn
        .query_row("SELECT id FROM sessions", [], |row| row.get(0))
        .unwrap();
    assert_eq!(
        writer
            .conn
            .query_row("SELECT sum(b_sum) FROM sample_frames", [], |row| row
                .get::<_, f64>(0))
            .unwrap(),
        10.0
    );
    assert_eq!(
        median_bitrate(&writer.conn, id, start, start + 60, now).unwrap(),
        (Some(20.0), Some("minute_means"))
    );
}

#[test]
fn pruned_sample_coverage_cannot_present_a_partial_median_or_peak() {
    let conn = database();
    session(&conn, 1, 0, 120);
    raw(&conn, 1, 1, 70, 100.0);
    raw(&conn, 10, 1, 70, 500.0);
    maintain::rollup_1m(&conn, 300).unwrap();
    mark(&conn, "samples_pruned_before", 60);
    assert_eq!(
        median_bitrate(&conn, 1, 0, 120, 10 * DAY).unwrap(),
        (None, None)
    );
    assert_eq!(online_peak(&conn, 1, 0, 121).unwrap(), None);
    let incomplete = range_kpis(&conn, 0, 121, 10 * DAY);
    assert_eq!(incomplete.online_peak, None);
    assert_eq!(
        incomplete.online_peak_unavailable.as_deref(),
        Some("采样保留范围不完整")
    );
    let retained = range_kpis(&conn, 60, 121, 10 * DAY);
    assert_eq!(retained.online_peak, Some(500.0));
    assert_eq!(retained.online_peak_unavailable, None);
    assert_eq!(
        median_bitrate(&conn, 1, 60, 120, 10 * DAY).unwrap(),
        (Some(100.0), Some("minute_means"))
    );
}
