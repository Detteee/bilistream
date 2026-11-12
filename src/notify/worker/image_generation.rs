use super::*;
use crate::notify::{bot_control, llm, media, stickers};
use llm::{image_generation as image, live::Guard, memory};
use sha2::{Digest, Sha256};
use tokio::time::Instant;

pub(super) struct Incoming<'a> {
    pub group: &'a str,
    pub message_id: &'a str,
    pub actor: Option<&'a str>,
    pub text: &'a str,
    pub attachment: Option<&'a gateway::Attachment>,
    pub quote: Option<&'a gateway::Quote>,
    pub rich: Option<&'a Arc<crate::notify::qq::rich_message::RichContent>>,
    pub addressed: bool,
    pub at: u64,
}

fn admin_matches(settings: &store::SettingsSnapshot, actor: Option<&str>) -> bool {
    actor
        .filter(|actor| !actor.is_empty())
        .is_some_and(|actor| {
            !settings
                .credentials
                .openid_rebind(settings.openid.is_set(), &settings.config.0.qq.app_id)
                && !settings.config.0.qq.app_id.is_empty()
                && settings
                    .openid
                    .openid
                    .as_ref()
                    .is_some_and(|openid| openid.expose() == actor)
        })
}

impl Worker {
    pub(super) fn answer_image_command(&mut self, incoming: Incoming<'_>) -> bool {
        let Some(command) = image::command(incoming.text) else {
            return false;
        };
        if matches!(command, image::Command::Generate) && !incoming.addressed {
            return false;
        }
        let now = now_secs();
        let Some((local_id, _)) = self.roster.assistant_target(incoming.group) else {
            return true;
        };
        if !self.cfg.enabled
            || !self.cfg.llm.chat_enabled(local_id)
            || !self.gateway_owner
            || !self.control_baseline
            || !self.control_allows(bot_control::Path::Passive, now)
            || incoming.at > now.saturating_add(30)
            || now.saturating_sub(incoming.at) >= 300
        {
            return true;
        }
        let Some(permit) = self
            .owner_permit
            .as_ref()
            .map(authority::Permit::assistant)
            .filter(|permit| permit.is_current() && permit.writer_current())
        else {
            return true;
        };
        let Some(sender) = self.group_sender().map(|sender| sender.assistant()) else {
            return true;
        };
        let scope = memory::Scope::Group(local_id);
        if memory::lock(&self.llm_memory).was_asked_at(scope, incoming.message_id, now) {
            return true;
        }
        let Some(lease) = memory::Memory::begin(&self.llm_memory, scope) else {
            return true;
        };
        let Ok(slot) = Arc::clone(&self.image_generation_slots).try_acquire_owned() else {
            return true;
        };
        let ticket = self
            .gate
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .admit_passive(now, Chat::Group, incoming.group, Some(incoming.message_id));
        let Ok(ticket) = ticket else {
            return true;
        };
        if ticket.msg_id != incoming.message_id {
            return true;
        }
        let Ok(snapshot) = self.settings.load() else {
            return true;
        };
        let settings = Arc::clone(&self.settings);
        let group = incoming.group.to_owned();
        let group_check = group.clone();
        let image_configuration =
            match crate::notify::assistant_plugins::image_configuration(&self.store, &self.cfg.llm)
            {
                Ok(configuration) => configuration,
                Err(_) => return true,
            };
        let plugin_generation = image_configuration.generation;
        if plugin_generation > 0 && !image_configuration.enabled {
            return true;
        }
        let mut cfg = self.cfg.llm.clone();
        cfg.planner_routes = image_configuration.settings.planner_routes;
        cfg.image_generation = crate::notify::config::ImageGeneration {
            enabled: image_configuration.enabled,
            provider_id: image_configuration.settings.provider_id,
            model_id: image_configuration.settings.model_id,
            per_group_hourly: image_configuration.settings.per_group_hourly,
        };
        let plugin_store = Arc::clone(&self.store);
        let plugin_guard: Guard = Arc::new(move || {
            if plugin_generation == 0 {
                crate::notify::assistant_plugins::registry(&plugin_store)
                    .is_ok_and(|registry| registry.is_none())
            } else {
                crate::notify::assistant_plugins::plugin_current(
                    &plugin_store,
                    crate::notify::assistant_plugins::IMAGE_PLUGIN,
                    plugin_generation,
                )
            }
        });
        let expected_config = snapshot.config.1;
        let expected_secret = snapshot.secret.1;
        let expected_binding = snapshot.openid.revision;
        let actor = incoming.actor.map(str::to_owned);
        let actor_check = actor.clone();
        let adopting = matches!(command, image::Command::Adopt);
        let authority = permit.clone();
        let generation_guard = Arc::clone(&plugin_guard);
        let current: Guard = Arc::new(move || {
            generation_guard()
                && authority.is_current()
                && authority.writer_current()
                && settings.load().is_ok_and(|settings| {
                    settings.config.1 == expected_config
                        && settings.secret.1 == expected_secret
                        && settings.openid.revision == expected_binding
                        && settings.config.0.enabled
                        && settings.config.0.llm.chat_enabled(local_id)
                        && settings
                            .groups
                            .assistant_target(&group_check)
                            .is_some_and(|(id, _)| id == local_id)
                        && (!adopting || admin_matches(&settings, actor_check.as_deref()))
                })
        });
        memory::lock(&self.llm_memory).note_asked_at(scope, incoming.message_id, now);
        let store = Arc::clone(&self.store);
        let memory = Arc::clone(&self.llm_memory);
        let book = Arc::clone(&self.participation);
        let gate = Arc::clone(&self.gate);
        let message_id = incoming.message_id.to_owned();
        if adopting {
            let authorized = admin_matches(&snapshot, incoming.actor);
            let handles = incoming
                .quote
                .map(|quote| quote.ids.clone())
                .unwrap_or_default();
            let settings = Arc::clone(&self.settings);
            let reply_group = group.clone();
            let publish_permit = permit.clone();
            let adoption_plugin_guard = Arc::clone(&plugin_guard);
            let response_current: Guard = Arc::new(move || {
                adoption_plugin_guard()
                    && publish_permit.publication_current()
                    && settings.load().is_ok_and(|settings| {
                        settings.config.1 == expected_config
                            && settings.secret.1 == expected_secret
                            && settings.openid.revision == expected_binding
                            && settings
                                .groups
                                .assistant_target(&reply_group)
                                .is_some_and(|(id, _)| id == local_id)
                            && admin_matches(&settings, actor.as_deref())
                    })
            });
            tokio::spawn(async move {
                let (_lease, _slot) = (lease, slot);
                if !authorized {
                    return;
                }
                let mutate = Arc::clone(&current);
                let result = tokio::task::spawn_blocking(move || {
                    stickers::generated::adopt(&store, local_id, &handles, &|| mutate())
                })
                .await;
                let text = match result {
                    Ok(Ok(receipt)) if !receipt.inserted => {
                        if receipt.available {
                            "这张图已经收录。"
                        } else {
                            "这张图曾经收录后已移除，不会重复加入。"
                        }
                    }
                    Ok(Ok(receipt)) if receipt.available => "已加入本群表情包。",
                    Ok(Ok(_)) => "已保存为本群表情包；管理员启用本群的本地收藏后即可使用。",
                    _ => "未找到这张生成图的有效记录，请引用机器人最近生成的原消息。",
                };
                let mut sender = sender;
                sender.permit = None;
                sender.current = Some(response_current);
                send_text(&sender, &group, &ticket, text, &gate).await;
            });
            return true;
        }
        if !cfg.image_generation.enabled {
            tokio::spawn(async move {
                let (_lease, _slot) = (lease, slot);
                let sender = sender.with_current(current);
                send_text(
                    &sender,
                    &group,
                    &ticket,
                    image::Error::Unavailable.message(),
                    &gate,
                )
                .await;
            });
            return true;
        }
        let Some(group_binding) = stickers::generated::binding(&store, local_id).ok() else {
            return true;
        };
        let operation = stickers::generated::operation_id(local_id, &group_binding, &message_id);
        let operation_digest = format!("{:x}", Sha256::digest(operation.as_bytes()));
        let inputs = image::Inputs::of(
            incoming.attachment,
            incoming.quote,
            incoming.rich.map(Arc::as_ref),
        );
        let text = format::plain_text(incoming.text);
        let image_url = inputs
            .current
            .as_ref()
            .or(inputs.quoted.as_ref())
            .map(|attachment| attachment.url.clone());
        let quote = incoming.quote.map(|quote| llm::room::Quoted {
            text: format::plain_text(&quote.content),
            ours: quote
                .ids
                .iter()
                .any(|handle| memory::lock(&memory).was_said(scope, handle)),
        });
        let transcript = book
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .transcript(
                &group,
                &message_id,
                now,
                llm::room::TranscriptBudget::from_config(&cfg.memory),
            );
        let plan = llm::ReplyPlan {
            reply: llm::planner_routes(&cfg, &self.llm_providers),
            vision: llm::plan_routes(&cfg, &self.llm_providers).vision,
        };
        let providers = self.llm_providers.clone();
        let search = llm::search_of(&cfg, &self.llm_search_keys);
        let http = self.llm_http.clone();
        let node = self.node_id.clone();
        let rich = incoming.rich.cloned();
        let reservation = stickers::generated::Reservation {
            operation_id: operation.clone(),
            local_id,
            group_binding,
            request_digest: format!(
                "{:x}",
                Sha256::digest(
                    serde_json::to_vec(&(
                        &text,
                        inputs.current.as_ref().map(|attachment| &attachment.url),
                        incoming.quote.map(|quote| &quote.ids),
                    ))
                    .unwrap_or_default()
                )
            ),
            model: cfg.image_generation.model_id.clone(),
            provider_id: cfg.image_generation.provider_id.clone(),
        };
        let deadline = (Instant::now() + Duration::from_secs(image::DEADLINE_SECS)).min(
            Instant::now()
                + Duration::from_secs(280u64.saturating_sub(now.saturating_sub(incoming.at))),
        );
        tokio::spawn(async move {
            let _slot = slot;
            let sender = sender.with_current(Arc::clone(&current));
            let budget_store = Arc::clone(&store);
            let budget_guard = Arc::clone(&current);
            let hourly = cfg.image_generation.per_group_hourly;
            let budget_node = node.clone();
            let budget = tokio::task::spawn_blocking(move || {
                let admission = bot_control::reserve_image(
                    &budget_store,
                    &budget_node,
                    local_id,
                    &operation_digest,
                    hourly,
                    now,
                    Arc::clone(&budget_guard),
                )?;
                if admission == bot_control::ImageAdmission::Admitted {
                    let saved = stickers::generated::reserve(
                        &budget_store,
                        reservation,
                        hourly,
                        now,
                        &|| budget_guard(),
                    );
                    match saved {
                        Ok(true) => {}
                        Ok(false) => return Ok(bot_control::ImageAdmission::Duplicate),
                        Err(_) => return Err(std::io::Error::other("生成记录保存失败")),
                    }
                }
                Ok::<_, std::io::Error>(admission)
            })
            .await;
            match budget {
                Ok(Ok(bot_control::ImageAdmission::Admitted)) => {
                    crate::notify::openid_sync::spawn_push(Arc::clone(&store), node)
                }
                Ok(Ok(bot_control::ImageAdmission::Duplicate)) => return,
                Ok(Ok(bot_control::ImageAdmission::Limited)) => {
                    send_text(
                        &sender,
                        &group,
                        &ticket,
                        "本群本小时生图次数已用完，请稍后再试。",
                        &gate,
                    )
                    .await;
                    return;
                }
                Ok(Err(_)) | Err(_) => {
                    send_text(
                        &sender,
                        &group,
                        &ticket,
                        "这次无法保存生图记录，操作已停止，请稍后再试。",
                        &gate,
                    )
                    .await;
                    return;
                }
                Ok(Ok(bot_control::ImageAdmission::Unknown)) => {
                    send_text(
                        &sender,
                        &group,
                        &ticket,
                        "生图额度正在恢复，请稍后再试。",
                        &gate,
                    )
                    .await;
                    return;
                }
            }
            let sources = llm::knowledge::SourcePlan::of(&cfg);
            let request = llm::generation::Request {
                http: &http,
                plan: &plan,
                deadline,
                store: &store,
                memory: &memory,
                lease: &lease,
                live: None,
                user_text: &text,
                trigger: llm::Trigger::Mention,
                purpose: llm::decide::Purpose::Conversation,
                usage_context: None,
                speaker: actor.as_deref(),
                members: cfg.members,
                image_url: image_url.as_deref(),
                group_image: None,
                pins: &cfg.pins,
                episodic: cfg.episodic,
                sources: &sources,
                transcript: &transcript,
                quote: quote.as_ref(),
                rich: rich.as_deref(),
                brief: None,
                sticker_hints: &[],
                search,
                tools_cfg: &cfg.tools,
                now,
                memory_cfg: &cfg.memory,
                force_followup: false,
                output_units: None,
            };
            let result = image::run(
                image::Run {
                    request,
                    configuration: &cfg.image_generation,
                    providers: &providers,
                    inputs,
                    operation_id: &operation,
                },
                Arc::clone(&current),
            )
            .await;
            match result {
                Ok(image::ResultImage::Image(generated)) => {
                    let generated_guard = Arc::clone(&generated.guard);
                    let saved_store = Arc::clone(&store);
                    let saved_operation = operation.clone();
                    let saved = media::run_admitted_until(
                        deadline,
                        std::future::pending::<()>(),
                        move || {
                            let hash = stickers::generated::complete(
                                &saved_store,
                                &saved_operation,
                                &generated.name,
                                &generated.bytes,
                                &|| generated_guard(),
                            );
                            hash.map(|hash| (hash, generated.bytes, generated.guard))
                        },
                    )
                    .await;
                    let Ok(Ok((hash, bytes, image_guard))) = saved else {
                        return;
                    };
                    let sender = sender.with_current(image_guard);
                    if !sender.is_current() || Instant::now() >= deadline {
                        return;
                    }
                    let outcome = group_send::reply_sticker(
                        &sender,
                        &group,
                        &ticket.msg_id,
                        ticket.seq,
                        "画好了。",
                        &hash,
                        &bytes,
                    )
                    .await;
                    gate.lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .observe(now_secs(), outcome.code, outcome.http, None);
                    if !outcome.sent {
                        return;
                    }
                    let handles: Vec<_> = outcome.id.into_iter().chain(outcome.ref_idx).collect();
                    let sent_store = Arc::clone(&store);
                    let sent_handles = handles.clone();
                    let sent_guard = Arc::clone(&current);
                    let _ = tokio::task::spawn_blocking(move || {
                        stickers::generated::sent(&sent_store, &operation, &sent_handles, &|| {
                            sent_guard()
                        })
                    })
                    .await;
                    if !current() {
                        return;
                    }
                    for handle in handles {
                        memory::lock(&memory).note_said(scope, &handle);
                    }
                    book.lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .record_reply(
                            &group,
                            now_secs(),
                            llm::Trigger::Mention,
                            llm::decide::Purpose::Conversation,
                            &message_id,
                            "[已生成并发送图片]",
                        );
                }
                result => {
                    let (response, response_guard) = match result {
                        Ok(image::ResultImage::Clarify { text, guard }) => (text, guard),
                        Err(image::Error::Revoked) => return,
                        Err(error) => (error.message().into(), Arc::clone(&current)),
                        _ => unreachable!(),
                    };
                    let failed_store = Arc::clone(&store);
                    let failed_guard = Arc::clone(&current);
                    let _ = tokio::task::spawn_blocking(move || {
                        stickers::generated::failed(&failed_store, &operation, &|| failed_guard())
                    })
                    .await;
                    let sender = sender.with_current(response_guard);
                    if Instant::now() < deadline {
                        send_text(&sender, &group, &ticket, &response, &gate).await;
                    }
                }
            }
        });
        true
    }
}

async fn send_text(
    sender: &group_send::Sender,
    group: &str,
    ticket: &outbound::Ticket,
    text: &str,
    gate: &Arc<std::sync::Mutex<Gate>>,
) {
    if !sender.is_current() {
        return;
    }
    let outcome =
        group_send::reply_passive_tracked(sender, group, &ticket.msg_id, ticket.seq, 300, text)
            .await;
    gate.lock()
        .unwrap_or_else(|error| error.into_inner())
        .observe(now_secs(), outcome.code, outcome.http, None);
}

#[cfg(test)]
mod tests;
