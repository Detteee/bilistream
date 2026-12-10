use super::events::*;
use super::*;
use crate::notify::qq::rich_message::RichContent;

impl Worker {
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
    pub(super) fn transcript_for(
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
    pub(super) fn quote_of(
        &self,
        group: &str,
        msg_id: &str,
    ) -> Option<super::super::llm::room::Quoted> {
        self.participation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .quote_of(group, msg_id)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn observe_group_image(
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

    pub(super) fn selected_image(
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
    pub(super) fn quoted(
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
}
