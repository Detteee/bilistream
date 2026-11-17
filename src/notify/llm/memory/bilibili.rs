//! Bili persistence adapter. QQ records, member salts and `gN` domains stay intact.
//! The small sealed document also carries restrictive takeover controls.
use super::*;
use crate::notify::{bot_control, bot_profile};
use std::io;

#[cfg(test)]
mod tests;

pub(crate) const RECORD: &str = "assistant-bilibili-memory-v1";
pub(crate) const MAX_BYTES: usize = 256 * 1024;
const MAX_MEMBERS: usize = 200;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RoomMember {
    room_id: u64,
    key: String,
    label: String,
    at: u64,
    names: MemberNames,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Control {
    pub room_id: u64,
    pub at: u64,
    pub tasks: Vec<u64>,
    pub judge: Vec<u64>,
    pub social: bot_control::Social,
    pub asked: Vec<bot_control::Asked>,
    /// Original uncertainty deadline. Copy/retry must not renew it.
    pub unknown_until: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Record {
    pub schema: u8,
    pub stamp: bot_profile::Stamp,
    pub control: Control,
    pub(super) generation: u64,
    pub(super) salt: String,
    members: Vec<RoomMember>,
    #[serde(default)]
    pub(super) notes: Vec<curated::Note>,
    names_limited: bool,
}

impl Default for Record {
    fn default() -> Self {
        Self {
            schema: 4,
            stamp: bot_profile::Stamp::default(),
            control: Control::default(),
            generation: 0,
            salt: String::new(),
            members: Vec::new(),
            notes: Vec::new(),
            names_limited: false,
        }
    }
}

impl Record {
    pub(crate) fn validate(&self) -> io::Result<()> {
        curated::validate(&self.notes)?;
        let control = &self.control;
        if self.schema != 4
            || self.stamp.writer.len() > 128
            || self.members.len() > MAX_MEMBERS
            || control.tasks.len() > bot_control::MAX_ROLLING
            || control.judge.len() > bot_control::MAX_ROLLING
            || control.asked.len() > ASKED_IDS
            || control.social.heard.len() > 600
            || !control.tasks.windows(2).all(|times| times[0] <= times[1])
            || !control.judge.windows(2).all(|times| times[0] <= times[1])
            || control
                .tasks
                .iter()
                .chain(&control.judge)
                .any(|time| *time > control.at || control.at.saturating_sub(*time) >= 3600)
            || control.asked.iter().any(|asked| {
                asked.at > control.at
                    || asked.hash.len() != 64
                    || !asked.hash.bytes().all(|b| b.is_ascii_hexdigit())
            })
            || control.unknown_until > control.at.saturating_add(3600)
            || control.social.mute_until > control.at.saturating_add(bot_control::MUTE_SECS)
            || !control.social.fatigue.is_finite()
            || self.salt.len() > 64
            || (!self.salt.is_empty() && unhex(&self.salt).is_none())
            || self.members.iter().any(|row| {
                row.room_id == 0
                    || row.key.len() != 16
                    || row.label.chars().count() > MEMBER_LABEL_CHARS
                    || !row.names.valid()
            })
            || self
                .members
                .iter()
                .map(|row| row.names.bytes())
                .sum::<usize>()
                > names::MAX_BYTES
            || serde_json::to_vec(self).map_err(io::Error::other)?.len() > MAX_BYTES
        {
            return Err(invalid("直播间记忆记录格式无效"));
        }
        Ok(())
    }
}

pub(super) fn parse_record(value: serde_json::Value) -> io::Result<Record> {
    let record: Record = serde_json::from_value(value).map_err(io::Error::other)?;
    record.validate()?;
    Ok(record)
}

pub(crate) fn load(store: &Store) -> io::Result<Option<Record>> {
    store
        .read(RECORD)?
        .filter(|doc| !doc.value.is_null())
        .map(|doc| parse_record(doc.value))
        .transpose()
}

pub(crate) fn mutate<T: Send + 'static>(
    store: &Store,
    writer: &str,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
    change: impl FnOnce(&mut Record) -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    let writer = writer.to_owned();
    store.transaction(move |tx| {
        if !current() {
            return Err(invalid("直播间助手权限已失效"));
        }
        let existing = tx.read(RECORD)?.filter(|doc| !doc.value.is_null());
        let original = existing.as_ref().map(|doc| doc.value.clone());
        let mut record: Record = existing
            .map(|doc| parse_record(doc.value))
            .transpose()?
            .unwrap_or_default();
        record.validate()?;
        let result = change(&mut record)?;
        if original.as_ref() == Some(&serde_json::to_value(&record).map_err(io::Error::other)?) {
            if !current() {
                return Err(invalid("直播间助手权限已失效"));
            }
            return Ok(result);
        }
        record.stamp.revision = record
            .stamp
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("记忆版本已用尽"))?;
        record.stamp.writer = writer.to_owned();
        record.validate()?;
        if !current() {
            return Err(invalid("直播间助手权限已失效"));
        }
        tx.write(
            RECORD,
            serde_json::to_value(record).map_err(io::Error::other)?,
        )?;
        Ok(result)
    })
}

pub(crate) fn accept(
    store: &Store,
    incoming: &Record,
    member: &crate::notify::openid_sync::MemberGuard,
    config_revision: Option<u64>,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> io::Result<bool> {
    incoming.validate()?;
    if incoming.stamp.revision == 0 || incoming.stamp.writer.is_empty() {
        return Err(invalid("直播间记忆版本无效"));
    }
    let incoming = incoming.clone();
    let member = member.clone();
    store.transaction(move |tx| {
        member.check(tx)?;
        if tx.revision("config.json")? != config_revision || !current() {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "助手节点已变化"));
        }
        let held: Option<Record> = tx
            .read(RECORD)?
            .filter(|doc| !doc.value.is_null())
            .map(|doc| parse_record(doc.value))
            .transpose()?;
        if held
            .as_ref()
            .is_some_and(|held| held.stamp >= incoming.stamp)
        {
            return Ok(false);
        }
        tx.write(
            RECORD,
            serde_json::to_value(&incoming).map_err(io::Error::other)?,
        )?;
        Ok(true)
    })
}

pub(crate) fn profile(store: &Store, room: u64, identity: &str) -> Option<String> {
    let record = load(store).ok().flatten()?;
    let key = member_key(&record.salt, Scope::Bilibili(room), identity)?;
    let row = record
        .members
        .iter()
        .find(|row| row.room_id == room && row.key == key)?;
    let member = Member {
        local_id: 0,
        key: row.key.clone(),
        label: row.label.clone(),
        at: row.at,
        names: row.names.clone(),
        origin: None,
    };
    let line = member_line(&member, crate::storage::now());
    (!line.is_empty()).then_some(line)
}

pub(crate) fn view(store: &Store, room: u64) -> io::Result<serde_json::Value> {
    use crate::notify::scope::{Audience, Domain};
    use serde_json::json;
    let record = load(store)?.unwrap_or_default();
    let origin = super::super::memory_binding::origin_for_scope(store, Scope::Bilibili(room))?;
    let mut members = record
        .members
        .iter()
        .filter(|row| row.room_id == room)
        .map(|row| {
            let audience = Audience::Member {
                domain: Domain::BiliRoom { room_id: room },
                origin: origin.clone(),
                key: row.key.clone(),
            };
            json!({"room_id":room,"key":row.key,"label":row.label,
            "display_name":names::display_for_origin(&row.names,&row.label,&row.key,&origin),
            "names":row.names,"origin":origin,"domain":Domain::BiliRoom{room_id:room},"name_editable":true,"at":row.at,
            "notes":record.notes.iter().filter(|note|note.audience==audience).collect::<Vec<_>>()})
        })
        .collect::<Vec<_>>();
    for note in &record.notes {
        let Audience::Member {
            domain: Domain::BiliRoom { room_id },
            origin,
            key,
        } = &note.audience
        else {
            continue;
        };
        if *room_id != room
            || members
                .iter()
                .any(|row| row["key"] == *key && row["origin"] == json!(origin))
        {
            continue;
        }
        members.push(json!({"room_id":room,"key":key,"label":"","display_name":format!("观众#{key}"),
            "names":{},"origin":origin,"domain":Domain::BiliRoom{room_id:room},"name_editable":false,"at":note.at,
            "notes":record.notes.iter().filter(|held|held.audience==note.audience).collect::<Vec<_>>()}));
    }
    Ok(
        json!({"members":members,"revision":record.stamp.revision,"names_limited":record.names_limited}),
    )
}

#[cfg(test)]
pub(super) fn member_display(store: &Store, room: u64, key: &str) -> io::Result<Option<String>> {
    let origin = super::super::memory_binding::origin_for_scope(store, Scope::Bilibili(room))?;
    Ok(load(store)?.and_then(|record| {
        record
            .members
            .iter()
            .find(|member| member.room_id == room && member.key == key)
            .map(|member| names::display_for_origin(&member.names, &member.label, key, &origin))
    }))
}

pub(crate) fn observe_member(
    store: &Store,
    room: u64,
    identity: &str,
    observed: ObservedName,
    writer: &str,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> io::Result<bool> {
    if room == 0 || identity.is_empty() || !current() {
        return Ok(false);
    }
    if let Some(record) = load(store)? {
        let key = member_key(&record.salt, Scope::Bilibili(room), identity);
        if let Some(held) = record
            .members
            .iter()
            .find(|row| row.room_id == room && Some(&row.key) == key.as_ref())
        {
            if !held.names.clone().observe(observed.clone()) {
                return Ok(false);
            }
        }
    }
    let identity = identity.to_owned();
    mutate(store, writer, current, move |record| {
        if record.salt.is_empty() {
            record.salt = new_salt()?;
        }
        let key = member_key(&record.salt, Scope::Bilibili(room), &identity)
            .ok_or_else(|| invalid("成员身份无效"))?;
        let previous = record.members.clone();
        let index = match record
            .members
            .iter()
            .position(|row| row.room_id == room && row.key == key)
        {
            Some(index) => index,
            None if record.members.len() >= MAX_MEMBERS => {
                record.names_limited = true;
                return Ok(false);
            }
            None => {
                record.members.push(RoomMember {
                    room_id: room,
                    key,
                    label: String::new(),
                    at: observed.at,
                    names: MemberNames::default(),
                });
                record.members.len() - 1
            }
        };
        if !record.members[index].names.observe(observed) {
            return Ok(false);
        }
        let mut accepted = names::trim_aliases(record.members.iter_mut().map(|row| &mut row.names));
        while accepted
            && serde_json::to_vec(record).map_err(io::Error::other)?.len() + 32 > MAX_BYTES
        {
            let oldest = record
                .members
                .iter()
                .enumerate()
                .filter_map(|(index, row)| row.names.aliases.first().map(|name| (index, name.at)))
                .min_by_key(|(_, at)| *at);
            if let Some((index, _)) = oldest {
                record.members[index].names.aliases.remove(0);
            } else {
                accepted = false;
            }
        }
        if !accepted {
            record.members = previous;
        }
        record.names_limited = !accepted;
        Ok(accepted)
    })
}

pub(crate) fn set_member_name(
    store: &Store,
    room: u64,
    key: &str,
    expected_revision: u64,
    value: &str,
    writer: &str,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> io::Result<u64> {
    let key = key.to_owned();
    let value = value.to_owned();
    mutate(store, writer, current, move |record| {
        let member = record
            .members
            .iter_mut()
            .find(|row| row.room_id == room && row.key == key)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "成员已不存在"))?;
        if member.names.revision != expected_revision {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "成员称呼已更新，请刷新后重试",
            ));
        }
        member.names.set_preferred(&value, crate::storage::now())?;
        let revision = member.names.revision;
        if !names::trim_aliases(record.members.iter_mut().map(|row| &mut row.names)) {
            return Err(invalid("成员称呼容量已满"));
        }
        Ok(revision)
    })
}

/// Clear selected member records while retaining paid attempts, mute state and salt.
pub(crate) fn clear_members(
    store: &Store,
    room: u64,
    expected: u64,
    writer: &str,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> io::Result<()> {
    mutate(store, writer, current, move |record| {
        if record.stamp.revision != expected {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "成员资料已更新，请刷新后重试",
            ));
        }
        record.members.retain(|row| row.room_id != room);
        record.notes.retain(|note| !matches!(note.audience.domain(),Some(crate::notify::scope::Domain::BiliRoom{room_id}) if *room_id==room));
        record.generation = record
            .generation
            .checked_add(1)
            .ok_or_else(|| invalid("成员版本已用尽"))?;
        Ok(())
    })
}
