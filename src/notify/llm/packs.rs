//! Local curated knowledge packs under `{data_dir}/knowledge-packs/`.
//!
//! Admin-facing import reuses [`super::knowledge::upload_with_meta`] so pack
//! files land in the same FTS store as panel uploads. Bodies never appear in
//! list/API/SSE responses; openids never appear either.

mod archive;
pub(crate) mod export;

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
    pub id: String,
    #[serde(default)]
    pub title: String,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publication: Option<export::Extension>,
}

impl PackManifest {
    pub fn normalize(mut self) -> Result<Self, Error> {
        if self.id.trim().is_empty() || self.version.trim().is_empty() {
            return Err(Error::BadManifest("id 和 version 不能为空".into()));
        }
        if self.title.trim().is_empty() {
            self.title = self.id.clone();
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
        Ok(self)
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

impl ImportItem {
    fn skipped(path: String, bytes: u64, reason: impl Into<String>) -> Self {
        Self {
            path,
            ok: false,
            doc_id: None,
            bytes,
            reason: reason.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ImportResult {
    pub pack_id: String,
    pub pack_version: String,
    pub imported: Vec<ImportItem>,
    pub skipped: Vec<ImportItem>,
    pub publication_pending: Option<String>,
}

#[derive(Debug)]
pub enum Error {
    Io(String),
    BadManifest(String),
    MissingPack,
    BadPath,
    Network(String),
    Conflict(String),
    Capacity(&'static str),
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
            Self::Capacity(kind) => write!(f, "知识包超过容量上限（{kind}）"),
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
            Self::Capacity(_) => "packs_capacity",
        }
    }
}

/// Scan `{data_dir}/knowledge-packs/*/manifest.json`. Bad manifests are skipped
/// with a warn log event; they do not fail the whole list.
pub fn list_packs(store: &Store) -> (Vec<PackSummary>, usize) {
    let _publication = match archive::read_guard(store) {
        Ok(guard) => guard,
        Err(_) => {
            tracing::warn!("知识包目录恢复失败，请检查存储空间和目录权限后重新读取");
            return (Vec::new(), 1);
        }
    };
    let root = packs_root(store);
    let mut packs = Vec::new();
    let mut errors = 0usize;
    let entries = match fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (packs, 0);
        }
        Err(_) => {
            tracing::warn!("无法读取知识包目录，请检查目录权限");
            return (packs, 1);
        }
    };
    for entry in entries {
        let Ok(entry) = entry else {
            errors += 1;
            continue;
        };
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        match load_manifest(&path) {
            Ok(manifest) => packs.push(summary_from_manifest(&path, manifest)),
            Err(_) => errors += 1,
        }
    }
    packs.sort_by(|a, b| a.id.cmp(&b.id));
    if errors > 0 {
        tracing::warn!("知识包列表不完整，跳过 {errors} 项，请检查目录权限和知识包清单");
    }
    (packs, errors)
}

fn load_manifest(dir: &Path) -> Result<PackManifest, Error> {
    let raw = archive::read_manifest_file(&dir.join(MANIFEST))?;
    let parsed: PackManifest =
        serde_json::from_slice(&raw).map_err(|e| Error::BadManifest(e.to_string()))?;
    parsed.normalize()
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
            let skip_reason = skip_reason(&file.path, file.uploadable, disk_bytes);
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

fn skip_reason(path: &str, uploadable: bool, bytes: u64) -> String {
    if !uploadable {
        return "非 uploadable".to_string();
    }
    let lower = path.to_ascii_lowercase();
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
#[cfg(test)]
pub fn import_paths(
    store: &Store,
    pack_id: &str,
    paths: &[String],
    scope: Scope,
) -> Result<ImportResult, Error> {
    import_paths_guarded(store, pack_id, paths, scope, &|| true)
}

pub(crate) fn import_paths_guarded(
    store: &Store,
    pack_id: &str,
    paths: &[String],
    scope: Scope,
    current: &dyn Fn() -> bool,
) -> Result<ImportResult, Error> {
    let _publication = archive::read_guard(store)?;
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
                if let Ok(manifest) = load_manifest(&path) {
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
        return import_from_dir(store, &dir, &manifest, paths, scope, current);
    }
    let manifest = load_manifest(&dir)?;
    import_from_dir(store, &dir, &manifest, paths, scope, current)
}

fn import_from_dir(
    store: &Store,
    dir: &Path,
    manifest: &PackManifest,
    paths: &[String],
    scope: Scope,
    current: &dyn Fn() -> bool,
) -> Result<ImportResult, Error> {
    let publications = export::validate_directory(dir, manifest)?;
    let by_path: std::collections::HashMap<&str, &PackFile> = manifest
        .files
        .iter()
        .map(|f| (f.path.as_str(), f))
        .collect();
    let mut imported = Vec::new();
    let mut skipped = Vec::new();
    for raw in paths {
        let Ok(rel) = safe_rel_path(raw) else {
            skipped.push(ImportItem::skipped(raw.clone(), 0, "路径不合法"));
            continue;
        };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        let file = by_path.get(rel_str.as_str()).copied();
        if manifest.publication.is_some() && file.is_none() {
            return Err(Error::BadManifest("出版知识包只允许导入清单文件".into()));
        }
        let on_disk = dir.join(&rel);
        let meta_bytes = fs::metadata(&on_disk).map(|m| m.len()).unwrap_or(0);
        let reason = skip_reason(
            &rel_str,
            file.is_none_or(|file| file.uploadable),
            meta_bytes,
        );
        if !reason.is_empty() {
            skipped.push(ImportItem::skipped(rel_str, meta_bytes, reason));
            continue;
        }
        let body = match fs::read(&on_disk) {
            Ok(bytes) => bytes,
            Err(error) => {
                skipped.push(ImportItem::skipped(rel_str, 0, error.to_string()));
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
        let provenance = knowledge::PackMeta {
            source_pack: manifest.id.clone(),
            source_path: rel_str.clone(),
            pack_version: manifest.version.clone(),
        };
        let outcome = if let Some(publications) = &publications {
            let published = publications
                .files
                .iter()
                .find(|file| file.path == rel_str)
                .ok_or_else(|| Error::BadManifest("缺少文件出版来源".into()))?;
            let text = std::str::from_utf8(&body)
                .map_err(|_| Error::BadManifest("正文不是 UTF-8".into()))?;
            knowledge::import_published_guarded(
                store,
                knowledge::DocDraft {
                    title: title.into(),
                    filename: filename.into(),
                    body: text.into(),
                    scope: scope.clone(),
                    kind: knowledge::DocKind::Document,
                },
                provenance,
                published
                    .blocks
                    .iter()
                    .map(export::PublishedBlock::local)
                    .collect(),
                current,
            )
        } else {
            knowledge::upload_guarded(
                store,
                filename,
                title,
                &body,
                scope.clone(),
                provenance,
                current,
            )
        };
        match outcome {
            Ok(doc) => {
                imported.push(ImportItem {
                    path: rel_str,
                    ok: true,
                    doc_id: Some(doc.id),
                    bytes: doc.bytes,
                    reason: String::new(),
                });
            }
            Err(knowledge::Error::PublicationPending) => {
                tracing::warn!("知识包中的文档已写入，等待同步，请重新读取后核对导入结果");
                return Ok(ImportResult {
                    pack_id: manifest.id.clone(),
                    pack_version: manifest.version.clone(),
                    imported,
                    skipped,
                    publication_pending: Some(rel_str),
                });
            }
            Err(error) => skipped.push(ImportItem::skipped(
                rel_str,
                body.len() as u64,
                error.to_string(),
            )),
        }
    }
    if !skipped.is_empty() {
        tracing::warn!(
            "知识包已导入 {} 份文档，跳过 {} 份，请查看导入结果",
            imported.len(),
            skipped.len()
        );
    } else if !imported.is_empty() {
        tracing::info!("知识包已导入 {} 份文档", imported.len());
    }
    Ok(ImportResult {
        pack_id: manifest.id.clone(),
        pack_version: manifest.version.clone(),
        imported,
        skipped,
        publication_pending: None,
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
pub fn install_zip(store: &Store, bytes: &[u8], overwrite: bool) -> Result<PackSummary, Error> {
    archive::install(store, bytes, overwrite, archive::Limits::DEFAULT)
}

/// Download a bounded HTTPS ZIP; callers install it on an admitted blocking worker.
pub async fn download_archive(url: &str) -> Result<Vec<u8>, Error> {
    let parsed = reqwest::Url::parse(url).map_err(|_| Error::BadPath)?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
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
    Ok(bytes)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notify::test_support::TestStore;

    fn write_sample_pack(store: &Store) -> PathBuf {
        let pack = packs_root(store).join("sample");
        fs::create_dir_all(pack.join("members")).unwrap();
        let manifest = json!({
            "id": "sample-knowledge", "version": "1",
            "files": [
                {"path": "guide.md", "uploadable": true},
                {"path": "members/profile.md", "uploadable": true},
                {"path": "sources.jsonl", "uploadable": false},
                {"path": "too-big.md", "uploadable": true}
            ]
        });
        fs::write(pack.join(MANIFEST), manifest.to_string()).unwrap();
        fs::write(pack.join("guide.md"), "活动说明 sample-marker-alpha").unwrap();
        fs::write(pack.join("members/profile.md"), "成员资料").unwrap();
        fs::write(pack.join("sources.jsonl"), "{\"x\":1}\n").unwrap();
        fs::File::create(pack.join("too-big.md"))
            .unwrap()
            .set_len(MAX_DOC_BYTES as u64 + 1)
            .unwrap();
        pack
    }

    #[test]
    fn committed_pack_import_with_failed_publication_is_not_reported_as_skipped() {
        let temp = TestStore::new("pack-publication");
        write_sample_pack(&temp.1);
        knowledge::upload(
            &temp.1,
            "baseline.md",
            "baseline",
            b"baseline context",
            Scope::all(),
        )
        .unwrap();
        let fault = rusqlite::Connection::open(temp.1.data_dir().join("bilistream.db")).unwrap();
        fault.execute_batch("CREATE TABLE pack_publication_fault (writes INTEGER NOT NULL);
            INSERT INTO pack_publication_fault VALUES (0);
            CREATE TRIGGER fail_pack_publication BEFORE UPDATE ON documents
            WHEN NEW.name='notify-bot-profile' BEGIN
              UPDATE pack_publication_fault SET writes=writes+1;
              SELECT CASE WHEN (SELECT writes FROM pack_publication_fault)>1 THEN RAISE(ABORT,'synthetic publication failure') END;
            END;").unwrap();
        let result = import_paths(
            &temp.1,
            "sample-knowledge",
            &["guide.md".into(), "members/profile.md".into()],
            Scope::all(),
        )
        .unwrap();
        assert_eq!(result.publication_pending.as_deref(), Some("guide.md"));
        assert!(result.skipped.is_empty());
        let docs = knowledge::list(&temp.1).unwrap();
        assert!(docs.iter().any(|doc| doc.source_path == "guide.md"));
        assert!(!docs
            .iter()
            .any(|doc| doc.source_path == "members/profile.md"));
        assert!(
            crate::notify::bot_profile::load(&temp.1)
                .unwrap()
                .unwrap()
                .text_pending
        );
        fault
            .execute_batch("DROP TRIGGER fail_pack_publication; DROP TABLE pack_publication_fault;")
            .unwrap();
    }

    #[test]
    fn manifest_keeps_identity_and_defaults_optional_display_fields() {
        let raw = br#"{
          "id": "example-knowledge",
          "version": "1",
          "suggested_scope": "all_assistant_groups",
          "attribution": "wiki",
          "files": [{"path": "a.md", "title": "a", "uploadable": true}]
        }"#;
        let manifest = serde_json::from_slice::<PackManifest>(raw)
            .unwrap()
            .normalize()
            .unwrap();
        assert_eq!(manifest.id, "example-knowledge");
        assert_eq!(manifest.version, "1");
        assert_eq!(manifest.title, "example-knowledge");
        assert_eq!(manifest.attribution_line(), "wiki");
    }

    #[test]
    fn listing_packs_is_quiet_and_summarizes_unreadable_entries() {
        let temp = TestStore::new("pack-list");
        let (dispatch, logs) = crate::logging::test_capture::subscriber(tracing::Level::INFO);
        tracing::dispatcher::with_default(&dispatch, || {
            assert_eq!(list_packs(&temp.1).1, 0);
            write_sample_pack(&temp.1);
            let (packs, errors) = list_packs(&temp.1);
            assert_eq!((packs.len(), errors), (1, 0));
            assert!(logs.text().is_empty());
            for name in ["private-folder-a", "private-folder-b"] {
                fs::create_dir(packs_root(&temp.1).join(name)).unwrap();
            }
            let (packs, errors) = list_packs(&temp.1);
            assert_eq!((packs.len(), errors), (1, 2));
            let text = logs.text();
            assert_eq!(text.lines().count(), 1);
            assert!(text.contains("跳过 2 项"));
            assert!(!text.contains("private-folder"));
        });
    }

    #[test]
    fn manifest_identity_is_required_without_rewriting_installed_files() {
        let temp = TestStore::new("pack-identity");
        let directory = packs_root(&temp.1).join("example");
        fs::create_dir_all(&directory).unwrap();
        let path = directory.join(MANIFEST);
        for value in [
            json!({"name":"example"}),
            json!({"id":"example"}),
            json!({"id":"", "version":"1"}),
            json!({"id":"example", "version":" "}),
        ] {
            let bytes = serde_json::to_vec(&value).unwrap();
            fs::write(&path, &bytes).unwrap();
            let (packs, errors) = list_packs(&temp.1);
            assert!(packs.is_empty());
            assert_eq!(errors, 1);
            assert_eq!(fs::read(&path).unwrap(), bytes);
        }
    }

    #[test]
    fn import_hits_fts_replaces_and_skips_oversized() {
        let temp = TestStore::new("pack-import");
        let store = &temp.1;
        let pack = write_sample_pack(store);
        let (packs, errors) = list_packs(store);
        assert_eq!(errors, 0);
        assert_eq!(packs.len(), 1);
        assert_eq!(packs[0].id, "sample-knowledge");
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
            "sample-knowledge",
            &[
                "guide.md".into(),
                "too-big.md".into(),
                "sources.jsonl".into(),
            ],
            Scope::all(),
        )
        .unwrap();
        assert_eq!(result.imported.len(), 1);
        assert!(result.skipped.iter().any(|s| s.path == "too-big.md"));
        assert!(result.skipped.iter().any(|s| s.path == "sources.jsonl"));
        let indexed = |marker: &str| {
            knowledge::SourcePlan::default()
                .reply(store, marker, Some(1), Vec::new())
                .iter()
                .any(|hit| hit.contains(marker))
        };
        assert!(indexed("sample-marker-alpha"));
        let first_id = result.imported[0].doc_id.clone().unwrap();

        // Re-import same pack+path → replace, not duplicate.
        fs::write(pack.join("guide.md"), "更新后的说明 sample-marker-beta").unwrap();
        let again = import_paths(
            store,
            "sample-knowledge",
            &["guide.md".into()],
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
        let same_path = docs
            .iter()
            .filter(|doc| doc.source_pack == "sample-knowledge" && doc.source_path == "guide.md")
            .count();
        assert_eq!(same_path, 1, "reimport must replace, not copy");
        assert!(indexed("sample-marker-beta"));
        assert!(!indexed("sample-marker-alpha"));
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
        let temp = TestStore::new("pack-zip");
        let store = &temp.1;
        let zip = make_pack_zip("demo-pack", "hello-pack-marker-alpha");
        let summary = install_zip(store, &zip, false).unwrap();
        assert_eq!(summary.id, "demo-pack");
        assert!(packs_root(store).join("demo-pack/manifest.json").is_file());
        assert!(packs_root(store).join("demo-pack/note.md").is_file());
        // Install ≠ enable: FTS must not see the marker yet.
        let hits = knowledge::SourcePlan::default().reply(
            store,
            "hello-pack-marker-alpha",
            Some(1),
            Vec::new(),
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
        let imported = import_paths(store, "demo-pack", &["note.md".into()], Scope::all()).unwrap();
        assert_eq!(imported.imported.len(), 1);
        let hits = knowledge::SourcePlan::default().reply(
            store,
            "hello-pack-marker-alpha",
            Some(1),
            Vec::new(),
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
        let temp = TestStore::new("pack-no-manifest");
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
