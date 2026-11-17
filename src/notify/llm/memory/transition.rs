//! One-time classification of the installed sealed projections. Unproven
//! member facts are retained in the encrypted conversion manifest for review.
use super::*;
use crate::notify::assistant_transition::predecessor;
use crate::notify::scope::{Audience, Domain};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{json, Value};
use std::io;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Quarantined {
    pub record: String,
    pub identity: Value,
    pub text: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Prepared {
    pub after: BTreeMap<String, Value>,
    pub retained_notes: usize,
    pub retained_members: usize,
    pub removed_episodes: usize,
    pub quarantined: Vec<Quarantined>,
}

fn error(value: impl std::fmt::Display) -> io::Error {
    io::Error::other(value.to_string())
}

fn authored(conn: &Connection, entry: &predecessor::Entry) -> io::Result<Option<curated::Note>> {
    if !matches!(entry.value.audience, Audience::Member { .. })
        || entry.value.evidence_ids.is_empty()
    {
        return Ok(None);
    }
    let change: Option<String> = conn.query_row(
        "SELECT json_extract(body,'$.value.data') FROM learning_records WHERE kind='change' AND id=?1",
        [format!("learning_{}", entry.change_id)], |row| row.get(0),
    ).optional().map_err(error)?;
    let Some(change) = change else {
        return Ok(None);
    };
    let change: predecessor::Change = serde_json::from_str(&change).map_err(error)?;
    if change.after != *entry
        || !matches!(
            change.author,
            predecessor::Author::Operator | predecessor::Author::Administrator
        )
    {
        return Ok(None);
    }
    let mut author = None;
    for id in &entry.value.evidence_ids {
        let body: Option<String> = conn.query_row(
            "SELECT json_extract(body,'$.value.data') FROM learning_records WHERE kind='evidence' AND id=?1",
            [format!("learning_{id}")], |row| row.get(0),
        ).optional().map_err(error)?;
        let Some(body) = body else { return Ok(None) };
        let evidence: predecessor::Evidence = serde_json::from_str(&body).map_err(error)?;
        let predecessor::Source::Administrator {
            principal,
            operation_id,
        } = evidence.source
        else {
            return Ok(None);
        };
        if !evidence.audience.permits(&entry.value.audience) {
            return Ok(None);
        }
        author = Some((principal, operation_id));
    }
    Ok(author.map(|(principal, operation_id)| curated::Note {
        id: entry.id.clone(),
        revision: entry.revision,
        audience: entry.value.audience.clone(),
        text: entry.value.text.clone(),
        principal,
        operation_id,
        at: entry.updated_at,
        enabled: entry.value.status.usable(),
        valid_from: entry.value.valid_from,
        expires_at: entry.value.expires_at,
    }))
}

pub(crate) fn prepare(
    conn: &Connection,
    qq: Option<&crate::storage::Document>,
    bili: Option<&crate::storage::Document>,
) -> io::Result<Prepared> {
    let mut plan = Prepared {
        after: BTreeMap::new(),
        retained_notes: 0,
        retained_members: 0,
        removed_episodes: 0,
        quarantined: Vec::new(),
    };
    let mut qq_value = qq.map(|doc| doc.value.clone()).unwrap_or_else(empty_copy);
    let mut bili_value = bili
        .map(|doc| doc.value.clone())
        .unwrap_or(serde_json::to_value(bilibili::Record::default()).map_err(error)?);
    // Only the installed predecessor is decoded here; current readers require schema 4.
    for (old, value) in [(qq, &qq_value), (bili, &bili_value)] {
        if old.is_some() && value.get("schema").and_then(Value::as_u64) != Some(3) {
            return Err(invalid("成员转换来源版本无效"));
        }
        if serde_json::to_vec(value).map_err(error)?.len() > 1024 * 1024 {
            return Err(invalid("成员转换来源超过上限"));
        }
    }
    for (name, value) in [
        (MEMORY_RECORD, &mut qq_value),
        (bilibili::RECORD, &mut bili_value),
    ] {
        let members = value
            .get_mut("members")
            .and_then(Value::as_array_mut)
            .ok_or_else(|| invalid("转换成员记录无效"))?;
        plan.retained_members += members.len();
        for member in members {
            let facts = member
                .get("facts")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if !facts.trim().is_empty() {
                plan.quarantined.push(Quarantined { record: name.into(),
                    identity: json!({"local_id":member.get("local_id"),"room_id":member.get("room_id"),"key":member.get("key"),"origin":member.get("origin")}),
                    text: facts, reason: "authorship_unproven".into() });
            }
            member
                .as_object_mut()
                .ok_or_else(|| invalid("成员记录无效"))?
                .remove("facts");
        }
        plan.removed_episodes += value
            .get("episodes")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        let fields = value
            .as_object_mut()
            .ok_or_else(|| invalid("成员转换记录无效"))?;
        for key in ["episodes", "cleanup", "clear_heads"] {
            fields.remove(key);
        }
        fields.insert("schema".into(), json!(4));
        if value.get("notes").is_none() {
            value["notes"] = json!([]);
        }
        let prior_generation = if name == MEMORY_RECORD {
            value["generation"].as_u64()
        } else {
            value
                .as_object_mut()
                .unwrap()
                .remove("facts_generation")
                .and_then(|value| value.as_u64())
        }
        .unwrap_or(0);
        value["generation"] = json!(prior_generation
            .checked_add(1)
            .ok_or_else(|| invalid("成员记录版本已用尽"))?);
    }
    let mut statement = conn.prepare("SELECT json_extract(body,'$.value.data') FROM learning_records WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind')='member_note' ORDER BY id LIMIT 4097").map_err(error)?;
    let rows = statement
        .query_map([], |row| row.get::<_, String>(0))
        .map_err(error)?;
    for (index, row) in rows.enumerate() {
        if index == 4096 {
            return Err(invalid("成员备注转换数量超过上限"));
        }
        let entry: predecessor::Entry =
            serde_json::from_str(&row.map_err(error)?).map_err(error)?;
        if let Some(note) = authored(conn, &entry)? {
            let target = match note.audience.domain() {
                Some(Domain::QqGroup { .. }) => &mut qq_value,
                Some(Domain::BiliRoom { .. }) => &mut bili_value,
                None => return Err(invalid("人工备注范围无效")),
            };
            let notes = target["notes"]
                .as_array_mut()
                .ok_or_else(|| invalid("人工备注格式无效"))?;
            if notes.iter().any(|held| held["id"] == note.id) {
                return Err(invalid("人工备注身份重复"));
            }
            notes.push(serde_json::to_value(note).map_err(error)?);
            plan.retained_notes += 1;
        } else {
            plan.quarantined.push(Quarantined { record: "member_note".into(),
                identity: json!({"id":entry.id,"revision":entry.revision,"audience":entry.value.audience}),
                text: entry.value.text, reason: "authorship_unproven".into() });
        }
    }
    validate_copy(&qq_value)?;
    let qq_record = parse_record(qq_value.clone())?;
    let bili_record = bilibili::parse_record(bili_value.clone())?;
    curated::validate(&qq_record.notes)?;
    curated::validate(&bili_record.notes)?;
    if serde_json::to_vec(&qq_value).map_err(error)?.len() > 1024 * 1024 {
        return Err(invalid("保留成员记录超过上限"));
    }
    if qq.is_some() || !qq_record.notes.is_empty() {
        plan.after.insert(MEMORY_RECORD.into(), qq_value);
    }
    if bili.is_some() || !bili_record.notes.is_empty() {
        plan.after.insert(bilibili::RECORD.into(), bili_value);
    }
    Ok(plan)
}
