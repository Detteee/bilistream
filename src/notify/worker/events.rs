//! What a QQ event means for this worker: group rosters, the `@` path, the
//! assistant's turn, and the admin's private chat.

use super::pipeline::{Purpose, Sampling};
use super::*;
use crate::notify::qq::rich_message::RichContent;

/// Whether a line is a sticker for the transcript: an emoji-only message, or
/// a sticker attachment carrying no words. This only feeds the book's streak;
/// whether the line was addressed to the bot is decided elsewhere.
fn is_sticker(content: &str, attachment: Option<&gateway::Attachment>) -> bool {
    super::super::format::emoji_only(content)
        || (content.trim().is_empty() && attachment.is_some_and(gateway::Attachment::is_sticker))
}

/// What a quoted message said, scrubbed like a line of our own: its text, its
/// voice transcript when it had no text, and a mark for a picture we do not
/// fetch.
fn quoted_text(quote: &gateway::Quote) -> String {
    let content = super::super::format::plain_text(&quote.content);
    let heard = super::super::voice::heard(&content, quote.attachment.as_ref());
    match quote.attachment.as_ref() {
        Some(attachment) if attachment.is_image() => format!("{heard}[图片]").trim().to_string(),
        _ => heard,
    }
}

/// Stable Reason id for why the social layer said no (legacy Ignore → Reason).
fn ignore_reason(reason: participation::Ignore) -> &'static str {
    use super::pipeline::Reason;
    use participation::Ignore;
    match reason {
        Ignore::Disabled => Reason::AutoOff.id(),
        Ignore::Muted(_) => Reason::Muted.id(),
        Ignore::Sampled(_) => Reason::SampledOut.id(),
        Ignore::JudgeOff => Reason::JudgeOff.id(),
        Ignore::Sticker => Reason::StickerStreak.id(),
    }
}

fn log_reason(reason: super::pipeline::Reason, detail: &str) {
    let layer = reason.layer().id();
    let id = reason.id();
    let zh = reason.zh();
    match reason {
        super::pipeline::Reason::Sent
        | super::pipeline::Reason::JudgeNo
        | super::pipeline::Reason::JudgeFail
        | super::pipeline::Reason::StopPhrase
        | super::pipeline::Reason::BudgetHourly
        | super::pipeline::Reason::JudgeHourly
        | super::pipeline::Reason::StickerStreak => {
            tracing::info!(layer, reason = id, reason_zh = zh, "{detail}");
        }
        _ => {
            tracing::debug!(layer, reason = id, reason_zh = zh, "{detail}");
        }
    }
}

/// One group line the assistant is about to answer: what came in, and how it
/// got here. Bundling the tail keeps the shared door from taking eight
/// positional arguments, two of which are easy to swap by accident.
pub(super) struct Asked<'a> {
    pub(super) openid: &'a str,
    pub(super) msg_id: &'a str,
    pub(super) content: &'a str,
    pub(super) rich: Option<&'a Arc<RichContent>>,
    pub(super) attachment: Option<&'a gateway::Attachment>,
    pub(super) image: Option<super::super::llm::visual::Source>,
    pub(super) author: Option<&'a str>,
    /// What the judge thought the reply should say. Only the judged door has
    /// one, and only that door should pass it.
    pub(super) brief: Option<&'a super::super::llm::brief::Brief>,
    /// Force-Jev / post_bot / inflight arm produced this reply: shapes 【怎么聊】.
    pub(super) force_followup: bool,
    pub(super) purpose: Purpose,
    pub(super) sampling: Option<Sampling>,
    pub(super) judged_trigger: Option<super::super::llm::Trigger>,
    pub(super) usage_context: Option<&'a crate::ai_usage::UsageContext>,
}

/// The decision fields that move independently of its outcome. Bundled so
/// the ledger helper stays under clippy's argument ceiling and callers say
/// "planned" or "judged" instead of passing four positional flags.
struct DecisionNote<'a> {
    trigger: Option<super::super::llm::Trigger>,
    judged: bool,
    probability: Option<u32>,
    sampled_p: Option<f32>,
    intent: Option<&'a str>,
    post_bot_next: bool,
    inflight_followup: bool,
}

impl<'a> DecisionNote<'a> {
    fn planned(trigger: super::super::llm::Trigger) -> Self {
        Self {
            trigger: Some(trigger),
            judged: matches!(trigger, super::super::llm::Trigger::Judged),
            probability: None,
            sampled_p: None,
            intent: None,
            post_bot_next: false,
            inflight_followup: false,
        }
    }

    fn judged(probability: Option<u32>, intent: Option<&'a str>) -> Self {
        Self {
            trigger: Some(super::super::llm::Trigger::Judged),
            judged: true,
            probability,
            sampled_p: None,
            intent,
            post_bot_next: false,
            inflight_followup: false,
        }
    }

    fn dropped() -> Self {
        Self {
            trigger: None,
            judged: false,
            probability: None,
            sampled_p: None,
            intent: None,
            post_bot_next: false,
            inflight_followup: false,
        }
    }

    fn with_post_bot(mut self) -> Self {
        self.post_bot_next = true;
        self
    }

    fn with_sampling(mut self, p: f32) -> Self {
        self.sampled_p = Some(p);
        self
    }

    fn with_inflight(mut self) -> Self {
        self.inflight_followup = true;
        self
    }
}

/// Payload for the dedicated in-flight follow-up drain queue (not a wire event).
pub(super) struct InflightDrain {
    pub(super) openid: String,
    pub(super) msg_id: String,
    pub(super) author: Option<String>,
    pub(super) content: String,
    pub(super) rich: Option<Arc<RichContent>>,
    pub(super) attachment: Option<gateway::Attachment>,
    pub(super) image: Option<super::super::llm::visual::Source>,
    pub(super) signal: participation::Signal,
    pub(super) at: u64,
}

/// Take a non-expired follow-up as a drain payload (caller sends it).
fn take_inflight_drain(
    book: &mut participation::ParticipationBook,
    openid: &str,
    now: u64,
    ttl: u64,
) -> Option<InflightDrain> {
    match book.take_followup(openid, now, ttl) {
        Err(()) => {
            log_reason(
                super::pipeline::Reason::InflightExpired,
                "生成中续话已过期，不再快判",
            );
            None
        }
        Ok(None) => None,
        Ok(Some(slot)) => {
            let attachment = match (slot.attachment_content_type, slot.attachment_url) {
                (Some(content_type), Some(url)) => Some(gateway::Attachment {
                    content_type,
                    url,
                    asr: None,
                }),
                _ => None,
            };
            Some(InflightDrain {
                openid: openid.to_string(),
                msg_id: slot.msg_id,
                author: slot.author,
                content: slot.text,
                rich: slot.rich,
                attachment,
                image: slot.image,
                signal: slot.signal,
                at: now,
            })
        }
    }
}

/// Sync enqueue (worker thread / early judge exits). Drops on a full queue.
fn enqueue_inflight_drain(
    book: &mut participation::ParticipationBook,
    tx: &tokio::sync::mpsc::Sender<InflightDrain>,
    openid: &str,
    now: u64,
    ttl: u64,
) {
    if let Some(drain) = take_inflight_drain(book, openid, now, ttl) {
        if tx.try_send(drain).is_err() {
            tracing::debug!("生成中续话未能入队排水，已放弃");
        }
    }
}

impl Worker {
    fn group_learning_enabled(&self, openid: &str) -> bool {
        self.cfg.enabled
            && self
                .roster
                .assistant_target(openid)
                .is_some_and(|(local_id, _)| self.cfg.llm.learning_enabled(local_id))
    }

    fn group_chat_enabled(&self, openid: &str) -> bool {
        self.cfg.enabled
            && self
                .roster
                .assistant_target(openid)
                .is_some_and(|(local_id, _)| self.cfg.llm.chat_enabled(local_id))
    }

    fn group_silent(&self, openid: &str) -> bool {
        self.roster
            .query_target(openid)
            .is_some_and(|(local_id, _)| {
                self.cfg.llm.group_mode(local_id) == super::super::config::AssistantMode::Learn
            })
    }

    fn group_chat_guard(&self, openid: &str) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let settings = Arc::clone(&self.settings);
        let target = openid.to_owned();
        let expected = self
            .roster
            .assistant_target(openid)
            .map(|(local_id, _)| local_id);
        Arc::new(move || {
            settings.load().is_ok_and(|settings| {
                settings.config.0.enabled
                    && settings
                        .groups
                        .assistant_target(&target)
                        .is_some_and(|(local_id, _)| {
                            Some(local_id) == expected
                                && settings.config.0.llm.chat_enabled(local_id)
                        })
            })
        })
    }

    pub(super) async fn observe_member_name(
        &self,
        openid: &str,
        author: Option<&str>,
        observed: Option<&super::super::llm::memory::ObservedName>,
    ) {
        if !self.group_learning_enabled(openid) || !self.cfg.llm.members || !self.gateway_owner {
            return;
        }
        let Some((local_id, _)) = self.roster.assistant_target(openid) else {
            return;
        };
        let Some((author, observed)) = author.zip(observed) else {
            return;
        };
        let Some(permit) = self.owner_permit.clone().map(|permit| permit.assistant()) else {
            return;
        };
        let store = Arc::clone(&self.store);
        let settings = Arc::clone(&self.settings);
        let expected_group = openid.to_owned();
        let author = author.to_owned();
        let observed = observed.clone();
        let current = Arc::new(move || {
            permit.is_current()
                && settings.load().is_ok_and(|settings| {
                    settings.config.0.enabled
                        && settings.config.0.llm.learning_enabled(local_id)
                        && settings.config.0.llm.members
                        && settings
                            .groups
                            .assistant_target(&expected_group)
                            .is_some_and(|(current, _)| current == local_id)
                })
        });
        if !matches!(
            tokio::task::spawn_blocking(move || super::super::llm::memory::observe_member(
                &store, local_id, &author, observed, current,
            ))
            .await,
            Ok(Ok(_))
        ) {
            tracing::debug!("成员称呼保存未完成");
        }
    }

    pub(super) async fn observe_administrator_candidate(
        &self,
        openid: &str,
        author: Option<&str>,
        observed: Option<&super::super::llm::memory::ObservedName>,
        at: u64,
    ) {
        if !self.gateway_owner {
            return;
        }
        let Some((local_id, group)) = self
            .roster
            .groups
            .iter()
            .find(|group| group.openid == openid && group.present)
            .map(|group| (group.local_id, group.clone()))
        else {
            return;
        };
        let (Some(author), Some(origin), Some(permit)) = (
            author,
            super::super::llm::memory_binding::group_binding(&self.cfg, &group)
                .map(|binding| crate::notify::scope::Origin::QqGroup { local_id, binding }),
            self.owner_permit.clone(),
        ) else {
            return;
        };
        if !permit.is_current() {
            return;
        }
        let store = Arc::clone(&self.store);
        let settings = Arc::clone(&self.settings);
        let expected_group = openid.to_owned();
        let expected_app_id = self.cfg.qq.app_id.trim().to_owned();
        let current = Arc::new(move || {
            permit.is_current()
                && settings.load().is_ok_and(|settings| {
                    settings.config.0.enabled
                        && settings.config.0.qq.app_id.trim() == expected_app_id
                        && settings.groups.groups.iter().any(|group| {
                            group.local_id == local_id
                                && group.openid == expected_group
                                && group.present
                        })
                })
        });
        let author = author.to_owned();
        let observed = observed.cloned();
        let _ = tokio::task::spawn_blocking(move || {
            super::super::llm::administrator_candidates::observe(
                &store,
                origin,
                &author,
                observed.as_ref(),
                at,
                current,
            )
        })
        .await;
    }

    pub(super) fn group_sender(&self) -> Option<group_send::Sender> {
        Some(group_send::Sender {
            http: self.http.clone(),
            tokens: Arc::clone(&self.tokens),
            app_id: self.cfg.qq.app_id.clone(),
            secret: self.secret.clone()?,
            api_base: self.cfg.qq.api_base.clone(),
            token_url: self.cfg.qq.token_url.clone(),
            permit: Some(self.owner_permit.clone()?),
            current: None,
            active: Some(self.active_messages.clone()),
        })
    }

    /// A still-present group for this openid. 「查询」 is passive: the
    /// panel tick and 主动发言 only gate live notices.
    pub(super) fn roster_query_target(&self, openid: &str) -> Option<(u32, String)> {
        self.roster
            .query_target(openid)
            .map(|(local_id, target)| (local_id, target.to_string()))
    }

    /// Record what the gateway just told us about a group. Roster writes are
    /// small and this path is rare; failures only log.
    pub(super) fn note_group(&mut self, openid: &str, now: u64, change: GroupChange) {
        if matches!(change, GroupChange::Left) {
            self.participation
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .retain_images(|group| group != openid);
        }
        let result = match change {
            GroupChange::Discovered => {
                super::super::groups::discovered(&self.store, openid, now, &self.node_id)
            }
            GroupChange::Left => {
                super::super::groups::left(&self.store, openid, now, &self.node_id)
            }
            GroupChange::Rejected => {
                super::super::groups::rejected(&self.store, openid, now, &self.node_id)
            }
        };
        match result.and_then(|_| super::super::groups::load(&self.store)) {
            Ok(roster) => self.roster = roster,
            Err(error) => tracing::debug!("QQ 群名册更新失败 ({:?})", error.kind()),
        }
        if matches!(change, GroupChange::Discovered) {
            self.fetch_group_names(now);
        }
    }

    /// One @ in a group: 「查询」 gets the picture, anything else may get one
    /// assistant line. A query never reaches a relay, and an @ the assistant
    /// cannot answer stays silent exactly as before.
    ///
    /// The checks run in this order on purpose. Nothing before step four
    /// creates state, so a group with the assistant off never even grows a
    /// budget entry, and the two paths cannot spend each other's allowance.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn answer_group_at(
        &mut self,
        openid: &str,
        msg_id: &str,
        content: &str,
        attachment: Option<&gateway::Attachment>,
        quote: Option<&gateway::Quote>,
        author: Option<&str>,
        rich: Option<&Arc<RichContent>>,
        observed_name: Option<&super::super::llm::memory::ObservedName>,
        now: u64,
    ) {
        if !self.cfg.enabled || !self.gateway_owner {
            return;
        }
        let content = super::super::format::plain_text(content);
        if !self.group_learning_enabled(openid) {
            if !self.group_silent(openid)
                && matches!(
                    super::super::routing::group(
                        &content,
                        super::super::routing::Heard {
                            at: true,
                            ..Default::default()
                        },
                        &self.cfg.llm.aliases,
                    ),
                    super::super::routing::Group::Query
                )
            {
                self.answer_group_query(openid, msg_id, now);
            }
            return;
        }
        self.observe_group_image(openid, msg_id, &content, attachment, quote, rich, now);
        // Observe before any gate: the transcript is the judge's whole input,
        // and an `@` is the strongest reason the group is paying attention.
        let line = super::super::llm::room::LogLine::member(
            now,
            author,
            content.clone(),
            true,
            is_sticker(&content, attachment),
            msg_id,
        )
        .with_operation(super::super::routing::is_query(&content))
        .with_name(observed_name.cloned())
        .with_reply_to(quote.and_then(|quote| quote.ids.first().cloned()))
        .quoting(self.quoted(openid, quote))
        .with_rich(rich.map(|rich| rich.summary(200)));
        let entry = self
            .participation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry_from(openid, now, line, participation::Signal::Addressed, author);
        if self.entry_stops(entry) {
            return;
        }
        if !self.group_chat_enabled(openid) {
            return;
        }
        match super::super::routing::group(
            &content,
            super::super::routing::Heard {
                at: true,
                ..super::super::routing::Heard::default()
            },
            &self.cfg.llm.aliases,
        ) {
            super::super::routing::Group::Query => self.answer_group_query(openid, msg_id, now),
            _ => self.answer_group_chat(openid, msg_id, &content, attachment, author, rich, now),
        }
    }

    /// Log what the book said about an inbound line and tell the caller
    /// whether to stop here. A mute requested in this very line is a product
    /// rule, not a rate limit: it silences even an `@`, and the bot says
    /// nothing back (an acknowledgement would be the first thing the group
    /// asked it not to send).
    fn entry_stops(&self, entry: participation::Entry) -> bool {
        match entry {
            participation::Entry::Proceed => false,
            participation::Entry::Duplicate => true,
            participation::Entry::Muted { until, requested } => {
                if requested {
                    tracing::info!("QQ 群助手被要求安静，静默到 {until} 之前不再接话");
                } else {
                    tracing::debug!("QQ 群助手静默中（到 {until} 之前），忽略这条消息");
                }
                true
            }
        }
    }

    /// J-flight (PendingJudge) or R-flight (reply lease) for this conversation.
    fn conversation_inflight(&self, openid: &str) -> bool {
        let j_flight = self
            .participation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .judge_inflight(openid);
        if j_flight {
            return true;
        }
        let Some((local_id, _)) = self.roster.assistant_target(openid) else {
            return false;
        };
        let scope = super::super::llm::memory::Scope::Group(local_id);
        super::super::llm::memory::Memory::scope_busy(&self.llm_memory, scope)
    }

    /// Write the latest-one follow-up slot. Never consumes `post_bot_next` (D2).
    #[allow(clippy::too_many_arguments)]
    fn coalesce_inbound(
        &mut self,
        openid: &str,
        msg_id: &str,
        content: &str,
        signal: participation::Signal,
        author: Option<&str>,
        attachment: Option<&gateway::Attachment>,
        image: Option<super::super::llm::visual::Source>,
        rich: Option<&Arc<RichContent>>,
        now: u64,
    ) {
        let (ctype, url) = match attachment {
            Some(a) => (Some(a.content_type.as_str()), Some(a.url.as_str())),
            None => (None, None),
        };
        let supersede = self
            .participation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .capture_followup(
                openid, now, msg_id, content, signal, author, ctype, url, image, rich,
            );
        let reason = if supersede {
            super::pipeline::Reason::InflightSupersede
        } else {
            super::pipeline::Reason::InflightCoalesce
        };
        self.note_decision(
            openid,
            now,
            msg_id,
            DecisionNote::dropped().with_inflight(),
            participation::DecisionOutcome::Dropped(reason.id()),
        );
        log_reason(
            reason,
            if supersede {
                "生成中续话已更新为最新一句"
            } else {
                "生成中已记下句，落地后再判"
            },
        );
    }

    /// Apply one drained follow-up from the dedicated queue.
    pub(super) fn apply_inflight_drain(&mut self, drain: InflightDrain) {
        self.note_arrival(Chat::Group, &drain.openid, &drain.msg_id, drain.at);
        self.drain_inflight_followup(
            &drain.openid,
            &drain.msg_id,
            &drain.content,
            drain.attachment.as_ref(),
            drain.image,
            drain.author.as_deref(),
            drain.signal,
            drain.rich.as_ref(),
            drain.at,
        );
    }

    /// Test helper: pump pending drain payloads (direct handle_gateway_event
    /// tests do not run the supervisor select loop).
    #[cfg(test)]
    pub(super) fn pump_inflight_drains(&mut self) {
        while let Ok(drain) = self.inflight_drain_rx.try_recv() {
            self.apply_inflight_drain(drain);
        }
    }

    /// Drain path for a coalesced follow-up (dedicated drain queue).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn drain_inflight_followup(
        &mut self,
        openid: &str,
        msg_id: &str,
        content: &str,
        attachment: Option<&gateway::Attachment>,
        image: Option<super::super::llm::visual::Source>,
        author: Option<&str>,
        signal: participation::Signal,
        rich: Option<&Arc<RichContent>>,
        now: u64,
    ) {
        if !self.cfg.enabled || !self.gateway_owner || !self.group_chat_enabled(openid) {
            return;
        }
        // Line is already in the transcript from the capture-time entry().
        let local_id = self.roster.assistant_target(openid).map(|(id, _)| id);
        if signal.addressed() {
            // D3/D8: Answer + clear post_bot; never cancelled the R-flight.
            {
                let mut book = self
                    .participation
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let _ = book.plan(
                    openid,
                    now,
                    signal,
                    self.participation_gate(content, local_id),
                );
            }
            let trigger = signal
                .trigger()
                .unwrap_or(super::super::llm::Trigger::Mention);
            self.note_decision(
                openid,
                now,
                msg_id,
                DecisionNote::planned(trigger).with_inflight(),
                participation::DecisionOutcome::Pending,
            );
            self.shared_tail(
                Asked {
                    openid,
                    msg_id,
                    content,
                    rich,
                    attachment,
                    image,
                    author,
                    brief: None,
                    force_followup: false,
                    purpose: Purpose::Conversation,
                    sampling: None,
                    judged_trigger: None,
                    usage_context: None,
                },
                trigger,
                now,
            );
            return;
        }
        // Non-@: Force-Jev even if post_bot was consumed by the flight msg (D3).
        {
            let mut book = self
                .participation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            book.arm_force_jev_once(openid, now);
        }
        let gate = self.participation_gate(content, local_id);
        let (plan, post_bot_armed_at, inflight) = {
            let mut book = self
                .participation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let armed_at = book.post_bot_armed_at(openid);
            let plan = book.plan(openid, now, signal, gate);
            let armed_for_jev = match &plan {
                participation::Plan::AskJudge(_) => armed_at,
                _ => None,
            };
            (plan, armed_for_jev, true)
        };
        let _ = inflight;
        match plan {
            participation::Plan::Ignore(reason) => {
                if signal != participation::Signal::Skip
                    || matches!(reason, participation::Ignore::Sampled(_))
                {
                    let note = match reason {
                        participation::Ignore::Sampled(p) => {
                            DecisionNote::dropped().with_sampling(p)
                        }
                        _ => DecisionNote::dropped(),
                    };
                    self.note_decision(
                        openid,
                        now,
                        msg_id,
                        note.with_inflight(),
                        participation::DecisionOutcome::Dropped(ignore_reason(reason)),
                    );
                }
                self.log_plan_ignore(reason);
            }
            participation::Plan::AskJudge(snapshot) => {
                self.note_decision(
                    openid,
                    now,
                    msg_id,
                    DecisionNote::dropped()
                        .with_sampling(snapshot.sampled_p)
                        .with_inflight(),
                    participation::DecisionOutcome::Pending,
                );
                // Q3: reuse post_bot_jev id when armed; otherwise judge path
                // reasons; always stamp inflight_followup flag.
                if post_bot_armed_at.is_some() {
                    log_reason(
                        super::pipeline::Reason::PostBotJev,
                        "续话快判（出站武装仍有效）",
                    );
                } else {
                    log_reason(
                        super::pipeline::Reason::PostBotJev,
                        "续话快判（飞行句已耗武装，仍 Force-Jev）",
                    );
                }
                if let Err(reason) = self.judge_preflight(openid, content, snapshot.now) {
                    if let Some(armed_at) = post_bot_armed_at {
                        self.participation
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .consume_post_bot_at(openid, armed_at);
                    }
                    let note = if post_bot_armed_at.is_some() {
                        DecisionNote::dropped().with_post_bot().with_inflight()
                    } else {
                        DecisionNote::dropped().with_inflight()
                    };
                    self.note_decision(
                        openid,
                        now,
                        msg_id,
                        note,
                        participation::DecisionOutcome::Dropped(reason.id()),
                    );
                    self.note_judge_limit(openid, msg_id, now, reason);
                    log_reason(reason, "续话快判预检未过");
                    return;
                }
                let note = if post_bot_armed_at.is_some() {
                    DecisionNote::judged(None, None)
                        .with_post_bot()
                        .with_inflight()
                } else {
                    DecisionNote::judged(None, None).with_inflight()
                };
                self.note_decision(
                    openid,
                    now,
                    msg_id,
                    note,
                    participation::DecisionOutcome::Pending,
                );
                self.participation
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .set_judge_inflight(openid, now, true);
                self.spawn_judge(
                    openid,
                    msg_id,
                    content,
                    snapshot,
                    attachment,
                    image,
                    author,
                    post_bot_armed_at,
                    true,
                    Some("inflight_drain"),
                    rich,
                );
            }
            participation::Plan::Answer(answer) => {
                // Force-Jev should not Answer; if plan somehow did, still reply.
                self.note_decision(
                    openid,
                    now,
                    msg_id,
                    DecisionNote::planned(answer.trigger).with_inflight(),
                    participation::DecisionOutcome::Pending,
                );
                self.answer_group_line(
                    Asked {
                        openid,
                        msg_id,
                        content,
                        rich,
                        attachment,
                        image,
                        author,
                        brief: None,
                        force_followup: false,
                        purpose: answer.purpose,
                        sampling: None,
                        judged_trigger: None,
                        usage_context: None,
                    },
                    answer.trigger,
                    now,
                );
            }
        }
    }

    /// The panel's decision ledger. One row per candidate line, updated in
    /// place as it moves from planned to judged to sent/dropped.
    fn note_decision(
        &self,
        group: &str,
        now: u64,
        msg_id: &str,
        note: DecisionNote<'_>,
        outcome: participation::DecisionOutcome,
    ) {
        let mut book = self
            .participation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        book.note_decision(
            group,
            now,
            msg_id,
            note.trigger,
            note.judged,
            note.probability,
            note.intent,
            outcome,
            note.post_bot_next,
            note.inflight_followup,
        );
        if let Some(p) = note.sampled_p {
            book.note_sampled(group, msg_id, p);
        }
        book.note_policy(group, msg_id, None, self.cfg.llm.talk.value(), None);
    }

    fn drop_decision(&self, group: &str, now: u64, msg_id: &str, reason: &'static str) {
        self.note_decision(
            group,
            now,
            msg_id,
            DecisionNote::dropped(),
            participation::DecisionOutcome::Dropped(reason),
        );
    }

    /// The one exit every assistant reply goes through. `llm::run` is the
    /// authority on whether anything was actually sent; only then does the
    /// book learn about it (transcript, density, fatigue and continuation).
    /// The task-start debit has already committed; later failure retains it.
    fn spawn_reply(
        &self,
        group: &str,
        msg_id: &str,
        trigger: super::super::llm::Trigger,
        job: super::super::llm::Job,
        purpose: Purpose,
    ) {
        let book = Arc::clone(&self.participation);
        let tx = self.inflight_drain_tx.clone();
        let ttl = self.cfg.llm.post_bot_judge_secs();
        let group = group.to_string();
        let msg_id = msg_id.to_string();
        let sender = job.sender.clone();
        tokio::spawn(async move {
            let settle =
                |book: &mut participation::ParticipationBook, now: u64| -> Option<InflightDrain> {
                    take_inflight_drain(book, &group, now, ttl)
                };
            {
                let mut book = book.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                book.note_activity(
                    &group,
                    super::now_secs(),
                    &msg_id,
                    participation::ProcessStage::Reply,
                    participation::ProcessActivity::Generating,
                );
            }
            let Some(text) = super::super::llm::run(job).await else {
                if !sender.is_current() {
                    return;
                }
                let now = super::now_secs();
                let event = {
                    let mut book = book.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                    book.note_decision(
                        &group,
                        now,
                        &msg_id,
                        None,
                        false,
                        None,
                        None,
                        participation::DecisionOutcome::Dropped(
                            super::pipeline::Reason::SendFailed.id(),
                        ),
                        false,
                        false,
                    );
                    settle(&mut book, now)
                };
                if let Some(drain) = event {
                    let _ = tx.send(drain).await;
                }
                return;
            };
            if !sender.is_current() {
                return;
            }
            let now = super::now_secs();
            let event = {
                let mut book = book.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                book.note_activity(
                    &group,
                    now,
                    &msg_id,
                    participation::ProcessStage::Reply,
                    participation::ProcessActivity::Sending,
                );
                book.record_reply(&group, now, trigger, purpose, &msg_id, &text);
                book.note_decision(
                    &group,
                    now,
                    &msg_id,
                    Some(trigger),
                    false,
                    None,
                    None,
                    participation::DecisionOutcome::Sent,
                    false,
                    false,
                );
                settle(&mut book, now)
            };
            if let Some(drain) = event {
                let _ = tx.send(drain).await;
            }
        });
    }

    /// The room transcript for the reply prompt. The current message is
    /// already the last user turn, so it is left out of the reference block.
    fn transcript_for(
        &self,
        group: &str,
        msg_id: &str,
        now: u64,
    ) -> super::super::llm::room::Transcript {
        let budget = super::super::llm::room::TranscriptBudget::from_config(&self.cfg.llm.memory);
        self.participation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .transcript(group, msg_id, now, budget)
    }

    /// What the line that opened this turn quoted. Read back from the
    /// transcript, so the judged and drained paths get it without carrying it.
    fn quote_of(&self, group: &str, msg_id: &str) -> Option<super::super::llm::room::Quoted> {
        self.participation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .quote_of(group, msg_id)
    }

    #[allow(clippy::too_many_arguments)]
    fn observe_group_image(
        &self,
        group: &str,
        msg_id: &str,
        content: &str,
        attachment: Option<&gateway::Attachment>,
        quote: Option<&gateway::Quote>,
        rich: Option<&Arc<RichContent>>,
        now: u64,
    ) {
        let learning_binding = self
            .roster
            .assistant_target(group)
            .and_then(|(local_id, _)| {
                let binding = super::super::llm::memory_binding::snapshot(
                    &self.store,
                    super::super::llm::memory::Scope::Group(local_id),
                    (0, 0, 0, 0),
                )
                .ok()?;
                super::super::llm::learner::input::binding_key(&self.store, &binding)
            });
        let mut book = self.participation.lock().unwrap_or_else(|p| p.into_inner());
        book.bind_learning(group, learning_binding, now);
        if self.group_learning_enabled(group) {
            // A newly shared record/card/media source is not a follow-up to
            // an unrelated previous image. An unavailable quote already has
            // exactly the desired behavior: no guessed image association.
            let unavailable = gateway::Quote::default();
            let quote = quote.or_else(|| rich.map(|_| &unavailable));
            book.observe_image(group, msg_id, content, attachment, quote, now);
        } else {
            book.retain_images(|candidate| candidate != group);
        }
    }

    fn selected_image(
        &self,
        group: &str,
        msg_id: &str,
    ) -> Option<super::super::llm::visual::Source> {
        self.participation
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .image_for(group, msg_id)
    }

    /// The quote as the transcript keeps it, and whether it is a quote of us:
    /// its handle is one QQ gave a message of ours, or, when the handle is
    /// unknown, its words are one of our recent lines.
    fn quoted(
        &self,
        openid: &str,
        quote: Option<&gateway::Quote>,
    ) -> Option<super::super::llm::room::Quoted> {
        let quote = quote?;
        let text = quoted_text(quote);
        let by_id = self
            .roster
            .assistant_target(openid)
            .is_some_and(|(local_id, _)| {
                let scope = super::super::llm::memory::Scope::Group(local_id);
                let memory = super::super::llm::memory::lock(&self.llm_memory);
                quote.ids.iter().any(|id| memory.was_said(scope, id))
            });
        let ours = by_id
            || self
                .participation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .said_by_bot(openid, &text);
        Some(super::super::llm::room::Quoted { text, ours })
    }

    /// 「查询」 from a group the bot is in: one passive reply, rate limited
    /// per group. The first @ after a find must answer; ticking is for 开播.
    pub(super) fn answer_group_query(&mut self, openid: &str, msg_id: &str, now: u64) {
        let Some((local_id, target)) = self.roster_query_target(openid) else {
            return;
        };
        if self.group_silent(openid) {
            return;
        }
        if !matches!(
            self.group_queries
                .entry(openid.to_string())
                .or_default()
                .allow(now, GROUP_QUERY_MIN_SECS, GROUP_QUERY_PER_HOUR),
            super::budget::Allowed::Ok
        ) {
            tracing::debug!("QQ 群查询过于频繁，已忽略");
            return;
        }
        let Some(sender) = self.group_sender() else {
            return;
        };
        let settings = Arc::clone(&self.settings);
        let expected = target.clone();
        let sender = sender.with_current(Arc::new(move || {
            settings.load().is_ok_and(|settings| {
                settings.config.0.enabled
                    && settings.config.0.llm.group_mode(local_id)
                        != super::super::config::AssistantMode::Learn
                    && settings
                        .groups
                        .query_target(&expected)
                        .is_some_and(|(current_id, _)| current_id == local_id)
            })
        }));
        let Some(reply) = self.open_reply(Chat::Group, openid, msg_id, now) else {
            return;
        };
        let outbound::Reply::Passive(ticket) = reply else {
            // A query answers the question that was asked; it is never pushed
            // into a group that has stopped waiting.
            return;
        };
        tokio::spawn(async move {
            group_send::answer_query(&sender, &target, &ticket).await;
        });
    }

    /// A non-query @ in a group that ticked the assistant: thin wrapper over
    /// [`Self::shared_tail`] so `@` and non-`@` cannot drift (H4).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn answer_group_chat(
        &mut self,
        openid: &str,
        msg_id: &str,
        content: &str,
        attachment: Option<&gateway::Attachment>,
        author: Option<&str>,
        rich: Option<&Arc<RichContent>>,
        now: u64,
    ) {
        if !self.group_chat_enabled(openid) {
            return;
        }
        // D8: @ during J/R-flight does not cancel the flight — coalesce, drain Answer.
        if self.conversation_inflight(openid) {
            self.coalesce_inbound(
                openid,
                msg_id,
                content,
                participation::Signal::Addressed,
                author,
                attachment,
                None,
                rich,
                now,
            );
            return;
        }
        self.shared_tail(
            Asked {
                openid,
                msg_id,
                content,
                rich,
                attachment,
                image: None,
                author,
                brief: None,
                force_followup: false,
                purpose: Purpose::Conversation,
                sampling: None,
                judged_trigger: None,
                usage_context: None,
            },
            super::super::llm::Trigger::Mention,
            now,
        );
    }

    /// The assistant answering the admin in private chat.
    ///
    /// The caller has already checked that this is the bound admin
    /// (`config.qq.admin_openid`) — QQ group owners and admins are a different
    /// thing and never reach this branch. Three gates stay here: the panel's
    /// `admin 私聊` switch, a ready relay, and a budget of its own, so a
    /// private conversation can never eat the window a group `@` needs.
    /// Remember that this inbound message can lend passive replies later.
    pub(super) fn note_arrival(&mut self, chat: Chat, session: &str, msg_id: &str, now: u64) {
        self.gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .record(now, chat, session, msg_id);
    }

    /// Ask the outbound gate what this reply is allowed to be.
    ///
    /// `None` means "not now": the caller returns without spawning a job. A
    /// spent passive window is not the end for a group — an active push is
    /// allowed through the shared message limiter — but it is the end in private
    /// chat, where an unprompted message would be a different kind of thing.
    pub(super) fn open_reply(
        &mut self,
        chat: Chat,
        session: &str,
        msg_id: &str,
        now: u64,
    ) -> Option<Reply> {
        let mut gate = self
            .gate
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let reply = match gate.admit_passive(now, chat, session, Some(msg_id)) {
            Ok(ticket) => Some(Reply::Passive(ticket)),
            Err(outbound::Denied::Cooldown { wait }) => {
                tracing::debug!("QQ 出站冷却中（还有 {wait} 秒），本条不回复");
                None
            }
            Err(denied) => {
                if matches!(chat, Chat::Group)
                    && self.control_allows(super::super::bot_control::Path::Active, now)
                    && gate.admit_active(now, session).is_ok()
                {
                    tracing::info!("QQ 群被动回复已用尽（{denied:?}），改发主动消息");
                    Some(Reply::Active)
                } else {
                    tracing::debug!("QQ 出站闸门拒绝（{denied:?}），本条不回复");
                    None
                }
            }
        };
        drop(gate);
        reply
    }

    /// The same role plan feeds private chat, group replies and live captions.
    /// Reply and Image View keep their independent selections.
    fn routes_for(&self) -> super::super::llm::ReplyPlan {
        super::super::llm::plan_routes(&self.cfg.llm, &self.llm_providers)
    }

    pub(super) fn reply_deadline(
        &self,
        chat: Chat,
        session: &str,
        reply: &Reply,
    ) -> tokio::time::Instant {
        let remaining = match reply {
            Reply::Passive(ticket) => self
                .gate
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .remaining_window(super::now_secs(), chat, session, ticket),
            // An active answer has no passive expiry, but must stay bounded
            // by the same group-response window rather than run indefinitely.
            Reply::Active => outbound::PASSIVE_WINDOW_GROUP,
        };
        tokio::time::Instant::now()
            + std::time::Duration::from_secs(remaining.saturating_sub(super::SEND_CAP_SECS))
    }

    /// Say out loud when a message carried something we cannot hand over: a
    /// sticker type we do not recognise is a bug report waiting for a log line,
    /// and it is invisible from the panel otherwise.
    pub(super) fn note_attachment(attachment: Option<&gateway::Attachment>) {
        let Some(attachment) = attachment else {
            return;
        };
        if !attachment.is_image()
            && !attachment.is_voice()
            && !attachment.content_type.starts_with("video/")
        {
            tracing::info!(
                "QQ 消息带的附件类型没认出来：{}（这条不会送给模型）",
                attachment.content_type
            );
        }
    }

    pub(super) fn sticker_catalog(
        &self,
        scope: super::super::llm::memory::Scope,
        query: &str,
    ) -> super::super::stickers::Catalog {
        if self.cfg.llm.stickers && super::super::bot_profile::resources_allowed(&self.store) {
            let local_id = match scope {
                super::super::llm::memory::Scope::Group(id) => Some(id),
                super::super::llm::memory::Scope::Direct
                | super::super::llm::memory::Scope::Bilibili(_) => None,
            };
            super::super::stickers::catalog_for(&self.store, local_id, query)
        } else {
            super::super::stickers::Catalog::default()
        }
    }

    pub(super) fn answer_private_chat(
        &mut self,
        openid: &str,
        msg_id: &str,
        content: &str,
        attachment: Option<&gateway::Attachment>,
        rich: Option<&Arc<RichContent>>,
        now: u64,
    ) {
        Self::note_attachment(attachment);
        if !self.control_baseline
            || !self.cfg.llm.direct
            || !self.control_allows(super::super::bot_control::Path::Direct, now)
        {
            return;
        }
        let Some(direct_binding) = self.direct_binding.clone() else {
            return;
        };
        if !super::super::llm::ready(&self.cfg.llm, &self.llm_providers) {
            return;
        }
        if !matches!(
            self.llm_direct
                .allow(now, LLM_DIRECT_MIN_SECS, LLM_DIRECT_PER_HOUR),
            super::budget::Allowed::Ok
        ) {
            tracing::debug!("QQ 助手私聊过于频繁，已忽略");
            return;
        }
        let scope = super::super::llm::memory::Scope::Direct;
        let Some(lease) = super::super::llm::memory::Memory::begin(&self.llm_memory, scope) else {
            tracing::debug!("QQ 助手已有回复在跑，已忽略");
            return;
        };
        let Some(sender) = self.group_sender() else {
            return;
        };
        // A picture in private chat is the same picture: it reaches the model
        // exactly as a group image does.
        let image_url = attachment
            .filter(|attachment| attachment.is_image())
            .map(|attachment| attachment.url.clone());
        let plan = self.routes_for();
        if plan.reply.is_empty() {
            return;
        }
        // Claim the next sequence number *now*, not inside the spawned job:
        // `deliver_live` may push a pending 开播 into this same passive window
        // before the job gets to send, and two replies carrying `msg_seq: 1`
        // means QQ drops one of them.
        let msg_seq = self
            .passive
            .as_mut()
            .map(|passive| {
                passive.replies_used += 1;
                passive.replies_used
            })
            .unwrap_or(1);
        // Private chat keeps its own passive counter (`self.passive`): the
        // notification sink and `deliver_live` spend from it too, and two
        // counters over one platform budget would drift apart. The gate is
        // still told what QQ answered, so a throttle pauses group replies.
        let reply = Reply::Passive(outbound::Ticket {
            msg_id: msg_id.to_string(),
            seq: msg_seq,
        });
        let job = super::super::llm::Job {
            sender: sender.assistant(),
            http: self.llm_http.clone(),
            plan,
            deadline: self.reply_deadline(Chat::C2c, openid, &reply),
            search: super::super::llm::search_of(&self.cfg.llm, &self.llm_search_keys),
            tools_cfg: self.cfg.llm.tools.clone(),
            store: Arc::clone(&self.store),
            settings: Arc::clone(&self.settings),
            memory: Arc::clone(&self.llm_memory),
            lease,
            direct_binding: Some(direct_binding),
            scope,
            openid: openid.to_string(),
            reply,
            gate: Arc::clone(&self.gate),
            user_text: content.to_string(),
            rich: rich.cloned(),
            // Private chat is someone talking to the bot directly: as
            // addressed as an `@`, so it keeps the full-length budget.
            trigger: super::super::llm::Trigger::Mention,
            purpose: Purpose::Conversation,
            usage_context: None,
            // Member profiles are per group: the panel lists them by group, and
            // one-to-one talk never becomes a group's profile.
            speaker: None,
            members: false,
            image_url,
            group_image: None,
            pins: self.cfg.llm.pins.clone(),
            // Private chat builds no episodes; `run` also refuses to distil a
            // non-group scope, so this switch only saves the work.
            sources: super::super::llm::knowledge::SourcePlan::of(&self.cfg.llm),
            // Private chat has no room transcript, and no judge behind it.
            transcript: super::super::llm::room::Transcript::default(),
            quote: None,
            brief: None,
            stickers: self.sticker_catalog(scope, content),
            memory_cfg: self.cfg.llm.memory.clone(),
            now,
            force_followup: false,
        };
        self.direct_task = Some(tokio::spawn(super::super::llm::run(job)).abort_handle());
    }

    /// A message in a group whose owner widened the message range.
    ///
    /// Two ways in. An `@` gets exactly the same gate as [`Self::answer_group_at`]
    /// — 查询, pictures, voice and the assistant all work — because these groups
    /// deliver the mention as markup in the body rather than as its own event.
    /// Everything else stays strict: silence is the default, and only two
    /// deterministic claims get through, its name in the text or a quote of
    /// something it said.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn answer_group_message(
        &mut self,
        openid: &str,
        msg_id: &str,
        content: &str,
        author_bot: bool,
        quote: Option<&gateway::Quote>,
        attachment: Option<&gateway::Attachment>,
        mentions_bot: bool,
        author: Option<&str>,
        rich: Option<&Arc<RichContent>>,
        observed_name: Option<&super::super::llm::memory::ObservedName>,
        now: u64,
    ) {
        if author_bot {
            if !self.group_learning_enabled(openid) {
                return;
            }
            // Another bot is part of the room the judge reads — its lines are
            // what the humans are reacting to — but it never triggers us.
            let line = super::super::llm::room::LogLine::other_bot(
                now,
                super::super::format::plain_text(content),
                msg_id,
            )
            .with_rich(rich.map(|rich| rich.summary(200)));
            self.participation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .observe_other_bot(openid, now, line);
            return;
        }
        if !self.cfg.enabled || !self.gateway_owner {
            return;
        }
        // The mention is judged on the raw body — the markup *is* the mention —
        // and only then stripped, so 查询 and the name match read what the
        // member typed instead of an id they never wrote.
        let addressed =
            mentions_bot || super::super::routing::mentions(content, &self.cfg.qq.app_id);
        let content = super::super::format::plain_text(content);
        if !self.group_learning_enabled(openid) {
            if addressed && !self.group_silent(openid) {
                let heard = super::super::voice::heard(&content, attachment);
                if matches!(
                    super::super::routing::group(
                        &heard,
                        super::super::routing::Heard {
                            at: true,
                            ..Default::default()
                        },
                        &self.cfg.llm.aliases,
                    ),
                    super::super::routing::Group::Query
                ) {
                    self.answer_group_query(openid, msg_id, now);
                }
            }
            return;
        }
        self.observe_group_image(openid, msg_id, &content, attachment, quote, rich, now);
        let sticker = is_sticker(&content, attachment);
        let quoted = self.quoted(openid, quote);
        if !self.group_chat_enabled(openid) {
            let line = super::super::llm::room::LogLine::member(
                now, author, &content, addressed, sticker, msg_id,
            )
            .with_operation(super::super::routing::is_query(&content))
            .with_name(observed_name.cloned())
            .with_reply_to(quote.and_then(|quote| quote.ids.first().cloned()))
            .quoting(quoted)
            .with_rich(rich.map(|rich| rich.summary(200)));
            self.participation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .entry_from(
                    openid,
                    now,
                    line,
                    if addressed {
                        participation::Signal::Addressed
                    } else {
                        participation::Signal::Skip
                    },
                    author,
                );
            return;
        }
        if addressed {
            // One observation for the transcript, whether this line came in as
            // an `@` or as a full-message event: the book dedupes by msg id.
            let line = super::super::llm::room::LogLine::member(
                now,
                author,
                content.clone(),
                true,
                sticker,
                msg_id,
            )
            .with_operation(super::super::routing::is_query(&content))
            .with_name(observed_name.cloned())
            .with_reply_to(quote.and_then(|quote| quote.ids.first().cloned()))
            .quoting(quoted)
            .with_rich(rich.map(|rich| rich.summary(200)));
            let entry = self
                .participation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .entry_from(openid, now, line, participation::Signal::Addressed, author);
            if self.entry_stops(entry) {
                return;
            }
            let heard = super::super::voice::heard(&content, attachment);
            let heard_at = super::super::routing::Heard {
                at: true,
                ..super::super::routing::Heard::default()
            };
            match super::super::routing::group(&heard, heard_at, &self.cfg.llm.aliases) {
                super::super::routing::Group::Query => self.answer_group_query(openid, msg_id, now),
                _ => self.answer_group_chat(openid, msg_id, &heard, attachment, author, rich, now),
            }
            return;
        }
        // Everything below is the automatic door. The assistant must be ticked
        // for this group before a line can cost a decision at all; unticked
        // groups still exist in the transcript (with no attention bump) so a
        // group that gets ticked later has some context.
        let Some((local_id, _target)) = self.roster.assistant_target(openid) else {
            let line = super::super::llm::room::LogLine::member(
                now,
                author,
                content.clone(),
                false,
                sticker,
                msg_id,
            )
            .with_operation(super::super::routing::is_query(&content))
            .with_name(observed_name.cloned())
            .with_reply_to(quote.and_then(|quote| quote.ids.first().cloned()))
            .quoting(quoted)
            .with_rich(rich.map(|rich| rich.summary(200)));
            self.participation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .entry_from(openid, now, line, participation::Signal::Skip, author);
            return;
        };
        let scope = super::super::llm::memory::Scope::Group(local_id);
        // A picture with no words is the shape of a sticker: people drop them as
        // punctuation rather than as a way to start a conversation. Answering
        // every one of those reads as a parrot, so the probability door charges
        // double for them. A direct call is still taken at face value.
        let bare_picture =
            content.trim().is_empty() && attachment.is_some_and(|attachment| attachment.is_image());
        let wake = &self.cfg.llm.wake;
        let judge_ready = self.judge_ready();
        let (signal, already_answered) = {
            let memory = super::super::llm::memory::lock(&self.llm_memory);
            let heard = super::super::routing::Heard {
                at: false,
                // The same message already arrived as an `@` and was answered
                // there; answering twice is the one duplicate people notice.
                answered: memory.was_asked_at(scope, msg_id, now),
                replied_to_bot: quoted.as_ref().is_some_and(|quote| quote.ours),
            };
            let decided = super::super::routing::group(&content, heard, &self.cfg.llm.aliases);
            // The name door can be shut by the operator; the other two are the
            // wider doors and only get consulted when nothing else matched.
            let decided = match decided {
                super::super::routing::Group::NameHit if !wake.name && !judge_ready => {
                    super::super::routing::Group::Skip
                }
                super::super::routing::Group::Skip if !judge_ready && wake.expands() => {
                    super::super::routing::unprompted(
                        &content,
                        super::super::routing::Unprompted {
                            topic: wake.topic,
                            keywords: &wake.keywords,
                            permille: if super::super::routing::priced(wake.permille, bare_picture)
                                > 0
                            {
                                1000
                            } else {
                                0
                            },
                        },
                        0,
                    )
                }
                other => other,
            };
            let signal = match decided {
                super::super::routing::Group::ReplyToBot => participation::Signal::ReplyToBot,
                super::super::routing::Group::NameHit => participation::Signal::NameHit,
                super::super::routing::Group::TopicHit => participation::Signal::TopicHit,
                super::super::routing::Group::Chance => participation::Signal::Chance,
                _ => participation::Signal::Skip,
            };
            (signal, heard.answered)
        };
        // Observe even a duplicate: the transcript should say the group said
        // it. It is only the deciding that stops here.
        let line = super::super::llm::room::LogLine::member(
            now,
            author,
            content.clone(),
            false,
            sticker,
            msg_id,
        )
        .with_operation(super::super::routing::is_query(&content))
        .with_name(observed_name.cloned())
        .with_reply_to(quote.and_then(|quote| quote.ids.first().cloned()))
        .quoting(quoted)
        .with_rich(rich.map(|rich| rich.summary(200)));
        let entry = self
            .participation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry_from(openid, now, line, signal, author);
        if self.entry_stops(entry) {
            return;
        }
        if already_answered {
            tracing::debug!("这条消息已经作为 @ 回答过，不再走自动路径");
            return;
        }
        let post_bot_ttl = self.cfg.llm.post_bot_judge_secs();
        let gate = self.participation_gate(&content, Some(local_id));
        let (plan, post_bot_armed_at) = {
            let mut book = self
                .participation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if book.expire_post_bot(openid, now, post_bot_ttl) {
                log_reason(
                    super::pipeline::Reason::PostBotExpired,
                    "出站待判已过期，按普通梯子",
                );
            }
            let armed_at = book.post_bot_armed_at(openid);
            let plan = book.plan(openid, now, signal, gate);
            // D3 Answer may have cleared the arm inside plan; keep the snap
            // only when we still intend to force Jev on this line.
            let armed_for_jev = match &plan {
                participation::Plan::AskJudge(_) => armed_at,
                _ => None,
            };
            (plan, armed_for_jev)
        };
        // P0-a: while J/R-flight, coalesce Answer|AskJudge instead of parallel spawn.
        if matches!(
            plan,
            participation::Plan::AskJudge(_) | participation::Plan::Answer(_)
        ) && self.conversation_inflight(openid)
        {
            self.coalesce_inbound(
                openid, msg_id, &content, signal, author, attachment, None, rich, now,
            );
            return;
        }
        match plan {
            participation::Plan::Ignore(reason) => {
                if signal != participation::Signal::Skip
                    || matches!(reason, participation::Ignore::Sampled(_))
                {
                    let note = match reason {
                        participation::Ignore::Sampled(p) => {
                            DecisionNote::dropped().with_sampling(p)
                        }
                        _ => DecisionNote::dropped(),
                    };
                    self.note_decision(
                        openid,
                        now,
                        msg_id,
                        note,
                        participation::DecisionOutcome::Dropped(ignore_reason(reason)),
                    );
                }
                self.log_plan_ignore(reason);
            }
            participation::Plan::AskJudge(snapshot) => {
                self.note_decision(
                    openid,
                    now,
                    msg_id,
                    DecisionNote::dropped().with_sampling(snapshot.sampled_p),
                    participation::DecisionOutcome::Pending,
                );
                if post_bot_armed_at.is_some() {
                    log_reason(super::pipeline::Reason::PostBotJev, "出站后下一句进入快判");
                }
                // Preflight before PendingJudge (P0): short / off / key / rate.
                if let Err(reason) = self.judge_preflight(openid, &content, snapshot.now) {
                    if let Some(armed_at) = post_bot_armed_at {
                        self.participation
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .consume_post_bot_at(openid, armed_at);
                    }
                    let note = if post_bot_armed_at.is_some() {
                        DecisionNote::dropped().with_post_bot()
                    } else {
                        DecisionNote::dropped()
                    };
                    self.note_decision(
                        openid,
                        now,
                        msg_id,
                        note,
                        participation::DecisionOutcome::Dropped(reason.id()),
                    );
                    self.note_judge_limit(openid, msg_id, now, reason);
                    log_reason(reason, "接话判定预检未过");
                    return;
                }
                let note = if post_bot_armed_at.is_some() {
                    DecisionNote::judged(None, None).with_post_bot()
                } else {
                    DecisionNote::judged(None, None)
                };
                self.note_decision(
                    openid,
                    now,
                    msg_id,
                    note,
                    participation::DecisionOutcome::Pending,
                );
                self.participation
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .set_judge_inflight(openid, now, true);
                let followup_arm = post_bot_armed_at.is_some();
                self.spawn_judge(
                    openid,
                    msg_id,
                    &content,
                    snapshot,
                    attachment,
                    self.selected_image(openid, msg_id),
                    author,
                    post_bot_armed_at,
                    followup_arm,
                    followup_arm.then_some("force_jev"),
                    rich,
                );
            }
            participation::Plan::Answer(answer) => {
                self.note_decision(
                    openid,
                    now,
                    msg_id,
                    DecisionNote::planned(answer.trigger),
                    participation::DecisionOutcome::Pending,
                );
                self.answer_group_line(
                    Asked {
                        openid,
                        msg_id,
                        content: &content,
                        rich,
                        attachment,
                        image: None,
                        author,
                        brief: None,
                        force_followup: false,
                        purpose: answer.purpose,
                        sampling: None,
                        judged_trigger: None,
                        usage_context: None,
                    },
                    answer.trigger,
                    now,
                )
            }
        }
    }

    /// The judge switch is enough here: a missing address or key is reported
    /// by `spawn_judge` (and then stays silent), and answering unjudged would
    /// be the wrong fallback for a group that asked for judgement.
    fn judge_ready(&self) -> bool {
        self.cfg.llm.decide.enabled
    }

    fn participation_gate(&self, content: &str, local_id: Option<u32>) -> participation::Gate {
        let llm = &self.cfg.llm;
        participation::Gate {
            auto: llm.auto,
            judge_ready: self.judge_ready(),
            post_bot_ttl: llm.post_bot_judge_secs(),
            talk: llm.talk,
            hints: super::super::llm::decide::Hints {
                named: super::super::routing::calls_bot(content, &llm.aliases),
                topic: super::super::routing::asks_about_stream(content, &llm.wake.keywords),
                question: super::super::routing::reads_as_question(content),
                memes: super::super::llm::meme::terms_in_with_sources(
                    &self.store,
                    content,
                    local_id,
                    &super::super::llm::knowledge::SourcePlan::of(llm),
                ),
            },
            roll: self.draw_sample(),
        }
    }

    fn draw_sample(&self) -> f32 {
        #[cfg(test)]
        if let Some(roll) = self.sample_roll {
            return roll;
        }
        participation::draw_sample()
    }

    /// One line for why the automatic door stayed shut. Kept out of
    /// [`ParticipationBook`] so the decision stays pure and testable.
    fn log_plan_ignore(&self, reason: participation::Ignore) {
        use participation::Ignore;
        match reason {
            Ignore::Disabled => tracing::debug!("自动搭话关着，这条只观察不回复"),
            Ignore::Muted(until) => {
                tracing::debug!("QQ 群助手静默中（到 {until} 之前），这条不回复");
            }
            Ignore::Sampled(p) => tracing::debug!(sampled_p = p, "本句未被抽中，先听群里聊"),
            Ignore::JudgeOff => tracing::debug!("没有判定服务，这条不搭话"),
            Ignore::Sticker => tracing::info!("[notify] 群里连着发表情包，这次不接"),
        }
    }

    /// Say once, when the gateway comes up, whether the assistant can actually
    /// speak — and if not, which switch is keeping it quiet. Silence is the
    /// hardest thing to debug from the outside, so this line is `info`.
    pub(super) fn log_assistant_readiness(&self) {
        let llm = &self.cfg.llm;
        let providers = super::super::llm::plan_routes(llm, &self.llm_providers)
            .reply
            .len();
        let groups = self.roster.assistant_count();
        let decide_key = !self.llm_decide_key.is_empty();
        let comment = llm.comment_live;
        let search = super::super::llm::search_of(llm, &self.llm_search_keys)
            .map(|search| search.label())
            .unwrap_or("关闭");
        let reason = if !self.cfg.enabled {
            "通知总开关关着"
        } else if !llm.enabled {
            "群助手总开关关着"
        } else if providers == 0 {
            "没有可用的提供商（地址、密钥、模型三样都要有）"
        } else if groups == 0 {
            "没有任何群勾了「群助手」"
        } else if !llm.auto && !llm.decide.enabled {
            "自动搭话和接话判定都关着，只会回 @ 与查询"
        } else if llm.decide.enabled && !decide_key {
            "接话判定开着但没有保存判定服务密钥，判定不会跑"
        } else {
            ""
        };
        // Prose, not a field dump: a token-like label makes the redactor drop
        // the rest of the record, so `decide_key=false` used to hide the two
        // switches this line exists to report.
        let switch = |on: bool| if on { "开着" } else { "关着" };
        if reason.is_empty() {
            tracing::info!(
                "QQ 群助手就绪：{} 个提供商可用；{} 个群开着群助手；自动搭话{}；接话判定{}；开播评论{}；搜索：{}",
                providers,
                groups,
                switch(llm.auto),
                switch(llm.decide.enabled),
                switch(comment),
                search
            );
        } else {
            tracing::info!(
                "QQ 群助手可能不说话：{}（{} 个提供商可用；{} 个群开着群助手）",
                reason,
                providers,
                groups
            );
        }
    }

    /// Local judge preflight: fail-closed before `PendingJudge` is recorded.
    /// Does not book the judge budget — [`Self::spawn_judge`] still `allow`s
    /// (spawn-commit) so a storm of yes still pays the gap.
    fn judge_preflight(
        &self,
        openid: &str,
        content: &str,
        now: u64,
    ) -> Result<(), super::pipeline::Reason> {
        use super::pipeline::Reason;
        if !self.group_chat_enabled(openid) {
            return Err(Reason::NotReady);
        }
        if !self.control_baseline {
            return Err(Reason::NotReady);
        }
        if !self.control_allows(super::super::bot_control::Path::Talk, now) {
            return Err(Reason::Budget);
        }
        let cfg = &self.cfg.llm.decide;
        if !cfg.enabled {
            return Err(Reason::JudgeOff);
        }
        if content.trim().chars().count() < 2 {
            return Err(Reason::JudgeShort);
        }
        if super::super::llm::decide::Judge::new(cfg, &self.llm_decide_key).is_none() {
            return Err(Reason::JudgeOff);
        }
        let mut speaking = self
            .llm_tasks
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(openid)
            .cloned()
            .unwrap_or_default();
        match speaking.try_allow_optional(now, LLM_TASK_MIN_SECS, self.cfg.llm.reply_tasks_per_hour)
        {
            super::budget::Allowed::Ok => {}
            super::budget::Allowed::TooSoon => return Err(Reason::BudgetSoon),
            super::budget::Allowed::Hourly => return Err(Reason::BudgetHourly),
        }
        let hourly = cfg
            .hourly_limit_enabled
            .then(|| super::super::llm::decide::Judge::hourly(cfg));
        // Peek without booking; spawn_judge commits.
        let mut peek = self.judge_calls.get(openid).cloned().unwrap_or_default();
        match peek.try_allow_optional(now, JUDGE_MIN_SECS, hourly) {
            super::budget::Allowed::Ok => Ok(()),
            super::budget::Allowed::TooSoon => Err(Reason::JudgeSoon),
            super::budget::Allowed::Hourly => Err(Reason::JudgeHourly),
        }
    }

    fn note_judge_limit(
        &self,
        openid: &str,
        msg_id: &str,
        now: u64,
        reason: super::pipeline::Reason,
    ) {
        use super::pipeline::Reason;
        let next = match reason {
            Reason::JudgeSoon | Reason::JudgeHourly => {
                self.judge_calls.get(openid).and_then(|budget| {
                    budget.next_at(
                        now,
                        JUDGE_MIN_SECS,
                        self.cfg
                            .llm
                            .decide
                            .hourly_limit_enabled
                            .then(|| self.cfg.llm.decide.hourly()),
                    )
                })
            }
            Reason::BudgetSoon | Reason::BudgetHourly => self
                .llm_tasks
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(openid)
                .and_then(|budget| {
                    budget.next_at(now, LLM_TASK_MIN_SECS, self.cfg.llm.reply_tasks_per_hour)
                }),
            _ => None,
        };
        self.participation
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .note_policy(openid, msg_id, None, self.cfg.llm.talk.value(), next);
    }

    /// Ask the decision model about one unaddressed line, off the event loop.
    ///
    /// Only the lines every cheap door refused get here. The judgement runs in
    /// its own task because a four-second timeout would otherwise be paid by
    /// every other group in the queue; a "yes" comes back as a [`GatewayEvent`]
    /// in our own queue, so the answer is delivered by the ordinary path and
    /// not by a second, unreviewed one.
    #[allow(clippy::too_many_arguments)]
    fn spawn_judge(
        &mut self,
        openid: &str,
        msg_id: &str,
        content: &str,
        snapshot: participation::JudgeSnapshot,
        attachment: Option<&gateway::Attachment>,
        image: Option<super::super::llm::visual::Source>,
        author: Option<&str>,
        post_bot_armed_at: Option<u64>,
        followup_arm: bool,
        trigger_reason: Option<&'static str>,
        rich: Option<&Arc<RichContent>>,
    ) {
        if !self.group_chat_enabled(openid) {
            self.participation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .set_judge_inflight(openid, snapshot.now, false);
            return;
        }
        let chat_current = self.group_chat_guard(openid);
        let post_bot = post_bot_armed_at.is_some();
        let ttl = self.cfg.llm.post_bot_judge_secs();
        let tx_early = self.inflight_drain_tx.clone();
        let settle_early = |book: &mut participation::ParticipationBook, now: u64| {
            if let Some(armed_at) = post_bot_armed_at {
                book.consume_post_bot_at(openid, armed_at);
            }
            book.set_judge_inflight(openid, now, false);
            enqueue_inflight_drain(book, &tx_early, openid, now, ttl);
        };
        let cfg = &self.cfg.llm.decide;
        if !cfg.enabled {
            {
                let mut book = self
                    .participation
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                settle_early(&mut book, snapshot.now);
            }
            let note = if post_bot {
                DecisionNote::dropped().with_post_bot()
            } else {
                DecisionNote::dropped()
            };
            self.note_decision(
                openid,
                snapshot.now,
                msg_id,
                note,
                participation::DecisionOutcome::Dropped(super::pipeline::Reason::JudgeOff.id()),
            );
            tracing::debug!("接话判定没跑：判定开关关着");
            return;
        }
        // A picture with no words is a sticker, and a one-character reply is
        // usually a laugh: neither is worth a paid lookup.
        if content.trim().chars().count() < 2 {
            {
                let mut book = self
                    .participation
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                settle_early(&mut book, snapshot.now);
            }
            let note = if post_bot {
                DecisionNote::dropped().with_post_bot()
            } else {
                DecisionNote::dropped()
            };
            self.note_decision(
                openid,
                snapshot.now,
                msg_id,
                note,
                participation::DecisionOutcome::Dropped(super::pipeline::Reason::JudgeShort.id()),
            );
            tracing::debug!("接话判定没跑：消息太短，不值得花一次请求");
            return;
        }
        let Some(judge) = super::super::llm::decide::Judge::new(cfg, &self.llm_decide_key) else {
            {
                let mut book = self
                    .participation
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                settle_early(&mut book, snapshot.now);
            }
            let note = if post_bot {
                DecisionNote::dropped().with_post_bot()
            } else {
                DecisionNote::dropped()
            };
            self.note_decision(
                openid,
                snapshot.now,
                msg_id,
                note,
                participation::DecisionOutcome::Dropped(super::pipeline::Reason::JudgeOff.id()),
            );
            tracing::info!("接话判定没跑：判定服务地址或密钥没保存完整");
            return;
        };
        let Some(permit) = self
            .owner_permit
            .as_ref()
            .map(authority::Permit::assistant)
            .filter(authority::Permit::is_current)
        else {
            let mut book = self.participation.lock().unwrap_or_else(|p| p.into_inner());
            settle_early(&mut book, snapshot.now);
            return;
        };
        let hourly = cfg
            .hourly_limit_enabled
            .then(|| super::super::llm::decide::Judge::hourly(cfg));
        let allowed = self
            .judge_calls
            .entry(openid.to_string())
            .or_default()
            .allow_optional(snapshot.now, JUDGE_MIN_SECS, hourly);
        match allowed {
            super::budget::Allowed::Ok => {}
            super::budget::Allowed::TooSoon => {
                {
                    let mut book = self
                        .participation
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    settle_early(&mut book, snapshot.now);
                }
                let note = if post_bot {
                    DecisionNote::dropped().with_post_bot()
                } else {
                    DecisionNote::dropped()
                };
                self.note_decision(
                    openid,
                    snapshot.now,
                    msg_id,
                    note,
                    participation::DecisionOutcome::Dropped(
                        super::pipeline::Reason::JudgeSoon.id(),
                    ),
                );
                tracing::debug!("接话判定没跑：两条判定之间至少隔 {JUDGE_MIN_SECS} 秒");
                return;
            }
            super::budget::Allowed::Hourly => {
                {
                    let mut book = self
                        .participation
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    settle_early(&mut book, snapshot.now);
                }
                let note = if post_bot {
                    DecisionNote::dropped().with_post_bot()
                } else {
                    DecisionNote::dropped()
                };
                self.note_decision(
                    openid,
                    snapshot.now,
                    msg_id,
                    note,
                    participation::DecisionOutcome::Dropped(
                        super::pipeline::Reason::JudgeHourly.id(),
                    ),
                );
                tracing::info!("接话判定没跑：这一小时的判定额度已用完");
                return;
            }
        }
        {
            let mut book = self
                .participation
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            book.note_judge_started(openid);
            book.set_judge_inflight(openid, snapshot.now, true);
        }
        let at = snapshot.now;
        let book = Arc::clone(&self.participation);
        // The book already built the transcript, including the line being
        // judged and the other bot's lines. It is the only view the judge gets:
        // no openids, no memory, no roster.
        let sampling = snapshot.sampling;
        let origin_trigger = snapshot.trigger;
        let followup_arm = followup_arm || snapshot.followup;
        let willingness = self.cfg.llm.talk.value();
        let candidate = content.to_string();
        let situation = super::super::llm::decide::Situation {
            bilibili: false,
            now: snapshot.now,
            log: snapshot.log,
            ours: snapshot.ours,
            ours_age_secs: snapshot.ours_age_secs,
            attention: snapshot.attention,
            fatigue: snapshot.fatigue,
            unasked_streak: snapshot.unasked_streak,
            recent_share: snapshot.recent_share,
            sampled_p: snapshot.sampled_p,
            hints: snapshot.hints,
            line: candidate.clone(),
            rich: rich.cloned(),
            followup_arm,
            trigger_reason,
        };
        let usage = self
            .roster
            .assistant_target(openid)
            .map(|(local_id, _)| {
                let scope = super::super::llm::memory::Scope::Group(local_id);
                let mut usage =
                    super::super::llm::usage::context(crate::ai_usage::Purpose::Reply, scope);
                let binding =
                    super::super::llm::memory_binding::snapshot(&self.store, scope, (0, 0, 0, 0))
                        .ok();
                super::super::llm::usage::bind(&mut usage, binding.as_ref());
                usage
            })
            .unwrap_or_else(|| {
                crate::ai_usage::UsageContext::new(
                    crate::ai_usage::Purpose::Reply,
                    crate::ai_usage::Scene::QqGroup,
                    None,
                )
            });
        let tx = self.gateway_tx.clone();
        let drain_tx = self.inflight_drain_tx.clone();
        let openid = openid.to_string();
        let msg_id = msg_id.to_string();
        let author = author.map(str::to_string);
        let attachment = attachment.cloned();
        let rich = rich.cloned();
        let ttl = self.cfg.llm.post_bot_judge_secs();
        tokio::spawn(async move {
            let finish = |book: &mut participation::ParticipationBook,
                          outcome: participation::DecisionOutcome,
                          probability: Option<u32>,
                          intent: Option<&str>| {
                if let Some(armed_at) = post_bot_armed_at {
                    book.consume_post_bot_at(&openid, armed_at);
                }
                book.set_judge_inflight(&openid, at, false);
                book.note_decision(
                    &openid,
                    at,
                    &msg_id,
                    Some(super::super::llm::Trigger::Judged),
                    true,
                    probability,
                    intent,
                    outcome,
                    post_bot,
                    false,
                );
            };
            if !permit.is_current() || !chat_current() {
                return;
            }
            let verdict = judge.ask_metered(&situation, &usage).await;
            if !permit.is_current() || !chat_current() {
                return;
            }
            match verdict {
                Ok(verdict) if verdict.speak => {
                    tracing::info!(
                        probability = verdict.probability,
                        intent = %verdict.intent,
                        brief = verdict.brief.is_some(),
                        "接话判定：建议接"
                    );
                    {
                        let mut book = book.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        finish(
                            &mut book,
                            participation::DecisionOutcome::Pending,
                            Some(u32::from(verdict.probability)),
                            Some(&verdict.intent),
                        );
                        book.judged_recipient(&openid, &msg_id, at, true, verdict.purpose);
                        book.note_policy(
                            &openid,
                            &msg_id,
                            Some(verdict.purpose),
                            willingness,
                            None,
                        );
                        book.note_judge_passed(&openid);
                    }
                    let brief = verdict.brief;
                    // The verdict enters the worker queue like any other
                    // event; only that path can send, and only a real send
                    // records the burst.
                    if tx
                        .send(gateway::GatewayEvent::Judged {
                            openid: openid.clone(),
                            msg_id: msg_id.clone(),
                            author,
                            content: candidate,
                            rich,
                            attachment,
                            image,
                            brief,
                            force_followup: followup_arm,
                            route: gateway::JudgedRoute {
                                purpose: verdict.purpose,
                                sampling,
                                permit: permit.clone(),
                                trigger: origin_trigger,
                                usage_context: usage,
                            },
                            at,
                        })
                        .await
                        .is_err()
                    {
                        let mut book = book.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        book.note_decision(
                            &openid,
                            at,
                            &msg_id,
                            Some(super::super::llm::Trigger::Judged),
                            true,
                            None,
                            None,
                            participation::DecisionOutcome::Dropped(
                                super::pipeline::Reason::QueueClosed.id(),
                            ),
                            post_bot,
                            false,
                        );
                        tracing::warn!("接话判定结果没能送回工作队列");
                    }
                    // Drain after Judged is queued so the yes-path reply
                    // claims the lease first; follow-up Force-Jev follows.
                    let drain = {
                        let mut book = book.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        take_inflight_drain(&mut book, &openid, super::now_secs(), ttl)
                    };
                    if let Some(drain) = drain {
                        let _ = drain_tx.send(drain).await;
                    }
                }
                Ok(verdict) => {
                    tracing::info!(
                        probability = verdict.probability,
                        intent = %verdict.intent,
                        "接话判定：建议不接"
                    );
                    let drain = {
                        let mut book = book.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        book.judged_recipient(&openid, &msg_id, at, false, verdict.purpose);
                        book.note_policy(
                            &openid,
                            &msg_id,
                            Some(verdict.purpose),
                            willingness,
                            None,
                        );
                        // Decline = judge_no + post_bot_next flag (Q4) — no new id.
                        finish(
                            &mut book,
                            participation::DecisionOutcome::Dropped(
                                super::pipeline::Reason::JudgeNo.id(),
                            ),
                            Some(u32::from(verdict.probability)),
                            Some(&verdict.intent),
                        );
                        take_inflight_drain(&mut book, &openid, super::now_secs(), ttl)
                    };
                    if let Some(drain) = drain {
                        let _ = drain_tx.send(drain).await;
                    }
                }
                // Fail closed: a judge that cannot answer must not make the
                // bot chattier than it was before the judge existed.
                Err(error) => {
                    tracing::warn!(code = error.code(), "接话判定失败，按不接处理");
                    let drain = {
                        let mut book = book.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                        finish(
                            &mut book,
                            participation::DecisionOutcome::Dropped(
                                super::pipeline::Reason::JudgeFail.id(),
                            ),
                            None,
                            None,
                        );
                        take_inflight_drain(&mut book, &openid, super::now_secs(), ttl)
                    };
                    if let Some(drain) = drain {
                        let _ = drain_tx.send(drain).await;
                    }
                }
            }
        });
    }

    /// A line the judge approved. It enters the same tail as every other door,
    /// so the task-start limit and reply slot are paid exactly once. A late
    /// interjection rechecks current social pressure with its original roll.
    pub(super) fn answer_group_judged(&mut self, asked: Asked<'_>, now: u64) {
        if !self.cfg.enabled || !self.gateway_owner {
            return;
        }
        let allowed = self
            .participation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .can_answer_judged(
                asked.openid,
                now,
                self.cfg.llm.talk,
                asked.purpose,
                asked.sampling,
            );
        match allowed {
            Ok(_) => {}
            Err(reason) => {
                use participation::Ignore;
                if !matches!(reason, Ignore::Disabled) {
                    self.drop_decision(asked.openid, now, asked.msg_id, ignore_reason(reason));
                }
                match reason {
                    Ignore::Muted(until) => {
                        tracing::debug!("接话判定结果到了，但群里正安静（到 {until}）");
                    }
                    other => tracing::debug!(?other, "接话判定结果被忽略"),
                }
                return;
            }
        }
        let trigger = asked
            .judged_trigger
            .unwrap_or(super::super::llm::Trigger::Judged);
        self.answer_group_line(asked, trigger, now);
    }

    /// Shared reply tail for every door (`@`, name, continue, judged, …).
    /// Fixes H1 (`note_asked`), H2 (stickers), H3 (try≠commit), H4 (one path).
    fn answer_group_line(
        &mut self,
        asked: Asked<'_>,
        trigger: super::super::llm::Trigger,
        now: u64,
    ) {
        self.shared_tail(asked, trigger, now);
    }

    /// Layer 5: dedupe → optional task budget → lease/owner/outbound → start.
    /// Only actual starts debit the attempt budget, including later failures.
    fn shared_tail(&mut self, asked: Asked<'_>, trigger: super::super::llm::Trigger, now: u64) {
        use super::pipeline::{DoorPolicy, Reason};
        if !self.control_baseline || !self.group_chat_enabled(asked.openid) {
            return;
        }
        let control_path = if asked.purpose == Purpose::Interjection {
            super::super::bot_control::Path::Talk
        } else {
            super::super::bot_control::Path::Passive
        };
        if !self.control_allows(control_path, now) {
            return;
        }
        let Asked {
            openid,
            msg_id,
            content,
            rich,
            attachment,
            image,
            author,
            brief,
            force_followup,
            purpose,
            sampling: _,
            judged_trigger: _,
            usage_context,
        } = asked;
        let Some((local_id, _target)) = self.roster.assistant_target(openid) else {
            return;
        };
        let scope = super::super::llm::memory::Scope::Group(local_id);
        self.note_decision(
            openid,
            now,
            msg_id,
            DecisionNote::planned(trigger),
            participation::DecisionOutcome::Pending,
        );
        if super::super::llm::memory::lock(&self.llm_memory).was_asked_at(scope, msg_id, now) {
            self.drop_decision(openid, now, msg_id, Reason::AlreadyAsked.id());
            log_reason(Reason::AlreadyAsked, "这条消息已经回答过，不再重复");
            return;
        }
        if !super::super::llm::ready(&self.cfg.llm, &self.llm_providers) {
            self.drop_decision(openid, now, msg_id, Reason::NotReady.id());
            log_reason(Reason::NotReady, "QQ 群助手线路未就绪");
            return;
        }
        if DoorPolicy::for_trigger(trigger).needs_auto && !self.cfg.llm.auto {
            self.drop_decision(openid, now, msg_id, Reason::AutoOff.id());
            return;
        }
        self.participation
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .note_policy(
                openid,
                msg_id,
                Some(purpose),
                self.cfg.llm.talk.value(),
                None,
            );
        let budget_map = Arc::clone(&self.llm_tasks);
        let min_secs = LLM_TASK_MIN_SECS;
        let per_hour = self.cfg.llm.reply_tasks_per_hour;
        {
            let mut map = budget_map
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match map
                .entry(openid.to_string())
                .or_default()
                .try_allow_optional(now, min_secs, per_hour)
            {
                super::budget::Allowed::Ok => {}
                super::budget::Allowed::TooSoon => {
                    self.drop_decision(openid, now, msg_id, Reason::BudgetSoon.id());
                    let next = map
                        .get(openid)
                        .and_then(|budget| budget.next_at(now, min_secs, per_hour));
                    self.participation
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .note_policy(
                            openid,
                            msg_id,
                            Some(purpose),
                            self.cfg.llm.talk.value(),
                            next,
                        );
                    log_reason(Reason::BudgetSoon, "QQ 群助手任务启动过于频繁，已忽略");
                    return;
                }
                super::budget::Allowed::Hourly => {
                    self.drop_decision(openid, now, msg_id, Reason::BudgetHourly.id());
                    let next = map
                        .get(openid)
                        .and_then(|budget| budget.next_at(now, min_secs, per_hour));
                    self.participation
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .note_policy(
                            openid,
                            msg_id,
                            Some(purpose),
                            self.cfg.llm.talk.value(),
                            next,
                        );
                    log_reason(Reason::BudgetHourly, "QQ 群助手任务启动次数已用完，已忽略");
                    return;
                }
            }
        }
        let Some(lease) = super::super::llm::memory::Memory::begin(&self.llm_memory, scope) else {
            // Lease fallback: write follow-up slot (never consume post_bot).
            // Prefer coalesce over Busy-as-only-path (R4).
            let signal = match trigger {
                super::super::llm::Trigger::Mention => participation::Signal::Addressed,
                super::super::llm::Trigger::ReplyToBot => participation::Signal::ReplyToBot,
                super::super::llm::Trigger::NameHit => participation::Signal::NameHit,
                super::super::llm::Trigger::TopicHit => participation::Signal::TopicHit,
                super::super::llm::Trigger::Chance => participation::Signal::Chance,
                _ => participation::Signal::Skip,
            };
            self.coalesce_inbound(
                openid, msg_id, content, signal, author, attachment, image, rich, now,
            );
            return;
        };
        let Some(sender) = self.group_sender() else {
            self.drop_decision(openid, now, msg_id, Reason::NoSender.id());
            log_reason(Reason::NoSender, "QQ 群助手无发送身份");
            return;
        };
        let source = image
            .or_else(|| self.selected_image(openid, msg_id))
            .or_else(|| {
                attachment
                    .filter(|attachment| attachment.is_image())
                    .map(|attachment| {
                        super::super::llm::visual::Source::new(
                            attachment,
                            super::super::stickers::understand::SourceKind::Current,
                            content,
                        )
                    })
            });
        let plan = self.routes_for();
        if plan.reply.is_empty() {
            self.drop_decision(openid, now, msg_id, Reason::NoRoute.id());
            log_reason(Reason::NoRoute, "QQ 群助手无可用线路");
            return;
        }
        let Some(reply) = self.open_reply(Chat::Group, openid, msg_id, now) else {
            self.drop_decision(openid, now, msg_id, Reason::Outbound.id());
            log_reason(Reason::Outbound, "QQ 群助手出站繁忙");
            return;
        };
        let sender = sender
            .assistant()
            .with_current(self.group_chat_guard(openid));
        if !sender.is_current() {
            return;
        }
        budget_map
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(openid.into())
            .or_default()
            .commit(now);
        // H1: mark before spawn so a twin event cannot double-answer.
        super::super::llm::memory::lock(&self.llm_memory).note_asked_at(scope, msg_id, now);
        let job = super::super::llm::Job {
            sender,
            http: self.llm_http.clone(),
            plan,
            deadline: self.reply_deadline(Chat::Group, openid, &reply),
            search: super::super::llm::search_of(&self.cfg.llm, &self.llm_search_keys),
            tools_cfg: self.cfg.llm.tools.clone(),
            store: Arc::clone(&self.store),
            settings: Arc::clone(&self.settings),
            memory: Arc::clone(&self.llm_memory),
            lease,
            direct_binding: None,
            scope,
            openid: openid.to_string(),
            reply,
            gate: Arc::clone(&self.gate),
            user_text: content.to_string(),
            rich: rich.cloned(),
            trigger,
            purpose,
            speaker: author.map(str::to_string),
            usage_context: usage_context.cloned(),
            members: self.cfg.llm.members,
            image_url: None,
            group_image: source.map(|source| super::super::llm::visual::Group {
                source,
                local_id,
                state: Arc::clone(&self.llm_images),
                collect: self.cfg.llm.collect_images,
                extra_limit: self.cfg.llm.image_extra_hourly,
            }),
            pins: self.cfg.llm.pins.clone(),
            sources: super::super::llm::knowledge::SourcePlan::of(&self.cfg.llm),
            transcript: self.transcript_for(openid, msg_id, now),
            quote: self.quote_of(openid, msg_id),
            brief: brief.cloned(),
            // H2: every door sees the sticker catalog.
            stickers: self.sticker_catalog(
                scope,
                &match self.quote_of(openid, msg_id) {
                    Some(quote) => format!("{content} {}", quote.text),
                    None => content.to_string(),
                },
            ),
            memory_cfg: self.cfg.llm.memory.clone(),
            now,
            force_followup,
        };
        self.spawn_reply(openid, msg_id, trigger, job, purpose);
    }
}
