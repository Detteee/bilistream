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

use super::notify::{forbidden_origin, mutation_allowed, reply};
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
    create_authorized(permit, Mutation::browser(auth, generation.map(|Extension(value)| value), headers), body).await
}

pub(crate) async fn create_authorized(permit: ResourcePermit, auth: Mutation, body: DocumentBody) -> Response {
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
    save_authorized(permit, Mutation::browser(auth, generation.map(|Extension(value)| value), headers), id, body).await
}

pub(crate) async fn save_authorized(permit: ResourcePermit, auth: Mutation, id: String, body: DocumentBody) -> Response {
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
        .run(move || knowledge::save_document_guarded(&store, &id, revision, draft, &|| auth.current()))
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

#[derive(Deserialize)]
pub(crate) struct PreviewBody {
    text: String,
    local_id: Option<u32>,
}

pub(crate) async fn preview(
    permit: ResourcePermit,
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<PreviewBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    if body.text.trim().is_empty() || body.text.chars().count() > 2000 || body.local_id == Some(0) {
        return reply(
            StatusCode::BAD_REQUEST,
            None,
            "输入 1–2000 字的问题，并选择有效的群",
        );
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(_) => return reply(StatusCode::INTERNAL_SERVER_ERROR, None, "知识库暂不可用"),
    };
    match permit.run(move|| {
        let (cfg,_)=crate::notify::store::load_config(&store)?;
        let plan=knowledge::SourcePlan::of(&cfg.llm);
        let knowledge=plan.reply(&store,&body.text,body.local_id,Vec::new());
        let asked=crate::notify::llm::context::Asked {line:body.text.clone(),..Default::default()};
        let memes=crate::notify::llm::meme::match_window_with_sources(&store,&asked,&crate::notify::llm::room::Transcript::default(),body.local_id,&plan);
        let memes=crate::notify::llm::meme::render_inject_lines(&memes.hits);
        let memory=if cfg.llm.episodic {
            let episodes=crate::notify::llm::memory::load_episodes(&store)?;
            let scope=body.local_id.map(crate::notify::llm::memory::Scope::Group).unwrap_or(crate::notify::llm::memory::Scope::Direct);
            crate::notify::llm::memory::Memory::recall_with(&episodes,scope,&body.text,"",crate::storage::now(),&cfg.llm.memory)
        } else {Vec::new()};
        let sections=[("knowledge","知识参考",knowledge),("memes","梗词释义",memes),("memory","相关记忆",memory)].into_iter().map(|(key,label,lines)|json!({"key":key,"label":label,"items":lines.len(),"chars":lines.iter().map(|line|line.chars().count()).sum::<usize>(),"lines":lines})).collect::<Vec<_>>();
        Ok::<_,std::io::Error>(json!({"sections":sections,"model_called":false}))
    }).await {
        Ok(Ok(data))=>reply(StatusCode::OK,Some(data),""),
        _=>reply(StatusCode::INTERNAL_SERVER_ERROR,None,"参考预览未完成"),
    }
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
