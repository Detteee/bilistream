use axum::{http::StatusCode, response::Response};
use serde_json::json;

use super::{
    notify::reply,
    notify_resources::{ResourcePermit, ResourceReadPermit},
    notify_shared::Mutation,
};
use crate::notify::llm::{knowledge, memory::Scope, memory_binding};
use crate::notify::{
    assistant_error::Error,
    assistant_operations as operations, assistant_rules as rules,
    scope::{self, Audience},
};

fn error(problem: Error) -> Response {
    super::notify_domain::error(problem)
}

fn scopes(store: &crate::storage::Store) -> Result<Vec<serde_json::Value>, Error> {
    let mut result = vec![json!({"label":"全部会话","audience":Audience::Global})];
    let roster = crate::notify::groups::load(store).map_err(knowledge::Error::Sync)?;
    for group in roster
        .groups
        .iter()
        .filter(|group| group.present && group.enabled && group.assistant)
    {
        let Ok(origin) = memory_binding::origin_for_scope(store, Scope::Group(group.local_id))
        else {
            continue;
        };
        let label = group
            .name
            .as_ref()
            .filter(|value| !value.is_empty())
            .map_or_else(
                || format!("QQ群 {}", group.local_id),
                |name| format!("QQ群 {} · {name}", group.local_id),
            );
        result.push(json!({"label":label,"audience":Audience::Conversation{origin}}));
    }
    let room = store
        .read("config.json")
        .map_err(knowledge::Error::Sync)?
        .and_then(|doc| {
            doc.value
                .pointer("/bililive/room")
                .and_then(serde_json::Value::as_u64)
        });
    if let Some(room) = room.filter(|room| *room > 0) {
        let origin = memory_binding::origin_for_scope(store, Scope::Bilibili(room))
            .map_err(knowledge::Error::Sync)?;
        result.push(
            json!({"label":format!("B站直播间 {room}"),"audience":Audience::Conversation{origin}}),
        );
    }
    if let Ok(origin) = memory_binding::origin_for_scope(store, Scope::Direct) {
        result.push(json!({"label":"私聊","audience":Audience::Conversation{origin}}));
    }
    Ok(result)
}

pub(crate) async fn list(permit: ResourceReadPermit, auth: Mutation) -> Response {
    permit.reply(move||{
        if !auth.current(){return error(Error::Revoked);}
        let store=auth.store();
        let result=(||{
            let items=rules::list(&store)?.into_iter().map(|rule|{
                let available=scope::audience_current(&store,&rule.audience);
                let mut value=serde_json::to_value(rule).map_err(|_|Error::Invalid("rule_response"))?;
                value["available"]=json!(available);
                Ok(value)
            }).collect::<Result<Vec<_>,Error>>()?;
            Ok::<_,Error>(json!({"items":items,"operation_epoch":operations::epoch_in(&knowledge::open(&store)?)?,"scopes":scopes(&store)?}))
        })();
        match result {Ok(data) if auth.current()=>reply(StatusCode::OK,Some(data),""),Ok(_)=>error(Error::Revoked),Err(problem)=>error(problem)}
    }).await
}

pub(crate) async fn save(
    permit: ResourcePermit,
    auth: Mutation,
    request: rules::SaveRequest,
) -> Response {
    permit
        .reply(
            move || match rules::save(&auth.store(), &request, &|| auth.current()) {
                Ok(receipt) => reply(
                    StatusCode::OK,
                    Some(json!({"receipt":receipt})),
                    "规则已保存",
                ),
                Err(problem) => error(problem),
            },
        )
        .await
}

pub(crate) async fn delete(
    permit: ResourcePermit,
    auth: Mutation,
    request: rules::DeleteRequest,
) -> Response {
    permit
        .reply(
            move || match rules::delete(&auth.store(), &request, &|| auth.current()) {
                Ok(receipt) => reply(
                    StatusCode::OK,
                    Some(json!({"receipt":receipt})),
                    "规则已删除",
                ),
                Err(problem) => error(problem),
            },
        )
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
            match operations::operation_receipt(&auth.store(), &key) {
                Ok(receipt)
                    if auth.current()
                        && matches!(
                            receipt.operation_kind.as_str(),
                            "rule_save" | "rule_delete" | "rule_correction"
                        ) =>
                {
                    reply(StatusCode::OK, Some(json!({"receipt":receipt})), "")
                }
                Ok(_) => error(Error::Revoked),
                Err(problem) => error(problem),
            }
        })
        .await
}
