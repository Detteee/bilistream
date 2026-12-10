use super::events::*;
use super::pipeline::Purpose;
use super::*;
use crate::notify::qq::rich_message::RichContent;

impl Worker {
    /// The one exit every assistant reply goes through. `llm::run` is the
    /// authority on whether anything was actually sent; only then does the
    /// book learn about it (transcript, density, fatigue and continuation).
    /// The task-start debit has already committed; later failure retains it.
    pub(super) fn spawn_reply(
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
    pub(super) fn routes_for(&self) -> super::super::llm::ReplyPlan {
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
    pub(super) fn answer_group_line(
        &mut self,
        asked: Asked<'_>,
        trigger: super::super::llm::Trigger,
        now: u64,
    ) {
        self.shared_tail(asked, trigger, now);
    }

    /// Layer 5: dedupe → optional task budget → lease/owner/outbound → start.
    /// Only actual starts debit the attempt budget, including later failures.
    pub(super) fn shared_tail(
        &mut self,
        asked: Asked<'_>,
        trigger: super::super::llm::Trigger,
        now: u64,
    ) {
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
