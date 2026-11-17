use std::sync::Arc;

use axum::{extract::Extension, http::StatusCode, response::Response, Json};
use base64::Engine;
use serde_json::json;

use super::notify::{forbidden_origin, reply};
use super::notify_resources::{ResourcePermit, ResourceReadPermit};
use super::notify_shared::Mutation;
use crate::notify::assistant_error::Error;
use crate::notify::llm::{knowledge::publication, packs};
use crate::webui::listen::AuthState;

fn error(error: Error) -> Response {
    if let Error::Knowledge(error) = error {
        return super::notify_knowledge::error_reply(error);
    }
    let status = match error {
        Error::Conflict(_)
        | Error::Revoked
        | Error::OperationReused
        | Error::OperationEpochChanged => StatusCode::CONFLICT,
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::Capacity(_) => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_REQUEST,
    };
    reply(
        status,
        Some(json!({"code":error.code()})),
        error.to_string(),
    )
}

pub(crate) async fn operation(
    permit: ResourceReadPermit,
    auth: Mutation,
    key: crate::notify::assistant_operations::OperationKey,
) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return forbidden_origin();
            }
            match crate::notify::assistant_operations::operation_receipt(&auth.store(), &key) {
                Ok(receipt)
                    if auth.current() && receipt.operation_kind == "knowledge_publication" =>
                {
                    reply(StatusCode::OK, Some(json!({"receipt":receipt})), "")
                }
                Ok(_) => error(Error::OperationReused),
                Err(problem) => super::notify_learned::error(problem),
            }
        })
        .await
}

pub(crate) async fn prepare(
    permit: ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
    Json(body): Json<publication::PrepareRequest>,
) -> Response {
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || match publication::prepare(&store, &body) {
            Ok(data) => reply(StatusCode::OK, Some(json!(data)), ""),
            Err(problem) => error(problem),
        })
        .await
}

pub(crate) async fn preview(
    permit: ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
    Json(body): Json<publication::PreviewRequest>,
) -> Response {
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || match publication::preview(&store, &body) {
            Ok(data) => reply(StatusCode::OK, Some(json!(data)), ""),
            Err(problem) => error(problem),
        })
        .await
}

pub(crate) async fn commit_authorized(
    permit: ResourcePermit,
    auth: Mutation,
    body: publication::CommitRequest,
) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let store = auth.store();
    permit
        .reply(
            move || match publication::commit(&store, &body, &|| auth.current()) {
                Ok(receipt) => reply(
                    StatusCode::OK,
                    Some(json!({"receipt":receipt,"model_called":false})),
                    "资料已保存",
                ),
                Err(problem) => error(problem),
            },
        )
        .await
}

pub(crate) async fn export_shared_authorized(
    permit: ResourcePermit,
    auth: Mutation,
    body: packs::export::Request,
) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let store = auth.store();
    permit.reply(move || {
        if !auth.current() { return forbidden_origin() }
        match packs::export::build(&store, &body) {
            Ok(_) if !auth.current() => forbidden_origin(),
            Ok(bytes) if bytes.len() > (super::notify_shared::RESPONSE_BYTES - 4096) / 4 * 3 => reply(StatusCode::PAYLOAD_TOO_LARGE, Some(json!({"code":"packs_capacity","outcome":"not_sent"})), "所选文件超过共享下载容量，请减少文件"),
            Ok(bytes) => reply(StatusCode::OK, Some(json!({"filename":format!("{}.zip",body.id),"content_type":"application/zip","base64":base64::engine::general_purpose::STANDARD.encode(bytes)})), ""),
            Err(problem) => reply(StatusCode::BAD_REQUEST, Some(json!({"code":problem.code()})), problem.to_string()),
        }
    }).await
}
