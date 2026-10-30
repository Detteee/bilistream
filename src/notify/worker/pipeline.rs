//! ParticipationPipeline types: shared Reason / Outcome / DoorPolicy.
//!
//! One vocabulary for tracing, the decision ring, and (later) the 「接话」
//! observation strip. Book keeps social Ignore→Reason mapping; events only
//! translate the gateway. See `10-30-llm-reply-gate`.

use crate::notify::llm::Trigger;

/// Fail-closed ladder layer. Strip columns left→right match this order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Layer {
    Hard,
    Wake,
    Rate,
    Jev,
    Reply,
}

impl Layer {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Hard => "hard",
            Self::Wake => "wake",
            Self::Rate => "rate",
            Self::Jev => "jev",
            Self::Reply => "reply",
        }
    }
}

/// Stable skip / terminal reason. `id` is snake_case; `zh` is the only Chinese
/// label (logs + panel). New ids may be added; never two zh for one id.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum Reason {
    Muted,
    StopPhrase,
    StickerStreak,
    AttentionLow,
    Density,
    JudgedBurst,
    AutoOff,
    WakeMiss,
    JudgeOff,
    JudgeShort,
    JudgeSoon,
    JudgeHourly,
    JudgeNo,
    JudgeFail,
    BudgetSoon,
    BudgetHourly,
    Busy,
    NoRoute,
    NoSender,
    Outbound,
    AlreadyAsked,
    EmptyReply,
    SendFailed,
    Sent,
    OtherBot,
    NotReady,
    QueueClosed,
    PostBotArmed,
    PostBotJev,
    PostBotExpired,
    InflightCoalesce,
    InflightSupersede,
    InflightExpired,
}

impl Reason {
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Muted => "muted",
            Self::StopPhrase => "stop_phrase",
            Self::StickerStreak => "sticker_streak",
            Self::AttentionLow => "attention_low",
            Self::Density => "density",
            Self::JudgedBurst => "judged_burst",
            Self::AutoOff => "auto_off",
            Self::WakeMiss => "wake_miss",
            Self::JudgeOff => "judge_off",
            Self::JudgeShort => "judge_short",
            Self::JudgeSoon => "judge_soon",
            Self::JudgeHourly => "judge_hourly",
            Self::JudgeNo => "judge_no",
            Self::JudgeFail => "judge_fail",
            Self::BudgetSoon => "budget_soon",
            Self::BudgetHourly => "budget_hourly",
            Self::Busy => "busy",
            Self::NoRoute => "no_route",
            Self::NoSender => "no_sender",
            Self::Outbound => "outbound",
            Self::AlreadyAsked => "already_asked",
            Self::EmptyReply => "empty_reply",
            Self::SendFailed => "send_failed",
            Self::Sent => "sent",
            Self::OtherBot => "other_bot",
            Self::NotReady => "not_ready",
            Self::QueueClosed => "queue_closed",
            Self::PostBotArmed => "post_bot_armed",
            Self::PostBotJev => "post_bot_jev",
            Self::PostBotExpired => "post_bot_expired",
            Self::InflightCoalesce => "inflight_coalesce",
            Self::InflightSupersede => "inflight_supersede",
            Self::InflightExpired => "inflight_expired",
        }
    }

    pub(crate) fn zh(self) -> &'static str {
        match self {
            Self::Muted => "静音中",
            Self::StopPhrase => "停止词",
            Self::StickerStreak => "连续表情跳过",
            Self::AttentionLow => "注意力不足",
            Self::Density => "回复密度已满",
            Self::JudgedBurst => "判定连发上限",
            Self::AutoOff => "自动接话关闭",
            Self::WakeMiss => "未命中唤醒",
            Self::JudgeOff => "判定未启用",
            Self::JudgeShort => "内容过短不判",
            Self::JudgeSoon => "判定过于频繁",
            Self::JudgeHourly => "判定额度已用完",
            Self::JudgeNo => "判定不接",
            Self::JudgeFail => "判定失败(静默)",
            Self::BudgetSoon => "过于频繁",
            Self::BudgetHourly => "额度已用完",
            Self::Busy => "群内生成中",
            Self::NoRoute => "无可用线路",
            Self::NoSender => "无发送身份",
            Self::Outbound => "出站繁忙",
            Self::AlreadyAsked => "已处理同消息",
            Self::EmptyReply => "空回复未发送",
            Self::SendFailed => "发送失败",
            Self::Sent => "已发送",
            Self::OtherBot => "他机器人消息",
            Self::NotReady => "线路未就绪",
            Self::QueueClosed => "队列已关闭",
            Self::PostBotArmed => "出站后待判",
            Self::PostBotJev => "出站后快判",
            Self::PostBotExpired => "出站待判已过期",
            Self::InflightCoalesce => "生成中已记下句",
            Self::InflightSupersede => "更新飞行中续话",
            Self::InflightExpired => "续话已过期",
        }
    }

    pub(crate) fn layer(self) -> Layer {
        match self {
            Self::Muted | Self::StopPhrase | Self::AutoOff | Self::OtherBot => Layer::Hard,
            Self::WakeMiss
            | Self::StickerStreak
            | Self::AttentionLow
            | Self::PostBotArmed
            | Self::PostBotExpired
            | Self::InflightCoalesce
            | Self::InflightSupersede
            | Self::InflightExpired => Layer::Wake,
            Self::Density | Self::JudgedBurst | Self::BudgetSoon | Self::BudgetHourly => {
                Layer::Rate
            }
            Self::JudgeOff
            | Self::JudgeShort
            | Self::JudgeSoon
            | Self::JudgeHourly
            | Self::JudgeNo
            | Self::JudgeFail
            | Self::PostBotJev => Layer::Jev,
            Self::Busy
            | Self::NoRoute
            | Self::NoSender
            | Self::Outbound
            | Self::AlreadyAsked
            | Self::EmptyReply
            | Self::SendFailed
            | Self::Sent
            | Self::NotReady
            | Self::QueueClosed => Layer::Reply,
        }
    }

    /// Parse a stable id (including a few legacy aliases from older drops).
    pub(crate) fn from_id(id: &str) -> Option<Self> {
        Some(match id {
            "muted" => Self::Muted,
            "stop_phrase" => Self::StopPhrase,
            "sticker_streak" | "sticker" => Self::StickerStreak,
            "attention_low" | "low_attention" => Self::AttentionLow,
            "density" => Self::Density,
            "judged_burst" | "burst" => Self::JudgedBurst,
            "auto_off" | "disabled" => Self::AutoOff,
            "wake_miss" => Self::WakeMiss,
            "judge_off" => Self::JudgeOff,
            "judge_short" => Self::JudgeShort,
            "judge_soon" => Self::JudgeSoon,
            "judge_hourly" => Self::JudgeHourly,
            "judge_no" => Self::JudgeNo,
            "judge_fail" | "judge_error" => Self::JudgeFail,
            "budget_soon" => Self::BudgetSoon,
            "budget_hourly" => Self::BudgetHourly,
            "busy" => Self::Busy,
            "no_route" => Self::NoRoute,
            "no_sender" => Self::NoSender,
            "outbound" => Self::Outbound,
            "already_asked" | "already_answered" => Self::AlreadyAsked,
            "empty_reply" => Self::EmptyReply,
            "send_failed" => Self::SendFailed,
            "sent" => Self::Sent,
            "other_bot" => Self::OtherBot,
            "not_ready" => Self::NotReady,
            "queue_closed" => Self::QueueClosed,
            "post_bot_armed" => Self::PostBotArmed,
            "post_bot_jev" => Self::PostBotJev,
            "post_bot_expired" => Self::PostBotExpired,
            "inflight_coalesce" => Self::InflightCoalesce,
            "inflight_supersede" => Self::InflightSupersede,
            "inflight_expired" => Self::InflightExpired,
            _ => return None,
        })
    }

    pub(crate) fn all() -> &'static [Self] {
        &ALL_REASONS
    }
}

/// Stable catalog for the observation strip (id + zh + layer). Touched by the
/// API so the enum stays live under `-D warnings`.
pub(crate) fn reason_catalog() -> &'static [Reason] {
    Reason::all()
}

const ALL_REASONS: [Reason; 33] = [
    Reason::Muted,
    Reason::StopPhrase,
    Reason::StickerStreak,
    Reason::AttentionLow,
    Reason::Density,
    Reason::JudgedBurst,
    Reason::AutoOff,
    Reason::WakeMiss,
    Reason::JudgeOff,
    Reason::JudgeShort,
    Reason::JudgeSoon,
    Reason::JudgeHourly,
    Reason::JudgeNo,
    Reason::JudgeFail,
    Reason::BudgetSoon,
    Reason::BudgetHourly,
    Reason::Busy,
    Reason::NoRoute,
    Reason::NoSender,
    Reason::Outbound,
    Reason::AlreadyAsked,
    Reason::EmptyReply,
    Reason::SendFailed,
    Reason::Sent,
    Reason::OtherBot,
    Reason::NotReady,
    Reason::QueueClosed,
    Reason::PostBotArmed,
    Reason::PostBotJev,
    Reason::PostBotExpired,
    Reason::InflightCoalesce,
    Reason::InflightSupersede,
    Reason::InflightExpired,
];

/// Which hourly bucket a door spends.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BudgetBucket {
    /// `@` / ReplyToBot / Continue — answered-reply budget.
    At,
    /// NameHit / Topic / Chance / Judged — automatic budget.
    Auto,
}

/// Table-driven door policy. One place; no third “directness” axis.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct DoorPolicy {
    pub(crate) needs_auto: bool,
    pub(crate) bypass_attention: bool,
    pub(crate) budget: BudgetBucket,
    /// Counts toward density + the unasked streak (prompt `unasked` matches).
    pub(crate) counts_density: bool,
}

impl DoorPolicy {
    pub(crate) fn for_trigger(trigger: Trigger) -> Self {
        match trigger {
            Trigger::Mention | Trigger::ReplyToBot => Self {
                needs_auto: false,
                bypass_attention: true,
                budget: BudgetBucket::At,
                counts_density: false,
            },
            Trigger::NameHit => Self {
                needs_auto: true,
                bypass_attention: true,
                budget: BudgetBucket::Auto,
                counts_density: false,
            },
            Trigger::Continue => Self {
                needs_auto: true,
                bypass_attention: true,
                budget: BudgetBucket::At,
                counts_density: true,
            },
            Trigger::TopicHit | Trigger::Chance | Trigger::Judged => Self {
                needs_auto: true,
                bypass_attention: false,
                budget: BudgetBucket::Auto,
                counts_density: true,
            },
        }
    }
}

/// Pipeline terminal / intermediate outcome for one `(group, msg_id)`.
/// Shapes are part of the PRD contract (Stylist observation strip); the ring
/// still stores [`super::participation::DecisionOutcome`] for now.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[allow(dead_code)] // exercised in unit tests; ring migration is follow-up
pub(crate) enum Outcome {
    Silent(Reason),
    PendingJudge,
    Spawned,
    Sent,
    Failed(Reason),
}

impl Outcome {
    #[allow(dead_code)]
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Silent(_) => "silent",
            Self::PendingJudge => "pending_judge",
            Self::Spawned => "spawned",
            Self::Sent => "sent",
            Self::Failed(_) => "failed",
        }
    }

    #[allow(dead_code)]
    pub(crate) fn reason(self) -> Option<Reason> {
        match self {
            Self::Silent(r) | Self::Failed(r) => Some(r),
            Self::Sent => Some(Reason::Sent),
            Self::PendingJudge | Self::Spawned => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn every_reason_has_one_unique_id_and_zh() {
        let mut ids = HashSet::new();
        let mut zhs = HashSet::new();
        for reason in Reason::all() {
            assert!(ids.insert(reason.id()), "duplicate id {}", reason.id());
            assert!(zhs.insert(reason.zh()), "duplicate zh {}", reason.zh());
            assert_eq!(Reason::from_id(reason.id()), Some(*reason));
        }
        // budget_soon and budget_hourly must stay distinct Chinese copy
        assert_ne!(Reason::BudgetSoon.zh(), Reason::BudgetHourly.zh());
        assert_eq!(Reason::BudgetSoon.zh(), "过于频繁");
        assert_eq!(Reason::BudgetHourly.zh(), "额度已用完");
    }

    #[test]
    fn legacy_drop_aliases_map() {
        assert_eq!(Reason::from_id("disabled"), Some(Reason::AutoOff));
        assert_eq!(
            Reason::from_id("already_answered"),
            Some(Reason::AlreadyAsked)
        );
        assert_eq!(Reason::from_id("judge_error"), Some(Reason::JudgeFail));
        assert_eq!(Reason::from_id("burst"), Some(Reason::JudgedBurst));
        assert_eq!(Reason::from_id("sticker"), Some(Reason::StickerStreak));
        assert_eq!(Reason::from_id("low_attention"), Some(Reason::AttentionLow));
    }

    #[test]
    fn name_hit_needs_auto_and_skips_density() {
        let door = DoorPolicy::for_trigger(Trigger::NameHit);
        assert!(door.needs_auto);
        assert!(door.bypass_attention);
        assert!(!door.counts_density);
        assert_eq!(door.budget, BudgetBucket::Auto);
    }

    #[test]
    fn mention_and_reply_exempt_from_auto() {
        for trigger in [Trigger::Mention, Trigger::ReplyToBot] {
            let door = DoorPolicy::for_trigger(trigger);
            assert!(!door.needs_auto);
            assert!(!door.counts_density);
            assert_eq!(door.budget, BudgetBucket::At);
        }
    }

    #[test]
    fn outcome_shapes_match_prd() {
        assert_eq!(Outcome::Silent(Reason::AutoOff).id(), "silent");
        assert_eq!(Outcome::PendingJudge.id(), "pending_judge");
        assert_eq!(Outcome::Spawned.id(), "spawned");
        assert_eq!(Outcome::Sent.id(), "sent");
        assert_eq!(Outcome::Failed(Reason::SendFailed).id(), "failed");
        assert_eq!(Outcome::Silent(Reason::Muted).reason(), Some(Reason::Muted));
        assert_eq!(Outcome::Sent.reason(), Some(Reason::Sent));
        assert_eq!(Outcome::PendingJudge.reason(), None);
    }
}
