use super::*;

/// This node's id, as the openid writer records it.
pub(super) async fn local_node_id() -> String {
    crate::config::load_config()
        .await
        .ok()
        .map(|cfg| cfg.cluster.node_id)
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| "local".to_string())
}

pub(crate) fn credentials_status(error: notify::credentials::SaveError) -> StatusCode {
    use notify::credentials::SaveError;
    match error {
        SaveError::Conflict { .. } | SaveError::HolderMoved | SaveError::WatchConflict { .. } => {
            StatusCode::CONFLICT
        }
        SaveError::Invalid | SaveError::WatchBaseRequired => StatusCode::BAD_REQUEST,
        SaveError::HolderUnreachable | SaveError::HolderNotConnected => {
            StatusCode::SERVICE_UNAVAILABLE
        }
        SaveError::Store => StatusCode::INTERNAL_SERVER_ERROR,
        SaveError::HolderRefused { .. } | SaveError::ForwardRefused => StatusCode::CONFLICT,
        SaveError::HolderBadReply => StatusCode::UNPROCESSABLE_ENTITY,
        SaveError::MembershipChanging => StatusCode::CONFLICT,
    }
}

/// A refusal of this node's own save (browser-facing). The pre-commit
/// refusals carry `outcome: "not_sent"`; store failures and the rest keep
/// their old body.
pub(super) fn credentials_refused(error: notify::credentials::SaveError) -> Response {
    reply(
        credentials_status(error),
        Some(local_refusal_data(error)),
        error.message(),
    )
}

/// `refusal_data`, plus `outcome: "not_sent"` for a refusal that is decided
/// before anything commits (the transaction rolled back or never started).
pub(super) fn local_refusal_data(error: notify::credentials::SaveError) -> Value {
    use notify::credentials::SaveError;
    let mut data = refusal_data(error);
    if matches!(
        error,
        SaveError::Conflict { .. }
            | SaveError::WatchConflict { .. }
            | SaveError::HolderMoved
            | SaveError::WatchBaseRequired
            | SaveError::Invalid
    ) {
        data["outcome"] = json!("not_sent");
    }
    data
}

#[cfg(test)]
pub(crate) fn credentials_refused_for_tests(error: notify::credentials::SaveError) -> Response {
    credentials_refused(error)
}

/// `{code, current_generation?, current_revision?, holder_status?}`.
pub(super) fn refusal_data(error: notify::credentials::SaveError) -> Value {
    use notify::credentials::SaveError;
    let mut data = json!({ "code": error.code() });
    if let SaveError::Conflict { current } = error {
        data["current_generation"] = json!(current);
    }
    if let SaveError::WatchConflict { current, .. } = error {
        data["current_revision"] = json!(current);
    }
    if let SaveError::HolderRefused { status } = error {
        data["holder_status"] = json!(status);
    }
    data
}

/// A forwarded save that did not commit. Every such answer carries
/// `outcome` (`not_sent` / `unknown`, see `SaveError::forward_outcome`).
/// The forwarding errors also name the holder node (its id, never its
/// address) so the panel can say which node refused; the holder's own codes
/// keep their usual body and message.
pub(crate) fn forward_refused(holder: &str, error: notify::credentials::SaveError) -> Response {
    let mut data = refusal_data(error);
    data["outcome"] = json!(error.forward_outcome());
    let message = if error.forwarding() {
        data["node"] = json!(holder);
        format!("{}（节点 {holder}）", error.message())
    } else {
        error.message().to_string()
    };
    reply(credentials_status(error), Some(data), message)
}

/// Rule 1: 400 for a save or 清除
/// without a top-level `base_generation`.
pub(crate) fn base_generation_required() -> Response {
    reply(
        StatusCode::BAD_REQUEST,
        Some(json!({ "code": "base_generation_required", "outcome": "not_sent" })),
        "Reload the settings and save again.",
    )
}

/// Addendum F: split the AppID/AppSecret part out of a settings update.
/// `None` when the update changes neither. The AppID counts as changed
/// only when it differs from the saved one.
pub fn credential_part(
    store: &crate::storage::Store,
    update: &UpdateNotify,
) -> std::io::Result<Option<notify::credentials::CredentialSave>> {
    let (current, _) = store::load_config(store)?;
    // F rule 16: absent or null = unchanged; an explicitly empty value is
    // still a 400 (the AppID cannot be cleared, rev 2 item 14).
    let appid = update
        .config
        .as_ref()
        .and_then(|patch| patch.pointer("/qq/app_id"))
        .filter(|value| !value.is_null())
        .map(|value| value.as_str().unwrap_or(" ").trim().to_string())
        .filter(|appid| appid.is_empty() || *appid != current.qq.app_id.trim());
    let save = notify::credentials::CredentialSave {
        base_generation: update.base_generation,
        appid,
        appsecret: update
            .app_secret
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        clear_appsecret: update.clear_app_secret,
        watch: None,
        group_watch: None,
    };
    Ok(save.is_change().then_some(save))
}

/// Remove the parts `credential_part` took, so `apply_update` saves only
/// the rest of the settings. Returns whether anything else is left.
pub(crate) fn strip_credentials(update: &mut UpdateNotify) -> bool {
    if let Some(Value::Object(qq)) = update.config.as_mut().and_then(|patch| patch.get_mut("qq")) {
        qq.remove("app_id");
    }
    // Only the credential values: the openid in the same PUT is still
    // saved with the rest (wiping it here would drop it silently).
    if let Some(secret) = update.app_secret.as_mut() {
        zeroize::Zeroize::zeroize(secret);
    }
    update.app_secret = None;
    update.clear_app_secret = false;
    let config_rest = match update.config.as_ref() {
        None | Some(Value::Null) => false,
        Some(Value::Object(patch)) => patch
            .iter()
            .any(|(key, value)| key != "qq" || value.as_object().is_none_or(|qq| !qq.is_empty())),
        // Retain malformed config for validation; it cannot silently vanish
        // just because this PUT also includes valid credentials.
        Some(_) => true,
    };
    if !config_rest {
        // A credentials-only PUT (no config, `{}` or `{"qq":{}}`) saves no
        // settings, so it needs no `expected_revision`.
        update.config = None;
    }
    config_rest
        || update
            .admin_openid
            .as_deref()
            .is_some_and(|openid| !openid.trim().is_empty())
}

/// One follow list in this PUT, already migrated and validated against this
/// node's catalog. `None` when the body does not include that list.
pub(crate) fn watch_part(
    store: &crate::storage::Store,
    update: &UpdateNotify,
    list: notify::watch_sync::List,
) -> Result<Option<notify::watch_sync::WatchSave>, UpdateError> {
    use notify::watch_sync::List;
    let member = list.member();
    let Some(patch) = update
        .config
        .as_ref()
        .filter(|patch| patch.get(member).is_some())
    else {
        return Ok(None);
    };
    let (current, _) = store::load_config(store).map_err(store_error)?;
    let desired = updated_config(store, &current, patch)?;
    let watch = match list {
        List::Private => desired.watch,
        List::Group => desired.group_watch,
    };
    Ok(Some(notify::watch_sync::WatchSave {
        base_revision: match list {
            List::Private => update.base_watch_revision,
            List::Group => update.base_group_watch_revision,
        },
        enabled: watch.enabled,
        channels: watch.channels,
    }))
}

/// Drop one follow list so a local preference write cannot replace a list the
/// holder just committed. Returns whether the member was removed.
pub(crate) fn strip_watch(update: &mut UpdateNotify, member: &str) -> bool {
    let Some(config) = update.config.as_mut() else {
        return false;
    };
    let Some(object) = config.as_object_mut() else {
        return false;
    };
    let removed = object.remove(member).is_some();
    if object.is_empty() {
        update.config = None;
    }
    removed
}

/// The gateway holder from this node's heartbeat view.
pub(super) async fn current_holder(local: &str) -> notify::credentials::Holder {
    let Ok(cfg) = crate::config::load_config().await else {
        return notify::credentials::Holder::Nobody;
    };
    if !cfg.cluster.enabled {
        return notify::credentials::Holder::Nobody;
    }
    let digest = notify::authority::read_digest(&cfg, crate::storage::now());
    notify::credentials::pick_holder(local, notify::local_gateway_held(), &digest.nodes)
}

/// 400 for a group list save without `base_group_watch_revision`.
pub(super) fn group_watch_base_required() -> Response {
    reply(
        StatusCode::BAD_REQUEST,
        Some(json!({"code":"group_watch_base_required","outcome":"not_sent"})),
        "缺少 base_group_watch_revision",
    )
}

pub(crate) async fn update_notify(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(update): Json<UpdateNotify>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return reply(io_status(&error), None, error.to_string()),
    };
    let cleared = update.clear_app_secret
        && update
            .app_secret
            .as_deref()
            .is_none_or(|s| s.trim().is_empty());
    let node_id = local_node_id().await;
    let openid_changed = update
        .admin_openid
        .as_deref()
        .is_some_and(|openid| !openid.trim().is_empty());
    let push_store = Arc::clone(&store);
    let push_node = node_id.clone();
    let mut update = update;
    // Addendum F: the AppID/AppSecret go to the gateway holder first. If
    // that fails nothing else is saved; the values are never echoed.
    // The follow list uses the same holder, then the same member copy.
    let credentials = match credential_part(&store, &update) {
        Ok(part) => part,
        Err(error) => {
            update.wipe();
            return reply(io_status(&error), None, error.to_string());
        }
    };
    let watch = match watch_part(&store, &update, notify::watch_sync::List::Private) {
        Ok(part) => part,
        Err(error) => {
            update.wipe();
            return error.into_response();
        }
    };
    let group_watch = match watch_part(&store, &update, notify::watch_sync::List::Group) {
        Ok(part) => part,
        Err(error) => {
            update.wipe();
            return error.into_response();
        }
    };
    if watch
        .as_ref()
        .is_some_and(|save| save.base_revision.is_none())
    {
        update.wipe();
        return credentials_refused(notify::credentials::SaveError::WatchBaseRequired);
    }
    if group_watch
        .as_ref()
        .is_some_and(|save| save.base_revision.is_none())
    {
        update.wipe();
        return group_watch_base_required();
    }
    // The holder, or the local step, writes a list. Leaving it in the
    // preference patch would not bump the revision and could replace a list
    // just pulled back.
    if watch.is_some() {
        strip_watch(&mut update, "watch");
    }
    if group_watch.is_some() {
        strip_watch(&mut update, "group_watch");
    }
    let mut credentials_pushed = false;
    let mut local_credentials: Option<store::CredentialsStep> = None;
    let mut local_watch: Option<store::WatchStep> = None;
    let mut local_group_watch: Option<store::WatchStep> = None;
    let holder = current_holder(&node_id).await;
    let link = notify::openid_sync::SignedLink::new(Arc::clone(&store), node_id.clone());
    let forward_watch = match &holder {
        notify::credentials::Holder::Peer(_) => watch.clone(),
        _ => None,
    };
    let forward_group = match &holder {
        notify::credentials::Holder::Peer(_) => group_watch.clone(),
        _ => None,
    };
    let watch_locally = if forward_watch.is_some() { None } else { watch };
    let group_locally = if forward_group.is_some() {
        None
    } else {
        group_watch
    };
    if credentials.is_some() || forward_watch.is_some() || forward_group.is_some() {
        if let Some(save) = credentials.as_ref() {
            if let Err(error) = notify::credentials::validate_save(save) {
                update.wipe();
                return credentials_refused(error);
            }
            if notify::credentials::base_generation_missing(save) {
                update.wipe();
                return base_generation_required();
            }
            strip_credentials(&mut update);
        }
        match &holder {
            notify::credentials::Holder::Local | notify::credentials::Holder::Nobody => {
                // Rev 2 item 15: committed with the rest in ONE transaction.
                if let Some(save) = credentials {
                    local_credentials = Some((save, node_id.clone(), crate::storage::now()));
                    credentials_pushed = true;
                }
                if let Some(watch) = watch_locally {
                    local_watch = Some((
                        notify::watch_sync::List::Private,
                        watch,
                        node_id.clone(),
                        crate::storage::now(),
                    ));
                }
                if let Some(watch) = group_locally {
                    local_group_watch = Some((
                        notify::watch_sync::List::Group,
                        watch,
                        node_id.clone(),
                        crate::storage::now(),
                    ));
                }
            }
            notify::credentials::Holder::Peer(peer) => {
                // Validate and pin local preferences before the holder
                // commits. Only credential-only revision bumps may rebase.
                let mut save = credentials.unwrap_or_default();
                save.watch = forward_watch;
                save.group_watch = forward_group;
                let check_store = Arc::clone(&store);
                let check_node = node_id.clone();
                let check_peer = peer.clone();
                let checked = tokio::task::spawn_blocking(move || {
                    let result =
                        forwarded::prepare(&check_store, &update, &check_node, &check_peer);
                    update.wipe();
                    result
                })
                .await
                .unwrap_or_else(|_| {
                    Err(UpdateError::Status(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "通知设置保存失败".to_string(),
                    ))
                });
                let settings = match checked {
                    Ok(settings) => settings,
                    Err(error) => return error.into_response(),
                };
                let outcome = notify::credentials::save(
                    &store,
                    &link,
                    &notify::credentials::Holder::Peer(peer.clone()),
                    &save,
                    &node_id,
                    crate::storage::now(),
                )
                .await;
                drop(save);
                let outcome = match outcome {
                    Ok(outcome) => outcome,
                    Err(error) => return forward_refused(peer, error),
                };
                if outcome.changed {
                    tracing::info!(
                        "QQ 通知机器人凭据已由节点 {} 保存 (generation {})",
                        peer,
                        outcome.generation
                    );
                }
                if outcome.watch_changed {
                    tracing::info!(
                        "QQ 通知关注列表已由节点 {} 保存 (revision {})",
                        peer,
                        outcome.watch_revision.unwrap_or(0)
                    );
                }
                let completed =
                    forwarded::complete(Arc::clone(&store), &link, peer, outcome, settings, |_| {
                        Ok(())
                    })
                    .await;
                if completed.cache_ready {
                    let _ = notify::send_command(Command::Reload);
                } else {
                    tracing::warn!("QQ 通知已由节点 {} 保存，本节点同步待重试", peer);
                    notify::openid_sync::spawn_pull(Arc::clone(&store), node_id.clone());
                }
                return completed.into_response(cleared);
            }
        }
    } else {
        if let Some(watch) = watch_locally {
            local_watch = Some((
                notify::watch_sync::List::Private,
                watch,
                node_id.clone(),
                crate::storage::now(),
            ));
        }
        if let Some(watch) = group_locally {
            local_group_watch = Some((
                notify::watch_sync::List::Group,
                watch,
                node_id.clone(),
                crate::storage::now(),
            ));
        }
    }
    let meta_before = |list| notify::watch_sync::load_meta(list, &store).ok();
    let watch_before = local_watch
        .is_some()
        .then(|| meta_before(notify::watch_sync::List::Private))
        .flatten();
    let group_before = local_group_watch
        .is_some()
        .then(|| meta_before(notify::watch_sync::List::Group))
        .flatten();
    let result = tokio::task::spawn_blocking(move || {
        let result = apply_with_watch(
            &store,
            &update,
            &node_id,
            &|| notify::check_writer("修改管理员 openid"),
            local_credentials,
            local_watch,
            local_group_watch,
            |_| Ok(()),
        );
        update.wipe();
        result
    })
    .await
    .unwrap_or_else(|_| {
        // The task may have failed before or after its commit.
        Err(UpdateError::AfterCommit(Box::new(UpdateError::Status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "通知设置保存失败".to_string(),
        ))))
    });
    match result {
        Ok(view) => {
            let _ = notify::send_command(Command::Reload);
            let list_changed = |list, before: Option<notify::watch_sync::WatchMeta>| {
                before.is_some_and(|before| {
                    notify::watch_sync::load_meta(list, &push_store)
                        .is_ok_and(|meta| meta.revision != before.revision)
                })
            };
            let watch_changed = list_changed(notify::watch_sync::List::Private, watch_before);
            let group_changed = list_changed(notify::watch_sync::List::Group, group_before);
            if openid_changed || credentials_pushed || watch_changed || group_changed {
                // 1b / F: the new set goes to every current member.
                notify::openid_sync::spawn_push(push_store, push_node);
            }
            reply(
                StatusCode::OK,
                Some(view),
                if cleared {
                    "AppSecret 已清除"
                } else {
                    "通知设置已保存"
                },
            )
        }
        Err(error) => error.into_response(),
    }
}
