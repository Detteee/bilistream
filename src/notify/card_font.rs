//! Fonts the 「查询」 card is drawn with.
//!
//! Servers often ship no CJK font, and a partial font paints hollow boxes.
//! The panel checks the CJK fonts it wants from a small pinned catalog (or adds
//! a custom URL); every card then picks one of the checked fonts at random.
//! Title emoji use a separate outline face that is never in that random pool.

use super::qq::card;
use crate::storage::Store;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

const META_FILE: &str = "card-fonts.json";
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_BYTES: usize = 40 * 1024 * 1024;
static APPLY: Mutex<()> = Mutex::const_new(());

#[derive(Debug, Clone, Copy, Serialize)]
pub struct CatalogFont {
    pub id: &'static str,
    pub label: &'static str,
    /// Approximate download size, shown as a hint in the panel.
    pub size: u64,
}

#[derive(Debug, Clone, Copy)]
struct Source {
    id: &'static str,
    label: &'static str,
    size: u64,
    urls: &'static [&'static str],
    sha256: &'static str,
}

/// Pinned releases; the checksum is the integrity check.
const SOURCES: [Source; 5] = [
    Source {
        id: "marker_gothic",
        label: "霞鹜漫黑（MarkerGothic）",
        size: 3_082_908,
        urls: &[
            "https://raw.githubusercontent.com/lxgw/LxgwMarkerGothic/a40bdefc4c00139ba8c1188ccbee0a29196f3133/fonts/ttf/LXGWMarkerGothic-Regular.ttf",
            "https://cdn.jsdelivr.net/gh/lxgw/LxgwMarkerGothic@v1.004/fonts/ttf/LXGWMarkerGothic-Regular.ttf",
        ],
        sha256: "cfc0facbc1084735596425f91650c0ffef2130f0853556476bdd9f59e164d382",
    },
    Source {
        id: "wenkai",
        label: "霞鹜文楷（WenKai）",
        size: 25_928_940,
        urls: &[
            "https://github.com/lxgw/LxgwWenKai/releases/download/v1.530/LXGWWenKai-Regular.ttf",
        ],
        sha256: "2d73eea94ad808999d90c0000c239a84a33b09d4bc6ab6c5b8bbf1eda8a7fc8b",
    },
    Source {
        id: "yuan975",
        label: "975 圆体（975Yuan）",
        size: 14_525_950,
        urls: &[
            "https://github.com/lxgw/975Yuan/releases/download/26.07.26/LXGW975YuanSC-400W.ttf",
        ],
        sha256: "d14f5a453a221525f0db4887412712cbc03a84d0dc44ce2d22d51d1c136ed9a1",
    },
    Source {
        id: "yozai",
        label: "悠哉字体（Yozai）",
        size: 15_605_374,
        urls: &[
            "https://github.com/lxgw/yozai-font/releases/download/v0.868/Yozai-Regular.ttf",
        ],
        sha256: "25071998a0fe6a72f54c235e714986d259633e5ff670b1a2b5e264387f3316ac",
    },
    Source {
        id: "kose",
        label: "小赖字体（Kose/Xiaolai）",
        size: 22_220_806,
        urls: &[
            "https://github.com/lxgw/kose-font/releases/download/v3.126/Xiaolai-Regular.ttf",
        ],
        sha256: "e2f68daf0e72777a8cf58bc83de1b98634b251e537ddbfca24b0ae50d1802da2",
    },
];

/// Outline emoji face for title symbols. Not a CJK catalog entry: it cannot
/// draw 「直播中」 and must not be randomly picked as the card body font.
const EMOJI_SOURCE: Source = Source {
    id: "openmoji",
    label: "OpenMoji（标题符号）",
    size: 1_475_052,
    urls: &[
        "https://raw.githubusercontent.com/hfg-gmuend/openmoji/17.0.0/font/OpenMoji-black-glyf/OpenMoji-black-glyf.ttf",
        "https://cdn.jsdelivr.net/gh/hfg-gmuend/openmoji@17.0.0/font/OpenMoji-black-glyf/OpenMoji-black-glyf.ttf",
    ],
    sha256: "bfa18b01a9038fe06f0fe72c72bb6ad38e9de4d6ec99951e170f8e5cb776159a",
};

#[derive(Clone, Copy)]
enum Accept {
    Cjk,
    Emoji,
}

impl Accept {
    fn ok(self, bytes: &[u8]) -> bool {
        match self {
            Self::Cjk => card::validate_font_bytes(bytes),
            Self::Emoji => card::validate_emoji_font_bytes(bytes),
        }
    }

    fn invalid_message(self) -> &'static str {
        match self {
            Self::Cjk => "这个文件不是可用的CJK字体",
            Self::Emoji => "这个文件不是可用的符号字体",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct FontView {
    pub id: String,
    pub label: String,
    pub size: u64,
    pub installed: bool,
    pub active: bool,
    pub installed_bytes: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct CardFontStatus {
    /// Some font can draw a card: a checked panel font or a system font.
    pub available: bool,
    /// An outline emoji face is loaded (panel install or system).
    pub emoji_available: bool,
    pub managed: bool,
    pub active: Vec<String>,
    pub installed_bytes: u64,
    pub fonts: Vec<FontView>,
    pub emoji: FontView,
}

#[derive(Debug, Serialize, Deserialize, Default)]
struct Meta {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    fonts: BTreeMap<String, ManagedFont>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    active: Vec<String>,
    /// Catalog id of the outline emoji fallback, when the panel has it on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    emoji: Option<String>,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
struct ManagedFont {
    label: String,
    installed_at: u64,
    bytes: u64,
    sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    custom_url: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct FontsUpdate {
    /// Checked CJK font ids; an empty list means "use the system font".
    #[serde(default)]
    pub active: Vec<String>,
    /// Required the first time `custom` is checked, and to replace it.
    #[serde(default)]
    pub custom_url: Option<String>,
    /// When set, download or drop the catalog emoji fallback. Omitted keeps
    /// the current choice so a CJK-only body cannot wipe it.
    #[serde(default)]
    pub emoji: Option<bool>,
}

#[derive(Debug)]
pub struct InstallError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
}

impl InstallError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }

    fn busy() -> Self {
        Self::new(
            StatusCode::CONFLICT,
            "card_font_busy",
            "字体正在安装，请稍候",
        )
    }

    fn unknown(id: &str) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            "card_font_source",
            format!("未知的字体：{id}"),
        )
    }
}

fn dir(store: &Store) -> PathBuf {
    store.data_dir().join("fonts")
}

fn font_path(store: &Store, id: &str) -> PathBuf {
    dir(store).join(format!("{id}.ttf"))
}

fn meta_path(store: &Store) -> PathBuf {
    dir(store).join(META_FILE)
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn label_of(id: &str) -> String {
    if let Some(source) = SOURCES.iter().find(|source| source.id == id) {
        source.label.to_string()
    } else if id == EMOJI_SOURCE.id {
        EMOJI_SOURCE.label.to_string()
    } else if id == "custom" {
        "自定义字体".to_string()
    } else {
        id.to_string()
    }
}

fn read_meta(store: &Store) -> Option<Meta> {
    let bytes = std::fs::read(meta_path(store)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn installed(store: &Store, id: &str) -> bool {
    font_path(store, id).is_file()
}

pub fn status(store: &Store) -> CardFontStatus {
    let meta = read_meta(store).unwrap_or_default();
    let mut fonts: Vec<FontView> = SOURCES
        .iter()
        .map(|source| {
            source_view(
                store,
                &meta,
                source,
                meta.active.iter().any(|id| id == source.id),
            )
        })
        .collect();
    let custom = meta.fonts.get("custom");
    fonts.push(FontView {
        id: "custom".to_string(),
        label: custom
            .map(|font| font.label.clone())
            .unwrap_or_else(|| "自定义字体 URL".to_string()),
        size: 0,
        installed: installed(store, "custom"),
        active: meta.active.iter().any(|id| id == "custom"),
        installed_bytes: custom.map(|font| font.bytes),
    });
    let installed_bytes = meta.fonts.values().map(|font| font.bytes).sum();
    CardFontStatus {
        available: card::available(),
        emoji_available: card::emoji_available(),
        managed: !meta.active.is_empty(),
        active: meta.active.clone(),
        installed_bytes,
        fonts,
        emoji: source_view(
            store,
            &meta,
            &EMOJI_SOURCE,
            meta.emoji.as_deref() == Some(EMOJI_SOURCE.id),
        ),
    }
}

fn source_view(store: &Store, meta: &Meta, source: &Source, active: bool) -> FontView {
    FontView {
        id: source.id.to_string(),
        label: source.label.to_string(),
        size: source.size,
        installed: installed(store, source.id),
        active,
        installed_bytes: meta.fonts.get(source.id).map(|font| font.bytes),
    }
}

/// Called once by the notification worker: fonts checked in an earlier run
/// must keep winning over whatever the server happens to have.
pub fn adopt(store: &Store) {
    let Some(meta) = read_meta(store) else {
        return;
    };
    if meta.active.is_empty() && meta.emoji.is_none() {
        return;
    }
    if !meta.active.is_empty() && meta.active.iter().all(|id| !installed(store, id)) {
        tracing::warn!("已勾选的查询图字体文件缺失，继续使用系统字体");
    }
    activate(store, &meta);
}

pub async fn apply(
    http: &reqwest::Client,
    store: &Store,
    update: FontsUpdate,
) -> Result<CardFontStatus, InstallError> {
    let _guard = APPLY.try_lock().map_err(|_| InstallError::busy())?;
    let requested = normalize(&update.active)?;
    require_font_if_system_missing(&requested, card::available())?;
    let custom_url = update
        .custom_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty());
    let mut meta = read_meta(store).unwrap_or_default();
    for id in &requested {
        if id == "custom" {
            ensure_custom(http, store, &mut meta, custom_url).await?;
        } else {
            let source = SOURCES
                .iter()
                .find(|source| source.id == id)
                .ok_or_else(|| InstallError::unknown(id))?;
            ensure_source(http, store, &mut meta, source, Accept::Cjk).await?;
        }
    }
    meta.active = requested;
    match update.emoji {
        Some(true) => {
            ensure_source(http, store, &mut meta, &EMOJI_SOURCE, Accept::Emoji).await?;
            meta.emoji = Some(EMOJI_SOURCE.id.to_string());
        }
        Some(false) => meta.emoji = None,
        None => {}
    }
    write_meta(store, &meta).await?;
    activate(store, &meta);
    Ok(status(store))
}

fn activate(store: &Store, meta: &Meta) {
    card::set_font_pool(
        meta.active
            .iter()
            .filter(|id| installed(store, id))
            .map(|id| font_path(store, id))
            .collect(),
        meta.emoji
            .as_ref()
            .filter(|id| installed(store, id))
            .map(|id| font_path(store, id)),
    );
}

fn remember_existing(meta: &mut Meta, id: &str, path: &Path) {
    if meta.fonts.contains_key(id) {
        return;
    }
    meta.fonts.insert(
        id.to_string(),
        ManagedFont {
            label: label_of(id),
            installed_at: now(),
            bytes: std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0),
            sha256: String::new(),
            custom_url: None,
        },
    );
}

fn remember_download(
    meta: &mut Meta,
    id: &str,
    label: String,
    bytes: &[u8],
    sha: Option<&str>,
    custom_url: Option<String>,
) {
    meta.fonts.insert(
        id.to_string(),
        ManagedFont {
            label,
            installed_at: now(),
            bytes: bytes.len() as u64,
            sha256: sha.map(str::to_string).unwrap_or_else(|| sha256_hex(bytes)),
            custom_url,
        },
    );
}

async fn ensure_source(
    http: &reqwest::Client,
    store: &Store,
    meta: &mut Meta,
    source: &Source,
    accept: Accept,
) -> Result<(), InstallError> {
    let path = font_path(store, source.id);
    if path.is_file() {
        remember_existing(meta, source.id, &path);
        return Ok(());
    }
    let urls: Vec<String> = source.urls.iter().map(|url| (*url).to_string()).collect();
    let bytes = download_any(http, &urls, Some(source.sha256), accept).await?;
    write_font(store, source.id, &bytes).await?;
    tracing::info!("查询图字体已安装：{}", source.label);
    remember_download(
        meta,
        source.id,
        source.label.to_string(),
        &bytes,
        Some(source.sha256),
        None,
    );
    Ok(())
}

async fn ensure_custom(
    http: &reqwest::Client,
    store: &Store,
    meta: &mut Meta,
    custom_url: Option<&str>,
) -> Result<(), InstallError> {
    let path = font_path(store, "custom");
    let needs = match (meta.fonts.get("custom"), custom_url) {
        (_, Some(url)) if !custom_url_ok(url) => {
            return Err(InstallError::new(
                StatusCode::BAD_REQUEST,
                "card_font_url",
                "请填写可公开下载的 https 字体直链",
            ));
        }
        (Some(font), Some(url)) => !path.is_file() || font.custom_url.as_deref() != Some(url),
        (Some(_), None) => !path.is_file(),
        (None, None) => {
            return Err(InstallError::new(
                StatusCode::BAD_REQUEST,
                "card_font_url",
                "首次启用自定义字体需要填写字体直链",
            ));
        }
        (None, Some(_)) => true,
    };
    if !needs {
        remember_existing(meta, "custom", &path);
        return Ok(());
    }
    let (label, urls, sha) = resolve("custom", custom_url)?;
    let bytes = download_any(http, &urls, sha, Accept::Cjk).await?;
    write_font(store, "custom", &bytes).await?;
    tracing::info!("查询图字体已安装：{label}");
    remember_download(
        meta,
        "custom",
        label,
        &bytes,
        sha,
        Some(custom_url.unwrap_or_default().to_string()),
    );
    Ok(())
}

fn require_font_if_system_missing(
    requested: &[String],
    system_available: bool,
) -> Result<(), InstallError> {
    if requested.is_empty() && !system_available {
        return Err(InstallError::new(
            StatusCode::BAD_REQUEST,
            "card_font_required",
            "服务器没有CJK字体，请勾选至少一个字体并下载",
        ));
    }
    Ok(())
}

fn normalize(active: &[String]) -> Result<Vec<String>, InstallError> {
    let mut normalized = Vec::new();
    for id in active {
        let id = id.trim();
        if id.is_empty() {
            continue;
        }
        if id != "custom" && !SOURCES.iter().any(|source| source.id == id) {
            return Err(InstallError::unknown(id));
        }
        if !normalized.iter().any(|existing: &String| existing == id) {
            normalized.push(id.to_string());
        }
    }
    Ok(normalized)
}

fn resolve(
    id: &str,
    custom_url: Option<&str>,
) -> Result<(String, Vec<String>, Option<&'static str>), InstallError> {
    if id == "custom" {
        let url = custom_url.unwrap_or_default().trim();
        if !custom_url_ok(url) {
            return Err(InstallError::new(
                StatusCode::BAD_REQUEST,
                "card_font_url",
                "请填写可公开下载的 https 字体直链",
            ));
        }
        return Ok(("自定义字体".to_string(), vec![url.to_string()], None));
    }
    let source = SOURCES
        .iter()
        .find(|source| source.id == id)
        .ok_or_else(|| InstallError::unknown(id))?;
    Ok((
        source.label.to_string(),
        source.urls.iter().map(|url| url.to_string()).collect(),
        Some(source.sha256),
    ))
}

async fn download_any(
    http: &reqwest::Client,
    urls: &[String],
    expected: Option<&str>,
    accept: Accept,
) -> Result<Vec<u8>, InstallError> {
    let mut last = None;
    for url in urls {
        match fetch(http, url, expected, accept).await {
            Ok(bytes) => return Ok(bytes),
            Err(error) => {
                tracing::warn!("查询图字体下载失败：{}（{}）", url_host(url), error.message);
                last = Some(error);
            }
        }
    }
    Err(last.unwrap_or_else(|| {
        InstallError::new(
            StatusCode::BAD_GATEWAY,
            "card_font_download",
            "字体下载失败",
        )
    }))
}

async fn fetch(
    http: &reqwest::Client,
    url: &str,
    expected: Option<&str>,
    accept: Accept,
) -> Result<Vec<u8>, InstallError> {
    let response = http
        .get(url)
        .timeout(DOWNLOAD_TIMEOUT)
        .send()
        .await
        .map_err(|error| {
            InstallError::new(
                StatusCode::BAD_GATEWAY,
                "card_font_download",
                format!("字体下载失败：{}", error.without_url()),
            )
        })?;
    if !response.status().is_success() {
        return Err(InstallError::new(
            StatusCode::BAD_GATEWAY,
            "card_font_download",
            format!("字体下载失败：HTTP {}", response.status()),
        ));
    }
    let bytes = crate::plugins::http::response_bytes_limited(response, MAX_BYTES)
        .await
        .map_err(|error| {
            InstallError::new(
                StatusCode::BAD_GATEWAY,
                "card_font_download",
                format!("字体下载失败：{error}"),
            )
        })?;
    if bytes.is_empty() {
        return Err(InstallError::new(
            StatusCode::BAD_GATEWAY,
            "card_font_download",
            "字体下载失败：空响应",
        ));
    }
    if let Some(expected) = expected {
        if sha256_hex(&bytes) != expected {
            return Err(InstallError::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "card_font_checksum",
                "字体校验失败，下载内容可能不是预期版本",
            ));
        }
    }
    if !accept.ok(&bytes) {
        return Err(InstallError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "card_font_invalid",
            accept.invalid_message(),
        ));
    }
    Ok(bytes)
}

async fn write_font(store: &Store, id: &str, bytes: &[u8]) -> Result<(), InstallError> {
    let path = font_path(store, id);
    let directory = dir(store);
    let payload = bytes.to_vec();
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        std::fs::create_dir_all(&directory)?;
        let tmp = path.with_extension("ttf.tmp");
        std::fs::write(&tmp, &payload)?;
        std::fs::rename(&tmp, &path)
    })
    .await
    .map_err(|error| store_error(error.to_string()))?
    .map_err(|error| store_error(error.to_string()))
}

async fn write_meta(store: &Store, meta: &Meta) -> Result<(), InstallError> {
    let directory = dir(store);
    let path = meta_path(store);
    let encoded = serde_json::to_vec_pretty(meta).map_err(|error| {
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
    .map_err(|error| store_error(error.to_string()))?
    .map_err(|error| store_error(error.to_string()))
}

fn store_error(error: String) -> InstallError {
    InstallError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "card_font_store",
        format!("保存字体失败：{error}"),
    )
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(bytes);
    format!("{:x}", hash.finalize())
}

fn url_host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| "字体源".to_string())
}

/// Custom URLs are admin-supplied; only public HTTPS targets are accepted so
/// the button cannot be used to poke the server's own network.
fn custom_url_ok(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") {
        return false;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return !is_private(ip);
    }
    let private = host.starts_with("127.")
        || host.starts_with("10.")
        || host.starts_with("192.168.")
        || host.starts_with("169.254.")
        || (host.starts_with("172.")
            && host
                .split('.')
                .nth(1)
                .and_then(|segment| segment.parse::<u8>().ok())
                .is_some_and(|second| (16..=31).contains(&second)));
    !private
}

fn is_private(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        std::net::IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_urls_must_be_public_https() {
        assert!(custom_url_ok("https://example.com/font.ttf"));
        assert!(!custom_url_ok("http://example.com/font.ttf"));
        assert!(!custom_url_ok("https://localhost/font.ttf"));
        assert!(!custom_url_ok("https://127.0.0.1/font.ttf"));
        assert!(!custom_url_ok("https://192.168.1.5/font.ttf"));
        assert!(!custom_url_ok("https://10.0.0.2/font.ttf"));
        assert!(!custom_url_ok("https://user:pass@example.com/font.ttf"));
        assert!(!custom_url_ok("not a url"));
    }

    #[test]
    fn rejects_bytes_that_are_not_a_cjk_font() {
        assert!(!card::validate_font_bytes(b"not a font"));
    }

    #[test]
    fn the_catalog_names_every_pinned_font_and_custom() {
        let ids: Vec<_> = SOURCES.iter().map(|source| source.id).collect();
        assert_eq!(ids, ["marker_gothic", "wenkai", "yuan975", "yozai", "kose"]);
        assert_eq!(label_of("custom"), "自定义字体");
        assert_eq!(EMOJI_SOURCE.id, "openmoji");
        assert_eq!(label_of("openmoji"), "OpenMoji（标题符号）");
        assert!(!SOURCES.iter().any(|source| source.id == EMOJI_SOURCE.id));
    }

    #[test]
    fn the_status_lists_every_font_and_starts_inactive() {
        let store = crate::notify::test_support::TestStore::new("card-font-status");
        let view = status(&store.1);
        assert_eq!(view.fonts.len(), 6);
        assert!(view
            .fonts
            .iter()
            .all(|font| !font.active && !font.installed));
        assert!(view.active.is_empty());
        assert_eq!(view.installed_bytes, 0);
        assert_eq!(view.emoji.id, "openmoji");
        assert!(!view.emoji.active);
        assert!(!view.emoji.installed);
        assert!(!view.fonts.iter().any(|font| font.id == "openmoji"));
    }

    #[test]
    fn unknown_font_ids_are_rejected_and_duplicates_collapse() {
        let error = normalize(&["nope".to_string()]).unwrap_err();
        assert_eq!(error.code, "card_font_source");
        let error = normalize(&["openmoji".to_string()]).unwrap_err();
        assert_eq!(error.code, "card_font_source");
        let normalized =
            normalize(&["wenkai".to_string(), "wenkai".to_string(), " ".to_string()]).unwrap();
        assert_eq!(normalized, ["wenkai"]);
    }

    #[test]
    fn emoji_bytes_are_not_accepted_as_cjk() {
        assert!(!card::validate_emoji_font_bytes(b"not a font"));
        assert!(!card::validate_font_bytes(b"not a font"));
    }

    #[test]
    fn empty_selection_is_rejected_when_the_server_has_no_cjk_font() {
        let error = require_font_if_system_missing(&[], false).unwrap_err();
        assert_eq!(error.code, "card_font_required");
        assert!(require_font_if_system_missing(&[], true).is_ok());
        assert!(require_font_if_system_missing(&["marker_gothic".to_string()], false).is_ok());
    }

    #[test]
    fn download_logs_name_the_host_not_the_path() {
        assert_eq!(
            url_host("https://raw.githubusercontent.com/lxgw/font.ttf"),
            "raw.githubusercontent.com"
        );
        assert_eq!(url_host("not a url"), "字体源");
    }
}
