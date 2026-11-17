//! Authenticated member reads. Replication commits happen at the pulling node.

use crate::cluster::{danmaku_bot, peer_call::AuthenticatedNode};
use crate::notify::openid_sync;
use crate::storage::Store;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use std::io;
use std::sync::Arc;

fn context(
    store: Arc<Store>,
    peer: Option<Extension<AuthenticatedNode>>,
    headers: &HeaderMap,
) -> io::Result<Arc<Store>> {
    let denied = || io::Error::new(io::ErrorKind::PermissionDenied, "节点签名或权限无效");
    if !openid_sync::inbound_transport_allowed(headers) {
        return Err(denied());
    }
    let Some(Extension(peer)) = peer else {
        return Err(denied());
    };
    if crate::cluster::peer_call::member_node_id(&store, &peer.member_id).as_deref()
        != Some(&peer.node_id)
    {
        return Err(denied());
    }
    let (revision, _) = openid_sync::current_members(&store)?;
    openid_sync::MemberGuard::capture(&store, &peer.node_id, Some(revision))?;
    Ok(store)
}

fn refusal(error: io::Error) -> Response {
    let (status, message) = match error.kind() {
        io::ErrorKind::PermissionDenied => (StatusCode::FORBIDDEN, "节点签名或权限无效"),
        io::ErrorKind::WouldBlock => (StatusCode::CONFLICT, "同步状态正在更新，请重试"),
        io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput => {
            (StatusCode::BAD_REQUEST, "同步请求无效")
        }
        _ => (StatusCode::SERVICE_UNAVAILABLE, "弹幕助手同步暂不可用"),
    };
    super::notify::reply(status, None, message)
}

pub(crate) async fn head(
    Extension(auth): Extension<Arc<crate::webui::listen::AuthState>>,
    peer: Option<Extension<AuthenticatedNode>>,
    headers: HeaderMap,
) -> Response {
    match context(
        Arc::clone(auth.runtime().membership.store()),
        peer,
        &headers,
    )
    .and_then(|store| danmaku_bot::head(&store))
    {
        Ok(head) => Json(head).into_response(),
        Err(error) => refusal(error),
    }
}

pub(crate) async fn pull(
    Extension(auth): Extension<Arc<crate::webui::listen::AuthState>>,
    peer: Option<Extension<AuthenticatedNode>>,
    headers: HeaderMap,
    Json(request): Json<danmaku_bot::Pull>,
) -> Response {
    let store = match context(
        Arc::clone(auth.runtime().membership.store()),
        peer,
        &headers,
    ) {
        Ok(store) => store,
        Err(error) => return refusal(error),
    };
    match tokio::task::spawn_blocking(move || danmaku_bot::export(&store, request)).await {
        Ok(Ok(copy)) => Json(copy).into_response(),
        Ok(Err(error)) => refusal(error),
        Err(_) => refusal(io::Error::other("同步读取未完成")),
    }
}
