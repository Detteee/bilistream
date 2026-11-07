//! Admission before large body extraction, retained by actual blocking work.

use std::sync::{Arc, LazyLock};

use axum::{
    extract::FromRequestParts,
    http::{request::Parts, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::json;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

static OPERATIONS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(1)));
// Ordinary metadata/editor reads may run together while one import is active.
// Four workers cover the panel's parallel resource reads without a job backlog.
static READS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(4)));

#[cfg(test)]
tokio::task_local! {
    static TEST_SHARED_SLOTS: (Arc<Semaphore>, Arc<Semaphore>);
}

#[cfg(test)]
#[derive(Clone)]
pub(crate) struct SharedSlots(pub Arc<Semaphore>, pub Arc<Semaphore>);

#[cfg(test)]
pub(super) fn with_test_shared_slots<T>(
    operations: Arc<Semaphore>,
    reads: Arc<Semaphore>,
    work: impl FnOnce() -> T,
) -> T {
    TEST_SHARED_SLOTS.sync_scope((operations, reads), work)
}

/// Put this parts extractor before `Json`/`Bytes`: busy uploads are refused
/// before their payload is buffered. There is no queue of retained bodies.
pub(crate) struct ResourcePermit(OwnedSemaphorePermit);

pub(crate) struct ResourceReadPermit(ResourcePermit);

impl ResourceReadPermit {
    pub(crate) fn shared() -> Result<Self, ResourceBusy> {
        let slots = Arc::clone(&READS);
        #[cfg(test)]
        let slots = TEST_SHARED_SLOTS
            .try_with(|(_, reads)| Arc::clone(reads))
            .unwrap_or(slots);
        ResourcePermit::admit(slots).map(Self)
    }

    pub(crate) async fn run<T: Send + 'static>(
        self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, tokio::task::JoinError> {
        self.0.run(work).await
    }

    pub(crate) async fn reply(self, work: impl FnOnce() -> Response + Send + 'static) -> Response {
        self.0.reply(work).await
    }
}

impl<S: Send + Sync> FromRequestParts<S> for ResourceReadPermit {
    type Rejection = ResourceBusy;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        #[cfg(test)]
        if let Some(ReadSlots(slots)) = parts.extensions.get::<ReadSlots>() {
            return ResourcePermit::admit(Arc::clone(slots)).map(Self);
        }
        let _ = parts;
        ResourcePermit::admit(Arc::clone(&READS)).map(Self)
    }
}

#[cfg(test)]
#[derive(Clone)]
pub(super) struct ReadSlots(pub Arc<Semaphore>);

pub(crate) struct ResourceBusy;

impl IntoResponse for ResourceBusy {
    fn into_response(self) -> Response {
        super::notify::reply(
            StatusCode::SERVICE_UNAVAILABLE,
            Some(json!({"code":"resource_busy"})),
            "正在处理资源，请稍后重试",
        )
    }
}

impl ResourcePermit {
    pub(crate) fn shared() -> Result<Self, ResourceBusy> {
        let slots = Arc::clone(&OPERATIONS);
        #[cfg(test)]
        let slots = TEST_SHARED_SLOTS
            .try_with(|(operations, _)| Arc::clone(operations))
            .unwrap_or(slots);
        Self::admit(slots)
    }

    pub(super) fn admit(slots: Arc<Semaphore>) -> Result<Self, ResourceBusy> {
        slots
            .try_acquire_owned()
            .map(Self)
            .map_err(|_| ResourceBusy)
    }

    pub(crate) async fn run<T: Send + 'static>(
        self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, tokio::task::JoinError> {
        tokio::task::spawn_blocking(move || {
            let _permit = self.0;
            work()
        })
        .await
    }

    pub(crate) async fn reply(self, work: impl FnOnce() -> Response + Send + 'static) -> Response {
        match self.run(work).await {
            Ok(response) => response,
            Err(_) => super::notify::reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                None,
                "资源操作未完成，请稍后重试",
            ),
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for ResourcePermit {
    type Rejection = ResourceBusy;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        #[cfg(test)]
        if let Some(slots) = parts.extensions.get::<Arc<Semaphore>>() {
            return Self::admit(Arc::clone(slots));
        }
        let _ = parts;
        Self::admit(Arc::clone(&OPERATIONS))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{body::Body, extract::Json, http::Request, routing::post, Extension, Router};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::ServiceExt;

    #[tokio::test]
    async fn overload_is_rejected_before_reading_a_large_body() {
        async fn upload(
            _permit: ResourcePermit,
            Json(_body): Json<serde_json::Value>,
        ) -> &'static str {
            "accepted"
        }
        let slots = Arc::new(Semaphore::new(1));
        let held = Arc::clone(&slots).acquire_owned().await.unwrap();
        let polls = Arc::new(AtomicUsize::new(0));
        let observed = Arc::clone(&polls);
        let body = Body::from_stream(futures_util::stream::poll_fn(move |_| {
            observed.fetch_add(1, Ordering::SeqCst);
            std::task::Poll::Ready(Some(Ok::<_, std::io::Error>(
                axum::body::Bytes::from_static(b"{}"),
            )))
        }));
        let app = Router::new()
            .route("/", post(upload))
            .layer(Extension(slots));
        let response = app
            .oneshot(
                Request::post("/")
                    .header("content-type", "application/json")
                    .body(body)
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(polls.load(Ordering::SeqCst), 0);
        drop(held);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn real_resource_gets_run_in_parallel_while_an_import_is_admitted() {
        use super::super::{notify::llm_api, notify_knowledge};
        use axum::routing::get;

        crate::install_crypto_provider();
        let store = crate::notify::test_support::TestStore::new("parallel-resource-reads");
        let auth = crate::webui::listen::AuthState::open(Arc::clone(&store.1), None).unwrap();
        let imports = Arc::new(Semaphore::new(1));
        let _import = Arc::clone(&imports).acquire_owned().await.unwrap();
        let app = Router::new()
            .route("/knowledge", get(llm_api::list_llm_knowledge))
            .route("/memes", get(llm_api::list_llm_meme))
            .route("/packs", get(llm_api::list_llm_packs))
            .route("/document/{id}", get(notify_knowledge::get_document))
            .layer(Extension(auth))
            .layer(Extension(imports))
            .layer(Extension(ReadSlots(Arc::new(Semaphore::new(4)))));
        let replies = futures_util::future::join_all(
            [
                ("/knowledge", StatusCode::OK, "docs"),
                ("/memes", StatusCode::OK, "memes"),
                ("/packs", StatusCode::OK, "packs"),
                ("/document/missing", StatusCode::NOT_FOUND, "code"),
            ]
            .into_iter()
            .map(|(path, expected, field)| {
                let app = app.clone();
                async move {
                    let response = app
                        .oneshot(Request::get(path).body(Body::empty()).unwrap())
                        .await
                        .unwrap();
                    assert_eq!(response.status(), expected, "{path}");
                    let bytes = axum::body::to_bytes(response.into_body(), 64 * 1024)
                        .await
                        .unwrap();
                    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                    assert_eq!(body["success"], expected.is_success());
                    assert!(!body["data"][field].is_null(), "{path}: {body}");
                }
            }),
        )
        .await;
        assert_eq!(replies.len(), 4);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn worker_remains_bounded_after_caller_cancellation_without_blocking_the_executor() {
        let slots = Arc::new(Semaphore::new(1));
        let permit =
            ResourcePermit::admit(Arc::clone(&slots)).unwrap_or_else(|_| panic!("free slot"));
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, held) = std::sync::mpsc::channel();
        let caller = tokio::spawn(permit.run(move || {
            let _ = started.send(());
            held.recv().unwrap();
        }));
        ready.await.unwrap();
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            tokio::time::sleep(std::time::Duration::from_millis(1)),
        )
        .await
        .unwrap();
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        assert!(ResourcePermit::admit(Arc::clone(&slots)).is_err());
        release.send(()).unwrap();
        let _free = tokio::time::timeout(std::time::Duration::from_secs(2), slots.acquire_owned())
            .await
            .unwrap()
            .unwrap();
    }
}
