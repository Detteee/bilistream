//! Turning queue items into QQ messages: render, spend a passive reply, and
//! say so in the system log. Nothing here decides *what* to send.

use super::*;

impl Worker {
    /// The assistant's one line for a go-live notice, or `None` when this batch
    /// is not a single go-live, no relay is usable, or the model took too long.
    ///
    /// Deliberately outside the `Job` path: this reply has no conversation, no
    /// history and no scope, so it must not spend a memory lease or a per-group
    /// budget that belongs to the chat.
    async fn live_comment(&self, batch: &[super::super::policy::OutItem]) -> Option<String> {
        let [item] = batch else {
            return None;
        };
        if item.kind != EventKind::StreamLive {
            return None;
        }
        let live = item.extra.live.as_ref()?;
        // A cover makes the line better, not possible: without a vision model
        // the same call runs text-only rather than skipping the caption.
        let wants_cover = live.thumbnail.is_some();
        let mut routes =
            super::super::llm::plan_routes(&self.cfg.llm, &self.llm_providers, wants_cover);
        let cover = if routes.is_empty() && wants_cover {
            routes = super::super::llm::plan_routes(&self.cfg.llm, &self.llm_providers, false);
            None
        } else {
            live.thumbnail.as_deref()
        };
        if routes.is_empty() {
            return None;
        }
        let search = super::super::llm::search_of(&self.cfg.llm, &self.llm_search_key);
        // What this streamer has been doing lately. Holodex answers from its
        // own index (no YouTube quota); the titles this node remembered are the
        // fallback when Holodex is not configured or does not know the channel.
        let mut recent: Vec<String> = match item.key.strip_prefix("stream.live:youtube:") {
            Some(channel) => crate::plugins::holodex::recent_videos(channel, 3)
                .await
                .unwrap_or_default(),
            None => Vec::new(),
        };
        if recent.is_empty() {
            recent = super::super::live::recent_titles(&item.key, 4)
                .into_iter()
                .filter(|title| Some(title.as_str()) != live.title.as_deref())
                .take(3)
                .collect();
        }
        let brief = super::super::llm::comment::Brief {
            name: &live.name,
            title: live.title.as_deref(),
            platforms: &live.platforms,
            recent: &recent,
            start: live.start_actual.as_deref(),
            cover,
        };
        super::super::llm::comment::live(
            &self.llm_http,
            &super::super::llm::persona(&self.store),
            &routes,
            search.as_deref(),
            &brief,
        )
        .await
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
        let mut persisted = store::load_state(&store);
        let (gateway_tx, gateway_rx) = mpsc::channel(GATEWAY_EVENTS);
        let now = now_secs();
        persisted.ledger.clamp_future(now);
        persisted.ledger.local = node_id.clone();
        super::super::card_font::adopt(&store);
        let mut worker = Self {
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
            sticker_streak: HashMap::new(),
            judged_burst: HashMap::new(),
            gateway: None,
            gateway_state: ("off", now, None),
            gateway_tx,
            gateway_rx,
            authority: Authority::None,
            gateway_owner: false,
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
            lost_primary_at: None,
            gateway_fatal: None,
            held: Vec::new(),
            live_watch: LiveWatch::default(),
            watch_index: watch_index::WatchIndex::default(),
            live_now: Vec::new(),
            watch_channels: Vec::new(),
            group_channels: Vec::new(),
            group_live: LiveWatch::default(),
            roster: super::super::groups::Roster::default(),
            group_queries: HashMap::new(),
            llm_queries: HashMap::new(),
            gate: Arc::new(std::sync::Mutex::new(Gate::new())),
            llm_direct: Budget::default(),
            llm_auto: HashMap::new(),
            density: HashMap::new(),
            llm_providers: Vec::new(),
            llm_search_key: zeroize::Zeroizing::new(String::new()),
            llm_decide_key: zeroize::Zeroizing::new(String::new()),
            judge_calls: HashMap::new(),
            llm_memory: std::sync::Arc::new(std::sync::Mutex::new(
                super::super::llm::memory::Memory::new(),
            )),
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
        // destinations, not one message per destination.
        if self.cfg.llm.comment_live {
            // The comment is a caption, not the notice itself: when it is slow
            // the notice ships without it rather than late.
            let started = std::time::Instant::now();
            let line = tokio::time::timeout(
                std::time::Duration::from_secs(COMMENT_CAP_SECS),
                self.live_comment(&batch),
            )
            .await
            .ok()
            .flatten();
            tracing::info!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                generated = line.is_some(),
                "开播评论"
            );
            if line.is_none() {
                // The switch is on, so silence here is a bug report. Say which
                // of the two it was: nothing to describe, or the model never
                // answered. Without that, "no comment" and "no switch" look
                // the same from the outside.
                let described = batch
                    .iter()
                    .any(|item| item.kind == EventKind::StreamLive && item.extra.live.is_some());
                if described {
                    tracing::info!("开播通知的评论没生成（模型没答或超时），这条照常发出");
                } else {
                    tracing::info!("开播通知拿不到直播详情（标题/封面/开播时间），评论跳过");
                }
            }
            if let Some(line) = line {
                rendered.text.push_str("\n\n");
                rendered.text.push_str(&line);
                if let Some(markdown) = rendered.markdown.as_mut() {
                    markdown.push_str("\n\n");
                    markdown.push_str(&line);
                }
            }
        }
        let outcome = match tokio::time::timeout(Duration::from_secs(SEND_CAP_SECS), async {
            rendered.cover =
                group_send::fetch_image(&self.http, live_cover_url(&batch), group_send::COVER_MAX)
                    .await
                    .map(super::super::qq::card::prepare_live_cover);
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
        let Some(sink) = self.sink() else {
            return SendOutcome::Undeliverable {
                reason: "通知设置不完整".to_string(),
                code: None,
                trace_id: None,
                bad_credentials: false,
            };
        };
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
        let mut pending: Vec<(group_send::GroupTarget, group_send::LiveNotice)> = Vec::new();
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
                    name: info.name,
                    platforms: info.platforms,
                    title: info.title,
                    thumbnail: info.thumbnail,
                    start_actual: info.start_actual,
                    is_premiere: info.is_premiere,
                },
            ));
        }
        if pending.is_empty() {
            return;
        }
        let Some(sender) = self.group_sender() else {
            return;
        };
        tokio::spawn(async move {
            let mut notices: Vec<(group_send::LiveNotice, Vec<group_send::GroupTarget>)> =
                Vec::new();
            for (target, notice) in pending {
                match notices
                    .iter_mut()
                    .find(|(queued, _)| queued.name == notice.name)
                {
                    Some((_, targets)) => targets.push(target),
                    None => notices.push((notice, vec![target])),
                }
            }
            for (index, (notice, targets)) in notices.into_iter().enumerate() {
                group_send::wait_group_gap(index).await;
                group_send::send_live(&sender, &targets, notice).await;
            }
        });
    }
}
