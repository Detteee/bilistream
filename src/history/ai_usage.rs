mod storage;

#[cfg(test)]
mod tests;

pub(crate) use storage::{
    clear, observe_drops, process_started, prune, record_finished, record_started,
};

use crate::ai_usage::{AttemptStarted, NormalizedUsage, Outcome, Purpose, Scene};
use rusqlite::{params_from_iter, types::Value as SqlValue, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

pub(crate) const VERSION: u32 = 1;
const MAX_RANGE: i64 = 730 * 86_400;
const MAX_GROUPS: usize = 64;
const MAX_POINTS: usize = 2000;
const COLUMNS: &str = "attempt_id,node,started_json,finished_at,elapsed_ms,outcome,http_status,reported_model,usage_json";

pub(crate) const SCHEMA: &str = r#"
CREATE TABLE ai_attempts (
  attempt_id TEXT PRIMARY KEY, node TEXT NOT NULL, meter_boot INTEGER NOT NULL,
  sequence INTEGER NOT NULL, started_at INTEGER NOT NULL, finished_at INTEGER,
  elapsed_ms INTEGER, purpose TEXT NOT NULL, scene TEXT NOT NULL, scope_ref TEXT,
  memory_domain_ref TEXT, operation_id TEXT NOT NULL, batch_id TEXT,
  provider_id TEXT NOT NULL, model_id TEXT NOT NULL, outcome TEXT,
  http_status INTEGER, reported_model TEXT, input_tokens INTEGER, output_tokens INTEGER,
  total_tokens INTEGER, cache_read_tokens INTEGER, cache_write_tokens INTEGER,
  reasoning_tokens INTEGER, started_json TEXT NOT NULL, usage_json TEXT NOT NULL,
  UNIQUE(node,meter_boot,sequence)) WITHOUT ROWID;
CREATE INDEX ai_attempts_time ON ai_attempts(started_at,attempt_id);
CREATE INDEX ai_attempts_purpose_time ON ai_attempts(purpose,started_at);
CREATE INDEX ai_attempts_scene_time ON ai_attempts(scene,scope_ref,started_at);
CREATE INDEX ai_attempts_domain_time ON ai_attempts(memory_domain_ref,started_at);
CREATE INDEX ai_attempts_model_time ON ai_attempts(provider_id,model_id,started_at);
CREATE INDEX ai_attempts_operation ON ai_attempts(operation_id,started_at,attempt_id);
CREATE INDEX ai_attempts_batch ON ai_attempts(batch_id,started_at,attempt_id);
CREATE INDEX ai_attempts_open ON ai_attempts(node,meter_boot) WHERE finished_at IS NULL;
CREATE TABLE ai_usage_state (
  id INTEGER PRIMARY KEY CHECK(id=1), recording_since INTEGER,
  prune_at INTEGER, prune_id TEXT, clear_meter_boot INTEGER,
  clear_sequence INTEGER NOT NULL DEFAULT 0, observed_meter_boot INTEGER,
  observed_drops INTEGER NOT NULL DEFAULT 0, observed_at INTEGER,
  loss_count INTEGER NOT NULL DEFAULT 0, loss_from INTEGER, loss_to INTEGER,
  interrupted_at INTEGER);
INSERT INTO ai_usage_state(id) VALUES(1);
"#;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct UsageQuery {
    pub from: i64,
    pub to: i64,
    pub bucket: Option<String>,
    pub tz_offset_min: i64,
    pub max_points: usize,
    pub limit: usize,
    pub cursor: Option<(i64, String)>,
    pub purpose: Option<Purpose>,
    pub display_group: Option<String>,
    pub scene: Option<Scene>,
    pub scope_ref: Option<String>,
    pub memory_domain_ref: Option<String>,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub operation_id: Option<String>,
    pub batch_id: Option<String>,
    pub id: Option<String>,
}

impl UsageQuery {
    pub(crate) fn validate(&self) -> Result<(), super::query::BadRequest> {
        let bad = |message: &str| super::query::BadRequest(message.to_string());
        if self.from < 0
            || self.from >= self.to
            || self.to > i64::MAX - 86_400
            || self.to.saturating_sub(self.from) > MAX_RANGE
        {
            return Err(bad("用量时间范围须在 730 天内且开始早于结束"));
        }
        if !(-720..=840).contains(&self.tz_offset_min) {
            return Err(bad("tz_offset_min 超出范围"));
        }
        if self.limit > 100 || self.max_points > MAX_POINTS {
            return Err(bad("用量查询记录数或分桶数超出范围"));
        }
        if self
            .bucket
            .as_deref()
            .is_some_and(|value| !matches!(value, "hour" | "6h" | "day"))
        {
            return Err(bad("bucket 参数无效"));
        }
        if self.display_group.as_deref().is_some_and(|value| {
            !matches!(
                value,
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
        }) {
            return Err(bad("display_group 参数无效"));
        }
        for value in [
            self.scope_ref.as_ref(),
            self.memory_domain_ref.as_ref(),
            self.provider_id.as_ref(),
            self.model_id.as_ref(),
            self.operation_id.as_ref(),
            self.batch_id.as_ref(),
            self.id.as_ref(),
        ] {
            if value.is_some_and(|value| {
                value.is_empty() || value.len() > 768 || value.chars().any(char::is_control)
            }) {
                return Err(bad("用量筛选值无效"));
            }
        }
        if self.cursor.as_ref().is_some_and(|(at, id)| {
            *at < 0 || id.is_empty() || id.len() > 256 || id.chars().any(char::is_control)
        }) {
            return Err(bad("cursor 无效"));
        }
        Ok(())
    }

    pub(crate) fn step(&self) -> i64 {
        let requested = match self.bucket.as_deref() {
            Some("hour") => 3600,
            Some("6h") => 21_600,
            Some("day") => 86_400,
            _ if self.to - self.from <= 2 * 86_400 => 3600,
            _ => 86_400,
        };
        let points = if self.max_points == 0 {
            731
        } else {
            self.max_points.min(MAX_POINTS)
        } as i64;
        let range = self.to - self.from;
        let required = (range + points - 1) / points;
        let initial = requested.max(((required + 3599) / 3600).max(1) * 3600);
        if points == 1 {
            return initial;
        }
        let offset = self.tz_offset_min * 60;
        let aligned_start = (self.from + offset).div_euclid(initial) * initial - offset;
        if (self.to - aligned_start + initial - 1) / initial <= points {
            initial
        } else {
            let required = (range + points - 2) / (points - 1);
            requested.max(((required + 3599) / 3600).max(1) * 3600)
        }
    }

    pub(crate) fn grid_start(&self) -> i64 {
        if self.max_points == 1 {
            return self.from;
        }
        let offset = self.tz_offset_min * 60;
        (self.from + offset).div_euclid(self.step()) * self.step() - offset
    }

    fn page_limit(&self) -> usize {
        if self.limit == 0 {
            25
        } else {
            self.limit.min(100)
        }
    }
}

pub(crate) fn parse(
    parameters: &HashMap<String, String>,
    now: i64,
) -> Result<UsageQuery, super::query::BadRequest> {
    let bad = |key: &str| super::query::BadRequest(format!("{key} 参数无效"));
    let integer = |key: &str, fallback: i64| {
        parameters.get(key).map_or(Ok(fallback), |value| {
            value.parse::<i64>().map_err(|_| bad(key))
        })
    };
    let string = |key: &str| {
        parameters
            .get(key)
            .filter(|value| !value.is_empty())
            .cloned()
    };
    let to = integer("to", now)?.min(now.saturating_add(60));
    let from = integer("from", to.saturating_sub(7 * 86_400))?;
    let limit = integer("limit", 25)?;
    let max_points = integer("max_points", 731)?;
    if limit < 1 || max_points < 1 {
        return Err(bad("limit/max_points"));
    }
    let purpose = string("purpose")
        .map(|value| {
            serde_json::from_value(serde_json::Value::String(value)).map_err(|_| bad("purpose"))
        })
        .transpose()?;
    let scene = string("scene")
        .map(|value| {
            serde_json::from_value(serde_json::Value::String(value)).map_err(|_| bad("scene"))
        })
        .transpose()?;
    let cursor = string("cursor")
        .map(|value| {
            let (at, id) = value.split_once('~').ok_or_else(|| bad("cursor"))?;
            Ok((
                at.parse::<i64>().map_err(|_| bad("cursor"))?,
                id.to_string(),
            ))
        })
        .transpose()?;
    let query = UsageQuery {
        from,
        to,
        bucket: string("bucket"),
        tz_offset_min: integer("tz_offset_min", 0)?,
        max_points: max_points as usize,
        limit: limit as usize,
        cursor,
        purpose,
        display_group: string("display_group"),
        scene,
        scope_ref: string("scope_ref"),
        memory_domain_ref: string("memory_domain_ref"),
        provider_id: string("provider_id"),
        model_id: string("model_id"),
        operation_id: string("operation_id"),
        batch_id: string("batch_id"),
        id: string("id"),
    };
    query.validate()?;
    Ok(query)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UsageTotals {
    pub attempts: u64,
    pub known_total_attempts: u64,
    pub unknown_total_attempts: u64,
    pub complete_split_attempts: u64,
    pub input_known_attempts: u64,
    pub output_known_attempts: u64,
    pub cache_known_attempts: u64,
    pub cache_write_known_attempts: u64,
    pub reasoning_known_attempts: u64,
    pub failed_attempts: u64,
    pub pending_attempts: u64,
    pub total_tokens: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub allocated_input_tokens: u64,
    pub allocated_output_tokens: u64,
    pub unallocated_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_input_tokens: u64,
    pub cache_read_matched_tokens: u64,
    pub overflow: bool,
}

impl UsageTotals {
    pub(crate) fn add(&mut self, other: &Self) {
        macro_rules! sum {
            ($($field:ident),+) => { $(
                match self.$field.checked_add(other.$field) {
                    Some(value) => self.$field = value,
                    None => { self.$field = u64::MAX; self.overflow = true; }
                }
            )+ };
        }
        sum!(
            attempts,
            known_total_attempts,
            unknown_total_attempts,
            complete_split_attempts,
            input_known_attempts,
            output_known_attempts,
            cache_known_attempts,
            cache_write_known_attempts,
            reasoning_known_attempts,
            failed_attempts,
            pending_attempts,
            total_tokens,
            input_tokens,
            output_tokens,
            allocated_input_tokens,
            allocated_output_tokens,
            unallocated_tokens,
            cache_read_tokens,
            cache_write_tokens,
            reasoning_tokens,
            cache_input_tokens,
            cache_read_matched_tokens
        );
        self.overflow |= other.overflow;
    }

    fn one(usage: &NormalizedUsage, outcome: Option<Outcome>) -> Self {
        let cache_matched = usage.cache_read_tokens.zip(usage.input_tokens);
        Self {
            attempts: 1,
            known_total_attempts: u64::from(usage.total_tokens.is_some()),
            unknown_total_attempts: u64::from(usage.total_tokens.is_none()),
            complete_split_attempts: u64::from(
                usage.input_tokens.is_some()
                    && usage.output_tokens.is_some()
                    && usage.total_tokens.is_some(),
            ),
            input_known_attempts: u64::from(usage.input_tokens.is_some()),
            output_known_attempts: u64::from(usage.output_tokens.is_some()),
            cache_known_attempts: u64::from(cache_matched.is_some()),
            cache_write_known_attempts: u64::from(usage.cache_write_tokens.is_some()),
            reasoning_known_attempts: u64::from(usage.reasoning_tokens.is_some()),
            failed_attempts: u64::from(outcome.is_some_and(|value| value != Outcome::Success)),
            pending_attempts: u64::from(outcome.is_none()),
            total_tokens: usage.total_tokens.unwrap_or(0),
            input_tokens: usage.input_tokens.unwrap_or(0),
            output_tokens: usage.output_tokens.unwrap_or(0),
            allocated_input_tokens: usage
                .total_tokens
                .map_or(0, |_| usage.input_tokens.unwrap_or(0)),
            allocated_output_tokens: usage
                .total_tokens
                .map_or(0, |_| usage.output_tokens.unwrap_or(0)),
            unallocated_tokens: usage.unallocated_tokens().unwrap_or(0),
            cache_read_tokens: usage.cache_read_tokens.unwrap_or(0),
            cache_write_tokens: usage.cache_write_tokens.unwrap_or(0),
            reasoning_tokens: usage.reasoning_tokens.unwrap_or(0),
            cache_input_tokens: cache_matched.map_or(0, |(_, input)| input),
            cache_read_matched_tokens: cache_matched.map_or(0, |(cached, _)| cached),
            overflow: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UsageBucket {
    pub at: i64,
    pub totals: UsageTotals,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UsageGroup {
    pub key: String,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub totals: UsageTotals,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UsageCoverage {
    pub recording_since: Option<i64>,
    pub retained_from: Option<i64>,
    pub pruned_before: Option<i64>,
    pub loss_count: u64,
    pub loss_from: Option<i64>,
    pub loss_to: Option<i64>,
    pub interrupted_at: Option<i64>,
    pub partial: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ActivityCountBasis {
    PerNode,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UsageSummary {
    pub version: u32,
    pub node: String,
    pub query: UsageQuery,
    pub step: i64,
    pub totals: UsageTotals,
    pub operation_count: u64,
    pub batch_count: u64,
    pub activity_count_basis: ActivityCountBasis,
    pub buckets: Vec<UsageBucket>,
    pub purposes: Vec<UsageGroup>,
    pub models: Vec<UsageGroup>,
    pub scenes: Vec<UsageGroup>,
    pub groups_truncated: bool,
    pub coverage: UsageCoverage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UsageRequest {
    pub attempt_id: String,
    pub node: String,
    pub started: AttemptStarted,
    pub finished_at: Option<u64>,
    pub elapsed_ms: Option<u64>,
    pub outcome: Option<Outcome>,
    pub http_status: Option<u16>,
    pub reported_model: Option<String>,
    pub usage: NormalizedUsage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UsageRequests {
    pub version: u32,
    pub node: String,
    pub query: UsageQuery,
    pub items: Vec<UsageRequest>,
    pub next_cursor: Option<(i64, String)>,
    pub more: bool,
    pub coverage: UsageCoverage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UsageContextDetail {
    pub version: u32,
    pub node: String,
    pub query: UsageQuery,
    pub request: Option<UsageRequest>,
    pub operation: Vec<UsageRequest>,
    pub more: bool,
    pub coverage: UsageCoverage,
}

fn enum_text(value: &impl Serialize) -> rusqlite::Result<String> {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .ok_or(rusqlite::Error::InvalidQuery)
}

fn decode_json<T: serde::de::DeserializeOwned>(
    value: String,
    column: usize,
) -> rusqlite::Result<T> {
    serde_json::from_str(&value).map_err(|error| {
        rusqlite::Error::FromSqlConversionFailure(
            column,
            rusqlite::types::Type::Text,
            Box::new(error),
        )
    })
}

fn request_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<UsageRequest> {
    let outcome: Option<String> = row.get(5)?;
    Ok(UsageRequest {
        attempt_id: row.get(0)?,
        node: row.get(1)?,
        started: decode_json(row.get(2)?, 2)?,
        finished_at: row.get(3)?,
        elapsed_ms: row.get(4)?,
        outcome: outcome
            .map(|value| decode_json(format!("\"{value}\""), 5))
            .transpose()?,
        http_status: row.get(6)?,
        reported_model: row.get(7)?,
        usage: decode_json(row.get(8)?, 8)?,
    })
}

fn filter(query: &UsageQuery, cursor: bool) -> rusqlite::Result<(String, Vec<SqlValue>)> {
    query
        .validate()
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    let mut sql = "started_at>=? AND started_at<?".to_string();
    let mut values = vec![SqlValue::Integer(query.from), SqlValue::Integer(query.to)];
    for (column, value) in [
        (
            "purpose",
            query.purpose.as_ref().map(enum_text).transpose()?,
        ),
        ("scene", query.scene.as_ref().map(enum_text).transpose()?),
        ("scope_ref", query.scope_ref.clone()),
        ("memory_domain_ref", query.memory_domain_ref.clone()),
        ("provider_id", query.provider_id.clone()),
        ("model_id", query.model_id.clone()),
        ("operation_id", query.operation_id.clone()),
        ("batch_id", query.batch_id.clone()),
    ] {
        if let Some(value) = value {
            sql.push_str(&format!(" AND {column}=?"));
            values.push(SqlValue::Text(value));
        }
    }
    if let Some(group) = query.display_group.as_deref() {
        match group {
            "chat" => sql.push_str(" AND purpose='reply' AND scene<>'bili_room'"),
            "danmaku" => sql.push_str(" AND purpose='reply' AND scene='bili_room'"),
            _ => {
                sql.push_str(" AND purpose=?");
                values.push(SqlValue::Text(group.to_string()));
            }
        }
    }
    if cursor {
        if let Some((at, id)) = &query.cursor {
            sql.push_str(" AND (started_at<? OR (started_at=? AND attempt_id<?))");
            values.extend([
                SqlValue::Integer(*at),
                SqlValue::Integer(*at),
                SqlValue::Text(id.clone()),
            ]);
        }
    }
    Ok((sql, values))
}

pub(crate) fn coverage(conn: &Connection, query: &UsageQuery) -> rusqlite::Result<UsageCoverage> {
    let mut result = conn.query_row(
        "SELECT recording_since,prune_at,loss_count,loss_from,loss_to,interrupted_at FROM ai_usage_state WHERE id=1",
        [], |row| Ok(UsageCoverage {
            recording_since: row.get(0)?, pruned_before: row.get(1)?, loss_count: row.get(2)?,
            loss_from: row.get(3)?, loss_to: row.get(4)?, interrupted_at: row.get(5)?,
            ..UsageCoverage::default()
        }),
    ).optional()?.unwrap_or_default();
    result.retained_from =
        conn.query_row("SELECT min(started_at) FROM ai_attempts", [], |row| {
            row.get(0)
        })?;
    let lost = result
        .loss_from
        .zip(result.loss_to)
        .is_some_and(|(from, to)| from < query.to && to >= query.from);
    result.partial = result.recording_since.is_none_or(|at| at > query.from)
        || result.pruned_before.is_some_and(|at| at >= query.from)
        || lost;
    Ok(result)
}

fn groups(rows: BTreeMap<String, UsageGroup>) -> Vec<UsageGroup> {
    let mut rows: Vec<_> = rows.into_values().collect();
    rows.sort_by(|left, right| {
        right
            .totals
            .total_tokens
            .cmp(&left.totals.total_tokens)
            .then_with(|| left.key.cmp(&right.key))
    });
    rows
}

fn add_group(
    rows: &mut BTreeMap<String, UsageGroup>,
    key: String,
    pair: Option<(&str, &str)>,
    totals: &UsageTotals,
) -> bool {
    let truncated = !rows.contains_key(&key) && rows.len() >= MAX_GROUPS - 1;
    let key = if truncated {
        "other_models".to_string()
    } else {
        key
    };
    let entry = rows.entry(key.clone()).or_insert_with(|| UsageGroup {
        key,
        provider_id: if truncated {
            None
        } else {
            pair.map(|(provider, _)| provider.to_string())
        },
        model_id: if truncated {
            None
        } else {
            pair.map(|(_, model)| model.to_string())
        },
        totals: UsageTotals::default(),
    });
    entry.totals.add(totals);
    truncated
}

pub(crate) fn summary(
    conn: &Connection,
    node: &str,
    query: &UsageQuery,
) -> rusqlite::Result<UsageSummary> {
    let _snapshot = conn
        .is_autocommit()
        .then(|| conn.unchecked_transaction())
        .transpose()?;
    let (filter, values) = filter(query, false)?;
    let mut statement = conn.prepare(&format!(
        "SELECT started_at,purpose,scene,provider_id,model_id,outcome,input_tokens,output_tokens,total_tokens,cache_read_tokens,cache_write_tokens,reasoning_tokens FROM ai_attempts WHERE {filter} ORDER BY started_at DESC,attempt_id DESC"
    ))?;
    let mut rows = statement.query(params_from_iter(&values))?;
    let mut totals = UsageTotals::default();
    let mut buckets: BTreeMap<i64, UsageTotals> = BTreeMap::new();
    let mut purposes = BTreeMap::new();
    let mut models = BTreeMap::new();
    let mut scenes = BTreeMap::new();
    let mut groups_truncated = false;
    let step = query.step();
    let start = query.grid_start();
    while let Some(row) = rows.next()? {
        let at: i64 = row.get(0)?;
        let purpose: String = row.get(1)?;
        let scene: String = row.get(2)?;
        let provider: String = row.get(3)?;
        let model: String = row.get(4)?;
        let outcome: Option<String> = row.get(5)?;
        let outcome = outcome
            .map(|value| decode_json::<Outcome>(format!("\"{value}\""), 5))
            .transpose()?;
        let usage = NormalizedUsage {
            input_tokens: row.get(6)?,
            output_tokens: row.get(7)?,
            total_tokens: row.get(8)?,
            cache_read_tokens: row.get(9)?,
            cache_write_tokens: row.get(10)?,
            reasoning_tokens: row.get(11)?,
            ..NormalizedUsage::default()
        };
        let item = UsageTotals::one(&usage, outcome);
        totals.add(&item);
        buckets
            .entry(start + (at - start).div_euclid(step) * step)
            .or_default()
            .add(&item);
        let display = if purpose == "reply" {
            if scene == "bili_room" {
                "danmaku"
            } else {
                "chat"
            }
        } else {
            &purpose
        };
        add_group(&mut purposes, display.to_string(), None, &item);
        add_group(&mut scenes, scene, None, &item);
        let pair_key = serde_json::to_string(&[&provider, &model])
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        groups_truncated |= add_group(&mut models, pair_key, Some((&provider, &model)), &item);
    }
    let bucket_count = (query.to - start + step - 1) / step;
    let buckets = (0..bucket_count)
        .map(|index| {
            let at = start + index * step;
            UsageBucket {
                at,
                totals: buckets.remove(&at).unwrap_or_default(),
            }
        })
        .collect();
    let (operation_count, batch_count) = conn.query_row(
        &format!("SELECT count(DISTINCT nullif(operation_id,'')),count(DISTINCT nullif(batch_id,'')) FROM ai_attempts WHERE {filter}"),
        params_from_iter(values),
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    Ok(UsageSummary {
        version: VERSION,
        node: node.to_string(),
        query: query.clone(),
        step,
        totals,
        operation_count,
        batch_count,
        activity_count_basis: ActivityCountBasis::PerNode,
        buckets,
        purposes: groups(purposes),
        models: groups(models),
        scenes: groups(scenes),
        groups_truncated,
        coverage: coverage(conn, query)?,
    })
}

pub(crate) fn requests(
    conn: &Connection,
    node: &str,
    query: &UsageQuery,
) -> rusqlite::Result<UsageRequests> {
    let _snapshot = conn
        .is_autocommit()
        .then(|| conn.unchecked_transaction())
        .transpose()?;
    let (filter, mut values) = filter(query, true)?;
    values.push(SqlValue::Integer((query.page_limit() + 1) as i64));
    let mut statement = conn.prepare(&format!("SELECT {COLUMNS} FROM ai_attempts WHERE {filter} ORDER BY started_at DESC,attempt_id DESC LIMIT ?"))?;
    let mut items = statement
        .query_map(params_from_iter(values), request_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let more = items.len() > query.page_limit();
    items.truncate(query.page_limit());
    let next_cursor = if more {
        items
            .last()
            .map(|row| (row.started.started_at as i64, row.attempt_id.clone()))
    } else {
        None
    };
    Ok(UsageRequests {
        version: VERSION,
        node: node.to_string(),
        query: query.clone(),
        items,
        next_cursor,
        more,
        coverage: coverage(conn, query)?,
    })
}

pub(crate) fn context(
    conn: &Connection,
    node: &str,
    query: &UsageQuery,
    id: &str,
) -> rusqlite::Result<UsageContextDetail> {
    let _snapshot = conn
        .is_autocommit()
        .then(|| conn.unchecked_transaction())
        .transpose()?;
    let (predicate, mut values) = filter(query, false)?;
    values.push(SqlValue::Text(id.to_string()));
    let request = conn
        .query_row(
            &format!("SELECT {COLUMNS} FROM ai_attempts WHERE {predicate} AND attempt_id=?"),
            params_from_iter(values),
            request_row,
        )
        .optional()?;
    let mut operation = Vec::new();
    let mut more = false;
    if let Some(selected) = &request {
        let mut operation_query = query.clone();
        operation_query.purpose = None;
        operation_query.display_group = None;
        operation_query.provider_id = None;
        operation_query.model_id = None;
        operation_query.operation_id = Some(selected.started.attribution.operation_id.clone());
        operation_query.cursor = None;
        let (filter, mut values) = filter(&operation_query, false)?;
        values.push(SqlValue::Integer(101));
        let mut statement = conn.prepare(&format!("SELECT {COLUMNS} FROM ai_attempts WHERE {filter} ORDER BY started_at,sequence,attempt_id LIMIT ?"))?;
        operation = statement
            .query_map(params_from_iter(values), request_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        more = operation.len() > 100;
        operation.truncate(100);
    }
    Ok(UsageContextDetail {
        version: VERSION,
        node: node.to_string(),
        query: query.clone(),
        request,
        operation,
        more,
        coverage: coverage(conn, query)?,
    })
}
