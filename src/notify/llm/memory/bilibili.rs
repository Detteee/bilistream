//! Bili persistence adapter. QQ records, member salts and `gN` domains stay intact.
//! The small sealed document also carries restrictive takeover controls.
use super::*;
use crate::notify::{bot_control, bot_profile};
use std::io;

#[cfg(test)]
mod tests;

pub(crate) const RECORD: &str = "assistant-bilibili-memory-v1";
pub(crate) const MAX_BYTES: usize = 256 * 1024;
const MAX_EPISODES: usize = 40;
const MAX_MEMBERS: usize = 200;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RoomEpisode {
    room_id: u64,
    text: String,
    at: u64,
    importance: u8,
    expires_at: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RoomMember {
    room_id: u64,
    key: String,
    label: String,
    facts: String,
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
    pub(super) facts_generation: u64,
    pub(super) salt: String,
    episodes: Vec<RoomEpisode>,
    members: Vec<RoomMember>,
    names_limited: bool,
    pub(super) clear_heads: Vec<super::super::learning::ClearHead>,
    pub(super) cleanup: Vec<super::super::learning::Deletion>,
}

impl Default for Record {
    fn default() -> Self {
        Self {
            schema: 3,
            stamp: bot_profile::Stamp::default(),
            control: Control::default(),
            facts_generation: 0,
            salt: String::new(),
            episodes: Vec::new(),
            members: Vec::new(),
            names_limited: false,
            clear_heads: Vec::new(),
            cleanup: Vec::new(),
        }
    }
}

impl Record {
    pub(crate) fn validate(&self) -> io::Result<()> {
        cleanup::validate_heads(&self.cleanup, &self.clear_heads, self.facts_generation)?;
        if self
            .clear_heads
            .iter()
            .any(|head| !matches!(head.domain, super::super::learning::Domain::BiliRoom { .. }))
        {
            return Err(invalid("直播间清理域无效"));
        }
        let control = &self.control;
        if self.schema != 3
            || self.stamp.writer.len() > 128
            || self.episodes.len() > MAX_EPISODES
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
            || self
                .episodes
                .iter()
                .any(|row| !(1..=IMPORTANCE_MAX).contains(&row.importance))
            || !control.social.fatigue.is_finite()
            || self.salt.len() > 64
            || (!self.salt.is_empty() && unhex(&self.salt).is_none())
            || self
                .episodes
                .iter()
                .any(|row| row.room_id == 0 || row.text.len() > 4096 || is_rejected(&row.text))
            || self.members.iter().any(|row| {
                row.room_id == 0
                    || row.key.len() != 16
                    || row.facts.chars().count() > MEMBER_FACTS_CHARS
                    || row.label.chars().count() > MEMBER_LABEL_CHARS
                    || is_rejected(&row.facts)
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

fn parse_record(mut value: serde_json::Value) -> io::Result<Record> {
    if value["schema"] == 1 {
        if value.get("names_limited").is_some()
            || value.get("learned").is_some()
            || value.get("cleanup").is_some()
            || value.get("clear_heads").is_some()
            || value["members"]
                .as_array()
                .is_some_and(|members| members.iter().any(|member| member.get("names").is_some()))
        {
            return Err(invalid("直播间记忆记录版本混用"));
        }
        value["schema"] = serde_json::json!(3);
        value["names_limited"] = serde_json::json!(false);
        value["clear_heads"] = serde_json::json!([]);
        value["cleanup"] = serde_json::json!([]);
        if value.get("facts_generation").is_none() {
            value["facts_generation"] = serde_json::json!(0);
        }
        let members = value["members"]
            .as_array_mut()
            .ok_or_else(|| invalid("直播间记忆记录格式无效"))?;
        for member in members {
            member
                .as_object_mut()
                .ok_or_else(|| invalid("直播间记忆记录格式无效"))?
                .insert("names".into(), serde_json::json!({}));
        }
    }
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

pub(crate) fn recall(
    store: &Store,
    room: u64,
    question: &str,
    context: &str,
    now: u64,
    policy: &crate::notify::config::LlmMemory,
) -> Vec<String> {
    let Some(record) = load(store).ok().flatten() else {
        return Vec::new();
    };
    recall_rows(
        record
            .episodes
            .iter()
            .filter(|row| row.room_id == room)
            .map(|row| EpisodeView {
                text: &row.text,
                at: row.at,
                importance: row.importance,
                expires_at: row.expires_at,
            }),
        question,
        context,
        now,
        policy,
    )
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
        facts: row.facts.clone(),
        at: row.at,
        names: row.names.clone(),
        origin: None,
    };
    let line = member_line(&member, crate::storage::now());
    (!line.is_empty()).then_some(line)
}

pub(crate) fn view(store: &Store, room: u64) -> io::Result<serde_json::Value> {
    let record = load(store)?.unwrap_or_default();
    let origin = super::super::memory_binding::origin_for_scope(store, Scope::Bilibili(room))?;
    Ok(serde_json::json!({
        "episodes": record.episodes.iter().filter(|row| row.room_id == room).collect::<Vec<_>>(),
        "members": record.members.iter().filter(|row| row.room_id == room).map(|row| serde_json::json!({
            "room_id": row.room_id, "key": row.key, "label": row.label,
            "display_name": names::display_for_origin(&row.names, &row.label, &row.key, &origin), "names": row.names,
            "origin": origin,
            "facts": row.facts, "at": row.at,
        })).collect::<Vec<_>>(),
        "revision": record.stamp.revision,
        "names_limited": record.names_limited,
    }))
}

pub(super) fn member_display(store: &Store, room: u64, key: &str) -> io::Result<Option<String>> {
    let origin = super::super::memory_binding::origin_for_scope(store, Scope::Bilibili(room))?;
    Ok(load(store)?.and_then(|record| {
        record.members.iter().find(|member| member.room_id == room && member.key == key)
            .map(|member| names::display_for_origin(&member.names, &member.label, key, &origin))
    }))
}

#[cfg(test)]
pub(crate) struct Consolidation<'a> {
    pub store: Arc<Store>,
    pub http: &'a reqwest::Client,
    pub routes: &'a [crate::notify::llm::Route],
    pub room: u64,
    pub writer: String,
    pub current: Arc<dyn Fn() -> bool + Send + Sync>,
}

#[cfg(test)]
pub(crate) async fn consolidate(
    input: Consolidation<'_>,
    window: &ConsolidationWindow,
    options: &ConsolidationOptions,
) -> Result<ConsolidationCounts, &'static str> {
    if !(input.current)() {
        return Err("cancelled");
    }
    let facts_generation = load(&input.store)
        .map_err(|_| "store")?
        .map_or(0, |record| record.facts_generation);
    let (fresh, members) = distill(input.http, input.routes, window, options, |identity| {
        profile(&input.store, input.room, identity)
    })
    .await?;
    if !(input.current)() {
        return Err("cancelled");
    }
    let now = window.now;
    let half_days = options.policy.fresh_half_days;
    let Consolidation {
        store,
        room,
        writer,
        current,
        ..
    } = input;
    tokio::task::spawn_blocking(move || {
        mutate(&store, &writer, current, move |record| {
            if record.facts_generation != facts_generation {
                return Err(invalid("记忆已清除，旧整理结果已失效"));
            }
            let mut counts = ConsolidationCounts::default();
            for fresh in fresh {
                let text = clip(fresh.text.trim(), 1024);
                if text.is_empty() || is_rejected(&text) {
                    continue;
                }
                let (importance, expires_at) = fresh.lifetime(now);
                let key = episode_key(&text);
                if let Some(held) = record
                    .episodes
                    .iter_mut()
                    .find(|row| row.room_id == room && episode_key(&row.text) == key)
                {
                    held.at = held.at.max(now);
                    held.importance = held.importance.max(importance);
                    held.expires_at = held.expires_at.max(expires_at);
                } else {
                    record.episodes.push(RoomEpisode {
                        room_id: room,
                        text,
                        at: now,
                        importance,
                        expires_at,
                    });
                }
                counts.episodes += 1;
            }
            record
                .episodes
                .retain(|row| row.expires_at == 0 || now < row.expires_at);
            record.episodes.sort_by(|a, b| {
                score_fields(1, b.importance, b.at, now, half_days)
                    .total_cmp(&score_fields(1, a.importance, a.at, now, half_days))
                    .then_with(|| b.at.cmp(&a.at))
            });
            record.episodes.truncate(MAX_EPISODES);
            if !members.is_empty() && record.salt.is_empty() {
                record.salt = new_salt()?;
            }
            for (identity, member) in members {
                if member.facts.trim().is_empty() || is_rejected(&member.facts) {
                    continue;
                }
                let Some(key) = member_key(&record.salt, Scope::Bilibili(room), &identity) else {
                    continue;
                };
                let previous = record
                    .members
                    .iter()
                    .find(|row| row.room_id == room && row.key == key);
                let names = previous.map(|row| row.names.clone()).unwrap_or_default();
                let label = if member.label.trim().is_empty() {
                    previous.map(|row| row.label.clone()).unwrap_or_default()
                } else {
                    crate::notify::format::delink(&clip(member.label.trim(), MEMBER_LABEL_CHARS))
                };
                record
                    .members
                    .retain(|row| !(row.room_id == room && row.key == key));
                record.members.push(RoomMember {
                    room_id: room,
                    key,
                    label,
                    facts: clip(member.facts.trim(), MEMBER_FACTS_CHARS),
                    at: now,
                    names,
                });
                counts.members += 1;
            }
            record.members.sort_by_key(|row| std::cmp::Reverse(row.at));
            record.members.truncate(MAX_MEMBERS);
            Ok(counts)
        })
    })
    .await
    .map_err(|_| "store")?
    .map_err(|_| "store")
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
                    facts: String::new(),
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

/// Facts-only clear; paid-attempt/mute state and the member salt survive.
#[cfg(test)]
pub(crate) fn clear(
    store: &Store,
    room: u64,
    expected: u64,
    writer: &str,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> io::Result<()> {
    clear_with_knowledge_receipt(store, room, expected, None, writer, current)
}

pub(crate) fn clear_with_knowledge_receipt(
    store: &Store,
    room: u64,
    expected: u64,
    expected_knowledge_receipt: Option<&str>,
    writer: &str,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> io::Result<()> {
    let expected_receipt = match expected_knowledge_receipt {
        Some(receipt) => receipt.to_owned(),
        None => super::super::knowledge::replication::receipt(store)?,
    };
    {
        let _publication = super::super::knowledge::replication::publication(store)?;
        if super::super::knowledge::replication::receipt(store)? != expected_receipt
            || bot_profile::load(store)?.is_some_and(|meta| meta.text_pending)
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "学习知识已更新，请重新读取",
            ));
        }
        mutate(store, writer, Arc::clone(&current), move |record| {
            if record.stamp.revision != expected {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "记忆已更新，请刷新后重试",
                ));
            }
            record.episodes.retain(|row| row.room_id != room);
            record.members.retain(|row| row.room_id != room);
            record.facts_generation = record
                .facts_generation
                .checked_add(1)
                .ok_or_else(|| invalid("记忆版本已用尽"))?;
            cleanup::queue(
                &mut record.cleanup,
                &mut record.clear_heads,
                super::super::learning::Domain::BiliRoom { room_id: room },
                record.facts_generation,
                super::super::learning::DeleteSelection::Domain,
            )?;
            Ok(())
        })?;
    }
    cleanup::reconcile(store, writer, current)
}
