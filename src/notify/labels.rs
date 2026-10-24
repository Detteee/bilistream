//! Operator-facing names for notify keys (follow-up to the 近事件 list:
//! raw `event_key` values such as `bili.live_end` read as machine output).
//!
//! The key is written once per QQ attempt by the notifier
//! (`AttemptContext::event` → `history` `notify_sends.event_key`) and is the
//! notifier's own vocabulary: `EventKind::key()`, the mixed-batch key
//! `notify.batch`, and the live-event ledger's `bili.live_start` /
//! `bili.live_end` / `bili.live_switch:{seq}`. Those strings stay stable —
//! they are config toggles and dedup prefixes — so the Chinese name lives
//! here, next to the vocabulary, and the raw key stays in the payload for
//! diagnostics.

/// Chinese name of one notify rule for the admin 近事件 list.
///
/// Unknown keys keep the raw key inside a marked fallback instead of being
/// silently renamed, so an unforeseen rule is still diagnosable.
pub fn event_label(key: &str) -> String {
    let key = key.trim();
    if key.is_empty() {
        return "未知通知".into();
    }
    match key {
        "cluster.node_down" => "节点离线".into(),
        "cluster.node_degraded" => "节点降级".into(),
        "cluster.failover" => "节点故障转移".into(),
        "cluster.quorum_lost" => "集群失去仲裁".into(),
        "cluster.self_check_failing" => "节点自检失败".into(),
        "stream.live" => "关注频道开播".into(),
        "notify.test" => "测试通知".into(),
        "notify.batch" => "合并通知".into(),
        "bili.live_start" => "B站开播".into(),
        "bili.live_end" => "B站下播".into(),
        other => match other.strip_prefix("bili.live_switch:") {
            Some(seq) if !seq.is_empty() => format!("B站线路切换（第 {seq} 次）"),
            Some(_) => "B站线路切换".into(),
            None => format!("未知通知（{other}）"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::event_label;

    #[test]
    fn every_known_notify_key_has_chinese_copy() {
        for (key, want) in [
            ("cluster.node_down", "节点离线"),
            ("cluster.node_degraded", "节点降级"),
            ("cluster.failover", "节点故障转移"),
            ("cluster.quorum_lost", "集群失去仲裁"),
            ("cluster.self_check_failing", "节点自检失败"),
            ("stream.live", "关注频道开播"),
            ("notify.test", "测试通知"),
            ("notify.batch", "合并通知"),
            ("bili.live_start", "B站开播"),
            ("bili.live_end", "B站下播"),
        ] {
            assert_eq!(event_label(key), want, "{key}");
        }
    }

    #[test]
    fn live_switch_keeps_its_ordinal() {
        assert_eq!(event_label("bili.live_switch:1"), "B站线路切换（第 1 次）");
        assert_eq!(
            event_label("bili.live_switch:12"),
            "B站线路切换（第 12 次）"
        );
        // A switch without an ordinal still reads as Chinese.
        assert_eq!(event_label("bili.live_switch:"), "B站线路切换");
    }

    #[test]
    fn unknown_and_empty_keys_stay_diagnosable() {
        assert_eq!(event_label(""), "未知通知");
        assert_eq!(event_label("   "), "未知通知");
        assert_eq!(
            event_label("stream.restream_failing"),
            "未知通知（stream.restream_failing）"
        );
        // A future parameterised stream key must not be swallowed by the
        // plain `stream.live` arm.
        assert_eq!(
            event_label("stream.live:twitch:example"),
            "未知通知（stream.live:twitch:example）"
        );
    }
}
