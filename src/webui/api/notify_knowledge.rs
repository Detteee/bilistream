//! Explicit knowledge-file editing; ordinary settings responses stay body-free.
use std::sync::Arc;

use axum::{
    extract::Path,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde::Deserialize;
use serde_json::json;

use super::notify::{forbidden_origin, reply};
use super::notify_resources::{ResourcePermit, ResourceReadPermit};
use super::notify_shared::Mutation;
use crate::notify::llm::knowledge::{self, DocDraft, DocKind, Error, Scope};
use crate::webui::listen::{AuthGeneration, AuthState};

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DocumentBody {
    title: String,
    filename: String,
    body: String,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    kind: DocKind,
    expected_revision: Option<u64>,
}

pub(crate) fn error_reply(error: Error) -> Response {
    if let Error::Sync(error) = error {
        return super::notify::store_error_reply(error);
    }
    let status = match error {
        Error::Db(_) => StatusCode::INTERNAL_SERVER_ERROR,
        Error::Conflict(_) | Error::Revoked => StatusCode::CONFLICT,
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::PublicationPending => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::BAD_REQUEST,
    };
    let mut data = json!({"code":error.code()});
    if matches!(error, Error::PublicationPending) {
        data["code"] = json!("text_publication_pending");
        data["outcome"] = json!("committed");
    }
    if let Error::Conflict(revision) = &error {
        data["current_revision"] = json!(revision);
    }
    if let Error::Glossary(issues) = &error {
        data["errors"] = json!(issues.iter().take(100).collect::<Vec<_>>());
    }
    let message = if matches!(error, Error::Db(_)) {
        "知识文档读写失败，请稍后重试".to_string()
    } else {
        error.to_string()
    };
    reply(status, Some(data), message)
}

pub(crate) fn scope(raw: &str) -> Result<Scope, Error> {
    let raw = raw.trim();
    if raw.is_empty() || raw == "all" {
        return Ok(Scope::all());
    }
    let mut ids = raw
        .split(',')
        .map(|part| part.trim().parse::<u32>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| Error::BadScope)?;
    if ids.is_empty() || ids.contains(&0) {
        return Err(Error::BadScope);
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(Scope::local_ids(ids))
}

impl DocumentBody {
    fn draft(self) -> Result<DocDraft, Error> {
        Ok(DocDraft {
            title: self.title,
            filename: self.filename,
            body: self.body,
            scope: scope(&self.scope)?,
            kind: self.kind,
        })
    }
}

pub(crate) async fn create_document(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<DocumentBody>,
) -> Response {
    create_authorized(
        permit,
        Mutation::browser(auth, generation.map(|Extension(value)| value), headers),
        body,
    )
    .await
}

pub(crate) async fn create_authorized(
    permit: ResourcePermit,
    auth: Mutation,
    body: DocumentBody,
) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let draft = match body.draft() {
        Ok(draft) => draft,
        Err(error) => return error_reply(error),
    };
    let store = auth.store();
    match permit
        .run(move || knowledge::create_document_guarded(&store, draft, &|| auth.current()))
        .await
    {
        Ok(Ok(meta)) => reply(
            StatusCode::OK,
            Some(json!({"document":knowledge::meta_json(&meta)})),
            "",
        ),
        Ok(Err(error)) => error_reply(error),
        Err(_) => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
            "知识文档保存未完成",
        ),
    }
}

pub(crate) async fn get_document(
    permit: ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
    Path(id): Path<String>,
) -> Response {
    let store = Arc::clone(auth.runtime().membership.store());
    match permit
        .run(move || {
            let document = knowledge::get_document(&store, &id)?;
            let publication = knowledge::lineage::document_view(&store, &id)?;
            Ok::<_, Error>((document, publication))
        })
        .await
    {
        Ok(Ok((doc, publication))) => reply(
            StatusCode::OK,
            Some(
                json!({"document":knowledge::meta_json(&doc.meta),"body":doc.body,"publication":publication}),
            ),
            "",
        ),
        Ok(Err(error)) => error_reply(error),
        Err(_) => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
            "知识文档读取未完成",
        ),
    }
}

pub(crate) async fn save_document(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<DocumentBody>,
) -> Response {
    save_authorized(
        permit,
        Mutation::browser(auth, generation.map(|Extension(value)| value), headers),
        id,
        body,
    )
    .await
}

pub(crate) async fn save_authorized(
    permit: ResourcePermit,
    auth: Mutation,
    id: String,
    body: DocumentBody,
) -> Response {
    if !auth.current() {
        return forbidden_origin();
    }
    let Some(revision) = body.expected_revision else {
        return reply(StatusCode::BAD_REQUEST, None, "请先打开文档再保存");
    };
    let draft = match body.draft() {
        Ok(draft) => draft,
        Err(error) => return error_reply(error),
    };
    let store = auth.store();
    match permit
        .run(move || {
            knowledge::save_document_guarded(&store, &id, revision, draft, &|| auth.current())
        })
        .await
    {
        Ok(Ok(meta)) => reply(
            StatusCode::OK,
            Some(json!({"document":knowledge::meta_json(&meta)})),
            "",
        ),
        Ok(Err(error)) => error_reply(error),
        Err(_) => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
            "知识文档保存未完成",
        ),
    }
}

pub(crate) async fn download_document(
    permit: ResourceReadPermit,
    Extension(auth): Extension<Arc<AuthState>>,
    Path(id): Path<String>,
) -> Response {
    let store = Arc::clone(auth.runtime().membership.store());
    match permit
        .run(move || knowledge::get_document(&store, &id))
        .await
    {
        Ok(Ok(doc)) => {
            let filename = percent_encoding::utf8_percent_encode(
                &doc.meta.filename,
                percent_encoding::NON_ALPHANUMERIC,
            )
            .to_string();
            (
                StatusCode::OK,
                [
                    (
                        header::CONTENT_TYPE,
                        "text/plain; charset=utf-8".to_string(),
                    ),
                    (header::CACHE_CONTROL, "no-store".to_string()),
                    (
                        header::CONTENT_DISPOSITION,
                        format!("attachment; filename*=UTF-8''{filename}"),
                    ),
                ],
                doc.body,
            )
                .into_response()
        }
        Ok(Err(error)) => error_reply(error),
        Err(_) => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
            "知识文档读取未完成",
        ),
    }
}

#[derive(Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreviewBody {
    text: String,
    local_id: Option<u32>,
    #[serde(default)]
    caption: bool,
}

pub(crate) async fn preview(
    permit: ResourceReadPermit,
    auth: Mutation,
    Json(body): Json<PreviewBody>,
) -> Response {
    shared_preview(permit, auth, body).await
}

pub(crate) async fn shared_preview(
    permit: ResourceReadPermit,
    auth: Mutation,
    body: PreviewBody,
) -> Response {
    if body.text.trim().is_empty()
        || body.text.chars().count() > 2000
        || body.local_id == Some(0)
        || body.caption && body.local_id.is_some()
    {
        return reply(
            StatusCode::BAD_REQUEST,
            None,
            "输入 1–2000 字的问题，并选择有效的使用范围",
        );
    }
    permit
        .reply(move || {
            if !auth.current() {
                return forbidden_origin();
            }
            let store = auth.store();
            let result = (|| {
                let (cfg, _) = crate::notify::store::load_config(&store).map_err(Error::Sync)?;
                let binding = body
                    .local_id
                    .map(|id| {
                        crate::notify::llm::memory_binding::snapshot(
                            &store,
                            crate::notify::llm::memory::Scope::Group(id),
                            (0, 0, 0, 0),
                        )
                        .map_err(Error::Sync)
                    })
                    .transpose()?;
                let plan = knowledge::SourcePlan::of(&cfg.llm)
                    .with_community(binding.as_ref().map(|binding| &binding.domain));
                plan.reference_preview(&store, &body.text, body.local_id, body.caption)
            })();
            if !auth.current() {
                return forbidden_origin();
            }
            match result {
                Ok(preview) => reply(StatusCode::OK, Some(json!(preview)), ""),
                Err(error) => error_reply(error),
            }
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_scope_is_refused_and_editor_conflicts_keep_409() {
        assert!(scope("1,x").is_err());
        assert!(scope("0").is_err());
        assert_eq!(scope("2,1,2").unwrap(), Scope::local_ids(vec![1, 2]));
        assert_eq!(
            error_reply(Error::Conflict(3)).status(),
            StatusCode::CONFLICT
        );
    }
}
