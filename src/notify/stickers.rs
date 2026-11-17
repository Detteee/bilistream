//! Local content-addressed sticker packs and per-reply scoped catalogs.
//! Pack resources use the AstrBot interchange format; QQ delivery stays native.
mod archive;
pub(crate) mod bilibili;
mod community;
pub mod generated;
pub(crate) mod plugin;
mod protocol;
pub(crate) mod references;
pub mod understand;
pub(crate) use archive::text_members as read_text_archive;
pub(crate) use community::download_source;
pub use community::{
    community_index, community_index_view, CommunityIndexMeta, CommunityIndexView, CommunityPack,
    CommunitySourceMeta, Source,
};
pub use protocol::{export_pack, import_archive, Category, PackManifest, MAX_ARCHIVE_BYTES};
pub(crate) use protocol::{import_archive_file, MAX_COMMUNITY_ARCHIVE_BYTES};

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{self, Cursor};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::storage::Store;
use serde::{Deserialize, Serialize};

pub const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
pub const MAX_FILES: usize = 2000;
pub const MAX_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_PACKS: usize = 64;
pub const MAX_CATEGORIES: usize = 128;
pub const MAX_NAME_CHARS: usize = 12;
pub const MAX_LABEL_CHARS: usize = 64;
pub const MAX_TAGS: usize = 4;
pub const MAX_TAG_CHARS: usize = 8;
pub const MAX_KEY_CHARS: usize = 129;
pub const PROMPT_NAMES: usize = 32;
pub const PROMPT_CHARS: usize = 2400;
pub const LOCAL_PACK: &str = "local";
const LEGACY_CATEGORY: &str = "legacy";
const DIR: &str = "stickers";
const MANIFEST: &str = "stickers.json";
const MAX_MANIFEST_BYTES: usize = 8 * 1024 * 1024;
static MUTATION: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Item {
    pub name: String,
    pub file: String,
    pub bytes: u64,
    pub sha256: String,
    pub at: u64,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub id: String,
    #[serde(default = "local_pack")]
    pub pack_id: String,
    #[serde(default = "legacy_category")]
    pub category: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub understanding: Option<understand::ReviewedMeaning>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated: Option<generated::Membership>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reference_only: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    #[serde(default, skip_serializing_if = "zero")]
    pub state_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) plugin_owner: Option<plugin::Membership>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Asset {
    file: String,
    bytes: u64,
    sha256: String,
}

fn zero(value: &u64) -> bool {
    *value == 0
}
impl From<&Item> for Asset {
    fn from(item: &Item) -> Self {
        Self {
            file: item.file.clone(),
            bytes: item.bytes,
            sha256: item.sha256.clone(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pack {
    pub manifest: PackManifest,
    pub enabled: bool,
    pub at: u64,
    #[serde(default)]
    pub maintainer: Option<String>,
    #[serde(default)]
    pub(super) resources: BTreeMap<String, Asset>,
}
impl Pack {
    pub fn preview_file(&self) -> Option<&str> {
        self.resources
            .values()
            .next()
            .map(|asset| asset.file.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rules {
    pub default_packs: Vec<String>,
    #[serde(default)]
    pub groups: BTreeMap<u32, Vec<String>>,
}
impl Default for Rules {
    fn default() -> Self {
        Self {
            default_packs: vec![local_pack()],
            groups: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Library {
    #[serde(default = "legacy_version")]
    version: u32,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub items: Vec<Item>,
    #[serde(default)]
    pub packs: Vec<Pack>,
    #[serde(default)]
    pub rules: Rules,
    #[serde(default)]
    pub pending: Vec<understand::PendingImage>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) generated_artifacts: Vec<generated::Artifact>,
}
impl Default for Library {
    fn default() -> Self {
        Self {
            version: 3,
            revision: 0,
            items: Vec::new(),
            packs: vec![local_default()],
            rules: Rules::default(),
            pending: Vec::new(),
            generated_artifacts: Vec::new(),
        }
    }
}
fn local_pack() -> String {
    LOCAL_PACK.into()
}
fn legacy_category() -> String {
    LEGACY_CATEGORY.into()
}
fn legacy_version() -> u32 {
    1
}
fn local_default() -> Pack {
    Pack {
        manifest: PackManifest::local(
            LOCAL_PACK,
            "本地收藏",
            LEGACY_CATEGORY,
            "按原来的名字或标签选择表情",
        ),
        enabled: true,
        at: 0,
        maintainer: None,
        resources: BTreeMap::new(),
    }
}

#[derive(Debug)]
pub enum Error {
    Unsupported,
    TooLarge,
    Full,
    Total,
    Name(&'static str),
    Tag(&'static str),
    Invalid(String),
    Conflict,
    RevisionConflict,
    NotFound,
    Corrupt,
    Network(String),
    Io(io::Error),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => f.write_str("图片无法读取，只收有效的 PNG / JPEG / GIF / WebP"),
            Self::TooLarge => {
                f.write_str("单张图片最多 8 MiB，边长最多 16384 像素，总像素最多 3200 万")
            }
            Self::Full => f.write_str("图库最多 2000 张图片、64 个包，每包最多 128 个分类"),
            Self::Total => f.write_str("图库总量不能超过 512 MiB"),
            Self::Name(why) | Self::Tag(why) => f.write_str(why),
            Self::Invalid(why) | Self::Network(why) => f.write_str(why),
            Self::Conflict => {
                f.write_str("这个表情包已存在，请先导出或换一个包标识；不会覆盖已有修改")
            }
            Self::RevisionConflict => {
                f.write_str("图库已被其他操作更新，请刷新后重试；未保存的内容仍可保留")
            }
            Self::NotFound => f.write_str("表情包、分类或图片已不存在，请刷新后重试"),
            Self::Corrupt => f.write_str("图库清单或图片损坏，请恢复备份后重试；原数据未覆盖"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}
impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported_type",
            Self::TooLarge => "too_large",
            Self::Full => "gallery_full",
            Self::Total => "gallery_total",
            Self::Name(_) => "invalid_name",
            Self::Tag(_) => "invalid_tag",
            Self::Invalid(_) => "invalid_pack",
            Self::Conflict => "pack_exists",
            Self::RevisionConflict => "revision_conflict",
            Self::NotFound => "sticker_missing",
            Self::Corrupt => "gallery_corrupt",
            Self::Network(_) => "sticker_download",
            Self::Io(_) => "io",
        }
    }
}
impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}
fn invalid(message: &str) -> Error {
    Error::Invalid(message.into())
}
fn dir(store: &Store) -> PathBuf {
    store.data_dir().join(DIR)
}
fn manifest_path(store: &Store) -> PathBuf {
    store.data_dir().join(MANIFEST)
}
fn now() -> u64 {
    crate::storage::now()
}

pub fn library(store: &Store) -> Result<Library, Error> {
    let bytes = match fs::read(manifest_path(store)) {
        Ok(bytes) if bytes.len() <= MAX_MANIFEST_BYTES => bytes,
        Ok(_) => return Err(Error::Corrupt),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Library::default()),
        Err(error) => return Err(error.into()),
    };
    let raw: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| Error::Corrupt)?;
    if !raw.get("items").is_some_and(serde_json::Value::is_array) {
        return Err(Error::Corrupt);
    }
    if (raw.get("version").is_none() || raw.get("version") == Some(&serde_json::json!(1)))
        && (raw.get("packs").is_some() || raw.get("rules").is_some())
    {
        return Err(Error::Corrupt);
    }
    if matches!(
        raw.get("version").and_then(serde_json::Value::as_u64),
        Some(2..=6)
    ) && (!raw.get("packs").is_some_and(serde_json::Value::is_array)
        || !raw.get("rules").is_some_and(serde_json::Value::is_object))
    {
        return Err(Error::Corrupt);
    }
    // v3 is the compatibility fence for group-private learned memberships.
    // A downgraded version field must never turn them into ordinary pack items.
    if !matches!(raw["version"].as_u64(), Some(3..=6))
        && (raw
            .get("pending")
            .is_some_and(|value| value.as_array().is_none_or(|rows| !rows.is_empty()))
            || raw["items"].as_array().is_some_and(|items| {
                items.iter().any(|item| {
                    item.get("understanding")
                        .is_some_and(|value| !value.is_null())
                })
            }))
    {
        return Err(Error::Corrupt);
    }
    if !matches!(raw["version"].as_u64(), Some(4..=6))
        && (raw
            .get("generated_artifacts")
            .is_some_and(|value| value.as_array().is_none_or(|rows| !rows.is_empty()))
            || raw["items"].as_array().is_some_and(|items| {
                items
                    .iter()
                    .any(|item| item.get("generated").is_some_and(|value| !value.is_null()))
            }))
    {
        return Err(Error::Corrupt);
    }
    if !matches!(raw["version"].as_u64(), Some(5 | 6))
        && raw["items"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["reference_only"] == true))
    {
        return Err(Error::Corrupt);
    }
    if raw["version"].as_u64() != Some(6)
        && raw["items"].as_array().is_some_and(|items| {
            items.iter().any(|item| {
                item.get("plugin_owner")
                    .is_some_and(|owner| !owner.is_null())
                    || item["disabled"] == true
                    || item["state_revision"]
                        .as_u64()
                        .is_some_and(|revision| revision > 0)
            })
        })
    {
        return Err(Error::Corrupt);
    }
    let mut lib: Library = serde_json::from_value(raw).map_err(|_| Error::Corrupt)?;
    if lib.version == 1 {
        lib.packs = vec![local_default()];
        lib.rules = Rules::default();
        for item in &mut lib.items {
            item.pack_id = local_pack();
            item.category = legacy_category();
            item.id = membership_id(&item.pack_id, &item.category, &item.name, &item.file);
        }
    } else if !matches!(lib.version, 2..=6) || lib.packs.is_empty() && !lib.items.is_empty() {
        return Err(Error::Corrupt);
    }
    let mut ids = HashSet::new();
    let mut pack_ids = HashSet::new();
    for pack in &lib.packs {
        if !pack_ids.insert(&pack.manifest.id)
            || protocol::validate_manifest(&pack.manifest).is_err()
        {
            return Err(Error::Corrupt);
        }
        for asset in pack.resources.values() {
            if !valid_asset(asset) {
                return Err(Error::Corrupt);
            }
        }
    }
    for item in &lib.items {
        if !ids.insert(&item.id)
            || item.id.is_empty()
            || !valid_asset(&Asset::from(item))
            || item
                .understanding
                .as_ref()
                .is_some_and(|meaning| !meaning.valid())
            || item
                .generated
                .as_ref()
                .is_some_and(|generated| !generated.valid())
            || (item.generated.is_some() && item.understanding.is_some())
            || (item.reference_only && (item.generated.is_some() || item.understanding.is_some()))
            || item.plugin_owner.as_ref().is_some_and(|owner| {
                !owner.valid_for(item)
                    || item.generated.is_some()
                    || item.understanding.is_some()
                    || item.reference_only
            })
            || !lib.packs.iter().any(|pack| {
                pack.manifest.id == item.pack_id
                    && pack.manifest.categories.contains_key(&item.category)
            })
        {
            return Err(Error::Corrupt);
        }
    }
    understand::validate_pending(&lib.pending)?;
    generated::validate(&lib.generated_artifacts)?;
    quota(&lib).map_err(|_| Error::Corrupt)?;
    Ok(lib)
}

fn valid_asset(asset: &Asset) -> bool {
    asset.sha256.len() == 64
        && asset
            .sha256
            .bytes()
            .all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch))
        && media_type(&asset.file).is_some()
        && asset.file == file_for(&asset.sha256, ext_of(&asset.file))
        && asset.bytes > 0
        && asset.bytes <= MAX_FILE_BYTES
}
fn assets(lib: &Library) -> BTreeMap<String, Asset> {
    lib.items
        .iter()
        .map(Asset::from)
        .chain(
            lib.packs
                .iter()
                .flat_map(|pack| pack.resources.values().cloned()),
        )
        .chain(lib.pending.iter().map(|pending| pending.asset.clone()))
        .chain(
            lib.generated_artifacts
                .iter()
                .filter_map(|artifact| artifact.asset.clone()),
        )
        .map(|asset| (asset.file.clone(), asset))
        .collect()
}
fn quota(lib: &Library) -> Result<(), Error> {
    understand::pending_quota(&lib.pending)?;
    generated::quota(&lib.generated_artifacts)?;
    if lib.items.len() > MAX_FILES
        || lib.packs.len() > MAX_PACKS
        || lib
            .packs
            .iter()
            .any(|pack| pack.manifest.categories.len() > MAX_CATEGORIES)
    {
        return Err(Error::Full);
    }
    if assets(lib).values().map(|asset| asset.bytes).sum::<u64>() > MAX_TOTAL_BYTES {
        return Err(Error::Total);
    }
    Ok(())
}
fn backup_legacy(store: &Store, old: &Library) -> Result<(), Error> {
    if !matches!(old.version, 1 | 2) {
        return Ok(());
    }
    let backup = store
        .data_dir()
        .join(format!("stickers.v{}.json.bak", old.version));
    // MUTATION serializes this check and publication. An interrupted write
    // must never leave a partial .bak that the next attempt treats as complete.
    match fs::symlink_metadata(&backup) {
        Ok(meta) if meta.is_file() => return Ok(()),
        Ok(_) => return Err(Error::Corrupt),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let bytes = fs::read(manifest_path(store))?;
    crate::config::write_file_atomic(&backup, &bytes)?;
    sync_data_dir(store)?;
    Ok(())
}

fn publish<B: AsRef<[u8]>>(
    store: &Store,
    old: &Library,
    next: &mut Library,
    blobs: &[(Asset, B)],
) -> Result<(), Error> {
    publish_iter(
        store,
        old,
        next,
        blobs.iter().map(|(asset, body)| Ok((asset, body.as_ref()))),
    )
}

fn publish_iter<'a, B: AsRef<[u8]>>(
    store: &Store,
    old: &Library,
    next: &mut Library,
    blobs: impl IntoIterator<Item = Result<(&'a Asset, B), Error>>,
) -> Result<(), Error> {
    let _publication = crate::notify::llm::knowledge::replication::publication(store)?;
    publish_iter_locked(store, old, next, blobs)
}

fn publish_locked(
    store: &Store,
    old: &Library,
    next: &mut Library,
    blobs: &[(Asset, Vec<u8>)],
) -> Result<(), Error> {
    publish_iter_locked(
        store,
        old,
        next,
        blobs
            .iter()
            .map(|(asset, body)| Ok((asset, body.as_slice()))),
    )
}

fn publish_iter_locked<'a, B: AsRef<[u8]>>(
    store: &Store,
    old: &Library,
    next: &mut Library,
    blobs: impl IntoIterator<Item = Result<(&'a Asset, B), Error>>,
) -> Result<(), Error> {
    next.pending.retain(|pending| pending.expires_at > now());
    next.generated_artifacts
        .retain(|artifact| artifact.expires_at > now());
    quota(next)?;
    references::protect_pins(store, old, next)?;
    backup_legacy(store, old)?;
    next.version = if old.version == 6
        || next
            .items
            .iter()
            .any(|item| item.plugin_owner.is_some() || item.disabled || item.state_revision > 0)
    {
        6
    } else if old.version == 5 || next.items.iter().any(|item| item.reference_only) {
        5
    } else if old.version == 4
        || !next.generated_artifacts.is_empty()
        || next.items.iter().any(|item| item.generated.is_some())
    {
        4
    } else {
        3
    };
    next.revision = old.revision.checked_add(1).ok_or(Error::Corrupt)?;
    let bytes = serde_json::to_vec_pretty(next).map_err(|_| Error::Corrupt)?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(invalid("图库元信息超过 8 MiB，请缩短分类说明或拆分收藏"));
    }
    crate::notify::bot_profile::resources_changing(store)?;
    fs::create_dir_all(dir(store))?;
    let mut created = Vec::new();
    let mut committed = false;
    let write = (|| {
        for blob in blobs {
            let (asset, body) = blob?;
            let path = dir(store).join(&asset.file);
            if path.exists() {
                if read_asset(store, asset).is_none() {
                    return Err(Error::Corrupt);
                }
            } else {
                crate::config::write_file_atomic(&path, body.as_ref())?;
                created.push(path);
            }
        }
        crate::config::write_file_atomic(&manifest_path(store), &bytes)?;
        committed = true;
        sync_data_dir(store)?;
        Ok::<_, Error>(())
    })();
    if let Err(error) = write {
        // A post-rename fsync error must not remove assets now in the manifest.
        if !committed {
            for path in created {
                let _ = fs::remove_file(path);
            }
        }
        return Err(error);
    }
    let retained = assets(next);
    for file in assets(old)
        .keys()
        .filter(|file| !retained.contains_key(*file))
    {
        let _ = fs::remove_file(dir(store).join(file));
    }
    crate::notify::bot_profile::resources_changed_locked(store)?;
    Ok(())
}
fn mutate<T>(
    store: &Store,
    edit: impl FnOnce(&mut Library) -> Result<T, Error>,
) -> Result<T, Error> {
    let _guard = MUTATION.lock().unwrap_or_else(|error| error.into_inner());
    let _publication = crate::notify::llm::knowledge::replication::publication(store)?;
    let old = library(store)?;
    let mut next = old.clone();
    let result = edit(&mut next)?;
    publish_locked(store, &old, &mut next, &[])?;
    Ok(result)
}

pub fn items(store: &Store) -> Vec<Item> {
    library(store).map(|lib| lib.items).unwrap_or_default()
}
pub fn create_pack(store: &Store, id: &str, name: &str) -> Result<Pack, Error> {
    protocol::validate_id(id, false)?;
    let name = check_text(name, 128, "包名需要 1–128 个字")?;
    mutate(store, |lib| {
        if lib.packs.iter().any(|pack| pack.manifest.id == id) {
            return Err(Error::Conflict);
        }
        let pack = Pack {
            manifest: PackManifest::local(id, &name, "general", "适合日常聊天"),
            enabled: true,
            at: now(),
            maintainer: None,
            resources: BTreeMap::new(),
        };
        lib.packs.push(pack.clone());
        Ok(pack)
    })
}
pub fn edit_pack(store: &Store, id: &str, name: &str, enabled: bool) -> Result<(), Error> {
    let name = check_text(name, 128, "包名需要 1–128 个字")?;
    mutate(store, |lib| {
        let pack = lib
            .packs
            .iter_mut()
            .find(|pack| pack.manifest.id == id)
            .ok_or(Error::NotFound)?;
        pack.manifest.name = name;
        pack.enabled = enabled;
        Ok(())
    })
}
pub fn delete_pack(store: &Store, id: &str) -> Result<(), Error> {
    mutate(store, |lib| {
        if !lib.packs.iter().any(|pack| pack.manifest.id == id) {
            return Err(Error::NotFound);
        }
        lib.packs.retain(|pack| pack.manifest.id != id);
        lib.items.retain(|item| item.pack_id != id);
        lib.rules.default_packs.retain(|held| held != id);
        for rule in lib.rules.groups.values_mut() {
            rule.retain(|held| held != id);
        }
        Ok(())
    })
}
pub fn set_category(
    store: &Store,
    pack_id: &str,
    old_name: Option<&str>,
    name: &str,
    description: &str,
) -> Result<(), Error> {
    protocol::validate_id(name, true)?;
    let description = check_note(description, 2000, "分类用途说明需要 1–2000 个字")?;
    mutate(store, |lib| {
        let pack = lib
            .packs
            .iter_mut()
            .find(|pack| pack.manifest.id == pack_id)
            .ok_or(Error::NotFound)?;
        if name != old_name.unwrap_or("") && pack.manifest.categories.contains_key(name) {
            return Err(invalid("这个分类已存在"));
        }
        if let Some(old) = old_name {
            if pack.manifest.categories.remove(old).is_none() {
                return Err(Error::NotFound);
            }
            for item in &mut lib.items {
                if item.pack_id == pack_id && item.category == old {
                    item.category = name.into();
                }
            }
        }
        pack.manifest
            .categories
            .insert(name.into(), Category { description });
        Ok(())
    })
}
pub fn delete_category(store: &Store, pack_id: &str, category: &str) -> Result<(), Error> {
    mutate(store, |lib| {
        let pack = lib
            .packs
            .iter_mut()
            .find(|pack| pack.manifest.id == pack_id)
            .ok_or(Error::NotFound)?;
        if pack.manifest.categories.len() == 1 {
            return Err(invalid("每个表情包至少保留一个分类"));
        }
        if pack.manifest.categories.remove(category).is_none() {
            return Err(Error::NotFound);
        }
        lib.items
            .retain(|item| item.pack_id != pack_id || item.category != category);
        Ok(())
    })
}
pub fn set_rules(store: &Store, mut rules: Rules) -> Result<Rules, Error> {
    if rules.groups.len() > 256 || rules.groups.contains_key(&0) {
        return Err(invalid("选择有效的助手群"));
    }
    mutate(store, |lib| {
        for rule in std::iter::once(&mut rules.default_packs).chain(rules.groups.values_mut()) {
            let mut seen = HashSet::new();
            rule.retain(|id| seen.insert(id.clone()));
            if rule
                .iter()
                .any(|id| !lib.packs.iter().any(|pack| &pack.manifest.id == id))
            {
                return Err(Error::NotFound);
            }
        }
        lib.rules = rules.clone();
        Ok(rules)
    })
}
pub fn bulk_items(
    store: &Store,
    pack_id: &str,
    ids: &[String],
    target: Option<(&str, &str)>,
) -> Result<usize, Error> {
    if ids.is_empty() || ids.len() > MAX_FILES {
        return Err(invalid("先选择要整理的图片"));
    }
    mutate(store, |lib| {
        let selected: HashSet<_> = ids.iter().collect();
        if selected.iter().any(|id| {
            !lib.items
                .iter()
                .any(|item| &item.id == *id && item.pack_id == pack_id)
        }) {
            return Err(Error::NotFound);
        }
        if let Some((pack, category)) = target {
            if !lib.packs.iter().any(|held| {
                held.manifest.id == pack && held.manifest.categories.contains_key(category)
            }) {
                return Err(Error::NotFound);
            }
            for item in lib
                .items
                .iter_mut()
                .filter(|item| selected.contains(&item.id))
            {
                item.pack_id = pack.into();
                item.category = category.into();
            }
        } else {
            lib.items.retain(|item| !selected.contains(&item.id));
        }
        Ok(selected.len())
    })
}

fn image_asset(bytes: &[u8]) -> Result<Asset, Error> {
    image_asset_hashed(bytes, None)
}

fn image_asset_hashed(bytes: &[u8], sha256: Option<&str>) -> Result<Asset, Error> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(Error::TooLarge);
    }
    let ext = sniff(bytes).ok_or(Error::Unsupported)?;
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| Error::Unsupported)?;
    reader.limits(super::media::limits());
    let (width, height) = reader.into_dimensions().map_err(|_| Error::Unsupported)?;
    if !super::media::dimensions_allowed(width, height) {
        return Err(Error::TooLarge);
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| Error::Unsupported)?;
    reader.limits(super::media::limits());
    reader.decode().map_err(|_| Error::Unsupported)?;
    let sha256 = match sha256 {
        Some(hash)
            if hash.len() == 64
                && hash
                    .bytes()
                    .all(|ch| ch.is_ascii_digit() || (b'a'..=b'f').contains(&ch)) =>
        {
            hash.to_owned()
        }
        Some(_) => return Err(invalid("图片内容摘要无效")),
        None => hex(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref()),
    };
    Ok(Asset {
        file: file_for(&sha256, ext),
        sha256,
        bytes: bytes.len() as u64,
    })
}

fn membership_id(pack: &str, category: &str, name: &str, file: &str) -> String {
    let digest = hex(ring::digest::digest(
        &ring::digest::SHA256,
        format!("{pack}\0{category}\0{name}\0{file}").as_bytes(),
    )
    .as_ref());
    format!("i{}", &digest[..32])
}
pub fn add_to(
    store: &Store,
    pack_id: &str,
    category: &str,
    name: &str,
    tags: &[String],
    bytes: &[u8],
) -> Result<Item, Error> {
    let name = check_text(name, MAX_LABEL_CHARS, "图片名字需要 1–64 个字")?;
    let tags = check_tags(tags)?;
    let asset = image_asset(bytes)?;
    let _guard = MUTATION.lock().unwrap_or_else(|error| error.into_inner());
    let old = library(store)?;
    let mut next = old.clone();
    if !next
        .packs
        .iter()
        .any(|pack| pack.manifest.id == pack_id && pack.manifest.categories.contains_key(category))
    {
        return Err(Error::NotFound);
    }
    if let Some(index) = next.items.iter().position(|item| {
        item.file == asset.file
            && item.name == name
            && item.pack_id == pack_id
            && item.category == category
            && item.understanding.is_none()
            && item.generated.is_none()
            && item.plugin_owner.is_none()
            && !item.reference_only
    }) {
        if !tags.is_empty() {
            next.items[index].tags = tags;
        }
        let item = next.items[index].clone();
        publish(store, &old, &mut next, &[(asset, bytes)])?;
        return Ok(item);
    }
    let mut id = membership_id(pack_id, category, &name, &asset.file);
    if next.items.iter().any(|item| item.id == id) {
        let mut random = [0; 16];
        getrandom::fill(&mut random).map_err(|_| Error::Io(io::Error::other("图片身份未生成")))?;
        id = format!("i{}", hex(&random));
    }
    let item = Item {
        id,
        name,
        file: asset.file.clone(),
        bytes: asset.bytes,
        sha256: asset.sha256.clone(),
        at: now(),
        tags,
        pack_id: pack_id.into(),
        category: category.into(),
        understanding: None,
        generated: None,
        reference_only: false,
        disabled: false,
        state_revision: 0,
        plugin_owner: None,
        source_url: None,
    };
    next.items.push(item.clone());
    publish(store, &old, &mut next, &[(asset, bytes)])?;
    Ok(item)
}
pub fn add(store: &Store, name: &str, bytes: &[u8]) -> Result<Item, Error> {
    add_with_tags(store, name, &[], bytes)
}
pub fn add_with_tags(
    store: &Store,
    name: &str,
    tags: &[String],
    bytes: &[u8],
) -> Result<Item, Error> {
    let name = check_name(name)?;
    add_to(store, LOCAL_PACK, LEGACY_CATEGORY, &name, tags, bytes)
}
pub fn set_item_tags(store: &Store, id: &str, tags: &[String]) -> Result<Option<Item>, Error> {
    let tags = check_tags(tags)?;
    mutate(store, |lib| {
        let Some(item) = lib.items.iter_mut().find(|item| item.id == id) else {
            return Ok(None);
        };
        item.tags = tags;
        Ok(Some(item.clone()))
    })
}
pub fn set_item_edit(
    store: &Store,
    id: &str,
    tags: &[String],
    disabled: Option<bool>,
    expected_revision: Option<u64>,
    current: &dyn Fn() -> bool,
) -> Result<Option<Item>, Error> {
    let tags = check_tags(tags)?;
    if disabled.is_some() && expected_revision.is_none() {
        return Err(invalid("更改图片启停状态需要原图库修订"));
    }
    mutate(store, |library| {
        if !current() || expected_revision.is_some_and(|revision| revision != library.revision) {
            return Err(Error::RevisionConflict);
        }
        let Some(item) = library.items.iter_mut().find(|item| item.id == id) else {
            return Ok(None);
        };
        item.tags = tags;
        if let Some(disabled) = disabled.filter(|disabled| *disabled != item.disabled) {
            item.state_revision = item.state_revision.checked_add(1).ok_or(Error::Corrupt)?;
            item.disabled = disabled;
        }
        let result = item.clone();
        if !current() {
            return Err(Error::RevisionConflict);
        }
        Ok(Some(result))
    })
}
pub fn set_tags(store: &Store, file: &str, tags: &[String]) -> Result<Option<Item>, Error> {
    let tags = check_tags(tags)?;
    mutate(store, |lib| {
        let Some(item) = lib
            .items
            .iter_mut()
            .find(|item| item.file == file && item.pack_id == LOCAL_PACK)
        else {
            return Ok(None);
        };
        item.tags = tags;
        Ok(Some(item.clone()))
    })
}
pub fn remove(store: &Store, file: &str) -> Result<bool, Error> {
    mutate(store, |lib| {
        let Some(index) = lib
            .items
            .iter()
            .position(|item| item.file == file && item.pack_id == LOCAL_PACK)
        else {
            return Ok(false);
        };
        lib.items.remove(index);
        Ok(true)
    })
}
fn read_asset(store: &Store, asset: &Asset) -> Option<Vec<u8>> {
    if !valid_asset(asset) {
        return None;
    }
    let path = dir(store).join(&asset.file);
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() != asset.bytes {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    (hex(ring::digest::digest(&ring::digest::SHA256, &bytes).as_ref()) == asset.sha256)
        .then_some(bytes)
}
pub fn read(store: &Store, file: &str) -> Option<(Vec<u8>, &'static str)> {
    let mut lib = library(store).ok()?;
    lib.generated_artifacts.clear();
    lib.items.retain(|item| {
        item.generated
            .as_ref()
            .is_none_or(|scope| generated::visible(store, Some(scope), Some(scope.local_id)))
    });
    let asset = assets(&lib).remove(file)?;
    Some((read_asset(store, &asset)?, media_type(file)?))
}

/// An immutable candidate map: a category key cannot escape its selected packs.
#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub keys: Vec<String>,
    pub hints: Vec<String>,
    local_id: Option<u32>,
    candidates: BTreeMap<String, Vec<Item>>,
    plugin_snapshots: BTreeMap<String, plugin::Snapshot>,
}
impl Catalog {
    fn offer(&mut self, key: String, hint: String, candidates: Vec<Item>) {
        if key.is_empty()
            || key.chars().count() > MAX_KEY_CHARS
            || key.contains(['[', ']', '\n', '\r'])
            || candidates.is_empty()
            || self.keys.len() >= PROMPT_NAMES
            || self.candidates.contains_key(&key)
        {
            return;
        }
        let hint = format!(
            "{key} — {}",
            hint.chars()
                .map(|ch| if ch.is_control() { ' ' } else { ch })
                .take(120)
                .collect::<String>()
        );
        if self
            .hints
            .iter()
            .map(|line| line.chars().count() + 3)
            .sum::<usize>()
            + hint.chars().count()
            + 3
            > PROMPT_CHARS
        {
            return;
        }
        self.keys.push(key.clone());
        self.hints.push(hint);
        self.candidates.insert(key, candidates);
    }
    pub fn pick(&self, key: &str) -> Option<Item> {
        pick_rotating(self.candidates.get(key)?.iter().cloned())
    }
    pub fn read(&self, store: &Store, key: &str) -> Option<(Item, Vec<u8>)> {
        let item = self.pick(key)?;
        if !self.item_current(store, &item) {
            return None;
        }
        let bytes = read_asset(store, &Asset::from(&item))?;
        Some((item, bytes))
    }
    pub(crate) fn item_current(&self, store: &Store, item: &Item) -> bool {
        let Ok(current) = library(store) else {
            return false;
        };
        if !current.items.contains(item)
            || item.reference_only
            || item.disabled
            || !pack_selected(&current, self.local_id, &item.pack_id)
            || item
                .understanding
                .as_ref()
                .is_some_and(|meaning| Some(meaning.local_id) != self.local_id)
            || !generated::visible(store, item.generated.as_ref(), self.local_id)
        {
            return false;
        }
        if item.plugin_owner.is_some() {
            return self
                .plugin_snapshots
                .get(&item.id)
                .is_some_and(|captured| plugin::snapshot(store, item).as_ref() == Some(captured));
        }
        true
    }
}
pub fn catalog(store: &Store, local_id: Option<u32>) -> Catalog {
    catalog_for(store, local_id, "")
}

fn pack_selected(lib: &Library, local_id: Option<u32>, pack_id: &str) -> bool {
    let selected = local_id
        .and_then(|id| lib.rules.groups.get(&id))
        .unwrap_or(&lib.rules.default_packs);
    selected.iter().any(|id| id == pack_id)
        && lib
            .packs
            .iter()
            .any(|pack| pack.manifest.id == pack_id && pack.enabled)
}

pub fn catalog_for(store: &Store, local_id: Option<u32>, query: &str) -> Catalog {
    let Ok(mut lib) = library(store) else {
        return Catalog::default();
    };
    let mut plugin_snapshots = BTreeMap::new();
    lib.items.retain(|item| {
        if item.disabled {
            return false;
        }
        if item.plugin_owner.is_none() {
            return true;
        }
        if let Some(snapshot) = plugin::snapshot(store, item) {
            plugin_snapshots.insert(item.id.clone(), snapshot);
            true
        } else {
            false
        }
    });
    let selected = local_id
        .and_then(|id| lib.rules.groups.get(&id))
        .unwrap_or(&lib.rules.default_packs);
    let mut out = Catalog {
        local_id,
        plugin_snapshots,
        ..Catalog::default()
    };
    for item in lib
        .items
        .iter()
        .filter(|item| item.generated.is_some() && !item.reference_only)
    {
        if generated::visible(store, item.generated.as_ref(), local_id)
            && pack_selected(&lib, local_id, &item.pack_id)
            && dir(store).join(&item.file).is_file()
        {
            out.offer(
                format!("item:{}", item.id),
                format!("{} / 本群管理员收录", item.name),
                vec![item.clone()],
            );
        }
    }
    let query = understand::terms(query);
    let mut learned = lib
        .items
        .iter()
        .filter_map(|item| {
            let meaning = item.understanding.as_ref()?;
            if item.reference_only
                || Some(meaning.local_id) != local_id
                || !pack_selected(&lib, local_id, &item.pack_id)
                || !dir(store).join(&item.file).is_file()
            {
                return None;
            }
            let score = understand::score(item, &query);
            (score > 0).then_some((score, item))
        })
        .collect::<Vec<_>>();
    learned.sort_by(|(left_score, left), (right_score, right)| {
        right_score
            .cmp(left_score)
            .then_with(|| left.id.cmp(&right.id))
    });
    for (_, item) in learned.into_iter().take(understand::MAX_LEARNED_CANDIDATES) {
        if let Some(meaning) = &item.understanding {
            out.offer(
                format!("item:{}", item.id),
                format!(
                    "{} / 视角：{}；本群用途：{}",
                    item.name.chars().take(32).collect::<String>(),
                    meaning.perspective.label(),
                    meaning.usage.chars().take(64).collect::<String>()
                ),
                vec![item.clone()],
            );
        }
    }
    for id in selected {
        let Some(pack) = lib
            .packs
            .iter()
            .find(|pack| &pack.manifest.id == id && pack.enabled)
        else {
            continue;
        };
        let members = lib
            .items
            .iter()
            .filter(|item| {
                &item.pack_id == id
                    && !item.reference_only
                    && item.understanding.is_none()
                    && item.generated.is_none()
                    && dir(store).join(&item.file).is_file()
            })
            .cloned()
            .collect::<Vec<_>>();
        // Old names/tags remain usable, scoped to the old local pack.
        if id == LOCAL_PACK {
            for item in &members {
                for key in std::iter::once(&item.name).chain(item.tags.iter()) {
                    let named = members
                        .iter()
                        .filter(|item| &item.name == key)
                        .cloned()
                        .collect::<Vec<_>>();
                    let found = if named.is_empty() {
                        members
                            .iter()
                            .filter(|item| item.tags.contains(key))
                            .cloned()
                            .collect()
                    } else {
                        named
                    };
                    out.offer(
                        key.clone(),
                        format!("{} / 本地名字或标签", pack.manifest.name),
                        found,
                    );
                }
            }
        }
        for (category, meta) in &pack.manifest.categories {
            let candidates = members
                .iter()
                .filter(|item| &item.category == category)
                .cloned()
                .collect();
            out.offer(
                format!("{id}:{category}"),
                format!("{} / {}", pack.manifest.name, meta.description),
                candidates,
            );
        }
    }
    out
}

pub fn names(store: &Store) -> Vec<String> {
    catalog(store, None).keys
}
pub fn keys(store: &Store) -> Vec<String> {
    names(store)
}
pub fn by_name(store: &Store, name: &str) -> Option<Item> {
    pick_rotating(items(store).into_iter().filter(|item| {
        item.name == name
            && !item.reference_only
            && !item.disabled
            && item.understanding.is_none()
            && item.generated.is_none()
            && plugin::visible(store, item)
    }))
}
pub fn by_key(store: &Store, key: &str) -> Option<Item> {
    catalog(store, None).pick(key)
}
fn pick_rotating(mut found: impl Iterator<Item = Item>) -> Option<Item> {
    let first = found.next()?;
    let rest = found.collect::<Vec<_>>();
    if rest.is_empty() {
        return Some(first);
    }
    let mut bytes = [0u8; 8];
    let pick = if getrandom::fill(&mut bytes).is_ok() {
        (u64::from_le_bytes(bytes) % (rest.len() as u64 + 1)) as usize
    } else {
        0
    };
    std::iter::once(first).chain(rest).nth(pick)
}
fn check_name(name: &str) -> Result<String, Error> {
    check_text(name, MAX_NAME_CHARS, "名字需要 1–12 个字，不能含控制字符")
        .map_err(|_| Error::Name("名字需要 1–12 个字，不能含控制字符"))
}
fn check_text(raw: &str, max: usize, message: &'static str) -> Result<String, Error> {
    let raw = raw.trim();
    if raw.is_empty() || raw.chars().count() > max || raw.chars().any(char::is_control) {
        return Err(invalid(message));
    }
    Ok(raw.into())
}
fn check_note(raw: &str, max: usize, message: &'static str) -> Result<String, Error> {
    let raw = raw.trim();
    if raw.is_empty()
        || raw.chars().count() > max
        || raw
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return Err(invalid(message));
    }
    Ok(raw.into())
}
fn sync_data_dir(store: &Store) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::File::open(store.data_dir())?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = store;
    }
    Ok(())
}
fn check_tags(tags: &[String]) -> Result<Vec<String>, Error> {
    let mut out = Vec::new();
    for tag in tags {
        let tag = tag.trim();
        if tag.is_empty() {
            continue;
        }
        if tag.chars().any(char::is_control) || tag.chars().count() > MAX_TAG_CHARS {
            return Err(Error::Tag("每个标签最多 8 个字，不能含控制字符"));
        }
        if !out.iter().any(|held| held == tag) {
            out.push(tag.into());
        }
    }
    if out.len() > MAX_TAGS {
        return Err(Error::Tag("标签最多 4 个"));
    }
    Ok(out)
}
fn file_for(sha256: &str, ext: &str) -> String {
    format!("{}.{ext}", &sha256[..32.min(sha256.len())])
}
fn ext_of(file: &str) -> &str {
    file.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("")
}
pub fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpeg")
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some("gif")
    } else if bytes.len() > 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}
pub fn media_type(file: &str) -> Option<&'static str> {
    match ext_of(file) {
        "png" => Some("image/png"),
        "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
pub fn dir_of(store: &Store) -> &Path {
    store.data_dir()
}

#[cfg(test)]
mod legacy_tests;
#[cfg(test)]
mod tests;
