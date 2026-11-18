use super::*;
use crate::cluster::{empty_node, ClusterStatus, PeerOwnerView};
use crate::config::ClusterPeer;
use crate::plugins::danmaku::warning::BroadcastSource;

fn snapshot() -> Snapshot {
    Snapshot {
        room_id: 370627,
        stream: ClusterStreamIdentity {
            platform: "TW".into(),
            channel_name: "转播来源".into(),
            channel_id: "source".into(),
            stream_id: Some("episode-one".into()),
            title: Some("LTK 正赛前讨论".into()),
        },
        observed_at: 100,
    }
}

fn peer_state(now: Instant) -> (Config, ClusterState) {
    let mut cfg = crate::test_support::config("receiver", 0);
    cfg.cluster.peers = vec![ClusterPeer {
        node_id: "producer".into(),
        name: "producer".into(),
        api_url: "http://producer".into(),
        priority: 10,
    }];
    let relay = snapshot();
    let mut node = empty_node("producer", "producer", "http://producer", 10, false, 100);
    node.last_seen = Some(100);
    node.ffmpeg_running = true;
    node.active_stream = Some(relay.stream.clone());
    node.relay = Some(relay.clone());
    let mut state = ClusterState {
        active_owner: Some("producer".into()),
        ..Default::default()
    };
    state.nodes.insert("producer".into(), node);
    state.peer_relay.insert("producer".into(), relay);
    state.peer_heartbeat_acks.insert("producer".into(), 100);
    state.peer_heartbeat_observed.insert("producer".into(), now);
    state.peer_owner_views.insert(
        "producer".into(),
        PeerOwnerView {
            owner: Some("producer".into()),
            received_at: 100,
            members: ["receiver".into(), "producer".into()].into_iter().collect(),
            confirmed_by_heartbeat: true,
        },
    );
    (cfg, state)
}

#[test]
fn selected_title_requires_the_actual_process_channel_and_episode() {
    let mut selected = snapshot().stream;
    let mut origin = FrameOrigin {
        node_id: "producer".into(),
        source: BroadcastSource::new("TW", "display name", "source", Some("episode-one")),
    };
    assert!(matches_process(&selected, &origin));
    selected.channel_id = "SOURCE".into();
    assert!(matches_process(&selected, &origin));
    origin.source.episode_id = Some("episode-two".into());
    assert!(!matches_process(&selected, &origin));
    origin.source.episode_id = Some("episode-one".into());
    origin.source.channel_id = "another-channel".into();
    assert!(!matches_process(&selected, &origin));
    origin.source.channel_id = "source".into();
    origin.source.platform = "YT".into();
    assert!(!matches_process(&selected, &origin));
}

#[test]
fn peer_context_requires_current_direct_owner_evidence_and_both_clocks() {
    let now = Instant::now();
    let (cfg, mut state) = peer_state(now);
    assert!(remote(&state, &cfg, 370627, 100, now).is_some());
    assert!(remote(&state, &cfg, 42, 100, now).is_none());
    assert!(remote(&state, &cfg, 370627, 99, now).is_none());
    assert!(remote(&state, &cfg, 370627, 116, now).is_none());
    assert!(remote(&state, &cfg, 370627, 100, now + Duration::from_secs(16)).is_none());
    state
        .peer_owner_views
        .get_mut("producer")
        .unwrap()
        .confirmed_by_heartbeat = false;
    assert!(remote(&state, &cfg, 370627, 100, now).is_none());
    state
        .peer_owner_views
        .get_mut("producer")
        .unwrap()
        .confirmed_by_heartbeat = true;
    state.active_owner = Some("receiver".into());
    assert!(remote(&state, &cfg, 370627, 100, now).is_none());
}

#[test]
fn forwarded_snapshot_cannot_replace_directly_observed_title() {
    let now = Instant::now();
    let (cfg, mut state) = peer_state(now);
    let original = remote(&state, &cfg, 370627, 100, now).unwrap().1;
    let mut forwarded = state.nodes.get("producer").unwrap().clone();
    forwarded.last_seen = Some(101);
    forwarded.active_stream.as_mut().unwrap().title = Some("另一个赛事".into());
    forwarded.relay.as_mut().unwrap().stream = forwarded.active_stream.clone().unwrap();
    let status = ClusterStatus {
        enabled: true,
        local_node_id: "forwarder".into(),
        active_owner: Some("producer".into()),
        lease_until: Some(120),
        config_version: String::new(),
        auto_failover: true,
        public_status: Default::default(),
        nodes: vec![forwarded],
    };
    super::super::status::merge_cluster_status_into(&mut state, status, None, Some(&cfg), 101);
    assert_eq!(state.peer_relay["producer"], original);
    assert!(remote(&state, &cfg, 370627, 101, now).is_none());
    assert_eq!(original.stream.title.as_deref(), Some("LTK 正赛前讨论"));
    state.peer_relay.clear();
    assert!(remote(&state, &cfg, 370627, 101, now).is_none());
}

#[test]
fn newer_matching_heartbeat_preserves_direct_snapshot_without_refreshing_it() {
    let now = Instant::now();
    let (cfg, mut state) = peer_state(now);
    let mut forwarded = state.nodes.get("producer").unwrap().clone();
    forwarded.last_seen = Some(105);
    forwarded.relay.as_mut().unwrap().observed_at = 105;
    let status = ClusterStatus {
        enabled: true,
        local_node_id: "forwarder".into(),
        active_owner: Some("producer".into()),
        lease_until: Some(125),
        config_version: String::new(),
        auto_failover: true,
        public_status: Default::default(),
        nodes: vec![forwarded],
    };
    super::super::status::merge_cluster_status_into(&mut state, status, None, Some(&cfg), 105);
    let retained = remote(&state, &cfg, 370627, 105, now + Duration::from_secs(5))
        .unwrap()
        .1;
    assert_eq!(retained.observed_at, 100);
    assert_eq!(state.peer_heartbeat_acks["producer"], 100);
    assert_eq!(state.peer_heartbeat_observed["producer"], now);
    assert_eq!(state.peer_owner_views["producer"].received_at, 100);
    assert!(remote(&state, &cfg, 370627, 116, now + Duration::from_secs(16)).is_none());
}

#[test]
fn stopped_or_unacknowledged_peer_cannot_supply_context() {
    let now = Instant::now();
    let (cfg, mut state) = peer_state(now);
    state.nodes.get_mut("producer").unwrap().ffmpeg_running = false;
    assert!(remote(&state, &cfg, 370627, 100, now).is_none());
    state.nodes.get_mut("producer").unwrap().ffmpeg_running = true;
    state.peer_heartbeat_acks.clear();
    assert!(remote(&state, &cfg, 370627, 100, now).is_none());
}
