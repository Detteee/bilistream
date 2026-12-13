use super::*;

const GROUP: &str = "group-notice-1";
const SECOND_GROUP: &str = "group-notice-2";
const KEY: &str = "group.stream.live:configured:主频道:1";
const SECOND_KEY: &str = "group.stream.live:configured:主频道:2";

async fn setup(mock: &MockQq, groups: &[&str]) -> (Temp, Worker) {
    crate::install_crypto_provider();
    let (temp, store) = store();
    configure(&store, mock, OPENID);
    store
        .write(
            "channels.json",
            json!({"channels": [{
                "name": "主频道", "aliases": [], "platforms": {"youtube": "UCgroup-notice"}
            }]}),
        )
        .unwrap();
    for group in groups {
        crate::notify::groups::discovered(&store, group, 10, "solo").unwrap();
    }
    let roster = crate::notify::groups::load(&store).unwrap();
    let enabled: Vec<_> = roster
        .groups
        .iter()
        .map(|group| (group.local_id, true))
        .collect();
    crate::notify::groups::save_enabled(&store, roster.revision, &enabled, "solo", 20).unwrap();
    let (mut config, revision) = store::load_config(&store).unwrap();
    config.group_watch.enabled = true;
    config.group_watch.channels = vec![crate::notify::config::WatchChannel::Configured {
        name: "主频道".into(),
    }];
    config.watch = config.group_watch.clone();
    store::save_config(&store, &config, revision).unwrap();
    let mut worker = ready_worker(&store, "solo").await;
    worker.apply_digest(&single_node(), false, now_secs());
    (temp, worker)
}

fn observation() -> [live::LiveObservation; 1] {
    [live::LiveObservation {
        platform: "youtube".into(),
        channel_id: "UCgroup-notice".into(),
        channel_name: "主频道".into(),
        title: Some("群通知送达回归".into()),
        thumbnail: None,
        start_actual: Some("2020-01-02T04:05:00Z".into()),
        is_premiere: false,
    }]
}

pub(super) async fn finish(worker: &mut Worker) {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            worker.drain_group_deliveries();
            if !worker.group_notices.is_running() {
                worker.drain_group_deliveries();
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("group delivery must settle");
}

#[tokio::test]
async fn relay_transition_keeps_its_delivery_policy_when_group_burst_is_full() {
    let mock = MockQq::start().await;
    let (_temp, mut worker) = setup(&mock, &[GROUP]).await;
    let now = now_secs();
    for _ in 0..crate::notify::ledger::ACTIVE_PER_MINUTE {
        worker.ledger.record_active(now);
    }
    worker.active_messages.reconcile(&mut worker.ledger);
    worker.on_live_signal(
        crate::notify::live_events::LiveSignal::Source(crate::notify::live_events::LiveSource {
            stream_key: "youtube:current-broadcast".into(),
            platform: "YouTube".into(),
            channel: "主频道".into(),
            title: "开始转播".into(),
        }),
        now,
    );
    worker.deliver_live(now).await;
    worker.drain_group_deliveries();
    assert_eq!(mock.messages().len(), 1);
    assert_eq!(worker.ledger.active_today(now), 11);
    assert_eq!(
        worker.ledger.live.delivery[&crate::notify::live_events::LiveEventKey::start()].state,
        crate::notify::live_events::DeliveryState::Delivered
    );
}

#[tokio::test]
async fn group_notice_is_only_marked_after_qq_acknowledges() {
    let mock = MockQq::start().await;
    let (_temp, mut worker) = setup(&mock, &[GROUP]).await;
    let gate = mock.hold_next_message();
    let now = now_secs();
    worker.channel_live(now, &observation());
    tokio::time::timeout(Duration::from_secs(3), gate.entered.notified())
        .await
        .unwrap();
    assert!(
        worker.ledger.mark(KEY).is_none(),
        "an in-flight request is not delivery"
    );
    worker.channel_live(now + 15, &observation());
    assert_eq!(mock.messages().len(), 1);
    gate.release.notify_one();
    finish(&mut worker).await;
    assert!(live::session_open(&worker.ledger, KEY));
    let delivered_at = worker.ledger.mark(KEY).unwrap().notified_at;
    assert!((now..=now_secs()).contains(&delivered_at));
    worker.channel_live(now + 30, &observation());
    assert!(!worker.group_notices.is_running());
    assert_eq!(mock.messages().len(), 1);
    assert_eq!(worker.ledger.active_today(now), 1);
}

#[tokio::test]
async fn delayed_group_ack_does_not_claim_a_newer_youtube_opening() {
    let mock = MockQq::start().await;
    let (_temp, mut worker) = setup(&mock, &[GROUP]).await;
    let now = now_secs();
    let first = now - 30;
    let mut seen = observation();
    worker.channel_live(first, &seen);
    finish(&mut worker).await;
    assert_eq!(mock.messages().len(), 1);
    seen[0].start_actual = Some(crate::notify::live_events::rfc3339(now));
    worker.channel_live(now, &seen);
    finish(&mut worker).await;
    assert_eq!(mock.messages().len(), 2);
    assert!(live::session_open(&worker.ledger, KEY));
    worker.channel_live(now + 30, &seen);
    finish(&mut worker).await;
    assert_eq!(mock.messages().len(), 2);
}

#[tokio::test]
async fn confirmed_youtube_restart_reopens_group_notice_while_twitch_is_still_live() {
    let mock = MockQq::start().await;
    let (_temp, mut worker) = setup(&mock, &[GROUP]).await;
    worker
        .store
        .write(
            "channels.json",
            json!({"channels": [{
                "name": "主频道", "aliases": [],
                "platforms": {"youtube": "UCgroup-notice", "twitch": "still-live"}
            }]}),
        )
        .unwrap();

    let now = now_secs();
    let previous = now.saturating_sub(300);
    worker.ledger.record_notified(KEY, previous);
    let mut seen = observation().to_vec();
    seen[0].start_actual = Some(
        chrono::DateTime::from_timestamp(now.saturating_sub(30) as i64, 0)
            .unwrap()
            .to_rfc3339(),
    );
    seen.push(live::LiveObservation {
        platform: "twitch".into(),
        channel_id: "still-live".into(),
        channel_name: "主频道".into(),
        title: Some("Twitch session still live".into()),
        thumbnail: None,
        start_actual: None,
        is_premiere: false,
    });

    worker.channel_live(now, &seen);
    finish(&mut worker).await;

    assert_eq!(mock.messages().len(), 1);
    let mark = worker.ledger.mark(KEY).unwrap();
    assert!(mark.notified_at > previous);
    assert!(live::session_open(&worker.ledger, KEY));
    worker.channel_live(now + 30, &seen);
    finish(&mut worker).await;
    assert_eq!(mock.messages().len(), 1);
}

#[tokio::test]
async fn failed_group_retries_even_after_private_delivery_succeeds() {
    let mock = MockQq::start().await;
    mock.script(std::iter::repeat_n((503, json!({})), 3));
    let (_temp, mut worker) = setup(&mock, &[GROUP]).await;
    let now = now_secs();
    worker.channel_live(now, &observation());
    finish(&mut worker).await;
    assert_eq!(mock.messages().len(), 3);
    assert_eq!(worker.ledger.active_today(now), 3);
    assert!(worker.ledger.mark(KEY).is_none());
    worker.channel_live(now + 1, &observation());
    assert!(
        !worker.group_notices.is_running(),
        "failed batches have a retry floor"
    );

    worker.deliver(now + 11, &single_node()).await;
    assert!(live::session_open(
        &worker.ledger,
        "stream.live:configured:主频道"
    ));
    assert!(worker.ledger.mark(KEY).is_none());
    assert_eq!(mock.messages().last().unwrap().0, OPENID);

    worker.channel_live(now + 15, &observation());
    finish(&mut worker).await;
    assert!(live::session_open(&worker.ledger, KEY));
    worker.channel_live(now + 30, &observation());
    assert!(!worker.group_notices.is_running());
    assert_eq!(mock.messages().len(), 5);
    assert_eq!(mock.messages().last().unwrap().0, GROUP);
}

#[tokio::test]
async fn group_success_is_recorded_while_another_group_waits_and_only_failures_retry() {
    let mock = MockQq::start().await;
    mock.script([
        (200, json!({"id": "first-group"})),
        (400, json!({"code": 40034101})),
    ]);
    let (_temp, mut worker) = setup(&mock, &[GROUP, SECOND_GROUP]).await;
    let first = mock.hold_next_message();
    let now = now_secs();
    worker.channel_live(now, &observation());
    tokio::time::timeout(Duration::from_secs(3), first.entered.notified())
        .await
        .unwrap();
    let delivered_group = mock.messages()[0].0.clone();
    let (delivered_key, waiting_key, waiting_group) = if delivered_group == GROUP {
        (KEY, SECOND_KEY, SECOND_GROUP)
    } else {
        assert_eq!(delivered_group, SECOND_GROUP);
        (SECOND_KEY, KEY, GROUP)
    };
    let second = mock.hold_next_message();
    first.release.notify_one();
    tokio::time::timeout(Duration::from_secs(3), second.entered.notified())
        .await
        .unwrap();
    let delivered = tokio::time::timeout(Duration::from_secs(3), worker.group_notices.recv())
        .await
        .unwrap()
        .unwrap();
    worker.apply_group_delivery(delivered);
    assert!(live::session_open(&worker.ledger, delivered_key));
    assert!(worker.ledger.mark(waiting_key).is_none());
    worker.channel_live(now + 15, &observation());
    assert_eq!(mock.messages().len(), 2);
    second.release.notify_one();
    finish(&mut worker).await;
    assert!(worker.ledger.mark(waiting_key).is_none());

    worker.channel_live(now + 30, &observation());
    finish(&mut worker).await;
    assert!(live::session_open(&worker.ledger, waiting_key));
    let messages = mock.messages();
    assert_eq!(
        messages
            .iter()
            .map(|(group, _)| group.as_str())
            .collect::<Vec<_>>(),
        [delivered_group.as_str(), waiting_group, waiting_group]
    );
    assert_eq!(
        worker
            .ledger
            .incidents
            .iter()
            .filter(|mark| mark.key.starts_with("group."))
            .count(),
        2
    );
}

#[tokio::test]
async fn group_notice_without_a_sender_keeps_its_quota_and_retries() {
    let mock = MockQq::start().await;
    let (_temp, mut worker) = setup(&mock, &[GROUP]).await;
    let now = now_secs();
    let permit = worker.owner_permit.take().unwrap();
    worker.channel_live(now, &observation());
    assert_eq!(worker.ledger.active_today(now), 0);
    assert!(worker.ledger.mark(KEY).is_none());
    assert!(!worker.group_notices.is_running());
    worker.owner_permit = Some(permit);
    worker.channel_live(now, &observation());
    finish(&mut worker).await;
    assert!(live::session_open(&worker.ledger, KEY));
    assert_eq!(mock.messages().len(), 1);
}

#[tokio::test]
async fn group_notice_revoked_before_dispatch_retries_under_a_new_permit() {
    let mock = MockQq::start().await;
    let (_temp, mut worker) = setup(&mock, &[GROUP]).await;
    let now = now_secs();
    worker.channel_live(now, &observation());
    worker.owner_permit.as_ref().unwrap().revoke();
    finish(&mut worker).await;
    assert!(worker.ledger.mark(KEY).is_none());
    assert!(mock.messages().is_empty());

    worker.apply_digest(&single_node(), false, now + 15);
    worker.channel_live(now + 15, &observation());
    finish(&mut worker).await;
    assert!(live::session_open(&worker.ledger, KEY));
    assert_eq!(mock.messages().len(), 1);
}

#[tokio::test]
async fn group_token_failure_never_marks_an_episode_delivered() {
    let mock = MockQq::start().await;
    mock.state.lock().unwrap().token_reply = Some((503, json!({})));
    let (_temp, mut worker) = setup(&mock, &[GROUP]).await;
    worker.channel_live(now_secs(), &observation());
    finish(&mut worker).await;
    assert!(worker.ledger.mark(KEY).is_none());
    assert!(mock.messages().is_empty());
    assert!(mock.state.lock().unwrap().token_calls > 0);
    assert_eq!(worker.ledger.active_today(now_secs()), 0);
}

#[tokio::test]
async fn repeated_token_failure_preserves_admission_for_recovery() {
    let mock = MockQq::start().await;
    mock.state.lock().unwrap().token_reply = Some((503, json!({})));
    let (_temp, mut worker) = setup(&mock, &[GROUP, SECOND_GROUP]).await;
    let now = now_secs();
    for tick in 0..100 {
        worker.tokens = Arc::new(TokenCache::default());
        worker.channel_live(now + tick * 15, &observation());
        finish(&mut worker).await;
    }
    assert_eq!(worker.ledger.active_today(now), 0);
    assert!(mock.messages().is_empty());
    mock.state.lock().unwrap().token_reply = None;
    worker.tokens = Arc::new(TokenCache::default());
    worker.channel_live(now + 1500, &observation());
    finish(&mut worker).await;
    assert_eq!(mock.messages().len(), 2);
    assert!(live::session_open(&worker.ledger, KEY));
    assert!(live::session_open(&worker.ledger, SECOND_KEY));
    assert_eq!(worker.ledger.active_today(now), 2);
}

#[tokio::test]
async fn group_delivery_after_retirement_still_prevents_a_duplicate_notice() {
    let mock = MockQq::start().await;
    let (_temp, mut worker) = setup(&mock, &[GROUP]).await;
    let gate = mock.hold_next_message();
    let now = now_secs();
    worker.channel_live(now, &observation());
    tokio::time::timeout(Duration::from_secs(3), gate.entered.notified())
        .await
        .unwrap();
    worker.owner_permit.as_ref().unwrap().revoke();
    gate.release.notify_one();
    finish(&mut worker).await;
    assert!(live::session_open(&worker.ledger, KEY));
    worker.apply_digest(&single_node(), false, now + 15);
    worker.channel_live(now + 15, &observation());
    assert!(!worker.group_notices.is_running());
    assert_eq!(mock.messages().len(), 1);

    let mut successor = ready_worker(&worker.store, "solo").await;
    let mut digest = single_node();
    digest.peer_ledgers.push(worker.ledger.clone());
    successor.apply_digest(&digest, false, now + 15);
    successor.channel_live(now + 15, &observation());
    assert!(!successor.group_notices.is_running());
    assert_eq!(mock.messages().len(), 1);
}
