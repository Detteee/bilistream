//! The signed route has no media logic; the bot capture entry owns finite work.
use crate::cluster::{
    live_frame::{Reply, Request},
    peer_call::AuthenticatedNode,
};
use axum::{
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use std::sync::Arc;

pub(crate) async fn capture(
    Extension(auth): Extension<Arc<crate::webui::listen::AuthState>>,
    peer: Option<Extension<AuthenticatedNode>>,
    headers: HeaderMap,
    Json(request): Json<Request>,
) -> Response {
    let denied = || super::notify::reply(StatusCode::FORBIDDEN, None, "节点签名或观看权限无效");
    let Some(Extension(peer)) = peer else {
        return denied();
    };
    let store = Arc::clone(auth.runtime().membership.store());
    if !crate::notify::openid_sync::inbound_transport_allowed(&headers)
        || crate::cluster::peer_call::member_node_id(&store, &peer.member_id).as_deref()
            != Some(peer.node_id.as_str())
    {
        return denied();
    }
    if request.validate().is_err() {
        return super::notify::reply(StatusCode::BAD_REQUEST, None, "直播画面请求无效");
    }
    match crate::notify::bilibili::view::serve(store, &peer.node_id, request).await {
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => denied(),
        result => {
            let response = Reply::from_result(result);
            // The signing middleware independently enforces the same whole-body cap.
            match serde_json::to_vec(&response) {
                Ok(body) if body.len() <= crate::cluster::live_frame::RESPONSE_BYTES => (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    body,
                )
                    .into_response(),
                _ => Json(Reply::Unavailable).into_response(),
            }
        }
    }
}
