//! One-time retained-rule extraction from the installed learning schema.
use rusqlite::OptionalExtension;

use super::*;
use crate::notify::assistant_transition::predecessor;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RuleTransition {
    pub source_digest: String,
    pub target_digest: String,
    pub rules: Vec<Rule>,
}

fn target_digest(rules: &[Rule]) -> Result<String, Error> {
    if rules.len() > MAX_RULES {
        return Err(Error::Capacity("rule_transition"));
    }
    let mut inventory = Vec::new();
    for rule in rules {
        validate(rule)?;
        let body = serde_json::to_string(rule).map_err(|_| Error::Invalid("assistant_rule"))?;
        let meta = storage::metadata(rule, &body);
        let raw = serde_json::to_string(&meta).map_err(|_| Error::Invalid("rule_metadata"))?;
        inventory.push((
            meta.id,
            knowledge::replication::document_digest(&raw, &body),
        ));
    }
    inventory.sort();
    if inventory.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(Error::Invalid("rule_transition_duplicate"));
    }
    Ok(operations::hash_json(&inventory))
}

pub(crate) fn preview_in(conn: &Connection) -> Result<RuleTransition, Error> {
    let mut statement=conn.prepare("SELECT id,meta_json,digest,body FROM learning_records WHERE kind='entry' AND json_extract(body,'$.value.data.value.kind')='admin_rule' ORDER BY id LIMIT 257")?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut source = Vec::new();
    let mut rules = Vec::new();
    for row in rows {
        let (id, raw, digest, body) = row?;
        if rules.len() == MAX_RULES || body.len() > 32 * 1024 {
            return Err(Error::Capacity("rule_transition"));
        }
        let envelope: serde_json::Value =
            serde_json::from_str(&body).map_err(|_| Error::Invalid("rule_transition_source"))?;
        let entry: predecessor::Entry = serde_json::from_value(
            envelope
                .pointer("/value/data")
                .cloned()
                .ok_or(Error::Invalid("rule_transition_source"))?,
        )
        .map_err(|_| Error::Invalid("rule_transition_source"))?;
        let meta: knowledge::DocMeta =
            serde_json::from_str(&raw).map_err(|_| Error::Invalid("rule_transition_source"))?;
        if envelope.get("schema").and_then(|value| value.as_u64()) != Some(3)
            || envelope
                .pointer("/value/record")
                .and_then(|value| value.as_str())
                != Some("entry")
            || entry.value.kind != predecessor::Kind::AdminRule
            || entry.value.valid_from.is_some()
            || entry.value.expires_at.is_some()
            || entry.id != entry.value.identity()
            || id != format!("learning_{}", entry.id)
            || meta.id != id
            || meta.revision != entry.revision
            || meta.kind != knowledge::DocKind::Learning
            || meta.bytes != body.len() as u64
            || knowledge::replication::document_digest(&raw, &body) != digest
        {
            return Err(Error::Invalid("rule_transition_source"));
        }
        let mut attribution = None;
        for evidence_id in &entry.value.evidence_ids {
            let evidence_row: Option<(String, String, String)> = conn
                .query_row(
                    "SELECT meta_json,digest,body FROM learning_records WHERE id=?1 AND kind='evidence'",
                    [format!("learning_{evidence_id}")],
                    |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?)),
                )
                .optional()?;
            let Some((evidence_meta, evidence_digest, evidence_body)) = evidence_row else {
                continue;
            };
            if evidence_body.len() > 16 * 1024
                || knowledge::replication::document_digest(&evidence_meta, &evidence_body)
                    != evidence_digest
            {
                return Err(Error::Invalid("rule_transition_evidence"));
            }
            let value: serde_json::Value = serde_json::from_str(&evidence_body)
                .map_err(|_| Error::Invalid("rule_transition_evidence"))?;
            let evidence: predecessor::Evidence = serde_json::from_value(
                value
                    .pointer("/value/data")
                    .cloned()
                    .ok_or(Error::Invalid("rule_transition_evidence"))?,
            )
            .map_err(|_| Error::Invalid("rule_transition_evidence"))?;
            if value.get("schema").and_then(|value| value.as_u64()) != Some(3)
                || value
                    .pointer("/value/record")
                    .and_then(|value| value.as_str())
                    != Some("evidence")
                || evidence.id != *evidence_id
                || evidence.id != evidence.source_id()
                || evidence.audience != entry.value.audience
            {
                return Err(Error::Invalid("rule_transition_evidence"));
            }
            if let predecessor::Source::Administrator {
                principal,
                operation_id,
            } = evidence.source
            {
                source.push((
                    format!("learning_{evidence_id}"),
                    evidence_meta,
                    evidence_digest,
                    evidence_body,
                ));
                attribution = Some((principal, operation_id, evidence.excerpt));
                break;
            }
        }
        let (principal, operation_id, source_excerpt) =
            attribution.ok_or(Error::Invalid("rule_transition_attribution"))?;
        let kind = match entry.value.predicate.as_str() {
            "forbidden_literal" => RuleKind::ForbiddenLiteral,
            "expression" => RuleKind::Instruction,
            _ => return Err(Error::Invalid("rule_transition_kind")),
        };
        let rule = Rule {
            id: entry.id,
            revision: entry.revision,
            audience: entry.value.audience,
            kind,
            text: entry.value.text,
            enabled: entry.value.status.usable(),
            deleted: entry.value.status == predecessor::Status::Retracted,
            principal,
            operation_id,
            source_excerpt,
            created_at: entry.created_at,
            updated_at: entry.updated_at,
        };
        validate(&rule)?;
        rules.push(rule);
        source.push((id, raw, digest, body));
    }
    Ok(RuleTransition {
        source_digest: operations::hash_json(&source),
        target_digest: target_digest(&rules)?,
        rules,
    })
}

pub(crate) fn apply_in(tx: &Transaction<'_>, plan: &RuleTransition) -> Result<bool, Error> {
    if !knowledge::replication::valid_receipt(&plan.source_digest)
        || target_digest(&plan.rules)? != plan.target_digest
    {
        return Err(Error::Invalid("rule_transition_plan"));
    }
    let current = preview_in(tx)?;
    let held = storage::list_in(tx, true)?;
    if current.rules.is_empty() && target_digest(&held)? == plan.target_digest {
        return Ok(false);
    }
    if current != *plan || !held.is_empty() {
        return Err(Error::Invalid("rule_transition_changed"));
    }
    for rule in &plan.rules {
        storage::save_in(tx, rule)?;
        tx.execute("DELETE FROM learning_fts WHERE entry_id=?1", [&rule.id])?;
        tx.execute(
            "DELETE FROM learning_records WHERE id=?1 AND kind='entry'",
            [format!("learning_{}", rule.id)],
        )?;
    }
    if target_digest(&storage::list_in(tx, true)?)? != plan.target_digest {
        return Err(Error::Invalid("rule_transition_target"));
    }
    Ok(true)
}
