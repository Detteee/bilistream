//! The admin's private chat: read-only commands, the bind window, and the
//! self-test send.

use super::*;

impl Worker {
    fn register_learning_line(&self, group: &str, message_id: &str, text: &str, at: u64) {
        use super::super::llm::{learner::related, memory, memory_binding};
        let Some((local_id, _)) = self.roster.assistant_target(group) else {
            return;
        };
        if !self.cfg.llm.learning_enabled(local_id) {
            return;
        }
        let scope = memory::Scope::Group(local_id);
        let Ok(binding) = memory_binding::snapshot(&self.store, scope, (0, 0, 0, 0)) else {
            return;
        };
        let Ok(origin) = memory_binding::origin_for_scope(&self.store, scope) else {
            return;
        };
        if self
            .participation
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .learning_lines(group, &[message_id.into()])
            .is_empty()
        {
            return;
        }
        let source = Arc::downgrade(&self.participation);
        let group = group.to_owned();
        let settings = Arc::clone(&self.settings);
        let reader: related::Reader = Arc::new(move |ids| {
            if !settings.load().is_ok_and(|settings| {
                settings.config.0.enabled
                    && settings.config.0.llm.learning_enabled(local_id)
                    && settings
                        .groups
                        .assistant_target(&group)
                        .is_some_and(|(held, _)| held == local_id)
            }) {
                return Vec::new();
            }
            source
                .upgrade()
                .map(|source| {
                    source
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .learning_lines(&group, ids)
                })
                .unwrap_or_default()
        });
        related::register(
            &self.llm_memory,
            related::Registration {
                binding,
                origin,
                message_id: message_id.into(),
                at,
                topics: related::topics(text),
            },
            reader,
        );
    }

    async fn assistant_correction(
        &mut self,
        scope: super::super::llm::memory::Scope,
        target: &str,
        actor: &str,
        message_id: &str,
        text: &str,
    ) -> bool {
        use super::super::llm::{behavior, memory::Scope};
        let Some(permit) = self.owner_permit.as_ref().map(authority::Permit::assistant) else {
            return false;
        };
        let active = permit.clone();
        let receipt = behavior::correct_receipt(behavior::CorrectionInput {
            store: Arc::clone(&self.store),
            scope,
            actor: actor.into(),
            broadcaster: None,
            message_id: message_id.into(),
            text: text.into(),
            current: Arc::new(move || active.is_current()),
            publication_current: Arc::new(move || permit.publication_current()),
        })
        .await;
        let Some(receipt) = receipt else {
            return false;
        };
        let participating = match scope {
            Scope::Group(id) => self.cfg.llm.chat_enabled(id),
            Scope::Direct => self.cfg.llm.direct,
            Scope::Bilibili(_) => false,
        };
        if !participating {
            return true;
        }
        let store = Arc::clone(&self.store);
        let snapshot = tokio::task::spawn_blocking(move || behavior::snapshot(&store, scope))
            .await
            .ok()
            .and_then(Result::ok);
        let Some(snapshot) = snapshot.filter(|snapshot| snapshot.allows(receipt.text())) else {
            return true;
        };
        let Some(sender) = self.group_sender().map(|sender| sender.assistant()) else {
            return true;
        };
        let rules = snapshot.guard(Arc::clone(&self.store));
        let settings = Arc::clone(&self.settings);
        let expected_target = target.to_owned();
        let sender = sender.with_current(Arc::new(move || {
            rules()
                && settings.load().is_ok_and(|settings| {
                    settings.config.0.enabled
                        && settings.config.0.llm.enabled
                        && match scope {
                            Scope::Group(id) => {
                                settings.config.0.llm.chat_enabled(id)
                                    && settings
                                        .groups
                                        .assistant_target(&expected_target)
                                        .is_some_and(|(held, _)| held == id)
                            }
                            Scope::Direct => {
                                settings.config.0.llm.direct
                                    && settings
                                        .openid
                                        .openid
                                        .as_ref()
                                        .is_some_and(|id| id.expose() == expected_target)
                            }
                            Scope::Bilibili(_) => false,
                        }
                })
        }));
        if scope == Scope::Direct {
            let Some(passive) = self
                .passive
                .as_mut()
                .filter(|passive| passive.msg_id == message_id && passive.usable(now_secs()))
            else {
                return true;
            };
            passive.replies_used += 1;
            let _ = group_send::reply_c2c_passive(
                &sender,
                target,
                message_id,
                passive.replies_used,
                80,
                receipt.text(),
                || sender.is_current(),
            )
            .await;
        } else {
            let ticket = self
                .gate
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .admit_passive(now_secs(), Chat::Group, target, Some(message_id));
            if let Ok(ticket) = ticket {
                let _ = group_send::reply_passive(
                    &sender,
                    target,
                    &ticket.msg_id,
                    ticket.seq,
                    receipt.text(),
                )
                .await;
            }
        }
        true
    }

    pub(super) async fn handle_command(&mut self, command: Command) {
        let now = now_secs();
        match command {
            Command::Reload => {
                self.reload_settings();
                self.manage_gateway(now);
            }
            Command::Test { reply } => {
                let report = self.test_send(now).await;
                let _ = reply.send(report);
            }
            Command::StartBind {
                mode,
                replace,
                reply,
            } => {
                let _ = reply.send(self.start_bind(mode, replace, now));
                self.manage_gateway(now);
            }
            Command::CancelBind => {
                self.binder.cancel();
                self.manage_gateway(now);
            }
        }
        let digest = self.digest(now);
        self.publish(now, &digest);
        self.publish_controls(now);
    }

    pub fn start_bind(
        &mut self,
        mode: BindMode,
        replace: bool,
        now: u64,
    ) -> Result<serde_json::Value, Refusal> {
        // Writer first (contract check order), then the bind preconditions.
        match &self.writer {
            None => return Err(Refusal::no_writer("绑定")),
            Some(writer) if !writer.is_local => {
                return Err(Refusal::not_owner(&writer.node_id, "进行绑定"))
            }
            Some(_) => {}
        }
        if !replace && self.openid.is_set() {
            return Err(Refusal::simple(
                "already_bound",
                "已绑定管理员 openid，确认后才会替换",
            ));
        }
        if self.cfg.qq.app_id.trim().is_empty() || self.secret.is_none() {
            return Err(Refusal::simple(
                "credentials_missing",
                "请先保存 AppID 和 AppSecret",
            ));
        }
        if self.bad_credentials {
            return Err(Refusal::simple(
                "bad_credentials",
                "AppID 或 AppSecret 无效，请检查后重新保存",
            ));
        }
        // O6: another node still holds a gateway session (mid-handoff): a
        // second session would kick the first, so refuse until they agree.
        // No session at all (keep_online off) is the normal case: the bind
        // window below makes `manage_gateway` open one here, briefly.
        if self
            .gateway_holder
            .as_ref()
            .is_some_and(|holder| !holder.is_local)
            || self.gateway_blocker.is_some()
            || !self.gateway_owner
        {
            return Err(Refusal::simple(
                "no_writer",
                "发送节点正在切换，请稍后再绑定",
            ));
        }
        self.binder
            .start(now, mode, super::super::bind::DEFAULT_WINDOW_SECS);
        Ok(self.binder.view(now, &self.node_id))
    }

    pub(super) async fn test_send(&mut self, now: u64) -> TestReport {
        self.refresh_profile(now).await;
        let current = self.digest(now);
        self.apply_digest(
            &current,
            crate::cluster::membership::membership_block_reason().is_some(),
            now,
        );
        let mut report = TestReport {
            ok: false,
            node_id: self.node_id.clone(),
            mode: None,
            code: None,
            reason: None,
            trace_id: None,
        };
        if !self.credentials_ready() || !self.openid.is_set() {
            report.reason = Some(if self.bad_credentials {
                "AppID 或 AppSecret 无效".to_string()
            } else {
                "请先填写 AppID、AppSecret 和管理员 openid".to_string()
            });
            return report;
        }
        let item = OutItem {
            key: format!("notify.test:{}", self.node_id),
            kind: EventKind::Test,
            item: ItemKind::Alert,
            node: self.node_id.clone(),
            detail: Some("这是一条 bilistream 测试消息，收到即说明 QQ 通知可用。".to_string()),
            incident_at: now,
            queued_at: now,
            not_before: now,
            suppressed: 0,
            flapping: None,
            extra: ItemExtra::default(),
        };
        let digest = self.digest(now);
        let rendered = self.render(&[item], now, digest.owner.clone(), None);
        let outcome = tokio::time::timeout(
            Duration::from_secs(SEND_CAP_SECS),
            self.send(&rendered, now),
        )
        .await
        .unwrap_or_else(|_| SendOutcome::Retry {
            reason: "QQ 发送超时".to_string(),
            code: None,
            trace_id: None,
        });
        match outcome {
            SendOutcome::Delivered { mode, trace_id } => {
                report.ok = true;
                report.mode = Some(mode.to_string());
                report.trace_id = trace_id;
            }
            SendOutcome::Retry {
                reason,
                code,
                trace_id,
            }
            | SendOutcome::Undeliverable {
                reason,
                code,
                trace_id,
                bad_credentials: false,
            } => {
                report.reason = Some(self.mask(&reason));
                report.code = code;
                report.trace_id = trace_id;
            }
            SendOutcome::Undeliverable {
                reason,
                code,
                trace_id,
                bad_credentials: true,
            } => {
                self.bad_credentials = true;
                self.gateway = None;
                report.reason = Some(self.mask(&reason));
                report.code = code;
                report.trace_id = trace_id;
            }
        }
        self.outcome(
            report.ok,
            now,
            report.mode.as_deref(),
            report.code,
            report.reason.clone(),
            report.trace_id.clone(),
            true,
        );
        self.ledger.touch(&self.node_id, now);
        self.save_state(now);
        report
    }

    pub async fn handle_gateway_event(&mut self, event: GatewayEvent) {
        let now = now_secs();
        let connection = self.gateway_tx.clone();
        if let Err(error) = self.refresh_settings() {
            self.binder.cancel();
            tracing::warn!("QQ 网关事件暂未处理：通知设置读取失败 ({:?})", error.kind());
            return;
        }
        if !connection.same_channel(&self.gateway_tx) {
            // This event was received just before a credential save/reload;
            // it belongs to the channel that the reload has now retired.
            tracing::debug!("QQ 网关旧连接事件已忽略");
            let digest = self.digest(now);
            self.publish(now, &digest);
            return;
        }
        self.refresh_profile(now).await;
        let digest = self.digest(now);
        let membership_blocked = crate::cluster::membership::membership_block_reason().is_some();
        self.apply_digest(&digest, membership_blocked, now);
        self.ensure_control_baseline(now).await;
        match event {
            GatewayEvent::Ready => {
                self.gateway_state = ("online", now, None);
                self.bad_credentials = false;
                self.log_assistant_readiness();
            }
            GatewayEvent::Closed {
                reason,
                fatal,
                bad_credentials,
            } => {
                let reason = self.mask(&reason);
                if bad_credentials {
                    tracing::warn!("QQ 通知：{}，等待重新保存 AppID/AppSecret", reason);
                    self.bad_credentials = true;
                }
                if fatal || bad_credentials {
                    self.gateway_fatal = Some(reason.clone());
                    self.gateway = None;
                    self.gateway_state = ("failed", now, Some(reason));
                } else {
                    self.gateway_state = ("offline", now, Some(reason));
                }
            }
            GatewayEvent::ActiveMessages { openid, .. }
                if self.openid_value().is_none() || openid.as_deref() != self.openid_value() =>
            {
                tracing::debug!("QQ 网关收到非管理员的主动消息开关事件，已忽略");
            }
            GatewayEvent::ActiveMessages { accepted, at, .. } => {
                if accepted {
                    self.ledger.modes.admin_accepted_at = at.max(1);
                } else {
                    self.ledger.modes.admin_rejected_at = at.max(1);
                }
                self.dirty = true;
            }
            GatewayEvent::C2c {
                openid,
                msg_id,
                content,
                rich,
                attachment,
                at,
            } => match self.binder.on_message(&openid, &content, at) {
                BindDecision::Bind { openid, via } => {
                    self.finish_bind(&openid, via, Some(&msg_id), None, at)
                        .await;
                }
                BindDecision::Ignore => {
                    if !openid.is_empty() && Some(openid.as_str()) == self.openid_value() {
                        self.note_arrival(Chat::C2c, &openid, &msg_id, at);
                        // The admin wrote to the bot: a passive reply window
                        // opens and the wakeup cycle restarts.
                        self.passive = Some(PassiveTarget {
                            msg_id: msg_id.clone(),
                            received_at: at,
                            replies_used: 0,
                        });
                        self.ledger.record_admin_message(at);
                        self.dirty = true;
                        // Only a read-only command gets an answer. A voice
                        // question arrives as an empty string: the transcript
                        // (or the refusal to guess) stands in for it.
                        //
                        // Private chat used to skip this scrub: a face arrived
                        // as the raw `<faceType=…>` tag and the model tried to
                        // read the numbers as a sentence. Group paths have
                        // always gone through `plain_text`; do the same here.
                        let heard = super::super::format::plain_text(&super::super::voice::heard(
                            &content,
                            attachment.as_ref(),
                        ));
                        if self
                            .assistant_correction(
                                super::super::llm::memory::Scope::Direct,
                                &openid,
                                &openid,
                                &msg_id,
                                &heard,
                            )
                            .await
                        {
                            return;
                        }
                        match super::super::routing::private(&heard) {
                            super::super::routing::Private::Command(cmd) => {
                                self.answer_command(cmd, now).await;
                            }
                            super::super::routing::Private::Query => self.answer_private_query(now),
                            super::super::routing::Private::Chat => {
                                self.answer_private_chat(
                                    &openid,
                                    &msg_id,
                                    &heard,
                                    attachment.as_ref(),
                                    rich.as_ref(),
                                    now,
                                );
                            }
                        }
                        // A new passive window: pending 开播/下播 go out now.
                        self.deliver_live(now).await;
                    } else {
                        tracing::debug!("QQ 网关收到绑定窗口外的消息，已忽略");
                    }
                }
            },
            GatewayEvent::GroupJoined { openid, at } => {
                self.note_group(&openid, at, GroupChange::Discovered);
            }
            GatewayEvent::GroupLeft { openid, at } => {
                self.note_group(&openid, at, GroupChange::Left);
            }
            GatewayEvent::GroupRejected { openid, at } => {
                self.note_group(&openid, at, GroupChange::Rejected);
            }
            GatewayEvent::GroupAt {
                openid,
                msg_id,
                author,
                observed_name,
                content,
                rich,
                attachment,
                quote,
                at,
            } => {
                self.note_group(&openid, at, GroupChange::Discovered);
                self.note_arrival(Chat::Group, &openid, &msg_id, at);
                self.observe_member_name(&openid, author.as_deref(), observed_name.as_ref())
                    .await;
                let heard = super::super::voice::heard(&content, attachment.as_ref());
                if self.answer_image_command(image_generation::Incoming {
                    group: &openid,
                    message_id: &msg_id,
                    actor: author.as_deref(),
                    text: &heard,
                    attachment: attachment.as_ref(),
                    quote: quote.as_ref(),
                    rich: rich.as_ref(),
                    addressed: true,
                    at,
                }) {
                    return;
                }
                if let Some((local_id, actor)) = self
                    .roster
                    .assistant_target(&openid)
                    .and_then(|(local_id, _)| author.as_deref().map(|actor| (local_id, actor)))
                {
                    if self
                        .assistant_correction(
                            super::super::llm::memory::Scope::Group(local_id),
                            &openid,
                            actor,
                            &msg_id,
                            &heard,
                        )
                        .await
                    {
                        return;
                    }
                }
                self.answer_group_at(
                    &openid,
                    &msg_id,
                    &heard,
                    attachment.as_ref(),
                    quote.as_ref(),
                    author.as_deref(),
                    rich.as_ref(),
                    observed_name.as_ref(),
                    at,
                );
                self.register_learning_line(&openid, &msg_id, &heard, at);
            }
            GatewayEvent::GroupMessage {
                openid,
                msg_id,
                author,
                observed_name,
                content,
                rich,
                author_bot,
                quote,
                attachment,
                mentions_bot,
                at,
            } => {
                self.note_arrival(Chat::Group, &openid, &msg_id, at);
                if !author_bot {
                    self.observe_member_name(&openid, author.as_deref(), observed_name.as_ref())
                        .await;
                    if self.answer_image_command(image_generation::Incoming {
                        group: &openid,
                        message_id: &msg_id,
                        actor: author.as_deref(),
                        text: &content,
                        attachment: attachment.as_ref(),
                        quote: quote.as_ref(),
                        rich: rich.as_ref(),
                        addressed: mentions_bot
                            || super::super::routing::mentions(&content, &self.cfg.qq.app_id),
                        at,
                    }) {
                        return;
                    }
                    if let Some((local_id, actor)) = self
                        .roster
                        .assistant_target(&openid)
                        .and_then(|(local_id, _)| author.as_deref().map(|actor| (local_id, actor)))
                    {
                        let addressed = mentions_bot
                            || super::super::routing::mentions(&content, &self.cfg.qq.app_id)
                            || super::super::routing::calls_bot(&content, &self.cfg.llm.aliases);
                        if addressed
                            && self
                                .assistant_correction(
                                    super::super::llm::memory::Scope::Group(local_id),
                                    &openid,
                                    actor,
                                    &msg_id,
                                    &content,
                                )
                                .await
                        {
                            return;
                        }
                    }
                }
                self.answer_group_message(
                    &openid,
                    &msg_id,
                    &content,
                    author_bot,
                    quote.as_ref(),
                    attachment.as_ref(),
                    mentions_bot,
                    author.as_deref(),
                    rich.as_ref(),
                    observed_name.as_ref(),
                    at,
                );
                if !author_bot {
                    self.register_learning_line(&openid, &msg_id, &content, at);
                }
            }
            GatewayEvent::Judged {
                openid,
                msg_id,
                author,
                content,
                rich,
                attachment,
                image,
                brief,
                force_followup,
                route,
                at,
            } => {
                if !route.permit.is_current() {
                    return;
                }
                self.note_arrival(Chat::Group, &openid, &msg_id, at);
                self.answer_group_judged(
                    events::Asked {
                        openid: &openid,
                        msg_id: &msg_id,
                        content: &content,
                        rich: rich.as_ref(),
                        attachment: attachment.as_ref(),
                        image,
                        author: author.as_deref(),
                        brief: brief.as_ref(),
                        force_followup,
                        purpose: route.purpose,
                        sampling: Some(route.sampling),
                        judged_trigger: Some(route.trigger),
                        usage_context: Some(&route.usage_context),
                    },
                    now.max(at),
                );
            }
            GatewayEvent::FriendAdd {
                openid,
                event_id,
                at,
            } => match self.binder.on_friend_add(&openid, at) {
                BindDecision::Bind { openid, via } => {
                    self.finish_bind(&openid, via, None, event_id.as_deref(), at)
                        .await;
                }
                BindDecision::Ignore => {
                    tracing::debug!("QQ 网关收到绑定窗口外的加好友事件，已忽略")
                }
            },
        }
        self.maybe_consolidate(now);
        let digest = self.digest(now);
        self.publish(now, &digest);
        self.publish_controls(now);
    }

    /// Answer a read-only command with one passive reply. Rate-limited;
    /// reads state, never changes it (besides the reply slot it uses).
    pub(super) async fn answer_command(&mut self, cmd: commands::Cmd, now: u64) {
        if !self.cfg.enabled || !self.cfg.commands_enabled || !self.gateway_owner {
            tracing::debug!("QQ 指令未启用或本节点不是网关节点，已忽略");
            return;
        }
        if !self.limiter.allow(now) {
            tracing::debug!("QQ 指令回复过于频繁，已忽略");
            return;
        }
        let Some(target) = self.passive.clone().filter(|target| target.usable(now)) else {
            return;
        };
        let digest = self.digest(now);
        let ctx = self.render_context(now, digest.owner.clone(), None);
        let watched: HashMap<String, String> = self
            .watch_channels
            .iter()
            .flat_map(|channel| {
                channel.accounts.iter().map(|(p, id)| {
                    (
                        super::super::config::watch_account_ident(p, id),
                        channel.name.clone(),
                    )
                })
            })
            .collect();
        let mut grouped: Vec<(String, commands::StatusChannel)> = Vec::new();
        for obs in &self.live_now {
            let watched_name = watched.get(&obs.ident()).cloned();
            let name = watched_name
                .clone()
                .or_else(|| obs.readable_name())
                .unwrap_or_default();
            let key = if watched_name.is_some() {
                format!("watch:{name}")
            } else if name.is_empty() {
                obs.ident()
            } else {
                format!("{}:{name}", obs.platform)
            };
            if let Some((_, channel)) = grouped.iter_mut().find(|(existing, _)| existing == &key) {
                if !channel
                    .platforms
                    .iter()
                    .any(|platform| platform == &obs.platform)
                {
                    channel.platforms.push(obs.platform.clone());
                }
            } else {
                grouped.push((
                    key,
                    commands::StatusChannel {
                        name,
                        platforms: vec![obs.platform.clone()],
                    },
                ));
            }
        }
        let live_names: Vec<_> = grouped.into_iter().map(|(_, channel)| channel).collect();
        let open = self
            .tracker
            .open_entries()
            .into_iter()
            .map(|(kind, node, since, severity)| commands::OpenEntry {
                kind,
                node,
                since,
                severity,
            })
            .collect();
        let text = commands::reply(
            cmd,
            &commands::View {
                now,
                ctx: &ctx,
                digest: &digest,
                ledger: &self.ledger,
                open,
                passive: Some(&target),
                live: live_names,
                watch: &self.watch_channels,
                gateway_online: self.gateway_state.0 == "online",
                membership_paused: self.was_membership_blocked,
            },
        );
        self.send_private_reply(&target, &text, format!("notify.command:{cmd:?}"), now)
            .await;
    }

    /// The private form of the group 「查询」: the same card, answered
    /// through the passive window the admin just opened.
    pub(super) fn answer_private_query(&mut self, now: u64) {
        if !self.cfg.enabled || !self.cfg.commands_enabled || !self.gateway_owner {
            tracing::debug!("QQ 查询未启用或本节点不是网关节点，已忽略");
            return;
        }
        if !self.limiter.allow(now) {
            tracing::debug!("QQ 查询回复过于频繁，已忽略");
            return;
        }
        let Some(target) = self.passive.clone().filter(|target| target.usable(now)) else {
            return;
        };
        let Some(openid) = self
            .openid_value()
            .filter(|id| !id.is_empty())
            .map(str::to_string)
        else {
            return;
        };
        let Some(sender) = self.group_sender() else {
            return;
        };
        let seq = target.replies_used + 1;
        if let Some(passive) = self.passive.as_mut().filter(|p| p.msg_id == target.msg_id) {
            passive.replies_used = seq;
        }
        let msg_id = target.msg_id;
        let context = AttemptContext::new("notify.command", "notify.command:Query", "command");
        tokio::spawn(async move {
            group_send::answer_c2c_query(&sender, &openid, &msg_id, seq, &context, now).await;
        });
    }

    pub(super) async fn send_private_reply(
        &mut self,
        target: &PassiveTarget,
        text: &str,
        key: String,
        now: u64,
    ) {
        let Some(sink) = self.sink() else {
            return;
        };
        let token =
            match tokio::time::timeout(Duration::from_secs(SEND_CAP_SECS), sink.token()).await {
                Ok(Ok(token)) => token,
                _ => return,
            };
        let seq = target.replies_used + 1;
        if !sink.is_current() {
            return;
        }
        let result = api::send_c2c(
            &self.http,
            self.cfg.qq.api_base(),
            &token,
            &C2cMessage {
                openid: self.openid_value().unwrap_or_default(),
                content: text,
                markdown: false,
                mode: QqMode::Passive,
                msg_id: Some(&target.msg_id),
                event_id: None,
                msg_seq: seq,
            },
            &AttemptContext::new("notify.command", key, "command"),
            now,
        )
        .await;
        if result.http_status != 0 {
            if let Some(passive) = self.passive.as_mut().filter(|p| p.msg_id == target.msg_id) {
                passive.replies_used = seq;
            }
        }
        if !result.ok {
            tracing::debug!(
                "QQ 指令回复未送达：http={} code={:?}",
                result.http_status,
                result.code
            );
        }
    }

    pub(super) async fn finish_bind(
        &mut self,
        openid: &str,
        via: BindVia,
        msg_id: Option<&str>,
        event_id: Option<&str>,
        at: u64,
    ) {
        if !self.binding_writer_current(now_secs()) {
            self.binder.cancel();
            tracing::debug!("QQ 绑定窗口已取消：本节点已不是可写节点");
            return;
        }
        // Save first, sealed in `notify-openid`: the binding must survive a
        // failed reply. A concurrent bind/unbind or credential change wins
        // over this connection's captured revision.
        let write = OpenidWrite {
            change: OpenidChange::Set {
                value: zeroize::Zeroizing::new(openid.to_string()),
                via: match via {
                    BindVia::Message => "message",
                    BindVia::FriendAdd => "friend_add",
                },
            },
            expected: Some(self.openid.revision),
            writer: self.node_id.clone(),
            now: at,
        };
        let expected_generation = self.cred_meta.generation;
        let expected_appid = self.cfg.qq.app_id.trim().to_string();
        let expected_secret = self.secret_rev;
        match store::write_openid_with(&self.store, write, move |tx| {
            let meta = super::super::credentials::load_meta_tx(tx)?;
            let config = tx.read(store::CONFIG_RECORD)?;
            let appid = config
                .as_ref()
                .and_then(|doc| doc.value.pointer("/qq/app_id"))
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .trim();
            let secret_revision = tx.read(store::SECRETS_RECORD)?.map(|doc| doc.revision);
            if meta.generation != expected_generation
                || appid != expected_appid
                || secret_revision != expected_secret
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "机器人凭据已更新，请重新绑定",
                ));
            }
            Ok(())
        }) {
            Ok(revision) => {
                tracing::info!(
                    "QQ 通知管理员 openid 已绑定 (openid=<set>, revision {})",
                    revision
                );
                self.reload_settings();
                // 1b: every current member gets the new value.
                super::super::openid_sync::spawn_push(
                    Arc::clone(&self.store),
                    self.node_id.clone(),
                );
            }
            Err(error) => {
                self.binder.cancel();
                tracing::warn!("QQ 通知 openid 保存失败 ({:?})", error.kind());
                return;
            }
        }
        if via == BindVia::Message {
            self.ledger.record_admin_message(at);
            self.dirty = true;
        }
        self.refresh_profile(at).await;
        let digest = self.digest(now_secs());
        self.apply_digest(
            &digest,
            crate::cluster::membership::membership_block_reason().is_some(),
            now_secs(),
        );
        let Some(sink) = self.sink() else {
            return;
        };
        let token = match sink.token().await {
            Ok(token) => token,
            Err(error) => {
                tracing::debug!("绑定成功回复取消：{}", error.reason);
                return;
            }
        };
        if !sink.is_current() {
            return;
        }
        let result = api::send_c2c(
            &self.http,
            self.cfg.qq.api_base(),
            &token,
            &C2cMessage {
                openid,
                content: &format::with_sender(
                    "绑定成功",
                    &self.render_context(at, None, None).node_name(&self.node_id),
                ),
                markdown: false,
                mode: QqMode::Passive,
                msg_id,
                event_id,
                msg_seq: 1,
            },
            &AttemptContext::new("notify.bind", "notify.bind", "bind"),
            at,
        )
        .await;
        if let Some(msg_id) = msg_id {
            self.passive = Some(PassiveTarget {
                msg_id: msg_id.to_string(),
                received_at: at,
                replies_used: 1,
            });
        }
        if !result.ok {
            tracing::debug!(
                "绑定成功回复未送达：http={} code={:?}",
                result.http_status,
                result.code
            );
        }
    }

    /// A queued message can arrive before the next ordinary cluster tick.
    /// Re-read that authority immediately before the binding transaction;
    /// never hold a cluster guard while the store commits.
    pub(super) fn binding_writer_current(&self, now: u64) -> bool {
        if !self.writer.as_ref().is_some_and(|writer| writer.is_local)
            || !self.gateway_owner
            || !self.credentials_ready()
            || self.gateway_blocker.is_some()
            || self
                .gateway_holder
                .as_ref()
                .is_some_and(|holder| !holder.is_local)
        {
            return false;
        }
        let digest = self.digest(now);
        self.owner_permit
            .as_ref()
            .is_some_and(authority::Permit::writer_current)
            && authority::may_identify(&digest).is_ok()
    }
}
