//! Read API queries (design §9). Every function reads one node's DB and
//! returns mergeable parts; `merge_*` combine nodes for `scope=cluster`.
//!
//! Caller-supplied values are always bound. Table, column and metric names are
//! interpolated from internal constants or the allowlisted `METRICS` ids (see
//! `stats`), never from request text — keep it that way when adding a query.

use super::event::{metric_id, EndReason, METRICS};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const DAY: i64 = 86_400;
pub(crate) const MAX_POINTS: usize = 2000;
pub(crate) const MAX_RANGE_DAYS: u64 = 730;
/// Upper bound on the returned spectrum length. Hitting it used to stop the
/// series silently while `kpis` still totalled the whole range; the response now
/// carries `buckets_truncated` so a caller can tell a short series from a
/// truncated one.
pub(crate) const MAX_BUCKETS: usize = 731;
const DEFAULT_POINTS: usize = 1000;

/// Half-open overlap between a relay session and the queried window.
///
/// `?1` is `from`, `?2` is `to`, `?3` is `now`; a row without `ended_at` counts
/// as still running at `now`. The list, KPI and calendar paths share this one
/// clause: they used to spell it four ways with `>` and `>=` mixed, so a
/// session starting exactly at `from` could appear in the KPIs but not in the
/// list (and vice versa).
const SESSION_OVERLAP: &str = "started_at<?2 AND coalesce(ended_at, ?3)>?1";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Query {
    pub from: i64,
    pub to: i64,
    #[serde(default)]
    pub bucket: Option<String>,
    #[serde(default)]
    pub tz_offset_min: i64,
    #[serde(default)]
    pub calendar: bool,
    #[serde(default)]
    pub channel: Option<String>,
    #[serde(default)]
    pub platform: Option<String>,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub limit: usize,
    #[serde(default)]
    pub cursor: Option<(i64, String)>,
    #[serde(default)]
    pub kinds: Vec<String>,
    #[serde(default)]
    pub severities: Vec<String>,
    /// Event groups (`group=a,b`), already reduced to the tokens this build
    /// knows. Not serialized when empty, so a peer on the previous build still
    /// decodes an ordinary feed request (`Query` denies unknown fields).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub metrics: Vec<String>,
    /// Session ids of the chart. A channel segment inside one Bilibili live
    /// can be relayed by several sessions (interruptions, restarts), so the
    /// value is a comma list; `parse` normalises it.
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub max_points: usize,
    /// `raw` or `1m`, chosen once by the coordinating node.
    #[serde(default)]
    pub tier: Option<String>,
    /// Design §11: the requested range was cut to `rollup_days`. Set by
    /// `parse` only; never sent to or read from a peer.
    #[serde(skip)]
    pub clamped_to_days: Option<u64>,
    /// Node-local read limits must not change the coordinator's chart grid,
    /// summary buckets or the preceding comparison period.
    #[serde(skip)]
    pub query_from: Option<i64>,
    #[serde(skip)]
    pub retained_from: Option<i64>,
    /// First complete minute covered by raw retention on this node. Older
    /// intervals use rollups, even when the coordinator requested raw data.
    #[serde(skip)]
    pub raw_from: Option<i64>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct BadRequest(pub String);

fn int(params: &HashMap<String, String>, key: &str) -> Result<Option<i64>, BadRequest> {
    match params.get(key).map(|v| v.trim()).filter(|v| !v.is_empty()) {
        None => Ok(None),
        Some(v) => v
            .parse::<i64>()
            .map(Some)
            .map_err(|_| BadRequest(format!("{key} 参数无效"))),
    }
}

fn list(params: &HashMap<String, String>, key: &str) -> Vec<String> {
    params
        .get(key)
        .map(|v| {
            v.split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// The event feed's groups (`group=a,b`), see `group_matches`. Unknown tokens
/// are dropped: a typo narrows nothing instead of emptying the feed or failing
/// the request.
const EVENT_GROUPS: [&str; 5] = ["anomaly", "normal", "bili", "conn", "infra"];

fn group_list(params: &HashMap<String, String>) -> Vec<String> {
    let mut groups: Vec<String> = Vec::new();
    for group in list(params, "group") {
        if EVENT_GROUPS.contains(&group.as_str()) && !groups.contains(&group) {
            groups.push(group);
        }
    }
    groups
}

pub(crate) fn encode_cursor(at: i64, eid: &str) -> String {
    format!("{at}~{eid}")
}

fn decode_cursor(raw: &str) -> Option<(i64, String)> {
    let (at, eid) = raw.split_once('~')?;
    let at = at.parse().ok()?;
    (!eid.is_empty() && eid.len() <= 200).then(|| (at, eid.to_string()))
}

/// Validates and clamps the common params. `rollup_days` bounds the range.
pub(crate) fn parse(
    params: &HashMap<String, String>,
    now: i64,
    rollup_days: u64,
    default_limit: usize,
) -> Result<Query, BadRequest> {
    let to = int(params, "to")?
        .unwrap_or(now)
        .min(now.saturating_add(60));
    let mut from = int(params, "from")?.unwrap_or(to.saturating_sub(DAY));
    if from >= to {
        return Err(BadRequest("from 必须早于 to".into()));
    }
    let days = rollup_days.clamp(1, MAX_RANGE_DAYS);
    let floor = to.saturating_sub(days as i64 * DAY);
    let clamped_to_days = (from < floor).then_some(rollup_days.max(1));
    from = from.max(floor);
    let tz_offset_min = int(params, "tz_offset_min")?.unwrap_or(0);
    if !(-720..=840).contains(&tz_offset_min) {
        return Err(BadRequest("tz_offset_min 超出范围".into()));
    }
    let bucket = params.get("bucket").filter(|b| !b.is_empty()).cloned();
    if let Some(b) = &bucket {
        if !matches!(b.as_str(), "hour" | "6h" | "day") {
            return Err(BadRequest("bucket 参数无效".into()));
        }
    }
    let platform = params.get("platform").filter(|p| !p.is_empty()).cloned();
    if let Some(p) = &platform {
        if !matches!(p.as_str(), "YT" | "TW" | "NC") {
            return Err(BadRequest("platform 参数无效".into()));
        }
    }
    let limit = int(params, "limit")?
        .map(|l| l.clamp(1, 500) as usize)
        .unwrap_or(default_limit);
    let cursor = match params.get("cursor").filter(|c| !c.is_empty()) {
        None => None,
        Some(raw) => Some(decode_cursor(raw).ok_or_else(|| BadRequest("cursor 无效".into()))?),
    };
    let metrics = list(params, "metrics");
    if let Some(bad) = metrics.iter().find(|m| metric_id(m).is_none()) {
        return Err(BadRequest(format!(
            "未知指标 {}",
            crate::logging::safe_text(bad, 20)
        )));
    }
    let max_points = int(params, "max_points")?
        .map(|p| p.clamp(2, MAX_POINTS as i64) as usize)
        .unwrap_or(DEFAULT_POINTS);
    let text = |key: &str| {
        params
            .get(key)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty() && v.len() <= 200)
    };
    let ids = |key: &str| {
        params
            .get(key)
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty() && v.len() <= 800)
    };
    Ok(Query {
        from,
        to,
        bucket,
        tz_offset_min,
        calendar: params.get("calendar").is_some_and(|v| v == "1"),
        channel: text("channel"),
        platform,
        id: id_list(&ids("id")),
        limit,
        cursor,
        kinds: list(params, "kind"),
        severities: list(params, "severity"),
        groups: group_list(params),
        subject: text("subject"),
        metrics,
        session: id_list(&ids("session")),
        max_points,
        tier: None,
        clamped_to_days,
        query_from: None,
        retained_from: None,
        raw_from: None,
    })
}

/// Design §11 (e3797697): a peer whose own `rollup_days` is smaller than the
/// coordinator's cuts the range to it and reports how far it clamped.
pub(crate) fn clamp_peer(q: &mut Query, rollup_days: u64) -> Option<u64> {
    let days = rollup_days.clamp(1, MAX_RANGE_DAYS);
    let floor = q.to.saturating_sub(days as i64 * DAY);
    q.query_from.get_or_insert(q.from);
    q.retained_from = Some(floor);
    (q.from < floor).then(|| {
        q.from = floor;
        days
    })
}

/// `id` and `session` both take a comma list of session ids: a channel
/// segment inside one Bilibili live may be relayed by several sessions
/// (interruptions, restarts). Normalise so the SQL `json_each` lookup sees
/// exactly the ids, deduped and bounded.
fn id_list(raw: &Option<String>) -> Option<String> {
    let mut ids: Vec<&str> = Vec::new();
    for id in raw.as_deref()?.split(',') {
        let id = id.trim();
        if !id.is_empty() && !ids.contains(&id) && ids.len() < 32 {
            ids.push(id);
        }
    }
    (!ids.is_empty()).then(|| ids.join(","))
}

/// `json_each` needs a real JSON array, so a comma list becomes one before it
/// reaches SQL. Building it here keeps escaping in serde instead of SQL.
fn id_json(list: &str) -> String {
    serde_json::to_string(&list.split(',').collect::<Vec<_>>()).unwrap_or_else(|_| "[]".into())
}

/// Design §11: the signed peer route accepts only a query the coordinating
/// node could have built with `parse` (plus `tier`). Anything else is a 400
/// before the database is opened.
pub(crate) fn validate_peer(q: &Query, now: i64) -> Result<(), BadRequest> {
    let bad = |m: &str| Err(BadRequest(m.into()));
    if q.from >= q.to
        || q.to > now.saturating_add(600)
        || q.to
            .checked_sub(q.from)
            .is_none_or(|span| span > MAX_RANGE_DAYS as i64 * DAY)
    {
        return bad("range");
    }
    if !(-720..=840).contains(&q.tz_offset_min) {
        return bad("tz_offset_min");
    }
    if q.bucket
        .as_deref()
        .is_some_and(|b| !matches!(b, "hour" | "6h" | "day"))
    {
        return bad("bucket");
    }
    if q.platform
        .as_deref()
        .is_some_and(|p| !matches!(p, "YT" | "TW" | "NC"))
    {
        return bad("platform");
    }
    if q.tier
        .as_deref()
        .is_some_and(|t| !matches!(t, "raw" | "1m" | "5m" | "15m" | "1h"))
    {
        return bad("tier");
    }
    if !(1..=500).contains(&q.limit) || !(2..=MAX_POINTS).contains(&q.max_points) {
        return bad("limit");
    }
    if q.metrics.iter().any(|m| metric_id(m).is_none()) || q.metrics.len() > 32 {
        return bad("metrics");
    }
    if q.kinds.len() > 32 || q.severities.len() > 8 || q.groups.len() > 32 {
        return bad("filters");
    }
    let long = |v: &Option<String>| v.as_ref().is_some_and(|v| v.is_empty() || v.len() > 200);
    if long(&q.channel) || long(&q.subject) {
        return bad("text");
    }
    let long_ids = |v: &Option<String>| v.as_ref().is_some_and(|v| v.is_empty() || v.len() > 800);
    if long_ids(&q.id) {
        return bad("id");
    }
    if long_ids(&q.session) {
        return bad("session");
    }
    let long_list = |v: &[String]| v.iter().any(|s| s.is_empty() || s.len() > 200);
    if long_list(&q.kinds) || long_list(&q.severities) {
        return bad("filters");
    }
    let bad_cursor = |c: &Option<(i64, String)>| {
        c.as_ref()
            .is_some_and(|(_, eid)| eid.is_empty() || eid.len() > 200)
    };
    if bad_cursor(&q.cursor) {
        return bad("cursor");
    }
    Ok(())
}

/// Raw only if the whole range is inside raw retention and ≤ 3 days.
pub(crate) fn choose_tier(from: i64, to: i64, now: i64, raw_days: u64) -> &'static str {
    if to - from <= 3 * DAY && from >= now - raw_days as i64 * DAY {
        "raw"
    } else if from < now.saturating_sub(365 * DAY) {
        "1h"
    } else if from < now.saturating_sub(90 * DAY) {
        "15m"
    } else if from < now.saturating_sub(30 * DAY) {
        "5m"
    } else {
        "1m"
    }
}

// ---------------------------------------------------------------- sessions

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct BiliItem {
    pub state: String,
    pub watched: Option<i64>,
    #[serde(default)]
    pub watched_source: Option<String>,
    pub online_peak: Option<f64>,
    pub danmu: Option<i64>,
    pub add_fans: Option<i64>,
    pub new_fans_club: Option<i64>,
    pub max_online: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SessionItem {
    pub id: String,
    pub eid: String,
    pub node: String,
    pub platform: String,
    pub channel_id: String,
    pub channel_name: String,
    pub title: Option<String>,
    #[serde(default)]
    pub area_v2: Option<u64>,
    /// Resolved from areas.json at read time; absent when the id is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area_name: Option<String>,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub duration_secs: i64,
    pub end_reason: Option<String>,
    pub runs: i64,
    pub restarts: i64,
    pub failures: i64,
    pub stuck: i64,
    pub gaps: Vec<(i64, i64, String)>,
    pub median_bitrate_kbps: Option<f64>,
    #[serde(default)]
    pub median_bitrate_basis: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median_bitrate_unavailable: Option<String>,
    /// Public source broadcast id (YouTube video, Twitch stream, Niconico program).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    /// Audience 场次. `live:` plus a hash of the Bilibili live, otherwise
    /// `src:{platform}:{source_id}`, otherwise `session:{eid}`. Never the raw live key.
    #[serde(default)]
    pub broadcast_id: String,
    pub bili: Option<BiliItem>,
    /// PRD R5: this `bili_stopped` session was ended by a Bilibili 切断
    /// (a `bili.cut_off` event of the session). Derived at read time; absent
    /// (false) from an older peer, which then renders as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub end_cut_off: bool,
    /// PRD warning-stop: this `bili_stopped` session was ended by a Bilibili
    /// warning (a `bili.warning.stop` row within 600 s of the end) and not by
    /// a cut. Derived at read time; absent from an older peer, which then
    /// renders as before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub end_warning_stop: bool,
    /// The session's own reason: the cut-off detail when a cut wins, else the
    /// warning-stop detail. A generic stock fallback is never shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_detail: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct SessionsPage {
    pub items: Vec<SessionItem>,
    pub next_cursor: Option<String>,
    pub missing_nodes: Vec<super::MissingNode>,
    /// Peer-internal: this page was cut by `limit`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub more: bool,
}

struct Row {
    id: i64,
    eid: String,
    node: String,
    platform: String,
    channel_id: String,
    channel_name: String,
    title: Option<String>,
    started_at: i64,
    ended_at: Option<i64>,
    end_reason: Option<String>,
    runs: i64,
    failures: i64,
    stuck: i64,
    live_key: Option<String>,
    area_v2: Option<u64>,
    source_id: Option<String>,
}

const SESSION_COLS: &str = "id,eid,node,platform,channel_id,channel_name,title,started_at,ended_at,end_reason,runs,failures,stuck,live_key,area_v2,source_id";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    Ok(Row {
        id: r.get(0)?,
        eid: r.get(1)?,
        node: r.get(2)?,
        platform: r.get(3)?,
        channel_id: r.get(4)?,
        channel_name: r.get(5)?,
        title: r.get(6)?,
        started_at: r.get(7)?,
        ended_at: r.get(8)?,
        end_reason: r.get(9)?,
        runs: r.get(10)?,
        failures: r.get(11)?,
        stuck: r.get(12)?,
        live_key: r.get(13)?,
        area_v2: r.get(14)?,
        source_id: r.get(15)?,
    })
}

fn broadcast_id(
    platform: &str,
    live_key: &Option<String>,
    source_id: &Option<String>,
    eid: &str,
) -> String {
    if let Some(key) = live_key.as_deref().filter(|key| !key.is_empty()) {
        return format!("live:{}", key_hash(key));
    }
    if let Some(id) = source_id.as_deref().filter(|id| !id.is_empty()) {
        let platform = match platform {
            "TW" | "NC" => platform,
            _ => "YT",
        };
        return format!("src:{platform}:{id}");
    }
    format!("session:{eid}")
}

struct RunRow {
    started_at: i64,
    ended_at: Option<i64>,
    success: Option<bool>,
    counted_failure: bool,
    diagnostic: Option<String>,
}

fn runs_of(conn: &Connection, session: i64) -> rusqlite::Result<Vec<RunRow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT started_at,ended_at,success,coalesce(counted_failure,0),diagnostic FROM runs WHERE session_id=?1 ORDER BY started_at,id",
    )?;
    let rows = stmt.query_map([session], |r| {
        Ok(RunRow {
            started_at: r.get(0)?,
            ended_at: r.get(1)?,
            success: r.get(2)?,
            counted_failure: r.get::<_, i64>(3)? != 0,
            diagnostic: r.get(4)?,
        })
    })?;
    rows.collect()
}

/// Every run of every relay session the window selects, in one pass.
///
/// `load_sessions` used to call [`runs_of`] once per row, which is an N+1 read
/// on the summary path. The subquery repeats the shared overlap clause, so the
/// run set is exactly the one the caller would have collected row by row, and
/// the ordering (`started_at, id`) matches `runs_of`.
///
/// A subquery rather than a join: the shared clause names `started_at` and
/// `ended_at` unqualified, and both `runs` and `sessions` carry those columns.
fn runs_for_range(
    conn: &Connection,
    from: i64,
    to: i64,
    now: i64,
) -> rusqlite::Result<HashMap<i64, Vec<RunRow>>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT r.session_id,r.started_at,r.ended_at,r.success,coalesce(r.counted_failure,0),r.diagnostic
         FROM runs r WHERE r.session_id IN (
             SELECT id FROM sessions WHERE pruned=0 AND {SESSION_OVERLAP}
         )
         ORDER BY r.session_id,r.started_at,r.id"
    ))?;
    let rows = stmt.query_map(params![from, to, now], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            RunRow {
                started_at: r.get(1)?,
                ended_at: r.get(2)?,
                success: r.get(3)?,
                counted_failure: r.get::<_, i64>(4)? != 0,
                diagnostic: r.get(5)?,
            },
        ))
    })?;
    let mut out: HashMap<i64, Vec<RunRow>> = HashMap::new();
    for row in rows {
        let (session_id, run) = row?;
        out.entry(session_id).or_default().push(run);
    }
    Ok(out)
}

/// Gaps between runs: after a counted failure → failed, else reconnecting.
fn gaps(runs: &[RunRow], session_end: Option<i64>) -> Vec<(i64, i64, String)> {
    let mut out = Vec::new();
    for (i, run) in runs.iter().enumerate() {
        let Some(end) = run.ended_at else { continue };
        let next = runs
            .get(i + 1)
            .map(|n| n.started_at)
            .or(if run.counted_failure {
                session_end
            } else {
                None
            });
        if let Some(next) = next {
            if next > end {
                let kind = if run.counted_failure {
                    "failed"
                } else {
                    "reconnecting"
                };
                out.push((end, next, kind.to_string()));
            }
        }
        if out.len() >= 50 {
            break;
        }
    }
    out
}

fn median_bitrate(
    conn: &Connection,
    session: i64,
    from: i64,
    to: i64,
    now: i64,
) -> rusqlite::Result<(Option<f64>, Option<&'static str>)> {
    let ranges = super::tiers::ranges(conn)?;
    let sample_floor =
        super::maintain::watermark(conn, "samples_pruned_before")?.unwrap_or(i64::MIN);
    if from < ranges[0].from || from < sample_floor {
        return Ok((None, None));
    }
    let raw_floor = super::maintain::watermark(conn, "raw_pruned_before")?
        .unwrap_or(i64::MIN)
        .max(now.saturating_sub(super::tiers::RAW_DAYS * DAY));
    let (sql, lower, basis) = if from >= raw_floor {
        (
            "SELECT b_sum/b_count FROM sample_frames WHERE session_id=?1 AND b_count>0 AND ts>=?2 AND ts<=?3",
            from,
            "raw_frames",
        )
    } else if to < ranges[0].to {
        (
            "SELECT sum/count FROM samples_1m WHERE metric=1 AND session_id=?1 AND count>0 AND bucket>=?2 AND bucket<=?3",
            from.div_euclid(60) * 60,
            "minute_means",
        )
    } else {
        return Ok((None, None));
    };
    let mut statement = conn.prepare_cached(sql)?;
    let mut values: Vec<f64> = statement
        .query_map(params![session, lower, to], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if values.iter().any(|value| !value.is_finite()) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    if values.is_empty() {
        return Ok((None, None));
    }
    let mid = values.len() / 2;
    let even = values.len().is_multiple_of(2);
    let (lower, middle, _) = values.select_nth_unstable_by(mid, f64::total_cmp);
    let median = if even {
        let previous = lower.iter().copied().max_by(f64::total_cmp).unwrap();
        previous / 2.0 + *middle / 2.0
    } else {
        *middle
    };
    Ok((Some(median.round()), Some(basis)))
}

fn online_peak(
    conn: &Connection,
    session: i64,
    from: i64,
    to: i64,
) -> rusqlite::Result<Option<f64>> {
    if super::maintain::watermark(conn, "samples_pruned_before")?.is_some_and(|floor| from < floor)
    {
        return Ok(None);
    }
    let query = Query {
        from,
        to,
        ..Default::default()
    };
    let mut peak: Option<f64> = None;
    for source in stats_sources(conn, &query, false)? {
        let value: Option<f64> = conn.query_row(
            &format!(
                "SELECT max(max) FROM {} WHERE metric=10 AND session_id=?1
                 AND {}>=?2 AND {}<?3 AND count>0",
                source.table, source.column, source.column,
            ),
            params![session, source.from, source.to],
            |row| row.get(0),
        )?;
        if let Some(value) = value {
            peak = Some(peak.map_or(value, |previous| previous.max(value)));
        }
    }
    Ok(peak)
}

#[derive(Default)]
struct OnlinePeak {
    value: Option<f64>,
    unavailable: Option<String>,
}

fn range_online_peaks(
    conn: &Connection,
    from: i64,
    to: i64,
    now: i64,
) -> rusqlite::Result<HashMap<i64, OnlinePeak>> {
    let mut peaks = HashMap::<i64, OnlinePeak>::new();
    if from >= to {
        return Ok(peaks);
    }
    let raw_floor = super::maintain::watermark(conn, "raw_pruned_before")?
        .unwrap_or(i64::MIN)
        .max(now.saturating_sub(super::tiers::RAW_DAYS * DAY))
        .max(super::tiers::ranges(conn)?[0].from);
    let query = Query {
        from,
        to,
        raw_from: Some(raw_floor),
        ..Default::default()
    };
    let sources = if from >= raw_floor {
        vec![StatsSource {
            table: "samples_raw",
            column: "ts",
            resolution: "raw",
            seconds: 10,
            from,
            to,
        }]
    } else {
        stats_sources(conn, &query, true)?
    };
    for source in sources {
        let StatsSource {
            table,
            column,
            seconds,
            ..
        } = source;
        let mut statement = conn.prepare_cached(&format!(
            "SELECT sample.session_id,max(sample.max),
               max(?7 AND ((sample.{column}<?4 AND session.started_at<?4)
                 OR (sample.{column}+?5>?6 AND coalesce(session.ended_at,?3)>?6)))
             FROM {table} sample JOIN sessions session ON session.id=sample.session_id
             WHERE sample.{column}>=?1 AND sample.{column}<?2 AND sample.metric=10
             AND sample.count>0 AND session.pruned=0
             AND session.started_at<?6 AND coalesce(session.ended_at,?3)>?4
             AND sample.{column}>=max(?4,session.started_at)-(max(?4,session.started_at)%?5+?5)%?5
             AND sample.{column}<min(?6,coalesce(session.ended_at,?3)+1)
             GROUP BY sample.session_id"
        ))?;
        let aggregate = column == "bucket";
        let interval = if aggregate { seconds } else { 1 };
        let rows = statement.query_map(
            params![source.from, source.to, now, from, interval, to, aggregate],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, f64>(1)?,
                    row.get::<_, bool>(2)?,
                ))
            },
        )?;
        for row in rows {
            let (session, value, clipped) = row?;
            let peak = peaks.entry(session).or_default();
            if clipped {
                peak.unavailable = Some("聚合桶跨越所选时间边界".into());
                peak.value = None;
            } else if peak.unavailable.is_none() {
                peak.value = Some(peak.value.map_or(value, |previous| previous.max(value)));
            }
        }
    }
    if let Some(floor) =
        super::maintain::watermark(conn, "samples_pruned_before")?.filter(|floor| *floor > from)
    {
        let mut statement = conn.prepare_cached(
            "SELECT id FROM sessions WHERE pruned=0 AND started_at<?2
             AND coalesce(ended_at,?3)>?1 AND started_at<?4",
        )?;
        let rows =
            statement.query_map(params![from, to, now, floor], |row| row.get::<_, i64>(0))?;
        for session in rows {
            peaks.insert(
                session?,
                OnlinePeak {
                    value: None,
                    unavailable: Some("采样保留范围不完整".into()),
                },
            );
        }
    }
    Ok(peaks)
}

#[cfg(test)]
#[path = "stat_precision_tests.rs"]
mod stat_precision_tests;

pub(crate) struct LiveRow {
    pub state: String,
    pub watched: Option<i64>,
    pub danmu: Option<i64>,
    pub add_fans: Option<i64>,
    pub new_fans_club: Option<i64>,
    pub max_online: Option<i64>,
}

pub(crate) fn live_row(conn: &Connection, key: &str) -> rusqlite::Result<Option<LiveRow>> {
    conn.query_row(
        "SELECT summary_phase,watched_count,danmu_num,add_fans,new_fans_club,max_online FROM bili_lives WHERE live_key=?1",
        [key],
        |r| {
            // The stored phase is the authority; this is the only place the
            // read-side vocabulary (`ok`, and `claimed` read as still pending)
            // survives, so `kpis` and the WebUI payload keep their values.
            let phase: String = r.get(0)?;
            Ok(LiveRow {
                state: match phase.as_str() {
                    "done" => "ok".into(),
                    "claimed" => "pending".into(),
                    other => other.to_string(),
                },
                watched: r.get(1)?,
                danmu: r.get(2)?,
                add_fans: r.get(3)?,
                new_fans_club: r.get(4)?,
                max_online: r.get(5)?,
            })
        },
    )
    .optional()
}

fn bili_item(conn: &Connection, row: &Row, now: i64) -> rusqlite::Result<BiliItem> {
    // The first minute bucket may begin before the session itself; session
    // identity makes it safe to include that whole bucket for this detail.
    let online_peak = online_peak(
        conn,
        row.id,
        row.started_at,
        row.ended_at.unwrap_or(now).saturating_add(1),
    )?;
    let mut item = BiliItem {
        state: if row.ended_at.is_none() {
            "pending"
        } else {
            "skipped"
        }
        .into(),
        online_peak,
        ..Default::default()
    };
    if let Some(key) = &row.live_key {
        match live_row(conn, key)? {
            Some(live) => {
                item.state = live.state.clone();
                // Totals only for a valid summary; NULL otherwise.
                if live.state == "ok" {
                    item.watched = live.watched;
                    item.watched_source = live.watched.map(|_| "summary".into());
                    item.danmu = live.danmu;
                    item.add_fans = live.add_fans;
                    item.new_fans_club = live.new_fans_club;
                    item.max_online = live.max_online;
                }
            }
            None => item.state = "pending".into(),
        }
    }
    if item.watched.is_none() {
        item.watched = watched_sample(conn, row.id)?.map(|(_, value)| value);
        item.watched_source = item.watched.map(|_| "sample".into());
    }
    Ok(item)
}

fn watched_sample(conn: &Connection, session: i64) -> rusqlite::Result<Option<(i64, i64)>> {
    conn.query_row("SELECT watched_at,watched_count FROM sessions WHERE id=?1 AND watched_at IS NOT NULL AND watched_count IS NOT NULL",
        [session],|r|Ok((r.get(0)?,r.get(1)?))).optional()
}

/// The session label for a cut-off `bili_stopped` session (PRD R5).
pub(crate) const CUT_OFF_END_LABEL: &str = "B站 切断直播";
/// The session label for a warning-stopped `bili_stopped` session.
pub(crate) const WARNING_STOP_END_LABEL: &str = "B站 违规警示 · 已自动停播";
/// How long before the end a `bili.warning.stop` row may still explain the
/// stop; an older warning belongs to an earlier moment of the stream.
pub(crate) const WARNING_STOP_WINDOW_SECS: i64 = 600;

/// A row detail that is a real Bilibili reason, never a stock fallback.
fn real_detail(detail: &str) -> bool {
    !detail.trim().is_empty() && !super::is_stock_detail(detail)
}

/// `(end_cut_off, end_warning_stop, end_detail)` for an ended
/// `bili_stopped` session. One read over the session's violation rows
/// (linked to it, or on its node within `[started_at, ended_at]`, because a
/// restart can desync the id): a cut wins; otherwise a `bili.warning.stop`
/// row within [`WARNING_STOP_WINDOW_SECS`] of the end marks the session.
/// `end_detail` is the latest real reason, preferring a labelled
/// 「违规原因（处罚结果）」 inside that row's 60 s window.
fn session_end_state(
    conn: &Connection,
    id: i64,
    node: &str,
    started_at: i64,
    ended_at: Option<i64>,
    end_reason: Option<&str>,
) -> rusqlite::Result<(bool, bool, Option<String>)> {
    let Some(ended_at) = ended_at else {
        return Ok((false, false, None));
    };
    if end_reason != Some(EndReason::BiliStopped.as_str()) {
        return Ok((false, false, None));
    }
    let mut stmt = conn.prepare_cached(
        "SELECT kind,at,detail FROM events
           WHERE kind IN ('bili.cut_off','bili.warning.stop')
             AND (session_id=?1 OR (node=?2 AND at>=?3 AND at<=?4))
         ORDER BY at DESC, id DESC",
    )?;
    let rows: Vec<(String, i64, String)> = stmt
        .query_map(params![id, node, started_at, ended_at], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut cut_rows = Vec::new();
    let mut stop_rows = Vec::new();
    for (kind, at, detail) in rows {
        if kind == "bili.cut_off" {
            cut_rows.push((at, detail));
        } else if at >= ended_at - WARNING_STOP_WINDOW_SECS {
            stop_rows.push((at, detail));
        }
    }
    if !cut_rows.is_empty() {
        return Ok((true, false, cut_off_detail(&cut_rows)));
    }
    // Same preference as a cut: a labelled reason beats a later mask title.
    Ok((false, !stop_rows.is_empty(), cut_off_detail(&stop_rows)))
}

/// The session's reason among its `bili.cut_off` rows (newest first): the
/// latest cut that has a real reason, and within that cut's window the
/// labelled 「违规原因（处罚结果）」 form over a plain `msg`, whatever order
/// the rows were written in (a restart can add a late plain CUT_OFF row).
///
/// Known limit (Clerk L3a, documented not fixed): a restart wipes the
/// writer's 60 s merge memory, so a plain `CUT_OFF` row arriving after the
/// restart can win over a `CUT_OFF_V2` row that was capped away or carried no
/// 处罚结果 row. The panel then shows the less detailed of two real texts —
/// never a stock fallback or another session's reason.
fn cut_off_detail(rows: &[(i64, String)]) -> Option<String> {
    let labelled = |d: &str| d.ends_with('）') && d.contains('（');
    let (latest_at, latest) = rows.iter().find(|(_, d)| real_detail(d))?;
    rows.iter()
        .filter(|(at, d)| {
            real_detail(d) && (latest_at - super::VIOLATION_WINDOW_SECS..=*latest_at).contains(at)
        })
        .find(|(_, d)| labelled(d))
        .map_or(Some(latest.clone()), |(_, d)| Some(d.clone()))
}

fn item(
    conn: &Connection,
    row: Row,
    now: i64,
    area_names: &BTreeMap<u64, String>,
) -> rusqlite::Result<SessionItem> {
    let runs = runs_of(conn, row.id)?;
    let (end_cut_off, end_warning_stop, end_detail) = session_end_state(
        conn,
        row.id,
        &row.node,
        row.started_at,
        row.ended_at,
        row.end_reason.as_deref(),
    )?;
    let bili = Some(bili_item(conn, &row, now)?);
    let broadcast_id = broadcast_id(&row.platform, &row.live_key, &row.source_id, &row.eid);
    let (median_bitrate_kbps, median_bitrate_basis) = median_bitrate(
        conn,
        row.id,
        row.started_at,
        row.ended_at.unwrap_or(now),
        now,
    )?;
    Ok(SessionItem {
        id: row.eid.clone(),
        gaps: gaps(&runs, row.ended_at),
        median_bitrate_kbps,
        median_bitrate_basis: median_bitrate_basis.map(str::to_string),
        median_bitrate_unavailable: median_bitrate_kbps
            .is_none()
            .then(|| "未保留完整细粒度采样".into()),
        duration_secs: (row.ended_at.unwrap_or(now) - row.started_at).max(0),
        end_reason: row
            .end_reason
            .filter(|_| row.ended_at.is_some())
            .map(|r| EndReason::parse(&r).map_or(r, |r| r.as_str().to_string())),
        restarts: (row.runs - 1).max(0),
        eid: row.eid,
        node: row.node,
        platform: row.platform,
        channel_id: row.channel_id,
        channel_name: row.channel_name,
        title: row.title,
        area_v2: row.area_v2,
        area_name: row.area_v2.and_then(|id| area_names.get(&id).cloned()),
        started_at: row.started_at,
        ended_at: row.ended_at,
        runs: row.runs,
        failures: row.failures,
        stuck: row.stuck,
        source_id: row.source_id,
        broadcast_id,
        bili,
        end_cut_off,
        end_warning_stop,
        end_detail,
    })
}

pub(crate) fn sessions(conn: &Connection, q: &Query, now: i64) -> rusqlite::Result<SessionsPage> {
    // Same dictionary as the share rows, so a session's 分区 name and the
    // ranking's label can never disagree.
    let area_names = crate::plugins::areas::display_area_names();
    if let Some(ids) = &q.id {
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {SESSION_COLS} FROM sessions
             WHERE pruned=0 AND eid IN (SELECT value FROM json_each(?1))"
        ))?;
        let rows = stmt
            .query_map([id_json(ids)], row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut items = Vec::new();
        for r in rows {
            items.push(item(conn, r, now, &area_names)?);
        }
        return Ok(SessionsPage {
            items,
            ..Default::default()
        });
    }
    let (cur_at, cur_eid) = q.cursor.clone().unwrap_or((i64::MAX, String::new()));
    let has_cursor = q.cursor.is_some();
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {SESSION_COLS} FROM sessions
         WHERE pruned=0 AND {SESSION_OVERLAP}
           AND (?4 IS NULL OR platform=?4) AND (?5 IS NULL OR channel_id=?5)
           AND (?7=0 OR started_at<?8 OR (started_at=?8 AND eid<?9))
         ORDER BY started_at DESC, eid DESC LIMIT ?6"
    ))?;
    let rows: Vec<Row> = stmt
        .query_map(
            params![
                q.from,
                q.to,
                now,
                q.platform,
                q.channel,
                (q.limit + 1) as i64,
                has_cursor as i64,
                cur_at,
                cur_eid
            ],
            row,
        )?
        .collect::<rusqlite::Result<_>>()?;
    let more = rows.len() > q.limit;
    let mut items = Vec::new();
    for r in rows.into_iter().take(q.limit) {
        items.push(item(conn, r, now, &area_names)?);
    }
    let next_cursor = more
        .then(|| items.last().map(|s| encode_cursor(s.started_at, &s.eid)))
        .flatten();
    Ok(SessionsPage {
        items,
        next_cursor,
        more,
        ..Default::default()
    })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct SessionBounds {
    pub id: String,
    pub node: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
}

pub(crate) fn session_bounds(conn: &Connection, q: &Query) -> rusqlite::Result<Vec<SessionBounds>> {
    let Some(ids) = q.id.as_deref() else {
        return Err(rusqlite::Error::InvalidQuery);
    };
    let mut statement = conn.prepare_cached(
        "SELECT eid,node,started_at,ended_at FROM sessions WHERE pruned=0
         AND eid IN (SELECT value FROM json_each(?1)) ORDER BY started_at,eid LIMIT 32",
    )?;
    let selected = statement.query_map([id_json(ids)], |row| {
        Ok(SessionBounds {
            id: row.get(0)?,
            node: row.get(1)?,
            started_at: row.get(2)?,
            ended_at: row.get(3)?,
        })
    })?;
    selected.collect()
}

/// Lists: union by eid, newest first, `limit` after the merge.
pub(crate) fn merge_sessions(pages: Vec<SessionsPage>, limit: usize) -> SessionsPage {
    let mut by_eid: BTreeMap<String, SessionItem> = BTreeMap::new();
    let mut more = false;
    for page in pages {
        more |= page.more;
        for item in page.items {
            by_eid.entry(item.eid.clone()).or_insert(item);
        }
    }
    let mut items: Vec<SessionItem> = by_eid.into_values().collect();
    items.sort_by(|a, b| (b.started_at, &b.eid).cmp(&(a.started_at, &a.eid)));
    more |= items.len() > limit;
    items.truncate(limit);
    let next_cursor = more
        .then(|| items.last().map(|s| encode_cursor(s.started_at, &s.eid)))
        .flatten();
    SessionsPage {
        items,
        next_cursor,
        ..Default::default()
    }
}

// ------------------------------------------------------------------ events

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct EventItem {
    pub id: String,
    pub eid: String,
    pub at: i64,
    pub node: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub title: String,
    pub detail: String,
    pub severity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<NotifyAttempt>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct NotifyAttempt {
    pub event_key: String,
    pub dedup_key: String,
    pub phase: String,
    pub mode: Option<String>,
    pub ok: bool,
    pub code: Option<i64>,
    pub trace_id: Option<String>,
    pub test: bool,
    pub suppressed: u32,
    pub undelivered: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct EventsPage {
    pub items: Vec<EventItem>,
    pub next_cursor: Option<String>,
    pub missing_nodes: Vec<super::MissingNode>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub more: bool,
}

pub(crate) fn end_reason_label(code: &str) -> &'static str {
    match code {
        "source_ended" => "正常结束（源已下播）",
        "bili_stopped" => "正常结束（B站 已下播）",
        "user_stop" => "正常结束（手动停止）",
        "intentional_restart" => "计划内重启",
        "cluster_handoff" => "节点交接（不计入）",
        "process_restart" => "异常退出（进程重启）",
        "aborted" => "异常退出（中断）",
        _ => "其他",
    }
}

/// Level of a derived `stream.ended` row (PRD R3.4). A B站 cut means a third
/// party ended the stream: that is a warning. A violation auto-stop is an
/// error. The abnormal exits keep the warning they always had; a planned or
/// normal end stays info.
pub(crate) fn end_event_level(code: &str, cut_off: bool, warning_stop: bool) -> &'static str {
    if cut_off {
        "warn"
    } else if warning_stop {
        "error"
    } else if matches!(code, "aborted" | "process_restart") {
        "warn"
    } else {
        "info"
    }
}

/// Exact kind or a dotted prefix: `stream` matches `stream.failed`, and
/// `stream.fail` matches nothing.
fn kind_is(prefix: &str, kind: &str) -> bool {
    kind == prefix
        || kind
            .strip_prefix(prefix)
            .is_some_and(|r| r.starts_with('.'))
}

fn kind_matches(kinds: &[String], kind: &str) -> bool {
    kinds.is_empty() || kinds.iter().any(|k| kind_is(k, kind))
}

fn event_source_matches(query: &Query, outcomes: &[(&str, &str)]) -> bool {
    outcomes.iter().any(|(kind, severity)| {
        kind_matches(&query.kinds, kind)
            && (query.severities.is_empty()
                || query
                    .severities
                    .iter()
                    .any(|requested| requested.as_str() == *severity))
    })
}

/// The feed's `group` filter, an OR over the named groups and an AND with
/// `kind`/`severity`. `anomaly`/`normal` read the row's level; `bili`, `conn`
/// and `infra` classify by kind. `bili` also claims the two B站 end reasons,
/// whose only trace on a derived `stream.ended` row is its detail label.
/// Unknown tokens narrow nothing, mirroring `group_list` when they arrive in a
/// peer's body.
#[cfg(test)]
fn group_matches(groups: &[String], e: &EventItem) -> bool {
    let mut known = false;
    for group in groups {
        let hit = match group.as_str() {
            "anomaly" => matches!(e.severity.as_str(), "warn" | "error"),
            "normal" => e.severity == "info",
            "bili" => {
                kind_is("bili", &e.kind)
                    || (e.kind == "stream.ended"
                        && (e.detail.ends_with(CUT_OFF_END_LABEL)
                            || e.detail.ends_with(WARNING_STOP_END_LABEL)))
            }
            "conn" => ["stream.failed", "stream.reconnecting", "ffmpeg"]
                .iter()
                .any(|k| kind_is(k, &e.kind)),
            "infra" => kind_is("cluster", &e.kind) || e.kind == "notify.sent",
            _ => continue,
        };
        known = true;
        if hit {
            return true;
        }
    }
    !known
}

const EVENT_PAGE_SELECT: &str = "
SELECT * FROM candidates
 WHERE at>=?1 AND at<=?2
   AND (?4 IS NULL OR at<?4 OR (at=?4 AND eid<?5 COLLATE BINARY))
   AND (json_array_length(?7)=0 OR severity IN (SELECT value FROM json_each(?7)))
   AND (json_array_length(?8)=0 OR EXISTS (
       SELECT 1 FROM json_each(?8) requested WHERE
          (requested.value='anomaly' AND severity IN ('warn','error'))
       OR (requested.value='normal' AND severity='info')
       OR (requested.value='bili' AND (kind='bili' OR instr(kind,'bili.')=1 OR bili_end))
       OR (requested.value='conn' AND (kind IN ('stream.failed','stream.reconnecting','ffmpeg')
           OR instr(kind,'stream.failed.')=1 OR instr(kind,'stream.reconnecting.')=1
           OR instr(kind,'ffmpeg.')=1))
       OR (requested.value='infra' AND (kind='cluster' OR instr(kind,'cluster.')=1
           OR kind='notify.sent'))))";

const EVENT_PAGE_ORDER: &str = "ORDER BY at DESC,eid COLLATE BINARY DESC LIMIT ?12";

fn event_branch(
    conn: &Connection,
    query: &Query,
    exact_kind: Option<&str>,
    source: &str,
    render: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<EventItem>,
) -> rusqlite::Result<Vec<EventItem>> {
    let groups: Vec<_> = query
        .groups
        .iter()
        .filter(|group| EVENT_GROUPS.contains(&group.as_str()))
        .collect();
    let kind_filter = if exact_kind.is_some() {
        "AND kind=?6"
    } else {
        ""
    };
    let mut statement = conn.prepare_cached(&format!(
        "{source} {EVENT_PAGE_SELECT} {kind_filter} {EVENT_PAGE_ORDER}"
    ))?;
    let rows = statement.query_map(
        params![
            query.from,
            query.to,
            query.subject,
            query.cursor.as_ref().map(|cursor| cursor.0),
            query.cursor.as_ref().map(|cursor| cursor.1.as_str()),
            exact_kind,
            serde_json::to_string(&query.severities).unwrap(),
            serde_json::to_string(&groups).unwrap(),
            CUT_OFF_END_LABEL,
            WARNING_STOP_END_LABEL,
            WARNING_STOP_WINDOW_SECS,
            (query.limit + 1) as i64,
            query
                .to
                .min(query.cursor.as_ref().map_or(query.to, |cursor| cursor.0)),
        ],
        render,
    )?;
    rows.collect()
}

/// The 转播结束 line keeps its fixed label at the end (the feed filter matches
/// that suffix) and names the session's real reason in front of it.
fn attach_end_reason(conn: &Connection, events: &mut [EventItem]) -> rusqlite::Result<()> {
    for event in events
        .iter_mut()
        .filter(|event| event.kind == "stream.ended")
    {
        let Some(eid) = event.session_id.as_deref() else {
            continue;
        };
        let Some((head, label)) = [WARNING_STOP_END_LABEL, CUT_OFF_END_LABEL]
            .into_iter()
            .find_map(|label| {
                let head = event.detail.strip_suffix(label)?.strip_suffix(" · ")?;
                Some((head, label))
            })
        else {
            continue;
        };
        let Some((id, node, started_at, ended_at, end_reason)) = conn
            .query_row(
                "SELECT id,node,started_at,ended_at,end_reason FROM sessions WHERE eid=?1",
                [eid],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, Option<i64>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .optional()?
        else {
            continue;
        };
        let Some(text) =
            session_end_state(conn, id, &node, started_at, ended_at, end_reason.as_deref())?
                .2
                .filter(|text| !text.is_empty())
        else {
            continue;
        };
        event.detail = format!("{head} · {text} · {label}");
    }
    Ok(())
}

fn event_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<EventItem> {
    Ok(EventItem {
        id: row.get(0)?,
        eid: row.get(0)?,
        at: row.get(1)?,
        node: row.get(2)?,
        kind: row.get(3)?,
        session_id: row.get(4)?,
        title: row.get(5)?,
        detail: row.get(6)?,
        severity: row.get(7)?,
        notify: None,
    })
}

fn stored_events(conn: &Connection, query: &Query) -> rusqlite::Result<Vec<EventItem>> {
    const SOURCE: &str = "WITH candidates AS (
            SELECT e.eid,e.at,e.node,e.kind,s.eid AS session_eid,e.title,e.detail,e.severity,
              (e.kind='stream.ended' AND (
                 substr(CAST(e.detail AS BLOB),-length(CAST(?9 AS BLOB)))=CAST(?9 AS BLOB)
                 OR substr(CAST(e.detail AS BLOB),-length(CAST(?10 AS BLOB)))=CAST(?10 AS BLOB)
              )) AS bili_end
            FROM events e LEFT JOIN sessions s ON s.id=e.session_id
            WHERE e.at>=?1 AND e.at<=?13 AND (?3 IS NULL OR e.subject=?3 COLLATE BINARY)
        )";
    if query.kinds.is_empty() {
        return event_branch(conn, query, None, SOURCE, event_row);
    }
    let mut next_kind =
        conn.prepare_cached("SELECT kind FROM events WHERE kind>?1 ORDER BY kind LIMIT 1")?;
    let mut previous = String::new();
    let mut candidates = Vec::new();
    while let Some(kind) = next_kind
        .query_row([&previous], |row| row.get::<_, String>(0))
        .optional()?
    {
        if kind_matches(&query.kinds, &kind) {
            candidates.extend(event_branch(conn, query, Some(&kind), SOURCE, event_row)?);
            if candidates.len() > query.limit + 1 {
                candidates.select_nth_unstable_by(query.limit, newest_event_first);
                candidates.truncate(query.limit + 1);
            }
        }
        previous = kind;
    }
    Ok(candidates)
}

fn event_candidates(conn: &Connection, query: &Query) -> rusqlite::Result<Vec<EventItem>> {
    let mut candidates = stored_events(conn, query)?;
    if event_source_matches(query, &[("stream.started", "info")]) {
        candidates.extend(event_branch(
            conn,
            query,
            None,
            "WITH candidates AS (
            SELECT s.eid||'/start' AS eid,s.started_at AS at,s.node,'stream.started' AS kind,
              s.eid AS session_eid,s.channel_name,coalesce(s.title,'') AS detail,
              'info' AS severity,0 AS bili_end
            FROM sessions s WHERE s.pruned=0 AND s.started_at>=?1 AND s.started_at<=?13
              AND (?3 IS NULL OR s.channel_id=?3 COLLATE BINARY OR s.node=?3 COLLATE BINARY)
        )",
            |row| {
                let mut event = event_row(row)?;
                event.title = format!("开始转播：{}", event.title);
                Ok(event)
            },
        )?);
    }
    if event_source_matches(
        query,
        &[
            ("stream.ended", "info"),
            ("stream.ended", "warn"),
            ("stream.ended", "error"),
        ],
    ) {
        candidates.extend(event_branch(
            conn,
            query,
            None,
            "WITH ended AS (
            SELECT s.eid,s.node,s.channel_name,s.started_at,s.ended_at,s.end_reason,
              CASE WHEN s.end_reason='bili_stopped' THEN EXISTS (
                SELECT 1 FROM events evidence WHERE evidence.kind='bili.cut_off'
                  AND (evidence.session_id=s.id OR (evidence.node=s.node
                    AND evidence.at>=s.started_at AND evidence.at<=s.ended_at))
              ) ELSE 0 END AS cut_off,
              CASE WHEN s.end_reason='bili_stopped' THEN EXISTS (
                SELECT 1 FROM events evidence WHERE evidence.kind='bili.warning.stop'
                  AND evidence.at>=s.ended_at-?11
                  AND (evidence.session_id=s.id OR (evidence.node=s.node
                    AND evidence.at>=s.started_at AND evidence.at<=s.ended_at))
              ) ELSE 0 END AS warning_stop
            FROM sessions s WHERE s.pruned=0 AND s.ended_at>=?1 AND s.ended_at<=?13
              AND (?3 IS NULL OR s.channel_id=?3 COLLATE BINARY OR s.node=?3 COLLATE BINARY)
        ), candidates AS (
            SELECT eid||'/end' AS eid,ended_at AS at,node,'stream.ended' AS kind,
              eid AS session_eid,channel_name,'' AS detail,
              CASE WHEN cut_off THEN 'warn' WHEN warning_stop THEN 'error'
                WHEN end_reason IN ('aborted','process_restart') THEN 'warn'
                ELSE 'info' END AS severity,
              (cut_off OR warning_stop) AS bili_end,started_at,end_reason,cut_off,warning_stop
            FROM ended
        )",
            |row| {
                let mut event = event_row(row)?;
                let started_at: i64 = row.get(9)?;
                let reason: Option<String> = row.get(10)?;
                let cut_off: bool = row.get(11)?;
                let warning_stop: bool = row.get(12)?;
                let label = if cut_off {
                    CUT_OFF_END_LABEL
                } else if warning_stop {
                    WARNING_STOP_END_LABEL
                } else {
                    end_reason_label(reason.as_deref().unwrap_or_default())
                };
                event.title = format!("转播结束：{}", event.title);
                event.severity =
                    end_event_level(reason.as_deref().unwrap_or_default(), cut_off, warning_stop)
                        .into();
                event.detail = format!(
                    "时长 {} 分钟 · {}",
                    (event.at - started_at).max(0) / 60,
                    label
                );
                Ok(event)
            },
        )?);
    }
    let failures = event_source_matches(query, &[("stream.failed", "error")]);
    let retries = event_source_matches(query, &[("stream.reconnecting", "warn")]);
    if failures || retries {
        let kind = match (failures, retries) {
            (true, false) => Some("stream.failed"),
            (false, true) => Some("stream.reconnecting"),
            _ => None,
        };
        candidates.extend(event_branch(
            conn,
            query,
            kind,
            "WITH candidates AS (
            SELECT s.eid||'/run'||(SELECT count(*) FROM runs earlier
                WHERE earlier.session_id=r.session_id
                  AND (earlier.started_at,earlier.id)<(r.started_at,r.id)) AS eid,
              r.ended_at AS at,s.node,
              CASE WHEN coalesce(r.counted_failure,0)<>0 THEN 'stream.failed'
                ELSE 'stream.reconnecting' END AS kind,
              s.eid AS session_eid,s.channel_name,coalesce(r.diagnostic,'ffmpeg 退出') AS detail,
              CASE WHEN coalesce(r.counted_failure,0)<>0 THEN 'error' ELSE 'warn' END AS severity,
              0 AS bili_end
            FROM runs r JOIN sessions s ON s.id=r.session_id
            WHERE s.pruned=0 AND r.ended_at>=?1 AND r.ended_at<=?13
              AND ((s.started_at>=?1 AND s.started_at<=?2)
                OR (s.ended_at>=?1 AND s.ended_at<=?2)
                OR (s.started_at<?1 AND (s.ended_at IS NULL OR s.ended_at>?2)))
              AND (?3 IS NULL OR s.channel_id=?3 COLLATE BINARY OR s.node=?3 COLLATE BINARY)
              AND (coalesce(r.counted_failure,0)<>0 OR EXISTS (
                SELECT 1 FROM runs later WHERE later.session_id=r.session_id
                  AND (later.started_at,later.id)>(r.started_at,r.id)))
        )",
            |row| {
                let mut event = event_row(row)?;
                event.title = if event.kind == "stream.failed" {
                    format!("转播失败：{}", event.title)
                } else {
                    format!("重新连接：{}", event.title)
                };
                Ok(event)
            },
        )?);
    }
    if query.subject.is_none()
        && event_source_matches(query, &[("notify.sent", "info"), ("notify.sent", "warn")])
    {
        candidates.extend(event_branch(
            conn,
            query,
            None,
            "WITH candidates AS (
                SELECT eid,at,node,event_key,ok,code,dedup_key,phase,mode,trace_id,test,
                  suppressed,undelivered,'notify.sent' AS kind,
                  CASE WHEN ok<>0 THEN 'info' ELSE 'warn' END AS severity,0 AS bili_end
                FROM notify_sends WHERE at>=?1 AND at<=?13
            )",
            |row| {
                let ok: bool = row.get(4)?;
                let code: Option<i64> = row.get(5)?;
                let key: String = row.get(3)?;
                Ok(EventItem {
                    id: row.get(0)?,
                    eid: row.get(0)?,
                    at: row.get(1)?,
                    node: row.get(2)?,
                    kind: "notify.sent".into(),
                    session_id: None,
                    title: if ok {
                        format!(
                            "QQ 通知已送达：{}",
                            crate::notify::labels::event_label(&key)
                        )
                    } else {
                        format!(
                            "QQ 通知未送达：{}（错误码 {}）",
                            crate::notify::labels::event_label(&key),
                            code.map_or("--".into(), |value| value.to_string())
                        )
                    },
                    detail: String::new(),
                    severity: if ok { "info" } else { "warn" }.into(),
                    notify: Some(NotifyAttempt {
                        event_key: key,
                        dedup_key: row.get(6)?,
                        phase: row.get(7)?,
                        mode: row.get(8)?,
                        ok,
                        code,
                        trace_id: row.get(9)?,
                        test: row.get(10)?,
                        suppressed: row.get(11)?,
                        undelivered: row.get(12)?,
                    }),
                })
            },
        )?);
    }
    suppress_paired_echoes(&mut candidates);
    Ok(candidates)
}

/// A mask title and a dialog title are one incident. Drop the generic echo
/// when its partner in the same minute is a labelled reason, or when both
/// are generic and this one is the older. A plain warning next to either stays.
fn suppress_paired_echoes(events: &mut Vec<EventItem>) {
    let violation =
        |kind: &str| matches!(kind, "bili.warning" | "bili.warning.stop" | "bili.cut_off");
    let generic = |detail: &str| super::is_stock_detail(detail) || detail == "当前直播间涉嫌违规";
    let labelled = |detail: &str| detail.ends_with('）') && detail.contains('（');
    let indexes: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| violation(&event.kind))
        .map(|(index, _)| index)
        .collect();
    if indexes.len() < 2 {
        return;
    }
    let mut remove = vec![false; events.len()];
    for &index in &indexes {
        let event = &events[index];
        if event.session_id.is_none() || !generic(&event.detail) {
            continue;
        }
        remove[index] = indexes.iter().any(|&other_index| {
            let other = &events[other_index];
            index != other_index
                && event.session_id == other.session_id
                && event.at.abs_diff(other.at) <= super::VIOLATION_WINDOW_SECS as u64
                && (labelled(&other.detail)
                    || generic(&other.detail)
                        && (other.at > event.at || other.at == event.at && other.eid < event.eid))
        });
    }
    let mut flags = remove.into_iter();
    events.retain(|_| !flags.next().unwrap());
}

pub(crate) fn events(conn: &Connection, q: &Query) -> rusqlite::Result<EventsPage> {
    let mut page = page_events(event_candidates(conn, q)?, q.limit);
    attach_end_reason(conn, &mut page.items)?;
    Ok(page)
}

#[cfg(test)]
#[path = "event_query_tests.rs"]
mod event_query_tests;

#[cfg(test)]
#[path = "query_cost_tests.rs"]
mod query_cost_tests;

fn newest_event_first(left: &EventItem, right: &EventItem) -> std::cmp::Ordering {
    (right.at, &right.eid).cmp(&(left.at, &left.eid))
}

fn page_events(mut all: Vec<EventItem>, limit: usize) -> EventsPage {
    all.sort_by(newest_event_first);
    all.dedup_by(|a, b| a.eid == b.eid);
    let more = all.len() > limit;
    all.truncate(limit);
    let next_cursor = more
        .then(|| all.last().map(|e| encode_cursor(e.at, &e.eid)))
        .flatten();
    EventsPage {
        items: all,
        next_cursor,
        more,
        ..Default::default()
    }
}

pub(crate) fn merge_events(pages: Vec<EventsPage>, limit: usize) -> EventsPage {
    let mut more = false;
    let mut all = Vec::new();
    for page in pages {
        more |= page.more;
        all.extend(page.items);
    }
    let mut merged = page_events(all, limit);
    if more && merged.next_cursor.is_none() {
        merged.next_cursor = merged.items.last().map(|e| encode_cursor(e.at, &e.eid));
    }
    merged.more = false;
    merged
}

// ------------------------------------------------------------------- stats

/// One bucket: (min, max, sum, count).
pub(crate) type Cell = (f64, f64, f64, i64);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct StatsParts {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub requested_from: i64,
    #[serde(default)]
    pub requested_to: i64,
    #[serde(default)]
    pub effective_from: i64,
    #[serde(default)]
    pub effective_to: i64,
    pub resolution: String,
    pub start: i64,
    pub step: i64,
    pub n: usize,
    /// metric → per bucket (min, max, sum, count).
    pub series: BTreeMap<String, Vec<Option<Cell>>>,
    #[serde(default)]
    pub partial_before: Option<i64>,
}

fn stats_resolution_seconds(resolution: &str) -> Option<i64> {
    if resolution == "raw" {
        Some(10)
    } else {
        super::tiers::TIERS
            .iter()
            .find(|tier| tier.resolution == resolution)
            .map(|tier| tier.seconds)
    }
}

fn stats_floor(timestamp: i64, seconds: i64) -> i64 {
    timestamp.saturating_sub(timestamp.rem_euclid(seconds))
}

fn stats_ceil(timestamp: i64, seconds: i64) -> i64 {
    let remainder = timestamp.rem_euclid(seconds);
    if remainder == 0 {
        timestamp
    } else {
        timestamp.saturating_add(seconds - remainder)
    }
}

fn stats_grid(from: i64, to: i64, tier: &str, max_points: usize) -> (i64, i64, usize) {
    let base = stats_resolution_seconds(tier).unwrap_or(60);
    let points = max_points.clamp(2, MAX_POINTS) as i64;
    let span = to.saturating_sub(from).max(1);
    let desired = span.saturating_add(points - 2) / (points - 1);
    let step = stats_ceil(desired.max(base), base);
    let start = stats_floor(from, step);
    let cells = to.saturating_sub(start).saturating_add(step - 1) / step;
    (start, step, cells.clamp(1, points) as usize)
}

pub(crate) fn stats_layout(from: i64, to: i64, tier: &str, max_points: usize) -> (i64, usize) {
    let (_, step, count) = stats_grid(from, to, tier, max_points);
    (step, count)
}

pub(crate) fn empty_stats(q: &Query, tier: &str) -> StatsParts {
    let requested_from = q.query_from.unwrap_or(q.from);
    let (step, n) = stats_layout(requested_from, q.to, tier, q.max_points);
    let start = stats_floor(requested_from, step);
    let metrics: Vec<String> = if q.metrics.is_empty() {
        super::event::METRICS
            .iter()
            .map(|(name, _)| name.to_string())
            .collect()
    } else {
        q.metrics.clone()
    };
    StatsParts {
        version: 2,
        requested_from,
        requested_to: q.to,
        effective_from: requested_from,
        effective_to: q.to,
        resolution: "raw".into(),
        start,
        step,
        n,
        series: metrics
            .into_iter()
            .map(|name| (name, vec![None; n]))
            .collect(),
        partial_before: None,
    }
}

fn stats_cell_valid(cell: &Cell) -> bool {
    cell.0.is_finite() && cell.1.is_finite() && cell.2.is_finite() && cell.0 <= cell.1 && cell.3 > 0
}

fn stats_part_valid(part: &StatsParts) -> bool {
    let Some(seconds) = stats_resolution_seconds(&part.resolution) else {
        return false;
    };
    let Some(grid_end) = part
        .step
        .checked_mul(part.n as i64)
        .and_then(|span| part.start.checked_add(span))
    else {
        return false;
    };
    let edge_seconds = if part.resolution == "raw" { 1 } else { seconds };
    part.version == 2
        && part.requested_from < part.requested_to
        && part.step > 0
        && part.step % seconds == 0
        && part.start.rem_euclid(part.step) == 0
        && (1..=MAX_POINTS).contains(&part.n)
        && part.start <= part.effective_from
        && part.effective_from <= part.requested_from
        && part.effective_to >= part.requested_to
        && part.effective_to <= grid_end
        && part.requested_from.saturating_sub(part.effective_from) < edge_seconds
        && part.effective_to.saturating_sub(part.requested_to) < edge_seconds
        && !part.series.is_empty()
        && part.series.iter().all(|(metric, cells)| {
            metric_id(metric).is_some()
                && cells.len() == part.n
                && cells.iter().flatten().all(stats_cell_valid)
        })
        && (part.resolution == "raw" || part.series.values().flatten().any(Option::is_some))
}

pub(crate) fn stats_matches_query(part: &StatsParts, query: &Query) -> bool {
    let tier = query.tier.as_deref().unwrap_or("raw");
    if stats_resolution_seconds(tier).is_none() || !stats_part_valid(part) {
        return false;
    }
    let expected = empty_stats(query, tier);
    part.requested_from == expected.requested_from
        && part.requested_to == expected.requested_to
        && part.start == expected.start
        && part.step == expected.step
        && part.n == expected.n
        && part.series.keys().eq(expected.series.keys())
}

struct StatsSource {
    table: &'static str,
    column: &'static str,
    resolution: &'static str,
    seconds: i64,
    from: i64,
    to: i64,
}

fn stats_sources(
    conn: &Connection,
    query: &Query,
    raw: bool,
) -> rusqlite::Result<Vec<StatsSource>> {
    let ranges = super::tiers::ranges(conn)?;
    let minute = ranges[0];
    let raw_boundary = if raw {
        let retained = super::maintain::watermark(conn, "raw_pruned_before")?
            .into_iter()
            .chain(query.raw_from)
            .max()
            .map(|timestamp| stats_ceil(timestamp, 60))
            .unwrap_or(i64::MIN);
        retained.max(minute.from).min(minute.to)
    } else {
        minute.to
    };
    let mut sources = Vec::with_capacity(5);
    for range in ranges {
        let upper = if range.tier.resolution == "1m" {
            range.to.min(raw_boundary)
        } else {
            range.to
        };
        let from = stats_floor(query.from, range.tier.seconds).max(range.from);
        let to = stats_ceil(query.to, range.tier.seconds).min(upper);
        if from < to {
            sources.push(StatsSource {
                table: range.tier.table,
                column: "bucket",
                resolution: range.tier.resolution,
                seconds: range.tier.seconds,
                from,
                to,
            });
        }
    }
    let from = query.from.max(raw_boundary);
    if from < query.to {
        sources.push(StatsSource {
            table: "samples_raw",
            column: "ts",
            resolution: "raw",
            seconds: 10,
            from,
            to: query.to,
        });
    }
    Ok(sources)
}

pub(crate) fn stats(
    conn: &Connection,
    q: &Query,
    tier: &str,
    node: Option<&str>,
) -> rusqlite::Result<StatsParts> {
    if stats_resolution_seconds(tier).is_none() || q.from >= q.to {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let snapshot = if conn.is_autocommit() {
        Some(conn.unchecked_transaction()?)
    } else {
        None
    };
    let mut out = empty_stats(q, tier);
    out.partial_before = super::maintain::watermark(conn, "samples_pruned_before")?;
    if q.session.is_some() {
        out.partial_before = out.partial_before.max(
            super::maintain::watermark(conn, "legacy_unattributed_before")?.filter(|v| *v > 0),
        );
    }
    let sources = stats_sources(conn, q, tier == "raw")?;
    // Scan each retained interval once and return only the requested chart
    // cells. Pulling every metric row across the SQLite boundary scales with
    // months of samples even when the caller asks for a thousand points.
    let metrics = out
        .series
        .keys()
        .filter_map(|name| metric_id(name))
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    if metrics.is_empty() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    for source in sources {
        let StatsSource {
            table,
            column,
            from,
            to,
            ..
        } = source;
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT metric,({column}-?5)/?6 AS slot,min(min),max(max),sum(sum),sum(count),
                    min({column}),max({column})
             FROM {table} WHERE metric IN ({metrics}) AND {column}>=?1 AND {column}<?2
             AND count>0 AND (?3 IS NULL OR node=?3)
             AND (?4 IS NULL OR session_id IN (
                   SELECT id FROM sessions WHERE pruned=0 AND eid IN (SELECT value FROM json_each(?4))
                 ))
             GROUP BY metric,slot"
        ))?;
        let rows = stmt.query_map(
            params![
                from,
                to,
                node,
                q.session.as_deref().map(id_json),
                out.start,
                out.step
            ],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, f64>(2)?,
                    r.get::<_, f64>(3)?,
                    r.get::<_, f64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, i64>(7)?,
                ))
            },
        )?;
        for row in rows {
            let (metric, slot, min, max, sum, count, first, last) = row?;
            if out.step % source.seconds != 0 || out.start.rem_euclid(source.seconds) != 0 {
                return Err(rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISMATCH),
                    Some(format!(
                        "统计指标精度为 {}，请求网格过细",
                        source.resolution
                    )),
                ));
            }
            let name = METRICS
                .iter()
                .find(|(_, id)| *id == metric)
                .map(|(name, _)| *name)
                .ok_or(rusqlite::Error::InvalidQuery)?;
            let col_data = out
                .series
                .get_mut(name)
                .ok_or(rusqlite::Error::InvalidQuery)?;
            let index = usize::try_from(slot).map_err(|_| rusqlite::Error::InvalidQuery)?;
            let target = col_data
                .get_mut(index)
                .ok_or(rusqlite::Error::InvalidQuery)?;
            let combined = match *target {
                None => (min, max, sum, count),
                Some((current_min, current_max, current_sum, current_count)) => (
                    current_min.min(min),
                    current_max.max(max),
                    current_sum + sum,
                    current_count
                        .checked_add(count)
                        .ok_or(rusqlite::Error::InvalidQuery)?,
                ),
            };
            if !stats_cell_valid(&combined) {
                return Err(rusqlite::Error::InvalidQuery);
            }
            *target = Some(combined);
            if source.seconds > stats_resolution_seconds(&out.resolution).unwrap_or(0) {
                out.resolution = source.resolution.into();
            }
            if column == "bucket" {
                out.effective_from = out.effective_from.min(first);
                out.effective_to = out.effective_to.max(last.saturating_add(source.seconds));
            }
        }
    }
    if !stats_part_valid(&out) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    if let Some(snapshot) = snapshot {
        snapshot.commit()?;
    }
    Ok(out)
}

pub(crate) fn merge_stats(parts: Vec<StatsParts>) -> Option<StatsParts> {
    if parts.iter().any(|part| !stats_part_valid(part)) {
        return None;
    }
    let mut iter = parts.into_iter();
    let mut out = iter.next()?;
    for p in iter {
        if p.step != out.step
            || p.start != out.start
            || p.n != out.n
            || p.requested_from != out.requested_from
            || p.requested_to != out.requested_to
            || !p.series.keys().eq(out.series.keys())
        {
            return None;
        }
        if stats_resolution_seconds(&p.resolution)? > stats_resolution_seconds(&out.resolution)? {
            out.resolution = p.resolution;
        }
        out.effective_from = out.effective_from.min(p.effective_from);
        out.effective_to = out.effective_to.max(p.effective_to);
        out.partial_before = out.partial_before.max(p.partial_before);
        for (name, col) in p.series {
            let mine = out.series.get_mut(&name)?;
            for (a, b) in mine.iter_mut().zip(col) {
                *a = match (*a, b) {
                    (None, x) | (x, None) => x,
                    (Some((a1, b1, c1, d1)), Some((a2, b2, c2, d2))) => {
                        let combined = (a1.min(a2), b1.max(b2), c1 + c2, d1.checked_add(d2)?);
                        if !stats_cell_valid(&combined) {
                            return None;
                        }
                        Some(combined)
                    }
                };
            }
        }
    }
    Some(out)
}

fn round2(v: f64) -> f64 {
    if v.abs() > f64::MAX / 100.0 {
        v
    } else {
        (v * 100.0).round() / 100.0
    }
}

/// uPlot column layout; gaps are null.
pub(crate) fn render_stats(parts: &StatsParts) -> serde_json::Value {
    let ts: Vec<i64> = (0..parts.n)
        .map(|i| parts.start + i as i64 * parts.step)
        .collect();
    let mut series = serde_json::Map::new();
    for (name, col) in &parts.series {
        let pick = |f: &dyn Fn(&Cell) -> f64| -> Vec<Option<f64>> {
            col.iter()
                .map(|c| c.as_ref().filter(|c| c.3 > 0).map(|c| round2(f(c))))
                .collect()
        };
        series.insert(
            name.clone(),
            serde_json::json!({
                "mean": pick(&|c| c.2 / c.3 as f64),
                "min": pick(&|c| c.0),
                "max": pick(&|c| c.1),
            }),
        );
    }
    serde_json::json!({
        "version": parts.version,
        "resolution": parts.resolution,
        "step": parts.step,
        "requested_range": {"from": parts.requested_from, "to": parts.requested_to},
        "effective_range": {"from": parts.effective_from, "to": parts.effective_to},
        "ts": ts,
        "series": series,
        "coverage": {"partial_before":parts.partial_before},
    })
}

#[cfg(test)]
#[path = "stat_tier_tests.rs"]
mod stat_tier_tests;

#[cfg(test)]
#[path = "tier_capacity_tests.rs"]
mod tier_capacity_tests;

// ----------------------------------------------------------------- summary

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct LiveTotals {
    pub watched: Option<i64>,
    /// `summary` or `sample` whenever `watched` is set.
    pub watched_source: Option<String>,
    #[serde(default)]
    pub watched_at: Option<i64>,
    pub danmu: Option<i64>,
    pub add_fans: Option<i64>,
    pub new_fans_club: Option<i64>,
    pub max_online: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct KpiParts {
    pub live_secs: i64,
    pub down_secs: i64,
    /// 开播场次: distinct broadcasts started in the range. See `broadcasts`.
    pub sessions: i64,
    /// Broadcast ids started in the range (`live:<hash>`, `src:<platform>:<id>`
    /// or `session:<eid>`). Carried across nodes so one broadcast relayed by
    /// two of them counts once, the same way `lives` dedupes its totals.
    #[serde(default)]
    pub broadcasts: BTreeSet<String>,
    #[serde(default)]
    pub clean_runs: i64,
    pub failures: i64,
    pub recover_sum: i64,
    pub recover_n: i64,
    pub notify_sent: i64,
    pub notify_failed: i64,
    pub online_peak: Option<f64>,
    #[serde(default)]
    pub online_peak_unavailable: Option<String>,
    /// Valid B站 summaries keyed by a short hash of the live key, so a live
    /// session relayed by two nodes counts once. The key itself never leaves.
    pub lives: BTreeMap<String, LiveTotals>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct BucketParts {
    pub start: i64,
    pub live_secs: BTreeMap<String, i64>,
    pub sessions: i64,
    /// Broadcasts started in this bucket, for cross-node dedupe of `sessions`.
    #[serde(default)]
    pub broadcasts: BTreeSet<String>,
    pub failures: i64,
    pub recover_sum: i64,
    pub recover_n: i64,
    pub notify_sent: i64,
    pub notify_failed: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct NodeParts {
    pub node_id: String,
    pub live_secs: i64,
    pub failures: i64,
    pub down_secs: i64,
    pub last_seen_at: Option<i64>,
    pub oldest_at: Option<i64>,
    #[serde(default)]
    pub node_observed_secs: Option<i64>,
    #[serde(default)]
    pub partial_before: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct NodeSegment {
    pub eid: String,
    pub observer: String,
    pub subject: String,
    pub state: String,
    pub reason: String,
    pub started_at: i64,
    pub last_seen_at: i64,
    pub ended_at: Option<i64>,
    pub initial: bool,
    pub minority: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct SummaryParts {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub source: Option<String>,
    pub buckets: Vec<BucketParts>,
    /// True when the spectrum stopped at [`MAX_BUCKETS`] before covering the
    /// requested range; `kpis` still totals the whole range.
    #[serde(default)]
    pub buckets_truncated: bool,
    pub kpis: KpiParts,
    pub prev_kpis: KpiParts,
    #[serde(default)]
    pub prev_available: bool,
    pub calendar: Vec<(i64, i64, i64)>,
    pub clean: i64,
    pub planned: i64,
    pub reasons: BTreeMap<String, i64>,
    pub per_node: Vec<NodeParts>,
    #[serde(default)]
    pub node_segments: Vec<NodeSegment>,
    /// Relay seconds per channel and per Bilibili area for the whole range;
    /// the 统计 treemaps read these instead of paging sessions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub channel_shares: Vec<ShareParts>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub area_shares: Vec<ShareParts>,
    #[serde(default)]
    pub audience_shares: BTreeMap<String, AudienceShare>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct AudienceShare {
    pub danmu: Option<i64>,
    pub add_fans: Option<i64>,
    pub channels: BTreeMap<String, i64>,
    pub areas: BTreeMap<String, i64>,
}

fn audience_shares(
    list: &[SumSession],
    from: i64,
    to: i64,
    now: i64,
) -> BTreeMap<String, AudienceShare> {
    let labels = crate::plugins::areas::display_area_names();
    let mut shares = BTreeMap::<String, AudienceShare>::new();
    for session in list {
        let seconds = clip(session.started, session.ended.unwrap_or(now), from, to);
        if seconds == 0 {
            continue;
        }
        let share = shares.entry(session.broadcast.clone()).or_default();
        share.danmu = share.danmu.max(session.totals.danmu);
        share.add_fans = share.add_fans.max(session.totals.add_fans);
        let channel = if session.channel_name.is_empty() {
            &session.channel_id
        } else {
            &session.channel_name
        };
        *share.channels.entry(channel.clone()).or_default() += seconds;
        let (area, _) = area_share_identity(session.area_v2, &labels);
        *share.areas.entry(area).or_default() += seconds;
    }
    shares
}

fn rankings(parts: &SummaryParts) -> serde_json::Value {
    let mut duration_channels = BTreeMap::<String, (f64, bool)>::new();
    let mut duration_areas = BTreeMap::<String, (f64, bool)>::new();
    for share in &parts.channel_shares {
        duration_channels.entry(share.label.clone()).or_default().0 += share.seconds as f64;
    }
    for share in &parts.area_shares {
        duration_areas.entry(share.key.clone()).or_default().0 += share.seconds as f64;
    }
    let rows = |values: BTreeMap<String, (f64, bool)>, areas: bool| -> Vec<serde_json::Value> {
        values
            .into_iter()
            .filter(|(_, (value, _))| *value > 0.0)
            .map(|(key, (value, estimated))| {
                let label = if areas {
                    parts
                        .area_shares
                        .iter()
                        .find(|row| row.key == key)
                        .map(|row| row.label.clone())
                        .unwrap_or_else(|| key.clone())
                } else {
                    key.clone()
                };
                serde_json::json!({"key":key,"label":label,"value":value,"estimated":estimated})
            })
            .collect()
    };
    let activity = |fans: bool| {
        let mut channels = BTreeMap::<String, (f64, bool)>::new();
        let mut areas = BTreeMap::<String, (f64, bool)>::new();
        for share in parts.audience_shares.values() {
            let Some(total) =
                (if fans { share.add_fans } else { share.danmu }).filter(|value| *value > 0)
            else {
                continue;
            };
            for (weights, target) in [(&share.channels, &mut channels), (&share.areas, &mut areas)]
            {
                let sum: i64 = weights.values().sum();
                if sum <= 0 {
                    continue;
                }
                for (key, weight) in weights {
                    let row = target.entry(key.clone()).or_default();
                    row.0 += total as f64 * (*weight as f64 / sum as f64);
                    row.1 |= weights.len() > 1;
                }
            }
        }
        serde_json::json!({"channels":rows(channels,false),"areas":rows(areas,true)})
    };
    serde_json::json!({
        "duration":{"channels":rows(duration_channels,false),"areas":rows(duration_areas,true)},
        "danmu":activity(false),"add_fans":activity(true),
    })
}

/// One duration-share row: `key` groups sessions, `label` is display-ready.
/// Channel keys are `{platform}:{channel_id}`; area keys are the area id or
/// `unknown`. `analytics-format.js` builds the same keys for the rankings.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct ShareParts {
    pub key: String,
    pub label: String,
    /// Source platform for channel rows; `None` for area rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    pub seconds: i64,
}

pub(crate) fn bucket_size(q: &Query) -> i64 {
    match q.bucket.as_deref() {
        Some("hour") => 3600,
        Some("6h") => 6 * 3600,
        Some("day") => DAY,
        _ if q.to - q.query_from.unwrap_or(q.from) <= 2 * DAY => 3600,
        _ if q.to - q.query_from.unwrap_or(q.from) <= 14 * DAY => 6 * 3600,
        _ => DAY,
    }
}

fn align(t: i64, size: i64, off: i64) -> i64 {
    (t + off).div_euclid(size) * size - off
}

fn clip(a: i64, b: i64, from: i64, to: i64) -> i64 {
    (b.min(to) - a.max(from)).max(0)
}

pub(crate) struct SumSession {
    eid: String,
    platform: String,
    channel_id: String,
    channel_name: String,
    area_v2: Option<u64>,
    started: i64,
    ended: Option<i64>,
    end_reason: Option<String>,
    runs: Vec<RunRow>,
    fails: Vec<(i64, Option<String>)>,
    live_key: Option<String>,
    /// Stable identity of the broadcast this relay session carried: the same
    /// B站 `live_key`, source video id, or — with neither — the session itself.
    /// Reconnects, restarts and failovers keep the id, so 开播场次 counts
    /// broadcasts instead of ffmpeg pushes.
    broadcast: String,
    online_peak: OnlinePeak,
    totals: LiveTotals,
}

fn range_live_totals(
    conn: &Connection,
    from: i64,
    to: i64,
    now: i64,
) -> rusqlite::Result<HashMap<i64, LiveTotals>> {
    let mut statement = conn.prepare_cached(
        "SELECT session.id,book.summary_phase,book.watched_count,book.danmu_num,book.add_fans,
         book.new_fans_club,book.max_online,session.watched_count,session.watched_at
         FROM sessions session LEFT JOIN bili_lives book ON book.live_key=session.live_key
         WHERE session.pruned=0 AND session.started_at<?2 AND coalesce(session.ended_at,?3)>?1",
    )?;
    let rows = statement.query_map(params![from, to, now], |row| {
        let phase: Option<String> = row.get(1)?;
        let mut totals = if phase.as_deref() == Some("done") {
            let watched: Option<i64> = row.get(2)?;
            LiveTotals {
                watched,
                watched_source: watched.map(|_| "summary".into()),
                watched_at: None,
                danmu: row.get(3)?,
                add_fans: row.get(4)?,
                new_fans_club: row.get(5)?,
                max_online: row.get(6)?,
            }
        } else {
            LiveTotals::default()
        };
        if totals.watched.is_none() {
            let sampled: Option<i64> = row.get(7)?;
            let at: Option<i64> = row.get(8)?;
            if let (Some(value), Some(at)) = (sampled, at) {
                totals.watched = Some(value);
                totals.watched_at = Some(at);
                totals.watched_source = Some("sample".into());
            }
        }
        Ok((row.get::<_, i64>(0)?, totals))
    })?;
    rows.collect()
}

pub(crate) fn load_sessions(
    conn: &Connection,
    from: i64,
    to: i64,
    now: i64,
) -> rusqlite::Result<Vec<SumSession>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT {SESSION_COLS} FROM sessions WHERE pruned=0 AND {SESSION_OVERLAP}"
    ))?;
    let rows: Vec<Row> = stmt
        .query_map(params![from, to, now], row)?
        .collect::<rusqlite::Result<_>>()?;
    let mut runs_by_session = runs_for_range(conn, from, to, now)?;
    let mut peaks = range_online_peaks(conn, from, to, now)?;
    let mut totals = range_live_totals(conn, from, to, now)?;
    let mut out = Vec::new();
    for r in rows {
        let runs = runs_by_session.remove(&r.id).unwrap_or_default();
        let broadcast = broadcast_id(&r.platform, &r.live_key, &r.source_id, &r.eid);
        out.push(SumSession {
            broadcast,
            eid: r.eid,
            fails: runs
                .iter()
                .filter(|x| x.counted_failure)
                .filter_map(|x| x.ended_at.map(|e| (e, x.diagnostic.clone())))
                .collect(),
            online_peak: peaks.remove(&r.id).unwrap_or_default(),
            totals: totals.remove(&r.id).unwrap_or_default(),
            runs,
            platform: r.platform,
            channel_id: r.channel_id,
            channel_name: r.channel_name,
            area_v2: r.area_v2,
            started: r.started_at,
            ended: r.ended_at,
            end_reason: r.end_reason,
            live_key: r.live_key,
        });
    }
    Ok(out)
}

/// Runs can overlap in an incomplete/crash-recovered record. Count their
/// union inside this session, including the running tail up to now.
fn pushing_secs(s: &SumSession, from: i64, to: i64, now: i64) -> i64 {
    let from = from.max(s.started);
    let to = to.min(s.ended.unwrap_or(now)).min(now);
    let mut through = from;
    let mut total = 0;
    for run in &s.runs {
        let start = run.started_at.max(through);
        let end = run.ended_at.unwrap_or(to).min(to);
        total += (end - start).max(0);
        through = through.max(end);
    }
    total
}

/// A session ending is not a recovery. Only a subsequent run closes a
/// counted-failure recovery interval; do not use the capped display gaps.
fn recoveries(s: &SumSession) -> impl Iterator<Item = (i64, i64)> + '_ {
    s.runs.windows(2).filter_map(|runs| {
        let end = runs[0].ended_at?;
        let next = runs[1].started_at;
        (runs[0].counted_failure && next >= end).then_some((end, next))
    })
}

fn completed_runs(s: &SumSession, from: i64, to: i64) -> (i64, i64) {
    let mut clean = 0;
    let mut planned = 0;
    for (i, run) in s.runs.iter().enumerate() {
        let Some(end) = run.ended_at else { continue };
        if end < from || end >= to || run.counted_failure {
            continue;
        }
        let terminal_planned = i + 1 == s.runs.len()
            && matches!(
                s.end_reason.as_deref(),
                Some("intentional_restart" | "cluster_handoff")
            );
        if terminal_planned {
            planned += 1;
        } else if run.success == Some(true) {
            clean += 1;
        }
    }
    (clean, planned)
}

pub(crate) fn key_hash(key: &str) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(key.as_bytes());
    d.iter().take(8).map(|b| format!("{b:02x}")).collect()
}

fn kpis(
    conn: &Connection,
    list: &[SumSession],
    from: i64,
    to: i64,
    now: i64,
) -> rusqlite::Result<KpiParts> {
    let mut k = KpiParts::default();
    for s in list {
        let end = s.ended.unwrap_or(now);
        let duration = clip(s.started, end, from, to);
        k.live_secs += duration;
        k.down_secs += duration - pushing_secs(s, from, to, now);
        if s.started >= from && s.started < to {
            k.broadcasts.insert(s.broadcast.clone());
        }
        k.clean_runs += completed_runs(s, from, to).0;
        k.failures += s
            .fails
            .iter()
            .filter(|(at, _)| *at >= from && *at < to)
            .count() as i64;
        for (a, b) in recoveries(s) {
            if a >= from && a < to {
                k.recover_sum += b - a;
                k.recover_n += 1;
            }
        }
        if let Some(reason) = &s.online_peak.unavailable {
            k.online_peak_unavailable = Some(reason.clone());
            k.online_peak = None;
        } else if let Some(p) = s
            .online_peak
            .value
            .filter(|_| k.online_peak_unavailable.is_none())
        {
            k.online_peak = Some(k.online_peak.map_or(p, |c: f64| c.max(p)));
        }
        let totals = s.totals.clone();
        if totals != LiveTotals::default() {
            let key = s
                .live_key
                .as_ref()
                .map(|key| key_hash(key))
                .unwrap_or_else(|| format!("session:{}", s.eid));
            merge_live(k.lives.entry(key).or_default(), totals);
        }
    }
    let (sent, failed): (i64, i64) = conn.query_row(
        "SELECT count(*), coalesce(sum(1-ok),0) FROM notify_sends WHERE at>=?1 AND at<?2",
        params![from, to],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    k.notify_sent = sent;
    k.notify_failed = failed;
    k.sessions = k.broadcasts.len() as i64;
    Ok(k)
}

/// Channel/area duration totals for the whole range, using the same clipped
/// overlap as [`kpis`]. One pass, one `areas.json` read.
fn relay_shares(
    list: &[SumSession],
    from: i64,
    to: i64,
    now: i64,
) -> (Vec<ShareParts>, Vec<ShareParts>) {
    let areas = crate::plugins::areas::display_area_names();
    let mut channels: BTreeMap<String, ShareParts> = BTreeMap::new();
    let mut area_rows: BTreeMap<String, ShareParts> = BTreeMap::new();
    let mut unknown_areas: BTreeSet<String> = BTreeSet::new();
    for s in list {
        let seconds = clip(s.started, s.ended.unwrap_or(now), from, to);
        if seconds <= 0 {
            continue;
        }
        let key = channel_share_key(s);
        match channels.get_mut(&key) {
            Some(row) => row.seconds += seconds,
            None => {
                let label = if s.channel_name.is_empty() {
                    s.channel_id.clone()
                } else {
                    s.channel_name.clone()
                };
                channels.insert(
                    key.clone(),
                    ShareParts {
                        key,
                        label,
                        platform: Some(s.platform.clone()),
                        seconds,
                    },
                );
            }
        }
        let (key, label) = area_share_identity(s.area_v2, &areas);
        if key == "unknown-ids" {
            if let Some(id) = s.area_v2 {
                unknown_areas.insert(id.to_string());
            }
        }
        match area_rows.get_mut(&key) {
            Some(row) => row.seconds += seconds,
            None => {
                area_rows.insert(
                    key.clone(),
                    ShareParts {
                        key,
                        label,
                        platform: None,
                        seconds,
                    },
                );
            }
        }
    }
    if let Some(row) = area_rows.get_mut("unknown-ids") {
        row.label = unknown_area_label(unknown_areas.len());
    }
    (
        channels.into_values().collect(),
        area_rows.into_values().collect(),
    )
}

/// Label of the merged bucket of 分区 ids missing from `areas.json`.
fn unknown_area_label(count: usize) -> String {
    format!("未知分区（{count} 个）")
}

/// Share key and label for one 分区.
///
/// The catalogue is `areas.json` plus Bilibili's official list, so an id it
/// does not cover comes from outside the catalogue: every such id folds into
/// one `unknown-ids` row whose label is added once the id count is known. With
/// no catalogue at all (a fresh install, tests) the id still prints itself,
/// which is more useful than a single opaque row.
fn area_share_identity(area_v2: Option<u64>, areas: &BTreeMap<u64, String>) -> (String, String) {
    match area_v2 {
        Some(id) => match areas.get(&id) {
            Some(name) => (id.to_string(), name.clone()),
            None if areas.is_empty() => (id.to_string(), format!("未知分区 ({id})")),
            None => ("unknown-ids".to_string(), String::new()),
        },
        None => ("unknown".to_string(), "未记录分区".to_string()),
    }
}

/// Channel share key, mirrored by `channelShareKey` in `analytics-format.js`.
fn channel_share_key(s: &SumSession) -> String {
    let id = if s.channel_id.is_empty() {
        s.channel_name.as_str()
    } else {
        s.channel_id.as_str()
    };
    format!("{}:{id}", s.platform)
}

pub(crate) fn summary(
    conn: &Connection,
    q: &Query,
    node: &str,
    now: i64,
) -> rusqlite::Result<SummaryParts> {
    let list = load_sessions(conn, q.from, q.to, now)?;
    let (channel_shares, area_shares) = relay_shares(&list, q.from, q.to, now);
    let size = bucket_size(q);
    let off = q.tz_offset_min * 60;
    let mut buckets = Vec::new();
    let mut start = align(q.from, size, off);
    while start < q.to && buckets.len() < MAX_BUCKETS {
        let end = start + size;
        let from = start.max(q.from);
        let to = end.min(q.to);
        let mut b = BucketParts {
            start,
            live_secs: ["YT", "TW", "NC"]
                .iter()
                .map(|p| (p.to_string(), 0))
                .collect(),
            ..Default::default()
        };
        for s in &list {
            let d = clip(s.started, s.ended.unwrap_or(now), from, to);
            if d > 0 {
                *b.live_secs.entry(s.platform.clone()).or_default() += d;
            }
            if s.started >= from && s.started < to {
                b.broadcasts.insert(s.broadcast.clone());
            }
            b.failures += s
                .fails
                .iter()
                .filter(|(at, _)| *at >= from && *at < to)
                .count() as i64;
            for (a, z) in recoveries(s) {
                if a >= from && a < to {
                    b.recover_sum += z - a;
                    b.recover_n += 1;
                }
            }
        }
        b.sessions = b.broadcasts.len() as i64;
        buckets.push(b);
        start = end;
    }
    // Visit each displayed send once, using only the bounded bucket vector.
    // The range-wide KPIs below still include sends beyond MAX_BUCKETS.
    if let Some(first) = buckets.first().map(|bucket| bucket.start) {
        let mut stmt =
            conn.prepare_cached("SELECT at, ok FROM notify_sends WHERE at>=?1 AND at<?2")?;
        let mut rows = stmt.query(params![q.from, q.to.min(start)])?;
        while let Some(row) = rows.next()? {
            let at: i64 = row.get(0)?;
            let ok: bool = row.get(1)?;
            let bucket = &mut buckets[((at - first) / size) as usize];
            bucket.notify_sent += 1;
            if !ok {
                bucket.notify_failed += 1;
            }
        }
    }
    let k = kpis(conn, &list, q.from, q.to, now)?;
    let prev_to = q.query_from.unwrap_or(q.from);
    let span = q.to - prev_to;
    let requested_prev_from = prev_to.saturating_sub(span);
    let prev_from = requested_prev_from.max(q.retained_from.unwrap_or(i64::MIN));
    let prev_list = if prev_from < prev_to {
        load_sessions(conn, prev_from, prev_to, now)?
    } else {
        Vec::new()
    };
    let prev_kpis = kpis(conn, &prev_list, prev_from, prev_to, now)?;
    let mut reasons: BTreeMap<String, i64> = BTreeMap::new();
    for s in &list {
        for (at, diag) in &s.fails {
            if *at >= q.from && *at < q.to {
                *reasons
                    .entry(diag.clone().unwrap_or_else(|| "unknown".into()))
                    .or_default() += 1;
            }
        }
    }
    let clean = k.clean_runs;
    let planned = list.iter().map(|s| completed_runs(s, q.from, q.to).1).sum();
    let mut calendar = Vec::new();
    if q.calendar || q.bucket.as_deref() == Some("day") {
        let first = align(q.from, DAY, off);
        let count = ((q.to - first + DAY - 1) / DAY).min(731);
        for i in 0..count {
            let day = first + i * DAY;
            let day_from = day.max(q.from);
            let day_to = (day + DAY).min(q.to);
            let live: i64 = list
                .iter()
                .map(|s| clip(s.started, s.ended.unwrap_or(now), day_from, day_to))
                .sum();
            let fails: i64 = list
                .iter()
                .map(|s| {
                    s.fails
                        .iter()
                        .filter(|(at, _)| *at >= day_from && *at < day_to)
                        .count() as i64
                })
                .sum();
            calendar.push((day, live, fails));
        }
    }
    let (last_seen, oldest): (Option<i64>, Option<i64>) = conn.query_row(
        "SELECT max(last_seen_at), min(started_at) FROM boots",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let partial_before = retention_floor(conn)?;
    let retained_oldest = oldest_at(conn)?.0.or(oldest);
    let prev_available = prev_from == requested_prev_from
        && retained_oldest.is_some_and(|oldest| oldest <= requested_prev_from)
        && partial_before.is_none_or(|floor| floor <= requested_prev_from);
    let per_node = vec![NodeParts {
        node_id: node.to_string(),
        live_secs: k.live_secs,
        failures: k.failures,
        // Node downtime is filled from recorder observations below. Relay
        // gaps remain in k.down_secs solely for push availability.
        down_secs: 0,
        last_seen_at: last_seen,
        oldest_at: retained_oldest.map(|at| {
            at.max(q.retained_from.unwrap_or(i64::MIN))
                .max(partial_before.unwrap_or(i64::MIN))
        }),
        partial_before,
        node_observed_secs: None,
    }];
    let buckets_truncated = start < q.to;
    let mut parts = SummaryParts {
        version: 2,
        source: Some(node.to_string()),
        buckets,
        buckets_truncated,
        kpis: k,
        prev_kpis,
        prev_available,
        calendar,
        clean,
        planned,
        reasons,
        per_node,
        node_segments: node_segments(conn, q)?,
        channel_shares,
        area_shares,
        audience_shares: audience_shares(&list, q.from, q.to, now),
    };
    fill_node_downtime(&mut parts);
    Ok(parts)
}

fn node_segments(conn: &Connection, q: &Query) -> rusqlite::Result<Vec<NodeSegment>> {
    let mut stmt = conn.prepare_cached(
        "SELECT eid,observer,subject,state,reason,max(started_at,?1),min(last_seen_at,?2),
          CASE WHEN ended_at IS NULL THEN NULL ELSE min(ended_at,?2) END,initial,minority
         FROM node_segments WHERE started_at<?2 AND coalesce(ended_at,last_seen_at)>?1
         ORDER BY started_at,eid",
    )?;
    let rows = stmt
        .query_map(params![q.from, q.to], |r| {
            Ok(NodeSegment {
                eid: r.get(0)?,
                observer: r.get(1)?,
                subject: r.get(2)?,
                state: r.get(3)?,
                reason: r.get(4)?,
                started_at: r.get(5)?,
                last_seen_at: r.get(6)?,
                ended_at: r.get(7)?,
                initial: r.get(8)?,
                minority: r.get(9)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

fn interval_union(intervals: &mut [(i64, i64)]) -> i64 {
    intervals.sort_unstable();
    let mut through = i64::MIN;
    let mut total = 0i64;
    for &(a, b) in intervals.iter() {
        total = total.saturating_add((b - a.max(through)).max(0));
        through = through.max(b);
    }
    total
}

fn fill_node_downtime(parts: &mut SummaryParts) {
    let mut observed: BTreeMap<String, Vec<(i64, i64)>> = BTreeMap::new();
    let mut down: BTreeMap<String, Vec<(i64, i64)>> = BTreeMap::new();
    for s in &parts.node_segments {
        let interval = (s.started_at, s.ended_at.unwrap_or(s.last_seen_at));
        if s.state != "unknown" {
            observed
                .entry(s.subject.clone())
                .or_default()
                .push(interval);
        }
        if s.state == "down" {
            down.entry(s.subject.clone()).or_default().push(interval);
        }
    }
    for subject in observed.keys() {
        if !parts.per_node.iter().any(|n| &n.node_id == subject) {
            parts.per_node.push(NodeParts {
                node_id: subject.clone(),
                ..Default::default()
            });
        }
    }
    for n in &mut parts.per_node {
        n.node_observed_secs = observed.get_mut(&n.node_id).map(|v| interval_union(v));
        n.down_secs = down
            .get_mut(&n.node_id)
            .map(|v| interval_union(v))
            .unwrap_or(0);
    }
    parts.per_node.sort_by(|a, b| a.node_id.cmp(&b.node_id));
}

fn merge_live(into: &mut LiveTotals, incoming: LiveTotals) {
    // A validated summary beats a sample; then the newer, then the larger.
    let rank = |l: &LiveTotals| {
        (
            l.watched.is_some() && l.watched_source.as_deref() != Some("sample"),
            l.watched_at,
            l.watched,
        )
    };
    if rank(&incoming) > rank(into) {
        into.watched = incoming.watched;
        into.watched_source = incoming.watched_source;
        into.watched_at = incoming.watched_at;
    }
    into.danmu = into.danmu.max(incoming.danmu);
    into.add_fans = into.add_fans.max(incoming.add_fans);
    into.new_fans_club = into.new_fans_club.max(incoming.new_fans_club);
    into.max_online = into.max_online.max(incoming.max_online);
}

fn merge_kpis(into: &mut KpiParts, k: KpiParts) {
    into.live_secs += k.live_secs;
    into.down_secs += k.down_secs;
    // Each node already counts its own broadcasts once; drop the ones another
    // node already reported so a failover does not look like two 开播.
    // Peers that predate `broadcasts` only contribute their count.
    let common = k.broadcasts.intersection(&into.broadcasts).count() as i64;
    into.sessions += k.sessions - common;
    into.broadcasts.extend(k.broadcasts);
    into.clean_runs += k.clean_runs;
    into.failures += k.failures;
    into.recover_sum += k.recover_sum;
    into.recover_n += k.recover_n;
    into.notify_sent += k.notify_sent;
    into.notify_failed += k.notify_failed;
    into.online_peak_unavailable = into
        .online_peak_unavailable
        .take()
        .or(k.online_peak_unavailable);
    into.online_peak = if into.online_peak_unavailable.is_some() {
        None
    } else {
        match (into.online_peak, k.online_peak) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    };
    for (key, live) in k.lives {
        merge_live(into.lives.entry(key).or_default(), live);
    }
}

pub(crate) fn merge_summary(parts: Vec<SummaryParts>) -> SummaryParts {
    let mut out = SummaryParts {
        version: 2,
        prev_available: !parts.is_empty(),
        ..Default::default()
    };
    let mut buckets: BTreeMap<i64, BucketParts> = BTreeMap::new();
    let mut cal: BTreeMap<i64, (i64, i64)> = BTreeMap::new();
    let mut sources = std::collections::HashSet::new();
    let mut segments: BTreeMap<String, NodeSegment> = BTreeMap::new();
    let mut nodes: BTreeMap<String, NodeParts> = BTreeMap::new();
    let mut channels: BTreeMap<String, ShareParts> = BTreeMap::new();
    let mut area_rows: BTreeMap<String, ShareParts> = BTreeMap::new();
    for p in parts {
        if let Some(source) = p
            .source
            .clone()
            .or_else(|| (p.per_node.len() == 1).then(|| p.per_node[0].node_id.clone()))
        {
            if !sources.insert(source) {
                continue;
            }
        }
        out.buckets_truncated |= p.buckets_truncated;
        out.prev_available &= p.prev_available;
        for (identity, share) in p.audience_shares {
            let target = out.audience_shares.entry(identity).or_default();
            target.danmu = target.danmu.max(share.danmu);
            target.add_fans = target.add_fans.max(share.add_fans);
            for (weights, into) in [
                (share.channels, &mut target.channels),
                (share.areas, &mut target.areas),
            ] {
                for (key, seconds) in weights {
                    *into.entry(key).or_default() += seconds;
                }
            }
        }
        for b in p.buckets {
            let e = buckets.entry(b.start).or_insert_with(|| BucketParts {
                start: b.start,
                ..Default::default()
            });
            for (k, v) in b.live_secs {
                *e.live_secs.entry(k).or_default() += v;
            }
            let common = b.broadcasts.intersection(&e.broadcasts).count() as i64;
            e.sessions += b.sessions - common;
            e.broadcasts.extend(b.broadcasts);
            e.failures += b.failures;
            e.recover_sum += b.recover_sum;
            e.recover_n += b.recover_n;
            e.notify_sent += b.notify_sent;
            e.notify_failed += b.notify_failed;
        }
        merge_kpis(&mut out.kpis, p.kpis);
        merge_kpis(&mut out.prev_kpis, p.prev_kpis);
        for (day, live, fails) in p.calendar {
            let e = cal.entry(day).or_default();
            e.0 += live;
            e.1 += fails;
        }
        out.clean += p.clean;
        out.planned += p.planned;
        for (k, v) in p.reasons {
            *out.reasons.entry(k).or_default() += v;
        }
        for row in p.channel_shares {
            merge_share(&mut channels, row);
        }
        for row in p.area_shares {
            merge_share(&mut area_rows, row);
        }
        for n in p.per_node {
            let existing = nodes.entry(n.node_id.clone()).or_default();
            existing.node_id = n.node_id;
            existing.live_secs += n.live_secs;
            existing.failures += n.failures;
            existing.last_seen_at = existing.last_seen_at.max(n.last_seen_at);
            existing.oldest_at = match (existing.oldest_at, n.oldest_at) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            existing.partial_before = existing.partial_before.max(n.partial_before);
        }
        for s in p.node_segments {
            match segments.get_mut(&s.eid) {
                Some(old)
                    if s.last_seen_at > old.last_seen_at
                        || (old.ended_at.is_none() && s.ended_at.is_some()) =>
                {
                    *old = s
                }
                None => {
                    segments.insert(s.eid.clone(), s);
                }
                _ => {}
            }
        }
    }
    out.buckets = buckets.into_values().collect();
    out.calendar = cal.into_iter().map(|(d, (l, f))| (d, l, f)).collect();
    out.per_node = nodes.into_values().collect();
    out.node_segments = segments.into_values().collect();
    out.channel_shares = channels.into_values().collect();
    out.area_shares = area_rows.into_values().collect();
    fill_node_downtime(&mut out);
    out
}

/// Sums one more node's share row; the first non-empty label wins.
fn merge_share(map: &mut BTreeMap<String, ShareParts>, row: ShareParts) {
    match map.get_mut(&row.key) {
        Some(existing) => {
            existing.seconds += row.seconds;
            if existing.label.is_empty() {
                existing.label = row.label;
            }
            if existing.platform.is_none() {
                existing.platform = row.platform;
            }
        }
        None => {
            map.insert(row.key.clone(), row);
        }
    }
}

fn render_kpis(k: &KpiParts) -> serde_json::Value {
    let sum = |f: fn(&LiveTotals) -> Option<i64>| -> Option<i64> {
        let vals: Vec<i64> = k.lives.values().filter_map(f).collect();
        (!vals.is_empty()).then(|| vals.iter().sum())
    };
    let max_online = k.lives.values().filter_map(|l| l.max_online).max();
    let samples = k
        .lives
        .values()
        .filter(|l| l.watched.is_some() && l.watched_source.as_deref() == Some("sample"))
        .count();
    let summaries = k
        .lives
        .values()
        .filter(|l| l.watched.is_some() && l.watched_source.as_deref() != Some("sample"))
        .count();
    let watched_source = match (samples > 0, summaries > 0) {
        (true, true) => Some("mixed"),
        (true, false) => Some("sample"),
        (false, true) => Some("summary"),
        _ => None,
    };
    serde_json::json!({
        "live_secs": k.live_secs,
        "availability": (k.live_secs > 0).then(|| (k.live_secs - k.down_secs) as f64 / k.live_secs as f64),
        "sessions": k.sessions,
        "failures": k.failures,
        "recover_secs_avg": (k.recover_n > 0).then(|| k.recover_sum / k.recover_n),
        "success_rate": (k.clean_runs + k.failures > 0).then(|| k.clean_runs as f64 / (k.clean_runs + k.failures) as f64),
        "notify_sent": k.notify_sent,
        "notify_failed": k.notify_failed,
        "watched": sum(|l| l.watched),
        "watched_source":watched_source,
        "online_peak": k.online_peak,
        "online_peak_unavailable": k.online_peak_unavailable,
        "danmu": sum(|l| l.danmu),
        "add_fans": sum(|l| l.add_fans),
        "new_fans_club": sum(|l| l.new_fans_club),
        "max_online": max_online,
    })
}

pub(crate) fn render_summary(
    p: &SummaryParts,
    missing: &[super::MissingNode],
) -> serde_json::Value {
    let buckets: Vec<_> = p
        .buckets
        .iter()
        .map(|b| {
            serde_json::json!({
                "start": b.start, "live_secs": b.live_secs, "sessions": b.sessions, "failures": b.failures,
                "recover_secs_avg": (b.recover_n > 0).then(|| b.recover_sum / b.recover_n),
                "notify_sent": b.notify_sent, "notify_failed": b.notify_failed,
            })
        })
        .collect();
    let calendar: Vec<_> = p
        .calendar
        .iter()
        .map(|(day, live, fails)| serde_json::json!({"day": day, "live_secs": live, "failures": fails}))
        .collect();
    let per_node: Vec<_> = p
        .per_node
        .iter()
        .map(|n| serde_json::json!({"node_id": n.node_id, "live_secs": n.live_secs, "failures": n.failures, "down_secs": n.node_observed_secs.map(|_|n.down_secs), "node_observed_secs":n.node_observed_secs, "last_seen_at": n.last_seen_at}))
        .collect();
    let per_cov: serde_json::Map<String, serde_json::Value> = p
        .per_node
        .iter()
        .map(|n| (n.node_id.clone(), serde_json::json!(n.oldest_at)))
        .collect();
    let from = p.per_node.iter().filter_map(|n| n.oldest_at).min();
    let partial: BTreeMap<_, _> = p
        .per_node
        .iter()
        .filter_map(|n| n.partial_before.map(|at| (n.node_id.clone(), at)))
        .collect();
    let reasons: Vec<_> = p
        .reasons
        .iter()
        .map(|(class, count)| serde_json::json!({"class": class, "count": count}))
        .collect();
    let share_row = |s: &ShareParts| serde_json::json!({"key": s.key, "label": s.label, "platform": s.platform, "seconds": s.seconds});
    serde_json::json!({
        "buckets": buckets,
        "buckets_truncated": p.buckets_truncated,
        "kpis": render_kpis(&p.kpis),
        "prev_kpis": if p.prev_available && missing.is_empty() { render_kpis(&p.prev_kpis) } else { serde_json::Value::Null },
        "prev_available": p.prev_available && missing.is_empty(),
        "calendar": calendar,
        "reliability": {"clean": p.clean, "counted_failures": p.kpis.failures, "planned": p.planned, "reasons": reasons},
        "per_node": per_node,
        "coverage": {"from": from, "per_node": per_cov, "partial_before":partial},
        "node_segments": p.node_segments.iter().rev().take(500).collect::<Vec<_>>(),
        "node_segments_more": p.node_segments.len()>500,
        "channel_shares": p.channel_shares.iter().map(share_row).collect::<Vec<_>>(),
        "area_shares": p.area_shares.iter().map(share_row).collect::<Vec<_>>(),
        "rankings": rankings(p),
        "missing_nodes": missing,
    })
}

// ------------------------------------------------------------------ status

pub(crate) fn status_rows(conn: &Connection) -> rusqlite::Result<serde_json::Value> {
    let count = |t: &str| -> rusqlite::Result<i64> {
        conn.query_row(&format!("SELECT count(*) FROM {t}"), [], |r| r.get(0))
    };
    // The metric view is a UNION over five projections. Count the occupied
    // cells in one frame scan instead of expanding every raw metric row.
    let raw: i64 = conn.query_row(
        "SELECT coalesce(sum((b_count IS NOT NULL)+(f_count IS NOT NULL)+(s_count IS NOT NULL)+(o_count IS NOT NULL)+(w_count IS NOT NULL)),0) FROM sample_frames",
        [], |row| row.get(0),
    )?;
    Ok(serde_json::json!({
        "sessions": count("sessions")?, "runs": count("runs")?, "events": count("events")?,
        "samples_raw": raw, "samples_1m": count("samples_1m")?, "notify_sends": count("notify_sends")?,
        "samples_5m": count("samples_5m")?, "samples_15m": count("samples_15m")?, "samples_1h": count("samples_1h")?,
        "node_segments": count("node_segments")?, "bili_lives":count("bili_lives")?, "boots":count("boots")?,
    }))
}

pub(crate) fn oldest_at(conn: &Connection) -> rusqlite::Result<(Option<i64>, Option<i64>)> {
    conn.query_row(
        "SELECT (SELECT min(m) FROM (SELECT min(started_at) m FROM sessions WHERE pruned=0 UNION ALL SELECT min(ts) FROM sample_frames
                 UNION ALL SELECT min(bucket) FROM samples_1m UNION ALL SELECT min(bucket) FROM samples_5m
                 UNION ALL SELECT min(bucket) FROM samples_15m UNION ALL SELECT min(bucket) FROM samples_1h
                 UNION ALL SELECT min(at) FROM events UNION ALL SELECT min(at) FROM notify_sends UNION ALL SELECT min(started_at) FROM node_segments)),
                (SELECT min(started_at) FROM boots)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

pub(crate) fn retention_floor(conn: &Connection) -> rusqlite::Result<Option<i64>> {
    conn.query_row(
        "SELECT max(cast(value AS INTEGER)) FROM meta WHERE key IN ('sessions_pruned_before','events_pruned_before','notify_pruned_before','nodes_pruned_before','samples_pruned_before','bili_pruned_before')",
        [], |r|r.get(0),
    )
}
