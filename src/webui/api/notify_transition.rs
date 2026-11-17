//! Explicit local-writer conversion controls, available before current settings
//! can be decoded. Ordinary shared-editor bindings require the current profile.
use super::notify::{reply, store_error_reply};
use super::notify_resources::{ResourcePermit, ResourceReadPermit};
use super::notify_shared::Mutation;
use crate::notify::assistant_transition::{self as transition, cluster, operator};
use crate::webui::listen::AuthState;
use axum::{http::StatusCode, response::Response, Extension, Json};
use serde_json::json;
use std::sync::Arc;

pub(crate) async fn status(
    permit: ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
) -> Response {
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || match operator::status(&store) {
            Ok(view) => reply(StatusCode::OK, Some(view), ""),
            Err(error) => store_error_reply(error),
        })
        .await
}

pub(crate) async fn preview(
    permit: ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
) -> Response {
    let store = Arc::clone(auth.runtime().membership.store());
    if cluster::authority::enabled(&store).unwrap_or(false) {
        return complete(async move {
            let _permit = permit;
            match cluster::preview(store).await {
                Ok(view) => reply(StatusCode::OK, Some(view), "请核对所有成员的转换范围"),
                Err(error) => store_error_reply(error),
            }
        })
        .await;
    }
    permit
        .reply(move || match operator::preview(&store) {
            Ok(view) => reply(StatusCode::OK, Some(view), "请核对保留和重置范围"),
            Err(error) => store_error_reply(error),
        })
        .await
}

pub(crate) async fn apply(
    permit: ResourcePermit,
    auth: Mutation,
    Json(review): Json<operator::Review>,
) -> Response {
    let store = auth.store();
    if review.batch.is_some() {
        return complete(async move {
            let _permit = permit;
            match cluster::apply(Arc::clone(&store), review, auth.guard()).await {
                Ok(view) => reply(StatusCode::OK, Some(view), "所有成员转换已完成"),
                Err(error) => transition_error(&store, error),
            }
        })
        .await;
    }
    permit
        .reply(
            move || match operator::apply(&store, &review, auth.guard()) {
                Ok(view) => reply(StatusCode::OK, Some(view), "转换已完成"),
                Err(error) => transition_error(&store, error),
            },
        )
        .await
}

// The coordinator owns admission through completion even if the browser
// disconnects while a local blocking conversion or a peer call is in flight.
async fn complete(work: impl std::future::Future<Output = Response> + Send + 'static) -> Response {
    match tokio::spawn(work).await {
        Ok(response) => response,
        Err(_) => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
            "转换操作未完成，请读取状态后继续",
        ),
    }
}

fn transition_error(store: &crate::storage::Store, error: std::io::Error) -> Response {
    if transition::pending(store).unwrap_or(false) {
        reply(
            StatusCode::CONFLICT,
            Some(json!({"outcome":"pending","transition":operator::status(store).ok()})),
            format!("转换待完成，请读取状态后使用原审核记录继续：{error}"),
        )
    } else {
        store_error_reply(error)
    }
}

pub(crate) async fn peer(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    Extension(caller): Extension<crate::cluster::peer_call::AuthenticatedNode>,
    Json(request): Json<cluster::Request>,
) -> Response {
    use axum::response::IntoResponse;
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(
            move || match cluster::handle(store, &caller.node_id, request) {
                Ok(result) => Json(result).into_response(),
                Err(error) => store_error_reply(error),
            },
        )
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{to_bytes, Body},
        http::Request,
        routing::get,
        Router,
    };
    use tower::ServiceExt;

    #[tokio::test]
    async fn signed_cluster_route_resumes_source_checkpoint_after_follower_refusal() {
        use axum::{
            extract::Request as HttpRequest,
            middleware::{self, Next},
            response::IntoResponse,
        };
        use std::sync::atomic::{AtomicBool, Ordering};
        let _state = crate::cluster::tests::ClusterStateGuard::new();
        crate::install_crypto_provider();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let mut fixture =
            cluster::tests::Fixture::new(["https://source.example.test", &address], false).await;
        let auth = AuthState::open(Arc::clone(&fixture.follower.1), None).unwrap();
        let refuse = Arc::new(AtomicBool::new(false));
        let gate = Arc::clone(&refuse);
        let lose_release = Arc::new(AtomicBool::new(false));
        let release_gate = Arc::clone(&lose_release);
        let app = crate::webui::server::build_app(crate::AppState::new(), auth)
            .layer(Extension(Arc::new(tokio::sync::Semaphore::new(1))))
            .layer(middleware::from_fn(
                move |request: HttpRequest, next: Next| {
                    let refuse = Arc::clone(&gate);
                    let lose_release = Arc::clone(&release_gate);
                    async move {
                        if request.uri().path()
                            != crate::cluster::peer_call::routes::ASSISTANT_TRANSITION.path
                        {
                            return next.run(request).await;
                        }
                        if refuse.load(Ordering::SeqCst) {
                            return StatusCode::SERVICE_UNAVAILABLE.into_response();
                        }
                        let (parts, body) = request.into_parts();
                        let bytes = to_bytes(body, cluster::REQUEST_BYTES).await.unwrap();
                        let release = matches!(
                            serde_json::from_slice::<cluster::Request>(&bytes),
                            Ok(cluster::Request::Release { .. })
                        );
                        let response = next
                            .run(HttpRequest::from_parts(parts, Body::from(bytes)))
                            .await;
                        if release && lose_release.swap(false, Ordering::SeqCst) {
                            StatusCode::SERVICE_UNAVAILABLE.into_response()
                        } else {
                            response
                        }
                    }
                },
            ));
        let unsigned = app
            .clone()
            .oneshot(
                Request::post(crate::cluster::peer_call::routes::ASSISTANT_TRANSITION.path)
                    .header("content-type", "application/json")
                    .body(Body::from(
                        serde_json::to_vec(&cluster::Request::Inspect(fixture.seed())).unwrap(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(unsigned.status().is_client_error());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap();
        });
        let shown = cluster::preview(Arc::clone(&fixture.source.1))
            .await
            .unwrap();
        let review: operator::Review = serde_json::from_value(shown["review"].clone()).unwrap();
        refuse.store(true, Ordering::SeqCst);
        assert!(cluster::apply(
            Arc::clone(&fixture.source.1),
            review.clone(),
            Arc::new(|| true)
        )
        .await
        .is_err());
        assert!(transition::pending(&fixture.source.1).unwrap());
        assert!(!transition::pending(&fixture.follower.1).unwrap());
        let status = operator::status(&fixture.source.1).unwrap();
        let resumed: operator::Review = serde_json::from_value(status["review"].clone()).unwrap();
        assert_eq!(review.batch, resumed.batch);
        refuse.store(false, Ordering::SeqCst);
        lose_release.store(true, Ordering::SeqCst);
        assert!(
            cluster::apply(Arc::clone(&fixture.source.1), resumed, Arc::new(|| true))
                .await
                .is_err()
        );
        assert!(transition::pending(&fixture.source.1).unwrap());
        assert!(!transition::pending(&fixture.follower.1).unwrap());
        assert_eq!(
            crate::notify::llm::knowledge::replication::receipt(&fixture.source.1).unwrap(),
            crate::notify::llm::knowledge::replication::receipt(&fixture.follower.1).unwrap()
        );
        // The follower committed admission before its signed reply was lost.
        // A later edit must survive source-process restart and batch recovery.
        fixture
            .follower
            .1
            .transaction(|tx| {
                let mut value = tx
                    .read(crate::notify::persona::PERSONA_RECORD)?
                    .unwrap()
                    .value;
                value["cards"][0]["content"] = json!("转换完成后保存的内容");
                tx.write(crate::notify::persona::PERSONA_RECORD, value)?;
                Ok(())
            })
            .unwrap();
        drop(std::mem::replace(
            &mut fixture.source.1,
            Arc::clone(&fixture.follower.1),
        ));
        fixture.source.1 = crate::storage::Store::open(
            fixture.source.0.join("data"),
            fixture.source.0.join("keys/master.key"),
        )
        .unwrap();
        {
            let mut state = crate::cluster::cluster_state_write();
            state.execution_epoch = state.execution_epoch.wrapping_add(1);
        }
        let status = operator::status(&fixture.source.1).unwrap();
        let resumed: operator::Review = serde_json::from_value(status["review"].clone()).unwrap();
        assert_eq!(review.batch, resumed.batch);
        let completed = cluster::apply(Arc::clone(&fixture.source.1), resumed, Arc::new(|| true))
            .await
            .unwrap();
        assert_eq!(completed["state"], "complete");
        assert_eq!(
            operator::status(&fixture.follower.1).unwrap()["state"],
            "complete"
        );
        assert_eq!(
            fixture
                .follower
                .1
                .read(crate::notify::persona::PERSONA_RECORD)
                .unwrap()
                .unwrap()
                .value["cards"][0]["content"],
            "转换完成后保存的内容"
        );
        server.abort();
    }

    #[tokio::test]
    async fn browser_authority_and_review_token_guard_the_real_conversion_route() {
        let fixture = transition::predecessor_fixture();
        let auth = AuthState::open(Arc::clone(&fixture.1), None).unwrap();
        let app = Router::new()
            .route("/transition", get(status).post(apply))
            .route("/preview", get(preview))
            .layer(Extension(auth))
            .layer(Extension(crate::webui::listen::AuthGeneration(None)))
            .layer(Extension(Arc::new(tokio::sync::Semaphore::new(1))))
            .layer(Extension(super::super::notify_resources::ReadSlots(
                Arc::new(tokio::sync::Semaphore::new(1)),
            )));
        let response = app
            .clone()
            .oneshot(Request::get("/preview").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let body: serde_json::Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 64 * 1024).await.unwrap())
                .unwrap();
        let review = body["data"]["review"].clone();
        for origin in ["https://foreign.invalid", "http://127.0.0.1"] {
            let response = app
                .clone()
                .oneshot(
                    Request::post("/transition")
                        .header("host", "127.0.0.1")
                        .header("origin", origin)
                        .header("content-type", "application/json")
                        .body(Body::from(serde_json::to_vec(&review).unwrap()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                if origin.contains("foreign") {
                    StatusCode::FORBIDDEN
                } else {
                    StatusCode::OK
                }
            );
            if origin.contains("foreign") {
                assert!(fixture.1.read(transition::RECORD).unwrap().is_none());
            }
        }
        assert_eq!(operator::status(&fixture.1).unwrap()["state"], "complete");
    }
}
