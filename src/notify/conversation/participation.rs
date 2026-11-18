//! Whether the assistant should join a group conversation, and how much the
//! room is paying attention to it.
//!
//! One book owns the transcript, exact-identity continuation anchor and soft
//! activity/fatigue feedback. Worker owns attempt-based infrastructure limits.
//! A judgement is not a send: only `record_reply` applies social pressure and
//! opens a continuation. Late unsolicited verdicts reuse their original roll.

use std::collections::{HashMap, VecDeque};

use super::pipeline::{Purpose, Sampling};
pub(crate) use crate::notify::bot_control::MUTE_SECS;
use crate::notify::config::Talk;
use crate::notify::llm::decide::Hints;
use crate::notify::llm::memory::{
    ConsolidationCounts, ConsolidationWindow, CONSOLIDATION_COOLDOWN_SECS,
};
use crate::notify::llm::room::{LogLine, Quoted, RoomLog, Speaker, Transcript, TranscriptBudget};
use crate::notify::llm::Trigger;

/// Attention the room has for the assistant when nothing happened.
pub(crate) const ATTENTION_BASELINE: f32 = 0.15;
/// Attention above the baseline halves every four minutes.
pub(crate) const ATTENTION_HALF_LIFE_SECS: f32 = 240.0;
/// Fatigue halves every five minutes.
pub(crate) const FATIGUE_HALF_LIFE_SECS: f32 = 300.0;
const HEARD_WINDOW_SECS: u64 = 600;
const HEARD_CAP: usize = 600;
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
    pub(crate) fn addressed(self) -> bool {
        matches!(self, Self::Addressed | Self::ReplyToBot)
    }

    /// The trigger this signal answers as, when it answers at all.
    pub(crate) fn trigger(self) -> Option<Trigger> {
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
    /// Already observed, without a newly recognized @ or quote of this bot.
    Duplicate,
    /// The group asked the assistant to stop (or it still is muted).
    /// `requested` is true only for the line that asked.
    Muted { until: u64, requested: bool },
}

/// A reply the book allows, and the trigger it answers as.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Answer {
    pub(crate) trigger: Trigger,
    pub(crate) purpose: Purpose,
}

/// Why a line is not answered.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Ignore {
    /// The automatic door is off (or no line was recorded at all).
    Disabled,
    /// The group is muted until the given second.
    Muted(u64),
    /// This ordinary line did not pass sampling.
    Sampled(f32),
    /// The judge is off and no cheap door opened.
    JudgeOff,
    /// The sticker streak is already being answered.
    Sticker,
}

/// Inputs to one participation decision. Wake switches only select no-Jev doors.
pub(crate) struct Gate {
    pub(crate) auto: bool,
    pub(crate) judge_ready: bool,
    pub(crate) post_bot_ttl: u64,
    pub(crate) talk: Talk,
    pub(crate) hints: Hints,
    pub(crate) roll: f32,
}

#[cfg(test)]
impl Gate {
    pub(crate) fn test(auto: bool, judge_ready: bool, post_bot_ttl: u64) -> Self {
        Self {
            auto,
            judge_ready,
            post_bot_ttl,
            talk: Talk::default(),
            hints: Hints::default(),
            roll: 0.0,
        }
    }
}

pub(crate) fn draw_sample() -> f32 {
    let mut bytes = [0u8; 4];
    if getrandom::fill(&mut bytes).is_err() {
        return 1.0;
    }
    (u32::from_le_bytes(bytes) >> 8) as f32 / 16_777_216.0
}

/// Continuous social consideration. The paid judge limit does not change it.
fn sample(informative: bool, rate: usize, fatigue: f32, talk: Talk) -> f32 {
    let willingness = f32::from(talk.value()) / 100.0;
    let opportunity = if informative {
        1.0 - (1.0 - willingness).powi(2)
    } else {
        willingness
    };
    let activity = (120.0 / rate.max(1) as f32).min(1.0);
    (opportunity * activity * (1.0 - fatigue.clamp(0.0, 1.0)).powi(2)).clamp(0.0, 1.0)
}

/// What the worker should do with an unaddressed line.
#[derive(Clone, Debug)]
pub(crate) enum Plan {
    Ignore(Ignore),
    AskJudge(JudgeSnapshot),
    Answer(Answer),
}

/// Everything the judge is allowed to see about a group, plus the shape of
/// the conversation it is judging. Raw openids are never part of it.
#[derive(Clone, Debug)]
pub(crate) struct JudgeSnapshot {
    pub(crate) now: u64,
    pub(crate) log: Vec<LogLine>,
    pub(crate) ours: Option<String>,
    pub(crate) ours_age_secs: Option<u64>,
    pub(crate) attention: f32,
    pub(crate) fatigue: f32,
    pub(crate) unasked_streak: u32,
    pub(crate) recent_share: f32,
    pub(crate) sampled_p: f32,
    pub(crate) sampling: Sampling,
    pub(crate) trigger: Trigger,
    pub(crate) followup: bool,
    pub(crate) hints: Hints,
}

/// Attention and fatigue in one value, because they always move together: a
/// line that lifts one is the same line that will later drain the other.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Attention {
    pub(crate) level: f32,
    pub(crate) fatigue: f32,
    pub(crate) updated_at: u64,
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

/// Five pipeline layers the gate UI maps 1:1 (B-D1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProcessStage {
    Hard,
    Wake,
    Rate,
    Jev,
    Reply,
}

impl ProcessStage {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Hard => "hard",
            Self::Wake => "wake",
            Self::Rate => "rate",
            Self::Jev => "jev",
            Self::Reply => "reply",
        }
    }

    fn all() -> [Self; 5] {
        [Self::Hard, Self::Wake, Self::Rate, Self::Jev, Self::Reply]
    }
}

/// Live activity inside the current stage (B-D1). Missing → panel shows「处理中」.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProcessActivity {
    Checking,
    Judging,
    Generating,
    Sending,
    Terminal,
}

impl ProcessActivity {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Checking => "checking",
            Self::Judging => "judging",
            Self::Generating => "generating",
            Self::Sending => "sending",
            Self::Terminal => "terminal",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PathStatus {
    Passed,
    Skipped,
    Active,
    Pending,
    Failed,
}

impl PathStatus {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Skipped => "skipped",
            Self::Active => "active",
            Self::Pending => "pending",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PathStep {
    pub(crate) stage: ProcessStage,
    pub(crate) status: PathStatus,
}

/// Observation handle for the gate strip. Never carries openid / raw message.
#[derive(Clone, Debug)]
pub(crate) struct ProcessTrace {
    pub(crate) trace_id: String,
    pub(crate) revision: u64,
    pub(crate) stage: ProcessStage,
    pub(crate) activity: ProcessActivity,
    pub(crate) path: Vec<PathStep>,
    pub(crate) stage_started_at: u64,
    pub(crate) updated_at: u64,
    pub(crate) finished_at: Option<u64>,
}

fn new_trace_id() -> String {
    let mut bytes = [0u8; 8];
    let _ = getrandom::fill(&mut bytes);
    format!(
        "t{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    )
}

fn addressed_skip(trigger: Option<Trigger>) -> bool {
    matches!(trigger, Some(Trigger::Mention) | Some(Trigger::ReplyToBot))
}

fn infer_process(
    outcome: DecisionOutcome,
    trigger: Option<Trigger>,
    judged: bool,
) -> (ProcessStage, ProcessActivity, Vec<PathStep>) {
    let skip_mid = addressed_skip(trigger);
    let (stage, activity, failed) = match outcome {
        DecisionOutcome::Pending => {
            if judged || matches!(trigger, Some(Trigger::Judged)) {
                (ProcessStage::Jev, ProcessActivity::Judging, None)
            } else if skip_mid {
                (ProcessStage::Reply, ProcessActivity::Generating, None)
            } else {
                (ProcessStage::Wake, ProcessActivity::Checking, None)
            }
        }
        DecisionOutcome::Sent => (ProcessStage::Reply, ProcessActivity::Terminal, None),
        DecisionOutcome::Dropped(reason) => {
            let layer = super::pipeline::Reason::from_id(reason)
                .map(|r| r.layer())
                .unwrap_or(super::pipeline::Layer::Reply);
            let stage = match layer {
                super::pipeline::Layer::Hard => ProcessStage::Hard,
                super::pipeline::Layer::Wake => ProcessStage::Wake,
                super::pipeline::Layer::Rate => ProcessStage::Rate,
                super::pipeline::Layer::Jev => ProcessStage::Jev,
                super::pipeline::Layer::Reply => ProcessStage::Reply,
            };
            (stage, ProcessActivity::Terminal, Some(stage))
        }
    };
    let path = ProcessStage::all()
        .into_iter()
        .map(|step| {
            let status = if Some(step) == failed {
                PathStatus::Failed
            } else if step == stage && activity != ProcessActivity::Terminal {
                PathStatus::Active
            } else if stage_ord(step) < stage_ord(stage) {
                if skip_mid
                    && matches!(
                        step,
                        ProcessStage::Wake | ProcessStage::Rate | ProcessStage::Jev
                    )
                {
                    PathStatus::Skipped
                } else {
                    PathStatus::Passed
                }
            } else if step == stage && activity == ProcessActivity::Terminal && failed.is_none() {
                PathStatus::Passed
            } else if stage_ord(step) > stage_ord(stage) {
                PathStatus::Pending
            } else {
                PathStatus::Passed
            };
            PathStep {
                stage: step,
                status,
            }
        })
        .collect();
    (stage, activity, path)
}

fn stage_ord(stage: ProcessStage) -> u8 {
    match stage {
        ProcessStage::Hard => 0,
        ProcessStage::Wake => 1,
        ProcessStage::Rate => 2,
        ProcessStage::Jev => 3,
        ProcessStage::Reply => 4,
    }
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
    pub(crate) sampled_permille: Option<u32>,
    pub(crate) purpose: Option<Purpose>,
    pub(crate) willingness: Option<u8>,
    pub(crate) density_suppressed: bool,
    pub(crate) next_at: Option<u64>,
    pub(crate) intent: Option<String>,
    pub(crate) outcome: DecisionOutcome,
    /// True when this row is the post-bot armed next (Jev force / decline flag).
    /// Decline reuses `judge_no` + this flag (Designer Q4) — no `post_bot_decline`.
    pub(crate) post_bot_next: bool,
    /// True when this row is an in-flight follow-up (coalesce / drain Force-Jev).
    /// Q3: reuse `post_bot_jev` / `judge_*` ids + this flag — no `inflight_force_jev`.
    pub(crate) inflight_followup: bool,
    /// Live gate process (optional for legacy rows → panel「处理中」).
    pub(crate) process: Option<ProcessTrace>,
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
    pub(crate) memory_status: MemoryStatus,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct MemoryStatus {
    pub(crate) at: u64,
    pub(crate) outcome: Option<&'static str>,
    pub(crate) counts: ConsolidationCounts,
    pub(crate) pending: u64,
}

#[derive(Debug, Default)]
struct ConsolidationClock {
    seen: u64,
    processed: u64,
    last_member_at: u64,
    inflight: bool,
    attempted_at: u64,
    next_at: u64,
    status: MemoryStatus,
}

struct Identity {
    openid: Option<String>,
}

#[derive(Default)]
struct Identities(HashMap<String, Identity>);

impl std::fmt::Debug for Identities {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identities")
            .field("entries", &self.0.len())
            .finish()
    }
}

impl Identities {
    fn record(&mut self, line: &LogLine, author: Option<&str>) {
        let Some(author) = author.filter(|value| !value.is_empty()) else {
            return;
        };
        self.0
            .entry(line.msg_id.clone())
            .and_modify(|held| {
                if held.openid.as_deref() != Some(author) {
                    held.openid = None;
                }
            })
            .or_insert_with(|| Identity {
                openid: Some(author.into()),
            });
    }

    fn eligible(&self, log: &[LogLine]) -> std::collections::BTreeMap<String, String> {
        let mut resolved = HashMap::<u16, Option<String>>::new();
        for line in log {
            let Speaker::Member(tag) = line.speaker else {
                continue;
            };
            if tag == 0 {
                continue;
            }
            let Some(identity) = self.0.get(&line.msg_id) else {
                continue;
            };
            resolved
                .entry(tag)
                .and_modify(|held| {
                    if *held != identity.openid {
                        *held = None;
                    }
                })
                .or_insert_with(|| identity.openid.clone());
        }
        resolved
            .into_iter()
            .filter_map(|(tag, openid)| openid.map(|openid| (Speaker::Member(tag).label(), openid)))
            .collect()
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct BookView {
    pub(crate) groups: Vec<GroupView>,
    pub(crate) decisions: Vec<Decision>,
}

/// Latest-one follow-up captured while J-flight or R-flight was busy.
#[derive(Clone)]
pub(crate) struct InflightFollowup {
    pub(crate) msg_id: String,
    pub(crate) text: String,
    pub(crate) rich: Option<std::sync::Arc<crate::notify::qq::rich_message::RichContent>>,
    pub(crate) signal: Signal,
    pub(crate) author: Option<String>,
    pub(crate) attachment_content_type: Option<String>,
    pub(crate) attachment_url: Option<String>,
    pub(crate) image: Option<crate::notify::llm::visual::Source>,
    pub(crate) captured_at: u64,
}

impl std::fmt::Debug for InflightFollowup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InflightFollowup")
            .field("signal", &self.signal)
            .field("image", &self.image.is_some())
            .field("captured_at", &self.captured_at)
            .finish_non_exhaustive()
    }
}

/// One image association, including the one human turn allowed to use it.
/// Handles and text are private runtime data, even in panic diagnostics.
struct RecentImage {
    handle: String,
    turn: String,
    source: crate::notify::llm::visual::Source,
    at: u64,
    may_follow: bool,
}

impl std::fmt::Debug for RecentImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RecentImage([redacted])")
    }
}

#[derive(Debug)]
struct Continuation {
    source_msg: String,
    replied_at: u64,
}

#[derive(Debug)]
pub(crate) struct GroupState {
    log: RoomLog,
    attention: Attention,
    mute_until: u64,
    sticker_streak: u32,
    unasked_streak: u32,
    last_reply_at: Option<u64>,
    continuation: Option<Continuation>,
    heard: VecDeque<u64>,
    identities: Identities,
    consolidation: ConsolidationClock,
    learning_input: crate::notify::llm::learner::input::Buffer,
    learning_binding: Option<String>,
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
    recent_image: Option<RecentImage>,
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
            continuation: None,
            heard: VecDeque::new(),
            identities: Identities::default(),
            consolidation: ConsolidationClock::default(),
            learning_input: Default::default(),
            learning_binding: None,
            metrics: GroupMetrics::default(),
            post_bot_next: false,
            post_bot_armed_at: 0,
            judge_inflight: false,
            inflight_followup: None,
            force_jev_once: false,
            recent_image: None,
        }
    }
}

/// The per-group social state. The worker holds it behind one `Arc<Mutex<…>>`
/// and never inside the struct, so the lock is taken once per event.
///
/// The type is crate-visible because `Worker` exposes the handle at
/// `pub(crate)` (crate::notify); the methods stay worker-private.
#[derive(Debug, Default)]
pub(crate) struct ParticipationBook {
    groups: HashMap<String, GroupState>,
    decisions: VecDeque<Decision>,
}

impl ParticipationBook {
    /// Only restrictive social state survives takeover. Transcript, attention,
    /// speaker identities and conversation arms remain local to this process.
    /// Bounded heard timestamps preserve the sampling density after takeover.
    pub(crate) fn control(&self, group: &str, now: u64) -> crate::notify::bot_control::Social {
        let Some(state) = self.groups.get(group) else {
            return Default::default();
        };
        let mut attention = state.attention;
        attention.decay(now);
        crate::notify::bot_control::Social {
            mute_until: state.mute_until,
            heard: state
                .heard
                .iter()
                .copied()
                .filter(|at| *at <= now && now.saturating_sub(*at) < HEARD_WINDOW_SECS)
                .collect(),
            last_reply_at: state.last_reply_at,
            fatigue: attention.fatigue,
            fatigue_at: now,
            sticker_streak: state.sticker_streak,
            unasked_streak: state.unasked_streak,
        }
    }

    pub(crate) fn restore_control(
        &mut self,
        group: &str,
        control: &crate::notify::bot_control::Social,
        now: u64,
    ) {
        let mut held = self.control(group, now);
        crate::notify::bot_control::merge_social(&mut held, control, now);
        let state = self
            .groups
            .entry(group.into())
            .or_insert_with(|| GroupState::new(now));
        state.mute_until = held.mute_until;
        state.heard = held.heard.into();
        state.last_reply_at = held.last_reply_at;
        state.attention.decay(now);
        state.attention.fatigue = held.fatigue;
        state.sticker_streak = held.sticker_streak;
        state.unasked_streak = held.unasked_streak;
    }

    /// Conversation-triggered futures and one-shot arms never survive a QQ
    /// owner change. Durable controls are retained and copied separately.
    pub(crate) fn retire_owner(&mut self) {
        for state in self.groups.values_mut() {
            state.post_bot_next = false;
            state.post_bot_armed_at = 0;
            state.judge_inflight = false;
            state.inflight_followup = None;
            state.force_jev_once = false;
            state.recent_image = None;
            state.continuation = None;
        }
    }
    pub(crate) fn clear_continuations(&mut self) {
        for state in self.groups.values_mut() {
            state.continuation = None;
            clear_post_bot(state);
            state.inflight_followup = None;
            state.force_jev_once = false;
        }
    }

    /// Observe only a human message, before entry_from inserts its log line.
    /// No bytes are fetched here. RoomLog's existing message identities make
    /// duplicate gateway deliveries incapable of consuming/resetting the slot.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn observe_image(
        &mut self,
        group: &str,
        msg_id: &str,
        text: &str,
        attachment: Option<&crate::notify::qq::gateway::Attachment>,
        quote: Option<&crate::notify::qq::gateway::Quote>,
        now: u64,
    ) {
        use crate::notify::llm::visual::Source;
        use crate::notify::stickers::understand::SourceKind;
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        if !msg_id.is_empty() && state.log.lines().any(|line| line.msg_id == msg_id) {
            return;
        }
        let previous = state
            .recent_image
            .take()
            .filter(|image| now.saturating_sub(image.at) <= 120);
        let current = attachment.filter(|image| image.is_image());
        let selected = if let Some(image) = current {
            Some((
                msg_id.to_string(),
                Source::new(image, SourceKind::Current, text),
                now,
                true,
            ))
        } else if let Some(quote) = quote {
            // An embedded attachment belongs to that quoted element. Multiple
            // contradictory handles cannot be guessed into one identity.
            match quote.ids.as_slice() {
                [id] if !id.trim().is_empty() => {
                    let known = previous.as_ref().filter(|image| image.handle == *id);
                    let image = quote
                        .attachment
                        .as_ref()
                        .filter(|a| a.is_image())
                        .or_else(|| known.map(|image| &image.source.attachment));
                    let text = if quote.content.trim().is_empty() {
                        known.map_or("", |image| image.source.provenance.text.as_str())
                    } else {
                        &quote.content
                    };
                    image.map(|image| {
                        (
                            id.clone(),
                            Source::new(image, SourceKind::Quote, text),
                            now,
                            false,
                        )
                    })
                }
                _ => None,
            }
        } else {
            previous.filter(|image| image.may_follow).map(|mut image| {
                image.source.provenance.kind = SourceKind::Previous;
                (image.handle, image.source, image.at, false)
            })
        };
        state.recent_image = selected.map(|(handle, source, at, may_follow)| RecentImage {
            handle,
            turn: msg_id.to_string(),
            source,
            at,
            may_follow,
        });
    }

    pub(crate) fn image_for(
        &self,
        group: &str,
        msg_id: &str,
    ) -> Option<crate::notify::llm::visual::Source> {
        let image = self.groups.get(group)?.recent_image.as_ref()?;
        (image.turn == msg_id).then(|| image.source.clone())
    }

    pub(crate) fn retain_images(&mut self, mut allowed: impl FnMut(&str) -> bool) {
        for (group, state) in &mut self.groups {
            if !allowed(group) {
                state.continuation = None;
                clear_post_bot(state);
                state.inflight_followup = None;
                state.recent_image = None;
                if let Some(followup) = &mut state.inflight_followup {
                    followup.image = None;
                }
            }
        }
    }

    /// Observe one message addressed to or seen by the assistant, and say
    /// whether the group is taking part at all.
    #[cfg(test)]
    pub(crate) fn entry(&mut self, group: &str, now: u64, line: LogLine, signal: Signal) -> Entry {
        self.entry_from(group, now, line, signal, None)
    }

    pub(crate) fn entry_from(
        &mut self,
        group: &str,
        now: u64,
        mut line: LogLine,
        signal: Signal,
        author: Option<&str>,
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
        let existing = state
            .log
            .lines()
            .find(|held| !line.msg_id.is_empty() && held.msg_id == line.msg_id);
        let had_stop = existing.is_some_and(|held| held.stop);
        // QQ may deliver the ordinary sighting before its official @ event.
        // That stronger recipient evidence is the only duplicate that may
        // enter admission again; a declined/failed judge is not a new message.
        let newly_addressed = signal.addressed() && existing.is_some_and(|held| !held.addressed);
        // A muted group is being observed, not courted: its `@`s still enter
        // the transcript, but they must not refill the attention the stop
        // request emptied. Expiry is checked here so the first line after the
        // mute counts normally.
        let already_muted = muted_until(state, now).is_some();
        state.identities.record(&line, author);
        state.learning_input.push(line.clone(), now);
        let inserted = state.log.push(line);
        state
            .identities
            .0
            .retain(|id, _| state.log.lines().any(|line| &line.msg_id == id));
        if inserted {
            state.metrics.messages = state.metrics.messages.saturating_add(1);
            prune(&mut state.heard, now, HEARD_WINDOW_SECS);
            state.heard.push_back(now);
            while state.heard.len() > HEARD_CAP {
                state.heard.pop_front();
            }
            state.consolidation.last_member_at = now;
            if !sticker {
                state.consolidation.seen = state.consolidation.seen.saturating_add(1);
            }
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
            state.continuation = None;
            clear_post_bot(state);
            state.inflight_followup = None;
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
            None if !inserted && !newly_addressed => Entry::Duplicate,
            None => Entry::Proceed,
        }
    }

    /// The bot posted an automated go-live notice. It enters the transcript
    /// (so memory recall and the judge can see what the group was told) but it
    /// is not a reply and applies no reply-density feedback.
    pub(crate) fn note_notice(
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
        let line = LogLine::notice(now, text, msg_id);
        state.learning_input.push(line.clone(), now);
        state.log.push(line);
        arm_post_bot(state, now);
    }

    /// Another bot spoke in the group: it belongs in the transcript the judge
    /// reads, but it is not evidence about this group's attention to us.
    pub(crate) fn observe_other_bot(&mut self, group: &str, now: u64, line: LogLine) {
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        state.attention.decay(now);
        state.learning_input.push(line.clone(), now);
        state.log.push(line);
    }

    /// Decide what an already-recorded line may do next.
    ///
    /// Explicit addresses answer directly. Implicit conversation cues bypass
    /// sampling only until Jev determines their actual recipient.
    pub(crate) fn plan(&mut self, group: &str, now: u64, signal: Signal, gate: Gate) -> Plan {
        let ttl = clamp_post_bot_judge_secs(gate.post_bot_ttl);
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        state.attention.decay(now);
        if let Some(until) = muted_until(state, now) {
            return Plan::Ignore(Ignore::Muted(until));
        }
        expire_post_bot(state, now, ttl);
        expire_continuation(state, now, ttl);
        let Some(line) = state.log.last() else {
            return Plan::Ignore(Ignore::Disabled);
        };
        if signal.addressed() {
            let Some(trigger) = signal.trigger() else {
                return Plan::Ignore(Ignore::Disabled);
            };
            clear_post_bot(state);
            return Plan::Answer(Answer {
                trigger,
                purpose: Purpose::Conversation,
            });
        }
        if line.sticker && state.sticker_streak > 1 {
            return Plan::Ignore(Ignore::Sticker);
        }
        if !gate.auto {
            state.continuation = None;
            return Plan::Ignore(Ignore::Disabled);
        }
        let continuing = continue_ready(state, line);
        if same_continuing_person(state, &line.msg_id)
            && line.quote.as_ref().is_some_and(|quote| !quote.ours)
            && signal != Signal::NameHit
            && !gate.hints.named
        {
            state.continuation = None;
        }
        let forced = state.post_bot_next || state.force_jev_once;
        state.force_jev_once = false;
        let warm = forced || gate.hints.named || signal == Signal::NameHit || continuing;
        let trigger = match signal {
            Signal::NameHit => Some(Trigger::NameHit),
            Signal::TopicHit => Some(Trigger::TopicHit),
            Signal::Chance => Some(Trigger::Chance),
            _ if continuing => Some(Trigger::Continue),
            _ => None,
        };
        if !gate.judge_ready && trigger.is_none() {
            return Plan::Ignore(Ignore::JudgeOff);
        }
        let informative = gate.hints.topic
            || gate.hints.question
            || !gate.hints.memes.is_empty()
            || signal == Signal::TopicHit;
        let p = sample(
            informative,
            recent(&state.heard, now, HEARD_WINDOW_SECS) * 6,
            state.attention.fatigue,
            gate.talk,
        );
        if (!gate.judge_ready || !warm) && (!gate.roll.is_finite() || gate.roll >= p) {
            return Plan::Ignore(Ignore::Sampled(p));
        }
        if gate.judge_ready {
            let mut view = snapshot(state, now);
            view.sampled_p = p;
            view.sampling = Sampling {
                roll: gate.roll,
                probability: p,
                informative,
            };
            view.trigger = trigger.unwrap_or(Trigger::Judged);
            view.followup = forced || continuing;
            view.hints = gate.hints;
            return Plan::AskJudge(view);
        }
        match trigger {
            Some(trigger) => Plan::Answer(Answer {
                trigger,
                purpose: Purpose::Interjection,
            }),
            None => Plan::Ignore(Ignore::JudgeOff),
        }
    }

    /// A late interjection must still pass the original roll under the stricter
    /// of its captured/current social state. A confirmed conversation bypasses it.
    pub(crate) fn can_answer_judged(
        &mut self,
        group: &str,
        now: u64,
        talk: Talk,
        purpose: Purpose,
        sampling: Option<Sampling>,
    ) -> Result<Answer, Ignore> {
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        state.attention.decay(now);
        if let Some(until) = muted_until(state, now) {
            return Err(Ignore::Muted(until));
        }
        if purpose == Purpose::Interjection {
            let Some(saved) = sampling else {
                return Err(Ignore::Sampled(0.0));
            };
            let current = sample(
                saved.informative,
                recent(&state.heard, now, HEARD_WINDOW_SECS) * 6,
                state.attention.fatigue,
                talk,
            );
            let p = saved.probability.min(current);
            if !saved.roll.is_finite() || saved.roll >= p {
                return Err(Ignore::Sampled(p));
            }
        }
        Ok(Answer {
            trigger: Trigger::Judged,
            purpose,
        })
    }

    /// A semantic no/third-party answer ends only the anchored person's exchange.
    /// Failed judges never call this method, so their original TTL remains intact.
    pub(crate) fn judged_recipient(
        &mut self,
        group: &str,
        msg_id: &str,
        judged_at: u64,
        speak: bool,
        purpose: Purpose,
    ) {
        let Some(state) = self.groups.get_mut(group) else {
            return;
        };
        if (!speak || purpose != Purpose::Conversation)
            && state
                .continuation
                .as_ref()
                .is_some_and(|anchor| anchor.replied_at <= judged_at)
            && same_continuing_person(state, msg_id)
        {
            state.continuation = None;
        }
    }

    /// A reply really reached the group. `text` is what the group saw, so the
    /// judge's transcript contains the same line its own prompt produced.
    #[cfg(test)]
    pub(crate) fn note_sent(&mut self, group: &str, now: u64, trigger: Trigger, text: &str) {
        let source = self
            .groups
            .get(group)
            .and_then(|state| {
                state
                    .log
                    .lines()
                    .filter(|line| matches!(line.speaker, Speaker::Member(_)))
                    .last()
            })
            .map(|line| line.msg_id.clone())
            .unwrap_or_default();
        self.record_reply(
            group,
            now,
            trigger,
            Purpose::for_trigger(trigger),
            &source,
            text,
        );
    }

    pub(crate) fn record_reply(
        &mut self,
        group: &str,
        now: u64,
        trigger: Trigger,
        purpose: Purpose,
        source_msg: &str,
        text: &str,
    ) {
        let msg_id = format!(
            "bot:{now}:{}",
            self.groups.get(group).map_or(0, |state| state.log.len())
        );
        self.observe_reply(
            group, now, trigger, purpose, source_msg, text, &msg_id, true,
        );
    }

    /// Bili records the exact observed fragment ID. Only the first fragment
    /// applies the social cost of its logical reply.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn observe_reply(
        &mut self,
        group: &str,
        now: u64,
        trigger: Trigger,
        purpose: Purpose,
        source_msg: &str,
        text: &str,
        msg_id: &str,
        charge: bool,
    ) {
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        state.attention.decay(now);
        if charge {
            state.attention.pay();
        }
        // A synthetic id keeps this line from ever being merged into a member
        // line that happened to share a message id.
        let line = LogLine::bot(now, text, msg_id);
        state.learning_input.push(line.clone(), now);
        state.log.push(line);
        state.last_reply_at = Some(now);
        if !charge {
            return;
        }
        if purpose == Purpose::Interjection {
            state.unasked_streak = state.unasked_streak.saturating_add(1);
        } else {
            state.unasked_streak = 0;
        }
        state.metrics.replies = state.metrics.replies.saturating_add(1);
        if matches!(trigger, Trigger::Continue) {
            state.metrics.continues = state.metrics.continues.saturating_add(1);
        }
        state.continuation = state
            .identities
            .0
            .get(source_msg)
            .and_then(|identity| identity.openid.as_ref())
            .map(|_| Continuation {
                source_msg: source_msg.into(),
                replied_at: now,
            });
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
    pub(crate) fn is_post_bot_armed(&mut self, group: &str, now: u64, ttl: u64) -> bool {
        let Some(state) = self.groups.get_mut(group) else {
            return false;
        };
        expire_post_bot(state, now, ttl);
        state.post_bot_next
    }

    /// Snapshot of `post_bot_armed_at` when armed (for match-on-consume).
    pub(crate) fn post_bot_armed_at(&self, group: &str) -> Option<u64> {
        self.groups.get(group).and_then(|state| {
            if state.post_bot_next {
                Some(state.post_bot_armed_at)
            } else {
                None
            }
        })
    }

    /// Clear an expired arm. Returns true when an arm was cleared this call.
    pub(crate) fn expire_post_bot(&mut self, group: &str, now: u64, ttl: u64) -> bool {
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
    pub(crate) fn consume_post_bot_at(&mut self, group: &str, armed_at: u64) {
        if let Some(state) = self.groups.get_mut(group) {
            if state.post_bot_next && state.post_bot_armed_at == armed_at {
                clear_post_bot(state);
            }
        }
    }

    /// Unconditionally clear the arm (D3 Answer, or tests).
    #[cfg(test)]
    pub(crate) fn clear_post_bot(&mut self, group: &str) {
        if let Some(state) = self.groups.get_mut(group) {
            clear_post_bot(state);
        }
    }

    /// Mark that a PendingJudge / spawn_judge is in flight for this group.
    pub(crate) fn set_judge_inflight(&mut self, group: &str, now: u64, inflight: bool) {
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        state.judge_inflight = inflight;
    }

    /// Whether a judge task is still open for this conversation.
    pub(crate) fn judge_inflight(&self, group: &str) -> bool {
        self.groups
            .get(group)
            .is_some_and(|state| state.judge_inflight)
    }

    /// Capture (or supersede) the latest-one follow-up slot.
    ///
    /// Returns `true` when an older slot was replaced (`inflight_supersede`).
    /// Never touches `post_bot_next` (D2).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn capture_followup(
        &mut self,
        group: &str,
        now: u64,
        msg_id: &str,
        text: &str,
        signal: Signal,
        author: Option<&str>,
        attachment_content_type: Option<&str>,
        attachment_url: Option<&str>,
        image: Option<crate::notify::llm::visual::Source>,
        rich: Option<&std::sync::Arc<crate::notify::qq::rich_message::RichContent>>,
    ) -> bool {
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        let supersede = state.inflight_followup.is_some();
        state.inflight_followup = Some(InflightFollowup {
            msg_id: msg_id.to_string(),
            text: text.to_string(),
            rich: rich.cloned(),
            signal,
            author: author.map(str::to_string),
            attachment_content_type: attachment_content_type.map(str::to_string),
            attachment_url: attachment_url.map(str::to_string),
            image: image.or_else(|| {
                state
                    .recent_image
                    .as_ref()
                    .filter(|image| image.turn == msg_id)
                    .map(|image| image.source.clone())
            }),
            captured_at: now,
        });
        supersede
    }

    /// Take the follow-up slot for drain. Expired slots are cleared with no
    /// return value (`inflight_expired` is the caller's reason to log).
    ///
    /// `ttl` reuses `post_bot_judge_secs` (Q2).
    pub(crate) fn take_followup(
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
    pub(crate) fn arm_force_jev_once(&mut self, group: &str, now: u64) {
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        state.force_jev_once = true;
    }

    /// Whether a follow-up slot is currently held (tests / panel).
    #[cfg(test)]
    pub(crate) fn has_followup(&self, group: &str) -> bool {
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
            let (stage, activity, path) = infer_process(row.outcome, row.trigger, row.judged);
            match row.process.as_mut() {
                Some(process) => {
                    let stage_changed = process.stage != stage;
                    process.revision = process.revision.saturating_add(1);
                    process.stage = stage;
                    process.activity = activity;
                    process.path = path;
                    process.updated_at = now;
                    if stage_changed {
                        process.stage_started_at = now;
                    }
                    if activity == ProcessActivity::Terminal {
                        process.finished_at = Some(now);
                    }
                }
                None => {
                    row.process = Some(ProcessTrace {
                        trace_id: new_trace_id(),
                        revision: 1,
                        stage,
                        activity,
                        path,
                        stage_started_at: now,
                        updated_at: now,
                        finished_at: (activity == ProcessActivity::Terminal).then_some(now),
                    });
                }
            }
            return;
        }
        let (stage, activity, path) = infer_process(outcome, trigger, judged);
        self.decisions.push_back(Decision {
            group: group.to_string(),
            msg_id: msg_id.to_string(),
            at: now,
            trigger,
            judged,
            probability,
            sampled_permille: None,
            purpose: trigger
                .filter(|trigger| matches!(trigger, Trigger::Mention | Trigger::ReplyToBot))
                .map(Purpose::for_trigger),
            willingness: None,
            density_suppressed: false,
            next_at: None,
            intent: intent.map(str::to_string),
            outcome,
            post_bot_next,
            inflight_followup,
            process: Some(ProcessTrace {
                trace_id: new_trace_id(),
                revision: 1,
                stage,
                activity,
                path,
                stage_started_at: now,
                updated_at: now,
                finished_at: (activity == ProcessActivity::Terminal).then_some(now),
            }),
        });
        while self.decisions.len() > DECISION_RING {
            self.decisions.pop_front();
        }
    }

    /// Refine live activity without changing Outcome (generate → send).
    pub(crate) fn note_activity(
        &mut self,
        group: &str,
        now: u64,
        msg_id: &str,
        stage: ProcessStage,
        activity: ProcessActivity,
    ) {
        let Some(row) = self
            .decisions
            .iter_mut()
            .find(|row| row.group == group && row.msg_id == msg_id)
        else {
            return;
        };
        let trigger = row.trigger;
        let judged = row.judged;
        let (_, _, mut path) = infer_process(row.outcome, trigger, judged);
        for step in &mut path {
            if step.stage == stage && activity != ProcessActivity::Terminal {
                step.status = PathStatus::Active;
            } else if stage_ord(step.stage) < stage_ord(stage) && step.status == PathStatus::Pending
            {
                step.status = PathStatus::Passed;
            }
        }
        match row.process.as_mut() {
            Some(process) => {
                let stage_changed = process.stage != stage;
                process.revision = process.revision.saturating_add(1);
                process.stage = stage;
                process.activity = activity;
                process.path = path;
                process.updated_at = now;
                if stage_changed {
                    process.stage_started_at = now;
                }
                if activity == ProcessActivity::Terminal {
                    process.finished_at = Some(now);
                }
            }
            None => {
                row.process = Some(ProcessTrace {
                    trace_id: new_trace_id(),
                    revision: 1,
                    stage,
                    activity,
                    path,
                    stage_started_at: now,
                    updated_at: now,
                    finished_at: (activity == ProcessActivity::Terminal).then_some(now),
                });
            }
        }
    }

    pub(crate) fn note_sampled(&mut self, group: &str, msg_id: &str, p: f32) {
        if let Some(row) = self
            .decisions
            .iter_mut()
            .find(|row| row.group == group && row.msg_id == msg_id)
        {
            row.sampled_permille = Some((p.clamp(0.0, 1.0) * 1000.0).round() as u32);
        }
    }

    pub(crate) fn note_policy(
        &mut self,
        group: &str,
        msg_id: &str,
        purpose: Option<Purpose>,
        willingness: u8,
        next_at: Option<u64>,
    ) {
        let density = self
            .groups
            .get(group)
            .is_some_and(|state| state.attention.fatigue > 0.0 || state.heard.len() > 20);
        if let Some(row) = self
            .decisions
            .iter_mut()
            .find(|row| row.group == group && row.msg_id == msg_id)
        {
            if purpose.is_some() {
                row.purpose = purpose;
            }
            row.willingness = Some(willingness);
            row.density_suppressed = density;
            if next_at.is_some() {
                row.next_at = next_at;
            }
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
                memory_status: MemoryStatus {
                    at: if state.consolidation.inflight {
                        state.consolidation.attempted_at
                    } else {
                        state.consolidation.status.at
                    },
                    outcome: if state.consolidation.inflight {
                        Some("running")
                    } else {
                        state.consolidation.status.outcome
                    },
                    pending: state.learning_input.pending() as u64,
                    ..state.consolidation.status.clone()
                },
            })
            .collect();
        let decisions = self.decisions.iter().rev().cloned().collect();
        BookView { groups, decisions }
    }

    pub(crate) fn consolidating(&self) -> usize {
        self.groups
            .values()
            .filter(|state| state.consolidation.inflight)
            .count()
    }

    pub(crate) fn retain_learning(&mut self, mut allowed: impl FnMut(&str) -> bool) {
        for (group, state) in &mut self.groups {
            if !allowed(group) {
                state.learning_input = Default::default();
                state.learning_binding = Some(String::new());
                state.consolidation = Default::default();
            }
        }
    }

    pub(crate) fn bind_learning(&mut self, group: &str, binding: Option<String>, now: u64) {
        let state = self
            .groups
            .entry(group.to_owned())
            .or_insert_with(|| GroupState::new(now));
        let binding = binding.unwrap_or_default();
        if state
            .learning_binding
            .as_ref()
            .is_some_and(|old| old != &binding)
        {
            state.learning_input = Default::default();
            state.consolidation = Default::default();
        }
        state.learning_binding = Some(binding);
    }

    pub(crate) fn take_consolidation(
        &mut self,
        group: &str,
        now: u64,
    ) -> Option<ConsolidationWindow> {
        let state = self.groups.get_mut(group)?;
        let clock = &state.consolidation;
        if clock.inflight || now < clock.next_at {
            return None;
        }
        let log = state.learning_input.seal(now)?;
        let context = state.learning_input.context(&log);
        let speakers = state.identities.eligible(&log);
        state.consolidation.inflight = true;
        state.consolidation.attempted_at = now;
        Some(ConsolidationWindow {
            now,
            log,
            context,
            speakers,
            captured: state.consolidation.seen,
            received: state.learning_input.pending() as u64 + state.learning_input.dropped,
            dropped: state.learning_input.dropped,
            input_binding: state.learning_binding.clone(),
            consumed: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            admitted: Default::default(),
        })
    }

    pub(crate) fn finish_consolidation(
        &mut self,
        group: &str,
        window: &ConsolidationWindow,
        result: Result<ConsolidationCounts, &'static str>,
        now: u64,
    ) {
        let Some(state) = self.groups.get_mut(group) else {
            return;
        };
        let consume = result.is_ok() || window.consumed.load(std::sync::atomic::Ordering::Acquire);
        let clock = &mut state.consolidation;
        if !clock.inflight
            || clock.attempted_at != window.now
            || state.learning_binding != window.input_binding
        {
            return;
        }
        if consume {
            let admitted = window
                .admitted
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let selected: Vec<_> = window
                .log
                .iter()
                .filter(|line| admitted.contains(&line.msg_id))
                .cloned()
                .collect();
            state.learning_input.consume(&selected);
            state.learning_input.dropped =
                state.learning_input.dropped.saturating_sub(window.dropped);
        }
        clock.inflight = false;
        clock.next_at = now.saturating_add(CONSOLIDATION_COOLDOWN_SECS);
        clock.status.at = now;
        match result {
            Ok(counts) => {
                clock.processed = window.captured;
                clock.status.outcome = Some("ok");
                clock.status.counts = counts;
            }
            Err(_) => {
                clock.status.outcome = Some("failed");
                clock.status.counts = ConsolidationCounts::default();
            }
        }
    }

    /// The judge input for one group, whether or not the group is known.
    #[cfg(test)]
    pub(crate) fn judge_snapshot(&self, group: &str, now: u64) -> JudgeSnapshot {
        match self.groups.get(group) {
            Some(state) => snapshot(state, now),
            None => snapshot(&GroupState::new(now), now),
        }
    }

    /// The room transcript the reply prompt reads.
    pub(crate) fn transcript(
        &self,
        group: &str,
        skip_msg_id: &str,
        now: u64,
        budget: TranscriptBudget,
    ) -> Transcript {
        match self.groups.get(group) {
            Some(state) => state.log.transcript(skip_msg_id, now, budget),
            None => Transcript::default(),
        }
    }

    /// What the line `msg_id` quoted, if it is still in the transcript.
    pub(crate) fn quote_of(&self, group: &str, msg_id: &str) -> Option<Quoted> {
        self.groups.get(group)?.log.quote_of(msg_id)
    }

    /// Whether `text` is word for word one of our recent lines in this group.
    pub(crate) fn said_by_bot(&self, group: &str, text: &str) -> bool {
        self.groups
            .get(group)
            .is_some_and(|state| state.log.said_by_bot(text))
    }
}

/// A message that asked the bot to stop, but only when it was addressed to it.
/// A group member telling someone else to shut up must not mute the bot.
pub(crate) fn stop_request(text: &str, addressed: bool) -> bool {
    if !addressed {
        return false;
    }
    let text = text.trim().to_ascii_lowercase();
    STOP_PHRASES.iter().any(|phrase| text.contains(phrase))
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

fn same_continuing_person(state: &GroupState, msg_id: &str) -> bool {
    let Some(anchor) = &state.continuation else {
        return false;
    };
    let source = state
        .identities
        .0
        .get(&anchor.source_msg)
        .and_then(|identity| identity.openid.as_deref());
    let current = state
        .identities
        .0
        .get(msg_id)
        .and_then(|identity| identity.openid.as_deref());
    source.is_some() && source == current
}

fn continue_ready(state: &GroupState, line: &LogLine) -> bool {
    !line.sticker
        && line.quote.as_ref().is_none_or(|quote| quote.ours)
        && same_continuing_person(state, &line.msg_id)
}

fn expire_continuation(state: &mut GroupState, now: u64, ttl: u64) {
    if state.continuation.as_ref().is_some_and(|anchor| {
        now.saturating_sub(anchor.replied_at) > ttl
            || !state
                .log
                .lines()
                .any(|line| line.msg_id == anchor.source_msg)
            || state
                .identities
                .0
                .get(&anchor.source_msg)
                .is_none_or(|identity| identity.openid.is_none())
    }) {
        state.continuation = None;
    }
}

fn snapshot(state: &GroupState, now: u64) -> JudgeSnapshot {
    let mut attention = state.attention;
    attention.decay(now);
    let (ours, ours_age_secs) = match state.log.last_ours() {
        Some((text, at)) => (Some(text), Some(now.saturating_sub(at))),
        None => (None, None),
    };
    let log = state.log.judge_view();
    let bot_lines = log
        .iter()
        .filter(|line| line.speaker == Speaker::Bot)
        .count();
    let recent_share = bot_lines as f32 / log.len().max(1) as f32;
    JudgeSnapshot {
        now,
        log,
        ours,
        ours_age_secs,
        attention: attention.level,
        fatigue: attention.fatigue,
        unasked_streak: state.unasked_streak,
        recent_share,
        sampled_p: 0.0,
        sampling: Sampling {
            roll: 1.0,
            probability: 0.0,
            informative: false,
        },
        trigger: Trigger::Judged,
        followup: false,
        hints: Hints::default(),
    }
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
mod tests;
