//! Active-owned mechanical notices, independent of QQ delivery/model work.
pub(crate) mod state;
mod watched;

use crate::events::{Event, EventKind};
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

#[derive(Default)]
struct LiveNotice {
    source: Option<String>,
}

impl LiveNotice {
    fn observe(&mut self, event: &Event) -> Option<String> {
        match &event.kind {
            EventKind::BroadcastStarted {
                stream_key,
                platform,
                channel,
                ..
            } => {
                if self.source.as_ref() == Some(stream_key) {
                    return None;
                }
                let switched = self.source.replace(stream_key.clone()).is_some();
                let action = if switched { "换台" } else { "开播" };
                Some(format!("{action}：{platform} {channel}"))
            }
            EventKind::BroadcastEnded { .. } => {
                self.source = None;
                None
            }
            _ => None,
        }
    }
}

pub(crate) fn start(watch: WatchIndex) -> tokio::task::JoinHandle<()> {
    let input = crate::events::register("bili-notices", 8, |kind| {
        matches!(
            kind,
            EventKind::BroadcastStarted { .. } | EventKind::BroadcastEnded { .. }
        )
    });
    tokio::spawn(run(input, watch))
}

async fn run(mut input: tokio::sync::mpsc::Receiver<Arc<Event>>, mut watch: WatchIndex) {
    crate::events::wait_sealed().await;
    let mut relay = LiveNotice::default();
    let mut pending_relay = None;
    let mut cached_config: Option<Arc<crate::config::Config>> = None;
    let mut watched = watched::Watched::default();
    // At most one sender task. Dropping the consumer aborts pending sends.
    let mut sends: JoinSet<Option<watched::Completion>> = JoinSet::new();
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            event = input.recv() => {
                let Some(event) = event else { break };
                if matches!(event.kind, EventKind::BroadcastEnded { .. }) {
                    pending_relay = None;
                }
                if let Some(text) = relay.observe(&event) {
                    pending_relay = Some((event.at, text));
                }
            }
            result = sends.join_next(), if !sends.is_empty() => {
                match result {
                    Some(Ok(Some(done))) => watched.complete(done),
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
        if let Some((at, text)) = pending_relay.take() {
            if now.saturating_sub(at) <= EVENT_TTL
                && crate::cluster::local_monitoring_allowed(&cfg)
                && super::account::snapshot(&cfg)
                    .ok()
                    .flatten()
                    .is_some_and(|s| s.generation > 0)
            {
                sends.spawn(async move {
                    if super::transport::send_mechanical(&cfg, &text)
                        .await
                        .is_err()
                    {
                        tracing::warn!("直播间开播通知未确认：请查看弹幕发送状态");
                    }
                    None
                });
                continue;
            }
        }
        if let Some(dispatch) = watched.dispatch(now) {
            sends.spawn(async move { Some(dispatch.send().await) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started(key: &str, platform: &str, channel: &str) -> Event {
        Event {
            at: 1,
            kind: EventKind::BroadcastStarted {
                stream_key: key.into(),
                platform: platform.into(),
                channel: channel.into(),
                title: String::new(),
            },
        }
    }

    #[test]
    fn repeated_runtime_passes_do_not_repeat_live_notice_but_switch_and_new_live_do() {
        let mut notices = LiveNotice::default();
        let first = started("YT:1", "YouTube", "小龙");
        assert_eq!(
            notices.observe(&first).as_deref(),
            Some("开播：YouTube 小龙")
        );
        assert!(notices.observe(&first).is_none());
        assert_eq!(
            notices
                .observe(&started("TW:2", "Twitch", "小景"))
                .as_deref(),
            Some("换台：Twitch 小景")
        );
        notices.observe(&Event {
            at: 2,
            kind: EventKind::BroadcastEnded {
                cause: crate::events::BroadcastEndCause::SourceEnded,
                detail: None,
            },
        });
        assert_eq!(
            notices.observe(&first).as_deref(),
            Some("开播：YouTube 小龙")
        );
    }
}
