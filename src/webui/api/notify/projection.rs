use super::*;

pub(super) fn openid_view(openid: &store::OpenidState) -> Value {
    json!({
        "openid_set": openid.is_set(),
        "openid_bound_at": openid.bound_at,
        "openid_revision": openid.revision,
    })
}

/// F rev 3 rule 16: the last 4 characters of the AppID, the only part of
/// it ever returned. `None` when unset, and also for an AppID of 4
/// characters or fewer, where "the last 4" would be the whole value.
pub fn app_id_hint(appid: &str) -> Option<String> {
    let chars: Vec<char> = appid.trim().chars().collect();
    (chars.len() > 4).then(|| chars[chars.len() - 4..].iter().collect())
}

pub(super) fn settings_view(store: &crate::storage::Store) -> std::io::Result<Value> {
    let settings = store::load_settings(store)?;
    let credentials_view = notify::credentials::view_settings(&settings);
    let (config, revision) = settings.config;
    let (secret, secret_revision) = settings.secret;
    // `config` is replaced by its JSON view below; the provider cards need the
    // typed half, so it is taken first.
    let llm_config = config.llm.clone();
    let openid = settings.openid;
    let catalog = notify::config::WatchCatalog::load(store)?;
    // F rule 16: the AppID is write-only like the AppSecret. The config
    // goes out with `qq.appid_set` and never with `qq.app_id`.
    let appid = config.qq.app_id.trim().to_string();
    let appid_set = !appid.is_empty();
    let mut config =
        serde_json::to_value(&config).map_err(|_| std::io::Error::other("通知设置无法读取"))?;
    if let Some(qq) = config.get_mut("qq").and_then(Value::as_object_mut) {
        qq.remove("app_id");
        qq.insert("appid_set".into(), json!(appid_set));
        qq.insert("app_id_hint".into(), json!(app_id_hint(&appid)));
    }
    for list in ["watch", "group_watch"] {
        if let Some(entries) = config
            .pointer_mut(&format!("/{list}/channels"))
            .and_then(Value::as_array_mut)
        {
            for entry in entries {
                if entry["kind"] == "configured" {
                    let unresolved = entry["name"]
                        .as_str()
                        .is_none_or(|name| !catalog.channels.contains_key(name));
                    if unresolved {
                        entry["unresolved"] = json!(true);
                    }
                }
            }
        }
    }
    let mut view = json!({
        "config": config,
        "configured_channels": catalog.view(),
        "revision": revision.unwrap_or(0),
        "appsecret_set": secret.is_some(),
        "secret_revision": secret_revision.unwrap_or(0),
    });
    if let (Some(view), Value::Object(extra)) = (view.as_object_mut(), openid_view(&openid)) {
        view.extend(extra);
    }
    // Addendum F: generation and flags only, never a value.
    if let (Some(view), Value::Object(extra)) = (view.as_object_mut(), credentials_view) {
        view.extend(extra);
    }
    view["watch_revision"] = json!(settings.watch.revision);
    view["group_watch_revision"] = json!(settings.group_watch.revision);
    view["groups"] = json!(settings.groups.view());
    view["group_roster_revision"] = json!(settings.groups.revision);
    view["card_font"] = json!(notify::card_font::status_lossy(store));
    if view["openid_rebind"] == json!(true) {
        view["openid_set"] = json!(false);
    }
    // The provider cards and the assistant memory. A card echoes its name and
    // address — the panel has to show what it edits — but only `api_key_set`
    // stands in for the key, so a screenshot cannot leak a secret.
    // Every memory row carries the roster's display name for its group, so the
    // panel can show which group a row belongs to instead of a bare id.
    let group_names: std::collections::HashMap<u32, String> = settings
        .groups
        .groups
        .iter()
        .map(|entry| (entry.local_id, entry.display()))
        .collect();
    let live_groups: Vec<(String, u32, String)> = settings
        .groups
        .groups
        .iter()
        .filter(|entry| !entry.openid.is_empty())
        .map(|entry| (entry.openid.clone(), entry.local_id, entry.display()))
        .collect();
    let (search_keys, _) = crate::notify::store::load_llm_search_keys(store).unwrap_or_default();
    let (decide_key, _) = crate::notify::store::load_llm_decide_key(store).unwrap_or_default();
    let (memory, members, memory_stamp) = llm_api::long_memory_view(store, &group_names);
    view["llm"] = json!({
        "providers": llm_api::providers_view(&llm_config, &settings.llm_providers),
        "memory": memory,
        "memory_stamp": memory_stamp,
        "memory_knobs": llm_config.memory.sanitized(),
        "members": members,
        "personas": llm_api::personas_view(store),
        "search": llm_api::search_view(&llm_config.search, &search_keys),
        "tools": {
            "kb_search_enabled": llm_config.tools.kb_search_enabled,
            "kb_max_uses": llm_config.tools.kb_uses(),
            "meme_glossary_enabled": llm_config.tools.meme_glossary_enabled,
            "meme_lookup_enabled": llm_config.tools.meme_lookup_enabled,
        },
        "kb_stats": crate::notify::llm::tools::kb_stats::view(),
        "meme_stats": crate::notify::llm::tools::meme_stats::view(),
        "memes": crate::notify::llm::meme::list_view(store),
        "knowledge": crate::notify::llm::knowledge::SourcePlan::of(&llm_config).rows(store),
        "knowledge_sources": llm_config.sources(),
        "packs": crate::notify::llm::packs::list_view(store),
        "decide": llm_api::decide_view(&llm_config.decide, &decide_key),
        "comment_live": llm_config.comment_live,
        "comment_grace_secs": llm_config.comment_grace_secs,
        "post_bot_judge_secs": llm_config.post_bot_judge_secs(),
        "stickers": llm_api::stickers_view(store),
        "participation": llm_api::participation_view(
            crate::app_state::AppState::current().notify_book(),
            &live_groups,
            crate::storage::now(),
        ),
    });
    Ok(view)
}

pub(crate) fn shared_settings_view(store: &crate::storage::Store) -> std::io::Result<Value> {
    let full = settings_view(store)?;
    let mut view = json!({
        "config":{"llm":full["config"]["llm"]},
        "revision":full["revision"],
        "secret_revision":full["secret_revision"],
        "groups":full["groups"],
        "llm":{},
    });
    for key in [
        "providers",
        "memory",
        "memory_stamp",
        "memory_knobs",
        "members",
        "personas",
        "search",
        "tools",
        "memes",
        "knowledge",
        "knowledge_sources",
        "packs",
        "decide",
    ] {
        if let Some(value) = full["llm"].get(key) {
            view["llm"][key] = value.clone();
        }
    }
    Ok(view)
}

#[cfg(test)]
pub(crate) fn settings_view_for_tests(store: &crate::storage::Store) -> std::io::Result<Value> {
    settings_view(store)
}

/// Channels the 关注列表 picker offers: `channels.json` plus the channels in
/// the current YouTube/Twitch/Niconico settings. Deduped by identity.
pub fn watch_candidates(cfg: Option<&crate::config::Config>) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut push = |platform: &str, id: Option<&str>, name: &str| {
        let Some(id) = id.map(str::trim).filter(|id| !id.is_empty()) else {
            return;
        };
        if notify::config::watch_account_valid(platform, id)
            && seen.insert(notify::config::watch_account_ident(platform, id))
        {
            out.push(json!({"platform":platform,"channel_id":id,"name":name.trim()}));
        }
    };
    if let Ok(channels) = crate::config::channel_snapshot() {
        for channel in &channels.channels {
            push(
                "youtube",
                channel.platforms.youtube.as_deref(),
                &channel.name,
            );
            push("twitch", channel.platforms.twitch.as_deref(), &channel.name);
            push(
                "niconico",
                channel.platforms.niconico.as_deref(),
                channel.niconico_name.as_deref().unwrap_or(&channel.name),
            );
        }
    }
    if let Some(cfg) = cfg {
        push(
            "youtube",
            Some(&cfg.youtube.channel_id),
            &cfg.youtube.channel_name,
        );
        push(
            "twitch",
            Some(&cfg.twitch.channel_id),
            &cfg.twitch.channel_name,
        );
        push(
            "niconico",
            Some(&cfg.niconico.channel_id),
            &cfg.niconico.channel_name,
        );
    }
    out
}

/// Addendum A/C/D read-only fields on GET /api/notify, copied by name from
/// the worker status (never the ledger itself). `config.live_events_enabled`
/// is always present: `NotifyConfig` serializes every field.
pub(crate) fn live_events_view(view: &mut Value, status: &Value) {
    let pending = status
        .get("pending_live_events")
        .cloned()
        .filter(Value::is_array)
        .unwrap_or_else(|| json!([]));
    view["pending_live_events"] = pending;
    let quota = status.get("quota");
    for (key, fallback) in [
        ("wakeup_remaining", json!(0)),
        (
            "wakeup_reserve",
            json!(notify::live_events::WAKEUP_RESERVE_FOR_ALERTS),
        ),
        ("wakeup_next_close_at", Value::Null),
        ("passive_window_open", json!(false)),
    ] {
        view[key] = quota
            .and_then(|quota| quota.get(key))
            .cloned()
            .unwrap_or(fallback);
    }
}

pub(crate) async fn get_notify(
    permit: crate::webui::api::notify_resources::ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
) -> Response {
    let cfg = crate::config::load_config().await.ok();
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || {
            let result = settings_view(&store);
            match result {
                Ok(mut view) => {
                    view["watch_candidates"] = json!(watch_candidates(cfg.as_ref()));
                    live_events_view(&mut view, &notify::status_view());
                    if let Some(cfg) = cfg.as_ref() {
                        let status = notify::status_view();
                        let digest = notify::authority::read_digest(cfg, crate::storage::now());
                        let local_authority = matches!(
                            status.get("authority").and_then(Value::as_str),
                            Some("primary" | "delegate")
                        );
                        if let (_, Some(set)) = readiness_view(&status, &digest, local_authority) {
                            view["writer_openid_set"] = json!(set);
                        }
                    }
                    reply(StatusCode::OK, Some(view), "")
                }
                Err(error) => reply(io_status(&error), None, error.to_string()),
            }
        })
        .await
}
