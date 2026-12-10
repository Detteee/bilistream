//! AstrBot base-pack ZIP interchange. Parsing completes before any publication.
use super::{Asset, Error, Item, Pack, Source, Store, MAX_CATEGORIES};
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Cursor, Read, Seek, Write};
use std::path::Path;
use zip::{write::SimpleFileOptions, ZipArchive, ZipWriter};

pub const MAX_ARCHIVE_BYTES: usize = 128 * 1024 * 1024;
pub(crate) const MAX_COMMUNITY_ARCHIVE_BYTES: usize = 512 * 1024 * 1024;
const MAX_EXPANDED_BYTES: u64 = 512 * 1024 * 1024;
const MAX_ENTRIES: usize = 5000;
const MAX_METADATA_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Category {
    pub description: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackManifest {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    pub categories: BTreeMap<String, Category>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub previews: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compat: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<serde_json::Value>,
}
impl PackManifest {
    pub(super) fn local(id: &str, name: &str, category: &str, description: &str) -> Self {
        Self {
            schema_version: 1,
            id: id.into(),
            name: name.into(),
            version: "1.0.0".into(),
            categories: BTreeMap::from([(
                category.into(),
                Category {
                    description: description.into(),
                },
            )]),
            description: None,
            author: None,
            license: None,
            homepage: None,
            icon: None,
            previews: Vec::new(),
            tags: Vec::new(),
            source: None,
            compat: None,
            extensions: None,
        }
    }
}
pub(super) fn validate_id(id: &str, category: bool) -> Result<(), Error> {
    if category {
        if id.is_empty()
            || id.len() > 64
            || !id.chars().next().is_some_and(char::is_alphanumeric)
            || id.ends_with('.')
            || !id
                .chars()
                .all(|character| character.is_alphanumeric() || "._-".contains(character))
        {
            return Err(super::invalid(
                "分类名使用汉字、字母、数字、点、下划线或短横线，最多 64 字节",
            ));
        }
        return Ok(());
    }
    if !(2..=64).contains(&id.len())
        || id.ends_with('.')
        || !id
            .bytes()
            .next()
            .is_some_and(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
        || !id
            .bytes()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || b"._-".contains(&ch))
    {
        return Err(super::invalid(
            "包标识使用 2–64 位小写字母、数字、点、下划线或短横线，以字母或数字开头",
        ));
    }
    Ok(())
}
pub(super) fn relative_path(path: &str) -> Result<(), Error> {
    if path.is_empty()
        || path.len() > 512
        || path.starts_with('/')
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(super::invalid(
            "资源路径必须在包内，不能含绝对路径、反斜杠或 ..",
        ));
    }
    Ok(())
}
pub(super) fn validate_manifest(manifest: &PackManifest) -> Result<(), Error> {
    if manifest.schema_version != 1 {
        return Err(super::invalid("暂不支持这个表情包清单版本"));
    }
    validate_id(&manifest.id, false)?;
    super::check_text(&manifest.name, 128, "表情包需要 1–128 字的名称")?;
    super::check_text(&manifest.version, 64, "表情包需要版本标识")?;
    if manifest.categories.is_empty() || manifest.categories.len() > MAX_CATEGORIES {
        return Err(super::invalid("每包需要 1–128 个分类"));
    }
    for (id, category) in &manifest.categories {
        validate_id(id, true)?;
        super::check_note(
            &category.description,
            2000,
            "每个分类需要用途说明，最多 2000 字",
        )?;
    }
    for (value, max) in [
        (&manifest.description, 2000),
        (&manifest.author, 128),
        (&manifest.license, 256),
        (&manifest.homepage, 2048),
    ] {
        if let Some(value) = value {
            super::check_note(value, max, "表情包元信息为空或过长")?;
        }
    }
    if let Some(homepage) = &manifest.homepage {
        if reqwest::Url::parse(homepage).is_err() {
            return Err(super::invalid("表情包主页地址无效"));
        }
    }
    if manifest.tags.len() > 32 || manifest.previews.len() > 32 {
        return Err(super::invalid("预览或标签最多 32 项"));
    }
    let mut seen = HashSet::new();
    for tag in &manifest.tags {
        super::check_text(tag, 64, "标签需要 1–64 个字")?;
        if !seen.insert(tag) {
            return Err(super::invalid("表情包标签重复"));
        }
    }
    seen.clear();
    for path in manifest.icon.iter().chain(manifest.previews.iter()) {
        relative_path(path)?;
    }
    for path in &manifest.previews {
        if !seen.insert(path) {
            return Err(super::invalid("表情包预览重复"));
        }
    }
    if let Some(source) = &manifest.source {
        source.validate()?;
    }
    if manifest
        .compat
        .as_ref()
        .is_some_and(|value| !value.is_object())
        || manifest
            .extensions
            .as_ref()
            .is_some_and(|value| !value.is_object())
    {
        return Err(super::invalid("扩展声明必须是对象"));
    }
    Ok(())
}
fn zip_error(_: zip::result::ZipError) -> Error {
    super::invalid("ZIP 无法读取或已损坏")
}
fn read_entry<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    index: usize,
    max: u64,
) -> Result<Vec<u8>, Error> {
    let mut file = archive.by_index(index).map_err(zip_error)?;
    if file.size() > max {
        return Err(super::invalid("ZIP 中的文件超过容量上限"));
    }
    let expected = file.size();
    let mut bytes = vec![0; expected as usize];
    file.read_exact(&mut bytes)
        .map_err(|_| super::invalid("ZIP 中的文件损坏或无法读取"))?;
    let mut extra = [0; 1];
    if file
        .read(&mut extra)
        .map_err(|_| super::invalid("ZIP 中的文件损坏或无法读取"))?
        != 0
    {
        return Err(super::invalid("ZIP 条目长度与声明不符"));
    }
    Ok(bytes)
}

struct PreparedBlob {
    asset: Asset,
    index: usize,
}

struct Prepared {
    pack: Pack,
    items: Vec<Item>,
    blobs: Vec<PreparedBlob>,
}
fn prepare<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    source: Option<&Source>,
    expected_id: Option<&str>,
    max_expanded: u64,
) -> Result<Prepared, Error> {
    if let Some(source) = source {
        source.validate()?;
    }
    if archive.len() > MAX_ENTRIES {
        return Err(super::invalid("ZIP 中的文件过多"));
    }
    let mut names = BTreeMap::new();
    let mut expanded = 0u64;
    let mut manifests = Vec::new();
    for index in 0..archive.len() {
        let file = archive.by_index(index).map_err(zip_error)?;
        let name = file.name().strip_suffix('/').unwrap_or(file.name());
        relative_path(name)?;
        if file.enclosed_name().is_none()
            || file
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            return Err(super::invalid("ZIP 不能包含越界路径或符号链接"));
        }
        expanded = expanded
            .checked_add(file.size())
            .ok_or_else(|| super::invalid("ZIP 解压后过大"))?;
        if expanded > max_expanded {
            return Err(super::invalid(&format!(
                "ZIP 解压后最多 {} MiB",
                max_expanded / (1024 * 1024)
            )));
        }
        if file.is_dir() && file.size() != 0 {
            return Err(super::invalid("ZIP 目录条目不能含有文件内容"));
        }
        if names.insert(name.to_string(), index).is_some() {
            return Err(super::invalid("ZIP 中的资源路径重复"));
        }
        if !file.is_dir() && (name == "manifest.json" || name.ends_with("/manifest.json")) {
            manifests.push(name.strip_suffix("manifest.json").unwrap_or("").to_string());
        }
    }
    for path in names.keys() {
        let mut parent = path.as_str();
        while let Some((prefix, _)) = parent.rsplit_once('/') {
            if let Some(index) = names.get(prefix) {
                if !archive.by_index(*index).map_err(zip_error)?.is_dir() {
                    return Err(super::invalid("ZIP 文件和目录路径冲突"));
                }
            }
            parent = prefix;
        }
    }
    if let Some(source) = source {
        manifests.retain(|root| {
            let root = root.trim_end_matches('/');
            if source.subpath == "." {
                !root.contains('/')
            } else {
                root == source.subpath
                    || root
                        .split_once('/')
                        .is_some_and(|(_, rest)| rest == source.subpath)
            }
        });
    }
    if manifests.len() != 1 {
        return Err(super::invalid(
            "ZIP 需要包含一份 manifest.json 和同目录的 memes/；多个包请分别导入",
        ));
    }
    let root = &manifests[0];
    let manifest_index = *names
        .get(&format!("{root}manifest.json"))
        .ok_or(Error::NotFound)?;
    let manifest_bytes = read_entry(archive, manifest_index, MAX_METADATA_BYTES)?;
    let mut checked = HashSet::from([manifest_index]);
    // Some official archives include a UTF-8 BOM. Only normalize that exact
    // import prefix; invalid UTF-8 and stored catalog parsing remain strict.
    let mut raw: serde_json::Value = serde_json::from_slice(
        manifest_bytes
            .strip_prefix(&[0xef, 0xbb, 0xbf])
            .unwrap_or(&manifest_bytes),
    )
    .map_err(|_| super::invalid("manifest.json 不是有效的 UTF-8 JSON"))?;
    // The official base pack predates this field. Normalize only imported
    // manifests; a stored catalog still requires its explicit version.
    if let Some(object) = raw.as_object_mut() {
        object
            .entry("schema_version")
            .or_insert(serde_json::json!(1));
    }
    // Official packs retain this older extra field. Keep it in local metadata,
    // while the exported manifest follows the interchange schema.
    let maintainer = raw
        .as_object_mut()
        .and_then(|object| object.remove("maintainer"))
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| super::invalid("维护者署名无效"))
                .and_then(|text| super::check_text(text, 128, "维护者署名需要 1–128 个字"))
        })
        .transpose()?;
    // The plugin's older exporters used category strings; export canonical objects.
    if let Some(categories) = raw
        .get_mut("categories")
        .and_then(serde_json::Value::as_object_mut)
    {
        for value in categories.values_mut() {
            if let Some(description) = value.as_str() {
                *value = serde_json::json!({"description":description});
            }
        }
    }
    let mut manifest: PackManifest = serde_json::from_value(raw)
        .map_err(|_| super::invalid("表情包清单字段不完整或不符合协议"))?;
    validate_manifest(&manifest)?;
    if expected_id.is_some_and(|id| id != manifest.id) {
        return Err(super::invalid("社区来源与包标识不一致，未安装"));
    }
    if let Some(source) = source {
        manifest.source = Some(source.clone());
    }
    // Semantic extensions are optional. This importer exchanges the base images.
    if let Some(extensions) = manifest
        .extensions
        .as_mut()
        .and_then(serde_json::Value::as_object_mut)
    {
        extensions.remove("semantic");
    }
    let mut items = Vec::new();
    let mut blobs = Vec::new();
    let memes_root = format!("{root}memes/");
    let mut has_memes = names.contains_key(&format!("{root}memes"));
    for (path, index) in &names {
        let Some(relative) = path.strip_prefix(&memes_root) else {
            continue;
        };
        has_memes = true;
        if archive.by_index(*index).map_err(zip_error)?.is_dir() {
            continue;
        }
        let parts: Vec<_> = relative.split('/').collect();
        if parts.len() != 2 || !manifest.categories.contains_key(parts[0]) {
            return Err(super::invalid(
                "图片需要位于 memes/已声明分类/文件名，不能再嵌套目录",
            ));
        }
        let extension = parts[1]
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .unwrap_or_default();
        if !["png", "jpg", "jpeg", "gif", "webp"].contains(&extension.as_str()) {
            return Err(Error::Unsupported);
        }
        let body = read_entry(archive, *index, super::MAX_FILE_BYTES)?;
        // Imported filenames can be mislabeled. Full image validation determines
        // the content-addressed asset extension used for storage and export.
        let asset = super::image_asset(&body)?;
        let name = parts[1]
            .rsplit_once('.')
            .map(|(stem, _)| stem)
            .unwrap_or(parts[1])
            .chars()
            .take(super::MAX_LABEL_CHARS)
            .collect::<String>();
        super::check_text(&name, super::MAX_LABEL_CHARS, "图片名称无效")?;
        items.push(Item {
            id: super::membership_id(&manifest.id, parts[0], path, &asset.file),
            name,
            file: asset.file.clone(),
            bytes: asset.bytes,
            sha256: asset.sha256.clone(),
            at: super::now(),
            tags: Vec::new(),
            pack_id: manifest.id.clone(),
            category: parts[0].into(),
            understanding: None,
            generated: None,
            reference_only: false,
            disabled: false,
            state_revision: 0,
            plugin_owner: None,
            source_url: None,
        });
        checked.insert(*index);
        blobs.push(PreparedBlob {
            asset,
            index: *index,
        });
        if items.len() > super::MAX_FILES {
            return Err(Error::Full);
        }
    }
    if !has_memes {
        return Err(super::invalid("表情包缺少 memes/ 目录"));
    }
    let mut resources = BTreeMap::new();
    let paths = manifest
        .icon
        .iter()
        .chain(manifest.previews.iter())
        .cloned()
        .collect::<Vec<_>>();
    let mut replacements = BTreeMap::new();
    for path in paths {
        let index = names
            .get(&format!("{root}{path}"))
            .ok_or_else(|| super::invalid("清单引用的预览图不存在"))?;
        let body = read_entry(archive, *index, super::MAX_FILE_BYTES)?;
        let asset = super::image_asset(&body)?;
        let normalized = format!("previews/{}", asset.file);
        replacements.insert(path, normalized.clone());
        resources.insert(normalized, asset.clone());
        checked.insert(*index);
        blobs.push(PreparedBlob {
            asset,
            index: *index,
        });
    }
    for index in 0..archive.len() {
        if checked.contains(&index) {
            continue;
        }
        let mut file = archive.by_index(index).map_err(zip_error)?;
        let expected = file.size();
        let mut actual = 0u64;
        let mut buffer = [0; 64 * 1024];
        loop {
            let count = file
                .read(&mut buffer)
                .map_err(|_| super::invalid("ZIP 中的文件损坏或无法读取"))?;
            if count == 0 {
                break;
            }
            actual = actual
                .checked_add(count as u64)
                .filter(|size| *size <= expected)
                .ok_or_else(|| super::invalid("ZIP 条目长度与声明不符"))?;
        }
        if actual != expected {
            return Err(super::invalid("ZIP 条目长度与声明不符"));
        }
    }
    manifest.icon = manifest
        .icon
        .and_then(|path| replacements.get(&path).cloned());
    manifest.previews = manifest
        .previews
        .iter()
        .filter_map(|path| replacements.get(path).cloned())
        .collect();
    let mut seen = HashSet::new();
    manifest.previews.retain(|path| seen.insert(path.clone()));
    Ok(Prepared {
        pack: Pack {
            manifest,
            enabled: true,
            at: super::now(),
            maintainer,
            resources,
        },
        items,
        blobs,
    })
}

pub fn import_archive(
    store: &Store,
    bytes: &[u8],
    source: Option<&Source>,
    expected_id: Option<&str>,
) -> Result<Pack, Error> {
    import_reader(
        store,
        Cursor::new(bytes),
        source,
        expected_id,
        MAX_ARCHIVE_BYTES,
    )
}

pub(crate) fn import_archive_file(
    store: &Store,
    path: &Path,
    source: Option<&Source>,
    expected_id: Option<&str>,
) -> Result<Pack, Error> {
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(super::invalid("ZIP 需要使用普通文件"));
    }
    import_reader(
        store,
        BufReader::new(file),
        source,
        expected_id,
        MAX_COMMUNITY_ARCHIVE_BYTES,
    )
}

fn import_reader<R: Read + Seek>(
    store: &Store,
    reader: R,
    source: Option<&Source>,
    expected_id: Option<&str>,
    max_bytes: usize,
) -> Result<Pack, Error> {
    let metadata = Cell::new(true);
    let mut archive = super::archive::open(reader, &metadata, max_bytes, MAX_ENTRIES)?;
    let prepared = prepare(&mut archive, source, expected_id, MAX_EXPANDED_BYTES)?;
    publish_prepared(store, &mut archive, prepared)
}

fn read_blob<R: Read + Seek>(
    archive: &mut ZipArchive<R>,
    blob: &PreparedBlob,
) -> Result<Vec<u8>, Error> {
    let body = read_entry(archive, blob.index, super::MAX_FILE_BYTES)?;
    if body.len() as u64 != blob.asset.bytes
        || super::hex(ring::digest::digest(&ring::digest::SHA256, &body).as_ref())
            != blob.asset.sha256
    {
        return Err(super::invalid("ZIP 图片在验证后发生变化，未安装"));
    }
    Ok(body)
}

fn publish_prepared<R: Read + Seek>(
    store: &Store,
    archive: &mut ZipArchive<R>,
    prepared: Prepared,
) -> Result<Pack, Error> {
    let _guard = super::MUTATION
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let old = super::library(store)?;
    if old
        .packs
        .iter()
        .any(|pack| pack.manifest.id == prepared.pack.manifest.id)
    {
        return Err(Error::Conflict);
    }
    let mut next = old.clone();
    next.packs.push(prepared.pack.clone());
    next.items.extend(prepared.items);
    super::publish_iter(
        store,
        &old,
        &mut next,
        prepared
            .blobs
            .iter()
            .map(|blob| read_blob(archive, blob).map(|body| (&blob.asset, body))),
    )?;
    Ok(prepared.pack)
}

pub fn export_pack(store: &Store, id: &str) -> Result<Vec<u8>, Error> {
    export_pack_limited(store, id, MAX_ARCHIVE_BYTES)
}

fn export_pack_limited(store: &Store, id: &str, max_bytes: usize) -> Result<Vec<u8>, Error> {
    let _guard = super::MUTATION
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let lib = super::library(store)?;
    let pack = lib
        .packs
        .iter()
        .find(|pack| pack.manifest.id == id)
        .ok_or(Error::NotFound)?;
    let mut zip = ZipWriter::new(super::archive::BoundedWriter::new(max_bytes));
    let export_error = |_| super::invalid("导出 ZIP 超过 128 MiB，请拆分表情包后导出");
    let options = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let root = format!("{id}/");
    zip.start_file(format!("{root}manifest.json"), options)
        .map_err(export_error)?;
    zip.write_all(&serde_json::to_vec_pretty(&pack.manifest).map_err(|_| Error::Corrupt)?)
        .map_err(|_| super::invalid("导出 ZIP 超过 128 MiB，请拆分表情包后导出"))?;
    zip.add_directory(format!("{root}memes/"), options)
        .map_err(export_error)?;
    for category in pack.manifest.categories.keys() {
        zip.add_directory(format!("{root}memes/{category}/"), options)
            .map_err(export_error)?;
    }
    for item in lib.items.iter().filter(|item| {
        item.pack_id == id
            && !item.reference_only
            && !item.disabled
            && item.understanding.is_none()
            && item.generated.is_none()
            && item.plugin_owner.is_none()
    }) {
        zip.start_file(
            format!(
                "{root}memes/{}/{}.{}",
                item.category,
                item.id,
                super::ext_of(&item.file)
            ),
            options,
        )
        .map_err(export_error)?;
        zip.write_all(&super::read_asset(store, &Asset::from(item)).ok_or(Error::Corrupt)?)
            .map_err(|_| super::invalid("导出 ZIP 超过 128 MiB，请拆分表情包后导出"))?;
    }
    for (path, asset) in &pack.resources {
        relative_path(path)?;
        zip.start_file(format!("{root}{path}"), options)
            .map_err(export_error)?;
        zip.write_all(&super::read_asset(store, asset).ok_or(Error::Corrupt)?)
            .map_err(|_| super::invalid("导出 ZIP 超过 128 MiB，请拆分表情包后导出"))?;
    }
    Ok(zip.finish().map_err(export_error)?.into_inner())
}

#[cfg(test)]
mod tests;
