use super::super::{parse_url, Error, Facet, Rights, SourceDescriptor, Work, MAX_WORKS};
use super::{DecodedCatalogue, SourceAdapter};
use serde::Deserialize;

pub(crate) const SITE_ORIGIN: &str = "https://xn--pssy23gqgbz2d718b.com";
pub(crate) const RAW_ORIGIN: &str = "https://raw.githubusercontent.com";
const RAW_MEDIA_PATHS: [&str; 2] = [
    "/lmy414/ai-girl-stickers/",
    "/EDMOK/blue-fish-archive/main/media/",
];

pub(super) struct Archive;

impl SourceAdapter for Archive {
    fn kind(&self) -> &'static str {
        "bluedafeiyu_archive_v1"
    }

    fn validate_descriptor(&self, descriptor: &SourceDescriptor) -> Result<(), Error> {
        let base = parse_url(&descriptor.base_url)?;
        let catalogue = parse_url(&descriptor.catalogue_url)?;
        if base.origin().ascii_serialization() != SITE_ORIGIN
            || base.path() != "/"
            || base.query().is_some()
            || base.fragment().is_some()
            || catalogue.origin() != base.origin()
            || catalogue.path() != "/archive-data.json"
            || catalogue.query().is_some()
            || catalogue.fragment().is_some()
            || descriptor.allowed_media_origins.iter().any(|raw| {
                parse_url(raw).is_ok_and(|url| {
                    ![SITE_ORIGIN, RAW_ORIGIN]
                        .contains(&url.origin().ascii_serialization().as_str())
                })
            })
        {
            return Err(Error::Invalid("plugin_source"));
        }
        Ok(())
    }

    fn permits_media(&self, url: &reqwest::Url) -> bool {
        let origin = url.origin().ascii_serialization();
        origin == SITE_ORIGIN
            || (origin == RAW_ORIGIN
                && RAW_MEDIA_PATHS
                    .iter()
                    .any(|prefix| url.path().starts_with(prefix)))
    }

    fn work_path(&self, slug: &str) -> String {
        format!("zh-hant/works/{slug}.html")
    }

    fn decode(&self, bytes: &[u8]) -> Result<DecodedCatalogue, Error> {
        let raw: RawCatalogue = serde_json::from_slice(bytes)
            .map_err(|_| Error::Invalid("作品目录不完整或格式无效，已保留原缓存"))?;
        let works = raw
            .works
            .into_iter()
            .map(|item| {
                let author = if item.rights.creator.trim().is_empty() {
                    item.sa
                } else {
                    item.rights.creator.clone()
                };
                Work {
                    id: item.id,
                    slug: item.slug,
                    title: item.n,
                    description: item.d,
                    character_ids: Vec::new(),
                    source_character_ids: item.cids,
                    types: item.k,
                    tags: item.tg,
                    author,
                    submission_credit: item.a,
                    rights: item.rights,
                    license_kind: item.lk,
                    license_label: item.ls,
                    license_note: item.ln,
                    preview_url: item.i,
                    large_url: item.l,
                    original_url: item.o,
                    work_url: String::new(),
                    source_url: (!item.su.trim().is_empty()).then_some(item.su),
                    format: item.f,
                    bytes: item.bytes,
                    width: item.w,
                    height: item.h,
                    at: item.at,
                    work_digest: String::new(),
                }
            })
            .collect();
        Ok(DecodedCatalogue {
            works,
            types: raw
                .types
                .into_iter()
                .map(|facet| Facet {
                    id: facet.id,
                    name: facet.name,
                })
                .collect(),
            characters: raw
                .characters
                .into_iter()
                .map(|facet| Facet {
                    id: facet.id,
                    name: facet.name,
                })
                .collect(),
        })
    }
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
