use super::*;
use crate::ai_usage::{
    AttemptFinished, AttemptStarted, ContextSnapshot, ModelSnapshot, NormalizedUsage, Outcome,
    Protocol, UsageContext,
};
use crate::config::ClusterPeer;
use axum::http::{header, HeaderValue};
use rusqlite::Connection;
use std::sync::Mutex;

const NOW: i64 = 1_000_000;

fn query() -> UsageQuery {
    UsageQuery {
        from: NOW - 86_400,
        to: NOW,
        limit: 2,
        max_points: 24,
        ..UsageQuery::default()
    }
}

fn parameters(query: &UsageQuery) -> HashMap<String, String> {
    let mut parameters = HashMap::from([
        ("from".to_string(), query.from.to_string()),
        ("to".to_string(), query.to.to_string()),
        ("limit".to_string(), query.limit.to_string()),
        ("max_points".to_string(), query.max_points.to_string()),
    ]);
    if let Some((at, id)) = &query.cursor {
        parameters.insert("cursor".to_string(), format!("{at}~{id}"));
    }
    parameters
}

fn config(peers: &[&str]) -> Config {
    let mut cfg = crate::test_support::config("alpha", 1);
    cfg.cluster.peers = peers
        .iter()
        .map(|node| ClusterPeer {
            node_id: node.to_string(),
            name: node.to_string(),
            api_url: "http://127.0.0.1:9".to_string(),
            priority: 1,
        })
        .collect();
    cfg
}

fn database() -> Connection {
    let connection = Connection::open_in_memory().unwrap();
    connection.execute_batch(usage::SCHEMA).unwrap();
    connection
        .execute(
            "UPDATE ai_usage_state SET recording_since=?1 WHERE id=1",
            [query().from],
        )
        .unwrap();
    connection
}

fn started(sequence: u64, at: i64) -> AttemptStarted {
    let mut attribution = UsageContext::new(Purpose::Reply, Scene::QqGroup, Some("group:test"));
    attribution.operation_id = "operation:test".to_string();
    AttemptStarted {
        meter_boot: 0xab,
        sequence,
        started_at: at as u64,
        attribution,
        model: ModelSnapshot::new("provider", "model", Protocol::ChatCompletions, 32000),
        context: ContextSnapshot::from_request(
            Protocol::ChatCompletions,
            &json!({
                "messages":[{"role":"user","content":"hello"}],"max_tokens":1000
            }),
        ),
    }
}

fn record(connection: &Connection, node: &str, started: AttemptStarted, receipt: Value) {
    usage::record_finished(
        connection,
        node,
        &AttemptFinished {
            finished_at: started.started_at + 1,
            started,
            elapsed_ms: 20,
            outcome: Outcome::Success,
            http_status: Some(200),
            reported_model: Some("model".to_string()),
            usage: NormalizedUsage::from_response(Protocol::ChatCompletions, &receipt),
        },
        str::to_string,
    )
    .unwrap();
}

fn full_receipt(tokens: u64) -> Value {
    let total = tokens.saturating_add(2);
    json!({"usage":{"prompt_tokens":tokens,"completion_tokens":2,"total_tokens":total}})
}

#[derive(Default)]
struct MockSources {
    databases: BTreeMap<String, Mutex<Connection>>,
    failures: BTreeMap<String, MissingNode>,
    overrides: BTreeMap<String, Part>,
    calls: Mutex<Vec<(String, UsageQuery)>>,
}

impl MockSources {
    fn with_database(mut self, node: &str, connection: Connection) -> Self {
        self.databases
            .insert(node.to_string(), Mutex::new(connection));
        self
    }
}

impl Sources for MockSources {
    fn fetch<'a>(&'a self, node: &'a str, request: &'a PeerRequest) -> PeerFuture<'a> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push((node.to_string(), request.query.clone()));
            if let Some(failure) = self.failures.get(node) {
                return Err(failure.clone());
            }
            if let Some(part) = self.overrides.get(node) {
                return Ok(part.clone());
            }
            let Some(connection) = self.databases.get(node) else {
                return Ok(empty_part(request, node));
            };
            let connection = connection.lock().unwrap();
            let result = match request.name {
                Kind::Summary => usage::summary(&connection, node, &request.query)
                    .map(Box::new)
                    .map(Part::Summary),
                Kind::Requests => usage::requests(&connection, node, &request.query)
                    .map(Box::new)
                    .map(Part::Requests),
                Kind::Context => usage::context(
                    &connection,
                    node,
                    &request.query,
                    request.query.id.as_deref().unwrap_or_default(),
                )
                .map(Box::new)
                .map(Part::Context),
            };
            result.map_err(|_| missing(node, "error", "fixture query failed"))
        })
    }
}

#[tokio::test]
async fn cluster_deduplicates_sources_and_keeps_remote_data_without_local_history() {
    let cfg = config(&["beta", "alpha", "beta"]);
    let remote = database();
    record(&remote, "beta", started(1, NOW - 100), full_receipt(10));
    record(
        &remote,
        "beta",
        started(2, NOW - 90),
        json!({"usage":{"total_tokens":7}}),
    );
    record(&remote, "beta", started(3, NOW - 80), json!({}));
    let peers = MockSources::default().with_database("beta", remote);
    let local = MockSources::default();
    let response = answer(
        &cfg,
        Kind::Summary,
        &parameters(&query()),
        &peers,
        &local,
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(response["totals"]["attempts"], 3);
    assert_eq!(response["totals"]["total_tokens"], 19);
    assert_eq!(response["totals"]["unallocated_tokens"], 7);
    assert_eq!(response["totals"]["unknown_total_attempts"], 1);
    assert_eq!(response["purposes"][0]["key"], "chat");
    assert_eq!(response["partial"], true);
    assert_eq!(response["missing_nodes"], json!([]));
    assert_eq!(response["included_nodes"], json!(["alpha", "beta"]));
    assert_eq!(local.calls.lock().unwrap().len(), 1);
    assert_eq!(peers.calls.lock().unwrap().len(), 1);
    assert_eq!(response["per_node"][0]["coverage"]["partial"], true);
    assert_eq!(response["per_node"][1]["coverage"]["partial"], false);
}

#[tokio::test]
async fn activity_counts_merge_distinct_node_executions_and_advertise_current_build_hooks() {
    let cfg = config(&["beta", "beta", "alpha"]);
    let local_connection = database();
    let remote_connection = database();
    for sequence in 1..=2 {
        let mut attempt = started(sequence, NOW - 10);
        attempt.attribution.batch_id = Some("shared-logical-batch".into());
        record(
            &local_connection,
            "alpha",
            attempt.clone(),
            full_receipt(10),
        );
        record(&remote_connection, "beta", attempt, full_receipt(10));
    }
    let mut invalid = usage::summary(&remote_connection, "beta", &query()).unwrap();
    invalid.operation_count = invalid.totals.attempts + 1;
    assert!(!valid_summary(&invalid));
    invalid.operation_count = 1;
    invalid.batch_count = invalid.totals.attempts + 1;
    assert!(!valid_summary(&invalid));
    let peers = MockSources::default().with_database("beta", remote_connection);
    let local = MockSources::default().with_database("alpha", local_connection);
    let response = answer(
        &cfg,
        Kind::Summary,
        &parameters(&query()),
        &peers,
        &local,
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(response["totals"]["attempts"], 4);
    assert_eq!(response["operation_count"], 2);
    assert_eq!(response["batch_count"], 2);
    assert_eq!(response["activity_count_basis"], "per_node");
    assert_eq!(
        response["instrumented_purposes"],
        json!(crate::ai_usage::INSTRUMENTED_PURPOSES)
    );
    assert!(response["totals"].get("operation_count").is_none());
    assert!(response["purposes"][0]["totals"]
        .get("batch_count")
        .is_none());
    assert_eq!(local.calls.lock().unwrap().len(), 1);
    assert_eq!(peers.calls.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn shorter_local_retention_keeps_remote_range_and_coverage() {
    let mut cfg = config(&["beta"]);
    cfg.history.enabled = false;
    cfg.history.retention.event_days = 1;
    let local_connection = database();
    local_connection
        .execute(
            "UPDATE ai_usage_state SET prune_at=?1 WHERE id=1",
            [NOW - 1000],
        )
        .unwrap();
    let remote = database();
    record(&remote, "beta", started(1, NOW - 4000), full_receipt(13));
    let peers = MockSources::default().with_database("beta", remote);
    let local = MockSources::default().with_database("alpha", local_connection);
    let response = answer(
        &cfg,
        Kind::Summary,
        &parameters(&query()),
        &peers,
        &local,
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(response["totals"]["total_tokens"], 15);
    assert_eq!(response["partial"], true);
    assert_eq!(peers.calls.lock().unwrap()[0].1.from, query().from);
    assert_eq!(
        response["per_node"][0]["coverage"]["pruned_before"],
        NOW - 1000
    );
}

#[tokio::test]
async fn missing_incompatible_and_wrong_source_peers_are_explicit() {
    let cfg = config(&["beta", "gamma", "delta", "old"]);
    let mut peers = MockSources::default();
    peers.failures.insert(
        "beta".to_string(),
        missing("beta", "timeout", "no response in 3000 ms"),
    );
    let mut wrong_node = empty_summary("someone_else", &query());
    wrong_node.coverage.partial = false;
    peers
        .overrides
        .insert("gamma".to_string(), Part::Summary(Box::new(wrong_node)));
    let mut wrong_grid = empty_summary("delta", &query());
    wrong_grid.buckets[0].at += 1;
    peers
        .overrides
        .insert("delta".to_string(), Part::Summary(Box::new(wrong_grid)));
    let mut old = empty_summary("old", &query());
    old.version = VERSION - 1;
    peers
        .overrides
        .insert("old".to_string(), Part::Summary(Box::new(old)));
    let response = answer(
        &cfg,
        Kind::Summary,
        &parameters(&query()),
        &peers,
        &MockSources::default(),
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(response["partial"], true);
    assert_eq!(response["missing_nodes"].as_array().unwrap().len(), 4);
    assert_eq!(response["missing_nodes"][0]["reason"], "timeout");
    assert_eq!(response["missing_nodes"][3]["reason"], "version");
    assert_eq!(response["included_nodes"], json!(["alpha"]));
    let request = PeerRequest {
        name: Kind::Summary,
        query: query(),
    };
    let mut wrong_query = empty_summary("beta", &request.query);
    wrong_query.query.to -= 1;
    assert!(validate_part(&Part::Summary(Box::new(wrong_query)), "beta", &request).is_err());
    assert_eq!(
        decode(Kind::Summary, "old", json!({"items":[]}))
            .unwrap_err()
            .reason,
        "version"
    );
}

#[tokio::test]
async fn common_keyset_keeps_unconsumed_peer_rows_and_fixed_cutoff() {
    let cfg = config(&["beta", "beta"]);
    let local_connection = database();
    let remote = database();
    for (sequence, ago) in [(1, 10), (2, 30), (3, 50)] {
        record(
            &local_connection,
            "alpha",
            started(sequence, NOW - ago),
            full_receipt(1),
        );
    }
    for (sequence, ago) in [(1, 10), (2, 20), (3, 40)] {
        record(
            &remote,
            "beta",
            started(sequence, NOW - ago),
            full_receipt(1),
        );
    }
    let peers = MockSources::default().with_database("beta", remote);
    let local = MockSources::default().with_database("alpha", local_connection);
    let mut parameters = parameters(&query());
    let mut ids = Vec::new();
    for page in 0..3 {
        let response = answer(
            &cfg,
            Kind::Requests,
            &parameters,
            &peers,
            &local,
            NOW + page,
        )
        .await
        .unwrap();
        assert_eq!(response["query"]["to"], NOW);
        ids.extend(
            response["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["attempt_id"].as_str().unwrap().to_string()),
        );
        if page < 2 {
            let cursor: (i64, String) =
                serde_json::from_value(response["next_cursor"].clone()).unwrap();
            parameters.insert("cursor".to_string(), format!("{}~{}", cursor.0, cursor.1));
        } else {
            assert_eq!(response["more"], false);
            assert!(response["next_cursor"].is_null());
        }
    }
    assert_eq!(
        ids,
        [
            "beta:ab:1",
            "alpha:ab:1",
            "beta:ab:2",
            "alpha:ab:2",
            "beta:ab:3",
            "alpha:ab:3"
        ]
    );
    assert_eq!(peers.calls.lock().unwrap().len(), 3);
    parameters.remove("to");
    assert!(
        answer(&cfg, Kind::Requests, &parameters, &peers, &local, NOW)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn missing_source_blocks_cursor_without_hiding_available_rows() {
    let cfg = config(&["beta"]);
    let local_connection = database();
    for sequence in 1..=3 {
        record(
            &local_connection,
            "alpha",
            started(sequence, NOW - sequence as i64),
            full_receipt(1),
        );
    }
    let local = MockSources::default().with_database("alpha", local_connection);
    let mut peers = MockSources::default();
    peers.failures.insert(
        "beta".to_string(),
        missing("beta", "unreachable", "connection failed"),
    );
    let response = answer(
        &cfg,
        Kind::Requests,
        &parameters(&query()),
        &peers,
        &local,
        NOW,
    )
    .await
    .unwrap();
    assert_eq!(response["items"].as_array().unwrap().len(), 2);
    assert_eq!(response["more"], true);
    assert_eq!(response["pagination_blocked"], true);
    assert!(response["next_cursor"].is_null());
    assert_eq!(response["partial"], true);
}

#[tokio::test]
async fn context_uses_authoritative_node_and_whole_operation_despite_view_filters() {
    let cfg = config(&["beta"]);
    let remote = database();
    let mut first = started(1, NOW - 100);
    first.attribution.scene = Scene::BiliRoom;
    first.attribution.memory_domain_ref = Some("qq:linked".to_string());
    record(&remote, "beta", first, full_receipt(8000));
    let mut next = started(2, NOW - 90);
    next.attribution.purpose = Purpose::Vision;
    next.attribution.scene = Scene::Background;
    next.model.model_id = "fallback".to_string();
    record(&remote, "beta", next, full_receipt(12000));
    let mut unrelated = started(3, NOW - 80);
    unrelated.attribution.operation_id = "another-operation".to_string();
    record(&remote, "beta", unrelated, full_receipt(15000));
    let peers = MockSources::default().with_database("beta", remote);
    let local = MockSources::default();
    let mut parameters = parameters(&query());
    for (key, value) in [
        ("id", "beta:ab:1"),
        ("scope", "beta"),
        ("purpose", "memory"),
        ("scene", "qq_group"),
        ("provider_id", "obsolete"),
        ("model_id", "obsolete"),
        ("scope_ref", "other"),
        ("memory_domain_ref", "other"),
        ("batch_id", "other"),
    ] {
        parameters.insert(key.to_string(), value.to_string());
    }
    let response = answer(&cfg, Kind::Context, &parameters, &peers, &local, NOW)
        .await
        .unwrap();
    assert_eq!(response["node"], "beta");
    assert_eq!(response["request"]["attempt_id"], "beta:ab:1");
    assert_eq!(response["operation"].as_array().unwrap().len(), 2);
    assert_eq!(
        response["operation"][1]["started"]["model"]["model_id"],
        "fallback"
    );
    assert_eq!(
        response["request"]["started"]["attribution"]["scene"],
        "bili_room"
    );
    assert_eq!(
        response["request"]["started"]["attribution"]["memory_domain_ref"],
        "qq:linked"
    );
    assert!(response["query"]["scene"].is_null());
    assert!(local.calls.lock().unwrap().is_empty());
    assert_eq!(peers.calls.lock().unwrap().len(), 1);
    parameters.insert("scope".to_string(), "alpha".to_string());
    assert!(
        answer(&cfg, Kind::Context, &parameters, &peers, &local, NOW)
            .await
            .is_err()
    );
    parameters.insert("scope".to_string(), "cluster".to_string());
    parameters.insert("id".to_string(), "unknown:ab:1".to_string());
    assert!(
        answer(&cfg, Kind::Context, &parameters, &peers, &local, NOW)
            .await
            .is_err()
    );
}

#[test]
fn same_second_context_uses_numeric_sequence_without_changing_request_page_order() {
    let connection = database();
    for (sequence, tokens) in [(2, 8000), (10, 12000), (11, 15000)] {
        record(
            &connection,
            "alpha",
            started(sequence, NOW - 10),
            full_receipt(tokens),
        );
    }
    let mut selected = query();
    selected.id = Some("alpha:ab:11".into());
    let mut context = usage::context(&connection, "alpha", &selected, "alpha:ab:11").unwrap();
    assert!(valid_context(&context));
    assert_eq!(
        context
            .operation
            .iter()
            .map(|row| row.started.sequence)
            .collect::<Vec<_>>(),
        [2, 10, 11]
    );
    context.operation.swap(0, 2);
    assert!(!valid_context(&context));
    let page = usage::requests(&connection, "alpha", &query()).unwrap();
    assert!(valid_requests(&page));
    assert_eq!(
        page.items
            .iter()
            .map(|row| row.started.sequence)
            .collect::<Vec<_>>(),
        [2, 11]
    );
}

#[test]
fn merged_group_overflow_preserves_kpis_and_checked_totals() {
    let request = PeerRequest {
        name: Kind::Summary,
        query: query(),
    };
    let mut parts = Vec::new();
    for node in ["alpha", "beta"] {
        let connection = database();
        for sequence in 1..=80 {
            let mut started = started(sequence, NOW - 100);
            started.model.model_id = format!("{node}-model-{sequence}");
            record(&connection, node, started, full_receipt(1));
        }
        let part = Part::Summary(Box::new(
            usage::summary(&connection, node, &request.query).unwrap(),
        ));
        validate_part(&part, node, &request).unwrap();
        parts.push(part);
    }
    let response = merge(&request, "cluster", parts, Vec::new());
    assert_eq!(response["totals"]["attempts"], 160);
    assert_eq!(response["totals"]["total_tokens"], 480);
    assert_eq!(response["models"].as_array().unwrap().len(), 65);
    assert_eq!(response["groups_truncated"], true);
    let group_tokens: u64 = response["models"]
        .as_array()
        .unwrap()
        .iter()
        .map(|group| group["totals"]["total_tokens"].as_u64().unwrap())
        .sum();
    assert_eq!(group_tokens, 480);
    assert_eq!(
        response["models"].as_array().unwrap().last().unwrap()["key"],
        "other_models"
    );
    let mut total = UsageTotals {
        total_tokens: u64::MAX,
        ..UsageTotals::default()
    };
    total.add(&UsageTotals {
        total_tokens: 1,
        ..UsageTotals::default()
    });
    assert_eq!(total.total_tokens, u64::MAX);
    assert!(total.overflow);
}

#[test]
fn peer_rows_cannot_change_source_order_or_query_membership() {
    let connection = database();
    record(&connection, "beta", started(1, NOW - 100), full_receipt(10));
    record(&connection, "beta", started(2, NOW - 90), full_receipt(10));
    let request = PeerRequest {
        name: Kind::Requests,
        query: query(),
    };
    let part = usage::requests(&connection, "beta", &request.query).unwrap();
    validate_part(&Part::Requests(Box::new(part.clone())), "beta", &request).unwrap();
    let mut wrong = part.clone();
    wrong.items[0].attempt_id = "alpha:ab:1".to_string();
    assert!(validate_part(&Part::Requests(Box::new(wrong)), "beta", &request).is_err());
    let mut wrong = part.clone();
    wrong.items.reverse();
    assert!(validate_part(&Part::Requests(Box::new(wrong)), "beta", &request).is_err());
    let mut wrong = part;
    wrong.items[0].started.started_at = NOW as u64;
    assert!(validate_part(&Part::Requests(Box::new(wrong)), "beta", &request).is_err());
    assert_eq!(source_id("edge:west:ab:1"), Some("edge:west"));
    assert_eq!(source_id("beta:ab:01"), None);
    assert_eq!(source_id("beta:ffffffffffffffff:1"), None);
}

#[tokio::test]
async fn usage_etag_changes_with_coverage_and_filters() {
    let request = PeerRequest {
        name: Kind::Summary,
        query: query(),
    };
    let original = merge(
        &request,
        "cluster",
        vec![empty_part(&request, "alpha")],
        Vec::new(),
    );
    let response = conditional_ok(original.clone(), &HeaderMap::new(), "usage:all");
    let tag = response.headers()[header::ETAG]
        .to_str()
        .unwrap()
        .to_string();
    let mut headers = HeaderMap::new();
    headers.insert(header::IF_NONE_MATCH, HeaderValue::from_str(&tag).unwrap());
    assert_eq!(
        conditional_ok(original.clone(), &headers, "usage:all").status(),
        StatusCode::NOT_MODIFIED
    );
    assert_eq!(
        conditional_ok(original.clone(), &headers, "usage:learning").status(),
        StatusCode::OK
    );
    let mut changed = original;
    changed["per_node"][0]["coverage"]["loss_count"] = json!(1);
    assert_eq!(
        conditional_ok(changed, &headers, "usage:all").status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn query_rejection_precedes_any_source_read() {
    let cfg = config(&["beta"]);
    let sources = MockSources::default();
    for (key, value) in [
        ("from", "-1"),
        ("limit", "101"),
        ("max_points", "2001"),
        ("scene", "unknown"),
        ("purpose", "unknown"),
        ("scope", "unknown"),
    ] {
        let mut parameters = parameters(&query());
        parameters.insert(key.to_string(), value.to_string());
        assert!(
            answer(&cfg, Kind::Summary, &parameters, &sources, &sources, NOW)
                .await
                .is_err()
        );
    }
    assert!(sources.calls.lock().unwrap().is_empty());
    let mut invalid = query();
    invalid.to = NOW + 61;
    assert!(validate_query(Kind::Summary, &invalid, NOW).is_err());
    assert!(serde_json::from_value::<UsageQuery>(json!({"from":1,"to":2,"unknown":true})).is_err());
    assert_eq!(
        peer("ai_usage", json!({"from":0,"to":0})).await.status(),
        StatusCode::BAD_REQUEST
    );
}
