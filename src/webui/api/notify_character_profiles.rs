use axum::{http::StatusCode, response::Response};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::notify::{
    bot_profile,
    llm::{characters::profiles, knowledge, learning},
};
use crate::webui::api::{
    notify::reply,
    notify_learning_manage::error as learning_error,
    notify_resources::{ResourcePermit, ResourceReadPermit},
    notify_shared::Mutation,
};

fn error(problem: learning::Error) -> Response {
    if let learning::Error::Knowledge(knowledge::Error::Sync(problem)) = &problem {
        if let Some(mut refusal) = bot_profile::refusal(problem)
            .filter(|refusal| refusal.code() == "text_publication_pending")
        {
            refusal.data["outcome"] = json!("not_sent");
            return reply(StatusCode::CONFLICT, Some(refusal.data), refusal.message);
        }
    }
    learning_error(problem)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Identifier {
    pub id: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Initialize {
    pub operation: learning::OperationKey,
}

fn publication(store: &crate::storage::Store) -> Result<&'static str, learning::Error> {
    Ok(
        if bot_profile::load(store)
            .map_err(knowledge::Error::Sync)?
            .is_some_and(|profile| profile.text_pending)
        {
            "pending"
        } else {
            "current"
        },
    )
}

pub(crate) async fn catalogue(
    permit: ResourceReadPermit,
    auth: Mutation,
    body: profiles::CatalogueQuery,
) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(learning::Error::Revoked);
            }
            let store = auth.store();
            let namespace = match crate::webui::api::notify_shared::learning_namespace(&store) {
                Ok(namespace) => namespace,
                Err(_) => return error(learning::Error::Revoked),
            };
            match profiles::catalogue(&store, &body, &namespace) {
                Ok(data) => reply(StatusCode::OK, Some(data), ""),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn detail(
    permit: ResourceReadPermit,
    auth: Mutation,
    body: Identifier,
) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(learning::Error::Revoked);
            }
            let store = auth.store();
            let result = (|| {
                let record =
                    profiles::lookup(&store, &body.id)?.ok_or(learning::Error::NotFound)?;
                let mut data = serde_json::to_value(record)
                    .map_err(|_| learning::Error::Invalid("character_profile"))?;
                data["initialized"] = json!(profiles::initialized(&store)?);
                data["operation_epoch"] = json!(
                    learning::lifecycle_state(&store)?.map_or(0, |state| state.operation_epoch)
                );
                data["publication"] = json!(publication(&store)?);
                Ok::<_, learning::Error>(data)
            })();
            match result {
                Ok(data) => reply(StatusCode::OK, Some(data), ""),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn initialize_preview(permit: ResourceReadPermit, auth: Mutation) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(learning::Error::Revoked);
            }
            let store = auth.store();
            let result = (|| {
                let state = learning::lifecycle_state(&store)?;
                let status = bot_profile::character_upgrade_status(&store)
                    .map_err(knowledge::Error::Sync)?;
                let mut data = serde_json::to_value(status)
                    .map_err(|_| learning::Error::Invalid("character_upgrade"))?;
                data["initialized"] = json!(state
                    .as_ref()
                    .is_some_and(|state| state.characters_initialized));
                data["lifecycle_active"] = json!(state.is_some());
                data["operation_epoch"] =
                    json!(state.as_ref().map_or(0, |state| state.operation_epoch));
                data["profiles"] = json!(profiles::seeds());
                data["implicit_persona_id"] =
                    json!(profiles::implicit_persona_in(&knowledge::open(&store)?)?);
                Ok::<_, learning::Error>(data)
            })();
            match result {
                Ok(data) => reply(StatusCode::OK, Some(data), ""),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn initialize(
    permit: ResourcePermit,
    auth: Mutation,
    body: Initialize,
) -> Response {
    permit
        .reply(move || {
            match bot_profile::initialize_characters(&auth.store(), &body.operation, &|| {
                auth.current()
            }) {
                Ok(receipt) => reply(
                    StatusCode::OK,
                    Some(json!({"receipt":receipt})),
                    "角色资料已初始化",
                ),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn save(
    permit: ResourcePermit,
    auth: Mutation,
    body: profiles::SaveRequest,
) -> Response {
    permit
        .reply(
            move || match profiles::save_guarded(&auth.store(), &body, &|| auth.current()) {
                Ok(receipt) => reply(
                    StatusCode::OK,
                    Some(json!({"receipt":receipt})),
                    "角色资料已保存",
                ),
                Err(problem) => error(problem),
            },
        )
        .await
}

pub(crate) async fn delete_preview(
    permit: ResourceReadPermit,
    auth: Mutation,
    body: profiles::Target,
) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(learning::Error::Revoked);
            }
            match profiles::delete_preview(&auth.store(), &body) {
                Ok(impact) => reply(StatusCode::OK, Some(json!(impact)), ""),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn delete(
    permit: ResourcePermit,
    auth: Mutation,
    body: profiles::DeleteRequest,
) -> Response {
    permit
        .reply(
            move || match profiles::delete_guarded(&auth.store(), &body, &|| auth.current()) {
                Ok(receipt) => reply(
                    StatusCode::OK,
                    Some(json!({"receipt":receipt})),
                    "角色资料已删除，原关联保留为不可用",
                ),
                Err(problem) => error(problem),
            },
        )
        .await
}
