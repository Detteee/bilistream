#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use super::source::{Error, SourceDescriptor};
use crate::notify::llm::{
    characters::{fingerprint, profiles::Profile},
    knowledge::replication::valid_receipt as valid_digest,
};

pub(crate) const MAX_ARCHIVE_BYTES: usize = 3 * 1024 * 1024 - 4096;
const MAX_EXPANDED_BYTES: usize = 2 * 1024 * 1024;
const MAX_MEMBER_BYTES: usize = 1024 * 1024;
const MAX_ENTRIES: usize = 512;
const MAX_PROFILES: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub homepage: String,
    pub minimum_reader: u8,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InstallPackage {
    pub manifest: PackageInfo,
    pub source: SourceDescriptor,
    pub profiles: Vec<Profile>,
    pub digest: String,
}

impl InstallPackage {
    pub(crate) fn validate(&self) -> Result<(), crate::notify::assistant_error::Error> {
        let invalid = || crate::notify::assistant_error::Error::Invalid("plugin_package");
        self.source
            .validate()
            .map_err(|_| crate::notify::assistant_error::Error::Invalid("plugin_source"))?;
        if self.manifest.id == super::IMAGE_PLUGIN
            || !crate::notify::llm::characters::profiles::valid_id(&self.manifest.id)
            || !valid_text(&self.manifest.name, 128)
            || !valid_text(&self.manifest.version, 64)
            || !valid_text(&self.manifest.description, 4096)
            || !valid_text(&self.manifest.author, 128)
            || self.manifest.minimum_reader != 7
            || self.profiles.is_empty()
            || self.profiles.len() > MAX_PROFILES
            || !valid_digest(&self.digest)
            || self
                .profiles
                .iter()
                .map(|profile| &profile.id)
                .collect::<BTreeSet<_>>()
                .len()
                != self.profiles.len()
        {
            return Err(invalid());
        }
        let homepage = reqwest::Url::parse(&self.manifest.homepage).map_err(|_| invalid())?;
        if homepage.scheme() != "https"
            || homepage.host_str().is_none()
            || !homepage.username().is_empty()
            || homepage.password().is_some()
            || self.manifest.homepage.len() > 2048
        {
            return Err(invalid());
        }
        let ids = self
            .profiles
            .iter()
            .map(|profile| &profile.id)
            .collect::<BTreeSet<_>>();
        if self
            .source
            .character_mappings
            .iter()
            .any(|mapping| !ids.contains(&mapping.character_id))
            || self.source.character_mappings.len() != self.profiles.len()
        {
            return Err(invalid());
        }
        for profile in &self.profiles {
            profile.validate()?;
        }
        if serde_json::to_vec(self).map_err(|_| invalid())?.len() > 512 * 1024 {
            return Err(crate::notify::assistant_error::Error::Capacity(
                "plugin_source",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    path: String,
    sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u8,
    id: String,
    name: String,
    version: String,
    description: String,
    author: String,
    homepage: String,
    minimum_reader: u8,
    source: Member,
    profiles: Vec<Member>,
    #[serde(default)]
    files: Vec<Member>,
}

fn valid_text(value: &str, limit: usize) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= limit
        && !value
            .chars()
            .any(|character| character.is_control() && character != '\n')
}

fn path(value: &str) -> Result<(), Error> {
    if value.is_empty()
        || value.len() > 512
        || value.starts_with('/')
        || value.contains(['\\', ':'])
        || value.chars().any(char::is_control)
        || value
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || !value.ends_with(".json") && !value.ends_with(".md") && !value.ends_with(".txt")
    {
        return Err(Error::Invalid(
            "插件只接受包内已声明的 JSON / Markdown / 文本文件",
        ));
    }
    Ok(())
}

fn verified<'a>(
    members: &'a BTreeMap<String, Vec<u8>>,
    member: &Member,
) -> Result<&'a [u8], Error> {
    path(&member.path)?;
    let bytes = members
        .get(&member.path)
        .ok_or(Error::Invalid("插件缺少声明文件"))?;
    if !valid_digest(&member.sha256) || fingerprint(bytes) != member.sha256 {
        return Err(Error::Invalid("插件文件摘要不符"));
    }
    Ok(bytes)
}

pub(crate) fn parse(bytes: &[u8]) -> Result<InstallPackage, Error> {
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(Error::Capacity("插件 ZIP 超过约 3 MiB"));
    }
    let members = crate::notify::stickers::read_text_archive(
        bytes,
        MAX_ARCHIVE_BYTES,
        MAX_ENTRIES,
        MAX_EXPANDED_BYTES,
        MAX_MEMBER_BYTES,
    )
    .map_err(|_| Error::Invalid("插件 ZIP 路径、容量、编码或目录无效"))?;
    let manifest_bytes = members
        .get("manifest.json")
        .ok_or(Error::Invalid("插件根目录缺少 manifest.json"))?;
    let manifest: Manifest =
        serde_json::from_slice(manifest_bytes).map_err(|_| Error::Invalid("插件清单格式无效"))?;
    if manifest.schema_version != 1
        || manifest.profiles.is_empty()
        || manifest.profiles.len() > MAX_PROFILES
    {
        return Err(Error::Invalid("不支持此插件格式或角色数量"));
    }
    let mut declared = BTreeSet::from(["manifest.json".to_string()]);
    for member in std::iter::once(&manifest.source)
        .chain(&manifest.profiles)
        .chain(&manifest.files)
    {
        if !declared.insert(member.path.clone()) {
            return Err(Error::Invalid("插件声明重复文件"));
        }
        verified(&members, member)?;
    }
    if members.keys().any(|name| !declared.contains(name)) {
        return Err(Error::Invalid("插件 ZIP 含未声明的文件"));
    }
    let descriptor: SourceDescriptor =
        serde_json::from_slice(verified(&members, &manifest.source)?)
            .map_err(|_| Error::Invalid("插件来源声明无效"))?;
    let mut profiles = Vec::with_capacity(manifest.profiles.len());
    for member in &manifest.profiles {
        let profile: Profile = serde_json::from_slice(verified(&members, member)?)
            .map_err(|_| Error::Invalid("插件角色文件无效"))?;
        profiles.push(profile);
    }
    let package = InstallPackage {
        manifest: PackageInfo {
            id: manifest.id,
            name: manifest.name,
            version: manifest.version,
            description: manifest.description,
            author: manifest.author,
            homepage: manifest.homepage,
            minimum_reader: manifest.minimum_reader,
        },
        source: descriptor,
        profiles,
        digest: fingerprint(bytes),
    };
    package
        .validate()
        .map_err(|_| Error::Invalid("插件身份、来源映射或角色资料无效"))?;
    Ok(package)
}
