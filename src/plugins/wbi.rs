use md5::{Digest, Md5};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::Write as _;
use std::io;
use std::sync::{Arc, LazyLock};
use std::time::{SystemTime, UNIX_EPOCH};

const WBI_CACHE_DURATION: u64 = 12 * 60 * 60; // 12 hours in seconds
const WBI_CACHE_RECORD: &str = "bilibili-wbi-cache";
const NAV_URL: &str = "https://api.bilibili.com/x/web-interface/nav";
const MAX_NAV_BYTES: usize = 256 * 1024;
static REFRESH: LazyLock<Arc<tokio::sync::Mutex<()>>> =
    LazyLock::new(|| Arc::new(tokio::sync::Mutex::new(())));

#[derive(Deserialize, Serialize)]
struct Keys {
    img: String,
    sub: String,
    fetched_at: u64,
}

impl Keys {
    fn valid(&self, now: u64) -> bool {
        [self.img.as_str(), self.sub.as_str()]
            .iter()
            .all(|key| key.len() == 32 && key.bytes().all(|byte| byte.is_ascii_hexdigit()))
            && now
                .checked_sub(self.fetched_at)
                .is_some_and(|age| age < WBI_CACHE_DURATION)
    }

    fn mixin(&self) -> io::Result<String> {
        gen_mixin_key(format!("{}{}", self.img, self.sub))
    }
}

#[derive(Deserialize)]
struct Nav {
    data: NavData,
}

#[derive(Deserialize)]
struct NavData {
    wbi_img: WbiImages,
}

#[derive(Deserialize)]
struct WbiImages {
    img_url: String,
    sub_url: String,
}

const MIXIN_KEY_ENC_TAB: [u8; 64] = [
    46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49, 33, 9, 42, 19, 29,
    28, 14, 39, 12, 38, 41, 13, 37, 48, 7, 16, 24, 55, 40, 61, 26, 17, 0, 1, 60, 51, 30, 4, 22, 25,
    54, 21, 56, 59, 6, 63, 57, 62, 11, 36, 20, 34, 44, 52,
];

fn unix_time_secs(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn current_unix_time_secs() -> u64 {
    unix_time_secs(SystemTime::now())
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn gen_mixin_key(raw_wbi_key: impl AsRef<[u8]>) -> Result<String, io::Error> {
    let raw_wbi_key = raw_wbi_key.as_ref();
    let mut mixin_key = String::with_capacity(32);

    for &index in MIXIN_KEY_ENC_TAB.iter().take(32) {
        let byte = raw_wbi_key.get(index as usize).ok_or_else(|| {
            invalid_data(format!(
                "invalid WBI key length: {} bytes, missing index {}",
                raw_wbi_key.len(),
                index
            ))
        })?;
        mixin_key.push(*byte as char);
    }

    Ok(mixin_key)
}

fn url_encode(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC)
        .to_string()
        .replace('+', "%20")
}

fn calculate_w_rid(params: &BTreeMap<&str, String>, mixin_key: &str) -> String {
    let encoded_params: Vec<String> = params
        .iter()
        .map(|(k, v)| format!("{}={}", k, url_encode(v)))
        .collect();
    let param_string = encoded_params.join("&");
    let string_to_hash = format!("{}{}", param_string, mixin_key);
    md5_hex(&string_to_hash)
}

fn wbi_key_from_url(url: &str, field: &str) -> Result<String, io::Error> {
    let parsed =
        reqwest::Url::parse(url).map_err(|_| invalid_data(format!("invalid {field} WBI URL")))?;
    parsed
        .path_segments()
        .and_then(|mut parts| parts.next_back())
        .and_then(|segment| segment.strip_suffix(".png"))
        .filter(|key| key.len() == 32 && key.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_owned)
        .ok_or_else(|| invalid_data(format!("invalid {field} WBI key")))
}

fn cached(store: &crate::storage::Store) -> Option<Keys> {
    let record = store.read(WBI_CACHE_RECORD).ok()??;
    let keys: Keys = serde_json::from_value(record.value).ok()?;
    keys.valid(current_unix_time_secs()).then_some(keys)
}

async fn get_mixin_key(
    agent: &reqwest::Client,
    store: Arc<crate::storage::Store>,
    refresh: Arc<tokio::sync::Mutex<()>>,
    nav_url: &str,
) -> io::Result<String> {
    if let Some(keys) = cached(&store) {
        return keys.mixin();
    }
    let refresh = refresh.lock_owned().await;
    if let Some(keys) = cached(&store) {
        return keys.mixin();
    }
    let response = agent
        .get(nav_url)
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/58.0.3029.110 Safari/537.3")
        .header("Referer", "https://www.bilibili.com/")
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await.and_then(reqwest::Response::error_for_status)
        .map_err(|error| io::Error::other(error.without_url()))?;
    if !response.status().is_success() {
        return Err(io::Error::other(format!(
            "WBI API 返回 HTTP {}",
            response.status()
        )));
    }
    let bytes = super::http::response_bytes_limited(response, MAX_NAV_BYTES).await?;
    let nav: Nav =
        serde_json::from_slice(&bytes).map_err(|_| invalid_data("invalid WBI response"))?;
    let keys = Keys {
        img: wbi_key_from_url(&nav.data.wbi_img.img_url, "img_url")?,
        sub: wbi_key_from_url(&nav.data.wbi_img.sub_url, "sub_url")?,
        fetched_at: current_unix_time_secs(),
    };
    let mixin = keys.mixin()?;
    tokio::task::spawn_blocking(move || {
        let _refresh = refresh;
        store.write(
            WBI_CACHE_RECORD,
            serde_json::to_value(keys).map_err(io::Error::other)?,
        )?;
        Ok::<_, io::Error>(mixin)
    })
    .await
    .map_err(io::Error::other)?
}

/// Sign `params` with WBI (`wts` + `w_rid`) and return the query string.
pub(crate) async fn signed_query(
    agent: &reqwest::Client,
    mut params: BTreeMap<&str, String>,
) -> Result<String, Box<dyn Error>> {
    let mixin_key = get_mixin_key(
        agent,
        crate::storage::global()?,
        Arc::clone(&REFRESH),
        NAV_URL,
    )
    .await?;
    let wts = current_unix_time_secs().to_string();
    params.insert("wts", wts);
    let w_rid = calculate_w_rid(&params, &mixin_key);

    let mut query: Vec<String> = params.iter().map(|(k, v)| format!("{k}={v}")).collect();
    query.push(format!("w_rid={w_rid}"));
    Ok(query.join("&"))
}

/// Lowercase hex MD5, the digest form Bilibili's signed endpoints expect.
pub fn md5_hex(input: &str) -> String {
    let mut hasher = Md5::new();
    hasher.update(input.as_bytes());
    let mut digest = String::with_capacity(32);
    for byte in hasher.finalize() {
        let _ = write!(digest, "{:02x}", byte);
    }
    digest
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL_WBI_KEY: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789ab";

    #[test]
    fn mixin_key_rejects_short_wbi_key() {
        assert!(gen_mixin_key("short").is_err());
    }

    #[test]
    fn mixin_key_accepts_full_wbi_key() {
        let key = gen_mixin_key(FULL_WBI_KEY).expect("64-byte WBI key should be accepted");
        assert_eq!(key, "UVsc1ixGpYkF6dTJBRfXHjQtDCoNmMPn");
        assert_eq!(key.len(), 32);
    }

    #[test]
    fn w_rid_hashes_sorted_encoded_params() {
        let mixin = gen_mixin_key(FULL_WBI_KEY).unwrap();
        let mut params = BTreeMap::new();
        params.insert("id", "1".to_string());
        params.insert("wts", "0".to_string());
        assert_eq!(
            calculate_w_rid(&params, &mixin),
            "67492f9892448babed772849f0432714"
        );
    }

    #[test]
    fn wbi_key_from_url_extracts_file_stem() {
        assert_eq!(
            wbi_key_from_url(
                "https://i0.hdslb.com/bfs/wbi/0123456789abcdef0123456789abcdef.png",
                "img_url"
            )
            .unwrap(),
            "0123456789abcdef0123456789abcdef"
        );
        assert!(wbi_key_from_url("https://i0.hdslb.com/bfs/wbi/", "img_url").is_err());
    }
}

#[cfg(test)]
mod cache_tests;

#[cfg(test)]
mod md5_hex_tests {
    use super::md5_hex;

    #[test]
    fn matches_known_digests() {
        assert_eq!(md5_hex(""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex("abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5_hex("k"), "8ce4b16b22b58894aa86c421e8759df3");
        // Leading 0x0e byte: guards against a non-padded hex formatter.
        assert_eq!(md5_hex("240610708"), "0e462097431906509019562988736854");
    }
}
