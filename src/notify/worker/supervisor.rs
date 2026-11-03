//! The supervisor: one `step` per wakeup, and the gateway session it owns.
//!
//! Everything here is about *when*: nothing renders or sends a message.

use super::*;

impl Worker {
    pub(super) async fn run(
        &mut self,
        commands: &mut mpsc::Receiver<Command>,
        events: &mut mpsc::Receiver<Arc<crate::events::Event>>,
        wake: &'static Notify,
    ) {
        self.running = true;
        self.watch_index.start();
        loop {
            let now = now_secs();
            if now.saturating_sub(self.loaded_at) >= CONFIG_RELOAD_SECS
                || self.cluster_cfg.is_none()
            {
                self.reload_cluster_config().await;
                self.reload_settings();
            }
            self.step(now).await;
            let deadline = self.next_deadline(now);
            let sleep =
                tokio::time::sleep(Duration::from_secs(deadline.saturating_sub(now).max(1)));
            tokio::select! {
                _ = wake.notified() => {}
                _ = sleep => {}
                command = commands.recv() => match command {
                    Some(command) => self.handle_command(command).await,
                    None => return,
                },
                Some(event) = self.gateway_rx.recv() => {
                    self.handle_gateway_event(event).await;
                }
                Some(drain) = self.inflight_drain_rx.recv() => {
                    self.apply_inflight_drain(drain);
                }
                Some(event) = events.recv() => {
                    if let Some(signal) = super::super::bus::map(&event) {
                        self.on_live_signal(signal, event.at);
                        self.deliver_live(now_secs()).await;
                    }
                }
            }
        }
    }

    pub(super) async fn reload_cluster_config(&mut self) {
        if let Ok(cfg) = crate::config::load_config().await {
            if !cfg.cluster.node_id.is_empty() {
                self.node_id = cfg.cluster.node_id.clone();
                self.ledger.local = self.node_id.clone();
            }
            self.cluster_cfg = Some(cfg);
        }
        self.loaded_at = now_secs();
    }

    /// Load `notify-config` / `notify-secrets` / `notify-openid` when their
    /// revisions moved.
    pub fn reload_settings(&mut self) {
        // Addendum F rule 8: seed generation 1 from local credentials.
        if let Err(error) = super::super::credentials::seed_if_needed(
            &self.store,
            &self.node_id,
            now_secs(),
            self.gateway.is_some(),
        ) {
            tracing::warn!("QQ 通知凭据同步初始化失败 ({:?})", error.kind());
        }
        for list in [
            super::super::watch_sync::List::Private,
            super::super::watch_sync::List::Group,
        ] {
            if let Err(error) = super::super::watch_sync::seed_if_needed(
                list,
                &self.store,
                &self.node_id,
                now_secs(),
            ) {
                tracing::warn!("QQ 通知关注列表同步初始化失败 ({:?})", error.kind());
            }
        }
        match store::load_settings(&self.store) {
            Ok(snapshot) => self.apply_settings_snapshot(snapshot),
            Err(error) => tracing::warn!("QQ 通知设置读取失败 ({:?})", error.kind()),
        }
    }

    /// Apply one fully parsed committed set. No field may be re-read from
    /// the live store while an AppID/binding save can be committing.
    pub(super) fn apply_settings_snapshot(&mut self, snapshot: store::SettingsSnapshot) {
        let meta = snapshot.credentials;
        if meta != self.cred_meta {
            // Re-check the openid against the AppID it was bound under.
            self.openid.record_revision = None;
            self.cred_meta = meta;
        }
        let (cfg, revision) = snapshot.config;
        let (secret, secret_revision) = snapshot.secret;
        self.roster = snapshot.groups;
        // Same record revision as the secret, so a save cannot pair a new
        // AppSecret with a stale relay list.
        self.llm_providers = snapshot.llm_providers;
        self.llm_search_keys = snapshot.llm_search_keys;
        self.llm_decide_key = snapshot.llm_decide_key;
        let mut openid = snapshot.openid;
        // Any save of the settings or the secret clears `bad_credentials`
        // (contract: "clears on the next successful READY or on a save").
        let mut saved = false;
        let mut credentials_changed = false;
        if revision != self.cfg_rev {
            saved = true;
            credentials_changed |= cfg.qq != self.cfg.qq;
            self.policy = PolicyConfig::from_config(&cfg);
            self.http = build_http(&cfg);
            self.cfg = cfg;
            self.cfg_rev = revision;
        }
        if secret_revision != self.secret_rev {
            saved = true;
            credentials_changed = true;
            self.secret = secret;
            self.secret_rev = secret_revision;
        }
        let rebind = self
            .cred_meta
            .openid_rebind(openid.is_set(), &self.cfg.qq.app_id);
        if rebind {
            openid.openid = None;
            openid.bound_at = None;
            openid.via = None;
        }
        if rebind != self.openid_rebind {
            if rebind {
                // Fixed text: names the records, never the openid or AppID.
                tracing::warn!(
                    "notify-openid 的绑定未关联当前 AppID（notify-credentials 无匹配的 openid_appid），开播通知暂停，请重新绑定"
                );
            }
            self.openid.record_revision = None;
            self.openid_rebind = rebind;
        }
        if openid.record_revision != self.openid.record_revision {
            if openid.openid != self.openid.openid {
                self.next_send_at = 0;
            }
            if !openid.is_set()
                && matches!(
                    self.binder.state(),
                    super::super::bind::BindState::Bound { .. }
                )
            {
                // Unbound after a bind: the bind view goes back to idle.
                self.binder.cancel();
            }
            self.openid = openid;
        }
        if saved {
            // Stop refusing calls and retry a gateway that stopped for good.
            self.bad_credentials = false;
            self.gateway_fatal = None;
            self.next_send_at = 0;
        }
        if credentials_changed {
            // New credentials or endpoints: forget the old token and session.
            self.tokens = Arc::new(TokenCache::default());
            self.gateway = None;
            // A cancelled task may already have queued C2C/READY/Closed
            // events. A fresh channel also rejects later sends from that
            // old task; draining alone would leave that race open.
            (self.gateway_tx, self.gateway_rx) = mpsc::channel(GATEWAY_EVENTS);
            (self.inflight_drain_tx, self.inflight_drain_rx) = mpsc::channel(GATEWAY_EVENTS);
            self.gateway_state = ("off", now_secs(), None);
            self.binder.cancel();
            self.passive = None;
        }
        // Sticky mode facts belong to one bot and one admin. Reset them only
        // when those really changed, including while this process was down;
        // never just because the process started.
        let fingerprint = self.fingerprint();
        if fingerprint != self.settings_fp {
            if !self.settings_fp.is_empty() {
                self.ledger.modes.reset_at = now_secs();
                self.dirty = true;
            }
            self.settings_fp = fingerprint;
        }
        self.participation
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain_images(|group| {
                !credentials_changed
                    && self.cfg.enabled
                    && self.cfg.llm.enabled
                    && self.roster.assistant_target(group).is_some()
            });
        self.fetch_group_names(now_secs());
    }

    /// Ask the whitelisted info endpoint for a missing display name. One
    /// request per group per `GROUP_NAME_RETRY_SECS`, off the tick.
    pub(super) fn fetch_group_names(&mut self, now: u64) {
        let missing: Vec<(u32, String)> = self
            .roster
            .groups
            .iter()
            .filter(|entry| entry.name.is_none() && !entry.openid.is_empty())
            .filter(|entry| {
                now.saturating_sub(
                    self.name_attempts
                        .get(&entry.local_id)
                        .copied()
                        .unwrap_or(0),
                ) >= GROUP_NAME_RETRY_SECS
            })
            .map(|entry| (entry.local_id, entry.openid.clone()))
            .collect();
        if missing.is_empty() {
            return;
        }
        let Some(sender) = self.group_sender() else {
            return;
        };
        let store = Arc::clone(&self.store);
        let node = self.node_id.clone();
        for (local_id, openid) in missing {
            self.name_attempts.insert(local_id, now);
            let sender = sender.clone();
            let store = Arc::clone(&store);
            let node = node.clone();
            tokio::spawn(async move {
                let Some(token) = group_send::token(&sender).await else {
                    return;
                };
                let info = super::super::qq::api::group_info(
                    &sender.http,
                    &sender.api_base,
                    &token,
                    &openid,
                )
                .await;
                let Some(name) = info.name else {
                    tracing::debug!(
                        "QQ 群名未取到 (http {}, code {:?})",
                        info.result.http_status,
                        info.result.code
                    );
                    return;
                };
                match super::super::groups::set_auto_name(
                    &store,
                    local_id,
                    &name,
                    &node,
                    now_secs(),
                ) {
                    Ok(true) => {
                        let _ = super::super::send_command(Command::Reload);
                    }
                    Ok(false) => {}
                    Err(error) => tracing::debug!("QQ 群名保存失败 ({:?})", error.kind()),
                }
            });
        }
    }

    pub(super) fn fingerprint(&self) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(self.cfg.qq.app_id.trim().as_bytes());
        hasher.update([0]);
        hasher.update(
            self.openid
                .openid
                .as_ref()
                .map(|id| id.expose())
                .unwrap_or_default()
                .as_bytes(),
        );
        hasher.update([0]);
        hasher.update(self.secret_rev.unwrap_or(0).to_le_bytes());
        hasher
            .finalize()
            .iter()
            .take(8)
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    pub(super) fn credentials_ready(&self) -> bool {
        !self.cfg.qq.app_id.trim().is_empty() && self.secret.is_some() && !self.bad_credentials
    }

    pub(super) fn capable(&self) -> bool {
        self.cfg.enabled
            && self.credentials_ready()
            && self.openid.is_set()
            && !self.credentials_behind()
    }

    /// Addendum F rule 9: a node that has not received the cluster's set
    /// generation yet is never the sender.
    pub(super) fn credentials_behind(&self) -> bool {
        self.cluster_generation > self.cred_meta.generation
    }

    pub(super) fn openid_value(&self) -> Option<&str> {
        self.openid.openid.as_ref().map(|id| id.expose())
    }

    /// Reason text for the status, the ledger, a log line or a response:
    /// the exact openid becomes `<set>`, then `mask_ids`.
    pub(super) fn mask(&self, text: &str) -> String {
        mask_reason(text, self.openid_value())
    }

    pub(super) fn sink(&self) -> Option<QqSink> {
        let secret = self.secret.clone()?;
        Some(QqSink {
            http: self.http.clone(),
            tokens: Arc::clone(&self.tokens),
            target: QqTarget {
                app_id: self.cfg.qq.app_id.trim().to_string(),
                secret,
                openid: self.openid_value().unwrap_or_default().to_string(),
                api_base: self.cfg.qq.api_base().to_string(),
                token_url: self.cfg.qq.token_url().to_string(),
            },
        })
    }

    pub(super) fn next_deadline(&self, now: u64) -> u64 {
        let mut deadline = now + IDLE_TICK_SECS;
        // A node that cannot send ignores its queue for the timer (no 1 Hz
        // spin on standbys); a retry waits for next_send_at.
        let with_queue = self.authority != Authority::None && now >= self.next_send_at;
        if let Some(at) = self.tracker.next_deadline(&self.policy, with_queue) {
            deadline = deadline.min(at.max(self.next_send_at));
        }
        if self.next_send_at > now && self.tracker.queued() > 0 {
            deadline = deadline.min(self.next_send_at);
        }
        if self.binder.waiting(now) {
            deadline = deadline.min(now + 1);
        }
        if self.live_term.is_some() {
            if let Some(at) = self.ledger.live.next_retry_at() {
                deadline = deadline.min(at.max(now + 1));
            }
        }
        deadline
    }

    pub fn digest(&self, now: u64) -> ClusterDigest {
        match &self.cluster_cfg {
            Some(cfg) => authority::read_digest(cfg, now),
            None => ClusterDigest {
                now,
                local: self.node_id.clone(),
                ..Default::default()
            },
        }
    }

    pub(super) async fn step(&mut self, now: u64) {
        let mut digest = self.digest(now);
        let membership_blocked =
            digest.enabled && crate::cluster::membership::membership_block_reason().is_some();
        if self.was_membership_blocked && !membership_blocked {
            // A membership change was installed: reload the member set now,
            // not up to 30 s later.
            self.reload_cluster_config().await;
            digest = self.digest(now);
        }
        self.was_membership_blocked = membership_blocked;
        let cluster = digest.enabled && !membership_blocked;
        self.step_with(now, digest, membership_blocked).await;
        if cluster {
            self.maybe_pull(now);
        }
    }

    /// 1b: pull the openid once after joining (or starting) at a membership
    /// revision, once on becoming the writer, and every 10 minutes.
    pub(super) fn maybe_pull(&mut self, now: u64) {
        let Ok((revision, _)) = super::super::openid_sync::current_members(&self.store) else {
            return;
        };
        let store = Arc::clone(&self.store);
        let node = self.node_id.clone();
        self.maybe_pull_at(now, revision, move || {
            super::super::openid_sync::spawn_pull(store, node)
        });
    }

    /// The pull decision with the start injected (F1 worker-level test).
    /// Addendum F rule 9: a node that just became a full member (new
    /// revision) pulls the whole set right away.
    pub(crate) fn maybe_pull_at(&mut self, now: u64, revision: u64, start: impl FnOnce()) {
        let writer_local = self.writer.as_ref().is_some_and(|writer| writer.is_local);
        if let Some(mark) = next_pull(self.pull_key, revision, writer_local, now) {
            self.pull_key = Some(mark);
            start();
        } else if let Some(mark) = self.pull_key.as_mut() {
            // Losing the writer role updates the mark without a pull.
            mark.writer_local = writer_local;
        }
    }

    pub(super) async fn step_with(
        &mut self,
        now: u64,
        digest: ClusterDigest,
        membership_blocked: bool,
    ) {
        self.apply_digest(&digest, membership_blocked, now);
        let mut seen = digest.live.clone();
        if let Some(status) = crate::webui::state::get_status_cache() {
            seen.extend(live::observations(&status));
        }
        self.channel_live(now, &seen);
        self.manage_gateway(now);
        self.deliver(now, &digest).await;
        // A notice that went out before its line was ready: send the line now
        // that the render has had a tick or two to finish.
        self.flush_comments(now).await;
        self.deliver_live(now).await;
        self.maybe_consolidate(now);
        self.publish(now, &digest);
        if self.dirty && now.saturating_sub(self.saved_at) >= STATE_SAVE_SECS {
            self.save_state(now);
        }
    }

    /// Everything that does not touch the network. Separate for tests.
    pub fn apply_digest(&mut self, digest: &ClusterDigest, membership_blocked: bool, now: u64) {
        let before = self.ledger.clone();
        self.cluster_generation = authority::latest_generation(digest, self.cred_meta.generation);
        for peer in &digest.peer_ledgers {
            // A peer with a fast clock must not poison the shared state.
            let mut peer = peer.clone();
            peer.clamp_future(now);
            self.ledger.join(&peer);
        }
        for node in &digest.nodes {
            if node.healthy {
                self.ever_healthy.insert(node.id.clone());
            }
        }
        self.node_names = digest
            .nodes
            .iter()
            .filter(|node| !node.name.trim().is_empty())
            .map(|node| (node.id.clone(), node.name.clone()))
            .collect();
        self.capable_nodes = if digest.enabled {
            let capable = digest
                .nodes
                .iter()
                .filter(|node| {
                    if node.id == digest.local {
                        self.capable()
                    } else {
                        node.fresh
                            && node.notify_capable
                            && authority::credentials_current(node, self.cluster_generation)
                    }
                })
                .count();
            (capable, digest.nodes.len())
        } else {
            (usize::from(self.capable()), 1)
        };
        // The QQ gateway follows the sender authority (= the openid writer):
        // the owner, or the delegate while one sends for an owner without
        // the openid. One session per bot, on the node that can bind.
        let notify_node = digest.notify_node.as_str();
        self.writer = authority::openid_writer_pinned(
            digest,
            membership_blocked,
            self.capable(),
            self.cred_meta.generation,
            notify_node,
        )
        .map(|(node_id, is_local)| NodeRef { node_id, is_local });
        if !self.writer.as_ref().is_some_and(|writer| writer.is_local) && self.binder.waiting(now) {
            // Hysteresis may retain the old gateway, never its right to bind.
            self.binder.cancel();
        }
        self.sender_block_reason = authority::sender_block_reason_pinned(
            digest,
            membership_blocked,
            self.writer.is_some(),
            notify_node,
        );
        let primary =
            self.writer.as_ref().is_some_and(|writer| writer.is_local) && self.credentials_ready();
        if primary {
            self.lost_primary_at = None;
        } else if self.gateway_owner && self.lost_primary_at.is_none() {
            self.lost_primary_at = Some(now);
        }
        self.gateway_owner = primary;
        self.update_live_term();
        self.owner_hint = if digest.enabled {
            digest.owner.clone()
        } else {
            Some(self.node_id.clone())
        };
        self.gateway_blocker = authority::may_identify(digest).err();
        self.gateway_holder = self.gateway_owner_ref();
        self.authority = authority::decide_pinned(
            &DecideInput {
                digest,
                membership_blocked,
                capable: self.capable(),
                local_generation: self.cred_meta.generation,
                strict_single_sender: self.cfg.strict_single_sender,
                no_quorum_grace_secs: self.cfg.no_quorum_grace_secs,
                last_authority_seen: self.last_authority_seen,
            },
            notify_node,
        );
        if matches!(self.authority, Authority::Primary | Authority::Delegate)
            || authority::peer_has_authority(digest, self.cred_meta.generation)
        {
            self.last_authority_seen = now;
        }
        self.binder.tick(now);

        // Capture the shared digest's owner transition before recording or
        // the QQ-enabled early return. The recorder needs the same fact when
        // a disabled notifier observes a failure during the handoff hold.
        if digest.enabled && digest.owner.is_some() && digest.owner != self.previous_owner {
            if let Some((old, new, reason)) =
                observer::failover(self.previous_owner.as_deref(), digest)
            {
                self.recorder_failover = Some((old.clone(), new.clone(), now));
                if self.cfg.enabled {
                    self.pending_failover = Some((old, new, reason, now));
                }
            }
            self.previous_owner = digest.owner.clone();
        } else if !digest.enabled {
            self.previous_owner = digest.owner.clone();
        }
        self.record_digest(digest, membership_blocked, now);

        if !self.cfg.enabled {
            self.tracker = Tracker::default();
            return;
        }
        let mode = if membership_blocked
            || digest.handoff_pending
            || now.saturating_sub(self.started_at) < STARTUP_GRACE_SECS
        {
            Mode::Freeze
        } else if digest.enabled && digest.peer_count > 0 && !digest.quorum {
            Mode::Minority
        } else {
            Mode::Normal
        };
        let conditions = observer::conditions(digest, &self.ever_healthy);
        self.tracker.reconcile(now, &conditions, mode, &self.policy);
        if digest.enabled && !digest.members.is_empty() && !membership_blocked {
            // Removed through membership: not recovered, just gone.
            let members: HashSet<&str> = digest.members.iter().map(String::as_str).collect();
            self.tracker.forget_nodes(|node| !members.contains(node));
        }
        // Announce a captured owner failure once the handoff hold ends.
        if mode == Mode::Normal {
            if let Some((old, new, reason, seen_at)) = self.pending_failover.take() {
                if now.saturating_sub(seen_at) <= FAILOVER_LATCH_SECS {
                    self.tracker.on_event(
                        AlertEvent::new(EventKind::Failover, Phase::Fire, &new, seen_at)
                            .with_variant(&old)
                            .with_detail(&reason)
                            .with_extra(ItemExtra {
                                old_owner: Some(old.clone()),
                                live: None,
                            }),
                        &self.policy,
                    );
                }
            }
        }
        self.tracker.tick(now, &self.policy, &self.ledger);
        if self.ledger != before {
            self.dirty = true;
        }
    }

    pub(super) fn record_digest(&mut self, digest: &ClusterDigest, blocked: bool, now: u64) {
        if !digest.enabled || digest.quorum {
            self.last_quorum_seen = now;
        }
        let recorder = authority::recorder(
            digest,
            blocked,
            now,
            self.last_quorum_seen,
            self.cfg.no_quorum_grace_secs,
        );
        if recorder != self.recorder || self.recorder_edges.has_removed_members(digest) {
            if let Some(at) = self.recorder_observed_at.take() {
                // Losing authority does not prove the old state continued
                // until this tick: coverage ends at the last observation.
                crate::events::emit_at(at, crate::events::EventKind::RecorderStopped);
            }
            self.recorder_edges = observer::Edges::default();
            self.recorder = recorder;
            if recorder != Authority::None {
                if let Some((old, new, seen_at)) = self.recorder_failover.take() {
                    if digest.owner.as_ref() == Some(&new)
                        && now.saturating_sub(seen_at) <= FAILOVER_LATCH_SECS
                    {
                        self.recorder_edges.seed_previous_owner(&old);
                    }
                }
            }
        }
        if recorder != Authority::None {
            for fact in self.recorder_edges.observe(
                digest,
                &self.ever_healthy,
                recorder == Authority::Fallback,
            ) {
                crate::events::emit_at(now, fact);
            }
            crate::events::emit_at(now, crate::events::EventKind::RecorderHeartbeat);
            self.recorder_observed_at = Some(now);
        }
        if self.running {
            let role = match recorder {
                Authority::Primary => 1,
                Authority::Fallback => 2,
                _ => 0,
            };
            let lease = if role == 0 {
                0
            } else {
                (now.saturating_add(2 * IDLE_TICK_SECS) << 2) | role
            };
            super::super::RECORDER_LEASE.store(lease, std::sync::atomic::Ordering::Release);
        }
    }

    pub(super) fn manage_gateway(&mut self, now: u64) {
        self.manage_gateway_session(now);
        // Publish at once whether this node holds a session: the next
        // heartbeat carries it, so the new holder may identify.
        self.gateway_holder = self.gateway_owner_ref();
        super::super::shared().gateway_held = self.gateway.is_some();
    }

    pub(super) fn manage_gateway_session(&mut self, now: u64) {
        let in_hysteresis = self.gateway.is_some()
            && self.credentials_ready()
            && self
                .lost_primary_at
                .is_some_and(|at| now.saturating_sub(at) < GATEWAY_HYSTERESIS_SECS);
        // `credentials_ready` includes `!bad_credentials`: rejected
        // credentials never respawn the gateway until they are saved again.
        let wanted = (self.gateway_owner || in_hysteresis)
            && self.credentials_ready()
            && ((self.cfg.enabled && self.cfg.qq.keep_online) || self.binder.waiting(now));
        if let Some(reason) = &self.gateway_fatal {
            // Stopped for good: show why until the settings change.
            self.gateway = None;
            if self.gateway_state.0 != "failed" {
                self.gateway_state = ("failed", now, Some(reason.clone()));
            }
            return;
        }
        if !wanted {
            if self.gateway.take().is_some() || self.gateway_state.0 != "off" {
                self.gateway_state = ("off", now, None);
            }
            return;
        }
        if self
            .gateway
            .as_ref()
            .is_some_and(|task| !task.0.is_finished())
        {
            return;
        }
        if let Some(peer) = &self.gateway_blocker {
            // Contract line 70: wait until the old holder has closed (its
            // heartbeat says so) or is stale/fenced. Never two sessions.
            let reason = format!("等待节点 {peer} 关闭 QQ 网关");
            if self.gateway_state.0 != "off" || self.gateway_state.2.as_deref() != Some(&reason) {
                self.gateway = None;
                self.gateway_state = ("off", now, Some(reason));
            }
            return;
        }
        let Some(secret) = self.secret.clone() else {
            return;
        };
        let params = GatewayParams {
            http: self.http.clone(),
            tokens: Arc::clone(&self.tokens),
            api_base: self.cfg.qq.api_base().to_string(),
            token_url: self.cfg.qq.token_url().to_string(),
            app_id: self.cfg.qq.app_id.trim().to_string(),
            secret,
            handshake_timeout: GatewayParams::HANDSHAKE_TIMEOUT,
            initial_backoff: GatewayParams::INITIAL_BACKOFF,
            throttle_backoff: gateway::TOKEN_THROTTLE_BACKOFF,
        };
        self.gateway_state = ("connecting", now, None);
        self.gateway = Some(GatewayTask(tokio::spawn(gateway::run(
            params,
            self.gateway_tx.clone(),
        ))));
    }
}
