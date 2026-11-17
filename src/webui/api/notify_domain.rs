//! Common operator-facing errors for concrete assistant domain commands.
use super::notify::reply;
use crate::notify::assistant_error::Error;
use axum::{http::StatusCode, response::Response};
use serde_json::json;

pub(super) fn error(problem: Error) -> Response {
    if let Error::Knowledge(problem) = problem {
        return super::notify_knowledge::error_reply(problem);
    }
    let status = match problem {
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::ReceiptExpired => StatusCode::GONE,
        Error::Conflict(_)
        | Error::Revoked
        | Error::OperationEpochChanged
        | Error::OperationReused
        | Error::CatalogueChanged
        | Error::ImpactChanged => StatusCode::CONFLICT,
        Error::Capacity(_) | Error::LifecycleInactive => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_REQUEST,
    };
    let outcome = if matches!(problem, Error::ReceiptExpired) {
        "unknown"
    } else {
        "not_sent"
    };
    reply(
        status,
        Some(json!({"code":problem.code(),"outcome":outcome})),
        problem.to_string(),
    )
}
