use super::stream_item::StreamItem;
use crate::config::Config;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const AVATAR_RETRY: Duration = Duration::from_secs(4 * 60);

pub(crate) type ChannelPhotos = HashMap<String, String>;

#[derive(Default)]
struct AvatarCache {
    photos: Arc<ChannelPhotos>,
    missing: HashSet<String>,
    retry_at: Option<Instant>,
}

impl AvatarCache {
    fn wanted(&mut self, ids: &[String], now: Instant) -> Vec<String> {
        if self.retry_at.is_some_and(|at| at <= now) {
            self.retry_at = None;
        }
        if self.retry_at.is_some() {
            return Vec::new();
        }
        let mut seen = HashSet::new();
        ids.iter()
            .filter(|id| super::youtube_channel::is_channel_id(id))
            .filter(|id| !self.photos.contains_key(*id) && !self.missing.contains(*id))
            .filter(|id| seen.insert((*id).clone()))
            .cloned()
            .collect()
    }

    fn record(&mut self, asked: &[String], found: &ChannelPhotos) -> bool {
        let mut changed = false;
        for id in asked {
            match found.get(id).filter(|url| is_avatar_url(url)) {
                Some(url) => {
                    if self.photos.get(id) != Some(url) {
                        Arc::make_mut(&mut self.photos).insert(id.clone(), url.clone());
                        changed = true;
                    }
                }
                None => {
                    self.missing.insert(id.clone());
                }
            }
        }
        changed
    }
}

static CACHE: Mutex<Option<AvatarCache>> = Mutex::new(None);
static REFRESH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn with_cache<T>(
    cache: &Mutex<Option<AvatarCache>>,
    read: impl FnOnce(&mut AvatarCache) -> T,
) -> T {
    let mut guard = cache.lock().unwrap_or_else(|error| error.into_inner());
    read(guard.get_or_insert_with(AvatarCache::default))
}

fn is_avatar_url(value: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(value) else {
        return false;
    };
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none_or(|port| port == 443)
        && matches!(
            url.host_str(),
            Some("yt3.ggpht.com" | "yt3.googleusercontent.com")
        )
}

pub(crate) fn cached_photos() -> Arc<ChannelPhotos> {
    with_cache(&CACHE, |cache| cache.photos.clone())
}

pub(crate) fn photos() -> Arc<ChannelPhotos> {
    if let crate::cluster::YtIndexRole::Peer(index) = crate::cluster::yt_index_role() {
        let mut photos = ChannelPhotos::new();
        for stream in &index.discovered {
            if !super::youtube_channel::is_channel_id(&stream.channel.id) {
                continue;
            }
            if let Some(photo) = stream
                .channel
                .photo
                .as_ref()
                .filter(|photo| is_avatar_url(photo))
            {
                photos
                    .entry(stream.channel.id.clone())
                    .or_insert_with(|| photo.clone());
            }
        }
        return Arc::new(photos);
    }
    cached_photos()
}

pub(crate) fn channel_photo(
    channel_id: &str,
    provided: Option<String>,
    photos: &ChannelPhotos,
) -> Option<String> {
    provided.filter(|photo| !photo.is_empty()).or_else(|| {
        if !super::youtube_channel::is_channel_id(channel_id) {
            return None;
        }
        photos
            .get(channel_id)
            .cloned()
            .or_else(|| channel_avatar_url(channel_id))
    })
}

pub(crate) fn channel_avatar_url(channel_id: &str) -> Option<String> {
    super::youtube_channel::is_channel_id(channel_id)
        .then(|| format!("https://holodex.net/statics/channelImg/{channel_id}/100.png"))
}

pub(crate) fn fill_missing_photos(streams: &mut [StreamItem], photos: &ChannelPhotos) {
    for stream in streams {
        if stream
            .channel
            .photo
            .as_deref()
            .is_some_and(|photo| !photo.is_empty())
            || !super::youtube_channel::is_channel_id(&stream.channel.id)
        {
            continue;
        }
        if let Some(photo) = photos.get(&stream.channel.id) {
            stream.channel.photo = Some(photo.clone());
        }
    }
}

fn query_allowed(cfg: &Config) -> bool {
    !crate::cluster::yt_index_role().is_peer() && !cfg.youtube_api_keys().is_empty()
}

pub(crate) async fn refresh(ids: &[String], cfg: &Config) -> bool {
    refresh_with(
        &CACHE,
        ids,
        || query_allowed(cfg),
        |asked| async move {
            super::youtube_data::fetch_channel_thumbnails(
                &cfg.youtube_api_keys(),
                cfg.youtube.proxy.as_deref(),
                &asked,
            )
            .await
            .map_err(|error| error.to_string())
        },
    )
    .await
}

async fn refresh_with<F, Fut>(
    cache: &Mutex<Option<AvatarCache>>,
    ids: &[String],
    allowed: impl Fn() -> bool,
    fetch: F,
) -> bool
where
    F: FnOnce(Vec<String>) -> Fut,
    Fut: Future<Output = Result<ChannelPhotos, String>>,
{
    let _refresh = REFRESH.lock().await;
    if !allowed() {
        return false;
    }
    let now = Instant::now();
    let asked = with_cache(cache, |cache| cache.wanted(ids, now));
    if asked.is_empty() {
        return false;
    }
    match fetch(asked.clone()).await {
        Ok(found) => with_cache(cache, |cache| cache.record(&asked, &found)),
        Err(error) => {
            let first = with_cache(cache, |cache| {
                let first = cache.retry_at.is_none();
                cache.retry_at = Some(now + AVATAR_RETRY);
                first
            });
            if first {
                tracing::warn!("YouTube 频道头像查询失败：{}", error);
            } else {
                tracing::debug!("YouTube 频道头像查询失败：{}", error);
            }
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHANNEL: &str = "UC4w01_HiIMtZeFZocgqB8rw";
    const PHOTO: &str = "https://yt3.ggpht.com/channel-avatar=s800";

    fn item(id: &str) -> StreamItem {
        serde_json::from_value(serde_json::json!({
            "id": id, "title": "Example", "type": "stream", "status": "live",
            "channel": { "id": CHANNEL, "name": "Example" }
        }))
        .unwrap()
    }

    #[test]
    fn supplied_photos_win_and_missing_photos_share_the_channel_result() {
        let photos = [(CHANNEL.to_string(), PHOTO.to_string())]
            .into_iter()
            .collect();
        let mut streams = vec![item("first"), item("second"), item("twitch")];
        let supplied = "https://static-cdn.jtvnw.net/profile.png";
        streams[2].channel.photo = Some(supplied.to_string());
        fill_missing_photos(&mut streams, &photos);
        assert_eq!(streams[0].channel.photo.as_deref(), Some(PHOTO));
        assert_eq!(streams[1].channel.photo.as_deref(), Some(PHOTO));
        assert_eq!(streams[2].channel.photo.as_deref(), Some(supplied));
        assert_eq!(
            streams
                .iter()
                .map(|stream| stream.id.as_str())
                .collect::<Vec<_>>(),
            ["first", "second", "twitch"]
        );
        assert_eq!(
            channel_photo(CHANNEL, Some(String::new()), &photos).as_deref(),
            Some(PHOTO)
        );
        assert_eq!(channel_photo("../invalid", None, &photos), None);
        assert_eq!(
            channel_photo(CHANNEL, None, &ChannelPhotos::new()).as_deref(),
            Some("https://holodex.net/statics/channelImg/UC4w01_HiIMtZeFZocgqB8rw/100.png")
        );
    }

    #[test]
    fn only_valid_requested_channels_are_cached_and_failed_calls_back_off() {
        let now = Instant::now();
        let mut cache = AvatarCache::default();
        let ids = vec![
            CHANNEL.to_string(),
            CHANNEL.to_string(),
            "../invalid".to_string(),
        ];
        assert_eq!(cache.wanted(&ids, now), vec![CHANNEL.to_string()]);
        cache.retry_at = Some(now + AVATAR_RETRY);
        assert!(cache.wanted(&ids, now).is_empty());
        assert_eq!(
            cache.wanted(&ids, now + AVATAR_RETRY),
            vec![CHANNEL.to_string()]
        );
        let found = [
            (CHANNEL.to_string(), PHOTO.to_string()),
            ("unexpected".to_string(), PHOTO.to_string()),
        ]
        .into_iter()
        .collect();
        assert!(cache.record(&[CHANNEL.to_string()], &found));
        assert!(cache.wanted(&ids, now + AVATAR_RETRY).is_empty());
        assert!(!cache.photos.contains_key("unexpected"));
        for url in [
            "http://yt3.ggpht.com/avatar",
            "https://evil.example/avatar",
            "https://yt3.ggpht.com.evil.example/avatar",
            "https://user@yt3.ggpht.com/avatar",
            "https://yt3.ggpht.com:444/avatar",
        ] {
            assert!(!is_avatar_url(url), "{url}");
        }
    }

    #[tokio::test]
    async fn two_videos_and_repeated_consumers_use_one_batch() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = AtomicUsize::new(0);
        let cache = Mutex::new(None);
        let ids = vec![CHANNEL.to_string(), CHANNEL.to_string()];
        for expected in [true, false, false] {
            let changed = refresh_with(
                &cache,
                &ids,
                || true,
                |asked| {
                    calls.fetch_add(1, Ordering::Relaxed);
                    assert_eq!(asked, vec![CHANNEL.to_string()]);
                    async {
                        Ok([(CHANNEL.to_string(), PHOTO.to_string())]
                            .into_iter()
                            .collect())
                    }
                },
            )
            .await;
            assert_eq!(changed, expected);
        }
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            with_cache(&cache, |cache| cache.photos.get(CHANNEL).cloned()).as_deref(),
            Some(PHOTO)
        );
    }

    #[tokio::test]
    async fn peer_reuses_exported_photos_without_a_google_call() {
        use std::collections::BTreeMap;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = AtomicUsize::new(0);
        let mut stream = item("first");
        stream.channel.photo = Some(PHOTO.to_string());
        let index = Arc::new(crate::cluster::YtIndexPayload {
            version: "avatars".to_string(),
            videos: BTreeMap::new(),
            discovered: vec![stream],
        });
        let mut cfg = crate::test_support::config("peer", 0);
        cfg.youtube_api_key = Some("synthetic-not-a-real-key".to_string());
        crate::cluster::with_yt_index_role(crate::cluster::YtIndexRole::Peer(index), async {
            assert_eq!(photos().get(CHANNEL).map(String::as_str), Some(PHOTO));
            let changed = refresh_with(
                &Mutex::new(None),
                &[CHANNEL.to_string()],
                || query_allowed(&cfg),
                |_| {
                    calls.fetch_add(1, Ordering::Relaxed);
                    async { Err("peer must not call channels.list".to_string()) }
                },
            )
            .await;
            assert!(!changed);
            assert_eq!(calls.load(Ordering::Relaxed), 0);
        })
        .await;
    }

    #[tokio::test]
    async fn failed_public_lookup_does_not_retry_for_each_consumer() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = AtomicUsize::new(0);
        let cache = Mutex::new(None);
        let ids = vec![CHANNEL.to_string()];
        for _attempt in 0..3 {
            assert!(
                !refresh_with(
                    &cache,
                    &ids,
                    || true,
                    |_| {
                        calls.fetch_add(1, Ordering::Relaxed);
                        async { Err("synthetic lookup failure".to_string()) }
                    }
                )
                .await
            );
        }
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(with_cache(&cache, |cache| cache.retry_at.is_some()));
    }
}
