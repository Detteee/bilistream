//! Native room emotes share the sticker manager, with separate scoped storage.
use super::notify::{forbidden_origin, mutation_allowed, reply};
use super::notify_resources::{ResourcePermit, ResourceReadPermit};
use crate::danmaku_bot::transport::Guard;
use crate::notify::{bilibili, stickers::understand::Perspective};
use crate::webui::listen::{AuthGeneration, AuthState};
use axum::{
    extract::rejection::JsonRejection,
    http::{HeaderMap, StatusCode},
    response::Response,
    Extension, Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{io, sync::Arc};

fn error(error: io::Error) -> Response {
    let (status, code, message) = match error.kind() {
        io::ErrorKind::WouldBlock => (
            StatusCode::CONFLICT,
            "bili_emotes_changed",
            "房间表情已更新，请重新读取后确认",
        ),
        io::ErrorKind::PermissionDenied => (
            StatusCode::FORBIDDEN,
            "bili_emotes_unavailable",
            "当前账号、节点或登录状态已变化，请重新读取",
        ),
        io::ErrorKind::InvalidInput => (
            StatusCode::BAD_REQUEST,
            "bili_emotes_invalid",
            "请检查表情用途、视角和所选条目",
        ),
        io::ErrorKind::NotFound => (
            StatusCode::NOT_FOUND,
            "bili_emote_missing",
            "表情或房间尚未就绪，请刷新房间表情",
        ),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            "bili_emotes_unavailable",
            "房间表情操作暂未完成，请稍后重新读取",
        ),
    };
    reply(status, Some(json!({"code":code})), message)
}

fn response(result: io::Result<Value>) -> Response {
    match result {
        Ok(data) => reply(StatusCode::OK, Some(data), ""),
        Err(e) => error(e),
    }
}

fn body<T>(body: Result<Json<T>, JsonRejection>) -> io::Result<T> {
    body.map(|Json(body)| body)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid emote request"))
}

// Keep admission alive with the actual backend operation, including a queued
// blocking commit after the HTTP future is cancelled. Recheck browser epochs.
fn admission(
    permit: ResourcePermit,
    auth: Arc<AuthState>,
    headers: HeaderMap,
    generation: Option<Extension<AuthGeneration>>,
) -> Guard {
    let generation = generation.map(|Extension(g)| g);
    Arc::new(move || {
        let _permit = &permit;
        auth.browser_mutation_allowed(&headers, generation)
    })
}

pub(crate) async fn list(
    permit: ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
) -> Response {
    let store = Arc::clone(auth.runtime().membership.store());
    match permit.run(move || bilibili::emote_view(&store)).await {
        Ok(result) => response(result),
        Err(_) => error(io::Error::other("emote read interrupted")),
    }
}

pub(crate) async fn refresh(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = Arc::clone(auth.runtime().membership.store());
    response(bilibili::refresh_emotes(store, admission(permit, auth, headers, generation)).await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Edit {
    expected_revision: u64,
    emoticon_unique: String,
    enabled: bool,
    usage: String,
    perspective: Perspective,
}

pub(crate) async fn edit(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    payload: Result<Json<Edit>, JsonRejection>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let body = match body(payload) {
        Ok(body) => body,
        Err(e) => return error(e),
    };
    let store = Arc::clone(auth.runtime().membership.store());
    response(
        bilibili::edit_emote(
            store,
            body.expected_revision,
            body.emoticon_unique,
            body.enabled,
            body.usage,
            body.perspective,
            admission(permit, auth, headers, generation),
        )
        .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Recognize {
    expected_revision: u64,
    emoticon_unique: Option<String>,
}

pub(crate) async fn recognize(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    payload: Result<Json<Recognize>, JsonRejection>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let body = match body(payload) {
        Ok(body) => body,
        Err(e) => return error(e),
    };
    let store = Arc::clone(auth.runtime().membership.store());
    response(
        bilibili::recognize_emotes(
            store,
            body.expected_revision,
            body.emoticon_unique,
            admission(permit, auth, headers, generation),
        )
        .await,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::{stickers::bilibili::RECORD, test_support::TestStore};
    use axum::{
        body::Body,
        http::{header, Request},
    };
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Semaphore;
    use tower::ServiceExt;

    const PATH: &str = "/api/notify/llm/stickers/bilibili";

    fn request(method: &str, path: &str, origin: &str, body: Body) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(path)
            .header(header::HOST, "127.0.0.1:3150")
            .header(header::ORIGIN, origin)
            .header(header::CONTENT_TYPE, "application/json")
            .body(body)
            .unwrap()
    }

    #[tokio::test]
    async fn native_emote_routes_read_auth_store_without_writes_and_require_browser_origin() {
        crate::install_crypto_provider();
        let store = TestStore::new("bili-emote-api");
        let auth = AuthState::open(Arc::clone(&store.1), None).unwrap();
        let app = crate::webui::server::build_app(crate::AppState::new(), auth)
            .layer(Extension(Arc::new(Semaphore::new(1))))
            .layer(Extension(super::super::notify_resources::ReadSlots(
                Arc::new(Semaphore::new(4)),
            )));
        assert!(store.1.read(RECORD).unwrap().is_none());
        let response = app
            .clone()
            .oneshot(request("GET", PATH, "http://127.0.0.1:3150", Body::empty()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["data"]["entries"], json!([]));
        assert_eq!(body["data"]["available"], false);
        assert_eq!(body["data"]["image_view_ready"], false);
        assert!(
            store.1.read(RECORD).unwrap().is_none(),
            "passive GET does not create a record or queue work"
        );
        for (method, suffix) in [("PUT", ""), ("POST", "/refresh"), ("POST", "/recognize")] {
            let response = app
                .clone()
                .oneshot(request(
                    method,
                    &format!("{PATH}{suffix}"),
                    "https://other.invalid",
                    Body::from("{}"),
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        let response = app
            .clone()
            .oneshot(request(
                "PUT",
                PATH,
                "http://127.0.0.1:3150",
                Body::from("{}"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(store.1.read(RECORD).unwrap().is_none());

        let protected = TestStore::new("bili-emote-api-protected");
        let auth =
            AuthState::open(Arc::clone(&protected.1), Some("synthetic-panel-key".into())).unwrap();
        let app = crate::webui::server::build_app(crate::AppState::new(), auth);
        let response = app
            .oneshot(request("GET", PATH, "http://127.0.0.1:3150", Body::empty()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn native_emote_mutations_share_resource_admission_before_body_read() {
        crate::install_crypto_provider();
        let store = TestStore::new("bili-emote-resource-api");
        let auth = AuthState::open(Arc::clone(&store.1), None).unwrap();
        let app = crate::webui::server::build_app(crate::AppState::new(), auth)
            .layer(Extension(Arc::new(Semaphore::new(0))))
            .layer(Extension(super::super::notify_resources::ReadSlots(
                Arc::new(Semaphore::new(4)),
            )));
        let reads = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&reads);
        let body = Body::from_stream(futures_util::stream::poll_fn(move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
            std::task::Poll::Ready(Some(Ok::<_, io::Error>(axum::body::Bytes::from_static(
                b"{}",
            ))))
        }));
        let response = app
            .clone()
            .oneshot(request(
                "POST",
                &format!("{PATH}/recognize"),
                "http://127.0.0.1:3150",
                body,
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(reads.load(Ordering::SeqCst), 0);
        let response = app
            .oneshot(request("GET", PATH, "http://127.0.0.1:3150", Body::empty()))
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "ordinary reads remain available during a resource mutation"
        );
    }
}
