use super::*;
use crate::history::{ai_usage, tiers};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const FIRST: i64 = 1_699_920_000;
const DAYS: i64 = 730;
const NOW: i64 = FIRST + DAYS * DAY;
const WARM_REPETITIONS: usize = 7;

fn process_memory() -> Value {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let number = |key: &str| {
        status.lines().find_map(|line| {
            line.strip_prefix(key)?
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        })
    };
    json!({
        "rss_kib":number("VmRSS:"),"fixture_process_peak_rss_kib":number("VmHWM:"),
        "scope":"whole test process including seeding, compaction and earlier queries; not isolated query peak",
    })
}

fn footprint(conn: &Connection, path: &std::path::Path) -> Value {
    let page_size: i64 = conn
        .query_row("PRAGMA page_size", [], |row| row.get(0))
        .unwrap();
    let pages: i64 = conn
        .query_row("PRAGMA page_count", [], |row| row.get(0))
        .unwrap();
    let free: i64 = conn
        .query_row("PRAGMA freelist_count", [], |row| row.get(0))
        .unwrap();
    json!({
        "db_bytes":std::fs::metadata(path).map_or(0,|meta|meta.len()),
        "wal_bytes":std::fs::metadata(path.with_extension("sqlite-wal")).map_or(0,|meta|meta.len()),
        "page_bytes":page_size*pages,"occupied_page_bytes":page_size*(pages-free),
        "free_pages":free,"memory":process_memory(),
    })
}

fn seed(conn: &Connection, attempts_per_day: i64) {
    use crate::ai_usage::{
        AttemptStarted, ContextSnapshot, ModelSnapshot, NormalizedUsage, Protocol, Purpose, Scene,
        UsageContext,
    };
    let mut attribution = UsageContext::new(Purpose::Reply, Scene::BiliRoom, None);
    attribution.operation_id = "operation:fixture".into();
    let started = AttemptStarted {
        meter_boot: 1,
        sequence: 1,
        started_at: FIRST as u64,
        attribution,
        model: ModelSnapshot::new("fixture", "model", Protocol::ChatCompletions, 32000),
        context: ContextSnapshot::from_request(
            Protocol::ChatCompletions,
            &json!({
                "messages":[{"role":"user","content":"Synthetic capacity measurement"}],
                "max_tokens":2048,
            }),
        ),
    };
    let started = serde_json::to_string(&started).unwrap();
    let known = serde_json::to_string(&NormalizedUsage::from_response(
        Protocol::ChatCompletions,
        &json!({"usage":{"prompt_tokens":1500,"completion_tokens":300,"total_tokens":1800}}),
    ))
    .unwrap();
    let zero = serde_json::to_string(&NormalizedUsage::from_response(
        Protocol::ChatCompletions,
        &json!({"usage":{"prompt_tokens":0,"completion_tokens":0,"total_tokens":0}}),
    ))
    .unwrap();
    let unknown =
        serde_json::to_string(&NormalizedUsage::empty(Protocol::ChatCompletions)).unwrap();
    let begin = Instant::now();
    for day in 0..DAYS {
        let transaction = conn.unchecked_transaction().unwrap();
        let start = FIRST + day * DAY;
        transaction.execute(
            "INSERT INTO sessions(id,eid,node,boot_id,seq,platform,channel_id,channel_name,
              started_at,last_seen_at,ended_at,end_reason,runs)
             VALUES(?1,'session:'||?1,'local',1,?1,'YT','channel','Synthetic channel',?2,?3,?3,'source_ended',1)",
            params![day+1,start,start+DAY],
        ).unwrap();
        transaction.execute(
            "INSERT INTO runs(eid,session_id,run,started_at,last_seen_at,ended_at,success,counted_failure)
             VALUES('run:'||?1,?1,1,?2,?3,?3,1,0)", params![day+1,start,start+DAY],
        ).unwrap();
        transaction.execute(
            "WITH RECURSIVE minutes(value) AS (SELECT 0 UNION ALL SELECT value+1 FROM minutes WHERE value<1439),
             metrics(metric) AS (VALUES(1),(2),(3),(10),(11)), cells AS (
               SELECT ?1+value*60 AS bucket,value,metric,
                 CASE metric WHEN 1 THEN 3200.0+(value%200)*0.375 WHEN 2 THEN 29.97
                   WHEN 3 THEN 1.001 WHEN 10 THEN 100.0+value%100 ELSE value*12.0 END AS mean,
                 CASE WHEN metric<10 THEN 6 ELSE 12 END AS count FROM minutes CROSS JOIN metrics)
             INSERT INTO samples_1m(metric,node,bucket,session_id,min,max,sum,count)
             SELECT metric,'local',bucket,?2,mean-CASE WHEN metric=1 THEN 42.25 ELSE 0 END,
               mean+CASE WHEN metric=1 THEN 75.5 WHEN metric>=10 THEN 11 ELSE 0 END,
               mean*count+CASE WHEN metric>=10 THEN 66 ELSE 0 END,count FROM cells WHERE bucket<?3",
            params![start,day+1,NOW-120],
        ).unwrap();
        if day >= DAYS - 7 {
            transaction.execute(
                "WITH RECURSIVE frames(value) AS (SELECT 0 UNION ALL SELECT value+1 FROM frames WHERE value<17279),
                 sample AS (SELECT value,?1+value*5 AS ts,value/12 AS minute FROM frames)
                 INSERT INTO sample_frames(ts,node,session_id,b_min,b_max,b_sum,b_count,f_sum,f_count,
                   s_sum,s_count,o_sum,o_count,w_sum,w_count)
                 SELECT ts,'local',?2,CASE WHEN value%2=0 THEN 3200.0+(minute%200)*0.375-42.25 END,
                   CASE WHEN value%2=0 THEN 3200.0+(minute%200)*0.375+75.5 END,
                   CASE WHEN value%2=0 THEN 3200.0+(minute%200)*0.375 END,
                   CASE WHEN value%2=0 THEN 1 END,CASE WHEN value%2=0 THEN 29.97 END,
                   CASE WHEN value%2=0 THEN 1 END,CASE WHEN value%2=0 THEN 1.001 END,
                   CASE WHEN value%2=0 THEN 1 END,100.0+minute%100+value%12,1,minute*12.0+value%12,1 FROM sample",
                params![start,day+1],
            ).unwrap();
        }
        transaction.execute(
            "WITH RECURSIVE records(value) AS (SELECT 0 UNION ALL SELECT value+1 FROM records WHERE value<299)
             INSERT INTO events(eid,at,node,kind,severity,title,detail,session_id)
             SELECT 'event:'||?1||':'||value,?2+value*288,'local','cluster.node_state',
               CASE WHEN value%97=0 THEN 'warn' ELSE 'info' END,'Synthetic event','capacity fixture',?1 FROM records",
            params![day+1,start],
        ).unwrap();
        transaction.execute(
            "WITH RECURSIVE records(value) AS (SELECT 0 UNION ALL SELECT value+1 FROM records WHERE value<99)
             INSERT INTO notify_sends(eid,at,node,event_key,phase,ok,suppressed,undelivered)
             SELECT 'notify:'||?1||':'||value,?2+value*864,'local','notify.test','fire',value%31<>0,0,0 FROM records",
            params![day+1,start],
        ).unwrap();
        transaction.execute(
            "WITH RECURSIVE records(value) AS (SELECT 0 UNION ALL SELECT value+1 FROM records WHERE value+1<?1),
             attempts AS (SELECT ?2*?1+value AS sequence,?3+value*86400/?1 AS at FROM records)
             INSERT INTO ai_attempts(attempt_id,node,meter_boot,sequence,started_at,finished_at,elapsed_ms,
               purpose,scene,operation_id,batch_id,provider_id,model_id,outcome,http_status,
               input_tokens,output_tokens,total_tokens,started_json,usage_json)
             SELECT 'local:1:'||sequence,'local',1,sequence,at,at+1,1000,'reply','bili_room',
               'operation:'||(sequence/3),'batch:'||?2,'fixture','model',
               CASE WHEN sequence%13=0 THEN 'cancelled' WHEN sequence%17=0 THEN 'http_error' ELSE 'success' END,200,
               CASE WHEN sequence%13=0 THEN NULL WHEN sequence%11=0 THEN 0 ELSE 1500 END,
               CASE WHEN sequence%13=0 THEN NULL WHEN sequence%11=0 THEN 0 ELSE 300 END,
               CASE WHEN sequence%13=0 THEN NULL WHEN sequence%11=0 THEN 0 ELSE 1800 END,
               json_set(?4,'$.sequence',sequence,'$.started_at',at,
                 '$.attribution.operation_id','operation:'||(sequence/3),'$.attribution.batch_id','batch:'||?2),
               CASE WHEN sequence%13=0 THEN ?5 WHEN sequence%11=0 THEN ?6 ELSE ?7 END FROM attempts",
            params![attempts_per_day,day,start,started,unknown,zero,known],
        ).unwrap();
        transaction.commit().unwrap();
        if day % 100 == 99 {
            eprintln!(
                "capacity_seed days={} elapsed_s={:.3}",
                day + 1,
                begin.elapsed().as_secs_f64()
            );
        }
    }
    conn.execute(
        "INSERT INTO meta(key,value) VALUES(?1,?2)",
        params![tiers::RAW_WATERMARK, (NOW - 120).to_string()],
    )
    .unwrap();
    conn.execute(
        "UPDATE ai_usage_state SET recording_since=?1 WHERE id=1",
        [FIRST],
    )
    .unwrap();
    eprintln!(
        "capacity_seed days=730 ai_per_day={attempts_per_day} elapsed_s={:.3}",
        begin.elapsed().as_secs_f64()
    );
}

fn aggregate_totals(conn: &Connection) -> BTreeMap<i64, Cell> {
    let mut totals = BTreeMap::<i64, Cell>::new();
    for tier in tiers::TIERS {
        let mut statement = conn
            .prepare(&format!(
                "SELECT metric,min(min),max(max),sum(sum),sum(count) FROM {} GROUP BY metric",
                tier.table
            ))
            .unwrap();
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    (
                        row.get::<_, f64>(1)?,
                        row.get::<_, f64>(2)?,
                        row.get::<_, f64>(3)?,
                        row.get::<_, i64>(4)?,
                    ),
                ))
            })
            .unwrap();
        for row in rows {
            let (metric, cell) = row.unwrap();
            totals
                .entry(metric)
                .and_modify(|total| {
                    total.0 = total.0.min(cell.0);
                    total.1 = total.1.max(cell.1);
                    total.2 += cell.2;
                    total.3 += cell.3;
                })
                .or_insert(cell);
        }
    }
    totals
}

fn metric_rows(conn: &Connection) -> Value {
    let mut rows = BTreeMap::new();
    for table in tiers::TIERS.iter().map(|tier| tier.table).chain([
        "sample_frames",
        "events",
        "notify_sends",
        "sessions",
        "runs",
        "ai_attempts",
    ]) {
        let count: i64 = conn
            .query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .unwrap();
        rows.insert(table, count);
    }
    json!(rows)
}

fn distribution(times: &mut [Duration]) -> Value {
    times.sort();
    let milliseconds = |index: usize| times[index].as_secs_f64() * 1000.0;
    json!({"count":times.len(),"p50_ms":milliseconds(times.len()/2),"p95_ms":milliseconds((times.len()*95).div_ceil(100)-1),"worst_ms":milliseconds(times.len()-1)})
}

fn measured<T>(conn: &Connection, mut read: impl FnMut() -> T, verify: impl Fn(&T)) -> (T, Value) {
    let mut first = None;
    let mut times = Vec::with_capacity(WARM_REPETITIONS);
    let mut steps = Vec::with_capacity(WARM_REPETITIONS);
    let mut result = None;
    for repetition in 0..=WARM_REPETITIONS {
        let instructions = Arc::new(AtomicU64::new(0));
        let observer = Arc::clone(&instructions);
        conn.progress_handler(
            1000,
            Some(move || {
                observer.fetch_add(1000, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
        let begin = Instant::now();
        let current = read();
        let elapsed = begin.elapsed();
        conn.progress_handler(0, None::<fn() -> bool>).unwrap();
        let instructions = instructions.load(Ordering::Relaxed);
        verify(&current);
        if repetition == 0 {
            first = Some(
                json!({"elapsed_ms":elapsed.as_secs_f64()*1000.0,"vm_steps_lower_bound":instructions}),
            );
        } else {
            times.push(elapsed);
            steps.push(instructions);
        }
        result = Some(current);
    }
    steps.sort();
    (
        result.unwrap(),
        json!({
            "first_on_fresh_connection":first,"warm":distribution(&mut times),
            "warm_vm_steps_lower_bound_p50":steps[steps.len()/2],
            "scope":"query function; excludes open, assertions and JSON rendering/encoding",
            "cache":"fresh SQLite connection for first; OS cache remains warm",
            "p95_method":"nearest rank; maximum of seven warm repetitions",
            "memory":process_memory(),
        }),
    )
}

fn read_cost(path: &std::path::Path, days: i64) -> Value {
    let conn = crate::history::schema::open_ro(path).unwrap();
    let tier = if days > 365 { "1h" } else { "1m" };
    let query = Query {
        from: NOW - days * DAY,
        to: NOW,
        tier: Some(tier.into()),
        max_points: 1000,
        ..Default::default()
    };
    let (result, measurement) = measured(
        &conn,
        || stats(&conn, &query, tier, None).unwrap(),
        |current| {
            assert!(stats_matches_query(current, &query));
            assert!(current.n <= 1000);
        },
    );
    json!({"days":days,"measurement":measurement,"resolution":result.resolution,
        "points":result.n,"step":result.step,"json_bytes":serde_json::to_vec(&render_stats(&result)).unwrap().len()})
}

fn summary_cost(path: &std::path::Path, days: i64) -> Value {
    let conn = crate::history::schema::open_ro(path).unwrap();
    let query = Query {
        from: NOW - days * DAY,
        to: NOW,
        bucket: Some("day".into()),
        calendar: true,
        retained_from: Some(FIRST),
        ..Default::default()
    };
    let (result, measurement) = measured(
        &conn,
        || {
            let snapshot = conn.unchecked_transaction().unwrap();
            let result = summary(&snapshot, &query, "local", NOW).unwrap();
            snapshot.commit().unwrap();
            result
        },
        |result| {
            assert_eq!(result.kpis.live_secs, days * DAY);
            assert_eq!(result.kpis.sessions, days);
            assert_eq!(result.kpis.notify_sent, days * 100);
            assert_eq!(result.kpis.notify_failed, days * 4);
            assert_eq!(result.kpis.online_peak, Some(210.0));
            assert_eq!(result.calendar.len(), days as usize);
            assert!(result
                .calendar
                .iter()
                .all(|(_, seconds, failures)| *seconds == DAY && *failures == 0));
            assert_eq!(result.buckets.len(), days as usize);
            assert!(!result.buckets_truncated);
        },
    );
    json!({"days":days,"path":"complete summary including calendar, range KPIs and previous period",
        "measurement":measurement,"sessions":result.kpis.sessions,"calendar_days":result.calendar.len(),
        "json_bytes":serde_json::to_vec(&render_summary(&result,&[])).unwrap().len()})
}

fn session_cost(path: &std::path::Path) -> Value {
    let conn = crate::history::schema::open_ro(path).unwrap();
    let query = Query {
        from: FIRST,
        to: NOW,
        id: Some("session:1".into()),
        ..Default::default()
    };
    let (bounds, lookup) = measured(
        &conn,
        || session_bounds(&conn, &query).unwrap(),
        |bounds| {
            assert_eq!(bounds.len(), 1);
            assert_eq!(bounds[0].started_at, FIRST);
            assert_eq!(bounds[0].ended_at, Some(FIRST + DAY));
        },
    );
    let conn = crate::history::schema::open_ro(path).unwrap();
    let query = Query {
        from: bounds[0].started_at,
        to: bounds[0].ended_at.unwrap(),
        session: Some(bounds[0].id.clone()),
        tier: Some("1h".into()),
        max_points: 1000,
        ..Default::default()
    };
    let (result, measurement) = measured(
        &conn,
        || stats(&conn, &query, "1h", None).unwrap(),
        |current| {
            assert!(stats_matches_query(current, &query));
            let bitrate = current.series["bitrate"]
                .iter()
                .flatten()
                .map(|cell| cell.3)
                .sum::<i64>();
            assert_eq!(bitrate, DAY / 10);
        },
    );
    json!({"session_bounds":lookup,"oldest_session_stats":measurement,"resolution":result.resolution,
        "points":result.n,"json_bytes":serde_json::to_vec(&render_stats(&result)).unwrap().len()})
}

fn usage_cost(path: &std::path::Path, attempts_per_day: i64, days: i64) -> Value {
    let conn = crate::history::schema::open_ro(path).unwrap();
    let query = ai_usage::UsageQuery {
        from: NOW - days * DAY,
        to: NOW,
        bucket: Some("day".into()),
        max_points: 731,
        limit: 25,
        ..Default::default()
    };
    query.validate().unwrap();
    let first = ((DAYS - days) * attempts_per_day) as u64;
    let end = (DAYS * attempts_per_day) as u64;
    let attempts = end - first;
    let unknown = (first..end).filter(|index| index % 13 == 0).count() as u64;
    let consumed = (first..end)
        .filter(|index| index % 13 != 0 && index % 11 != 0)
        .count() as u64;
    let (result, measurement) = measured(
        &conn,
        || ai_usage::summary(&conn, "local", &query).unwrap(),
        |summary| {
            assert_eq!(summary.totals.attempts, attempts);
            assert_eq!(summary.totals.unknown_total_attempts, unknown);
            assert_eq!(summary.totals.total_tokens, consumed * 1800);
            assert_eq!(summary.operation_count, attempts.div_ceil(3));
            assert_eq!(summary.batch_count, days as u64);
            assert_eq!(summary.buckets.len(), days as usize);
            assert_eq!(summary.step, DAY);
        },
    );
    let conn = crate::history::schema::open_ro(path).unwrap();
    let (page, request_measurement) = measured(
        &conn,
        || ai_usage::requests(&conn, "local", &query).unwrap(),
        |page| {
            assert_eq!(page.items.len(), 25);
            assert_eq!(page.items[0].attempt_id, format!("local:1:{}", end - 1));
            assert!(page.more);
            assert_eq!(
                page.next_cursor.as_ref().unwrap().1,
                page.items[24].attempt_id
            );
        },
    );
    let mut next = query.clone();
    next.cursor = page.next_cursor.clone();
    let conn = crate::history::schema::open_ro(path).unwrap();
    let (next_page, next_measurement) = measured(
        &conn,
        || ai_usage::requests(&conn, "local", &next).unwrap(),
        |next_page| {
            assert_eq!(next_page.items.len(), 25);
            assert_eq!(
                next_page.items[0].attempt_id,
                format!("local:1:{}", end - 26)
            );
            assert!(next_page.items.iter().all(|item| page
                .items
                .iter()
                .all(|previous| previous.attempt_id != item.attempt_id)));
        },
    );
    json!({"days":days,"attempts":attempts,"unknown_attempts":unknown,"tokens":consumed*1800,
        "summary":measurement,"json_bytes":serde_json::to_vec(&result).unwrap().len(),
        "requests_first_page":request_measurement,"requests_next_page":next_measurement,
        "request_json_bytes":serde_json::to_vec(&page).unwrap().len(),"next_request_json_bytes":serde_json::to_vec(&next_page).unwrap().len()})
}

fn run_capacity(attempts_per_day: i64) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "bilistream-tier-capacity-{}-{stamp}.sqlite",
        std::process::id()
    ));
    let conn = crate::history::schema::open_rw(&path).unwrap();
    seed(&conn, attempts_per_day);
    let before = aggregate_totals(&conn);
    let before_rows = metric_rows(&conn);
    assert_eq!(before_rows["samples_1m"], (DAYS * 1440 - 2) * 5);
    assert_eq!(before_rows["sample_frames"], 7 * 17280);
    let sqlite: String = conn
        .query_row("SELECT sqlite_version()", [], |row| row.get(0))
        .unwrap();
    eprintln!(
        "{}",
        json!({"profile":"synthetic_daily_session_5_metrics","ai_per_day":attempts_per_day,"sqlite":sqlite,
        "phase":"before_compaction","rows":before_rows,"totals":before,"space":footprint(&conn,&path),
        "read_30d":read_cost(&path,30),"read_730d":read_cost(&path,730)})
    );
    for tier in tiers::TIERS.into_iter().take(3) {
        let mut times = Vec::new();
        let mut source_rows = 0;
        let mut target_rows = 0;
        loop {
            let begin = Instant::now();
            let report = tiers::compact(&conn, tier, NOW).unwrap();
            if report.advanced.is_none() {
                assert!(!report.deferred);
                break;
            }
            times.push(begin.elapsed());
            assert!(report.source_rows <= crate::history::maintain::BATCH as usize);
            source_rows += report.source_rows;
            target_rows += report.target_rows;
        }
        assert!(!times.is_empty());
        eprintln!(
            "{}",
            json!({"phase":"compaction","source":tier.resolution,"source_rows":source_rows,
            "target_rows":target_rows,"timings":distribution(&mut times),"space":footprint(&conn,&path)})
        );
    }
    let after = aggregate_totals(&conn);
    for (metric, expected) in &before {
        let actual = after[metric];
        assert_eq!(
            (actual.0, actual.1, actual.3),
            (expected.0, expected.1, expected.3)
        );
        assert!((actual.2 - expected.2).abs() <= expected.2.abs() * 1e-10 + 1e-6);
    }
    let after_rows = metric_rows(&conn);
    let aggregates: i64 = tiers::TIERS
        .iter()
        .map(|tier| after_rows[tier.table].as_i64().unwrap())
        .sum();
    assert!(aggregates < before_rows["samples_1m"].as_i64().unwrap() / 5);
    for table in [
        "sample_frames",
        "events",
        "notify_sends",
        "sessions",
        "runs",
        "ai_attempts",
    ] {
        assert_eq!(after_rows[table], before_rows[table]);
    }
    eprintln!(
        "{}",
        json!({"phase":"after_compaction","rows":after_rows,"totals":after,
        "space":footprint(&conn,&path),"read_30d":read_cost(&path,30),"read_730d":read_cost(&path,730),
        "summary_calendar_30d":summary_cost(&path,30),"summary_calendar_730d":summary_cost(&path,730),
        "session_lookup_stats":session_cost(&path),"usage_30d":usage_cost(&path,attempts_per_day,30),
        "usage_730d":usage_cost(&path,attempts_per_day,730),"file_size_note":"free pages remain allocated and reusable; no full VACUUM"})
    );
    drop(conn);
    std::fs::remove_file(path).unwrap();
}

#[test]
#[ignore = "730 days of five minute metrics, seven raw days and 30 AI attempts/day"]
fn tier_capacity_730_days_typical() {
    run_capacity(30);
}

#[test]
#[ignore = "730 days of five minute metrics, seven raw days and 300 AI attempts/day"]
fn tier_capacity_730_days_high_ai() {
    run_capacity(300);
}

#[test]
#[ignore = "512 MiB vacuum recovery and real writer commits on the compacted high-AI archive"]
fn tier_capacity_high_recovers_budget_and_records_mixed_batches() {
    use crate::history::{
        event::{Event, EventKind},
        maintain,
        writer::Writer,
    };

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "bilistream-capacity-recovery-{}-{stamp}.sqlite",
        std::process::id()
    ));
    let conn = crate::history::schema::open_rw(&path).unwrap();
    seed(&conn, 300);
    for tier in tiers::TIERS.into_iter().take(3) {
        loop {
            let report = tiers::compact(&conn, tier, NOW).unwrap();
            assert!(!report.deferred);
            if report.advanced.is_none() {
                break;
            }
        }
    }
    let before_rows = metric_rows(&conn);
    let before_totals = aggregate_totals(&conn);
    let before_space = footprint(&conn, &path);
    let retention = crate::config::HistoryRetention::default();
    assert_eq!(retention.max_mb, 512);
    let initial = maintain::configure_limits(&conn, &retention).unwrap();
    assert!(initial.db_bytes > initial.limit_bytes);
    assert!(!maintain::admit_write(&conn, &retention).unwrap());
    let checkpointed = footprint(&conn, &path);
    assert!(
        checkpointed["wal_bytes"].as_u64().unwrap() < before_space["wal_bytes"].as_u64().unwrap()
    );
    let mut first_admitted_tick = None;
    let mut recovered_tick = None;
    let mut page_reduction_ticks = 0;
    let mut wal_shrink_observations = 1;
    let mut ticks = Vec::new();
    for index in 1..=256 {
        let previous = maintain::space(&conn, &retention).unwrap();
        let begin = Instant::now();
        let report = maintain::tick(&conn, NOW, &retention).unwrap();
        ticks.push(begin.elapsed());
        assert_eq!(
            (
                report.raw_deleted,
                report.rollup_deleted,
                report.other_deleted
            ),
            (0, 0, 0)
        );
        assert!(!report.compaction_deferred);
        let admitted = maintain::admit_write(&conn, &retention).unwrap();
        let current = maintain::space(&conn, &retention).unwrap();
        page_reduction_ticks += usize::from(current.db_bytes < previous.db_bytes);
        wal_shrink_observations += usize::from(current.wal_bytes < previous.wal_bytes);
        if admitted && first_admitted_tick.is_none() {
            first_admitted_tick = Some(index);
        }
        if admitted && !current.pressure {
            recovered_tick = Some(index);
            break;
        }
    }
    let first_admitted_tick =
        first_admitted_tick.expect("bounded maintenance must restore admission");
    let recovered_tick = recovered_tick.expect("bounded vacuum must clear the page-growth reserve");
    assert!(page_reduction_ticks > 0);
    assert_eq!(
        maintain::watermark(&conn, "checkpoint_at").unwrap(),
        Some(NOW)
    );
    assert_eq!(metric_rows(&conn), before_rows);
    let recovered_totals = aggregate_totals(&conn);
    for (metric, expected) in &before_totals {
        let actual = recovered_totals[metric];
        assert_eq!(
            (actual.0, actual.1, actual.3),
            (expected.0, expected.1, expected.3)
        );
        assert!((actual.2 - expected.2).abs() <= expected.2.abs() * 1e-10 + 1e-6);
    }
    eprintln!(
        "{}",
        json!({
            "phase":"budget_recovery","budget_mib":retention.max_mb,"before":before_space,
            "after_initial_admission_checkpoint":checkpointed,"after":footprint(&conn,&path),
            "ticks_until_first_admitted":first_admitted_tick,"ticks_until_pressure_clear":recovered_tick,
            "ticks_with_page_reduction":page_reduction_ticks,"observed_wal_shrinks":wal_shrink_observations,
            "tick_times":distribution(&mut ticks),"preserved_rows":before_rows,
            "preserved_aggregate_totals":recovered_totals,
            "minimum_schedule_seconds_after_first_tick":(recovered_tick-1)*60,
            "scope":"real maintain::tick at fixed synthetic NOW without sleeps or expiry advancement; no pinned reader; schedule estimate assumes 60 seconds between unblocked ticks",
        })
    );

    const WRITE_BATCHES: i64 = 21;
    const OBSERVATIONS_PER_BATCH: i64 = 50;
    let observations = WRITE_BATCHES * OBSERVATIONS_PER_BATCH;
    let started_at = crate::storage::now() as i64 - observations * 10 - 10;
    let event = |at: i64, kind| Event {
        at: at as u64,
        kind,
    };
    let mut writer = Writer::new(conn, "capacity-writer", 77);
    maintain::configure_limits(&writer.conn, &retention).unwrap();
    assert!(maintain::admit_write(&writer.conn, &retention).unwrap());
    assert_eq!(
        writer
            .commit(&[
                event(
                    started_at,
                    EventKind::ProcessStarted {
                        version: "capacity-measurement"
                    }
                ),
                event(
                    started_at,
                    EventKind::SessionStarted {
                        seq: 1,
                        platform: "YT",
                        channel_id: "capacity-channel".into(),
                        channel_name: "Capacity channel".into(),
                        title: None,
                        live_key: None,
                        source_id: None,
                        area_v2: None,
                        room: 1,
                    }
                ),
                event(started_at, EventKind::FfmpegStarted { seq: 1, run: 1 }),
            ])
            .unwrap(),
        3
    );
    let mut commits = Vec::new();
    let mut admissions = Vec::new();
    let mut peak_wal_bytes = 0;
    for batch_index in 0..WRITE_BATCHES {
        let mut batch = Vec::with_capacity(200);
        for observation in 0..OBSERVATIONS_PER_BATCH {
            let sequence = batch_index * OBSERVATIONS_PER_BATCH + observation;
            let at = started_at + 10 + sequence * 10;
            batch.extend([
                event(
                    at,
                    EventKind::StatsSample {
                        seq: 1,
                        bitrate_kbps: (3000.0, 3200.0, 3400.0),
                        fps: Some(30.0),
                        speed: Some(1.0),
                    },
                ),
                event(
                    at,
                    EventKind::BiliCounts {
                        seq: 1,
                        room: 1,
                        online: Some(200),
                        watched: Some(sequence as u64),
                    },
                ),
                event(
                    at,
                    EventKind::QuorumChanged {
                        has_quorum: sequence % 2 == 0,
                    },
                ),
                event(
                    at,
                    EventKind::NotifySent {
                        key: "notify.test".into(),
                        dedup: format!("capacity:{sequence}"),
                        phase: "fire",
                        mode: Some("active"),
                        ok: true,
                        code: None,
                        trace_id: None,
                        test: true,
                        suppressed: 0,
                        undelivered: 0,
                    },
                ),
            ]);
        }
        assert_eq!(batch.len(), 200);
        let begin = Instant::now();
        maintain::configure_limits(&writer.conn, &retention).unwrap();
        assert!(maintain::admit_write(&writer.conn, &retention).unwrap());
        admissions.push(begin.elapsed());
        let begin = Instant::now();
        assert_eq!(writer.commit(&batch).unwrap(), 200);
        commits.push(begin.elapsed());
        let space = maintain::space(&writer.conn, &retention).unwrap();
        assert!(space.db_bytes + space.wal_bytes < space.limit_bytes);
        peak_wal_bytes = peak_wal_bytes.max(space.wal_bytes);
    }
    let after_rows = metric_rows(&writer.conn);
    for table in ["events", "notify_sends", "sample_frames"] {
        assert_eq!(
            after_rows[table].as_i64().unwrap(),
            before_rows[table].as_i64().unwrap() + observations
        );
    }
    for table in ["sessions", "runs"] {
        assert_eq!(
            after_rows[table].as_i64().unwrap(),
            before_rows[table].as_i64().unwrap() + 1
        );
    }
    assert_eq!(after_rows["ai_attempts"], before_rows["ai_attempts"]);
    let new_metrics: Vec<(i64, f64, f64, f64, i64)> = writer
        .conn
        .prepare(
            "SELECT metric,min(min),max(max),sum(sum),sum(count) FROM samples_raw
         WHERE node='capacity-writer' GROUP BY metric ORDER BY metric",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        new_metrics,
        vec![
            (
                1,
                3000.0,
                3400.0,
                3200.0 * observations as f64,
                observations
            ),
            (2, 30.0, 30.0, 30.0 * observations as f64, observations),
            (3, 1.0, 1.0, observations as f64, observations),
            (10, 200.0, 200.0, 200.0 * observations as f64, observations),
            (
                11,
                0.0,
                (observations - 1) as f64,
                (observations * (observations - 1) / 2) as f64,
                observations
            ),
        ]
    );
    eprintln!(
        "{}",
        json!({
            "phase":"recovered_writer_commits","batches":WRITE_BATCHES,"events_per_batch":200,
            "samples_per_metric":observations,"metrics":5,"persisted_event_rows":observations,"persisted_notification_rows":observations,
            "admission_times":distribution(&mut admissions),"writer_commit_times":distribution(&mut commits),
            "peak_observed_wal_bytes":peak_wal_bytes,"space":footprint(&writer.conn,&path),"rows":after_rows,
            "scope":"real Writer::commit after 512MiB recovery with current-time observations; no event-bus queue, concurrent reader or maintenance during commits",
            "mutation_errors":0,"event_bus_drops_measured":false,
        })
    );
    drop(writer);
    std::fs::remove_file(path).unwrap();
}
