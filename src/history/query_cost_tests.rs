use super::*;
use rusqlite::{types::Value as SqlValue, StatementStatus};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const START: i64 = 1_699_920_000;
const SPAN: i64 = 730 * DAY;

#[derive(Clone, Copy)]
struct Workload {
    name: &'static str,
    events: i64,
    sends: i64,
    sessions_per_day: i64,
}

impl Workload {
    fn sessions(self) -> i64 {
        730 * self.sessions_per_day
    }

    fn timestamp(self, index: i64, count: i64) -> i64 {
        START + index * SPAN / count
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ExpectedEvent {
    at: i64,
    eid: String,
    kind: &'static str,
    severity: &'static str,
}

fn seed(conn: &Connection, workload: Workload) {
    let begin = Instant::now();
    for from in (0..workload.events).step_by(10_000) {
        let transaction = conn.unchecked_transaction().unwrap();
        transaction
            .execute(
                "WITH RECURSIVE sequence(value) AS (
               SELECT ?1 UNION ALL SELECT value+1 FROM sequence WHERE value+1<?2)
             INSERT INTO events(eid,at,node,kind,severity,title,detail,subject)
             SELECT 'event:'||value,?4+value*?5/?3,'local',
               CASE WHEN value%997=0 THEN 'bili.warning'
                 WHEN value%7=0 THEN 'ffmpeg.stuck' ELSE 'cluster.node_state' END,
               CASE WHEN value%997=0 THEN 'error' WHEN value%7=0 THEN 'warn' ELSE 'info' END,
               '事件','deterministic event query cost fixture',
               CASE WHEN value%2=0 THEN 'channel' ELSE NULL END FROM sequence",
                params![
                    from,
                    (from + 10_000).min(workload.events),
                    workload.events,
                    START,
                    SPAN
                ],
            )
            .unwrap();
        transaction.commit().unwrap();
    }
    for from in (0..workload.sends).step_by(10_000) {
        let transaction = conn.unchecked_transaction().unwrap();
        transaction
            .execute(
                "WITH RECURSIVE sequence(value) AS (
               SELECT ?1 UNION ALL SELECT value+1 FROM sequence WHERE value+1<?2)
             INSERT INTO notify_sends(eid,at,node,event_key,phase,ok,suppressed,undelivered)
             SELECT 'notify:'||value,?4+value*?5/?3,'local','notify.test','fire',
               value%499<>0,0,0 FROM sequence",
                params![
                    from,
                    (from + 10_000).min(workload.sends),
                    workload.sends,
                    START,
                    SPAN
                ],
            )
            .unwrap();
        transaction.commit().unwrap();
    }
    let transaction = conn.unchecked_transaction().unwrap();
    transaction
        .execute(
            "WITH RECURSIVE sequence(value) AS (
           SELECT 0 UNION ALL SELECT value+1 FROM sequence WHERE value+1<?1)
         INSERT INTO sessions(id,eid,node,boot_id,seq,platform,channel_id,channel_name,
           started_at,last_seen_at,ended_at,end_reason)
         SELECT value+1,'session:'||value,'local',1,value,'YT','channel','Channel',
           ?2+value*?3/?1,?2+value*?3/?1+5400,?2+value*?3/?1+5400,
           CASE WHEN value%11=0 THEN 'aborted' ELSE 'source_ended' END FROM sequence",
            params![workload.sessions(), START, SPAN],
        )
        .unwrap();
    transaction
        .execute(
            "WITH RECURSIVE ordinal(value) AS (
           SELECT 0 UNION ALL SELECT value+1 FROM ordinal WHERE value<12)
         INSERT INTO runs(eid,session_id,run,started_at,last_seen_at,ended_at,counted_failure)
         SELECT 'physical:'||s.id||':'||ordinal.value,s.id,ordinal.value+1000,
           s.started_at+ordinal.value*400,s.started_at+ordinal.value*400+300,
           s.started_at+ordinal.value*400+300,
           ordinal.value%5=0 AND ordinal.value<12 FROM sessions s CROSS JOIN ordinal",
            [],
        )
        .unwrap();
    transaction.commit().unwrap();
    eprintln!(
        "fixture={} seed_ms={:.3}",
        workload.name,
        begin.elapsed().as_secs_f64() * 1000.0
    );
}

fn reference(workload: Workload, query: &Query) -> (Vec<ExpectedEvent>, bool, usize) {
    let mut bounded = BTreeMap::new();
    let mut eligible = 0;
    let mut admit = |candidate: ExpectedEvent, subject: Option<&str>, lifecycle: bool| {
        if candidate.at < query.from
            || candidate.at > query.to
            || query
                .cursor
                .as_ref()
                .is_some_and(|cursor| (candidate.at, &candidate.eid) >= (cursor.0, &cursor.1))
            || (!query.kinds.is_empty()
                && !query.kinds.iter().any(|prefix| {
                    candidate.kind == prefix
                        || candidate
                            .kind
                            .strip_prefix(prefix.as_str())
                            .is_some_and(|suffix| suffix.starts_with('.'))
                }))
            || (!query.severities.is_empty()
                && !query
                    .severities
                    .iter()
                    .any(|severity| severity == candidate.severity))
            || query
                .subject
                .as_deref()
                .is_some_and(|wanted| Some(wanted) != subject && !(lifecycle && wanted == "local"))
        {
            return;
        }
        eligible += 1;
        bounded.insert((candidate.at, candidate.eid.clone()), candidate);
        if bounded.len() > query.limit + 1 {
            bounded.pop_first();
        }
    };
    for index in 0..workload.events {
        let (kind, severity) = if index % 997 == 0 {
            ("bili.warning", "error")
        } else if index % 7 == 0 {
            ("ffmpeg.stuck", "warn")
        } else {
            ("cluster.node_state", "info")
        };
        admit(
            ExpectedEvent {
                at: workload.timestamp(index, workload.events),
                eid: format!("event:{index}"),
                kind,
                severity,
            },
            (index % 2 == 0).then_some("channel"),
            false,
        );
    }
    for index in 0..workload.sends {
        admit(
            ExpectedEvent {
                at: workload.timestamp(index, workload.sends),
                eid: format!("notify:{index}"),
                kind: "notify.sent",
                severity: if index % 499 == 0 { "warn" } else { "info" },
            },
            None,
            false,
        );
    }
    for index in 0..workload.sessions() {
        let start = workload.timestamp(index, workload.sessions());
        admit(
            ExpectedEvent {
                at: start,
                eid: format!("session:{index}/start"),
                kind: "stream.started",
                severity: "info",
            },
            Some("channel"),
            true,
        );
        admit(
            ExpectedEvent {
                at: start + 5400,
                eid: format!("session:{index}/end"),
                kind: "stream.ended",
                severity: if index % 11 == 0 { "warn" } else { "info" },
            },
            Some("channel"),
            true,
        );
        if start > query.to || start + 5400 < query.from {
            continue;
        }
        for ordinal in 0..12 {
            let (kind, severity) = if ordinal % 5 == 0 {
                ("stream.failed", "error")
            } else {
                ("stream.reconnecting", "warn")
            };
            admit(
                ExpectedEvent {
                    at: start + ordinal * 400 + 300,
                    eid: format!("session:{index}/run{ordinal}"),
                    kind,
                    severity,
                },
                Some("channel"),
                true,
            );
        }
    }
    let more = bounded.len() > query.limit;
    (
        bounded.into_values().rev().take(query.limit).collect(),
        more,
        eligible,
    )
}

fn verify(page: &EventsPage, expected: &(Vec<ExpectedEvent>, bool, usize)) {
    let actual: Vec<_> = page
        .items
        .iter()
        .map(|event| {
            (
                event.at,
                event.eid.as_str(),
                event.kind.as_str(),
                event.severity.as_str(),
            )
        })
        .collect();
    let wanted: Vec<_> = expected
        .0
        .iter()
        .map(|event| (event.at, event.eid.as_str(), event.kind, event.severity))
        .collect();
    assert_eq!(actual, wanted);
    assert_eq!(page.more, expected.1);
    assert_eq!(
        page.next_cursor,
        expected.1.then(|| {
            let last = expected.0.last().unwrap();
            format!("{}~{}", last.at, last.eid)
        })
    );
}

fn production_sql() -> Vec<String> {
    let source = include_str!("query.rs");
    let section = source
        .split_once("fn event_candidates(")
        .unwrap()
        .1
        .split_once("pub(crate) fn events(")
        .unwrap()
        .0;
    let statements: Vec<_> = section
        .match_indices("\"WITH ")
        .map(|(offset, _)| {
            let literal = &section[offset + 1..];
            let end = literal.find('"').unwrap();
            format!("{} {EVENT_PAGE_SELECT}", &literal[..end])
        })
        .collect();
    assert_eq!(statements.len(), 5);
    statements
}

fn parameters(query: &Query) -> Vec<SqlValue> {
    vec![
        query.from.into(),
        query.to.into(),
        query.subject.clone().map_or(SqlValue::Null, SqlValue::Text),
        query
            .cursor
            .as_ref()
            .map_or(SqlValue::Null, |cursor| cursor.0.into()),
        query
            .cursor
            .as_ref()
            .map_or(SqlValue::Null, |cursor| cursor.1.clone().into()),
        serde_json::json!(query.kinds).to_string().into(),
        serde_json::json!(query.severities).to_string().into(),
        serde_json::json!(query.groups).to_string().into(),
        CUT_OFF_END_LABEL.to_string().into(),
        WARNING_STOP_END_LABEL.to_string().into(),
        WARNING_STOP_WINDOW_SECS.into(),
        ((query.limit + 1) as i64).into(),
        query
            .to
            .min(query.cursor.as_ref().map_or(query.to, |cursor| cursor.0))
            .into(),
    ]
}

fn statement_costs(conn: &Connection, query: &Query) -> Vec<serde_json::Value> {
    let parameters = parameters(query);
    production_sql().iter().zip(["stored", "starts", "ends", "runs", "notify"]).map(|(sql, source)| {
        let included = match source {
            "starts" => event_source_matches(query, &[("stream.started", "info")]),
            "ends" => event_source_matches(query, &[("stream.ended", "info"), ("stream.ended", "warn"), ("stream.ended", "error")]),
            "runs" => event_source_matches(query, &[("stream.failed", "error"), ("stream.reconnecting", "warn")]),
            "notify" => query.subject.is_none() && event_source_matches(query, &[("notify.sent", "info"), ("notify.sent", "warn")]),
            _ => true,
        };
        if !included {
            return serde_json::json!({"source":source,"skipped":true});
        }
        let plan: Vec<String> = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap()
            .query_map(rusqlite::params_from_iter(&parameters), |row| row.get(3)).unwrap()
            .collect::<rusqlite::Result<_>>().unwrap();
        let mut statement = conn.prepare(sql).unwrap();
        let mut count = 0;
        {
            let mut rows = statement.query(rusqlite::params_from_iter(&parameters)).unwrap();
            while rows.next().unwrap().is_some() {
                count += 1;
            }
        }
        assert!(count <= query.limit + 1);
        serde_json::json!({
            "source":source,"rows":count,"vm_steps":statement.get_status(StatementStatus::VmStep),
            "fullscan_steps":statement.get_status(StatementStatus::FullscanStep),
            "sorts":statement.get_status(StatementStatus::Sort),
            "statement_bytes":statement.get_status(StatementStatus::MemUsed),"plan":plan,
        })
    }).collect()
}

fn legacy_projection_cost(conn: &Connection, query: &Query) -> serde_json::Value {
    let begin = Instant::now();
    let mut statement = conn.prepare(
        "SELECT e.eid,e.at,e.node,e.kind,s.eid,e.title,e.detail,e.severity,e.subject FROM events e
         LEFT JOIN sessions s ON s.id=e.session_id WHERE e.at>=?1 AND e.at<=?2",
    ).unwrap();
    let mut rows = statement.query(params![query.from, query.to]).unwrap();
    let mut decoded_rows = 0;
    let mut decoded_text_bytes = 0usize;
    while let Some(row) = rows.next().unwrap() {
        let _: i64 = row.get(1).unwrap();
        for column in [0, 2, 3, 4, 5, 6, 7, 8] {
            decoded_text_bytes += row
                .get::<_, Option<String>>(column)
                .unwrap()
                .map_or(0, |text| text.len());
        }
        decoded_rows += 1;
    }
    drop(rows);
    serde_json::json!({
        "label":"former_stored_event_projection_only_streamed_without_vec",
        "elapsed_ms":begin.elapsed().as_secs_f64()*1000.0,
        "decoded_rows":decoded_rows,"decoded_text_bytes":decoded_text_bytes,
        "vm_steps":statement.get_status(StatementStatus::VmStep),
        "fullscan_steps":statement.get_status(StatementStatus::FullscanStep),
    })
}

fn timed(conn: &Connection, query: &Query) -> (EventsPage, Duration, u64) {
    let steps = Arc::new(AtomicU64::new(0));
    let observer = Arc::clone(&steps);
    conn.progress_handler(
        1000,
        Some(move || {
            observer.fetch_add(1000, Ordering::Relaxed);
            false
        }),
    )
    .unwrap();
    let begin = Instant::now();
    let result = events(conn, query);
    let elapsed = begin.elapsed();
    conn.progress_handler(0, None::<fn() -> bool>).unwrap();
    (result.unwrap(), elapsed, steps.load(Ordering::Relaxed))
}

fn run_measurement(workload: Workload) {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "bilistream-query-cost-{}-{}-{stamp}.sqlite",
        workload.name,
        std::process::id()
    ));
    let writer = crate::history::schema::open_rw(&path).unwrap();
    seed(&writer, workload);
    let sqlite: String = writer
        .query_row("SELECT sqlite_version()", [], |row| row.get(0))
        .unwrap();
    let wal_bytes =
        std::fs::metadata(path.with_extension("sqlite-wal")).map_or(0, |meta| meta.len());
    let db_bytes = std::fs::metadata(&path).unwrap().len();
    eprintln!(
        "{}",
        serde_json::json!({
        "fixture":workload.name,"sqlite":sqlite,"days":730,"events":workload.events,
        "notify":workload.sends,"sessions":workload.sessions(),"runs":workload.sessions()*13,
        "db_bytes":db_bytes,"wal_bytes":wal_bytes,"os":std::env::consts::OS,"arch":std::env::consts::ARCH,
        "logical_threads":std::thread::available_parallelism().map(|threads|threads.get()).unwrap_or(0),
        "cache":"fresh SQLite connection for cold; OS cache remains warm",
        "measurement_scope":"events query function only; excludes admission, HTTP and encoding",
        "warm_repetitions":11,"p95_method":"nearest rank; maximum of 11 repetitions",
        })
    );
    let base = Query {
        from: START,
        to: START + SPAN,
        limit: 20,
        ..Default::default()
    };
    let mut sparse = base.clone();
    sparse.kinds = vec!["bili".into()];
    let mut failures = base.clone();
    failures.severities = vec!["error".into()];
    let mut deep_runs = base.clone();
    deep_runs.kinds = vec!["stream.failed".into(), "stream.reconnecting".into()];
    deep_runs.cursor = Some((START + SPAN / 3, "session:9/run2".into()));
    let mut subject = base.clone();
    subject.subject = Some("channel".into());
    subject.kinds = vec!["stream".into(), "bili".into()];
    let mut short = base.clone();
    short.from = short.to - DAY;
    for (name, query) in [
        ("full", base),
        ("rare_kind", sparse),
        ("failure", failures),
        ("deep_runs", deep_runs),
        ("subject", subject),
        ("one_day", short),
    ] {
        let reference = reference(workload, &query);
        let cold = crate::history::schema::open_ro(&path).unwrap();
        let (page, cold_elapsed, cold_steps) = timed(&cold, &query);
        verify(&page, &reference);
        let candidates = event_candidates(&cold, &query).unwrap().len();
        assert!(candidates <= 5 * (query.limit + 1));
        let mut times = Vec::with_capacity(11);
        let mut vm_steps = Vec::with_capacity(11);
        for _ in 0..11 {
            let (page, elapsed, steps) = timed(&cold, &query);
            verify(&page, &reference);
            times.push(elapsed);
            vm_steps.push(steps);
        }
        times.sort();
        vm_steps.sort();
        eprintln!(
            "{}",
            serde_json::json!({
            "fixture":workload.name,"query":name,"cold_ms":cold_elapsed.as_secs_f64()*1000.0,
            "warm_p50_ms":times[5].as_secs_f64()*1000.0,"warm_p95_ms":times[10].as_secs_f64()*1000.0,
            "cold_vm_steps_lower_bound":cold_steps,"warm_vm_steps_lower_bound":vm_steps[5],
            "eligible_facts":reference.2,"materialized_candidates":candidates,"page_rows":page.items.len(),
            "encoded_page_bytes":serde_json::to_vec(&page).unwrap().len(),
            "statements":statement_costs(&cold,&query),"baseline_projection":legacy_projection_cost(&cold,&query),
            })
        );
    }
    drop(writer);
    std::fs::remove_file(path).unwrap();
}

#[test]
#[ignore = "730-day bundled-SQLite query costs with 219000 stored events"]
fn event_query_cost_730_days_medium() {
    run_measurement(Workload {
        name: "medium",
        events: 219_000,
        sends: 73_000,
        sessions_per_day: 4,
    });
}

#[test]
#[ignore = "730-day bundled-SQLite query costs with 730000 stored events"]
fn event_query_cost_730_days_high() {
    run_measurement(Workload {
        name: "high",
        events: 730_000,
        sends: 219_000,
        sessions_per_day: 8,
    });
}
