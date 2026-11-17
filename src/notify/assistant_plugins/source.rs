use crate::notify::assistant_operations as operations;
mod cache;
#[cfg(test)]
mod tests;

use std::collections::BTreeSet;

use base64::Engine;
use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::notify::llm::characters::profiles;
#[cfg(test)]
pub(crate) use cache::cache_fixture;
pub(crate) use cache::{browse, cached_detail, cached_work};

pub(crate) const MAX_CATALOGUE_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_WORKS: usize = 20_000;
pub(crate) const MAX_WORK_BYTES: usize = 16 * 1024;
const SITE_ORIGIN: &str = "https://xn--pssy23gqgbz2d718b.com";
const RAW_ORIGIN: &str = "https://raw.githubusercontent.com";
const RAW_MEDIA_PATHS: [&str; 2] = [
    "/lmy414/ai-girl-stickers/",
    "/EDMOK/blue-fish-archive/main/media/",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CharacterMapping {
    pub source_character_id: String,
    pub character_id: String,
    #[serde(default)]
    pub work_slugs: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceDescriptor {
    pub id: String,
    pub kind: String,
    pub base_url: String,
    pub catalogue_url: String,
    pub allowed_media_origins: Vec<String>,
    pub character_mappings: Vec<CharacterMapping>,
}

impl SourceDescriptor {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        let invalid = || Error::Invalid("plugin_source");
        let base = parse_url(&self.base_url).map_err(|_| invalid())?;
        let catalogue = parse_url(&self.catalogue_url).map_err(|_| invalid())?;
        if !profiles::valid_id(&self.id)
            || self.kind != "bluedafeiyu_archive_v1"
            || base.origin().ascii_serialization() != SITE_ORIGIN
            || base.path() != "/"
            || base.query().is_some()
            || base.fragment().is_some()
            || catalogue.origin() != base.origin()
            || catalogue.path() != "/archive-data.json"
            || catalogue.query().is_some()
            || catalogue.fragment().is_some()
            || self.allowed_media_origins.is_empty()
            || self.allowed_media_origins.len() > 2
            || self.character_mappings.is_empty()
            || self.character_mappings.len() > profiles::MAX_PROFILES
        {
            return Err(invalid());
        }
        let mut origins = BTreeSet::new();
        for raw in &self.allowed_media_origins {
            let origin = parse_url(raw).map_err(|_| invalid())?;
            let value = origin.origin().ascii_serialization();
            if ![SITE_ORIGIN, RAW_ORIGIN].contains(&value.as_str())
                || origin.path() != "/"
                || origin.query().is_some()
                || origin.fragment().is_some()
                || !origins.insert(value)
            {
                return Err(invalid());
            }
        }
        let mut identities = BTreeSet::new();
        for mapping in &self.character_mappings {
            if !profiles::valid_id(&mapping.character_id)
                || !token(&mapping.source_character_id, 64)
                || !identities.insert(&mapping.character_id)
                || mapping.work_slugs.len() > 256
                || mapping.work_slugs.iter().any(|slug| !token(slug, 128))
                || mapping.work_slugs.iter().collect::<BTreeSet<_>>().len()
                    != mapping.work_slugs.len()
            {
                return Err(invalid());
            }
        }
        Ok(())
    }

    pub(crate) fn digest(&self) -> String {
        operations::hash_json(self)
    }

    pub(crate) fn media_url(&self, raw: &str) -> Result<String, Error> {
        let base = parse_url(&self.base_url)?;
        if raw.trim().is_empty() || raw.len() > 2048 || raw.chars().any(char::is_control) {
            return Err(Error::Invalid("图片地址无效"));
        }
        let url = base.join(raw).map_err(|_| Error::Invalid("图片地址无效"))?;
        parse_url(url.as_str())?;
        if !self
            .allowed_media_origins
            .iter()
            .filter_map(|origin| parse_url(origin).ok())
            .any(|origin| origin.origin() == url.origin())
            || (url.origin().ascii_serialization() == RAW_ORIGIN
                && !RAW_MEDIA_PATHS
                    .iter()
                    .any(|prefix| url.path().starts_with(prefix)))
            || url.fragment().is_some()
        {
            return Err(Error::Invalid("图片地址不属于插件声明的来源"));
        }
        Ok(url.to_string())
    }

    fn mapped_characters(&self, ids: &[String], slug: &str) -> Vec<String> {
        self.character_mappings
            .iter()
            .filter(|mapping| {
                ids.contains(&mapping.source_character_id)
                    && (mapping.work_slugs.is_empty()
                        || mapping.work_slugs.iter().any(|expected| expected == slug))
            })
            .map(|mapping| mapping.character_id.clone())
            .collect()
    }
}

#[derive(Debug)]
pub(crate) enum Error {
    Invalid(&'static str),
    Capacity(&'static str),
    Unavailable(String),
    Changed,
    NotFound,
    Busy,
    Io(std::io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::Capacity(message) => formatter.write_str(message),
            Self::Unavailable(message) => formatter.write_str(message),
            Self::Changed => formatter.write_str("作品目录已变化，请保留选择并重新读取比较"),
            Self::NotFound => formatter.write_str("尚未找到该作品或可用的目录缓存"),
            Self::Busy => formatter.write_str("作品来源正在刷新，请稍后重新读取"),
            Self::Io(_) => formatter.write_str("作品目录缓存读写失败"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl Error {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "plugin_source_invalid",
            Self::Capacity(_) => "plugin_source_capacity",
            Self::Unavailable(_) => "plugin_source_unavailable",
            Self::Changed => "plugin_source_changed",
            Self::NotFound => "plugin_source_missing",
            Self::Busy => "plugin_source_busy",
            Self::Io(_) => "plugin_source_cache",
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rights {
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub creator: String,
    #[serde(default, alias = "creditName")]
    pub credit_name: String,
    #[serde(default, alias = "creditText")]
    pub credit_text: String,
    #[serde(default, alias = "copyrightNotice")]
    pub copyright_notice: String,
    #[serde(default)]
    pub license: String,
    #[serde(default, alias = "acquireLicensePage")]
    pub acquire_license_page: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Work {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub description: String,
    pub character_ids: Vec<String>,
    pub source_character_ids: Vec<String>,
    pub types: Vec<String>,
    pub tags: Vec<String>,
    pub author: String,
    pub submission_credit: String,
    pub rights: Rights,
    pub license_kind: String,
    pub license_label: String,
    pub license_note: String,
    pub preview_url: String,
    pub large_url: String,
    pub original_url: String,
    pub work_url: String,
    pub source_url: Option<String>,
    pub format: String,
    pub bytes: u64,
    pub width: u32,
    pub height: u32,
    pub at: u64,
    pub work_digest: String,
}

impl Work {
    pub(crate) fn validate(&self, descriptor: &SourceDescriptor) -> Result<(), Error> {
        if !token(&self.id, 128)
            || !token(&self.slug, 128)
            || !text(&self.title, 512, false)
            || !text(&self.description, 8192, true)
            || !text(&self.author, 512, true)
            || !text(&self.submission_credit, 512, true)
            || !text(&self.license_kind, 128, true)
            || !text(&self.license_label, 256, true)
            || !text(&self.license_note, 4096, true)
            || !text(&self.format, 32, true)
            || !bounded_tokens(&self.source_character_ids, 64, 64)
            || !bounded_tokens(&self.types, 16, 64)
            || self.source_character_ids.is_empty()
            || self.types.is_empty()
            || self.tags.len() > 64
            || self.tags.iter().any(|tag| !text(tag, 128, false))
            || self.tags.iter().collect::<BTreeSet<_>>().len() != self.tags.len()
            || self.character_ids
                != descriptor.mapped_characters(&self.source_character_ids, &self.slug)
            || !text(&self.rights.kind, 128, true)
            || !text(&self.rights.creator, 512, true)
            || !text(&self.rights.credit_name, 512, true)
            || !text(&self.rights.credit_text, 2048, true)
            || !text(&self.rights.copyright_notice, 2048, true)
            || !text(&self.rights.license, 2048, true)
            || !text(&self.rights.acquire_license_page, 2048, true)
        {
            return Err(Error::Invalid("作品记录字段无效或超长"));
        }
        for raw in [&self.preview_url, &self.large_url, &self.original_url] {
            descriptor.media_url(raw)?;
        }
        let expected = parse_url(&descriptor.base_url)?
            .join(&format!("zh-hant/works/{}.html", self.slug))
            .map_err(|_| Error::Invalid("作品详情地址无效"))?;
        if self.work_url != expected.as_str()
            || self
                .source_url
                .as_ref()
                .is_some_and(|url| citation_url(url).is_err())
            || self.work_digest != self.content_digest()
            || serde_json::to_vec(self)
                .map_err(|_| Error::Invalid("作品记录无法编码"))?
                .len()
                > MAX_WORK_BYTES
        {
            return Err(Error::Invalid("作品记录摘要、地址或容量无效"));
        }
        Ok(())
    }

    fn content_digest(&self) -> String {
        let mut value = self.clone();
        value.work_digest.clear();
        operations::hash_json(&value)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Facet {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Sort {
    #[default]
    Newest,
    Oldest,
    Title,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ArtworkQuery {
    #[serde(default)]
    pub character_id: Option<String>,
    #[serde(default)]
    pub source_character_id: Option<String>,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub types: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub sort: Sort,
    #[serde(default)]
    pub cursor: Option<String>,
    #[serde(default)]
    pub limit: Option<usize>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SourceHealth {
    pub ok: bool,
    pub cached: bool,
    pub fetched_at: Option<u64>,
    pub refreshed_at: Option<u64>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ArtworkPage {
    pub items: Vec<Work>,
    pub total: usize,
    pub next_cursor: Option<String>,
    pub catalogue_stamp: String,
    pub source_health: SourceHealth,
    pub types: Vec<Facet>,
    pub characters: Vec<Facet>,
    pub limit: usize,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ArtworkDetail {
    pub work: Work,
    pub catalogue_stamp: String,
    pub source_health: SourceHealth,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Catalogue {
    pub descriptor_digest: String,
    pub stamp: String,
    pub fetched_at: u64,
    pub works: Vec<Work>,
    pub types: Vec<Facet>,
    pub characters: Vec<Facet>,
}

#[derive(Deserialize)]
struct RawCatalogue {
    #[serde(deserialize_with = "bounded_works")]
    works: Vec<RawWork>,
    characters: Vec<RawFacet>,
    types: Vec<RawFacet>,
}

#[derive(Deserialize)]
struct RawFacet {
    id: String,
    name: String,
}

#[derive(Deserialize)]
struct RawWork {
    id: String,
    slug: String,
    n: String,
    #[serde(default)]
    d: String,
    cids: Vec<String>,
    k: Vec<String>,
    #[serde(default)]
    tg: Vec<String>,
    #[serde(default)]
    sa: String,
    #[serde(default)]
    a: String,
    #[serde(default)]
    rights: Rights,
    #[serde(default)]
    lk: String,
    #[serde(default)]
    ls: String,
    #[serde(default)]
    ln: String,
    i: String,
    l: String,
    o: String,
    #[serde(default)]
    su: String,
    #[serde(default)]
    f: String,
    #[serde(default)]
    bytes: u64,
    #[serde(default)]
    w: u32,
    #[serde(default)]
    h: u32,
    #[serde(default)]
    at: u64,
}

fn bounded_works<'de, Deserializer>(
    deserializer: Deserializer,
) -> Result<Vec<RawWork>, Deserializer::Error>
where
    Deserializer: serde::Deserializer<'de>,
{
    struct Visitor;
    impl<'de> serde::de::Visitor<'de> for Visitor {
        type Value = Vec<RawWork>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a bounded artwork catalogue")
        }

        fn visit_seq<Sequence>(self, mut sequence: Sequence) -> Result<Self::Value, Sequence::Error>
        where
            Sequence: serde::de::SeqAccess<'de>,
        {
            let mut works = Vec::new();
            while let Some(work) = sequence.next_element()? {
                if works.len() == MAX_WORKS {
                    return Err(serde::de::Error::custom("too many artworks"));
                }
                works.push(work);
            }
            Ok(works)
        }
    }
    deserializer.deserialize_seq(Visitor)
}

pub(super) fn parse_catalogue(
    descriptor: &SourceDescriptor,
    bytes: &[u8],
    fetched_at: u64,
) -> Result<Catalogue, Error> {
    descriptor
        .validate()
        .map_err(|_| Error::Invalid("插件来源声明无效"))?;
    if bytes.len() > MAX_CATALOGUE_BYTES {
        return Err(Error::Capacity("作品目录超过 16 MiB，已保留原缓存"));
    }
    let raw: RawCatalogue = serde_json::from_slice(bytes)
        .map_err(|_| Error::Invalid("作品目录不完整或格式无效，已保留原缓存"))?;
    let characters = facets(raw.characters, 256)?;
    let types = facets(raw.types, 64)?;
    let character_ids = characters
        .iter()
        .map(|item| item.id.as_str())
        .collect::<BTreeSet<_>>();
    let type_ids = types
        .iter()
        .map(|item| item.id.as_str())
        .collect::<BTreeSet<_>>();
    let mut ids = BTreeSet::new();
    let mut slugs = BTreeSet::new();
    let mut works = Vec::with_capacity(raw.works.len());
    for item in raw.works {
        if !ids.insert(item.id.clone())
            || !slugs.insert(item.slug.clone())
            || item
                .cids
                .iter()
                .any(|id| !character_ids.contains(id.as_str()))
            || item.k.iter().any(|kind| !type_ids.contains(kind.as_str()))
        {
            return Err(Error::Invalid("作品目录包含重复作品或未知分类"));
        }
        let work_url = parse_url(&descriptor.base_url)?
            .join(&format!("zh-hant/works/{}.html", item.slug))
            .map_err(|_| Error::Invalid("作品详情地址无效"))?
            .to_string();
        let author = if item.rights.creator.trim().is_empty() {
            item.sa
        } else {
            item.rights.creator.clone()
        };
        let mut work = Work {
            character_ids: descriptor.mapped_characters(&item.cids, &item.slug),
            preview_url: descriptor.media_url(&item.i)?,
            large_url: descriptor.media_url(&item.l)?,
            original_url: descriptor.media_url(&item.o)?,
            source_url: if item.su.trim().is_empty() {
                None
            } else {
                Some(citation_url(&item.su)?)
            },
            id: item.id,
            slug: item.slug,
            title: item.n,
            description: item.d,
            source_character_ids: item.cids,
            types: item.k,
            tags: item.tg,
            author,
            submission_credit: item.a,
            rights: item.rights,
            license_kind: item.lk,
            license_label: item.ls,
            license_note: item.ln,
            work_url,
            format: item.f,
            bytes: item.bytes,
            width: item.w,
            height: item.h,
            at: item.at,
            work_digest: String::new(),
        };
        work.work_digest = work.content_digest();
        work.validate(descriptor)?;
        works.push(work);
    }
    let mut catalogue = Catalogue {
        descriptor_digest: descriptor.digest(),
        stamp: String::new(),
        fetched_at,
        works,
        types,
        characters,
    };
    catalogue.stamp = catalogue_digest(&catalogue);
    Ok(catalogue)
}

fn catalogue_digest(catalogue: &Catalogue) -> String {
    operations::hash_json(&(
        &catalogue.descriptor_digest,
        &catalogue.works,
        &catalogue.types,
        &catalogue.characters,
    ))
}

fn facets(raw: Vec<RawFacet>, max: usize) -> Result<Vec<Facet>, Error> {
    if raw.is_empty() || raw.len() > max {
        return Err(Error::Invalid("作品目录分类数量无效"));
    }
    let mut seen = BTreeSet::new();
    raw.into_iter()
        .map(|value| {
            if !token(&value.id, 64)
                || !text(&value.name, 128, false)
                || !seen.insert(value.id.clone())
            {
                return Err(Error::Invalid("作品目录分类无效"));
            }
            Ok(Facet {
                id: value.id,
                name: value.name,
            })
        })
        .collect()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    descriptor: String,
    stamp: String,
    query: String,
    namespace: String,
    offset: usize,
}

pub(super) fn page(
    catalogue: &Catalogue,
    query: &ArtworkQuery,
    namespace: &str,
    health: SourceHealth,
) -> Result<ArtworkPage, Error> {
    let limit = query.limit.unwrap_or(25);
    if limit == 0
        || limit > 50
        || !text(&query.query, 128, true)
        || namespace.is_empty()
        || namespace.len() > 128
        || query
            .character_id
            .as_ref()
            .is_some_and(|id| !profiles::valid_id(id))
        || query
            .source_character_id
            .as_ref()
            .is_some_and(|id| !token(id, 64))
        || !bounded_tokens(&query.types, 16, 64)
        || query.tags.len() > 16
        || query.tags.iter().any(|tag| !text(tag, 128, false))
        || query
            .author
            .as_ref()
            .is_some_and(|author| !text(author, 512, true))
    {
        return Err(Error::Invalid("作品查询条件无效"));
    }
    let needle = normalized(&query.query);
    let author = query.author.as_ref().map(|value| normalized(value));
    let tags = query
        .tags
        .iter()
        .map(|value| normalized(value))
        .collect::<BTreeSet<_>>();
    let types = query.types.iter().collect::<BTreeSet<_>>();
    let digest = operations::hash_json(&(
        &query.character_id,
        &query.source_character_id,
        &needle,
        &types,
        &tags,
        &author,
        &query.sort,
        limit,
    ));
    let offset = match &query.cursor {
        None => 0,
        Some(raw) => {
            if raw.len() > 2048 {
                return Err(Error::Invalid("作品游标无效"));
            }
            let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(raw)
                .map_err(|_| Error::Invalid("作品游标无效"))?;
            let cursor: Cursor =
                serde_json::from_slice(&bytes).map_err(|_| Error::Invalid("作品游标无效"))?;
            if cursor.descriptor != catalogue.descriptor_digest
                || cursor.stamp != catalogue.stamp
                || cursor.query != digest
                || cursor.namespace != namespace
            {
                return Err(Error::Changed);
            }
            cursor.offset
        }
    };
    let mut selected = catalogue
        .works
        .iter()
        .filter(|work| {
            query
                .character_id
                .as_ref()
                .is_none_or(|id| work.character_ids.contains(id))
                && query
                    .source_character_id
                    .as_ref()
                    .is_none_or(|id| work.source_character_ids.contains(id))
                && (types.is_empty() || work.types.iter().any(|kind| types.contains(kind)))
                && tags
                    .iter()
                    .all(|tag| work.tags.iter().any(|value| normalized(value) == *tag))
                && author
                    .as_ref()
                    .is_none_or(|expected| normalized(&work.author) == *expected)
                && (needle.is_empty()
                    || std::iter::once(&work.id)
                        .chain(std::iter::once(&work.slug))
                        .chain(std::iter::once(&work.title))
                        .chain(std::iter::once(&work.description))
                        .chain(std::iter::once(&work.author))
                        .chain(&work.tags)
                        .any(|value| normalized(value).contains(&needle)))
        })
        .collect::<Vec<_>>();
    selected.sort_by(|left, right| match query.sort {
        Sort::Newest => (right.at, &left.id).cmp(&(left.at, &right.id)),
        Sort::Oldest => (left.at, &left.id).cmp(&(right.at, &right.id)),
        Sort::Title => {
            (normalized(&left.title), &left.id).cmp(&(normalized(&right.title), &right.id))
        }
    });
    if offset > selected.len() {
        return Err(Error::Invalid("作品游标超出目录"));
    }
    let total = selected.len();
    let items = selected
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|work| {
            let mut summary = work.clone();
            summary.description = work.description.chars().take(160).collect();
            summary
        })
        .collect::<Vec<_>>();
    let next = offset + items.len();
    let next_cursor = if next < total {
        Some(
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
                serde_json::to_vec(&Cursor {
                    descriptor: catalogue.descriptor_digest.clone(),
                    stamp: catalogue.stamp.clone(),
                    query: digest,
                    namespace: namespace.into(),
                    offset: next,
                })
                .map_err(|_| Error::Invalid("作品游标无法编码"))?,
            ),
        )
    } else {
        None
    };
    Ok(ArtworkPage {
        items,
        total,
        next_cursor,
        catalogue_stamp: catalogue.stamp.clone(),
        source_health: health,
        types: catalogue.types.clone(),
        characters: catalogue.characters.clone(),
        limit,
    })
}

fn normalized(value: &str) -> String {
    value.trim().nfc().flat_map(char::to_lowercase).collect()
}

fn text(value: &str, max: usize, empty: bool) -> bool {
    (empty || !value.trim().is_empty())
        && value.chars().count() <= max
        && !value
            .chars()
            .any(|character| character.is_control() && character != '\n')
}

fn token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:-".contains(&byte))
}

fn bounded_tokens(values: &[String], count: usize, length: usize) -> bool {
    values.len() <= count
        && values.iter().all(|value| token(value, length))
        && values.iter().collect::<BTreeSet<_>>().len() == values.len()
}

fn parse_url(raw: &str) -> Result<reqwest::Url, Error> {
    if raw.len() > 2048 || raw.chars().any(char::is_control) {
        return Err(Error::Invalid("来源地址无效"));
    }
    let url = reqwest::Url::parse(raw).map_err(|_| Error::Invalid("来源地址无效"))?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::Invalid("来源只接受无凭据的 HTTPS 地址"));
    }
    Ok(url)
}

pub(crate) fn retained_media_url(raw: &str) -> Result<String, Error> {
    let url = parse_url(raw)?;
    let origin = url.origin().ascii_serialization();
    if ![SITE_ORIGIN, RAW_ORIGIN].contains(&origin.as_str())
        || origin == RAW_ORIGIN
            && !RAW_MEDIA_PATHS
                .iter()
                .any(|prefix| url.path().starts_with(prefix))
        || url.fragment().is_some()
    {
        return Err(Error::Invalid("图片地址不属于原插件来源"));
    }
    Ok(url.to_string())
}

fn citation_url(raw: &str) -> Result<String, Error> {
    if raw.len() > 2048 || raw.chars().any(char::is_control) {
        return Err(Error::Invalid("作品来源地址无效"));
    }
    let url = reqwest::Url::parse(raw).map_err(|_| Error::Invalid("作品来源地址无效"))?;
    if !["http", "https"].contains(&url.scheme())
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::Invalid("作品来源地址无效"));
    }
    Ok(url.to_string())
}
