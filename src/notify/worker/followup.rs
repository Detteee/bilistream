use super::events::*;
use super::pipeline::Purpose;
use super::*;
use crate::notify::qq::rich_message::RichContent;

impl Worker {
    pub(super) fn entry_stops(&self, entry: participation::Entry) -> bool {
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
    pub(super) fn conversation_inflight(&self, openid: &str) -> bool {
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
    pub(super) fn coalesce_inbound(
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
}
