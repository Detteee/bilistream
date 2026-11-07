use super::*;
use crate::notify::test_support::TestStore;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

async fn value(response: Response) -> Value {
    serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), RESPONSE_BYTES)
            .await
            .unwrap(),
    )
    .unwrap()
}

fn expected() -> Binding {
    Binding {
        writer: "ny".into(),
        namespace: "a".repeat(64),
    }
}

fn peer_response(status: u16, body: Value) -> crate::cluster::peer_auth::PeerResponse {
    crate::cluster::peer_auth::PeerResponse {
        status,
        content_type: "application/json".into(),
        body: serde_json::to_vec(&body).unwrap(),
    }
}

#[tokio::test]
async fn sent_success_without_namespace_is_unknown_and_explicit_conflict_stays_not_sent() {
    let expected = expected();
    for body in [
        json!({"success":true,"data":{"revision":12}}),
        json!({"success":true,"shared_edit":{"binding":{"writer":"ca","namespace":"a".repeat(64)}}}),
    ] {
        let response =
            decode_forward_response(peer_response(200, body), true, "ny", Some(&expected));
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let response = value(response).await;
        assert_eq!(response["data"]["outcome"], "unknown");
    }
    let response = decode_forward_response(
        peer_response(
            409,
            json!({
                "success":false,"data":{"code":"shared_binding_changed","outcome":"not_sent"},
                "shared_edit":{"binding":{"writer":"ny","namespace":"b".repeat(64)}}
            }),
        ),
        true,
        "ny",
        Some(&expected),
    );
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let response = value(response).await;
    assert_eq!(response["data"]["code"], "shared_binding_changed");
    assert_eq!(response["data"]["outcome"], "not_sent");
}

#[tokio::test]
async fn a_committed_readback_conflict_remains_committed_after_forwarding() {
    let expected = expected();
    let response = decode_forward_response(
        peer_response(
            409,
            json!({
                "success":false,
                "data":{"code":"revision_conflict","revision":13,"outcome":"committed"},
                "shared_edit":{"binding":expected},
            }),
        ),
        true,
        "ny",
        Some(&expected),
    );
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let response = value(response).await;
    assert_eq!(response["data"]["outcome"], "committed");
    assert_eq!(response["data"]["code"], "revision_conflict");
}

#[tokio::test]
async fn committed_not_found_is_not_mistaken_for_an_unsupported_peer_route() {
    let expected = expected();
    for with_metadata in [false, true] {
        for outcome in ["committed", "unknown"] {
            let mut body = json!({
                "success":false,
                "data":{"code":"meme_not_found","outcome":outcome},
            });
            if with_metadata {
                body["shared_edit"] = json!({"binding":expected});
            }
            let response =
                decode_forward_response(peer_response(404, body), true, "ny", Some(&expected));
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            let response = value(response).await;
            assert_eq!(response["data"]["outcome"], outcome);
        }
    }
    let response = decode_forward_response(
        peer_response(404, json!({"success":false})),
        true,
        "ny",
        Some(&expected),
    );
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let response = value(response).await;
    assert_eq!(response["data"]["code"], "shared_unavailable");
    assert_eq!(response["data"]["outcome"], "not_sent");
}

#[test]
fn typed_commands_reject_arbitrary_routes_mixed_config_and_unknown_fields() {
    for request in [
        json!({"operation":"proxy","payload":{"path":"/api/config"}}),
        json!({"operation":"settings","payload":{},"path":"/api/config"}),
        json!({"operation":"settings","payload":{"unexpected":1}}),
        json!({"operation":"config","payload":{"config":{"llm":{},"qq":{}},"expected_revision":2}}),
        json!({"operation":"providers","payload":{"expected_revision":2,"providers":[],"cookie":"forbidden"}}),
    ] {
        assert!(
            serde_json::from_value::<Request>(request.clone()).is_err(),
            "{request}"
        );
    }
    let request =
        serde_json::from_value::<Request>(json!({"operation":"settings","payload":{}})).unwrap();
    assert!(request.operation.is_read());
}

#[test]
fn store_commit_rechecks_admission_after_the_edit_and_rolls_back() {
    let temp = TestStore::new("shared-store-admission");
    let admitted = Arc::new(AtomicBool::new(true));
    let current = Arc::clone(&admitted);
    let error = crate::notify::bot_profile::mutate_checked(
        &temp.1,
        Arc::new(move || current.load(Ordering::SeqCst)),
        move |tx| {
            tx.write("shared-admission-test", json!({"saved":true}))?;
            admitted.store(false, Ordering::SeqCst);
            Ok(())
        },
    )
    .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    assert!(temp.1.read("shared-admission-test").unwrap().is_none());
}

#[test]
fn knowledge_commit_rechecks_after_sql_change_and_preserves_receipt_on_rejection() {
    use crate::notify::llm::knowledge;
    let temp = TestStore::new("shared-knowledge-admission");
    let document = knowledge::upload(
        &temp.1,
        "fixture.md",
        "original",
        b"fixed context",
        knowledge::Scope::all(),
    )
    .unwrap();
    let receipt = knowledge::replication::receipt(&temp.1).unwrap();
    let admitted = AtomicBool::new(true);
    let result = knowledge::replication::edit_with_guarded(
        &temp.1,
        &|| admitted.load(Ordering::SeqCst),
        |tx| {
            tx.execute(
                "UPDATE docs SET title='changed' WHERE id=?1",
                [&document.id],
            )
            .map_err(knowledge::Error::Db)?;
            admitted.store(false, Ordering::SeqCst);
            Ok::<_, knowledge::Error>(())
        },
    );
    assert!(matches!(result, Err(knowledge::Error::Revoked)));
    assert_eq!(
        knowledge::get_document(&temp.1, &document.id)
            .unwrap()
            .meta
            .title,
        "original"
    );
    assert_eq!(knowledge::replication::receipt(&temp.1).unwrap(), receipt);
    assert!(
        !crate::notify::bot_profile::load(&temp.1)
            .unwrap()
            .unwrap()
            .text_pending
    );
}

#[tokio::test]
async fn shared_peer_saturation_refuses_before_body_polling() {
    use axum::{body::Body, http::Request as HttpRequest};
    use tower::ServiceExt;
    crate::install_crypto_provider();
    let temp = TestStore::new("shared-peer-admission");
    let auth = AuthState::open(Arc::clone(&temp.1), None).unwrap();
    let slots = Arc::new(tokio::sync::Semaphore::new(4));
    let app = crate::webui::server::build_app(crate::AppState::new(), auth)
        .layer(Extension(PeerSlots(Arc::clone(&slots))));
    let mut permits = Vec::new();
    for _ in 0..4 {
        permits.push(Arc::clone(&slots).try_acquire_owned().unwrap());
    }
    let polls = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&polls);
    let body = Body::from_stream(futures_util::stream::poll_fn(move |_| {
        observed.fetch_add(1, Ordering::SeqCst);
        std::task::Poll::Ready(Some(Ok::<_, io::Error>(axum::body::Bytes::from_static(
            b"{}",
        ))))
    }));
    let response = app
        .oneshot(
            HttpRequest::post(peer_call::routes::NOTIFY_SHARED.path)
                .header("authorization", "Bilistream-Node-v1 invalid")
                .body(body)
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(polls.load(Ordering::SeqCst), 0);
    drop(permits);
}
