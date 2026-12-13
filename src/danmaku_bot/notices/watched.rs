//! Group-watch input cache, episode detector and coalesced room checkpoint.
use super::{state, EVENT_TTL, INPUT_NAMES};
use crate::config::Config;
use crate::danmaku_bot::{account, sync, text, transport};
use crate::notify::{
    config::{validate_watch_fields, WatchCatalog, WatchConfig, WATCH_MAX_CHANNELS},
    event::LiveInfo,
    ledger::NotifyLedger,
    live::{self, LiveObservation, LiveWatch, ResolvedWatchChannel},
    watch_index::WatchIndex,
};
use crate::storage::Store;
use std::{
    collections::{HashMap, VecDeque},
    io,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::task::JoinSet;

const CHECKPOINT_SECS: u64 = 15;
const TITLE_BYTES: usize = 16 * 1024;

#[derive(Default)]
struct Inputs {
    revisions: Option<[Option<u64>; 3]>,
    enabled: bool,
    channels: Vec<ResolvedWatchChannel>,
}

impl Inputs {
    fn refresh(&mut self, store: &Store) -> io::Result<()> {
        let Some(mut snapshot) =
            store.read_many_if_changed(&INPUT_NAMES, self.revisions.as_ref())?
        else {
            return Ok(());
        };
        // Only the shared group list matters; QQ credentials, recipients,
        // quotas and model settings are deliberately not decoded here.
        let watch: WatchConfig = snapshot
            .documents
            .get(INPUT_NAMES[0])
            .and_then(|doc| doc.value.get("group_watch"))
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| invalid_input())?
            .unwrap_or_default();
        validate_watch_fields(&watch).map_err(|_| invalid_input())?;
        if watch
            .channels
            .iter()
            .any(|channel| channel.kind() != "configured")
        {
            return Err(invalid_input());
        }
        let catalog =
            WatchCatalog::from_value(snapshot.documents.remove("channels.json").map(|d| d.value))?;
        self.channels = live::resolve_watch(&watch, &catalog);
        self.enabled = watch.enabled;
        self.revisions = Some(snapshot.revisions);
        Ok(())
    }
}

fn invalid_input() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "直播间开播通知关注列表无效")
}

struct Context {
    cfg: Arc<Config>,
    store: Arc<Store>,
    account: account::AccountSnapshot,
    inputs: [Option<u64>; 3],
    guard: transport::Guard,
    alive: Arc<AtomicBool>,
}

impl Context {
    fn capture(cfg: Arc<Config>, store: Arc<Store>, inputs: [Option<u64>; 3]) -> Option<Self> {
        if !crate::cluster::local_monitoring_allowed(&cfg) || !sync::ready(&cfg) {
            return None;
        }
        let account = account::snapshot_from(&store, &cfg).ok().flatten()?;
        // A never-configured installation retains its previous behavior;
        // a stamped main-account fallback remains eligible.
        if account.generation == 0 {
            return None;
        }
        let alive = Arc::new(AtomicBool::new(true));
        let (held_cfg, held_store, held_account, held_alive) = (
            Arc::clone(&cfg),
            Arc::clone(&store),
            account.clone(),
            Arc::clone(&alive),
        );
        let guard: transport::Guard = Arc::new(move || {
            let current = held_alive.load(Ordering::Acquire)
                && (held_cfg.snapshot.is_none() || crate::config::config_is_current(&held_cfg))
                && crate::cluster::local_monitoring_allowed(&held_cfg)
                && sync::ready(&held_cfg)
                && held_account.is_current_in(&held_store, &held_cfg)
                && held_store
                    .read_many_if_changed(&INPUT_NAMES, Some(&inputs))
                    .is_ok_and(|value| value.is_none());
            if !current {
                held_alive.store(false, Ordering::Release);
            }
            current
        });
        guard().then_some(Self {
            cfg,
            store,
            account,
            inputs,
            guard,
            alive,
        })
    }
}

struct Pending {
    at: u64,
    info: LiveInfo,
}

/// All memory here is bounded by the configured group roster and the shared
/// ledger's 200-mark ceiling. This ledger never charges a QQ quota.
#[derive(Default)]
struct Episodes {
    room_id: u64,
    detector: LiveWatch,
    ledger: NotifyLedger,
    pending: VecDeque<Pending>,
    inflight: Vec<String>,
    dirty: bool,
}

impl Episodes {
    fn observe(
        &mut self,
        channels: &[ResolvedWatchChannel],
        seen: &[LiveObservation],
        silent: &HashMap<String, u64>,
        now: u64,
    ) {
        self.pending
            .retain(|pending| now.saturating_sub(pending.at) <= EVENT_TTL);
        let before = self.ledger.incidents.clone();
        let queued = &self.pending;
        let inflight = &self.inflight;
        let events = self.detector.channel_live(
            now,
            true,
            channels,
            seen,
            silent,
            &mut self.ledger,
            true,
            |key| {
                inflight.iter().any(|held| held == key)
                    || queued
                        .iter()
                        .any(|pending| pending.info.episode_keys.iter().any(|held| held == key))
            },
        );
        self.dirty |= before != self.ledger.incidents;
        for event in events {
            if self.pending.len() >= WATCH_MAX_CHANNELS {
                break;
            }
            let Some(mut info) = event.extra.live else {
                continue;
            };
            // Mechanical notices never need cover bytes or a full long title.
            info.thumbnail = None;
            if let Some(title) = &mut info.title {
                let mut end = title.len().min(TITLE_BYTES);
                while !title.is_char_boundary(end) {
                    end -= 1;
                }
                title.truncate(end);
            }
            self.pending.push_back(Pending { at: now, info });
        }
    }

    fn merge(&mut self, record: Option<state::Record>, now: u64) {
        let record = record.filter(|record| record.room_id == self.room_id);
        if let Some(record) = record {
            let mut remote = NotifyLedger {
                incidents: record.marks,
                ..Default::default()
            };
            remote.clamp_future(now);
            self.ledger.join(&remote);
            self.dirty = self.ledger.incidents != remote.incidents;
        } else {
            self.dirty |= !self.ledger.incidents.is_empty();
        }
    }

    fn complete(&mut self, done: Completion) {
        self.inflight.clear();
        if done.attempted && done.room_id == self.room_id {
            for key in done.keys {
                self.ledger.record_notified(&key, done.at);
            }
            self.dirty = true;
        }
    }
}

pub(super) struct Dispatch {
    cfg: Arc<Config>,
    account: account::AccountSnapshot,
    guard: transport::Guard,
    pending: Pending,
}

pub(super) struct Completion {
    room_id: u64,
    at: u64,
    keys: Vec<String>,
    attempted: bool,
}

impl Dispatch {
    pub(super) async fn send(self) -> Completion {
        let (report, attempted) = transport::send_watch_notice(
            &self.cfg,
            self.account.clone(),
            &self.pending.info,
            self.guard,
        )
        .await;
        if attempted {
            let node = crate::logging::node_tag(&self.cfg.cluster.node_id);
            let name = crate::logging::safe_text(&self.pending.info.name, 40);
            let outcome = if report.observed > 0 {
                "已观察到房间回显"
            } else if !report.accepted.is_empty() {
                "接口已接受，回显待确认"
            } else {
                report
                    .diagnostic
                    .map_or("发送结果未确认", |error| error.cause.label())
            };
            tracing::info!(target: "bilistream::notify", "{node} B站开播弹幕 {name}，{outcome}");
        }
        Completion {
            room_id: self.account.room_id,
            at: self.pending.at,
            keys: self.pending.info.episode_keys,
            attempted,
        }
    }
}

struct Checkpoint {
    room_id: u64,
    marks: Vec<crate::notify::ledger::IncidentMark>,
    result: io::Result<u64>,
}

#[derive(Default)]
pub(super) struct Watched {
    inputs: Inputs,
    context: Option<Context>,
    episodes: Episodes,
    record_revision: Option<u64>,
    loaded: bool,
    last_save: u64,
    retry_after: Option<std::time::Instant>,
    saves: JoinSet<Checkpoint>,
}

impl Drop for Watched {
    fn drop(&mut self) {
        self.retire();
    }
}

impl Watched {
    pub(super) fn retire(&mut self) {
        if let Some(context) = self.context.take() {
            context.alive.store(false, Ordering::Release);
        }
        self.episodes.pending.clear();
        self.episodes.detector = LiveWatch::default();
    }

    pub(super) fn refresh(
        &mut self,
        cfg: Arc<Config>,
        store: Arc<Store>,
        watch: &mut WatchIndex,
        now: u64,
    ) -> io::Result<()> {
        self.collect_saves();
        self.inputs.refresh(&store)?;
        let room_id = u64::try_from(cfg.bililive.room).unwrap_or_default();
        if self
            .context
            .as_ref()
            .is_some_and(|context| !(context.guard)() || context.account.room_id != room_id)
            || !self.inputs.enabled
        {
            self.retire();
        }
        if self.episodes.room_id != room_id {
            self.retire();
            self.episodes = Episodes {
                room_id,
                ..Default::default()
            };
            self.loaded = false;
        }
        let revision = store.revision(state::RECORD)?;
        if !self.loaded || revision != self.record_revision {
            let doc = store.read(state::RECORD)?;
            let revision = doc.as_ref().map(|doc| doc.revision);
            let record = state::parse(doc)?;
            self.record_revision = revision;
            self.episodes.merge(record, now);
            self.loaded = true;
        }
        if self.context.is_none() && self.inputs.enabled {
            if let Some(inputs) = self.inputs.revisions {
                self.context = Context::capture(cfg, store, inputs);
            }
        }
        watch.follow(self.context.is_some(), &self.inputs.channels);
        if self.context.is_some() {
            let seen = watch.observations(now);
            let silent = watch.silent(now, &seen);
            self.episodes
                .observe(&self.inputs.channels, &seen, &silent, now);
        }
        Ok(())
    }

    pub(super) fn dispatch(&mut self, now: u64) -> Option<Dispatch> {
        if self
            .retry_after
            .is_some_and(|after| after > std::time::Instant::now())
        {
            return None;
        }
        let context = self.context.as_ref()?;
        if !(context.guard)() {
            return None;
        }
        while let Some(pending) = self.episodes.pending.pop_front() {
            if now.saturating_sub(pending.at) > EVENT_TTL
                || pending
                    .info
                    .episode_keys
                    .iter()
                    .any(|key| live::session_open(&self.episodes.ledger, key))
                || text::watch_notice(&pending.info, transport::length(&context.account).units)
                    .is_none()
            {
                continue;
            }
            let held = Arc::clone(&context.guard);
            let at = pending.at;
            let guard: transport::Guard =
                Arc::new(move || held() && crate::storage::now().saturating_sub(at) <= EVENT_TTL);
            self.episodes.inflight = pending.info.episode_keys.clone();
            return Some(Dispatch {
                cfg: Arc::clone(&context.cfg),
                account: context.account.clone(),
                guard,
                pending,
            });
        }
        None
    }

    pub(super) fn complete(&mut self, done: Completion) {
        // Busy or revoked admission can complete immediately. Retry from the
        // normal observation tick, never a completion-driven tight loop.
        if !done.attempted {
            self.retry_after = Some(std::time::Instant::now() + std::time::Duration::from_secs(1));
        }
        self.episodes.complete(done);
    }

    pub(super) fn cancel_inflight(&mut self) {
        // A panicked task may have crossed HTTP admission. Keep its episode
        // closed to replay just as for an unknown network result.
        let keys = std::mem::take(&mut self.episodes.inflight);
        self.episodes.complete(Completion {
            room_id: self.episodes.room_id,
            at: crate::storage::now(),
            keys,
            attempted: true,
        });
    }

    fn collect_saves(&mut self) {
        while let Some(done) = self.saves.try_join_next() {
            match done {
                Ok(saved) => match saved.result {
                    Ok(revision) if self.episodes.room_id == saved.room_id => {
                        self.record_revision = Some(revision);
                        self.episodes.dirty = self.episodes.ledger.incidents != saved.marks;
                    }
                    Err(error) if error.kind() != io::ErrorKind::WouldBlock => {
                        tracing::warn!("直播间开播通知记录保存失败：{error}");
                    }
                    _ => {}
                },
                Err(_) => tracing::warn!("直播间开播通知记录保存任务中断"),
            }
        }
    }

    pub(super) fn checkpoint(&mut self, now: u64) {
        self.collect_saves();
        if !self.episodes.dirty
            || !self.saves.is_empty()
            || now.saturating_sub(self.last_save) < CHECKPOINT_SECS
        {
            return;
        }
        let Some(context) = self.context.as_ref().filter(|context| (context.guard)()) else {
            return;
        };
        let Ok(writer) = account::WriterGuard::capture(&context.store, &context.cfg) else {
            return;
        };
        let writer = writer.with_admission(Arc::clone(&context.guard));
        let store = Arc::clone(&context.store);
        let expected = self.record_revision;
        let inputs = context.inputs;
        let room_id = self.episodes.room_id;
        let marks = self.episodes.ledger.incidents.clone();
        self.last_save = now;
        self.saves.spawn_blocking(move || {
            let result = state::save(&store, expected, room_id, marks.clone(), inputs, writer);
            Checkpoint {
                room_id,
                marks,
                result,
            }
        });
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
