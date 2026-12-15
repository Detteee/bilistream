//! Identity-only account management endpoints for the configuration view.

use super::notify::{forbidden_origin, mutation_allowed};
use super::ApiResponse;
use crate::bilibili_accounts::{self as accounts, Role};
use crate::danmaku_bot::account as bot_account;
use crate::webui::listen::{AuthGeneration, AuthState};
use crate::AppState;
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{io, sync::Arc};

fn success(value: Value) -> Response {
    ApiResponse {
        success: true,
        data: Some(value),
        message: None,
    }
    .into_response()
}

fn failure(error: io::Error) -> Response {
    let status = match error.kind() {
        io::ErrorKind::WouldBlock => StatusCode::CONFLICT,
        io::ErrorKind::PermissionDenied => StatusCode::FORBIDDEN,
        io::ErrorKind::InvalidInput | io::ErrorKind::InvalidData => StatusCode::BAD_REQUEST,
        io::ErrorKind::NotFound => StatusCode::NOT_FOUND,
        _ => StatusCode::SERVICE_UNAVAILABLE,
    };
    (
        status,
        ApiResponse::<Value> {
            success: false,
            data: None,
            message: Some(error.to_string()),
        },
    )
        .into_response()
}

fn admission(
    auth: &Arc<AuthState>,
    headers: &HeaderMap,
    generation: &Option<Extension<AuthGeneration>>,
) -> accounts::AdmissionCheck {
    let auth = Arc::clone(auth);
    let headers = headers.clone();
    let generation = generation.as_ref().map(|Extension(value)| *value);
    Arc::new(move || auth.browser_mutation_allowed(&headers, generation))
}

async fn initialize(state: &AppState) -> io::Result<Arc<crate::storage::Store>> {
    let store = crate::storage::global()?;
    if store.revision(accounts::RECORD)?.is_none() {
        let upload_login = if crate::uploads::sg_config().is_some() && !state.uploads().preview() {
            match state.uploads().queue().await {
                Ok(queue) => queue.legacy_login().await.ok(),
                Err(_) => None,
            }
        } else {
            None
        };
        let target = Arc::clone(&store);
        tokio::task::spawn_blocking(move || accounts::initialize(&target, upload_login))
            .await
            .map_err(|_| io::Error::other("账号列表初始化未完成"))??;
    }
    Ok(store)
}

pub(crate) async fn list(State(state): State<AppState>) -> Response {
    match initialize(&state)
        .await
        .and_then(|store| accounts::public_snapshot(&store))
    {
        Ok(snapshot) => success(snapshot),
        Err(error) => failure(error),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RevisionBody {
    expected_revision: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AttemptBody {
    attempt_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveBody {
    attempt_id: String,
    expected_revision: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AssignBody {
    expected_revision: u64,
    role: String,
    account_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemoveBody {
    expected_revision: u64,
    account_id: String,
}

pub(crate) async fn login_begin(
    State(state): State<AppState>,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<RevisionBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let admission = admission(&auth, &headers, &generation);
    let result = async {
        let store = initialize(&state).await?;
        if !admission() {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "登录会话已变化"));
        }
        accounts::begin_login(store, body.expected_revision, admission).await
    }
    .await;
    match result {
        Ok(value) => success(value),
        Err(error) => failure(error),
    }
}

pub(crate) async fn login_poll(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<AttemptBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return failure(error),
    };
    match accounts::poll_login(&store, &body.attempt_id).await {
        Ok(value) => success(value),
        Err(error) => failure(error),
    }
}

pub(crate) fn bot_update_context(
    store: &crate::storage::Store,
    uid: u64,
) -> io::Result<Option<(bot_account::WriterGuard, u64)>> {
    if !accounts::bot_is_selected(store, uid)? {
        return Ok(None);
    }
    let cfg = crate::config::load_config_snapshot()
        .map_err(|_| io::Error::other("请先完成转播账号设置"))?;
    let guard = bot_account::WriterGuard::capture(store, &cfg)?;
    let revision = store.revision(bot_account::RECORD)?.unwrap_or(0);
    Ok(Some((guard, revision)))
}

pub(crate) async fn login_save(
    State(state): State<AppState>,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<SaveBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let admission = admission(&auth, &headers, &generation);
    let result = async {
        let store = initialize(&state).await?;
        let _upload = state.uploads().upload_link.try_lock().map_err(|_| {
            io::Error::new(
                io::ErrorKind::WouldBlock,
                "正在上传或测速，请完成后再更新账号",
            )
        })?;
        let account = accounts::ready_login(&store, &body.attempt_id, body.expected_revision)?;
        let bot_context = bot_update_context(&store, account.uid)?;
        let target = Arc::clone(&store);
        let attempt_id = body.attempt_id;
        let revision = tokio::task::spawn_blocking(move || {
            accounts::commit_login(
                &target,
                &attempt_id,
                body.expected_revision,
                bot_context,
                admission,
            )
        })
        .await
        .map_err(|_| io::Error::other("保存账号未完成"))??;
        crate::config::bilibili_accounts_committed();
        state.uploads().status.write().await.login_valid = None;
        state.uploads().wake(true);
        Ok::<_, io::Error>(json!({"revision":revision}))
    }
    .await;
    match result {
        Ok(value) => success(value),
        Err(error) => failure(error),
    }
}

pub(crate) async fn login_cancel(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<AttemptBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    accounts::cancel_login(&body.attempt_id);
    success(json!({}))
}

pub(crate) async fn assign(
    State(state): State<AppState>,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<AssignBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let admission = admission(&auth, &headers, &generation);
    let result = async {
        let store = initialize(&state).await?;
        let role = Role::parse(&body.role)?;
        let _upload = matches!(role, Role::Upload)
            .then(|| state.uploads().upload_link.try_lock())
            .transpose()
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "正在上传或测速，请完成后再切换投稿账号",
                )
            })?;
        if matches!(role, Role::Upload) && crate::uploads::sg_config().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "请在 SG 上传节点分配投稿账号",
            ));
        }
        let cfg = crate::config::load_config_snapshot().ok();
        let target = Arc::clone(&store);
        let revision = tokio::task::spawn_blocking(move || {
            accounts::assign_role(
                &target,
                body.expected_revision,
                role,
                body.account_id,
                cfg,
                admission,
            )
        })
        .await
        .map_err(|_| io::Error::other("保存账号用途未完成"))??;
        crate::config::bilibili_accounts_committed();
        state.uploads().status.write().await.login_valid = None;
        state.uploads().wake(true);
        Ok::<_, io::Error>(json!({"revision":revision}))
    }
    .await;
    match result {
        Ok(value) => success(value),
        Err(error) => failure(error),
    }
}

pub(crate) async fn remove(
    State(state): State<AppState>,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<RemoveBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let admission = admission(&auth, &headers, &generation);
    let result = async {
        let store = initialize(&state).await?;
        tokio::task::spawn_blocking(move || {
            accounts::remove_account(&store, body.expected_revision, body.account_id, admission)
        })
        .await
        .map_err(|_| io::Error::other("移除账号未完成"))?
    }
    .await;
    match result {
        Ok(revision) => success(json!({"revision":revision})),
        Err(error) => failure(error),
    }
}
