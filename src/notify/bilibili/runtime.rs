//! One inbox loop and coalesced control/consolidation maintenance.
use super::*;

#[cfg(test)]
#[path = "main_learning_tests.rs"]
mod main_learning_tests;

/// Completion owns the captured room lifetime. Policy revocation/cancellation
/// must release its inflight mark without mutating a replacement room.
struct ConsolidationFlight {
    room: Arc<Mutex<Room>>,
    id: u64,
    binding: (u64, u64, u64, u64),
    memory_binding: Option<llm::memory_binding::MemoryBinding>,
    owner: Option<authority::Permit>,
    window: Option<llm::memory::ConsolidationWindow>,
}

impl ConsolidationFlight {
    fn capture(room: &Arc<Mutex<Room>>, current: &Guard, at: u64) -> Option<Self> {
        let mut held = room.lock().unwrap_or_else(|p| p.into_inner());
        if !current() {
            return None;
        }
        let id = held.id;
        let window = held.book.take_consolidation(&group(id), at)?;
        Some(Self {
            room: Arc::clone(room),
            id,
            binding: held.binding,
            memory_binding: held.memory_binding.clone(),
            owner: held.owner.clone(),
            window: Some(window),
        })
    }

    fn finish(&mut self, result: Result<llm::memory::ConsolidationCounts, &'static str>) {
        let Some(window) = self.window.take() else {
            return;
        };
        let mut held = self.room.lock().unwrap_or_else(|p| p.into_inner());
        if held.id == self.id
            && held.binding == self.binding
            && held.memory_binding == self.memory_binding
            && held.owner == self.owner
        {
            held.consolidation_current = None;
            held.book
                .finish_consolidation(&group(self.id), &window, result, now().max(window.now));
        }
    }
}
impl Drop for ConsolidationFlight {
    fn drop(&mut self) {
        self.finish(Err("cancelled"));
    }
}

pub(super) async fn run(
    mut rx: mpsc::Receiver<ObservedEvent>,
    alive: Arc<AtomicBool>,
    room: Arc<Mutex<Room>>,
) {
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(1));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            event=rx.recv()=>match event { Some(event)=> session::handle(&room,event,&alive).await, None=>break },
            _=ticker.tick()=> {
                let pending={ room.lock().unwrap_or_else(|p|p.into_inner()).pending.take() };
                if let Some(event)=pending { turn::admit(&room,event,&alive).await; }
                maintenance(&room,&alive).await;
            }
        }
    }
}

pub(super) async fn checkpoint(
    room: &Arc<Mutex<Room>>,
    ctx: &Context,
    guard: &Guard,
    initial: bool,
) -> bool {
    let at = now();
    let control = {
        let held = room.lock().unwrap_or_else(|p| p.into_inner());
        if held.baseline && (initial || at.saturating_sub(held.saved_at) < CHECKPOINT_SECS) {
            return true;
        }
        llm::memory::bilibili::Control {
            room_id: held.id,
            at,
            tasks: held.tasks.control(at),
            judge: held.judge.control(at),
            social: held.book.control(&group(held.id), at),
            asked: llm::memory::lock(&ctx.memory)
                .control_asked(llm::memory::Scope::Bilibili(held.id), at),
            unknown_until: held.unknown_until,
        }
    };
    let store = Arc::clone(&ctx.store);
    let writer = ctx.cfg.cluster.node_id.clone();
    let current = Arc::clone(guard);
    let saved = tokio::task::spawn_blocking(move || {
        llm::memory::bilibili::mutate(&store, &writer, current, move |record| {
            record.control = control;
            Ok(())
        })
    })
    .await
    .is_ok_and(|result| result.is_ok());
    let mut held = room.lock().unwrap_or_else(|p| p.into_inner());
    if !(guard)() {
        return false;
    }
    held.baseline = saved;
    if saved {
        held.saved_at = at;
        held.restored_revision = ctx
            .store
            .revision(llm::memory::bilibili::RECORD)
            .ok()
            .flatten();
    }
    saved
}

fn progress(room: &Room, at: u64) -> (serde_json::Value, serde_json::Value) {
    let current = room
        .book
        .snapshot(at)
        .groups
        .into_iter()
        .find(|view| view.group == group(room.id));
    let metrics = current
        .as_ref()
        .map(|view| view.metrics)
        .unwrap_or_default();
    let memory = current.map(|view| view.memory_status).unwrap_or_default();
    (
        serde_json::json!({"messages":metrics.messages,"replies":metrics.replies,"judged":metrics.judged}),
        serde_json::json!({"at":memory.at,"outcome":memory.outcome,"pending":memory.pending,
            "episodes":memory.counts.episodes,"members":memory.counts.members}),
    )
}

async fn maintenance(room: &Arc<Mutex<Room>>, alive: &Arc<AtomicBool>) {
    let Some((ctx, account, policy, guard)) = resolve(alive) else {
        room.lock()
            .unwrap_or_else(|p| p.into_inner())
            .suspend_unavailable();
        *VIEW.lock().unwrap_or_else(|p| p.into_inner()) =
            serde_json::json!({"ready":false,"reason":"qq_holder_or_account_unavailable"});
        return;
    };
    if !session::prepare(room, &ctx, &account, &guard).await {
        return;
    }
    emotes::maintain(room, &ctx, &account, &guard, policy.chat_enabled());
    view::maintain(room, &ctx, &account, &policy, &guard);
    let (unknown, baseline, observation, consolidation) = {
        let held = room.lock().unwrap_or_else(|p| p.into_inner());
        let (observation, consolidation) = progress(&held, now());
        (
            held.unknown_until,
            held.baseline,
            observation,
            consolidation,
        )
    };
    let viewing = room.lock().unwrap_or_else(|p| p.into_inner()).view.status();
    *VIEW.lock().unwrap_or_else(|p| p.into_inner()) = serde_json::json!({"ready":policy.chat_enabled()&&now()>=unknown&&baseline&&(!ctx.cfg.cluster.enabled||sync::reconciled()),"enabled":policy.chat_enabled(),"mode":policy.effective_mode(),"learning_ready":policy.learning_enabled()&&now()>=unknown&&baseline&&(!ctx.cfg.cluster.enabled||sync::reconciled()),"control_current":baseline,"wait_until":(unknown>now()).then_some(unknown),"room_id":account.room_id,"view":viewing,"observation":observation,"consolidation":consolidation});
    if !policy.learning_enabled() || (ctx.cfg.cluster.enabled && !sync::reconciled()) {
        return;
    }
    if !checkpoint(room, &ctx, &guard, false).await || now() < unknown {
        return;
    }
    // Load fallible settings before marking the book inflight.
    let Ok(settings) = ctx.settings.load() else {
        return;
    };
    let Some(admission) = llm::memory::Memory::begin_consolidation(&ctx.memory) else {
        return;
    };
    {
        let mut held = room.lock().unwrap_or_else(|p| p.into_inner());
        let key = held
            .memory_binding
            .as_ref()
            .and_then(|binding| llm::learner::input::binding_key(&ctx.store, binding));
        held.book.bind_learning(&group(account.room_id), key, now());
    }
    let Some(mut flight) = ConsolidationFlight::capture(room, &guard, now()) else {
        return;
    };
    let routes = llm::plan_routes(&settings.config.0.llm, &settings.llm_providers).reply;
    let source_binding = (
        account.uid,
        account.generation,
        account.credential_revision,
        account.local_epoch,
    );
    let Ok(memory_binding) = llm::memory_binding::snapshot(
        &ctx.store,
        llm::memory::Scope::Bilibili(account.room_id),
        source_binding,
    ) else {
        return;
    };
    if flight.memory_binding.as_ref() != Some(&memory_binding) || !guard() {
        return;
    }
    let policy_revision = ctx.store.revision(policy::RECORD).ok().flatten();
    let saved = ctx.clone();
    let expected = account.clone();
    let live = Arc::clone(alive);
    let accounting_current: llm::learner::Current = Arc::new(move || {
        live.load(Ordering::Acquire)
            && saved.permit.publication_current()
            && crate::danmaku_bot::sync::ready(&saved.cfg)
            && expected.is_current_in(&saved.store, &saved.cfg)
    });
    let saved = ctx.clone();
    let expected = account.clone();
    let expected_learning = settings.config.0.llm.learning.clone();
    let expected_knowledge = llm::knowledge::SourcePlan::of(&settings.config.0.llm).fingerprint();
    let live = Arc::clone(alive);
    let publication_current: llm::learner::Current = Arc::new(move || {
        live.load(Ordering::Acquire)
            && saved.permit.publication_current()
            && saved.permit.assistant_current_during_publication()
            && crate::danmaku_bot::sync::ready(&saved.cfg)
            && expected.is_current_in(&saved.store, &saved.cfg)
            && saved.store.revision(policy::RECORD).ok().flatten() == policy_revision
            && saved.settings.load().is_ok_and(|settings| {
                settings.config.0.enabled
                    && settings.config.0.llm.enabled
                    && settings.config.0.llm.learning == expected_learning
                    && llm::knowledge::SourcePlan::of(&settings.config.0.llm).fingerprint()
                        == expected_knowledge
            })
    });
    let config = settings.config.0.llm.clone();
    let knowledge =
        llm::knowledge::SourcePlan::for_bilibili(&config, policy.knowledge_docs.clone());
    let search = llm::search::Search::new(&config.search, &settings.llm_search_keys);
    let saved = ctx.clone();
    let binding = memory_binding.clone();
    let writing = Arc::clone(&publication_current);
    // The learner's own freeze/apply temporarily closes ordinary assistant
    // execution while publishing text. Keep only its existing flight alive
    // under the same writer, source and permission identity so it can finalize.
    let consolidation_current: Guard = Arc::new(move || {
        saved.permit.assistant_current_during_publication()
            && writing()
            && llm::memory_binding::snapshot_for_publication(
                &saved.store,
                binding.source_scope,
                binding.source_binding,
            )
            .is_ok_and(|current| current == binding)
    });
    room.lock()
        .unwrap_or_else(|p| p.into_inner())
        .consolidation_current = Some(consolidation_current);
    let task = tokio::spawn(async move {
        let _admission = admission;
        let Some(window) = flight.window.as_ref() else {
            return;
        };
        let result = llm::learner::run(llm::learner::Request {
            store: ctx.store,
            http: &ctx.http,
            routes: &routes,
            search,
            config: &config,
            knowledge,
            binding: memory_binding,
            current: Arc::clone(&guard),
            publication_current,
            accounting_current,
            window,
        })
        .await;
        flight.finish(if guard() { result } else { Err("cancelled") });
    });
    room.lock().unwrap_or_else(|p| p.into_inner()).consolidation = Some(task.abort_handle());
}

#[cfg(test)]
mod tests {
    use super::*;

    fn populated(id: u64, binding: (u64, u64, u64, u64), at: u64) -> Room {
        let mut room = Room {
            id,
            binding,
            ..Default::default()
        };
        for index in 0..64 {
            room.book.entry_from(
                &group(id),
                at,
                llm::room::LogLine::member(
                    at,
                    Some("viewer"),
                    "测试活动：观众明确讨论的安排",
                    false,
                    false,
                    format!("question-{index}"),
                ),
                Signal::NameHit,
                Some("viewer"),
            );
        }
        room
    }

    #[tokio::test]
    async fn cancelled_consolidation_releases_original_book_but_not_replacement() {
        let at = now();
        let room = Arc::new(Mutex::new(populated(42, (222, 1, 1, 0), at)));
        let live: Guard = Arc::new(|| true);
        let flight = ConsolidationFlight::capture(&room, &live, at).unwrap();
        assert_eq!(room.lock().unwrap().book.consolidating(), 1);
        let (entered, waiting) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let _flight = flight;
            entered.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        waiting.await.unwrap();
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(room.lock().unwrap().book.consolidating(), 0);
        // Failed/cancelled work remains pending and can retry after its normal
        // cooldown; it is neither silently marked processed nor stuck forever.
        let retry_at = now().max(at) + 91;
        let retry = ConsolidationFlight::capture(&room, &live, retry_at).unwrap();
        let changed_at = retry_at + 1;
        *room.lock().unwrap() = populated(42, (222, 2, 1, 0), changed_at);
        let replacement = ConsolidationFlight::capture(&room, &live, changed_at).unwrap();
        drop(retry);
        assert_eq!(room.lock().unwrap().book.consolidating(), 1);
        drop(replacement);
        assert_eq!(room.lock().unwrap().book.consolidating(), 0);
    }

    #[test]
    fn old_link_flight_cannot_finish_new_link_window() {
        let at = now();
        let room = Arc::new(Mutex::new(populated(42, (222, 1, 1, 0), at)));
        let first = llm::memory_binding::MemoryBinding {
            domain: crate::notify::scope::Domain::BiliRoom { room_id: 42 },
            source_scope: llm::memory::Scope::Bilibili(42),
            source_binding: (222, 1, 1, 0),
            link_generation: 0,
        };
        room.lock().unwrap().memory_binding = Some(first.clone());
        let current: Guard = Arc::new(|| true);
        let previous = ConsolidationFlight::capture(&room, &current, at).unwrap();
        let mut changed = populated(42, (222, 1, 1, 0), at + 1);
        changed.memory_binding = Some(llm::memory_binding::MemoryBinding {
            link_generation: 1,
            ..first
        });
        *room.lock().unwrap() = changed;
        let replacement = ConsolidationFlight::capture(&room, &current, at + 1).unwrap();
        drop(previous);
        assert_eq!(room.lock().unwrap().book.consolidating(), 1);
        drop(replacement);
        assert_eq!(room.lock().unwrap().book.consolidating(), 0);
    }
}
