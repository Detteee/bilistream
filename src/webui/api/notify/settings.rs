use super::*;

pub(crate) fn save_shared_config(
    auth: crate::webui::api::notify_shared::Mutation,
    llm: Value,
    expected_revision: u64,
) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let store = auth.store();
    let update = UpdateNotify {
        config: Some(json!({"llm":llm})),
        expected_revision: Some(expected_revision),
        ..Default::default()
    };
    let current = auth.guard();
    let result = apply_update_with(&store, &update, "panel", &|| Ok(()), None, move |_| {
        if current() {
            Ok(())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "共用设置的保存节点已变化",
            ))
        }
    });
    match result {
        Ok(_) => match shared_settings_view(&store) {
            Ok(view) => reply(StatusCode::OK, Some(view), ""),
            Err(_) => reply(
                StatusCode::SERVICE_UNAVAILABLE,
                Some(json!({"outcome":"committed"})),
                "设置已保存，请重新读取核对",
            ),
        },
        Err(error) => error.into_response(),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct UpdateNotify {
    /// Partial `NotifyConfig` (JSON merge patch onto the saved value).
    pub config: Option<Value>,
    /// The `revision` from GET; omitted means "no config change".
    pub expected_revision: Option<u64>,
    /// New AppSecret; empty or missing leaves it unchanged.
    pub app_secret: Option<String>,
    pub clear_app_secret: bool,
    pub expected_secret_revision: Option<u64>,
    /// New admin openid (write-only); empty or missing leaves it unchanged.
    pub admin_openid: Option<String>,
    /// The `openid_revision` from GET; required with `admin_openid`.
    pub expected_openid_revision: Option<u64>,
    /// Addendum F: the `credentials_generation` from GET. A stale value is
    /// 409 `credentials_conflict` when the AppID or AppSecret changes.
    pub base_generation: Option<u64>,
    /// The `watch_revision` from GET. Required when `config.watch` is present.
    /// A stale value is 409 `watch_conflict`.
    pub base_watch_revision: Option<u64>,
    /// The `group_watch_revision` from GET. Required when `config.group_watch`
    /// is present. A stale value is 409 `group_watch_conflict`.
    pub base_group_watch_revision: Option<u64>,
}

impl UpdateNotify {
    /// Wipe the write-only values once the update was applied or refused.
    pub(super) fn wipe(&mut self) {
        if let Some(secret) = self.app_secret.as_mut() {
            zeroize::Zeroize::zeroize(secret);
        }
        if let Some(openid) = self.admin_openid.as_mut() {
            zeroize::Zeroize::zeroize(openid);
        }
    }
}

/// Why an update was not applied.
#[derive(Debug)]
pub enum UpdateError {
    /// 400 / 500 with `data: null`.
    Status(StatusCode, String),
    ProfileTooLarge,
    /// A settings field the panel can keep focused without discarding drafts.
    InvalidField(&'static str, String),
    /// 409 with `data.code`.
    Refused(Refusal),
    /// Addendum F refusal (`credentials_conflict` …).
    Credentials(notify::credentials::SaveError),
    /// Channel watch validation, with a stable code and field path.
    Watch(notify::config::WatchError),
    /// A step failed after part or all of the save may already have been
    /// committed. Same status, code and message as the inner error, plus
    /// `outcome: "unknown"` so the panel never says nothing was saved.
    AfterCommit(Box<UpdateError>),
}

impl UpdateError {
    pub(crate) fn into_response(self) -> Response {
        let (status, data, message) = self.parts();
        reply(status, data, message)
    }

    pub(super) fn parts(self) -> (StatusCode, Option<Value>, String) {
        match self {
            UpdateError::ProfileTooLarge => (
                StatusCode::BAD_REQUEST,
                Some(json!({"code":"profile_too_large"})),
                notify::bot_profile::too_large().to_string(),
            ),
            UpdateError::Status(status, message) => (status, None, message),
            UpdateError::InvalidField(field, message) => (
                StatusCode::BAD_REQUEST,
                Some(json!({"code":"invalid_field", "field":field})),
                message,
            ),
            UpdateError::Refused(refusal) => {
                (StatusCode::CONFLICT, Some(refusal.data), refusal.message)
            }
            UpdateError::Credentials(error) => (
                credentials_status(error),
                Some(local_refusal_data(error)),
                error.message().to_string(),
            ),
            UpdateError::Watch(error) => (
                StatusCode::BAD_REQUEST,
                Some(json!({"code":error.code,"field":error.field})),
                error.message,
            ),
            UpdateError::AfterCommit(inner) => {
                let (status, data, message) = inner.parts();
                (status, Some(outcome_unknown(data)), message)
            }
        }
    }

    #[cfg(test)]
    pub(super) fn status(&self) -> StatusCode {
        match self {
            UpdateError::Status(status, _) => *status,
            UpdateError::ProfileTooLarge => StatusCode::BAD_REQUEST,
            UpdateError::InvalidField(_, _) => StatusCode::BAD_REQUEST,
            UpdateError::Refused(_) => StatusCode::CONFLICT,
            UpdateError::Credentials(error) => credentials_status(*error),
            UpdateError::Watch(_) => StatusCode::BAD_REQUEST,
            UpdateError::AfterCommit(inner) => inner.status(),
        }
    }
}

/// `data` with `outcome: "unknown"` (an object is created when absent).
pub(super) fn outcome_unknown(data: Option<Value>) -> Value {
    let mut data = match data {
        Some(Value::Object(map)) => Value::Object(map),
        _ => json!({}),
    };
    data["outcome"] = json!("unknown");
    data
}

/// Store errors: a stale revision is a `revision_conflict` refusal.
pub(super) fn store_error(error: std::io::Error) -> UpdateError {
    if notify::bot_profile::is_too_large(&error) {
        return UpdateError::ProfileTooLarge;
    }
    if let Some(refusal) = notify::bot_profile::refusal(&error) {
        return UpdateError::Refused(refusal);
    }
    if let Some(failed) = notify::credentials::save_failed(&error) {
        return UpdateError::Credentials(failed);
    }
    match store::revision_conflict(&error) {
        Some(conflict) => UpdateError::Refused(Refusal::revision_conflict(conflict.current)),
        None => UpdateError::Status(io_status(&error), error.to_string()),
    }
}

pub(in crate::webui::api) fn store_error_reply(error: std::io::Error) -> Response {
    if notify::bot_profile::is_too_large(&error) {
        return reply(
            StatusCode::BAD_REQUEST,
            Some(json!({"code":"profile_too_large"})),
            error.to_string(),
        );
    }
    match notify::bot_profile::refusal(&error) {
        Some(refusal) => refused(refusal),
        None => reply(io_status(&error), None, error.to_string()),
    }
}

pub(super) fn merge(target: &mut Value, patch: &Value) {
    match (target, patch) {
        (Value::Object(target), Value::Object(patch)) => {
            for (key, value) in patch {
                if value.is_null() {
                    target.insert(key.clone(), Value::Null);
                } else {
                    merge(target.entry(key.clone()).or_insert(Value::Null), value);
                }
            }
        }
        (target, patch) => *target = patch.clone(),
    }
}

/// Shared by local and forwarded saves: strip read-only metadata, then
/// validate. A body in the pre-migration watch shape fails validation.
pub(crate) fn updated_config(
    store: &crate::storage::Store,
    current: &NotifyConfig,
    patch: &Value,
) -> Result<NotifyConfig, UpdateError> {
    let catalog = notify::config::WatchCatalog::load(store).map_err(store_error)?;
    let mut value = serde_json::to_value(current).map_err(|_| {
        UpdateError::Status(StatusCode::INTERNAL_SERVER_ERROR, "通知设置无法读取".into())
    })?;
    let mut patch = patch.clone();
    if let Some(qq) = patch.get_mut("qq").and_then(Value::as_object_mut) {
        qq.remove("appid_set");
        qq.remove("app_id_hint");
        if qq.get("app_id").is_some_and(Value::is_null) {
            qq.remove("app_id");
        }
    }
    // The provider cards are written by `PUT /api/notify/llm/providers`, in one
    // transaction with their sealed keys. A whole-state PUT that echoed the
    // view back must not overwrite them here — the two would disagree.
    if let Some(llm) = patch.get_mut("llm").and_then(Value::as_object_mut) {
        llm.remove("providers");
        llm.remove("catalogs");
        for (key, field) in [
            ("planner_routes", "llm.planner_routes"),
            ("image_generation", "llm.image_generation"),
        ] {
            if llm.get(key).is_some() {
                return Err(UpdateError::InvalidField(
                    field,
                    "请在图片生成插件中保存此设置".into(),
                ));
            }
        }
        if let Some(value) = llm.get("reply_routes") {
            let field = "llm.reply_routes";
            let routes: Vec<notify::config::ModelRoute> = serde_json::from_value(value.clone())
                .map_err(|_| {
                    UpdateError::InvalidField(field, "模型路由组需要完整的提供商和型号列表".into())
                })?;
            notify::config::validate_model_routes(&routes)
                .map_err(|message| UpdateError::InvalidField(field, message))?;
        }
        if llm.get("talk").is_some_and(|value| {
            serde_json::from_value::<notify::config::Talk>(value.clone()).is_err()
        }) {
            return Err(UpdateError::InvalidField(
                "llm.talk",
                "插话意愿应为 0–100 的整数".into(),
            ));
        }
        if llm.get("reply_tasks_per_hour").is_some_and(|value| {
            !value.is_null()
                && !value
                    .as_u64()
                    .is_some_and(|limit| (1..=600).contains(&limit))
        }) {
            return Err(UpdateError::InvalidField(
                "llm.reply_tasks_per_hour",
                "回话任务启动上限应为每群每小时 1–600 次，或关闭限制".into(),
            ));
        }
    }
    let watch_saved = patch.get("watch").is_some();
    let group_saved = patch.get("group_watch").is_some();
    if let Some(sources) = patch
        .get("llm")
        .and_then(|llm| llm.get("knowledge_sources"))
    {
        if let Some(llm) = value.get_mut("llm").and_then(Value::as_object_mut) {
            llm.insert("knowledge_sources".into(), sources.clone());
        }
    }
    merge(&mut value, &patch);
    let mut parsed: NotifyConfig =
        serde_json::from_value(value).map_err(|_| match (watch_saved, group_saved) {
            (_, true) => UpdateError::Watch(notify::config::WatchError::invalid_group()),
            (true, false) => UpdateError::Watch(notify::config::WatchError::invalid()),
            _ => UpdateError::Status(StatusCode::BAD_REQUEST, "通知设置格式无效".into()),
        })?;
    parsed.qq.app_id = parsed.qq.app_id.trim().to_string();
    parsed.llm.vision_model = parsed.llm.vision_model.trim().to_string();
    parsed.llm.vision_provider = parsed.llm.vision_provider.trim().to_string();
    if !(1..=30).contains(&parsed.llm.image_extra_hourly) {
        return Err(UpdateError::InvalidField(
            "llm.image_extra_hourly",
            "图片收集的额外 Image View 额度应为每小时 1–30 次".into(),
        ));
    }
    if parsed.llm.vision_provider.is_empty() != parsed.llm.vision_model.is_empty() {
        return Err(UpdateError::InvalidField(
            "llm.vision_model",
            "Image View 模型需要同时选择提供商和型号".into(),
        ));
    }
    for channel in &mut parsed.watch.channels {
        channel.normalize();
    }
    for channel in &mut parsed.group_watch.channels {
        channel.normalize();
    }
    notify::config::validate_watch(&parsed.watch, &catalog, &current.watch)
        .map_err(UpdateError::Watch)?;
    if group_saved {
        notify::config::validate_group_watch(&parsed.group_watch, &catalog, &current.group_watch)
            .map_err(UpdateError::Watch)?;
    }
    validate(&parsed).map_err(|message| UpdateError::Status(StatusCode::BAD_REQUEST, message))?;
    Ok(parsed)
}

/// Apply a settings update. Separate from the handler for tests; `writer`
/// is the single-writer check, consulted only when the body sets the openid.
///
/// Check order (contract): body validation (400), writer (409 `no_writer` /
/// `not_owner`), then revisions (409 `revision_conflict`). Config, AppSecret
/// and openid then land in ONE store transaction (review L7): all or none.
#[cfg(test)]
pub fn apply_update(
    store: &crate::storage::Store,
    update: &UpdateNotify,
    node_id: &str,
    writer: &dyn Fn() -> Result<(), Refusal>,
) -> Result<Value, UpdateError> {
    apply_update_with(store, update, node_id, writer, None, |_| Ok(()))
}

/// Sentinel that rolls a dry-run transaction back after every check.
#[derive(Debug)]
pub(super) struct DryRun;
impl std::fmt::Display for DryRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("dry run")
    }
}
impl std::error::Error for DryRun {}

/// Every check of `apply_update` (validation, writer, revisions) inside a
/// transaction that is then rolled back. Nothing is written.
pub fn check_update(
    store: &crate::storage::Store,
    update: &UpdateNotify,
    node_id: &str,
    writer: &dyn Fn() -> Result<(), Refusal>,
) -> Result<(), UpdateError> {
    let result = apply_update_with(store, update, node_id, writer, None, |_| {
        Err(std::io::Error::other(DryRun))
    });
    match result {
        Err(UpdateError::Status(_, message)) if message == "dry run" => Ok(()),
        Err(error) => Err(error),
        Ok(_) => Ok(()),
    }
}

/// `apply_update` plus the Addendum F credential part, all in ONE store
/// transaction (rev 2 item 15). `after` runs last inside it (tests).
pub fn apply_update_with<G>(
    store: &crate::storage::Store,
    update: &UpdateNotify,
    node_id: &str,
    writer: &dyn Fn() -> Result<(), Refusal>,
    credentials: Option<store::CredentialsStep>,
    after: G,
) -> Result<Value, UpdateError>
where
    G: FnOnce(&mut crate::storage::Transaction<'_>) -> std::io::Result<()> + Send + 'static,
{
    apply_with_watch(
        store,
        update,
        node_id,
        writer,
        credentials,
        None,
        None,
        after,
    )
}

/// Same transaction as `apply_update_with`, plus a follow-list revision bump
/// that patches only `watch` after the AppID write.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_with_watch<G>(
    store: &crate::storage::Store,
    update: &UpdateNotify,
    node_id: &str,
    writer: &dyn Fn() -> Result<(), Refusal>,
    credentials: Option<store::CredentialsStep>,
    watch: Option<store::WatchStep>,
    group_watch: Option<store::WatchStep>,
    after: G,
) -> Result<Value, UpdateError>
where
    G: FnOnce(&mut crate::storage::Transaction<'_>) -> std::io::Result<()> + Send + 'static,
{
    let bad = |message: &str| UpdateError::Status(StatusCode::BAD_REQUEST, message.to_string());
    let secret = update
        .app_secret
        .as_deref()
        .map(str::trim)
        .filter(|secret| !secret.is_empty());
    if secret.is_some_and(|secret| {
        secret.len() > store::MAX_SECRET_LEN || secret.chars().any(char::is_control)
    }) {
        return Err(bad("AppSecret 格式无效"));
    }
    // F rule 16: `qq.app_id: null` means unchanged and the read-only
    // `qq.appid_set` is ignored.
    let cleaned = update
        .config
        .as_ref()
        .filter(|patch| !patch.is_null())
        .map(|patch| {
            let mut patch = patch.clone();
            if let Some(qq) = patch.get_mut("qq").and_then(Value::as_object_mut) {
                qq.remove("appid_set");
                if qq.get("app_id").is_some_and(Value::is_null) {
                    qq.remove("app_id");
                }
            }
            patch
        });
    let patch = cleaned.as_ref();
    if patch.is_some_and(|patch| patch.pointer("/qq/admin_openid").is_some()) {
        // The old unsealed path; the value is never echoed.
        return Err(bad("请在管理员 openid 输入框中填写"));
    }
    let openid = update
        .admin_openid
        .as_deref()
        .map(str::trim)
        .filter(|openid| !openid.is_empty());
    if let Some(openid) = openid {
        notify::config::validate_openid(openid).map_err(|message| bad(&message))?;
        if update.expected_openid_revision.is_none() {
            return Err(bad("缺少 expected_openid_revision"));
        }
    }
    let mut next: Option<(NotifyConfig, u64)> = None;
    if let Some(patch) = patch {
        let (current, _) = store::load_config(store).map_err(store_error)?;
        let parsed = updated_config(store, &current, patch)?;
        // Compared inside the transaction: a stale revision is a 409.
        next = Some((parsed, update.expected_revision.unwrap_or(0)));
    }
    if openid.is_some() {
        writer().map_err(UpdateError::Refused)?;
    }
    let secret_change = match secret {
        Some(secret) => store::SecretChange::Set(zeroize::Zeroizing::new(secret.to_string())),
        None if update.clear_app_secret => store::SecretChange::Clear,
        None => store::SecretChange::Keep,
    };
    let openid_write = openid.map(|openid| store::OpenidWrite {
        change: store::OpenidChange::Set {
            value: zeroize::Zeroizing::new(openid.to_string()),
            via: "manual",
        },
        expected: update.expected_openid_revision,
        writer: node_id.to_string(),
        now: crate::storage::now(),
    });
    store::save_all_with(
        store,
        next.as_ref().map(|(cfg, expected)| (cfg, *expected)),
        secret_change,
        update.expected_secret_revision.unwrap_or(0),
        openid_write,
        credentials,
        watch,
        group_watch,
        |_| Ok(()),
        after,
    )
    .map_err(store_error)?;
    // Committed: a view failure from here on must not read as "nothing saved".
    settings_view(store).map_err(|error| UpdateError::AfterCommit(Box::new(store_error(error))))
}
