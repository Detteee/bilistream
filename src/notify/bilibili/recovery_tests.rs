use super::*;

fn guard(context: &Context) -> Guard {
    let permit = context.permit.clone();
    Arc::new(move || permit.is_current())
}

fn replace(context: &Context, config: crate::config::Config) -> Context {
    let cfg = Arc::new(config);
    let permit = context
        .permit
        .replace(
            authority::PermitIdentity::read(&context.settings).unwrap(),
            Some(Arc::clone(&cfg)),
            permit_evidence(),
        )
        .assistant();
    Context {
        permit,
        cfg,
        ..context.clone()
    }
}

async fn populated(context: &Context, checkpoint_age: u64) -> Arc<Mutex<Room>> {
    let room = Arc::new(Mutex::new(Room::default()));
    let account = account::snapshot_from(&context.store, &context.cfg)
        .unwrap()
        .unwrap();
    assert!(session::prepare(&room, context, &account, &guard(context)).await);
    let at = now();
    let saved_at = at - checkpoint_age;
    llm::memory::bilibili::mutate(
        &context.store,
        "main-learning",
        guard(context),
        move |record| {
            record.control = llm::memory::bilibili::Control {
                room_id: 42,
                at: saved_at,
                tasks: vec![saved_at],
                judge: vec![saved_at],
                ..Default::default()
            };
            Ok(())
        },
    )
    .unwrap();
    let mut held = room.lock().unwrap();
    held.baseline = true;
    held.saved_at = saved_at;
    held.restored_revision = context
        .store
        .revision(llm::memory::bilibili::RECORD)
        .unwrap();
    held.tasks.commit(saved_at);
    held.tasks.commit(at - 1);
    held.judge.commit(saved_at);
    held.judge.commit(at - 1);
    held.book.restore_control(
        &group(42),
        &crate::notify::bot_control::Social {
            mute_until: at + 180,
            last_reply_at: Some(at - 1),
            heard: vec![at - 1],
            fatigue: 2.0,
            fatigue_at: at,
            unasked_streak: 1,
            ..Default::default()
        },
        at,
    );
    llm::memory::lock(&context.memory)
        .note_asked(llm::memory::Scope::Bilibili(42), "unsaved-question");
    drop(held);
    room
}

fn source_change(context: &Context) -> crate::config::Config {
    let mut config = (*context.cfg).clone();
    config.youtube.channel_id = "synthetic-next-source".into();
    context
        .store
        .write("config.json", serde_json::to_value(&config).unwrap())
        .unwrap();
    assert!(!context.permit.is_current());
    config
}

#[tokio::test]
async fn source_renewal_preserves_unsaved_controls_and_original_wait() {
    for (checkpoint_age, wait) in [(10, 0), (45, 0), (45, 900)] {
        let model = Model::start().await;
        let (_temporary, context) = fixture(&model, AssistantMode::Learn);
        let room = populated(&context, checkpoint_age).await;
        let at = now();
        let deadline = if wait == 0 { 0 } else { at + wait };
        let pending = tokio::spawn(std::future::pending::<()>());
        let original;
        {
            let mut held = room.lock().unwrap();
            held.unknown_until = deadline;
            held.flight = Some(pending.abort_handle());
            held.consolidation = Some(pending.abort_handle());
            held.emote_job = Some(pending.abort_handle());
            original = held.control(&context.memory, at);
        }
        let old_lease =
            llm::memory::Memory::begin(&context.memory, llm::memory::Scope::Bilibili(42)).unwrap();
        let successor = replace(&context, source_change(&context));
        assert!(successor.permit.is_current());
        assert!(!context.permit.publication_current());
        assert!(context.permit.controls_continuous_with(&successor.permit));
        let account = account::snapshot_from(&context.store, &successor.cfg)
            .unwrap()
            .unwrap();
        assert!(session::prepare(&room, &successor, &account, &guard(&successor)).await);
        assert!(pending.await.unwrap_err().is_cancelled());
        assert!(!old_lease.is_current());
        {
            let held = room.lock().unwrap();
            let retained = held.control(&context.memory, now());
            assert_eq!(retained.tasks, original.tasks);
            assert_eq!(retained.judge, original.judge);
            assert_eq!(retained.asked, original.asked);
            assert_eq!(retained.social.mute_until, original.social.mute_until);
            assert_eq!(retained.social.last_reply_at, original.social.last_reply_at);
            assert_eq!(retained.social.unasked_streak, 1);
            assert!(retained.social.fatigue > 0.0);
            assert_eq!(retained.unknown_until, deadline);
            assert!(held.baseline);
            assert!(
                held.flight.is_none() && held.consolidation.is_none() && held.emote_job.is_none()
            );
        }
        room.lock().unwrap().saved_at = 0;
        assert!(checkpoint(&room, &successor, &guard(&successor), false).await);
        assert!(session::prepare(&room, &successor, &account, &guard(&successor)).await);
        let saved = llm::memory::bilibili::load(&context.store)
            .unwrap()
            .unwrap()
            .control;
        assert_eq!(saved.unknown_until, deadline);
        assert_eq!(saved.tasks, original.tasks);
        assert_eq!(saved.asked, original.asked);
        assert!(model.state.requests.lock().unwrap().is_empty());
        assert_eq!(model.state.sends.load(Ordering::Relaxed), 0);
    }
}

#[tokio::test]
async fn real_owner_account_and_process_changes_recover_from_checkpoint() {
    for change in ["owner", "revoked", "account", "restart"] {
        let model = Model::start().await;
        let (_temporary, context) = fixture(&model, AssistantMode::Learn);
        let mut room = populated(&context, 45).await;
        let saved_at = room.lock().unwrap().saved_at;
        let mut successor = context.clone();
        match change {
            "owner" => {
                successor.permit = authority::Permit::new(
                    Arc::clone(&context.store),
                    Arc::clone(&context.settings),
                    authority::PermitIdentity::read(&context.settings).unwrap(),
                    Some(Arc::clone(&context.cfg)),
                    permit_evidence(),
                )
                .assistant();
            }
            "revoked" => {
                context.permit.revoke();
                successor = replace(&context, source_change(&context));
                assert!(!context.permit.controls_continuous_with(&successor.permit));
            }
            "account" => {
                let mut config = (*context.cfg).clone();
                config.bililive.credentials.dede_user_id = "333".into();
                context
                    .store
                    .write("config.json", serde_json::to_value(&config).unwrap())
                    .unwrap();
                successor = replace(&context, config);
            }
            "restart" => room = Arc::new(Mutex::new(Room::default())),
            _ => unreachable!(),
        }
        assert!(successor.permit.is_current(), "{change}");
        let account = account::snapshot_from(&context.store, &successor.cfg)
            .unwrap()
            .unwrap();
        assert!(session::prepare(&room, &successor, &account, &guard(&successor)).await);
        assert_eq!(
            room.lock().unwrap().unknown_until,
            saved_at + 3600,
            "{change}"
        );
        assert_eq!(
            room.lock().unwrap().tasks.control(now()),
            vec![saved_at],
            "{change}"
        );
        assert!(checkpoint(&room, &successor, &guard(&successor), false).await);
        assert!(session::prepare(&room, &successor, &account, &guard(&successor)).await);
        assert_eq!(
            room.lock().unwrap().unknown_until,
            saved_at + 3600,
            "{change}"
        );
        assert!(model.state.requests.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn renewal_cancels_dispatched_learning_without_replaying_or_refunding() {
    let model = Model::start().await;
    let (temporary, context) = fixture(&model, AssistantMode::Learn);
    let (release, paused) = tokio::sync::oneshot::channel();
    *model.state.paused.lock().unwrap() = Some(paused);
    let room = Arc::new(Mutex::new(Room::default()));
    let alive = Arc::new(AtomicBool::new(true));
    TEST_CONTEXT
        .scope(context.clone(), async {
            observe(&room, &alive).await;
            maintenance(&room, &alive).await;
            model.wait_for_request().await;
        })
        .await;
    let flight = room.lock().unwrap().consolidation.clone().unwrap();
    let successor = replace(&context, source_change(&context));
    let account = account::snapshot_from(&context.store, &successor.cfg)
        .unwrap()
        .unwrap();
    assert!(session::prepare(&room, &successor, &account, &guard(&successor)).await);
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !flight.is_finished() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    TEST_CONTEXT
        .scope(successor, async {
            observe(&room, &alive).await;
            maintenance(&room, &alive).await;
            settled(&room).await;
        })
        .await;
    let runs = llm::learner::storage::catalogue(&temporary.1, &Default::default()).unwrap();
    assert_eq!(runs.items.len(), 1);
    assert_eq!(runs.items[0].model_attempts, 1);
    assert!(runs.items[0].pending_ids.is_empty());
    assert!(llm::learned::catalogue(&temporary.1, &Default::default())
        .unwrap()
        .items
        .is_empty());
    assert_eq!(model.state.requests.lock().unwrap().len(), 1);
    assert_eq!(model.state.sends.load(Ordering::Relaxed), 0);
    assert_eq!(room.lock().unwrap().book.consolidating(), 0);
}
