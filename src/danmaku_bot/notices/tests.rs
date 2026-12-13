use super::*;
use crate::notify::ledger::{IncidentMark, MAX_WATCH_MARKS};
use crate::notify::test_support::TestStore;
use serde_json::json;

fn fixture(label: &str) -> (TestStore, Arc<Config>) {
    let tmp = TestStore::new(label);
    let mut cfg = crate::test_support::config("watch-notices", 1);
    cfg.cluster.enabled = false;
    cfg.bililive.room = 777;
    cfg.bililive.credentials = crate::config::Credentials {
        sessdata: "notice-session".into(),
        bili_jct: "notice-csrf".into(),
        dede_user_id: "111".into(),
        ..Default::default()
    };
    // Stamped main fallback: AI is unavailable, mechanical notices still work.
    tmp.1
        .write(
            account::RECORD,
            serde_json::to_value(account::Record {
                generation: 1,
                ..Default::default()
            })
            .unwrap(),
        )
        .unwrap();
    tmp.1
        .write(
            INPUT_NAMES[0],
            json!({
                "enabled": false, "llm": {"enabled":false},
                "watch":{"enabled":true,"channels":[{"kind":"configured","name":"Private"}]},
                "group_watch":{"enabled":true,"channels":[{"kind":"configured","name":"A"}]}
            }),
        )
        .unwrap();
    tmp.1
        .write(
            "channels.json",
            json!({"channels":[
                {"name":"A","aliases":[],"platforms":{"youtube":"UCa","twitch":null}},
                {"name":"Private","aliases":[],"platforms":{"youtube":"UCprivate","twitch":null}}
            ]}),
        )
        .unwrap();
    (tmp, Arc::new(cfg))
}

fn channels(name: &str) -> Vec<ResolvedWatchChannel> {
    vec![ResolvedWatchChannel {
        kind: "configured",
        name: name.into(),
        accounts: vec![("youtube", "UCa".into()), ("twitch", "login".into())],
    }]
}

fn seen(platform: &str, title: &str) -> Vec<LiveObservation> {
    vec![LiveObservation {
        platform: platform.into(),
        channel_id: if platform == "youtube" {
            "UCa"
        } else {
            "login"
        }
        .into(),
        channel_name: "A".into(),
        title: Some(title.into()),
        thumbnail: Some("https://example.invalid/cover.jpg".into()),
        start_actual: Some("2026-11-05T00:00:00Z".into()),
        is_premiere: false,
    }]
}

fn complete_pending(episodes: &mut Episodes, attempted: bool) {
    let pending = episodes.pending.pop_front().unwrap();
    episodes.complete(Completion {
        room_id: episodes.room_id,
        at: pending.at,
        keys: pending.info.episode_keys,
        attempted,
    });
}

#[test]
fn only_enabled_group_watch_is_decoded_without_qq_delivery_or_ai_state() {
    let (tmp, _) = fixture("bili-notice-inputs");
    let mut inputs = Inputs::default();
    inputs.refresh(&tmp.1).unwrap();
    assert!(inputs.enabled);
    assert_eq!(inputs.channels.len(), 1);
    assert_eq!(inputs.channels[0].name, "A");
    assert_eq!(inputs.channels[0].accounts, [("youtube", "UCa".into())]);
    assert!(tmp.1.revision("notify-secrets").unwrap().is_none());
    assert!(tmp.1.revision("notify-group-bindings").unwrap().is_none());
    let first = inputs.revisions;
    inputs.refresh(&tmp.1).unwrap();
    assert_eq!(inputs.revisions, first);
    tmp.1
        .write(
            INPUT_NAMES[0],
            json!({"watch":{"enabled":true,"channels":[{"kind":"configured","name":"Private"}]}}),
        )
        .unwrap();
    inputs.refresh(&tmp.1).unwrap();
    assert!(!inputs.enabled);
    assert!(inputs.channels.is_empty());
}

#[test]
fn first_observation_sends_once_across_titles_platforms_and_renames() {
    let mut episodes = Episodes {
        room_id: 777,
        ..Default::default()
    };
    let channels = channels("A");
    episodes.observe(&channels, &seen("youtube", "First"), &HashMap::new(), 1_000);
    assert_eq!(episodes.pending.len(), 1);
    assert!(episodes.pending[0].info.thumbnail.is_none());
    episodes.inflight = episodes.pending.pop_front().unwrap().info.episode_keys;
    episodes.observe(
        &channels,
        &seen("youtube", "Changed"),
        &HashMap::new(),
        1_001,
    );
    assert!(
        episodes.pending.is_empty(),
        "sending episode suppresses observations"
    );
    episodes.complete(Completion {
        room_id: 777,
        at: 1_000,
        keys: channels[0].episode_keys(),
        attempted: true,
    });
    episodes.observe(
        &channels,
        &seen("twitch", "Changed"),
        &HashMap::new(),
        1_002,
    );
    let renamed = ResolvedWatchChannel {
        name: "Renamed".into(),
        ..channels[0].clone()
    };
    episodes.observe(
        std::slice::from_ref(&renamed),
        &seen("youtube", "Again"),
        &HashMap::new(),
        1_003,
    );
    assert!(episodes.pending.is_empty());
    assert!(renamed.announced(&episodes.ledger));
    assert!(
        episodes.ledger.active_minute.is_empty(),
        "no QQ quota was touched"
    );
}

#[test]
fn unknown_observations_never_close_and_all_linked_offline_allows_next_episode() {
    let mut episodes = Episodes {
        room_id: 777,
        ..Default::default()
    };
    let channels = channels("A");
    episodes.observe(&channels, &seen("youtube", "First"), &HashMap::new(), 1_000);
    complete_pending(&mut episodes, true);
    episodes.observe(&channels, &[], &HashMap::new(), 50_000);
    assert!(channels[0].announced(&episodes.ledger));
    let partial = HashMap::from([("youtube:UCa".into(), 50_001)]);
    episodes.observe(&channels, &[], &partial, 50_001);
    episodes.observe(&channels, &[], &partial, 51_000);
    assert!(channels[0].announced(&episodes.ledger));
    let quiet = HashMap::from([
        ("youtube:UCa".into(), 51_001),
        ("twitch:login".into(), 51_001),
    ]);
    episodes.observe(&channels, &[], &quiet, 51_001);
    episodes.observe(&channels, &[], &quiet, 51_001 + live::END_HOLD_SECS - 1);
    assert!(channels[0].announced(&episodes.ledger));
    episodes.observe(&channels, &[], &quiet, 51_001 + live::END_HOLD_SECS);
    assert!(!channels[0].announced(&episodes.ledger));
    episodes.observe(&channels, &seen("youtube", "Next"), &HashMap::new(), 52_000);
    assert_eq!(episodes.pending.len(), 1);
}

#[test]
fn confirmed_youtube_restart_releases_old_room_marks_once() {
    let channels = channels("A");
    let mut episodes = Episodes {
        room_id: 777,
        ..Default::default()
    };
    for key in channels[0].episode_keys() {
        episodes.ledger.record_notified(&key, 1_000);
    }
    let mut next = seen("youtube", "Next");
    next[0].start_actual = Some("1970-01-05T00:00:00Z".into());
    let seen = [next[0].clone(), seen("twitch", "Still live").remove(0)];
    episodes.observe(&channels, &seen, &HashMap::new(), 345_610);
    assert_eq!(episodes.pending.len(), 1);
    assert!(channels[0]
        .episode_keys()
        .iter()
        .all(|key| !live::session_open(&episodes.ledger, key)));
    complete_pending(&mut episodes, true);
    let mut changed = seen;
    changed[0].title = Some("Changed".into());
    episodes.observe(&channels, &changed, &HashMap::new(), 345_620);
    assert!(episodes.pending.is_empty());
}

#[test]
fn unattempted_is_retryable_but_rejected_or_unknown_http_is_not_replayed() {
    let mut episodes = Episodes {
        room_id: 777,
        ..Default::default()
    };
    let channels = channels("A");
    episodes.observe(&channels, &seen("youtube", "First"), &HashMap::new(), 1_000);
    complete_pending(&mut episodes, false);
    assert!(episodes.ledger.incidents.is_empty());
    episodes.observe(&channels, &seen("youtube", "First"), &HashMap::new(), 1_001);
    assert_eq!(episodes.pending.len(), 1);
    complete_pending(&mut episodes, true);
    episodes.observe(&channels, &seen("youtube", "First"), &HashMap::new(), 1_002);
    assert!(episodes.pending.is_empty());
}

#[test]
fn committed_checkpoint_survives_reopen_and_only_applies_to_its_room() {
    let (mut tmp, cfg) = fixture("bili-notice-reopen");
    let mut inputs = Inputs::default();
    inputs.refresh(&tmp.1).unwrap();
    let marks = vec![IncidentMark {
        key: "stream.live:youtube:UCa".into(),
        notified_at: 1_000,
        resolved_at: None,
    }];
    state::save(
        &tmp.1,
        None,
        777,
        marks,
        inputs.revisions.unwrap(),
        account::WriterGuard::capture(&tmp.1, &cfg).unwrap(),
    )
    .unwrap();
    let placeholder = TestStore::new("bili-notice-reopen-placeholder");
    drop(std::mem::replace(&mut tmp.1, Arc::clone(&placeholder.1)));
    let reopened = Store::open(tmp.0.join("data"), tmp.0.join("keys/master.key")).unwrap();
    let record = state::parse(reopened.read(state::RECORD).unwrap())
        .unwrap()
        .unwrap();
    assert_eq!(record.stamp.sequence, 1);
    assert_eq!(record.stamp.writer, "watch-notices");
    let mut takeover = Episodes {
        room_id: 777,
        ..Default::default()
    };
    takeover.merge(Some(record.clone()), 1_001);
    takeover.observe(
        &channels("A"),
        &seen("youtube", "First"),
        &HashMap::new(),
        1_001,
    );
    assert!(takeover.pending.is_empty());
    let mut other_room = Episodes {
        room_id: 888,
        ..Default::default()
    };
    other_room.merge(Some(record), 1_001);
    other_room.observe(
        &channels("A"),
        &seen("youtube", "First"),
        &HashMap::new(),
        1_001,
    );
    assert_eq!(other_room.pending.len(), 1);
}

#[test]
fn input_and_account_changes_permanently_retire_captured_context() {
    let (tmp, cfg) = fixture("bili-notice-fences");
    let mut inputs = Inputs::default();
    inputs.refresh(&tmp.1).unwrap();
    let context = Context::capture(cfg.clone(), tmp.1.clone(), inputs.revisions.unwrap()).unwrap();
    assert!((context.guard)());
    tmp.1.write(INPUT_NAMES[1], json!({"revision":1})).unwrap();
    assert!(!(context.guard)());
    inputs.refresh(&tmp.1).unwrap();
    let next = Context::capture(cfg.clone(), tmp.1.clone(), inputs.revisions.unwrap()).unwrap();
    assert!((next.guard)());
    tmp.1
        .write("cookies.json", json!({"changed":true}))
        .unwrap();
    assert!(!(next.guard)());
    assert!(!(context.guard)());
}

#[test]
fn checkpoint_cas_source_and_admission_fences_refuse_stale_writes() {
    let (tmp, cfg) = fixture("bili-notice-save-fences");
    let mut inputs = Inputs::default();
    inputs.refresh(&tmp.1).unwrap();
    let revisions = inputs.revisions.unwrap();
    let make_guard = || account::WriterGuard::capture(&tmp.1, &cfg).unwrap();
    let revision = state::save(&tmp.1, None, 777, Vec::new(), revisions, make_guard()).unwrap();
    assert_eq!(
        state::save(&tmp.1, None, 777, Vec::new(), revisions, make_guard())
            .unwrap_err()
            .kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(
        state::save(
            &tmp.1,
            Some(revision),
            777,
            Vec::new(),
            revisions,
            make_guard().with_admission(Arc::new(|| false))
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::WouldBlock
    );
    tmp.1.write(INPUT_NAMES[1], json!({"revision":1})).unwrap();
    assert_eq!(
        state::save(
            &tmp.1,
            Some(revision),
            777,
            Vec::new(),
            revisions,
            make_guard()
        )
        .unwrap_err()
        .kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(tmp.1.revision(state::RECORD).unwrap(), Some(revision));
}

#[test]
fn checkpoint_rejects_foreign_quota_keys_duplicates_and_unbounded_marks() {
    let mut record = state::Record {
        room_id: 777,
        ..Default::default()
    };
    let mark = IncidentMark {
        key: "stream.live:youtube:UCa".into(),
        notified_at: 1,
        resolved_at: None,
    };
    record.marks = vec![mark.clone()];
    record.validate().unwrap();
    record.marks.push(mark.clone());
    assert!(record.validate().is_err());
    record.marks = (0..=MAX_WATCH_MARKS)
        .map(|index| IncidentMark {
            key: format!("stream.live:youtube:UC{index}"),
            ..mark.clone()
        })
        .collect();
    assert!(record.validate().is_err());
    for key in [
        "group.stream.live:configured:A:1",
        "cluster.node_down:a",
        "stream.live:manual:x",
    ] {
        record.marks = vec![IncidentMark {
            key: key.into(),
            ..mark.clone()
        }];
        assert!(record.validate().is_err());
    }
}

#[tokio::test]
async fn cached_observation_posts_one_notice_while_qq_caption_is_blocked() {
    use crate::notify::llm::{comment, complete, ReplyPlan, Route};
    use axum::{extract::State, routing::post, Router};
    use std::sync::{atomic::AtomicUsize, Mutex};
    use std::time::Duration;
    use tokio::sync::Notify;
    use tracing::instrument::WithSubscriber;

    #[derive(Clone, Default)]
    struct Wire {
        sends: Arc<Mutex<Vec<String>>>,
        models: Arc<AtomicUsize>,
        arrived: Arc<Notify>,
        release: Arc<Notify>,
    }
    async fn send(State(wire): State<Wire>, body: String) -> String {
        wire.sends.lock().unwrap().push(body);
        json!({"code":0,"data":{"mode_info":{"extra":"{\"id_str\":\"notice-wire\"}"}}}).to_string()
    }
    async fn model(State(wire): State<Wire>) -> String {
        wire.models.fetch_add(1, Ordering::Relaxed);
        wire.arrived.notify_one();
        wire.release.notified().await;
        json!({"choices":[{"message":{"content":"今天也来看看"}}]}).to_string()
    }
    crate::install_crypto_provider();
    let wire = Wire::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new()
        .route("/send", post(send))
        .route("/v1/chat/completions", post(model))
        .with_state(wire.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let plan = ReplyPlan {
        reply: vec![Route::new(
            &crate::notify::config::Provider::default(),
            crate::notify::store::LlmProvider {
                base_url: format!("{base}/v1"),
                api_key: "fixture".to_string().into(),
                ..Default::default()
            },
            crate::notify::config::LlmModel {
                id: "test-model".into(),
                ..Default::default()
            },
        )],
        vision: None,
    };
    let caption = tokio::spawn(async move {
        let brief = comment::Brief {
            name: "QQ fixture",
            is_premiere: false,
            aliases: &[],
            title: Some("captions wait"),
            platforms: &[],
            recent: &[],
            collabs: None,
            start: None,
            cover: None,
        };
        comment::live(
            &complete::client(),
            "test persona",
            &plan,
            None,
            &brief,
            &Default::default(),
            tokio::time::Instant::now() + Duration::from_secs(10),
        )
        .await
    });
    tokio::time::timeout(Duration::from_secs(2), wire.arrived.notified())
        .await
        .unwrap();
    assert!(!caption.is_finished());

    let (tmp, cfg) = fixture("bili-notice-wire");
    tmp.1
        .write("config.json", serde_json::to_value(cfg.as_ref()).unwrap())
        .unwrap();
    let mut watched = Watched::default();
    let now = crate::storage::now();
    let dispatch = {
        let _twitch = crate::plugins::twitch_live::WatchTestGuard::acquire();
        let _niconico = crate::plugins::niconico_live::WatchTestGuard::acquire();
        let mut index = WatchIndex::default();
        watched
            .refresh(cfg.clone(), tmp.1.clone(), &mut index, now)
            .unwrap();
        watched
            .episodes
            .ledger
            .record_notified("stream.live:youtube:UCa", now - 300);
        let mut observed = seen(
            "youtube",
            "YouTube Twitch https://example.invalid/link 新赛季开幕",
        );
        observed[0].start_actual = Some(crate::notify::live_events::rfc3339(now));
        observed[0].is_premiere = true;
        index.publish_rows(now, observed);
        watched
            .refresh(cfg.clone(), tmp.1.clone(), &mut index, now)
            .unwrap();
        watched
            .dispatch(now)
            .expect("watched source starts one send")
    };
    let request = transport::TestRequest {
        store: tmp.1.clone(),
        cfg: cfg.as_ref().clone(),
        url: format!("{base}/send"),
    };
    let (subscriber, logs) = crate::logging::test_capture::subscriber(tracing::Level::INFO);
    let done = tokio::time::timeout(
        Duration::from_secs(3),
        transport::TEST_REQUEST.scope(request, dispatch.send()),
    )
    .with_subscriber(subscriber)
    .await
    .unwrap();
    assert!(done.attempted);
    let output = logs.text();
    assert!(
        output.contains("[notify] [watch-notices] B站开播弹幕 A，接口已接受，回显待确认"),
        "{output}"
    );
    assert!(!output.contains("新赛季开幕"));
    assert!(!output.contains("notice-wire"));
    watched.complete(done);
    assert!(!caption.is_finished(), "Bili send cannot await QQ caption");
    assert_eq!(
        wire.models.load(Ordering::Relaxed),
        1,
        "only the unrelated QQ caption calls the model"
    );
    {
        let sends = wire.sends.lock().unwrap();
        assert_eq!(sends.len(), 1);
        let form: HashMap<String, String> = serde_urlencoded::from_str(&sends[0]).unwrap();
        assert_eq!(form["msg"], "A(YT)首映：YT TW 新赛季开幕");
        assert!(text::units(&form["msg"]) <= text::UNKNOWN_LENGTH);
        assert_eq!(form["roomid"], "777");
        assert!(!form.contains_key("dm_type"));
    }
    assert_eq!(watched.episodes.ledger.incidents.len(), 2);
    wire.release.notify_one();
    assert!(caption.await.unwrap().is_ok());
    server.abort();
}
