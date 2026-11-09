//! Bounded control continuity, separate from bot configuration and chat history.
//! Only signed members exchange this record. Runtime captures domain counters;
//! no future, passive ticket, message body or QQ identity belongs here.

use super::{bot_profile, groups};
use crate::storage::{Document, Store, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::io;

mod images;
pub(crate) use images::{image_checkpoint, reserve_image, ImageAdmission, ImageControl};

pub(crate) const RECORD: &str = "notify-bot-control";
pub(crate) const HOUR: u64 = 3600;
pub(crate) const DAY: u64 = 86_400;
/// A stop request mutes the group for this long, including after takeover.
pub(crate) const MUTE_SECS: u64 = 600;
pub(crate) const MAX_ROLLING: usize = 1200;
pub(crate) const MAX_ASKED: usize = super::llm::memory::ASKED_IDS;
const MAX_GROUPS: usize = 1000;
pub(crate) const MAX_WIRE_BYTES: usize = 512 * 1024;
const CLOCK_SKEW: u64 = 60;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identity {
    pub send_revision: u64,
    pub credentials_generation: u64,
    pub binding: bot_profile::Stamp,
}

impl Identity {
    pub(crate) fn of(meta: &bot_profile::Meta) -> Self {
        Self {
            send_revision: meta.send_revision,
            credentials_generation: meta.credentials_generation,
            binding: meta.binding.clone(),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Asked {
    pub hash: String,
    pub at: u64,
}

impl std::fmt::Debug for Asked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Asked")
            .field("at", &self.at)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Social {
    pub mute_until: u64,
    pub heard: Vec<u64>,
    pub last_reply_at: Option<u64>,
    pub fatigue: f32,
    pub fatigue_at: u64,
    pub sticker_streak: u32,
    pub unasked_streak: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Group {
    pub queries: Vec<u64>,
    pub tasks: Vec<u64>,
    pub judge: Vec<u64>,
    pub social: Social,
    pub asked: Vec<Asked>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Outbound {
    pub cooldown_until: u64,
    pub day: u64,
    pub active: BTreeMap<u32, u32>,
}

/// Incomplete knowledge is itself replicated, with its original deadlines.
/// Copying a checkpoint must never turn a one-hour wait into a new hour.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Unknown {
    pub direct: u64,
    pub passive: u64,
    pub talk: u64,
    pub active: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Path {
    Direct,
    Passive,
    Talk,
    Active,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WaitReason {
    #[serde(rename = "control_checkpoint_pending")]
    CheckpointPending,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Wait {
    pub path: Path,
    pub until: u64,
    pub reason: WaitReason,
}

impl Unknown {
    fn missing(now: u64) -> Self {
        Self {
            direct: now.saturating_add(HOUR),
            passive: now.saturating_add(HOUR),
            talk: now.saturating_add(HOUR),
            active: (now / DAY).saturating_add(1).saturating_mul(DAY),
        }
    }

    pub(crate) fn until(&self, path: Path) -> u64 {
        match path {
            Path::Direct => self.direct,
            Path::Passive => self.passive,
            Path::Talk => self.talk,
            Path::Active => self.active,
        }
    }

    pub(crate) fn allows(&self, path: Path, now: u64) -> bool {
        self.until(path) <= now
    }

    pub(crate) fn waits(&self, now: u64) -> Vec<Wait> {
        [Path::Direct, Path::Passive, Path::Talk, Path::Active]
            .into_iter()
            .filter(|path| !self.allows(*path, now))
            .map(|path| Wait {
                path,
                until: self.until(path),
                reason: WaitReason::CheckpointPending,
            })
            .collect()
    }

    pub(crate) fn current(&self, now: u64) -> bool {
        self.waits(now).is_empty()
    }

    fn merge(&mut self, other: &Self) {
        self.direct = self.direct.max(other.direct);
        self.passive = self.passive.max(other.passive);
        self.talk = self.talk.max(other.talk);
        self.active = self.active.max(other.active);
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    version: u8,
    pub(crate) source: String,
    pub(crate) at: u64,
    pub(crate) sequence: u64,
    pub(crate) identity: Identity,
    pub(crate) direct: Vec<u64>,
    pub(crate) direct_asked: Vec<Asked>,
    pub(crate) groups: BTreeMap<u32, Group>,
    pub(crate) outbound: Outbound,
    pub(crate) unknown: Unknown,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) images: Option<ImageControl>,
}

impl std::fmt::Debug for Snapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BotControlSnapshot")
            .field("at", &self.at)
            .field("send_revision", &self.identity.send_revision)
            .field("groups", &self.groups.len())
            .finish_non_exhaustive()
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "机器人限制状态无效")
}

fn node(value: &str) -> bool {
    !value.is_empty() && value.len() <= 128 && !value.chars().any(char::is_control)
}

fn rolling_valid(times: &[u64], at: u64) -> bool {
    times.len() <= MAX_ROLLING
        && times.windows(2).all(|pair| pair[0] <= pair[1])
        && times
            .iter()
            .all(|time| *time <= at && at.saturating_sub(*time) < HOUR)
}

fn asked_valid(asked: &[Asked], at: u64) -> bool {
    asked.len() <= MAX_ASKED
        && asked.iter().all(|row| {
            row.at <= at
                && at.saturating_sub(row.at) < HOUR
                && bot_profile::valid_receipt(&row.hash)
        })
        && asked
            .iter()
            .enumerate()
            .all(|(i, row)| !asked[..i].iter().any(|prior| prior.hash == row.hash))
}

impl Snapshot {
    pub(crate) fn new(source: &str, now: u64, sequence: u64, identity: Identity) -> Self {
        Self {
            version: 2,
            source: source.into(),
            at: now,
            sequence,
            identity,
            direct: Vec::new(),
            direct_asked: Vec::new(),
            groups: BTreeMap::new(),
            outbound: Outbound {
                day: now / DAY,
                ..Default::default()
            },
            unknown: Unknown::default(),
            images: None,
        }
    }

    pub(crate) fn validate_at(&self, now: u64) -> io::Result<()> {
        if let Some(images) = &self.images {
            images.validate(self.at)?;
        }
        if self.version != 2
            || !node(&self.source)
            || self.at > now.saturating_add(CLOCK_SKEW)
            || self.sequence == 0
            || self.identity.send_revision == 0
            || self.groups.len() > MAX_GROUPS
            || (self.identity.binding.revision > 0 && !node(&self.identity.binding.writer))
            || !rolling_valid(&self.direct, self.at)
            || !asked_valid(&self.direct_asked, self.at)
            || self.outbound.day > self.at / DAY
            || self.outbound.cooldown_until > self.at.saturating_add(super::outbound::COOLDOWN_MAX)
            || self.outbound.active.len() > MAX_GROUPS
            || self
                .outbound
                .active
                .iter()
                .any(|(id, used)| *id == 0 || *used > super::outbound::ACTIVE_DAILY_MAX)
            || [self.unknown.direct, self.unknown.passive, self.unknown.talk]
                .iter()
                .any(|until| *until > self.at.saturating_add(HOUR))
            || self.unknown.active > (self.at / DAY).saturating_add(1).saturating_mul(DAY)
        {
            return Err(invalid());
        }
        for (id, group) in &self.groups {
            let social = &group.social;
            if *id == 0
                || [&group.queries, &group.tasks, &group.judge, &social.heard]
                    .iter()
                    .any(|times| !rolling_valid(times, self.at))
                || !asked_valid(&group.asked, self.at)
                || social.mute_until > self.at.saturating_add(MUTE_SECS)
                || social.last_reply_at.is_some_and(|at| at > self.at)
                || !social.fatigue.is_finite()
                || !(0.0..=1.0).contains(&social.fatigue)
                || social.fatigue_at > self.at
                || social.sticker_streak > u16::MAX.into()
                || social.unasked_streak > u16::MAX.into()
            {
                return Err(invalid());
            }
        }
        if serde_json::to_vec(self).map_err(|_| invalid())?.len() > MAX_WIRE_BYTES {
            return Err(invalid());
        }
        Ok(())
    }

    pub(crate) fn same_bot(&self, identity: &Identity) -> bool {
        self.identity == *identity
    }

    /// A stale checkpoint still supplies known restrictions. Only a fresh
    /// checkpoint of the exact previous owner can establish a known tail.
    pub(crate) fn takeover(
        &self,
        identity: &Identity,
        previous_owner: &str,
        now: u64,
        max_age: u64,
    ) -> Option<Unknown> {
        if !self.same_bot(identity) || self.validate_at(now).is_err() {
            return None;
        }
        let mut unknown = self.unknown.clone();
        if self.source != previous_owner || now.saturating_sub(self.at) > max_age {
            unknown.merge(&Unknown::missing(now));
        }
        Some(unknown)
    }

    fn prune(&mut self, now: u64) {
        if let Some(images) = &mut self.images {
            images.prune(now);
        }
        retain_hour(&mut self.direct, now);
        self.direct_asked
            .retain(|row| now.saturating_sub(row.at) < HOUR);
        for group in self.groups.values_mut() {
            for times in [
                &mut group.queries,
                &mut group.tasks,
                &mut group.judge,
                &mut group.social.heard,
            ] {
                retain_hour(times, now);
            }
            group.asked.retain(|row| now.saturating_sub(row.at) < HOUR);
        }
        if self.outbound.day != now / DAY {
            self.outbound.day = now / DAY;
            self.outbound.active.clear();
        }
    }

    fn merge_known(&mut self, other: &Self) {
        merge_hour(&mut self.direct, &other.direct, self.at);
        merge_asked(&mut self.direct_asked, &other.direct_asked, self.at);
        self.unknown.merge(&other.unknown);
        self.outbound.cooldown_until = self
            .outbound
            .cooldown_until
            .max(other.outbound.cooldown_until);
        if self.outbound.day == other.outbound.day {
            for (id, used) in &other.outbound.active {
                self.outbound
                    .active
                    .entry(*id)
                    .and_modify(|held| *held = (*held).max(*used))
                    .or_insert(*used);
            }
        }
        for (id, incoming) in &other.groups {
            let held = self.groups.entry(*id).or_default();
            merge_hour(&mut held.queries, &incoming.queries, self.at);
            merge_hour(&mut held.tasks, &incoming.tasks, self.at);
            merge_hour(&mut held.judge, &incoming.judge, self.at);
            merge_asked(&mut held.asked, &incoming.asked, self.at);
            merge_social(&mut held.social, &incoming.social, self.at);
        }
    }
}

/// Called once on takeover of a previously operated bot, not on every tick.
/// Verified fresh/standalone initialization uses `Unknown::default()` instead.
/// Carry these deadlines into subsequently published snapshots; unknown owner
/// identity alone is not evidence of a fresh bot.
pub(crate) fn recovery(
    snapshot: Option<&Snapshot>,
    identity: &Identity,
    previous_owner: Option<&str>,
    now: u64,
    max_age: u64,
) -> Unknown {
    snapshot
        .and_then(|copy| copy.takeover(identity, previous_owner.unwrap_or_default(), now, max_age))
        .unwrap_or_else(|| Unknown::missing(now))
}

fn retain_hour(times: &mut Vec<u64>, now: u64) {
    times.retain(|at| *at <= now && now.saturating_sub(*at) < HOUR);
}

/// Maximum multiplicity at each original timestamp. Repeated checkpoint
/// delivery neither doubles a debit nor moves its expiry forward.
pub(crate) fn merge_hour(held: &mut Vec<u64>, incoming: &[u64], now: u64) {
    let counts = |times: &[u64]| {
        let mut counts = BTreeMap::<u64, usize>::new();
        for &at in times
            .iter()
            .filter(|at| **at <= now && now.saturating_sub(**at) < HOUR)
        {
            *counts.entry(at).or_default() += 1;
        }
        counts
    };
    let mut merged = counts(held);
    for (at, count) in counts(incoming) {
        merged
            .entry(at)
            .and_modify(|held| *held = (*held).max(count))
            .or_insert(count);
    }
    *held = merged
        .into_iter()
        .flat_map(|(at, count)| std::iter::repeat_n(at, count))
        .collect();
    // Every present rolling budget is bounded by MAX_ROLLING. Keeping its
    // newest maximum debits is conservative for every smaller limit too.
    if held.len() > MAX_ROLLING {
        held.drain(..held.len() - MAX_ROLLING);
    }
}

pub(crate) fn merge_asked(held: &mut Vec<Asked>, incoming: &[Asked], now: u64) {
    let mut entries = BTreeMap::<String, u64>::new();
    for row in held
        .iter()
        .chain(incoming)
        .filter(|row| row.at <= now && now.saturating_sub(row.at) < HOUR)
    {
        entries
            .entry(row.hash.clone())
            .and_modify(|at| *at = (*at).min(row.at))
            .or_insert(row.at);
    }
    let mut rows: Vec<_> = entries
        .into_iter()
        .map(|(hash, at)| Asked { hash, at })
        .collect();
    rows.sort_by(|a, b| (b.at, &b.hash).cmp(&(a.at, &a.hash)));
    rows.truncate(MAX_ASKED);
    rows.reverse();
    *held = rows;
}

pub(crate) fn merge_social(held: &mut Social, incoming: &Social, now: u64) {
    held.mute_until = held.mute_until.max(incoming.mute_until);
    held.last_reply_at = held.last_reply_at.max(incoming.last_reply_at);
    merge_hour(&mut held.heard, &incoming.heard, now);
    held.heard.retain(|at| now.saturating_sub(*at) < 600);
    if held.heard.len() > 600 {
        held.heard.drain(..held.heard.len() - 600);
    }
    let decay = |social: &Social| {
        social.fatigue * 0.5_f32.powf(now.saturating_sub(social.fatigue_at) as f32 / 300.0)
    };
    held.fatigue = decay(held).max(decay(incoming));
    held.fatigue_at = now;
    held.sticker_streak = held.sticker_streak.max(incoming.sticker_streak);
    held.unasked_streak = held.unasked_streak.max(incoming.unasked_streak);
}

fn parse(doc: Option<&Document>) -> io::Result<Option<Snapshot>> {
    doc.map(|doc| {
        if doc.value.get("version").and_then(serde_json::Value::as_u64) == Some(1) {
            upgrade_legacy(&doc.value)
        } else {
            serde_json::from_value(doc.value.clone()).map_err(|_| invalid())
        }
    })
    .transpose()
}

/// Local persisted v1 counted successful group sends, not task starts. Preserve
/// every unchanged domain and its observation time; only group task history is
/// unknown for the remainder of that original hour. The wire accepts v2 only.
fn upgrade_legacy(value: &serde_json::Value) -> io::Result<Snapshot> {
    const LEGACY_MAX_ROLLING: usize = 600;
    if serde_json::to_vec(value).map_err(|_| invalid())?.len() > MAX_WIRE_BYTES {
        return Err(invalid());
    }
    let at = value
        .get("at")
        .and_then(serde_json::Value::as_u64)
        .ok_or_else(invalid)?;
    let legacy_times = |value: &serde_json::Value| -> io::Result<()> {
        let times: Vec<u64> = serde_json::from_value(value.clone()).map_err(|_| invalid())?;
        if times.len() > LEGACY_MAX_ROLLING || !rolling_valid(&times, at) {
            return Err(invalid());
        }
        Ok(())
    };
    legacy_times(value.get("direct").ok_or_else(invalid)?)?;
    let mut upgraded = value.clone();
    let groups = upgraded
        .get_mut("groups")
        .and_then(serde_json::Value::as_object_mut)
        .ok_or_else(invalid)?;
    for group in groups.values_mut() {
        let group = group.as_object_mut().ok_or_else(invalid)?;
        for key in ["queries", "judge"] {
            legacy_times(group.get(key).ok_or_else(invalid)?)?;
        }
        for key in ["mentions", "automatic"] {
            legacy_times(&group.remove(key).ok_or_else(invalid)?)?;
        }
        // Reject an already mixed schema instead of hiding an injected field.
        if group
            .insert("tasks".into(), serde_json::json!([]))
            .is_some()
        {
            return Err(invalid());
        }
        let social = group
            .get_mut("social")
            .and_then(serde_json::Value::as_object_mut)
            .ok_or_else(invalid)?;
        legacy_times(&social.remove("spoken").ok_or_else(invalid)?)?;
        if social
            .insert("heard".into(), serde_json::json!([]))
            .is_some()
        {
            return Err(invalid());
        }
    }
    upgraded["version"] = serde_json::json!(2);
    let mut snapshot: Snapshot = serde_json::from_value(upgraded).map_err(|_| invalid())?;
    // Validate the original restrictions before adding conservative unknowns;
    // malformed fields may not be normalized into a usable checkpoint.
    snapshot.validate_at(crate::storage::now())?;
    snapshot.unknown.passive = snapshot.unknown.passive.max(at.saturating_add(HOUR));
    snapshot.unknown.talk = snapshot.unknown.talk.max(at.saturating_add(HOUR));
    Ok(snapshot)
}

/// A settings edit retires sends, not already spent limits. Reassociate only
/// inside that profile transaction, from the exact prior bot and unchanged
/// credential/binding. Scope changes discard only affected group restrictions;
/// their uncertainty keeps the original observation's expiry, never a new TTL.
pub(crate) fn reassociate_tx(
    tx: &mut Transaction<'_>,
    previous: &bot_profile::Meta,
    next: &bot_profile::Meta,
    unchanged_groups: Option<&std::collections::HashSet<u32>>,
) -> io::Result<()> {
    if previous.credentials_generation != next.credentials_generation
        || previous.binding != next.binding
    {
        return Ok(());
    }
    let document = tx.read(RECORD)?;
    let Some(mut snapshot) = parse(document.as_ref())? else {
        return Ok(());
    };
    snapshot.validate_at(crate::storage::now())?;
    if !snapshot.same_bot(&Identity::of(previous)) {
        return Ok(());
    }
    if previous.schema < bot_profile::ROUTE_GROUP_SCHEMA
        && next.schema >= bot_profile::ROUTE_GROUP_SCHEMA
        && snapshot.images.is_none()
    {
        snapshot.images = Some(ImageControl::default());
    }
    if let Some(unchanged) = unchanged_groups {
        if let Some(images) = &mut snapshot.images {
            if images.groups.keys().any(|id| !unchanged.contains(id)) {
                images.unknown_until = images.unknown_until.max(snapshot.at.saturating_add(HOUR));
            }
            images.groups.retain(|id, _| unchanged.contains(id));
        }
        let changed = snapshot.groups.keys().any(|id| !unchanged.contains(id));
        let active_changed = snapshot
            .outbound
            .active
            .keys()
            .any(|id| !unchanged.contains(id));
        snapshot.groups.retain(|id, _| unchanged.contains(id));
        snapshot
            .outbound
            .active
            .retain(|id, _| unchanged.contains(id));
        if changed {
            snapshot.unknown.passive = snapshot
                .unknown
                .passive
                .max(snapshot.at.saturating_add(HOUR));
            snapshot.unknown.talk = snapshot.unknown.talk.max(snapshot.at.saturating_add(HOUR));
        }
        if active_changed {
            snapshot.unknown.active = snapshot
                .unknown
                .active
                .max((snapshot.at / DAY).saturating_add(1).saturating_mul(DAY));
        }
    }
    snapshot.identity = Identity::of(next);
    let value = serde_json::to_value(snapshot).map_err(|_| invalid())?;
    if document
        .as_ref()
        .is_none_or(|document| document.value != value)
    {
        tx.write(RECORD, value)?;
    }
    Ok(())
}

pub fn export(store: &Store) -> io::Result<Option<Snapshot>> {
    export_snapshot(&store.read_many(&[
        RECORD,
        bot_profile::RECORD,
        bot_profile::PENDING_META_RECORD,
    ])?)
}

pub(crate) fn export_snapshot(records: &HashMap<String, Document>) -> io::Result<Option<Snapshot>> {
    let Some(snapshot) = parse(records.get(RECORD))? else {
        return Ok(None);
    };
    snapshot.validate_at(crate::storage::now())?;
    let Some(meta) = records.get(bot_profile::RECORD) else {
        return Ok(None);
    };
    let meta: bot_profile::Meta =
        serde_json::from_value(meta.value.clone()).map_err(|_| invalid())?;
    if snapshot.same_bot(&Identity::of(&meta))
        && bot_profile::pending_stamp(records.get(bot_profile::PENDING_META_RECORD).cloned())?
            .is_none()
    {
        Ok(Some(snapshot))
    } else {
        Ok(None)
    }
}

/// The signed transport has already authenticated current membership and
/// source provenance. This transaction additionally binds the control copy to
/// the exact committed bot and canonical group roster.
pub(crate) fn accept_tx(tx: &mut Transaction<'_>, incoming: &Snapshot) -> io::Result<bool> {
    accept_tx_at(tx, incoming, crate::storage::now())
}

fn accept_tx_at(tx: &mut Transaction<'_>, incoming: &Snapshot, now: u64) -> io::Result<bool> {
    incoming.validate_at(now)?;
    if bot_profile::pending_stamp(tx.read(bot_profile::PENDING_META_RECORD)?)?.is_some() {
        return Ok(false);
    }
    let Some(meta) = tx.read(bot_profile::RECORD)? else {
        return Ok(false);
    };
    let meta: bot_profile::Meta = serde_json::from_value(meta.value).map_err(|_| invalid())?;
    if !incoming.same_bot(&Identity::of(&meta)) {
        return Ok(false);
    }
    let roster = groups::load_tx(tx)?;
    if incoming
        .groups
        .keys()
        .chain(incoming.outbound.active.keys())
        .chain(
            incoming
                .images
                .iter()
                .flat_map(|images| images.groups.keys()),
        )
        .any(|id| !roster.groups.iter().any(|group| group.local_id == *id))
    {
        return Err(invalid());
    }
    let previous = parse(tx.read(RECORD)?.as_ref())?;
    if previous.as_ref().is_some_and(|held| {
        held.same_bot(&incoming.identity)
            && (held.at > incoming.at
                || (held.at == incoming.at && held.source != incoming.source)
                || (held.source == incoming.source
                    && (held.at, held.sequence) >= (incoming.at, incoming.sequence)))
    }) {
        return Ok(false);
    }
    let mut next = incoming.clone();
    if let Some(held) = previous
        .as_ref()
        .filter(|held| held.same_bot(&incoming.identity))
    {
        images::merge(&mut next.images, held.images.as_ref(), next.at);
    }
    if let Some(held) = previous
        .as_ref()
        .filter(|held| held.same_bot(&incoming.identity) && held.source != incoming.source)
    {
        next.merge_known(held);
    }
    next.prune(next.at);
    next.validate_at(now)?;
    if previous.as_ref() == Some(&next) {
        return Ok(false);
    }
    tx.write(RECORD, serde_json::to_value(next).map_err(|_| invalid())?)?;
    Ok(true)
}

pub fn accept(store: &Store, incoming: &Snapshot) -> io::Result<bool> {
    let incoming = incoming.clone();
    store.transaction(move |tx| accept_tx(tx, &incoming))
}

/// Capture occurs on the worker; this blocking save runs off its event loop.
/// Rechecking the writer and committed identity prevents a late save from a
/// retired owner becoming a new checkpoint.
pub(crate) fn save(store: &Store, snapshot: &Snapshot) -> io::Result<bool> {
    let snapshot = snapshot.clone();
    let clustered = store
        .read("config.json")?
        .is_some_and(|doc| doc.value["cluster"]["enabled"] == true);
    store.transaction(move |tx| {
        if clustered {
            super::check_writer("同步机器人限制")
                .map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, "机器人运行节点已变化"))?;
        }
        let local = tx
            .read("config.json")?
            .and_then(|doc| doc.value["cluster"]["node_id"].as_str().map(str::to_string));
        if local.as_deref().is_some_and(|id| id != snapshot.source) {
            return Ok(false);
        }
        accept_tx(tx, &snapshot)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;
    use serde_json::json;

    fn identity() -> Identity {
        Identity {
            send_revision: 7,
            credentials_generation: 4,
            binding: bot_profile::Stamp {
                revision: 3,
                writer: "a".into(),
            },
        }
    }

    pub(super) fn fixture() -> TestStore {
        let fixture = TestStore::new("bot-controls");
        let mut meta = bot_profile::Meta::default();
        meta.stamp = bot_profile::Stamp {
            revision: 9,
            writer: "a".into(),
        };
        meta.send_revision = 7;
        meta.credentials_generation = 4;
        meta.binding = identity().binding;
        meta.knowledge_receipt = "a".repeat(64);
        fixture
            .1
            .write(bot_profile::RECORD, serde_json::to_value(meta).unwrap())
            .unwrap();
        fixture
            .1
            .write(
                groups::GROUPS_RECORD,
                json!({"groups":[
                    {"local_id":1,"openid":"canary-qq-group-a","enabled":true,"assistant":true},
                    {"local_id":2,"openid":"canary-qq-group-b","enabled":true,"assistant":true}
                ]}),
            )
            .unwrap();
        fixture
    }

    pub(super) fn put(store: &Store, snapshot: &Snapshot, now: u64) -> io::Result<bool> {
        let snapshot = snapshot.clone();
        store.transaction(move |tx| accept_tx_at(tx, &snapshot, now))
    }

    pub(super) fn copy(source: &str, at: u64, sequence: u64) -> Snapshot {
        let mut copy = Snapshot::new(source, at, sequence, identity());
        copy.groups.insert(1, Group::default());
        copy
    }

    fn legacy_value(snapshot: &Snapshot) -> serde_json::Value {
        let mut value = serde_json::to_value(snapshot).unwrap();
        value["version"] = json!(1);
        for group in value["groups"].as_object_mut().unwrap().values_mut() {
            let object = group.as_object_mut().unwrap();
            object.remove("tasks");
            object.insert("mentions".into(), json!([snapshot.at - 5]));
            object.insert("automatic".into(), json!([snapshot.at - 3]));
            let social = object.get_mut("social").unwrap().as_object_mut().unwrap();
            social.remove("heard");
            social.insert("spoken".into(), json!([snapshot.at - 3]));
        }
        value
    }

    #[test]
    fn legacy_upgrade_preserves_known_private_and_platform_controls_at_original_times() {
        let mut original = copy("a", 1000, 8);
        original.direct = vec![990];
        original.direct_asked = vec![Asked {
            hash: "b".repeat(64),
            at: 995,
        }];
        original.groups.get_mut(&1).unwrap().queries = vec![980];
        original.groups.get_mut(&1).unwrap().judge = vec![985];
        original.groups.get_mut(&1).unwrap().social.mute_until = 1550;
        original.groups.get_mut(&1).unwrap().social.fatigue = 0.6;
        original.groups.get_mut(&1).unwrap().social.fatigue_at = 999;
        original.outbound.cooldown_until = 1300;
        original.outbound.active.insert(1, 9);
        let value = legacy_value(&original);
        let projected = upgrade_legacy(&value).unwrap();
        assert_eq!((projected.at, projected.sequence), (1000, 8));
        assert_eq!(projected.source, original.source);
        assert_eq!(projected.identity, original.identity);
        assert_eq!(projected.direct, original.direct);
        assert_eq!(projected.direct_asked, original.direct_asked);
        assert_eq!(projected.groups[&1].queries, vec![980]);
        assert_eq!(projected.groups[&1].judge, vec![985]);
        assert_eq!(projected.groups[&1].social, original.groups[&1].social);
        assert_eq!(projected.outbound, original.outbound);
        assert!(projected.groups[&1].tasks.is_empty());
        let waits = projected.takeover(&identity(), "a", 1010, 30).unwrap();
        assert!(waits.allows(Path::Direct, 1010));
        assert!(waits.allows(Path::Active, 1010));
        assert_eq!(waits.until(Path::Passive), 4600);
        assert_eq!(waits.until(Path::Talk), 4600);
        assert_eq!(upgrade_legacy(&value).unwrap(), projected);
        assert!(waits.allows(Path::Talk, 4600));
        let stale = projected.takeover(&identity(), "a", 1100, 30).unwrap();
        assert!(
            !stale.allows(Path::Direct, 1100),
            "a real stale tail still waits conservatively"
        );
    }

    #[test]
    fn legacy_upgrade_refuses_invalid_or_mixed_shapes_before_discarding_old_counts() {
        let original = legacy_value(&copy("a", 1000, 1));
        for pointer in [
            "/direct",
            "/groups/1/mentions",
            "/groups/1/automatic",
            "/groups/1/judge",
            "/groups/1/social/spoken",
        ] {
            let mut malformed = original.clone();
            *malformed.pointer_mut(pointer).unwrap() = json!([1001]);
            assert!(upgrade_legacy(&malformed).is_err(), "{pointer}");
            *malformed.pointer_mut(pointer).unwrap() = json!(vec![999; 601]);
            assert!(
                upgrade_legacy(&malformed).is_err(),
                "legacy bound: {pointer}"
            );
        }
        let mut malformed = original.clone();
        malformed["groups"]["1"]["tasks"] = json!([]);
        assert!(upgrade_legacy(&malformed).is_err());
        let mut malformed = original.clone();
        malformed["groups"]["1"]["social"]["heard"] = json!([]);
        assert!(upgrade_legacy(&malformed).is_err());
        let mut malformed = original.clone();
        malformed["unknown"]["direct"] = json!(10_000);
        assert!(upgrade_legacy(&malformed).is_err());
        let mut malformed = original;
        malformed["groups"]["1"]["social"]["fatigue"] = json!(1.5);
        assert!(upgrade_legacy(&malformed).is_err());
    }

    #[test]
    fn original_timestamps_merge_without_double_debit_or_expiry_renewal() {
        let mut held = vec![1000, 1000, 1100];
        merge_hour(&mut held, &[1000, 1000, 1200], 1200);
        assert_eq!(held, vec![1000, 1000, 1100, 1200]);
        merge_hour(&mut held, &[1000, 1000, 1200], 1201);
        assert_eq!(held, vec![1000, 1000, 1100, 1200]);
        merge_hour(&mut held, &[1000, 1000, 1200], 4600);
        assert_eq!(held, vec![1100, 1200]);
    }

    #[test]
    fn copied_controls_are_sealed_exact_bot_state_and_reject_unknown_scopes() {
        let fixture = fixture();
        let mut first = copy("a", 1000, 1);
        first.direct = vec![990];
        first.groups.get_mut(&1).unwrap().social.mute_until = 1500;
        assert!(put(&fixture.1, &first, 1000).unwrap());
        assert!(!put(&fixture.1, &first, 1001).unwrap());
        let doc = fixture.1.read(RECORD).unwrap().unwrap();
        assert_eq!(parse(Some(&doc)).unwrap(), Some(first.clone()));
        let connection =
            rusqlite::Connection::open(fixture.1.data_dir().join("bilistream.db")).unwrap();
        let (sealed, bytes): (bool, Vec<u8>) = connection
            .query_row(
                "SELECT encrypted,payload FROM documents WHERE name=?1",
                [RECORD],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert!(sealed);
        assert!(serde_json::from_slice::<serde_json::Value>(&bytes).is_err());
        first.identity.binding.revision += 1;
        first.at = 1002;
        assert!(!put(&fixture.1, &first, 1002).unwrap());
        first.identity = identity();
        first.groups.insert(9, Group::default());
        assert!(put(&fixture.1, &first, 1002).is_err());
        assert_eq!(
            fixture.1.read(RECORD).unwrap().unwrap().revision,
            doc.revision
        );
    }

    #[test]
    fn source_order_and_explicit_unmute_do_not_resurrect_older_restrictions() {
        let fixture = fixture();
        let mut first = copy("a", 1000, 1);
        first.groups.get_mut(&1).unwrap().social.mute_until = 1500;
        assert!(put(&fixture.1, &first, 1000).unwrap());
        let mut unmuted = first.clone();
        unmuted.sequence = 2;
        unmuted.groups.get_mut(&1).unwrap().social.mute_until = 0;
        assert!(put(&fixture.1, &unmuted, 1000).unwrap());
        assert!(!put(&fixture.1, &first, 1000).unwrap());
        let held = parse(fixture.1.read(RECORD).unwrap().as_ref())
            .unwrap()
            .unwrap();
        assert_eq!(held.groups[&1].social.mute_until, 0);
        let mut next_owner = copy("b", 1001, 1);
        next_owner.groups.get_mut(&1).unwrap().tasks = vec![1001];
        assert!(put(&fixture.1, &next_owner, 1001).unwrap());
        assert!(!put(&fixture.1, &unmuted, 1002).unwrap());
    }

    #[test]
    fn cross_owner_overlap_keeps_later_mute_and_higher_day_spend() {
        let fixture = fixture();
        let mut old = copy("a", 1000, 1);
        old.groups.get_mut(&1).unwrap().tasks = vec![900, 950];
        old.groups.get_mut(&1).unwrap().social.mute_until = 1500;
        old.outbound.active.insert(1, 9);
        old.outbound.cooldown_until = 1300;
        assert!(put(&fixture.1, &old, 1000).unwrap());
        let mut new = copy("b", 1001, 1);
        new.groups.get_mut(&1).unwrap().tasks = vec![950, 1001];
        new.groups.get_mut(&1).unwrap().social.mute_until = 1200;
        new.outbound.active.insert(1, 2);
        assert!(put(&fixture.1, &new, 1001).unwrap());
        let held = parse(fixture.1.read(RECORD).unwrap().as_ref())
            .unwrap()
            .unwrap();
        assert_eq!(held.groups[&1].tasks, vec![900, 950, 1001]);
        assert_eq!(held.groups[&1].social.mute_until, 1500);
        assert_eq!(held.outbound.active[&1], 9);
        assert_eq!(held.outbound.cooldown_until, 1300);
    }

    #[test]
    fn recovery_is_path_specific_and_unknown_deadlines_survive_handoff() {
        let now = DAY - 100;
        let mut old = copy("a", now, 1);
        old.unknown.active = DAY;
        let known = recovery(Some(&old), &identity(), Some("a"), now + 10, 30);
        assert!(known.allows(Path::Direct, now + 10));
        assert!(known.allows(Path::Passive, now + 10));
        assert!(known.allows(Path::Talk, now + 10));
        assert!(!known.allows(Path::Active, now + 10));
        assert_eq!(known.waits(now + 10)[0].until, DAY);
        assert!(known.current(DAY));
        let missing = recovery(None, &identity(), Some("a"), now, 30);
        assert_eq!(missing.direct, now + HOUR);
        assert_eq!(missing.active, DAY);
        let mut next = copy("b", now + 5, 1);
        next.unknown = missing.clone();
        let third = recovery(Some(&next), &identity(), Some("b"), now + 10, 30);
        assert_eq!(third, missing, "handoff cannot restart existing waits");
        assert!(
            Unknown::default().current(now),
            "verified fresh install has no inherited wait"
        );
        let stale = recovery(Some(&old), &identity(), Some("a"), now + 60, 30);
        assert!(!stale.allows(Path::Passive, now + 60));
        let wrong_source = recovery(Some(&old), &identity(), Some("c"), now + 10, 30);
        assert!(!wrong_source.allows(Path::Direct, now + 10));
    }

    #[test]
    fn pending_profile_and_wrong_generation_never_export_as_current_controls() {
        let fixture = fixture();
        let first = copy("a", 1000, 1);
        assert!(put(&fixture.1, &first, 1000).unwrap());
        assert!(export(&fixture.1).unwrap().is_some());
        fixture
            .1
            .write(
                bot_profile::PENDING_META_RECORD,
                json!({"revision":10,"writer":"a"}),
            )
            .unwrap();
        assert!(export(&fixture.1).unwrap().is_none());
        let mut later = first.clone();
        later.at += 1;
        assert!(!put(&fixture.1, &later, 1001).unwrap());
        fixture
            .1
            .write(bot_profile::PENDING_META_RECORD, serde_json::Value::Null)
            .unwrap();
        assert!(
            export(&fixture.1).unwrap().is_some(),
            "completed pending marker is null, not absent"
        );
        assert!(put(&fixture.1, &later, 1001).unwrap());
    }

    #[test]
    fn bounds_reject_future_timestamps_unbounded_arrays_and_plain_ids() {
        let mut copy = copy("a", 1000, 1);
        copy.direct = vec![1001];
        assert!(copy.validate_at(1000).is_err());
        copy.direct = vec![1000; MAX_ROLLING + 1];
        assert!(copy.validate_at(1000).is_err());
        copy.direct.clear();
        copy.groups.get_mut(&1).unwrap().asked.push(Asked {
            hash: "canary-raw-msg-id".into(),
            at: 1000,
        });
        assert!(copy.validate_at(1000).is_err());
        copy.groups.get_mut(&1).unwrap().asked.clear();
        copy.outbound.cooldown_until = 1000 + super::super::outbound::COOLDOWN_MAX + 1;
        assert!(copy.validate_at(1000).is_err());
        copy.outbound.cooldown_until = 0;
        copy.source = "a\ncanary".into();
        assert!(copy.validate_at(1000).is_err());
        assert!(!format!("{copy:?}").contains("canary"));
    }
}
