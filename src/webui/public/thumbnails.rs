//! Server-side thumbnail cache.
//!
//! Holodex thumbnail urls point at YouTube and Twitch CDNs, which viewers in
//! some regions cannot reach. The serving node fetches them once and hands out
//! its own copies instead.
//!
//! The current Holodex response is the whole lifecycle: whatever it references
//! is fetched, whatever it stopped referencing is deleted. That bounds the
//! cache by construction — one file per currently listed stream — with no TTL
//! or size sweep to tune.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use futures_util::{stream, StreamExt};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Hosts a thumbnail may be fetched from. An url outside this list is left
/// pointing upstream rather than proxied, so the node cannot be aimed at
/// arbitrary addresses by whatever Holodex returns.
const ALLOWED_HOSTS: &[&str] = &[
    "i.ytimg.com",
    "img.youtube.com",
    "yt3.ggpht.com",
    "yt3.googleusercontent.com",
    "static-cdn.jtvnw.net",
    "vod-secure.twitch.tv",
    "nicovideo.cdn.nimg.jp",
    "img.cdn.nimg.jp",
    "listing-thumbnail.live.nicovideo.jp",
    "holodex.net",
];

/// A thumbnail past this size is not a thumbnail.
const MAX_BYTES: usize = 512 * 1024;

const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const FETCH_CONCURRENCY: usize = 2;
/// Finish and publish each batch even when a long list has stalled images.
const RECONCILE_BUDGET: Duration = Duration::from_secs(30);
const IMAGE_RETRY: Duration = Duration::from_secs(4 * 60);
/// After the Holodex channel-image host fails, skip it for one public-list
/// lease so every rebuild does not wait out `FETCH_TIMEOUT`.
const HOLODEX_IMAGE_BACKOFF: Duration = Duration::from_secs(4 * 60);
const HOLODEX_CHANNEL_IMAGE: &str = "https://holodex.net/statics/channelImg/";

static HOLODEX_IMAGES_DOWN_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);
/// Keys are allowlist entries (at most ALLOWED_HOSTS.len()), not arbitrary
/// subdomains. A failed CDN should not consume every image's request deadline.
static HOST_RETRIES: Mutex<Option<HashMap<&'static str, Instant>>> = Mutex::new(None);

/// A url must be missing from this many consecutive good responses before its
/// file is removed, so a stream flickering out of the list does not cause a
/// delete-then-refetch on every cycle.
const MISSING_ROUNDS_BEFORE_DELETE: u32 = 2;

#[derive(Debug, Serialize, Deserialize, Clone)]
struct CacheEntry {
    content_type: String,
    /// Consecutive good responses that did not mention this url.
    #[serde(default)]
    missing_rounds: u32,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
struct CacheIndex {
    entries: HashMap<String, CacheEntry>,
}

static INDEX: RwLock<Option<CacheIndex>> = RwLock::new(None);

#[derive(Default)]
struct Reconciler {
    failed: HashMap<String, Instant>,
}

static RECONCILER: OnceLock<tokio::sync::Mutex<Reconciler>> = OnceLock::new();

#[derive(Default)]
pub(super) struct Reconciled {
    pub changed: bool,
    pub pending: bool,
}

/// Content-addressed by url, so a changed thumbnail is a new key and the
/// stored bytes can be served as immutable.
pub(crate) fn thumbnail_key(url: &str) -> String {
    let digest = Sha256::digest(url.as_bytes());
    hex_prefix(&digest, 16)
}

fn hex_prefix(bytes: &[u8], chars: usize) -> String {
    bytes
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 0x0f])
        .take(chars)
        .map(|nibble| char::from_digit(nibble as u32, 16).unwrap_or('0'))
        .collect()
}

fn cache_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .map(|exe| exe.with_file_name("cache").join("thumbnails"))
}

fn index_path(dir: &Path) -> PathBuf {
    dir.join("index.json")
}

fn file_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{key}.img"))
}

/// True when the url is one this node will fetch.
pub(crate) fn host_is_allowed(url: &str) -> bool {
    allowed_host(url).is_some()
}

fn allowed_host(url: &str) -> Option<&'static str> {
    let host = host_of(url)?;
    ALLOWED_HOSTS
        .iter()
        .copied()
        .find(|allowed| host == *allowed || host.ends_with(&format!(".{allowed}")))
}

fn host_of(url: &str) -> Option<String> {
    // Use the same URL parser as reqwest, including its backslash handling.
    let url = reqwest::Url::parse(url).ok()?;
    (url.scheme() == "https").then_some(())?;
    url.host_str().map(str::to_owned)
}

/// The path a stream's thumbnail should point at, once cached.
pub(super) fn public_path(key: &str) -> String {
    format!("/t/{key}")
}

// Index ---------------------------------------------------------------------

async fn load_index(dir: &Path) -> CacheIndex {
    match tokio::fs::read_to_string(index_path(dir)).await {
        Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
        Err(_) => CacheIndex::default(),
    }
}

async fn save_index(dir: &Path, index: &CacheIndex) {
    let Ok(body) = serde_json::to_string(index) else {
        return;
    };
    if let Err(e) = tokio::fs::write(index_path(dir), body).await {
        tracing::debug!("缩略图索引写入失败：{}", e);
    }
}

fn cached_entry(key: &str) -> Option<CacheEntry> {
    INDEX.read().ok()?.as_ref()?.entries.get(key).cloned()
}

/// The stored bytes and content type for a key.
pub(crate) async fn read_thumbnail(key: &str) -> Option<(Vec<u8>, String)> {
    // Reject anything that is not a plain hex key before touching the path,
    // so a crafted key cannot escape the cache directory.
    if !key.chars().all(|c| c.is_ascii_hexdigit()) || key.is_empty() {
        return None;
    }
    let entry = cached_entry(key)?;
    let dir = cache_dir()?;
    let bytes = tokio::fs::read(file_path(&dir, key)).await.ok()?;
    Some((bytes, entry.content_type))
}

/// Cache key for a public `/t/{key}` path or an allowed upstream image url.
pub(crate) fn cache_key_for_image_url(url: &str) -> Option<String> {
    if let Some(key) = url.strip_prefix("/t/") {
        let key = key.trim_end_matches('/');
        return (!key.is_empty() && key.chars().all(|c| c.is_ascii_hexdigit()))
            .then(|| key.to_string());
    }
    host_is_allowed(url).then(|| thumbnail_key(url))
}

/// Bytes already stored for this url, if the public list fetched it.
pub(crate) async fn bytes_for(url: &str) -> Option<Vec<u8>> {
    let key = cache_key_for_image_url(url)?;
    read_thumbnail(&key).await.map(|(bytes, _)| bytes)
}

// Reconcile -----------------------------------------------------------------

/// Fetches what the current response references and deletes what it no longer
/// does.
///
/// `urls` must come from a *successful* Holodex fetch. An empty list from a
/// failed poll would delete the whole cache and leave the page on placeholders
/// until the next success, so callers skip this entirely on failure.
pub(super) async fn reconcile(urls: &[String]) -> Reconciled {
    // Only this owner reads/modifies/publishes the index, including disk I/O.
    // Callers share completed files and failure backoff across overlapping lists.
    let mut reconciler = RECONCILER.get_or_init(Default::default).lock().await;
    let Some(dir) = cache_dir() else {
        return Reconciled::default();
    };
    if tokio::fs::create_dir_all(&dir).await.is_err() {
        return Reconciled::default();
    }

    let cached_index = INDEX.read().ok().and_then(|guard| guard.clone());
    let first_load = cached_index.is_none();
    let mut index = match cached_index {
        Some(index) => index,
        None => reconcile_index_with_disk(&dir).await,
    };

    let mut wanted: Vec<(String, String)> = urls
        .iter()
        .filter(|url| host_is_allowed(url))
        .map(|url| (thumbnail_key(url), url.clone()))
        .collect();
    wanted.sort_unstable();
    wanted.dedup_by(|a, b| a.0 == b.0);
    let now = Instant::now();
    reconciler
        .failed
        .retain(|key, retry| *retry > now && wanted.iter().any(|(wanted, _)| wanted == key));

    for (key, _) in &wanted {
        if let Some(entry) = index.entries.get_mut(key) {
            entry.missing_rounds = 0;
        }
    }
    let result = reconcile_missing(&mut reconciler, &mut index, &wanted, |key, url| {
        let dir = &dir;
        async move { fetch_thumbnail(dir, &key, &url).await }
    })
    .await;
    let before_delete = index.entries.len();
    delete_unreferenced(&dir, &mut index, &wanted).await;
    let changed = first_load || result.changed || before_delete != index.entries.len();
    save_index(&dir, &index).await;
    store_index(index);
    Reconciled { changed, ..result }
}

/// At most two missing images are admitted at once. Each completed result is
/// retained when the cycle deadline cancels remaining requests. A next cycle
/// continues missing work, while failures wait out their retry interval.
async fn reconcile_missing<F, Fut>(
    reconciler: &mut Reconciler,
    index: &mut CacheIndex,
    wanted: &[(String, String)],
    mut fetch: F,
) -> Reconciled
where
    F: FnMut(String, String) -> Fut,
    Fut: std::future::Future<Output = Option<CacheEntry>>,
{
    let missing: Vec<_> = wanted
        .iter()
        .filter(|(key, _)| !index.entries.contains_key(key) && !reconciler.failed.contains_key(key))
        .cloned()
        .collect();
    let deadline = tokio::time::Instant::now() + RECONCILE_BUDGET;
    let downloads = stream::iter(missing)
        .map(|(key, url)| {
            let download = fetch(key.clone(), url);
            async move { (key, download.await) }
        })
        .buffer_unordered(FETCH_CONCURRENCY);
    tokio::pin!(downloads);
    let mut result = Reconciled::default();
    loop {
        match tokio::time::timeout_at(deadline, downloads.next()).await {
            Ok(Some((key, Some(entry)))) => {
                index.entries.insert(key, entry);
                result.changed = true;
            }
            Ok(Some((key, None))) => {
                reconciler.failed.insert(key, Instant::now() + IMAGE_RETRY);
            }
            Ok(None) => break,
            Err(_) => {
                result.pending = true;
                break;
            }
        }
    }
    result
}

fn store_index(index: CacheIndex) {
    if let Ok(mut guard) = INDEX.write() {
        *guard = Some(index);
    }
}

/// On the first pass, drop index entries whose file vanished and delete files
/// the index does not know about, so a crash mid-write cannot orphan either.
async fn reconcile_index_with_disk(dir: &Path) -> CacheIndex {
    let mut index = load_index(dir).await;

    index.entries.retain(|key, _| file_path(dir, key).exists());

    if let Ok(mut entries) = tokio::fs::read_dir(dir).await {
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            if path.file_name().is_some_and(|name| name == "index.json") {
                continue;
            }
            let known = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| index.entries.contains_key(stem));
            if !known {
                let _ = tokio::fs::remove_file(&path).await;
            }
        }
    }

    index
}

/// Ages entries the response no longer mentions and names the ones that have
/// been absent long enough to remove. Pure so the lifecycle can be tested
/// without a filesystem or a network.
fn mark_missing_and_collect_doomed(index: &mut CacheIndex, wanted_keys: &[String]) -> Vec<String> {
    let mut doomed = Vec::new();

    for (key, entry) in index.entries.iter_mut() {
        if wanted_keys.iter().any(|wanted| wanted == key) {
            continue;
        }
        entry.missing_rounds += 1;
        if entry.missing_rounds >= MISSING_ROUNDS_BEFORE_DELETE {
            doomed.push(key.clone());
        }
    }

    doomed
}

async fn delete_unreferenced(dir: &Path, index: &mut CacheIndex, wanted: &[(String, String)]) {
    let wanted_keys: Vec<String> = wanted.iter().map(|(key, _)| key.clone()).collect();

    for key in mark_missing_and_collect_doomed(index, &wanted_keys) {
        let _ = tokio::fs::remove_file(file_path(dir, &key)).await;
        index.entries.remove(&key);
    }
}

/// Whether this url's bytes are already stored. A miss is what tells the
/// public list to ask YouTube for the channel avatar instead.
pub(super) fn thumbnail_cached(url: &str) -> bool {
    let key = thumbnail_key(url);
    INDEX
        .read()
        .ok()
        .and_then(|guard| guard.as_ref().map(|index| index.entries.contains_key(&key)))
        .unwrap_or(false)
}

/// The Holodex channel-image host failed recently. Callers can use a YouTube
/// CDN url without waiting on another timeout.
pub(super) fn holodex_channel_images_down() -> bool {
    with_holodex_images(|until| until.is_some_and(|until| until > Instant::now()))
}

fn holodex_channel_image(url: &str) -> bool {
    url.starts_with(HOLODEX_CHANNEL_IMAGE)
}

fn with_holodex_images<T>(f: impl FnOnce(&mut Option<Instant>) -> T) -> T {
    let mut guard = HOLODEX_IMAGES_DOWN_UNTIL.lock().unwrap_or_else(|poisoned| {
        tracing::warn!("检测到 Poisoned 锁，已强制恢复 Holodex 封面故障标记");
        poisoned.into_inner()
    });
    f(&mut guard)
}

fn note_holodex_channel_images_down() {
    with_holodex_images(|until| *until = Some(Instant::now() + HOLODEX_IMAGE_BACKOFF));
}

fn note_holodex_channel_images_up() {
    with_holodex_images(|until| *until = None);
}

/// Transport failures and 5xx mean the host is down. A 4xx is that one image.
fn upstream_outage(transport_error: bool, status: Option<reqwest::StatusCode>) -> bool {
    transport_error || status.is_some_and(|status| status.is_server_error())
}

fn host_waiting(url: &str, failed: bool) -> bool {
    let Some(host) = allowed_host(url) else {
        return false;
    };
    let now = Instant::now();
    let mut guard = HOST_RETRIES
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let retries = guard.get_or_insert_with(HashMap::new);
    retries.retain(|_, until| *until > now);
    if failed {
        retries.insert(host, now + IMAGE_RETRY);
    }
    retries.contains_key(host)
}

async fn fetch_thumbnail(dir: &Path, key: &str, url: &str) -> Option<CacheEntry> {
    if host_waiting(url, false) || (holodex_channel_image(url) && holodex_channel_images_down()) {
        return None;
    }
    let client = thumbnail_client().ok()?;
    // JPEG/PNG only: the 「查询」 card cannot decode WebP, and YouTube's CDN
    // prefers WebP when Accept is missing or lists it.
    let response = match client
        .get(url)
        .header(
            "User-Agent",
            concat!("bilistream/", env!("CARGO_PKG_VERSION")),
        )
        .header("Accept", "image/jpeg,image/png")
        .timeout(FETCH_TIMEOUT)
        .send()
        .await
    {
        Ok(response) => response,
        Err(_) => {
            host_waiting(url, true);
            if holodex_channel_image(url) {
                note_holodex_channel_images_down();
            }
            return None;
        }
    };
    if !response.status().is_success() {
        if upstream_outage(false, Some(response.status())) {
            host_waiting(url, true);
        }
        if holodex_channel_image(url) && upstream_outage(false, Some(response.status())) {
            note_holodex_channel_images_down();
        }
        return None;
    }

    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .to_string();
    if !content_type.starts_with("image/") {
        return None;
    }

    let bytes = crate::plugins::http::response_bytes_limited(response, MAX_BYTES)
        .await
        .ok()?;
    if bytes.is_empty() {
        return None;
    }

    tokio::fs::write(file_path(dir, key), &bytes).await.ok()?;

    if holodex_channel_image(url) {
        note_holodex_channel_images_up();
    }
    Some(CacheEntry {
        content_type,
        missing_rounds: 0,
    })
}

fn thumbnail_client() -> Result<reqwest::Client, &'static str> {
    static CLIENT: OnceLock<Result<reqwest::Client, reqwest::Error>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(FETCH_TIMEOUT)
                .timeout(FETCH_TIMEOUT)
                .build()
        })
        .as_ref()
        .cloned()
        .map_err(|_| "无法初始化缩略图客户端")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn image_batches_bound_concurrency_and_reuse_successes_and_failures() {
        let mut reconciler = Reconciler::default();
        let mut index = CacheIndex::default();
        let wanted: Vec<_> = (0..6)
            .map(|n| (n.to_string(), format!("fixture-{n}")))
            .collect();
        let active = std::cell::Cell::new(0);
        let peak = std::cell::Cell::new(0);
        let calls = std::cell::Cell::new(0);
        let result = reconcile_missing(&mut reconciler, &mut index, &wanted, |key, _| {
            calls.set(calls.get() + 1);
            let active = &active;
            let peak = &peak;
            async move {
                active.set(active.get() + 1);
                peak.set(peak.get().max(active.get()));
                tokio::time::sleep(Duration::from_secs(1)).await;
                active.set(active.get() - 1);
                (key != "2").then(|| CacheEntry {
                    content_type: "image/jpeg".into(),
                    missing_rounds: 0,
                })
            }
        })
        .await;
        assert_eq!(calls.get(), 6);
        assert_eq!(peak.get(), FETCH_CONCURRENCY);
        assert_eq!(active.get(), 0);
        assert!(result.changed);
        assert!(!result.pending);
        assert_eq!(index.entries.len(), 5);
        assert_eq!(reconciler.failed.len(), 1);
        let again = reconcile_missing(&mut reconciler, &mut index, &wanted, |_, _| async {
            panic!("an overlapping list must reuse cached files and failure backoff");
        })
        .await;
        assert!(!again.changed);
        assert!(!again.pending);
        assert_eq!(
            index.entries.len(),
            5,
            "a later batch cannot overwrite completed entries"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn cycle_deadline_retains_completed_files_and_drops_stalled_downloads() {
        struct Active<'a>(&'a std::cell::Cell<usize>);
        impl Drop for Active<'_> {
            fn drop(&mut self) {
                self.0.set(self.0.get() - 1);
            }
        }
        let active = std::cell::Cell::new(0);
        let mut reconciler = Reconciler::default();
        let mut index = CacheIndex::default();
        let wanted: Vec<_> = (0..8)
            .map(|n| (n.to_string(), format!("fixture-{n}")))
            .collect();
        let result = reconcile_missing(&mut reconciler, &mut index, &wanted, |key, _| {
            let active = &active;
            async move {
                active.set(active.get() + 1);
                let _active = Active(active);
                if key == "0" {
                    Some(CacheEntry {
                        content_type: "image/png".into(),
                        missing_rounds: 0,
                    })
                } else {
                    std::future::pending().await
                }
            }
        })
        .await;
        assert!(result.pending);
        assert!(result.changed);
        assert_eq!(index.entries.len(), 1);
        assert!(index.entries.contains_key("0"));
        assert_eq!(
            active.get(),
            0,
            "the deadline must drop every admitted download"
        );
    }

    #[tokio::test]
    async fn thumbnail_redirects_never_contact_the_destination() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        crate::install_crypto_provider();
        let hits = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&hits);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = axum::Router::new()
            .route(
                "/redirect",
                axum::routing::get(|| async {
                    axum::response::Redirect::temporary("/private-image")
                }),
            )
            .route(
                "/private-image",
                axum::routing::get(move || async move {
                    seen.fetch_add(1, Ordering::SeqCst);
                    (
                        [(axum::http::header::CONTENT_TYPE, "image/jpeg")],
                        "private-bytes",
                    )
                }),
            );
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let result = fetch_thumbnail(
            &std::env::temp_dir(),
            "unused-redirect-test",
            &format!("http://{address}/redirect"),
        )
        .await;
        assert!(result.is_none());
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        server.abort();
    }

    #[test]
    fn a_holodex_channel_image_outage_is_a_transport_failure_or_5xx() {
        use reqwest::StatusCode;
        assert!(upstream_outage(true, None));
        assert!(upstream_outage(false, Some(StatusCode::BAD_GATEWAY)));
        assert!(!upstream_outage(false, Some(StatusCode::NOT_FOUND)));
        assert!(!upstream_outage(false, None));
    }

    #[test]
    fn only_known_cdns_are_fetched() {
        assert!(host_is_allowed("https://i.ytimg.com/vi/abc/maxres.jpg"));
        assert!(host_is_allowed(
            "https://static-cdn.jtvnw.net/previews/x.jpg"
        ));
        assert!(host_is_allowed("https://yt3.ggpht.com/a/photo.jpg"));
        assert!(host_is_allowed(
            "https://listing-thumbnail.live.nicovideo.jp?image=prod-lv1/t.jpg&w=640&h=360"
        ));

        assert!(!host_is_allowed("https://evil.example.com/x.jpg"));
        assert!(!host_is_allowed("https://127.0.0.1/x.jpg"));
        assert!(!host_is_allowed("https://[::1]:8080/x.jpg"));
    }

    /// The node fetches these itself, so cleartext would be fetched on a
    /// viewer's behalf over the node's network.
    #[test]
    fn plain_http_is_never_fetched() {
        assert!(!host_is_allowed("http://i.ytimg.com/vi/abc/maxres.jpg"));
        assert!(!host_is_allowed("//i.ytimg.com/vi/abc/maxres.jpg"));
        assert!(!host_is_allowed("i.ytimg.com/vi/abc/maxres.jpg"));
    }

    /// A hostname merely *containing* an allowed one must not pass.
    #[test]
    fn lookalike_hosts_are_refused() {
        assert!(!host_is_allowed("https://i.ytimg.com.evil.example/x.jpg"));
        assert!(!host_is_allowed("https://noti.ytimg.com/x.jpg"));
        assert!(!host_is_allowed("https://evil.example/?h=i.ytimg.com"));
        assert!(!host_is_allowed(r"https://evil.example\@i.ytimg.com/x.jpg"));
        assert!(!host_is_allowed("https://i.ytimg.com:invalid/x.jpg"));
    }

    /// A subdomain of an allowed host is still that CDN.
    #[test]
    fn subdomains_of_allowed_hosts_pass() {
        assert!(host_is_allowed("https://lh3.yt3.ggpht.com/x.jpg"));
    }

    /// Credentials in the authority must not be read as the host.
    #[test]
    fn userinfo_cannot_disguise_the_host() {
        assert!(!host_is_allowed("https://i.ytimg.com@evil.example/x.jpg"));
        assert!(host_is_allowed("https://user@i.ytimg.com/x.jpg"));
    }

    #[test]
    fn ports_do_not_change_the_host() {
        assert!(host_is_allowed("https://i.ytimg.com:443/vi/abc/maxres.jpg"));
    }

    #[tokio::test]
    async fn a_key_that_is_not_hex_is_refused_before_touching_the_path() {
        // Path traversal, or anything that is not a key we minted.
        assert!(read_thumbnail("../../etc/passwd").await.is_none());
        assert!(read_thumbnail("..").await.is_none());
        assert!(read_thumbnail("").await.is_none());
        assert!(read_thumbnail("abc/def").await.is_none());
    }

    fn index_with(keys: &[&str]) -> CacheIndex {
        let mut index = CacheIndex::default();
        for key in keys {
            index.entries.insert(
                key.to_string(),
                CacheEntry {
                    content_type: "image/jpeg".to_string(),
                    missing_rounds: 0,
                },
            );
        }
        index
    }

    fn keys(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    /// A stream that drops out of one response and comes back must not cause a
    /// delete-then-refetch every cycle.
    #[test]
    fn a_flicker_does_not_delete_the_file() {
        let mut index = index_with(&["aaa", "bbb"]);

        // Round one: "bbb" is missing, but not for long enough.
        assert!(mark_missing_and_collect_doomed(&mut index, &keys(&["aaa"])).is_empty());
        assert_eq!(index.entries["bbb"].missing_rounds, 1);

        // It comes back, and the counter resets the way reconcile() does.
        index.entries.get_mut("bbb").unwrap().missing_rounds = 0;
        assert!(mark_missing_and_collect_doomed(&mut index, &keys(&["aaa", "bbb"])).is_empty());
        assert_eq!(index.entries["bbb"].missing_rounds, 0);
    }

    #[test]
    fn an_entry_absent_for_two_rounds_is_deleted() {
        let mut index = index_with(&["aaa", "bbb"]);

        assert!(mark_missing_and_collect_doomed(&mut index, &keys(&["aaa"])).is_empty());
        assert_eq!(
            mark_missing_and_collect_doomed(&mut index, &keys(&["aaa"])),
            keys(&["bbb"])
        );
    }

    #[test]
    fn a_referenced_entry_is_never_doomed() {
        let mut index = index_with(&["aaa"]);

        for _ in 0..5 {
            assert!(mark_missing_and_collect_doomed(&mut index, &keys(&["aaa"])).is_empty());
        }
    }

    /// A crash between writing a file and writing the index must not leave
    /// either side orphaned.
    #[tokio::test]
    async fn startup_reconciles_the_index_against_the_files() {
        let dir = std::env::temp_dir().join(format!(
            "bilistream-thumb-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await.unwrap();

        // "aaa" has both file and index entry, "bbb" only an index entry,
        // "ccc" only a file.
        let mut index = index_with(&["aaa", "bbb"]);
        index.entries.remove("nothing");
        tokio::fs::write(file_path(&dir, "aaa"), b"x")
            .await
            .unwrap();
        tokio::fs::write(file_path(&dir, "ccc"), b"x")
            .await
            .unwrap();
        save_index(&dir, &index).await;

        let reconciled = reconcile_index_with_disk(&dir).await;

        assert!(reconciled.entries.contains_key("aaa"));
        assert!(!reconciled.entries.contains_key("bbb"));
        assert!(file_path(&dir, "aaa").exists());
        assert!(!file_path(&dir, "ccc").exists());
        assert!(index_path(&dir).exists());

        tokio::fs::remove_dir_all(&dir).await.unwrap();
    }

    #[test]
    fn query_card_keys_match_the_public_cache() {
        assert_eq!(cache_key_for_image_url("/t/abc123"), Some("abc123".into()));
        assert_eq!(cache_key_for_image_url("/t/"), None);
        assert_eq!(cache_key_for_image_url("/t/../etc"), None);
        let src = "https://yt3.ggpht.com/a.jpg";
        assert_eq!(
            cache_key_for_image_url(src).as_deref(),
            Some(thumbnail_key(src).as_str())
        );
        assert_eq!(cache_key_for_image_url("https://evil.example/x.jpg"), None);
    }
}
