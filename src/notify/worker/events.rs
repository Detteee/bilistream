//! What a QQ event means for this worker: group rosters, the `@` path, the
//! assistant's turn, and the admin's private chat.

use super::*;

/// A number in `0..1000` for the "join anyway" dice. A generator failure reads
/// as 1000, which can never be below a permitted chance: no dice, no talking.
fn wake_roll() -> u16 {
    let mut bytes = [0u8; 2];
    match getrandom::fill(&mut bytes) {
        Ok(()) => u16::from_le_bytes(bytes) % 1000,
        Err(_) => 1000,
    }
}

impl Worker {
    pub(super) fn group_sender(&self) -> Option<group_send::Sender> {
        Some(group_send::Sender {
            http: self.http.clone(),
            tokens: Arc::clone(&self.tokens),
            app_id: self.cfg.qq.app_id.clone(),
            secret: self.secret.clone()?,
            api_base: self.cfg.qq.api_base.clone(),
            token_url: self.cfg.qq.token_url.clone(),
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
        author: Option<&str>,
        now: u64,
    ) {
        if !self.cfg.enabled || !self.gateway_owner {
            return;
        }
        // An `@` is someone asking this one directly, so a streak of stickers
        // ends here instead of suppressing the answer.
        self.sticker_streak.remove(openid);
        // Someone called it by name: the conversation is live again, so the
        // judged-line ceiling starts from zero.
        self.judged_burst.remove(openid);
        let content = super::super::format::plain_text(content);
        match super::super::routing::group(
            &content,
            super::super::routing::Heard {
                at: true,
                ..super::super::routing::Heard::default()
            },
            &self.cfg.llm.aliases,
        ) {
            super::super::routing::Group::Query => self.answer_group_query(openid, msg_id, now),
            _ => self.answer_group_chat(openid, msg_id, &content, attachment, author, now),
        }
    }

    /// 「查询」 from a group the bot is in: one passive reply, rate limited
    /// per group. The first @ after a find must answer; ticking is for 开播.
    pub(super) fn answer_group_query(&mut self, openid: &str, msg_id: &str, now: u64) {
        let Some((_local_id, target)) = self.roster_query_target(openid) else {
            return;
        };
        if !self
            .group_queries
            .entry(openid.to_string())
            .or_default()
            .allow(now, GROUP_QUERY_MIN_SECS, GROUP_QUERY_PER_HOUR)
        {
            tracing::debug!("QQ 群查询过于频繁，已忽略");
            return;
        }
        let Some(sender) = self.group_sender() else {
            return;
        };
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

    /// A non-query @ in a group that ticked the assistant: one relay reply, or
    /// silence. Silence covers every "not our problem" case — unticked group,
    /// no relay configured, over budget, two replies already running — because
    /// a queue would answer a question the group has moved past.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn answer_group_chat(
        &mut self,
        openid: &str,
        msg_id: &str,
        content: &str,
        attachment: Option<&gateway::Attachment>,
        author: Option<&str>,
        now: u64,
    ) {
        let Some((local_id, _target)) = self.roster.assistant_target(openid) else {
            return;
        };
        if !super::super::llm::ready(&self.cfg.llm, &self.llm_providers) {
            return;
        }
        if !self
            .llm_queries
            .entry(openid.to_string())
            .or_default()
            .allow(now, LLM_AT_MIN_SECS, LLM_AT_PER_HOUR)
        {
            tracing::debug!("QQ 群助手过于频繁，已忽略");
            return;
        }
        let scope = super::super::llm::memory::Scope::Group(local_id);
        let Some(lease) = super::super::llm::memory::Memory::begin(&self.llm_memory, scope) else {
            tracing::debug!("QQ 群助手已有回复在跑，已忽略");
            return;
        };
        let Some(sender) = self.group_sender() else {
            return;
        };
        let mut image_url = attachment
            .filter(|attachment| attachment.is_image())
            .map(|attachment| attachment.url.clone());
        let routes = self.routes_for(&mut image_url);
        if routes.is_empty() {
            return;
        }
        let Some(reply) = self.open_reply(Chat::Group, openid, msg_id, now) else {
            return;
        };
        // Remember the id before the job runs: the same message also arrives
        // as a `GROUP_MESSAGE_CREATE`, and the auto path must not answer it a
        // second time.
        super::super::llm::memory::lock(&self.llm_memory).note_asked(scope, msg_id);
        let job = super::super::llm::Job {
            sender,
            http: self.llm_http.clone(),
            routes,
            search: super::super::llm::search_of(&self.cfg.llm, &self.llm_search_key),
            store: Arc::clone(&self.store),
            memory: Arc::clone(&self.llm_memory),
            lease,
            scope,
            openid: openid.to_string(),
            reply,
            gate: Arc::clone(&self.gate),
            user_text: content.to_string(),
            trigger: super::super::llm::Trigger::Mention,
            speaker: author.map(str::to_string),
            members: self.cfg.llm.members,
            image_url,
            pins: self.cfg.llm.pins.clone(),
            episodic: self.cfg.llm.episodic,
            knowledge: self.cfg.llm.knowledge,
            stickers: self.sticker_names(),
            now,
        };
        tokio::spawn(super::super::llm::run(job));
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
    /// allowed as long as the daily cap holds — but it is the end in private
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
                if matches!(chat, Chat::Group) && gate.admit_active(now, session).is_ok() {
                    tracing::info!("QQ 群被动回复已用尽（{denied:?}），改发主动消息");
                    Some(Reply::Active)
                } else {
                    tracing::debug!("QQ 出站闸门拒绝（{denied:?}），本条不回复");
                    None
                }
            }
        };
        drop(gate);
        // Everything we let through counts, whichever door asked: the window is
        // about how much the group has heard, not about which rule opened the
        // gate.
        if reply.is_some() && matches!(chat, Chat::Group) {
            self.density
                .entry(session.to_string())
                .or_default()
                .note(now);
        }
        reply
    }

    /// The sticker names the model may use this turn. Empty when the switch is
    /// off or the gallery is empty, which is also what keeps the prompt's
    /// sticker section out of the text.
    /// The routes for this turn, with the picture only when some relay can
    /// actually look at it. Falling back to text is not a downgrade the user
    /// should have to ask for: a model without vision would otherwise leave the
    /// message unanswered, which reads like the bot is broken.
    fn routes_for(
        &self,
        image_url: &mut Option<String>,
    ) -> Vec<super::super::llm::complete::Route> {
        if image_url.is_some() {
            let vision = super::super::llm::plan_routes(&self.cfg.llm, &self.llm_providers, true);
            if !vision.is_empty() {
                return vision;
            }
            tracing::info!("这条带图，但没有配能看图的模型，按文字回答");
            *image_url = None;
        }
        super::super::llm::plan_routes(&self.cfg.llm, &self.llm_providers, false)
    }

    /// Say out loud when a message carried something we cannot hand over: a
    /// sticker type we do not recognise is a bug report waiting for a log line,
    /// and it is invisible from the panel otherwise.
    pub(super) fn note_attachment(attachment: Option<&gateway::Attachment>) {
        let Some(attachment) = attachment else {
            return;
        };
        if !attachment.is_image() && !attachment.is_voice() {
            tracing::info!(
                "QQ 消息带的附件类型没认出来：{}（这条不会送给模型）",
                attachment.content_type
            );
        }
    }

    pub(super) fn sticker_names(&self) -> Vec<String> {
        if self.cfg.llm.stickers {
            super::super::stickers::names(&self.store)
        } else {
            Vec::new()
        }
    }

    pub(super) fn answer_private_chat(
        &mut self,
        openid: &str,
        msg_id: &str,
        content: &str,
        attachment: Option<&gateway::Attachment>,
        now: u64,
    ) {
        Self::note_attachment(attachment);
        if !self.cfg.llm.direct {
            return;
        }
        if !super::super::llm::ready(&self.cfg.llm, &self.llm_providers) {
            return;
        }
        if !self
            .llm_direct
            .allow(now, LLM_DIRECT_MIN_SECS, LLM_DIRECT_PER_HOUR)
        {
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
        let mut image_url = attachment
            .filter(|attachment| attachment.is_image())
            .map(|attachment| attachment.url.clone());
        let routes = self.routes_for(&mut image_url);
        if routes.is_empty() {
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
            sender,
            http: self.llm_http.clone(),
            routes,
            search: super::super::llm::search_of(&self.cfg.llm, &self.llm_search_key),
            store: Arc::clone(&self.store),
            memory: Arc::clone(&self.llm_memory),
            lease,
            scope,
            openid: openid.to_string(),
            reply,
            gate: Arc::clone(&self.gate),
            user_text: content.to_string(),
            // Private chat is someone talking to the bot directly: as
            // addressed as an `@`, so it keeps the full-length budget.
            trigger: super::super::llm::Trigger::Mention,
            // Member profiles are per group: the panel lists them by group, and
            // one-to-one talk never becomes a group's profile.
            speaker: None,
            members: false,
            image_url,
            pins: self.cfg.llm.pins.clone(),
            // Private chat builds no episodes; `run` also refuses to distil a
            // non-group scope, so this switch only saves the work.
            episodic: false,
            knowledge: self.cfg.llm.knowledge,
            stickers: self.sticker_names(),
            now,
        };
        tokio::spawn(super::super::llm::run(job));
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
        reply_id: Option<&str>,
        attachment: Option<&gateway::Attachment>,
        mentions_bot: bool,
        author: Option<&str>,
        now: u64,
    ) {
        if author_bot || !self.cfg.enabled || !self.gateway_owner {
            return;
        }
        // The mention is judged on the raw body — the markup *is* the mention —
        // and only then stripped, so 查询 and the name match read what the
        // member typed instead of an id they never wrote.
        let addressed =
            mentions_bot || super::super::routing::mentions(content, &self.cfg.qq.app_id);
        let content = super::super::format::plain_text(content);
        if addressed {
            // An `@` is a person asking for this one, so a streak of stickers
            // ends here instead of suppressing the answer.
            self.sticker_streak.remove(openid);
            self.judged_burst.remove(openid);
            let heard = super::super::voice::heard(&content, attachment);
            let heard_at = super::super::routing::Heard {
                at: true,
                ..super::super::routing::Heard::default()
            };
            match super::super::routing::group(&heard, heard_at, &self.cfg.llm.aliases) {
                super::super::routing::Group::Query => self.answer_group_query(openid, msg_id, now),
                _ => self.answer_group_chat(openid, msg_id, &heard, attachment, author, now),
            }
            return;
        }
        // Five stickers in a row is one joke, not five turns. Answer the first
        // one and stay quiet for the rest of the streak; a word from anyone
        // ends the streak.
        let sticker = super::super::format::emoji_only(&content)
            || (content.trim().is_empty()
                && attachment.is_some_and(gateway::Attachment::is_sticker));
        let streak = {
            let count = self.sticker_streak.entry(openid.to_string()).or_insert(0);
            if sticker {
                *count += 1;
            } else {
                *count = 0;
            }
            *count
        };
        if sticker && streak > 1 {
            tracing::info!("[notify] 群里连着发表情包（第 {streak} 个），这次不接");
            return;
        }
        let Some((local_id, _target)) = self.roster.assistant_target(openid) else {
            return;
        };
        let scope = super::super::llm::memory::Scope::Group(local_id);
        // Every message a group sends updates the exchange record, whether or
        // not this one is answered: somebody else speaking is what ends our
        // turn. Read the answer first, then record the message.
        let continuing = {
            let mut memory = super::super::llm::memory::lock(&self.llm_memory);
            let continuing = !content.trim().is_empty()
                && memory.continuing(
                    scope,
                    now,
                    super::super::llm::memory::Memory::short_line(&content),
                );
            memory.note_heard(scope);
            continuing
        };
        // The switch comes next, before any matching: a busy group sends this
        // event dozens of times a second and none of those lines should cost
        // a scan. A follow-up to our own line is not one of those lines.
        if !self.cfg.llm.auto && !continuing {
            return;
        }
        // A picture with no words is the shape of a sticker: people drop them as
        // punctuation rather than as a way to start a conversation. Answering
        // every one of those reads as a parrot, so the probability door charges
        // double for them. A direct call is still taken at face value.
        let bare_picture =
            content.trim().is_empty() && attachment.is_some_and(|attachment| attachment.is_image());
        let wake = &self.cfg.llm.wake;
        let judged = {
            let memory = super::super::llm::memory::lock(&self.llm_memory);
            let heard = super::super::routing::Heard {
                at: false,
                // The same message already arrived as an `@` and was answered
                // there; answering twice is the one duplicate people notice.
                answered: memory.was_asked(scope, msg_id),
                replied_to_bot: reply_id.is_some_and(|id| memory.was_said(scope, id)),
            };
            let decided = super::super::routing::group(&content, heard, &self.cfg.llm.aliases);
            // The name door can be shut by the operator; the other two are the
            // wider doors and only get consulted when nothing else matched.
            let decided = match decided {
                super::super::routing::Group::NameHit if !wake.name => {
                    super::super::routing::Group::Skip
                }
                super::super::routing::Group::Skip if wake.expands() => {
                    super::super::routing::unprompted(
                        &content,
                        super::super::routing::Unprompted {
                            topic: wake.topic,
                            keywords: &wake.keywords,
                            permille: super::super::routing::priced(wake.permille, bare_picture),
                        },
                        wake_roll(),
                    )
                }
                other => other,
            };
            // `None` means every cheap door stayed shut: the judge gets to look
            // at that one. Handing the decision out of this block keeps the
            // memory lock free, and asking the judge outside the event loop
            // keeps one slow answer from stalling the other groups.
            match decided {
                super::super::routing::Group::ReplyToBot => {
                    Some(super::super::llm::Trigger::ReplyToBot)
                }
                super::super::routing::Group::NameHit => Some(super::super::llm::Trigger::NameHit),
                super::super::routing::Group::TopicHit => {
                    Some(super::super::llm::Trigger::TopicHit)
                }
                super::super::routing::Group::Chance => Some(super::super::llm::Trigger::Chance),
                super::super::routing::Group::Skip if continuing => {
                    Some(super::super::llm::Trigger::Continue)
                }
                _ => None,
            }
        };
        let Some(trigger) = judged else {
            self.spawn_judge(openid, msg_id, &content, attachment, author, now);
            return;
        };
        self.answer_group_line(openid, msg_id, &content, attachment, author, trigger, now);
    }

    /// Say once, when the gateway comes up, whether the assistant can actually
    /// speak — and if not, which switch is keeping it quiet. Silence is the
    /// hardest thing to debug from the outside, so this line is `info`.
    pub(super) fn log_assistant_readiness(&self) {
        let llm = &self.cfg.llm;
        let providers = super::super::llm::plan_routes(llm, &self.llm_providers, false).len();
        let groups = self.roster.assistant_count();
        let decide_key = !self.llm_decide_key.is_empty();
        let comment = llm.comment_live;
        let search = super::super::llm::search_of(llm, &self.llm_search_key)
            .map(|search| search.backend.label())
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
        if reason.is_empty() {
            tracing::info!(
                providers,
                groups,
                auto = llm.auto,
                decide = llm.decide.enabled,
                decide_key,
                comment,
                search,
                "QQ 群助手就绪"
            );
        } else {
            tracing::info!(
                providers,
                groups,
                auto = llm.auto,
                decide = llm.decide.enabled,
                decide_key,
                "QQ 群助手可能不说话：{reason}"
            );
        }
    }

    /// Ask the decision model about one unaddressed line, off the event loop.
    ///
    /// Only the lines every cheap door refused get here. The judgement runs in
    /// its own task because a four-second timeout would otherwise be paid by
    /// every other group in the queue; a "yes" comes back as a [`GatewayEvent`]
    /// in our own queue, so the answer is delivered by the ordinary path and
    /// not by a second, unreviewed one.
    fn spawn_judge(
        &mut self,
        openid: &str,
        msg_id: &str,
        content: &str,
        attachment: Option<&gateway::Attachment>,
        author: Option<&str>,
        now: u64,
    ) {
        let cfg = &self.cfg.llm.decide;
        if !cfg.enabled {
            tracing::debug!("接话判定没跑：判定开关关着");
            return;
        }
        // A picture with no words is a sticker, and a one-character reply is
        // usually a laugh: neither is worth a paid lookup.
        if content.trim().chars().count() < 2 {
            tracing::debug!("接话判定没跑：消息太短，不值得花一次请求");
            return;
        }
        let Some((local_id, _target)) = self.roster.assistant_target(openid) else {
            tracing::info!("接话判定没跑：这个群没有勾「群助手」");
            return;
        };
        let Some(judge) = super::super::llm::decide::Judge::new(cfg, &self.llm_decide_key) else {
            tracing::info!("接话判定没跑：判定服务地址或密钥没保存完整");
            return;
        };
        let hourly = super::super::llm::decide::Judge::hourly(cfg);
        if !self
            .judge_calls
            .entry(openid.to_string())
            .or_default()
            .allow(now, JUDGE_MIN_SECS, hourly)
        {
            tracing::info!("接话判定没跑：这一小时的判定额度已用完");
            return;
        }
        let scope = super::super::llm::memory::Scope::Group(local_id);
        // What the judge needs to know about our own last line: how long ago it
        // was, and how many yeses it already gave in a row.
        let (ours_age, burst) = match self.judged_burst.get(openid) {
            Some((at, count)) if now.saturating_sub(*at) <= JUDGE_BURST_WINDOW => {
                (Some(now.saturating_sub(*at)), *count)
            }
            _ => (None, 0),
        };
        let situation = {
            let memory = super::super::llm::memory::lock(&self.llm_memory);
            let turns = memory.turns(scope, now);
            let mut recent = Vec::with_capacity(turns.len() * 2);
            for (user, assistant) in &turns {
                recent.push(("群友".to_string(), user.clone()));
                recent.push(("助理".to_string(), assistant.clone()));
            }
            super::super::llm::decide::Situation {
                ours: turns.last().map(|(_, assistant)| assistant.clone()),
                recent,
                line: content.to_string(),
                ours_age_secs: ours_age,
                burst,
            }
        };
        let tx = self.gateway_tx.clone();
        let openid = openid.to_string();
        let msg_id = msg_id.to_string();
        let author = author.map(str::to_string);
        let attachment = attachment.cloned();
        tokio::spawn(async move {
            match judge.ask(&situation).await {
                Ok(verdict) if verdict.speak => {
                    tracing::info!(
                        probability = verdict.probability,
                        intent = %verdict.intent,
                        "接话判定：接"
                    );
                    let _ = tx
                        .send(gateway::GatewayEvent::Judged {
                            openid,
                            msg_id,
                            author,
                            content: situation.line.clone(),
                            attachment,
                            at: now,
                        })
                        .await;
                }
                Ok(verdict) => tracing::info!(
                    probability = verdict.probability,
                    intent = %verdict.intent,
                    "接话判定：不接"
                ),
                // Fail closed: a judge that cannot answer must not make the
                // bot chattier than it was before the judge existed.
                Err(error) => tracing::warn!(code = error.code(), "接话判定失败，按不接处理"),
            }
        });
    }

    /// How many judged lines may be answered back-to-back with no direct call
    /// in between, and the window that counts as "back-to-back". One yes makes
    /// the next line look like the same conversation, so the ceiling is what
    /// stops a chatty loop rather than a smarter question.
    pub(super) fn judged_burst_allows(&mut self, openid: &str, now: u64) -> bool {
        match self.judged_burst.get(openid) {
            Some((at, count))
                if now.saturating_sub(*at) <= JUDGE_BURST_WINDOW && *count >= JUDGE_BURST_MAX =>
            {
                tracing::info!("接话判定连着接了 {count} 次，先歇一会儿，等有人叫它再说");
                false
            }
            _ => true,
        }
    }

    /// Record one accepted judged line, resetting the burst when the last yes
    /// is older than the window.
    pub(super) fn note_judged(&mut self, openid: &str, now: u64) {
        let entry = self
            .judged_burst
            .entry(openid.to_string())
            .or_insert((now, 0));
        if now.saturating_sub(entry.0) > JUDGE_BURST_WINDOW {
            *entry = (now, 1);
        } else {
            entry.0 = now;
            entry.1 = entry.1.saturating_add(1);
        }
    }

    /// A line the judge approved. It enters the same tail as every other door,
    /// so budgets and the reply slot are paid exactly once.
    pub(super) fn answer_group_judged(
        &mut self,
        openid: &str,
        msg_id: &str,
        content: &str,
        attachment: Option<&gateway::Attachment>,
        author: Option<&str>,
        now: u64,
    ) {
        if !self.cfg.enabled || !self.gateway_owner {
            return;
        }
        if !self.judged_burst_allows(openid, now) {
            return;
        }
        self.note_judged(openid, now);
        self.answer_group_line(
            openid,
            msg_id,
            content,
            attachment,
            author,
            super::super::llm::Trigger::Judged,
            now,
        );
    }

    /// The one tail every group line shares, whichever door opened it: the
    /// relay is ready, the budgets are paid, the job is spawned. Keeping it
    /// in one place is what stops `@`, a name hit, a follow-up and a judged
    /// line from drifting apart in what they check.
    #[allow(clippy::too_many_arguments)]
    fn answer_group_line(
        &mut self,
        openid: &str,
        msg_id: &str,
        content: &str,
        attachment: Option<&gateway::Attachment>,
        author: Option<&str>,
        trigger: super::super::llm::Trigger,
        now: u64,
    ) {
        let Some((local_id, _target)) = self.roster.assistant_target(openid) else {
            return;
        };
        let scope = super::super::llm::memory::Scope::Group(local_id);
        if !super::super::llm::ready(&self.cfg.llm, &self.llm_providers) {
            return;
        }
        // Unasked answers pass one more gate: a group that just heard from us
        // is not owed a fourth line, whatever opened the door — the dice, a
        // keyword, or the judge saying yes. A direct call (`@`, the name, a
        // reply to us) is someone asking, so it skips the dice and only pays
        // the hourly budget. A follow-up to our own line is the tail of a
        // conversation the group already started with us, so it skips it too.
        if matches!(
            trigger,
            super::super::llm::Trigger::TopicHit
                | super::super::llm::Trigger::Chance
                | super::super::llm::Trigger::Judged
        ) {
            let willing = self
                .density
                .entry(openid.to_string())
                .or_default()
                .permille(now);
            if wake_roll() >= willing {
                tracing::debug!("QQ 群近五分钟已经听过回复，这次不再搭话");
                return;
            }
        }
        // A follow-up to our own line is the tail of a conversation the group
        // already started with us, so it pays the answered-reply budget rather
        // than the unasked one. Everything else stays on the rare diet: once
        // every 45 s and ten an hour.
        // Only a follow-up to our own line counts as "someone is talking to
        // us". A judged line is a guess, so it stays on the rare diet: the
        // judge saying yes twice in a row must not turn into two answers
        // three seconds apart.
        let allowed = if matches!(trigger, super::super::llm::Trigger::Continue) {
            self.llm_queries
                .entry(openid.to_string())
                .or_default()
                .allow(now, LLM_AT_MIN_SECS, LLM_AT_PER_HOUR)
        } else {
            self.llm_auto.entry(openid.to_string()).or_default().allow(
                now,
                LLM_AUTO_MIN_SECS,
                LLM_AUTO_PER_HOUR,
            )
        };
        if !allowed {
            tracing::debug!("QQ 群助手自动搭话过于频繁，已忽略");
            return;
        }
        let Some(lease) = super::super::llm::memory::Memory::begin(&self.llm_memory, scope) else {
            tracing::debug!("QQ 群助手已有回复在跑，已忽略");
            return;
        };
        let Some(sender) = self.group_sender() else {
            return;
        };
        // An unasked answer may still be about a picture: the group sent one
        // and the message mentioned us by name.
        let mut image_url = attachment
            .filter(|attachment| attachment.is_image())
            .map(|attachment| attachment.url.clone());
        let routes = self.routes_for(&mut image_url);
        if routes.is_empty() {
            return;
        }
        let Some(reply) = self.open_reply(Chat::Group, openid, msg_id, now) else {
            return;
        };
        let job = super::super::llm::Job {
            sender,
            http: self.llm_http.clone(),
            routes,
            search: super::super::llm::search_of(&self.cfg.llm, &self.llm_search_key),
            store: Arc::clone(&self.store),
            memory: Arc::clone(&self.llm_memory),
            lease,
            scope,
            openid: openid.to_string(),
            reply,
            gate: Arc::clone(&self.gate),
            user_text: content.to_string(),
            trigger,
            speaker: author.map(str::to_string),
            members: self.cfg.llm.members,
            image_url,
            pins: self.cfg.llm.pins.clone(),
            episodic: self.cfg.llm.episodic,
            knowledge: self.cfg.llm.knowledge,
            stickers: Vec::new(),
            now,
        };
        tokio::spawn(super::super::llm::run(job));
    }
}
