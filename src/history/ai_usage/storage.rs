use super::enum_text;
use crate::ai_usage::{AttemptFinished, AttemptStarted, NormalizedUsage};
use rusqlite::{params, Connection, OptionalExtension};

const MAX_SNAPSHOT_BYTES: usize = 16 * 1024;

fn integer(value: u64) -> rusqlite::Result<i64> {
    i64::try_from(value).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, i64::MAX))
}

fn identity(node: &str, started: &AttemptStarted) -> String {
    format!("{}:{:x}:{}", node, started.meter_boot, started.sequence)
}

fn sanitize(started: &AttemptStarted, scrub: &impl Fn(&str) -> String) -> AttemptStarted {
    let mut result = started.clone();
    let attribution = &mut result.attribution;
    attribution.scope_ref = attribution.scope_ref.as_deref().map(scrub);
    attribution.operation_id = scrub(&attribution.operation_id);
    attribution.batch_id = attribution.batch_id.as_deref().map(scrub);
    attribution.memory_domain_ref = attribution.memory_domain_ref.as_deref().map(scrub);
    result.model.provider_id = scrub(&result.model.provider_id);
    result.model.model_id = scrub(&result.model.model_id);
    result
}

fn admitted(conn: &Connection, started: &AttemptStarted, id: &str) -> rusqlite::Result<bool> {
    let at = integer(started.started_at)?;
    let boot = integer(started.meter_boot)?;
    let sequence = integer(started.sequence)?;
    conn.query_row(
        "SELECT (clear_meter_boot IS NULL OR clear_meter_boot<>?1 OR clear_sequence<?2)
         AND (prune_at IS NULL OR prune_at<?3 OR (prune_at=?3 AND coalesce(prune_id,'')<?4))
         FROM ai_usage_state WHERE id=1",
        params![boot, sequence, at, id],
        |row| row.get(0),
    )
}

pub(crate) fn record_started(
    conn: &Connection,
    node: &str,
    started: &AttemptStarted,
    scrub: impl Fn(&str) -> String,
) -> rusqlite::Result<()> {
    let started = sanitize(started, &scrub);
    let id = identity(node, &started);
    if !admitted(conn, &started, &id)? {
        return Ok(());
    }
    let encoded = serde_json::to_string(&started).map_err(|_| rusqlite::Error::InvalidQuery)?;
    if encoded.len() > MAX_SNAPSHOT_BYTES {
        return Err(rusqlite::Error::InvalidQuery);
    }
    let empty = serde_json::to_string(&NormalizedUsage::empty(started.model.protocol))
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    conn.execute(
        "INSERT INTO ai_attempts(attempt_id,node,meter_boot,sequence,started_at,purpose,scene,scope_ref,
         memory_domain_ref,operation_id,batch_id,provider_id,model_id,started_json,usage_json)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)
         ON CONFLICT(attempt_id) DO NOTHING",
        params![id, node, integer(started.meter_boot)?, integer(started.sequence)?,
            integer(started.started_at)?, enum_text(&started.attribution.purpose)?,
            enum_text(&started.attribution.scene)?, started.attribution.scope_ref,
            started.attribution.memory_domain_ref, started.attribution.operation_id,
            started.attribution.batch_id, started.model.provider_id, started.model.model_id, encoded, empty],
    )?;
    conn.execute(
        "UPDATE ai_usage_state SET recording_since=coalesce(recording_since,?1) WHERE id=1",
        [integer(started.started_at)?],
    )?;
    Ok(())
}

pub(crate) fn record_finished(
    conn: &Connection,
    node: &str,
    finished: &AttemptFinished,
    scrub: impl Fn(&str) -> String,
) -> rusqlite::Result<()> {
    record_started(conn, node, &finished.started, &scrub)?;
    let id = identity(node, &finished.started);
    if !admitted(conn, &finished.started, &id)? {
        return Ok(());
    }
    let usage = &finished.usage;
    let encoded = serde_json::to_string(usage).map_err(|_| rusqlite::Error::InvalidQuery)?;
    conn.execute(
        "UPDATE ai_attempts SET finished_at=?2,elapsed_ms=?3,outcome=?4,http_status=?5,
         reported_model=?6,input_tokens=?7,output_tokens=?8,total_tokens=?9,
         cache_read_tokens=?10,cache_write_tokens=?11,reasoning_tokens=?12,usage_json=?13
         WHERE attempt_id=?1 AND finished_at IS NULL",
        params![
            id,
            integer(finished.finished_at)?,
            integer(finished.elapsed_ms)?,
            enum_text(&finished.outcome)?,
            finished.http_status,
            finished.reported_model.as_deref().map(&scrub),
            usage.input_tokens.map(integer).transpose()?,
            usage.output_tokens.map(integer).transpose()?,
            usage.total_tokens.map(integer).transpose()?,
            usage.cache_read_tokens.map(integer).transpose()?,
            usage.cache_write_tokens.map(integer).transpose()?,
            usage.reasoning_tokens.map(integer).transpose()?,
            encoded
        ],
    )?;
    Ok(())
}

pub(crate) fn process_started(
    conn: &Connection,
    node: &str,
    at: i64,
    meter_boot: u64,
) -> rusqlite::Result<()> {
    let previous: Option<(Option<i64>, Option<i64>)> = conn
        .query_row(
            "SELECT observed_meter_boot,observed_at FROM ai_usage_state WHERE id=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let boot = integer(meter_boot)?;
    let previous_at = previous.as_ref().and_then(|(_, at)| *at);
    let changed = previous
        .as_ref()
        .is_some_and(|(previous, _)| previous.is_some_and(|previous| previous != boot));
    let unfinished = conn.execute(
        "UPDATE ai_attempts SET finished_at=max(started_at,coalesce(?3,started_at)),outcome='interrupted'
         WHERE node=?1 AND meter_boot<>?2 AND finished_at IS NULL",
        params![node, boot, previous_at],
    )?;
    conn.execute(
        "UPDATE ai_usage_state SET recording_since=coalesce(recording_since,?1),observed_meter_boot=?2,
         observed_drops=CASE WHEN observed_meter_boot=?2 THEN observed_drops ELSE 0 END,observed_at=?1,
         interrupted_at=CASE WHEN ?3 THEN ?1 ELSE interrupted_at END,
         loss_from=CASE WHEN ?3 THEN min(coalesce(loss_from,coalesce(?4,?1)),coalesce(?4,?1)) ELSE loss_from END,
         loss_to=CASE WHEN ?3 THEN max(coalesce(loss_to,?1),?1) ELSE loss_to END WHERE id=1",
        params![at, boot, changed || unfinished > 0, previous_at],
    )?;
    Ok(())
}

pub(crate) fn observe_drops(conn: &Connection, at: u64, total_drops: u64) -> rusqlite::Result<()> {
    let at = integer(at)?;
    let total_drops = integer(total_drops)?;
    let boot = integer(crate::ai_usage::meter_boot())?;
    conn.execute(
        "UPDATE ai_usage_state SET
         loss_from=CASE WHEN ?2>observed_drops THEN min(coalesce(loss_from,coalesce(observed_at,?1)),coalesce(observed_at,?1)) ELSE loss_from END,
         loss_to=CASE WHEN ?2>observed_drops THEN max(coalesce(loss_to,?1),?1) ELSE loss_to END,
         loss_count=loss_count+max(0,?2-observed_drops),observed_drops=max(observed_drops,?2),
         observed_at=?1,observed_meter_boot=?3 WHERE id=1",
        params![at, total_drops, boot],
    )?;
    Ok(())
}

pub(crate) fn clear(
    conn: &Connection,
    at: u64,
    meter_boot: u64,
    sequence: u64,
) -> rusqlite::Result<usize> {
    let removed = conn.execute("DELETE FROM ai_attempts", [])?;
    conn.execute(
        "UPDATE ai_usage_state SET recording_since=?1,prune_at=NULL,prune_id=NULL,
         clear_meter_boot=?2,clear_sequence=?3,loss_count=0,loss_from=NULL,loss_to=NULL,
         interrupted_at=NULL,observed_at=?1 WHERE id=1",
        params![integer(at)?, integer(meter_boot)?, integer(sequence)?],
    )?;
    Ok(removed)
}

pub(crate) fn prune(conn: &Connection, before: i64, cap: u64) -> rusqlite::Result<usize> {
    let count: i64 = conn.query_row("SELECT count(*) FROM ai_attempts", [], |row| row.get(0))?;
    let mut over = count.saturating_sub(cap.min(i64::MAX as u64) as i64).max(0);
    let mut removed = 0;
    for _ in 0..4 {
        if !super::super::maintain::admit_maintenance(conn)? {
            break;
        }
        let transaction = conn.unchecked_transaction()?;
        let mut rows = {
            let mut statement = transaction.prepare(
                "SELECT started_at,attempt_id FROM ai_attempts WHERE started_at<?1 ORDER BY started_at,attempt_id LIMIT ?2",
            )?;
            let selected = statement
                .query_map(params![before, super::super::maintain::BATCH], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            selected
        };
        if rows.is_empty() && over > 0 {
            let mut statement = transaction.prepare("SELECT started_at,attempt_id FROM ai_attempts ORDER BY started_at,attempt_id LIMIT ?1")?;
            rows = statement
                .query_map([over.min(super::super::maintain::BATCH)], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
        }
        let mut fence = (before, String::new());
        for (at, id) in &rows {
            transaction.execute("DELETE FROM ai_attempts WHERE attempt_id=?1", [id])?;
            if (*at, id.as_str()) > (fence.0, fence.1.as_str()) {
                fence = (*at, id.clone());
            }
        }
        transaction.execute(
            "UPDATE ai_usage_state SET prune_at=?1,prune_id=?2 WHERE id=1
             AND (prune_at IS NULL OR prune_at<?1 OR (prune_at=?1 AND coalesce(prune_id,'')<?2))",
            params![fence.0, fence.1],
        )?;
        transaction.commit()?;
        removed += rows.len();
        over = over.saturating_sub(rows.len() as i64);
        if rows.is_empty() {
            break;
        }
    }
    Ok(removed)
}
