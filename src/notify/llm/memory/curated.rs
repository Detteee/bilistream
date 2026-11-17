//! Explicitly authored member notes. Observed names remain in their existing
//! scoped records; automatic learned claims never enter this projection.
use crate::notify::assistant_operations::hash_json;
use crate::notify::scope::{Audience, Domain};
use crate::storage::Store;
use serde::{Deserialize, Serialize};
use std::io;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Note {
    pub id: String,
    pub revision: u64,
    pub audience: Audience,
    pub text: String,
    pub principal: String,
    pub operation_id: String,
    pub at: u64,
    pub enabled: bool,
    pub valid_from: Option<u64>,
    pub expires_at: Option<u64>,
}

pub(super) fn validate(notes: &[Note]) -> io::Result<()> {
    let mut ids = std::collections::HashSet::new();
    if notes.len() > 1024
        || notes.iter().any(|note| {
            !ids.insert(&note.id)
                || note.id.is_empty()
                || note.id.len() > 128
                || note.revision == 0
                || note.at == 0
                || !matches!(note.audience, Audience::Member { .. })
                || !note.audience.valid()
                || note.text.trim().is_empty()
                || note.text.chars().count() > 1600
                || note.principal.is_empty()
                || note.principal.len() > 128
                || note.operation_id.is_empty()
                || note.operation_id.len() > 128
        })
    {
        return Err(super::invalid("人工成员备注无效"));
    }
    Ok(())
}

pub(crate) fn notes(store: &Store, audience: &Audience) -> io::Result<Vec<Note>> {
    let Some(domain) = audience.domain() else {
        return Ok(Vec::new());
    };
    if !crate::notify::scope::audience_current(store, audience) {
        return Ok(Vec::new());
    }
    let all = match domain {
        Domain::QqGroup { .. } => store
            .read(super::MEMORY_RECORD)?
            .map(|doc| super::parse_record(doc.value))
            .transpose()?
            .map(|record| record.notes),
        Domain::BiliRoom { .. } => super::bilibili::load(store)?.map(|record| record.notes),
    };
    let now = crate::storage::now();
    Ok(all
        .unwrap_or_default()
        .into_iter()
        .filter(|note| {
            &note.audience == audience
                && note.enabled
                && note.valid_from.is_none_or(|at| at <= now)
                && note.expires_at.is_none_or(|at| at > now)
        })
        .collect())
}

pub(crate) fn stamp(store: &Store, audience: &Audience) -> io::Result<String> {
    Ok(hash_json(&notes(store, audience)?))
}
