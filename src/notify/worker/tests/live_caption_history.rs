//! Actual group notice/caption delivery must feed the next assistant request.

use super::*;
use crate::notify::llm::room::{LogLine, TranscriptBudget};

fn configure_captions(store: &Store, grace: u64) {
    store
        .write(
            "channels.json",
            json!({"channels": [{
                "name": "主频道", "aliases": [], "platforms": {"twitch": "caption_channel"}
            }]}),
        )
        .unwrap();
    let (mut cfg, revision) = store::load_config(store).unwrap();
    cfg.group_watch.enabled = true;
    cfg.group_watch.channels = vec![crate::notify::config::WatchChannel::Configured {
        name: "主频道".into(),
    }];
    cfg.llm.comment_live = true;
    cfg.llm.comment_grace_secs = grace;
    store::save_config(store, &cfg, revision).unwrap();
}

fn live() -> [crate::notify::live::LiveObservation; 1] {
    [crate::notify::live::LiveObservation {
        platform: "twitch".into(),
        channel_id: "caption_channel".into(),
        channel_name: "主频道".into(),
        title: Some("五个人一起做企划".into()),
        thumbnail: None,
        start_actual: None,
        is_premiere: false,
    }]
}

fn transcript(worker: &Worker, group: &str) -> Vec<LogLine> {
    worker
        .participation
        .lock()
        .unwrap()
        .transcript(group, "", now_secs(), TranscriptBudget::default())
        .said
        .into_iter()
        .map(|said| said.line)
        .collect()
}

async fn wait_notices(worker: &Worker, group: &str, count: usize) -> Vec<LogLine> {
    for _ in 0..400 {
        let lines = transcript(worker, group);
        if lines.len() >= count {
            return lines;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    panic!(
        "expected {count} notice rows, got {:?}",
        transcript(worker, group)
    );
}

#[tokio::test]
async fn delayed_caption_enters_the_next_reply_at_its_delivery_time_without_reply_debits() {
    let mock = MockQq::start().await;
    let relay = Relay::with_delay(
        [
            (200, answer("五个人一起上，这回是认真做企划了")),
            (200, answer("是说刚才那场五人企划")),
        ],
        Duration::from_millis(30),
    )
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_captions(&store, 0);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;

    let tick_at = now - 120;
    let before_send = now_secs();
    worker.channel_live(tick_at, &live());
    let lines = wait_notices(&worker, GROUP, 2).await;
    let messages = mock.messages();
    assert_eq!(messages.len(), 2);
    assert_eq!(relay.calls(), 1, "one caption render for the episode");
    let notice = messages[0].1["content"].as_str().unwrap();
    let caption = messages[1].1["content"].as_str().unwrap();
    assert!(notice.starts_with("🟢 主频道 开播了\n"), "{notice}");
    assert!(
        !notice.contains(caption),
        "the caption really missed its card"
    );
    assert_eq!(
        lines[1].text, caption,
        "record the actual delivered content"
    );
    assert_ne!(lines[0].msg_id, lines[1].msg_id);
    assert!(lines.iter().all(|line| line.notice));
    assert!(lines
        .iter()
        .all(|line| { line.at >= before_send && line.at <= now_secs() && line.at > tick_at }));
    let snapshot = worker
        .participation
        .lock()
        .unwrap()
        .judge_snapshot(GROUP, now_secs());
    assert!(
        snapshot.ours.is_none(),
        "notices are not conversational replies"
    );
    let book = worker.participation.lock().unwrap().snapshot(now_secs());
    assert_eq!(book.groups[0].metrics.replies, 0);
    assert_eq!(
        worker
            .participation
            .lock()
            .unwrap()
            .control(GROUP, now_secs())
            .fatigue,
        0.0
    );
    assert!(worker
        .llm_tasks
        .lock()
        .unwrap()
        .values()
        .all(|budget| budget.control(now_secs()).is_empty()));

    worker
        .handle_gateway_event(at(
            "<@!BOTID> 刚才为什么这么说",
            "caption-followup",
            now_secs(),
        ))
        .await;
    assert_eq!(wait_messages(&mock, 3).await.len(), 3);
    let requests = relay.requests();
    assert_eq!(requests.len(), 2);
    let reference = reference_message(&requests[1].1);
    assert!(reference.contains("【群聊记录】"), "{reference}");
    assert!(
        reference.contains("你（开播通知）: 🟢 主频道 开播了"),
        "{reference}"
    );
    assert_eq!(reference.matches(caption).count(), 1, "{reference}");
}

#[tokio::test]
async fn a_pending_caption_does_not_block_another_channels_opening() {
    let mock = MockQq::start().await;
    let relay = Relay::with_delay(
        [(200, answer("第一场附句")), (200, answer("第二场附句"))],
        Duration::from_millis(500),
    )
    .await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_captions(&store, 0);
    store
        .write(
            "channels.json",
            json!({"channels":[
                {"name":"主频道", "aliases":[], "platforms":{"twitch":"caption_channel"}},
                {"name":"第二频道", "aliases":[], "platforms":{"twitch":"second_channel"}}
            ]}),
        )
        .unwrap();
    let (mut cfg, revision) = store::load_config(&store).unwrap();
    cfg.group_watch
        .channels
        .push(crate::notify::config::WatchChannel::Configured {
            name: "第二频道".into(),
        });
    store::save_config(&store, &cfg, revision).unwrap();
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker.channel_live(now, &live());
    wait_notices(&worker, GROUP, 1).await;
    let mut second = live()[0].clone();
    second.channel_id = "second_channel".into();
    second.channel_name = "第二频道".into();
    worker.channel_live(now + 1, &[live()[0].clone(), second]);
    let lines = wait_notices(&worker, GROUP, 2).await;
    assert!(lines[0].text.contains("主频道 开播了"));
    assert!(lines[1].text.contains("第二频道 开播了"), "{:?}", lines[1]);
    assert_eq!(mock.messages().len(), 2);
}

#[tokio::test]
async fn each_group_remembers_only_the_card_and_caption_it_actually_received() {
    const SECOND: &str = "caption-group-2";
    const THIRD: &str = "caption-group-3";
    let mock = MockQq::start().await;
    mock.script_for(
        GROUP,
        [
            (200, json!({"id": "card-1"})),
            (400, json!({"code": 40034101})),
        ],
    );
    mock.script_for(
        SECOND,
        [
            (200, json!({"id": "card-2"})),
            (200, json!({"id": "caption-2"})),
        ],
    );
    mock.script_for(THIRD, [(400, json!({"code": 40034101}))]);
    let relay = Relay::start([(200, answer("五个人一起上，这回是认真做企划了"))]).await;
    let caption = relay.hold_next();
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_captions(&store, 0);
    tick_the_assistant(&store);
    for group in [SECOND, THIRD] {
        crate::notify::groups::discovered(&store, group, 30, "solo").unwrap();
    }
    let revision = crate::notify::groups::load(&store).unwrap().revision;
    crate::notify::groups::save_enabled(&store, revision, &[(2, true), (3, true)], "solo", 40)
        .unwrap();
    let (mut worker, now) = worker_with(&store).await;
    worker.channel_live(now, &live());
    wait_notices(&worker, GROUP, 1).await;
    wait_notices(&worker, SECOND, 1).await;
    wait_messages(&mock, 3).await;
    assert_eq!(mock.messages().len(), 3);
    assert!(transcript(&worker, THIRD).is_empty());
    caption.release.notify_one();
    super::super::group_notices::finish(&mut worker).await;
    let second = wait_notices(&worker, SECOND, 2).await;
    let messages = mock.messages();
    assert_eq!(messages.len(), 5);
    for (target, expected) in [(GROUP, 2), (SECOND, 2), (THIRD, 1)] {
        let sent: Vec<_> = messages
            .iter()
            .filter(|(group, _)| group == target)
            .collect();
        assert_eq!(sent.len(), expected);
        assert!(sent[0].1["content"]
            .as_str()
            .unwrap()
            .starts_with("🟢 主频道 开播了\n"));
        if target == SECOND {
            assert_eq!(second[1].text, sent[1].1["content"]);
        }
    }
    assert_eq!(transcript(&worker, GROUP).len(), 1);
    assert!(transcript(&worker, THIRD).is_empty());
    assert_eq!(relay.calls(), 1, "fan-out shares one rendered caption");
}

#[tokio::test]
async fn an_inline_caption_is_recorded_once_as_part_of_its_notice() {
    let mock = MockQq::start().await;
    let caption = "五个人一起上，这回是认真做企划了";
    let relay = Relay::start([(200, answer(caption))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_captions(&store, 10);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    worker.channel_live(now, &live());
    let lines = wait_notices(&worker, GROUP, 1).await;
    assert_eq!(lines.len(), 1);
    assert!(lines[0].notice);
    assert_eq!(lines[0].text.matches(caption).count(), 1);
    let messages = mock.messages();
    assert_eq!(messages.len(), 1);
    assert!(messages[0].1["content"]
        .as_str()
        .unwrap()
        .ends_with(caption));
    assert_eq!(relay.calls(), 1);
}

#[tokio::test]
async fn rejected_title_comment_leaves_the_original_notice_and_history_intact() {
    let title = "【LoL】心に皇帝を宿す #LTK 【空澄セナ/ぶいすぽっ！】";
    let caption = "LTK 这几位又凑一起了，标题那句“把皇帝宿在心里”还挺中二的";
    let mock = MockQq::start().await;
    let relay = Relay::start([(200, answer(caption))]).await;
    let (_temp, store) = store();
    configure(&store, &mock, OPENID);
    configure_assistant(&store, &relay, true);
    configure_captions(&store, 10);
    tick_the_assistant(&store);
    let (mut worker, now) = worker_with(&store).await;
    let mut event = live();
    event[0].title = Some(title.into());
    worker.channel_live(now, &event);

    let lines = wait_notices(&worker, GROUP, 1).await;
    let messages = mock.messages();
    assert_eq!(messages.len(), 1);
    let notice = messages[0].1["content"].as_str().unwrap();
    assert!(notice.starts_with("🟢 主频道 开播了\n"), "{notice}");
    assert!(notice.contains(title), "{notice}");
    assert!(!notice.contains(caption), "{notice}");
    assert!(!notice.contains(crate::notify::llm::prompt::CAPTION_SKIP));
    assert_eq!(lines.len(), 1);
    assert!(lines[0].notice);
    assert_eq!(lines[0].text, notice.replace('\n', " "));
    assert_eq!(relay.calls(), 1);
}

#[test]
fn retiring_during_a_card_or_caption_send_does_not_record_or_rearm_its_completion() {
    let (dispatch, logs) = crate::logging::test_capture::subscriber(tracing::Level::INFO);
    tracing::dispatcher::with_default(&dispatch, || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                for admitted in [1, 2] {
                    let before = logs.text().len();
                    let seen = Arc::new(AtomicUsize::new(0));
                    let ready = Arc::new(tokio::sync::Notify::new());
                    let release = Arc::new(tokio::sync::Notify::new());
                    let app = Router::new().route(
                        "/v2/groups/{id}/messages",
                        post({
                            let seen = Arc::clone(&seen);
                            let ready = Arc::clone(&ready);
                            let release = Arc::clone(&release);
                            move || {
                                let seen = Arc::clone(&seen);
                                let ready = Arc::clone(&ready);
                                let release = Arc::clone(&release);
                                async move {
                                    let number = seen.fetch_add(1, Ordering::SeqCst) + 1;
                                    if number == admitted {
                                        ready.notify_one();
                                        release.notified().await;
                                    }
                                    axum::Json(json!({"id": format!("sent-{number}")}))
                                }
                            }
                        }),
                    );
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                    let base = format!("http://{}", listener.local_addr().unwrap());
                    let server =
                        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
                    let mock = MockQq::start().await;
                    let relay = Relay::with_delay(
                        [(200, answer("五个人一起上，这回是认真做企划了"))],
                        Duration::from_millis(30),
                    )
                    .await;
                    let (_temp, store) = store();
                    configure(&store, &mock, OPENID);
                    configure_assistant(&store, &relay, true);
                    configure_captions(&store, 0);
                    let (mut cfg, revision) = store::load_config(&store).unwrap();
                    cfg.qq.api_base = base;
                    store::save_config(&store, &cfg, revision).unwrap();
                    tick_the_assistant(&store);
                    let (mut worker, now) = worker_with(&store).await;
                    worker.channel_live(now, &live());
                    tokio::time::timeout(Duration::from_secs(3), ready.notified())
                        .await
                        .expect("the selected send must reach the response barrier");
                    let sender = worker.group_sender().unwrap();
                    worker.apply_digest(&single_node(), true, now_secs());
                    assert!(!sender.is_current());
                    release.notify_one();
                    let delivered = if admitted == 1 {
                        "QQ 群开播通知已送达"
                    } else {
                        "QQ 群开播评论已送达"
                    };
                    // The success log follows the recording callback, so this
                    // observes completion rather than assuming a sleep is enough.
                    tokio::time::timeout(Duration::from_secs(3), async {
                        while !logs.text()[before..].contains(delivered) {
                            tokio::task::yield_now().await;
                        }
                    })
                    .await
                    .expect("the released success must pass the recording boundary");
                    assert_eq!(transcript(&worker, GROUP).len(), admitted - 1);
                    assert!(worker
                        .participation
                        .lock()
                        .unwrap()
                        .snapshot(now_secs())
                        .groups
                        .iter()
                        .all(|group| !group.post_bot_next && group.post_bot_armed_at == 0));
                    assert_eq!(seen.load(Ordering::SeqCst), admitted);
                    server.abort();
                }
            });
    });
}
