//! Authenticated pack management; image/archive work is kept off Tokio workers.
use super::notify::{forbidden_origin, mutation_allowed, reply};
use crate::{
    notify::stickers::{self, Error, Library, Rules, Source},
    storage::Store,
    webui::listen::{AuthGeneration, AuthState},
};
use axum::{
    extract::Path,
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) fn item_json(item: &stickers::Item) -> Value {
    json!({"id":item.id,"pack_id":item.pack_id,"category":item.category,"name":item.name,"file":item.file,"bytes":item.bytes,"at":item.at,"tags":item.tags})
}
fn library_json(lib: Library) -> Value {
    let packs=lib.packs.iter().map(|pack| {
        let m=&pack.manifest;
        let preview=pack.preview_file().map(str::to_string)
            .or_else(||lib.items.iter().find(|item|item.pack_id==m.id).map(|item|item.file.clone()));
        json!({"id":m.id,"name":m.name,"version":m.version,"description":m.description,"author":m.author,"maintainer":pack.maintainer,"license":m.license,"source":m.source,"tags":m.tags,"categories":m.categories,"enabled":pack.enabled,"at":pack.at,"preview":preview,"count":lib.items.iter().filter(|item|item.pack_id==m.id).count()})
    }).collect::<Vec<_>>();
    json!({"items":lib.items.iter().map(item_json).collect::<Vec<_>>(),"packs":packs,"rules":lib.rules,
        "limits":{"file_bytes":stickers::MAX_FILE_BYTES,"files":stickers::MAX_FILES,"total_bytes":stickers::MAX_TOTAL_BYTES,"archive_bytes":stickers::MAX_ARCHIVE_BYTES}})
}
fn view_result(store: &Store) -> Result<Value, Error> {
    let mut data = library_json(stickers::library(store)?);
    if let Ok(settings) = crate::notify::store::load_settings(store) {
        data["groups"] = json!(settings
            .groups
            .groups
            .iter()
            .map(|entry| json!({"local_id":entry.local_id,"label":entry.label()}))
            .collect::<Vec<_>>());
    }
    Ok(data)
}
pub(crate) fn view(store: &Store) -> Value {
    match view_result(store) {
        Ok(data) => data,
        Err(error) => json!({"items":[],"packs":[],"error":error.to_string(),"code":error.code()}),
    }
}
pub(crate) fn error_reply(error: Error) -> Response {
    let status = match &error {
        Error::Io(_) | Error::Corrupt => StatusCode::INTERNAL_SERVER_ERROR,
        Error::Conflict => StatusCode::CONFLICT,
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::Network(_) => StatusCode::BAD_GATEWAY,
        _ => StatusCode::BAD_REQUEST,
    };
    let message = if matches!(error, Error::Io(_)) {
        "图库读写失败，请稍后重试".into()
    } else {
        error.to_string()
    };
    reply(
        status,
        Some(json!({"code":error.code(),"field":"sticker"})),
        message,
    )
}
async fn blocking(edit: impl FnOnce(&Store) -> Result<Value, Error> + Send + 'static) -> Response {
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(_) => return reply(StatusCode::INTERNAL_SERVER_ERROR, None, "图库暂不可用"),
    };
    match tokio::task::spawn_blocking(move || edit(&store)).await {
        Ok(Ok(data)) => reply(StatusCode::OK, Some(data), ""),
        Ok(Err(error)) => error_reply(error),
        Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR, None, "图库操作未完成"),
    }
}

pub(crate) async fn list() -> Response {
    blocking(view_result).await
}

#[derive(Deserialize)]
pub(crate) struct NewPack {
    id: String,
    name: String,
}
pub(crate) async fn create_pack(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<NewPack>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    blocking(move |store| {
        stickers::create_pack(store, &body.id, &body.name)?;
        Ok(view(store))
    })
    .await
}
#[derive(Deserialize)]
pub(crate) struct EditPack {
    name: String,
    enabled: bool,
}
pub(crate) async fn edit_pack(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<EditPack>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    blocking(move |store| {
        stickers::edit_pack(store, &id, &body.name, body.enabled)?;
        Ok(view(store))
    })
    .await
}
pub(crate) async fn delete_pack(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    blocking(move |store| {
        stickers::delete_pack(store, &id)?;
        Ok(view(store))
    })
    .await
}
#[derive(Deserialize)]
pub(crate) struct CategoryBody {
    name: String,
    description: String,
}
pub(crate) async fn create_category(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(body): Json<CategoryBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    blocking(move |store| {
        stickers::set_category(store, &id, None, &body.name, &body.description)?;
        Ok(view(store))
    })
    .await
}
pub(crate) async fn edit_category(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path((id, category)): Path<(String, String)>,
    Json(body): Json<CategoryBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    blocking(move |store| {
        stickers::set_category(store, &id, Some(&category), &body.name, &body.description)?;
        Ok(view(store))
    })
    .await
}
pub(crate) async fn delete_category(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path((id, category)): Path<(String, String)>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    blocking(move |store| {
        stickers::delete_category(store, &id, &category)?;
        Ok(view(store))
    })
    .await
}
#[derive(Deserialize)]
pub(crate) struct BulkBody {
    pack_id: String,
    ids: Vec<String>,
    action: String,
    target_pack: Option<String>,
    category: Option<String>,
}
pub(crate) async fn bulk(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<BulkBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    blocking(move |store| {
        let target = match body.action.as_str() {
            "delete" => None,
            "move" => Some((
                body.target_pack
                    .as_deref()
                    .ok_or_else(|| Error::Invalid("选择目标表情包".into()))?,
                body.category
                    .as_deref()
                    .ok_or_else(|| Error::Invalid("选择目标分类".into()))?,
            )),
            _ => return Err(Error::Invalid("选择移动或删除操作".into())),
        };
        let changed = stickers::bulk_items(store, &body.pack_id, &body.ids, target)?;
        let mut result = view(store);
        result["changed"] = json!(changed);
        Ok(result)
    })
    .await
}
pub(crate) async fn rules(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<Rules>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    blocking(move |store| {
        let settings = crate::notify::store::load_settings(store).map_err(Error::Io)?;
        if body.groups.keys().any(|id| {
            !settings
                .groups
                .groups
                .iter()
                .any(|group| group.local_id == *id)
        }) {
            return Err(Error::Invalid("只能为已经绑定的助手群设置表情包".into()));
        }
        stickers::set_rules(store, body)?;
        Ok(view(store))
    })
    .await
}
pub(crate) async fn community() -> Response {
    // Always 200 with meta so the plaza health bar can show N / source / refresh
    // or a Chinese failure — never a silent "loaded 0 packs" success.
    let view = stickers::community_index_view().await;
    reply(
        StatusCode::OK,
        Some(json!({
            "packs": view.packs,
            "meta": view.meta,
        })),
        "",
    )
}
#[derive(Deserialize)]
pub(crate) struct InstallBody {
    community_id: Option<String>,
    source: Option<Source>,
}
pub(crate) async fn install(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Json(body): Json<InstallBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let (source, expected) = match (body.community_id, body.source) {
        (Some(id), None) => match stickers::community_index().await {
            Ok(packs) => match packs.into_iter().find(|pack| pack.id == id) {
                Some(pack) => (pack.source, Some(id)),
                None => return error_reply(Error::NotFound),
            },
            Err(error) => return error_reply(error),
        },
        (None, Some(source)) => (source, None),
        _ => {
            return error_reply(Error::Invalid(
                "选择社区表情包，或填写一个 GitHub 来源".into(),
            ))
        }
    };
    let bytes = match stickers::download_source(&source).await {
        Ok(bytes) => bytes,
        Err(error) => return error_reply(error),
    };
    blocking(move |store| {
        let pack = stickers::import_archive(store, &bytes, Some(&source), expected.as_deref())?;
        Ok(json!({"installed":pack.manifest.id,"gallery":view(store)}))
    })
    .await
}
pub(crate) async fn import(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    blocking(move |store| {
        let pack = stickers::import_archive(store, &body, None, None)?;
        Ok(json!({"installed":pack.manifest.id,"gallery":view(store)}))
    })
    .await
}
pub(crate) async fn export(Path(id): Path<String>) -> Response {
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(_) => return reply(StatusCode::INTERNAL_SERVER_ERROR, None, "图库暂不可用"),
    };
    let filename =
        percent_encoding::utf8_percent_encode(&id, percent_encoding::NON_ALPHANUMERIC).to_string();
    match tokio::task::spawn_blocking(move || stickers::export_pack(&store, &id)).await {
        Ok(Ok(bytes)) => (
            StatusCode::OK,
            [
                (header::CONTENT_TYPE, "application/zip".to_string()),
                (header::CACHE_CONTROL, "no-store".to_string()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename*=UTF-8''{filename}.zip"),
                ),
            ],
            bytes,
        )
            .into_response(),
        Ok(Err(error)) => error_reply(error),
        Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR, None, "图库导出未完成"),
    }
}
