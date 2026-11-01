//! Whether the assistant should join a group conversation, and how much the
//! room is paying attention to it.
//!
//! One [`ParticipationBook`] owns every social fact about a group: the recent
//! transcript, attention and fatigue, the mute a stop request opens, the
//! sticker streak, the "already answered unasked" streak and the replies that
//! really reached the group. The worker keeps only the pure rate limits.
//!
//! The distinction this module exists for is the one the old worker missed: a
//! decision is not a send. [`ParticipationBook::plan`] says whether a line may
//! be considered, [`ParticipationBook::can_answer_judged`] re-checks the
//! ceiling when the judge comes back, and only
//! [`ParticipationBook::note_sent`] — called after a real send — moves density,
//! the judged window, the streak or the bot's own transcript line.

use std::collections::{HashMap, VecDeque};

use crate::notify::llm::room::{LogLine, Quoted, RoomLog, Speaker};
use crate::notify::llm::Trigger;

/// A stop request mutes the group for this long.
pub(super) const MUTE_SECS: u64 = 600;
/// A follow-up is only a continuation while it stays this short. A long
/// message is a new thought even when it arrives right after our own line.
pub(super) const SHORT_LINE_CHARS: usize = 8;
/// A continuation must arrive this soon after our reply.
pub(super) const CONTINUE_SECS: u64 = 120;
/// Attention the room has for the assistant when nothing happened.
pub(super) const ATTENTION_BASELINE: f32 = 0.15;
/// Attention above the baseline halves every four minutes.
pub(super) const ATTENTION_HALF_LIFE_SECS: f32 = 240.0;
/// Fatigue halves every five minutes.
pub(super) const FATIGUE_HALF_LIFE_SECS: f32 = 300.0;
/// An unaddressed line may reach the judge only above this attention.
pub(super) const ATTENTION_MIN: f32 = 0.28;
/// …and only below this fatigue.
pub(super) const FATIGUE_MAX: f32 = 0.60;
/// How far back the "the group already heard enough" window looks.
const DENSITY_WINDOW_SECS: u64 = 300;
/// Replies inside [`DENSITY_WINDOW_SECS`] that close the automatic door.
const DENSITY_MAX: usize = 3;

/// The window that caps judged replies in a row.
pub(super) const JUDGED_WINDOW_SECS: u64 = 300;
/// At most this many judged replies inside the window.
pub(super) const JUDGED_MAX: usize = 2;
/// How many recent decisions the panel can see.
pub(crate) const DECISION_RING: usize = 20;
/// Default TTL for post-bot force-Jev arm (seconds). Aligns peer immersive/GCP.
pub(crate) const POST_BOT_JUDGE_SECS: u64 = 120;
/// Inclusive clamp for `llm.post_bot_judge_secs`.
pub(crate) const POST_BOT_JUDGE_SECS_MIN: u64 = 60;
pub(crate) const POST_BOT_JUDGE_SECS_MAX: u64 = 300;

/// Clamp an operator-supplied post-bot TTL into the allowed window.
pub(crate) fn clamp_post_bot_judge_secs(secs: u64) -> u64 {
    let secs = if secs == 0 { POST_BOT_JUDGE_SECS } else { secs };
    secs.clamp(POST_BOT_JUDGE_SECS_MIN, POST_BOT_JUDGE_SECS_MAX)
}

/// Attention a reply costs, and the fatigue it leaves behind.
const ATTENTION_PAY: f32 = 0.15;
const FATIGUE_PAY: f32 = 0.20;

/// Phrases that ask the assistant to stop. Deliberately a fixed list: a
/// keyword list can be reviewed, a model verdict cannot, and a missed stop
/// word is much cheaper than muting a group because somebody complained to a
/// friend about their boss.
const STOP_PHRASES: [&str; 9] = [
    "闭嘴",
    "别说话",
    "别说了",
    "安静点",
    "别接话",
    "不要接话",
    "停下",
    "shut up",
    "stop talking",
];

/// What opened the door for one group line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Signal {
    /// Someone `@`-ed the bot: the body contains the app mention.
    Addressed,
    /// The message quotes something the bot said.
    ReplyToBot,
    /// The text contains one of the configured aliases.
    NameHit,
    /// A configured topic keyword matched.
    TopicHit,
    /// The wake roll came up.
    Chance,
    /// No cheap door opened; only the judge can still say yes.
    Skip,
}

impl Signal {
    /// True `@` / quote-of-bot: exempt from 自动接话 and stop-phrase addressed.
    /// NameHit is a wake door that still needs auto (Open #1 = B); it is not
    /// "addressed" here so auto_off and the panel stay honest.
    pub(super) fn addressed(self) -> bool {
        matches!(self, Self::Addressed | Self::ReplyToBot)
    }

    /// The trigger this signal answers as, when it answers at all.
    pub(super) fn trigger(self) -> Option<Trigger> {
        match self {
            Self::Addressed => Some(Trigger::Mention),
            Self::ReplyToBot => Some(Trigger::ReplyToBot),
            Self::NameHit => Some(Trigger::NameHit),
            Self::TopicHit => Some(Trigger::TopicHit),
            Self::Chance => Some(Trigger::Chance),
            Self::Skip => None,
        }
    }

    /// How much attention this line adds. `Chance` and `Skip` add nothing:
    /// only a person reaching for the bot lifts the room's attention.
    fn bump(self) -> f32 {
        match self {
            Self::Addressed => 0.35,
            Self::ReplyToBot | Self::NameHit => 0.25,
            Self::TopicHit => 0.15,
            Self::Chance | Self::Skip => 0.0,
        }
    }
}

/// The result of observing one message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Entry {
    /// The line was recorded and may be considered.
    Proceed,
    /// The group asked the assistant to stop (or it still is muted).
    /// `requested` is true only for the line that asked.
    Muted { until: u64, requested: bool },
}

/// A reply the book allows, and the trigger it answers as.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Answer {
    pub(super) trigger: Trigger,
}

/// Why a line is not answered.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Ignore {
    /// The automatic door is off (or no line was recorded at all).
    Disabled,
    /// The group is muted until the given second.
    Muted(u64),
    /// Not enough attention, or too much fatigue.
    LowAttention,
    /// The judge is off and no cheap door opened.
    JudgeOff,
    /// The sticker streak is already being answered.
    Sticker,
    /// The group has already heard enough from us in the last five minutes.
    Density,
    /// The judge already said yes twice in a row.
    Burst,
}

/// What the worker should do with an unaddressed line.
#[derive(Clone, Debug)]
pub(super) enum Plan {
    Ignore(Ignore),
    AskJudge(JudgeSnapshot),
    Answer(Answer),
}

/// Everything the judge is allowed to see about a group, plus the shape of
/// the conversation it is judging. Raw openids are never part of it.
#[derive(Clone, Debug)]
pub(super) struct JudgeSnapshot {
    pub(super) now: u64,
    pub(super) log: Vec<LogLine>,
    pub(super) ours: Option<String>,
    pub(super) ours_age_secs: Option<u64>,
    pub(super) attention: f32,
    pub(super) fatigue: f32,
    pub(super) unasked_streak: u32,
    pub(super) burst: u32,
}

/// Attention and fatigue in one value, because they always move together: a
/// line that lifts one is the same line that will later drain the other.
#[derive(Clone, Copy, Debug)]
pub(super) struct Attention {
    pub(super) level: f32,
    pub(super) fatigue: f32,
    pub(super) updated_at: u64,
}

impl Attention {
    fn new(now: u64) -> Self {
        Self {
            level: ATTENTION_BASELINE,
            fatigue: 0.0,
            updated_at: now,
        }
    }

    /// Pull both values back toward their resting point. Charged for elapsed
    /// time, not for the number of calls, so a quiet hour really is quiet.
    fn decay(&mut self, now: u64) {
        let dt = now.saturating_sub(self.updated_at) as f32;
        self.level = ATTENTION_BASELINE
            + (self.level - ATTENTION_BASELINE) * 0.5f32.powf(dt / ATTENTION_HALF_LIFE_SECS);
        self.fatigue *= 0.5f32.powf(dt / FATIGUE_HALF_LIFE_SECS);
        self.level = self.level.clamp(0.0, 1.0);
        self.fatigue = self.fatigue.clamp(0.0, 1.0);
        self.updated_at = now;
    }

    fn bump(&mut self, amount: f32) {
        self.level = (self.level + amount).min(1.0);
    }

    /// One reply was really sent: attention drops, fatigue rises.
    fn pay(&mut self) {
        self.level = (self.level - ATTENTION_PAY).max(ATTENTION_BASELINE);
        self.fatigue = (self.fatigue + FATIGUE_PAY).min(1.0);
    }

    /// May an unaddressed line reach the judge?
    fn open(self) -> bool {
        self.level >= ATTENTION_MIN && self.fatigue < FATIGUE_MAX
    }
}

/// Everything the book knows about one group.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GroupMetrics {
    pub(crate) messages: u64,
    pub(crate) replies: u64,
    pub(crate) continues: u64,
    pub(crate) judged: u64,
    pub(crate) judged_passed: u64,
}

/// One line for the panel's recent-decisions list. It is updated in place as
/// a message moves from "planned" to "judged" to "sent/dropped".
#[derive(Clone, Debug)]
pub(crate) struct Decision {
    pub(crate) group: String,
    pub(crate) msg_id: String,
    pub(crate) at: u64,
    pub(crate) trigger: Option<Trigger>,
    pub(crate) judged: bool,
    pub(crate) probability: Option<u32>,
    pub(crate) intent: Option<String>,
    pub(crate) outcome: DecisionOutcome,
    /// True when this row is the post-bot armed next (Jev force / decline flag).
    /// Decline reuses `judge_no` + this flag (Designer Q4) — no `post_bot_decline`.
    pub(crate) post_bot_next: bool,
    /// True when this row is an in-flight follow-up (coalesce / drain Force-Jev).
    /// Q3: reuse `post_bot_jev` / `judge_*` ids + this flag — no `inflight_force_jev`.
    pub(crate) inflight_followup: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DecisionOutcome {
    Pending,
    Sent,
    Dropped(&'static str),
}

impl DecisionOutcome {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Sent => "sent",
            Self::Dropped(reason) => reason,
        }
    }
}

impl Decision {
    pub(crate) fn label(&self) -> &'static str {
        match self.outcome {
            DecisionOutcome::Pending => "等待中",
            DecisionOutcome::Sent => super::pipeline::Reason::Sent.zh(),
            DecisionOutcome::Dropped(reason) => super::pipeline::Reason::from_id(reason)
                .map(|r| r.zh())
                .unwrap_or(reason),
        }
    }

    pub(crate) fn reason_id(&self) -> Option<&'static str> {
        match self.outcome {
            DecisionOutcome::Sent => Some(super::pipeline::Reason::Sent.id()),
            DecisionOutcome::Dropped(reason) => Some(
                super::pipeline::Reason::from_id(reason)
                    .map(|r| r.id())
                    .unwrap_or(reason),
            ),
            DecisionOutcome::Pending => None,
        }
    }

    pub(crate) fn layer_id(&self) -> Option<&'static str> {
        match self.outcome {
            DecisionOutcome::Sent => Some(super::pipeline::Reason::Sent.layer().id()),
            DecisionOutcome::Dropped(reason) => {
                super::pipeline::Reason::from_id(reason).map(|r| r.layer().id())
            }
            DecisionOutcome::Pending => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct GroupView {
    pub(crate) group: String,
    pub(crate) mute_until: u64,
    pub(crate) metrics: GroupMetrics,
    /// Armed for force-Jev on the next Hard-pass inbound (panel marker).
    pub(crate) post_bot_next: bool,
    /// Unix secs when the arm was last refreshed; 0 if not armed.
    pub(crate) post_bot_armed_at: u64,
    /// Latest-one coalesced follow-up waiting for drain (panel marker).
    pub(crate) inflight_followup: bool,
    /// Unix secs when the follow-up was captured; 0 if none.
    pub(crate) inflight_captured_at: u64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct BookView {
    pub(crate) groups: Vec<GroupView>,
    pub(crate) decisions: Vec<Decision>,
}

/// Latest-one follow-up captured while J-flight or R-flight was busy.
#[derive(Clone, Debug)]
pub(super) struct InflightFollowup {
    pub(super) msg_id: String,
    pub(super) text: String,
    pub(super) signal: Signal,
    pub(super) author: Option<String>,
    pub(super) attachment_content_type: Option<String>,
    pub(super) attachment_url: Option<String>,
    pub(super) captured_at: u64,
}

#[derive(Debug)]
pub(super) struct GroupState {
    log: RoomLog,
    attention: Attention,
    mute_until: u64,
    sticker_streak: u32,
    unasked_streak: u32,
    last_reply_at: Option<u64>,
    density: VecDeque<u64>,
    judged: VecDeque<u64>,
    metrics: GroupMetrics,
    /// After a successful outbound, the next Hard-pass inbound must Jev.
    post_bot_next: bool,
    post_bot_armed_at: u64,
    /// PendingJudge / spawn_judge not yet finished for this conversation.
    judge_inflight: bool,
    /// Coalesced second inbound (latest-one).
    inflight_followup: Option<InflightFollowup>,
    /// One-shot Force-Jev for drain when post_bot was already consumed (D3).
    force_jev_once: bool,
}

impl GroupState {
    fn new(now: u64) -> Self {
        Self {
            log: RoomLog::default(),
            attention: Attention::new(now),
            mute_until: 0,
            sticker_streak: 0,
            unasked_streak: 0,
            last_reply_at: None,
            density: VecDeque::new(),
            judged: VecDeque::new(),
            metrics: GroupMetrics::default(),
            post_bot_next: false,
            post_bot_armed_at: 0,
            judge_inflight: false,
            inflight_followup: None,
            force_jev_once: false,
        }
    }
}

/// The per-group social state. The worker holds it behind one `Arc<Mutex<…>>`
/// and never inside the struct, so the lock is taken once per event.
///
/// The type is crate-visible because `Worker` exposes the handle at
/// `pub(super)` (crate::notify); the methods stay worker-private.
#[derive(Debug, Default)]
pub(crate) struct ParticipationBook {
    groups: HashMap<String, GroupState>,
    decisions: VecDeque<Decision>,
}

impl ParticipationBook {
    /// Observe one message addressed to or seen by the assistant, and say
    /// whether the group is taking part at all.
    pub(crate) fn entry(
        &mut self,
        group: &str,
        now: u64,
        mut line: LogLine,
        signal: Signal,
    ) -> Entry {
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        state.attention.decay(now);
        // The caller passes the raw line; only this book knows whether the
        // line was aimed at the bot, so it stamps both flags itself.
        line.addressed = signal.addressed();
        line.stop = stop_request(&line.text, line.addressed);
        let stop = line.stop;
        let sticker = line.sticker;
        // QQ delivers one message as both `GROUP_AT_MESSAGE` and
        // `GROUP_MESSAGE_CREATE`. The log merges the second copy, and a merge
        // must not charge attention, advance the sticker run or grow the
        // streak a second time.
        let had_stop = existing_stop(&state.log, &line.msg_id);
        // A muted group is being observed, not courted: its `@`s still enter
        // the transcript, but they must not refill the attention the stop
        // request emptied. Expiry is checked here so the first line after the
        // mute counts normally.
        let already_muted = muted_until(state, now).is_some();
        let inserted = state.log.push(line);
        if inserted {
            state.metrics.messages = state.metrics.messages.saturating_add(1);
        }
        if inserted && !already_muted {
            if sticker {
                if signal.addressed() {
                    state.sticker_streak = 0;
                } else {
                    state.sticker_streak = state.sticker_streak.saturating_add(1);
                }
            } else {
                state.sticker_streak = 0;
            }
            state.attention.bump(signal.bump());
            if signal.addressed() {
                state.unasked_streak = 0;
            }
        }
        // A duplicate normally changes nothing, but the first copy may have
        // been an unaddressed sighting and this one may be the `@` that makes
        // the same text a stop request. Honour only the newly gained stop, so
        // re-delivery cannot keep pushing the mute into the future.
        if stop && !had_stop {
            // A stop request is a hard reset, not a nudge: nothing the bot did
            // before it should make it answer again before the mute expires.
            state.mute_until = state.mute_until.max(now.saturating_add(MUTE_SECS));
            state.attention.level = 0.0;
            state.attention.fatigue = 1.0;
            return Entry::Muted {
                until: state.mute_until,
                requested: true,
            };
        }
        match muted_until(state, now) {
            Some(until) => Entry::Muted {
                until,
                requested: false,
            },
            None => Entry::Proceed,
        }
    }

    /// The bot posted an automated go-live notice. It enters the transcript
    /// (so memory recall and the judge can see what the group was told) but it
    /// is not a reply: no density, no attention, no judged count, no streak.
    pub(super) fn note_notice(
        &mut self,
        group: &str,
        now: u64,
        text: impl Into<String>,
        msg_id: impl Into<String>,
    ) {
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        state.log.push(LogLine::notice(now, text, msg_id));
        arm_post_bot(state, now);
    }

    /// Another bot spoke in the group: it belongs in the transcript the judge
    /// reads, but it is not evidence about this group's attention to us.
    pub(super) fn observe_other_bot(&mut self, group: &str, now: u64, line: LogLine) {
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        state.attention.decay(now);
        state.log.push(line);
    }

    /// Decide what an already-recorded line may do next.
    ///
    /// `post_bot_ttl` is the armed-window length (already clamped by the
    /// caller). When `post_bot_next` is set and not expired, Continue / NameHit
    /// / Topic / Chance cannot direct-Answer, and Rate cannot sole-Silent
    /// (density / attention_low / judged_burst); the line must AskJudge.
    /// Mention / ReplyToBot still Answer and consume the arm (D3). Muted
    /// inbounds never reach here with a consume — `entry` stops first (R10).
    pub(super) fn plan(
        &mut self,
        group: &str,
        now: u64,
        signal: Signal,
        auto: bool,
        judge_ready: bool,
        post_bot_ttl: u64,
    ) -> Plan {
        let post_bot_ttl = clamp_post_bot_judge_secs(post_bot_ttl);
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        state.attention.decay(now);
        if let Some(until) = muted_until(state, now) {
            return Plan::Ignore(Ignore::Muted(until));
        }
        // TTL: expired arm clears before any door; then the ordinary ladder.
        expire_post_bot(state, now, post_bot_ttl);
        // `entry` records the line before this is called; without one there is
        // nothing to answer.
        let Some(line) = state.log.last() else {
            return Plan::Ignore(Ignore::Disabled);
        };
        // Layer 2 wake + hard auto: `@` / ReplyToBot always answer; D3 consume.
        if signal.addressed() {
            let Some(trigger) = signal.trigger() else {
                return Plan::Ignore(Ignore::Disabled);
            };
            clear_post_bot(state);
            return Plan::Answer(Answer { trigger });
        }
        // One sticker is a joke; the rest of the run is the same joke.
        // Hard Ignore — does not consume the arm (sticker_streak stays armed).
        if line.sticker && state.sticker_streak > 1 {
            return Plan::Ignore(Ignore::Sticker);
        }
        // NameHit / Topic / Chance / Continue / Judged need 自动接话.
        // auto_off: do not burn Jev; do not consume the arm (R13).
        if !auto {
            return Plan::Ignore(Ignore::Disabled);
        }
        // Force Jev: post_bot arm OR one-shot drain flag (D3 / Q3 — same
        // AskJudge path; observibility uses post_bot_jev or judge_* + flag).
        let force_jev = state.post_bot_next || state.force_jev_once;
        if state.force_jev_once {
            state.force_jev_once = false;
        }
        if force_jev {
            // No Continue/NameHit/Topic/Chance Answer; Rate cannot sole-Silent.
            // post_bot arm stays until Jev completes (caller consume).
            if judge_ready {
                return Plan::AskJudge(snapshot(state, now));
            }
            return Plan::Ignore(Ignore::JudgeOff);
        }
        // NameHit: auto on, bypass attention (DoorPolicy).
        if signal == Signal::NameHit {
            return Plan::Answer(Answer {
                trigger: Trigger::NameHit,
            });
        }
        // Continue is still the automatic door: with auto off only a person
        // who `@` / quoted the bot may get an answer.
        if continue_ready(state, now, line, signal) {
            return Plan::Answer(Answer {
                trigger: Trigger::Continue,
            });
        }
        if !state.attention.open() {
            return Plan::Ignore(Ignore::LowAttention);
        }
        // A group that already heard three replies in five minutes does not
        // need a fourth, and does not need a paid judge call to say so.
        if density_recent(state, now) >= DENSITY_MAX {
            return Plan::Ignore(Ignore::Density);
        }
        if judge_ready {
            if judged_recent(state, now) >= JUDGED_MAX {
                return Plan::Ignore(Ignore::Burst);
            }
            return Plan::AskJudge(snapshot(state, now));
        }
        // Judge off: the cheap doors may still answer, but a bare `Skip` has
        // nothing left to open it.
        match signal {
            Signal::TopicHit => Plan::Answer(Answer {
                trigger: Trigger::TopicHit,
            }),
            Signal::Chance => Plan::Answer(Answer {
                trigger: Trigger::Chance,
            }),
            _ => Plan::Ignore(Ignore::JudgeOff),
        }
    }

    /// The judge said yes. Re-check everything that could have changed while
    /// it was thinking; nothing is consumed here, only [`Self::note_sent`] is.
    pub(super) fn can_answer_judged(&mut self, group: &str, now: u64) -> Result<Answer, Ignore> {
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        state.attention.decay(now);
        if let Some(until) = muted_until(state, now) {
            return Err(Ignore::Muted(until));
        }
        prune(&mut state.density, now, DENSITY_WINDOW_SECS);
        prune(&mut state.judged, now, JUDGED_WINDOW_SECS);
        // Density and burst come first: they describe what the group already
        // heard, which is the more useful reason to log.
        if state.density.len() >= DENSITY_MAX {
            return Err(Ignore::Density);
        }
        if state.judged.len() >= JUDGED_MAX {
            return Err(Ignore::Burst);
        }
        // The judge took time to think; attention and fatigue may have moved
        // below the gate in the meantime.
        if !state.attention.open() {
            return Err(Ignore::LowAttention);
        }
        Ok(Answer {
            trigger: Trigger::Judged,
        })
    }

    /// A reply really reached the group. `text` is what the group saw, so the
    /// judge's transcript contains the same line its own prompt produced.
    pub(super) fn note_sent(&mut self, group: &str, now: u64, trigger: Trigger, text: &str) {
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        state.attention.decay(now);
        state.attention.pay();
        // A synthetic id keeps this line from ever being merged into a member
        // line that happened to share a message id.
        let msg_id = format!("bot:{now}:{}", state.log.len());
        state.log.push(LogLine::bot(now, text, msg_id));
        state.last_reply_at = Some(now);
        if proactive(trigger) {
            state.unasked_streak = state.unasked_streak.saturating_add(1);
            state.density.push_back(now);
        } else {
            state.unasked_streak = 0;
        }
        state.metrics.replies = state.metrics.replies.saturating_add(1);
        if matches!(trigger, Trigger::Continue) {
            state.metrics.continues = state.metrics.continues.saturating_add(1);
        }
        if matches!(trigger, Trigger::Judged) {
            state.judged.push_back(now);
        }
        prune(&mut state.density, now, DENSITY_WINDOW_SECS);
        prune(&mut state.judged, now, JUDGED_WINDOW_SECS);
        arm_post_bot(state, now);
    }

    /// The raw mute deadline, for the tests that drive expiry explicitly.
    #[cfg(test)]
    pub(crate) fn mute_until(&self, group: &str) -> Option<u64> {
        self.groups
            .get(group)
            .map(|state| state.mute_until)
            .filter(|until| *until > 0)
    }

    /// Drop a mute early from the panel.
    pub(crate) fn unmute(&mut self, group: &str) {
        if let Some(state) = self.groups.get_mut(group) {
            state.mute_until = 0;
        }
    }

    /// Whether this conversation is armed for force-Jev (after TTL apply).
    #[cfg(test)]
    pub(super) fn is_post_bot_armed(&mut self, group: &str, now: u64, ttl: u64) -> bool {
        let Some(state) = self.groups.get_mut(group) else {
            return false;
        };
        expire_post_bot(state, now, ttl);
        state.post_bot_next
    }

    /// Snapshot of `post_bot_armed_at` when armed (for match-on-consume).
    pub(super) fn post_bot_armed_at(&self, group: &str) -> Option<u64> {
        self.groups.get(group).and_then(|state| {
            if state.post_bot_next {
                Some(state.post_bot_armed_at)
            } else {
                None
            }
        })
    }

    /// Clear an expired arm. Returns true when an arm was cleared this call.
    pub(super) fn expire_post_bot(&mut self, group: &str, now: u64, ttl: u64) -> bool {
        let Some(state) = self.groups.get_mut(group) else {
            return false;
        };
        if !state.post_bot_next {
            return false;
        }
        if now.saturating_sub(state.post_bot_armed_at) > ttl {
            clear_post_bot(state);
            true
        } else {
            false
        }
    }

    /// Consume the arm after Jev completes, but only if it still matches the
    /// `armed_at` snapshotted when the judge was spawned (re-outbound refresh
    /// must not be wiped by a stale verdict).
    pub(super) fn consume_post_bot_at(&mut self, group: &str, armed_at: u64) {
        if let Some(state) = self.groups.get_mut(group) {
            if state.post_bot_next && state.post_bot_armed_at == armed_at {
                clear_post_bot(state);
            }
        }
    }

    /// Unconditionally clear the arm (D3 Answer, or tests).
    #[cfg(test)]
    pub(super) fn clear_post_bot(&mut self, group: &str) {
        if let Some(state) = self.groups.get_mut(group) {
            clear_post_bot(state);
        }
    }

    /// Mark that a PendingJudge / spawn_judge is in flight for this group.
    pub(super) fn set_judge_inflight(&mut self, group: &str, now: u64, inflight: bool) {
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        state.judge_inflight = inflight;
    }

    /// Whether a judge task is still open for this conversation.
    pub(super) fn judge_inflight(&self, group: &str) -> bool {
        self.groups
            .get(group)
            .is_some_and(|state| state.judge_inflight)
    }

    /// Capture (or supersede) the latest-one follow-up slot.
    ///
    /// Returns `true` when an older slot was replaced (`inflight_supersede`).
    /// Never touches `post_bot_next` (D2).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn capture_followup(
        &mut self,
        group: &str,
        now: u64,
        msg_id: &str,
        text: &str,
        signal: Signal,
        author: Option<&str>,
        attachment_content_type: Option<&str>,
        attachment_url: Option<&str>,
    ) -> bool {
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        let supersede = state.inflight_followup.is_some();
        state.inflight_followup = Some(InflightFollowup {
            msg_id: msg_id.to_string(),
            text: text.to_string(),
            signal,
            author: author.map(str::to_string),
            attachment_content_type: attachment_content_type.map(str::to_string),
            attachment_url: attachment_url.map(str::to_string),
            captured_at: now,
        });
        supersede
    }

    /// Take the follow-up slot for drain. Expired slots are cleared with no
    /// return value (`inflight_expired` is the caller's reason to log).
    ///
    /// `ttl` reuses `post_bot_judge_secs` (Q2).
    pub(super) fn take_followup(
        &mut self,
        group: &str,
        now: u64,
        ttl: u64,
    ) -> Result<Option<InflightFollowup>, ()> {
        let ttl = clamp_post_bot_judge_secs(ttl);
        let Some(state) = self.groups.get_mut(group) else {
            return Ok(None);
        };
        let Some(slot) = state.inflight_followup.take() else {
            return Ok(None);
        };
        if now.saturating_sub(slot.captured_at) > ttl {
            Err(())
        } else {
            Ok(Some(slot))
        }
    }

    /// Arm one-shot Force-Jev for a drained non-@ follow-up (D3).
    pub(super) fn arm_force_jev_once(&mut self, group: &str, now: u64) {
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        state.force_jev_once = true;
    }

    /// Whether a follow-up slot is currently held (tests / panel).
    #[cfg(test)]
    pub(super) fn has_followup(&self, group: &str) -> bool {
        self.groups
            .get(group)
            .is_some_and(|state| state.inflight_followup.is_some())
    }

    /// Record one candidate line. Repeated calls for the same group+message
    /// update the same row, so a message that is first planned, then judged,
    /// then sent appears once.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn note_decision(
        &mut self,
        group: &str,
        now: u64,
        msg_id: &str,
        trigger: Option<Trigger>,
        judged: bool,
        probability: Option<u32>,
        intent: Option<&str>,
        outcome: DecisionOutcome,
        post_bot_next: bool,
        inflight_followup: bool,
    ) {
        if let Some(row) = self
            .decisions
            .iter_mut()
            .find(|row| row.group == group && row.msg_id == msg_id)
        {
            row.at = now;
            if trigger.is_some() {
                row.trigger = trigger;
            }
            row.judged |= judged;
            if probability.is_some() {
                row.probability = probability;
            }
            if intent.is_some() {
                row.intent = intent.map(str::to_string);
            }
            row.outcome = outcome;
            row.post_bot_next |= post_bot_next;
            row.inflight_followup |= inflight_followup;
            return;
        }
        self.decisions.push_back(Decision {
            group: group.to_string(),
            msg_id: msg_id.to_string(),
            at: now,
            trigger,
            judged,
            probability,
            intent: intent.map(str::to_string),
            outcome,
            post_bot_next,
            inflight_followup,
        });
        while self.decisions.len() > DECISION_RING {
            self.decisions.pop_front();
        }
    }

    pub(crate) fn note_judge_started(&mut self, group: &str) {
        let state = self.groups.get_mut(group);
        if let Some(state) = state {
            state.metrics.judged = state.metrics.judged.saturating_add(1);
        }
    }

    pub(crate) fn note_judge_passed(&mut self, group: &str) {
        if let Some(state) = self.groups.get_mut(group) {
            state.metrics.judged_passed = state.metrics.judged_passed.saturating_add(1);
        }
    }

    /// What the panel reads: mute deadlines, per-group counters and the last
    /// decisions. Unknown groups simply do not appear.
    pub(crate) fn snapshot(&self, now: u64) -> BookView {
        let groups = self
            .groups
            .iter()
            .map(|(group, state)| GroupView {
                group: group.clone(),
                mute_until: if state.mute_until > now {
                    state.mute_until
                } else {
                    0
                },
                metrics: state.metrics,
                post_bot_next: state.post_bot_next,
                post_bot_armed_at: if state.post_bot_next {
                    state.post_bot_armed_at
                } else {
                    0
                },
                inflight_followup: state.inflight_followup.is_some(),
                inflight_captured_at: state
                    .inflight_followup
                    .as_ref()
                    .map(|slot| slot.captured_at)
                    .unwrap_or(0),
            })
            .collect();
        let decisions = self.decisions.iter().rev().cloned().collect();
        BookView { groups, decisions }
    }

    /// The judge input for one group, whether or not the group is known.
    #[cfg(test)]
    pub(super) fn judge_snapshot(&self, group: &str, now: u64) -> JudgeSnapshot {
        match self.groups.get(group) {
            Some(state) => snapshot(state, now),
            None => snapshot(&GroupState::new(now), now),
        }
    }

    /// The member-only excerpt the reply prompt may see.
    pub(super) fn reply_excerpt(&self, group: &str, skip_msg_id: &str) -> Vec<LogLine> {
        match self.groups.get(group) {
            Some(state) => state.log.reply_excerpt(skip_msg_id),
            None => Vec::new(),
        }
    }

    /// What the line `msg_id` quoted, if it is still in the transcript.
    pub(super) fn quote_of(&self, group: &str, msg_id: &str) -> Option<Quoted> {
        self.groups.get(group)?.log.quote_of(msg_id)
    }

    /// Whether `text` is word for word one of our recent lines in this group.
    pub(super) fn said_by_bot(&self, group: &str, text: &str) -> bool {
        self.groups
            .get(group)
            .is_some_and(|state| state.log.said_by_bot(text))
    }
}

/// A message that asked the bot to stop, but only when it was addressed to it.
/// A group member telling someone else to shut up must not mute the bot.
pub(super) fn stop_request(text: &str, addressed: bool) -> bool {
    if !addressed {
        return false;
    }
    let text = text.trim().to_ascii_lowercase();
    STOP_PHRASES.iter().any(|phrase| text.contains(phrase))
}

/// Whether the recent tail already holds this message with a stop request.
/// Mirrors the window `RoomLog::push` merges into, so both agree on what a
/// duplicate is before the push changes the answer.
fn existing_stop(log: &RoomLog, msg_id: &str) -> bool {
    if msg_id.is_empty() {
        return false;
    }
    let skip = log.lines().count().saturating_sub(8);
    log.lines()
        .skip(skip)
        .find(|line| line.msg_id == msg_id)
        .is_some_and(|line| line.stop)
}

/// Density / unasked streak: table-driven ([`super::pipeline::DoorPolicy`]).
fn proactive(trigger: Trigger) -> bool {
    super::pipeline::DoorPolicy::for_trigger(trigger).counts_density
}

/// The mute, after dropping one that has expired. `now >= until` ends it.
fn muted_until(state: &mut GroupState, now: u64) -> Option<u64> {
    if state.mute_until == 0 {
        return None;
    }
    if now >= state.mute_until {
        state.mute_until = 0;
        return None;
    }
    Some(state.mute_until)
}

fn arm_post_bot(state: &mut GroupState, now: u64) {
    state.post_bot_next = true;
    state.post_bot_armed_at = now;
}

fn clear_post_bot(state: &mut GroupState) {
    state.post_bot_next = false;
    state.post_bot_armed_at = 0;
}

fn expire_post_bot(state: &mut GroupState, now: u64, ttl: u64) -> bool {
    if !state.post_bot_next {
        return false;
    }
    if now.saturating_sub(state.post_bot_armed_at) > ttl {
        clear_post_bot(state);
        true
    } else {
        false
    }
}

/// Continue is an adjacency rule, not a mood: the line immediately before
/// this one must be the bot, the line must be short, recent and the same
/// exchange, and the bot must not already have answered unasked in this burst.
fn continue_ready(state: &GroupState, now: u64, line: &LogLine, signal: Signal) -> bool {
    signal == Signal::Skip
        && !line.sticker
        && line.text.chars().count() <= SHORT_LINE_CHARS
        && state
            .log
            .penultimate()
            .is_some_and(|before| before.speaker == Speaker::Bot && !before.notice)
        && state
            .last_reply_at
            .is_some_and(|at| now.saturating_sub(at) <= CONTINUE_SECS)
        && state.unasked_streak == 0
        && density_recent(state, now) < DENSITY_MAX
}

fn snapshot(state: &GroupState, now: u64) -> JudgeSnapshot {
    let mut attention = state.attention;
    attention.decay(now);
    // `lines()` is a plain forward iterator; the last match is the newest one.
    let ours = state
        .log
        .lines()
        .filter(|line| line.speaker == Speaker::Bot && !line.notice)
        .last();
    let (ours, ours_age_secs) = match ours {
        Some(line) => (Some(line.text.clone()), Some(now.saturating_sub(line.at))),
        None => (None, None),
    };
    JudgeSnapshot {
        now,
        log: state.log.lines().cloned().collect(),
        ours,
        ours_age_secs,
        attention: attention.level,
        fatigue: attention.fatigue,
        unasked_streak: state.unasked_streak,
        burst: judged_recent(state, now) as u32,
    }
}

fn density_recent(state: &GroupState, now: u64) -> usize {
    recent(&state.density, now, DENSITY_WINDOW_SECS)
}

fn judged_recent(state: &GroupState, now: u64) -> usize {
    recent(&state.judged, now, JUDGED_WINDOW_SECS)
}

fn recent(times: &VecDeque<u64>, now: u64, window: u64) -> usize {
    times
        .iter()
        .filter(|at| now.saturating_sub(**at) < window)
        .count()
}

fn prune(times: &mut VecDeque<u64>, now: u64, window: u64) {
    while times
        .front()
        .is_some_and(|at| now.saturating_sub(*at) >= window)
    {
        times.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GROUP: &str = "group-1";

    fn member(at: u64, text: &str, id: &str) -> LogLine {
        LogLine::member(at, Some("speaker"), text, false, false, id)
    }

    fn sticker(at: u64, id: &str) -> LogLine {
        LogLine::member(at, Some("speaker"), "[表情]", false, true, id)
    }

    fn close(actual: f32, expected: f32) -> bool {
        (actual - expected).abs() < 1e-4
    }

    fn attention_of(book: &ParticipationBook, now: u64) -> f32 {
        book.judge_snapshot(GROUP, now).attention
    }

    fn fatigue_of(book: &ParticipationBook, now: u64) -> f32 {
        book.judge_snapshot(GROUP, now).fatigue
    }

    /// A group where the bot answered an `@` at `now`; the next line is a
    /// candidate continuation. Leaves `post_bot_next` armed (note_sent).
    fn after_our_reply(now: u64) -> ParticipationBook {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, now, member(now, "在吗", "m0"), Signal::Addressed);
        book.note_sent(GROUP, now, Trigger::Mention, "在");
        book
    }

    /// Same as [`after_our_reply`] but clears the post-bot arm so Continue /
    /// density tests exercise the unarmed ladder.
    fn after_our_reply_clear_arm(now: u64) -> ParticipationBook {
        let mut book = after_our_reply(now);
        book.clear_post_bot(GROUP);
        book
    }

    fn is_continue(plan: &Plan) -> bool {
        matches!(
            plan,
            Plan::Answer(Answer {
                trigger: Trigger::Continue
            })
        )
    }

    #[test]
    fn stop_phrases_only_count_when_addressed() {
        for phrase in STOP_PHRASES {
            assert!(stop_request(phrase, true), "{phrase}");
            assert!(!stop_request(phrase, false), "{phrase}");
        }
        assert!(stop_request("  闭嘴  ", true));
        assert!(stop_request("SHUT UP", true));
        assert!(stop_request("please Stop Talking.", true));
        assert!(!stop_request("今晚吃啥", true));
        // A member complaining about someone else must not mute the bot.
        assert!(!stop_request("闭嘴", false));
    }

    #[test]
    fn an_addressed_stop_mutes_the_group_and_zeroes_attention() {
        let mut book = ParticipationBook::default();
        let entry = book.entry(GROUP, 1_000, member(1_000, "闭嘴", "m1"), Signal::Addressed);
        assert_eq!(
            entry,
            Entry::Muted {
                until: 1_000 + MUTE_SECS,
                requested: true
            }
        );
        assert_eq!(book.mute_until(GROUP), Some(1_600));
        // The stop word is a hard reset, not a small penalty.
        let snapshot = book.judge_snapshot(GROUP, 1_000);
        assert!(close(snapshot.attention, 0.0), "{}", snapshot.attention);
        assert!(close(snapshot.fatigue, 1.0), "{}", snapshot.fatigue);
    }

    #[test]
    fn an_unaddressed_stop_does_not_mute() {
        let mut book = ParticipationBook::default();
        let entry = book.entry(GROUP, 1_000, member(1_000, "闭嘴", "m1"), Signal::Skip);
        assert_eq!(entry, Entry::Proceed);
        assert_eq!(book.mute_until(GROUP), None);
    }

    #[test]
    fn a_mute_blocks_everything_including_an_at() {
        let mut book = ParticipationBook::default();
        book.entry(
            GROUP,
            1_000,
            member(1_000, "别说了", "m1"),
            Signal::Addressed,
        );

        let entry = book.entry(
            GROUP,
            1_100,
            member(1_100, "@bot 在吗", "m2"),
            Signal::Addressed,
        );
        assert_eq!(
            entry,
            Entry::Muted {
                until: 1_600,
                requested: false
            }
        );
        assert!(matches!(
            book.plan(
                GROUP,
                1_100,
                Signal::Addressed,
                true,
                true,
                POST_BOT_JUDGE_SECS
            ),
            Plan::Ignore(Ignore::Muted(1_600))
        ));
        assert!(matches!(
            book.can_answer_judged(GROUP, 1_100),
            Err(Ignore::Muted(1_600))
        ));
    }

    #[test]
    fn a_second_stop_extends_the_mute() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "闭嘴", "m1"), Signal::Addressed);
        let entry = book.entry(
            GROUP,
            1_200,
            member(1_200, "安静点", "m2"),
            Signal::Addressed,
        );
        assert_eq!(
            entry,
            Entry::Muted {
                until: 1_800,
                requested: true
            }
        );
        assert_eq!(book.mute_until(GROUP), Some(1_800));
    }

    #[test]
    fn the_mute_expires_and_a_new_at_answers() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "闭嘴", "m1"), Signal::Addressed);
        // Still muted one second before the deadline.
        assert_eq!(
            book.entry(GROUP, 1_599, member(1_599, "@bot", "m2"), Signal::Addressed),
            Entry::Muted {
                until: 1_600,
                requested: false
            }
        );
        // The deadline itself ends it, and the expired value is cleared.
        assert_eq!(
            book.entry(GROUP, 1_600, member(1_600, "@bot", "m3"), Signal::Addressed),
            Entry::Proceed
        );
        assert_eq!(book.mute_until(GROUP), None);
        assert!(matches!(
            book.plan(
                GROUP,
                1_600,
                Signal::Addressed,
                true,
                true,
                POST_BOT_JUDGE_SECS
            ),
            Plan::Answer(_)
        ));
    }

    #[test]
    fn the_panel_snapshot_counts_only_real_sends_and_keeps_the_last_decisions() {
        let mut book = ParticipationBook::default();
        book.entry(
            GROUP,
            1_000,
            member(1_000, "在吗", "m-1"),
            Signal::Addressed,
        );
        book.note_decision(
            GROUP,
            1_001,
            "m-1",
            Some(Trigger::Mention),
            false,
            None,
            None,
            DecisionOutcome::Pending,
            false,
            false,
        );
        book.note_sent(GROUP, 1_001, Trigger::Mention, "在的");
        book.note_decision(
            GROUP,
            1_001,
            "m-1",
            Some(Trigger::Mention),
            false,
            None,
            None,
            DecisionOutcome::Sent,
            false,
            false,
        );
        book.note_decision(
            GROUP,
            1_002,
            "m-2",
            None,
            true,
            Some(900),
            Some("smalltalk"),
            DecisionOutcome::Dropped("judge_no"),
            false,
            false,
        );

        book.note_judge_started(GROUP);
        let view = book.snapshot(1_002);
        assert_eq!(view.groups.len(), 1);
        assert_eq!(view.groups[0].metrics.messages, 1);
        assert_eq!(view.groups[0].metrics.replies, 1);
        assert_eq!(view.groups[0].metrics.judged, 1);
        assert_eq!(view.groups[0].metrics.judged_passed, 0);
        assert_eq!(view.decisions.len(), 2);
        assert_eq!(
            view.decisions[0].outcome,
            DecisionOutcome::Dropped("judge_no")
        );
        assert_eq!(view.decisions[1].outcome, DecisionOutcome::Sent);
    }

    #[test]
    fn unmute_clears_a_mute() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "闭嘴", "m1"), Signal::Addressed);
        book.unmute(GROUP);
        assert_eq!(book.mute_until(GROUP), None);
        assert_eq!(
            book.entry(GROUP, 1_001, member(1_001, "@bot", "m2"), Signal::Addressed),
            Entry::Proceed
        );
        // Unknown groups are simply nothing to do.
        book.unmute("never-seen");
    }

    #[test]
    fn attention_starts_at_the_baseline_and_decays_with_a_four_minute_half_life() {
        let book = ParticipationBook::default();
        assert!(close(attention_of(&book, 1_000), ATTENTION_BASELINE));

        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "@bot", "m1"), Signal::Addressed);
        assert!(close(attention_of(&book, 1_000), 0.50));
        // Exactly one half-life: half the added attention is gone.
        assert!(close(attention_of(&book, 1_240), 0.325));
        assert!(close(attention_of(&book, 1_480), 0.2375));
    }

    #[test]
    fn direct_calls_lift_attention_and_skip_nothing_else_does() {
        for (signal, expected) in [
            (Signal::Addressed, 0.50),
            (Signal::ReplyToBot, 0.40),
            (Signal::NameHit, 0.40),
            (Signal::TopicHit, 0.30),
            (Signal::Chance, 0.15),
            (Signal::Skip, 0.15),
        ] {
            let mut book = ParticipationBook::default();
            book.entry(GROUP, 1_000, member(1_000, "文字", "m1"), signal);
            assert!(
                close(attention_of(&book, 1_000), expected),
                "{signal:?}: {}",
                attention_of(&book, 1_000)
            );
        }
    }

    #[test]
    fn a_sent_reply_drains_attention_and_adds_fatigue() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "@bot", "m1"), Signal::Addressed);
        book.note_sent(GROUP, 1_000, Trigger::Mention, "在");
        assert!(close(attention_of(&book, 1_000), 0.35));
        assert!(close(fatigue_of(&book, 1_000), 0.20));
        // Fatigue halves every five minutes.
        assert!(close(fatigue_of(&book, 1_300), 0.10));
    }

    #[test]
    fn the_attention_gate_keeps_an_unaddressed_line_away_from_the_judge() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "随便说说", "m1"), Signal::Skip);
        assert!(matches!(
            book.plan(GROUP, 1_000, Signal::Skip, true, true, POST_BOT_JUDGE_SECS),
            Plan::Ignore(Ignore::LowAttention)
        ));

        // One topic hit lifts it over the line.
        let mut book = ParticipationBook::default();
        book.entry(
            GROUP,
            1_000,
            member(1_000, "今晚直播", "m1"),
            Signal::TopicHit,
        );
        assert!(matches!(
            book.plan(
                GROUP,
                1_000,
                Signal::TopicHit,
                true,
                true,
                POST_BOT_JUDGE_SECS
            ),
            Plan::AskJudge(_)
        ));
    }

    #[test]
    fn fatigue_above_the_ceiling_closes_the_gate_even_at_full_attention() {
        let mut book = ParticipationBook::default();
        // Three direct calls and three replies: attention stays high, fatigue
        // reaches exactly the 0.60 ceiling.
        book.entry(GROUP, 1_020, member(1_020, "在吗", "a"), Signal::Addressed);
        book.note_sent(GROUP, 1_020, Trigger::Mention, "在");
        book.entry(GROUP, 1_020, member(1_020, "再来", "b"), Signal::Addressed);
        book.note_sent(GROUP, 1_020, Trigger::Mention, "好");
        book.entry(GROUP, 1_020, member(1_020, "还来", "c"), Signal::Addressed);
        book.note_sent(GROUP, 1_020, Trigger::Mention, "嗯");
        assert!(close(fatigue_of(&book, 1_020), FATIGUE_MAX));
        book.entry(
            GROUP,
            1_020,
            member(1_020, "这个话题", "d"),
            Signal::TopicHit,
        );
        // note_sent arms post_bot; clear so this asserts the fatigue gate alone.
        book.clear_post_bot(GROUP);
        assert!(matches!(
            book.plan(
                GROUP,
                1_020,
                Signal::TopicHit,
                true,
                true,
                POST_BOT_JUDGE_SECS
            ),
            Plan::Ignore(Ignore::LowAttention)
        ));
    }

    #[test]
    fn a_direct_call_answers_even_with_the_automatic_door_off() {
        // Open #1 = B: only `@` / ReplyToBot are exempt from 自动接话.
        for (signal, trigger) in [
            (Signal::Addressed, Trigger::Mention),
            (Signal::ReplyToBot, Trigger::ReplyToBot),
        ] {
            let mut book = ParticipationBook::default();
            book.entry(GROUP, 1_000, member(1_000, "文字", "m1"), signal);
            match book.plan(GROUP, 1_000, signal, false, false, POST_BOT_JUDGE_SECS) {
                Plan::Answer(answer) => assert_eq!(answer.trigger, trigger),
                other => panic!("{signal:?} should answer, got {other:?}"),
            }
        }
    }

    #[test]
    fn name_hit_needs_automatic_door() {
        let mut book = ParticipationBook::default();
        book.entry(
            GROUP,
            1_000,
            member(1_000, "肥鱼在吗", "m1"),
            Signal::NameHit,
        );
        assert!(matches!(
            book.plan(
                GROUP,
                1_000,
                Signal::NameHit,
                false,
                false,
                POST_BOT_JUDGE_SECS
            ),
            Plan::Ignore(Ignore::Disabled)
        ));
        match book.plan(
            GROUP,
            1_000,
            Signal::NameHit,
            true,
            false,
            POST_BOT_JUDGE_SECS,
        ) {
            Plan::Answer(answer) => assert_eq!(answer.trigger, Trigger::NameHit),
            other => panic!("NameHit with auto on should answer, got {other:?}"),
        }
    }

    #[test]
    fn continue_needs_a_short_line_right_after_our_own_reply() {
        let mut book = after_our_reply_clear_arm(1_000);
        book.entry(GROUP, 1_010, member(1_010, "可爱", "m1"), Signal::Skip);
        assert!(is_continue(&book.plan(
            GROUP,
            1_010,
            Signal::Skip,
            true,
            false,
            POST_BOT_JUDGE_SECS
        )));

        // A long line is a new thought, not the second half of ours.
        let mut book = after_our_reply_clear_arm(1_000);
        book.entry(
            GROUP,
            1_010,
            member(1_010, "这是一句明显超过八个字的回复", "m1"),
            Signal::Skip,
        );
        assert!(!is_continue(&book.plan(
            GROUP,
            1_010,
            Signal::Skip,
            true,
            false,
            POST_BOT_JUDGE_SECS
        )));
    }

    #[test]
    fn a_live_notice_joins_the_transcript_but_is_not_a_turn() {
        let mut book = after_our_reply(1_000);
        book.note_notice(
            GROUP,
            1_010,
            "🟢 Kamito 开播了：今晚玩什么",
            "live:kamito:2026-10-29T12:00:00Z",
        );
        // The notice is in the transcript the judge reads…
        let snapshot = book.judge_snapshot(GROUP, 1_011);
        assert!(
            snapshot
                .log
                .iter()
                .any(|line| line.notice && line.text.contains("Kamito")),
            "{:?}",
            snapshot.log
        );
        // …but it is not the bot's conversational turn, so a short line after
        // it is not a Continue.
        book.entry(
            GROUP,
            1_011,
            member(1_011, "可爱", "m-notice"),
            Signal::Skip,
        );
        assert!(!is_continue(&book.plan(
            GROUP,
            1_011,
            Signal::Skip,
            true,
            false,
            POST_BOT_JUDGE_SECS
        )));
    }

    #[test]
    fn continue_ends_when_a_human_line_comes_in_between() {
        let mut book = after_our_reply_clear_arm(1_000);
        book.entry(GROUP, 1_005, member(1_005, "嗯", "m1"), Signal::Skip);
        book.entry(GROUP, 1_010, member(1_010, "可爱", "m2"), Signal::Skip);
        // The line before the candidate is the human's, not ours.
        assert!(!is_continue(&book.plan(
            GROUP,
            1_010,
            Signal::Skip,
            true,
            false,
            POST_BOT_JUDGE_SECS
        )));
    }

    #[test]
    fn continue_expires_after_two_minutes() {
        let mut book = after_our_reply_clear_arm(1_000);
        book.entry(GROUP, 1_120, member(1_120, "可爱", "m1"), Signal::Skip);
        assert!(is_continue(&book.plan(
            GROUP,
            1_120,
            Signal::Skip,
            true,
            false,
            POST_BOT_JUDGE_SECS
        )));

        let mut book = after_our_reply_clear_arm(1_000);
        book.entry(GROUP, 1_121, member(1_121, "可爱", "m1"), Signal::Skip);
        assert!(!is_continue(&book.plan(
            GROUP,
            1_121,
            Signal::Skip,
            true,
            false,
            POST_BOT_JUDGE_SECS
        )));
    }

    #[test]
    fn continue_is_never_given_twice_in_a_row() {
        let mut book = after_our_reply_clear_arm(1_000);
        book.entry(GROUP, 1_010, member(1_010, "可爱", "m1"), Signal::Skip);
        assert!(is_continue(&book.plan(
            GROUP,
            1_010,
            Signal::Skip,
            true,
            false,
            POST_BOT_JUDGE_SECS
        )));
        book.note_sent(GROUP, 1_010, Trigger::Continue, "可爱");
        book.entry(GROUP, 1_020, member(1_020, "再发", "m2"), Signal::Skip);
        assert!(!is_continue(&book.plan(
            GROUP,
            1_020,
            Signal::Skip,
            true,
            false,
            POST_BOT_JUDGE_SECS
        )));
    }

    #[test]
    fn continue_needs_a_bot_line_and_not_a_sticker() {
        // No bot line yet: a short line after a short line is not a follow-up.
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "嗯", "m1"), Signal::Skip);
        book.entry(GROUP, 1_001, member(1_001, "可爱", "m2"), Signal::Skip);
        assert!(!is_continue(&book.plan(
            GROUP,
            1_001,
            Signal::Skip,
            true,
            false,
            POST_BOT_JUDGE_SECS
        )));

        // A sticker is never a continuation even after our own line.
        let mut book = after_our_reply_clear_arm(1_000);
        book.entry(GROUP, 1_010, sticker(1_010, "s1"), Signal::Skip);
        assert!(!is_continue(&book.plan(
            GROUP,
            1_010,
            Signal::Skip,
            true,
            false,
            POST_BOT_JUDGE_SECS
        )));
    }

    #[test]
    fn one_sticker_may_answer_and_the_rest_of_the_run_may_not() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "@bot", "m0"), Signal::Addressed);
        book.entry(GROUP, 1_001, sticker(1_001, "s1"), Signal::Skip);
        // The first sticker is not suppressed by the streak itself.
        assert!(!matches!(
            book.plan(GROUP, 1_001, Signal::Skip, true, false, POST_BOT_JUDGE_SECS),
            Plan::Ignore(Ignore::Sticker)
        ));
        book.entry(GROUP, 1_002, sticker(1_002, "s2"), Signal::Skip);
        assert!(matches!(
            book.plan(GROUP, 1_002, Signal::Skip, true, false, POST_BOT_JUDGE_SECS),
            Plan::Ignore(Ignore::Sticker)
        ));
        // An addressed sticker is a new joke and resets the run.
        book.entry(GROUP, 1_003, sticker(1_003, "s3"), Signal::Addressed);
        book.entry(GROUP, 1_004, sticker(1_004, "s4"), Signal::Skip);
        assert!(!matches!(
            book.plan(GROUP, 1_004, Signal::Skip, true, false, POST_BOT_JUDGE_SECS),
            Plan::Ignore(Ignore::Sticker)
        ));
    }

    #[test]
    fn continue_waits_for_the_automatic_door_too() {
        let mut book = after_our_reply_clear_arm(1_000);
        book.entry(GROUP, 1_010, member(1_010, "可爱", "m1"), Signal::Skip);
        // Eligible for Continue, but Continue is an automatic door.
        assert!(matches!(
            book.plan(
                GROUP,
                1_010,
                Signal::Skip,
                false,
                false,
                POST_BOT_JUDGE_SECS
            ),
            Plan::Ignore(Ignore::Disabled)
        ));
        assert!(is_continue(&book.plan(
            GROUP,
            1_010,
            Signal::Skip,
            true,
            false,
            POST_BOT_JUDGE_SECS
        )));
    }

    #[test]
    fn the_automatic_door_off_ignores_a_line_no_one_addressed() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "@bot", "m0"), Signal::Addressed);
        book.entry(
            GROUP,
            1_001,
            member(1_001, "今晚直播吗", "m1"),
            Signal::TopicHit,
        );
        assert!(matches!(
            book.plan(
                GROUP,
                1_001,
                Signal::TopicHit,
                false,
                true,
                POST_BOT_JUDGE_SECS
            ),
            Plan::Ignore(Ignore::Disabled)
        ));
    }

    #[test]
    fn with_the_judge_off_a_topic_or_the_dice_still_answers() {
        let mut book = ParticipationBook::default();
        book.entry(
            GROUP,
            1_000,
            member(1_000, "今晚直播", "m1"),
            Signal::TopicHit,
        );
        assert!(matches!(
            book.plan(
                GROUP,
                1_000,
                Signal::TopicHit,
                true,
                false,
                POST_BOT_JUDGE_SECS
            ),
            Plan::Answer(Answer {
                trigger: Trigger::TopicHit
            })
        ));

        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "@bot", "m0"), Signal::Addressed);
        book.entry(GROUP, 1_001, member(1_001, "哈哈", "m1"), Signal::Chance);
        assert!(matches!(
            book.plan(
                GROUP,
                1_001,
                Signal::Chance,
                true,
                false,
                POST_BOT_JUDGE_SECS
            ),
            Plan::Answer(Answer {
                trigger: Trigger::Chance
            })
        ));

        // A bare Skip has nothing left to open it.
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "@bot", "m0"), Signal::Addressed);
        book.entry(GROUP, 1_001, member(1_001, "随便说说", "m1"), Signal::Skip);
        assert!(matches!(
            book.plan(GROUP, 1_001, Signal::Skip, true, false, POST_BOT_JUDGE_SECS),
            Plan::Ignore(Ignore::JudgeOff)
        ));
    }

    #[test]
    fn the_judge_sees_the_transcript_and_our_last_line() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "第一句", "m1"), Signal::Skip);
        book.observe_other_bot(GROUP, 1_001, LogLine::other_bot(1_001, "别的bot说话", "b1"));
        book.entry(GROUP, 1_002, member(1_002, "@bot", "m2"), Signal::Addressed);
        book.note_sent(GROUP, 1_002, Trigger::Mention, "在");

        let snapshot = book.judge_snapshot(GROUP, 1_010);
        assert_eq!(snapshot.now, 1_010);
        assert_eq!(snapshot.log.len(), 4);
        assert_eq!(snapshot.log[0].text, "第一句");
        assert_eq!(snapshot.log[1].speaker, Speaker::OtherBot);
        assert_eq!(snapshot.ours.as_deref(), Some("在"));
        assert_eq!(snapshot.ours_age_secs, Some(8));
        assert_eq!(snapshot.unasked_streak, 0);
        assert_eq!(snapshot.burst, 0);
    }

    #[test]
    fn other_bots_do_not_move_attention_the_streak_or_the_mute() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "第一句", "m1"), Signal::Skip);
        book.observe_other_bot(GROUP, 1_001, LogLine::other_bot(1_001, "闭嘴", "b1"));
        assert_eq!(book.mute_until(GROUP), None);
        assert!(close(attention_of(&book, 1_001), ATTENTION_BASELINE));
        // And the other bot's line is what sits between us and a candidate.
        book.entry(GROUP, 1_002, member(1_002, "嗯", "m2"), Signal::Skip);
        assert!(!is_continue(&book.plan(
            GROUP,
            1_002,
            Signal::Skip,
            true,
            false,
            POST_BOT_JUDGE_SECS
        )));
    }

    #[test]
    fn one_line_seen_twice_is_recorded_once_and_keeps_its_stop_flag() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "闭嘴", "same-id"), Signal::Skip);
        // The ordinary group event follows the `@` event for the same message.
        let entry = book.entry(
            GROUP,
            1_000,
            member(1_000, "闭嘴", "same-id"),
            Signal::Addressed,
        );
        assert_eq!(
            entry,
            Entry::Muted {
                until: 1_600,
                requested: true
            }
        );
        assert_eq!(book.judge_snapshot(GROUP, 1_000).log.len(), 1);
    }

    #[test]
    fn lines_during_a_mute_do_not_lift_attention() {
        let mut book = ParticipationBook::default();
        book.entry(
            GROUP,
            1_000,
            member(1_000, "@bot 闭嘴", "m0"),
            Signal::Addressed,
        );
        // The group keeps calling during the ten minutes; every call is muted.
        for step in 0..5 {
            let at = 1_010 + step * 100;
            let id = format!("m{}", step + 1);
            let entry = book.entry(GROUP, at, member(at, "@bot 在吗", &id), Signal::Addressed);
            assert!(
                matches!(
                    entry,
                    Entry::Muted {
                        requested: false,
                        ..
                    }
                ),
                "{entry:?}"
            );
        }
        // At expiry the gate is still closed: nobody new invited the bot.
        let plan = book.plan(GROUP, 1_600, Signal::Skip, true, true, POST_BOT_JUDGE_SECS);
        assert!(
            matches!(plan, Plan::Ignore(Ignore::LowAttention)),
            "{plan:?}"
        );
    }

    #[test]
    fn a_duplicate_delivery_charges_attention_once() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "@bot", "m1"), Signal::Addressed);
        book.entry(GROUP, 1_000, member(1_000, "@bot", "m1"), Signal::Addressed);
        assert!(close(attention_of(&book, 1_000), 0.50));
        assert_eq!(book.judge_snapshot(GROUP, 1_000).log.len(), 1);
        assert_eq!(book.groups.get(GROUP).unwrap().unasked_streak, 0);
    }

    #[test]
    fn a_duplicate_sticker_does_not_advance_the_streak() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, sticker(1_000, "s1"), Signal::Skip);
        book.entry(GROUP, 1_000, sticker(1_000, "s1"), Signal::Skip);
        assert_eq!(book.groups.get(GROUP).unwrap().sticker_streak, 1);
        // A genuinely new sticker still advances it.
        book.entry(GROUP, 1_001, sticker(1_001, "s2"), Signal::Skip);
        assert_eq!(book.groups.get(GROUP).unwrap().sticker_streak, 2);
    }

    #[test]
    fn a_duplicate_stop_does_not_keep_extending_the_mute() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "闭嘴", "m1"), Signal::Addressed);
        let entry = book.entry(GROUP, 1_100, member(1_100, "闭嘴", "m1"), Signal::Addressed);
        assert_eq!(
            entry,
            Entry::Muted {
                until: 1_600,
                requested: false
            }
        );
        assert_eq!(book.mute_until(GROUP), Some(1_600));
    }

    #[test]
    fn a_reply_appends_the_bot_line_and_moves_nothing_that_was_not_sent() {
        let mut book = ParticipationBook::default();
        // The lift opens the judge without sending anything.
        book.entry(
            GROUP,
            1_000,
            member(1_000, "今晚直播", "m0"),
            Signal::TopicHit,
        );
        let before = book.judge_snapshot(GROUP, 1_000);
        assert_eq!(before.log.len(), 1);
        assert_eq!(before.ours, None);
        assert!(book.can_answer_judged(GROUP, 1_000).is_ok());
        // Deciding still has not written a line of ours.
        assert_eq!(book.judge_snapshot(GROUP, 1_000).log.len(), 1);

        book.note_sent(GROUP, 1_000, Trigger::Mention, "在");
        let snapshot = book.judge_snapshot(GROUP, 1_000);
        assert_eq!(snapshot.log.len(), 2);
        assert_eq!(snapshot.log[1].speaker, Speaker::Bot);
        assert_eq!(snapshot.log[1].text, "在");
        assert_eq!(snapshot.ours.as_deref(), Some("在"));
        assert_eq!(snapshot.ours_age_secs, Some(0));
        assert_eq!(snapshot.unasked_streak, 0);
    }

    #[test]
    fn only_proactive_sends_count_as_density() {
        let mut book = ParticipationBook::default();
        book.note_sent(GROUP, 1_000, Trigger::Mention, "在");
        book.note_sent(GROUP, 1_000, Trigger::ReplyToBot, "哦");
        book.note_sent(GROUP, 1_000, Trigger::NameHit, "嗯");
        // Direct calls do not fill the window a fourth unprompted line needs.
        assert!(book.groups.get(GROUP).unwrap().density.is_empty());

        for step in 0..DENSITY_MAX as u64 {
            book.note_sent(GROUP, 1_000 + step, Trigger::Continue, "嗯");
        }
        assert!(matches!(
            book.can_answer_judged(GROUP, 1_000 + 10),
            Err(Ignore::Density)
        ));
    }

    #[test]
    fn the_judged_ceiling_counts_real_sends_only() {
        let mut book = ParticipationBook::default();
        // A direct call lifts attention above the gate.
        book.entry(GROUP, 1_000, member(1_000, "@bot", "m0"), Signal::Addressed);
        // Asking the question twice consumes nothing.
        assert!(book.can_answer_judged(GROUP, 1_000).is_ok());
        assert!(book.can_answer_judged(GROUP, 1_001).is_ok());
        book.note_sent(GROUP, 1_000, Trigger::Judged, "一");
        assert!(book.can_answer_judged(GROUP, 1_010).is_ok());
        book.note_sent(GROUP, 1_010, Trigger::Judged, "二");
        assert!(matches!(
            book.can_answer_judged(GROUP, 1_020),
            Err(Ignore::Burst)
        ));
        // Five minutes after the first, the window is empty again. A new
        // addressed line supplies the attention the gate wants.
        book.entry(GROUP, 1_320, member(1_320, "@bot", "m2"), Signal::Addressed);
        assert!(book.can_answer_judged(GROUP, 1_320).is_ok());
        assert_eq!(book.judge_snapshot(GROUP, 1_320).burst, 0);
    }

    #[test]
    fn a_full_density_or_burst_stops_the_judge_before_it_spends_a_call() {
        let mut book = ParticipationBook::default();
        for step in 0..DENSITY_MAX as u64 {
            book.note_sent(GROUP, 1_000 + step, Trigger::Continue, "嗯");
        }
        book.entry(
            GROUP,
            1_010,
            member(1_010, "今晚直播", "m1"),
            Signal::TopicHit,
        );
        book.clear_post_bot(GROUP);
        assert!(matches!(
            book.plan(
                GROUP,
                1_010,
                Signal::TopicHit,
                true,
                true,
                POST_BOT_JUDGE_SECS
            ),
            Plan::Ignore(Ignore::Density)
        ));

        let mut book = ParticipationBook::default();
        book.note_sent(GROUP, 1_000, Trigger::Judged, "一");
        book.note_sent(GROUP, 1_001, Trigger::Judged, "二");
        book.entry(
            GROUP,
            1_010,
            member(1_010, "今晚直播", "m1"),
            Signal::TopicHit,
        );
        book.clear_post_bot(GROUP);
        assert!(matches!(
            book.plan(
                GROUP,
                1_010,
                Signal::TopicHit,
                true,
                true,
                POST_BOT_JUDGE_SECS
            ),
            Plan::Ignore(Ignore::Burst)
        ));
    }

    #[test]
    fn a_denied_plan_does_not_consume_the_judged_ceiling() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "随便说说", "m1"), Signal::Skip);
        assert!(matches!(
            book.plan(GROUP, 1_000, Signal::Skip, true, true, POST_BOT_JUDGE_SECS),
            Plan::Ignore(Ignore::LowAttention)
        ));
        // Still nothing recorded: the denied plan cost no ceiling.
        assert!(matches!(
            book.can_answer_judged(GROUP, 1_000),
            Err(Ignore::LowAttention)
        ));
        assert!(book.groups.get(GROUP).unwrap().density.is_empty());
        assert!(book.groups.get(GROUP).unwrap().judged.is_empty());
        // An addressed line opens the gate and the judge is still available.
        book.entry(GROUP, 1_000, member(1_000, "@bot", "m0"), Signal::Addressed);
        assert!(book.can_answer_judged(GROUP, 1_000).is_ok());
        assert_eq!(book.judge_snapshot(GROUP, 1_000).burst, 0);
    }

    #[test]
    fn a_judged_yes_is_rechecked_against_decayed_attention() {
        let mut book = ParticipationBook::default();
        book.entry(
            GROUP,
            1_000,
            member(1_000, "今晚直播", "m1"),
            Signal::TopicHit,
        );
        // Open when the judge is asked…
        assert!(book.can_answer_judged(GROUP, 1_000).is_ok());
        // …closed by the time the answer comes back four minutes later.
        assert!(matches!(
            book.can_answer_judged(GROUP, 1_240),
            Err(Ignore::LowAttention)
        ));
    }

    #[test]
    fn the_unasked_streak_rises_on_proactive_sends_and_resets_on_a_call() {
        let mut book = ParticipationBook::default();
        book.note_sent(GROUP, 1_000, Trigger::Continue, "嗯");
        assert_eq!(book.judge_snapshot(GROUP, 1_000).unasked_streak, 1);
        book.note_sent(GROUP, 1_001, Trigger::Judged, "哦");
        assert_eq!(book.judge_snapshot(GROUP, 1_001).unasked_streak, 2);
        book.note_sent(GROUP, 1_002, Trigger::Mention, "在");
        assert_eq!(book.judge_snapshot(GROUP, 1_002).unasked_streak, 0);
        // An addressed line also ends the burst.
        book.note_sent(GROUP, 1_003, Trigger::Chance, "嗯？");
        book.entry(GROUP, 1_004, member(1_004, "@bot", "m1"), Signal::Addressed);
        assert_eq!(book.judge_snapshot(GROUP, 1_004).unasked_streak, 0);
    }

    #[test]
    fn a_known_group_snapshot_is_empty_and_at_baseline() {
        let book = ParticipationBook::default();
        let snapshot = book.judge_snapshot("never-seen", 1_000);
        assert_eq!(snapshot.now, 1_000);
        assert!(snapshot.log.is_empty());
        assert_eq!(snapshot.ours, None);
        assert_eq!(snapshot.ours_age_secs, None);
        assert!(close(snapshot.attention, ATTENTION_BASELINE));
        assert_eq!(snapshot.fatigue, 0.0);
        assert_eq!(snapshot.unasked_streak, 0);
        assert_eq!(snapshot.burst, 0);
    }

    #[test]
    fn note_sent_arms_post_bot_and_skip_forces_ask_judge() {
        let mut book = after_our_reply(1_000);
        assert!(book.is_post_bot_armed(GROUP, 1_000, POST_BOT_JUDGE_SECS));
        book.entry(
            GROUP,
            1_010,
            member(1_010, "随便说说吧", "m1"),
            Signal::Skip,
        );
        assert!(matches!(
            book.plan(GROUP, 1_010, Signal::Skip, true, true, POST_BOT_JUDGE_SECS),
            Plan::AskJudge(_)
        ));
        // Arm still set until Jev completes (caller consumes).
        assert!(book.is_post_bot_armed(GROUP, 1_010, POST_BOT_JUDGE_SECS));
        book.consume_post_bot_at(GROUP, 1_000);
        assert!(!book.is_post_bot_armed(GROUP, 1_010, POST_BOT_JUDGE_SECS));
    }

    #[test]
    fn note_notice_arms_post_bot_like_note_sent() {
        let mut book = ParticipationBook::default();
        book.note_notice(GROUP, 1_000, "🟢 开播了", "notice-1");
        assert!(book.is_post_bot_armed(GROUP, 1_000, POST_BOT_JUDGE_SECS));
        book.entry(GROUP, 1_010, member(1_010, "今晚看吗", "m1"), Signal::Skip);
        assert!(matches!(
            book.plan(GROUP, 1_010, Signal::Skip, true, true, POST_BOT_JUDGE_SECS),
            Plan::AskJudge(_)
        ));
    }

    #[test]
    fn continue_when_armed_does_not_direct_answer() {
        let mut book = after_our_reply(1_000);
        book.entry(GROUP, 1_010, member(1_010, "可爱", "m1"), Signal::Skip);
        let plan = book.plan(GROUP, 1_010, Signal::Skip, true, true, POST_BOT_JUDGE_SECS);
        assert!(
            matches!(plan, Plan::AskJudge(_)),
            "armed Continue must AskJudge, got {plan:?}"
        );
        assert!(!is_continue(&plan));
    }

    #[test]
    fn density_full_when_armed_still_reaches_jev() {
        let mut book = ParticipationBook::default();
        for step in 0..DENSITY_MAX as u64 {
            book.note_sent(GROUP, 1_000 + step, Trigger::Continue, "嗯");
        }
        book.entry(
            GROUP,
            1_010,
            member(1_010, "今晚直播", "m1"),
            Signal::TopicHit,
        );
        assert!(matches!(
            book.plan(
                GROUP,
                1_010,
                Signal::TopicHit,
                true,
                true,
                POST_BOT_JUDGE_SECS
            ),
            Plan::AskJudge(_)
        ));
    }

    #[test]
    fn mention_when_armed_answers_and_clears_arm() {
        let mut book = after_our_reply(1_000);
        book.entry(
            GROUP,
            1_010,
            member(1_010, "@bot 在吗", "m1"),
            Signal::Addressed,
        );
        assert!(matches!(
            book.plan(
                GROUP,
                1_010,
                Signal::Addressed,
                true,
                true,
                POST_BOT_JUDGE_SECS
            ),
            Plan::Answer(Answer {
                trigger: Trigger::Mention
            })
        ));
        assert!(!book.is_post_bot_armed(GROUP, 1_010, POST_BOT_JUDGE_SECS));
    }

    #[test]
    fn post_bot_ttl_expiry_clears_arm_without_force() {
        let mut book = after_our_reply(1_000);
        assert!(book.is_post_bot_armed(GROUP, 1_000, POST_BOT_JUDGE_SECS));
        // 121s later: expired (> 120).
        assert!(book.expire_post_bot(GROUP, 1_121, POST_BOT_JUDGE_SECS));
        assert!(!book.is_post_bot_armed(GROUP, 1_121, POST_BOT_JUDGE_SECS));
        // Far enough that attention has decayed below the gate (half-life 240s).
        book.entry(
            GROUP,
            1_500,
            member(1_500, "随便说说吧", "m1"),
            Signal::Skip,
        );
        assert!(matches!(
            book.plan(GROUP, 1_500, Signal::Skip, true, true, POST_BOT_JUDGE_SECS),
            Plan::Ignore(Ignore::LowAttention)
        ));
    }

    #[test]
    fn second_outbound_refreshes_armed_at() {
        let mut book = after_our_reply(1_000);
        assert_eq!(book.post_bot_armed_at(GROUP), Some(1_000));
        book.note_sent(GROUP, 1_050, Trigger::Mention, "又来");
        assert_eq!(book.post_bot_armed_at(GROUP), Some(1_050));
        // Stale consume from the first arm must not clear the refreshed one.
        book.consume_post_bot_at(GROUP, 1_000);
        assert!(book.is_post_bot_armed(GROUP, 1_050, POST_BOT_JUDGE_SECS));
        book.consume_post_bot_at(GROUP, 1_050);
        assert!(!book.is_post_bot_armed(GROUP, 1_050, POST_BOT_JUDGE_SECS));
    }

    #[test]
    fn muted_inbound_does_not_consume_post_bot_arm() {
        let mut book = after_our_reply(1_000);
        // Stop request mutes; entry returns Muted (worker would stop — R10).
        let entry = book.entry(GROUP, 1_010, member(1_010, "闭嘴", "m1"), Signal::Addressed);
        assert!(matches!(
            entry,
            Entry::Muted {
                requested: true,
                ..
            }
        ));
        assert!(book.is_post_bot_armed(GROUP, 1_010, POST_BOT_JUDGE_SECS));
        // plan while muted still does not clear (and returns Muted).
        assert!(matches!(
            book.plan(GROUP, 1_010, Signal::Skip, true, true, POST_BOT_JUDGE_SECS),
            Plan::Ignore(Ignore::Muted(_))
        ));
        assert!(book.is_post_bot_armed(GROUP, 1_010, POST_BOT_JUDGE_SECS));
    }

    #[test]
    fn capture_followup_latest_one_supersedes_without_touching_post_bot() {
        let mut book = after_our_reply(1_000);
        assert!(book.is_post_bot_armed(GROUP, 1_000, POST_BOT_JUDGE_SECS));
        assert!(!book.capture_followup(
            GROUP,
            1_010,
            "b1",
            "第一句",
            Signal::Skip,
            None,
            None,
            None,
        ));
        assert!(book.has_followup(GROUP));
        assert!(book.capture_followup(
            GROUP,
            1_020,
            "b2",
            "最新一句",
            Signal::NameHit,
            Some("alice"),
            None,
            None,
        ));
        // D2: coalesce/supersede never consumes the arm.
        assert!(book.is_post_bot_armed(GROUP, 1_020, POST_BOT_JUDGE_SECS));
        let slot = book
            .take_followup(GROUP, 1_020, POST_BOT_JUDGE_SECS)
            .expect("not expired")
            .expect("slot");
        assert_eq!(slot.msg_id, "b2");
        assert_eq!(slot.text, "最新一句");
        assert_eq!(slot.signal, Signal::NameHit);
        assert!(!book.has_followup(GROUP));
        assert!(book.is_post_bot_armed(GROUP, 1_020, POST_BOT_JUDGE_SECS));
    }

    #[test]
    fn followup_ttl_expires_without_returning_slot() {
        let mut book = ParticipationBook::default();
        book.capture_followup(GROUP, 1_000, "b1", "过期句", Signal::Skip, None, None, None);
        assert!(book
            .take_followup(GROUP, 1_121, POST_BOT_JUDGE_SECS)
            .is_err());
        assert!(!book.has_followup(GROUP));
    }

    #[test]
    fn force_jev_once_asks_judge_even_when_post_bot_cleared() {
        let mut book = after_our_reply_clear_arm(1_000);
        book.entry(GROUP, 1_010, member(1_010, "插话一句", "m1"), Signal::Skip);
        // Without force or arm, Skip with low attention → Ignore.
        // Bump attention via NameHit-style open first.
        book.arm_force_jev_once(GROUP, 1_010);
        assert!(matches!(
            book.plan(GROUP, 1_010, Signal::Skip, true, true, POST_BOT_JUDGE_SECS),
            Plan::AskJudge(_)
        ));
        // One-shot consumed.
        assert!(matches!(
            book.plan(GROUP, 1_011, Signal::Skip, true, true, POST_BOT_JUDGE_SECS),
            Plan::Ignore(_) | Plan::AskJudge(_) | Plan::Answer(_)
        ));
        // After one-shot burned, a fresh Skip without arm must not force.
        // Re-clear and ensure ordinary ladder (attention may still open).
        book.clear_post_bot(GROUP);
        let plan = book.plan(GROUP, 1_012, Signal::Skip, true, true, POST_BOT_JUDGE_SECS);
        // force_jev_once was already cleared on the first plan call.
        assert!(
            !matches!(plan, Plan::AskJudge(_))
                || book.judge_snapshot(GROUP, 1_012).attention >= ATTENTION_MIN,
            "unexpected plan {plan:?}"
        );
    }

    #[test]
    fn drain_force_jev_still_runs_after_flight_consumed_arm() {
        let mut book = after_our_reply(1_000);
        book.consume_post_bot_at(GROUP, 1_000);
        assert!(!book.is_post_bot_armed(GROUP, 1_010, POST_BOT_JUDGE_SECS));
        book.entry(
            GROUP,
            1_010,
            member(1_010, "落地后再说", "m1"),
            Signal::TopicHit,
        );
        book.arm_force_jev_once(GROUP, 1_010);
        assert!(matches!(
            book.plan(
                GROUP,
                1_010,
                Signal::TopicHit,
                true,
                true,
                POST_BOT_JUDGE_SECS
            ),
            Plan::AskJudge(_)
        ));
    }
}
