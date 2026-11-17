//! Turning queue items into QQ messages: render, spend a passive reply, and
//! say so in the system log. Nothing here decides *what* to send.

use super::super::llm::comment::Miss;
use super::*;

impl Worker {
    /// The assistant's one line for a go-live notice, or why there is none.
    ///
    /// Deliberately outside the `Job` path: this reply has no conversation, no
    /// history and no scope, so it must not spend a memory lease or a per-group
    /// budget that belongs to the chat. Production sends through the grace
    /// window instead; the full wait is what the failure modes are tested on.
    #[cfg(test)]
    pub(super) async fn live_comment(
        &self,
        batch: &[super::super::policy::OutItem],
        now: u64,
    ) -> Result<String, Miss> {
        // The episode cache keys on the channel, not on this batch: a streamer
        // on both lists pays for one caption and both notices carry it.
        let mut pending = self.caption_pending(batch, now).await?;
        pending.line().await
    }

    /// The caption attempt for one go-live batch, without waiting for it.
    ///
    /// The render starts in its own task and finishes on its own deadline, so
    /// a notice that will not wait can still leave it running and send the
    /// line afterwards.
    pub(super) async fn caption_pending(
        &self,
        batch: &[super::super::policy::OutItem],
        now: u64,
    ) -> Result<caption::Pending, Miss> {
        let [item] = batch else {
            return Err(Miss::Several);
        };
        let live = item.extra.live.clone().ok_or(Miss::NoDetail)?;
        Ok(self.captions.start(&self.caption(live), now).await)
    }

    /// Send the line of a notice that went out without it.
    ///
    /// One short message per episode, never a second notice: the alert above
    /// it already carried the name, the title and the start time. Runs on the
    /// worker tick because sending needs the ledger and the passive slot, and
    /// a moved-out worker cannot be borrowed by the render task.
    pub(super) async fn flush_comments(&mut self, now: u64) {
        if self.follow_ups.is_empty() {
            return;
        }
        let mut keep = Vec::new();
        for follow in std::mem::take(&mut self.follow_ups) {
            match follow.pending.settled() {
                Some(Ok(line)) => {
                    let rendered = self.comment_message(&follow, &line);
                    match self
                        .send_current(&rendered, now, Some(follow.pending.current_guard()))
                        .await
                    {
                        SendOutcome::Delivered { .. } => tracing::info!(
                            "QQ 开播评论已补发：{}（{} 字）",
                            crate::logging::safe_text(&follow.name, 40),
                            line.chars().count()
                        ),
                        SendOutcome::Retry { reason, .. }
                        | SendOutcome::Undeliverable { reason, .. } => tracing::info!(
                            "QQ 开播评论没补上：{}；{}",
                            crate::logging::safe_text(&follow.name, 40),
                            self.mask(&reason)
                        ),
                    }
                }
                // The render task already reported the miss.
                Some(Err(_)) => {}
                None if now < follow.until => keep.push(follow),
                None => {}
            }
        }
        self.follow_ups = keep;
    }

    /// The follow-up body: just the line, with its own identity so the history
    /// records it apart from the notice it failed to ride.
    fn comment_message(&self, follow: &caption::FollowUp, line: &str) -> Rendered {
        Rendered {
            attempt: super::super::sink::AttemptContext::new(
                "notify.caption",
                format!("notify.caption:{}", follow.pending.episode()),
                "caption",
            ),
            text: line.to_string(),
            minimal: line.to_string(),
            markdown: None,
            caption: None,
            references: follow.pending.references(),
            cover: None,
            critical: false,
            undelivered_included: false,
        }
    }

    /// A new gateway holder takes the next term; losing it drops the term.
    pub(super) fn update_live_term(&mut self) {
        if self.gateway_owner {
            if self.live_term.is_none() {
                let term = self.ledger.live.term + 1;
                self.ledger.live.term = term;
                self.live_term = Some(term);
                self.dirty = true;
            }
        } else {
            self.live_term = None;
        }
    }

    /// The streaming runtime's source/end signal (recorded on any node; the
    /// gateway holder sends after the heartbeat carries it).
    pub fn on_live_signal(&mut self, signal: super::super::live_events::LiveSignal, now: u64) {
        use super::super::live_events::{LiveSignal, SourceOutcome};
        let changed = match signal {
            LiveSignal::Source(info) => match self.ledger.live.source(&info, now) {
                SourceOutcome::Started(generation) => {
                    tracing::info!("QQ 开播通知：第 {} 场直播开始", generation);
                    true
                }
                SourceOutcome::Switched(generation, switch_seq) => {
                    tracing::info!(
                        "QQ 换台通知：第 {} 场直播第 {} 次换台",
                        generation,
                        switch_seq
                    );
                    true
                }
                SourceOutcome::Same(_) => false,
            },
            LiveSignal::Ended(cause, detail) => {
                let ended = self.ledger.live.end_with(now, cause, detail);
                if ended {
                    // The operator reads the same 结束原因 wording the notice
                    // uses, never the wire code (`source_ended`).
                    tracing::info!(
                        "QQ 下播通知：结束原因 {}",
                        cause.notice_label(self.ledger.live.broadcast.newest_source())
                    );
                }
                ended
            }
        };
        if changed {
            self.ledger.touch(&self.node_id, now);
            self.dirty = true;
            self.save_state(now);
        }
    }

    /// Addendum E ladder for due 开播/换台/下播 notices (gateway holder only).
    pub(super) async fn deliver_live(&mut self, now: u64) {
        let term = self
            .live_term
            .filter(|_| self.gateway_owner && self.capable());
        if term.is_none() || self.ledger.live.due_events().is_empty() {
            return;
        }
        let Some(sink) = self.sink() else {
            return;
        };
        // Older background saves land first so they never overwrite a record.
        if let Some(task) = self.save_task.take() {
            let _ = task.await;
        }
        let commit = StoreCommit {
            store: Arc::clone(&self.store),
            last_outcome: self.last_outcome.clone(),
            settings: self.settings_fp.clone(),
        };
        let mut passive = self.passive.take();
        let sender_name = self
            .node_names
            .get(&self.node_id)
            .map(String::as_str)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or(&self.node_id);
        let report = {
            let mut driver = super::super::live_events::Driver {
                ledger: &mut self.ledger,
                passive: passive.as_mut(),
                term,
                node: &self.node_id,
                sender_name,
                enabled: self.cfg.live_events_enabled,
                now,
            };
            super::super::live_events::drive(&mut driver, &sink, &commit).await
        };
        self.passive = passive;
        self.apply_live_report(&report, now);
    }

    pub(super) fn apply_live_report(
        &mut self,
        report: &super::super::live_events::DriveReport,
        now: u64,
    ) {
        if let Some((code, since, month_sent)) = report.refusal_began {
            tracing::warn!(
                "QQ 主动推送被拒绝 (code {})，自 {} 起；本月已送达主动推送 {} 条",
                code,
                super::super::live_events::rfc3339(since),
                month_sent
            );
        }
        for (kind, channel) in &report.delivered {
            let month_sent = self
                .ledger
                .live
                .active_push
                .get(&self.node_id)
                .map(|push| push.month_sent)
                .unwrap_or(0);
            tracing::info!(
                "QQ {}通知已送达 ({})；本月主动推送 {} 条",
                if *kind == super::super::live_events::LiveKind::LiveStart {
                    "开播"
                } else {
                    "下播"
                },
                channel.as_str(),
                month_sent
            );
            self.outcome(true, now, Some(channel.as_str()), None, None, None, false);
        }
        if !report.skipped.is_empty() {
            self.outcome(
                false,
                now,
                None,
                None,
                Some("额度不足，已挂起".into()),
                None,
                false,
            );
            if let Some(outcome) = self.last_outcome.as_mut() {
                outcome.status = Some("skipped_quota".into());
            }
        }
        if report.changed {
            self.ledger.touch(&self.node_id, now);
            self.dirty = true;
        }
    }

    pub fn new(store: Arc<Store>, node_id: String) -> Self {
        Self::with_watch_index(store, node_id, watch_index::WatchIndex::default())
    }

    pub(crate) fn with_watch_index(
        store: Arc<Store>,
        node_id: String,
        watch_index: watch_index::WatchIndex,
    ) -> Self {
        authority::mark_process_started();
        let mut persisted = store::load_state(&store);
        let (gateway_tx, gateway_rx) = mpsc::channel(GATEWAY_EVENTS);
        let (inflight_drain_tx, inflight_drain_rx) = mpsc::channel(GATEWAY_EVENTS);
        let now = now_secs();
        persisted.ledger.clamp_future(now);
        persisted.ledger.local = node_id.clone();
        super::super::card_font::adopt(&store);
        let mut worker = Self {
            settings: Arc::new(store::SettingsReader::new(Arc::clone(&store))),
            settings_stamp: None,
            store,
            http: reqwest::Client::new(),
            llm_http: crate::notify::llm::complete::client(),
            tokens: Arc::new(TokenCache::default()),
            node_id,
            cfg: NotifyConfig::default(),
            cfg_rev: None,
            cred_meta: Default::default(),
            openid_rebind: false,
            cluster_generation: 0,
            secret: None,
            secret_rev: None,
            openid: OpenidState::default(),
            policy: PolicyConfig::from_config(&NotifyConfig::default()),
            tracker: Tracker::default(),
            ledger: persisted.ledger,
            last_outcome: persisted.last_outcome,
            binder: Binder::default(),
            passive: None,
            ever_healthy: HashSet::new(),
            previous_owner: None,
            last_authority_seen: now,
            started_at: now,
            next_send_at: 0,
            retry_secs: RETRY_MIN_SECS,
            bad_credentials: false,
            gateway: None,
            gateway_state: ("off", now, None),
            gateway_tx,
            gateway_rx,
            inflight_drain_tx,
            inflight_drain_rx,
            authority: Authority::None,
            gateway_owner: false,
            bot_profile: Default::default(),
            bot_profile_checked: (None, None, 0),
            bot_resolution: Default::default(),
            owner_recovery: Default::default(),
            owner_permit: None,
            control_initialized: false,
            control_baseline: false,
            control_unknown: Default::default(),
            control_sequence: 0,
            control_saved_at: 0,
            control_save: None,
            control_snapshot: None,
            control_loaded: (None, None, None),
            control_sync_failed: false,
            owner_hint: None,
            writer: None,
            sender_block_reason: None,
            gateway_holder: None,
            gateway_blocker: None,
            no_capable_node: false,
            cluster_cfg: None,
            loaded_at: 0,
            dirty: false,
            saved_at: now,
            signature: std::sync::Mutex::new(String::new()),
            pending_failover: None,
            gateway_fatal: None,
            held: Vec::new(),
            live_watch: LiveWatch::default(),
            watch_index,
            live_now: Vec::new(),
            watch_channels: Vec::new(),
            group_channels: Vec::new(),
            group_live: LiveWatch::default(),
            roster: super::super::groups::Roster::default(),
            group_queries: HashMap::new(),
            llm_tasks: std::sync::Arc::new(std::sync::Mutex::new(HashMap::new())),
            gate: Arc::new(std::sync::Mutex::new(Gate::new())),
            llm_direct: Budget::default(),
            direct_binding: None,
            direct_task: None,
            llm_providers: Vec::new(),
            llm_search_keys: std::collections::BTreeMap::new(),
            llm_decide_key: zeroize::Zeroizing::new(String::new()),
            judge_calls: HashMap::new(),
            #[cfg(test)]
            sample_roll: None,
            llm_memory: std::sync::Arc::new(std::sync::Mutex::new(
                super::super::llm::memory::Memory::new(),
            )),
            captions: Arc::new(caption::Captions::default()),
            llm_images: Arc::new(std::sync::Mutex::new(
                super::super::llm::image_state::ImageState::default(),
            )),
            image_generation_slots: Arc::new(tokio::sync::Semaphore::new(1)),
            follow_ups: Vec::new(),
            participation: Arc::new(std::sync::Mutex::new(ParticipationBook::default())),
            name_attempts: HashMap::new(),
            limiter: commands::Limiter::default(),
            was_membership_blocked: false,
            pull_key: None,
            expired_no_sender: 0,
            warned_no_sender: false,
            settings_fp: persisted.settings,
            node_names: HashMap::new(),
            capable_nodes: (0, 0),
            save_task: None,
            live_term: None,
            recorder: Authority::None,
            recorder_edges: observer::Edges::default(),
            recorder_observed_at: None,
            recorder_failover: None,
            last_quorum_seen: now,
            running: false,
        };
        worker.reload_settings();
        crate::app_state::AppState::current().set_notify_book(Arc::clone(&worker.participation));
        worker
    }
    pub(super) async fn deliver(&mut self, now: u64, digest: &ClusterDigest) {
        let expired = self.tracker.expire(now);
        if !expired.is_empty() {
            if self.authority != Authority::None {
                self.ledger
                    .record_undelivered(expired.len() as u32, "超过 1 小时未能送达", now);
                self.dirty = true;
            } else if self.capable() {
                // No node could send for an hour (H2): count it and say so once.
                self.expired_no_sender =
                    self.expired_no_sender.saturating_add(expired.len() as u32);
                if !self.warned_no_sender {
                    self.warned_no_sender = true;
                    tracing::warn!(
                        "QQ 通知：{} 条通知在 1 小时内没有节点能够发送，已丢弃",
                        expired.len()
                    );
                }
            }
        }
        if self.authority == Authority::Fallback {
            // The fallback sender only speaks for itself (review §0.8).
            self.tracker
                .discard(|item| item.kind != EventKind::QuorumLost);
        }
        if self.count_unconfigured(now, digest) {
            return;
        }
        if self.authority == Authority::None || !self.capable() || now < self.next_send_at {
            return;
        }
        let mut batch = self.tracker.take_batch(now, &self.policy);
        if batch.is_empty() {
            return;
        }
        // A linked platform can start while this notice waits for coalescing
        // or retry. Render the current sources without queuing another event.
        for item in &mut batch {
            if item.kind == EventKind::StreamLive {
                if let Some(info) = self
                    .watch_channels
                    .iter()
                    .find(|channel| channel.key() == item.key)
                    .and_then(|channel| channel.live_info(&self.live_now))
                {
                    item.extra.live = Some(info);
                }
            }
        }
        let label = match self.authority {
            Authority::Fallback => Some(format::LABEL_FALLBACK.to_string()),
            _ => None,
        };
        let mut rendered = self.render(&batch, now, digest.owner.clone(), label);
        // Keep the title for the next notice's caption before this one ships.
        for item in &batch {
            if item.kind != EventKind::StreamLive {
                continue;
            }
            if let Some(title) = item
                .extra
                .live
                .as_ref()
                .and_then(|live| live.title.as_deref())
            {
                super::super::live::remember_title(&item.key, title, now);
            }
        }
        // One line, produced once here and then carried unchanged to the admin
        // and to every group: the notice is a single message with several
        // destinations, not one message per destination. Only a go-live has
        // anything to caption; other alerts in this batch would otherwise be
        // reported as a failed caption attempt.
        // The line rides the same message when it is ready inside the grace
        // window. Past it the notice goes alone and the render keeps running:
        // a live alert that arrives a minute late is worse than one without a
        // caption, and the caption still owes this chat a message.
        let mut late: Option<caption::FollowUp> = None;
        if self.cfg.llm.comment_live && batch.iter().any(|item| item.kind == EventKind::StreamLive)
        {
            // Several go-lives in one batch have no single sentence between
            // them; the notices still go out, just without one.
            let grace = self.cfg.llm.caption_grace();
            if let Ok(mut pending) = self.caption_pending(&batch, now).await {
                match pending.line_within(grace).await {
                    Ok(line) => {
                        rendered.caption = Some(super::super::sink::GuardedCaption {
                            text: line,
                            current: pending.current_guard(),
                            references: pending.references(),
                        });
                    }
                    Err(Miss::Late) => late = Some(caption::FollowUp::new(pending, now, grace)),
                    // A real failure is logged once by the render task.
                    Err(_) => {}
                }
            }
        }
        let outcome = match tokio::time::timeout(Duration::from_secs(SEND_CAP_SECS), async {
            rendered.cover = match group_send::fetch_image(
                &self.http,
                live_cover_url(&batch),
                group_send::COVER_MAX,
            )
            .await
            {
                Some(bytes) => super::super::qq::card::prepare_live_cover(bytes).await,
                None => None,
            };
            self.send(&rendered, now).await
        })
        .await
        {
            Ok(outcome) => outcome,
            Err(_) => SendOutcome::Retry {
                reason: "QQ 发送超时".to_string(),
                code: None,
                trace_id: None,
            },
        };
        match outcome {
            SendOutcome::Delivered { mode, trace_id } => {
                self.tracker.delivered(&batch, now);
                for item in &batch {
                    match item.item {
                        ItemKind::Alert if item.kind != EventKind::Test => {
                            self.ledger.record_notified(&item.key, now);
                            if let Some(live) = item.extra.live.as_ref() {
                                for key in &live.episode_keys {
                                    self.ledger.record_notified(key, now);
                                }
                            }
                            log_watch_live_delivered(item);
                        }
                        ItemKind::Resolved { .. } => self.ledger.record_resolved(&item.key, now),
                        _ => {}
                    }
                }
                for item in std::mem::take(&mut self.held) {
                    self.ledger.record_resolved(&item.key, now);
                }
                // Structured, not string matching: every body (full or
                // minimal) carries the 未送达 count when there is one.
                if rendered.undelivered_included {
                    self.ledger.mark_undelivered_reported();
                }
                self.retry_secs = RETRY_MIN_SECS;
                self.next_send_at = 0;
                self.no_capable_node = false;
                // The notice went out alone: its line still owes this chat one
                // short message, sent as soon as the render lands.
                if let Some(follow) = late.take() {
                    self.follow_ups.push(follow);
                }
                self.outcome(true, now, Some(mode), None, None, trace_id, false);
            }
            SendOutcome::Retry {
                reason,
                code,
                trace_id,
            } => {
                self.tracker.requeue(batch);
                self.next_send_at = (now + self.retry_secs).max(self.ledger.rate_limited_until);
                self.retry_secs = (self.retry_secs * 2).min(RETRY_MAX_SECS);
                let reason = self.mask(&reason);
                self.ledger.set_reason(&reason, now);
                self.outcome(false, now, None, code, Some(reason), trace_id, false);
            }
            SendOutcome::Undeliverable {
                reason,
                code,
                trace_id,
                bad_credentials,
            } => {
                let reason = self.mask(&reason);
                tracing::warn!(
                    "QQ 通知无法送达：{} (code {:?}, trace {:?})",
                    reason,
                    code,
                    trace_id
                );
                // Resolved items are not 「未送达」: they wait and ride along
                // with the next delivered message (spec §5).
                let (resolved, alerts): (Vec<OutItem>, Vec<OutItem>) = batch
                    .into_iter()
                    .partition(|item| matches!(item.item, ItemKind::Resolved { .. }));
                self.held.extend(resolved);
                if self.held.len() > MAX_HELD {
                    let excess = self.held.len() - MAX_HELD;
                    self.held.drain(..excess);
                }
                if !alerts.is_empty() {
                    self.ledger
                        .record_undelivered(alerts.len() as u32, &reason, now);
                }
                if bad_credentials {
                    self.bad_credentials = true;
                    self.gateway = None;
                }
                self.outcome(false, now, None, code, Some(reason), trace_id, false);
            }
        }
        self.ledger.touch(&self.node_id, now);
        self.dirty = true;
        self.save_state(now);
    }

    /// No node is fully configured (AppSecret and openid) while enabled:
    /// the writer node (execution primary, or the single node) counts the
    /// ready items as undelivered at once and raises `no_capable_node`,
    /// rather than letting them expire silently (contract line 23; Clerk's
    /// 1a gate). Resolved items are held, as for any undeliverable send.
    /// Returns true when it handled the batch.
    pub(super) fn count_unconfigured(&mut self, now: u64, digest: &ClusterDigest) -> bool {
        let peer_capable = digest.nodes.iter().any(|node| {
            node.id != digest.local
                && node.fresh
                && node.notify_capable
                && authority::credentials_current(node, self.cluster_generation)
        });
        let orphaned = self.cfg.enabled
            && !self.capable()
            && !peer_capable
            && self.authority == Authority::None
            && self.writer.as_ref().is_some_and(|writer| writer.is_local);
        if !orphaned {
            if self.capable() || peer_capable {
                self.no_capable_node = false;
            }
            return false;
        }
        let batch = self.tracker.take_batch(now, &self.policy);
        if batch.is_empty() {
            return false;
        }
        let (resolved, alerts): (Vec<OutItem>, Vec<OutItem>) = batch
            .into_iter()
            .partition(|item| matches!(item.item, ItemKind::Resolved { .. }));
        self.held.extend(resolved);
        if self.held.len() > MAX_HELD {
            let excess = self.held.len() - MAX_HELD;
            self.held.drain(..excess);
        }
        let alerts = alerts
            .iter()
            .filter(|item| item.kind != EventKind::Test)
            .count();
        if alerts > 0 {
            self.ledger
                .record_undelivered(alerts as u32, REASON_NO_CAPABLE_NODE, now);
            if !self.no_capable_node {
                tracing::warn!(
                    "QQ 通知：{} 条通知未送达，{}",
                    alerts,
                    REASON_NO_CAPABLE_NODE
                );
            }
            self.no_capable_node = true;
            self.dirty = true;
        }
        true
    }

    pub(super) fn render_context(
        &self,
        now: u64,
        owner: Option<String>,
        label: Option<String>,
    ) -> RenderContext {
        RenderContext {
            now,
            reporter: self.node_id.clone(),
            active_owner: owner,
            label,
            undelivered: self.ledger.undelivered_pending(),
            undelivered_reason: self.ledger.last_reason.as_ref().map(|r| r.reason.clone()),
            markdown: false,
            names: self.node_names.clone(),
            held: Vec::new(),
        }
    }

    pub(super) fn render(
        &self,
        batch: &[OutItem],
        now: u64,
        owner: Option<String>,
        label: Option<String>,
    ) -> Rendered {
        let mut ctx = self.render_context(now, owner, label);
        if batch.iter().all(|item| item.kind != EventKind::Test) {
            ctx.held = self.held.clone();
        }
        let text = format::render(batch, &ctx);
        let markdown = (self.cfg.style == "markdown").then(|| {
            let mut markdown_ctx = ctx.clone();
            markdown_ctx.markdown = true;
            format::render(batch, &markdown_ctx)
        });
        Rendered {
            attempt: {
                let all: Vec<_> = batch.iter().chain(ctx.held.iter()).collect();
                let keys: std::collections::BTreeSet<_> =
                    all.iter().map(|item| item.kind.key()).collect();
                let dedup: std::collections::BTreeSet<_> =
                    all.iter().map(|item| item.key.as_str()).collect();
                let test = all.iter().any(|item| item.kind == EventKind::Test);
                let fire = all.iter().any(|item| item.item == ItemKind::Alert);
                let resolved = all
                    .iter()
                    .any(|item| matches!(item.item, ItemKind::Resolved { .. }));
                AttemptContext {
                    key: if keys.len() == 1 {
                        (*keys.first().expect("one key")).to_string()
                    } else {
                        "notify.batch".into()
                    },
                    dedup: dedup.into_iter().collect::<Vec<_>>().join("|"),
                    phase: if test {
                        "test"
                    } else if fire && resolved {
                        "mixed"
                    } else if resolved {
                        "resolve"
                    } else {
                        "fire"
                    },
                    test,
                    suppressed: all
                        .iter()
                        .fold(0u32, |count, item| count.saturating_add(item.suppressed)),
                    undelivered: ctx.undelivered,
                }
            },
            text,
            minimal: format::minimal(batch, &ctx),
            markdown,
            caption: None,
            references: None,
            cover: None,
            // Only critical alerts may spend a 唤醒推送 (info/warning never).
            critical: batch.iter().any(|item| {
                item.severity() == super::super::event::Severity::Critical
                    && item.item == ItemKind::Alert
            }),
            undelivered_included: ctx.undelivered > 0,
        }
    }

    pub(super) async fn send(&mut self, rendered: &Rendered, now: u64) -> SendOutcome {
        self.send_current(rendered, now, None).await
    }

    async fn send_current(
        &mut self,
        rendered: &Rendered,
        now: u64,
        current: Option<super::super::llm::live::Guard>,
    ) -> SendOutcome {
        let Some(mut sink) = self.sink() else {
            return SendOutcome::Undeliverable {
                reason: "通知设置不完整".to_string(),
                code: None,
                trace_id: None,
                bad_credentials: false,
            };
        };
        sink.current = current;
        let mut passive = self.passive.take();
        let outcome = {
            let mut ctx = DeliveryContext {
                ledger: &mut self.ledger,
                passive: passive.as_mut(),
                now,
            };
            sink.send(rendered, &mut ctx).await
        };
        self.passive = passive;
        outcome
    }

    /// Watch-list go-live (the single call site; see `live.rs`).
    ///
    /// `seen` carries the status-card observations: the channel this node
    /// relays. Watched channels that are not relayed come from
    /// `watch_index.rs` (YouTube poll plus Twitch/Niconico overlay cards),
    /// appended here so both sources feed the private and group detectors.
    /// The index follows whichever of the two lists is on: they are
    /// independent, so a group-only roster must still be polled.
    pub(super) fn channel_live(&mut self, now: u64, seen: &[live::LiveObservation]) {
        let catalog = match super::super::config::WatchCatalog::load(&self.store) {
            Ok(catalog) => catalog,
            Err(error) => {
                tracing::debug!("QQ 关注频道读取失败 ({:?})", error.kind());
                self.live_now = seen.to_vec();
                return;
            }
        };
        self.watch_channels = live::resolve_watch(&self.cfg.watch, &catalog);
        self.group_channels = live::resolve_watch(&self.cfg.group_watch, &catalog);
        let can_send =
            self.cfg.enabled && matches!(self.authority, Authority::Primary | Authority::Delegate);
        self.watch_index.follow_lists(
            (can_send && self.cfg.watch.enabled).then_some(self.watch_channels.as_slice()),
            (can_send && self.cfg.group_watch.enabled).then_some(self.group_channels.as_slice()),
        );
        let mut seen = seen.to_vec();
        for obs in self.watch_index.observations(now) {
            match seen.iter_mut().find(|row| row.ident() == obs.ident()) {
                Some(existing) if existing.start_actual.is_none() && obs.start_actual.is_some() => {
                    *existing = obs;
                }
                Some(_) => {}
                None => seen.push(obs),
            }
        }
        self.live_now = seen.clone();
        let allowed: HashSet<String> = self
            .watch_channels
            .iter()
            .flat_map(|channel| channel.episode_keys())
            .collect();
        let announced: HashSet<String> = self
            .watch_channels
            .iter()
            .filter(|channel| channel.announced(&self.ledger))
            .flat_map(|channel| channel.episode_keys())
            .collect();
        // A queue left on the previous sender must disappear once a peer's
        // shared mark says that episode was delivered, whether the pending
        // item is keyed by the channel mark or by a per-account mark.
        self.tracker.discard(|item| {
            item.kind == EventKind::StreamLive
                && (!self.cfg.watch.enabled
                    || !allowed.contains(&item.key)
                    || announced.contains(&item.key))
        });
        let before = self.ledger.incidents.clone();
        let tracker = &self.tracker;
        // Only the sender ends episodes, so a standby need not read the
        // sources at all.
        let silent = if can_send {
            self.watch_index.silent(now, &seen)
        } else {
            HashMap::new()
        };
        let events = self.live_watch.channel_live(
            now,
            self.cfg.watch.enabled,
            &self.watch_channels,
            &seen,
            &silent,
            &mut self.ledger,
            can_send,
            |key| tracker.has_queued(key),
        );
        for event in events {
            self.tracker.on_event(event, &self.policy);
        }
        if self.ledger.incidents != before {
            self.dirty = true;
        }
        if can_send {
            self.announce_groups(now, &seen);
        }
    }

    /// Fan the opening notices out to every checked group. Marks and quota
    /// are recorded here, before the task runs, so a failed send is not
    /// retried every tick. The spawn retries 40034100 / 5xx / network inside
    /// itself (and waits 2 s between groups) without blocking this tick.
    pub(super) fn announce_groups(&mut self, now: u64, seen: &[live::LiveObservation]) {
        let groups: Vec<(u32, String, String)> = self
            .roster
            .live_targets()
            .into_iter()
            .map(|(local_id, openid, label)| (local_id, openid.to_string(), label))
            .collect();
        if groups.is_empty() || self.group_channels.is_empty() || self.secret.is_none() {
            return;
        }
        let refs: Vec<(u32, &str)> = groups
            .iter()
            .map(|(local_id, openid, _)| (*local_id, openid.as_str()))
            .collect();
        let tick = self.group_live.group_live(
            now,
            self.cfg.group_watch.enabled,
            &refs,
            &self.group_channels,
            seen,
            &mut self.ledger,
            true,
        );
        if tick.resolved {
            self.dirty = true;
        }
        // One notice per channel: a channel watched from several groups is
        // still one go-live, one message and one caption.
        let mut pending: Vec<(
            group_send::GroupTarget,
            group_send::LiveNotice,
            crate::notify::event::LiveInfo,
        )> = Vec::new();
        for (local_id, key, info) in tick.events {
            let Some((_, openid, label)) = groups.iter().find(|(id, _, _)| *id == local_id) else {
                continue;
            };
            if !self.ledger.active_budget_left(now) || self.ledger.modes.active_unavailable(now) {
                // Not marked: the next tick retries when the budget returns.
                // Do not WARN here — this loop runs every wake.
                tracing::debug!("QQ 群开播通知额度不足，其余群本轮不再发送");
                break;
            }
            self.ledger.record_notified(&key, now);
            self.ledger.record_active(now);
            self.dirty = true;
            pending.push((
                group_send::GroupTarget {
                    openid: openid.clone(),
                    label: label.clone(),
                },
                group_send::LiveNotice {
                    name: info.name.clone(),
                    platforms: info.platforms.clone(),
                    title: info.title.clone(),
                    thumbnail: info.thumbnail.clone(),
                    start_actual: info.start_actual.clone(),
                    is_premiere: info.is_premiere,
                    comment: None,
                },
                info,
            ));
        }
        if pending.is_empty() {
            return;
        }
        let Some(sender) = self.group_sender() else {
            return;
        };
        let mut notices: Vec<(
            group_send::LiveNotice,
            Vec<group_send::GroupTarget>,
            Option<caption::Caption>,
            String,
        )> = Vec::new();
        for (target, notice, info) in pending {
            match notices
                .iter_mut()
                .find(|(queued, _, _, _)| queued.name == notice.name)
            {
                Some((_, targets, _, _)) => targets.push(target),
                None => {
                    // Built here, not inside the spawn: `caption` borrows the
                    // worker, and one stream needs one caption however many
                    // groups it reaches.
                    let caption = self.cfg.llm.comment_live.then(|| self.caption(info));
                    let notice_id = format!(
                        "live:{}:{}",
                        notice.name,
                        notice.start_actual.as_deref().unwrap_or("")
                    );
                    notices.push((notice, vec![target], caption, notice_id));
                }
            }
        }
        let captions = Arc::clone(&self.captions);
        let participation = Arc::clone(&self.participation);
        let grace = self.cfg.llm.caption_grace();
        tokio::spawn(async move {
            let record = |target: &group_send::GroupTarget, text: &str, notice_id: &str| {
                let mut book = participation
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                // Retirement revokes the permit before clearing participation.
                // Check under this lock so a late send cannot re-arm it.
                if sender.is_current() {
                    book.note_notice(
                        &target.openid,
                        now_secs(),
                        text,
                        format!("{notice_id}:{}", target.openid),
                    );
                }
            };
            // Start every caption at once: a slow relay must not hold back the
            // channels that answered quickly.
            let mut pending: Vec<Option<caption::Pending>> = Vec::with_capacity(notices.len());
            for (_, _, caption, _) in &notices {
                pending.push(match caption {
                    Some(caption) => Some(captions.start(caption, now).await),
                    None => None,
                });
            }
            // The card gets the same grace the private notice gets: a line
            // that misses it is not worth a late card.
            let lines = futures_util::future::join_all(pending.iter_mut().map(|slot| async move {
                match slot {
                    Some(caption) => caption.line_within(grace).await.ok(),
                    None => None,
                }
            }))
            .await;
            // Cards that went out alone: their line follows as one short text,
            // to the groups that actually got the card.
            let mut later: Vec<(caption::Pending, Vec<group_send::GroupTarget>, String)> =
                Vec::new();
            for (index, (((mut notice, targets, _, notice_id), line), slot)) in
                notices.into_iter().zip(lines).zip(pending).enumerate()
            {
                // The line that missed the deadline may still land while the
                // card is being sent: the follow-up checks the render again
                // rather than trusting this snapshot.
                let had_line = line.is_some();
                notice.comment = line.zip(slot.as_ref()).map(|(text, pending)| {
                    super::super::sink::GuardedCaption {
                        text,
                        current: pending.current_guard(),
                        references: pending.references(),
                    }
                });
                group_send::wait_group_gap(index).await;
                let sent = group_send::send_live(&sender, &targets, notice, |target, text| {
                    record(target, text, &notice_id);
                })
                .await;
                if let Some(slot) = slot {
                    if !had_line {
                        let reached: Vec<group_send::GroupTarget> = sent
                            .iter()
                            .filter(|(_, ok)| *ok)
                            .filter_map(|(openid, _)| {
                                targets
                                    .iter()
                                    .find(|target| target.openid == *openid)
                                    .cloned()
                            })
                            .collect();
                        if !reached.is_empty() {
                            later.push((slot, reached, format!("{notice_id}:comment")));
                        }
                    }
                }
            }
            for (mut slot, targets, notice_id) in later {
                let Ok(line) = slot.line().await else {
                    continue;
                };
                let name = slot.name().to_string();
                let current = slot.current_guard();
                let original = sender.clone();
                let comment_sender = sender
                    .clone()
                    .with_current(Arc::new(move || original.is_current() && current()));
                let references = slot.references();
                let _activity = match references
                    .as_ref()
                    .map(|capture| capture.activity())
                    .transpose()
                {
                    Ok(activity) => activity,
                    Err(_) => continue,
                };
                group_send::send_comment(
                    &comment_sender,
                    &targets,
                    &name,
                    &line,
                    |target, text| {
                        if let Some(references) = references.as_ref() {
                            references.delivered(&format!("qq:{}", target.openid));
                        }
                        record(target, text, &notice_id);
                    },
                )
                .await;
            }
        });
    }
}
