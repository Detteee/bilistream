//! Explicit administrator grants and exact character image associations.
use super::notify::{forbidden_origin, reply};
use super::notify_domain::error;
use super::notify_resources::{ResourcePermit, ResourceReadPermit};
use super::notify_shared::Mutation;
use crate::notify::llm::{knowledge, memory};
use crate::notify::{assistant_error::Error, scope::Audience};
use crate::webui::listen::{AuthGeneration, AuthState};
use axum::{
    http::{HeaderMap, StatusCode},
    response::Response,
    Extension, Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AdministratorBody {
    expected_revision: u64,
    expected_binding: Option<String>,
    platform: String,
    local_id: Option<u32>,
    room_id: Option<u64>,
    actor: Option<String>,
    candidate_id: Option<String>,
    label: String,
    remove: bool,
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemoveAdministratorBody {
    expected_revision: u64,
    id: String,
}

enum AdministratorIdentity {
    Actor(String),
    Candidate(String),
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
    remove_administrator_authorized(
        permit,
        Mutation::browser(auth, generation.map(|Extension(value)| value), headers),
        body,
    )
    .await
}

pub(crate) async fn remove_administrator_authorized(
    permit: ResourcePermit,
    auth: Mutation,
    body: RemoveAdministratorBody,
) -> Response {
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
    administrators_authorized(
        permit,
        Mutation::browser(auth, generation.map(|Extension(value)| value), headers),
        body,
    )
    .await
}

pub(crate) async fn administrators_authorized(
    permit: ResourcePermit,
    auth: Mutation,
    body: AdministratorBody,
) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let scope = match (body.platform.as_str(), body.local_id, body.room_id) {
        ("qq", Some(local_id), None) if local_id > 0 => memory::Scope::Group(local_id),
        ("bilibili", None, Some(room_id)) if room_id > 0 => memory::Scope::Bilibili(room_id),
        _ => return reply(StatusCode::BAD_REQUEST, None, "请选择明确的群或直播间"),
    };
    let store = Arc::clone(auth.runtime().membership.store());
    let identity = match (
        body.actor.as_deref(),
        body.candidate_id.as_deref(),
        body.remove,
    ) {
        (Some(actor), None, _) if !actor.is_empty() => {
            AdministratorIdentity::Actor(actor.to_owned())
        }
        (None, Some(candidate), false) if !candidate.is_empty() => {
            AdministratorIdentity::Candidate(candidate.to_owned())
        }
        _ => {
            return reply(
                StatusCode::BAD_REQUEST,
                None,
                "请选择最近发言成员，或仅填写一个平台账号标识",
            )
        }
    };
    permit
        .reply(move || {
            let expected = crate::notify::llm::behavior::AdministratorPrecondition {
                revision: body.expected_revision,
                binding: body.expected_binding.as_deref(),
            };
            let result = match identity {
                AdministratorIdentity::Actor(actor) => {
                    crate::notify::llm::behavior::set_administrator_guarded(
                        &store,
                        scope,
                        &actor,
                        &body.label,
                        expected,
                        body.remove,
                        auth.guard(),
                    )
                }
                AdministratorIdentity::Candidate(candidate) => {
                    crate::notify::llm::behavior::set_administrator_candidate_guarded(
                        &store,
                        scope,
                        &candidate,
                        &body.label,
                        expected,
                        auth.guard(),
                    )
                }
            };
            match result {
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
            match knowledge::open(&store).map_err(Error::from).and_then(|conn| crate::notify::assistant_operations::epoch_in(&conn)) {
                Ok(epoch) => {
                    view["operation_epoch"] = json!(epoch)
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
    Asset {
        file: String,
        depicted: Vec<crate::notify::llm::characters::Depiction>,
        variant: String,
        source: String,
        reference: bool,
        expected_revision: u64,
        operation_id: String,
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
    save_character_authorized(
        permit,
        Mutation::browser(auth, generation.map(|Extension(value)| value), headers),
        body,
    )
    .await
}

pub(crate) async fn save_character_authorized(
    permit: ResourcePermit,
    auth: Mutation,
    body: CharacterBody,
) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let store = Arc::clone(auth.runtime().membership.store());
    permit
        .reply(move || {
            use crate::notify::llm::characters::Association;
            let (association, expected, operation, operation_epoch, enabled) = match body {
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
            if operation_epoch == 0 {
                return error(Error::Invalid("operation_epoch_required"));
            }
            match crate::notify::llm::characters::save_managed_guarded(
                &store,
                association,
                Audience::Global,
                expected,
                &crate::notify::assistant_operations::OperationKey {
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
    async fn administrator_routes_grant_a_recent_group_member_without_returning_the_member_id() {
        let temporary = administrator_fixture();
        let (mut config, config_revision) =
            crate::notify::store::load_config(&temporary.1).unwrap();
        config.enabled = true;
        crate::notify::store::save_config(&temporary.1, &config, config_revision).unwrap();
        let roster = crate::notify::groups::load(&temporary.1).unwrap();
        let group = roster
            .groups
            .iter()
            .find(|group| group.local_id == 1)
            .unwrap();
        let origin = crate::notify::scope::Origin::QqGroup {
            local_id: 1,
            binding: crate::notify::llm::memory_binding::group_binding(&config, group).unwrap(),
        };
        let member_openid = "MemberOpenidFromRecentMessage";
        assert!(crate::notify::llm::administrator_candidates::observe(
            &temporary.1,
            origin.clone(),
            member_openid,
            None,
            crate::storage::now(),
            Arc::new(|| true),
        )
        .unwrap());

        let app = administrator_router(Arc::clone(&temporary.1), AuthGeneration(None));
        let listing = payload(
            app.clone()
                .oneshot(request("GET", "/administrators", Value::Null))
                .await
                .unwrap(),
        )
        .await;
        let candidate = listing["data"]["candidates"][0]["id"].clone();
        let binding = listing["data"]["scopes"][0]["binding"].clone();
        for hidden in [member_openid, "private-group-id", "principal"] {
            assert!(!listing.to_string().contains(hidden));
        }

        let response = app
            .clone()
            .oneshot(request(
                "PUT",
                "/administrators",
                json!({"expected_revision":listing["data"]["revision"],
                    "expected_binding":binding,"platform":"qq","local_id":1,
                    "room_id":null,"candidate_id":candidate,"actor":null,
                    "label":"近期发言成员","remove":false}),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let saved = payload(response).await;
        assert!(!saved.to_string().contains(member_openid));
        let (config, _) = crate::notify::store::load_config(&temporary.1).unwrap();
        assert_eq!(config.llm.administrators.len(), 1);
        assert_eq!(
            config.llm.administrators[0].principal,
            crate::notify::assistant_operations::hash_json(&(
                "bilistream-assistant-administrator-v1",
                &origin,
                member_openid,
            ))
        );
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
}
