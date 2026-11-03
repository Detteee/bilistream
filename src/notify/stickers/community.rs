//! Fixed GitHub community index and bounded public repository downloads.
use super::{invalid, protocol, Error};
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Tip-locked AstrBot community plaza (Foreman catalog 2026-11-03).
const INDEX_URL: &str =
    "https://raw.githubusercontent.com/anka-afk/astrbot-meme-pack-index/main/community-index.json";
const INDEX_SOURCE_ID: &str = "astrbot-community";
const INDEX_SOURCE_LABEL: &str = "AstrBot 表情包社区索引";
const INDEX_HOST: &str = "raw.githubusercontent.com";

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

/// One index source row for the plaza health bar (G1).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommunitySourceMeta {
    pub id: String,
    pub label: String,
    /// Host / path fingerprint — not the full raw URL as Owner primary copy.
    pub url_host: String,
    pub pack_count: usize,
    /// RFC3339 UTC when this refresh finished (success or fail).
    pub refreshed_at: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_zh: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommunityIndexMeta {
    pub sources: Vec<CommunitySourceMeta>,
    pub total: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CommunityIndexView {
    pub packs: Vec<CommunityPack>,
    pub meta: CommunityIndexMeta,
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

fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn source_meta(pack_count: usize, ok: bool, error_zh: Option<String>, refreshed_at: String) -> CommunitySourceMeta {
    CommunitySourceMeta {
        id: INDEX_SOURCE_ID.into(),
        label: INDEX_SOURCE_LABEL.into(),
        url_host: INDEX_HOST.into(),
        pack_count,
        refreshed_at,
        ok,
        error_zh,
    }
}

pub(super) fn parse_index(bytes: &[u8]) -> Result<(Vec<CommunityPack>, Option<String>), Error> {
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
    let generated_at = raw
        .get("generated_at")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    Ok((packs, generated_at))
}

/// Fetch the tip-pinned community index (packs only). Used by install.
pub async fn community_index() -> Result<Vec<CommunityPack>, Error> {
    Ok(community_index_view().await.packs)
}

/// Plaza view: packs plus health-bar meta. Index failures return empty packs
/// with `meta.sources[0].ok = false` and a Chinese `error_zh` — never a silent
/// "loaded 0 packs" success story.
pub async fn community_index_view() -> CommunityIndexView {
    let refreshed_at = now_rfc3339();
    let bytes = match fetch(
        match reqwest::Url::parse(INDEX_URL) {
            Ok(url) => url,
            Err(_) => {
                return CommunityIndexView {
                    packs: Vec::new(),
                    meta: CommunityIndexMeta {
                        sources: vec![source_meta(
                            0,
                            false,
                            Some("社区地址无效".into()),
                            refreshed_at,
                        )],
                        total: 0,
                    },
                };
            }
        },
        2 * 1024 * 1024,
    )
    .await
    {
        Ok(bytes) => bytes,
        Err(error) => {
            return CommunityIndexView {
                packs: Vec::new(),
                meta: CommunityIndexMeta {
                    sources: vec![source_meta(0, false, Some(error.to_string()), refreshed_at)],
                    total: 0,
                },
            };
        }
    };
    match parse_index(&bytes) {
        Ok((packs, generated_at)) => {
            let total = packs.len();
            let at = generated_at.unwrap_or(refreshed_at);
            CommunityIndexView {
                packs,
                meta: CommunityIndexMeta {
                    sources: vec![source_meta(total, true, None, at)],
                    total,
                },
            }
        }
        Err(error) => CommunityIndexView {
            packs: Vec::new(),
            meta: CommunityIndexMeta {
                sources: vec![source_meta(0, false, Some(error.to_string()), refreshed_at)],
                total: 0,
            },
        },
    }
}

/// Build a meta envelope around already-parsed packs (tests + fixtures).
#[cfg(test)]
pub fn index_view_from_packs(
    packs: Vec<CommunityPack>,
    refreshed_at: impl Into<String>,
) -> CommunityIndexView {
    let total = packs.len();
    CommunityIndexView {
        packs,
        meta: CommunityIndexMeta {
            sources: vec![source_meta(total, true, None, refreshed_at.into())],
            total,
        },
    }
}

/// Failed-index fixture for health-bar tests.
#[cfg(test)]
pub fn index_view_failed(error_zh: impl Into<String>, refreshed_at: impl Into<String>) -> CommunityIndexView {
    CommunityIndexView {
        packs: Vec::new(),
        meta: CommunityIndexMeta {
            sources: vec![source_meta(0, false, Some(error_zh.into()), refreshed_at.into())],
            total: 0,
        },
    }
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
            let raw = serde_json::json!({"schema_version":version,"generated_at":"2026-11-03T04:22:43Z","packs":[{"id":"community","name":"Community","description":"Reactions","maintainer":"author","license":"MIT","source":{"type":"github","repo":"owner/repo","ref":"main","subpath":"."},"previews":["https://example.com/cover.png"]}]});
            let (packs, generated) = parse_index(&serde_json::to_vec(&raw).unwrap()).unwrap();
            assert_eq!(packs[0].id, "community");
            assert_eq!(generated.as_deref(), Some("2026-11-03T04:22:43Z"));
        }
        assert!(parse_index(br#"{"schema_version":99,"packs":[]}"#).is_err());
    }

    #[test]
    fn meta_fixture_reports_count_source_and_failure_without_fake_zero_success() {
        let pack = CommunityPack {
            id: "demo".into(),
            name: "Demo".into(),
            description: "d".into(),
            maintainer: "a".into(),
            license: "MIT".into(),
            source: Source {
                kind: "github".into(),
                repo: "owner/repo".into(),
                reference: "main".into(),
                subpath: ".".into(),
            },
            verified: false,
            version: "1".into(),
            previews: vec![],
            tags: vec![],
        };
        let ok = index_view_from_packs(vec![pack], "2026-11-03T04:22:43Z");
        assert_eq!(ok.meta.total, 1);
        assert_eq!(ok.meta.sources[0].label, INDEX_SOURCE_LABEL);
        assert_eq!(ok.meta.sources[0].url_host, INDEX_HOST);
        assert!(ok.meta.sources[0].ok);
        assert!(ok.meta.sources[0].error_zh.is_none());

        let fail = index_view_failed("无法连接 GitHub，请重试", "2026-11-03T09:00:00Z");
        assert!(fail.packs.is_empty());
        assert_eq!(fail.meta.total, 0);
        assert!(!fail.meta.sources[0].ok);
        assert_eq!(
            fail.meta.sources[0].error_zh.as_deref(),
            Some("无法连接 GitHub，请重试")
        );
        // Health bar must not read this as a successful "已加载 0 个".
        assert!(!fail.meta.sources[0].ok || fail.meta.total > 0);
    }

    #[test]
    fn index_url_stays_tip_pinned() {
        assert!(INDEX_URL.contains("anka-afk/astrbot-meme-pack-index"));
        assert!(INDEX_URL.ends_with("community-index.json"));
    }
}
