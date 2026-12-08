//! FontLibrary v2 model, migration, and panel views.

use super::download::{custom_url_ok, Source, EMOJI_SOURCE, SOURCES};
use crate::storage::Store;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

pub(super) const META_FILE: &str = "card-fonts.json";
pub(super) const META_BACKUP: &str = "card-fonts.v1.bak.json";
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
    /// Relative path under the fonts dir (e.g. `assets/<sha>.ttf` or `wenkai.ttf`).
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
    #[serde(default)]
    pub entries: Vec<FontEntry>,
    #[serde(default)]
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

/// Legacy v1 manifest (`fonts` map + optional `custom_url`).
#[derive(Debug, Serialize, Deserialize, Default)]
struct LegacyMeta {
    #[serde(default)]
    fonts: BTreeMap<String, LegacyManagedFont>,
    #[serde(default)]
    active: Vec<String>,
    #[serde(default)]
    emoji: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct LegacyManagedFont {
    label: String,
    installed_at: u64,
    bytes: u64,
    sha256: String,
    #[serde(default)]
    custom_url: Option<String>,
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

/// Projection still attached to GET `/api/notify` (`card_font`).
#[derive(Debug, Serialize)]
pub struct CardFontStatus {
    pub version: u32,
    pub revision: u64,
    pub available: bool,
    pub emoji_available: bool,
    pub managed: bool,
    pub active: Vec<String>,
    pub installed_bytes: u64,
    /// Owner library entries (not LXGW templates).
    pub entries: Vec<EntryView>,
    pub templates: Vec<TemplateView>,
    pub installing: Vec<String>,
    /// Legacy list = entries only (templates live under `templates`).
    pub fonts: Vec<LegacyFontView>,
    pub emoji: EmojiView,
}

#[derive(Debug, Serialize)]
pub struct LegacyFontView {
    pub id: String,
    pub label: String,
    pub size: u64,
    pub installed: bool,
    pub active: bool,
    pub installed_bytes: Option<u64>,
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

pub(super) fn backup_path(store: &Store) -> PathBuf {
    dir(store).join(META_BACKUP)
}

pub(super) fn assets_dir(store: &Store) -> PathBuf {
    dir(store).join("assets")
}

pub(super) fn asset_path(store: &Store, asset: &str) -> PathBuf {
    dir(store).join(asset)
}

pub(super) fn legacy_font_path(store: &Store, id: &str) -> PathBuf {
    dir(store).join(format!("{id}.ttf"))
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
        return Ok(discover_orphan_files(store, FontLibrary::default()));
    }
    let bytes = std::fs::read(&path).map_err(|error| format!("读取字体设置失败：{error}"))?;
    parse_manifest(&bytes, store)
}

pub(super) fn parse_manifest(bytes: &[u8], store: &Store) -> Result<FontLibrary, String> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|error| format!("字体设置损坏：{error}"))?;
    if value.get("version").and_then(|v| v.as_u64()) == Some(LIBRARY_VERSION as u64)
        || value.get("entries").is_some()
    {
        if value.get("version").and_then(|version| version.as_u64()) != Some(LIBRARY_VERSION.into())
        {
            return Err("字体设置版本不受支持".into());
        }
        let mut library: FontLibrary =
            serde_json::from_value(value).map_err(|error| format!("字体设置无法解析：{error}"))?;
        sanitize_library(&mut library);
        return Ok(library);
    }
    let legacy: LegacyMeta =
        serde_json::from_value(value).map_err(|error| format!("旧字体设置无法解析：{error}"))?;
    Ok(migrate_legacy(store, legacy))
}

fn sanitize_library(library: &mut FontLibrary) {
    let mut seen = BTreeSet::new();
    library.entries.retain(|entry| {
        if entry.id.trim().is_empty() || !seen.insert(entry.id.clone()) {
            return false;
        }
        true
    });
    library
        .active
        .retain(|id| library.entries.iter().any(|e| e.id == *id));
    if library.emoji.as_deref() == Some(EMOJI_SOURCE.id) {
        // ok
    } else if library.emoji.is_some() {
        library.emoji = None;
    }
}

fn migrate_legacy(store: &Store, legacy: LegacyMeta) -> FontLibrary {
    let mut entries = Vec::new();
    let mut order: Vec<String> = legacy.active.clone();
    for id in legacy.fonts.keys() {
        if !order.iter().any(|existing| existing == id) {
            order.push(id.clone());
        }
    }
    for id in order {
        if id == EMOJI_SOURCE.id {
            continue;
        }
        let Some(font) = legacy.fonts.get(&id) else {
            continue;
        };
        let source = if let Some(source) = SOURCES.iter().find(|source| source.id == id) {
            FontSource::Download {
                urls: source.urls.iter().map(|url| (*url).to_string()).collect(),
                expected_sha256: Some(source.sha256.to_string()),
            }
        } else if let Some(url) = font.custom_url.clone() {
            FontSource::Download {
                urls: vec![url],
                expected_sha256: None,
            }
        } else if id == "custom" {
            FontSource::Download {
                urls: Vec::new(),
                expected_sha256: None,
            }
        } else {
            FontSource::Download {
                urls: Vec::new(),
                expected_sha256: if font.sha256.is_empty() {
                    None
                } else {
                    Some(font.sha256.clone())
                },
            }
        };
        let path = legacy_font_path(store, &id);
        let installed = if path.is_file() {
            Some(InstalledAsset {
                asset: format!("{id}.ttf"),
                sha256: font.sha256.clone(),
                bytes: font.bytes,
                installed_at: font.installed_at,
            })
        } else {
            None
        };
        entries.push(FontEntry {
            id: id.clone(),
            label: font.label.clone(),
            source,
            installed,
            last_error: None,
        });
    }
    // Orphan legacy files for known catalog ids (no meta row).
    for source in &SOURCES {
        if entries.iter().any(|entry| entry.id == source.id) {
            continue;
        }
        let path = legacy_font_path(store, source.id);
        if !path.is_file() {
            continue;
        }
        entries.push(FontEntry {
            id: source.id.to_string(),
            label: source.label.to_string(),
            source: FontSource::Download {
                urls: source.urls.iter().map(|url| (*url).to_string()).collect(),
                expected_sha256: Some(source.sha256.to_string()),
            },
            installed: Some(InstalledAsset {
                asset: format!("{}.ttf", source.id),
                sha256: source.sha256.to_string(),
                bytes: std::fs::metadata(&path)
                    .map(|m| m.len())
                    .unwrap_or(source.size),
                installed_at: now(),
            }),
            last_error: None,
        });
    }
    let custom_path = legacy_font_path(store, "custom");
    if custom_path.is_file() && !entries.iter().any(|entry| entry.id == "custom") {
        entries.push(FontEntry {
            id: "custom".to_string(),
            label: "自定义字体".to_string(),
            source: FontSource::Download {
                urls: Vec::new(),
                expected_sha256: None,
            },
            installed: Some(InstalledAsset {
                asset: "custom.ttf".to_string(),
                sha256: String::new(),
                bytes: std::fs::metadata(&custom_path)
                    .map(|m| m.len())
                    .unwrap_or(0),
                installed_at: now(),
            }),
            last_error: None,
        });
    }
    let mut library = FontLibrary {
        version: LIBRARY_VERSION,
        revision: 1,
        entries,
        active: legacy
            .active
            .into_iter()
            .filter(|id| id != EMOJI_SOURCE.id)
            .collect(),
        emoji: legacy.emoji.filter(|id| id == EMOJI_SOURCE.id),
    };
    sanitize_library(&mut library);
    library
}

fn discover_orphan_files(store: &Store, mut library: FontLibrary) -> FontLibrary {
    for source in &SOURCES {
        if library.entries.iter().any(|entry| entry.id == source.id) {
            continue;
        }
        let path = legacy_font_path(store, source.id);
        if !path.is_file() {
            continue;
        }
        library.entries.push(FontEntry {
            id: source.id.to_string(),
            label: source.label.to_string(),
            source: FontSource::Download {
                urls: source.urls.iter().map(|url| (*url).to_string()).collect(),
                expected_sha256: Some(source.sha256.to_string()),
            },
            installed: Some(InstalledAsset {
                asset: format!("{}.ttf", source.id),
                sha256: source.sha256.to_string(),
                bytes: std::fs::metadata(&path)
                    .map(|m| m.len())
                    .unwrap_or(source.size),
                installed_at: now(),
            }),
            last_error: None,
        });
        library.revision = library.revision.max(1);
    }
    library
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
        if entry_file(store, entry).is_some() {
            return InstallState::Failed;
        }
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
    let path = legacy_font_path(store, EMOJI_SOURCE.id);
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

pub(super) fn status_from(
    store: &Store,
    library: &FontLibrary,
    installing: &BTreeSet<String>,
    available: bool,
    emoji_available: bool,
) -> CardFontStatus {
    let view = library_view(store, library, installing, available, emoji_available);
    let fonts = view
        .entries
        .iter()
        .map(|entry| LegacyFontView {
            id: entry.id.clone(),
            label: entry.label.clone(),
            size: entry.installed.as_ref().map(|i| i.bytes).unwrap_or(0),
            installed: entry.install_state == InstallState::Installed,
            active: entry.active,
            installed_bytes: entry.installed.as_ref().map(|i| i.bytes),
        })
        .collect();
    CardFontStatus {
        version: view.version,
        revision: view.revision,
        available: view.available,
        emoji_available: view.emoji_available,
        managed: view.managed,
        active: view.active,
        installed_bytes: view.installed_bytes,
        entries: view.entries,
        templates: view.templates,
        installing: view.installing,
        fonts,
        emoji: view.emoji,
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
    fn migrate_keeps_custom_url_and_catalog_ids() {
        let store = crate::notify::test_support::TestStore::new("font-migrate");
        let legacy = LegacyMeta {
            fonts: BTreeMap::from([(
                "custom".to_string(),
                LegacyManagedFont {
                    label: "我的圆体".to_string(),
                    installed_at: 10,
                    bytes: 12,
                    sha256: "abc".to_string(),
                    custom_url: Some("https://example.com/a.ttf".to_string()),
                },
            )]),
            active: vec!["custom".to_string()],
            emoji: Some("openmoji".to_string()),
        };
        let library = migrate_legacy(&store.1, legacy);
        assert_eq!(library.version, 2);
        assert_eq!(library.entries.len(), 1);
        assert_eq!(library.entries[0].label, "我的圆体");
        assert_eq!(library.active, ["custom"]);
        assert_eq!(library.emoji.as_deref(), Some("openmoji"));
        match &library.entries[0].source {
            FontSource::Download { urls, .. } => {
                assert_eq!(urls, &["https://example.com/a.ttf".to_string()]);
            }
            _ => panic!("expected download"),
        }
    }

    #[test]
    fn corrupt_manifest_is_a_hard_error() {
        let err = parse_manifest(
            b"{not json",
            &crate::notify::test_support::TestStore::new("bad").1,
        )
        .unwrap_err();
        assert!(err.contains("损坏") || err.contains("无法解析"));
    }

    #[test]
    fn unsupported_entry_format_is_not_relabelled_as_current() {
        let store = crate::notify::test_support::TestStore::new("font-version");
        for version in [None, Some(1), Some(3)] {
            let value = serde_json::json!({"version":version,"entries":[],"active":[]});
            assert!(
                parse_manifest(&serde_json::to_vec(&value).unwrap(), &store.1)
                    .unwrap_err()
                    .contains("版本")
            );
        }
    }

    #[test]
    fn templates_are_the_five_lxgw_sources() {
        let templates = templates();
        assert_eq!(templates.len(), 5);
        assert_eq!(templates[0].id, "marker_gothic");
    }
}
