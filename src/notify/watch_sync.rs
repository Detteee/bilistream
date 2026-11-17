//! Cluster-wide 开播通知关注列表 (contract “Watch-list cluster sync”).
//!
//! Only `watch.enabled`, `watch.channels` and this
//! record travel. Other notify preferences stay on the node that saved them.
//! The value rides the existing signed openid copy as an optional field, and
//! only toward current supported members. Revision 0 with an empty
//! disabled list is “never saved”: it is not exported and cannot overwrite a
//! peer. Explicit saves create revisions atomically; reads never migrate lists.
//!
//! The same machinery carries the group follow list (`group_watch` and
//! `notify-group-watch`). The two lists are deliberately independent: a
//! private notice never leaks into a group, and a group-only episode never
//! opens a private session. Only the record names, the config member and the
//! channel rules differ, so [`List`] selects them instead of a second copy.

use super::config::{validate_watch_fields, WatchChannel, WatchConfig};
use super::credentials::{SaveError, SaveFailed};
use super::store;
use crate::storage::{Store, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;

pub const WATCH_RECORD: &str = "notify-watch";
pub const GROUP_WATCH_RECORD: &str = "notify-group-watch";

/// Which follow list a call works on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    /// The admin private-chat list (`watch`).
    Private,
    /// The shared group list (`group_watch`): configured names only.
    Group,
}

impl List {
    pub fn record(self) -> &'static str {
        match self {
            Self::Private => WATCH_RECORD,
            Self::Group => GROUP_WATCH_RECORD,
        }
    }

    /// Member name inside `notify-config`.
    pub fn member(self) -> &'static str {
        match self {
            Self::Private => "watch",
            Self::Group => "group_watch",
        }
    }

    fn invalid_kind(self) -> &'static str {
        match self {
            Self::Private => "invalid_watch",
            Self::Group => "invalid_group_watch",
        }
    }

    /// The group list names configured subscriptions only: a manual entry
    /// cannot be resolved on a group card or in the panel's channel picker.
    fn structural(self, watch: &WatchConfig) -> bool {
        validate_watch_fields(watch).is_ok()
            && (self == Self::Private
                || watch
                    .channels
                    .iter()
                    .all(|channel| channel.kind() == "configured"))
    }
}

/// Ordering metadata. The list itself stays in `notify-config.<list>`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchMeta {
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub updated_by: String,
    #[serde(default)]
    pub updated_at: u64,
}

impl WatchMeta {
    /// `(watch_revision, updated_at, updated_by)`. A lower key is ignored.
    pub fn key(&self) -> (u64, u64, &str) {
        (self.revision, self.updated_at, self.updated_by.as_str())
    }
}

/// The follow list as it travels on the signed member copy. Absent when this
/// node has never saved one.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchCopy {
    pub revision: u64,
    pub enabled: bool,
    pub channels: Vec<WatchChannel>,
    #[serde(default)]
    pub updated_by: String,
    #[serde(default)]
    pub updated_at: u64,
}

impl std::fmt::Debug for WatchCopy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchCopy")
            .field("revision", &self.revision)
            .field("enabled", &self.enabled)
            .field("channels", &self.channels.len())
            .field("updated_by", &self.updated_by)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

impl WatchCopy {
    pub fn key(&self) -> (u64, u64, &str) {
        (self.revision, self.updated_at, self.updated_by.as_str())
    }

    fn config(&self) -> WatchConfig {
        WatchConfig {
            enabled: self.enabled,
            channels: self.channels.clone(),
        }
    }
}

/// A follow-list save already validated on the node the panel talked to.
/// The holder stores these entries and does not look them up in its own
/// `channels.json`.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WatchSave {
    #[serde(default)]
    pub base_revision: Option<u64>,
    pub enabled: bool,
    pub channels: Vec<WatchChannel>,
}

impl std::fmt::Debug for WatchSave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchSave")
            .field("base_revision", &self.base_revision)
            .field("enabled", &self.enabled)
            .field("channels", &self.channels.len())
            .finish()
    }
}

impl WatchSave {
    fn config(&self) -> WatchConfig {
        WatchConfig {
            enabled: self.enabled,
            channels: self.channels.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatchOutcome {
    pub revision: u64,
    pub changed: bool,
}

fn bad_meta(list: List) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        match list {
            List::Private => "关注列表同步记录无效",
            List::Group => "群关注列表同步记录无效",
        },
    )
}

fn fail(error: SaveError) -> io::Error {
    io::Error::other(SaveFailed(error))
}

pub fn load_meta(list: List, store: &Store) -> io::Result<WatchMeta> {
    parse_meta(list, store.read(list.record())?)
}

pub(crate) fn load_meta_tx(list: List, tx: &mut Transaction<'_>) -> io::Result<WatchMeta> {
    parse_meta(list, tx.read(list.record())?)
}

pub(crate) fn parse_meta(
    list: List,
    doc: Option<crate::storage::Document>,
) -> io::Result<WatchMeta> {
    match doc {
        Some(doc) => serde_json::from_value(doc.value).map_err(|_| bad_meta(list)),
        None => Ok(WatchMeta::default()),
    }
}

fn write_meta_tx(list: List, tx: &mut Transaction<'_>, meta: &WatchMeta) -> io::Result<()> {
    let value = serde_json::to_value(meta).map_err(|_| {
        io::Error::other(match list {
            List::Private => "关注列表无法保存",
            List::Group => "群关注列表无法保存",
        })
    })?;
    tx.write(list.record(), value)?;
    Ok(())
}

fn config_value_tx(tx: &mut Transaction<'_>) -> io::Result<Value> {
    match tx.read(store::CONFIG_RECORD)? {
        Some(doc) => Ok(doc.value),
        None => serde_json::to_value(super::config::NotifyConfig::default())
            .map_err(|_| io::Error::other("通知设置无法读取")),
    }
}

/// Read one list member of a config document.
///
/// `Ok(None)` means the member is absent. A member that cannot be parsed is an error, never a
/// default: defaulting it produced an empty, disabled list that passed
/// [`List::structural`] and was then exported at the stored revision as a real
/// "clear", which peers accepted — one unreadable local record could wipe the
/// cluster follow list.
fn list_of(list: List, config: &Value) -> io::Result<Option<WatchConfig>> {
    match config.get(list.member()) {
        None => Ok(None),
        Some(value) => serde_json::from_value(value.clone())
            .map(Some)
            .map_err(|_| {
                // Record name and a fixed kind only: serde's text can quote
                // field content (channel names, account ids).
                tracing::warn!(
                    "QQ 关注列表记录无法解析，本轮不导出：record={} kind={}",
                    store::CONFIG_RECORD,
                    list.invalid_kind()
                );
                io::Error::other("关注列表记录无法解析")
            }),
    }
}

fn watch_tx(list: List, tx: &mut Transaction<'_>) -> io::Result<WatchConfig> {
    list_of(list, &config_value_tx(tx)?)?.ok_or_else(|| bad_meta(list))
}

/// Replace only one list member on a freshly read config so an AppID written
/// earlier in this transaction is kept.
fn write_watch_tx(list: List, tx: &mut Transaction<'_>, watch: &WatchConfig) -> io::Result<()> {
    let mut config = config_value_tx(tx)?;
    if !config.is_object() {
        config = serde_json::json!({});
    }
    config[list.member()] = serde_json::to_value(watch).map_err(|_| {
        io::Error::other(match list {
            List::Private => "关注列表无法保存",
            List::Group => "群关注列表无法保存",
        })
    })?;
    tx.write(store::CONFIG_RECORD, config)?;
    Ok(())
}

fn identity_ok(updated_by: &str) -> bool {
    updated_by.len() <= 128 && !updated_by.chars().any(char::is_control)
}

pub(crate) fn export_snapshot(
    list: List,
    snapshot: &std::collections::HashMap<String, crate::storage::Document>,
) -> io::Result<Option<WatchCopy>> {
    let meta = match snapshot.get(list.record()) {
        Some(doc) => serde_json::from_value(doc.value.clone()).map_err(|_| bad_meta(list))?,
        None => WatchMeta::default(),
    };
    if meta.revision == 0 {
        return Ok(None);
    }
    let document = snapshot
        .get(store::CONFIG_RECORD)
        .ok_or_else(|| bad_meta(list))?;
    let watch = list_of(list, &document.value)?.ok_or_else(|| bad_meta(list))?;
    if !list.structural(&watch) || !identity_ok(&meta.updated_by) {
        return Ok(None);
    }
    Ok(Some(WatchCopy {
        revision: meta.revision,
        enabled: watch.enabled,
        channels: watch.channels,
        updated_by: meta.updated_by,
        updated_at: meta.updated_at,
    }))
}

/// Adopt a greater follow list inside the openid copy's transaction.
/// A revision-0 copy and a structurally unusable list are ignored, so they
/// cannot block the openid or the credential set. Configured names are
/// stored as sent; this node may not have their `channels.json` row yet.
/// Equal revisions use `(updated_at, updated_by)` to break partition ties.
pub(crate) fn accept_tx(
    list: List,
    tx: &mut Transaction<'_>,
    copy: &WatchCopy,
) -> io::Result<bool> {
    if copy.revision == 0 || !identity_ok(&copy.updated_by) || !list.structural(&copy.config()) {
        return Ok(false);
    }
    let meta = load_meta_tx(list, tx)?;
    if copy.key() <= meta.key() {
        return Ok(false);
    }
    write_watch_tx(list, tx, &copy.config())?;
    write_meta_tx(
        list,
        tx,
        &WatchMeta {
            revision: copy.revision,
            updated_by: copy.updated_by.clone(),
            updated_at: copy.updated_at,
        },
    )?;
    Ok(true)
}

/// Commit a panel save. The revision bumps only when the list changes.
/// Credential generation and the openid revision are not touched.
pub(crate) fn apply_save_tx(
    list: List,
    tx: &mut Transaction<'_>,
    save: &WatchSave,
    node: &str,
    now: u64,
) -> io::Result<WatchOutcome> {
    let Some(base) = save.base_revision else {
        return Err(fail(SaveError::WatchBaseRequired));
    };
    let next = save.config();
    if !list.structural(&next) || !identity_ok(node) {
        return Err(fail(SaveError::Invalid));
    }
    let meta = load_meta_tx(list, tx)?;
    if base != meta.revision {
        return Err(fail(SaveError::WatchConflict {
            list,
            current: meta.revision,
        }));
    }
    let current = watch_tx(list, tx)?;
    let first_save = meta.revision == 0 && (next.enabled || !next.channels.is_empty());
    if current == next && !first_save {
        return Ok(WatchOutcome {
            revision: meta.revision,
            changed: false,
        });
    }
    write_watch_tx(list, tx, &next)?;
    let revision = meta.revision + 1;
    write_meta_tx(
        list,
        tx,
        &WatchMeta {
            revision,
            updated_by: node.to_string(),
            updated_at: now.max(meta.updated_at),
        },
    )?;
    Ok(WatchOutcome {
        revision,
        changed: true,
    })
}

#[cfg(test)]
pub(crate) fn apply_save(
    list: List,
    store: &Store,
    save: &WatchSave,
    node: &str,
    now: u64,
) -> Result<WatchOutcome, SaveError> {
    let save = save.clone();
    let node = node.to_string();
    store
        .transaction(move |tx| {
            if super::assistant_transition::pending_document(
                tx.read(super::assistant_transition::RECORD)?,
            )? {
                return Err(fail(SaveError::HolderMoved));
            }
            apply_save_tx(list, tx, &save, &node, now)
        })
        .map_err(|error| super::credentials::save_failed(&error).unwrap_or(SaveError::Store))
}

/// Test seam: the list member of a raw config document, `None` when absent.
#[cfg(test)]
pub(crate) fn watch_of(value: &serde_json::Value) -> std::io::Result<Option<WatchConfig>> {
    let Some(member) = value.get("watch") else {
        return Ok(None);
    };
    serde_json::from_value(member.clone())
        .map(Some)
        .map_err(|_| {
            tracing::warn!(
                "QQ 关注列表记录无法解析，本轮不导出：record={} kind={}",
                store::CONFIG_RECORD,
                List::Private.invalid_kind()
            );
            std::io::Error::other("关注列表记录无法解析")
        })
}

#[cfg(test)]
#[path = "watch_sync_tests.rs"]
mod tests;
