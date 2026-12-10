use super::*;

#[derive(Deserialize)]
pub(super) struct UnbindRequest {
    pub(super) expected_openid_revision: Option<u64>,
}

pub(super) fn parse_unbind(body: &[u8]) -> Option<u64> {
    serde_json::from_slice::<UnbindRequest>(body)
        .ok()
        .and_then(|request| request.expected_openid_revision)
}

/// Clear the admin openid on the single writer. Separate for tests.
pub fn apply_unbind(
    store: &crate::storage::Store,
    expected: u64,
    node_id: &str,
    writer: &dyn Fn() -> Result<(), Refusal>,
) -> Result<(Value, bool), UpdateError> {
    writer().map_err(UpdateError::Refused)?;
    let was_set = store::load_openid(store).map_err(store_error)?.is_set();
    store::write_openid(
        store,
        store::OpenidWrite {
            change: store::OpenidChange::Clear,
            expected: Some(expected),
            writer: node_id.to_string(),
            now: crate::storage::now(),
        },
    )
    .map_err(store_error)?;
    let openid = store::load_openid(store).map_err(store_error)?;
    Ok((openid_view(&openid), was_set))
}

/// `DELETE /api/notify/openid` with `{expected_openid_revision}`: the only
/// unbind. The body is read as bytes so a missing or malformed body still
/// gets the normal `{success, data, message}` wrapper.
pub(crate) async fn notify_unbind(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let Some(expected) = parse_unbind(&body) else {
        return reply(
            StatusCode::BAD_REQUEST,
            None,
            "缺少 expected_openid_revision",
        );
    };
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return reply(io_status(&error), None, error.to_string()),
    };
    let node_id = local_node_id().await;
    let push_store = Arc::clone(&store);
    let push_node = node_id.clone();
    let result = tokio::task::spawn_blocking(move || {
        apply_unbind(&store, expected, &node_id, &|| {
            notify::check_writer("解除绑定")
        })
    })
    .await
    .unwrap_or_else(|_| {
        Err(UpdateError::Status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "解除绑定失败".to_string(),
        ))
    });
    match result {
        Ok((view, was_set)) => {
            let _ = notify::send_command(Command::Reload);
            // 1b: clear it on every current member, retried until acked.
            notify::openid_sync::spawn_push(push_store, push_node);
            reply(
                StatusCode::OK,
                Some(view),
                if was_set {
                    "管理员 openid 已解除绑定"
                } else {
                    "管理员 openid 未绑定"
                },
            )
        }
        Err(error) => error.into_response(),
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct BindRequest {
    pub mode: BindMode,
    /// Confirmed in the panel: replace an already bound openid.
    pub replace: bool,
}

/// `Json<…>` (not `Option`): the body must be `application/json`, which a
/// cross-site form cannot send without a preflight.
pub(crate) async fn notify_bind(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<BindRequest>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    if !notify::worker_running() {
        // Unknown writer: the server refuses the openid write (contract).
        return refused(Refusal::no_writer("绑定"));
    }
    let (sender, receiver) = tokio::sync::oneshot::channel();
    if let Err(message) = notify::send_command(Command::StartBind {
        mode: body.mode,
        replace: body.replace,
        reply: sender,
    }) {
        return reply(StatusCode::SERVICE_UNAVAILABLE, None, message);
    }
    // Above the worker's 25 s send cap, so a busy worker still answers.
    match tokio::time::timeout(Duration::from_secs(30), receiver).await {
        Ok(Ok(Ok(view))) => reply(StatusCode::OK, Some(view), "请在 QQ 向机器人发送此码"),
        Ok(Ok(Err(refusal))) => refused(refusal),
        _ => reply(StatusCode::GATEWAY_TIMEOUT, None, "通知服务无响应"),
    }
}

pub(crate) async fn notify_cancel_bind(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    match notify::send_command(Command::CancelBind) {
        Ok(()) => reply(StatusCode::OK, None, "已取消绑定"),
        Err(message) => reply(StatusCode::SERVICE_UNAVAILABLE, None, message),
    }
}
