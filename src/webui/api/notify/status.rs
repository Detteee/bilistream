use super::*;

/// `sender: {node, last_send}`: the authority node and its last real send,
/// from this node's ledger joined with fresh peer heartbeats (no reason
/// text, no ids).
pub(super) fn sender_view(
    node: Option<&str>,
    digest: &notify::observer::ClusterDigest,
    now: u64,
) -> Value {
    let mut ledger = notify::SHARED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .ledger
        .clone();
    for peer in &digest.peer_ledgers {
        let mut peer = peer.clone();
        peer.clamp_future(now);
        ledger.join(&peer);
    }
    let last_send = node.and_then(|node| ledger.last_send.get(node).cloned());
    json!({ "node": node, "last_send": last_send })
}

/// This node's ledger joined with fresh peer heartbeats.
pub(super) fn joined_ledger(
    digest: &notify::observer::ClusterDigest,
    now: u64,
) -> notify::NotifyLedger {
    let mut ledger = notify::SHARED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .ledger
        .clone();
    for peer in &digest.peer_ledgers {
        let mut peer = peer.clone();
        peer.clamp_future(now);
        ledger.join(&peer);
    }
    ledger
}

/// `nodes[].active_push` (Addendum E rev 2 item 10), logged-in only.
pub(crate) fn with_active_push(
    nodes: Vec<Value>,
    ledger: &notify::NotifyLedger,
    now: u64,
) -> Vec<Value> {
    nodes
        .into_iter()
        .map(|mut node| {
            let push = node
                .get("node_id")
                .and_then(Value::as_str)
                .and_then(|id| ledger.live.active_push.get(id))
                .map(|push| push.view(now))
                .unwrap_or_else(notify::live_events::ActivePush::empty_view);
            if let Some(object) = node.as_object_mut() {
                object.insert("active_push".into(), push);
            }
            node
        })
        .collect()
}

/// Addendum C fields from the worker status and the heartbeat digest.
pub(super) fn readiness_view(
    status: &Value,
    digest: &notify::observer::ClusterDigest,
    local_authority: bool,
) -> (Vec<Value>, Option<bool>) {
    let (appsecret, openid) = notify::local_credential_flags();
    let writer = notify::readiness::writer_from_status(status);
    notify::readiness::view(
        digest,
        writer.as_ref(),
        (notify::local_appid_set(), appsecret, openid),
        status["capable"].as_bool().unwrap_or(false),
        local_authority,
    )
}

pub async fn notify_status() -> Response {
    let mut status = notify::status_view();
    if let Ok(cfg) = crate::config::load_config().await {
        let now = crate::storage::now();
        let digest = notify::authority::read_digest(&cfg, now);
        let local_generation = notify::local_credentials_sync().0;
        let latest = notify::authority::latest_generation(&digest, local_generation);
        let local_authority = matches!(
            status.get("authority").and_then(Value::as_str),
            Some("primary" | "delegate")
        ) && local_generation >= latest;
        let fallback =
            status.get("authority").and_then(Value::as_str) == Some("no_quorum_fallback");
        let (nodes, writer_openid) = readiness_view(&status, &digest, local_authority);
        let authority_node = if local_authority || fallback {
            Some(digest.local.clone())
        } else {
            digest
                .nodes
                .iter()
                .find(|node| {
                    node.id != digest.local
                        && node.fresh
                        && node.notify_authority
                        && notify::authority::credentials_current(node, latest)
                })
                .map(|node| node.id.clone())
        };
        let sender = sender_view(authority_node.as_deref(), &digest, now);
        let ledger = joined_ledger(&digest, now);
        let nodes = with_active_push(nodes, &ledger, now);
        let sender_push = authority_node
            .as_deref()
            .and_then(|node| ledger.live.active_push.get(node))
            .map(|push| push.view(now))
            .unwrap_or_else(notify::live_events::ActivePush::empty_view);
        if let Some(object) = status.as_object_mut() {
            object.insert("authority_node_id".into(), json!(authority_node));
            object.insert("nodes".into(), json!(nodes));
            // Where the operator pinned QQ; empty follows the stream.
            object.insert("notify_node".into(), json!(cfg.cluster.notify_node));
            object.insert("cluster_enabled".into(), json!(cfg.cluster.enabled));
            // Addendum E rev 2: the current sender's copy at the top level.
            object.insert("active_push".into(), sender_push);
            object.remove("writer_openid_set");
            if let Some(set) = writer_openid {
                object.insert("writer_openid_set".into(), json!(set));
            }
            object.insert("sender".into(), sender);
        }
    }
    reply(StatusCode::OK, Some(status), "")
}

pub(crate) async fn notify_test(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let (sender, receiver) = tokio::sync::oneshot::channel();
    if let Err(message) = notify::send_command(Command::Test { reply: sender }) {
        return reply(StatusCode::SERVICE_UNAVAILABLE, None, message);
    }
    match tokio::time::timeout(Duration::from_secs(45), receiver).await {
        Ok(Ok(report)) => {
            let message = if report.ok {
                "测试消息已发送".to_string()
            } else {
                format!(
                    "测试消息发送失败：{}",
                    report.reason.clone().unwrap_or_default()
                )
            };
            let data = serde_json::to_value(&report).ok();
            // The QQ outcome is in `data.ok`; the request itself succeeded.
            reply(StatusCode::OK, data, message)
        }
        _ => reply(StatusCode::GATEWAY_TIMEOUT, None, "测试消息发送超时"),
    }
}
