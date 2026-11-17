use axum::{http::StatusCode, response::Response};
use serde_json::{json, Value};

use crate::notify::llm::knowledge;
use crate::notify::assistant_error::Error;
use crate::notify::assistant_operations as operations;
use crate::notify::{assistant_plugins as plugins, bot_profile};
use crate::storage::Store;

use super::notify::reply;
use super::notify_resources::{ResourcePermit, ResourceReadPermit};
use super::notify_shared::Mutation;

mod catalogue;
mod media;
mod protocol;
mod reads;
mod writes;

pub(crate) use protocol::{Read, Write};
pub(crate) use reads::read;
pub(crate) use writes::write;

fn domain_error(problem: Error) -> Response {
    super::notify_domain::error(problem)
}

fn source_error(problem: plugins::source::Error) -> Response {
    let status = match &problem {
        plugins::source::Error::Changed => StatusCode::CONFLICT,
        plugins::source::Error::NotFound => StatusCode::NOT_FOUND,
        plugins::source::Error::Busy => StatusCode::SERVICE_UNAVAILABLE,
        plugins::source::Error::Unavailable(_) => StatusCode::BAD_GATEWAY,
        plugins::source::Error::Capacity(_) => StatusCode::PAYLOAD_TOO_LARGE,
        plugins::source::Error::Invalid(_) => StatusCode::BAD_REQUEST,
        plugins::source::Error::Io(_) => StatusCode::INTERNAL_SERVER_ERROR,
    };
    reply(
        status,
        Some(json!({"code":problem.code(),"outcome":"not_sent"})),
        problem.to_string(),
    )
}

fn current_publication(store: &Store) -> Result<&'static str, Error> {
    Ok(
        if bot_profile::load(store)
            .map_err(knowledge::Error::Sync)?
            .is_some_and(|meta| meta.text_pending)
        {
            "pending"
        } else {
            "current"
        },
    )
}

fn descriptor(
    store: &Store,
    plugin_id: &str,
    source_id: &str,
) -> Result<plugins::source::SourceDescriptor, Error> {
    let source = plugins::source_in(&knowledge::open(store)?, plugin_id, "")?
        .ok_or(Error::NotFound)?;
    if !source_id.is_empty() && source.descriptor.id != source_id {
        return Err(Error::Invalid("plugin_source_identity"));
    }
    Ok(source.descriptor)
}
