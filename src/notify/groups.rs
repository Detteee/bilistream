//! QQ 群名册 (design "Group roster").
//!
//! The official OpenAPI has no "list the groups the bot is in" endpoint, so
//! the only ids the bot can send to are the ones the gateway reported
//! (`GROUP_ADD_ROBOT`, `GROUP_MSG_RECEIVE`, `GROUP_AT_MESSAGE_CREATE`).
//! `GROUP_DEL_ROBOT` flips `present`; a group that leaves keeps its local id
//! and checkbox, it just stops receiving notices.
//!
//! The record `notify-groups` is sealed like `notify-openid`: it is not in
//! `storage::NAMES`, and its openids never leave the store, the signed peer
//! copy or the QQ API call. The panel never sees an openid.
//!
//! A display name is optional: the whitelisted `GET /v2/groups/{id}/info`
//! fills it on discovery when the bot is allowed to call that endpoint, and
//! the panel can set one by hand otherwise. Without either, the label stays
//! `群 {local_id}`.

use crate::storage::{Store, Transaction};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::io;

pub const GROUPS_RECORD: &str = "notify-groups";
/// The panel can tick at most this many groups; 查询 needs no tick.
pub const MAX_ENABLED_GROUPS: usize = 50;
/// Manual group names are clipped to this many characters.
pub const MAX_GROUP_NAME_CHARS: usize = 40;

fn default_present() -> bool {
    true
}

fn default_active() -> bool {
    true
}

/// One discovered group. `enabled` belongs to the shared bot profile; legacy
/// roster-only copies retain local ticks. `active` follows official QQ events.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupEntry {
    pub local_id: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub openid: String,
    #[serde(default)]
    pub discovered_at: u64,
    #[serde(default)]
    pub last_seen_at: u64,
    #[serde(default = "default_present")]
    pub present: bool,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_active")]
    pub active: bool,
    /// The group assistant's own tick, on top of `enabled`. Off by default: a
    /// group that only wants notices never pays for a relay call.
    #[serde(default)]
    pub assistant: bool,
    /// `group_name` from the info endpoint or a panel rename. Never secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl std::fmt::Debug for GroupEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroupEntry")
            .field("local_id", &self.local_id)
            .field("openid", &if self.openid.is_empty() { "" } else { "<set>" })
            .field("discovered_at", &self.discovered_at)
            .field("last_seen_at", &self.last_seen_at)
            .field("present", &self.present)
            .field("enabled", &self.enabled)
            .field("active", &self.active)
            .field("assistant", &self.assistant)
            .field("name", &self.name)
            .finish()
    }
}

impl GroupEntry {
    /// `群 {local_id}`: the stable label the logs and the fallback use.
    pub fn label(&self) -> String {
        format!("群 {}", self.local_id)
    }

    /// What the panel shows: the known name, else the stable label.
    pub fn display(&self) -> String {
        self.name.clone().unwrap_or_else(|| self.label())
    }

    /// The send target, with the openid the API needs.
    fn target(&self) -> Option<(u32, &str)> {
        (self.present && self.enabled && self.active && !self.openid.is_empty())
            .then_some((self.local_id, self.openid.as_str()))
    }

    /// Passive 「查询」: still in the group. The panel tick and 主动发言
    /// only gate live notices.
    fn queryable(&self) -> Option<(u32, &str)> {
        (self.present && !self.openid.is_empty()).then_some((self.local_id, self.openid.as_str()))
    }

    /// Where the assistant may answer: a group that asked for notices *and*
    /// ticked the assistant, and is still reachable.
    fn assistable(&self) -> Option<(u32, &str)> {
        self.target().filter(|_| self.assistant)
    }
}

/// The whole roster with its ordering metadata.
#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Roster {
    #[serde(default)]
    pub revision: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated_by: String,
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub groups: Vec<GroupEntry>,
}

impl std::fmt::Debug for Roster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Roster")
            .field("revision", &self.revision)
            .field("updated_by", &self.updated_by)
            .field("updated_at", &self.updated_at)
            .field("groups", &self.groups)
            .finish()
    }
}

/// The roster as it travels to the other current members on the signed copy.
/// `enabled` is carried so the panel can show the same list everywhere; the
/// receiver keeps its own tick for every id it already knows.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupCopy {
    pub revision: u64,
    #[serde(default)]
    pub updated_by: String,
    #[serde(default)]
    pub updated_at: u64,
    pub groups: Vec<GroupEntry>,
}

impl std::fmt::Debug for GroupCopy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroupCopy")
            .field("revision", &self.revision)
            .field("updated_by", &self.updated_by)
            .field("updated_at", &self.updated_at)
            .field("groups", &self.groups.len())
            .finish()
    }
}

impl GroupCopy {
    pub fn key(&self) -> (u64, u64, &str) {
        (self.revision, self.updated_at, self.updated_by.as_str())
    }
}

impl Roster {
    pub fn key(&self) -> (u64, u64, &str) {
        (self.revision, self.updated_at, self.updated_by.as_str())
    }

    /// Panel view. No openid, by contract.
    pub fn view(&self) -> Vec<Value> {
        self.groups
            .iter()
            .map(|entry| {
                serde_json::json!({
                    "local_id": entry.local_id,
                    "label": entry.label(),
                    "discovered_at": entry.discovered_at,
                    "last_seen_at": entry.last_seen_at,
                    "enabled": entry.enabled,
                    "present": entry.present,
                    "active": entry.active,
                    "assistant": entry.assistant,
                    "name": entry.name,
                })
            })
            .collect()
    }

    /// `enabled && present && active`: the groups a live notice goes to.
    pub fn targets(&self) -> Vec<(u32, &str)> {
        self.groups.iter().filter_map(GroupEntry::target).collect()
    }

    /// Same filter as `targets`, plus the panel display name for 系统日志.
    pub fn live_targets(&self) -> Vec<(u32, &str, String)> {
        self.groups
            .iter()
            .filter_map(|entry| {
                entry
                    .target()
                    .map(|(local_id, openid)| (local_id, openid, entry.display()))
            })
            .collect()
    }

    /// A still-present group for a passive 「查询」. New finds start
    /// unticked; the first @查询 still has to answer.
    pub fn query_target(&self, openid: &str) -> Option<(u32, &str)> {
        self.groups
            .iter()
            .find_map(|entry| entry.queryable().filter(|(_, target)| *target == openid))
    }

    /// How many groups the operator ticked for the assistant. Used only by the
    /// one startup line that explains silence.
    pub fn assistant_count(&self) -> usize {
        self.groups
            .iter()
            .filter(|entry| entry.assistable().is_some())
            .count()
    }

    pub fn target_ids(&self) -> Vec<u32> {
        self.targets().into_iter().map(|(id, _)| id).collect()
    }

    /// The group whose assistant may answer this @, if the operator ticked it.
    pub fn assistant_target(&self, openid: &str) -> Option<(u32, &str)> {
        self.groups
            .iter()
            .find_map(|entry| entry.assistable().filter(|(_, target)| *target == openid))
    }

    pub fn openid(&self, local_id: u32) -> Option<&str> {
        self.groups
            .iter()
            .find(|entry| entry.local_id == local_id)
            .map(|entry| entry.openid.as_str())
            .filter(|openid| !openid.is_empty())
    }
}

fn bad_record() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "QQ 群名册记录无法读取")
}

pub(crate) fn parse_roster(doc: Option<crate::storage::Document>) -> io::Result<Roster> {
    match doc {
        Some(doc) => serde_json::from_value(doc.value).map_err(|_| bad_record()),
        None => Ok(Roster::default()),
    }
}

pub fn load(store: &Store) -> io::Result<Roster> {
    parse_roster(store.read(GROUPS_RECORD)?)
}

pub(crate) fn load_tx(tx: &mut Transaction<'_>) -> io::Result<Roster> {
    parse_roster(tx.read(GROUPS_RECORD)?)
}

fn write_tx(tx: &mut Transaction<'_>, roster: &Roster) -> io::Result<()> {
    let value = serde_json::to_value(roster).map_err(|_| io::Error::other("QQ 群名册无法保存"))?;
    tx.write(GROUPS_RECORD, value)?;
    Ok(())
}

fn next_id(roster: &Roster) -> u32 {
    roster
        .groups
        .iter()
        .map(|entry| entry.local_id)
        .max()
        .unwrap_or(0)
        .saturating_add(1)
}

/// What a gateway event did to the roster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Changed {
    pub local_id: Option<u32>,
    /// The record changed; peers need a push and the panel a reload.
    pub changed: bool,
}

/// A group is (or is still) visible to the bot. Idempotent; keeps the tick.
pub fn discovered(store: &Store, openid: &str, at: u64, writer: &str) -> io::Result<Changed> {
    let openid = openid.to_string();
    let writer = writer.to_string();
    super::bot_profile::mutate_roster(store, move |tx| {
        let mut roster = load_tx(tx)?;
        let local_id = match roster
            .groups
            .iter_mut()
            .find(|entry| entry.openid == openid)
        {
            Some(entry) => {
                if entry.present && entry.active && entry.last_seen_at >= at {
                    return Ok(Changed {
                        local_id: Some(entry.local_id),
                        changed: false,
                    });
                }
                let id = entry.local_id;
                entry.present = true;
                entry.active = true;
                entry.last_seen_at = entry.last_seen_at.max(at);
                id
            }
            None => {
                let id = next_id(&roster);
                roster.groups.push(GroupEntry {
                    local_id: id,
                    openid: openid.clone(),
                    discovered_at: at,
                    last_seen_at: at,
                    present: true,
                    enabled: false,
                    active: true,
                    assistant: false,
                    name: None,
                });
                id
            }
        };
        bump(&mut roster, writer, at);
        write_tx(tx, &roster)?;
        Ok(Changed {
            local_id: Some(local_id),
            changed: true,
        })
    })
}

/// `GROUP_DEL_ROBOT`: stop sending, keep the id and the tick.
pub fn left(store: &Store, openid: &str, at: u64, writer: &str) -> io::Result<Changed> {
    let openid = openid.to_string();
    let writer = writer.to_string();
    super::bot_profile::mutate_roster(store, move |tx| {
        let mut roster = load_tx(tx)?;
        let Some(entry) = roster
            .groups
            .iter_mut()
            .find(|entry| entry.openid == openid)
        else {
            return Ok(Changed {
                local_id: None,
                changed: false,
            });
        };
        if !entry.present {
            return Ok(Changed {
                local_id: Some(entry.local_id),
                changed: false,
            });
        }
        entry.present = false;
        entry.last_seen_at = entry.last_seen_at.max(at);
        let local_id = entry.local_id;
        bump(&mut roster, writer, at);
        write_tx(tx, &roster)?;
        Ok(Changed {
            local_id: Some(local_id),
            changed: true,
        })
    })
}

/// `GROUP_MSG_REJECT`: the group switched active messages off. We stop
/// spending active quota there until `GROUP_MSG_RECEIVE` turns it back on.
pub fn rejected(store: &Store, openid: &str, at: u64, writer: &str) -> io::Result<Changed> {
    let openid = openid.to_string();
    let writer = writer.to_string();
    super::bot_profile::mutate_roster(store, move |tx| {
        let mut roster = load_tx(tx)?;
        let Some(entry) = roster
            .groups
            .iter_mut()
            .find(|entry| entry.openid == openid)
        else {
            return Ok(Changed {
                local_id: None,
                changed: false,
            });
        };
        if !entry.active {
            return Ok(Changed {
                local_id: Some(entry.local_id),
                changed: false,
            });
        }
        entry.active = false;
        let local_id = entry.local_id;
        bump(&mut roster, writer, at);
        write_tx(tx, &roster)?;
        Ok(Changed {
            local_id: Some(local_id),
            changed: true,
        })
    })
}

/// Trim, drop control characters and collapse whitespace: the value is shown
/// in the panel and (for the auto path) came from an external API.
pub fn clean_group_name(raw: &str) -> Option<String> {
    let mut cleaned = String::new();
    let mut space = false;
    for character in raw.trim().chars() {
        if character.is_control() {
            space = !cleaned.is_empty();
            continue;
        }
        if character.is_whitespace() {
            space = !cleaned.is_empty();
            continue;
        }
        if space {
            cleaned.push(' ');
            space = false;
        }
        cleaned.push(character);
        if cleaned.chars().count() >= MAX_GROUP_NAME_CHARS {
            break;
        }
    }
    (!cleaned.is_empty()).then_some(cleaned)
}

fn apply_name(roster: &mut Roster, local_id: u32, name: Option<String>) -> Result<bool, SaveError> {
    let Some(entry) = roster
        .groups
        .iter_mut()
        .find(|entry| entry.local_id == local_id)
    else {
        return Err(SaveError::Invalid);
    };
    if entry.name == name {
        return Ok(false);
    }
    entry.name = name;
    Ok(true)
}

/// A whitelisted `group_name` answer. Only fills an empty name: a panel
/// rename always wins and is never overwritten by the next discovery.
pub fn set_auto_name(
    store: &Store,
    local_id: u32,
    name: &str,
    writer: &str,
    at: u64,
) -> io::Result<bool> {
    let Some(name) = clean_group_name(name) else {
        return Ok(false);
    };
    let writer = writer.to_string();
    super::bot_profile::mutate_roster(store, move |tx| {
        let mut roster = load_tx(tx)?;
        let Some(entry) = roster
            .groups
            .iter_mut()
            .find(|entry| entry.local_id == local_id)
        else {
            return Ok(false);
        };
        if entry.name.is_some() {
            return Ok(false);
        }
        entry.name = Some(name.clone());
        bump(&mut roster, writer, at);
        write_tx(tx, &roster)?;
        Ok(true)
    })
}

fn bump(roster: &mut Roster, writer: String, at: u64) {
    roster.revision = roster.revision.saturating_add(1);
    roster.updated_by = writer;
    roster.updated_at = at.max(roster.updated_at);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SaveError {
    /// 409 `group_roster_conflict`: the page loaded an older revision.
    Conflict { current: u64 },
    /// 400 `group_roster_invalid`: unknown id or more than 50 ticked.
    Invalid,
    /// 500: nothing was applied.
    Store,
    /// The logical bot has moved or a newer profile is being applied.
    Refused { code: String, owner: Option<String> },
}

/// `PUT /api/notify/groups`: replace the ticks, one transaction.
pub fn save_enabled(
    store: &Store,
    revision: u64,
    enabled: &[(u32, bool)],
    writer: &str,
    at: u64,
) -> Result<Roster, SaveError> {
    save_changes(
        store,
        revision,
        RosterEdit {
            enabled,
            ..RosterEdit::default()
        },
        writer,
        at,
    )
}

/// One panel save: the notice ticks, the assistant ticks and an optional
/// rename. Grouped in a struct because the two tick lists have the same type
/// and are easy to swap at a call site.
#[derive(Default)]
pub struct RosterEdit<'a> {
    pub enabled: &'a [(u32, bool)],
    pub assistant: &'a [(u32, bool)],
    pub rename: Option<(u32, Option<String>)>,
}

/// Ticks and an optional rename in one revision-checked transaction.
pub fn save_changes(
    store: &Store,
    revision: u64,
    edit: RosterEdit<'_>,
    writer: &str,
    at: u64,
) -> Result<Roster, SaveError> {
    let RosterEdit {
        enabled,
        assistant,
        rename,
    } = edit;
    let enabled: HashMap<u32, bool> = enabled.iter().copied().collect();
    let assistant: HashMap<u32, bool> = assistant.iter().copied().collect();
    let writer = writer.to_string();
    let saved = super::bot_profile::mutate_roster(store, move |tx| {
        let mut roster = load_tx(tx)?;
        if revision != roster.revision {
            return Err(fail(SaveError::Conflict {
                current: roster.revision,
            }));
        }
        let unknown = |ticks: &HashMap<u32, bool>| {
            ticks
                .keys()
                .any(|id| !roster.groups.iter().any(|entry| entry.local_id == *id))
        };
        if unknown(&enabled) || unknown(&assistant) {
            return Err(fail(SaveError::Invalid));
        }
        let mut changed = false;
        for entry in &mut roster.groups {
            if let Some(value) = enabled.get(&entry.local_id) {
                changed |= *value != entry.enabled;
                entry.enabled = *value;
            }
            if let Some(value) = assistant.get(&entry.local_id) {
                changed |= *value != entry.assistant;
                entry.assistant = *value;
            }
        }
        if roster.groups.iter().filter(|entry| entry.enabled).count() > MAX_ENABLED_GROUPS {
            return Err(fail(SaveError::Invalid));
        }
        if let Some((local_id, name)) = rename {
            let name = name.as_deref().and_then(clean_group_name);
            changed |= apply_name(&mut roster, local_id, name).map_err(fail)?;
        }
        if !changed {
            return Ok(roster);
        }
        bump(&mut roster, writer, at);
        write_tx(tx, &roster)?;
        Ok(roster)
    });
    saved.map_err(roster_save_error)
}

#[derive(Debug)]
struct Failure(SaveError);

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("QQ 群名册保存被拒绝")
    }
}

impl std::error::Error for Failure {}

fn fail(error: SaveError) -> io::Error {
    io::Error::other(Failure(error))
}

fn roster_save_error(error: io::Error) -> SaveError {
    if super::bot_profile::is_too_large(&error) {
        return SaveError::Refused {
            code: "profile_too_large".into(),
            owner: None,
        };
    }
    if let Some(refusal) = super::bot_profile::refusal(&error) {
        return SaveError::Refused {
            code: refusal.code().to_string(),
            owner: refusal.data["owner"].as_str().map(str::to_string),
        };
    }
    match error
        .get_ref()
        .and_then(|cause| cause.downcast_ref::<Failure>())
    {
        Some(failure) => failure.0.clone(),
        None => SaveError::Store,
    }
}

/// All records in one snapshot, for the peer copy.
pub(crate) fn export_snapshot(
    snapshot: &HashMap<String, crate::storage::Document>,
) -> io::Result<Option<GroupCopy>> {
    let roster: Roster = match snapshot.get(GROUPS_RECORD) {
        Some(doc) => serde_json::from_value(doc.value.clone()).map_err(|_| bad_record())?,
        None => return Ok(None),
    };
    // A never-saved roster is not a "clear" and must not overwrite a peer.
    if roster.revision == 0 {
        return Ok(None);
    }
    Ok(Some(GroupCopy {
        revision: roster.revision,
        updated_by: roster.updated_by,
        updated_at: roster.updated_at,
        groups: roster.groups,
    }))
}

/// Adopt a newer roster inside the openid copy's transaction. The local tick
/// is authoritative for every id this node already knows, and a pending
/// un-pushed discovery is never dropped. Returns whether anything changed.
pub(crate) fn accept_tx(tx: &mut Transaction<'_>, copy: &GroupCopy) -> io::Result<bool> {
    let local = load_tx(tx)?;
    if copy.revision == 0 || copy.key() <= local.key() {
        return Ok(false);
    }
    let mut merged: Vec<GroupEntry> = Vec::with_capacity(copy.groups.len() + local.groups.len());
    let local_groups = local.groups.clone();
    for mut entry in copy.groups.iter().cloned() {
        if let Some(local_entry) = local
            .groups
            .iter()
            .find(|local| local.local_id == entry.local_id)
        {
            entry.enabled = local_entry.enabled;
            entry.assistant = local_entry.assistant;
            if entry.name.is_none() {
                entry.name = local_entry.name.clone();
            }
        } else {
            // New to this node: the group arrives unticked, like any new find.
            entry.enabled = false;
            entry.assistant = false;
        }
        merged.push(entry);
    }
    for entry in local_groups.iter().cloned() {
        if !merged.iter().any(|copy| copy.local_id == entry.local_id) {
            merged.push(entry);
        }
    }
    let mut roster = Roster {
        revision: copy.revision,
        updated_by: copy.updated_by.clone(),
        updated_at: copy.updated_at,
        groups: merged,
    };
    roster.groups.sort_by_key(|entry| entry.local_id);
    let changed = roster.groups != local_groups;
    write_tx(tx, &roster)?;
    Ok(changed)
}

#[cfg(test)]
#[path = "groups_tests.rs"]
mod tests;
