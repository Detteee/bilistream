//! Observation and bounded room identity; no paid calls.
use super::*;

pub(super) async fn prepare(
    room: &Arc<Mutex<Room>>,
    ctx: &Context,
    account: &account::AccountSnapshot,
    guard: &Guard,
) -> bool {
    let source_binding = (
        account.uid,
        account.generation,
        account.credential_revision,
        account.local_epoch,
    );
    let memory_binding = llm::memory_binding::snapshot(
        &ctx.store,
        llm::memory::Scope::Bilibili(account.room_id),
        source_binding,
    )
    .ok();
    let (source_changed, memory_changed) = {
        let held = room.lock().unwrap_or_else(|error| error.into_inner());
        (
            held.id != account.room_id
                || held.binding != source_binding
                || held.owner.as_ref() != Some(&ctx.permit),
            held.memory_binding.as_ref() != memory_binding.as_ref(),
        )
    };
    if memory_binding.is_none() {
        room.lock()
            .unwrap_or_else(|error| error.into_inner())
            .replace_memory_binding(None, &ctx.memory, now());
        return false;
    }
    let revision = ctx
        .store
        .revision(llm::memory::bilibili::RECORD)
        .ok()
        .flatten();
    if !source_changed
        && !memory_changed
        && room
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .restored_revision
            == revision
    {
        return guard()
            && memory_binding
                .as_ref()
                .is_some_and(|binding| binding.is_current(&ctx.store, source_binding));
    }
    let restored = match llm::memory::bilibili::load(&ctx.store) {
        Ok(value) => value,
        Err(_) => return false,
    };
    let at = now();
    let mut held = room.lock().unwrap_or_else(|p| p.into_inner());
    if !(guard)()
        || !memory_binding
            .as_ref()
            .is_some_and(|binding| binding.is_current(&ctx.store, source_binding))
    {
        return false;
    }
    if source_changed {
        held.abort();
        *held = Room {
            id: account.room_id,
            binding: source_binding,
            owner: Some(ctx.permit.clone()),
            ..Room::default()
        };
    }
    held.replace_memory_binding(memory_binding, &ctx.memory, at);
    held.restored_revision = revision;
    if let Some(record) = restored.filter(|record| record.control.room_id == account.room_id) {
        let control = record.control;
        held.tasks.restore_control(&control.tasks, at);
        held.judge.restore_control(&control.judge, at);
        held.book
            .restore_control(&group(account.room_id), &control.social, at);
        llm::memory::lock(&ctx.memory).restore_asked(
            llm::memory::Scope::Bilibili(account.room_id),
            &control.asked,
            at,
        );
        held.unknown_until = held.unknown_until.max(control.unknown_until.max(
            if at.saturating_sub(control.at) > 2 * CHECKPOINT_SECS {
                control.at.saturating_add(3600)
            } else {
                0
            },
        ));
    }
    true
}

pub(super) async fn handle(room: &Arc<Mutex<Room>>, mut event: ChatEvent, alive: &Arc<AtomicBool>) {
    let Some((ctx, account, policy, guard)) = resolve(alive) else {
        return;
    };
    if !policy.learning_enabled()
        || event.room_id != account.room_id
        || !prepare(room, &ctx, &account, &guard).await
    {
        return;
    }
    let Some(memory_binding) = room
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .memory_binding
        .clone()
    else {
        return;
    };
    if let Some(emote) = &event.emoticon {
        event.text = crate::notify::stickers::bilibili::history(
            &ctx.store,
            event.room_id,
            &emote.unique,
            &emote.name,
        );
    }
    let Some(id) = event.message_id.clone().or_else(|| {
        room.lock()
            .unwrap_or_else(|error| error.into_inner())
            .local_message_id()
    }) else {
        return;
    };
    let key = group(event.room_id);
    let author = event.uid.map(|uid| uid.to_string());
    if !event.automation && !event.ambiguous_self {
        if let Some(actor) = author.as_ref() {
            let saved = ctx.clone();
            let expected = account.clone();
            let live = Arc::clone(alive);
            let revision = ctx.store.revision(policy::RECORD).ok().flatten();
            let publication_current: Guard = Arc::new(move || {
                live.load(Ordering::Acquire)
                    && saved.permit.publication_current()
                    && crate::danmaku_bot::sync::ready(&saved.cfg)
                    && expected.is_current_in(&saved.store, &saved.cfg)
                    && saved.store.revision(policy::RECORD).ok().flatten() == revision
            });
            if let Some(receipt) = llm::behavior::correct_receipt(llm::behavior::CorrectionInput {
                store: Arc::clone(&ctx.store),
                scope: llm::memory::Scope::Bilibili(event.room_id),
                actor: actor.clone(),
                broadcaster: account.broadcaster_uid,
                message_id: id.clone(),
                text: event.text.clone(),
                current: Arc::clone(&guard),
                publication_current,
            })
            .await
            {
                if policy.chat_enabled() {
                    let store = Arc::clone(&ctx.store);
                    let scope = llm::memory::Scope::Bilibili(event.room_id);
                    if let Some(snapshot) =
                        tokio::task::spawn_blocking(move || llm::behavior::snapshot(&store, scope))
                            .await
                            .ok()
                            .and_then(Result::ok)
                    {
                        if snapshot.allows(receipt.text()) {
                            let rules = snapshot.guard(Arc::clone(&ctx.store));
                            let original = Arc::clone(&guard);
                            let current: Guard = Arc::new(move || original() && rules());
                            let _ = transport::send_ai(
                                account,
                                receipt.text(),
                                tokio::time::Instant::now()
                                    + std::time::Duration::from_secs(JOB_SECS),
                                current,
                                transport::AiOptions {
                                    native: None,
                                    accepted: None,
                                },
                            )
                            .await;
                        }
                    }
                }
                return;
            }
        }
    }
    let observed_name = author
        .as_ref()
        .filter(|identity| !event.name.contains(identity.as_str()))
        .and_then(|_| {
            llm::memory::ObservedName::new(
                &event.name,
                llm::memory::names::NameSource::Bilibili,
                event.at,
            )
        });
    if !event.automation && !event.ambiguous_self && policy.members {
        if let Some((identity, observed)) = author.clone().zip(observed_name.clone()) {
            let store = Arc::clone(&ctx.store);
            let writer = ctx.cfg.cluster.node_id.clone();
            let room_id = event.room_id;
            let source = (
                account.uid,
                account.generation,
                account.credential_revision,
                account.local_epoch,
            );
            let binding = llm::memory_binding::snapshot(
                &store,
                llm::memory::Scope::Bilibili(room_id),
                source,
            );
            let Ok(binding) = binding else {
                return;
            };
            let current_store = Arc::clone(&store);
            let original = Arc::clone(&guard);
            let domain = binding.domain.clone();
            let current: Guard =
                Arc::new(move || original() && binding.is_current(&current_store, source));
            if !matches!(
                tokio::task::spawn_blocking(move || match domain {
                    llm::learning::Domain::QqGroup { local_id, .. } =>
                        llm::memory::observe_member_from(
                            &store,
                            local_id,
                            llm::memory::Scope::Bilibili(room_id),
                            &identity,
                            observed,
                            current
                        ),
                    llm::learning::Domain::BiliRoom { .. } =>
                        llm::memory::bilibili::observe_member(
                            &store, room_id, &identity, observed, &writer, current
                        ),
                })
                .await,
                Ok(Ok(_))
            ) {
                tracing::debug!("直播间成员称呼保存未完成");
            }
        }
    }
    let replied = replies_to_bot(&event, &account, &llm::memory::lock(&ctx.memory));
    let signal = if replied {
        Signal::ReplyToBot
    } else if crate::notify::routing::calls_bot(
        &event.text,
        &ctx.settings
            .load()
            .ok()
            .map(|s| s.config.0.llm.aliases.clone())
            .unwrap_or_default(),
    ) {
        Signal::NameHit
    } else {
        Signal::Skip
    };
    let should_chat = {
        let mut held = room.lock().unwrap_or_else(|p| p.into_inner());
        if !(guard)()
            || held.memory_binding.as_ref() != Some(&memory_binding)
            || !memory_binding.is_current(&ctx.store, memory_binding.source_binding)
        {
            return;
        }
        held.last_input = now();
        if event.automation {
            held.observe_automation(&event, &id, &account, &mut llm::memory::lock(&ctx.memory));
            return;
        }
        let line = llm::room::LogLine::member(
            event.at,
            author.as_deref(),
            &event.text,
            false,
            crate::notify::format::emoji_only(&event.text),
            &id,
        )
        .with_operation(event.command)
        .with_name(observed_name)
        .quoting(event.reply_message_id.as_ref().map(|_| llm::room::Quoted {
            text: String::new(),
            ours: replied,
        }));
        let entry = held
            .book
            .entry_from(&key, event.at, line, signal, author.as_deref());
        entry == participation::Entry::Proceed
            && !event.command
            && !event.ambiguous_self
            && policy.chat_enabled()
    };
    let scope = llm::memory::Scope::Bilibili(event.room_id);
    let source_binding = (
        account.uid,
        account.generation,
        account.credential_revision,
        account.local_epoch,
    );
    if let (Ok(binding), Ok(origin)) = (
        llm::memory_binding::snapshot(&ctx.store, scope, source_binding),
        llm::memory_binding::origin_for_scope(&ctx.store, scope),
    ) {
        if binding != memory_binding {
            return;
        }
        let source = Arc::downgrade(room);
        let group = key.clone();
        let current = Arc::clone(&guard);
        let expected_binding = binding.clone();
        let reader: llm::learner::related::Reader = Arc::new(move |ids| {
            if !current() {
                return Vec::new();
            }
            source
                .upgrade()
                .map(|source| {
                    let held = source.lock().unwrap_or_else(|error| error.into_inner());
                    if held.memory_binding.as_ref() != Some(&expected_binding) {
                        return Vec::new();
                    }
                    held.book.learning_lines(&group, ids)
                })
                .unwrap_or_default()
        });
        llm::learner::related::register(
            &ctx.memory,
            llm::learner::related::Registration {
                binding,
                origin,
                message_id: id.clone(),
                at: event.at,
                topics: if event.command {
                    Vec::new()
                } else {
                    llm::learner::related::topics(&event.text)
                },
            },
            reader,
        );
    }
    if !should_chat {
        return;
    }
    turn::admit(
        room,
        Candidate {
            event,
            id,
            memory_binding,
        },
        alive,
    )
    .await;
}

impl Room {
    /// Only an ID registered by the actual send can charge its original reply.
    /// Late unknown output remains history without arming a different turn.
    fn observe_automation(
        &mut self,
        event: &ChatEvent,
        id: &str,
        account: &account::AccountSnapshot,
        memory: &mut llm::memory::Memory,
    ) {
        let scope = llm::memory::Scope::Bilibili(event.room_id);
        let key = &group(event.room_id);
        if !id.is_empty() && memory.was_said(scope, id) {
            return;
        }
        memory.note_said(scope, id);
        if event.automation_reply
            && event.uid == Some(account.uid)
            && event.automation_generation
                == Some((account.generation, account.credential_revision))
        {
            self.replies
                .retain(|origin| event.at.saturating_sub(origin.at) <= 90);
            let known = self
                .replies
                .iter()
                .position(|origin| origin.ids.iter().any(|known| known == id));
            let fact = known
                .and_then(|index| self.replies.get_mut(index))
                .map(|origin| {
                    let charge = !origin.charged;
                    origin.charged = true;
                    (
                        origin.source.clone(),
                        origin.trigger,
                        origin.purpose,
                        charge,
                    )
                });
            if let Some((source, trigger, purpose, charge)) = fact {
                self.book.observe_reply(
                    key,
                    event.at,
                    trigger,
                    purpose,
                    &source,
                    &event.text,
                    id,
                    charge,
                );
            } else {
                self.book.observe_other_bot(
                    key,
                    event.at,
                    llm::room::LogLine::bot(event.at, &event.text, id),
                );
            }
        } else if event.automation_generation
            == Some((account.generation, account.credential_revision))
        {
            self.book.note_notice(key, event.at, &event.text, id);
        } else {
            self.book.observe_other_bot(
                key,
                event.at,
                llm::room::LogLine::notice(event.at, &event.text, id),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;

    #[tokio::test]
    async fn changing_memory_links_retires_old_windows_and_local_ids() {
        use crate::notify::{config::NotifyConfig, groups};

        crate::install_crypto_provider();
        let temporary = TestStore::new("bili-link-window");
        let mut config = crate::test_support::config("bili-link-window", 1);
        config.cluster.enabled = false;
        config.bililive.room = 42;
        config.bililive.credentials = crate::config::Credentials {
            sessdata: "session".into(),
            bili_jct: "csrf".into(),
            dede_user_id: "222".into(),
            ..Default::default()
        };
        temporary
            .1
            .write("config.json", serde_json::to_value(&config).unwrap())
            .unwrap();
        let mut notify = NotifyConfig {
            enabled: true,
            ..Default::default()
        };
        notify.llm.enabled = true;
        notify.qq.app_id = "123456789".into();
        store::save_config(&temporary.1, &notify, None).unwrap();
        for identity in ["group-alpha", "group-beta"] {
            groups::discovered(&temporary.1, identity, 1, "bili-link-window").unwrap();
        }
        let roster = groups::load(&temporary.1).unwrap();
        groups::save_changes(
            &temporary.1,
            roster.revision,
            groups::RosterEdit {
                enabled: &[(1, true), (2, true)],
                assistant: &[(1, true), (2, true)],
                rename: None,
            },
            "bili-link-window",
            2,
        )
        .unwrap();
        let settings = Arc::new(store::SettingsReader::new(Arc::clone(&temporary.1)));
        let permit = authority::Permit::new(
            Arc::clone(&temporary.1),
            Arc::clone(&settings),
            authority::PermitIdentity::read(&settings).unwrap(),
            None,
            authority::PermitEvidence {
                profile: Default::default(),
                recovery: Default::default(),
                capable: true,
                credentials_ready: true,
                gateway: true,
                recovery_secs: 0,
                fallback_since: None,
                now: now(),
                observed_at: std::time::Instant::now(),
            },
        );
        let ctx = Context {
            permit,
            store: Arc::clone(&temporary.1),
            settings,
            memory: Arc::new(Mutex::new(llm::memory::Memory::new())),
            images: Default::default(),
            http: llm::complete::client(),
            cfg: Arc::new(config.clone()),
        };
        let account = account::snapshot_from(&temporary.1, &config)
            .unwrap()
            .unwrap();
        let room = Arc::new(Mutex::new(Room::default()));
        let current: Guard = Arc::new(|| true);
        assert!(prepare(&room, &ctx, &account, &current).await);
        let original_id = room.lock().unwrap().local_message_id().unwrap();
        for local_id in [Some(1), Some(2), None] {
            let at = now();
            for index in 0..20 {
                room.lock().unwrap().book.entry_from(
                    &group(42),
                    at,
                    llm::room::LogLine::member(
                        at,
                        Some("viewer"),
                        "旧域独有记录",
                        false,
                        false,
                        format!("old-{index}"),
                    ),
                    Signal::Skip,
                    Some("viewer"),
                );
            }
            let old_lease =
                llm::memory::Memory::begin(&ctx.memory, llm::memory::Scope::Bilibili(42)).unwrap();
            let (mut policy, revision) = policy::load(&temporary.1).unwrap();
            policy.memory_link = local_id.map(|local_id| {
                let settings = store::load_settings(&temporary.1).unwrap();
                let target = settings
                    .groups
                    .groups
                    .iter()
                    .find(|target| target.local_id == local_id)
                    .unwrap();
                policy::MemoryLink {
                    room_id: 42,
                    group_local_id: local_id,
                    group_binding: llm::memory_binding::group_binding(&settings.config.0, target)
                        .unwrap(),
                }
            });
            policy::save(
                &temporary.1,
                revision,
                policy,
                account::WriterGuard::capture(&temporary.1, &config).unwrap(),
            )
            .unwrap();
            assert!(prepare(&room, &ctx, &account, &current).await);
            assert!(!old_lease.is_current());
            let mut held = room.lock().unwrap();
            assert!(held.book.take_consolidation(&group(42), at + 601).is_none());
            assert!(held
                .book
                .transcript(&group(42), "", at, llm::room::TranscriptBudget::default())
                .said
                .is_empty());
            assert_ne!(held.local_message_id().unwrap(), original_id);
        }
    }

    #[test]
    fn unknown_late_echo_does_not_charge_new_reply_and_registered_fragments_charge_once() {
        let tmp = TestStore::new("bili-echo-source");
        let mut cfg = crate::test_support::config("bili-echo-source", 1);
        cfg.cluster.enabled = false;
        cfg.bililive.room = 42;
        cfg.bililive.credentials = crate::config::Credentials {
            sessdata: "session".into(),
            bili_jct: "csrf".into(),
            dede_user_id: "222".into(),
            ..Default::default()
        };
        let account = account::snapshot_from(&tmp.1, &cfg).unwrap().unwrap();
        let info = serde_json::json!([[], "上一轮迟到的输出", [222, "bot"]]);
        let mut echo = crate::danmaku_bot::events::parse(42, &info, 100).unwrap();
        echo.automation = true;
        echo.automation_reply = true;
        echo.automation_generation = Some((account.generation, account.credential_revision));
        let mut room = Room::default();
        let mut memory = llm::memory::Memory::new();
        let key = group(42);
        room.replies.push_back(ReplyOrigin {
            ids: Vec::new(),
            inflight: true,
            source: "new-viewer-question".into(),
            trigger: llm::Trigger::NameHit,
            purpose: llm::decide::Purpose::Conversation,
            at: 100,
            charged: false,
        });
        room.observe_automation(&echo, "old-wire-id", &account, &mut memory);
        assert!(!room.replies[0].charged);
        assert!(room.replies[0].ids.is_empty());
        assert_eq!(room.book.post_bot_armed_at(&key), None);
        assert_eq!(room.book.control(&key, 100).fatigue, 0.0);

        // This is the exact ID registration performed before events::finish
        // releases an early echo; same-generation/UID alone was insufficient.
        room.replies[0].ids = vec!["new-fragment-1".into(), "new-fragment-2".into()];
        echo.text = "当前回答第一条".into();
        room.observe_automation(&echo, "new-fragment-1", &account, &mut memory);
        let charged = room.book.control(&key, 100).fatigue;
        assert!(charged > 0.0);
        assert!(room.replies[0].charged);
        assert_eq!(room.book.post_bot_armed_at(&key), Some(100));
        echo.text = "当前回答第二条".into();
        room.observe_automation(&echo, "new-fragment-2", &account, &mut memory);
        room.observe_automation(&echo, "new-fragment-2", &account, &mut memory);
        assert_eq!(room.book.control(&key, 100).fatigue, charged);
        let transcript =
            room.book
                .transcript(&key, "", 100, llm::room::TranscriptBudget::default());
        assert_eq!(transcript.said.len(), 3);
        assert!(transcript
            .said
            .iter()
            .all(|row| row.line.speaker == llm::room::Speaker::Bot));
    }
}
