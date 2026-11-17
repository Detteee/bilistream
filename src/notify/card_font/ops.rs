//! FontLibrary mutations: create / patch / install / upload / select / delete / preview.

use super::download::{download_any, sha256_hex, Accept, EMOJI_SOURCE, MAX_BYTES};
use super::model::{
    asset_path, assets_dir, backup_path, dir, emoji_view, entry_file, legacy_font_path,
    library_view, load_library, meta_path, new_entry_id, normalize_label, now, status_from,
    template_source, templates, validate_download_urls, CardFontStatus, FontEntry, FontLibrary,
    FontSource, InstalledAsset, LibraryView, MAX_ENTRIES, MAX_INSTALLED_BYTES,
};
use super::{InstallError, INSTALLING};
use crate::storage::Store;
use axum::http::StatusCode;
use serde::Deserialize;
use std::collections::BTreeSet;
use std::path::PathBuf;
use tokio::sync::Mutex;

static APPLY: Mutex<()> = Mutex::const_new(());

#[derive(Debug, Deserialize, Default)]
pub struct FontsUpdate {
    #[serde(default)]
    pub active: Vec<String>,
    #[serde(default)]
    pub custom_url: Option<String>,
    #[serde(default)]
    pub emoji: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct CreateFontBody {
    pub expected_revision: u64,
    pub label: String,
    #[serde(default)]
    pub urls: Vec<String>,
    #[serde(default)]
    pub expected_sha256: Option<String>,
    /// When set, seed from an LXGW template id (urls/sha filled from catalog).
    #[serde(default)]
    pub from_template: Option<String>,
    #[serde(default)]
    pub upload_filename: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct PatchFontBody {
    pub expected_revision: u64,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub urls: Option<Vec<String>>,
    #[serde(default)]
    pub expected_sha256: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct InstallFontBody {
    pub expected_revision: u64,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Deserialize)]
pub struct SelectFontsBody {
    pub expected_revision: u64,
    #[serde(default)]
    pub active: Vec<String>,
    #[serde(default)]
    pub emoji: Option<bool>,
}

fn installing_set() -> BTreeSet<String> {
    INSTALLING.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

fn mark_installing(id: &str, on: bool) {
    let mut set = INSTALLING.lock().unwrap_or_else(|p| p.into_inner());
    if on {
        set.insert(id.to_string());
    } else {
        set.remove(id);
    }
}

fn require_revision(library: &FontLibrary, expected: u64) -> Result<(), InstallError> {
    if library.revision != expected {
        return Err(InstallError::new(
            StatusCode::CONFLICT,
            "card_font_revision",
            "字体设置已更新，请刷新后重试",
        ));
    }
    Ok(())
}

fn store_error(error: impl std::fmt::Display) -> InstallError {
    InstallError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "card_font_store",
        format!("保存字体失败：{error}"),
    )
}

fn load_or_err(store: &Store) -> Result<FontLibrary, InstallError> {
    load_library(store).map_err(|message| {
        InstallError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "card_font_manifest",
            message,
        )
    })
}

async fn write_meta(store: &Store, library: &FontLibrary) -> Result<(), InstallError> {
    crate::notify::bot_profile::resources_changing(store).map_err(store_error)?;
    let directory = dir(store);
    let path = meta_path(store);
    let backup = backup_path(store);
    // First successful v2 write keeps a v1 backup when present.
    if path.is_file() && !backup.is_file() {
        let _ = std::fs::copy(&path, &backup);
    }
    let encoded = serde_json::to_vec_pretty(library).map_err(|error| {
        InstallError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "card_font_store",
            format!("保存字体设置失败：{error}"),
        )
    })?;
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        std::fs::create_dir_all(&directory)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &encoded)?;
        std::fs::rename(&tmp, &path)
    })
    .await
    .map_err(store_error)?
    .map_err(store_error)?;
    crate::notify::bot_profile::resources_changed(store).map_err(store_error)
}

async fn write_asset(store: &Store, sha: &str, bytes: &[u8]) -> Result<String, InstallError> {
    let relative = format!("assets/{sha}.ttf");
    let path = asset_path(store, &relative);
    if path.is_file() {
        return Ok(relative);
    }
    let directory = assets_dir(store);
    let payload = bytes.to_vec();
    let dest = path.clone();
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        std::fs::create_dir_all(&directory)?;
        let tmp = dest.with_extension("ttf.tmp");
        std::fs::write(&tmp, &payload)?;
        std::fs::rename(&tmp, &dest)
    })
    .await
    .map_err(store_error)?
    .map_err(store_error)?;
    Ok(relative)
}

async fn write_legacy_named(store: &Store, id: &str, bytes: &[u8]) -> Result<String, InstallError> {
    // Keep emoji / migrated catalog paths stable as `<id>.ttf`.
    let relative = format!("{id}.ttf");
    let path = asset_path(store, &relative);
    let directory = dir(store);
    let payload = bytes.to_vec();
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        std::fs::create_dir_all(&directory)?;
        let tmp = path.with_extension("ttf.tmp");
        std::fs::write(&tmp, &payload)?;
        std::fs::rename(&tmp, &path)
    })
    .await
    .map_err(store_error)?
    .map_err(store_error)?;
    Ok(relative)
}

fn activate(store: &Store, library: &FontLibrary) {
    let pool: Vec<PathBuf> = library
        .active
        .iter()
        .filter_map(|id| library.entries.iter().find(|entry| entry.id == *id))
        .filter_map(|entry| entry_file(store, entry))
        .collect();
    let emoji = library
        .emoji
        .as_ref()
        .filter(|id| **id == EMOJI_SOURCE.id)
        .map(|_| legacy_font_path(store, EMOJI_SOURCE.id))
        .filter(|path| path.is_file());
    super::super::qq::card::set_font_pool(pool, emoji);
}

fn installed_bytes_total(library: &FontLibrary) -> u64 {
    library
        .entries
        .iter()
        .filter_map(|entry| entry.installed.as_ref())
        .map(|installed| installed.bytes)
        .sum()
}

fn ensure_capacity(
    library: &FontLibrary,
    add_bytes: u64,
    replacing: u64,
) -> Result<(), InstallError> {
    let next = installed_bytes_total(library)
        .saturating_sub(replacing)
        .saturating_add(add_bytes);
    if next > MAX_INSTALLED_BYTES {
        return Err(InstallError::new(
            StatusCode::BAD_REQUEST,
            "card_font_quota",
            "已安装字体总容量超过上限",
        ));
    }
    Ok(())
}

fn view_now(store: &Store, library: &FontLibrary) -> LibraryView {
    library_view(
        store,
        library,
        &installing_set(),
        super::super::qq::card::available(),
        super::super::qq::card::emoji_available(),
    )
}

fn status_now(store: &Store, library: &FontLibrary) -> CardFontStatus {
    status_from(
        store,
        library,
        &installing_set(),
        super::super::qq::card::available(),
        super::super::qq::card::emoji_available(),
    )
}

/// Panel + worker: current library projection.
pub fn status(store: &Store) -> Result<CardFontStatus, InstallError> {
    let library = load_or_err(store)?;
    Ok(status_now(store, &library))
}

/// Infallible status for settings projection: corrupt manifest surfaces as empty
/// managed=false with no silent overwrite. Callers that need the error use [`status`].
pub fn status_lossy(store: &Store) -> CardFontStatus {
    match load_library(store) {
        Ok(library) => status_now(store, &library),
        Err(message) => {
            tracing::error!("查询图字体设置不可用：{message}");
            CardFontStatus {
                version: 2,
                revision: 0,
                available: super::super::qq::card::available(),
                emoji_available: super::super::qq::card::emoji_available(),
                managed: false,
                active: Vec::new(),
                installed_bytes: 0,
                entries: Vec::new(),
                templates: templates(),
                installing: Vec::new(),
                fonts: Vec::new(),
                emoji: emoji_view(store, &FontLibrary::default()),
            }
        }
    }
}

pub fn library(store: &Store) -> Result<LibraryView, InstallError> {
    let library = load_or_err(store)?;
    Ok(view_now(store, &library))
}

/// Worker boot: re-apply the saved pool.
pub fn adopt(store: &Store) {
    let Ok(library) = load_library(store) else {
        tracing::warn!("查询图字体设置损坏，跳过启动恢复");
        return;
    };
    if library.active.is_empty() && library.emoji.is_none() {
        return;
    }
    if !library.active.is_empty()
        && library
            .active
            .iter()
            .filter_map(|id| library.entries.iter().find(|entry| entry.id == *id))
            .all(|entry| entry_file(store, entry).is_none())
    {
        tracing::warn!("已勾选的查询图字体文件缺失，继续使用系统字体");
    }
    activate(store, &library);
}

pub async fn create_entry(
    store: &Store,
    body: CreateFontBody,
) -> Result<LibraryView, InstallError> {
    let _guard = APPLY.lock().await;
    let mut library = load_or_err(store)?;
    require_revision(&library, body.expected_revision)?;
    if library.entries.len() >= MAX_ENTRIES {
        return Err(InstallError::new(
            StatusCode::BAD_REQUEST,
            "card_font_quota",
            format!("字体条目最多 {MAX_ENTRIES} 个"),
        ));
    }
    let label = normalize_label(&body.label).map_err(|message| {
        InstallError::new(StatusCode::BAD_REQUEST, "card_font_label", message)
    })?;
    let source = if let Some(template_id) = body.from_template.as_deref() {
        let template = template_source(template_id).ok_or_else(|| {
            InstallError::new(
                StatusCode::BAD_REQUEST,
                "card_font_template",
                format!("未知的示例字体：{template_id}"),
            )
        })?;
        FontSource::Download {
            urls: template.urls.iter().map(|url| (*url).to_string()).collect(),
            expected_sha256: Some(template.sha256.to_string()),
        }
    } else if let Some(filename) = body.upload_filename.as_deref() {
        let filename = filename.trim();
        if filename.is_empty() {
            return Err(InstallError::new(
                StatusCode::BAD_REQUEST,
                "card_font_upload",
                "请提供上传文件名",
            ));
        }
        FontSource::Upload {
            filename: filename.to_string(),
        }
    } else {
        let urls = validate_download_urls(&body.urls).map_err(|message| {
            InstallError::new(StatusCode::BAD_REQUEST, "card_font_url", message)
        })?;
        FontSource::Download {
            urls,
            expected_sha256: body
                .expected_sha256
                .map(|sha| sha.trim().to_ascii_lowercase())
                .filter(|sha| !sha.is_empty()),
        }
    };
    let id = new_entry_id();
    library.entries.push(FontEntry {
        id,
        label,
        source,
        installed: None,
        last_error: None,
    });
    library.revision = library.revision.saturating_add(1);
    write_meta(store, &library).await?;
    Ok(view_now(store, &library))
}

pub async fn patch_entry(
    store: &Store,
    id: &str,
    body: PatchFontBody,
) -> Result<LibraryView, InstallError> {
    let _guard = APPLY.lock().await;
    let mut library = load_or_err(store)?;
    require_revision(&library, body.expected_revision)?;
    let entry = library
        .entries
        .iter_mut()
        .find(|entry| entry.id == id)
        .ok_or_else(|| InstallError::unknown(id))?;
    if let Some(label) = body.label.as_deref() {
        entry.label = normalize_label(label).map_err(|message| {
            InstallError::new(StatusCode::BAD_REQUEST, "card_font_label", message)
        })?;
    }
    if let Some(urls) = body.urls {
        let urls = validate_download_urls(&urls).map_err(|message| {
            InstallError::new(StatusCode::BAD_REQUEST, "card_font_url", message)
        })?;
        let expected = body
            .expected_sha256
            .map(|sha| sha.trim().to_ascii_lowercase())
            .filter(|sha| !sha.is_empty());
        // Source change keeps old installed asset until a successful reinstall.
        entry.source = FontSource::Download {
            urls,
            expected_sha256: expected,
        };
        entry.last_error = None;
    }
    library.revision = library.revision.saturating_add(1);
    write_meta(store, &library).await?;
    Ok(view_now(store, &library))
}

pub async fn install_entry(
    http: &reqwest::Client,
    store: &Store,
    id: &str,
    body: InstallFontBody,
) -> Result<LibraryView, InstallError> {
    let (urls, expected_sha256, already) = {
        let _guard = APPLY.lock().await;
        let library = load_or_err(store)?;
        require_revision(&library, body.expected_revision)?;
        let snapshot = library
            .entries
            .iter()
            .find(|entry| entry.id == id)
            .cloned()
            .ok_or_else(|| InstallError::unknown(id))?;
        if installing_set().contains(id) {
            return Err(InstallError::busy());
        }
        let FontSource::Download {
            urls,
            expected_sha256,
        } = snapshot.source.clone()
        else {
            return Err(InstallError::new(
                StatusCode::BAD_REQUEST,
                "card_font_upload",
                "上传字体请使用文件接口安装",
            ));
        };
        if urls.is_empty() {
            return Err(InstallError::new(
                StatusCode::BAD_REQUEST,
                "card_font_url",
                "这条字体还没有下载链接",
            ));
        }
        let already = entry_file(store, &snapshot).is_some()
            && !body.force
            && expected_sha256.as_ref().is_none_or(|expected| {
                snapshot
                    .installed
                    .as_ref()
                    .is_some_and(|installed| installed.sha256 == *expected)
            });
        if already {
            return Ok(view_now(store, &library));
        }
        mark_installing(id, true);
        (urls, expected_sha256, false)
    };
    let _ = already;
    let result = download_any(http, &urls, expected_sha256.as_deref(), Accept::Cjk).await;
    mark_installing(id, false);
    let _guard = APPLY.lock().await;
    let mut library = load_or_err(store)?;
    require_revision(&library, body.expected_revision)?;
    let expected_source = FontSource::Download {
        urls: urls.clone(),
        expected_sha256: expected_sha256.clone(),
    };
    {
        let entry = library
            .entries
            .iter()
            .find(|entry| entry.id == id)
            .ok_or_else(|| InstallError::unknown(id))?;
        if entry.source != expected_source {
            return Err(InstallError::new(
                StatusCode::CONFLICT,
                "card_font_revision",
                "字体来源已变更，请重新安装",
            ));
        }
    }
    match result {
        Ok(bytes) => {
            let replacing = library
                .entries
                .iter()
                .find(|entry| entry.id == id)
                .and_then(|entry| entry.installed.as_ref())
                .map(|installed| installed.bytes)
                .unwrap_or(0);
            ensure_capacity(&library, bytes.len() as u64, replacing)?;
            let sha = sha256_hex(&bytes);
            let asset = write_asset(store, &sha, &bytes).await?;
            let entry = library
                .entries
                .iter_mut()
                .find(|entry| entry.id == id)
                .ok_or_else(|| InstallError::unknown(id))?;
            entry.installed = Some(InstalledAsset {
                asset,
                sha256: sha,
                bytes: bytes.len() as u64,
                installed_at: now(),
            });
            entry.last_error = None;
            tracing::info!("查询图字体已安装：{}", entry.label);
        }
        Err(error) => {
            let entry = library
                .entries
                .iter_mut()
                .find(|entry| entry.id == id)
                .ok_or_else(|| InstallError::unknown(id))?;
            entry.last_error = Some(error.message.clone());
            library.revision = library.revision.saturating_add(1);
            write_meta(store, &library).await?;
            return Err(error);
        }
    }
    library.revision = library.revision.saturating_add(1);
    write_meta(store, &library).await?;
    activate(store, &library);
    Ok(view_now(store, &library))
}

pub async fn upload_file(
    store: &Store,
    id: &str,
    expected_revision: u64,
    filename: &str,
    bytes: &[u8],
) -> Result<LibraryView, InstallError> {
    let _guard = APPLY.lock().await;
    if bytes.is_empty() || bytes.len() > MAX_BYTES {
        return Err(InstallError::new(
            StatusCode::BAD_REQUEST,
            "card_font_upload",
            "字体文件为空或超过 40MiB",
        ));
    }
    if !Accept::Cjk.ok(bytes) {
        return Err(InstallError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "card_font_invalid",
            Accept::Cjk.invalid_message(),
        ));
    }
    let mut library = load_or_err(store)?;
    require_revision(&library, expected_revision)?;
    if library.entries.iter().all(|entry| entry.id != id) {
        return Err(InstallError::unknown(id));
    }
    let filename = filename.trim();
    if filename.is_empty() {
        return Err(InstallError::new(
            StatusCode::BAD_REQUEST,
            "card_font_upload",
            "请提供上传文件名",
        ));
    }
    let replacing = library
        .entries
        .iter()
        .find(|entry| entry.id == id)
        .and_then(|entry| entry.installed.as_ref())
        .map(|installed| installed.bytes)
        .unwrap_or(0);
    ensure_capacity(&library, bytes.len() as u64, replacing)?;
    let sha = sha256_hex(bytes);
    mark_installing(id, true);
    let asset = write_asset(store, &sha, bytes).await;
    mark_installing(id, false);
    let asset = asset?;
    let label;
    {
        let entry = library
            .entries
            .iter_mut()
            .find(|entry| entry.id == id)
            .ok_or_else(|| InstallError::unknown(id))?;
        entry.source = FontSource::Upload {
            filename: filename.to_string(),
        };
        entry.installed = Some(InstalledAsset {
            asset,
            sha256: sha,
            bytes: bytes.len() as u64,
            installed_at: now(),
        });
        entry.last_error = None;
        label = entry.label.clone();
    }
    library.revision = library.revision.saturating_add(1);
    write_meta(store, &library).await?;
    activate(store, &library);
    tracing::info!("查询图字体已上传：{label}");
    Ok(view_now(store, &library))
}

pub async fn select_fonts(
    http: &reqwest::Client,
    store: &Store,
    body: SelectFontsBody,
) -> Result<LibraryView, InstallError> {
    let _guard = APPLY.lock().await;
    let mut library = load_or_err(store)?;
    require_revision(&library, body.expected_revision)?;
    let mut active = Vec::new();
    for id in &body.active {
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        let entry = library
            .entries
            .iter()
            .find(|entry| entry.id == id)
            .ok_or_else(|| InstallError::unknown(id))?;
        if entry_file(store, entry).is_none() {
            return Err(InstallError::new(
                StatusCode::BAD_REQUEST,
                "card_font_missing",
                format!("字体未安装：{}", entry.label),
            ));
        }
        if !active.iter().any(|existing: &String| existing == id) {
            active.push(id.to_string());
        }
    }
    if active.is_empty() && !super::super::qq::card::available() {
        return Err(InstallError::new(
            StatusCode::BAD_REQUEST,
            "card_font_required",
            "服务器没有CJK字体，请至少启用一个已安装字体",
        ));
    }
    library.active = active;
    match body.emoji {
        Some(true) => {
            ensure_emoji(http, store).await?;
            library.emoji = Some(EMOJI_SOURCE.id.to_string());
        }
        Some(false) => library.emoji = None,
        None => {}
    }
    library.revision = library.revision.saturating_add(1);
    write_meta(store, &library).await?;
    activate(store, &library);
    Ok(view_now(store, &library))
}

async fn ensure_emoji(http: &reqwest::Client, store: &Store) -> Result<(), InstallError> {
    let path = legacy_font_path(store, EMOJI_SOURCE.id);
    if path.is_file() {
        return Ok(());
    }
    let urls: Vec<String> = EMOJI_SOURCE
        .urls
        .iter()
        .map(|url| (*url).to_string())
        .collect();
    let bytes = download_any(http, &urls, Some(EMOJI_SOURCE.sha256), Accept::Emoji).await?;
    let _ = write_legacy_named(store, EMOJI_SOURCE.id, &bytes).await?;
    Ok(())
}

pub async fn delete_entry(
    store: &Store,
    id: &str,
    expected_revision: u64,
) -> Result<LibraryView, InstallError> {
    let _guard = APPLY.lock().await;
    let mut library = load_or_err(store)?;
    require_revision(&library, expected_revision)?;
    let Some(index) = library.entries.iter().position(|entry| entry.id == id) else {
        return Err(InstallError::unknown(id));
    };
    let removed = library.entries.remove(index);
    library.active.retain(|active| active != id);
    library.revision = library.revision.saturating_add(1);
    write_meta(store, &library).await?;
    // Cleanup unreferenced asset only.
    if let Some(installed) = removed.installed {
        let still_used = library.entries.iter().any(|entry| {
            entry
                .installed
                .as_ref()
                .is_some_and(|other| other.asset == installed.asset)
        });
        if !still_used {
            let path = asset_path(store, &installed.asset);
            let _ = std::fs::remove_file(path);
        }
    }
    activate(store, &library);
    Ok(view_now(store, &library))
}

/// Preview PNG for an installed entry. Does not change the active pool.
pub fn preview_png(store: &Store, id: &str) -> Result<Vec<u8>, InstallError> {
    let library = load_or_err(store)?;
    let entry = library
        .entries
        .iter()
        .find(|entry| entry.id == id)
        .ok_or_else(|| InstallError::unknown(id))?;
    let path = entry_file(store, entry).ok_or_else(|| {
        InstallError::new(
            StatusCode::BAD_REQUEST,
            "card_font_missing",
            "字体尚未安装，无法预览",
        )
    })?;
    let data = super::super::qq::card::CardData {
        live: vec![super::super::qq::card::CardEntry {
            title: "预览直播中".into(),
            channel_name: format!("{} · 0123", entry.label),
            viewers: Some(42),
            avatar: None,
            thumbnail: None,
            on_air: true,
            elapsed: Some("1:23:45".into()),
            scheduled: None,
            is_premiere: false,
        }],
        upcoming: vec![super::super::qq::card::CardEntry {
            title: "预览预告".into(),
            channel_name: "频道名ゆA1".into(),
            viewers: None,
            avatar: None,
            thumbnail: None,
            on_air: false,
            elapsed: None,
            scheduled: Some("明天 20:00".into()),
            is_premiere: false,
        }],
    };
    super::super::qq::card::render_with_font(&path, &data).ok_or_else(|| {
        InstallError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "card_font_preview",
            "无法用该字体画出预览卡",
        )
    })
}

/// Legacy PUT `/api/notify/fonts` — maps onto v2 entries without wiping the library.
pub async fn apply(
    http: &reqwest::Client,
    store: &Store,
    update: FontsUpdate,
) -> Result<CardFontStatus, InstallError> {
    let _guard = APPLY.lock().await;
    let mut library = load_or_err(store)?;
    let custom_url = update
        .custom_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty());
    let mut active = Vec::new();
    for raw in &update.active {
        let id = raw.trim();
        if id.is_empty() {
            continue;
        }
        if id == "custom" {
            ensure_legacy_custom(http, store, &mut library, custom_url).await?;
            if !active.iter().any(|existing: &String| existing == "custom") {
                active.push("custom".to_string());
            }
            continue;
        }
        if let Some(template) = template_source(id) {
            ensure_legacy_catalog(http, store, &mut library, template).await?;
            if !active.iter().any(|existing: &String| existing == id) {
                active.push(id.to_string());
            }
            continue;
        }
        // Already a v2 entry id.
        if library.entries.iter().any(|entry| entry.id == id) {
            if !active.iter().any(|existing: &String| existing == id) {
                active.push(id.to_string());
            }
            continue;
        }
        return Err(InstallError::unknown(id));
    }
    if active.is_empty() && !super::super::qq::card::available() {
        return Err(InstallError::new(
            StatusCode::BAD_REQUEST,
            "card_font_required",
            "服务器没有CJK字体，请勾选至少一个字体并下载",
        ));
    }
    library.active = active;
    match update.emoji {
        Some(true) => {
            ensure_emoji(http, store).await?;
            library.emoji = Some(EMOJI_SOURCE.id.to_string());
        }
        Some(false) => library.emoji = None,
        None => {}
    }
    library.revision = library.revision.saturating_add(1);
    write_meta(store, &library).await?;
    activate(store, &library);
    Ok(status_now(store, &library))
}

async fn ensure_legacy_catalog(
    http: &reqwest::Client,
    store: &Store,
    library: &mut FontLibrary,
    source: &super::download::Source,
) -> Result<(), InstallError> {
    if let Some(entry) = library.entries.iter().find(|entry| entry.id == source.id) {
        if entry_file(store, entry).is_some() {
            return Ok(());
        }
    } else {
        library.entries.push(FontEntry {
            id: source.id.to_string(),
            label: source.label.to_string(),
            source: FontSource::Download {
                urls: source.urls.iter().map(|url| (*url).to_string()).collect(),
                expected_sha256: Some(source.sha256.to_string()),
            },
            installed: None,
            last_error: None,
        });
    }
    let path = legacy_font_path(store, source.id);
    if path.is_file() {
        if let Some(entry) = library
            .entries
            .iter_mut()
            .find(|entry| entry.id == source.id)
        {
            entry.installed = Some(InstalledAsset {
                asset: format!("{}.ttf", source.id),
                sha256: source.sha256.to_string(),
                bytes: std::fs::metadata(&path)
                    .map(|m| m.len())
                    .unwrap_or(source.size),
                installed_at: now(),
            });
        }
        return Ok(());
    }
    let urls: Vec<String> = source.urls.iter().map(|url| (*url).to_string()).collect();
    let bytes = download_any(http, &urls, Some(source.sha256), Accept::Cjk).await?;
    let asset = write_legacy_named(store, source.id, &bytes).await?;
    if let Some(entry) = library
        .entries
        .iter_mut()
        .find(|entry| entry.id == source.id)
    {
        entry.installed = Some(InstalledAsset {
            asset,
            sha256: source.sha256.to_string(),
            bytes: bytes.len() as u64,
            installed_at: now(),
        });
        entry.last_error = None;
    }
    tracing::info!("查询图字体已安装：{}", source.label);
    Ok(())
}

async fn ensure_legacy_custom(
    http: &reqwest::Client,
    store: &Store,
    library: &mut FontLibrary,
    custom_url: Option<&str>,
) -> Result<(), InstallError> {
    if !library.entries.iter().any(|entry| entry.id == "custom") {
        library.entries.push(FontEntry {
            id: "custom".to_string(),
            label: "自定义字体".to_string(),
            source: FontSource::Download {
                urls: custom_url
                    .map(|url| vec![url.to_string()])
                    .unwrap_or_default(),
                expected_sha256: None,
            },
            installed: None,
            last_error: None,
        });
    }
    let entry = library
        .entries
        .iter_mut()
        .find(|entry| entry.id == "custom")
        .expect("custom entry");
    if let Some(url) = custom_url {
        if !super::download::custom_url_ok(url) {
            return Err(InstallError::new(
                StatusCode::BAD_REQUEST,
                "card_font_url",
                "请填写可公开下载的 https 字体直链",
            ));
        }
        entry.source = FontSource::Download {
            urls: vec![url.to_string()],
            expected_sha256: None,
        };
    }
    let FontSource::Download { urls, .. } = entry.source.clone() else {
        return Err(InstallError::new(
            StatusCode::BAD_REQUEST,
            "card_font_url",
            "自定义字体需要下载链接",
        ));
    };
    if urls.is_empty() {
        return Err(InstallError::new(
            StatusCode::BAD_REQUEST,
            "card_font_url",
            "首次启用自定义字体需要填写字体直链",
        ));
    }
    let path = legacy_font_path(store, "custom");
    let same_url = entry.installed.as_ref().is_some_and(|_| path.is_file())
        && matches!(&entry.source, FontSource::Download { urls: u, .. } if u == &urls);
    if same_url && path.is_file() {
        if entry.installed.is_none() {
            entry.installed = Some(InstalledAsset {
                asset: "custom.ttf".to_string(),
                sha256: String::new(),
                bytes: std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0),
                installed_at: now(),
            });
        }
        return Ok(());
    }
    let bytes = download_any(http, &urls, None, Accept::Cjk).await?;
    let asset = write_legacy_named(store, "custom", &bytes).await?;
    entry.installed = Some(InstalledAsset {
        asset,
        sha256: sha256_hex(&bytes),
        bytes: bytes.len() as u64,
        installed_at: now(),
    });
    entry.last_error = None;
    tracing::info!("查询图字体已安装：{}", entry.label);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;

    #[tokio::test]
    async fn rename_does_not_require_urls_and_keeps_id() {
        let store = TestStore::new("font-rename");
        let created = create_entry(
            &store.1,
            CreateFontBody {
                expected_revision: 0,
                label: "圆体（直播专用）".into(),
                urls: vec!["https://example.com/a.ttf".into()],
                expected_sha256: None,
                from_template: None,
                upload_filename: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(created.entries.len(), 1);
        let id = created.entries[0].id.clone();
        let patched = patch_entry(
            &store.1,
            &id,
            PatchFontBody {
                expected_revision: created.revision,
                label: Some("圆体（改名）".into()),
                urls: None,
                expected_sha256: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(patched.entries[0].id, id);
        assert_eq!(patched.entries[0].label, "圆体（改名）");
        match &patched.entries[0].source {
            FontSource::Download { urls, .. } => {
                assert_eq!(urls, &["https://example.com/a.ttf".to_string()]);
            }
            _ => panic!("download source"),
        }
    }

    #[tokio::test]
    async fn two_custom_entries_can_coexist() {
        let store = TestStore::new("font-two");
        let a = create_entry(
            &store.1,
            CreateFontBody {
                expected_revision: 0,
                label: "甲".into(),
                urls: vec!["https://example.com/a.ttf".into()],
                expected_sha256: None,
                from_template: None,
                upload_filename: None,
            },
        )
        .await
        .unwrap();
        let b = create_entry(
            &store.1,
            CreateFontBody {
                expected_revision: a.revision,
                label: "乙".into(),
                urls: vec!["https://example.com/b.ttf".into()],
                expected_sha256: None,
                from_template: None,
                upload_filename: None,
            },
        )
        .await
        .unwrap();
        assert_eq!(b.entries.len(), 2);
        let labels: Vec<_> = b.entries.iter().map(|e| e.label.as_str()).collect();
        assert!(labels.contains(&"甲"));
        assert!(labels.contains(&"乙"));
    }

    #[tokio::test]
    async fn template_fill_does_not_auto_activate() {
        let store = TestStore::new("font-template");
        let view = create_entry(
            &store.1,
            CreateFontBody {
                expected_revision: 0,
                label: "霞鹜文楷".into(),
                urls: vec![],
                expected_sha256: None,
                from_template: Some("wenkai".into()),
                upload_filename: None,
            },
        )
        .await
        .unwrap();
        assert!(view.active.is_empty());
        assert_eq!(view.entries.len(), 1);
        assert!(view.templates.iter().any(|t| t.id == "wenkai"));
    }

    #[test]
    fn fresh_status_has_templates_not_main_list() {
        let store = TestStore::new("font-fresh");
        let view = status_lossy(&store.1);
        assert!(view.entries.is_empty());
        assert!(view.fonts.is_empty());
        assert_eq!(view.templates.len(), 5);
        assert_eq!(view.emoji.id, "openmoji");
    }

    #[test]
    fn stale_revision_conflicts() {
        let store = TestStore::new("font-rev");
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let created = create_entry(
                &store.1,
                CreateFontBody {
                    expected_revision: 0,
                    label: "甲".into(),
                    urls: vec!["https://example.com/a.ttf".into()],
                    expected_sha256: None,
                    from_template: None,
                    upload_filename: None,
                },
            )
            .await
            .unwrap();
            let err = patch_entry(
                &store.1,
                &created.entries[0].id,
                PatchFontBody {
                    expected_revision: 0,
                    label: Some("乙".into()),
                    urls: None,
                    expected_sha256: None,
                },
            )
            .await
            .unwrap_err();
            assert_eq!(err.code, "card_font_revision");
        });
    }
}
