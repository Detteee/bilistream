use super::*;

fn insert_sends(conn: &rusqlite::Connection, sends: &[(i64, bool)]) {
    let tx = conn.unchecked_transaction().unwrap();
    {
        let mut stmt = tx
            .prepare(
                "INSERT INTO notify_sends(eid,at,node,event_key,phase,ok,suppressed,undelivered)
             VALUES (?1,?2,'local','notify.test','sent',?3,0,0)",
            )
            .unwrap();
        for (id, (at, ok)) in sends.iter().enumerate() {
            stmt.execute(rusqlite::params![id.to_string(), at, ok])
                .unwrap();
        }
    }
    tx.commit().unwrap();
}

fn assert_counts(w: &Writer, request: &Query, sends: &[(i64, bool)]) -> query::SummaryParts {
    let result = query::summary(&w.conn, request, "local", request.to).unwrap();
    let size = query::bucket_size(request);
    for bucket in &result.buckets {
        let expected: Vec<_> = sends
            .iter()
            .filter(|(at, _)| {
                *at >= request.from
                    && *at < request.to
                    && *at >= bucket.start
                    && *at < bucket.start + size
            })
            .collect();
        assert_eq!(
            bucket.notify_sent,
            expected.len() as i64,
            "bucket {}",
            bucket.start
        );
        assert_eq!(
            bucket.notify_failed,
            expected.iter().filter(|(_, ok)| !ok).count() as i64
        );
    }
    let expected: Vec<_> = sends
        .iter()
        .filter(|(at, _)| *at >= request.from && *at < request.to)
        .collect();
    assert_eq!(result.kpis.notify_sent, expected.len() as i64);
    assert_eq!(
        result.kpis.notify_failed,
        expected.iter().filter(|(_, ok)| !ok).count() as i64
    );
    result
}

#[test]
fn notification_buckets_match_reference_across_offsets_boundaries_and_retention() {
    for bucket in [None, Some("hour"), Some("6h"), Some("day")] {
        for offset in [-345, 0, 330, 480] {
            let (w, _) = writer("notify-bucket-boundaries");
            let mut request = q(-DAY - 731, 3 * DAY + 913);
            request.bucket = bucket.map(str::to_string);
            request.tz_offset_min = offset;
            request.query_from = Some(-30 * DAY); // automatic size uses requested span
            request.retained_from = Some(request.from);
            let size = query::bucket_size(&request);
            let first = (request.from + offset * 60).div_euclid(size) * size - offset * 60;
            let mut sends = vec![
                (request.from - 1, false),
                (request.from, true),
                (request.to - 1, false),
                (request.to, false),
            ];
            let mut boundary = first;
            while boundary < request.to {
                sends.extend([
                    (boundary - 1, true),
                    (boundary, false),
                    (boundary, true),
                    (boundary + 1, true),
                ]);
                boundary += size;
            }
            // Neither ordering nor positive Unix timestamps is required.
            sends.reverse();
            insert_sends(&w.conn, &sends);
            let result = assert_counts(&w, &request, &sends);
            assert_eq!(result.buckets[0].start, first);
            assert!(!result.buckets_truncated);
        }
    }
}

#[test]
fn notification_buckets_cover_empty_and_automatic_windows() {
    let (w, _) = writer("notify-empty-buckets");
    for (span, expected_size) in [(0, 3600), (DAY, 3600), (4 * DAY, 21600), (40 * DAY, DAY)] {
        let request = q(T0, T0 + span);
        assert_eq!(query::bucket_size(&request), expected_size);
        let result = assert_counts(&w, &request, &[]);
        assert_eq!(result.kpis.notify_sent, 0);
    }
}

#[test]
fn notification_bucket_cap_keeps_whole_range_kpis_with_dense_sends() {
    let (w, _) = writer("notify-dense-buckets");
    let mut request = q(0, (query::MAX_BUCKETS as i64 + 100) * 3600);
    request.bucket = Some("hour".into());
    let mut sends: Vec<_> = (0..80_000)
        .map(|i| ((i * 23) % request.to, i % 7 != 0))
        .collect();
    sends.extend([
        (query::MAX_BUCKETS as i64 * 3600 - 1, true),
        (query::MAX_BUCKETS as i64 * 3600, false),
        (request.to - 1, false),
        (request.to, false),
    ]);
    insert_sends(&w.conn, &sends);
    let started = std::time::Instant::now();
    let measured = query::summary(&w.conn, &request, "local", request.to).unwrap();
    println!(
        "notification dense summary: {} sends, {} buckets, {:?}",
        sends.len(),
        measured.buckets.len(),
        started.elapsed()
    );
    let result = assert_counts(&w, &request, &sends);
    assert_eq!(result.buckets.len(), query::MAX_BUCKETS);
    assert!(result.buckets_truncated);
    let displayed: i64 = result.buckets.iter().map(|b| b.notify_sent).sum();
    assert!(
        displayed < result.kpis.notify_sent,
        "sends beyond the displayed bucket budget remain in the range KPI"
    );
}
