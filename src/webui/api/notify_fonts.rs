//! FontLibrary v2 HTTP surface for 「我的字体」.
//!
//! Routes live next to the legacy `PUT /api/notify/fonts` adapter. Scout owns
//! `src/` only — Stylist stacks the panel against these readbacks.

use super::{forbidden_origin, io_status, mutation_allowed, reply};
use crate::notify;
use crate::webui::listen::{AuthGeneration, AuthState};
use axum::body::Bytes;
use axum::extract::{Extension, Path, Query};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::Response;
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

fn font_http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .user_agent(concat!("bilistream/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(180))
        .build()
        .map_err(|error| format!("无法创建下载客户端：{error}"))
}

/// `GET /api/notify/fonts` — FontLibrary v2 readback (+ LXGW templates).
pub(crate) async fn get_fonts() -> Response {
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return reply(io_status(&error), None, error.to_string()),
    };
    match notify::card_font::library(&store) {
        Ok(view) => reply(StatusCode::OK, Some(json!({"fonts": view})), ""),
        Err(error) => reply(
            error.status,
            Some(json!({"code": error.code})),
            error.message,
        ),
    }
}

/// `POST /api/notify/fonts` — create a download / upload / template entry.
pub(crate) async fn create_font(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<notify::card_font::CreateFontBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return reply(io_status(&error), None, error.to_string()),
    };
    match notify::card_font::create_entry(&store, body).await {
        Ok(view) => reply(StatusCode::OK, Some(json!({"fonts": view})), "已添加字体"),
        Err(error) => reply(
            error.status,
            Some(json!({"code": error.code})),
            error.message,
        ),
    }
}

/// `PUT /api/notify/fonts/selection` — apply active[] + emoji without download.
pub(crate) async fn select_fonts(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    axum::Json(body): axum::Json<notify::card_font::SelectFontsBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return reply(io_status(&error), None, error.to_string()),
    };
    let http = match font_http() {
        Ok(http) => http,
        Err(message) => {
            return reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                Some(json!({"code": "card_font_http"})),
                message,
            )
        }
    };
    match tokio::spawn(async move { notify::card_font::select_fonts(&http, &store, body).await })
        .await
    {
        Ok(Ok(view)) => reply(
            StatusCode::OK,
            Some(json!({"fonts": view})),
            "已应用字体选择",
        ),
        Ok(Err(error)) => reply(
            error.status,
            Some(json!({"code": error.code})),
            error.message,
        ),
        Err(_) => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            Some(json!({"code": "card_font_store"})),
            "字体选择中断",
        ),
    }
}

#[derive(Debug, Deserialize)]
pub struct RevisionQuery {
    pub expected_revision: u64,
}

/// `PATCH /api/notify/fonts/{id}` — rename and/or change download source.
pub(crate) async fn patch_font(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<notify::card_font::PatchFontBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return reply(io_status(&error), None, error.to_string()),
    };
    match notify::card_font::patch_entry(&store, &id, body).await {
        Ok(view) => reply(StatusCode::OK, Some(json!({"fonts": view})), "字体已更新"),
        Err(error) => reply(
            error.status,
            Some(json!({"code": error.code})),
            error.message,
        ),
    }
}

/// `POST /api/notify/fonts/{id}/install` — download by saved source.
pub(crate) async fn install_font(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    axum::Json(body): axum::Json<notify::card_font::InstallFontBody>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return reply(io_status(&error), None, error.to_string()),
    };
    let http = match font_http() {
        Ok(http) => http,
        Err(message) => {
            return reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                Some(json!({"code": "card_font_http"})),
                message,
            )
        }
    };
    match tokio::spawn(
        async move { notify::card_font::install_entry(&http, &store, &id, body).await },
    )
    .await
    {
        Ok(Ok(view)) => reply(StatusCode::OK, Some(json!({"fonts": view})), "字体已安装"),
        Ok(Err(error)) => reply(
            error.status,
            Some(json!({"code": error.code})),
            error.message,
        ),
        Err(_) => reply(
            StatusCode::INTERNAL_SERVER_ERROR,
            Some(json!({"code": "card_font_store"})),
            "字体安装中断",
        ),
    }
}

/// `POST /api/notify/fonts/{id}/file?expected_revision=` — raw font bytes upload.
pub(crate) async fn upload_font(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<RevisionQuery>,
    body: Bytes,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return reply(io_status(&error), None, error.to_string()),
    };
    let filename = headers
        .get("x-filename")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("upload.ttf")
        .to_string();
    match notify::card_font::upload_file(&store, &id, query.expected_revision, &filename, &body)
        .await
    {
        Ok(view) => reply(StatusCode::OK, Some(json!({"fonts": view})), "字体已上传"),
        Err(error) => reply(
            error.status,
            Some(json!({"code": error.code})),
            error.message,
        ),
    }
}

/// `DELETE /api/notify/fonts/{id}?expected_revision=`
pub(crate) async fn delete_font(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(query): Query<RevisionQuery>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return reply(io_status(&error), None, error.to_string()),
    };
    match notify::card_font::delete_entry(&store, &id, query.expected_revision).await {
        Ok(view) => reply(StatusCode::OK, Some(json!({"fonts": view})), "字体已删除"),
        Err(error) => reply(
            error.status,
            Some(json!({"code": error.code})),
            error.message,
        ),
    }
}

/// `GET /api/notify/fonts/{id}/preview` — sample card PNG; does not change active.
pub(crate) async fn preview_font(Path(id): Path<String>) -> Response {
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(error) => return reply(io_status(&error), None, error.to_string()),
    };
    match notify::card_font::preview_png(&store, &id) {
        Ok(png) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "image/png")
            .header(header::CACHE_CONTROL, "no-store")
            .body(axum::body::Body::from(png))
            .unwrap_or_else(|_| {
                reply(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Some(json!({"code": "card_font_preview"})),
                    "预览响应失败",
                )
            }),
        Err(error) => reply(
            error.status,
            Some(json!({"code": error.code})),
            error.message,
        ),
    }
}
