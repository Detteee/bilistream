//! Read-only typed learning activity; opening this panel performs no cleanup.
use super::notify::reply;
use super::notify_resources::ResourceReadPermit;
use super::notify_shared::Mutation;
use crate::notify::llm::learner::storage;
use axum::{http::StatusCode, response::Response};

pub(crate) async fn catalogue(
    permit: ResourceReadPermit,
    auth: Mutation,
    query: storage::Query,
) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return super::notify_domain::error(crate::notify::assistant_error::Error::Revoked);
            }
            match storage::catalogue(&auth.store(), &query) {
                Ok(page) if auth.current() => {
                    reply(StatusCode::OK, Some(serde_json::json!(page)), "")
                }
                Ok(_) => {
                    super::notify_domain::error(crate::notify::assistant_error::Error::Revoked)
                }
                Err(error) => super::notify_domain::error(error),
            }
        })
        .await
}
