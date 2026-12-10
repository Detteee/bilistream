use super::*;

pub(super) fn peer_refusal(refusal: notify::openid_sync::ServeRefusal) -> Response {
    use notify::openid_sync::ServeRefusal;
    let (status, message) = match refusal {
        ServeRefusal::NotMember => (StatusCode::FORBIDDEN, "节点不在当前成员清单"),
        ServeRefusal::Invalid => (StatusCode::BAD_REQUEST, "管理员 openid 副本无效"),
        ServeRefusal::Protocol => (
            StatusCode::CONFLICT,
            "节点机器人同步协议不兼容，请使用当前版本",
        ),
        ServeRefusal::Store => (StatusCode::INTERNAL_SERVER_ERROR, "管理员 openid 无法保存"),
    };
    reply(status, None, message)
}

/// The signed caller's node id and this node's current member set, or the
/// refusal. Without the router's `AuthenticatedNode` (never a browser:
/// the path is peer-only) the call is refused.
pub(super) fn peer_context(
    peer: Option<Extension<crate::cluster::peer_call::AuthenticatedNode>>,
    headers: &HeaderMap,
) -> Result<(String, Arc<crate::storage::Store>, Vec<String>), Box<Response>> {
    if !notify::openid_sync::inbound_transport_allowed(headers) {
        return Err(Box::new(reply(
            StatusCode::FORBIDDEN,
            None,
            "管理员 openid 只能通过 HTTPS 或本机认证隧道传输",
        )));
    }
    let Some(Extension(peer)) = peer else {
        return Err(Box::new(peer_refusal(
            notify::openid_sync::ServeRefusal::NotMember,
        )));
    };
    let store = crate::storage::global()
        .map_err(|_| Box::new(peer_refusal(notify::openid_sync::ServeRefusal::Store)))?;
    let (_, members) = notify::openid_sync::current_members(&store)
        .map_err(|_| Box::new(peer_refusal(notify::openid_sync::ServeRefusal::NotMember)))?;
    if crate::cluster::peer_call::member_node_id(&store, &peer.member_id).as_deref()
        != Some(peer.node_id.as_str())
    {
        return Err(Box::new(peer_refusal(
            notify::openid_sync::ServeRefusal::NotMember,
        )));
    }
    Ok((peer.node_id, store, members))
}

/// `POST /api/cluster/v1/notify/openid` (peer-only, signed): a member's
/// copy; the greater `(openid_revision, writer)` is kept. Answers
/// `{applied, revision}`, never the value.
pub(crate) async fn peer_openid_push(
    peer: Option<Extension<crate::cluster::peer_call::AuthenticatedNode>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let (from, store, members) = match peer_context(peer, &headers) {
        Ok(context) => context,
        Err(response) => return *response,
    };
    if !peer_current_protocol(&from, &headers) {
        return peer_refusal(notify::openid_sync::ServeRefusal::Protocol);
    }
    let pull_store = Arc::clone(&store);
    let member_guard = match notify::openid_sync::MemberGuard::capture(&store, &from, None) {
        Ok(guard) => guard,
        Err(_) => return peer_refusal(notify::openid_sync::ServeRefusal::NotMember),
    };
    let body = zeroize::Zeroizing::new(body.to_vec());
    let result = tokio::task::spawn_blocking(move || {
        notify::openid_sync::serve_push_guarded(&store, &from, &members, &body, member_guard)
    })
    .await
    .unwrap_or(Err(notify::openid_sync::ServeRefusal::Store));
    match result {
        Ok(ack) => {
            if ack.applied {
                let _ = notify::send_command(Command::Reload);
                if pull_store
                    .read(notify::bot_profile::PENDING_META_RECORD)
                    .ok()
                    .flatten()
                    .is_some_and(|doc| !doc.value.is_null())
                {
                    notify::openid_sync::spawn_pull(pull_store, notify::local_node_id());
                }
            }
            reply(StatusCode::OK, Some(json!(ack)), "")
        }
        Err(refusal) => peer_refusal(refusal),
    }
}

pub(crate) async fn peer_bot_text(
    peer: Option<Extension<crate::cluster::peer_call::AuthenticatedNode>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let (_, store, _) = match peer_context(peer, &headers) {
        Ok(context) => context,
        Err(response) => return *response,
    };
    let request: notify::openid_sync::TextRequest = match serde_json::from_slice(&body) {
        Ok(request) => request,
        Err(_) => return reply(StatusCode::BAD_REQUEST, None, "机器人文字同步请求无效"),
    };
    match tokio::task::spawn_blocking(move || notify::openid_sync::serve_text(&store, &request))
        .await
    {
        Ok(Ok(page)) => reply(StatusCode::OK, Some(page), ""),
        Ok(Err(error)) => reply(io_status(&error), None, "机器人文字副本暂不可用，请重试"),
        Err(_) => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
            "机器人文字副本读取未完成",
        ),
    }
}

/// `GET /api/cluster/v1/notify/openid` (peer-only, signed): this node's
/// record for a joining node or a new writer, `unbound` included.
pub(crate) async fn peer_openid_pull(
    peer: Option<Extension<crate::cluster::peer_call::AuthenticatedNode>>,
    headers: HeaderMap,
) -> Response {
    let (from, store, members) = match peer_context(peer, &headers) {
        Ok(context) => context,
        Err(response) => return *response,
    };
    if !peer_current_protocol(&from, &headers) {
        return peer_refusal(notify::openid_sync::ServeRefusal::Protocol);
    }
    let result = tokio::task::spawn_blocking(move || {
        notify::openid_sync::serve_pull(&store, &from, &members, true)
    })
    .await
    .unwrap_or(Err(notify::openid_sync::ServeRefusal::Store));
    match result {
        Ok(copy) => {
            let data = serde_json::to_value(&copy).ok();
            reply(StatusCode::OK, data, "")
        }
        Err(refusal) => peer_refusal(refusal),
    }
}

pub(super) fn peer_current_protocol(from: &str, headers: &HeaderMap) -> bool {
    let required = notify::bot_profile::SUPPORTED_SCHEMA;
    notify::openid_sync::pull_sends_bot_profile(
        notify::openid_sync::peer_supports_bot_profile(from, required),
        headers
            .get(crate::cluster::peer_auth::NOTIFY_BOT_PROFILE_SYNC_HEADER)
            .and_then(|value| value.to_str().ok()),
        required,
    )
}

/// `POST /api/cluster/v1/notify/credentials` (peer-only, signed, Addendum F): a
/// member forwards an AppID/AppSecret save to this node, the gateway
/// holder. Answers `{generation, changed, openid_cleared}` or a fixed
/// code; never a value.
pub(crate) async fn peer_credentials_save(
    peer: Option<Extension<crate::cluster::peer_call::AuthenticatedNode>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let (from, store, members) = match peer_context(peer, &headers) {
        Ok(context) => context,
        Err(response) => return *response,
    };
    if !peer_current_protocol(&from, &headers) {
        return peer_refusal(notify::openid_sync::ServeRefusal::Protocol);
    }
    let local = local_node_id().await;
    let holds = matches!(
        current_holder(&local).await,
        notify::credentials::Holder::Local | notify::credentials::Holder::Nobody
    );
    let body = zeroize::Zeroizing::new(body.to_vec());
    let push_store = Arc::clone(&store);
    let push_node = local.clone();
    let result = tokio::task::spawn_blocking(move || {
        notify::credentials::serve_forward(
            &store,
            &from,
            &members,
            &body,
            holds,
            &local,
            crate::storage::now(),
        )
    })
    .await
    .unwrap_or(Err(notify::credentials::ForwardRefusal::Save(
        notify::credentials::SaveError::Store,
    )));
    match result {
        Ok(outcome) => {
            if outcome.changed || outcome.watch_changed {
                let _ = notify::send_command(Command::Reload);
                notify::openid_sync::spawn_push(push_store, push_node);
            }
            reply(StatusCode::OK, Some(json!(outcome)), "")
        }
        Err(notify::credentials::ForwardRefusal::NotMember) => {
            peer_refusal(notify::openid_sync::ServeRefusal::NotMember)
        }
        // The peer answer keeps its plain body: the sender adds `outcome`.
        Err(notify::credentials::ForwardRefusal::Save(error)) => reply(
            credentials_status(error),
            Some(refusal_data(error)),
            error.message(),
        ),
    }
}
