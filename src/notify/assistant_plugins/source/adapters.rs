pub(super) mod bluedafeiyu;

use super::{Error, Facet, SourceDescriptor, Work};

pub(super) struct DecodedCatalogue {
    pub works: Vec<Work>,
    pub types: Vec<Facet>,
    pub characters: Vec<Facet>,
}

pub(super) trait SourceAdapter: Sync {
    fn kind(&self) -> &'static str;
    fn validate_descriptor(&self, descriptor: &SourceDescriptor) -> Result<(), Error>;
    fn permits_media(&self, url: &reqwest::Url) -> bool;
    fn work_path(&self, slug: &str) -> String;
    fn decode(&self, bytes: &[u8]) -> Result<DecodedCatalogue, Error>;
}

static ADAPTERS: &[&dyn SourceAdapter] = &[&bluedafeiyu::Archive];

pub(super) fn resolve(kind: &str) -> Result<&'static dyn SourceAdapter, Error> {
    ADAPTERS
        .iter()
        .copied()
        .find(|adapter| adapter.kind() == kind)
        .ok_or(Error::Invalid("不支持此作品来源类型"))
}

pub(super) fn permits_retained_media(url: &reqwest::Url) -> bool {
    ADAPTERS.iter().any(|adapter| adapter.permits_media(url))
}
