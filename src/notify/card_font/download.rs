//! Download / URL helpers shared by FontLibrary installs.

use axum::http::StatusCode;
use std::time::Duration;

use super::InstallError;

pub(super) const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(120);
pub(super) const MAX_BYTES: usize = 40 * 1024 * 1024;

#[derive(Debug, Clone, Copy)]
pub(super) struct Source {
    pub id: &'static str,
    pub label: &'static str,
    pub size: u64,
    pub urls: &'static [&'static str],
    pub sha256: &'static str,
}

/// Pinned releases; the checksum is the integrity check. Templates only —
/// not permanent 「我的字体」 rows until the Owner fills one in.
pub(super) const SOURCES: [Source; 5] = [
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

/// Outline emoji face for title symbols. Not a CJK catalog entry.
pub(super) const EMOJI_SOURCE: Source = Source {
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
pub(super) enum Accept {
    Cjk,
    Emoji,
}

impl Accept {
    pub(super) fn ok(self, bytes: &[u8]) -> bool {
        match self {
            Self::Cjk => super::super::qq::card::validate_font_bytes(bytes),
            Self::Emoji => super::super::qq::card::validate_emoji_font_bytes(bytes),
        }
    }

    pub(super) fn invalid_message(self) -> &'static str {
        match self {
            Self::Cjk => "这个文件不是可用的CJK字体",
            Self::Emoji => "这个文件不是可用的符号字体",
        }
    }
}

pub(super) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    hash.update(bytes);
    format!("{:x}", hash.finalize())
}

pub(super) fn url_host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .filter(|host| !host.is_empty())
        .unwrap_or_else(|| "字体源".to_string())
}

/// Custom URLs are admin-supplied; only public HTTPS targets are accepted.
pub(super) fn custom_url_ok(url: &str) -> bool {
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

pub(super) async fn download_any(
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
    fn download_logs_name_the_host_not_the_path() {
        assert_eq!(
            url_host("https://raw.githubusercontent.com/lxgw/font.ttf"),
            "raw.githubusercontent.com"
        );
        assert_eq!(url_host("not a url"), "字体源");
    }

    #[test]
    fn the_catalog_names_every_pinned_font() {
        let ids: Vec<_> = SOURCES.iter().map(|source| source.id).collect();
        assert_eq!(ids, ["marker_gothic", "wenkai", "yuan975", "yozai", "kose"]);
        assert_eq!(EMOJI_SOURCE.id, "openmoji");
        assert!(!SOURCES.iter().any(|source| source.id == EMOJI_SOURCE.id));
    }
}
