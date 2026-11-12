mod authority;
mod operations;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod transport_tests;

pub(crate) use authority::{Current, Mutation};

use std::{io, sync::Arc, time::Duration};

use axum::{http::StatusCode, response::IntoResponse, response::Response, Extension, Json};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::cluster::{membership, peer_call};
use crate::storage::Store;
use crate::webui::listen::AuthState;

use super::notify::{forbidden_origin, reply};
use super::notify_resources::{ResourcePermit, ResourceReadPermit};
use operations::Request;

pub(crate) const REQUEST_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const RESPONSE_BYTES: usize = 8 * 1024 * 1024;

static PEER_REQUESTS: std::sync::LazyLock<Arc<tokio::sync::Semaphore>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(4)));

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct PeerSlots(pub Arc<tokio::sync::Semaphore>);

pub(crate) fn admit_peer(
    request: &axum::extract::Request,
) -> Result<tokio::sync::OwnedSemaphorePermit, Box<Response>> {
    let slots = Arc::clone(&PEER_REQUESTS);
    #[cfg(test)]
    let slots = request
        .extensions()
        .get::<PeerSlots>()
        .map(|slots| Arc::clone(&slots.0))
        .unwrap_or(slots);
    let _ = request;
    slots.try_acquire_owned().map_err(|_| {
        Box::new(reply(
            StatusCode::SERVICE_UNAVAILABLE,
            Some(json!({"code":"resource_busy","outcome":"not_sent"})),
            "正在处理共用设置，请稍后重试",
        ))
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    writer: String,
    namespace: String,
}

fn unavailable() -> Response {
    reply(
        StatusCode::SERVICE_UNAVAILABLE,
        Some(json!({"code":"shared_unavailable","outcome":"not_sent"})),
        "共用设置的保存节点暂不可用，已有草稿会保留",
    )
}

fn changed() -> Response {
    reply(
        StatusCode::CONFLICT,
        Some(json!({"code":"shared_binding_changed","outcome":"not_sent"})),
        "共用设置的保存节点或成员版本已变化，请重新读取并核对草稿",
    )
}

fn unknown() -> Response {
    reply(
        StatusCode::SERVICE_UNAVAILABLE,
        Some(json!({"code":"shared_outcome_unknown","outcome":"unknown"})),
        "保存请求已发出，结果尚未确认；请重新读取核对，不要重复提交",
    )
}

fn config(store: &Store) -> io::Result<crate::config::Config> {
    let value = store
        .read("config.json")?
        .ok_or_else(|| io::Error::other("本机设置暂不可用"))?
        .value;
    serde_json::from_value(value).map_err(|_| io::Error::other("本机设置暂不可用"))
}

pub(super) fn target(store: &Store) -> io::Result<String> {
    let config = config(store)?;
    if membership::execution_hold(store)?.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "成员状态正在变化",
        ));
    }
    if !config.cluster.enabled {
        return Ok(if config.cluster.node_id.is_empty() {
            "local".to_string()
        } else {
            config.cluster.node_id
        });
    }
    if !crate::notify::worker_running() {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "尚无设置保存节点",
        ));
    }
    crate::notify::status_view()["openid_writer"]["node_id"]
        .as_str()
        .filter(|node| !node.is_empty())
        .map(str::to_string)
        .ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "尚无设置保存节点"))
}

fn binding(store: &Store) -> io::Result<Binding> {
    let config = config(store)?;
    let local = if config.cluster.node_id.is_empty() {
        "local"
    } else {
        &config.cluster.node_id
    };
    if target(store)? != local {
        return Err(io::Error::new(io::ErrorKind::WouldBlock, "保存节点已变化"));
    }
    if config.cluster.enabled {
        crate::notify::check_writer("保存共用设置")
            .map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, "保存节点已变化"))?;
    }
    let identity = crate::cluster::peer_auth::NodeIdentity::load(store)?
        .ok_or_else(|| io::Error::other("本机身份暂不可用"))?;
    let records = store.read_many(&[membership::MANIFEST_RECORD, membership::LOCAL_RECORD])?;
    let material = serde_json::to_vec(&json!({
        "writer":local,
        "identity":identity.public(),
        "manifest":records.get(membership::MANIFEST_RECORD).map(|document| (&document.value, document.revision)),
        "local":records.get(membership::LOCAL_RECORD).map(|document| document.revision),
    }))
    .map_err(|_| io::Error::other("保存节点身份暂不可用"))?;
    Ok(Binding {
        writer: local.to_string(),
        namespace: format!("{:x}", Sha256::digest(&material)),
    })
}

pub(crate) fn learning_namespace(store: &Store) -> io::Result<String> {
    binding(store).map(|binding| binding.namespace)
}

async fn with_metadata(response: Response, expected: &Binding, mutation: bool) -> Response {
    let (parts, body) = response.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, RESPONSE_BYTES).await else {
        return unknown();
    };
    let Ok(mut value) = serde_json::from_slice::<Value>(&bytes) else {
        return unknown();
    };
    if mutation && parts.status.is_server_error() && value["data"]["outcome"].is_null() {
        if !value["data"].is_object() {
            value["data"] = json!({});
        }
        value["data"]["outcome"] = json!("unknown");
    }
    value["shared_edit"] = json!({
        "version":1,
        "writable":true,
        "writer":expected.writer,
        "binding":expected,
    });
    (parts.status, Json(value)).into_response()
}

pub(crate) async fn read(
    permit: ResourceReadPermit,
    authority: Mutation,
    request: Result<Json<Request>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let request = match decode_request(request) {
        Ok(request) => request,
        Err(response) => return *response,
    };
    if !request.operation.is_read() {
        return reply(StatusCode::BAD_REQUEST, None, "此入口仅支持读取共用设置");
    }
    enter(authority, request, operations::Permit::Read(permit)).await
}

pub(crate) async fn write(
    permit: ResourcePermit,
    authority: Mutation,
    request: Result<Json<Request>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let request = match decode_request(request) {
        Ok(request) => request,
        Err(response) => return *response,
    };
    if request.operation.is_read() || request.binding.is_none() {
        return reply(StatusCode::BAD_REQUEST, None, "保存共用设置需要原读取版本");
    }
    enter(authority, request, operations::Permit::Write(permit)).await
}

fn decode_request(
    request: Result<Json<Request>, axum::extract::rejection::JsonRejection>,
) -> Result<Request, Box<Response>> {
    request.map(|Json(request)| request).map_err(|problem| {
        let status = match problem.status() {
            StatusCode::PAYLOAD_TOO_LARGE => StatusCode::PAYLOAD_TOO_LARGE,
            StatusCode::UNSUPPORTED_MEDIA_TYPE => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            _ => StatusCode::BAD_REQUEST,
        };
        Box::new(reply(
            status,
            Some(json!({"code":"shared_request_invalid","outcome":"not_sent"})),
            "共用设置请求格式无效",
        ))
    })
}

async fn enter(authority: Mutation, request: Request, permit: operations::Permit) -> Response {
    tokio::spawn(async move {
        let _gate = membership::MEMBERSHIP_GATE.read().await;
        if !authority.current() {
            return forbidden_origin();
        }
        let store = authority.store();
        let Ok(writer) = target(&store) else {
            return unavailable();
        };
        if request
            .binding
            .as_ref()
            .is_some_and(|binding| binding.writer != writer)
        {
            return changed();
        }
        let Ok(config) = config(&store) else {
            return unavailable();
        };
        if !config.cluster.enabled || writer == config.cluster.node_id {
            execute(authority.auth(), Some(authority), request, permit).await
        } else {
            forward(authority, writer, request, permit).await
        }
    })
    .await
    .unwrap_or_else(|_| unknown())
}

async fn forward(
    authority: Mutation,
    writer: String,
    request: Request,
    permit: operations::Permit,
) -> Response {
    forward_with(authority, writer, request, permit, target).await
}

async fn forward_with(
    authority: Mutation,
    writer: String,
    request: Request,
    permit: operations::Permit,
    resolve: impl FnOnce(&Store) -> io::Result<String>,
) -> Response {
    let mutation = !request.operation.is_read();
    let Ok(body) = serde_json::to_vec(&request) else {
        return reply(StatusCode::BAD_REQUEST, None, "共用设置请求无效");
    };
    if body.len() > REQUEST_BYTES {
        return reply(StatusCode::PAYLOAD_TOO_LARGE, None, "共用设置请求过大");
    }
    let Ok(client) = peer_call::peer_client() else {
        return unavailable();
    };
    if !authority.current() || resolve(&authority.store()).ok().as_ref() != Some(&writer) {
        return changed();
    }
    let response = peer_call::send_ordinary_with(
        &authority.runtime().membership,
        &client,
        &writer,
        peer_call::routes::NOTIFY_SHARED,
        body,
        Duration::from_secs(30),
    )
    .await;
    drop(permit);
    let response = match response {
        Ok(response) => response,
        Err(_) if mutation => return unknown(),
        Err(_) => return unavailable(),
    };
    decode_forward_response(response, mutation, &writer, request.binding.as_ref())
}

fn decode_forward_response(
    response: crate::cluster::peer_auth::PeerResponse,
    mutation: bool,
    writer: &str,
    expected: Option<&Binding>,
) -> Response {
    let Ok(value) = serde_json::from_slice::<Value>(&response.body) else {
        if response.status == 404 || response.status == 405 {
            return unavailable();
        }
        return if mutation { unknown() } else { unavailable() };
    };
    if matches!(response.status, 404 | 405)
        && value.get("shared_edit").is_none()
        && !matches!(
            value["data"]["outcome"].as_str(),
            Some("committed" | "unknown")
        )
    {
        return unavailable();
    }
    if value["success"] == false && response.status >= 400 && response.status < 500 {
        let mut refusal = value;
        if refusal["data"]["outcome"].is_null() {
            if !refusal["data"].is_object() {
                refusal["data"] = json!({});
            }
            refusal["data"]["outcome"] = json!("not_sent");
        }
        return (
            StatusCode::from_u16(response.status).unwrap_or(StatusCode::CONFLICT),
            Json(refusal),
        )
            .into_response();
    }
    let Some(metadata) = value.get("shared_edit") else {
        return if mutation { unknown() } else { unavailable() };
    };
    let returned = serde_json::from_value::<Binding>(metadata["binding"].clone()).ok();
    if returned.as_ref().is_none_or(|returned| {
        returned.writer != writer || expected.is_some_and(|expected| expected != returned)
    }) {
        return if mutation { unknown() } else { changed() };
    }
    (
        StatusCode::from_u16(response.status).unwrap_or(StatusCode::BAD_GATEWAY),
        Json(value),
    )
        .into_response()
}

pub(crate) async fn peer(
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(caller): Extension<peer_call::AuthenticatedNode>,
    #[cfg(test)] test_slots: Option<Extension<super::notify_resources::SharedSlots>>,
    request: Result<Json<Request>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let request = match decode_request(request) {
        Ok(request) => request,
        Err(response) => return *response,
    };
    let store = auth.runtime().membership.store();
    if crate::notify::openid_sync::MemberGuard::capture(store, &caller.node_id, None).is_err() {
        return forbidden_origin();
    }
    let admit = || operations::Permit::admit(request.operation.is_read());
    #[cfg(test)]
    let admitted = if let Some(Extension(slots)) = test_slots {
        super::notify_resources::with_test_shared_slots(slots.0, slots.1, admit)
    } else {
        admit()
    };
    #[cfg(not(test))]
    let admitted = admit();
    let permit = match admitted {
        Ok(permit) => permit,
        Err(response) => return *response,
    };
    execute(auth, None, request, permit).await
}

async fn execute(
    auth: Arc<AuthState>,
    browser: Option<Mutation>,
    request: Request,
    permit: operations::Permit,
) -> Response {
    let expected = match binding(auth.runtime().membership.store()) {
        Ok(binding) => binding,
        Err(_) => return changed(),
    };
    if request
        .binding
        .as_ref()
        .is_some_and(|binding| binding != &expected)
        || (!request.operation.is_read() && request.binding.is_none())
    {
        return with_metadata(changed(), &expected, false).await;
    }
    let authority = Mutation::shared(auth, expected.clone(), browser);
    let mutation = !request.operation.is_read();
    let response = operations::execute(authority.clone(), request.operation, permit).await;
    if !mutation && !authority.current() {
        return with_metadata(changed(), &expected, false).await;
    }
    with_metadata(response, &expected, mutation).await
}
