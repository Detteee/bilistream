use super::notify::{forbidden_origin, reply};
use super::notify_resources::{ResourcePermit, ResourceReadPermit};
use super::notify_shared::Mutation;
use crate::notify::llm::{
    learning::{self, Audience, Author, Domain, Error, Kind},
    memory, memory_binding,
};
use crate::webui::listen::{AuthGeneration, AuthState};
use axum::{
    extract::Path,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[path = "notify_learning_view.rs"]
pub(super) mod view;
#[path = "notify_character_profiles.rs"]
pub(super) mod profiles;
#[path = "notify_learning_debug.rs"]
pub(super) mod debug;

fn error(error: Error) -> Response {
    if let Error::Knowledge(error) = error {
        return super::notify_knowledge::error_reply(error);
    }
    let status = match error {
        Error::Conflict(_) | Error::Revoked => StatusCode::CONFLICT,
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::Capacity(_) => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_REQUEST,
    };
    let mut data = json!({"code":error.code()});
    if let Error::Conflict(revision) = error {
        data["current_revision"] = json!(revision);
    }
    reply(status, Some(data), error.to_string())
}

fn summary(change: &learning::Change) -> Value {
    json!({
        "id":change.id,"target_id":change.target_id,"batch_id":change.batch_id,
        "at":change.at,"author":change.author,"kind":change.after.value.kind,
        "topic":change.after.value.topic,"predicate":change.after.value.predicate,
        "context":change.after.value.context,"audience":change.after.value.audience,
        "status":change.after.value.status,"revision":change.after.revision,
        "text":change.after.value.text,
        "reviewed_at":change.reviewed_at,"reverts":change.reverts,"revert_fields":change.revert_fields,
    })
}

fn list_view(store: &Arc<crate::storage::Store>) -> Result<Value, Error> {
    let changes = learning::changes(store, 100)?;
    let batches = learning::batches(store, 20)?;
    let profile = crate::notify::bot_profile::load(store)
        .map_err(|error| Error::Knowledge(crate::notify::llm::knowledge::Error::Sync(error)))?;
    Ok(json!({
        "changes":changes.iter().map(summary).collect::<Vec<_>>(),
        "batches":batches.iter().map(|batch| json!({
            "id":batch.draft.id,"usage_batch_id":batch.draft.usage_batch_id,"at":batch.draft.captured_at,
            "usage":batch.usage,"usage_complete":batch.usage_complete,"results":batch.results,"finished_at":batch.finished_at,
        })).collect::<Vec<_>>(),
        "publication":if profile.as_ref().is_some_and(|profile| profile.text_pending) {"pending"} else {"current"},
        "corrections":crate::notify::llm::behavior::correction_status(store),
        "diagnostics_scope":"current_process",
        "diagnostics":crate::notify::llm::learner::diagnostics::status(store),
        "limit":100,
    }))
}

fn domain(entry: &learning::Entry) -> Result<&Domain, Error> {
    match &entry.value.audience {
        Audience::Community { domain } | Audience::Member { domain, .. } => Ok(domain),
        _ => Err(Error::Invalid("memory_domain")),
    }
}

fn memory_error(error: std::io::Error) -> Error {
    Error::Knowledge(crate::notify::llm::knowledge::Error::Sync(error))
}

fn detail_view(store: &crate::storage::Store, id: &str) -> Result<learning::ChangeView, Error> {
    learning::revert_preview(store, id)
}

pub(crate) async fn list(
    permit: ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
) -> Response {
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || match list_view(&store) {
            Ok(data) => reply(StatusCode::OK, Some(data), ""),
            Err(problem) => error(problem),
        })
        .await
}

pub(crate) async fn detail(
    permit: ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
    Path(id): Path<String>,
) -> Response {
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || match detail_view(&store, &id) {
            Ok(preview) => match serde_json::to_value(&preview) {
                Ok(mut data) => {
                    data["evidence"] = json!(preview.evidence.iter().map(view::evidence).collect::<Vec<_>>());
                    match learning::change_contexts(&store, std::slice::from_ref(&preview.change)) {
                        Ok(contexts) => {
                            data["debug_batch_id"] = json!(contexts[0].usage_batch_id);
                            view::extend(&mut data, view::Presentation::new(&store).change(&preview.change, &contexts[0]));
                        }
                        Err(problem) => return error(problem),
                    }
                    reply(StatusCode::OK, Some(data), "")
                }
                Err(_) => reply(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    None,
                    "学习记录读取未完成",
                ),
            },
            Err(problem) => error(problem),
        })
        .await
}

pub(crate) async fn export(
    permit: ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
) -> Response {
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || match learning::export_public(&store) {
            Ok(text) => (
                [
                    (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
                    (
                        header::CONTENT_DISPOSITION,
                        "attachment; filename=learned-knowledge.txt",
                    ),
                ],
                text,
            )
                .into_response(),
            Err(problem) => error(problem),
        })
        .await
}

pub(crate) async fn review(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    review_authorized(permit, Mutation::browser(auth, generation.map(|Extension(value)| value), headers), id).await
}

pub(crate) async fn review_authorized(permit: ResourcePermit, auth: Mutation, id: String) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || {
            match learning::mark_reviewed_guarded(&store, &id, &|| {
                auth.current()
            }) {
                Ok(change) => reply(
                    StatusCode::OK,
                    Some(summary(&change)),
                    "已标为看过，内容状态保持不变",
                ),
                Err(problem) => error(problem),
            }
        })
        .await
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RevertBody {
    expected_revision: u64,
    operation_id: String,
    fields: Option<Vec<learning::RevertField>>,
}

pub(crate) async fn revert(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<RevertBody>,
) -> Response {
    revert_authorized(permit, Mutation::browser(auth, generation.map(|Extension(value)| value), headers), id, body).await
}

pub(crate) async fn revert_authorized(permit: ResourcePermit, auth: Mutation, id: String, body: RevertBody) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || {
            if !auth.current() {
                return forbidden_origin();
            }
            let result = detail_view(&store, &id).and_then(|preview| {
                if matches!(
                    preview.change.after.value.kind,
                    Kind::Episode | Kind::MemberNote
                ) {
                    if body.fields.is_some() {
                        return Err(Error::Invalid("specialized_target_editor_required"));
                    }
                    let domain = domain(&preview.change.after)?.clone();
                    let source_scope = match domain {
                        Domain::QqGroup { local_id, .. } => memory::Scope::Group(local_id),
                        Domain::BiliRoom { room_id } => memory::Scope::Bilibili(room_id),
                    };
                    let binding = memory_binding::snapshot(&store, source_scope, (0, 0, 0, 0))
                        .map_err(memory_error)?;
                    if binding.domain != domain {
                        return Err(Error::Revoked);
                    }
                    let holder = if matches!(domain, Domain::BiliRoom { .. }) {
                        Some(
                            crate::notify::bilibili::holder_publication_guard()
                                .ok_or(Error::Revoked)?,
                        )
                    } else {
                        None
                    };
                    let current_store = Arc::clone(&store);
                    let current = move || {
                        auth.current()
                            && holder.as_ref().is_none_or(|holder| holder())
                            && memory_binding::snapshot_for_publication(
                                &current_store,
                                source_scope,
                                (0, 0, 0, 0),
                            )
                            .is_ok_and(|current| current == binding)
                    };
                    return learning::revert_guarded(
                        &store,
                        &id,
                        body.expected_revision,
                        &body.operation_id,
                        &current,
                    );
                }
                if let Some(fields) = &body.fields {
                    return learning::revert_fields_guarded(
                        &store,
                        &id,
                        body.expected_revision,
                        &body.operation_id,
                        fields,
                        &|| auth.current(),
                    );
                }
                learning::revert_guarded(
                    &store,
                    &id,
                    body.expected_revision,
                    &body.operation_id,
                    &|| auth.current(),
                )
            });
            match result {
                Ok(entry) => reply(
                    StatusCode::OK,
                    Some(json!({"entry":entry})),
                    "已撤销此项，并保存新的修订",
                ),
                Err(problem) => error(problem),
            }
        })
        .await
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditBody {
    expected_revision: u64,
    operation_id: String,
    text: String,
    context: String,
    status: learning::Status,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdministratorBody {
    expected_revision: u64,
    expected_binding: Option<String>,
    platform: String,
    local_id: Option<u32>,
    room_id: Option<u64>,
    actor: String,
    label: String,
    remove: bool,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemoveAdministratorBody {
    expected_revision: u64,
    id: String,
}

pub(crate) async fn list_administrators(
    permit: ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
) -> Response {
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || {
            match crate::notify::llm::behavior::administrator_view(&store)
                .and_then(|view| serde_json::to_value(view).map_err(std::io::Error::other))
            {
                Ok(view) => reply(StatusCode::OK, Some(view), ""),
                Err(problem) => super::notify::store_error_reply(problem),
            }
        })
        .await
}

pub(crate) async fn remove_administrator(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<RemoveAdministratorBody>,
) -> Response {
    remove_administrator_authorized(permit, Mutation::browser(auth, generation.map(|Extension(value)| value), headers), body).await
}

pub(crate) async fn remove_administrator_authorized(permit: ResourcePermit, auth: Mutation, body: RemoveAdministratorBody) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || {
            match crate::notify::llm::behavior::remove_administrator_guarded(
                &store,
                &body.id,
                body.expected_revision,
                auth.guard(),
            ) {
                Ok(revision) => reply(
                    StatusCode::OK,
                    Some(json!({"revision":revision})),
                    "已撤销此项管理员授权",
                ),
                Err(problem) if problem.kind() == std::io::ErrorKind::PermissionDenied => {
                    forbidden_origin()
                }
                Err(problem) => super::notify::store_error_reply(problem),
            }
        })
        .await
}

pub(crate) async fn administrators(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<AdministratorBody>,
) -> Response {
    administrators_authorized(permit, Mutation::browser(auth, generation.map(|Extension(value)| value), headers), body).await
}

pub(crate) async fn administrators_authorized(permit: ResourcePermit, auth: Mutation, body: AdministratorBody) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let scope = match (body.platform.as_str(), body.local_id, body.room_id) {
        ("qq", Some(local_id), None) if local_id > 0 => memory::Scope::Group(local_id),
        ("bilibili", None, Some(room_id)) if room_id > 0 => memory::Scope::Bilibili(room_id),
        _ => return reply(StatusCode::BAD_REQUEST, None, "请选择明确的群或直播间"),
    };
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || {
            match crate::notify::llm::behavior::set_administrator_guarded(
                &store,
                scope,
                &body.actor,
                &body.label,
                crate::notify::llm::behavior::AdministratorPrecondition {
                    revision: body.expected_revision,
                    binding: body.expected_binding.as_deref(),
                },
                body.remove,
                auth.guard(),
            ) {
                Ok(revision) => reply(
                    StatusCode::OK,
                    Some(json!({"revision":revision})),
                    "管理员设置已保存",
                ),
                Err(problem) if problem.kind() == std::io::ErrorKind::PermissionDenied => {
                    forbidden_origin()
                }
                Err(problem) => super::notify::store_error_reply(problem),
            }
        })
        .await
}

pub(crate) async fn characters(
    permit: ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
) -> Response {
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || {
            let mut view = match crate::notify::llm::characters::view(&store) {
                Ok(view) => view,
                Err(problem) => return error(problem),
            };
            match learning::lifecycle_state(&store) {
                Ok(state) => {
                    view["operation_epoch"] = json!(state.map_or(0, |state| state.operation_epoch))
                }
                Err(problem) => return error(problem),
            }
            view["publication"] = json!(if crate::notify::bot_profile::load(&store)
                .ok()
                .flatten()
                .is_some_and(|profile| profile.text_pending)
            {
                "pending"
            } else {
                "current"
            });
            if let Ok(library) = crate::notify::stickers::library(&store) {
                view["assets"] = json!(library
                    .items
                    .iter()
                    .map(|item| json!({"id":item.id,"file":item.file,"name":item.name,
                        "sha256":item.sha256,"bytes":item.bytes,"reference_only":item.reference_only}))
                    .collect::<Vec<_>>());
                if let Some(associations) = view["associations"].as_array_mut() {
                    for row in associations {
                        if let Some(hash) = row["association"]["sha256"].as_str() {
                            row["file"] = library
                                .items
                                .iter()
                                .find(|item| item.sha256 == hash)
                                .map_or(Value::Null, |item| json!(item.file));
                        }
                    }
                }
            }
            reply(StatusCode::OK, Some(view), "")
        })
        .await
}

#[derive(Deserialize, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum CharacterBody {
    Persona {
        persona_id: String,
        character_id: String,
        expected_revision: u64,
        operation_id: String,
        #[serde(default)]
        operation_epoch: u64,
        enabled: bool,
    },
    Asset {
        file: String,
        depicted: Vec<crate::notify::llm::characters::Depiction>,
        variant: String,
        source: String,
        reference: bool,
        expected_revision: u64,
        operation_id: String,
        #[serde(default)]
        operation_epoch: u64,
        enabled: bool,
    },
}

pub(crate) async fn save_character(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<CharacterBody>,
) -> Response {
    save_character_authorized(permit, Mutation::browser(auth, generation.map(|Extension(value)| value), headers), body).await
}

pub(crate) async fn save_character_authorized(permit: ResourcePermit, auth: Mutation, body: CharacterBody) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || {
            use crate::notify::llm::characters::Association;
            let (association, expected, operation, operation_epoch, enabled) = match body {
                CharacterBody::Persona {
                    persona_id,
                    character_id,
                    expected_revision,
                    operation_id,
                    operation_epoch,
                    enabled,
                } => (
                    Association::Persona {
                        persona_id,
                        character_id,
                    },
                    expected_revision,
                    operation_id,
                    operation_epoch,
                    enabled,
                ),
                CharacterBody::Asset {
                    file,
                    depicted,
                    variant,
                    source,
                    reference,
                    expected_revision,
                    operation_id,
                    operation_epoch,
                    enabled,
                } => {
                    let hash = crate::notify::stickers::library(&store)
                        .ok()
                        .and_then(|library| {
                            library.items.into_iter().find(|item| item.file == file)
                        })
                        .map(|item| item.sha256);
                    let Some(sha256) = hash else {
                        return error(Error::NotFound);
                    };
                    (
                        Association::Asset {
                            sha256,
                            depicted,
                            variant,
                            source,
                            reference,
                        },
                        expected_revision,
                        operation_id,
                        operation_epoch,
                        enabled,
                    )
                }
            };
            if operation_epoch != 0 {
                return match crate::notify::llm::characters::save_managed_guarded(
                    &store,
                    association,
                    Audience::Global,
                    expected,
                    &learning::OperationKey {
                        epoch: operation_epoch,
                        id: operation,
                    },
                    enabled,
                    &|| auth.current(),
                ) {
                    Ok(receipt) => reply(
                        StatusCode::OK,
                        Some(json!({"receipt":receipt})),
                        "角色关联已保存",
                    ),
                    Err(problem) => error(problem),
                };
            }
            match crate::notify::llm::characters::save_guarded(
                &store,
                association,
                Audience::Global,
                expected,
                &operation,
                enabled,
                &|| auth.current(),
            ) {
                Ok(entry) => reply(
                    StatusCode::OK,
                    Some(json!({"entry":entry})),
                    "角色关联已保存，可在最近变更中审阅和撤销",
                ),
                Err(problem) => error(problem),
            }
        })
        .await
}

pub(crate) async fn edit(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<EditBody>,
) -> Response {
    edit_authorized(permit, Mutation::browser(auth, generation.map(|Extension(value)| value), headers), id, body).await
}

pub(crate) async fn edit_authorized(permit: ResourcePermit, auth: Mutation, id: String, body: EditBody) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || {
            let result = learning::entry(&store, &id).and_then(|current| {
                if matches!(
                    current.value.kind,
                    Kind::Episode | Kind::MemberNote | Kind::AdminRule | Kind::CharacterAssociation | Kind::CharacterProfile
                ) {
                    return Err(Error::Invalid("specialized_target_editor_required"));
                }
                if body.status == learning::Status::PublicSource
                    && (current.value.status != learning::Status::PublicSource
                        || current.value.text != body.text
                        || current.value.context != body.context)
                {
                    return Err(Error::Invalid("public_source_requires_verified_evidence"));
                }
                if current.value.kind == Kind::Style
                    && current.value.predicate == "expression_sample"
                    && (current.value.text != body.text
                        || current.value.context != body.context
                        || !matches!(
                            body.status,
                            learning::Status::Candidate
                                | learning::Status::UserConfirmed
                                | learning::Status::Disabled
                                | learning::Status::Retracted
                        ))
                {
                    return Err(Error::Invalid("expression_sample_approval"));
                }
                let evidence = learning::entry_detail(&store, &current.id)?.evidence;
                let mut value = current.value;
                value.text = body.text;
                value.context = body.context;
                value.status = body.status;
                learning::update_guarded(
                    &store,
                    &id,
                    body.expected_revision,
                    value,
                    evidence,
                    (Author::Operator, &body.operation_id),
                    &|| auth.current(),
                )
            });
            match result {
                Ok(entry) => reply(
                    StatusCode::OK,
                    Some(json!({"entry":entry})),
                    "学习条目已保存",
                ),
                Err(problem) => error(problem),
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::{to_bytes, Body},
        http::Request,
        routing::get,
        Router,
    };
    use tower::ServiceExt;

    fn request(method: &str, path: &str, body: Value) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .header("host", "127.0.0.1")
            .header("origin", "http://127.0.0.1")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap()
    }

    async fn payload(response: Response) -> Value {
        serde_json::from_slice(&to_bytes(response.into_body(), 128 * 1024).await.unwrap()).unwrap()
    }

    fn administrator_fixture() -> crate::notify::test_support::TestStore {
        let temporary = crate::notify::test_support::TestStore::new("administrator-directory-api");
        let mut config = crate::notify::config::NotifyConfig::default();
        config.qq.app_id = "123456789".into();
        crate::notify::store::save_config(&temporary.1, &config, None).unwrap();
        crate::notify::groups::discovered(&temporary.1, "private-group-id", 1, "local").unwrap();
        temporary
    }

    fn administrator_router(
        store: Arc<crate::storage::Store>,
        generation: AuthGeneration,
    ) -> Router {
        let auth = AuthState::open(store, None).unwrap();
        Router::new()
            .route(
                "/administrators",
                get(list_administrators)
                    .put(administrators)
                    .delete(remove_administrator),
            )
            .layer(Extension(auth))
            .layer(Extension(Arc::new(tokio::sync::Semaphore::new(1))))
            .layer(Extension(super::super::notify_resources::ReadSlots(
                Arc::new(tokio::sync::Semaphore::new(1)),
            )))
            .layer(Extension(generation))
    }

    #[tokio::test]
    async fn administrator_routes_list_grant_and_revoke_exact_same_label_record() {
        let temporary = administrator_fixture();
        let app = administrator_router(Arc::clone(&temporary.1), AuthGeneration(None));
        let listing = payload(
            app.clone()
                .oneshot(request("GET", "/administrators", Value::Null))
                .await
                .unwrap(),
        )
        .await;
        let mut revision = listing["data"]["revision"].as_u64().unwrap();
        assert_eq!(listing["data"]["scopes"][0]["label"], "QQ群 1");
        assert_eq!(listing["data"]["implicit_broadcaster"], false);
        let binding = listing["data"]["scopes"][0]["binding"].clone();
        for actor in ["MemberOpenidFirst", "MemberOpenidSecond"] {
            let response = app
                .clone()
                .oneshot(request(
                    "PUT",
                    "/administrators",
                    json!({"expected_revision":revision,"expected_binding":binding,
                        "platform":"qq","local_id":1,"room_id":null,
                        "actor":actor,"label":"同名管理员","remove":false}),
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let saved = payload(response).await;
            revision = saved["data"]["revision"].as_u64().unwrap();
        }
        let listing = payload(
            app.clone()
                .oneshot(request("GET", "/administrators", Value::Null))
                .await
                .unwrap(),
        )
        .await;
        let grants = listing["data"]["grants"].as_array().unwrap();
        assert_eq!(grants.len(), 2);
        assert_eq!(grants[0]["label"], grants[1]["label"]);
        assert_ne!(grants[0]["id"], grants[1]["id"]);
        for hidden in [
            "MemberOpenidFirst",
            "MemberOpenidSecond",
            "private-group-id",
            "principal",
        ] {
            assert!(!listing.to_string().contains(hidden));
        }
        let response = app
            .clone()
            .oneshot(request(
                "DELETE",
                "/administrators",
                json!({"expected_revision":revision,"id":grants[0]["id"]}),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let saved = payload(response).await;
        assert!(saved["data"]["revision"].as_u64().unwrap() > revision);
        let listing = payload(
            app.oneshot(request("GET", "/administrators", Value::Null))
                .await
                .unwrap(),
        )
        .await;
        assert_eq!(listing["data"]["grants"].as_array().unwrap().len(), 1);
        assert_eq!(listing["data"]["grants"][0]["id"], grants[1]["id"]);
    }

    #[tokio::test]
    async fn administrator_routes_reject_stale_config_binding_and_browser_authority() {
        let temporary = administrator_fixture();
        let (_, revision) = crate::notify::store::load_config(&temporary.1).unwrap();
        crate::notify::llm::behavior::set_administrator(
            &temporary.1,
            memory::Scope::Group(1),
            "MemberOpenidFirst",
            "管理员",
            revision.unwrap(),
            false,
        )
        .unwrap();
        let app = administrator_router(Arc::clone(&temporary.1), AuthGeneration(None));
        let listing = payload(
            app.clone()
                .oneshot(request("GET", "/administrators", Value::Null))
                .await
                .unwrap(),
        )
        .await;
        let revision = listing["data"]["revision"].as_u64().unwrap();
        let id = listing["data"]["grants"][0]["id"].clone();
        let before = crate::notify::store::load_config(&temporary.1).unwrap();
        let stale = json!({"expected_revision":revision-1,"id":id});
        let response = app
            .clone()
            .oneshot(request("DELETE", "/administrators", stale))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let response = app
            .clone()
            .oneshot(request(
                "PUT",
                "/administrators",
                json!({"expected_revision":revision,"expected_binding":"0".repeat(64),
                    "platform":"qq","local_id":1,"room_id":null,
                    "actor":"MemberOpenidSecond","label":"管理员","remove":false}),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = json!({"expected_revision":revision,"id":id});
        let mut foreign = request("DELETE", "/administrators", body.clone());
        foreign
            .headers_mut()
            .insert("origin", "http://foreign.invalid".parse().unwrap());
        assert_eq!(
            app.oneshot(foreign).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        let revoked = administrator_router(Arc::clone(&temporary.1), AuthGeneration(Some(1)));
        assert_eq!(
            revoked
                .oneshot(request("DELETE", "/administrators", body))
                .await
                .unwrap()
                .status(),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            crate::notify::store::load_config(&temporary.1).unwrap(),
            before
        );
    }

    fn seed(store: &crate::storage::Store) -> learning::Entry {
        let value = learning::Value {
            kind: Kind::Knowledge,
            topic: "公开术语".into(),
            predicate: "含义".into(),
            text: "可公开使用的知识正文".into(),
            context: "公开讨论".into(),
            audience: Audience::Global,
            status: learning::Status::Observed,
            evidence_ids: vec!["source".into()],
            valid_from: None,
            expires_at: None,
        };
        let evidence = learning::Evidence {
            id: "source".into(),
            source: learning::Source::Message {
                origin: learning::Origin::QqGroup {
                    local_id: 1,
                    binding: "a".repeat(64),
                },
                generation: 1,
                message_id: "private-platform-message".into(),
                speaker_key: Some("private-speaker-key".into()),
            },
            audience: Audience::Community {
                domain: Domain::QqGroup {
                    local_id: 1,
                    binding: "a".repeat(64),
                },
            },
            public_topic: true,
            observed_at: crate::storage::now(),
            occurred_at: None,
            excerpt: "审阅可见的消息依据".into(),
        };
        learning::update(
            store,
            &value.identity(),
            0,
            value,
            vec![evidence],
            Author::Operator,
            "seed_operation",
        )
        .unwrap()
    }

    #[tokio::test]
    async fn expression_sample_approval_preserves_human_pair_scope_and_cas() {
        let temporary = crate::notify::test_support::TestStore::new("expression-sample-api");
        let origin = learning::Origin::QqGroup {
            local_id: 7,
            binding: "a".repeat(64),
        };
        let text = json!({"cue":"今天有点累","response":"先歇一会儿吧"}).to_string();
        let value = learning::Value {
            kind: Kind::Style,
            topic: "回应方式".into(),
            predicate: "expression_sample".into(),
            text: text.clone(),
            context: "当人说累时".into(),
            audience: Audience::Conversation {
                origin: origin.clone(),
            },
            status: learning::Status::Candidate,
            evidence_ids: vec!["cue".into(), "response".into()],
            valid_from: None,
            expires_at: None,
        };
        let evidence = [("cue", "今天有点累"), ("response", "先歇一会儿吧")]
            .into_iter()
            .map(|(id, excerpt)| learning::Evidence {
                id: id.into(),
                source: learning::Source::Message {
                    origin: origin.clone(),
                    generation: 1,
                    message_id: format!("message_{id}"),
                    speaker_key: Some(format!("speaker_{id}")),
                },
                audience: Audience::Community {
                    domain: Domain::QqGroup {
                        local_id: 7,
                        binding: "a".repeat(64),
                    },
                },
                public_topic: false,
                observed_at: crate::storage::now(),
                occurred_at: None,
                excerpt: excerpt.into(),
            })
            .collect();
        let entry = learning::update(
            &temporary.1,
            &value.identity(),
            0,
            value,
            evidence,
            Author::Operator,
            "sample_seed",
        )
        .unwrap();
        let auth = AuthState::open(Arc::clone(&temporary.1), None).unwrap();
        let app = Router::new()
            .route("/{id}", axum::routing::put(edit))
            .layer(Extension(auth))
            .layer(Extension(Arc::new(tokio::sync::Semaphore::new(1))))
            .layer(Extension(AuthGeneration(None)));
        let path = format!("/{}", entry.id);
        let body = json!({"expected_revision":entry.revision,"operation_id":"approve_sample","text":text,"context":entry.value.context,"status":"user_confirmed"});
        assert_eq!(
            app.clone()
                .oneshot(request("PUT", &path, body.clone()))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        let approved = learning::entry(&temporary.1, &entry.id).unwrap();
        assert_eq!(approved.value.text, entry.value.text);
        assert_eq!(approved.value.audience, entry.value.audience);
        assert_eq!(approved.value.status, learning::Status::UserConfirmed);
        let mut stale = body;
        stale["operation_id"] = json!("stale_sample");
        stale["status"] = json!("disabled");
        assert_eq!(
            app.clone()
                .oneshot(request("PUT", &path, stale))
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        for (operation, changed, status) in [
            ("malformed", "not json", "user_confirmed"),
            (
                "rewritten",
                "{\"cue\":\"changed\",\"response\":\"reply\"}",
                "user_confirmed",
            ),
            ("unsupported", entry.value.text.as_str(), "observed"),
        ] {
            let body = json!({"expected_revision":approved.revision,"operation_id":operation,"text":changed,"context":approved.value.context,"status":status});
            assert_eq!(
                app.clone()
                    .oneshot(request("PUT", &path, body))
                    .await
                    .unwrap()
                    .status(),
                StatusCode::BAD_REQUEST
            );
        }
        let reject = json!({"expected_revision":approved.revision,"operation_id":"reject_sample","text":approved.value.text,"context":approved.value.context,"status":"disabled"});
        assert_eq!(
            app.oneshot(request("PUT", &path, reject))
                .await
                .unwrap()
                .status(),
            StatusCode::OK
        );
        assert_eq!(
            learning::entry(&temporary.1, &entry.id)
                .unwrap()
                .value
                .status,
            learning::Status::Disabled
        );
    }

    #[tokio::test]
    async fn batch_list_projects_exact_shared_usage_identity_and_unknown_legacy_identity() {
        let temporary = crate::notify::test_support::TestStore::new("learning-usage-link-api");
        let captured_at = crate::storage::now();
        let canonical = "lb_canonical_usage".to_string();
        let review = learning::public_review_batch_id(&canonical);
        for (id, usage_batch_id) in [
            (canonical.clone(), Some(canonical.clone())),
            (review.clone(), Some(canonical.clone())),
            ("lb_legacy_usage_unknown".into(), None),
        ] {
            learning::freeze(
                &temporary.1,
                learning::BatchDraft {
                    id,
                    usage_batch_id,
                    captured_at,
                    guard: learning::Guard {
                        domain: Domain::BiliRoom { room_id: 1 },
                        source: learning::Origin::BiliRoom {
                            room_id: 1,
                            binding: "test_room".into(),
                        },
                        deletion_generation: 0,
                        memory_generation: 0,
                        link_generation: 0,
                        permission_generation: "test_permission".into(),
                        retirement_epoch: 0,
                    },
                    cursor: 20,
                    evidence: vec![learning::Evidence {
                        id: "runtime_source".into(),
                        source: learning::Source::Runtime {
                            reference: "node-event".into(),
                            subject: "local".into(),
                        },
                        audience: Audience::Global,
                        public_topic: true,
                        observed_at: captured_at,
                        occurred_at: None,
                        excerpt: "Local node is ready".into(),
                    }],
                    candidates: Vec::new(),
                    usage: learning::Usage::default(),
                },
            )
            .unwrap();
        }
        let auth = AuthState::open(Arc::clone(&temporary.1), None).unwrap();
        let app = Router::new().route("/", get(list)).layer(Extension(auth));
        let response = app
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let listing = payload(response).await;
        assert_eq!(listing["data"]["diagnostics_scope"], "current_process");
        assert_eq!(listing["data"]["diagnostics"], json!([]));
        let batches = listing["data"]["batches"].as_array().unwrap();
        assert_eq!(batches.len(), 3);
        for id in [&canonical, &review] {
            let batch = batches
                .iter()
                .find(|batch| batch["id"] == id.as_str())
                .unwrap();
            assert_eq!(batch["usage_batch_id"], canonical);
            assert_eq!(batch["at"], captured_at);
        }
        let legacy = batches
            .iter()
            .find(|batch| batch["id"] == "lb_legacy_usage_unknown")
            .unwrap();
        assert!(legacy["usage_batch_id"].is_null());
    }

    #[tokio::test]
    async fn real_review_reads_hide_source_identifiers_and_export_only_public_text() {
        let temporary = crate::notify::test_support::TestStore::new("learning-review-api");
        let entry = seed(&temporary.1);
        let auth = AuthState::open(Arc::clone(&temporary.1), None).unwrap();
        let app = Router::new()
            .route("/", get(list))
            .route("/change/{id}", get(detail))
            .route("/export", get(export))
            .layer(Extension(auth));
        let response = app
            .clone()
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let listing: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 128 * 1024).await.unwrap())
                .unwrap();
        assert_eq!(listing["data"]["changes"].as_array().unwrap().len(), 1);
        assert!(listing["data"]["changes"][0].get("before").is_none());
        assert_eq!(listing["data"]["changes"][0]["text"], entry.value.text);
        assert!(listing["data"]["changes"][0].get("current_target").is_none());
        assert_eq!(listing["data"]["publication"], "current");
        let response = app
            .clone()
            .oneshot(
                Request::get(format!("/change/{}", entry.change_id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 128 * 1024).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(text.contains("审阅可见的消息依据"));
        assert!(!text.contains("private-platform-message"));
        assert!(!text.contains("private-speaker-key"));
        let detail: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(detail["data"]["can_revert"], true);
        assert_eq!(detail["data"]["evidence"][0]["source_kind"], "message");
        assert_eq!(detail["data"]["evidence"][0]["source_scope"]["kind"], "qq_group");
        assert_eq!(detail["data"]["group_kind"], "target");
        assert_eq!(detail["data"]["current_target"]["status"], "observed");
        assert_eq!(detail["data"]["source_labels"], json!(["QQ群消息"]));
        let response = app
            .oneshot(Request::get("/export").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 128 * 1024).await.unwrap();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(text.contains("可公开使用的知识正文"));
        assert!(!text.contains("审阅可见的消息依据"));
        assert!(!text.contains(&entry.change_id));
    }

    #[tokio::test]
    async fn review_conflicts_and_publication_pending_have_distinct_results() {
        let conflict = error(Error::Conflict(9));
        assert_eq!(conflict.status(), StatusCode::CONFLICT);
        let pending = error(Error::Knowledge(
            crate::notify::llm::knowledge::Error::PublicationPending,
        ));
        assert_eq!(pending.status(), StatusCode::SERVICE_UNAVAILABLE);
        let payload: Value =
            serde_json::from_slice(&to_bytes(pending.into_body(), 8192).await.unwrap()).unwrap();
        assert_eq!(payload["data"]["outcome"], "committed");
    }

    #[tokio::test]
    async fn actual_entry_edits_keep_evidence_and_reject_stale_or_forged_source_status() {
        let temporary = crate::notify::test_support::TestStore::new("learning-edit-api");
        let entry = seed(&temporary.1);
        let auth = AuthState::open(Arc::clone(&temporary.1), None).unwrap();
        let app = Router::new()
            .route("/entries/{id}", axum::routing::put(edit))
            .layer(Extension(auth))
            .layer(Extension(Arc::new(tokio::sync::Semaphore::new(1))))
            .layer(Extension(AuthGeneration(None)));
        let path = format!("/entries/{}", entry.id);
        let mut body = json!({"expected_revision":entry.revision,"operation_id":"edit-api",
            "text":"管理员补充后的正文","context":"限定新语境","status":"candidate"});
        let response = app
            .clone()
            .oneshot(request("PUT", &path, body.clone()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let saved = payload(response).await;
        assert_eq!(
            saved["data"]["entry"]["value"]["text"],
            "管理员补充后的正文"
        );
        let current = learning::entry(&temporary.1, &entry.id).unwrap();
        assert_eq!(current.value.evidence_ids, entry.value.evidence_ids);
        assert_eq!(current.revision, entry.revision + 1);

        body["operation_id"] = json!("stale-api");
        let response = app
            .clone()
            .oneshot(request("PUT", &path, body.clone()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        body["expected_revision"] = json!(current.revision);
        body["operation_id"] = json!("forged-source");
        body["status"] = json!("public_source");
        let response = app.oneshot(request("PUT", &path, body)).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(learning::entry(&temporary.1, &entry.id).unwrap(), current);
    }

    #[tokio::test]
    async fn partial_revert_api_preserves_later_text_and_uses_selected_fields_cas() {
        let temporary = crate::notify::test_support::TestStore::new("learning-partial-api");
        let original = seed(&temporary.1);
        let auth = AuthState::open(Arc::clone(&temporary.1), None).unwrap();
        let app = Router::new()
            .route("/entries/{id}", axum::routing::put(edit))
            .route("/changes/{id}", get(detail))
            .route("/changes/{id}/revert", axum::routing::post(revert))
            .layer(Extension(auth))
            .layer(Extension(Arc::new(tokio::sync::Semaphore::new(1))))
            .layer(Extension(AuthGeneration(None)));
        let path = format!("/entries/{}", original.id);
        let first = json!({"expected_revision":original.revision,"operation_id":"both-fields",
            "text":"两项更新后的正文","context":"两项更新后的语境","status":"observed"});
        let response = app
            .clone()
            .oneshot(request("PUT", &path, first))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let changed = learning::entry(&temporary.1, &original.id).unwrap();
        let later = json!({"expected_revision":changed.revision,"operation_id":"later-text",
            "text":"后续人工编辑不能丢","context":changed.value.context,"status":"observed"});
        let response = app
            .clone()
            .oneshot(request("PUT", &path, later))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let current = learning::entry(&temporary.1, &original.id).unwrap();
        let preview = app
            .clone()
            .oneshot(request(
                "GET",
                &format!("/changes/{}", changed.change_id),
                Value::Null,
            ))
            .await
            .unwrap();
        let preview = payload(preview).await;
        assert_eq!(preview["data"]["can_revert"], false);
        assert!(preview["data"]["reversible_fields"]
            .as_array()
            .unwrap()
            .contains(&json!("context")));
        assert!(preview["data"]["conflicting_fields"]
            .as_array()
            .unwrap()
            .contains(&json!("text")));
        let path = format!("/changes/{}/revert", changed.change_id);
        let body = json!({"expected_revision":current.revision,"operation_id":"partial-context","fields":["context"]});
        let response = app
            .clone()
            .oneshot(request("POST", &path, body.clone()))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let reverted = learning::entry(&temporary.1, &original.id).unwrap();
        assert_eq!(reverted.value.text, current.value.text);
        assert_eq!(reverted.value.context, original.value.context);
        assert_eq!(reverted.revision, current.revision + 1);
        let response = app
            .clone()
            .oneshot(request("POST", &path, body))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            learning::entry(&temporary.1, &original.id).unwrap(),
            reverted
        );
        let response = app.oneshot(request("POST", &path, json!({"expected_revision":current.revision,"operation_id":"forged-audience","fields":["audience"]}))).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[tokio::test]
    async fn learning_mutations_reject_foreign_origin_and_retired_auth_generation() {
        let temporary = crate::notify::test_support::TestStore::new("learning-auth-api");
        let entry = seed(&temporary.1);
        let auth = AuthState::open(Arc::clone(&temporary.1), None).unwrap();
        let app = Router::new()
            .route("/changes/{id}/review", axum::routing::post(review))
            .layer(Extension(auth))
            .layer(Extension(Arc::new(tokio::sync::Semaphore::new(1))))
            .layer(Extension(AuthGeneration(Some(999))));
        let path = format!("/changes/{}/review", entry.change_id);
        let response = app
            .clone()
            .oneshot(request("POST", &path, Value::Null))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let mut foreign = request("POST", &path, Value::Null);
        foreign
            .headers_mut()
            .insert("origin", "http://foreign.invalid".parse().unwrap());
        let response = app.oneshot(foreign).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert!(learning::revert_preview(&temporary.1, &entry.change_id)
            .unwrap()
            .change
            .reviewed_at
            .is_none());
    }

    #[test]
    fn batch_listing_uses_final_usage_without_changing_the_frozen_draft() {
        let temporary = crate::notify::test_support::TestStore::new("learning-final-usage-api");
        let draft = learning::BatchDraft {
            id: "lb_final_usage_api".into(),
            usage_batch_id: None,
            captured_at: crate::storage::now(),
            guard: learning::Guard {
                domain: Domain::BiliRoom { room_id: 77 },
                deletion_generation: 0,
                memory_generation: 0,
                source: learning::Origin::BiliRoom {
                    room_id: 77,
                    binding: "fixture_binding".into(),
                },
                link_generation: 0,
                permission_generation: "fixture_permissions".into(),
                retirement_epoch: 0,
            },
            cursor: 20,
            evidence: vec![learning::Evidence {
                id: "runtime_test".into(),
                source: learning::Source::Runtime {
                    reference: "fixture_event".into(),
                    subject: "test_node".into(),
                },
                audience: Audience::Global,
                public_topic: true,
                observed_at: crate::storage::now(),
                occurred_at: None,
                excerpt: "测试运行事实".into(),
            }],
            candidates: Vec::new(),
            usage: learning::Usage {
                model_attempts: 1,
                received: 20,
                retained: 20,
                ..Default::default()
            },
        };
        let frozen = learning::freeze(&temporary.1, draft).unwrap();
        let final_usage = learning::Usage {
            model_attempts: 3,
            search_requests: 2,
            received: 20,
            retained: 20,
            processed: 20,
            ..Default::default()
        };
        learning::finish_usage(&temporary.1, &frozen.draft.id, final_usage, &|| true).unwrap();
        let view = list_view(&temporary.1).unwrap();
        assert_eq!(view["batches"][0]["usage"]["model_attempts"], 3);
        assert_eq!(view["batches"][0]["usage"]["search_requests"], 2);
        assert_eq!(view["batches"][0]["usage_complete"], true);
        assert_eq!(
            learning::batch(&temporary.1, &frozen.draft.id)
                .unwrap()
                .draft
                .usage
                .model_attempts,
            1
        );
    }
}
