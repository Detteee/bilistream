//! Active-owned mechanical notices, independent of QQ delivery/model work.
pub(crate) mod state;
mod watched;

use crate::notify::watch_index::WatchIndex;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinSet;

const INPUT_NAMES: [&str; 3] = [
    crate::notify::store::CONFIG_RECORD,
    crate::notify::watch_sync::GROUP_WATCH_RECORD,
    "channels.json",
];
const EVENT_TTL: u64 = 30;

pub(crate) fn start(watch: WatchIndex) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run(watch))
}

async fn run(mut watch: WatchIndex) {
    crate::events::wait_sealed().await;
    let mut cached_config: Option<Arc<crate::config::Config>> = None;
    let mut watched = watched::Watched::default();
    // At most one sender task. Dropping the consumer aborts pending sends.
    let mut sends: JoinSet<watched::Completion> = JoinSet::new();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            result = sends.join_next(), if !sends.is_empty() => {
                match result {
                    Some(Ok(done)) => watched.complete(done),
                    Some(Err(_)) => watched.cancel_inflight(),
                    _ => {}
                }
            }
            _ = tick.tick() => {}
        }
        let now = crate::storage::now();
        if cached_config
            .as_ref()
            .is_none_or(|cfg| !crate::config::config_is_current(cfg))
        {
            cached_config = crate::config::load_config().await.ok().map(Arc::new);
        }
        let Some(cfg) = cached_config.as_ref().map(Arc::clone) else {
            watched.retire();
            watch.follow(false, &[]);
            continue;
        };
        let Ok(store) = crate::storage::global() else {
            continue;
        };
        if watched
            .refresh(Arc::clone(&cfg), store, &mut watch, now)
            .is_err()
        {
            watched.retire();
            watch.follow(false, &[]);
            continue;
        }
        watched.checkpoint(now);
        if !sends.is_empty() {
            continue;
        }
        if let Some(dispatch) = watched.dispatch(now) {
            sends.spawn(dispatch.send());
        }
    }
}
