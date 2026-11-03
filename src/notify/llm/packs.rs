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
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(msg) => write!(f, "{msg}"),
            Self::BadManifest(msg) => write!(f, "manifest 无效：{msg}"),
            Self::MissingPack => write!(f, "没有这个知识包"),
            Self::BadPath => write!(f, "路径不合法"),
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
}
