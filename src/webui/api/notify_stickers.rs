//! Authenticated pack management; image/archive work is kept off Tokio workers.
use super::notify::{forbidden_origin, mutation_allowed, reply};
use super::notify_resources::ResourcePermit;
use crate::{
    notify::stickers::{self, understand, Error, Library, Rules, Source},
    plugins::http::DownloadedFile,
    storage::Store,
    webui::listen::{AuthGeneration, AuthState},
};
use axum::{
    extract::{rejection::JsonRejection, Path, Query},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Extension, Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) fn item_json(item: &stickers::Item) -> Value {
    let generated = item.generated.as_ref().map(|scope| {
        json!({
            "local_id":scope.local_id,"operation_id":scope.operation_id,"source":scope.source
        })
    });
    json!({"id":item.id,"pack_id":item.pack_id,"category":item.category,"name":item.name,"file":item.file,"bytes":item.bytes,"at":item.at,"tags":item.tags,"understanding":item.understanding,"generated":generated,"reference_only":item.reference_only,"plugin_owner":item.plugin_owner,"source_url":item.source_url,"disabled":item.disabled,"state_revision":item.state_revision})
}
fn library_json(lib: Library) -> Value {
    let packs=lib.packs.iter().map(|pack| {
        let m=&pack.manifest;
        let preview=pack.preview_file().map(str::to_string)
            .or_else(||lib.items.iter().find(|item|item.pack_id==m.id).map(|item|item.file.clone()));
        json!({"id":m.id,"name":m.name,"version":m.version,"description":m.description,"author":m.author,"maintainer":pack.maintainer,"license":m.license,"source":m.source,"tags":m.tags,"categories":m.categories,"enabled":pack.enabled,"at":pack.at,"preview":preview,"count":lib.items.iter().filter(|item|item.pack_id==m.id).count(),"export_skipped":lib.items.iter().filter(|item|item.pack_id==m.id && (item.understanding.is_some() || item.generated.is_some() || item.reference_only || item.plugin_owner.is_some() || item.disabled)).count()})
    }).collect::<Vec<_>>();
    json!({"revision":lib.revision,"items":lib.items.iter().map(item_json).collect::<Vec<_>>(),"packs":packs,"rules":lib.rules,
        "limits":{"file_bytes":stickers::MAX_FILE_BYTES,"files":stickers::MAX_FILES,"total_bytes":stickers::MAX_TOTAL_BYTES,"archive_bytes":stickers::MAX_ARCHIVE_BYTES}})
}
fn view_result(store: &Store) -> Result<Value, Error> {
    let mut data = library_json(stickers::library(store)?);
    if let Ok(settings) = crate::notify::store::load_settings(store) {
        data["groups"] = json!(settings
            .groups
            .groups
            .iter()
            .map(|entry| json!({"local_id":entry.local_id,"label":entry.display()}))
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
        Error::Conflict | Error::RevisionConflict => StatusCode::CONFLICT,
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
    blocking_on(store, edit).await
}

async fn blocking_on(
    store: Arc<Store>,
    edit: impl FnOnce(&Store) -> Result<Value, Error> + Send + 'static,
) -> Response {
    match tokio::task::spawn_blocking(move || edit(&store)).await {
        Ok(Ok(data)) => reply(StatusCode::OK, Some(data), ""),
        Ok(Err(error)) => error_reply(error),
        Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR, None, "图库操作未完成"),
    }
}

pub(crate) async fn list() -> Response {
    blocking(view_result).await
}

#[derive(Default, Deserialize)]
pub(crate) struct ReviewQuery {
    page: Option<usize>,
    local_id: Option<u32>,
}

fn review_view(store: &Store, query: ReviewQuery) -> Result<Value, Error> {
    let mut lib = stickers::library(store)?;
    // Reading the panel must not rewrite the library. The next mutation removes
    // expired assets, but they disappear from review immediately at expiry.
    lib.pending
        .retain(|row| row.expires_at > crate::storage::now());
    let settings = crate::notify::store::load_settings(store).map_err(Error::Io)?;
    let groups = settings
        .groups
        .groups
        .iter()
        .map(|entry| json!({"local_id":entry.local_id,"label":entry.display()}))
        .collect::<Vec<_>>();
    let mut group_counts = std::collections::BTreeMap::<u32, usize>::new();
    for row in &lib.pending {
        *group_counts.entry(row.local_id).or_default() += 1;
    }
    let counts = json!({"total":lib.pending.len(),"bytes":understand::pending_bytes(&lib.pending),"groups":group_counts});
    let mut filtered = lib
        .pending
        .iter()
        .filter(|row| query.local_id.is_none_or(|id| id == row.local_id))
        .collect::<Vec<_>>();
    filtered.sort_by(|left, right| {
        left.first_seen_at
            .cmp(&right.first_seen_at)
            .then_with(|| left.id.cmp(&right.id))
    });
    let total = filtered.len();
    let pages = total.div_ceil(understand::REVIEW_PAGE_SIZE).max(1);
    let page = query.page.unwrap_or(1).clamp(1, pages);
    let items = filtered.into_iter().skip((page - 1) * understand::REVIEW_PAGE_SIZE)
        .take(understand::REVIEW_PAGE_SIZE).map(|row| {
            let group = settings.groups.groups.iter().find(|entry| entry.local_id == row.local_id);
            let binding_current = row.binding_matches(&settings.groups);
            json!({"id":row.id,"local_id":row.local_id,
                "group_label":if binding_current { group.map(|entry| entry.display()).unwrap_or_else(|| format!("群 #{}（已解绑）", row.local_id)) }
                    else { format!("群 #{}（绑定已变化）", row.local_id) },
                "group_bound":binding_current && group.is_some_and(|entry| entry.present && !entry.openid.is_empty()),"file":row.file(),"bytes":row.bytes(),
                "first_seen_at":row.first_seen_at,"expires_at":row.expires_at,"facts":row.facts,
                "source":row.source,"suggested_name":row.suggested_name})
        }).collect::<Vec<_>>();
    Ok(
        json!({"revision":lib.revision,"items":items,"page":page,"pages":pages,"total":total,
        "groups":groups,"counts":counts,"limits":{"pending":understand::MAX_PENDING,
        "per_group":understand::MAX_PENDING_PER_GROUP,"bytes":understand::MAX_PENDING_BYTES,
        "ttl_secs":understand::PENDING_TTL,"page_size":understand::REVIEW_PAGE_SIZE}}),
    )
}

pub(crate) async fn review(
    Extension(auth): Extension<Arc<AuthState>>,
    Query(query): Query<ReviewQuery>,
) -> Response {
    blocking_on(
        Arc::clone(auth.runtime().membership.store()),
        move |store| review_view(store, query),
    )
    .await
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub(crate) enum ReviewDecision {
    Approve(understand::Approval),
}

fn review_body<T>(body: Result<Json<T>, JsonRejection>) -> Result<T, Error> {
    body.map(|Json(body)| body)
        .map_err(|_| Error::Invalid("审核参数不完整或格式不正确，请检查后重试".into()))
}

fn review_result(store: &Store) -> Result<Value, Error> {
    Ok(json!({"gallery":view_result(store)?,"review":review_view(store, ReviewQuery::default())?}))
}

pub(crate) async fn approve_review(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<ReviewDecision>, JsonRejection>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let ReviewDecision::Approve(approval) = match review_body(body) {
        Ok(body) => body,
        Err(error) => return error_reply(error),
    };
    blocking_on(
        Arc::clone(auth.runtime().membership.store()),
        move |store| {
            let lib = stickers::library(store)?;
            if lib.revision != approval.expected_revision {
                return Err(Error::RevisionConflict);
            }
            let row = lib
                .pending
                .iter()
                .find(|row| row.id == id)
                .ok_or(Error::NotFound)?;
            let settings = crate::notify::store::load_settings(store).map_err(Error::Io)?;
            if !settings.groups.groups.iter().any(|group| {
                group.local_id == row.local_id && group.present && !group.openid.is_empty()
            }) {
                return Err(Error::Invalid("这个助手群已解绑，请丢弃待审图片".into()));
            }
            understand::approve(store, &id, approval)?;
            review_result(store)
        },
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewRevision {
    expected_revision: u64,
}

pub(crate) async fn reject_review(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<ReviewRevision>, JsonRejection>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let body = match review_body(body) {
        Ok(body) => body,
        Err(error) => return error_reply(error),
    };
    blocking_on(
        Arc::clone(auth.runtime().membership.store()),
        move |store| {
            understand::reject(store, &id, body.expected_revision)?;
            review_result(store)
        },
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MeaningUpdate {
    expected_revision: u64,
    usage: String,
    perspective: understand::Perspective,
}

pub(crate) async fn edit_meaning(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Result<Json<MeaningUpdate>, JsonRejection>,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    let body = match review_body(body) {
        Ok(body) => body,
        Err(error) => return error_reply(error),
    };
    blocking_on(
        Arc::clone(auth.runtime().membership.store()),
        move |store| {
            understand::edit_meaning(
                store,
                &id,
                body.expected_revision,
                &body.usage,
                body.perspective,
            )?;
            view_result(store)
        },
    )
    .await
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
    permit: ResourcePermit,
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
    let archive = match stickers::download_source(
        &source,
        auth.runtime().membership.store().data_dir(),
    )
    .await
    {
        Ok(archive) => archive,
        Err(error) => return error_reply(error),
    };
    import_ready(
        permit,
        auth,
        generation,
        headers,
        ArchiveInput::File(archive),
        Some(source),
        expected,
    )
    .await
}
pub(crate) async fn import(
    Extension(auth): Extension<Arc<AuthState>>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    permit: ResourcePermit,
    body: axum::body::Bytes,
) -> Response {
    if !mutation_allowed(&auth, &headers, generation) {
        return forbidden_origin();
    }
    import_ready(
        permit,
        auth,
        generation,
        headers,
        ArchiveInput::Bytes(body),
        None,
        None,
    )
    .await
}

enum ArchiveInput {
    Bytes(axum::body::Bytes),
    File(DownloadedFile),
}

async fn import_ready(
    permit: ResourcePermit,
    auth: Arc<AuthState>,
    generation: Option<Extension<AuthGeneration>>,
    headers: HeaderMap,
    archive: ArchiveInput,
    source: Option<Source>,
    expected: Option<String>,
) -> Response {
    // The HTTP permit bounds retained uploads while the shared image worker is
    // busy. Both admissions survive cancellation until decoding/publication ends.
    crate::notify::media::run_admitted(move || {
        let _permit = permit;
        if !mutation_allowed(&auth, &headers, generation) {
            return forbidden_origin();
        }
        let store = auth.runtime().membership.store();
        let result = match &archive {
            ArchiveInput::Bytes(bytes) => {
                stickers::import_archive(store, bytes, source.as_ref(), expected.as_deref())
            }
            ArchiveInput::File(file) => stickers::import_archive_file(
                store,
                file.path(),
                source.as_ref(),
                expected.as_deref(),
            ),
        };
        match result {
            Ok(pack) => reply(
                StatusCode::OK,
                Some(json!({"installed":pack.manifest.id,"gallery":view(store)})),
                "",
            ),
            Err(error) => error_reply(error),
        }
    })
    .await
    .unwrap_or_else(|| reply(StatusCode::INTERNAL_SERVER_ERROR, None, "图库操作未完成"))
}

pub(crate) async fn export(Path(id): Path<String>, permit: ResourcePermit) -> Response {
    let store = match crate::storage::global() {
        Ok(store) => store,
        Err(_) => return reply(StatusCode::INTERNAL_SERVER_ERROR, None, "图库暂不可用"),
    };
    let filename =
        percent_encoding::utf8_percent_encode(&id, percent_encoding::NON_ALPHANUMERIC).to_string();
    match permit.run(move || stickers::export_pack(&store, &id)).await {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::{groups, test_support::TestStore};
    use axum::{body::Body, http::Request, Router};
    use std::io::{Cursor, Write};
    use std::time::Duration;
    use tower::ServiceExt;

    fn community_archive() -> (Vec<u8>, Vec<u8>) {
        let image = image::RgbaImage::from_pixel(2, 2, image::Rgba([17, 0, 0, 255]));
        let mut encoded = Cursor::new(Vec::new());
        image
            .write_to(&mut encoded, image::ImageFormat::Png)
            .unwrap();
        let image = encoded.into_inner();
        let manifest = json!({
            "schema_version":1,
            "id":"community-api",
            "name":"社区安装测试",
            "version":"1.0.0",
            "categories":{"happy":{"description":"开心"}},
        });
        let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        archive
            .start_file("repo-main/manifest.json", options)
            .unwrap();
        archive
            .write_all(&serde_json::to_vec(&manifest).unwrap())
            .unwrap();
        archive
            .start_file("repo-main/memes/happy/original.png", options)
            .unwrap();
        archive.write_all(&image).unwrap();
        (archive.finish().unwrap().into_inner(), image)
    }

    async fn download_fixture(bytes: Vec<u8>, directory: &std::path::Path) -> DownloadedFile {
        let app = Router::new().route(
            "/archive",
            axum::routing::get(move || {
                let bytes = bytes.clone();
                async move { bytes }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/archive", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let archive = crate::plugins::http::download_file_limited(
            reqwest::Client::new().get(url),
            directory,
            "zip",
            1024 * 1024,
            Duration::from_secs(3),
        )
        .await
        .unwrap();
        server.abort();
        archive
    }

    fn import_headers(origin: &str) -> HeaderMap {
        HeaderMap::from_iter([
            (header::HOST, "127.0.0.1:3150".parse().unwrap()),
            (header::ORIGIN, origin.parse().unwrap()),
        ])
    }

    #[tokio::test]
    async fn file_import_checks_authority_and_expected_id_before_publishing_and_cleans_owned_files()
    {
        let _serial = crate::plugins::http::DOWNLOAD_TEST_LOCK.lock().await;
        crate::install_crypto_provider();
        let store = TestStore::new("sticker-file-import-api");
        let auth = AuthState::open(Arc::clone(&store.1), None).unwrap();
        let slots = Arc::new(tokio::sync::Semaphore::new(1));
        let source = Source {
            kind: "github".into(),
            repo: "synthetic/repo".into(),
            reference: "main".into(),
            subpath: ".".into(),
        };
        let (bytes, original) = community_archive();
        for (origin, generation, expected, status) in [
            (
                "https://another.invalid",
                None,
                "community-api",
                StatusCode::FORBIDDEN,
            ),
            (
                "http://127.0.0.1:3150",
                Some(999),
                "community-api",
                StatusCode::FORBIDDEN,
            ),
            (
                "http://127.0.0.1:3150",
                None,
                "another-pack",
                StatusCode::BAD_REQUEST,
            ),
            (
                "http://127.0.0.1:3150",
                None,
                "community-api",
                StatusCode::OK,
            ),
            (
                "http://127.0.0.1:3150",
                None,
                "community-api",
                StatusCode::CONFLICT,
            ),
        ] {
            let before = stickers::library(&store.1).unwrap();
            let archive = download_fixture(bytes.clone(), store.1.data_dir()).await;
            let path = archive.path().to_path_buf();
            let permit = ResourcePermit::admit(Arc::clone(&slots))
                .unwrap_or_else(|_| panic!("free resource slot"));
            let response = import_ready(
                permit,
                Arc::clone(&auth),
                Some(Extension(AuthGeneration(generation))),
                import_headers(origin),
                ArchiveInput::File(archive),
                Some(source.clone()),
                Some(expected.into()),
            )
            .await;
            assert_eq!(response.status(), status);
            assert!(!path.exists());
            assert_eq!(slots.available_permits(), 1);
            let after = stickers::library(&store.1).unwrap();
            assert_eq!(after.rules, before.rules);
            if status == StatusCode::OK {
                let body = axum::body::to_bytes(response.into_body(), 64 * 1024)
                    .await
                    .unwrap();
                let body: Value = serde_json::from_slice(&body).unwrap();
                assert_eq!(body["data"]["installed"], "community-api");
                assert_eq!(after.revision, before.revision + 1);
                assert_eq!(after.items.len(), 1);
                assert_eq!(
                    stickers::read(&store.1, &after.items[0].file).unwrap().0,
                    original
                );
                assert_eq!(
                    after.packs.last().unwrap().manifest.source.as_ref(),
                    Some(&source)
                );
            } else {
                assert_eq!(
                    serde_json::to_value(after).unwrap(),
                    serde_json::to_value(before).unwrap()
                );
            }
        }
    }

    #[tokio::test]
    async fn cancelling_a_file_import_waiting_for_media_releases_its_archive_and_resource_slot() {
        let _serial = crate::plugins::http::DOWNLOAD_TEST_LOCK.lock().await;
        crate::install_crypto_provider();
        let store = TestStore::new("sticker-file-import-wait");
        let auth = AuthState::open(Arc::clone(&store.1), None).unwrap();
        let slots = Arc::new(tokio::sync::Semaphore::new(1));
        let archive = download_fixture(community_archive().0, store.1.data_dir()).await;
        let path = archive.path().to_path_buf();
        let before = serde_json::to_value(stickers::library(&store.1).unwrap()).unwrap();
        let permit = ResourcePermit::admit(Arc::clone(&slots))
            .unwrap_or_else(|_| panic!("free resource slot"));
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, held) = std::sync::mpsc::channel();
        let media = tokio::spawn(crate::notify::media::run_admitted(move || {
            let _ = started.send(());
            let _ = held.recv();
        }));
        ready.await.unwrap();
        let caller = tokio::spawn(import_ready(
            permit,
            auth,
            Some(Extension(AuthGeneration(None))),
            import_headers("http://127.0.0.1:3150"),
            ArchiveInput::File(archive),
            None,
            None,
        ));
        tokio::task::yield_now().await;
        assert!(!caller.is_finished());
        assert!(path.exists());
        assert_eq!(slots.available_permits(), 0);
        caller.abort();
        assert!(caller.await.unwrap_err().is_cancelled());
        assert!(!path.exists());
        assert_eq!(slots.available_permits(), 1);
        assert_eq!(
            serde_json::to_value(stickers::library(&store.1).unwrap()).unwrap(),
            before
        );
        release.send(()).unwrap();
        media.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn busy_archive_routes_refuse_before_consuming_bodies_and_leave_review_reads_available() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        crate::install_crypto_provider();
        let store = TestStore::new("sticker-archive-admission");
        let auth = AuthState::open(Arc::clone(&store.1), None).unwrap();
        let slots = Arc::new(tokio::sync::Semaphore::new(1));
        let held = Arc::clone(&slots).acquire_owned().await.unwrap();
        let app = Router::new()
            .route("/install", axum::routing::post(install))
            .route("/import", axum::routing::post(import))
            .route("/export/{id}", axum::routing::get(export))
            .route("/review", axum::routing::get(review))
            .layer(Extension(auth))
            .layer(Extension(AuthGeneration(None)))
            .layer(Extension(slots));
        for (method, path) in [
            ("POST", "/install"),
            ("POST", "/import"),
            ("GET", "/export/local"),
        ] {
            let polls = Arc::new(AtomicUsize::new(0));
            let observed = Arc::clone(&polls);
            let body = Body::from_stream(futures_util::stream::poll_fn(move |_| {
                observed.fetch_add(1, Ordering::SeqCst);
                std::task::Poll::Ready(Some(Ok::<_, std::io::Error>(
                    axum::body::Bytes::from_static(b"{}"),
                )))
            }));
            let response = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::HOST, "127.0.0.1:3150")
                        .header(header::ORIGIN, "http://127.0.0.1:3150")
                        .body(body)
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
            assert_eq!(polls.load(Ordering::SeqCst), 0);
            let body = axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["data"]["code"], "resource_busy");
        }
        let response = app
            .oneshot(Request::get("/review").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(stickers::library(&store.1).unwrap().items.is_empty());
        drop(held);
    }

    #[test]
    fn gallery_scopes_show_known_group_names_and_keep_identifiers_private() {
        let store = TestStore::new("sticker-group-labels");
        let named_openid = "SYNTHETIC_NAMED_STICKER_GROUP";
        let unnamed_openid = "SYNTHETIC_UNNAMED_STICKER_GROUP";
        groups::discovered(&store.1, named_openid, 1, "fixture").unwrap();
        groups::discovered(&store.1, unnamed_openid, 2, "fixture").unwrap();
        let roster = groups::load(&store.1).unwrap();
        let named_id = roster.groups[0].local_id;
        let unnamed_id = roster.groups[1].local_id;
        groups::set_auto_name(&store.1, named_id, "深夜读书会", "fixture", 3).unwrap();

        let gallery = view_result(&store.1).unwrap();
        assert_eq!(
            gallery["groups"],
            json!([
                {"local_id":named_id,"label":"深夜读书会"},
                {"local_id":unnamed_id,"label":format!("群 {unnamed_id}")},
            ])
        );
        let review = review_view(&store.1, ReviewQuery::default()).unwrap();
        assert_eq!(gallery["groups"], review["groups"]);
        for response in [&gallery, &review] {
            let encoded = response.to_string();
            assert!(!encoded.contains(named_openid));
            assert!(!encoded.contains(unnamed_openid));
        }
    }

    struct Panel {
        store: TestStore,
        app: Router,
    }
    impl Panel {
        fn new(password: Option<&str>) -> Self {
            crate::install_crypto_provider();
            let store = TestStore::new("sticker-understanding-api");
            let auth = AuthState::open(Arc::clone(&store.1), password.map(str::to_string)).unwrap();
            let app = crate::webui::server::build_app(crate::AppState::new(), auth);
            Self { store, app }
        }

        async fn request(&self, method: &str, path: &str, body: Value, origin: &str) -> Response {
            self.app
                .clone()
                .oneshot(
                    Request::builder()
                        .method(method)
                        .uri(path)
                        .header(header::HOST, "127.0.0.1:3150")
                        .header(header::ORIGIN, origin)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(body.to_string()))
                        .unwrap(),
                )
                .await
                .unwrap()
        }

        async fn ask(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
            let response = self
                .request(method, path, body, "http://127.0.0.1:3150")
                .await;
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 256 * 1024)
                .await
                .unwrap();
            (status, serde_json::from_slice(&bytes).unwrap())
        }

        fn queue(&self, group: u32, color: u8) -> String {
            let image = image::RgbaImage::from_pixel(2, 2, image::Rgba([color, 0, 0, 255]));
            let mut bytes = Cursor::new(Vec::new());
            image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
            let result = understand::capture_pending(&self.store.1, true, understand::CaptureInput {
                local_id: group,
                facts: understand::ImageFacts { visible_text: "我先睡了".into(), visual: "困倦的小猫".into(), suggested_usage: "表示困倦".into(), perspective: understand::Perspective::SelfTarget },
                source: understand::ImageSource { kind: understand::SourceKind::Quote, text: "<@!synthetic-member-id> 熬夜 https://example.invalid/img?rkey=synthetic-private".into() },
            }, &bytes.into_inner(), crate::storage::now()).unwrap();
            let understand::CaptureOutcome::Queued(id) = result else {
                panic!("{result:?}");
            };
            id
        }

        fn approval(&self) -> Value {
            json!({"action":"approve","expected_revision":stickers::library(&self.store.1).unwrap().revision,
                "pack_id":"local","category":"general","name":"困猫","tags":["熬夜"],
                "usage":"本群熬夜自嘲","perspective":"self"})
        }
    }

    #[tokio::test]
    async fn review_routes_use_auth_and_origin_before_any_storage_mutation() {
        let protected = Panel::new(Some("fixture-password"));
        let response = protected
            .request(
                "GET",
                "/api/notify/llm/stickers/review",
                Value::Null,
                "http://127.0.0.1:3150",
            )
            .await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        let panel = Panel::new(None);
        let id = panel.queue(1, 1);
        let revision = stickers::library(&panel.store.1).unwrap().revision;
        for method in ["PUT", "DELETE"] {
            let body = if method == "PUT" {
                panel.approval()
            } else {
                json!({"expected_revision":revision})
            };
            let response = panel
                .request(
                    method,
                    &format!("/api/notify/llm/stickers/review/{id}"),
                    body,
                    "https://another.invalid",
                )
                .await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN);
        }
        assert_eq!(
            stickers::library(&panel.store.1).unwrap().revision,
            revision
        );
        assert_eq!(stickers::library(&panel.store.1).unwrap().pending.len(), 1);
    }

    #[tokio::test]
    async fn retired_pending_binding_never_uses_the_replacement_groups_name_or_approval() {
        let panel = Panel::new(None);
        groups::discovered(&panel.store.1, "SYNTHETIC_OLD_REVIEW_GROUP", 1, "fixture").unwrap();
        let id = panel.queue(1, 71);
        let mut roster = groups::load(&panel.store.1).unwrap();
        roster.groups[0].openid = "SYNTHETIC_NEW_REVIEW_GROUP".into();
        roster.groups[0].name = Some("新群不能认领旧记录".into());
        panel
            .store
            .1
            .write(groups::GROUPS_RECORD, serde_json::to_value(roster).unwrap())
            .unwrap();
        let (status, view) = panel
            .ask("GET", "/api/notify/llm/stickers/review", Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK);
        let row = &view["data"]["items"][0];
        assert_eq!(row["group_bound"], false);
        assert_eq!(row["group_label"], "群 #1（绑定已变化）");
        for private in [
            "SYNTHETIC_OLD_REVIEW_GROUP",
            "SYNTHETIC_NEW_REVIEW_GROUP",
            "group_binding",
        ] {
            assert!(!row.to_string().contains(private));
        }
        let (status, _) = panel
            .ask(
                "PUT",
                &format!("/api/notify/llm/stickers/review/{id}"),
                panel.approval(),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert!(stickers::library(&panel.store.1).unwrap().items.is_empty());
    }

    #[tokio::test]
    async fn review_pages_safe_local_context_and_hides_expired_rows_without_rewriting() {
        let panel = Panel::new(None);
        let group1 = groups::discovered(&panel.store.1, "synthetic-group-secret", 1, "fixture")
            .unwrap()
            .local_id
            .unwrap();
        groups::set_auto_name(&panel.store.1, group1, "夜猫群", "fixture", 2).unwrap();
        for color in 0..16 {
            panel.queue(group1, color);
        }
        for color in 0..10 {
            panel.queue(group1 + 1, color);
        }
        let (status, first) = panel
            .ask("GET", "/api/notify/llm/stickers/review", Value::Null)
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(first["data"]["items"].as_array().unwrap().len(), 24);
        assert_eq!(first["data"]["total"], 26);
        assert_eq!(first["data"]["limits"]["page_size"], 24);
        let (_, second) = panel
            .ask("GET", "/api/notify/llm/stickers/review?page=2", Value::Null)
            .await;
        assert_eq!(second["data"]["items"].as_array().unwrap().len(), 2);
        let (_, filtered) = panel
            .ask(
                "GET",
                &format!("/api/notify/llm/stickers/review?local_id={group1}"),
                Value::Null,
            )
            .await;
        assert_eq!(filtered["data"]["total"], 16);
        assert_eq!(filtered["data"]["items"][0]["group_label"], "夜猫群");
        assert_eq!(filtered["data"]["items"][0]["group_bound"], true);
        let text = filtered.to_string();
        for private in [
            "synthetic-group-secret",
            "synthetic-member-id",
            "synthetic-private",
            "openid",
            "sha256",
            "rkey",
        ] {
            assert!(!text.contains(private));
        }
        let file = filtered["data"]["items"][0]["file"].as_str().unwrap();
        assert!(stickers::read(&panel.store.1, file).is_some());
        let mut lib = stickers::library(&panel.store.1).unwrap();
        lib.pending[0].first_seen_at = crate::storage::now() - understand::PENDING_TTL - 1;
        lib.pending[0].expires_at = lib.pending[0].first_seen_at + understand::PENDING_TTL;
        let original = serde_json::to_vec(&lib).unwrap();
        let path = panel.store.1.data_dir().join("stickers.json");
        std::fs::write(&path, &original).unwrap();
        let (_, after) = panel
            .ask("GET", "/api/notify/llm/stickers/review", Value::Null)
            .await;
        assert_eq!(after["data"]["total"], 25);
        assert_eq!(after["data"]["counts"]["total"], 25);
        assert_eq!(std::fs::read(path).unwrap(), original);
    }

    #[tokio::test]
    async fn review_approval_conflict_edit_and_reject_preserve_scope_and_pack_rules() {
        let panel = Panel::new(None);
        let group = groups::discovered(&panel.store.1, "fixture-bound-group", 1, "fixture")
            .unwrap()
            .local_id
            .unwrap();
        let id = panel.queue(group, 8);
        let path = format!("/api/notify/llm/stickers/review/{id}");
        let mut stale = panel.approval();
        stale["expected_revision"] = json!(0);
        let (status, data) = panel.ask("PUT", &path, stale).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(data["data"]["code"], "revision_conflict");
        assert_eq!(stickers::library(&panel.store.1).unwrap().pending.len(), 1);
        let (status, data) = panel.ask("PUT", &path, panel.approval()).await;
        assert_eq!(status, StatusCode::OK, "{data}");
        assert_eq!(data["data"]["gallery"]["packs"][0]["export_skipped"], 1);
        assert_eq!(data["data"]["review"]["total"], 0);
        let lib = stickers::library(&panel.store.1).unwrap();
        assert_eq!(lib.rules, Rules::default());
        let learned = &lib.items[0];
        assert_eq!(learned.understanding.as_ref().unwrap().local_id, group);
        let edit_path = format!("/api/notify/llm/stickers/items/{}/meaning", learned.id);
        let body =
            json!({"expected_revision":lib.revision,"usage":"熬夜提醒","perspective":"other"});
        let mut wrong_scope = body.clone();
        wrong_scope["local_id"] = json!(group + 1);
        let (status, rejected) = panel.ask("PUT", &edit_path, wrong_scope).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(rejected["data"]["code"], "invalid_pack");
        assert_eq!(
            stickers::library(&panel.store.1).unwrap().revision,
            lib.revision
        );
        let (status, edited) = panel.ask("PUT", &edit_path, body.clone()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            edited["data"]["items"][0]["understanding"]["local_id"],
            group
        );
        assert_eq!(
            edited["data"]["items"][0]["understanding"]["perspective"],
            "other"
        );
        let (status, _) = panel.ask("PUT", &edit_path, body).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let doomed = panel.queue(group, 10);
        let rev = stickers::library(&panel.store.1).unwrap().revision;
        let (status, _) = panel
            .ask(
                "DELETE",
                &format!("/api/notify/llm/stickers/review/{doomed}"),
                json!({"expected_revision":rev}),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert!(stickers::library(&panel.store.1)
            .unwrap()
            .pending
            .is_empty());
    }

    #[tokio::test]
    async fn approval_refuses_a_group_that_left_and_reject_remains_available() {
        let panel = Panel::new(None);
        let group = groups::discovered(&panel.store.1, "fixture-leaving-group", 1, "fixture")
            .unwrap()
            .local_id
            .unwrap();
        let id = panel.queue(group, 5);
        groups::left(&panel.store.1, "fixture-leaving-group", 2, "fixture").unwrap();
        let before = stickers::library(&panel.store.1).unwrap().revision;
        let path = format!("/api/notify/llm/stickers/review/{id}");
        let (status, _) = panel.ask("PUT", &path, panel.approval()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let after = stickers::library(&panel.store.1).unwrap();
        assert_eq!(after.revision, before);
        assert!(after.items.is_empty());
        let (_, review) = panel
            .ask("GET", "/api/notify/llm/stickers/review", Value::Null)
            .await;
        assert_eq!(review["data"]["items"][0]["group_bound"], false);
        let (status, _) = panel
            .ask("DELETE", &path, json!({"expected_revision":before}))
            .await;
        assert_eq!(status, StatusCode::OK);
    }
}
