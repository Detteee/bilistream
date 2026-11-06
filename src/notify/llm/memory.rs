//! One lock and one sealed record: the assistant's memory.
//!
//! Two pieces of state live here because the same two callers (`llm::run` and
//! the worker) read and write both:
//!
//! * one `Arc<Mutex<Memory>>` — the per-scope short-term rings, the reply
//!   leases and direct-chat history. The lock is never held across an
//!   `await`: a caller takes it, calls one synchronous method, and lets go.
//! * one sealed store record, [`MEMORY_RECORD`] — the distilled episodes. It is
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
pub(crate) mod cleanup;
pub(crate) mod learning;
pub(crate) mod names;
mod panel;
pub(crate) use names::{MemberNames, ObservedName};
pub(crate) use panel::{
    delete_episode_checked, delete_member_checked, panel_snapshot, MemberSelection,
};

/// The record the distilled episodes live in. Deliberately absent from
/// [`crate::storage::NAMES`], which is what keeps it out of the exportable
/// backups and out of the plaintext whitelist.
pub(crate) const MEMORY_RECORD: &str = "notify-llm-memory";
pub(crate) const CONSOLIDATION_COOLDOWN_SECS: u64 = 600;

/// A captured RoomLog window. Identities are RAM-only and never enter Debug or JSON.
pub(crate) struct ConsolidationWindow {
    pub(crate) now: u64,
    pub(crate) log: Vec<super::room::LogLine>,
    pub(crate) speakers: BTreeMap<String, String>,
    pub(crate) captured: u64,
    pub(crate) received: u64,
    pub(crate) cursor: String,
}

impl std::fmt::Debug for ConsolidationWindow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsolidationWindow")
            .field("lines", &self.log.len())
            .field("speakers", &self.speakers.len())
            .finish()
    }
}

#[derive(Clone)]
pub(crate) struct ConsolidationOptions {
    pub(crate) episodes: bool,
    pub(crate) members: bool,
    #[cfg(test)]
    pub(crate) policy: crate::notify::config::LlmMemory,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ConsolidationCounts {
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
const RECALL_LIMIT: usize = 4;
const QUERY_TERMS: usize = 64;
const KNOWLEDGE_LIMIT: usize = 2;
const KNOWLEDGE_CHARS: usize = 240;

/// Episode caps, applied on every write so the sealed record stays small
/// enough to load per turn.
#[cfg(test)]
const EPISODES_PER_GROUP: usize = 40;
#[cfg(test)]
const EPISODES_TOTAL: usize = 200;

/// What an episode the model did not rank carries. Three is "worth keeping
/// until the room says otherwise": it decays like a normal fact, and an
/// episode the model marked 1 or 2 has to be compensated by a keyword hit to
/// beat a fresh ordinary one.
pub(crate) const IMPORTANCE_DEFAULT: u8 = 3;
pub(crate) const IMPORTANCE_MAX: u8 = 5;

/// Distillation may ask for one of these lifetimes, in days. `0` means the
/// fact is meant to outlive the month (`他住在杭州`); the rest are the only
/// values accepted so a hallucinated `days: 36500` cannot pin a row forever.
#[cfg(test)]
const EPISODE_DAYS: [u32; 5] = [0, 1, 7, 30, 90];

/// Member-profile caps. One row per speaker is unbounded by nature — a busy
/// group has hundreds of people — so the newest are kept and the rest age out.
const MEMBERS_PER_GROUP: usize = 200;
const MEMBERS_TOTAL: usize = 1000;

/// What a member profile may carry into the prompt. The whole point is a short
/// line about *this* speaker, not a dossier.
pub(super) const MEMBER_FACTS_CHARS: usize = 360;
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

/// One distilled memory, one line per member of `fresh` at distillation time.
///
/// `text` is already desensitised by the caller and the write path re-checks
/// it: the record must never carry a link, a key, or an openid.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Episode {
    pub local_id: u32,
    pub text: String,
    pub at: u64,
    /// How much the fact is worth, 1..=5. Rows written before this field
    /// existed read as [`IMPORTANCE_DEFAULT`], which is exactly the old
    /// behaviour: nothing ranked, everything kept.
    pub importance: u8,
    /// Unix seconds after which the fact is no longer worth recalling. `0`
    /// means "no expiry": the model may ask for that only for durable facts
    /// (where someone lives) rather than for what is on stream tonight.
    #[serde(default)]
    pub expires_at: u64,
}

impl Default for Episode {
    fn default() -> Self {
        Self {
            local_id: 0,
            text: String::new(),
            at: 0,
            importance: IMPORTANCE_DEFAULT,
            expires_at: 0,
        }
    }
}

/// One episode as the distillation model wrote it, before the write path turns
/// the lifetime into an absolute [`Episode::expires_at`].
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DistilledEpisode {
    pub text: String,
    pub importance: u8,
    pub days: u32,
}

#[cfg(test)]
impl DistilledEpisode {
    /// The lifetime the model asked for, clamped to the accepted ladder. A
    /// value it did not send is treated as "ordinary".
    pub(crate) fn lifetime(&self, now: u64) -> (u8, u64) {
        let days = if EPISODE_DAYS.contains(&self.days) {
            self.days
        } else {
            0
        };
        let expires_at = if days == 0 {
            0
        } else {
            now.saturating_add(u64::from(days) * 86_400)
        };
        (self.importance.clamp(1, IMPORTANCE_MAX), expires_at)
    }
}

/// One person's distilled profile, keyed by a salted hash of their openid.
///
/// `key` is the only identifier that leaves this module: the panel lists rows by
/// it and deletes by it, and no openid ever reaches the record, a log line, or
/// the WebUI. `scope` is implied by `local_id` (member profiles are per group).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Member {
    pub local_id: u32,
    pub key: String,
    /// What the group calls them, when distillation could tell. Optional on
    /// purpose: most speakers never get named in a way worth remembering.
    pub label: String,
    pub facts: String,
    pub at: u64,
    pub names: MemberNames,
    #[serde(default)]
    pub origin: Option<super::learning::Origin>,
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
    pub(crate) related: super::learner::related::Index,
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
            direct_epoch: if matches!(scope, Scope::Bilibili(_)) { held.bili_epoch } else { held.direct_epoch },
        })
    }

    pub(crate) fn begin_background(memory: &Arc<Mutex<Self>>) -> Option<BackgroundLease> {
        let mut held = lock(memory);
        if held.running >= GLOBAL_LIMIT { return None; }
        held.running += 1;
        Some(BackgroundLease(Arc::clone(memory)))
    }

    /// QQ and Bili obtain the same two consolidation slots from their shared
    /// runtime Memory. Isolated installations/tests own separate coordinators.
    pub(crate) fn begin_consolidation(memory: &Arc<Mutex<Self>>) -> Option<tokio::sync::OwnedSemaphorePermit> {
        let semaphore = lock(memory).consolidation.get_or_insert_with(||Arc::new(tokio::sync::Semaphore::new(2))).clone();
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
        self.short.retain(|scope, _| !matches!(scope, Scope::Bilibili(_)));
        self.asked.retain(|scope, _| !matches!(scope, Scope::Bilibili(_)));
        self.said.retain(|scope, _| !matches!(scope, Scope::Bilibili(_)));
        let retired: u32 = self.inflight.iter().filter(|(scope,_)|matches!(scope,Scope::Bilibili(_))).map(|(_,count)|*count).sum();
        self.inflight.retain(|scope, _| !matches!(scope, Scope::Bilibili(_)));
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
        self.asked.get(&scope).is_some_and(|rows| rows.iter().any(|row| row.hash == hash
            && row.at <= now && now.saturating_sub(row.at) < crate::notify::bot_control::HOUR))
    }

    pub(crate) fn control_asked(&self, scope: Scope, now: u64) -> Vec<crate::notify::bot_control::Asked> {
        self.asked.get(&scope).map_or_else(Vec::new, |rows| rows.iter()
            .filter(|row| row.at <= now && now.saturating_sub(row.at) < crate::notify::bot_control::HOUR).cloned().collect())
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

    /// Keyword recall over the distilled episodes **of one conversation**.
    ///
    /// The scope filter is not an optimisation, it is the boundary: an episode
    /// distilled in group A carries what group A's regulars said, and
    /// injecting it into group B's reply would answer one group with another
    /// group's history. `Direct` keeps no episodes at all (distillation
    /// returns early for it), so it recalls nothing rather than the union of
    /// every group.
    ///
    /// `question` is what the bot was asked, `context` is the tail of the room
    /// transcript. They are scored separately and the better one wins: 「还记得
    /// 上次说的吗」 carries no keyword on its own, and giving the two strings one
    /// shared term budget would let a long question starve the context it
    /// depends on.
    ///
    /// Scoring is `keywords × importance × freshness`, the same shape the
    /// LivingMemory plugin behind group_chat_plus uses
    /// (`综合得分 = 相关性 × 重要性 × 时间新鲜度`): keyword hits still say
    /// *which* memories are about this message, importance says how much the
    /// group cared, and freshness keeps last month's small talk from outranking
    /// yesterday's. Importance 3 — what every row written before this field
    /// existed reads as — is neutral (×1.0), so old records rank exactly as
    /// they used to and only the decay changes.
    ///
    /// Only the label+summary line is returned: injecting whole bodies would
    /// blow the tail budget and hand the model text nobody vetted.
    #[cfg(test)]
    pub(crate) fn recall(
        episodes: &[Episode],
        scope: Scope,
        question: &str,
        context: &str,
        now: u64,
    ) -> Vec<String> {
        Self::recall_with(
            episodes,
            scope,
            question,
            context,
            now,
            &crate::notify::config::LlmMemory::default(),
        )
    }

    pub(crate) fn recall_with(
        episodes: &[Episode],
        scope: Scope,
        question: &str,
        context: &str,
        now: u64,
        policy: &crate::notify::config::LlmMemory,
    ) -> Vec<String> {
        let Scope::Group(local_id) = scope else { return Vec::new(); };
        recall_rows(
            episodes.iter().filter(|row| row.local_id == local_id).map(EpisodeView::from),
            question, context, now, policy,
        )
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


/// Storage-neutral values consumed by the shared scorer after audience selection.
struct EpisodeView<'a> {
    text: &'a str,
    at: u64,
    importance: u8,
    expires_at: u64,
}

impl<'a> From<&'a Episode> for EpisodeView<'a> {
    fn from(row: &'a Episode) -> Self {
        Self { text: &row.text, at: row.at, importance: row.importance, expires_at: row.expires_at }
    }
}

fn recall_rows<'a>(
    episodes: impl Iterator<Item = EpisodeView<'a>>,
    question: &str, context: &str, now: u64,
    policy: &crate::notify::config::LlmMemory,
) -> Vec<String> {
    let question_terms = query_terms(question);
    let context_terms = query_terms(context);
    if question_terms.is_empty() && context_terms.is_empty() { return Vec::new(); }
        let mut best: HashMap<String, f32> = HashMap::new();
        for episode in episodes {
            // Someone else's group: never even scored, so a shared
            // keyword cannot pull it in.
            if episode.expires_at != 0 && now >= episode.expires_at {
                continue;
            }
            let (label, summary, body) = episode_parts(episode.text);
            let label = label.to_lowercase();
            let summary = summary.to_lowercase();
            let body = body.to_lowercase();
            let keywords = hits(&question_terms, &label, &summary, &body).max(hits(
                &context_terms,
                &label,
                &summary,
                &body,
            ));
            if keywords == 0 {
                continue;
            }
            let line = episode_line(episode.text);
            if line.is_empty() {
                continue;
            }
            let score = score_fields(keywords, episode.importance, episode.at, now, policy.fresh_half_days);
            let slot = best.entry(line).or_insert(0.0);
            if score > *slot {
                *slot = score;
            }
        }
        let mut ranked: Vec<(f32, String)> = best
            .into_iter()
            .map(|(line, score)| (score, line))
            .collect();
        // Ties break on the text so two runs over the same record inject the
        // same block in the same order (the tail must stay byte-stable).
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        ranked.truncate(RECALL_LIMIT);
        ranked.into_iter().map(|(_, line)| line).collect()

}

#[cfg(test)]
async fn distill(
    http: &reqwest::Client,
    routes: &[super::Route],
    window: &ConsolidationWindow,
    options: &ConsolidationOptions,
    previous: impl Fn(&str) -> Option<String>,
) -> Result<(Vec<DistilledEpisode>, Vec<(String, super::prompt::MemberFacts)>), &'static str> {
    let log = super::prompt::consolidation_log(&window.log);
    let mut selected = BTreeMap::new();
    for line in log.iter().rev() {
        let tag = line.speaker.label();
        if let Some(identity) = window.speakers.get(&tag) {
            selected.entry(tag).or_insert_with(|| identity.clone());
            if selected.len() == 4 { break; }
        }
    }
    let prior: Vec<(String, String)> = selected.iter()
        .map(|(tag, identity)| (tag.clone(), previous(identity).unwrap_or_default())).collect();
    let messages = super::prompt::consolidate(log, if options.members { &prior } else { &[] });
    let mut routes = routes.to_vec();
    for route in &mut routes {
        route.model.max_tokens = route.model.max_tokens.clamp(768, 2048);
    }
    let raw = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        super::complete::chat(http, &routes, &messages, None),
    )
    .await
    .map_err(|_| "timeout")?
    .map_err(|_| "relay")?;
    let parsed = super::prompt::parse_consolidation(&raw, options.policy.importance_default)
        .ok_or("invalid")?;
    let fresh = if options.episodes {
        parsed.episodes
    } else {
        Vec::new()
    };
    let members: Vec<_> = if options.members {
        parsed
            .members
            .into_iter()
            .filter_map(|(tag, profile)| selected.get(&tag).map(|openid| (openid.clone(), profile)))
            .collect()
    } else {
        Vec::new()
    };
    Ok((fresh, members))
}

#[cfg(test)]
fn write_consolidation(
    store: &Store,
    local_id: u32,
    fresh: Vec<DistilledEpisode>,
    members: Vec<(String, super::prompt::MemberFacts)>,
    now: u64,
    policy: &crate::notify::config::LlmMemory,
    permit: Option<crate::notify::authority::Permit>,
) -> std::io::Result<ConsolidationCounts> {
    let fresh: Vec<_> = fresh
        .into_iter()
        .filter(|episode| !episode.text.trim().is_empty() && !is_rejected(&episode.text))
        .collect();
    let members: Vec<_> = members
        .into_iter()
        .filter(|(openid, member)| {
            !openid.is_empty() && !member.facts.trim().is_empty() && !is_rejected(&member.facts)
        })
        .collect();
    if fresh.is_empty() && members.is_empty() {
        return Ok(ConsolidationCounts::default());
    }
    let policy = policy.clone();
    crate::notify::bot_profile::mutate(store, move |tx| {
        if permit.as_ref().is_some_and(|permit| !permit.is_current()) {
            return Err(invalid("记忆整理权限已失效"));
        }
        let mut record: MemoryRecord = match tx.read(MEMORY_RECORD)? {
            Some(document) => parse_record(document.value)?,
            None => MemoryRecord::default(),
        };
        let keys: std::collections::HashSet<_> = fresh
            .iter()
            .map(|episode| episode_key(&episode.text))
            .collect();
        merge_episodes(&mut record.episodes, local_id, fresh, now, &policy);
        let mut member_keys = std::collections::HashSet::new();
        if !members.is_empty() && record.salt.is_empty() {
            record.salt = new_salt()?;
        }
        for (openid, member) in members {
            let Some(key) = member_key(&record.salt, Scope::Group(local_id), &openid) else {
                continue;
            };
            let previous = record
                .members
                .iter()
                .find(|held| held.local_id == local_id && held.key == key);
            let label = if member.label.trim().is_empty() {
                previous.map(|held| held.label.clone()).unwrap_or_default()
            } else {
                crate::notify::format::delink(&clip(member.label.trim(), MEMBER_LABEL_CHARS))
            };
            let names = previous.map(|held| held.names.clone()).unwrap_or_default();
            record
                .members
                .retain(|held| !(held.local_id == local_id && held.key == key));
            member_keys.insert(key.clone());
            record.members.push(Member {
                local_id,
                key,
                label,
                facts: clip(member.facts.trim(), MEMBER_FACTS_CHARS),
                at: now,
                names,
                origin: None,
            });
        }
        cap_members(&mut record.members);
        let counts = ConsolidationCounts {
            episodes: record
                .episodes
                .iter()
                .filter(|episode| {
                    episode.local_id == local_id && keys.contains(&episode_key(&episode.text))
                })
                .count(),
            members: record
                .members
                .iter()
                .filter(|member| member.local_id == local_id && member_keys.contains(&member.key))
                .count(),
        };
        record.revision = record.revision.saturating_add(1);
        record.updated_at = now;
        tx.write(
            MEMORY_RECORD,
            serde_json::to_value(&record).map_err(|_| invalid("记忆记录格式无效"))?,
        )?;
        Ok(counts)
    })
}

/// Fold newly consolidated episodes into one group's rows.
///
/// Episodes accumulate now: a distillation appends and refreshes, it does not
/// wipe the group's history the way it used to. The same sentence distilled
/// twice is one row (the newer write wins on time, the higher mark wins on
/// importance), so a group that keeps talking about the same thing cannot
/// fill its budget with duplicates. Caps run after the merge.
#[cfg(test)]
pub(crate) fn merge_episodes(
    existing: &mut Vec<Episode>,
    local_id: u32,
    fresh: Vec<DistilledEpisode>,
    at: u64,
    policy: &crate::notify::config::LlmMemory,
) {
    for fresh in fresh {
        let (importance, expires_at) = fresh.lifetime(at);
        let text = fresh.text.trim();
        if text.is_empty() {
            continue;
        }
        if is_rejected(text) {
            tracing::debug!("LLM 助手：情景蒸馏结果疑似含密钥或链接，已丢弃");
            continue;
        }
        absorb(
            existing,
            Episode {
                local_id,
                text: text.to_owned(),
                at,
                importance,
                expires_at,
            },
        );
    }
    cap_episodes(existing, at, policy);
}

/// What "the same episode" means: case, spacing and line breaks folded away so
/// a re-distilled sentence refreshes its row instead of stacking beside it.
fn episode_key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Whether a dated fact has outlived what it was worth.
#[cfg(test)]
fn expired(episode: &Episode, now: u64) -> bool {
    episode.expires_at != 0 && now >= episode.expires_at
}

/// The share of a fact's pull that is left `now`: half after
/// the configured half-life, never exactly zero.
fn freshness(now: u64, at: u64, half_days: u64) -> f32 {
    let age_days = now.saturating_sub(at) as f32 / 86_400.0;
    0.5f32.powf(age_days / half_days.clamp(1, 365) as f32)
}

/// Weighted keyword hits: a match in the label says most, a match in the body
/// least. A term counts once, at the strongest field it appears in, so a
/// sentence that repeats the same word cannot inflate itself.
fn hits(terms: &[String], label: &str, summary: &str, body: &str) -> u32 {
    let mut total = 0u32;
    for term in terms {
        if label.contains(term.as_str()) {
            total += 4;
        } else if summary.contains(term.as_str()) {
            total += 2;
        } else if body.contains(term.as_str()) {
            total += 1;
        }
    }
    total
}

/// Recall score: keywords pick the candidates, importance and freshness settle
/// the order. Importance 3 is neutral, so a row from before this field existed
/// ranks exactly as it did.
fn score_fields(keywords: u32, importance: u8, at: u64, now: u64, half_days: u64) -> f32 {
    let importance = f32::from(importance.clamp(1, IMPORTANCE_MAX)) / f32::from(IMPORTANCE_DEFAULT);
    keywords as f32 * importance * freshness(now, at, half_days)
}

/// What capping is allowed to forget first: the lowest-value row, where value
/// is importance discounted by age. A high-importance fact survives a fresh
/// trivial one; two equal marks fall back to age.
#[cfg(test)]
fn retention(episode: &Episode, now: u64, half_days: u64) -> f32 {
    f32::from(episode.importance.clamp(1, IMPORTANCE_MAX)) * freshness(now, episode.at, half_days)
}

/// Read the sealed record. A corrupt record is an error rather than an empty
/// list: silently forgetting every episode would look like the feature working.
pub(crate) fn load_episodes(store: &Store) -> std::io::Result<Vec<Episode>> {
    let Some(document) = store.read(MEMORY_RECORD)? else {
        return Ok(Vec::new());
    };
    let record = parse_record(document.value)?;
    Ok(record.episodes)
}

/// Merge `episodes` into the record and return the store revision it landed at.
///
/// Merging (rather than replacing) is what lets the caller persist the list it
/// recalled while a concurrent distillation writes a different group: the two
/// writes cannot erase each other because they touch different `local_id`s.
#[cfg(test)]
pub(crate) fn save_episodes(store: &Store, episodes: &[Episode]) -> std::io::Result<u64> {
    let incoming = episodes.to_vec();
    let now = crate::storage::now();
    store.transaction(move |tx| {
        let mut record: MemoryRecord = match tx.read(MEMORY_RECORD)? {
            Some(document) => parse_record(document.value)?,
            None => MemoryRecord::default(),
        };
        merge_into(&mut record.episodes, &incoming, now);
        record.revision = record.revision.saturating_add(1);
        record.updated_at = crate::storage::now();
        let value = serde_json::to_value(&record).map_err(|_| invalid("记忆记录格式无效"))?;
        tx.write(MEMORY_RECORD, value)
    })
}

/// Drop every episode of one group — the panel's per-group delete button.
///
/// The caller is the panel's delete action, which lands after this module; the
/// function is here rather than there because the merge rules it has to undo
/// (`read-modify-write` under one transaction) live here.
#[cfg(test)]
pub(crate) fn delete_episodes(store: &Store, local_id: u32) -> std::io::Result<u64> {
    let (receipt, removed) = selected_learning(store, |entry| {
        matches!(entry.value.audience.domain(), Some(super::learning::Domain::QqGroup { local_id: id, .. }) if *id == local_id)
            && entry.value.kind == super::learning::Kind::Episode
    })?;
    let revision = crate::notify::bot_profile::mutate_with_knowledge_receipt(
        store,
        &receipt,
        || Ok(()),
        move |tx| {
            let mut record = tx
                .read(MEMORY_RECORD)?
                .map(|document| parse_record(document.value))
                .transpose()?
                .unwrap_or_default();
            let before = record.episodes.len();
            record
                .episodes
                .retain(|episode| episode.local_id != local_id);
            if record.episodes.len() == before && removed.is_empty() {
                return Ok(0);
            }
            record.generation = record
                .generation
                .checked_add(1)
                .ok_or_else(|| invalid("记忆版本已用尽"))?;
            cleanup::queue_entries(&mut record, &removed)?;
            record.revision = record.revision.saturating_add(1);
            record.updated_at = crate::storage::now();
            let value = serde_json::to_value(&record).map_err(|_| invalid("记忆记录格式无效"))?;
            tx.write(MEMORY_RECORD, value)
        },
    )?;
    cleanup::reconcile(store, &crate::notify::local_node_id(), Arc::new(|| true))?;
    Ok(revision)
}

/// Drop every episode of every group — the panel's "clear all" button.
///
/// Same transaction rule as [`delete_episodes`]: one read-modify-write, so a
/// distillation writing a group at the same moment cannot resurrect the rows
/// this call just cleared.
#[cfg(test)]
pub(crate) fn clear_episodes(store: &Store) -> std::io::Result<u64> {
    let (receipt, removed) = selected_learning(store, |entry| {
        matches!(
            entry.value.audience.domain(),
            Some(super::learning::Domain::QqGroup { .. })
        ) && entry.value.kind == super::learning::Kind::Episode
    })?;
    let revision = crate::notify::bot_profile::mutate_with_knowledge_receipt(
        store,
        &receipt,
        || Ok(()),
        move |tx| {
            let mut record = tx
                .read(MEMORY_RECORD)?
                .map(|document| parse_record(document.value))
                .transpose()?
                .unwrap_or_default();
            if record.episodes.is_empty() && removed.is_empty() {
                return Ok(0);
            }
            record.episodes.clear();
            record.generation = record
                .generation
                .checked_add(1)
                .ok_or_else(|| invalid("记忆版本已用尽"))?;
            cleanup::queue_entries(&mut record, &removed)?;
            record.revision = record.revision.saturating_add(1);
            record.updated_at = crate::storage::now();
            let value = serde_json::to_value(&record).map_err(|_| invalid("记忆记录格式无效"))?;
            tx.write(MEMORY_RECORD, value)
        },
    )?;
    cleanup::reconcile(store, &crate::notify::local_node_id(), Arc::new(|| true))?;
    Ok(revision)
}

pub(crate) fn episode_id(episode: &Episode) -> String {
    hex_of(
        ring::digest::digest(&ring::digest::SHA256, episode_key(&episode.text).as_bytes()).as_ref(),
    )[..16]
        .to_owned()
}

#[cfg(test)]
pub(crate) fn delete_episode(store: &Store, local_id: u32, id: &str) -> std::io::Result<u64> {
    let (receipt, removed) = selected_learning(store, |entry| {
        matches!(entry.value.audience.domain(), Some(super::learning::Domain::QqGroup { local_id: held, .. }) if *held == local_id)
            && entry.id == id
            && entry.value.kind == super::learning::Kind::Episode
    })?;
    let id = id.to_string();
    let revision = crate::notify::bot_profile::mutate_with_knowledge_receipt(
        store,
        &receipt,
        || Ok(()),
        move |tx| {
            let mut record = tx
                .read(MEMORY_RECORD)?
                .map(|document| parse_record(document.value))
                .transpose()?
                .unwrap_or_default();
            let before = record.episodes.len();
            record
                .episodes
                .retain(|episode| !(episode.local_id == local_id && episode_id(episode) == id));
            if before == record.episodes.len() && removed.is_empty() {
                return Ok(0);
            }
            record.generation = record
                .generation
                .checked_add(1)
                .ok_or_else(|| invalid("记忆版本已用尽"))?;
            cleanup::queue_entries(&mut record, &removed)?;
            record.revision = record.revision.saturating_add(1);
            record.updated_at = crate::storage::now();
            tx.write(
                MEMORY_RECORD,
                serde_json::to_value(record).map_err(|_| invalid("记忆记录格式无效"))?,
            )
        },
    )?;
    cleanup::reconcile(store, &crate::notify::local_node_id(), Arc::new(|| true))?;
    Ok(revision)
}

#[cfg(test)]
fn selected_learning(
    store: &Store,
    matching: impl Fn(&super::learning::Entry) -> bool,
) -> std::io::Result<(String, Vec<super::learning::Entry>)> {
    let _publication = super::knowledge::replication::publication(store)?;
    let receipt = super::knowledge::replication::receipt(store)?;
    let entries = super::learning::memory_entries(store).map_err(std::io::Error::other)?;
    Ok((
        receipt,
        entries
            .into_iter()
            .filter(|entry| {
                entry.value.status != super::learning::Status::Retracted && matching(entry)
            })
            .collect(),
    ))
}

/// The unified list's explicit clear action; salt and unrelated groups survive.
#[cfg(test)]
pub(crate) fn clear_long_memory(store: &Store, local_id: Option<u32>) -> std::io::Result<u64> {
    clear_long_memory_checked(store, local_id, None, Arc::new(|| true))
}

#[cfg(test)]
pub(crate) fn clear_long_memory_checked(
    store: &Store,
    local_id: Option<u32>,
    expected_revision: Option<u64>,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> std::io::Result<u64> {
    clear_long_memory_with_knowledge_receipt(store, local_id, expected_revision, None, current)
}

pub(crate) fn clear_long_memory_with_knowledge_receipt(
    store: &Store,
    local_id: Option<u32>,
    expected_revision: Option<u64>,
    expected_knowledge_receipt: Option<&str>,
    current: Arc<dyn Fn() -> bool + Send + Sync>,
) -> std::io::Result<u64> {
    let (receipt, learned) = {
        let _publication = super::knowledge::replication::publication(store)?;
        let receipt = super::knowledge::replication::receipt(store)?;
        if expected_knowledge_receipt.is_some_and(|expected| expected != receipt) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "学习知识已更新，请重新读取",
            ));
        }
        let learned = super::learning::memory_entries(store).map_err(std::io::Error::other)?;
        (receipt, learned)
    };
    let checking = Arc::clone(&current);
    let revision = crate::notify::bot_profile::mutate_with_knowledge_receipt(
        store,
        &receipt,
        || Ok(()),
        move |tx| {
            if !checking()
                || expected_revision.is_some_and(|expected| {
                    tx.revision(MEMORY_RECORD).ok().flatten().unwrap_or(0) != expected
                })
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "记忆或关联已更新，请重新读取",
                ));
            }
            let mut record = tx
                .read(MEMORY_RECORD)?
                .map(|document| parse_record(document.value))
                .transpose()?
                .unwrap_or_default();
            let before = record.episodes.len() + record.members.len();
            let mut domains = cleanup::domains(tx, &learned, local_id)?;
            for head in &record.clear_heads {
                if matches!(&head.domain, super::learning::Domain::QqGroup { local_id: id, .. } if local_id.is_none_or(|selected| *id == selected))
                    && !domains.contains(&head.domain)
                {
                    domains.push(head.domain.clone());
                }
            }
            record
                .episodes
                .retain(|episode| local_id.is_some_and(|id| episode.local_id != id));
            record
                .members
                .retain(|member| local_id.is_some_and(|id| member.local_id != id));
            let changed = before != record.episodes.len() + record.members.len()
            || learned.iter().any(|entry| matches!(entry.value.audience.domain(), Some(super::learning::Domain::QqGroup { local_id: id, .. }) if local_id.is_none_or(|selected| *id == selected)));
            record.generation = record
                .generation
                .checked_add(1)
                .ok_or_else(|| invalid("记忆版本已用尽"))?;
            for domain in domains {
                cleanup::queue(
                    &mut record.cleanup,
                    &mut record.clear_heads,
                    domain,
                    record.generation,
                    super::learning::DeleteSelection::Domain,
                )?;
            }
            record.revision = record.revision.saturating_add(1);
            record.updated_at = crate::storage::now();
            let revision = tx.write(
                MEMORY_RECORD,
                serde_json::to_value(record).map_err(|_| invalid("记忆记录格式无效"))?,
            )?;
            if !checking() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "记忆关联已变化",
                ));
            }
            Ok(if changed { revision } else { 0 })
        },
    )?;
    cleanup::reconcile(store, &crate::notify::local_node_id(), current)?;
    Ok(revision)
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
/// row, and a stale profile would speak with last month's facts.
pub(crate) fn profile(store: &Store, scope: Scope, openid: &str) -> Option<String> {
    if let Scope::Bilibili(room) = scope { return bilibili::profile(store, room, openid); }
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

/// Fold one distillation result into the speaker's profile and return the store
/// revision it landed at (`0` when nothing was written).
///
/// Facts replace rather than append: a profile is what the model should believe
/// *now*, and appending would turn one chatty regular into the whole tail.
#[cfg(test)]
pub(crate) fn save_member(
    store: &Store,
    local_id: u32,
    openid: &str,
    label: &str,
    facts: &str,
    now: u64,
) -> std::io::Result<u64> {
    let facts = clip(facts.trim(), MEMBER_FACTS_CHARS);
    if facts.is_empty() || is_rejected(&facts) {
        if !facts.is_empty() {
            tracing::debug!("LLM 助手：成员档案疑似含密钥或链接，已丢弃");
        }
        return Ok(0);
    }
    let label = clip(label.trim(), MEMBER_LABEL_CHARS);
    let label = crate::notify::format::delink(&label);
    let openid = openid.to_owned();
    let scope = Scope::Group(local_id);
    store.transaction(move |tx| {
        let mut record: MemoryRecord = match tx.read(MEMORY_RECORD)? {
            Some(document) => parse_record(document.value)?,
            None => MemoryRecord::default(),
        };
        if record.salt.is_empty() {
            record.salt = new_salt()?;
        }
        let Some(key) = member_key(&record.salt, scope, &openid) else {
            return Ok(0);
        };
        let names = record
            .members
            .iter()
            .find(|member| member.local_id == local_id && member.key == key)
            .map(|member| member.names.clone())
            .unwrap_or_default();
        record
            .members
            .retain(|member| !(member.local_id == local_id && member.key == key));
        record.members.push(Member {
            local_id,
            key,
            label,
            facts,
            at: now,
            names,
            origin: None,
        });
        cap_members(&mut record.members);
        record.revision = record.revision.saturating_add(1);
        record.updated_at = crate::storage::now();
        let value = serde_json::to_value(&record).map_err(|_| invalid("记忆记录格式无效"))?;
        tx.write(MEMORY_RECORD, value)
    })
}

/// Read every profile, for the panel. Ordered newest first so the UI does not
/// have to sort what it just received.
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

/// Drop one profile — the panel's per-row delete button.
#[cfg(test)]
pub(crate) fn delete_member(store: &Store, local_id: u32, key: &str) -> std::io::Result<u64> {
    let (receipt, removed) = selected_learning(
        store,
        |entry| matches!(&entry.value.audience, super::learning::Audience::Member { domain: super::learning::Domain::QqGroup { local_id: held, .. }, key: held_key, .. } if *held == local_id && held_key == key),
    )?;
    let key = key.to_owned();
    let revision = crate::notify::bot_profile::mutate_with_knowledge_receipt(
        store,
        &receipt,
        || Ok(()),
        move |tx| {
            let mut record = tx
                .read(MEMORY_RECORD)?
                .map(|document| parse_record(document.value))
                .transpose()?
                .unwrap_or_default();
            let before = record.members.len();
            record
                .members
                .retain(|member| !(member.local_id == local_id && member.key == key));
            if record.members.len() == before && removed.is_empty() {
                return Ok(0);
            }
            record.generation = record
                .generation
                .checked_add(1)
                .ok_or_else(|| invalid("记忆版本已用尽"))?;
            cleanup::queue_entries(&mut record, &removed)?;
            record.revision = record.revision.saturating_add(1);
            record.updated_at = crate::storage::now();
            let value = serde_json::to_value(&record).map_err(|_| invalid("记忆记录格式无效"))?;
            tx.write(MEMORY_RECORD, value)
        },
    )?;
    cleanup::reconcile(store, &crate::notify::local_node_id(), Arc::new(|| true))?;
    Ok(revision)
}

/// The one injected line: `阿草：喜欢美式 · 3 天前` when a label is known, the
/// facts alone otherwise. The age is not decoration: a profile written a month
/// ago is a guess about a person who may have moved on, and the model should
/// weigh it that way. Delinked and flattened like everything else in the tail.
fn member_line(member: &Member, now: u64) -> String {
    let facts = member
        .facts
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let facts = clip(&facts, MEMBER_FACTS_CHARS);
    let label = member.display_name();
    let line = if facts.is_empty() {
        if member.names.preferred.is_some() || member.names.observed.is_some() {
            format!("称呼：{label}")
        } else {
            String::new()
        }
    } else if member.label.is_empty()
        && member.names.preferred.is_none()
        && member.names.observed.is_none()
    {
        facts
    } else {
        format!("{label}：{facts}")
    };
    let line = if line.is_empty() {
        line
    } else {
        format!("{line} · {}", age(member.at, now))
    };
    crate::notify::format::delink(&line)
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

/// Newest per group and overall wins; the rest age out. Applied on every write,
/// which is also what keeps a long-lived record from growing without bound.
#[cfg(test)]
fn cap_members(members: &mut Vec<Member>) {
    members.sort_by_key(|a| std::cmp::Reverse(a.at));
    let mut per_group: std::collections::HashMap<u32, usize> = std::collections::HashMap::new();
    members.retain(|member| {
        let seen = per_group.entry(member.local_id).or_default();
        *seen += 1;
        *seen <= MEMBERS_PER_GROUP
    });
    members.truncate(MEMBERS_TOTAL);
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

/// Clip to `cap` characters, ellipsis included, on a character boundary.
fn clip(text: &str, cap: usize) -> String {
    if text.chars().count() <= cap {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(cap.saturating_sub(1)).collect();
    out.push('…');
    out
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
    episodes: Vec<Episode>,
    /// Hex of the salt the member keys are derived from. Generated on the first
    /// profile write and then travels with the record, so the same openid keeps
    /// the same key across restarts, nodes, and sync copies. An old record has
    /// none, and then nothing is looked up until a profile is written.
    salt: String,
    members: Vec<Member>,
    names_limited: bool,
    generation: u64,
    clear_heads: Vec<super::learning::ClearHead>,
    cleanup: Vec<super::learning::Deletion>,
}

impl Default for MemoryRecord {
    fn default() -> Self {
        Self {
            schema: 3,
            revision: 0,
            updated_at: 0,
            episodes: Vec::new(),
            salt: String::new(),
            members: Vec::new(),
            names_limited: false,
            generation: 0,
            clear_heads: Vec::new(),
            cleanup: Vec::new(),
        }
    }
}

fn parse_record(mut value: serde_json::Value) -> std::io::Result<MemoryRecord> {
    let object = value
        .as_object_mut()
        .ok_or_else(|| invalid("记忆记录格式无效"))?;
    if !object.contains_key("schema") {
        if [
            "names_limited",
            "generation",
            "learned",
            "cleanup",
            "clear_heads",
        ]
        .iter()
        .any(|field| object.contains_key(*field))
            || object
                .get("members")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|members| members.iter().any(|member| member.get("names").is_some()))
        {
            return Err(invalid("记忆记录版本混用"));
        }
        object.insert("schema".into(), serde_json::json!(3));
        if let Some(members) = object
            .get_mut("members")
            .and_then(serde_json::Value::as_array_mut)
        {
            for member in members {
                member
                    .as_object_mut()
                    .ok_or_else(|| invalid("记忆记录格式无效"))?
                    .insert("names".into(), serde_json::json!({}));
            }
        }
        let defaults =
            serde_json::to_value(MemoryRecord::default()).map_err(std::io::Error::other)?;
        for (field, value) in defaults
            .as_object()
            .ok_or_else(|| invalid("记忆记录格式无效"))?
        {
            object.entry(field.clone()).or_insert_with(|| value.clone());
        }
    }
    let record: MemoryRecord =
        serde_json::from_value(value).map_err(|_| invalid("记忆记录格式无效"))?;
    if record.schema != 3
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
    cleanup::validate_heads(&record.cleanup, &record.clear_heads, record.generation)?;
    if record
        .clear_heads
        .iter()
        .any(|head| !matches!(head.domain, super::learning::Domain::QqGroup { .. }))
    {
        return Err(invalid("群记忆清理域无效"));
    }
    Ok(record)
}

pub(crate) fn canonicalize_tx(tx: &mut crate::storage::Transaction<'_>) -> std::io::Result<bool> {
    let Some(document) = tx.read(MEMORY_RECORD)? else {
        return Ok(false);
    };
    let legacy = document.value.get("schema").is_none();
    let record = parse_record(document.value)?;
    if legacy {
        tx.write(
            MEMORY_RECORD,
            serde_json::to_value(record).map_err(std::io::Error::other)?,
        )?;
    }
    Ok(legacy)
}

/// An explicit empty copy is a deletion, not a missing synchronization payload.
pub(crate) fn empty_copy() -> serde_json::Value {
    serde_json::json!({"schema":3,"revision":0,"updated_at":0,"episodes":[],"salt":"","members":[],"names_limited":false,"generation":0,"clear_heads":[],"cleanup":[]})
}

/// Validate a signed logical copy without changing its salt, keys or expiry.
/// The transport owns its body cap and the canonical group-roster comparison.
pub(crate) fn validate_copy(value: &serde_json::Value) -> std::io::Result<()> {
    if value.get("schema").and_then(serde_json::Value::as_u64) != Some(3) {
        return Err(invalid("记忆同步版本无效"));
    }
    let record = parse_record(value.clone())?;
    if record.episodes.len() > 1000
        || record.members.len() > MEMBERS_TOTAL
        || (!record.salt.is_empty() && unhex(&record.salt).is_none_or(|salt| salt.len() != 32))
        || (!record.members.is_empty() && record.salt.is_empty())
    {
        return Err(invalid("记忆同步内容超过限制或身份盐无效"));
    }
    let mut episode_groups = BTreeMap::<u32, usize>::new();
    for episode in &record.episodes {
        *episode_groups.entry(episode.local_id).or_default() += 1;
        if episode.local_id == 0
            || episode.text.trim().is_empty()
            || is_rejected(&episode.text)
            || !(1..=IMPORTANCE_MAX).contains(&episode.importance)
        {
            return Err(invalid("记忆同步条目无效"));
        }
    }
    let mut member_groups = BTreeMap::<u32, usize>::new();
    let mut keys = std::collections::HashSet::new();
    for member in &record.members {
        *member_groups.entry(member.local_id).or_default() += 1;
        if member.local_id == 0
            || !keys.insert((member.local_id, &member.key))
            || member.key.len() != 16
            || !member.key.bytes().all(|ch| ch.is_ascii_hexdigit())
            || member.label.chars().count() > MEMBER_LABEL_CHARS
            || (member.facts.trim().is_empty()
                && member.names.observed.is_none()
                && member.names.preferred.is_none())
            || member.facts.chars().count() > MEMBER_FACTS_CHARS
            || is_rejected(&member.label)
            || is_rejected(&member.facts)
        {
            return Err(invalid("成员记忆同步条目无效"));
        }
    }
    if episode_groups.values().any(|count| *count > 200)
        || member_groups
            .values()
            .any(|count| *count > MEMBERS_PER_GROUP)
    {
        return Err(invalid("单群记忆同步内容超过限制"));
    }
    Ok(())
}

/// Merge one caller's rows over the record, then apply the caps at `now`.
///
/// The incoming list carries the caller's whole view of the groups it touched,
/// including the rows it just merged, so replacing those ids is what keeps two
/// concurrent writers from erasing each other's groups.
#[cfg(test)]
fn merge_into(existing: &mut Vec<Episode>, incoming: &[Episode], now: u64) {
    for episode in incoming {
        let text = episode.text.trim();
        if text.is_empty() {
            continue;
        }
        if is_rejected(text) {
            tracing::debug!("LLM 助手：情景写入跳过一条疑似含密钥或链接的记录");
            continue;
        }
        absorb(
            existing,
            Episode {
                local_id: episode.local_id,
                text: text.to_owned(),
                at: episode.at,
                importance: episode.importance.clamp(1, IMPORTANCE_MAX),
                expires_at: episode.expires_at,
            },
        );
    }
    cap_episodes(existing, now, &crate::notify::config::LlmMemory::default());
}

/// Fold one row in: refresh the row it repeats, otherwise append it.
///
/// Accumulating at the write path too (not just in [`merge_episodes`]) means a
/// caller that saves only what it just learned cannot erase what the group
/// already had — the record is the union, and the panel's delete button is the
/// only thing that removes rows.
#[cfg(test)]
fn absorb(existing: &mut Vec<Episode>, episode: Episode) {
    let key = episode_key(&episode.text);
    if let Some(previous) = existing
        .iter_mut()
        .find(|held| held.local_id == episode.local_id && episode_key(&held.text) == key)
    {
        previous.at = previous.at.max(episode.at);
        previous.importance = previous.importance.max(episode.importance);
        previous.expires_at = previous.expires_at.max(episode.expires_at);
        return;
    }
    existing.push(episode);
}

/// Drop what has expired, then keep the highest-retention rows under both caps.
///
/// The caps are per group and overall; retention (`importance × freshness`)
/// decides which rows go when a group is over budget, so a group that keeps
/// repeating something durable does not push it out for this evening's small
/// talk. `EPISODES_PER_GROUP` stays the hard ceiling the panel's counters
/// promise.
#[cfg(test)]
fn cap_episodes(episodes: &mut Vec<Episode>, now: u64, policy: &crate::notify::config::LlmMemory) {
    episodes.retain(|episode| !expired(episode, now));
    let mut order: Vec<usize> = (0..episodes.len()).collect();
    order.sort_by(|&left, &right| {
        retention(&episodes[right], now, policy.fresh_half_days)
            .total_cmp(&retention(&episodes[left], now, policy.fresh_half_days))
            .then_with(|| episodes[right].at.cmp(&episodes[left].at))
            .then_with(|| episodes[right].text.cmp(&episodes[left].text))
    });
    let mut per_group: HashMap<u32, usize> = HashMap::new();
    let mut keep = vec![false; episodes.len()];
    let mut kept = 0usize;
    for index in order {
        let count = per_group.entry(episodes[index].local_id).or_insert(0);
        if *count >= policy.episodes_per_group.clamp(1, 200) as usize
            || kept >= policy.episodes_total.clamp(1, 1000) as usize
        {
            continue;
        }
        *count += 1;
        kept += 1;
        keep[index] = true;
    }
    let mut index = 0;
    episodes.retain(|_| {
        let this = keep[index];
        index += 1;
        this
    });
}

/// Split an episode into the three fields the scorer treats differently.
fn episode_parts(text: &str) -> (&str, &str, &str) {
    let mut parts = text.splitn(3, '\n');
    let label = parts.next().unwrap_or_default();
    let summary = parts.next().unwrap_or_default();
    let body = parts.next().unwrap_or_default();
    (label, summary, body)
}

/// The single injected line: what the episode is about, then its one-line
/// summary, clipped and delinked so the tail block stays stable.
fn episode_line(text: &str) -> String {
    let (label, summary, _) = episode_parts(text);
    let label = first_chars(label.trim(), 40);
    let summary = first_chars(summary.trim(), 120);
    let line = if summary.is_empty() {
        label
    } else if label.is_empty() {
        summary
    } else {
        format!("{label}：{summary}")
    };
    let line = crate::notify::format::delink(&line);
    let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
    crate::notify::format::clip(&line, 160)
}

fn first_chars(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

/// The query, cut the way a Chinese query has to be cut: there are no spaces,
/// so adjacent character pairs are the only thing that can partially match.
fn query_terms(query: &str) -> Vec<String> {
    let lower = query.to_lowercase();
    let mut terms: Vec<String> = Vec::new();
    let mut segment = String::new();
    for ch in lower.chars() {
        if ch.is_alphanumeric() || ch == '_' || ch == '-' {
            segment.push(ch);
        } else {
            fill_terms(&segment, &mut terms);
            segment.clear();
        }
        if terms.len() >= QUERY_TERMS {
            break;
        }
    }
    if terms.len() < QUERY_TERMS {
        fill_terms(&segment, &mut terms);
    }
    terms.truncate(QUERY_TERMS);
    terms
}

fn fill_terms(segment: &str, terms: &mut Vec<String>) {
    let chars: Vec<char> = segment.chars().collect();
    if chars.len() > 1 {
        push_term(segment, terms);
    }
    for pair in chars.windows(2) {
        let term: String = pair.iter().collect();
        push_term(&term, terms);
    }
}

fn push_term(term: &str, terms: &mut Vec<String>) {
    // A single character matches too much to mean anything.
    if term.chars().count() < 2 {
        return;
    }
    if terms.iter().any(|existing| existing == term) {
        return;
    }
    terms.push(term.to_owned());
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
        assert!(validate_copy(&empty_copy()).is_ok());
        let value = serde_json::json!({"schema":3,"revision":8,"updated_at":20,"names_limited":false,"generation":0,"clear_heads":[],"cleanup":[],
            "salt":"ab".repeat(32),"episodes":[{"local_id":7,"text":"喜欢猫","at":10,"importance":3,"expires_at":99}],
            "members":[{"local_id":7,"key":"abcdef1234567890","label":"小明","facts":"喜欢猫","at":11,"names":{}}]});
        let original = value.clone();
        assert!(validate_copy(&value).is_ok());
        assert_eq!(value, original);
        for field in [
            "episodes",
            "salt",
            "members",
            "names_limited",
            "generation",
            "clear_heads",
            "cleanup",
        ] {
            let mut incomplete = value.clone();
            incomplete.as_object_mut().unwrap().remove(field);
            assert!(validate_copy(&incomplete).is_err(), "missing {field}");
        }
        assert!(validate_copy(&serde_json::json!({"schema":3})).is_err());
        for field in ["local_id", "key", "facts"] {
            let mut bad = value.clone();
            bad["members"][0][field] = match field {
                "local_id" => serde_json::json!(0),
                "key" => serde_json::json!("raw-private-identity"),
                _ => serde_json::json!("https://example.invalid/private"),
            };
            assert!(validate_copy(&bad).is_err());
        }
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
    fn recall_scores_a_label_hit_above_a_body_hit() {
        let episodes = vec![
            Episode {
                local_id: 1,
                text: "落日飞车\n独立乐队\n来自台北".to_string(),
                at: 100,
                ..Episode::default()
            },
            Episode {
                local_id: 1,
                text: "闲聊\n随便聊聊\n昨天聊到落日飞车".to_string(),
                at: 200,
                ..Episode::default()
            },
            Episode {
                local_id: 1,
                text: "开播\n周五晚上\n固定档".to_string(),
                at: 300,
                ..Episode::default()
            },
        ];
        // 中文没有空格，整段查询对不上任何一行；命中的只有相邻双字。
        let hits = Memory::recall(
            &episodes,
            Scope::Group(1),
            "昨天有人问落日飞车的歌",
            "",
            400,
        );
        assert_eq!(hits.len(), 2, "第三条完全不沾边");
        assert!(
            hits[0].starts_with("落日飞车"),
            "首行命中权重最高：{hits:?}"
        );
        assert!(hits[1].starts_with("闲聊"), "正文命中排在后面：{hits:?}");
        assert!(hits.iter().all(|line| !line.contains('\n')), "每条一行");
        assert!(
            !hits.iter().any(|line| line.contains("来自台北")),
            "只注入摘要，不注入正文"
        );
    }

    #[test]
    fn recall_never_crosses_into_another_group() {
        // Same keyword in two groups. Group 7 keeps its own row and must not
        // see group 9's, and `Direct` sees nothing at all.
        let episodes = vec![
            Episode {
                local_id: 7,
                text: "落日飞车\n七号群聊过".to_string(),
                at: 100,
                ..Episode::default()
            },
            Episode {
                local_id: 9,
                text: "落日飞车\n九号群也聊过".to_string(),
                at: 200,
                ..Episode::default()
            },
        ];
        let seven = Memory::recall(&episodes, Scope::Group(7), "落日飞车", "", 400);
        assert_eq!(seven.len(), 1, "{seven:?}");
        assert!(seven[0].contains("七号群聊过"), "{seven:?}");
        assert!(!seven[0].contains("九号群"), "另一个群的记忆不能串过来");

        let nine = Memory::recall(&episodes, Scope::Group(9), "落日飞车", "", 400);
        assert_eq!(nine.len(), 1, "{nine:?}");
        assert!(nine[0].contains("九号群也聊过"), "{nine:?}");

        assert!(
            Memory::recall(&episodes, Scope::Group(11), "落日飞车", "", 400).is_empty(),
            "没聊过的群拿到空列表"
        );
        assert!(
            Memory::recall(&episodes, Scope::Direct, "落日飞车", "", 400).is_empty(),
            "私聊不共用任何群的记忆"
        );
    }

    #[test]
    fn recall_ignores_a_query_with_nothing_to_match() {
        let episodes = vec![Episode {
            local_id: 2,
            text: "落日飞车\n独立乐队".to_string(),
            at: 1,
            ..Episode::default()
        }];
        assert!(Memory::recall(&episodes, Scope::Group(2), "，。！", "", 10).is_empty());
        assert!(Memory::recall(&episodes, Scope::Group(2), "", "", 10).is_empty());
    }

    #[test]
    fn a_long_question_cannot_starve_the_room_context() {
        // The question has no keyword in common with the row and plenty of its
        // own terms; the room line is the only thing that matches. Scoring the
        // two separately is what keeps the context from being cut off by the
        // question's term budget.
        let episodes = vec![Episode {
            local_id: 5,
            text: "落日飞车\n群里聊过这支乐队".to_string(),
            at: 1_000,
            ..Episode::default()
        }];
        let question =
            "今天天气怎么样啊我们晚上要不要一起出去吃饭顺便看看有没有什么新的东西可以玩".repeat(3);
        assert!(Memory::recall(&episodes, Scope::Group(5), &question, "", 1_000).is_empty());
        let hits = Memory::recall(
            &episodes,
            Scope::Group(5),
            &question,
            "昨晚那场落日飞车真不错",
            1_000,
        );
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert!(hits[0].contains("落日飞车"), "{hits:?}");
    }

    #[test]
    fn episodes_round_trip_through_the_sealed_record() {
        let store = crate::notify::test_support::TestStore::new("llm-memory");
        assert!(
            !crate::storage::NAMES.contains(&MEMORY_RECORD),
            "记忆记录不进备份、也不在明文白名单里"
        );

        let episodes = vec![
            Episode {
                local_id: 7,
                text: "落日飞车\n独立乐队".to_string(),
                at: 1_700_000_000,
                ..Episode::default()
            },
            Episode {
                local_id: 9,
                text: "开播\n周五晚上".to_string(),
                at: 1_700_000_100,
                ..Episode::default()
            },
        ];
        let revision = save_episodes(&store.1, &episodes).expect("写入密封记录");
        assert!(revision > 0);

        let loaded = load_episodes(&store.1).expect("读回密封记录");
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].text, episodes[0].text);
        assert_eq!(loaded[1].local_id, 9);

        // 同一条记忆再蒸馏一次：刷新那一条，不再堆一条。
        let again = vec![Episode {
            local_id: 7,
            text: "落日飞车\n独立乐队".to_string(),
            at: 1_700_000_200,
            importance: 5,
            ..Episode::default()
        }];
        save_episodes(&store.1, &again).expect("刷新写入");
        let loaded = load_episodes(&store.1).expect("再读一次");
        assert_eq!(loaded.len(), 2, "同一条只留一条");
        let refreshed = loaded
            .iter()
            .find(|episode| episode.local_id == 7)
            .expect("七号群还在");
        assert_eq!(refreshed.at, 1_700_000_200, "时间刷新到最近一次");
        assert_eq!(refreshed.importance, 5, "重要度取更高的一次");

        // 同一个群换个说法是一条新记忆：旧的记忆不会被整组覆盖。
        let more = vec![Episode {
            local_id: 7,
            text: "落日飞车\n换了个说法".to_string(),
            at: 1_700_000_300,
            ..Episode::default()
        }];
        save_episodes(&store.1, &more).expect("追加写入");
        let loaded = load_episodes(&store.1).expect("再读一次");
        assert_eq!(loaded.len(), 3, "七号群两条、九号群一条");
        assert_eq!(
            loaded
                .iter()
                .filter(|episode| episode.local_id == 7)
                .count(),
            2,
            "新说法和旧记忆并存"
        );

        let deleted = delete_episodes(&store.1, 7).expect("删除七号群");
        assert!(deleted > 0);
        let loaded = load_episodes(&store.1).expect("删除后读回");
        assert_eq!(loaded.len(), 1, "只剩九号群");
        assert_eq!(loaded[0].local_id, 9);
        assert_eq!(loaded[0].text, "开播\n周五晚上");
        assert_eq!(
            delete_episodes(&store.1, 7).expect("重复删除"),
            0,
            "没有可删的就是 0"
        );
    }

    #[test]
    fn the_record_keeps_per_group_and_total_caps() {
        // 每群上限：三条群各五十条，总量还够，只剩每群的四十条硬顶。
        let mut per_group: Vec<Episode> = Vec::new();
        for group_id in 0..3u32 {
            for index in 0..50u64 {
                per_group.push(Episode {
                    local_id: group_id,
                    text: format!("第{index}条\n摘要"),
                    at: 1_000 + index,
                    ..Episode::default()
                });
            }
        }
        cap_episodes(
            &mut per_group,
            2_000,
            &crate::notify::config::LlmMemory::default(),
        );
        assert_eq!(per_group.len(), 3 * EPISODES_PER_GROUP);
        for group_id in 0..3u32 {
            let kept = per_group
                .iter()
                .filter(|episode| episode.local_id == group_id)
                .count();
            assert_eq!(kept, EPISODES_PER_GROUP, "每群上限，实际 {kept}");
            let oldest = per_group
                .iter()
                .filter(|episode| episode.local_id == group_id)
                .map(|episode| episode.at)
                .min();
            assert_eq!(oldest, Some(1_010), "超限时丢最旧的那几条");
        }

        // 总量上限：六个群各四十条正好二百四十，多出的四十条得丢。
        let mut total: Vec<Episode> = Vec::new();
        for group_id in 0..6u32 {
            for index in 0..EPISODES_PER_GROUP {
                total.push(Episode {
                    local_id: group_id,
                    text: format!("第{index}条\n摘要"),
                    at: 1_000 + index as u64,
                    ..Episode::default()
                });
            }
        }
        cap_episodes(
            &mut total,
            2_000,
            &crate::notify::config::LlmMemory::default(),
        );
        assert_eq!(total.len(), EPISODES_TOTAL, "总量上限就是硬上限");
        for group_id in 0..6u32 {
            let kept = total
                .iter()
                .filter(|episode| episode.local_id == group_id)
                .count();
            assert!(kept <= EPISODES_PER_GROUP, "没有任何一群越过每群上限");
        }
    }

    #[test]
    fn merge_episodes_accumulates_and_never_stores_a_secret() {
        let mut existing = vec![Episode {
            local_id: 3,
            text: "旧情景\n旧摘要".to_string(),
            at: 10,
            ..Episode::default()
        }];
        merge_episodes(
            &mut existing,
            3,
            vec![
                distilled("新情景\n新摘要", 4, 7),
                distilled("key 是 sk-live-xyz", 3, 0),
                distilled("  ", 3, 0),
            ],
            20,
            &crate::notify::config::LlmMemory::default(),
        );
        assert_eq!(existing.len(), 2, "旧情景留着，密钥和空串都不写");
        assert_eq!(existing[0].text, "旧情景\n旧摘要", "先写的那条还在");
        assert_eq!(existing[1].text, "新情景\n新摘要");
        assert_eq!(existing[1].importance, 4, "模型给的权重被记下来");
        assert_eq!(
            existing[1].expires_at,
            20 + 7 * 86_400,
            "7 天有效期写成绝对时间"
        );
    }

    #[test]
    fn the_same_episode_is_refreshed_not_duplicated() {
        let mut existing = vec![Episode {
            local_id: 3,
            text: "他喜欢美式".to_string(),
            at: 10,
            importance: 1,
            ..Episode::default()
        }];
        merge_episodes(
            &mut existing,
            3,
            vec![distilled(" 他喜欢美式 ", 5, 30)],
            500,
            &crate::notify::config::LlmMemory::default(),
        );
        assert_eq!(existing.len(), 1, "同一句话只留一行");
        assert_eq!(existing[0].at, 500, "重提一次就是重新计时");
        assert_eq!(existing[0].importance, 5, "更高的权重留着");
        assert_eq!(existing[0].expires_at, 500 + 30 * 86_400);
    }

    #[test]
    fn an_expired_episode_is_never_recalled_and_is_dropped_on_write() {
        let mut existing = vec![
            Episode {
                local_id: 3,
                text: "今晚开播\n八点".to_string(),
                at: 100,
                expires_at: 1_000,
                ..Episode::default()
            },
            Episode {
                local_id: 3,
                text: "他住杭州\n长期".to_string(),
                at: 100,
                importance: 5,
                ..Episode::default()
            },
        ];
        assert!(
            Memory::recall(&existing, Scope::Group(3), "今晚开播", "", 2_000)
                .iter()
                .all(|line| !line.contains("今晚开播")),
            "过期条目不再被召回"
        );
        cap_episodes(
            &mut existing,
            2_000,
            &crate::notify::config::LlmMemory::default(),
        );
        assert_eq!(existing.len(), 1, "过期条目在写入时就被丢掉");
        assert_eq!(existing[0].text, "他住杭州\n长期");
    }

    #[test]
    fn a_fresh_fact_outranks_a_stale_one_but_importance_can_win() {
        // Same keyword, same group: freshness settles how old a row may be,
        // importance settles what survives once the ages are similar.
        let episodes = vec![
            Episode {
                local_id: 4,
                text: "落日飞车\n上个月聊过".to_string(),
                at: 0,
                importance: 5,
                ..Episode::default()
            },
            Episode {
                local_id: 4,
                text: "落日飞车\n今天聊过".to_string(),
                at: 29 * 86_400,
                ..Episode::default()
            },
            Episode {
                local_id: 4,
                text: "落日飞车\n随口一提".to_string(),
                at: 30 * 86_400,
                importance: 1,
                ..Episode::default()
            },
        ];
        let hits = Memory::recall(&episodes, Scope::Group(4), "落日飞车", "", 30 * 86_400);
        assert!(hits[0].contains("今天聊过"), "最新的一条排第一：{hits:?}");
        assert!(
            hits[1].contains("上个月聊过"),
            "同样旧的两条里，重要度高的一条在前：{hits:?}"
        );

        // Three days is inside the half-life, so a high mark still beats a
        // fresh throwaway line.
        let recent = vec![
            Episode {
                local_id: 4,
                text: "落日飞车\n三天前聊过".to_string(),
                at: 27 * 86_400,
                importance: 5,
                ..Episode::default()
            },
            Episode {
                local_id: 4,
                text: "落日飞车\n刚提一句".to_string(),
                at: 30 * 86_400,
                importance: 1,
                ..Episode::default()
            },
        ];
        let hits = Memory::recall(&recent, Scope::Group(4), "落日飞车", "", 30 * 86_400);
        assert!(hits[0].contains("三天前聊过"), "重要度压过新鲜度：{hits:?}");
    }

    fn distilled(text: &str, importance: u8, days: u32) -> DistilledEpisode {
        DistilledEpisode {
            text: text.to_string(),
            importance,
            days,
        }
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

    fn member_store(name: &str) -> crate::notify::test_support::TestStore {
        crate::notify::test_support::TestStore::new(name)
    }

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
    fn the_salt_is_minted_once_and_then_travels_with_the_record() {
        let store = member_store("llm-member-salt");
        save_member(&store.1, 7, "openid-a", "阿草", "爱喝美式", 1).expect("第一次写入");
        let salt = read_record(&store.1).expect("记录在").salt;
        assert_eq!(salt.len(), 64, "32 字节十六进制");

        save_member(&store.1, 7, "openid-a", "阿草", "改喝拿铁", 2).expect("第二次写入");
        assert_eq!(
            read_record(&store.1).expect("记录在").salt,
            salt,
            "换个句子不能换盐值，否则同一个人的键会漂"
        );
    }

    #[test]
    fn a_profile_is_injected_only_to_the_speaker_it_belongs_to() {
        let store = member_store("llm-member-scope");
        save_member(&store.1, 7, "openid-a", "阿草", "常来，爱吐槽", 100).expect("A 的档案");
        save_member(&store.1, 7, "openid-b", "", "只在深夜出现", 101).expect("B 的档案");

        // The profile carries its age; this test is about scope, not wording.
        let a = profile(&store.1, Scope::Group(7), "openid-a").expect("A 的档案");
        assert!(a.starts_with("阿草：常来，爱吐槽 · "), "{a}");
        let b = profile(&store.1, Scope::Group(7), "openid-b").expect("B 的档案");
        assert!(
            b.starts_with("只在深夜出现 · "),
            "没有称呼就只给事实，不要凭空造一个名字：{b}"
        );
        assert!(
            profile(&store.1, Scope::Group(8), "openid-a").is_none(),
            "别的群没有这个人的档案"
        );
        assert!(profile(&store.1, Scope::Group(7), "openid-c").is_none());
        assert!(
            profile(&store.1, Scope::Direct, "openid-a").is_none(),
            "私聊不建档案"
        );
    }

    #[test]
    fn a_second_distillation_replaces_the_profile_instead_of_appending() {
        let store = member_store("llm-member-replace");
        save_member(&store.1, 7, "openid-a", "阿草", "爱喝美式", 100).expect("第一次");
        save_member(&store.1, 7, "openid-a", "草草", "改喝拿铁了", 200).expect("第二次");

        let members = load_members(&store.1).expect("读回");
        assert_eq!(members.len(), 1, "一个人一行，不是一本流水账");
        assert_eq!(members[0].label, "草草");
        assert_eq!(members[0].facts, "改喝拿铁了");
        assert_eq!(members[0].at, 200);
    }

    #[test]
    fn a_profile_that_looks_like_a_secret_or_a_link_is_dropped() {
        let store = member_store("llm-member-reject");
        assert_eq!(
            save_member(
                &store.1,
                7,
                "openid-a",
                "阿草",
                "他的 key 是 sk-abc123",
                100
            )
            .expect("不报错"),
            0,
            "疑似密钥的档案不落盘"
        );
        assert_eq!(
            save_member(
                &store.1,
                7,
                "openid-a",
                "阿草",
                "主页 https://example.com",
                101
            )
            .expect("不报错"),
            0
        );
        assert!(load_members(&store.1).expect("读回").is_empty());
    }

    #[test]
    fn deleting_one_profile_leaves_the_others_in_place() {
        let store = member_store("llm-member-delete");
        save_member(&store.1, 7, "openid-a", "阿草", "常来", 100).expect("A");
        save_member(&store.1, 7, "openid-b", "", "深夜出现", 101).expect("B");
        let key = load_members(&store.1)
            .expect("读回")
            .into_iter()
            .find(|member| member.facts == "常来")
            .expect("A 的档案在")
            .key;

        assert!(delete_member(&store.1, 7, &key).expect("删除") > 0);
        let left = load_members(&store.1).expect("读回");
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].facts, "深夜出现");
        delete_member(&store.1, 7, &key).expect("重复删除不报错");
    }

    fn a_member(facts: &str, at: u64) -> Member {
        Member {
            names: MemberNames::default(),
            local_id: 7,
            key: "k1".to_string(),
            label: "阿草".to_string(),
            facts: facts.to_string(),
            at,
            origin: None,
        }
    }

    #[test]
    fn the_profile_says_how_old_it_is() {
        let member = a_member("喜欢美式", 1_000);
        assert_eq!(
            member_line(&member, 1_000 + 90),
            "阿草：喜欢美式 · 刚刚",
            "刚写下的也带时间，格式统一"
        );
        assert_eq!(
            member_line(&member, 1_000 + 7 * 3_600),
            "阿草：喜欢美式 · 7 小时前"
        );
        assert_eq!(
            member_line(&member, 1_000 + 3 * 86_400),
            "阿草：喜欢美式 · 3 天前"
        );
        assert_eq!(
            member_line(&member, 1_000 + 40 * 86_400),
            "阿草：喜欢美式 · 1 个月前"
        );
    }

    #[test]
    fn an_unknown_age_is_said_plainly() {
        // Records written before the timestamp existed carry zero.
        assert_eq!(
            member_line(&a_member("爱吐槽", 0), 9_000),
            "阿草：爱吐槽 · 时间不详"
        );
    }

    #[test]
    fn a_member_without_facts_stays_empty() {
        // No facts means no line at all — an age alone would describe nobody.
        assert_eq!(member_line(&a_member("   ", 1_000), 2_000), "");
    }

    #[test]
    fn member_caps_keep_the_newest_rows_per_group_and_overall() {
        let mut members: Vec<Member> = (0..(MEMBERS_PER_GROUP + 5))
            .map(|id| Member {
                names: MemberNames::default(),
                origin: None,
                local_id: 7,
                key: format!("k{id}"),
                label: String::new(),
                facts: "x".to_string(),
                at: id as u64,
            })
            .collect();
        members.push(Member {
            names: MemberNames::default(),
            origin: None,
            local_id: 8,
            key: "other".to_string(),
            label: String::new(),
            facts: "y".to_string(),
            at: 1,
        });
        cap_members(&mut members);

        let group_seven = members.iter().filter(|m| m.local_id == 7).count();
        assert_eq!(group_seven, MEMBERS_PER_GROUP, "每群留住最新的一批");
        assert!(
            members
                .iter()
                .filter(|m| m.local_id == 7)
                .any(|m| m.at == (MEMBERS_PER_GROUP + 4) as u64),
            "留下的是最新的，不是最早的"
        );
        assert!(
            members.iter().any(|m| m.local_id == 8),
            "别的群不受这一群的上限影响"
        );
    }

    #[test]
    fn consolidation_writes_both_kinds_once_preserving_salt_and_other_groups() {
        let store = crate::notify::test_support::TestStore::new("llm-consolidation");
        save_member(&store.1, 7, "member-a", "阿甲", "喜欢美式", 1_000).unwrap();
        save_member(&store.1, 9, "member-a", "另一群", "喜欢拿铁", 1_000).unwrap();
        let before = read_record(&store.1).unwrap();
        let counts = write_consolidation(
            &store.1,
            7,
            vec![distilled("周五一起看联动", 4, 7)],
            vec![
                (
                    "member-a".into(),
                    super::super::prompt::MemberFacts {
                        label: String::new(),
                        facts: "喜欢美式，也常看联动".into(),
                    },
                ),
                (
                    "member-b".into(),
                    super::super::prompt::MemberFacts {
                        label: "阿乙".into(),
                        facts: "爱喝茶".into(),
                    },
                ),
            ],
            1_100,
            &crate::notify::config::LlmMemory::default(),
            None,
        )
        .unwrap();
        assert_eq!(
            counts,
            ConsolidationCounts {
                episodes: 1,
                members: 2
            }
        );
        let record = read_record(&store.1).unwrap();
        assert_eq!(
            record.revision,
            before.revision + 1,
            "one atomic record revision for both kinds"
        );
        assert_eq!(record.salt, before.salt);
        assert!(profile(&store.1, Scope::Group(7), "member-a")
            .unwrap()
            .starts_with("阿甲：喜欢美式，也常看联动"));
        assert!(profile(&store.1, Scope::Group(9), "member-a")
            .unwrap()
            .contains("喜欢拿铁"));
        assert_eq!(record.members.len(), 3);
        let rendered = serde_json::to_string(&record).unwrap();
        assert!(!rendered.contains("member-a") && !rendered.contains("member-b"));
    }

    #[test]
    fn consolidation_and_deletion_preserve_the_record_on_error_and_scope_rows() {
        let store = crate::notify::test_support::TestStore::new("llm-memory-row-delete");
        let policy = crate::notify::config::LlmMemory::default();
        for id in [7, 9] {
            write_consolidation(
                &store.1,
                id,
                vec![distilled("周五一起看联动", 3, 0)],
                vec![(
                    "member-a".into(),
                    super::super::prompt::MemberFacts {
                        label: "阿甲".into(),
                        facts: "爱喝茶".into(),
                    },
                )],
                1_000,
                &policy,
                None,
            )
            .unwrap();
        }
        let before = read_record(&store.1).unwrap();
        let id = episode_id(&before.episodes[0]);
        assert_eq!(id.len(), 16);
        assert_eq!(delete_episode(&store.1, 11, &id).unwrap(), 0);
        delete_episode(&store.1, 7, &id).unwrap();
        let after = read_record(&store.1).unwrap();
        assert_eq!(after.episodes.len(), 1);
        assert_eq!(after.episodes[0].local_id, 9);
        assert_eq!(after.members.len(), 2);
        clear_long_memory(&store.1, Some(9)).unwrap();
        let scoped = read_record(&store.1).unwrap();
        assert!(scoped.episodes.is_empty());
        assert_eq!(scoped.members.len(), 1);
        assert_eq!(scoped.members[0].local_id, 7);
        assert_eq!(scoped.salt, before.salt);
        clear_long_memory(&store.1, None).unwrap();
        assert!(load_members(&store.1).unwrap().is_empty());
        assert_eq!(read_record(&store.1).unwrap().salt, before.salt);

        let bad = serde_json::json!({ "episodes": "invalid old record" });
        store.1.write(MEMORY_RECORD, bad.clone()).unwrap();
        assert!(write_consolidation(
            &store.1,
            7,
            vec![distilled("新的约定", 3, 0)],
            vec![(
                "member-a".into(),
                super::super::prompt::MemberFacts {
                    label: "阿甲".into(),
                    facts: "爱喝茶".into()
                }
            )],
            1_100,
            &policy,
            None
        )
        .is_err());
        assert_eq!(store.1.read(MEMORY_RECORD).unwrap().unwrap().value, bad);
    }

    #[test]
    fn configured_caps_and_freshness_change_which_facts_survive_and_recall() {
        let mut policy = crate::notify::config::LlmMemory {
            episodes_per_group: 1,
            ..Default::default()
        };
        let mut entries = vec![];
        merge_episodes(
            &mut entries,
            7,
            vec![distilled("小事", 1, 0), distilled("重要约定", 5, 0)],
            100,
            &policy,
        );
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].text, "重要约定");
        let now = 14 * 86_400;
        let entries = vec![
            Episode {
                local_id: 7,
                text: "咖啡\n以前常喝美式".into(),
                at: 0,
                importance: 5,
                ..Episode::default()
            },
            Episode {
                local_id: 7,
                text: "咖啡\n近期换了拿铁".into(),
                at: now,
                importance: 1,
                ..Episode::default()
            },
        ];
        policy.fresh_half_days = 1;
        assert!(
            Memory::recall_with(&entries, Scope::Group(7), "咖啡", "", now, &policy)[0]
                .contains("近期")
        );
        policy.fresh_half_days = 365;
        assert!(
            Memory::recall_with(&entries, Scope::Group(7), "咖啡", "", now, &policy)[0]
                .contains("以前")
        );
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
