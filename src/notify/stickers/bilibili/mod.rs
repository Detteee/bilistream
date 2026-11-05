//! Native room emotes: compact durable semantics, locally observed permissions.
//! No QQ gallery identity, image files, or account cookies enter this record.
mod catalog;
mod recognition;
#[cfg(test)]
mod tests;

pub(crate) use catalog::{candidates, fresh, history, refresh, view, Native};
pub(crate) use recognition::{recognize_one, working, RecognitionInput};

use super::understand::{ImageFacts, Perspective};
use crate::notify::bot_profile::Stamp;
use crate::storage::Store;
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, io, sync::Arc};

struct Cached {
    store: std::sync::Weak<Store>,
    revision: [Option<u64>; 1],
    record: Option<Arc<Record>>,
}
static CACHE: std::sync::Mutex<Option<Cached>> = std::sync::Mutex::new(None);

pub(crate) const RECORD: &str = "bilibili_emotes.sealed.json";
pub(crate) const MAX_BYTES: usize = 512 * 1024;
const MAX_ENTRIES: usize = 128;
const MAX_MEANINGS: usize = 256;
const FACT_SCHEMA: u8 = 1;
pub(crate) type Guard = Arc<dyn Fn() -> bool + Send + Sync>;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    pub emoticon_unique: String,
    pub name: String,
    pub package: String,
    pub url: String,
    pub enabled: bool,
    pub content_hash: Option<String>,
    pub usage: String,
    pub perspective: Perspective,
    pub review: bool,
    epoch: u64,
    pending: bool,
    requested: bool,
    force: bool,
    attempts: u8,
    retry_at: u64,
    error: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Meaning {
    hash: String,
    schema: u8,
    facts: ImageFacts,
    at: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub schema: u8,
    pub stamp: Stamp,
    pub room_id: u64,
    pub updated_at: u64,
    pub entries: Vec<Entry>,
    meanings: Vec<Meaning>,
}

impl Default for Record {
    fn default() -> Self {
        Self {
            schema: 1,
            stamp: Stamp::default(),
            room_id: 0,
            updated_at: 0,
            entries: Vec::new(),
            meanings: Vec::new(),
        }
    }
}

impl Record {
    pub(crate) fn validate(&self) -> io::Result<()> {
        let mut keys = HashSet::new();
        let mut hashes = HashSet::new();
        if self.schema != 1
            || self.stamp.writer.len() > 128
            || self.entries.len() > MAX_ENTRIES
            || self.meanings.len() > MAX_MEANINGS
            || (self.room_id == 0 && !self.entries.is_empty())
            || self.entries.iter().any(|row| {
                !valid_unique(&row.emoticon_unique)
                    || !keys.insert(&row.emoticon_unique)
                    || row.name != clean(&row.name, 64)
                    || row.package != clean(&row.package, 64)
                    || row.usage != clean(&row.usage, 160)
                    || row.error.len() > 120
                    || row
                        .content_hash
                        .as_ref()
                        .is_some_and(|hash| !valid_hash(hash))
                    || row.attempts > 2
                    || catalog::image_url(&row.url).as_deref() != Some(&row.url)
            })
            || self.meanings.iter().any(|row| {
                !valid_hash(&row.hash)
                    || !hashes.insert((&row.hash, row.schema))
                    || row.schema != FACT_SCHEMA
                    || !row.facts.valid()
            })
            || serde_json::to_vec(self).map_err(io::Error::other)?.len() > MAX_BYTES
        {
            return Err(invalid("房间表情记录无效或超过上限"));
        }
        Ok(())
    }

    fn facts(&self, hash: Option<&str>) -> Option<&ImageFacts> {
        let hash = hash?;
        self.meanings
            .iter()
            .find(|row| row.hash == hash && row.schema == FACT_SCHEMA)
            .map(|row| &row.facts)
    }

    fn remember(&mut self, hash: String, facts: ImageFacts, at: u64) {
        self.meanings
            .retain(|row| row.hash != hash || row.schema != FACT_SCHEMA);
        self.meanings.push(Meaning {
            hash,
            schema: FACT_SCHEMA,
            facts,
            at,
        });
        // Prefer evicting facts no longer referenced by this bounded directory.
        while self.meanings.len() > MAX_MEANINGS {
            let index = self
                .meanings
                .iter()
                .enumerate()
                .min_by_key(|(_, meaning)| {
                    (
                        self.entries
                            .iter()
                            .any(|entry| entry.content_hash.as_deref() == Some(&meaning.hash)),
                        meaning.at,
                    )
                })
                .map(|(index, _)| index)
                .unwrap_or(0);
            self.meanings.remove(index);
        }
    }
}

pub(crate) fn load(store: &Store) -> io::Result<Option<Record>> {
    store
        .read(RECORD)?
        .filter(|doc| !doc.value.is_null())
        .map(|doc| {
            let record: Record = serde_json::from_value(doc.value).map_err(io::Error::other)?;
            record.validate()?;
            Ok(record)
        })
        .transpose()
}

/// One installation-sized snapshot. Hot history/candidate/send checks only
/// compare the committed revision; no repeated JSON clone/validation per chat.
fn cached(store: &Arc<Store>) -> io::Result<Option<Arc<Record>>> {
    let mut held = CACHE.lock().unwrap_or_else(|p| p.into_inner());
    if held
        .as_ref()
        .is_some_and(|entry| !std::ptr::eq(entry.store.as_ptr(), store.as_ref()))
    {
        *held = None;
    }
    let changed =
        store.read_many_if_changed(&[RECORD], held.as_ref().map(|entry| &entry.revision))?;
    if let Some(snapshot) = changed {
        let parsed = snapshot
            .documents
            .get(RECORD)
            .filter(|doc| !doc.value.is_null())
            .map(|doc| {
                let record: Record =
                    serde_json::from_value(doc.value.clone()).map_err(io::Error::other)?;
                record.validate()?;
                Ok(Arc::new(record))
            })
            .transpose();
        match parsed {
            Ok(record) => {
                *held = Some(Cached {
                    store: Arc::downgrade(store),
                    revision: snapshot.revisions,
                    record,
                })
            }
            Err(error) => {
                *held = None;
                return Err(error);
            }
        }
    }
    Ok(held.as_ref().and_then(|entry| entry.record.clone()))
}

fn mutate<T: Send + 'static>(
    store: &Store,
    writer: &str,
    current: Guard,
    change: impl FnOnce(&mut Record) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let writer = writer.to_owned();
    store.transaction(move |tx| {
        if !current() {
            return Err(conflict("助手节点或账号已变化"));
        }
        let mut record: Record = tx
            .read(RECORD)?
            .filter(|doc| !doc.value.is_null())
            .map(|doc| serde_json::from_value(doc.value).map_err(io::Error::other))
            .transpose()?
            .unwrap_or_default();
        record.validate()?;
        let result = change(&mut record)?;
        record.stamp.revision = record
            .stamp
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("表情版本已用尽"))?;
        record.stamp.writer = writer;
        // Both counts and encoded size are hard ceilings. Automatic facts can
        // be reclaimed; manually edited directory rows are never silently lost.
        while !record.meanings.is_empty()
            && serde_json::to_vec(&record).map_err(io::Error::other)?.len() > MAX_BYTES
        {
            let index = record
                .meanings
                .iter()
                .enumerate()
                .min_by_key(|(_, meaning)| {
                    (
                        record.entries.iter().any(|entry| {
                            entry.content_hash.as_deref() == Some(meaning.hash.as_str())
                        }),
                        meaning.at,
                    )
                })
                .map(|(index, _)| index)
                .unwrap_or(0);
            record.meanings.remove(index);
        }
        record.validate()?;
        if !current() {
            return Err(conflict("助手节点或账号已变化"));
        }
        tx.write(
            RECORD,
            serde_json::to_value(record).map_err(io::Error::other)?,
        )?;
        Ok(result)
    })
}

/// Authentication and elected-holder recovery are enforced by the sync caller.
/// Permissions are process-local and are never imported from a peer.
pub(crate) fn accept(
    store: &Store,
    incoming: &Record,
    member: &crate::notify::openid_sync::MemberGuard,
    config_revision: Option<u64>,
    current: Guard,
) -> io::Result<bool> {
    incoming.validate()?;
    if incoming.stamp.revision == 0 || incoming.stamp.writer.is_empty() {
        return Err(invalid("表情版本无效"));
    }
    let incoming = incoming.clone();
    let member = member.clone();
    store.transaction(move |tx| {
        member.check(tx)?;
        if tx.revision("config.json")? != config_revision || !current() {
            return Err(conflict("助手节点已变化"));
        }
        let held: Option<Record> = tx
            .read(RECORD)?
            .filter(|doc| !doc.value.is_null())
            .map(|doc| serde_json::from_value(doc.value).map_err(io::Error::other))
            .transpose()?;
        if held
            .as_ref()
            .is_some_and(|held| held.stamp >= incoming.stamp)
        {
            return Ok(false);
        }
        tx.write(
            RECORD,
            serde_json::to_value(incoming).map_err(io::Error::other)?,
        )?;
        Ok(true)
    })
}

#[derive(Clone)]
pub(crate) struct Edit {
    pub expected_revision: u64,
    pub unique: String,
    pub enabled: bool,
    pub usage: String,
    pub perspective: Perspective,
}

pub(crate) fn edit(store: &Store, writer: &str, edit: Edit, current: Guard) -> io::Result<()> {
    if !valid_unique(&edit.unique) || edit.usage.chars().count() > 160 {
        return Err(invalid("表情用途最多160字"));
    }
    mutate(store, writer, current, move |record| {
        if record.stamp.revision != edit.expected_revision {
            return Err(conflict("表情目录已更新，请刷新后重试"));
        }
        let entry = record
            .entries
            .iter_mut()
            .find(|row| row.emoticon_unique == edit.unique)
            .ok_or_else(|| conflict("表情已不在当前房间目录中"))?;
        entry.usage = clean(&edit.usage, 160);
        entry.perspective = edit.perspective;
        entry.enabled = edit.enabled;
        entry.review = false;
        entry.epoch = entry
            .epoch
            .checked_add(1)
            .ok_or_else(|| invalid("表情版本已用尽"))?;
        // A deliberate manual meaning is usable without Image View. An old
        // automatic job may not later replace this decision.
        if !entry.usage.is_empty() {
            entry.pending = false;
            entry.requested = false;
            entry.force = false;
            entry.error.clear();
        } else if entry.content_hash.is_none() {
            entry.pending = true;
            entry.attempts = 0;
            entry.retry_at = 0;
        }
        Ok(())
    })
}

pub(crate) fn queue(
    store: &Store,
    writer: &str,
    expected: u64,
    unique: Option<String>,
    current: Guard,
) -> io::Result<()> {
    mutate(store, writer, current, move |record| {
        if record.stamp.revision != expected {
            return Err(conflict("表情目录已更新，请刷新后重试"));
        }
        if unique.as_ref().is_some_and(|unique| {
            !record
                .entries
                .iter()
                .any(|row| &row.emoticon_unique == unique)
        }) {
            return Err(conflict("表情已不在目录中"));
        }
        for entry in &mut record.entries {
            if unique
                .as_ref()
                .map_or(entry.pending || entry.content_hash.is_none(), |unique| {
                    unique == &entry.emoticon_unique
                })
            {
                entry.epoch = entry
                    .epoch
                    .checked_add(1)
                    .ok_or_else(|| invalid("表情版本已用尽"))?;
                entry.pending = true;
                entry.requested = true;
                entry.force = unique.is_some();
                entry.attempts = 0;
                entry.retry_at = 0;
                entry.error.clear();
            }
        }
        Ok(())
    })
}

fn valid_unique(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}
fn valid_hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}
fn clean(value: &str, limit: usize) -> String {
    crate::notify::llm::prompt::clean_image_description(&crate::notify::format::plain_text(value))
        .chars()
        .take(limit)
        .collect::<String>()
        .trim()
        .to_owned()
}
fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}
fn conflict(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, message)
}
