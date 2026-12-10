//! Current font library and panel views.

use super::download::{custom_url_ok, Source, EMOJI_SOURCE, SOURCES};
use crate::storage::Store;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const META_FILE: &str = "card-fonts.json";
pub(super) const LIBRARY_VERSION: u32 = 2;
pub(super) const MAX_ENTRIES: usize = 32;
pub(super) const MAX_INSTALLED_BYTES: u64 = 512 * 1024 * 1024;
pub(super) const MAX_LABEL_CHARS: usize = 64;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FontSource {
    Download {
        urls: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_sha256: Option<String>,
    },
    Upload {
        filename: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledAsset {
    /// Content-addressed path under the fonts directory (`assets/<sha256>.ttf`).
    pub asset: String,
    pub sha256: String,
    pub bytes: u64,
    pub installed_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FontEntry {
    pub id: String,
    pub label: String,
    pub source: FontSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed: Option<InstalledAsset>,
    /// Last install failure message; cleared on success. Entry + old asset kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FontLibrary {
    pub version: u32,
    pub revision: u64,
    pub entries: Vec<FontEntry>,
    pub active: Vec<String>,
    /// Catalog id of the outline emoji fallback when enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emoji: Option<String>,
}

impl Default for FontLibrary {
    fn default() -> Self {
        Self {
            version: LIBRARY_VERSION,
            revision: 0,
            entries: Vec::new(),
            active: Vec::new(),
            emoji: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum InstallState {
    Installed,
    Missing,
    Installing,
    Failed,
    NotInstalled,
}

#[derive(Debug, Serialize)]
pub struct EntryView {
    pub id: String,
    pub label: String,
    pub source: FontSource,
    pub install_state: InstallState,
    pub installed: Option<InstalledAsset>,
    pub active: bool,
    pub source_hint: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct TemplateView {
    pub id: String,
    pub label: String,
    pub size: u64,
    pub urls: Vec<String>,
    pub expected_sha256: String,
}

#[derive(Debug, Serialize)]
pub struct EmojiView {
    pub id: String,
    pub label: String,
    pub size: u64,
    pub installed: bool,
    pub active: bool,
    pub installed_bytes: Option<u64>,
}

/// Full library payload for GET `/api/notify/fonts` and mutation readbacks.
#[derive(Debug, Serialize)]
pub struct LibraryView {
    pub version: u32,
    pub revision: u64,
    pub available: bool,
    pub emoji_available: bool,
    pub managed: bool,
    pub active: Vec<String>,
    pub installed_bytes: u64,
    pub entries: Vec<EntryView>,
    pub templates: Vec<TemplateView>,
    pub installing: Vec<String>,
    pub emoji: EmojiView,
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

pub(super) fn dir(store: &Store) -> PathBuf {
    store.data_dir().join("fonts")
}

pub(super) fn meta_path(store: &Store) -> PathBuf {
    dir(store).join(META_FILE)
}

pub(super) fn assets_dir(store: &Store) -> PathBuf {
    dir(store).join("assets")
}

pub(super) fn asset_path(store: &Store, asset: &str) -> PathBuf {
    dir(store).join(asset)
}

pub(super) fn emoji_path(store: &Store) -> PathBuf {
    dir(store).join(format!("{}.ttf", EMOJI_SOURCE.id))
}

pub(super) fn entry_file(store: &Store, entry: &FontEntry) -> Option<PathBuf> {
    entry
        .installed
        .as_ref()
        .map(|installed| asset_path(store, &installed.asset))
        .filter(|path| path.is_file())
}

/// Load the library. Corrupt JSON is an error (never treated as empty).
pub(super) fn load_library(store: &Store) -> Result<FontLibrary, String> {
    let path = meta_path(store);
    if !path.exists() {
        return Ok(FontLibrary::default());
    }
    let bytes = std::fs::read(&path).map_err(|error| format!("读取字体设置失败：{error}"))?;
    parse_manifest(&bytes)
}

pub(super) fn parse_manifest(bytes: &[u8]) -> Result<FontLibrary, String> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| "字体设置损坏".to_string())?;
    if value.get("version").and_then(serde_json::Value::as_u64) != Some(LIBRARY_VERSION.into()) {
        return Err("字体设置版本不受支持".into());
    }
    let library: FontLibrary =
        serde_json::from_value(value).map_err(|_| "字体设置字段无效".to_string())?;
    let mut ids = BTreeSet::new();
    if library.entries.len() > MAX_ENTRIES
        || library.entries.iter().any(|entry| {
            entry.id.is_empty()
                || !ids.insert(&entry.id)
                || normalize_label(&entry.label).is_err()
                || entry.installed.as_ref().is_some_and(|asset| {
                    asset.sha256.len() != 64
                        || !asset
                            .sha256
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                        || asset.asset != format!("assets/{}.ttf", asset.sha256)
                        || asset.bytes == 0
                        || asset.bytes > super::download::MAX_BYTES as u64
                })
        })
        || library.active.iter().any(|id| !ids.contains(id))
        || library.active.iter().collect::<BTreeSet<_>>().len() != library.active.len()
        || library
            .emoji
            .as_deref()
            .is_some_and(|id| id != EMOJI_SOURCE.id)
        || library
            .entries
            .iter()
            .filter_map(|entry| entry.installed.as_ref())
            .map(|asset| asset.bytes)
            .sum::<u64>()
            > MAX_INSTALLED_BYTES
    {
        return Err("字体设置内容无效".into());
    }
    Ok(library)
}

pub(super) fn templates() -> Vec<TemplateView> {
    SOURCES
        .iter()
        .map(|source| TemplateView {
            id: source.id.to_string(),
            label: source.label.to_string(),
            size: source.size,
            urls: source.urls.iter().map(|url| (*url).to_string()).collect(),
            expected_sha256: source.sha256.to_string(),
        })
        .collect()
}

pub(super) fn install_state(
    store: &Store,
    entry: &FontEntry,
    installing: &BTreeSet<String>,
) -> InstallState {
    if installing.contains(&entry.id) {
        return InstallState::Installing;
    }
    if entry.last_error.is_some() {
        return InstallState::Failed;
    }
    match &entry.installed {
        Some(installed) => {
            if asset_path(store, &installed.asset).is_file() {
                InstallState::Installed
            } else {
                InstallState::Missing
            }
        }
        None => InstallState::NotInstalled,
    }
}

pub(super) fn source_hint(source: &FontSource) -> String {
    match source {
        FontSource::Download { urls, .. } => urls
            .first()
            .and_then(|url| {
                reqwest::Url::parse(url)
                    .ok()
                    .and_then(|url| url.host_str().map(str::to_string))
            })
            .filter(|host| !host.is_empty())
            .unwrap_or_else(|| "下载链接".to_string()),
        FontSource::Upload { filename } => filename.clone(),
    }
}

pub(super) fn entry_view(
    store: &Store,
    library: &FontLibrary,
    entry: &FontEntry,
    installing: &BTreeSet<String>,
) -> EntryView {
    EntryView {
        id: entry.id.clone(),
        label: entry.label.clone(),
        source: entry.source.clone(),
        install_state: install_state(store, entry, installing),
        installed: entry.installed.clone(),
        active: library.active.iter().any(|id| id == &entry.id),
        source_hint: source_hint(&entry.source),
        last_error: entry.last_error.clone(),
    }
}

pub(super) fn emoji_view(store: &Store, library: &FontLibrary) -> EmojiView {
    let path = emoji_path(store);
    let installed = path.is_file();
    EmojiView {
        id: EMOJI_SOURCE.id.to_string(),
        label: EMOJI_SOURCE.label.to_string(),
        size: EMOJI_SOURCE.size,
        installed,
        active: library.emoji.as_deref() == Some(EMOJI_SOURCE.id),
        installed_bytes: installed.then(|| std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0)),
    }
}

pub(super) fn library_view(
    store: &Store,
    library: &FontLibrary,
    installing: &BTreeSet<String>,
    available: bool,
    emoji_available: bool,
) -> LibraryView {
    let entries: Vec<EntryView> = library
        .entries
        .iter()
        .map(|entry| entry_view(store, library, entry, installing))
        .collect();
    let installed_bytes = library
        .entries
        .iter()
        .filter_map(|entry| entry.installed.as_ref())
        .map(|installed| installed.bytes)
        .sum();
    LibraryView {
        version: library.version,
        revision: library.revision,
        available,
        emoji_available,
        managed: !library.active.is_empty(),
        active: library.active.clone(),
        installed_bytes,
        entries,
        templates: templates(),
        installing: installing.iter().cloned().collect(),
        emoji: emoji_view(store, library),
    }
}

pub(super) fn normalize_label(label: &str) -> Result<String, String> {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return Err("请填写字体显示名".into());
    }
    if trimmed.chars().count() > MAX_LABEL_CHARS {
        return Err(format!("显示名最多 {MAX_LABEL_CHARS} 个字"));
    }
    Ok(trimmed.to_string())
}

pub(super) fn validate_download_urls(urls: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for url in urls {
        let url = url.trim();
        if url.is_empty() {
            continue;
        }
        if !custom_url_ok(url) {
            return Err("请填写可公开下载的 https 字体直链".into());
        }
        if !out.iter().any(|existing: &String| existing == url) {
            out.push(url.to_string());
        }
    }
    if out.is_empty() {
        return Err("请至少填写一个字体直链".into());
    }
    Ok(out)
}

pub(super) fn new_entry_id() -> String {
    let mut bytes = [0u8; 8];
    let _ = getrandom::fill(&mut bytes);
    format!(
        "f{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    )
}

pub(super) fn template_source(id: &str) -> Option<&'static Source> {
    SOURCES.iter().find(|source| source.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_manifest_is_a_hard_error() {
        let err = parse_manifest(b"{not json").unwrap_err();
        assert!(err.contains("损坏") || err.contains("无法解析"));
    }

    #[test]
    fn unsupported_entry_format_is_not_relabelled_as_current() {
        for version in [None, Some(1), Some(3)] {
            let value = serde_json::json!({"version":version,"entries":[],"active":[]});
            assert!(parse_manifest(&serde_json::to_vec(&value).unwrap())
                .unwrap_err()
                .contains("版本"));
        }
    }

    #[test]
    fn current_assets_and_active_entries_have_strict_identity() {
        let digest = "a".repeat(64);
        let valid = serde_json::json!({
            "version":2,"revision":1,"active":["font"],"emoji":"openmoji",
            "entries":[{"id":"font","label":"字体",
                "source":{"kind":"upload","filename":"font.ttf"},
                "installed":{"asset":format!("assets/{digest}.ttf"),
                    "sha256":digest,"bytes":1024,"installed_at":1}}]
        });
        let parse = |value: &serde_json::Value| parse_manifest(&serde_json::to_vec(value).unwrap());
        assert_eq!(parse(&valid).unwrap().active, ["font"]);
        for field in ["entries", "active", "revision"] {
            let mut invalid = valid.clone();
            invalid.as_object_mut().unwrap().remove(field);
            assert!(parse(&invalid).is_err(), "{field}");
        }
        for asset in ["font.ttf", "../font.ttf", "/font.ttf", "assets/wrong.ttf"] {
            let mut invalid = valid.clone();
            invalid["entries"][0]["installed"]["asset"] = serde_json::json!(asset);
            assert!(parse(&invalid).is_err(), "{asset}");
        }
        for active in [
            serde_json::json!(["missing"]),
            serde_json::json!(["font", "font"]),
        ] {
            let mut invalid = valid.clone();
            invalid["active"] = active;
            assert!(parse(&invalid).is_err());
        }
        let mut duplicate = valid.clone();
        duplicate["entries"]
            .as_array_mut()
            .unwrap()
            .push(valid["entries"][0].clone());
        assert!(parse(&duplicate).is_err());
        let mut overflow = valid;
        overflow["entries"][0]["installed"]["bytes"] = serde_json::json!(u64::MAX);
        assert!(parse(&overflow).is_err());
    }

    #[test]
    fn templates_are_the_five_lxgw_sources() {
        let templates = templates();
        assert_eq!(templates.len(), 5);
        assert_eq!(templates[0].id, "marker_gothic");
    }
}
