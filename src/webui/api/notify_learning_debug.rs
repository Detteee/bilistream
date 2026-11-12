use super::*;
use serde::Serialize;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Read {
    id: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Discard {
    id: String,
    execution_node: String,
    revision: u64,
}

fn valid_id(id: &str) -> bool {
    id.starts_with("lb_")
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn server_node(store: &crate::storage::Store) -> Result<String, Error> {
    let document = store.read("config.json").map_err(memory_error)?;
    let document = document.ok_or(Error::Invalid("debug_execution_node"))?;
    let node = document
        .value
        .pointer("/cluster/node_id")
        .and_then(Value::as_str)
        .ok_or(Error::Invalid("debug_execution_node"))?;
    Ok(if node.is_empty() {
        "local".into()
    } else {
        node.into()
    })
}

fn projected(store: &crate::storage::Store, id: &str) -> Result<Value, Error> {
    if !valid_id(id) {
        return Err(Error::Invalid("debug_batch_id"));
    }
    let local = server_node(store)?;
    let mut data = serde_json::to_value(learning::debug::read(store, id)?)
        .map_err(|_| Error::Invalid("debug_view"))?;
    if data["execution_node"]
        .as_str()
        .is_some_and(|node| node != local)
    {
        data["availability"] = json!("wrong_execution_node");
        data["rows"] = json!([]);
        data["counts"] = Value::Null;
    }
    data["server_node"] = json!(local);
    Ok(data)
}

pub(crate) async fn read(permit: ResourceReadPermit, auth: Mutation, body: Read) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let store = auth.store();
    permit
        .reply(move || {
            if !auth.current() {
                return forbidden_origin();
            }
            match projected(&store, &body.id) {
                Ok(data) if auth.current() => reply(StatusCode::OK, Some(data), ""),
                Ok(_) => forbidden_origin(),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn discard(permit: ResourcePermit, auth: Mutation, body: Discard) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    if !valid_id(&body.id)
        || body.execution_node.is_empty()
        || body.execution_node.len() > 128
        || body.execution_node.chars().any(char::is_control)
        || body.revision == 0
    {
        return error(Error::Invalid("debug_capture"));
    }
    let store = auth.store();
    permit
        .reply(move || {
            let result = server_node(&store).and_then(|local| {
                if !auth.current() || local != body.execution_node {
                    return Err(Error::Revoked);
                }
                let view = learning::debug::discard(
                    &store,
                    &body.id,
                    &body.execution_node,
                    body.revision,
                    &|| auth.current(),
                )?;
                let mut data =
                    serde_json::to_value(view).map_err(|_| Error::Invalid("debug_view"))?;
                data["server_node"] = json!(local);
                if !auth.current() {
                    return Err(Error::Revoked);
                }
                Ok(data)
            });
            match result {
                Ok(data) => reply(StatusCode::OK, Some(data), "已丢弃此临时输入副本"),
                Err(problem) => error(problem),
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;
    use axum::{
        body::{to_bytes, Body},
        http::Request,
        routing::post,
        Router,
    };
    use tower::ServiceExt;

    async fn read_route(
        permit: ResourceReadPermit,
        auth: Mutation,
        Json(body): Json<Read>,
    ) -> Response {
        read(permit, auth, body).await
    }

    async fn discard_route(
        permit: ResourcePermit,
        auth: Mutation,
        Json(body): Json<Discard>,
    ) -> Response {
        discard(permit, auth, body).await
    }

    fn fixture_with_slots(reads: Arc<tokio::sync::Semaphore>) -> (TestStore, Router) {
        let temp = TestStore::new("learning-debug-api");
        temp.1
            .write(
                "config.json",
                serde_json::to_value(crate::test_support::config("ny", 0)).unwrap(),
            )
            .unwrap();
        let auth = AuthState::open(Arc::clone(&temp.1), None).unwrap();
        let app = Router::new()
            .route("/read", post(read_route))
            .route("/discard", post(discard_route))
            .layer(Extension(auth))
            .layer(Extension(AuthGeneration(None)))
            .layer(Extension(Arc::new(tokio::sync::Semaphore::new(1))))
            .layer(Extension(super::super::super::notify_resources::ReadSlots(
                reads,
            )));
        (temp, app)
    }

    fn fixture() -> (TestStore, Router) {
        fixture_with_slots(Arc::new(tokio::sync::Semaphore::new(1)))
    }

    fn request(path: &str, body: Value) -> Request<Body> {
        Request::post(path)
            .header("content-type", "application/json")
            .header("host", "127.0.0.1")
            .header("origin", "http://127.0.0.1")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap()
    }

    async fn body(response: Response) -> Value {
        serde_json::from_slice(&to_bytes(response.into_body(), 128 * 1024).await.unwrap()).unwrap()
    }

    #[tokio::test]
    async fn absent_window_is_explicit_and_discard_never_creates_learning_state() {
        let (temp, app) = fixture();
        drop(crate::notify::llm::knowledge::open(&temp.1).unwrap());
        let before = crate::notify::llm::knowledge::replication::receipt(&temp.1).unwrap();
        let id = format!("lb_{}", "a".repeat(64));
        let response = app
            .clone()
            .oneshot(request("/read", json!({"id":id})))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let view = body(response).await;
        assert_eq!(view["data"]["availability"], "not_recorded");
        assert_eq!(view["data"]["server_node"], "ny");
        assert_eq!(view["data"]["rows"], json!([]));
        let response = app
            .oneshot(request(
                "/discard",
                json!({"id":id,"execution_node":"ny","revision":1}),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(learning::batches(&temp.1, 10).unwrap().len(), 0);
        assert_eq!(learning::changes(&temp.1, 10).unwrap().len(), 0);
        assert_eq!(
            crate::notify::llm::knowledge::replication::receipt(&temp.1).unwrap(),
            before
        );
    }

    #[tokio::test]
    async fn debug_requires_origin_read_slots_and_exact_execution_node() {
        let (_temp, app) = fixture();
        let id = format!("lb_{}", "b".repeat(64));
        let mut denied = request("/read", json!({"id":id}));
        denied
            .headers_mut()
            .insert("origin", "https://elsewhere.example".parse().unwrap());
        let response = app.clone().oneshot(denied).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let response = app
            .clone()
            .oneshot(request(
                "/discard",
                json!({"id":id,"execution_node":"jp","revision":1}),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let response = app
            .clone()
            .oneshot(request("/read", json!({"id":"../window"})))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let slots = Arc::new(tokio::sync::Semaphore::new(1));
        let _held = Arc::clone(&slots).acquire_owned().await.unwrap();
        let (_busy_temp, busy) = fixture_with_slots(slots);
        let response = busy
            .oneshot(request("/read", json!({"id":id})))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    }
}
