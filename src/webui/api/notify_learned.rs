//! Typed knowledge commands use the shared writer binding and bounded resource slots.
use super::notify::reply;
use super::notify_resources::{ResourcePermit, ResourceReadPermit};
use super::notify_shared::Mutation;
use crate::notify::assistant_error::Error;
use crate::notify::assistant_operations as operations;
use crate::notify::llm::learned;
use axum::{http::StatusCode, response::Response};
use serde_json::json;

pub(super) fn error(error: Error) -> Response {
    super::notify_domain::error(error)
}
fn result(
    store: &crate::storage::Store,
    result: Result<operations::OperationReceipt, Error>,
) -> Response {
    match result {
        Ok(receipt) => match learned::item_for_receipt(store, &receipt) {
            Ok(item) => reply(
                StatusCode::OK,
                Some(json!({"receipt":receipt,"item":item})),
                "",
            ),
            Err(_) => reply(
                StatusCode::CONFLICT,
                Some(
                    json!({"receipt":receipt,"outcome":"committed","code":"readback_unavailable"}),
                ),
                "内容已保存，读取结果待核对",
            ),
        },
        Err(problem) => error(problem),
    }
}

pub(crate) async fn catalogue(
    permit: ResourceReadPermit,
    auth: Mutation,
    query: learned::Query,
) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(Error::Revoked);
            }
            match learned::catalogue(&auth.store(), &query) {
                Ok(page) if auth.current() => reply(StatusCode::OK, Some(json!(page)), ""),
                Ok(_) => error(Error::Revoked),
                Err(problem) => error(problem),
            }
        })
        .await
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identifier {
    pub id: String,
}

pub(crate) async fn item(
    permit: ResourceReadPermit,
    auth: Mutation,
    request: Identifier,
) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(Error::Revoked);
            }
            if !request.id.starts_with("li_")
                || request.id.len() > 128
                || !request
                    .id
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || b"_-".contains(&ch))
            {
                return error(Error::Invalid("learned_identity"));
            }
            let store = auth.store();
            let result = (|| {
                let conn = crate::notify::llm::knowledge::read(&store)?;
                let item = learned::item_in(&conn, &request.id)?.ok_or(Error::NotFound)?;
                let source_review = learned::source_record::review_in(&conn, &item)?;
                let mut view = json!(item);
                view["source_review"] = source_review;
                Ok::<_, Error>(json!({"available":true,"item":view,
                "operation_epoch":operations::epoch_in(&conn)?,"scopes":learned::scopes(&store)?}))
            })();
            match result {
                Ok(data) if auth.current() => reply(StatusCode::OK, Some(data), ""),
                Ok(_) => error(Error::Revoked),
                Err(problem) => error(problem),
            }
        })
        .await
}
pub(crate) async fn operation(
    permit: ResourceReadPermit,
    auth: Mutation,
    key: operations::OperationKey,
) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(Error::Revoked);
            }
            let store = auth.store();
            let receipt = operations::operation_receipt(&store, &key).and_then(|receipt| {
                if !matches!(
                    receipt.operation_kind.as_str(),
                    "learned_create" | "learned_command"
                ) || !auth.current()
                {
                    Err(Error::Revoked)
                } else {
                    Ok(receipt)
                }
            });
            result(&store, receipt)
        })
        .await
}
pub(crate) async fn create(
    permit: ResourcePermit,
    auth: Mutation,
    request: learned::Create,
) -> Response {
    permit
        .reply(move || {
            let store = auth.store();
            result(
                &store,
                learned::create(&store, &request, &|| auth.current()),
            )
        })
        .await
}
pub(crate) async fn command(
    permit: ResourcePermit,
    auth: Mutation,
    request: learned::Command,
) -> Response {
    permit
        .reply(move || {
            let store = auth.store();
            result(
                &store,
                learned::command(&store, &request, &|| auth.current()),
            )
        })
        .await
}
