use axum::{http::StatusCode, response::Response};
use serde::{Deserialize, Serialize};
use serde_json::json;
use base64::Engine;

use crate::notify::{
    bot_profile,
    llm::{
        characters::{assets, profiles},
        knowledge, learning,
    },
    stickers,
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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReferenceUpload {
    operation_id: String,
    sha256: String,
    name: String,
    base64: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReferenceUploadStatus {
    operation_id: String,
}

fn uploaded(item: stickers::Item) -> Response {
    reply(
        StatusCode::OK,
        Some(json!({"operation_id":item.id,"asset":item,"associated":false})),
        "参考图已上传，选择角色并保存关联后生效",
    )
}

pub(crate) async fn reference_upload(
    permit: ResourcePermit,
    auth: Mutation,
    body: ReferenceUpload,
) -> Response {
    if !stickers::references::operation_valid(&body.operation_id)
        || body.operation_id[1..] != body.sha256
        || body.base64.len() > stickers::references::MAX_UPLOAD_BYTES.div_ceil(3) * 4
    {
        return reply(
            StatusCode::BAD_REQUEST,
            Some(json!({"code":"invalid_reference_upload"})),
            "参考图过大或内容摘要无效",
        );
    }
    crate::notify::media::run_admitted(move || {
        let _permit = permit;
        if !auth.current() {
            return error(learning::Error::Revoked);
        }
        let bytes = match base64::engine::general_purpose::STANDARD.decode(&body.base64) {
            Ok(bytes) if bytes.len() <= stickers::references::MAX_UPLOAD_BYTES
                && crate::notify::llm::characters::fingerprint(&bytes) == body.sha256 => bytes,
            _ => return reply(StatusCode::BAD_REQUEST, Some(json!({"code":"invalid_reference_upload"})), "参考图内容摘要不匹配或文件过大"),
        };
        let store = auth.store();
        if let Err(problem) = bot_profile::activate_reference_assets(&store, auth.guard()) {
            return crate::webui::api::notify::store_error_reply(problem);
        }
        match stickers::references::add(&store, &body.operation_id, &body.name, &bytes, &|| auth.current()) {
            Ok(item) => uploaded(item),
            Err(problem) => crate::webui::api::notify_stickers::error_reply(problem),
        }
    }).await.unwrap_or_else(|| reply(StatusCode::INTERNAL_SERVER_ERROR, None, "参考图上传未完成，请读取原上传结果核对"))
}

pub(crate) async fn reference_upload_status(
    permit: ResourceReadPermit,
    auth: Mutation,
    body: ReferenceUploadStatus,
) -> Response {
    permit
        .reply(move || {
            if !auth.current() {
                return error(learning::Error::Revoked);
            }
            match stickers::references::uploaded(&auth.store(), &body.operation_id) {
                Ok(Some(item)) => uploaded(item),
                Ok(None) => reply(
                    StatusCode::NOT_FOUND,
                    Some(json!({"code":"reference_upload_missing"})),
                    "尚未找到这次上传的素材，请保留原上传记录核对",
                ),
                Err(problem) => crate::webui::api::notify_stickers::error_reply(problem),
            }
        })
        .await
}

pub(crate) async fn reference_read(
    permit: ResourceReadPermit,
    auth: Mutation,
    body: assets::Handle,
) -> Response {
    permit.reply(move || {
        if !auth.current() { return error(learning::Error::Revoked); }
        let store = auth.store();
        if !bot_profile::published_schema(&store).is_ok_and(|schema| schema >= bot_profile::ROUTE_GROUP_SCHEMA) {
            return error(learning::Error::Invalid("reference_reader_unavailable"));
        }
        match assets::read_local(&store, &body) {
            Ok((bytes, content_type)) if auth.current() => reply(StatusCode::OK, Some(json!({
                "entry_id":body.entry_id,"revision":body.revision,"sha256":body.sha256,
                "content_type":content_type,"base64":base64::engine::general_purpose::STANDARD.encode(bytes),
            })), ""),
            Ok(_) => error(learning::Error::Revoked),
            Err(problem) => error(problem),
        }
    }).await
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
