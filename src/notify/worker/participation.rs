//! Whether the assistant should join a group conversation, and how much the
//! room is paying attention to it.
//!
//! One [`ParticipationBook`] owns every social fact about a group: the recent
//! transcript, attention and fatigue, the mute a stop request opens, the
//! sticker streak, sampling rate and the replies that really reached the group.
//! The worker keeps only the pure rate limits.
//!
//! The distinction this module exists for is the one the old worker missed: a
//! decision is not a send. [`ParticipationBook::plan`] says whether a line may
//! be considered, [`ParticipationBook::can_answer_judged`] re-checks the
//! ceiling when the judge comes back, and only
//! [`ParticipationBook::note_sent`] — called after a real send — spends the talk
//! budget, moves the streak or appends the bot's own transcript line.

use std::collections::{HashMap, VecDeque};

pub(crate) use crate::notify::bot_control::MUTE_SECS;
use crate::notify::config::Talk;
use crate::notify::llm::decide::Hints;
use crate::notify::llm::memory::{
    ConsolidationCounts, ConsolidationWindow, CONSOLIDATION_COOLDOWN_SECS,
};
use crate::notify::llm::room::{LogLine, Quoted, RoomLog, Speaker, Transcript, TranscriptBudget};
use crate::notify::llm::Trigger;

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
const TALK_WINDOW_SECS: u64 = 300;
const HOUR_SECS: u64 = 3600;
const HEARD_WINDOW_SECS: u64 = 600;
const HEARD_CAP: usize = 600;
const CONSOLIDATION_LINES: u64 = 20;
const CONSOLIDATION_IDLE_LINES: u64 = 6;
const CONSOLIDATION_IDLE_SECS: u64 = 600;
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
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Ignore {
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
    /// The speaking cap or the cold-line gap has been reached.
    Budget,
}

/// Inputs to one participation decision. Wake switches only select no-Jev doors.
pub(super) struct Gate {
    pub(super) auto: bool,
    pub(super) judge_ready: bool,
    pub(super) post_bot_ttl: u64,
    pub(super) talk: Talk,
    pub(super) target: u32,
    pub(super) hints: Hints,
    pub(super) roll: f32,
}

#[cfg(test)]
impl Gate {
    pub(super) fn test(auto: bool, judge_ready: bool, post_bot_ttl: u64) -> Self {
        Self {
            auto,
            judge_ready,
            post_bot_ttl,
            talk: Talk::Normal,
            target: 60,
            hints: Hints::default(),
            roll: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Pull {
    Plain,
    Lifted,
    Certain,
}

fn sample(pull: Pull, rate: usize, fatigue: f32, talk: Talk, target: u32) -> f32 {
    let base = (talk.budget().share * target as f32 / rate.max(30) as f32).clamp(0.03, 0.5)
        * (1.0 - fatigue.clamp(0.0, 1.0) / 2.0);
    match pull {
        Pull::Certain => 1.0,
        Pull::Lifted => base.max(0.6),
        Pull::Plain => base,
    }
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
    pub(super) budget_left: u32,
    pub(super) recent_share: f32,
    pub(super) sampled_p: f32,
    pub(super) hints: Hints,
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
    matches!(
        trigger,
        Some(Trigger::Mention) | Some(Trigger::ReplyToBot)
    )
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
            PathStep { stage: step, status }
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
    cursor: Option<String>,
    inflight: bool,
    attempted_at: u64,
    next_at: u64,
    status: MemoryStatus,
}

struct Identity {
    openid: Option<String>,
    addressed: bool,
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
    fn record(&mut self, line: &LogLine, signal: Signal, author: Option<&str>) {
        let Some(author) = author.filter(|value| !value.is_empty()) else {
            return;
        };
        let addressed = signal.addressed() || signal == Signal::NameHit;
        self.0
            .entry(line.msg_id.clone())
            .and_modify(|held| {
                if held.openid.as_deref() != Some(author) {
                    held.openid = None;
                }
                held.addressed |= addressed;
            })
            .or_insert_with(|| Identity {
                openid: Some(author.into()),
                addressed,
            });
    }

    fn eligible(&self, log: &[LogLine]) -> std::collections::BTreeMap<String, String> {
        let mut resolved = HashMap::<u16, Option<String>>::new();
        let mut addressed = std::collections::HashSet::new();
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
            if identity.addressed {
                addressed.insert(tag);
            }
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
            .filter_map(|(tag, openid)| {
                addressed
                    .contains(&tag)
                    .then_some(openid)
                    .flatten()
                    .map(|openid| (Speaker::Member(tag).label(), openid))
            })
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
pub(super) struct InflightFollowup {
    pub(super) msg_id: String,
    pub(super) text: String,
    pub(super) signal: Signal,
    pub(super) author: Option<String>,
    pub(super) attachment_content_type: Option<String>,
    pub(super) attachment_url: Option<String>,
    pub(super) image: Option<crate::notify::llm::visual::Source>,
    pub(super) captured_at: u64,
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
pub(super) struct GroupState {
    log: RoomLog,
    attention: Attention,
    mute_until: u64,
    sticker_streak: u32,
    unasked_streak: u32,
    last_reply_at: Option<u64>,
    spoken: VecDeque<u64>,
    heard: VecDeque<u64>,
    identities: Identities,
    consolidation: ConsolidationClock,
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
            spoken: VecDeque::new(),
            heard: VecDeque::new(),
            identities: Identities::default(),
            consolidation: ConsolidationClock::default(),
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
/// `pub(super)` (crate::notify); the methods stay worker-private.
#[derive(Debug, Default)]
pub(crate) struct ParticipationBook {
    groups: HashMap<String, GroupState>,
    decisions: VecDeque<Decision>,
}

impl ParticipationBook {
    /// Only restrictive social state survives takeover. Transcript, attention,
    /// speaker identities and conversation arms remain local to this process.
    pub(crate) fn control(&self, group: &str, now: u64) -> crate::notify::bot_control::Social {
        let Some(state) = self.groups.get(group) else { return Default::default() };
        let mut attention = state.attention;
        attention.decay(now);
        crate::notify::bot_control::Social {
            mute_until: state.mute_until,
            spoken: state
                .spoken
                .iter()
                .copied()
                .filter(|at| *at <= now && now.saturating_sub(*at) < HOUR_SECS)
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
        state.spoken = held.spoken.into();
        state.last_reply_at = held.last_reply_at;
        state.attention.decay(now);
        state.attention.fatigue = held.fatigue;
        state.sticker_streak = held.sticker_streak;
        state.unasked_streak = held.unasked_streak;
    }

    /// Conversation-triggered futures and one-shot arms never survive a QQ
    /// owner change. Durable controls are retained and copied separately.
    pub(super) fn retire_owner(&mut self) {
        for state in self.groups.values_mut() {
            state.post_bot_next = false;
            state.post_bot_armed_at = 0;
            state.judge_inflight = false;
            state.inflight_followup = None;
            state.force_jev_once = false;
            state.recent_image = None;
        }
    }
    /// Observe only a human message, before entry_from inserts its log line.
    /// No bytes are fetched here. RoomLog's existing message identities make
    /// duplicate gateway deliveries incapable of consuming/resetting the slot.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn observe_image(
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

    pub(super) fn image_for(
        &self,
        group: &str,
        msg_id: &str,
    ) -> Option<crate::notify::llm::visual::Source> {
        let image = self.groups.get(group)?.recent_image.as_ref()?;
        (image.turn == msg_id).then(|| image.source.clone())
    }

    pub(super) fn retain_images(&mut self, mut allowed: impl FnMut(&str) -> bool) {
        for (group, state) in &mut self.groups {
            if !allowed(group) {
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
        let had_stop = existing_stop(&state.log, &line.msg_id);
        // A muted group is being observed, not courted: its `@`s still enter
        // the transcript, but they must not refill the attention the stop
        // request emptied. Expiry is checked here so the first line after the
        // mute counts normally.
        let already_muted = muted_until(state, now).is_some();
        state.identities.record(&line, signal, author);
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
    /// is not a reply and spends no talk budget.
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
    /// Addressed lines answer directly. With Jev ready, every other door feeds
    /// sampling; the talk budget is checked before a paid judgement.
    pub(super) fn plan(&mut self, group: &str, now: u64, signal: Signal, gate: Gate) -> Plan {
        let post_bot_ttl = clamp_post_bot_judge_secs(gate.post_bot_ttl);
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
        if !gate.auto {
            return Plan::Ignore(Ignore::Disabled);
        }
        // Force Jev: post_bot arm OR one-shot drain flag (D3 / Q3 — same
        // AskJudge path; observibility uses post_bot_jev or judge_* + flag).
        let force_jev = state.post_bot_next || state.force_jev_once;
        if state.force_jev_once {
            state.force_jev_once = false;
        }
        let continuing = continue_ready(state, now, line, signal);
        let warm = force_jev || gate.hints.named || signal == Signal::NameHit || continuing;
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
        if !talk_check(state, now, gate.talk, warm) {
            return Plan::Ignore(Ignore::Budget);
        }
        if gate.judge_ready {
            let pull = if warm {
                Pull::Certain
            } else if gate.hints.topic
                || gate.hints.question
                || !gate.hints.memes.is_empty()
                || signal == Signal::TopicHit
            {
                Pull::Lifted
            } else {
                Pull::Plain
            };
            let rate = recent(&state.heard, now, HEARD_WINDOW_SECS) * 6;
            let p = sample(pull, rate, state.attention.fatigue, gate.talk, gate.target);
            if !gate.roll.is_finite() || gate.roll >= p {
                return Plan::Ignore(Ignore::Sampled(p));
            }
            let mut view = snapshot(state, now, gate.talk);
            view.sampled_p = p;
            view.hints = gate.hints;
            return Plan::AskJudge(view);
        }
        match trigger {
            Some(trigger) => Plan::Answer(Answer { trigger }),
            None => Plan::Ignore(Ignore::JudgeOff),
        }
    }

    /// The judge said yes. Re-check everything that could have changed while
    /// it was thinking; nothing is consumed here, only [`Self::note_sent`] is.
    pub(super) fn can_answer_judged(
        &mut self,
        group: &str,
        now: u64,
        talk: Talk,
    ) -> Result<Answer, Ignore> {
        let state = self
            .groups
            .entry(group.to_string())
            .or_insert_with(|| GroupState::new(now));
        state.attention.decay(now);
        if let Some(until) = muted_until(state, now) {
            return Err(Ignore::Muted(until));
        }
        if !talk_check(state, now, talk, true) {
            return Err(Ignore::Budget);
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
            state.spoken.push_back(now);
        } else {
            state.unasked_streak = 0;
        }
        state.metrics.replies = state.metrics.replies.saturating_add(1);
        if matches!(trigger, Trigger::Continue) {
            state.metrics.continues = state.metrics.continues.saturating_add(1);
        }
        prune(&mut state.spoken, now, HOUR_SECS);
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
        image: Option<crate::notify::llm::visual::Source>,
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
            let (stage, activity, path) =
                infer_process(row.outcome, row.trigger, row.judged);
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

    pub(super) fn note_sampled(&mut self, group: &str, msg_id: &str, p: f32) {
        if let Some(row) = self
            .decisions
            .iter_mut()
            .find(|row| row.group == group && row.msg_id == msg_id)
        {
            row.sampled_permille = Some((p.clamp(0.0, 1.0) * 1000.0).round() as u32);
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
                    pending: state
                        .consolidation
                        .seen
                        .saturating_sub(state.consolidation.processed),
                    ..state.consolidation.status.clone()
                },
            })
            .collect();
        let decisions = self.decisions.iter().rev().cloned().collect();
        BookView { groups, decisions }
    }

    pub(super) fn consolidating(&self) -> usize {
        self.groups
            .values()
            .filter(|state| state.consolidation.inflight)
            .count()
    }

    pub(super) fn take_consolidation(
        &mut self,
        group: &str,
        now: u64,
    ) -> Option<ConsolidationWindow> {
        let state = self.groups.get_mut(group)?;
        if muted_until(state, now).is_some() {
            return None;
        }
        let clock = &state.consolidation;
        let pending = clock.seen.saturating_sub(clock.processed);
        if clock.inflight
            || now < clock.next_at
            || !(pending >= CONSOLIDATION_LINES
                || (pending >= CONSOLIDATION_IDLE_LINES
                    && now.saturating_sub(clock.last_member_at) >= CONSOLIDATION_IDLE_SECS))
        {
            return None;
        }
        let lines: Vec<_> = state.log.lines().cloned().collect();
        let start = clock
            .cursor
            .as_ref()
            .and_then(|id| lines.iter().position(|line| &line.msg_id == id))
            .map_or(0, |index| index + 1);
        let log: Vec<_> = lines
            .into_iter()
            .skip(start)
            .filter(|line| !line.sticker)
            .collect();
        if log
            .iter()
            .filter(|line| matches!(line.speaker, Speaker::Member(_)))
            .count()
            < CONSOLIDATION_IDLE_LINES as usize
        {
            return None;
        }
        let cursor = log.last()?.msg_id.clone();
        let speakers = state.identities.eligible(&log);
        state.consolidation.inflight = true;
        state.consolidation.attempted_at = now;
        Some(ConsolidationWindow {
            now,
            log,
            speakers,
            captured: state.consolidation.seen,
            cursor,
        })
    }

    pub(super) fn finish_consolidation(
        &mut self,
        group: &str,
        window: &ConsolidationWindow,
        result: Result<ConsolidationCounts, &'static str>,
        now: u64,
    ) {
        let Some(state) = self.groups.get_mut(group) else {
            return;
        };
        let clock = &mut state.consolidation;
        if !clock.inflight || clock.attempted_at != window.now {
            return;
        }
        clock.inflight = false;
        clock.next_at = now.saturating_add(CONSOLIDATION_COOLDOWN_SECS);
        clock.status.at = now;
        match result {
            Ok(counts) => {
                clock.processed = window.captured;
                clock.cursor = Some(window.cursor.clone());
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
    pub(super) fn judge_snapshot(&self, group: &str, now: u64) -> JudgeSnapshot {
        match self.groups.get(group) {
            Some(state) => snapshot(state, now, Talk::Normal),
            None => snapshot(&GroupState::new(now), now, Talk::Normal),
        }
    }

    /// The room transcript the reply prompt reads.
    pub(super) fn transcript(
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

/// Unaddressed sends: table-driven ([`super::pipeline::DoorPolicy`]).
fn proactive(trigger: Trigger) -> bool {
    super::pipeline::DoorPolicy::for_trigger(trigger).spends_talk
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
        && line.quote.as_ref().is_none_or(|quote| quote.ours)
        && line.text.chars().count() <= SHORT_LINE_CHARS
        && state
            .log
            .penultimate()
            .is_some_and(|before| before.speaker == Speaker::Bot && !before.notice)
        && state
            .last_reply_at
            .is_some_and(|at| now.saturating_sub(at) <= CONTINUE_SECS)
        && state.unasked_streak == 0
}

fn snapshot(state: &GroupState, now: u64, talk: Talk) -> JudgeSnapshot {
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
        budget_left: talk_left(state, now, talk),
        recent_share,
        sampled_p: 0.0,
        hints: Hints::default(),
    }
}

fn talk_left(state: &GroupState, now: u64, talk: Talk) -> u32 {
    let budget = talk.budget();
    budget
        .per_5min
        .saturating_sub(recent(&state.spoken, now, TALK_WINDOW_SECS))
        .min(
            budget
                .per_hour
                .saturating_sub(recent(&state.spoken, now, HOUR_SECS)),
        ) as u32
}

fn talk_check(state: &GroupState, now: u64, talk: Talk, warm: bool) -> bool {
    talk_left(state, now, talk) > 0
        && (warm
            || state
                .spoken
                .back()
                .is_none_or(|at| now.saturating_sub(*at) >= talk.budget().min_gap_secs))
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

    #[test]
    fn takeover_retains_mute_spoken_and_fatigue_without_replaying_room_or_arms() {
        let mut source = ParticipationBook::default();
        source.entry(
            GROUP,
            1000,
            member(1000, "你好", "old-input"),
            Signal::Addressed,
        );
        source.note_sent(GROUP, 1001, Trigger::Judged, "旧回复不能回放");
        source.entry(
            GROUP,
            1002,
            member(1002, "闭嘴", "stop-input"),
            Signal::Addressed,
        );
        let control = source.control(GROUP, 1010);
        let mut target = ParticipationBook::default();
        target.restore_control(GROUP, &control, 1020);
        target.restore_control(GROUP, &control, 1030);
        let state = &target.groups[GROUP];
        assert_eq!(state.mute_until, 1002 + MUTE_SECS);
        assert_eq!(state.spoken, VecDeque::from([1001]));
        assert!(state.log.lines().next().is_none());
        assert!(!state.post_bot_next);
        assert!(state.inflight_followup.is_none());
        assert!(!state.judge_inflight);
        assert!(close(
            target.control(GROUP, 1100).fatigue,
            source.control(GROUP, 1100).fatigue
        ));
        assert!(matches!(
            target.entry(
                GROUP,
                1601,
                member(1601, "在吗", "fresh-input"),
                Signal::Addressed
            ),
            Entry::Muted { .. }
        ));
        assert!(!matches!(
            target.entry(
                GROUP,
                1602,
                member(1602, "在吗", "after-expiry"),
                Signal::Addressed
            ),
            Entry::Muted { .. }
        ));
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
                Gate::test(true, true, POST_BOT_JUDGE_SECS)
            ),
            Plan::Ignore(Ignore::Muted(1_600))
        ));
        assert!(matches!(
            book.can_answer_judged(GROUP, 1_100, Talk::Normal),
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
                Gate::test(true, true, POST_BOT_JUDGE_SECS)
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
    fn a_quiet_room_samples_without_an_attention_wall() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "随便说说", "m1"), Signal::Skip);
        let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
        gate.roll = 0.49;
        let Plan::AskJudge(view) = book.plan(GROUP, 1_000, Signal::Skip, gate) else {
            panic!("a quiet room should be considered with low attention");
        };
        assert!(close(view.sampled_p, 0.5));
        assert!(close(view.attention, ATTENTION_BASELINE));
        assert_eq!(view.budget_left, 3);
        let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
        gate.roll = 0.5;
        assert!(
            matches!(book.plan(GROUP, 1_000, Signal::Skip, gate), Plan::Ignore(Ignore::Sampled(p)) if close(p, 0.5))
        );
    }

    #[test]
    fn fatigue_scales_sampling_and_hints_lift_it() {
        assert!(close(sample(Pull::Plain, 30, 0.6, Talk::Normal, 60), 0.35));
        assert!(close(sample(Pull::Plain, 600, 0.0, Talk::Normal, 60), 0.1));
        assert!(close(sample(Pull::Plain, 600, 0.0, Talk::Quiet, 60), 0.05));
        assert!(close(sample(Pull::Plain, 600, 0.0, Talk::Chatty, 60), 0.2));
        assert!(close(
            sample(Pull::Plain, 6000, 1.0, Talk::Normal, 60),
            0.015
        ));
        assert!(close(
            sample(Pull::Lifted, 6000, 1.0, Talk::Normal, 60),
            0.6
        ));
        assert_eq!(sample(Pull::Certain, 6000, 1.0, Talk::Quiet, 60), 1.0);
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
            match book.plan(
                GROUP,
                1_000,
                signal,
                Gate::test(false, false, POST_BOT_JUDGE_SECS),
            ) {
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
                Gate::test(false, false, POST_BOT_JUDGE_SECS)
            ),
            Plan::Ignore(Ignore::Disabled)
        ));
        match book.plan(
            GROUP,
            1_000,
            Signal::NameHit,
            Gate::test(true, false, POST_BOT_JUDGE_SECS),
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
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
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
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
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
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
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
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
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
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
        )));

        let mut book = after_our_reply_clear_arm(1_000);
        book.entry(GROUP, 1_121, member(1_121, "可爱", "m1"), Signal::Skip);
        assert!(!is_continue(&book.plan(
            GROUP,
            1_121,
            Signal::Skip,
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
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
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
        )));
        book.note_sent(GROUP, 1_010, Trigger::Continue, "可爱");
        book.entry(GROUP, 1_020, member(1_020, "再发", "m2"), Signal::Skip);
        assert!(!is_continue(&book.plan(
            GROUP,
            1_020,
            Signal::Skip,
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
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
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
        )));

        // A sticker is never a continuation even after our own line.
        let mut book = after_our_reply_clear_arm(1_000);
        book.entry(GROUP, 1_010, sticker(1_010, "s1"), Signal::Skip);
        assert!(!is_continue(&book.plan(
            GROUP,
            1_010,
            Signal::Skip,
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
        )));
    }

    #[test]
    fn a_short_reply_to_a_third_party_is_not_a_continuation_of_the_bot() {
        let mut book = after_our_reply_clear_arm(1_000);
        let line = member(1_010, "你也太菜", "m1").quoting(Some(Quoted {
            text: "我打得不错".into(),
            ours: false,
        }));
        book.entry(GROUP, 1_010, line, Signal::Skip);
        assert!(matches!(
            book.plan(
                GROUP,
                1_010,
                Signal::Skip,
                Gate::test(true, false, POST_BOT_JUDGE_SECS)
            ),
            Plan::Ignore(Ignore::JudgeOff)
        ));
        let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
        gate.roll = 0.9;
        assert!(
            matches!(book.plan(GROUP, 1_010, Signal::Skip, gate), Plan::Ignore(Ignore::Sampled(p)) if p < 1.0)
        );
    }

    #[test]
    fn a_cold_line_waits_for_the_preset_gap_but_a_name_hit_does_not() {
        for talk in [Talk::Quiet, Talk::Normal, Talk::Chatty] {
            let mut book = ParticipationBook::default();
            book.note_sent(GROUP, 1_000, Trigger::Judged, "前一句");
            book.clear_post_bot(GROUP);
            let gap = talk.budget().min_gap_secs;
            book.entry(
                GROUP,
                1_000 + gap - 1,
                member(1_000 + gap - 1, "普通的一条很长的群聊消息", "m1"),
                Signal::Skip,
            );
            let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
            gate.talk = talk;
            assert!(matches!(
                book.plan(GROUP, 1_000 + gap - 1, Signal::Skip, gate),
                Plan::Ignore(Ignore::Budget)
            ));
            let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
            gate.talk = talk;
            assert!(matches!(
                book.plan(GROUP, 1_000 + gap, Signal::Skip, gate),
                Plan::AskJudge(_)
            ));
            let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
            gate.talk = talk;
            assert!(
                matches!(book.plan(GROUP, 1_010, Signal::NameHit, gate), Plan::AskJudge(view) if view.sampled_p == 1.0)
            );
        }
    }

    #[test]
    fn one_sticker_may_answer_and_the_rest_of_the_run_may_not() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "@bot", "m0"), Signal::Addressed);
        book.entry(GROUP, 1_001, sticker(1_001, "s1"), Signal::Skip);
        // The first sticker is not suppressed by the streak itself.
        assert!(!matches!(
            book.plan(
                GROUP,
                1_001,
                Signal::Skip,
                Gate::test(true, false, POST_BOT_JUDGE_SECS)
            ),
            Plan::Ignore(Ignore::Sticker)
        ));
        book.entry(GROUP, 1_002, sticker(1_002, "s2"), Signal::Skip);
        assert!(matches!(
            book.plan(
                GROUP,
                1_002,
                Signal::Skip,
                Gate::test(true, false, POST_BOT_JUDGE_SECS)
            ),
            Plan::Ignore(Ignore::Sticker)
        ));
        // An addressed sticker is a new joke and resets the run.
        book.entry(GROUP, 1_003, sticker(1_003, "s3"), Signal::Addressed);
        book.entry(GROUP, 1_004, sticker(1_004, "s4"), Signal::Skip);
        assert!(!matches!(
            book.plan(
                GROUP,
                1_004,
                Signal::Skip,
                Gate::test(true, false, POST_BOT_JUDGE_SECS)
            ),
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
                Gate::test(false, false, POST_BOT_JUDGE_SECS)
            ),
            Plan::Ignore(Ignore::Disabled)
        ));
        assert!(is_continue(&book.plan(
            GROUP,
            1_010,
            Signal::Skip,
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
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
                Gate::test(false, true, POST_BOT_JUDGE_SECS)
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
                Gate::test(true, false, POST_BOT_JUDGE_SECS)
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
                Gate::test(true, false, POST_BOT_JUDGE_SECS)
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
            book.plan(
                GROUP,
                1_001,
                Signal::Skip,
                Gate::test(true, false, POST_BOT_JUDGE_SECS)
            ),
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
        assert_eq!(snapshot.budget_left, 3);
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
            Gate::test(true, false, POST_BOT_JUDGE_SECS)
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
        assert!(attention_of(&book, 1_599) < ATTENTION_BASELINE);
        let plan = book.plan(
            GROUP,
            1_600,
            Signal::Skip,
            Gate::test(true, true, POST_BOT_JUDGE_SECS),
        );
        assert!(
            matches!(plan, Plan::AskJudge(_)),
            "mute expiry allows sampling: {plan:?}"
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
        assert!(book.can_answer_judged(GROUP, 1_000, Talk::Normal).is_ok());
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
    fn every_unaddressed_send_spends_talk_but_addressed_sends_do_not() {
        for trigger in [
            Trigger::NameHit,
            Trigger::Continue,
            Trigger::TopicHit,
            Trigger::Chance,
            Trigger::Judged,
        ] {
            let mut book = ParticipationBook::default();
            book.note_sent(GROUP, 1_000, Trigger::Mention, "在");
            book.note_sent(GROUP, 1_000, Trigger::ReplyToBot, "哦");
            assert_eq!(book.judge_snapshot(GROUP, 1_000).budget_left, 3);
            book.note_sent(GROUP, 1_000, trigger, "嗯");
            assert_eq!(
                book.judge_snapshot(GROUP, 1_000).budget_left,
                2,
                "{trigger:?}"
            );
        }
    }

    #[test]
    fn the_talk_cap_counts_sends_and_reopens_on_the_window_boundary() {
        let mut book = ParticipationBook::default();
        for at in [1_000, 1_001] {
            assert!(book.can_answer_judged(GROUP, at, Talk::Normal).is_ok());
        }
        for step in 0..3 {
            book.note_sent(GROUP, 1_000 + step * 10, Trigger::Judged, "嗯");
        }
        assert_eq!(
            book.can_answer_judged(GROUP, 1_030, Talk::Normal),
            Err(Ignore::Budget)
        );
        assert!(book.can_answer_judged(GROUP, 1_300, Talk::Normal).is_ok());
        assert_eq!(book.judge_snapshot(GROUP, 1_300).budget_left, 1);
        assert_eq!(book.judge_snapshot(GROUP, 1_320).budget_left, 3);
    }

    #[test]
    fn spent_caps_stop_the_judge_even_on_a_warm_line() {
        for talk in [Talk::Quiet, Talk::Normal, Talk::Chatty] {
            let mut book = ParticipationBook::default();
            for step in 0..talk.budget().per_5min as u64 {
                book.note_sent(GROUP, 1_000 + step * 3, Trigger::Judged, "嗯");
            }
            book.entry(
                GROUP,
                1_030,
                member(1_030, "今晚直播", "m1"),
                Signal::TopicHit,
            );
            let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
            gate.talk = talk;
            assert!(matches!(
                book.plan(GROUP, 1_030, Signal::TopicHit, gate),
                Plan::Ignore(Ignore::Budget)
            ));
        }
    }

    #[test]
    fn sampling_and_judgements_do_not_spend_talk() {
        let mut book = ParticipationBook::default();
        book.entry(GROUP, 1_000, member(1_000, "随便说说", "m1"), Signal::Skip);
        let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
        gate.roll = 1.0;
        assert!(matches!(
            book.plan(GROUP, 1_000, Signal::Skip, gate),
            Plan::Ignore(Ignore::Sampled(_))
        ));
        assert!(book.can_answer_judged(GROUP, 1_000, Talk::Normal).is_ok());
        assert!(book.groups.get(GROUP).unwrap().spoken.is_empty());
        assert_eq!(book.judge_snapshot(GROUP, 1_000).budget_left, 3);
    }

    #[test]
    fn a_judged_yes_rechecks_caps_and_mutes_but_not_decayed_attention() {
        let mut book = ParticipationBook::default();
        book.entry(
            GROUP,
            1_000,
            member(1_000, "今晚直播", "m1"),
            Signal::TopicHit,
        );
        assert!(book.can_answer_judged(GROUP, 1_000, Talk::Normal).is_ok());
        assert!(book.can_answer_judged(GROUP, 1_240, Talk::Normal).is_ok());
        for step in 0..3 {
            book.note_sent(GROUP, 1_240 + step * 3, Trigger::Judged, "嗯");
        }
        assert_eq!(
            book.can_answer_judged(GROUP, 1_250, Talk::Normal),
            Err(Ignore::Budget)
        );
        book.entry(
            GROUP,
            1_251,
            member(1_251, "闭嘴", "stop"),
            Signal::Addressed,
        );
        assert!(matches!(
            book.can_answer_judged(GROUP, 1_251, Talk::Normal),
            Err(Ignore::Muted(_))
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
        assert_eq!(snapshot.budget_left, 3);
    }

    #[test]
    fn gate_process_trace_tracks_stage_and_revision() {
        let mut book = ParticipationBook::default();
        book.note_decision(
            GROUP,
            1_000,
            "m1",
            Some(Trigger::Mention),
            false,
            None,
            None,
            DecisionOutcome::Pending,
            false,
            false,
        );
        let view = book.snapshot(1_000);
        let process = view.decisions[0].process.as_ref().expect("process");
        assert_eq!(process.stage, ProcessStage::Reply);
        assert_eq!(process.activity, ProcessActivity::Generating);
        assert_eq!(process.revision, 1);
        assert!(process
            .path
            .iter()
            .any(|step| step.stage == ProcessStage::Jev && step.status == PathStatus::Skipped));
        let trace = process.trace_id.clone();
        book.note_activity(
            GROUP,
            1_001,
            "m1",
            ProcessStage::Reply,
            ProcessActivity::Sending,
        );
        book.note_decision(
            GROUP,
            1_002,
            "m1",
            Some(Trigger::Mention),
            false,
            None,
            None,
            DecisionOutcome::Sent,
            false,
            false,
        );
        let view = book.snapshot(1_002);
        let process = view.decisions[0].process.as_ref().expect("process");
        assert_eq!(process.trace_id, trace);
        assert!(process.revision >= 2);
        assert_eq!(process.activity, ProcessActivity::Terminal);
        assert_eq!(process.stage, ProcessStage::Reply);
        assert!(process.finished_at.is_some());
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
            book.plan(
                GROUP,
                1_010,
                Signal::Skip,
                Gate::test(true, true, POST_BOT_JUDGE_SECS)
            ),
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
            book.plan(
                GROUP,
                1_010,
                Signal::Skip,
                Gate::test(true, true, POST_BOT_JUDGE_SECS)
            ),
            Plan::AskJudge(_)
        ));
    }

    #[test]
    fn continue_when_armed_does_not_direct_answer() {
        let mut book = after_our_reply(1_000);
        book.entry(GROUP, 1_010, member(1_010, "可爱", "m1"), Signal::Skip);
        let plan = book.plan(
            GROUP,
            1_010,
            Signal::Skip,
            Gate::test(true, true, POST_BOT_JUDGE_SECS),
        );
        assert!(
            matches!(plan, Plan::AskJudge(_)),
            "armed Continue must AskJudge, got {plan:?}"
        );
        assert!(!is_continue(&plan));
    }

    #[test]
    fn a_post_bot_arm_skips_the_cold_gap_but_not_the_cap() {
        let mut book = after_our_reply(1_000);
        book.note_sent(GROUP, 1_000, Trigger::Judged, "第一句");
        book.entry(GROUP, 1_010, member(1_010, "这是什么", "m1"), Signal::Skip);
        assert!(
            matches!(book.plan(GROUP, 1_010, Signal::Skip, Gate::test(true, true, POST_BOT_JUDGE_SECS)), Plan::AskJudge(view) if view.sampled_p == 1.0)
        );
        book.note_sent(GROUP, 1_010, Trigger::Continue, "第二句");
        book.note_sent(GROUP, 1_020, Trigger::NameHit, "第三句");
        book.entry(GROUP, 1_030, member(1_030, "再说", "m2"), Signal::NameHit);
        assert!(matches!(
            book.plan(
                GROUP,
                1_030,
                Signal::NameHit,
                Gate::test(true, true, POST_BOT_JUDGE_SECS)
            ),
            Plan::Ignore(Ignore::Budget)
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
                Gate::test(true, true, POST_BOT_JUDGE_SECS)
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
        let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
        gate.roll = 0.99;
        assert!(
            matches!(book.plan(GROUP, 1_500, Signal::Skip, gate), Plan::Ignore(Ignore::Sampled(p)) if p < 1.0)
        );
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
            book.plan(
                GROUP,
                1_010,
                Signal::Skip,
                Gate::test(true, true, POST_BOT_JUDGE_SECS)
            ),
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
        book.capture_followup(
            GROUP,
            1_000,
            "b1",
            "过期句",
            Signal::Skip,
            None,
            None,
            None,
            None,
        );
        assert!(book
            .take_followup(GROUP, 1_121, POST_BOT_JUDGE_SECS)
            .is_err());
        assert!(!book.has_followup(GROUP));
    }

    #[test]
    fn force_jev_once_asks_judge_and_then_returns_to_sampling() {
        let mut book = after_our_reply_clear_arm(1_000);
        book.entry(
            GROUP,
            1_010,
            member(1_010, "这是一条超过八字的普通消息", "m1"),
            Signal::Skip,
        );
        book.arm_force_jev_once(GROUP, 1_010);
        let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
        gate.roll = 0.9;
        assert!(
            matches!(book.plan(GROUP, 1_010, Signal::Skip, gate), Plan::AskJudge(view) if view.sampled_p == 1.0)
        );
        let mut gate = Gate::test(true, true, POST_BOT_JUDGE_SECS);
        gate.roll = 0.9;
        assert!(
            matches!(book.plan(GROUP, 1_011, Signal::Skip, gate), Plan::Ignore(Ignore::Sampled(p)) if p < 1.0)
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
                Gate::test(true, true, POST_BOT_JUDGE_SECS)
            ),
            Plan::AskJudge(_)
        ));
    }

    #[test]
    fn memory_consolidation_triggers_at_twenty_or_six_after_idle() {
        let mut book = ParticipationBook::default();
        for i in 0..19 {
            book.entry(
                GROUP,
                1_000 + i,
                member(1_000 + i, "新的群聊记录", &format!("m{i}")),
                Signal::Skip,
            );
        }
        assert!(book.take_consolidation(GROUP, 1_020).is_none());
        // Duplicate delivery does not spend another line.
        book.entry(
            GROUP,
            1_021,
            member(1_021, "新的群聊记录", "m18"),
            Signal::Addressed,
        );
        assert!(book.take_consolidation(GROUP, 1_021).is_none());
        book.entry(GROUP, 1_022, member(1_022, "第二十条", "m19"), Signal::Skip);
        let window = book.take_consolidation(GROUP, 1_022).unwrap();
        assert_eq!(window.captured, 20);
        assert_eq!(book.consolidating(), 1);
        assert!(book.take_consolidation(GROUP, 2_000).is_none());

        let mut idle = ParticipationBook::default();
        for i in 0..6 {
            idle.entry(
                GROUP,
                1_000 + i,
                member(1_000 + i, "新的群聊记录", &format!("i{i}")),
                Signal::Skip,
            );
        }
        assert!(idle.take_consolidation(GROUP, 1_604).is_none());
        assert!(idle.take_consolidation(GROUP, 1_605).is_some());
    }

    #[test]
    fn failed_consolidation_cools_down_and_success_keeps_new_lines_pending() {
        let mut book = ParticipationBook::default();
        for i in 0..20 {
            book.entry(
                GROUP,
                1_000,
                member(1_000, "新的群聊记录", &format!("m{i}")),
                Signal::Skip,
            );
        }
        let first = book.take_consolidation(GROUP, 1_000).unwrap();
        book.finish_consolidation(GROUP, &first, Err("relay"), 1_001);
        assert_eq!(
            book.snapshot(1_001).groups[0].memory_status.outcome,
            Some("failed")
        );
        assert!(book.take_consolidation(GROUP, 1_600).is_none());
        let retry = book.take_consolidation(GROUP, 1_601).unwrap();
        assert_eq!(retry.log, first.log);
        for i in 0..6 {
            book.entry(
                GROUP,
                1_602,
                member(1_602, "整理中到达的新消息", &format!("n{i}")),
                Signal::Skip,
            );
        }
        book.finish_consolidation(
            GROUP,
            &retry,
            Ok(ConsolidationCounts {
                episodes: 1,
                members: 2,
            }),
            1_603,
        );
        let status = &book.snapshot(1_603).groups[0].memory_status;
        assert_eq!(status.pending, 6);
        assert_eq!(status.outcome, Some("ok"));
        assert_eq!(status.counts.members, 2);
        assert!(book.take_consolidation(GROUP, 2_202).is_none());
        let next = book.take_consolidation(GROUP, 2_203).unwrap();
        assert_eq!(next.log.len(), 6);
        assert!(next.log.iter().all(|line| line.msg_id.starts_with('n')));
    }

    #[test]
    fn consolidation_resolves_only_addressed_unambiguous_member_labels() {
        let mut book = ParticipationBook::default();
        let entries = [
            (1, Some("private-a"), Signal::Addressed),
            (2, Some("private-b"), Signal::NameHit),
            (3, Some("private-c"), Signal::Skip),
            (4, Some("collision-a"), Signal::Addressed),
            (4, Some("collision-b"), Signal::Skip),
            (0, None, Signal::Addressed),
        ];
        for (i, (tag, author, signal)) in entries.into_iter().enumerate() {
            let mut line = member(1_000, "只记有依据的事", &format!("m{i}"));
            line.speaker = Speaker::Member(tag);
            book.entry_from(GROUP, 1_000, line, signal, author);
        }
        let window = book.take_consolidation(GROUP, 1_600).unwrap();
        assert_eq!(window.speakers.len(), 2);
        assert_eq!(window.speakers["群友#001"], "private-a");
        assert_eq!(window.speakers["群友#002"], "private-b");
        let debug = format!("{window:?} {book:?}");
        for author in [
            "private-a",
            "private-b",
            "private-c",
            "collision-a",
            "collision-b",
        ] {
            assert!(
                !debug.contains(author),
                "RAM identities must have opaque Debug"
            );
        }
    }
}
