//! Explicit operator rules. Automatic learning has no write authority here.
mod storage;
#[cfg(test)]
mod tests;
mod transition;

use std::collections::BTreeMap;

use rusqlite::{Connection, Transaction};
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::notify::llm::knowledge;
use crate::notify::{
    assistant_error::Error,
    assistant_operations as operations,
    scope::{self, Audience},
};
use crate::storage::Store;

pub(crate) use storage::{initialize, restore_in, retain_staged_in, validate_inventory_in};
pub(crate) use transition::{
    apply_in as apply_transition_in, preview_in as preview_transition_in, RuleTransition,
};

const MAX_RULES: usize = 256;
const MAX_TEXT_BYTES: usize = 8192;
const MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;

pub(crate) fn normalize_literal(text: &str) -> String {
    text.chars()
        .filter(|character| {
            !matches!(*character,
        '\u{00ad}' | '\u{034f}' | '\u{061c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' |
        '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
        })
        .nfc()
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum RuleKind {
    Instruction,
    ForbiddenLiteral,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rule {
    pub id: String,
    pub revision: u64,
    pub audience: Audience,
    pub kind: RuleKind,
    pub text: String,
    pub enabled: bool,
    pub deleted: bool,
    pub principal: String,
    pub operation_id: String,
    pub source_excerpt: String,
    pub created_at: u64,
    pub updated_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveRequest {
    pub operation: operations::OperationKey,
    pub id: String,
    pub expected_revision: u64,
    pub audience: Audience,
    pub kind: RuleKind,
    pub text: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeleteRequest {
    pub operation: operations::OperationKey,
    pub id: String,
    pub expected_revision: u64,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct Correction {
    pub operation: operations::OperationKey,
    pub audience: Audience,
    pub kind: RuleKind,
    pub text: String,
    pub enabled: bool,
    pub principal: String,
    pub source_excerpt: String,
}

fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_-".contains(&byte))
}

fn valid_scope(audience: &Audience) -> bool {
    matches!(audience, Audience::Global | Audience::Conversation { .. }) && audience.valid()
}

fn validate(rule: &Rule) -> Result<(), Error> {
    if !valid_id(&rule.id)
        || rule.revision == 0
        || rule.revision > i64::MAX as u64
        || !valid_scope(&rule.audience)
        || rule.text.trim().is_empty()
        || rule.text.len() > MAX_TEXT_BYTES
        || rule
            .text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        || rule.deleted && rule.enabled
        || !valid_id(&rule.principal)
        || !valid_id(&rule.operation_id)
        || rule.source_excerpt.len() > 4096
        || rule.created_at > rule.updated_at
        || rule.updated_at > i64::MAX as u64
    {
        return Err(Error::Invalid("assistant_rule"));
    }
    Ok(())
}

fn advance(revision: u64) -> Result<u64, Error> {
    revision
        .checked_add(1)
        .filter(|value| *value <= i64::MAX as u64)
        .ok_or(Error::Capacity("rule_revision"))
}

pub(crate) fn list(store: &Store) -> Result<Vec<Rule>, Error> {
    storage::list_in(&knowledge::open(store)?, false)
}

pub(crate) fn fingerprints(store: &Store) -> Result<BTreeMap<String, String>, Error> {
    fingerprints_in(&knowledge::open(store)?)
}

fn fingerprints_in(conn: &Connection) -> Result<BTreeMap<String, String>, Error> {
    let mut groups = BTreeMap::<String, Vec<(String, u64)>>::new();
    for rule in storage::list_in(conn, false)?
        .into_iter()
        .filter(|rule| rule.enabled)
    {
        groups
            .entry(operations::hash_json(&rule.audience))
            .or_default()
            .push((rule.id, rule.revision));
    }
    Ok(groups
        .into_iter()
        .map(|(scope, mut entries)| {
            entries.sort();
            (scope, operations::hash_json(&entries))
        })
        .collect())
}

pub(crate) fn for_audience(store: &Store, audience: &Audience) -> Result<Vec<Rule>, Error> {
    if !valid_scope(audience) || !scope::audience_current(store, audience) {
        return Err(Error::Revoked);
    }
    let conn = knowledge::open(store)?;
    let result = storage::list_in(&conn, false)?
        .into_iter()
        .filter(|rule| rule.enabled && rule.audience.permits(audience))
        .collect();
    if !scope::audience_current(store, audience) {
        return Err(Error::Revoked);
    }
    Ok(result)
}

fn outcome(
    tx: &Transaction<'_>,
    operation: &operations::OperationKey,
    kind: &str,
    payload: &impl Serialize,
    rule: &Rule,
) -> Result<operations::OperationReceipt, Error> {
    storage::save_in(tx, rule)?;
    operations::operation_finish_in(
        tx,
        operation,
        kind,
        payload,
        operations::OperationResult::Entries {
            entries: vec![operations::EntryVersion {
                id: rule.id.clone(),
                revision: rule.revision,
            }],
        },
    )
}

pub(crate) fn save(
    store: &Store,
    request: &SaveRequest,
    current: &dyn Fn() -> bool,
) -> Result<operations::OperationReceipt, Error> {
    if !valid_scope(&request.audience) {
        return Err(Error::Invalid("rule_scope"));
    }
    let guard = || current() && scope::audience_current(store, &request.audience);
    operations::ensure_operation_capacity(store, &request.operation, &guard)?;
    knowledge::replication::edit_with_guarded(store, &guard, |tx| {
        if let Some(receipt) =
            operations::operation_begin_in(tx, &request.operation, "rule_save", request)?
        {
            return Ok(receipt);
        }
        let id = if request.id.is_empty() {
            format!("rule_{}", operations::hash_json(&request.operation))
        } else {
            request.id.clone()
        };
        let before = storage::get_in(tx, &id)?;
        if !request.id.is_empty() && before.is_none() {
            return Err(Error::NotFound);
        }
        let actual = before.as_ref().map_or(0, |rule| rule.revision);
        if actual != request.expected_revision {
            return Err(Error::Conflict(actual));
        }
        if before.as_ref().is_some_and(|rule| rule.deleted) {
            return Err(Error::NotFound);
        }
        let at = crate::storage::now();
        let rule = Rule {
            id,
            revision: advance(actual)?,
            audience: request.audience.clone(),
            kind: request.kind,
            text: request.text.trim().into(),
            enabled: request.enabled,
            deleted: false,
            principal: "webui_operator".into(),
            operation_id: request.operation.id.clone(),
            source_excerpt: String::new(),
            created_at: before.map_or(at, |rule| rule.created_at),
            updated_at: at,
        };
        outcome(tx, &request.operation, "rule_save", request, &rule)
    })
}

pub(crate) fn delete(
    store: &Store,
    request: &DeleteRequest,
    current: &dyn Fn() -> bool,
) -> Result<operations::OperationReceipt, Error> {
    operations::ensure_operation_capacity(store, &request.operation, current)?;
    knowledge::replication::edit_with_guarded(store, current, |tx| {
        if let Some(receipt) =
            operations::operation_begin_in(tx, &request.operation, "rule_delete", request)?
        {
            return Ok(receipt);
        }
        let mut rule = storage::get_in(tx, &request.id)?.ok_or(Error::NotFound)?;
        if rule.revision != request.expected_revision {
            return Err(Error::Conflict(rule.revision));
        }
        rule.revision = advance(rule.revision)?;
        rule.deleted = true;
        rule.enabled = false;
        rule.updated_at = crate::storage::now();
        rule.principal = "webui_operator".into();
        rule.operation_id = request.operation.id.clone();
        outcome(tx, &request.operation, "rule_delete", request, &rule)
    })
}

pub(crate) fn correct(
    store: &Store,
    request: &Correction,
    current: &dyn Fn() -> bool,
) -> Result<operations::OperationReceipt, Error> {
    if !valid_scope(&request.audience) {
        return Err(Error::Invalid("rule_scope"));
    }
    let guard = || current() && scope::audience_current(store, &request.audience);
    operations::ensure_operation_capacity(store, &request.operation, &guard)?;
    knowledge::replication::edit_with_guarded(store, &guard, |tx| {
        if let Some(receipt) =
            operations::operation_begin_in(tx, &request.operation, "rule_correction", request)?
        {
            return Ok(receipt);
        }
        let mut matching = storage::list_in(tx, true)?.into_iter().filter(|rule| {
            rule.audience == request.audience
                && rule.kind == request.kind
                && if rule.kind == RuleKind::ForbiddenLiteral {
                    normalize_literal(&rule.text) == normalize_literal(&request.text)
                } else {
                    rule.text == request.text
                }
        });
        let before = matching.next();
        if matching.next().is_some() {
            return Err(Error::Invalid("ambiguous_rule_correction"));
        }
        let id = before
            .as_ref()
            .map(|rule| rule.id.clone())
            .unwrap_or_else(|| {
                format!(
                    "rule_{}",
                    operations::hash_json(&(&request.audience, request.kind, &request.text))
                )
            });
        let at = crate::storage::now();
        let rule = Rule {
            id,
            revision: advance(before.as_ref().map_or(0, |rule| rule.revision))?,
            audience: request.audience.clone(),
            kind: request.kind,
            text: request.text.clone(),
            enabled: request.enabled,
            deleted: false,
            principal: request.principal.clone(),
            operation_id: request.operation.id.clone(),
            source_excerpt: request.source_excerpt.clone(),
            created_at: before.map_or(at, |rule| rule.created_at),
            updated_at: at,
        };
        outcome(tx, &request.operation, "rule_correction", request, &rule)
    })
}

pub(crate) fn baseline_in(conn: &Connection) -> Result<BTreeMap<String, Rule>, Error> {
    Ok(storage::list_in(conn, true)?
        .into_iter()
        .map(|rule| (rule.id.clone(), rule))
        .collect())
}

pub(crate) fn validate_transition_in(
    conn: &Connection,
    before: &BTreeMap<String, Rule>,
) -> Result<(), Error> {
    validate_inventory_in(conn)?;
    let current = baseline_in(conn)?;
    if before.iter().any(|(id, old)| {
        current.get(id).is_none_or(|next| {
            next.revision < old.revision
                || next.revision == old.revision && next != old
                || next.created_at != old.created_at
        })
    }) {
        return Err(Error::Invalid("rule_replica_downgrade"));
    }
    Ok(())
}
