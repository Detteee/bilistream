//! Bounded domain checkpoint capture/restore without Worker serialization.
//! Periodic saves run off the event path; the initial baseline commits before
//! the first assistant admission. The existing sync queue carries saves.

use super::*;
use crate::notify::{bot_control as control, llm::memory};

impl Worker {
    pub(super) async fn refresh_control_snapshot(&mut self, now: u64) {
        if self
            .control_save
            .as_ref()
            .is_some_and(|task| task.is_finished())
        {
            if let Some(task) = self.control_save.take() {
                let saved = matches!(task.await, Ok(Ok(true)));
                self.control_sync_failed = !saved;
                self.control_baseline |= saved;
            }
        }
        let key = (
            self.store.revision(control::RECORD).ok().flatten(),
            self.store
                .revision(super::super::bot_profile::RECORD)
                .ok()
                .flatten(),
            self.store
                .revision(super::super::bot_profile::PENDING_META_RECORD)
                .ok()
                .flatten(),
        );
        if key != self.control_loaded {
            let store = Arc::clone(&self.store);
            match tokio::task::spawn_blocking(move || control::export(&store)).await {
                Ok(Ok(copy)) => {
                    self.control_snapshot = copy.map(Arc::new);
                    self.control_loaded = key;
                }
                _ => {
                    self.control_snapshot = None;
                    self.control_sync_failed = true;
                }
            }
        }
        self.update_control_status(now);
    }

    pub(super) fn take_controls(&mut self, previous_owner: Option<&str>, now: u64) {
        if self.control_initialized {
            return;
        }
        let Ok(Some(meta)) = super::super::bot_profile::load(&self.store) else {
            return;
        };
        let identity = control::Identity::of(&meta);
        let copy = self
            .control_snapshot
            .clone()
            .filter(|copy| copy.same_bot(&identity));
        let prior = previous_owner
            .filter(|owner| *owner != self.node_id)
            .or_else(|| copy.as_ref().map(|copy| copy.source.as_str()));
        // Notification history is not evidence of assistant duty. A genuine
        // prior control publication or another selected holder is.
        let operated = copy.is_some()
            || prior.is_some()
            || self
                .store
                .revision(control::RECORD)
                .ok()
                .flatten()
                .is_some()
            || (self
                .cluster_cfg
                .as_ref()
                .is_some_and(|cfg| cfg.cluster.enabled)
                && meta.stamp.writer != self.node_id
                && meta.stamp.writer != "local");
        if operated {
            self.control_unknown =
                control::recovery(copy.as_deref(), &identity, prior, now, 2 * IDLE_TICK_SECS);
        }
        if let Some(copy) = copy {
            self.control_baseline = true;
            self.control_sequence = self.control_sequence.max(copy.sequence);
            self.llm_direct.restore_control(&copy.direct, now);
            self.gate
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .restore_control(&copy.outbound, &self.roster, now);
            let mut memory = memory::lock(&self.llm_memory);
            memory.restore_asked(memory::Scope::Direct, &copy.direct_asked, now);
            let mut tasks = self.llm_tasks.lock().unwrap_or_else(|p| p.into_inner());
            let mut book = self.participation.lock().unwrap_or_else(|p| p.into_inner());
            for entry in &self.roster.groups {
                let Some(group) = copy.groups.get(&entry.local_id) else {
                    continue;
                };
                self.group_queries
                    .entry(entry.openid.clone())
                    .or_default()
                    .restore_control(&group.queries, now);
                tasks
                    .entry(entry.openid.clone())
                    .or_default()
                    .restore_control(&group.tasks, now);
                self.judge_calls
                    .entry(entry.openid.clone())
                    .or_default()
                    .restore_control(&group.judge, now);
                book.restore_control(&entry.openid, &group.social, now);
                memory.restore_asked(memory::Scope::Group(entry.local_id), &group.asked, now);
            }
        }
        self.control_initialized = true;
    }

    /// The first paid assistant request cannot precede its durable baseline.
    /// This one save proves prior duty after a crash; later replies use the
    /// normal coalesced checkpoint cadence, with no per-message fsync.
    pub(super) async fn ensure_control_baseline(&mut self, now: u64) {
        if self.control_baseline
            || !self.gateway_owner
            || !self.bot_resolution.assistant
            || !self.control_initialized
        {
            return;
        }
        self.publish_controls(now);
        if let Some(task) = self.control_save.take() {
            let saved = matches!(task.await, Ok(Ok(true)));
            self.control_baseline = saved;
            self.control_sync_failed = !saved;
        }
        self.update_control_status(now);
    }

    pub(super) fn control_allows(&self, path: control::Path, now: u64) -> bool {
        self.control_initialized && self.control_unknown.allows(path, now)
    }

    pub(super) fn update_control_status(&mut self, now: u64) {
        // A retired writer's failed save says nothing about its successor's
        // checkpoint. Only a fresh, still-valid copy from the selected holder
        // can retire that failure, including a late old save completion.
        if self.control_sync_failed
            && !self.gateway_owner
            && !self.control_initialized
            && self.control_snapshot.as_ref().is_some_and(|copy| {
                copy.source != self.node_id
                    && self.bot_resolution.selected.as_deref() == Some(copy.source.as_str())
                    && now.saturating_sub(copy.at) <= 2 * IDLE_TICK_SECS
            })
            && [
                (control::RECORD, self.control_loaded.0),
                (super::super::bot_profile::RECORD, self.control_loaded.1),
                (
                    super::super::bot_profile::PENDING_META_RECORD,
                    self.control_loaded.2,
                ),
            ]
            .into_iter()
            .all(|(name, loaded)| {
                self.store
                    .revision(name)
                    .is_ok_and(|current| current == loaded)
            })
        {
            self.control_sync_failed = false;
        }
        if self.control_initialized {
            self.bot_profile.control_current = Some(
                !self.control_sync_failed
                    && (self.control_baseline || !self.bot_profile.assistant_enabled)
                    && self.control_unknown.current(now),
            );
            self.bot_profile.control_waits = self.control_unknown.waits(now);
        } else {
            let copy = self.control_snapshot.as_ref();
            self.bot_profile.control_current = copy.map(|copy| {
                now.saturating_sub(copy.at) <= 2 * IDLE_TICK_SECS && copy.unknown.current(now)
            });
            self.bot_profile.control_waits =
                copy.map_or_else(Vec::new, |copy| copy.unknown.waits(now));
        }
        if self.control_sync_failed && self.bot_profile.reason.is_none() {
            self.bot_profile.reason = Some("control_checkpoint_failed".into());
        } else if !self.control_sync_failed
            && self.bot_profile.reason.as_deref() == Some("control_checkpoint_failed")
        {
            self.bot_profile.reason = None;
        }
    }

    pub(super) fn publish_controls(&mut self, now: u64) {
        if !self.gateway_owner
            || !self.control_initialized
            || !self.bot_profile.assistant_enabled
            || self
                .control_save
                .as_ref()
                .is_some_and(|task| !task.is_finished())
            || now.saturating_sub(self.control_saved_at) < IDLE_TICK_SECS
        {
            return;
        }
        let Ok(Some(meta)) = super::super::bot_profile::load(&self.store) else {
            return;
        };
        let Some(permit) = self.owner_permit.clone() else {
            return;
        };
        if !permit.writer_current() {
            return;
        }
        self.control_sequence = self.control_sequence.saturating_add(1).max(1);
        let mut snapshot = control::Snapshot::new(
            &self.node_id,
            now,
            self.control_sequence,
            control::Identity::of(&meta),
        );
        snapshot.unknown = self.control_unknown.clone();
        snapshot.images = control::image_checkpoint(
            &self.node_id,
            self.control_snapshot.as_deref(),
            meta.schema,
            now,
        );
        snapshot.direct = self.llm_direct.control(now);
        snapshot.outbound = self
            .gate
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .control(&self.roster, now);
        {
            let memory = memory::lock(&self.llm_memory);
            snapshot.direct_asked = memory.control_asked(memory::Scope::Direct, now);
            let tasks = self.llm_tasks.lock().unwrap_or_else(|p| p.into_inner());
            let book = self.participation.lock().unwrap_or_else(|p| p.into_inner());
            for entry in &self.roster.groups {
                snapshot.groups.insert(
                    entry.local_id,
                    control::Group {
                        queries: self
                            .group_queries
                            .get(&entry.openid)
                            .map_or_else(Vec::new, |budget| budget.control(now)),
                        tasks: tasks
                            .get(&entry.openid)
                            .map_or_else(Vec::new, |budget| budget.control(now)),
                        judge: self
                            .judge_calls
                            .get(&entry.openid)
                            .map_or_else(Vec::new, |budget| budget.control(now)),
                        social: book.control(&entry.openid, now),
                        asked: memory.control_asked(memory::Scope::Group(entry.local_id), now),
                    },
                );
            }
        }
        self.control_saved_at = now;
        let store = Arc::clone(&self.store);
        let node = self.node_id.clone();
        self.control_save = Some(tokio::spawn(async move {
            let saved = Arc::clone(&store);
            let result = tokio::task::spawn_blocking(move || {
                if !permit.writer_current() {
                    return Ok(false);
                }
                control::save(&saved, &snapshot)
            })
            .await;
            let result = result.map_err(|_| std::io::Error::other("限制状态保存任务退出"))?;
            if matches!(result, Ok(true)) {
                super::super::openid_sync::spawn_push(store, node);
            }
            result
        }));
    }
}
