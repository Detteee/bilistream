//! Fixed GitHub community index and bounded public repository downloads.
use super::{invalid, protocol, Error};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const INDEX_URL: &str =
    "https://raw.githubusercontent.com/anka-afk/astrbot-meme-pack-index/main/community-index.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Source {
    #[serde(rename = "type")]
    pub kind: String,
    pub repo: String,
    #[serde(rename = "ref")]
    pub reference: String,
    pub subpath: String,
}
impl Source {
    pub fn validate(&self) -> Result<(), Error> {
        let parts: Vec<_> = self.repo.split('/').collect();
        if self.kind != "github"
            || self.repo.len() > 200
            || parts.len() != 2
            || parts.iter().any(|part| {
                part.is_empty()
                    || *part == "."
                    || *part == ".."
                    || !part
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || b"_.-".contains(&ch))
            })
            || self.reference.trim().is_empty()
            || self.reference.len() > 200
            || self.reference.chars().any(char::is_control)
        {
            return Err(invalid(
                "填写公开 GitHub 来源：owner/repo、分支或标签、包所在目录",
            ));
        }
        if self.subpath != "." {
            protocol::relative_path(&self.subpath)?;
        }
        Ok(())
    }
    fn archive_url(&self) -> Result<reqwest::Url, Error> {
        self.validate()?;
        let mut url = reqwest::Url::parse("https://codeload.github.com/")
            .map_err(|_| invalid("GitHub 来源无效"))?;
        let mut path = url
            .path_segments_mut()
            .map_err(|_| invalid("GitHub 来源无效"))?;
        path.pop_if_empty();
        for part in self.repo.split('/') {
            path.push(part);
        }
        path.push("zip").push(&self.reference);
        drop(path);
        Ok(url)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommunityPack {
    pub id: String,
    pub name: String,
    pub description: String,
    pub maintainer: String,
    pub license: String,
    pub source: Source,
    #[serde(default)]
    pub verified: bool,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub previews: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
}

async fn fetch(url: reqwest::Url, limit: usize) -> Result<Vec<u8>, Error> {
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .user_agent("bilistream-sticker-packs")
        .build()
        .map_err(|_| Error::Network("下载连接未建立".into()))?;
    let response = client.get(url).send().await.map_err(|error| {
        Error::Network(
            if error.is_timeout() {
                "下载超时，请重试"
            } else {
                "无法连接 GitHub，请重试"
            }
            .into(),
        )
    })?;
    if !response.status().is_success() {
        return Err(Error::Network(format!(
            "GitHub 返回 HTTP {}，请检查来源和分支",
            response.status().as_u16()
        )));
    }
    crate::plugins::http::response_bytes_limited(response, limit)
        .await
        .map_err(|_| Error::Network("下载未完成或超过容量上限".into()))
}
pub async fn download_source(source: &Source) -> Result<Vec<u8>, Error> {
    fetch(source.archive_url()?, protocol::MAX_ARCHIVE_BYTES).await
}

pub(super) fn parse_index(bytes: &[u8]) -> Result<Vec<CommunityPack>, Error> {
    let raw: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| invalid("社区索引格式无效"))?;
    if raw["schema_version"] != 1 && raw["schema_version"] != "1.0.0" {
        return Err(invalid("暂不支持这个社区索引版本"));
    }
    let packs: Vec<CommunityPack> =
        serde_json::from_value(raw["packs"].clone()).map_err(|_| invalid("社区索引条目不完整"))?;
    if packs.len() > 500 {
        return Err(invalid("社区索引条目过多"));
    }
    let mut ids = std::collections::HashSet::new();
    for pack in &packs {
        protocol::validate_id(&pack.id, false)?;
        pack.source.validate()?;
        if !ids.insert(&pack.id)
            || pack.name.trim().is_empty()
            || pack.name.chars().count() > 128
            || pack.description.chars().count() > 2000
            || pack.previews.len() > 32
            || pack.tags.len() > 32
            || pack.previews.iter().any(|preview| {
                reqwest::Url::parse(preview).map_or(true, |url| {
                    url.scheme() != "https"
                        || !url.username().is_empty()
                        || url.password().is_some()
                })
            })
        {
            return Err(invalid("社区索引条目无效"));
        }
    }
    Ok(packs)
}
pub async fn community_index() -> Result<Vec<CommunityPack>, Error> {
    let bytes = fetch(
        reqwest::Url::parse(INDEX_URL).map_err(|_| invalid("社区地址无效"))?,
        2 * 1024 * 1024,
    )
    .await?;
    parse_index(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sources_cannot_change_the_download_host_and_refs_are_path_segments() {
        let source = Source {
            kind: "github".into(),
            repo: "owner/repo".into(),
            reference: "feature/chat".into(),
            subpath: "packs/reactions".into(),
        };
        let url = source.archive_url().unwrap();
        assert_eq!(url.host_str(), Some("codeload.github.com"));
        assert!(url.as_str().ends_with("zip/feature%2Fchat"));
        for repo in [
            "https://example.com/repo",
            "../repo",
            "user/repo/extra",
            "user@host/repo",
        ] {
            assert!(Source {
                repo: repo.into(),
                ..source.clone()
            }
            .validate()
            .is_err());
        }
        for subpath in ["../secret", "/tmp", "pack\\memes", "pack/../other"] {
            assert!(Source {
                subpath: subpath.into(),
                ..source.clone()
            }
            .validate()
            .is_err());
        }
    }
    #[test]
    fn community_versions_and_invalid_index_fail_explicitly() {
        for version in [serde_json::json!(1), serde_json::json!("1.0.0")] {
            let raw = serde_json::json!({"schema_version":version,"packs":[{"id":"community","name":"Community","description":"Reactions","maintainer":"author","license":"MIT","source":{"type":"github","repo":"owner/repo","ref":"main","subpath":"."},"previews":["https://example.com/cover.png"]}]});
            assert_eq!(
                parse_index(&serde_json::to_vec(&raw).unwrap()).unwrap()[0].id,
                "community"
            );
        }
        assert!(parse_index(br#"{"schema_version":99,"packs":[]}"#).is_err());
    }
}
