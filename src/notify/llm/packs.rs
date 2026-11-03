//! Local curated knowledge packs under `{data_dir}/knowledge-packs/`.
//!
//! Admin-facing import reuses [`super::knowledge::upload_with_meta`] so pack
//! files land in the same FTS store as panel uploads. Bodies never appear in
//! list/API/SSE responses; openids never appear either.

use std::fs;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::storage::Store;

use super::knowledge::{self, Scope, MAX_DOC_BYTES};

const PACKS_DIR: &str = "knowledge-packs";
const MANIFEST: &str = "manifest.json";

/// Absolute packs root: `{store.data_dir()}/knowledge-packs/`.
pub fn packs_root(store: &Store) -> PathBuf {
    store.data_dir().join(PACKS_DIR)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackFile {
    pub path: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub bytes: u64,
    #[serde(default)]
    pub uploadable: bool,
    #[serde(default)]
    pub priority: u32,
    #[serde(default)]
    pub suggested_scope: Option<String>,
    #[serde(default)]
    pub content_sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackManifest {
    #[serde(default)]
    pub id: String,
    /// VSPO-era field; normalised to [`PackManifest::id`] when `id` is empty.
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub suggested_scope: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub attribution: String,
    #[serde(default)]
    pub content_sha256: String,
    #[serde(default)]
    pub max_upload_bytes: u64,
    #[serde(default)]
    pub files: Vec<PackFile>,
}

impl PackManifest {
    /// Fill defaults so today's VSPO manifest (name-only, no version) loads.
    pub fn normalize(mut self, dir_name: &str) -> Self {
        if self.id.trim().is_empty() {
            self.id = if !self.name.trim().is_empty() {
                self.name.trim().to_string()
            } else {
                dir_name.to_string()
            };
        }
        if self.title.trim().is_empty() {
            self.title = self.id.clone();
        }
        if self.version.trim().is_empty() {
            self.version = "0".to_string();
        }
        if self.suggested_scope.trim().is_empty() {
            self.suggested_scope = "all_assistant_groups".to_string();
        }
        if self.max_upload_bytes == 0 {
            self.max_upload_bytes = MAX_DOC_BYTES as u64;
        }
        for file in &mut self.files {
            if file.title.trim().is_empty() {
                file.title = file.path.clone();
            }
        }
        self
    }

    pub fn attribution_line(&self) -> String {
        let license = self.license.trim();
        let attribution = self.attribution.trim();
        match (license.is_empty(), attribution.is_empty()) {
            (true, true) => String::new(),
            (false, true) => license.to_string(),
            (true, false) => attribution.to_string(),
            (false, false) => format!("{license}; {attribution}"),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PackSummary {
    pub id: String,
    pub title: String,
    pub version: String,
    pub description: String,
    pub tags: Vec<String>,
    pub suggested_scope: String,
    pub attribution: String,
    pub file_count: usize,
    pub uploadable_count: usize,
    pub files: Vec<PackFileView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PackFileView {
    pub path: String,
    pub title: String,
    pub bytes: u64,
    pub uploadable: bool,
    pub priority: u32,
    pub suggested_scope: String,
    /// Why the panel should grey this row out (empty when importable).
    pub skip_reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportItem {
    pub path: String,
    pub ok: bool,
    pub doc_id: Option<String>,
    pub bytes: u64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportResult {
    pub pack_id: String,
    pub pack_version: String,
    pub imported: Vec<ImportItem>,
    pub skipped: Vec<ImportItem>,
}

#[derive(Debug)]
pub enum Error {
    Io(String),
    BadManifest(String),
    MissingPack,
    BadPath,
    Network(String),
    Conflict(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "{msg}"),
            Self::BadManifest(msg) => write!(f, "manifest 无效：{msg}"),
            Self::MissingPack => write!(f, "没有这个知识包"),
            Self::BadPath => write!(f, "路径不合法"),
            Self::Network(msg) => write!(f, "{msg}"),
            Self::Conflict(msg) => write!(f, "{msg}"),
        }
    }
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Io(_) => "packs_io",
            Self::BadManifest(_) => "packs_bad_manifest",
            Self::MissingPack => "packs_missing",
            Self::BadPath => "packs_bad_path",
            Self::Network(_) => "packs_network",
            Self::Conflict(_) => "packs_conflict",
        }
    }
}

/// Scan `{data_dir}/knowledge-packs/*/manifest.json`. Bad manifests are skipped
/// with a warn log event; they do not fail the whole list.
pub fn list_packs(store: &Store) -> (Vec<PackSummary>, usize) {
    let root = packs_root(store);
    let mut packs = Vec::new();
    let mut errors = 0usize;
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            tracing::info!(pack_count = 0usize, errors = 0usize, "packs.scan");
            return (packs, 0);
        }
        Err(error) => {
            tracing::warn!(error = %error, "packs.scan");
            return (packs, 1);
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let dir_name = entry.file_name().to_string_lossy().to_string();
        match load_manifest(&path, &dir_name) {
            Ok(manifest) => packs.push(summary_from_manifest(&path, manifest)),
            Err(error) => {
                errors += 1;
                tracing::warn!(pack = %dir_name, error = %error, "packs.scan");
            }
        }
    }
    packs.sort_by(|a, b| a.id.cmp(&b.id));
    tracing::info!(pack_count = packs.len(), errors, "packs.scan");
    (packs, errors)
}

fn load_manifest(dir: &Path, dir_name: &str) -> Result<PackManifest, Error> {
    let raw = fs::read_to_string(dir.join(MANIFEST)).map_err(|e| Error::Io(e.to_string()))?;
    let parsed: PackManifest =
        serde_json::from_str(&raw).map_err(|e| Error::BadManifest(e.to_string()))?;
    Ok(parsed.normalize(dir_name))
}

fn summary_from_manifest(dir: &Path, manifest: PackManifest) -> PackSummary {
    let files: Vec<PackFileView> = manifest
        .files
        .iter()
        .map(|file| {
            let on_disk = dir.join(&file.path);
            let disk_bytes = fs::metadata(&on_disk)
                .map(|m| m.len())
                .unwrap_or(file.bytes);
            let skip_reason = skip_reason(file, disk_bytes);
            PackFileView {
                path: file.path.clone(),
                title: file.title.clone(),
                bytes: disk_bytes,
                uploadable: file.uploadable,
                priority: file.priority,
                suggested_scope: file
                    .suggested_scope
                    .clone()
                    .unwrap_or_else(|| manifest.suggested_scope.clone()),
                skip_reason,
            }
        })
        .collect();
    let uploadable_count = files.iter().filter(|f| f.skip_reason.is_empty()).count();
    let attribution = manifest.attribution_line();
    PackSummary {
        id: manifest.id,
        title: manifest.title,
        version: manifest.version,
        description: manifest.description,
        tags: manifest.tags,
        suggested_scope: manifest.suggested_scope,
        attribution,
        file_count: files.len(),
        uploadable_count,
        files,
    }
}

fn skip_reason(file: &PackFile, bytes: u64) -> String {
    if !file.uploadable {
        return "非 uploadable".to_string();
    }
    let lower = file.path.to_ascii_lowercase();
    if !(lower.ends_with(".md") || lower.ends_with(".txt")) {
        return "只收 .md 或 .txt".to_string();
    }
    if bytes > MAX_DOC_BYTES as u64 {
        return format!("超过 512 KiB（{bytes} 字节）");
    }
    if bytes == 0 {
        return "文件为空或不存在".to_string();
    }
    String::new()
}

/// Refuse `..` and absolute paths so import cannot escape the pack directory.
fn safe_rel_path(raw: &str) -> Result<PathBuf, Error> {
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(Error::BadPath);
    }
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            _ => return Err(Error::BadPath),
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(Error::BadPath);
    }
    Ok(clean)
}

/// Import selected uploadable files from a local pack into knowledge FTS.
pub fn import_paths(
    store: &Store,
    pack_id: &str,
    paths: &[String],
    scope: Scope,
) -> Result<ImportResult, Error> {
    let pack_id = pack_id.trim();
    if pack_id.is_empty() || pack_id.contains('/') || pack_id.contains('\\') {
        return Err(Error::BadPath);
    }
    let dir = packs_root(store).join(pack_id);
    if !dir.is_dir() {
        // Also accept directory whose manifest id differs from folder name.
        let root = packs_root(store);
        let mut found = None;
        if let Ok(entries) = fs::read_dir(&root) {
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                if let Ok(manifest) = load_manifest(&path, &name) {
                    if manifest.id == pack_id {
                        found = Some((path, manifest));
                        break;
                    }
                }
            }
        }
        let Some((dir, manifest)) = found else {
            return Err(Error::MissingPack);
        };
        return import_from_dir(store, &dir, &manifest, paths, scope);
    }
    let dir_name = dir
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| pack_id.to_string());
    let manifest = load_manifest(&dir, &dir_name)?;
    import_from_dir(store, &dir, &manifest, paths, scope)
}

fn import_from_dir(
    store: &Store,
    dir: &Path,
    manifest: &PackManifest,
    paths: &[String],
    scope: Scope,
) -> Result<ImportResult, Error> {
    let by_path: std::collections::HashMap<&str, &PackFile> = manifest
        .files
        .iter()
        .map(|f| (f.path.as_str(), f))
        .collect();
    let mut imported = Vec::new();
    let mut skipped = Vec::new();
    for raw in paths {
        let rel = match safe_rel_path(raw) {
            Ok(p) => p,
            Err(_) => {
                let item = ImportItem {
                    path: raw.clone(),
                    ok: false,
                    doc_id: None,
                    bytes: 0,
                    reason: "路径不合法".into(),
                };
                tracing::info!(
                    pack_id = %manifest.id,
                    path = %raw,
                    reason = %item.reason,
                    "packs.import_skip"
                );
                skipped.push(item);
                continue;
            }
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let file = by_path.get(rel_str.as_str()).copied();
        let on_disk = dir.join(&rel);
        let meta_bytes = fs::metadata(&on_disk).map(|m| m.len()).unwrap_or(0);
        let reason = match file {
            Some(f) => skip_reason(f, meta_bytes),
            None => {
                // Allow importing a path listed by the admin even if not in
                // manifest, as long as extension and size pass.
                let stub = PackFile {
                    path: rel_str.clone(),
                    title: rel_str.clone(),
                    bytes: meta_bytes,
                    uploadable: true,
                    priority: 0,
                    suggested_scope: None,
                    content_sha256: String::new(),
                };
                skip_reason(&stub, meta_bytes)
            }
        };
        if !reason.is_empty() {
            let item = ImportItem {
                path: rel_str.clone(),
                ok: false,
                doc_id: None,
                bytes: meta_bytes,
                reason: reason.clone(),
            };
            tracing::info!(
                pack_id = %manifest.id,
                path = %rel_str,
                reason = %reason,
                "packs.import_skip"
            );
            skipped.push(item);
            continue;
        }
        let body = match fs::read(&on_disk) {
            Ok(bytes) => bytes,
            Err(error) => {
                let item = ImportItem {
                    path: rel_str.clone(),
                    ok: false,
                    doc_id: None,
                    bytes: 0,
                    reason: error.to_string(),
                };
                tracing::info!(
                    pack_id = %manifest.id,
                    path = %rel_str,
                    reason = %item.reason,
                    "packs.import_skip"
                );
                skipped.push(item);
                continue;
            }
        };
        let title = file
            .map(|f| f.title.as_str())
            .filter(|t| !t.is_empty())
            .unwrap_or(rel_str.as_str());
        let filename = rel
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("pack.md");
        match knowledge::upload_with_meta(
            store,
            filename,
            title,
            &body,
            scope.clone(),
            knowledge::PackMeta {
                source_pack: manifest.id.clone(),
                source_path: rel_str.clone(),
                pack_version: manifest.version.clone(),
            },
        ) {
            Ok(doc) => {
                tracing::info!(
                    pack_id = %manifest.id,
                    path = %rel_str,
                    doc_id = %doc.id,
                    bytes = doc.bytes,
                    scope = %doc.scope.summary(),
                    "packs.import_ok"
                );
                imported.push(ImportItem {
                    path: rel_str,
                    ok: true,
                    doc_id: Some(doc.id),
                    bytes: doc.bytes,
                    reason: String::new(),
                });
            }
            Err(error) => {
                let item = ImportItem {
                    path: rel_str.clone(),
                    ok: false,
                    doc_id: None,
                    bytes: body.len() as u64,
                    reason: error.to_string(),
                };
                tracing::info!(
                    pack_id = %manifest.id,
                    path = %rel_str,
                    reason = %item.reason,
                    "packs.import_skip"
                );
                skipped.push(item);
            }
        }
    }
    Ok(ImportResult {
        pack_id: manifest.id.clone(),
        pack_version: manifest.version.clone(),
        imported,
        skipped,
    })
}

pub fn pack_json(pack: &PackSummary) -> serde_json::Value {
    json!({
        "id": pack.id,
        "title": pack.title,
        "version": pack.version,
        "description": pack.description,
        "tags": pack.tags,
        "suggested_scope": pack.suggested_scope,
        "attribution": pack.attribution,
        "file_count": pack.file_count,
        "uploadable_count": pack.uploadable_count,
        "files": pack.files.iter().map(|f| json!({
            "path": f.path,
            "title": f.title,
            "bytes": f.bytes,
            "uploadable": f.uploadable,
            "priority": f.priority,
            "suggested_scope": f.suggested_scope,
            "skip_reason": f.skip_reason,
        })).collect::<Vec<_>>(),
    })
}

/// Max ZIP for pack install (disk only; not FTS).
pub const MAX_PACK_ARCHIVE_BYTES: usize = 32 * 1024 * 1024;

fn sanitize_pack_id(raw: &str) -> Result<String, Error> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(Error::BadPath);
    }
    let mut id = String::new();
    for ch in trimmed.chars() {
        if ch.is_ascii_alphanumeric() || "-_.".contains(ch) {
            id.push(ch);
        } else if (ch.is_whitespace() || ch == '/' || ch == '\\') && !id.ends_with('-') {
            id.push('-');
        }
        // drop other unicode — directory names stay ASCII-safe
    }
    while id.ends_with('-') {
        id.pop();
    }
    if id.is_empty() || id == "." || id == ".." {
        id = format!("pack-{}", crate::storage::now());
    }
    if id.len() > 128 {
        id.truncate(128);
    }
    Ok(id)
}

fn unique_dir_id(root: &Path, desired: &str) -> Result<String, Error> {
    let base = sanitize_pack_id(desired)?;
    if !root.join(&base).exists() {
        return Ok(base);
    }
    for n in 2..1000 {
        let candidate = format!("{base}-{n}");
        if !root.join(&candidate).exists() {
            return Ok(candidate);
        }
    }
    Err(Error::Conflict("无法分配知识包目录名".into()))
}

/// Extract a knowledge-pack ZIP into `{data_dir}/knowledge-packs/<id>/`.
/// Does **not** import into FTS (安装 ≠ 启用).
///
/// Conflict default: new directory suffix (never silent overwrite). Pass
/// `overwrite=true` only after Owner confirms replacing an existing id.
pub fn install_zip(
    store: &Store,
    bytes: &[u8],
    overwrite: bool,
) -> Result<PackSummary, Error> {
    if bytes.len() > MAX_PACK_ARCHIVE_BYTES {
        return Err(Error::BadManifest("知识包 ZIP 超过 32 MiB".into()));
    }
    use std::io::{Cursor, Read};
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|_| Error::BadManifest("无法打开知识包 ZIP".into()))?;
    if archive.is_empty() {
        return Err(Error::BadManifest("知识包 ZIP 为空".into()));
    }

    // Find manifest.json (possibly under one top-level folder).
    let mut manifest_idx = None;
    let mut manifest_prefix = String::new();
    for i in 0..archive.len() {
        let file = archive.by_index(i).map_err(|e| Error::Io(e.to_string()))?;
        let name = file.name().replace('\\', "/");
        if name.ends_with('/') {
            continue;
        }
        let trimmed = name.trim_start_matches('/');
        if trimmed == MANIFEST {
            manifest_idx = Some(i);
            manifest_prefix.clear();
            break;
        }
        if let Some((prefix, rest)) = trimmed.split_once('/') {
            if rest == MANIFEST && !prefix.is_empty() && !prefix.contains("..") {
                manifest_idx = Some(i);
                manifest_prefix = format!("{prefix}/");
                // Prefer shallowest; keep first.
                break;
            }
        }
    }
    let Some(manifest_idx) = manifest_idx else {
        return Err(Error::BadManifest("ZIP 内缺少 manifest.json".into()));
    };
    let manifest_bytes = {
        let mut file = archive
            .by_index(manifest_idx)
            .map_err(|e| Error::Io(e.to_string()))?;
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)
            .map_err(|e| Error::Io(e.to_string()))?;
        buf
    };
    let parsed: PackManifest = serde_json::from_slice(&manifest_bytes)
        .map_err(|e| Error::BadManifest(e.to_string()))?;
    let desired = if !parsed.id.trim().is_empty() {
        parsed.id.trim().to_string()
    } else if !parsed.name.trim().is_empty() {
        parsed.name.trim().to_string()
    } else if !manifest_prefix.is_empty() {
        manifest_prefix.trim_end_matches('/').to_string()
    } else {
        "pack".into()
    };

    let root = packs_root(store);
    fs::create_dir_all(&root).map_err(|e| Error::Io(e.to_string()))?;
    let dir_id = if overwrite {
        let id = sanitize_pack_id(&desired)?;
        let target = root.join(&id);
        if target.exists() {
            fs::remove_dir_all(&target).map_err(|e| Error::Io(e.to_string()))?;
        }
        id
    } else {
        unique_dir_id(&root, &desired)?
    };
    let target = root.join(&dir_id);
    fs::create_dir_all(&target).map_err(|e| Error::Io(e.to_string()))?;

    // Re-open archive after reading manifest (indices still valid on Cursor).
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|_| Error::BadManifest("无法打开知识包 ZIP".into()))?;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i).map_err(|e| Error::Io(e.to_string()))?;
        let name = file.name().replace('\\', "/");
        if name.ends_with('/') {
            continue;
        }
        let trimmed = name.trim_start_matches('/');
        let rel = if !manifest_prefix.is_empty() {
            match trimmed.strip_prefix(&manifest_prefix) {
                Some(rest) if !rest.is_empty() => rest,
                _ => continue, // skip sibling trees
            }
        } else {
            trimmed
        };
        let rel_path = safe_rel_path(rel)?;
        let out = target.join(&rel_path);
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).map_err(|e| Error::Io(e.to_string()))?;
        }
        let mut buf = Vec::new();
        file.read_to_end(&mut buf)
            .map_err(|e| Error::Io(e.to_string()))?;
        if buf.len() > MAX_PACK_ARCHIVE_BYTES {
            let _ = fs::remove_dir_all(&target);
            return Err(Error::BadManifest("知识包内文件过大".into()));
        }
        fs::write(&out, &buf).map_err(|e| Error::Io(e.to_string()))?;
    }

    // Ensure manifest id matches directory for stable list/import.
    let mut manifest = load_manifest(&target, &dir_id)?;
    if manifest.id != dir_id {
        manifest.id = dir_id.clone();
        let encoded = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| Error::BadManifest(e.to_string()))?;
        fs::write(target.join(MANIFEST), encoded).map_err(|e| Error::Io(e.to_string()))?;
    }
    tracing::info!(pack_id = %dir_id, overwrite, "packs.install_ok");
    Ok(summary_from_manifest(&target, manifest))
}

/// Download a HTTPS ZIP URL and install to disk only (no FTS).
pub async fn install_url(store: &Store, url: &str, overwrite: bool) -> Result<PackSummary, Error> {
    let parsed = reqwest::Url::parse(url).map_err(|_| Error::BadPath)?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(Error::BadPath);
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::limited(3))
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(120))
        .user_agent("bilistream-knowledge-packs")
        .build()
        .map_err(|_| Error::Network("下载连接未建立".into()))?;
    let response = client.get(parsed).send().await.map_err(|error| {
        Error::Network(if error.is_timeout() {
            "下载超时，请重试".into()
        } else {
            "无法连接知识包地址，请重试".into()
        })
    })?;
    if !response.status().is_success() {
        return Err(Error::Network(format!(
            "资源失效（HTTP {}），无法安装",
            response.status().as_u16()
        )));
    }
    let bytes = crate::plugins::http::response_bytes_limited(response, MAX_PACK_ARCHIVE_BYTES)
        .await
        .map_err(|_| Error::Network("下载未完成或超过容量上限".into()))?;
    install_zip(store, &bytes, overwrite)
}

/// Public community index is **null** (Foreman lock). Honest empty meta.
pub fn community_index_view() -> serde_json::Value {
    let refreshed_at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    json!({
        "packs": [],
        "meta": {
            "sources": [{
                "id": "operator-docs-public",
                "label": "暂无公开索引",
                "url_host": "",
                "pack_count": 0,
                "refreshed_at": refreshed_at,
                "ok": true,
            }],
            "total": 0,
            "public_index": serde_json::Value::Null,
            "note_zh": "暂无公开索引 · 请用 ZIP 或 HTTPS 网址安装到本机",
        }
    })
}

pub fn list_view(store: &Store) -> serde_json::Value {
    let (packs, errors) = list_packs(store);
    json!({
        "packs": packs.iter().map(pack_json).collect::<Vec<_>>(),
        "errors": errors,
    })
}

/// Parse a VSPO-compatible manifest from bytes (tests + future remote index).
#[cfg(test)]
pub fn parse_manifest_bytes(raw: &[u8], dir_name: &str) -> Result<PackManifest, Error> {
    let text = std::str::from_utf8(raw).map_err(|_| Error::BadManifest("非 UTF-8".into()))?;
    let parsed: PackManifest =
        serde_json::from_str(text).map_err(|e| Error::BadManifest(e.to_string()))?;
    Ok(parsed.normalize(dir_name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    struct TempStore(PathBuf, Arc<Store>);
    impl TempStore {
        fn new() -> Self {
            let mut bytes = [0u8; 8];
            getrandom::fill(&mut bytes).unwrap();
            let root = std::env::temp_dir().join(format!(
                "bilistream-packs-{}",
                bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
            ));
            let store = Store::open(root.join("data"), root.join("keys/master.key")).unwrap();
            Self(root, store)
        }
    }
    impl Drop for TempStore {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_vspo_like(root: &Path) {
        let pack = root.join("knowledge-packs/vspo");
        fs::create_dir_all(pack.join("members")).unwrap();
        let manifest = r#"{
  "name": "vspo-custom-knowledge",
  "created": "2026-10-30",
  "suggested_scope": "all_assistant_groups",
  "max_upload_bytes": 524288,
  "attribution": "Virtual YouTuber Wiki",
  "files": [
    {
      "path": "vspo-relationships.md",
      "title": "vspo-relationships",
      "bytes": 40,
      "uploadable": true,
      "suggested_scope": "all_assistant_groups",
      "priority": 1
    },
    {
      "path": "sources.jsonl",
      "title": "sources",
      "bytes": 10,
      "uploadable": false,
      "priority": 99
    },
    {
      "path": "members/Aizawa_Ema.md",
      "title": "Aizawa Ema",
      "bytes": 20,
      "uploadable": true,
      "priority": 4
    }
  ]
}"#;
        fs::write(pack.join("manifest.json"), manifest).unwrap();
        fs::write(
            pack.join("vspo-relationships.md"),
            "花芽すみれ 和 花芽なずな 是姐妹。vspo-unique-marker-alpha",
        )
        .unwrap();
        fs::write(pack.join("sources.jsonl"), "{\"x\":1}\n").unwrap();
        fs::write(
            pack.join("members/Aizawa_Ema.md"),
            "相沢えまな is a VSPO member. vspo-ema-marker",
        )
        .unwrap();
        // Oversized uploadable file → skip with reason.
        let big = "x".repeat(MAX_DOC_BYTES + 8);
        fs::write(pack.join("too-big.md"), &big).unwrap();
        // Patch manifest to mention it.
        let mut parsed: serde_json::Value = serde_json::from_str(manifest).unwrap();
        parsed["files"].as_array_mut().unwrap().push(json!({
            "path": "too-big.md",
            "title": "too-big",
            "bytes": MAX_DOC_BYTES + 8,
            "uploadable": true,
            "priority": 9
        }));
        fs::write(pack.join("manifest.json"), parsed.to_string()).unwrap();
    }

    #[test]
    fn vspo_like_manifest_normalizes_missing_fields() {
        let raw = br#"{
          "name": "vspo-custom-knowledge",
          "suggested_scope": "all_assistant_groups",
          "attribution": "wiki",
          "files": [{"path": "a.md", "title": "a", "uploadable": true}]
        }"#;
        let m = parse_manifest_bytes(raw, "vspo").unwrap();
        assert_eq!(m.id, "vspo-custom-knowledge");
        assert_eq!(m.version, "0");
        assert_eq!(m.title, "vspo-custom-knowledge");
        assert_eq!(m.attribution_line(), "wiki");
    }

    #[test]
    fn import_hits_fts_replaces_and_skips_oversized() {
        let temp = TempStore::new();
        let store = &temp.1;
        write_vspo_like(store.data_dir());
        let (packs, errors) = list_packs(store);
        assert_eq!(errors, 0);
        assert_eq!(packs.len(), 1);
        assert_eq!(packs[0].id, "vspo-custom-knowledge");
        assert!(packs[0]
            .files
            .iter()
            .any(|f| f.path == "too-big.md" && f.skip_reason.contains("512")));
        assert!(packs[0]
            .files
            .iter()
            .any(|f| f.path == "sources.jsonl" && f.skip_reason.contains("uploadable")));

        let result = import_paths(
            store,
            "vspo-custom-knowledge",
            &[
                "vspo-relationships.md".into(),
                "too-big.md".into(),
                "sources.jsonl".into(),
            ],
            Scope::all(),
        )
        .unwrap();
        assert_eq!(result.imported.len(), 1);
        assert!(result.skipped.iter().any(|s| s.path == "too-big.md"));
        assert!(result.skipped.iter().any(|s| s.path == "sources.jsonl"));
        let hits = knowledge::retrieve(
            store,
            "vspo-unique-marker-alpha",
            Some(1),
            Vec::new(),
            &[],
            &[],
        );
        assert!(
            hits.iter().any(|h| h.contains("vspo-unique-marker-alpha")),
            "{hits:?}"
        );
        let first_id = result.imported[0].doc_id.clone().unwrap();

        // Re-import same pack+path → replace, not duplicate.
        fs::write(
            store
                .data_dir()
                .join("knowledge-packs/vspo/vspo-relationships.md"),
            "更新后的关系说明 vspo-unique-marker-beta",
        )
        .unwrap();
        let again = import_paths(
            store,
            "vspo-custom-knowledge",
            &["vspo-relationships.md".into()],
            Scope::all(),
        )
        .unwrap();
        assert_eq!(again.imported.len(), 1);
        let second_id = again.imported[0].doc_id.clone().unwrap();
        assert_eq!(
            first_id, second_id,
            "updating a source must preserve its document identity and usage settings"
        );
        let docs = knowledge::list(store).unwrap();
        let same_path: Vec<_> = docs
            .iter()
            .filter(|d| {
                d.source_pack == "vspo-custom-knowledge" && d.source_path == "vspo-relationships.md"
            })
            .collect();
        assert_eq!(same_path.len(), 1, "reimport must replace, not copy");
        let hits = knowledge::retrieve(
            store,
            "vspo-unique-marker-beta",
            Some(1),
            Vec::new(),
            &[],
            &[],
        );
        assert!(hits.iter().any(|h| h.contains("vspo-unique-marker-beta")));
        let old = knowledge::retrieve(
            store,
            "vspo-unique-marker-alpha",
            Some(1),
            Vec::new(),
            &[],
            &[],
        );
        assert!(
            !old.iter().any(|h| h.contains("vspo-unique-marker-alpha")),
            "old body should be gone after replace"
        );
    }


    fn make_pack_zip(id: &str, body: &str) -> Vec<u8> {
        use std::io::Cursor;
        use zip::write::SimpleFileOptions;
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default();
            zip.start_file("manifest.json", opts).unwrap();
            let manifest = json!({
                "id": id,
                "title": id,
                "version": "1",
                "description": "test pack",
                "files": [{
                    "path": "note.md",
                    "title": "note",
                    "bytes": body.len(),
                    "uploadable": true,
                    "priority": 1
                }]
            });
            use std::io::Write;
            zip.write_all(manifest.to_string().as_bytes()).unwrap();
            zip.start_file("note.md", opts).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
            zip.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn zip_install_writes_disk_without_fts_and_suffixes_conflict() {
        let temp = TempStore::new();
        let store = &temp.1;
        let zip = make_pack_zip("demo-pack", "hello-pack-marker-alpha");
        let summary = install_zip(store, &zip, false).unwrap();
        assert_eq!(summary.id, "demo-pack");
        assert!(packs_root(store).join("demo-pack/manifest.json").is_file());
        assert!(packs_root(store).join("demo-pack/note.md").is_file());
        // Install ≠ enable: FTS must not see the marker yet.
        let hits = knowledge::retrieve(
            store,
            "hello-pack-marker-alpha",
            Some(1),
            Vec::new(),
            &[],
            &[],
        );
        assert!(
            !hits.iter().any(|h| h.contains("hello-pack-marker-alpha")),
            "install must not FTS-import"
        );

        // Conflict → suffix, no overwrite.
        let again = install_zip(store, &zip, false).unwrap();
        assert_eq!(again.id, "demo-pack-2");
        assert!(packs_root(store).join("demo-pack/note.md").is_file());
        assert!(packs_root(store).join("demo-pack-2/note.md").is_file());

        // Enable path still works via import_paths.
        let imported = import_paths(
            store,
            "demo-pack",
            &["note.md".into()],
            Scope::all(),
        )
        .unwrap();
        assert_eq!(imported.imported.len(), 1);
        let hits = knowledge::retrieve(
            store,
            "hello-pack-marker-alpha",
            Some(1),
            Vec::new(),
            &[],
            &[],
        );
        assert!(hits.iter().any(|h| h.contains("hello-pack-marker-alpha")));
    }

    #[test]
    fn zip_without_manifest_fails_closed() {
        use std::io::{Cursor, Write};
        use zip::write::SimpleFileOptions;
        let mut buf = Cursor::new(Vec::new());
        {
            let mut zip = zip::ZipWriter::new(&mut buf);
            zip.start_file("only.txt", SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"nope").unwrap();
            zip.finish().unwrap();
        }
        let temp = TempStore::new();
        let err = install_zip(&temp.1, &buf.into_inner(), false).unwrap_err();
        assert!(matches!(err, Error::BadManifest(_)));
    }

    #[test]
    fn community_index_is_honest_null() {
        let view = community_index_view();
        assert_eq!(view["packs"], json!([]));
        assert!(view["meta"]["public_index"].is_null());
        assert_eq!(view["meta"]["total"], 0);
    }
}
