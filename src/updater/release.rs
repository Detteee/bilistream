use super::{get_platform_asset, ReleaseInfo, GITHUB_API_BASE, GITHUB_REPO};
use std::io;

pub(super) const MAX_METADATA_BYTES: usize = 1024 * 1024;
const MAX_CHECKSUM_BYTES: usize = 64 * 1024;

pub(super) struct Source {
    pub(super) asset: String,
    tag: String,
    url: reqwest::Url,
}

pub(super) struct Verified {
    pub(super) bytes: u64,
    pub(super) digest: [u8; 32],
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "更新发布地址、资源或校验信息无效",
    )
}

impl Source {
    pub(super) fn parse(value: &str) -> io::Result<Self> {
        let url = reqwest::Url::parse(value).map_err(|_| invalid())?;
        let parts: Vec<_> = url.path_segments().ok_or_else(invalid)?.collect();
        if url.scheme() != "https"
            || url.host_str() != Some("github.com")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || parts.len() != 6
            || format!("{}/{}", parts[0], parts[1]) != GITHUB_REPO
            || parts[2..4] != ["releases", "download"]
            || parts[4].is_empty()
            || parts[4].len() > 128
            || !parts[4]
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-_".contains(&byte))
            || ![
                "bilistream_linux.tar.gz",
                "bilistream_windows.zip",
                "bilistream_for_macos.tar.gz",
            ]
            .contains(&parts[5])
        {
            return Err(invalid());
        }
        Ok(Self {
            asset: parts[5].to_owned(),
            tag: parts[4].to_owned(),
            url,
        })
    }

    pub(super) async fn resolve(&self, client: &reqwest::Client) -> io::Result<Verified> {
        let response = client
            .get(format!(
                "{GITHUB_API_BASE}/{GITHUB_REPO}/releases/tags/{}",
                self.tag
            ))
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| io::Error::other(error.without_url()))?;
        let bytes =
            crate::plugins::http::response_bytes_limited(response, MAX_METADATA_BYTES).await?;
        let release: ReleaseInfo = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        let (checksum_url, asset_bytes) = self.validate_release(&release)?;
        let response = client
            .get(checksum_url)
            .timeout(std::time::Duration::from_secs(10))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| io::Error::other(error.without_url()))?;
        let checksums =
            crate::plugins::http::response_bytes_limited(response, MAX_CHECKSUM_BYTES).await?;
        Ok(Verified {
            bytes: asset_bytes,
            digest: checksum(&checksums, &self.asset)?,
        })
    }

    fn validate_release(&self, release: &ReleaseInfo) -> io::Result<(reqwest::Url, u64)> {
        let asset = get_platform_asset(&release.assets).ok_or_else(invalid)?;
        if release.tag_name != self.tag
            || asset.name != self.asset
            || release
                .assets
                .iter()
                .filter(|entry| entry.name == self.asset)
                .count()
                != 1
            || release
                .assets
                .iter()
                .filter(|entry| entry.name == "SHA256SUMS")
                .count()
                != 1
            || reqwest::Url::parse(&asset.browser_download_url)
                .ok()
                .as_ref()
                != Some(&self.url)
            || asset.size == 0
            || asset.size > super::package::MAX_COMPRESSED_BYTES
        {
            return Err(invalid());
        }
        let mut checksum_url = self.url.clone();
        checksum_url
            .path_segments_mut()
            .map_err(|_| invalid())?
            .pop()
            .push("SHA256SUMS");
        if !release.assets.iter().any(|asset| {
            asset.name == "SHA256SUMS"
                && asset.size > 0
                && asset.size <= MAX_CHECKSUM_BYTES as u64
                && reqwest::Url::parse(&asset.browser_download_url)
                    .ok()
                    .as_ref()
                    == Some(&checksum_url)
        }) {
            return Err(invalid());
        }
        Ok((checksum_url, asset.size))
    }
}

fn checksum(bytes: &[u8], name: &str) -> io::Result<[u8; 32]> {
    let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    let mut found = None;
    for line in text.lines().filter(|line| !line.is_empty()) {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() != 2
            || fields[0].len() != 64
            || !fields[0].bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(invalid());
        }
        if fields[1].trim_start_matches('*') == name {
            if found.is_some() {
                return Err(invalid());
            }
            let mut digest = [0; 32];
            for (index, byte) in digest.iter_mut().enumerate() {
                *byte = u8::from_str_radix(&fields[0][index * 2..index * 2 + 2], 16)
                    .map_err(|_| invalid())?;
            }
            found = Some(digest);
        }
    }
    found.ok_or_else(invalid)
}

#[cfg(test)]
#[path = "release_tests.rs"]
mod tests;
