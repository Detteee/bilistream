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
    #[serde(default)]
    facts_generation: u64,
    salt: String,
    episodes: Vec<RoomEpisode>,
    members: Vec<RoomMember>,
}

impl Default for Record {
    fn default() -> Self {
        Self {
            schema: 1,
            stamp: bot_profile::Stamp::default(),
            control: Control::default(),
            facts_generation: 0,
            salt: String::new(),
            episodes: Vec::new(),
            members: Vec::new(),
        }
    }
}

impl Record {
    pub(crate) fn validate(&self) -> io::Result<()> {
        let control = &self.control;
        if self.schema != 1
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
            })
            || serde_json::to_vec(self).map_err(io::Error::other)?.len() > MAX_BYTES
        {
            return Err(invalid("直播间记忆记录格式无效"));
        }
        Ok(())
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
    let facts = crate::notify::format::delink(&row.facts);
    Some(if row.label.is_empty() {
        facts
    } else {
        format!(
            "{}：{facts} · {}",
            row.label,
            age(row.at, crate::storage::now())
        )
    })
}

pub(crate) fn view(store: &Store, room: u64) -> io::Result<serde_json::Value> {
    let record = load(store)?.unwrap_or_default();
    Ok(serde_json::json!({
        "episodes": record.episodes.iter().filter(|row| row.room_id == room).collect::<Vec<_>>(),
        "members": record.members.iter().filter(|row| row.room_id == room).collect::<Vec<_>>(),
        "revision": record.stamp.revision,
    }))
}

pub(crate) struct Consolidation<'a> {
    pub store: Arc<Store>,
    pub http: &'a reqwest::Client,
    pub routes: &'a [crate::notify::llm::Route],
    pub room: u64,
    pub writer: String,
    pub current: Arc<dyn Fn() -> bool + Send + Sync>,
}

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
                let label = if member.label.trim().is_empty() {
                    record
                        .members
                        .iter()
                        .find(|row| row.room_id == room && row.key == key)
                        .map(|row| row.label.clone())
                        .unwrap_or_default()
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

/// Facts-only clear; paid-attempt/mute state and the member salt survive.
pub(crate) fn clear(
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
                "记忆已更新，请刷新后重试",
            ));
        }
        record.episodes.retain(|row| row.room_id != room);
        record.members.retain(|row| row.room_id != room);
        record.facts_generation = record
            .facts_generation
            .checked_add(1)
            .ok_or_else(|| invalid("记忆版本已用尽"))?;
        Ok(())
    })
}
