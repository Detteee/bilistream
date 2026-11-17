//! Participation, shared generation and actual sending on the QQ holder.
use super::*;

pub(super) fn with_live_guard(original: Guard, live: Option<Guard>) -> Guard {
    live.map_or_else(
        || Arc::clone(&original),
        |live| {
            let original = Arc::clone(&original);
            Arc::new(move || original() && live()) as Guard
        },
    )
}

pub(super) async fn admit(room: &Arc<Mutex<Room>>, candidate: Candidate, alive: &Arc<AtomicBool>) {
    let Candidate {
        event,
        id,
        memory_binding,
    } = candidate;
    let Some((ctx, account, policy, guard)) = resolve(alive) else {
        return;
    };
    // A replica can arrive between the previous input and a coalesced turn.
    // Restore its restrictive controls before any paid admission.
    if !session::prepare(room, &ctx, &account, &guard).await {
        return;
    }
    if (ctx.cfg.cluster.enabled && !sync::reconciled())
        || !policy.chat_enabled()
        || event.room_id != account.room_id
        || now().saturating_sub(event.at) > JOB_SECS
        || !(guard)()
        || !memory_binding.is_current(&ctx.store, memory_binding.source_binding)
        || room
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .memory_binding
            .as_ref()
            != Some(&memory_binding)
    {
        return;
    }
    let Ok(settings) = ctx.settings.load() else {
        return;
    };
    let cfg = &settings.config.0.llm;
    let scope = llm::memory::Scope::Bilibili(event.room_id);
    if llm::memory::lock(&ctx.memory).was_asked_at(scope, &id, now()) {
        return;
    }
    if llm::memory::Memory::scope_busy(&ctx.memory, scope) {
        room.lock().unwrap_or_else(|p| p.into_inner()).pending = Some(Candidate {
            event,
            id,
            memory_binding,
        });
        return;
    }
    let judge = llm::decide::Judge::new(&cfg.decide, &settings.llm_decide_key);
    let key = group(event.room_id);
    let replied = replies_to_bot(&event, &account, &llm::memory::lock(&ctx.memory));
    let named = crate::notify::routing::calls_bot(&event.text, &cfg.aliases);
    let topic = crate::notify::routing::asks_about_stream(&event.text, &cfg.wake.keywords);
    let signal = if replied {
        Signal::ReplyToBot
    } else if named {
        Signal::NameHit
    } else if topic {
        Signal::TopicHit
    } else {
        Signal::Skip
    };
    let plan = {
        let mut held = room.lock().unwrap_or_else(|p| p.into_inner());
        if now() < held.unknown_until {
            return;
        }
        held.book.plan(
            &key,
            now(),
            signal,
            participation::Gate {
                auto: true,
                judge_ready: judge.is_some(),
                post_bot_ttl: cfg.post_bot_judge_secs(),
                talk: policy.talk,
                hints: llm::decide::Hints {
                    named,
                    topic,
                    question: crate::notify::routing::reads_as_question(&event.text),
                    memes: llm::meme::terms_in_with_sources(
                        &ctx.store,
                        &event.text,
                        None,
                        &llm::knowledge::SourcePlan::for_bilibili(
                            cfg,
                            policy.knowledge_docs.clone(),
                        ),
                    ),
                },
                roll: participation::draw_sample(),
            },
        )
    };
    if matches!(plan, participation::Plan::Ignore(_)) {
        return;
    }
    let Some(lease) = llm::memory::Memory::begin(&ctx.memory, scope) else {
        return;
    };
    if !runtime::checkpoint(room, &ctx, &guard, true).await {
        return;
    }
    let book = Arc::clone(room);
    let task = tokio::spawn(async move {
        answer(
            book,
            ctx,
            account,
            policy,
            guard,
            Candidate {
                event,
                id,
                memory_binding,
            },
            plan,
            judge,
            lease,
        )
        .await;
    });
    room.lock().unwrap_or_else(|p| p.into_inner()).flight = Some(task.abort_handle());
}

#[allow(clippy::too_many_arguments)]
async fn answer(
    room: Arc<Mutex<Room>>,
    ctx: Context,
    account: account::AccountSnapshot,
    policy: policy::Policy,
    guard: Guard,
    candidate: Candidate,
    plan: participation::Plan,
    judge: Option<llm::decide::Judge>,
    lease: llm::memory::Lease,
) {
    let Ok(_activity) = crate::notify::assistant_transition::activity::enter(&ctx.store) else {
        return;
    };
    if !(guard)() {
        return;
    }
    let Candidate {
        event,
        id,
        memory_binding,
    } = candidate;
    if !memory_binding.is_current(&ctx.store, memory_binding.source_binding) {
        return;
    }
    let id = id.as_str();
    let at = now();
    let key = group(event.room_id);
    let mut usage_context = llm::usage::context(crate::ai_usage::Purpose::Reply, lease.scope());
    llm::usage::bind(&mut usage_context, Some(&memory_binding));
    let (trigger, purpose, brief, followup) = match plan {
        participation::Plan::Answer(answer) => (answer.trigger, answer.purpose, None, false),
        participation::Plan::AskJudge(view) => {
            let Some(judge) = judge else {
                return;
            };
            {
                let mut held = room.lock().unwrap_or_else(|p| p.into_inner());
                if held.judge.allow_optional(at, 5, policy.judge_limit) != Allowed::Ok {
                    return;
                }
            }
            let armed = room
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .book
                .post_bot_armed_at(&key);
            let sampling = view.sampling;
            let followup = view.followup;
            let situation = llm::decide::Situation {
                now: at,
                log: view.log,
                ours: view.ours,
                line: event.text.clone(),
                rich: None,
                ours_age_secs: view.ours_age_secs,
                attention: view.attention,
                fatigue: view.fatigue,
                unasked_streak: view.unasked_streak,
                recent_share: view.recent_share,
                sampled_p: view.sampled_p,
                hints: view.hints,
                followup_arm: followup,
                trigger_reason: Some("bilibili"),
                bilibili: true,
            };
            let verdict = judge.ask_metered(&situation, &usage_context).await;
            if !(guard)() {
                return;
            }
            if let Some(armed) = armed {
                room.lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .book
                    .consume_post_bot_at(&key, armed);
            }
            let Ok(verdict) = verdict else {
                return;
            };
            {
                let mut held = room.lock().unwrap_or_else(|p| p.into_inner());
                held.book
                    .judged_recipient(&key, id, at, verdict.speak, verdict.purpose);
                if !verdict.speak
                    || held
                        .book
                        .can_answer_judged(
                            &key,
                            now(),
                            policy.talk,
                            verdict.purpose,
                            Some(sampling),
                        )
                        .is_err()
                {
                    return;
                }
            }
            (view.trigger, verdict.purpose, verdict.brief, followup)
        }
        participation::Plan::Ignore(_) => return,
    };
    let Ok(settings) = ctx.settings.load() else {
        return;
    };
    let cfg = &settings.config.0.llm;
    let plan = llm::plan_routes(cfg, &settings.llm_providers);
    if plan.reply.is_empty() || !(guard)() {
        return;
    }
    {
        let mut held = room.lock().unwrap_or_else(|p| p.into_inner());
        if held.tasks.try_allow_optional(now(), 3, policy.task_limit) != Allowed::Ok {
            return;
        }
        held.tasks.commit(now());
    }
    llm::memory::lock(&ctx.memory).note_asked_at(lease.scope(), id, now());
    let transcript = room
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .book
        .transcript(
            &key,
            id,
            now(),
            llm::room::TranscriptBudget::from_config(&cfg.memory),
        );
    let quote = event
        .reply_message_id
        .as_ref()
        .map(|reply| llm::room::Quoted {
            text: String::new(),
            ours: llm::memory::lock(&ctx.memory).was_said(lease.scope(), reply),
        });
    let sources = llm::knowledge::SourcePlan::for_bilibili(cfg, policy.knowledge_docs.clone());
    let speaker = event.uid.map(|uid| uid.to_string());
    let deadline = tokio::time::Instant::now()
        + std::time::Duration::from_secs(JOB_SECS.saturating_sub(now().saturating_sub(event.at)));
    let stickers = crate::notify::stickers::bilibili::candidates(&ctx.store, &account, &event.text);
    let request = llm::generation::Request {
        http: &ctx.http,
        plan: &plan,
        deadline,
        store: &ctx.store,
        memory: &ctx.memory,
        lease: &lease,
        live: policy
            .live_view
            .then(|| view::handle(&room, &ctx, &guard))
            .flatten(),
        user_text: &event.text,
        trigger,
        purpose,
        usage_context: Some(&usage_context),
        speaker: speaker.as_deref(),
        members: policy.members,
        image_url: None,
        group_image: None,
        pins: &cfg.pins,
        sources: &sources,
        transcript: &transcript,
        quote: quote.as_ref(),
        rich: None,
        brief: brief.as_ref(),
        sticker_hints: &stickers.hints,
        search: llm::search_of(cfg, &settings.llm_search_keys),
        tools_cfg: &cfg.tools,
        now: at,
        memory_cfg: &cfg.memory,
        force_followup: followup,
        output_units: Some(transport::length(&account).units),
    };
    let generation_guard = Arc::clone(&guard);
    let generated = llm::generation::run(&request, move || generation_guard()).await;
    if !(guard)() {
        return;
    }
    let generated = match generated {
        Ok(generated) => generated,
        Err(llm::generation::Error::Revoked) => return,
        Err(llm::generation::Error::Model { fail, .. }) => {
            tracing::warn!("直播间助手生成失败：{}", fail.operator_reason());
            return;
        }
    };
    let (text, selected) = llm::split_sticker(&generated.text);
    let logical = crate::danmaku_bot::text::normalize(&text);
    let fragments =
        crate::danmaku_bot::text::render(&text, transport::length(&account).units).concat();
    if !generated.behavior.allows(&logical) || !generated.behavior.allows(&fragments) {
        return;
    }
    let guard = with_live_guard(guard, generated.live_guard);
    let guard = with_live_guard(guard, Some(generated.context_guard));
    if !guard() {
        return;
    }
    let native = stickers
        .get(selected.as_deref())
        .filter(|native| native.is_current(&ctx.store, &account));
    if text.trim().is_empty() && native.is_none() {
        return;
    }
    {
        let mut held = room.lock().unwrap_or_else(|p| p.into_inner());
        while held.replies.len() >= 8 {
            held.replies.pop_front();
        }
        held.replies.push_back(ReplyOrigin {
            ids: Vec::new(),
            inflight: true,
            source: id.to_owned(),
            trigger,
            purpose,
            at: now(),
            charged: false,
        });
    }
    let book = Arc::clone(&room);
    let source = id.to_owned();
    let current = Arc::clone(&guard);
    let accepted_references = generated.references.clone();
    let accepted = Arc::new(move |sent: &str| {
        accepted_references.delivered("bilibili");
        if !current() {
            return;
        }
        let mut held = book.lock().unwrap_or_else(|p| p.into_inner());
        if !current() {
            return;
        }
        if let Some(origin) = held
            .replies
            .iter_mut()
            .rev()
            .find(|origin| origin.inflight && origin.source == source)
        {
            if origin.ids.len() < 3 && !origin.ids.iter().any(|id| id == sent) {
                origin.ids.push(sent.to_owned());
            }
        }
    });
    let report = transport::send_ai(
        account,
        &text,
        deadline,
        Arc::clone(&guard),
        transport::AiOptions {
            native: native.map(|native| (native, Arc::clone(&ctx.store))),
            accepted: Some(accepted),
        },
    )
    .await;
    if !report.accepted.is_empty() {
        generated.references.delivered("bilibili");
    }
    if guard() {
        let mut held = room.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(origin) = held
            .replies
            .iter_mut()
            .rev()
            .find(|origin| origin.inflight && origin.source == id)
        {
            origin.inflight = false;
            for sent in report.accepted {
                if let Some(id) = sent.message_id {
                    if !origin.ids.contains(&id) && origin.ids.len() < 3 {
                        origin.ids.push(id);
                    }
                }
            }
        }
    }
}
