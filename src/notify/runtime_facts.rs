use crate::cluster::{ClusterNodeSnapshot, ClusterState};
use crate::config::Config;
use crate::history::runtime::{self, RuntimeFact, RuntimePage, RuntimePayload, RuntimeQuery};
use futures_util::{stream::FuturesUnordered, StreamExt};
use serde::Serialize;
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

const MAX_NODES: usize = 8;
const MAX_SOURCES: usize = 4;
const MAX_ROWS: usize = 8;
const OUTPUT_BYTES: usize = 2048;
const CURRENT_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Selection {
    local: String,
    clustered: bool,
    nodes: Vec<String>,
    sources: Vec<(String, Option<String>)>,
    truncated: bool,
    sources_truncated: bool,
}

impl std::fmt::Debug for Selection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Selection")
            .field("local", &self.local)
            .field("nodes", &self.nodes)
            .field(
                "sources",
                &self
                    .sources
                    .iter()
                    .map(|(node, _)| node)
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl Selection {
    pub(crate) fn from_config(cfg: &Config, requested: &[String]) -> Result<Self, &'static str> {
        let active = crate::cluster::cluster_state_read().active_owner.clone();
        Self::resolve(cfg, requested, active.as_deref())
    }

    fn resolve(
        cfg: &Config,
        requested: &[String],
        active: Option<&str>,
    ) -> Result<Self, &'static str> {
        if requested.len() > 64 || !valid_node_id(&cfg.cluster.node_id) {
            return Err("运行事实节点选择无效");
        }
        let requested = if requested.is_empty() {
            vec![cfg.cluster.node_id.clone()]
        } else {
            requested.to_vec()
        };
        let mut nodes = Vec::new();
        for node in requested {
            if !configured(cfg, &node) || !valid_node_id(&node) {
                return Err("仅可读取已配置节点的运行事实");
            }
            if !nodes.contains(&node) {
                nodes.push(node);
            }
        }
        let truncated = nodes.len() > MAX_NODES;
        nodes.truncate(MAX_NODES);
        let mut source_ids = vec![cfg.cluster.node_id.clone()];
        if cfg.cluster.enabled {
            for node in active
                .into_iter()
                .chain(nodes.iter().map(String::as_str))
                .chain(cfg.cluster.peers.iter().map(|peer| peer.node_id.as_str()))
            {
                if configured(cfg, node)
                    && valid_node_id(node)
                    && !source_ids.iter().any(|source| source == node)
                {
                    source_ids.push(node.to_string());
                }
            }
        }
        let sources_truncated = source_ids.len() > MAX_SOURCES;
        source_ids.truncate(MAX_SOURCES);
        let sources = source_ids
            .into_iter()
            .map(|node| {
                let endpoint = cfg
                    .cluster
                    .peers
                    .iter()
                    .find(|peer| peer.node_id == node && node != cfg.cluster.node_id)
                    .map(|peer| peer.api_url.clone());
                (node, endpoint)
            })
            .collect();
        Ok(Self {
            local: cfg.cluster.node_id.clone(),
            clustered: cfg.cluster.enabled,
            nodes,
            sources,
            truncated,
            sources_truncated,
        })
    }

    pub(crate) fn is_current(&self, cfg: &Config) -> bool {
        self.nodes_current(cfg)
            && self.sources.iter().all(|(node, endpoint)| {
                if node == &cfg.cluster.node_id {
                    return endpoint.is_none();
                }
                cfg.cluster.enabled
                    && cfg.cluster.peers.iter().any(|peer| {
                        peer.node_id == *node && Some(&peer.api_url) == endpoint.as_ref()
                    })
            })
    }

    fn nodes_current(&self, cfg: &Config) -> bool {
        self.local == cfg.cluster.node_id
            && self.clustered == cfg.cluster.enabled
            && self.nodes.iter().all(|node| configured(cfg, node))
    }
}

fn valid_node_id(node: &str) -> bool {
    !node.is_empty()
        && node.len() <= 64
        && node
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn configured(cfg: &Config, node: &str) -> bool {
    node == cfg.cluster.node_id
        || (cfg.cluster.enabled && cfg.cluster.peers.iter().any(|peer| peer.node_id == node))
}

fn known_node(cfg: &Config, node: Option<&str>) -> Option<String> {
    node.filter(|node| valid_node_id(node) && configured(cfg, node))
        .map(str::to_string)
}

fn fixed_reason(reason: &str) -> &'static str {
    match reason {
        "healthy" => "healthy",
        "draining" => "draining",
        "heartbeat_timeout" => "heartbeat_timeout",
        "api_unreachable" => "api_unreachable",
        "waiting_for_heartbeat" => "waiting_for_heartbeat",
        "stream_metrics_degraded" => "stream_metrics_degraded",
        "network_unstable" => "network_unstable",
        "ffmpeg_repeated_failures" => "ffmpeg_repeated_failures",
        "external_api_unreachable" => "external_api_unreachable",
        "network_isolated" => "network_isolated",
        "node_fault_latched" => "node_fault_latched",
        "unreachable_without_quorum" => "unreachable_without_quorum",
        _ => "unknown",
    }
}

fn fresh(node: &ClusterNodeSnapshot, cfg: &Config, now: u64) -> bool {
    !node.health.stale
        && node.last_seen.is_some_and(|seen| {
            now.checked_sub(seen)
                .is_some_and(|age| age <= cfg.cluster.failover_timeout_secs.max(1))
        })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct CurrentNode {
    pub node: String,
    pub state: &'static str,
    pub reason: &'static str,
    pub observed_at: Option<u64>,
    pub fresh: bool,
    pub restreaming: Option<bool>,
    pub media_observed_at: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct CurrentCoverage {
    pub quorum: Option<bool>,
    pub handoff: bool,
    pub partial: bool,
    pub truncated: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct CurrentFacts {
    pub version: u32,
    pub read_at: u64,
    pub observer: String,
    pub nodes: Vec<CurrentNode>,
    pub active: Option<String>,
    pub holder: Option<String>,
    pub restream: Vec<String>,
    pub coverage: CurrentCoverage,
    #[serde(skip)]
    selection: Selection,
    #[serde(skip)]
    captured: Instant,
}

impl CurrentFacts {
    pub(crate) fn json(&self) -> String {
        encoded(self)
    }

    pub(crate) fn adopt(&self) -> CurrentGuard {
        CurrentGuard {
            facts: self.clone(),
        }
    }

    fn bound(&mut self) {
        while encoded(self).len() > OUTPUT_BYTES && !self.nodes.is_empty() {
            self.nodes.pop();
            self.coverage.truncated = true;
            self.coverage.partial = true;
        }
        while encoded(self).len() > OUTPUT_BYTES && !self.restream.is_empty() {
            self.restream.pop();
            self.coverage.truncated = true;
            self.coverage.partial = true;
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CurrentGuard {
    facts: CurrentFacts,
}

impl CurrentGuard {
    pub(crate) fn is_current(&self, cfg: &Config, selection: &Selection) -> bool {
        if !selection.nodes_current(cfg)
            || selection.nodes != self.facts.selection.nodes
            || selection.local != self.facts.selection.local
            || selection.clustered != self.facts.selection.clustered
            || self.facts.captured.elapsed() > CURRENT_TTL
        {
            return false;
        }
        snapshot(cfg, selection).is_ok_and(|current| self.matches(&current))
    }

    fn matches(&self, current: &CurrentFacts) -> bool {
        if current
            .captured
            .checked_duration_since(self.facts.captured)
            .is_none_or(|age| age > CURRENT_TTL)
            || current.active != self.facts.active
            || current.holder != self.facts.holder
            || current.restream != self.facts.restream
            || current.coverage.quorum != self.facts.coverage.quorum
            || current.coverage.handoff != self.facts.coverage.handoff
        {
            return false;
        }
        self.facts.nodes.iter().all(|adopted| {
            current.nodes.iter().any(|node| {
                node.node == adopted.node
                    && node.state == adopted.state
                    && node.reason == adopted.reason
                    && node.fresh == adopted.fresh
                    && node.restreaming == adopted.restreaming
                    && node.media_observed_at.is_some() == adopted.media_observed_at.is_some()
            })
        })
    }
}

pub(crate) fn snapshot(cfg: &Config, selection: &Selection) -> Result<CurrentFacts, &'static str> {
    if !selection.nodes_current(cfg) {
        return Err("运行事实节点范围已变更");
    }
    let now = crate::storage::now();
    let captured = Instant::now();
    let owner = super::local_bot_owner();
    let local_media = if cfg.cluster.enabled {
        None
    } else {
        crate::AppState::current().cached_runtime_media()
    };
    let mut facts = {
        let state = crate::cluster::cluster_state_read();
        project(
            cfg,
            selection,
            &state,
            owner.as_ref(),
            local_media,
            now,
            captured,
        )
    };
    facts.bound();
    Ok(facts)
}

fn project(
    cfg: &Config,
    selection: &Selection,
    state: &ClusterState,
    owner: Option<&super::authority::OwnerView>,
    local_media: Option<(bool, Option<f32>, Option<f32>)>,
    now: u64,
    captured: Instant,
) -> CurrentFacts {
    let quorum = !cfg.cluster.enabled || crate::cluster::state_has_fresh_quorum(state, cfg, now);
    let agreed = !cfg.cluster.enabled || crate::cluster::state_has_owner_agreement(state, cfg, now);
    let handoff = cfg.cluster.enabled
        && ((!state.pending_handoffs.is_empty()
            && state.active_owner.as_deref() == Some(cfg.cluster.node_id.as_str()))
            || owner.is_some_and(|owner| owner.relinquish_to.is_some())
            || (state.local_execution_held
                && state.active_owner.as_deref() == Some(cfg.cluster.node_id.as_str())));
    let role_fresh = |node: &str| {
        !cfg.cluster.enabled
            || state
                .nodes
                .get(node)
                .is_some_and(|node| fresh(node, cfg, now))
    };
    let active = if cfg.cluster.enabled {
        known_node(cfg, state.active_owner.as_deref())
            .filter(|node| quorum && agreed && !handoff && role_fresh(node))
    } else {
        Some(cfg.cluster.node_id.clone())
    };
    let holder = known_node(cfg, owner.and_then(|owner| owner.selected.as_deref()))
        .filter(|node| quorum && !handoff && role_fresh(node))
        .filter(|node| {
            state
                .nodes
                .get(node)
                .and_then(|node| node.notify_bot_owner.as_ref())
                .is_none_or(|view| {
                    view.selected.as_deref() == Some(node.as_str()) && view.relinquish_to.is_none()
                })
        });
    let mut nodes = Vec::with_capacity(selection.nodes.len());
    for id in &selection.nodes {
        if !cfg.cluster.enabled {
            nodes.push(CurrentNode {
                node: id.clone(),
                state: if state.local_draining {
                    "draining"
                } else if state.local_fault_latched {
                    "degraded"
                } else {
                    "up"
                },
                reason: if state.local_draining {
                    "draining"
                } else if state.local_fault_latched {
                    "node_fault_latched"
                } else {
                    "healthy"
                },
                observed_at: Some(now),
                fresh: true,
                restreaming: local_media.map(|(running, bitrate, speed)| {
                    running
                        && (bitrate.is_some_and(|value| value > 0.0)
                            || speed.is_some_and(|value| value > 0.0))
                }),
                media_observed_at: None,
            });
            continue;
        }
        let Some(node) = state.nodes.get(id) else {
            nodes.push(CurrentNode {
                node: id.clone(),
                state: "unknown",
                reason: "waiting_for_heartbeat",
                observed_at: None,
                fresh: false,
                restreaming: None,
                media_observed_at: None,
            });
            continue;
        };
        let fresh = fresh(node, cfg, now);
        let state_known = fresh && (quorum || id == &cfg.cluster.node_id);
        let condition = if !state_known {
            "unknown"
        } else if node.draining {
            "draining"
        } else if node.health.healthy {
            "up"
        } else if matches!(
            node.health.reason.as_str(),
            "heartbeat_timeout" | "api_unreachable"
        ) {
            "down"
        } else {
            "degraded"
        };
        nodes.push(CurrentNode {
            node: id.clone(),
            state: condition,
            reason: if !quorum && id != &cfg.cluster.node_id {
                "unreachable_without_quorum"
            } else if !fresh {
                "stale"
            } else {
                fixed_reason(&node.health.reason)
            },
            observed_at: node.last_seen,
            fresh,
            restreaming: fresh.then(|| node.is_restreaming()),
            media_observed_at: fresh.then_some(node.last_seen).flatten(),
        });
    }
    let mut media_nodes = selection.nodes.clone();
    if let Some(active) = &active {
        if !media_nodes.contains(active) {
            media_nodes.push(active.clone());
        }
    }
    let restream = media_nodes
        .into_iter()
        .filter(|id| {
            cfg.cluster.enabled
                && state
                    .nodes
                    .get(id)
                    .is_some_and(|node| fresh(node, cfg, now) && node.is_restreaming())
        })
        .take(MAX_NODES)
        .collect();
    let partial = !quorum
        || handoff
        || (cfg.cluster.enabled && (!agreed || active.is_none()))
        || selection.truncated
        || nodes
            .iter()
            .any(|node| !node.fresh || node.media_observed_at.is_none());
    CurrentFacts {
        version: runtime::VERSION,
        read_at: now,
        observer: cfg.cluster.node_id.clone(),
        nodes,
        active,
        holder,
        restream,
        coverage: CurrentCoverage {
            quorum: cfg.cluster.enabled.then_some(quorum),
            handoff,
            partial,
            truncated: selection.truncated,
        },
        selection: selection.clone(),
        captured,
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Window {
    pub from: i64,
    pub to: i64,
    pub include_delivery: bool,
}

impl Window {
    pub(crate) fn recent(now: i64) -> Self {
        Self {
            from: now.saturating_sub(900).max(0),
            to: now,
            include_delivery: false,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct PastFact {
    pub source: String,
    #[serde(flatten)]
    pub fact: RuntimeFact,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct RecentCoverage {
    pub partial: bool,
    pub truncated: bool,
    pub missing_nodes: Vec<String>,
    pub unsupported: bool,
    pub delivery_evidence: &'static str,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct RecentFacts {
    pub version: u32,
    pub read_at: i64,
    pub from: i64,
    pub to: i64,
    pub rows: Vec<PastFact>,
    pub coverage: RecentCoverage,
}

impl RecentFacts {
    pub(crate) fn json(&self) -> String {
        encoded(self)
    }

    fn bound(&mut self) {
        if self.coverage.delivery_evidence != "not_requested" {
            self.coverage.delivery_evidence = "recorded";
        }
        while encoded(self).len() > OUTPUT_BYTES && !self.rows.is_empty() {
            self.rows.pop();
            self.coverage.truncated = true;
            self.coverage.partial = true;
        }
        if self.coverage.delivery_evidence != "not_requested" {
            self.coverage.delivery_evidence = if self.rows.iter().any(|row| {
                matches!(
                    row.fact.payload,
                    RuntimePayload::NotificationDelivery { .. }
                )
            }) {
                "recorded"
            } else {
                "unknown"
            };
        }
    }
}

fn encoded(value: &impl Serialize) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| "{\"version\":1,\"coverage\":{\"partial\":true}}".to_string())
}

pub(crate) async fn recent(
    cfg: &Config,
    selection: &Selection,
    window: Window,
    deadline: tokio::time::Instant,
) -> Result<RecentFacts, &'static str> {
    if !selection.is_current(cfg) {
        return Err("运行事实节点范围已变更");
    }
    let now = crate::storage::now() as i64;
    let mut query = RuntimeQuery {
        from: window.from,
        to: window.to,
        nodes: selection.nodes.clone(),
        include_delivery: window.include_delivery,
    };
    query.validate(now).map_err(|_| "运行历史查询无效")?;
    if tokio::time::Instant::now() >= deadline {
        return Err("运行历史读取已超时");
    }
    let mut pending = FuturesUnordered::new();
    for (source, _) in &selection.sources {
        let query = query.clone();
        pending.push(async move {
            let result = tokio::time::timeout_at(deadline, async {
                if source == &cfg.cluster.node_id {
                    runtime::local_recent(source.clone(), query).await
                } else {
                    runtime::remote_recent(cfg, source, query).await
                }
            })
            .await
            .ok()
            .and_then(Result::ok);
            (source.clone(), result)
        });
    }
    let mut pages = Vec::new();
    while let Some(page) = pending.next().await {
        pages.push(page);
    }
    Ok(merge(cfg, selection, &query, pages, now))
}

fn merge(
    cfg: &Config,
    selection: &Selection,
    query: &RuntimeQuery,
    pages: Vec<(String, Option<RuntimePage>)>,
    now: i64,
) -> RecentFacts {
    let mut result = RecentFacts {
        version: runtime::VERSION,
        read_at: now,
        from: query.from,
        to: query.to,
        rows: Vec::new(),
        coverage: RecentCoverage {
            partial: selection.sources_truncated || selection.truncated,
            truncated: selection.sources_truncated || selection.truncated,
            missing_nodes: Vec::new(),
            unsupported: false,
            delivery_evidence: if query.include_delivery {
                "unknown"
            } else {
                "not_requested"
            },
        },
    };
    let mut seen = BTreeSet::new();
    for (source, page) in pages {
        let Some(page) = page.filter(|page| {
            page.version == runtime::VERSION
                && page.source_node == source
                && page.query == *query
                && page.rows.len() <= MAX_ROWS
                && page.read_at >= 0
                && page.read_at <= now.saturating_add(60)
        }) else {
            result.coverage.partial = true;
            result.coverage.missing_nodes.push(source);
            continue;
        };
        result.coverage.partial |= page.coverage.partial || !page.coverage.storage_available;
        result.coverage.truncated |= page.coverage.truncated;
        if !page.coverage.storage_available {
            result.coverage.missing_nodes.push(source.clone());
        }
        for mut fact in page.rows {
            if !safe_fact(cfg, query, &source, &mut fact) {
                result.coverage.partial = true;
                result.coverage.unsupported = true;
                continue;
            }
            if seen.insert((source.clone(), fact.eid.clone())) {
                result.rows.push(PastFact {
                    source: source.clone(),
                    fact,
                });
            }
        }
    }
    result.rows.sort_by(|left, right| {
        right
            .fact
            .at
            .cmp(&left.fact.at)
            .then_with(|| left.source.cmp(&right.source))
            .then_with(|| left.fact.eid.cmp(&right.fact.eid))
    });
    result.coverage.truncated |= result.rows.len() > MAX_ROWS;
    result.coverage.partial |= result.coverage.truncated;
    result.rows.truncate(MAX_ROWS);
    result.coverage.missing_nodes.sort();
    result.coverage.missing_nodes.dedup();
    result.bound();
    result
}

fn safe_fact(cfg: &Config, query: &RuntimeQuery, source: &str, fact: &mut RuntimeFact) -> bool {
    let Some(identity) = fact.eid.strip_prefix(&format!("{source}:")) else {
        return false;
    };
    let Some((boot, sequence)) = identity.split_once(':') else {
        return false;
    };
    if u64::from_str_radix(boot, 16).is_err()
        || sequence.parse::<u64>().is_err()
        || fact.eid.len() > 128
        || fact.observer != source
        || !configured(cfg, &fact.observer)
        || fact
            .subject
            .as_deref()
            .is_some_and(|node| !configured(cfg, node) || !valid_node_id(node))
    {
        return false;
    }
    match &mut fact.payload {
        RuntimePayload::NodeState {
            state,
            reason,
            observed_until,
            ended_at,
            ..
        } => {
            if fact.at < 0
                || fact.at >= query.to
                || *observed_until < query.from
                || ended_at.is_some_and(|at| at < fact.at)
                || !fact
                    .subject
                    .as_ref()
                    .is_some_and(|node| query.nodes.contains(node))
            {
                return false;
            }
            if !matches!(
                state.as_str(),
                "up" | "down" | "degraded" | "draining" | "unknown"
            ) {
                return false;
            }
            *reason = fixed_reason(reason).to_string();
        }
        RuntimePayload::OwnerChanged { from, to, .. } => {
            if fact.at < query.from
                || fact.at >= query.to
                || from
                    .iter()
                    .chain(to.iter())
                    .any(|node| !configured(cfg, node) || !valid_node_id(node))
                || !from
                    .iter()
                    .chain(to.iter())
                    .any(|node| query.nodes.contains(node))
            {
                return false;
            }
        }
        RuntimePayload::LegacyOwnerChange => {
            if fact.at < query.from || fact.at >= query.to {
                return false;
            }
        }
        RuntimePayload::NotificationDelivery {
            sender,
            event,
            outcome,
        } => {
            if !query.include_delivery
                || fact.at < query.from
                || fact.at >= query.to
                || !configured(cfg, sender)
                || !valid_node_id(sender)
                || !super::event::EventKind::from_key(event)
                    .is_some_and(|kind| super::event::EventKind::PHASE1.contains(&kind))
                || !matches!(outcome.as_str(), "delivered" | "failed")
            {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::PeerOwnerView;
    use crate::config::ClusterPeer;
    use crate::history::runtime::RuntimeCoverage;
    use crate::notify::authority::OwnerView;
    use crate::webui::state::NetworkStatus;

    fn config() -> Config {
        let mut cfg = crate::test_support::config("us", 1);
        cfg.cluster.enabled = true;
        cfg.cluster.failover_timeout_secs = 30;
        cfg.cluster.peers = ["jp", "ca"]
            .into_iter()
            .map(|node| ClusterPeer {
                node_id: node.to_string(),
                name: "not included".to_string(),
                api_url: format!("http://{node}.invalid/private"),
                priority: 1,
            })
            .collect();
        cfg
    }

    fn state(cfg: &Config, now: u64) -> ClusterState {
        let mut state = ClusterState {
            active_owner: Some("ca".to_string()),
            ..ClusterState::default()
        };
        for id in ["jp", "ca", "us"] {
            let mut node = crate::cluster::empty_node(
                id,
                "private display",
                "http://private.invalid",
                1,
                id == "us",
                now,
            );
            node.last_seen = Some(now);
            node.health.healthy = true;
            node.health.stale = false;
            node.health.reason = "healthy".to_string();
            node.notify_bot_owner = Some(OwnerView {
                selected: Some("us".to_string()),
                relinquish_to: None,
            });
            state.nodes.insert(id.to_string(), node);
            if id != "us" {
                state.peer_heartbeat_acks.insert(id.to_string(), now);
                state.peer_owner_views.insert(
                    id.to_string(),
                    PeerOwnerView {
                        owner: Some("ca".to_string()),
                        received_at: now,
                        members: std::iter::once(cfg.cluster.node_id.clone())
                            .chain(cfg.cluster.peers.iter().map(|peer| peer.node_id.clone()))
                            .collect(),
                        confirmed_by_heartbeat: true,
                    },
                );
            }
        }
        state
    }

    fn facts(
        cfg: &Config,
        selection: &Selection,
        state: &ClusterState,
        now: u64,
        captured: Instant,
    ) -> CurrentFacts {
        let owner = OwnerView {
            selected: Some("us".to_string()),
            relinquish_to: None,
        };
        let mut result = project(cfg, selection, state, Some(&owner), None, now, captured);
        result.bound();
        result
    }

    #[test]
    fn selection_rejects_unconfigured_nodes_and_revoked_or_changed_sources() {
        let mut cfg = config();
        assert!(Selection::resolve(&cfg, &["other".to_string()], None).is_err());
        let selected = Selection::resolve(&cfg, &[], Some("ca")).unwrap();
        assert_eq!(selected.nodes, ["us"]);
        assert!(selected.is_current(&cfg));
        cfg.cluster.peers[0].api_url = "http://changed.invalid".to_string();
        assert!(!selected.is_current(&cfg));
        cfg.cluster.enabled = false;
        assert!(Selection::resolve(&cfg, &["jp".to_string()], None).is_err());
    }

    #[test]
    fn snapshot_keeps_active_holder_and_actual_media_separate() {
        let cfg = config();
        let selected = Selection::resolve(
            &cfg,
            &["jp".to_string(), "ca".to_string(), "us".to_string()],
            Some("ca"),
        )
        .unwrap();
        let mut state = state(&cfg, 100);
        state.nodes.get_mut("jp").unwrap().health.healthy = false;
        state.nodes.get_mut("jp").unwrap().health.reason = "network_isolated".to_string();
        let ca = state.nodes.get_mut("ca").unwrap();
        ca.ffmpeg_running = true;
        ca.network = Some(NetworkStatus {
            stream_bitrate_kbps: Some(2000.0),
            ..NetworkStatus::default()
        });
        let result = facts(&cfg, &selected, &state, 100, Instant::now());
        assert_eq!(result.active.as_deref(), Some("ca"));
        assert_eq!(result.holder.as_deref(), Some("us"));
        assert_eq!(result.restream, ["ca"]);
        assert_eq!(result.nodes[0].state, "degraded");
        let json = result.json();
        assert!(!json.contains("http") && !json.contains("private") && !json.contains("sender"));
        state.nodes.get_mut("ca").unwrap().ffmpeg_running = false;
        assert!(facts(&cfg, &selected, &state, 100, Instant::now())
            .restream
            .is_empty());
    }

    #[test]
    fn guard_ignores_heartbeat_but_rejects_recovery_owner_change_and_expiry() {
        let cfg = config();
        let selected = Selection::resolve(&cfg, &["jp".to_string()], Some("ca")).unwrap();
        let mut state = state(&cfg, 100);
        state.nodes.get_mut("jp").unwrap().health.healthy = false;
        let captured = Instant::now();
        let guard = facts(&cfg, &selected, &state, 100, captured).adopt();
        state.nodes.get_mut("jp").unwrap().last_seen = Some(101);
        assert!(guard.matches(&facts(
            &cfg,
            &selected,
            &state,
            101,
            captured + Duration::from_secs(1)
        )));
        state.nodes.get_mut("jp").unwrap().health.healthy = true;
        assert!(!guard.matches(&facts(
            &cfg,
            &selected,
            &state,
            101,
            captured + Duration::from_secs(1)
        )));
        state.nodes.get_mut("jp").unwrap().health.healthy = false;
        state.active_owner = Some("us".to_string());
        assert!(!guard.matches(&facts(
            &cfg,
            &selected,
            &state,
            101,
            captured + Duration::from_secs(1)
        )));
        state.active_owner = Some("ca".to_string());
        assert!(!guard.matches(&facts(
            &cfg,
            &selected,
            &state,
            100,
            captured + CURRENT_TTL + Duration::from_secs(1)
        )));
    }

    #[test]
    fn minority_and_expired_peer_observations_remain_unknown() {
        let cfg = config();
        let selected = Selection::resolve(&cfg, &["jp".to_string()], None).unwrap();
        let mut cluster = state(&cfg, 100);
        cluster.peer_heartbeat_acks.clear();
        let result = facts(&cfg, &selected, &cluster, 100, Instant::now());
        assert_eq!(result.coverage.quorum, Some(false));
        assert_eq!(result.nodes[0].state, "unknown");
        assert_eq!(result.active, None);
        assert_eq!(result.holder, None);
        assert!(result.coverage.partial);
        let state = state(&cfg, 100);
        let result = facts(&cfg, &selected, &state, 131, Instant::now());
        assert!(!result.nodes[0].fresh);
        assert_eq!(result.nodes[0].restreaming, None);
    }

    #[test]
    fn standalone_needs_no_history_and_labels_media_timestamp_unknown() {
        let mut cfg = config();
        cfg.cluster.enabled = false;
        let selected = Selection::resolve(&cfg, &[], None).unwrap();
        let state = ClusterState::default();
        let result = project(
            &cfg,
            &selected,
            &state,
            None,
            Some((true, Some(2000.0), None)),
            100,
            Instant::now(),
        );
        assert_eq!(result.nodes[0].state, "up");
        assert_eq!(result.nodes[0].restreaming, Some(true));
        assert_eq!(result.nodes[0].media_observed_at, None);
        assert!(result.coverage.partial);
        assert_eq!(result.active.as_deref(), Some("us"));
        assert_eq!(result.holder, None);
    }

    fn query() -> RuntimeQuery {
        RuntimeQuery {
            from: 50,
            to: 110,
            nodes: vec!["jp".to_string()],
            include_delivery: false,
        }
    }

    fn page(source: &str, rows: Vec<RuntimeFact>) -> RuntimePage {
        RuntimePage {
            version: runtime::VERSION,
            source_node: source.to_string(),
            query: query(),
            read_at: 110,
            rows,
            coverage: RuntimeCoverage {
                storage_available: true,
                recorded_since: Some(1),
                ..RuntimeCoverage::default()
            },
        }
    }

    fn node_fact(source: &str, sequence: u64, at: i64) -> RuntimeFact {
        RuntimeFact {
            eid: format!("{source}:1:{sequence}"),
            at,
            observer: source.to_string(),
            subject: Some("jp".to_string()),
            payload: RuntimePayload::NodeState {
                state: "down".to_string(),
                reason: "https://private.invalid/?token=private".to_string(),
                observed_until: at + 1,
                ended_at: Some(at + 1),
                initial: false,
                minority: false,
            },
        }
    }

    #[test]
    fn recent_validates_sources_keeps_same_second_records_and_never_infers_sender() {
        let cfg = config();
        let selected = Selection::resolve(&cfg, &["jp".to_string()], Some("ca")).unwrap();
        let result = merge(
            &cfg,
            &selected,
            &query(),
            vec![
                (
                    "us".to_string(),
                    Some(page("us", vec![node_fact("us", 1, 90)])),
                ),
                (
                    "ca".to_string(),
                    Some(page("ca", vec![node_fact("ca", 1, 90)])),
                ),
                (
                    "jp".to_string(),
                    Some(page("forged", vec![node_fact("jp", 1, 90)])),
                ),
            ],
            110,
        );
        assert_eq!(result.rows.len(), 2);
        assert_eq!(result.coverage.missing_nodes, ["jp"]);
        assert!(result.coverage.partial);
        let json = result.json();
        assert!(!json.contains("http") && !json.contains("token=") && !json.contains("sender"));
        assert!(json.contains("unknown"));
    }

    #[test]
    fn delivery_evidence_is_opt_in_and_sender_is_not_the_observer_or_subject() {
        let cfg = config();
        let selected = Selection::resolve(&cfg, &["jp".to_string()], Some("ca")).unwrap();
        let delivery = RuntimeFact {
            eid: "ca:1:2".to_string(),
            at: 95,
            observer: "ca".to_string(),
            subject: None,
            payload: RuntimePayload::NotificationDelivery {
                sender: "us".to_string(),
                event: "cluster.failover".to_string(),
                outcome: "delivered".to_string(),
            },
        };
        let mut query = query();
        query.include_delivery = true;
        let mut delivered = page("ca", vec![delivery.clone()]);
        delivered.query = query.clone();
        let result = merge(
            &cfg,
            &selected,
            &query,
            vec![("ca".to_string(), Some(delivered))],
            110,
        );
        assert_eq!(result.coverage.delivery_evidence, "recorded");
        assert_eq!(result.rows[0].fact.observer, "ca");
        assert_eq!(result.rows[0].fact.subject, None);
        assert!(
            matches!(&result.rows[0].fact.payload, RuntimePayload::NotificationDelivery { sender, .. } if sender == "us")
        );
        let missing = merge(&cfg, &selected, &query, vec![("ca".to_string(), None)], 110);
        assert_eq!(missing.coverage.delivery_evidence, "unknown");
        query.include_delivery = false;
        let result = merge(
            &cfg,
            &selected,
            &query,
            vec![("ca".to_string(), Some(page("ca", vec![delivery])))],
            110,
        );
        assert_eq!(result.coverage.delivery_evidence, "not_requested");
        assert!(result.rows.is_empty());
    }

    #[test]
    fn current_and_history_outputs_drop_whole_rows_at_two_kib() {
        let mut cfg = config();
        cfg.cluster.peers.extend((0..10).map(|index| ClusterPeer {
            node_id: format!("long_node_{index}_{}", "x".repeat(40)),
            name: String::new(),
            api_url: "http://local.invalid".to_string(),
            priority: 0,
        }));
        let requested: Vec<_> = cfg
            .cluster
            .peers
            .iter()
            .map(|peer| peer.node_id.clone())
            .collect();
        let selected = Selection::resolve(&cfg, &requested, None).unwrap();
        assert_eq!(selected.nodes.len(), MAX_NODES);
        assert_eq!(selected.sources.len(), MAX_SOURCES);
        let mut current = project(
            &cfg,
            &selected,
            &ClusterState::default(),
            None,
            None,
            100,
            Instant::now(),
        );
        current.bound();
        assert!(current.json().len() <= OUTPUT_BYTES);
        assert!(current.coverage.truncated);
        let records = (1..=8)
            .map(|sequence| node_fact("us", sequence, 90))
            .collect();
        let recent = merge(
            &cfg,
            &selected,
            &query(),
            vec![("us".to_string(), Some(page("us", records)))],
            110,
        );
        assert!(recent.json().len() <= OUTPUT_BYTES);
        assert!(recent.coverage.truncated);
        assert!(serde_json::from_str::<serde_json::Value>(&recent.json()).is_ok());
    }
}
