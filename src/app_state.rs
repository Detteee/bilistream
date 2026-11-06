use std::collections::VecDeque;
use std::sync::{Arc, LockResult, Mutex, OnceLock, RwLock};
#[cfg(test)]
use std::sync::{RwLockReadGuard, RwLockWriteGuard};
use tokio::sync::{broadcast, Notify};

use crate::cluster::ClusterState;
use crate::notify::conversation::participation::ParticipationBook;
use crate::webui::state::StatusData;

const LOG_CAPACITY: usize = 500;
const EVENT_BUS_CAPACITY: usize = 64;

static PROCESS: OnceLock<AppState> = OnceLock::new();

/// Process runtime created in `main` and passed into the Web UI and cluster worker.
///
/// Distinct [`AppState::new`] values do not share logs, status, events, or
/// cluster maps. Free-function shims such as
/// [`crate::webui::state::update_status_cache`] still go through
/// [`AppState::current`], which is the instance [`install`]ed at startup (or a
/// lazily created process default in tests).
#[derive(Clone)]
pub struct AppState {
    inner: Arc<Inner>,
}

struct Inner {
    logs: Mutex<Option<VecDeque<String>>>,
    status: RwLock<Option<StatusData>>,
    status_refresh: Notify,
    events: broadcast::Sender<&'static str>,
    cluster: RwLock<ClusterState>,
    cluster_monitoring_changed: Notify,
    cluster_node_mode_apply: tokio::sync::Mutex<()>,
    cluster_switch: tokio::sync::Mutex<()>,
    /// The live group-assistant book, installed by the running worker. The
    /// panel reads mute deadlines, recent decisions and counters from it; the
    /// default `None` keeps every Web UI test and a headless process honest.
    notify_book: RwLock<Option<Arc<Mutex<ParticipationBook>>>>,
}

impl AppState {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner {
                logs: Mutex::new(None),
                status: RwLock::new(None),
                status_refresh: Notify::new(),
                events: broadcast::channel(EVENT_BUS_CAPACITY).0,
                cluster: RwLock::new(ClusterState::default()),
                cluster_monitoring_changed: Notify::new(),
                cluster_node_mode_apply: tokio::sync::Mutex::new(()),
                cluster_switch: tokio::sync::Mutex::new(()),
                notify_book: RwLock::new(None),
            }),
        }
    }

    /// Publish the running worker's social book to the panel. Called once per
    /// `Worker::new`; a later worker (a restart in the same process) wins.
    pub(crate) fn set_notify_book(&self, book: Arc<Mutex<ParticipationBook>>) {
        *self
            .inner
            .notify_book
            .write()
            .unwrap_or_else(|error| error.into_inner()) = Some(book);
    }

    /// The book the panel should read, if this process has a notify worker.
    pub(crate) fn notify_book(&self) -> Option<Arc<Mutex<ParticipationBook>>> {
        self.inner
            .notify_book
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }

    fn process_inner() -> &'static Inner {
        PROCESS.get_or_init(AppState::new).inner.as_ref()
    }

    pub(crate) fn process_cluster() -> &'static RwLock<ClusterState> {
        &Self::process_inner().cluster
    }

    pub(crate) fn process_cluster_monitoring_notify() -> &'static Notify {
        &Self::process_inner().cluster_monitoring_changed
    }

    pub(crate) fn process_cluster_switch_lock() -> &'static tokio::sync::Mutex<()> {
        &Self::process_inner().cluster_switch
    }

    pub(crate) fn process_node_mode_apply_lock() -> &'static tokio::sync::Mutex<()> {
        &Self::process_inner().cluster_node_mode_apply
    }

    #[cfg(test)]
    pub(crate) fn cluster_read(&self) -> RwLockReadGuard<'_, ClusterState> {
        recover_lock(self.inner.cluster.read(), "cluster state")
    }

    #[cfg(test)]
    pub(crate) fn cluster_write(&self) -> RwLockWriteGuard<'_, ClusterState> {
        recover_lock(self.inner.cluster.write(), "cluster state")
    }

    /// Make this the process-wide default used by free-function shims.
    ///
    /// The first call wins; later calls return the instance already installed.
    pub fn install(self) -> Self {
        match PROCESS.set(self.clone()) {
            Ok(()) => self,
            Err(_) => PROCESS
                .get()
                .cloned()
                .expect("process AppState is installed"),
        }
    }

    pub fn current() -> Self {
        PROCESS
            .get()
            .cloned()
            .unwrap_or_else(|| Self::new().install())
    }

    pub fn init_log_buffer(&self) {
        let mut buffer = recover_lock(self.inner.logs.lock(), "webui log buffer");
        *buffer = Some(VecDeque::with_capacity(LOG_CAPACITY));
    }

    pub fn add_log_line(&self, line: String) {
        let mut buffer = recover_lock(self.inner.logs.lock(), "webui log buffer");
        if let Some(ref mut buf) = *buffer {
            buf.push_back(line);
            if buf.len() > LOG_CAPACITY {
                buf.pop_front();
            }
        }
    }

    pub fn get_logs(&self) -> Vec<String> {
        let buffer = recover_lock(self.inner.logs.lock(), "webui log buffer");
        if let Some(ref buf) = *buffer {
            buf.iter().cloned().collect()
        } else {
            Vec::new()
        }
    }

    pub fn update_status_cache(&self, status: StatusData) {
        let mut cache = recover_lock(self.inner.status.write(), "webui status cache");
        // The monitor pass builds a fresh `BiliStatus` and knows nothing about
        // the account probe, which is TTL-gated to a much slower cadence. Carry
        // the last account answer over a wholesale replacement so the header
        // chip does not blink off between account refreshes.
        let mut status = status;
        if let Some(previous) = cache.as_ref() {
            if status.bilibili.account_identity.is_none() {
                status.bilibili.account_identity = previous.bilibili.account_identity.clone();
                status.bilibili.account_identity_state = previous.bilibili.account_identity_state;
            }
            if status.bilibili.account_diagnostics.is_none() {
                status.bilibili.account_diagnostics = previous.bilibili.account_diagnostics.clone();
                status.bilibili.account_diagnostics_state =
                    previous.bilibili.account_diagnostics_state;
            }
        }
        let changed = cache.as_ref() != Some(&status);
        *cache = Some(status);
        drop(cache);

        if changed {
            self.publish(crate::webui::events::STATUS);
        }
    }

    pub fn update_status_cache_with(&self, update: impl FnOnce(&mut StatusData)) {
        let mut cache = recover_lock(self.inner.status.write(), "webui status cache");
        let status = cache.get_or_insert_with(StatusData::default);
        let before = status.clone();
        update(status);
        let changed = *status != before;
        drop(cache);

        if changed {
            self.publish(crate::webui::events::STATUS);
        }
    }

    pub fn get_status_cache(&self) -> Option<StatusData> {
        let cache = recover_lock(self.inner.status.read(), "webui status cache");
        cache.clone()
    }

    pub(crate) fn cached_runtime_media(&self) -> Option<(bool, Option<f32>, Option<f32>)> {
        let cache = recover_lock(self.inner.status.read(), "webui status cache");
        cache.as_ref().map(|status| {
            (
                status.bilibili.ffmpeg_running,
                status.bilibili.stream_bitrate_kbps,
                status.bilibili.stream_speed,
            )
        })
    }

    pub fn request_status_refresh(&self) {
        self.inner.status_refresh.notify_one();
    }

    pub async fn status_refresh_requested(&self) {
        self.inner.status_refresh.notified().await;
    }

    pub fn publish(&self, kind: &'static str) {
        let _ = self.inner.events.send(kind);
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<&'static str> {
        self.inner.events.subscribe()
    }
}

impl Default for AppState {
    fn default() -> Self {
        Self::new()
    }
}

fn recover_lock<T>(lock: LockResult<T>, name: &str) -> T {
    lock.unwrap_or_else(|poisoned| {
        tracing::warn!("检测到 Poisoned 锁，已强制恢复 ({})", name);
        poisoned.into_inner()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webui::state::BiliStatus;

    #[test]
    fn distinct_app_states_do_not_share_status_or_logs() {
        let a = AppState::new();
        let b = AppState::new();
        a.init_log_buffer();
        b.init_log_buffer();

        a.add_log_line("from-a".to_string());
        a.update_status_cache(StatusData {
            bilibili: BiliStatus {
                title: "from-a".to_string(),
                ..BiliStatus::default()
            },
            ..StatusData::default()
        });

        assert_eq!(a.get_logs(), vec!["from-a".to_string()]);
        assert!(b.get_logs().is_empty());
        assert_eq!(
            a.get_status_cache().expect("status written").bilibili.title,
            "from-a"
        );
        assert!(b.get_status_cache().is_none());
    }

    #[test]
    fn a_wholesale_status_publish_keeps_the_last_account_answer() {
        use crate::plugins::bilibili::{BiliAccountDiagnostics, BiliProfileIdentity};
        use crate::webui::state::BiliAccountSourceState;

        let state = AppState::new();
        state.update_status_cache_with(|status| {
            status.bilibili.account_identity = Some(BiliProfileIdentity {
                uname: Some("示例UP主".to_string()),
                ..BiliProfileIdentity::default()
            });
            status.bilibili.account_identity_state = BiliAccountSourceState::Ok;
            status.bilibili.account_diagnostics = Some(BiliAccountDiagnostics::default());
            status.bilibili.account_diagnostics_state = BiliAccountSourceState::Ok;
        });

        // The monitor pass replaces the whole status and carries no account
        // fields: the chip must not lose the identity between TTL refreshes.
        state.update_status_cache(StatusData {
            bilibili: BiliStatus {
                title: "正在转播".to_string(),
                ..BiliStatus::default()
            },
            ..StatusData::default()
        });

        let cached = state.get_status_cache().expect("status written");
        assert_eq!(cached.bilibili.title, "正在转播");
        assert_eq!(
            cached
                .bilibili
                .account_identity
                .as_ref()
                .and_then(|identity| identity.uname.as_deref()),
            Some("示例UP主")
        );
        assert_eq!(
            cached.bilibili.account_identity_state,
            BiliAccountSourceState::Ok
        );
        assert!(cached.bilibili.account_diagnostics.is_some());
    }

    #[test]
    fn a_monitor_publish_can_still_clear_what_it_owns() {
        use crate::webui::state::BiliAccountSourceState;

        let state = AppState::new();
        state.update_status_cache(StatusData {
            bilibili: BiliStatus {
                title: "first".to_string(),
                ..BiliStatus::default()
            },
            ..StatusData::default()
        });
        state.update_status_cache(StatusData {
            bilibili: BiliStatus {
                title: "second".to_string(),
                account_identity_state: BiliAccountSourceState::Unavailable,
                ..BiliStatus::default()
            },
            ..StatusData::default()
        });

        let cached = state.get_status_cache().expect("status written");
        assert_eq!(cached.bilibili.title, "second");
        assert!(cached.bilibili.account_identity.is_none());
        assert_eq!(
            cached.bilibili.account_identity_state,
            BiliAccountSourceState::Unavailable,
            "an explicit state from the writer is not second-guessed"
        );
    }

    #[test]
    fn distinct_app_states_do_not_share_event_bus() {
        let a = AppState::new();
        let b = AppState::new();
        let mut a_rx = a.subscribe_events();
        let mut b_rx = b.subscribe_events();

        a.publish("status");

        assert_eq!(a_rx.try_recv().expect("event on a"), "status");
        assert!(b_rx.try_recv().is_err());
    }

    #[test]
    fn distinct_app_states_do_not_share_cluster_maps() {
        let a = AppState::new();
        let b = AppState::new();

        a.cluster_write().local_draining = true;

        assert!(a.cluster_read().local_draining);
        assert!(!b.cluster_read().local_draining);
    }
}
