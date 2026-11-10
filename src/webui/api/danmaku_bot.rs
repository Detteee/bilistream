//! Authenticated account and room controls, isolated from broadcaster setup.
use super::notify::{forbidden_origin, mutation_allowed, reply};
use super::notify_resources::{ResourcePermit, ResourceReadPermit};
use crate::danmaku_bot::{account, policy, transport};
use crate::webui::listen::{AuthGeneration, AuthState};
use axum::{
    http::{HeaderMap, StatusCode},
    response::Response,
    Extension, Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{io, sync::Arc};

fn error(error: io::Error) -> Response {
    if crate::notify::llm::memory::cleanup::is_pending(&error) {
        return reply(
            StatusCode::SERVICE_UNAVAILABLE,
            Some(json!({"code":"memory_cleanup_pending","outcome":"committed"})),
            "记忆已清除，关联知识清理待完成，请重新读取核对",
        );
    }
    let (status, code) = match error.kind() {
        io::ErrorKind::WouldBlock => (StatusCode::CONFLICT, "bili_state_changed"),
        io::ErrorKind::PermissionDenied => (StatusCode::FORBIDDEN, "bili_not_writer"),
        io::ErrorKind::InvalidInput => (StatusCode::BAD_REQUEST, "bili_invalid_input"),
        io::ErrorKind::NotFound => (StatusCode::NOT_FOUND, "bili_not_configured"),
        _ => (StatusCode::SERVICE_UNAVAILABLE, "bili_unavailable"),
    };
    reply(status, Some(json!({"code":code})), error.to_string())
}

fn admission(
    auth: &Arc<AuthState>,
    headers: &HeaderMap,
    generation: &Option<Extension<AuthGeneration>>,
) -> account::AdmissionCheck {
    let auth = Arc::clone(auth);
    let headers = headers.clone();
    let generation = generation.as_ref().map(|Extension(g)| *g);
    Arc::new(move || auth.browser_mutation_allowed(&headers, generation))
}

async fn context() -> io::Result<(Arc<crate::storage::Store>, crate::config::Config)> {
    #[cfg(test)]
    if let Ok(request) = transport::TEST_REQUEST.try_with(Clone::clone) {
        return Ok((request.store, request.cfg));
    }
    let store = crate::storage::global()?;
    let cfg = crate::config::load_config()
        .await
        .map_err(|_| io::Error::other("请先完成主账号和直播间设置"))?;
    Ok((store, cfg))
}

#[cfg(test)]
mod delivery_tests;

pub(crate) async fn get() -> Response {
    let (store, cfg) = match context().await {
        Ok(c) => c,
        Err(e) => return error(e),
    };
    let result = (|| {
        let account = account::status(&store, &cfg)?;
        let (policy, policy_revision) = policy::load(&store)?;
        let memory_link = crate::notify::llm::memory_binding::status(
            &store,
            u64::try_from(cfg.bililive.room).unwrap_or(0),
        )?;
        let active = if cfg.cluster.enabled {
            crate::cluster::cluster_state_read().active_owner.clone()
        } else {
            Some(cfg.cluster.node_id.clone())
        };
        let ai = crate::notify::local_bot_owner();
        let mut assistant = crate::notify::bilibili::status();
        if ai.as_ref().and_then(|owner| owner.selected.as_deref()) != Some(cfg.cluster.node_id.as_str()) {
            assistant["view"] = json!({"enabled":policy.live_view,"ready":false,
                "state":"unavailable","reason":"remote_holder","frames":0,"last_sample_age_secs":null});
        } else {
            assistant["view"]["enabled"] = policy.live_view.into();
        }
        let snapshot = account::snapshot_from(&store, &cfg)?;
        let mut transport = transport::status(
            snapshot.as_ref(),
            u64::try_from(cfg.bililive.room).unwrap_or(0),
            &cfg.cluster.node_id,
        );
        if let Some(snapshot) = snapshot {
            transport["length"] =
                serde_json::to_value(crate::danmaku_bot::transport::length(&snapshot))
                    .map_err(io::Error::other)?;
        }
        Ok::<_, io::Error>(
            json!({"account":account,"policy":policy,"policy_revision":policy_revision,
            "effective_mode":policy.effective_mode(),"memory_link":memory_link,
            "mechanical_node":active,"ai_owner":ai,"transport":transport,
            "assistant":assistant}),
        )
    })();
    match result {
        Ok(data) => reply(StatusCode::OK, Some(data), ""),
        Err(e) => error(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PolicyBody {
    expected_revision: u64,
    policy: policy::Policy,
}

pub(crate) async fn save(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<PolicyBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let (store, cfg) = match context().await {
        Ok(c) => c,
        Err(e) => return error(e),
    };
    let guard = match account::WriterGuard::capture(&store, &cfg) {
        Ok(g) => g.with_admission(admission(&auth, &headers, &generation)),
        Err(e) => return error(e),
    };
    let result = tokio::task::spawn_blocking(move || {
        policy::save(&store, body.expected_revision, body.policy, guard)
    })
    .await;
    match result {
        Ok(Ok(_)) => get().await,
        Ok(Err(e)) => error(e),
        Err(_) => error(io::Error::other("设置保存未完成")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RevisionBody {
    expected_revision: u64,
}

pub(crate) async fn clear(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<RevisionBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let (store, cfg) = match context().await {
        Ok(c) => c,
        Err(e) => return error(e),
    };
    let guard = match account::WriterGuard::capture(&store, &cfg) {
        Ok(g) => g.with_admission(admission(&auth, &headers, &generation)),
        Err(e) => return error(e),
    };
    match tokio::task::spawn_blocking(move || account::clear(&store, body.expected_revision, guard))
        .await
    {
        Ok(Ok(_)) => get().await,
        Ok(Err(e)) => error(e),
        Err(_) => error(io::Error::other("解绑未完成，请确认账号状态")),
    }
}

pub(crate) async fn check(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<RevisionBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let (store, cfg) = match context().await {
        Ok(c) => c,
        Err(e) => return error(e),
    };
    match account::check(
        store,
        &cfg,
        body.expected_revision,
        Some(admission(&auth, &headers, &generation)),
    )
    .await
    {
        Ok(state) => reply(
            StatusCode::OK,
            Some(json!({"state":state})),
            if state == "unavailable" {
                "暂时无法确认登录状态；继续使用上次确认结果"
            } else {
                "账号状态已检查"
            },
        ),
        Err(e) => error(e),
    }
}

pub(crate) async fn login_begin(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<RevisionBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let (store, cfg) = match context().await {
        Ok(c) => c,
        Err(e) => return error(e),
    };
    match account::begin_login(
        store,
        &cfg,
        body.expected_revision,
        admission(&auth, &headers, &generation),
    )
    .await
    {
        Ok(mut data) => {
            let qr = data
                .get("qr_url")
                .and_then(Value::as_str)
                .and_then(|s| super::qr_code_data_url(s).ok());
            let Some(qr) = qr else {
                return error(io::Error::other("二维码生成失败"));
            };
            if let Some(map) = data.as_object_mut() {
                map.remove("qr_url");
                map.insert("qr_image".into(), json!(qr));
            }
            reply(StatusCode::OK, Some(data), "")
        }
        Err(e) => error(e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AttemptBody {
    attempt_id: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CommitBody {
    attempt_id: String,
    expected_revision: u64,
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
        Ok(s) => s,
        Err(e) => return error(e),
    };
    match account::poll_login(store, &body.attempt_id).await {
        Ok(data) => reply(StatusCode::OK, Some(data), ""),
        Err(e) => error(e),
    }
}

pub(crate) async fn login_commit(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<CommitBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(s) => s,
        Err(e) => return error(e),
    };
    match account::commit_login(store, body.attempt_id, body.expected_revision).await {
        Ok(_) => get().await,
        Err(e) => error(e),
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
    match account::cancel_login(&body.attempt_id) {
        Ok(()) => reply(StatusCode::OK, None, "扫码已取消"),
        Err(e) => error(e),
    }
}

pub(crate) async fn sources(permit: ResourceReadPermit) -> Response {
    let store = match crate::storage::global() {
        Ok(s) => s,
        Err(e) => return error(e),
    };
    match permit
        .run(move || crate::notify::llm::knowledge::list(&store))
        .await
    {
        Ok(Ok(docs)) => reply(
            StatusCode::OK,
            Some(
                json!({"documents":docs.iter().map(crate::notify::llm::knowledge::meta_json).collect::<Vec<_>>()}),
            ),
            "",
        ),
        _ => error(io::Error::other("知识来源暂不可用")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviewBody {
    text: String,
}

pub(crate) async fn preview(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<PreviewBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    if body.text.trim().is_empty() || body.text.chars().count() > 2000 {
        return error(io::Error::new(
            io::ErrorKind::InvalidInput,
            "请输入 1–2000 字的问题",
        ));
    }
    let (store, cfg) = match context().await {
        Ok(c) => c,
        Err(e) => return error(e),
    };
    let Ok(room) = u64::try_from(cfg.bililive.room) else {
        return error(io::Error::other("直播间尚未就绪"));
    };
    let capability = account::snapshot_from(&store, &cfg)
        .ok()
        .flatten()
        .map(|snapshot| transport::length(&snapshot));
    let limit = capability
        .as_ref()
        .map_or(crate::danmaku_bot::text::UNKNOWN_LENGTH, |c| c.units);
    match permit
        .run(move || {
            let mut result = crate::notify::bilibili::preview(&store, room, &body.text)?;
            result["rendered"] = json!(crate::danmaku_bot::text::render(&body.text, limit));
            result["length"] = json!(capability);
            Ok::<_, io::Error>(result)
        })
        .await
    {
        Ok(Ok(data)) => reply(StatusCode::OK, Some(data), "未调用模型，也未发送弹幕"),
        Ok(Err(e)) => error(e),
        Err(_) => error(io::Error::other("预览未完成")),
    }
}

pub(crate) async fn memory(permit: ResourceReadPermit) -> Response {
    let (store, cfg) = match context().await {
        Ok(c) => c,
        Err(e) => return error(e),
    };
    let Ok(room) = u64::try_from(cfg.bililive.room) else {
        return error(io::Error::other("直播间尚未就绪"));
    };
    match permit
        .run(move || crate::notify::bilibili::memory_view(&store, room))
        .await
    {
        Ok(Ok(data)) => reply(StatusCode::OK, Some(data), ""),
        Ok(Err(e)) => error(e),
        Err(_) => error(io::Error::other("记忆读取未完成")),
    }
}

pub(crate) async fn set_member_name(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<crate::notify::bilibili::MemberNameEdit>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let (store, cfg) = match context().await {
        Ok(context) => context,
        Err(problem) => return error(problem),
    };
    let Ok(room) = u64::try_from(cfg.bililive.room) else {
        return error(io::Error::other("直播间尚未就绪"));
    };
    match crate::notify::bilibili::set_member_name(
        store,
        room,
        body,
        admission(&auth, &headers, &generation),
    )
    .await
    {
        Ok(data) => reply(StatusCode::OK, Some(data), "称呼已保存"),
        Err(problem) => error(problem),
    }
}

pub(crate) async fn clear_memory(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<crate::notify::bilibili::MemoryClear>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let (store, cfg) = match context().await {
        Ok(c) => c,
        Err(e) => return error(e),
    };
    let Ok(room) = u64::try_from(cfg.bililive.room) else {
        return error(io::Error::other("直播间尚未就绪"));
    };
    match crate::notify::bilibili::clear_memory(
        store,
        room,
        body,
        admission(&auth, &headers, &generation),
    )
    .await
    {
        Ok(data) => reply(StatusCode::OK, Some(data), "当前社区记忆已清空"),
        Err(e) => error(e),
    }
}
