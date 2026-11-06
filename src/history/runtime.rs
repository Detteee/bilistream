use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub(crate) const VERSION: u32 = 1;
const MAX_ROWS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuntimeQuery {
    pub from: i64,
    pub to: i64,
    pub nodes: Vec<String>,
    #[serde(default)]
    pub include_delivery: bool,
}

impl RuntimeQuery {
    pub(crate) fn validate(&mut self, now: i64) -> Result<(), String> {
        if self.from < 0
            || self.to <= self.from
            || self.to.saturating_sub(self.from) > 86_400
            || self.to > now.saturating_add(60)
            || self.nodes.is_empty()
            || self.nodes.len() > 8
            || self.nodes.iter().any(|node| {
                node.is_empty() || node.len() > 128 || node.chars().any(char::is_control)
            })
        {
            return Err("运行历史查询无效".into());
        }
        self.nodes.sort();
        self.nodes.dedup();
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum RuntimePayload {
    NodeState {
        state: String,
        reason: String,
        observed_until: i64,
        ended_at: Option<i64>,
        initial: bool,
        minority: bool,
    },
    OwnerChanged {
        from: Option<String>,
        to: Option<String>,
        failover: bool,
    },
    NotificationDelivery {
        sender: String,
        event: String,
        outcome: String,
    },
    LegacyOwnerChange,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RuntimeFact {
    pub eid: String,
    pub at: i64,
    pub observer: String,
    pub subject: Option<String>,
    #[serde(flatten)]
    pub payload: RuntimePayload,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RuntimeCoverage {
    pub storage_available: bool,
    pub recorded_since: Option<i64>,
    pub pruned_before: Option<i64>,
    pub partial: bool,
    pub legacy_owner_rows: usize,
    pub truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RuntimePage {
    pub version: u32,
    pub source_node: String,
    pub query: RuntimeQuery,
    pub read_at: i64,
    pub rows: Vec<RuntimeFact>,
    pub coverage: RuntimeCoverage,
}

impl RuntimePage {
    pub(crate) fn unavailable(node: &str, query: RuntimeQuery, now: i64) -> Self {
        Self {
            version: VERSION,
            source_node: node.into(),
            query,
            read_at: now,
            rows: Vec::new(),
            coverage: RuntimeCoverage {
                partial: true,
                ..Default::default()
            },
        }
    }
}

#[derive(Deserialize)]
struct OwnerPayload {
    from: Option<String>,
    to: Option<String>,
    failover: bool,
}

pub(crate) fn recent(
    connection: &Connection,
    node: &str,
    query: &RuntimeQuery,
    now: i64,
) -> rusqlite::Result<RuntimePage> {
    let snapshot = connection.unchecked_transaction()?;
    let mut rows = Vec::new();
    let mut truncated = false;
    for subject in &query.nodes {
        let mut statement = snapshot.prepare(
            "SELECT eid,started_at,observer,subject,state,reason,last_seen_at,ended_at,initial,minority
             FROM node_segments WHERE subject=?1 AND started_at<?3
             AND coalesce(ended_at,last_seen_at)>=?2 ORDER BY started_at DESC,id DESC LIMIT 9",
        )?;
        let selected = statement.query_map(params![subject, query.from, query.to], |row| {
            let state: String = row.get(4)?;
            let reason: String = row.get(5)?;
            Ok(RuntimeFact {
                eid: row.get(0)?,
                at: row.get(1)?,
                observer: row.get(2)?,
                subject: row.get(3)?,
                payload: RuntimePayload::NodeState {
                    state: if matches!(
                        state.as_str(),
                        "up" | "down" | "degraded" | "draining" | "unknown"
                    ) {
                        state
                    } else {
                        "unknown".into()
                    },
                    reason: crate::logging::safe_text(&reason, 80),
                    observed_until: row.get(6)?,
                    ended_at: row.get(7)?,
                    initial: row.get(8)?,
                    minority: row.get(9)?,
                },
            })
        })?;
        let selected = selected.collect::<rusqlite::Result<Vec<_>>>()?;
        truncated |= selected.len() > MAX_ROWS;
        rows.extend(selected.into_iter().take(MAX_ROWS));
    }
    let selected_nodes = serde_json::to_string(&query.nodes)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    let mut statement = snapshot.prepare(
        "SELECT eid,at,node,subject,payload FROM events
         WHERE kind='cluster.owner_changed' AND at>=?1 AND at<?2
         AND (payload IS NULL OR json_extract(payload,'$.from') IN (SELECT value FROM json_each(?3))
              OR json_extract(payload,'$.to') IN (SELECT value FROM json_each(?3)))
         ORDER BY at DESC,id DESC LIMIT 9",
    )?;
    let owners = statement.query_map(params![query.from, query.to, selected_nodes], |row| {
        let raw: Option<String> = row.get(4)?;
        let payload = raw
            .as_deref()
            .and_then(|value| serde_json::from_str::<OwnerPayload>(value).ok())
            .map(|owner| RuntimePayload::OwnerChanged {
                from: owner
                    .from
                    .map(|value| crate::logging::safe_text(&value, 128)),
                to: owner.to.map(|value| crate::logging::safe_text(&value, 128)),
                failover: owner.failover,
            })
            .unwrap_or(RuntimePayload::LegacyOwnerChange);
        Ok(RuntimeFact {
            eid: row.get(0)?,
            at: row.get(1)?,
            observer: row.get(2)?,
            subject: row.get(3)?,
            payload,
        })
    })?;
    let owners = owners.collect::<rusqlite::Result<Vec<_>>>()?;
    truncated |= owners.len() > MAX_ROWS;
    rows.extend(owners.into_iter().take(MAX_ROWS));
    let mut missing_delivery = false;
    if query.include_delivery {
        let mut delivery = snapshot.prepare(
            "SELECT eid,at,node,event_key,ok FROM notify_sends
             WHERE at>=?1 AND at<?2 AND test=0 AND event_key IN
             ('cluster.node_down','cluster.node_degraded','cluster.failover',
              'cluster.quorum_lost','cluster.self_check_failing')
             ORDER BY at DESC,id DESC LIMIT 9",
        )?;
        let selected = delivery
            .query_map(params![query.from, query.to], |row| {
                let sender: String = row.get(2)?;
                let ok: bool = row.get(4)?;
                Ok(RuntimeFact {
                    eid: row.get(0)?,
                    at: row.get(1)?,
                    observer: node.into(),
                    subject: None,
                    payload: RuntimePayload::NotificationDelivery {
                        sender,
                        event: row.get(3)?,
                        outcome: if ok { "delivered" } else { "failed" }.into(),
                    },
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        truncated |= selected.len() > MAX_ROWS;
        rows.extend(selected.into_iter().take(MAX_ROWS));
        missing_delivery = snapshot.query_row(
            "SELECT EXISTS(SELECT 1 FROM notify_sends WHERE at>=?1 AND at<?2
             AND test=0 AND event_key='notify.batch')",
            params![query.from, query.to],
            |row| row.get(0),
        )?;
    }
    let legacy_owner_rows = rows
        .iter()
        .filter(|row| matches!(row.payload, RuntimePayload::LegacyOwnerChange))
        .count();
    rows.sort_by(|left, right| {
        right
            .at
            .cmp(&left.at)
            .then_with(|| right.eid.cmp(&left.eid))
    });
    let mut seen = BTreeSet::new();
    rows.retain(|row| seen.insert(row.eid.clone()));
    truncated |= rows.len() > MAX_ROWS;
    rows.truncate(MAX_ROWS);
    let recorded_since =
        snapshot.query_row("SELECT min(started_at) FROM boots", [], |row| row.get(0))?;
    let pruned_before = snapshot
        .query_row(
            "SELECT max(cast(value AS INTEGER)) FROM meta
             WHERE key IN ('events_pruned_before','nodes_pruned_before')
             OR (?1 AND key='notify_pruned_before')",
            [query.include_delivery],
            |row| row.get::<_, Option<i64>>(0),
        )
        .optional()?
        .flatten();
    let page = RuntimePage {
        version: VERSION,
        source_node: node.into(),
        query: query.clone(),
        read_at: now,
        rows,
        coverage: RuntimeCoverage {
            storage_available: true,
            recorded_since,
            pruned_before,
            partial: legacy_owner_rows > 0
                || missing_delivery
                || truncated
                || pruned_before.is_some_and(|at| at > query.from)
                || recorded_since.is_none_or(|at| at > query.from),
            legacy_owner_rows,
            truncated,
        },
    };
    drop(statement);
    snapshot.commit()?;
    Ok(page)
}

pub(crate) async fn local_recent(
    node: String,
    mut query: RuntimeQuery,
) -> Result<RuntimePage, String> {
    let now = crate::storage::now() as i64;
    query.validate(now)?;
    super::read::query(move |connection| match connection {
        Some(connection) => recent(connection, &node, &query, now),
        None => Ok(RuntimePage::unavailable(&node, query, now)),
    })
    .await
}

pub(crate) async fn remote_recent(
    cfg: &crate::config::Config,
    source: &str,
    mut query: RuntimeQuery,
) -> Result<RuntimePage, String> {
    use crate::cluster::peer_auth::RoutePolicy;
    use crate::cluster::peer_call::{self, routes};
    use std::time::Duration;

    let now = crate::storage::now() as i64;
    query.validate(now)?;
    if !cfg.cluster.enabled || !cfg.cluster.peers.iter().any(|peer| peer.node_id == source) {
        return Err("运行历史来源无效".into());
    }
    let body = serde_json::json!({"name": "runtime", "query": query});
    let route = RoutePolicy {
        max_response_bytes: 32 * 1024,
        ..routes::HISTORY
    };
    let timeout = Duration::from_secs(3);
    let response = tokio::time::timeout(
        timeout,
        peer_call::call::<_, RuntimePage>(cfg, source, route, Some(&body), timeout),
    )
    .await
    .map_err(|_| "运行历史读取超时")?
    .map_err(|_| "运行历史来源暂不可用")?;
    let page = response
        .data
        .filter(|page| {
            response.success
                && page.version == VERSION
                && page.source_node == source
                && page.query == query
                && page.rows.len() <= MAX_ROWS
                && page.read_at >= 0
                && page.read_at <= now.saturating_add(60)
        })
        .ok_or("运行历史来源响应无效")?;
    Ok(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_query_limits_time_and_targets() {
        let mut query = RuntimeQuery {
            from: 10,
            to: 110,
            nodes: vec!["jp".into(), "jp".into()],
            include_delivery: false,
        };
        assert!(query.validate(110).is_ok());
        assert_eq!(query.nodes, ["jp"]);
        query.to = 100_000;
        assert!(query.validate(100_000).is_err());
        query.to = 110;
        query.nodes.clear();
        assert!(query.validate(110).is_err());
    }

    #[test]
    fn recent_keeps_typed_owners_and_marks_legacy_without_parsing_text() {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(
            "CREATE TABLE boots(started_at INTEGER);
             INSERT INTO boots VALUES(1);
             CREATE TABLE meta(key TEXT,value TEXT);
             CREATE TABLE node_segments(id INTEGER PRIMARY KEY,eid TEXT,started_at INTEGER,observer TEXT,subject TEXT,state TEXT,reason TEXT,last_seen_at INTEGER,ended_at INTEGER,initial INTEGER,minority INTEGER);
             CREATE INDEX node_segments_subject_time ON node_segments(subject,started_at);
             CREATE TABLE events(id INTEGER PRIMARY KEY,eid TEXT,at INTEGER,node TEXT,subject TEXT,kind TEXT,detail TEXT,payload TEXT);
             CREATE INDEX events_kind_time ON events(kind,at);
             INSERT INTO node_segments VALUES(1,'us:1:1',20,'us','jp','down','heartbeat_timeout',60,60,0,0);
             INSERT INTO node_segments VALUES(2,'us:1:2',60,'us','jp','up','',90,NULL,0,0);
             INSERT INTO events VALUES(1,'us:1:3',40,'us','ca','cluster.owner_changed','not parsed','{\"from\":\"jp\",\"to\":\"ca\",\"failover\":true}');
             INSERT INTO events VALUES(2,'us:1:4',45,'us','ca','cluster.owner_changed','jp → ca',NULL);
             INSERT INTO events VALUES(3,'us:1:5',50,'us','ny','cluster.owner_changed','','{\"from\":\"ny\",\"to\":\"ny\",\"failover\":false}');",
        ).unwrap();
        let query = RuntimeQuery {
            from: 10,
            to: 100,
            nodes: vec!["jp".into()],
            include_delivery: false,
        };
        let page = recent(&connection, "us", &query, 100).unwrap();
        assert_eq!(page.rows.len(), 4);
        assert_eq!(page.coverage.legacy_owner_rows, 1);
        assert!(page.coverage.partial);
        assert!(page.rows.iter().any(|row| matches!(&row.payload, RuntimePayload::OwnerChanged { from: Some(from), to: Some(to), failover: true } if from=="jp" && to=="ca")));
        assert!(!page.rows.iter().any(|row| row.eid == "us:1:5"));
        let plan: String = connection.query_row(
            "EXPLAIN QUERY PLAN SELECT eid FROM events WHERE kind='cluster.owner_changed' AND at>=10 AND at<100 ORDER BY at DESC LIMIT 9",
            [], |row| row.get(3),
        ).unwrap();
        assert!(plan.contains("events_kind_time"), "{plan}");
        let plan: String = connection.query_row(
            "EXPLAIN QUERY PLAN SELECT eid FROM node_segments WHERE subject='jp' AND started_at<100 AND coalesce(ended_at,last_seen_at)>=10 ORDER BY started_at DESC LIMIT 9",
            [], |row| row.get(3),
        ).unwrap();
        assert!(plan.contains("node_segments_subject_time"), "{plan}");
    }

    #[test]
    fn delivery_uses_recorded_sender_and_preserves_unknown_subject() {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(
            "CREATE TABLE boots(started_at INTEGER);
             INSERT INTO boots VALUES(1);
             CREATE TABLE meta(key TEXT,value TEXT);
             CREATE TABLE node_segments(id INTEGER PRIMARY KEY,eid TEXT,started_at INTEGER,observer TEXT,subject TEXT,state TEXT,reason TEXT,last_seen_at INTEGER,ended_at INTEGER,initial INTEGER,minority INTEGER);
             CREATE TABLE events(id INTEGER PRIMARY KEY,eid TEXT,at INTEGER,node TEXT,subject TEXT,kind TEXT,payload TEXT);
             CREATE TABLE notify_sends(id INTEGER PRIMARY KEY,eid TEXT,at INTEGER,node TEXT,event_key TEXT,ok INTEGER,test INTEGER);
             CREATE INDEX notify_sends_time ON notify_sends(at);
             INSERT INTO notify_sends VALUES(1,'us:1:1',40,'us','cluster.node_down',1,0);
             INSERT INTO notify_sends VALUES(2,'us:1:2',41,'us','cluster.node_down',0,0);
             INSERT INTO notify_sends VALUES(3,'us:1:3',42,'us','cluster.node_down',1,1);
             INSERT INTO notify_sends VALUES(4,'us:1:4',43,'us','stream.live',1,0);
             INSERT INTO notify_sends VALUES(5,'us:1:5',44,'us','notify.batch',1,0);"
        ).unwrap();
        let mut query = RuntimeQuery {
            from: 10,
            to: 100,
            nodes: vec!["jp".into()],
            include_delivery: false,
        };
        assert!(recent(&connection, "us", &query, 100)
            .unwrap()
            .rows
            .is_empty());
        query.include_delivery = true;
        let page = recent(&connection, "us", &query, 100).unwrap();
        assert_eq!(page.rows.len(), 2);
        assert!(page.coverage.partial);
        assert!(page.rows.iter().all(|row| row.subject.is_none()));
        assert!(
            matches!(&page.rows[0].payload, RuntimePayload::NotificationDelivery { sender, event, outcome } if sender == "us" && event == "cluster.node_down" && outcome == "failed")
        );
        assert!(
            matches!(&page.rows[1].payload, RuntimePayload::NotificationDelivery { sender, outcome, .. } if sender == "us" && outcome == "delivered")
        );
        connection
            .execute("INSERT INTO meta VALUES('notify_pruned_before','30')", [])
            .unwrap();
        assert_eq!(
            recent(&connection, "us", &query, 100)
                .unwrap()
                .coverage
                .pruned_before,
            Some(30)
        );
        query.include_delivery = false;
        assert_eq!(
            recent(&connection, "us", &query, 100)
                .unwrap()
                .coverage
                .pruned_before,
            None
        );
        let plan: String = connection.query_row(
            "EXPLAIN QUERY PLAN SELECT eid FROM notify_sends WHERE at>=10 AND at<100 AND test=0 ORDER BY at DESC LIMIT 9", [], |row| row.get(3),
        ).unwrap();
        assert!(plan.contains("notify_sends_time"), "{plan}");
    }
}
