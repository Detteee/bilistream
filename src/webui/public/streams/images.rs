//! Public stream image fallbacks, CDN recovery, and cache rewriting.
use super::super::thumbnails;
use super::payload::PublicStream;
use crate::plugins::stream_item::StreamItem;
use crate::plugins::twitch::channel_id_from_url;
use crate::plugins::youtube_avatars::channel_avatar_url;
use std::collections::HashMap;
use std::sync::Mutex;

/// Holodex omits the thumbnail for plain YouTube streams and for Twitch
/// placeholders, so derive what the dashboard derives. Done here rather than
/// in the page so the cache fetches these too.
pub(super) fn thumbnail_for(stream: &StreamItem) -> Option<String> {
    if let Some(thumbnail) = stream.thumbnail.as_deref().filter(|t| !t.is_empty()) {
        return Some(thumbnail.to_string());
    }

    if stream.stream_type == "placeholder" {
        return stream
            .link
            .as_deref()
            .and_then(channel_id_from_url)
            .map(|login| {
                format!("https://static-cdn.jtvnw.net/previews-ttv/live_user_{login}-640x360.jpg")
            });
    }

    (!stream.id.is_empty()).then(|| format!("https://i.ytimg.com/vi/{}/sddefault.jpg", stream.id))
}

fn channel_id_from_holodex_image(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://holodex.net/statics/channelImg/")?;
    let (id, file) = rest.split_once('/')?;
    (file == "100.png" && channel_avatar_url(id).is_some()).then_some(id)
}

/// Replaces a Holodex channel image the node could not fetch with the YouTube
/// CDN url for that channel. A photo Holodex already supplied is left as-is.
fn apply_cdn_avatars(
    streams: &mut [PublicStream],
    cdn_by_channel: &HashMap<String, String>,
    holodex_fetched: impl Fn(&str) -> bool,
) {
    for stream in streams {
        let Some(photo) = stream.channel_photo.clone() else {
            continue;
        };
        let Some(channel_id) = channel_id_from_holodex_image(&photo) else {
            continue;
        };
        if holodex_fetched(&photo) {
            continue;
        }
        let Some(cdn) = cdn_by_channel
            .get(channel_id)
            .filter(|url| thumbnails::host_is_allowed(url))
        else {
            continue;
        };
        stream.channel_photo = Some(cdn.clone());
    }
}

fn uncached_holodex_channel_ids(streams: &[PublicStream]) -> Vec<String> {
    let mut ids = Vec::new();
    for stream in streams {
        let Some(photo) = stream.channel_photo.as_deref() else {
            continue;
        };
        let Some(channel_id) = channel_id_from_holodex_image(photo) else {
            continue;
        };
        if thumbnails::thumbnail_cached(photo) || ids.iter().any(|id| id == channel_id) {
            continue;
        }
        ids.push(channel_id.to_string());
    }
    ids
}

/// When the Holodex channel image is not in the cache, fill `channel.photo`
/// from YouTube's CDN. One `channels.list` unit covers up to 50 channels, and
/// a hit is remembered so the next rebuild does not ask again.
async fn use_youtube_cdn_avatars(streams: &mut [PublicStream], cfg: &crate::config::Config) {
    let ids = uncached_holodex_channel_ids(streams);
    let changed = crate::plugins::youtube_avatars::refresh(&ids, cfg).await;
    let known = crate::plugins::youtube_avatars::photos();
    apply_cdn_avatars(streams, &known, thumbnails::thumbnail_cached);
    if changed {
        crate::plugins::youtube_index::publish_discovery();
        crate::webui::events::publish(crate::webui::events::HOLODEX);
    }
}

/// Thumbnails and avatars the node will fetch for this list.
fn image_urls(streams: &[PublicStream]) -> Vec<String> {
    streams
        .iter()
        .flat_map(|stream| [stream.thumbnail.clone(), stream.channel_photo.clone()])
        .flatten()
        .collect()
}

/// Points each image at this node's copy. An url the node will not fetch is
/// dropped: the page's CSP only allows same-origin images, so leaving the
/// upstream address would never paint.
fn rewrite_thumbnails(streams: &mut [PublicStream]) {
    for stream in streams {
        for image in [&mut stream.thumbnail, &mut stream.channel_photo] {
            if image.as_deref().is_some_and(thumbnails::thumbnail_cached) {
                rewrite_image(image);
            } else {
                // Missing images use the page's existing placeholder. When
                // hydration completes, the new /t/ URL changes the row/ETag.
                *image = None;
            }
        }
    }
}

fn rewrite_image(url: &mut Option<String>) {
    let Some(src) = url.as_deref() else {
        return;
    };
    if thumbnails::host_is_allowed(src) {
        *url = Some(thumbnails::public_path(&thumbnails::thumbnail_key(src)));
    } else {
        *url = None;
    }
}

/// Use known avatar fallbacks and enqueue missing images without delaying
/// metadata. Query cards retain upstream URLs for their bounded image loader.
pub(crate) fn hydrate_query_images(streams: &mut [PublicStream], cfg: &crate::config::Config) {
    let known = crate::plugins::youtube_avatars::photos();
    apply_cdn_avatars(streams, &known, thumbnails::thumbnail_cached);
    schedule_images(ImageRequest {
        streams: streams.to_vec(),
        cfg: cfg.clone(),
    });
}

pub(super) fn prepare_images(streams: &mut [PublicStream], cfg: &crate::config::Config) {
    hydrate_query_images(streams, cfg);
    rewrite_thumbnails(streams);
}

#[derive(Clone)]
struct ImageRequest {
    streams: Vec<PublicStream>,
    cfg: crate::config::Config,
}

/// One worker and one replaceable latest request. Rebuilds/remaps/query cards
/// never add tasks or queues proportional to callers. A stopped runtime drops
/// the receiver, allowing the next backend runtime to start a new owner.
static IMAGE_REQUESTS: Mutex<Option<tokio::sync::watch::Sender<ImageRequest>>> = Mutex::new(None);

fn schedule_images(request: ImageRequest) {
    let mut slot = IMAGE_REQUESTS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let request = match slot.as_ref() {
        Some(sender) => match sender.send(request) {
            Ok(()) => return,
            Err(error) => error.0,
        },
        None => request,
    };
    let (sender, receiver) = tokio::sync::watch::channel(request);
    *slot = Some(sender);
    tokio::spawn(refresh_images(receiver));
}

fn refresh_images(
    requests: tokio::sync::watch::Receiver<ImageRequest>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
    Box::pin(coalesced_refresh(requests, refresh_image_request))
}

async fn coalesced_refresh<T, F, Fut>(mut requests: tokio::sync::watch::Receiver<T>, mut refresh: F)
where
    T: Clone,
    F: FnMut(T) -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    loop {
        let request = requests.borrow_and_update().clone();
        if !refresh(request).await && requests.changed().await.is_err() {
            return;
        }
    }
}

async fn refresh_image_request(mut request: ImageRequest) -> bool {
    let fetched = image_urls(&request.streams);
    let mut result = thumbnails::reconcile(&fetched).await;
    use_youtube_cdn_avatars(&mut request.streams, &request.cfg).await;
    let resolved = image_urls(&request.streams);
    if resolved != fetched {
        let fallback = thumbnails::reconcile(&resolved).await;
        result.pending |= fallback.pending;
        result.changed = true;
    }
    if result.changed {
        super::snapshot::remap_after_areas_change();
    }
    result.pending
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{build, stream};
    use super::*;

    #[tokio::test]
    async fn stalled_refresh_coalesces_overlapping_metadata_requests() {
        use std::sync::Arc;
        let (sender, receiver) = tokio::sync::watch::channel(0);
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let calls = Arc::new(Mutex::new(Vec::new()));
        let work = tokio::spawn(coalesced_refresh(receiver, {
            let started = started.clone();
            let release = release.clone();
            let calls = calls.clone();
            move |request| {
                let started = started.clone();
                let release = release.clone();
                calls.lock().unwrap().push(request);
                async move {
                    if request == 0 {
                        started.notify_one();
                        release.notified().await;
                    }
                    false
                }
            }
        }));
        started.notified().await;
        for request in 1..=20 {
            sender.send(request).unwrap();
        }
        assert_eq!(
            &*calls.lock().unwrap(),
            &[0],
            "metadata submissions do not wait on the image worker"
        );
        release.notify_one();
        drop(sender);
        work.await.unwrap();
        assert_eq!(
            &*calls.lock().unwrap(),
            &[0, 20],
            "only the latest pending list is hydrated"
        );
    }

    #[test]
    fn missing_images_publish_placeholders_without_changing_stream_metadata() {
        let mut streams = build(
            vec![stream("new title", None, "UCimage-fixture")],
            true,
            &[],
        );
        let before = streams[0].clone();
        rewrite_thumbnails(&mut streams);
        assert!(streams[0].thumbnail.is_none());
        assert!(streams[0].channel_photo.is_none());
        let mut expected = before;
        expected.thumbnail = None;
        expected.channel_photo = None;
        assert_eq!(streams[0], expected);
    }
    /// Holodex leaves these null, and a card with no image is what the page
    /// showed before the fallback existed.
    #[test]
    fn a_youtube_stream_without_a_thumbnail_falls_back_to_the_video_still() {
        let mut yt = stream("ランク", None, "UCkamito");
        yt.thumbnail = None;

        assert_eq!(
            thumbnail_for(&yt).as_deref(),
            Some("https://i.ytimg.com/vi/vid1/sddefault.jpg")
        );
    }

    #[test]
    fn a_twitch_placeholder_falls_back_to_the_channel_preview() {
        let mut placeholder = stream("VALORANT", None, "UCkamito");
        placeholder.stream_type = "placeholder".to_string();
        placeholder.link = Some("https://www.twitch.tv/kamito_jp".to_string());
        placeholder.thumbnail = None;

        assert_eq!(
            thumbnail_for(&placeholder).as_deref(),
            Some("https://static-cdn.jtvnw.net/previews-ttv/live_user_kamito_jp-640x360.jpg")
        );
    }

    #[test]
    fn a_niconico_placeholder_has_no_youtube_thumbnail() {
        let mut placeholder = stream("激ロー", None, "UCkamito");
        placeholder.id = "niconico-lv351182284".to_string();
        placeholder.stream_type = "placeholder".to_string();
        placeholder.link = Some("https://live.nicovideo.jp/watch/lv351182284".to_string());
        placeholder.thumbnail = None;

        assert_eq!(thumbnail_for(&placeholder), None);
    }

    #[test]
    fn a_niconico_listing_thumbnail_is_kept() {
        let mut placeholder = stream("激ロー", None, "UCkamito");
        placeholder.id = "niconico-lv351182284".to_string();
        placeholder.stream_type = "placeholder".to_string();
        placeholder.link = Some("https://live.nicovideo.jp/watch/lv351182284".to_string());
        placeholder.thumbnail = Some(
            "https://listing-thumbnail.live.nicovideo.jp?image=prod-lv351182284/t.jpg&w=640&h=360"
                .to_string(),
        );

        assert_eq!(
            thumbnail_for(&placeholder).as_deref(),
            Some(
                "https://listing-thumbnail.live.nicovideo.jp?image=prod-lv351182284/t.jpg&w=640&h=360"
            )
        );
    }

    #[test]
    fn an_empty_thumbnail_is_treated_as_missing() {
        let mut yt = stream("ランク", None, "UCkamito");
        yt.thumbnail = Some(String::new());
        assert_eq!(
            thumbnail_for(&yt).as_deref(),
            Some("https://i.ytimg.com/vi/vid1/sddefault.jpg")
        );
    }

    #[test]
    fn a_channel_without_a_photo_uses_the_holodex_channel_image() {
        let yt = stream("ねむ", None, "UCX4WL24YEOUYd7qDsFSLDOw");
        let built = build(vec![yt], true, &[]);
        let photo = "https://holodex.net/statics/channelImg/UCX4WL24YEOUYd7qDsFSLDOw/100.png";
        assert_eq!(built[0].channel_photo.as_deref(), Some(photo));
        assert!(image_urls(&built).iter().any(|url| url == photo));

        let mut url = built[0].channel_photo.clone();
        rewrite_image(&mut url);
        assert!(url.unwrap().starts_with("/t/"));

        let mut kept = stream("ランク", None, "UCX4WL24YEOUYd7qDsFSLDOw");
        kept.channel.photo = Some("https://yt3.ggpht.com/a.jpg".to_string());
        let built = build(vec![kept], true, &[]);
        assert_eq!(
            built[0].channel_photo.as_deref(),
            Some("https://yt3.ggpht.com/a.jpg")
        );

        let odd = stream("x", None, "not-a-channel");
        assert_eq!(build(vec![odd], true, &[])[0].channel_photo, None);
    }

    #[test]
    fn a_failed_holodex_channel_image_uses_the_youtube_cdn() {
        let channel = "UCX4WL24YEOUYd7qDsFSLDOw";
        let cdn = "https://yt3.ggpht.com/a=s800-c-k-c0x00ffffff-no-rj";
        let mut found = HashMap::new();
        found.insert(channel.to_string(), cdn.to_string());

        let mut missed = build(vec![stream("ねむ", None, channel)], true, &[]);
        apply_cdn_avatars(&mut missed, &found, |_| false);
        assert_eq!(missed[0].channel_photo.as_deref(), Some(cdn));

        let mut fetched = build(vec![stream("ねむ", None, channel)], true, &[]);
        apply_cdn_avatars(&mut fetched, &found, |_| true);
        assert_eq!(
            fetched[0].channel_photo.as_deref(),
            Some("https://holodex.net/statics/channelImg/UCX4WL24YEOUYd7qDsFSLDOw/100.png")
        );

        found.insert(
            channel.to_string(),
            "https://evil.example/a.jpg".to_string(),
        );
        let mut rejected = build(vec![stream("ねむ", None, channel)], true, &[]);
        apply_cdn_avatars(&mut rejected, &found, |_| false);
        assert_eq!(
            rejected[0].channel_photo.as_deref(),
            Some("https://holodex.net/statics/channelImg/UCX4WL24YEOUYd7qDsFSLDOw/100.png")
        );

        let mut kept = stream("ランク", None, channel);
        kept.channel.photo = Some("https://yt3.ggpht.com/already.jpg".to_string());
        let mut kept = build(vec![kept], true, &[]);
        apply_cdn_avatars(&mut kept, &found, |_| false);
        assert_eq!(
            kept[0].channel_photo.as_deref(),
            Some("https://yt3.ggpht.com/already.jpg")
        );
    }

    #[test]
    fn channel_photos_are_fetched_alongside_thumbnails() {
        let mut yt = stream("ランク", None, "UCkamito");
        yt.channel.photo = Some("https://yt3.ggpht.com/a.jpg".to_string());
        let built = build(vec![yt], true, &[]);
        let urls = image_urls(&built);

        assert!(urls.iter().any(|url| url == "https://yt3.ggpht.com/a.jpg"));
        assert!(urls
            .iter()
            .any(|url| url == "https://i.ytimg.com/vi/vid1/maxres.jpg"));
    }

    #[test]
    fn an_image_from_a_host_we_will_not_fetch_is_dropped() {
        let mut url = Some("https://evil.example/x.jpg".to_string());
        rewrite_image(&mut url);
        assert_eq!(url, None);
    }

    #[test]
    fn an_allowed_image_is_rewritten_to_the_local_path() {
        let src = "https://i.ytimg.com/vi/vid1/maxres.jpg";
        let mut url = Some(src.to_string());
        rewrite_image(&mut url);
        let rewritten = url.expect("rewritten");
        assert!(rewritten.starts_with("/t/"));
        assert_ne!(rewritten, src);
    }
}
