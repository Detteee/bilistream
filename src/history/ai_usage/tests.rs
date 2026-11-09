use super::*;
use crate::ai_usage::{
    AttemptFinished, CaptureState, ContextSnapshot, ModelSnapshot, Protocol, Stage, UsageContext,
    UsageState,
};
use crate::history::{
    event::{Event, EventKind},
    maintain, schema,
    writer::Writer,
};
use serde_json::json;

const NOW: i64 = 1_794_000_000;

fn database(name: &str) -> (Writer, std::path::PathBuf) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!(
        "bilistream-ai-history-{name}-{}-{}.sqlite",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let connection = schema::open_rw(&path).unwrap();
    let mut writer = Writer::new(connection, "local", 77);
    writer
        .apply(&Event {
            at: (NOW - 1000) as u64,
            kind: EventKind::ProcessStarted { version: "test" },
        })
        .unwrap();
    (writer, path)
}

fn query() -> UsageQuery {
    UsageQuery {
        from: NOW - 100,
        to: NOW + 100,
        max_points: 400,
        limit: 25,
        ..UsageQuery::default()
    }
}

fn start(sequence: u64, purpose: Purpose, scene: Scene) -> AttemptStarted {
    let mut attribution = UsageContext::new(purpose, scene, Some("group:1"));
    attribution.operation_id = "operation-one".to_string();
    attribution.batch_id = Some("batch-one".to_string());
    attribution.memory_domain_ref = Some("community:one".to_string());
    attribution.stage = Stage::Initial;
    AttemptStarted {
        meter_boot: 42,
        sequence,
        started_at: NOW as u64,
        attribution,
        model: ModelSnapshot::new("provider", "same-model", Protocol::ChatCompletions, 32000),
        context: ContextSnapshot {
            requested_output_tokens: Some(8000),
            capture_state: CaptureState::Complete,
            ..ContextSnapshot::default()
        },
    }
}

fn finish(started: AttemptStarted, input: u64, output: u64) -> AttemptFinished {
    AttemptFinished {
        finished_at: started.started_at + 1,
        elapsed_ms: 789,
        outcome: Outcome::Success,
        http_status: Some(200),
        reported_model: Some("same-model".to_string()),
        usage: NormalizedUsage::from_response(
            Protocol::ChatCompletions,
            &json!({"usage":{
                "prompt_tokens": input, "completion_tokens": output, "total_tokens":input + output,
                "prompt_tokens_details":{"cached_tokens": input / 2},
                "completion_tokens_details":{"reasoning_tokens":output / 2}
            }}),
        ),
        started,
    }
}

fn write(writer: &mut Writer, finished: &AttemptFinished) {
    writer
        .apply(&Event {
            at: finished.finished_at,
            kind: EventKind::AiUsageFinished(Box::new(finished.clone())),
        })
        .unwrap();
}

#[test]
fn terminal_recovers_missing_start_and_duplicate_messages_do_not_change_consumption() {
    let (mut writer, _) = database("idempotent");
    let record = finish(start(1, Purpose::Memory, Scene::BiliRoom), 2000, 100);
    write(&mut writer, &record);
    writer
        .apply(&Event {
            at: NOW as u64,
            kind: EventKind::AiUsageStarted(Box::new(record.started.clone())),
        })
        .unwrap();
    let mut repeated = record.clone();
    repeated.usage.total_tokens = Some(999999);
    write(&mut writer, &repeated);
    let summary = summary(&writer.conn, "local", &query()).unwrap();
    assert_eq!(summary.totals.attempts, 1);
    assert_eq!(summary.totals.total_tokens, 2100);
    assert_eq!(summary.totals.cache_read_tokens, 1000);
    assert_eq!(summary.totals.reasoning_tokens, 50);
    assert_eq!(summary.totals.pending_attempts, 0);
    let row = &requests(&writer.conn, "local", &query()).unwrap().items[0];
    assert_eq!(row.started.attribution.scene, Scene::BiliRoom);
    assert_eq!(
        row.started.attribution.memory_domain_ref.as_deref(),
        Some("community:one")
    );
}

#[test]
fn purpose_and_scene_filters_do_not_duplicate_linked_community_consumption() {
    let (mut writer, _) = database("facets");
    for (sequence, purpose, scene) in [
        (1, Purpose::Reply, Scene::QqGroup),
        (2, Purpose::Reply, Scene::BiliRoom),
        (3, Purpose::Memory, Scene::BiliRoom),
        (4, Purpose::Vision, Scene::BiliRoom),
    ] {
        write(
            &mut writer,
            &finish(start(sequence, purpose, scene), 100, 10),
        );
    }
    let whole = summary(&writer.conn, "local", &query()).unwrap();
    assert_eq!(
        whole
            .purposes
            .iter()
            .map(|group| group.totals.total_tokens)
            .sum::<u64>(),
        whole.totals.total_tokens
    );
    let mut selected = query();
    selected.display_group = Some("danmaku".to_string());
    assert_eq!(
        summary(&writer.conn, "local", &selected)
            .unwrap()
            .totals
            .attempts,
        1
    );
    selected.display_group = None;
    selected.scene = Some(Scene::BiliRoom);
    assert_eq!(
        summary(&writer.conn, "local", &selected)
            .unwrap()
            .totals
            .attempts,
        3
    );
    selected.scene = None;
    selected.memory_domain_ref = Some("community:one".to_string());
    assert_eq!(
        summary(&writer.conn, "local", &selected)
            .unwrap()
            .totals
            .attempts,
        4
    );
}

#[test]
fn partial_total_only_and_explicit_zero_have_different_coverage() {
    let (mut writer, _) = database("partial");
    write(
        &mut writer,
        &finish(start(1, Purpose::Reply, Scene::QqGroup), 100, 20),
    );
    let mut total_only = finish(start(2, Purpose::Judge, Scene::QqGroup), 0, 0);
    total_only.usage = NormalizedUsage::from_response(
        Protocol::ChatCompletions,
        &json!({"usage":{"total_tokens":45}}),
    );
    write(&mut writer, &total_only);
    let mut unknown = finish(start(3, Purpose::Judge, Scene::QqGroup), 0, 0);
    unknown.usage = NormalizedUsage::default();
    unknown.outcome = Outcome::Cancelled;
    write(&mut writer, &unknown);
    write(
        &mut writer,
        &finish(start(4, Purpose::Probe, Scene::Admin), 0, 0),
    );
    let mut input_only = finish(start(5, Purpose::Vision, Scene::QqGroup), 0, 0);
    input_only.usage = NormalizedUsage::from_response(
        Protocol::ChatCompletions,
        &json!({"usage":{"prompt_tokens":77}}),
    );
    write(&mut writer, &input_only);
    let totals = summary(&writer.conn, "local", &query()).unwrap().totals;
    assert_eq!(totals.attempts, 5);
    assert_eq!(totals.known_total_attempts, 3);
    assert_eq!(totals.unknown_total_attempts, 2);
    assert_eq!(totals.input_tokens, 177);
    assert_eq!(totals.total_tokens, 165);
    assert_eq!(
        totals.allocated_input_tokens + totals.allocated_output_tokens + totals.unallocated_tokens,
        totals.total_tokens
    );
    assert_eq!(totals.unallocated_tokens, 45);
    assert_eq!(totals.failed_attempts, 1);
}

#[test]
fn pagination_filters_before_limiting_and_has_a_stable_tie_breaker() {
    let (mut writer, _) = database("pages");
    for sequence in 1..=6 {
        write(
            &mut writer,
            &finish(
                start(
                    sequence,
                    if sequence % 2 == 0 {
                        Purpose::Memory
                    } else {
                        Purpose::Reply
                    },
                    Scene::QqGroup,
                ),
                sequence * 10,
                1,
            ),
        );
    }
    let mut selected = query();
    selected.purpose = Some(Purpose::Memory);
    selected.limit = 2;
    let first = requests(&writer.conn, "local", &selected).unwrap();
    assert_eq!(first.items.len(), 2);
    assert!(first.more);
    selected.cursor = first.next_cursor;
    let second = requests(&writer.conn, "local", &selected).unwrap();
    assert_eq!(second.items.len(), 1);
    assert!(!second.more);
    let mut identifiers: Vec<_> = first
        .items
        .iter()
        .chain(second.items.iter())
        .map(|item| item.attempt_id.clone())
        .collect();
    identifiers.sort();
    identifiers.dedup();
    assert_eq!(identifiers.len(), 3);
    assert!(first
        .items
        .iter()
        .chain(second.items.iter())
        .all(|item| item.started.attribution.purpose == Purpose::Memory));
}

#[test]
fn clear_and_retention_prevent_late_terminal_resurrection() {
    let (mut writer, _) = database("fences");
    let mut old = start(1, Purpose::Reply, Scene::QqGroup);
    old.meter_boot = crate::ai_usage::meter_boot();
    let finished = finish(old.clone(), 400, 20);
    write(&mut writer, &finished);
    writer.conn.execute_batch("BEGIN IMMEDIATE").unwrap();
    clear(&writer.conn, NOW as u64 + 5, old.meter_boot, 1).unwrap();
    writer.conn.execute_batch("COMMIT").unwrap();
    write(&mut writer, &finished);
    assert!(requests(&writer.conn, "local", &query())
        .unwrap()
        .items
        .is_empty());
    let mut next = old;
    next.sequence = 2;
    next.started_at += 6;
    let next_finished = finish(next, 500, 20);
    write(&mut writer, &next_finished);
    assert_eq!(
        requests(&writer.conn, "local", &query())
            .unwrap()
            .items
            .len(),
        1
    );
    prune(&writer.conn, NOW + 7).unwrap();
    write(&mut writer, &next_finished);
    assert!(requests(&writer.conn, "local", &query())
        .unwrap()
        .items
        .is_empty());
    let result = coverage(&writer.conn, &query()).unwrap();
    assert!(result.partial);
    assert_eq!(result.pruned_before, Some(NOW + 7));
}

#[test]
fn row_cap_preserves_retained_attempts_and_age_fence_prevents_replay() {
    let (mut writer, _) = database("cap");
    let records: Vec<_> = (1..=6)
        .map(|sequence| finish(start(sequence, Purpose::Reply, Scene::QqGroup), 10, 1))
        .collect();
    for record in &records {
        write(&mut writer, record);
    }
    assert_eq!(prune(&writer.conn, NOW - 1000).unwrap(), 0);
    for record in &records {
        write(&mut writer, record);
    }
    let result = requests(&writer.conn, "local", &query()).unwrap();
    assert_eq!(result.items.len(), 6);
    assert_eq!(prune(&writer.conn, NOW + 1).unwrap(), 6);
    for record in &records {
        write(&mut writer, record);
    }
    assert!(requests(&writer.conn, "local", &query())
        .unwrap()
        .items
        .is_empty());
}

#[test]
fn interrupted_attempt_retains_snapshot_and_does_not_gain_fake_tokens() {
    let (mut writer, path) = database("restart");
    let pending = start(10, Purpose::Learning, Scene::BiliRoom);
    writer
        .apply(&Event {
            at: pending.started_at,
            kind: EventKind::AiUsageStarted(Box::new(pending.clone())),
        })
        .unwrap();
    drop(writer);
    let connection = schema::open_rw(&path).unwrap();
    process_started(&connection, "local", NOW + 20, 43).unwrap();
    let row = &requests(&connection, "local", &query()).unwrap().items[0];
    assert_eq!(row.outcome, Some(Outcome::Interrupted));
    assert_eq!(row.usage.total_tokens, None);
    assert_eq!(row.started.model.context_window_tokens, Some(32000));
    assert_eq!(row.started.context.requested_output_tokens, Some(8000));
    assert!(coverage(&connection, &query()).unwrap().partial);
}

#[test]
fn activity_counts_distinguish_requests_and_ignore_empty_or_filtered_handles() {
    let (mut writer, _) = database("activity-counts");
    for (sequence, purpose) in [
        (1, Purpose::Judge),
        (2, Purpose::Vision),
        (3, Purpose::Reply),
        (4, Purpose::Reply),
    ] {
        write(
            &mut writer,
            &finish(start(sequence, purpose, Scene::BiliRoom), 10, 1),
        );
    }
    for sequence in 5..=6 {
        let mut started = start(sequence, Purpose::Learning, Scene::BiliRoom);
        started.attribution.operation_id = format!("operation-{sequence}");
        started.attribution.batch_id = Some("batch-two".into());
        write(&mut writer, &finish(started, 10, 1));
    }
    let mut blank = start(7, Purpose::Other, Scene::BiliRoom);
    blank.attribution.operation_id.clear();
    blank.attribution.batch_id = Some(String::new());
    write(&mut writer, &finish(blank, 10, 1));
    let mut outside = start(8, Purpose::Other, Scene::BiliRoom);
    outside.started_at = (query().from - 1) as u64;
    outside.attribution.operation_id = "outside".into();
    outside.attribution.batch_id = Some("outside".into());
    write(&mut writer, &finish(outside, 10, 1));
    let all = summary(&writer.conn, "local", &query()).unwrap();
    assert_eq!(all.totals.attempts, 7);
    assert_eq!(all.operation_count, 3);
    assert_eq!(all.batch_count, 2);
    assert_eq!(all.activity_count_basis, ActivityCountBasis::PerNode);
    let mut selected = query();
    selected.display_group = Some("danmaku".into());
    let replies = summary(&writer.conn, "local", &selected).unwrap();
    assert_eq!(replies.totals.attempts, 2);
    assert_eq!((replies.operation_count, replies.batch_count), (1, 1));
    selected.display_group = None;
    selected.batch_id = Some("batch-two".into());
    let batch = summary(&writer.conn, "local", &selected).unwrap();
    assert_eq!(batch.totals.attempts, 2);
    assert_eq!((batch.operation_count, batch.batch_count), (2, 1));
}

#[test]
fn context_series_keeps_attempt_snapshots_instead_of_summing_window_occupancy() {
    let (mut writer, _) = database("context");
    for (sequence, input) in [(1, 8000), (2, 12000), (3, 15000)] {
        let mut started = start(sequence, Purpose::Reply, Scene::BiliRoom);
        started.started_at += sequence;
        write(&mut writer, &finish(started, input, 100));
    }
    let mut selected = query();
    selected.display_group = Some("danmaku".to_string());
    let rows = requests(&writer.conn, "local", &selected).unwrap();
    let detail = context(&writer.conn, "local", &selected, &rows.items[0].attempt_id).unwrap();
    assert_eq!(detail.operation.len(), 3);
    assert_eq!(
        detail
            .operation
            .iter()
            .map(|item| item.usage.input_tokens.unwrap())
            .sum::<u64>(),
        35000
    );
    let peak = detail
        .operation
        .iter()
        .map(|item| item.usage.input_tokens.unwrap())
        .max()
        .unwrap();
    assert_eq!(peak, 15000);
    assert_eq!(peak as f64 / 32000.0, 0.46875);
}

#[test]
fn writer_scrubs_every_saved_string_and_owner_payload_preserves_legacy_gaps() {
    let (mut writer, path) = database("safe");
    writer.set_secrets(vec!["hidden-synthetic-secret".to_string()]);
    let mut started = start(1, Purpose::Reply, Scene::QqGroup);
    started.attribution.scope_ref = Some("hidden-synthetic-secret".to_string());
    started.attribution.batch_id = Some("hidden-synthetic-secret".to_string());
    started.model.model_id = "hidden-synthetic-secret".to_string();
    let mut record = finish(started, 0, 0);
    record.reported_model = Some("hidden-synthetic-secret".to_string());
    write(&mut writer, &record);
    writer
        .apply(&Event {
            at: NOW as u64,
            kind: EventKind::OwnerChanged {
                from: Some("jp".to_string()),
                to: Some("ca".to_string()),
                failover: true,
            },
        })
        .unwrap();
    let payload: String = writer
        .conn
        .query_row(
            "SELECT payload FROM events WHERE kind='cluster.owner_changed'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&payload).unwrap(),
        json!({"version":1,"from":"jp","to":"ca","failover":true})
    );
    let serialized =
        serde_json::to_string(&requests(&writer.conn, "local", &query()).unwrap()).unwrap();
    assert!(!serialized.contains("hidden-synthetic-secret"));
    let needles = b"hidden-synthetic-secret";
    for file in [
        path.clone(),
        std::path::PathBuf::from(format!("{}-wal", path.display())),
    ] {
        if let Ok(bytes) = std::fs::read(file) {
            assert!(!bytes.windows(needles.len()).any(|part| part == needles));
        }
    }
}

#[test]
fn loss_tracking_is_conservative_durable_and_not_double_counted() {
    let (writer, path) = database("loss");
    observe_drops(&writer.conn, NOW as u64, 4).unwrap();
    observe_drops(&writer.conn, NOW as u64 + 2, 4).unwrap();
    drop(writer);
    let connection = schema::open_ro(&path).unwrap();
    let state = coverage(&connection, &query()).unwrap();
    assert_eq!(state.loss_count, 4);
    assert!(state.partial);
    assert_eq!(state.loss_to, Some(NOW));
}

#[test]
fn global_clear_removes_usage_and_resets_coverage_without_deleting_the_fence() {
    let (mut writer, _) = database("global-clear");
    write(
        &mut writer,
        &finish(start(1, Purpose::Reply, Scene::QqGroup), 5, 6),
    );
    maintain::clear(&writer.conn).unwrap();
    assert_eq!(
        writer
            .conn
            .query_row("SELECT count(*) FROM ai_attempts", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        writer
            .conn
            .query_row(
                "SELECT clear_meter_boot FROM ai_usage_state WHERE id=1",
                [],
                |row| row.get::<_, u64>(0)
            )
            .unwrap(),
        crate::ai_usage::meter_boot()
    );
}

#[test]
fn validation_and_query_plan_keep_work_bounded_and_unknown_distinct() {
    let (writer, _) = database("validation");
    let invalid = HashMap::from([("purpose".to_string(), "pretend".to_string())]);
    assert!(parse(&invalid, NOW).is_err());
    assert!(parse(&HashMap::from([("from".to_string(), "1".to_string())]), NOW).is_err());
    let query = parse(&HashMap::new(), NOW).unwrap();
    assert_eq!(query.limit, 25);
    let plan: String = writer.conn.query_row("EXPLAIN QUERY PLAN SELECT attempt_id FROM ai_attempts WHERE purpose='memory' AND started_at>=1 AND started_at<2",[],|row|row.get(3)).unwrap();
    assert!(plan.contains("ai_attempts_purpose_time"), "{plan}");
    assert_eq!(NormalizedUsage::default().state, UsageState::Missing);
}

#[test]
fn aligned_grid_respects_the_requested_point_bound() {
    let (writer, _) = database("bounded-grid");
    for max_points in [1, 2, 24, 400, 2000] {
        for tz_offset_min in [-720, 0, 345, 840] {
            let selected = UsageQuery {
                from: NOW + 1,
                to: NOW + 1 + 90 * 86_400,
                bucket: Some("hour".to_string()),
                tz_offset_min,
                max_points,
                limit: 25,
                ..UsageQuery::default()
            };
            let result = summary(&writer.conn, "local", &selected).unwrap();
            assert!(result.buckets.len() <= max_points);
            assert!(result.buckets.first().unwrap().at <= selected.from);
            assert!(result.buckets.last().unwrap().at + result.step >= selected.to);
        }
    }
}

#[test]
fn invalid_receipt_fields_preserve_independently_known_metrics() {
    let (mut writer, _) = database("invalid-fields");
    let mut invalid_total = finish(start(1, Purpose::Reply, Scene::QqGroup), 0, 0);
    invalid_total.usage = NormalizedUsage::from_response(
        Protocol::ChatCompletions,
        &json!({"usage":{"prompt_tokens":100,"completion_tokens":20,"total_tokens":"invalid"}}),
    );
    write(&mut writer, &invalid_total);
    let mut invalid_cache = finish(start(2, Purpose::Reply, Scene::QqGroup), 0, 0);
    invalid_cache.usage = NormalizedUsage::from_response(
        Protocol::ChatCompletions,
        &json!({"usage":{"prompt_tokens":200,"completion_tokens":20,"total_tokens":220,"prompt_tokens_details":{"cached_tokens":-1}}}),
    );
    write(&mut writer, &invalid_cache);
    let result = summary(&writer.conn, "local", &query()).unwrap();
    assert_eq!(result.totals.input_tokens, 300);
    assert_eq!(result.totals.input_known_attempts, 2);
    assert_eq!(result.totals.total_tokens, 220);
    assert_eq!(result.totals.known_total_attempts, 1);
    assert_eq!(result.totals.allocated_input_tokens, 200);
    assert_eq!(result.totals.allocated_output_tokens, 20);
    assert_eq!(result.totals.cache_known_attempts, 0);
}

#[test]
fn model_group_bound_preserves_consumption_and_exact_provider_pairs() {
    let (mut writer, _) = database("model-groups");
    for sequence in 1..=80 {
        let mut started = start(sequence, Purpose::Reply, Scene::QqGroup);
        started.model.provider_id = format!("provider-{sequence}");
        write(&mut writer, &finish(started, 10, 1));
    }
    let result = summary(&writer.conn, "local", &query()).unwrap();
    assert_eq!(result.models.len(), 64);
    assert!(result.groups_truncated);
    assert_eq!(
        result
            .models
            .iter()
            .map(|group| group.totals.total_tokens)
            .sum::<u64>(),
        result.totals.total_tokens
    );
    let mut selected = query();
    selected.provider_id = Some("provider-1".to_string());
    selected.model_id = Some("same-model".to_string());
    assert_eq!(
        summary(&writer.conn, "local", &selected)
            .unwrap()
            .totals
            .attempts,
        1
    );
}
