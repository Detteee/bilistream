use super::*;
use crate::ai_usage::{
    AttemptFinished, AttemptStarted, ContextSnapshot, ModelSnapshot, NormalizedUsage, Outcome,
    Protocol, Purpose, Scene, UsageContext,
};
use crate::history::ai_usage;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::params;
use std::collections::BTreeMap;
use std::sync::{atomic::AtomicUsize, atomic::Ordering, Arc};

fn rank_rows(body: &Value, metric: &str, dimension: &str) -> BTreeMap<String, (f64, bool)> {
    body["rankings"][metric][dimension]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            (
                row["key"].as_str().unwrap().to_string(),
                (
                    row["value"].as_f64().unwrap(),
                    row["estimated"].as_bool().unwrap(),
                ),
            )
        })
        .collect()
}

#[test]
fn two_year_summary_reports_hourly_truncation_and_complete_daily_coverage() {
    let (writer, _) = writer("summary-two-year-truncation");
    let from = T0.div_euclid(DAY) * DAY - 730 * DAY + 3600;
    let to = from + 730 * DAY;
    raw_session(&writer, "first-day", 1, from + 30, Some(from + 90));
    raw_session(&writer, "last-day", 2, to - 60, Some(to - 30));
    for (bucket, truncated, displayed_seconds) in [("hour", true, 60), ("day", false, 90)] {
        let selected = query::parse(
            &params(&[
                ("from", &from.to_string()),
                ("to", &to.to_string()),
                ("tz_offset_min", "330"),
                ("bucket", bucket),
            ]),
            to,
            730,
            50,
        )
        .unwrap();
        assert_eq!((selected.from, selected.to), (from, to));
        let summary = query::summary(&writer.conn, &selected, "local", to).unwrap();
        assert_eq!(summary.buckets.len(), 731);
        assert_eq!(
            summary
                .buckets
                .iter()
                .flat_map(|bucket| bucket.live_secs.values())
                .sum::<i64>(),
            displayed_seconds,
        );
        let rendered = query::render_summary(&summary, &[]);
        assert_eq!(rendered["buckets_truncated"], truncated);
        assert_eq!(rendered["kpis"]["live_secs"], 90);
        assert_eq!(rendered["kpis"]["sessions"], 2);
    }
}

#[test]
fn full_range_duration_rankings_include_sessions_beyond_the_first_five_hundred() {
    let (writer, _) = writer("summary-complete-range");
    writer
        .conn
        .execute(
            "WITH RECURSIVE selected(sequence) AS (
           SELECT 1 UNION ALL SELECT sequence+1 FROM selected WHERE sequence<601)
         INSERT INTO sessions(eid,node,boot_id,seq,platform,channel_id,channel_name,
                              started_at,last_seen_at,ended_at)
         SELECT 'rank-'||sequence,'local',7,sequence,'YT',
                CASE WHEN sequence=1 THEN 'old' ELSE 'later' END,
                CASE WHEN sequence=1 THEN 'Older channel' ELSE 'Later channel' END,
                CASE WHEN sequence=1 THEN ?1 ELSE ?1+3600+(sequence-2)*60 END,
                CASE WHEN sequence=1 THEN ?1+3600 ELSE ?1+3600+(sequence-2)*60+30 END,
                CASE WHEN sequence=1 THEN ?1+3600 ELSE ?1+3600+(sequence-2)*60+30 END
         FROM selected",
            [T0],
        )
        .unwrap();
    let mut selected = q(T0, T0 + 39_600);
    selected.limit = 500;
    let first_page = query::sessions(&writer.conn, &selected, selected.to).unwrap();
    assert_eq!(first_page.items.len(), 500);
    assert!(first_page.more);
    assert!(first_page.items.iter().all(|row| row.channel_id == "later"));
    let summary = query::summary(&writer.conn, &selected, "local", selected.to).unwrap();
    assert_eq!(summary.version, 2);
    assert_eq!(summary.kpis.sessions, 601);
    assert_eq!(summary.kpis.live_secs, 21_600);
    assert_eq!(
        summary
            .channel_shares
            .iter()
            .map(|row| row.seconds)
            .sum::<i64>(),
        21_600
    );
    let rendered = query::render_summary(&summary, &[]);
    assert_eq!(
        rank_rows(&rendered, "duration", "channels"),
        BTreeMap::from([
            ("Older channel".to_string(), (3600.0, false)),
            ("Later channel".to_string(), (18_000.0, false)),
        ]),
    );
    selected.limit = 1;
    let tiny_page = query::summary(&writer.conn, &selected, "local", selected.to).unwrap();
    assert_eq!(
        query::render_summary(&tiny_page, &[])["rankings"],
        rendered["rankings"],
    );
}

#[test]
fn shared_broadcast_totals_are_apportioned_once_across_distinct_nodes() {
    let (mut first, _) = writer_node("summary-shares-first", "first");
    let (mut second, _) = writer_node("summary-shares-second", "second");
    for (writer, start, end_at, channel) in [
        (&mut first, T0, T0 + 60, "First channel"),
        (&mut second, T0 + 60, T0 + 240, "Second channel"),
    ] {
        session(writer, 1, start, Some("shared-live"));
        end(writer, 1, end_at, EndReason::SourceEnded);
        writer
            .conn
            .execute(
                "UPDATE sessions SET channel_id=?1,channel_name=?1,area_v2=NULL",
                [channel],
            )
            .unwrap();
        writer
            .conn
            .execute(
                "INSERT INTO bili_lives(live_key,node,room,started_at,ended_at,summary_phase,
                                     watched_count,danmu_num,add_fans)
             VALUES ('shared-live',?1,1,?2,?3,'done',1000,120,12)",
                params![writer.node, T0, T0 + 240],
            )
            .unwrap();
    }
    let mut selected = q(T0, T0 + 300);
    selected.calendar = true;
    let first_parts = query::summary(&first.conn, &selected, "first", selected.to).unwrap();
    let mut second_parts = query::summary(&second.conn, &selected, "second", selected.to).unwrap();
    second_parts.source = None;
    let mut duplicate = first_parts.clone();
    duplicate.source = None;
    duplicate.buckets_truncated = true;
    duplicate.kpis.live_secs = 99_999;
    let combined = query::merge_summary(vec![first_parts, second_parts, duplicate]);
    assert_eq!(combined.version, 2);
    assert_eq!(combined.kpis.live_secs, 240);
    assert_eq!(combined.kpis.sessions, 1);
    assert_eq!(combined.per_node.len(), 2);
    assert_eq!(
        combined
            .calendar
            .iter()
            .map(|(_, seconds, _)| seconds)
            .sum::<i64>(),
        240
    );
    assert!(!combined.buckets_truncated);
    assert_eq!(combined.audience_shares.len(), 1);
    let weights = combined.audience_shares.values().next().unwrap();
    assert_eq!(weights.channels.values().sum::<i64>(), 240);
    assert_eq!(weights.danmu, Some(120));
    assert_eq!(weights.add_fans, Some(12));
    let rendered = query::render_summary(&combined, &[]);
    assert_eq!(rendered["kpis"]["watched"], 1000);
    assert_eq!(rendered["kpis"]["danmu"], 120);
    assert_eq!(rendered["kpis"]["add_fans"], 12);
    assert_eq!(
        rank_rows(&rendered, "danmu", "channels"),
        BTreeMap::from([
            ("First channel".to_string(), (30.0, true)),
            ("Second channel".to_string(), (90.0, true)),
        ]),
    );
    assert_eq!(
        rank_rows(&rendered, "add_fans", "channels"),
        BTreeMap::from([
            ("First channel".to_string(), (3.0, true)),
            ("Second channel".to_string(), (9.0, true)),
        ]),
    );
    assert_eq!(
        rank_rows(&rendered, "danmu", "areas"),
        BTreeMap::from([("unknown".to_string(), (120.0, false))]),
    );
}

#[test]
fn old_selected_calendar_clips_partial_days_and_counts_only_in_range_failures() {
    let (writer, _) = writer("summary-old-calendar");
    let first_day = T0.div_euclid(DAY) * DAY - 500 * DAY - 330 * 60;
    let from = first_day + 20 * 3600;
    let to = first_day + 2 * DAY + 2 * 3600;
    raw_session(
        &writer,
        "old-selected",
        1,
        first_day + 19 * 3600,
        Some(to + 3600),
    );
    raw_session(&writer, "current-excluded", 2, T0 - 3600, Some(T0));
    for (index, at) in [from - 1, first_day + 21 * 3600, first_day + DAY, to]
        .into_iter()
        .enumerate()
    {
        writer.conn.execute(
            "INSERT INTO runs(eid,session_id,run,started_at,last_seen_at,ended_at,counted_failure)
             VALUES (?1,1,?2,?3-30,?3,?3,1)",
            params![format!("failure-{index}"),index as i64,at],
        ).unwrap();
    }
    let mut selected = q(from, to);
    selected.calendar = true;
    selected.tz_offset_min = 330;
    let summary = query::summary(&writer.conn, &selected, "local", T0).unwrap();
    assert_eq!(
        summary.calendar,
        vec![
            (first_day, 4 * 3600, 1),
            (first_day + DAY, DAY, 1),
            (first_day + 2 * DAY, 2 * 3600, 0),
        ],
    );
    assert_eq!(summary.kpis.live_secs, 30 * 3600);
    assert_eq!(summary.kpis.failures, 2);
    let rendered = query::render_summary(&summary, &[]);
    assert_eq!(rendered["calendar"][0]["day"], first_day);
    assert_eq!(rendered["calendar"][2]["day"], first_day + 2 * DAY);
}

#[test]
fn session_bounds_reads_only_locator_columns_and_respects_pruned_identity() {
    let (writer, _) = writer("summary-narrow-bounds");
    raw_session(&writer, "ended", 1, T0 - 500 * DAY, Some(T0 - 499 * DAY));
    raw_session(&writer, "open", 2, T0 - DAY, None);
    raw_session(&writer, "pruned", 3, T0 - DAY, Some(T0));
    writer
        .conn
        .execute("UPDATE sessions SET pruned=1 WHERE eid='pruned'", [])
        .unwrap();
    let denied = Arc::new(AtomicUsize::new(0));
    let tracked = Arc::clone(&denied);
    writer
        .conn
        .authorizer(Some(move |context: AuthContext<'_>| {
            if let AuthAction::Read {
                table_name,
                column_name,
            } = context.action
            {
                let allowed = match table_name {
                    "sessions" => matches!(
                        column_name,
                        "eid" | "node" | "started_at" | "ended_at" | "pruned"
                    ),
                    "json_each" | "sqlite_master" => true,
                    _ => false,
                };
                if !allowed {
                    tracked.fetch_add(1, Ordering::Relaxed);
                    return Authorization::Deny;
                }
            }
            Authorization::Allow
        }))
        .unwrap();
    assert!(writer
        .conn
        .prepare("SELECT sum(b_sum) FROM sample_frames")
        .is_err());
    let denied_before = denied.load(Ordering::Relaxed);
    let mut selected = q(T0 - 3600, T0);
    selected.id = Some("ended,open,pruned,missing".to_string());
    let found = query::session_bounds(&writer.conn, &selected).unwrap();
    assert_eq!(denied.load(Ordering::Relaxed), denied_before);
    assert_eq!(
        found,
        vec![
            query::SessionBounds {
                id: "ended".into(),
                node: "local".into(),
                started_at: T0 - 500 * DAY,
                ended_at: Some(T0 - 499 * DAY)
            },
            query::SessionBounds {
                id: "open".into(),
                node: "local".into(),
                started_at: T0 - DAY,
                ended_at: None
            },
        ]
    );
    assert!(query::sessions(&writer.conn, &selected, T0).is_err());
    assert!(denied.load(Ordering::Relaxed) > denied_before);
    selected.id = None;
    assert!(query::session_bounds(&writer.conn, &selected).is_err());
}

fn usage_start(sequence: u64, at: i64, operation: &str) -> AttemptStarted {
    let mut attribution = UsageContext::new(Purpose::Reply, Scene::QqGroup, Some("group:test"));
    attribution.operation_id = operation.to_string();
    attribution.batch_id = Some("shared-batch".into());
    AttemptStarted {
        meter_boot: 88,
        sequence,
        started_at: at as u64,
        attribution,
        model: ModelSnapshot::new("fixture", "model", Protocol::ChatCompletions, 32_000),
        context: ContextSnapshot::default(),
    }
}

#[test]
fn two_year_usage_defaults_to_exact_daily_buckets_and_keeps_null_requests() {
    let (mut writer, _) = writer("summary-usage-daily");
    let from = T0.div_euclid(DAY) * DAY - 730 * DAY + 3600;
    let to = from + 730 * DAY;
    let selected = ai_usage::parse(
        &params(&[
            ("from", &from.to_string()),
            ("to", &to.to_string()),
            ("tz_offset_min", "330"),
        ]),
        to,
    )
    .unwrap();
    let first_day = from - 3600 - 330 * 60;
    assert_eq!(selected.max_points, 731);
    assert_eq!(selected.step(), DAY);
    assert_eq!(selected.grid_start(), first_day);
    for (sequence, at, operation, tokens) in [
        (1, from - 1, "excluded-before", Some(9999)),
        (2, from, "operation-one", Some(12)),
        (3, first_day + DAY + 3600, "operation-one", None),
        (4, to - 1, "operation-two", Some(0)),
        (5, to, "excluded-after", Some(9999)),
    ] {
        let usage = tokens.map_or_else(
            || NormalizedUsage::empty(Protocol::ChatCompletions),
            |total| NormalizedUsage::from_response(
                Protocol::ChatCompletions,
                &json!({"usage":{"prompt_tokens":total * 5 / 6,"completion_tokens":total-total * 5 / 6,"total_tokens":total}}),
            ),
        );
        writer
            .apply(&ev(
                at + 1,
                EventKind::AiUsageFinished(Box::new(AttemptFinished {
                    started: usage_start(sequence, at, operation),
                    finished_at: (at + 1) as u64,
                    elapsed_ms: 1,
                    outcome: if tokens.is_none() {
                        Outcome::Cancelled
                    } else {
                        Outcome::Success
                    },
                    http_status: tokens.map(|_| 200),
                    reported_model: None,
                    usage,
                })),
            ))
            .unwrap();
    }
    writer
        .apply(&ev(
            from + 365 * DAY,
            EventKind::AiUsageStarted(Box::new(usage_start(
                6,
                from + 365 * DAY,
                "operation-three",
            ))),
        ))
        .unwrap();
    let summary = ai_usage::summary(&writer.conn, "local", &selected).unwrap();
    assert_eq!(summary.query, selected);
    assert_eq!(summary.step, DAY);
    assert_eq!(summary.buckets.len(), 731);
    assert_eq!(summary.buckets.first().unwrap().at, first_day);
    assert_eq!(summary.buckets.last().unwrap().at, first_day + 730 * DAY);
    assert!(summary
        .buckets
        .windows(2)
        .all(|pair| pair[1].at - pair[0].at == DAY));
    assert_eq!(summary.totals.attempts, 4);
    assert_eq!(summary.totals.known_total_attempts, 2);
    assert_eq!(summary.totals.unknown_total_attempts, 2);
    assert_eq!(summary.totals.total_tokens, 12);
    assert_eq!(summary.totals.failed_attempts, 1);
    assert_eq!(summary.totals.pending_attempts, 1);
    assert_eq!((summary.operation_count, summary.batch_count), (3, 1));
    assert_eq!(summary.buckets[0].totals.total_tokens, 12);
    assert_eq!(summary.buckets[1].totals.unknown_total_attempts, 1);
    assert_eq!(summary.buckets[730].totals.known_total_attempts, 1);
    assert_eq!(summary.buckets[730].totals.total_tokens, 0);
    assert_eq!(
        summary
            .buckets
            .iter()
            .map(|bucket| bucket.totals.attempts)
            .sum::<u64>(),
        4
    );
    let mut page_query = selected;
    page_query.limit = 2;
    let first = ai_usage::requests(&writer.conn, "local", &page_query).unwrap();
    assert!(first.more);
    page_query.cursor = first.next_cursor.clone();
    let second = ai_usage::requests(&writer.conn, "local", &page_query).unwrap();
    assert!(!second.more);
    let requests = first
        .items
        .into_iter()
        .chain(second.items)
        .collect::<Vec<_>>();
    assert_eq!(
        requests
            .iter()
            .map(|row| row.started.sequence)
            .collect::<Vec<_>>(),
        vec![4, 6, 3, 2]
    );
    assert_eq!(requests[0].usage.total_tokens, Some(0));
    assert_eq!(requests[1].usage.total_tokens, None);
    assert_eq!(requests[1].outcome, None);
    assert_eq!(requests[2].usage.total_tokens, None);
    assert_eq!(requests[2].outcome, Some(Outcome::Cancelled));
    assert_eq!(requests[3].usage.total_tokens, Some(12));
}
