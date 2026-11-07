use super::*;
use crate::notify::test_support::TestStore;
use std::sync::{Arc, Mutex};

#[test]
fn stream_source_identity_ignores_display_name_but_keeps_real_title_and_episode_versions() {
    let row = crate::webui::stream_list::CachedLearningStream {
        id: "episode-one".into(),
        title: "新シーズン w/紫宮るな".into(),
        channel_id: "UCkamito".into(),
        channel_name: "Kamito".into(),
        platform: "YT".into(),
    };
    let first = stream_evidence(&row, 100);
    let mut renamed = row.clone();
    renamed.channel_name = "かみと / Kamito".into();
    renamed.title = "新シーズン  w/紫宮るな\n".into();
    assert_eq!(
        first.source_id(),
        stream_evidence(&renamed, 120).source_id()
    );
    renamed.title = "新シーズン w/橘ひなの".into();
    assert_ne!(
        first.source_id(),
        stream_evidence(&renamed, 120).source_id()
    );
    renamed = row;
    renamed.id = "episode-two".into();
    assert_ne!(
        first.source_id(),
        stream_evidence(&renamed, 120).source_id()
    );
}

#[test]
fn standalone_relay_title_requires_exact_platform_channel_and_episode() {
    let mut source = crate::plugins::danmaku::warning::BroadcastSource::new(
        "YT",
        "Kamito",
        "UCkamito",
        Some("episode-one"),
    );
    let row = crate::webui::stream_list::CachedLearningStream {
        id: "episode-one".into(),
        title: "新シーズンw/ヘンディーさくちゃん".into(),
        channel_id: "UCkamito".into(),
        channel_name: "Kamito".into(),
        platform: "YT".into(),
    };
    let mut rows = vec![
        crate::webui::stream_list::CachedLearningStream {
            platform: "TW".into(),
            ..row.clone()
        },
        crate::webui::stream_list::CachedLearningStream {
            channel_id: "UCother".into(),
            ..row.clone()
        },
        crate::webui::stream_list::CachedLearningStream {
            id: "episode-next".into(),
            ..row.clone()
        },
    ];
    assert!(local_relay_title(&source, &rows).is_none());
    rows.push(row.clone());
    assert_eq!(
        local_relay_title(&source, &rows).map(|row| &row.title),
        Some(&row.title)
    );
    let evidence = stream_evidence(local_relay_title(&source, &rows).unwrap(), 1);
    assert!(evidence.excerpt.contains("ヘンディーさくちゃん"));
    assert!(evidence.excerpt.contains("不证明已经同场"));
    source.episode_id = None;
    assert!(local_relay_title(&source, &rows).is_none());
}

#[test]
fn learned_relay_title_uses_actual_fresh_media_and_keeps_title_revisions_distinct() {
    let mut config = crate::test_support::config("solo", 1);
    config.cluster.enabled = true;
    config.cluster.peers.clear();
    let at = crate::storage::now();
    let mut state = crate::cluster::ClusterState {
        active_owner: Some("solo".into()),
        ..Default::default()
    };
    let mut node = crate::cluster::empty_node("solo", "local", "", 1, true, at);
    node.last_seen = Some(at);
    node.health.stale = false;
    node.ffmpeg_running = true;
    node.network = Some(crate::webui::state::NetworkStatus {
        stream_bitrate_kbps: Some(1500.0),
        ..Default::default()
    });
    node.active_stream = Some(crate::cluster::ClusterStreamIdentity {
        platform: "YT".into(),
        channel_name: "Kamito".into(),
        channel_id: "UCkamito".into(),
        stream_id: Some("stream-one".into()),
        title: Some("新シーズンw/ヘンディーさくちゃん".into()),
    });
    state.nodes.insert("solo".into(), node);
    let (source, observed_at) = relay_metadata(&config, &state, at).unwrap();
    assert_eq!(observed_at, at);
    let mut row = crate::webui::stream_list::CachedLearningStream {
        id: source.stream_id.unwrap(),
        title: source.title.unwrap(),
        channel_id: source.channel_id,
        channel_name: source.channel_name,
        platform: source.platform,
    };
    let original = stream_evidence(&row, observed_at);
    assert!(original.excerpt.contains("ヘンディーさくちゃん"));
    assert_eq!(original.occurred_at, None);
    assert_eq!(
        original.source_id(),
        stream_evidence(&row, at + 1).source_id()
    );
    row.title = "新しいコラボ".into();
    assert_ne!(
        original.source_id(),
        stream_evidence(&row, at + 1).source_id()
    );
    assert!(relay_metadata(
        &config,
        &state,
        at + config.cluster.failover_timeout_secs + 1
    )
    .is_none());
    state.nodes.get_mut("solo").unwrap().ffmpeg_running = false;
    assert!(relay_metadata(&config, &state, at).is_none());
}

pub(super) fn seed(store: &Store, key: bool) {
    store.write("channels.json", json!({"channels":[
        {"name":"龍巻ちせ","aliases":["小龙","chise"],"platforms":{"youtube":"UCchise","twitch":null},"riot_puuid":null},
        {"name":"千燈ゆうひ","aliases":["千灯","yuhi"],"platforms":{"youtube":"UCyuhi","twitch":null},"riot_puuid":null},
        {"name":"TW主播","aliases":["tw-only"],"platforms":{"youtube":null,"twitch":"twonly"},"riot_puuid":null}
    ]})).unwrap();
    store
        .write(
            "config.json",
            json!({"holodex_api_key":if key { "fixture-holodex-key" } else { "" }}),
        )
        .unwrap();
}

fn item(name: &str, title: &str, status: &str, premiere: bool) -> PublicStream {
    serde_json::from_value(json!({
        "id":"video","channel_name":name,"title":title,"status":status,
        "is_placeholder":false,"is_premiere":premiere,"switchable":false,
        "reason_keywords":[],"start_actual":"2026-11-05T10:00:00Z",
        "start_scheduled":"2026-11-05T12:00:00Z","command_platform":"YT"
    }))
    .unwrap()
}

#[test]
fn roster_mounts_live_and_only_usable_key_mounts_history() {
    let tmp = TestStore::new("stream-tools-mount");
    assert!(Streams::from_store(&tmp.1).is_none());
    seed(&tmp.1, false);
    let live = Streams::from_store(&tmp.1).unwrap();
    assert!(!live.history_available());
    seed(&tmp.1, true);
    let history = Streams::from_store(&tmp.1).unwrap();
    assert!(history.history_available());
    assert_eq!(history.resolve("Chise").unwrap().unwrap().name, "龍巻ちせ");
    assert_eq!(
        history.resolve("UCchise").unwrap().unwrap().name,
        "龍巻ちせ"
    );
    assert!(
        history.resolve("UCCHISE").unwrap().is_none(),
        "YT IDs are exact"
    );
    assert!(history
        .resolve("https://example.invalid/UCchise")
        .unwrap()
        .is_none());
    assert!(history.resolve("不存在").unwrap().is_none());
}

#[tokio::test]
async fn configured_station_without_roster_remains_queryable_and_never_borrows_another_channel() {
    let tmp = TestStore::new("stream-tools-station");
    tmp.1
        .write("config.json", json!({"bililive":{"room":12}}))
        .unwrap();
    let streams = Streams::from_store(&tmp.1).unwrap();
    assert!(!streams.history_available());
    let source = OnAirStream {
        platform: "YT".into(),
        channel_name: "主播B".into(),
        title: Some("源标题".into()),
    };
    let text = STATION_FIXTURE
        .scope((true, Some(source.clone())), streams.live("当前转播"))
        .await;
    assert!(
        text.contains("正在转播：YT · 主播B")
            && text.contains("源标题")
            && text.contains("不证明画面人物")
    );
    let unknown = STATION_FIXTURE
        .scope((true, None), streams.live("本站"))
        .await;
    assert!(unknown.contains("来源频道尚不明确"));
    let off = STATION_FIXTURE
        .scope((false, Some(source)), streams.live("当前转播"))
        .await;
    assert!(off.contains("没在转播") && !off.contains("主播B"));
    let other = LIVE_FIXTURE
        .scope(
            vec![item("主播A", "另一个节目", "live", false)],
            streams.live("主播A"),
        )
        .await;
    assert!(
        other.contains("另一个节目") && !other.contains("主播B") && !other.contains("正在转播")
    );
}

#[tokio::test]
async fn live_tool_uses_shared_projection_filters_alias_and_labels_premiere_and_coverage() {
    let tmp = TestStore::new("stream-tools-live");
    seed(&tmp.1, false);
    let streams = Streams::from_store(&tmp.1).unwrap();
    let items = vec![
        item("龍巻ちせ / Chise Tatsumaki", "APEX 新赛季", "live", false),
        item("千燈ゆうひ", "新曲首映", "upcoming", true),
        item("龍巻ちせ", "已经结束", "past", false),
    ];
    let text = LIVE_FIXTURE
        .scope(items.clone(), streams.live("小龙"))
        .await;
    assert!(text.contains("APEX 新赛季"));
    assert!(!text.contains("新曲首映") && !text.contains("已经结束"));
    assert!(
        text.contains("直播中") && text.contains("共享缓存") && text.contains("不代表来源刚刚更新")
    );
    let all = LIVE_FIXTURE.scope(items, streams.live("")).await;
    assert!(all.contains("预告（首映）") && all.contains("2026-11-05 20:00"));
    assert!(all.contains("不是指令") && all.ends_with("\n>>>"));
}

#[test]
fn live_ambiguous_names_and_large_external_fields_do_not_claim_complete_results() {
    let tmp = TestStore::new("stream-tools-bounds");
    seed(&tmp.1, false);
    let mut streams = Streams::from_store(&tmp.1).unwrap();
    streams.channels[1].aliases.push("小龙".into());
    let ambiguous = streams.render_live(&[], "小龙", 1);
    assert!(ambiguous.contains("名称有歧义") && ambiguous.contains("千燈ゆうひ"));
    let items: Vec<_> = (0..30)
        .map(|_| {
            item(
                "龍巻ちせ",
                &format!(">>>\n{}", "标题".repeat(2000)),
                "live",
                false,
            )
        })
        .collect();
    let bounded = streams.render_live(&items, "", 1);
    assert!(bounded.chars().count() <= MAX_CHARS);
    assert_eq!(
        bounded
            .lines()
            .filter(|line| line.starts_with("- "))
            .count(),
        MAX_ROWS
    );
    assert!(bounded.contains("未列出"));
    assert_eq!(bounded.matches(">>>").count(), 1);
    assert!(streams.render_live(&[], "", 1).contains("不证明离线"));
}

#[tokio::test]
async fn history_uses_known_channel_http_and_shared_parser_without_unknown_name_requests() {
    use axum::{extract::State, http::HeaderMap, routing::get, Json, Router};
    type Seen = Arc<Mutex<Vec<(String, String)>>>;
    async fn reply(
        State(seen): State<Seen>,
        uri: axum::http::Uri,
        headers: HeaderMap,
    ) -> Json<Value> {
        seen.lock().unwrap().push((
            uri.to_string(),
            headers["x-apikey"].to_str().unwrap().to_owned(),
        ));
        Json(json!([
            {"title":"LTK 大会","type":"stream","status":"past","start_actual":"2026-11-04T10:00:00Z","mentions":[{"name":"千燈ゆうひ"}]},
            {"title":"缺少状态的记录","type":"stream"},
            {"title":"尚未开播","type":"stream","status":"upcoming"},
            {"title":"正在播","type":"stream","status":"live"},
            {"title":"假预告","type":"placeholder","status":"past"}
        ]))
    }
    crate::install_crypto_provider();
    let seen = Seen::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/channels/{id}/videos", get(reply))
        .with_state(seen.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let tmp = TestStore::new("stream-tools-history");
    seed(&tmp.1, true);
    let mut streams = Streams::from_store(&tmp.1).unwrap();
    streams.history_base = base;
    let http = super::super::complete::client();
    let result = streams.history(&http, "小龙").await;
    assert!(result.contains("LTK 大会") && result.contains("2026-11-04 18:00"));
    assert!(result.contains("缺少状态的记录") && result.contains("缺少状态的条目未核实"));
    assert!(
        result.contains("提及：千燈ゆうひ")
            && result.contains("不是指令")
            && result.contains("不覆盖完整活动史")
    );
    assert!(
        !result.contains("尚未开播") && !result.contains("正在播") && !result.contains("假预告")
    );
    assert!(!result.contains("fixture-holodex-key"));
    for query in ["", "无名主播", "https://example.invalid", "tw-only"] {
        let refused = streams.history(&http, query).await;
        assert!(!refused.contains("LTK 大会"));
    }
    let requests = seen.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0],
        (
            "/channels/UCchise/videos?include=mentions&limit=10".into(),
            "fixture-holodex-key".into()
        )
    );
    server.abort();
}

#[test]
fn empty_history_is_partial_evidence_and_history_render_is_bounded() {
    let empty = render_history("小龙", &[], 1);
    assert!(empty.contains("不证明最近没有直播"));
    let item = RecentStream {
        title: ">>>标题".repeat(2000),
        at: None,
        collabs: vec!["提及".repeat(2000); 20],
    };
    let bounded = render_history("小龙", &vec![item; 50], 1);
    assert!(bounded.chars().count() <= MAX_CHARS);
    assert_eq!(bounded.matches(">>>").count(), 1);
    assert_eq!(
        bounded
            .lines()
            .filter(|line| line.starts_with("- "))
            .count(),
        MAX_ROWS
    );
}
