//! One lock and one sealed record: the assistant's memory.
//!
//! Two pieces of state live here because the same two callers (`llm::run` and
//! the worker) read and write both:
//!
//! * one `Arc<Mutex<Memory>>` — the per-scope short-term rings, the reply
//!   leases and direct-chat history. The lock is never held across an
//!   `await`: a caller takes it, calls one synchronous method, and lets go.
//! * one sealed store record, [`MEMORY_RECORD`] — member names and explicit notes. It is
//!   read and written **outside** that lock so a slow database never blocks a
//!   reply, and it is sealed by the storage layer because only the five plain
//!   names in [`crate::storage::NAMES`] are stored in the clear.
//!
//! Everything is best effort by design: a full lease returns `None` and the
//! caller stays silent, a turn that looks like a secret is dropped rather than
//! stored, and losing the RAM half on restart is acceptable because the record
//! is the durable half.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use ring::hmac;
use serde::{Deserialize, Serialize};

use crate::storage::Store;

pub(crate) mod bilibili;
pub(crate) mod community;
pub(crate) mod curated;
pub(crate) mod names;
mod panel;
pub(crate) mod transition;
pub(crate) use names::{MemberNames, ObservedName};
pub(crate) use panel::{delete_member_checked, member_rows, panel_snapshot, MemberSelection};

/// The record member names and explicit notes live in. Deliberately absent from
/// [`crate::storage::NAMES`], which is what keeps it out of the exportable
/// backups and out of the plaintext whitelist.
pub(crate) const MEMORY_RECORD: &str = "notify-llm-memory";
pub(crate) const CONSOLIDATION_COOLDOWN_SECS: u64 = 90;

/// A captured RoomLog window. Identities are RAM-only and never enter Debug or JSON.
pub(crate) struct ConsolidationWindow {
    pub(crate) now: u64,
    pub(crate) log: Vec<super::room::LogLine>,
    pub(crate) context: Vec<super::room::LogLine>,
    pub(crate) speakers: BTreeMap<String, String>,
    pub(crate) captured: u64,
    pub(crate) received: u64,
    pub(crate) dropped: u64,
    pub(crate) input_binding: Option<String>,
    /// Set at the durable physical-attempt boundary, including unknown outcomes.
    pub(crate) consumed: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) admitted: Arc<std::sync::Mutex<Vec<String>>>,
}

impl std::fmt::Debug for ConsolidationWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsolidationWindow")
            .field("lines", &self.log.len())
            .field("speakers", &self.speakers.len())
            .finish()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ConsolidationCounts {
    pub(crate) proposed: usize,
    pub(crate) episodes: usize,
    pub(crate) members: usize,
}

/// The channel roster `knowledge` reads. Owned by the WebUI; we only borrow the
/// names out of it.
const CHANNELS_RECORD: &str = "channels.json";

/// Turns kept for the prompt: six rounds, four thousand characters, thirty idle
/// minutes. Counted in characters rather than bytes because the budget that
/// matters is the model's context window, and a relay tokenizes one CJK
/// character as roughly one unit however many bytes it costs here.
const SHORT_TURNS: usize = 6;
const SHORT_CHARS: usize = 4 * 1024;
const IDLE_SECS: u64 = 1800;

/// Operator-tunable short-ring budgets. Defaults match the historical constants.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RingBudgets {
    pub turns: usize,
    pub chars: usize,
    pub idle_secs: u64,
}

impl Default for RingBudgets {
    fn default() -> Self {
        Self {
            turns: SHORT_TURNS,
            chars: SHORT_CHARS,
            idle_secs: IDLE_SECS,
        }
    }
}

impl RingBudgets {
    pub(crate) fn from_config(mem: &crate::notify::config::LlmMemory) -> Self {
        let s = mem.sanitized();
        Self {
            turns: s.short_turns as usize,
            chars: s.short_chars as usize,
            idle_secs: s.idle_secs,
        }
    }
}

/// One reply at a time per conversation, two at a time across the process.
const SCOPE_LIMIT: u32 = 1;
const GLOBAL_LIMIT: u32 = 2;

/// Recall and knowledge caps. Both are tiny on purpose: the tail `system` block
/// competes with the conversation, not with itself.
const KNOWLEDGE_LIMIT: usize = 2;
const KNOWLEDGE_CHARS: usize = 240;

/// Member-profile caps. One row per speaker is unbounded by nature — a busy
/// group has hundreds of people — so the newest are kept and the rest age out.
const MEMBERS_PER_GROUP: usize = 200;
const MEMBERS_TOTAL: usize = 1000;

/// What a member profile may carry into the prompt. The whole point is a short
/// line about *this* speaker, not a dossier.
pub(super) const MEMBER_CONTEXT_CHARS: usize = 360;
const MEMBER_LABEL_CHARS: usize = 24;

/// How many `@` message ids are remembered per scope. The same message can also
/// arrive as a `GROUP_MESSAGE_CREATE`, and answering it twice is the one
/// duplicate a group would actually notice.
pub(crate) const ASKED_IDS: usize = 16;

/// How many of our own group message handles are remembered per scope, so a
/// later message that quotes one can be recognised as a reply to us. Each
/// message leaves two (its id and its `ref_idx`), so this is our last eight
/// messages: about one screenful of chat — further back the quote is no longer
/// about this conversation.
const BOT_IDS: usize = 16;
/// Which conversation a turn belongs to. Groups are keyed by their local id so
/// a group rename cannot split or merge a bucket; private chat is one bucket.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Scope {
    Group(u32),
    Bilibili(u64),
    /// Only the private-chat branch of `run` constructs this, and that branch
    /// arrives after the group one. The variant is part of the contract the
    /// orchestrator is written against, so it stays rather than being added
    /// back later: every bucket here is keyed by `Scope` and a missing variant
    /// would mean a second memory map for direct chat.
    #[allow(dead_code)]
    Direct,
}

/// One person's addressing information, keyed by a salted hash of their openid.
///
/// `key` is the only identifier that leaves this module: the panel lists rows by
/// it and deletes by it, and no openid ever reaches the record, a log line, or
/// the WebUI. `scope` is implied by `local_id` (member profiles are per group).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Member {
    pub local_id: u32,
    pub key: String,
    /// A retained addressing label, used when no preferred or observed name exists.
    pub label: String,
    pub at: u64,
    pub names: MemberNames,
    #[serde(default)]
    pub origin: Option<crate::notify::scope::Origin>,
}

impl Member {
    pub(crate) fn display_name(&self) -> String {
        self.names.display(&self.label, &self.key)
    }
}

/// A held reply slot. Dropping it is the only way to give the slot back, so a
/// cancelled or panicking reply cannot leak capacity.
pub(crate) struct Lease {
    memory: Arc<Mutex<Memory>>,
    scope: Scope,
    direct_epoch: u64,
}

impl Lease {
    pub(crate) fn scope(&self) -> Scope {
        self.scope
    }

    pub(crate) fn is_current(&self) -> bool {
        lock(&self.memory).lease_current(self)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut memory = lock(&self.memory);
        if memory.lease_current(self) {
            memory.release(self.scope);
        }
    }
}

/// Background image work consumes the same global model capacity without
/// claiming a conversation's turn identity. Room rotation does not release a
/// still-running image request; its owned lease does that exactly once.
pub(crate) struct BackgroundLease(Arc<Mutex<Memory>>);
impl Drop for BackgroundLease {
    fn drop(&mut self) {
        let mut memory = lock(&self.0);
        memory.running = memory.running.saturating_sub(1);
    }
}

/// The in-RAM half. Fields are private: every read and write goes through a
/// method so the budgets cannot be bypassed.
#[derive(Default)]
pub(crate) struct Memory {
    short: HashMap<Scope, Ring>,
    inflight: HashMap<Scope, u32>,
    running: u32,
    direct_epoch: u64,
    bili_epoch: u64,
    consolidation: Option<Arc<tokio::sync::Semaphore>>,
    channels: ChannelIndex,
    /// Digests of answered inputs and their original time, oldest first.
    asked: HashMap<Scope, Vec<crate::notify::bot_control::Asked>>,
    /// Ids of our own group messages, oldest first.
    said: HashMap<Scope, VecDeque<String>>,
}

impl Memory {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Take a reply slot for `scope`, or `None` when one is already running
    /// here or two are running anywhere. `None` means silence, never a queue:
    /// a queued reply would answer a question the group has moved past.
    ///
    /// This is an associated function rather than a method because
    /// `self: &Arc<Mutex<Self>>` is not a legal receiver: the type has to
    /// dereference to `Self`, and `&Arc<Mutex<Self>>` dereferences to
    /// `Mutex<Self>`. Call it as `Memory::begin(&memory, scope)`.
    pub(crate) fn begin(memory: &Arc<Mutex<Self>>, scope: Scope) -> Option<Lease> {
        let mut held = lock(memory);
        if held.inflight.get(&scope).copied().unwrap_or(0) >= SCOPE_LIMIT {
            return None;
        }
        if held.running >= GLOBAL_LIMIT {
            return None;
        }
        held.inflight.insert(scope, SCOPE_LIMIT);
        held.running += 1;
        Some(Lease {
            memory: Arc::clone(memory),
            scope,
            direct_epoch: if matches!(scope, Scope::Bilibili(_)) {
                held.bili_epoch
            } else {
                held.direct_epoch
            },
        })
    }

    pub(crate) fn begin_background(memory: &Arc<Mutex<Self>>) -> Option<BackgroundLease> {
        let mut held = lock(memory);
        if held.running >= GLOBAL_LIMIT {
            return None;
        }
        held.running += 1;
        Some(BackgroundLease(Arc::clone(memory)))
    }

    /// QQ and Bili obtain the same two consolidation slots from their shared
    /// runtime Memory. Isolated installations/tests own separate coordinators.
    pub(crate) fn begin_consolidation(
        memory: &Arc<Mutex<Self>>,
    ) -> Option<tokio::sync::OwnedSemaphorePermit> {
        let semaphore = lock(memory)
            .consolidation
            .get_or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(2)))
            .clone();
        semaphore.try_acquire_owned().ok()
    }

    /// Retire only this binding's private conversation. A delayed old Lease
    /// must not release the next binding's slot or count against its capacity.
    pub(crate) fn rotate_direct(&mut self) {
        self.direct_epoch = self.direct_epoch.wrapping_add(1);
        self.short.remove(&Scope::Direct);
        self.asked.remove(&Scope::Direct);
        self.said.remove(&Scope::Direct);
        if let Some(count) = self.inflight.remove(&Scope::Direct) {
            self.running = self.running.saturating_sub(count);
        }
    }

    /// Canonical group ids may be replaced by an authoritative profile. Keep
    /// only unchanged identity mappings; never attribute an old id's local
    /// reply/dedup facts to the new group occupying that number.
    pub(crate) fn retain_group_scopes(&mut self, unchanged: &std::collections::HashSet<u32>) {
        let keep = |scope: &Scope| match scope {
            Scope::Direct | Scope::Bilibili(_) => true,
            Scope::Group(id) => unchanged.contains(id),
        };
        self.short.retain(|scope, _| keep(scope));
        self.asked.retain(|scope, _| keep(scope));
        self.said.retain(|scope, _| keep(scope));
    }

    pub(crate) fn rotate_bilibili(&mut self) {
        self.bili_epoch = self.bili_epoch.wrapping_add(1);
        self.short
            .retain(|scope, _| !matches!(scope, Scope::Bilibili(_)));
        self.asked
            .retain(|scope, _| !matches!(scope, Scope::Bilibili(_)));
        self.said
            .retain(|scope, _| !matches!(scope, Scope::Bilibili(_)));
        let retired: u32 = self
            .inflight
            .iter()
            .filter(|(scope, _)| matches!(scope, Scope::Bilibili(_)))
            .map(|(_, count)| *count)
            .sum();
        self.inflight
            .retain(|scope, _| !matches!(scope, Scope::Bilibili(_)));
        self.running = self.running.saturating_sub(retired);
    }

    fn lease_current(&self, lease: &Lease) -> bool {
        match lease.scope {
            Scope::Direct => lease.direct_epoch == self.direct_epoch,
            Scope::Bilibili(_) => lease.direct_epoch == self.bili_epoch,
            Scope::Group(_) => true,
        }
    }

    pub(crate) fn turns_for(
        &self,
        lease: &Lease,
        now: u64,
        budgets: RingBudgets,
    ) -> Vec<(String, String)> {
        if self.lease_current(lease) {
            self.turns_with(lease.scope, now, budgets)
        } else {
            Vec::new()
        }
    }

    pub(crate) fn remember_current(
        &mut self,
        lease: &Lease,
        user: &str,
        assistant: &str,
        now: u64,
        budgets: RingBudgets,
    ) {
        if self.lease_current(lease) {
            self.remember_with(lease.scope, user, assistant, now, budgets);
        }
    }

    /// Peek whether this scope already holds a reply lease (R-flight).
    /// Does not consult the global cap — coalesce only cares about this room.
    pub(crate) fn scope_busy(memory: &Arc<Mutex<Self>>, scope: Scope) -> bool {
        let held = lock(memory);
        held.inflight.get(&scope).copied().unwrap_or(0) >= SCOPE_LIMIT
    }

    /// Record a turn that the group actually saw. Only a successful passive
    /// reply gets here, so a query, a failure line, or a refusal never pollutes
    /// the history the next turn is built from.
    #[cfg(test)]
    pub(crate) fn remember(&mut self, scope: Scope, user: &str, assistant: &str, now: u64) {
        let _ = self.remember_with(scope, user, assistant, now, RingBudgets::default());
    }

    /// Record a turn under explicit short-ring budgets. Returns the turns the
    /// budget dropped (oldest first).
    fn remember_with(
        &mut self,
        scope: Scope,
        user: &str,
        assistant: &str,
        now: u64,
        budgets: RingBudgets,
    ) -> Vec<(String, String)> {
        if !matches!(scope, Scope::Direct) {
            return Vec::new();
        }
        let user = user.trim();
        let assistant = assistant.trim();
        if user.is_empty() || assistant.is_empty() {
            return Vec::new();
        }
        if is_rejected(user) || is_rejected(assistant) {
            tracing::debug!("LLM 助手：短期记忆跳过一条疑似含密钥或链接的对话");
            return Vec::new();
        }
        let ring = self.short.entry(scope).or_default();
        if !ring.fresh_with(now, budgets.idle_secs) && ring.last_at != 0 {
            ring.clear();
        }
        ring.turns.push_back(Turn {
            user: user.to_owned(),
            assistant: assistant.to_owned(),
        });
        ring.chars += user.chars().count() + assistant.chars().count();
        ring.last_at = now;
        let mut dropped = Vec::new();
        while ring.turns.len() > budgets.turns {
            if let Some(turn) = ring.take_oldest() {
                dropped.push((turn.user, turn.assistant));
            } else {
                break;
            }
        }
        while ring.chars > budgets.chars && !ring.turns.is_empty() {
            if let Some(turn) = ring.take_oldest() {
                dropped.push((turn.user, turn.assistant));
            } else {
                break;
            }
        }
        dropped
    }

    /// The turns to replay, oldest first. A stale bucket reads as empty without
    /// being cleared, so a reader never needs the write side of the lock.
    #[cfg(test)]
    pub(crate) fn turns(&self, scope: Scope, now: u64) -> Vec<(String, String)> {
        self.turns_with(scope, now, RingBudgets::default())
    }

    fn turns_with(&self, scope: Scope, now: u64, budgets: RingBudgets) -> Vec<(String, String)> {
        let Some(ring) = self.short.get(&scope) else {
            return Vec::new();
        };
        if !ring.fresh_with(now, budgets.idle_secs) {
            return Vec::new();
        }
        ring.turns
            .iter()
            .map(|turn| (turn.user.clone(), turn.assistant.clone()))
            .collect()
    }

    /// Remember the original arrival time; duplicate deliveries cannot renew
    /// the longest QQ passive window or expose raw message ids to peers.
    pub(crate) fn note_asked_at(&mut self, scope: Scope, msg_id: &str, now: u64) {
        if msg_id.is_empty() {
            return;
        }
        let row = crate::notify::bot_control::Asked {
            hash: asked_hash(msg_id),
            at: now,
        };
        crate::notify::bot_control::merge_asked(self.asked.entry(scope).or_default(), &[row], now);
    }

    pub(crate) fn was_asked_at(&self, scope: Scope, msg_id: &str, now: u64) -> bool {
        if msg_id.is_empty() {
            return false;
        }
        let hash = asked_hash(msg_id);
        self.asked.get(&scope).is_some_and(|rows| {
            rows.iter().any(|row| {
                row.hash == hash
                    && row.at <= now
                    && now.saturating_sub(row.at) < crate::notify::bot_control::HOUR
            })
        })
    }

    pub(crate) fn control_asked(
        &self,
        scope: Scope,
        now: u64,
    ) -> Vec<crate::notify::bot_control::Asked> {
        self.asked.get(&scope).map_or_else(Vec::new, |rows| {
            rows.iter()
                .filter(|row| {
                    row.at <= now && now.saturating_sub(row.at) < crate::notify::bot_control::HOUR
                })
                .cloned()
                .collect()
        })
    }

    pub(crate) fn restore_asked(
        &mut self,
        scope: Scope,
        rows: &[crate::notify::bot_control::Asked],
        now: u64,
    ) {
        crate::notify::bot_control::merge_asked(self.asked.entry(scope).or_default(), rows, now);
    }

    #[cfg(test)]
    pub(crate) fn note_asked(&mut self, scope: Scope, msg_id: &str) {
        self.note_asked_at(scope, msg_id, crate::storage::now());
    }

    #[cfg(test)]
    pub(crate) fn was_asked(&self, scope: Scope, msg_id: &str) -> bool {
        self.was_asked_at(scope, msg_id, crate::storage::now())
    }

    /// Remember an id QQ gave one of our own group messages.
    pub(crate) fn note_said(&mut self, scope: Scope, msg_id: &str) {
        push_id(&mut self.said, scope, msg_id, BOT_IDS);
    }

    /// Whether `msg_id` is one of our own recent messages in this scope.
    pub(crate) fn was_said(&self, scope: Scope, msg_id: &str) -> bool {
        has_id(&self.said, scope, msg_id)
    }

    /// K: the operator's channel roster, matched by the longest alias in the
    /// query. Cached on `channels.json`'s store revision, so the roster is
    /// re-parsed only when the panel actually saved it — and a failed parse
    /// keeps the previous index and leaves the revision alone so the next turn
    /// tries again.
    ///
    /// Both store calls are cache reads, never a transaction: this runs while
    /// the caller holds the memory lock.
    pub(crate) fn knowledge(&mut self, store: &Store, query: &str) -> Vec<String> {
        self.refresh_channels(store);
        let needle = query.to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        let mut hits: Vec<(usize, String)> = Vec::new();
        for entry in &self.channels.entries {
            let mut longest = 0usize;
            for candidate in std::iter::once(&entry.name).chain(entry.aliases.iter()) {
                let candidate = candidate.trim().to_lowercase();
                let length = candidate.chars().count();
                // A one-character alias matches half the alphabet and would
                // drag an unrelated channel into every reply.
                if length < 2 {
                    continue;
                }
                if needle.contains(&candidate) {
                    longest = longest.max(length);
                }
            }
            if longest > 0 {
                hits.push((longest, entry.line()));
            }
        }
        hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        let mut out: Vec<String> = Vec::new();
        let mut used = 0usize;
        for (_, line) in hits {
            if out.len() >= KNOWLEDGE_LIMIT {
                break;
            }
            let cost = line.chars().count();
            if used + cost > KNOWLEDGE_CHARS {
                break;
            }
            used += cost;
            out.push(line);
        }
        out
    }

    fn refresh_channels(&mut self, store: &Store) {
        let revision = match store.revision(CHANNELS_RECORD) {
            Ok(revision) => revision,
            Err(_) => {
                tracing::debug!("LLM 助手：频道索引 revision 读取失败，沿用上次");
                return;
            }
        };
        if revision == self.channels.rev {
            return;
        }
        let document = match store.read(CHANNELS_RECORD) {
            Ok(document) => document,
            Err(_) => {
                tracing::debug!("LLM 助手：频道索引读取失败，沿用上次");
                return;
            }
        };
        let Some(document) = document else {
            // No roster at all: drop the index so a deleted channel cannot
            // linger in replies.
            self.channels = ChannelIndex::default();
            return;
        };
        match serde_json::from_value::<ChannelsDoc>(document.value) {
            Ok(doc) => {
                let entries = doc
                    .channels
                    .into_iter()
                    .filter(|channel| !channel.name.trim().is_empty())
                    .map(|channel| ChannelEntry {
                        name: channel.name.trim().to_owned(),
                        aliases: channel
                            .aliases
                            .into_iter()
                            .map(|alias| alias.trim().to_owned())
                            .filter(|alias| !alias.is_empty())
                            .collect(),
                    })
                    .collect();
                self.channels = ChannelIndex {
                    rev: revision,
                    entries,
                };
            }
            Err(_) => {
                // Keep the old entries and the old revision: the next turn
                // retries instead of pinning a broken parse forever.
                tracing::debug!("LLM 助手：频道索引解析失败，沿用上次");
            }
        }
    }

    /// Give the slot back. Split from `Drop` so the release is testable and the
    /// counters cannot underflow into a permanent refusal.
    fn release(&mut self, scope: Scope) {
        if let Some(count) = self.inflight.get_mut(&scope) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                self.inflight.remove(&scope);
            }
        }
        self.running = self.running.saturating_sub(1);
    }
}

pub(crate) fn clear_members(
    store: &Store,
    local_id: Option<u32>,
    origin: Option<crate::notify::scope::Origin>,
    domain: Option<crate::notify::scope::Domain>,
    expected_revision: Option<u64>,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> std::io::Result<u64> {
    if local_id == Some(0) || domain.as_ref().is_some_and(|domain| !matches!(domain,crate::notify::scope::Domain::QqGroup{local_id:id,..} if Some(*id)==local_id)) {
        return Err(invalid("成员范围无效"));
    }
    let names = [
        crate::notify::store::CONFIG_RECORD,
        crate::notify::groups::GROUPS_RECORD,
    ];
    let records = store.read_many(&names)?;
    let revisions = names.map(|name| (name, records.get(name).map(|doc| doc.revision)));
    let current_qq = local_id.and_then(|id| panel::qq_domain(store, id));
    crate::notify::bot_profile::mutate(store, move |tx| {
        if !current()
            || expected_revision.is_some_and(|expected| {
                tx.revision(MEMORY_RECORD).ok().flatten().unwrap_or(0) != expected
            })
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "成员资料或关联已更新，请重新读取",
            ));
        }
        if domain.is_some() {
            for (name, revision) in &revisions {
                if tx.revision(name)? != *revision {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WouldBlock,
                        "成员范围已变化",
                    ));
                }
            }
        }
        let mut record = tx
            .read(MEMORY_RECORD)?
            .map(|document| parse_record(document.value))
            .transpose()?
            .unwrap_or_default();
        record.members.retain(|member| {
            !(local_id.is_none_or(|id| member.local_id == id)
                && domain.as_ref().is_none_or(|domain| {
                    panel::domain_for(member, current_qq.as_ref()).as_ref() == Some(domain)
                })
                && origin
                    .as_ref()
                    .is_none_or(|origin| member.origin.as_ref() == Some(origin)))
        });
        record.notes.retain(|note| !matches!(&note.audience,
            crate::notify::scope::Audience::Member {domain:held @ crate::notify::scope::Domain::QqGroup{local_id:id,..},origin:source,..}
                if local_id.is_none_or(|selected|*id==selected) && domain.as_ref().is_none_or(|domain|domain==held) && origin.as_ref().is_none_or(|origin|origin==source)));
        record.generation = record
            .generation
            .checked_add(1)
            .ok_or_else(|| invalid("成员版本已用尽"))?;
        record.revision = record
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("成员版本已用尽"))?;
        record.updated_at = crate::storage::now();
        if !current() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "成员关联已变化",
            ));
        }
        tx.write(
            MEMORY_RECORD,
            serde_json::to_value(record).map_err(std::io::Error::other)?,
        )
    })
}

// ---------------------------------------------------------------------------
// Member profiles

/// The stable handle for one speaker: `hex(HMAC-SHA256(salt, scope ‖ 0x1f ‖
/// openid))[..16]`.
///
/// One-way on purpose. The panel needs a key to delete a row by and nothing
/// else, and the salt lives in the same sealed record as the rows, so copying
/// the record to another node keeps the same person on the same key instead of
/// splitting them in two.
pub(crate) fn member_key(salt_hex: &str, scope: Scope, openid: &str) -> Option<String> {
    let salt = unhex(salt_hex)?;
    if salt.is_empty() || openid.is_empty() {
        return None;
    }
    let mut message = scope_slug(scope).into_bytes();
    message.push(0x1f);
    message.extend_from_slice(openid.as_bytes());
    let key = hmac::Key::new(hmac::HMAC_SHA256, &salt);
    Some(hex_of(hmac::sign(&key, &message).as_ref())[..16].to_owned())
}

/// The scope half of the key. A group's local id is stable across renames, which
/// is the whole reason the roster is keyed by it too.
fn scope_slug(scope: Scope) -> String {
    match scope {
        Scope::Group(local_id) => format!("g{local_id}"),
        Scope::Direct => "direct".to_owned(),
        Scope::Bilibili(room) => format!("bili-room:{room}"),
    }
}

/// The line this speaker's profile contributes to the tail, if there is one.
///
/// Read on every reply rather than cached: the record is small, the read is one
/// row, and an updated name should be used on the next reply.
pub(crate) fn profile(store: &Store, scope: Scope, openid: &str) -> Option<String> {
    if let Scope::Bilibili(room) = scope {
        return bilibili::profile(store, room, openid);
    }
    let Scope::Group(local_id) = scope else {
        return None;
    };
    let record = read_record(store)?;
    let key = member_key(&record.salt, scope, openid)?;
    let member = record
        .members
        .iter()
        .find(|member| member.local_id == local_id && member.key == key)?;
    let line = member_line(member, crate::storage::now());
    if line.is_empty() {
        None
    } else {
        Some(line)
    }
}

/// Read every profile, for the panel. Ordered newest first so the UI does not
/// have to sort what it just received.
#[cfg(test)]
pub(crate) fn load_members(store: &Store) -> std::io::Result<Vec<Member>> {
    let Some(document) = store.read(MEMORY_RECORD)? else {
        return Ok(Vec::new());
    };
    let mut record = parse_record(document.value)?;
    record.members.sort_by_key(|member| {
        std::cmp::Reverse(
            member
                .at
                .max(member.names.observed.as_ref().map_or(0, |name| name.at)),
        )
    });
    Ok(record.members)
}

pub(crate) fn names_limited(store: &Store) -> bool {
    read_record(store).is_some_and(|record| record.names_limited)
}

pub(crate) fn observe_member(
    store: &Store,
    local_id: u32,
    identity: &str,
    observed: ObservedName,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> std::io::Result<bool> {
    observe_member_from(
        store,
        local_id,
        Scope::Group(local_id),
        identity,
        observed,
        current,
    )
}

pub(crate) fn observe_member_from(
    store: &Store,
    local_id: u32,
    source_scope: Scope,
    identity: &str,
    observed: ObservedName,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> std::io::Result<bool> {
    if local_id == 0 || identity.is_empty() || !current() {
        return Ok(false);
    }
    if matches!(
        source_scope,
        Scope::Direct | Scope::Group(0) | Scope::Bilibili(0)
    ) {
        return Err(invalid("成员来源无效"));
    }
    if let Some(record) = read_record(store) {
        let key = member_key(&record.salt, source_scope, identity);
        if let Some(held) = record
            .members
            .iter()
            .find(|member| member.local_id == local_id && Some(&member.key) == key.as_ref())
        {
            if !held.names.clone().observe(observed.clone()) {
                return Ok(false);
            }
        }
    }
    let identity = identity.to_owned();
    let origin = super::memory_binding::origin_for_scope(store, source_scope).ok();
    crate::notify::bot_profile::mutate(store, move |tx| {
        if !current() {
            return Err(invalid("成员观察权限已失效"));
        }
        let mut record = tx
            .read(MEMORY_RECORD)?
            .map(|document| parse_record(document.value))
            .transpose()?
            .unwrap_or_default();
        if record.salt.is_empty() {
            record.salt = new_salt()?;
        }
        let key = member_key(&record.salt, source_scope, &identity)
            .ok_or_else(|| invalid("成员身份无效"))?;
        let previous = record.members.clone();
        let index = match record
            .members
            .iter()
            .position(|member| member.local_id == local_id && member.key == key)
        {
            Some(index) => index,
            None if record.members.len() >= MEMBERS_TOTAL
                || record
                    .members
                    .iter()
                    .filter(|member| member.local_id == local_id)
                    .count()
                    >= MEMBERS_PER_GROUP =>
            {
                record.names_limited = true;
                tx.write(
                    MEMORY_RECORD,
                    serde_json::to_value(record).map_err(std::io::Error::other)?,
                )?;
                return Ok(false);
            }
            None => {
                record.members.push(Member {
                    local_id,
                    key,
                    at: observed.at,
                    origin: origin.clone(),
                    ..Default::default()
                });
                record.members.len() - 1
            }
        };
        if !record.members[index].names.observe(observed.clone()) {
            return Ok(false);
        }
        let accepted =
            names::trim_aliases(record.members.iter_mut().map(|member| &mut member.names));
        if !accepted {
            record.members = previous;
        }
        record.names_limited = !accepted;
        record.revision = record.revision.saturating_add(1);
        record.updated_at = observed.at;
        if !current() {
            return Err(invalid("成员观察权限已失效"));
        }
        tx.write(
            MEMORY_RECORD,
            serde_json::to_value(record).map_err(std::io::Error::other)?,
        )?;
        Ok(accepted)
    })
}

#[cfg(test)]
pub(crate) fn set_member_name(
    store: &Store,
    local_id: u32,
    key: &str,
    expected_revision: u64,
    value: &str,
) -> std::io::Result<u64> {
    set_member_name_guarded(
        store,
        local_id,
        key,
        expected_revision,
        value,
        Arc::new(|| true),
    )
}

pub(crate) fn set_member_name_guarded(
    store: &Store,
    local_id: u32,
    key: &str,
    expected_revision: u64,
    value: &str,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> std::io::Result<u64> {
    let key = key.to_owned();
    let value = value.to_owned();
    crate::notify::bot_profile::mutate(store, move |tx| {
        if !current() {
            return Err(invalid("成员称呼修改权限已失效"));
        }
        let mut record = tx
            .read(MEMORY_RECORD)?
            .map(|document| parse_record(document.value))
            .transpose()?
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "成员已不存在"))?;
        let member = record
            .members
            .iter_mut()
            .find(|member| member.local_id == local_id && member.key == key)
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "成员已不存在"))?;
        if member.names.revision != expected_revision {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "成员称呼已更新，请刷新后重试",
            ));
        }
        member.names.set_preferred(&value, crate::storage::now())?;
        let revision = member.names.revision;
        if !names::trim_aliases(record.members.iter_mut().map(|member| &mut member.names)) {
            return Err(invalid("成员称呼容量已满"));
        }
        record.revision = record.revision.saturating_add(1);
        record.updated_at = crate::storage::now();
        if !current() {
            return Err(invalid("成员称呼修改权限已失效"));
        }
        tx.write(
            MEMORY_RECORD,
            serde_json::to_value(record).map_err(std::io::Error::other)?,
        )?;
        Ok(revision)
    })
}

/// Render only retained addressing information; claims live in curated notes.
fn member_line(member: &Member, now: u64) -> String {
    if member.label.trim().is_empty()
        && member.names.preferred.is_none()
        && member.names.observed.is_none()
    {
        return String::new();
    }
    let observed = member
        .names
        .preferred
        .as_ref()
        .or(member.names.observed.as_ref())
        .map_or(member.at, |name| name.at);
    crate::notify::format::delink(&format!(
        "称呼：{} · {}",
        member.display_name(),
        age(observed, now)
    ))
}

/// How long ago the profile was written, in the words a person would use.
fn age(observed_at: u64, now: u64) -> String {
    if observed_at == 0 {
        return "时间不详".to_string();
    }
    let secs = now.saturating_sub(observed_at);
    match secs {
        0..=3_599 => "刚刚".to_string(),
        3_600..=86_399 => format!("{} 小时前", secs / 3_600),
        86_400..=2_591_999 => format!("{} 天前", secs / 86_400),
        _ => format!("{} 个月前", secs / 2_592_000),
    }
}

fn read_record(store: &Store) -> Option<MemoryRecord> {
    match store.read(MEMORY_RECORD) {
        Ok(Some(document)) => match parse_record(document.value) {
            Ok(record) => Some(record),
            Err(_) => {
                tracing::debug!("LLM 助手：记忆记录格式无效，本次不注入档案");
                None
            }
        },
        Ok(None) => None,
        Err(error) => {
            tracing::debug!("LLM 助手：记忆记录读取失败：{error}");
            None
        }
    }
}

/// 32 random bytes, hex. Never logged and never leaves the sealed record: it is
/// the one input that turns an openid into something a row can be stored under.
fn new_salt() -> std::io::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| std::io::Error::other("无法生成成员档案盐值"))?;
    Ok(hex_of(&bytes))
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    for pair in text.as_bytes().chunks(2) {
        let byte = std::str::from_utf8(pair).ok()?;
        out.push(u8::from_str_radix(byte, 16).ok()?);
    }
    Some(out)
}

// ---------------------------------------------------------------------------
// Internals

/// Recover a poisoned lock instead of propagating the panic: a memory bucket is
/// not a consistency boundary anyone else depends on, and refusing every reply
/// for the rest of the process is the worse failure.
///
/// Shared with the orchestrator so the poison policy is stated once instead of
/// being re-derived wherever the lock is taken.
pub(crate) fn lock(memory: &Mutex<Memory>) -> MutexGuard<'_, Memory> {
    match memory.lock() {
        Ok(guard) => guard,
        Err(poisoned) => {
            tracing::warn!("LLM 助手：记忆锁已中毒，强制恢复");
            poisoned.into_inner()
        }
    }
}

fn invalid(message: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message)
}

fn asked_hash(id: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(id.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Append one message id to a per-scope ring, dropping the oldest past `cap`.
/// An empty id is never stored: a missing id would then match every other
/// missing id.
fn push_id(rings: &mut HashMap<Scope, VecDeque<String>>, scope: Scope, id: &str, cap: usize) {
    if id.is_empty() {
        return;
    }
    let ring = rings.entry(scope).or_default();
    ring.push_back(id.to_owned());
    while ring.len() > cap {
        ring.pop_front();
    }
}

fn has_id(rings: &HashMap<Scope, VecDeque<String>>, scope: Scope, id: &str) -> bool {
    !id.is_empty()
        && rings
            .get(&scope)
            .is_some_and(|ring| ring.iter().any(|held| held == id))
}

#[derive(Clone)]
struct Turn {
    user: String,
    assistant: String,
}

/// The admin's direct-chat history. Group history lives in RoomLog.
#[derive(Default)]
struct Ring {
    turns: VecDeque<Turn>,
    chars: usize,
    last_at: u64,
}

impl Ring {
    fn fresh_with(&self, now: u64, idle_secs: u64) -> bool {
        self.last_at != 0 && now.saturating_sub(self.last_at) <= idle_secs
    }

    fn clear(&mut self) {
        self.turns.clear();
        self.chars = 0;
    }

    fn take_oldest(&mut self) -> Option<Turn> {
        let turn = self.turns.pop_front()?;
        self.chars = self
            .chars
            .saturating_sub(turn.user.chars().count() + turn.assistant.chars().count());
        Some(turn)
    }
}

/// Revision-cached channel reference data.
#[derive(Default)]
struct ChannelIndex {
    /// `None` means "channels.json does not exist right now".
    rev: Option<u64>,
    entries: Vec<ChannelEntry>,
}

struct ChannelEntry {
    name: String,
    aliases: Vec<String>,
}

impl ChannelEntry {
    /// One injected line. Names and aliases only — never a platform id or a
    /// PUUID, which is why the parse below keeps nothing else.
    fn line(&self) -> String {
        if self.aliases.is_empty() {
            self.name.clone()
        } else {
            format!("{}（别名：{}）", self.name, self.aliases.join("/"))
        }
    }
}

#[derive(Deserialize)]
struct ChannelsDoc {
    #[serde(default)]
    channels: Vec<ChannelDoc>,
}

/// Deliberately no `deny_unknown_fields`: `channels.json` carries platforms,
/// PUUIDs and fields a newer panel may add, and none of them are ours to keep.
#[derive(Deserialize)]
struct ChannelDoc {
    #[serde(default)]
    name: String,
    #[serde(default)]
    aliases: Vec<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryRecord {
    schema: u8,
    revision: u64,
    updated_at: u64,
    /// Hex of the salt the member keys are derived from. Generated on the first
    /// profile write and then travels with the record, so the same openid keeps
    /// the same key across restarts, nodes, and sync copies. An old record has
    /// none, and then nothing is looked up until a profile is written.
    salt: String,
    members: Vec<Member>,
    #[serde(default)]
    notes: Vec<curated::Note>,
    names_limited: bool,
    generation: u64,
}

impl Default for MemoryRecord {
    fn default() -> Self {
        Self {
            schema: 4,
            revision: 0,
            updated_at: 0,
            salt: String::new(),
            members: Vec::new(),
            notes: Vec::new(),
            names_limited: false,
            generation: 0,
        }
    }
}

fn parse_record(value: serde_json::Value) -> std::io::Result<MemoryRecord> {
    let record: MemoryRecord =
        serde_json::from_value(value).map_err(|_| invalid("成员记录格式无效"))?;
    curated::validate(&record.notes)?;
    if record.schema != 4
        || record.members.iter().any(|member| !member.names.valid())
        || record
            .members
            .iter()
            .map(|member| member.names.bytes())
            .sum::<usize>()
            > names::MAX_BYTES
    {
        return Err(invalid("成员称呼记录格式无效"));
    }
    Ok(record)
}

/// An explicit empty copy is a deletion, not a missing synchronization payload.
pub(crate) fn empty_copy() -> serde_json::Value {
    serde_json::json!({"schema":4,"revision":0,"updated_at":0,"salt":"","members":[],"notes":[],"names_limited":false,"generation":0})
}

/// Validate a signed logical copy without changing its salt, keys or expiry.
/// The transport owns its body cap and the canonical group-roster comparison.
pub(crate) fn validate_copy(value: &serde_json::Value) -> std::io::Result<()> {
    let record = parse_record(value.clone())?;
    if record.members.len() > MEMBERS_TOTAL
        || (!record.salt.is_empty() && unhex(&record.salt).is_none_or(|salt| salt.len() != 32))
        || (!record.members.is_empty() && record.salt.is_empty())
    {
        return Err(invalid("成员身份或容量无效"));
    }
    let mut groups = BTreeMap::<u32, usize>::new();
    let mut keys = std::collections::HashSet::new();
    for member in &record.members {
        *groups.entry(member.local_id).or_default() += 1;
        if member.local_id == 0
            || !keys.insert((member.local_id, &member.key))
            || member.key.len() != 16
            || !member.key.bytes().all(|ch| ch.is_ascii_hexdigit())
            || member.label.chars().count() > MEMBER_LABEL_CHARS
            || is_rejected(&member.label)
        {
            return Err(invalid("成员身份记录无效"));
        }
    }
    if groups.values().any(|count| *count > MEMBERS_PER_GROUP) {
        return Err(invalid("单群成员记录超过限制"));
    }
    Ok(())
}

/// What may never be remembered. Delinking is the URL test: the repo already
/// owns one definition of "this is a link", and a second one would drift.
fn is_rejected(text: &str) -> bool {
    let lower = text.to_lowercase();
    if lower.contains("sk-") || lower.contains("bearer ") || lower.contains("api_key=") {
        return true;
    }
    if has_long_credential(text) {
        return true;
    }
    crate::notify::format::delink(text) != text
}

/// A 32-character run of hex or of upper-case alphanumerics is a key or a
/// session token far more often than it is prose.
fn has_long_credential(text: &str) -> bool {
    const RUN: usize = 32;
    let mut hex = 0usize;
    let mut numbered = 0usize;
    for ch in text.chars() {
        hex = if ch.is_ascii_hexdigit() { hex + 1 } else { 0 };
        numbered = if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
            numbered + 1
        } else {
            0
        };
        if hex >= RUN || numbered >= RUN {
            return true;
        }
    }
    false
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn group() -> Scope {
        Scope::Group(7)
    }

    fn lease_pair() -> (Arc<Mutex<Memory>>, Lease) {
        let memory = Arc::new(Mutex::new(Memory::new()));
        let lease = Memory::begin(&memory, group()).expect("第一个名额");
        (memory, lease)
    }

    #[test]
    fn a_second_at_in_the_same_group_is_refused_until_the_first_lease_drops() {
        let (memory, lease) = lease_pair();
        assert_eq!(lease.scope(), group());
        assert!(
            Memory::begin(&memory, group()).is_none(),
            "同群已经在回一条，第二条必须沉默而不是排队"
        );
        assert!(
            Memory::begin(&memory, Scope::Group(8)).is_some(),
            "别的群不受影响"
        );
        drop(lease);
        assert!(
            Memory::begin(&memory, group()).is_some(),
            "第一条结束后名额归还"
        );
    }

    #[test]
    fn the_third_job_globally_is_refused() {
        let memory = Arc::new(Mutex::new(Memory::new()));
        let first = Memory::begin(&memory, Scope::Group(1)).expect("全局第一个");
        let second = Memory::begin(&memory, Scope::Group(2)).expect("全局第二个");
        assert!(
            Memory::begin(&memory, Scope::Group(3)).is_none(),
            "全局只放两个，第三个直接沉默"
        );
        assert!(
            Memory::begin(&memory, Scope::Direct).is_none(),
            "私聊也只是第三个"
        );
        drop(first);
        assert!(Memory::begin(&memory, Scope::Group(3)).is_some());
        drop(second);
    }

    #[test]
    fn rotating_private_binding_retires_only_its_lease_and_history() {
        let memory = Arc::new(Mutex::new(Memory::new()));
        let old = Memory::begin(&memory, Scope::Direct).unwrap();
        let group = Memory::begin(&memory, Scope::Group(7)).unwrap();
        {
            let mut held = lock(&memory);
            held.remember_current(&old, "旧私聊", "旧答复", 100, RingBudgets::default());
            held.note_asked(Scope::Direct, "old-private-id");
            held.note_said(Scope::Group(7), "group-message");
            held.rotate_direct();
            assert_eq!(held.running, 1);
            assert!(held.turns_for(&old, 100, RingBudgets::default()).is_empty());
            held.remember_current(&old, "迟回", "不应记住", 100, RingBudgets::default());
            assert!(!held.was_asked(Scope::Direct, "old-private-id"));
            assert!(held.was_said(Scope::Group(7), "group-message"));
        }
        assert!(!old.is_current());
        assert!(group.is_current());
        let new = Memory::begin(&memory, Scope::Direct).unwrap();
        drop(old);
        assert!(Memory::begin(&memory, Scope::Direct).is_none());
        assert_eq!(lock(&memory).running, 2);
        {
            let mut held = lock(&memory);
            held.remember_current(&new, "新私聊", "新答复", 100, RingBudgets::default());
            assert_eq!(
                held.turns_for(&new, 100, RingBudgets::default()),
                vec![("新私聊".into(), "新答复".into())]
            );
        }
        drop(new);
        drop(group);
        assert_eq!(lock(&memory).running, 0);
    }

    #[test]
    fn logical_memory_copy_preserves_identity_and_rejects_invalid_scopes() {
        let value = serde_json::json!({"schema":4,"revision":8,"updated_at":20,"names_limited":false,"generation":0,
            "salt":"ab".repeat(32),"notes":[],"members":[{"local_id":7,"key":"abcdef1234567890","label":"示例成员","at":11,"names":{},"origin":null}]});
        assert!(validate_copy(&value).is_ok());
        for field in ["salt", "members", "names_limited", "generation"] {
            let mut bad = value.clone();
            bad.as_object_mut().unwrap().remove(field);
            assert!(validate_copy(&bad).is_err());
        }
        let mut bad = value.clone();
        bad["members"][0]["local_id"] = serde_json::json!(0);
        assert!(validate_copy(&bad).is_err());
        let mut old = value;
        old["schema"] = serde_json::json!(3);
        assert!(validate_copy(&old).is_err());
    }

    #[test]
    fn short_term_memory_keeps_six_turns_and_forgets_after_thirty_idle_minutes() {
        let mut memory = Memory::new();
        let start = 1_000_000;
        for index in 0..8u64 {
            memory.remember(
                Scope::Direct,
                &format!("问{index}"),
                &format!("答{index}"),
                start + index,
            );
        }
        let turns = memory.turns(Scope::Direct, start + 8);
        assert_eq!(turns.len(), 6, "只保留最近六轮");
        assert_eq!(turns[0].0, "问2", "最旧的两轮被挤掉");
        assert_eq!(turns[5].1, "答7", "最新一轮在最后");

        // 空闲从最后一次写入算起：恰好三十分钟还算新鲜，多一秒就整桶作废。
        assert_eq!(
            memory.turns(Scope::Direct, start + 7 + 1_800).len(),
            6,
            "恰好三十分钟还在窗口内"
        );
        assert!(
            memory.turns(Scope::Direct, start + 7 + 1_801).is_empty(),
            "闲置超过三十分钟，整桶作废"
        );

        memory.remember(Scope::Direct, "新问", "新答", start + 7 + 1_802);
        assert_eq!(
            memory.turns(Scope::Direct, start + 7 + 1_803),
            vec![("新问".to_string(), "新答".to_string())],
            "闲置后重新开始，而不是接上旧话题"
        );
    }

    #[test]
    fn short_term_memory_stays_under_the_character_budget() {
        let mut memory = Memory::new();
        let bulk = "字".repeat(1_500);
        for index in 0..4u64 {
            memory.remember(Scope::Direct, &bulk, &bulk, 5_000 + index);
        }
        let turns = memory.turns(Scope::Direct, 5_100);
        let chars: usize = turns
            .iter()
            .map(|(user, assistant)| user.chars().count() + assistant.chars().count())
            .sum();
        assert!(chars <= SHORT_CHARS, "四千字符是硬预算，实际 {chars}");
        assert_eq!(turns.len(), 1, "三千字符一轮，只剩得下一轮");
    }

    #[test]
    fn a_turn_that_looks_like_a_secret_is_never_stored() {
        let mut memory = Memory::new();
        let at = 7_000;
        memory.remember(Scope::Direct, "这个 key 是 sk-live-abcdef", "收到", at);
        memory.remember(
            Scope::Direct,
            "帮我看看 https://relay.example.com",
            "不看",
            at,
        );
        memory.remember(Scope::Direct, "api_key=abcdef", "收到", at);
        memory.remember(
            Scope::Direct,
            "token 是 0123456789abcdef0123456789abcdef",
            "收到",
            at,
        );
        assert!(
            memory.turns(Scope::Direct, at).is_empty(),
            "疑似密钥或链接的一律不写短期记忆"
        );

        memory.remember(Scope::Direct, "今晚播什么", "播杂谈", at);
        assert_eq!(memory.turns(Scope::Direct, at).len(), 1, "正常对话照写");
    }

    #[test]
    fn retain_ends_keeps_both_ends_and_marks_the_gap() {
        // The helper itself moved up to `llm/mod.rs` once the prompt needed the
        // same arithmetic; the contract test stays here, next to the module
        // that defined the semantics, so the two halves cannot drift apart.
        let short = "一行短文本";
        assert_eq!(
            super::super::retain_ends(short, 40),
            short,
            "不超预算就原样返回"
        );

        let text: String = ('a'..='z').cycle().take(100).collect();
        let cut = super::super::retain_ends(&text, 20);
        let chars: Vec<char> = text.chars().collect();
        assert!(cut.starts_with(&chars[..10].iter().collect::<String>()));
        assert!(cut.contains("\n…\n"), "中间必须有截断标记");
        assert!(cut.ends_with("（部分内容未注入）"), "说明这是部分内容");
        assert!(
            cut.contains(&chars[90..].iter().collect::<String>()),
            "尾部保留"
        );
    }

    #[test]
    fn knowledge_matches_the_longest_alias_and_ignores_one_character_aliases() {
        let store = crate::notify::test_support::TestStore::new("llm-memory-channels");
        store
            .1
            .write(
                "channels.json",
                json!({
                    "channels": [
                        {"name": "主播A", "aliases": ["A", "小A"], "platforms": {"bili": "12345"}},
                        {"name": "主播B", "aliases": ["B"], "platforms": {}},
                        {"name": "落日飞车", "aliases": ["太阳车"], "platforms": {}},
                    ]
                }),
            )
            .expect("写入频道表");

        let mut memory = Memory::new();
        let hits = memory.knowledge(&store.1, "小a今晚播什么");
        assert_eq!(hits, vec!["主播A（别名：A/小A）".to_string()]);
        assert!(!hits[0].contains("12345"), "只取 name 与 aliases");

        assert!(
            memory.knowledge(&store.1, "b 呢").is_empty(),
            "单字符别名不参与匹配"
        );
        assert_eq!(
            memory.knowledge(&store.1, "聊聊落日飞车"),
            vec!["落日飞车（别名：太阳车）".to_string()]
        );

        // 面板改名后 revision 变化，索引跟着换。
        store
            .1
            .write(
                "channels.json",
                json!({"channels": [{"name": "新主播", "aliases": ["新新"], "platforms": {}}]}),
            )
            .expect("改写频道表");
        assert!(
            memory.knowledge(&store.1, "落日飞车").is_empty(),
            "旧频道不能留在索引里"
        );
        assert_eq!(
            memory.knowledge(&store.1, "新新在哪"),
            vec!["新主播（别名：新新）".to_string()]
        );
    }

    // --- member profiles -----------------------------------------------------

    #[test]
    fn a_member_key_is_stable_and_scoped_to_the_group() {
        let salt = new_salt().expect("盐值");
        let first = member_key(&salt, Scope::Group(7), "openid-a").expect("算得出");
        assert_eq!(
            first,
            member_key(&salt, Scope::Group(7), "openid-a").expect("同一个人才同一个键"),
            "盐值和 scope 都不变时，同一个 openid 必须落回同一行"
        );
        assert_ne!(
            first,
            member_key(&salt, Scope::Group(8), "openid-a").expect("算得出"),
            "换了群就是另一行：A 群的档案不能顺着 openid 漂到 B 群"
        );
        assert_ne!(
            first,
            member_key(&salt, Scope::Group(7), "openid-b").expect("算得出")
        );
        assert!(
            member_key("zz", Scope::Group(7), "openid-a").is_none(),
            "坏掉的盐值宁可没有档案，也不能拿空盐值算"
        );
        assert_eq!(first.len(), 16);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn only_direct_chat_keeps_a_ring_and_its_configured_idle_budget() {
        let mut memory = Memory::new();
        let budgets = RingBudgets {
            turns: 2,
            chars: 512,
            idle_secs: 60,
        };
        for i in 0..3 {
            memory.remember_with(Scope::Direct, &format!("问{i}"), "答", 100 + i, budgets);
            memory.remember_with(Scope::Group(7), "群里的问", "群里的答", 100 + i, budgets);
        }
        assert_eq!(memory.turns_with(Scope::Direct, 162, budgets).len(), 2);
        assert!(memory.turns_with(Scope::Direct, 163, budgets).is_empty());
        assert!(memory.turns(Scope::Group(7), 103).is_empty());
    }
    #[test]
    fn asked_control_is_hashed_scoped_and_expires_at_original_time() {
        let mut source = Memory::new();
        source.note_asked_at(Scope::Group(1), "canary-raw-input-id", 1000);
        let copy = source.control_asked(Scope::Group(1), 1100);
        assert_eq!(copy.len(), 1);
        assert!(!serde_json::to_string(&copy)
            .unwrap()
            .contains("canary-raw-input-id"));
        let mut target = Memory::new();
        target.restore_asked(Scope::Group(1), &copy, 1200);
        target.restore_asked(Scope::Group(1), &copy, 1300);
        target.note_asked_at(Scope::Group(1), "canary-raw-input-id", 1400);
        assert_eq!(target.control_asked(Scope::Group(1), 1400)[0].at, 1000);
        assert!(target.was_asked_at(Scope::Group(1), "canary-raw-input-id", 4599));
        assert!(!target.was_asked_at(Scope::Group(2), "canary-raw-input-id", 4599));
        assert!(!target.was_asked_at(Scope::Direct, "canary-raw-input-id", 4599));
        assert!(!target.was_asked_at(Scope::Group(1), "canary-raw-input-id", 4600));
        target.restore_asked(Scope::Group(1), &copy, 4600);
        assert!(target.control_asked(Scope::Group(1), 4600).is_empty());
    }
}
