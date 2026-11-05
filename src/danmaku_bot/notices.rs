//! Sparse live notices use the active node and the same mechanical sender.
use crate::events::{Event, EventKind};
use std::sync::Arc;

#[derive(Default)]
struct LiveNotice {
    source: Option<String>,
}

impl LiveNotice {
    fn observe(&mut self, event: &Event) -> Option<String> {
        match &event.kind {
            EventKind::BroadcastStarted { stream_key, platform, channel, .. } => {
                if self.source.as_ref() == Some(stream_key) { return None; }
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

pub(crate) fn start() -> tokio::task::JoinHandle<()> {
    let input = crate::events::register("bili-notices", 8, |kind| {
        matches!(kind, EventKind::BroadcastStarted { .. } | EventKind::BroadcastEnded { .. })
    });
    tokio::spawn(run(input))
}

async fn run(mut input: tokio::sync::mpsc::Receiver<Arc<Event>>) {
    let mut state = LiveNotice::default();
    while let Some(event) = input.recv().await {
        let Some(text) = state.observe(&event) else { continue };
        if crate::storage::now().saturating_sub(event.at) > 30 { continue; }
        let cfg = match crate::config::load_config().await { Ok(cfg) => cfg, Err(_) => continue };
        if !crate::cluster::local_monitoring_allowed(&cfg) { continue; }
        let Some(snapshot) = super::account::snapshot(&cfg).ok().flatten() else { continue };
        // Preserve installations that have never enabled the dedicated slot.
        // Its stamped fallback continues the same notices after invalidation.
        if snapshot.generation == 0 { continue; }
        if super::transport::send_mechanical(&cfg, &text).await.is_err() {
            tracing::warn!("直播间开播通知未确认：请查看弹幕发送状态");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started(key: &str, platform: &str, channel: &str) -> Event {
        Event { at: 1, kind: EventKind::BroadcastStarted {
            stream_key: key.into(), platform: platform.into(), channel: channel.into(), title: String::new(),
        } }
    }

    #[test]
    fn repeated_runtime_passes_do_not_repeat_live_notice_but_switch_and_new_live_do() {
        let mut notices = LiveNotice::default();
        let first = started("YT:1", "YouTube", "小龙");
        assert_eq!(notices.observe(&first).as_deref(), Some("开播：YouTube 小龙"));
        assert!(notices.observe(&first).is_none());
        assert_eq!(notices.observe(&started("TW:2", "Twitch", "小景")).as_deref(), Some("换台：Twitch 小景"));
        notices.observe(&Event { at: 2, kind: EventKind::BroadcastEnded {
            cause: crate::events::BroadcastEndCause::SourceEnded, detail: None,
        } });
        assert_eq!(notices.observe(&first).as_deref(), Some("开播：YouTube 小龙"));
    }
}
