use super::events::*;
use super::*;
use crate::notify::qq::rich_message::RichContent;

impl Worker {
    /// The panel's decision ledger. One row per candidate line, updated in
    /// place as it moves from planned to judged to sent/dropped.
    pub(super) fn note_decision(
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

    pub(super) fn drop_decision(&self, group: &str, now: u64, msg_id: &str, reason: &'static str) {
        self.note_decision(
            group,
            now,
            msg_id,
            DecisionNote::dropped(),
            participation::DecisionOutcome::Dropped(reason),
        );
    }

    /// The judge switch is enough here: a missing address or key is reported
    /// by `spawn_judge` (and then stays silent), and answering unjudged would
    /// be the wrong fallback for a group that asked for judgement.
    pub(super) fn judge_ready(&self) -> bool {
        self.cfg.llm.decide.enabled
    }

    pub(super) fn participation_gate(
        &self,
        content: &str,
        local_id: Option<u32>,
    ) -> participation::Gate {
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

    pub(super) fn draw_sample(&self) -> f32 {
        #[cfg(test)]
        if let Some(roll) = self.sample_roll {
            return roll;
        }
        participation::draw_sample()
    }

    /// One line for why the automatic door stayed shut. Kept out of
    /// [`ParticipationBook`] so the decision stays pure and testable.
    pub(super) fn log_plan_ignore(&self, reason: participation::Ignore) {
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
    pub(super) fn judge_preflight(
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

    pub(super) fn note_judge_limit(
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
    pub(super) fn spawn_judge(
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
}
