use super::*;
use crate::danmaku_bot::{account::WriterGuard, policy as bili_policy, sync as bili_sync};
use crate::notify::config::{AssistantMode, KnowledgeReply, KnowledgeSource};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Mutex,
};
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
enum PolicyWrite {
    Save,
    PeerCopy,
    Migration,
}

fn configured_policy() -> bili_policy::Policy {
    bili_policy::Policy {
        mode: Some(AssistantMode::Learn),
        knowledge_docs: std::collections::BTreeMap::from([(
            "curated_document".into(),
            KnowledgeSource {
                reply: KnowledgeReply::Always,
                caption: false,
            },
        )]),
        ..Default::default()
    }
}

fn local_batch(store: &Store) -> BatchDraft {
    let mut held = draft("bili_policy_barrier", "testgame 第一项");
    held.guard.domain = Domain::BiliRoom { room_id: 77 };
    held.guard.source = Origin::BiliRoom {
        room_id: 77,
        binding: "bili_source_binding".into(),
    };
    held.guard.permission_generation = format!(
        "comparison1:{}:{}",
        "a".repeat(64),
        knowledge::replication::documents_stamp(store).unwrap()
    );
    held.evidence = vec![evidence("e1", "bili-grant-window")];
    held.evidence[0].audience = Audience::Community {
        domain: held.guard.domain.clone(),
    };
    held.evidence[0].source = Source::Message {
        origin: held.guard.source.clone(),
        generation: 1,
        message_id: "bili-grant-window".into(),
        speaker_key: None,
    };
    held.candidates[0].value.audience = held.evidence[0].audience.clone();
    let mut second = held.candidates[0].clone();
    second.value.predicate = "second".into();
    second.value.text = "testgame 第二项".into();
    held.candidates.push(second);
    held
}

fn publish_policy(
    store: &Arc<Store>,
    config: &crate::config::Config,
    revision: u64,
    update: PolicyWrite,
) -> std::io::Result<()> {
    match update {
        PolicyWrite::Save => {
            let mut policy = configured_policy();
            policy.knowledge_docs.clear();
            bili_policy::save(
                store,
                revision,
                policy,
                WriterGuard::capture(store, config)?,
            )?;
        }
        PolicyWrite::PeerCopy => {
            let mut copy = bili_sync::export(store)?;
            let policy = copy.policy.as_mut().unwrap();
            policy.policy.knowledge_docs.clear();
            policy.stamp = policy.stamp.next(&config.cluster.node_id)?;
            assert!(bili_sync::accept(
                store,
                copy,
                &config.cluster.node_id,
                None
            )?);
        }
        PolicyWrite::Migration => {
            assert!(bili_policy::migrate(
                store,
                WriterGuard::capture(store, config)?
            )?);
        }
    }
    Ok(())
}

#[test]
fn actual_bili_policy_writers_serialize_with_each_learning_candidate() {
    for update in [
        PolicyWrite::Save,
        PolicyWrite::PeerCopy,
        PolicyWrite::Migration,
    ] {
        let temporary = Temp::new();
        let store = temporary.open();
        let mut config = crate::test_support::config("bili-policy-barrier", 1);
        config.cluster.enabled = false;
        config.bililive.room = 77;
        store
            .write("config.json", serde_json::to_value(&config).unwrap())
            .unwrap();
        let revision = if matches!(update, PolicyWrite::Migration) {
            store.write(bili_policy::RECORD,serde_json::json!({
                "stamp":{"sequence":1,"writer":"bili-policy-barrier"},
                "policy":{"enabled":true,"knowledge_docs":configured_policy().knowledge_docs}
            })).unwrap()
        } else {
            bili_policy::save(
                &store,
                0,
                configured_policy(),
                WriterGuard::capture(&store, &config).unwrap(),
            )
            .unwrap()
        };
        let frozen = freeze(&store, local_batch(&store)).unwrap();
        let current = frozen.draft.guard.clone();
        let (start, begin) = mpsc::channel();
        let (entered, started) = mpsc::channel();
        let (complete, done) = mpsc::channel();
        let updating = Arc::clone(&store);
        let writer = std::thread::spawn(move || {
            begin.recv_timeout(Duration::from_secs(5)).unwrap();
            entered.send(()).unwrap();
            let result = publish_policy(&updating, &config, revision, update);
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
            }))
        });
        let first = AtomicBool::new(true);
        let allowed = || {
            let permitted = store.revision(bili_policy::RECORD).unwrap() == Some(revision);
            if first.swap(false, Ordering::AcqRel) {
                start.send(()).unwrap();
                started.recv_timeout(Duration::from_secs(5)).unwrap();
                assert!(
                    matches!(
                        done.lock()
                            .unwrap()
                            .recv_timeout(Duration::from_millis(100)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ),
                    "{update:?} changed a grant during an admitted candidate transaction"
                );
                assert_eq!(store.revision(bili_policy::RECORD).unwrap(), Some(revision));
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
            ],
            "{update:?}"
        );
        assert_eq!(list(&store, 20).unwrap().len(), 1);
        assert_ne!(store.revision(bili_policy::RECORD).unwrap(), Some(revision));
        if !matches!(update, PolicyWrite::Migration) {
            assert!(bili_policy::load(&store)
                .unwrap()
                .0
                .knowledge_docs
                .is_empty());
        }
        let mut usage = result.usage;
        usage.model_attempts = 2;
        let saved = finish_usage(&store, &frozen.draft.id, usage, &|| true).unwrap();
        assert_eq!(saved.usage.model_attempts, 2);
        assert!(saved.usage_complete);
        validate_replica(&knowledge::open(&store).unwrap()).unwrap();
    }
}
