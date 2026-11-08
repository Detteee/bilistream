use super::*;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Mutex,
};
use std::time::Duration;

#[test]
fn actual_channel_writer_waits_for_candidate_then_retires_following_step() {
    let temporary = Temp::new();
    let store = temporary.open();
    store
        .write("channels.json", serde_json::json!({"channels":[]}))
        .unwrap();
    let revision = store.revision("channels.json").unwrap();
    let mut held = draft("channel-publication-barrier", "testgame 第一项");
    held.evidence = vec![evidence("e1", "channel-publication-source")];
    held.evidence[0].public_topic = false;
    held.candidates[0].value.audience = held.evidence[0].audience.clone();
    let mut second = held.candidates[0].clone();
    second.value.predicate = "second".into();
    second.value.text = "testgame 第二项".into();
    held.candidates.push(second);
    let frozen = freeze(&store, held).unwrap();
    let current = frozen.draft.guard.clone();
    let (start, begin) = mpsc::channel();
    let (entered, started) = mpsc::channel();
    let (complete, done) = mpsc::channel();
    let updating = Arc::clone(&store);
    let writer = std::thread::spawn(move || {
        begin.recv_timeout(Duration::from_secs(5)).unwrap();
        entered.send(()).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let channels = serde_json::from_value(serde_json::json!({"channels":[{
            "name":"紡木こかげ","aliases":["小猪"],"platforms":{"youtube":"UCW5uhrG1eCBYditmhL0Ykjw","twitch":null,"niconico":null},"riot_puuid":null
        }]})).unwrap();
        let result = runtime.block_on(crate::config::replace_channels_for_test(updating, channels));
        complete.send(result).unwrap();
    });
    let done = Arc::new(Mutex::new(done));
    let finished = Arc::clone(&done);
    storage::AFTER_STEP_TEST.with_borrow_mut(|hook| {
        *hook = Some(Box::new(move || {
            finished
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(5))
                .unwrap()
                .unwrap();
            writer.join().unwrap();
        }));
    });
    let first = AtomicBool::new(true);
    let allowed = || {
        let permitted = store.revision("channels.json").unwrap() == revision;
        if first.swap(false, Ordering::AcqRel) {
            start.send(()).unwrap();
            started.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(matches!(
                done.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_millis(100)),
                Err(mpsc::RecvTimeoutError::Timeout)
            ));
            assert_eq!(store.revision("channels.json").unwrap(), revision);
        }
        permitted
    };
    let result = commit_guarded(&store, &frozen.draft.id, &current, &allowed).unwrap();
    assert_eq!(
        result.results,
        vec![
            StepResult::Applied { revision: 1 },
            StepResult::Rejected {
                reason: "authorization_changed".into()
            }
        ]
    );
    assert_eq!(list(&store, 20).unwrap().len(), 1);
    assert_ne!(store.revision("channels.json").unwrap(), revision);
    validate_replica(&knowledge::open(&store).unwrap()).unwrap();
}
