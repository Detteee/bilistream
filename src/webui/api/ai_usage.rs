use super::history::{
    admitted_query, classify, conditional_ok, fail, local_node, missing, resolve_scope, Scope,
    COORDINATORS,
};
use crate::ai_usage::{Purpose, Scene};
use crate::cluster::peer_call::routes;
use crate::config::Config;
use crate::history::ai_usage::{
    self as usage, ActivityCountBasis, UsageBucket, UsageContextDetail, UsageCoverage, UsageGroup,
    UsageQuery, UsageRequest, UsageRequests, UsageSummary, UsageTotals, VERSION,
};
use crate::history::MissingNode;
use axum::{
    extract::Query as Params,
    http::{HeaderMap, StatusCode},
    response::Response,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

const PEER_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_NAMED_GROUPS: usize = 64;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Kind {
    #[serde(rename = "ai_usage")]
    Summary,
    #[serde(rename = "ai_usage_requests")]
    Requests,
    #[serde(rename = "ai_usage_context")]
    Context,
}

impl Kind {
    fn parse(name: &str) -> Option<Self> {
        match name {
            "ai_usage" => Some(Self::Summary),
            "ai_usage_requests" => Some(Self::Requests),
            "ai_usage_context" => Some(Self::Context),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PeerRequest {
    name: Kind,
    query: UsageQuery,
}

#[derive(Clone, Debug, Serialize)]
#[serde(untagged)]
enum Part {
    Summary(Box<UsageSummary>),
    Requests(Box<UsageRequests>),
    Context(Box<UsageContextDetail>),
}

impl Part {
    fn metadata(&self) -> (u32, &str, &UsageQuery, &UsageCoverage) {
        match self {
            Self::Summary(part) => (part.version, &part.node, &part.query, &part.coverage),
            Self::Requests(part) => (part.version, &part.node, &part.query, &part.coverage),
            Self::Context(part) => (part.version, &part.node, &part.query, &part.coverage),
        }
    }

    fn coverage_mut(&mut self) -> &mut UsageCoverage {
        match self {
            Self::Summary(part) => &mut part.coverage,
            Self::Requests(part) => &mut part.coverage,
            Self::Context(part) => &mut part.coverage,
        }
    }
}

type PeerFuture<'a> = Pin<Box<dyn Future<Output = Result<Part, MissingNode>> + Send + 'a>>;

trait Sources: Sync {
    fn fetch<'a>(&'a self, node: &'a str, request: &'a PeerRequest) -> PeerFuture<'a>;
}

struct LivePeers<'a>(&'a Config);

impl Sources for LivePeers<'_> {
    fn fetch<'a>(&'a self, node: &'a str, request: &'a PeerRequest) -> PeerFuture<'a> {
        Box::pin(async move {
            let call = crate::cluster::peer_call::call::<PeerRequest, Value>(
                self.0,
                node,
                routes::HISTORY,
                Some(request),
                PEER_TIMEOUT,
            );
            match tokio::time::timeout(PEER_TIMEOUT, call).await {
                Err(_) => Err(missing(node, "timeout", "no response in 3000 ms")),
                Ok(Err(error)) => Err(classify(node, &error)),
                Ok(Ok(envelope)) if envelope.success => envelope
                    .data
                    .ok_or_else(|| missing(node, "error", "empty usage response"))
                    .and_then(|data| decode(request.name, node, data)),
                Ok(Ok(_)) => Err(missing(node, "error", "peer refused the usage query")),
            }
        })
    }
}

struct LocalDb;

impl Sources for LocalDb {
    fn fetch<'a>(&'a self, node: &'a str, request: &'a PeerRequest) -> PeerFuture<'a> {
        Box::pin(async move {
            run_local(request.clone(), node.to_string())
                .await
                .map_err(|_| missing(node, "error", "local usage query unavailable"))
        })
    }
}

fn empty_summary(node: &str, query: &UsageQuery) -> UsageSummary {
    let step = query.step();
    let start = query.grid_start();
    let count = (query.to - start + step - 1) / step;
    UsageSummary {
        version: VERSION,
        node: node.to_string(),
        query: query.clone(),
        step,
        totals: UsageTotals::default(),
        operation_count: 0,
        batch_count: 0,
        activity_count_basis: ActivityCountBasis::PerNode,
        buckets: (0..count)
            .map(|index| UsageBucket {
                at: start + index * step,
                totals: UsageTotals::default(),
            })
            .collect(),
        purposes: Vec::new(),
        models: Vec::new(),
        scenes: Vec::new(),
        groups_truncated: false,
        coverage: UsageCoverage {
            partial: true,
            ..UsageCoverage::default()
        },
    }
}

fn empty_part(request: &PeerRequest, node: &str) -> Part {
    let coverage = UsageCoverage {
        partial: true,
        ..UsageCoverage::default()
    };
    match request.name {
        Kind::Summary => Part::Summary(Box::new(empty_summary(node, &request.query))),
        Kind::Requests => Part::Requests(Box::new(UsageRequests {
            version: VERSION,
            node: node.to_string(),
            query: request.query.clone(),
            items: Vec::new(),
            next_cursor: None,
            more: false,
            coverage,
        })),
        Kind::Context => Part::Context(Box::new(UsageContextDetail {
            version: VERSION,
            node: node.to_string(),
            query: request.query.clone(),
            request: None,
            operation: Vec::new(),
            more: false,
            coverage,
        })),
    }
}

async fn run_local(request: PeerRequest, node: String) -> Result<Part, String> {
    let recording_unavailable = crate::history::shared().is_none_or(|shared| {
        !shared.enabled
            || shared
                .status
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .state
                != "running"
    });
    crate::history::read::query(move |connection| {
        let Some(connection) = connection else {
            return Ok(empty_part(&request, &node));
        };
        let mut part = match request.name {
            Kind::Summary => {
                Part::Summary(Box::new(usage::summary(connection, &node, &request.query)?))
            }
            Kind::Requests => Part::Requests(Box::new(usage::requests(
                connection,
                &node,
                &request.query,
            )?)),
            Kind::Context => Part::Context(Box::new(usage::context(
                connection,
                &node,
                &request.query,
                request.query.id.as_deref().unwrap_or_default(),
            )?)),
        };
        part.coverage_mut().partial |= recording_unavailable;
        Ok(part)
    })
    .await
}

fn decode(kind: Kind, node: &str, data: Value) -> Result<Part, MissingNode> {
    if data.get("version").and_then(Value::as_u64) != Some(u64::from(VERSION)) {
        return Err(missing(
            node,
            "version",
            "unsupported usage response version",
        ));
    }
    let decoded = match kind {
        Kind::Summary => serde_json::from_value(data).map(Part::Summary),
        Kind::Requests => serde_json::from_value(data).map(Part::Requests),
        Kind::Context => serde_json::from_value(data).map(Part::Context),
    };
    decoded.map_err(|_| missing(node, "error", "invalid usage response"))
}

fn valid_totals(totals: &UsageTotals) -> bool {
    if totals.overflow {
        return true;
    }
    let subsets = [
        totals.known_total_attempts,
        totals.unknown_total_attempts,
        totals.complete_split_attempts,
        totals.input_known_attempts,
        totals.output_known_attempts,
        totals.cache_known_attempts,
        totals.cache_write_known_attempts,
        totals.reasoning_known_attempts,
        totals.failed_attempts,
        totals.pending_attempts,
    ];
    subsets.iter().all(|count| *count <= totals.attempts)
        && totals
            .known_total_attempts
            .checked_add(totals.unknown_total_attempts)
            == Some(totals.attempts)
        && totals
            .failed_attempts
            .saturating_add(totals.pending_attempts)
            <= totals.attempts
        && totals
            .allocated_input_tokens
            .checked_add(totals.allocated_output_tokens)
            .and_then(|known| known.checked_add(totals.unallocated_tokens))
            == Some(totals.total_tokens)
        && totals.allocated_input_tokens <= totals.input_tokens
        && totals.allocated_output_tokens <= totals.output_tokens
        && totals.cache_read_matched_tokens <= totals.cache_input_tokens
}

fn valid_groups(groups: &[UsageGroup], total: &UsageTotals, dimension: &str) -> bool {
    if groups.len() > MAX_NAMED_GROUPS + 1 {
        return false;
    }
    let mut keys = BTreeSet::new();
    let mut sum = UsageTotals::default();
    for group in groups {
        if !keys.insert(&group.key) || !valid_totals(&group.totals) {
            return false;
        }
        let valid_key = match dimension {
            "purpose" => {
                group.provider_id.is_none()
                    && group.model_id.is_none()
                    && matches!(
                        group.key.as_str(),
                        "chat"
                            | "danmaku"
                            | "judge"
                            | "memory"
                            | "learning"
                            | "vision"
                            | "caption"
                            | "probe"
                            | "other"
                    )
            }
            "scene" => {
                group.provider_id.is_none()
                    && group.model_id.is_none()
                    && matches!(
                        group.key.as_str(),
                        "qq_group"
                            | "qq_direct"
                            | "bili_room"
                            | "cross_channel"
                            | "background"
                            | "admin"
                    )
            }
            _ => match (&group.provider_id, &group.model_id) {
                (Some(provider), Some(model)) => {
                    safe_text(provider, 768)
                        && safe_text(model, 768)
                        && serde_json::to_string(&[provider, model])
                            .is_ok_and(|key| key == group.key)
                }
                (None, None) => group.key == "other_models",
                _ => false,
            },
        };
        if !valid_key {
            return false;
        }
        sum.add(&group.totals);
    }
    &sum == total
}

fn valid_summary(part: &UsageSummary) -> bool {
    let query = &part.query;
    let step = query.step();
    let start = query.grid_start();
    let count = (query.to - start + step - 1) / step;
    if part.step != step
        || part.buckets.len() != count as usize
        || !valid_totals(&part.totals)
        || part.operation_count > part.totals.attempts
        || part.batch_count > part.totals.attempts
    {
        return false;
    }
    let mut sum = UsageTotals::default();
    for (index, bucket) in part.buckets.iter().enumerate() {
        if bucket.at != start + index as i64 * step || !valid_totals(&bucket.totals) {
            return false;
        }
        sum.add(&bucket.totals);
    }
    sum == part.totals
        && valid_groups(&part.purposes, &part.totals, "purpose")
        && valid_groups(&part.models, &part.totals, "model")
        && valid_groups(&part.scenes, &part.totals, "scene")
}

fn safe_text(text: &str, limit: usize) -> bool {
    text.len() <= limit && !text.chars().any(char::is_control)
}

fn source_id(id: &str) -> Option<&str> {
    let (prefix, sequence) = id.rsplit_once(':')?;
    let (node, boot) = prefix.rsplit_once(':')?;
    let boot = u64::from_str_radix(boot, 16).ok()?;
    let sequence = sequence.parse::<u64>().ok()?;
    (boot <= i64::MAX as u64
        && sequence <= i64::MAX as u64
        && !node.is_empty()
        && id == format!("{node}:{boot:x}:{sequence}"))
    .then_some(node)
}

fn display_group(purpose: Purpose, scene: Scene) -> &'static str {
    match purpose {
        Purpose::Reply if scene == Scene::BiliRoom => "danmaku",
        Purpose::Reply => "chat",
        Purpose::Judge => "judge",
        Purpose::Memory => "memory",
        Purpose::Learning => "learning",
        Purpose::Vision => "vision",
        Purpose::ImagePlan => "image_plan",
        Purpose::ImageGeneration => "image_generation",
        Purpose::Caption => "caption",
        Purpose::Probe => "probe",
        Purpose::Other => "other",
    }
}

fn key(row: &UsageRequest) -> (u64, &str) {
    (row.started.started_at, &row.attempt_id)
}

fn cursor_for(row: &UsageRequest) -> (i64, String) {
    (row.started.started_at as i64, row.attempt_id.clone())
}

fn operation_key(row: &UsageRequest) -> (u64, u64, &str) {
    (
        row.started.started_at,
        row.started.sequence,
        &row.attempt_id,
    )
}

fn valid_row(row: &UsageRequest, node: &str, query: &UsageQuery) -> bool {
    let started = &row.started;
    let context = &started.attribution;
    let model = &started.model;
    let optional_match = |filter: &Option<String>, actual: Option<&str>| {
        filter
            .as_deref()
            .is_none_or(|filter| Some(filter) == actual)
    };
    row.node == node
        && row.attempt_id == format!("{node}:{:x}:{}", started.meter_boot, started.sequence)
        && source_id(&row.attempt_id) == Some(node)
        && started.started_at >= query.from as u64
        && started.started_at < query.to as u64
        && query
            .purpose
            .is_none_or(|purpose| context.purpose == purpose)
        && query.scene.is_none_or(|scene| context.scene == scene)
        && optional_match(
            &query.display_group,
            Some(display_group(context.purpose, context.scene)),
        )
        && optional_match(&query.scope_ref, context.scope_ref.as_deref())
        && optional_match(
            &query.memory_domain_ref,
            context.memory_domain_ref.as_deref(),
        )
        && optional_match(&query.provider_id, Some(&model.provider_id))
        && optional_match(&query.model_id, Some(&model.model_id))
        && optional_match(&query.operation_id, Some(&context.operation_id))
        && optional_match(&query.batch_id, context.batch_id.as_deref())
        && row.finished_at.is_some() == row.outcome.is_some()
        && safe_text(&model.provider_id, 768)
        && safe_text(&model.model_id, 768)
        && safe_text(&context.operation_id, 768)
        && valid_usage(&row.usage)
        && started.context.sources.len() <= 16
        && started.context.omissions.len() <= 16
        && serde_json::to_vec(&started.context).is_ok_and(|bytes| bytes.len() <= 8192)
}

fn valid_usage(usage: &crate::ai_usage::NormalizedUsage) -> bool {
    let fields = [
        usage.input_tokens,
        usage.output_tokens,
        usage.total_tokens,
        usage.cache_read_tokens,
        usage.cache_write_tokens,
        usage.reasoning_tokens,
    ];
    fields
        .into_iter()
        .flatten()
        .all(|count| count <= i64::MAX as u64)
        && usage.total_tokens.is_none_or(|total| {
            let known = usage
                .input_tokens
                .unwrap_or(0)
                .checked_add(usage.output_tokens.unwrap_or(0));
            known.is_some_and(|known| known <= total)
                && (usage.input_tokens.is_none()
                    || usage.output_tokens.is_none()
                    || known == Some(total))
        })
        && usage.input_tokens.is_none_or(|input| {
            usage
                .cache_read_tokens
                .unwrap_or(0)
                .checked_add(usage.cache_write_tokens.unwrap_or(0))
                .is_some_and(|cached| cached <= input)
        })
        && usage
            .output_tokens
            .zip(usage.reasoning_tokens)
            .is_none_or(|(output, reasoning)| reasoning <= output)
}

fn page_limit(query: &UsageQuery) -> usize {
    if query.limit == 0 {
        25
    } else {
        query.limit
    }
}

fn valid_requests(part: &UsageRequests) -> bool {
    part.items.len() <= page_limit(&part.query)
        && part.items.iter().all(|row| {
            valid_row(row, &part.node, &part.query)
                && part
                    .query
                    .cursor
                    .as_ref()
                    .is_none_or(|(at, id)| key(row) < (*at as u64, id.as_str()))
        })
        && part
            .items
            .windows(2)
            .all(|pair| key(&pair[0]) > key(&pair[1]))
        && if part.more {
            part.items.len() == page_limit(&part.query)
                && part.next_cursor == part.items.last().map(cursor_for)
        } else {
            part.next_cursor.is_none()
        }
}

fn valid_context(part: &UsageContextDetail) -> bool {
    match &part.request {
        None => part.operation.is_empty() && !part.more,
        Some(selected) => {
            valid_row(selected, &part.node, &part.query)
                && part.query.id.as_deref() == Some(selected.attempt_id.as_str())
                && part.operation.len() <= 100
                && !part.operation.is_empty()
                && (!part.more || part.operation.len() == 100)
                && (part.more || part.operation.iter().any(|row| row == selected))
                && part.operation.iter().all(|row| {
                    valid_row(row, &part.node, &part.query)
                        && row.started.attribution.operation_id
                            == selected.started.attribution.operation_id
                })
                && part
                    .operation
                    .windows(2)
                    .all(|pair| operation_key(&pair[0]) < operation_key(&pair[1]))
        }
    }
}

fn validate_part(part: &Part, node: &str, request: &PeerRequest) -> Result<(), MissingNode> {
    let (version, source, query, _) = part.metadata();
    if version != VERSION {
        return Err(missing(
            node,
            "version",
            "unsupported usage response version",
        ));
    }
    let valid = source == node
        && query == &request.query
        && match (request.name, part) {
            (Kind::Summary, Part::Summary(part)) => valid_summary(part),
            (Kind::Requests, Part::Requests(part)) => valid_requests(part),
            (Kind::Context, Part::Context(part)) => valid_context(part),
            _ => false,
        };
    if valid {
        Ok(())
    } else {
        Err(missing(
            node,
            "error",
            "incompatible usage source, query or rows",
        ))
    }
}

async fn gather(
    cfg: &Config,
    scope: &Scope,
    request: &PeerRequest,
    peers: &dyn Sources,
    local: &dyn Sources,
) -> (Vec<Part>, Vec<MissingNode>) {
    let own_node = local_node(cfg);
    let targets: BTreeSet<String> = match scope {
        Scope::Local => [own_node.clone()].into_iter().collect(),
        Scope::Node(node) => [node.clone()].into_iter().collect(),
        Scope::Cluster => cfg
            .cluster
            .peers
            .iter()
            .map(|peer| peer.node_id.clone())
            .chain([own_node.clone()])
            .collect(),
    };
    let replies = futures_util::future::join_all(targets.iter().map(|node| {
        if node == &own_node {
            local.fetch(node, request)
        } else {
            peers.fetch(node, request)
        }
    }))
    .await;
    let mut parts = Vec::new();
    let mut missing_nodes = Vec::new();
    for (node, reply) in targets.iter().zip(replies) {
        match reply.and_then(|part| validate_part(&part, node, request).map(|()| part)) {
            Ok(part) => parts.push(part),
            Err(mut unavailable) => {
                unavailable.node_id = node.clone();
                missing_nodes.push(unavailable);
            }
        }
    }
    (parts, missing_nodes)
}

fn merge_groups(groups: impl Iterator<Item = UsageGroup>) -> (Vec<UsageGroup>, bool) {
    let mut merged: BTreeMap<String, UsageGroup> = BTreeMap::new();
    for group in groups {
        match merged.entry(group.key.clone()) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(group);
            }
            std::collections::btree_map::Entry::Occupied(mut entry) => {
                entry.get_mut().totals.add(&group.totals);
            }
        }
    }
    let mut other = merged.remove("other_models");
    let mut merged: Vec<_> = merged.into_values().collect();
    merged.sort_by(|left, right| {
        right
            .totals
            .total_tokens
            .cmp(&left.totals.total_tokens)
            .then_with(|| left.key.cmp(&right.key))
    });
    let truncated = merged.len() > MAX_NAMED_GROUPS || other.is_some();
    if merged.len() > MAX_NAMED_GROUPS {
        let overflow = other.get_or_insert_with(|| UsageGroup {
            key: "other_models".to_string(),
            provider_id: None,
            model_id: None,
            totals: UsageTotals::default(),
        });
        for group in merged.drain(MAX_NAMED_GROUPS..) {
            overflow.totals.add(&group.totals);
        }
    }
    merged.extend(other);
    (merged, truncated)
}

fn merge(
    request: &PeerRequest,
    node: &str,
    parts: Vec<Part>,
    missing_nodes: Vec<MissingNode>,
) -> Value {
    let per_node: Vec<_> = parts
        .iter()
        .map(|part| {
            let (_, node, _, coverage) = part.metadata();
            json!({"node":node,"coverage":coverage})
        })
        .collect();
    let included_nodes: Vec<_> = parts
        .iter()
        .map(|part| part.metadata().1.to_string())
        .collect();
    let partial = !missing_nodes.is_empty() || parts.iter().any(|part| part.metadata().3.partial);
    let single_coverage =
        (parts.len() == 1 && missing_nodes.is_empty()).then(|| parts[0].metadata().3.clone());
    let mut output = match request.name {
        Kind::Summary => {
            let mut merged = empty_summary(node, &request.query);
            let mut purposes = Vec::new();
            let mut models = Vec::new();
            let mut scenes = Vec::new();
            for part in parts {
                if let Part::Summary(part) = part {
                    merged.totals.add(&part.totals);
                    merged.operation_count =
                        merged.operation_count.saturating_add(part.operation_count);
                    merged.batch_count = merged.batch_count.saturating_add(part.batch_count);
                    for (target, source) in merged.buckets.iter_mut().zip(part.buckets) {
                        target.totals.add(&source.totals);
                    }
                    purposes.extend(part.purposes);
                    models.extend(part.models);
                    scenes.extend(part.scenes);
                    merged.groups_truncated |= part.groups_truncated;
                }
            }
            merged.purposes = merge_groups(purposes.into_iter()).0;
            let (models, truncated) = merge_groups(models.into_iter());
            merged.models = models;
            merged.scenes = merge_groups(scenes.into_iter()).0;
            merged.groups_truncated |= truncated;
            merged.coverage.partial = partial || merged.totals.overflow;
            serde_json::to_value(merged).unwrap_or(Value::Null)
        }
        Kind::Requests => {
            let mut items = Vec::new();
            let mut more = false;
            for part in parts {
                if let Part::Requests(part) = part {
                    more |= part.more;
                    items.extend(part.items);
                }
            }
            items.sort_by(|left, right| key(right).cmp(&key(left)));
            more |= items.len() > page_limit(&request.query);
            items.truncate(page_limit(&request.query));
            let pagination_blocked = !missing_nodes.is_empty();
            let next_cursor = if more && !pagination_blocked {
                items.last().map(cursor_for)
            } else {
                None
            };
            json!({
                "version":VERSION,"node":node,"query":request.query,
                "items":items,"more":more,"next_cursor":next_cursor,
                "pagination_blocked":pagination_blocked
            })
        }
        Kind::Context => serde_json::to_value(
            parts
                .into_iter()
                .next()
                .unwrap_or_else(|| empty_part(request, node)),
        )
        .unwrap_or(Value::Null),
    };
    if let Some(object) = output.as_object_mut() {
        if matches!(request.name, Kind::Summary) {
            object.insert(
                "instrumented_purposes".to_string(),
                json!(crate::ai_usage::INSTRUMENTED_PURPOSES),
            );
        }
        let overflow = object
            .get("totals")
            .and_then(|totals| totals.get("overflow"))
            == Some(&Value::Bool(true));
        let coverage = single_coverage.map_or_else(
            || json!({"partial":partial || overflow}),
            |mut coverage| {
                coverage.partial |= overflow;
                json!(coverage)
            },
        );
        object.insert("coverage".to_string(), coverage);
        object.insert("per_node".to_string(), json!(per_node));
        object.insert("included_nodes".to_string(), json!(included_nodes));
        object.insert("missing_nodes".to_string(), json!(missing_nodes));
        object.insert("partial".to_string(), json!(partial || overflow));
    }
    output
}

fn context_query(query: &mut UsageQuery) {
    query.purpose = None;
    query.display_group = None;
    query.scene = None;
    query.scope_ref = None;
    query.memory_domain_ref = None;
    query.provider_id = None;
    query.model_id = None;
    query.operation_id = None;
    query.batch_id = None;
    query.cursor = None;
}

fn context_scope(
    cfg: &Config,
    parameters: &HashMap<String, String>,
    query: &UsageQuery,
) -> Result<Scope, String> {
    let id = query.id.as_deref().ok_or("上下文查询需要请求 id")?;
    let source = source_id(id).ok_or("请求 id 无效")?;
    let authoritative = if source == local_node(cfg) {
        Scope::Local
    } else if cfg.cluster.enabled && cfg.cluster.peers.iter().any(|peer| peer.node_id == source) {
        Scope::Node(source.to_string())
    } else {
        return Err("未知请求来源节点".to_string());
    };
    for key in ["scope", "node"] {
        if let Some(requested) = parameters.get(key).filter(|value| !value.is_empty()) {
            let requested = resolve_scope(cfg, Some(requested)).map_err(|error| error.0)?;
            if requested != Scope::Cluster && requested != authoritative {
                return Err("请求 id 与来源节点不一致".to_string());
            }
        }
    }
    Ok(authoritative)
}

fn validate_query(kind: Kind, query: &UsageQuery, now: i64) -> Result<(), String> {
    query.validate().map_err(|error| error.0)?;
    if query.to > now.saturating_add(60) {
        return Err("用量结束时间超出允许范围".to_string());
    }
    match kind {
        Kind::Context if query.id.as_deref().and_then(source_id).is_none() => {
            Err("上下文查询需要有效请求 id".to_string())
        }
        Kind::Summary if query.cursor.is_some() || query.id.is_some() => {
            Err("用量汇总不接受请求 id 或分页游标".to_string())
        }
        Kind::Requests if query.id.is_some() => Err("请求列表不接受请求 id".to_string()),
        _ => Ok(()),
    }
}

async fn answer(
    cfg: &Config,
    kind: Kind,
    parameters: &HashMap<String, String>,
    peers: &dyn Sources,
    local: &dyn Sources,
    now: i64,
) -> Result<Value, String> {
    let mut query = usage::parse(parameters, now).map_err(|error| error.0)?;
    validate_query(kind, &query, now)?;
    if query.cursor.is_some() && !parameters.contains_key("to") {
        return Err("分页查询须保持首个请求的结束时间".to_string());
    }
    let scope = if matches!(kind, Kind::Context) {
        let scope = context_scope(cfg, parameters, &query)?;
        context_query(&mut query);
        scope
    } else {
        resolve_scope(cfg, parameters.get("scope").map(String::as_str)).map_err(|error| error.0)?
    };
    let request = PeerRequest { name: kind, query };
    let (parts, missing_nodes) = gather(cfg, &scope, &request, peers, local).await;
    let node = match scope {
        Scope::Local => local_node(cfg),
        Scope::Node(node) => node,
        Scope::Cluster => "cluster".to_string(),
    };
    Ok(merge(&request, &node, parts, missing_nodes))
}

async fn handle(kind: Kind, parameters: HashMap<String, String>, headers: HeaderMap) -> Response {
    admitted_query(&COORDINATORS, async move {
        let cfg = match crate::config::load_config().await {
            Ok(cfg) => cfg,
            Err(_) => return fail(StatusCode::INTERNAL_SERVER_ERROR, "读取配置失败"),
        };
        match answer(
            &cfg,
            kind,
            &parameters,
            &LivePeers(&cfg),
            &LocalDb,
            crate::storage::now() as i64,
        )
        .await
        {
            Ok(data) => {
                let sorted: BTreeMap<_, _> = parameters.iter().collect();
                conditional_ok(data, &headers, &format!("ai-usage:{kind:?}:{sorted:?}"))
            }
            Err(message) => fail(StatusCode::BAD_REQUEST, &message),
        }
    })
    .await
}

pub async fn summary(
    Params(parameters): Params<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    handle(Kind::Summary, parameters, headers).await
}

pub async fn requests(
    Params(parameters): Params<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    handle(Kind::Requests, parameters, headers).await
}

pub async fn context(
    Params(parameters): Params<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    handle(Kind::Context, parameters, headers).await
}

pub async fn peer(name: &str, raw_query: Value) -> Response {
    let Some(kind) = Kind::parse(name) else {
        return fail(StatusCode::BAD_REQUEST, "未知用量查询");
    };
    let Ok(mut query) = serde_json::from_value::<UsageQuery>(raw_query) else {
        return fail(StatusCode::BAD_REQUEST, "用量查询无效");
    };
    if let Err(message) = validate_query(kind, &query, crate::storage::now() as i64) {
        return fail(StatusCode::BAD_REQUEST, &message);
    }
    let cfg = match crate::config::load_config().await {
        Ok(cfg) => cfg,
        Err(_) => return fail(StatusCode::INTERNAL_SERVER_ERROR, "读取配置失败"),
    };
    let node = local_node(&cfg);
    if matches!(kind, Kind::Context) {
        if query.id.as_deref().and_then(source_id) != Some(node.as_str()) {
            return fail(StatusCode::BAD_REQUEST, "请求 id 与来源节点不一致");
        }
        context_query(&mut query);
    }
    match run_local(PeerRequest { name: kind, query }, node).await {
        Ok(part) => conditional_ok(
            serde_json::to_value(part).unwrap_or(Value::Null),
            &HeaderMap::new(),
            name,
        ),
        Err(_) => fail(StatusCode::SERVICE_UNAVAILABLE, "用量历史暂时不可用"),
    }
}

#[cfg(test)]
mod tests;
